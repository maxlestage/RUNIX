//! The lockfiles of a project, wherever they are in it: those that are read, and those
//! that are not, which are named rather than passed over. A project read only in part is
//! not one without a known flaw.

use std::path::{Path, PathBuf};

/// Those that are read ([`crate::read`]).
pub const READ: [&str; 3] = ["Cargo.lock", "package-lock.json", "npm-shrinkwrap.json"];

/// Those other tools write, which nothing here reads.
const UNREAD: [&str; 27] = [
    // JavaScript.
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "deno.lock",
    // Python.
    "uv.lock",
    "poetry.lock",
    "pdm.lock",
    "pylock.toml",
    "Pipfile.lock",
    // Go, whose go.mod says the versions.
    "go.mod",
    // Ruby.
    "Gemfile.lock",
    "gems.locked",
    // PHP.
    "composer.lock",
    // The JVM.
    "gradle.lockfile",
    "buildscript-gradle.lockfile",
    // .NET.
    "packages.lock.json",
    // Apple.
    "Package.resolved",
    "Podfile.lock",
    "Cartfile.resolved",
    // Elixir, Dart, Haskell, C and C++.
    "mix.lock",
    "pubspec.lock",
    "cabal.project.freeze",
    "stack.yaml.lock",
    "conan.lock",
    // Helm, Rythme.
    "Chart.lock",
    "rythme.lock",
];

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

/// A `requirements.txt` that pins versions is what others call a lockfile.
fn pinned(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|text| text.windows(2).any(|two| two == b"=="))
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
            let kind = entry.file_type().map_err(said)?;
            let name = name.to_string_lossy();
            if kind.is_dir() {
                // A folder of build outputs says so itself (cargo's `target`).
                if !PASSED.contains(&&*name) && !at.join(&*name).join("CACHEDIR.TAG").exists() {
                    folders.push(path);
                }
                continue;
            }
            // At the root, a linked one is read all the same, as its tool does.
            if kind.is_symlink() && !folder.as_os_str().is_empty() {
                continue;
            }
            let list = if READ.contains(&&*name) {
                &mut found.read
            } else if UNREAD.contains(&&*name)
                || (name.starts_with("requirements") && name.ends_with(".txt"))
                    && pinned(&project.join(&path))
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
