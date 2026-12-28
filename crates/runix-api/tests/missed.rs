//! The pushes made while no server ran: known when it starts, and run once, whether their
//! webhook comes after all or not.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use runix_runner::protocol::AuditEntry;
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "missed-test-token-0123456789";
const SECRET: &str = "missed-hook-secret";

fn config(data: PathBuf) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(SECRET.to_owned()),
        data,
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

/// A server on the database at `url`: its address, and what stops it once dropped.
fn start(data: &Path, url: &str) -> (String, std::sync::mpsc::Sender<()>) {
    let (data, url) = (data.to_owned(), url.to_owned());
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let db = runix_db::Db::connect(&url).await.unwrap();
            let app = runix_api::open(config(data), db).await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            ready.send(listener.local_addr().unwrap()).unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
        });
        let _ = stopped.recv();
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    let address = started.recv_timeout(Duration::from_secs(60)).unwrap();
    (format!("http://{address}"), stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get<T: serde::de::DeserializeOwned>(server: &str, path: &str) -> T {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200, "{path}");
    r.body_mut().read_json().unwrap()
}

/// A push GitHub tells.
fn hook(server: &str, delivery: &str, repo: &Path, reference: &str, commit: &str) -> (u16, Value) {
    let body = serde_json::to_vec(&json!({
        "ref": reference, "before": "0".repeat(40), "after": commit, "deleted": false,
        "created": true,
        "repository": { "clone_url": repo.display().to_string(), "full_name": "acme/app", "default_branch": "main" },
        "commits": [{ "id": commit, "message": "change", "modified": ["src/one.txt"] }],
    }))
    .unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = (mac.finalize().into_bytes().iter())
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut r = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", "push")
        .header("X-GitHub-Delivery", delivery)
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .send(&body[..])
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_json().unwrap())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn commit(dir: &Path, file: &str, message: &str) -> String {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, message).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

const WORKFLOW: &str = r#"
pipeline:
  name: app
  trigger:
    push:
      branches: ['**']
      paths: ['src/**', '.runix/**']
    tag: true
  jobs:
    build:
      runner: linux
      steps:
        - run: make
"#;

/// The pipelines there are: the branch or the tag of each, and its commit.
fn pipelines(postgres: &runix_db::scratch::Postgres) -> Vec<(u64, String, String)> {
    let rows = postgres
        .psql("SELECT id, coalesce(branch, tag), revision FROM pipelines ORDER BY id")
        .unwrap();
    rows.lines()
        .map(|row| {
            let cells: Vec<&str> = row.split('|').collect();
            (cells[0].parse().unwrap(), cells[1].into(), cells[2].into())
        })
        .collect()
}

#[test]
fn a_push_made_while_no_server_ran_is_run_once() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let root = std::env::temp_dir().join(format!("runix-missed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (repo, data) = (root.join("repo"), root.join("data"));
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(repo.join(".runix/pipeline.yml"), WORKFLOW).unwrap();
    let first = commit(&repo, "src/one.txt", "one");
    for branch in ["docs", "still", "gone", "quiet"] {
        git(&repo, &["branch", branch]);
    }
    git(&repo, &["tag", "v1"]);

    // One webhook, for `main`: where the others are is known from the repository.
    let (server, running) = start(&data, &postgres.url);
    let (code, answer) = hook(&server, "d-1", &repo, "refs/heads/main", &first);
    assert_eq!(code, 201, "{answer}");
    let sql = |text: &str| postgres.psql(text).unwrap().trim().to_owned();
    let begun = Instant::now();
    while sql("SELECT count(*) FROM hooked WHERE known") != "1" {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(sql("SELECT count(*) FROM heads"), "6");
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // Pushed meanwhile: a change of the code, one the trigger does not want, one that asks
    // for no pipeline, a new branch, an annotated tag; a branch deleted.
    let second = commit(&repo, "src/two.txt", "two");
    git(&repo, &["checkout", "--quiet", "docs"]);
    commit(&repo, "README.md", "words");
    git(&repo, &["checkout", "--quiet", "quiet"]);
    commit(&repo, "src/three.txt", "three [skip ci]");
    git(&repo, &["checkout", "--quiet", "-b", "feature", "main"]);
    let new = commit(&repo, ".runix/more.txt", "more");
    git(&repo, &["branch", "--quiet", "-D", "gone"]);
    git(&repo, &["tag", "-a", "v2", "-m", "two", &second]);
    let tag = git(&repo, &["rev-parse", "v2"]);
    assert_ne!(tag, second);

    let (server, running) = start(&data, &postgres.url);
    // As many pipelines as pushes that wanted one, and what was seen of each other kept.
    let begun = Instant::now();
    while sql(&format!("SELECT count(*) FROM heads WHERE hash = '{tag}'")) != "1" {
        assert!(
            begun.elapsed() < Duration::from_secs(60),
            "{:?}",
            pipelines(&postgres)
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    let made = pipelines(&postgres);
    let on = |name: &str| made.iter().filter(|p| p.1 == name).collect::<Vec<_>>();
    assert_eq!(made.len(), 4, "{made:?}");
    assert_eq!(
        on("main").iter().map(|p| &p.2).collect::<Vec<_>>(),
        [&first, &second]
    );
    assert_eq!(on("feature")[0].2, new);
    // The tag runs at the commit it names, or at its object.
    assert!([&tag, &second].contains(&&on("v2")[0].2), "{made:?}");
    assert_eq!(
        sql("SELECT count(*) FROM heads WHERE reference = 'refs/heads/gone'"),
        "0"
    );
    let trail: Vec<AuditEntry> = get(&server, "/api/v1/audit");
    let said = trail.iter().filter(|e| e.actor == "missed push").count();
    assert_eq!(said, 5, "{trail:?}");

    // Their webhooks come after all: these pipelines, not others.
    for (reference, commit, name) in [
        ("refs/heads/main", &second, "main"),
        ("refs/heads/feature", &new, "feature"),
        ("refs/tags/v2", &tag, "v2"),
    ] {
        let (code, answer) = hook(&server, &format!("late-{name}"), &repo, reference, commit);
        assert_eq!(code, 200, "{answer}");
        assert_eq!(answer["pipeline"], on(name).last().unwrap().0, "{answer}");
    }

    // Stopped again. A pipeline whose push the server did not have the time to note; one
    // whose webhook tells no longer; nothing else moved: nothing more is run.
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));
    sql(&format!(
        "UPDATE heads SET hash = '{first}' WHERE reference = 'refs/heads/main';
         UPDATE pipelines SET asked_by = '(github)' WHERE revision = '{second}'"
    ));
    let (_server, running) = start(&data, &postgres.url);
    let noted = "SELECT hash FROM heads WHERE reference = 'refs/heads/main'";
    let begun = Instant::now();
    while sql(noted) != second {
        assert!(begun.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(pipelines(&postgres), made);
    drop(running);
    let _ = std::fs::remove_dir_all(&root);
}
