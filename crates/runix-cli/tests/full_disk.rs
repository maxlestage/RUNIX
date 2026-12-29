//! A server whose disk is full, for real: a file system of its own, of a few megabytes.
//! What does not fit is refused and leaves nothing; the job that sent it fails and says
//! why; what fits is kept, right after.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "cli-full-disk-token-0123456789";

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

fn environment<'a>(command: &'a mut Command, home: &Path) -> &'a mut Command {
    command
        .env("NO_COLOR", "1")
        .env("HOME", home)
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null())
}

/// `sh -c SCRIPT` where a file system can be mounted, that nothing else sees.
fn apart(script: &str) -> Command {
    let mut command = Command::new("unshare");
    command.args(["--user", "--map-root-user", "--mount", "sh", "-c", script]);
    command
}

#[test]
fn a_file_too_large_for_the_disk_of_the_server_is_told_and_leaves_nothing() {
    let dir = std::env::temp_dir().join(format!("runix-full-disk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir = Folder(dir);
    let (data, work, repo) = (dir.0.join("data"), dir.0.join("work"), dir.0.join("repo"));
    for folder in [&data, &work, &repo] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let mount = format!("mount -t tmpfs -o size=12m tmpfs '{}'", data.display());
    let can = apart(&mount).stdin(Stdio::null()).output();
    if !can.as_ref().is_ok_and(|out| out.status.success()) {
        return eprintln!("skipped: no file system can be mounted here: {can:?}");
    }
    let runix = env!("CARGO_BIN_EXE_runix");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = port.local_addr().unwrap();
    drop(port);
    let server = format!("http://{address}");
    let said = std::fs::File::create(dir.0.join("server.log")).unwrap();
    let serve = format!(
        "{mount} && exec '{runix}' server --listen {address} --data '{}'",
        data.display()
    );
    let _server = Running(
        environment(&mut apart(&serve), &dir.0)
            .stdout(said.try_clone().unwrap())
            .stderr(said)
            .spawn()
            .unwrap(),
    );
    let started = Instant::now();
    while std::net::TcpStream::connect(address).is_err() {
        let said = std::fs::read_to_string(dir.0.join("server.log")).unwrap();
        assert!(started.elapsed() < Duration::from_secs(60), "{said}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let _agent = Running(
        environment(&mut Command::new(runix), &dir.0)
            .args(["agent", "run", "--server", &server, "--work"])
            .arg(&work)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // Neither would be compressed. The second fits, but not beside what came of the first.
    let job = |megabytes: u32| {
        format!(
            "    runner: linux\n    steps:\n      - run: mkdir out && head -c {megabytes}000000 /dev/urandom > out/file\n      - artifact: {{ upload: out, name: dist }}\n"
        )
    };
    let workflow = format!(
        "jobs:\n  large:\n{}  small:\n    needs: large\n    when: always\n{}",
        job(30),
        job(6)
    );
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(repo.join(".runix/pipeline.yml"), workflow).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "one"],
    ] {
        let mut git = Command::new("git");
        git.args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"]);
        assert!(
            git.args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }
    let run = |args: &[&str]| {
        let mut command = Command::new(runix);
        let command = environment(&mut command, &dir.0).current_dir(&repo);
        let out = command.args(args).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned(),
        )
    };
    let started = Instant::now();
    let (passed, said) = run(&["pipeline", "submit", "--server", &server, "--wait"]);
    let (_, log) = run(&["pipeline", "logs", "1", "--server", &server]);
    assert!(!passed, "{said}{log}");
    // Known at once: not tried again and again.
    assert!(started.elapsed() < Duration::from_secs(60), "{said}{log}");
    assert!(said.contains("small passed"), "{said}{log}");
    assert!(!said.contains("large passed"), "{said}{log}");
    assert!(
        log.contains("artifacts not sent: refused (507)")
            && log.contains("the disk of the server is full"),
        "{log}"
    );
    assert!(
        log.contains("1 artifact sent to the server (1 file;"),
        "{log}"
    );
}
