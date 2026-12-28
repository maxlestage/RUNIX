//! A digest instead of each event, and a slow job said once.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::routing::post;
use runix_runner::protocol::{self, Source, Submit, Submitted};
use serde_json::Value;

const TOKEN: &str = "digest-test-token-0123456789";

type Got = Arc<Mutex<Vec<(String, Value)>>>;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-digest-{name}-{}", std::process::id()));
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

/// `N pipelines: P passed, F failed, C cancelled`: the numbers.
fn counts(text: &str) -> (usize, usize, usize) {
    let first = text.lines().next().unwrap();
    let n = |word: &str| -> usize {
        first
            .split(", ")
            .chain(first.split(": "))
            .find_map(|part| {
                part.strip_suffix(word)?
                    .split_whitespace()
                    .last()?
                    .parse()
                    .ok()
            })
            .unwrap_or(0)
    };
    (n(" passed"), n(" failed"), n(" cancelled"))
}

#[test]
fn a_digest_sums_up_and_a_slow_job_is_said() {
    let got: Got = Arc::default();
    let receiver = serve(
        axum::Router::new()
            .route(
                "/{channel}",
                post(
                    |State(got): State<Got>,
                     UrlPath(channel): UrlPath<String>,
                     Json(body): Json<Value>| async move {
                        got.lock().unwrap().push((channel, body));
                        "ok"
                    },
                ),
            )
            .with_state(got.clone()),
    );
    let mut settings = runix_notifications::settings(&format!(
        "slow_after: 3s\nchannels:\n  - kind: webhook\n    url: {receiver}/events\n    events: [slow, failed]\n  - kind: webhook\n    url: {receiver}/digest\n    digest: daily\n"
    ))
    .unwrap();
    // A day, made three seconds.
    settings.digest_period = Some(Duration::from_secs(3));
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: settings,
        oidc: None,
        github: None,
        bucket: None,
    };
    let server = serve(runix_api::router(config));
    let repo = temp("repo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;
    let submit = |step: &str| -> u64 {
        ureq::post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "pipeline:\n  name: app\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: {step}\n"
                ),
                source: source.clone(),
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json::<Submitted>()
            .unwrap()
            .pipeline
    };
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
    submit("echo ok");
    let failed = submit("exit 1");
    let slow = submit("sleep 6");

    // The digests, until they have counted the three pipelines.
    let started = Instant::now();
    let (digests, events) = loop {
        let all = got.lock().unwrap().clone();
        let digests: Vec<Value> = all
            .iter()
            .filter(|(c, _)| c == "digest")
            .map(|(_, b)| b.clone())
            .collect();
        let total: (usize, usize, usize) = digests.iter().fold((0, 0, 0), |t, d| {
            let c = counts(d["text"].as_str().unwrap());
            (t.0 + c.0, t.1 + c.1, t.2 + c.2)
        });
        if total.0 + total.1 + total.2 >= 3 {
            assert_eq!(total, (2, 1, 0), "{digests:?}");
            break (
                digests,
                all.into_iter()
                    .filter(|(c, _)| c == "events")
                    .map(|(_, b)| b)
                    .collect::<Vec<_>>(),
            );
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{all:?}");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(
        digests
            .iter()
            .all(|d| d["event"] == "digest" && d["title"] == "RUNIX daily digest")
    );
    assert!(
        digests.iter().any(|d| d["text"]
            .as_str()
            .unwrap()
            .contains(&format!("failed: #{failed} app (main)"))),
        "{digests:?}"
    );
    // The events channel: the failure, and the slow job, once; never a digest.
    assert!(events.iter().any(|e| e["event"] == "failed"), "{events:?}");
    let slows: Vec<&Value> = events.iter().filter(|e| e["event"] == "slow").collect();
    assert_eq!(slows.len(), 1, "{events:?}");
    assert_eq!(slows[0]["title"], format!("app #{slow}: build is slow"));
    assert!(!events.iter().any(|e| e["event"] == "digest"));

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
