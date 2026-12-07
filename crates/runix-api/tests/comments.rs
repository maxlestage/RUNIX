//! The comment of a pull request's pipeline: written when it ends, replaced when the
//! pull request is updated, with the jobs, the failed tests and the scans.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, patch};
use hmac::{Hmac, KeyInit, Mac};
use runix_runner::protocol::{self, PipelineView};
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "comments-test-token-0123456789";
const HOOK: &str = "comments-webhook-secret-1";

type Comments = Arc<Mutex<Vec<(u64, String)>>>;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-comments-{name}-{}", std::process::id()));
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

/// The forge: the comments of pull request 1, and statuses ignored.
fn forge() -> (String, Comments) {
    let comments: Comments = Arc::default();
    let app =
        axum::Router::new()
            .route(
                "/repos/acme/app/issues/1/comments",
                get(|State(c): State<Comments>| async move {
                    let list: Vec<Value> = c
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(id, body)| json!({ "id": id, "body": body }))
                        .collect();
                    Json(Value::Array(list))
                })
                .post(
                    |State(c): State<Comments>, Json(body): Json<Value>| async move {
                        let mut c = c.lock().unwrap();
                        let id = 100 + c.len() as u64;
                        c.push((id, body["body"].as_str().unwrap().to_owned()));
                        (axum::http::StatusCode::CREATED, Json(json!({ "id": id })))
                    },
                ),
            )
            .route(
                "/repos/acme/app/issues/comments/{id}",
                patch(
                    |State(c): State<Comments>,
                     UrlPath(id): UrlPath<u64>,
                     Json(body): Json<Value>| async move {
                        let mut c = c.lock().unwrap();
                        let found = c.iter_mut().find(|(i, _)| *i == id).unwrap();
                        found.1 = body["body"].as_str().unwrap().to_owned();
                        Json(json!({ "id": id }))
                    },
                ),
            )
            .with_state(comments.clone());
    (serve(app), comments)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn pull_request(server: &str, forge: &str, repo: &Path, action: &str, sha: &str) -> u64 {
    let body = serde_json::to_vec(&json!({
        "action": action,
        "number": 1,
        "pull_request": {
            "number": 1,
            "comments_url": format!("{forge}/repos/acme/app/issues/1/comments"),
            "head": { "ref": "feature", "sha": sha, "repo": {
                "clone_url": repo.display().to_string(), "full_name": "acme/app" } },
            "base": { "ref": "main", "sha": "0", "repo": {
                "clone_url": repo.display().to_string(), "full_name": "acme/app" } },
        },
        "repository": { "clone_url": repo.display().to_string(), "full_name": "acme/app" },
    }))
    .unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(HOOK.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut r = ureq::post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", "pull_request")
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    r.body_mut().read_json::<Value>().unwrap()["pipeline"]
        .as_u64()
        .unwrap()
}

const REPORT: &str = r#"<testsuite name="app"><testcase classname="app" name="login" time="0.1"/><testcase classname="app" name="logout" time="0.2"><failure message="expected 200, got 500"/></testcase></testsuite>"#;
const GREEN: &str = r#"<testsuite name="app"><testcase classname="app" name="login" time="0.1"/><testcase classname="app" name="logout" time="0.2"/></testsuite>"#;

#[test]
fn a_pull_request_keeps_one_comment_with_its_last_result() {
    let (forge, comments) = forge();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(HOOK.into()),
        data: temp("data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge {
            token: Some("forge-token-for-comments".into()),
            public_url: Some("https://ci.example.org".into()),
        },
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let server = serve(runix_api::router(config));
    let repo = temp("repo");
    let os = std::env::consts::OS;
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    test:\n      runner: {os}\n      steps:\n        - checkout\n        - run: test -f ok\n        - tests: report.xml\n        - coverage: lcov.info\n"
        ),
    )
    .unwrap();
    std::fs::write(repo.join("report.xml"), REPORT).unwrap();
    // As cargo-llvm-cov writes it.
    std::fs::write(
        repo.join("lcov.info"),
        "SF:src/lib.rs\nDA:1,1\nDA:2,1\nDA:3,0\nLF:3\nLH:2\nend_of_record\nSF:src/main.rs\nDA:1,3\nDA:2,1\nend_of_record\n",
    )
    .unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=feature"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "red"]);
    let red = git(&repo, &["rev-parse", "HEAD"]);

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let wait_for = |what: &str| {
        let started = Instant::now();
        loop {
            {
                let c = comments.lock().unwrap();
                if c.len() == 1 && c[0].1.contains(what) {
                    return c[0].1.clone();
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{what}: {:?}",
                comments.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let first = pull_request(&server, &forge, &repo, "opened", &red);
    let body = wait_for("failed");
    assert!(body.starts_with("<!-- runix:app -->"), "{body}");
    assert!(
        body.contains(&format!(
            "[pipeline #{first}](https://ci.example.org/pipelines/{first})"
        )),
        "{body}"
    );
    assert!(
        body.contains(
            "| test | failed at step 2 (exit code 1) | 1 passed, 1 failed | 80.0 % (4/5 lines) |"
        ),
        "{body}"
    );
    assert!(
        body.contains("- `app::logout` (test) — expected 200, got 500"),
        "{body}"
    );
    assert!(body.contains("**Scans**: no credential found"), "{body}");

    // Updated: the same comment, replaced.
    std::fs::write(repo.join("report.xml"), GREEN).unwrap();
    std::fs::write(repo.join("ok"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "green"]);
    let green = git(&repo, &["rev-parse", "HEAD"]);
    let second = pull_request(&server, &forge, &repo, "synchronize", &green);
    let body = wait_for(&format!("pipeline #{second}"));
    assert!(body.contains("· passed"), "{body}");
    assert!(
        body.contains("| test | passed | 2 passed | 80.0 % (4/5 lines) |"),
        "{body}"
    );
    assert!(!body.contains("Failed tests"), "{body}");
    assert_eq!(comments.lock().unwrap().len(), 1);
    let v: PipelineView = ureq::get(format!("{server}{}", protocol::pipeline(second)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(v.pull_request, Some(1));
    let coverage = v.jobs[0].coverage.as_ref().expect("its coverage");
    assert_eq!(
        (coverage.covered, coverage.lines, coverage.files.len()),
        (4, 5, 2)
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
