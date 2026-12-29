//! A private repository over HTTPS: the server reads its workflow, and the agent clones
//! it, with the credential the server was given; a pull request from a fork gets none, and
//! the server gives its source itself.
//! The repository is served for real by `git http-backend` (Git's smart HTTP), behind
//! a Basic authentication that refuses whoever does not give the token. And one over
//! SSH, served by a real sshd that knows only its deploy key. A repository with
//! submodules and files of Git LFS gives both to its jobs, and to a fork nothing that its
//! agent alone may read.

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use runix_runner::credentials::GitCredential;
use runix_runner::protocol::{self, PipelineView};
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "private-repo-test-token-0123456789";
const HOOK: &str = "private-repo-webhook-secret";
const GIT_TOKEN: &str = "git-token-of-the-private-repository";

fn temp(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("runix-private-repo-{name}-{}", std::process::id()));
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

#[derive(Clone)]
struct Forge {
    root: PathBuf,
    /// The repositories anyone reads (`/app.git`).
    open: &'static [&'static str],
    /// The paths it was asked for.
    asked: Arc<Mutex<Vec<String>>>,
    /// Requests refused for want of the token.
    refused: Arc<AtomicUsize>,
    /// What goes wrong with the next requests, the first one first.
    troubles: Arc<Mutex<VecDeque<Trouble>>>,
}

/// What a forge does on a bad day.
#[derive(Clone, Copy, PartialEq)]
enum Trouble {
    /// A 502 to any request.
    Fails,
    /// The next pack ends in its middle.
    Cuts,
}

/// Git's smart HTTP: each request handed to `git http-backend` (CGI), once the token
/// is given as Git sends it (Basic, `ci:TOKEN`).
async fn git_http(
    State(forge): State<Forge>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("ci:{GIT_TOKEN}"))
    );
    forge.asked.lock().unwrap().push(uri.path().to_owned());
    let open = forge.open.iter().any(|o| uri.path().starts_with(o));
    if !open
        && headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(expected.as_str())
    {
        forge.refused.fetch_add(1, Ordering::Relaxed);
        return (
            StatusCode::UNAUTHORIZED,
            [("WWW-Authenticate", "Basic realm=\"git\"")],
            "",
        )
            .into_response();
    }
    if let Some((repository, what)) = uri.path().split_once("/info/lfs/objects/") {
        return lfs(&forge, &headers, repository, what, &body);
    }
    let trouble = {
        let mut troubles = forge.troubles.lock().unwrap();
        let pack = body.windows(13).any(|w| w == b"command=fetch");
        match troubles.front() {
            Some(Trouble::Fails) => troubles.pop_front(),
            Some(Trouble::Cuts) if pack => troubles.pop_front(),
            _ => None,
        }
    };
    if trouble == Some(Trouble::Fails) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let (content_type, protocol, encoding) = (
        header("content-type"),
        header("git-protocol"),
        header("content-encoding"),
    );
    let output = tokio::task::spawn_blocking(move || {
        let mut child = Command::new("git")
            .arg("http-backend")
            .env("GIT_PROJECT_ROOT", &forge.root)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("PATH_INFO", uri.path())
            .env("QUERY_STRING", uri.query().unwrap_or(""))
            .env("REQUEST_METHOD", method.as_str())
            .env("CONTENT_TYPE", content_type)
            .env("CONTENT_LENGTH", body.len().to_string())
            .env("GIT_PROTOCOL", protocol)
            .env("HTTP_CONTENT_ENCODING", encoding)
            .env("REMOTE_USER", "ci")
            .env("REMOTE_ADDR", "127.0.0.1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&body).unwrap();
        child.wait_with_output().unwrap().stdout
    })
    .await
    .unwrap();
    // The CGI answer: its headers, a blank line, its body.
    let split = output
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| output.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)))
        .unwrap();
    let head = String::from_utf8_lossy(&output[..split.0]).into_owned();
    let mut response = Response::builder();
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            let code: u16 = value.split(' ').next().unwrap().parse().unwrap();
            response = response.status(code);
        } else {
            response = response.header(name, value);
        }
    }
    let mut said = output[split.0 + split.1..].to_vec();
    if trouble == Some(Trouble::Cuts) {
        said.truncate(said.len() / 2);
    }
    response.body(axum::body::Body::from(said)).unwrap()
}

/// The API of Git LFS: where the files asked for are, then each of them (`lfs/OID`).
fn lfs(forge: &Forge, headers: &HeaderMap, repository: &str, what: &str, body: &[u8]) -> Response {
    if what != "batch" {
        return std::fs::read(forge.root.join("lfs").join(what))
            .unwrap()
            .into_response();
    }
    let asked: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(asked["operation"], "download", "{asked}");
    let at = headers["host"].to_str().unwrap();
    let objects: Vec<Value> = (asked["objects"].as_array().unwrap().iter())
        .map(|o| {
            let oid = o["oid"].as_str().unwrap();
            let href = format!("http://{at}{repository}/info/lfs/objects/{oid}");
            // The credential of the repository opens its files too.
            let header = json!({ "Authorization": headers["authorization"].to_str().unwrap() });
            json!({ "oid": oid, "size": o["size"], "authenticated": true,
                "actions": { "download": { "href": href, "header": header } } })
        })
        .collect();
    (
        [("content-type", "application/vnd.git-lfs+json")],
        json!({ "transfer": "basic", "objects": objects }).to_string(),
    )
        .into_response()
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

fn signed(server: &str, event: &str, body: &Value) -> (u16, Value) {
    let body = serde_json::to_vec(body).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(HOOK.as_bytes()).unwrap();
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
        .header("X-GitHub-Event", event)
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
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

fn server(name: &str, credentials: Vec<GitCredential>) -> String {
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(HOOK.into()),
        data: temp(&format!("{name}-data")),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            git_credentials: credentials,
            ..runix_api::Policy::default()
        },
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    serve(runix_api::router(config))
}

/// The pipeline once it ended, and the log of its job.
fn finished(server: &str, id: u64) -> (PipelineView, String) {
    let started = Instant::now();
    loop {
        let view: PipelineView = ureq::get(format!("{server}{}", protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if view.outcome.is_some() {
            let log = ureq::get(format!(
                "{server}{}",
                protocol::log(protocol::Task {
                    pipeline: id,
                    job: 0
                })
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
            return (view, log);
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{view:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Every file under a folder that holds `needle`.
fn holding(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(holding(&path, needle));
        } else if std::fs::read(&path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle)) {
            found.push(path);
        }
    }
    found
}

/// GitHub answers a 502 now and then, or cuts what it sends: neither the push nor the
/// job is lost for it.
#[cfg(unix)]
#[test]
fn a_forge_that_fails_for_now_loses_neither_a_push_nor_a_job() {
    let os = std::env::consts::OS;
    let work_tree = temp("bad-day-tree");
    std::fs::create_dir_all(work_tree.join(".runix")).unwrap();
    std::fs::write(
        work_tree.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: bad-day\n  trigger:\n    push:\n      branches: [main]\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - checkout\n        - run: cat said.txt\n"
        ),
    )
    .unwrap();
    std::fs::write(work_tree.join("said.txt"), "here all the same\n").unwrap();
    git(&work_tree, &["init", "--quiet", "--initial-branch=main"]);
    git(&work_tree, &["add", "."]);
    git(&work_tree, &["commit", "--quiet", "-m", "one"]);
    let sha = git(&work_tree, &["rev-parse", "HEAD"]);
    let root = temp("bad-day-forge");
    let from = work_tree.to_str().unwrap();
    git(&root, &["clone", "--quiet", "--bare", from, "app.git"]);
    let forge = Forge {
        root,
        open: &[],
        asked: Arc::default(),
        refused: Arc::default(),
        troubles: Arc::default(),
    };
    let address = serve(
        axum::Router::new()
            .fallback(git_http)
            .with_state(forge.clone()),
    );
    let bad_day = || {
        let mut troubles = forge.troubles.lock().unwrap();
        assert!(troubles.is_empty(), "every trouble was met");
        troubles.extend([Trouble::Fails, Trouble::Cuts]);
    };
    let home = server(
        "bad-day",
        vec![GitCredential {
            url: format!("{address}/"),
            username: "ci".into(),
            token: GIT_TOKEN.into(),
            ssh_key: None,
            known_hosts: None,
        }],
    );

    // The server reads the workflow.
    bad_day();
    let (code, answer) = signed(
        &home,
        "push",
        &json!({
            "ref": "refs/heads/main",
            "before": "0".repeat(40),
            "after": sha,
            "created": true,
            "repository": { "clone_url": format!("{address}/app.git"), "full_name": "acme/app" },
            "commits": [],
        }),
    );
    assert_eq!(code, 201, "{answer}");

    // Then an agent clones the repository.
    bad_day();
    let work = temp("bad-day-agent");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: home.clone(),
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
    let (view, log) = finished(&home, answer["pipeline"].as_u64().unwrap());
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed), "{log}");
    assert_eq!(view.jobs[0].attempts, 1, "one attempt: {log}");
    for said in [
        "error: 502: asked again in 1 s",
        ": asked again in 2 s",
        "  out | here all the same",
    ] {
        assert!(log.contains(said), "{said}: {log}");
    }
    assert!(forge.troubles.lock().unwrap().is_empty());
    stop.store(true, Ordering::Relaxed);
    let _ = agent.join().unwrap();
}

#[cfg(unix)]
#[test]
fn a_private_repository_is_read_and_cloned_with_its_credential() {
    let os = std::env::consts::OS;
    // The repository, and its bare copy that the forge serves.
    let work_tree = temp("work-tree");
    std::fs::create_dir_all(work_tree.join(".runix")).unwrap();
    std::fs::write(
        work_tree.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: private\n  trigger:\n    push:\n      branches: [main]\n    pull_request: true\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - checkout\n        - run: cat secret-sauce.txt\n        - run: n=$(git rev-list --count HEAD); echo $n commit$([ $n = 1 ] || echo s)\n        - run: git branch --remotes\n"
        ),
    )
    .unwrap();
    std::fs::write(
        work_tree.join("secret-sauce.txt"),
        "only for those let in\n",
    )
    .unwrap();
    git(&work_tree, &["init", "--quiet", "--initial-branch=main"]);
    git(&work_tree, &["add", "."]);
    git(&work_tree, &["commit", "--quiet", "-m", "private"]);
    let sha = git(&work_tree, &["rev-parse", "HEAD"]);
    let root = temp("forge");
    git(
        &root,
        &[
            "clone",
            "--quiet",
            "--bare",
            work_tree.to_str().unwrap(),
            "app.git",
        ],
    );
    let forge = Forge {
        root,
        open: &[],
        asked: Arc::default(),
        refused: Arc::default(),
        troubles: Arc::default(),
    };
    let address = serve(
        axum::Router::new()
            .fallback(git_http)
            .with_state(forge.clone()),
    );
    let repository = format!("{address}/app.git");

    // Without the token, Git is refused.
    let out = Command::new("git")
        .args(["ls-remote", &repository])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(forge.refused.load(Ordering::Relaxed) > 0);

    let credential = GitCredential {
        url: format!("{address}/"),
        username: "ci".into(),
        token: GIT_TOKEN.into(),
        ssh_key: None,
        known_hosts: None,
    };
    // One that names another prefix: not used for this repository.
    let elsewhere = GitCredential {
        url: "https://git.example.org/".into(),
        username: "ci".into(),
        token: "a-token-of-another-forge".into(),
        ssh_key: None,
        known_hosts: None,
    };
    let home = server("home", vec![elsewhere.clone(), credential]);
    let work = temp("agent");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: home.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            // What the clone leaves on the machine is looked at below.
            keep: true,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };

    // A push: the server reads the workflow, the agent clones, both with the token.
    let push = json!({
        "ref": "refs/heads/main",
        "before": "0".repeat(40),
        "after": sha,
        "created": true,
        "repository": { "clone_url": repository, "full_name": "acme/app" },
        "commits": [],
    });
    let (code, answer) = signed(&home, "push", &push);
    assert_eq!(code, 201, "{answer}");
    let (view, log) = finished(&home, answer["pipeline"].as_u64().unwrap());
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed), "{log}");
    assert!(log.contains("  out | only for those let in"), "{log}");
    // The token is nowhere: not in the log, nor in what the clone left on the machine.
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("ci:{GIT_TOKEN}"));
    assert!(!log.contains(GIT_TOKEN) && !log.contains(&basic), "{log}");
    assert_eq!(holding(&work, GIT_TOKEN.as_bytes()), Vec::<PathBuf>::new());
    assert_eq!(holding(&work, basic.as_bytes()), Vec::<PathBuf>::new());

    // A pull request from a fork: its job gets no credential, and is given the source by the
    // server.
    let pull_request = json!({
        "action": "opened",
        "number": 4,
        "pull_request": {
            "number": 4,
            "head": { "ref": "feature", "sha": sha, "repo": {
                "clone_url": repository, "full_name": "someone/app" } },
            "base": { "ref": "main", "sha": sha, "repo": {
                "clone_url": repository, "full_name": "acme/app" } },
        },
        "repository": { "clone_url": repository, "full_name": "acme/app" },
    });
    let (code, answer) = signed(&home, "pull_request", &pull_request);
    assert_eq!(
        (code, answer["fork"].as_bool()),
        (201, Some(true)),
        "{answer}"
    );
    let (view, log) = finished(&home, answer["pipeline"].as_u64().unwrap());
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed), "{log}");
    assert!(
        log.contains("the server gives its source")
            && log.contains("  out | only for those let in")
            && log.contains("  out | 1 commit"),
        "{log}"
    );
    assert!(!log.contains(GIT_TOKEN) && !log.contains(&basic), "{log}");
    assert_eq!(holding(&work, GIT_TOKEN.as_bytes()), Vec::<PathBuf>::new());
    assert_eq!(holding(&work, basic.as_bytes()), Vec::<PathBuf>::new());

    // The fork is somebody else's, which the server cannot read: its commit is read in the
    // repository it targets, where the forge keeps it, and nothing else of it is given but
    // the branch it targets.
    let bare = forge.root.join("app.git");
    std::fs::write(work_tree.join("theirs.txt"), "from the fork\n").unwrap();
    git(&work_tree, &["add", "."]);
    git(&work_tree, &["commit", "--quiet", "-m", "theirs"]);
    let theirs = git(&work_tree, &["rev-parse", "HEAD"]);
    let to = bare.to_str().unwrap();
    git(
        &work_tree,
        &["push", "--quiet", to, "HEAD:refs/pull/5/head"],
    );
    git(
        &work_tree,
        &["push", "--quiet", to, &format!("{sha}:refs/heads/hidden")],
    );
    let mut unreadable = pull_request.clone();
    unreadable["number"] = json!(5);
    unreadable["pull_request"]["number"] = json!(5);
    unreadable["pull_request"]["head"] = json!({ "ref": "main", "sha": theirs, "repo": {
        "clone_url": format!("{address}/someone/app.git"), "full_name": "someone/app" } });
    let (code, answer) = signed(&home, "pull_request", &unreadable);
    assert_eq!(code, 201, "{answer}");
    let (view, log) = finished(&home, answer["pipeline"].as_u64().unwrap());
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed), "{log}");
    assert_eq!(view.source.repository, format!("{address}/someone/app.git"));
    assert!(
        log.contains("the server gives its source")
            && log.contains("  out | 2 commits")
            && log.contains("  out |   origin/main")
            && log.contains("  out |   origin/pull/5")
            && !log.contains("hidden"),
        "{log}"
    );
    assert_eq!(holding(&work, GIT_TOKEN.as_bytes()), Vec::<PathBuf>::new());

    // A server without the credential cannot read it.
    let stranger = server("stranger", vec![elsewhere]);
    let (code, answer) = signed(&stranger, "push", &push);
    assert_eq!(code, 422, "{answer}");
    assert!(
        answer
            .to_string()
            .contains("cannot read .runix/pipeline.yml"),
        "{answer}"
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// The agent of [`agent_of`], in a process of its own; nothing without its variables.
#[test]
fn an_agent_of_its_own() {
    let (Ok(server), Ok(work)) = (std::env::var("TEST_SERVER"), std::env::var("TEST_WORK")) else {
        return;
    };
    let config = runix_runner::Config {
        projects: Vec::new(),
        server,
        token: TOKEN.into(),
        name: "machine-a".into(),
        capacity: 1,
        work: work.into(),
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
    };
    let profile = runix_runner_agent::detect(&config.work);
    let _ = runix_runner::serve(&config, &profile, &AtomicBool::new(false), &|_| {});
}

/// An agent whose user has this home; killed once dropped.
struct Agent(std::process::Child);

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn agent_of(server: &str, home: &Path) -> Agent {
    let mut run = Command::new(std::env::current_exe().unwrap());
    run.args(["--exact", "an_agent_of_its_own", "--nocapture"])
        .env("TEST_SERVER", server)
        .env("TEST_WORK", home.join("work"))
        .env("HOME", home)
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("XDG_CONFIG_HOME")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Agent(run.spawn().unwrap())
}

/// The submodules of a repository, theirs, and its files of Git LFS are there for its
/// jobs. A submodule written over SSH is asked of the host as the repository was. A fork
/// has those of its host that anyone reads: not those the user of the agent may read, nor
/// those of another host, which is not even asked.
#[cfg(unix)]
#[test]
fn a_job_has_the_submodules_and_the_large_files_of_its_repository() {
    let os = std::env::consts::OS;
    let trees = temp("sub-trees");
    let root = temp("sub-forge");
    let forge = |open| Forge {
        root: root.clone(),
        open,
        asked: Arc::default(),
        refused: Arc::default(),
        troubles: Arc::default(),
    };
    let up = |forge: &Forge| {
        serve(
            axum::Router::new()
                .fallback(git_http)
                .with_state(forge.clone()),
        )
    };
    // The same repositories at another host.
    let other = forge(&["/"]);
    let elsewhere = up(&other);
    let open = forge(&["/app.git", "/open.git"]);
    let address = up(&open);

    // A repository of these files, its submodules at these addresses, and its commit.
    let made = |name: &str, files: &[(&str, &str)], modules: &[(&str, &str, &str)]| {
        let tree = trees.join(name);
        std::fs::create_dir_all(tree.join(".runix")).unwrap();
        if !tree.join(".git").exists() {
            git(&tree, &["init", "--quiet", "--initial-branch=main"]);
        }
        let mut listed = String::new();
        for (path, url, commit) in modules {
            listed += &format!("[submodule \"{path}\"]\n\tpath = {path}\n\turl = {url}\n");
            if *path == "left" {
                listed += "\tupdate = none\n";
            }
            let entry = format!("160000,{commit},{path}");
            git(&tree, &["update-index", "--add", "--cacheinfo", &entry]);
        }
        if !modules.is_empty() {
            std::fs::write(tree.join(".gitmodules"), listed).unwrap();
        }
        for (path, text) in files {
            std::fs::write(tree.join(path), text).unwrap();
            // As they are, whatever the filters of the user who runs the test.
            let blob = git(&tree, &["hash-object", "-w", "--no-filters", path]);
            let entry = format!("100644,{blob},{path}");
            git(&tree, &["update-index", "--add", "--cacheinfo", &entry]);
        }
        if !modules.is_empty() {
            git(&tree, &["add", ".gitmodules"]);
        }
        git(&tree, &["commit", "--quiet", "-m", name]);
        let bare = root.join(format!("{name}.git"));
        let (from, to) = (tree.to_str().unwrap(), bare.to_str().unwrap());
        if bare.exists() {
            git(&tree, &["push", "--quiet", "--force", to, "main"]);
        } else {
            git(&root, &["clone", "--quiet", "--bare", from, to]);
            // A commit no branch has any more is given too.
            git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        }
        git(&tree, &["rev-parse", "HEAD"])
    };
    let deep = made("deep", &[("deep.txt", "deep\n")], &[]);
    let lib = made(
        "lib",
        &[("lib.txt", "lib\n")],
        &[("deep", "../deep.git", &deep)],
    );
    let public = made("open", &[("open.txt", "open\n")], &[]);

    // A file of Git LFS, where the machine has it (as those of the CI do).
    let large = "a large file\n";
    let oid: String = <Sha256 as sha2::Digest>::digest(large)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::create_dir_all(root.join("lfs")).unwrap();
    std::fs::write(root.join("lfs").join(&oid), large).unwrap();
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n",
        large.len()
    );
    let with_lfs = program("git-lfs").is_some();
    let workflow = |name: &str, run: &str| {
        format!(
            "pipeline:\n  name: {name}\n  trigger:\n    push:\n      branches: [main]\n    pull_request: true\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - checkout\n        - run: {run}\n"
        )
    };

    let credential = GitCredential {
        url: format!("{address}/"),
        username: "ci".into(),
        token: GIT_TOKEN.into(),
        ssh_key: None,
        known_hosts: None,
    };
    let given = server("sub-given", vec![credential]);
    let bare = server("sub-bare", vec![]);
    // The user of the second agent may read the whole forge.
    let (one, two) = (temp("sub-one"), temp("sub-two"));
    std::fs::write(
        two.join(".netrc"),
        format!("machine 127.0.0.1 login ci password {GIT_TOKEN}\n"),
    )
    .unwrap();
    let _one = agent_of(&given, &one);
    let _two = agent_of(&bare, &two);
    let push = |home: &str, name: &str, sha: &str| {
        let body = json!({
            "ref": "refs/heads/main", "before": "0".repeat(40), "after": sha, "created": true,
            "repository": { "clone_url": format!("{address}/{name}.git"), "full_name": format!("acme/{name}") },
            "commits": [],
        });
        let (code, answer) = signed(home, "push", &body);
        assert_eq!(code, 201, "{answer}");
        finished(home, answer["pipeline"].as_u64().unwrap())
    };
    let fork = |home: &str, name: &str, sha: &str, number: u64| {
        let url = format!("{address}/{name}.git");
        let body = json!({
            "action": "opened", "number": number,
            "pull_request": {
                "number": number,
                "head": { "ref": "feature", "sha": sha, "repo": { "clone_url": url, "full_name": "someone/app" } },
                "base": { "ref": "main", "sha": sha, "repo": { "clone_url": url, "full_name": "acme/app" } },
            },
            "repository": { "clone_url": url, "full_name": "acme/app" },
        });
        let (code, answer) = signed(home, "pull_request", &body);
        assert_eq!(
            (code, answer["fork"].as_bool()),
            (201, Some(true)),
            "{answer}"
        );
        finished(home, answer["pipeline"].as_u64().unwrap())
    };
    let (passed, failed) = (
        Some(runix_executor::Outcome::Passed),
        Some(runix_executor::Outcome::Failed),
    );

    // Private, with its credential: a submodule beside it, that has one, and another of
    // another host.
    let read = "cat lib/lib.txt lib/deep/deep.txt away/open.txt large.bin";
    let sha = made(
        "private",
        &[
            (".gitattributes", "*.bin filter=lfs -text\n"),
            ("large.bin", &pointer),
            (".runix/pipeline.yml", &workflow("private", read)),
        ],
        &[
            ("lib", "../lib.git", &lib),
            ("away", &format!("{elsewhere}/open.git"), &public),
            ("left", "../nowhere.git", &public),
        ],
    );
    let (view, log) = push(&given, "private", &sha);
    assert_eq!(view.outcome, passed, "{log}");
    for said in ["out | lib", "out | deep", "out | open"] {
        assert!(log.contains(said), "{said}: {log}");
    }
    assert!(
        log.contains(&format!("submodule lib/deep @ {deep}")),
        "{log}"
    );
    if with_lfs {
        assert!(log.contains("out | a large file"), "{log}");
    } else {
        assert!(log.contains("this machine has no git-lfs"), "{log}");
    }
    assert!(!log.contains(GIT_TOKEN), "{log}");

    // A public one, no credential: its agent may read the forge, and its people's jobs do.
    let app = |module: (&str, &str, &str), read: &str| {
        made(
            "app",
            &[(".runix/pipeline.yml", &workflow("app", read))],
            &[module],
        )
    };
    let reads = "cat part/lib.txt";
    let private = app(("part", "../lib.git", &lib), reads);
    let (view, log) = push(&bare, "app", &private);
    assert_eq!(view.outcome, passed, "{log}");
    // Those of a fork do not.
    let (view, log) = fork(&bare, "app", &private, 1);
    assert_eq!(view.outcome, failed, "{log}");
    assert!(
        log.contains("cannot get the source: its submodules: "),
        "{log}"
    );
    assert!(log.contains("could not read Username"), "{log}");
    // Nor do they have the agent ask another host, over any protocol.
    other.asked.lock().unwrap().clear();
    for (n, address) in [
        (2, format!("{elsewhere}/open.git")),
        (3, "git@10.255.255.1:acme/secret.git".to_owned()),
        (4, format!("file://{}", root.join("open.git").display())),
    ] {
        let sha = app(("part", &address, &public), "cat part/open.txt");
        let (view, log) = fork(&bare, "app", &sha, n);
        assert_eq!(view.outcome, failed, "{address}: {log}");
        assert!(
            log.contains("a pull request from a fork gets no other"),
            "{log}"
        );
    }
    assert_eq!(*other.asked.lock().unwrap(), Vec::<String>::new());
    // One that anyone reads is theirs, written over SSH too.
    for (n, address) in [(5, "../open.git"), (6, "git@127.0.0.1:open.git")] {
        let sha = app(("part", address, &public), "cat part/open.txt");
        let (view, log) = fork(&bare, "app", &sha, n);
        assert_eq!(view.outcome, passed, "{address}: {log}");
        assert!(log.contains("out | open"), "{log}");
    }
}

/// The path of a program, when it is installed (sshd is often outside the PATH).
fn program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/usr/sbin".into(), "/usr/local/sbin".into()])
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

struct Sshd(std::process::Child);

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
fn a_private_repository_over_ssh_is_read_and_cloned_with_its_deploy_key() {
    let required = std::env::var_os("RUNIX_REQUIRE_SSH").is_some();
    let (Some(sshd), Some(_), Some(keygen)) =
        (program("sshd"), program("ssh"), program("ssh-keygen"))
    else {
        assert!(!required, "ssh, sshd and ssh-keygen are needed");
        eprintln!("skipped: no ssh, sshd or ssh-keygen here");
        return;
    };
    let os = std::env::consts::OS;
    let dir = temp("ssh");
    let keygen = |file: &str| {
        let out = Command::new(&keygen)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "runix", "-f"])
            .arg(dir.join(file))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    keygen("host_key");
    keygen("other_host_key");
    keygen("deploy_key");
    std::fs::copy(dir.join("deploy_key.pub"), dir.join("authorized_keys")).unwrap();
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap();
    if String::from_utf8_lossy(&Command::new("id").arg("-un").output().unwrap().stdout).trim()
        == "root"
    {
        // Where sshd separates its privileges, when it runs as root.
        let _ = std::fs::create_dir_all("/run/sshd");
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(
        dir.join("sshd.conf"),
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/host_key\nPidFile {d}/sshd.pid\nAuthorizedKeysFile {d}/authorized_keys\nStrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\n",
            d = dir.display()
        ),
    )
    .unwrap();
    let _sshd = Sshd(
        Command::new(&sshd)
            .args(["-D", "-e", "-f"])
            .arg(dir.join("sshd.conf"))
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.join("sshd.log")).unwrap())
            .spawn()
            .unwrap(),
    );
    let started = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "sshd: {}",
            read("sshd.log")
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // The repository, and its bare copy that sshd serves.
    let work_tree = temp("ssh-work-tree");
    std::fs::create_dir_all(work_tree.join(".runix")).unwrap();
    std::fs::write(
        work_tree.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: private\n  trigger:\n    push:\n      branches: [main]\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - checkout\n        - run: cat secret-sauce.txt\n"
        ),
    )
    .unwrap();
    std::fs::write(work_tree.join("secret-sauce.txt"), "only through ssh\n").unwrap();
    git(&work_tree, &["init", "--quiet", "--initial-branch=main"]);
    git(&work_tree, &["add", "."]);
    git(&work_tree, &["commit", "--quiet", "-m", "private"]);
    let sha = git(&work_tree, &["rev-parse", "HEAD"]);
    let bare = dir.join("app.git");
    git(
        &dir,
        &[
            "clone",
            "--quiet",
            "--bare",
            work_tree.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_owned();
    let prefix = format!("ssh://{user}@127.0.0.1:{port}/");
    let repository = format!(
        "{prefix}{}",
        bare.display().to_string().trim_start_matches('/')
    );
    let known = |key: &str| format!("[127.0.0.1]:{port} {}", read(&format!("{key}.pub")));
    let key = read("deploy_key");
    let credential = |hosts: String| GitCredential {
        url: prefix.clone(),
        username: String::new(),
        token: String::new(),
        ssh_key: Some(key.clone()),
        known_hosts: Some(hosts),
    };

    let home = server("ssh-home", vec![credential(known("host_key"))]);
    let work = temp("ssh-agent");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: home.clone(),
            token: TOKEN.into(),
            name: "machine-ssh".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            // What the clone leaves on the machine is looked at below.
            keep: true,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };

    // A push: the server reads the workflow, the agent clones, both with the key.
    let push = json!({
        "ref": "refs/heads/main",
        "before": "0".repeat(40),
        "after": sha,
        "created": true,
        "repository": { "clone_url": repository, "full_name": "acme/app" },
        "commits": [],
    });
    let (code, answer) = signed(&home, "push", &push);
    assert_eq!(code, 201, "{answer}");
    let (view, log) = finished(&home, answer["pipeline"].as_u64().unwrap());
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed), "{log}");
    assert!(log.contains("  out | only through ssh"), "{log}");
    // The key is nowhere: not in the log, nor in what the clone left on the machine.
    let line = key
        .lines()
        .find(|l| !l.starts_with("-----"))
        .unwrap()
        .to_owned();
    assert!(!log.contains(&line), "{log}");
    assert_eq!(holding(&work, line.as_bytes()), Vec::<PathBuf>::new());

    // A server that trusts another key for that host: Git refuses to give it the key.
    let wary = server("ssh-wary", vec![credential(known("other_host_key"))]);
    let (code, answer) = signed(&wary, "push", &push);
    assert_eq!(code, 422, "{answer}");
    assert!(
        answer.to_string().contains("Host key verification failed"),
        "{answer}"
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
