//! The tools of the machine, found by running them: a tool counts only if it answers.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::Capability;

/// How long a tool may take to answer: on a Mac that just started, the first `swift
/// --version` reads Xcode from a cold disk, and may take more than half a minute.
const PATIENCE: Duration = Duration::from_secs(120);

/// How long the Docker client may: when its engine is stuck, it never answers.
const PATIENCE_WITH_DOCKER: Duration = Duration::from_secs(30);

/// Why a tool does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Silent {
    /// It does not start: it is not there.
    Missing,
    /// It started, and failed.
    Failed,
    /// It was still running after all this time.
    Slow(Duration),
}

/// What `program args` prints, if it runs and succeeds in time.
pub fn output(program: &str, args: &[&str]) -> Option<String> {
    ask(program, args, PATIENCE).ok()
}

/// The temporary folder of a tool while it answers, removed with what it leaves there:
/// each `swift --version` leaves a folder, on Linux.
struct Scratch(std::path::PathBuf);

impl Scratch {
    /// None on a Mac, where what `xcrun` finds is kept in the usual one, and is slow to
    /// find again.
    fn new() -> Option<Scratch> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !cfg!(target_os = "linux") {
            return None;
        }
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("runix-asks-{}-{next}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&folder).ok()?;
        Some(Scratch(folder))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What `program args` prints, or why it says nothing.
fn ask(program: &str, args: &[&str], patience: Duration) -> Result<String, Silent> {
    let scratch = Scratch::new();
    let mut child = Command::new(program)
        .args(args)
        .envs(NO_DOWNLOAD)
        .envs(scratch.as_ref().map(|s| ("TMPDIR", &s.0)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Silent::Missing)?;
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(Silent::Failed);
    };
    // Read while it runs: a full pipe would block it.
    let out = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < patience => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Silent::Slow(patience));
            }
        }
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    // Some tools (java) print their version on stderr.
    match status.success() {
        true if out.trim().is_empty() => Ok(err),
        true => Ok(out),
        false => Err(Silent::Failed),
    }
}

/// Looking at a machine installs nothing on it: asked for their version, rustup, the
/// `go` command and corepack download the one a project or nobody chose.
const NO_DOWNLOAD: [(&str, &str); 3] = [
    ("RUSTUP_AUTO_INSTALL", "0"),
    ("GOTOOLCHAIN", "local"),
    ("COREPACK_ENABLE_NETWORK", "0"),
];

/// The first line of the output of a tool, or why it does not answer.
fn version(program: &str, args: &[&str], patience: Duration) -> Result<String, Silent> {
    ask(program, args, patience).map(|text| {
        text.lines()
            // The JVM announces its options before its version.
            .find(|l| !l.trim().is_empty() && !l.starts_with("Picked up "))
            .unwrap_or("")
            .trim()
            .to_owned()
    })
}

fn capability(name: &'static str, found: Option<String>, missing: &str) -> Capability {
    match found {
        Some(detail) => Capability {
            name: name.to_owned(),
            available: true,
            detail,
        },
        None => Capability {
            name: name.to_owned(),
            available: false,
            detail: missing.to_owned(),
        },
    }
}

/// The capability of a tool that said its version, or why it does not count: one that is
/// there but does not answer is not said to be missing.
fn tool(name: &'static str, said: Result<String, Silent>, missing: &str) -> Capability {
    let why = match said {
        Ok(version) => return capability(name, Some(version), missing),
        Err(Silent::Missing) => missing.to_owned(),
        Err(Silent::Failed) => format!("{name} fails when asked for its version"),
        Err(Silent::Slow(patience)) => format!(
            "{name} does not say its version within {} s",
            patience.as_secs()
        ),
    };
    capability(name, None, &why)
}

/// The SDK names of `xcodebuild -showsdks` (`iphoneos18.0`, `macosx15.0`…).
pub fn sdks(text: &str) -> Vec<String> {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .filter(|w| w[0] == "-sdk")
        .map(|w| w[1].to_owned())
        .collect()
}

/// The available iOS simulators listed by `xcrun simctl list devices available --json`
/// (iPhones and iPads).
pub fn ios_simulators(json: &str) -> Vec<String> {
    simulators_of(json, "iOS")
}

/// The available simulators of a platform of Apple (`iOS`, `tvOS`, `watchOS`,
/// `xrOS` for visionOS) listed by `xcrun simctl list devices available --json`.
pub fn simulators_of(json: &str, platform: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let runtime = format!(".{platform}-");
    let mut names: Vec<String> = value["devices"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| id.contains(&runtime))
        .flat_map(|(_, devices)| devices.as_array().cloned().unwrap_or_default())
        .filter(|d| d["isAvailable"].as_bool().unwrap_or(true))
        .filter_map(|d| d["name"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The physical devices this Mac reaches, by cable or by its network, in what `xcrun
/// devicectl list devices` writes: their model and their system, not the name their owner
/// gave them.
pub fn devices(json: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut found: Vec<String> = (value["result"]["devices"].as_array().into_iter().flatten())
        .filter(|d| d["hardwareProperties"]["reality"].as_str() != Some("simulated"))
        // One paired once is listed for ever.
        .filter(|d| {
            let tunnel = d["connectionProperties"]["tunnelState"].as_str();
            tunnel.is_some_and(|state| state != "unavailable")
        })
        .map(|d| {
            let hardware = &d["hardwareProperties"];
            let model = ["marketingName", "deviceType", "productType"]
                .iter()
                .find_map(|k| hardware[k].as_str())
                .unwrap_or("a device");
            let version = d["deviceProperties"]["osVersionNumber"].as_str();
            match (hardware["platform"].as_str(), version) {
                (Some(platform), Some(version)) => format!("{model} ({platform} {version})"),
                _ => model.to_owned(),
            }
        })
        .collect();
    found.sort();
    found
}

/// What `xcrun devicectl list devices` writes in a file: nothing it prints is for programs.
fn devices_json() -> String {
    let file = std::env::temp_dir().join(format!("runix-devices-{}.json", std::process::id()));
    let path = file.to_string_lossy().into_owned();
    let args = ["devicectl", "list", "devices", "--quiet", "--json-output"];
    let said = output("xcrun", &[&args[..], &[&path]].concat());
    let text = said.and_then(|_| std::fs::read_to_string(&file).ok());
    let _ = std::fs::remove_file(&file);
    text.unwrap_or_default()
}

/// The names of the keychains `security list-keychains` lists, a path between quotes on
/// each line.
pub fn keychains(listed: &str) -> Vec<String> {
    listed
        .lines()
        .filter_map(|l| std::path::Path::new(l.trim().trim_matches('"')).file_stem())
        .map(|name| name.to_string_lossy().into_owned())
        .collect()
}

/// The platforms of Apple whose simulators an agent looks for: their capability, the
/// name of their runtimes in simctl, and how people call them.
pub const SIMULATED: [(&str, &str, &str); 3] = [
    ("tvos_simulator", "tvOS", "tvOS"),
    ("watchos_simulator", "watchOS", "watchOS"),
    ("visionos_simulator", "xrOS", "visionOS"),
];

/// The capability of a machine whose Docker answers.
pub const DOCKER: &str = "docker";

/// The capability of a machine that can clone a repository: no job is given to one that
/// cannot.
pub const GIT: &str = "git";

/// Whether Git is there now, and its version.
pub fn git() -> Capability {
    tool(
        GIT,
        version("git", &["--version"], PATIENCE),
        "git is not installed",
    )
}

/// Whether Docker answers now, and its version.
pub fn docker() -> Capability {
    capability(
        DOCKER,
        ask(
            "docker",
            &["version", "--format", "{{.Server.Version}}"],
            PATIENCE_WITH_DOCKER,
        )
        .ok()
        .map(|v| format!("Docker {}", v.trim())),
        "Docker does not answer here",
    )
}

/// Every capability of the machine, and its iOS simulators.
pub fn detect(platform: &str) -> (Vec<Capability>, Vec<String>) {
    const TOOLS: [(&str, &str, &[&str], &str); 8] = [
        ("cargo", "cargo", &["--version"], "cargo is not installed"),
        ("node", "node", &["--version"], "node is not installed"),
        (
            "python",
            "python3",
            &["--version"],
            "python3 is not installed",
        ),
        ("go", "go", &["version"], "go is not installed"),
        ("java", "java", &["-version"], "java is not installed"),
        (
            "rythme",
            "rythme",
            &["--version"],
            "rythme is not installed",
        ),
        ("swift", "swift", &["--version"], "swift is not installed"),
        (
            "swiftpm",
            "swift",
            &["package", "--version"],
            "SwiftPM is not installed",
        ),
    ];
    // All at once: on a machine that just started, each is read from a cold disk, and the
    // agent registers when the slowest answered, not after all of them one by one.
    let mut found: Vec<Capability> = std::thread::scope(|scope| {
        let first = [scope.spawn(git), scope.spawn(docker)];
        let tools = TOOLS.map(|(name, program, args, missing)| {
            let looked = scope.spawn(move || version(program, args, PATIENCE));
            (name, looked, missing)
        });
        let mut found: Vec<Capability> = first.into_iter().filter_map(|c| c.join().ok()).collect();
        found.extend(tools.into_iter().map(|(name, looked, missing)| {
            tool(name, looked.join().unwrap_or(Err(Silent::Failed)), missing)
        }));
        found
    });
    let mut simulators = Vec::new();
    if platform == "macos" {
        let xcode =
            output("xcodebuild", &["-version"]).map(|v| v.lines().collect::<Vec<_>>().join(" · "));
        let has_xcode = xcode.is_some();
        let of_xcode = |program: &'static str, args: &'static [&'static str]| {
            has_xcode
                .then(|| output(program, args))
                .flatten()
                .unwrap_or_default()
        };
        let (sdks, devices, plugged) = std::thread::scope(|scope| {
            let listed = scope.spawn(|| of_xcode("xcodebuild", &["-showsdks"]));
            let plugged = scope.spawn(|| match has_xcode {
                true => self::devices(&devices_json()),
                false => Vec::new(),
            });
            let devices = of_xcode(
                "xcrun",
                &["simctl", "list", "devices", "available", "--json"],
            );
            (
                sdks(&listed.join().unwrap_or_default()),
                devices,
                plugged.join().unwrap_or_default(),
            )
        });
        simulators = ios_simulators(&devices);
        let with_xcode = |what: &str| {
            has_xcode.then(|| format!("{what} with {}", xcode.clone().unwrap_or_default()))
        };
        let ios_sdk = sdks.iter().find(|s| s.starts_with("iphoneos")).cloned();
        found.extend([
            capability(
                "xcode",
                xcode.clone(),
                "Xcode is not installed (xcodebuild)",
            ),
            capability("ios_build", ios_sdk.clone(), "no iOS SDK in Xcode"),
            capability(
                "ios_simulator",
                (!simulators.is_empty()).then(|| format!("{} available", simulators.len())),
                "no iOS simulator available",
            ),
            capability(
                "ipados_simulator",
                {
                    let ipads = simulators.iter().filter(|n| n.starts_with("iPad")).count();
                    (ipads > 0).then(|| format!("{ipads} available"))
                },
                "no iPad simulator available",
            ),
            capability("xctest", with_xcode("XCTest"), "XCTest comes with Xcode"),
            capability(
                "xcuitest",
                with_xcode("XCUITest"),
                "XCUITest comes with Xcode",
            ),
            capability(
                "archive",
                with_xcode("xcodebuild archive"),
                "archives need Xcode",
            ),
            capability(
                "ipa_export",
                ios_sdk.map(|s| format!("xcodebuild -exportArchive, {s}")),
                "IPA exports need Xcode and an iOS SDK",
            ),
            capability(
                "apple_device",
                (!plugged.is_empty()).then(|| format!("{}: {}", plugged.len(), plugged.join(", "))),
                "no iPhone, iPad, Watch, TV or Vision connected",
            ),
            capability(
                "apple_signing",
                has_xcode
                    .then(|| output("xcrun", &["--find", "codesign"]))
                    .flatten()
                    .map(|_| "codesign, with the certificate a job is given (`signing:`)".into()),
                "signing needs Xcode",
            ),
            // Their names: the agent opens none.
            capability(
                "keychains",
                output("security", &["list-keychains", "-d", "user"])
                    .map(|listed| keychains(&listed))
                    .filter(|names| !names.is_empty())
                    .map(|names| format!("{} (not opened)", names.join(", "))),
                "this user has no keychain",
            ),
            capability(
                "notarization",
                output("xcrun", &["notarytool", "--version"])
                    .map(|v| format!("notarytool {} (credentials not checked)", v.trim())),
                "notarytool is not available",
            ),
        ]);
        for (name, runtime, called) in SIMULATED {
            let found_here = simulators_of(&devices, runtime);
            found.push(capability(
                name,
                (!found_here.is_empty())
                    .then(|| format!("{} available: {}", found_here.len(), found_here.join(", "))),
                &format!("no {called} simulator available"),
            ));
        }
    }
    (found, simulators)
}

/// The GPUs of this machine that jobs can use, by name: the NVIDIA ones its driver lists
/// (`nvidia-smi`, Linux and Windows), on a Mac those with Metal (`system_profiler`).
pub fn gpus(platform: &str) -> Vec<String> {
    match platform {
        "macos" => output("system_profiler", &["SPDisplaysDataType", "-json"])
            .map(|json| metal_gpus(&json))
            .unwrap_or_default(),
        _ => output(
            "nvidia-smi",
            &[
                "--query-gpu=name,memory.total",
                "--format=csv,noheader,nounits",
            ],
        )
        .map(|csv| nvidia_gpus(&csv))
        .unwrap_or_default(),
    }
}

/// The lines of `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits`:
/// `NVIDIA A100-SXM4-80GB, 81920` → `NVIDIA A100-SXM4-80GB (80 GB)`.
pub fn nvidia_gpus(csv: &str) -> Vec<String> {
    csv.lines()
        .filter_map(|line| {
            let (name, memory) = line.rsplit_once(',')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(match memory.trim().parse::<u64>() {
                Ok(mib) => format!("{name} ({} GB)", (mib + 512) / 1024),
                Err(_) => name.to_owned(),
            })
        })
        .collect()
}

/// The GPUs with Metal in `system_profiler SPDisplaysDataType -json`: `Apple M2 Pro (19
/// cores)`.
pub fn metal_gpus(json: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    value["SPDisplaysDataType"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|gpu| gpu.get("spdisplays_mtlgpufamilysupport").is_some())
        .filter_map(|gpu| {
            let model = gpu["sppci_model"].as_str()?;
            Some(match gpu["sppci_cores"].as_str() {
                Some(cores) => format!("{model} ({cores} cores)"),
                None => model.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_sdks_of_xcodebuild() {
        let text = "iOS SDKs:\n\tiOS 18.2 \t-sdk iphoneos18.2\n\niOS Simulator SDKs:\n\tSimulator - iOS 18.2 \t-sdk iphonesimulator18.2\n\nmacOS SDKs:\n\tmacOS 15.2 \t-sdk macosx15.2\n";
        assert_eq!(
            sdks(text),
            ["iphoneos18.2", "iphonesimulator18.2", "macosx15.2"]
        );
    }

    #[test]
    fn reads_the_ios_simulators_of_simctl() {
        let json = r#"{"devices":{
            "com.apple.CoreSimulator.SimRuntime.iOS-18-2":[
                {"name":"iPhone 16","isAvailable":true},
                {"name":"iPad Air 11-inch (M2)","isAvailable":true},
                {"name":"iPhone 15","isAvailable":false}],
            "com.apple.CoreSimulator.SimRuntime.watchOS-11-2":[
                {"name":"Apple Watch Series 10","isAvailable":true}]}}"#;
        assert_eq!(ios_simulators(json), ["iPad Air 11-inch (M2)", "iPhone 16"]);
        assert_eq!(simulators_of(json, "watchOS"), ["Apple Watch Series 10"]);
        assert!(simulators_of(json, "tvOS").is_empty());
        assert!(ios_simulators("not json").is_empty());
    }

    #[test]
    fn devices_and_keychains_are_read_without_what_their_owner_named() {
        let json = r#"{"info": {"outcome": "success"}, "result": {"devices": [
            {"connectionProperties": {"tunnelState": "connected", "transportType": "wired"},
             "deviceProperties": {"name": "Phone of someone", "osVersionNumber": "26.2"},
             "hardwareProperties": {"marketingName": "iPhone 17", "platform": "iOS", "reality": "physical"}},
            {"connectionProperties": {"tunnelState": "disconnected"},
             "deviceProperties": {"name": "x"},
             "hardwareProperties": {"deviceType": "iPad"}},
            {"connectionProperties": {"tunnelState": "unavailable"},
             "deviceProperties": {"name": "gone", "osVersionNumber": "18.0"},
             "hardwareProperties": {"marketingName": "iPhone 12", "platform": "iOS"}}]}}"#;
        assert_eq!(devices(json), ["iPad", "iPhone 17 (iOS 26.2)"]);
        assert!(devices("no devicectl").is_empty());
        let listed =
            "    \"/Users/a b/Library/Keychains/login.keychain-db\"\n    \"/x/ci.keychain\"\n";
        assert_eq!(keychains(listed), ["login", "ci"]);
    }

    #[test]
    fn a_tool_that_is_missing_or_fails_does_not_count() {
        assert_eq!(output("runix-no-such-tool", &[]), None);
        #[cfg(unix)]
        {
            assert_eq!(output("sh", &["-c", "exit 3"]), None);
            assert_eq!(output("sh", &["-c", "echo ok"]).as_deref(), Some("ok\n"));
            // Nor does it install anything.
            let asked = "echo $RUSTUP_AUTO_INSTALL $GOTOOLCHAIN $COREPACK_ENABLE_NETWORK";
            assert_eq!(output("sh", &["-c", asked]).as_deref(), Some("0 local 0\n"));
            // Nor does it leave anything.
            #[cfg(target_os = "linux")]
            {
                let leaves = output("sh", &["-c", "touch $TMPDIR/left && echo $TMPDIR"]);
                assert!(!std::path::Path::new(leaves.unwrap().trim()).exists());
            }
            assert_eq!(
                version("sh", &["-c", "echo; echo v1.2"], PATIENCE).as_deref(),
                Ok("v1.2")
            );
            let jvm = "echo Picked up JAVA_TOOL_OPTIONS: x >&2; echo openjdk 21 >&2";
            assert_eq!(
                version("sh", &["-c", jvm], PATIENCE).as_deref(),
                Ok("openjdk 21")
            );
        }
    }

    #[test]
    fn a_tool_that_does_not_answer_is_not_said_to_be_missing() {
        let said = |answer| tool("swift", answer, "swift is not installed");
        let gone = said(version("runix-no-such-tool", &[], PATIENCE));
        assert_eq!(gone.detail, "swift is not installed");
        #[cfg(unix)]
        {
            let sh = |script: &str, patience| said(version("sh", &["-c", script], patience));
            let broken = sh("exit 3", PATIENCE);
            assert!(!broken.available);
            assert_eq!(broken.detail, "swift fails when asked for its version");
            let slow = sh("exec sleep 60", Duration::from_secs(1));
            assert!(!slow.available);
            assert_eq!(slow.detail, "swift does not say its version within 1 s");
            let good = sh("echo 6.3", PATIENCE);
            assert_eq!((good.available, good.detail.as_str()), (true, "6.3"));
        }
    }

    #[test]
    fn gpus_are_read_from_their_tools() {
        assert_eq!(
            nvidia_gpus("NVIDIA A100-SXM4-80GB, 81920\nNVIDIA GeForce RTX 4090, 24564\n"),
            [
                "NVIDIA A100-SXM4-80GB (80 GB)",
                "NVIDIA GeForce RTX 4090 (24 GB)"
            ]
        );
        assert_eq!(nvidia_gpus("Tesla T4, [N/A]"), ["Tesla T4"]);
        assert!(nvidia_gpus("").is_empty());
        let mac = r#"{"SPDisplaysDataType":[{"_name":"Apple M2 Pro","spdisplays_mtlgpufamilysupport":"spdisplays_metal3","sppci_bus":"spdisplays_builtin","sppci_cores":"19","sppci_device_type":"spdisplays_gpu","sppci_model":"Apple M2 Pro"},{"_name":"Display","sppci_model":"No Metal"}]}"#;
        assert_eq!(metal_gpus(mac), ["Apple M2 Pro (19 cores)"]);
        assert!(metal_gpus("not json").is_empty());
    }
}
