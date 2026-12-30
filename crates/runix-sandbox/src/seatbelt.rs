//! A job kept apart from the files and the processes of its machine (macOS).
//!
//! macOS has no namespaces: what a job sees of its machine cannot be another view of it,
//! as on Linux ([`crate::view`]). Each of its commands runs under a Seatbelt profile
//! instead (`sandbox-exec`), which the kernel holds it to, whatever it starts and
//! whoever it is, and nothing lifts:
//!
//! - **files**: it changes nothing of the machine but its workspace, a home and a
//!   temporary folder of its own, removed with it, and the temporary folders of the
//!   system, which Apple's tools insist on; what it leaves in `/tmp` and `/var/tmp` is
//!   set aside once no job runs, so that the next one finds these names free. What
//!   [`View::hide`] names (the home of the user, their keychains, the folder of the
//!   agent) is not even seen, nor what was in the temporary folders before it. Its
//!   tools, inside, are still read;
//! - **processes**: it neither signals those of others nor reads what they were started
//!   with. What it leaves running ends with its step ([`Apart::settled`]);
//! - **Apple's tools** look in the home of the user whatever `HOME` says, and start a
//!   sandbox of their own, which macOS refuses inside another. Its `PATH` starts with
//!   an `xcodebuild` and a `swift` that call the real ones, told to keep what they build
//!   in its home and that they are held already ([`SHIMS`]);
//! - **ways out**: it starts nothing through launchd, LaunchServices or Apple events,
//!   which would run outside of its profile, speaks to no socket of the machine (Docker,
//!   the agents of keys), reads neither the clipboard nor the preferences of the
//!   applications. The simulators, whose service runs what it is given as the user, are
//!   there only when the owner of the machine said so ([`View::simulators`]).

// Only macOS runs it: elsewhere, the profile is written by the tests.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[cfg(unix)]
use std::collections::HashSet;
#[cfg(unix)]
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
pub(crate) use imp::{Apart, forget};

/// What a profile is made of.
#[derive(Clone, Debug, Default)]
struct Seen {
    /// Neither read nor written, whatever is below.
    hide: Vec<PathBuf>,
    /// What starts with one of these is hidden too: the folders of RUNIX in the
    /// temporary ones, those to come included.
    starts: Vec<PathBuf>,
    /// The temporary folders of the system, which its tools do not do without.
    shared: Vec<PathBuf>,
    /// What starts with one of these, there, is read and not changed: programs outside
    /// of the sandbox believe it.
    trusted: Vec<PathBuf>,
    /// Hidden above, and read all the same.
    read: Vec<PathBuf>,
    /// The links on the way to those, by their own names.
    links: Vec<PathBuf>,
    /// Read and written.
    write: Vec<PathBuf>,
    /// Hidden whatever is said before.
    never: Vec<PathBuf>,
    simulators: bool,
}

/// The devices anything writes in.
const DEVICES: &str = r##"(literal "/dev/null") (literal "/dev/zero") (literal "/dev/random") (literal "/dev/urandom") (literal "/dev/tty") (literal "/dev/ptmx") (literal "/dev/dtracehelper") (literal "/dev/autofs_nowait") (regex #"^/dev/fd/[0-9]+$") (regex #"^/dev/tty[a-z0-9]*$")"##;

/// The sockets of the system a tool needs: names, logs, and the devices plugged in.
const SOCKETS: &str = r#"(literal "/private/var/run/mDNSResponder") (literal "/private/var/run/syslog") (literal "/private/var/run/usbmuxd") (literal "/private/var/run/systemkeychaincheck.socket")"#;

/// The ways out that are not files, one rule each.
pub(crate) const OUT: &[&str] = &[
    // Another process would do it, outside.
    "(deny job-creation)",
    "(deny lsopen)",
    "(deny appleevent-send)",
    // The processes of others.
    "(deny signal)",
    "(allow signal (target same-sandbox))",
    "(deny process-info-pidinfo)",
    "(allow process-info-pidinfo (target same-sandbox))",
    r#"(deny sysctl-read (sysctl-name "kern.procargs2"))"#,
    // What the person who uses this Mac copies, and what their applications remember.
    r#"(deny mach-lookup (global-name "com.apple.pasteboard.1"))"#,
    "(deny user-preference-write)",
    "(deny user-preference-read)",
    r#"(allow user-preference-read (preference-domain "kCFPreferencesAnyApplication" "com.apple.dt.Xcode" "com.apple.dt.xcodebuild" "com.apple.security"))"#,
];

/// The service that runs what it is given in a simulator, as the user.
pub(crate) const SIMULATORS: &str =
    r#"(deny mach-lookup (global-name "com.apple.CoreSimulator.CoreSimulatorService"))"#;

/// The commands of Apple's tools a job finds first, by their name: `REAL` stands for the
/// real one.
const SHIMS: &[(&str, &str)] = &[
    (
        "xcodebuild",
        r#"#!/bin/sh
# From RUNIX: what this job builds stays in its own home, and the sandbox it is in holds
# the packages of its project too.
builds= given= packages=
for argument in "$@"; do
    case $argument in
    -scheme) builds=1 packages=${packages:-1} ;;
    -resolvePackageDependencies) packages=${packages:-1} ;;
    -xctestrun | -testProductsPath) builds=1 ;;
    -derivedDataPath) given=1 ;;
    -packageCachePath) packages=0 ;;
    esac
done
[ "${packages:-0}" = 0 ] || set -- -packageCachePath "$HOME/Library/Caches/org.swift.swiftpm" "$@"
if [ -n "$builds" ]; then
    set -- "$@" -IDEPackageSupportDisableManifestSandbox=YES \
        -IDEPackageSupportDisablePluginExecutionSandbox=YES
    [ -n "$given" ] || set -- -derivedDataPath "$HOME/Library/Developer/Xcode/DerivedData" "$@"
fi
# It asks the system where the home of its user is, unless it is told this way.
export CFFIXED_USER_HOME="$HOME"
exec REAL "$@"
"#,
    ),
    (
        "swift",
        r#"#!/bin/sh
# From RUNIX: what this job builds stays in its own home, and the sandbox it is in holds
# the packages of its project too.
case ${1-} in
build | test | run | package)
    command=$1
    shift
    own="$HOME/Library/org.swift.swiftpm"
    exec REAL "$command" --disable-sandbox --cache-path "$own/cache" \
        --config-path "$own/configuration" --security-path "$own/security" "$@"
    ;;
esac
exec REAL "$@"
"#,
    ),
];

/// The script that stands for the command `real`, its path as a shell reads it.
fn shim(script: &str, real: &Path) -> Option<String> {
    let real = real.to_str()?.replace('\'', r"'\''");
    Some(script.replace("REAL", &format!("'{real}'")))
}

/// A path in a profile.
fn quoted(path: &Path) -> Result<String, String> {
    match path.to_str() {
        Some(p) if !p.contains(char::is_control) => Ok(format!(
            "\"{}\"",
            p.replace('\\', "\\\\").replace('"', "\\\"")
        )),
        _ => Err(format!("{}: not a path a profile can say", path.display())),
    }
}

/// `path` and all it holds, for each.
fn below(paths: &[PathBuf]) -> Result<String, String> {
    let all: Result<Vec<String>, String> = paths
        .iter()
        .map(|p| Ok(format!("(subpath {})", quoted(p)?)))
        .collect();
    Ok(all?.join(" "))
}

/// The same for what is hidden, whatever its name: one that a profile cannot say is
/// hidden with those that look like it.
fn hidden(paths: &[PathBuf]) -> String {
    let all: Vec<String> = (paths.iter())
        .map(|p| match quoted(p) {
            Ok(path) => format!("(subpath {path})"),
            Err(_) => {
                // Of those characters, only what no usual name holds: one made of them
                // alone would hide all there is beside it.
                const STRANGE: &str = "[^ -~/]+";
                let mut pattern = String::from("^");
                for c in p.to_string_lossy().chars() {
                    match c {
                        '"' => pattern.push('.'),
                        ' '..='~' => said(&mut pattern, c),
                        _ if pattern.ends_with(STRANGE) => {}
                        _ => pattern.push_str(STRANGE),
                    }
                }
                format!("(regex #\"{pattern}(/|$)\")")
            }
        })
        .collect();
    all.join(" ")
}

/// A character of a path in a pattern, where some mean something else.
fn said(pattern: &mut String, c: char) {
    if !c.is_alphanumeric() && c != '/' && c != '-' && c != '_' {
        pattern.push('\\');
    }
    pattern.push(c);
}

/// What starts with `start`, its name in capitals or not: for most disks of a Mac, that is
/// the same file.
fn starting(start: &Path) -> Result<String, String> {
    let mut pattern = String::from("^");
    let text = start.to_str().unwrap_or_default();
    let name = text.rfind('/').map_or(0, |at| at + 1);
    for (at, c) in text.char_indices() {
        if at >= name && c.is_ascii_alphabetic() {
            let _ = write!(
                pattern,
                "[{}{}]",
                c.to_ascii_lowercase(),
                c.to_ascii_uppercase()
            );
        } else {
            said(&mut pattern, c);
        }
    }
    if start.to_str().is_none() || pattern.contains(['"', '\n']) {
        return Err(format!("{}: not a path a profile can say", start.display()));
    }
    Ok(format!("(regex #\"{pattern}\")"))
}

impl Seen {
    /// The profile, `without` network but the loopback, or with it. The last rule that
    /// says something of an operation wins.
    fn profile(&self, without: bool) -> Result<String, String> {
        let mut text = String::from("(version 1)\n(allow default)\n");
        let mut rule = |effect: &str, operations: &str, filters: &str| {
            if !filters.is_empty() {
                let _ = writeln!(text, "({effect} {operations} {filters})");
            }
        };
        // A copy that shares its blocks (`clonefile`) reads without saying so.
        let everything = "file-read* file-write* file-clone";
        rule("deny", "file-write*", "(subpath \"/\")");
        rule("allow", "file-write*", DEVICES);
        rule("deny", "file-read*", r##"(regex #"^/dev/r?disk")"##);
        rule("allow", "file-write*", &below(&self.shared)?);
        // Another name of a file is a way to it: only for those it may change.
        rule("deny", "file-link", "(subpath \"/\")");
        rule("allow", "file-link", &below(&self.shared)?);
        for start in &self.trusted {
            rule("deny", "file-write* file-link", &starting(start)?);
        }
        rule(
            "deny",
            &format!("{everything} file-link"),
            &hidden(&self.hide),
        );
        for start in &self.starts {
            rule(
                "deny",
                &format!("{everything} file-link"),
                &starting(start)?,
            );
        }
        // To go through a folder is to look at it: what is above what it sees.
        let mut above: Vec<&Path> = (self.read.iter().chain(&self.links).chain(&self.write))
            .flat_map(|p| p.ancestors().skip(1))
            .filter(|p| p.parent().is_some())
            .collect();
        above.sort_unstable();
        above.dedup();
        let above: Result<Vec<String>, String> = above
            .into_iter()
            .map(|p| Ok(format!("(literal {})", quoted(p)?)))
            .collect();
        rule("allow", "file-read-metadata", &above?.join(" "));
        let links: Result<Vec<String>, String> = (self.links.iter())
            .map(|p| Ok(format!("(literal {})", quoted(p)?)))
            .collect();
        rule("allow", "file-read*", &links?.join(" "));
        rule("allow", "file-read* file-clone", &below(&self.read)?);
        rule(
            "allow",
            &format!("{everything} file-link"),
            &below(&self.write)?,
        );
        rule(
            "deny",
            &format!("{everything} file-link"),
            &below(&self.never)?,
        );
        for out in OUT {
            text.push_str(out);
            text.push('\n');
        }
        if !self.simulators {
            text.push_str(SIMULATORS);
            text.push('\n');
        }
        if without {
            text.push_str(
                "(deny network*)\n\
                 (allow network-bind (local ip \"localhost:*\"))\n\
                 (allow network-inbound (local ip \"localhost:*\"))\n\
                 (allow network-outbound (remote ip \"localhost:*\"))\n",
            );
        }
        // Reading nothing of a folder does not keep from speaking to a socket in it.
        text.push_str("(deny network-outbound (remote unix-socket))\n");
        let own = below(&self.write)?;
        let _ = writeln!(text, "(allow network-outbound {SOCKETS} {own})");
        if without {
            let _ = writeln!(text, "(allow network-bind network-inbound {own})");
        }
        Ok(text)
    }
}

/// The links `path` goes through, by their own names, and where it ends when there is
/// something there.
fn through(path: &Path) -> (Vec<PathBuf>, Option<PathBuf>) {
    let mut links = Vec::new();
    let mut left: Vec<std::ffi::OsString> = path.iter().rev().map(Into::into).collect();
    let mut at = PathBuf::from("/");
    while let Some(part) = left.pop() {
        match part.to_str() {
            Some("..") => {
                at.pop();
                continue;
            }
            Some("/") => {
                at = PathBuf::from("/");
                continue;
            }
            Some(".") => continue,
            _ => at.push(&part),
        }
        if let Ok(to) = std::fs::read_link(&at) {
            // As many as the system follows: beyond, it leads nowhere.
            if links.len() >= 32 {
                return (links, None);
            }
            links.push(at.clone());
            at.pop();
            left.extend(to.iter().rev().map(std::ffi::OsStr::to_owned));
        }
    }
    let there = at.exists().then_some(at);
    (links, there)
}

/// Before the name of a folder of what jobs left in a temporary one.
const LEFT: &str = "runix-left-";
/// How long it stays there: as long as macOS leaves in `/tmp` what nobody uses.
const FOR: Duration = Duration::from_secs(3 * 24 * 3600);

/// How long what is known of before the jobs holds, for an agent that ended in their
/// middle: beyond, what came since is anybody's.
const HOLDS: Duration = Duration::from_secs(24 * 3600);

/// What was in the folders where scripts write by name before the first of the jobs that
/// run now, and when it was looked at. In a file: the agents of a user share it, and one
/// that was killed leaves it to the next.
#[cfg(unix)]
#[derive(Debug, PartialEq)]
struct Before {
    since: SystemTime,
    paths: HashSet<PathBuf>,
}

#[cfg(unix)]
impl Before {
    fn look(folders: &[PathBuf]) -> Before {
        let since = SystemTime::now();
        let entries = (folders.iter()).filter_map(|f| std::fs::read_dir(f).ok());
        Before {
            since,
            paths: entries.flatten().flatten().map(|e| e.path()).collect(),
        }
    }

    /// Each part ends with a zero, which no path holds.
    fn read(file: &Path) -> Option<Before> {
        use std::os::unix::ffi::OsStringExt;
        let text = std::fs::read(file).ok()?;
        let mut parts = text.strip_suffix(b"\0")?.split(|b| *b == 0);
        let since: u64 = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
        Some(Before {
            since: UNIX_EPOCH + Duration::from_nanos(since),
            paths: parts
                .map(|p| PathBuf::from(OsString::from_vec(p.to_vec())))
                .collect(),
        })
    }

    /// Whether what an agent that was killed left in `file` says nothing any more.
    fn old(file: &Path) -> bool {
        let seen = std::fs::metadata(file).and_then(|m| m.modified()).ok();
        seen.and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age > HOLDS)
    }

    fn write(&self, file: &Path) -> std::io::Result<()> {
        let since = self.since.duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut text = since.as_nanos().to_string().into_bytes();
        text.push(0);
        for path in &self.paths {
            text.extend_from_slice(path.as_os_str().as_encoded_bytes());
            text.push(0);
        }
        let new = file.with_extension(std::process::id().to_string());
        std::fs::write(&new, text)?;
        std::fs::rename(new, file)
    }
}

/// Whether something of `path`, a file or a folder, is used: a process has it open, says
/// `open`, or listens at it. Of a large folder, its first files.
#[cfg(unix)]
fn used(path: &Path, open: &impl Fn(&Path) -> bool) -> bool {
    use std::os::unix::fs::FileTypeExt;
    const LOOKED: usize = 300;
    let mut next = std::collections::VecDeque::from([path.to_owned()]);
    let mut looked = 0;
    while let Some(path) = next.pop_front() {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_socket() {
            if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                return true;
            }
        } else if open(&path) {
            return true;
        }
        looked += 1;
        if looked >= LOOKED {
            return false;
        }
        if meta.is_dir() {
            let entries = std::fs::read_dir(&path).into_iter().flatten().flatten();
            next.extend(entries.take(LOOKED).map(|e| e.path()));
        }
    }
    false
}

/// Sets aside, in a folder of `folder` that jobs do not see, what came there since
/// `before`: of this user, and that is not to `keep`. What was set aside too long ago is
/// removed.
#[cfg(unix)]
fn set_aside(folder: &Path, before: &Before, keep: impl Fn(&Path) -> bool) {
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
    let now = SystemTime::now();
    let seconds = |at: SystemTime| at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    // SAFETY: a system call without arguments, that cannot fail.
    let me = unsafe { libc::geteuid() };
    let left = folder.join(format!("{LEFT}{}-{}", seconds(now), std::process::id()));
    let (mut going, mut listens) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let Ok(meta) = entry.metadata() else { continue };
        if meta.uid() != me {
            continue;
        }
        let known = name.to_str().unwrap_or_default();
        if let Some(when) = known.strip_prefix(LEFT) {
            let when: Option<u64> = when.split('-').next().and_then(|w| w.parse().ok());
            if when.is_some_and(|w| w + FOR.as_secs() < seconds(now)) {
                let _ = crate::view::remove(&path);
            }
            continue;
        }
        // When it was last changed in any way, its name and its dates included: the other
        // dates are what `tar` or `cp -p` says they are.
        let changed = Duration::new(
            u64::try_from(meta.ctime()).unwrap_or(0),
            u32::try_from(meta.ctime_nsec()).unwrap_or(0),
        );
        if before.paths.contains(&path)
            || known.starts_with("runix-")
            || UNIX_EPOCH + changed < before.since
        {
            continue;
        }
        if keep(&path) {
            listens.push(name);
            continue;
        }
        // Nobody answers at a socket that is not to keep.
        if meta.file_type().is_socket() {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        going.push((path, name));
    }
    for (path, name) in going {
        // `x.lock`, beside `x` that is in use.
        let beside = |of: &OsString| {
            let (of, name) = (of.as_encoded_bytes(), name.as_encoded_bytes());
            name.strip_prefix(of).is_some_and(|rest| rest == b".lock")
        };
        if listens.iter().any(beside) {
            continue;
        }
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&left);
        let _ = std::fs::rename(&path, left.join(&name));
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::DirBuilderExt;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use std::time::Instant;

    use super::{Before, Duration, Path, PathBuf, Seen, SystemTime, through};
    use crate::view::{View, remove};

    /// What Apple's own tools keep in the temporary folders of the system from one run
    /// to the next, by the start of its name: seen by every job.
    const OF_TOOLS: &[&str] = &[
        "TemporaryItems",
        XCRUN,
        "com.apple.dt.",
        "com.apple.DeveloperTools",
        "com.apple.metal",
    ];

    /// Where the tools of Xcode are, as `git`, `cc` and the others of `/usr/bin` find
    /// them: those of the agent and of the person who uses this Mac too.
    const XCRUN: &str = "xcrun_db";

    /// Where scripts write by name.
    const NAMED: [&str; 2] = ["/private/tmp", "/private/var/tmp"];

    /// The jobs of this agent that are kept apart now, and the lock that says so to the
    /// other agents of this user: the system lets go of it, however the agent ends.
    static RUNNING: Mutex<(usize, Option<std::fs::File>)> = Mutex::new((0, None));

    /// One of them, until it is dropped.
    #[derive(Debug)]
    struct Turn;

    /// The lock, and what was there [`Before`]: in the temporary folder of the user, where
    /// no job sees them.
    fn kept() -> Option<(PathBuf, PathBuf)> {
        let folder = of_system(libc::_CS_DARWIN_USER_TEMP_DIR)?;
        Some((folder.join("runix-kept.lock"), folder.join("runix-kept")))
    }

    fn lock(path: &Path) -> std::io::Result<std::fs::File> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true).open(path)
    }

    /// The first job of this agent: the lock held with the other agents that have some,
    /// and what was there before all of them.
    fn first() -> Option<std::fs::File> {
        let (lock_file, before) = kept()?;
        let held = lock(&lock_file).ok()?;
        let alone = held.try_lock().is_ok();
        if !alone {
            held.lock_shared().ok()?;
        }
        // Alone, and there is one: it was left by an agent that did not end.
        if (alone && Before::old(&before)) || Before::read(&before).is_none() {
            let _ = Before::look(&NAMED.map(PathBuf::from)).write(&before);
        }
        if alone {
            held.lock_shared().ok()?;
        }
        Some(held)
    }

    /// The last one of this agent has ended: when it is the last of them all, the names
    /// they took are free again.
    fn last() {
        let Some((lock_file, before)) = kept() else {
            return;
        };
        let Ok(held) = lock(&lock_file) else { return };
        if held.try_lock().is_err() {
            return;
        }
        if let Some(was) = Before::read(&before) {
            for folder in NAMED {
                super::set_aside(Path::new(folder), &was, |path| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    OF_TOOLS.iter().any(|tool| name.starts_with(tool)) || super::used(path, &in_use)
                });
            }
        }
        let _ = std::fs::remove_file(&before);
    }

    impl Turn {
        fn take() -> Turn {
            let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
            if running.0 == 0 {
                running.1 = first();
            }
            // Its date is that of the last job that began.
            if let Some((_, before)) = kept() {
                let _ = lock(&before).and_then(|f| f.set_modified(SystemTime::now()));
            }
            running.0 += 1;
            Turn
        }
    }

    impl Drop for Turn {
        fn drop(&mut self) {
            let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
            running.0 -= 1;
            if running.0 == 0 {
                running.1 = None;
                last();
            }
        }
    }

    /// Whether a process has it open, or is in it.
    fn in_use(path: &Path) -> bool {
        /// Of all the processes, and not of those that only watch it.
        const ALL: u32 = 1;
        const NOT_WATCHED: u32 = 2;
        let Ok(path) = CString::new(path.as_os_str().as_encoded_bytes()) else {
            return true;
        };
        let mut pids = [0 as libc::pid_t; 16];
        let bytes = c_int::try_from(std::mem::size_of_val(&pids)).unwrap_or(0);
        // SAFETY: the path ends with a zero, the buffer is valid for the length given.
        let found = unsafe {
            proc_listpidspath(
                ALL,
                0,
                path.as_ptr(),
                NOT_WATCHED,
                pids.as_mut_ptr().cast(),
                bytes,
            )
        };
        found > 0
    }

    /// The profile of one job, made ready; its home, its temporary folder and what it
    /// left there go when it is dropped.
    #[derive(Debug)]
    pub(crate) struct Apart {
        /// Its folder: `home`, `tmp`, its profiles, and `mark`, which it does not see.
        root: PathBuf,
        seen: Mutex<Seen>,
        /// Its `PATH`: that of its agent, after the commands made for it.
        path: std::ffi::OsString,
        rustup: Option<PathBuf>,
        /// Dropped last, once its folder is no more.
        _turn: Turn,
    }

    /// A folder of the system for this user (`_CS_DARWIN_USER_TEMP_DIR`…).
    fn of_system(which: c_int) -> Option<PathBuf> {
        let mut text = vec![0u8; 1024];
        // SAFETY: the buffer is valid for its length.
        let length = unsafe { libc::confstr(which, text.as_mut_ptr().cast(), text.len()) };
        if length < 2 || length > text.len() {
            return None;
        }
        text.truncate(length - 1);
        std::fs::canonicalize(std::ffi::OsString::from_vec(text)).ok()
    }

    unsafe extern "C" {
        /// Whether the sandbox of a process lets it do something: 0 when it does (or
        /// when it has none), 1 when it does not.
        fn sandbox_check(pid: libc::pid_t, operation: *const c_char, kind: c_int, ...) -> c_int;
        fn proc_listallpids(buffer: *mut libc::c_void, size: c_int) -> c_int;
        fn proc_listpidspath(
            kind: u32,
            info: u32,
            path: *const c_char,
            flags: u32,
            buffer: *mut libc::c_void,
            size: c_int,
        ) -> c_int;
    }

    /// Whether `pid` may read `path`; none when there is no telling.
    fn may_read(pid: libc::pid_t, path: &Path) -> Option<bool> {
        /// By a path (1), and without a word in the log of the system.
        const BY_PATH: c_int = 1 | 0x4000_0000;
        let path = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: both strings end with a zero and outlive the call.
        let said =
            unsafe { sandbox_check(pid, c"file-read-data".as_ptr(), BY_PATH, path.as_ptr()) };
        match said {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }

    /// Has Apple's commands (`cc`, `git`, `swift`…) find the real ones, which they keep in a
    /// file ([`XCRUN`]) that a job only reads: for one that is not in it yet, each command of
    /// a job would look again, and complain in its log that it cannot write there.
    fn warm() {
        const AGAIN: Duration = Duration::from_secs(3600);
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let Ok(mut last) = LAST.lock() else { return };
        if last.is_some_and(|at| at.elapsed() < AGAIN) {
            return;
        }
        let quiet = |program: &str, args: &[&str]| {
            let mut command = Command::new(program);
            command.args(args).stdin(Stdio::null());
            command.stdout(Stdio::null()).stderr(Stdio::null());
            command.status().is_ok_and(|status| status.success())
        };
        // Without these tools, `cc` opens a window that offers to install them.
        if quiet("/usr/bin/xcode-select", &["-p"]) {
            for tool in [
                "cc", "c++", "clang", "clang++", "swift", "swiftc", "git", "make", "ld", "ar",
            ] {
                quiet(&format!("/usr/bin/{tool}"), &["--version"]);
                quiet("/usr/bin/xcrun", &[tool, "--version"]);
            }
            for shown in ["--show-sdk-path", "--show-sdk-platform-path"] {
                quiet("/usr/bin/xcrun", &[shown]);
                quiet("/usr/bin/xcrun", &["--sdk", "macosx", shown]);
            }
        }
        *last = Some(Instant::now());
    }

    /// What is added, for the programs of the job whose folder is `root`, to the temporary
    /// folder and to that of caches the system has for its user.
    fn suffix(root: &Path) -> String {
        let name = root.file_name().unwrap_or_default();
        format!("{}-own", name.to_string_lossy())
    }

    /// Removes the folders of the system a job whose folder was `root` had for itself.
    pub(crate) fn forget(root: &Path) {
        for which in [
            libc::_CS_DARWIN_USER_TEMP_DIR,
            libc::_CS_DARWIN_USER_CACHE_DIR,
        ] {
            let own = of_system(which).map(|folder| folder.join(suffix(root)));
            if let Some(own) = own
                && std::fs::symlink_metadata(&own).is_ok_and(|m| m.is_dir())
            {
                let _ = remove(&own);
            }
        }
    }

    impl Apart {
        pub(crate) fn new(name: &str, view: &View) -> Result<Apart, String> {
            warm();
            // Before what is there is looked at, to be hidden.
            let turn = Turn::take();
            let real = |path: &PathBuf| std::fs::canonicalize(path).ok();
            // Those of the system (`T` and `C` in `/var/folders`), and the usual ones.
            let mut shared: Vec<PathBuf> = [
                of_system(libc::_CS_DARWIN_USER_TEMP_DIR),
                of_system(libc::_CS_DARWIN_USER_CACHE_DIR),
                real(&"/tmp".into()),
                real(&"/var/tmp".into()),
            ]
            .into_iter()
            .flatten()
            .collect();
            shared.dedup();
            let mut hide = Vec::new();
            for path in view.hide.iter().filter_map(real) {
                if path.parent().is_none() {
                    return Err(format!("{} is the whole machine", path.display()));
                }
                // A temporary folder: what is in it now is not for this job, what comes
                // after is, but for the folders of RUNIX.
                if !shared.contains(&path) && !hide.contains(&path) {
                    hide.push(path);
                }
            }
            for folder in &shared {
                for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                    let name = entry.file_name();
                    let of_tools = name
                        .to_str()
                        .is_some_and(|n| OF_TOOLS.iter().any(|tool| n.starts_with(tool)));
                    if !of_tools {
                        hide.push(entry.path());
                    }
                }
            }
            let scratch = view.scratch.clone().unwrap_or_else(std::env::temp_dir);
            let scratch = std::fs::canonicalize(&scratch)
                .map_err(|e| format!("{}: {e}", scratch.display()))?;
            let root = scratch.join(format!("runix-apart-{name}"));
            // One an agent stopped without warning left is ours to remove; one we may
            // not remove is someone else's, and never used.
            let _ = remove(&root);
            let private = |path: &Path| {
                (std::fs::DirBuilder::new().mode(0o700).create(path))
                    .map_err(|e| format!("{}: {e}", path.display()))
            };
            private(&root)?;
            let mut apart = Apart {
                root: root.clone(),
                seen: Mutex::default(),
                path: std::env::var_os("PATH").unwrap_or_default(),
                rustup: None,
                _turn: turn,
            };
            forget(&root);
            let mut own_folders = Vec::new();
            for which in [
                libc::_CS_DARWIN_USER_TEMP_DIR,
                libc::_CS_DARWIN_USER_CACHE_DIR,
            ] {
                let Some(folder) = of_system(which) else {
                    continue;
                };
                let own = folder.join(suffix(&root));
                private(&own)?;
                own_folders.push(own);
            }
            for folder in ["home", "tmp", "bin"] {
                private(&root.join(folder))?;
            }
            apart.shims()?;
            std::fs::write(root.join("mark"), b"").map_err(|e| e.to_string())?;

            let mut seen = Seen {
                write: [root.join("home"), root.join("tmp")]
                    .into_iter()
                    .chain(own_folders)
                    .collect(),
                read: vec![root.join("bin")],
                simulators: view.simulators,
                ..Seen::default()
            };
            // Whatever its temporary folder is, its own folders are hidden there.
            let mut around = shared.clone();
            around.push(scratch);
            around.dedup();
            seen.starts = around.iter().map(|f| f.join("runix-")).collect();
            let every: Vec<PathBuf> = hide.iter().chain(&shared).cloned().collect();
            for given in &view.read {
                let (links, there) = through(given);
                seen.links.extend(links);
                let Some(there) = there else { continue };
                // What holds something hidden would show it: it stays hidden.
                if !every.iter().any(|hidden| hidden.starts_with(&there)) {
                    seen.read.push(there);
                }
            }
            // What Xcode looks for in the home of the user whatever `HOME` says.
            if let Some(home) = view.home.as_ref().and_then(real) {
                for known in [
                    "Library/Developer",
                    "Library/Preferences/.GlobalPreferences.plist",
                    "Library/Preferences/com.apple.dt.Xcode.plist",
                    // The keychains searched by name, that of the signing of this job
                    // among them; not what they hold.
                    "Library/Preferences/com.apple.security.plist",
                    "Library/MobileDevice/Provisioning Profiles",
                ] {
                    seen.read.push(home.join(known));
                }
                let simulators = home.join("Library/Developer/CoreSimulator");
                if view.simulators {
                    seen.write.push(simulators);
                    seen.write
                        .push(home.join("Library/Developer/XCTestDevices"));
                    seen.write.push(home.join("Library/Logs/CoreSimulator"));
                } else {
                    seen.never.push(simulators);
                }
                apart.rustup = Some(home.join(".rustup")).filter(|r| r.is_dir());
                // Where Xcode looks for them, told of the home of the job. Those of a job that
                // signs come later.
                for known in [
                    "Library/Developer/Xcode/UserData/Provisioning Profiles",
                    "Library/MobileDevice/Provisioning Profiles",
                    "Library/Developer/Toolchains",
                ] {
                    let link = root.join("home").join(known);
                    link.parent()
                        .map_or(Ok(()), std::fs::create_dir_all)
                        .and_then(|()| std::os::unix::fs::symlink(home.join(known), &link))
                        .map_err(|e| format!("{}: {e}", link.display()))?;
                }
            }
            for path in &view.write {
                let there = real(path).ok_or_else(|| format!("{}: not there", path.display()))?;
                seen.write.push(there);
            }
            seen.trusted = shared.iter().map(|f| f.join(XCRUN)).collect();
            seen.hide = hide;
            seen.shared = shared;
            apart.seen = Mutex::new(seen);
            apart.save()?;
            apart.holds()?;
            Ok(apart)
        }

        /// Writes its profiles, with network and without: read by the next command.
        fn save(&self) -> Result<(), String> {
            let seen = self.seen.lock().map_err(|e| e.to_string())?;
            for without in [false, true] {
                let file = self.file(without);
                std::fs::write(&file, seen.profile(without)?)
                    .map_err(|e| format!("{}: {e}", file.display()))?;
            }
            Ok(())
        }

        /// Makes the commands of [`SHIMS`] this machine has.
        fn shims(&mut self) -> Result<(), String> {
            use std::os::unix::fs::PermissionsExt;
            let bin = self.root.join("bin");
            for (name, script) in super::SHIMS {
                let real = std::env::split_paths(&self.path)
                    .map(|folder| folder.join(name))
                    .find(|file| file.is_absolute() && file.is_file());
                let Some(script) = real.and_then(|real| super::shim(script, &real)) else {
                    continue;
                };
                let file = bin.join(name);
                std::fs::write(&file, script)
                    .and_then(|()| {
                        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
                    })
                    .map_err(|e| format!("{}: {e}", file.display()))?;
            }
            let all = std::iter::once(bin).chain(std::env::split_paths(&self.path));
            self.path = std::env::join_paths(all).map_err(|e| e.to_string())?;
            Ok(())
        }

        /// Its `PATH`.
        pub(crate) fn path(&self) -> &std::ffi::OsStr {
            &self.path
        }

        fn file(&self, without: bool) -> PathBuf {
            self.root
                .join(if without { "without.sb" } else { "with.sb" })
        }

        /// Tried now: macOS takes both profiles, and they hide and show what they say.
        fn holds(&self) -> Result<(), String> {
            for without in [true, false] {
                let out = self
                    .command("/bin/sh", without)
                    .args([
                        "-c",
                        "echo here > \"$HOME/tried\" && echo in; cat \"$1\" && echo seen",
                        "-",
                    ])
                    .arg(self.root.join("mark"))
                    .current_dir("/")
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| format!("sandbox-exec cannot run ({e})"))?;
                let said = String::from_utf8_lossy(&out.stdout);
                if said.trim() != "in" {
                    let why = String::from_utf8_lossy(&out.stderr);
                    let why = why.lines().next().unwrap_or("no reason given");
                    return Err(format!("its profile does not hold ({said:?}): {why}"));
                }
            }
            let _ = std::fs::remove_file(self.root.join("home/tried"));
            Ok(())
        }

        /// `program`, to be given its arguments, under its profile.
        pub(crate) fn command(&self, program: &str, without: bool) -> Command {
            let mut command = Command::new(crate::SANDBOX_EXEC);
            // Of the variables of the agent, those that say nothing of it.
            command.env_clear().envs(
                std::env::vars_os()
                    .filter(|(name, _)| name.to_str().is_some_and(crate::view::kept)),
            );
            if let Some(rustup) = &self.rustup
                && std::env::var_os("RUSTUP_HOME").is_none()
            {
                command.env("RUSTUP_HOME", rustup);
            }
            command
                .env("PATH", &self.path)
                .env("HOME", self.root.join("home"))
                .env("TMPDIR", self.root.join("tmp"))
                // For what asks the system instead (`confstr`): `xcrun`, `mktemp`, `clang`.
                .env("DIRHELPER_USER_DIR_SUFFIX", suffix(&self.root))
                // For what Xcode compiles to read a `Package.swift`.
                .env(
                    "SWIFTPM_MODULECACHE_OVERRIDE",
                    self.root.join("home/Library/Caches/clang/ModuleCache"),
                )
                // Not the one its machine has for all: what is in it is compiled code.
                .env(
                    "CLANG_MODULE_CACHE_PATH",
                    self.root.join("home/Library/Caches/clang/ModuleCache"),
                )
                .arg("-f")
                .arg(self.file(without))
                .arg(program);
            command
        }

        /// Lets the job read `file`, where it is hidden (the script of one of its steps).
        pub(crate) fn allow(&self, file: &Path) -> Result<(), String> {
            self.show(file, |seen| &mut seen.read)
        }

        /// The home it has instead of that of its user.
        pub(crate) fn home(&self) -> PathBuf {
            self.root.join("home")
        }

        /// Lets the job read and write what is in `folder`, made for it.
        pub(crate) fn share(&self, folder: &Path) -> Result<(), String> {
            self.show(folder, |seen| &mut seen.write)
        }

        fn show(
            &self,
            path: &Path,
            list: impl Fn(&mut Seen) -> &mut Vec<PathBuf>,
        ) -> Result<(), String> {
            let Ok(path) = std::fs::canonicalize(path) else {
                return Ok(());
            };
            {
                let mut seen = self.seen.lock().map_err(|e| e.to_string())?;
                let list = list(&mut seen);
                if list.contains(&path) {
                    return Ok(());
                }
                list.push(path);
            }
            self.save()
        }

        /// The processes of this job: those whose sandbox shows them its home, and hides
        /// its mark from them. One without a sandbox reads both; that of another job, or
        /// of an application, neither.
        fn running(&self) -> Vec<libc::pid_t> {
            let mut pids = vec![0 as libc::pid_t; 65_536];
            let bytes = c_int::try_from(std::mem::size_of_val(pids.as_slice())).unwrap_or(0);
            // SAFETY: the buffer is valid for the length given.
            let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
            pids.truncate(usize::try_from(count).unwrap_or(0));
            let (home, mark) = (self.root.join("home"), self.root.join("mark"));
            pids.retain(|pid| {
                *pid > 1
                    && may_read(*pid, &mark) == Some(false)
                    && may_read(*pid, &home) == Some(true)
            });
            pids
        }

        /// Stops what the last command left running, wherever it put itself (a session
        /// of its own), and waits until nothing is left: its workspace is read next. An
        /// error when that does not end.
        pub(crate) fn settled(&self) -> Result<(), String> {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                let left = self.running();
                if left.is_empty() {
                    return Ok(());
                }
                if std::time::Instant::now() > limit {
                    return Err("what its command started does not end".into());
                }
                for pid in left {
                    // SAFETY: a signal to a process of this job, found just now.
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }

    impl Drop for Apart {
        fn drop(&mut self) {
            let _ = self.settled();
            let _ = remove(&self.root);
            forget(&self.root);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_profile_says_what_is_hidden_then_what_is_seen_in_it() {
        let seen = Seen {
            hide: vec!["/Users/me".into(), "/Users/me/a \"b\\c".into()],
            starts: vec!["/private/tmp/a.b/runix-".into()],
            shared: vec!["/private/tmp".into()],
            trusted: vec!["/private/tmp/xcrun_db".into()],
            read: vec!["/Users/me/.cargo/bin".into()],
            links: vec!["/Users/me/tools/current".into()],
            write: vec!["/work/1".into()],
            never: vec!["/Users/me/Library/Developer/CoreSimulator".into()],
            simulators: false,
        };
        let text = seen.profile(false).unwrap();
        let at = |rule: &str| text.find(rule).unwrap_or_else(|| panic!("{rule}:\n{text}"));
        // The last one that says something wins: in this order.
        let order = [
            "(deny file-write* (subpath \"/\"))",
            "(allow file-write* (literal \"/dev/null\")",
            "(allow file-write* (subpath \"/private/tmp\"))",
            "(deny file-link (subpath \"/\"))",
            "(allow file-link (subpath \"/private/tmp\"))",
            "(deny file-write* file-link (regex #\"^/private/tmp/[xX][cC][rR][uU][nN]_[dD][bB]\"))",
            "(deny file-read* file-write* file-clone file-link (subpath \"/Users/me\") (subpath \"/Users/me/a \\\"b\\\\c\"))",
            "(deny file-read* file-write* file-clone file-link (regex #\"^/private/tmp/a\\.b/[rR][uU][nN][iI][xX]-\"))",
            "(allow file-read-metadata (literal \"/Users\") (literal \"/Users/me\") (literal \"/Users/me/.cargo\") (literal \"/Users/me/tools\") (literal \"/work\"))",
            "(allow file-read* (literal \"/Users/me/tools/current\"))",
            "(allow file-read* file-clone (subpath \"/Users/me/.cargo/bin\"))",
            "(allow file-read* file-write* file-clone file-link (subpath \"/work/1\"))",
            "(deny file-read* file-write* file-clone file-link (subpath \"/Users/me/Library/Developer/CoreSimulator\"))",
            "(deny job-creation)",
            "com.apple.CoreSimulator.CoreSimulatorService",
            "(deny network-outbound (remote unix-socket))",
            "(allow network-outbound (literal \"/private/var/run/mDNSResponder\")",
        ]
        .map(at);
        assert!(order.is_sorted(), "{order:?}\n{text}");
        assert!(!text.contains("(deny network*)"), "{text}");
        // Each rule is whole, the paths apart.
        for line in text.lines().filter(|l| !l.contains("a \\\"b")) {
            assert_eq!(
                line.matches('(').count(),
                line.matches(')').count(),
                "{line}"
            );
        }

        let mut seen = seen;
        seen.simulators = true;
        let text = seen.profile(true).unwrap();
        assert!(
            text.contains("(deny network*)\n(allow network-bind (local ip"),
            "{text}"
        );
        assert!(!text.contains("CoreSimulatorService"), "{text}");
        // Left by a job with such a name, it stops no other; a tool with one does.
        seen.hide.push("/private/tmp/a\nb \u{7}.c".into());
        let text = seen.profile(true).unwrap();
        assert!(
            text.contains("(regex #\"^/private/tmp/a[^ -~/]+b\\ [^ -~/]+\\.c(/|$)\")"),
            "{text}"
        );
        seen.read.push("/a\nb".into());
        assert!(seen.profile(true).is_err());
    }

    #[test]
    fn what_jobs_leave_is_set_aside_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("runix-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let write = |name: &str| std::fs::write(root.join(name), name).unwrap();
        write("there");
        let old = root.join(format!("{LEFT}1000-1"));
        std::fs::create_dir(&old).unwrap();
        let mut before = Before::look(std::slice::from_ref(&root));
        // Kept in a file, whatever the names are.
        before.paths.insert(root.join("a\n b"));
        let file = root.join("runix-kept");
        before.write(&file).unwrap();
        assert_eq!(Before::read(&file).unwrap(), before);
        let old_file = std::fs::File::options().write(true).open(&file).unwrap();
        let long_ago = SystemTime::now() - HOLDS - Duration::from_secs(1);
        old_file.set_modified(long_ago).unwrap();
        assert!(Before::old(&file));
        std::fs::write(&file, "12").unwrap();
        assert!(!Before::old(&file));
        assert_eq!(Before::read(&file), None);
        std::fs::remove_file(&file).unwrap();
        // The clock of the files is a little behind.
        before.since -= Duration::from_secs(1);
        write("build.log");
        // As `tar` leaves it: with the date it had.
        let dated = std::fs::File::options()
            .write(true)
            .open(root.join("build.log"));
        dated.unwrap().set_modified(long_ago).unwrap();
        write("used");
        std::fs::create_dir(root.join("folder")).unwrap();
        write("folder/inside");
        std::fs::create_dir(root.join("runix-apart-x")).unwrap();
        let listens = std::os::unix::net::UnixListener::bind(root.join("listens")).unwrap();
        write("listens.lock");
        write("other.lock");
        drop(std::os::unix::net::UnixListener::bind(root.join("left")).unwrap());
        // A program that another test starts at this moment holds it until it runs.
        while std::os::unix::net::UnixStream::connect(root.join("left")).is_ok() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // A folder with one that answers in it, as `tmux` has.
        std::fs::create_dir_all(root.join("tmux/0")).unwrap();
        let inside = std::os::unix::net::UnixListener::bind(root.join("tmux/0/s")).unwrap();
        let keep = |path: &Path| used(path, &|p: &Path| p.ends_with("used"));
        set_aside(&root, &before, keep);
        assert!(!old.exists());
        let mut now: Vec<String> = (std::fs::read_dir(&root).unwrap().flatten())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        now.sort_unstable();
        let aside = now.iter().position(|n| n.starts_with(LEFT)).unwrap();
        let aside = root.join(now.remove(aside));
        assert_eq!(
            now,
            [
                "listens",
                "listens.lock",
                "runix-apart-x",
                "there",
                "tmux",
                "used"
            ]
        );
        assert_eq!(
            std::fs::read_to_string(aside.join("folder/inside")).unwrap(),
            "folder/inside"
        );
        assert!(aside.join("build.log").exists() && aside.join("other.lock").exists());
        // What came before the first of the jobs is not theirs, whoever saw it.
        let later = Before {
            since: SystemTime::now() + FOR,
            paths: HashSet::new(),
        };
        set_aside(&root, &later, |_| false);
        assert!(root.join("there").exists());
        drop((listens, inside));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn apples_tools_are_told_where_they_build() {
        let root = std::env::temp_dir().join(format!("runix-shims-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // A name a shell would read its own way.
        let folder = root.join("it's $HOME");
        std::fs::create_dir_all(&folder).unwrap();
        let real = folder.join("real");
        let text = "#!/bin/sh\n[ \"$CFFIXED_USER_HOME\" = \"$TOLD\" ] && printf '%s|' \"$@\"\n";
        std::fs::write(&real, text).unwrap();
        std::fs::set_permissions(&real, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let said = |name: &str, args: &[&str]| {
            let (_, script) = SHIMS.iter().find(|(n, _)| *n == name).unwrap();
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(shim(script, &real).unwrap())
                .arg(name)
                .args(args)
                .env("HOME", "/a job")
                .env("TOLD", if name == "xcodebuild" { "/a job" } else { "" })
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(said("xcodebuild", &["-version"]), "-version|");
        let cache = "-packageCachePath|/a job/Library/Caches/org.swift.swiftpm|";
        let held = "-IDEPackageSupportDisableManifestSandbox=YES|-IDEPackageSupportDisablePluginExecutionSandbox=YES|";
        assert_eq!(
            said("xcodebuild", &["-scheme", "My App", "test"]),
            format!(
                "-derivedDataPath|/a job/Library/Developer/Xcode/DerivedData|{cache}-scheme|My App|test|{held}"
            )
        );
        assert_eq!(
            said("xcodebuild", &["-scheme", "A", "-derivedDataPath", "out"]),
            format!("{cache}-scheme|A|-derivedDataPath|out|{held}")
        );
        assert_eq!(
            said(
                "xcodebuild",
                &[
                    "-packageCachePath",
                    "own",
                    "-scheme",
                    "A",
                    "-derivedDataPath",
                    "out"
                ]
            ),
            format!("-packageCachePath|own|-scheme|A|-derivedDataPath|out|{held}")
        );
        assert_eq!(
            said("xcodebuild", &["-resolvePackageDependencies"]),
            format!("{cache}-resolvePackageDependencies|")
        );
        assert_eq!(said("swift", &["a file.swift"]), "a file.swift|");
        assert_eq!(
            said("swift", &["test", "--filter", "A B"]),
            "test|--disable-sandbox|--cache-path|/a job/Library/org.swift.swiftpm/cache|--config-path|/a job/Library/org.swift.swiftpm/configuration|--security-path|/a job/Library/org.swift.swiftpm/security|--filter|A B|"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Each rule on its own: all those this macOS refuses are said at once.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_takes_every_rule() {
        let seen = Seen {
            hide: vec!["/private/nowhere".into(), "/private/nowhere/a\nb".into()],
            starts: vec!["/private/tmp/runix-".into()],
            shared: vec!["/private/tmp".into()],
            trusted: vec!["/private/tmp/xcrun_db".into()],
            read: vec!["/private/nowhere/read".into()],
            links: vec!["/private/nowhere/link".into()],
            write: vec!["/private/tmp".into()],
            never: vec!["/private/nowhere/never".into()],
            simulators: false,
        };
        let mut refused = Vec::new();
        for without in [false, true] {
            for rule in seen.profile(without).unwrap().lines().skip(2) {
                let out = std::process::Command::new(crate::SANDBOX_EXEC)
                    .arg("-p")
                    .arg(format!("(version 1)\n(allow default)\n{rule}\n"))
                    .arg("/usr/bin/true")
                    .output()
                    .unwrap();
                if !out.status.success() {
                    let why = String::from_utf8_lossy(&out.stderr).into_owned();
                    refused.push(format!("{rule}: {} {why}", out.status));
                }
            }
        }
        assert!(refused.is_empty(), "{refused:#?}");
    }

    #[test]
    fn the_links_on_the_way_are_told() {
        let root = std::env::temp_dir().join(format!("runix-through-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("versions/1/bin")).unwrap();
        let root = root.canonicalize().unwrap();
        std::os::unix::fs::symlink("versions/1", root.join("current")).unwrap();
        std::os::unix::fs::symlink("loop", root.join("loop")).unwrap();
        assert_eq!(
            through(&root.join("current/bin")),
            (
                vec![root.join("current")],
                Some(root.join("versions/1/bin"))
            )
        );
        assert_eq!(through(&root.join("loop")).1, None);
        assert_eq!(through(&root.join("not-there")), (vec![], None));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
