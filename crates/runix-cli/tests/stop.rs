//! A server asked to stop while an agent waits there for a job: it does not wait for
//! that request to end by itself, and the agent works for the next server.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "stop-test-token-0123456789";

/// Killed when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Removed when dropped, whether the test passed or not.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runix(dir: &Path, args: &[&str]) -> Command {
    let mut runix = Command::new(env!("CARGO_BIN_EXE_runix"));
    runix
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .env("HOME", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    runix
}

fn agents(server: &str) -> Option<String> {
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    http.get(format!("{server}/api/v1/agents"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .ok()?
        .body_mut()
        .read_to_string()
        .ok()
}

/// Waits until the agent is registered with the server.
fn joined(server: &str) {
    let began = Instant::now();
    while !agents(server).is_some_and(|a| a.contains("patient")) {
        assert!(began.elapsed() < Duration::from_secs(60), "no agent");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_server_that_stops_lets_go_of_the_agents_that_wait() {
    let folder = Folder(std::env::temp_dir().join(format!("runix-stop-{}", std::process::id())));
    let dir = folder.0.as_path();
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let listen = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    let server = format!("http://{listen}");
    // An agent may say nothing for long: its requests wait as long as they accept to.
    let serve = [
        "server",
        "--listen",
        &listen,
        "--data",
        "data",
        "--offline-after",
        "600",
    ];
    let mut first = Child(runix(dir, &serve).spawn().unwrap());
    let began = Instant::now();
    while agents(&server).is_none() {
        assert!(began.elapsed() < Duration::from_secs(60), "no server");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _agent = Child(
        runix(
            dir,
            &[
                "agent", "run", "--server", &server, "--name", "patient", "--work", "work",
            ],
        )
        .spawn()
        .unwrap(),
    );
    joined(&server);
    std::thread::sleep(Duration::from_secs(1));

    // As Ctrl-C does.
    let asked = Instant::now();
    let stopped = Command::new("kill")
        .args(["-INT", &first.0.id().to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());
    while first.0.try_wait().unwrap().is_none() {
        assert!(asked.elapsed() < Duration::from_secs(12), "it still waits");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(first);

    // The agent joins the server started again, which knows nothing of it.
    let _second = Child(runix(dir, &serve).spawn().unwrap());
    joined(&server);
}
