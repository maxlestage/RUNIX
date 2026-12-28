//! Signed artifacts, for real: the server signs each artifact it receives (repository,
//! commit, pipeline, job, files); under `require_signed_artifacts` it serves and
//! releases only those whose signature still holds. An artifact changed in the database
//! since, or kept without a signature, is refused. On PostgreSQL, with a real agent.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, NewRelease, PipelineView, Release, SigningKeyView, Source, Submit, Submitted, Task,
};

const TOKEN: &str = "signed-artifacts-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-signed-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A server on `address`, on the database, with its data (and its key) in `data`; it
/// stops when the sender is dropped.
fn start(
    address: &str,
    database: &str,
    data: &std::path::Path,
    require: bool,
) -> (String, std::sync::mpsc::Sender<()>) {
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: data.to_owned(),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            require_signed_artifacts: require,
            ..runix_api::Policy::default()
        },
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    // The server before it on this address lets it go within a second or so.
    let started = Instant::now();
    let listener = loop {
        match std::net::TcpListener::bind(address) {
            Ok(l) => break l,
            Err(_) if started.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => panic!("{address}: {e}"),
        }
    };
    listener.set_nonblocking(true).unwrap();
    let bound = format!("http://{}", listener.local_addr().unwrap());
    let database = database.to_owned();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(async {
            let db = runix_db::Db::connect(&database).await.unwrap();
            runix_api::open(config, db).await.unwrap()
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

fn call(method: &str, url: &str, body: Option<serde_json::Value>) -> (u16, String) {
    let auth = format!("Bearer {TOKEN}");
    let mut r = match (method, body) {
        ("GET", _) => http().get(url).header("Authorization", &auth).call(),
        (_, Some(body)) => http()
            .post(url)
            .header("Authorization", &auth)
            .send_json(body),
        (_, None) => http().post(url).header("Authorization", &auth).send_empty(),
    }
    .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn view(server: &str, id: u64) -> PipelineView {
    serde_json::from_str(&call("GET", &format!("{server}{}", protocol::pipeline(id)), None).1)
        .unwrap()
}

/// The file `app` of the artifact `dist` of pipeline `id`.
fn download(server: &str, id: u64) -> (u16, String) {
    call(
        "GET",
        &format!(
            "{server}{}",
            protocol::artifact_file(
                Task {
                    pipeline: id,
                    job: 0
                },
                "dist",
                "app"
            )
        ),
        None,
    )
}

fn release(server: &str, version: &str, pipeline: u64) {
    let (code, body) = call(
        "POST",
        &format!("{server}{}", protocol::RELEASES),
        Some(
            serde_json::to_value(NewRelease {
                version: version.into(),
                pipeline,
                notes: None,
                simulated: false,
            })
            .unwrap(),
        ),
    );
    assert_eq!(code, 201, "{body}");
}

fn publish(server: &str, version: &str) -> (u16, String) {
    call(
        "POST",
        &format!("{server}{}/publish", protocol::release(version)),
        None,
    )
}

#[cfg(unix)]
#[test]
fn only_artifacts_whose_signature_holds_are_served_and_released() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL here ({e})");
            return;
        }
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
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let data = temp("data");
    let (server, first) = start("127.0.0.1:0", &postgres.url, &data, true);

    let stop = Arc::new(AtomicBool::new(false));
    let work = temp("work");
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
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
    let run = || -> u64 {
        let (code, body) = call(
            "POST",
            &format!("{server}{}", protocol::PIPELINES),
            Some(
                serde_json::to_value(Submit {
                    workflow: format!(
                        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: mkdir -p dist && echo app > dist/app\n      - artifact: {{ upload: dist, name: dist }}\n"
                    ),
                    source: source.clone(),
                    branch: None,
                    tag: None,
                    event: None,
                    approve: Vec::new(),
                    parameters: Default::default(),
                })
                .unwrap(),
            ),
        );
        assert_eq!(code, 200, "{body}");
        let id = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
        let started = Instant::now();
        loop {
            let v = view(&server, id);
            if v.outcome.is_some() {
                assert_eq!(v.outcome, Some(runix_executor::Outcome::Passed), "{v:?}");
                return id;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let (one, two, three) = (run(), run(), run());

    // Signed by the server, over where it comes from and its files.
    let key: SigningKeyView =
        serde_json::from_str(&call("GET", &format!("{server}{}", protocol::SIGNING_KEY), None).1)
            .unwrap();
    let v = view(&server, one);
    let artifact = &v.jobs[0].artifacts[0];
    let statement = artifact.statement(&source.repository, &source.revision, one, "build");
    assert!(statement.starts_with(&format!(
        "runix artifact\nrepository {}\ncommit {}\npipeline {one}\njob build\nartifact dist\nkept ",
        source.repository, source.revision
    )));
    assert!(statement.ends_with("  4 app\n"), "{statement}");
    runix_secrets::verify(
        &key.public_key,
        &statement,
        artifact.signature.as_deref().unwrap(),
    )
    .unwrap();
    // Another pipeline, another job: the same signature does not hold.
    assert!(
        runix_secrets::verify(
            &key.public_key,
            &artifact.statement(&source.repository, &source.revision, two, "build"),
            artifact.signature.as_deref().unwrap(),
        )
        .is_err()
    );
    assert_eq!(download(&server, one), (200, "app\n".to_owned()));
    release(&server, "1.0.0", one);
    assert_eq!(publish(&server, "1.0.0").0, 200);
    release(&server, "2.0.0", two);
    release(&server, "3.0.0", three);
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    drop(first);

    // In the database: the artifact of #2 changed (its size), that of #3 kept without
    // a signature, as before signatures.
    postgres
        .psql(&format!(
            "UPDATE jobs SET artifacts = regexp_replace(artifacts::text, '\"size\": [0-9]+', '\"size\": 5', 'g')::jsonb WHERE pipeline = {two}"
        ))
        .unwrap();
    postgres
        .psql(&format!(
            "UPDATE jobs SET artifacts = (SELECT jsonb_agg(a - 'signature') FROM jsonb_array_elements(artifacts) a) WHERE pipeline = {three}"
        ))
        .unwrap();
    let address = server.trim_start_matches("http://");
    let (server, second) = start(address, &postgres.url, &data, true);
    assert_eq!(download(&server, one), (200, "app\n".to_owned()));
    let (code, body) = download(&server, two);
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("policy: the signature of artifact dist of build does not hold"),
        "{body}"
    );
    let (code, body) = publish(&server, "2.0.0");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains(
            "policy: release 2.0.0: the signature of artifact dist of build does not hold"
        ),
        "{body}"
    );
    let (code, body) = download(&server, three);
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("policy: artifact dist of build is not signed"),
        "{body}"
    );
    let (code, body) = publish(&server, "3.0.0");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("artifact dist of build is not signed"),
        "{body}"
    );
    // The published release keeps its state.
    let r: Release = serde_json::from_str(
        &call(
            "GET",
            &format!("{server}{}", protocol::release("1.0.0")),
            None,
        )
        .1,
    )
    .unwrap();
    assert!(r.signature.is_some());
    drop(second);

    // Without the policy, the server serves what it has.
    let (server, _third) = start(address, &postgres.url, &data, false);
    assert_eq!(download(&server, three), (200, "app\n".to_owned()));
}
