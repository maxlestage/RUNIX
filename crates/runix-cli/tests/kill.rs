//! The validation of the resilience of the server: the binary, on PostgreSQL, killed
//! (SIGKILL, nothing flushed, nothing said) while a real agent runs a pipeline, twice,
//! and started again. Every job comes back to a consistent state: none lost, none run
//! twice, each line of each log once, the artifact whole, the store sound.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{JobState, PipelineView};

const TOKEN: &str = "kill-test-token-0123456789";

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

fn folder(name: &str) -> Folder {
    let dir = std::env::temp_dir().join(format!("runix-kill-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Folder(dir)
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

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into()
}

/// The server on `listen`, on the database, answering.
fn serve(listen: &str, database: &str, data: &Path) -> Child {
    try_serve(listen, database, data).unwrap_or_else(|said| panic!("the server ended: {said}"))
}

/// The same; what it said when it ended instead.
fn try_serve(listen: &str, database: &str, data: &Path) -> Result<Child, String> {
    let said = data.with_extension("log");
    let log = std::fs::File::create(&said).unwrap();
    let mut server = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["server", "--listen", listen, "--data"])
            .arg(data)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_DATABASE_URL", database)
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while http()
        .get(format!("http://{listen}/health"))
        .call()
        .map_or(true, |r| r.status() != 200)
    {
        let said = || std::fs::read_to_string(&said).unwrap_or_default();
        if server.0.try_wait().unwrap().is_some() {
            return Err(said());
        }
        assert!(
            Instant::now() < deadline,
            "the server never answered: {}",
            said()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(server)
}

fn text(server: &str, path: &str) -> Option<String> {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .ok()
        .filter(|r| r.status() == 200)
        .and_then(|mut r| r.body_mut().read_to_string().ok())
}

/// Waits until `what` gives something.
fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_server_killed_twice_during_a_pipeline_loses_nothing_and_runs_nothing_twice() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let folder = folder("server");
    let dir = &folder.0;
    let data = dir.join("data");
    // The same port all along: another program may take it before the server does, and then
    // it is another one.
    let (listen, first) = loop {
        let listen = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .to_string();
        match try_serve(&listen, &postgres.url, &data) {
            Ok(first) => break (listen, first),
            Err(said) => assert!(said.contains("in use"), "the server ended: {said}"),
        }
    };
    let server = format!("http://{listen}");

    // Three jobs: one quick, one that writes 30 lines over some seconds and keeps an
    // artifact, one that needs it. Each writes a mark where it ran, once a run. The long
    // one waits after its 20th line until the test has killed the server a second time:
    // however slow the machine, no server is killed while it hands out the job after (it
    // would be given to an agent that never got it).
    let go = dir.join("go");
    let marks = dir.join("marks");
    std::fs::create_dir_all(&marks).unwrap();
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    let mark = |job: &str| format!("echo ran >> {}/{job}", marks.display());
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  quick:\n    runner: {os}\n    steps:\n      - run: {}\n      - run: echo quick done\n  long:\n    runner: {os}\n    steps:\n      - run: {}\n      - run: for i in $(seq 1 30); do echo line $i of the long job; sleep 0.25; while [ $i = 20 ] && [ -d {} ] && [ ! -f {} ]; do sleep 0.1; done; done\n      - run: mkdir out && echo built > out/app.txt\n      - artifact: {{ upload: out, name: dist }}\n  after:\n    runner: {os}\n    needs: [long]\n    steps:\n      - run: {}\n      - run: echo after the long job\n",
            mark("quick"),
            mark("long"),
            dir.display(),
            go.display(),
            mark("after"),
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
    let work = dir.join("work");
    let (ok, said) = runix(
        dir,
        &[
            "agent",
            "register",
            "--server",
            &server,
            "--name",
            "box",
            "--capacity",
            "2",
            "--work",
            work.to_str().unwrap(),
        ],
    );
    assert!(ok, "{said}");
    let _agent = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args([
                "agent",
                "run",
                "--server",
                &server,
                "--capacity",
                "2",
                "--work",
            ])
            .arg(&work)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // Sent by someone who waits for its end, whatever happens to the server.
    let waits = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["pipeline", "submit", "--wait", "--server", &server])
        .current_dir(&app)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Killed while the long job writes, with no warning; started again on the same
    // address, database and folder. Then killed again, later in the same job.
    let log = "/api/v1/pipelines/1/jobs/1/log";
    until("the long job never started", || {
        text(&server, log).filter(|l| l.contains("line 4 of the long job"))
    });
    drop(first);
    assert!(text(&server, "/api/v1/pipelines/1").is_none());
    std::thread::sleep(Duration::from_millis(700));
    let second = serve(&listen, &postgres.url, &data);
    until("the long job did not go on", || {
        text(&server, log).filter(|l| l.contains("line 16 of the long job"))
    });
    drop(second);
    std::fs::write(&go, "").unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let _third = serve(&listen, &postgres.url, &data);

    // It ends, passed, on the server started last.
    let view = until("the pipeline never ended", || {
        let view: PipelineView =
            serde_json::from_str(&text(&server, "/api/v1/pipelines/1")?).ok()?;
        view.outcome.is_some().then_some(view)
    });
    assert_eq!(
        view.outcome,
        Some(runix_executor::Outcome::Passed),
        "{view:?}"
    );
    let waited = waits.wait_with_output().unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&waited.stdout),
        String::from_utf8_lossy(&waited.stderr)
    );
    assert_eq!(waited.status.code(), Some(0), "{said}");
    for line in [
        "the server does not answer",
        "the server answers again",
        "pipeline #1 passed",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    // Each job passed at its first attempt, on the agent that had it: none was lost,
    // none given again.
    assert_eq!(view.jobs.len(), 3);
    for job in &view.jobs {
        assert_eq!(job.state, JobState::Done(Status::Passed), "{job:?}");
        assert_eq!(job.attempts, 1, "{job:?}");
        assert_eq!(job.agent.as_deref(), Some("box"), "{job:?}");
        // And ran once on its machine.
        let ran = std::fs::read_to_string(marks.join(&job.id)).unwrap();
        assert_eq!(ran, "ran\n", "{}", job.id);
    }
    // Each line of the long job once, in order: those written while the server was
    // dead too.
    let long = text(&server, log).unwrap();
    let mut last = 0;
    for i in 1..=30 {
        let wanted = format!("line {i} of the long job");
        let found: Vec<usize> = long
            .lines()
            .enumerate()
            .filter(|(_, l)| l.ends_with(&wanted))
            .map(|(n, _)| n)
            .collect();
        assert_eq!(found.len(), 1, "{wanted}: {long}");
        assert!(found[0] > last || i == 1, "{wanted} out of order: {long}");
        last = found[0];
    }
    // What needed the long job ran after it, and its artifact is whole.
    let after = &view.jobs[2];
    assert!(after.started_at >= view.jobs[1].ended_at, "{view:?}");
    assert_eq!(view.jobs[1].artifacts.len(), 1, "{view:?}");
    assert_eq!(
        text(&server, "/api/v1/pipelines/1/jobs/1/artifacts/dist/app.txt").as_deref(),
        Some("built\n")
    );
    // The store and the database agree, and nothing is left to deliver.
    let (ok, said) = runix(dir, &["artifacts", "check", "--server", &server]);
    assert!(ok, "{said}");
    assert!(
        said.contains("every one there and as its SHA-256 says"),
        "{said}"
    );
    let queue = work.join("queue");
    until("the agent kept a result it had delivered", || {
        std::fs::read_dir(&queue)
            .map_or(true, |d| d.count() == 0)
            .then_some(())
    });
}
