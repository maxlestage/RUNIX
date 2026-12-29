//! Ctrl-C and `SIGTERM`, with the real program: what a job started ends too, once it put
//! things in order, and the jobs of an agent go back to the server at once.
#![cfg(unix)]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "token-of-the-tests-of-interruptions";

/// A job whose program takes half a second to put things in order when it is asked to end,
/// with another one behind it.
const JOB: &str = "sleep 797 &\ntrap 'sleep 0.5; echo tidied; exit 1' TERM\necho begins\nwhile :; do sleep 0.1; done\n";

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn runix(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_runix"));
    cmd.current_dir(dir)
        .env("RUNIX_TOKEN", TOKEN)
        .env("HOME", dir.join("home"))
        .env("NO_COLOR", "1")
        // There, the log of a job comes whole at its end.
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITLAB_CI");
    cmd
}

fn project(name: &str, more: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-interrupt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(dir.join("job.sh"), JOB).unwrap();
    let os = std::env::consts::OS;
    let step = format!(
        "    runner: {os}\n{more}    steps:\n      - checkout\n      - run: echo $$ > \"{}/pid\"; sh job.sh\n",
        dir.display()
    );
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  first:\n{step}  after:\n    runner: {os}\n    needs: [first]\n    steps: [{{ run: echo never }}]\n"
        ),
    )
    .unwrap();
    dir
}

fn tell(child: &Child, signal: libc::c_int) {
    // SAFETY: kill only sends a signal, here to a process this test started.
    unsafe { libc::kill(child.id().try_into().unwrap(), signal) };
}

/// Whether the group of the step still has a process that runs.
fn runs(dir: &Path) -> bool {
    let pid = std::fs::read_to_string(dir.join("pid")).unwrap();
    let out = Command::new("ps")
        .args(["-A", "-o", "pgid=", "-o", "stat="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some(pid.trim()) && words.next().is_some_and(|s| !s.starts_with('Z'))
    })
}

fn until(what: &str, mut done: impl FnMut() -> bool) -> Duration {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(60), "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
    began.elapsed()
}

#[test]
fn an_interrupted_run_leaves_nothing_running() {
    let dir = project("local", "");
    let said = dir.join("said.txt");
    let mut run = Running(
        runix(&dir)
            .args(["pipeline", "run"])
            .stdout(std::fs::File::create(&said).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let text = || std::fs::read_to_string(&said).unwrap();
    until("the job begins", || text().contains("begins"));
    assert!(runs(&dir));
    tell(&run.0, libc::SIGINT);
    let ended = run.0.wait().unwrap();
    assert_eq!(ended.code(), Some(130), "{}", text());
    assert!(!runs(&dir), "{}", text());
    for line in [
        "tidied",
        "cancelled: stopped",
        "pipeline interrupted · run #1",
    ] {
        assert!(text().contains(line), "{line}: {}", text());
    }
    assert!(!text().contains("│ never"), "{}", text());
    let record = std::fs::read_to_string(dir.join(".runix/runs/1/run.json")).unwrap();
    assert!(record.contains("interrupted"), "{record}");
    let _ = std::fs::remove_dir_all(dir);
}

/// `runix pipeline run | tee log`: Ctrl-C ends `tee` too.
#[test]
fn a_run_nobody_reads_any_more_goes_on_to_its_end() {
    // Until it begins, its output is read; then no more.
    let begun = |dir: &Path| {
        let mut run = Running(
            runix(dir)
                .args(["pipeline", "run"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut lines = std::io::BufReader::new(run.0.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().contains("begins")));
        drop((lines, run.0.stderr.take()));
        run
    };
    let record = |dir: &Path| std::fs::read_to_string(dir.join(".runix/runs/1/run.json")).unwrap();

    let dir = project("unread", "");
    let mut run = begun(&dir);
    tell(&run.0, libc::SIGINT);
    assert_eq!(run.0.wait().unwrap().code(), Some(130));
    assert!(!runs(&dir));
    assert!(record(&dir).contains("interrupted"), "{}", record(&dir));
    let _ = std::fs::remove_dir_all(dir);

    // Nor is it stopped by what it says to nobody.
    let dir = project("unheard", "");
    let more = "echo begins\nsleep 1\nfor n in 1 2 3; do echo $n; done\necho done > \"$1\"\n";
    std::fs::write(dir.join("job.sh"), more).unwrap();
    let workflow = dir.join(".runix/pipeline.yml");
    let text = std::fs::read_to_string(&workflow).unwrap();
    let to = dir.join("ended");
    let text = text.replace("sh job.sh", &format!("sh job.sh {}", to.display()));
    std::fs::write(&workflow, text).unwrap();
    let mut run = begun(&dir);
    assert_eq!(run.0.wait().unwrap().code(), Some(0));
    assert!(to.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_jobs_of_an_agent_told_to_stop_go_back_at_once() {
    let dir = project("agent", "    retry: { max: 2, on: [runner_lost] }\n");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", ".runix", "job.sh"]);
    git(&["commit", "--quiet", "-m", "job"]);
    let mut server = Running(
        runix(&dir)
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("data"))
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
        .unwrap()
        .to_owned();
    let submitted = runix(&dir)
        .args(["pipeline", "submit", "--server", &address])
        .status()
        .unwrap();
    assert!(submitted.success());
    let mut agent = Running(
        runix(&dir)
            .args(["agent", "run", "--name", "box", "--server", &address])
            .arg("--work")
            .arg(dir.join("work"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let log = || {
        let out = runix(&dir)
            .args(["pipeline", "logs", "1", "--server", &address])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    until("the job begins", || log().contains("begins"));
    tell(&agent.0, libc::SIGTERM);
    let took = until("the job goes back", || {
        log().contains("agent box was stopped: the job goes back to the queue")
    });
    // Not once the server had not heard from the agent for 30 s.
    assert!(took < Duration::from_secs(15), "{took:?}");
    assert!(log().contains("tidied"), "{}", log());
    assert!(agent.0.wait().unwrap().success());
    assert!(!runs(&dir));
    let _ = std::fs::remove_dir_all(dir);
}
