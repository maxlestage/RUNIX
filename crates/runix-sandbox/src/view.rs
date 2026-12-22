//! A job kept apart from the files and the processes of its machine (Linux).
//!
//! A job that runs on the machine itself runs as the user of its agent, and would read
//! what that user reads: the identity of the agent, the workspaces of the other jobs,
//! the keys of the user. Kept apart, each of its commands starts in namespaces of its
//! own:
//!
//! - **mounts**: the folders and files to hide ([`View::hide`]) are, for it, empty ones
//!   of its own (its temporary folder is one of them: what it writes there is removed
//!   with it); those to show inside them ([`View::show`], its workspace) are there as
//!   they are;
//! - **processes**: it sees its own only, in a `/proc` of its own. Not those of the
//!   machine, through which (`/proc/PID/root`, `/proc/PID/cwd`) the files hidden could
//!   be reached; what it leaves running ends with it;
//! - **user** (an agent that is not root): a user namespace first, the same user inside
//!   as outside, without any privilege once the command runs: it can undo none of it.
//!
//! The commands are started by a launcher: the program of the agent, run again
//! ([`crate::launched`]), which makes the namespaces and the mounts, then runs the
//! command as a child of the first process of its namespace, which waits for it. A root
//! agent holds a root job to it by the seccomp filter (no mount, no namespace); without
//! the filter, root undoes what root did.

// Only Linux makes such a view: elsewhere, what prepares one is there, unused.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};

/// What a job kept apart sees of the files of its machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// The folders and the files it does not see: empty, for it. Those that do not
    /// exist are left out.
    pub hide: Vec<PathBuf>,
    /// The folders inside those it still sees, as they are: its workspace.
    pub show: Vec<PathBuf>,
}

/// Between the fields of what the launcher is told, and between the items of a field.
const FIELD: char = '\u{1f}';
const ITEM: char = '\u{1e}';
/// What tells the launcher of Linux from the one of Windows.
const KIND: &str = "apart";

/// The view of one job, made ready: an empty folder or file of its own for each thing
/// hidden, removed when dropped.
#[derive(Debug)]
pub(crate) struct Apart {
    /// Where its empty folders and files are.
    root: PathBuf,
    /// What stands for what: the empty one of the job, and what it hides.
    hidden: Vec<(PathBuf, PathBuf)>,
    shown: Vec<PathBuf>,
}

impl Apart {
    /// Makes the view of the job `name` ready. Paths are made canonical; a hidden one
    /// inside another hidden one is left out (it is hidden already).
    pub(crate) fn new(name: &str, view: &View) -> Result<Apart, String> {
        let mut hide: Vec<PathBuf> = view
            .hide
            .iter()
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .collect();
        hide.sort();
        hide.dedup();
        let hide: Vec<PathBuf> = hide
            .iter()
            .filter(|p| !hide.iter().any(|other| *p != other && p.starts_with(other)))
            .cloned()
            .collect();
        let root = std::env::temp_dir().join(format!("runix-apart-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
        let mut apart = Apart {
            root,
            hidden: Vec::new(),
            shown: Vec::new(),
        };
        for (n, target) in hide.into_iter().enumerate() {
            let blank = apart.root.join(n.to_string());
            let made = if target.is_dir() {
                std::fs::create_dir(&blank)
            } else {
                std::fs::write(&blank, b"")
            };
            made.map_err(|e| format!("{}: {e}", blank.display()))?;
            for path in [&blank, &target] {
                if path.to_str().is_none_or(|p| p.contains([FIELD, ITEM])) {
                    return Err(format!("{}: not a path it can be told", path.display()));
                }
            }
            apart.hidden.push((blank, target));
        }
        for show in &view.show {
            let show =
                std::fs::canonicalize(show).map_err(|e| format!("{}: {e}", show.display()))?;
            // Inside something hidden: a place for it there, in the empty folder.
            let Some((blank, target)) = apart
                .hidden
                .iter()
                .find(|(_, target)| show.starts_with(target) && show != *target)
            else {
                continue;
            };
            let place = blank.join(show.strip_prefix(target).unwrap_or(&show));
            std::fs::create_dir_all(&place).map_err(|e| format!("{}: {e}", place.display()))?;
            if show.to_str().is_none_or(|p| p.contains([FIELD, ITEM])) {
                return Err(format!("{}: not a path it can be told", show.display()));
            }
            apart.shown.push(show);
        }
        Ok(apart)
    }

    /// What the launcher is told, to start `program` with `args`: without network of
    /// its own (`net`), under the seccomp filter (`filter`).
    pub(crate) fn spec(&self, net: bool, filter: bool, program: &str, args: &[&str]) -> String {
        let hidden: Vec<String> = self
            .hidden
            .iter()
            .flat_map(|(blank, target)| [blank.display().to_string(), target.display().to_string()])
            .collect();
        let shown: Vec<String> = self.shown.iter().map(|p| p.display().to_string()).collect();
        let mut command = vec![program.to_owned()];
        command.extend(args.iter().map(|a| (*a).to_owned()));
        [
            KIND.to_owned(),
            format!("{}{}", u8::from(net), u8::from(filter)),
            hidden.join(&ITEM.to_string()),
            shown.join(&ITEM.to_string()),
            command.join(&ITEM.to_string()),
        ]
        .join(&FIELD.to_string())
    }

    /// Lets the job read `file` (the script of one of its steps), where it is hidden:
    /// a copy of it, at the same place, in its empty folder.
    pub(crate) fn allow(&self, file: &Path) -> Result<(), String> {
        let Ok(file) = std::fs::canonicalize(file) else {
            return Ok(());
        };
        let Some((blank, target)) = self
            .hidden
            .iter()
            .find(|(_, target)| file.starts_with(target) && file != *target)
        else {
            return Ok(());
        };
        let place = blank.join(file.strip_prefix(target).unwrap_or(&file));
        if let Some(parent) = place.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::copy(&file, &place)
            .map(|_| ())
            .map_err(|e| format!("{}: {e}", place.display()))
    }
}

impl Drop for Apart {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Whether `spec` is for the launcher of Linux.
pub(crate) fn is_spec(spec: &str) -> bool {
    spec.split(FIELD).next() == Some(KIND)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CString;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::{FIELD, ITEM};

    const OPEN_TREE_CLONE: libc::c_uint = 1;
    const AT_RECURSIVE: libc::c_uint = 0x8000;
    const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 4;

    fn failed(what: &str) -> i32 {
        eprintln!(
            "runix: the job is not kept apart: {what}: {}",
            std::io::Error::last_os_error()
        );
        126
    }

    fn c(text: &str) -> CString {
        CString::new(text).unwrap_or_default()
    }

    fn put(path: &str, data: &str) -> bool {
        std::fs::write(path, data).is_ok()
    }

    /// The launcher: makes the namespaces and the view, runs the command, waits for it;
    /// the exit code to end with.
    pub(crate) fn launch(spec: &str) -> i32 {
        let fields: Vec<&str> = spec.split(FIELD).collect();
        let [_, flags, hidden, shown, command] = fields[..] else {
            eprintln!("runix: the job is not kept apart: what its launcher was told is not read");
            return 126;
        };
        let (net, filter) = (flags.starts_with('1'), flags.ends_with('1'));
        let items = |field: &str| -> Vec<String> {
            field
                .split(ITEM)
                .filter(|i| !i.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let hidden = items(hidden);
        let shown = items(shown);
        let command: Vec<String> = command.split(ITEM).map(str::to_owned).collect();
        let cwd = std::env::current_dir().ok();
        // SAFETY: getuid, getgid and geteuid cannot fail.
        let (uid, gid, root) = unsafe { (libc::getuid(), libc::getgid(), libc::geteuid() == 0) };
        let mut namespaces = libc::CLONE_NEWNS | libc::CLONE_NEWPID;
        if net {
            namespaces |= libc::CLONE_NEWNET;
        }
        if !root {
            namespaces |= libc::CLONE_NEWUSER;
        }
        // SAFETY: this process has one thread (it has only just started), and unshare
        // changes its namespaces alone.
        if unsafe { libc::unshare(namespaces) } != 0 {
            return failed("namespaces of its own");
        }
        // The same user and group inside as outside.
        if !root
            && !(put("/proc/self/setgroups", "deny")
                && put("/proc/self/uid_map", &format!("{uid} {uid} 1"))
                && put("/proc/self/gid_map", &format!("{gid} {gid} 1")))
        {
            return failed("its user namespace");
        }
        // Gone with its agent: a new user namespace forgot that it was asked.
        // SAFETY: prctl only sets a flag of this process.
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
        // SAFETY: the strings are valid C strings; mount, open_tree and move_mount act
        // on the mount namespace of this process alone, which it has just made.
        unsafe {
            // What is mounted here stays here.
            if libc::mount(
                std::ptr::null(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            ) != 0
            {
                return failed("its mounts");
            }
            // Each tree is taken before anything is hidden, then put in its place: what
            // hides first, what is shown inside after.
            let mut trees = Vec::new();
            for pair in hidden.chunks(2) {
                let [blank, target] = pair else { continue };
                trees.push((blank.clone(), target.clone()));
            }
            for show in &shown {
                trees.push((show.clone(), show.clone()));
            }
            let mut taken = Vec::new();
            for (from, to) in &trees {
                let fd = libc::syscall(
                    libc::SYS_open_tree,
                    libc::AT_FDCWD,
                    c(from).as_ptr(),
                    OPEN_TREE_CLONE | AT_RECURSIVE | libc::O_CLOEXEC as libc::c_uint,
                );
                if fd < 0 {
                    return failed(from);
                }
                taken.push((fd as libc::c_int, to));
            }
            for (fd, to) in taken {
                let moved = libc::syscall(
                    libc::SYS_move_mount,
                    fd,
                    c"".as_ptr(),
                    libc::AT_FDCWD,
                    c(to).as_ptr(),
                    MOVE_MOUNT_F_EMPTY_PATH,
                );
                libc::close(fd);
                if moved != 0 {
                    return failed(to);
                }
            }
        }
        // The first process of its namespace of processes: it runs the command as its
        // child and waits for it, so that the command is not that first process (which
        // ignores the signals it has no handler for).
        // SAFETY: one thread; the child goes on as this program does.
        match unsafe { libc::fork() } {
            -1 => failed("its first process"),
            0 => std::process::exit(first(&command, cwd.as_deref(), filter)),
            child => wait(child),
        }
    }

    /// The first process of the namespace: a `/proc` of its own, then the command.
    fn first(command: &[String], cwd: Option<&std::path::Path>, filter: bool) -> i32 {
        // SAFETY: prctl only changes a flag of this process; mount acts on its own
        // mount namespace; fork is called with one thread.
        unsafe {
            // Gone with the launcher, whatever happens to it.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            if libc::mount(
                c"proc".as_ptr(),
                c"/proc".as_ptr(),
                c"proc".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                std::ptr::null(),
            ) != 0
            {
                return failed("a /proc of its own");
            }
        }
        // Where it was, as it is now: its workspace, shown again.
        if let Some(cwd) = cwd
            && std::env::set_current_dir(cwd).is_err()
        {
            return failed(&format!("{}", cwd.display()));
        }
        // SAFETY: as above.
        match unsafe { libc::fork() } {
            -1 => failed("its command"),
            0 => {
                let mut run = Command::new(&command[0]);
                run.args(&command[1..]).env_remove(crate::LAUNCH);
                if filter {
                    crate::seccomp::apply(&mut run);
                }
                let error = run.exec();
                eprintln!("runix: {}: {error}", command[0]);
                127
            }
            child => {
                // What its command leaves behind becomes its own: waited for, until the
                // command itself ends. The rest ends with this process.
                loop {
                    let mut status = 0;
                    // SAFETY: waitpid writes the status it is given.
                    let ended = unsafe { libc::waitpid(-1, &mut status, 0) };
                    if ended == child {
                        return code(status);
                    }
                    if ended < 0
                        && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        return 126;
                    }
                }
            }
        }
    }

    fn code(status: libc::c_int) -> i32 {
        if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            128 + libc::WTERMSIG(status)
        }
    }

    fn wait(child: libc::pid_t) -> i32 {
        loop {
            let mut status = 0;
            // SAFETY: waitpid writes the status it is given.
            let ended = unsafe { libc::waitpid(child, &mut status, 0) };
            if ended == child {
                return code(status);
            }
            if ended < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                return 126;
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use imp::launch;
