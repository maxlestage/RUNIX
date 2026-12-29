//! The dates of the files of the project, kept with the folders of a job: Cargo, Make,
//! Gradle and others compare them with those of what they built. A checkout makes every
//! file new, and what the cache brought back would be built again. A file whose content
//! is the one the folders were made from gets its date of then; any other is new.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::inside;

/// A file as the folders were made from it: the SHA-256 of its content, and its date, in
/// whole seconds as those of the folders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Source {
    sha256: String,
    at: u64,
}

pub(crate) type Sources = BTreeMap<String, Source>;

/// What a checkout put in the workspace.
#[derive(Default)]
pub(crate) struct Checked {
    sources: Sources,
    /// The date and the size of each on the disk: one a step changed is told by them.
    found: BTreeMap<String, (SystemTime, u64)>,
}

fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Opened to have its date changed: Windows asks for more than reading.
fn open(workdir: &Path, file: &Path, held: bool) -> Option<File> {
    if cfg!(windows) {
        return File::options().append(true).open(workdir.join(file)).ok();
    }
    inside::open(workdir, file, held).ok()
}

fn sum(mut file: File) -> Option<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        match file.read(&mut buffer).ok()? {
            0 => break,
            n => hash.update(&buffer[..n]),
        }
    }
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Gives the `files` a checkout has just put in `workdir` the date `before` says for
/// their content. What they are now, and how many it knew.
pub(crate) fn settle(
    files: &[PathBuf],
    workdir: &Path,
    held: bool,
    before: &Sources,
) -> (Checked, usize) {
    let next = AtomicUsize::new(0);
    let one = |file: &PathBuf| {
        let sha256 = sum(inside::open(workdir, file, held).ok()?)?;
        let name = crate::checkout::slashes(file.to_str()?);
        let known = before.get(&name).filter(|s| s.sha256 == sha256);
        let handle = open(workdir, file, held)?;
        let known = known.is_some_and(|source| {
            handle
                .set_modified(UNIX_EPOCH + Duration::from_secs(source.at))
                .is_ok()
        });
        let metadata = handle.metadata().ok()?;
        let modified = metadata.modified().ok()?;
        let at = seconds(modified);
        Some((
            name,
            Source { sha256, at },
            (modified, metadata.len()),
            known,
        ))
    };
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    let found: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut found = Vec::new();
                    while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        found.extend(one(file));
                    }
                    found
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    });
    let mut checked = Checked::default();
    let mut knew = 0;
    for (name, source, on_disk, known) in found {
        knew += usize::from(known);
        checked.found.insert(name.clone(), on_disk);
        checked.sources.insert(name, source);
    }
    (checked, knew)
}

/// Gives the `files` a checkout has just put in `workdir`, and their folders, the date
/// `at` of their commit and the modes Git knows: what an archive of them says is then the
/// same on every machine.
pub(crate) fn date(files: &[PathBuf], workdir: &Path, held: bool, at: u64) {
    let at = UNIX_EPOCH + Duration::from_secs(at);
    let mut folders = std::collections::BTreeSet::new();
    for file in files {
        // A link has no date nor mode of its own that matters.
        if let Some(handle) = open(workdir, file, held)
            && !workdir.join(file).is_symlink()
        {
            #[cfg(unix)]
            if let Ok(about) = handle.metadata() {
                use std::os::unix::fs::PermissionsExt;
                let runs = about.permissions().mode() & 0o100 != 0;
                let mode = if runs { 0o755 } else { 0o644 };
                let _ = handle.set_permissions(std::fs::Permissions::from_mode(mode));
            }
            let _ = handle.set_modified(at);
        }
        folders.extend(file.ancestors().skip(1).map(Path::to_path_buf));
    }
    // The deepest first; the workspace itself is the empty path. Just made by the
    // checkout, before any step: none of them is a link.
    #[cfg(unix)]
    for folder in folders.iter().rev() {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(handle) = File::open(workdir.join(folder)) {
            // Nobody else may enter the workspace itself.
            if !folder.as_os_str().is_empty() {
                let _ = handle.set_permissions(std::fs::Permissions::from_mode(0o755));
            }
            let _ = handle.set_modified(at);
        }
    }
    #[cfg(not(unix))]
    drop(folders);
}

impl Checked {
    /// Whether `path` is one of them.
    pub(crate) fn has(&self, path: &Path) -> bool {
        path.to_str().is_some_and(|p| self.sources.contains_key(p))
    }

    /// `path`, when it still has the content and the date (in seconds) of its checkout:
    /// out of a container, what is on the disk of this machine says nothing.
    pub(crate) fn same(&self, path: &Path, at: u64, sha256: &str) -> Option<(String, Source)> {
        let (name, source) = self.sources.get_key_value(path.to_str()?)?;
        (source.at == at && source.sha256 == sha256).then(|| (name.clone(), source.clone()))
    }

    /// The files no step changed since: what the folders were made from.
    pub(crate) fn unchanged(&self, workdir: &Path) -> Sources {
        self.sources
            .iter()
            .filter(|(name, _)| {
                let now = std::fs::symlink_metadata(workdir.join(name));
                now.is_ok_and(|m| {
                    m.is_file()
                        && self.found.get(*name)
                            == m.modified().ok().map(|at| (at, m.len())).as_ref()
                })
            })
            .map(|(name, source)| (name.clone(), source.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_keeps_its_date_as_long_as_its_content() {
        let dir = std::env::temp_dir().join(format!("runix-sources-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        let files: Vec<PathBuf> = ["src/a", "src/b", "c"].map(PathBuf::from).into();
        let checkout = |b: &str| {
            for (file, text) in files.iter().zip(["a", b, "c"]) {
                fs::write(dir.join(file), text).unwrap();
            }
        };
        let date = |file: &str| fs::metadata(dir.join(file)).unwrap().modified().unwrap();
        checkout("b");
        let (first, knew) = settle(&files, &dir, true, &Sources::new());
        assert_eq!((first.sources.len(), knew), (3, 0));
        // As if it had been made an hour ago; a step writes in one of them.
        let mut kept = first.sources.clone();
        for source in kept.values_mut() {
            source.at -= 3600;
        }
        checkout("other");
        let (second, knew) = settle(&files, &dir, true, &kept);
        assert_eq!(knew, 2);
        assert_eq!(second.sources["src/a"], kept["src/a"]);
        assert_eq!(seconds(date("src/a")), kept["src/a"].at);
        assert!(seconds(date("src/b")) > kept["src/b"].at + 3000);
        assert_eq!(second.unchanged(&dir).len(), 3);
        fs::write(dir.join("c"), "changed by a step").unwrap();
        fs::remove_file(dir.join("src/b")).unwrap();
        let unchanged = second.unchanged(&dir);
        assert_eq!(unchanged.keys().collect::<Vec<_>>(), ["src/a"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
