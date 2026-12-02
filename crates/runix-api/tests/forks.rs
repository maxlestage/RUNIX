//! Pull requests: from the repository itself, its jobs get their secrets; from a fork,
//! never; and under `--isolate-forks`, a fork's jobs run only in a container.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use runix_executor::Status;
use runix_runner::protocol::{self, JobState, PipelineView, SetSecret, Task};
use sha2::Sha256;

const TOKEN: &str = "forks-test-token-0123456789";
const HOOK: &str = "forks-webhook-secret-0123";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-forks-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(name: &str, isolate: bool) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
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
            isolate_forks: isolate,
            ..runix_api::Policy::default()
        },
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, runix_api::router(config)).await
            })
    });
    address
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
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

/// A pull request event, as GitHub sends it; `head` is the repository it comes from.
fn pull_request(
    server: &str,
    action: &str,
    number: u64,
    head: (&Path, &str, &str),
    base: &Path,
) -> (u16, serde_json::Value) {
    let (head_dir, head_name, sha) = head;
    let body = serde_json::to_vec(&serde_json::json!({
        "action": action,
        "number": number,
        "pull_request": {
            "number": number,
            "head": { "ref": "feature", "sha": sha, "repo": {
                "clone_url": head_dir.display().to_string(), "full_name": head_name } },
            "base": { "ref": "main", "sha": "0", "repo": {
                "clone_url": base.display().to_string(), "full_name": "acme/app" } },
        },
        "repository": { "clone_url": base.display().to_string(), "full_name": "acme/app" },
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
    let mut r = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", "pull_request")
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    let code = r.status().as_u16();
    (code, r.body_mut().read_json().unwrap())
}

fn view(server: &str, id: u64) -> PipelineView {
    http()
        .get(format!("{server}{}", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

/// The base repository, on `main`, and a fork of it with a commit on `feature`; the
/// commits the pull requests point at.
fn repositories() -> (PathBuf, String, PathBuf, String) {
    let os = std::env::consts::OS;
    let base = temp("base");
    std::fs::create_dir_all(base.join(".runix")).unwrap();
    std::fs::write(
        base.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    secret:\n      runner: {os}\n      secrets: [DEPLOY_TOKEN]\n      steps:\n        - run: test -n \"$DEPLOY_TOKEN\" && echo has-token\n    plain:\n      runner: {os}\n      steps:\n        - run: echo plain\n    boxed:\n      runner: linux\n      container: alpine:3\n      steps:\n        - run: echo boxed\n"
        ),
    )
    .unwrap();
    git(&base, &["init", "--quiet", "--initial-branch=main"]);
    git(&base, &["add", "."]);
    git(&base, &["commit", "--quiet", "-m", "app"]);
    git(&base, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::write(base.join("change.txt"), "inside\n").unwrap();
    git(&base, &["add", "."]);
    git(&base, &["commit", "--quiet", "-m", "inside change"]);
    let inside = git(&base, &["rev-parse", "HEAD"]);
    git(&base, &["checkout", "--quiet", "main"]);
    let fork = temp("fork");
    let out = Command::new("git")
        .args(["clone", "--quiet"])
        .arg(&base)
        .arg(&fork)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(
        &fork,
        &["checkout", "--quiet", "-B", "feature", "origin/main"],
    );
    std::fs::write(fork.join("change.txt"), "outside\n").unwrap();
    git(&fork, &["add", "."]);
    git(&fork, &["commit", "--quiet", "-m", "outside change"]);
    let outside = git(&fork, &["rev-parse", "HEAD"]);
    (base, inside, fork, outside)
}

#[test]
fn a_fork_never_gets_a_secret_and_runs_only_where_isolated() {
    let (base, inside, fork, outside) = repositories();
    let server = start("open", false);
    // The secret is there for both repositories: only the origin decides.
    for repository in [&base, &fork] {
        let r = http()
            .put(format!("{server}{}", protocol::secret("DEPLOY_TOKEN")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.display().to_string(),
                branches: Vec::new(),
                value: runix_secrets::Value("s3cr3t-value".into()),
            })
            .unwrap();
        assert!(r.status().is_success());
    }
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
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let settled = |id: u64| -> PipelineView {
        let started = Instant::now();
        loop {
            let v = view(&server, id);
            if v.jobs[0].state != JobState::Queued && v.jobs[0].state != JobState::Running {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    // Closed: nothing to run, and no preview to destroy.
    let (code, answer) = pull_request(&server, "closed", 1, (&base, "acme/app", &inside), &base);
    assert_eq!(code, 200);
    assert_eq!(answer["teardowns"], serde_json::json!([]), "{answer}");
    assert!(answer["pipeline"].is_null(), "{answer}");

    // From the repository itself: its secret.
    let (code, answer) = pull_request(&server, "opened", 1, (&base, "acme/app", &inside), &base);
    assert_eq!(code, 201, "{answer}");
    assert_eq!(answer["fork"], false);
    let id = answer["pipeline"].as_u64().unwrap();
    let v = settled(id);
    assert_eq!((v.pull_request, v.fork), (Some(1), false));
    assert_eq!(v.source.revision, inside);
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{v:?}");
    let log = http()
        .get(format!(
            "{server}{}",
            protocol::log(Task {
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
    assert!(log.contains("has-token"), "{log}");

    // From a fork: its code runs, without the secret.
    let (code, answer) = pull_request(
        &server,
        "opened",
        2,
        (&fork, "stranger/app", &outside),
        &base,
    );
    assert_eq!(code, 201, "{answer}");
    assert_eq!(answer["fork"], true);
    let id = answer["pipeline"].as_u64().unwrap();
    let v = settled(id);
    assert_eq!((v.pull_request, v.fork), (Some(2), true));
    assert_eq!(v.source.revision, outside);
    assert_eq!(
        v.jobs[0].state,
        JobState::Done(Status::Unavailable(
            "secrets (DEPLOY_TOKEN) are never given to a pull request from a fork".into()
        ))
    );
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    // Under --isolate-forks: a fork's jobs outside a container do not run.
    let server = start("isolated", true);
    let (code, answer) = pull_request(
        &server,
        "synchronize",
        2,
        (&fork, "stranger/app", &outside),
        &base,
    );
    assert_eq!(code, 201, "{answer}");
    let v = view(&server, answer["pipeline"].as_u64().unwrap());
    let plain = &v.jobs[1].state;
    assert!(
        matches!(plain, JobState::Done(Status::Unavailable(why)) if why.contains("only in a container")),
        "{plain:?}"
    );
    assert!(!matches!(v.jobs[2].state, JobState::Done(_)), "{v:?}");
    // The repository's own pull requests are not affected.
    let (_, answer) = pull_request(&server, "opened", 1, (&base, "acme/app", &inside), &base);
    let v = view(&server, answer["pipeline"].as_u64().unwrap());
    assert!(!matches!(v.jobs[1].state, JobState::Done(_)), "{v:?}");
}
