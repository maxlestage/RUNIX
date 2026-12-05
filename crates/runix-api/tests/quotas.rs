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
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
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
    format!("http://{address}")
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

fn submit(server: &str, repository: &str) -> u64 {
    let submitted: Submitted = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n".into(),
            source: Source {
                repository: repository.into(),
                revision: "abc123".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
        })
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    submitted.pipeline
}

fn agent(server: &str) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 4,
            profile: Profile {
                machine: Machine {
                    name: "builder".into(),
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
        cache: None,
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
            },
            OrganisationView {
                name: "other".into(),
                projects: vec!["other/app".into()],
                pipelines: 1,
                running: 1,
                held: 0,
                quota: Some(2),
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
