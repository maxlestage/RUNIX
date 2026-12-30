//! What an agent that was stopped without warning (killed, its machine cut) left on its
//! machine, cleaned by the next one that starts there: the processes of its jobs, still
//! running; their containers and those of their services; their folders.
//!
//! A name or a process number proves nothing: numbers are given again, an agent in a
//! container counts its own, and anybody may name a folder `runix-2026-12-02`. So each
//! process that runs jobs writes a marker while a job runs ([`Left::mark`]), removed
//! when the job ends, which says who runs it ([`Owner`]) and what it has here, and holds
//! a lock on it: the kernel lets it go with the process, wherever its number is counted.
//! Only a marker whose owner is gone is acted upon, and only what it lists: what a job
//! that ended left behind, on purpose or not, and the folders kept to be looked at
//! (`--keep`) have none. The containers, their volumes and the networks bear their owner as a label
//! instead: the daemon of Docker may be shared with other machines, which see no marker
//! of this one.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What was cleaned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Processes of jobs stopped.
    pub processes: usize,
    /// Containers (of jobs, of their services), volumes and networks removed.
    pub containers: usize,
    /// Folders and files removed.
    pub folders: usize,
}

impl Swept {
    pub fn nothing(&self) -> bool {
        *self == Swept::default()
    }
}

/// The variable that tells the processes of an attempt of a job from any other.
pub const ATTEMPT: &str = "RUNIX_ATTEMPT";

/// The file, in the folder [`Left::work`], that says which attempt it is of.
pub const OWN: &str = ".runix-attempt";

/// What something that runs has on this machine, to clean if its process is killed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Left {
    /// The [`ATTEMPT`] of its processes, which are found by it.
    #[serde(default)]
    pub attempt: Option<String>,
    /// The names, in the temporary folder, of its working folders: they stay when the
    /// next agent keeps folders (`--keep`).
    #[serde(default)]
    pub folders: Vec<String>,
    /// The names there of what is of no use to anybody: an SSH key, empty folders.
    #[serde(default)]
    pub temporary: Vec<String>,
    /// The folder of the job in the working folder of its agent, wherever that is: its
    /// source, its logs. Removed if it holds a file [`OWN`] that names the same attempt:
    /// a path means something else in another container, or later. It stays with `--keep`.
    #[serde(default)]
    pub work: Option<PathBuf>,
    /// How the names of its containers begin, for who reads the marker (they are found
    /// by their label).
    #[serde(default)]
    pub containers: Option<String>,
}

/// A marker on the disk, removed when dropped: what it was for has ended.
#[derive(Debug)]
pub struct Marker {
    path: PathBuf,
    /// Locked for as long as this process lives. Closed after the file is removed: who
    /// gets the lock then finds that it has no name any more.
    _held: std::fs::File,
}

impl Drop for Marker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
pub(crate) use here::labels;
#[cfg(unix)]
pub(crate) use here::listed;
#[cfg(unix)]
pub use here::sweep;
#[cfg(unix)]
pub use here::tag;

#[cfg(unix)]
impl Left {
    /// Says on the disk that this is there, before it is. None when the marker cannot be
    /// written, or this process cannot be told from another: nothing will be cleaned
    /// then, which is the safe side.
    pub fn mark(&self) -> Option<Marker> {
        here::mark(&std::env::temp_dir(), here::me()?, self)
    }
}

/// On Windows, the Job Object of a job stops its processes with its agent, whatever
/// stops it: nothing is left to find.
#[cfg(not(unix))]
impl Left {
    pub fn mark(&self) -> Option<Marker> {
        None
    }
}

#[cfg(not(unix))]
pub fn sweep(_keep: bool) -> Swept {
    Swept::default()
}

#[cfg(not(unix))]
pub(crate) fn listed(_: &str) -> bool {
    false
}

#[cfg(not(unix))]
pub(crate) fn labels() -> Vec<String> {
    Vec::new()
}

#[cfg(not(unix))]
pub fn tag() -> String {
    String::new()
}

#[cfg(unix)]
mod here {
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::Path;
    use std::process::Stdio;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use serde::{Deserialize, Serialize};

    use super::{Left, Marker, OWN, Swept};

    /// The label of what Docker holds for a job: the [`Owner`] that runs it.
    const LABEL: &str = "runix.owner";

    /// A process, told from any other one of the same number: later on this machine, in
    /// another container of it, on another machine.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct Owner {
        /// The machine (or the container): its `machine-id` and its name, hashed.
        machine: String,
        /// The boot of its kernel.
        boot: String,
        /// The namespace its number is counted in.
        namespace: String,
        pid: u32,
        /// When it started, as the kernel says it.
        start: String,
    }

    impl std::fmt::Display for Owner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let Owner {
                machine,
                boot,
                namespace,
                pid,
                start,
            } = self;
            write!(f, "{machine}/{boot}/{namespace}/{pid}/{start}")
        }
    }

    impl Owner {
        /// What [`Owner`] writes, read again.
        fn read(text: &str) -> Option<Owner> {
            let parts: Vec<&str> = text.trim().split('/').collect();
            let [machine, boot, namespace, pid, start] = parts.as_slice() else {
                return None;
            };
            if parts.iter().any(|p| p.is_empty()) {
                return None;
            }
            Some(Owner {
                machine: (*machine).to_owned(),
                boot: (*boot).to_owned(),
                namespace: (*namespace).to_owned(),
                pid: pid.parse().ok()?,
                start: (*start).to_owned(),
            })
        }

        /// Whether this process has ended, as far as `me` can tell. Its machine started
        /// again since: yes. Of another machine, or counted in another namespace of this
        /// one: nothing here says so, and it is left alone.
        fn gone(&self, me: &Owner) -> bool {
            self.machine == me.machine
                && (self.boot != me.boot
                    || (self.namespace == me.namespace && !runs(self.pid, &self.start)))
        }
    }

    /// Whether the process `pid` that started at `start` still runs.
    fn runs(pid: u32, start: &str) -> bool {
        let Ok(number) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: the signal 0 only asks whether the process is there.
        let there = unsafe { libc::kill(number, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        // There, but not to be read (another user's, on a machine that hides them): it
        // may be that one.
        there && started(pid).is_none_or(|s| s == start)
    }

    /// When a process started, in clock ticks since the boot; `ended` for one that ended
    /// and that nobody has waited for yet.
    #[cfg(target_os = "linux")]
    fn started(pid: u32) -> Option<String> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Its name, in parentheses, may hold anything: what follows the last one.
        let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        if matches!(fields.first(), Some(&("Z" | "X"))) {
            return Some("ended".into());
        }
        // The 22nd field, the first here being the 3rd.
        fields.get(19).map(|s| (*s).to_owned())
    }

    #[cfg(not(target_os = "linux"))]
    fn started(pid: u32) -> Option<String> {
        said("ps", &["-o", "lstart=", "-p", &pid.to_string()])
    }

    /// What a command of the system says, on one line without spaces.
    #[cfg(not(target_os = "linux"))]
    fn said(program: &str, args: &[&str]) -> Option<String> {
        let out = std::process::Command::new(program)
            .args(args)
            // The same date, whoever asks.
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-");
        (out.status.success() && !text.is_empty()).then_some(text)
    }

    /// The boot of this machine, and the namespace this process is counted in.
    #[cfg(target_os = "linux")]
    fn boot() -> Option<(String, String)> {
        // A /proc of another namespace would answer for other processes.
        let myself = fs::read_link("/proc/self").ok()?;
        if myself.to_str()? != std::process::id().to_string() {
            return None;
        }
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some((boot.trim().to_owned(), namespace(Path::new("/proc/self"))?))
    }

    /// The namespace the process of this folder of /proc is counted in.
    #[cfg(target_os = "linux")]
    fn namespace(process: &Path) -> Option<String> {
        // `pid:[4026531836]`
        let link = fs::read_link(process.join("ns/pid")).ok()?;
        Some(
            link.to_str()?
                .chars()
                .filter(char::is_ascii_digit)
                .collect(),
        )
    }

    #[cfg(not(target_os = "linux"))]
    fn boot() -> Option<(String, String)> {
        // macOS: no namespaces of processes.
        Some((said("sysctl", &["-n", "kern.bootsessionuuid"])?, "0".into()))
    }

    /// The machine this process runs on. Both its identifier and its name: the images of
    /// containers and the copies of a virtual machine often share the first.
    fn machine() -> Option<String> {
        let id = fs::read_to_string("/etc/machine-id").unwrap_or_default();
        let mut name = [0u8; 256];
        // SAFETY: the buffer is valid for its length, less the final zero kept.
        if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) } != 0 {
            return None;
        }
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        if name.is_empty() {
            return None;
        }
        let both = [id.trim().as_bytes(), b"\n", name].concat();
        // Hashed: a machine-id is not to be shown to others (machine-id(5)).
        Some(runix_cache::sha256(&both)[..16].to_owned())
    }

    /// This process. None where the system does not tell it from another one: it then
    /// marks nothing and cleans nothing.
    pub(super) fn me() -> Option<&'static Owner> {
        static ME: OnceLock<Option<Owner>> = OnceLock::new();
        ME.get_or_init(|| {
            let (boot, namespace) = boot()?;
            let pid = std::process::id();
            // As it will be read again: a part missing, or one with a separator in it,
            // is no identity.
            Owner::read(
                &Owner {
                    machine: machine()?,
                    boot,
                    namespace,
                    pid,
                    start: started(pid)?,
                }
                .to_string(),
            )
        })
        .as_ref()
    }

    /// The options of `docker run` and `docker network create` that say whose it is.
    pub(crate) fn labels() -> Vec<String> {
        me().map(|me| vec!["--label".to_owned(), format!("{LABEL}={me}")])
            .unwrap_or_default()
    }

    /// The end of the names this process gives (`-3f2a9c01`): no other process gives
    /// them, whatever its number. A container left under the same number would else
    /// refuse its name to the job given again.
    pub fn tag() -> String {
        me().map(tag_of).unwrap_or_default()
    }

    fn tag_of(owner: &Owner) -> String {
        format!(
            "-{}",
            &runix_cache::sha256(owner.to_string().as_bytes())[..8]
        )
    }

    fn user() -> u32 {
        // SAFETY: geteuid cannot fail.
        unsafe { libc::geteuid() }
    }

    /// The folder of the markers of a user, in the temporary folder: beside what they
    /// are about, and out of the sight of a job kept apart (`--isolate`), which does not
    /// see the temporary folder.
    fn folder(temp: &Path) -> std::path::PathBuf {
        temp.join(format!("runix-jobs-{}", user()))
    }

    /// Whether `path` is a folder of this user, and not a link to one.
    fn mine(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.uid() == user())
    }

    /// A marker as it is written.
    #[derive(Serialize, Deserialize)]
    struct Marked {
        owner: String,
        /// Whether its owner holds a lock on it: not where the disk has none (some
        /// shared ones).
        #[serde(default)]
        locked: bool,
        #[serde(flatten)]
        left: Left,
    }

    pub(super) fn mark(temp: &Path, owner: &Owner, left: &Left) -> Option<Marker> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = folder(temp);
        let _ = DirBuilder::new().mode(0o700).create(&dir);
        // Somebody else's, made there before: not to be trusted.
        if !mine(&dir) {
            return None;
        }
        let path = dir.join(format!(
            "{}-{}{}.json",
            owner.pid,
            NEXT.fetch_add(1, Ordering::Relaxed),
            tag_of(owner)
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .ok()?;
        // Before it is written: nobody tries the lock of one that does not say it is
        // locked.
        let locked = file.try_lock().is_ok();
        // Removed by its drop if it cannot be written whole.
        let marker = Marker { path, _held: file };
        let text = serde_json::to_vec(&Marked {
            owner: owner.to_string(),
            locked,
            left: left.clone(),
        })
        .ok()?;
        (&marker._held).write_all(&text).ok()?;
        Some(marker)
    }

    /// A marker whose owner is gone.
    struct Stale {
        path: std::path::PathBuf,
        /// Its lock, when it was taken: one agent alone cleans what it lists.
        _file: File,
        /// Who wrote it.
        user: u32,
        owner: Owner,
        left: Left,
    }

    /// Whether a marker in the temporary folder lists this folder: something works there,
    /// or it is still to be cleaned.
    pub(crate) fn listed(name: &str) -> bool {
        fs::read_dir(folder(&std::env::temp_dir()))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| marker(&entry.path()))
            .any(|(_, _, marked)| marked.left.folders.iter().any(|f| f == name))
    }

    /// What runs: the number of its process, and the folders it works in.
    type Live = (u32, Vec<String>);

    /// The markers of this user in `temp`: those whose owner is gone, and what the
    /// others say.
    fn markers(temp: &Path, me: &Owner) -> (Vec<Stale>, Vec<Live>) {
        let dir = folder(temp);
        let (mut stale, mut live) = (Vec::new(), Vec::new());
        if !mine(&dir) {
            return (stale, live);
        }
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some((file, user, marked)) = marker(&path) else {
                continue;
            };
            let Some(owner) = Owner::read(&marked.owner) else {
                continue;
            };
            let left = marked.left;
            if owner.gone(me) || (marked.locked && let_go(&file, &owner, me)) {
                stale.push(Stale {
                    path,
                    _file: file,
                    user,
                    owner,
                    left,
                });
            } else {
                live.push((owner.pid, left.folders));
            }
        }
        (stale, live)
    }

    /// Whether the process that locked this marker has ended, wherever it was counted:
    /// the agent of a container started again in place, say, whose folders are here and
    /// whose number means nothing any more. Only under the kernel that held the lock.
    fn let_go(file: &File, owner: &Owner, me: &Owner) -> bool {
        owner.boot == me.boot
            && file.try_lock().is_ok()
            // Removed since it was read: what it was for has ended, and nothing of it is
            // to be cleaned.
            && file.metadata().is_ok_and(|m| m.nlink() > 0)
    }

    /// The marker in a file, with the user it belongs to: this one or root, else it is
    /// nobody's word.
    fn marker(path: &Path) -> Option<(File, u32, Marked)> {
        if path.extension().is_none_or(|x| x != "json") {
            return None;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || (meta.uid() != user() && meta.uid() != 0) {
            return None;
        }
        let mut text = String::new();
        (&file).take(1 << 16).read_to_string(&mut text).ok()?;
        Some((file, meta.uid(), serde_json::from_str(&text).ok()?))
    }

    /// The processes of the jobs of `stale`: those whose [`ATTEMPT`] is the one of one,
    /// of the user that ran it, in the namespace it ran in (the agents of two containers
    /// may clone in folders of the same name). Stopped; how many.
    #[cfg(target_os = "linux")]
    fn processes(stale: &[Stale], me: &Owner) -> usize {
        let variable = format!("{}=", super::ATTEMPT);
        // Those of a boot before ended with it.
        let jobs: Vec<(&[u8], u32, &str)> = stale
            .iter()
            .filter(|s| s.owner.boot == me.boot)
            .filter_map(|s| {
                let attempt = s.left.attempt.as_ref()?.as_bytes();
                (!attempt.is_empty()).then_some((attempt, s.user, &s.owner.namespace[..]))
            })
            .collect();
        if jobs.is_empty() {
            return 0;
        }
        let mut stopped = Vec::new();
        for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == me.pid {
                continue;
            }
            let Ok(environ) = fs::read(entry.path().join("environ")) else {
                continue;
            };
            let Some(attempt) = environ
                .split(|b| *b == 0)
                .find_map(|var| var.strip_prefix(variable.as_bytes()))
            else {
                continue;
            };
            let Some(user) = effective_user(pid) else {
                continue;
            };
            let Some(namespace) = namespace(&entry.path()) else {
                continue;
            };
            if !jobs.contains(&(attempt, user, &namespace)) {
                continue;
            }
            if let Ok(number) = libc::pid_t::try_from(pid) {
                // SAFETY: a signal to a process of a job nobody runs any more.
                if unsafe { libc::kill(number, libc::SIGKILL) } == 0 {
                    stopped.push(pid);
                }
            }
        }
        // Ended, and not only told to: nothing writes in the folders once they are
        // removed. One the kernel holds (a disk that does not answer) is not waited for.
        for _ in 0..200 {
            if stopped
                .iter()
                .all(|&pid| started(pid).is_none_or(|s| s == "ended"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        stopped.len()
    }

    /// The effective user of a process.
    #[cfg(target_os = "linux")]
    fn effective_user(pid: u32) -> Option<u32> {
        fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    #[cfg(not(target_os = "linux"))]
    fn processes(_: &[Stale], _: &Owner) -> usize {
        // No way to read the environment of other processes here: their containers and
        // their folders are cleaned, the processes of a native job are not found.
        0
    }

    /// The containers, the volumes and the networks of Docker whose owner is gone, as far as `me` can
    /// tell or as its marker showed (`gone`). Removed; how many. Nothing when Docker is
    /// not there.
    fn containers(me: &Owner, gone: &[Owner]) -> usize {
        if !crate::process::on_path("docker") {
            return 0;
        }
        let filter = format!("label={LABEL}");
        let mut removed = 0;
        // The networks and the volumes last: removed once nothing uses them.
        for (list, id, remove) in [
            (
                &["ps", "--all", "--no-trunc"][..],
                "ID",
                &["rm", "-f", "-v"][..],
            ),
            (&["network", "ls", "--no-trunc"], "ID", &["network", "rm"]),
            (&["volume", "ls"], "Name", &["volume", "rm"]),
        ] {
            let format = format!("{{{{.{id}}}}} {{{{.Label \"{LABEL}\"}}}}");
            let Ok(listed) = crate::docker::docker()
                .args(list)
                .args(["--filter", &filter, "--format", &format])
                .stderr(Stdio::null())
                .output()
            else {
                return removed;
            };
            for line in String::from_utf8_lossy(&listed.stdout).lines() {
                let Some((id, owner)) = line.split_once(' ') else {
                    continue;
                };
                if !Owner::read(owner).is_some_and(|o| o.gone(me) || gone.contains(&o)) {
                    continue;
                }
                let Ok(out) = crate::docker::docker().args(remove).arg(id).output() else {
                    continue;
                };
                if out.status.success() {
                    removed += 1;
                } else if String::from_utf8_lossy(&out.stderr).contains("already in progress") {
                    // Another agent that starts removes it: it counts it, but nothing
                    // runs here before it is gone.
                    let deadline = Instant::now() + LEAVING;
                    while there(id) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }
        removed
    }

    /// The time left to another agent to remove a container.
    const LEAVING: Duration = Duration::from_secs(10);

    /// Whether Docker still has this container.
    fn there(id: &str) -> bool {
        crate::docker::docker()
            .args(["ps", "--all", "--quiet", "--filter", &format!("id={id}")])
            .output()
            .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
    }

    /// Removes the thing of this name in `temp`, if it is `user`'s; whether it did. A
    /// link is left as it is.
    fn remove(temp: &Path, name: &str, user: u32) -> bool {
        if !name.starts_with("runix-") || name.contains('/') {
            return false;
        }
        let path = temp.join(name);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.uid() != user => false,
            Ok(m) if m.is_dir() => runix_sandbox::remove(&path).is_ok(),
            Ok(m) if m.is_file() => fs::remove_file(&path).is_ok(),
            _ => false,
        }
    }

    /// The folder of the job of a marker, in the working folder of its agent: if it is
    /// still that of this attempt, and of the user that ran it.
    fn own(job: &Stale) -> Option<&Path> {
        let work = job.left.work.as_deref()?;
        let named = fs::read_to_string(work.join(OWN)).ok()?;
        let meta = fs::symlink_metadata(work).ok()?;
        (Some(named.trim()) == job.left.attempt.as_deref()
            && !named.trim().is_empty()
            && meta.is_dir()
            && meta.uid() == job.user)
            .then_some(work)
    }

    /// The scripts of steps in `temp` (`runix-step-PID-N.ps1`), of this user, with the
    /// number of the process that wrote each.
    fn scripts(temp: &Path) -> Vec<(String, u32)> {
        fs::read_dir(temp)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let (pid, rest) = name.strip_prefix("runix-step-")?.split_once('-')?;
                let (number, extension) = rest.split_once('.')?;
                let ours = !number.is_empty()
                    && number.bytes().all(|b| b.is_ascii_digit())
                    && matches!(extension, "ps1" | "cmd");
                let pid = pid.parse().ok().filter(|_| ours)?;
                Some((name, pid))
            })
            .collect()
    }

    /// [`sweep`], in the temporary folder `temp`, without what Docker holds; and the
    /// owners found gone.
    fn sweep_in(temp: &Path, me: &Owner, keep: bool) -> (Swept, Vec<Owner>) {
        // The scripts are not in the markers, and their names only have a number. Listed
        // before the markers: a process that runs a step has its marker by then, so the
        // scripts of a number no live marker has are of the process that is gone.
        let scripts = scripts(temp);
        let (stale, live) = markers(temp, me);
        let mut swept = Swept {
            // The processes first: nothing writes in the folders once they are removed.
            processes: processes(&stale, me),
            ..Swept::default()
        };
        for (name, pid) in scripts {
            if stale.iter().any(|s| s.owner.pid == pid) && !live.iter().any(|(p, _)| *p == pid) {
                swept.folders += usize::from(remove(temp, &name, user()));
            }
        }
        for job in &stale {
            let kept = if keep { &[][..] } else { &job.left.folders[..] };
            let mut left = false;
            // Never where another job works: the name of a folder may serve again.
            let taken = |name: &&String| live.iter().any(|(_, folders)| folders.contains(name));
            let kept = kept.iter().filter(|name| !taken(name));
            for name in kept.chain(&job.left.temporary) {
                swept.folders += usize::from(remove(temp, name, job.user));
                if name.starts_with("runix-apart-") {
                    runix_sandbox::forget(Path::new(name));
                }
                left |= fs::symlink_metadata(temp.join(name)).is_ok_and(|m| m.uid() == job.user);
            }
            if !keep && let Some(work) = own(job) {
                swept.folders += usize::from(runix_sandbox::remove(work).is_ok());
                left |= work.exists();
            }
            // What could not be removed is tried again by the next one.
            if !left {
                let _ = fs::remove_file(&job.path);
            }
        }
        (swept, stale.into_iter().map(|s| s.owner).collect())
    }

    /// Cleans what the agents stopped without warning left on this machine. For an agent
    /// to call as it starts, before it runs anything. With `keep`, the working folders
    /// stay (they were kept to be looked at), for good.
    pub fn sweep(keep: bool) -> Swept {
        let Some(me) = me() else {
            return Swept::default();
        };
        let (mut swept, gone) = sweep_in(&std::env::temp_dir(), me, keep);
        swept.containers = containers(me, &gone);
        swept
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::path::PathBuf;

        /// A process that ended: its number may be anybody's by now.
        fn ended() -> Owner {
            let mut child = std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .unwrap();
            let owner = Owner {
                pid: child.id(),
                start: started(child.id()).unwrap(),
                ..me().unwrap().clone()
            };
            assert!(!owner.gone(me().unwrap()), "it runs");
            child.kill().unwrap();
            child.wait().unwrap();
            owner
        }

        fn temp(name: &str) -> PathBuf {
            let dir =
                std::env::temp_dir().join(format!("runix-sweep-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn sweep_in(temp: &Path, me: &Owner, keep: bool) -> Swept {
            super::sweep_in(temp, me, keep).0
        }

        /// A job of `owner` in `temp`, under way: its folder, its key, its marker there.
        fn running(temp: &Path, owner: &Owner, folder: &str, key: &str) -> Marker {
            for name in [folder, key] {
                fs::create_dir_all(temp.join(name).join("inside")).unwrap();
                fs::write(temp.join(name).join("inside/file"), "x").unwrap();
            }
            mark(
                temp,
                owner,
                &Left {
                    // Of this test alone: the others look for theirs at the same time.
                    attempt: Some(temp.join(folder).display().to_string()),
                    work: None,
                    folders: vec![folder.into()],
                    temporary: vec![key.into()],
                    containers: None,
                },
            )
            .unwrap()
        }

        /// The same, its process killed: the kernel lets its lock go, and nothing removes
        /// the marker.
        fn killed(temp: &Path, owner: &Owner, folder: &str, key: &str) {
            let marker = running(temp, owner, folder, key);
            marker._held.unlock().unwrap();
            std::mem::forget(marker);
        }

        fn marks(temp: &Path) -> usize {
            fs::read_dir(folder(temp)).unwrap().count()
        }

        #[test]
        fn a_process_is_told_from_another_one_of_the_same_number() {
            let me = me().unwrap();
            assert_eq!(Owner::read(&me.to_string()).as_ref(), Some(me));
            assert_eq!(Owner::read("a/b/c"), None);
            assert!(!me.gone(me), "it runs");
            // The number of this very process, had by one before it.
            let before = Owner {
                start: "1".into(),
                ..me.clone()
            };
            assert!(before.gone(me));
            let ended = ended();
            assert!(ended.gone(me));
            // Counted in another namespace (a container of this machine): nothing here
            // says whether it runs.
            for pid in [me.pid, ended.pid] {
                let elsewhere = Owner {
                    namespace: "1".into(),
                    pid,
                    ..ended.clone()
                };
                assert!(!elsewhere.gone(me));
            }
            // Before this machine started again, in any namespace; another machine never
            // has the same boot.
            let earlier = Owner {
                boot: "another".into(),
                namespace: "1".into(),
                ..me.clone()
            };
            assert!(earlier.gone(me));
            let other = Owner {
                machine: "another".into(),
                ..earlier
            };
            assert!(!other.gone(me));
        }

        /// The agent killed, that what started it has not waited for yet.
        #[cfg(target_os = "linux")]
        #[test]
        fn one_that_ended_and_was_not_waited_for_is_gone() {
            let mut child = std::process::Command::new("sleep")
                .arg("0.3")
                .spawn()
                .unwrap();
            let owner = Owner {
                pid: child.id(),
                start: started(child.id()).unwrap(),
                ..me().unwrap().clone()
            };
            assert!(!owner.gone(me().unwrap()));
            std::thread::sleep(std::time::Duration::from_secs(1));
            assert!(owner.gone(me().unwrap()));
            child.wait().unwrap();
        }

        #[test]
        fn only_what_a_marker_of_a_process_gone_lists_is_removed() {
            let me = me().unwrap();
            let temp = temp("lists");
            killed(
                &temp,
                &ended(),
                "runix-4242-0-run7-build-1",
                "runix-ssh-4242-0",
            );
            // One that runs, one of another container, one before the machine started
            // again.
            let _mine = running(&temp, me, "runix-1-0-run7-mine-1", "runix-ssh-1-0");
            let elsewhere = Owner {
                namespace: "1".into(),
                ..ended()
            };
            let _elsewhere = running(&temp, &elsewhere, "runix-1-0-run8-build-1", "runix-ssh-1-1");
            let earlier = Owner {
                boot: "another".into(),
                ..me.clone()
            };
            killed(&temp, &earlier, "runix-9-0-run9-build-1", "runix-ssh-9-0");
            // Named alike, and no job's any more: a backup, a folder kept on purpose.
            for name in ["runix-2026-12-02", "runix-4242-1-run7-kept-1"] {
                fs::create_dir_all(temp.join(name)).unwrap();
            }

            let swept = sweep_in(&temp, me, false);
            assert_eq!((swept.processes, swept.folders), (0, 4));
            for gone in [
                "runix-4242-0-run7-build-1",
                "runix-ssh-4242-0",
                "runix-9-0-run9-build-1",
                "runix-ssh-9-0",
            ] {
                assert!(!temp.join(gone).exists(), "{gone}");
            }
            for there in [
                "runix-1-0-run7-mine-1",
                "runix-ssh-1-0",
                "runix-1-0-run8-build-1",
                "runix-ssh-1-1",
                "runix-2026-12-02",
                "runix-4242-1-run7-kept-1",
            ] {
                assert!(temp.join(there).exists(), "{there}");
            }
            // The markers acted upon are gone, the two others are there.
            assert_eq!(marks(&temp), 2);
            assert!(sweep_in(&temp, me, false).nothing());
            let _ = fs::remove_dir_all(&temp);
        }

        /// A container started again in place, or replaced by another one that has its
        /// temporary folder: no number says that its first agent ended, its lock does.
        #[test]
        fn what_the_agent_of_a_container_since_stopped_left_is_removed() {
            let me = me().unwrap();
            let temp = temp("container");
            let before = Owner {
                namespace: "1".into(),
                ..me.clone()
            };
            let replaced = Owner {
                machine: "another".into(),
                ..before.clone()
            };
            killed(&temp, &before, "runix-1-0-run7-build-1", "runix-ssh-1-0");
            killed(&temp, &replaced, "runix-1-1-run8-build-1", "runix-ssh-1-1");
            // Beside it, one that runs.
            let beside = running(&temp, &before, "runix-1-2-run9-build-1", "runix-ssh-1-2");
            let (swept, gone) = super::sweep_in(&temp, me, false);
            assert_eq!((swept.processes, swept.folders), (0, 4));
            // Their containers too are known to be nobody's.
            assert!(gone.contains(&before) && gone.contains(&replaced));
            assert!(temp.join("runix-1-2-run9-build-1").exists());
            assert!(temp.join("runix-ssh-1-2").exists());
            assert_eq!(marks(&temp), 1);
            // Its job ends just as another agent reads its marker: what it kept stays.
            let read = super::marker(&beside.path).unwrap().0;
            assert!(!let_go(&read, &before, me), "it runs");
            drop(beside);
            assert!(!let_go(&read, &before, me), "it ended by itself");
            // A lock says nothing under another kernel, nor on a disk that has none.
            let far = Owner {
                boot: "another".into(),
                ..replaced
            };
            killed(&temp, &far, "runix-1-3-run9-build-1", "runix-ssh-1-3");
            assert!(sweep_in(&temp, me, false).nothing());
            let lockless = folder(&temp).join("lockless.json");
            let text = serde_json::json!({ "owner": before.to_string(), "folders": ["runix-1-3-run9-build-1"] });
            fs::write(&lockless, text.to_string()).unwrap();
            assert!(sweep_in(&temp, me, false).nothing());
            assert!(temp.join("runix-1-3-run9-build-1").exists());
            let _ = fs::remove_dir_all(&temp);
        }

        #[test]
        fn an_agent_that_keeps_folders_keeps_them_for_good_but_not_the_keys() {
            let me = me().unwrap();
            let temp = temp("keep");
            killed(
                &temp,
                &ended(),
                "runix-4242-0-run7-build-1",
                "runix-ssh-4242-0",
            );
            assert_eq!(sweep_in(&temp, me, true).folders, 1);
            assert!(!temp.join("runix-ssh-4242-0").exists());
            // Nor does a later one that keeps nothing.
            assert!(sweep_in(&temp, me, false).nothing());
            assert!(temp.join("runix-4242-0-run7-build-1").exists());
            let _ = fs::remove_dir_all(&temp);
        }

        #[test]
        fn no_link_is_followed_and_nothing_outside_is_reached() {
            let me = me().unwrap();
            let temp = temp("links");
            let (outside, inside) = (temp.join("outside"), temp.join("temp"));
            fs::create_dir_all(outside.join("runix-x")).unwrap();
            fs::create_dir_all(&inside).unwrap();
            let gone = ended();
            // A folder that is a link to another one, and names that lead elsewhere.
            std::os::unix::fs::symlink(&outside, inside.join("runix-link")).unwrap();
            let marker = mark(
                &inside,
                &gone,
                &Left {
                    folders: vec![
                        "runix-link".into(),
                        "runix-link/runix-x".into(),
                        "../outside".into(),
                        outside.display().to_string(),
                    ],
                    ..Left::default()
                },
            )
            .unwrap();
            assert_eq!(sweep_in(&inside, me, false).folders, 0);
            assert!(outside.join("runix-x").exists());
            assert!(fs::symlink_metadata(inside.join("runix-link")).is_ok());
            // A marker that is itself a link says nothing.
            let elsewhere = outside.join("marker.json");
            fs::rename(&marker.path, &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &marker.path).unwrap();
            assert!(super::marker(&elsewhere).is_some());
            assert!(super::marker(&marker.path).is_none());
            let _ = fs::remove_dir_all(&temp);
        }

        #[test]
        fn the_scripts_of_a_process_gone_go_with_it() {
            let me = me().unwrap();
            let temp = temp("scripts");
            let gone = ended();
            killed(
                &temp,
                &gone,
                "runix-4242-0-run7-build-1",
                "runix-ssh-4242-0",
            );
            let script = |pid: u32| temp.join(format!("runix-step-{pid}-0.ps1"));
            let other = temp.join(format!("runix-step-{}-notes.txt", gone.pid));
            for path in [&script(gone.pid), &script(me.pid), &other] {
                fs::write(path, "x").unwrap();
            }
            sweep_in(&temp, me, false);
            assert!(!script(gone.pid).exists());
            assert!(script(me.pid).exists());
            assert!(other.exists());
            // Its number had since by a process that runs a job: not touched.
            killed(
                &temp,
                &gone,
                "runix-4242-0-run7-build-1",
                "runix-ssh-4242-0",
            );
            let same_number = Owner {
                namespace: "1".into(),
                ..gone.clone()
            };
            let _runs = running(
                &temp,
                &same_number,
                "runix-1-0-run8-build-1",
                "runix-ssh-1-0",
            );
            fs::write(script(gone.pid), "x").unwrap();
            sweep_in(&temp, me, false);
            assert!(script(gone.pid).exists());
            let _ = fs::remove_dir_all(&temp);
        }

        /// The folder of a job in the working folder of its agent goes with it, unless it
        /// is another attempt's by now, or folders are kept.
        #[test]
        fn the_folder_of_a_job_is_removed_if_it_is_still_its_own() {
            let me = me().unwrap();
            let temp = temp("work");
            let work = |name: &str, own: &str| {
                let work = temp.join("agent").join(name);
                fs::create_dir_all(work.join("source")).unwrap();
                fs::write(work.join(OWN), own).unwrap();
                work
            };
            let left = |work: &Path| {
                let left = Left {
                    attempt: Some("one".into()),
                    work: Some(work.to_path_buf()),
                    ..Left::default()
                };
                let marker = mark(&temp, &ended(), &left).unwrap();
                marker._held.unlock().unwrap();
                std::mem::forget(marker);
            };
            let (mine, other) = (work("p1-0-a", "one"), work("p1-0-b", "two"));
            left(&mine);
            left(&other);
            assert_eq!(sweep_in(&temp, me, false).folders, 1);
            assert!(!mine.exists());
            assert!(other.exists());
            let kept = work("p1-0-c", "one");
            left(&kept);
            assert_eq!(sweep_in(&temp, me, true).folders, 0);
            assert!(kept.exists());
            let _ = fs::remove_dir_all(&temp);
        }

        /// The folder of a job that keeps folders has the same name each time.
        #[test]
        fn a_folder_another_job_works_in_is_not_removed_with_the_one_before() {
            let me = me().unwrap();
            let temp = temp("again");
            killed(&temp, &ended(), "runix-0123abcd-build-1", "runix-ssh-1-1");
            let _mine = running(&temp, me, "runix-0123abcd-build-1", "runix-ssh-2-2");
            sweep_in(&temp, me, false);
            assert!(temp.join("runix-0123abcd-build-1/inside/file").exists());
            assert!(temp.join("runix-ssh-2-2").exists());
            assert!(!temp.join("runix-ssh-1-1").exists());
            let _ = fs::remove_dir_all(&temp);
        }

        /// A process of the attempt of a job killed is stopped; one of a job that
        /// ended (no marker) is not, nor one of a job that runs.
        #[cfg(target_os = "linux")]
        #[test]
        fn only_the_processes_of_a_job_that_was_running_are_stopped() {
            let me = me().unwrap();
            let temp = temp("processes");
            // Names no other test gives: they look at the same machine at the same time.
            let run = |workspace: &str| {
                std::process::Command::new("sleep")
                    .arg("60")
                    .env(crate::leftovers::ATTEMPT, temp.join(workspace))
                    .spawn()
                    .unwrap()
            };
            let mut children = [
                run("runix-4243-0-run7-build-1"),
                run("runix-4243-1-run7-ended-1"),
                run("runix-1-0-run7-mine-1"),
            ];
            killed(
                &temp,
                &ended(),
                "runix-4243-0-run7-build-1",
                "runix-ssh-4243-0",
            );
            let _mine = running(&temp, me, "runix-1-0-run7-mine-1", "runix-ssh-1-0");
            let swept = sweep_in(&temp, me, false);
            assert_eq!(swept.processes, 1);
            assert!(children[0].try_wait().unwrap().is_some());
            for child in &mut children[1..] {
                assert!(child.try_wait().unwrap().is_none());
                child.kill().unwrap();
                child.wait().unwrap();
            }
            let _ = fs::remove_dir_all(&temp);
        }

        #[test]
        fn a_marker_is_for_its_user_only_and_goes_with_what_it_marks() {
            use std::os::unix::fs::PermissionsExt;
            let temp = temp("mode");
            let marker = mark(&temp, me().unwrap(), &Left::default()).unwrap();
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&marker.path), 0o600);
            assert_eq!(mode(&folder(&temp)), 0o700);
            drop(marker);
            assert_eq!(marks(&temp), 0);
            let _ = fs::remove_dir_all(&temp);
        }
    }
}
