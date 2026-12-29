//! A real server on a local port, real agents, real jobs from a real Git repository.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{self, JobState, PipelineView, Register, Source, Submit, Submitted};
use runix_runner::{Client, Config, Error};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "test-registration-token";

fn start(offline_after: Duration) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after,
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-data-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, runix_api::router(config)).await
        })
    });
    format!("http://{address}")
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn submit(server: &str, workflow: &str, source: Source) -> u64 {
    let mut response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.to_owned(),
            source,
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    response
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline
}

fn view(server: &str, id: u64) -> PipelineView {
    http()
        .get(format!("{server}{}", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

fn log(server: &str, id: u64, job: usize) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(protocol::Task { pipeline: id, job })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

fn state<'a>(view: &'a PipelineView, id: &str) -> &'a JobState {
    &view.jobs.iter().find(|j| j.id == id).unwrap().state
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-api-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A Git repository with one commit; returns its path and the commit.
fn repository(name: &str) -> (PathBuf, String) {
    let dir = temp(name);
    std::fs::write(dir.join("hello.txt"), "hello from git\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "first"]);
    let commit = git(&["rev-parse", "HEAD"]);
    (dir, commit)
}

fn profile(name: &str, platform: &str, caps: &[&str]) -> Profile {
    Profile {
        tags: Vec::new(),
        most: Default::default(),
        machine: Machine {
            gpus: 0,
            name: name.into(),
            platform: platform.into(),
            execution: "real".into(),
            architecture: "arm64".into(),
            os_version: String::new(),
            cpus: 4,
            memory: 8 << 30,
            disk_free: 50 << 30,
        },
        capabilities: caps
            .iter()
            .map(|&c| Capability {
                name: c.to_owned(),
                available: true,
                detail: "test".into(),
            })
            .collect(),
        simulators: Vec::new(),
        pools: runix_runner_agent::pools(platform, |n| caps.contains(&n)),
    }
}

fn client(server: &str, name: &str, profile: Profile) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
            token: TOKEN.into(),
            name: name.into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile,
            secret: None,
        })
        .unwrap();
    client
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out: {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn an_agent_runs_the_jobs_of_a_pipeline_for_real() {
    let server = start(Duration::from_secs(30));
    let (repo, commit) = repository("real");
    let work = temp("real-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "this-machine".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let os = std::env::consts::OS;
    let other = if os == "macos" { "windows" } else { "macos" };
    let workflow = format!(
        r#"
pipeline:
  name: remote
  jobs:
    build:
      runner: {os}
      steps:
        - checkout
        - run: cat hello.txt && echo "job $RUNIX_JOB of $RUNIX_PIPELINE"
    test:
      runner: {os}
      needs: [build]
      steps:
        - run: echo tested
    broken:
      runner: {os}
      steps:
        - run: exit 3
    after:
      runner: {os}
      needs: [broken]
      steps:
        - run: echo never
    elsewhere:
      runner: {other}
      steps:
        - run: echo never
"#
    );
    let id = submit(
        &server,
        &workflow,
        Source {
            repository: repo.display().to_string(),
            revision: commit,
        },
    );
    wait_until("the jobs of this machine", || {
        let v = view(&server, id);
        ["build", "test", "broken", "after"]
            .iter()
            .all(|j| matches!(state(&v, j), JobState::Done(_)))
    });
    let v = view(&server, id);
    assert_eq!(state(&v, "build"), &JobState::Done(Status::Passed));
    assert_eq!(state(&v, "test"), &JobState::Done(Status::Passed));
    assert_eq!(
        state(&v, "broken"),
        &JobState::Done(Status::Failed {
            step: 1,
            code: Some(3)
        })
    );
    assert_eq!(
        state(&v, "after"),
        &JobState::Done(Status::Skipped("broken did not pass".into()))
    );
    // No machine of that kind: it waits, and says why.
    let elsewhere = v.jobs.iter().find(|j| j.id == "elsewhere").unwrap();
    assert_eq!(elsewhere.state, JobState::Queued);
    let waiting = elsewhere.waiting.as_deref().unwrap();
    assert!(waiting.contains(other), "{waiting}");
    assert_eq!(v.outcome, None);
    assert_eq!(v.jobs[0].agent.as_deref(), Some("this-machine"));

    let build = log(&server, id, 0);
    assert!(build.contains("hello from git"), "{build}");
    assert!(build.contains("job build of remote"), "{build}");
    assert!(log(&server, id, 2).contains("exit code 3"));

    // The agent said what its machine uses, measured on it.
    let agents: Vec<protocol::AgentView> = serde_json::from_str(
        &http()
            .get(format!("{server}{}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .into_body()
            .read_to_string()
            .unwrap(),
    )
    .unwrap();
    let machine = agents[0].machine.clone().expect("measured by the agent");
    assert!(machine.memory_total > 0 && machine.memory_available <= machine.memory_total);
    assert!(machine.disk_total > 0 && machine.disk_available <= machine.disk_total);
    assert_eq!(machine.load.is_some(), cfg!(unix));

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    // The sources and working directories are gone.
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

#[test]
fn a_job_for_a_mac_only_goes_to_a_mac() {
    let server = start(Duration::from_secs(30));
    let linux = client(
        &server,
        "linux-box",
        profile("linux-box", "linux", &["git"]),
    );
    let mac = client(
        &server,
        "mac-mini",
        profile("mac-mini", "macos", &["git", "xcode", "ios_simulator"]),
    );
    let source = Source {
        repository: "unused".into(),
        revision: "HEAD".into(),
    };
    let workflow = r#"
jobs:
  ios:
    machine: { os: macos, pool: mac-ios }
    steps:
      - run: xcodebuild test
  lint:
    runner: linux
    steps:
      - run: cargo clippy
"#;
    let id = submit(&server, workflow, source);
    let given = linux.next().unwrap().expect("a job for linux");
    assert_eq!(given.job.id, "lint");
    assert!(linux.next().unwrap().is_none(), "linux got the Mac job");
    let given = mac.next().unwrap().expect("a job for the Mac");
    assert_eq!(given.job.id, "ios");
    let v = view(&server, id);
    assert_eq!(v.jobs[0].agent.as_deref(), Some("mac-mini"));
    assert_eq!(v.jobs[1].agent.as_deref(), Some("linux-box"));
}

#[test]
fn the_jobs_of_a_lost_agent_go_back_to_the_queue_when_their_retry_allows_it() {
    let server = start(Duration::from_secs(1));
    let source = Source {
        repository: "unused".into(),
        revision: "HEAD".into(),
    };
    let workflow = r#"
jobs:
  sturdy:
    runner: linux
    retry: { max: 1, on: [runner_lost] }
    steps:
      - run: echo again
  fragile:
    runner: linux
    steps:
      - run: echo once
"#;
    let id = submit(&server, workflow, source);
    let lost = client(&server, "lost", profile("lost", "linux", &["git"]));
    let a = lost.next().unwrap().unwrap();
    let b = lost.next();
    // Capacity 1: the second job waits for another agent.
    assert!(b.unwrap().is_none());
    assert_eq!(a.attempt, 1);
    std::thread::sleep(Duration::from_millis(1600));
    let alive = client(&server, "alive", profile("alive", "linux", &["git"]));
    // The other job of the queue first, then the one given back.
    let mut given = Vec::new();
    while let Some(job) = alive.next().unwrap() {
        given.push((job.job.id.clone(), job.attempt));
        let result = runix_executor::JobResult {
            id: job.job.id.clone(),
            status: Status::Passed,
            attempts: 1,
            duration: Duration::ZERO,
            log: None,
            artifacts: Vec::new(),
            tests: Vec::new(),
            coverage: None,
            findings: None,
            mutants: None,
            outputs: Default::default(),
            measures: None,
            cache: None,
            usage: None,
            toolchains: Vec::new(),
            images: Vec::new(),
            clean: false,
        };
        alive.finish(job.task, result).unwrap();
    }
    let v = view(&server, id);
    let lost_job = &a.job.id;
    if lost_job == "sturdy" {
        assert!(given.contains(&("sturdy".into(), 2)), "{given:?}");
        assert_eq!(state(&v, "sturdy"), &JobState::Done(Status::Passed));
    } else {
        assert_eq!(
            state(&v, "fragile"),
            &JobState::Done(Status::Unavailable("agent lost stopped answering".into()))
        );
    }
    let text = log(&server, id, if lost_job == "sturdy" { 0 } else { 1 });
    assert!(text.contains("agent lost stopped answering"), "{text}");
    // The lost agent is told the server does not know its job any more.
    assert!(matches!(
        lost.finish(
            a.task,
            runix_executor::JobResult {
                id: lost_job.clone(),
                status: Status::Passed,
                attempts: 1,
                duration: Duration::ZERO,
                log: None,
                artifacts: Vec::new(),
                tests: Vec::new(),
                coverage: None,
                findings: None,
                mutants: None,
                outputs: Default::default(),
                measures: None,
                cache: None,
                usage: None,
                toolchains: Vec::new(),
                images: Vec::new(),
                clean: false,
            }
        ),
        Err(Error::Refused(409, _))
    ));
}

#[test]
fn nothing_works_without_a_token() {
    let server = start(Duration::from_secs(30));
    let mut stranger = Client::new(&server);
    let refused = stranger.register(&Register {
        token: "wrong".into(),
        name: "stranger".into(),
        capacity: 1,
        organisations: Vec::new(),
        projects: Vec::new(),
        profile: profile("stranger", "linux", &[]),
        secret: None,
    });
    assert!(
        matches!(refused, Err(Error::Refused(401, _))),
        "{refused:?}"
    );
    // An agent that did not register is unknown.
    let response = http()
        .post(format!("{server}{}", protocol::NEXT))
        .header("Authorization", "Bearer made-up")
        .send_json(serde_json::json!({}))
        .unwrap();
    assert_eq!(response.status(), 401);
    // Submitting needs a token of the server.
    let response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .send_json(serde_json::json!({
            "workflow": "jobs: {}",
            "source": { "repository": "x", "revision": "y" }
        }))
        .unwrap();
    assert_eq!(response.status(), 401);
    // An invalid workflow is refused, with every problem.
    let response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({
            "workflow": "jobs:\n  a:\n    needs: [ghost]\n",
            "source": { "repository": "x", "revision": "y" }
        }))
        .unwrap();
    assert_eq!(response.status(), 422);
}

/// A server on the database at `url`, reloading what it holds.
fn start_on(url: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-data-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let url = url.to_owned();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let db = runix_db::Db::connect(&url).await.unwrap();
            let app = runix_api::open(config, db).await.unwrap();
            ready.send(()).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        })
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    format!("http://{address}")
}

#[test]
fn a_server_that_restarts_carries_on_where_it_was() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let first = start_on(&postgres.url);
    let mut agent = Client::new(&first);
    let registered = agent
        .register(&Register {
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile("builder", "linux", &["git"]),
            secret: None,
        })
        .unwrap();
    let workflow = "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n  test:\n    runner: linux\n    needs: [build]\n    steps:\n      - run: make test\n";
    let source = Source {
        repository: "https://example.org/app.git".into(),
        revision: "abc123".into(),
    };
    let id = submit(&first, workflow, source.clone());
    let build = agent.next().unwrap().unwrap();
    assert_eq!(build.job.id, "build");
    agent
        .lines(
            build.task,
            &[protocol::Line {
                stream: runix_executor::Stream::Stdout,
                text: "compiling app".into(),
                at: None,
            }],
        )
        .unwrap();

    // Another server process on the same database: it reloads everything.
    let second = start_on(&postgres.url);
    let v = view(&second, id);
    assert_eq!(state(&v, "build"), &JobState::Running);
    assert_eq!(v.jobs[0].agent.as_deref(), Some("builder"));
    assert_eq!(state(&v, "test"), &JobState::Queued);
    assert!(log(&second, id, 0).contains("compiling app"));

    // The agent keeps its credentials, and its job.
    let agent = Client::resume(&second, &registered.secret);
    let passed = |id: &str| runix_executor::JobResult {
        id: id.into(),
        status: Status::Passed,
        attempts: 1,
        duration: Duration::ZERO,
        log: None,
        artifacts: Vec::new(),
        tests: Vec::new(),
        coverage: None,
        findings: None,
        mutants: None,
        outputs: Default::default(),
        measures: None,
        cache: None,
        usage: None,
        toolchains: Vec::new(),
        images: Vec::new(),
        clean: false,
    };
    agent.finish(build.task, passed("build")).unwrap();
    let test = agent.next().unwrap().expect("the next job");
    assert_eq!((test.job.id.as_str(), test.attempt), ("test", 1));
    agent.finish(test.task, passed("test")).unwrap();

    // Once the log is packed, and what is asked of it known, a server that starts leaves it
    // in the database.
    let packed = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = runix_db::Db::connect(&postgres.url).await.unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let some = db.read_pipelines().await.unwrap().next().await.unwrap();
            if let Some(packed) = &some.unwrap()[0].packed[0]
                && packed.data.is_none()
            {
                break packed.clone();
            }
            assert!(Instant::now() < until, "the log of build is not packed");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    assert!(packed.said.is_some());

    // And a third one sees the end, and numbers the next pipeline after it.
    let third = start_on(&postgres.url);
    let v = view(&third, id);
    assert_eq!(v.outcome, Some(runix_executor::Outcome::Passed));
    // The log of a job that ended is kept compressed, and read back the same.
    assert!(log(&third, id, 0).contains("compiling app"));
    let stored = tokio::runtime::Runtime::new().unwrap().block_on(async {
        runix_db::Db::connect(&postgres.url)
            .await
            .unwrap()
            .pipelines()
            .await
            .unwrap()
    });
    let packed = stored[0].packed[0]
        .as_ref()
        .expect("the log of build, packed");
    assert!(packed.lines >= 1 && packed.stored > 0, "{packed:?}");
    assert_eq!(stored[0].jobs[0].1, [], "kept twice");
    assert_eq!(packed.open().unwrap().len(), packed.lines);
    assert_eq!(submit(&third, workflow, source), id + 1);
    let mut response = http()
        .get(format!("{third}{}", protocol::AGENTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let agents: Vec<protocol::AgentView> = response.body_mut().read_json().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].name, "builder");

    // Its health checks the database for real: up, then gone.
    let health = |server: &str| {
        let mut r = http()
            .get(format!("{server}{}", protocol::HEALTH))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        let code = r.status().as_u16();
        (code, r.body_mut().read_json::<protocol::Health>().unwrap())
    };
    let (code, h) = health(&third);
    assert_eq!((code, h.status.as_str()), (200, "ok"), "{h:?}");
    let db = h.checks.iter().find(|c| c.service == "database").unwrap();
    assert!(db.detail.starts_with("PostgreSQL answered"), "{db:?}");
    // Of a server that has just started, nobody read the log yet.
    let fourth = start_on(&postgres.url);
    drop(postgres);
    let unread = http()
        .get(format!("{fourth}{}/{id}/jobs/0/log", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(unread.status().as_u16(), 503);
    assert!(log(&third, id, 0).contains("compiling app"), "read before");
    let (code, h) = health(&third);
    assert_eq!((code, h.status.as_str()), (503, "degraded"), "{h:?}");
    assert!(
        !h.checks
            .iter()
            .find(|c| c.service == "database")
            .unwrap()
            .ok
    );
}

#[test]
fn a_pipeline_whose_jobs_allowed_to_fail_failed_still_passes() {
    let server = start(Duration::from_secs(30));
    let (repo, commit) = repository("allowed");
    let work = temp("allowed-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "this-machine".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let os = std::env::consts::OS;
    let workflow = format!(
        r#"
jobs:
  test:
    runner: {os}
    matrix:
      channel: [stable, nightly]
      exclude: [{{ channel: stable }}]
      include: [{{ channel: beta }}]
      allow_failures: [{{ channel: nightly }}]
    steps:
      - run: test "${{{{ matrix.channel }}}}" != nightly
  lint:
    runner: {os}
    allow_failure: true
    steps:
      - run: exit 3
  report:
    runner: {os}
    needs: [test, lint]
    steps:
      - run: echo reported
"#
    );
    let id = submit(
        &server,
        &workflow,
        Source {
            repository: repo.display().to_string(),
            revision: commit,
        },
    );
    wait_until("the pipeline", || view(&server, id).outcome.is_some());
    let v = view(&server, id);
    let jobs: Vec<(&str, bool)> = v
        .jobs
        .iter()
        .map(|j| (j.id.as_str(), j.allow_failure))
        .collect();
    assert_eq!(
        jobs,
        [
            ("test (nightly)", true),
            ("test (beta)", false),
            ("lint", true),
            ("report", false)
        ]
    );
    assert!(matches!(
        state(&v, "test (nightly)"),
        JobState::Done(Status::Failed { .. })
    ));
    assert!(matches!(
        state(&v, "lint"),
        JobState::Done(Status::Failed { .. })
    ));
    assert_eq!(state(&v, "report"), &JobState::Done(Status::Passed));
    assert_eq!(v.outcome, Some(runix_executor::Outcome::Passed));
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

#[test]
fn fast_finish_ends_a_pipeline_and_its_agent_stops_what_still_runs() {
    let server = start(Duration::from_secs(30));
    let (repo, commit) = repository("fast-finish");
    let work = temp("fast-finish-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "this-machine".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let os = std::env::consts::OS;
    let workflow = format!(
        r#"
pipeline:
  fast_finish: true
  jobs:
    slow:
      runner: {os}
      allow_failure: true
      steps:
        - run: sleep 60
    quick:
      runner: {os}
      steps:
        - run: sleep 1 && echo done
"#
    );
    let started = Instant::now();
    let id = submit(
        &server,
        &workflow,
        Source {
            repository: repo.display().to_string(),
            revision: commit,
        },
    );
    wait_until("the pipeline", || view(&server, id).outcome.is_some());
    assert!(started.elapsed() < Duration::from_secs(30));
    let v = view(&server, id);
    assert_eq!(v.outcome, Some(runix_executor::Outcome::Passed));
    assert_eq!(state(&v, "quick"), &JobState::Done(Status::Passed));
    assert_eq!(
        state(&v, "slow"),
        &JobState::Done(Status::Cancelled(runix_executor::FAST_FINISH.into()))
    );
    // The agent stops it, and says so.
    wait_until("the agent stops the slow job", || {
        log(&server, id, 0).contains("the agent stopped it")
    });
    assert!(started.elapsed() < Duration::from_secs(40));
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

#[test]
fn the_log_of_an_agent_says_what_it_said_and_what_became_of_it() {
    let server = start(Duration::from_secs(1));
    let edge = client(&server, "edge", profile("edge", "linux", &["git"]));
    edge.heartbeat_with(
        Vec::new(),
        None,
        vec![protocol::Line {
            stream: runix_executor::Stream::Stdout,
            text: "warning: the disk is almost full".into(),
            at: None,
        }],
    )
    .unwrap();
    // Silent for longer than the server waits: offline; then heard again.
    std::thread::sleep(Duration::from_millis(1600));
    let other = client(&server, "other", profile("other", "linux", &["git"]));
    assert!(other.next().unwrap().is_none());
    edge.heartbeat(Vec::new(), None).unwrap();

    let text = |query: &str| {
        let mut r = http()
            .get(format!("{server}{}/edge/log{query}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        assert_eq!(r.status(), 200);
        r.body_mut().read_to_string().unwrap()
    };
    let log = text("");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 4, "{log}");
    assert!(
        lines[0].starts_with("runix | registered as agent-1: linux "),
        "{log}"
    );
    assert_eq!(lines[1], "  out | warning: the disk is almost full");
    assert!(
        lines[2].starts_with("runix | offline: not heard from for "),
        "{log}"
    );
    assert_eq!(lines[3], "runix | back online");
    // Its warnings only; as JSON.
    assert_eq!(
        text("?level=warning"),
        "  out | warning: the disk is almost full\n"
    );
    let entry: protocol::LogEntry =
        serde_json::from_str(text("?format=jsonl").lines().nth(1).unwrap()).unwrap();
    assert_eq!((entry.number, entry.level.as_str()), (2, "warning"));
    assert!(entry.at.is_some(), "dated when received");
}
