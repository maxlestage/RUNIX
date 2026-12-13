//! The security policies changed while the server runs: a real server. A role with the
//! `policies` permission changes them, and the change holds at once (the badges, here);
//! others read them but may not change them; a value a policy cannot hold changes
//! nothing; every change is in the audit trail with what changed; and on PostgreSQL, a
//! policy changed wins over the options of the server when it starts again.

use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry, Policies, SetPolicies};

const TOKEN: &str = "policies-owner-token-0123456789";

/// A server, with the badges not public, on the database at `database` if any; it stops
/// when the sender is dropped.
fn start(database: Option<&str>) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-policies-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            require_sbom: true,
            ..runix_api::Policy::default()
        },
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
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
    (format!("http://{address}"), stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn policies(server: &str, token: &str) -> Policies {
    http()
        .get(format!("{server}{}", protocol::POLICIES))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

fn set(server: &str, token: &str, change: &serde_json::Value) -> (u16, String) {
    let mut answer = http()
        .put(format!("{server}{}", protocol::POLICIES))
        .header("Authorization", format!("Bearer {token}"))
        .send_json(change)
        .unwrap();
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
    )
}

/// A named token of `role`.
fn token(server: &str, name: &str, role: &str) -> String {
    let created: runix_auth::Created = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "name": name, "role": role }))
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    created.token
}

fn badge(server: &str) -> u16 {
    http()
        .get(format!("{server}/badge.svg?branch=main"))
        .call()
        .unwrap()
        .status()
        .as_u16()
}

#[test]
fn a_policy_changed_holds_at_once_and_is_in_the_audit_trail() {
    let (server, stop) = start(None);
    std::mem::forget(stop);
    let security = token(&server, "sec", "security-admin");
    let maintainer = token(&server, "lead", "maintainer");
    let viewer = token(&server, "watcher", "viewer");

    // Those it started with, read by anyone with a token.
    let start = policies(&server, &viewer);
    assert_eq!(
        start,
        Policies {
            require_sbom: true,
            ..Policies::default()
        }
    );

    // Not by a maintainer, nor a viewer.
    for who in [&maintainer, &viewer] {
        let (status, body) = set(&server, who, &serde_json::json!({ "public_badges": true }));
        assert_eq!(status, 403, "{body}");
        assert!(body.contains("change the security policies"), "{body}");
    }

    // Nothing named, or a value a policy cannot hold: nothing changes.
    assert_eq!(set(&server, &security, &serde_json::json!({})).0, 400);
    let (status, body) = set(
        &server,
        &security,
        &serde_json::json!({ "public_badges": true, "block_vulnerabilities": "severe" }),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("`severe`"), "{body}");
    assert_eq!(policies(&server, &viewer), start);
    assert_eq!(badge(&server), 401);

    // A security administrator: the badges public at once, vulnerabilities blocked.
    let change = SetPolicies {
        public_badges: Some(true),
        block_vulnerabilities: Some("HIGH".into()),
        require_sbom: Some(false),
        ..SetPolicies::default()
    };
    let (status, body) = set(&server, &security, &serde_json::to_value(&change).unwrap());
    assert_eq!(status, 200, "{body}");
    let now: Policies = serde_json::from_str(&body).unwrap();
    assert_eq!(
        now,
        Policies {
            require_sbom: false,
            block_vulnerabilities: Some("high".into()),
            public_badges: true,
            ..Policies::default()
        }
    );
    assert_eq!(policies(&server, &viewer), now);
    assert_eq!(badge(&server), 200);

    // Off again.
    let (status, _) = set(
        &server,
        &security,
        &serde_json::json!({ "public_badges": false, "block_vulnerabilities": "off" }),
    );
    assert_eq!(status, 200);
    assert_eq!(badge(&server), 401);
    assert_eq!(policies(&server, &viewer).block_vulnerabilities, None);

    // The licences: SPDX ids only, then allowed and refused at once; cleared.
    let (status, body) = set(
        &server,
        &security,
        &serde_json::json!({ "allow_licenses": ["MIT", "Apache-2.0 AND MIT"] }),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("`Apache-2.0 AND MIT`"), "{body}");
    let (status, body) = set(
        &server,
        &security,
        &serde_json::json!({ "allow_licenses": ["MIT", "Apache-2.0"], "deny_licenses": [] }),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        policies(&server, &viewer).allow_licenses,
        ["MIT", "Apache-2.0"]
    );

    // Who changed what, in the audit trail; the refusals too.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?action=policy.set", protocol::AUDIT))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let done: Vec<(&str, u16, Option<&str>)> = trail
        .iter()
        .map(|e| (e.actor.as_str(), e.status, e.object.as_deref()))
        .collect();
    assert!(
        done.contains(&(
            "token:sec",
            200,
            Some("policies require_sbom=false, block_vulnerabilities=high, public_badges=true")
        )),
        "{done:?}"
    );
    assert!(
        done.contains(&(
            "token:sec",
            200,
            Some("policies block_vulnerabilities=off, public_badges=false")
        )),
        "{done:?}"
    );
    assert!(
        done.contains(&(
            "token:sec",
            200,
            Some("policies allow_licenses=MIT,Apache-2.0, deny_licenses=none")
        )),
        "{done:?}"
    );
    assert!(done.contains(&("token:lead", 403, None)), "{done:?}");
}

#[test]
fn a_policy_changed_is_kept_over_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (server, first) = start(Some(&postgres.url));
    let (status, body) = set(
        &server,
        TOKEN,
        &serde_json::json!({ "require_sbom": false, "isolate_forks": true, "deny_licenses": ["GPL-3.0-only", "AGPL-3.0-only"], "min_coverage": 75 }),
    );
    assert_eq!(status, 200, "{body}");
    drop(first);

    // Started again with `require_sbom` on: what was changed while the first ran wins,
    // what was not changed is as the options say.
    let (server, _second) = start(Some(&postgres.url));
    assert_eq!(
        policies(&server, TOKEN),
        Policies {
            require_sbom: false,
            isolate_forks: true,
            deny_licenses: vec!["GPL-3.0-only".into(), "AGPL-3.0-only".into()],
            min_coverage: Some(75),
            ..Policies::default()
        }
    );
}
