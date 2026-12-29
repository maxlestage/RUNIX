"""The tools themselves: python3 -m unittest discover -s tools"""

import os
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from chaos import said
from check import behind, counted, crowded, given_by_rustup, order, packages, reasons, sweep, touched
from lab import tiny_jobs


def crate(name: str, folder: str, uses: tuple[str, ...] = (), kind: str = "lib") -> dict:
    dependencies = [{"name": n} for n in (*uses, "serde")]
    return {"name": name, "manifest_path": f"/r/{folder}/Cargo.toml", "dependencies": dependencies, "targets": [{"kind": [kind]}]}


CRATES = packages(
    {
        "workspace_root": "/r",
        "packages": [
            crate("runix-db", "crates/runix-db"),
            crate("runix-api", "crates/runix-api", ("runix-db",)),
            crate("runix-sdk", "crates/runix-sdk"),
            crate("runix-cli", "crates/runix-cli", ("runix-api",), "bin"),
            crate("runix-site", "."),
        ],
    }
)


class Tools(unittest.TestCase):
    def test_a_crate_is_checked_with_all_that_use_it(self) -> None:
        self.assertEqual(touched(["crates/runix-db/src/lib.rs"], CRATES), {"runix-db", "runix-api", "runix-cli"})
        self.assertEqual(touched(["crates/runix-cli/tests/cli.rs"], CRATES), {"runix-cli"})
        self.assertEqual(touched(["src/server/content.rs"], CRATES), {"runix-site"})
        self.assertFalse(CRATES["runix-cli"]["library"])

    def test_the_documentation_is_checked_by_those_that_read_it(self) -> None:
        self.assertEqual(touched(["docs/api.md"], CRATES), {"runix-api", "runix-cli", "runix-sdk"})
        self.assertEqual(touched(["README.md", "tools/check.py"], CRATES), set())
        self.assertEqual(touched([".github/workflows/ci.yml"], CRATES), {"runix-api", "runix-cli"})

    def test_a_file_nobody_is_known_to_read_has_everything_checked(self) -> None:
        for file in ("Cargo.lock", "Cargo.toml", "new.toml", "crates/runix-new/src/lib.rs"):
            self.assertEqual(touched(["README.md", file], CRATES), set(CRATES), file)

    def test_the_longest_go_first(self) -> None:
        self.assertEqual(order(["a", "b", "new", "c"], {"a": 1, "b": 9, "c": 5}), ["new", "b", "c", "a"])

    def test_the_tests_are_counted(self) -> None:
        line = "test result: {}. {} passed; {} failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s"
        self.assertEqual(counted("\n".join(["running 3 tests", line.format("ok", 3, 0), line.format("FAILED", 1, 2)])), (4, 2))

    def test_what_failed_says_why(self) -> None:
        said = "running 1 test\ntest a ... FAILED\nthread 'a' (7) panicked at a.rs:1:2:\nit must run, but Docker:\nno such host\nnote: run with `RUST_BACKTRACE=1`\nfailures:\n    a\ntest result: FAILED. 0 passed; 1 failed"
        self.assertEqual(
            reasons(said).splitlines(),
            ["test a ... FAILED", "thread 'a' (7) panicked at a.rs:1:2:", "    it must run, but Docker:", "    no such host", "test result: FAILED. 0 passed; 1 failed"],
        )

    def test_a_full_disk_is_said_before_the_tests(self) -> None:
        for free, told in ((2.1e9, True), (30e9, False)):
            with mock.patch("shutil.disk_usage", return_value=mock.Mock(free=free)):
                self.assertEqual(crowded(Path("/")) is not None, told)

    def test_the_tests_find_rust_with_another_home(self) -> None:
        env = {name: value for name, value in os.environ.items() if name not in ("RUSTUP_HOME", "RUSTUP_TOOLCHAIN")}
        if shutil.which("rustup"):
            given = given_by_rustup(env)
            self.assertTrue(Path(given["RUSTUP_HOME"], "toolchains").is_dir(), given)
            self.assertIn("RUSTUP_TOOLCHAIN", given)
        with mock.patch("subprocess.run", side_effect=FileNotFoundError):
            self.assertEqual(given_by_rustup(env), {})

    def test_a_newer_rust_is_said(self) -> None:
        old = "nightly-x - Update available : 1.2.0-nightly (a 2026-01-01) -> 1.3.0-nightly (b 2026-02-01)\n"
        new = "stable-x86_64-unknown-linux-gnu - Update available : 1.100.1 (20ddd0171 2026-11-25) -> 1.101.0 (4fe83d837 2026-12-22)\n"
        self.assertEqual(behind(old + new), "1.101.0")
        self.assertEqual(behind(new.replace("Update available :", "update available:")), "1.101.0")
        self.assertIsNone(behind(old + "stable-x86_64-unknown-linux-gnu - up to date: 1.101.0 (4fe83d837 2026-12-22)\n"))

    def test_what_the_tests_left_is_removed(self) -> None:
        left = Path(tempfile.mkdtemp())
        (left / "deep").mkdir()
        sweep(str(left))
        self.assertFalse(left.exists())

    def test_the_workflow_of_a_trial(self) -> None:
        workflow = tiny_jobs(251)
        self.assertIn("needs: [tiny0, tiny1]", workflow)
        self.assertIn("matrix: { v: [250] }", workflow)

    def test_a_line_is_counted_whole(self) -> None:
        self.assertEqual(said("out | hello 1\nout | hello 11\n  out | hello 1\n$ echo hello 1", "hello 1"), 2)


if __name__ == "__main__":
    unittest.main()
