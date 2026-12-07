//! Generic packages against a real client: `curl --upload-file` and `curl -O` on a real
//! server (`runix package` is tested with the command line); the refusals (a file put twice,
//! a wrong checksum, a token without the `release` permission, no token, a path that
//! leaves the registry), and the files kept across a restart on PostgreSQL.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const OWNER: &str = "generic-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-generic-{name}-{}", std::process::id()));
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

fn curl_here() -> bool {
    let here = Command::new("curl")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !here {
        eprintln!("skipped: no curl here");
    }
    here
}

/// curl, failing on an HTTP error: whether it succeeded, what it printed, its code.
fn curl(args: &[&str]) -> (bool, String) {
    let out = Command::new("curl")
        .args(["--silent", "--show-error", "--fail-with-body"])
        .args(args)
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

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A file of `size` bytes that are not all the same.
fn blob(path: &Path, size: usize, seed: u8) -> Vec<u8> {
    let bytes: Vec<u8> = (0..size)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

#[test]
fn curl_puts_and_fetches_generic_packages() {
    if !curl_here() {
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
    let owner = format!("Authorization: Bearer {OWNER}");
    let url = |rest: &str| format!("{server}/registry/generic/{rest}");

    // curl: a file of 3 MiB put, with its checksum, then fetched by the viewer (as the
    // password of Basic) and compared byte for byte.
    let tool = root.join("tool");
    let bytes = blob(&tool, 3 * 1024 * 1024 + 17, 7);
    let (ok, said) = curl(&[
        "-H",
        &owner,
        "-H",
        &format!("X-Checksum-Sha256: {}", sha256(&bytes)),
        "--upload-file",
        tool.to_str().unwrap(),
        &url("tools/1.0.0/tool"),
    ]);
    assert!(ok, "{said}");
    let kept: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(kept["sha256"], sha256(&bytes));
    assert_eq!(kept["size"], bytes.len());
    let fetched = root.join("fetched");
    let (ok, said) = curl(&[
        "-u",
        &format!("__token__:{viewer}"),
        "-o",
        fetched.to_str().unwrap(),
        "-D",
        "-",
        &url("tools/1.0.0/tool"),
    ]);
    assert!(ok, "{said}");
    assert!(
        said.to_lowercase()
            .contains(&format!("x-checksum-sha256: {}", sha256(&bytes))),
        "{said}"
    );
    assert_eq!(std::fs::read(&fetched).unwrap(), bytes);

    // Never twice; never with a wrong checksum; never by a viewer; never without a
    // token; never outside the registry.
    let (ok, said) = curl(&[
        "-H",
        &owner,
        "--upload-file",
        tool.to_str().unwrap(),
        &url("tools/1.0.0/tool"),
    ]);
    assert!(!ok);
    assert!(said.contains("never replaced"), "{said}");
    let (ok, said) = curl(&[
        "-H",
        &owner,
        "-H",
        &format!("X-Checksum-Sha256: {}", "0".repeat(64)),
        "--upload-file",
        tool.to_str().unwrap(),
        &url("tools/1.0.0/other"),
    ]);
    assert!(!ok);
    assert!(said.contains("it was sent with"), "{said}");
    let (ok, said) = curl(&[
        "-H",
        &format!("Authorization: Bearer {viewer}"),
        "--upload-file",
        tool.to_str().unwrap(),
        &url("tools/1.0.1/tool"),
    ]);
    assert!(!ok);
    assert!(said.contains("needs the `release` permission"), "{said}");
    let (ok, said) = curl(&[
        "--upload-file",
        tool.to_str().unwrap(),
        &url("tools/1.0.1/tool"),
    ]);
    assert!(!ok);
    assert!(said.contains("token of the server is needed"), "{said}");
    let (ok, said) = curl(&[
        "-H",
        &owner,
        "--path-as-is",
        "--upload-file",
        tool.to_str().unwrap(),
        &url("tools/1.0.1/..%2F..%2Fescape"),
    ]);
    assert!(!ok, "{said}");
    assert!(!root.join("data/registry/escape").exists());
    // Only the file put is there: neither the refused ones nor their parts.
    let mut left: Vec<String> = std::fs::read_dir(root.join("data/registry/generic/tools/1.0.0"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["tool"]);

    // The audit trail says who put what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=100", protocol::AUDIT))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |actor: &str, object: &str, status: u16| {
        trail.iter().any(|e| {
            e.action == "package.publish"
                && e.actor.starts_with(actor)
                && e.object.as_deref() == Some(object)
                && e.status == status
        })
    };
    assert!(
        seen("token:", "generic tools@1.0.0/tool", 201),
        "{trail:#?}"
    );
    assert!(
        seen("token:", "generic tools@1.0.0/tool", 409),
        "{trail:#?}"
    );
    assert!(
        seen("token:dashboard", "generic tools@1.0.1/tool", 403),
        "{trail:#?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn generic_files_outlive_their_server() {
    if !curl_here() {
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
    let owner = format!("Authorization: Bearer {OWNER}");
    let report = root.join("report.txt");
    let bytes = blob(&report, 4096, 3);
    let first = on_db();
    let (ok, said) = curl(&[
        "-H",
        &owner,
        "--upload-file",
        report.to_str().unwrap(),
        &format!("{first}/registry/generic/reports/2026.12.03/report.txt"),
    ]);
    assert!(ok, "{said}");

    let second = on_db();
    let fetched = root.join("fetched");
    let (ok, said) = curl(&[
        "-H",
        &owner,
        "-o",
        fetched.to_str().unwrap(),
        &format!("{second}/registry/generic/reports/2026.12.03/report.txt"),
    ]);
    assert!(ok, "{said}");
    assert_eq!(std::fs::read(&fetched).unwrap(), bytes);
    let (ok, said) = curl(&[
        "-H",
        &owner,
        "--upload-file",
        report.to_str().unwrap(),
        &format!("{second}/registry/generic/reports/2026.12.03/report.txt"),
    ]);
    assert!(!ok);
    assert!(said.contains("never replaced"), "{said}");
    let _ = std::fs::remove_dir_all(&root);
}
