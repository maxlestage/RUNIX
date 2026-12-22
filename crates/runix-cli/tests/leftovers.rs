//! An agent killed without warning (SIGKILL) while it runs jobs, then one started
//! again on the same machine: what the first left (the processes its jobs started, a
//! container, their folders) is cleaned before anything runs, and the job the server
//! gives again runs alone, and passes.

#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{JobState, PipelineView};

const TOKEN: &str = "leftovers-test-token-0123456789";

/// Killed (SIGKILL) when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-leftovers-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn runix(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

/// The processes whose command line has `word`.
fn running(word: &str) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            let line = std::fs::read(e.path().join("cmdline")).ok()?;
            String::from_utf8_lossy(&line)
                .replace('\0', " ")
                .contains(word)
                .then_some(pid)
        })
        .collect()
}

fn docker(args: &[&str]) -> Option<String> {
    let out = Command::new("docker").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn what_a_killed_agent_left_is_cleaned_by_the_next_one() {
    let dir = folder("agent");
    let mut server = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args([
                "server",
                "--listen",
                "127.0.0.1:0",
                "--offline-after",
                "6",
                "--data",
            ])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    // With Docker here and its image at hand, a job in a container too.
    let boxed = docker(&["image", "inspect", "--format", "{{.Id}}", "alpine:3"]).is_some();
    // Sleeps no other process of the machine has: this test's own.
    let (behind, held) = (
        format!("{}", 1_000_000 + std::process::id()),
        format!("{}", 2_000_000 + std::process::id()),
    );
    let mark = dir.join("ran-once");
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    // The first time, it starts a process behind it and waits; given again, it passes.
    let mut workflow = format!(
        "jobs:\n  native:\n    runner: linux\n    retry: {{ max: 1, on: [runner_lost] }}\n    steps:\n      - run: 'if [ -f {mark} ]; then echo given again; else touch {mark}; (sleep {behind} &); sleep {held}; fi'\n",
        mark = mark.display()
    );
    if boxed {
        workflow.push_str(
            "  boxed:\n    runner: linux\n    container: alpine:3\n    steps:\n      - run: sleep 3000\n",
        );
    }
    std::fs::write(app.join(".runix/pipeline.yml"), workflow).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let work = dir.join("work");
    let (ok, said) = runix(
        &dir,
        &[
            "agent",
            "register",
            "--server",
            &address,
            "--name",
            "box",
            "--capacity",
            "2",
            "--work",
            work.to_str().unwrap(),
        ],
    );
    assert!(ok, "{said}");
    let agent = |out: Stdio| {
        Child(
            Command::new(env!("CARGO_BIN_EXE_runix"))
                .args([
                    "agent",
                    "run",
                    "--server",
                    &address,
                    "--capacity",
                    "2",
                    "--work",
                ])
                .arg(&work)
                .env("NO_COLOR", "1")
                .stdin(Stdio::null())
                .stdout(out)
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let first = agent(Stdio::null());
    let killed = first.0.id();
    let (ok, said) = runix(&app, &["pipeline", "submit", "--server", &address]);
    assert!(ok, "{said}");
    until("the job never started", || {
        (!running(&format!("sleep {held}")).is_empty()
            && !running(&format!("sleep {behind}")).is_empty())
        .then_some(())
    });
    let container = format!("name=runix-{killed}-");
    if boxed {
        until("its container never started", || {
            docker(&["ps", "-q", "--filter", &container]).filter(|ids| !ids.is_empty())
        });
    }
    let workspaces = || -> Vec<String> {
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|n| n.starts_with(&format!("runix-{killed}-")))
            .collect()
    };
    assert!(!workspaces().is_empty());

    // Killed: what its job started runs on without it (the process it put behind, the
    // one its shell waited for), its container too, and its folders are there.
    drop(first);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!running(&format!("sleep {behind}")).is_empty());
    assert!(!running(&format!("sleep {held}")).is_empty());
    assert!(!workspaces().is_empty());

    // The next agent cleans, says so, and runs the job the server gives again.
    let mut second = agent(Stdio::piped());
    let mut said = std::io::BufReader::new(second.0.stdout.take().unwrap());
    let cleaned = until("it never said what it cleaned", || {
        let mut line = String::new();
        said.read_line(&mut line).ok().filter(|n| *n > 0)?;
        line.contains("cleaned what an agent stopped here left")
            .then_some(line)
    });
    std::thread::spawn(move || std::io::copy(&mut said, &mut std::io::sink()));
    let processes: usize = cleaned
        .split_once("left: ")
        .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or_else(|| panic!("{cleaned}"));
    assert!(processes >= 2, "{cleaned}");
    if boxed {
        assert!(cleaned.contains("1 container(s)"), "{cleaned}");
        assert_eq!(
            docker(&["ps", "-a", "-q", "--filter", &container]).as_deref(),
            Some("")
        );
    }
    assert!(running(&format!("sleep {behind}")).is_empty());
    assert!(running(&format!("sleep {held}")).is_empty());
    assert!(workspaces().is_empty(), "{:?}", workspaces());

    let view = until("the job was never given again", || {
        let view: PipelineView = ureq::get(format!("{address}/api/v1/pipelines/1"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .ok()?
            .body_mut()
            .read_json()
            .ok()?;
        (view.jobs[0].state == JobState::Done(Status::Passed)).then_some(view)
    });
    // Its second attempt, alone on the machine.
    assert_eq!(view.jobs[0].attempts, 2, "{view:?}");
    assert!(running(&format!("sleep {held}")).is_empty());
    drop(second);
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}
