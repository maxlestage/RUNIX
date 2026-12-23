//! The SDK with a real server and a real agent, then with one that fails in the ways a
//! network does.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use runix_sdk::{Client, Error, JobState, Method, Outcome, Pipeline, Status};

const TOKEN: &str = "sdk-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-sdk-{name}-{}", std::process::id()));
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

#[test]
fn a_program_submits_a_pipeline_follows_it_and_takes_what_it_built() {
    let server = serve(runix_api::router(runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify: runix_notifications::Settings::default(),
    }));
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
    let repo = temp("repo");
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
    let commit = git(&["rev-parse", "HEAD"]);
    let of = |workflow: &str| {
        Pipeline::of(repo.display().to_string(), &commit)
            .workflow(workflow.replace("OS", std::env::consts::OS))
            .branch("main")
    };

    let runix = Client::new(&server, TOKEN);
    let whole = of(
        "jobs:\n  build:\n    runner: OS\n    steps:\n      - run: mkdir -p out/share && echo program > out/app && echo text > out/share/help\n      - run: mkdir -p many/sub && for i in $(seq 1 600); do echo \"file $i\" > many/sub/$i.txt; done\n      - artifact: { upload: out, name: app }\n      - artifact: { upload: many, name: many files }\n  ship:\n    runner: OS\n    needs: [build]\n    manual: true\n    steps: [{ run: echo shipped }]\n",
    );
    let simulated = runix.simulate(&whole).unwrap();
    assert_eq!(simulated.jobs.len(), 2);
    let id = runix.submit(&whole).unwrap();
    let mut views = 0;
    let done = runix
        .watch(id, Duration::from_secs(60), |_| views += 1)
        .unwrap();
    assert!(views > 0);
    // Its manual job waits: approved, the pipeline goes to its end.
    assert_eq!(done.outcome, Some(Outcome::Waiting));
    runix.approve(id, "ship").unwrap();
    let done = runix.wait(id, Duration::from_secs(60)).unwrap();
    assert_eq!(done.outcome, Some(Outcome::Passed));
    assert!(runix.log(id, "ship").unwrap().contains("| shipped"));
    assert!(runix.pipeline_log(id).unwrap().contains("shipped"));

    // What it built, checked; and what there is not.
    let out = temp("out");
    let mut files = runix.download(id, "build", "app", &out).unwrap();
    files.sort();
    assert_eq!(files, [out.join("app"), out.join("share/help")]);
    assert_eq!(
        std::fs::read_to_string(out.join("app")).unwrap(),
        "program\n"
    );
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 2);
    // Many small ones: more than an address may ask at once, they come together.
    let many = temp("many");
    let from = std::time::Instant::now();
    let files = runix.download(id, "build", "many files", &many).unwrap();
    assert_eq!(files.len(), 600);
    for (at, file) in [(0, "sub/1.txt"), (599, "sub/600.txt")] {
        let text = std::fs::read_to_string(many.join(file)).unwrap();
        assert_eq!(text, format!("file {}\n", at + 1));
    }
    assert!(files.iter().all(|f| f.is_file()));
    assert_eq!(std::fs::read_dir(many.join("sub")).unwrap().count(), 600);
    assert!(
        from.elapsed() < Duration::from_secs(20),
        "{:?}",
        from.elapsed()
    );
    for (job, artifact, what) in [
        (
            "build",
            "docs",
            "there is no artifact docs of job build in pipeline #1",
        ),
        ("test", "app", "there is no job test in pipeline #1"),
    ] {
        let e = runix.download(id, job, artifact, &out).unwrap_err();
        assert_eq!(e.to_string(), what);
    }

    // One that fails, run again; one paused, cancelled.
    let failing = runix
        .submit(&of(
            "jobs:\n  test:\n    runner: OS\n    steps: [{ run: exit 3 }]\n",
        ))
        .unwrap();
    let ended = runix.wait(failing, Duration::from_secs(60)).unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Failed));
    assert!(matches!(
        ended.jobs[0].state,
        JobState::Done(Status::Failed { .. })
    ));
    runix.retry(failing, "test").unwrap();
    let ended = runix.wait(failing, Duration::from_secs(60)).unwrap();
    assert_eq!(ended.jobs[0].attempts, 2);
    let long = runix
        .submit(&of(
            "jobs:\n  slow:\n    runner: OS\n    steps: [{ run: sleep 60 }]\n",
        ))
        .unwrap();
    assert!(matches!(
        runix.wait(long, Duration::from_millis(300)),
        Err(Error::TimedOut)
    ));
    runix.cancel(long).unwrap();
    let ended = runix.wait(long, Duration::from_secs(60)).unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Cancelled));
    let again = runix.replay(id).unwrap();
    assert_eq!(
        runix.wait(again, Duration::from_secs(60)).unwrap().outcome,
        Some(Outcome::Passed)
    );
    assert_eq!(runix.pipelines().unwrap().len(), 4);
    assert!(runix.advice().unwrap().is_empty());
    assert!(runix.releases().unwrap().is_empty());
    runix.alerts().unwrap();

    // The rest of the API, by its routes; a token made is given once.
    let made: serde_json::Value = runix
        .send(
            Method::Post,
            "/api/v1/tokens",
            &serde_json::json!({ "name": "eve", "role": "viewer" }),
        )
        .unwrap();
    let eve = Client::new(&server, made["token"].as_str().unwrap());
    assert_eq!(eve.whoami().unwrap()["name"], "eve");
    let refused = eve.submit(&whole).unwrap_err();
    assert!(
        matches!(&refused, Error::Refused { status: 403, said } if said.contains("run")),
        "{refused}"
    );
    let _: serde_json::Value = runix
        .send(Method::Delete, "/api/v1/tokens/eve", &())
        .unwrap();
    assert!(matches!(
        eve.whoami(),
        Err(Error::Refused { status: 401, .. })
    ));

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// A server down at first, then one that gives a file that is not the one announced, or
/// that would put it elsewhere.
#[test]
fn what_is_sent_again_is_sent_with_the_same_key_and_a_damaged_file_is_refused() {
    type Seen = Arc<(AtomicUsize, Mutex<Vec<String>>)>;
    let seen: Seen = Arc::default();
    let app = axum::Router::new()
        .fallback(
            |State(seen): State<Seen>, uri: Uri, headers: HeaderMap, _body: Bytes| async move {
                let view = |path: &str| {
                    serde_json::json!({
                        "id": 7, "name": "main", "outcome": "Passed",
                        "source": { "repository": "r", "revision": "c" },
                        "jobs": [{
                            "id": "build", "state": { "state": "done", "detail": "Passed" },
                            "agent": null, "attempts": 1, "waiting": null, "allow_failure": false,
                            "artifacts": [{ "name": "app", "files": [
                                { "path": path, "sha256": "00", "size": 3 }
                            ] }],
                        }],
                    })
                    .to_string()
                };
                match uri.path() {
                    "/api/v1/pipelines" => {
                        let key = headers["idempotency-key"].to_str().unwrap().to_owned();
                        seen.1.lock().unwrap().push(key);
                        match seen.0.fetch_add(1, Ordering::Relaxed) {
                            0 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                            1 => StatusCode::BAD_GATEWAY.into_response(),
                            _ => "{\"pipeline\":7,\"jobs\":1}".into_response(),
                        }
                    }
                    "/api/v1/pipelines/7" => view("app").into_response(),
                    "/api/v1/pipelines/8" => view("../app").into_response(),
                    path if path.contains("/artifacts/") => "bad".into_response(),
                    _ => StatusCode::BAD_GATEWAY.into_response(),
                }
            },
        )
        .with_state(seen.clone());
    let runix = Client::new(&serve(app), TOKEN).patience(Duration::from_secs(3));
    assert_eq!(runix.submit(&Pipeline::of("r", "c")).unwrap(), 7);
    runix.submit(&Pipeline::of("r", "c")).unwrap();
    let keys = seen.1.lock().unwrap().clone();
    assert_eq!(keys.len(), 4);
    assert!(keys[0] == keys[1] && keys[1] == keys[2] && keys[2] != keys[3]);

    let out = temp("damaged").join("out");
    let e = runix.download(7, "build", "app", &out).unwrap_err();
    assert!(matches!(&e, Error::Damaged(why) if why.contains("app is not the file announced")));
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    let e = runix.download(8, "build", "app", &out).unwrap_err();
    assert!(
        matches!(&e, Error::Damaged(why) if why.contains("`../app`")),
        "{e}"
    );

    // Down for longer than it waits; and nobody there.
    let started = std::time::Instant::now();
    assert!(matches!(
        runix.alerts(),
        Err(Error::Refused { status: 502, .. })
    ));
    assert!((1..=4).contains(&started.elapsed().as_secs()));
    let nobody = Client::new("http://127.0.0.1:1", TOKEN).patience(Duration::ZERO);
    assert!(matches!(nobody.pipelines(), Err(Error::Unreachable(_))));
}
