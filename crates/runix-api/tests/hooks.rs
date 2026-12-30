//! Git webhooks, signed as a forge signs them, for pushes to a real Git repository.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use runix_executor::{Outcome, Status};
use runix_runner::protocol::{self, JobState, PipelineView};
use sha2::Sha256;

const TOKEN: &str = "hooks-test-token-0123456789";
const SECRET: &str = "a-secret-shared-with-the-forge";

fn start(secret: Option<&str>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: secret.map(str::to_owned),
        data: std::env::temp_dir().join(format!("runix-data-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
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

fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256={hex}")
}

/// Sends a webhook; the status and the JSON answer.
fn hook(
    server: &str,
    event: &str,
    body: &serde_json::Value,
    secret: &str,
) -> (u16, serde_json::Value) {
    let body = serde_json::to_vec(body).unwrap();
    let mut response = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", event)
        .header("X-Hub-Signature-256", sign(secret, &body))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    let code = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    (
        code,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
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

struct Repo(PathBuf);

impl Repo {
    fn new(name: &str) -> Repo {
        let dir = std::env::temp_dir().join(format!("runix-hooks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".runix")).unwrap();
        let repo = Repo(dir);
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        self.git(&["add", "."]);
        self.git(&["commit", "--quiet", "-m", "change"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn push(repo: &Repo, reference: &str, after: &str, changed: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "ref": reference,
        "before": "0000000000000000000000000000000000000000",
        "after": after,
        "deleted": false,
        "repository": { "clone_url": repo.path().display().to_string(), "full_name": "acme/app" },
        "commits": [{ "id": after, "added": [], "modified": changed, "removed": [] }],
    })
}

const WORKFLOW: &str = r#"
pipeline:
  name: app
  trigger:
    push:
      branches: [main]
      paths: ['src/**', '.runix/**']
    tag: true
  jobs:
    build:
      runner: {OS}
      steps:
        - checkout
        - run: cat src/lib.txt
    release:
      runner: {OS}
      needs: [build]
      if: tag
      steps:
        - run: echo "release $RUNIX_PIPELINE $RUNIX_TAG by $RUNIX_EVENT of $RUNIX_PROJECT, branch ${RUNIX_BRANCH-none}"
"#;

/// An agent on this machine, until it is dropped.
struct Agent {
    stop: Arc<AtomicBool>,
    serving: Option<std::thread::JoinHandle<()>>,
    work: PathBuf,
}

impl Agent {
    fn new(server: &str, name: &str) -> Agent {
        let work =
            std::env::temp_dir().join(format!("runix-hooks-work-{name}-{}", std::process::id()));
        let stop = Arc::new(AtomicBool::new(false));
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.to_owned(),
            token: TOKEN.into(),
            name: "here".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stopped = stop.clone();
        let serving = std::thread::spawn(move || {
            runix_runner::serve(&config, &profile, &stopped, &|_| {}).unwrap();
        });
        Agent {
            stop,
            serving: Some(serving),
            work,
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let served = self.serving.take().unwrap().join();
        let _ = std::fs::remove_dir_all(&self.work);
        if !std::thread::panicking() {
            served.unwrap();
        }
    }
}

fn log(server: &str, pipeline: u64, job: usize) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(protocol::Task { pipeline, job })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn a_signed_push_starts_the_pipeline_at_that_commit() {
    let server = start(Some(SECRET));
    let repo = Repo::new("push");
    let first = repo.commit(&[
        (
            ".runix/pipeline.yml",
            &WORKFLOW.replace("{OS}", std::env::consts::OS),
        ),
        ("src/lib.txt", "version one\n"),
    ]);

    // The forge checks the hook first.
    let (code, answer) = hook(&server, "ping", &serde_json::json!({ "zen": "hi" }), SECRET);
    assert_eq!((code, answer["pong"].as_bool()), (200, Some(true)));
    // Signed with another secret: refused.
    let body = push(&repo, "refs/heads/main", &first, &["src/lib.txt"]);
    assert_eq!(hook(&server, "push", &body, "not-the-secret").0, 401);

    // A push to main that changes src/: a pipeline.
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(code, 201, "{answer}");
    let id = answer["pipeline"].as_u64().unwrap();
    let v = view(&server, id);
    assert_eq!(v.name, "app");
    assert_eq!(v.source.revision, first);
    // Not a tag: the release job is skipped by its condition.
    assert!(matches!(
        &v.jobs[1].state,
        JobState::Done(Status::Skipped(_))
    ));

    // Pushes that do not start it, with the reason.
    let second = repo.commit(&[("README.md", "docs\n")]);
    let (code, answer) = hook(
        &server,
        "push",
        &push(&repo, "refs/heads/main", &second, &["README.md"]),
        SECRET,
    );
    assert_eq!(code, 200);
    assert!(
        answer["skipped"]
            .as_str()
            .unwrap()
            .contains("no changed file"),
        "{answer}"
    );
    let (_, answer) = hook(
        &server,
        "push",
        &push(&repo, "refs/heads/feature", &second, &["src/lib.txt"]),
        SECRET,
    );
    assert!(
        answer["skipped"].as_str().unwrap().contains("feature"),
        "{answer}"
    );
    let mut deleted = push(&repo, "refs/heads/main", &second, &[]);
    deleted["deleted"] = serde_json::Value::Bool(true);
    let (code, answer) = hook(&server, "push", &deleted, SECRET);
    assert_eq!(code, 200, "{answer}");
    let why = answer["skipped"].as_str().unwrap();
    assert!(why.contains("no `branch_deleted:` takes `main`"), "{why}");

    // A tag: the release job runs too.
    repo.git(&["tag", "v1.0.0"]);
    let (code, answer) = hook(
        &server,
        "push",
        &push(&repo, "refs/tags/v1.0.0", &second, &[]),
        SECRET,
    );
    assert_eq!(code, 201, "{answer}");
    let tagged = answer["pipeline"].as_u64().unwrap();
    assert_eq!(view(&server, tagged).jobs[1].state, JobState::Queued);

    // An agent runs them, from the repository at the pushed commits.
    let _agent = Agent::new(&server, "push");
    let start = Instant::now();
    while view(&server, id).outcome.is_none() || view(&server, tagged).outcome.is_none() {
        assert!(start.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(view(&server, id).outcome, Some(Outcome::Passed));
    let v = view(&server, tagged);
    assert_eq!(v.outcome, Some(Outcome::Passed));
    assert_eq!(v.jobs[1].state, JobState::Done(Status::Passed));
    let log = log(&server, id, 0);
    assert!(log.contains("version one"), "{log}");
    let released = self::log(&server, tagged, 1);
    let project = runix_auth::project_of(&repo.path().display().to_string());
    let wanted = format!("release app v1.0.0 by tag of {project}, branch none");
    assert!(released.contains(&wanted), "{released}");
}

/// The push that makes a branch, and the end of one, which runs what the default branch has.
#[test]
fn a_branch_made_or_removed_starts_its_pipelines() {
    let server = start(Some(SECRET));
    let repo = Repo::new("branches");
    let workflow = format!(
        "pipeline:\n  name: branches\n  trigger:\n    push: {{ branches: ['feature/*'] }}\n    branch_created: {{ branches: ['feature/*'] }}\n    branch_deleted: {{ branches: ['feature/*'] }}\n    pull_request: true\n  jobs:\n    review:\n      runner: {os}\n      if: event == \"pull_request\"\n      steps: [{{ run: 'echo \"$RUNIX_BRANCH, #$RUNIX_PULL_REQUEST into $RUNIX_TARGET_BRANCH\"' }}]\n    make:\n      runner: {os}\n      if: event == \"branch_created\"\n      steps: [{{ run: echo made }}]\n    test:\n      runner: {os}\n      if: event == \"push\"\n      steps: [{{ run: echo tested }}]\n    clean:\n      runner: {os}\n      if: event == \"branch_deleted\"\n      steps: [{{ run: 'echo \"clean $RUNIX_DELETED_BRANCH: $RUNIX_BRANCH\"' }}]\n",
        os = std::env::consts::OS
    );
    let head = repo.commit(&[(".runix/pipeline.yml", &workflow)]);
    repo.git(&["branch", "feature/a"]);
    let _agent = Agent::new(&server, "branches");
    let zeros = "0".repeat(40);
    let started = |id: &str, body: &serde_json::Value| {
        let headers = [("X-GitHub-Event", "push"), ("X-GitHub-Delivery", id)];
        told(&server, &headers, body)
    };
    // The only job of it that runs, and its log.
    let ran = |answer: &serde_json::Value| {
        let id = answer["pipeline"]
            .as_u64()
            .unwrap_or_else(|| panic!("{answer}"));
        let began = Instant::now();
        while view(&server, id).outcome.is_none() {
            assert!(began.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        let v = view(&server, id);
        let ran: Vec<usize> = (0..v.jobs.len())
            .filter(|j| v.jobs[*j].state == JobState::Done(Status::Passed))
            .collect();
        assert_eq!(ran.len(), 1, "{:?}", v.jobs);
        (v.jobs[ran[0]].id.clone(), log(&server, id, ran[0]), v)
    };

    let mut made = push(&repo, "refs/heads/feature/a", &head, &[]);
    let (code, answer) = started("1", &made);
    assert_eq!(code, 201, "{answer}");
    assert_eq!(ran(&answer).0, "make");
    // The next push to it is only a push.
    made["before"] = head.clone().into();
    let (code, answer) = started("2", &made);
    assert_eq!(code, 201, "{answer}");
    assert_eq!(ran(&answer).0, "test");

    // Removed: at the default branch, told which one it was; once for a delivery.
    repo.git(&["branch", "-D", "feature/a"]);
    let gone = |reference: &str| {
        let mut gone = push(&repo, reference, &zeros, &[]);
        gone["before"] = head.clone().into();
        gone["deleted"] = true.into();
        gone["commits"] = serde_json::json!([]);
        gone
    };
    let (code, answer) = started("3", &gone("refs/heads/feature/a"));
    assert_eq!(code, 201, "{answer}");
    let (job, said, v) = ran(&answer);
    assert_eq!(job, "clean");
    assert!(said.contains("clean feature/a: main"), "{said}");
    assert_eq!(
        (v.source.revision, v.branch.as_deref()),
        (head.clone(), Some("main"))
    );
    let (code, again) = started("3", &gone("refs/heads/feature/a"));
    assert_eq!(
        (code, &again["pipeline"]),
        (200, &answer["pipeline"]),
        "{again}"
    );

    // A pull request knows its number, and both branches.
    let body = pull_request(&repo, &repo, "topic", &head);
    let headers = [
        ("X-GitHub-Event", "pull_request"),
        ("X-GitHub-Delivery", "pr"),
    ];
    let (code, answer) = told(&server, &headers, &body);
    assert_eq!(code, 201, "{answer}");
    let (job, said, _) = ran(&answer);
    assert_eq!(job, "review");
    let number = &body["pull_request"]["number"];
    assert!(
        said.contains(&format!("topic, #{number} into main")),
        "{said}"
    );

    // Another branch, one of a merge queue, a tag: nothing starts.
    for (id, reference, why) in [
        (
            "4",
            "refs/heads/other",
            "no `branch_deleted:` takes `other`",
        ),
        ("5", "refs/heads/gh-readonly-queue/main/pr-7-abc", "deleted"),
        ("6", "refs/tags/v1", "the tag was deleted"),
    ] {
        let (code, answer) = started(id, &gone(reference));
        assert_eq!(code, 200, "{answer}");
        assert!(answer.to_string().contains(why), "{answer}");
        assert!(answer["pipeline"].is_null(), "{answer}");
    }
}

#[test]
fn hooks_are_refused_without_a_secret_and_errors_are_explained() {
    let off = start(None);
    let repo = Repo::new("errors");
    let commit = repo.commit(&[("src/lib.txt", "no workflow here\n")]);
    let body = push(&repo, "refs/heads/main", &commit, &["src/lib.txt"]);
    assert_eq!(hook(&off, "push", &body, SECRET).0, 404);

    let server = start(Some(SECRET));
    // No workflow in the repository at that commit.
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(code, 422);
    assert!(
        answer.as_str().unwrap().contains(".runix/pipeline.yml"),
        "{answer}"
    );
    // An invalid workflow: every problem.
    let bad = repo.commit(&[(".runix/pipeline.yml", "jobs:\n  a:\n    needs: [ghost]\n")]);
    let (code, answer) = hook(
        &server,
        "push",
        &push(&repo, "refs/heads/main", &bad, &[]),
        SECRET,
    );
    assert_eq!(code, 422);
    assert!(answer.as_str().unwrap().contains("ghost"), "{answer}");
    // Not a commit hash.
    let (code, _) = hook(
        &server,
        "push",
        &push(&repo, "refs/heads/main", "--upload-pack=evil", &[]),
        SECRET,
    );
    assert_eq!(code, 422);
    // Other events are acknowledged, not handled.
    assert!(hook(&server, "issues", &serde_json::json!({}), SECRET).1["ignored"].is_string());
}

#[test]
fn a_push_runs_only_the_jobs_of_the_packages_it_touches() {
    let server = start(Some(SECRET));
    let repo = Repo::new("monorepo");
    let os = std::env::consts::OS;
    let first = repo.commit(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        ("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\n"),
        ("crates/core/src/lib.rs", ""),
        ("crates/api/Cargo.toml", "[package]\nname = \"api\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { path = \"../core\" }\n"),
        ("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n"),
        (
            ".runix/pipeline.yml",
            &format!(
                "jobs:\n  api:\n    runner: {os}\n    packages: [api]\n    steps:\n      - run: 'true'\n  cli:\n    runner: {os}\n    packages: [cli]\n    steps:\n      - run: 'true'\n"
            ),
        ),
    ]);
    // An ordinary push that changes core: api depends on it, cli does not.
    let second = repo.commit(&[("crates/core/src/lib.rs", "pub fn x() {}\n")]);
    let mut body = push(
        &repo,
        "refs/heads/main",
        &second,
        &["crates/core/src/lib.rs"],
    );
    body["before"] = serde_json::Value::String(first.clone());
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(code, 201, "{answer}");
    assert_eq!(answer["affected"]["dependents"], serde_json::json!(["api"]));
    let v = view(&server, answer["pipeline"].as_u64().unwrap());
    assert_eq!(v.jobs[0].state, JobState::Queued);
    assert_eq!(
        v.jobs[1].state,
        JobState::Done(Status::Skipped(
            "not affected: no change touches cli".into()
        ))
    );

    // A forced push: what changed is not known, every job runs.
    body["forced"] = serde_json::Value::Bool(true);
    let (_, answer) = hook(&server, "push", &body, SECRET);
    assert!(answer["affected"]["all"].is_string(), "{answer}");
    let v = view(&server, answer["pipeline"].as_u64().unwrap());
    assert!(v.jobs.iter().all(|j| j.state == JobState::Queued), "{v:?}");
}

fn pipelines(server: &str) -> usize {
    http()
        .get(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json::<Vec<PipelineView>>()
        .unwrap()
        .len()
}

#[test]
fn skip_ci_in_the_message_of_the_commit_pushed_starts_no_pipeline() {
    let server = start(Some(SECRET));
    let repo = Repo::new("skip");
    let commit = repo.commit(&[
        (
            ".runix/pipeline.yml",
            &WORKFLOW.replace("{OS}", std::env::consts::OS),
        ),
        ("src/lib.txt", "version one\n"),
    ]);
    // GitHub: the message of `head_commit`.
    for (message, why) in [
        ("Fix the docs [skip ci]", "[skip ci] in the commit message"),
        ("Typo\n\n[CI SKIP]", "[ci skip] in the commit message"),
        ("Draft [no ci]", "[no ci] in the commit message"),
        (
            "Docs\n\nskip-checks: true",
            "skip-checks: true in the commit message",
        ),
    ] {
        let mut body = push(&repo, "refs/heads/main", &commit, &["src/lib.txt"]);
        body["head_commit"] = serde_json::json!({ "id": commit, "message": message });
        let (code, answer) = hook(&server, "push", &body, SECRET);
        assert_eq!(code, 200, "{answer}");
        assert_eq!(answer["skipped"].as_str(), Some(why), "{answer}");
        assert_eq!(answer["commit"].as_str(), Some(commit.as_str()));
    }
    // Gitea, Forgejo: the message of the commit pushed, among its commits.
    let mut body = push(&repo, "refs/heads/main", &commit, &["src/lib.txt"]);
    body["commits"][0]["message"] = serde_json::json!("Only the changelog [skip runix]");
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(
        (code, answer["skipped"].as_str()),
        (200, Some("[skip runix] in the commit message"))
    );
    assert_eq!(pipelines(&server), 0);
    // Without them: the pipeline starts.
    let mut body = push(&repo, "refs/heads/main", &commit, &["src/lib.txt"]);
    body["head_commit"] = serde_json::json!({ "id": commit, "message": "Skip nothing" });
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(code, 201, "{answer}");
    assert_eq!(pipelines(&server), 1);
}

/// A pull request of GitHub, from `head` (a branch of `from`) into `main` of `repo`.
fn pull_request(repo: &Repo, from: &Repo, head: &str, sha: &str) -> serde_json::Value {
    let side = |r: &Repo, name: &str| serde_json::json!({ "clone_url": r.0.display().to_string(), "full_name": name });
    serde_json::json!({
        "action": "opened",
        "number": 7,
        "pull_request": {
            "number": 7,
            "head": { "ref": head, "sha": sha, "repo": side(from, "fork/app") },
            "base": { "ref": "main", "sha": "0", "repo": side(repo, "acme/app") },
        },
        "repository": side(repo, "acme/app"),
    })
}

#[test]
fn a_pull_request_runs_only_what_its_changes_touch() {
    let server = start(Some(SECRET));
    let repo = Repo::new("pr-changes");
    let os = std::env::consts::OS;
    repo.commit(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        ("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\n"),
        ("crates/core/src/lib.rs", ""),
        ("crates/api/Cargo.toml", "[package]\nname = \"api\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { path = \"../core\" }\n"),
        ("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n"),
        ("README.md", "app\n"),
        (
            ".runix/pipeline.yml",
            &format!(
                "pipeline:\n  name: app\n  trigger:\n    pull_request:\n      paths: ['crates/**']\n  jobs:\n    api:\n      runner: {os}\n      packages: [api]\n      steps:\n        - run: 'true'\n    cli:\n      runner: {os}\n      packages: [cli]\n      steps:\n        - run: 'true'\n"
            ),
        ),
    ]);
    // A fork of it, whose branches move on from there.
    let fork = Repo::new("pr-changes-fork");
    fork.git(&["pull", "--quiet", &repo.0.display().to_string(), "main"]);

    // The docs only: `paths:` keeps the pull request from starting.
    fork.git(&["checkout", "--quiet", "-b", "docs"]);
    let docs = fork.commit(&[("README.md", "app, documented\n")]);
    let (code, answer) = hook(
        &server,
        "pull_request",
        &pull_request(&repo, &fork, "docs", &docs),
        SECRET,
    );
    assert_eq!(code, 200, "{answer}");
    assert_eq!(
        answer["skipped"],
        "a pull request into `main` does not start this pipeline"
    );

    // Core, in two commits, while `main` moved on with something else: only what the
    // pull request changes counts, so api runs and cli does not.
    fork.git(&["checkout", "--quiet", "-b", "core", "main"]);
    fork.commit(&[("crates/core/src/lib.rs", "pub fn x() {}\n")]);
    let core = fork.commit(&[("crates/core/src/more.rs", "pub fn y() {}\n")]);
    repo.commit(&[("crates/cli/src/main.rs", "fn main() {}\n")]);
    let (code, answer) = hook(
        &server,
        "pull_request",
        &pull_request(&repo, &fork, "core", &core),
        SECRET,
    );
    assert_eq!(code, 201, "{answer}");
    assert_eq!(answer["affected"]["dependents"], serde_json::json!(["api"]));
    let v = view(&server, answer["pipeline"].as_u64().unwrap());
    assert_eq!(v.jobs[0].state, JobState::Queued);
    assert_eq!(
        v.jobs[1].state,
        JobState::Done(Status::Skipped(
            "not affected: no change touches cli".into()
        ))
    );

    // A branch that shares no commit with `main`: its changes are not known, so every
    // path and every job counts.
    fork.git(&["checkout", "--quiet", "--orphan", "alone"]);
    let alone = fork.commit(&[("crates/cli/src/lib.rs", "")]);
    let (code, answer) = hook(
        &server,
        "pull_request",
        &pull_request(&repo, &fork, "alone", &alone),
        SECRET,
    );
    assert_eq!(code, 201, "{answer}");
    assert!(answer["affected"]["all"].is_string(), "{answer}");
}

/// GitHub merges the pull requests of its queue on a branch of its own, and waits for the
/// checks of that commit before it merges them for good.
#[test]
fn a_merge_queue_is_given_its_checks() {
    let server = start(Some(SECRET));
    let repo = Repo::new("queue");
    let os = std::env::consts::OS;
    repo.commit(&[
        ("src/lib.txt", "one\n"),
        (
            ".runix/pipeline.yml",
            &format!(
                "pipeline:\n  trigger:\n    push:\n      branches: [main]\n    pull_request:\n      branches: [main]\n      paths: [\"src/**\"]\n  jobs:\n    test:\n      runner: {os}\n      steps:\n        - run: 'true'\n    title:\n      runner: {os}\n      if: event == \"pull_request\"\n      steps:\n        - run: 'true'\n"
            ),
        ),
    ]);
    let queued = |target: &str, message: &str| {
        let name = format!("gh-readonly-queue/{target}/pr-7-79a1c0");
        repo.git(&["checkout", "--quiet", "-B", &name, "main"]);
        let merged = repo.commit(&[("README.md", message)]);
        let mut body = push(
            &repo,
            &format!("refs/heads/{name}"),
            &merged,
            &["README.md"],
        );
        body["head_commit"] = serde_json::json!({ "id": merged, "message": message });
        body["created"] = true.into();
        let (code, answer) = hook(&server, "push", &body, SECRET);
        repo.git(&["checkout", "--quiet", "main"]);
        (code, answer, name, merged)
    };
    // Whatever changed, and whatever its message says: its check is waited for.
    let (code, answer, name, merged) = queued("main", "Merge pull request #7 [skip ci]");
    assert_eq!(code, 201, "{answer}");
    let v = view(&server, answer["pipeline"].as_u64().unwrap());
    assert_eq!(v.branch.as_deref(), Some(name.as_str()));
    assert_eq!(v.source.revision, merged);
    assert_eq!(v.jobs[0].state, JobState::Queued);
    assert!(
        matches!(v.jobs[1].state, JobState::Done(Status::Skipped(_))),
        "{v:?}"
    );
    // That of a branch whose pull requests start nothing.
    let (code, answer, ..) = queued("dev", "Merge pull request #7");
    assert_eq!(code, 200, "{answer}");
    assert_eq!(
        answer["skipped"],
        "a pull request into `dev` does not start this pipeline"
    );
}

/// A release published at the forge starts the workflows that say `release: true`, at the
/// commit of its tag: whatever the forge says of it, and once.
#[test]
fn a_release_published_starts_the_pipeline_at_the_commit_of_its_tag() {
    let server = start(Some(SECRET));
    let repo = Repo::new("release");
    let os = std::env::consts::OS;
    let workflow = |trigger: &str| {
        format!(
            "pipeline:\n  name: publish\n  trigger:\n    {trigger}\n  jobs:\n    publish:\n      runner: {os}\n      if: event == \"release\" && tag == \"v1.0.0\"\n      steps:\n        - run: 'true'\n"
        )
    };
    let tagged = repo.commit(&[(".runix/pipeline.yml", &workflow("release: true"))]);
    // An annotated tag: an object of its own, that points to the commit.
    repo.git(&["tag", "-a", "v1.0.0", "-m", "the first"]);
    let after = repo.commit(&[("README.md", "later\n")]);
    let url = repo.path().display().to_string();
    let github = |action: &str, tag: &str| {
        serde_json::json!({
            "action": action,
            "release": { "tag_name": tag, "target_commitish": "main", "draft": false, "prerelease": false },
            "repository": { "clone_url": url, "full_name": "acme/app" },
        })
    };
    let gitlab = |action: &str| {
        serde_json::json!({
            "object_kind": "release", "action": action, "tag": "v1.0.0", "commit": { "id": tagged },
            "project": { "id": 7, "path_with_namespace": "acme/app", "git_http_url": url, "web_url": "http://gitlab.test/acme/app" },
        })
    };
    let started = [
        (
            [("X-GitHub-Event", "release"), ("X-GitHub-Delivery", "r-1")],
            github("published", "v1.0.0"),
        ),
        (
            [("X-Gitea-Event", "release"), ("X-Gitea-Delivery", "r-2")],
            github("published", "v1.0.0"),
        ),
        (
            [("X-Gitlab-Event", "Release Hook"), ("webhook-id", "r-3")],
            gitlab("create"),
        ),
    ];
    for (headers, body) in &started {
        let (code, answer) = told(&server, headers, body);
        assert_eq!(code, 201, "{answer}");
        let v = view(&server, answer["pipeline"].as_u64().unwrap());
        assert_eq!(
            (v.source.revision.as_str(), v.branch),
            (tagged.as_str(), None)
        );
        assert_eq!(v.jobs[0].state, JobState::Queued);
        // Sent again: the same one.
        let (code, again) = told(&server, headers, body);
        assert_eq!(
            (code, &again["pipeline"]),
            (200, &answer["pipeline"]),
            "{again}"
        );
    }
    // A draft, a release changed or removed: nothing. A tag that is not there: said.
    let of_github = [("X-GitHub-Event", "release")];
    for action in ["created", "edited", "deleted"] {
        let (code, answer) = told(&server, &of_github, &github(action, "v1.0.0"));
        assert_eq!(
            (code, answer["ignored"].is_string()),
            (200, true),
            "{answer}"
        );
    }
    let (code, answer) = told(
        &server,
        &[("X-Gitlab-Event", "Release Hook")],
        &gitlab("update"),
    );
    assert_eq!(
        (code, answer["ignored"].is_string()),
        (200, true),
        "{answer}"
    );
    let (code, answer) = told(&server, &of_github, &github("published", "v9"));
    assert_eq!(code, 422, "{answer}");
    assert!(answer.to_string().contains("no tag v9 in "), "{answer}");
    // The push of the tag itself is not for it, nor a release for one that does not say so.
    let mut body = push(&repo, "refs/tags/v1.0.0", &tagged, &[]);
    body["created"] = true.into();
    let (code, answer) = told(&server, &[("X-GitHub-Event", "push")], &body);
    assert_eq!(code, 200, "{answer}");
    assert_ne!(after, tagged);
    repo.commit(&[(".runix/pipeline.yml", &workflow("tag: true"))]);
    repo.git(&["tag", "v2"]);
    let (code, answer) = told(&server, &of_github, &github("published", "v2"));
    assert_eq!(code, 200, "{answer}");
    let why = "the trigger has no `release: true`: that of `v2` does not start it";
    assert_eq!(answer["skipped"], why);
    assert_eq!(pipelines(&server), 3);
}

/// The files a workflow includes are read with it: those of its repository at its commit,
/// those of another at the tag it says; nowhere else for a pull request from a fork.
#[test]
fn a_workflow_has_the_files_it_includes() {
    let server = start(Some(SECRET));
    let os = std::env::consts::OS;
    let shared = Repo::new("shared");
    let one = format!(
        "include: base.yml\ntemplates:\n  rust:\n    extends: base\n    env: {{ FROM: v1 }}\njobs: {{}}\n# {os}\n"
    );
    shared.commit(&[
        ("rust.yml", &one),
        (
            "base.yml",
            &format!("templates:\n  base:\n    runner: {os}\n"),
        ),
    ]);
    shared.git(&["tag", "v1"]);
    // Moved on since: the tag is what is asked for.
    shared.commit(&[("rust.yml", "jobs: [")]);
    let repo = Repo::new("includes");
    let from = shared.path().display().to_string();
    let main = |file: &str| {
        format!(
            "include:\n  - {file}\n  - {{ repository: \"{from}\", ref: v1, file: rust.yml }}\npipeline:\n  trigger: {{ push: {{}}, pull_request: true }}\n  jobs:\n    test:\n      extends: rust\n      steps: [{{ run: test }}]\n"
        )
    };
    let lint = "jobs:\n  lint:\n    extends: rust\n    steps: [{ run: lint }]\n";
    let commit = repo.commit(&[
        (".runix/pipeline.yml", &main("ci/lint.yml")),
        ("ci/lint.yml", lint),
    ]);
    let body = push(&repo, "refs/heads/main", &commit, &["ci/lint.yml"]);
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(code, 201, "{answer}");
    let v = view(&server, answer["pipeline"].as_u64().unwrap());
    let names: Vec<&str> = v.jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(names, ["lint", "test"]);

    // Submitted without them: the server reads them where the source is, on its branch too.
    let submit = |path: &str, revision: &str| {
        let mut response = http()
            .post(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(serde_json::json!({
                "workflow": main("ci/lint.yml"),
                "source": { "repository": repo.path(), "revision": revision },
            }))
            .unwrap();
        let text = response.body_mut().read_to_string().unwrap();
        let said = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
        (response.status().as_u16(), said)
    };
    let (code, said) = submit(protocol::PIPELINES, "main");
    assert_eq!((code, said["jobs"].as_u64()), (200, Some(2)), "{said}");
    let (code, said) = submit("/api/v1/pipelines/simulate", &commit);
    assert_eq!(
        (code, said["jobs"].as_array().map(Vec::len)),
        (200, Some(2)),
        "{said}"
    );
    let (code, said) = submit(protocol::PIPELINES, "gone");
    assert_eq!(code, 422, "{said}");
    assert!(
        said.to_string()
            .contains("the files it includes cannot be read"),
        "{said}"
    );

    // One that is not there: said, and no pipeline.
    let before = pipelines(&server);
    let commit = repo.commit(&[(".runix/pipeline.yml", &main("ci/gone.yml"))]);
    let body = push(&repo, "refs/heads/main", &commit, &["ci/lint.yml"]);
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(code, 422, "{answer}");
    let why = format!("include: ci/gone.yml: the repository has no such file at {commit}");
    assert!(answer.to_string().contains(&why), "{answer}");
    // What only the machine of the server would reach is not asked for.
    let commit = repo.commit(&[(
        ".runix/pipeline.yml",
        "include: { repository: \"http://127.0.0.1:1/x\", file: a.yml }\npipeline: { trigger: { push: {} }, jobs: {} }\n",
    )]);
    let body = push(&repo, "refs/heads/main", &commit, &["ci/lint.yml"]);
    let (code, answer) = hook(&server, "push", &body, SECRET);
    assert_eq!(code, 422, "{answer}");
    assert!(
        answer
            .to_string()
            .contains("another host is reached over HTTPS or SSH"),
        "{answer}"
    );
    assert_eq!(pipelines(&server), before);
}

/// One workflow for all the repositories of a team: what each is written in, from the files
/// at its root, decides of its jobs, and of whether a push starts it.
#[test]
fn a_workflow_goes_by_the_language_of_the_project() {
    let server = start(Some(SECRET));
    let os = std::env::consts::OS;
    let workflow = |languages: &str| {
        format!(
            "pipeline:\n  trigger: {{ push: true, manual: true, languages: [{languages}] }}\n  jobs:\n    rust:\n      runner: {os}\n      if: language == \"rust\"\n      steps: [{{ run: 'true' }}]\n    node:\n      runner: {os}\n      if: language == \"node\"\n      steps: [{{ run: 'true' }}]\n"
        )
    };
    let states = |id: &serde_json::Value| -> Vec<bool> {
        let v = view(&server, id.as_u64().unwrap());
        v.jobs.iter().map(|j| j.state == JobState::Queued).collect()
    };
    let repo = Repo::new("language");
    let all = workflow("");
    let commit = repo.commit(&[
        (".runix/pipeline.yml", all.as_str()),
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        ),
        ("web/package.json", "{}"),
    ]);
    let pushed = |commit: &str| {
        let body = push(&repo, "refs/heads/main", commit, &["Cargo.toml"]);
        hook(&server, "push", &body, SECRET)
    };
    let (code, answer) = pushed(&commit);
    assert_eq!(code, 201, "{answer}");
    assert_eq!(states(&answer["pipeline"]), [true, false], "rust only");

    // Submitted, or simulated: the server looks at the repository too.
    let submit = |path: &str, revision: &str| -> serde_json::Value {
        let mut response = http()
            .post(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(serde_json::json!({
                "workflow": all,
                "source": { "repository": repo.path(), "revision": revision },
            }))
            .unwrap();
        response.body_mut().read_json().unwrap()
    };
    let said = submit(protocol::PIPELINES, "main");
    assert_eq!(states(&said["pipeline"]), [true, false], "{said}");
    let said = submit("/api/v1/pipelines/simulate", &commit).to_string();
    assert!(
        said.contains("skipped: ") && said.contains("node"),
        "{said}"
    );
    // Out of reach: when in doubt, everything runs.
    let said = submit(protocol::PIPELINES, "gone");
    assert_eq!(states(&said["pipeline"]), [true, true], "{said}");

    // Its trigger is for others: the push says why, and somebody still starts it.
    let commit = repo.commit(&[(".runix/pipeline.yml", workflow("swift, go").as_str())]);
    let (code, answer) = pushed(&commit);
    assert_eq!(code, 200, "{answer}");
    let why = answer["skipped"].as_str().unwrap_or_default();
    assert!(
        why.contains("for projects of [swift, go]") && why.ends_with("say rust"),
        "{answer}"
    );
    let mut started = http()
        .post(format!("{server}/api/v1/pipelines/start"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "repository": repo.path(), "ref": "main" }))
        .unwrap();
    let said: serde_json::Value = started.body_mut().read_json().unwrap();
    assert_eq!(states(&said["pipeline"]), [true, false], "{said}");
}

/// Started by hand and by another system, at a branch or a tag, with its parameters.
#[test]
fn a_pipeline_is_started_with_its_parameters() {
    let server = start(Some(SECRET));
    let os = std::env::consts::OS;
    let repo = Repo::new("start");
    let workflow = |trigger: &str| {
        format!(
            "parameters:\n  target: {{ options: [staging, production], default: staging }}\n  dry_run: true\n  version: {{ description: The version to publish }}\npipeline:\n  name: ship\n  trigger: {{ {trigger} }}\n  jobs:\n    ship:\n      runner: {os}\n      if: event != \"push\" && !parameters.dry_run\n      env: {{ WHERE: \"${{{{ parameters.target }}}}\" }}\n      steps: [{{ run: 'true' }}]\n"
        )
    };
    let tagged = repo.commit(&[(
        ".runix/pipeline.yml",
        &workflow("manual: true, webhook: true"),
    )]);
    repo.git(&["tag", "-a", "v1", "-m", "one"]);
    let head = repo.commit(&[("README.md", "later\n")]);
    let post = |path: &str, token: &str, key: &str, body: &serde_json::Value| {
        let mut response = http()
            .post(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", key)
            .send_json(body)
            .unwrap();
        let text = response.body_mut().read_to_string().unwrap();
        let said = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
        (response.status().as_u16(), said)
    };
    let asked = |reference: Option<&str>, parameters: serde_json::Value| {
        let mut body = serde_json::json!({ "repository": repo.path(), "parameters": parameters });
        if let Some(reference) = reference {
            body["ref"] = reference.into();
        }
        body
    };
    let start = |key: &str, body: &serde_json::Value| post(protocol::START, TOKEN, key, body);

    // At its default branch, then at a tag: asked again with the same key, the same one.
    let all = serde_json::json!({ "version": "1.2", "dry_run": false, "target": "production" });
    let (code, said) = start("one", &asked(None, all.clone()));
    assert_eq!((code, said["jobs"].as_u64()), (200, Some(1)), "{said}");
    let id = said["pipeline"].as_u64().unwrap();
    let v = view(&server, id);
    assert_eq!(
        (v.source.revision.as_str(), v.branch.as_deref()),
        (head.as_str(), Some("main"))
    );
    assert_eq!(v.jobs[0].state, JobState::Queued);
    assert_eq!(v.parameters["target"], "production");
    assert_eq!(v.parameters["dry_run"], "false");
    let (_, again) = start("one", &asked(None, all));
    assert_eq!(again["pipeline"].as_u64(), Some(id));
    let (code, said) = start(
        "two",
        &asked(Some("v1"), serde_json::json!({ "version": "1.2" })),
    );
    assert_eq!(code, 200, "{said}");
    let v = view(&server, said["pipeline"].as_u64().unwrap());
    assert_eq!(
        (v.source.revision.as_str(), v.branch),
        (tagged.as_str(), None)
    );
    // `dry_run`, by default.
    assert!(
        matches!(v.jobs[0].state, JobState::Done(Status::Skipped(_))),
        "{:?}",
        v.jobs[0]
    );
    let made = pipelines(&server);

    // What is wrong is said, and starts nothing.
    for (reference, parameters, why) in [
        (
            None,
            serde_json::json!({}),
            "parameter `version` (The version to publish) has no value, and no default",
        ),
        (
            None,
            serde_json::json!({ "version": "1", "target": "prod" }),
            "it is one of staging, production, not `prod`",
        ),
        (
            None,
            serde_json::json!({ "version": "1", "dryrun": true }),
            "`dryrun` is not a parameter (target, dry_run, version)",
        ),
        (
            Some("gone"),
            serde_json::json!({ "version": "1" }),
            "no branch and no tag gone in ",
        ),
        (
            Some("--upload-pack=x"),
            serde_json::json!({ "version": "1" }),
            "no branch and no tag ",
        ),
    ] {
        let (code, said) = start("wrong", &asked(reference, parameters));
        assert_eq!(code, 422, "{said}");
        assert!(said.to_string().contains(why), "{said}");
    }
    let (code, said) = post(
        protocol::START,
        "not-a-token",
        "x",
        &asked(None, serde_json::json!({ "version": "1" })),
    );
    assert_eq!(code, 401, "{said}");

    // Another system, with the secret of the webhooks: once for each name of a delivery.
    let system = |id: &str| {
        [("X-Runix-Event", "start"), ("X-Runix-Delivery", id)].map(|(a, b)| (a, b.to_owned()))
    };
    let send = |id: &str, body: &serde_json::Value| {
        let headers = system(id);
        let headers = headers.each_ref().map(|(a, b)| (*a, b.as_str()));
        told(&server, &headers, body)
    };
    let body = asked(
        Some("refs/heads/main"),
        serde_json::json!({ "version": "2" }),
    );
    let (code, said) = send("s-1", &body);
    assert_eq!(code, 201, "{said}");
    let id = said["pipeline"].as_u64();
    let (code, said) = send("s-1", &body);
    assert_eq!((code, said["pipeline"].as_u64()), (200, id), "{said}");
    let mut unsigned = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-Runix-Event", "start")
        .header(
            "X-Hub-Signature-256",
            sign("another", &serde_json::to_vec(&body).unwrap()),
        )
        .send(&serde_json::to_vec(&body).unwrap()[..])
        .unwrap();
    assert_eq!(
        unsigned.status(),
        401,
        "{:?}",
        unsigned.body_mut().read_to_string()
    );
    assert_eq!(pipelines(&server), made + 1);

    // One whose trigger names neither.
    let commit = repo.commit(&[(".runix/pipeline.yml", &workflow("manual: false"))]);
    let body = asked(None, serde_json::json!({ "version": "2" }));
    let (code, said) = start("three", &body);
    assert_eq!(code, 422, "{said}");
    assert!(
        said.to_string()
            .contains("the trigger has no `manual: true`"),
        "{said}"
    );
    let (code, said) = send("s-2", &body);
    assert_eq!(
        (code, said["skipped"].as_str()),
        (
            200,
            Some("the trigger has no `webhook: true`: no other system starts it")
        ),
        "{commit}"
    );
    assert_eq!(pipelines(&server), made + 1);
}

/// The page of the interface that starts one: where, then a field for each parameter.
#[test]
fn a_pipeline_is_started_from_the_interface() {
    let server = start(Some(SECRET));
    let repo = Repo::new("start-page");
    let workflow = |trigger: &str| {
        format!(
            "parameters:\n  target: {{ options: [staging, production], default: staging }}\n  dry_run: true\n  count: 3\n  note: draft\n  version: {{ description: The <version> to publish }}\npipeline:\n  name: ship\n  trigger: {{ {trigger} }}\n  jobs:\n    ship:\n      runner: linux\n      steps: [{{ run: 'true' }}]\n"
        )
    };
    repo.commit(&[(".runix/pipeline.yml", &workflow("manual: true"))]);
    let head = repo.commit(&[("README.md", "later\n")]);
    repo.git(&["branch", "closed"]);
    repo.git(&["checkout", "--quiet", "closed"]);
    repo.commit(&[(".runix/pipeline.yml", &workflow("manual: false"))]);
    repo.git(&["checkout", "--quiet", "main"]);

    let still: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let token = |name: &str, role: &str, projects: &[&str]| -> String {
        let mut made = http()
            .post(format!("{server}{}", protocol::TOKENS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(serde_json::json!({ "name": name, "role": role, "projects": projects }))
            .unwrap();
        let text = made.body_mut().read_to_string().unwrap();
        let said: serde_json::Value = serde_json::from_str(&text).unwrap();
        said["token"]
            .as_str()
            .unwrap_or_else(|| panic!("{text}"))
            .to_owned()
    };
    let session = |token: &str| -> String {
        let signed = still
            .post(format!("{server}/login"))
            .send_form([("token", token)])
            .unwrap();
        let cookie = signed
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap();
        cookie.split(';').next().unwrap().to_owned()
    };
    // The code, where it leads, and the page.
    let read = |mut r: ureq::http::Response<ureq::Body>| {
        let to = r
            .headers()
            .get("location")
            .map(|v| v.to_str().unwrap().to_owned());
        let text = r.body_mut().read_to_string().unwrap();
        (r.status().as_u16(), to.unwrap_or_default(), text)
    };
    let get = |cookie: &str, query: &[(&str, &str)]| {
        let asked = still
            .get(format!("{server}/start"))
            .header("Cookie", cookie);
        read(asked.query_pairs(query.iter().copied()).call().unwrap())
    };
    let send = |cookie: &str, fields: &[(&str, &str)]| {
        let asked = still
            .post(format!("{server}/start"))
            .header("Cookie", cookie);
        read(asked.send_form(fields.iter().copied()).unwrap())
    };
    let path = repo.path().display().to_string();

    // Nobody without a session, nor who may only read.
    assert_eq!(get("", &[]).1, "/login");
    assert_eq!(send("", &[("repository", &path)]).1, "/login");
    let reader = session(&token("reader", "viewer", &[]));
    let (code, _, page) = get(&reader, &[("repository", &path)]);
    assert_eq!(code, 403, "{page}");
    assert!(
        page.contains("reader (viewer) may not start a pipeline"),
        "{page}"
    );
    assert_eq!(send(&reader, &[("repository", &path)]).0, 403);

    let owner = session(TOKEN);
    let (code, _, page) = get(&owner, &[]);
    assert_eq!(code, 200);
    assert!(page.contains("name=\"repository\""), "{page}");
    // A field for each: a choice, yes or no, a number, a text, and one that is needed.
    let (code, _, page) = get(&owner, &[("repository", &path)]);
    assert_eq!(code, 200, "{page}");
    for field in [
        "<select id=\"p-target\" name=\"parameter.target\"><option selected>staging</option><option>production</option></select>",
        "<select id=\"p-dry_run\" name=\"parameter.dry_run\"><option selected>true</option><option>false</option></select>",
        "name=\"parameter.count\" type=\"number\" step=\"any\" value=\"3\">",
        "name=\"parameter.note\" type=\"text\" value=\"draft\">",
        "version · The &lt;version&gt; to publish</label>",
        "name=\"parameter.version\" type=\"text\" value=\"\" required>",
    ] {
        assert!(page.contains(field), "{field}: {page}");
    }
    // What is wrong is said on the page, with what was written; nothing starts.
    for (query, why) in [
        (("ref", "gone"), "no branch and no tag gone in "),
        (("ref", "closed"), "the trigger has no `manual: true`"),
        (("ref", "--upload-pack=x"), "no branch and no tag "),
    ] {
        let (code, _, page) = get(&owner, &[("repository", &path), query]);
        assert_eq!(code, 422, "{page}");
        assert!(page.contains(why), "{page}");
        assert!(page.contains(&format!("value=\"{}\"", query.1)), "{page}");
    }
    let fields = |version, target| {
        [
            ("repository", path.as_str()),
            ("ref", "main"),
            ("parameter.target", target),
            ("parameter.dry_run", "false"),
            ("parameter.count", ""),
            ("parameter.note", ""),
            ("parameter.version", version),
        ]
    };
    for (version, target, why) in [
        (
            "",
            "production",
            "parameter `version` (The &lt;version&gt; to publish) has no value",
        ),
        (
            "7\"7",
            "moon",
            "it is one of staging, production, not `moon`",
        ),
    ] {
        let (code, _, page) = send(&owner, &fields(version, target));
        assert_eq!(code, 422, "{page}");
        assert!(page.contains(why), "{page}");
        let kept = format!("value=\"{}\" required>", version.replace('"', "&quot;"));
        assert!(page.contains(&kept), "{page}");
        assert!(page.contains("<option selected>false</option>"), "{page}");
    }
    assert_eq!(pipelines(&server), 0);

    let (code, to, page) = send(&owner, &fields("1.2", "production"));
    assert_eq!((code, to.as_str()), (303, "/pipelines/1"), "{page}");
    let v = view(&server, 1);
    assert_eq!(v.source.revision, head);
    let given: Vec<_> = v
        .parameters
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    // A text left empty is empty; a number is its default.
    assert_eq!(
        given,
        [
            ("count", "3"),
            ("dry_run", "false"),
            ("note", ""),
            ("target", "production"),
            ("version", "1.2")
        ]
    );

    // Someone of one project: there, and nowhere else.
    let project = runix_auth::project_of(&path);
    let theirs = token("one", "developer", &[&project]);
    let other = token("other", "developer", &["acme/app"]);
    let one = session(&theirs);
    assert_eq!(send(&one, &fields("2", "staging")).1, "/pipelines/2");
    let (code, _, page) = get(&session(&other), &[("repository", &path)]);
    assert_eq!(code, 403, "{page}");
    assert!(page.contains("is not one of them"), "{page}");
    for (token, code) in [(&theirs, 200), (&other, 403)] {
        let asked = serde_json::json!({ "repository": path, "parameters": { "version": "3" } });
        let mut answer = http()
            .post(format!("{server}{}", protocol::START))
            .header("Authorization", format!("Bearer {token}"))
            .send_json(asked)
            .unwrap();
        let said = answer.body_mut().read_to_string();
        assert_eq!(answer.status(), code, "{said:?}");
    }
    assert_eq!(pipelines(&server), 3);
}

/// Sends a webhook with those headers more; the status and the JSON answer.
fn told(
    server: &str,
    headers: &[(&str, &str)],
    body: &serde_json::Value,
) -> (u16, serde_json::Value) {
    let body = serde_json::to_vec(body).unwrap();
    let signature = sign(SECRET, &body);
    let mut request = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-Hub-Signature-256", &signature)
        .header("X-Hub-Signature", &signature)
        .header("X-Gitlab-Token", SECRET)
        .header("Content-Type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = request.send(&body[..]).unwrap();
    let code = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    (
        code,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

#[test]
fn a_delivery_sent_again_starts_nothing_twice() {
    let server = start(Some(SECRET));
    let repo = Repo::new("again");
    let head = repo.commit(&[
        (
            ".runix/pipeline.yml",
            &WORKFLOW.replace("{OS}", std::env::consts::OS),
        ),
        ("src/lib.txt", "version one\n"),
    ]);
    let github = push(&repo, "refs/heads/main", &head, &["src/lib.txt"]);
    let url = repo.path().display().to_string();
    let gitlab = serde_json::json!({
        "ref": "refs/heads/main", "before": head, "after": head, "checkout_sha": head,
        "project": { "id": 7, "path_with_namespace": "acme/app", "git_http_url": url, "web_url": "http://gitlab.test/acme/app" },
        "commits": [{ "id": head, "modified": ["src/lib.txt"] }], "total_commits_count": 1,
    });
    let link = serde_json::json!({ "href": url });
    let bitbucket = serde_json::json!({
        "repository": { "full_name": "acme/app", "links": { "html": link, "self": link } },
        "push": { "changes": [{
            "new": { "type": "tag", "name": "v1", "target": { "hash": head } }, "old": null,
        }] },
    });
    // What each forge says of a delivery, of the same one sent again, and of another.
    type Said = [(&'static str, &'static str); 2];
    let forges: [(&serde_json::Value, [Said; 3]); 4] = [
        (
            &github,
            [
                [("X-GitHub-Event", "push"), ("X-GitHub-Delivery", "d-1")],
                [("X-GitHub-Event", "push"), ("X-GitHub-Delivery", "d-1")],
                [("X-GitHub-Event", "push"), ("X-GitHub-Delivery", "d-2")],
            ],
        ),
        (
            &gitlab,
            [
                [("X-Gitlab-Event", "Push Hook"), ("Idempotency-Key", "k-1")],
                [("X-Gitlab-Event", "Push Hook"), ("Idempotency-Key", "k-1")],
                [("X-Gitlab-Event", "Push Hook"), ("Idempotency-Key", "k-2")],
            ],
        ),
        (
            &gitlab,
            [
                [("X-Gitlab-Event", "Push Hook"), ("webhook-id", "w-1")],
                [("X-Gitlab-Event", "Push Hook"), ("webhook-id", "w-1")],
                [("X-Gitlab-Event", "Push Hook"), ("webhook-id", "w-2")],
            ],
        ),
        (
            &bitbucket,
            [
                [("X-Event-Key", "repo:push"), ("X-Attempt-Number", "1")],
                [("X-Event-Key", "repo:push"), ("X-Attempt-Number", "2")],
                [("X-Event-Key", "repo:push"), ("X-Attempt-Number", "1")],
            ],
        ),
    ];
    let mut last = 0;
    for (body, [first, again, other]) in forges {
        let (code, made) = told(&server, &first, body);
        assert_eq!(code, 201, "{made}");
        let id = made["pipeline"].as_u64().unwrap();
        assert_eq!(id, last + 1);
        let (code, answer) = told(&server, &again, body);
        assert_eq!(
            (code, &answer["pipeline"]),
            (200, &made["pipeline"]),
            "{answer}"
        );
        assert_eq!(answer["received"], "before");
        let (code, made) = told(&server, &other, body);
        assert_eq!(
            (code, made["pipeline"].as_u64()),
            (201, Some(id + 1)),
            "{made}"
        );
        last = id + 1;
    }
    // Sent again before the first is answered (the forge did not wait): one pipeline.
    let answers: Vec<(u16, serde_json::Value)> = std::thread::scope(|scope| {
        let send = || {
            told(
                &server,
                &[("X-GitHub-Event", "push"), ("X-GitHub-Delivery", "d-3")],
                &github,
            )
        };
        let all: Vec<_> = (0..4).map(|_| scope.spawn(send)).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(
        answers.iter().filter(|a| a.0 == 201).count(),
        1,
        "{answers:?}"
    );
    assert!(
        answers.iter().all(|a| a.1["pipeline"] == last + 1),
        "{answers:?}"
    );
}
