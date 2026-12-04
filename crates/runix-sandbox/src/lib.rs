//! The sandbox of a job that runs on its machine, not in a container.
//!
//! A job in a container has its limits from Docker. A job on the machine itself
//! (`runner: linux`, the native agent of a Mac…) gets them here, from what the system
//! offers, and its log says which hold and which do not:
//!
//! - **memory, CPUs, processes**: on Linux, a control group of its own (cgroup v2, or
//!   the controllers of cgroup v1), joined by every command of the job before it
//!   starts, so that nothing it starts escapes it. Memory has no swap beyond the limit;
//!   the CPUs are a quota of time; the processes are at most 1024 unless the job says
//!   less. A command killed for lack of memory is said so.
//! - **no network** (`network: none`, and `restricted` until allow-lists exist): on
//!   Linux, a network namespace of its own, with only a loopback (a user namespace
//!   first, where the agent is not root and the system allows one); on macOS, a
//!   Seatbelt profile (`sandbox-exec`) that denies the network but the loopback and
//!   the local sockets.
//! - **what it leaves behind**: when the job ends, every process still in its group is
//!   stopped, and the group removed. Without a group (macOS, or a Linux that allows
//!   none), each command of the job leads a process group of its own: what is left in
//!   them is stopped (a process that leaves its group escapes this).
//! - **memory, CPUs and processes without a group** (macOS, or a Linux that allows
//!   none): a watcher reads the process groups of the job every [`WATCH`]; when their
//!   resident memory, together, goes beyond the limit, or they are more processes than
//!   allowed, they are all stopped, and the log says why; when they used more time of
//!   CPU than their CPUs allow since the last reading, they are paused (`SIGSTOP`) until
//!   it is made up, then resumed. It is after the fact: between two readings, a job can
//!   go beyond its limits.
//!
//! - **disk**: the workspace of the job is measured every [`DISK_WATCH`] (the blocks its
//!   files take); beyond the limit, what the job runs is stopped, and its log says why.
//!   It is after the fact too, and only its workspace counts: what it writes elsewhere
//!   (`/tmp`, a cache of its own) is not held.
//!
//! Where the system does not allow one of them (no namespace, no Seatbelt), the job still runs, and its log says what is not
//! enforced, and why.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most processes a job may start, whatever its resources say (as in a container).
pub const PROCESSES: u64 = 1024;

/// How often the watcher reads the processes of a job, where no control group holds them.
pub const WATCH: Duration = Duration::from_millis(100);

/// How often the workspace of a job is measured, when it has a limit of disk.
pub const DISK_WATCH: Duration = Duration::from_secs(1);

/// What a job may use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// CPUs.
    pub cpu: Option<u32>,
    /// Bytes of memory.
    pub memory: Option<u64>,
    /// Processes at once ([`PROCESSES`] when none is given).
    pub processes: Option<u64>,
    /// No network at all.
    pub no_network: bool,
    /// Bytes its workspace may take.
    pub disk: Option<u64>,
    /// The folder of the job, measured when it has a limit of disk.
    pub workspace: Option<PathBuf>,
}

/// How the limits are enforced here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Groups {
    /// cgroup v2: one folder.
    V2(PathBuf),
    /// cgroup v1: a folder in each controller used (memory, cpu, pids).
    V1(Vec<PathBuf>),
}

/// The sandbox of one attempt of a job.
#[derive(Debug)]
pub struct Sandbox {
    limits: Limits,
    groups: Option<Groups>,
    /// The network of its commands is cut, by this means.
    network: Option<Isolation>,
    /// What holds, for the log.
    enforced: Vec<String>,
    /// What does not, and why.
    missing: Vec<String>,
    /// Kills for lack of memory already counted.
    seen_oom: u64,
    /// Kills for too many processes already counted.
    seen_crowd: u64,
    /// The process groups its commands lead.
    tracked: Arc<Mutex<Vec<i32>>>,
    /// Where no group holds them: the watcher of its memory and processes.
    watch: Option<Watch>,
    /// Kills for lack of disk already counted.
    seen_full: u64,
    /// Where it has a limit of disk: the watcher of its workspace.
    disk: Option<Watch>,
}

/// The watcher of the process groups of a job: its memory and processes, read every
/// [`WATCH`].
#[derive(Debug)]
struct Watch {
    stop: Arc<AtomicBool>,
    /// Kills for lack of memory.
    memory: Arc<AtomicU64>,
    /// Kills for too many processes.
    crowd: Arc<AtomicU64>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// How the network is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// A network namespace (the agent may make one).
    Namespace,
    /// A user namespace, then a network namespace in it (the agent is not root).
    UserNamespace,
    /// A Seatbelt profile of macOS, by `sandbox-exec`.
    Seatbelt,
}

/// The Seatbelt profile of a command without network: everything else as usual, the
/// loopback and the local sockets (name resolution included) still there.
pub const SEATBELT: &str = "(version 1)\n(allow default)\n(deny network*)\n(allow network-bind (local ip \"localhost:*\"))\n(allow network-inbound (local ip \"localhost:*\"))\n(allow network-outbound (remote ip \"localhost:*\"))\n(allow network-outbound (remote unix-socket))\n";

/// Where `sandbox-exec` is on macOS.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

fn size(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= 1024 * MB && bytes.is_multiple_of(1024 * MB) {
        format!("{} GB", bytes / (1024 * MB))
    } else if bytes >= MB {
        format!("{} MB", bytes / MB)
    } else {
        format!("{bytes} bytes")
    }
}

impl Sandbox {
    /// The sandbox of a job: `name` is unique among the jobs of this machine.
    pub fn new(name: &str, limits: &Limits) -> Sandbox {
        let mut sandbox = Sandbox {
            limits: limits.clone(),
            groups: None,
            network: None,
            enforced: Vec::new(),
            missing: Vec::new(),
            seen_oom: 0,
            seen_crowd: 0,
            tracked: Arc::new(Mutex::new(Vec::new())),
            watch: None,
            seen_full: 0,
            disk: None,
        };
        let processes = limits.processes.unwrap_or(PROCESSES);
        let mut wanted = Vec::new();
        if let Some(bytes) = limits.memory {
            wanted.push(format!("memory {}", size(bytes)));
        }
        if let Some(cpu) = limits.cpu {
            wanted.push(format!("{cpu} CPU{}", if cpu == 1 { "" } else { "s" }));
        }
        wanted.push(format!("{processes} processes"));
        match imp::groups(name, limits, processes) {
            Ok((groups, how)) => {
                sandbox
                    .enforced
                    .push(format!("{} ({how})", wanted.join(", ")));
                sandbox.groups = Some(groups);
            }
            Err(_) if cfg!(unix) => {
                // Without a group: its process groups watched, paused beyond their CPUs,
                // stopped beyond their memory or processes.
                sandbox.enforced.push(format!(
                    "{} (watched every {} ms: its process groups)",
                    wanted.join(", "),
                    WATCH.as_millis()
                ));
                sandbox.watch = Some(Watch::start(
                    sandbox.tracked.clone(),
                    limits.memory,
                    limits.cpu,
                    processes,
                ));
            }
            Err(why) => sandbox
                .missing
                .push(format!("{}: {why}", wanted.join(", "))),
        }
        if let Some(bytes) = limits.disk {
            match &limits.workspace {
                Some(dir) => {
                    sandbox.enforced.push(format!(
                        "disk {} in its workspace (measured every {} s)",
                        size(bytes),
                        DISK_WATCH.as_secs()
                    ));
                    sandbox.disk = Some(Watch::disk(
                        dir.clone(),
                        bytes,
                        sandbox.tracked.clone(),
                        sandbox.groups.clone(),
                    ));
                }
                None => sandbox
                    .missing
                    .push(format!("disk {}: no workspace to measure", size(bytes))),
            }
        }
        if limits.no_network {
            match imp::network() {
                Ok(isolation) => {
                    sandbox.network = Some(isolation);
                    sandbox.enforced.push(match isolation {
                        Isolation::Namespace => "no network (a namespace of its own)".into(),
                        Isolation::UserNamespace => {
                            "no network (a user and network namespace of its own)".into()
                        }
                        Isolation::Seatbelt => "no network (a Seatbelt profile)".into(),
                    });
                }
                Err(why) => sandbox.missing.push(format!("no network: {why}")),
            }
        }
        if sandbox.groups.is_none() && cfg!(unix) {
            sandbox
                .enforced
                .push("what it leaves running is stopped (its process groups)".into());
        }
        sandbox
    }

    /// The lines its log starts with: what holds, and what does not.
    pub fn report(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.enforced.is_empty() {
            lines.push(format!("sandbox: {}", self.enforced.join("; ")));
        }
        for missing in &self.missing {
            lines.push(format!("sandbox: not enforced: {missing}"));
        }
        lines
    }

    /// How its limits are held, if they are.
    pub fn groups(&self) -> Option<&Groups> {
        self.groups.as_ref()
    }

    /// How its network is cut, if it is.
    pub fn network(&self) -> Option<Isolation> {
        self.network
    }

    /// A command of the job, `program` with `args`, that starts in the sandbox and
    /// leads a process group of its own (to [`Sandbox::track`] once spawned).
    pub fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut command = if self.network == Some(Isolation::Seatbelt) {
            let mut c = Command::new(SANDBOX_EXEC);
            c.args(["-p", SEATBELT, program]).args(args);
            c
        } else {
            let mut c = Command::new(program);
            c.args(args);
            c
        };
        imp::apply(&mut command, self.groups.as_ref(), self.network);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
    }

    /// A command of the job started: its process group is followed to the end.
    pub fn track(&self, pid: u32) {
        if let (Ok(pid), Ok(mut tracked)) = (i32::try_from(pid), self.tracked.lock()) {
            tracked.push(pid);
        }
    }

    /// Whether a command was killed for lack of memory since the last time it was
    /// asked: what to say in the log, then.
    pub fn out_of_memory(&mut self) -> Option<String> {
        let count = match &self.watch {
            Some(watch) => watch.memory.load(Ordering::SeqCst),
            None => self.groups.as_ref().map_or(0, imp::oom_kills),
        };
        if count > self.seen_oom {
            self.seen_oom = count;
            let limit = self.limits.memory.map(size).unwrap_or_default();
            Some(format!(
                "sandbox: killed for lack of memory (the job may use {limit})"
            ))
        } else {
            None
        }
    }

    /// Whether the watcher stopped the job for too many processes since the last time it
    /// was asked: what to say in the log, then.
    pub fn too_many_processes(&mut self) -> Option<String> {
        let count = self
            .watch
            .as_ref()
            .map_or(0, |w| w.crowd.load(Ordering::SeqCst));
        if count > self.seen_crowd {
            self.seen_crowd = count;
            let limit = self.limits.processes.unwrap_or(PROCESSES);
            Some(format!(
                "sandbox: stopped for too many processes (the job may run {limit} at once)"
            ))
        } else {
            None
        }
    }

    /// Whether the job was stopped for lack of disk since the last time it was asked:
    /// what to say in the log, then.
    pub fn out_of_disk(&mut self) -> Option<String> {
        let count = self
            .disk
            .as_ref()
            .map_or(0, |w| w.memory.load(Ordering::SeqCst));
        if count > self.seen_full {
            self.seen_full = count;
            let limit = self.limits.disk.map(size).unwrap_or_default();
            Some(format!(
                "sandbox: stopped for lack of disk (the workspace of the job may take {limit})"
            ))
        } else {
            None
        }
    }

    /// What to say in the log after a command: killed for lack of memory, stopped for
    /// too many processes, or for lack of disk.
    pub fn kills(&mut self) -> Vec<String> {
        self.out_of_memory()
            .into_iter()
            .chain(self.too_many_processes())
            .chain(self.out_of_disk())
            .collect()
    }

    /// Stops every process still in its group, or else in the process groups of its
    /// commands: how many there were.
    pub fn stop_all(&self) -> usize {
        match &self.groups {
            Some(groups) => imp::stop_all(groups),
            None => {
                let tracked = self.tracked.lock().map(|t| t.clone()).unwrap_or_default();
                stop_process_groups(&tracked)
            }
        }
    }
}

impl Watch {
    fn start(
        tracked: Arc<Mutex<Vec<i32>>>,
        memory: Option<u64>,
        cpu: Option<u32>,
        processes: u64,
    ) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let memory_kills = Arc::new(AtomicU64::new(0));
        let crowd_kills = Arc::new(AtomicU64::new(0));
        let thread = {
            let (stop, memory_kills, crowd_kills) =
                (stop.clone(), memory_kills.clone(), crowd_kills.clone());
            std::thread::Builder::new()
                .name("runix-sandbox-watch".into())
                .spawn(move || {
                    // The time of CPU of each process at the last reading, and when.
                    let mut used_before: std::collections::HashMap<i32, f64> =
                        std::collections::HashMap::new();
                    let mut read_at = std::time::Instant::now();
                    while !stop.load(Ordering::SeqCst) {
                        std::thread::sleep(WATCH);
                        let groups = tracked.lock().map(|t| t.clone()).unwrap_or_default();
                        if groups.is_empty() {
                            read_at = std::time::Instant::now();
                            continue;
                        }
                        let found = members(&groups);
                        if let Some(cpus) = cpu {
                            // What they used since the last reading, against what their
                            // CPUs allow: beyond, they are paused until it is made up.
                            let used: f64 = found
                                .iter()
                                .map(|m| {
                                    (m.cpu - used_before.get(&m.pid).copied().unwrap_or(0.0))
                                        .max(0.0)
                                })
                                .sum();
                            used_before = found.iter().map(|m| (m.pid, m.cpu)).collect();
                            let allowed = f64::from(cpus) * read_at.elapsed().as_secs_f64();
                            if used > allowed {
                                let pause = ((used - allowed) / f64::from(cpus)).min(1.0);
                                let mut alive: Vec<i32> = found.iter().map(|m| m.group).collect();
                                alive.sort_unstable();
                                alive.dedup();
                                signal_groups(&alive, Signal::Pause);
                                std::thread::sleep(Duration::from_secs_f64(pause));
                                signal_groups(&alive, Signal::Resume);
                            }
                            read_at = std::time::Instant::now();
                        }
                        // A group with no process left is no longer followed (its number
                        // may be given again to another).
                        if let Ok(mut t) = tracked.lock() {
                            t.retain(|g| {
                                !groups.contains(g) || found.iter().any(|m| m.group == *g)
                            });
                        }
                        let resident: u64 = found.iter().map(|m| m.resident).sum();
                        let over_memory = memory.is_some_and(|limit| resident > limit);
                        let crowd = found.len() as u64 > processes;
                        if over_memory || crowd {
                            let mut alive: Vec<i32> = found.iter().map(|m| m.group).collect();
                            alive.sort_unstable();
                            alive.dedup();
                            // Counted first: the job sees its command end once stopped.
                            if over_memory {
                                memory_kills.fetch_add(1, Ordering::SeqCst);
                            } else {
                                crowd_kills.fetch_add(1, Ordering::SeqCst);
                            }
                            stop_process_groups(&alive);
                        }
                    }
                })
                .ok()
        };
        Watch {
            stop,
            memory: memory_kills,
            crowd: crowd_kills,
            thread,
        }
    }
}

impl Watch {
    /// The watcher of a workspace: beyond `limit` bytes, what the job runs is stopped
    /// (counted in `memory`, here the kills for lack of disk).
    fn disk(
        dir: PathBuf,
        limit: u64,
        tracked: Arc<Mutex<Vec<i32>>>,
        groups: Option<Groups>,
    ) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let kills = Arc::new(AtomicU64::new(0));
        let thread = {
            let (stop, kills) = (stop.clone(), kills.clone());
            std::thread::Builder::new()
                .name("runix-sandbox-disk".into())
                .spawn(move || {
                    let mut waited = Duration::ZERO;
                    while !stop.load(Ordering::SeqCst) {
                        // Stopped soon when the job ends, measured every DISK_WATCH.
                        std::thread::sleep(Duration::from_millis(50));
                        waited += Duration::from_millis(50);
                        if waited < DISK_WATCH {
                            continue;
                        }
                        waited = Duration::ZERO;
                        if taken(&dir) <= limit {
                            continue;
                        }
                        let running = match &groups {
                            Some(groups) => imp::running(groups),
                            None => {
                                let tracked = tracked.lock().map(|t| t.clone()).unwrap_or_default();
                                !members(&tracked).is_empty()
                            }
                        };
                        // Only while it runs something: between two commands, nothing to
                        // stop (the next one is, if the workspace is still too big).
                        if running {
                            kills.fetch_add(1, Ordering::SeqCst);
                            match &groups {
                                Some(groups) => {
                                    imp::stop_all(groups);
                                }
                                None => {
                                    let tracked =
                                        tracked.lock().map(|t| t.clone()).unwrap_or_default();
                                    stop_process_groups(&tracked);
                                }
                            }
                        }
                    }
                })
                .ok()
        };
        Watch {
            stop,
            memory: kills,
            crowd: Arc::new(AtomicU64::new(0)),
            thread,
        }
    }
}

/// The bytes a folder takes on disk: the blocks of its files (a sparse file counts for
/// what it holds), without following links.
pub fn taken(dir: &std::path::Path) -> u64 {
    let mut total = 0;
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                folders.push(entry.path());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                total += meta.blocks() * 512;
            }
            #[cfg(not(unix))]
            {
                total += meta.len();
            }
        }
    }
    total
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.watch.take();
        self.disk.take();
        self.stop_all();
        if let Some(groups) = &self.groups {
            imp::remove(groups);
        }
    }
}

/// A process of a job.
#[derive(Clone, Copy, Debug)]
struct Member {
    pid: i32,
    group: i32,
    /// Its resident memory, in bytes.
    resident: u64,
    /// The time of CPU it used so far (user and system), in seconds.
    cpu: f64,
}

/// A time of CPU as `ps` writes it: `1:02.35` (macOS), `01:02:03`, `2-01:02:03`.
#[cfg_attr(not(unix), allow(dead_code))]
fn seconds(text: &str) -> Option<f64> {
    let (days, rest) = match text.split_once('-') {
        Some((d, rest)) => (d.parse::<f64>().ok()?, rest),
        None => (0.0, text),
    };
    let mut total = 0.0;
    for part in rest.split(':') {
        total = total * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days * 86_400.0 + total)
}

/// The time of CPU of a process, from `/proc` (finer than `ps` on Linux).
#[cfg(target_os = "linux")]
fn cpu_of(pid: i32) -> Option<f64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = after.split_whitespace().collect();
    let ticks: f64 = fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?;
    // SAFETY: sysconf only reads a value of the system.
    let hertz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (hertz > 0).then(|| ticks / hertz as f64)
}

/// The processes of these process groups, by `ps` (not the zombies: they hold nothing,
/// and wait for a parent to collect them).
#[cfg(unix)]
fn members(groups: &[i32]) -> Vec<Member> {
    let me = i32::try_from(std::process::id()).unwrap_or(0);
    let Ok(out) = Command::new("ps")
        .args([
            "-A", "-o", "pid=", "-o", "pgid=", "-o", "rss=", "-o", "time=", "-o", "stat=",
        ])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid: i32 = words.next()?.parse().ok()?;
            let group: i32 = words.next()?.parse().ok()?;
            // Kilobytes, on Linux as on macOS.
            let resident: u64 = words.next()?.parse().ok()?;
            let cpu = seconds(words.next()?)?;
            let zombie = words.next()?.starts_with('Z');
            if pid == me || zombie || !groups.contains(&group) {
                return None;
            }
            #[cfg(target_os = "linux")]
            let cpu = cpu_of(pid).unwrap_or(cpu);
            Some(Member {
                pid,
                group,
                resident: resident * 1024,
                cpu,
            })
        })
        .collect()
}

#[cfg(not(unix))]
fn members(_: &[i32]) -> Vec<Member> {
    Vec::new()
}

#[derive(Clone, Copy)]
enum Signal {
    Pause,
    Resume,
}

/// Pauses or resumes these process groups.
#[cfg(unix)]
fn signal_groups(groups: &[i32], signal: Signal) {
    let signal = match signal {
        Signal::Pause => libc::SIGSTOP,
        Signal::Resume => libc::SIGCONT,
    };
    for group in groups {
        // SAFETY: kill only sends a signal, here to a process group the job led.
        unsafe {
            libc::kill(-group, signal);
        }
    }
}

#[cfg(not(unix))]
fn signal_groups(_: &[i32], _: Signal) {}

/// Stops what is left in these process groups: how many processes there were.
#[cfg(unix)]
fn stop_process_groups(groups: &[i32]) -> usize {
    if groups.is_empty() {
        return 0;
    }
    let found = members(groups).len();
    for _ in 0..50 {
        let left = members(groups);
        if left.is_empty() {
            break;
        }
        let mut alive: Vec<i32> = left.iter().map(|m| m.group).collect();
        alive.sort_unstable();
        alive.dedup();
        for group in alive {
            // SAFETY: kill only sends a signal, here to a process group the job led.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    found
}

#[cfg(not(unix))]
fn stop_process_groups(_: &[i32]) -> usize {
    0
}

/// What the sandbox enforces, as one line (for `runix agent status` and the docs).
pub fn capabilities() -> String {
    let mut text = String::new();
    match imp::probe_groups() {
        Ok(how) => {
            let _ = write!(text, "memory, CPUs and processes: {how}");
        }
        Err(why) if cfg!(unix) => {
            let _ = write!(
                text,
                "memory, CPUs and processes: watched (its process groups: {why})"
            );
        }
        Err(why) => {
            let _ = write!(text, "memory, CPUs and processes: not enforced ({why})");
        }
    }
    match imp::network() {
        Ok(Isolation::Namespace) => text.push_str("; no network: a namespace"),
        Ok(Isolation::UserNamespace) => text.push_str("; no network: a user namespace"),
        Ok(Isolation::Seatbelt) => text.push_str("; no network: a Seatbelt profile"),
        Err(why) => {
            let _ = write!(text, "; no network: not enforced ({why})");
        }
    }
    text
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::{Groups, Isolation, Limits};

    const ROOT: &str = "/sys/fs/cgroup";

    /// The cgroup of this process, by controller (`""` for v2).
    fn own() -> Vec<(String, String)> {
        fs::read_to_string("/proc/self/cgroup")
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, ':');
                let _id = parts.next()?;
                let controllers = parts.next()?.to_owned();
                let path = parts.next()?.to_owned();
                Some((controllers, path))
            })
            .collect()
    }

    fn v2() -> bool {
        Path::new(ROOT).join("cgroup.controllers").is_file()
    }

    /// The folder of controller `name` that holds this process, in cgroup v1.
    fn v1_parent(name: &str) -> Option<PathBuf> {
        let mount = Path::new(ROOT).join(name);
        if !mount.join("cgroup.procs").is_file() {
            return None;
        }
        let path = own()
            .into_iter()
            .find(|(c, _)| c.split(',').any(|c| c == name))
            .map(|(_, p)| p)?;
        let dir = mount.join(path.trim_start_matches('/'));
        // In a container, its own cgroup may not be visible: the root of the mount is.
        Some(if dir.is_dir() { dir } else { mount })
    }

    fn write(dir: &Path, file: &str, value: &str) -> Result<(), String> {
        fs::write(dir.join(file), value).map_err(|e| format!("{file}: {e}"))
    }

    fn make(dir: &Path) -> Result<(), String> {
        match fs::create_dir(dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(format!("cannot make {}: {e}", dir.display())),
        }
    }

    pub(super) fn probe_groups() -> Result<&'static str, String> {
        let name = format!("runix-probe-{}", std::process::id());
        let limits = Limits::default();
        let (groups, how) = groups(&name, &limits, super::PROCESSES)?;
        remove(&groups);
        Ok(how)
    }

    pub(super) fn groups(
        name: &str,
        limits: &Limits,
        processes: u64,
    ) -> Result<(Groups, &'static str), String> {
        if v2() {
            let path = own()
                .into_iter()
                .find(|(c, _)| c.is_empty())
                .map(|(_, p)| p)
                .unwrap_or_default();
            let parent = Path::new(ROOT).join(path.trim_start_matches('/'));
            let needed: Vec<&str> = [
                limits.memory.map(|_| "memory"),
                limits.cpu.map(|_| "cpu"),
                Some("pids"),
            ]
            .into_iter()
            .flatten()
            .collect();
            // Its group needs the controllers handed down by the group of the agent.
            let given =
                fs::read_to_string(parent.join("cgroup.subtree_control")).unwrap_or_default();
            for c in &needed {
                if !given.split_whitespace().any(|g| g == *c) {
                    write(&parent, "cgroup.subtree_control", &format!("+{c}")).map_err(|e| {
                        format!(
                            "cgroup v2: the controller {c} is not handed down to the groups of the agent ({e})"
                        )
                    })?;
                }
            }
            let dir = parent.join(name);
            make(&dir).map_err(|e| format!("cgroup v2: {e}"))?;
            let set = || -> Result<(), String> {
                if let Some(bytes) = limits.memory {
                    write(&dir, "memory.max", &bytes.to_string())?;
                    // No swap beyond the limit, where swap is counted.
                    if dir.join("memory.swap.max").is_file() {
                        write(&dir, "memory.swap.max", "0")?;
                    }
                }
                if let Some(cpu) = limits.cpu {
                    write(
                        &dir,
                        "cpu.max",
                        &format!("{} 100000", u64::from(cpu) * 100_000),
                    )?;
                }
                write(&dir, "pids.max", &processes.to_string())
            };
            if let Err(e) = set() {
                let _ = fs::remove_dir(&dir);
                return Err(format!("cgroup v2: {e}"));
            }
            return Ok((Groups::V2(dir), "cgroup v2"));
        }
        // cgroup v1: one folder in each controller.
        let mut made = Vec::new();
        let result = (|| -> Result<(), String> {
            let mut controllers = vec!["pids"];
            if limits.memory.is_some() {
                controllers.push("memory");
            }
            if limits.cpu.is_some() {
                controllers.push("cpu");
            }
            for controller in controllers {
                let parent = v1_parent(controller)
                    .ok_or_else(|| format!("no cgroup of {controller} here"))?;
                let dir = parent.join(name);
                make(&dir)?;
                made.push(dir.clone());
                match controller {
                    "memory" => {
                        let bytes = limits.memory.unwrap_or(0).to_string();
                        write(&dir, "memory.limit_in_bytes", &bytes)?;
                        if dir.join("memory.memsw.limit_in_bytes").is_file() {
                            write(&dir, "memory.memsw.limit_in_bytes", &bytes)?;
                        }
                    }
                    "cpu" => {
                        let quota = u64::from(limits.cpu.unwrap_or(1)) * 100_000;
                        write(&dir, "cpu.cfs_period_us", "100000")?;
                        write(&dir, "cpu.cfs_quota_us", &quota.to_string())?;
                    }
                    _ => write(&dir, "pids.max", &processes.to_string())?,
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok((Groups::V1(made), "cgroup v1")),
            Err(e) => {
                for dir in made.iter().rev() {
                    let _ = fs::remove_dir(dir);
                }
                Err(format!("cgroup v1: {e}"))
            }
        }
    }

    fn procs(groups: &Groups) -> Vec<PathBuf> {
        match groups {
            Groups::V2(dir) => vec![dir.join("cgroup.procs")],
            Groups::V1(dirs) => dirs.iter().map(|d| d.join("cgroup.procs")).collect(),
        }
    }

    /// What the child does between `fork` and `exec`, prepared before: no allocation
    /// happens in it.
    struct Prepared {
        procs: Vec<CString>,
        network: Option<Isolation>,
        setgroups: CString,
        uid_map: (CString, Vec<u8>),
        gid_map: (CString, Vec<u8>),
    }

    fn cstring(path: &Path) -> CString {
        CString::new(path.as_os_str().as_encoded_bytes()).unwrap_or_default()
    }

    /// Writes `data` to the file at `path`, in the child (async-signal-safe calls only).
    fn put(path: &CString, data: &[u8]) -> std::io::Result<()> {
        // SAFETY: `path` is a valid C string; open, write and close are
        // async-signal-safe, and nothing is allocated here.
        unsafe {
            let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let written = libc::write(fd, data.as_ptr().cast(), data.len());
            let error = std::io::Error::last_os_error();
            libc::close(fd);
            if written < 0 {
                return Err(error);
            }
        }
        Ok(())
    }

    fn prepare(groups: Option<&Groups>, network: Option<Isolation>) -> Prepared {
        // SAFETY: getuid and getgid cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        Prepared {
            procs: groups
                .map(procs)
                .unwrap_or_default()
                .iter()
                .map(|p| cstring(p))
                .collect(),
            network,
            setgroups: cstring(Path::new("/proc/self/setgroups")),
            uid_map: (
                cstring(Path::new("/proc/self/uid_map")),
                format!("{uid} {uid} 1").into_bytes(),
            ),
            gid_map: (
                cstring(Path::new("/proc/self/gid_map")),
                format!("{gid} {gid} 1").into_bytes(),
            ),
        }
    }

    fn enter(p: &Prepared) -> std::io::Result<()> {
        // Into its group first: what it starts stays there.
        for path in &p.procs {
            put(path, b"0")?;
        }
        match p.network {
            None | Some(Isolation::Seatbelt) => {}
            Some(Isolation::Namespace) => {
                // SAFETY: unshare only changes the namespaces of this process.
                if unsafe { libc::unshare(libc::CLONE_NEWNET) } != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Some(Isolation::UserNamespace) => {
                // SAFETY: as above.
                if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // The same user and group inside as outside.
                put(&p.setgroups, b"deny")?;
                put(&p.uid_map.0, &p.uid_map.1)?;
                put(&p.gid_map.0, &p.gid_map.1)?;
            }
        }
        Ok(())
    }

    pub(super) fn apply(
        command: &mut Command,
        groups: Option<&Groups>,
        network: Option<Isolation>,
    ) {
        if groups.is_none() && network.is_none() {
            return;
        }
        let prepared = prepare(groups, network);
        // SAFETY: the closure only makes async-signal-safe calls (open, write, close,
        // unshare) on data prepared before the fork.
        unsafe {
            command.pre_exec(move || enter(&prepared));
        }
    }

    /// Which way the network of a command can be cut here, tried on `true`.
    pub(super) fn network() -> Result<Isolation, String> {
        let mut last = String::new();
        for isolation in [Isolation::Namespace, Isolation::UserNamespace] {
            let mut command = Command::new("true");
            command.stdout(Stdio::null()).stderr(Stdio::null());
            apply(&mut command, None, Some(isolation));
            match command.status() {
                Ok(s) if s.success() => return Ok(isolation),
                Ok(s) => last = format!("{s}"),
                Err(e) => last = e.to_string(),
            }
        }
        Err(format!("this agent may make no network namespace ({last})"))
    }

    pub(super) fn oom_kills(groups: &Groups) -> u64 {
        let read = |file: PathBuf| {
            fs::read_to_string(file)
                .unwrap_or_default()
                .lines()
                .find_map(|l| {
                    l.strip_prefix("oom_kill ")
                        .map(str::trim)
                        .map(str::to_owned)
                })
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        };
        match groups {
            Groups::V2(dir) => read(dir.join("memory.events")),
            Groups::V1(dirs) => dirs
                .iter()
                .filter(|d| d.join("memory.oom_control").is_file())
                .map(|d| read(d.join("memory.oom_control")))
                .sum(),
        }
    }

    fn members(groups: &Groups) -> Vec<i32> {
        let mut pids: Vec<i32> = procs(groups)
            .into_iter()
            .flat_map(|f| {
                fs::read_to_string(f)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| l.trim().parse().ok())
                    .collect::<Vec<i32>>()
            })
            .collect();
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    pub(super) fn running(groups: &Groups) -> bool {
        !members(groups).is_empty()
    }

    pub(super) fn stop_all(groups: &Groups) -> usize {
        let found = members(groups).len();
        for _ in 0..50 {
            let pids = members(groups);
            if pids.is_empty() {
                break;
            }
            if let Groups::V2(dir) = groups
                && dir.join("cgroup.kill").is_file()
            {
                let _ = fs::write(dir.join("cgroup.kill"), "1");
            } else {
                for pid in pids {
                    // SAFETY: kill only sends a signal.
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        found
    }

    pub(super) fn remove(groups: &Groups) {
        let dirs = match groups {
            Groups::V2(dir) => vec![dir.clone()],
            Groups::V1(dirs) => dirs.clone(),
        };
        for dir in dirs {
            for _ in 0..50 {
                if fs::remove_dir(&dir).is_ok() || !dir.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::process::Command;

    use super::{Groups, Isolation, Limits};

    const WHY: &str = "no control group on this system";

    pub(super) fn probe_groups() -> Result<&'static str, String> {
        Err(WHY.into())
    }

    pub(super) fn groups(_: &str, _: &Limits, _: u64) -> Result<(Groups, &'static str), String> {
        Err(WHY.into())
    }

    pub(super) fn apply(_: &mut Command, _: Option<&Groups>, _: Option<Isolation>) {}

    /// On macOS, a Seatbelt profile, tried on `true`.
    #[cfg(target_os = "macos")]
    pub(super) fn network() -> Result<Isolation, String> {
        let status = Command::new(super::SANDBOX_EXEC)
            .args(["-p", super::SEATBELT, "/usr/bin/true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        match status {
            Ok(s) if s.success() => Ok(Isolation::Seatbelt),
            Ok(s) => Err(format!("sandbox-exec refused the profile ({s})")),
            Err(e) => Err(format!("sandbox-exec cannot run ({e})")),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn network() -> Result<Isolation, String> {
        Err("the network of a job on its machine is cut on Linux and macOS only".into())
    }

    pub(super) fn oom_kills(_: &Groups) -> u64 {
        0
    }

    pub(super) fn running(_: &Groups) -> bool {
        false
    }

    pub(super) fn stop_all(_: &Groups) -> usize {
        0
    }

    pub(super) fn remove(_: &Groups) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_reports() {
        assert_eq!(size(64 * 1024 * 1024), "64 MB");
        assert_eq!(size(8 * 1024 * 1024 * 1024), "8 GB");
        assert_eq!(size(512), "512 bytes");
        let sandbox = Sandbox {
            limits: Limits::default(),
            groups: None,
            network: None,
            enforced: vec!["memory 64 MB, 1024 processes (cgroup v1)".into()],
            missing: vec!["no network: this agent may make no network namespace".into()],
            seen_oom: 0,
            seen_crowd: 0,
            tracked: Arc::new(Mutex::new(Vec::new())),
            watch: None,
            seen_full: 0,
            disk: None,
        };
        assert_eq!(
            sandbox.report(),
            [
                "sandbox: memory 64 MB, 1024 processes (cgroup v1)",
                "sandbox: not enforced: no network: this agent may make no network namespace",
            ]
        );
    }
}
