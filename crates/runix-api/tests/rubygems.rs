//! The RubyGems repository against the official client: `gem build`, then `gem push` to
//! a real server, `gem install` from it (a gem whose dependency the compact index
//! resolves to an older version, then the latest), the refusals (a version pushed twice,
//! a token without the `release` permission, no token), and the gems kept across a
//! restart on PostgreSQL. Skipped where `gem` is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};

const OWNER: &str = "gems-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-gems-{name}-{}", std::process::id()));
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

fn here(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run(command: &mut Command) -> (bool, String) {
    let out = command.output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// Builds `name` at `version` with `gem build`: a gem whose `greet` says its version,
/// depending on `needs` (a gem and its requirement). Its path.
fn build(root: &Path, name: &str, version: &str, needs: Option<(&str, &str)>) -> PathBuf {
    let dir = root.join(format!("src-{name}-{version}"));
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    let module = if name == "runix-hello" {
        "Hello"
    } else {
        "App"
    };
    let file = name.trim_start_matches("runix-");
    std::fs::write(
        dir.join("lib").join(format!("{file}.rb")),
        format!("module {module}\n  def self.greet = \"hello from {name} {version}\"\nend\n"),
    )
    .unwrap();
    let dependency = needs
        .map(|(n, r)| format!("  s.add_dependency \"{n}\", \"{r}\"\n"))
        .unwrap_or_default();
    std::fs::write(
        dir.join(format!("{name}.gemspec")),
        format!(
            "Gem::Specification.new do |s|\n  s.name = \"{name}\"\n  s.version = \"{version}\"\n  \
             s.summary = \"Says hello from the RUNIX repository\"\n  s.authors = [\"RUNIX\"]\n  \
             s.license = \"MIT\"\n  s.files = [\"lib/{file}.rb\"]\n  \
             s.required_ruby_version = \">= 2.6\"\n{dependency}end\n"
        ),
    )
    .unwrap();
    let (ok, said) = run(Command::new("gem")
        .args(["build", &format!("{name}.gemspec")])
        .current_dir(&dir));
    assert!(ok, "{said}");
    dir.join(format!("{name}-{version}.gem"))
}

/// `gem`, alone: no configuration nor cache of the user's.
fn gem(root: &Path) -> Command {
    let mut command = Command::new("gem");
    command
        .env("GEM_SPEC_CACHE", root.join("spec-cache"))
        .env("GEMRC", root.join("gemrc"))
        .env_remove("GEM_HOST_API_KEY");
    command
}

fn push(root: &Path, server: &str, token: &str, file: &Path) -> (bool, String) {
    run(gem(root)
        .args(["push", "--host", &format!("{server}/registry/rubygems")])
        .arg(file)
        .env("GEM_HOST_API_KEY", token))
}

/// Installs `wanted` (at `version`, if given) into `home`.
fn install(
    root: &Path,
    home: &Path,
    server: &str,
    token: Option<&str>,
    wanted: &str,
    version: Option<&str>,
) -> (bool, String) {
    let host = server.trim_start_matches("http://");
    let source = match token {
        Some(t) => format!("http://token:{t}@{host}/registry/rubygems/"),
        None => format!("http://{host}/registry/rubygems/"),
    };
    let mut command = gem(root);
    command
        .args([
            "install",
            wanted,
            "--no-document",
            "--clear-sources",
            "--source",
        ])
        .arg(&source)
        .arg("--install-dir")
        .arg(home);
    if let Some(v) = version {
        command.args(["--version", v]);
    }
    run(&mut command)
}

/// What `code` prints, with the gems of `home`.
fn ruby(home: &Path, code: &str) -> String {
    let (ok, said) = run(Command::new("ruby")
        .args(["-e", code])
        .env("GEM_HOME", home)
        .env("GEM_PATH", home));
    assert!(ok, "{said}");
    said.trim().to_owned()
}

fn clients_here() -> bool {
    if here("gem") && here("ruby") {
        return true;
    }
    eprintln!("skipped: no gem or ruby here");
    false
}

#[test]
fn gem_pushes_and_installs_from_the_repository() {
    if !clients_here() {
        return;
    }
    let root = temp("clients");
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

    let old = build(&root, "runix-hello", "1.0.0", None);
    let new = build(&root, "runix-hello", "1.1.0", None);
    let app = build(&root, "runix-app", "1.0.0", Some(("runix-hello", "< 1.1")));
    for file in [&old, &new, &app] {
        let (ok, said) = push(&root, &server, OWNER, file);
        assert!(ok, "{said}");
        assert!(said.contains("Successfully registered gem"), "{said}");
    }

    // Never twice the same version; never by a viewer.
    let (ok, said) = push(&root, &server, OWNER, &new);
    assert!(!ok, "{said}");
    assert!(
        said.contains("Repushing of gem versions is not allowed"),
        "{said}"
    );
    let (ok, said) = push(
        &root,
        &server,
        &viewer,
        &build(&root, "runix-hello", "1.2.0", None),
    );
    assert!(!ok, "{said}");
    assert!(said.contains("needs the `release` permission"), "{said}");

    // The compact index: each version, its dependencies, the checksum of its file.
    let read = |path: &str| {
        http()
            .get(format!("{server}/registry/rubygems/{path}"))
            .header("Authorization", format!("Bearer {viewer}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap()
    };
    let info = read("info/runix-app");
    assert!(
        info.starts_with("---\n1.0.0 runix-hello:< 1.1|checksum:"),
        "{info}"
    );
    let versions = read("versions");
    assert!(
        versions.contains("\nrunix-hello 1.0.0,1.1.0 "),
        "{versions}"
    );
    assert_eq!(read("names"), "---\nrunix-app\nrunix-hello\n");

    // Installed with gem: the dependency as the app needs it, then the latest.
    let home = root.join("app-home");
    let (ok, said) = install(&root, &home, &server, Some(&viewer), "runix-app", None);
    assert!(ok, "{said}");
    assert_eq!(
        ruby(
            &home,
            "require 'app'; require 'hello'; puts App.greet, Hello.greet"
        ),
        "hello from runix-app 1.0.0\nhello from runix-hello 1.0.0"
    );
    let home = root.join("latest-home");
    let (ok, said) = install(&root, &home, &server, Some(&viewer), "runix-hello", None);
    assert!(ok, "{said}");
    assert_eq!(
        ruby(&home, "require 'hello'; puts Hello.greet"),
        "hello from runix-hello 1.1.0"
    );

    // Installed with Bundler, from a Gemfile.
    if here("bundle") {
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let host = server.trim_start_matches("http://");
        std::fs::write(
            project.join("Gemfile"),
            format!("source \"http://{host}/registry/rubygems/\"\ngem \"runix-app\"\n"),
        )
        .unwrap();
        let bundle = |args: &[&str]| {
            run(Command::new("bundle")
                .args(args)
                .current_dir(&project)
                .env("BUNDLE_GEMFILE", project.join("Gemfile"))
                .env("BUNDLE_PATH", project.join("vendor"))
                .env("BUNDLE_USER_HOME", root.join("bundle-home"))
                .env_remove("BUNDLE_FROZEN"))
        };
        // The token as Bundler keeps credentials: by host, not in the Gemfile.
        let address = host.split(':').next().unwrap();
        let credentials = format!("token:{viewer}");
        let (ok, said) = bundle(&["config", "set", "--local", address, &credentials]);
        assert!(ok, "{said}");
        let (ok, said) = bundle(&["install"]);
        assert!(ok, "{said}");
        let (ok, said) = bundle(&[
            "exec",
            "ruby",
            "-e",
            "require 'app'; require 'hello'; puts Hello.greet",
        ]);
        assert!(ok, "{said}");
        assert_eq!(said.trim(), "hello from runix-hello 1.0.0");
        let lock = std::fs::read_to_string(project.join("Gemfile.lock")).unwrap();
        assert!(lock.contains("runix-hello (1.0.0)"), "{lock}");
    }

    // Without a token: nothing.
    let home = root.join("anonymous-home");
    let (ok, said) = install(&root, &home, &server, None, "runix-hello", Some("1.0.0"));
    assert!(!ok, "{said}");
    let refused = http()
        .get(format!("{server}/registry/rubygems/versions"))
        .call()
        .unwrap();
    assert_eq!(refused.status(), 401);

    // The audit trail says who pushed what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=100", protocol::AUDIT))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |actor: &str, object: Option<&str>, status: u16| {
        trail.iter().any(|e| {
            e.action == "package.publish"
                && e.actor.starts_with(actor)
                && e.object.as_deref() == object
                && e.status == status
        })
    };
    assert!(
        seen("token:", Some("gem runix-app-1.0.0"), 200),
        "{trail:#?}"
    );
    assert!(
        seen("token:", Some("gem runix-hello-1.1.0"), 409),
        "{trail:#?}"
    );
    assert!(seen("token:dashboard", None, 403), "{trail:#?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pushed_gems_outlive_their_server() {
    if !clients_here() {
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
    let first = on_db();
    let file = build(&root, "runix-hello", "2.0.0", None);
    let (ok, said) = push(&root, &first, OWNER, &file);
    assert!(ok, "{said}");

    let second = on_db();
    let home = root.join("home");
    let (ok, said) = install(&root, &home, &second, Some(OWNER), "runix-hello", None);
    assert!(ok, "{said}");
    assert_eq!(
        ruby(&home, "require 'hello'; puts Hello.greet"),
        "hello from runix-hello 2.0.0"
    );
    // Still never replaced.
    let (ok, said) = push(&root, &second, OWNER, &file);
    assert!(!ok);
    assert!(
        said.contains("Repushing of gem versions is not allowed"),
        "{said}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
