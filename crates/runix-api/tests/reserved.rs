//! Runners reserved to organisations: a real server, real agents asking for jobs. A
//! machine reserved to acme takes the jobs of acme only; the shared ones take every job,
//! and a job of another organisation is placed among them alone, whatever the reserved
//! machine has free. A job no shared machine can take says which are reserved.

use std::time::Duration;

use runix_runner::protocol::{self, AgentView, PipelineView, Register, Source, Submit, Submitted};
use runix_runner::{Client, Error};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "reserved-owner-token-0123456789";

fn start() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-reserved-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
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

fn waiting(server: &str, pipeline: u64) -> Option<String> {
    let view: PipelineView = get(server, &format!("/api/v1/pipelines/{pipeline}"));
    view.jobs[0].waiting.clone()
}

fn register(
    server: &str,
    name: &str,
    capacity: usize,
    organisations: &[&str],
) -> Result<Client, Error> {
    let mut client = Client::new(server);
    client.register(&Register {
        token: TOKEN.into(),
        name: name.into(),
        capacity,
        organisations: organisations.iter().map(|o| (*o).to_owned()).collect(),
        profile: Profile {
            machine: Machine {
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
    })?;
    Ok(client)
}

#[test]
fn a_runner_reserved_to_an_organisation_takes_its_jobs_only() {
    let server = start();
    for bad in ["a/b", "*", "", "a b"] {
        match register(&server, "bad", 1, &[bad]) {
            Err(Error::Refused(400, why)) => assert!(why.contains("not an organisation"), "{why}"),
            Err(e) => panic!("{bad}: {e}"),
            Ok(_) => panic!("{bad}: registered"),
        }
    }
    let acme = register(&server, "acme-box", 4, &["ACME", "acme"]).unwrap();

    // Only a machine reserved to acme: a job of another organisation waits, and says why.
    let zero = submit(&server, "https://github.com/other/zero.git");
    assert!(acme.next().unwrap().is_none());
    assert_eq!(
        waiting(&server, zero).as_deref(),
        Some("acme-box: reserved to acme")
    );

    // A shared machine takes it.
    let shared = register(&server, "shared", 2, &[]).unwrap();
    let a = shared.next().unwrap().expect("the job of other");
    assert_eq!(a.task.pipeline, zero);

    // Another one goes to the shared machine, busier than the reserved one: it is not for
    // the reserved one, so it does not wait for it.
    let two = submit(&server, "https://github.com/other/two.git");
    let b = shared.next().unwrap().expect("the second job of other");
    assert_eq!(b.task.pipeline, two);

    // The shared machine full, a third waits for it, not for the reserved one.
    let three = submit(&server, "https://github.com/other/three.git");
    assert!(acme.next().unwrap().is_none());
    assert!(shared.next().unwrap().is_none());
    let why = waiting(&server, three).expect("it waits");
    assert!(!why.contains("acme-box"), "{why}");

    // A job of acme goes to the machine reserved to it.
    let mine = submit(&server, "git@github.com:acme/api.git");
    let c = acme.next().unwrap().expect("the job of acme");
    assert_eq!(c.task.pipeline, mine);
    assert_eq!(waiting(&server, three), Some(why));

    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    let reserved: Vec<(&str, Vec<String>)> = agents
        .iter()
        .map(|a| (a.name.as_str(), a.organisations.clone()))
        .collect();
    assert_eq!(
        reserved,
        [
            ("acme-box", vec!["acme".to_owned()]),
            ("shared", Vec::new())
        ]
    );
}
