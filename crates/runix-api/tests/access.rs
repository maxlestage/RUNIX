//! Who may do what: named tokens with a role, made and revoked by owners and admins,
//! refused (403) where their role does not reach, from the API and the web interface
//! alike, and kept in the audit trail by name.

use std::path::PathBuf;
use std::time::Duration;

use runix_runner::protocol;
use serde_json::{Value, json};

const OWNER: &str = "access-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-access-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn serve(app: axum::Router) -> String {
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
}

struct Api(String);

impl Api {
    fn http() -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into()
    }

    fn answer(r: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> (u16, String) {
        let mut r = r.unwrap();
        (
            r.status().as_u16(),
            r.body_mut().read_to_string().unwrap_or_default(),
        )
    }

    fn get(&self, token: &str, path: &str) -> (u16, String) {
        Api::answer(
            Api::http()
                .get(format!("{}{path}", self.0))
                .header("Authorization", format!("Bearer {token}"))
                .call(),
        )
    }

    fn send(&self, method: &str, token: &str, path: &str, body: &Value) -> (u16, String) {
        let url = format!("{}{path}", self.0);
        let auth = format!("Bearer {token}");
        Api::answer(match method {
            "POST" => Api::http()
                .post(url)
                .header("Authorization", auth)
                .send_json(body),
            "PUT" => Api::http()
                .put(url)
                .header("Authorization", auth)
                .send_json(body),
            "DELETE" => Api::http().delete(url).header("Authorization", auth).call(),
            _ => Api::http().get(url).header("Authorization", auth).call(),
        })
    }

    /// A named token of `role`, made with `by`.
    fn token(&self, by: &str, name: &str, role: &str, expires_in: Option<u64>) -> String {
        let (code, body) = self.send(
            "POST",
            by,
            protocol::TOKENS,
            &json!({ "name": name, "role": role, "expires_in": expires_in }),
        );
        assert_eq!(code, 201, "{name}: {body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(created["info"]["role"], role);
        created["token"].as_str().unwrap().to_owned()
    }

    fn submit(&self, token: &str) -> (u16, String) {
        self.send(
            "POST",
            token,
            protocol::PIPELINES,
            &json!({
                "workflow": "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
                "source": { "repository": "https://git.example.org/app.git", "revision": "abc123" },
            }),
        )
    }

    /// A session of the web interface, opened with `token`: its cookie.
    fn sign_in(&self, token: &str) -> String {
        let r = Api::http()
            .post(format!("{}/login", self.0))
            .send_form([("token", token)])
            .unwrap();
        assert_eq!(r.status().as_u16(), 303);
        let cookie = r.headers()["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    fn web_post(&self, cookie: &str, path: &str) -> u16 {
        Api::http()
            .post(format!("{}{path}", self.0))
            .header("Cookie", cookie)
            .send_empty()
            .unwrap()
            .status()
            .as_u16()
    }
}

#[test]
fn each_role_does_what_it_may_and_no_more() {
    let config = runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(&format!("data-{}", {
            // A folder for each server: the tests run beside each other.
            static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        })),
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
    let api = Api(serve(runix_api::router(config)));

    let (code, me) = api.get(OWNER, protocol::WHOAMI);
    assert_eq!(code, 200, "{me}");
    let me: Value = serde_json::from_str(&me).unwrap();
    assert_eq!(
        (&me["name"], &me["role"]),
        (&json!("server"), &json!("owner"))
    );

    let admin = api.token(OWNER, "ops", "admin", None);
    let dev = api.token(OWNER, "ci-bot", "developer", None);
    let viewer = api.token(OWNER, "dashboard", "viewer", None);
    let security = api.token(&admin, "auditor", "security-admin", None);
    let runners = api.token(&admin, "fleet", "runner-admin", None);
    let maintainer = api.token(&admin, "release-manager", "maintainer", None);

    // Read: everyone.
    for token in [&admin, &dev, &viewer, &security, &runners, &maintainer] {
        assert_eq!(api.get(token, protocol::PIPELINES).0, 200);
    }
    let (_, me) = api.get(&viewer, protocol::WHOAMI);
    assert_eq!(
        serde_json::from_str::<Value>(&me).unwrap(),
        json!({ "name": "dashboard", "role": "viewer", "permissions": ["read"] })
    );

    // Run: developers and above, not a viewer.
    let (code, body) = api.submit(&viewer);
    assert_eq!(code, 403, "{body}");
    assert_eq!(
        body,
        "the token `dashboard` (viewer) may not run or stop pipelines: it needs the `run` permission"
    );
    let (code, body) = api.submit(&dev);
    assert_eq!(code, 200, "{body}");
    let pipeline = serde_json::from_str::<Value>(&body).unwrap()["pipeline"]
        .as_u64()
        .unwrap();
    assert_eq!(
        api.send(
            "POST",
            &viewer,
            &format!("/api/v1/pipelines/{pipeline}/cancel"),
            &json!(null)
        )
        .0,
        403
    );

    // Secrets: a security administrator, not a developer nor a maintainer.
    let secret = json!({ "value": "s3cr3t", "repository": "https://git.example.org/app.git" });
    for token in [&dev, &maintainer, &runners] {
        assert_eq!(
            api.send("PUT", token, "/api/v1/secrets/DEPLOY_KEY", &secret)
                .0,
            403
        );
    }
    let (code, body) = api.send("PUT", &security, "/api/v1/secrets/DEPLOY_KEY", &secret);
    assert!(code == 200 || code == 201, "{code} {body}");

    // Deploy: a maintainer, not a developer.
    let env = json!({ "name": "staging", "strategy": "rolling", "instances": 1, "deploy": "./deploy.sh", "runner": "linux" });
    assert_eq!(
        api.send("PUT", &dev, &protocol::environment("staging"), &env)
            .0,
        403
    );
    assert_eq!(
        api.send("PUT", &maintainer, &protocol::environment("staging"), &env)
            .0,
        201
    );

    // The audit trail: a security administrator, not a maintainer.
    assert_eq!(api.get(&maintainer, protocol::AUDIT).0, 403);
    let (code, trail) = api.get(&security, protocol::AUDIT);
    assert_eq!(code, 200, "{trail}");
    let trail: Vec<Value> = serde_json::from_str(&trail).unwrap();
    let seen = |actor: &str, route: &str, status: u64| {
        trail
            .iter()
            .any(|e| e["actor"] == actor && e["route"] == route && e["status"] == status)
    };
    assert!(seen("token:ci-bot", protocol::PIPELINES, 200), "{trail:#?}");
    assert!(
        seen("token:dashboard", protocol::PIPELINES, 403),
        "{trail:#?}"
    );
    assert!(
        seen("token:auditor", "/api/v1/secrets/{name}", 201)
            || seen("token:auditor", "/api/v1/secrets/{name}", 200),
        "{trail:#?}"
    );

    // Agents: registered by a runner administrator, not by a viewer.
    let register = |token: &str| {
        let profile = runix_runner_agent::detect(&temp("agent"));
        api.send(
            "POST",
            OWNER,
            protocol::REGISTER,
            &json!({ "token": token, "name": "machine-x", "capacity": 1, "profile": profile }),
        )
    };
    let (code, body) = register(&viewer);
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("may not register agents"), "{body}");
    assert_eq!(register(&runners).0, 200);

    // Tokens: an admin makes the roles below its own, an owner any; others none.
    for (by, role) in [
        (&admin, "admin"),
        (&admin, "owner"),
        (&maintainer, "viewer"),
    ] {
        let (code, body) = api.send(
            "POST",
            by,
            protocol::TOKENS,
            &json!({ "name": format!("x-{role}"), "role": role }),
        );
        assert_eq!(code, 403, "{role}: {body}");
    }
    assert_eq!(api.get(&dev, protocol::TOKENS).0, 403);
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "ci-bot", "role": "viewer" }),
    );
    assert_eq!(code, 409, "{body}");
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "server", "role": "viewer" }),
    );
    assert_eq!(code, 400, "{body}");
    let (_, list) = api.get(&admin, protocol::TOKENS);
    assert!(!list.contains("rnx_"), "{list}");
    let names: Vec<String> = serde_json::from_str::<Vec<Value>>(&list)
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "ops",
            "ci-bot",
            "dashboard",
            "auditor",
            "fleet",
            "release-manager"
        ]
    );

    // The web interface: a viewer may look, not replay; a developer may.
    let viewing = api.sign_in(&viewer);
    let replay = format!("/pipelines/{pipeline}/replay");
    assert_eq!(api.web_post(&viewing, &replay), 403);
    let developing = api.sign_in(&dev);
    assert_eq!(api.web_post(&developing, &replay), 303);

    // Revoked: refused at once, by the API and in its sessions.
    assert_eq!(
        api.send("DELETE", &admin, "/api/v1/tokens/ops", &json!(null))
            .0,
        403
    );
    let (code, body) = api.send("DELETE", &admin, "/api/v1/tokens/ci-bot", &json!(null));
    assert_eq!(code, 200, "{body}");
    assert!(serde_json::from_str::<Value>(&body).unwrap()["revoked_at"].is_u64());
    assert_eq!(api.get(&dev, protocol::PIPELINES).0, 401);
    assert_eq!(api.submit(&dev).0, 401);
    assert_eq!(api.web_post(&developing, &replay), 303);
    let to = Api::http()
        .post(format!("{}{replay}", api.0))
        .header("Cookie", &developing)
        .send_empty()
        .unwrap();
    assert_eq!(to.headers()["location"], "/login");
    assert_eq!(
        api.send("DELETE", &admin, "/api/v1/tokens/ci-bot", &json!(null))
            .0,
        409
    );

    // Expired: refused once its time is up. (Long enough to be used once on a slow
    // machine: the time is counted in whole seconds.)
    let brief = api.token(&admin, "brief", "viewer", Some(3));
    assert_eq!(api.get(&brief, protocol::PIPELINES).0, 200);
    std::thread::sleep(Duration::from_millis(4100));
    assert_eq!(api.get(&brief, protocol::PIPELINES).0, 401);
}

#[test]
fn a_token_limited_to_projects_reaches_only_their_pipelines() {
    let config = runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("projects"),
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
    let api = Api(serve(runix_api::router(config)));
    let submit = |token: &str, repository: &str| {
        api.send(
            "POST",
            token,
            protocol::PIPELINES,
            &json!({
                "workflow": "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
                "source": { "repository": repository, "revision": "abc123" },
            }),
        )
    };
    let id = |(code, body): (u16, String)| -> u64 {
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["pipeline"]
            .as_u64()
            .unwrap()
    };
    let ours = id(submit(OWNER, "https://github.com/acme/app.git"));
    let theirs = id(submit(OWNER, "git@github.com:other/app.git"));

    // A pattern that is not a project is refused.
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "bad", "role": "developer", "projects": ["acme"] }),
    );
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("`acme` is not a project"), "{body}");
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "acme-ci", "role": "developer", "projects": ["acme/*"] }),
    );
    assert_eq!(code, 201, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(created["info"]["projects"], json!(["acme/*"]));
    let acme = created["token"].as_str().unwrap().to_owned();
    let (code, me) = api.get(&acme, protocol::WHOAMI);
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&me).unwrap()["projects"],
        json!(["acme/*"])
    );

    // The list: their pipelines only.
    let (code, body) = api.get(&acme, protocol::PIPELINES);
    assert_eq!(code, 200);
    let seen: Vec<u64> = serde_json::from_str::<Vec<Value>>(&body)
        .unwrap()
        .iter()
        .map(|p| p["id"].as_u64().unwrap())
        .collect();
    assert_eq!(seen, [ours]);
    let (_, all) = api.get(OWNER, protocol::PIPELINES);
    assert_eq!(serde_json::from_str::<Vec<Value>>(&all).unwrap().len(), 2);
    // The artifacts of their pipelines: a list it may read (none kept yet).
    assert_eq!(api.get(&acme, protocol::ARTIFACTS), (200, "[]".to_owned()));

    // A pipeline of its projects, its jobs, its log; not another's.
    assert_eq!(api.get(&acme, &format!("/api/v1/pipelines/{ours}")).0, 200);
    let (code, body) = api.get(&acme, &format!("/api/v1/pipelines/{theirs}"));
    assert_eq!(code, 403, "{body}");
    assert!(
        body.contains("limited to the projects acme/*: pipeline")
            && body.contains("is of other/app"),
        "{body}"
    );
    // By its place or its id, one that is there or not: nothing tells which.
    for job in ["0", "9", "missing"] {
        let log = format!("/api/v1/pipelines/{theirs}/jobs/{job}/log");
        assert_eq!(api.get(&acme, &log).0, 403, "{job}");
    }
    assert_eq!(
        api.send(
            "POST",
            &acme,
            &format!("/api/v1/pipelines/{theirs}/cancel"),
            &json!(null)
        )
        .0,
        403
    );
    assert_ne!(
        api.send(
            "POST",
            &acme,
            &format!("/api/v1/pipelines/{ours}/cancel"),
            &json!(null)
        )
        .0,
        403
    );

    // A new pipeline: of its projects only.
    let mine = id(submit(&acme, "https://gitlab.example.org/acme/lib.git"));
    let (code, body) = submit(&acme, "https://github.com/acme-evil/app.git");
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("acme-evil/app is not one of them"), "{body}");

    // Nothing that belongs to every project, whatever its role.
    for path in [
        protocol::AGENTS,
        protocol::ENVIRONMENTS,
        protocol::RELEASES,
        protocol::TESTS,
    ] {
        let (code, body) = api.get(&acme, path);
        assert_eq!(code, 403, "{path}: {body}");
        assert!(body.contains("it reaches only their pipelines"), "{body}");
    }

    // The secrets of its projects, as its role allows: a security administrator limited
    // to acme/* sets, lists and removes theirs, and no other.
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "acme-security", "role": "security-admin", "projects": ["acme/*"] }),
    );
    assert_eq!(code, 201, "{body}");
    let guard = serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let secret = |repository: &str| json!({ "value": "s3cr3t", "repository": repository });
    let (code, body) = api.send(
        "PUT",
        OWNER,
        "/api/v1/secrets/OTHER_KEY",
        &secret("https://github.com/other/app.git"),
    );
    assert_eq!(code, 201, "{body}");
    let (code, body) = api.send(
        "PUT",
        &guard,
        "/api/v1/secrets/DEPLOY_KEY",
        &secret("https://github.com/acme/app.git"),
    );
    assert_eq!(code, 201, "{body}");
    let (code, body) = api.send(
        "PUT",
        &guard,
        "/api/v1/secrets/DEPLOY_KEY",
        &secret("https://github.com/other/app.git"),
    );
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("other/app is not one of them"), "{body}");
    // A developer limited to acme/* may not set one, even of its projects.
    assert_eq!(
        api.send(
            "PUT",
            &acme,
            "/api/v1/secrets/DEPLOY_KEY",
            &secret("https://github.com/acme/app.git"),
        )
        .0,
        403
    );
    let names = |token: &str| -> Vec<String> {
        let (code, body) = api.get(token, protocol::SECRETS);
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Vec<Value>>(&body)
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names(&guard), ["DEPLOY_KEY"]);
    assert_eq!(names(OWNER).len(), 2);
    assert_eq!(
        api.send(
            "DELETE",
            &guard,
            "/api/v1/secrets/OTHER_KEY?repository=https://github.com/other/app.git",
            &json!(null),
        )
        .0,
        403
    );
    assert_eq!(
        api.send(
            "DELETE",
            &guard,
            "/api/v1/secrets/DEPLOY_KEY?repository=https://github.com/acme/app.git",
            &json!(null),
        )
        .0,
        204
    );
    assert_eq!(names(OWNER), ["OTHER_KEY"]);
    // A secret of the whole organisation: for a token that reaches acme/* only.
    let of = |organisation: &str| json!({ "value": "s3cr3t", "organisation": organisation });
    let (code, body) = api.send("PUT", &guard, "/api/v1/secrets/ACME_KEY", &of("acme"));
    assert_eq!(code, 201, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["organisation"],
        "acme"
    );
    let (code, body) = api.send("PUT", &guard, "/api/v1/secrets/ACME_KEY", &of("other"));
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("needs other/*"), "{body}");
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "app-security", "role": "security-admin", "projects": ["acme/app"] }),
    );
    assert_eq!(code, 201, "{body}");
    let narrow = serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (code, body) = api.send("PUT", &narrow, "/api/v1/secrets/ACME_KEY", &of("acme"));
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("needs acme/*"), "{body}");
    // It does not see it either; the one of its repository, it does.
    assert_eq!(names(&narrow), Vec::<String>::new());
    assert_eq!(names(&guard), ["ACME_KEY"]);
    for bad in [
        json!({ "value": "s3cr3t" }),
        json!({ "value": "s3cr3t", "organisation": "acme", "repository": "https://github.com/acme/app.git" }),
        json!({ "value": "s3cr3t", "organisation": "acme/app" }),
    ] {
        let (code, body) = api.send("PUT", OWNER, "/api/v1/secrets/ACME_KEY", &bad);
        assert_eq!(code, 400, "{bad}: {body}");
    }
    assert_eq!(
        api.send(
            "DELETE",
            &narrow,
            "/api/v1/secrets/ACME_KEY?organisation=acme",
            &json!(null),
        )
        .0,
        403
    );
    assert_eq!(
        api.send(
            "DELETE",
            &guard,
            "/api/v1/secrets/ACME_KEY?organisation=acme",
            &json!(null),
        )
        .0,
        204
    );
    assert_eq!(names(OWNER), ["OTHER_KEY"]);
    let (code, _) = api.send(
        "POST",
        &acme,
        protocol::TOKENS,
        &json!({ "name": "more", "role": "viewer" }),
    );
    assert_eq!(code, 403);

    // The web interface: the same.
    let cookie = api.sign_in(&acme);
    let page = |path: &str| {
        let mut r = Api::http()
            .get(format!("{}{path}", api.0))
            .header("Cookie", &cookie)
            .call()
            .unwrap();
        (
            r.status().as_u16(),
            r.body_mut().read_to_string().unwrap_or_default(),
        )
    };
    let (code, home) = page("/");
    assert_eq!(code, 200);
    assert!(
        home.contains(&format!("/pipelines/{ours}\""))
            && home.contains(&format!("/pipelines/{mine}\""))
            && !home.contains(&format!("/pipelines/{theirs}\""))
            && !home.contains("<h2>Agents</h2>"),
        "{home}"
    );
    assert_eq!(page(&format!("/pipelines/{ours}")).0, 200);
    assert_eq!(page(&format!("/pipelines/{theirs}")).0, 403);
    assert_eq!(page("/releases").0, 403);
}

#[test]
fn an_invitation_gives_one_token_once() {
    let config = runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("invitations"),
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
    let api = Api(serve(runix_api::router(config)));
    let invite = |by: &str, body: Value| api.send("POST", by, protocol::INVITATIONS, &body);
    let accept = |code: &str, name: &str| -> (u16, String) {
        Api::answer(
            Api::http()
                .post(format!("{}{}", api.0, protocol::ACCEPT))
                .send_json(json!({ "code": code, "name": name })),
        )
    };

    let (code, body) = invite(
        OWNER,
        json!({ "role": "developer", "projects": ["acme/*"] }),
    );
    assert_eq!(code, 201, "{body}");
    let invited: Value = serde_json::from_str(&body).unwrap();
    let secret = invited["code"].as_str().unwrap().to_owned();
    let id = invited["info"]["id"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("rnxi_"), "{secret}");
    // 7 days when not said.
    let info = &invited["info"];
    assert_eq!(
        info["expires_at"].as_u64().unwrap() - info["created_at"].as_u64().unwrap(),
        7 * 24 * 3600
    );

    // Listed without its code.
    let (_, list) = api.get(OWNER, protocol::INVITATIONS);
    assert!(list.contains(&id) && !list.contains(&secret), "{list}");

    // Taken, without any token: a named token of its role and projects.
    let (code, body) = accept(&secret, "alice");
    assert_eq!(code, 201, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    let alice = created["token"].as_str().unwrap().to_owned();
    assert_eq!(created["info"]["created_by"], "server");
    let (code, me) = api.get(&alice, protocol::WHOAMI);
    assert_eq!(code, 200);
    let me: Value = serde_json::from_str(&me).unwrap();
    assert_eq!(
        (&me["name"], &me["role"], &me["projects"]),
        (&json!("alice"), &json!("developer"), &json!(["acme/*"]))
    );
    // Once.
    let (code, body) = accept(&secret, "mallory");
    assert_eq!(code, 401, "{body}");
    assert!(
        body.contains("unknown, taken, revoked or expired"),
        "{body}"
    );
    let (_, list) = api.get(OWNER, protocol::INVITATIONS);
    let list: Vec<Value> = serde_json::from_str(&list).unwrap();
    assert_eq!(list[0]["accepted_by"], "alice");
    assert_eq!(
        api.send(
            "DELETE",
            OWNER,
            &format!("/api/v1/invitations/{id}"),
            &json!(null)
        )
        .0,
        409
    );

    // A name already taken leaves the invitation open.
    let (_, body) = invite(OWNER, json!({ "role": "viewer" }));
    let again = serde_json::from_str::<Value>(&body).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(accept(&again, "alice").0, 409);
    assert_eq!(accept(&again, "bob").0, 201);

    // An admin invites to the roles below its own, as it makes tokens.
    let admin = api.token(OWNER, "ops", "admin", None);
    let (code, body) = invite(&admin, json!({ "role": "owner" }));
    assert_eq!(code, 403, "{body}");
    let (code, body) = invite(
        &admin,
        json!({ "role": "maintainer", "projects": ["acme"] }),
    );
    assert_eq!(code, 400, "{body}");
    // A developer does not invite.
    assert_eq!(invite(&alice, json!({ "role": "viewer" })).0, 403);

    // Revoked, expired, unknown: refused.
    let (_, body) = invite(&admin, json!({ "role": "viewer" }));
    let revoked: Value = serde_json::from_str(&body).unwrap();
    let (code, body) = api.send(
        "DELETE",
        &admin,
        &format!(
            "/api/v1/invitations/{}",
            revoked["info"]["id"].as_str().unwrap()
        ),
        &json!(null),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(accept(revoked["code"].as_str().unwrap(), "carol").0, 401);
    let (_, body) = invite(&admin, json!({ "role": "viewer", "expires_in": 1 }));
    let brief = serde_json::from_str::<Value>(&body).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(accept(&brief, "dave").0, 401);
    assert_eq!(accept("rnxi_0000", "erin").0, 401);
}

#[test]
fn the_members_of_a_team_take_its_role_and_projects() {
    let config = runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("teams"),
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
    let api = Api(serve(runix_api::router(config)));
    let pipeline = |repository: &str| -> u64 {
        let (code, body) = api.send(
            "POST",
            OWNER,
            protocol::PIPELINES,
            &json!({
                "workflow": "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
                "source": { "repository": repository, "revision": "abc123" },
            }),
        );
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["pipeline"]
            .as_u64()
            .unwrap()
    };
    let api_pipeline = pipeline("https://github.com/acme/api.git");
    let web_pipeline = pipeline("https://github.com/acme/web.git");
    let me = |token: &str| -> (u16, Value) {
        let (code, body) = api.get(token, protocol::WHOAMI);
        (code, serde_json::from_str(&body).unwrap_or(Value::Null))
    };
    let set = |by: &str, name: &str, body: Value| {
        api.send("PUT", by, &format!("/api/v1/teams/{name}"), &body)
    };

    let (code, body) = set(
        OWNER,
        "backend",
        json!({ "role": "developer", "projects": ["acme/api"] }),
    );
    assert_eq!(code, 201, "{body}");

    // A member: no role nor projects of its own.
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "alice", "team": "backend" }),
    );
    assert_eq!(code, 201, "{body}");
    let alice = serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, who) = me(&alice);
    assert_eq!(
        (&who["role"], &who["projects"], &who["team"]),
        (&json!("developer"), &json!(["acme/api"]), &json!("backend"))
    );
    for (body, code) in [
        (
            json!({ "name": "x", "team": "backend", "role": "viewer" }),
            400,
        ),
        (
            json!({ "name": "x", "team": "backend", "projects": ["acme/web"] }),
            400,
        ),
        (json!({ "name": "x", "team": "nobody" }), 404),
        (json!({ "name": "x" }), 400),
    ] {
        assert_eq!(
            api.send("POST", OWNER, protocol::TOKENS, &body).0,
            code,
            "{body}"
        );
    }
    // An invitation to the team.
    let (code, body) = api.send(
        "POST",
        OWNER,
        protocol::INVITATIONS,
        &json!({ "team": "backend" }),
    );
    assert_eq!(code, 201, "{body}");
    let invitation = serde_json::from_str::<Value>(&body).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let (code, body) = Api::answer(
        Api::http()
            .post(format!("{}{}", api.0, protocol::ACCEPT))
            .send_json(json!({ "code": invitation, "name": "bob" })),
    );
    assert_eq!(code, 201, "{body}");
    let bob = serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(me(&bob).1["team"], "backend");
    let (_, teams) = api.get(OWNER, protocol::TEAMS);
    let teams: Vec<Value> = serde_json::from_str(&teams).unwrap();
    assert_eq!(teams[0]["members"], json!(["alice", "bob"]));

    // What the team holds, its members hold.
    assert_eq!(
        api.get(&alice, &format!("/api/v1/pipelines/{api_pipeline}"))
            .0,
        200
    );
    assert_eq!(
        api.get(&alice, &format!("/api/v1/pipelines/{web_pipeline}"))
            .0,
        403
    );
    let cookie = api.sign_in(&alice);
    // Changed: all its members at once, and their web sessions end.
    let (code, body) = set(
        OWNER,
        "backend",
        json!({ "role": "maintainer", "projects": ["acme/*"] }),
    );
    assert_eq!(code, 200, "{body}");
    for token in [&alice, &bob] {
        let (_, who) = me(token);
        assert_eq!(
            (&who["role"], &who["projects"]),
            (&json!("maintainer"), &json!(["acme/*"]))
        );
    }
    assert_eq!(
        api.get(&alice, &format!("/api/v1/pipelines/{web_pipeline}"))
            .0,
        200
    );
    let home = Api::http()
        .get(format!("{}/", api.0))
        .header("Cookie", &cookie)
        .call()
        .unwrap();
    assert_eq!(home.headers()["location"], "/login");
    let (_, tokens) = api.get(OWNER, protocol::TOKENS);
    let tokens: Vec<Value> = serde_json::from_str(&tokens).unwrap();
    assert!(
        tokens
            .iter()
            .any(|t| t["name"] == "alice" && t["role"] == "maintainer" && t["team"] == "backend"),
        "{tokens:?}"
    );

    // An admin gives the roles below its own, to a team as to a token.
    let admin = api.token(OWNER, "ops", "admin", None);
    assert_eq!(set(&admin, "backend", json!({ "role": "owner" })).0, 403);
    assert_eq!(set(OWNER, "heads", json!({ "role": "owner" })).0, 201);
    assert_eq!(set(&admin, "heads", json!({ "role": "viewer" })).0, 403);
    assert_eq!(
        api.send("DELETE", &admin, "/api/v1/teams/heads", &json!(null))
            .0,
        403
    );
    // A member does not change its team.
    assert_eq!(set(&alice, "backend", json!({ "role": "owner" })).0, 403);

    // An invitation to a team removed before it is taken is refused, and stays open.
    let (_, body) = api.send(
        "POST",
        &admin,
        protocol::INVITATIONS,
        &json!({ "team": "backend" }),
    );
    let late = serde_json::from_str::<Value>(&body).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    // Removed: its members are refused from then on.
    let (code, body) = api.send("DELETE", &admin, "/api/v1/teams/backend", &json!(null));
    assert_eq!(code, 200, "{body}");
    assert_eq!(me(&alice).0, 401);
    assert_eq!(me(&bob).0, 401);
    let (code, body) = Api::answer(
        Api::http()
            .post(format!("{}{}", api.0, protocol::ACCEPT))
            .send_json(json!({ "code": late, "name": "carol" })),
    );
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("the team backend of this invitation no longer exists"),
        "{body}"
    );
}

#[test]
fn the_members_of_an_organisation_are_who_reaches_its_projects() {
    let config = runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("members"),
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
    let api = Api(serve(runix_api::router(config)));
    let make = |body: Value| -> String {
        let (code, body) = api.send("POST", OWNER, protocol::TOKENS, &body);
        assert_eq!(code, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let everywhere = make(json!({ "name": "ci-all", "role": "developer" }));
    make(json!({ "name": "acme-dev", "role": "maintainer", "projects": ["acme/app"] }));
    make(json!({ "name": "elsewhere", "role": "developer", "projects": ["other/*"] }));
    make(json!({ "name": "mixed", "role": "viewer", "projects": ["other/app", "acme/*"] }));
    make(json!({ "name": "later", "role": "viewer", "projects": ["acme/*"], "expires_in": 86400 }));
    make(json!({ "name": "short", "role": "admin", "expires_in": 1 }));
    make(json!({ "name": "gone", "role": "admin" }));
    assert_eq!(
        api.send("DELETE", OWNER, "/api/v1/tokens/gone", &json!({}))
            .0,
        200
    );
    let (code, body) = api.send(
        "PUT",
        OWNER,
        "/api/v1/teams/frontend",
        &json!({ "role": "developer", "projects": ["acme/web"] }),
    );
    assert_eq!(code, 201, "{body}");
    make(json!({ "name": "carol", "team": "frontend" }));
    let limited_admin =
        make(json!({ "name": "acme-admin", "role": "admin", "projects": ["acme/*"] }));
    std::thread::sleep(Duration::from_millis(2100));

    let members = |org: &str| -> Vec<Value> {
        let (code, body) = api.get(OWNER, &format!("/api/v1/organisations/{org}/members"));
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    let names = |list: &[Value]| -> Vec<String> {
        list.iter()
            .map(|m| m["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let acme = members("acme");
    // The server's own tokens first, then by name; nobody expired or revoked, nobody of
    // other projects only.
    assert_eq!(
        names(&acme),
        [
            "server",
            "acme-admin",
            "acme-dev",
            "carol",
            "ci-all",
            "later",
            "mixed"
        ]
    );
    let of = |name: &str| acme.iter().find(|m| m["name"] == name).unwrap().clone();
    assert_eq!(of("server")["role"], "owner");
    assert!(of("server").get("projects").is_none());
    assert_eq!(of("ci-all")["role"], "developer");
    assert!(of("ci-all").get("projects").is_none());
    assert_eq!(of("acme-dev")["projects"], json!(["acme/app"]));
    // Only its projects of this organisation.
    assert_eq!(of("mixed")["projects"], json!(["acme/*"]));
    // A member of a team: the team's role and projects, and the team said.
    assert_eq!(
        (
            &of("carol")["role"],
            &of("carol")["team"],
            &of("carol")["projects"]
        ),
        (
            &json!("developer"),
            &json!("frontend"),
            &json!(["acme/web"])
        )
    );
    assert!(of("later")["expires_at"].as_u64().unwrap() > 0);
    let typed: Vec<runix_auth::Member> =
        serde_json::from_value(Value::Array(acme.clone())).unwrap();
    assert_eq!(typed.len(), acme.len());

    assert_eq!(
        names(&members("other")),
        ["server", "ci-all", "elsewhere", "mixed"]
    );
    // An organisation without a project yet: who would reach it.
    assert_eq!(names(&members("newco")), ["server", "ci-all"]);

    // The team changes: its members go with it.
    let (code, _) = api.send(
        "PUT",
        OWNER,
        "/api/v1/teams/frontend",
        &json!({ "role": "developer", "projects": ["other/web"] }),
    );
    assert_eq!(code, 200);
    assert!(!names(&members("acme")).contains(&"carol".to_owned()));
    assert!(names(&members("other")).contains(&"carol".to_owned()));
    // Removed: its members reach nothing.
    assert_eq!(
        api.send("DELETE", OWNER, "/api/v1/teams/frontend", &json!({}))
            .0,
        200
    );
    assert!(!names(&members("other")).contains(&"carol".to_owned()));

    // An admin may list them; a developer may not, nor a token limited to projects (it
    // belongs to every project), nor someone without a token.
    let (code, body) = api.get(&everywhere, "/api/v1/organisations/acme/members");
    assert_eq!(code, 403, "{body}");
    let (code, body) = api.get(&limited_admin, "/api/v1/organisations/acme/members");
    assert_eq!(code, 403, "{body}");
    assert_eq!(api.get("nope", "/api/v1/organisations/acme/members").0, 401);
    let (code, body) = api.get(OWNER, "/api/v1/organisations/bad!name/members");
    assert_eq!(code, 400, "{body}");
}

fn plain(name: &str) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(name),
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

impl Api {
    fn limited(&self, name: &str, role: &str, projects: &[&str]) -> String {
        let (code, body) = self.send(
            "POST",
            OWNER,
            protocol::TOKENS,
            &json!({ "name": name, "role": role, "projects": projects }),
        );
        assert_eq!(code, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// The status of a page, and where it sends, as a browser with a session asks for it.
    fn page(&self, cookie: &str, path: &str, authorization: Option<&str>) -> (u16, String) {
        let mut request = Api::http()
            .get(format!("{}{path}", self.0))
            .header("Cookie", cookie);
        if let Some(value) = authorization {
            request = request.header("Authorization", value);
        }
        let r = request.call().unwrap();
        let to = r
            .headers()
            .get("location")
            .map(|l| l.to_str().unwrap().to_owned())
            .unwrap_or_default();
        (r.status().as_u16(), to)
    }
}

#[test]
fn a_token_limited_to_projects_registers_agents_of_its_projects_only() {
    let api = Api(serve(runix_api::router(plain("limited-agents"))));
    let profile = runix_runner_agent::detect(&temp("limited-agent"));
    let register = |token: &str, organisations: &[&str], projects: &[&str]| {
        api.send(
            "POST",
            "",
            protocol::REGISTER,
            &json!({
                "token": token, "name": "machine-x", "capacity": 1, "profile": profile,
                "organisations": organisations, "projects": projects,
            }),
        )
    };
    let web = api.limited(
        "web-runners",
        "runner-admin",
        &["acme/web", "acme/mobile/*"],
    );
    // Not reserved, it would take the jobs of everybody.
    let (code, body) = register(&web, &[], &[]);
    assert_eq!(code, 403, "{body}");
    assert!(
        body.contains("the token `web-runners` is limited to the projects acme/web, acme/mobile/*")
            && body.contains("add --projects 'acme/web,acme/mobile/*'"),
        "{body}"
    );
    // Reserved to more than its projects.
    for (organisations, projects) in [
        (&[][..], &["acme/api"][..]),
        (&[], &["acme/web", "other/app"]),
        (&[], &["acme/*"]),
        (&["acme"], &["acme/web"]),
        (&["acme"], &[]),
    ] {
        let (code, body) = register(&web, organisations, projects);
        assert_eq!(code, 403, "{organisations:?} {projects:?}: {body}");
    }
    assert_eq!(api.get(OWNER, protocol::AGENTS), (200, "[]".to_owned()));
    // To its projects, or some of them.
    assert_eq!(register(&web, &[], &["acme/web"]).0, 200);
    let (code, body) = register(&web, &[], &["acme/mobile/ios", "acme/mobile/*"]);
    assert_eq!(code, 200, "{body}");
    // A token of a whole organisation reserves one to it.
    let acme = api.limited("acme-runners", "runner-admin", &["acme/*"]);
    let (code, body) = register(&acme, &["acme"], &["acme/web"]);
    assert_eq!(code, 200, "{body}");
    assert_eq!(register(&acme, &["other"], &["acme/web"]).0, 403);
    // One limited to nothing registers any.
    assert_eq!(register(OWNER, &[], &[]).0, 200);
}

#[test]
fn an_organisation_manages_its_own_machines_and_no_other() {
    let api = Api(serve(runix_api::router(plain("own-machines"))));
    let profile = runix_runner_agent::detect(&temp("own-machines-agent"));
    // Two machines of acme, one of other, one everybody shares.
    for (name, organisations, projects) in [
        ("acme-box", &["acme"][..], &[][..]),
        ("acme-web", &[], &["acme/web"]),
        ("other-box", &["other"], &[]),
        ("shared", &[], &[]),
    ] {
        let (code, body) = api.send(
            "POST",
            "",
            protocol::REGISTER,
            &json!({
                "token": OWNER, "name": name, "capacity": 2, "profile": profile,
                "organisations": organisations, "projects": projects,
            }),
        );
        assert_eq!(code, 200, "{body}");
    }
    let acme = api.limited("acme-runners", "runner-admin", &["acme/*"]);
    let web = api.limited("web-runners", "runner-admin", &["acme/web"]);
    let dev = api.limited("acme-dev", "developer", &["acme/*"]);
    let names = |token: &str, path: &str| -> Vec<String> {
        let (code, body) = api.get(token, path);
        assert_eq!(code, 200, "{path}: {body}");
        let list: Vec<Value> = serde_json::from_str(&body).unwrap();
        list.iter()
            .map(|a| a["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let named = |name: &str| format!("{}/{name}", protocol::AGENTS);
    let group = |name: &str| format!("{}/{name}", protocol::RUNNER_GROUPS);

    // It sees its own; a shared one is nobody's.
    assert_eq!(names(&acme, protocol::AGENTS), ["acme-box", "acme-web"]);
    assert_eq!(names(&web, protocol::AGENTS), ["acme-web"]);
    assert_eq!(names(OWNER, protocol::AGENTS).len(), 4);
    // Whoever does not manage runners sees none.
    for path in [
        protocol::AGENTS.to_owned(),
        named("acme-box"),
        protocol::RUNNER_GROUPS.to_owned(),
    ] {
        assert_eq!(api.get(&dev, &path).0, 403, "{path}");
    }

    // Those of others are not there, whatever is asked of them, by name or by id.
    for (token, theirs) in [
        (&acme, &["other-box", "shared", "agent-3", "agent-4"][..]),
        (&web, &["acme-box", "other-box", "agent-1"]),
    ] {
        for name in theirs {
            let path = named(name);
            for (method, path) in [
                ("GET", path.clone()),
                ("GET", format!("{path}/log")),
                ("POST", format!("{path}/pause")),
                ("POST", format!("{path}/resume")),
                ("PUT", path.clone()),
                ("DELETE", path.clone()),
            ] {
                let body = if method == "PUT" {
                    json!({ "tags": ["mine"] })
                } else {
                    json!({})
                };
                let (code, said) = api.send(method, token, &path, &body);
                assert_eq!(code, 404, "{method} {path}: {said}");
                assert!(!said.contains("reserved"), "{said}");
            }
        }
    }

    // Its own it pauses, resumes, reads and sets, but never opens to others.
    let ours = named("acme-box");
    assert_eq!(api.get(&acme, &ours).0, 200);
    assert_eq!(api.get(&acme, &format!("{ours}/log")).0, 200);
    for turn in ["pause", "resume"] {
        let (code, body) = api.send("POST", &acme, &format!("{ours}/{turn}"), &json!({}));
        assert_eq!(code, 200, "{body}");
    }
    let (code, body) = api.send(
        "PUT",
        &acme,
        &ours,
        &json!({ "tags": ["gpu"], "projects": ["acme/api"] }),
    );
    assert_eq!(code, 200, "{body}");
    for opened in [
        json!({ "organisations": [], "projects": [] }),
        json!({ "organisations": ["other"] }),
        json!({ "projects": ["other/app"] }),
        json!({ "organisations": ["acme", "other"] }),
    ] {
        let (code, body) = api.send("PUT", &acme, &ours, &opened);
        assert_eq!(code, 403, "{opened}: {body}");
        assert!(
            body.contains("only machines and groups reserved to its projects"),
            "{body}"
        );
    }
    // One limited to a project does not take in the rest of the organisation.
    let (code, body) = api.send(
        "PUT",
        &web,
        &named("acme-web"),
        &json!({ "projects": ["acme/*"] }),
    );
    assert_eq!(code, 403, "{body}");

    // Its groups: reserved to its projects only; those of others are not there, nor may
    // it take their name or put a machine in them.
    assert_eq!(
        api.send("PUT", &acme, &group("macs"), &json!({})).0,
        403,
        "a group of everybody"
    );
    let theirs = json!({ "organisations": ["other"] });
    assert_eq!(api.send("PUT", &acme, &group("macs"), &theirs).0, 403);
    assert_eq!(api.send("PUT", OWNER, &group("theirs"), &theirs).0, 201);
    let mine = json!({ "organisations": ["acme"] });
    let (code, body) = api.send("PUT", &acme, &group("macs"), &mine);
    assert_eq!(code, 201, "{body}");
    assert_eq!(names(&acme, protocol::RUNNER_GROUPS), ["macs"]);
    assert_eq!(names(OWNER, protocol::RUNNER_GROUPS), ["macs", "theirs"]);
    assert_eq!(api.send("PUT", &acme, &group("theirs"), &mine).0, 409);
    for (method, path) in [
        ("POST", format!("{}/pause", group("theirs"))),
        ("POST", format!("{}/resume", group("theirs"))),
        ("DELETE", group("theirs")),
    ] {
        assert_eq!(api.send(method, &acme, &path, &json!({})).0, 404, "{path}");
    }
    let (code, body) = api.send("PUT", &acme, &ours, &json!({ "group": "theirs" }));
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("no runner group theirs"), "{body}");
    let into = json!({ "group": "macs", "organisations": [], "projects": [] });
    let (code, body) = api.send("PUT", &acme, &ours, &into);
    assert_eq!(code, 200, "its group keeps it for acme: {body}");
    // Out of the group, it would be everybody's.
    let (code, body) = api.send("PUT", &acme, &ours, &json!({ "group": null }));
    assert_eq!(code, 403, "{body}");

    // The organisations: its own, with its machines.
    let organisations = |token: &str| -> Value {
        let (code, body) = api.get(token, protocol::ORGANISATIONS);
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    for (project, name) in [("acme/web", "a"), ("other/app", "b")] {
        let (code, body) = api.send(
            "POST",
            OWNER,
            protocol::PIPELINES,
            &json!({
                "workflow": "jobs:\n  t:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
                "source": { "repository": format!("https://github.com/{project}.git"), "revision": name },
            }),
        );
        assert_eq!(code, 200, "{body}");
    }
    let seen = organisations(&acme);
    assert_eq!(seen.as_array().unwrap().len(), 1, "{seen}");
    assert_eq!(seen[0]["name"], "acme");
    assert_eq!(seen[0]["agents"], json!(["acme-box", "acme-web"]));
    assert_eq!(organisations(&dev)[0]["agents"], json!([]));
    assert_eq!(organisations(&web), json!([]));
    assert_eq!(organisations(OWNER)[1]["agents"], json!(["other-box"]));

    // In the web interface alike.
    let cookie = api.sign_in(&acme);
    let html = |cookie: &str| {
        let mut answer = Api::http()
            .get(format!("{}/", api.0))
            .header("Cookie", cookie)
            .call()
            .unwrap();
        answer.body_mut().read_to_string().unwrap()
    };
    let home = html(&cookie);
    assert!(home.contains(">acme-box</a>") && home.contains(">acme-web</a>"));
    assert!(!home.contains("other-box") && !home.contains(">shared</a>"));
    assert_eq!(api.page(&cookie, "/agents/agent-1", None).0, 200);
    for theirs in ["/agents/agent-3", "/agents/other-box", "/agents/shared"] {
        assert_eq!(api.page(&cookie, theirs, None).0, 404, "{theirs}");
        assert_eq!(api.web_post(&cookie, &format!("{theirs}/pause")), 404);
    }
    assert_eq!(api.web_post(&cookie, "/agents/agent-1/pause"), 303);
    let (_, body) = api.get(OWNER, protocol::AGENTS);
    let agents: Vec<Value> = serde_json::from_str(&body).unwrap();
    let paused: Vec<bool> = agents
        .iter()
        .map(|a| a["paused"].as_bool().unwrap())
        .collect();
    assert_eq!(paused, [true, false, false, false]);
    // Whoever may not manage runners pauses nothing there either.
    let cookie = api.sign_in(&dev);
    assert!(!html(&cookie).contains("acme-box"));
    assert_eq!(api.web_post(&cookie, "/agents/agent-1/resume"), 403);

    // At last, it revokes its own.
    assert_eq!(api.send("DELETE", &acme, &ours, &json!({})).0, 200);
    assert_eq!(names(&acme, protocol::AGENTS), ["acme-web"]);
}

#[test]
fn a_replay_keeps_the_approvals_only_for_who_may_approve() {
    let api = Api(serve(runix_api::router(plain("replay-approvals"))));
    let dev = api.token(OWNER, "dev", "developer", None);
    let maintainer = api.token(OWNER, "lead", "maintainer", None);
    let (code, body) = api.send(
        "POST",
        &maintainer,
        protocol::PIPELINES,
        &json!({
            "workflow": "jobs:\n  deploy:\n    runner: linux\n    manual: true\n    steps: [{ run: 'true' }]\n",
            "source": { "repository": "https://git.example.org/app.git", "revision": "abc123" },
            "approve": ["deploy"],
        }),
    );
    assert_eq!(code, 200, "{body}");
    let state = |id: u64| {
        let (_, body) = api.get(OWNER, &format!("/api/v1/pipelines/{id}"));
        let state = &serde_json::from_str::<Value>(&body).unwrap()["jobs"][0]["state"];
        state.to_string()
    };
    assert!(state(1).contains("queued"), "{}", state(1));
    let replay = |token: &str| {
        let (code, body) = api.send("POST", token, "/api/v1/pipelines/1/replay", &json!(null));
        assert_eq!(code, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["pipeline"]
            .as_u64()
            .unwrap()
    };
    // Who may run but not approve: the manual job waits again.
    let waits = replay(&dev);
    assert!(state(waits).contains("WaitingApproval"), "{}", state(waits));
    let kept = replay(&maintainer);
    assert!(state(kept).contains("queued"), "{}", state(kept));
    // From the web interface alike.
    let form = |token: &str| api.web_post(&api.sign_in(token), "/pipelines/1/replay");
    assert_eq!(form(&dev), 303);
    assert!(
        state(kept + 1).contains("WaitingApproval"),
        "{}",
        state(kept + 1)
    );
    assert_eq!(form(&maintainer), 303);
    assert!(state(kept + 2).contains("queued"), "{}", state(kept + 2));
}

#[test]
fn a_manual_job_run_again_waits_unless_who_asks_may_approve() {
    let api = Api(serve(runix_api::router(plain("retry-approvals"))));
    let dev = api.token(OWNER, "dev", "developer", None);
    let maintainer = api.token(OWNER, "lead", "maintainer", None);
    let (code, body) = api.send(
        "POST",
        &maintainer,
        protocol::PIPELINES,
        &json!({
            "workflow": "jobs:\n  deploy:\n    runner: linux\n    manual: true\n    matrix: { to: [eu, us] }\n    steps: [{ run: 'true' }]\n  build: { runner: linux, steps: [{ run: 'true' }] }\n",
            "source": { "repository": "https://git.example.org/app.git", "revision": "abc123" },
            "approve": ["all"],
        }),
    );
    assert_eq!(code, 200, "{body}");
    let state = |job: usize| {
        let (_, body) = api.get(OWNER, "/api/v1/pipelines/1");
        serde_json::from_str::<Value>(&body).unwrap()["jobs"][job]["state"].to_string()
    };
    let act = |token: &str, job: usize, what: &str| {
        let path = format!("/api/v1/pipelines/1/jobs/{job}/{what}");
        let (code, body) = api.send("POST", token, &path, &json!(null));
        assert_eq!(code, 200, "{what}: {body}");
    };
    for job in 0..3 {
        assert!(state(job).contains("queued"), "{}", state(job));
    }
    // Somebody stops a deployment that was approved: who may only run does not start it
    // again alone.
    act(&maintainer, 0, "cancel");
    act(&dev, 0, "retry");
    assert!(state(0).contains("WaitingApproval"), "{}", state(0));
    let (_, log) = api.get(OWNER, "/api/v1/pipelines/1/jobs/0/log");
    assert!(log.contains("waits for an approval"), "{log}");
    // The approval of the other one still holds, and a job that is not manual needs none.
    assert!(state(1).contains("queued"), "{}", state(1));
    act(&maintainer, 2, "cancel");
    act(&dev, 2, "retry");
    assert!(state(2).contains("queued"), "{}", state(2));
    // Approved again, it is queued; asked by who may approve, at once.
    act(&maintainer, 0, "approve");
    assert!(state(0).contains("queued"), "{}", state(0));
    act(&maintainer, 0, "cancel");
    act(&maintainer, 0, "retry");
    assert!(state(0).contains("queued"), "{}", state(0));
    // From the web interface alike.
    let form = |token: &str| api.web_post(&api.sign_in(token), "/pipelines/1/jobs/1/retry");
    act(&maintainer, 1, "cancel");
    assert_eq!(form(&dev), 303);
    assert!(state(1).contains("WaitingApproval"), "{}", state(1));
    act(&maintainer, 1, "approve");
    act(&maintainer, 1, "cancel");
    assert_eq!(form(&maintainer), 303);
    assert!(state(1).contains("queued"), "{}", state(1));
}

#[test]
fn a_web_session_ends_with_its_token() {
    let api = Api(serve(runix_api::router(plain("session-expiry"))));
    let brief = api.token(OWNER, "brief", "admin", Some(3));
    let cookie = api.sign_in(&brief);
    assert_eq!(api.page(&cookie, "/", None).0, 200);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(api.get(&brief, protocol::WHOAMI).0, 401);
    let to_login = (303, "/login".to_owned());
    assert_eq!(api.page(&cookie, "/", None), to_login);
    assert_eq!(api.page(&cookie, "/system", None), to_login);
    // One of a token that lasts goes on.
    let cookie = api.sign_in(OWNER);
    assert_eq!(api.page(&cookie, "/system", None).0, 200);
}

#[test]
fn a_token_that_ends_while_the_overview_is_made_sees_no_more_than_it_could() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let offline_after = Duration::from_secs(2);
    let config = runix_api::Config {
        offline_after,
        ..plain("overview-race")
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let app = runtime.block_on(async {
        let db = runix_db::Db::connect(&postgres.url).await.unwrap();
        runix_api::open(config, db).await.unwrap()
    });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let api = Api(format!("http://{}", listener.local_addr().unwrap()));
    runtime.spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        axum::serve(listener, app).await
    });

    // A pipeline of another project than that of the token, and an agent.
    let (code, body) = api.submit(OWNER);
    assert_eq!(code, 200, "{body}");
    let cookie = api.sign_in(&api.limited("web-watcher", "viewer", &["acme/web"]));
    let (code, body) = api.send(
        "POST",
        "",
        protocol::REGISTER,
        &json!({
            "token": OWNER, "name": "machine-x", "capacity": 1,
            "profile": runix_runner_agent::detect(&temp("overview-agent")),
            "organisations": [], "projects": [],
        }),
    );
    assert_eq!(code, 200, "{body}");
    // The agent goes silent: the server, or the page if it comes first, writes that it is
    // offline, and the database makes it wait; the page with it.
    let held = postgres.hold("agents").unwrap();
    std::thread::sleep(offline_after + Duration::from_millis(500));
    std::thread::scope(|scope| {
        let page = scope.spawn(|| {
            Api::answer(
                Api::http()
                    .get(format!("{}/", api.0))
                    .header("Cookie", &cookie)
                    .call(),
            )
        });
        std::thread::sleep(Duration::from_secs(1));
        assert!(!page.is_finished(), "the page did not wait");
        let revoked = scope.spawn(|| {
            let path = format!("{}/web-watcher", protocol::TOKENS);
            api.send("DELETE", OWNER, &path, &json!(null))
        });
        // The token is revoked by now: only its sessions are still to end.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while api
            .get(OWNER, protocol::TOKENS)
            .1
            .contains("\"revoked_at\":null")
        {
            assert!(std::time::Instant::now() < deadline, "never revoked");
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(held);
        let (code, body) = page.join().unwrap();
        // The page that wrote it goes on with what its token could see; the one that
        // waited for the server to write it finds that its session ended.
        assert!(matches!(code, 200 | 303), "{code}: {body}");
        for hidden in ["app.git", "machine-x", "Alerts", "/system"] {
            assert!(!body.contains(hidden), "{hidden}: {body}");
        }
        assert_eq!(revoked.join().unwrap().0, 200);
    });
    assert_eq!(
        api.page(&cookie, "/", None),
        (303, "/login".to_owned()),
        "its session ended"
    );
}

#[test]
fn a_session_counts_whatever_the_proxy_in_front_sends() {
    let api = Api(serve(runix_api::router(plain("proxy-header"))));
    let viewer = api.token(OWNER, "watcher", "viewer", None);
    let cookie = api.sign_in(OWNER);
    // What a proxy that asks for a password of its own has the browser send: `x:y`.
    let of_proxy = Some("Basic eDp5");
    assert_eq!(api.page(&cookie, "/", of_proxy).0, 200);
    assert_eq!(api.page(&cookie, "/system", of_proxy).0, 200);
    assert_eq!(api.page(&cookie, "/registry/releases/", of_proxy).0, 200);
    // The permission is still that of the session.
    let watching = api.sign_in(&viewer);
    assert_eq!(api.page(&watching, "/", of_proxy).0, 200);
    assert_eq!(api.page(&watching, "/system", of_proxy).0, 403);
    // Without a session, or on the API, such a header is no credential.
    let to_login = (303, "/login".to_owned());
    assert_eq!(api.page("runix_session=none", "/", of_proxy), to_login);
    assert_eq!(api.page(&cookie, protocol::PIPELINES, of_proxy).0, 401);
    // The trail names who it was.
    let r = Api::http()
        .post(format!("{}/pipelines/7/replay", api.0))
        .header("Cookie", &watching)
        .header("Authorization", "Basic eDp5")
        .send_empty()
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    let (_, trail) = api.get(OWNER, protocol::AUDIT);
    let last = &serde_json::from_str::<Value>(&trail).unwrap()[0];
    assert_eq!(last["actor"], "web:watcher", "{last}");
}

#[test]
fn explaining_a_failed_job_needs_run() {
    let api = Api(serve(runix_api::router(plain("explain"))));
    let viewer = api.token(OWNER, "watcher", "viewer", None);
    let dev = api.token(OWNER, "dev", "developer", None);
    assert_eq!(api.submit(&dev).0, 200);
    let explain = |token: &str| {
        api.send(
            "POST",
            token,
            "/api/v1/pipelines/1/jobs/0/explain",
            &json!(null),
        )
    };
    let (code, body) = explain(&viewer);
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("needs the `run` permission"), "{body}");
    // This server has no assistant: it says so.
    let (code, body) = explain(&dev);
    assert_eq!(code, 404, "{body}");
    // Whatever else it may be asked; a token of some projects has it write workflows, and
    // sum up its pipelines, not the releases.
    let named = json!({ "name": "other", "role": "developer", "projects": ["other/*"] });
    let (code, body) = api.send("POST", OWNER, protocol::TOKENS, &named);
    assert_eq!(code, 201, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    let other = created["token"].as_str().unwrap().to_owned();
    let wish = json!({ "wish": "run the tests" });
    for (path, limited) in [
        ("/api/v1/pipelines/1/summary", 403),
        ("/api/v1/releases/1.0.0/summary", 403),
        (protocol::WRITE, 404),
    ] {
        assert_eq!(api.send("POST", &viewer, path, &wish).0, 403, "{path}");
        assert_eq!(api.send("POST", &dev, path, &wish).0, 404, "{path}");
        assert_eq!(api.send("POST", &other, path, &wish).0, limited, "{path}");
    }
}

#[test]
fn a_machine_registers_with_a_role_or_a_code_that_gives_nothing_else() {
    let api = Api(serve(runix_api::router(plain("enrolment"))));
    let profile = runix_runner_agent::detect(&temp("enrolled"));
    let register = |token: &str, name: &str, projects: &[&str]| {
        api.send(
            "POST",
            "",
            protocol::REGISTER,
            &json!({
                "token": token, "name": name, "capacity": 1, "profile": profile,
                "projects": projects,
            }),
        )
    };
    let invite = |body: Value| -> (String, String) {
        let (code, body) = api.send("POST", OWNER, protocol::INVITATIONS, &body);
        assert_eq!(code, 201, "{body}");
        let invited: Value = serde_json::from_str(&body).unwrap();
        (
            invited["code"].as_str().unwrap().to_owned(),
            invited["info"]["id"].as_str().unwrap().to_owned(),
        )
    };
    let taken_by = |id: &str| -> Value {
        let (_, list) = api.get(OWNER, protocol::INVITATIONS);
        let list: Vec<Value> = serde_json::from_str(&list).unwrap();
        list.iter().find(|i| i["id"] == *id).unwrap()["accepted_by"].clone()
    };

    // A token of the role `runner` registers, as many machines as wanted: nothing else.
    let enrol = api.limited("enrol", "runner", &["acme/*"]);
    for path in [
        protocol::PIPELINES,
        protocol::AGENTS,
        protocol::WHOAMI,
        protocol::METRICS,
        "/registry/cargo/api/v1/crates",
    ] {
        let (code, body) = api.get(&enrol, path);
        assert_eq!(code, 403, "{path}: {body}");
    }
    assert_eq!(api.submit(&enrol).0, 403);
    let (code, body) = register(&enrol, "one", &[]);
    assert!(
        code == 403 && body.contains("add --projects 'acme/*'"),
        "{body}"
    );
    assert_eq!(register(&enrol, "one", &["acme/api"]).0, 200);
    assert_eq!(register(&enrol, "two", &["acme/*"]).0, 200);
    let (code, body) = api.send("POST", &enrol, "/api/v1/agents/one/pause", &json!(null));
    assert_eq!(code, 403, "{body}");

    // A code: what is refused leaves it open, and it is nobody's token.
    let (code, id) = invite(json!({ "role": "runner", "projects": ["acme/*"] }));
    for path in [protocol::PIPELINES, protocol::AGENTS] {
        assert_eq!(api.get(&code, path).0, 401, "{path}");
    }
    let (status, body) = register(&code, "three", &["other/app"]);
    assert!(
        status == 403 && body.contains(&format!("the invitation {id} is limited to the projects")),
        "{body}"
    );
    assert_eq!(taken_by(&id), Value::Null);
    // However many machines ask at once, one takes it.
    let answers: Vec<u16> = std::thread::scope(|all| {
        let asking: Vec<_> = (0..4)
            .map(|_| all.spawn(|| register(&code, "three", &["acme/api"]).0))
            .collect();
        asking.into_iter().map(|a| a.join().unwrap()).collect()
    });
    assert_eq!(answers.iter().filter(|s| **s == 200).count(), 1);
    assert_eq!(answers.iter().filter(|s| **s == 401).count(), 3);
    assert_eq!(taken_by(&id), "agent-3");
    let (status, body) = register(&code, "four", &["acme/api"]);
    assert!(
        status == 401 && body.contains("a code registers one machine, once; ask for another one"),
        "{body}"
    );
    // Nor does it give a token any more; and it is the agent that is revoked, not it.
    let (status, _) = api.send(
        "POST",
        "",
        protocol::ACCEPT,
        &json!({ "code": code, "name": "mallory" }),
    );
    assert_eq!(status, 401);
    let (status, body) = api.send(
        "DELETE",
        OWNER,
        &format!("/api/v1/invitations/{id}"),
        &json!(null),
    );
    assert!(status == 409 && body.contains("by agent-3"), "{body}");

    // One of a role that does not register: refused, and still open for who it is for.
    let (viewer, id) = invite(json!({ "role": "viewer" }));
    let (status, body) = register(&viewer, "five", &[]);
    assert!(status == 403 && body.contains("(viewer)"), "{body}");
    assert_eq!(taken_by(&id), Value::Null);
    // One of a team: of the role and the projects the team has now.
    let team = |role: &str| {
        let (status, body) = api.send(
            "PUT",
            OWNER,
            "/api/v1/teams/machines",
            &json!({ "role": role, "projects": ["acme/*"] }),
        );
        assert!(status == 200 || status == 201, "{body}");
    };
    team("viewer");
    let (code, _) = invite(json!({ "team": "machines" }));
    assert_eq!(register(&code, "six", &["acme/api"]).0, 403);
    team("runner");
    assert_eq!(register(&code, "six", &["acme/api"]).0, 200);

    // The trail says by which invitation each came.
    let (_, trail) = api.get(OWNER, protocol::AUDIT);
    let trail: Vec<Value> = serde_json::from_str(&trail).unwrap();
    let three = trail
        .iter()
        .find(|e| e["object"] == "agent agent-3 three")
        .unwrap_or_else(|| panic!("{trail:?}"));
    let by = three["actor"].as_str().unwrap();
    assert!(by.starts_with("invitation:"), "{by}");
    assert!(!trail.iter().any(|e| e.to_string().contains(&code)));
}
