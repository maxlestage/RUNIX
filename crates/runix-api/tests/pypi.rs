//! The Python package index against the official clients: `twine upload` of wheels and
//! of a source distribution to a real server, `pip install` in a virtual environment
//! (the latest version, then one pinned), the refusals (a file uploaded twice, a token
//! without the `release` permission, no token), and the files kept across a restart on
//! PostgreSQL. Skipped where twine or python3 is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};

const OWNER: &str = "pypi-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-pypi-{name}-{}", std::process::id()));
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

/// Builds the distributions of `runix-hello` at `version` with Python alone: a wheel,
/// and a source distribution if `sdist`. Their paths.
fn distributions(root: &Path, version: &str, sdist: bool) -> Vec<PathBuf> {
    let out = root.join(format!("dist-{version}"));
    std::fs::create_dir_all(&out).unwrap();
    let script = r#"
import base64, hashlib, io, sys, tarfile, zipfile
out, version, sdist = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
meta = ("Metadata-Version: 2.1\nName: runix-hello\nVersion: %s\n"
        "Summary: Says hello from the RUNIX index\nRequires-Python: >=3.8\n" % version)
files = {
    "runix_hello/__init__.py": "def greet():\n    return 'hello from runix-hello %s'\n" % version,
    "runix_hello-%s.dist-info/METADATA" % version: meta,
    "runix_hello-%s.dist-info/WHEEL" % version:
        "Wheel-Version: 1.0\nGenerator: runix-tests\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
}
record = "runix_hello-%s.dist-info/RECORD" % version
lines = []
for name, text in files.items():
    data = text.encode()
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    lines.append("%s,sha256=%s,%d" % (name, digest, len(data)))
lines.append(record + ",,")
files[record] = "\n".join(lines) + "\n"
wheel = "%s/runix_hello-%s-py3-none-any.whl" % (out, version)
with zipfile.ZipFile(wheel, "w", zipfile.ZIP_DEFLATED) as z:
    for name, text in files.items():
        z.writestr(name, text)
print(wheel)
if sdist:
    path = "%s/runix_hello-%s.tar.gz" % (out, version)
    with tarfile.open(path, "w:gz") as t:
        for name, text in [("PKG-INFO", meta), ("runix_hello/__init__.py", files["runix_hello/__init__.py"])]:
            data = text.encode()
            info = tarfile.TarInfo("runix_hello-%s/%s" % (version, name))
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))
    print(path)
"#;
    let (ok, said) = run(Command::new("python3").args([
        "-I",
        "-c",
        script,
        out.to_str().unwrap(),
        version,
        if sdist { "1" } else { "0" },
    ]));
    assert!(ok, "{said}");
    said.lines().map(PathBuf::from).collect()
}

fn twine(server: &str, token: &str, files: &[PathBuf]) -> (bool, String) {
    run(Command::new("twine")
        .args([
            "upload",
            "--non-interactive",
            "--disable-progress-bar",
            "--verbose",
            "--repository-url",
            &format!("{server}/registry/pypi/legacy/"),
        ])
        .args(files)
        .env("TWINE_USERNAME", "__token__")
        .env("TWINE_PASSWORD", token)
        .env("PYTHON_KEYRING_BACKEND", "keyring.backends.null.Keyring"))
}

/// A virtual environment: its Python.
fn venv(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    let (ok, said) = run(Command::new("python3").args(["-m", "venv", dir.to_str().unwrap()]));
    assert!(ok, "{said}");
    dir.join("bin").join("python")
}

fn pip_install(python: &Path, server: &str, token: Option<&str>, wanted: &str) -> (bool, String) {
    let host = server.trim_start_matches("http://");
    let index = match token {
        Some(t) => format!("http://__token__:{t}@{host}/registry/pypi/simple/"),
        None => format!("http://{host}/registry/pypi/simple/"),
    };
    run(Command::new(python).args([
        "-m",
        "pip",
        "install",
        "--no-input",
        "--no-cache-dir",
        "--disable-pip-version-check",
        "--index-url",
        &index,
        wanted,
    ]))
}

fn greeting(python: &Path) -> String {
    let (ok, said) =
        run(Command::new(python).args(["-c", "import runix_hello; print(runix_hello.greet())"]));
    assert!(ok, "{said}");
    said.trim().to_owned()
}

fn clients_here() -> bool {
    if here("twine") && here("python3") {
        return true;
    }
    eprintln!("skipped: no twine or python3 here");
    false
}

#[test]
fn twine_uploads_and_pip_installs_from_the_index() {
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

    let first = distributions(&root, "1.0.0", false);
    let (ok, said) = twine(&server, OWNER, &first);
    assert!(ok, "{said}");
    let second = distributions(&root, "1.1.0", true);
    assert_eq!(second.len(), 2);
    let (ok, said) = twine(&server, OWNER, &second);
    assert!(ok, "{said}");

    // Never twice the same file; never by a viewer.
    let (ok, said) = twine(&server, OWNER, &first);
    assert!(!ok);
    assert!(said.contains("File already exists"), "{said}");
    let third = distributions(&root, "1.2.0", false);
    let (ok, said) = twine(&server, &viewer, &third);
    assert!(!ok);
    assert!(said.contains("needs the `release` permission"), "{said}");

    // The page of the project: a link to each file, with its digest.
    let page = http()
        .get(format!("{server}/registry/pypi/simple/runix-hello/"))
        .header("Authorization", format!("Bearer {viewer}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    for file in [
        "runix_hello-1.0.0-py3-none-any.whl",
        "runix_hello-1.1.0-py3-none-any.whl",
        "runix_hello-1.1.0.tar.gz",
    ] {
        assert!(
            page.contains(&format!("../../files/{file}#sha256=")),
            "{page}"
        );
    }
    assert!(page.contains("data-requires-python=\"&gt;=3.8\""), "{page}");
    assert!(!page.contains("1.2.0"), "{page}");
    // A name as it is written is sent to its normalized page.
    let moved = http()
        .get(format!("{server}/registry/pypi/simple/Runix_Hello/"))
        .header("Authorization", format!("Bearer {viewer}"))
        .config()
        .max_redirects(0)
        .build()
        .call()
        .unwrap();
    assert_eq!(moved.status(), 301);
    assert_eq!(
        moved.headers()["location"],
        "/registry/pypi/simple/runix-hello/"
    );

    // Installed with pip: the latest, then one pinned.
    let python = venv(&root, "latest");
    let (ok, said) = pip_install(&python, &server, Some(&viewer), "runix-hello");
    assert!(ok, "{said}");
    assert_eq!(greeting(&python), "hello from runix-hello 1.1.0");
    let python = venv(&root, "pinned");
    let (ok, said) = pip_install(&python, &server, Some(&viewer), "Runix_Hello<1.1");
    assert!(ok, "{said}");
    assert_eq!(greeting(&python), "hello from runix-hello 1.0.0");

    // Without a token: nothing.
    let (ok, said) = pip_install(&python, &server, None, "runix-hello==1.1.0");
    assert!(!ok, "{said}");
    let refused = http()
        .get(format!("{server}/registry/pypi/simple/"))
        .call()
        .unwrap();
    assert_eq!(refused.status(), 401);
    assert_eq!(
        refused.headers()["www-authenticate"],
        "Basic realm=\"RUNIX\""
    );

    // The audit trail says who uploaded what.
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
        seen("token:", Some("pypi runix_hello-1.1.0.tar.gz"), 200),
        "{trail:#?}"
    );
    assert!(
        seen(
            "token:",
            Some("pypi runix_hello-1.0.0-py3-none-any.whl"),
            400
        ),
        "{trail:#?}"
    );
    assert!(seen("token:dashboard", None, 403), "{trail:#?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn uploaded_files_outlive_their_server() {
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
    let (ok, said) = twine(&first, OWNER, &distributions(&root, "2.0.0", false));
    assert!(ok, "{said}");

    let second = on_db();
    let python = venv(&root, "env");
    let (ok, said) = pip_install(&python, &second, Some(OWNER), "runix-hello");
    assert!(ok, "{said}");
    assert_eq!(greeting(&python), "hello from runix-hello 2.0.0");
    // Still never replaced.
    let (ok, said) = twine(&second, OWNER, &distributions(&root, "2.0.0", false));
    assert!(!ok);
    assert!(said.contains("File already exists"), "{said}");
    let _ = std::fs::remove_dir_all(&root);
}
