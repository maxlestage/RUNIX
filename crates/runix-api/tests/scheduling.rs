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
            secret: None,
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
    start_with(Duration::from_secs(30), runix_api::Policy::default())
}

fn start_with(offline_after: Duration, policy: runix_api::Policy) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after,
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-priority-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy,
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

/// What a machine of 4 CPUs and 8 GB measured of itself.
fn measure(load: f64) -> Option<protocol::MachineLoad> {
    Some(protocol::MachineLoad {
        memory_total: 8 << 30,
        memory_available: 6 << 30,
        load: Some([load, load, load]),
        disk_total: 100 << 30,
        disk_available: 50 << 30,
    })
}

const CACHED: &str = "pipeline:\n  name: cached\n  jobs:\n    build:\n      runner: linux\n      cache: true\n      steps:\n        - run: make\n";

/// A machine that holds the cache of the job of [`CACHED`], and another.
fn warm_and_cold(server: &str) -> (Client, Client) {
    let (warm, _) = agent(server, "warm-box");
    submit_workflow(server, CACHED);
    let given = warm.next().unwrap().expect("the job");
    warm.finish(given.task, passed()).unwrap();
    let (cold, _) = agent(server, "cold-box");
    (warm, cold)
}

#[test]
fn a_machine_under_strain_comes_after_the_others_and_is_never_refused_the_job() {
    let server = start();
    let (warm, cold) = warm_and_cold(&server);
    // It says nothing of itself, as an agent of an earlier version: where the cache is.
    let first = submit_workflow(&server, CACHED);
    assert!(cold.next().unwrap().is_none(), "the cache was forgotten");
    let given = warm.next().unwrap().expect("the job, where its cache is");
    assert_eq!(given.task.pipeline, first);
    warm.finish(given.task, passed()).unwrap();

    // Loaded, but below twice its CPUs: the same.
    warm.heartbeat(Vec::new(), measure(7.4)).unwrap();
    cold.heartbeat(Vec::new(), measure(0.4)).unwrap();
    submit_workflow(&server, CACHED);
    assert!(cold.next().unwrap().is_none(), "the load decided too soon");
    let given = warm.next().unwrap().expect("the job, where its cache is");
    warm.finish(given.task, passed()).unwrap();

    // Someone works on it: the other machine, and the log of the job says why.
    warm.heartbeat(Vec::new(), measure(30.1)).unwrap();
    let moved = submit_workflow(&server, CACHED);
    assert!(warm.next().unwrap().is_none(), "the machine under strain");
    let given = cold.next().unwrap().expect("the job, on the other");
    assert_eq!(given.task.pipeline, moved);
    let said = log(&server, moved);
    assert!(
        said.contains("placed on cold-box, the least loaded: load 0.4 on 4 CPUs (warm-box holds its cache, but is at load 30.1 on 4 CPUs)"),
        "{said}"
    );
    assert!(!said.contains("which holds its cache"), "{said}");

    // The only one with room, under strain: it has the job all the same.
    let last = submit_workflow(&server, CACHED);
    let given = warm.next().unwrap().expect("the job, on the only machine");
    assert_eq!(given.task.pipeline, last);
}

#[test]
fn a_measure_too_old_says_nothing_of_a_machine() {
    // Short: the test waits for it.
    let server = start_with(Duration::from_secs(3), runix_api::Policy::default());
    let (warm, cold) = warm_and_cold(&server);
    warm.heartbeat(Vec::new(), measure(30.1)).unwrap();
    // It goes on asking for jobs, and no longer says what it uses.
    let since = std::time::Instant::now();
    while since.elapsed() < Duration::from_millis(3300) {
        assert!(warm.next().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(100));
    }
    submit_workflow(&server, CACHED);
    assert!(cold.next().unwrap().is_none(), "an old measure decided");
    assert!(warm.next().unwrap().is_some());
}

fn asks(cpu: u32, priority: &str) -> String {
    format!(
        "pipeline:\n  name: asks\n  priority: {priority}\n  jobs:\n    cpu-{cpu}:\n      runner: linux\n      resources: {{ cpu: {cpu} }}\n      steps:\n        - run: make\n"
    )
}

fn waiting(server: &str, pipeline: u64) -> String {
    let view: protocol::PipelineView = http()
        .get(format!("{server}{}", protocol::pipeline(pipeline)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    view.jobs[0].waiting.clone().unwrap_or_default()
}

/// A server where a job that waited `after` for room has a machine left to empty itself.
fn start_that_makes_room(after: Duration, quotas: Vec<runix_api::Quota>) -> String {
    start_with(
        Duration::from_secs(30),
        runix_api::Policy {
            make_room_after: after,
            quotas,
            ..runix_api::Policy::default()
        },
    )
}

/// A machine of 4 CPUs that runs four jobs at once.
fn four_at_once(server: &str, name: &str) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
            secret: None,
            token: TOKEN.into(),
            name: name.into(),
            capacity: 4,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(name),
        })
        .unwrap();
    client
}

/// The machine is given the job of that pipeline, and no other.
fn give(client: &Client, pipeline: u64) -> protocol::Task {
    let given = client.next().unwrap().expect("a job");
    assert_eq!(given.task.pipeline, pipeline);
    given.task
}

/// A job that asks for a whole machine, behind small ones that never leave it empty: once
/// it has waited long enough, one machine is left to empty itself for it, and it starts.
#[test]
fn a_large_job_does_not_wait_for_ever_behind_small_ones() {
    // Five minutes on a real server.
    let after = Duration::from_secs(8);
    let server = start_that_makes_room(after, Vec::new());
    assert_eq!(
        runix_api::Policy::default().make_room_after,
        Duration::from_secs(300)
    );
    let (box_a, box_b) = (
        four_at_once(&server, "box-a"),
        four_at_once(&server, "box-b"),
    );
    // One small job on the first machine, two on the second.
    let small = || submit_workflow(&server, &asks(1, "normal"));
    let a1 = give(&box_a, small());
    submit_workflow(&server, &asks(3, "normal"));
    let b3 = box_b.next().unwrap().expect("a job").task;
    let b1 = give(&box_b, small());

    let large = submit_workflow(&server, &asks(4, "normal"));
    let since = std::time::Instant::now();
    assert!(box_a.next().unwrap().is_none());
    assert_eq!(
        waiting(&server, large),
        "box-a: 3 of 4 CPUs free, the job asks for 4; box-b: 0 of 4 CPUs free, the job asks for 4"
    );
    // The server counts its wait from there at the latest.
    let known = std::time::Instant::now();
    // Until then, what is free goes to those that fit in it, though they came later.
    let a2 = small();
    let a2 = give(&box_a, a2);
    assert!(since.elapsed() < after, "this machine is too slow to tell");
    box_a.finish(a2, passed()).unwrap();
    std::thread::sleep(after.saturating_sub(known.elapsed()));

    // From then on, the machine with the fewest jobs takes none that comes after it.
    let kept = small();
    assert!(box_a.next().unwrap().is_none(), "it was not left to empty");
    // Why, without the name of the job: whoever reads this may not see its project.
    assert_eq!(
        waiting(&server, kept),
        format!(
            "box-b: 0 of 4 CPUs free, the job asks for 1; box-a: left to empty itself for pipeline {large}, which waited longer for room"
        )
    );
    // The other machine goes on: one at a time.
    box_b.finish(b3, passed()).unwrap();
    let b2 = give(&box_b, kept);
    // And a job of a higher priority does not wait for it.
    let urgent = submit_workflow(&server, &asks(1, "high"));
    let a3 = give(&box_a, urgent);

    let later = small();
    box_a.finish(a1, passed()).unwrap();
    assert!(box_a.next().unwrap().is_none(), "it still runs a job");
    box_a.finish(a3, passed()).unwrap();
    // Empty: the large job, before the small one, and nothing beside it.
    let whole = give(&box_a, large);
    assert!(box_a.next().unwrap().is_none(), "all its CPUs are held");
    let b4 = give(&box_b, later);
    for (client, task) in [(&box_b, b1), (&box_b, b2), (&box_b, b4), (&box_a, whole)] {
        client.finish(task, passed()).unwrap();
    }
}

/// The machine left to empty itself for one large job after the other is not kept for
/// ever from a job that asks for nothing: one it refuses waits for room too, and goes
/// before the large ones that began to wait after it.
#[test]
fn a_small_job_does_not_wait_for_ever_behind_large_ones() {
    let after = Duration::from_secs(1);
    let server = start_that_makes_room(after, Vec::new());
    let only = four_at_once(&server, "only-box");
    let whole = || submit_workflow(&server, &asks(4, "normal"));
    let running = whole();
    let running = give(&only, running);
    let second = whole();
    assert!(only.next().unwrap().is_none());
    std::thread::sleep(after);

    // There is a place for it, kept for the second one.
    let small = submit_workflow(&server, WORKFLOW);
    assert!(only.next().unwrap().is_none(), "it was not left to empty");
    assert_eq!(
        waiting(&server, small),
        format!(
            "only-box: left to empty itself for pipeline {second}, which waited longer for room"
        )
    );
    let third = whole();
    assert!(only.next().unwrap().is_none());
    std::thread::sleep(after);

    only.finish(running, passed()).unwrap();
    let second = give(&only, second);
    // The third waited long enough to have the machine kept for it; the small one waited
    // longer.
    let small = give(&only, small);
    for task in [second, small] {
        only.finish(task, passed()).unwrap();
    }
    give(&only, third);
}

/// The quota of an organisation reached now and then does not start again the wait for
/// room of its large job: its own small jobs would keep it waiting for ever.
#[test]
fn a_quota_reached_for_a_while_does_not_forget_how_long_a_job_waited() {
    let after = Duration::from_secs(2);
    let quota = runix_api::Quota::parse("*=2").unwrap();
    let server = start_that_makes_room(after, vec![quota]);
    let only = four_at_once(&server, "only-box");
    let small = || submit_workflow(&server, &asks(1, "normal"));
    let mut runs = give(&only, small());
    let large = submit_workflow(&server, &asks(4, "normal"));
    assert!(only.next().unwrap().is_none());
    assert!(waiting(&server, large).contains("3 of 4 CPUs free"));
    let since = std::time::Instant::now();
    // Always one small job running, and two for a moment: the quota.
    loop {
        let waited = since.elapsed() >= after;
        let next = small();
        let given = only.next().unwrap();
        if waited {
            assert!(given.is_none(), "another small job, before the large one");
            break;
        }
        let given = match given {
            Some(given) => given.task,
            // The wait ended in between.
            None => break,
        };
        assert_eq!(given.pipeline, next);
        assert!(waiting(&server, large).starts_with("the quota of the organisation"));
        only.finish(runs, passed()).unwrap();
        runs = given;
        std::thread::sleep(Duration::from_millis(100));
    }
    only.finish(runs, passed()).unwrap();
    give(&only, large);
}
