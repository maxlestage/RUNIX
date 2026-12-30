//! A job kept apart from the files and the processes of its machine (macOS).
//!
//! macOS has no namespaces: what a job sees of its machine cannot be another view of it,
//! as on Linux ([`crate::view`]). Each of its commands runs under a Seatbelt profile
//! instead (`sandbox-exec`), which the kernel holds it to, whatever it starts and
//! whoever it is, and nothing lifts:
//!
//! - **files**: it changes nothing of the machine but its workspace, a home and a
//!   temporary folder of its own, removed with it, and the temporary folders of the
//!   system, which Apple's tools insist on. What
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

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
pub(crate) use imp::Apart;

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
builds= given=
for argument in "$@"; do
    case $argument in
    -scheme | -xctestrun | -testProductsPath) builds=1 ;;
    -derivedDataPath) given=1 ;;
    esac
done
if [ -n "$builds" ]; then
    set -- "$@" -IDEPackageSupportDisableManifestSandbox=YES \
        -IDEPackageSupportDisablePluginExecutionSandbox=YES
    [ -n "$given" ] || set -- -derivedDataPath "$HOME/Library/Developer/Xcode/DerivedData" "$@"
fi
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
        let everything = "file-read* file-write*";
        rule("deny", "file-write*", "(subpath \"/\")");
        rule("allow", "file-write*", DEVICES);
        rule("deny", "file-read*", r##"(regex #"^/dev/r?disk")"##);
        rule("allow", "file-write*", &below(&self.shared)?);
        rule("deny", everything, &below(&self.hide)?);
        for start in &self.starts {
            // Of the characters a path holds, those that mean something else there.
            let mut pattern = String::from("^");
            for c in start.to_str().unwrap_or_default().chars() {
                if !c.is_alphanumeric() && c != '/' && c != '-' && c != '_' {
                    pattern.push('\\');
                }
                pattern.push(c);
            }
            if start.to_str().is_none() || pattern.contains(['"', '\n']) {
                return Err(format!("{}: not a path a profile can say", start.display()));
            }
            rule("deny", everything, &format!("(regex #\"{pattern}\")"));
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
        rule("allow", "file-read*", &below(&self.read)?);
        rule("allow", everything, &below(&self.write)?);
        rule("deny", everything, &below(&self.never)?);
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

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::DirBuilderExt;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    use super::{Path, PathBuf, Seen, through};
    use crate::view::{View, remove};

    /// What Apple's own tools keep in the temporary folders of the system from one run
    /// to the next, by the start of its name: seen by every job.
    const OF_TOOLS: &[&str] = &[
        "TemporaryItems",
        "clang",
        "org.llvm.",
        "xcrun_db",
        "com.apple.dt.",
        "com.apple.DeveloperTools",
        "com.apple.metal",
    ];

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

    impl Apart {
        pub(crate) fn new(name: &str, view: &View) -> Result<Apart, String> {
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
                    // One whose name cannot be said is one that cannot be named by a
                    // profile either: its folder is then not to be shared.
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
            };
            for folder in ["home", "tmp", "bin"] {
                private(&root.join(folder))?;
            }
            apart.shims()?;
            std::fs::write(root.join("mark"), b"").map_err(|e| e.to_string())?;

            let mut seen = Seen {
                write: vec![root.join("home"), root.join("tmp")],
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
            }
            for path in &view.write {
                let there = real(path).ok_or_else(|| format!("{}: not there", path.display()))?;
                seen.write.push(there);
            }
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
                .arg("-f")
                .arg(self.file(without))
                .arg(program);
            command
        }

        /// Lets the job read `file`, where it is hidden (the script of one of its steps).
        pub(crate) fn allow(&self, file: &Path) -> Result<(), String> {
            self.show(file, |seen| &mut seen.read)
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
            "(deny file-read* file-write* (subpath \"/Users/me\") (subpath \"/Users/me/a \\\"b\\\\c\"))",
            "(deny file-read* file-write* (regex #\"^/private/tmp/a\\.b/runix-\"))",
            "(allow file-read-metadata (literal \"/Users\") (literal \"/Users/me\") (literal \"/Users/me/.cargo\") (literal \"/Users/me/tools\") (literal \"/work\"))",
            "(allow file-read* (literal \"/Users/me/tools/current\"))",
            "(allow file-read* (subpath \"/Users/me/.cargo/bin\"))",
            "(allow file-read* file-write* (subpath \"/work/1\"))",
            "(deny file-read* file-write* (subpath \"/Users/me/Library/Developer/CoreSimulator\"))",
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
        seen.read.push("/a\nb".into());
        assert!(seen.profile(true).is_err());
    }

    #[test]
    fn apples_tools_are_told_where_they_build() {
        let root = std::env::temp_dir().join(format!("runix-shims-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // A name a shell would read its own way.
        let folder = root.join("it's $HOME");
        std::fs::create_dir_all(&folder).unwrap();
        let real = folder.join("real");
        std::fs::write(&real, "#!/bin/sh\nprintf '%s|' \"$@\"\n").unwrap();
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
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(said("xcodebuild", &["-version"]), "-version|");
        let held = "-IDEPackageSupportDisableManifestSandbox=YES|-IDEPackageSupportDisablePluginExecutionSandbox=YES|";
        assert_eq!(
            said("xcodebuild", &["-scheme", "My App", "test"]),
            format!(
                "-derivedDataPath|/a job/Library/Developer/Xcode/DerivedData|-scheme|My App|test|{held}"
            )
        );
        assert_eq!(
            said("xcodebuild", &["-scheme", "A", "-derivedDataPath", "out"]),
            format!("-scheme|A|-derivedDataPath|out|{held}")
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
            hide: vec!["/private/nowhere".into()],
            starts: vec!["/private/tmp/runix-".into()],
            shared: vec!["/private/tmp".into()],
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
