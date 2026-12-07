//! The Cargo registry against the official client: `cargo publish` to a real server,
//! `cargo build` of a project that depends on what was published, `cargo yank`,
//! `cargo search`, and the refusals (a version published twice, a token without the
//! `release` permission, a request without a token).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};

const OWNER: &str = "registry-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-registry-{name}-{}", std::process::id()));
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

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

/// Cargo, with a home of its own that knows the registry `runix`, and `token`.
struct Cargo {
    home: PathBuf,
    target: PathBuf,
}

impl Cargo {
    fn new(root: &Path, server: &str) -> Cargo {
        let home = root.join("cargo-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            format!(
                "[registries.runix]\nindex = \"sparse+{server}/registry/cargo/index/\"\n\
                 credential-provider = \"cargo:token\"\n[net]\nretry = 0\n"
            ),
        )
        .unwrap();
        Cargo {
            home,
            target: root.join("target"),
        }
    }

    /// Runs `cargo ARGS` in `dir` with `token`: whether it succeeded, and what it said.
    fn run(&self, dir: &Path, token: &str, args: &[&str]) -> (bool, String) {
        let out = Command::new(option_env!("CARGO").unwrap_or("cargo"))
            .args(args)
            .current_dir(dir)
            .env("CARGO_HOME", &self.home)
            .env("CARGO_TARGET_DIR", &self.target)
            .env("CARGO_REGISTRIES_RUNIX_TOKEN", token)
            .env("CARGO_TERM_COLOR", "never")
            .env_remove("RUSTFLAGS")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    }
}

/// A library `hello-runix` at `version`, whose `greet` says which version it is.
fn library(root: &Path, version: &str) -> PathBuf {
    let dir = root.join(format!("hello-runix-{version}"));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"hello-runix\"\nversion = \"{version}\"\nedition = \"2024\"\n\
             description = \"Says hello from the RUNIX registry\"\nlicense = \"MIT\"\n\
             publish = [\"runix\"]\n\n[features]\ndefault = [\"loud\"]\nloud = []\n\n[workspace]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("src/lib.rs"),
        format!(
            "pub fn greet() -> String {{\n    let text = \"hello from hello-runix {version}\";\n    \
             if cfg!(feature = \"loud\") {{ text.to_uppercase() }} else {{ text.to_owned() }}\n}}\n"
        ),
    )
    .unwrap();
    dir
}

#[test]
fn cargo_publishes_builds_yanks_and_searches_with_the_registry() {
    let root = temp("cargo");
    let config = runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: root.join("data"),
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
    };
    let server = serve(runix_api::router(config));
    let made = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {OWNER}"))
        .send_json(json!({ "name": "dashboard", "role": "viewer" }))
        .unwrap()
        .body_mut()
        .read_json::<Value>()
        .unwrap();
    let viewer = made["token"].as_str().unwrap().to_owned();
    let cargo = Cargo::new(&root, &server);

    // Published, then waited for by Cargo in the index.
    for version in ["0.1.0", "0.1.1"] {
        let (ok, said) = cargo.run(
            &library(&root, version),
            OWNER,
            &["publish", "--registry", "runix", "--allow-dirty"],
        );
        assert!(ok, "{said}");
        assert!(
            said.contains(&format!("Published hello-runix v{version}")),
            "{said}"
        );
    }
    // Never twice the same version; never by a viewer.
    let (ok, said) = cargo.run(
        &library(&root, "0.1.1"),
        OWNER,
        &[
            "publish",
            "--registry",
            "runix",
            "--allow-dirty",
            "--no-verify",
        ],
    );
    assert!(!ok);
    assert!(said.contains("already exists"), "{said}");
    // Sent anyway, the server refuses it too.
    let mut download = http()
        .get(format!(
            "{server}/registry/cargo/api/v1/crates/hello-runix/0.1.1/download"
        ))
        .header("Authorization", &viewer)
        .call()
        .unwrap();
    assert_eq!(download.status(), 200);
    let file = download
        .body_mut()
        .with_config()
        .limit(1 << 24)
        .read_to_vec()
        .unwrap();
    assert_eq!(&file[..2], [0x1f, 0x8b]);
    let send = |version: &str| {
        let meta = serde_json::to_vec(&json!({ "name": "hello-runix", "vers": version })).unwrap();
        let mut body = (meta.len() as u32).to_le_bytes().to_vec();
        body.extend(meta);
        body.extend((file.len() as u32).to_le_bytes());
        body.extend(&file);
        let mut answer = http()
            .put(format!("{server}/registry/cargo/api/v1/crates/new"))
            .header("Authorization", OWNER)
            .send(&body[..])
            .unwrap();
        let said = answer.body_mut().read_to_string().unwrap();
        (answer.status().as_u16(), said)
    };
    let (status, said) = send("0.1.1");
    assert_eq!(status, 409, "{said}");
    assert!(said.contains("is published already"), "{said}");
    // Nor a file that is not the crate it says it is.
    let (status, said) = send("0.1.2");
    assert_eq!(status, 400, "{said}");
    assert!(
        said.contains("everything is under hello-runix-0.1.2/"),
        "{said}"
    );
    let (ok, said) = cargo.run(
        &library(&root, "0.2.0"),
        &viewer,
        &[
            "publish",
            "--registry",
            "runix",
            "--allow-dirty",
            "--no-verify",
        ],
    );
    assert!(!ok);
    assert!(said.contains("needs the `release` permission"), "{said}");

    // A project that depends on it, built from the registry.
    let app = root.join("app");
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nhello-runix = { version = \"0.1\", registry = \"runix\", default-features = false }\n\n\
         [workspace]\n",
    )
    .unwrap();
    std::fs::write(
        app.join("src/main.rs"),
        "fn main() { println!(\"{}\", hello_runix::greet()); }\n",
    )
    .unwrap();

    // 0.1.1 yanked: a new lockfile takes 0.1.0.
    let (ok, said) = cargo.run(
        &app,
        OWNER,
        &["yank", "--registry", "runix", "hello-runix@0.1.1"],
    );
    assert!(ok, "{said}");
    let (ok, said) = cargo.run(&app, OWNER, &["run", "--quiet"]);
    assert!(ok, "{said}");
    assert!(said.contains("hello from hello-runix 0.1.0"), "{said}");

    // Unyanked: an update takes 0.1.1 (without the default feature: not loud).
    let (ok, said) = cargo.run(
        &app,
        OWNER,
        &["yank", "--undo", "--registry", "runix", "hello-runix@0.1.1"],
    );
    assert!(ok, "{said}");
    let (ok, said) = cargo.run(&app, OWNER, &["update"]);
    assert!(ok, "{said}");
    let (ok, said) = cargo.run(&app, OWNER, &["run", "--quiet"]);
    assert!(ok, "{said}");
    assert!(said.contains("hello from hello-runix 0.1.1"), "{said}");
    let lock = std::fs::read_to_string(app.join("Cargo.lock")).unwrap();
    assert!(lock.contains("checksum = \""), "{lock}");

    let (ok, said) = cargo.run(&app, OWNER, &["search", "--registry", "runix", "hello"]);
    assert!(ok, "{said}");
    assert!(
        said.contains("hello-runix = \"0.1.1\"") && said.contains("Says hello"),
        "{said}"
    );

    // Without a token: nothing, not even the index.
    for path in [
        "/registry/cargo/index/config.json",
        "/registry/cargo/index/he/ll/hello-runix",
        "/registry/cargo/api/v1/crates/hello-runix/0.1.0/download",
    ] {
        let status = http()
            .get(format!("{server}{path}"))
            .call()
            .unwrap()
            .status();
        assert_eq!(status, 401, "{path}");
    }
    // The index, as Cargo reads it: one line per version.
    let mut index = http()
        .get(format!("{server}/registry/cargo/index/he/ll/hello-runix"))
        .header("Authorization", &viewer)
        .call()
        .unwrap();
    let index = index.body_mut().read_to_string().unwrap();
    let lines: Vec<Value> = index
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{index}");
    assert_eq!(lines[0]["vers"], "0.1.0");
    assert_eq!(lines[1]["features"]["default"], json!(["loud"]));
    assert_eq!(lines[1]["yanked"], false);

    // The audit trail says who published and yanked what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=100", protocol::AUDIT))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |action: &str, object: Option<&str>, status: u16| {
        trail
            .iter()
            .any(|e| e.action == action && e.object.as_deref() == object && e.status == status)
    };
    assert!(seen("package.publish", None, 200), "{trail:#?}");
    assert!(seen("package.publish", None, 403), "{trail:#?}");
    assert!(
        seen("package.yank", Some("crate hello-runix@0.1.1"), 200),
        "{trail:#?}"
    );
    assert!(
        seen("package.unyank", Some("crate hello-runix@0.1.1"), 200),
        "{trail:#?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn published_crates_outlive_their_server() {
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
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    let config = runix_api::Config {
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
                    };
                    let app = runix_api::open(config, db).await.unwrap();
                    ready.send(()).unwrap();
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    axum::serve(listener, app).await
                })
        });
        started.recv_timeout(Duration::from_secs(60)).unwrap();
        address
    };
    let first = on_db();
    let cargo = Cargo::new(&root, &first);
    let (ok, said) = cargo.run(
        &library(&root, "1.0.0"),
        OWNER,
        &[
            "publish",
            "--registry",
            "runix",
            "--allow-dirty",
            "--no-verify",
        ],
    );
    assert!(ok, "{said}");
    let (ok, said) = cargo.run(
        &root,
        OWNER,
        &["yank", "--registry", "runix", "hello-runix@1.0.0"],
    );
    assert!(ok, "{said}");

    let second = on_db();
    let mut index = http()
        .get(format!("{second}/registry/cargo/index/he/ll/hello-runix"))
        .header("Authorization", OWNER)
        .call()
        .unwrap();
    assert_eq!(index.status(), 200);
    let line: Value =
        serde_json::from_str(index.body_mut().read_to_string().unwrap().trim()).unwrap();
    assert_eq!(
        (&line["vers"], &line["yanked"]),
        (&json!("1.0.0"), &json!(true))
    );
    let download = http()
        .get(format!(
            "{second}/registry/cargo/api/v1/crates/hello-runix/1.0.0/download"
        ))
        .header("Authorization", OWNER)
        .call()
        .unwrap();
    assert_eq!(download.status(), 200);
    let _ = std::fs::remove_dir_all(&root);
}
