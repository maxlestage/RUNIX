//! The alerts: raised once they last, told to the channels, taken by someone, over once
//! what was wrong is gone, and kept over a restart. And the jobs that run for much longer
//! than they usually do.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::routing::post;
use runix_executor::Status;
use runix_runner::Client;
use runix_runner::protocol::{self, AlertView, Assignment, Register, Source, Submit, Submitted};
use runix_runner_agent::{Capability, Machine, Profile};
use serde_json::Value;

const TOKEN: &str = "alerts-owner-token-0123456789";

/// A server on `address`, on the database at `database` if any; it stops when the sender is
/// dropped.
fn start(
    address: &str,
    database: Option<&str>,
    notify: runix_notifications::Settings,
) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind(address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let bound = listener.local_addr().unwrap().to_string();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!(
            "runix-alerts-{}-{}",
            std::process::id(),
            bound.replace(':', "-")
        )),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify,
    };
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
                    runix_api::open(config, db).await.unwrap()
                }
                None => runix_api::router(config),
            }
        });
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        });
        ready.send(()).unwrap();
        let _ = stopped.recv();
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

fn get<T: serde::de::DeserializeOwned>(server: &str, path: &str) -> T {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

fn agent(server: &str, name: &str) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: name.into(),
            capacity: 1,
            organisations: Vec::new(),
            profile: Profile {
                tags: Vec::new(),
                most: Default::default(),
                machine: Machine {
                    gpus: 0,
                    name: name.into(),
                    platform: "linux".into(),
                    execution: "real".into(),
                    architecture: "x86_64".into(),
                    os_version: String::new(),
                    cpus: 4,
                    memory: 8 << 30,
                    disk_free: 50 << 30,
                },
                capabilities: vec![Capability {
                    name: "docker".into(),
                    available: false,
                    detail: "test".into(),
                }],
                simulators: Vec::new(),
                pools: runix_runner_agent::pools("linux", |_| false),
            },
            secret: None,
        })
        .unwrap();
    client
}

/// What a webhook gets.
fn receiver() -> (String, Arc<Mutex<Vec<Value>>>) {
    let got: Arc<Mutex<Vec<Value>>> = Arc::default();
    let app = axum::Router::new()
        .route(
            "/",
            post(
                |State(got): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    got.lock().unwrap().push(body);
                    "ok"
                },
            ),
        )
        .with_state(got.clone());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, app).await
            })
    });
    (address, got)
}

/// How many notifications the database has on their way.
fn waiting(database: &str) -> usize {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut states = runtime
        .block_on(async { runix_db::Db::connect(database).await?.states().await })
        .unwrap();
    let kept = states.remove("notifications").unwrap();
    kept.as_array().unwrap().len()
}

/// Waits for `what`, 20 seconds at most.
fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(t) = look() {
            return t;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "waiting: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn submit(server: &str) -> u64 {
    let mut answer = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n".into(),
            source: Source {
                repository: "https://example.org/acme/app.git".into(),
                revision: "abc123".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    answer.body_mut().read_json::<Submitted>().unwrap().pipeline
}

fn passed(agent: &Client, given: &Assignment) {
    let result = runix_executor::JobResult {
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
    };
    agent.finish(given.task, result).unwrap();
}

fn acknowledge(server: &str, id: u64, note: Option<&str>) -> (u16, Value) {
    let mut answer = http()
        .post(format!("{server}{}", protocol::acknowledge_alert(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "note": note }))
        .unwrap();
    let said = answer.body_mut().read_to_string().unwrap();
    // A refusal is said in words.
    (
        answer.status().as_u16(),
        serde_json::from_str(&said).unwrap_or(Value::String(said)),
    )
}

const RULES: &str = "alerts:\n  every: 1s\n  for: 1s\n  ignore: [no-agent-online]\n  rules:\n    - { name: a-queue, metric: runix_queue_ready_jobs, above: 0, severity: critical, summary: jobs wait }\n    - { name: asked-too-much, metric: runix_http_requests_total, labels: { status: 404 }, rises: 2, within: 5s, severity: info }\n";

#[test]
fn an_alert_is_raised_told_taken_then_over_and_kept_over_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("without PostgreSQL: no Docker here ({e})");
            None
        }
    };
    let database = postgres.as_ref().map(|p| p.url.as_str());
    let (hook, got) = receiver();
    let notify = runix_notifications::settings(&format!(
        "{RULES}channels:\n  - kind: webhook\n    url: {hook}\n    events: [alert]\n"
    ))
    .unwrap();
    let (address, stop) = start("127.0.0.1:0", database, notify.clone());
    let server = format!("http://{address}");
    let titles = || -> Vec<String> {
        got.lock()
            .unwrap()
            .iter()
            .map(|e| e["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let all = |server: &str| get::<Vec<AlertView>>(server, "/api/v1/alerts?all=true");
    assert!(get::<Vec<AlertView>>(&server, protocol::ALERTS).is_empty());
    assert!(all(&server).is_empty());

    // A job, and nobody to run it: nobody asks the server anything, and it says so.
    submit(&server);
    until("the alert is told", || {
        titles()
            .iter()
            .any(|t| t.starts_with("critical alert") && t.ends_with("a-queue"))
            .then_some(())
    });
    let raised = all(&server)
        .into_iter()
        .find(|a| a.alert.name == "a-queue")
        .unwrap();
    assert_eq!(raised.alert.summary, "jobs wait: 1 (above 0)");
    let id = raised.id.unwrap();
    assert!(raised.since.unwrap() > 1_700_000_000_000 && raised.until.is_none());
    // What is not wanted here is not given either.
    let now = get::<Vec<AlertView>>(&server, protocol::ALERTS);
    assert!(now.iter().any(|a| a.id == Some(id)), "{now:?}");
    assert!(
        now.iter().all(|a| a.alert.name != "no-agent-online"),
        "{now:?}"
    );

    // Someone is on it, once.
    let (code, taken) = acknowledge(&server, id, Some(" adding a machine "));
    assert_eq!(code, 200, "{taken}");
    assert_eq!(taken["acknowledged"]["note"], "adding a machine");
    assert_eq!(acknowledge(&server, id, None).0, 409);
    assert_eq!(acknowledge(&server, 999, None).0, 404);

    // The server starts again: it is the same alert, still taken.
    let (address, _second) = if let Some(url) = database {
        // Killed once the database has it that what was told is told: right before, it would
        // be told again, rather than never.
        until("it is written that all is told", || {
            let said = format!("alert #{id} a-queue acknowledged by server");
            (titles().contains(&said) && waiting(url) == 0).then_some(())
        });
        drop(stop);
        std::thread::sleep(Duration::from_millis(1200));
        start(&address, database, notify)
    } else {
        (address, stop)
    };
    let server = format!("http://{address}");
    let kept = all(&server).into_iter().find(|a| a.id == Some(id)).unwrap();
    assert!(kept.until.is_none());
    assert_eq!(
        kept.acknowledged.unwrap().note.as_deref(),
        Some("adding a machine")
    );

    // A machine takes the job: it is over, and said to be.
    let machine = agent(&server, "one");
    let given = machine.next().unwrap().unwrap();
    passed(&machine, &given);
    until("it is over", || {
        titles()
            .contains(&format!("alert #{id} a-queue is over"))
            .then_some(())
    });
    let over = all(&server).into_iter().find(|a| a.id == Some(id)).unwrap();
    assert!(over.until.unwrap() >= over.since.unwrap());
    // Each thing told once.
    let told = titles();
    for (said, times) in [
        (format!("critical alert #{id}: a-queue"), 1),
        (format!("alert #{id} a-queue acknowledged by server"), 1),
        (format!("alert #{id} a-queue is over"), 1),
    ] {
        assert_eq!(
            told.iter().filter(|t| **t == said).count(),
            times,
            "{told:?}"
        );
    }

    // What rises: three requests refused in five seconds. Kept, and not told (`info`).
    for _ in 0..3 {
        let answer = http()
            .get(format!("{server}/api/v1/pipelines/999"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        assert_eq!(answer.status().as_u16(), 404);
    }
    let rose = until("the requests are counted", || {
        all(&server)
            .into_iter()
            .find(|a| a.alert.name == "asked-too-much")
    });
    assert!(rose.alert.summary.contains("status=404: up by"), "{rose:?}");
    until("it is over", || {
        all(&server)
            .into_iter()
            .find(|a| a.id == rose.id)?
            .until
            .map(|_| ())
    });
    assert!(titles().iter().all(|t| !t.contains("asked-too-much")));
}

#[test]
fn a_job_that_runs_for_much_longer_than_it_usually_does_is_slow() {
    let (hook, got) = receiver();
    let mut notify = runix_notifications::settings(&format!(
        "channels:\n  - kind: webhook\n    url: {hook}\n    events: [slow]\n"
    ))
    .unwrap();
    notify.slower_by = Duration::from_secs(2);
    let (address, _stop) = start("127.0.0.1:0", None, notify);
    let server = format!("http://{address}");
    let machine = agent(&server, "one");
    // Never run before: nothing to tell from, however long it is beside the others.
    for _ in 0..3 {
        submit(&server);
        let given = machine.next().unwrap().unwrap();
        passed(&machine, &given);
    }
    let id = submit(&server);
    machine.next().unwrap().unwrap();
    let begun = Instant::now();
    let told = until("the job is said to be slow", || {
        got.lock().unwrap().first().cloned()
    });
    assert!(begun.elapsed() >= Duration::from_secs(2));
    assert_eq!(told["title"], format!("main #{id}: build is slow"));
    let text = told["text"].as_str().unwrap();
    assert!(
        text.starts_with("running for ") && text.contains(" on one, it usually takes 0 s"),
        "{text}"
    );
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(got.lock().unwrap().len(), 1);
}
