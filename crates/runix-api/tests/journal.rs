//! A server that worked for years answers and starts as a new one: a deployment, an incident
//! or an environment that changes is written alone, never the whole journal; the pipelines
//! that are over cost nothing to the requests, which would all wait for it.

use std::net::TcpListener;
use std::time::{Duration, Instant};

use runix_runner::protocol;
use serde_json::{Value, json};

const TOKEN: &str = "journal-test-token-0123456789";

/// The deployments made before the server starts.
const MADE: usize = 5000;

/// A server on `database`, gone when the sender is dropped.
fn start(database: &str, name: &str) -> (String, std::sync::mpsc::Sender<()>) {
    let data = std::env::temp_dir().join(format!("runix-journal-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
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
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let database = database.to_owned();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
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
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    (address, stop)
}

fn ask(method: &str, url: &str, body: Option<&Value>) -> Value {
    let request = ureq::http::Request::builder()
        .method(method)
        .uri(url)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Content-Type", "application/json")
        .body(body.map(Value::to_string).unwrap_or_default())
        .unwrap();
    let mut answer = ureq::run(request).unwrap();
    answer
        .body_mut()
        .with_config()
        .limit(50 << 20)
        .read_json()
        .unwrap()
}

#[test]
fn a_change_writes_what_changed_and_not_the_whole_journal() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    // The tables, two environments; then the journal of years.
    let (server, stop) = start(&postgres.url, "first");
    for name in ["prod", "staging"] {
        ask(
            "PUT",
            &format!("{server}/api/v1/environments/{name}"),
            Some(&json!({
                "name": name, "strategy": "rolling", "instances": 1,
                "runner": "linux", "deploy": "true",
            })),
        );
    }
    drop(stop);
    postgres
        .psql(&format!(
            "INSERT INTO deployments (id, body) SELECT n, jsonb_build_object('id', n, 'environment', 'staging', 'version', '1.0.' || n, 'from', NULL, 'kind', 'deploy', 'strategy', 'rolling', 'state', 'succeeded', 'pipeline', NULL, 'created_at', 1700000000 + n, 'finished_at', 1700000060 + n) FROM generate_series(1, {MADE}) n"
        ))
        .unwrap();

    let (server, _stop) = start(&postgres.url, "second");
    let written = |since: &str| -> Vec<u64> {
        ["environments", "deployments"]
            .iter()
            .map(|table| {
                let said = postgres
                    .psql(&format!(
                        "SELECT count(*) FROM {table} WHERE updated_at > '{since}'"
                    ))
                    .unwrap();
                said.trim().parse().unwrap()
            })
            .collect()
    };
    let now = || postgres.psql("SELECT now()").unwrap().trim().to_owned();

    let since = now();
    let started = Instant::now();
    ask(
        "POST",
        &format!("{server}/api/v1/environments/prod/lock"),
        None,
    );
    println!(
        "one change with {MADE} deployments: {:?}",
        started.elapsed()
    );
    assert_eq!(written(&since), [1, 0]);

    // Changed back, then changed no more: written each time it is not the same.
    ask(
        "POST",
        &format!("{server}/api/v1/environments/prod/unlock"),
        None,
    );
    let body = |table: &str, which: &str| -> Value {
        let said = postgres
            .psql(&format!("SELECT body FROM {table} WHERE {which}"))
            .unwrap();
        serde_json::from_str(said.trim()).unwrap()
    };
    assert_eq!(body("environments", "name = 'prod'")["locked"], false);
    let since = now();
    ask(
        "POST",
        &format!("{server}/api/v1/environments/prod/unlock"),
        None,
    );
    assert_eq!(written(&since), [0, 0]);

    // A deployment more: written, and it alone.
    let since = now();
    let said = ask(
        "POST",
        &format!("{server}/api/v1/environments/staging/rollback"),
        None,
    );
    let id = said["deployment"]["id"].as_u64().unwrap();
    assert_eq!(id, MADE as u64 + 1, "{said}");
    assert_eq!(written(&since), [0, 1]);
    assert_eq!(
        body("deployments", &format!("id = {id}")),
        said["deployment"]
    );
}

/// The pipelines that ended before the server starts.
const OVER: usize = 2000;

#[test]
fn the_pipelines_of_years_cost_nothing_to_a_request_nor_much_to_a_start() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    // One pipeline, that failed, with a log; then as many as it, each with its own.
    let (server, stop) = start(&postgres.url, "one");
    let jobs: String = (0..5)
        .map(|n| format!("    job{n}:\n      runner: linux\n      steps:\n        - run: 'true'\n"))
        .collect();
    let submitted = ask(
        "POST",
        &format!("{server}/api/v1/pipelines"),
        Some(&json!({
            "workflow": format!("pipeline:\n  name: app\n  jobs:\n{jobs}"),
            "source": { "repository": "https://github.com/acme/app.git", "revision": "0".repeat(40) },
            "approve": [],
        })),
    );
    assert_eq!(submitted["pipeline"], 1, "{submitted}");
    drop(stop);
    let failed = r#"{"state":"done","detail":{"Failed":{"step":1,"code":1}}}"#;
    postgres
        .psql(&format!(
            "UPDATE jobs SET state = '{failed}', ended_at = (extract(epoch FROM now()) * 1000)::bigint; INSERT INTO job_lines (pipeline, index, line, stream, text) SELECT 1, 3, n, 'stdout', 'line ' || n FROM generate_series(0, 20) n"
        ))
        .unwrap();
    // Few with a log: the server packs, once, each it finds as it was sent.
    let every = format!("generate_series(2, {OVER})");
    let looked_at = format!("unnest(ARRAY[200, 201, 1234, {OVER}])");
    for (table, key, numbers) in [
        ("pipelines", "id", &every),
        ("jobs", "pipeline", &every),
        ("job_lines", "pipeline", &looked_at),
    ] {
        postgres
            .psql(&format!(
                "INSERT INTO {table} SELECT (jsonb_populate_record(NULL::{table}, to_jsonb(x) || jsonb_build_object('{key}', n))).* FROM {table} x, {numbers} n WHERE x.{key} = 1"
            ))
            .unwrap();
    }
    postgres
        .psql(
            "UPDATE job_lines SET text = 'of ' || pipeline || ', ' || text; SELECT pg_stat_reset()",
        )
        .unwrap();

    // Read many at once, each with what is its own.
    let started = Instant::now();
    let (server, _stop) = start(&postgres.url, "years");
    println!("started on {OVER} pipelines in {:?}", started.elapsed());
    let log = |id: usize| {
        let url = format!("{server}/api/v1/pipelines/{id}/jobs/3/log");
        let mut answer = ureq::get(&url)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        answer.body_mut().read_to_string().unwrap()
    };
    for id in [1, 200, 201, 1234, OVER] {
        let log = log(id);
        assert_eq!(log.lines().count(), 21, "{id}: {log}");
        assert!(log.contains(&format!("of {id}, line 20")), "{id}: {log}");
    }

    // The first request looks at them once; the next ones do not.
    let agents = format!("{server}/api/v1/agents");
    ask("GET", &agents, None);
    let mut times: Vec<Duration> = (0..15)
        .map(|_| {
            let asked = Instant::now();
            ask("GET", &agents, None);
            asked.elapsed()
        })
        .collect();
    times.sort();
    println!("a request with {OVER} pipelines over: {:?}", times[7]);
    assert!(times[7] < Duration::from_millis(60), "{times:?}");

    // One of them changes all the same: it is written.
    let retried = ask(
        "POST",
        &format!("{server}/api/v1/pipelines/1234/jobs/3/retry"),
        None,
    );
    assert_eq!(retried["jobs"][3]["state"]["state"], "queued", "{retried}");
    let states = postgres
        .psql("SELECT string_agg(state->>'state', ' ' ORDER BY index) FROM jobs WHERE pipeline = 1234")
        .unwrap();
    assert_eq!(states, "done done done queued done");
    let scans = "SELECT seq_scan + idx_scan FROM pg_stat_user_tables WHERE relname = 'jobs'";
    let asked = Instant::now();
    let mut read = 0;
    // Told a moment later.
    while read == 0 && asked.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(200));
        read = postgres.psql(scans).unwrap().parse().unwrap();
    }
    assert!((1..100).contains(&read), "{read} reads of the jobs");
}

/// An agent of a Linux machine, by hand: one job at a time.
fn agent(server: &str) -> runix_runner::Client {
    let mut client = runix_runner::Client::new(server);
    client
        .register(&protocol::Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: runix_runner_agent::Profile {
                tags: Vec::new(),
                most: Default::default(),
                machine: runix_runner_agent::Machine {
                    gpus: 0,
                    name: "box".into(),
                    platform: "linux".into(),
                    execution: "real".into(),
                    architecture: "x86_64".into(),
                    os_version: String::new(),
                    cpus: 4,
                    memory: 8 << 30,
                    disk_free: 50 << 30,
                },
                capabilities: Vec::new(),
                simulators: Vec::new(),
                pools: runix_runner_agent::pools("linux", |_| false),
            },
            secret: None,
        })
        .unwrap();
    client
}

#[test]
fn jobs_that_wait_are_not_written_again_while_others_run() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (server, stop) = start(&postgres.url, "waits");
    let jobs: String = (0..20)
        .map(|n| {
            format!("    job{n:02}:\n      runner: linux\n      steps:\n        - run: 'true'\n")
        })
        .collect();
    ask(
        "POST",
        &format!("{server}/api/v1/pipelines"),
        Some(&json!({
            "workflow": format!("pipeline:\n  name: app\n  jobs:\n{jobs}"),
            "source": { "repository": "https://github.com/acme/app.git", "revision": "0".repeat(40) },
            "approve": [],
        })),
    );
    let now = || postgres.psql("SELECT now()").unwrap().trim().to_owned();
    let written = |since: &str| {
        postgres
            .psql(&format!(
                "SELECT string_agg(index::text, ' ' ORDER BY index) FROM jobs WHERE updated_at > '{since}'"
            ))
            .unwrap()
            .trim()
            .to_owned()
    };
    let view = |server: &str| ask("GET", &format!("{server}/api/v1/pipelines/1"), None);

    // One is taken: the 19 others now wait for the machine, and whoever reads is told so.
    let agent = agent(&server);
    let since = now();
    let given = agent.next().unwrap().expect("a job");
    agent.heartbeat(vec![given.task], None).unwrap();
    let said = view(&server);
    let waits = said["jobs"][7]["waiting"].as_str().unwrap().to_owned();
    assert!(waits.contains("busy"), "{waits}");
    assert_eq!(written(&since), given.task.job.to_string());

    // It ends, which frees the machine: it alone is written, its log packed a moment later.
    let since = now();
    let line = |text: &str| protocol::Line {
        stream: runix_executor::Stream::Stdout,
        text: text.into(),
        at: Some(1),
    };
    agent
        .lines(given.task, &[line("one"), line("two")])
        .unwrap();
    agent
        .finish(
            given.task,
            runix_executor::JobResult {
                id: given.job.id.clone(),
                status: runix_executor::Status::Passed,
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
            },
        )
        .unwrap();
    view(&server);
    assert_eq!(written(&since), given.task.job.to_string());
    // What it teaches is there when the agent is answered.
    let learnt =
        "SELECT (SELECT count(*) FROM job_outcomes) + (SELECT count(*) FROM job_durations)";
    assert_eq!(postgres.psql(learnt).unwrap().trim(), "2");
    let asked = Instant::now();
    let kept = "SELECT (SELECT count(*) FROM job_chunks) || ' ' || (SELECT count(*) FROM job_logs)";
    while postgres.psql(kept).unwrap().trim() != "0 1" {
        assert!(asked.elapsed() < Duration::from_secs(30), "never packed");
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = |server: &str| {
        let url = format!("{server}/api/v1/pipelines/1/jobs/{}/log", given.task.job);
        let mut answer = ureq::get(&url)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        answer.body_mut().read_to_string().unwrap()
    };
    let before = log(&server);
    assert!(before.contains("one") && before.contains("two"), "{before}");

    // Another takes the machine; the server starts again: why the others wait is said.
    let given = agent.next().unwrap().expect("another job");
    drop(stop);
    let (server, _stop) = start(&postgres.url, "waits-again");
    let said = view(&server);
    assert_eq!(said["jobs"][given.task.job]["state"]["state"], "running");
    let waits = said["jobs"][7]["waiting"].as_str().unwrap();
    assert!(waits.contains("busy"), "{waits}");
    assert_eq!(log(&server), before);
}
