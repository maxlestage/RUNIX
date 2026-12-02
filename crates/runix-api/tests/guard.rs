//! Hardening: limits per address, a lock-out after failed authentications, the audit
//! trail and the security headers, against a real server.

use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry, SetSecret};
use sha2::{Digest, Sha256};

const TOKEN: &str = "guard-test-token-0123456789";

fn config(name: &str, limits: runix_api::Limits) -> runix_api::Config {
    let data = std::env::temp_dir().join(format!("runix-guard-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits,
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
    }
}

/// A server as `runix server` serves it (with the address of each client).
fn start(app: impl FnOnce() -> axum::Router + Send + 'static) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let app = app();
                ready.send(()).unwrap();
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, app).await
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

fn get(server: &str, path: &str, token: &str) -> ureq::http::Response<ureq::Body> {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .unwrap()
}

fn trail(server: &str) -> Vec<AuditEntry> {
    get(server, &format!("{}?limit=50", protocol::AUDIT), TOKEN)
        .body_mut()
        .read_json()
        .unwrap()
}

#[test]
fn an_address_that_asks_too_much_waits() {
    let limits = runix_api::Limits {
        per_second: 5,
        burst: 5,
        auth_failures: 0,
    };
    let server = start(move || runix_api::router(config("rate", limits)));
    for _ in 0..5 {
        assert_eq!(get(&server, protocol::AGENTS, TOKEN).status(), 200);
    }
    let refused = get(&server, protocol::AGENTS, TOKEN);
    assert_eq!(refused.status(), 429);
    assert_eq!(refused.headers()["retry-after"], "1");
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(get(&server, protocol::AGENTS, TOKEN).status(), 200);
}

#[test]
fn failed_authentications_lock_the_address_out() {
    let limits = runix_api::Limits {
        per_second: 0,
        burst: 0,
        auth_failures: 3,
    };
    let server = start(move || runix_api::router(config("auth", limits)));
    for _ in 0..3 {
        assert_eq!(
            get(&server, protocol::AGENTS, "guessed-token").status(),
            401
        );
    }
    // Even the right token, now: the address waits for the end of the minute.
    let locked = get(&server, protocol::AGENTS, TOKEN);
    assert_eq!(locked.status(), 429);
    let wait: u64 = locked.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=61).contains(&wait), "{wait}");
}

#[test]
fn every_action_is_in_the_audit_trail_and_answers_are_guarded() {
    let server = start(|| runix_api::router(config("audit", runix_api::Limits::default())));
    let response = get(&server, protocol::AGENTS, TOKEN);
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(response.headers()["x-frame-options"], "DENY");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");

    let put = http()
        .put(format!("{server}{}", protocol::secret("DEPLOY_KEY")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(SetSecret {
            repository: "https://example.org/app.git".into(),
            branches: Vec::new(),
            value: runix_secrets::Value("s3cr3t-value".into()),
        })
        .unwrap();
    assert!(put.status().is_success(), "{}", put.status());
    let delete = http()
        .delete(format!(
            "{server}{}?repository={}",
            protocol::secret("DEPLOY_KEY"),
            protocol::encode("https://example.org/app.git")
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert!(delete.status().is_success());
    let login = http()
        .post(format!("{server}/login"))
        .send_form([("token", "not-the-token")])
        .unwrap();
    assert_eq!(login.status(), 401);

    let entries = trail(&server);
    let fingerprint: String = Sha256::digest(TOKEN.as_bytes())[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let summary: Vec<(String, String, String, u16)> = entries
        .iter()
        .map(|e| (e.actor.clone(), e.method.clone(), e.path.clone(), e.status))
        .collect();
    let token = format!("token:{fingerprint}");
    assert_eq!(
        summary,
        [
            ("anonymous".into(), "POST".into(), "/login".into(), 401),
            (
                token.clone(),
                "DELETE".into(),
                "/api/v1/secrets/DEPLOY_KEY".into(),
                delete.status().as_u16()
            ),
            (
                token,
                "PUT".into(),
                "/api/v1/secrets/DEPLOY_KEY".into(),
                put.status().as_u16()
            ),
        ]
    );
    assert_eq!(entries[1].route, "/api/v1/secrets/{name}");
    assert_eq!(entries[1].ip, "127.0.0.1");
    // Neither the token nor the value of the secret is anywhere in the trail.
    let text = serde_json::to_string(&entries).unwrap();
    assert!(!text.contains(TOKEN) && !text.contains("s3cr3t"));
    // Reading the trail needs a token.
    assert_eq!(get(&server, protocol::AUDIT, "nope").status(), 401);
}

#[test]
fn the_audit_trail_outlives_the_server() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let on_db = |name: &'static str| {
        let url = postgres.url.clone();
        start(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config(name, runix_api::Limits::default()), db)
                        .await
                        .unwrap()
                })
            })
        })
    };
    let first = on_db("db-1");
    let r = http()
        .delete(format!("{first}{}", protocol::secret("OLD")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let status = r.status().as_u16();
    let second = on_db("db-2");
    let entries = trail(&second);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(
        (
            entries[0].method.as_str(),
            entries[0].path.as_str(),
            entries[0].status
        ),
        ("DELETE", "/api/v1/secrets/OLD", status)
    );
}
