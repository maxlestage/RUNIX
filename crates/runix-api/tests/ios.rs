//! iOS, for real, on the agent of a Mac: it joins a server with the pool `mac-ios` (Xcode
//! and an available iOS simulator found on it), takes the job that asks for that pool,
//! checks out a Swift package and runs its XCTest tests on a booted iOS simulator with
//! `xcodebuild`; the server reads their results from the JUnit report of the job.
//!
//! Without Xcode or a simulator the test says so and stops, unless `RUNIX_REQUIRE_IOS`
//! is set (as in the CI, on a Mac that has them): then it fails.
#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, AgentView, JobState, PipelineView, Source, Submit, Submitted, Task,
};

const TOKEN: &str = "ios-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-ios-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(server: &str, path: &str) -> String {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

/// A Swift package whose tests only pass on iOS.
const PACKAGE: &str = r#"// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Greeter",
    platforms: [.iOS(.v16)],
    products: [.library(name: "Greeter", targets: ["Greeter"])],
    targets: [
        .target(name: "Greeter"),
        .testTarget(name: "GreeterTests", dependencies: ["Greeter"]),
    ]
)
"#;

const SOURCE: &str = r#"public func greeting(_ name: String) -> String {
    "Hello, \(name)!"
}
"#;

const TESTS: &str = r#"import XCTest
@testable import Greeter
#if canImport(UIKit)
import UIKit
#endif

final class GreeterTests: XCTestCase {
    flaky: None,
tried_again: false,
    func testGreeting() {
        XCTAssertEqual(greeting("RUNIX"), "Hello, RUNIX!")
    }

    func testRunsOnIOS() {
        #if os(iOS)
        XCTAssertTrue(UIDevice.current.systemName.contains("iOS"))
        print("device: \(UIDevice.current.model) \(UIDevice.current.systemName) \(UIDevice.current.systemVersion)")
        #else
        XCTFail("not on iOS")
        #endif
    }
}
"#;

#[test]
fn a_mac_agent_runs_xctest_on_a_real_ios_simulator() {
    let required = std::env::var_os("RUNIX_REQUIRE_IOS").is_some();
    let work = temp("work");
    let profile = runix_runner_agent::detect(&work);
    assert_eq!(profile.machine.platform, "macos");
    if !profile.pools.iter().any(|p| p == "mac-ios") {
        assert!(
            !required,
            "no Xcode with an iOS simulator on this Mac: {:?}",
            profile.pools
        );
        eprintln!("skipped: no Xcode with an iOS simulator on this Mac");
        return;
    }
    assert!(!profile.simulators.is_empty());
    // Something to turn the JUnit report of the tests out of xcodebuild's output.
    if Command::new("xcbeautify")
        .arg("--version")
        .output()
        .is_err()
    {
        assert!(!required, "xcbeautify is not installed");
        eprintln!("skipped: xcbeautify is not installed");
        return;
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(60),
        webhook_secret: None,
        data: temp("data"),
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

    // The Swift package, in a repository to check out.
    let repo = temp("repo");
    std::fs::create_dir_all(repo.join("Sources/Greeter")).unwrap();
    std::fs::create_dir_all(repo.join("Tests/GreeterTests")).unwrap();
    std::fs::write(repo.join("Package.swift"), PACKAGE).unwrap();
    std::fs::write(repo.join("Sources/Greeter/Greeter.swift"), SOURCE).unwrap();
    std::fs::write(repo.join("Tests/GreeterTests/GreeterTests.swift"), TESTS).unwrap();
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
    git(&["commit", "--quiet", "-m", "greeter"]);

    // The agent of this Mac.
    let agent_config = runix_runner::Config {
        server: server.clone(),
        token: TOKEN.into(),
        name: "mac-ios".into(),
        capacity: 1,
        work,
        poll: Duration::from_millis(100),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let agent = std::thread::spawn(move || {
        runix_runner::serve(&agent_config, &profile, &stopping, &|_| {})
    });

    // The first available iPhone, then its tests on it, their report in JUnit.
    let workflow = r#"jobs:
  ios:
    machine: { os: macos, pool: mac-ios }
    steps:
      - checkout
      - run: |
          set -o pipefail
          DEVICE=$(xcrun simctl list devices available | grep -m1 -E '^ +iPhone' | grep -oE '[0-9A-F]{8}-([0-9A-F]{4}-){3}[0-9A-F]{12}')
          test -n "$DEVICE"
          echo "simulator: $(xcrun simctl list devices available | grep "$DEVICE")"
          xcodebuild test -scheme Greeter -destination "platform=iOS Simulator,id=$DEVICE" 2>&1 \
            | tee xcodebuild.log \
            | xcbeautify --report junit --report-path reports --junit-report-filename junit.xml
      - tests: reports/junit.xml
"#;
    let submitted: Submitted = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.to_owned(),
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let id = submitted.pipeline;
    let log = || {
        get(
            &server,
            &protocol::log(Task {
                pipeline: id,
                job: 0,
            }),
        )
    };

    // A simulator boots, the package builds for iOS: minutes, on a fresh machine.
    let started = Instant::now();
    let view = loop {
        let view: PipelineView =
            serde_json::from_str(&get(&server, &protocol::pipeline(id))).unwrap();
        if matches!(view.jobs[0].state, JobState::Done(_)) {
            break view;
        }
        assert!(
            started.elapsed() < Duration::from_secs(1500),
            "never ended: {view:?}\n{}",
            log()
        );
        std::thread::sleep(Duration::from_millis(500));
    };
    let said = log();
    println!("{said}");
    assert_eq!(
        view.jobs[0].state,
        JobState::Done(runix_executor::Status::Passed),
        "{said}"
    );
    assert_eq!(view.jobs[0].agent.as_deref(), Some("mac-ios"));
    assert!(said.contains("simulator: "), "{said}");

    // The server knows both tests, passed on the simulator.
    let mut tests: Vec<(String, runix_tests::Outcome)> = view.jobs[0]
        .tests
        .iter()
        .map(|t| (t.name.clone(), t.outcome))
        .collect();
    tests.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        tests,
        [
            ("testGreeting".to_owned(), runix_tests::Outcome::Passed),
            ("testRunsOnIOS".to_owned(), runix_tests::Outcome::Passed),
        ],
        "{:?}\n{said}",
        view.jobs[0].tests
    );
    assert!(
        view.jobs[0]
            .tests
            .iter()
            .all(|t| t.suite.contains("GreeterTests")),
        "{:?}",
        view.jobs[0].tests
    );

    // And the agent, as a Mac of the pool mac-ios.
    let agents: Vec<AgentView> = serde_json::from_str(&get(&server, protocol::AGENTS)).unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].platform, "macos");

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(repo);
}
