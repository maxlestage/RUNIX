//! The npm registry against the official client: `npm publish` to a real server,
//! `npm install` in a project that depends on what was published, `npm dist-tag`,
//! `npm view`, `npm whoami`, `npm search`, the refusals (a version published twice, a
//! token without the `release` permission, no token), and the packages kept across a
//! restart on PostgreSQL. Skipped where npm is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};

const OWNER: &str = "npm-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-npm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(data: PathBuf) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::NONE,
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

/// Serves what `app` makes; its address, `http://127.0.0.1:PORT`.
fn serve(app: impl FnOnce() -> axum::Router + Send + 'static) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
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
    address
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn npm_here() -> bool {
    Command::new("npm")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// npm with a configuration of its own: the registry at `server`, and `token`.
struct Npm {
    root: PathBuf,
}

impl Npm {
    fn run(&self, server: &str, token: &str, dir: &Path, args: &[&str]) -> (bool, String) {
        let rc = self.root.join(format!("npmrc-{}", token.len()));
        let host = server.trim_start_matches("http:");
        std::fs::write(
            &rc,
            format!("registry={server}/registry/npm/\n{host}/registry/npm/:_authToken={token}\n"),
        )
        .unwrap();
        let out = Command::new("npm")
            .args(args)
            .current_dir(dir)
            .env("NPM_CONFIG_USERCONFIG", &rc)
            .env("NPM_CONFIG_CACHE", self.root.join("cache"))
            .env("NPM_CONFIG_UPDATE_NOTIFIER", "false")
            .env("NPM_CONFIG_AUDIT", "false")
            .env("NPM_CONFIG_FUND", "false")
            .env("NPM_CONFIG_LOGLEVEL", "warn")
            .output()
            .unwrap();
        (
            out.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }
}

/// The package `@runix/hello` at `version`, whose function says which version it is.
fn package(root: &Path, version: &str) -> PathBuf {
    let dir = root.join(format!("hello-{version}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("package.json"),
        json!({
            "name": "@runix/hello", "version": version, "main": "index.js",
            "description": "Says hello from the RUNIX registry", "license": "MIT"
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("index.js"),
        format!("module.exports = () => \"hello from @runix/hello {version}\";\n"),
    )
    .unwrap();
    dir
}

/// A project that depends on `@runix/hello` as `wanted`.
fn project(root: &Path, name: &str, wanted: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("package.json"),
        json!({ "name": name, "version": "0.0.0", "private": true,
                "dependencies": { "@runix/hello": wanted } })
        .to_string(),
    )
    .unwrap();
    dir
}

/// What `require('@runix/hello')()` says in `dir`.
fn greeting(dir: &Path) -> String {
    let out = Command::new("node")
        .args(["-e", "console.log(require('@runix/hello')())"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn npm_publishes_installs_tags_and_searches_with_the_registry() {
    if !npm_here() {
        eprintln!("skipped: no npm here");
        return;
    }
    let root = temp("client");
    let data = root.join("data");
    let server = serve(move || runix_api::router(config(data)));
    let viewer = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {OWNER}"))
        .send_json(json!({ "name": "dashboard", "role": "viewer" }))
        .unwrap()
        .body_mut()
        .read_json::<Value>()
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let npm = Npm { root: root.clone() };

    for version in ["1.0.0", "1.0.1"] {
        let (ok, said) = npm.run(&server, OWNER, &package(&root, version), &["publish"]);
        assert!(ok, "{said}");
        assert!(said.contains(&format!("@runix/hello@{version}")), "{said}");
    }
    // Never twice the same version; never by a viewer.
    let (ok, said) = npm.run(&server, OWNER, &package(&root, "1.0.1"), &["publish"]);
    assert!(!ok);
    assert!(said.contains("cannot publish over"), "{said}");
    let (ok, said) = npm.run(&server, &viewer, &package(&root, "1.0.2"), &["publish"]);
    assert!(!ok);
    assert!(said.contains("needs the `release` permission"), "{said}");

    // Installed in a project: the latest of ^1.0.0.
    let app = project(&root, "app", "^1.0.0");
    let (ok, said) = npm.run(&server, &viewer, &app, &["install"]);
    assert!(ok, "{said}");
    assert_eq!(greeting(&app), "hello from @runix/hello 1.0.1");
    let lock = std::fs::read_to_string(app.join("package-lock.json")).unwrap();
    assert!(lock.contains("\"integrity\": \"sha512-"), "{lock}");

    // A dist-tag, then installed by it.
    let (ok, said) = npm.run(
        &server,
        OWNER,
        &root,
        &["dist-tag", "add", "@runix/hello@1.0.0", "stable"],
    );
    assert!(ok, "{said}");
    let (ok, said) = npm.run(
        &server,
        &viewer,
        &root,
        &["view", "@runix/hello", "dist-tags", "--json"],
    );
    assert!(ok, "{said}");
    assert_eq!(
        serde_json::from_str::<Value>(&said).unwrap(),
        json!({ "latest": "1.0.1", "stable": "1.0.0" })
    );
    let pinned = project(&root, "pinned", "stable");
    let (ok, said) = npm.run(&server, &viewer, &pinned, &["install"]);
    assert!(ok, "{said}");
    assert_eq!(greeting(&pinned), "hello from @runix/hello 1.0.0");
    let (ok, said) = npm.run(
        &server,
        &viewer,
        &root,
        &["dist-tag", "rm", "@runix/hello", "stable"],
    );
    assert!(!ok, "{said}");

    let (ok, said) = npm.run(&server, &viewer, &root, &["whoami"]);
    assert!(ok, "{said}");
    assert_eq!(said.trim(), "dashboard");
    let (ok, said) = npm.run(&server, &viewer, &root, &["search", "hello"]);
    assert!(ok, "{said}");
    assert!(said.contains("@runix/hello"), "{said}");

    // Without a token: nothing.
    let status = http()
        .get(format!("{server}/registry/npm/@runix%2fhello"))
        .call()
        .unwrap()
        .status();
    assert_eq!(status, 401);

    // The audit trail says who published and tagged what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=100", protocol::AUDIT))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |action: &str, actor: &str, object: &str, status: u16| {
        trail.iter().any(|e| {
            e.action == action
                && e.actor.starts_with(actor)
                && e.object.as_deref() == Some(object)
                && e.status == status
        })
    };
    assert!(
        seen("package.publish", "token:", "npm @runix/hello", 201),
        "{trail:#?}"
    );
    assert!(
        seen(
            "package.publish",
            "token:dashboard",
            "npm @runix/hello",
            403
        ),
        "{trail:#?}"
    );
    assert!(
        seen("package.tag", "token:", "npm @runix/hello stable", 200),
        "{trail:#?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn published_packages_outlive_their_server() {
    if !npm_here() {
        eprintln!("skipped: no npm here");
        return;
    }
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let root = temp("restart");
    let on_db = || {
        let url = postgres.url.clone();
        let data = root.join("data");
        serve(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config(data), db).await.unwrap()
                })
            })
        })
    };
    let npm = Npm { root: root.clone() };
    let first = on_db();
    let (ok, said) = npm.run(
        &first,
        OWNER,
        &package(&root, "2.0.0"),
        &["publish", "--tag", "next"],
    );
    assert!(ok, "{said}");

    let second = on_db();
    let app = project(&root, "app", "next");
    let (ok, said) = npm.run(&second, OWNER, &app, &["install"]);
    assert!(ok, "{said}");
    assert_eq!(greeting(&app), "hello from @runix/hello 2.0.0");
    let (ok, said) = npm.run(
        &second,
        OWNER,
        &root,
        &["view", "@runix/hello", "dist-tags", "--json"],
    );
    assert!(ok, "{said}");
    assert_eq!(
        serde_json::from_str::<Value>(&said).unwrap(),
        json!({ "latest": "2.0.0", "next": "2.0.0" })
    );
    let _ = std::fs::remove_dir_all(&root);
}
