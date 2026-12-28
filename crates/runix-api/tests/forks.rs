//! Pull requests: from the repository itself, its jobs get their secrets; from a fork,
//! never; under `--isolate-forks`, a fork's jobs run only in a container; and under
//! `--fork-network`, a fork's jobs get the network of the server, whatever they ask; and
//! under `--offline-jobs`, the jobs it names get no network at all, from any pipeline;
//! under `--approve-forks`, nothing of a fork runs until someone may approve it.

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
    start_with(
        name,
        runix_api::Policy {
            isolate_forks: isolate,
            ..runix_api::Policy::default()
        },
    )
}

fn start_with(name: &str, policy: runix_api::Policy) -> String {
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
        policy,
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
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

/// A test the system here does not allow says so and stops; unless
/// `RUNIX_REQUIRE_ISOLATION` is set (in CI, as root), where it must run, and fails.
#[cfg(target_os = "linux")]
fn skip(why: &str) {
    assert!(
        std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
        "RUNIX_REQUIRE_ISOLATION: it must run here, but: {why}"
    );
    eprintln!("skipped: {why}");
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
fn repositories(name: &str) -> (PathBuf, String, PathBuf, String) {
    let os = std::env::consts::OS;
    let base = temp(&format!("{name}-base"));
    std::fs::create_dir_all(base.join(".runix")).unwrap();
    std::fs::write(
        base.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    secret:\n      runner: {os}\n      secrets: [DEPLOY_TOKEN]\n      steps:\n        - run: test -n \"$DEPLOY_TOKEN\" && echo has-token\n    plain:\n      runner: {os}\n      cache:\n        directories: [deps]\n      steps:\n        - run: mkdir -p deps && echo plain\n    boxed:\n      runner: linux\n      container: alpine:3\n      steps:\n        - run: echo boxed\n    twice:\n      runner: {os}\n      reproducible: true\n      steps:\n        - run: echo twice > out\n        - artifact: {{ upload: out, name: out }}\n"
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
    let fork = temp(&format!("{name}-fork"));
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
    let (base, inside, fork, outside) = repositories("open");
    let server = start("open", false);
    // The secret is there for both repositories: only the origin decides.
    for repository in [&base, &fork] {
        let r = http()
            .put(format!("{server}{}", protocol::secret("DEPLOY_TOKEN")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.display().to_string(),
                organisation: None,
                branches: Vec::new(),
                jobs: Vec::new(),
                environment: None,
                expires_in: None,
                approval: false,
                pipelines: Vec::new(),
                from: None,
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
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let settled = |id: u64| -> PipelineView {
        let started = Instant::now();
        loop {
            let v = view(&server, id);
            if v.jobs[..2]
                .iter()
                .all(|j| j.state != JobState::Queued && j.state != JobState::Running)
            {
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
    let log_of = |pipeline: u64, job: usize| {
        http()
            .get(format!("{server}{}", protocol::log(Task { pipeline, job })))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap()
    };
    // Its folders are kept, and shared through the server.
    let plain = log_of(id, 1);
    assert!(
        plain.contains("cache directories: deps kept (key "),
        "{plain}"
    );
    assert!(
        plain.contains("shared cache: the folders of key "),
        "{plain}"
    );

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
    // Its jobs may read folders kept (those of the repository its code comes from),
    // and never write them: not on this machine, not on the server.
    let plain = log_of(id, 1);
    assert_eq!(v.jobs[1].state, JobState::Done(Status::Passed), "{plain}");
    assert!(
        plain.contains(
            "cache directories: not kept: a pull request from a fork reads them, never writes them"
        ),
        "{plain}"
    );
    assert!(!plain.contains("sent to the server"), "{plain}");
    // Its cost is not doubled at will: only the repository's own job was built again.
    let twice = |id: u64| -> PipelineView {
        let started = Instant::now();
        loop {
            let v = view(&server, id);
            if v.jobs[3].state == JobState::Done(Status::Passed) {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    assert!(twice(1).jobs[3].rebuilt.is_some());
    assert!(twice(id).jobs[3].rebuilt.is_none());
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

/// Sends `body` to `path` as `token`; the status and the body of the answer.
fn post(server: &str, token: &str, path: &str, body: serde_json::Value) -> (u16, String) {
    let mut r = http()
        .post(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .send_json(body)
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

/// Under `--approve-forks`: nothing of a fork runs until someone who may approve
/// approves its pipeline; resuming it does not; its replay waits again; the
/// repository's own pull requests do not wait.
#[test]
fn a_fork_waits_for_an_approval_before_anything_runs() {
    let (base, inside, fork, outside) = repositories("approval");
    let server = start_with(
        "approval",
        runix_api::Policy {
            approve_forks: true,
            ..runix_api::Policy::default()
        },
    );
    let (code, body) = post(
        &server,
        TOKEN,
        protocol::TOKENS,
        serde_json::json!({ "name": "dev", "role": "developer" }),
    );
    assert_eq!(code, 201, "{body}");
    let developer = serde_json::from_str::<serde_json::Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let work = temp("approval-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-approval".into(),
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
    let ended = |id: u64, job: usize| -> PipelineView {
        let started = Instant::now();
        loop {
            let v = view(&server, id);
            if matches!(v.jobs[job].state, JobState::Done(_)) {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    // The repository's own pull request runs at once.
    let (_, answer) = pull_request(&server, "opened", 1, (&base, "acme/app", &inside), &base);
    let own = answer["pipeline"].as_u64().unwrap();
    let v = ended(own, 1);
    assert!(!v.held && !v.paused, "{v:?}");
    assert_eq!(v.jobs[1].state, JobState::Done(Status::Passed), "{v:?}");

    // A fork's: it waits, and says why.
    let (code, answer) = pull_request(
        &server,
        "opened",
        2,
        (&fork, "stranger/app", &outside),
        &base,
    );
    assert_eq!(code, 201, "{answer}");
    let id = answer["pipeline"].as_u64().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let v = view(&server, id);
    assert!(v.held && v.paused && v.fork, "{v:?}");
    for job in &v.jobs[..2] {
        assert_eq!(job.state, JobState::Queued, "{v:?}");
        assert_eq!(
            job.waiting.as_deref(),
            Some("a pull request from a fork: the pipeline waits for someone who may approve it"),
            "{v:?}"
        );
    }
    let approve = format!("{}/approve", protocol::pipeline(id));
    let resume = format!("{}/resume", protocol::pipeline(id));
    // Resumed by whoever may run pipelines: no.
    let (code, body) = post(&server, &developer, &resume, serde_json::json!({}));
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains(&format!(
            "waits for an approval, not a resume: `runix pipeline approve {id}`"
        )),
        "{body}"
    );
    // Approved by a role without `approve`: no.
    let (code, body) = post(&server, &developer, &approve, serde_json::json!({}));
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("approve"), "{body}");
    assert!(view(&server, id).held);

    // Approved: it runs, still without the secrets of the repository.
    let (code, body) = post(&server, TOKEN, &approve, serde_json::json!({}));
    assert_eq!(code, 200, "{body}");
    let v = ended(id, 1);
    assert!(!v.held && !v.paused, "{v:?}");
    assert_eq!(v.jobs[1].state, JobState::Done(Status::Passed), "{v:?}");
    let (code, body) = post(&server, TOKEN, &approve, serde_json::json!({}));
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("does not wait for an approval"), "{body}");
    // The audit trail says who approved it.
    let trail = http()
        .get(format!(
            "{server}{}?action=pipeline.approve",
            protocol::AUDIT
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(trail.contains(&format!("\"pipeline {id}\"")), "{trail}");
    assert!(trail.contains("\"status\":200"), "{trail}");
    assert!(trail.contains("\"status\":403"), "{trail}");

    // Run again, its code waits again.
    let (code, body) = post(
        &server,
        TOKEN,
        &format!("{}/replay", protocol::pipeline(id)),
        serde_json::json!({}),
    );
    assert!(code == 200 || code == 201, "{code} {body}");
    let again: serde_json::Value = serde_json::from_str(&body).unwrap();
    let again = again["pipeline"].as_u64().unwrap();
    assert!(view(&server, again).held);
    let (code, _) = post(
        &server,
        TOKEN,
        &format!("{}/cancel", protocol::pipeline(again)),
        serde_json::json!({}),
    );
    assert_eq!(code, 200);

    // The policy off, while the server runs: a fork's pipeline no longer waits.
    let mut r = http()
        .put(format!("{server}{}", protocol::POLICIES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "approve_forks": false }))
        .unwrap();
    assert!(
        r.status().is_success(),
        "{}",
        r.body_mut().read_to_string().unwrap()
    );
    let (_, answer) = pull_request(
        &server,
        "synchronize",
        2,
        (&fork, "stranger/app", &outside),
        &base,
    );
    let v = ended(answer["pipeline"].as_u64().unwrap(), 1);
    assert!(!v.held, "{v:?}");

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// Under `--fork-network`: the jobs of a fork get the network the server allows, not the
/// one their workflow asks for (which a fork may write as it likes); the repository's own
/// pull requests keep theirs.
#[cfg(target_os = "linux")]
#[test]
fn a_fork_gets_the_network_of_the_policy_whatever_it_asks() {
    // The base repository, and a fork whose workflow asks for more: example.com.
    let base = temp("net-base");
    std::fs::create_dir_all(base.join(".runix")).unwrap();
    std::fs::write(
        base.join(".runix/pipeline.yml"),
        "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    reach:\n      runner: linux\n      resources:\n        network: restricted\n        hosts:\n          allow: [example.com]\n      steps:\n        - run: |\n            echo \"interfaces $(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\\n' ' ')\"\n            curl -s --max-time 20 -o /dev/null -w 'example.com %{http_code}\\n' http://example.com/ || echo 'example.com unreachable'\n",
    )
    .unwrap();
    git(&base, &["init", "--quiet", "--initial-branch=main"]);
    git(&base, &["add", "."]);
    git(&base, &["commit", "--quiet", "-m", "app"]);
    let inside = git(&base, &["rev-parse", "HEAD"]);
    let fork = temp("net-fork");
    let out = Command::new("git")
        .args(["clone", "--quiet"])
        .arg(&base)
        .arg(&fork)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let outside = git(&fork, &["rev-parse", "HEAD"]);

    let run = |policy: runix_api::Policy, name: &str, from_fork: bool| -> String {
        let server = start_with(name, policy);
        let work = temp(&format!("{name}-work"));
        let stop = Arc::new(AtomicBool::new(false));
        let agent = {
            let config = runix_runner::Config {
                server: server.clone(),
                token: TOKEN.into(),
                name: "machine-n".into(),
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
        let (code, answer) = if from_fork {
            pull_request(
                &server,
                "opened",
                7,
                (&fork, "stranger/app", &outside),
                &base,
            )
        } else {
            pull_request(&server, "opened", 8, (&base, "acme/app", &inside), &base)
        };
        assert_eq!(code, 201, "{answer}");
        assert_eq!(answer["fork"], from_fork);
        let id = answer["pipeline"].as_u64().unwrap();
        let started = Instant::now();
        loop {
            let v = view(&server, id);
            if matches!(v.jobs[0].state, JobState::Done(_)) {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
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
        stop.store(true, Ordering::Relaxed);
        agent.join().unwrap().unwrap();
        log
    };

    // --fork-network restricted --fork-hosts github.com: the fork's own example.com is
    // not used; it is refused.
    let restricted = runix_api::Policy {
        fork_network: Some(runix_workflow::model::Network::Restricted),
        fork_hosts: vec!["github.com".into()],
        ..runix_api::Policy::default()
    };
    let log = run(restricted.clone(), "net-restricted", true);
    assert!(
        log.contains("policy: network: restricted to github.com, for a pull request from a fork (the policy of this server)"),
        "{log}"
    );
    if log.contains("not enforced: its allow-list") {
        skip(&log);
    } else {
        assert!(
            log.contains("network only through its proxy, to github.com ("),
            "{log}"
        );
        assert!(log.contains("example.com 403"), "{log}");
        assert!(
            log.contains("sandbox: network: example.com refused (not in its allow-list)"),
            "{log}"
        );
    }

    // --fork-network none: no network at all.
    let none = runix_api::Policy {
        fork_network: Some(runix_workflow::model::Network::None),
        ..runix_api::Policy::default()
    };
    let log = run(none, "net-none", true);
    assert!(
        log.contains(
            "policy: network: none, for a pull request from a fork (the policy of this server)"
        ),
        "{log}"
    );
    if log.contains("not enforced: no network") {
        skip(&log);
    } else {
        assert!(log.contains("no network (a "), "{log}");
        assert!(log.contains("interfaces lo "), "{log}");
        assert!(
            log.contains("example.com unreachable") || log.contains("example.com 000"),
            "{log}"
        );
    }

    // The repository's own pull request keeps what its workflow asks.
    let log = run(restricted, "net-own", false);
    assert!(!log.contains("policy:"), "{log}");
    if log.contains("not enforced: its allow-list") {
        skip(&log);
    } else {
        assert!(
            log.contains("network only through its proxy, to example.com ("),
            "{log}"
        );
    }
}

/// Under `--offline-jobs`: the jobs whose ids match get no network, whatever their
/// workflow asks, from any pipeline; changed while the server runs, for the pipelines
/// that come after; the others keep theirs.
#[cfg(target_os = "linux")]
#[test]
fn the_jobs_the_policy_names_get_no_network() {
    let repo = temp("offline-repo");
    let probe = "        - run: |\n            echo \"interfaces $(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\\n' ' ')\"\n            curl -s --max-time 20 -o /dev/null -w 'example.com %{http_code}\\n' http://example.com/ || echo 'example.com unreachable'\n";
    let workflow = format!(
        "jobs:\n  test-unit:\n    runner: linux\n    resources:\n      network: full\n    steps:\n{probe}  build:\n    runner: linux\n    steps:\n{probe}"
    );
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(repo.join("README"), "app\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "app"]);
    let revision = git(&repo, &["rev-parse", "HEAD"]);

    let server = start_with(
        "offline",
        runix_api::Policy {
            offline_jobs: vec!["test*".into()],
            ..runix_api::Policy::default()
        },
    );
    let work = temp("offline-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-o".into(),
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
    let auth = format!("Bearer {TOKEN}");
    // The logs of the two jobs of a new pipeline, once both are done.
    let run = || -> (String, String) {
        let submitted: protocol::Submitted = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", &auth)
            .send_json(protocol::Submit {
                workflow: workflow.clone(),
                source: protocol::Source {
                    repository: repo.display().to_string(),
                    revision: revision.clone(),
                },
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        let id = submitted.pipeline;
        let started = Instant::now();
        while view(&server, id).outcome.is_none() {
            assert!(started.elapsed() < Duration::from_secs(90));
            std::thread::sleep(Duration::from_millis(100));
        }
        let log = |job: usize| {
            http()
                .get(format!(
                    "{server}{}",
                    protocol::log(Task { pipeline: id, job })
                ))
                .header("Authorization", &auth)
                .call()
                .unwrap()
                .body_mut()
                .read_to_string()
                .unwrap()
        };
        let v = view(&server, id);
        let at = |name: &str| v.jobs.iter().position(|j| j.id == name).unwrap();
        (log(at("test-unit")), log(at("build")))
    };

    // `test-unit` asks for the full network: it gets none, and says why; `build` keeps it.
    let (test, build) = run();
    assert!(
        test.contains("policy: network: none, for the jobs `test*` (the policy of this server)"),
        "{test}"
    );
    assert!(!build.contains("policy:"), "{build}");
    if test.contains("not enforced: no network") {
        skip(&test);
    } else {
        assert!(test.contains("no network (a "), "{test}");
        assert!(test.contains("interfaces lo "), "{test}");
        assert!(
            test.contains("example.com unreachable") || test.contains("example.com 000"),
            "{test}"
        );
    }

    // Changed while the server runs: `build` too, and `test-unit` no longer.
    let mut r = http()
        .put(format!("{server}{}", protocol::POLICIES))
        .header("Authorization", &auth)
        .send_json(serde_json::json!({ "offline_jobs": ["bui*"] }))
        .unwrap();
    assert_eq!(
        r.status(),
        200,
        "{}",
        r.body_mut().read_to_string().unwrap()
    );
    let (test, build) = run();
    assert!(!test.contains("policy:"), "{test}");
    assert!(
        build.contains("policy: network: none, for the jobs `bui*` (the policy of this server)"),
        "{build}"
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
