//! Recovery: a server that stops and comes back while an agent runs a job, and reports
//! sent again, received once.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::{JobResult, Status, Stream};
use runix_runner::protocol::{
    self, JobState, Line, PipelineView, Register, Source, Submit, Submitted,
};
use runix_runner::{Client, Error};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "recovery-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-recovery-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config() -> runix_api::Config {
    // A folder for each server: the tests run beside each other.
    static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = MADE.fetch_add(1, Ordering::Relaxed);
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(&format!("data-{number}")),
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
    }
}

/// A server on `address`, on the database at `database` if any; it stops (its
/// connections closed, its port free) when the sender is dropped or used.
fn start_at(address: &str, database: Option<&str>) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind(address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let bound = listener.local_addr().unwrap().to_string();
    let database = database.map(str::to_owned);
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(async {
            match database {
                Some(url) => {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config(), db).await.unwrap()
                }
                None => runix_api::router(config()),
            }
        });
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        });
        ready.send(()).unwrap();
        let _ = stopped.recv();
        // Every task stops with the runtime: the server is gone, as if killed.
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    (bound, stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn submit(server: &str, workflow: &str, source: &Source) -> u64 {
    http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
            source: source.clone(),
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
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

fn log(server: &str, id: u64) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(protocol::Task {
                pipeline: id,
                job: 0
            })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

fn line(text: &str) -> Line {
    Line {
        stream: Stream::Stdout,
        text: text.into(),
        at: None,
    }
}

fn passed() -> JobResult {
    JobResult {
        id: "build".into(),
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
}

#[test]
fn reports_sent_again_are_received_once() {
    let (address, _server) = start_at("127.0.0.1:0", None);
    let server = format!("http://{address}");
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: Profile {
                tags: Vec::new(),
                most: Default::default(),
                machine: Machine {
                    gpus: 0,
                    name: "builder".into(),
                    platform: "linux".into(),
                    execution: "real".into(),
                    architecture: "x86_64".into(),
                    os_version: String::new(),
                    cpus: 2,
                    memory: 4 << 30,
                    disk_free: 20 << 30,
                },
                capabilities: vec![Capability {
                    name: "git".into(),
                    available: true,
                    detail: "test".into(),
                }],
                simulators: Vec::new(),
                pools: runix_runner_agent::pools("linux", |n| n == "git"),
            },
            secret: None,
        })
        .unwrap();
    let source = Source {
        repository: "https://example.org/app.git".into(),
        revision: "abc123".into(),
    };
    let id = submit(
        &server,
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n",
        &source,
    );
    let job = agent.next().unwrap().expect("a job");
    assert_eq!(job.attempt, 1);

    // A batch sent twice (its answer lost), then one that overlaps it.
    agent
        .lines_from(job.task, 1, 0, &[line("one"), line("two")])
        .unwrap();
    agent
        .lines_from(job.task, 1, 0, &[line("one"), line("two")])
        .unwrap();
    agent
        .lines_from(job.task, 1, 1, &[line("two"), line("three")])
        .unwrap();
    let text = log(&server, id);
    for word in ["one", "two", "three"] {
        assert_eq!(
            text.lines().filter(|l| l.ends_with(word)).count(),
            1,
            "{word}: {text}"
        );
    }

    // The result, twice: received once, and the second is not an error.
    agent.report(job.task, 1, passed(), Vec::new()).unwrap();
    agent.report(job.task, 1, passed(), Vec::new()).unwrap();
    agent.lines_from(job.task, 1, 2, &[line("three")]).unwrap();
    let v = view(&server, id);
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed));
    assert_eq!(v.jobs[0].attempts, 1);
    // Another attempt than the one that ran is not this agent's to report.
    assert!(matches!(
        agent.report(job.task, 2, passed(), Vec::new()),
        Err(Error::Refused(409, _))
    ));
}

#[test]
fn a_job_survives_its_server_stopping_and_coming_back() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_at("127.0.0.1:0", Some(&postgres.url));
    let server = format!("http://{address}");

    let repo = temp("repo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;
    let id = submit(
        &server,
        &format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: for i in $(seq 1 20); do echo line $i; sleep 0.1; done\n      - run: mkdir -p out && echo built > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
        ),
        &source,
    );

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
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

    // The job prints; the server stops in the middle, and stays away until the job
    // has ended.
    let started = Instant::now();
    while !log(&server, id).contains("line 3") {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(first);
    std::thread::sleep(Duration::from_secs(4));
    assert!(
        http()
            .get(format!("{server}/api/v1/health"))
            .call()
            .is_err(),
        "the server is down"
    );

    // Back on the same database: the agent delivers what waited, once.
    let _second = start_at(&address, Some(&postgres.url));
    let started = Instant::now();
    let v = loop {
        let v = view(&server, id);
        if v.outcome.is_some() {
            break v;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{v:?}");
    assert_eq!(v.jobs[0].attempts, 1);
    assert_eq!(v.jobs[0].agent.as_deref(), Some("machine-a"));
    assert_eq!(v.jobs[0].artifacts.len(), 1, "{v:?}");
    let text = log(&server, id);
    for i in 1..=20 {
        let wanted = format!("line {i}");
        assert_eq!(
            text.lines().filter(|l| l.ends_with(&wanted)).count(),
            1,
            "{wanted}: {text}"
        );
    }
    // How long it ran, from its start, kept by the first server, to its end, known by
    // the second: a restart in the middle loses neither.
    let metrics = http()
        .get(format!("{server}/metrics"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .into_body()
        .read_to_string()
        .unwrap();
    let sample = |series: &str| -> Option<f64> {
        metrics
            .lines()
            .find_map(|l| l.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
    };
    let ran = "{result=\"passed\",execution=\"real\"}";
    assert_eq!(
        sample(&format!("runix_job_duration_seconds_count{ran}")),
        Some(1.0),
        "{metrics}"
    );
    let took = sample(&format!("runix_job_duration_seconds_sum{ran}")).unwrap();
    assert!(took >= 2.0, "{took}");
    assert_eq!(
        sample("runix_pipeline_duration_seconds_count{outcome=\"passed\"}"),
        Some(1.0)
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

#[test]
fn named_tokens_outlive_their_server() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_at("127.0.0.1:0", Some(&postgres.url));
    let server = format!("http://{address}");
    let make = |name: &str| -> String {
        let mut r = http()
            .post(format!("{server}{}", protocol::TOKENS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(serde_json::json!({ "name": name, "role": "developer" }))
            .unwrap();
        assert_eq!(r.status().as_u16(), 201);
        r.body_mut().read_json::<serde_json::Value>().unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let kept = make("kept");
    let revoked = make("revoked");
    let r = http()
        .delete(format!("{server}{}/revoked", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    first.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(300));

    let (address, _second) = start_at(&address, Some(&postgres.url));
    let server = format!("http://{address}");
    let whoami = |token: &str| {
        http()
            .get(format!("{server}{}", protocol::WHOAMI))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap()
    };
    let mut r = whoami(&kept);
    assert_eq!(r.status().as_u16(), 200);
    let me: serde_json::Value = r.body_mut().read_json().unwrap();
    assert_eq!(
        (&me["name"], &me["role"]),
        (&serde_json::json!("kept"), &serde_json::json!("developer"))
    );
    assert_eq!(whoami(&revoked).status().as_u16(), 401);
}

#[test]
fn an_approval_outlives_its_server() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_at("127.0.0.1:0", Some(&postgres.url));
    let server = format!("http://{address}");
    let source = Source {
        repository: "https://example.org/app.git".into(),
        revision: "0123456789abcdef0123456789abcdef01234567".into(),
    };
    // deploy waits for an approval; check waits for deploy.
    let id = submit(
        &server,
        "jobs:\n  deploy:\n    runner: linux\n    manual: true\n    steps:\n      - run: echo deployed\n  check:\n    runner: linux\n    depends_on: [deploy]\n    steps:\n      - run: echo checked\n",
        &source,
    );
    assert_eq!(
        view(&server, id).jobs[0].state,
        JobState::Done(Status::WaitingApproval)
    );
    let r = http()
        .post(format!("{server}{}/jobs/0/approve", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 200);
    let v = view(&server, id);
    assert_eq!(v.jobs[0].state, JobState::Queued, "{v:?}");
    assert_eq!(v.jobs[1].state, JobState::Queued, "{v:?}");
    first.send(()).unwrap();

    // The server comes back on its database: the approval is still there, the jobs
    // still queued, not waiting again.
    let (address, _second) = start_at("127.0.0.1:0", Some(&postgres.url));
    let server = format!("http://{address}");
    // Its jobs looked at again (resuming it settles them): the approval holds.
    let r = http()
        .post(format!("{server}{}/resume", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 200);
    let v = view(&server, id);
    assert_eq!(v.jobs[0].state, JobState::Queued, "{v:?}");
    assert_eq!(v.jobs[1].state, JobState::Queued, "{v:?}");
    assert_eq!(v.outcome, None);
}

#[test]
fn an_agent_stopped_while_its_server_is_away_delivers_its_result_when_it_starts_again() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_at("127.0.0.1:0", Some(&postgres.url));
    let server = format!("http://{address}");

    let repo = temp("queue-repo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;
    let id = submit(
        &server,
        &format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: for i in $(seq 1 20); do echo line $i; sleep 0.1; done\n      - run: mkdir -p out && echo built > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
        ),
        &source,
    );

    // An agent that keeps its identity in its folder, as `runix agent run` does.
    let work = temp("queue-work");
    let identity = work.join(runix_runner::IDENTITY);
    let config = runix_runner::Config {
        server: server.clone(),
        token: TOKEN.into(),
        name: "machine-a".into(),
        capacity: 1,
        work: work.clone(),
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
    };
    let profile = runix_runner_agent::detect(&work);
    let said = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let run = |stop: Arc<AtomicBool>| {
        let (config, profile, identity, said) = (
            config.clone(),
            profile.clone(),
            identity.clone(),
            said.clone(),
        );
        std::thread::spawn(move || {
            let say = |text: &str| said.lock().unwrap().push(text.to_owned());
            runix_runner::serve_kept(&config, &profile, &identity, &stop, &say)
        })
    };
    let stop = Arc::new(AtomicBool::new(false));
    let agent = run(stop.clone());

    // The server stops in the middle of the job; the job ends while it is away, and the
    // agent is stopped before it comes back.
    let started = Instant::now();
    while !log(&server, id).contains("line 3") {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(first);
    let started = Instant::now();
    while !said.lock().unwrap().iter().any(|l| l.contains("Passed")) {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{:?}",
            said.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, Ordering::Relaxed);
    assert!(agent.join().unwrap().is_err(), "the server is away");
    let queue = work.join(runix_runner::QUEUE);
    let kept: Vec<_> = std::fs::read_dir(&queue).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        said.lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("1 result(s) not delivered to the server, kept in")),
        "{:?}",
        said.lock().unwrap()
    );

    // The server comes back on its database, then the agent starts again: it delivers
    // what it kept, once, and keeps nothing.
    let _second = start_at(&address, Some(&postgres.url));
    let stop = Arc::new(AtomicBool::new(false));
    let agent = run(stop.clone());
    let started = Instant::now();
    let v = loop {
        let v = view(&server, id);
        if v.outcome.is_some() {
            break v;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{v:?} {:?}",
            said.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{v:?}");
    assert_eq!(v.jobs[0].attempts, 1);
    assert_eq!(v.jobs[0].agent.as_deref(), Some("machine-a"));
    assert_eq!(v.jobs[0].artifacts.len(), 1, "{v:?}");
    let text = log(&server, id);
    for i in 1..=20 {
        let wanted = format!("line {i}");
        assert_eq!(
            text.lines().filter(|l| l.ends_with(&wanted)).count(),
            1,
            "{wanted}: {text}"
        );
    }
    assert!(
        said.lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("1 result(s) kept while the server did not have them")),
        "{:?}",
        said.lock().unwrap()
    );
    // The agent forgets its copy once the server has answered that it has the result,
    // just after the server took it.
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_dir(&queue).unwrap().count() > 0 {
        assert!(Instant::now() < deadline, "the queue was never emptied");
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// `POST /api/v1/pipelines` with an `Idempotency-Key`: what it answers (status, body,
/// whether the answer is given again).
fn submit_with_key(server: &str, key: &str, branch: Option<&str>) -> (u16, String, Option<String>) {
    let mut answer = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Idempotency-Key", key)
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo built\n"
                .into(),
            source: Source {
                repository: "https://github.com/acme/app.git".into(),
                revision: "main".into(),
            },
            branch: branch.map(str::to_owned),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    let replayed = answer
        .headers()
        .get("idempotent-replayed")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
        replayed,
    )
}

fn pipelines(server: &str) -> usize {
    http()
        .get(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json::<Vec<serde_json::Value>>()
        .unwrap()
        .len()
}

#[test]
fn a_request_sent_again_with_its_key_makes_one_pipeline_even_after_a_restart() {
    let postgres = runix_db::scratch::Postgres::start().ok();
    if postgres.is_none() && std::env::var_os("RUNIX_REQUIRE_POSTGRES").is_some() {
        panic!("no PostgreSQL in Docker here");
    }
    let database = postgres.as_ref().map(|p| p.url.as_str());
    let (address, first) = start_at("127.0.0.1:0", database);
    let server = format!("http://{address}");

    // Sent, then sent again: the same pipeline, said to be an answer given again.
    let (status, body, replayed) = submit_with_key(&server, "retry-1", Some("main"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(replayed, None);
    let made: Submitted = serde_json::from_str(&body).unwrap();
    let (status, again, replayed) = submit_with_key(&server, "retry-1", Some("main"));
    assert_eq!(status, 200, "{again}");
    assert_eq!(replayed.as_deref(), Some("true"));
    let again: Submitted = serde_json::from_str(&again).unwrap();
    assert_eq!((again.pipeline, again.jobs), (made.pipeline, made.jobs));
    assert_eq!(pipelines(&server), 1);

    // The same key for another request is refused; a bad key too.
    let (status, body, _) = submit_with_key(&server, "retry-1", Some("other"));
    assert_eq!(status, 422, "{body}");
    assert!(
        body.contains("the Idempotency-Key `retry-1` was used for another request"),
        "{body}"
    );
    let (status, body, _) = submit_with_key(&server, "two words", Some("main"));
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("1 to 255 visible ASCII characters"), "{body}");
    assert_eq!(pipelines(&server), 1);

    // Sent twice at once with a new key: one pipeline.
    let answers: Vec<Submitted> = std::thread::scope(|scope| {
        let both: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| submit_with_key(&server, "at-once", Some("main"))))
            .collect();
        both.into_iter()
            .map(|t| {
                let (status, body, _) = t.join().unwrap();
                assert_eq!(status, 200, "{body}");
                serde_json::from_str(&body).unwrap()
            })
            .collect()
    });
    assert_eq!(answers[0].pipeline, answers[1].pipeline);
    assert_eq!(pipelines(&server), 2);
    // Without a key, each request is a pipeline of its own.
    submit(
        &server,
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo built\n",
        &Source {
            repository: "https://github.com/acme/app.git".into(),
            revision: "main".into(),
        },
    );
    assert_eq!(pipelines(&server), 3);

    // On PostgreSQL, a server started again still knows the key.
    let Some(database) = database else {
        eprintln!("skipped the restart: no PostgreSQL in Docker here");
        return;
    };
    drop(first);
    let (address, _second) = start_at("127.0.0.1:0", Some(database));
    let server = format!("http://{address}");
    let (status, body, replayed) = submit_with_key(&server, "retry-1", Some("main"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(replayed.as_deref(), Some("true"));
    let after: Submitted = serde_json::from_str(&body).unwrap();
    assert_eq!(after.pipeline, made.pipeline);
    assert_eq!(pipelines(&server), 3);
}

/// A request with a key: its status, its body, whether its answer is given again.
fn keyed(
    server: &str,
    method: &str,
    path: &str,
    key: &str,
    body: serde_json::Value,
) -> (u16, String, bool) {
    let url = format!("{server}{path}");
    let mut answer = match method {
        "put" => http().put(&url),
        _ => http().post(&url),
    }
    .header("Authorization", format!("Bearer {TOKEN}"))
    .header("Idempotency-Key", key)
    .send_json(body)
    .unwrap();
    let replayed = answer.headers().get("idempotent-replayed").is_some();
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
        replayed,
    )
}

#[test]
fn a_key_holds_for_every_request_that_changes_something() {
    let (address, _server) = start_at("127.0.0.1:0", None);
    let server = format!("http://{address}");
    let (status, body, _) = submit_with_key(&server, "first", Some("main"));
    assert_eq!(status, 200, "{body}");
    let made: Submitted = serde_json::from_str(&body).unwrap();

    // A replay sent twice is one new pipeline, not two.
    let replay = format!("/api/v1/pipelines/{}/replay", made.pipeline);
    let (status, once, replayed) =
        keyed(&server, "post", &replay, "again-1", serde_json::json!({}));
    assert_eq!((status, replayed), (201, false), "{once}");
    let (status, twice, replayed) =
        keyed(&server, "post", &replay, "again-1", serde_json::json!({}));
    assert_eq!((status, replayed), (201, true), "{twice}");
    assert_eq!(once, twice);
    assert_eq!(pipelines(&server), 2);
    // The same key is not another route's.
    let (status, body, _) = keyed(
        &server,
        "post",
        &format!("/api/v1/pipelines/{}/cancel", made.pipeline),
        "again-1",
        serde_json::json!({}),
    );
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("was used for another request"), "{body}");

    // A request refused changed nothing: sent again with its key, it is tried again.
    let quota = "/api/v1/organisations/acme/quota";
    let (status, body, _) = keyed(
        &server,
        "put",
        quota,
        "quota-1",
        serde_json::json!({ "jobs": 0 }),
    );
    assert!((400..500).contains(&status), "{status} {body}");
    let (status, body, replayed) = keyed(
        &server,
        "put",
        quota,
        "quota-1",
        serde_json::json!({ "jobs": 0 }),
    );
    assert!((400..500).contains(&status) && !replayed, "{status} {body}");
    // Done, it is given again.
    let (status, body, replayed) = keyed(
        &server,
        "put",
        quota,
        "quota-2",
        serde_json::json!({ "jobs": 3 }),
    );
    assert_eq!((status, replayed), (200, false), "{body}");
    let (status, again, replayed) = keyed(
        &server,
        "put",
        quota,
        "quota-2",
        serde_json::json!({ "jobs": 3 }),
    );
    assert_eq!((status, replayed), (200, true));
    assert_eq!(again, body);

    // Where the answer is a secret shown once, or the request holds one, the server
    // keeps neither: the key is refused, and nothing is made.
    for (method, path, body) in [
        (
            "post",
            protocol::TOKENS.to_owned(),
            serde_json::json!({ "name": "bot", "role": "viewer" }),
        ),
        (
            "post",
            protocol::INVITATIONS.to_owned(),
            serde_json::json!({ "role": "viewer" }),
        ),
        (
            "put",
            "/api/v1/secrets/DEPLOY_KEY".to_owned(),
            serde_json::json!({ "repository": "https://github.com/acme/app.git", "value": "s3cret" }),
        ),
    ] {
        let (status, said, _) = keyed(&server, method, &path, "secret-1", body);
        assert_eq!(status, 400, "{path}: {said}");
        assert!(said.contains("which the server does not keep"), "{said}");
    }
    let tokens: Vec<serde_json::Value> = http()
        .get(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert!(tokens.is_empty(), "{tokens:?}");

    // A key gives nothing to who has no token: refused before anything is looked up.
    let mut refused = http()
        .post(format!("{server}{replay}"))
        .header("Idempotency-Key", "again-1")
        .send_json(serde_json::json!({}))
        .unwrap();
    assert_eq!(refused.status().as_u16(), 401);
    assert!(
        !refused
            .body_mut()
            .read_to_string()
            .unwrap()
            .contains("pipeline")
    );
    assert_eq!(pipelines(&server), 2);
}

/// The request [`submit_with_key`] sends, as bytes.
fn body_of(server: &str, key: &str) -> String {
    let (status, body, replayed) = send_with_key(server, key, PATIENT).unwrap();
    assert_eq!((status, replayed), (200, true), "{body}");
    body
}

fn a_pipeline() -> Vec<u8> {
    serde_json::to_vec(&Submit {
        workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo built\n"
            .into(),
        source: Source {
            repository: "https://github.com/acme/app.git".into(),
            revision: "main".into(),
        },
        branch: Some("main".into()),
        tag: None,
        event: None,
        approve: Vec::new(),
        parameters: Default::default(),
    })
    .unwrap()
}

/// Sends [`a_pipeline`] with a key: the status, the body, whether it is given again; why
/// not, when no answer came within `patience`.
fn send_with_key(
    server: &str,
    key: &str,
    patience: Duration,
) -> Result<(u16, String, bool), ureq::Error> {
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(patience))
        .build()
        .into();
    let mut answer = http
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Content-Type", "application/json")
        .header("Idempotency-Key", key)
        .send(&a_pipeline()[..])?;
    let replayed = answer.headers().contains_key("idempotent-replayed");
    Ok((
        answer.status().as_u16(),
        answer.body_mut().read_to_string()?,
        replayed,
    ))
}

/// The actions of the audit trail, the oldest first, with their objects and projects.
fn trail(server: &str) -> Vec<(String, u16, Option<String>, Option<String>)> {
    let mut entries: Vec<protocol::AuditEntry> = http()
        .get(format!("{server}{}?limit=50", protocol::AUDIT))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    entries.reverse();
    entries
        .into_iter()
        .map(|e| (e.action, e.status, e.object, e.project))
        .collect()
}

const PATIENT: Duration = Duration::from_secs(60);

#[test]
fn a_client_that_goes_away_meanwhile_finds_its_request_done_once() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, _server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let server = format!("http://{address}");
    // The database holds the pipeline back: it is made, not written, when the client has
    // waited long enough.
    let held = postgres.hold("pipelines").unwrap();
    let gone = send_with_key(&server, "slow-1", Duration::from_secs(1));
    assert!(gone.is_err(), "{gone:?}");
    std::thread::scope(|scope| {
        // Sent again while the first is still being done: it waits for its answer.
        let again = scope.spawn(|| send_with_key(&server, "slow-1", PATIENT).unwrap());
        std::thread::sleep(Duration::from_secs(1));
        assert!(!again.is_finished(), "{:?}", again.join());
        drop(held);
        let (status, body, replayed) = again.join().unwrap();
        assert_eq!((status, replayed), (200, true), "{body}");
    });
    assert_eq!(pipelines(&server), 1);
    // The trail has the one nobody waited for, and the answer given again, on the same
    // pipeline: made once. Each is written after its answer is kept, whichever comes first.
    let started = Instant::now();
    let mut trail_now = trail(&server);
    while trail_now.len() < 2 && started.elapsed() < PATIENT {
        std::thread::sleep(Duration::from_millis(50));
        trail_now = trail(&server);
    }
    trail_now.sort();
    let on = Some("pipeline 1".to_owned());
    let project = Some("acme/app".to_owned());
    assert_eq!(
        trail_now,
        [
            (
                "pipeline.create".to_owned(),
                200,
                on.clone(),
                project.clone()
            ),
            ("pipeline.create.replayed".to_owned(), 200, on, project),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_begun_before_the_server_stopped_is_not_done_again() {
    use sha2::{Digest, Sha256};
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let db = runix_db::Db::connect(&postgres.url).await.unwrap();
    // What a server killed in the middle of the request left.
    let begun = |route: &str, body: &[u8]| -> [u8; 32] {
        let mut request = Sha256::new();
        request.update(format!("POST {route}\n"));
        request.update(body);
        request.finalize().into()
    };
    let retry = "/api/v1/pipelines/1/jobs/0/retry";
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (key, request) in [
        ("cut-1", begun(retry, b"{}")),
        ("cut-2", begun(protocol::PIPELINES, &a_pipeline())),
    ] {
        db.save_idempotent_answer(&runix_db::IdempotentAnswer {
            caller: "server".into(),
            key: key.into(),
            request,
            status: None,
            content_type: String::new(),
            body: Vec::new(),
            object: None,
            created_at: now,
        })
        .await
        .unwrap();
    }

    let (address, server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    let (status, body, replayed) = keyed(&url, "post", retry, "cut-1", serde_json::json!({}));
    assert_eq!((status, replayed), (409, false), "{body}");
    assert!(
        body.contains("begun with the Idempotency-Key `cut-1` before the server stopped")
            && body.contains("whether it was done is not known"),
        "{body}"
    );
    assert_eq!(pipelines(&url), 0);
    // Another request with that key is still another request.
    assert_eq!(submit_with_key(&url, "cut-1", Some("other")).0, 422);
    // One that makes a pipeline: none is there with its key, it was not done. It is now.
    let (status, body, replayed) = send_with_key(&url, "cut-2", PATIENT).unwrap();
    assert_eq!((status, replayed), (200, false), "{body}");
    assert_eq!(pipelines(&url), 1);
    // A request refused leaves nothing of its key.
    let (status, body, _) = keyed(
        &url,
        "post",
        protocol::PIPELINES,
        "refused-1",
        serde_json::json!({ "workflow": "nothing", "source": { "repository": "x", "revision": "y" } }),
    );
    assert!((400..500).contains(&status), "{status} {body}");
    // One that changes nothing neither.
    let simulated: serde_json::Value = serde_json::from_slice(&a_pipeline()).unwrap();
    let (status, body, _) = keyed(
        &url,
        "post",
        protocol::SIMULATE,
        "look-1",
        simulated.clone(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, replayed) = keyed(&url, "post", protocol::SIMULATE, "look-1", simulated);
    assert_eq!((status, replayed), (200, false));
    let kept: Vec<_> = db
        .idempotent_answers(0)
        .await
        .unwrap()
        .into_iter()
        .map(|a| (a.key, a.status, a.object))
        .collect();
    assert_eq!(
        kept,
        [
            ("cut-1".to_owned(), None, None),
            ("cut-2".to_owned(), Some(200), Some("pipeline 1".to_owned())),
        ]
    );

    // The answer given again over a restart still says what it was on; so does the one that
    // was not kept, of a pipeline made as its server was killed, and of a replay of it.
    let first = body_of(&url, "cut-2");
    let (status, replay, _) = keyed(
        &url,
        "post",
        &protocol::replay(1),
        "cut-3",
        serde_json::json!({}),
    );
    assert_eq!(status, 201, "{replay}");
    drop(server);
    postgres
        .psql("UPDATE idempotent_answers SET status = NULL, body = '', object = NULL")
        .unwrap();
    let (address, _server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    let (status, again, replayed) = keyed(
        &url,
        "post",
        &protocol::replay(1),
        "cut-3",
        serde_json::json!({}),
    );
    assert_eq!((status, &again, replayed), (201, &replay, true));
    let (status, again, replayed) = send_with_key(&url, "cut-2", PATIENT).unwrap();
    assert_eq!((status, again, replayed), (200, first, true));
    assert_eq!(pipelines(&url), 2);
    let last = trail(&url).pop().unwrap();
    assert_eq!(
        last,
        (
            "pipeline.create.replayed".to_owned(),
            200,
            Some("pipeline 1".to_owned()),
            Some("acme/app".to_owned())
        )
    );
}

#[test]
fn a_secret_is_removed_once_with_a_key() {
    let (address, _server) = start_at("127.0.0.1:0", None);
    let server = format!("http://{address}");
    let secret = protocol::secret("DEPLOY_KEY");
    let set = http()
        .put(format!("{server}{secret}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "repository": "https://github.com/acme/app.git", "value": "s3cret" }))
        .unwrap();
    assert!(set.status().is_success(), "{}", set.status());
    let remove = || {
        let answer = http()
            .delete(format!(
                "{server}{secret}?repository={}",
                protocol::encode("https://github.com/acme/app.git")
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Idempotency-Key", "remove-1")
            .call()
            .unwrap();
        (
            answer.status().as_u16(),
            answer.headers().contains_key("idempotent-replayed"),
        )
    };
    assert_eq!(remove(), (204, false));
    // Sent again, it is the answer it had, not a 404.
    assert_eq!(remove(), (204, true));
}

/// A release and an environment it can go to, in the database before any server.
async fn a_release(db: &runix_db::Db) {
    let release = serde_json::from_value(serde_json::json!({
        "version": "1.0.0",
        "state": "draft",
        "simulated": false,
        "notes": "",
        "assets": [],
        "provenance": {
            "repository": "https://github.com/acme/app.git",
            "commit": "0123456789012345678901234567890123456789",
            "pipeline": 1,
            "pipeline_name": "app",
            "jobs": [],
            "outcome": "Passed",
        },
        "created_at": 1,
        "published_at": null,
    }));
    db.save_release(&release.unwrap()).await.unwrap();
    let environment = serde_json::from_value(serde_json::json!({
        "name": "production",
        "strategy": "rolling",
        "instances": 1,
        "deploy": "./deploy.sh",
        "runner": "linux",
    }));
    db.save_environment(&environment.unwrap()).await.unwrap();
}

/// Its request begun, and its answer lost with the server.
const LOST: &str = "UPDATE idempotent_answers SET status = NULL, body = '', object = NULL";

#[tokio::test(flavor = "multi_thread")]
async fn a_deployment_and_its_pipeline_are_there_together_or_not_at_all() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let db = runix_db::Db::connect(&postgres.url).await.unwrap();
    a_release(&db).await;
    let count = |what: &str| {
        let count = postgres.psql(&format!("SELECT count(*) FROM {what}"));
        count.unwrap().parse::<usize>().unwrap()
    };
    let deploy = "/api/v1/environments/production/deploy";
    let version = serde_json::json!({ "version": "1.0.0" });

    // Killed as it writes the deployment, which waits for its table: neither the deployment
    // nor its pipeline, which would have deployed without anyone knowing.
    let (address, server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let held = postgres.hold("deployments").unwrap();
    let asking = {
        let (url, version) = (format!("http://{address}{deploy}"), version.clone());
        std::thread::spawn(move || {
            let http: ureq::Agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(5)))
                .build()
                .into();
            http.post(url)
                .header("Authorization", format!("Bearer {TOKEN}"))
                .header("Idempotency-Key", "deploy-1")
                .send_json(version)
                .map(|answer| answer.status().as_u16())
        })
    };
    let waiting = "pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE '%deployments%'";
    let started = Instant::now();
    while count(waiting) == 0 {
        assert!(started.elapsed() < PATIENT, "nothing waits for the table");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(server);
    assert!(asking.join().unwrap().is_err(), "it had an answer");
    drop(held);
    while count("pg_stat_activity WHERE state = 'idle in transaction'") > 0 {
        assert!(started.elapsed() < PATIENT, "its transaction stays open");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!((count("pipelines"), count("deployments")), (0, 0));

    // Sent again to the server that comes back: done, once.
    let (address, server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    let (status, body, replayed) = keyed(&url, "post", deploy, "deploy-1", version.clone());
    assert_eq!((status, replayed), (201, false), "{body}");
    assert_eq!((count("pipelines"), count("deployments")), (1, 1));
    // Its answer lost with the server, it is known to be done: the same answer.
    drop(server);
    postgres.psql(LOST).unwrap();
    let (address, server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    let (status, again, replayed) = keyed(&url, "post", deploy, "deploy-1", version.clone());
    assert_eq!((status, &again, replayed), (201, &body, true));
    // With another key, it is another request: refused, one runs.
    let (status, said, _) = keyed(&url, "post", deploy, "deploy-2", version);
    assert_eq!(status, 409, "{said}");
    assert_eq!((count("pipelines"), count("deployments")), (1, 1));
    drop(server);

    // The same for going back to the version before.
    postgres
        .psql(
            "UPDATE deployments SET body = jsonb_set(body, '{state}', '\"succeeded\"');
             UPDATE environments SET body = jsonb_set(body, '{active}', '\"2.0.0\"')",
        )
        .unwrap();
    let (address, server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    let back = "/api/v1/environments/production/rollback";
    let nothing = || serde_json::json!({});
    let (status, body, replayed) = keyed(&url, "post", back, "back-1", nothing());
    assert_eq!((status, replayed), (200, false), "{body}");
    drop(server);
    postgres.psql(LOST).unwrap();
    let (address, _server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    let (status, again, replayed) = keyed(&url, "post", back, "back-1", nothing());
    assert_eq!((status, &again, replayed), (200, &body, true));
    assert_eq!((count("pipelines"), count("deployments")), (2, 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_can_be_repeated_is_done_when_its_answer_was_lost() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let db = runix_db::Db::connect(&postgres.url).await.unwrap();
    a_release(&db).await;
    let (address, server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    let (status, body, _) = send_with_key(&url, "made-1", PATIENT).unwrap();
    assert_eq!(status, 200, "{body}");
    let nothing = || serde_json::json!({});
    let (debug, cancel) = (
        "/api/v1/pipelines/1/jobs/0/debug",
        "/api/v1/pipelines/1/cancel",
    );
    let team = serde_json::json!({ "role": "developer", "projects": ["acme/*"] });
    let requests = [
        ("post", debug, "again-1", nothing(), 201),
        ("post", cancel, "again-2", nothing(), 200),
        ("put", "/api/v1/teams/core", "again-3", team, 200),
        (
            "post",
            "/api/v1/environments/production/lock",
            "again-4",
            nothing(),
            200,
        ),
    ];
    let mut answers = Vec::new();
    for (method, path, key, body, expected) in &requests {
        let (status, said, _) = keyed(&url, method, path, key, body.clone());
        assert!(
            status == *expected || status == 201,
            "{path}: {status} {said}"
        );
        answers.push(said);
    }
    drop(server);
    postgres.psql(LOST).unwrap();

    let (address, _server) = start_at("127.0.0.1:0", Some(&postgres.url));
    let url = format!("http://{address}");
    for ((method, path, key, body, _), before) in requests.iter().zip(&answers) {
        // Twice: what is known now stays known.
        for turn in 0..2 {
            let (status, said, replayed) = keyed(&url, method, path, key, body.clone());
            if *path == cancel {
                // Done the first time, it is refused now: it says what that may mean.
                assert_eq!((status, replayed), (409, false), "{said}");
                assert!(
                    said.contains("pipeline #1 is done")
                        && said.contains("before the server stopped: it may have been done then"),
                    "{said}"
                );
            } else {
                assert!((200..300).contains(&status), "{path}: {status} {said}");
                assert_eq!(replayed, turn == 1 || *path == debug, "{path}");
                assert_eq!(&said, before, "{path}");
            }
        }
    }
    // Debugged once: the pipeline it made, and the first one.
    assert_eq!(pipelines(&url), 2);
}
