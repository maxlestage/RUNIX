//! Every platform of Apple, for real, through the agent of a Mac: one pipeline whose
//! jobs each ask for the pool of their platform, as the agent found it on the Mac.
//!
//! - A Swift package and its XCTest tests on a simulator of each platform the Mac has:
//!   an iPhone (iOS), an iPad (iPadOS), an Apple TV (tvOS), an Apple Watch (watchOS),
//!   an Apple Vision Pro (visionOS); each test checks where it runs.
//! - A SwiftUI app (its Xcode project made by XcodeGen): its XCUITest on an iPhone taps
//!   a button and reads the label it changed; the app is then installed on an iPad.
//! - The same app on the Mac itself: built, its unit tests, launched, its window drawn.
//!
//! Each job keeps screenshots of its simulator (and the Mac its window) as an artifact;
//! the server reads the results of the tests from their JUnit reports. With
//! `RUNIX_APPLE_SCREENSHOTS`, the screenshots are copied there from the server.
//!
//! Without Xcode, a simulator, xcbeautify or XcodeGen the test says so and stops, unless
//! `RUNIX_REQUIRE_APPLE` is set (as in the CI): then it fails; set to `all`, every
//! platform must have a simulator. `RUNIX_APPLE_JOBS` names the jobs to run, when several
//! Macs share them.

// Off a Mac only the pipeline is checked: what runs it is for a Mac.
#![cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted, Task};

const TOKEN: &str = "apple-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-apple-{name}-{}", std::process::id()));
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

fn get(server: &str, path: &str) -> Vec<u8> {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_vec()
        .unwrap()
}

fn write(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

/// A Swift package for every platform: it says where it runs.
const PACKAGE: &[(&str, &str)] = &[
    (
        "Platforms/Package.swift",
        r#"// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Platforms",
    platforms: [.iOS(.v17), .tvOS(.v17), .watchOS(.v10), .visionOS(.v1), .macOS(.v14)],
    products: [.library(name: "Platforms", targets: ["Platforms"])],
    targets: [
        .target(name: "Platforms"),
        .testTarget(name: "PlatformsTests", dependencies: ["Platforms"]),
    ]
)
"#,
    ),
    (
        "Platforms/Sources/Platforms/Platforms.swift",
        r#"/// The platform this code was built for and runs on.
public func platformName() -> String {
    #if os(visionOS)
    return "visionOS"
    #elseif os(watchOS)
    return "watchOS"
    #elseif os(tvOS)
    return "tvOS"
    #elseif os(iOS)
    return "iOS"
    #elseif os(macOS)
    return "macOS"
    #else
    return "unknown"
    #endif
}
"#,
    ),
    (
        "Platforms/Tests/PlatformsTests/PlatformsTests.swift",
        r#"import XCTest
@testable import Platforms
#if os(iOS)
import UIKit
#endif

final class PlatformsTests: XCTestCase {
    /// Where the job said it runs, given by xcodebuild (`TEST_RUNNER_EXPECTED_PLATFORM`).
    private var expected: String {
        ProcessInfo.processInfo.environment["EXPECTED_PLATFORM"] ?? "not said"
    }

    func testRunsWhereTheJobSaid() {
        let platform = expected == "iPadOS" ? "iOS" : expected
        XCTAssertEqual(platformName(), platform)
        print("runs on \(platformName()) (expected \(expected))")
    }

    func testTheDevice() {
        #if os(iOS)
        let idiom = UIDevice.current.userInterfaceIdiom
        XCTAssertEqual(idiom, expected == "iPadOS" ? .pad : .phone)
        print("device: \(UIDevice.current.model) \(UIDevice.current.systemName) \(UIDevice.current.systemVersion)")
        #else
        XCTAssertNotEqual(platformName(), "unknown")
        #endif
    }
}
"#,
    ),
];

/// A SwiftUI app for the iPhone, the iPad and the Mac, its UI test and unit tests.
const APP: &[(&str, &str)] = &[
    (
        "Demo/project.yml",
        r#"name: RunixDemo
options:
  bundleIdPrefix: dev.runix
  deploymentTarget:
    iOS: "17.0"
    macOS: "14.0"
settings:
  base:
    SWIFT_VERSION: "5.0"
    GENERATE_INFOPLIST_FILE: YES
    MARKETING_VERSION: "1.0"
    CURRENT_PROJECT_VERSION: "1"
targets:
  RunixDemo:
    type: application
    platform: iOS
    sources: [App, Shared]
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: dev.runix.demo
        TARGETED_DEVICE_FAMILY: "1,2"
        INFOPLIST_KEY_UILaunchScreen_Generation: YES
        CODE_SIGNING_ALLOWED: NO
    scheme:
      testTargets: [RunixDemoUITests]
  RunixDemoUITests:
    type: bundle.ui-testing
    platform: iOS
    sources: [UITests]
    dependencies:
      - target: RunixDemo
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: dev.runix.demo.uitests
        TEST_TARGET_NAME: RunixDemo
        CODE_SIGNING_ALLOWED: NO
  RunixMac:
    type: application
    platform: macOS
    sources: [App, Shared]
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: dev.runix.mac
        CODE_SIGN_IDENTITY: "-"
        CODE_SIGN_STYLE: Manual
        DEVELOPMENT_TEAM: ""
    scheme:
      testTargets: [RunixMacTests]
  RunixMacTests:
    type: bundle.unit-test
    platform: macOS
    sources: [Shared, MacTests]
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: dev.runix.mac.tests
        CODE_SIGN_IDENTITY: "-"
        CODE_SIGN_STYLE: Manual
        DEVELOPMENT_TEAM: ""
"#,
    ),
    (
        "Demo/Shared/Counter.swift",
        r#"/// What the app counts.
struct Counter {
    private(set) var value = 0

    mutating func add() {
        value += 1
    }

    var label: String {
        "Count: \(value)"
    }
}
"#,
    ),
    (
        "Demo/App/RunixDemoApp.swift",
        r#"import SwiftUI
#if os(macOS)
import AppKit
#endif

@main
struct RunixDemoApp: App {
    init() {
        #if os(macOS)
        // `--screenshot PATH`: its window, drawn into a PNG once it starts.
        let arguments = CommandLine.arguments
        if let at = arguments.firstIndex(of: "--screenshot"), at + 1 < arguments.count {
            let path = arguments[at + 1]
            Task { @MainActor in
                RunixDemoApp.draw(to: path)
            }
        }
        #endif
    }

    var body: some Scene {
        WindowGroup {
            ContentView()
        }
    }

    #if os(macOS)
    @MainActor
    static func draw(to path: String) {
        let renderer = ImageRenderer(
            content: ContentView().frame(width: 480, height: 320).background(Color.white)
        )
        renderer.scale = 2
        guard let image = renderer.nsImage,
              let tiff = image.tiffRepresentation,
              let bitmap = NSBitmapImageRep(data: tiff),
              let png = bitmap.representation(using: .png, properties: [:])
        else {
            print("could not draw the window")
            return
        }
        do {
            try png.write(to: URL(fileURLWithPath: path))
            print("drawn: \(path)")
        } catch {
            print("could not write \(path): \(error)")
        }
    }
    #endif
}

struct ContentView: View {
    @State private var counter = Counter()

    var body: some View {
        VStack(spacing: 24) {
            Text("RUNIX")
                .font(.largeTitle)
                .bold()
            Text(counter.label)
                .accessibilityIdentifier("count")
            Button("Add") {
                counter.add()
            }
            .accessibilityIdentifier("add")
        }
        .padding(40)
    }
}
"#,
    ),
    (
        "Demo/UITests/RunixDemoUITests.swift",
        r#"import XCTest

final class RunixDemoUITests: XCTestCase {
    func testTappingAddCounts() {
        let app = XCUIApplication()
        app.launch()
        let count = app.staticTexts["count"]
        XCTAssertTrue(count.waitForExistence(timeout: 60))
        XCTAssertEqual(count.label, "Count: 0")
        app.buttons["add"].tap()
        app.buttons["add"].tap()
        XCTAssertEqual(count.label, "Count: 2")
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "counted twice"
        shot.lifetime = .keepAlways
        add(shot)
    }
}
"#,
    ),
    (
        "Demo/MacTests/CounterTests.swift",
        r#"import XCTest

final class CounterTests: XCTestCase {
    func testCounts() {
        var counter = Counter()
        XCTAssertEqual(counter.label, "Count: 0")
        counter.add()
        counter.add()
        XCTAssertEqual(counter.value, 2)
        XCTAssertEqual(counter.label, "Count: 2")
    }
}
"#,
    ),
];

/// The simulator of a section of `simctl list` (`iOS`, `tvOS`…) whose name starts so.
fn pick(section: &str, device: &str) -> String {
    format!(
        r#"xcrun simctl list devices available | sed -n "/^-- {section} /,/^-- /p" | grep -E "^ +{device}" | head -1 | grep -oE '[0-9A-F]{{8}}-([0-9A-F]{{4}}-){{3}}[0-9A-F]{{12}}'"#
    )
}

/// The job of a platform: the Swift package tested on its simulator, then a screenshot.
fn platform_job(id: &str, pool: &str, section: &str, device: &str, expected: &str) -> String {
    let pick = pick(section, device);
    format!(
        r#"  {id}:
    machine: {{ os: macos, pool: {pool} }}
    timeout: 45m
    retry: {{ max: 1, on: [runner_lost] }}
    steps:
      - checkout
      - run: |
          set -eo pipefail
          boot() {{ xcrun simctl boot "$1" 2>/dev/null || true; perl -e 'alarm shift; exec @ARGV' 900 xcrun simctl bootstatus "$1" -b; }}
          xcrun simctl shutdown all || true
          DEVICE=$({pick})
          test -n "$DEVICE"
          echo "simulator: $(xcrun simctl list devices available | grep "$DEVICE")"
          boot "$DEVICE"
          cd Platforms
          TEST_RUNNER_EXPECTED_PLATFORM={expected} xcodebuild test -scheme Platforms -destination "platform={section} Simulator,id=$DEVICE" 2>&1 \
            | tee ../xcodebuild.log \
            | xcbeautify --report junit --report-path ../reports --junit-report-filename junit.xml
          cd ..
          mkdir -p screenshots
          boot "$DEVICE"
          xcrun simctl io "$DEVICE" screenshot screenshots/{id}.png
          xcrun simctl shutdown "$DEVICE"
      - tests: reports/junit.xml
      - artifact: {{ upload: screenshots, name: screenshots-{id} }}
"#
    )
}

/// Each platform: its job, its pool, its section in `simctl list`, the name its
/// simulators start with, and what its tests expect.
const PLATFORMS: [(&str, &str, &str, &str, &str); 5] = [
    ("ios", "mac-ios", "iOS", "iPhone", "iOS"),
    ("ipados", "mac-ios", "iOS", "iPad", "iPadOS"),
    ("tvos", "mac-tvos", "tvOS", "Apple TV", "tvOS"),
    (
        "watchos",
        "mac-watchos",
        "watchOS",
        "Apple Watch",
        "watchOS",
    ),
    (
        "visionos",
        "mac-visionos",
        "visionOS",
        "Apple Vision",
        "visionOS",
    ),
];

/// The jobs of the apps: on the iPhone and the iPad, then on the Mac.
const APPS: [&str; 2] = ["ios-app", "macos-app"];

/// The jobs `RUNIX_APPLE_JOBS` names, between spaces; all of them when it names none.
fn asked(names: &str) -> Vec<&'static str> {
    let all = PLATFORMS.map(|p| p.0).into_iter().chain(APPS);
    let names: Vec<&str> = names.split_whitespace().collect();
    if names.is_empty() {
        return all.collect();
    }
    let jobs: Vec<_> = all.filter(|id| names.contains(id)).collect();
    assert_eq!(jobs.len(), names.len(), "RUNIX_APPLE_JOBS: {names:?}");
    jobs
}

/// The pipeline, for a Mac that joined the pools `has` says: its text and its jobs,
/// among those asked.
fn workflow(has: &dyn Fn(&str) -> bool, asked: &[&str]) -> (String, Vec<&'static str>) {
    let mut workflow = String::from("jobs:\n");
    let mut expected_jobs = Vec::new();
    for (id, pool, section, device, expected) in PLATFORMS {
        if has(pool) && asked.contains(&id) {
            workflow.push_str(&platform_job(id, pool, section, device, expected));
            expected_jobs.push(id);
        }
    }
    let iphone = pick("iOS", "iPhone");
    let ipad = pick("iOS", "iPad");
    let ios_app = format!(
        r#"  ios-app:
    machine: {{ os: macos, pool: mac-ios }}
    timeout: 45m
    retry: {{ max: 1, on: [runner_lost] }}
    steps:
      - checkout
      - run: |
          set -eo pipefail
          boot() {{ xcrun simctl boot "$1" 2>/dev/null || true; perl -e 'alarm shift; exec @ARGV' 900 xcrun simctl bootstatus "$1" -b; }}
          xcrun simctl shutdown all || true
          cd Demo
          xcodegen generate
          DEVICE=$({iphone})
          test -n "$DEVICE"
          echo "simulator: $(xcrun simctl list devices available | grep "$DEVICE")"
          boot "$DEVICE"
          xcodebuild test -project RunixDemo.xcodeproj -scheme RunixDemo -destination "platform=iOS Simulator,id=$DEVICE" -derivedDataPath ../dd 2>&1 \
            | tee ../xcodebuild.log \
            | xcbeautify --report junit --report-path ../reports --junit-report-filename junit.xml
          cd ..
          mkdir -p screenshots
          boot "$DEVICE"
          xcrun simctl launch "$DEVICE" dev.runix.demo
          sleep 5
          xcrun simctl io "$DEVICE" screenshot screenshots/iphone-app.png
          xcrun simctl shutdown "$DEVICE"
          IPAD=$({ipad})
          test -n "$IPAD"
          echo "simulator: $(xcrun simctl list devices available | grep "$IPAD")"
          boot "$IPAD"
          xcrun simctl install "$IPAD" dd/Build/Products/Debug-iphonesimulator/RunixDemo.app
          xcrun simctl launch "$IPAD" dev.runix.demo
          sleep 5
          xcrun simctl io "$IPAD" screenshot screenshots/ipad-app.png
          xcrun simctl shutdown "$IPAD"
      - tests: reports/junit.xml
      - artifact: {{ upload: screenshots, name: screenshots-ios-app }}
"#
    );
    let macos_app = r#"  macos-app:
    machine: { os: macos, pool: mac-native }
    timeout: 30m
    retry: { max: 1, on: [runner_lost] }
    steps:
      - checkout
      - run: |
          set -eo pipefail
          cd Demo
          xcodegen generate
          xcodebuild test -project RunixDemo.xcodeproj -scheme RunixMac -destination platform=macOS -derivedDataPath ../dd -enableCodeCoverage YES -resultBundlePath ../result.xcresult 2>&1 \
            | tee ../xcodebuild.log \
            | xcbeautify --report junit --report-path ../reports --junit-report-filename junit.xml
          cd ..
          xcrun xccov view --archive --json result.xcresult > coverage.json
          APP=dd/Build/Products/Debug/RunixMac.app
          test -x "$APP/Contents/MacOS/RunixMac"
          mkdir -p screenshots
          "$APP/Contents/MacOS/RunixMac" --screenshot "$PWD/screenshots/macos-app.png" &
          PID=$!
          for i in $(seq 1 60); do test -s screenshots/macos-app.png && break; sleep 1; done
          kill -0 "$PID"
          echo "the app runs: pid $PID"
          kill "$PID"
          test -s screenshots/macos-app.png
      - tests: reports/junit.xml
      - coverage: coverage.json
      - artifact: { upload: screenshots, name: screenshots-macos-app }
"#;
    for (id, text) in APPS.into_iter().zip([ios_app.as_str(), macos_app]) {
        if asked.contains(&id) {
            workflow.push_str(text);
            expected_jobs.push(id);
        }
    }
    (workflow, expected_jobs)
}

#[test]
fn the_pipeline_of_the_platforms_of_apple_is_valid() {
    let all = asked("");
    let (text, jobs) = workflow(&|_| true, &all);
    let parsed = runix_workflow::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    let plan = runix_workflow::plan(&parsed, &Default::default());
    let ids: Vec<&str> = plan.jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(ids.len(), 7, "{ids:?}");
    for id in &jobs {
        assert!(ids.contains(id), "{id}: {ids:?}");
    }
    // A Mac with only iOS: the iPhone, the iPad and the two apps.
    let (_, jobs) = workflow(&|pool| pool == "mac-ios", &all);
    assert_eq!(jobs, ["ios", "ipados", "ios-app", "macos-app"]);
}

#[test]
fn the_macs_of_the_ci_share_every_job_of_apple() {
    let ci = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml");
    let ci = std::fs::read_to_string(ci).unwrap();
    let mut shared = Vec::new();
    for names in ci.lines().filter_map(|l| l.trim().strip_prefix("jobs: ")) {
        let part = asked(names);
        let (text, jobs) = workflow(&|_| true, &part);
        runix_workflow::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(jobs, part);
        shared.extend(part);
    }
    // Each of them once: none forgotten, none run twice.
    shared.sort_unstable();
    let mut all = asked("");
    all.sort_unstable();
    assert_eq!(shared, all);
}

/// A project whose settings come from files that include others, name others, and depend on
/// the SDK.
const LAYERS: &[(&str, &str)] = &[
    (
        "Layers/project.yml",
        r#"name: Layers
options:
  bundleIdPrefix: dev.runix
  deploymentTarget: { iOS: "16.4" }
configs: { Debug: debug, Beta: release, Release: release }
configFiles: { Debug: Config/Debug.xcconfig, Beta: Config/Base.xcconfig, Release: Config/Base.xcconfig }
settings:
  base: { SWIFT_VERSION: "5.0", GENERATE_INFOPLIST_FILE: YES, RUNIX_SUFFIX: .project }
targets:
  Layers:
    type: application
    platform: iOS
    sources: [Code]
    dependencies: [{ target: Side }]
    configFiles: { Beta: Config/Beta.xcconfig }
    settings:
      base: { PRODUCT_BUNDLE_IDENTIFIER: "$(RUNIX_BASE).app$(RUNIX_SUFFIX)", RUNIX_LIST: "$(inherited) three" }
  Side:
    type: app-extension
    platform: iOS
    sources: [Side]
    settings:
      base: { PRODUCT_BUNDLE_IDENTIFIER: "$(RUNIX_BASE).app$(RUNIX_SUFFIX).side", INFOPLIST_KEY_CFBundleDisplayName: "${TARGET_NAME:lower}" }
schemes:
  Everything:
    build: { targets: { Layers: all } }
    run: { config: Debug }
    archive: { config: Beta }
"#,
    ),
    (
        "Layers/Config/Base.xcconfig",
        "// Those of every configuration.\n#include? \"Absent.xcconfig\"\nRUNIX_BASE = dev.runix.layers\nRUNIX_SUFFIX = .base // the project says another\nRUNIX_LIST = one\nMARKETING_VERSION = 2.$(RUNIX_MINOR:default=4)\nRUNIX_WHERE = anywhere\nRUNIX_WHERE[sdk=iphoneos*] = device\n",
    ),
    (
        "Layers/Config/Debug.xcconfig",
        "#include \"Base.xcconfig\"\nRUNIX_LIST = $(inherited) two\nRUNIX_MINOR = 9\n",
    ),
    (
        "Layers/Config/Beta.xcconfig",
        "RUNIX_SUFFIX = .beta\nRUNIX_LIST = $(inherited) beta\n",
    ),
    (
        "Layers/Code/App.swift",
        "import SwiftUI\n@main struct Layers: App { var body: some Scene { WindowGroup { Text(\"\") } } }\n",
    ),
    (
        "Layers/Side/Side.swift",
        "import Foundation\nfinal class Side: NSObject {}\n",
    ),
];

/// What RUNIX reads in a project without Xcode is what Xcode says of it: its targets,
/// configurations and schemes, and the settings of each target in each configuration.
#[test]
fn a_project_is_read_as_xcode_reads_it() {
    let required = std::env::var("RUNIX_REQUIRE_APPLE").is_ok();
    let has = |tool: &str, arg: &str| {
        let out = Command::new(tool).arg(arg).output();
        out.is_ok_and(|out| out.status.success())
    };
    if !(cfg!(target_os = "macos") && has("xcodebuild", "-version") && has("xcodegen", "--version"))
    {
        assert!(!required, "no Xcode or no XcodeGen on this Mac");
        eprintln!("skipped: no Xcode with XcodeGen here");
        return;
    }
    let root = temp("read");
    write(&root, APP);
    write(&root, LAYERS);
    for folder in ["Demo", "Layers"] {
        let made = Command::new("xcodegen")
            .arg("generate")
            .current_dir(root.join(folder))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    let xcode = |folder: &str, args: &[&str]| -> serde_json::Value {
        let out = Command::new("xcodebuild")
            .args(args)
            .arg("-json")
            .current_dir(root.join(folder))
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let read = runix_apple::scan(&root);
    let wrong: Vec<_> = (read.findings.iter())
        .filter(|f| f.severity >= runix_apple::Severity::High)
        .collect();
    assert!(wrong.is_empty(), "Xcode builds these: {wrong:?}");
    let names = |of: &serde_json::Value| -> std::collections::BTreeSet<String> {
        let of = of.as_array().unwrap().iter();
        of.map(|n| n.as_str().unwrap().to_owned()).collect()
    };
    let mut different = Vec::new();
    for (folder, name) in [("Demo", "RunixDemo"), ("Layers", "Layers")] {
        let bundle = format!("{name}.xcodeproj");
        let path = Path::new(folder).join(&bundle);
        let ours = read.projects.iter().find(|p| p.path == path).unwrap();
        let theirs = &xcode(folder, &["-list", "-project", &bundle])["project"];
        assert_eq!(
            ours.targets
                .iter()
                .map(|t| t.name.clone())
                .collect::<std::collections::BTreeSet<_>>(),
            names(&theirs["targets"])
        );
        assert_eq!(
            ours.configurations
                .iter()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            names(&theirs["configurations"])
        );
        let schemes = read.schemes.iter().filter(|s| s.holder == path);
        let schemes: std::collections::BTreeSet<_> =
            schemes.map(|s| s.scheme.name.clone()).collect();
        assert_eq!(schemes, names(&theirs["schemes"]));
        for target in &ours.targets {
            for configuration in &ours.configurations {
                let theirs = xcode(
                    folder,
                    &[
                        "-showBuildSettings",
                        "-project",
                        &bundle,
                        "-target",
                        &target.name,
                        "-configuration",
                        configuration,
                    ],
                );
                let theirs = &theirs[0]["buildSettings"];
                let sdk = theirs["PLATFORM_NAME"].as_str().unwrap();
                let settings = &target.configuration(configuration).unwrap().settings;
                for key in [
                    "PRODUCT_NAME",
                    "PRODUCT_BUNDLE_IDENTIFIER",
                    "SWIFT_VERSION",
                    "IPHONEOS_DEPLOYMENT_TARGET",
                    "MACOSX_DEPLOYMENT_TARGET",
                    "MARKETING_VERSION",
                    "CURRENT_PROJECT_VERSION",
                    "TARGETED_DEVICE_FAMILY",
                    "GENERATE_INFOPLIST_FILE",
                    "INFOPLIST_KEY_CFBundleDisplayName",
                    "CODE_SIGN_STYLE",
                    "TEST_TARGET_NAME",
                    "RUNIX_BASE",
                    "RUNIX_SUFFIX",
                    "RUNIX_LIST",
                    "RUNIX_WHERE",
                ] {
                    // What the project does not say, Xcode has a value of its own for.
                    let Some(ours) = settings.on(key, sdk) else {
                        continue;
                    };
                    let theirs = theirs[key].as_str().unwrap_or_default();
                    if ours.trim() != theirs.trim() {
                        different.push(format!(
                            "{} {configuration} {key}: `{ours}`, Xcode `{theirs}`",
                            target.name
                        ));
                    }
                }
            }
        }
    }
    assert!(different.is_empty(), "{different:#?}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_agent_tests_every_platform_of_apple() {
    let required = std::env::var("RUNIX_REQUIRE_APPLE").ok();
    let skip = |why: &str| {
        assert!(required.is_none(), "{why}");
        eprintln!("skipped: {why}");
    };
    let work = temp("work");
    let profile = runix_runner_agent::detect(&work);
    assert_eq!(profile.machine.platform, "macos");
    println!("pools of this Mac: {:?}", profile.pools);
    if !profile.pools.iter().any(|p| p == "mac-ios") {
        return skip("no Xcode with an iOS simulator on this Mac");
    }
    for tool in ["xcbeautify", "xcodegen"] {
        if Command::new(tool).arg("--version").output().is_err() {
            return skip(&format!("{tool} is not installed"));
        }
    }

    // The jobs: each platform whose pool this Mac joined, the app on the iPhone and the
    // iPad, the app on the Mac.
    let has = |pool: &str| profile.pools.iter().any(|p| p == pool);
    let asked = asked(&std::env::var("RUNIX_APPLE_JOBS").unwrap_or_default());
    let missing: Vec<&str> = PLATFORMS
        .iter()
        .filter(|p| asked.contains(&p.0) && !has(p.1))
        .map(|p| p.4)
        .collect();
    if !missing.is_empty() {
        assert!(
            required.as_deref() != Some("all"),
            "no simulator of {missing:?} on this Mac: {:?}",
            profile.capabilities
        );
        println!("not tested, no simulator here: {missing:?}");
    }
    let (workflow, expected_jobs) = workflow(&|pool| has(pool), &asked);
    println!("{workflow}");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(600),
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

    let repo = temp("repo");
    write(&repo, PACKAGE);
    write(&repo, APP);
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
    git(&["commit", "--quiet", "-m", "apple"]);

    // The agent of this Mac: one job at a time. Two simulators booting at once are
    // more than a Mac of GitHub holds: it stalls, and its agent stops answering.
    let agent_config = runix_runner::Config {
        server: server.clone(),
        token: TOKEN.into(),
        name: "mac".into(),
        capacity: 1,
        work,
        poll: Duration::from_millis(200),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let agent = std::thread::spawn(move || {
        runix_runner::serve(&agent_config, &profile, &stopping, &|_| {})
    });

    let submitted: Submitted = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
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
    let log = |job: usize| {
        String::from_utf8_lossy(&get(&server, &protocol::log(Task { pipeline: id, job })))
            .into_owned()
    };

    // Simulators boot and every package builds for its platform: many minutes.
    let started = Instant::now();
    let view = loop {
        let view: PipelineView =
            serde_json::from_slice(&get(&server, &protocol::pipeline(id))).unwrap();
        if view.outcome.is_some() {
            break view;
        }
        assert!(
            started.elapsed() < Duration::from_secs(7800),
            "never ended: {view:?}"
        );
        std::thread::sleep(Duration::from_secs(2));
    };
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    let screenshots = std::env::var_os("RUNIX_APPLE_SCREENSHOTS").map(PathBuf::from);
    let mut failed = Vec::new();
    for (index, job) in view.jobs.iter().enumerate() {
        let said = log(index);
        println!("──── {} ({:?}) ────\n{said}", job.id, job.state);
        if job.state != JobState::Done(runix_executor::Status::Passed) {
            failed.push(job.id.clone());
            continue;
        }
        assert!(
            !job.tests.is_empty()
                && job
                    .tests
                    .iter()
                    .all(|t| t.outcome == runix_tests::Outcome::Passed),
            "{}: {:?}",
            job.id,
            job.tests
        );
        // What Xcode said ran, read from its result bundle.
        if job.id == "macos-app" {
            let coverage = job.coverage.as_ref().expect("a coverage");
            assert!(
                (coverage.files.iter())
                    .any(|(path, covered, _)| path == "Demo/Shared/Counter.swift" && *covered > 0),
                "{:?}",
                coverage.files
            );
        }
        // Its screenshots, from the server: real PNG images.
        let mut shots = 0;
        for artifact in &job.artifacts {
            for file in &artifact.files {
                let bytes = get(
                    &server,
                    &protocol::artifact_file(
                        Task {
                            pipeline: id,
                            job: index,
                        },
                        &artifact.name,
                        &file.path,
                    ),
                );
                assert!(
                    bytes.starts_with(b"\x89PNG"),
                    "{}: {} is not a PNG",
                    job.id,
                    file.path
                );
                shots += 1;
                if let Some(dir) = &screenshots {
                    std::fs::create_dir_all(dir).unwrap();
                    std::fs::write(dir.join(&file.path), &bytes).unwrap();
                }
            }
        }
        assert!(shots > 0, "{}: no screenshot", job.id);
        println!(
            "✓ {}: {} tests passed, {shots} screenshots",
            job.id,
            job.tests.len()
        );
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
    let mut ran: Vec<&str> = view.jobs.iter().map(|j| j.id.as_str()).collect();
    ran.sort_unstable();
    let mut expected_jobs = expected_jobs;
    expected_jobs.sort_unstable();
    assert_eq!(ran, expected_jobs);
    // The UI test of the app ran, and the unit tests of the Mac app.
    let named = |job: &str, test: &str| {
        view.jobs
            .iter()
            .find(|j| j.id == job)
            .is_some_and(|j| j.tests.iter().any(|t| t.name == test))
    };
    for id in &expected_jobs {
        let test = match *id {
            "ios-app" => "testTappingAddCounts",
            "macos-app" => "testCounts",
            _ => "testRunsWhereTheJobSaid",
        };
        assert!(named(id, test), "{id}: {test}");
    }
    let _ = std::fs::remove_dir_all(repo);
}
