//! The end of a pipeline reaches the forge and the channels whatever happens: the binary,
//! on PostgreSQL, killed (SIGKILL) while they are down, tells them once it runs again, and
//! once only. A weekly digest keeps its day.

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};

const TOKEN: &str = "untold-test-token-0123456789";
const HOOK: &str = "untold-webhook-secret-01";

/// Killed when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Removed when dropped, whether the test passed or not.
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the forge holds.
#[derive(Clone, Default)]
struct Forge {
    down: Arc<AtomicBool>,
    /// The requests it answered with a 503.
    refused: Arc<AtomicUsize>,
    statuses: Arc<Mutex<Vec<Value>>>,
    /// The comments written, one after the other: a comment changed is there again.
    comments: Arc<Mutex<Vec<String>>>,
    /// What the channel got: its `webhook-id` and its title.
    told: Arc<Mutex<Vec<(String, String)>>>,
    /// The ids of what the channel was sent while it was down.
    missed: Arc<Mutex<Vec<String>>>,
}

fn id(headers: &axum::http::HeaderMap) -> Option<String> {
    Some(headers.get("webhook-id")?.to_str().ok()?.to_owned())
}

async fn may_be_down(State(forge): State<Forge>, request: Request, next: Next) -> Response {
    if forge.down.load(Ordering::SeqCst) {
        match id(request.headers()) {
            Some(id) => forge.missed.lock().unwrap().push(id),
            None => _ = forge.refused.fetch_add(1, Ordering::SeqCst),
        }
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    next.run(request).await
}

fn forge() -> (String, Forge) {
    let forge = Forge::default();
    let keep = |comments: &Mutex<Vec<String>>, body: &Value| {
        let text = body["body"].as_str().unwrap().to_owned();
        comments.lock().unwrap().push(text);
        (StatusCode::CREATED, Json(json!({ "id": 100 })))
    };
    let app = axum::Router::new()
        .route(
            "/repos/acme/app/statuses/{sha}",
            post(
                |State(f): State<Forge>, Json(body): Json<Value>| async move {
                    f.statuses.lock().unwrap().push(body);
                    StatusCode::CREATED
                },
            ),
        )
        .route(
            "/repos/acme/app/issues/1/comments",
            get(|State(f): State<Forge>| async move {
                let last = f.comments.lock().unwrap().last().cloned();
                let list = last.map(|body| json!({ "id": 100, "body": body }));
                Json(Value::Array(list.into_iter().collect()))
            })
            .post(
                move |State(f): State<Forge>, Json(body): Json<Value>| async move {
                    keep(&f.comments, &body)
                },
            ),
        )
        .route(
            "/repos/acme/app/issues/comments/100",
            axum::routing::patch(
                move |State(f): State<Forge>, Json(body): Json<Value>| async move {
                    keep(&f.comments, &body)
                },
            ),
        )
        .route(
            "/channel",
            post(
                |State(f): State<Forge>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    let title = body["title"].as_str().unwrap().to_owned();
                    f.told.lock().unwrap().push((id(&headers).unwrap(), title));
                },
            ),
        )
        .layer(from_fn_with_state(forge.clone(), may_be_down))
        .with_state(forge.clone());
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
    (address, forge)
}

/// The server on `listen`, on the database, answering.
fn serve(listen: &str, database: &str, dir: &Path) -> Child {
    let server = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["server", "--listen", listen, "--data"])
            .arg(dir.join("data"))
            .arg("--notify")
            .arg(dir.join("notify.yml"))
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_DATABASE_URL", database)
            .env("RUNIX_WEBHOOK_SECRET", HOOK)
            .env("RUNIX_FORGE_TOKEN", "the-token-of-the-forge")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    until("the server never answered", || {
        ureq::get(format!("http://{listen}/health"))
            .call()
            .is_ok()
            .then_some(())
    });
    server
}

/// Waits until `what` gives something.
fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(50));
    }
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

#[test]
fn who_is_down_when_the_server_is_killed_is_told_later_and_once() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let dir = std::env::temp_dir().join(format!("runix-untold-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let folder = Folder(dir);
    let dir = &folder.0;

    // A pull request that adds a file to `main`.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: echo built\n"
        ),
    )
    .unwrap();
    git(&app, &["init", "--quiet", "--initial-branch=main"]);
    git(&app, &["add", "."]);
    git(&app, &["commit", "--quiet", "-m", "main"]);
    git(&app, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::write(app.join("new.txt"), "one\ntwo\n").unwrap();
    git(&app, &["add", "."]);
    git(&app, &["commit", "--quiet", "-m", "new"]);
    let sha = git(&app, &["rev-parse", "HEAD"]);

    let (address, forge) = forge();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    let server = format!("http://{listen}");
    std::fs::write(
        dir.join("notify.yml"),
        format!(
            "stuck_after: 2s\nchannels:\n  - kind: webhook\n    url: {address}/channel\n    events: [passed]\n  - kind: webhook\n    url: {address}/channel\n    digest: weekly\n"
        ),
    )
    .unwrap();
    let first = serve(&listen, &postgres.url, dir);
    let repository = json!({
        "clone_url": app.display().to_string(),
        "full_name": "acme/app",
        "statuses_url": format!("{address}/repos/acme/app/statuses/{{sha}}"),
    });
    let body = serde_json::to_vec(&json!({
        "action": "opened",
        "number": 1,
        "pull_request": {
            "number": 1,
            "comments_url": format!("{address}/repos/acme/app/issues/1/comments"),
            "head": { "ref": "feature", "sha": sha, "repo": repository },
            "base": { "ref": "main", "sha": "0", "repo": repository },
        },
        "repository": repository,
    }))
    .unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(HOOK.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let answer = ureq::post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", "pull_request")
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    assert_eq!(answer.status(), 201);
    let states = || -> Vec<String> {
        let statuses = forge.statuses.lock().unwrap();
        let state = |s: &Value| s["state"].as_str().unwrap().to_owned();
        statuses.iter().map(state).collect()
    };
    until("the forge was never told of it", || {
        (states() == ["pending"]).then_some(())
    });

    // The forge goes down, then the pipeline ends.
    forge.down.store(true, Ordering::SeqCst);
    let _agent = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["agent", "run", "--server", &server, "--work"])
            .arg(dir.join("work"))
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // Its status, its comment and its notification, each on its own way.
    until("the pipeline never ended", || {
        let missed = !forge.missed.lock().unwrap().is_empty();
        (missed && forge.refused.load(Ordering::SeqCst) >= 3).then_some(())
    });
    drop(first);
    forge.down.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(states(), ["pending"]);
    assert!(forge.comments.lock().unwrap().is_empty());
    assert!(forge.told.lock().unwrap().is_empty());

    // Started again, it tells all, the comment as it would have been, the notification as
    // the one already tried.
    let second = serve(&listen, &postgres.url, dir);
    until("the forge was not told of the end", || {
        let told = !forge.told.lock().unwrap().is_empty();
        (told && states().len() == 2 && !forge.comments.lock().unwrap().is_empty()).then_some(())
    });
    let missed = forge.missed.lock().unwrap()[0].clone();
    let passed = (missed, "app #1 passed".to_owned());
    assert_eq!(*forge.told.lock().unwrap(), std::slice::from_ref(&passed));
    assert_eq!(states(), ["pending", "success"]);
    let comment = forge.comments.lock().unwrap()[0].clone();
    for said in [
        "RUNIX",
        "passed",
        "**Changes** against `main`: 1 commit, 1 file, +2 −0",
    ] {
        assert!(comment.contains(said), "{said}: {comment}");
    }

    // And never again. A week later, whatever starts in between, the digest goes.
    std::thread::sleep(Duration::from_secs(2));
    drop(second);
    postgres
        .psql(
            "UPDATE server_state SET value = (SELECT jsonb_object_agg(key, value::bigint - 8 * 86400000::bigint) FROM jsonb_each_text(value)) WHERE name = 'digests'",
        )
        .unwrap();
    let _third = serve(&listen, &postgres.url, dir);
    until("the digest never went", || {
        (forge.told.lock().unwrap().len() > 1).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    let told = forge.told.lock().unwrap().clone();
    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[0], passed);
    assert_eq!(told[1].1, "RUNIX weekly digest");
    // The page of the last events still has it.
    let noticed: Value = ureq::get(format!("{server}/api/v1/notifications"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert!(noticed.to_string().contains("app #1 passed"), "{noticed}");
    assert_eq!(states(), ["pending", "success"]);
    assert_eq!(forge.comments.lock().unwrap().len(), 1);
}
