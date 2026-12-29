//! The room jobs leave on a machine: its toolchains, its images and the caches of its
//! projects stay for those that follow, and go once none has used them for long; sooner
//! when its disk is nearly full, so that its agent does not stop there, waiting for someone
//! to look after it.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(86_400);

/// How long the cache of a project no job of this machine is of stays.
const UNUSED: Duration = Duration::from_secs(90 * 86_400);

/// In the cache of a project: when a job last used it, and whether one does.
const USED: &str = ".used";

/// The cache of a project in use: nobody removes it as long as this lives.
#[derive(Debug)]
pub struct Using(File);

impl Drop for Using {
    fn drop(&mut self) {
        // Used until now, and not only when its job began.
        let _ = self.0.set_modified(SystemTime::now());
    }
}

fn marker(cache: &Path) -> std::io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache.join(USED))
}

/// Says that a job uses `cache`, the cache of its project; none when it keeps nothing yet.
pub fn using(cache: &Path) -> Option<Using> {
    let file = marker(cache).ok()?;
    file.lock_shared().ok()?;
    let _ = file.set_modified(SystemTime::now());
    Some(Using(file))
}

/// How long what no job uses is kept: what the variable `name` says (`30d`, `never`: none),
/// or `usual`; a day at most when the disk is `full`.
pub(crate) fn kept_for(
    name: &str,
    usual: Duration,
    full: bool,
) -> Result<Option<Duration>, String> {
    let said = std::env::var(name).unwrap_or_default();
    let unused = match said.trim() {
        "" => usual,
        "never" => return Ok(None),
        text => runix_workflow::units::parse_duration(text)
            .map(Duration::from_secs)
            .map_err(|e| format!("{name}: {e}, or never"))?,
    };
    Ok(Some(if full { unused.min(DAY) } else { unused }))
}

/// `30 days`.
pub(crate) fn days(unused: Duration) -> String {
    match unused.as_secs() / DAY.as_secs() {
        1 => "a day".into(),
        n => format!("{n} days"),
    }
}

/// Removes from this machine what no job has used for long: toolchains, images, and the
/// caches of projects in `caches`, that of each in a folder of its own; what to say of it.
pub fn make(caches: &Path, full: bool) -> Vec<String> {
    [
        crate::unused_toolchains(&runix_toolchains::home(), full),
        crate::docker::unused_images(full),
        projects(caches, if full { DAY } else { UNUSED }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn projects(caches: &Path, unused: Duration) -> Option<String> {
    let (mut gone, mut bytes) = (0, 0);
    let folders: Vec<PathBuf> = (fs::read_dir(caches).ok()?.flatten())
        .map(|e| e.path())
        .filter(|path| path.is_dir())
        .collect();
    for folder in folders {
        // One kept before this was noted counts from now.
        let Ok(file) = marker(&folder) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let used = file.metadata().and_then(|m| m.modified());
        if !used.is_ok_and(|at| at.elapsed().unwrap_or_default() >= unused) {
            continue;
        }
        let took = crate::size_of(&folder);
        // Windows removes no file that is open.
        drop(file);
        if fs::remove_dir_all(&folder).is_ok() {
            gone += 1;
            bytes += took;
        }
    }
    (gone > 0).then(|| {
        format!(
            "caches of projects no job has used for {}, removed: {gone} ({:.1} MB)",
            days(unused),
            bytes as f64 / 1e6
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_of_a_project_no_job_is_of_any_more_goes() {
        let caches = std::env::temp_dir().join(format!("runix-room-{}", std::process::id()));
        let _ = fs::remove_dir_all(&caches);
        let project = |name: &str, age: Option<u64>| {
            let cache = caches.join(name);
            fs::create_dir_all(cache.join("directories")).unwrap();
            fs::write(cache.join("directories/a"), vec![1; 300_000]).unwrap();
            if let Some(days) = age {
                let then = SystemTime::now() - DAY * u32::try_from(days).unwrap();
                marker(&cache).unwrap().set_modified(then).unwrap();
            }
            cache
        };
        let old = project("old", Some(100));
        let recent = project("recent", Some(2));
        let in_use = project("in-use", Some(100));
        let before = project("before", None);
        let held = marker(&in_use).unwrap();
        held.lock_shared().unwrap();
        let said = projects(&caches, UNUSED).unwrap();
        assert!(
            said.starts_with("caches of projects no job has used for 90 days, removed: 1 (0.3"),
            "{said}"
        );
        assert!(!old.exists() && recent.exists() && in_use.exists() && before.exists());
        assert_eq!(projects(&caches, UNUSED), None);
        // The disk is nearly full: that of two days ago too, but not one of today.
        let said = projects(&caches, DAY).unwrap();
        assert!(said.contains("for a day, removed: 1"), "{said}");
        assert!(!recent.exists() && in_use.exists() && before.exists());
        drop(held);
        drop(using(&in_use).unwrap());
        assert_eq!(projects(&caches, DAY), None, "used just now");
        // A project that keeps nothing is given no folder.
        assert!(using(&caches.join("none")).is_none() && !caches.join("none").exists());
        let _ = fs::remove_dir_all(&caches);
    }
}
