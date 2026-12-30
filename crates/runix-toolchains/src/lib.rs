//! The toolchains a job declares (`toolchains: { node: 22, go: "1.23", rust: stable,
//! python: "3.13", java: 21, dotnet: 10, bun: 1, deno: 2, dart: 3, flutter: 3, swift: 6, rythme: latest }`), as Travis CI installs the version of a
//! language a build asks for, but kept on the machine.
//!
//! - **Resolved** from the index of the language: `22` is the latest Node.js 22.x, `lts`
//!   the latest long-term support (Node.js, Java), `1.23` the latest Go 1.23.x, `1.84`
//!   the latest Rust 1.84.x, `stable`/`beta`/`nightly` a Rust channel, `3.13` the latest
//!   CPython 3.13.x, `21` the latest Java 21, `latest` (or `stable`) the latest stable
//!   release; a whole version (`22.12.0`) is itself. Without the list of the versions of
//!   Rythme on its site, a partial one is its latest one, or one kept.
//! - **Downloaded** for the system and the processor of the machine: Node.js from
//!   nodejs.org, Go from go.dev, Rust from static.rust-lang.org (its whole installer,
//!   run into the cache; on Windows, that has no shell to run it, what it would copy but
//!   the documentation), Java from Eclipse Temurin (Adoptium), CPython from
//!   python-build-standalone (the builds `uv` uses; python.org has none for Linux),
//!   the SDK of .NET from Microsoft (builds.dotnet.microsoft.com), Bun from its releases,
//!   Deno from dl.deno.land, Dart from its archive (dart.dev), Flutter from its own, Rythme from the site of its releases. It is **checked**: its
//!   SHA-256 (its SHA-512, for .NET) must be the one its source publishes, or nothing is installed. A site that fails (a 504, an archive
//!   cut in the middle) is asked again, for some forty seconds.
//! - **Kept** in the cache of the machine (`~/.cache/runix/toolchains`, or
//!   `RUNIX_TOOLCHAINS`), one folder per version: the jobs that follow, of any
//!   pipeline, find it there. A whole version found there needs no network; a partial one
//!   is resolved again, and without network the newest one kept that matches is used. One
//!   that no job has used for long is removed ([`stored`]). Node.js and Python are put
//!   back as installed for a job alone with them (`fresh`).
//!
//! With a `.runix/lock.toml` in the repository ([`lock`]), the very build it says, checked
//! against its SHA-256, in a folder named by it: a job without a lock never gets that one.
//!
//! Its `bin` goes first in the `PATH` of the steps of the job (and Java's folder is its
//! `JAVA_HOME`). The downloads trust the authorities of `SSL_CERT_FILE` when it is set,
//! as curl does, for the machines behind a proxy that inspects TLS.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256, Sha512};

mod again;
mod fresh;
pub mod lock;
mod placing;
mod rythme;
pub mod stored;
mod swift;
mod unpacked;

use again::{Fault, Haste, patiently};
pub use again::{Until, until};
pub use placing::{Placing, placing};
use unpacked::{components, settle, unpack};

/// The languages a job may declare, with where they come from.
pub const LANGUAGES: [(&str, &str); 12] = [
    ("node", "nodejs.org"),
    ("go", "go.dev"),
    ("rust", "static.rust-lang.org"),
    ("python", "python-build-standalone"),
    ("java", "Eclipse Temurin (api.adoptium.net)"),
    ("rythme", "the site of its releases"),
    ("dotnet", "builds.dotnet.microsoft.com"),
    ("bun", "the releases of oven-sh/bun"),
    ("deno", "dl.deno.land"),
    ("dart", "the archive of dart.dev"),
    ("flutter", "the archive of flutter.dev"),
    ("swift", "swift.org"),
];

/// Whether `language` is one RUNIX installs.
pub fn known(language: &str) -> bool {
    LANGUAGES.iter().any(|(l, _)| *l == language)
}

/// Where they are kept when the cache folder of the user cannot be written to.
static INSTEAD: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keeps the toolchains in `dir` from now on when nobody said where and there is no
/// making the cache folder of the user: one without a home, as a container run under any
/// number has, or on a disk that is read-only. The folder that is not used, if so.
pub fn or_in(dir: PathBuf) -> Option<PathBuf> {
    let usual = home();
    let named = std::env::var_os("RUNIX_TOOLCHAINS").is_some_and(|d| !d.is_empty());
    if named || std::fs::create_dir_all(&usual).is_ok() {
        return None;
    }
    INSTEAD.set(dir).is_ok().then_some(usual)
}

/// Where the toolchains of this machine are kept: `RUNIX_TOOLCHAINS`, or the cache folder
/// of the user (see [`or_in`]).
pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUNIX_TOOLCHAINS").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = INSTEAD.get() {
        return dir.clone();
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
    /// The date of its build, for Python: the same version is built several times.
    pub build: Option<String>,
    /// The SHA-256 of the archive it was installed from.
    pub sha256: Option<String>,
    /// Where this archive was.
    pub url: Option<String>,
    /// What goes first in the `PATH`.
    pub bin: PathBuf,
    /// What goes there next: on Windows, the programs `pip` installs, in a folder of
    /// their own (`Scripts`).
    pub scripts: Option<PathBuf>,
    /// What the steps are also given (`JAVA_HOME`).
    pub env: Vec<(String, String)>,
    pub how: How,
    /// Its folder in the cache of the machine.
    pub at: PathBuf,
    /// What the jobs before had changed in it, put back as installed for this one.
    pub undone: Vec<PathBuf>,
    /// Nobody removes it as long as this lives.
    pub hold: stored::Hold,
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
        let undone = match &self.undone[..] {
            [] => String::new(),
            [first, others @ ..] => format!(
                "; put back as installed: what a job before had changed in it is undone ({}{})",
                first.display(),
                match others.len() {
                    0 => String::new(),
                    n => format!(" and {n} more"),
                }
            ),
        };
        match &self.how {
            How::Kept => format!("toolchain {name}: in the cache of the machine{undone}"),
            How::KeptOffline(why) => format!(
                "toolchain {name}: in the cache of the machine (its index could not be read: {why}){undone}"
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

/// The platform of this machine, as a lock names it.
pub fn here() -> Result<Platform, String> {
    Platform::named(&format!(
        "{}-{}",
        std::env::consts::OS,
        match std::env::consts::ARCH {
            "aarch64" => "arm64",
            other => other,
        }
    ))
}

/// The platform of this machine, as a lock names it for `language`: Swift has two archives
/// for a Linux.
pub fn here_for(language: &str) -> Result<Platform, String> {
    let here = here()?;
    let newer = language == "swift" && here.system() == System::Linux;
    match newer && swift::newer(Path::new("/")) {
        true => Ok(here.newer()),
        false => Ok(here),
    }
}

/// Whether what the site of a language publishes for Linux runs on this one: all but Go
/// (and Rythme, which says it when it is tried) need the C library of GNU, whose loader is
/// always at the same place. Said before anything is downloaded.
fn runs_here(language: &str) -> Result<(), String> {
    if language == "swift"
        && let Some(why) = swift::elsewhere(std::env::consts::OS)
    {
        return Err(why.into());
    }
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let loader = match std::env::consts::ARCH {
        "x86_64" => "/lib64/ld-linux-x86-64.so.2",
        "aarch64" => "/lib/ld-linux-aarch64.so.1",
        _ => return Ok(()),
    };
    needs(language, Path::new(loader))
}

fn needs(language: &str, loader: &Path) -> Result<(), String> {
    if matches!(language, "go" | "rythme") || loader.exists() {
        return Ok(());
    }
    Err(format!(
        "this machine has no glibc ({} is not there, as on Alpine), and the {language} \
         published for Linux needs it: use `container:` with an image that has {language}, \
         install it on the machine, or give the job to another one",
        loader.display()
    ))
}

/// The toolchain a lock says, from the cache of the machine (`home`), or installed there
/// first: this version, this build, and this SHA-256 or nothing.
pub fn ensure_locked(home: &Path, locked: &lock::Locked) -> Result<Toolchain, String> {
    ensure_locked_from(rythme::RELEASES, home, locked)
}

/// [`ensure_locked`], the releases of Rythme at another address laid out the same.
#[doc(hidden)]
pub fn ensure_locked_from(
    rythme_releases: &str,
    home: &Path,
    locked: &lock::Locked,
) -> Result<Toolchain, String> {
    let name = format!("toolchain {} {}", locked.language, locked.version);
    runs_here(&locked.language).map_err(|e| format!("{name}: {e}"))?;
    let platform = here_for(&locked.language).map_err(|e| format!("{name}: {e}"))?;
    let sum = locked.sum(platform.name).ok_or_else(|| {
        format!(
            "{name} is not locked for {}: run `runix lock --update {}`",
            platform.name, locked.language
        )
    })?;
    let release = Release {
        version: locked.version.clone(),
        url: address(
            rythme_releases,
            &locked.language,
            &locked.version,
            locked.build.as_deref(),
            platform,
        )
        .map_err(|e| format!("{name}: {e}"))?,
        sum: sum.clone(),
        holds: match locked.language.as_str() {
            "rust" => Holds::Installer,
            "rythme" => Holds::Program,
            "deno" | "dotnet" => Holds::Bare,
            _ => Holds::Folder,
        },
        build: locked.build.clone(),
        signature: None,
    };
    stored::held(home, || {
        by_sum(home, &locked.language, &locked.wanted, &release).map_err(|e| format!("{name}: {e}"))
    })
}

/// The build `release` is, in a folder named by its SHA-256 (or by as much of its SHA-512).
fn by_sum(
    home: &Path,
    language: &str,
    wanted: &str,
    release: &Release,
) -> Result<Toolchain, String> {
    let dir = home.join("locked").join(language);
    let folder = &release.sum[..64.min(release.sum.len())];
    let how = if installed(&dir, folder) {
        How::Kept
    } else {
        let started = Instant::now();
        let (_, sha256, bytes) = install(&dir, release, Some(folder))?;
        How::Installed {
            url: release.url.clone(),
            sha256,
            bytes,
            took: started.elapsed(),
        }
    };
    Ok(ready(
        &dir.join(folder),
        language,
        wanted,
        &release.version,
        how,
    ))
}

/// Where the archive of a version is, on the site of its language.
fn address(
    rythme_releases: &str,
    language: &str,
    version: &str,
    build: Option<&str>,
    platform: Platform,
) -> Result<String, String> {
    let (os, arch) = platform.names(language);
    let packed = platform.packed();
    Ok(match language {
        "node" => {
            format!("https://nodejs.org/dist/v{version}/node-v{version}-{os}-{arch}.{packed}")
        }
        "go" => format!("https://go.dev/dl/go{version}.{os}-{arch}.{packed}"),
        "rust" => {
            let triple = platform.triple();
            match dated(version) {
                Some((channel, date)) => format!(
                    "https://static.rust-lang.org/dist/{date}/rust-{channel}-{triple}.tar.gz"
                ),
                None => {
                    format!("https://static.rust-lang.org/dist/rust-{version}-{triple}.tar.gz")
                }
            }
        }
        "python" => {
            let build = build.ok_or("the date of its build is not there")?;
            format!(
                "{PYTHON_BUILDS}/{build}/cpython-{version}+{build}-{}-install_only.tar.gz",
                platform.triple()
            )
        }
        "java" => format!(
            "https://api.adoptium.net/v3/binary/version/{}/{os}/{arch}/jdk/hotspot/normal/eclipse",
            java_release(version).replace('+', "%2B")
        ),
        "dotnet" => format!("{DOTNET}/Sdk/{version}/dotnet-sdk-{version}-{os}-{arch}.{packed}"),
        "bun" => format!("{BUN}/bun-v{version}/bun-{os}-{arch}.zip"),
        "deno" => format!("{DENO}/v{version}/deno-{}.zip", platform.triple()),
        "dart" => format!("{DART}/{version}/sdk/dartsdk-{os}-{arch}-release.zip"),
        "flutter" => {
            let arm = if platform.arm() { "_arm64" } else { "" };
            let packed = match platform.system() {
                System::Linux => "tar.xz",
                _ => "zip",
            };
            format!("{FLUTTER}/stable/{os}/flutter_{os}{arm}_{version}-stable.{packed}")
        }
        "swift" => swift::address(version, platform)?,
        _ => format!("{rythme_releases}/v{version}/rythme-{os}-{arch}.{packed}"),
    })
}

/// What `language` at `wanted` is today, on every platform it has a build for: what a
/// lock keeps. Rythme, whose `latest` does not say its version, is installed in `home` to know it.
pub fn locked(home: &Path, language: &str, wanted: &str) -> Result<lock::Locked, String> {
    locked_from(rythme::RELEASES, home, language, wanted)
}

/// [`locked`], the releases of Rythme at another address laid out the same.
#[doc(hidden)]
pub fn locked_from(
    rythme_releases: &str,
    home: &Path,
    language: &str,
    wanted: &str,
) -> Result<lock::Locked, String> {
    let wanted = lock::wanted(wanted);
    let name = format!("toolchain {language} {wanted}");
    if !known(language) {
        return Err(format!("{name}: RUNIX does not install this language"));
    }
    // The first platform says which version it is; the others give that very one.
    let mut asked = match language {
        "rythme" => from(rythme_releases, home, language, wanted)?.version,
        _ => wanted.to_owned(),
    };
    let mut found: Option<lock::Locked> = None;
    let _kept = Remembered::start();
    let also = match language {
        "swift" => &lock::SWIFT[..],
        _ => &[],
    };
    let also = also.iter().map(|name| Platform { name });
    for platform in Platform::ALL.into_iter().chain(also) {
        let release = match language {
            "rythme" => rythme::offered(rythme_releases, &format!("v{asked}"), platform)
                .map_err(|e| format!("{name}: {e}"))?,
            _ => resolve(language, &asked, platform).map_err(|e| format!("{name}: {e}"))?,
        };
        let Some(release) = release else { continue };
        let locked = found.get_or_insert_with(|| lock::Locked {
            language: language.to_owned(),
            wanted: wanted.to_owned(),
            version: release.version.clone(),
            build: release.build.clone(),
            sha256: Default::default(),
            sha512: Default::default(),
        });
        asked = precise(&release.version, release.build.as_deref());
        let sum = match &release.signature {
            None => release.sum.to_ascii_lowercase(),
            Some(signature) => {
                signed_sum(home, &release.url, signature).map_err(|e| format!("{name}: {e}"))?
            }
        };
        let sums = match is_sha512(&sum) {
            true => &mut locked.sha512,
            false => &mut locked.sha256,
        };
        sums.insert(platform.name.to_owned(), sum);
    }
    found.ok_or_else(|| format!("{name}: nothing for any platform"))
}

/// The SHA-256 of an archive that its site only signs: it is read once, whole, and its
/// signature checked. Nothing of it is kept.
fn signed_sum(home: &Path, url: &str, signature: &str) -> Result<String, String> {
    std::fs::create_dir_all(home).map_err(|e| format!("{}: {e}", home.display()))?;
    let to = home.join(format!("{}.partial-sum", std::process::id()));
    let got = patiently(|| download_to(url, &to));
    let _ = std::fs::remove_file(&to);
    let got = got?;
    swift::check(signature, &got.sums).map_err(|e| format!("{url}: {e}"))?;
    Ok(got.sha256)
}

/// A version to ask for again, on another machine or another day, and get the same:
/// `3.13.1+20251201` for a Python.
pub fn precise(version: &str, build: Option<&str>) -> String {
    match build {
        Some(build) => format!("{version}+{build}"),
        None => version.to_owned(),
    }
}

/// The toolchain of `language` at `wanted`, from the cache of the machine (`home`), or
/// installed there first.
pub fn ensure(home: &Path, language: &str, wanted: &str) -> Result<Toolchain, String> {
    stored::held(home, || from(rythme::RELEASES, home, language, wanted))
}

/// [`ensure`] for Rythme, its releases at another address laid out the same: a server of
/// the tests, that answers what the real one does not today.
#[doc(hidden)]
pub fn ensure_rythme_from(releases: &str, home: &Path, wanted: &str) -> Result<Toolchain, String> {
    stored::held(home, || from(releases, home, "rythme", wanted))
}

fn from(
    rythme_releases: &str,
    home: &Path,
    language: &str,
    wanted: &str,
) -> Result<Toolchain, String> {
    let wanted = lock::wanted(wanted).to_owned();
    if !known(language) {
        return Err(format!(
            "no toolchain `{language}`: RUNIX installs {}",
            LANGUAGES.map(|(l, _)| l).join(", ")
        ));
    }
    if wanted.is_empty() {
        return Err(format!("toolchain {language}: no version"));
    }
    runs_here(language).map_err(|e| format!("toolchain {language} {wanted}: {e}"))?;
    let dir = home.join(language);
    let ready =
        |version: &str, how: How| ready(&dir.join(version), language, &wanted, version, how);
    // A whole version already kept: no network.
    if names_one(language, &wanted) && installed(&dir, &wanted) {
        return Ok(ready(&wanted, How::Kept));
    }
    if language == "rythme" {
        return rythme::ensure(rythme_releases, &dir, &wanted)
            .map(|(version, how)| ready(&version, how))
            .map_err(|e| format!("toolchain rythme {wanted}: {e}"));
    }
    let none = |platform: Platform| {
        match platform.is_newer() {
        true => "no build of it for a system with the `libxml2` of this one (that of Ubuntu 26.04): 6.4 and later have one".to_owned(),
        false => format!("nothing for {}", platform.name),
    }
    };
    let haste = Haste::when(!kept(&dir, &wanted).is_empty());
    let found = here_for(language)
        .and_then(|platform| resolve(language, &wanted, platform)?.ok_or_else(|| none(platform)));
    drop(haste);
    let release = match found {
        Ok(release) => release,
        Err(e) => {
            // Without its index, the newest kept that matches.
            return match kept(&dir, &wanted).pop() {
                Some(version) => Ok(ready(&version, How::KeptOffline(e))),
                None => Err(format!("toolchain {language} {wanted}: {e}")),
            };
        }
    };
    // A Python of one build: another may be kept under its version.
    if language == "python" && wanted.contains('+') {
        return by_sum(home, language, &wanted, &release)
            .map_err(|e| format!("toolchain {language} {wanted}: {e}"));
    }
    if installed(&dir, &release.version) {
        return Ok(ready(&release.version, How::Kept));
    }
    let started = Instant::now();
    let (version, sha256, bytes) = install(&dir, &release, None)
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

/// The toolchain in the folder `at`.
fn ready(at: &Path, language: &str, wanted: &str, version: &str, how: How) -> Toolchain {
    // A JDK for macOS keeps its tools in Contents/Home.
    let mut root = at.to_path_buf();
    if root.join("Contents/Home/bin").is_dir() {
        root = root.join("Contents/Home");
    }
    // Swift, laid out as it goes in a system.
    if language == "swift" && root.join("usr/bin").is_dir() {
        root = root.join("usr");
    }
    // Where it came from, as it was written when it was installed.
    let mark = std::fs::read_to_string(at.join(MARK)).unwrap_or_default();
    let (url, sha256) = mark.split_once('\n').unwrap_or_default();
    Toolchain {
        language: language.to_owned(),
        wanted: wanted.to_owned(),
        version: version.to_owned(),
        build: (language == "python")
            .then(|| url.rsplit_once('/')?.0.rsplit('/').next())
            .flatten()
            .filter(|b| !b.is_empty() && b.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_owned),
        url: Some(url.to_owned()).filter(|u| !u.is_empty()),
        sha256: Some(sha256.trim().to_owned()).filter(|s| !s.is_empty()),
        // Node.js and Python for Windows have their programs beside their folders.
        bin: Some(root.join("bin"))
            .filter(|bin| bin.is_dir())
            .unwrap_or_else(|| root.clone()),
        scripts: Some(root.join("Scripts")).filter(|s| language == "python" && s.is_dir()),
        env: match language {
            "java" => vec![("JAVA_HOME".into(), root.display().to_string())],
            // Where a program built for .NET looks for it.
            "dotnet" => vec![("DOTNET_ROOT".into(), root.display().to_string())],
            _ => Vec::new(),
        },
        how,
        at: at.to_path_buf(),
        undone: Vec::new(),
        hold: Default::default(),
    }
}

/// What to download for a version.
struct Release {
    version: String,
    url: String,
    /// As the site publishes it: its SHA-256, or its SHA-512 (twice as many digits).
    sum: String,
    holds: Holds,
    build: Option<String>,
    /// The signature of its archive, when the site publishes no sum of it (Swift).
    signature: Option<String>,
}

/// What an archive holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holds {
    /// The toolchain, in a folder.
    Folder,
    /// The toolchain, in none.
    Bare,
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

/// `nightly-2026-12-21`: its channel and its date.
fn dated(version: &str) -> Option<(&str, &str)> {
    let (channel, date) = version.split_once('-')?;
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    (matches!(channel, "beta" | "nightly") && date.len() == 10 && date.split('-').all(digits))
        .then_some((channel, date))
}

/// The name Temurin gives the release of a Java: `jdk-21.0.5+11`, `jdk8u432-b06`.
fn java_release(version: &str) -> String {
    if version.starts_with("8u") {
        format!("jdk{version}")
    } else {
        format!("jdk-{version}")
    }
}

/// Whether a version is one release, and no other tomorrow.
fn names_one(language: &str, version: &str) -> bool {
    match language {
        "rust" => whole(version) || dated(version).is_some(),
        "java" => version.contains('+') || version.starts_with("8u"),
        _ => whole(version),
    }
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

/// How long a site may take to send nothing.
const SILENT: Duration = Duration::from_secs(60);

/// It waits so long for a whole answer, and no more than [`SILENT`] for a piece of it.
fn agent(time: Duration) -> ureq::Agent {
    // A job has what is left of its own time.
    let time = again::left().map_or(time, |left| left.min(time).max(Duration::from_millis(1)));
    runix_trust::config()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(SILENT))
        .timeout_global(Some(time))
        .user_agent(concat!("runix/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// How long the answer of an index may take.
const INDEX: Duration = Duration::from_secs(600);
/// How long an archive may: that of Flutter has two gigabytes, and a line may be slow. One
/// that is cut has as long for the rest.
const ARCHIVE: Duration = Duration::from_secs(3 * 3600);

fn get_text(url: &str) -> Result<String, String> {
    if let Some(known) = ANSWERS.with_borrow(|a| a.as_ref()?.get(url).cloned()) {
        return Ok(known);
    }
    let text = download(url)?;
    ANSWERS.with_borrow_mut(|a| {
        if let Some(answers) = a {
            answers.insert(url.to_owned(), text.clone());
        }
    });
    Ok(text)
}

fn download(url: &str) -> Result<String, String> {
    patiently(|| {
        let mut r = agent(INDEX)
            .get(url)
            .call()
            .map_err(|e| Fault::asked(url, &e))?;
        r.body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| Fault::cut(url, &e))
    })
}

/// Whether a sum is a SHA-512, by its length.
fn is_sha512(sum: &str) -> bool {
    sum.len() == 128
}

/// What was downloaded into a file.
struct Got {
    sha256: String,
    sha512: String,
    bytes: u64,
    sums: swift::Sums,
}

/// The waits before the rest of a file is asked for, when it was cut.
const REST: [u64; 3] = [1, 2, 5];

/// Downloads `url` into the file `to`. Cut, it goes on from what came, for as long as more
/// of it does each time: an archive of gigabytes is not begun again for a second without
/// network.
fn download_to(url: &str, to: &Path) -> Result<Got, Fault> {
    let agent = agent(ARCHIVE);
    let here = |e: std::io::Error| Fault::last(format!("{}: {e}", to.display()));
    let mut response = agent.get(url).call().map_err(|e| Fault::asked(url, &e))?;
    // The same file, for the rest of it: not another put there since.
    let mut tag = response.headers().get("etag").cloned();
    let mut file = std::fs::File::create(to).map_err(here)?;
    let (mut sha256, mut sha512) = (Sha256::new(), Sha512::new());
    // How much came, and the most that did.
    let (mut bytes, mut most) = (0u64, 0u64);
    let mut buffer = vec![0u8; 1 << 16];
    let mut stuck = 0;
    loop {
        let mut reader = response.body_mut().as_reader();
        let cut = loop {
            let n = match reader.read(&mut buffer) {
                Ok(0) => break None,
                Ok(n) => n,
                Err(e) => break Some(Fault::cut(url, &ureq::Error::from(e))),
            };
            sha256.update(&buffer[..n]);
            sha512.update(&buffer[..n]);
            std::io::Write::write_all(&mut file, &buffer[..n]).map_err(here)?;
            bytes += n as u64;
            if again::over() {
                return Err(Fault::last(format!("{url}: stopped, the job is over")));
            }
            if bytes > most {
                (most, stuck) = (bytes, 0);
            }
        };
        let Some(cut) = cut else { break };
        // Hung up first: the site may serve one at a time.
        drop(response);
        response = loop {
            let Some(wait) = REST.get(stuck).filter(|_| bytes > 0) else {
                return Err(cut);
            };
            stuck += 1;
            if !again::pause(Duration::from_secs(*wait)) {
                return Err(cut);
            }
            let mut rest = agent.get(url).header("Range", format!("bytes={bytes}-"));
            if let Some(tag) = &tag {
                rest = rest.header("If-Range", tag);
            }
            let Ok(rest) = rest.call() else { continue };
            let from = rest.headers().get("content-range");
            let from = from.and_then(|v| v.to_str().ok());
            if rest.status() != 206
                || !from.is_some_and(|v| v.starts_with(&format!("bytes {bytes}-")))
            {
                // A site that gives whole files only, or another file since: this one.
                if rest.status() != 200 {
                    return Err(cut);
                }
                file.set_len(0).map_err(here)?;
                std::io::Seek::rewind(&mut file).map_err(here)?;
                (sha256, sha512, bytes) = (Sha256::new(), Sha512::new(), 0);
                tag = rest.headers().get("etag").cloned();
            }
            break rest;
        };
    }
    let hex = |sum: &[u8]| sum.iter().map(|b| format!("{b:02x}")).collect();
    let sums = swift::Sums { sha256, sha512 };
    Ok(Got {
        sha256: hex(&sums.sha256.clone().finalize()),
        sha512: hex(&sums.sha512.clone().finalize()),
        bytes,
        sums,
    })
}

/// A system and a processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    /// `linux-x86_64`, as a lock names it.
    pub name: &'static str,
}

impl Platform {
    const ALL: [Platform; 6] = [
        Platform {
            name: lock::PLATFORMS[0],
        },
        Platform {
            name: lock::PLATFORMS[1],
        },
        Platform {
            name: lock::PLATFORMS[2],
        },
        Platform {
            name: lock::PLATFORMS[3],
        },
        Platform {
            name: lock::PLATFORMS[4],
        },
        Platform {
            name: lock::PLATFORMS[5],
        },
    ];

    fn named(name: &str) -> Result<Platform, String> {
        Platform::ALL
            .into_iter()
            .find(|p| p.name == name)
            .ok_or_else(|| format!("no toolchain installed by RUNIX for {name} yet"))
    }

    fn system(self) -> System {
        match self.name.split('-').next() {
            Some("macos") => System::Mac,
            Some("windows") => System::Windows,
            _ => System::Linux,
        }
    }

    /// That of the other archive of Swift, for the same processor.
    fn newer(self) -> Platform {
        Platform {
            name: lock::SWIFT[usize::from(self.arm())],
        }
    }

    fn is_newer(self) -> bool {
        lock::SWIFT.contains(&self.name)
    }

    fn arm(self) -> bool {
        self.name.ends_with("arm64")
    }

    /// Its system and its processor, as the site of `language` names them.
    fn names(self, language: &str) -> (&'static str, &'static str) {
        let os = match (language, self.system()) {
            (_, System::Linux) => "linux",
            ("java", System::Mac) => "mac",
            ("rythme" | "dart" | "flutter", System::Mac) => "macos",
            ("dotnet", System::Mac) => "osx",
            (_, System::Mac) => "darwin",
            ("node" | "dotnet", System::Windows) => "win",
            (_, System::Windows) => "windows",
        };
        let arch = match (language, self.arm()) {
            // There is no Rythme for a Windows on ARM: it runs that of an x86-64 one.
            ("rythme", true) if self.system() == System::Windows => "x86_64",
            ("java" | "bun", true) => "aarch64",
            (_, true) => "arm64",
            ("node" | "java" | "dotnet" | "bun" | "dart", false) => "x64",
            ("go", false) => "amd64",
            (_, false) => "x86_64",
        };
        (os, arch)
    }

    /// The target of Rust and of python-build-standalone.
    fn triple(self) -> String {
        let arch = if self.arm() { "aarch64" } else { "x86_64" };
        let system = match self.system() {
            System::Linux => "unknown-linux-gnu",
            System::Mac => "apple-darwin",
            System::Windows => "pc-windows-msvc",
        };
        format!("{arch}-{system}")
    }

    /// How a language is packed for its system, when it has two ways.
    fn packed(self) -> &'static str {
        match self.system() {
            System::Windows => "zip",
            _ => "tar.gz",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum System {
    Linux,
    Mac,
    Windows,
}

thread_local! {
    /// What the sites answered, while one lock is made.
    static ANSWERS: std::cell::RefCell<Option<std::collections::HashMap<String, String>>> =
        const { std::cell::RefCell::new(None) };
}

/// While it lives, an index asked again on this thread is not downloaded again.
struct Remembered;

impl Remembered {
    fn start() -> Remembered {
        ANSWERS.with_borrow_mut(|a| *a = Some(Default::default()));
        Remembered
    }
}

impl Drop for Remembered {
    fn drop(&mut self) {
        ANSWERS.with_borrow_mut(|a| *a = None);
    }
}

/// The release `wanted` names on a platform; none when the language has nothing for it.
fn resolve(language: &str, wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    match language {
        "node" => node(wanted, platform),
        "go" => go(wanted, platform),
        "rust" => rust(wanted, platform),
        "python" => python(wanted, platform),
        "dotnet" => dotnet(wanted, platform),
        "bun" => bun(wanted, platform),
        "deno" => deno(wanted, platform),
        "dart" => dart(wanted, platform),
        "flutter" => flutter(wanted, platform),
        "swift" => swift::resolve(wanted, platform),
        _ => java(wanted, platform),
    }
}

#[derive(Deserialize)]
struct NodeRelease {
    version: String,
    #[serde(default)]
    lts: serde_json::Value,
}

fn node(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    let (os, arch) = platform.names("node");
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
    let file = format!("node-v{found}-{os}-{arch}.{}", platform.packed());
    let sums_url = format!("https://nodejs.org/dist/v{found}/SHASUMS256.txt");
    let sums = get_text(&sums_url)?;
    let sha256 = sums.lines().find_map(|l| {
        let (sum, name) = l.split_once(char::is_whitespace)?;
        (name.trim() == file).then(|| sum.to_owned())
    });
    Ok(sha256.map(|sum| Release {
        url: format!("https://nodejs.org/dist/v{found}/{file}"),
        version: found,
        sum,
        holds: Holds::Folder,
        build: None,
        signature: None,
    }))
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

fn go(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    let (os, arch) = platform.names("go");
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
        .find(|f| f.kind == "archive" && f.os == os && f.arch == arch);
    Ok(file.map(|file| Release {
        version: release.version.trim_start_matches("go").to_owned(),
        url: format!("https://go.dev/dl/{}", file.filename),
        sum: file.sha256.clone(),
        holds: Holds::Folder,
        build: None,
        signature: None,
    }))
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

fn rust(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    let target = platform.triple();
    let channel = match wanted {
        "latest" => "stable",
        other => other,
    };
    // A beta or a nightly of a day is in the folder of that day.
    let (channel, url) = match dated(channel) {
        Some((channel, date)) => (
            channel,
            format!("https://static.rust-lang.org/dist/{date}/channel-rust-{channel}.toml"),
        ),
        None => (
            channel,
            format!("https://static.rust-lang.org/dist/channel-rust-{channel}.toml"),
        ),
    };
    let manifest = get_text(&url).map_err(|e| format!("Rust has no release {wanted} ({e})"))?;
    let section = format!("pkg.rust.target.{target}");
    if toml_value(&manifest, &section, "available") != Some("true") {
        return Ok(None);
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
    Ok(Some(Release {
        version,
        url: toml_value(&manifest, &section, "url")
            .ok_or_else(|| format!("{url}: no archive for {target}"))?
            .to_owned(),
        sum: toml_value(&manifest, &section, "hash")
            .ok_or_else(|| format!("{url}: no SHA-256 for {target}"))?
            .to_owned(),
        holds: Holds::Installer,
        build: None,
        signature: None,
    }))
}

/// The releases of python-build-standalone, each in a folder named by its date.
const PYTHON_BUILDS: &str =
    "https://github.com/astral-sh/python-build-standalone/releases/download";
const PYTHON_LATEST: &str = "https://raw.githubusercontent.com/astral-sh/python-build-standalone/latest-release/latest-release.json";

fn python(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    #[derive(Deserialize)]
    struct Latest {
        asset_url_prefix: String,
    }
    let suffix = format!("-{}-install_only.tar.gz", platform.triple());
    let (wanted, prefix) = match wanted.split_once('+') {
        Some((wanted, build)) if !build.is_empty() && build.bytes().all(|b| b.is_ascii_digit()) => {
            (wanted, format!("{PYTHON_BUILDS}/{build}"))
        }
        _ => {
            let latest: Latest = serde_json::from_str(&get_text(PYTHON_LATEST)?)
                .map_err(|e| format!("{PYTHON_LATEST}: {e}"))?;
            (wanted, latest.asset_url_prefix)
        }
    };
    let sums_url = format!("{prefix}/SHA256SUMS");
    let sums = get_text(&sums_url)?;
    // `cpython-3.13.18+20261201-x86_64-unknown-linux-gnu-install_only.tar.gz`
    let numbered = |v: &str| v.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let builds: Vec<(&str, &str, &str, &str)> = sums
        .lines()
        .filter_map(|l| {
            let (sum, name) = l.split_once(char::is_whitespace)?;
            let name = name.trim();
            let (version, rest) = name.strip_prefix("cpython-")?.split_once('+')?;
            // Not an alpha, a beta or a release candidate.
            (numbered(version) && matches(version, wanted)).then_some((version, rest, name, sum))
        })
        .collect();
    let version = builds
        .iter()
        .map(|(version, ..)| *version)
        .max_by_key(|v| numbers(v))
        .ok_or_else(|| {
            format!(
                "CPython has no build {wanted} in {prefix}, a release of python-build-standalone"
            )
        })?;
    Ok(builds
        .iter()
        .filter(|(v, ..)| *v == version)
        .find_map(|(_, rest, name, sum)| {
            Some(Release {
                version: version.to_owned(),
                url: format!("{prefix}/{name}"),
                sum: (*sum).to_owned(),
                holds: Holds::Folder,
                build: Some(rest.strip_suffix(&suffix)?.to_owned()),
                signature: None,
            })
        }))
}

fn java(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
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
    let (os, arch) = platform.names("java");
    if names_one("java", wanted) {
        // The very one, by the name of its release.
        #[derive(Deserialize)]
        struct Named {
            binaries: Vec<Binary>,
        }
        let url = format!(
            "https://api.adoptium.net/v3/assets/release_name/eclipse/{}?architecture={arch}&heap_size=normal&image_type=jdk&os={os}",
            java_release(wanted).replace('+', "%2B")
        );
        let named: Named = match download(&url) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{url}: {e}"))?,
            Err(e) if e.contains("404") => return Ok(None),
            Err(e) => return Err(e),
        };
        return Ok(named
            .binaries
            .into_iter()
            .map(|b| b.package)
            .find(|p| p.link.ends_with(platform.packed()))
            .map(|p| Release {
                version: wanted.to_owned(),
                url: p.link,
                sum: p.checksum,
                holds: Holds::Folder,
                build: None,
                signature: None,
            }));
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
            format!("Java: `{other}` is not a version Temurin gives: a feature version (21), a whole one (21.0.5+11), lts or latest")
        })?,
    };
    let url = format!(
        "https://api.adoptium.net/v3/assets/latest/{feature}/hotspot?architecture={arch}&image_type=jdk&os={os}&vendor=eclipse"
    );
    let assets: Vec<Asset> =
        serde_json::from_str(&get_text(&url)?).map_err(|e| format!("{url}: {e}"))?;
    let asset = assets
        .into_iter()
        .find(|a| a.binary.package.link.ends_with(platform.packed()));
    Ok(asset.map(|asset| Release {
        version: asset
            .release_name
            .trim_start_matches("jdk-")
            .trim_start_matches("jdk")
            .to_owned(),
        url: asset.binary.package.link,
        sum: asset.binary.package.checksum,
        holds: Holds::Folder,
        build: None,
        signature: None,
    }))
}

/// The SDKs of .NET, and what is said of its versions.
const DOTNET: &str = "https://builds.dotnet.microsoft.com/dotnet";

fn dotnet(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    #[derive(Deserialize)]
    struct Index {
        #[serde(rename = "releases-index")]
        channels: Vec<Channel>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "kebab-case")]
    struct Channel {
        /// `10.0`
        channel_version: String,
        support_phase: String,
        #[serde(default)]
        release_type: String,
    }
    #[derive(Deserialize)]
    struct Releases {
        releases: Vec<Sdks>,
    }
    #[derive(Deserialize)]
    struct Sdks {
        #[serde(default)]
        sdks: Vec<Sdk>,
        /// The only one, before there were several.
        sdk: Option<Sdk>,
    }
    #[derive(Deserialize)]
    struct Sdk {
        version: String,
        #[serde(default)]
        files: Vec<SdkFile>,
    }
    #[derive(Deserialize)]
    struct SdkFile {
        name: String,
        rid: Option<String>,
        #[serde(default)]
        hash: String,
    }
    let url = format!("{DOTNET}/release-metadata/releases-index.json");
    let index: Index = serde_json::from_str(&get_text(&url)?).map_err(|e| format!("{url}: {e}"))?;
    let missing = || format!(".NET has no SDK {wanted}");
    // `10.0` of `10`, `10.0` or `10.0.405`: the newest first.
    let line: Vec<&str> = wanted.split('.').take(2).collect();
    let line = line.join(".");
    let channel = (index.channels.iter())
        .find(|c| match wanted {
            "latest" | "stable" | "current" | "lts" => {
                !matches!(c.support_phase.as_str(), "preview" | "go-live")
                    && (wanted != "lts" || c.release_type == "lts")
            }
            _ => matches(&c.channel_version, &line),
        })
        .ok_or_else(missing)?;
    let url = format!(
        "{DOTNET}/release-metadata/{}/releases.json",
        channel.channel_version
    );
    let releases: Releases =
        serde_json::from_str(&get_text(&url)?).map_err(|e| format!("{url}: {e}"))?;
    let sdk = (releases.releases.into_iter())
        .flat_map(|r| r.sdks.into_iter().chain(r.sdk))
        // Not a preview nor a release candidate.
        .filter(|sdk| whole(&sdk.version) && matches(&sdk.version, wanted))
        .max_by_key(|sdk| numbers(&sdk.version))
        .ok_or_else(missing)?;
    let (os, arch) = platform.names("dotnet");
    let rid = format!("{os}-{arch}");
    let file = (sdk.files.iter())
        .find(|f| f.rid.as_deref() == Some(&rid) && f.name.ends_with(platform.packed()));
    Ok(match file {
        Some(file) => Some(Release {
            url: address("", "dotnet", &sdk.version, None, platform)?,
            sum: file.hash.clone(),
            version: sdk.version,
            holds: Holds::Bare,
            build: None,
            signature: None,
        }),
        None => None,
    })
}

/// The releases of Bun, and the registry that lists its versions.
const BUN: &str = "https://github.com/oven-sh/bun/releases/download";
const BUN_INDEX: &str = "https://registry.npmjs.org/bun";

fn bun(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    #[derive(Deserialize)]
    struct Index {
        versions: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
    }
    let version = if whole(wanted) {
        wanted.to_owned()
    } else {
        let index: Index =
            serde_json::from_str(&get_text(BUN_INDEX)?).map_err(|e| format!("{BUN_INDEX}: {e}"))?;
        (index.versions.into_keys())
            // Not one of a day (`1.5.0-canary.20261228.1`).
            .filter(|v| whole(v) && matches(v, wanted))
            .max_by_key(|v| numbers(v))
            .ok_or_else(|| format!("Bun has no release {wanted}"))?
    };
    let (os, arch) = platform.names("bun");
    let file = format!("bun-{os}-{arch}.zip");
    let sums_url = format!("{BUN}/bun-v{version}/SHASUMS256.txt");
    let sums = get_text(&sums_url).map_err(|e| format!("Bun has no release {wanted} ({e})"))?;
    let sum = sums.lines().find_map(|l| {
        let (sum, name) = l.split_once(char::is_whitespace)?;
        (name.trim() == file).then(|| sum.to_owned())
    });
    Ok(match sum {
        Some(sum) => Some(Release {
            url: address("", "bun", &version, None, platform)?,
            version,
            sum,
            holds: Holds::Folder,
            build: None,
            signature: None,
        }),
        None => None,
    })
}

/// The releases of Deno, and the list of its versions.
const DENO: &str = "https://dl.deno.land/release";
const DENO_INDEX: &str = "https://deno.com/versions.json";

fn deno(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    #[derive(Deserialize)]
    struct Index {
        cli: Vec<String>,
    }
    let version = if whole(wanted) {
        wanted.to_owned()
    } else if wanted == "lts" {
        get_text("https://dl.deno.land/release-lts-latest.txt")?
            .trim()
            .trim_start_matches('v')
            .to_owned()
    } else {
        let index: Index = serde_json::from_str(&get_text(DENO_INDEX)?)
            .map_err(|e| format!("{DENO_INDEX}: {e}"))?;
        (index.cli.iter())
            .map(|v| v.trim_start_matches('v'))
            .filter(|v| whole(v) && matches(v, wanted))
            .max_by_key(|v| numbers(v))
            .ok_or_else(|| format!("Deno has no release {wanted}"))?
            .to_owned()
    };
    if !whole(&version) {
        return Err(format!("Deno: `{version}` is not a version"));
    }
    let url = address("", "deno", &version, None, platform)?;
    let sums_url = format!("{url}.sha256sum");
    let said = match get_text(&sums_url) {
        Ok(said) => said,
        Err(e) if e.contains("404") => {
            return Err(format!(
                "Deno {version}: no SHA-256 is published for {} ({sums_url}): nothing to check it against",
                platform.name
            ));
        }
        Err(e) => return Err(e),
    };
    // `SUM  FILE`, or what PowerShell says of a file (`Hash : SUM`).
    let sum = (said.split_whitespace())
        .find(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("{sums_url}: no SHA-256 in it"))?;
    Ok(Some(Release {
        sum: sum.to_owned(),
        version,
        url,
        holds: Holds::Bare,
        build: None,
        signature: None,
    }))
}

/// The stable releases of Dart, and the list of their folders.
const DART: &str = "https://storage.googleapis.com/dart-archive/channels/stable/release";
const DART_INDEX: &str = "https://storage.googleapis.com/storage/v1/b/dart-archive/o?delimiter=/&fields=prefixes,nextPageToken&prefix=channels/stable/release/";

fn dart(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    #[derive(Deserialize)]
    struct Index {
        #[serde(default)]
        prefixes: Vec<String>,
        #[serde(rename = "nextPageToken")]
        next: Option<String>,
    }
    let version = if whole(wanted) {
        wanted.to_owned()
    } else {
        let mut found: Option<String> = None;
        let mut page = DART_INDEX.to_owned();
        loop {
            let index: Index =
                serde_json::from_str(&get_text(&page)?).map_err(|e| format!("{page}: {e}"))?;
            // `channels/stable/release/3.14.5/`; those of before 1.11 are numbers alone.
            let versions = (index.prefixes.iter())
                .filter_map(|folder| folder.trim_end_matches('/').rsplit('/').next())
                .filter(|v| whole(v) && matches(v, wanted));
            found = (versions.map(str::to_owned).chain(found)).max_by_key(|v| numbers(v));
            match index.next {
                Some(next) => page = format!("{DART_INDEX}&pageToken={next}"),
                None => break,
            }
        }
        found.ok_or_else(|| format!("Dart has no release {wanted}"))?
    };
    let url = address("", "dart", &version, None, platform)?;
    let sums_url = format!("{url}.sha256sum");
    let said = match get_text(&sums_url) {
        Ok(said) => said,
        // The older ones have no build for every processor.
        Err(e) if e.contains("404") => return Ok(None),
        Err(e) => return Err(e),
    };
    let sum = (said.split_whitespace())
        .find(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("{sums_url}: no SHA-256 in it"))?;
    Ok(Some(Release {
        sum: sum.to_owned(),
        version,
        url,
        holds: Holds::Folder,
        build: None,
        signature: None,
    }))
}

/// The releases of Flutter, with the list of those of each system.
const FLUTTER: &str = "https://storage.googleapis.com/flutter_infra_release/releases";

fn flutter(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    #[derive(Deserialize)]
    struct Index {
        releases: Vec<Listed>,
    }
    #[derive(Deserialize)]
    struct Listed {
        channel: String,
        version: String,
        /// None before there were two.
        dart_sdk_arch: Option<String>,
        #[serde(default)]
        sha256: String,
    }
    let (os, _) = platform.names("flutter");
    let at = format!("{FLUTTER}/releases_{os}.json");
    let index: Index = serde_json::from_str(&get_text(&at)?).map_err(|e| format!("{at}: {e}"))?;
    let stable = || {
        (index.releases.iter())
            .filter(|r| r.channel == "stable" && whole(&r.version) && matches(&r.version, wanted))
    };
    if stable().next().is_none() {
        return Err(format!("Flutter has no stable release {wanted}"));
    }
    // One published again is there twice: the last one is said first.
    let found = stable()
        .filter(|r| (r.dart_sdk_arch.as_deref() == Some("arm64")) == platform.arm())
        .rev()
        .max_by_key(|r| numbers(&r.version));
    let Some(found) = found else { return Ok(None) };
    Ok(Some(Release {
        url: address("", "flutter", &found.version, None, platform)?,
        version: found.version.clone(),
        sum: found.sha256.clone(),
        holds: Holds::Folder,
        build: None,
        signature: None,
    }))
}

/// Downloads the archive of a release, checks its sum, and unpacks it (its first
/// folder left out) into `dir/VERSION`, or the folder `named`; its version, SHA-256 and
/// size.
fn install(
    dir: &Path,
    release: &Release,
    named: Option<&str>,
) -> Result<(String, String, u64), String> {
    std::fs::create_dir_all(dir).map_err(|e| {
        format!(
            "{}: {e} (RUNIX_TOOLCHAINS names another folder for the toolchains)",
            dir.display()
        )
    })?;
    let unique = format!(
        "{}.partial-{}-{}",
        release.version,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let archive = dir.join(format!("{unique}.archive"));
    let partial = dir.join(&unique);
    let result = (|| {
        let got = patiently(|| download_to(&release.url, &archive))?;
        let (kind, sum) = match is_sha512(&release.sum) {
            true => ("SHA-512", &got.sha512),
            false => ("SHA-256", &got.sha256),
        };
        if let Some(signature) = &release.signature {
            swift::check(signature, &got.sums)
                .map_err(|e| format!("{}: {e}: not installed", release.url))?;
        } else if !sum.eq_ignore_ascii_case(&release.sum) {
            return Err(format!(
                "{}: its {kind} is {sum}, {} {}: not installed",
                release.url,
                match named {
                    Some(_) => "not the one asked for,",
                    None => "the site publishes",
                },
                release.sum
            ));
        }
        let (sha256, bytes) = (got.sha256, got.bytes);
        let mut version = release.version.clone();
        unpacked::readable(&partial)?;
        match release.holds {
            Holds::Program => {
                let bin = partial.join("bin");
                unpack(&archive, &bin, 0)?;
                version = rythme::version_of(&bin, release)?;
            }
            Holds::Installer if cfg!(windows) => components(&archive, &partial)?,
            Holds::Installer => {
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
            }
            Holds::Folder => {
                unpack(&archive, &partial, 1)?;
                if cfg!(windows) && release.build.is_some() {
                    unpacked::named_as_elsewhere(&partial)?;
                }
                unpacked::bunx(&partial)?;
            }
            Holds::Bare => unpack(&archive, &partial, 0)?,
        }
        let language = dir.file_name().unwrap_or_default().to_string_lossy();
        fresh::keep(&partial, &language);
        std::fs::write(partial.join(MARK), format!("{}\n{sha256}\n", release.url))
            .map_err(|e| e.to_string())?;
        let folder = named.unwrap_or(&version);
        let target = dir.join(folder);
        if settle(&partial, &target).is_err() {
            // Another job installed it meanwhile: its copy stays.
            if !installed(dir, folder) {
                let _ = std::fs::remove_dir_all(&target);
                settle(&partial, &target).map_err(|e| format!("{}: {e}", target.display()))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linux_without_glibc_is_told_before_any_download() {
        let none = Path::new("/no/such/ld-linux.so");
        for (language, _) in LANGUAGES {
            let said = needs(language, none);
            if ["go", "rythme"].contains(&language) {
                assert_eq!(said, Ok(()));
            } else {
                let said = said.unwrap_err();
                assert!(said.contains("has no glibc") && said.contains(language));
            }
            assert_eq!(needs(language, Path::new("/")), Ok(()));
            // The machine of the tests has one; and only a Linux is given a Swift.
            let here = runs_here(language);
            if language == "swift" && !cfg!(target_os = "linux") {
                assert!(here.unwrap_err().starts_with("on "));
            } else {
                assert_eq!(here, Ok(()));
            }
        }
    }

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

    /// What a lock computes from a version is what the site of the language gives.
    #[test]
    fn the_address_of_a_build_is_that_of_its_site_on_every_platform() {
        for (language, wanted) in [
            ("node", "22"),
            ("go", "1.23"),
            ("rust", "1.84"),
            ("python", "3.13"),
            ("dotnet", "10"),
            ("bun", "1.5.0"),
            ("deno", "2"),
            ("dart", "3"),
            ("flutter", "3.50.4"),
        ] {
            let _kept = Remembered::start();
            for platform in Platform::ALL {
                let release = resolve(language, wanted, platform).unwrap();
                // Flutter has none for these.
                if let ("flutter", "linux-arm64" | "windows-arm64") = (language, platform.name) {
                    assert!(release.is_none());
                    continue;
                }
                let release = release
                    .unwrap_or_else(|| panic!("{language} has nothing for {}", platform.name));
                let computed = address(
                    "",
                    language,
                    &release.version,
                    release.build.as_deref(),
                    platform,
                )
                .unwrap();
                // Rust says the folder of its day as well, for the same file.
                let file = |url: &str| url.rsplit('/').next().unwrap().to_owned();
                match language {
                    "rust" => assert_eq!(file(&computed), file(&release.url)),
                    _ => assert_eq!(
                        computed.replace("%2B", "+"),
                        release.url.replace("%2B", "+")
                    ),
                }
            }
        }
        let windows = Platform::named("windows-arm64").unwrap();
        assert_eq!(
            address("https://r.example", "rythme", "5.4.0", None, windows).unwrap(),
            "https://r.example/v5.4.0/rythme-windows-x86_64.zip"
        );
        assert!(
            address("", "java", "21.0.5+11", None, windows)
                .unwrap()
                .ends_with("/jdk-21.0.5%2B11/windows/aarch64/jdk/hotspot/normal/eclipse")
        );
    }

    #[test]
    fn an_unknown_language_is_refused() {
        let e = ensure(Path::new("/nonexistent"), "cobol", "1").unwrap_err();
        assert!(
            e.contains(
                "RUNIX installs node, go, rust, python, java, rythme, dotnet, bun, deno, dart, flutter, swift"
            ),
            "{e}"
        );
    }
}
