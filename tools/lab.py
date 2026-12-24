"""A RUNIX server of its own for a trial: a PostgreSQL in Docker, a server, agents, a
project; all of it removed at the end. Used by bench.py and chaos.py."""

import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
IMAGE = "postgres:18-alpine"
TOKEN = "a-token-for-trials-0123456789"


def options(about: str) -> argparse.ArgumentParser:
    asked = argparse.ArgumentParser(description=about, formatter_class=argparse.RawDescriptionHelpFormatter)
    asked.add_argument("--runix", type=Path, default=ROOT / "target/debug/runix", help="the program to try (%(default)s)")
    return asked


def tiny_jobs(count: int) -> str:
    """A workflow of `count` jobs that each say their number, and one after all of them."""
    lots = [f"[{', '.join(map(str, range(start, min(start + 250, count))))}]" for start in range(0, count, 250)]
    jobs = "".join(
        f"  tiny{n}:\n    runner: linux\n    matrix: {{ v: {lot} }}\n    steps:\n      - run: echo hello ${{{{ matrix.v }}}}\n"
        for n, lot in enumerate(lots)
    )
    needs = ", ".join(f"tiny{n}" for n in range(len(lots)))
    return f"jobs:\n{jobs}  last:\n    runner: linux\n    needs: [{needs}]\n    steps:\n      - run: echo done\n"


class Lab:
    def __init__(self, runix: Path, workflow: str):
        self.runix = runix.resolve()
        if not os.access(self.runix, os.X_OK):
            sys.exit(f"no program {self.runix}: cargo build -p runix-cli")
        if subprocess.run(["docker", "info"], capture_output=True).returncode:
            sys.exit("Docker does not run, and PostgreSQL runs in it")
        self.folder = Path(tempfile.mkdtemp(prefix="runix-lab-"))
        self.postgres = f"runix-lab-{os.getpid()}"
        self.port, self.database = free(), free()
        self.url = f"http://127.0.0.1:{self.port}"
        # The machine's own proxy has no part in it.
        self.http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.env = {
            **os.environ,
            "NO_COLOR": "1",
            "NO_PROXY": "127.0.0.1",
            "no_proxy": "127.0.0.1",
            "RUNIX_TOKEN": TOKEN,
            "RUNIX_DATABASE_URL": f"postgres://postgres:x@127.0.0.1:{self.database}/postgres",
        }
        self.children: list[subprocess.Popen] = []
        self.server: subprocess.Popen | None = None
        self.app = self.folder / "app"
        (self.app / ".runix").mkdir(parents=True)
        (self.app / ".runix/pipeline.yml").write_text(workflow)
        for args in (["init", "-q", "-b", "main"], ["add", "."], ["commit", "-qm", "app"]):
            who = ["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost", "-c", "commit.gpgsign=false"]
            command("git", *who, *args, cwd=self.app)

    def __enter__(self) -> "Lab":
        # Stopped by another program, it removes what it made all the same.
        signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
        try:
            publish = f"127.0.0.1:{self.database}:5432"
            command("docker", "run", "-d", "--rm", "--name", self.postgres, "-e", "POSTGRES_PASSWORD=x", "-p", publish, IMAGE)
            self.wait_for_database()
        except BaseException:
            self.close()
            raise
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def close(self) -> None:
        for child in self.children:
            if child.poll() is None:
                child.kill()
                child.wait()
        subprocess.run(["docker", "rm", "-f", self.postgres], capture_output=True)
        shutil.rmtree(self.folder, ignore_errors=True)

    def sql(self, query: str) -> str:
        psql = ["psql", "-U", "postgres", "-h", "127.0.0.1", "-qAt", "-v", "ON_ERROR_STOP=1", "-c", query]
        return command("docker", "exec", self.postgres, *psql)

    def wait_for_database(self) -> None:
        until = time.monotonic() + 60
        while True:
            try:
                self.sql("select 1")
                return
            except subprocess.CalledProcessError:
                if time.monotonic() > until:
                    raise
                time.sleep(0.2)

    def start(self) -> float:
        """Starts the server; how long it took to answer."""
        started = time.monotonic()
        with open(self.folder / "server.log", "a") as log:
            data = ["--data", str(self.folder / "data")]
            self.server = self.child(["server", "--listen", f"127.0.0.1:{self.port}", *data], stdout=log, stderr=log)
        while True:
            try:
                self.ask("/health")
                return time.monotonic() - started
            except OSError:
                if self.server.poll() is not None or time.monotonic() - started > 60:
                    raise SystemExit(f"the server did not start:\n{self.log()[-2000:]}") from None
                time.sleep(0.02)

    def kill(self) -> None:
        """The server gone at once, as a machine that loses its power."""
        assert self.server
        self.server.kill()
        self.server.wait()

    def log(self) -> str:
        return (self.folder / "server.log").read_text(errors="replace")

    def memory(self) -> int:
        """The memory of the server, in MB."""
        assert self.server
        status = Path(f"/proc/{self.server.pid}/status").read_text()
        return int(status.split("VmRSS:")[1].split()[0]) // 1024

    def child(self, args: list[str], **how: object) -> subprocess.Popen:
        child = subprocess.Popen([self.runix, *args], env=self.env, stdin=subprocess.DEVNULL, **how)
        self.children.append(child)
        return child

    def agent(self, number: int = 0, capacity: int = 4) -> subprocess.Popen:
        named = ["--name", f"machine-{number}", "--capacity", str(capacity), "--work", str(self.folder / f"work-{number}")]
        quiet = {"stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}
        return self.child(["agent", "run", "--server", self.url, *named], **quiet)

    def submit(self, *more: str) -> subprocess.CompletedProcess:
        args = [self.runix, "pipeline", "submit", "--server", self.url, *more]
        return subprocess.run(args, env=self.env, cwd=self.app, capture_output=True, text=True, timeout=300)

    def ask(self, path: str) -> bytes:
        """What the server answers; again a little later when it says it is asked too much."""
        request = urllib.request.Request(self.url + path, headers={"Authorization": f"Bearer {TOKEN}"})
        while True:
            try:
                with self.http.open(request, timeout=60) as answer:
                    return answer.read()
            except urllib.error.HTTPError as refused:
                if refused.code != 429:
                    raise
                time.sleep(0.3)

    def pipeline(self, number: int) -> dict:
        return json.loads(self.ask(f"/api/v1/pipelines/{number}"))


def command(*args: str, cwd: Path | None = None) -> str:
    return subprocess.run(args, check=True, capture_output=True, text=True, cwd=cwd).stdout.strip()


def free() -> int:
    with socket.socket() as there:
        there.bind(("127.0.0.1", 0))
        return there.getsockname()[1]
