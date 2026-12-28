//! A replay installs the toolchains of its jobs at the very versions the original was
//! given: a real server, a real agent, Node downloaded from nodejs.org once.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, Comparison, PipelineView, Source, Submit, Submitted, Task};

const TOKEN: &str = "replay-toolchains-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-replay-tc-{name}-{}", std::process::id()));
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

#[test]
fn a_replay_installs_the_toolchains_at_the_versions_of_the_original() {
    // The cache of the toolchains of this machine, for this test only (the only test of
    // this file, so nothing else reads the variable).
    let home = temp("toolchains");
    unsafe { std::env::set_var("RUNIX_TOOLCHAINS", &home) };
    let server = start(temp("data"));
    let repo = temp("repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    let workflow = format!(
        r#"pipeline:
  name: build
  jobs:
    web:
      runner: {os}
      toolchains:
        node: "22"
      steps:
        - run: node --version
"#
    );
    std::fs::write(repo.join(".runix/pipeline.yml"), &workflow).unwrap();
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
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: commit,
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
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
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
    wait(&server, id);
    // The original asked for 22 and got the newest 22.x.y, downloaded: the job keeps
    // which.
    let original = view(&server, id);
    let first = log(&server, id);
    assert_eq!(
        original.outcome,
        Some(runix_executor::Outcome::Passed),
        "{first}"
    );
    let used = &original.jobs[0].toolchains;
    assert_eq!(used.len(), 1, "{used:?}");
    assert_eq!(
        (used[0].language.as_str(), used[0].wanted.as_str()),
        ("node", "22")
    );
    let version = used[0].version.clone();
    assert!(version.starts_with("22."), "{version}");
    assert!(
        first.contains(&format!(
            "toolchain node 22 → {version}: installed from https://nodejs.org/dist/v{version}/"
        )),
        "{first}"
    );
    assert!(first.contains(&format!("v{version}")), "{first}");

    // The replay asks for that very version: found whole in the cache of the machine,
    // without reading the index of Node (whatever 22 means by then).
    let replay = http()
        .post(format!("{server}{}", protocol::replay(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;
    wait(&server, replay);
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let again = log(&server, replay);
    assert!(
        again.contains(&format!(
            "toolchain node {version}: in the cache of the machine"
        )),
        "{again}"
    );
    assert!(!again.contains("→"), "{again}");
    let v = view(&server, replay);
    assert_eq!(v.jobs[0].toolchains.len(), 1);
    assert_eq!(
        (
            v.jobs[0].toolchains[0].wanted.as_str(),
            v.jobs[0].toolchains[0].version.as_str()
        ),
        (version.as_str(), version.as_str())
    );
    let c: Comparison = http()
        .get(format!("{server}{}", protocol::compare(replay)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    // It kept no file: the same result says nothing of what it built.
    assert_eq!(c.reproducible, None, "{c:?}");
    assert_eq!(c.jobs[0].verdict, protocol::Verdict::NothingToCompare);
    assert!(c.done());
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
    let _ = std::fs::remove_dir_all(home);
}
