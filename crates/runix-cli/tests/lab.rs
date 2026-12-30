//! RUNIX LAB from one command: a server and its machines started, asked, broken, scaled,
//! stopped and removed, by the binary as its user runs it.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Its lab destroyed when dropped, whether the test passed or not.
struct Lab(PathBuf);

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = self.run(&["destroy", "--yes"]);
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

impl Lab {
    fn new(name: &str) -> Lab {
        let dir = std::env::temp_dir().join(format!("runix-lab-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Lab(dir.join("lab"))
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_runix"))
            .arg("lab")
            .args(args)
            .arg("--dir")
            .arg(&self.0)
            .env("NO_COLOR", "1")
            .env_remove("RUNIX_TOKEN")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr),
        )
    }

    fn does(&self, args: &[&str]) -> String {
        let (done, said) = self.run(args);
        assert!(done, "{args:?}: {said}\n{}", self.logs());
        said
    }

    fn logs(&self) -> String {
        ["controller.log", "server.log"]
            .map(|f| std::fs::read_to_string(self.0.join(f)).unwrap_or_default())
            .join("\n")
    }

    fn state(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.0.join("state.json")).unwrap()).unwrap()
    }

    /// Asks for its status until it says so.
    fn becomes(&self, what: &str, is: impl Fn(&str) -> bool) -> String {
        let begun = Instant::now();
        loop {
            let (_, said) = self.run(&["status"]);
            if is(&said) {
                return said;
            }
            assert!(
                begun.elapsed() < Duration::from_secs(60),
                "{what}: {said}\n{}",
                self.logs()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn alive(pid: u64) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn kill(pid: u64) {
    let killed = Command::new("kill").args(["-9", &pid.to_string()]).status();
    assert!(killed.unwrap().success());
}

fn gone(path: &Path) {
    assert!(!path.exists(), "{} is still there", path.display());
}

/// Machines that really run: those of this computer.
const REAL: &str = if cfg!(target_os = "linux") {
    "linux"
} else {
    "this"
};

#[test]
fn a_lab_lives_is_broken_and_goes() {
    let lab = Lab::new("life");
    let (done, said) = lab.run(&["status"]);
    assert!(!done && said.contains("no lab in"), "{said}");

    let started = lab.does(&[
        "start",
        "--listen",
        "127.0.0.1:0",
        "--machine",
        &format!("{REAL}=2"),
        "--machine",
        "macos=1",
        "--step-ms",
        "20",
    ]);
    assert!(
        started.contains("2 real machines, 1 simulated"),
        "{started}"
    );
    let (done, said) = lab.run(&["start"]);
    assert!(!done && said.contains("runs already"), "{said}");
    let status = lab.does(&["status"]);
    assert_eq!(status.matches(" idle").count(), 3, "{status}");

    // What goes wrong in an infrastructure, for real, and what RUNIX does of it.
    let played = lab.does(&[
        "scenario",
        "run",
        "hybrid",
        "machine-lost",
        "quarantine",
        "partition",
        "api-outage",
        "mac-missing",
        "bad-jobs",
        "cancelled",
        "saturation",
        "server-lost",
    ]);
    assert!(played.contains("9 passed, 0 failed, 1 skipped"), "{played}");
    let (done, said) = lab.run(&["scenario", "run", "earthquake"]);
    assert!(!done && said.contains("earthquake"), "{said}");

    // More machines, then fewer.
    lab.does(&["scale", "macos", "--count", "3"]);
    lab.becomes("two Macs more", |s| s.matches(" idle").count() == 5);
    lab.does(&["scale", "macos", "--count", "1"]);
    lab.becomes("two Macs fewer", |s| s.matches(" idle").count() == 3);

    // Its server killed: started again, and the machines are its own again.
    let server = lab.state()["server"]["pid"].as_u64().unwrap();
    kill(server);
    lab.becomes("the server again", |s| s.matches(" idle").count() == 3);
    assert_ne!(lab.state()["server"]["pid"].as_u64().unwrap(), server);

    // The controller killed: nothing of the lab outlives it.
    let state = lab.state();
    let mut all = vec![state["server"]["pid"].as_u64().unwrap()];
    all.extend(
        state["machines"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(|m| m["pid"].as_u64()),
    );
    assert_eq!(all.len(), 3, "{state}");
    kill(state["pid"].as_u64().unwrap());
    let begun = Instant::now();
    while all.iter().any(|pid| alive(*pid)) {
        assert!(begun.elapsed() < Duration::from_secs(30), "{state}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (_, said) = lab.run(&["status"]);
    assert!(said.contains("stopped"), "{said}");

    // As it was, again; then stopped, emptied, and gone.
    let again = lab.does(&["start"]);
    assert!(again.contains("2 real machines, 1 simulated"), "{again}");
    lab.does(&["stop"]);
    lab.does(&["reset", "--yes"]);
    gone(&lab.0.join("machines"));
    lab.does(&["destroy", "--yes"]);
    gone(&lab.0);
}
