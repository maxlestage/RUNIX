//! The shared cache, for real: a job that keeps a cache passes on one machine; another
//! machine, which never ran it, reuses its result through the server; after the server
//! restarts (PostgreSQL), a third one still does; once a file changes, the next one runs
//! it, says which file changed, and shares the new result.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted, Task};

const TOKEN: &str = "shared-cache-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-shared-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A server on `address`, on the database; it stops when the sender is dropped.
fn start(address: &str, database: &str, data: &Path) -> (String, std::sync::mpsc::Sender<()>) {
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: data.to_owned(),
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
    let started = Instant::now();
    let listener = loop {
        match std::net::TcpListener::bind(address) {
            Ok(l) => break l,
            Err(_) if started.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => panic!("{address}: {e}"),
        }
    };
    listener.set_nonblocking(true).unwrap();
    let bound = format!("http://{}", listener.local_addr().unwrap());
    let database = database.to_owned();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, up) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(async {
            let db = runix_db::Db::connect(&database).await.unwrap();
            runix_api::open(config, db).await.unwrap()
        });
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        });
        ready.send(()).unwrap();
        let _ = stopped.recv();
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    up.recv_timeout(Duration::from_secs(60)).unwrap();
    (bound, stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(url: &str) -> String {
    http()
        .get(url)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

/// An agent of its own machine (its own folder: no cache of its own), until stopped.
struct Agent {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
}

impl Agent {
    fn start(server: &str, name: &str) -> Agent {
        let work = temp(&format!("work-{name}"));
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.to_owned(),
            token: TOKEN.into(),
            name: name.into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
        };
        Agent {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // Gone quiet: offline for the server.
        std::thread::sleep(Duration::from_millis(1500));
    }
}

/// Runs the pipeline; the job, its state, its machine and its log.
fn run(server: &str, source: &Source) -> (JobState, String, String) {
    let os = std::env::consts::OS;
    let mut r = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: format!(
                "jobs:\n  build:\n    runner: {os}\n    cache: true\n    steps:\n      - checkout\n      - run: sleep 0.2 && cat src/app.txt\n"
            ),
            source: source.clone(),
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    let body = r.body_mut().read_to_string().unwrap();
    let id = serde_json::from_str::<Submitted>(&body)
        .unwrap_or_else(|_| panic!("{body}"))
        .pipeline;
    let started = Instant::now();
    let view = loop {
        let v: PipelineView =
            serde_json::from_str(&get(&format!("{server}{}", protocol::pipeline(id)))).unwrap();
        if v.outcome.is_some() {
            break v;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    let log = get(&format!(
        "{server}{}",
        protocol::log(Task {
            pipeline: id,
            job: 0
        })
    ));
    let job = &view.jobs[0];
    // What its cache decided, as the server keeps it.
    let note = job
        .cache
        .clone()
        .expect("a job that keeps a cache has a note");
    let decided = match (&note.reused, &note.miss) {
        (Some(run), _) => format!("reused #{run}{}", if note.shared { " shared" } else { "" }),
        (None, Some(cause)) => format!("ran: {}", cause.kind()),
        (None, None) => "ran".into(),
    };
    (
        job.state.clone(),
        job.agent.clone().unwrap_or_default(),
        format!("{decided}\n{log}"),
    )
}

#[cfg(unix)]
#[test]
fn a_result_cached_on_one_machine_is_reused_on_another() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL here ({e})");
            return;
        }
    };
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
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/app.txt"), "one\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "one"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let data = temp("data");
    let (server, first) = start("127.0.0.1:0", &postgres.url, &data);
    let platform = format!(
        "{} {}",
        std::env::consts::OS,
        runix_workflow::normalize_arch(std::env::consts::ARCH)
    );

    // On the first machine, the job runs, and its result is shared.
    let (state, machine, log) = {
        let _a = Agent::start(&server, "first");
        run(&server, &source)
    };
    assert_eq!(state, JobState::Done(Status::Passed), "{log}");
    assert_eq!(machine, "first");
    assert!(log.starts_with("ran: new\n"), "{log}");
    assert!(log.contains("cache miss: no earlier result"), "{log}");
    assert!(
        log.contains(&format!(
            "shared cache: its result is shared with the other {platform} machines"
        )),
        "{log}"
    );

    // The second machine never ran it: it reuses the result of #1, from the server.
    let (state, machine, log) = {
        let _b = Agent::start(&server, "second");
        run(&server, &source)
    };
    assert_eq!(machine, "second");
    assert_eq!(state, JobState::Done(Status::Reused(1)), "{log}");
    assert!(log.starts_with("reused #1 shared\n"), "{log}");
    assert!(
        log.contains(
            "shared cache: the server has the result of run #1 of this job, on a machine like this one"
        ),
        "{log}"
    );
    assert!(
        log.contains("cache hit: same steps, inputs unchanged since run #1"),
        "{log}"
    );

    // The server restarts: what it shares was kept in PostgreSQL.
    drop(first);
    let address = server.trim_start_matches("http://").to_owned();
    let (server, second) = start(&address, &postgres.url, &data);
    // What the cache decided for the runs before is still known.
    let before: PipelineView =
        serde_json::from_str(&get(&format!("{server}{}", protocol::pipeline(2)))).unwrap();
    let note = before.jobs[0].cache.clone().unwrap();
    assert_eq!((note.reused, note.shared), (Some(1), true), "{note:?}");
    assert!(note.saved_ms >= 200, "{note:?}");
    let (state, machine, log) = {
        let _c = Agent::start(&server, "third");
        run(&server, &source)
    };
    assert_eq!(machine, "third");
    assert_eq!(state, JobState::Done(Status::Reused(1)), "{log}");
    assert!(log.starts_with("reused #1 shared\n"), "{log}");

    // A file changed: the next machine runs it, says why, and shares the new result.
    std::fs::write(repo.join("src/app.txt"), "two\n").unwrap();
    git(&["commit", "--quiet", "-am", "two"]);
    let changed = Source {
        revision: git(&["rev-parse", "HEAD"]),
        ..source.clone()
    };
    let (state, _, log) = {
        let _d = Agent::start(&server, "fourth");
        run(&server, &changed)
    };
    assert_eq!(state, JobState::Done(Status::Passed), "{log}");
    assert!(log.starts_with("ran: inputs\n"), "{log}");
    assert!(log.contains("cache miss: src/app.txt changed"), "{log}");
    assert!(log.contains("shared cache: its result is shared"), "{log}");
    let (state, machine, _) = {
        let _e = Agent::start(&server, "fifth");
        run(&server, &changed)
    };
    assert_eq!(machine, "fifth");
    assert_eq!(state, JobState::Done(Status::Reused(4)));

    // What the cache did, in the metrics and the health of the server: three results
    // reused from another machine, two runs that missed.
    let metrics = get(&format!("{server}{}", protocol::METRICS));
    let sample = |series: &str| -> Option<f64> {
        metrics
            .lines()
            .find_map(|l| l.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
    };
    assert_eq!(
        sample("runix_cache_jobs{result=\"shared\"}"),
        Some(3.0),
        "{metrics}"
    );
    assert_eq!(sample("runix_cache_jobs{result=\"reused\"}"), Some(0.0));
    assert_eq!(sample("runix_cache_jobs{result=\"missed\"}"), Some(2.0));
    assert!(
        sample("runix_cache_saved_seconds").unwrap() >= 0.6,
        "{metrics}"
    );
    assert!(
        sample("runix_cache_shared_entries").unwrap() >= 1.0,
        "{metrics}"
    );
    let health: protocol::Health =
        serde_json::from_str(&get(&format!("{server}{}", protocol::HEALTH))).unwrap();
    let cache = health.checks.iter().find(|c| c.service == "cache").unwrap();
    assert!(
        cache
            .detail
            .starts_with("3 job(s) reused a result (3 from another machine"),
        "{cache:?}"
    );
    drop(second);
}
