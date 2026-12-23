//! A server that deployed for years: a deployment, an incident or an environment that
//! changes is written alone, never the whole journal, which every request would wait for.

use std::net::TcpListener;
use std::time::{Duration, Instant};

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
