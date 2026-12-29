//! What a machine uses now, read from the machine itself: its memory, its load, the disk
//! a directory is on, and what the running process uses.

use std::path::{Path, PathBuf};

use sysinfo::{Disks, ProcessRefreshKind, ProcessesToUpdate, System};

/// The disk a directory is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    /// Where the disk is mounted: the longest mount point that holds the directory.
    pub mount: PathBuf,
    /// Bytes on the disk.
    pub total: u64,
    /// Bytes that can still be written.
    pub available: u64,
}

/// The disk whose mount point holds `path` (the longest match), if any.
pub fn disk(path: &Path) -> Option<Disk> {
    let path = plain(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    let disks = Disks::new_with_refreshed_list().ok();
    let found = disks.as_ref().and_then(|disks| {
        disks
            .iter()
            .filter(|d| path.starts_with(d.mount_point()))
            .max_by_key(|d| d.mount_point().as_os_str().len())
            .map(|d| Disk {
                mount: d.mount_point().to_path_buf(),
                total: d.total_space(),
                available: d.available_space(),
            })
    });
    #[cfg(target_os = "linux")]
    let found = right(&path, found);
    found
}

/// The file system `path` is on, asked for itself: the list of the disks leaves out some
/// (tmpfs, overlay), and names the one below them.
#[cfg(target_os = "linux")]
fn right(path: &Path, found: Option<Disk>) -> Option<Disk> {
    // A folder not made yet is on the disk of the first above it that is.
    let Some((here, on)) = path
        .ancestors()
        .find_map(|p| Some((p, rustix::fs::statvfs(p).ok()?)))
    else {
        return found;
    };
    let total = on.f_blocks.saturating_mul(on.f_frsize);
    if total == 0 {
        return found;
    }
    Some(Disk {
        mount: found
            .filter(|d| d.total == total)
            .map_or_else(|| here.to_path_buf(), |d| d.mount),
        total,
        available: on.f_bavail.saturating_mul(on.f_frsize),
    })
}

/// The bytes of memory of `system`, and those new work can still have: of the container
/// this runs in, when it is given less than its machine has.
pub(crate) fn memory(system: &System) -> (u64, u64) {
    let (total, available) = (system.total_memory(), system.available_memory());
    #[cfg(target_os = "linux")]
    if let Some(limits) = system.cgroup_limits()
        && (1..total).contains(&limits.total_memory)
    {
        return (limits.total_memory, available.min(limits.free_memory));
    }
    (total, available)
}

/// A path without the `\\?\` prefix Windows gives a canonical path, which no mount
/// point has (`\\?\C:\work` is on `C:\`); a network path (`\\?\UNC\…`) is kept.
fn plain(path: &Path) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// The machine as a whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Host {
    /// Logical CPUs this process can use.
    pub cpus: usize,
    /// Bytes of memory.
    pub memory_total: u64,
    /// Bytes of memory that can be given to new work without swapping.
    pub memory_available: u64,
    /// Load averages over 1, 5 and 15 minutes; on Windows, that has none, those this
    /// process makes, none in its first seconds.
    pub load: Option<[f64; 3]>,
}

/// The machine now.
pub fn host() -> Host {
    let (memory_total, memory_available) = System::new().map_or((0, 0), |mut system| {
        system.refresh_memory();
        memory(&system)
    });
    #[cfg(windows)]
    let load = crate::load::average();
    #[cfg(not(windows))]
    let load = System::load_average()
        .ok()
        .map(|l| [l.one, l.five, l.fifteen]);
    Host {
        cpus: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory_total,
        memory_available,
        load,
    }
}

/// What the running process uses.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    /// CPU time spent, user and system, in seconds.
    pub cpu_seconds: f64,
    /// Bytes of memory resident.
    pub resident: u64,
    /// Bytes of virtual memory.
    pub virtual_memory: u64,
    /// When it started, in seconds since the Unix epoch.
    pub started: u64,
    /// Files it holds open, where the system says (Linux).
    pub open_files: Option<usize>,
    /// Its threads, where the system says (Linux).
    pub threads: Option<usize>,
}

/// What this process uses now.
pub fn usage() -> Option<Usage> {
    let pid = sysinfo::get_current_pid().ok()?;
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::everything(),
    );
    let process = system.process(pid)?;
    Some(Usage {
        cpu_seconds: process.accumulated_cpu_time() as f64 / 1000.0,
        resident: process.memory(),
        virtual_memory: process.virtual_memory(),
        started: process.start_time(),
        open_files: process.open_files(),
        threads: process.tasks().map(|t| t.len()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_disk_of_a_directory_is_found_and_has_room() {
        let here = std::env::temp_dir();
        let disk = disk(&here).expect("a disk holds the temporary directory");
        assert!(plain(&here.canonicalize().unwrap()).starts_with(&disk.mount));
        assert!(disk.total > 0);
        assert!(disk.available <= disk.total);
    }

    #[test]
    fn a_canonical_windows_path_is_on_its_drive() {
        assert_eq!(
            plain(Path::new(r"\\?\D:\a\work")),
            PathBuf::from(r"D:\a\work")
        );
        assert_eq!(
            plain(Path::new(r"\\?\UNC\host\share")),
            PathBuf::from(r"\\?\UNC\host\share")
        );
        assert_eq!(plain(Path::new("/tmp/work")), PathBuf::from("/tmp/work"));
    }

    #[test]
    fn the_machine_and_this_process_are_measured() {
        let host = host();
        assert!(host.cpus >= 1);
        assert!(host.memory_total > 0);
        assert!(host.memory_available <= host.memory_total);
        let mut load = host.load;
        // A Windows is looked at for a second first.
        for _ in 0..100 {
            if load.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(100));
                load = super::host().load;
            }
        }
        let load = load.expect("a load average");
        assert!(load.iter().all(|l| *l >= 0.0));
        // Spend some CPU time, so that it shows.
        let mut x = 0u64;
        for i in 0..20_000_000u64 {
            x = x.wrapping_mul(31).wrapping_add(i);
        }
        assert_ne!(x, 1);
        let usage = usage().expect("this process is found");
        assert!(usage.resident > 0);
        assert!(usage.virtual_memory > 0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(usage.started > 0 && usage.started <= now);
        if cfg!(target_os = "linux") {
            assert!(usage.cpu_seconds > 0.0);
            assert!(usage.open_files.unwrap() >= 3);
            assert!(usage.threads.unwrap() >= 1);
        }
    }
}
