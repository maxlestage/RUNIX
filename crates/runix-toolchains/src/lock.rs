//! `.runix/lock.toml`: the very toolchains and images a commit is built with, written by
//! `runix lock` and committed beside the workflow. For a toolchain, its version and the
//! SHA-256 of its archive on each platform (its SHA-512, for .NET); for an image, its digest.
//!
//! It holds no address: what a repository writes there would otherwise be downloaded and
//! run on the machine, outside the sandbox of its job. The address is computed from the
//! version, on the official site of the language, and the version is checked before it
//! names anything.

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::Deserialize;

use crate::known;

/// Where it is in a repository.
pub const FILE: &str = ".runix/lock.toml";

/// The platforms RUNIX installs toolchains on.
pub const PLATFORMS: [&str; 6] = [
    "linux-x86_64",
    "linux-arm64",
    "macos-x86_64",
    "macos-arm64",
    "windows-x86_64",
    "windows-arm64",
];

/// Those of the other archive of Swift, for a Linux with the libraries of Ubuntu 26.04.
pub const SWIFT: [&str; 2] = ["ubuntu2604-x86_64", "ubuntu2604-arm64"];

/// The largest one read.
pub const LARGEST: u64 = 1 << 20;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    version: u32,
    #[serde(default, rename = "toolchain")]
    pub toolchains: Vec<Locked>,
    #[serde(default, rename = "image")]
    pub images: Vec<Image>,
}

/// A toolchain, as the workflow asks for it and as it is given.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locked {
    pub language: String,
    /// `22`, as the workflow says.
    pub wanted: String,
    /// `22.12.0`.
    pub version: String,
    /// The date of the build, for a language whose version is built several times (Python).
    #[serde(default)]
    pub build: Option<String>,
    /// The SHA-256 of its archive, by platform.
    #[serde(default)]
    pub sha256: BTreeMap<String, String>,
    /// Its SHA-512, when it is what its site publishes (.NET).
    #[serde(default)]
    pub sha512: BTreeMap<String, String>,
}

impl Locked {
    /// The sum of its archive for a platform: its SHA-256, or its SHA-512.
    pub fn sum(&self, platform: &str) -> Option<&String> {
        (self.sha256.get(platform)).or_else(|| self.sha512.get(platform))
    }

    /// The platforms it is locked for.
    pub fn platforms(&self) -> Vec<&str> {
        let all = self.sha256.keys().chain(self.sha512.keys());
        all.map(String::as_str).collect()
    }
}

/// An image, as the workflow names it, and the digest of what it is.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    pub name: String,
    pub digest: String,
}

/// A version as asked, without its `v`: how a lock names it.
pub fn wanted(version: &str) -> &str {
    version.trim().trim_start_matches(['v', 'V'])
}

/// Whether an image is named by its digest already: nothing to lock.
pub fn pinned(image: &str) -> bool {
    image
        .split_once('@')
        .is_some_and(|(_, digest)| is_digest(digest))
}

fn is_sha256(text: &str) -> bool {
    is_sum(text, 64)
}

/// The digits of a sum, as `runix lock` writes them.
fn is_sum(text: &str, digits: usize) -> bool {
    text.len() == digits
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(is_sha256)
}

/// A version names a file of a site: letters, digits and a few signs, from a letter or a
/// digit, never `..`.
fn is_version(text: &str) -> bool {
    text.len() <= 64
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !text.contains("..")
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

/// The name of an image, never an option of a command nor two lines.
pub fn is_image(name: &str) -> bool {
    name.len() <= 512
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'/' | b':' | b'@')
        })
}

impl Lock {
    pub fn new(toolchains: Vec<Locked>, images: Vec<Image>) -> Lock {
        Lock {
            version: 1,
            toolchains,
            images,
        }
    }

    /// The lock of a repository; an error when anything in it is not what `runix lock`
    /// writes.
    pub fn parse(text: &str) -> Result<Lock, String> {
        let lock: Lock = toml::from_str(text).map_err(|e| {
            let at = e
                .span()
                .map(|s| text[..s.start.min(text.len())].lines().count().max(1))
                .map_or(String::new(), |line| format!(", line {line}"));
            format!("{FILE}{at}: {}", e.message())
        })?;
        let wrong = |what: String| Err(format!("{FILE}: {what}"));
        if lock.version != 1 {
            return wrong(format!(
                "version {} is not one this RUNIX reads (1): update it",
                lock.version
            ));
        }
        for t in &lock.toolchains {
            if !known(&t.language) {
                return wrong(format!("`{}` is no language RUNIX installs", t.language));
            }
            if !is_version(&t.version) || !is_version(&t.wanted) {
                return wrong(format!("{}: `{}` is not a version", t.language, t.version));
            }
            if let Some(build) = &t.build
                && !(build.len() <= 16 && build.bytes().all(|b| b.is_ascii_digit()))
            {
                return wrong(format!("{}: `{build}` is not a build", t.language));
            }
            for (sums, digits, kind) in [(&t.sha256, 64, "SHA-256"), (&t.sha512, 128, "SHA-512")] {
                for (platform, sum) in sums {
                    let platform = platform.as_str();
                    let swift = t.language == "swift" && SWIFT.contains(&platform);
                    if !PLATFORMS.contains(&platform) && !swift {
                        return wrong(format!("{}: `{platform}` is not a platform", t.language));
                    }
                    if !is_sum(sum, digits) {
                        return wrong(format!("{}: `{sum}` is not a {kind}", t.language));
                    }
                }
            }
        }
        for i in &lock.images {
            if !is_image(&i.name) {
                return wrong(format!("`{}` is not the name of an image", i.name));
            }
            if !is_digest(&i.digest) {
                return wrong(format!("{}: `{}` is not a digest", i.name, i.digest));
            }
        }
        Ok(lock)
    }

    /// What is given for `language` at `version`, as the workflow asks for it.
    pub fn toolchain(&self, language: &str, version: &str) -> Result<&Locked, String> {
        self.toolchains
            .iter()
            .find(|t| t.language == language && t.wanted == wanted(version))
            .ok_or_else(|| {
                format!("toolchain {language} {version} is not in {FILE}: run `runix lock`")
            })
    }

    /// The very image `name` is, to give Docker: `rust:1@sha256:…`; itself when the
    /// workflow says its digest already.
    pub fn image(&self, name: &str) -> Result<String, String> {
        if pinned(name) {
            return Ok(name.to_owned());
        }
        self.images
            .iter()
            .find(|i| i.name == name)
            .map(|i| format!("{}@{}", i.name, i.digest))
            .ok_or_else(|| format!("image {name} is not in {FILE}: run `runix lock`"))
    }

    /// The file, always written the same for the same content.
    pub fn text(&self) -> String {
        let mut out = String::from(
            "# Written by `runix lock`, to commit: what this repository is built with.\n# `runix lock --update` moves to the versions of the day.\nversion = 1\n",
        );
        let mut toolchains: Vec<&Locked> = self.toolchains.iter().collect();
        toolchains.sort_by_key(|t| (&t.language, &t.wanted));
        for t in toolchains {
            let _ = write!(
                out,
                "\n[[toolchain]]\nlanguage = \"{}\"\nwanted = \"{}\"\nversion = \"{}\"\n",
                t.language, t.wanted, t.version
            );
            if let Some(build) = &t.build {
                let _ = writeln!(out, "build = \"{build}\"");
            }
            // One by line: a change reads well.
            for (sums, kind) in [(&t.sha256, "sha256"), (&t.sha512, "sha512")] {
                if !sums.is_empty() {
                    let _ = writeln!(out, "[toolchain.{kind}]");
                }
                for (platform, sum) in sums {
                    let _ = writeln!(out, "{platform} = \"{sum}\"");
                }
            }
        }
        let mut images: Vec<&Image> = self.images.iter().collect();
        images.sort_by_key(|i| &i.name);
        for i in images {
            let _ = write!(
                out,
                "\n[[image]]\nname = \"{}\"\ndigest = \"{}\"\n",
                i.name, i.digest
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn lock() -> Lock {
        Lock::new(
            vec![Locked {
                language: "python".into(),
                wanted: "3.13".into(),
                version: "3.13.1".into(),
                build: Some("20251201".into()),
                sha256: [("linux-x86_64".to_owned(), SUM.to_owned())].into(),
                sha512: [("macos-arm64".to_owned(), SUM.repeat(2))].into(),
            }],
            vec![Image {
                name: "ghcr.io/acme/tool:1".into(),
                digest: format!("sha256:{SUM}"),
            }],
        )
    }

    #[test]
    fn it_reads_what_it_writes() {
        let text = lock().text();
        assert_eq!(Lock::parse(&text).unwrap(), lock());
        assert_eq!(
            lock().toolchain("python", "v3.13").unwrap().version,
            "3.13.1"
        );
        assert_eq!(
            lock().toolchain("go", "1.23").unwrap_err(),
            "toolchain go 1.23 is not in .runix/lock.toml: run `runix lock`"
        );
        assert_eq!(
            lock().image("ghcr.io/acme/tool:1").unwrap(),
            format!("ghcr.io/acme/tool:1@sha256:{SUM}")
        );
        let already = format!("rust@sha256:{SUM}");
        assert_eq!(lock().image(&already).unwrap(), already);
        assert!(lock().image("rust:1").is_err());
    }

    #[test]
    fn it_holds_nothing_else() {
        let text = lock().text();
        for (from, to, why) in [
            (
                "version = \"3.13.1\"",
                "version = \"../../x\"",
                "is not a version",
            ),
            (
                "version = \"3.13.1\"",
                "version = \"3..1\"",
                "is not a version",
            ),
            (
                "version = \"3.13.1\"",
                "version = \"3.13.1/x\"",
                "is not a version",
            ),
            ("build = \"20251201\"", "build = \"../1\"", "is not a build"),
            (
                "build = \"20251201\"",
                "url = \"https://evil.example/x\"",
                "unknown field `url`",
            ),
            ("linux-x86_64", "plan9-x86_64", "is not a platform"),
            (
                "linux-x86_64 = \"0123",
                "linux-x86_64 = \"ABCD",
                "is not a SHA-256",
            ),
            (
                "macos-arm64 = \"0123",
                "macos-arm64 = \"123",
                "is not a SHA-512",
            ),
            ("\"python\"", "\"cobol\"", "is no language"),
            ("\"ghcr.io", "\"--privileged", "is not the name of an image"),
            ("\"sha256:01", "\"sha512:01", "is not a digest"),
            (
                "version = 1\n",
                "version = 2\n",
                "is not one this RUNIX reads",
            ),
        ] {
            assert!(text.contains(from), "{from}");
            let e = Lock::parse(&text.replacen(from, to, 1)).unwrap_err();
            assert!(e.starts_with(".runix/lock.toml") && e.contains(why), "{e}");
        }
    }
}
