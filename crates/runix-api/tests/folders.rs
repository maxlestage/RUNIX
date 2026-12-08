//! The folders a job keeps, shared through a real server: kept by one machine, fetched
//! by another that never ran the job.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, PipelineView, Source, Submit, Submitted, Task};

const TOKEN: &str = "folders-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-folders-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(data: PathBuf) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        // A machine stopped is soon offline: the next job goes to the next machine.
        offline_after: Duration::from_secs(1),
        webhook_secret: None,
        data,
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
    let workflow = std::fs::read_to_string(repo.join(".runix/pipeline.yml")).unwrap();
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: commit.to_owned(),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;
    let work = temp(name);
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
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
    let server = start(temp("data"));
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

    // Another machine, which never ran the job: the server's archive, restored.
    let second = run_on(&server, &repo, &commit, "beta");
    assert!(
        second.contains(&format!(
            "shared cache: the server keeps the folders of this job (key {key}, kept by "
        )),
        "{second}"
    );
    assert!(second.contains("): fetched"), "{second}");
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
