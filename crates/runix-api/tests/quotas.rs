//! The quotas of the organisations: a real server, a real agent asking for jobs. An
//! organisation runs no more jobs at once than its quota; the others wait, say why, and
//! go as soon as one of its jobs ends. Other organisations are not held by it.

use std::time::Duration;

use runix_executor::Status;
use runix_runner::Client;
use runix_runner::protocol::{
    self, OrganisationView, PipelineView, Register, Source, Submit, Submitted,
};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "quota-owner-token-0123456789";

fn start(quotas: Vec<runix_api::Quota>) -> String {
    let (address, stop) = start_at("127.0.0.1:0", quotas, None);
    // Serves until the test ends.
    std::mem::forget(stop);
    format!("http://{address}")
}

/// A server on `address` with the quotas it starts with, on the database at `database` if
/// any; it stops when the sender is dropped.
fn start_at(
    address: &str,
    quotas: Vec<runix_api::Quota>,
    database: Option<&str>,
) -> (String, std::sync::mpsc::Sender<()>) {
    start_notifying(
        address,
        quotas,
        database,
        runix_notifications::Settings::default(),
    )
}

/// The same, telling the channels of `notify`.
fn start_notifying(
    address: &str,
    quotas: Vec<runix_api::Quota>,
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
        data: std::env::temp_dir().join(format!("runix-quotas-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            quotas,
            ..runix_api::Policy::default()
        },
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

/// `PUT /api/v1/organisations/{name}/quota`: its status, and the quota it has then.
fn set_quota(server: &str, organisation: &str, jobs: Option<usize>) -> (u16, String) {
    let mut answer = http()
        .put(format!(
            "{server}{}/{organisation}/quota",
            protocol::ORGANISATIONS
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(protocol::SetQuota { jobs })
        .unwrap();
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
    )
}

fn submit(server: &str, repository: &str) -> u64 {
    submit_workflow(
        server,
        repository,
        "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
    )
}

fn submit_workflow(server: &str, repository: &str, workflow: &str) -> u64 {
    let submitted: Submitted = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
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

fn agent(server: &str) -> Client {
    agent_that_is(server, "real")
}

/// An agent of a machine that is there (`real`), or not (`simulated`).
fn agent_that_is(server: &str, execution: &str) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 4,
            organisations: Vec::new(),
            profile: Profile {
                tags: Vec::new(),
                most: Default::default(),
                machine: Machine {
                    gpus: 0,
                    name: "builder".into(),
                    platform: "linux".into(),
                    execution: execution.into(),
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
fn an_organisation_runs_no_more_jobs_at_once_than_its_quota() {
    for bad in ["acme", "acme=0", "acme=x", "=2", "a/b=2"] {
        assert!(runix_api::Quota::parse(bad).is_err(), "{bad}");
    }
    let server = start(vec![
        runix_api::Quota::parse("acme=1").unwrap(),
        runix_api::Quota::parse("*=2").unwrap(),
    ]);
    let first = submit(&server, "https://github.com/acme/api.git");
    let second = submit(&server, "git@github.com:acme/web.git");
    let other = submit(&server, "https://github.com/other/app.git");
    let agent = agent(&server);

    // A machine with room for 4: one job of acme, then one of another organisation.
    let a = agent.next().unwrap().expect("a job of acme");
    assert_eq!(a.task.pipeline, first);
    let b = agent.next().unwrap().expect("a job of other");
    assert_eq!(b.task.pipeline, other);
    assert!(agent.next().unwrap().is_none());

    // The second of acme waits, and says why.
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{second}"));
    assert_eq!(view.jobs[0].state, protocol::JobState::Queued);
    assert_eq!(
        view.jobs[0].waiting.as_deref(),
        Some("the quota of the organisation acme: 1 job at once, 1 running")
    );
    let organisations: Vec<OrganisationView> = get(&server, protocol::ORGANISATIONS);
    assert_eq!(
        organisations,
        [
            OrganisationView {
                name: "acme".into(),
                projects: vec!["acme/api".into(), "acme/web".into()],
                pipelines: 2,
                running: 1,
                held: 1,
                quota: Some(1),
                agents: Vec::new(),
            },
            OrganisationView {
                name: "other".into(),
                projects: vec!["other/app".into()],
                pipelines: 1,
                running: 1,
                held: 0,
                quota: Some(2),
                agents: Vec::new(),
            },
        ]
    );

    // Its job ends: the next goes.
    agent.finish(a.task, passed()).unwrap();
    let c = agent.next().unwrap().expect("the second job of acme");
    assert_eq!(c.task.pipeline, second);
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{second}"));
    assert_eq!(view.jobs[0].waiting, None);
}

#[test]
fn a_quota_changed_while_the_server_runs_holds_or_releases_jobs_at_once() {
    let server = start(vec![runix_api::Quota::parse("acme=1").unwrap()]);
    let first = submit(&server, "https://github.com/acme/api.git");
    let second = submit(&server, "https://github.com/acme/web.git");
    let agent = agent(&server);
    let a = agent.next().unwrap().expect("a job of acme");
    assert_eq!(a.task.pipeline, first);
    assert!(agent.next().unwrap().is_none());

    // Nothing that is not a quota.
    for (organisation, jobs) in [("acme", Some(0)), ("a%2Fb", Some(2)), ("a%20b", None)] {
        let (status, body) = set_quota(&server, organisation, jobs);
        assert_eq!(status, 400, "{organisation}: {body}");
    }

    // Raised to 2: the job waiting for it goes at once, without any job ending.
    let (status, body) = set_quota(&server, "ACME", Some(2));
    assert_eq!(status, 200, "{body}");
    let set: protocol::QuotaView = serde_json::from_str(&body).unwrap();
    assert_eq!(
        set,
        protocol::QuotaView {
            organisation: "acme".into(),
            jobs: Some(2)
        }
    );
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{second}"));
    assert_eq!(view.jobs[0].waiting, None);
    let b = agent.next().unwrap().expect("the second job of acme");
    assert_eq!(b.task.pipeline, second);

    // A third waits for the new quota; for that of every organisation once acme has none
    // of its own; and goes once there is no quota at all.
    let third = submit(&server, "https://github.com/acme/api.git");
    assert!(agent.next().unwrap().is_none());
    let waiting = |server: &str| -> Option<String> {
        let view: PipelineView = get(server, &format!("/api/v1/pipelines/{third}"));
        view.jobs[0].waiting.clone()
    };
    assert_eq!(
        waiting(&server).as_deref(),
        Some("the quota of the organisation acme: 2 jobs at once, 2 running")
    );
    assert_eq!(set_quota(&server, "*", Some(2)).0, 200);
    let (status, body) = set_quota(&server, "acme", None);
    assert_eq!(status, 200, "{body}");
    let set: protocol::QuotaView = serde_json::from_str(&body).unwrap();
    assert_eq!(set.jobs, Some(2), "that of every organisation");
    assert_eq!(
        waiting(&server).as_deref(),
        Some("the quota of the organisation acme: 2 jobs at once, 2 running")
    );
    assert!(agent.next().unwrap().is_none());
    let organisations: Vec<OrganisationView> = get(&server, protocol::ORGANISATIONS);
    assert_eq!(organisations[0].quota, Some(2));
    assert_eq!(organisations[0].held, 1);

    let (status, body) = set_quota(&server, "*", None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(waiting(&server), None);
    let c = agent.next().unwrap().expect("the third job of acme");
    assert_eq!(c.task.pipeline, third);
    let organisations: Vec<OrganisationView> = get(&server, protocol::ORGANISATIONS);
    assert_eq!(organisations[0].quota, None);
    assert_eq!(organisations[0].running, 3);
}

#[test]
fn a_quota_changed_while_the_server_runs_is_kept_over_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let flags = || {
        vec![
            runix_api::Quota::parse("acme=1").unwrap(),
            runix_api::Quota::parse("other=3").unwrap(),
        ]
    };
    let (address, first) = start_at("127.0.0.1:0", flags(), Some(&postgres.url));
    let server = format!("http://{address}");
    assert_eq!(set_quota(&server, "acme", Some(5)).0, 200);
    assert_eq!(set_quota(&server, "other", None).0, 200);
    assert_eq!(set_quota(&server, "new", Some(2)).0, 200);
    drop(first);

    // Another server on the same database, with the same flags: what was changed while
    // the first ran wins over them, a quota removed included.
    let (address, _second) = start_at("127.0.0.1:0", flags(), Some(&postgres.url));
    let server = format!("http://{address}");
    submit(&server, "https://github.com/other/app.git");
    let organisations: Vec<OrganisationView> = get(&server, protocol::ORGANISATIONS);
    let quotas: Vec<(&str, Option<usize>)> = organisations
        .iter()
        .map(|o| (o.name.as_str(), o.quota))
        .collect();
    assert_eq!(
        quotas,
        [("acme", Some(5)), ("new", Some(2)), ("other", None)]
    );
}

#[test]
fn a_pipeline_held_by_the_quota_of_its_organisation_is_told_once() {
    use std::sync::{Arc, Mutex};
    // A webhook that keeps what it gets.
    let got: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let receiver = {
        let got = got.clone();
        let app = axum::Router::new().route(
            "/hook",
            axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let got = got.clone();
                async move {
                    got.lock().unwrap().push(body);
                    "ok"
                }
            }),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    axum::serve(listener, app).await
                })
        });
        address
    };
    // Stuck at once, to see that a job held by the quota is not.
    let notify = runix_notifications::Settings {
        channels: runix_notifications::parse(&format!(
            "channels:\n  - kind: webhook\n    url: {receiver}/hook\n    events: [quota, stuck]\n"
        ))
        .unwrap(),
        stuck_after: Duration::ZERO,
        ..runix_notifications::Settings::default()
    };
    let (address, stop) = start_notifying(
        "127.0.0.1:0",
        vec![runix_api::Quota::parse("acme=1").unwrap()],
        None,
        notify,
    );
    let server = format!("http://{address}");
    let agent = agent(&server);
    let first = submit(&server, "https://github.com/acme/api.git");
    let second = submit(&server, "https://github.com/acme/web.git");
    let a = agent.next().unwrap().expect("the job of the first");
    assert_eq!(a.task.pipeline, first);
    assert!(agent.next().unwrap().is_none());
    for _ in 0..3 {
        let _: PipelineView = get(&server, &format!("/api/v1/pipelines/{second}"));
    }
    let started = std::time::Instant::now();
    while got.lock().unwrap().is_empty() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let told = got.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["event"], "quota");
    assert_eq!(
        told[0]["title"],
        format!("main #{second} waits for the quota of its organisation")
    );
    assert_eq!(
        told[0]["text"],
        "build: the quota of the organisation acme: 1 job at once, 1 running"
    );
    // Its job ends: the second goes, nothing more is told.
    agent.finish(a.task, passed()).unwrap();
    assert!(agent.next().unwrap().is_some());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(got.lock().unwrap().len(), 1);
    drop(stop);
}

/// A job played on a machine that is not there takes no place in the quota.
#[test]
fn a_simulated_job_holds_no_real_one() {
    let server = start(vec![runix_api::Quota::parse("acme=1").unwrap()]);
    let (agent, played) = (agent(&server), agent_that_is(&server, "simulated"));
    let simulated = submit_workflow(
        &server,
        "https://github.com/acme/api.git",
        "jobs:\n  build:\n    machine: { os: linux, execution: simulated }\n    steps: [{ run: 'true' }]\n",
    );
    let given = played.next().unwrap().expect("the simulated job");
    assert_eq!(given.task.pipeline, simulated);
    let real = submit(&server, "https://github.com/acme/api.git");
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{real}"));
    assert_eq!(view.jobs[0].waiting, None);
    let organisations: Vec<OrganisationView> = get(&server, protocol::ORGANISATIONS);
    assert_eq!(organisations[0].running, 0, "{organisations:?}");
    let given = agent.next().unwrap().expect("the real job");
    assert_eq!(given.task.pipeline, real);
    // The real one counts.
    let second = submit(&server, "https://github.com/acme/api.git");
    assert!(agent.next().unwrap().is_none());
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{second}"));
    assert_eq!(
        view.jobs[0].waiting.as_deref(),
        Some("the quota of the organisation acme: 1 job at once, 1 running")
    );
}
