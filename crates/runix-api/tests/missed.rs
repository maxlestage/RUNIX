//! The pushes made, and the pull requests changed, while no server ran: known when it
//! starts, and run once, whether their webhook comes after all or not.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path as AxumPath, Query};
use hmac::{Hmac, KeyInit, Mac};
use runix_runner::protocol::AuditEntry;
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "missed-test-token-0123456789";
const SECRET: &str = "missed-hook-secret";

fn config(data: PathBuf, forge: runix_api::Forge) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(SECRET.to_owned()),
        data,
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge,
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    }
}

/// A server on the database at `url`: its address, and what stops it once dropped.
fn start(data: &Path, url: &str) -> (String, std::sync::mpsc::Sender<()>) {
    start_with(data, url, runix_api::Forge::default())
}

fn start_with(
    data: &Path,
    url: &str,
    forge: runix_api::Forge,
) -> (String, std::sync::mpsc::Sender<()>) {
    let (data, url) = (data.to_owned(), url.to_owned());
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let db = runix_db::Db::connect(&url).await.unwrap();
            let app = runix_api::open(config(data, forge), db).await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            ready.send(listener.local_addr().unwrap()).unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
        });
        let _ = stopped.recv();
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    let address = started.recv_timeout(Duration::from_secs(60)).unwrap();
    (format!("http://{address}"), stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get<T: serde::de::DeserializeOwned>(server: &str, path: &str) -> T {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200, "{path}");
    r.body_mut().read_json().unwrap()
}

/// A push GitHub tells.
fn hook(server: &str, delivery: &str, repo: &Path, reference: &str, commit: &str) -> (u16, Value) {
    let body = json!({
        "ref": reference, "before": "0".repeat(40), "after": commit, "deleted": false,
        "created": true,
        "repository": { "clone_url": repo.display().to_string(), "full_name": "acme/app", "default_branch": "main" },
        "commits": [{ "id": commit, "message": "change", "modified": ["src/one.txt"] }],
    });
    tell(server, delivery, "push", &body)
}

/// What GitHub tells, signed.
fn tell(server: &str, delivery: &str, event: &str, body: &Value) -> (u16, Value) {
    let body = serde_json::to_vec(body).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = (mac.finalize().into_bytes().iter())
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut r = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", event)
        .header("X-GitHub-Delivery", delivery)
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .send(&body[..])
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_json().unwrap())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn commit(dir: &Path, file: &str, message: &str) -> String {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, message).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

const WORKFLOW: &str = r#"
pipeline:
  name: app
  trigger:
    push:
      branches: ['**']
      paths: ['src/**', '.runix/**']
    tag: true
    branch_deleted: { branches: ['go*'] }
  jobs:
    build:
      runner: linux
      steps:
        - run: make
"#;

/// The pipelines there are: the branch or the tag of each, and its commit.
fn pipelines(postgres: &runix_db::scratch::Postgres) -> Vec<(u64, String, String)> {
    let rows = postgres
        .psql("SELECT id, coalesce(branch, tag), revision FROM pipelines ORDER BY id")
        .unwrap();
    rows.lines()
        .map(|row| {
            let cells: Vec<&str> = row.split('|').collect();
            (cells[0].parse().unwrap(), cells[1].into(), cells[2].into())
        })
        .collect()
}

#[test]
fn a_push_made_while_no_server_ran_is_run_once() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let root = std::env::temp_dir().join(format!("runix-missed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (repo, data) = (root.join("repo"), root.join("data"));
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(repo.join(".runix/pipeline.yml"), WORKFLOW).unwrap();
    let first = commit(&repo, "src/one.txt", "one");
    for branch in ["docs", "still", "gone", "quiet"] {
        git(&repo, &["branch", branch]);
    }
    git(&repo, &["tag", "v1"]);

    // One webhook, for `main`: where the others are is known from the repository.
    let (server, running) = start(&data, &postgres.url);
    let (code, answer) = hook(&server, "d-1", &repo, "refs/heads/main", &first);
    assert_eq!(code, 201, "{answer}");
    let sql = |text: &str| postgres.psql(text).unwrap().trim().to_owned();
    let begun = Instant::now();
    while sql("SELECT count(*) FROM hooked WHERE known") != "1" {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(sql("SELECT count(*) FROM heads"), "6");
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // Pushed meanwhile: a change of the code, one the trigger does not want, one that asks
    // for no pipeline, a new branch, an annotated tag; a branch deleted.
    let second = commit(&repo, "src/two.txt", "two");
    git(&repo, &["checkout", "--quiet", "docs"]);
    commit(&repo, "README.md", "words");
    git(&repo, &["checkout", "--quiet", "quiet"]);
    commit(&repo, "src/three.txt", "three [skip ci]");
    git(&repo, &["checkout", "--quiet", "-b", "feature", "main"]);
    let new = commit(&repo, ".runix/more.txt", "more");
    git(&repo, &["branch", "--quiet", "-D", "gone", "still"]);
    git(&repo, &["tag", "-a", "v2", "-m", "two", &second]);
    let tag = git(&repo, &["rev-parse", "v2"]);
    assert_ne!(tag, second);

    let (server, running) = start(&data, &postgres.url);
    // As many pipelines as pushes that wanted one, and what was seen of each other kept.
    let begun = Instant::now();
    while sql(&format!("SELECT count(*) FROM heads WHERE hash = '{tag}'")) != "1" {
        assert!(
            begun.elapsed() < Duration::from_secs(60),
            "{:?}",
            pipelines(&postgres)
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    let made = pipelines(&postgres);
    let on = |name: &str| made.iter().filter(|p| p.1 == name).collect::<Vec<_>>();
    // The end of a branch the trigger wants is on the default one, at its commit; that of
    // another starts nothing.
    let ends = "SELECT id FROM pipelines WHERE plan::text LIKE '%RUNIX_DELETED_BRANCH%'";
    let end: u64 = sql(ends).parse().unwrap();
    assert_eq!(made.len(), 5, "{made:?}");
    let pushes: Vec<_> = (on("main").iter())
        .filter(|p| p.0 != end)
        .map(|p| &p.2)
        .collect();
    assert_eq!(pushes, [&first, &second]);
    assert_eq!(on("feature")[0].2, new);
    // The tag runs at the commit it names, or at its object.
    assert!([&tag, &second].contains(&&on("v2")[0].2), "{made:?}");
    assert_eq!(
        sql(
            "SELECT count(*) FROM heads WHERE reference IN ('refs/heads/gone', 'refs/heads/still')"
        ),
        "0"
    );
    let trail: Vec<AuditEntry> = get(&server, "/api/v1/audit");
    let said = trail.iter().filter(|e| e.actor == "missed push").count();
    assert_eq!(said, 5, "{trail:?}");
    let said = trail
        .iter()
        .filter(|e| e.actor == "missed deletion")
        .count();
    assert_eq!(said, 2, "{trail:?}");

    // Their webhooks come after all: these pipelines, not others.
    for (reference, commit, name) in [
        ("refs/heads/main", &second, "main"),
        ("refs/heads/feature", &new, "feature"),
        ("refs/tags/v2", &tag, "v2"),
    ] {
        let (code, answer) = hook(&server, &format!("late-{name}"), &repo, reference, commit);
        assert_eq!(code, 200, "{answer}");
        assert_eq!(answer["pipeline"], on(name).last().unwrap().0, "{answer}");
    }

    let zeros = "0".repeat(40);
    let body = json!({ "ref": "refs/heads/gone", "before": first, "after": zeros, "deleted": true,
        "repository": { "clone_url": repo.display().to_string() }, "commits": [] });
    let (code, answer) = tell(&server, "late-gone", "push", &body);
    assert_eq!((code, &answer["pipeline"]), (200, &json!(end)), "{answer}");
    // Restored where it was, then deleted again: that is another end.
    let (code, answer) = hook(&server, "restored", &repo, "refs/heads/gone", &first);
    assert!(code < 300, "{answer}");
    let (code, answer) = tell(&server, "gone-again", "push", &body);
    assert_eq!(code, 201, "{answer}");
    assert_ne!(answer["pipeline"], json!(end), "{answer}");
    let made = pipelines(&postgres);

    // Stopped again. A pipeline whose push the server did not have the time to note; one
    // whose webhook tells no longer; nothing else moved: nothing more is run.
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));
    sql(&format!(
        "UPDATE heads SET hash = '{first}' WHERE reference = 'refs/heads/main';
         UPDATE pipelines SET asked_by = '(github)' WHERE revision = '{second}'"
    ));
    let (_server, running) = start(&data, &postgres.url);
    let noted = "SELECT hash FROM heads WHERE reference = 'refs/heads/main'";
    let begun = Instant::now();
    while sql(noted) != second {
        assert!(begun.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(pipelines(&postgres), made);
    drop(running);
    let _ = std::fs::remove_dir_all(&root);
}

/// The pull requests the forge of the test has, by number: open or not, as GitHub says them.
type Pulls = Arc<Mutex<BTreeMap<u64, Value>>>;

/// A forge that lists them, and takes every status and comment: where it is.
fn forge(pulls: Pulls) -> String {
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let one = pulls.clone();
            let app = axum::Router::new()
                .route(
                    "/repos/acme/app/pulls",
                    axum::routing::get(
                        |Query(asked): Query<BTreeMap<String, String>>| async move {
                            let pulls = pulls.lock().unwrap();
                            let open = pulls.values().filter(|p| p["state"] == "open");
                            let open = open.filter(|_| asked["page"] == "1").cloned();
                            axum::Json(open.collect::<Vec<_>>())
                        },
                    ),
                )
                .route(
                    "/repos/acme/app/pulls/{number}",
                    axum::routing::get(|AxumPath(number): AxumPath<u64>| async move {
                        axum::Json(one.lock().unwrap()[&number].clone())
                    }),
                )
                .fallback(|| async { axum::Json(json!([])) });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            ready.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    format!("http://{}", started.recv().unwrap())
}

#[test]
fn a_pull_request_changed_while_no_server_ran_is_run_once() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let root = std::env::temp_dir().join(format!("runix-proposals-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (repo, fork, data) = (root.join("repo"), root.join("fork"), root.join("data"));
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    let workflow = WORKFLOW.replace("    tag: true", "    pull_request: true");
    std::fs::write(repo.join(".runix/pipeline.yml"), workflow).unwrap();
    commit(&repo, "src/one.txt", "one");
    git(&root, &["clone", "--quiet", "repo", "fork"]);
    let topic = |dir: &Path, name: &str| {
        git(dir, &["checkout", "--quiet", "-B", name, "main"]);
        commit(dir, &format!("src/{name}.txt"), name)
    };
    let pulls = Pulls::default();
    let at = forge(pulls.clone());
    let side = |dir: &Path, name: &str| {
        json!({ "clone_url": dir.display().to_string(), "full_name": name,
            "url": format!("{at}/repos/{name}"),
            "statuses_url": format!("{at}/repos/{name}/statuses/{{sha}}") })
    };
    let ours = side(&repo, "acme/app");
    let set = |number: u64, state: &str, from: &Path, branch: &str, sha: &str| {
        let name = if from == repo { "acme/app" } else { "zoe/app" };
        let pr = json!({ "number": number, "state": state,
            "head": { "ref": branch, "sha": sha, "repo": side(from, name) },
            "base": { "ref": "main", "sha": "0", "repo": ours },
            "comments_url": format!("{at}/repos/acme/app/issues/{number}/comments") });
        pulls.lock().unwrap().insert(number, pr);
    };
    let webhook = |server: &str, delivery: &str, action: &str, number: u64| {
        let pr = pulls.lock().unwrap()[&number].clone();
        let body = json!({ "action": action, "pull_request": pr, "repository": ours });
        tell(server, delivery, "pull_request", &body)
    };
    let open = || {
        let token = Some("forge-token".to_owned());
        let forge = runix_api::Forge {
            token,
            ..runix_api::Forge::default()
        };
        start_with(&data, &postgres.url, forge)
    };
    let sql = |text: &str| postgres.psql(text).unwrap().trim().to_owned();
    let until = |query: &str, wanted: &str| {
        let begun = Instant::now();
        while sql(query) != wanted {
            assert!(
                begun.elapsed() < Duration::from_secs(60),
                "{query}: {} rather than {wanted}; {:?}",
                sql(query),
                pipelines(&postgres)
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let all = "SELECT coalesce(string_agg(number || ' ' || left(hash, 8), ',' ORDER BY number), '') FROM proposals";
    let short = |sha: &str| sha[..8].to_owned();

    // Three are open, and one webhook: the others are known from the forge.
    let (one, two, three) = (topic(&repo, "a"), topic(&repo, "b"), topic(&fork, "c"));
    set(1, "open", &repo, "a", &one);
    set(2, "open", &repo, "b", &two);
    set(3, "open", &fork, "c", &three);
    let (server, running) = open();
    let (code, answer) = webhook(&server, "p-1", "opened", 1);
    assert_eq!(code, 201, "{answer}");
    until("SELECT count(*) FROM hooked WHERE proposals_known", "1");
    let known = format!("1 {},2 {},3 {}", short(&one), short(&two), short(&three));
    assert_eq!(sql(all), known);
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // Meanwhile: the first is updated, the second merged, a fourth comes from a fork, a
    // fifth is opened and closed.
    git(&repo, &["checkout", "--quiet", "a"]);
    let more = commit(&repo, "src/more.txt", "more");
    let four = topic(&fork, "d");
    set(1, "open", &repo, "a", &more);
    set(2, "closed", &repo, "b", &two);
    set(4, "open", &fork, "d", &four);
    set(5, "closed", &repo, "b", &two);
    let (server, running) = open();
    let known = format!("1 {},3 {},4 {}", short(&more), short(&three), short(&four));
    until(all, &known);
    let made = pipelines(&postgres);
    let on = |name: &str| made.iter().filter(|p| p.1 == name).collect::<Vec<_>>();
    assert_eq!(made.len(), 3, "{made:?}");
    assert_eq!(on("a")[1].2, more);
    assert_eq!(on("d")[0].2, four);
    let numbers = "SELECT string_agg(pull_request || ' ' || fork, ',' ORDER BY id) FROM pipelines";
    assert_eq!(sql(numbers), "1 false,1 false,4 true");
    let trail: Vec<AuditEntry> = get(&server, "/api/v1/audit");
    let said = (trail.iter()).filter(|e| e.actor == "missed pull request");
    assert_eq!(said.count(), 2, "{trail:?}");

    // Their webhooks come after all: these pipelines, not others.
    for (number, action, name) in [(1, "synchronize", "a"), (4, "opened", "d")] {
        let (code, answer) = webhook(&server, &format!("late-{number}"), action, number);
        assert_eq!(code, 200, "{answer}");
        assert_eq!(answer["pipeline"], on(name).last().unwrap().0, "{answer}");
    }
    // Closed as the server runs: no longer known.
    set(3, "closed", &fork, "c", &three);
    let (code, answer) = webhook(&server, "p-3", "closed", 3);
    assert_eq!((code, &answer["closed"]), (200, &json!(3)), "{answer}");
    assert_eq!(sql(all), format!("1 {},4 {}", short(&more), short(&four)));
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // One the server did not have the time to note: its pipeline is there.
    sql("UPDATE proposals SET hash = 'before' WHERE number = 1;
         UPDATE pipelines SET asked_by = '(github)' WHERE asked_by = '(missed)'");
    let (server, running) = open();
    until(all, &format!("1 {},4 {}", short(&more), short(&four)));
    assert_eq!(pipelines(&postgres), made);

    // Closed, then opened again at the same commit while no server ran: tested again.
    let of = |name: &str| {
        let made = pipelines(&postgres);
        made.iter().filter(|p| p.1 == name).count()
    };
    let (code, answer) = webhook(&server, "p-1-closed", "closed", 1);
    assert_eq!((code, &answer["closed"]), (200, &json!(1)), "{answer}");
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));
    let before = of("a");
    let (server, running) = open();
    until(all, &format!("1 {},4 {}", short(&more), short(&four)));
    assert_eq!(of("a"), before + 1);
    // And as the server runs; the same delivery sent twice is one.
    webhook(&server, "p-1-closed-again", "closed", 1);
    for code in [201, 200] {
        let (said, answer) = webhook(&server, "p-1-reopened", "reopened", 1);
        assert_eq!(said, code, "{answer}");
    }
    assert_eq!(of("a"), before + 2);
    drop(running);
    let _ = std::fs::remove_dir_all(&root);
}
