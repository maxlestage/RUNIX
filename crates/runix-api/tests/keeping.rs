//! The pipelines and the logs too old go, in memory as in the database: what still serves
//! stays, and a server started again says the same.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const TOKEN: &str = "keeping-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-keeping-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A server that keeps nothing longer than it serves; what stops it once dropped.
fn start(data: PathBuf, database: Option<&str>) -> (String, std::sync::mpsc::Sender<()>) {
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention {
            pipelines: Some(Duration::ZERO),
            logs: Some(Duration::ZERO),
            every: Duration::from_secs(3600),
            ..runix_api::Retention::default()
        },
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let database = database.map(str::to_owned);
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let app = match database {
                Some(url) => {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config, db).await.unwrap()
                }
                None => runix_api::router(config),
            };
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

fn ask(server: &str, path: &str, body: Option<&Value>) -> (u16, String) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let (url, bearer) = (format!("{server}{path}"), format!("Bearer {TOKEN}"));
    let mut answer = match body {
        Some(body) => agent
            .post(url)
            .header("Authorization", bearer)
            .send_json(body),
        None => agent.get(url).header("Authorization", bearer).call(),
    }
    .unwrap();
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
    )
}

fn sent(server: &str, path: &str, body: &Value) -> Value {
    let (code, answer) = ask(server, path, Some(body));
    assert!(code < 300, "{path}: {code} {answer}");
    serde_json::from_str(&answer).unwrap()
}

fn read(server: &str, path: &str) -> Value {
    let (code, answer) = ask(server, path, None);
    assert_eq!(code, 200, "{path}: {answer}");
    serde_json::from_str(&answer).unwrap()
}

/// A pipeline, once it ended.
fn ended(server: &str, id: u64) -> Value {
    let since = Instant::now();
    loop {
        let one = read(server, &format!("/api/v1/pipelines/{id}"));
        if !one["outcome"].is_null() {
            return one;
        }
        assert!(since.elapsed() < Duration::from_secs(60), "{one}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn kept(server: &str) -> Vec<u64> {
    let all = read(server, "/api/v1/pipelines");
    let mut ids: Vec<u64> = (all.as_array().unwrap().iter())
        .map(|p| p["id"].as_u64().unwrap())
        .collect();
    ids.sort_unstable();
    ids
}

fn log(server: &str, id: u64) -> String {
    ask(server, &format!("/api/v1/pipelines/{id}/log"), None).1
}

const GONE: &str = "the log of this job is not kept any more";

fn what_is_too_old_goes(name: &str, database: Option<&str>) {
    let data = temp(&format!("{name}-data"));
    let (server, running) = start(data.clone(), database);
    let repo = temp(&format!("{name}-repo"));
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
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = json!({ "repository": repo.display().to_string(), "revision": git(&["rev-parse", "HEAD"]) });
    let work = temp(&format!("{name}-work"));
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
    let os = std::env::consts::OS;
    let run = |branch: &str, step: &str| {
        let workflow = format!(
            "name: app\njobs:\n  build:\n    runner: {os}\n    steps:\n      - run: echo said by it\n{step}"
        );
        let body = json!({ "workflow": workflow, "source": source, "branch": branch });
        let id = sent(&server, "/api/v1/pipelines", &body)["pipeline"].as_u64();
        let id = id.unwrap();
        (id, ended(&server, id)["outcome"].clone())
    };
    let artifact = "      - run: mkdir out && echo built > out/file\n      - artifact: { upload: out, name: built }\n";

    let (released, _) = run("main", "");
    sent(
        &server,
        "/api/v1/releases",
        &json!({ "version": "1.0.0", "pipeline": released }),
    );
    let (old, _) = run("main", "");
    let (artifacts, how) = run("main", artifact);
    assert_eq!(how, "Passed");
    let (replayed, _) = run("other", "");
    let again = sent(
        &server,
        &format!("/api/v1/pipelines/{replayed}/replay"),
        &json!({}),
    )["pipeline"]
        .as_u64()
        .unwrap();
    ended(&server, again);
    // One that waits for an approval is not over, however long it waits.
    let workflow = format!(
        "name: app\njobs:\n  build:\n    runner: {os}\n    steps:\n      - run: echo said by it\n  ship:\n    runner: {os}\n    needs: [build]\n    manual: true\n    steps:\n      - run: echo shipped\n"
    );
    // Unless another came after it on its branch.
    let [passed_by, waits] = ["main", "waits"].map(|branch| {
        let body = json!({ "workflow": workflow, "source": source, "branch": branch });
        let id = sent(&server, "/api/v1/pipelines", &body)["pipeline"].as_u64();
        assert_eq!(ended(&server, id.unwrap())["outcome"], "Waiting");
        id.unwrap()
    });
    let (older, _) = run("main", "");
    let (passed, how) = run("main", "");
    assert_eq!(how, "Passed");
    let (last, how) = run("main", "      - run: exit 3\n");
    assert_eq!(how, "Failed");

    // The logs are packed apart: theirs go once they are.
    let since = Instant::now();
    let (mut pipelines, mut logs) = (0, 0);
    while logs < 2 {
        let done = sent(&server, "/api/v1/artifacts/collect", &json!({}));
        pipelines += done["pipelines_removed"].as_u64().unwrap();
        logs += done["logs_removed"].as_u64().unwrap();
        assert!(
            since.elapsed() < Duration::from_secs(20),
            "{pipelines} pipelines, {logs} logs: {:?}",
            kept(&server)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let stays = [released, artifacts, replayed, again, waits, passed, last];
    let check = |server: &str| {
        assert_eq!(kept(server), stays);
        for id in [old, passed_by, older] {
            let (code, why) = ask(server, &format!("/api/v1/pipelines/{id}"), None);
            assert_eq!(code, 404);
            assert!(
                why.contains(&format!("pipeline #{id} is not kept any more")),
                "{why}"
            );
        }
        let (code, why) = ask(server, "/api/v1/pipelines/999", None);
        assert!(code == 404 && why.contains("no such pipeline"), "{why}");
        for id in [artifacts, replayed] {
            let log = log(server, id);
            assert!(log.contains(GONE) && !log.contains("said by it"), "{log}");
        }
        for id in [released, again, waits, passed, last] {
            let log = log(server, id);
            assert!(!log.contains(GONE) && log.contains("said by it"), "{log}");
        }
        let done = sent(server, "/api/v1/artifacts/collect", &json!({}));
        assert_eq!(done["pipelines_removed"], 0);
        assert_eq!(done["logs_removed"], 0);
    };
    assert_eq!(pipelines, 3);
    assert_eq!(logs, 2);
    check(&server);

    // The numbers go on.
    let (next, _) = run("third", "");
    assert_eq!(next, last + 1);
    stop.store(true, Ordering::Relaxed);
    let _ = agent.join();
    drop(running);
    let Some(url) = database else { return };
    let stays: Vec<u64> = stays.into_iter().chain([next]).collect();
    let (server, _running) = start(data, Some(url));
    assert_eq!(kept(&server), stays);
    assert!(log(&server, artifacts).contains(GONE));
    assert!(log(&server, passed).contains("said by it"));
    let done = sent(&server, "/api/v1/artifacts/collect", &json!({}));
    assert_eq!(done["pipelines_removed"], 0, "{done}");
    assert_eq!(done["logs_removed"], 0, "{done}");
}

#[test]
fn in_memory() {
    what_is_too_old_goes("memory", None);
}

#[test]
fn in_the_database() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    what_is_too_old_goes("database", Some(&postgres.url));
}
