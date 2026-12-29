#!/usr/bin/env python3
"""Every check of RUNIX before a push, as the CI does them, with nothing to install.

    python3 tools/check.py              all of it
    python3 tools/check.py --changed    the crates changed since origin/dev, and those that use them
    python3 tools/check.py --tests      the tests alone, as a job of the CI does
    python3 tools/check.py --list       what would be checked, and nothing more

The test programs run several at a time, the longest first (their durations are kept in
target/check). What each one said is in target/check/NAME.txt; what they write goes to a
temporary folder, removed at the end. Ends with 0 when all is well.
"""

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "target" / "check"
SITE = "runix-site"
# What the tests need free, in GB: compilers and packages are downloaded for real.
ROOM = 10
# Files outside the crates, and the crates whose tests read them; "" is no crate at all.
# A file that nothing here names is read by who knows whom: everything is checked.
READ_BY = {
    "docs/": ["runix-api", "runix-cli", "runix-sdk"],
    "Dockerfile": ["runix-cli"],
    "src/": [SITE],
    "tests/": [SITE],
    "public/": [SITE],
    ".github/": ["runix-api"],
    "tools/": [],
    ".runix/": [],
    "README.md": [],
    "README.fr.md": [],
    "README.es.md": [],
    ".gitignore": [],
}

running: set[subprocess.Popen] = set()
lock = threading.Lock()
temporary: list[str] = []


def packages(metadata: dict) -> dict[str, dict]:
    """By name: the folder of each crate, the crates here it uses, whether it is a library."""
    names = {p["name"] for p in metadata["packages"]}
    return {
        p["name"]: {
            "folder": str(Path(p["manifest_path"]).parent.relative_to(metadata["workspace_root"])),
            "uses": {d["name"] for d in p["dependencies"]} & names,
            "library": any({"lib", "rlib"} & set(t["kind"]) for t in p["targets"]),
        }
        for p in metadata["packages"]
    }


def touched(files: list[str], crates: dict[str, dict]) -> set[str]:
    """The crates these files belong to, or whose tests read them, and all that use them."""
    found: set[str] = set()
    for file in files:
        owner = [n for n, c in crates.items() if c["folder"] != "." and file.startswith(c["folder"] + "/")]
        if not owner:
            read = [who for start, who in READ_BY.items() if file == start or (start.endswith("/") and file.startswith(start))]
            if not read:
                return set(crates)
            owner = read[0]
        found.update(owner)
    while True:
        more = {n for n, c in crates.items() if c["uses"] & found} - found
        if not more:
            return found
        found |= more


def order(programs: list[str], times: dict[str, float]) -> list[str]:
    """The longest first, so that none is left alone at the end; one never timed before them."""
    return sorted(programs, key=lambda name: -times.get(name, float("inf")))


def counted(output: str) -> tuple[int, int]:
    """How many tests passed and failed, from what the test programs said."""
    passed = failed = 0
    for line in output.splitlines():
        if line.startswith("test result:"):
            words = line.replace(";", "").split()
            passed += int(words[words.index("passed") - 1])
            failed += int(words[words.index("failed") - 1])
    return passed, failed


def reasons(output: str, lines: int = 12) -> str:
    """What failed, and what it said: the file with all of it stays on the machine of the CI."""
    kept, after = [], 0
    for line in output.splitlines():
        if "FAILED" in line or "panicked at" in line or line.startswith("error"):
            after = lines if "panicked at" in line else 0
            kept.append(line)
        elif after and line and not line.startswith(("note: run with", "test ", "failures:", "---- ")):
            after -= 1
            kept.append(f"    {line}")
        else:
            after = 0
    return "\n".join(kept)


def git(*args: str) -> list[str]:
    done = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)
    if done.returncode:
        sys.exit(f"git {' '.join(args)}: {done.stderr.strip()}")
    return done.stdout.splitlines()


def run(name: str, command: list[str], cwd: Path, env: dict[str, str], apart: bool = False) -> tuple[int, float, str]:
    """Runs a command to its end, what it says in target/check; `apart`: its errors alone."""
    said = OUT / f"{name}.txt"
    started = time.monotonic()
    with open(said, "w") as out, open(OUT / f"{name}.json", "w") if apart else open(os.devnull, "w") as data:
        # A session of its own: stopped, it takes with it all that it started.
        child = subprocess.Popen(
            command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=data if apart else out, stderr=out, start_new_session=True
        )
        with lock:
            running.add(child)
        code = child.wait()
        with lock:
            running.discard(child)
    return code, time.monotonic() - started, said.read_text(errors="replace")


def crowded(folder: Path) -> str | None:
    """Why the tests cannot run here: on a full disk they fail one after the other."""
    free = shutil.disk_usage(folder).free / 1e9
    return None if free >= ROOM else f"{free:.1f} GB free on the disk of {folder}, the tests need {ROOM}: they would fail for that alone"


def sweep(folder: str) -> None:
    """Removes what the tests left, unless something is still mounted there."""
    mounts = Path("/proc/mounts")
    if not mounts.exists() or folder not in mounts.read_text():
        shutil.rmtree(folder, ignore_errors=True)


def stop(*_: object) -> None:
    with lock:
        for child in running:
            try:
                os.killpg(child.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    for folder in temporary:
        sweep(folder)
    os._exit(130)


def environment() -> tuple[dict[str, str], list[str]]:
    """What the checks run with, and what this machine cannot check."""
    env = dict(os.environ)
    # What a check builds is built once: neither increments nor debug symbols, half the disk.
    env.setdefault("CARGO_INCREMENTAL", "0")
    env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
    missing = []
    # A test that lacks what it needs says so and passes: where it is there, it is required.
    for variable, there, what in (
        ("RUNIX_REQUIRE_ISOLATION", os.geteuid() == 0, "isolation as root (run as root)"),
        ("RUNIX_REQUIRE_SSH", shutil.which("sshd", path="/usr/sbin:/usr/local/sbin:" + env.get("PATH", "")), "deployments over SSH (sshd)"),
        ("RUNIX_REQUIRE_VERIFIERS", env.get("RUNIX_COSIGN") or shutil.which("cosign"), "provenance by cosign (cosign)"),
    ):
        if there:
            env.setdefault(variable, "1")
        elif variable not in env:
            missing.append(what)
    return env, missing


def given_by_rustup(env: dict[str, str]) -> dict[str, str]:
    """What rustup gives to cargo, and cargo to the tests: with another HOME, `rustc` still
    finds its toolchain. Nothing without rustup."""
    say = [sys.executable, "-c", "import json, os; print(json.dumps(dict(os.environ)))"]
    try:
        active = subprocess.run(["rustup", "show", "active-toolchain"], cwd=ROOT, env=env, check=True, capture_output=True, text=True).stdout.split()[0]
        said = json.loads(subprocess.run(["rustup", "run", active, *say], cwd=ROOT, env=env, check=True, capture_output=True, text=True).stdout)
    except (OSError, subprocess.CalledProcessError, IndexError):
        return {}
    return {name: said[name] for name in ("RUSTUP_HOME", "CARGO_HOME", "RUSTUP_TOOLCHAIN", "LD_LIBRARY_PATH") if name in said}


def behind(said: str) -> str | None:
    """From what `rustup check` said: the version of Rust the CI has and this machine has not."""
    for line in said.splitlines():
        if line.startswith("stable") and "update available" in line.lower() and "->" in line:
            return line.split("->")[1].split()[0]
    return None


def newer_rust() -> str | None:
    """The same, asked; none too without rustup or without a network."""
    try:
        return behind(subprocess.run(["rustup", "check"], cwd=ROOT, capture_output=True, text=True, timeout=15).stdout)
    except (OSError, subprocess.TimeoutExpired):
        return None


def main() -> int:
    asked = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    asked.add_argument("--changed", nargs="?", const="origin/dev", metavar="SINCE", help="only what changed since a commit (origin/dev), and what uses it")
    asked.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 1) * 3 // 4), help="test programs at a time (%(default)s)")
    asked.add_argument("--tests", action="store_true", help="the tests alone: no formatting, no Clippy, no pipeline")
    asked.add_argument("--list", action="store_true", help="say what would be checked, and stop")
    asked.add_argument("--without-docker", action="store_true", help="go on without Docker: the tests that need it are not run")
    options = asked.parse_args()

    metadata = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=ROOT, check=True, capture_output=True, text=True)
    crates = packages(json.loads(metadata.stdout))
    chosen = set(crates)
    if options.changed:
        base = git("merge-base", options.changed, "HEAD")[0]
        files = git("diff", "--name-only", "--no-renames", base) + git("ls-files", "--others", "--exclude-standard")
        chosen = touched(files, crates)
        print(f"{len(files)} files changed since {options.changed}: {len(chosen)} of {len(crates)} crates to check")
    if options.list:
        print("\n".join(sorted(chosen)))
        return 0
    if chosen and not options.without_docker and subprocess.run(["docker", "info"], capture_output=True).returncode:
        sys.exit("Docker does not run: the tests of containers and of PostgreSQL would say nothing. Start it, or give --without-docker.")

    OUT.mkdir(parents=True, exist_ok=True)
    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    env, missing = environment()
    if chosen and (newer := newer_rust()):
        missing.append(f"what Rust {newer} refuses, which the CI has (rustup update stable)")
    started = time.monotonic()
    wrong: list[str] = []

    def step(name: str, command: list[str], apart: bool = False) -> bool:
        code, took, said = run(name, command, ROOT, env, apart)
        print(f"{'ok  ' if code == 0 else 'FAIL'} {name} ({took:.0f} s)", flush=True)
        if code:
            wrong.append(name)
            print("\n".join(said.splitlines()[-40:]))
        return code == 0

    which = ["--workspace"] if chosen == set(crates) else [w for name in sorted(chosen) for w in ("-p", name)]
    built = True
    if not options.tests:
        step("tools", [sys.executable, "-m", "unittest", "discover", "-s", "tools"])
        step("fmt", ["cargo", "fmt", "--all", "--check"])
    if chosen and not options.tests:
        step("clippy", ["cargo", "clippy", "-q", "--keep-going", *which, "--all-targets", "--", "-D", "warnings"])
        if SITE in chosen:
            step("clippy-wasm", ["cargo", "clippy", "-q", "--lib", "--target", "wasm32-unknown-unknown", "--", "-D", "warnings"])
    if chosen:
        built = step("build", ["cargo", "test", *which, "--no-run", "--message-format=json"], apart=True)
    if chosen and built and (full := crowded(ROOT) or crowded(Path(tempfile.gettempdir()))):
        wrong.append("disk")
        print(f"FAIL tests: {full}")
    elif chosen and built:
        # As cargo runs them: each in the folder of its crate.
        programs: dict[str, tuple[Path, str]] = {}
        for line in (OUT / "build.json").read_text().splitlines():
            made = json.loads(line)
            if made.get("reason") == "compiler-artifact" and made.get("executable") and made["profile"]["test"]:
                folder = Path(made["manifest_path"]).parent
                programs[f"{folder.name if folder != ROOT else SITE}.{made['target']['name']}.{made['target']['kind'][0]}"] = (folder, made["executable"])
        kept = OUT / "times.json"
        times = json.loads(kept.read_text()) if kept.exists() else {}
        passed = failed = 0
        libraries = [w for name in sorted(chosen) if crates[name]["library"] for w in ("-p", name)]
        tests = time.monotonic()
        # Short: the path of a socket has 107 characters at most.
        temporary.append(tempfile.mkdtemp(prefix="runix-check-"))
        env["TMPDIR"] = temporary[0]
        env.update(given_by_rustup(env))
        # Open to all as /tmp is: some jobs of the tests run as another user.
        os.chmod(temporary[0], 0o1777)
        with ThreadPoolExecutor(options.jobs + 1) as pool:
            # The examples of the documentation, beside the test programs.
            waiting = {}
            if libraries:
                waiting[pool.submit(run, "examples", ["cargo", "test", "-q", "--doc", *libraries], ROOT, env)] = "examples"
            for name in order(list(programs), times):
                folder, program = programs[name]
                waiting[pool.submit(run, name, [program], folder, {**env, "CARGO_MANIFEST_DIR": str(folder)})] = name
            for done in as_completed(waiting):
                name = waiting[done]
                code, times[name], said = done.result()
                good, bad = counted(said)
                passed, failed = passed + good, failed + bad
                if code:
                    wrong.append(name)
                    print(f"FAIL {name}: target/check/{name}.txt")
                    print(reasons(said)[:4000], flush=True)
        del env["TMPDIR"]
        sweep(temporary[0])
        kept.write_text(json.dumps(times, indent=1, sort_keys=True))
        print(f"{'FAIL' if failed else 'ok  '} tests: {passed} passed, {failed} failed, in {len(programs)} programs ({time.monotonic() - tests:.0f} s)")
        longest = sorted(waiting.values(), key=lambda name: -times[name])[:5]
        print("     the longest: " + ", ".join(f"{name} {times[name]:.0f} s" for name in longest))
    if built and not options.tests:
        step("pipeline", ["cargo", "run", "-q", "-p", "runix-cli", "--", "validate", ".runix/pipeline.yml"])
        # As the CI does: no critical flaw in what RUNIX is built with.
        step("vulns", ["cargo", "run", "-q", "-p", "runix-cli", "--", "vulns", "--fail-on", "critical"])

    for what in missing:
        print(f"     not checked on this machine: {what}")
    print(f"{'FAILED: ' + ', '.join(wrong) if wrong else 'all is well'} ({time.monotonic() - started:.0f} s)")
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
