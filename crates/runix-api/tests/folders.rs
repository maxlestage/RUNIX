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
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        // A machine stopped is soon offline: the next job goes to the next machine.
        offline_after: Duration::from_secs(1),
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
    http()
        .get(format!(
            "{server}{}",
            protocol::log(Task { pipeline, job: 0 })
        ))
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
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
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
        let profile = runix_runner_agent::detect(&work);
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
    let _ = std::fs::remove_dir_all(work);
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
    // On the server, its file is encrypted: not the gzip the machine keeps.
    let held: Vec<protocol::CacheView> = http()
        .get(format!("{server}{}", protocol::CACHES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(held.len(), 1);
    let sha = &held[0].sha256;
    let blob = std::fs::read(data.join("artifacts/blobs").join(&sha[..2]).join(sha)).unwrap();
    assert!(blob.starts_with(b"RUNIXENC1"), "{:?}", &blob[..16]);
    assert!(!blob[..64].windows(2).any(|w| w == [0x1f, 0x8b]));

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
    use sha2::Digest;
    let server = start(temp("sealed-data"));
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
        })
        .unwrap();
    let assignment = agent.next().unwrap().expect("the job");
    assert_eq!(assignment.task.pipeline, id);
    let key = assignment
        .folders_key
        .clone()
        .expect("a key for its folders");
    assert_eq!(key.0.len(), 64);
    let digest = |path: &std::path::Path| -> String {
        sha2::Sha256::digest(std::fs::read(path).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let archive = |file: &std::path::Path| protocol::FolderArchive {
        meta: runix_executor::folders::Meta {
            key: "0123456789abcdef".into(),
            files: Default::default(),
            directories: vec!["deps".into()],
        },
        sha256: digest(file),
        size: 0,
        machine: None,
        branch: None,
    };
    // A gzip as it is on the machine: refused.
    let clear = work.join("clear.tar.gz");
    std::fs::write(&clear, [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 1, 2, 3]).unwrap();
    agent.upload(&digest(&clear), &clear).unwrap();
    let refused = agent
        .keep_folders(assignment.task, &archive(&clear))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("refused (400)"), "{refused}");
    assert!(
        refused.contains("the folders are kept encrypted with the key of their repository"),
        "{refused}"
    );
    // Encrypted with the key of its repository: kept, and found again.
    let sealed = work.join("sealed");
    runix_secrets::files::encrypt(&key.0, &clear, &sealed).unwrap();
    agent.upload(&digest(&sealed), &sealed).unwrap();
    agent
        .keep_folders(assignment.task, &archive(&sealed))
        .unwrap();
    let found = agent
        .folders(assignment.task, "0123456789abcdef")
        .unwrap()
        .expect("kept");
    assert_eq!(found.sha256, digest(&sealed));
    // What the server gives back opens only with that key.
    let back = work.join("back");
    agent
        .folder_file(assignment.task, &found.sha256, &back)
        .unwrap();
    let opened = work.join("opened");
    runix_secrets::files::decrypt(&key.0, &back, &opened).unwrap();
    assert_eq!(
        std::fs::read(&opened).unwrap(),
        std::fs::read(&clear).unwrap()
    );
    assert!(runix_secrets::files::decrypt(&"00".repeat(32), &back, &opened).is_err());
    let _ = std::fs::remove_dir_all(work);
    let _ = std::fs::remove_dir_all(repo);
}
