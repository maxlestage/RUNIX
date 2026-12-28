//! `runix agent run --container-runtime`: the containers of the jobs of this machine are
//! run by the runtime its owner chose, or the agent does not start. With the real server,
//! a real agent and the Docker of this machine; skipped where there is none.
#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const TOKEN: &str = "cli-runtime-token-0123456789";

/// Stopped when the test ends, whatever its end.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runix(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .env("NO_COLOR", "1")
        .env("HOME", home)
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null());
    command
}

fn done(command: &mut Command) -> String {
    let out = command.output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let wrong = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{said}{wrong}");
    said
}

#[test]
fn an_agent_runs_the_containers_of_its_jobs_by_the_runtime_it_was_given() {
    if let Err(e) = runix_executor::docker::available() {
        eprintln!("skipped: Docker: {e}");
        return;
    }
    let dir = std::env::temp_dir().join(format!("runix-cli-runtime-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir = Folder(dir);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        "name: boxed\njobs:\n  a:\n    runner: linux\n    container: alpine:3\n    steps: [{ run: echo ran }]\n",
    )
    .unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        done(
            Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app),
        );
    }
    let mut server = Running(
        runix(&home)
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.0.join("data"))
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
        .find(|word| word.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &address])
            .current_dir(&app),
    );
    let agent = |runtime: &str| {
        let mut command = runix(&home);
        command
            .args([
                "agent",
                "run",
                "--ephemeral",
                "--container-runtime",
                runtime,
            ])
            .args(["--server", &address, "--work"])
            .arg(dir.0.join("agent"));
        command
    };

    // Never the usual one in the place of one that is not there.
    let refused = agent("nothing-such").output().unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(
        why.contains("--container-runtime: this Docker has no runtime `nothing-such` (it has "),
        "{why}"
    );

    // Nor under a profile of AppArmor where there is none, nor under one that holds nothing.
    let there = runix_executor::docker::apparmor("docker-default").is_ok();
    for (profile, why) in [
        ("unconfined", "`unconfined` is no profile"),
        ("docker-default", "this Docker has no AppArmor"),
    ] {
        if there && profile != "unconfined" {
            continue;
        }
        let refused = agent("runc")
            .args(["--container-apparmor", profile])
            .output()
            .unwrap();
        assert!(!refused.status.success(), "{refused:?}");
        let said = String::from_utf8_lossy(&refused.stderr);
        assert!(
            said.contains("--container-apparmor: ") && said.contains(why),
            "{said}"
        );
    }

    let said = done(&mut agent("io.containerd.runc.v2"));
    assert!(
        said.contains("the containers of its jobs are run by io.containerd.runc.v2"),
        "{said}"
    );
    let log = done(
        runix(&home)
            .args(["pipeline", "logs", "1", "--server", &address])
            .current_dir(&dir.0),
    );
    assert!(
        log.contains("started from alpine:3 by io.containerd.runc.v2"),
        "{log}"
    );
    assert!(log.contains("ran"), "{log}");
}
