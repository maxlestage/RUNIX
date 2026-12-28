//! `runix backup` and `runix restore`: a server's state, from one PostgreSQL to
//! another, through the binary, and the server on the other side carries on.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, NewRelease, PipelineView, Release, SetSecret, SigningKeyView, Source, Submit, Submitted,
};

const TOKEN: &str = "backup-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-backup-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Copies a folder, its files and folders.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The first file under a folder.
fn first_file(dir: &Path) -> PathBuf {
    let path = std::fs::read_dir(dir)
        .unwrap()
        .next()
        .unwrap_or_else(|| panic!("no file in {}", dir.display()))
        .unwrap()
        .path();
    if path.is_dir() {
        first_file(&path)
    } else {
        path
    }
}

/// A server on the database, with its files in `data`.
fn start(url: &str, data: &Path) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: data.to_owned(),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify: Default::default(),
    };
    let url = url.to_owned();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let db = runix_db::Db::connect(&url).await.unwrap();
                let app = runix_api::open(config, db).await.unwrap();
                ready.send(()).unwrap();
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, app).await
            })
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    address
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(server: &str, path: &str) -> (u16, String) {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn runix(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(args)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

#[test]
fn a_server_moves_to_another_database_and_carries_on() {
    let (first, second) = match (
        runix_db::scratch::Postgres::start(),
        runix_db::scratch::Postgres::start(),
    ) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let data = temp("data-a");
    let server = start(&first.url, &data);

    // Its state: a secret, an agent, a pipeline with its log and an artifact, a signed
    // release, the audit trail.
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
    let r = http()
        .put(format!("{server}{}", protocol::secret("DEPLOY_TOKEN")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(SetSecret {
            repository: source.repository.clone(),
            organisation: None,
            branches: Vec::new(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: false,
            pipelines: Vec::new(),
            from: None,
            value: runix_secrets::Value("kept-across-backups".into()),
        })
        .unwrap();
    assert!(r.status().is_success());
    let os = std::env::consts::OS;
    let workflow = format!(
        "pipeline:\n  name: app\n  jobs:\n    build:\n      runner: {os}\n      secrets: [DEPLOY_TOKEN]\n      steps:\n        - run: mkdir -p out && echo built > out/app && echo \"token $DEPLOY_TOKEN\"\n        - artifact: {{ upload: out, name: dist }}\n"
    );
    let submit = |server: &str| -> u64 {
        http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: workflow.clone(),
                source: source.clone(),
                branch: None,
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
    };
    let done = |server: &str, id: u64| -> PipelineView {
        let started = Instant::now();
        loop {
            let v: PipelineView =
                serde_json::from_str(&get(server, &protocol::pipeline(id)).1).unwrap();
            if v.outcome.is_some() {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let agent = |server: String, name: &str| {
        let work = temp(&format!("work-{name}"));
        let stop = Arc::new(AtomicBool::new(false));
        let config = runix_runner::Config {
            projects: Vec::new(),
            server,
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let flag = stop.clone();
        let handle =
            std::thread::spawn(move || runix_runner::serve(&config, &profile, &flag, &|_| {}));
        (stop, handle)
    };
    let (stop, handle) = agent(server.clone(), "a");
    let id = submit(&server);
    let before = done(&server, id);
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap().unwrap();
    let (code, _) = {
        let mut r = http()
            .post(format!("{server}{}", protocol::RELEASES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(NewRelease {
                version: "1.0.0".into(),
                pipeline: id,
                notes: None,
                simulated: false,
            })
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    };
    assert_eq!(code, 201);
    let mut r = http()
        .post(format!("{server}{}/publish", protocol::release("1.0.0")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    let published: Release = r.body_mut().read_json().unwrap();
    let log_before = get(
        &server,
        &protocol::log(protocol::Task {
            pipeline: id,
            job: 0,
        }),
    )
    .1;
    assert!(
        log_before.contains("token ***") || log_before.contains("token *"),
        "{log_before}"
    );
    let audit_before: Vec<protocol::AuditEntry> =
        serde_json::from_str(&get(&server, &format!("{}?limit=100", protocol::AUDIT)).1).unwrap();

    // Backed up while it runs, then restored into the other database.
    let backup = temp("backup");
    std::fs::remove_dir_all(&backup).unwrap();
    let (ok, out) = runix(&[
        "backup",
        "--database",
        &first.url,
        "--data",
        data.to_str().unwrap(),
        "--output",
        backup.to_str().unwrap(),
    ]);
    assert!(ok, "{out}");
    assert!(out.contains("backup in"), "{out}");

    // Checked without a database: sound as it was written.
    let (ok, out) = runix(&["restore", "--check", "--input", backup.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert!(out.contains("is sound:"), "{out}");
    assert!(out.contains("files as their SHA-256 say"), "{out}");
    assert!(out.contains(" artifact files, "), "{out}");
    assert!(out.contains("keys: secrets.key, signing.key"), "{out}");
    // A copy damaged in three ways: a table with a row less, an artifact file changed,
    // a file added. Each is named, and nothing is restored from it.
    let damaged = temp("damaged");
    std::fs::remove_dir_all(&damaged).unwrap();
    copy(&backup, &damaged);
    let pipelines = damaged.join("database/pipelines.jsonl");
    let text = std::fs::read_to_string(&pipelines).unwrap();
    let fewer: Vec<&str> = text.lines().skip(1).collect();
    std::fs::write(&pipelines, fewer.join("\n")).unwrap();
    let blob = first_file(&damaged.join("data/artifacts/blobs"));
    std::fs::write(&blob, "tampered\n").unwrap();
    std::fs::write(damaged.join("database/extra.jsonl"), "{}\n").unwrap();
    let (ok, out) = runix(&["restore", "--check", "--input", damaged.to_str().unwrap()]);
    assert!(!ok, "{out}");
    assert!(out.contains("is not sound (5 problems)"), "{out}");
    assert!(out.contains("database/pipelines.jsonl: damaged"), "{out}");
    assert!(
        out.contains("database/pipelines.jsonl: 0 rows, 1 announced"),
        "{out}"
    );
    assert!(out.contains("not what it is named after"), "{out}");
    assert!(
        out.contains("database/extra.jsonl: not in SHA256SUMS"),
        "{out}"
    );
    let untouched = temp("untouched");
    let (ok, out) = runix(&[
        "restore",
        "--database",
        &second.url,
        "--data",
        untouched.to_str().unwrap(),
        "--input",
        damaged.to_str().unwrap(),
    ]);
    assert!(!ok && out.contains("is not sound"), "{out}");
    assert_eq!(std::fs::read_dir(&untouched).unwrap().count(), 0);

    let restored = temp("data-b");
    let (ok, out) = runix(&[
        "restore",
        "--database",
        &second.url,
        "--data",
        restored.to_str().unwrap(),
        "--input",
        backup.to_str().unwrap(),
    ]);
    assert!(ok, "{out}");
    // Once: the database is no longer empty.
    let (ok, out) = runix(&[
        "restore",
        "--database",
        &second.url,
        "--data",
        restored.to_str().unwrap(),
        "--input",
        backup.to_str().unwrap(),
    ]);
    assert!(!ok && out.contains("not empty"), "{out}");

    // The other server: the same pipeline, log, artifact, secret, release and key.
    let other = start(&second.url, &restored);
    let after: PipelineView =
        serde_json::from_str(&get(&other, &protocol::pipeline(id)).1).unwrap();
    assert_eq!(after.outcome, before.outcome);
    assert_eq!(after.jobs[0].state, before.jobs[0].state);
    assert_eq!(after.jobs[0].artifacts, before.jobs[0].artifacts);
    assert_eq!(
        get(
            &other,
            &protocol::log(protocol::Task {
                pipeline: id,
                job: 0
            })
        )
        .1,
        log_before
    );
    let file = &before.jobs[0].artifacts[0].files[0];
    let (code, body) = get(
        &other,
        &protocol::artifact_file(
            protocol::Task {
                pipeline: id,
                job: 0,
            },
            "dist",
            &file.path,
        ),
    );
    assert_eq!((code, body.as_str()), (200, "built\n"));
    let key: SigningKeyView = serde_json::from_str(&get(&other, protocol::SIGNING_KEY).1).unwrap();
    assert_eq!(
        Some(key.public_key.as_str()),
        published.signed_by.as_deref()
    );
    let release: Release =
        serde_json::from_str(&get(&other, &protocol::release("1.0.0")).1).unwrap();
    runix_secrets::verify(
        &key.public_key,
        &release.statement(),
        release.signature.as_deref().unwrap(),
    )
    .unwrap();
    let audit_after: Vec<protocol::AuditEntry> =
        serde_json::from_str(&get(&other, &format!("{}?limit=100", protocol::AUDIT)).1).unwrap();
    assert_eq!(audit_after, audit_before);

    // And it carries on: the next pipeline is numbered after, the secret still opens.
    let (stop, handle) = agent(other.clone(), "b");
    let next = submit(&other);
    assert_eq!(next, id + 1);
    let v = done(&other, next);
    assert_eq!(v.jobs[0].state, before.jobs[0].state, "{v:?}");
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap().unwrap();
    // The audit trail goes on after the restored entries.
    let audit: Vec<protocol::AuditEntry> =
        serde_json::from_str(&get(&other, &format!("{}?limit=100", protocol::AUDIT)).1).unwrap();
    assert!(audit.len() > audit_before.len());
}
