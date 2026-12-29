//! GitLab: its webhooks (pushes, tags, merge requests) start the pipelines, and the
//! statuses and the comment of a merge request go to its API v4. A real server, a real
//! agent and a real repository, against a stand-in GitLab that keeps what it is sent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use runix_runner::protocol::{self, PipelineView};
use serde_json::{Value, json};

const TOKEN: &str = "gitlab-test-token-0123456789";
const HOOK: &str = "gitlab-webhook-secret-1";
const FORGE_TOKEN: &str = "glpat-forge-token-for-statuses";

/// What GitLab was sent: the statuses (commit, body), and the notes (id, body).
#[derive(Clone, Default)]
struct Kept {
    statuses: Arc<Mutex<Vec<(String, Value)>>>,
    /// Those of the fork, project 12, and whether it takes any.
    theirs: Arc<Mutex<Vec<(String, Value)>>>,
    open: Arc<AtomicBool>,
    notes: Arc<Mutex<Vec<(u64, String)>>>,
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-gitlab-{name}-{}", std::process::id()));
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

/// The stand-in: project 7, its statuses and the notes of its merge request 3.
fn gitlab() -> (String, Kept) {
    let kept = Kept::default();
    let app = axum::Router::new()
        .route(
            "/api/v4/projects/7/statuses/{sha}",
            post(
                |State(k): State<Kept>,
                 UrlPath(sha): UrlPath<String>,
                 axum::extract::RawQuery(query): axum::extract::RawQuery,
                 headers: HeaderMap,
                 Json(mut body): Json<Value>| async move {
                    if !authorized(&headers) {
                        return (StatusCode::UNAUTHORIZED, Json(json!({})));
                    }
                    body["query"] = json!(query);
                    k.statuses.lock().unwrap().push((sha, body));
                    (StatusCode::CREATED, Json(json!({ "id": 1 })))
                },
            ),
        )
        .route(
            "/api/v4/projects/7/merge_requests/3",
            get(|| async { Json(json!({ "iid": 3, "source_project_id": 12 })) }),
        )
        .route(
            "/api/v4/projects/12/statuses/{sha}",
            post(
                |State(k): State<Kept>,
                 UrlPath(sha): UrlPath<String>,
                 Json(body): Json<Value>| async move {
                    if !k.open.load(Ordering::Relaxed) {
                        return (StatusCode::FORBIDDEN, Json(json!({})));
                    }
                    k.theirs.lock().unwrap().push((sha, body));
                    (StatusCode::CREATED, Json(json!({ "id": 1 })))
                },
            ),
        )
        .route(
            "/api/v4/projects/7/merge_requests/3/notes",
            get(|State(k): State<Kept>, headers: HeaderMap| async move {
                assert!(authorized(&headers));
                let list: Vec<Value> = k
                    .notes
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(id, body)| json!({ "id": id, "body": body }))
                    .collect();
                Json(Value::Array(list))
            })
            .post(
                |State(k): State<Kept>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    assert!(authorized(&headers));
                    let mut notes = k.notes.lock().unwrap();
                    let id = 500 + notes.len() as u64;
                    notes.push((id, body["body"].as_str().unwrap().to_owned()));
                    (StatusCode::CREATED, Json(json!({ "id": id })))
                },
            ),
        )
        .route(
            "/api/v4/projects/7/merge_requests/3/notes/{id}",
            put(
                |State(k): State<Kept>,
                 UrlPath(id): UrlPath<u64>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    assert!(authorized(&headers));
                    let mut notes = k.notes.lock().unwrap();
                    let found = notes.iter_mut().find(|(i, _)| *i == id).unwrap();
                    found.1 = body["body"].as_str().unwrap().to_owned();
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

/// A webhook as GitLab sends it: the answer's status and body.
fn hook(server: &str, event: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-Gitlab-Event", event);
    if let Some(token) = token {
        request = request.header("X-Gitlab-Token", token);
    }
    let mut r = request.send_json(body).unwrap();
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn project(forge: &str, repo: &Path) -> Value {
    json!({
        "id": 7,
        "name": "app",
        "web_url": format!("{forge}/acme/app"),
        "path_with_namespace": "acme/app",
        "git_http_url": repo.display().to_string(),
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

/// Waits until `ready` holds of what GitLab was sent.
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

/// The states GitLab was sent for a commit, in order.
fn states(kept: &Kept, sha: &str) -> Vec<String> {
    kept.statuses
        .lock()
        .unwrap()
        .iter()
        .filter(|(s, _)| s == sha)
        .map(|(_, b)| b["state"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn gitlab_starts_pipelines_and_is_told_their_results() {
    let (forge, kept) = gitlab();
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
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    push:\n      branches: [main]\n    pull_request: true\n    tag: true\n  jobs:\n    test:\n      runner: {os}\n      steps:\n        - checkout\n        - run: test -f ok\n"
        ),
    )
    .unwrap();
    std::fs::write(repo.join("ok"), "").unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "green"]);
    let green = git(&repo, &["rev-parse", "HEAD"]);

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

    let push = |reference: &str, before: &str, after: &str| {
        json!({
            "object_kind": if reference.starts_with("refs/tags/") { "tag_push" } else { "push" },
            "ref": reference,
            "before": before,
            "after": after,
            "checkout_sha": after,
            "project": project(&forge, &repo),
            "commits": [{ "id": after, "added": ["ok"], "modified": [], "removed": [] }],
            "total_commits_count": 1,
        })
    };
    let zeros = "0".repeat(40);

    // Without the secret, or with another: refused.
    let body = push("refs/heads/main", &zeros, &green);
    assert_eq!(hook(&server, "Push Hook", None, &body).0, 401);
    assert_eq!(
        hook(&server, "Push Hook", Some("not-the-secret"), &body).0,
        401
    );

    // `[ci skip]` in the message of the commit pushed: no pipeline, and why.
    let mut skipped = push("refs/heads/main", &zeros, &green);
    skipped["commits"][0]["message"] = json!("Only the docs [ci skip]");
    let (code, answer) = hook(&server, "Push Hook", Some(HOOK), &skipped);
    assert_eq!(
        (code, answer["skipped"].as_str()),
        (200, Some("[ci skip] in the commit message")),
        "{answer}"
    );
    assert!(states(&kept, &green).is_empty());

    // A push to main: its pipeline, pending then success on its commit.
    let (code, answer) = hook(&server, "Push Hook", Some(HOOK), &body);
    assert_eq!(code, 201, "{answer}");
    let first = answer["pipeline"].as_u64().unwrap();
    until(&kept, "the push passed", |k| {
        states(k, &green).last().map(String::as_str) == Some("success")
    });
    assert_eq!(states(&kept, &green), ["pending", "success"]);
    let status = kept.statuses.lock().unwrap()[1].1.clone();
    assert_eq!(status["name"], "runix/app");
    assert_eq!(status["description"], format!("RUNIX #{first} passed"));
    assert_eq!(
        status["target_url"],
        format!("https://ci.example.org/pipelines/{first}")
    );
    let v = view(&server, first);
    assert_eq!(v.source.revision, green);
    assert_eq!(v.outcome, Some(runix_executor::Outcome::Passed));

    // A tag: its pipeline too. Another branch: not for it. A branch deleted: nothing.
    let (code, answer) = hook(
        &server,
        "Tag Push Hook",
        Some(HOOK),
        &push("refs/tags/v1.0.0", &zeros, &green),
    );
    assert_eq!(code, 201, "{answer}");
    let (code, answer) = hook(
        &server,
        "Push Hook",
        Some(HOOK),
        &push("refs/heads/feature", &zeros, &green),
    );
    assert_eq!(code, 200, "{answer}");
    assert!(answer["skipped"].is_string(), "{answer}");
    let (code, answer) = hook(
        &server,
        "Push Hook",
        Some(HOOK),
        &push("refs/heads/old", &green, &zeros),
    );
    assert_eq!(
        (code, answer["skipped"].as_str()),
        (
            200,
            Some("no `branch_deleted:` takes `old`: its end does not start this pipeline")
        )
    );
    let (_, answer) = hook(&server, "Pipeline Hook", Some(HOOK), &json!({}));
    assert!(
        answer["ignored"]
            .as_str()
            .unwrap()
            .contains("`Pipeline Hook` events are not handled yet"),
        "{answer}"
    );

    // A merge request whose commit fails: failed on its commit, and one note.
    git(&repo, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::remove_file(repo.join("ok")).unwrap();
    git(&repo, &["commit", "--quiet", "-am", "red"]);
    let red = git(&repo, &["rev-parse", "HEAD"]);
    let merge_request = |action: &str, sha: &str, oldrev: Option<&str>, source_project: u64| {
        let mut attributes = json!({
            "iid": 3,
            "action": action,
            "source_branch": "feature",
            "target_branch": "main",
            "source_project_id": source_project,
            "target_project_id": 7,
            "last_commit": { "id": sha },
            "source": { "git_http_url": repo.display().to_string() },
            "target": { "git_http_url": repo.display().to_string() },
        });
        if let Some(old) = oldrev {
            attributes["oldrev"] = old.into();
        }
        json!({
            "object_kind": "merge_request",
            "project": project(&forge, &repo),
            "object_attributes": attributes,
        })
    };
    let (code, answer) = hook(
        &server,
        "Merge Request Hook",
        Some(HOOK),
        &merge_request("open", &red, None, 7),
    );
    assert_eq!(code, 201, "{answer}");
    let opened = answer["pipeline"].as_u64().unwrap();
    assert_eq!(answer["pull_request"], 3);
    assert_eq!(answer["fork"], false);
    until(&kept, "the merge request failed", |k| {
        states(k, &red).last().map(String::as_str) == Some("failed")
            && k.notes.lock().unwrap().len() == 1
    });
    let note = kept.notes.lock().unwrap()[0].1.clone();
    assert!(note.starts_with("<!-- runix:app -->"), "{note}");
    assert!(
        note.contains(&format!(
            "[pipeline #{opened}](https://ci.example.org/pipelines/{opened})"
        )),
        "{note}"
    );
    assert!(
        note.contains("| test | failed at step 2 (exit code 1) |"),
        "{note}"
    );
    let failed = kept
        .statuses
        .lock()
        .unwrap()
        .iter()
        .rfind(|(s, _)| *s == red)
        .unwrap()
        .1
        .clone();
    assert_eq!(
        failed["description"],
        format!("RUNIX #{opened} failed: test")
    );

    // Edited without new commits: nothing runs. With new commits: the same note, replaced.
    let (_, answer) = hook(
        &server,
        "Merge Request Hook",
        Some(HOOK),
        &merge_request("update", &red, None, 7),
    );
    assert_eq!(answer["ignored"], "merge request update", "{answer}");
    std::fs::write(repo.join("ok"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "fixed"]);
    let fixed = git(&repo, &["rev-parse", "HEAD"]);
    let (code, answer) = hook(
        &server,
        "Merge Request Hook",
        Some(HOOK),
        &merge_request("update", &fixed, Some(&red), 7),
    );
    assert_eq!(code, 201, "{answer}");
    let updated = answer["pipeline"].as_u64().unwrap();
    until(&kept, "the merge request passed", |k| {
        states(k, &fixed).last().map(String::as_str) == Some("success")
            && k.notes.lock().unwrap()[0]
                .1
                .contains(&format!("pipeline #{updated}"))
    });
    assert_eq!(kept.notes.lock().unwrap().len(), 1);
    assert!(kept.notes.lock().unwrap()[0].1.contains("· passed"));
    assert_eq!(view(&server, updated).pull_request, Some(3));

    // From another project, a fork: code from outside.
    let (code, answer) = hook(
        &server,
        "Merge Request Hook",
        Some(HOOK),
        &merge_request("reopen", &fixed, None, 12),
    );
    assert_eq!(code, 201, "{answer}");
    assert_eq!(answer["fork"], true);
    let theirs = answer["pipeline"].as_u64().unwrap();
    assert!(view(&server, theirs).fork);
    // Its commit is on no branch of the project: GitLab, which looks for one, refuses its
    // status (`404 References for commit Not Found`) unless it names what it is of.
    let of = |number: u64| {
        let statuses = kept.statuses.lock().unwrap();
        let its = |b: &Value| {
            let said = b["description"].as_str().unwrap_or_default();
            said.starts_with(&format!("RUNIX #{number} "))
        };
        let of: Vec<Value> = (statuses.iter().filter(|(_, b)| its(b)))
            .map(|(_, b)| b["query"].clone())
            .collect();
        of
    };
    until(&kept, "the end of the fork", |_| of(theirs).len() == 2);
    let named = |q: &Value| *q == "ref=refs/merge-requests/3/head";
    assert!(of(theirs).iter().all(named), "{:?}", of(theirs));
    assert!(of(updated).iter().all(Value::is_null));
    // Compared with its target, all the same.
    let first = format!("pipeline #{theirs}");
    until(&kept, "its note", |k| {
        k.notes.lock().unwrap()[0].1.contains(&first)
    });

    // Where the token may, in the fork, whose statuses are those the merge request shows.
    kept.open.store(true, Ordering::Relaxed);
    let (code, answer) = hook(
        &server,
        "Merge Request Hook",
        Some(HOOK),
        &merge_request("reopen", &fixed, None, 12),
    );
    assert_eq!(code, 201, "{answer}");
    let theirs = answer["pipeline"].as_u64().unwrap();
    until(&kept, "the end in the fork", |k| {
        k.theirs.lock().unwrap().len() == 2
    });
    assert_eq!(of(theirs).len(), 0);
    let (sha, status) = kept.theirs.lock().unwrap()[1].clone();
    assert_eq!((sha, &status["state"]), (fixed.clone(), &json!("success")));

    // Merged: its previews go (it had none).
    let (code, answer) = hook(
        &server,
        "Merge Request Hook",
        Some(HOOK),
        &merge_request("merge", &fixed, None, 7),
    );
    assert_eq!(
        (code, answer["closed"].as_u64()),
        (200, Some(3)),
        "{answer}"
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
