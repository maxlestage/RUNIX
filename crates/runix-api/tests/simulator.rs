//! RUNIX LAB: real and simulated machines together, through a real server.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use runix_executor::{Outcome, Status};
use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted, Task};
use runix_simulator::Settings;

const TOKEN: &str = "simulator-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-sim-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(&format!("data-{}", {
            // A folder for each server: the tests run beside each other.
            static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        })),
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

fn submit(server: &str, workflow: &str, source: Source) -> u64 {
    http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
            source,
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
        .pipeline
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

fn log(server: &str, id: u64, job: usize) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(Task { pipeline: id, job })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

fn wait(server: &str, id: u64, until: impl Fn(&PipelineView) -> bool) {
    let started = Instant::now();
    while !until(&view(server, id)) {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A simulated agent with a built-in profile.
fn simulated(
    server: &str,
    profile: &str,
    settings: Settings,
    stop: &Arc<AtomicBool>,
) -> JoinHandle<Result<(), runix_runner::Error>> {
    let profile = runix_simulator::built_in(profile).unwrap();
    let settings = Settings {
        machine: Some(profile.clone()),
        ..settings
    };
    let config = runix_runner::Config {
        projects: Vec::new(),
        server: server.into(),
        token: TOKEN.into(),
        name: profile.machine.name.clone(),
        capacity: 2,
        work: temp("sim-work"),
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
    };
    let stop = stop.clone();
    std::thread::spawn(move || {
        runix_runner::serve_with(
            &config,
            &profile,
            &stop,
            &|_| {},
            runix_simulator::player(settings),
        )
    })
}

/// Waits until `count` agents are registered.
fn agents(server: &str, count: usize) {
    let started = Instant::now();
    loop {
        let list: Vec<protocol::AgentView> = http()
            .get(format!("{server}{}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if list.len() >= count {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "agents never came"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn quick() -> Settings {
    Settings {
        step: Duration::from_millis(10),
        ..Settings::default()
    }
}

#[test]
fn real_and_simulated_machines_run_one_pipeline_each_on_its_own() {
    let server = start();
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
    // The hybrid pipeline of the specification of RUNIX LAB, on the system of this host.
    let os = std::env::consts::OS;
    let workflow = format!(
        r#"version: "1"
name: Cross Platform Simulation
jobs:
  linux:
    machine:
      os: {os}
      execution: real
    steps:
      - checkout
      - run: echo tests
  macos:
    machine:
      os: macos
      execution: simulated
    steps:
      - checkout
      - run: swift test && xcodebuild test -scheme App -destination 'platform=iOS Simulator,name=iPhone 16'
  release:
    needs:
      - linux
      - macos
    machine:
      os: {os}
      execution: real
    steps:
      - run: echo release
"#
    );
    let stop = Arc::new(AtomicBool::new(false));
    let mac = simulated(&server, "mac-mini", quick(), &stop);
    let real = {
        let work = temp("work");
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "real-host".into(),
            capacity: 2,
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
    // Both agents are registered before the pipeline arrives.
    let started = Instant::now();
    loop {
        let agents: Vec<protocol::AgentView> = http()
            .get(format!("{server}{}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if agents.len() == 2 {
            assert!(
                agents
                    .iter()
                    .any(|a| a.execution == "simulated" && a.platform == "macos")
            );
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(50));
    }
    let id = submit(&server, &workflow, source);
    wait(&server, id, |v| v.outcome.is_some());
    stop.store(true, Ordering::Relaxed);
    mac.join().unwrap().unwrap();
    real.join().unwrap().unwrap();

    let v = view(&server, id);
    // A simulated job lets the release through, but the pipeline is hybrid, not passed.
    assert_eq!(v.outcome, Some(Outcome::Hybrid));
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed));
    assert_eq!(v.jobs[0].agent.as_deref(), Some("real-host"));
    assert_eq!(v.jobs[1].state, JobState::Done(Status::Simulated));
    assert_eq!(v.jobs[1].agent.as_deref(), Some("mac-mini-simulator"));
    let played = log(&server, id, 1);
    assert!(played.contains("[simulated] $ swift test"), "{played}");
    assert!(
        played.contains("[simulated] ** TEST SUCCEEDED ** (simulated)"),
        "{played}"
    );
    assert!(
        played.lines().all(|l| l.contains("[simulated]")),
        "{played}"
    );
    assert_eq!(v.jobs[2].state, JobState::Done(Status::Passed));
    assert_eq!(v.jobs[2].agent.as_deref(), Some("real-host"));
}

#[test]
fn a_simulated_machine_never_takes_a_real_job_and_can_fail_on_purpose() {
    let server = start();
    let source = Source {
        repository: "unused".into(),
        revision: "0".into(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let failing = Settings {
        failure_rate: 1.0,
        seed: 7,
        ..quick()
    };
    let mac = simulated(&server, "mac-pro", failing, &stop);
    agents(&server, 1);
    let id = submit(
        &server,
        "jobs:\n  real-ios:\n    machine: { os: macos }\n    steps:\n      - run: xcodebuild test\n  sim-ios:\n    machine: { os: macos, execution: simulated }\n    steps:\n      - run: xcodebuild test -scheme App\n",
        source,
    );
    wait(&server, id, |v| {
        matches!(v.jobs[1].state, JobState::Done(_))
    });
    let v = view(&server, id);
    // The real job waits for a real Mac: the simulated one does not count.
    assert_eq!(v.jobs[0].state, JobState::Queued);
    assert_eq!(v.jobs[0].agent, None);
    assert!(v.jobs[0].waiting.is_some(), "{:?}", v.jobs[0]);
    // The simulated job fails, on purpose, and says so.
    assert!(
        matches!(v.jobs[1].state, JobState::Done(Status::Failed { .. })),
        "{:?}",
        v.jobs[1]
    );
    assert!(log(&server, id, 1).contains("(simulated failure)"));
    stop.store(true, Ordering::Relaxed);
    mac.join().unwrap().unwrap();
}

#[test]
fn without_a_simulated_machine_a_simulated_job_is_marked_and_says_why() {
    let server = start();
    let id = submit(
        &server,
        "jobs:\n  ios:\n    machine: { os: macos, execution: simulated }\n    steps:\n      - run: swift test\n",
        Source {
            repository: "unused".into(),
            revision: "0".into(),
        },
    );
    let v = view(&server, id);
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Simulated));
    assert_eq!(v.outcome, Some(Outcome::Hybrid));
    assert!(log(&server, id, 0).contains("no simulated machine of this kind"));
}

/// A simulated Mac reads the project it is given: its scheme, its tests, and what a real one
/// would refuse.
#[test]
fn a_simulated_mac_reads_the_project() {
    let server = start();
    let repo = temp("apple");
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
    std::fs::create_dir_all(repo.join("Sources/Kit")).unwrap();
    std::fs::create_dir_all(repo.join("Tests/KitTests")).unwrap();
    std::fs::write(
        repo.join("Package.swift"),
        "// swift-tools-version: 6.0\nimport PackageDescription\nlet package = Package(name: \"Kit\", targets: [.target(name: \"Kit\"), .testTarget(name: \"KitTests\", dependencies: [\"Kit\"])])\n",
    )
    .unwrap();
    std::fs::write(repo.join("Sources/Kit/Kit.swift"), "public let one = 1\n").unwrap();
    std::fs::write(
        repo.join("Tests/KitTests/K.swift"),
        "import Testing\n@Test func one() {}\n@Test func two() {}\n@Test func three() {}\n",
    )
    .unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "kit"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let mac = simulated(&server, "mac-mini", quick(), &stop);
    let workflow = r#"jobs:
  kit:
    machine: { os: macos, execution: simulated }
    steps:
      - checkout
      - run: |
          set -o pipefail
          swift test | xcbeautify
  app:
    machine: { os: macos, execution: simulated }
    steps:
      - checkout
      - run: xcodebuild test -project App.xcodeproj -scheme App
"#;
    // The agent is registered before the pipeline arrives.
    let started = Instant::now();
    loop {
        let agents: Vec<protocol::AgentView> = http()
            .get(format!("{server}{}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if !agents.is_empty() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(50));
    }
    let id = submit(&server, workflow, source);
    wait(&server, id, |v| v.outcome.is_some());
    stop.store(true, Ordering::Relaxed);
    mac.join().unwrap().unwrap();
    let v = view(&server, id);
    let of = |name: &str| v.jobs.iter().position(|j| j.id == name).unwrap();
    let kit = of("kit");
    assert_eq!(v.jobs[kit].state, JobState::Done(Status::Simulated));
    let played = log(&server, id, kit);
    assert!(played.contains("Package Kit: Kit, KitTests"), "{played}");
    assert!(played.contains("Executed 3 tests"), "{played}");
    let app = of("app");
    assert_eq!(
        v.jobs[app].state,
        JobState::Done(Status::Failed {
            step: 2,
            code: Some(66)
        })
    );
    let refused = log(&server, id, app);
    assert!(
        refused.contains("xcodebuild: error: 'App.xcodeproj' does not exist."),
        "{refused}"
    );
}
