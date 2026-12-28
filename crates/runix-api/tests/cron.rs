//! `trigger: cron:`: a push received by the webhook tells the server the schedules of its
//! branch, and the server starts their pipelines itself, at the commit the branch is at
//! when they come due, as the cron builds of Travis CI.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use runix_executor::Status;
use runix_runner::protocol::{self, AuditEntry, JobState, PipelineView, ScheduleView};
use sha2::Sha256;

const TOKEN: &str = "cron-test-token-0123456789";
const SECRET: &str = "a-secret-shared-with-the-forge";

fn start() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(SECRET.to_owned()),
        data: std::env::temp_dir().join(format!("runix-cron-data-{}", std::process::id())),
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

fn config() -> runix_api::Config {
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(SECRET.to_owned()),
        data: std::env::temp_dir().join(format!("runix-cron-pg-{}", std::process::id())),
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
    }
}

/// A server on `address`, on the database at `url`; it stops (its connections closed,
/// its port free) when the sender is dropped or used.
fn start_on(address: &str, url: &str) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind(address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let bound = listener.local_addr().unwrap().to_string();
    let url = url.to_owned();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(async {
            let db = runix_db::Db::connect(&url).await.unwrap();
            runix_api::open(config(), db).await.unwrap()
        });
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        });
        ready.send(()).unwrap();
        let _ = stopped.recv();
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    (bound, stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get<T: serde::de::DeserializeOwned>(server: &str, path: &str, token: &str) -> T {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200, "{path}");
    r.body_mut().read_json().unwrap()
}

/// A push of `after` to `main`, signed as GitHub signs it; the status and the answer.
fn push(server: &str, repo: &Path, after: &str) -> (u16, serde_json::Value) {
    let body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "before": "0000000000000000000000000000000000000000",
        "after": after,
        "deleted": false,
        "repository": { "clone_url": repo.display().to_string(), "full_name": "acme/app" },
        "commits": [{ "id": after, "added": [], "modified": [".runix/pipeline.yml"], "removed": [] }],
    }))
    .unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut r = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", "push")
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    let code = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap_or_default();
    (
        code,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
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

fn commit(dir: &Path, workflow: &str, file: &str) -> String {
    std::fs::write(dir.join(".runix/pipeline.yml"), workflow).unwrap();
    std::fs::write(dir.join("notes.txt"), file).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "change"]);
    git(dir, &["rev-parse", "HEAD"])
}

const SCHEDULED: &str = r#"
pipeline:
  name: app
  trigger:
    push:
      branches: [main]
    cron: ["* * * * *", "0 3 * * mon-fri"]
  jobs:
    build:
      runner: linux
      steps:
        - run: cat notes.txt
    nightly:
      runner: linux
      if: event == "cron"
      steps:
        - run: echo nightly
"#;

#[test]
fn a_schedule_starts_its_pipeline_at_the_head_of_its_branch() {
    let server = start();
    let dir = std::env::temp_dir().join(format!("runix-cron-repo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    git(&dir, &["init", "--quiet", "--initial-branch=main"]);

    // Nothing is scheduled before a push says so.
    let none: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert!(none.is_empty());

    // A push: its pipeline, where the job of the schedules is skipped; and its schedules.
    let first = commit(&dir, SCHEDULED, "one\n");
    let (code, answer) = push(&server, &dir, &first);
    assert_eq!(code, 201, "{answer}");
    let pushed = answer["pipeline"].as_u64().unwrap();
    let v: PipelineView = get(&server, &protocol::pipeline(pushed), TOKEN);
    assert!(matches!(
        &v.jobs[1].state,
        JobState::Done(Status::Skipped(_))
    ));
    let schedules: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert_eq!(schedules.len(), 1, "{schedules:?}");
    let s = &schedules[0];
    assert_eq!(s.repository, dir.display().to_string());
    assert_eq!(s.branch, "main");
    assert_eq!(s.cron, ["* * * * *", "0 3 * * mon-fri"]);
    assert_eq!(s.commit, first);
    assert!(
        s.next.as_deref().is_some_and(|n| n.ends_with(":00Z")),
        "{s:?}"
    );

    // The branch moves on without a webhook: the schedule takes its head.
    let second = commit(&dir, SCHEDULED, "two\n");
    let started = Instant::now();
    let scheduled = loop {
        assert!(
            started.elapsed() < Duration::from_secs(90),
            "no pipeline of the schedule"
        );
        let all: Vec<PipelineView> = get(&server, protocol::PIPELINES, TOKEN);
        if let Some(p) = all.iter().find(|p| p.id != pushed) {
            break p.clone();
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    assert_eq!(scheduled.source.revision, second);
    assert_eq!(scheduled.branch.as_deref(), Some("main"));
    // Its event is `cron`: the job for it is not skipped.
    assert!(
        matches!(scheduled.jobs[1].state, JobState::Queued),
        "{:?}",
        scheduled.jobs[1].state
    );
    let schedules: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert_eq!(schedules[0].pipeline, Some(scheduled.id), "{schedules:?}");
    assert!(schedules[0].last.is_some());
    assert_eq!(schedules[0].skipped, None);
    // Said in the audit trail, by `cron`.
    let trail: Vec<AuditEntry> = get(&server, &format!("{}?actor=cron", protocol::AUDIT), TOKEN);
    assert!(
        trail.iter().any(|e| e.action == "pipeline.create"
            && e.origin == "cron"
            && e.object.as_deref() == Some(&format!("pipeline {}", scheduled.id))),
        "{trail:?}"
    );

    // A token limited to another project sees no schedule of this one.
    let limited = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(
            serde_json::json!({ "name": "other", "role": "viewer", "projects": ["other/*"] }),
        )
        .unwrap()
        .body_mut()
        .read_json::<serde_json::Value>()
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let theirs: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, &limited);
    assert!(theirs.is_empty(), "{theirs:?}");

    // A push whose workflow schedules nothing any more: forgotten.
    let unscheduled = SCHEDULED.replace("    cron: [\"* * * * *\", \"0 3 * * mon-fri\"]\n", "");
    let third = commit(&dir, &unscheduled, "three\n");
    let (code, answer) = push(&server, &dir, &third);
    assert_eq!(code, 201, "{answer}");
    let schedules: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert!(schedules.is_empty(), "{schedules:?}");

    // A schedule that is not one: the push is refused, and says why.
    let wrong = commit(
        &dir,
        &SCHEDULED.replace("0 3 * * mon-fri", "0 25 * * *"),
        "four\n",
    );
    let (code, answer) = push(&server, &dir, &wrong);
    assert_eq!(code, 422, "{answer}");
    assert!(
        answer.to_string().contains("hour: 25 is not within 0-23"),
        "{answer}"
    );
    let schedules: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert!(schedules.is_empty(), "{schedules:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_schedules_outlive_their_server() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let dir = std::env::temp_dir().join(format!("runix-cron-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    git(&dir, &["init", "--quiet", "--initial-branch=main"]);
    let nightly = SCHEDULED.replace("\"* * * * *\", ", "");
    let first = commit(&dir, &nightly, "one\n");

    let (address, first_server) = start_on("127.0.0.1:0", &postgres.url);
    let server = format!("http://{address}");
    let (code, answer) = push(&server, &dir, &first);
    assert_eq!(code, 201, "{answer}");
    let before: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].cron, ["0 3 * * mon-fri"]);
    first_server.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(300));

    // Another server on the same database: the same schedules, the same next minute.
    let (address, _second) = start_on(&address, &postgres.url);
    let server = format!("http://{address}");
    let after: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert_eq!(after, before);
    assert_eq!(after[0].commit, first);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_schedule_missed_while_no_server_ran_is_started_once() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let dir = std::env::temp_dir().join(format!("runix-cron-missed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    git(&dir, &["init", "--quiet", "--initial-branch=main"]);
    // Due every day, two hours ago today.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let due = (now - 2 * 3600) / 60 * 60;
    let at = format!("\"{} {} * * *\"", due / 60 % 60, due / 3600 % 24);
    let nightly = SCHEDULED.replace("\"* * * * *\", \"0 3 * * mon-fri\"", &at);
    let head = commit(&dir, &nightly, "one\n");

    let (address, running) = start_on("127.0.0.1:0", &postgres.url);
    let server = format!("http://{address}");
    let (code, answer) = push(&server, &dir, &head);
    assert_eq!(code, 201, "{answer}");
    let schedule = |server: &str| -> ScheduleView {
        get::<Vec<ScheduleView>>(server, protocol::SCHEDULES, TOKEN).remove(0)
    };
    let pipelines = || {
        postgres
            .psql("SELECT count(*) FROM pipelines")
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    // The server stopped, what it knows changed, and another one started: what it says of
    // the schedule once `ready`.
    let mut running = Some(running);
    let mut again = |sql: &str, ready: &dyn Fn(&ScheduleView) -> bool| -> ScheduleView {
        running.take().unwrap().send(()).unwrap();
        std::thread::sleep(Duration::from_millis(1_300));
        postgres.psql(sql).unwrap();
        running = Some(start_on(&address, &postgres.url).1);
        let started = std::time::Instant::now();
        loop {
            let said = schedule(&server);
            if ready(&said) {
                return said;
            }
            assert!(started.elapsed() < Duration::from_secs(30), "{said:?}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };

    // Scheduled since it came due: nothing was missed.
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!((schedule(&server).last, pipelines()), (None, 1));
    // Scheduled for long, and no server when it came due: started, for that minute.
    let missed = again(
        &format!(
            "UPDATE schedules SET body = body || '{{\"since\": {}}}'",
            now - 3 * 86_400
        ),
        &|s| s.pipeline.is_some(),
    );
    assert_eq!(pipelines(), 2);
    assert_ne!(missed.next, missed.last);

    // Killed once its pipeline was there, before that was kept: it is known, not made again.
    let kept = again(
        "UPDATE schedules SET body = body || '{\"pipeline\": null}'",
        &|s| s.pipeline.is_some(),
    );
    assert_eq!((&kept, pipelines()), (&missed, 2));
    // Killed before it was there: it is started.
    let unknown = again(
        &format!(
            "UPDATE schedules SET body = body || '{{\"pipeline\": null, \"last\": {}}}'",
            due + 60
        ),
        &|s| s.pipeline.is_some(),
    );
    assert_ne!(unknown.pipeline, missed.pipeline);
    assert_eq!(pipelines(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}
