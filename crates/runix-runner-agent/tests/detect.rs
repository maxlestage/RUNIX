//! What the agent detects on the machine that runs the tests: a Linux container here,
//! a real Mac with Xcode in the macOS job of the CI.

use runix_runner_agent::detect;

#[test]
fn describes_this_machine() {
    let profile = detect(&std::env::temp_dir());
    let machine = &profile.machine;
    assert_eq!(machine.platform, std::env::consts::OS);
    assert_eq!(machine.execution, "real");
    assert!(machine.cpus >= 1);
    assert!(machine.memory > 64 << 20, "{machine:?}");
    assert!(!machine.name.is_empty());
    assert!(!machine.os_version.is_empty());
    // Every capability says why it is there, or why it is not.
    assert!(profile.capabilities.iter().all(|c| !c.detail.is_empty()));
    // The agent itself, at its version: what a server may require of its runners.
    let agent = &profile.capabilities[0];
    assert_eq!(
        (agent.name.as_str(), agent.available, agent.detail.as_str()),
        (runix_runner_agent::AGENT, true, env!("CARGO_PKG_VERSION"))
    );
    // Only a Mac with Xcode signs.
    assert_eq!(profile.has("apple_signing"), profile.has("xcode"));
    if machine.platform == "linux" {
        assert!(profile.pools.iter().any(|p| p == "linux-general"));
    }
}

/// On a Mac with Xcode (the macOS runners of the CI), the Apple capabilities are real.
#[cfg(target_os = "macos")]
#[test]
fn finds_xcode_and_the_ios_toolchain_on_a_mac() {
    if runix_runner_agent::tools::output("xcodebuild", &["-version"]).is_none() {
        eprintln!("no Xcode on this Mac: Apple capabilities not checked");
        return;
    }
    let profile = detect(&std::env::temp_dir());
    for name in ["xcode", "swift", "swiftpm", "xctest", "xcuitest", "archive"] {
        assert!(
            profile.has(name),
            "{name} missing: {:#?}",
            profile.capabilities
        );
    }
    assert!(
        profile.pools.iter().any(|p| p == "mac-native"),
        "{:?}",
        profile.pools
    );
    println!("{}", serde_json::to_string_pretty(&profile).unwrap());
}
