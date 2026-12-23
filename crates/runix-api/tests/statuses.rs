//! Status checks: a pipeline started by a push reports pending, then its result, on
//! its commit at the forge (here a stand-in that records what it is sent).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;
use axum::routing::post;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "statuses-test-token-0123456789";
const HOOK: &str = "statuses-webhook-secret-01";
const FORGE_TOKEN: &str = "forge-token-for-statuses";

type Received = Arc<Mutex<Vec<(String, String, Value)>>>;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-statuses-{name}-{}", std::process::id()));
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

/// The forge: what it receives on `/repos/acme/app/statuses/{sha}`, once it took it: it is
/// down for the first two requests.
fn forge() -> (String, Received) {
    let received: Received = Arc::default();
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = axum::Router::new()
        .route(
            "/repos/acme/app/statuses/{sha}",
            post(
                |State(received): State<Received>,
                 UrlPath(sha): UrlPath<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    if asked.fetch_add(1, Ordering::Relaxed) < 2 {
                        return (axum::http::StatusCode::BAD_GATEWAY, Json(json!({})));
                    }
                    let auth = headers["authorization"].to_str().unwrap().to_owned();
                    received.lock().unwrap().push((sha, auth, body));
                    (axum::http::StatusCode::CREATED, Json(json!({})))
                },
            ),
        )
        .with_state(received.clone());
    (serve(app), received)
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

fn push(server: &str, forge: &str, repo: &Path, sha: &str) -> u64 {
    let body = serde_json::to_vec(&json!({
        "ref": "refs/heads/main",
        "before": "0000000000000000000000000000000000000000",
        "after": sha,
        "repository": {
            "clone_url": repo.display().to_string(),
            "full_name": "acme/app",
            "statuses_url": format!("{forge}/repos/acme/app/statuses/{{sha}}"),
        },
        "commits": [],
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
        .header("X-GitHub-Event", "push")
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    r.body_mut().read_json::<Value>().unwrap()["pipeline"]
        .as_u64()
        .unwrap()
}

#[test]
fn a_pipeline_reports_its_state_on_its_commit() {
    let (forge, received) = forge();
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
            token: Some(FORGE_TOKEN.into()),
            public_url: Some("https://ci.example.org/".into()),
            builder_id: None,
        },
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let server = serve(runix_api::router(config));

    let repo = temp("repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    let workflow = |step: &str| {
        format!(
            "pipeline:\n  name: app\n  trigger:\n    push:\n      branches: [main]\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: {step}\n"
        )
    };
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(repo.join(".runix/pipeline.yml"), workflow("sleep 0.5")).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "good"]);
    let good = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join(".runix/pipeline.yml"), workflow("exit 3")).unwrap();
    git(&repo, &["commit", "--quiet", "-am", "bad"]);
    let bad = git(&repo, &["rev-parse", "HEAD"]);

    let first = push(&server, &forge, &repo, &good);
    let second = push(&server, &forge, &repo, &bad);
    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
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
    // Each commit: pending, then its result.
    let started = Instant::now();
    while received.lock().unwrap().len() < 4 {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{:?}",
            received.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let received = received.lock().unwrap().clone();
    let of = |sha: &str| -> Vec<Value> {
        received
            .iter()
            .filter(|(s, _, _)| s == sha)
            .map(|(_, auth, body)| {
                assert_eq!(auth, &format!("Bearer {FORGE_TOKEN}"));
                body.clone()
            })
            .collect()
    };
    let states = |list: &[Value]| -> Vec<String> {
        list.iter()
            .map(|b| b["state"].as_str().unwrap().to_owned())
            .collect()
    };
    let good_statuses = of(&good);
    assert_eq!(
        states(&good_statuses),
        ["pending", "success"],
        "{good_statuses:?}"
    );
    let done = &good_statuses[1];
    assert_eq!(done["context"], "runix/app");
    assert_eq!(done["description"], format!("RUNIX #{first} passed"));
    assert_eq!(
        done["target_url"],
        format!("https://ci.example.org/pipelines/{first}")
    );
    let bad_statuses = of(&bad);
    assert_eq!(
        states(&bad_statuses),
        ["pending", "failure"],
        "{bad_statuses:?}"
    );
    assert_eq!(
        bad_statuses[1]["description"],
        format!("RUNIX #{second} failed: build")
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
