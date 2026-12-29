//! The lockfiles of a project, wherever they are in it: those that are read, and those
//! that are not, which are named rather than passed over. A project read only in part is
//! not one without a known flaw.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::Component;

/// Those that are read ([`crate::read`]), by their [`kind`].
pub const READ: [&str; 23] = [
    "Cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "deno.lock",
    "uv.lock",
    "poetry.lock",
    "pdm.lock",
    "pylock.toml",
    "Pipfile.lock",
    "go.mod",
    "Gemfile.lock",
    "gems.locked",
    "composer.lock",
    "packages.lock.json",
    "gradle.lockfile",
    "buildscript-gradle.lockfile",
    "settings-gradle.lockfile",
    "Package.resolved",
    "pubspec.lock",
    "mix.lock",
];

/// Those other tools write, which nothing here reads.
const UNREAD: [&str; 8] = [
    // JavaScript.
    "bun.lockb",
    // Apple.
    "Podfile.lock",
    "Cartfile.resolved",
    // Haskell, C and C++.
    "cabal.project.freeze",
    "stack.yaml.lock",
    "conan.lock",
    // Helm, Rythme.
    "Chart.lock",
    "rythme.lock",
];

/// The name of the lockfiles of a kind, for one that has its own: `pylock.dev.toml` is a
/// `pylock.toml`, `packages.app.lock.json` a `packages.lock.json`.
pub fn kind(name: &str) -> &str {
    let named = |start: &str, end: &str| {
        (name.strip_prefix(start))
            .and_then(|rest| rest.strip_suffix(end))
            .is_some_and(|own| own.starts_with('.') && own.len() > 1)
    };
    if named("pylock", ".toml") {
        "pylock.toml"
    } else if named("packages", ".lock.json") {
        "packages.lock.json"
    } else {
        name
    }
}

/// Folders that hold no lockfile of the project: what its tools installed or built, whose
/// packages are in the lockfile that installed them, and the history.
const PASSED: [&str; 18] = [
    ".git",
    ".hg",
    ".svn",
    ".runix",
    ".venv",
    ".tox",
    ".nox",
    ".yarn",
    ".pnpm-store",
    ".gradle",
    ".build",
    ".dart_tool",
    "node_modules",
    "bower_components",
    "site-packages",
    "vendor",
    "Pods",
    "Carthage",
];

/// The lockfiles of a project, from its folder (`web/package-lock.json`), sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lockfiles {
    pub read: Vec<String>,
    pub unread: Vec<String>,
}

/// The start of a `requirements.txt`, which is what others call a lockfile when it pins
/// versions.
fn requirements(name: &str) -> bool {
    name.starts_with("requirements") && name.ends_with(".txt")
}

fn pinned(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|text| text.windows(2).any(|two| two == b"=="))
}

/// What the lockfiles of the files of a commit say ([`of_files`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    /// Every third-party package, once.
    pub packages: Vec<Component>,
    pub read: Vec<String>,
    /// Those that are not read, each with why when it is not its format:
    /// `web/yarn.lock (it is empty)`.
    pub unread: Vec<String>,
}

/// [`crate::everything`], for files that are not on a disk: `files` are the paths of the
/// regular ones, and `text` gives one of them, or why it does not. One that cannot be read
/// does not hide the others.
pub fn of_files(files: &[String], mut text: impl FnMut(&str) -> Result<String, String>) -> Said {
    let split = |path: &str| -> (usize, String) {
        let at = path.rfind('/').map_or(0, |i| i + 1);
        (at, path[at..].to_owned())
    };
    let all: HashSet<&str> = files.iter().map(String::as_str).collect();
    let built: Vec<&str> = files
        .iter()
        .filter_map(|f| f.strip_suffix("CACHEDIR.TAG").filter(|d| d.ends_with('/')))
        .collect();
    let mut said = Said::default();
    for path in files {
        let (at, name) = split(path);
        let folder = &path[..at];
        if folder.split('/').any(|f| PASSED.contains(&f))
            || built.iter().any(|b| folder.starts_with(b))
        {
            continue;
        }
        if UNREAD.contains(&&*name) {
            said.unread.push(path.clone());
        } else if requirements(&name) {
            if text(path).map_or(true, |t| t.contains("==")) {
                said.unread.push(path.clone());
            }
        } else if READ.contains(&kind(&name)) {
            let sum = format!("{folder}go.sum");
            let packages = text(path).and_then(|t| {
                if name == "go.mod" && !crate::formats::go_mod_is_whole(&t) {
                    return Err("before Go 1.17: it names a part of its modules".into());
                }
                let sum = (name == "go.mod" && all.contains(&*sum))
                    .then(|| text(&sum).ok())
                    .flatten();
                crate::parse(&name, &t, sum.as_deref())
            });
            match packages {
                Ok(packages) => {
                    said.packages.extend(packages);
                    said.read.push(path.clone());
                }
                Err(why) => {
                    let why = why.strip_prefix(&format!("{name}: ")).unwrap_or(&why);
                    said.unread.push(format!("{path} ({why})"));
                }
            }
        }
    }
    said.packages.sort();
    said.packages.dedup_by(|a, b| a.purl == b.purl);
    said.read.sort();
    said.unread.sort();
    said
}

/// Whether a lockfile names every package: a `go.mod` of before Go 1.17 names a part of
/// them, and counts as one that is not read.
pub(crate) fn whole(path: &Path) -> bool {
    path.file_name().is_none_or(|name| name != "go.mod")
        || std::fs::read_to_string(path).is_ok_and(|text| crate::formats::go_mod_is_whole(&text))
}

/// Looks for them in the whole project. A folder that cannot be read is an error: what it
/// holds would be passed over.
pub fn find(project: &Path) -> Result<Lockfiles, String> {
    let mut found = Lockfiles::default();
    let mut folders: Vec<PathBuf> = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let at = project.join(&folder);
        let said = |e: std::io::Error| format!("{}: {e}", at.display());
        for entry in std::fs::read_dir(&at).map_err(said)? {
            let entry = entry.map_err(said)?;
            let name = entry.file_name();
            let path = folder.join(&name);
            // A link is not followed: what it leads to is elsewhere, or read there.
            let is = entry.file_type().map_err(said)?;
            let name = name.to_string_lossy();
            if is.is_dir() {
                // A folder of build outputs says so itself (cargo's `target`).
                if !PASSED.contains(&&*name) && !at.join(&*name).join("CACHEDIR.TAG").exists() {
                    folders.push(path);
                }
                continue;
            }
            // At the root, a linked one is read all the same, as its tool does.
            if is.is_symlink() && !folder.as_os_str().is_empty() {
                continue;
            }
            let partial = !whole(&project.join(&path));
            let list = if READ.contains(&kind(&name)) && !partial {
                &mut found.read
            } else if partial
                || UNREAD.contains(&&*name)
                || requirements(&name) && pinned(&project.join(&path))
            {
                &mut found.unread
            } else {
                continue;
            };
            let parts: Vec<_> = path
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect();
            list.push(parts.join("/"));
        }
    }
    found.read.sort();
    found.unread.sort();
    Ok(found)
}
