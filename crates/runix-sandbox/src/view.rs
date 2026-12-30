//! A job kept apart from the files and the processes of its machine (Linux).
//!
//! A job that runs on the machine itself runs as the user of its agent, and would read
//! and change what that user does: the identity of the agent, the workspaces of the
//! other jobs, the keys of the user, the configuration of the tools the agent runs next.
//! Kept apart, each of its commands starts in namespaces of its own:
//!
//! - **mounts**: the whole machine is read-only for it. The folders to hide
//!   ([`View::hide`]: the home of the user, `/run`, the temporary folders, the folder of
//!   the agent) are, for it, empty ones of its own it may write in, removed with it;
//!   what is to be seen inside them is shown as it is ([`View::write`], its workspace)
//!   or read-only ([`View::read`], the tools of its `PATH`). Its toolchains are its own to
//!   change ([`crate::Sandbox::over`]): what it writes in them is kept beside, seen by it
//!   alone, and goes with it. Its `/dev` holds the usual
//!   harmless devices only: neither the disks nor the terminal of the agent;
//! - **processes**: it sees its own only, in a `/proc` of its own. Not those of the
//!   machine, through which (`/proc/PID/root`, `/proc/PID/cwd`) the files hidden could
//!   be reached; what it leaves running ends with it;
//! - **user** (an agent that is not root): a user namespace first, the same user inside
//!   as outside.
//!
//! And it has no privilege, whoever its agent is: no capability (as root, only those to
//! give its own files to another user), none to gain (`no_new_privs`: `sudo` does
//! nothing), and a seccomp filter that refuses mounts and namespaces. A job of a root
//! agent is still the owner of the files of root: it reads what root owns and
//! [`View::hide`] does not hide (`/etc/shadow`), and changes none.
//!
//! The commands are started by a launcher: the program of the agent, run again
//! ([`crate::launched`]), which makes the namespaces and the mounts, then runs the
//! command as a child of the first process of its namespace, which waits for it. The
//! launcher starts outside: it is given nothing of the job but names it does not read.
//! Its environment is that of the agent, reduced to [`KEPT`]; the variables of the job
//! come under [`GIVEN`], and are given their names back to the command alone. Whatever
//! fails on the way ends the command before it starts.

// Only Linux makes such a view (macOS: [`crate::seatbelt`]): elsewhere, what prepares one
// is there, unused.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};

/// What a job kept apart sees of the files of its machine: all of it, read-only, but
/// for these.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// What it does not see: empty, for it, and its own to write in. What does not
    /// exist is left out.
    pub hide: Vec<PathBuf>,
    /// The folders inside those it sees all the same, read-only: its tools. What does
    /// not exist is left out.
    pub read: Vec<PathBuf>,
    /// The folders it sees as they are, and writes in: its workspace.
    pub write: Vec<PathBuf>,
    /// The home of its user, as its `HOME`; on macOS, the one its tools look in whatever
    /// `HOME` says.
    pub home: Option<PathBuf>,
    /// On macOS, whether it speaks to the simulators: their service runs what it is
    /// given as the user, outside of what the job is held to.
    pub simulators: bool,
    /// Where its empty folders are made (a folder of the agent, hidden from every job);
    /// the temporary folder when there is none.
    pub scratch: Option<PathBuf>,
}

/// Where the launcher writes the number of the first process of the namespace of its
/// command, in the folder of the empty ones: read by the agent only.
const FIRST: &str = "first";

/// In the folder of the changes of a job to one of the machine: they, and what the system
/// needs to make them.
const UPPER: &str = "changes";
const WORK: &str = "work";

/// Between the fields of what the launcher is told, and between the items of a field.
const FIELD: char = '\u{1f}';
const ITEM: char = '\u{1e}';
/// What tells the launcher of Linux from the one of Windows: a job kept apart, or only
/// without network.
const KIND: &str = "apart";
const CUT: &str = "cut";

/// Before the name of each variable of a job, for its launcher: `LD_PRELOAD` of a job is
/// for its commands, not for the launcher, which starts outside.
pub const GIVEN: &str = "RUNIX_GIVEN_";

/// The variables of its agent a job kept apart has (and those that start with `LC_`):
/// the others may hold a credential (`AWS_SECRET_ACCESS_KEY`, `GITHUB_TOKEN`) or the way
/// to one (`SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`, `DOCKER_HOST`).
pub const KEPT: &[&str] = &[
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TZ",
    "TERM",
    "RUSTUP_HOME",
    "JAVA_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

/// The variables that name the authorities this machine trusts besides its own (behind a
/// proxy that reads the traffic): kept too, and what they name is to be shown
/// ([`View::read`]).
pub const AUTHORITIES: &[&str] = &[
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "CARGO_HTTP_CAINFO",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "REQUESTS_CA_BUNDLE",
];

/// When the process `pid` started, as the system counts it; none once it has ended.
fn alive(pid: &str) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After its name, which may hold anything: its state, then the others.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let state = fields.next()?;
    (!matches!(state, "Z" | "X")).then(|| fields.nth(18).map(str::to_owned))?
}

/// Whether a job kept apart has this variable of its agent.
pub(crate) fn kept(name: &str) -> bool {
    KEPT.contains(&name) || AUTHORITIES.contains(&name) || name.starts_with("LC_")
}

/// The view of one job, made ready: an empty folder or file of its own for each thing
/// hidden, removed when dropped.
#[derive(Debug)]
pub(crate) struct Apart {
    /// Where its empty folders and files are: readable by its agent only.
    root: PathBuf,
    /// What stands for what: the empty one of the job, and what it hides.
    hidden: Vec<(PathBuf, PathBuf)>,
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    /// The folders it changes for itself alone, with where its changes are.
    over: Vec<(PathBuf, PathBuf)>,
    pub(crate) home: Option<PathBuf>,
}

/// A path as the launcher can be told it.
fn told(path: &Path) -> Result<(), String> {
    match path.to_str() {
        Some(p) if !p.contains([FIELD, ITEM, '\0']) => Ok(()),
        _ => Err(format!("{}: not a path it can be told", path.display())),
    }
}

/// The path without any link in it; none when there is nothing there, or nothing its
/// agent can reach: its job is the same user, with less, on a machine it only reads.
/// Anything else is an error: what cannot be looked at cannot be hidden.
fn real(path: &Path) -> Result<Option<PathBuf>, String> {
    use std::io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
    match std::fs::canonicalize(path) {
        Ok(real) => {
            told(&real)?;
            Ok(Some(real))
        }
        Err(e) if matches!(e.kind(), NotFound | NotADirectory | PermissionDenied) => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// A new folder only its owner enters; an error when there is something of that name,
/// whoever made it.
fn private(path: &Path) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

impl Apart {
    /// Makes the view of the job `name` ready. Paths are made canonical; a hidden one
    /// inside another hidden one is left out (it is hidden already).
    pub(crate) fn new(name: &str, view: &View) -> Result<Apart, String> {
        let mut hide = Vec::new();
        for path in &view.hide {
            let Some(path) = real(path)? else { continue };
            if path.parent().is_none() {
                return Err(format!("{} is the whole machine", path.display()));
            }
            hide.push(path);
        }
        hide.sort();
        hide.dedup();
        let every = hide.clone();
        let hide: Vec<PathBuf> = hide
            .iter()
            .filter(|p| !hide.iter().any(|other| *p != other && p.starts_with(other)))
            .cloned()
            .collect();
        let scratch = view.scratch.clone().unwrap_or_else(std::env::temp_dir);
        let scratch =
            std::fs::canonicalize(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let root = scratch.join(format!("runix-apart-{name}"));
        // One an agent stopped without warning left is ours to remove; one we may not
        // remove is someone else's, and never used.
        let _ = remove(&root);
        private(&root).map_err(|e| format!("{}: {e}", root.display()))?;
        told(&root)?;
        std::fs::write(root.join(FIRST), b"").map_err(|e| format!("{}: {e}", root.display()))?;
        let mut apart = Apart {
            root,
            hidden: Vec::new(),
            read: Vec::new(),
            write: Vec::new(),
            over: Vec::new(),
            home: view.home.as_deref().map(real).transpose()?.flatten(),
        };
        for (n, target) in hide.into_iter().enumerate() {
            let blank = apart.root.join(n.to_string());
            let made = if target.is_dir() {
                private(&blank)
            } else {
                std::fs::write(&blank, b"")
            };
            made.map_err(|e| format!("{}: {e}", blank.display()))?;
            apart.hidden.push((blank, target));
        }
        for given in view.read.iter().chain(&view.home) {
            // By the links it goes through too (`~/.sdkman/…/current`): its tools are
            // named that way in its `PATH`.
            apart.links(given)?;
        }
        for path in &view.read {
            let Some(path) = real(path)? else { continue };
            // What holds something hidden would show it (a `PATH` that names the home of
            // the user, or a folder above the one of the agent): it stays hidden.
            if every.iter().any(|hidden| hidden.starts_with(&path)) {
                continue;
            }
            // Not hidden: seen already, read-only as the rest.
            if apart.place(&path)? && !apart.read.contains(&path) {
                apart.read.push(path);
            }
        }
        for path in &view.write {
            let path = real(path)?.ok_or_else(|| format!("{}: not there", path.display()))?;
            apart.place(&path)?;
            apart.write.push(path);
        }
        Ok(apart)
    }

    /// Lets the job write in the folder `path` as if it were its own: see
    /// [`crate::Sandbox::over`].
    pub(crate) fn over(&mut self, path: &Path) -> Result<(), String> {
        let Some(path) = real(path)? else {
            return Ok(());
        };
        if self.over.iter().any(|(known, _)| *known == path) {
            return Ok(());
        }
        let changes = self.root.join(format!("over-{}", self.over.len()));
        for folder in [changes.clone(), changes.join(UPPER), changes.join(WORK)] {
            private(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        }
        // Its folder keeps the rights it has: that of the changes stands for it.
        if let Ok(m) = std::fs::metadata(&path) {
            let _ = std::fs::set_permissions(changes.join(UPPER), m.permissions());
        }
        self.over.push((path, changes));
        Ok(())
    }

    /// The empty one that stands for what hides `path`, and where `path` is in it.
    fn blank(&self, path: &Path) -> Option<(&Path, PathBuf)> {
        self.hidden
            .iter()
            .find(|(_, target)| path.starts_with(target) && path != *target)
            .and_then(|(blank, target)| {
                Some((blank.as_path(), path.strip_prefix(target).ok()?.into()))
            })
    }

    /// Makes again, in the empty folders, the links `path` goes through.
    fn links(&self, path: &Path) -> Result<(), String> {
        let mut left: Vec<std::ffi::OsString> = Vec::new();
        let ahead = |left: &mut Vec<_>, path: &Path| {
            left.extend(path.iter().rev().map(std::ffi::OsStr::to_owned));
        };
        ahead(&mut left, path);
        let mut at = PathBuf::from("/");
        // As many as the system follows: beyond, it leads nowhere.
        let mut followed = 0;
        while let Some(part) = left.pop() {
            if part == ".." {
                at.pop();
                continue;
            }
            // `/` and `.`: where it is.
            if part == "/" {
                at = PathBuf::from("/");
                continue;
            }
            let next = at.join(&part);
            let Ok(to) = std::fs::read_link(&next) else {
                at = next;
                continue;
            };
            followed += 1;
            if followed > 40 {
                break;
            }
            if let Some((blank, inside)) = self.blank(&next) {
                let place = blank.join(inside);
                let failed = |e: std::io::Error| format!("{}: {e}", place.display());
                std::fs::create_dir_all(place.parent().unwrap_or(blank)).map_err(failed)?;
                #[cfg(unix)]
                if place.symlink_metadata().is_err() {
                    std::os::unix::fs::symlink(&to, &place).map_err(failed)?;
                }
            }
            ahead(&mut left, &to);
        }
        Ok(())
    }

    /// Waits until nothing of the last command is left. Its launcher ends with it, but
    /// one that was killed (a job out of time, or that kills its own process group) ends
    /// before the processes of its namespace: what is then read in the workspace could
    /// still change under who reads it. An error when they do not end.
    pub(crate) fn settled(&self) -> Result<(), String> {
        let first = std::fs::read_to_string(self.root.join(FIRST)).unwrap_or_default();
        let Some((first, since)) = first.split_once(' ') else {
            return Ok(());
        };
        // The first process of a namespace ends once every other one there has.
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while alive(first).is_some_and(|started| started == since) {
            if std::time::Instant::now() > limit {
                return Err("what its command started does not end".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::write(self.root.join(FIRST), b"").map_err(|e| e.to_string())
    }

    /// Makes a place for `path` in the empty folder that hides it; whether one does.
    fn place(&self, path: &Path) -> Result<bool, String> {
        let Some((blank, inside)) = self.blank(path) else {
            return Ok(false);
        };
        let place = blank.join(inside);
        let folder = if path.is_dir() {
            place.as_path()
        } else {
            place.parent().unwrap_or(blank)
        };
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        if !path.is_dir() && !place.exists() {
            std::fs::write(&place, b"").map_err(|e| format!("{}: {e}", place.display()))?;
        }
        Ok(true)
    }

    /// What the launcher is told, to start `program` with `args`: without network of
    /// its own (`net`), under the seccomp filter (`filter`).
    pub(crate) fn spec(&self, net: bool, filter: bool, program: &str, args: &[&str]) -> String {
        let list = |paths: &[PathBuf]| {
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(&ITEM.to_string())
        };
        let hidden: Vec<PathBuf> = self
            .hidden
            .iter()
            .flat_map(|(blank, target)| [blank.clone(), target.clone()])
            .collect();
        let over: Vec<PathBuf> = (self.over.iter())
            .flat_map(|(path, changes)| [path.clone(), changes.clone()])
            .collect();
        [
            KIND.to_owned(),
            format!("{}{}", u8::from(net), u8::from(filter)),
            self.root.join(FIRST).display().to_string(),
            list(&hidden),
            list(&self.read),
            list(&self.write),
            list(&over),
            command(program, args),
        ]
        .join(&FIELD.to_string())
    }

    /// Lets the job read `file` (the script of one of its steps), where it is hidden: a
    /// copy of it, at the same place, in its empty folder. The job writes in that
    /// folder: what it put there under that name (a link to a file it may not write) is
    /// removed, never written through.
    pub(crate) fn allow(&self, file: &Path) -> Result<(), String> {
        let Some(file) = real(file)? else {
            return Ok(());
        };
        let Some((blank, inside)) = self.blank(&file) else {
            return Ok(());
        };
        let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
        let mut place = blank.to_path_buf();
        let parts: Vec<_> = inside.components().collect();
        let (name, folders) = parts.split_last().ok_or("nothing to show")?;
        for folder in folders {
            place.push(folder);
            match std::fs::symlink_metadata(&place) {
                Ok(m) if m.is_dir() => continue,
                Ok(_) => std::fs::remove_file(&place).map_err(|e| failed(&place, e))?,
                Err(_) => {}
            }
            std::fs::create_dir(&place).map_err(|e| failed(&place, e))?;
        }
        place.push(name);
        match std::fs::symlink_metadata(&place) {
            Ok(m) if m.is_dir() => {
                std::fs::remove_dir_all(&place).map_err(|e| failed(&place, e))?;
            }
            Ok(_) => std::fs::remove_file(&place).map_err(|e| failed(&place, e))?,
            Err(_) => {}
        }
        let mut from = std::fs::File::open(&file).map_err(|e| failed(&file, e))?;
        let mut to = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&place)
            .map_err(|e| failed(&place, e))?;
        std::io::copy(&mut from, &mut to)
            .map(|_| ())
            .map_err(|e| failed(&place, e))
    }
}

impl Drop for Apart {
    fn drop(&mut self) {
        let _ = remove(&self.root);
    }
}

/// Removes a folder with all it holds, what a job made read-only there (the cache of
/// modules of Go) too.
pub fn remove(folder: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        #[cfg(unix)]
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            writable(folder);
            std::fs::remove_dir_all(folder)
        }
        done => done,
    }
}

/// Lets their owner write in every folder under `dir`, no link followed.
#[cfg(unix)]
fn writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            writable(&entry.path());
        }
    }
}

/// A command, for the launcher.
fn command(program: &str, args: &[&str]) -> String {
    let mut words = vec![program];
    words.extend(args);
    words.join(&ITEM.to_string())
}

/// What the launcher is told to start `program` without network, and not apart: by an
/// agent that is not root, and so needs a user namespace for it.
pub(crate) fn cut(program: &str, args: &[&str]) -> String {
    [CUT.to_owned(), command(program, args)].join(&FIELD.to_string())
}

/// Whether `spec` is for the launcher of Linux.
pub(crate) fn is_spec(spec: &str) -> bool {
    matches!(spec.split(FIELD).next(), Some(KIND | CUT))
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{CStr, CString};
    use std::io::{Read as _, Write as _};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::{CUT, FIELD, GIVEN, ITEM, UPPER, WORK};

    const OPEN_TREE_CLONE: libc::c_uint = 1;
    const AT_RECURSIVE: libc::c_uint = 0x8000;
    const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 4;
    const MOUNT_ATTR_RDONLY: u64 = 1;
    const MOUNT_ATTR_NOSUID: u64 = 2;
    const MOUNT_ATTR_NODEV: u64 = 4;

    /// The devices of a job: those any program expects, then those it may need when the
    /// machine has them (virtual machines, graphics cards).
    const DEVICES: &[&str] = &["null", "zero", "full", "random", "urandom"];
    const CARDS: &[&str] = &[
        "kvm",
        "dri",
        "nvidia-caps",
        "nvidiactl",
        "nvidia-uvm",
        "nvidia-uvm-tools",
        "nvidia-modeset",
    ];

    fn failed(what: &str) -> i32 {
        eprintln!(
            "runix: the job is not kept apart: {what}: {}",
            std::io::Error::last_os_error()
        );
        126
    }

    fn gone(what: &str) -> i32 {
        eprintln!("runix: the job is not kept apart: {what} is not there any more");
        126
    }

    fn c(text: &str) -> CString {
        CString::new(text).unwrap_or_default()
    }

    /// A tree of mounts taken aside, to be put somewhere else.
    fn take(path: &str) -> Result<libc::c_int, i32> {
        // SAFETY: a valid C string; the call makes a copy no one sees yet.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_open_tree,
                libc::AT_FDCWD,
                c(path).as_ptr(),
                OPEN_TREE_CLONE | AT_RECURSIVE | libc::O_CLOEXEC as libc::c_uint,
            )
        };
        libc::c_int::try_from(fd)
            .ok()
            .filter(|fd| *fd >= 0)
            .ok_or_else(|| failed(path))
    }

    /// Puts a tree taken aside at `to`; whether there is anything there.
    fn put(tree: libc::c_int, to: &str) -> Result<bool, i32> {
        // SAFETY: a tree taken aside, and a valid C string.
        let moved = unsafe {
            libc::syscall(
                libc::SYS_move_mount,
                tree,
                c"".as_ptr(),
                libc::AT_FDCWD,
                c(to).as_ptr(),
                MOVE_MOUNT_F_EMPTY_PATH,
            )
        };
        let nothing = std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT);
        let result = match moved {
            0 => Ok(true),
            _ if nothing => Ok(false),
            _ => Err(failed(to)),
        };
        // SAFETY: ours, and used no more.
        unsafe { libc::close(tree) };
        result
    }

    /// Everything mounted at `path` (or at the tree `fd` when it is empty) and under it,
    /// read-only; no program there gains a privilege, no device there is one.
    fn read_only(fd: libc::c_int, path: &CStr) -> Result<(), i32> {
        hold(fd, path, MOUNT_ATTR_RDONLY)
    }

    /// As [`read_only`], but to write in.
    fn harmless(tree: libc::c_int) -> Result<(), i32> {
        hold(tree, c"", 0)
    }

    fn hold(fd: libc::c_int, path: &CStr, more: u64) -> Result<(), i32> {
        #[repr(C)]
        struct Attr {
            set: u64,
            clear: u64,
            propagation: u64,
            userns: u64,
        }
        let attr = Attr {
            set: more | MOUNT_ATTR_NOSUID | MOUNT_ATTR_NODEV,
            clear: 0,
            propagation: 0,
            userns: 0,
        };
        let empty = if path.is_empty() {
            libc::AT_EMPTY_PATH as libc::c_uint
        } else {
            0
        };
        // SAFETY: the structure the call reads, and its size.
        let done = unsafe {
            libc::syscall(
                libc::SYS_mount_setattr,
                fd,
                path.as_ptr(),
                AT_RECURSIVE | empty,
                &attr as *const Attr,
                size_of::<Attr>(),
            )
        };
        if done == 0 {
            Ok(())
        } else {
            Err(failed("a machine it only reads (Linux 5.12 or later)"))
        }
    }

    fn mount(kind: &CStr, at: &CStr, flags: libc::c_ulong, options: &CStr) -> Result<(), i32> {
        // SAFETY: valid C strings; it acts on the mount namespace of this process.
        let done = unsafe {
            libc::mount(
                kind.as_ptr(),
                at.as_ptr(),
                kind.as_ptr(),
                flags,
                options.as_ptr().cast(),
            )
        };
        if done == 0 {
            Ok(())
        } else {
            Err(failed(&at.to_string_lossy()))
        }
    }

    /// The same user and group inside a new user namespace as outside.
    fn same_user(uid: libc::uid_t, gid: libc::gid_t) -> Result<(), i32> {
        for (file, text) in [
            ("/proc/self/setgroups", "deny".to_owned()),
            ("/proc/self/uid_map", format!("{uid} {uid} 1")),
            ("/proc/self/gid_map", format!("{gid} {gid} 1")),
        ] {
            std::fs::write(file, text).map_err(|_| failed("its user namespace"))?;
        }
        Ok(())
    }

    /// The launcher: what it was told, done; the exit code to end with.
    pub(crate) fn launch(spec: &str) -> i32 {
        // Gone with its agent, whatever stops it.
        // SAFETY: prctl only sets a flag of this process.
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
        let fields: Vec<&str> = spec.split(FIELD).collect();
        let done = match fields[..] {
            [CUT, command] => without_network(command),
            [_, flags, number, hidden, read, write, over, command] => {
                apart(flags, number, [hidden, read, write, over], command)
            }
            _ => {
                eprintln!("runix: what the launcher of a job was told is not read");
                Err(126)
            }
        };
        done.unwrap_or_else(|code| code)
    }

    fn items(field: &str) -> Vec<String> {
        field
            .split(ITEM)
            .filter(|i| !i.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// The words of a command: an empty one is one.
    fn words(command: &str) -> Vec<String> {
        command.split(ITEM).map(str::to_owned).collect()
    }

    /// Brings up the loopback of the network namespace this process has just made. Where it
    /// may not (a container with few capabilities), the command runs without.
    fn loopback() {
        if let Err(why) = crate::egress::linux::loopback_up() {
            eprintln!("runix: the loopback of the job stays down: {why}");
        }
    }

    /// The command alone in a network namespace with nothing but a loopback.
    fn without_network(command: &str) -> Result<i32, i32> {
        let command = words(command);
        // SAFETY: getuid and getgid cannot fail; one thread, which changes its own
        // namespaces.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        // SAFETY: as above.
        if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
            return Err(failed("no network"));
        }
        loopback();
        same_user(uid, gid)?;
        let mut run = Command::new(&command[0]);
        run.args(&command[1..]).env_remove(crate::LAUNCH);
        own(&mut run);
        let error = run.exec();
        eprintln!("runix: {}: {error}", command[0]);
        Err(127)
    }

    /// Makes the namespaces and the view, runs the command, waits for it.
    fn apart(
        flags: &str,
        number: &str,
        [hidden, read, write, over]: [&str; 4],
        command: &str,
    ) -> Result<i32, i32> {
        let (net, filter) = (flags.starts_with('1'), flags.ends_with('1'));
        let command = words(command);
        let cwd = std::env::current_dir().map_err(|_| failed("where it is"))?;
        // While it is still seen: only the agent reads it.
        let mut number = std::fs::File::create(number).map_err(|_| failed("its number"))?;
        // Without the terminal of who started the agent: nothing types in it.
        // SAFETY: open, ioctl and close, on the terminal of this process if it has one.
        unsafe {
            let terminal = libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
            if terminal >= 0 {
                let left = libc::ioctl(terminal, libc::TIOCNOTTY);
                libc::close(terminal);
                if left != 0 {
                    return Err(failed("without a terminal"));
                }
            }
        }
        // SAFETY: getuid, getgid and geteuid cannot fail.
        let (uid, gid, root) = unsafe { (libc::getuid(), libc::getgid(), libc::geteuid() == 0) };
        let mut namespaces = libc::CLONE_NEWNS | libc::CLONE_NEWPID | libc::CLONE_NEWIPC;
        if net {
            namespaces |= libc::CLONE_NEWNET;
        }
        if !root {
            namespaces |= libc::CLONE_NEWUSER;
        }
        // SAFETY: this process has one thread (it has only just started), and unshare
        // changes its namespaces alone.
        if unsafe { libc::unshare(namespaces) } != 0 {
            return Err(failed("namespaces of its own"));
        }
        if net {
            loopback();
        }
        if !root {
            same_user(uid, gid)?;
        }
        // What is mounted here stays here.
        // SAFETY: valid C strings, on the mount namespace this process has just made.
        if unsafe {
            libc::mount(
                std::ptr::null(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            )
        } != 0
        {
            return Err(failed("its mounts"));
        }
        // Each tree is taken before anything is hidden, then put in its place: what
        // hides first, what is seen inside after.
        let mut trees = Vec::new();
        for pair in items(hidden).chunks(2) {
            let [blank, target] = pair else {
                return Err(failed("what it hides"));
            };
            let tree = take(blank)?;
            harmless(tree)?;
            trees.push((tree, target.clone(), true));
        }
        for path in items(read) {
            let tree = take(&path)?;
            read_only(tree, c"")?;
            trees.push((tree, path, false));
        }
        for path in items(write) {
            let tree = take(&path)?;
            harmless(tree)?;
            trees.push((tree, path, false));
        }
        for pair in items(over).chunks(2) {
            let [path, changes] = pair else {
                return Err(failed("what it changes"));
            };
            // Where that cannot be done, it only reads it, as the rest of the machine.
            if let Err(why) = own_changes(path, changes, root) {
                eprintln!("runix: {path} stays read-only for this job: {why}");
                continue;
            }
            let tree = take(path)?;
            harmless(tree)?;
            trees.push((tree, path.clone(), false));
        }
        let mut devices = Vec::new();
        for name in DEVICES {
            devices.push((take(&format!("/dev/{name}"))?, (*name).to_owned()));
        }
        let cards = (0..16).map(|n| format!("nvidia{n}"));
        for name in CARDS.iter().map(|n| (*n).to_owned()).chain(cards) {
            let path = format!("/dev/{name}");
            if std::path::Path::new(&path).exists() {
                devices.push((take(&path)?, name));
            }
        }
        // The rest of the machine, as it is mounted now: only read.
        read_only(libc::AT_FDCWD, c"/")?;
        dev(devices)?;
        for (tree, to, hides) in trees {
            // What was to be hidden and has gone since (the socket of a program that
            // stopped) has nothing left to hide. Were it back during this step, the job
            // would see it, as anything that comes after the job started.
            if !put(tree, &to)? && !hides {
                return Err(gone(&to));
            }
        }
        // The first process of its namespace of processes: it runs the command as its
        // child and waits for it, so that the command is not that first process (which
        // ignores the signals it has no handler for).
        // It waits for its number to be written: from then on, the agent knows when
        // nothing of the command is left, however this launcher ends.
        let (mut written, writes) = std::io::pipe().map_err(|_| failed("its first process"))?;
        // SAFETY: one thread; the child goes on as this program does.
        match unsafe { libc::fork() } {
            -1 => Err(failed("its first process")),
            0 => {
                drop((number, writes));
                // SAFETY: prctl only changes a flag of this process: the job is of the
                // same user, and does not look into this one.
                unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) };
                if written.read_exact(&mut [0]).is_err() {
                    std::process::exit(126);
                }
                drop(written);
                let ended = first(&command, &cwd, filter);
                std::process::exit(ended.unwrap_or_else(|code| code))
            }
            child => {
                // What the agent asks its group is for the command: this launcher ends
                // with it, and all of it with this launcher.
                // SAFETY: it only says what this process does of a signal.
                unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
                let mut writes = writes;
                // On an error the child ends: it never reads what it waits for.
                let known = super::alive(&child.to_string())
                    .is_some_and(|since| write!(number, "{child} {since}").is_ok());
                if known {
                    let _ = writes.write_all(&[0]);
                }
                drop(writes);
                Ok(wait(child))
            }
        }
    }

    /// Mounts over `path` what it holds with the changes of the job, kept in `changes`.
    fn own_changes(path: &str, changes: &str, root: bool) -> std::io::Result<()> {
        // `:` and `,` separate in what is told.
        let said = |path: &str| {
            let mut out = String::new();
            for c in path.chars() {
                if matches!(c, '\\' | ':' | ',') {
                    out.push('\\');
                }
                out.push(c);
            }
            out
        };
        let options = format!(
            "lowerdir={},upperdir={},workdir={}{}",
            said(path),
            said(&format!("{changes}/{UPPER}")),
            said(&format!("{changes}/{WORK}")),
            // What only root may note on a file, another user notes otherwise.
            if root { "" } else { ",userxattr" }
        );
        // SAFETY: valid C strings; it acts on the mount namespace of this process.
        let done = unsafe {
            libc::mount(
                c"overlay".as_ptr(),
                c(path).as_ptr(),
                c"overlay".as_ptr(),
                0,
                c(&options).as_ptr().cast(),
            )
        };
        if done == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// A `/dev` of its own.
    fn dev(devices: Vec<(libc::c_int, String)>) -> Result<(), i32> {
        let io = |done: std::io::Result<()>| done.map_err(|_| failed("a /dev of its own"));
        mount(
            c"tmpfs",
            c"/dev",
            libc::MS_NOSUID | libc::MS_NOEXEC,
            c"mode=755",
        )?;
        for (tree, name) in devices {
            let to = format!("/dev/{name}");
            // SAFETY: a structure the call fills; only its kind is read.
            let folder = unsafe {
                let mut stat: libc::stat = std::mem::zeroed();
                libc::fstat(tree, &mut stat) == 0 && stat.st_mode & libc::S_IFMT == libc::S_IFDIR
            };
            io(if folder {
                std::fs::create_dir(&to)
            } else {
                std::fs::write(&to, b"")
            })?;
            if !put(tree, &to)? {
                return Err(gone(&to));
            }
        }
        for (link, to) in [
            ("/dev/fd", "/proc/self/fd"),
            ("/dev/stdin", "/proc/self/fd/0"),
            ("/dev/stdout", "/proc/self/fd/1"),
            ("/dev/stderr", "/proc/self/fd/2"),
            ("/dev/ptmx", "pts/ptmx"),
        ] {
            io(std::os::unix::fs::symlink(to, link))?;
        }
        io(std::fs::create_dir("/dev/shm"))?;
        io(std::fs::create_dir("/dev/pts"))?;
        mount(
            c"tmpfs",
            c"/dev/shm",
            libc::MS_NOSUID | libc::MS_NODEV,
            c"mode=1777",
        )?;
        mount(
            c"devpts",
            c"/dev/pts",
            libc::MS_NOSUID | libc::MS_NOEXEC,
            c"newinstance,ptmxmode=0666,mode=620",
        )
    }

    /// The agent asked the job to end.
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    extern "C" fn asked(_: libc::c_int) {
        ASKED.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The first process of the namespace: a `/proc` of its own, then the command.
    fn first(command: &[String], cwd: &std::path::Path, filter: bool) -> Result<i32, i32> {
        // Gone with the launcher, whatever happens to it.
        // SAFETY: prctl only sets a flag of this process.
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
        let quiet = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        mount(c"proc", c"/proc", quiet, c"")?;
        // All that is there of the machine, not of a process: only read. Root owns it,
        // and needs no capability to write in some of it (`/proc/scsi/scsi` detaches the
        // disks).
        for entry in std::fs::read_dir("/proc")
            .map_err(|_| failed("/proc"))?
            .flatten()
        {
            let name = entry.file_name();
            let process = name.as_bytes().iter().all(u8::is_ascii_digit);
            // The links lead to the process that follows them.
            if process || entry.file_type().map_or(true, |t| t.is_symlink()) {
                continue;
            }
            let path = format!("/proc/{}", name.to_string_lossy());
            let tree = take(&path)?;
            read_only(tree, c"")?;
            if !put(tree, &path)? {
                return Err(gone(&path));
            }
        }
        // Where it was, as it is now: its workspace, shown again.
        if std::env::set_current_dir(cwd).is_err() {
            return Err(failed(&cwd.display().to_string()));
        }
        // What it started may take longer to end than the command: the shell goes first.
        // The command itself has the usual answer to this signal: `exec` gives it back.
        // SAFETY: a handler that only stores a flag.
        unsafe {
            let handler = asked as extern "C" fn(libc::c_int);
            libc::signal(libc::SIGTERM, handler as libc::sighandler_t);
        }
        let mut result = None;
        // SAFETY: one thread; the child goes on as this program does.
        match unsafe { libc::fork() } {
            -1 => Err(failed("its command")),
            0 => Err(run(command, filter)),
            // What its command leaves behind becomes its own: waited for, until the
            // command itself ends; asked to end, until nothing is left. The rest ends with
            // this process.
            child => loop {
                let mut status = 0;
                // SAFETY: waitpid writes the status it is given.
                let ended = unsafe { libc::waitpid(-1, &mut status, 0) };
                let asked = || ASKED.load(std::sync::atomic::Ordering::Relaxed);
                if ended == child {
                    // Asked with it, a moment later perhaps.
                    if libc::WIFSIGNALED(status) && !asked() {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    if !asked() {
                        return Ok(code(status));
                    }
                    result = Some(code(status));
                }
                if ended < 0
                    && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    return result.ok_or(126);
                }
            },
        }
    }

    /// What a job of root keeps: to give files to another user, and to change those it
    /// gave. `tar` does so when root runs it, and it may only write in what is its own.
    /// (`CAP_CHOWN`, `CAP_FOWNER`, `CAP_FSETID`.)
    const OF_ROOT: u32 = 1 | 1 << 3 | 1 << 4;

    /// Without any privilege, nor any to gain: no capability in any of its sets
    /// (but [`OF_ROOT`]), none that a program of root, or with capabilities, would give
    /// back.
    fn unprivileged(kept: u32) -> std::io::Result<()> {
        #[repr(C)]
        struct Header {
            version: u32,
            pid: libc::c_int,
        }
        // The version with sets of 64 bits, in two halves.
        const VERSION: u32 = 0x2008_0522;
        let error = std::io::Error::last_os_error;
        // SAFETY: prctl and capset, on this process, with the structures they read.
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(error());
            }
            // Up to the last one this kernel knows: beyond, the call says so.
            for capability in 0..64 {
                if capability < 32 && kept & 1 << capability != 0 {
                    continue;
                }
                if libc::prctl(libc::PR_CAPBSET_DROP, capability, 0, 0, 0) != 0 {
                    if error().raw_os_error() == Some(libc::EINVAL) {
                        break;
                    }
                    return Err(error());
                }
            }
            libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL,
                0,
                0,
                0,
            );
            let header = Header {
                version: VERSION,
                pid: 0,
            };
            // Effective, permitted, inheritable; then their other halves.
            let sets = [kept, kept, 0, 0, 0, 0u32];
            if libc::syscall(libc::SYS_capset, &header as *const Header, sets.as_ptr()) != 0 {
                return Err(error());
            }
        }
        Ok(())
    }

    /// Gives the command the variables of its job, under their own names, after those of
    /// the agent.
    fn own(run: &mut Command) {
        for (name, value) in std::env::vars_os() {
            if let Some(own) = name.as_bytes().strip_prefix(GIVEN.as_bytes()) {
                run.env_remove(&name)
                    .env(std::ffi::OsStr::from_bytes(own), value);
            }
        }
    }

    /// The command itself, in place of this process; the code to end with when it could
    /// not be run.
    fn run(command: &[String], filter: bool) -> i32 {
        let mut run = Command::new(&command[0]);
        run.args(&command[1..]).env_remove(crate::LAUNCH);
        own(&mut run);
        // SAFETY: async-signal-safe calls, in a process of one thread besides.
        unsafe {
            let kept = if libc::geteuid() == 0 { OF_ROOT } else { 0 };
            run.pre_exec(move || unprivileged(kept));
        }
        if filter {
            crate::seccomp::apply(&mut run);
        }
        let error = run.exec();
        eprintln!("runix: {}: {error}", command[0]);
        127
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

/// The homes of the user of this process: the one `HOME` says, and the one the system
/// has for it, those that are there (none for the user of a service made without one).
/// Neither said: an error, there is no telling where its credentials are.
#[cfg(unix)]
pub fn homes() -> Result<Vec<PathBuf>, String> {
    use std::os::unix::ffi::OsStringExt;
    let mut homes = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        homes.push(PathBuf::from(home));
    }
    // SAFETY: getpwuid_r writes in the structure and the buffer it is given; its
    // strings are read before they go.
    unsafe {
        let mut user: libc::passwd = std::mem::zeroed();
        let mut found = std::ptr::null_mut();
        let mut text = vec![0; 16_384];
        if libc::getpwuid_r(
            libc::geteuid(),
            &mut user,
            text.as_mut_ptr(),
            text.len(),
            &mut found,
        ) == 0
            && !found.is_null()
            && !user.pw_dir.is_null()
        {
            let home = std::ffi::CStr::from_ptr(user.pw_dir).to_bytes().to_vec();
            let home = PathBuf::from(std::ffi::OsString::from_vec(home));
            if !homes.contains(&home) {
                homes.push(home);
            }
        }
    }
    if homes.is_empty() {
        return Err("the home of its user is not known (HOME)".into());
    }
    // `/` or a folder that is not there is the home of a user without one.
    homes.retain(|h| h.is_absolute() && h.parent().is_some() && h.is_dir());
    Ok(homes)
}

#[cfg(not(unix))]
pub fn homes() -> Result<Vec<PathBuf>, String> {
    Err("only on Linux and macOS".into())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A machine in small: a home with a key and a tool, the folder of an agent in it.
    fn machine(test: &str) -> (Folder, View) {
        let root = std::env::temp_dir().join(format!("runix-view-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["home/.ssh", "home/tools/bin", "home/ci/work", "scratch"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("home/.ssh/id"), "KEY").unwrap();
        let view = View {
            hide: vec![root.join("home"), root.join("home/ci/work")],
            read: vec![root.join("home/tools/bin"), root.join("home/not-there")],
            home: Some(root.join("home")),
            scratch: Some(root.join("scratch")),
            ..View::default()
        };
        (Folder(root), view)
    }

    #[test]
    fn what_would_show_something_hidden_stays_hidden() {
        let (root, mut view) = machine("shown");
        // A `PATH` that names the home, or the folder above the one of the agent.
        view.read.push(root.0.join("home"));
        view.read.push(root.0.join("home/ci"));
        view.read.push(root.0.clone());
        let apart = Apart::new("shown", &view).unwrap();
        assert_eq!(apart.read, [root.0.join("home/tools/bin")]);
        assert_eq!(apart.hidden.len(), 1);
        // The empty ones are for the agent alone.
        let mode = std::fs::metadata(&apart.root).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let kept = apart.root.clone();
        drop(apart);
        assert!(!kept.exists());
        // The whole machine is never hidden, nor half of it by mistake.
        view.hide.push("/".into());
        assert!(Apart::new("shown", &view).is_err());
    }

    #[test]
    fn a_script_is_never_written_through_what_the_job_left_there() {
        let (root, view) = machine("script");
        let apart = Apart::new("script", &view).unwrap();
        let blank = apart.hidden[0].0.clone();
        let script = root.0.join("home/steps/step.sh");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "echo a step").unwrap();
        let (key, keys) = (root.0.join("home/.ssh/id"), root.0.join("home/.ssh"));
        // A link where the script goes, then one where its folder goes.
        std::fs::create_dir_all(blank.join("steps")).unwrap();
        symlink(&key, blank.join("steps/step.sh")).unwrap();
        apart.allow(&script).unwrap();
        let copy = blank.join("steps/step.sh");
        assert!(copy.symlink_metadata().unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "echo a step");
        std::fs::remove_dir_all(blank.join("steps")).unwrap();
        symlink(&keys, blank.join("steps")).unwrap();
        apart.allow(&script).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "echo a step");
        assert_eq!(std::fs::read_to_string(&key).unwrap(), "KEY");
        assert_eq!(std::fs::read_dir(&keys).unwrap().count(), 1);
    }

    #[test]
    fn the_job_gets_no_credential_of_the_environment_of_its_agent() {
        for name in ["PATH", "LC_ALL", "HTTPS_PROXY", "SSL_CERT_FILE"] {
            assert!(kept(name), "{name}");
        }
        for name in [
            "RUNIX_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "SSH_AUTH_SOCK",
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
            "LD_PRELOAD",
        ] {
            assert!(!kept(name), "{name}");
        }
    }
}
