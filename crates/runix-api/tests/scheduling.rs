//! The adaptive scheduler, on a real server and PostgreSQL: a job goes to the free
//! machine where it passed the fastest, to another when that one is busy, and the
//! server remembers the times when it starts again. Skipped where Docker is not here.

use std::time::Duration;

use runix_executor::Status;
use runix_runner::Client;
use runix_runner::protocol::{self, Register, Source, Submit, Submitted};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "test-scheduling-token";

fn start_on(url: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-scheduling-{}", std::process::id())),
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

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

const WORKFLOW: &str = "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n";

fn submit(server: &str) -> u64 {
    let mut response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: WORKFLOW.to_owned(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "abc123".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    response
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline
}

fn log(server: &str, pipeline: u64) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(protocol::Task { pipeline, job: 0 })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

fn profile(name: &str) -> Profile {
    Profile {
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
            name: "git".into(),
            available: true,
            detail: "test".into(),
        }],
        simulators: Vec::new(),
        pools: runix_runner_agent::pools("linux", |n| n == "git"),
    }
}

/// Registered with one job at a time; its secret, to come back after a restart.
fn agent(server: &str, name: &str) -> (Client, String) {
    let mut client = Client::new(server);
    let registered = client
        .register(&Register {
            token: TOKEN.into(),
            name: name.into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(name),
        })
        .unwrap();
    (client, registered.secret)
}

fn passed() -> runix_executor::JobResult {
    runix_executor::JobResult {
        id: "build".into(),
        status: Status::Passed,
        attempts: 1,
        duration: Duration::ZERO,
        log: None,
        artifacts: Vec::new(),
        tests: Vec::new(),
        coverage: None,
        cache: None,
        usage: None,
        toolchains: Vec::new(),
    }
}

#[test]
fn a_job_goes_to_the_free_machine_where_it_passed_the_fastest() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let server = start_on(&postgres.url);
    let (slow, slow_secret) = agent(&server, "slow-box");
    let (fast, fast_secret) = agent(&server, "fast-box");

    // Never run: the machine that asks first has it; the other, the next one.
    let first = submit(&server);
    let on_slow = slow.next().unwrap().expect("a job for the first machine");
    assert_eq!(on_slow.task.pipeline, first);
    let second = submit(&server);
    assert!(slow.next().unwrap().is_none(), "one job at a time");
    let on_fast = fast.next().unwrap().expect("a job for the other machine");
    assert_eq!(on_fast.task.pipeline, second);
    std::thread::sleep(Duration::from_millis(50));
    fast.finish(on_fast.task, passed()).unwrap();
    std::thread::sleep(Duration::from_millis(700));
    slow.finish(on_slow.task, passed()).unwrap();
    assert!(!log(&server, first).contains("placed on"));

    // Timed on both: it waits for the fast machine, though the slow one asks first.
    let third = submit(&server);
    assert!(slow.next().unwrap().is_none(), "the slow machine got it");
    let given = fast.next().unwrap().expect("the job, on the fast machine");
    assert_eq!(given.task.pipeline, third);
    let said = log(&server, third);
    assert!(
        said.contains("placed on fast-box, where it passed in")
            && said.contains("timed on 2 machines"),
        "{said}"
    );

    // The fast machine busy: the slow one has the next, rather than a wait.
    let fourth = submit(&server);
    let given_slow = slow.next().unwrap().expect("the job, on the free machine");
    assert_eq!(given_slow.task.pipeline, fourth);
    assert!(log(&server, fourth).contains("placed on slow-box, where it passed in"));
    fast.finish(given.task, passed()).unwrap();
    slow.finish(given_slow.task, passed()).unwrap();

    // Another server process on the same database remembers the times.
    let again = start_on(&postgres.url);
    let slow = Client::resume(&again, &slow_secret);
    let fast = Client::resume(&again, &fast_secret);
    let fifth = submit(&again);
    assert!(slow.next().unwrap().is_none(), "the times were forgotten");
    let given = fast.next().unwrap().expect("the job, on the fast machine");
    assert_eq!(given.task.pipeline, fifth);
    assert!(log(&again, fifth).contains("placed on fast-box"));
    fast.finish(given.task, passed()).unwrap();
}

/// A server without a database, on a local port.
fn start() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-priority-{}", std::process::id())),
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

fn submit_workflow(server: &str, workflow: &str) -> u64 {
    let mut response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.to_owned(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "abc123".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    response
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline
}

#[test]
fn the_jobs_of_a_pipeline_of_higher_priority_are_handed_out_first() {
    let server = start();
    let of = |priority: &str| {
        format!(
            "pipeline:\n  name: {priority}\n  priority: {priority}\n  jobs:\n    build:\n      runner: linux\n      steps:\n        - run: make\n"
        )
    };
    // Submitted from the lowest to the highest, before any machine is there.
    let low = submit_workflow(&server, &of("low"));
    let normal = submit_workflow(&server, WORKFLOW);
    let high = submit_workflow(&server, &of("high"));
    let other_low = submit_workflow(&server, &of("low"));
    let (machine, _) = agent(&server, "only-box");
    let mut order = Vec::new();
    while let Some(given) = machine.next().unwrap() {
        order.push(given.task.pipeline);
        machine.finish(given.task, passed()).unwrap();
    }
    // The highest first; between equals, the oldest first.
    assert_eq!(order, [high, normal, low, other_low]);
    let mut response = http()
        .get(format!("{server}{}", protocol::pipeline(high)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let view: protocol::PipelineView = response.body_mut().read_json().unwrap();
    assert_eq!(view.priority, runix_workflow::Priority::High);
}

#[test]
fn the_machine_that_holds_the_cache_of_a_job_is_remembered_after_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let cached = "pipeline:\n  name: cached\n  jobs:\n    build:\n      runner: linux\n      cache: true\n      steps:\n        - run: make\n";
    let server = start_on(&postgres.url);
    let (warm, warm_secret) = agent(&server, "warm-box");
    let (_, cold_secret) = agent(&server, "cold-box");
    let first = submit_workflow(&server, cached);
    let given = warm.next().unwrap().expect("the job");
    assert_eq!(given.task.pipeline, first);
    warm.finish(given.task, passed()).unwrap();

    let again = start_on(&postgres.url);
    let warm = Client::resume(&again, &warm_secret);
    let cold = Client::resume(&again, &cold_secret);
    let second = submit_workflow(&again, cached);
    assert!(cold.next().unwrap().is_none(), "the cache was forgotten");
    let given = warm.next().unwrap().expect("the job, where its cache is");
    assert_eq!(given.task.pipeline, second);
    assert!(log(&again, second).contains("placed on warm-box, which holds its cache"));
    // Reused there: a result the server takes from a real agent.
    let mut reused = passed();
    reused.status = Status::Reused(u32::try_from(first).unwrap());
    warm.finish(given.task, reused).unwrap();
    let mut response = http()
        .get(format!("{again}{}", protocol::pipeline(second)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let view: protocol::PipelineView = response.body_mut().read_json().unwrap();
    assert_eq!(
        view.jobs[0].state,
        protocol::JobState::Done(Status::Reused(u32::try_from(first).unwrap()))
    );
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed));
}

const THREE: &str = "pipeline:\n  name: three\n  jobs:\n    lint:\n      runner: linux\n      steps:\n        - run: make lint\n    build:\n      runner: linux\n      steps:\n        - run: make\n    test:\n      runner: linux\n      steps:\n        - run: make test\n";

fn failed(id: &str) -> runix_executor::JobResult {
    let mut result = passed();
    result.id = id.into();
    result.status = Status::Failed {
        step: 0,
        code: Some(1),
    };
    result
}

/// The jobs of a pipeline in the order the machine gets them; `build` fails.
fn hand_out(machine: &Client, pipeline: u64) -> Vec<String> {
    let mut order = Vec::new();
    while let Some(given) = machine.next().unwrap() {
        assert_eq!(given.task.pipeline, pipeline);
        let result = if given.job.id == "build" {
            failed("build")
        } else {
            passed()
        };
        order.push(given.job.id.clone());
        machine.finish(given.task, result).unwrap();
    }
    order
}

/// The ready jobs that failed the most are handed out first; nothing is skipped.
fn predicts(server: &str, machine: &Client) {
    let first = submit_workflow(server, THREE);
    assert_eq!(hand_out(machine, first), ["lint", "build", "test"]);
    let second = submit_workflow(server, THREE);
    assert_eq!(hand_out(machine, second), ["build", "lint", "test"]);
    let said = http()
        .get(format!(
            "{server}{}",
            protocol::log(protocol::Task {
                pipeline: second,
                job: 1
            })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        said.contains("handed out first among the ready jobs: it failed 1 of its last 1 runs"),
        "{said}"
    );
}

#[test]
fn the_jobs_that_failed_the_most_are_handed_out_first() {
    let server = start();
    let (machine, _) = agent(&server, "only-box");
    predicts(&server, &machine);

    // On PostgreSQL, the prediction survives a restart.
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let server = start_on(&postgres.url);
    let (machine, secret) = agent(&server, "only-box");
    let first = submit_workflow(&server, THREE);
    assert_eq!(hand_out(&machine, first), ["lint", "build", "test"]);
    let again = start_on(&postgres.url);
    let machine = Client::resume(&again, &secret);
    let second = submit_workflow(&again, THREE);
    assert_eq!(hand_out(&machine, second), ["build", "lint", "test"]);
}
