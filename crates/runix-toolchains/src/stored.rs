//! What a machine keeps: each toolchain says when a job last used it, those no job has used
//! for long go, and never one a job is using.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::fresh::{self, Lost};
use crate::{LANGUAGES, MARK, Toolchain, installed};

/// How long a toolchain no job uses is kept, unless told otherwise.
pub const UNUSED: Duration = Duration::from_secs(90 * 86_400);

/// The files that say when each was used, in the folder of the toolchains.
const USED: &str = ".used";
/// Where one goes before it is erased: gone at once for the jobs that look for it.
const REMOVED: &str = ".removed";
/// What an installation killed in its middle leaves, once nobody can be at it still.
const ABANDONED: Duration = Duration::from_secs(86_400);

/// A toolchain in use: as long as it lives (in this process or another), nobody removes it.
#[derive(Clone, Debug, Default)]
pub struct Hold(#[allow(dead_code)] Option<Arc<Held>>);

#[derive(Debug)]
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // Used until now, and not only when its job began.
        let _ = self.0.set_modified(SystemTime::now());
    }
}

/// Two toolchains are the same whoever holds them.
impl PartialEq for Hold {
    fn eq(&self, _: &Hold) -> bool {
        true
    }
}
impl Eq for Hold {}

/// The file that says when the toolchain in the folder `at` was used.
fn marker(home: &Path, at: &Path) -> Option<PathBuf> {
    let inside = at.strip_prefix(home).ok()?;
    let names: Vec<_> = (inside.components())
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    Some(home.join(USED).join(names.join("-")))
}

fn open(marker: &Path) -> std::io::Result<File> {
    if let Some(dir) = marker.parent() {
        std::fs::create_dir_all(dir)?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(marker)
}

/// What `find` finds or installs, held: found again when it was removed in between.
pub(crate) fn held(
    home: &Path,
    find: impl Fn() -> Result<Toolchain, String>,
) -> Result<Toolchain, String> {
    let mut tries = 0;
    loop {
        let mut found = find()?;
        // A folder nobody can write in (another user installed it) is not held: nor is it
        // removed by who could not write there.
        found.hold = Hold(marker(home, &found.at).and_then(|marker| {
            let file = open(&marker).ok()?;
            // Alone with it: as installed. Else it waits for the next job that is.
            if file.try_lock().is_ok() {
                match fresh::restore(&found.at) {
                    Ok(undone) => found.undone = undone,
                    // Installed again, at the next turn.
                    Err(Lost::Changed) => _ = remove(home, &found.at),
                    Err(Lost::Kept) => {}
                }
                let _ = file.unlock();
            }
            file.lock_shared().ok()?;
            let _ = file.set_modified(SystemTime::now());
            Some(Arc::new(Held(file)))
        }));
        tries += 1;
        if found.at.join(MARK).is_file() || tries == 3 {
            return Ok(found);
        }
    }
}

/// A toolchain kept on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub language: String,
    /// `22.12.0`; the SHA-256 of its archive for the one a lock names.
    pub version: String,
    pub locked: bool,
    /// Where its archive was.
    pub url: String,
    pub folder: PathBuf,
    /// When a job last used it: none when that was before RUNIX wrote it down.
    pub used: Option<SystemTime>,
    pub bytes: u64,
}

impl Stored {
    /// `node 22.12.0`, or `node locked 3f2a9c41b7d0 (node-v22.12.0-linux-x64.tar.gz)`.
    pub fn name(&self) -> String {
        if !self.locked {
            return format!("{} {}", self.language, self.version);
        }
        let file = self.url.rsplit('/').next().unwrap_or_default();
        let sum = &self.version[..12.min(self.version.len())];
        format!("{} locked {sum} ({file})", self.language)
    }
}

/// What is under a folder, links not followed: what is kept of an installation is its
/// files themselves.
fn weight(dir: &Path) -> u64 {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter(|e| e.file_name() != fresh::AS_INSTALLED)
        .filter_map(|e| Some((e.path(), e.metadata().ok()?)))
        .map(|(path, m)| if m.is_dir() { weight(&path) } else { m.len() })
        .sum()
}

/// The folders toolchains are in: of a language, and whether locked.
fn folders(home: &Path) -> impl Iterator<Item = (&'static str, bool, PathBuf)> {
    LANGUAGES.iter().flat_map(|(language, _)| {
        [
            (*language, false, home.join(language)),
            (*language, true, home.join("locked").join(language)),
        ]
    })
}

/// Every toolchain kept in `home`, by language, then version.
pub fn stored(home: &Path) -> Vec<Stored> {
    let mut all = Vec::new();
    for (language, locked, dir) in folders(home) {
        let entries = std::fs::read_dir(&dir).into_iter().flatten().flatten();
        let mut here: Vec<Stored> = entries
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|version| installed(&dir, version))
            .map(|version| {
                let folder = dir.join(&version);
                let mark = std::fs::read_to_string(folder.join(MARK)).unwrap_or_default();
                Stored {
                    language: language.to_owned(),
                    locked,
                    url: mark.lines().next().unwrap_or_default().to_owned(),
                    used: marker(home, &folder)
                        .and_then(|m| std::fs::metadata(m).ok()?.modified().ok()),
                    bytes: weight(&folder),
                    folder,
                    version,
                }
            })
            .collect();
        here.sort_by_key(|s| (crate::numbers(&s.version), s.version.clone()));
        all.append(&mut here);
    }
    all
}

/// Removes the toolchains of `home` no job has used for `unused`, and what an installation
/// killed in its middle left; those removed, or that would be when only `asked`. One used
/// before RUNIX wrote it down counts from now.
pub fn prune(home: &Path, unused: Duration, asked: bool) -> Vec<Stored> {
    let mut gone = Vec::new();
    let removed = home.join(REMOVED);
    for one in stored(home) {
        let Some(file) = marker(home, &one.folder).and_then(|m| open(&m).ok()) else {
            continue;
        };
        // A job is using it.
        if file.try_lock().is_err() {
            continue;
        }
        // Read again now that no job can begin with it.
        let used = file.metadata().and_then(|m| m.modified());
        let idle = used.is_ok_and(|at| at.elapsed().unwrap_or_default() >= unused);
        if !idle || asked {
            if idle {
                gone.push(one);
            }
            continue;
        }
        if remove(home, &one.folder).is_ok() {
            gone.push(one);
        }
    }
    if !asked {
        abandoned(home);
        let _ = std::fs::remove_dir_all(&removed);
    }
    gone
}

/// Takes a toolchain away at once; it is erased by the next [`prune`].
fn remove(home: &Path, folder: &Path) -> std::io::Result<()> {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let name = format!(
        "{}-{}",
        std::process::id(),
        since.map_or(0, |d| d.as_nanos())
    );
    let removed = home.join(REMOVED);
    std::fs::create_dir_all(&removed)?;
    std::fs::rename(folder, removed.join(name))
}

/// Erases what installations killed in their middle left.
fn abandoned(home: &Path) {
    for (_, _, dir) in folders(home) {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let old = (entry.metadata())
                .and_then(|m| m.modified())
                .is_ok_and(|at| at.elapsed().unwrap_or_default() >= ABANDONED);
            if !old || !name.to_string_lossy().contains(".partial-") {
                continue;
            }
            let _ = std::fs::remove_file(entry.path());
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::How;

    fn kept(home: &Path, name: &str) -> PathBuf {
        let at = home.join(name);
        std::fs::create_dir_all(at.join("bin")).unwrap();
        std::fs::write(at.join("bin/program"), [0; 1000]).unwrap();
        std::fs::write(at.join(MARK), "https://example.org/dist/a.tar.gz\nabc\n").unwrap();
        at
    }

    /// Used that many days ago.
    fn aged(home: &Path, at: &Path, days: u64) {
        let file = open(&marker(home, at).unwrap()).unwrap();
        let then = SystemTime::now() - Duration::from_secs(days * 86_400);
        file.set_modified(then).unwrap();
    }

    #[test]
    fn what_no_job_uses_goes_and_what_one_uses_stays() {
        let home = std::env::temp_dir().join(format!("runix-stored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let old = kept(&home, "node/22.1.0");
        let recent = kept(&home, "node/22.12.0");
        let busy = kept(&home, "go/1.23.4");
        let unknown = kept(&home, "rust/1.84.1");
        let locked = kept(&home, "locked/node/0123456789abcdef");
        for at in [&old, &busy, &locked] {
            aged(&home, at, 100);
        }
        aged(&home, &recent, 10);
        let take = || {
            held(&home, || {
                Ok(crate::ready(&busy, "go", "1.23", "1.23.4", How::Kept))
            })
        };
        let job = take().unwrap();
        aged(&home, &busy, 100);
        // Left by an installation, killed long ago or at work.
        let partial = home.join("node/22.2.0.partial-1-2");
        let archive = home.join("node/22.2.0.partial-1-2.archive");
        let working = home.join("node/22.3.0.partial-1-3.archive");
        std::fs::create_dir_all(&partial).unwrap();
        std::fs::write(&archive, "half").unwrap();
        std::fs::write(&working, "half").unwrap();
        let long_ago = SystemTime::now() - 2 * ABANDONED;
        for left in [&partial, &archive] {
            // Windows opens no folder this way.
            let dated = File::open(left).and_then(|file| file.set_modified(long_ago));
            if dated.is_err() {
                eprintln!("skipped: no date for {}", left.display());
            }
        }

        let names = |s: &[Stored]| s.iter().map(Stored::name).collect::<Vec<_>>();
        let all = stored(&home);
        let locked_name = "node locked 0123456789ab (a.tar.gz)";
        assert_eq!(
            names(&all),
            [
                "node 22.1.0",
                "node 22.12.0",
                locked_name,
                "go 1.23.4",
                "rust 1.84.1"
            ]
        );
        assert!(all[0].bytes >= 1000 && all[4].used.is_none(), "{all:?}");

        let asked = prune(&home, UNUSED, true);
        assert_eq!(names(&asked), ["node 22.1.0", locked_name]);
        assert!(old.exists() && partial.exists());
        assert_eq!(names(&prune(&home, UNUSED, false)), names(&asked));
        assert!(!old.exists() && !locked.exists());
        assert!(recent.exists() && busy.exists() && unknown.exists());
        assert!(working.exists() && !home.join(REMOVED).exists());
        #[cfg(unix)]
        assert!(!partial.exists() && !archive.exists());

        // The job ends: it was used until then.
        drop(job);
        assert!(prune(&home, UNUSED, false).is_empty());
        aged(&home, &busy, 100);
        assert_eq!(names(&prune(&home, UNUSED, false)), ["go 1.23.4"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Removed between the moment it is found and the moment it is held.
    #[test]
    fn one_removed_meanwhile_is_installed_again() {
        let home = std::env::temp_dir().join(format!("runix-stored-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let times = std::cell::Cell::new(0);
        let got = held(&home, || {
            times.set(times.get() + 1);
            let at = kept(&home, "node/22.1.0");
            if times.get() == 1 {
                std::fs::remove_dir_all(&at).unwrap();
            }
            Ok(crate::ready(&at, "node", "22", "22.1.0", How::Kept))
        })
        .unwrap();
        assert_eq!(times.get(), 2);
        assert!(got.bin.join("program").is_file());
        let _ = std::fs::remove_dir_all(&home);
    }
}
