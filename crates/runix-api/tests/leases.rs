//! The leases of the dynamic secrets outlive the server that got them: the next one on its
//! database revokes them once their job has ended, and again when Vault does not answer.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, put};
use runix_executor::{JobResult, Status};
use runix_runner::Client;
use runix_runner::protocol::{self, JobState, PipelineView, Register, Source, Submit, Submitted};
use runix_runner_agent::{Capability, Machine, Profile};
use serde_json::{Value, json};

const TOKEN: &str = "leases-test-token-0123456789";
const REPOSITORY: &str = "https://example.org/app.git";

/// What the Vault of the test was asked, in order; how many revocations it still fails.
#[derive(Default)]
struct Vault {
    issued: u32,
    revoked: Vec<(String, u16)>,
    failing: u32,
}

type Shared = Arc<Mutex<Vault>>;

async fn issue(State(vault): State<Shared>) -> axum::Json<Value> {
    let mut vault = vault.lock().unwrap();
    vault.issued += 1;
    axum::Json(json!({
        "lease_id": format!("database/creds/ci/{}", vault.issued),
        "data": { "username": format!("v-ci-{}", vault.issued), "password": "pw-5cd1a7" },
    }))
}

async fn revoke(State(vault): State<Shared>, axum::Json(asked): axum::Json<Value>) -> StatusCode {
    let mut vault = vault.lock().unwrap();
    let code = if vault.failing > 0 {
        vault.failing -= 1;
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::NO_CONTENT
    };
    let lease = asked["lease_id"].as_str().unwrap().to_owned();
    vault.revoked.push((lease, code.as_u16()));
    code
}

fn config(data: PathBuf) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(60),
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
    }
}

/// An application on `address`: where it is, and what stops it once dropped.
fn serve<F>(address: &str, app: F) -> (String, std::sync::mpsc::Sender<()>)
where
    F: Future<Output = axum::Router> + Send + 'static,
{
    let listener = std::net::TcpListener::bind(address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let bound = listener.local_addr().unwrap().to_string();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(app);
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

fn machine() -> Register {
    Register {
        token: TOKEN.into(),
        name: "builder".into(),
        capacity: 1,
        organisations: Vec::new(),
        projects: Vec::new(),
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
                cpus: 2,
                memory: 4 << 30,
                disk_free: 20 << 30,
            },
            capabilities: vec![Capability {
                name: "git".into(),
                available: true,
                detail: "test".into(),
            }],
            simulators: Vec::new(),
            pools: runix_runner_agent::pools("linux", |n| n == "git"),
        },
        secret: None,
    }
}

fn passed() -> JobResult {
    JobResult {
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

// One test in this file: the server finds its Vault in the environment.
#[test]
fn a_lease_is_revoked_by_the_next_server() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let vault = Shared::default();
    let app = axum::Router::new()
        .route("/v1/database/creds/ci", get(issue))
        .route("/v1/sys/leases/revoke", put(revoke))
        .with_state(vault.clone());
    let (at, _vault) = serve("127.0.0.1:0", async { app });
    // Nothing else runs in this process yet.
    unsafe {
        std::env::set_var("VAULT_ADDR", format!("http://{at}"));
        std::env::set_var("VAULT_TOKEN", "test");
    }
    let data = std::env::temp_dir().join(format!("runix-leases-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let open = |address: &str| {
        let (url, data) = (postgres.url.clone(), data.clone());
        serve(address, async move {
            let db = runix_db::Db::connect(&url).await.unwrap();
            runix_api::open(config(data), db).await.unwrap()
        })
    };
    let (address, first) = open("127.0.0.1:0");
    let server = format!("http://{address}");

    // A dynamic secret (issued once to see that it can be, and given back), and its job.
    let set = http()
        .put(format!("{server}/api/v1/secrets/DB"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(json!({
            "repository": REPOSITORY, "value": "", "from": "vault-dynamic:database/creds/ci",
        }))
        .unwrap();
    assert_eq!(set.status(), 201);
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    secrets: [DB]\n    steps:\n      - run: make\n"
                .into(),
            source: Source {
                repository: REPOSITORY.into(),
                revision: "abc123".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;
    let mut agent = Client::new(&server);
    agent.register(&machine()).unwrap();
    let job = agent.next().unwrap().expect("a job");
    let given = |name: &str| (job.secrets.iter()).any(|(n, v)| n == "DB_USERNAME" && v.0 == name);
    assert!(given("v-ci-2"));
    let revoked = || vault.lock().unwrap().revoked.clone();
    assert_eq!(revoked(), [("database/creds/ci/1".to_owned(), 204)]);

    // The server stops as the job runs; the next one leaves its lease as long as it does.
    drop(first);
    std::thread::sleep(Duration::from_millis(1_300));
    let (_, _second) = open(&address);
    std::thread::sleep(Duration::from_secs(7));
    assert_eq!(revoked().len(), 1);

    // It ends: revoked, and again as Vault did not answer; then no more.
    vault.lock().unwrap().failing = 1;
    agent.report(job.task, 1, passed(), Vec::new()).unwrap();
    let v: PipelineView = http()
        .get(format!("{server}{}", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed));
    let kept = "SELECT jsonb_array_length(value) FROM server_state WHERE name = 'leases'";
    let begun = Instant::now();
    while postgres.psql(kept).unwrap() != "0" {
        assert!(begun.elapsed() < Duration::from_secs(60), "{:?}", revoked());
        std::thread::sleep(Duration::from_millis(500));
    }
    let lease = "database/creds/ci/2".to_owned();
    assert_eq!(revoked()[1..], [(lease.clone(), 503), (lease, 204)]);
    let _ = std::fs::remove_dir_all(&data);
}
