//! `runix cache list` and `runix cache delete`, the binary, against a real server that
//! holds the folders jobs kept: listed and forgotten by repository, branch and job, a
//! token limited to other projects seeing none of them, and a reader refused.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

const TOKEN: &str = "caches-test-token-0123456789";
const ACME: &str = "https://github.com/acme/app.git";
const OTHER: &str = "https://github.com/other/tool.git";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-caches-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An archive of folders as the server writes it down in `folders.json`, the list of its
/// pieces in its store.
fn entry(
    store: &runix_artifacts::Store,
    repository: &str,
    branch: &str,
    job: &str,
    key: &str,
    size: u64,
    used: u64,
) -> Value {
    let piece = runix_artifacts::sha256_of_bytes(key.as_bytes());
    let list = json!([{ "name": key, "sha256": piece, "size": size }]).to_string();
    let sha256 = runix_artifacts::sha256_of_bytes(list.as_bytes());
    store.put(&sha256, list.as_bytes()).unwrap();
    json!({
        "repository": repository,
        "platform": "linux-x86_64",
        "job": job,
        "branch": branch,
        "archive": {
            "key": key,
            "files": { "Cargo.lock": "absent" },
            "directories": ["target"],
            "sha256": sha256,
            "size": size,
            "machine": "build-1",
        },
        "at": used,
        "used": used,
        "pieced": true,
    })
}

fn server() -> String {
    let data = temp("data");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let store = runix_artifacts::Store::new(data.join("artifacts"));
    let kept = json!([
        entry(
            &store,
            ACME,
            "main",
            "build",
            "1111111111111111",
            41_200_000,
            now - 60_000
        ),
        entry(
            &store,
            ACME,
            "main",
            "test",
            "2222222222222222",
            3_000,
            now - 120_000
        ),
        entry(
            &store,
            ACME,
            "feature",
            "build",
            "3333333333333333",
            40_000_000,
            now - 7_200_000
        ),
        entry(
            &store,
            OTHER,
            "main",
            "build",
            "4444444444444444",
            512,
            now - 3_000
        ),
    ]);
    std::fs::write(
        data.join("folders.json"),
        serde_json::to_vec_pretty(&kept).unwrap(),
    )
    .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify: Default::default(),
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, runix_api::router(config)).await
            })
    });
    address
}

/// `runix cache ARGS…` with `token`: whether it passed, and what it said.
fn runix(token: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .arg("cache")
        .args(args)
        .env("RUNIX_TOKEN", token)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

/// A named token of `role`, limited to `projects` (every project when empty).
fn token(server: &str, name: &str, role: &str, projects: &[&str]) -> String {
    let mut r = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent()
        .post(format!("{server}{}", runix_runner::protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(json!({ "name": name, "role": role, "projects": projects }))
        .unwrap();
    let body: Value = r.body_mut().read_json().unwrap();
    assert_eq!(r.status().as_u16(), 201, "{body}");
    body["token"].as_str().unwrap().to_owned()
}

#[test]
fn the_folders_a_server_holds_are_listed_and_forgotten() {
    let server = server();

    // Every archive, by repository, branch and job, the most recently used first.
    let (ok, out) = runix(TOKEN, &["list", "--server", &server]);
    assert!(ok, "{out}");
    assert!(out.contains("4 archives · 81.2 MB"), "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines[1].starts_with("repository") && lines[1].contains("kept by  used"),
        "{out}"
    );
    let acme_feature = lines.iter().position(|l| l.contains("3333333333333333"));
    let acme_main = lines.iter().position(|l| l.contains("1111111111111111"));
    assert!(acme_feature < acme_main, "{out}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("feature") && l.contains("40.0 MB") && l.contains("2 h ago")),
        "{out}"
    );
    assert!(out.contains("build-1"), "{out}");

    // Narrowed, and as JSON.
    let (ok, out) = runix(
        TOKEN,
        &["list", "--server", &server, "--branch", "main", "--json"],
    );
    assert!(ok, "{out}");
    let main: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(main.len(), 3, "{out}");
    let (ok, out) = runix(
        TOKEN,
        &[
            "list",
            "--server",
            &server,
            "--repository",
            ACME,
            "--job",
            "test",
        ],
    );
    assert!(ok, "{out}");
    assert!(out.contains("1 archive · 3.0 kB"), "{out}");

    // A token limited to another project sees none of them, and forgets none.
    let stranger = token(&server, "stranger", "developer", &["third/*"]);
    let (ok, out) = runix(&stranger, &["list", "--server", &server]);
    assert!(ok, "{out}");
    assert!(out.contains("no folders kept"), "{out}");
    let (ok, out) = runix(
        &stranger,
        &["delete", "--server", &server, "--repository", ACME],
    );
    assert!(!ok, "{out}");
    assert!(out.contains("refused (403)"), "{out}");
    // Limited to `acme`: its archives only.
    let acme = token(&server, "acme-ci", "developer", &["acme/*"]);
    let (_, out) = runix(&acme, &["list", "--server", &server, "--json"]);
    let seen: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(seen.len(), 3, "{out}");
    assert!(seen.iter().all(|c| c["repository"] == ACME), "{out}");

    // A reader may list them, not forget them: it needs the `run` permission.
    let reader = token(&server, "dashboard", "viewer", &[]);
    let (ok, out) = runix(
        &reader,
        &["delete", "--server", &server, "--repository", ACME],
    );
    assert!(!ok, "{out}");
    assert!(out.contains("it needs the `run` permission"), "{out}");

    // Those of a branch, forgotten; then the rest of the repository.
    let (ok, out) = runix(
        &acme,
        &[
            "delete",
            "--server",
            &server,
            "--repository",
            ACME,
            "--branch",
            "feature",
        ],
    );
    assert!(ok, "{out}");
    assert!(
        out.contains(
            "✓ 1 archive forgotten (40.0 MB): the next run of their jobs starts without them"
        ),
        "{out}"
    );
    assert!(out.contains("3333333333333333"), "{out}");
    let (ok, out) = runix(
        TOKEN,
        &["delete", "--server", &server, "--repository", ACME],
    );
    assert!(ok, "{out}");
    assert!(out.contains("✓ 2 archives forgotten (41.2 MB)"), "{out}");
    let (ok, out) = runix(
        TOKEN,
        &["delete", "--server", &server, "--repository", ACME],
    );
    assert!(ok, "{out}");
    assert!(out.contains("nothing to forget"), "{out}");
    // The other repository keeps its own.
    let (_, out) = runix(TOKEN, &["list", "--server", &server]);
    assert!(out.contains("1 archive · 512 B"), "{out}");
    assert!(out.contains("4444444444444444"), "{out}");
}
