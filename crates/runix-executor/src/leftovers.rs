//! What an agent that was stopped without warning (killed, its machine cut) left on its
//! machine, cleaned by the next one that starts there: the processes of its jobs, still
//! running; their containers and those of their services; their folders.
//!
//! Everything a job has on its machine is named after the process of its agent
//! (`runix-PID-…`): its workspace, its containers, the empty folders of a job kept
//! apart, the scripts of its steps. What is named after a process that is no longer
//! there is nobody's: a job the server gives again would otherwise run beside its own
//! first run. What belongs to a process still there (another agent of the machine) is
//! never touched.

#[cfg(target_os = "linux")]
use std::path::Path;

/// What was cleaned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Processes of jobs stopped.
    pub processes: usize,
    /// Containers (of jobs, of their services) and networks removed.
    pub containers: usize,
    /// Folders and files removed.
    pub folders: usize,
}

impl Swept {
    pub fn nothing(&self) -> bool {
        *self == Swept::default()
    }
}

/// The process a thing of this name was made by: `runix-PID-N…`, `runix-apart-runix-
/// PID-N`, `runix-step-PID-N.sh`. Nothing else is one of ours.
#[cfg_attr(not(unix), allow(dead_code))]
fn owner(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("runix-")?;
    let rest = rest
        .strip_prefix("apart-runix-")
        .or_else(|| rest.strip_prefix("step-"))
        .unwrap_or(rest);
    let (pid, rest) = rest.split_once('-')?;
    let pid: u32 = pid.parse().ok()?;
    // Then the number of the attempt in that process.
    let number = rest.split(['-', '.']).next()?;
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then_some(pid)
}

/// Whether the process `pid` is no longer there, or is this one starting (what bears
/// its number is of a process before it).
#[cfg(unix)]
fn gone(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: the signal 0 only asks whether the process is there.
    let there = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    !there
}

/// The processes of the jobs of agents gone: those whose `RUNIX_WORKSPACE` is a
/// workspace of one of them. Stopped; how many.
#[cfg(target_os = "linux")]
fn processes() -> usize {
    let me = std::process::id();
    let mut stopped = 0;
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
            continue;
        };
        let of_gone = environ
            .split(|b| *b == 0)
            .filter_map(|var| std::str::from_utf8(var).ok())
            .filter_map(|var| var.strip_prefix("RUNIX_WORKSPACE="))
            .filter_map(|path| Path::new(path).file_name()?.to_str())
            .filter_map(owner)
            .any(gone);
        if !of_gone {
            continue;
        }
        if let Ok(pid) = libc::pid_t::try_from(pid) {
            // SAFETY: a signal to a process of a job nobody runs any more.
            if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
                stopped += 1;
            }
        }
    }
    stopped
}

#[cfg(all(unix, not(target_os = "linux")))]
fn processes() -> usize {
    // No way to read the environment of other processes here: their containers and
    // their folders are cleaned, the processes of a native job are not found.
    0
}

/// The containers and the networks of Docker made for jobs of agents gone. Removed; how
/// many. Nothing when Docker is not there.
#[cfg(unix)]
fn containers() -> usize {
    if !crate::process::on_path("docker") {
        return 0;
    }
    let listed = |args: &[&str]| -> Vec<String> {
        crate::docker::docker()
            .args(args)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut removed = 0;
    for label in ["label=runix=job", "label=runix=service"] {
        for name in listed(&["ps", "-a", "--filter", label, "--format", "{{.Names}}"]) {
            if owner(&name).is_some_and(gone)
                && crate::docker::docker()
                    .args(["rm", "-f", "-v", &name])
                    .output()
                    .is_ok_and(|out| out.status.success())
            {
                removed += 1;
            }
        }
    }
    for name in listed(&[
        "network",
        "ls",
        "--filter",
        "label=runix=service",
        "--format",
        "{{.Name}}",
    ]) {
        if owner(&name).is_some_and(gone)
            && crate::docker::docker()
                .args(["network", "rm", &name])
                .output()
                .is_ok_and(|out| out.status.success())
        {
            removed += 1;
        }
    }
    removed
}

/// The workspaces, the empty folders and the scripts of jobs of agents gone, in the
/// temporary folder. Removed; how many.
#[cfg(unix)]
fn folders() -> usize {
    let mut removed = 0;
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().and_then(owner).is_some_and(gone) {
            continue;
        }
        let path = entry.path();
        let done = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if done.is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Cleans what the agents stopped without warning left on this machine. For an agent
/// to call as it starts, before it runs anything. With `keep`, the folders stay (they
/// were kept to be looked at).
#[cfg(unix)]
pub fn sweep(keep: bool) -> Swept {
    // The processes first: nothing writes in the folders once they are removed.
    let processes = processes();
    let containers = containers();
    let folders = if keep { 0 } else { folders() };
    Swept {
        processes,
        containers,
        folders,
    }
}

/// On Windows, the Job Object of a job stops its processes with its agent, whatever
/// stops it: nothing is left to find.
#[cfg(not(unix))]
pub fn sweep(_keep: bool) -> Swept {
    Swept::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_job_made_is_named_after_its_agent() {
        for (name, pid) in [
            ("runix-4242-0-run7-build-1", 4242),
            ("runix-4242-12", 4242),
            ("runix-4242-3-7-postgres-1", 4242),
            ("runix-apart-runix-4242-0", 4242),
            ("runix-step-4242-5.ps1", 4242),
        ] {
            assert_eq!(owner(name), Some(pid), "{name}");
        }
        // The folders of tests, of servers, of anything else: not ours to remove.
        for other in [
            "runix-cli-apart-4242",
            "runix-kill-server-4242",
            "runix-4242",
            "runix-4242-",
            "runix-4242-abc",
            "runix-apart-probe-4242",
            "runix-other-job-4242.txt",
            "runix",
            "notes-4242-1",
        ] {
            assert_eq!(owner(other), None, "{other}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_process_still_there_is_not_gone() {
        // This very process, starting: what bears its number is of one before it.
        assert!(gone(std::process::id()));
        // Its parent is there; a number no process has is not.
        // SAFETY: getppid cannot fail.
        let parent = unsafe { libc::getppid() } as u32;
        assert!(!gone(parent));
        assert!(gone(4_000_000));
    }
}
