//! The RUNIX agent of a machine. When it starts, it finds out what the machine is and
//! what it can run, on the machine itself: nothing is declared by hand.
//!
//! On a Mac it looks for Xcode, its SDKs, Swift, SwiftPM, the iOS simulators and the
//! notarization tool. It never opens a keychain on its own: signing is reported as not
//! checked until a project configures it explicitly.

mod load;
pub mod system;
pub mod tools;

use std::path::Path;

use serde::{Deserialize, Serialize};
use sysinfo::System;

/// The capability of the agent itself, its version as detail.
pub const AGENT: &str = "runix-agent";

/// What the machine is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub name: String,
    /// `linux`, `macos`, `windows`.
    pub platform: String,
    /// `real`: the agent runs on the machine it describes.
    pub execution: String,
    /// `x86_64`, `arm64`.
    pub architecture: String,
    /// `macOS 15.5`, `Ubuntu 24.04.3 LTS`…
    pub os_version: String,
    pub cpus: usize,
    /// Bytes.
    pub memory: u64,
    /// Bytes free on the disk the agent works on.
    pub disk_free: u64,
    /// Its GPUs that jobs can use: NVIDIA ones (`nvidia-smi`), or that of an Apple
    /// chip (Metal).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gpus: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A capability, and what it rests on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    pub name: String,
    pub available: bool,
    /// A version, or why it is missing.
    pub detail: String,
}

/// Everything the agent found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub machine: Machine,
    pub capabilities: Vec<Capability>,
    /// The iOS simulators that are installed and available.
    pub simulators: Vec<String>,
    /// The pools the machine may join, from its capabilities.
    pub pools: Vec<String>,
    /// The tags its owner gave it (`gpu`, `eu-west`, `big-disk`): what its owner says of
    /// it. A job whose `runner: { labels }` names tags runs only on a machine that has
    /// them all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The most each of its jobs gets, when its owner says so.
    #[serde(default, skip_serializing_if = "Most::is_all")]
    pub most: Most,
}

/// The most a job gets of its machine, as its owner says: a job that names no limit has
/// these, one that asks for more goes elsewhere. None: all the machine has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Most {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    /// Bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
    /// Bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<u64>,
}

impl Most {
    /// Whether a job gets all the machine has.
    pub fn is_all(&self) -> bool {
        *self == Most::default()
    }
}

impl Profile {
    pub fn has(&self, name: &str) -> bool {
        self.capabilities
            .iter()
            .any(|c| c.name == name && c.available)
    }
}

/// `aarch64` → `arm64`, as Apple and most tools write it.
pub fn architecture(arch: &str) -> String {
    match arch {
        "aarch64" => "arm64".to_owned(),
        other => other.to_owned(),
    }
}

/// The pools of [`pools`], all of them: a runner group takes none of these names.
pub const POOLS: [&str; 8] = [
    "linux-general",
    "linux-heavy",
    "mac-native",
    "mac-ios",
    "mac-tvos",
    "mac-watchos",
    "mac-visionos",
    "mac-release",
];

/// The pools a machine may join, from what it can do: the pools of the RUNIX design.
pub fn pools(platform: &str, has: impl Fn(&str) -> bool) -> Vec<String> {
    let mut pools: Vec<String> = Vec::new();
    match platform {
        "linux" => {
            pools.push("linux-general".to_owned());
            if has("docker") {
                pools.push("linux-heavy".to_owned());
            }
        }
        "macos" if has("xcode") => {
            pools.push("mac-native".to_owned());
            if has("ios_simulator") {
                pools.push("mac-ios".to_owned());
            }
            // The other platforms of Apple, each with its simulators.
            for (capability, pool) in [
                ("tvos_simulator", "mac-tvos"),
                ("watchos_simulator", "mac-watchos"),
                ("visionos_simulator", "mac-visionos"),
            ] {
                if has(capability) {
                    pools.push(pool.to_owned());
                }
            }
            // Releases need signing, which a project configures explicitly.
            if has("apple_signing") && has("archive") {
                pools.push("mac-release".to_owned());
            }
        }
        _ => {}
    }
    pools
}

/// The pools of a machine that was in `pools` with the capabilities `before`, now that it
/// has those of `now`: the pools its capabilities put it in follow them, the others stay.
pub fn pools_after(
    platform: &str,
    pools: &[String],
    before: &[Capability],
    now: &[Capability],
) -> Vec<String> {
    let of = |capabilities: &[Capability]| {
        self::pools(platform, |name| {
            capabilities.iter().any(|c| c.name == name && c.available)
        })
    };
    let (left, mut after) = (of(before), of(now));
    for pool in pools {
        if !left.contains(pool) && !after.contains(pool) {
            after.push(pool.clone());
        }
    }
    after
}

/// The name of this machine: that of its agent, when none is given.
pub fn host_name() -> String {
    System::host_name().unwrap_or_else(|_| "unknown".to_owned())
}

/// What this machine is, and what it can run.
pub fn detect(workdir: &Path) -> Profile {
    let memory = System::new().map_or(0, |mut system| {
        system.refresh_memory();
        system::memory(&system).0
    });
    let platform = std::env::consts::OS.to_owned();
    let os_version = System::long_os_version()
        .or_else(|_| System::os_version())
        .unwrap_or_else(|_| platform.clone());
    // The disk whose mount point holds the working directory (the longest match).
    let disk_free = system::disk(workdir).map_or(0, |d| d.available);
    let mut machine = Machine {
        gpus: 0,
        name: host_name(),
        platform: platform.clone(),
        execution: "real".to_owned(),
        architecture: architecture(std::env::consts::ARCH),
        os_version,
        cpus: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory,
        disk_free,
    };
    let (mut capabilities, simulators) = tools::detect(&platform);
    // Its GPUs: how many a job may ask for, and what they are.
    let gpus = tools::gpus(&platform);
    machine.gpus = u32::try_from(gpus.len()).unwrap_or(u32::MAX);
    capabilities.push(Capability {
        name: "gpu".to_owned(),
        available: !gpus.is_empty(),
        detail: if gpus.is_empty() {
            if platform == "macos" {
                "no GPU with Metal".to_owned()
            } else {
                "no NVIDIA GPU (nvidia-smi)".to_owned()
            }
        } else {
            gpus.join(", ")
        },
    });
    // The agent itself, and its version: what a server may require of its runners.
    capabilities.insert(
        0,
        Capability {
            name: AGENT.to_owned(),
            available: true,
            detail: env!("CARGO_PKG_VERSION").to_owned(),
        },
    );
    let pools = pools(&platform, |name| {
        capabilities.iter().any(|c| c.name == name && c.available)
    });
    Profile {
        machine,
        capabilities,
        simulators,
        pools,
        tags: Vec::new(),
        most: Most::default(),
    }
}

/// Whether `tag` may be a tag of a machine: letters, digits, `.`, `_`, `-` and `:`, at
/// most 64, as a job names it.
pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'))
}

/// The tags given on a command line (`gpu,eu-west`): each once, in order, or the first
/// that may not be one.
pub fn tags(given: &[String]) -> Result<Vec<String>, String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in given.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        if !valid_tag(tag) {
            return Err(format!(
                "`{tag}` is not a tag: letters, digits, `.`, `_`, `-` and `:`, 64 at most"
            ));
        }
        if !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_owned());
        }
    }
    Ok(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_follow_the_capabilities() {
        let none = |_: &str| false;
        let mac = |name: &str| matches!(name, "xcode" | "ios_simulator" | "archive");
        assert_eq!(pools("linux", none), ["linux-general"]);
        assert_eq!(
            pools("linux", |n| n == "docker"),
            ["linux-general", "linux-heavy"]
        );
        assert!(pools("macos", none).is_empty());
        assert_eq!(pools("macos", mac), ["mac-native", "mac-ios"]);
        let signing = |name: &str| mac(name) || name == "apple_signing";
        assert_eq!(
            pools("macos", signing),
            ["mac-native", "mac-ios", "mac-release"]
        );
        let every = |name: &str| mac(name) || name.ends_with("_simulator");
        assert_eq!(
            pools("macos", every),
            [
                "mac-native",
                "mac-ios",
                "mac-tvos",
                "mac-watchos",
                "mac-visionos"
            ]
        );
        assert!(pools("windows", |_| true).is_empty());
        let all = ["linux", "macos"].map(|platform| pools(platform, |_| true));
        assert_eq!(all.concat(), POOLS);
        assert_eq!(architecture("aarch64"), "arm64");
        assert_eq!(architecture("x86_64"), "x86_64");
    }

    #[test]
    fn tags_are_checked_and_kept_once() {
        let given = ["gpu".to_owned(), " eu-west ".to_owned(), "gpu".to_owned()];
        assert_eq!(tags(&given).unwrap(), ["gpu", "eu-west"]);
        assert!(
            tags(&["two words".to_owned()])
                .unwrap_err()
                .contains("`two words`")
        );
        assert!(valid_tag("cuda:12.4"));
        assert!(!valid_tag(""));
        assert!(!valid_tag(&"x".repeat(65)));
    }
}
