//! `concurrency: { group, limit }` of a workflow, on a real server: no more pipelines of
//! its group than its limit run at a time. The others wait, say why, and go as soon as one
//! ends; those of another repository, or of no group, are not held by it.

use std::time::{Duration, Instant};

use runix_executor::{JobResult, Status};
use runix_runner::Client;
use runix_runner::protocol::{self, JobState, PipelineView, Register, Source, Submit, Submitted};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "turns-owner-token-0123456789";
const APP: &str = "https://git.example.org/acme/app.git";
/// Two jobs, one after the other.
const JOBS: &str = "  jobs:\n    a:\n      runner: linux\n      steps: [{ run: 'true' }]\n    b:\n      runner: linux\n      depends_on: [a]\n      steps: [{ run: 'true' }]\n";

fn start() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        // The agent here says nothing between two calls: a machine that stalls for half a
        // minute would have it lost, its job ended, and the next pipeline go.
        offline_after: Duration::from_secs(3600),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-turns-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify: runix_notifications::Settings::default(),
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, runix_api::router(config)).await
            })
    });
    address
}

/// Submits a pipeline whose `pipeline:` starts with these lines.
fn submit(server: &str, repository: &str, head: &str, jobs: &str) -> u64 {
    let submitted: Submitted = ureq::post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: format!("pipeline:\n  name: ci\n{head}{jobs}"),
            source: Source {
                repository: repository.into(),
                revision: "abc123".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    submitted.pipeline
}

fn group(limit: u32) -> String {
    format!("  concurrency: {{ group: main, limit: {limit} }}\n")
}

fn post(server: &str, path: &str) {
    ureq::post(format!("{server}/api/v1/pipelines/{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
}

/// Why the first job of a pipeline that waits does.
fn waiting(server: &str, pipeline: u64) -> Option<String> {
    let view: PipelineView = ureq::get(format!("{server}{}", protocol::pipeline(pipeline)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let job = (view.jobs.into_iter()).find(|j| j.state == JobState::Queued);
    job.unwrap().waiting
}

fn agent(server: &str) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 8,
            organisations: Vec::new(),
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
                    cpus: 8,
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

/// The pipelines and the jobs it is given, until none is left for it.
fn given(agent: &Client) -> Vec<protocol::Task> {
    std::iter::from_fn(|| agent.next().unwrap())
        .map(|a| a.task)
        .collect()
}

fn pass(agent: &Client, task: protocol::Task) {
    let result = JobResult {
        id: "job".into(),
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
    agent.finish(task, result).unwrap();
}

fn task(pipeline: u64, job: usize) -> protocol::Task {
    protocol::Task { pipeline, job }
}

#[test]
fn a_group_runs_no_more_pipelines_at_a_time_than_its_limit() {
    let server = start();
    let agent = agent(&server);
    let first = submit(&server, APP, &group(1), JOBS);
    assert_eq!(given(&agent), [task(first, 0)]);

    let second = submit(&server, APP, &group(1), JOBS);
    let urgent = submit(
        &server,
        APP,
        &format!("{}  priority: high\n", group(1)),
        JOBS,
    );
    // The group of another repository, another group, and none.
    let elsewhere = submit(
        &server,
        "https://git.example.org/acme/web.git",
        &group(1),
        JOBS,
    );
    let other = submit(
        &server,
        APP,
        "  concurrency: { group: docs, limit: 1 }\n",
        JOBS,
    );
    let free = submit(&server, APP, "", JOBS);
    let mut others = given(&agent);
    others.sort_by_key(|t| t.pipeline);
    assert_eq!(others, [task(elsewhere, 0), task(other, 0), task(free, 0)]);
    let why = format!("the concurrency group main: 1 pipeline at once, #{first} before it");
    assert_eq!(waiting(&server, second), Some(why.clone()));
    assert_eq!(waiting(&server, urgent), Some(why));

    // Between two of its jobs, it keeps its place.
    pass(&agent, task(first, 0));
    assert_eq!(given(&agent), [task(first, 1)]);
    // It ends: the one of a higher priority first, though an agent already waits.
    std::thread::scope(|scope| {
        let next = scope.spawn(|| {
            let began = Instant::now();
            (
                agent.next_within(Duration::from_secs(20)).unwrap(),
                began.elapsed(),
            )
        });
        std::thread::sleep(Duration::from_millis(500));
        pass(&agent, task(first, 1));
        let (job, took) = next.join().unwrap();
        assert_eq!(job.map(|a| a.task), Some(task(urgent, 0)));
        assert!(took < Duration::from_secs(10), "{took:?}");
    });
    assert_eq!(given(&agent), []);
    // Cancelled, it gives its place back too, once its job is over.
    post(&server, &format!("{urgent}/cancel"));
    assert_eq!(given(&agent), [], "its agent did not stop it yet");
    let why = format!("the concurrency group main: 1 pipeline at once, #{urgent} before it");
    assert_eq!(waiting(&server, second), Some(why));
    pass(&agent, task(urgent, 0));
    assert_eq!(given(&agent), [task(second, 0)]);
}

#[test]
fn a_pipeline_that_waits_for_someone_lets_the_next_go() {
    let server = start();
    let agent = agent(&server);
    let deploys = JOBS.replace("depends_on: [a]", "manual: true\n      depends_on: [a]");
    let first = submit(&server, APP, &group(1), &deploys);
    let second = submit(&server, APP, &group(1), JOBS);
    let third = submit(&server, APP, &group(1), JOBS);
    post(&server, &format!("{second}/pause"));
    assert_eq!(given(&agent), [task(first, 0)]);

    // The first waits for an approval, the second is paused: the third goes.
    pass(&agent, task(first, 0));
    assert_eq!(given(&agent), [task(third, 0)]);
    // Approved, it waits for its turn like the others.
    post(&server, &format!("{first}/jobs/1/approve"));
    post(&server, &format!("{second}/resume"));
    assert_eq!(given(&agent), []);
    let why = format!("the concurrency group main: 1 pipeline at once, #{third} before it");
    assert_eq!(waiting(&server, first), Some(why));
    // Those that began go before those that did not.
    pass(&agent, task(third, 0));
    assert_eq!(given(&agent), [task(first, 1)]);
    pass(&agent, task(first, 1));
    assert_eq!(given(&agent), [task(third, 1)]);
    pass(&agent, task(third, 1));
    assert_eq!(given(&agent), [task(second, 0)]);
}

#[test]
fn a_group_of_two_runs_two() {
    let server = start();
    let agent = agent(&server);
    let ids: Vec<u64> = (0..4)
        .map(|_| submit(&server, APP, &group(2), JOBS))
        .collect();
    assert_eq!(given(&agent), [task(ids[0], 0), task(ids[1], 0)]);
    let why = format!(
        "the concurrency group main: 2 pipelines at once, #{}, #{} before it",
        ids[0], ids[1]
    );
    assert_eq!(waiting(&server, ids[3]), Some(why));
}

#[test]
fn a_group_is_one_for_each_place_a_parameter_names() {
    let server = start();
    let agent = agent(&server);
    let deploy = |to: &str| {
        let submitted: protocol::Submitted =
            ureq::post(format!("{server}{}", protocol::PIPELINES))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .send_json(Submit {
                    workflow: "parameters: { to: staging }\npipeline:\n  concurrency: { group: \"deploy ${{ parameters.to }}\", limit: 1 }\n  jobs:\n    deploy:\n      runner: linux\n      steps: [{ run: ./deploy.sh }]\n".into(),
                    source: Source {
                        repository: APP.into(),
                        revision: "abc123".into(),
                    },
                    branch: Some("main".into()),
                    tag: None,
                    event: None,
                    approve: Vec::new(),
                    parameters: [("to".to_owned(), to.to_owned())].into(),
                })
                .unwrap()
                .body_mut()
                .read_json()
                .unwrap();
        submitted.pipeline
    };
    let (first, second, elsewhere) = (deploy("staging"), deploy("staging"), deploy("production"));
    let mut runs = given(&agent);
    runs.sort_by_key(|t| t.pipeline);
    assert_eq!(runs, [task(first, 0), task(elsewhere, 0)]);
    let why =
        format!("the concurrency group deploy staging: 1 pipeline at once, #{first} before it");
    assert_eq!(waiting(&server, second), Some(why));
    pass(&agent, task(first, 0));
    assert_eq!(given(&agent), [task(second, 0)]);
}
