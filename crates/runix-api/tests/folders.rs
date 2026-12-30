//! The folders a job keeps, shared through a real server: kept by one machine, fetched
//! by another that never ran the job; each branch apart, a new branch starting from the
//! default branch and a pull request from the branch it targets; a repository under its
//! cache quota, the archive unused the longest going first, and archives unused for too
//! long forgotten.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, PipelineView, Source, Submit, Submitted, Task};

const TOKEN: &str = "folders-test-token-0123456789";
const HOOK: &str = "folders-webhook-secret-0123";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-folders-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(data: PathBuf) -> String {
    start_with(data, runix_api::Retention::default())
}

fn start_with(data: PathBuf, retention: runix_api::Retention) -> String {
    // A machine stopped is soon offline: the next job goes to the next machine.
    start_beating(data, retention, Duration::from_secs(30))
}

/// The same, its agents saying they are there three times in `offline_after`.
fn start_beating(
    data: PathBuf,
    retention: runix_api::Retention,
    offline_after: Duration,
) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after,
        webhook_secret: Some(HOOK.into()),
        data,
        lab: false,
        limits: runix_api::Limits::default(),
        retention,
        otlp: None,
        policy: runix_api::Policy::default(),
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
    format!("http://{address}")
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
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

fn log(server: &str, pipeline: u64) -> String {
    log_of(server, Task { pipeline, job: 0 })
}

fn log_of(server: &str, task: Task) -> String {
    http()
        .get(format!("{server}{}", protocol::log(task)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

/// Submits the workflow at `commit`, runs it on a new agent named `name` with a work
/// folder of its own, and returns the log of its job.
fn run_on(server: &str, repo: &std::path::Path, commit: &str, name: &str) -> String {
    let id = submit(server, repo, commit, "main");
    run(server, id, name)
}

/// Submits the workflow at `commit` for `branch`, through the API: no fallback branch.
fn submit(server: &str, repo: &std::path::Path, commit: &str, branch: &str) -> u64 {
    let workflow = std::fs::read_to_string(repo.join(".runix/pipeline.yml")).unwrap();
    submit_text(server, repo, commit, branch, workflow)
}

fn submit_text(
    server: &str,
    repo: &std::path::Path,
    commit: &str,
    branch: &str,
    workflow: String,
) -> u64 {
    http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: commit.to_owned(),
            },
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
}

/// A webhook of GitHub, signed; the pipeline it started.
fn hook(server: &str, event: &str, body: serde_json::Value) -> u64 {
    use hmac::{Hmac, KeyInit, Mac};
    let body = serde_json::to_vec(&body).unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(HOOK.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut r = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", event)
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    let answer: serde_json::Value = r.body_mut().read_json().unwrap();
    answer["pipeline"]
        .as_u64()
        .unwrap_or_else(|| panic!("{answer}"))
}

/// Runs pipeline `id` on a new agent named `name` with a work folder of its own, and
/// returns the log of its job.
fn run(server: &str, id: u64, name: &str) -> String {
    let work = temp(name);
    let log = run_in(server, id, name, &work);
    let _ = std::fs::remove_dir_all(work);
    log
}

/// The same, in a work folder that stays: what the agent keeps there, it finds again.
fn run_in(server: &str, id: u64, name: &str, work: &std::path::Path) -> String {
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.to_owned(),
            token: TOKEN.into(),
            name: name.into(),
            capacity: 1,
            work: work.to_path_buf(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let started = Instant::now();
    while view(server, id).outcome.is_none() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let log = log(server, id);
    assert_eq!(
        view(server, id).outcome,
        Some(runix_executor::Outcome::Passed),
        "{log}"
    );
    log
}

#[test]
fn folders_kept_by_one_machine_are_fetched_by_another() {
    let data = temp("data");
    let server = start(data.clone());
    let repo = temp("repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(repo.join("deps.lock"), "v1\n").unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"pipeline:
  name: build
  jobs:
    build:
      runner: {os}
      cache:
        directories: [deps]
        key: [deps.lock]
      steps:
        - checkout
        - run: if [ -f deps/fetched ]; then echo "deps from the cache, $(cat deps/fetched)"; else mkdir -p deps && cp deps.lock deps/fetched && echo "deps fetched"; fi
"#
        ),
    )
    .unwrap();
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
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "one"]);
    let commit = git(&["rev-parse", "HEAD"]);

    // The first machine: nothing anywhere; it keeps the folders, and sends them.
    let first = run_on(&server, &repo, &commit, "alpha");
    assert!(first.contains("deps fetched"), "{first}");
    assert!(
        first.contains("cache directories: deps kept (key "),
        "{first}"
    );
    let key = first
        .split("deps kept (key ")
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .to_owned();
    assert!(
        first.contains(&format!(
            "shared cache: the folders of key {key} sent to the server ("
        )),
        "{first}"
    );

    assert!(
        first.contains("encrypted with the key of the repository"),
        "{first}"
    );
    // On the server, its pieces are encrypted: not as the machine keeps them.
    let held: Vec<protocol::CacheView> = http()
        .get(format!("{server}{}", protocol::CACHES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(held.len(), 1);
    let blob =
        |sha: &str| std::fs::read(data.join("artifacts/blobs").join(&sha[..2]).join(sha)).unwrap();
    let list: Vec<protocol::SealedPiece> = serde_json::from_slice(&blob(&held[0].sha256)).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].size, held[0].size);
    assert!(blob(&list[0].sha256).starts_with(runix_secrets::pieces::MAGIC));

    // Another machine, which never ran the job: the server's archive, restored.
    let second = run_on(&server, &repo, &commit, "beta");
    assert!(
        second.contains(&format!(
            "shared cache: the server keeps the folders of this job (key {key}, kept by "
        )),
        "{second}"
    );
    assert!(second.contains("): fetched and decrypted"), "{second}");
    assert!(
        second.contains(&format!("cache directories: deps restored (key {key}, ")),
        "{second}"
    );
    assert!(second.contains("deps from the cache, v1"), "{second}");
    // The server had that key: nothing sent again.
    assert!(!second.contains("sent to the server"), "{second}");

    // A new commit changes the key file: a third machine gets the newest, says why,
    // and sends the new key.
    std::fs::write(repo.join("deps.lock"), "v2\n").unwrap();
    git(&["commit", "--quiet", "-am", "two"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let third = run_on(&server, &repo, &commit, "gamma");
    assert!(third.contains("): fetched"), "{third}");
    assert!(
        third.contains(&format!(
            "deps restored from the newest, of key {key} (changed since: deps.lock; "
        )),
        "{third}"
    );
    assert!(third.contains("deps from the cache, v1"), "{third}");
    assert!(third.contains("sent to the server"), "{third}");
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn each_branch_keeps_its_folders_and_starts_from_the_default_or_target_branch() {
    let server = start(temp("branches-data"));
    let repo = temp("branches-repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(repo.join("deps.lock"), "v1\n").unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"pipeline:
  name: build
  trigger:
    push: {{}}
    pull_request: true
  jobs:
    build:
      runner: {os}
      cache:
        directories: [deps]
        key: [deps.lock]
      steps:
        - checkout
        - run: if [ -f deps/fetched ]; then echo "deps from the cache, $(cat deps/fetched)"; else mkdir -p deps && cp deps.lock deps/fetched && echo "deps fetched"; fi
"#
        ),
    )
    .unwrap();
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
    git(&["init", "--quiet", "--initial-branch=main"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "one"]);
    let main = git(&["rev-parse", "HEAD"]);
    // `topic`: the same dependencies; `other`: others.
    git(&["checkout", "--quiet", "-b", "topic"]);
    std::fs::write(repo.join("change.txt"), "topic\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "topic"]);
    let topic = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "--quiet", "-b", "other", "main"]);
    std::fs::write(repo.join("deps.lock"), "other\n").unwrap();
    git(&["commit", "--quiet", "-am", "other"]);
    let other = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "--quiet", "main"]);
    let clone_url = repo.display().to_string();

    // `main` keeps its folders.
    let first = run(&server, submit(&server, &repo, &main, "main"), "b-alpha");
    assert!(first.contains("deps fetched"), "{first}");
    let key = first
        .split("deps kept (key ")
        .nth(1)
        .unwrap_or_else(|| panic!("{first}"))
        .split(',')
        .next()
        .unwrap()
        .to_owned();
    assert!(first.contains("sent to the server"), "{first}");

    // A branch with nothing of its own and no fallback (submitted through the API) never
    // gets the folders of another branch.
    let lone = run(&server, submit(&server, &repo, &main, "lone"), "b-beta");
    assert!(!lone.contains("shared cache: the server keeps"), "{lone}");
    assert!(
        lone.contains(&format!(
            "cache directories: none kept yet for this job (key {key})"
        )),
        "{lone}"
    );
    assert!(lone.contains("deps fetched"), "{lone}");

    // A push to `other`, whose default branch GitHub says is `main`: the newest of
    // `main`, fetched and restored with why its key differs; then kept for `other`.
    let pushed = hook(
        &server,
        "push",
        serde_json::json!({
            "ref": "refs/heads/other",
            "before": main,
            "after": other,
            "repository": {
                "clone_url": clone_url,
                "full_name": "acme/app",
                "default_branch": "main",
            },
            "commits": [],
        }),
    );
    let third = run(&server, pushed, "b-gamma");
    assert!(third.contains(" for branch main, "), "{third}");
    assert!(third.contains("): fetched"), "{third}");
    assert!(
        third.contains(&format!(
            "deps restored from the newest of branch main, of key {key} (changed since: deps.lock; "
        )),
        "{third}"
    );
    assert!(third.contains("deps from the cache, v1"), "{third}");
    assert!(third.contains("sent to the server"), "{third}");

    // A pull request from `topic` into `main`: the very key, kept by `main`, restored;
    // then kept for `topic`.
    let proposed = hook(
        &server,
        "pull_request",
        serde_json::json!({
            "action": "opened",
            "number": 7,
            "pull_request": {
                "number": 7,
                "head": { "ref": "topic", "sha": topic, "repo": {
                    "clone_url": clone_url, "full_name": "acme/app" } },
                "base": { "ref": "main", "sha": main, "repo": {
                    "clone_url": clone_url, "full_name": "acme/app" } },
            },
            "repository": { "clone_url": clone_url, "full_name": "acme/app" },
        }),
    );
    let fourth = run(&server, proposed, "b-delta");
    assert!(
        fourth.contains(&format!(
            "shared cache: the server keeps the folders of this job (key {key}, kept by "
        )),
        "{fourth}"
    );
    assert!(fourth.contains(" for branch main, "), "{fourth}");
    assert!(
        fourth.contains(&format!(
            "cache directories: deps restored (key {key} of branch main, "
        )),
        "{fourth}"
    );
    assert!(fourth.contains("deps from the cache, v1"), "{fourth}");
    assert!(
        fourth.contains(&format!("cache directories: deps kept (key {key}, ")),
        "{fourth}"
    );
    assert!(
        fourth.contains(&format!(
            "shared cache: the folders of key {key} sent to the server ("
        )),
        "{fourth}"
    );

    // `main` still has its own, untouched by the other branches.
    let fifth = run(&server, submit(&server, &repo, &main, "main"), "b-epsilon");
    assert!(
        fifth.contains(&format!(
            "the server keeps the folders of this job (key {key}, kept by "
        )),
        "{fifth}"
    );
    assert!(!fifth.contains(" for branch "), "{fifth}");
    assert!(!fifth.contains("sent to the server"), "{fifth}");

    // What the server holds: an archive for each branch that kept one.
    let caches = |query: &str| -> Vec<protocol::CacheView> {
        http()
            .get(format!("{server}{}{query}", protocol::CACHES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };
    let all = caches("");
    let mut branches: Vec<&str> = all.iter().filter_map(|c| c.branch.as_deref()).collect();
    branches.sort_unstable();
    assert_eq!(branches, ["lone", "main", "other", "topic"], "{all:?}");
    assert!(
        all.iter()
            .all(|c| c.job == "build" && c.repository == clone_url)
    );
    assert_eq!(caches("?branch=main").len(), 1);
    // Forgotten, `main`'s only: its next run starts without them.
    let forget = |query: &str| {
        http()
            .delete(format!("{server}{}{query}", protocol::CACHES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
    };
    assert_eq!(forget("?branch=main").status(), 400);
    let mut r = forget(&format!(
        "?repository={}&branch=main",
        clone_url.replace('/', "%2F")
    ));
    assert_eq!(r.status(), 200);
    let gone: protocol::CachesForgotten = r.body_mut().read_json().unwrap();
    assert_eq!(gone.forgotten.len(), 1);
    assert_eq!(gone.forgotten[0].key, key);
    assert_eq!(caches("").len(), 3);
    let sixth = run(&server, submit(&server, &repo, &main, "main"), "b-zeta");
    assert!(!sixth.contains("the server keeps"), "{sixth}");
    assert!(sixth.contains("deps fetched"), "{sixth}");
    let _ = std::fs::remove_dir_all(repo);
}

/// A repository of one commit, and a workflow of the jobs `jobs` (each after the one
/// before): each keeps `deps`, made of `size` random bytes when it is not there.
fn quota_repo(name: &str) -> (PathBuf, String) {
    let repo = temp(name);
    std::fs::write(repo.join("README"), "app\n").unwrap();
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
    git(&["init", "--quiet", "--initial-branch=main"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "one"]);
    let commit = git(&["rev-parse", "HEAD"]);
    (repo, commit)
}

fn workflow(jobs: &[(&str, usize)]) -> String {
    let os = std::env::consts::OS;
    let mut text = String::from("pipeline:\n  name: build\n  jobs:\n");
    let mut before: Option<&str> = None;
    for (job, size) in jobs {
        text.push_str(&format!(
            "    {job}:\n      runner: {os}\n      cache:\n        directories: [deps]\n"
        ));
        if let Some(before) = before {
            text.push_str(&format!("      needs: [{before}]\n"));
        }
        text.push_str(&format!(
            "      steps:\n        - run: if [ -f deps/blob ]; then echo \"deps from the cache\"; else mkdir -p deps && head -c {size} /dev/urandom > deps/blob && echo \"deps made\"; fi\n"
        ));
        before = Some(job);
    }
    text
}

/// The log of every job of pipeline `id`, one after the other.
fn logs(server: &str, id: u64) -> String {
    (0..view(server, id).jobs.len())
        .map(|job| {
            http()
                .get(format!(
                    "{server}{}",
                    protocol::log(Task { pipeline: id, job })
                ))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .call()
                .unwrap()
                .body_mut()
                .read_to_string()
                .unwrap()
        })
        .collect()
}

#[test]
fn a_repository_stays_under_its_cache_quota_the_least_used_going_first() {
    let server = start_with(
        temp("quota-data"),
        runix_api::Retention {
            cache_quota: Some(70_000),
            ..runix_api::Retention::default()
        },
    );
    let (repo, commit) = quota_repo("quota-repo");
    let submit =
        |jobs: &[(&str, usize)]| submit_text(&server, &repo, &commit, "main", workflow(jobs));

    // `a` then `b`: 60 kB, under the quota.
    let id = submit(&[("a", 30_000), ("b", 30_000)]);
    run(&server, id, "q-one");
    let first = logs(&server, id);
    assert_eq!(first.matches("sent to the server").count(), 2, "{first}");
    assert!(!first.contains("the server forgot"), "{first}");

    // `a` again, on another machine: fetched, so used the last.
    let id = submit(&[("a", 30_000)]);
    run(&server, id, "q-two");
    let second = logs(&server, id);
    assert!(second.contains("): fetched"), "{second}");
    assert!(second.contains("deps from the cache"), "{second}");

    // `c`: over the quota, `b`, unused the longest, is forgotten, not `a`, kept first.
    let id = submit(&[("c", 30_000)]);
    run(&server, id, "q-three");
    let third = logs(&server, id);
    assert!(third.contains("sent to the server"), "{third}");
    let quota_line = third
        .lines()
        .find(|l| l.contains("the server forgot"))
        .unwrap_or_else(|| panic!("{third}"));
    assert!(
        quota_line
            .contains("shared cache: the server forgot the folders of b on branch main (key "),
        "{quota_line}"
    );
    assert!(
        quota_line.contains(&format!(
            "unused the longest, to keep {} under its cache quota of 70.0 kB",
            repo.display()
        )),
        "{quota_line}"
    );
    assert_eq!(third.matches("the server forgot").count(), 1, "{third}");

    // On new machines: `a` still there, `b` gone.
    let id = submit(&[("a", 30_000)]);
    run(&server, id, "q-four");
    let fourth = logs(&server, id);
    assert!(fourth.contains("deps from the cache"), "{fourth}");
    let id = submit(&[("b", 30_000)]);
    run(&server, id, "q-five");
    let fifth = logs(&server, id);
    assert!(!fifth.contains("the server keeps"), "{fifth}");
    assert!(fifth.contains("deps made"), "{fifth}");

    // An archive larger than the quota by itself: refused, and said.
    let id = submit(&[("big", 100_000)]);
    run(&server, id, "q-six");
    let big = logs(&server, id);
    assert!(
        big.contains("shared cache: the folders were not sent: refused (413)"),
        "{big}"
    );
    assert!(
        big.contains("is more than the cache quota of a repository on this server, 70.0 kB"),
        "{big}"
    );
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn folders_unused_for_longer_than_the_retention_are_forgotten() {
    let server = start_with(
        temp("expiry-data"),
        runix_api::Retention {
            cache_keep: Some(Duration::from_secs(2)),
            ..runix_api::Retention::default()
        },
    );
    let (repo, commit) = quota_repo("expiry-repo");
    let submit = || submit_text(&server, &repo, &commit, "main", workflow(&[("a", 1_000)]));
    let id = submit();
    run(&server, id, "e-one");
    assert!(logs(&server, id).contains("sent to the server"));
    // Used again at once: still there.
    let id = submit();
    run(&server, id, "e-two");
    let second = logs(&server, id);
    assert!(second.contains("deps from the cache"), "{second}");
    // Then unused for longer than the retention: forgotten.
    std::thread::sleep(Duration::from_secs(3));
    let id = submit();
    run(&server, id, "e-three");
    let third = logs(&server, id);
    assert!(!third.contains("the server keeps"), "{third}");
    assert!(third.contains("deps made"), "{third}");
    let _ = std::fs::remove_dir_all(repo);
}

#[test]
fn the_server_keeps_only_folders_encrypted_with_the_key_of_their_repository() {
    let data = temp("sealed-data");
    let server = start(data.clone());
    let (repo, commit) = quota_repo("sealed-repo");
    let id = submit_text(&server, &repo, &commit, "main", workflow(&[("a", 1_000)]));
    let work = temp("sealed-work");
    let mut agent = runix_runner::Client::new(&server);
    agent
        .register(&protocol::Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: "sealed".into(),
            capacity: 1,
            organisations: Vec::new(),
            profile: runix_runner_agent::detect(&work),
            secret: None,
        })
        .unwrap();
    let assignment = agent.next().unwrap().expect("the job");
    assert_eq!(assignment.task.pipeline, id);
    let key = assignment
        .folders_key
        .clone()
        .expect("a key for its folders");
    assert_eq!(key.0.len(), 64);
    let sealer = runix_secrets::pieces::Sealer::new(&key.0).unwrap();
    // A list of one piece, `bytes`, and what the server answers to it.
    let keep = |bytes: &[u8], sent: bool| {
        let sha256 = runix_artifacts::sha256_of_bytes(bytes);
        if sent {
            agent.upload_bytes(&sha256, bytes.to_vec()).unwrap();
        }
        let list = serde_json::to_vec(&[protocol::SealedPiece {
            name: sealer.name("ab"),
            sha256: sha256.clone(),
            size: bytes.len() as u64,
        }])
        .unwrap();
        let archive = protocol::FolderArchive {
            meta: runix_executor::folders::Meta {
                key: "0123456789abcdef".into(),
                files: Default::default(),
                directories: vec!["deps".into()],
                image: None,
                at: None,
                downloads: None,
            },
            sha256: runix_artifacts::sha256_of_bytes(&list),
            // What the agent says is not what counts.
            size: 1,
            machine: None,
            branch: None,
        };
        agent.upload_bytes(&archive.sha256, list).unwrap();
        (
            sha256,
            archive.clone(),
            agent.keep_folders(assignment.task, &archive),
        )
    };
    // A piece as it is on the machine: refused.
    let (clear, archive, refused) = keep(b"in clear, whatever it is", true);
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("refused (400)"), "{refused}");
    assert!(
        refused.contains("the folders are kept encrypted with the key of their repository"),
        "{refused}"
    );
    // One that was not sent; a file that is no list.
    let (.., refused) = keep(b"never sent", false);
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("refused (409)"), "{refused}");
    let refused = agent
        .keep_folders(
            assignment.task,
            &protocol::FolderArchive {
                sha256: clear.clone(),
                ..archive.clone()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("not the list of them"), "{refused}");
    // Pieces the server still had, each damaged since: asked for again, all at once, as
    // if they had not been sent.
    let pieces: Vec<Vec<u8>> = (0..20u8).map(|i| sealer.seal(&[i; 9]).unwrap()).collect();
    let sha256s: Vec<String> = pieces
        .iter()
        .map(|p| runix_artifacts::sha256_of_bytes(p))
        .collect();
    let list: Vec<protocol::SealedPiece> = (pieces.iter().zip(&sha256s).enumerate())
        .map(|(i, (piece, sha256))| protocol::SealedPiece {
            name: sealer.name(&i.to_string()),
            sha256: sha256.clone(),
            size: piece.len() as u64,
        })
        .collect();
    let list = serde_json::to_vec(&list).unwrap();
    let several = protocol::FolderArchive {
        sha256: runix_artifacts::sha256_of_bytes(&list),
        ..archive.clone()
    };
    agent.upload_bytes(&several.sha256, list).unwrap();
    let send = || {
        for (piece, sha256) in pieces.iter().zip(&sha256s) {
            agent.upload_bytes(sha256, piece.clone()).unwrap();
        }
    };
    send();
    for (piece, sha256) in pieces.iter().zip(&sha256s) {
        let file = data.join("artifacts/blobs").join(&sha256[..2]).join(sha256);
        std::fs::write(file, vec![b'x'; piece.len()]).unwrap();
    }
    assert!(agent.missing(&sha256s).unwrap().is_empty());
    let refused = agent.keep_folders(assignment.task, &several).unwrap_err();
    assert!(refused.to_string().contains("refused (409)"), "{refused}");
    assert_eq!(agent.missing(&sha256s).unwrap().len(), sha256s.len());
    send();
    agent.keep_folders(assignment.task, &several).unwrap();
    // Encrypted with the key of its repository: kept, and found again.
    let sealed = sealer.seal(b"the content").unwrap();
    let (sha256, archive, kept) = keep(&sealed, true);
    kept.unwrap();
    let found = agent
        .folders(assignment.task, "0123456789abcdef")
        .unwrap()
        .expect("kept");
    assert_eq!(found.sha256, archive.sha256);
    assert_eq!(found.size, sealed.len() as u64);
    // The server gives its list and its pieces, and no other file of the store.
    agent
        .folder_file(assignment.task, &found.sha256, 1_000)
        .unwrap();
    let back = agent
        .folder_file(assignment.task, &sha256, found.size)
        .unwrap();
    assert_eq!(sealer.open(&back).unwrap(), b"the content");
    let refused = agent
        .folder_file(assignment.task, &clear, 1_000)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("refused (404)"), "{refused}");
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(work);
    let _ = std::fs::remove_dir_all(repo);
}

/// What the roadmap asks of the cache: a project compiled on one machine, and what it
/// made used again by others, that never ran it.
#[test]
fn what_cargo_built_on_one_machine_is_not_built_again_on_another() {
    let data = temp("cargo-data");
    let server = start(data.clone());
    let repo = temp("cargo-repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("dep/src")).unwrap();
    let write = |file: &str, text: &str| std::fs::write(repo.join(file), text).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ndep = { path = \"dep\" }\n",
    );
    write(
        "dep/Cargo.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write("dep/src/lib.rs", "pub fn answer() -> u32 { 42 }\n");
    write(
        "src/main.rs",
        "fn main() { println!(\"the answer is {}\", dep::answer()); }\n",
    );
    write(".gitignore", "target\n");
    let os = std::env::consts::OS;
    write(
        ".runix/pipeline.yml",
        &format!(
            r#"pipeline:
  name: build
  jobs:
    build:
      runner: {os}
      cache:
        directories: [target]
      # What it prints is read below, whatever this test is run with.
      env:
        CARGO_TERM_COLOR: never
      steps:
        - checkout
        - run: cargo run --offline
"#
        ),
    );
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
    let commit = |message: &str| {
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", message]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "--quiet", "--initial-branch=main"]);
    let one = commit("one");

    let first = run_on(&server, &repo, &one, "c-alpha");
    assert!(first.contains("Compiling dep v0.1.0"), "{first}");
    assert!(first.contains("the answer is 42"), "{first}");
    assert!(first.contains("sent to the server"), "{first}");

    // Another machine, the same commit: nothing is compiled, and nothing sent again but
    // what the run itself wrote.
    let second = run_on(&server, &repo, &one, "c-beta");
    assert!(second.contains("): fetched and decrypted"), "{second}");
    assert!(
        second.contains("files of the project as when they were kept: their dates too"),
        "{second}"
    );
    assert!(!second.contains("Compiling"), "{second}");
    assert!(second.contains("the answer is 42"), "{second}");

    // A change in the program: its dependency is not compiled again, what depends on
    // what changed is; and only the pieces that changed travel.
    write(
        "src/main.rs",
        "fn main() { println!(\"now the answer is {}\", dep::answer()); }\n",
    );
    let two = commit("two");
    let third = run_on(&server, &repo, &two, "c-gamma");
    assert!(!third.contains("Compiling dep"), "{third}");
    assert!(third.contains("Compiling app"), "{third}");
    assert!(third.contains("now the answer is 42"), "{third}");
    assert!(third.contains("sent to the server"), "{third}");

    // One in the dependency: both.
    write("dep/src/lib.rs", "pub fn answer() -> u32 { 43 }\n");
    let three = commit("three");
    let fourth = run_on(&server, &repo, &three, "c-delta");
    assert!(fourth.contains("Compiling dep"), "{fourth}");
    assert!(fourth.contains("now the answer is 43"), "{fourth}");
    let _ = std::fs::remove_dir_all(repo);
}

/// `cache: [cargo, npm]` and a job in a container: what one machine downloaded, another
/// one that has nothing finds, its network cut.
#[test]
fn what_one_machine_downloaded_is_not_downloaded_by_another() {
    let server = start(temp("tools-data"));
    let repo = temp("tools-repo");
    let home = temp("tools-home");
    let write = |file: &str, text: &str| {
        let path = repo.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "api/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nitoa = \"1\"\n",
    );
    write(
        "api/Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"itoa\",\n]\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.19\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"3bd1574e617a9a6c1f8f8181bd7e841e1f20e4277607ef28945765188d6284d4\"\n",
    );
    write(
        "api/src/main.rs",
        "fn main() { println!(\"{} apples\", itoa::Buffer::new().format(3)); }\n",
    );
    write(
        "web/package.json",
        r#"{ "name": "app", "version": "1.0.0", "private": true, "license": "MIT", "dependencies": { "is-number": "6.0.0" } }"#,
    );
    write(
        "web/package-lock.json",
        r#"{ "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": {
  "": { "name": "app", "version": "1.0.0", "license": "MIT", "dependencies": { "is-number": "6.0.0" } },
  "node_modules/is-number": { "version": "6.0.0", "resolved": "https://registry.npmjs.org/is-number/-/is-number-6.0.0.tgz", "integrity": "sha512-Wu1VHeILBK8KAWJUAiSZQX94GmOE45Rg6/538fKwiloUu21KncEkYGPqob2oSZ5mUT73vLGrHQjKw3KMPwfDzg==" }
} }"#,
    );
    let npm = Command::new("npm").arg("--version").output();
    let npm = npm.is_ok_and(|o| o.status.success());
    if !npm {
        eprintln!("skipped the npm part: no npm here");
    }
    let rustup = std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
        let home = std::env::home_dir().unwrap();
        home.join(".rustup").display().to_string()
    });
    let os = std::env::consts::OS;
    let workflow = |alone: bool| {
        format!(
            "pipeline:\n  name: tools\n  jobs:\n    build:\n      runner: {os}\n      cache: {}\n{}      env: {{ HOME: '{}', RUSTUP_HOME: '{rustup}', CARGO_TERM_COLOR: never }}\n      steps:\n        - checkout\n        - run: cd api && cargo run --locked\n{}",
            if npm { "[cargo, npm]" } else { "cargo" },
            if alone {
                "      resources: { network: none }\n"
            } else {
                ""
            },
            home.display(),
            if npm {
                "        - run: cd web && npm ci && ls node_modules\n"
            } else {
                ""
            },
        )
    };
    write(".runix/pipeline.yml", &workflow(false));
    git_in(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "--quiet", "-m", "app"]);
    let commit = git_in(&repo, &["rev-parse", "HEAD"]);

    let first = run_on(&server, &repo, &commit, "t-alpha");
    assert!(first.contains("Compiling itoa v1.0.19"), "{first}");
    assert!(first.contains("3 apples"), "{first}");
    assert!(first.contains("sent to the server"), "{first}");

    let id = submit_text(&server, &repo, &commit, "main", workflow(true));
    let second = run(&server, id, "t-beta");
    if second.contains("not enforced: no network") {
        eprintln!("the network is not cut on this machine: only the logs are read");
    }
    assert!(second.contains("): fetched and decrypted"), "{second}");
    assert!(second.contains("3 apples"), "{second}");
    for never in ["Downloading", "Updating", "Compiling"] {
        assert!(!second.contains(never), "{never}\n{second}");
    }
    assert!(!npm || second.contains("is-number"), "{second}");
    for folder in [repo, home] {
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// What a job downloads under a key the server already has goes to the server too: the
/// first job of that key may have needed nothing of it.
#[test]
fn what_is_downloaded_later_under_the_same_key_is_shared_too() {
    let npm = Command::new("npm").arg("--version").output();
    if !npm.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no npm here");
        return;
    }
    let server = start(temp("later-data"));
    let (repo, home) = (temp("later-repo"), temp("later-home"));
    let workflow = |script: &str, more: &str| {
        format!(
            "pipeline:\n  name: later\n  jobs:\n    build:\n      runner: {}\n      cache: npm\n{more}      env: {{ HOME: '{}' }}\n      steps:\n        - checkout\n        - run: {script}\n",
            std::env::consts::OS,
            home.display()
        )
    };
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    for (file, text) in [
        (
            "package.json",
            r#"{ "name": "app", "version": "1.0.0", "private": true, "license": "MIT", "dependencies": { "is-number": "6.0.0" } }"#,
        ),
        (
            "package-lock.json",
            r#"{ "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": {
  "": { "name": "app", "version": "1.0.0", "license": "MIT", "dependencies": { "is-number": "6.0.0" } },
  "node_modules/is-number": { "version": "6.0.0", "resolved": "https://registry.npmjs.org/is-number/-/is-number-6.0.0.tgz", "integrity": "sha512-Wu1VHeILBK8KAWJUAiSZQX94GmOE45Rg6/538fKwiloUu21KncEkYGPqob2oSZ5mUT73vLGrHQjKw3KMPwfDzg==" }
} }"#,
        ),
        (".runix/pipeline.yml", &workflow("node --version", "")),
    ] {
        std::fs::write(repo.join(file), text).unwrap();
    }
    git_in(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "--quiet", "-m", "app"]);
    let commit = git_in(&repo, &["rev-parse", "HEAD"]);
    let first = run_on(&server, &repo, &commit, "l-alpha");
    assert!(first.contains("sent to the server"), "{first}");

    let install = "npm ci && ls node_modules";
    let later = |more: &str| submit_text(&server, &repo, &commit, "main", workflow(install, more));
    let second = run(&server, later(""), "l-beta");
    assert!(second.contains("is-number"), "{second}");
    assert!(second.contains("sent to the server"), "{second}");
    let alone = later("      resources: { network: none }\n");
    let third = run(&server, alone, "l-gamma");
    assert!(third.contains("): fetched and decrypted"), "{third}");
    assert!(third.contains("is-number"), "{third}");
    assert!(!third.contains("sent to the server"), "{third}");
    for folder in [repo, home] {
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// The folders of a job in a container go from one machine to another too; those of
/// another image stay on the server.
#[test]
fn a_job_in_a_container_finds_the_folders_of_another_machine() {
    if let Err(e) = runix_executor::docker::available() {
        eprintln!("skipped: Docker: {e}");
        return;
    }
    let server = start(temp("boxed-data"));
    let repo = temp("boxed-repo");
    let workflow = |image: &str| {
        format!(
            "pipeline:\n  name: boxed\n  jobs:\n    build:\n      runner: linux\n      container: {image}\n      cache: {{ directories: [deps], key: [deps.lock] }}\n      steps:\n        - run: if [ -f deps/one ]; then echo \"found $(cat deps/one)\"; else mkdir deps && echo made > deps/one; fi\n"
        )
    };
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(repo.join("deps.lock"), "v1\n").unwrap();
    std::fs::write(repo.join(".runix/pipeline.yml"), workflow("alpine:3")).unwrap();
    git_in(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "--quiet", "-m", "app"]);
    let commit = git_in(&repo, &["rev-parse", "HEAD"]);

    let first = run_on(&server, &repo, &commit, "x-alpha");
    assert!(
        first.contains("cache directories: deps kept (key "),
        "{first}"
    );
    assert!(first.contains("sent to the server"), "{first}");
    let second = run_on(&server, &repo, &commit, "x-beta");
    assert!(second.contains("): fetched and decrypted"), "{second}");
    assert!(second.contains("found made"), "{second}");
    assert!(!second.contains("sent to the server"), "{second}");

    let other = submit_text(&server, &repo, &commit, "main", workflow("alpine:3.19.0"));
    let other = run(&server, other, "x-gamma");
    assert!(!other.contains("fetched and decrypted"), "{other}");
    assert!(!other.contains("found made"), "{other}");
    assert!(other.contains("sent to the server"), "{other}");
    let _ = std::fs::remove_dir_all(repo);
}

/// Git in `repo`; what it wrote.
fn git_in(repo: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Only what changed travels, both ways; a piece damaged on a machine comes again.
#[test]
fn only_the_pieces_that_changed_travel_and_a_damaged_one_comes_back() {
    let server = start(temp("pieces-data"));
    let (repo, commit) = quota_repo("pieces-repo");
    let os = std::env::consts::OS;
    let submit = |stamp: &str| {
        let text = format!(
            "pipeline:\n  name: build\n  jobs:\n    build:\n      runner: {os}\n      cache:\n        directories: [deps]\n      steps:\n        - run: mkdir -p deps && if [ ! -f deps/blob ]; then head -c 12000000 /dev/urandom > deps/blob; fi && cksum deps/blob && echo {stamp} > deps/stamp\n"
        );
        submit_text(&server, &repo, &commit, "main", text)
    };
    let (one, two) = (temp("pieces-one"), temp("pieces-two"));
    let line = |log: &str, what: &str| {
        log.lines()
            .find(|l| l.contains(what))
            .unwrap_or_else(|| panic!("no `{what}`: {log}"))
            .to_owned()
    };
    let sum = |log: &str| line(log, " 12000000 deps/blob");

    // All of it goes, then all of it comes.
    let first = run_in(&server, submit("1"), "p-one", &one);
    let sent = line(&first, "sent to the server");
    assert!(sent.contains("(12.0 MB, encrypted"), "{sent}");
    let second = run_in(&server, submit("2"), "p-two", &two);
    let came = line(&second, "fetched and decrypted");
    assert!(came.ends_with("12.0 MB): fetched and decrypted"), "{came}");
    assert_eq!(sum(&first), sum(&second));
    // It changed a few bytes: the last piece.
    let part = |text: &str| -> f64 {
        let (_, rest) = text.split_once("12.0 MB").unwrap();
        let (_, rest) = rest.split_once(", ").unwrap();
        let mut words = rest.split_whitespace();
        let size: f64 = words.next().unwrap().parse().unwrap();
        size * if words.next() == Some("MB") { 1e6 } else { 1e3 }
    };
    let kept = line(&second, "cache directories: deps kept");
    assert!(part(&kept) <= 4_200_000.0, "{kept}");
    let sent = line(&second, "sent to the server");
    assert!(sent.contains(" of it: it had the rest"), "{sent}");
    assert!(part(&sent) <= 4_200_000.0, "{sent}");

    // The first machine gets that piece only.
    let third = run_in(&server, submit("3"), "p-one", &one);
    let came = line(&third, "fetched and decrypted");
    assert!(came.contains(" of it: the rest was here"), "{came}");
    assert!(part(&came) <= 4_200_000.0, "{came}");
    assert_eq!(sum(&first), sum(&third));

    // Every piece of the second machine cut short: all of them come again.
    let mut folders = vec![two.clone()];
    let mut damaged = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.to_string_lossy().contains("/pieces/") {
                std::fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_len(1_000)
                    .unwrap();
                damaged += 1;
            }
        }
    }
    assert!(damaged > 3, "{damaged}");
    let fourth = run_in(&server, submit("4"), "p-two", &two);
    let came = line(&fourth, "fetched and decrypted");
    assert!(came.ends_with("12.0 MB): fetched and decrypted"), "{came}");
    assert_eq!(sum(&first), sum(&fourth));
    for folder in [repo, one, two] {
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[test]
fn a_file_of_the_folders_that_no_copy_can_give_back_is_sent_again() {
    let data = temp("lost-data");
    let server = start(data.clone());
    let repo = temp("lost-repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(repo.join("deps.lock"), "v1\n").unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"pipeline:
  name: build
  jobs:
    build:
      runner: {os}
      cache:
        directories: [deps]
        key: [deps.lock]
      steps:
        - checkout
        - run: if [ -f deps/fetched ]; then echo "deps from the cache"; else mkdir -p deps && cp deps.lock deps/fetched && echo "deps fetched"; fi
"#
        ),
    )
    .unwrap();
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
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "one"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let first = run_on(&server, &repo, &commit, "lost-one");
    assert!(first.contains("sent to the server"), "{first}");

    // Every file of the archive in turn: its list, then its piece.
    let held = || -> Vec<protocol::CacheView> {
        http()
            .get(format!("{server}{}", protocol::CACHES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };
    let place = |sha: &str| data.join("artifacts/blobs").join(&sha[..2]).join(sha);
    for what in ["list", "piece"] {
        let list = held()[0].sha256.clone();
        let pieces: Vec<protocol::SealedPiece> =
            serde_json::from_slice(&std::fs::read(place(&list)).unwrap()).unwrap();
        let lost = if what == "list" {
            &list
        } else {
            &pieces[0].sha256
        };
        let damaged = vec![b'x'; std::fs::metadata(place(lost)).unwrap().len() as usize];
        std::fs::write(place(lost), &damaged).unwrap();
        // A machine that never ran the job: it does the work, and sends what is lost.
        let log = run_on(&server, &repo, &commit, &format!("lost-{what}"));
        assert!(
            log.contains("the folders were not fetched"),
            "{what}: {log}"
        );
        assert!(log.contains("deps fetched"), "{what}: {log}");
        assert!(log.contains("sent to the server"), "{what}: {log}");
        assert_ne!(std::fs::read(place(lost)).ok(), Some(damaged), "{what}");
        assert_eq!(held().len(), 1);
        // The next one gets it.
        let log = run_on(&server, &repo, &commit, &format!("after-{what}"));
        assert!(log.contains("fetched and decrypted"), "{what}: {log}");
        assert!(log.contains("deps from the cache"), "{what}: {log}");
    }
    let alerts = http()
        .get(format!("{server}/api/v1/alerts"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(!alerts.contains("files-lost"), "{alerts}");
    for dir in [data, repo] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// An agent named `name`, with the tag `name`, until it is dropped; what it says.
struct Machine {
    said: Arc<std::sync::Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    run: Option<std::thread::JoinHandle<()>>,
    work: PathBuf,
}

impl Machine {
    fn start(server: &str, name: &str) -> Machine {
        let work = temp(name);
        let said: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.to_owned(),
            token: TOKEN.into(),
            name: name.into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let mut profile = runix_runner_agent::detect(&work);
        profile.tags = vec![name.into()];
        let run = {
            let (said, stop) = (said.clone(), stop.clone());
            std::thread::spawn(move || {
                let say = |text: &str| said.lock().unwrap().push(text.to_owned());
                runix_runner::serve(&config, &profile, &stop, &say).unwrap();
            })
        };
        Machine {
            said,
            stop,
            run: Some(run),
            work,
        }
    }

    fn says(&self, what: &str) -> bool {
        self.said.lock().unwrap().iter().any(|l| l.contains(what))
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.run.take().map(|run| run.join());
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

#[test]
fn the_folders_of_a_job_that_waits_for_another_come_before_it() {
    let server = start_beating(
        temp("ahead-data"),
        runix_api::Retention::default(),
        Duration::from_secs(3),
    );
    let repo = temp("ahead-repo");
    let gate = temp("ahead-gate").join("open");
    let os = std::env::consts::OS;
    let workflow = |build: &str, test: &str, gate: &str| {
        format!(
            r#"pipeline:
  name: ahead
  jobs:
    build:
      runner: {{ os: {os}, labels: [{build}] }}
      steps:
        - run: {gate}
    test:
      runner: {{ os: {os}, labels: [{test}] }}
      depends_on: [build]
      cache:
        directories: [deps]
        key: [deps.lock]
      steps:
        - checkout
        - run: if [ -f deps/fetched ]; then echo "deps from the cache"; else mkdir -p deps && head -c 3000000 /dev/urandom > deps/fetched && echo "deps fetched"; fi
"#
        )
    };
    std::fs::write(repo.join("deps.lock"), "v1\n").unwrap();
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
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "one"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let since = Instant::now();
        while !done() {
            assert!(since.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    // Nothing is kept yet: nobody is told of anything.
    let one = Machine::start(&server, "one");
    let first = submit_text(
        &server,
        &repo,
        &commit,
        "main",
        workflow("one", "one", "echo built"),
    );
    until("the first pipeline", &|| {
        view(&server, first).outcome.is_some()
    });
    let made = log_of(
        &server,
        Task {
            pipeline: first,
            job: 1,
        },
    );
    assert!(made.contains("deps fetched"), "{made}");
    assert!(made.contains("sent to the server"), "{made}");
    assert!(!one.says("before it comes"));

    // The job before it runs on the first machine, for as long as the gate is closed: the
    // machine that will run it, which never did, fetches its folders meanwhile, and
    // another one that may not run it does not.
    let two = Machine::start(&server, "two");
    let three = Machine::start(&server, "three");
    let wait = format!("until [ -e '{}' ]; do sleep 0.1; done", gate.display());
    let second = submit_text(
        &server,
        &repo,
        &commit,
        "main",
        workflow("one", "two", &wait),
    );
    until("the folders", &|| {
        two.says("of the folders it keeps fetched before it comes")
    });
    assert!(two.says("ahead · test: 3.0 MB"), "{:?}", two.said);
    let job = |i: usize| view(&server, second).jobs[i].state.clone();
    assert_eq!(
        (job(0), job(1)),
        (protocol::JobState::Running, protocol::JobState::Queued)
    );
    assert!(!three.says("before it comes"), "{:?}", three.said);
    std::fs::write(&gate, "").unwrap();
    until("the second pipeline", &|| {
        view(&server, second).outcome.is_some()
    });
    let test = log_of(
        &server,
        Task {
            pipeline: second,
            job: 1,
        },
    );
    assert!(
        test.contains("shared cache: 3.0 MB of the folders of this job were fetched while it waited for those before it"),
        "{test}"
    );
    // Nothing more to fetch once it came.
    assert!(!test.contains("fetched and decrypted"), "{test}");
    assert!(test.contains("deps restored"), "{test}");
    assert!(test.contains("deps from the cache"), "{test}");
    drop((one, two, three));
    let _ = std::fs::remove_dir_all(repo);
}
