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
//! - **no network** (`network: none`): on Linux, a network namespace of its own, with
//!   only a loopback (a user namespace first, where the agent is not root and the
//!   system allows one); on macOS, a Seatbelt profile (`sandbox-exec`) that denies the
//!   network but the loopback and the local sockets.
//! - **only the hosts it names** (`network: restricted`, with `hosts`): its network is
//!   cut the same way, and a proxy of its own ([`egress`]), on its loopback, is the only
//!   way out, to those hosts and no other. On Linux, the agent makes one network
//!   namespace for the whole job (it must be root), where its proxy listens and each of
//!   its commands goes; on macOS, the proxy listens on the loopback Seatbelt leaves.
//! - **what it leaves behind**: when the job ends, every process still in its group is
//!   stopped, and the group removed. Without a group (macOS, or a Linux that allows
//!   none), each command of the job leads a process group of its own: what is left in
//!   them is stopped (a process that leaves its group escapes this).
//! - **memory, CPUs and processes without a group** (macOS, or a Linux that allows
//!   none): a watcher reads the process groups of the job every [`WATCH`]; when their
//!   memory, together (what they share counted once), goes beyond the limit, or they are
//!   more processes than allowed, they are all stopped, and the log says why; when they
//!   used more time of CPU than their CPUs allow since the last reading, they are paused
//!   (`SIGSTOP`) until it is made up, then resumed. It is after the fact: between two
//!   readings, a job can go beyond its limits.
//!
//! - **disk**: the workspace of the job is measured every [`DISK_WATCH`] (the blocks its
//!   files take); beyond the limit, what the job runs is stopped, and its log says why.
//!   It is after the fact too, and only its workspace counts: what it writes elsewhere
//!   (`/tmp`, a cache of its own) is not held.
//!
//! - **system calls** (Linux, an agent that is root): a seccomp filter ([`seccomp`]) on
//!   each of its commands refuses those that reach beyond the job: mounts, namespaces,
//!   kernel modules, reboot, the clock, BPF, the memory of other processes…
//!
//! - **on Windows**: a Job Object of its own, that every command of the job joins as
//!   soon as it starts (and what it starts after): memory beyond its limit is refused,
//!   a process beyond its limit is not created, its CPUs are a hard cap, and what it
//!   leaves running is stopped, even if the agent dies. Without network
//!   (`network: none`, and `restricted`, whose proxy listens on a port opened in it and
//!   held by the agent), an AppContainer of its own without any capability: each command is started in it by a launcher
//!   ([`launched`]: the program of the agent, run again), that joins the Job Object
//!   first; the AppContainer reaches no network, nor the loopback of the machine, and of
//!   the files only those Windows gives to every application (the system, the programs)
//!   and those the sandbox gives it: its workspace, the temporary folder of its profile
//!   (`TEMP`, `TMP`; removed with it), the scripts of its steps ([`Sandbox::allow`]).
//!
//! Where the system does not allow one of them (no namespace, no Seatbelt), the job still runs, and its log says what is not
//! enforced, and why.

pub mod egress;
mod seatbelt;
#[cfg(target_os = "linux")]
pub mod seccomp;
pub mod view;

#[cfg(target_os = "macos")]
use seatbelt::Apart;
#[cfg(not(target_os = "macos"))]
use view::Apart;

pub use view::{AUTHORITIES, GIVEN, View, homes, remove};

/// Removes what a job kept apart, whose folder was `_root`, had besides: on a Mac, folders
/// among those the system has for its user.
pub fn forget(_root: &std::path::Path) {
    #[cfg(target_os = "macos")]
    seatbelt::forget(_root);
}

/// Hides what the agent holds from the jobs it runs as its own user: the variables
/// named (its token) are wiped from its environment, where `/proc/PID/environ` shows
/// them, and removed; and, on Linux, the process is made one that no other process of
/// its user may read or trace (its memory, its environment, its files open). A job a
/// root agent runs as root is held by neither: that takes another user, or a container.
///
/// To call before the agent starts any thread: it changes the environment.
pub fn hide(variables: &[&str]) {
    #[cfg(unix)]
    for name in variables {
        let Ok(c_name) = std::ffi::CString::new(*name) else {
            continue;
        };
        // SAFETY: getenv gives the value in the environment of this process, a C
        // string this process owns; its bytes are overwritten in place, up to its
        // end, before any thread exists that could read it.
        unsafe {
            let value = libc::getenv(c_name.as_ptr());
            if !value.is_null() {
                std::ptr::write_bytes(value, b'x', libc::strlen(value));
            }
            std::env::remove_var(name);
        }
    }
    #[cfg(not(unix))]
    for name in variables {
        // SAFETY: no thread exists yet that could read the environment.
        unsafe { std::env::remove_var(name) };
    }
    #[cfg(target_os = "linux")]
    // SAFETY: prctl only changes a flag of this process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
}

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
    /// With `no_network`: the hosts it may reach all the same, through a proxy of its
    /// own (`network: restricted`).
    pub hosts: Option<egress::Hosts>,
    /// Bytes its workspace may take.
    pub disk: Option<u64>,
    /// The folder of the job, measured when it has a limit of disk.
    pub workspace: Option<PathBuf>,
    /// Kept apart from the files and the processes of its machine: what it does not
    /// see, and what it still does ([`view`]).
    pub view: Option<View>,
    /// What starts its commands, as [`Sandbox::set_launcher`] says, known from the start:
    /// on Windows, it opens the way out of `hosts` too.
    pub launcher: Option<(PathBuf, Vec<String>)>,
}

/// How the limits are enforced here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Groups {
    /// cgroup v2: one folder.
    V2(PathBuf),
    /// cgroup v1: a folder in each controller used (memory, cpu, pids).
    V1(Vec<PathBuf>),
    /// A Job Object of Windows.
    #[cfg(windows)]
    Job(Arc<imp::JobObject>),
}

/// A command of a job that has no sandbox, and what it starts, in a Job Object that only
/// counts what they consume: it limits nothing, and stops nothing when it is dropped.
#[cfg(windows)]
#[derive(Debug)]
pub struct Meter(Groups);

#[cfg(windows)]
impl Meter {
    /// That of the process `pid`, just started.
    pub fn of(pid: u32) -> Option<Meter> {
        let groups = imp::meter().ok()?;
        imp::join(&groups, pid);
        Some(Meter(groups))
    }

    /// What they consumed until now, as [`Sandbox::consumed`] says it.
    pub fn consumed(&self) -> Option<(u64, u64)> {
        imp::consumed(&self.0)
    }
}

/// The sandbox of one attempt of a job.
#[derive(Debug)]
pub struct Sandbox {
    limits: Limits,
    groups: Option<Groups>,
    /// The network of its commands is cut, by this means.
    network: Option<Isolation>,
    /// Its own network namespace, that each of its commands joins (`Isolation::Joined`).
    namespace: Option<std::fs::File>,
    /// Its way out to the hosts it may reach.
    egress: Option<egress::Proxy>,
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
    /// Its commands start under the seccomp filter.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    syscalls: bool,
    /// Its AppContainer, on Windows, without network.
    #[cfg(windows)]
    container: Option<imp::Container>,
    /// What starts its commands in its AppContainer: a program and its first arguments
    /// (the program of the agent when none is given).
    launcher: Option<(PathBuf, Vec<String>)>,
    /// The name of the sandbox (of its Job Object).
    #[cfg_attr(not(windows), allow(dead_code))]
    name: String,
    /// Its view of the files and the processes, when it is kept apart and that holds.
    apart: Option<Apart>,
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
    /// One network namespace for the whole job, made by the agent, where its proxy
    /// listens: each of its commands joins it.
    Joined,
    /// An AppContainer of Windows without any capability.
    AppContainer,
}

/// What tells the program of the agent, run again, to launch a command of a job in its
/// AppContainer ([`launched`]): the AppContainer, the Job Object and the command line.
pub const LAUNCH: &str = "RUNIX_SANDBOX_LAUNCH";

/// What tells the program of the agent, run again in an AppContainer, to open there the
/// port of the proxy of a job, that the agent takes from it ([`launched`]).
#[cfg(windows)]
const LISTEN: &str = "RUNIX_SANDBOX_LISTEN";

/// A program and all it starts (Windows): they stop when this is dropped, or with the
/// process that holds it.
#[cfg(windows)]
pub struct Together(#[allow(dead_code)] imp::JobObject);

#[cfg(windows)]
impl Together {
    /// Holds a program just started.
    pub fn with(child: &std::process::Child) -> Result<Together, String> {
        imp::together(child).map(Together)
    }
}

/// The folders of the administrators of a machine (Windows).
#[cfg(windows)]
pub mod administrators {
    use std::path::Path;

    /// Makes a folder of theirs, which only they and the system open, what is made in it
    /// included, from the instant it is there. An error when something has that name.
    pub fn make(path: &Path) -> std::io::Result<()> {
        super::imp::make_theirs(path)
    }

    /// Whether they, or the system, are its owner.
    pub fn own(path: &Path) -> std::io::Result<bool> {
        super::imp::is_theirs(path)
    }
}

/// When this program was run again by a sandbox to launch a command of a job in its
/// AppContainer (Windows): launches it there and waits for it, and gives its exit code,
/// for the program to end with. Otherwise `None`: the program goes on as usual. The
/// program of the agent calls it first thing.
pub fn launched() -> Option<i32> {
    LAUNCHER.store(true, Ordering::Relaxed);
    #[cfg(windows)]
    if std::env::var_os(LAUNCH).is_none() && std::env::var_os(LISTEN).is_some() {
        return Some(imp::listen());
    }
    let spec = std::env::var(LAUNCH).ok()?;
    #[cfg(windows)]
    {
        Some(imp::launch(&spec))
    }
    #[cfg(target_os = "linux")]
    {
        view::is_spec(&spec).then(|| view::launch(&spec))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = spec;
        None
    }
}

/// Whether this machine can keep a job apart from its files and its processes with
/// `view` ([`view`]), tried now; why not, otherwise. The program that asks must be one
/// that calls [`launched`] first: it is its own launcher.
pub fn can_keep_apart(view: &View) -> Result<(), String> {
    let limits = Limits {
        view: Some(view.clone()),
        ..Limits::default()
    };
    let sandbox = Sandbox::new(&format!("probe-{}", std::process::id()), &limits);
    if sandbox.apart() {
        return Ok(());
    }
    Err(sandbox
        .missing
        .iter()
        .find_map(|m| m.strip_prefix("kept apart: "))
        .unwrap_or("not on this system")
        .to_owned())
}

/// Whether this program is one that calls [`launched`]: run again, it is a launcher.
static LAUNCHER: AtomicBool = AtomicBool::new(false);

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
            namespace: None,
            egress: None,
            enforced: Vec::new(),
            missing: Vec::new(),
            seen_oom: 0,
            seen_crowd: 0,
            tracked: Arc::new(Mutex::new(Vec::new())),
            watch: None,
            seen_full: 0,
            disk: None,
            syscalls: false,
            #[cfg(windows)]
            container: None,
            launcher: limits.launcher.clone(),
            name: name.to_owned(),
            apart: None,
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
        let hosts = limits.hosts.as_ref().filter(|_| limits.no_network);
        #[cfg(not(windows))]
        if let Some(hosts) = hosts {
            match imp::egress() {
                Ok((isolation, namespace, listener)) => {
                    match egress::Proxy::serve(listener, hosts.clone()) {
                        Ok(proxy) => {
                            sandbox.network = Some(isolation);
                            sandbox.namespace = namespace;
                            sandbox.enforced.push(format!(
                                "network only through its proxy, to {} ({})",
                                hosts.describe(),
                                match isolation {
                                    Isolation::Seatbelt => "a Seatbelt profile",
                                    _ => "a namespace of its own",
                                }
                            ));
                            sandbox.egress = Some(proxy);
                        }
                        Err(e) => sandbox
                            .missing
                            .push(format!("its allow-list: no proxy ({e}): no network")),
                    }
                }
                Err(why) => sandbox
                    .missing
                    .push(format!("its allow-list: {why}: no network")),
            }
        }
        #[cfg(windows)]
        if limits.no_network {
            match imp::Container::new(name, limits.workspace.as_deref()) {
                Ok(container) => {
                    sandbox.network = Some(Isolation::AppContainer);
                    let proxy = hosts.map(|hosts| {
                        let listener = container.listener(sandbox.launcher.as_ref())?;
                        egress::Proxy::serve(listener, hosts.clone())
                            .map_err(|e| format!("no proxy ({e})"))
                    });
                    if let Some(Err(why)) = &proxy {
                        sandbox
                            .missing
                            .push(format!("its allow-list: {why}: no network"));
                    }
                    sandbox.egress = proxy.and_then(Result::ok);
                    sandbox.enforced.push(match &sandbox.egress {
                        Some(proxy) => format!(
                            "network only through its proxy, to {} (an AppContainer of its own)",
                            proxy.hosts().describe()
                        ),
                        None => {
                            "no network (an AppContainer of its own, without any capability)".into()
                        }
                    });
                    sandbox.container = Some(container);
                }
                Err(why) => sandbox.missing.push(format!("no network: {why}")),
            }
        }
        #[cfg(not(windows))]
        if limits.no_network && sandbox.egress.is_none() {
            match imp::network() {
                Ok(isolation) => {
                    sandbox.network = Some(isolation);
                    sandbox.enforced.push(match isolation {
                        Isolation::Namespace => "no network (a namespace of its own)".into(),
                        Isolation::UserNamespace => {
                            "no network (a user and network namespace of its own)".into()
                        }
                        Isolation::Seatbelt => "no network (a Seatbelt profile)".into(),
                        Isolation::Joined | Isolation::AppContainer => {
                            "no network (a namespace of its own)".into()
                        }
                    });
                }
                Err(why) => sandbox.missing.push(format!("no network: {why}")),
            }
        }
        #[cfg(target_os = "linux")]
        match seccomp::probe() {
            // Kept apart: it has the filter whoever its agent is, with its view.
            _ if limits.view.is_some() => {}
            Ok(refused) => {
                sandbox.syscalls = true;
                sandbox.enforced.push(format!(
                    "{refused} system calls refused (a seccomp filter: mount, unshare, setns, \
                     a clone into a namespace, kernel modules, reboot, BPF…)"
                ));
            }
            Err(why) => sandbox.missing.push(format!("system calls: {why}")),
        }
        if let Some(view) = &limits.view {
            match sandbox.keep_apart(name, view) {
                Ok(()) if cfg!(target_os = "macos") => sandbox.enforced.push(
                    "kept apart (a Seatbelt profile): it only reads the machine, but its \
                     workspace and the temporary folders; it does not see \
                     the home of its user, their keychains, nor the folder of its agent, \
                     and has a home of its own; it starts nothing outside of its profile, \
                     and what it leaves running ends with its step"
                        .into(),
                ),
                Ok(()) => sandbox.enforced.push(
                    "kept apart (namespaces of its own): it only reads the machine, but its \
                     workspace; the home of its user, /run, /dev and the temporary folders \
                     are its own, empty; it sees its own processes only, those of a step \
                     end with it, and it has no privilege (a seccomp filter, no sudo, no \
                     capability but, as root, to give its own files to another user)"
                        .into(),
                ),
                Err(why) => sandbox.missing.push(format!("kept apart: {why}")),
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

    /// What all that ran in it consumed, where only it can say (its Job Object, on
    /// Windows): the CPU time, user and system, in milliseconds, and the most memory one
    /// of its processes held, in bytes.
    pub fn consumed(&self) -> Option<(u64, u64)> {
        #[cfg(windows)]
        return self.groups.as_ref().and_then(imp::consumed);
        #[cfg(not(windows))]
        None
    }

    /// The bytes its commands received from the network and those they sent, where they
    /// have one of their own: through the proxy to the hosts it may reach, or none at
    /// all. That of the machine does not say what is whose.
    pub fn carried(&self) -> Option<(u64, u64)> {
        match &self.egress {
            Some(proxy) => Some(proxy.carried()),
            None => self.network.map(|_| (0, 0)),
        }
    }

    /// How its network is cut, if it is.
    pub fn network(&self) -> Option<Isolation> {
        self.network
    }

    /// What starts its commands in its AppContainer, on Windows: `program` run with
    /// `args` first, that calls [`launched`] (the program of the agent when none is
    /// given).
    pub fn set_launcher(&mut self, program: PathBuf, args: Vec<String>) {
        self.launcher = Some((program, args));
    }

    /// Gives its AppContainer, on Windows, `path`: a file to read and run, or a folder
    /// to read and write with what it holds. Kept apart, on Linux: a file hidden from
    /// it (the script of a step), shown. Elsewhere, nothing to do.
    pub fn allow(&self, path: &std::path::Path) -> Result<(), String> {
        #[cfg(windows)]
        if let Some(container) = &self.container {
            return container.allow(path);
        }
        if let Some(apart) = &self.apart {
            return apart.allow(path);
        }
        Ok(())
    }

    /// Lets a job kept apart (Linux) write in `path`, a folder of the machine it would
    /// only read: what it changes there is kept beside, seen by it alone from one of its
    /// commands to the next, and goes with it. An error on macOS, which has nothing of
    /// the kind: it only reads it. For the others, nothing to do.
    pub fn over(&mut self, path: &std::path::Path) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let _ = path;
            match self.apart {
                Some(_) => Err("macOS has no way to keep the changes of a job beside".into()),
                None => Ok(()),
            }
        }
        #[cfg(not(target_os = "macos"))]
        self.apart.as_mut().map_or(Ok(()), |apart| apart.over(path))
    }

    /// The `PATH` its commands start with, when it is not that of its agent: kept apart on
    /// macOS, a job has commands of its own first.
    pub fn path(&self) -> Option<std::ffi::OsString> {
        #[cfg(target_os = "macos")]
        return self.apart.as_ref().map(|apart| apart.path().to_owned());
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Lets a job kept apart on macOS read and write in `folder`, made for it outside of
    /// its workspace (the keychain it signs with). Elsewhere, nothing to do.
    pub fn share(&self, folder: &std::path::Path) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        if let Some(apart) = &self.apart {
            return apart.share(folder);
        }
        let _ = folder;
        Ok(())
    }

    /// The home a job kept apart on macOS has instead of that of its user. Elsewhere, none:
    /// it is one inside of its view only.
    pub fn home(&self) -> Option<std::path::PathBuf> {
        #[cfg(target_os = "macos")]
        return self.apart.as_ref().map(|apart| apart.home());
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Whether its commands are started by a launcher, only to cut their network through
    /// a user namespace: where there is one. The process that makes that namespace must
    /// be one its user may look into, and until it is another program it is a copy of
    /// the agent, its token and its secrets in it.
    fn cut(&self) -> bool {
        cfg!(target_os = "linux")
            && self.apart.is_none()
            && self.network == Some(Isolation::UserNamespace)
            && (self.launcher.is_some() || LAUNCHER.load(Ordering::Relaxed))
    }

    /// Waits, after a command, until nothing of it is left: a job kept apart changes
    /// nothing in its workspace once its command is over, however it ended.
    /// An error when it does not end.
    pub fn settled(&self) -> Result<(), String> {
        self.apart.as_ref().map_or(Ok(()), Apart::settled)
    }

    /// The name a variable of the job has on its commands: when a launcher starts them,
    /// one it does not read ([`view::GIVEN`]), since it starts outside of what the job
    /// is held to (`LD_PRELOAD` would run in it).
    pub fn variable(&self, name: &str) -> String {
        if (cfg!(target_os = "linux") && self.apart.is_some()) || self.cut() {
            format!("{}{name}", view::GIVEN)
        } else {
            name.to_owned()
        }
    }

    /// Whether the job is kept apart from the files and the processes of its machine:
    /// asked ([`Limits::view`]) and enforced.
    pub fn apart(&self) -> bool {
        self.apart.is_some()
    }

    /// Makes the view of the job ready, and tries it on `true`.
    #[cfg(target_os = "linux")]
    fn keep_apart(&mut self, name: &str, view: &View) -> Result<(), String> {
        if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            return Err("no seccomp filter for this architecture".into());
        }
        self.apart = Some(view::Apart::new(name, view)?);
        let mut probe = self.command("true", &[]);
        // Where the agent was started from may be hidden from its jobs (its home).
        let tried = probe
            .current_dir("/")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output();
        let why = match tried {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => {
                let said = String::from_utf8_lossy(&out.stderr);
                let said = said.lines().last().unwrap_or_default().trim();
                let said = said
                    .strip_prefix("runix: the job is not kept apart: ")
                    .unwrap_or(said);
                if said.is_empty() {
                    format!("its launcher: {}", out.status)
                } else {
                    said.to_owned()
                }
            }
            Err(e) => format!("its launcher: {e}"),
        };
        self.apart = None;
        Err(why)
    }

    /// Makes the profile of the job ready; it is tried there.
    #[cfg(target_os = "macos")]
    fn keep_apart(&mut self, name: &str, view: &View) -> Result<(), String> {
        self.apart = Some(Apart::new(name, view)?);
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn keep_apart(&mut self, _name: &str, _view: &View) -> Result<(), String> {
        Err("only on Linux and macOS: on this system, a container does it".into())
    }

    /// The program that starts its commands in its namespaces.
    #[cfg(target_os = "linux")]
    fn launcher(&self) -> Command {
        match &self.launcher {
            Some((program, args)) => {
                let mut command = Command::new(program);
                command.args(args);
                command
            }
            // This very program, even when the file was replaced by another version since.
            None => {
                use std::os::unix::process::CommandExt;
                let mut command = Command::new("/proc/self/exe");
                command.arg0("runix");
                command
            }
        }
    }

    /// A command of the job, `program` with `args`, that starts in the sandbox and
    /// leads a process group of its own (to [`Sandbox::track`] once spawned).
    pub fn command(&self, program: &str, args: &[&str]) -> Command {
        #[cfg(windows)]
        if let Some(container) = &self.container {
            let (launcher, first) = match &self.launcher {
                Some((program, args)) => (program.clone(), args.clone()),
                None => (
                    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("runix")),
                    Vec::new(),
                ),
            };
            let mut line = vec![imp::quote(&imp::resolve(program))];
            line.extend(args.iter().map(|a| imp::quote(a)));
            let job = match &self.groups {
                Some(Groups::Job(_)) => self.name.as_str(),
                _ => "",
            };
            let mut command = Command::new(launcher);
            command.args(first).env(
                LAUNCH,
                format!("{}\u{1f}{job}\u{1f}{}", container.name(), line.join(" ")),
            );
            return command;
        }
        #[cfg(target_os = "linux")]
        if let Some(apart) = &self.apart {
            // Its launcher makes its namespaces, its network cut among them; a network
            // made for the whole job is joined before, as its group is.
            let net = matches!(
                self.network,
                Some(Isolation::Namespace | Isolation::UserNamespace)
            );
            let mut command = self.launcher();
            // Of the variables of the agent, those that say nothing of it.
            command.env_clear().envs(
                std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(view::kept)),
            );
            // A user without one: its temporary folder, always its own.
            command.env("HOME", apart.home.as_deref().unwrap_or("/tmp".as_ref()));
            // As root, `tar` gives what it extracts to whom the archive says: the job could
            // not write in it any more, without the privilege root usually has.
            #[cfg(target_os = "linux")]
            // SAFETY: geteuid only reads who this process is.
            if unsafe { libc::geteuid() } == 0 {
                command.env("TAR_OPTIONS", "--no-same-owner");
            }
            command.env(LAUNCH, apart.spec(net, true, program, args));
            imp::apply(
                &mut command,
                self.groups.as_ref(),
                self.network.filter(|n| *n == Isolation::Joined),
                self.namespace.as_ref(),
            );
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            return command;
        }
        #[cfg(target_os = "linux")]
        if self.cut() {
            let mut command = self.launcher();
            command.env(LAUNCH, view::cut(program, args));
            imp::apply(&mut command, self.groups.as_ref(), None, None);
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            return command;
        }
        #[cfg(target_os = "macos")]
        if let Some(apart) = &self.apart {
            use std::os::unix::process::CommandExt;
            let mut command = apart.command(program, self.network.is_some());
            command.args(args).process_group(0);
            return command;
        }
        let mut command = if self.network == Some(Isolation::Seatbelt) {
            let mut c = Command::new(SANDBOX_EXEC);
            c.args(["-p", SEATBELT, program]).args(args);
            c
        } else {
            let mut c = Command::new(program);
            c.args(args);
            c
        };
        imp::apply(
            &mut command,
            self.groups.as_ref(),
            self.network,
            self.namespace.as_ref(),
        );
        // Last, once in its group and its network.
        #[cfg(target_os = "linux")]
        if self.syscalls {
            seccomp::apply(&mut command);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
    }

    /// A command of the job started: its process group is followed to the end.
    pub fn track(&self, pid: u32) {
        if let Some(groups) = &self.groups {
            imp::join(groups, pid);
        }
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
            Some(if cfg!(windows) {
                format!("sandbox: memory refused beyond its limit (the job may use {limit})")
            } else {
                format!("sandbox: killed for lack of memory (the job may use {limit})")
            })
        } else {
            None
        }
    }

    /// Whether the watcher stopped the job for too many processes since the last time it
    /// was asked: what to say in the log, then.
    pub fn too_many_processes(&mut self) -> Option<String> {
        let count = match (&self.watch, &self.groups) {
            (Some(watch), _) => watch.crowd.load(Ordering::SeqCst),
            (None, Some(groups)) => imp::refused_processes(groups),
            (None, None) => 0,
        };
        if count > self.seen_crowd {
            self.seen_crowd = count;
            let limit = self.limits.processes.unwrap_or(PROCESSES);
            Some(if cfg!(windows) {
                format!(
                    "sandbox: a process refused beyond its limit (the job may run {limit} at once)"
                )
            } else {
                format!("sandbox: stopped for too many processes (the job may run {limit} at once)")
            })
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
            .chain(
                self.egress
                    .as_mut()
                    .map(egress::Proxy::refused)
                    .unwrap_or_default(),
            )
            .collect()
    }

    /// What the commands of the job are given in their environment: the address of its
    /// proxy, when it has one (`network: restricted`).
    pub fn env(&self) -> Vec<(String, String)> {
        let proxy = self.egress.as_ref().map(egress::Proxy::env);
        #[cfg(windows)]
        if let Some(container) = &self.container {
            let temp = container.temp().display().to_string();
            return [("TEMP".into(), temp.clone()), ("TMP".into(), temp)]
                .into_iter()
                .chain(proxy.unwrap_or_default())
                .collect();
        }
        proxy.unwrap_or_default()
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
                        // What processes share (the pages of the same programs) is in the
                        // resident memory of each: held against them only once it is
                        // counted once.
                        // Read twice before anything is stopped: when several end during a
                        // reading, those read last hold the share of those read first.
                        let over_memory = memory.is_some_and(|limit| {
                            resident > limit
                                && own(&found) > limit
                                && own(&members(&groups)) > limit
                        });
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
    (hertz > 0).then_some(ticks / hertz as f64)
}

/// The memory these processes use together, what they share counted once. A process that
/// does not let it be read counts for its resident memory.
fn own(found: &[Member]) -> u64 {
    found
        .iter()
        .map(|m| own_memory(m.pid).unwrap_or(m.resident))
        .sum()
}

/// Its proportional share: a page several processes map is divided between them. Where it
/// may not be read, the resident memory it has now: none once it has ended.
#[cfg(target_os = "linux")]
fn own_memory(pid: i32) -> Option<u64> {
    let share = || -> Option<u64> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
        let kilobytes = text.lines().find_map(|l| l.strip_prefix("Pss:"))?;
        let kilobytes: u64 = kilobytes.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kilobytes * 1024)
    };
    share().or_else(
        || match std::fs::read_to_string(format!("/proc/{pid}/statm")) {
            Ok(pages) => {
                let pages: u64 = pages.split_whitespace().nth(1)?.parse().ok()?;
                // SAFETY: sysconf only reads a value of the system.
                let size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
                Some(pages * size)
            }
            // Ended, and its parent has collected it: before the file is opened, or read.
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => Some(0),
            Err(_) => None,
        },
    )
}

/// Its physical footprint, as the system holds it against a process: the pages of the
/// libraries every process maps are not in it, those it has compressed are. None once it
/// has ended.
#[cfg(target_os = "macos")]
fn own_memory(pid: i32) -> Option<u64> {
    // SAFETY: a structure of integers, that the call fills when it answers 0.
    unsafe {
        let mut usage: libc::rusage_info_v0 = std::mem::zeroed();
        let read = libc::proc_pid_rusage(
            pid,
            libc::RUSAGE_INFO_V0,
            std::ptr::from_mut(&mut usage).cast(),
        );
        if read != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return Some(0);
        }
        (read == 0).then_some(usage.ri_phys_footprint)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn own_memory(_: i32) -> Option<u64> {
    None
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

/// Asks what is in this process group to end (`SIGTERM`); whether it could be: on Windows,
/// nothing can.
pub fn ask_to_end(group: u32) -> bool {
    #[cfg(unix)]
    if let Ok(group @ 2..) = i32::try_from(group) {
        // SAFETY: kill only sends a signal, here to a process group the job led.
        return unsafe { libc::kill(-group, libc::SIGTERM) } == 0;
    }
    let _ = group;
    false
}

/// Whether something still runs in this process group.
pub fn runs_in(group: u32) -> bool {
    #[cfg(unix)]
    if let Ok(group @ 2..) = i32::try_from(group) {
        // SAFETY: no signal is sent: it only says whether the group has a process, that
        // may be one that ended and that its parent does not collect.
        return unsafe { libc::kill(-group, 0) } == 0 && !members(&[group]).is_empty();
    }
    let _ = group;
    false
}

/// Stops all that is in this process group.
pub fn stop_group(group: u32) {
    if let Ok(group @ 2..) = i32::try_from(group) {
        // Without `ps`, which says what is left, at least once.
        #[cfg(unix)]
        // SAFETY: kill only sends a signal, here to a process group the job led.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
        stop_process_groups(&[group]);
    }
}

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
        // Paused first: a group is not killed at once everywhere (macOS goes from one
        // process to the next), and a shell whose commands are killed before it would go on.
        signal_groups(&alive, Signal::Pause);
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
        Ok(Isolation::Namespace | Isolation::Joined) => {
            text.push_str("; no network: a namespace; only some hosts: a namespace and a proxy");
        }
        Ok(Isolation::UserNamespace) => text.push_str(
            "; no network: a user namespace; only some hosts: not enforced (the agent is not root)",
        ),
        Ok(Isolation::Seatbelt) => {
            text.push_str("; no network: a Seatbelt profile; only some hosts: a proxy");
        }
        Ok(Isolation::AppContainer) => {
            text.push_str("; no network: an AppContainer; only some hosts: a proxy");
        }
        Err(why) => {
            let _ = write!(text, "; no network: not enforced ({why})");
        }
    }
    #[cfg(target_os = "linux")]
    match seccomp::probe() {
        Ok(refused) => {
            let _ = write!(text, "; system calls: {refused} refused (seccomp)");
        }
        Err(why) => {
            let _ = write!(text, "; system calls: not filtered ({why})");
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

    /// The controllers a group of a job needs.
    fn needed(limits: &Limits) -> Vec<&'static str> {
        [
            limits.memory.map(|_| "memory"),
            limits.cpu.map(|_| "cpu"),
            Some("pids"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Group `parent` hands down to its groups the controllers the job needs.
    fn hand_down(parent: &Path, limits: &Limits) -> Result<(), String> {
        let given = fs::read_to_string(parent.join("cgroup.subtree_control")).unwrap_or_default();
        for c in needed(limits) {
            if !given.split_whitespace().any(|g| g == c) {
                write(parent, "cgroup.subtree_control", &format!("+{c}")).map_err(|e| {
                    format!(
                        "under {}: the controller {c} is not handed down ({e})",
                        parent.display()
                    )
                })?;
            }
        }
        Ok(())
    }

    /// The group `name` of a job under `parent`, with its limits, once a process has
    /// joined it: where the system refuses, every command of the job would fail to start.
    fn v2_group(
        parent: &Path,
        name: &str,
        limits: &Limits,
        processes: u64,
    ) -> Result<Groups, String> {
        hand_down(parent, limits)?;
        let dir = parent.join(name);
        make(&dir).map_err(|e| format!("under {}: {e}", parent.display()))?;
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
            write(&dir, "pids.max", &processes.to_string())?;
            let mut probe = Command::new("true");
            probe
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            apply(&mut probe, Some(&Groups::V2(dir.clone())), None, None);
            probe
                .status()
                .map_err(|e| format!("a process cannot join it ({e})"))?;
            Ok(())
        };
        match set() {
            Ok(()) => Ok(Groups::V2(dir)),
            Err(e) => {
                let _ = fs::remove_dir(&dir);
                Err(format!("under {}: {e}", parent.display()))
            }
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
            // Under the group of the agent first (a service with `Delegate=yes`). Where
            // its commands cannot join a group made there (the group of the agent holds
            // processes of its own: a group with processes hands down no controller),
            // under a group of RUNIX at the root, which holds none, where the agent may
            // make one (as root).
            let mut why = Vec::new();
            match v2_group(&parent, name, limits, processes) {
                Ok(groups) => return Ok((groups, "cgroup v2")),
                Err(e) => why.push(e),
            }
            let ours = Path::new(ROOT).join("runix");
            if parent != ours && parent != Path::new(ROOT) {
                let made = make(&ours)
                    .map_err(|e| format!("under {}: {e}", ours.display()))
                    .and_then(|()| hand_down(Path::new(ROOT), limits))
                    .and_then(|()| v2_group(&ours, name, limits, processes));
                match made {
                    Ok(groups) => return Ok((groups, "cgroup v2")),
                    Err(e) => why.push(e),
                }
            }
            return Err(format!("cgroup v2: {}", why.join("; ")));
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
        /// The namespace of the job, for `Isolation::Joined` (-1 without).
        namespace: libc::c_int,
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

    fn prepare(
        groups: Option<&Groups>,
        network: Option<Isolation>,
        namespace: Option<&std::fs::File>,
    ) -> Prepared {
        use std::os::fd::AsRawFd;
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
            namespace: namespace.map_or(-1, AsRawFd::as_raw_fd),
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
            None | Some(Isolation::Seatbelt | Isolation::AppContainer) => {}
            Some(Isolation::Joined) => {
                // SAFETY: setns only changes the namespace of this process, to that of
                // the job, a file kept open by its sandbox.
                if unsafe { libc::setns(p.namespace, libc::CLONE_NEWNET) } != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Some(Isolation::Namespace) => {
                // SAFETY: unshare only changes the namespaces of this process.
                if unsafe { libc::unshare(libc::CLONE_NEWNET) } != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Where it may not (few capabilities), the command runs without.
                let _ = super::egress::linux::loopback_up();
            }
            Some(Isolation::UserNamespace) => {
                // An agent that hid itself ([`super::hide`]) may not write its own
                // maps: this process, about to be the command, is not the agent.
                // SAFETY: prctl only changes a flag of this process.
                unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1) };
                // SAFETY: as above.
                if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // The same user and group inside as outside.
                put(&p.setgroups, b"deny")?;
                put(&p.uid_map.0, &p.uid_map.1)?;
                put(&p.gid_map.0, &p.gid_map.1)?;
                let _ = super::egress::linux::loopback_up();
            }
        }
        Ok(())
    }

    pub(super) fn apply(
        command: &mut Command,
        groups: Option<&Groups>,
        network: Option<Isolation>,
        namespace: Option<&std::fs::File>,
    ) {
        if groups.is_none() && network.is_none() {
            return;
        }
        let prepared = prepare(groups, network, namespace);
        // SAFETY: the closure only makes async-signal-safe calls (open, write, close,
        // unshare, setns, socket, ioctl) on data prepared before the fork.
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
            apply(&mut command, None, Some(isolation), None);
            match command.status() {
                Ok(s) if s.success() => return Ok(isolation),
                Ok(s) => last = format!("{s}"),
                Err(e) => last = e.to_string(),
            }
        }
        Err(format!("this agent may make no network namespace ({last})"))
    }

    /// The network of a job that may reach some hosts: one namespace for the job, and a
    /// listener on its loopback, for its proxy.
    pub(super) fn egress()
    -> Result<(Isolation, Option<std::fs::File>, std::net::TcpListener), String> {
        let (namespace, listener) = super::egress::new_namespace()?;
        Ok((Isolation::Joined, Some(namespace), listener))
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

    /// Every command joins its group before it starts (see `apply`).
    pub(super) fn join(_: &Groups, _: u32) {}

    pub(super) fn refused_processes(_: &Groups) -> u64 {
        0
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

#[cfg(not(any(target_os = "linux", windows)))]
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

    pub(super) fn apply(
        _: &mut Command,
        _: Option<&Groups>,
        _: Option<Isolation>,
        _: Option<&std::fs::File>,
    ) {
    }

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

    /// The network of a job that may reach some hosts: cut by Seatbelt but for the
    /// loopback, where its proxy listens.
    pub(super) fn egress()
    -> Result<(Isolation, Option<std::fs::File>, std::net::TcpListener), String> {
        let isolation = network()?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("cannot listen on the loopback: {e}"))?;
        Ok((isolation, None, listener))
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

    pub(super) fn join(_: &Groups, _: u32) {}

    pub(super) fn refused_processes(_: &Groups) -> u64 {
        0
    }
}

/// On Windows, a Job Object of its own: its memory (all its processes together), its
/// processes at once and its share of the CPUs are limits of Windows itself, and every
/// process it holds is stopped with it, even if the agent dies (`KILL_ON_JOB_CLOSE`).
///
/// A command of the job joins it as soon as it starts, and what it starts after is
/// in it too. Windows refuses what goes beyond: memory beyond the limit is not given
/// (the program that asks for it fails), a process beyond the limit is not created;
/// each refusal reaches the agent through a completion port, and the log says it.
#[cfg(windows)]
mod imp {
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_ALL, HANDLE,
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree, SetHandleInformation,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, GetSecurityInfo,
        NO_MULTIPLE_TRUSTEE, SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SetEntriesInAclW,
        SetNamedSecurityInfoW, SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP,
        TRUSTEE_W,
    };
    use windows_sys::Win32::Security::Isolation::{
        CreateAppContainerProfile, DeleteAppContainerProfile,
        DeriveAppContainerSidFromAppContainerName, GetAppContainerFolderPath,
    };
    use windows_sys::Win32::Security::{
        ACL, CreateWellKnownSid, DACL_SECURITY_INFORMATION, FreeSid, IsWellKnownSid,
        NO_INHERITANCE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SECURITY_MAX_SID_SIZE,
        SUB_CONTAINERS_AND_OBJECTS_INHERIT, WinBuiltinAdministratorsSid, WinBuiltinAnyPackageSid,
        WinLocalSystemSid,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, DDD_EXACT_MATCH_ON_REMOVE, DDD_NO_BROADCAST_SYSTEM,
        DDD_REMOVE_DEFINITION, DefineDosDeviceW, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, QueryDosDeviceW, READ_CONTROL, WRITE_DAC,
    };
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::IO::{
        CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
        JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectAssociateCompletionPortInformation,
        JobObjectBasicAccountingInformation, JobObjectCpuRateControlInformation,
        JobObjectExtendedLimitInformation, OpenJobObjectW, QueryInformationJobObject,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
        GetCurrentProcess, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
        PROCESS_DUP_HANDLE, PROCESS_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        ReleaseMutex, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
        WaitForSingleObject,
    };

    /// The right to put a process in a Job Object.
    const JOB_OBJECT_ASSIGN_PROCESS: u32 = 1;

    use super::{Groups, Isolation, Limits};

    /// What Windows posts when a process of the job is refused for the processes at once.
    const MSG_ACTIVE_PROCESS_LIMIT: u32 = 3;
    /// ... and when memory is refused beyond the limit of the job.
    const MSG_JOB_MEMORY_LIMIT: u32 = 10;

    /// A Job Object and its completion port, closed when dropped (and what it holds
    /// stopped then).
    pub struct JobObject {
        job: HANDLE,
        port: HANDLE,
        memory: AtomicU64,
        processes: AtomicU64,
    }

    // The handles are only used through the calls of Windows, from any thread.
    unsafe impl Send for JobObject {}
    unsafe impl Sync for JobObject {}

    impl std::fmt::Debug for JobObject {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "JobObject({:p})", self.job)
        }
    }

    impl PartialEq for JobObject {
        fn eq(&self, other: &Self) -> bool {
            self.job == other.job
        }
    }

    impl Eq for JobObject {}

    impl Drop for JobObject {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.job);
                CloseHandle(self.port);
            }
        }
    }

    impl JobObject {
        fn new(name: Option<&str>) -> Result<JobObject, String> {
            let name = name.map(|n| wide(job_name(n)));
            let job = unsafe {
                CreateJobObjectW(
                    std::ptr::null(),
                    name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
                )
            };
            if job.is_null() {
                return Err(format!(
                    "no Job Object: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let port =
                unsafe { CreateIoCompletionPort(-1isize as HANDLE, std::ptr::null_mut(), 0, 1) };
            let made = JobObject {
                job,
                port,
                memory: AtomicU64::new(0),
                processes: AtomicU64::new(0),
            };
            if port.is_null() {
                return Err(format!(
                    "no completion port: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let associate = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
                CompletionKey: std::ptr::null_mut(),
                CompletionPort: port,
            };
            made.set(JobObjectAssociateCompletionPortInformation, &associate)?;
            Ok(made)
        }

        fn set<T>(&self, class: i32, value: &T) -> Result<(), String> {
            let ok = unsafe {
                SetInformationJobObject(
                    self.job,
                    class,
                    (value as *const T).cast(),
                    size_of::<T>() as u32,
                )
            };
            if ok == 0 {
                Err(std::io::Error::last_os_error().to_string())
            } else {
                Ok(())
            }
        }

        /// What Windows says of it: the structure of `class`.
        fn get<T: Default>(&self, class: i32) -> Option<T> {
            let mut info = T::default();
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job,
                    class,
                    (&raw mut info).cast(),
                    size_of::<T>() as u32,
                    std::ptr::null_mut(),
                )
            };
            (ok != 0).then_some(info)
        }

        /// How many of its processes are running.
        fn active(&self) -> u32 {
            self.get(JobObjectBasicAccountingInformation)
                .map_or(0, |info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION| {
                    info.ActiveProcesses
                })
        }

        /// Counts what Windows posted since the last time: refusals of memory and of
        /// processes.
        fn read_port(&self) {
            loop {
                let mut message = 0u32;
                let mut key = 0usize;
                let mut overlapped: *mut OVERLAPPED = std::ptr::null_mut();
                let got = unsafe {
                    GetQueuedCompletionStatus(self.port, &mut message, &mut key, &mut overlapped, 0)
                };
                if got == 0 {
                    return;
                }
                match message {
                    MSG_JOB_MEMORY_LIMIT => {
                        self.memory.fetch_add(1, Ordering::SeqCst);
                    }
                    MSG_ACTIVE_PROCESS_LIMIT => {
                        self.processes.fetch_add(1, Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
        }
    }

    fn job(groups: &Groups) -> Option<&JobObject> {
        match groups {
            Groups::Job(job) => Some(job),
            _ => None,
        }
    }

    pub(super) fn consumed(groups: &Groups) -> Option<(u64, u64)> {
        let job = job(groups)?;
        let times: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION =
            job.get(JobObjectBasicAccountingInformation)?;
        let held: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
            job.get(JobObjectExtendedLimitInformation)?;
        // By 100 nanoseconds; those that ended are counted too.
        let time = u64::try_from(times.TotalUserTime + times.TotalKernelTime).unwrap_or(0);
        (times.TotalProcesses > 0).then_some((time / 10_000, held.PeakProcessMemoryUsed as u64))
    }

    pub(super) fn probe_groups() -> Result<&'static str, String> {
        JobObject::new(None).map(|_| "a Job Object")
    }

    /// A Job Object without a name nor a limit.
    pub(super) fn meter() -> Result<Groups, String> {
        JobObject::new(None).map(|job| Groups::Job(Arc::new(job)))
    }

    pub(super) fn groups(
        name: &str,
        limits: &Limits,
        processes: u64,
    ) -> Result<(Groups, &'static str), String> {
        let made = JobObject::new(Some(name))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        info.BasicLimitInformation.ActiveProcessLimit =
            u32::try_from(processes).unwrap_or(u32::MAX);
        if let Some(bytes) = limits.memory {
            info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = usize::try_from(bytes).unwrap_or(usize::MAX);
        }
        made.set(JobObjectExtendedLimitInformation, &info)
            .map_err(|e| format!("its limits: {e}"))?;
        if let Some(cpu) = limits.cpu {
            // A share of all the CPUs of the machine, in hundredths of a percent.
            let all = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
            if u64::from(cpu) < all {
                let rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                    ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                        | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                    Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                        CpuRate: (u64::from(cpu.max(1)) * 10_000 / all).max(1) as u32,
                    },
                };
                made.set(JobObjectCpuRateControlInformation, &rate)
                    .map_err(|e| format!("its CPUs: {e}"))?;
            }
        }
        Ok((Groups::Job(Arc::new(made)), "a Job Object"))
    }

    pub(super) fn apply(
        _: &mut Command,
        _: Option<&Groups>,
        _: Option<Isolation>,
        _: Option<&std::fs::File>,
    ) {
    }

    pub(super) fn network() -> Result<Isolation, String> {
        Container::new(&format!("runix-probe-{}", std::process::id()), None)
            .map(|_| Isolation::AppContainer)
    }

    /// The name of the Job Object of a sandbox, in the namespace of the session.
    fn job_name(name: &str) -> String {
        format!("Local\\{name}")
    }

    /// `text` for Windows: UTF-16, ended by a zero.
    fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt as _;
        text.as_ref().encode_wide().chain([0]).collect()
    }

    /// What `FAILED` is to an `HRESULT`: the error it says.
    fn hresult(what: &str, code: i32) -> String {
        format!(
            "{what}: {} (0x{:08x})",
            std::io::Error::from_raw_os_error(code & 0xffff),
            code as u32
        )
    }

    /// `ERROR_ALREADY_EXISTS` as an `HRESULT`.
    const ALREADY_EXISTS: i32 = 0x8007_00b7_u32 as i32;

    /// An AppContainer of a job: no capability, so no network; what it may read and
    /// write is what [`Container::allow`] gives it, with what Windows gives every
    /// application. Its profile is removed when dropped, with its temporary folder.
    pub struct Container {
        name: String,
        sid: PSID,
        temp: PathBuf,
        /// Its workspace, by its long name.
        workspace: Option<PathBuf>,
    }

    // Its SID is only read, through the calls of Windows, from any thread.
    unsafe impl Send for Container {}
    unsafe impl Sync for Container {}

    impl std::fmt::Debug for Container {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "Container({})", self.name)
        }
    }

    impl Container {
        /// Its profile (made again if one of this name is left), its temporary folder,
        /// and `workspace` given to it.
        pub(super) fn new(name: &str, workspace: Option<&Path>) -> Result<Container, String> {
            // Where it is not an administrator, `NUL` stays closed to the job.
            static NUL: std::sync::Once = std::sync::Once::new();
            NUL.call_once(|| drop(open_nul()));
            let wide_name = wide(name);
            let mut sid: PSID = std::ptr::null_mut();
            let mut made = unsafe {
                CreateAppContainerProfile(
                    wide_name.as_ptr(),
                    wide_name.as_ptr(),
                    wide("A job of RUNIX").as_ptr(),
                    std::ptr::null(),
                    0,
                    &mut sid,
                )
            };
            if made == ALREADY_EXISTS {
                unsafe { DeleteAppContainerProfile(wide_name.as_ptr()) };
                made = unsafe {
                    CreateAppContainerProfile(
                        wide_name.as_ptr(),
                        wide_name.as_ptr(),
                        wide("A job of RUNIX").as_ptr(),
                        std::ptr::null(),
                        0,
                        &mut sid,
                    )
                };
            }
            if made < 0 {
                return Err(hresult("no AppContainer", made));
            }
            let mut container = Container {
                name: name.to_owned(),
                sid,
                temp: PathBuf::new(),
                workspace: workspace.and_then(long),
            };
            // Its own temporary folder, where Windows sends it whatever `TEMP` says.
            container.temp = container.folder()?.join("Temp");
            std::fs::create_dir_all(&container.temp)
                .map_err(|e| format!("its temporary folder: {e}"))?;
            container.allow(&container.temp)?;
            if let Some(workspace) = workspace {
                container.allow(workspace)?;
            }
            Ok(container)
        }

        pub(super) fn name(&self) -> &str {
            &self.name
        }

        /// The folder of its profile (`…\Packages\NAME\AC`), removed with it.
        fn folder(&self) -> Result<PathBuf, String> {
            use std::os::windows::ffi::OsStringExt as _;
            let owned = |text: *mut u16| {
                let mut length = 0;
                while unsafe { *text.add(length) } != 0 {
                    length += 1;
                }
                std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(text, length) })
            };
            unsafe {
                let mut sid: *mut u16 = std::ptr::null_mut();
                if ConvertSidToStringSidW(self.sid, &mut sid) == 0 {
                    return Err(format!("its SID: {}", std::io::Error::last_os_error()));
                }
                let mut path: *mut u16 = std::ptr::null_mut();
                let got = GetAppContainerFolderPath(sid, &mut path);
                LocalFree(sid.cast());
                if got < 0 {
                    return Err(hresult("its folder", got));
                }
                let folder = PathBuf::from(owned(path));
                CoTaskMemFree(path.cast());
                Ok(folder)
            }
        }

        pub(super) fn temp(&self) -> &Path {
            &self.temp
        }

        /// A port open on its loopback, that only what runs in it reaches, held by this
        /// process. This program, a copy of it in its temporary folder, is run in it to
        /// open that port (Windows lets an AppContainer reach the ports opened in it, and
        /// no other), then its handle is taken and the program ends, before any command of
        /// the job.
        pub(super) fn listener(
            &self,
            launcher: Option<&(PathBuf, Vec<String>)>,
        ) -> Result<TcpListener, String> {
            let (program, args) = match launcher {
                Some((program, args)) => (program.clone(), args.clone()),
                None if super::LAUNCHER.load(Ordering::Relaxed) => (
                    std::env::current_exe().map_err(|e| format!("its launcher: {e}"))?,
                    Vec::new(),
                ),
                None => return Err("no launcher to open the port of its proxy".into()),
            };
            let copy = self.temp.join("runix-listen.exe");
            std::fs::copy(&program, &copy).map_err(|e| format!("its launcher: {e}"))?;
            let taken = self.take_listener(&program, &args, &copy);
            // Its image may be held for an instant after its end.
            for _ in 0..50 {
                if std::fs::remove_file(&copy).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            taken
        }

        fn take_listener(
            &self,
            program: &Path,
            args: &[String],
            copy: &Path,
        ) -> Result<TcpListener, String> {
            use std::io::{BufRead as _, BufReader, Read as _};
            use std::os::windows::process::CommandExt as _;
            use std::process::{Command, Stdio};
            let line: Vec<String> = std::iter::once(copy.display().to_string())
                .chain(args.iter().cloned())
                .map(|a| quote(&a))
                .collect();
            let mut child = Command::new(program)
                .args(args)
                .env(
                    super::LAUNCH,
                    format!("{}\u{1f}\u{1f}{}", self.name, line.join(" ")),
                )
                .env(super::LISTEN, "1")
                .env_remove("RUNIX_WORKSPACE")
                .current_dir(&self.temp)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("its launcher: {e}"))?;
            // Stopped with what it started, however this ends.
            let held = together(&child);
            let (say, said) = std::sync::mpsc::channel();
            if let Some(out) = child.stdout.take() {
                std::thread::spawn(move || {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        if let Some((_, open)) = line.split_once(OPEN) {
                            let _ = say.send(open.to_owned());
                        }
                    }
                });
            }
            // Nothing said once its output is closed: it ended without a port.
            let taken = said
                .recv_timeout(Duration::from_secs(30))
                .map_err(|_| "no port opened in its AppContainer".to_owned())
                .and_then(|open| take(&open));
            // It ends when its input does.
            drop(child.stdin.take());
            if taken.is_err() {
                let _ = child.kill();
                drop(held);
            }
            let mut why = String::new();
            if let Some(mut errors) = child.stderr.take() {
                let _ = errors.read_to_string(&mut why);
            }
            let _ = child.wait();
            taken.map_err(|e| match why.trim().lines().last() {
                Some(why) => format!("{e} ({why})"),
                None => e,
            })
        }

        /// Gives it `path`: a folder to read and write with all it holds (and will
        /// hold), or a file to read, write and run.
        pub(super) fn allow(&self, path: &Path) -> Result<(), String> {
            let inheritance = if path.is_dir() {
                SUB_CONTAINERS_AND_OBJECTS_INHERIT
            } else {
                NO_INHERITANCE
            };
            let name = wide(path);
            let fail = |what: &str, code: u32| {
                format!(
                    "{}: {what}: {}",
                    path.display(),
                    std::io::Error::from_raw_os_error(code as i32)
                )
            };
            let mut old: *mut ACL = std::ptr::null_mut();
            let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let got = unsafe {
                GetNamedSecurityInfoW(
                    name.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut old,
                    std::ptr::null_mut(),
                    &mut descriptor,
                )
            };
            if got != 0 {
                return Err(fail("its access", got));
            }
            let access = EXPLICIT_ACCESS_W {
                grfAccessPermissions: GENERIC_ALL,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: inheritance,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: self.sid.cast(),
                },
            };
            let mut new: *mut ACL = std::ptr::null_mut();
            let merged = unsafe { SetEntriesInAclW(1, &access, old, &mut new) };
            let set = if merged == 0 {
                unsafe {
                    SetNamedSecurityInfoW(
                        name.as_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        new,
                        std::ptr::null(),
                    )
                }
            } else {
                merged
            };
            unsafe {
                if !new.is_null() {
                    LocalFree(new.cast());
                }
                LocalFree(descriptor);
            }
            if set != 0 {
                return Err(fail("given to its AppContainer", set));
            }
            Ok(())
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            // The drives of its workspace a launcher stopped short left behind.
            if let Some(workspace) = &self.workspace {
                Drive::forget(workspace);
            }
            let _ = std::fs::remove_dir_all(&self.temp);
            unsafe {
                DeleteAppContainerProfile(wide(&self.name).as_ptr());
                FreeSid(self.sid);
            }
        }
    }

    /// Lets the AppContainers of this machine read and write `NUL`, until it restarts:
    /// Windows Server 2025 closes it to them, and most tools open it for the programs they start
    /// (git, cargo, npm: "Access is denied"). What is written there goes nowhere. Only an
    /// administrator may.
    fn open_nul() -> std::io::Result<()> {
        let ok = |code: u32| match code {
            0 => Ok(()),
            code => Err(std::io::Error::from_raw_os_error(code as i32)),
        };
        // All of them: what is given to one would be left there after it.
        let mut every = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
        let mut size = SECURITY_MAX_SID_SIZE;
        unsafe {
            if CreateWellKnownSid(
                WinBuiltinAnyPackageSid,
                std::ptr::null_mut(),
                every.as_mut_ptr().cast(),
                &mut size,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let nul = CreateFileW(
                wide(r"\\.\NUL").as_ptr(),
                READ_CONTROL | WRITE_DAC,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if nul == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let mut old: *mut ACL = std::ptr::null_mut();
            let mut new: *mut ACL = std::ptr::null_mut();
            let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let access = EXPLICIT_ACCESS_W {
                grfAccessPermissions: FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: NO_INHERITANCE,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: every.as_mut_ptr().cast(),
                },
            };
            let done = ok(GetSecurityInfo(
                nul,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut old,
                std::ptr::null_mut(),
                &mut descriptor,
            ))
            .and_then(|()| {
                // No list at all: open to everything already, and one made here would
                // close it to everything else.
                if old.is_null() {
                    return Ok(());
                }
                ok(SetEntriesInAclW(1, &access, old, &mut new))?;
                ok(SetSecurityInfo(
                    nul,
                    SE_KERNEL_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    new,
                    std::ptr::null(),
                ))
            });
            if !new.is_null() {
                LocalFree(new.cast());
            }
            if !descriptor.is_null() {
                LocalFree(descriptor);
            }
            CloseHandle(nul);
            done
        }
    }

    /// `path` by its long name, without `\\?\`.
    fn long(path: &Path) -> Option<PathBuf> {
        let full = std::fs::canonicalize(path).ok()?;
        let text = full.display().to_string();
        Some(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text)))
    }

    /// A drive letter that names a folder, for the user, until dropped.
    struct Drive {
        name: Vec<u16>,
        target: Vec<u16>,
        letter: char,
    }

    /// What `QueryDosDeviceW` says of a drive: its target, if it is defined.
    fn target_of(name: &[u16]) -> Option<String> {
        let mut buffer = vec![0u16; 4096];
        let length =
            unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 {
            return None;
        }
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buffer[..end]))
    }

    impl Drive {
        /// The last free letter, from `Z:`, made to name `folder`; none when all are
        /// taken. One launcher at a time chooses (a mutex of the session).
        fn map(folder: &Path) -> Option<Drive> {
            unsafe {
                let lock = CreateMutexW(
                    std::ptr::null(),
                    0,
                    wide("Local\\runix-sandbox-drives").as_ptr(),
                );
                if lock.is_null() {
                    return None;
                }
                WaitForSingleObject(lock, 10_000);
                let target = wide(folder);
                let mut made = None;
                for letter in ('D'..='Z').rev() {
                    let name = wide(format!("{letter}:"));
                    if target_of(&name).is_some() {
                        continue;
                    }
                    if DefineDosDeviceW(DDD_NO_BROADCAST_SYSTEM, name.as_ptr(), target.as_ptr())
                        != 0
                    {
                        made = Some(Drive {
                            name,
                            target,
                            letter,
                        });
                    }
                    break;
                }
                ReleaseMutex(lock);
                CloseHandle(lock);
                made
            }
        }

        fn root(&self) -> PathBuf {
            PathBuf::from(format!("{}:\\", self.letter))
        }

        /// Removes the drives that name `workspace` or a folder in it.
        fn forget(workspace: &Path) {
            let workspace = workspace.display().to_string().to_lowercase();
            for letter in 'D'..='Z' {
                let name = wide(format!("{letter}:"));
                let Some(target) = target_of(&name) else {
                    continue;
                };
                let folder = target.strip_prefix(r"\??\").unwrap_or(&target);
                if folder.to_lowercase().starts_with(&workspace) {
                    unsafe {
                        DefineDosDeviceW(
                            DDD_REMOVE_DEFINITION
                                | DDD_EXACT_MATCH_ON_REMOVE
                                | DDD_NO_BROADCAST_SYSTEM,
                            name.as_ptr(),
                            wide(folder).as_ptr(),
                        );
                    }
                }
            }
        }
    }

    impl Drop for Drive {
        fn drop(&mut self) {
            unsafe {
                DefineDosDeviceW(
                    DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE | DDD_NO_BROADCAST_SYSTEM,
                    self.name.as_ptr(),
                    self.target.as_ptr(),
                );
            }
        }
    }

    /// The program a command names, found in the `PATH` as `CreateProcess` would not
    /// (never in the workspace): its whole path, or the name as it is.
    pub(super) fn resolve(program: &str) -> String {
        let path = Path::new(program);
        if path.components().count() > 1 {
            return program.to_owned();
        }
        let file = if path.extension().is_some() {
            program.to_owned()
        } else {
            format!("{program}.exe")
        };
        std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(&file))
                    .find(|p| p.is_file())
            })
            .map_or_else(|| program.to_owned(), |p| p.display().to_string())
    }

    /// An argument in a command line of Windows, as the programs read it back
    /// (`CommandLineToArgvW`): quoted when it must be, its backslashes doubled before a
    /// quote.
    pub(super) fn quote(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
            return arg.to_owned();
        }
        let mut quoted = String::from('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                    quoted.push('"');
                    backslashes = 0;
                }
                _ => {
                    quoted.extend(std::iter::repeat_n('\\', backslashes));
                    quoted.push(c);
                    backslashes = 0;
                }
            }
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
        quoted.push('"');
        quoted
    }

    /// What a port open in an AppContainer is told with: the process, its handle, the port.
    const OPEN: &str = "RUNIX-SANDBOX-OPEN ";

    /// Without a console of its own.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// In an AppContainer: opens a port on the loopback, says it, and holds it until its
    /// input is closed, when the agent has taken it.
    pub(super) fn listen() -> i32 {
        use std::io::{Read as _, Write as _};
        use std::os::windows::io::AsRawSocket as _;
        let listener = match TcpListener::bind(("127.0.0.1", 0)) {
            Ok(listener) => listener,
            Err(e) => {
                eprintln!("runix: sandbox: no port in the AppContainer: {e}");
                return 126;
            }
        };
        let port = listener.local_addr().map_or(0, |a| a.port());
        println!(
            "{OPEN}{} {} {port}",
            std::process::id(),
            listener.as_raw_socket()
        );
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        0
    }

    /// Takes the port another process says it opened ([`OPEN`]).
    fn take(open: &str) -> Result<TcpListener, String> {
        use std::os::windows::io::{FromRawSocket as _, RawSocket};
        let last = || std::io::Error::last_os_error();
        let mut words = open.split_whitespace();
        let mut next = || words.next().and_then(|w| w.parse::<u64>().ok());
        let (Some(pid), Some(handle), Some(port)) = (next(), next(), next()) else {
            return Err(format!("a port it cannot read ({open})"));
        };
        // Windows Sockets started in this process, which the standard library does at its
        // first socket.
        let _ = TcpListener::bind(("127.0.0.1", 0));
        let listener = unsafe {
            let process = OpenProcess(PROCESS_DUP_HANDLE, 0, pid as u32);
            if process.is_null() {
                return Err(format!("the port of its proxy: {}", last()));
            }
            let mut mine: HANDLE = std::ptr::null_mut();
            let taken = DuplicateHandle(
                process,
                handle as usize as HANDLE,
                GetCurrentProcess(),
                &mut mine,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            );
            let error = last();
            CloseHandle(process);
            if taken == 0 {
                return Err(format!("the port of its proxy: {error}"));
            }
            TcpListener::from_raw_socket(mine as usize as RawSocket)
        };
        match listener.local_addr() {
            Ok(a) if u64::from(a.port()) == port => Ok(listener),
            Ok(a) => Err(format!("the port of its proxy: {a} instead of {port}")),
            Err(e) => Err(format!("the port of its proxy: {e}")),
        }
    }

    /// The launcher: joins the Job Object of the sandbox, then starts the command in its
    /// AppContainer, with the same standard streams, and waits for it. Its exit code, or
    /// 126 when it could not be started (said on the error stream).
    pub(super) fn launch(spec: &str) -> i32 {
        // What it starts must not launch again.
        unsafe { std::env::remove_var(super::LAUNCH) };
        let mut parts = spec.splitn(3, '\u{1f}');
        let (Some(name), Some(job), Some(line)) = (parts.next(), parts.next(), parts.next()) else {
            eprintln!("runix: sandbox: a launch it cannot read");
            return 126;
        };
        match start(name, job, line) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("runix: sandbox: {e}");
                126
            }
        }
    }

    fn start(name: &str, job: &str, line: &str) -> Result<i32, String> {
        let last = || std::io::Error::last_os_error();
        unsafe {
            // In the Job Object first: what it starts is in it from its start.
            if !job.is_empty() {
                let handle =
                    OpenJobObjectW(JOB_OBJECT_ASSIGN_PROCESS, 0, wide(job_name(job)).as_ptr());
                if handle.is_null() {
                    return Err(format!("its Job Object: {}", last()));
                }
                let joined = AssignProcessToJobObject(handle, GetCurrentProcess());
                CloseHandle(handle);
                if joined == 0 {
                    return Err(format!("its Job Object: {}", last()));
                }
            }
            let mut sid: PSID = std::ptr::null_mut();
            let derived = DeriveAppContainerSidFromAppContainerName(wide(name).as_ptr(), &mut sid);
            if derived < 0 {
                return Err(hresult("its AppContainer", derived));
            }
            let capabilities = SECURITY_CAPABILITIES {
                AppContainerSid: sid,
                Capabilities: std::ptr::null_mut(),
                CapabilityCount: 0,
                Reserved: 0,
            };
            let mut size = 0usize;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            let mut list = vec![0u8; size];
            let attributes: LPPROC_THREAD_ATTRIBUTE_LIST = list.as_mut_ptr().cast();
            if InitializeProcThreadAttributeList(attributes, 1, 0, &mut size) == 0 {
                FreeSid(sid);
                return Err(format!("its attributes: {}", last()));
            }
            let updated = UpdateProcThreadAttribute(
                attributes,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&raw const capabilities).cast(),
                size_of::<SECURITY_CAPABILITIES>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            let mut info = STARTUPINFOEXW::default();
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.lpAttributeList = attributes;
            for (stream, slot) in [
                (STD_INPUT_HANDLE, &mut info.StartupInfo.hStdInput),
                (STD_OUTPUT_HANDLE, &mut info.StartupInfo.hStdOutput),
                (STD_ERROR_HANDLE, &mut info.StartupInfo.hStdError),
            ] {
                let handle = GetStdHandle(stream);
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                *slot = handle;
            }
            let mut command = wide(line);
            // Its workspace as the root of a drive of its own, for the time of the command:
            // PowerShell reads back the folders above where it starts, which are closed to
            // it (else it starts at `C:\`).
            let here = std::env::current_dir().ok().and_then(|dir| long(&dir));
            let workspace = std::env::var_os("RUNIX_WORKSPACE")
                .and_then(|dir| long(Path::new(&dir)))
                .filter(|dir| here.as_ref().is_some_and(|h| h.starts_with(dir)));
            let top = workspace.clone().or_else(|| here.clone());
            let drive = top.as_ref().and_then(|top| Drive::map(top));
            let folder = match (&drive, &top, &here) {
                (Some(drive), Some(top), Some(here)) => {
                    if workspace.is_some() {
                        std::env::set_var("RUNIX_WORKSPACE", drive.root());
                        // The file it gives variables to the next steps in, there too.
                        if let Some(file) = std::env::var_os("RUNIX_ENV")
                            && let Some(name) = Path::new(&file).file_name()
                        {
                            std::env::set_var("RUNIX_ENV", drive.root().join(name));
                        }
                    }
                    Some(
                        drive
                            .root()
                            .join(here.strip_prefix(top).unwrap_or(Path::new(""))),
                    )
                }
                _ => here,
            }
            .map(|dir| wide(&dir));
            let mut process = PROCESS_INFORMATION::default();
            let created = updated != 0
                && CreateProcessW(
                    std::ptr::null(),
                    command.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    EXTENDED_STARTUPINFO_PRESENT,
                    std::ptr::null(),
                    folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
                    &info.StartupInfo,
                    &mut process,
                ) != 0;
            let error = last();
            DeleteProcThreadAttributeList(attributes);
            FreeSid(sid);
            if !created {
                return Err(format!("{line}: {error}"));
            }
            CloseHandle(process.hThread);
            WaitForSingleObject(process.hProcess, INFINITE);
            let mut code = 1u32;
            GetExitCodeProcess(process.hProcess, &mut code);
            CloseHandle(process.hProcess);
            Ok(code as i32)
        }
    }

    /// A Job Object of its own for a program just started: it stops with it.
    pub(super) fn together(child: &std::process::Child) -> Result<JobObject, String> {
        use std::os::windows::io::AsRawHandle as _;
        let made = JobObject::new(None)?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        made.set(JobObjectExtendedLimitInformation, &info)?;
        if unsafe { AssignProcessToJobObject(made.job, child.as_raw_handle()) } == 0 {
            return Err(format!(
                "its Job Object: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(made)
    }

    /// The owner: the administrators; the access: theirs and that of the system, whole, for
    /// what is in it too, and nothing of the folder above.
    const THEIRS: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

    pub(super) fn make_theirs(path: &Path) -> std::io::Result<()> {
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let read = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(THEIRS).as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if read == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let access = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let made = match unsafe { CreateDirectoryW(wide(path).as_ptr(), &access) } {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        };
        unsafe { LocalFree(descriptor) };
        made
    }

    pub(super) fn is_theirs(path: &Path) -> std::io::Result<bool> {
        let mut owner: PSID = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let got = unsafe {
            GetNamedSecurityInfoW(
                wide(path).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        if got != 0 {
            return Err(std::io::Error::from_raw_os_error(got as i32));
        }
        let theirs = [WinBuiltinAdministratorsSid, WinLocalSystemSid]
            .into_iter()
            .any(|of| unsafe { IsWellKnownSid(owner, of) } != 0);
        unsafe { LocalFree(descriptor) };
        Ok(theirs)
    }

    /// A command of the job started: into its Job Object.
    pub(super) fn join(groups: &Groups, pid: u32) {
        let Some(job) = job(groups) else { return };
        unsafe {
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if !process.is_null() {
                AssignProcessToJobObject(job.job, process);
                CloseHandle(process);
            }
        }
    }

    pub(super) fn oom_kills(groups: &Groups) -> u64 {
        job(groups).map_or(0, |job| {
            job.read_port();
            job.memory.load(Ordering::SeqCst)
        })
    }

    pub(super) fn refused_processes(groups: &Groups) -> u64 {
        job(groups).map_or(0, |job| {
            job.read_port();
            job.processes.load(Ordering::SeqCst)
        })
    }

    pub(super) fn running(groups: &Groups) -> bool {
        job(groups).is_some_and(|job| job.active() > 0)
    }

    pub(super) fn stop_all(groups: &Groups) -> usize {
        let Some(job) = job(groups) else { return 0 };
        let active = job.active();
        if active > 0 {
            unsafe { TerminateJobObject(job.job, 1) };
        }
        active as usize
    }

    pub(super) fn remove(_: &Groups) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_memory_of_a_process_is_read() {
        let me = i32::try_from(std::process::id()).unwrap();
        assert!(own_memory(me).is_some_and(|m| m > 100_000), "nothing read");
    }

    /// It was there when they were listed, and ended before its memory was read: it holds
    /// nothing, whether its parent has collected it or not.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_process_that_has_just_ended_holds_no_memory() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let listed = Member {
            pid: i32::try_from(child.id()).unwrap(),
            group: 0,
            resident: 40_000_000,
            cpu: 0.0,
        };
        assert!(own(&[listed]) > 0, "it runs");
        child.kill().unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while own(&[listed]) > 0 {
            assert!(
                std::time::Instant::now() < until,
                "{} bytes",
                own(&[listed])
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        child.wait().unwrap();
        assert_eq!(own(&[listed]), 0);
    }

    /// A process that takes 40 MB and forks eight that share them all: 360 MB of resident
    /// memory, some 40 MB used.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_processes_share_is_held_against_them_once() {
        use std::os::unix::process::CommandExt;
        let job = |limit: u64| {
            let mut child = Command::new("bash")
                .args([
                    "-c",
                    "printf -v a '%*s' 40000000 ''; for i in 1 2 3 4 5 6 7 8; do (read -t 3 < <(exec sleep 9)) & done; wait",
                ])
                .process_group(0)
                .spawn()
                .unwrap();
            let group = i32::try_from(child.id()).unwrap();
            let watch = Watch::start(
                Arc::new(Mutex::new(vec![group])),
                Some(limit),
                None,
                PROCESSES,
            );
            let mut most = 0;
            let ended = loop {
                most = most.max(members(&[group]).iter().map(|m| m.resident).sum());
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            stop_process_groups(&[group]);
            (ended.success(), watch.memory.load(Ordering::SeqCst), most)
        };
        let (_, kills, most) = job(150_000_000);
        assert!(
            most > 250_000_000,
            "they were never all there: {most} bytes"
        );
        assert_eq!(kills, 0, "stopped for what they share");
        let (passed, kills, _) = job(20_000_000);
        assert!(!passed && kills > 0, "not held to 20 MB");
    }

    #[test]
    fn sizes_and_reports() {
        assert_eq!(size(64 * 1024 * 1024), "64 MB");
        assert_eq!(size(8 * 1024 * 1024 * 1024), "8 GB");
        assert_eq!(size(512), "512 bytes");
        let sandbox = Sandbox {
            limits: Limits::default(),
            groups: None,
            network: None,
            namespace: None,
            egress: None,
            enforced: vec!["memory 64 MB, 1024 processes (cgroup v1)".into()],
            missing: vec!["no network: this agent may make no network namespace".into()],
            seen_oom: 0,
            seen_crowd: 0,
            tracked: Arc::new(Mutex::new(Vec::new())),
            watch: None,
            seen_full: 0,
            disk: None,
            syscalls: false,
            #[cfg(windows)]
            container: None,
            launcher: None,
            name: "test".into(),
            apart: None,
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
