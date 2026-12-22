//! The toolchains a job declares (`toolchains: { node: 22, go: "1.23", rust: stable,
//! python: "3.13", java: 21, rythme: latest }`), as Travis CI installs the version of a
//! language a build asks for, but kept on the machine.
//!
//! - **Resolved** from the index of the language: `22` is the latest Node.js 22.x, `lts`
//!   the latest long-term support (Node.js, Java), `1.23` the latest Go 1.23.x, `1.84`
//!   the latest Rust 1.84.x, `stable`/`beta`/`nightly` a Rust channel, `3.13` the latest
//!   CPython 3.13.x, `21` the latest Java 21, `latest` (or `stable`) the latest stable
//!   release; a whole version (`22.12.0`) is itself. Rythme publishes no index: a partial
//!   version is its latest one, or one kept.
//! - **Downloaded** for the system and the processor of the machine: Node.js from
//!   nodejs.org, Go from go.dev, Rust from static.rust-lang.org (its whole installer,
//!   run into the cache), Java from Eclipse Temurin (Adoptium), CPython from
//!   python-build-standalone (the builds `uv` uses; python.org has none for Linux),
//!   Rythme from the site of its releases. It is **checked**: its SHA-256 must be the one
//!   its source publishes, or nothing is installed.
//! - **Kept** in the cache of the machine (`~/.cache/runix/toolchains`, or
//!   `RUNIX_TOOLCHAINS`), one folder per version: the jobs that follow, of any
//!   pipeline, find it there. A whole version found there needs no network; a partial one
//!   is resolved again, and without network the newest one kept that matches is used.
//!
//! Its `bin` goes first in the `PATH` of the steps of the job (and Java's folder is its
//! `JAVA_HOME`). The downloads trust the authorities of `SSL_CERT_FILE` when it is set,
//! as curl does, for the machines behind a proxy that inspects TLS.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

mod rythme;

/// The languages a job may declare, with where they come from.
pub const LANGUAGES: [(&str, &str); 6] = [
    ("node", "nodejs.org"),
    ("go", "go.dev"),
    ("rust", "static.rust-lang.org"),
    ("python", "python-build-standalone"),
    ("java", "Eclipse Temurin (api.adoptium.net)"),
    ("rythme", "the site of its releases"),
];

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
    /// What the steps are also given (`JAVA_HOME`).
    pub env: Vec<(String, String)>,
    pub how: How,
}

/// How it came to be on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum How {
    /// Already in its cache.
    Kept,
    /// Already in its cache, the newest one that matches: the index could not be read.
    KeptOffline(String),
    /// Already in its cache, the newest one that matches: the latest one, this one, does
    /// not, and the language has no index of the others.
    KeptUnlisted(String),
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
            How::KeptUnlisted(latest) => format!(
                "toolchain {name}: in the cache of the machine (the newest there that matches: the latest is {latest}, and there is no index of the others)"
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
    from(rythme::RELEASES, home, language, wanted)
}

/// [`ensure`] for Rythme, its releases at another address laid out the same: a server of
/// the tests, that answers what the real one does not today.
#[doc(hidden)]
pub fn ensure_rythme_from(releases: &str, home: &Path, wanted: &str) -> Result<Toolchain, String> {
    from(releases, home, "rythme", wanted)
}

fn from(
    rythme_releases: &str,
    home: &Path,
    language: &str,
    wanted: &str,
) -> Result<Toolchain, String> {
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
    let ready = |version: &str, how: How| {
        // A JDK for macOS keeps its tools in Contents/Home.
        let mut root = dir.join(version);
        if root.join("Contents/Home/bin").is_dir() {
            root = root.join("Contents/Home");
        }
        Toolchain {
            language: language.to_owned(),
            wanted: wanted.clone(),
            version: version.to_owned(),
            bin: root.join("bin"),
            env: if language == "java" {
                vec![("JAVA_HOME".into(), root.display().to_string())]
            } else {
                Vec::new()
            },
            how,
        }
    };
    // A whole version already kept: no network.
    if whole(&wanted) && installed(&dir, &wanted) {
        return Ok(ready(&wanted, How::Kept));
    }
    if language == "rythme" {
        return rythme::ensure(rythme_releases, &dir, &wanted)
            .map(|(version, how)| ready(&version, how))
            .map_err(|e| format!("toolchain rythme {wanted}: {e}"));
    }
    let release = match resolve(language, &wanted) {
        Ok(release) => release,
        Err(e) => {
            // Without its index, the newest kept that matches.
            return match kept(&dir, &wanted).pop() {
                Some(version) => Ok(ready(&version, How::KeptOffline(e))),
                None => Err(format!("toolchain {language} {wanted}: {e}")),
            };
        }
    };
    if installed(&dir, &release.version) {
        return Ok(ready(&release.version, How::Kept));
    }
    let started = Instant::now();
    let (version, sha256, bytes) = install(&dir, &release)
        .map_err(|e| format!("toolchain {language} {}: {e}", release.version))?;
    Ok(ready(
        &version,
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
    holds: Holds,
}

/// What an archive holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holds {
    /// The toolchain, in a folder.
    Folder,
    /// An installer to run (`install.sh` of Rust), in a folder.
    Installer,
    /// The program alone (`rythme`), that says its version.
    Program,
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
        // Not a beta nor a nightly (`nightly-2026-12-03`).
        return !version.contains('-');
    }
    if version.starts_with(&format!("{wanted}-")) {
        return true;
    }
    let (have, want): (Vec<&str>, Vec<&str>) =
        (version.split('.').collect(), wanted.split('.').collect());
    want.len() <= have.len() && want.iter().zip(&have).all(|(w, h)| w == h)
}

/// The versions kept in `dir` that `wanted` asks for, the newest last.
fn kept(dir: &Path, wanted: &str) -> Vec<String> {
    let mut kept: Vec<String> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|v| installed(dir, v) && matches(v, wanted))
                .collect()
        })
        .unwrap_or_default();
    kept.sort_by_key(|v| numbers(v));
    kept
}

/// A complete install: its folder holds what the archive held, and the mark.
fn installed(dir: &Path, version: &str) -> bool {
    dir.join(version).join(MARK).is_file()
}

/// Written last in the folder of a version: it is whole.
const MARK: &str = ".runix-installed";

/// The certificates of `SSL_CERT_FILE`, when it names a bundle (as curl and OpenSSL
/// read it): behind a proxy that inspects TLS, its authority is there.
fn roots() -> Option<ureq::tls::RootCerts> {
    let path = std::env::var_os("SSL_CERT_FILE").filter(|p| !p.is_empty())?;
    let pem = std::fs::read(path).ok()?;
    let certs: Vec<_> = ureq::tls::parse_pem(&pem)
        .filter_map(|item| match item {
            Ok(ureq::tls::PemItem::Certificate(cert)) => Some(cert),
            _ => None,
        })
        .collect();
    (!certs.is_empty()).then(|| ureq::tls::RootCerts::new_with_certs(&certs))
}

fn agent() -> ureq::Agent {
    let mut config = ureq::Agent::config_builder();
    if let Some(roots) = roots() {
        config = config.tls_config(ureq::tls::TlsConfig::builder().root_certs(roots).build());
    }
    config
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
        (_, "x86_64") => "x86_64",
        (_, other) => return Err(format!("no {language} toolchain for the processor {other}")),
    };
    Ok((os, arch))
}

fn resolve(language: &str, wanted: &str) -> Result<Release, String> {
    match language {
        "node" => node(wanted),
        "go" => go(wanted),
        "rust" => rust(wanted),
        "python" => python(wanted),
        _ => java(wanted),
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
        holds: Holds::Folder,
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
        holds: Holds::Folder,
    })
}

/// The target of Rust and of python-build-standalone for this machine.
fn triple(language: &str) -> Result<String, String> {
    let (os, arch) = platform(language)?;
    let arch = if arch == "arm64" { "aarch64" } else { arch };
    Ok(match os {
        "linux" => format!("{arch}-unknown-linux-gnu"),
        _ => format!("{arch}-apple-darwin"),
    })
}

/// A value of a TOML line `key = "value"` in the section `[section]` of a manifest.
fn toml_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let header = format!("[{section}]");
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line == header;
            continue;
        }
        if inside
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}

fn rust(wanted: &str) -> Result<Release, String> {
    let target = triple("rust")?;
    let channel = match wanted {
        "latest" => "stable",
        other => other,
    };
    let url = format!("https://static.rust-lang.org/dist/channel-rust-{channel}.toml");
    let manifest = get_text(&url).map_err(|e| format!("Rust has no release {wanted} ({e})"))?;
    let section = format!("pkg.rust.target.{target}");
    if toml_value(&manifest, &section, "available") != Some("true") {
        return Err(format!("Rust {wanted} has nothing for {target}"));
    }
    let number = toml_value(&manifest, "pkg.rust", "version")
        .and_then(|v| v.split_whitespace().next())
        .ok_or_else(|| format!("{url}: no version"))?;
    // A beta or a nightly changes from day to day: named by its date.
    let version = match channel {
        "beta" | "nightly" => format!(
            "{channel}-{}",
            manifest
                .lines()
                .find_map(|l| l.strip_prefix("date = "))
                .unwrap_or(number)
                .trim_matches('"')
        ),
        _ => number.to_owned(),
    };
    Ok(Release {
        version,
        url: toml_value(&manifest, &section, "url")
            .ok_or_else(|| format!("{url}: no archive for {target}"))?
            .to_owned(),
        sha256: toml_value(&manifest, &section, "hash")
            .ok_or_else(|| format!("{url}: no SHA-256 for {target}"))?
            .to_owned(),
        holds: Holds::Installer,
    })
}

const PYTHON_LATEST: &str = "https://raw.githubusercontent.com/astral-sh/python-build-standalone/latest-release/latest-release.json";

fn python(wanted: &str) -> Result<Release, String> {
    #[derive(Deserialize)]
    struct Latest {
        asset_url_prefix: String,
    }
    let suffix = format!("-{}-install_only.tar.gz", triple("python")?);
    let latest: Latest = serde_json::from_str(&get_text(PYTHON_LATEST)?)
        .map_err(|e| format!("{PYTHON_LATEST}: {e}"))?;
    let sums_url = format!("{}/SHA256SUMS", latest.asset_url_prefix);
    let sums = get_text(&sums_url)?;
    // `cpython-3.13.18+20261201-x86_64-unknown-linux-gnu-install_only.tar.gz`
    let mut found: Vec<(String, String, String)> = sums
        .lines()
        .filter_map(|l| {
            let (sum, name) = l.split_once(char::is_whitespace)?;
            let name = name.trim();
            let version = name.strip_prefix("cpython-")?.strip_suffix(&suffix)?;
            let (version, _) = version.split_once('+')?;
            // Not an alpha, a beta or a release candidate.
            version
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.')
                .then(|| (version.to_owned(), name.to_owned(), sum.to_owned()))
        })
        .filter(|(version, _, _)| matches(version, wanted))
        .collect();
    found.sort_by_key(|(v, _, _)| numbers(v));
    let (version, name, sha256) = found.pop().ok_or_else(|| {
        format!("CPython has no build {wanted} in the latest release of python-build-standalone")
    })?;
    Ok(Release {
        version,
        url: format!("{}/{name}", latest.asset_url_prefix),
        sha256,
        holds: Holds::Folder,
    })
}

fn java(wanted: &str) -> Result<Release, String> {
    #[derive(Deserialize)]
    struct Available {
        most_recent_lts: u32,
        most_recent_feature_release: u32,
    }
    #[derive(Deserialize)]
    struct Asset {
        binary: Binary,
        release_name: String,
    }
    #[derive(Deserialize)]
    struct Binary {
        package: Package,
    }
    #[derive(Deserialize)]
    struct Package {
        link: String,
        checksum: String,
    }
    let feature = match wanted {
        "lts" | "latest" | "stable" => {
            let url = "https://api.adoptium.net/v3/info/available_releases";
            let available: Available =
                serde_json::from_str(&get_text(url)?).map_err(|e| format!("{url}: {e}"))?;
            if wanted == "lts" {
                available.most_recent_lts
            } else {
                available.most_recent_feature_release
            }
        }
        other => other.parse().map_err(|_| {
            format!("Java: `{other}` is not a version Temurin gives: a feature version (21), lts or latest")
        })?,
    };
    let (os, arch) = platform("java")?;
    let (os, arch) = (
        if os == "darwin" { "mac" } else { os },
        if arch == "arm64" { "aarch64" } else { "x64" },
    );
    let url = format!(
        "https://api.adoptium.net/v3/assets/latest/{feature}/hotspot?architecture={arch}&image_type=jdk&os={os}&vendor=eclipse"
    );
    let assets: Vec<Asset> =
        serde_json::from_str(&get_text(&url)?).map_err(|e| format!("{url}: {e}"))?;
    let asset = assets
        .into_iter()
        .find(|a| a.binary.package.link.ends_with(".tar.gz"))
        .ok_or_else(|| format!("Temurin has no Java {feature} for {os}-{arch}"))?;
    Ok(Release {
        version: asset
            .release_name
            .trim_start_matches("jdk-")
            .trim_start_matches("jdk")
            .to_owned(),
        url: asset.binary.package.link,
        sha256: asset.binary.package.checksum,
        holds: Holds::Folder,
    })
}

/// Downloads the archive of a release, checks its SHA-256, and unpacks it (its first
/// folder left out) into `dir/VERSION`; its version, SHA-256 and size.
fn install(dir: &Path, release: &Release) -> Result<(String, String, u64), String> {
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
        let mut version = release.version.clone();
        if release.holds == Holds::Program {
            let bin = partial.join("bin");
            unpack(&archive, &bin, 0)?;
            version = rythme::version_of(&bin, release)?;
        } else if release.holds == Holds::Installer {
            // Its installer, run into the folder of the version.
            let staging = dir.join(format!("{unique}.staging"));
            let ran = unpack(&archive, &staging, 1).and_then(|()| {
                let out = std::process::Command::new("sh")
                    .arg(staging.join("install.sh"))
                    .arg(format!("--prefix={}", partial.display()))
                    .arg("--disable-ldconfig")
                    .output()
                    .map_err(|e| format!("install.sh: {e}"))?;
                if out.status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "install.sh: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ))
                }
            });
            let _ = std::fs::remove_dir_all(&staging);
            ran?;
        } else {
            unpack(&archive, &partial, 1)?;
        }
        std::fs::write(partial.join(MARK), format!("{}\n{sha256}\n", release.url))
            .map_err(|e| e.to_string())?;
        let target = dir.join(&version);
        if std::fs::rename(&partial, &target).is_err() {
            // Another job installed it meanwhile: its copy stays.
            if !installed(dir, &version) {
                let _ = std::fs::remove_dir_all(&target);
                std::fs::rename(&partial, &target)
                    .map_err(|e| format!("{}: {e}", target.display()))?;
            } else if release.holds == Holds::Program {
                rythme::again(&partial, &target)?;
            }
        }
        Ok((version, sha256, bytes))
    })();
    let _ = std::fs::remove_file(&archive);
    let _ = std::fs::remove_dir_all(&partial);
    result
}

/// Unpacks a `.tar.gz` into `to`, its first `skip` folders left out; nothing outside
/// `to`.
fn unpack(archive: &Path, to: &Path, skip: usize) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    tar.set_preserve_permissions(true);
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let inner: PathBuf = path.components().skip(skip).collect();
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
        assert!(
            e.contains("RUNIX installs node, go, rust, python, java, rythme"),
            "{e}"
        );
    }
}
