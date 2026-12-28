//! Bitbucket Cloud: its webhooks (pushes, tags, pull requests) start the pipelines, and
//! the statuses and the comment of a pull request go to its API 2.0. A real server, a
//! real agent and a real repository, against a stand-in Bitbucket that keeps what it is
//! sent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use hmac::{Hmac, KeyInit, Mac};
use runix_runner::protocol::{self, PipelineView};
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "bitbucket-test-token-0123456789";
const HOOK: &str = "bitbucket-webhook-secret-1";
const FORGE_TOKEN: &str = "bitbucket-access-token-for-statuses";

/// What Bitbucket was sent: the statuses (commit, body), and the comments (id, text).
#[derive(Clone, Default)]
struct Kept {
    statuses: Arc<Mutex<Vec<(String, Value)>>>,
    notes: Arc<Mutex<Vec<(u64, String)>>>,
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-bitbucket-{name}-{}", std::process::id()));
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

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == format!("Bearer {FORGE_TOKEN}"))
}

/// The stand-in: the statuses of acme/app, and the comments of its pull request 5.
fn bitbucket() -> (String, Kept) {
    let kept = Kept::default();
    let app = axum::Router::new()
        .route(
            "/2.0/repositories/acme/app/commit/{sha}/statuses/build",
            post(
                |State(k): State<Kept>,
                 UrlPath(sha): UrlPath<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    if !authorized(&headers) {
                        return (StatusCode::UNAUTHORIZED, Json(json!({})));
                    }
                    k.statuses.lock().unwrap().push((sha, body));
                    (StatusCode::CREATED, Json(json!({ "type": "build" })))
                },
            ),
        )
        .route(
            "/2.0/repositories/acme/app/pullrequests/5/comments",
            get(|State(k): State<Kept>, headers: HeaderMap| async move {
                assert!(authorized(&headers));
                let values: Vec<Value> = k
                    .notes
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(id, raw)| json!({ "id": id, "content": { "raw": raw } }))
                    .collect();
                Json(json!({ "pagelen": 100, "values": values }))
            })
            .post(
                |State(k): State<Kept>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    assert!(authorized(&headers));
                    let mut notes = k.notes.lock().unwrap();
                    let id = 900 + notes.len() as u64;
                    notes.push((id, body["content"]["raw"].as_str().unwrap().to_owned()));
                    (StatusCode::CREATED, Json(json!({ "id": id })))
                },
            ),
        )
        .route(
            "/2.0/repositories/acme/app/pullrequests/5/comments/{id}",
            put(
                |State(k): State<Kept>,
                 UrlPath(id): UrlPath<u64>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    assert!(authorized(&headers));
                    let mut notes = k.notes.lock().unwrap();
                    let found = notes.iter_mut().find(|(i, _)| *i == id).unwrap();
                    found.1 = body["content"]["raw"].as_str().unwrap().to_owned();
                    Json(json!({ "id": id }))
                },
            ),
        )
        .with_state(kept.clone());
    (serve(app), kept)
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

/// A webhook as Bitbucket sends it, signed with `secret`: the answer's status and body.
fn hook(server: &str, event: &str, secret: &str, body: &Value) -> (u16, Value) {
    let body = serde_json::to_vec(body).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut r = agent
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-Event-Key", event)
        .header("X-Hub-Signature", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn repository(forge: &str, repo: &Path, full_name: &str) -> Value {
    json!({
        "type": "repository",
        "full_name": full_name,
        "links": {
            "html": { "href": repo.display().to_string() },
            "self": { "href": format!("{forge}/2.0/repositories/{full_name}") },
        },
    })
}

fn view(server: &str, id: u64) -> PipelineView {
    ureq::get(format!("{server}{}", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

/// Waits until `ready` holds of what Bitbucket was sent.
fn until(kept: &Kept, what: &str, ready: impl Fn(&Kept) -> bool) {
    let started = Instant::now();
    while !ready(kept) {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{what}: {:?} {:?}",
            kept.statuses.lock().unwrap(),
            kept.notes.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The states Bitbucket was sent for a commit, in order.
fn states(kept: &Kept, sha: &str) -> Vec<String> {
    kept.statuses
        .lock()
        .unwrap()
        .iter()
        .filter(|(s, _)| s == sha)
        .map(|(_, b)| b["state"].as_str().unwrap().to_owned())
        .collect()
}

fn commit(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "--quiet", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

#[test]
fn bitbucket_starts_pipelines_and_is_told_their_results() {
    let (forge, kept) = bitbucket();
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
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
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
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    push:\n      branches: [main]\n      paths: [\"src/**\"]\n    pull_request: true\n    tag: true\n  jobs:\n    test:\n      runner: {os}\n      steps:\n        - checkout\n        - run: test -f ok\n"
        ),
    )
    .unwrap();
    std::fs::write(repo.join("src/lib.rs"), "// 1\n").unwrap();
    std::fs::write(repo.join("docs/guide.md"), "1\n").unwrap();
    std::fs::write(repo.join("ok"), "").unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    let first = commit(&repo, "first");
    std::fs::write(repo.join("docs/guide.md"), "2\n").unwrap();
    let docs = commit(&repo, "docs only");
    std::fs::write(repo.join("src/lib.rs"), "// 2\n").unwrap();
    let code_change = commit(&repo, "code");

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

    let reference = |kind: &str, name: &str, hash: &str| json!({ "type": kind, "name": name, "target": { "type": "commit", "hash": hash } });
    let push = |changes: Vec<Value>| {
        json!({
            "actor": { "display_name": "Ada" },
            "repository": repository(&forge, &repo, "acme/app"),
            "push": { "changes": changes },
        })
    };
    let change = |old: Option<Value>, new: Option<Value>| {
        json!({ "old": old, "new": new, "created": old.is_none(), "closed": new.is_none(),
                "forced": false, "truncated": false, "commits": [] })
    };

    // `[skip ci]` in the message of the commit pushed: no pipeline, and why.
    let mut skipped = push(vec![change(
        Some(reference("branch", "main", &first)),
        Some(reference("branch", "main", &code_change)),
    )]);
    skipped["push"]["changes"][0]["new"]["target"]["message"] = json!("Refactor [skip ci]\n");
    let (code, answer) = hook(&server, "repo:push", HOOK, &skipped);
    assert_eq!(
        (code, answer["skipped"].as_str()),
        (200, Some("[skip ci] in the commit message")),
        "{answer}"
    );
    assert!(states(&kept, &code_change).is_empty());

    // Signed with another secret: refused.
    let docs_push = push(vec![change(
        Some(reference("branch", "main", &first)),
        Some(reference("branch", "main", &docs)),
    )]);
    assert_eq!(
        hook(&server, "repo:push", "another-secret", &docs_push).0,
        401
    );
    // What changed is read with Git: the docs only, not for this trigger.
    let (code, answer) = hook(&server, "repo:push", HOOK, &docs_push);
    assert_eq!(code, 200, "{answer}");
    assert!(
        answer["skipped"].as_str().unwrap().contains("src/**"),
        "{answer}"
    );
    // The code: its pipeline, in progress then successful on its commit.
    let (code, answer) = hook(
        &server,
        "repo:push",
        HOOK,
        &push(vec![change(
            Some(reference("branch", "main", &docs)),
            Some(reference("branch", "main", &code_change)),
        )]),
    );
    assert_eq!(code, 201, "{answer}");
    let pushed = answer["pipeline"].as_u64().unwrap();
    until(&kept, "the push passed", |k| {
        states(k, &code_change).last().map(String::as_str) == Some("SUCCESSFUL")
    });
    assert_eq!(states(&kept, &code_change), ["INPROGRESS", "SUCCESSFUL"]);
    let status = kept.statuses.lock().unwrap()[1].1.clone();
    assert_eq!(status["key"], "runix/app");
    assert_eq!(status["name"], "runix/app");
    assert_eq!(status["description"], format!("RUNIX #{pushed} passed"));
    assert_eq!(
        status["url"],
        format!("https://ci.example.org/pipelines/{pushed}")
    );
    assert_eq!(view(&server, pushed).source.revision, code_change);

    // A tag and a deleted branch in one push: each on its own.
    let (code, answer) = hook(
        &server,
        "repo:push",
        HOOK,
        &push(vec![
            change(None, Some(reference("tag", "v1.0.0", &code_change))),
            change(Some(reference("branch", "old", &first)), None),
        ]),
    );
    assert_eq!(code, 201, "{answer}");
    assert!(answer["changes"][0]["pipeline"].is_u64(), "{answer}");
    assert_eq!(
        answer["changes"][1]["skipped"],
        "no `branch_deleted:` takes `old`: its end does not start this pipeline"
    );
    let (_, answer) = hook(&server, "repo:commit_status_created", HOOK, &json!({}));
    assert!(
        answer["ignored"]
            .as_str()
            .unwrap()
            .contains("`repo:commit_status_created` events are not handled yet"),
        "{answer}"
    );

    // A pull request whose commit fails, told by its abbreviated hash: failed on the
    // whole commit, and one comment.
    git(&repo, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::remove_file(repo.join("ok")).unwrap();
    let red = commit(&repo, "red");
    let pull_request = |sha: &str, source: &str| {
        json!({
            "actor": { "display_name": "Ada" },
            "repository": repository(&forge, &repo, "acme/app"),
            "pullrequest": {
                "id": 5,
                "title": "A feature",
                "source": {
                    "branch": { "name": "feature" },
                    "commit": { "hash": &sha[..12] },
                    "repository": repository(&forge, &repo, source),
                },
                "destination": {
                    "branch": { "name": "main" },
                    "commit": { "hash": &first[..12] },
                    "repository": repository(&forge, &repo, "acme/app"),
                },
            },
        })
    };
    let (code, answer) = hook(
        &server,
        "pullrequest:created",
        HOOK,
        &pull_request(&red, "acme/app"),
    );
    assert_eq!(code, 201, "{answer}");
    let opened = answer["pipeline"].as_u64().unwrap();
    assert_eq!(
        (answer["pull_request"].as_u64(), answer["fork"].as_bool()),
        (Some(5), Some(false))
    );
    until(&kept, "the pull request failed", |k| {
        states(k, &red).last().map(String::as_str) == Some("FAILED")
            && k.notes.lock().unwrap().len() == 1
    });
    assert_eq!(view(&server, opened).source.revision, red);
    let comment = kept.notes.lock().unwrap()[0].1.clone();
    assert!(comment.starts_with("<!-- runix:app -->"), "{comment}");
    assert!(
        comment.contains("| test | failed at step 2 (exit code 1) |"),
        "{comment}"
    );

    // Updated: the same comment, replaced.
    std::fs::write(repo.join("ok"), "").unwrap();
    let fixed = commit(&repo, "fixed");
    let (code, answer) = hook(
        &server,
        "pullrequest:updated",
        HOOK,
        &pull_request(&fixed, "acme/app"),
    );
    assert_eq!(code, 201, "{answer}");
    let updated = answer["pipeline"].as_u64().unwrap();
    until(&kept, "the pull request passed", |k| {
        states(k, &fixed).last().map(String::as_str) == Some("SUCCESSFUL")
            && k.notes.lock().unwrap()[0]
                .1
                .contains(&format!("pipeline #{updated}"))
    });
    assert_eq!(kept.notes.lock().unwrap().len(), 1);
    assert_eq!(view(&server, updated).pull_request, Some(5));

    // From another repository, a fork. Merged: its previews go.
    let (code, answer) = hook(
        &server,
        "pullrequest:created",
        HOOK,
        &pull_request(&fixed, "someone/app"),
    );
    assert_eq!(
        (code, answer["fork"].as_bool()),
        (201, Some(true)),
        "{answer}"
    );
    assert!(view(&server, answer["pipeline"].as_u64().unwrap()).fork);
    let (code, answer) = hook(
        &server,
        "pullrequest:fulfilled",
        HOOK,
        &pull_request(&fixed, "acme/app"),
    );
    assert_eq!(
        (code, answer["closed"].as_u64()),
        (200, Some(5)),
        "{answer}"
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
