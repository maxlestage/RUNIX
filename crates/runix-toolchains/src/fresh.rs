//! A toolchain as it was installed, for each job that is alone with it: what the jobs
//! before installed in it (`npm install -g`, `pip install`, `corepack enable`) is undone.
//! A job never passes thanks to another one.
//!
//! What was installed is kept beside, as links to the same files (they take no room): a
//! program that installs others writes new files, it does not write in those there.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::MARK;

/// The files as installed, in the folder of a toolchain.
pub(crate) const AS_INSTALLED: &str = ".runix-as-installed";

/// The languages whose tools install in the folder of the toolchain itself. Flutter and
/// .NET keep there what they made for the jobs that follow.
const OWN_FOLDER: [&str; 2] = ["node", "python"];

/// Why a toolchain is not as installed, and cannot be put back.
#[derive(Debug)]
pub(crate) enum Lost {
    /// One of its files was written in: it is to be installed again.
    Changed,
    /// It cannot be written in (another user installed it).
    Kept,
}

impl From<std::io::Error> for Lost {
    fn from(_: std::io::Error) -> Lost {
        Lost::Kept
    }
}

/// Keeps the files of the toolchain in `folder`, just unpacked, to come back to. Where
/// links cannot be made, it is left as the jobs make it.
pub(crate) fn keep(folder: &Path, language: &str) {
    let kept = folder.join(AS_INSTALLED);
    if OWN_FOLDER.contains(&language) && link_all(folder, &kept, true).is_err() {
        let _ = std::fs::remove_dir_all(&kept);
    }
}

fn link_all(from: &Path, to: &Path, top: bool) -> std::io::Result<()> {
    // Read before `to` is there: it is inside.
    let entries: Vec<_> = std::fs::read_dir(from)?.collect::<Result<_, _>>()?;
    std::fs::create_dir(to)?;
    for entry in entries {
        if top && entry.file_name() == MARK {
            continue;
        }
        put(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

/// Puts what is at `from` at `to`: a folder with what it holds, a link to a file.
fn put(from: &Path, to: &Path) -> std::io::Result<()> {
    let what = std::fs::symlink_metadata(from)?;
    if what.is_dir() {
        return link_all(from, to, false);
    }
    #[cfg(unix)]
    if what.is_symlink() {
        return std::os::unix::fs::symlink(std::fs::read_link(from)?, to);
    }
    std::fs::hard_link(from, to)
}

/// Puts the toolchain in the folder `at` back as installed, when nobody uses it; what was
/// undone, by its path in it. Nothing when what was installed was not kept.
pub(crate) fn restore(at: &Path) -> Result<Vec<PathBuf>, Lost> {
    let kept = at.join(AS_INSTALLED);
    let mut undone = Vec::new();
    if kept.is_dir() {
        let installed = std::fs::metadata(at.join(MARK))?.modified()?;
        folder(&kept, at, Path::new(""), installed, &mut undone)?;
    }
    Ok(undone)
}

fn folder(
    kept: &Path,
    now: &Path,
    inside: &Path,
    installed: SystemTime,
    undone: &mut Vec<PathBuf>,
) -> Result<(), Lost> {
    let top = inside.as_os_str().is_empty();
    for entry in std::fs::read_dir(now)? {
        let name = entry?.file_name();
        // What Python compiled is checked by it against its source.
        if (top && (name == MARK || name == AS_INSTALLED)) || name == "__pycache__" {
            continue;
        }
        if std::fs::symlink_metadata(kept.join(&name)).is_err() {
            erase(&now.join(&name))?;
            undone.push(inside.join(&name));
        }
    }
    for entry in std::fs::read_dir(kept)? {
        let name = entry?.file_name();
        let (from, to, inside) = (kept.join(&name), now.join(&name), inside.join(&name));
        let was = std::fs::symlink_metadata(&from)?;
        let is = std::fs::symlink_metadata(&to).ok();
        if was.is_file() && was.modified()? > installed {
            return Err(Lost::Changed);
        }
        if name == "__pycache__" && is.is_some() {
            continue;
        }
        if was.is_dir() && is.as_ref().is_some_and(Metadata::is_dir) {
            folder(&from, &to, &inside, installed, undone)?;
        } else if !is.as_ref().is_some_and(|is| same(&from, &was, &to, is)) {
            if is.is_some() {
                erase(&to)?;
            }
            put(&from, &to)?;
            undone.push(inside);
        }
    }
    Ok(())
}

/// Whether what is there is what was installed.
fn same(from: &Path, was: &Metadata, to: &Path, is: &Metadata) -> bool {
    if was.is_symlink() {
        return is.is_symlink() && std::fs::read_link(from).ok() == std::fs::read_link(to).ok();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        is.is_file() && (was.dev(), was.ino()) == (is.dev(), is.ino())
    }
    #[cfg(not(unix))]
    {
        is.is_file() && was.len() == is.len() && was.modified().ok() == is.modified().ok()
    }
}

fn erase(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(name: &str, language: &str) -> PathBuf {
        let at = std::env::temp_dir().join(format!("runix-fresh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(at.join("lib/pip")).unwrap();
        std::fs::create_dir_all(at.join("bin")).unwrap();
        std::fs::write(at.join("lib/pip/main"), "pip 1").unwrap();
        std::fs::write(at.join("lib/pip/old"), "old").unwrap();
        std::fs::write(at.join("bin/tool"), "tool").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("tool", at.join("bin/alias")).unwrap();
        keep(&at, language);
        std::fs::write(at.join(MARK), "https://example.org/a.tar.gz\nabc\n").unwrap();
        at
    }

    fn read(at: &Path, name: &str) -> String {
        std::fs::read_to_string(at.join(name)).unwrap_or_default()
    }

    #[test]
    fn what_jobs_installed_in_a_toolchain_is_undone() {
        let at = installed("undone", "python");
        assert!(restore(&at).unwrap().is_empty());
        // As installers do: other files in the place of those there, and more.
        std::fs::remove_file(at.join("lib/pip/main")).unwrap();
        std::fs::write(at.join("lib/pip/main"), "pip 2").unwrap();
        std::fs::remove_file(at.join("lib/pip/old")).unwrap();
        std::fs::create_dir_all(at.join("lib/six/deep")).unwrap();
        std::fs::write(at.join("lib/six/deep/file"), "six").unwrap();
        std::fs::create_dir_all(at.join("lib/pip/__pycache__")).unwrap();
        std::fs::remove_file(at.join("bin/tool")).unwrap();
        std::fs::create_dir(at.join("bin/tool")).unwrap();
        #[cfg(unix)]
        {
            std::fs::remove_file(at.join("bin/alias")).unwrap();
            std::os::unix::fs::symlink("elsewhere", at.join("bin/alias")).unwrap();
        }

        let undone = restore(&at).unwrap();
        assert_eq!(undone.len(), if cfg!(unix) { 5 } else { 4 }, "{undone:?}");
        assert!(undone.contains(&PathBuf::from("lib/six")), "{undone:?}");
        assert_eq!(read(&at, "lib/pip/main"), "pip 1");
        assert_eq!(read(&at, "lib/pip/old"), "old");
        assert_eq!(read(&at, "bin/tool"), "tool");
        #[cfg(unix)]
        assert_eq!(read(&at, "bin/alias"), "tool");
        assert!(!at.join("lib/six").exists() && at.join("lib/pip/__pycache__").is_dir());
        assert!(restore(&at).unwrap().is_empty());
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn one_written_in_is_lost_and_the_others_are_left_to_their_tools() {
        let at = installed("lost", "node");
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::write(at.join("bin/tool"), "changed in place").unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(at.join("bin/tool"));
        file.unwrap().set_modified(later).unwrap();
        let lost = restore(&at).unwrap_err();
        assert!(matches!(lost, Lost::Changed), "{lost:?}");
        std::fs::remove_dir_all(&at).unwrap();

        let at = installed("flutter", "flutter");
        std::fs::write(at.join("stamp"), "kept").unwrap();
        assert!(restore(&at).unwrap().is_empty() && at.join("stamp").is_file());
        std::fs::remove_dir_all(&at).unwrap();
    }
}
