//! Notifications: what each channel gets, by event and by branch, in its format.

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

const TOKEN: &str = "notify-test-token-0123456789";

type Got = Arc<Mutex<Vec<(String, Value)>>>;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-notify-{name}-{}", std::process::id()));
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

#[test]
fn each_channel_gets_what_it_asked_for_in_its_format() {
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
    let channels = runix_notifications::parse(&format!(
        "channels:\n  - kind: slack\n    url: {receiver}/slack\n    branches: [main]\n  - kind: discord\n    url: {receiver}/discord\n    events: [passed]\n  - kind: webhook\n    url: {receiver}/hook\n    events: [failed, passed, approval]\n"
    ))
    .unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(&format!("data-{}", {
            // A folder for each server: the tests run beside each other.
            static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        })),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge {
            token: None,
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
        },
        oidc: None,
        github: None,
        bucket: None,
        notify: runix_notifications::Settings {
            channels,
            ..runix_notifications::Settings::default()
        },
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
    let submit = |branch: &str, jobs: &str| -> u64 {
        ureq::post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!("pipeline:\n  name: app\n  jobs:\n{jobs}"),
                source: source.clone(),
                branch: Some(branch.into()),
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
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    // Each channel goes at its own pace: what they get between two waits is put in the
    // order of the file.
    let mut seen = Vec::new();
    let mut wait = |count: usize| -> Vec<(String, Value)> {
        let started = Instant::now();
        loop {
            {
                let g = got.lock().unwrap();
                if g.len() >= count {
                    let mut more = g[seen.len()..].to_vec();
                    more.sort_by_key(|(c, _)| {
                        ["slack", "discord", "hook"].iter().position(|k| k == c)
                    });
                    seen.extend(more);
                    return seen.clone();
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{:?}",
                got.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    // A failure on main: Slack and the webhook; Discord only takes successes.
    let failed = submit(
        "main",
        &format!("    test:\n      runner: {os}\n      steps:\n        - run: exit 2\n"),
    );
    let g = wait(2);
    let channels: Vec<&str> = g.iter().map(|(c, _)| c.as_str()).collect();
    assert_eq!(channels, ["slack", "hook"], "{g:?}");
    let slack = g[0].1["text"].as_str().unwrap();
    assert!(
        slack.starts_with(&format!(
            "*app #{failed} failed*\ntest: failed at step 1 (exit code 2)"
        )),
        "{slack}"
    );
    assert!(
        slack.contains(&format!(
            "<https://ci.example.org/pipelines/{failed}|Open in RUNIX>"
        )),
        "{slack}"
    );
    assert_eq!(g[1].1["event"], "failed");
    assert_eq!(g[1].1["branch"], "main");

    // A success: Discord and the webhook.
    let passed = submit(
        "main",
        &format!("    build:\n      runner: {os}\n      steps:\n        - run: echo ok\n"),
    );
    let g = wait(4);
    let channels: Vec<&str> = g[2..].iter().map(|(c, _)| c.as_str()).collect();
    assert_eq!(channels, ["discord", "hook"], "{g:?}");
    assert!(
        g[2].1["content"]
            .as_str()
            .unwrap()
            .starts_with(&format!("**app #{passed} passed**"))
    );

    // A job that waits for an approval: Slack and the webhook, once.
    let waiting = submit(
        "main",
        &format!(
            "    deploy:\n      runner: {os}\n      manual: true\n      steps:\n        - run: echo deploy\n"
        ),
    );
    let g = wait(6);
    let channels: Vec<&str> = g[4..].iter().map(|(c, _)| c.as_str()).collect();
    assert_eq!(channels, ["slack", "hook"], "{g:?}");
    assert_eq!(g[5].1["event"], "approval");
    assert_eq!(
        g[5].1["title"],
        format!("app #{waiting}: deploy waits for an approval")
    );

    // A failure on another branch: not for Slack (main only).
    submit(
        "feature/x",
        &format!("    test:\n      runner: {os}\n      steps:\n        - run: exit 1\n"),
    );
    let g = wait(7);
    assert_eq!(g[6].0, "hook", "{g:?}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        got.lock().unwrap().len(),
        7,
        "each event once: {:?}",
        got.lock().unwrap()
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

#[test]
fn a_runner_that_goes_offline_and_comes_back_is_told() {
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
    // One channel with the default events (runner among them), one without them.
    let channels = runix_notifications::parse(&format!(
        "channels:\n  - kind: webhook\n    url: {receiver}/hook\n  - kind: webhook\n    url: {receiver}/failures\n    events: [failed]\n"
    ))
    .unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_millis(500),
        webhook_secret: None,
        data: temp("runner-data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge {
            token: None,
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
        },
        oidc: None,
        github: None,
        bucket: None,
        notify: runix_notifications::Settings {
            channels,
            ..runix_notifications::Settings::default()
        },
    };
    let server = serve(runix_api::router(config));
    let mut agent = runix_runner::Client::new(&server);
    agent
        .register(&protocol::Register {
            token: TOKEN.into(),
            name: "mac mini".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: runix_runner_agent::detect(&temp("runner-work")),
            secret: None,
        })
        .unwrap();
    // Heard from for over a second, then silent for longer than the server waits.
    for _ in 0..6 {
        assert!(agent.next().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_millis(800));
    let look = || {
        ureq::get(format!("{server}{}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
    };
    let wait = |count: usize| -> Vec<Value> {
        let started = Instant::now();
        loop {
            let hook: Vec<Value> = got
                .lock()
                .unwrap()
                .iter()
                .filter(|(c, _)| c == "hook")
                .map(|(_, b)| b.clone())
                .collect();
            if hook.len() >= count || started.elapsed() > Duration::from_secs(10) {
                return hook;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    // The server sees it is gone: told once.
    look();
    look();
    let hook = wait(1);
    assert_eq!(hook.len(), 1, "{hook:?}");
    assert_eq!(hook[0]["event"], "runner");
    assert_eq!(hook[0]["title"], "the runner mac mini is offline");
    let text = hook[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("not heard from since 20") && text.ends_with(" after 1 s online"),
        "{text}"
    );
    assert_eq!(hook[0]["link"], "https://ci.example.org/agents/mac%20mini");

    // It asks for a job again: back online, told once.
    assert!(agent.next().unwrap().is_none());
    look();
    let hook = wait(2);
    assert_eq!(hook.len(), 2, "{hook:?}");
    assert_eq!(hook[1]["title"], "the runner mac mini is back online");
    let text = hook[1]["text"].as_str().unwrap();
    assert!(
        text.starts_with("after ") && text.ends_with(" s offline"),
        "{text}"
    );
    look();
    std::thread::sleep(Duration::from_millis(300));
    // Nothing new: nothing more told.
    assert_eq!(got.lock().unwrap().len(), 2);
    // The channel of failures only got nothing of it.
    assert!(got.lock().unwrap().iter().all(|(c, _)| c == "hook"));
}

/// A receiver that is down at first, one that never answers, and one that refuses.
#[test]
fn a_webhook_of_ones_own_is_signed_and_sent_again_until_it_is_taken() {
    use axum::body::Bytes;
    use axum::http::{HeaderMap, StatusCode};
    use base64::Engine;
    use hmac::{KeyInit, Mac};
    type Tries = Arc<Mutex<Vec<(String, HeaderMap, Bytes)>>>;
    let got: Tries = Arc::default();
    let receiver = serve(
        axum::Router::new()
            .route(
                "/{channel}",
                post(
                    |State(got): State<Tries>,
                     UrlPath(channel): UrlPath<String>,
                     headers: HeaderMap,
                     body: Bytes| async move {
                        let tries = {
                            let mut got = got.lock().unwrap();
                            got.push((channel.clone(), headers, body));
                            got.iter().filter(|(c, ..)| *c == channel).count()
                        };
                        match channel.as_str() {
                            "hangs" => {
                                tokio::time::sleep(Duration::from_secs(60)).await;
                                StatusCode::OK
                            }
                            "refuses" => StatusCode::FORBIDDEN,
                            _ if tries < 3 => StatusCode::SERVICE_UNAVAILABLE,
                            _ => StatusCode::NO_CONTENT,
                        }
                    },
                ),
            )
            .with_state(got.clone()),
    );
    let secret = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
    let notify = runix_notifications::settings(&format!(
        "channels:\n  - kind: webhook\n    url: {receiver}/hangs\n  - kind: webhook\n    url: {receiver}/refuses\n  - kind: webhook\n    url: {receiver}/tickets\n    headers: {{ X-Team: infra }}\n    secret: {secret}\n    body:\n      fields:\n        summary: \"CI: {{{{title}}}}\"\n        branch: \"{{{{branch}}}}\"\n        labels: [ci]\n  - kind: webhook\n    url: {receiver}/plain\n    body: \"{{{{title}}}}: {{{{event}}}}\"\n"
    ))
    .unwrap();
    let server = serve(runix_api::router(runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("own-data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify,
    }));
    ureq::post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "name: app\njobs:\n  deploy:\n    runner: linux\n    manual: true\n    steps: [{ run: 'true' }]\n".into(),
            source: Source {
                repository: "https://example.org/acme/app.git".into(),
                revision: "abc123".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    let tries = |channel: &str| -> Vec<(HeaderMap, Bytes)> {
        let got = got.lock().unwrap();
        got.iter()
            .filter(|(c, ..)| c == channel)
            .map(|(_, h, b)| (h.clone(), b.clone()))
            .collect()
    };
    // Taken at the third try, though the first channel still answers nothing.
    let started = Instant::now();
    while tries("tickets").len() < 3 || tries("plain").len() < 3 {
        assert!(
            started.elapsed() < Duration::from_secs(12),
            "{:?}",
            tries("tickets")
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let tickets = tries("tickets");
    let key = base64::engine::general_purpose::STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap())
        .unwrap();
    for (headers, body) in &tickets {
        let of = |name: &str| headers[name].to_str().unwrap().to_owned();
        assert_eq!(
            serde_json::from_slice::<Value>(body).unwrap(),
            serde_json::json!({ "fields": {
                "summary": "CI: app #1: deploy waits for an approval",
                "branch": "main",
                "labels": ["ci"],
            } })
        );
        assert_eq!(of("content-type"), "application/json");
        assert_eq!(of("x-team"), "infra");
        // The same id at each try, and a signature that holds.
        assert_eq!(
            of("webhook-id"),
            tickets[0].0["webhook-id"].to_str().unwrap()
        );
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(&key).unwrap();
        mac.update(format!("{}.{}.", of("webhook-id"), of("webhook-timestamp")).as_bytes());
        mac.update(body);
        let signed = base64::engine::general_purpose::STANDARD
            .decode(of("webhook-signature").strip_prefix("v1,").unwrap())
            .unwrap();
        mac.verify_slice(&signed).unwrap();
    }
    let (headers, body) = &tries("plain")[2];
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(body, "app #1: deploy waits for an approval: approval");
    assert!(headers.get("webhook-signature").is_none());
    // Refused: not sent again. Each channel is counted.
    let metrics = || {
        ureq::get(format!("{server}/metrics"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap()
    };
    let started = Instant::now();
    loop {
        let text = metrics();
        let all = [
            "runix_notifications_total{channel=\"2\",kind=\"webhook\",result=\"lost\"} 1",
            "runix_notifications_total{channel=\"2\",kind=\"webhook\",result=\"again\"} 0",
            "runix_notifications_total{channel=\"3\",kind=\"webhook\",result=\"sent\"} 1",
            "runix_notifications_total{channel=\"3\",kind=\"webhook\",result=\"again\"} 2",
            "runix_notifications_waiting{channel=\"1\",kind=\"webhook\"} 1",
            "runix_notifications_waiting{channel=\"3\",kind=\"webhook\"} 0",
        ];
        if all.iter().all(|line| text.contains(line)) {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{text}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(tries("refuses").len(), 1);
}
