//! The second build of a `reproducible:` job, as the server queues it: where it goes, what
//! an agent that does not know the word is worth, and a server that stops between the two.
//! The builds themselves are tested with real agents (`runix-cli`, `tests/rebuild.rs`).

use std::time::Duration;

use runix_executor::Status;
use runix_runner::Client;
use runix_runner::protocol::{
    self, Assignment, Comparison, PipelineView, Register, Source, StoredArtifact, Submit,
    Submitted, Verdict,
};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "rebuild-owner-token-0123456789";

/// A server on `address`, on the database at `database` if any; it stops when the sender is
/// dropped.
fn start(address: &str, database: Option<&str>) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind(address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let bound = listener.local_addr().unwrap().to_string();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-rebuild-{}", std::process::id())),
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

fn view(server: &str, id: u64) -> PipelineView {
    get(server, &protocol::pipeline(id))
}

fn log(server: &str, id: u64) -> String {
    http()
        .get(format!("{server}/api/v1/pipelines/{id}/jobs/0/log"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

fn submit(server: &str) -> u64 {
    let mut answer = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    reproducible: true\n    steps: [{ run: 'true' }]\n".into(),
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

/// The job passed, with one file that holds `text`; `clean` when its agent knows the word.
fn built(agent: &Client, given: &Assignment, text: &str, clean: bool) {
    let sha256 = runix_artifacts::sha256_of_bytes(text.as_bytes());
    if !agent
        .missing(std::slice::from_ref(&sha256))
        .unwrap()
        .is_empty()
    {
        agent
            .upload_bytes(&sha256, text.as_bytes().to_vec())
            .unwrap();
    }
    let artifact: StoredArtifact = serde_json::from_value(serde_json::json!({
        "name": "out",
        "files": [{ "path": "out", "sha256": sha256, "size": text.len() }],
    }))
    .unwrap();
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
        clean,
    };
    agent
        .finish_with(given.task, result, vec![artifact])
        .unwrap();
}

#[test]
fn an_agent_that_does_not_know_the_word_proves_nothing() {
    let (address, _stop) = start("127.0.0.1:0", None);
    let server = format!("http://{address}");
    let old = agent(&server, "old");
    // It obeyed nothing, and does not say it did: nothing is built again.
    let id = submit(&server);
    let given = old.next().unwrap().unwrap();
    assert!(given.job.reproducible);
    built(&old, &given, "same", false);
    assert!(view(&server, id).jobs[0].rebuilt.is_none());
    let said = log(&server, id);
    assert!(said.contains("its agent does not know this word"), "{said}");
    assert!(old.next().unwrap().is_none());

    // One that knows it, then the old one: the same bytes, and yet not said identical.
    let (address, _stop) = start("127.0.0.1:0", None);
    let server = format!("http://{address}");
    let new = agent(&server, "new");
    let id = submit(&server);
    let given = new.next().unwrap().unwrap();
    assert_eq!(given.task.pipeline, id);
    let old = agent(&server, "old");
    built(&new, &given, "same", true);
    let again = view(&server, id).jobs[0].rebuilt.clone().unwrap();
    assert_eq!(again.verdict, Verdict::Pending);
    // Never to the first one, though it is free and asks before.
    assert!(new.next().unwrap().is_none());
    let given = old.next().unwrap().unwrap();
    assert_eq!(given.task.pipeline, again.pipeline);
    built(&old, &given, "same", false);
    let after = view(&server, id).jobs[0].rebuilt.clone().unwrap();
    assert_eq!(after.verdict, Verdict::NotComparable);
    assert_eq!(after.agent.as_deref(), Some("old"));
    let c: Comparison = get(&server, &protocol::compare(again.pipeline));
    assert_eq!(c.reproducible, None);
    assert!(c.jobs[0].differences[0].contains("not both built from nothing"));
}

#[test]
fn a_second_build_is_kept_over_a_restart_and_still_goes_elsewhere() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start("127.0.0.1:0", Some(&postgres.url));
    let server = format!("http://{address}");
    let (one, two) = (agent(&server, "one"), agent(&server, "two"));
    let id = submit(&server);
    let given = one.next().unwrap().unwrap();
    built(&one, &given, "first", true);
    let again = view(&server, id).jobs[0].rebuilt.clone().unwrap().pipeline;
    drop(first);
    std::thread::sleep(Duration::from_millis(1200));

    let (_, _second) = start(&address, Some(&postgres.url));
    let kept = view(&server, id);
    assert!(kept.jobs[0].clean);
    assert_eq!(kept.jobs[0].rebuilt.clone().unwrap().pipeline, again);
    // The agents are heard again; still not the one of the first build.
    one.heartbeat(Vec::new(), None).unwrap();
    two.heartbeat(Vec::new(), None).unwrap();
    assert!(one.next().unwrap().is_none());
    let given = two.next().unwrap().unwrap();
    assert_eq!(given.task.pipeline, again);
    built(&two, &given, "second", true);
    let after = view(&server, id).jobs[0].rebuilt.clone().unwrap();
    assert_eq!(after.verdict, Verdict::Different);
    let c: Comparison = get(&server, &protocol::compare(again));
    assert_eq!(c.reproducible, Some(false));
    assert_eq!(c.jobs[0].machines, ["one", "two"]);
    assert!(one.next().unwrap().is_none() && two.next().unwrap().is_none());
}

#[test]
fn a_job_that_could_not_be_built_twice_is_refused() {
    for (more, why) in [
        ("secrets: [KEY]", "a job with secrets is not built again"),
        ("manual: true", "a manual job waits for someone"),
    ] {
        let yaml = format!(
            "jobs:\n  build:\n    runner: linux\n    reproducible: true\n    {more}\n    steps: [{{ run: 'true' }}]\n"
        );
        let said = runix_workflow::parse(&yaml).unwrap_err().to_string();
        assert!(said.contains(why), "{said}");
    }
}
