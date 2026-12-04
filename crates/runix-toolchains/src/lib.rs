//! The toolchains a job declares (`toolchains: { node: 22, go: "1.23" }`), as Travis CI
//! installs the version of a language a build asks for, but kept on the machine.
//!
//! - **Resolved** from the official index of the language: `22` is the latest Node.js
//!   22.x, `lts` the latest long-term support, `1.23` the latest Go 1.23.x, `latest`
//!   (or `stable`) the latest stable release; a whole version (`22.12.0`) is itself.
//! - **Downloaded** from the official site (nodejs.org, go.dev), for the system and the
//!   processor of the machine, and **checked**: its SHA-256 must be the one the site
//!   publishes (`SHASUMS256.txt` of Node.js, the index of Go), or nothing is installed.
//! - **Kept** in the cache of the machine (`~/.cache/runix/toolchains`, or
//!   `RUNIX_TOOLCHAINS`), one folder per version: the jobs that follow, of any
//!   pipeline, find it there. A whole version found there needs no network; a partial one
//!   is resolved again, and without network the newest one kept that matches is used.
//!
//! Its `bin` goes first in the `PATH` of the steps of the job.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The languages a job may declare, with where they come from.
pub const LANGUAGES: [(&str, &str); 2] = [("node", "nodejs.org"), ("go", "go.dev")];

/// Whether `language` is one RUNIX installs.
pub fn known(language: &str) -> bool {
    LANGUAGES.iter().any(|(l, _)| *l == language)
}

/// Where the toolchains of this machine are kept: `RUNIX_TOOLCHAINS`, or the cache folder
/// of the user.
pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUNIX_TOOLCHAINS").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) {
                "LOCALAPPDATA"
            } else {
                "HOME"
            })
            .map(|h| {
                if cfg!(windows) {
                    PathBuf::from(h)
                } else {
                    PathBuf::from(h).join(".cache")
                }
            })
        })
        .unwrap_or_else(std::env::temp_dir);
    cache.join("runix").join("toolchains")
}

/// A toolchain ready for a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    pub language: String,
    /// As asked (`22`).
    pub wanted: String,
    /// As installed (`22.12.0`).
    pub version: String,
    /// What goes first in the `PATH`.
    pub bin: PathBuf,
    pub how: How,
}

/// How it came to be on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum How {
    /// Already in its cache.
    Kept,
    /// Already in its cache, the newest one that matches: the index could not be read.
    KeptOffline(String),
    /// Downloaded, checked and installed now.
    Installed {
        url: String,
        sha256: String,
        bytes: u64,
        took: Duration,
    },
}

impl Toolchain {
    /// One line for the log of the job.
    pub fn describe(&self) -> String {
        let name = if self.wanted == self.version {
            format!("{} {}", self.language, self.version)
        } else {
            format!("{} {} → {}", self.language, self.wanted, self.version)
        };
        match &self.how {
            How::Kept => format!("toolchain {name}: in the cache of the machine"),
            How::KeptOffline(why) => format!(
                "toolchain {name}: in the cache of the machine (its index could not be read: {why})"
            ),
            How::Installed {
                url,
                sha256,
                bytes,
                took,
            } => format!(
                "toolchain {name}: installed from {url} ({:.1} MB in {:.1} s, sha256 {} checked), kept for the jobs that follow",
                *bytes as f64 / 1e6,
                took.as_secs_f64(),
                &sha256[..12.min(sha256.len())]
            ),
        }
    }
}

/// The toolchain of `language` at `wanted`, from the cache of the machine (`home`), or
/// installed there first.
pub fn ensure(home: &Path, language: &str, wanted: &str) -> Result<Toolchain, String> {
    let wanted = wanted.trim().trim_start_matches(['v', 'V']).to_owned();
    if !known(language) {
        return Err(format!(
            "no toolchain `{language}`: RUNIX installs {}",
            LANGUAGES.map(|(l, _)| l).join(", ")
        ));
    }
    if wanted.is_empty() {
        return Err(format!("toolchain {language}: no version"));
    }
    let dir = home.join(language);
    let ready = |version: &str, how: How| Toolchain {
        language: language.to_owned(),
        wanted: wanted.clone(),
        version: version.to_owned(),
        bin: dir.join(version).join("bin"),
        how,
    };
    // A whole version already kept: no network.
    if whole(&wanted) && installed(&dir, &wanted) {
        return Ok(ready(&wanted, How::Kept));
    }
    let release = match resolve(language, &wanted) {
        Ok(release) => release,
        Err(e) => {
            // Without its index, the newest kept that matches.
            let mut kept: Vec<String> = std::fs::read_dir(&dir)
                .map(|d| {
                    d.flatten()
                        .filter_map(|e| e.file_name().into_string().ok())
                        .filter(|v| installed(&dir, v) && matches(v, &wanted))
                        .collect()
                })
                .unwrap_or_default();
            kept.sort_by_key(|v| numbers(v));
            return match kept.pop() {
                Some(version) => Ok(ready(&version, How::KeptOffline(e))),
                None => Err(format!("toolchain {language} {wanted}: {e}")),
            };
        }
    };
    if installed(&dir, &release.version) {
        return Ok(ready(&release.version, How::Kept));
    }
    let started = Instant::now();
    let (sha256, bytes) = install(&dir, &release)
        .map_err(|e| format!("toolchain {language} {}: {e}", release.version))?;
    Ok(ready(
        &release.version,
        How::Installed {
            url: release.url,
            sha256,
            bytes,
            took: started.elapsed(),
        },
    ))
}

/// What to download for a version.
struct Release {
    version: String,
    url: String,
    /// As the site publishes it.
    sha256: String,
}

/// `22.12.0`, not `22` nor `lts`.
fn whole(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The numbers of a version, to sort them.
fn numbers(version: &str) -> Vec<u64> {
    version
        .split(['.', '-'])
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// Whether `version` (`22.12.0`) is one `wanted` (`22`, `22.12`, `22.12.0`) asks for.
fn matches(version: &str, wanted: &str) -> bool {
    if matches!(wanted, "latest" | "stable" | "lts" | "current") {
        return true;
    }
    let (have, want): (Vec<&str>, Vec<&str>) =
        (version.split('.').collect(), wanted.split('.').collect());
    want.len() <= have.len() && want.iter().zip(&have).all(|(w, h)| w == h)
}

/// A complete install: its folder holds what the archive held, and the mark.
fn installed(dir: &Path, version: &str) -> bool {
    dir.join(version).join(MARK).is_file()
}

/// Written last in the folder of a version: it is whole.
const MARK: &str = ".runix-installed";

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(600)))
        .user_agent(concat!("runix/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn get_text(url: &str) -> Result<String, String> {
    let mut r = agent().get(url).call().map_err(|e| format!("{url}: {e}"))?;
    r.body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| format!("{url}: {e}"))
}

/// The system and the processor of this machine, as each site names them.
fn platform(language: &str) -> Result<(&'static str, &'static str), String> {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        other => {
            return Err(format!(
                "no {language} toolchain installed by RUNIX for {other} yet"
            ));
        }
    };
    let arch = match (language, std::env::consts::ARCH) {
        ("node", "x86_64") => "x64",
        ("go", "x86_64") => "amd64",
        (_, "aarch64") => "arm64",
        (_, other) => return Err(format!("no {language} toolchain for the processor {other}")),
    };
    Ok((os, arch))
}

fn resolve(language: &str, wanted: &str) -> Result<Release, String> {
    match language {
        "node" => node(wanted),
        _ => go(wanted),
    }
}

#[derive(Deserialize)]
struct NodeRelease {
    version: String,
    #[serde(default)]
    lts: serde_json::Value,
}

fn node(wanted: &str) -> Result<Release, String> {
    let (os, arch) = platform("node")?;
    let index: Vec<NodeRelease> =
        serde_json::from_str(&get_text(NODE_INDEX)?).map_err(|e| format!("{NODE_INDEX}: {e}"))?;
    let found = index
        .iter()
        .map(|r| (r.version.trim_start_matches('v'), r))
        // Not an alpha, a beta or a release candidate.
        .filter(|(v, _)| !v.contains('-'))
        .find(|(v, r)| {
            if wanted == "lts" {
                !matches!(
                    r.lts,
                    serde_json::Value::Bool(false) | serde_json::Value::Null
                )
            } else {
                matches(v, wanted)
            }
        })
        .map(|(v, _)| v.to_owned())
        .ok_or_else(|| format!("Node.js has no release {wanted}"))?;
    let file = format!("node-v{found}-{os}-{arch}.tar.gz");
    let sums_url = format!("https://nodejs.org/dist/v{found}/SHASUMS256.txt");
    let sums = get_text(&sums_url)?;
    let sha256 = sums
        .lines()
        .find_map(|l| {
            let (sum, name) = l.split_once(char::is_whitespace)?;
            (name.trim() == file).then(|| sum.to_owned())
        })
        .ok_or_else(|| format!("{sums_url} names no {file}"))?;
    Ok(Release {
        url: format!("https://nodejs.org/dist/v{found}/{file}"),
        version: found,
        sha256,
    })
}

const NODE_INDEX: &str = "https://nodejs.org/dist/index.json";
const GO_INDEX: &str = "https://go.dev/dl/?mode=json&include=all";

#[derive(Deserialize)]
struct GoRelease {
    version: String,
    stable: bool,
    files: Vec<GoFile>,
}

#[derive(Deserialize)]
struct GoFile {
    filename: String,
    os: String,
    arch: String,
    sha256: String,
    kind: String,
}

fn go(wanted: &str) -> Result<Release, String> {
    let (os, arch) = platform("go")?;
    let index: Vec<GoRelease> =
        serde_json::from_str(&get_text(GO_INDEX)?).map_err(|e| format!("{GO_INDEX}: {e}"))?;
    // Go 1.21 and later name their first release `1.21.0`; older ones `1.20`.
    let release = index
        .iter()
        .filter(|r| r.stable)
        .find(|r| matches(r.version.trim_start_matches("go"), wanted))
        .ok_or_else(|| format!("Go has no stable release {wanted}"))?;
    let file = release
        .files
        .iter()
        .find(|f| f.kind == "archive" && f.os == os && f.arch == arch)
        .ok_or_else(|| format!("Go {} has no archive for {os}-{arch}", release.version))?;
    Ok(Release {
        version: release.version.trim_start_matches("go").to_owned(),
        url: format!("https://go.dev/dl/{}", file.filename),
        sha256: file.sha256.clone(),
    })
}

/// Downloads the archive of a release, checks its SHA-256, and unpacks it (its first
/// folder left out) into `dir/VERSION`; its SHA-256 and size.
fn install(dir: &Path, release: &Release) -> Result<(String, u64), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let unique = format!(
        "{}.partial-{}-{}",
        release.version,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let archive = dir.join(format!("{unique}.tar.gz"));
    let partial = dir.join(&unique);
    let result = (|| {
        let mut response = agent()
            .get(&release.url)
            .call()
            .map_err(|e| format!("{}: {e}", release.url))?;
        let mut reader = response.body_mut().as_reader();
        let mut file =
            std::fs::File::create(&archive).map_err(|e| format!("{}: {e}", archive.display()))?;
        let mut hasher = Sha256::new();
        let mut bytes = 0u64;
        let mut buffer = vec![0u8; 1 << 16];
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|e| format!("{}: {e}", release.url))?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            std::io::Write::write_all(&mut file, &buffer[..n]).map_err(|e| e.to_string())?;
            bytes += n as u64;
        }
        let sha256: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if !sha256.eq_ignore_ascii_case(&release.sha256) {
            return Err(format!(
                "{}: its SHA-256 is {sha256}, the site publishes {}: not installed",
                release.url, release.sha256
            ));
        }
        unpack(&archive, &partial)?;
        std::fs::write(partial.join(MARK), format!("{}\n{sha256}\n", release.url))
            .map_err(|e| e.to_string())?;
        let target = dir.join(&release.version);
        if std::fs::rename(&partial, &target).is_err() {
            // Another job installed it meanwhile: its copy stays.
            if !installed(dir, &release.version) {
                let _ = std::fs::remove_dir_all(&target);
                std::fs::rename(&partial, &target)
                    .map_err(|e| format!("{}: {e}", target.display()))?;
            }
        }
        Ok((sha256, bytes))
    })();
    let _ = std::fs::remove_file(&archive);
    let _ = std::fs::remove_dir_all(&partial);
    result
}

/// Unpacks a `.tar.gz` into `to`, its first folder left out; nothing outside `to`.
fn unpack(archive: &Path, to: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    tar.set_preserve_permissions(true);
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let inner: PathBuf = path.components().skip(1).collect();
        if inner.as_os_str().is_empty() {
            continue;
        }
        if inner
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(format!("{}: a path outside its folder", path.display()));
        }
        let target = to.join(&inner);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        entry
            .unpack(&target)
            .map_err(|e| format!("{}: {e}", inner.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_asked_and_found() {
        assert!(matches("22.12.0", "22"));
        assert!(matches("22.12.0", "22.12"));
        assert!(matches("22.12.0", "22.12.0"));
        assert!(!matches("22.12.0", "2"));
        assert!(!matches("1.23.4", "1.2"));
        assert!(matches("1.23.4", "latest"));
        assert!(whole("1.23.4") && !whole("1.23") && !whole("lts") && !whole("1.x.0"));
        let mut v = vec!["1.9.0", "1.23.4", "1.23.10"];
        v.sort_by_key(|v| numbers(v));
        assert_eq!(v, ["1.9.0", "1.23.4", "1.23.10"]);
    }

    #[test]
    fn an_unknown_language_is_refused() {
        let e = ensure(Path::new("/nonexistent"), "cobol", "1").unwrap_err();
        assert!(e.contains("RUNIX installs node, go"), "{e}");
    }
}
