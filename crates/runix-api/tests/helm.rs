//! The charts of Helm against the official client: `helm push` to the container registry of
//! a real server, `helm pull`, `helm template` and `helm dependency build` from it; the same
//! charts in a classic repository (`helm repo add`, `helm search repo`, `helm pull`); the
//! refusals (a viewer pushing, no token). Skipped where `helm` is not installed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use runix_runner::protocol;
use serde_json::{Value, json};

const OWNER: &str = "helm-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-helm-{name}-{}", std::process::id()));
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
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// `helm`, alone: neither the logins nor the repositories of the user.
fn helm(home: &Path, args: &[&str], input: Option<&str>) -> (bool, String) {
    let mut child = Command::new("helm")
        .args(args)
        .current_dir(home)
        .env("HELM_CONFIG_HOME", home.join("config"))
        .env("HELM_CACHE_HOME", home.join("cache"))
        .env("HELM_DATA_HOME", home.join("data"))
        .env("NO_PROXY", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut to, input.unwrap_or_default().as_bytes()).unwrap();
    drop(to);
    let out = child.wait_with_output().unwrap();
    let said = [out.stdout, out.stderr].map(|o| String::from_utf8_lossy(&o).into_owned());
    (out.status.success(), said.concat())
}

/// The chart `name` at `version`, which says `says`; its archive.
fn chart(root: &Path, name: &str, version: &str, more: &str) -> String {
    let dir = root.join(format!("{name}-{version}")).join(name);
    std::fs::create_dir_all(dir.join("templates")).unwrap();
    std::fs::write(
        dir.join("Chart.yaml"),
        format!(
            "apiVersion: v2\nname: {name}\nversion: {version}\nappVersion: \"7\"\ndescription: The {name} of RUNIX\n{more}"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("values.yaml"), "greeting: hello\n").unwrap();
    std::fs::write(
        dir.join("templates/config.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: {{ .Chart.Name }}\ndata:\n  says: \"{{ .Values.greeting }} from {{ .Chart.Name }} {{ .Chart.Version }}\"\n",
    )
    .unwrap();
    let (at, out) = (dir.display().to_string(), root.display().to_string());
    if !more.is_empty() {
        let (ok, said) = helm(root, &["dependency", "build", &at, "--plain-http"], None);
        assert!(ok, "{said}");
    }
    let (ok, said) = helm(root, &["package", &at, "-d", &out], None);
    assert!(ok, "{said}");
    format!("{out}/{name}-{version}.tgz")
}

fn login(home: &Path, host: &str, token: &str) {
    let args = [
        "registry",
        "login",
        host,
        "-u",
        "token",
        "--password-stdin",
        "--plain-http",
    ];
    let (ok, said) = helm(home, &args, Some(token));
    assert!(ok, "{said}");
}

#[test]
fn helm_pushes_its_charts_and_reads_them_both_ways() {
    if !here("helm") {
        eprintln!("skipped: no helm here");
        return;
    }
    let root = temp("clients");
    let data = root.join("server");
    let server = serve(move || runix_api::router(config(data)));
    let host = server.trim_start_matches("http://").to_owned();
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

    // As the container registry: pushed, then read.
    login(&root, &host, OWNER);
    let charts = format!("oci://{host}/charts");
    let push = |home: &Path, file: &str| helm(home, &["push", file, &charts, "--plain-http"], None);
    for version in ["1.0.0", "1.1.0", "2.0.0-rc.1"] {
        let (ok, said) = push(&root, &chart(&root, "base", version, ""));
        assert!(ok && said.contains("Pushed:"), "{said}");
    }
    let needs =
        format!("dependencies:\n  - name: base\n    version: ~1.0\n    repository: {charts}\n");
    let app = chart(&root, "app", "0.3.0+build.5", &needs);
    let (ok, said) = push(&root, &app);
    assert!(ok, "{said}");
    let from = format!("{charts}/app");
    let (ok, said) = helm(
        &root,
        &[
            "template",
            "one",
            &from,
            "--version",
            "0.3.0+build.5",
            "--plain-http",
        ],
        None,
    );
    assert!(ok, "{said}");
    assert!(said.contains("hello from app 0.3.0+build.5"), "{said}");
    assert!(said.contains("hello from base 1.0.0"), "{said}");

    // As a classic repository, with the token of someone who only reads.
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let address = format!("{server}/registry/helm/charts");
    let add = |home: &Path, token: &str| {
        let args = [
            "repo",
            "add",
            "runix",
            &address,
            "--username",
            "token",
            "--password-stdin",
        ];
        helm(home, &args, Some(token))
    };
    let (ok, said) = add(&other, &viewer);
    assert!(ok, "{said}");
    let search = |home: &Path| -> Value {
        let (ok, said) = helm(
            home,
            &["search", "repo", "runix/", "--versions", "-o", "json"],
            None,
        );
        assert!(ok, "{said}");
        serde_json::from_str(&said).unwrap()
    };
    let found = search(&other);
    let versions: Vec<(&str, &str)> = (found.as_array().unwrap().iter())
        .map(|c| (c["name"].as_str().unwrap(), c["version"].as_str().unwrap()))
        .collect();
    // Those that are not previews, the highest first.
    let expected = [
        ("runix/app", "0.3.0+build.5"),
        ("runix/base", "1.1.0"),
        ("runix/base", "1.0.0"),
    ];
    assert_eq!(versions, expected);
    assert_eq!(found[1]["description"], "The base of RUNIX");
    let (ok, said) = helm(
        &other,
        &["pull", "runix/app", "--version", "0.3.0+build.5"],
        None,
    );
    assert!(ok, "{said}");
    assert_eq!(
        std::fs::read(other.join("app-0.3.0+build.5.tgz")).unwrap(),
        std::fs::read(&app).unwrap()
    );
    let (ok, said) = helm(&other, &["template", "one", "runix/base"], None);
    assert!(ok && said.contains("hello from base 1.1.0"), "{said}");

    // Pushed since: there at the next update.
    let (ok, said) = push(&root, &chart(&root, "base", "1.2.0", ""));
    assert!(ok, "{said}");
    let (ok, said) = helm(&other, &["repo", "update"], None);
    assert!(ok, "{said}");
    assert_eq!(search(&other)[1]["version"], "1.2.0");

    // A viewer pushes nothing; nobody reads anything.
    login(&other, &host, &viewer);
    let (ok, said) = push(&other, &app);
    assert!(!ok, "{said}");
    let (ok, said) = add(&root, "not-a-token");
    assert!(!ok && said.contains("401"), "{said}");
    let read = |path: &str, token: &str| {
        http()
            .get(format!("{server}/registry/helm/{path}"))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap()
    };
    assert_eq!(read("charts/index.yaml", "x").status(), 401);
    // Of this folder alone.
    let elsewhere: Value = read("others/index.yaml", &viewer)
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(elsewhere["entries"], json!({}));
    for path in [
        "charts/base-9.0.0.tgz",
        "charts/base-1.0.0.tgz.prov",
        "a%2F..%2Fb/index.yaml",
    ] {
        assert_eq!(read(path, &viewer).status(), 404, "{path}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
