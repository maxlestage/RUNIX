//! Replays through a real server and a real agent, compared with their original.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, Comparison, PipelineView, Source, Submit, Submitted, Verdict};

const TOKEN: &str = "replay-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-replay-{name}-{}", std::process::id()));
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
        offline_after: Duration::from_secs(30),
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

fn wait(server: &str, id: u64) {
    let started = Instant::now();
    while view(server, id).outcome.is_none() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_replay_runs_the_same_commit_and_says_what_differs() {
    let server = start(temp("data"));
    let repo = temp("repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(repo.join("version.txt"), "1.0.0\n").unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"pipeline:
  name: build
  jobs:
    steady:
      runner: {os}
      steps:
        - checkout
        - run: mkdir -p out && cp version.txt out/version.txt
        - artifact: {{ upload: out, name: steady }}
    clock:
      runner: {os}
      steps:
        - run: mkdir -p out && od -An -N16 -tx1 /dev/urandom > out/stamp.txt
        - run: mkdir -p pkg && echo "built at $(od -An -N8 -tx1 /dev/urandom)" > pkg/built.txt && echo same > pkg/README && tar czf out/pkg.tar.gz -C pkg .
        - artifact: {{ upload: out, name: clock }}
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
    let workflow = std::fs::read_to_string(repo.join(".runix/pipeline.yml")).unwrap();
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: commit.clone(),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    wait(&server, id);
    // The tools of the machine are recorded with each job.
    let original = view(&server, id);
    assert!(
        original.jobs[0].tools.iter().any(|t| t.name == "system"),
        "{:?}",
        original.jobs[0].tools
    );

    // The repository moves on; the replay still runs the commit of the original.
    std::fs::write(repo.join("version.txt"), "2.0.0\n").unwrap();
    git(&["commit", "--quiet", "-am", "two"]);

    // Comparing a pipeline that is not a replay is refused.
    assert_eq!(
        http()
            .get(format!("{server}{}", protocol::compare(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .status(),
        400
    );
    let mut started = http()
        .post(format!("{server}{}", protocol::replay(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    assert_eq!(started.status(), 201);
    let replay = started
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;
    wait(&server, replay);
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    let v = view(&server, replay);
    assert_eq!(v.replay_of, Some(id));
    assert_eq!(v.source.revision, commit);
    let c: Comparison = http()
        .get(format!("{server}{}", protocol::compare(replay)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!((c.pipeline, c.original), (replay, id));
    assert_eq!(c.reproducible, Some(false));
    let steady = c.jobs.iter().find(|j| j.id == "steady").unwrap();
    // Same commit, same bytes: version.txt is still 1.0.0.
    assert_eq!(steady.verdict, Verdict::Identical, "{steady:?}");
    assert_eq!(steady.on().unwrap(), "on builder, the same machine");
    let clock = c.jobs.iter().find(|j| j.id == "clock").unwrap();
    assert_eq!(clock.verdict, Verdict::Different);
    // Where they differ, from the files the server keeps: the line of a text, the entry
    // of an archive and its line.
    let said = |path: &str| {
        clock
            .differences
            .iter()
            .find(|d| d.starts_with(&format!("artifact {path}: sha256 ")))
            .unwrap_or_else(|| panic!("{path}: {clock:?}"))
            .clone()
    };
    let stamp = said("clock/stamp.txt");
    assert!(
        // `od` writes one line, and on macOS an empty one after it.
        stamp.contains(" · line 1 of ") && stamp.ends_with("(the only line that differs)"),
        "{stamp}"
    );
    let pkg = said("clock/pkg.tar.gz");
    assert!(
        pkg.contains(" · archive: 1 of ") && pkg.contains(" entries changed (./built.txt)"),
        "{pkg}"
    );
    assert!(
        pkg.contains("./built.txt: line 1 of 1: `built at "),
        "{pkg}"
    );
    // Unknown pipeline.
    assert_eq!(
        http()
            .post(format!("{server}{}", protocol::replay(999)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_empty()
            .unwrap()
            .status(),
        404
    );
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}
