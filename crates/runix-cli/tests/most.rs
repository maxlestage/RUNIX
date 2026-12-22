//! The most the owner of a machine gives a job (`runix agent run --job-memory`…), with
//! the real server and a real agent: a job that limits nothing is held to it all the
//! same, one that asks for more waits for another machine and says why.
#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "cli-most-token-0123456789";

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
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    said
}

#[test]
fn a_job_gets_no_more_than_the_owner_of_the_machine_gives() {
    let dir = Folder(std::env::temp_dir().join(format!("runix-most-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        r#"jobs:
  greedy:
    runner: linux
    steps:
      - run: 'head -c 300000000 /dev/zero | tail > /dev/null'
      - run: echo "it had them"
  sober:
    runner: linux
    steps:
      - run: 'head -c 3000 /dev/zero | tail | wc -c'
  bigger:
    runner: linux
    resources: { memory: 512MB }
    steps:
      - run: echo here
"#,
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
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
    // A size that is not one is refused before anything starts.
    let refused = runix(&home)
        .args(["agent", "run", "--job-memory", "much", "--server", &address])
        .arg("--work")
        .arg(dir.0.join("work"))
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(why.contains("--job-memory: `much` is not a size"), "{why}");

    let _agent = Running(
        runix(&home)
            .args(["agent", "run", "--name", "box", "--job-memory", "128MB"])
            .args(["--server", &address, "--work"])
            .arg(dir.0.join("work"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &address])
            .current_dir(&app),
    );
    let started = Instant::now();
    let jobs = loop {
        let body = ureq::get(format!("{address}/api/v1/pipelines/1"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
        let pipeline: serde_json::Value = serde_json::from_str(&body).unwrap();
        let jobs = pipeline["jobs"].as_array().unwrap().clone();
        let over = |id: &str| {
            jobs.iter()
                .any(|job| job["id"] == id && job["state"]["state"] == "done")
        };
        if over("greedy") && over("sober") {
            break jobs;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{pipeline}");
        std::thread::sleep(Duration::from_millis(200));
    };
    let log = done(
        runix(&home)
            .args(["pipeline", "logs", "1", "--server", &address])
            .current_dir(&dir.0),
    );
    let job = |id: &str| jobs.iter().find(|job| job["id"] == id).unwrap();
    assert_eq!(job("sober")["state"]["detail"], "Passed", "{log}");
    assert_ne!(job("greedy")["state"]["detail"], "Passed", "{log}");
    assert!(!log.contains("out | it had them"), "{log}");
    assert!(log.contains("lack of memory"), "{log}");
    // Never given to that machine, and why.
    let waits = job("bigger").to_string();
    assert!(
        waits.contains(": a job gets 128 MB of memory at most there, this one asks for 512 MB"),
        "{waits}"
    );
}
