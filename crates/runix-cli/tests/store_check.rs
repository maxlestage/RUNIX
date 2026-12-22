//! `runix artifacts check` on a store that takes long to read: the command waits for the
//! answer, however long, and the server reads its store once at a time.

#![cfg(unix)]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "store-check-token-0123456789";

/// Killed when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Removed when dropped.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runix(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null());
    command
}

fn said(command: &mut Command) -> (bool, String) {
    let out = command.output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

/// The files of a folder and of those inside.
fn files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|e| {
            let path = e.path();
            if path.is_dir() {
                files(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

#[test]
fn a_store_that_takes_long_to_read_is_checked_all_the_same_once_at_a_time() {
    let dir = Folder(std::env::temp_dir().join(format!("runix-check-{}", std::process::id())));
    let dir = &dir.0;
    let _ = std::fs::remove_dir_all(dir);
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let mut server = Child(
        runix(
            dir,
            &["server", "--listen", "127.0.0.1:0", "--data", "data"],
        )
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
    // A pipeline that keeps one file.
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {}\n    steps:\n      - run: mkdir out && echo built > out/app\n      - artifact: {{ upload: out, name: dist }}\n",
            std::env::consts::OS
        ),
    )
    .unwrap();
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
    let _agent = Child(
        runix(
            dir,
            &["agent", "run", "--server", &address, "--work", "work"],
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap(),
    );
    let (ok, text) = said(&mut runix(
        &app,
        &["pipeline", "submit", "--server", &address, "--wait"],
    ));
    assert!(ok, "{text}");
    let (ok, text) = said(&mut runix(
        dir,
        &["artifacts", "check", "--server", &address],
    ));
    assert!(ok && text.contains("1 file referenced"), "{text}");

    // Its file, become so large that nobody reads it to its end in time.
    let kept = files(&dir.join("data/artifacts/blobs"));
    assert_eq!(kept.len(), 1, "{kept:?}");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&kept[0])
        .unwrap();
    file.set_len(1 << 40).unwrap();
    // Two at the same time: one of them, whichever came last, is refused at once.
    let began = Instant::now();
    let check = || {
        Child(
            runix(dir, &["artifacts", "check", "--server", &address])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    };
    let mut checks = vec![check(), check()];
    let (mut refused, status) = loop {
        let ended = checks
            .iter_mut()
            .position(|c| c.0.try_wait().unwrap().is_some());
        if let Some(at) = ended {
            let mut check = checks.remove(at);
            let status = check.0.wait().unwrap();
            break (check, status);
        }
        assert!(began.elapsed() < Duration::from_secs(30), "both go on");
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut check = checks.remove(0);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut refused.0.stderr.take().unwrap(), &mut text).unwrap();
    assert!(!status.success(), "{text}");
    assert!(
        text.contains("409") && text.contains("being checked already"),
        "{text}"
    );
    // Past the 30 s any other command waits for, it still waits; the file ends there.
    std::thread::sleep(Duration::from_secs(33).saturating_sub(began.elapsed()));
    assert!(check.0.try_wait().unwrap().is_none(), "it gave up");
    file.set_len(3).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = check.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "it never ended");
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut text = String::new();
    std::io::Read::read_to_string(&mut check.0.stderr.take().unwrap(), &mut text).unwrap();
    assert!(!status.success());
    assert!(
        text.contains("damaged") && text.contains("used by #1 build/dist: app"),
        "{text}"
    );
    // And the next check is not refused.
    let (_, text) = said(&mut runix(
        dir,
        &["artifacts", "check", "--server", &address],
    ));
    assert!(text.contains("damaged"), "{text}");
}
