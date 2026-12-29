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
        oidc: None,
        github: None,
        bucket: None,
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
        per_second: 1,
        burst: 5,
        auth_failures: 0,
    };
    let server = start(move || runix_api::router(config("rate", limits)));
    // As many as its budget, and what the time spent asking gave back: on a slow machine,
    // more than the budget alone.
    let started = std::time::Instant::now();
    let mut taken = 0;
    let refused = loop {
        let answer = get(&server, protocol::AGENTS, TOKEN);
        if answer.status() != 200 {
            break answer;
        }
        taken += 1;
        assert!(taken <= 5 + started.elapsed().as_secs(), "{taken} taken");
    };
    assert!(taken >= 5, "{taken} taken");
    assert_eq!(refused.status(), 429);
    assert_eq!(refused.headers()["retry-after"], "1");
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(get(&server, protocol::AGENTS, TOKEN).status(), 200);
}

fn heartbeat(server: &str, secret: &str) -> u16 {
    http()
        .post(format!("{server}{}", protocol::HEARTBEAT))
        .header("Authorization", format!("Bearer {secret}"))
        .send_json(serde_json::json!({ "running": [] }))
        .unwrap()
        .status()
        .as_u16()
}

/// The machines of an office share its address: none is held back by the others, nor by
/// who else asks from there.
#[test]
fn an_agent_that_proved_who_it_is_has_a_budget_of_its_own() {
    let limits = runix_api::Limits {
        per_second: 1,
        burst: 8,
        auth_failures: 0,
    };
    let server = start(move || runix_api::router(config("agents", limits)));
    let secret = |name: &str| -> String {
        let mut answer = http()
            .post(format!("{server}{}", protocol::REGISTER))
            .send_json(serde_json::json!({
                "token": TOKEN, "name": name, "capacity": 1,
                "profile": {
                    "machine": {
                        "name": name, "platform": "linux", "execution": "real",
                        "architecture": "x86_64",
                        "os_version": "", "cpus": 1, "memory": 1u64 << 30,
                        "disk_free": 1u64 << 30,
                    },
                    "capabilities": [], "simulators": [], "pools": [],
                },
            }))
            .unwrap();
        assert!(answer.status().is_success(), "{}", answer.status());
        let said: serde_json::Value = answer.body_mut().read_json().unwrap();
        said["secret"].as_str().unwrap().to_owned()
    };
    let (one, two) = (secret("one"), secret("two"));
    assert_eq!(heartbeat(&server, &one), 200);
    assert_eq!(heartbeat(&server, &two), 200);
    // The address asks all it may: a token, or a secret nobody has, is of no help.
    while get(&server, protocol::AGENTS, TOKEN).status() != 429 {}
    while heartbeat(&server, "of-nobody") != 429 {}
    // Those that proved who they are go on, up to their own budget.
    for _ in 0..8 {
        assert_eq!(heartbeat(&server, &one), 200);
    }
    while heartbeat(&server, &one) != 429 {}
    assert_eq!(heartbeat(&server, &two), 200);
}

#[test]
fn failed_authentications_lock_the_address_out() {
    let limits = runix_api::Limits {
        per_second: 0,
        burst: 0,
        auth_failures: 3,
    };
    let server = start(move || runix_api::router(config("auth", limits)));
    // Asked for credentials without sending any (as Docker and Cargo first are): no
    // guess, nothing counted.
    for _ in 0..5 {
        let asked = http().get(format!("{server}/v2/")).call().unwrap();
        assert_eq!(asked.status(), 401);
    }
    assert_eq!(get(&server, protocol::AGENTS, TOKEN).status(), 200);
    // The same credential again is no other guess.
    for guess in ["one", "one", "one", "one", "two", "two", "three"] {
        assert_eq!(get(&server, protocol::AGENTS, guess).status(), 401);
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

/// Behind a proxy that is trusted, one address that guesses does not lock the others out,
/// and says in vain that it is another.
#[test]
fn behind_a_trusted_proxy_each_address_is_its_own() {
    let limits = runix_api::Limits {
        per_second: 0,
        burst: 0,
        auth_failures: 3,
    };
    for trusted in [true, false] {
        let server = start(move || {
            let mut config = config(&format!("proxy-{trusted}"), limits);
            if trusted {
                config.policy.proxies = runix_api::Proxies::parse("127.0.0.0/8").unwrap();
            }
            runix_api::router(config)
        });
        let ask = |from: &str, token: &str| {
            http()
                .delete(format!("{server}{}", protocol::secret("NONE")))
                .query("repository", "https://example.org/app.git")
                .header("Authorization", format!("Bearer {token}"))
                .header("X-Forwarded-For", from)
                .call()
                .unwrap()
                .status()
                .as_u16()
        };
        for guess in ["one", "two", "three"] {
            assert_eq!(ask("203.0.113.7", guess), 401);
        }
        assert_eq!(ask("203.0.113.7", TOKEN), 429);
        assert_eq!(ask("198.51.100.1, 203.0.113.7", TOKEN), 429);
        let other = ask("198.51.100.1", TOKEN);
        if trusted {
            assert_eq!(other, 404);
            // Who did it, in the audit trail.
            assert_eq!(trail(&server)[0].ip, "198.51.100.1");
        } else {
            // What anybody writes there is not believed.
            assert_eq!(other, 429);
        }
    }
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
            organisation: None,
            branches: Vec::new(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: false,
            pipelines: Vec::new(),
            from: None,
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

#[test]
fn the_audit_trail_says_what_on_what_is_narrowed_exported_and_expires() {
    let mut config = config("detail", runix_api::Limits::default());
    config.retention.audit_addresses = runix_api::Addresses::Masked;
    config.retention.audit = Some(Duration::from_secs(2));
    let server = start(move || runix_api::router(config));
    let auth = format!("Bearer {TOKEN}");
    let put = http()
        .put(format!("{server}{}", protocol::secret("DEPLOY_KEY")))
        .header("Authorization", &auth)
        .send_json(SetSecret {
            repository: "https://example.org/app.git".into(),
            organisation: None,
            branches: Vec::new(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: false,
            pipelines: Vec::new(),
            from: None,
            value: runix_secrets::Value("s3cr3t-value".into()),
        })
        .unwrap();
    assert!(put.status().is_success());
    let token = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", &auth)
        .send_json(serde_json::json!({ "name": "ci-bot", "role": "viewer" }))
        .unwrap();
    assert_eq!(token.status(), 201);

    let entries = trail(&server);
    let what: Vec<(&str, Option<&str>, &str)> = entries
        .iter()
        .map(|e| (e.action.as_str(), e.object.as_deref(), e.ip.as_str()))
        .collect();
    assert_eq!(
        what,
        [
            ("token.create", None, "127.0.0.0/24"),
            ("secret.set", Some("secret DEPLOY_KEY"), "127.0.0.0/24"),
        ]
    );

    // Narrowed by action and by time.
    let narrowed: Vec<AuditEntry> = get(
        &server,
        &format!("{}?action=secret.set", protocol::AUDIT),
        TOKEN,
    )
    .body_mut()
    .read_json()
    .unwrap();
    assert_eq!(narrowed.len(), 1);
    assert_eq!(narrowed[0].route, "/api/v1/secrets/{name}");
    let later: Vec<AuditEntry> = get(
        &server,
        &format!("{}?since={}", protocol::AUDIT, entries[0].at + 1),
        TOKEN,
    )
    .body_mut()
    .read_json()
    .unwrap();
    assert!(later.is_empty(), "{later:?}");

    // Exported, the oldest first.
    let mut csv = get(&server, &format!("{}?format=csv", protocol::AUDIT), TOKEN);
    assert_eq!(csv.status(), 200);
    assert_eq!(
        csv.headers()["content-disposition"],
        "attachment; filename=\"audit.csv\""
    );
    let csv = csv.body_mut().read_to_string().unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(
        lines[0],
        "at,actor,ip,method,route,path,status,action,object,origin,project"
    );
    assert_eq!(lines.len(), 3, "{csv}");
    assert!(
        lines[1].ends_with(",secret.set,secret DEPLOY_KEY,api,"),
        "{csv}"
    );
    assert!(lines[2].contains(",token.create,"), "{csv}");
    let jsonl = get(&server, &format!("{}?format=jsonl", protocol::AUDIT), TOKEN)
        .body_mut()
        .read_to_string()
        .unwrap();
    let parsed: Vec<AuditEntry> = jsonl
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(parsed.len(), 2, "{jsonl}");
    assert_eq!(parsed[0].action, "secret.set");
    assert_eq!(
        get(&server, &format!("{}?format=xml", protocol::AUDIT), TOKEN).status(),
        400
    );
    assert!(!csv.contains("s3cr3t") && !jsonl.contains("rnx_"));

    // Kept two seconds: once they are past, the collection removes them.
    std::thread::sleep(Duration::from_millis(3100));
    let collected: protocol::Collection = http()
        .post(format!("{server}{}", protocol::COLLECT))
        .header("Authorization", &auth)
        .send_empty()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(collected.audit_removed, 2, "{collected:?}");
    let left = trail(&server);
    assert!(left.iter().all(|e| e.action != "secret.set"), "{left:?}");
}

#[test]
fn the_audit_trail_says_through_what_and_about_which_project() {
    let server = start(|| runix_api::router(config("origin", runix_api::Limits::default())));
    let auth = format!("Bearer {TOKEN}");
    let submit = |repository: &str, agent: Option<&str>| -> u64 {
        let mut request = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", &auth);
        if let Some(agent) = agent {
            request = request.header("User-Agent", agent);
        }
        let answer: serde_json::Value = request
            .send_json(serde_json::json!({
                "workflow": "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
                "source": { "repository": repository, "revision": "abc123" },
            }))
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        answer["pipeline"].as_u64().unwrap()
    };
    // By the command, then by a tool of its own.
    let app = submit("https://github.com/Acme/App.git", Some("runix/0.1.0"));
    let web = submit("git@github.com:other/web.git", None);
    let cancel = http()
        .post(format!("{server}/api/v1/pipelines/{app}/cancel"))
        .header("Authorization", &auth)
        .send_empty()
        .unwrap();
    assert!(cancel.status().is_success());
    let made = http()
        .post(format!("{server}{}", protocol::PROJECTS))
        .header("Authorization", &auth)
        .send_json(serde_json::json!({ "repository": "https://github.com/acme/tools.git" }))
        .unwrap();
    assert_eq!(made.status(), 201);
    // Through the web interface.
    let login = http()
        .post(format!("{server}/login"))
        .send_form([("token", TOKEN)])
        .unwrap();
    // Signed in, and sent on to the overview.
    assert!(login.status().is_success(), "{}", login.status());

    let entries = trail(&server);
    let what: Vec<(&str, Option<&str>, &str, Option<&str>)> = entries
        .iter()
        .map(|e| {
            (
                e.action.as_str(),
                e.object.as_deref(),
                e.origin.as_str(),
                e.project.as_deref(),
            )
        })
        .collect();
    let app_object = format!("pipeline {app}");
    let web_object = format!("pipeline {web}");
    assert_eq!(
        what,
        [
            ("session.open", None, "web", None),
            (
                "project.create",
                Some("project acme/tools"),
                "api",
                Some("acme/tools")
            ),
            (
                "pipeline.cancel",
                Some(app_object.as_str()),
                "api",
                Some("acme/app")
            ),
            (
                "pipeline.create",
                Some(web_object.as_str()),
                "api",
                Some("other/web")
            ),
            (
                "pipeline.create",
                Some(app_object.as_str()),
                "cli",
                Some("acme/app")
            ),
        ],
        "{entries:#?}"
    );

    // Narrowed to a project, whatever the case of its name; in the exports too.
    let about: Vec<AuditEntry> = get(
        &server,
        &format!("{}?project=ACME/app", protocol::AUDIT),
        TOKEN,
    )
    .body_mut()
    .read_json()
    .unwrap();
    assert_eq!(
        about.iter().map(|e| e.action.as_str()).collect::<Vec<_>>(),
        ["pipeline.cancel", "pipeline.create"]
    );
    let csv = get(
        &server,
        &format!("{}?project=acme/app&format=csv", protocol::AUDIT),
        TOKEN,
    )
    .body_mut()
    .read_to_string()
    .unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 3, "{csv}");
    assert!(
        lines[1].ends_with(&format!(",pipeline.create,pipeline {app},cli,acme/app")),
        "{csv}"
    );
}

#[test]
fn a_credential_that_fails_counts_wherever_it_is_given() {
    /// A server of its own, locked after three failures: whether three of these requests,
    /// each refused, with a guess of its own, lock the address out.
    fn locks(name: &'static str, ask: impl Fn(&str, &str) -> u16) -> bool {
        let limits = runix_api::Limits {
            per_second: 0,
            burst: 0,
            auth_failures: 3,
        };
        let server = start(move || {
            let mut config = config(name, limits);
            config.webhook_secret = Some("the-webhook-secret".into());
            runix_api::router(config)
        });
        for guess in ["guess-1", "guess-2", "guess-3"] {
            assert_eq!(ask(&server, guess), 401, "{name}");
        }
        get(&server, protocol::AGENTS, TOKEN).status() == 429
    }
    let badge = |server: &str, query: &str| {
        let r = http().get(format!("{server}/badge.svg{query}")).call();
        r.unwrap().status().as_u16()
    };
    let hook = |server: &str, headers: &[(&str, &str)]| {
        let mut request = http().post(format!("{server}/api/v1/hooks/git"));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send("{}").unwrap().status().as_u16()
    };
    assert!(locks("badge", |s, guess| badge(
        s,
        &format!("?branch=main&token={guess}")
    )));
    // However it is written.
    assert!(locks("badge-encoded", |s, guess| badge(
        s,
        &format!("?%74oken={guess}")
    )));
    assert!(locks("register", |s, guess| {
        let profile = runix_runner_agent::detect(&std::env::temp_dir());
        http()
            .post(format!("{s}{}", protocol::REGISTER))
            .send_json(serde_json::json!({
                "token": guess, "name": "x", "capacity": 1, "profile": profile,
            }))
            .unwrap()
            .status()
            .as_u16()
    }));
    assert!(locks("gitlab", |s, guess| hook(
        s,
        &[("x-gitlab-event", "Push Hook"), ("x-gitlab-token", guess)]
    )));
    // A signature is of its body: the same one again may be of another, each counts.
    assert!(locks("github", |s, _| hook(
        s,
        &[
            ("x-github-event", "push"),
            ("x-hub-signature-256", "sha256=00")
        ]
    )));
    assert!(locks("bitbucket", |s, _| hook(
        s,
        &[
            ("x-event-key", "repo:push"),
            ("x-hub-signature", "sha256=00")
        ]
    )));
    let form = |server: &str, path: &str, body: serde_json::Value| {
        let url = format!("{server}{path}");
        let answer = if path == "/login" {
            http()
                .post(url)
                .send_form([("token", body["token"].as_str().unwrap())])
        } else {
            http().post(url).send_json(body)
        };
        answer.unwrap().status().as_u16()
    };
    assert!(locks("login", |s, guess| {
        form(s, "/login", serde_json::json!({ "token": guess }))
    }));
    assert!(locks("accept", |s, guess| {
        let code = format!("rnxi_{guess}");
        form(
            s,
            protocol::ACCEPT,
            serde_json::json!({ "code": code, "name": "x" }),
        )
    }));
    // The same one again and again: a client whose credential expired, not one that
    // guesses.
    assert!(!locks("login-again", |s, _| {
        form(s, "/login", serde_json::json!({ "token": "old" }))
    }));
    assert!(!locks("accept-again", |s, _| {
        form(
            s,
            protocol::ACCEPT,
            serde_json::json!({ "code": "rnxi_old", "name": "x" }),
        )
    }));
    assert!(!locks("gitlab-again", |s, _| hook(
        s,
        &[("x-gitlab-event", "Push Hook"), ("x-gitlab-token", "old")]
    )));
    // With one that stays the same beside, a guess is a guess.
    assert!(locks("beside", |s, guess| {
        let r = http()
            .get(format!("{s}/badge.svg?token={guess}"))
            .header("Authorization", "Basic x")
            .call();
        r.unwrap().status().as_u16()
    }));
    // None given: asked for one, nothing counted.
    assert!(!locks("no-token", |s, _| badge(s, "?branch=main")));
    assert!(!locks("no-signature", |s, _| hook(
        s,
        &[("x-github-event", "push")]
    )));
}

/// A machine whose token was revoked asks again every few seconds, from an address it
/// shares with others: they go on working. Who guesses is locked out all the same.
#[test]
fn a_dead_credential_stops_no_other_machine_of_its_address() {
    use runix_runner::{Client, Error, protocol::Register};

    let server = start(|| {
        let limits = runix_api::Limits::default();
        assert_eq!(limits.auth_failures, 20);
        runix_api::router(config("dead", limits))
    });
    let registration = |token: &str| Register {
        token: token.into(),
        name: "mac".into(),
        capacity: 1,
        organisations: Vec::new(),
        projects: Vec::new(),
        profile: runix_runner_agent::detect(&std::env::temp_dir()),
        secret: None,
    };
    let mut works = Client::new(&server);
    works.register(&registration(TOKEN)).unwrap();
    let refused = |answer: Result<_, Error>| {
        assert!(matches!(answer, Err(Error::Refused(401, _))), "{answer:?}");
    };
    let dead = registration("revoked");
    for _ in 0..30 {
        refused(Client::new(&server).register(&dead).map(|_| ()));
        assert_eq!(get(&server, protocol::AGENTS, "revoked").status(), 401);
    }
    works.heartbeat(Vec::new(), None).unwrap();
    assert!(works.next().unwrap().is_none());
    // The one credential it has, in the two places it gave it, counted twice: 18 others
    // are still guesses, the next request is too many.
    for guess in 0..18 {
        let r = get(&server, protocol::AGENTS, &format!("guess-{guess}"));
        assert_eq!(r.status(), 401, "{guess}");
    }
    assert_eq!(get(&server, protocol::AGENTS, TOKEN).status(), 429);
}
