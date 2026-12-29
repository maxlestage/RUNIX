//! Preview environments: a pull request whose pipeline passes is deployed to its own
//! environment, at its head commit, and told its address; a fork never is; the preview
//! is destroyed when the pull request is closed, or when it expires.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::routing::{get, patch};
use hmac::{Hmac, KeyInit, Mac};
use runix_runner::protocol::{self, PipelineView};
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "previews-test-token-0123456789";
const HOOK: &str = "previews-webhook-secret-1";

type Comments = Arc<Mutex<Vec<(u64, String)>>>;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-previews-{name}-{}", std::process::id()));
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

/// The forge: the comments of the pull requests (all kept together).
fn forge() -> (String, Comments) {
    let comments: Comments = Arc::default();
    let app = axum::Router::new()
        .route(
            "/repos/acme/app/issues/{number}/comments",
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
                 axum::extract::Path(id): axum::extract::Path<u64>,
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

/// A pull request event, from `acme/app` itself or (`fork`) from another repository.
fn pull_request(
    server: &str,
    forge: &str,
    repo: &Path,
    (number, action, fork): (u64, &str, bool),
    sha: &str,
) -> Value {
    let body = serde_json::to_vec(&json!({
        "action": action,
        "number": number,
        "pull_request": {
            "number": number,
            "comments_url": format!("{forge}/repos/acme/app/issues/{number}/comments"),
            "head": { "ref": "feature", "sha": sha, "repo": {
                "clone_url": repo.display().to_string(),
                "full_name": if fork { "someone/app" } else { "acme/app" } } },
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
    r.body_mut().read_json::<Value>().unwrap()
}

struct Setup {
    server: String,
    forge: String,
    comments: Comments,
    repo: PathBuf,
    sha: String,
    /// Where the deployed previews are, one file each.
    out: PathBuf,
    stop: Arc<AtomicBool>,
    agent: std::thread::JoinHandle<Result<(), runix_runner::Error>>,
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get_json(server: &str, path: &str) -> Value {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

/// A server, an agent, a repository whose pipeline passes, and an environment that
/// makes previews into files.
fn setup(name: &str, expires: Option<u64>) -> Setup {
    setup_with(name, expires, |_| {})
}

/// The same, its environment changed first.
fn setup_with(name: &str, expires: Option<u64>, change: impl FnOnce(&mut Value)) -> Setup {
    let (forge, comments) = forge();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(HOOK.into()),
        data: temp(&format!("{name}-data")),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge {
            token: Some("forge-token-for-previews".into()),
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
        },
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let server = serve(runix_api::router(config));
    let os = std::env::consts::OS;
    let repo = temp(&format!("{name}-repo"));
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    test:\n      runner: {os}\n      steps:\n        - checkout\n        - run: test -f app.txt\n"
        ),
    )
    .unwrap();
    std::fs::write(repo.join("app.txt"), "the app").unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=feature"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "app"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);

    let out = temp(&format!("{name}-out"));
    let file = format!("'{}'/pr-\"$RUNIX_WITH_PULL_REQUEST\"", out.display());
    let mut env = json!({
        "name": "preview",
        "strategy": "rolling",
        "instances": 1,
        // Deployed from the checkout of the pull request.
        "deploy": format!(
            "printf '%s %s %s\\n' \"$RUNIX_WITH_VERSION\" \"$RUNIX_WITH_ENVIRONMENT\" \"$RUNIX_WITH_URL\" > {file} && cat app.txt >> {file}"
        ),
        "check": format!("test -s {file}"),
        "runner": os,
        "preview": {
            "url": "https://pr-{number}.preview.example.org",
            "destroy": format!("rm {file}"),
            "expires": expires,
        },
    });
    change(&mut env);
    let mut r = http()
        .put(format!("{server}{}", protocol::environment("preview")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(&env)
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        201,
        "{}",
        r.body_mut().read_to_string().unwrap()
    );

    let work = temp(&format!("{name}-work"));
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: format!("machine-{name}"),
            capacity: 2,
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
    Setup {
        server,
        forge,
        comments,
        repo,
        sha,
        out,
        stop,
        agent,
    }
}

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ok() {
        assert!(started.elapsed() < Duration::from_secs(90), "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The comment about the preview, once it says `what`.
fn preview_comment(comments: &Comments, what: &str) -> String {
    let mut found = String::new();
    wait_until(&format!("a comment with {what}: {comments:?}"), || {
        let c = comments.lock().unwrap();
        let ours: Vec<_> = c
            .iter()
            .filter(|(_, b)| b.starts_with("<!-- runix:preview:preview -->"))
            .collect();
        // One comment, replaced.
        assert!(ours.len() <= 1, "{ours:?}");
        match ours.first() {
            Some((_, body)) if body.contains(what) => {
                found = body.clone();
                true
            }
            _ => false,
        }
    });
    found
}

#[test]
fn a_pull_request_gets_its_preview_until_it_is_closed() {
    let s = setup("closed", None);
    let short = &s.sha[..12];
    let file = s.out.join("pr-1");

    let answer = pull_request(&s.server, &s.forge, &s.repo, (1, "opened", false), &s.sha);
    assert!(answer["pipeline"].is_u64(), "{answer}");
    // Written by the deploy script in two steps: read once it has written both.
    wait_until("the preview deployed", || {
        std::fs::read_to_string(&file).is_ok_and(|t| t.ends_with("the app"))
    });
    let deployed = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        deployed,
        format!(
            "{} preview-pr-1 https://pr-1.preview.example.org\nthe app",
            s.sha
        )
    );
    let body = preview_comment(&s.comments, "**Deployed**");
    assert!(
        body.contains(&format!(
            "**Deployed**: https://pr-1.preview.example.org at `{short}` · [pipeline #"
        )),
        "{body}"
    );
    let previews = get_json(&s.server, protocol::PREVIEWS);
    assert_eq!(previews.as_array().unwrap().len(), 1, "{previews}");
    let p = &previews[0];
    assert_eq!(
        (
            &p["environment"],
            &p["pull_request"],
            &p["url"],
            &p["commit"],
            &p["kind"],
            &p["state"],
            &p["expires_at"]
        ),
        (
            &json!("preview"),
            &json!(1),
            &json!("https://pr-1.preview.example.org"),
            &json!(s.sha),
            &json!("preview"),
            &json!("succeeded"),
            &Value::Null
        )
    );

    // A fork: its pipeline passes, and it is never deployed.
    let answer = pull_request(&s.server, &s.forge, &s.repo, (2, "opened", true), &s.sha);
    let fork = answer["pipeline"].as_u64().unwrap();
    wait_until("the pipeline of the fork ended", || {
        let v: PipelineView =
            serde_json::from_value(get_json(&s.server, &protocol::pipeline(fork))).unwrap();
        v.outcome.is_some()
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(!s.out.join("pr-2").exists());
    assert_eq!(
        get_json(&s.server, protocol::PREVIEWS)
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Closed: destroyed.
    let answer = pull_request(&s.server, &s.forge, &s.repo, (1, "closed", false), &s.sha);
    assert_eq!(answer["closed"], 1, "{answer}");
    assert_eq!(answer["teardowns"].as_array().unwrap().len(), 1, "{answer}");
    wait_until("the preview destroyed", || !file.exists());
    let body = preview_comment(&s.comments, "**Destroyed**");
    assert!(
        body.contains("**Destroyed**: the pull request was closed · [pipeline #"),
        "{body}"
    );
    wait_until("no preview left", || {
        get_json(&s.server, protocol::PREVIEWS)
            .as_array()
            .unwrap()
            .is_empty()
    });
    // The journal of the environment keeps both.
    let env = get_json(&s.server, &protocol::environment("preview"));
    let kinds: Vec<&str> = env["journal"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["teardown", "preview"]);
    // Closed again: nothing left to destroy.
    let answer = pull_request(&s.server, &s.forge, &s.repo, (1, "closed", false), &s.sha);
    assert_eq!(answer["teardowns"], json!([]), "{answer}");

    s.stop.store(true, Ordering::Relaxed);
    s.agent.join().unwrap().unwrap();
}

/// Closed while its preview is being deployed, or its tests still run: nothing of it is
/// left behind.
#[test]
fn a_pull_request_closed_early_leaves_no_preview() {
    let s = setup_with("early", None, |env| {
        let deploy = env["deploy"].as_str().unwrap();
        env["deploy"] = json!(format!("sleep 2; {deploy}"));
    });
    let journal = || {
        let env = get_json(&s.server, &protocol::environment("preview"));
        let journal = env["journal"].as_array().unwrap().iter();
        journal
            .map(|d| format!("{} {}", d["kind"], d["state"]).replace('"', ""))
            .collect::<Vec<_>>()
    };
    pull_request(&s.server, &s.forge, &s.repo, (1, "opened", false), &s.sha);
    wait_until("the preview begins", || journal() == ["preview running"]);
    pull_request(&s.server, &s.forge, &s.repo, (1, "closed", false), &s.sha);
    wait_until("both are over", || {
        journal() == ["teardown succeeded", "preview succeeded"]
    });
    assert!(!s.out.join("pr-1").exists());

    // Its tests end once it is closed.
    let go = s.out.join("go");
    let workflow = s.repo.join(".runix/pipeline.yml");
    let text = std::fs::read_to_string(&workflow).unwrap();
    let waits = format!("until test -e '{}'; do sleep 0.1; done", go.display());
    std::fs::write(&workflow, text.replace("test -f app.txt", &waits)).unwrap();
    git(&s.repo, &["commit", "--quiet", "-am", "slow tests"]);
    let sha = git(&s.repo, &["rev-parse", "HEAD"]);
    let answer = pull_request(&s.server, &s.forge, &s.repo, (3, "opened", false), &sha);
    let tests = answer["pipeline"].as_u64().unwrap();
    pull_request(&s.server, &s.forge, &s.repo, (3, "closed", false), &sha);
    std::fs::write(&go, "").unwrap();
    wait_until("its tests passed", || {
        get_json(&s.server, &protocol::pipeline(tests))["outcome"] == "Passed"
    });

    // Nor does a commit tested after the next one take its place.
    std::fs::remove_file(&go).unwrap();
    let first = pull_request(&s.server, &s.forge, &s.repo, (4, "opened", false), &sha);
    pull_request(
        &s.server,
        &s.forge,
        &s.repo,
        (4, "synchronize", false),
        &s.sha,
    );
    let file = s.out.join("pr-4");
    let deployed = || std::fs::read_to_string(&file).unwrap_or_default();
    wait_until("the preview of the last", || {
        deployed().ends_with("the app")
    });
    std::fs::write(&go, "").unwrap();
    let first = first["pipeline"].as_u64().unwrap();
    wait_until("the first ended", || {
        get_json(&s.server, &protocol::pipeline(first))["outcome"] == "Passed"
    });
    wait_until("the last is told", || journal()[0] == "preview succeeded");
    assert_eq!(journal().len(), 3, "{:?}", journal());
    assert!(deployed().starts_with(&s.sha));

    s.stop.store(true, Ordering::Relaxed);
    s.agent.join().unwrap().unwrap();
}

#[test]
fn a_preview_is_destroyed_when_it_expires() {
    let s = setup("expires", Some(2));
    let file = s.out.join("pr-1");
    pull_request(&s.server, &s.forge, &s.repo, (1, "opened", false), &s.sha);
    // Written by the deploy script in two steps: read once it has written both.
    wait_until("the preview deployed", || {
        std::fs::read_to_string(&file).is_ok_and(|t| t.ends_with("the app"))
    });
    let body = preview_comment(&s.comments, "**Destroyed**");
    assert!(body.contains("**Destroyed**: it expired"), "{body}");
    assert!(!file.exists());
    assert!(
        get_json(&s.server, protocol::PREVIEWS)
            .as_array()
            .unwrap()
            .is_empty()
    );

    s.stop.store(true, Ordering::Relaxed);
    s.agent.join().unwrap().unwrap();
}

/// What the end-to-end tests of the test below do: the home page is served at the
/// address of the preview, and the payment page is not broken; a JUnit report says so.
const E2E: &str = r#"#!/bin/sh
# $1: the address of the preview; $2: what was deployed there.
home=0; pays=0
grep -q "$1" "$2" || home=1
grep -q broken "$2" && pays=1
report() {
  if [ "$2" = 0 ]; then echo "<testcase classname=\"e2e\" name=\"$1\" time=\"0.1\"/>"
  else echo "<testcase classname=\"e2e\" name=\"$1\" time=\"0.1\"><failure message=\"$3\"/></testcase>"; fi
}
{
  echo '<?xml version="1.0"?><testsuite name="e2e" tests="2">'
  report home $home "not served"
  report pays $pays "the payment page is broken"
  echo '</testsuite>'
} > results.xml
[ $home = 0 ] && [ $pays = 0 ]
"#;

#[test]
fn a_preview_is_tested_end_to_end_and_its_pull_request_told() {
    let s = setup_with("e2e", None, |env| {
        let file = env["check"]
            .as_str()
            .unwrap()
            .trim_start_matches("test -s ")
            .to_owned();
        env["preview"]["tests"] = json!(format!("sh e2e.sh \"$RUNIX_WITH_URL\" {file}"));
        env["preview"]["report"] = json!("results.xml");
    });
    std::fs::write(s.repo.join("e2e.sh"), E2E).unwrap();
    git(&s.repo, &["add", "e2e.sh"]);
    git(&s.repo, &["commit", "--quiet", "-m", "end-to-end tests"]);
    let sha = git(&s.repo, &["rev-parse", "HEAD"]);
    let file = s.out.join("pr-1");

    // Deployed, then tested: the pull request is told they passed.
    pull_request(&s.server, &s.forge, &s.repo, (1, "opened", false), &sha);
    let body = preview_comment(&s.comments, "**End-to-end tests passed**");
    assert!(
        body.contains(&format!(
            "**Deployed**: https://pr-1.preview.example.org at `{}`",
            &sha[..12]
        )) && body.contains("**End-to-end tests passed** (2 tests)"),
        "{body}"
    );
    let previews = get_json(&s.server, protocol::PREVIEWS);
    assert_eq!(
        previews[0]["e2e"],
        json!({ "passed": true, "tests": 2 }),
        "{previews}"
    );

    // A commit that breaks the payment page: still deployed, and its tests failed.
    std::fs::write(s.repo.join("app.txt"), "the app, broken").unwrap();
    git(&s.repo, &["commit", "--quiet", "-am", "broken"]);
    let broken = git(&s.repo, &["rev-parse", "HEAD"]);
    pull_request(
        &s.server,
        &s.forge,
        &s.repo,
        (1, "synchronize", false),
        &broken,
    );
    let body = preview_comment(&s.comments, "**End-to-end tests failed**");
    assert!(
        body.contains(&format!(
            "**Deployed**: https://pr-1.preview.example.org at `{}`",
            &broken[..12]
        )),
        "{body}"
    );
    assert!(
        body.contains(
            "**End-to-end tests failed** (2 tests, exit code 1): 1 of 2 failed\n- `e2e::pays`"
        ),
        "{body}"
    );
    assert!(std::fs::read_to_string(&file).unwrap().contains("broken"));
    let previews = get_json(&s.server, protocol::PREVIEWS);
    let p = &previews[0];
    assert_eq!(
        (&p["commit"], &p["state"], &p["e2e"]),
        (
            &json!(broken),
            &json!("succeeded"),
            &json!({ "passed": false, "code": 1, "tests": 2, "failed": ["e2e::pays"] })
        ),
        "{previews}"
    );

    // Closed: the preview whose tests failed is destroyed all the same.
    pull_request(&s.server, &s.forge, &s.repo, (1, "closed", false), &broken);
    wait_until("the preview destroyed", || !file.exists());

    s.stop.store(true, Ordering::Relaxed);
    s.agent.join().unwrap().unwrap();
}

fn docker(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The containers of the previews of a pull request, removed when dropped.
struct Containers(String);

impl Drop for Containers {
    fn drop(&mut self) {
        if let Some(ids) = docker(&[
            "ps",
            "-aq",
            "--filter",
            &format!("label=runix.preview={}", self.0),
        ]) {
            for id in ids.lines() {
                let _ = docker(&["rm", "-f", id]);
            }
        }
    }
}

#[test]
fn a_preview_keeps_its_services_until_it_is_destroyed() {
    if docker(&["info", "--format", "{{.ServerVersion}}"]).is_none() || !cfg!(target_os = "linux") {
        eprintln!("skipped: no Docker here");
        return;
    }
    // Pulled first, so the preview does not wait for it; a registry can fail once, or
    // refuse for a while (its rate limit): the image already here is then the one used.
    assert!(
        (0..3).any(|_| docker(&["pull", "-q", "redis:7-alpine"]).is_some())
            || docker(&["image", "inspect", "--format", "{{.Id}}", "redis:7-alpine"]).is_some(),
        "redis:7-alpine could not be pulled, and is not here"
    );
    let number = 1000 + u64::from(std::process::id() % 100_000);
    let _containers = Containers(format!("preview-pr-{number}"));
    let s = setup_with("services", None, |env| {
        let file = env["check"]
            .as_str()
            .unwrap()
            .trim_start_matches("test -s ")
            .to_owned();
        // Each deployment counts itself in the cache, and says where it found it.
        env["deploy"] = json!(format!(
            "docker exec \"runix-$RUNIX_WITH_ENVIRONMENT-cache\" redis-cli INCR deploys >> {file}.count && echo \"$RUNIX_PREVIEW_CACHE_HOST:$RUNIX_PREVIEW_CACHE_PORT\" > {file}.where && echo deployed > {file}"
        ));
        env["check"] = json!(format!(
            "test -s {file} && test -n \"$RUNIX_PREVIEW_CACHE_PORT\""
        ));
        env["preview"]["services"] = json!([{
            "name": "cache",
            "image": "redis:7-alpine",
            "port": 6379,
            "ready": "redis-cli ping",
        }]);
    });
    let container = format!("runix-preview-pr-{number}-cache");
    let file = s.out.join(format!("pr-{number}"));
    let count = s.out.join(format!("pr-{number}.count"));
    let at = s.out.join(format!("pr-{number}.where"));

    let answer = pull_request(
        &s.server,
        &s.forge,
        &s.repo,
        (number, "opened", false),
        &s.sha,
    );
    assert!(answer["pipeline"].is_u64(), "{answer}");
    wait_until("the preview deployed with its cache", || file.exists());
    preview_comment(&s.comments, "**Deployed**");
    assert_eq!(std::fs::read_to_string(&count).unwrap(), "1\n");
    // Published on the machine, where its commands were told.
    let address = std::fs::read_to_string(&at).unwrap().trim().to_owned();
    assert!(address.starts_with("127.0.0.1:"), "{address}");
    let mut stream = std::net::TcpStream::connect(&address).unwrap();
    std::io::Write::write_all(&mut stream, b"PING\r\n").unwrap();
    let mut answer = [0u8; 7];
    std::io::Read::read_exact(&mut stream, &mut answer).unwrap();
    assert_eq!(&answer, b"+PONG\r\n");
    assert_eq!(
        docker(&[
            "inspect",
            "-f",
            "{{.State.Running}} {{index .Config.Labels \"runix.preview\"}}",
            &container
        ])
        .as_deref(),
        Some(format!("true preview-pr-{number}").as_str())
    );

    // A new commit: deployed again, the same cache and what it holds.
    std::fs::remove_file(&file).unwrap();
    std::fs::write(s.repo.join("app.txt"), "the app, changed").unwrap();
    git(&s.repo, &["commit", "--quiet", "-am", "changed"]);
    let changed = git(&s.repo, &["rev-parse", "HEAD"]);
    pull_request(
        &s.server,
        &s.forge,
        &s.repo,
        (number, "synchronize", false),
        &changed,
    );
    wait_until("the preview deployed again", || file.exists());
    assert_eq!(std::fs::read_to_string(&count).unwrap(), "1\n2\n");

    // Closed: destroyed, and its cache with it.
    pull_request(
        &s.server,
        &s.forge,
        &s.repo,
        (number, "closed", false),
        &changed,
    );
    wait_until("the preview destroyed", || !file.exists());
    wait_until("its cache removed", || {
        docker(&["inspect", &container]).is_none()
    });

    s.stop.store(true, Ordering::Relaxed);
    s.agent.join().unwrap().unwrap();
}
