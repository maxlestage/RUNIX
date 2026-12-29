//! Runs one command in the shell of the machine, line by line, within a deadline.

use std::io::Write;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use crate::ending::Ending;
use crate::{Output, Stream};

/// How a command ended.
pub enum End {
    Exited(i32),
    /// Stopped by this signal.
    Killed(i32),
    TimedOut,
    /// Stopped because the job was cancelled.
    Cancelled,
    /// It could not start.
    Error(String),
}

/// `signal 11 (SIGSEGV)`.
pub fn signal(number: i32) -> String {
    #[cfg(unix)]
    let named = [
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
        (libc::SIGQUIT, "SIGQUIT"),
        (libc::SIGILL, "SIGILL"),
        (libc::SIGTRAP, "SIGTRAP"),
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGKILL, "SIGKILL"),
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGPIPE, "SIGPIPE"),
        (libc::SIGALRM, "SIGALRM"),
        (libc::SIGTERM, "SIGTERM"),
        (libc::SIGXCPU, "SIGXCPU"),
        (libc::SIGXFSZ, "SIGXFSZ"),
        (libc::SIGSYS, "SIGSYS"),
    ]
    .iter()
    .find(|(n, _)| *n == number)
    .map(|(_, name)| format!(" ({name})"))
    .unwrap_or_default();
    // Windows has none.
    #[cfg(not(unix))]
    let named = String::new();
    format!("signal {number}{named}")
}

/// The shell a step runs in (`shell:` of its job).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Sh,
    Bash,
    /// PowerShell 7.
    Pwsh,
    /// Windows PowerShell (5.1).
    PowerShell,
    Cmd,
}

impl Shell {
    /// The shell a job names (one of `runix_workflow::model::SHELLS`).
    pub fn named(name: &str) -> Option<Shell> {
        Some(match name {
            "sh" => Shell::Sh,
            "bash" => Shell::Bash,
            "pwsh" => Shell::Pwsh,
            "powershell" => Shell::PowerShell,
            "cmd" => Shell::Cmd,
            _ => return None,
        })
    }

    /// The shell of this machine, for a job that names none: `sh`; on Windows,
    /// PowerShell 7 when it is installed, else Windows PowerShell, which every Windows
    /// has (as GitHub Actions does).
    pub fn here() -> Shell {
        if !cfg!(windows) {
            Shell::Sh
        } else if on_path("pwsh") {
            Shell::Pwsh
        } else {
            Shell::PowerShell
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Shell::Sh => "sh",
            Shell::Bash => "bash",
            Shell::Pwsh => "pwsh",
            Shell::PowerShell => "powershell",
            Shell::Cmd => "cmd",
        }
    }

    /// The options that make it stop at the first command that fails: of a step of several
    /// lines, tests that fail are never hidden by what comes after them. In `bash`, a
    /// command that fails in the middle of a pipe too, which `sh` cannot say everywhere.
    pub(crate) fn strict(self) -> &'static [&'static str] {
        match self {
            Shell::Sh => &["-e"],
            Shell::Bash => &["-e", "-o", "pipefail"],
            Shell::Pwsh | Shell::PowerShell | Shell::Cmd => &[],
        }
    }

    /// The program and its arguments that run `command`, and the script it is
    /// written to when this shell reads one from a file (removed when dropped).
    ///
    /// `sh` and `bash` stop at the first command that fails ([`Shell::strict`]).
    /// PowerShell stops at the first error (`$ErrorActionPreference = 'Stop'`) and
    /// ends with the exit code of the last program it ran, so that a program that
    /// fails fails the step; `cmd` ends with the exit code of its last command.
    pub fn program(self, command: &str) -> std::io::Result<(Vec<String>, Option<Script>)> {
        let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        Ok(match self {
            Shell::Sh | Shell::Bash => {
                let mut args = owned(&[self.name()]);
                args.extend(owned(self.strict()));
                args.extend(owned(&["-c", command]));
                (args, None)
            }
            Shell::Pwsh | Shell::PowerShell => {
                // A BOM, or Windows PowerShell reads the file in the code page of
                // the machine.
                let script = Script::write(
                    "ps1",
                    &format!(
                        "\u{feff}$ErrorActionPreference = 'Stop'\n{LOCATION}\n{command}\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) {{ exit $LASTEXITCODE }}\n"
                    ),
                )?;
                let mut args = owned(&[self.name(), "-NoLogo", "-NoProfile", "-NonInteractive"]);
                if cfg!(windows) {
                    args.extend(owned(&["-ExecutionPolicy", "Bypass"]));
                }
                args.push("-File".into());
                args.push(script.0.display().to_string());
                (args, Some(script))
            }
            Shell::Cmd => {
                let script = Script::write(
                    "cmd",
                    &format!(
                        "@echo off\r\n{}\r\n",
                        command.lines().collect::<Vec<_>>().join("\r\n")
                    ),
                )?;
                let mut args = owned(&["cmd", "/D", "/E:ON", "/V:OFF", "/C", "call"]);
                args.push(script.0.display().to_string());
                (args, Some(script))
            }
        })
    }
}

/// PowerShell in the folder of its process: where it could not read the folders above
/// it (an AppContainer, on Windows), it starts at the root of the drive instead.
const LOCATION: &str = "if ((Get-Location).ProviderPath -ne [Environment]::CurrentDirectory) { try { Set-Location -LiteralPath ([Environment]::CurrentDirectory) } catch { Write-Warning \"runix: its folder: $_\" } }";

/// Whether a program of this name is in the `PATH`.
pub fn on_path(program: &str) -> bool {
    let file = if cfg!(windows) {
        format!("{program}.exe")
    } else {
        program.to_owned()
    };
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(&file).is_file()))
}

/// The script of a step, in the temporary folder of the machine, removed when dropped.
pub struct Script(std::path::PathBuf);

impl Script {
    fn write(extension: &str, text: &str) -> std::io::Result<Script> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "runix-step-{}-{}.{extension}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, text)?;
        Ok(Script(path))
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The command that runs `command` in `shell`, in the sandbox of the job when it has
/// one (its script given to it: on Windows, its AppContainer reads it).
fn prepare(
    shell: Shell,
    command: &str,
    sandbox: Option<&runix_sandbox::Sandbox>,
) -> Result<(Command, Option<Script>), End> {
    let (args, script) = shell
        .program(command)
        .map_err(|e| End::Error(format!("its script: {e}")))?;
    let rest: Vec<&str> = args[1..].iter().map(String::as_str).collect();
    if let (Some(sandbox), Some(script)) = (sandbox, &script) {
        sandbox
            .allow(&script.0)
            .map_err(|e| End::Error(format!("its script: {e}")))?;
    }
    let mut cmd = match sandbox {
        Some(sandbox) => sandbox.command(&args[0], &rest),
        _ => {
            let mut c = Command::new(&args[0]);
            c.args(&rest);
            c
        }
    };
    own_variables(&mut cmd);
    // PowerShell 7 finds its own modules by itself.
    if cfg!(windows)
        && shell != Shell::Pwsh
        && let Ok(folders) = std::env::var("PSModulePath")
    {
        cmd.env("PSModulePath", modules(&folders));
    }
    with_its_runner(&mut cmd);
    Ok((cmd, script))
}

/// The folders of modules (`PSModulePath`) without those of PowerShell 7: whoever runs the
/// job from one hands them down, and Windows PowerShell, which looks there first, then has
/// no `Get-FileHash` any more.
fn modules(folders: &str) -> String {
    let of_7 = |folder: &str| {
        (folder.split(['\\', '/'])).any(|part| part.eq_ignore_ascii_case("PowerShell"))
    };
    let own: Vec<&str> = folders.split(';').filter(|f| !of_7(f)).collect();
    own.join(";")
}

/// The variables of RUNIX of whoever runs the job (`RUNIX_TOKEN`, the token of its
/// server, first of all) are its own: a command of a job does not inherit them. It has
/// those the executor gives it (`RUNIX_JOB`, `RUNIX_WORKSPACE`…), set after this.
fn own_variables(cmd: &mut Command) {
    let inherited: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| name.to_string_lossy().starts_with("RUNIX_"))
        // What the sandbox itself set on the command stays.
        .filter(|name| !cmd.get_envs().any(|(set, _)| set == name.as_os_str()))
        .collect();
    for name in inherited {
        cmd.env_remove(name);
    }
}

/// A command of a job ends with what runs it (Linux): when the agent is killed, the
/// command gets `SIGKILL` at once. For a job kept apart, that is the whole job: its
/// launcher ends, and its namespace of processes with it. Otherwise only the command
/// itself: what it started runs on, until the next agent that starts on the machine
/// finds it ([`crate::leftovers`]).
#[cfg(target_os = "linux")]
fn with_its_runner(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: prctl is async-signal-safe and only sets a flag of the process to be.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn with_its_runner(_: &mut Command) {}

/// The most kept of a line: what a tool writes without ever ending its line (a bundle, a
/// file in base64) would fill the memory of the agent, then be refused by the server.
const LONGEST: usize = 256 << 10;

/// How long what a command started may still write once it has ended: it keeps the
/// output open (a server, a daemon), and the step does not wait for it to end.
const DRAIN: Duration = Duration::from_secs(5);

/// A line a command wrote, and the bytes of it that were not kept.
struct Printed {
    stream: Stream,
    text: String,
    over: u64,
}

/// Sends every line of `reader` to `to`. Once nobody takes them any more, reads on to the
/// end all the same: what still writes there would be stopped by it.
/// A line written over itself (`\r`: a progress bar) is as it was last, as a terminal ends
/// up showing it.
fn forward(reader: impl Read, stream: Stream, to: &SyncSender<Printed>) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut over = 0;
    let mut back = false;
    let mut heard = true;
    let mut send = |line: &mut Vec<u8>, over: &mut u64| {
        if *over > 0 {
            // Not in the middle of a character.
            let whole = match std::str::from_utf8(line) {
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                _ => line.len(),
            };
            *over += (line.len() - whole) as u64;
            line.truncate(whole);
        }
        if heard {
            let text = String::from_utf8_lossy(line).into_owned();
            let over = *over;
            heard = to.send(Printed { stream, text, over }).is_ok();
        }
        line.clear();
        *over = 0;
    };
    loop {
        let read = match reader.fill_buf() {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => &[],
        };
        if read.is_empty() {
            if !line.is_empty() {
                send(&mut line, &mut over);
            }
            return;
        }
        let end = read.iter().position(|b| *b == b'\n');
        let more = &read[..end.unwrap_or(read.len())];
        for (n, part) in more.split(|b| *b == b'\r').enumerate() {
            back |= n > 0;
            if part.is_empty() {
                continue;
            }
            if std::mem::take(&mut back) {
                line.clear();
                over = 0;
            }
            let kept = part.len().min(LONGEST - line.len());
            line.extend_from_slice(&part[..kept]);
            over += (part.len() - kept) as u64;
        }
        let used = more.len() + usize::from(end.is_some());
        reader.consume(used);
        if end.is_some() {
            back = false;
            send(&mut line, &mut over);
        }
    }
}

/// Writes in the output what comes from [`forward`], until its end or `until`, once that
/// is known; whether the end came.
/// The errors it writes are kept in `heard` too, when it is given.
fn show(
    printed: &Receiver<Printed>,
    output: &Output,
    until: &Mutex<Option<Instant>>,
    heard: Option<&Mutex<String>>,
) -> bool {
    loop {
        match printed.recv_timeout(Duration::from_millis(50)) {
            Ok(Printed { stream, text, over }) => {
                let text = if over > 0 {
                    let kept = output.masks.whole(&text);
                    let all = text.len() as u64 + over;
                    format!("{kept}… (a line of {all} bytes: its end is not kept)")
                } else {
                    text
                };
                output.line(stream, &text);
                if stream == Stream::Stderr
                    && let Some(Ok(mut heard)) = heard.map(Mutex::lock)
                    && heard.len() < LONGEST
                {
                    heard.push_str(&text);
                    heard.push('\n');
                }
            }
            Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let until = until.lock().map_or(None, |until| *until);
        if until.is_some_and(|at| Instant::now() >= at) {
            return false;
        }
    }
}

/// How long the programs of a job that is cancelled, or out of time, have to end by
/// themselves once they are asked to: Terraform gives back the lock of its state, a test
/// removes what it made.
pub(crate) const GRACE: Duration = Duration::from_secs(10);

/// How many things of this process run jobs, and look at whether they must stop.
static RUNS: AtomicUsize = AtomicUsize::new(0);
/// The programs of the jobs that end are not waited for any more.
static HURRY: AtomicBool = AtomicBool::new(false);

/// Something runs jobs, as long as this lives: what tells the program to end is for them
/// first.
#[derive(Debug)]
pub struct Runs(());

impl Runs {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Runs {
        RUNS.fetch_add(1, Ordering::Relaxed);
        Runs(())
    }
}

impl Drop for Runs {
    fn drop(&mut self) {
        RUNS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Whether something runs jobs ([`Runs`]); may be called from the handler of a signal.
pub fn runs_jobs() -> bool {
    RUNS.load(Ordering::Relaxed) > 0
}

/// No program asked to end is waited for any more; false when it was said before. May be
/// called from the handler of a signal.
pub fn hurry() -> bool {
    !HURRY.swap(true, Ordering::Relaxed)
}

pub(crate) fn hurried() -> bool {
    HURRY.load(Ordering::Relaxed)
}

/// How a command is asked to end, before it is stopped.
#[derive(Clone, Copy)]
pub(crate) enum Asked<'a> {
    /// It is not: one of RUNIX, that has nothing to put in order.
    No,
    /// All that is in its process group is, by `SIGTERM`; on Windows nothing can be.
    Group,
    /// By this, that comes back once nothing of it runs, after [`GRACE`] at most: whether
    /// it had to stop some of it.
    By(&'a dyn Fn() -> bool),
}

/// Asks the command to end, and waits for it as long as it may take: what it consumed, and
/// whether some of it had to be stopped.
fn finish(child: &mut std::process::Child, asked: Asked) -> (Consumed, bool) {
    let mut consumed = None;
    let mut ended = false;
    let mut over = |child: &mut std::process::Child, ended: &mut bool| {
        if !*ended && let Ok(Some((_, of_it))) = reap(child, false) {
            consumed = of_it;
            *ended = true;
        }
        *ended
    };
    let forced = match asked {
        Asked::No => true,
        Asked::Group => {
            let group = child.id();
            let began = Instant::now();
            // What it started may take longer than the shell that waits for it.
            let left = |ended: bool| !ended || runix_sandbox::runs_in(group);
            let mut runs = runix_sandbox::ask_to_end(group);
            while runs && began.elapsed() < GRACE && !hurried() {
                let ended = over(child, &mut ended);
                runs = left(ended);
                if runs {
                    std::thread::sleep(if ended { LOOK * 5 } else { LOOK });
                }
            }
            left(over(child, &mut ended))
        }
        Asked::By(ask) => {
            let forced = ask();
            let began = Instant::now();
            while !over(child, &mut ended) && began.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(LOOK);
            }
            forced
        }
    };
    if ended {
        // The number of a process that ended may be that of another one: only its group.
        if matches!(asked, Asked::Group) {
            runix_sandbox::stop_group(child.id());
        }
    } else {
        stop(child);
        consumed = reap(child, true).ok().flatten().and_then(|(_, c)| c);
    }
    (consumed, forced && !matches!(asked, Asked::No))
}

/// Stops the command and everything it started.
fn stop(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        // What it started too: its whole tree.
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        // The command leads its own process group: stop the whole group.
        // `kill -KILL -PID` is not read as a group by every `kill`: this form is.
        let _ = Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// Runs a command of `shell` in `workdir`.
pub fn run(
    shell: Shell,
    command: &str,
    workdir: &Path,
    env: &[(String, String)],
    deadline: Option<Instant>,
    output: &Output,
    sandbox: Option<&runix_sandbox::Sandbox>,
) -> End {
    let (mut cmd, _script) = match prepare(shell, command, sandbox) {
        Ok(prepared) => prepared,
        Err(end) => return end,
    };
    cmd.current_dir(workdir);
    given(&mut cmd, env, sandbox);
    if output.plain {
        plain_modes(&mut cmd);
    }
    follow(
        cmd,
        deadline,
        output,
        sandbox,
        None,
        true,
        None,
        Asked::Group,
    )
}

/// What it creates has the usual modes, whatever those of the agent.
#[cfg(unix)]
fn plain_modes(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: umask is async-signal-safe and only changes the process to be.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o022);
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn plain_modes(_: &mut Command) {}

/// Gives a command the variables of its job, under the names its sandbox asks for.
fn given(cmd: &mut Command, env: &[(String, String)], sandbox: Option<&runix_sandbox::Sandbox>) {
    for (name, value) in env {
        match sandbox {
            Some(sandbox) => cmd.env(sandbox.variable(name), value),
            None => cmd.env(name, value),
        };
    }
}

/// What a command reads: the lines a person sends it, as they come.
pub type Input = Mutex<Receiver<String>>;

/// [`run`], fed with `input`: each line is written to the command (and shown in the
/// output); it reads the end when nothing more can come.
pub fn run_fed(
    command: &str,
    workdir: &Path,
    env: &[(String, String)],
    deadline: Option<Instant>,
    output: &Output,
    sandbox: Option<&runix_sandbox::Sandbox>,
    input: &Input,
) -> End {
    let (mut cmd, _script) = match prepare(Shell::Sh, command, sandbox) {
        Ok(prepared) => prepared,
        Err(end) => return end,
    };
    cmd.current_dir(workdir);
    given(&mut cmd, env, sandbox);
    follow(
        cmd,
        deadline,
        output,
        sandbox,
        Some(input),
        true,
        None,
        Asked::Group,
    )
}

/// [`run_command`], fed with `input` (see [`run_fed`]).
pub(crate) fn run_command_fed(
    cmd: Command,
    deadline: Option<Instant>,
    output: &Output,
    input: &Input,
    asked: Asked,
) -> End {
    follow(cmd, deadline, output, None, Some(input), false, None, asked)
}

/// Writes the lines of `input` to `to`, until `done` or nothing more can come.
fn feed(mut to: std::process::ChildStdin, input: &Input, output: &Output, done: &AtomicBool) {
    let Ok(input) = input.lock() else {
        return;
    };
    while !done.load(Ordering::Relaxed) {
        match input.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                output.line(Stream::Runix, &format!("> {line}"));
                if writeln!(to, "{line}").and_then(|()| to.flush()).is_err() {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The end of what it reads.
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Runs a prepared command: its lines go to the output, and it is stopped at the
/// deadline, `asked` first.
pub(crate) fn run_command(
    cmd: Command,
    deadline: Option<Instant>,
    output: &Output,
    asked: Asked,
) -> End {
    follow(cmd, deadline, output, None, None, false, None, asked)
}

/// [`run_command`], and what it wrote of its errors.
pub fn run_command_heard(
    cmd: Command,
    deadline: Option<Instant>,
    output: &Output,
) -> (End, String) {
    let heard = Mutex::new(String::new());
    let end = follow(
        cmd,
        deadline,
        output,
        None,
        None,
        false,
        Some(&heard),
        Asked::No,
    );
    (end, heard.into_inner().unwrap_or_default())
}

/// Runs a command of the agent itself (Git), stopped at the deadline or once `cancel` is
/// set, with what it started: how it ended, and what it wrote of its errors.
pub fn run_quietly(
    mut cmd: Command,
    deadline: Option<Instant>,
    cancel: &AtomicBool,
) -> (End, String) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return (End::Error(e.to_string()), String::new()),
    };
    let (to, printed) = sync_channel(64);
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || forward(err, Stream::Stderr, &to));
    }
    let ended = AtomicBool::new(false);
    let written = Mutex::new(String::new());
    let end = std::thread::scope(|scope| {
        let (written, ended) = (&written, &ended);
        scope.spawn(move || {
            let mut last = None;
            loop {
                match printed.recv_timeout(Duration::from_millis(50)) {
                    Ok(line) => {
                        if let Ok(mut written) = written.lock()
                            && written.len() < LONGEST
                        {
                            written.push_str(&line.text);
                            written.push('\n');
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if ended.load(Ordering::Relaxed)
                    && last.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(1)
                {
                    return;
                }
            }
        });
        let cancelled = || cancel.load(Ordering::Relaxed);
        let (end, _, _) = wait(&mut child, deadline, &cancelled, Asked::No);
        ended.store(true, Ordering::Relaxed);
        end
    });
    let written = written.into_inner().unwrap_or_default();
    (end, written.trim().to_owned())
}

/// Runs a command and reads what it says, stopped at the deadline with what it started:
/// how it ended, its output and its errors, the first `most` bytes of each.
pub fn run_read(mut cmd: Command, deadline: Instant, most: u64) -> (End, Vec<u8>, String) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return (End::Error(e.to_string()), Vec::new(), String::new()),
    };
    fn read(from: Option<impl Read + Send + 'static>, most: u64) -> Receiver<Vec<u8>> {
        let (to, all) = sync_channel(1);
        if let Some(from) = from {
            std::thread::spawn(move || {
                let mut said = Vec::new();
                let _ = from.take(most).read_to_end(&mut said);
                let _ = to.send(said);
            });
        }
        all
    }
    let said = read(child.stdout.take(), most);
    let errors = read(child.stderr.take(), most);
    let (end, _, _) = wait(&mut child, Some(deadline), &|| false, Asked::No);
    // What a program it left behind still holds open is not waited for.
    let all = |of: Receiver<Vec<u8>>| of.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let said = all(said);
    let errors = String::from_utf8_lossy(&all(errors)).trim().to_owned();
    (end, said, errors)
}

/// [`run_command`], its process group followed by the sandbox of the job; what it
/// consumed counted in the usage of the job when it is `measured` (a step on this
/// machine, not a command that drives a container).
#[allow(clippy::too_many_arguments)]
fn follow(
    mut cmd: Command,
    deadline: Option<Instant>,
    output: &Output,
    sandbox: Option<&runix_sandbox::Sandbox>,
    input: Option<&Input>,
    measured: bool,
    heard: Option<&Mutex<String>>,
    asked: Asked,
) -> End {
    // What came before it took all the time there was: asked to end only once started, it
    // could do some of its work.
    if output.cancelled() {
        return End::Cancelled;
    }
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return End::TimedOut;
    }
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        // The system says the same of a program and of a folder that are not there.
        Err(e) => {
            return End::Error(match cmd.get_current_dir() {
                Some(dir) if !dir.is_dir() => format!(
                    "{} is not there any more: a step before removed it",
                    dir.display()
                ),
                _ => e.to_string(),
            });
        }
    };
    if let Some(sandbox) = sandbox {
        sandbox.track(child.id());
    }
    // Windows says what a process consumed with all it started of a Job Object only: that
    // of its sandbox, or one that does nothing else.
    #[cfg(windows)]
    let meter = (measured && sandbox.is_none_or(|s| s.groups().is_none()))
        .then(|| runix_sandbox::Meter::of(child.id()))
        .flatten();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    // Read by threads that are not waited for: a process that left the group of the
    // command may hold its output for ever.
    let (to, printed) = sync_channel(64);
    if let Some(out) = stdout {
        let to = to.clone();
        std::thread::spawn(move || forward(out, Stream::Stdout, &to));
    }
    if let Some(err) = stderr {
        let to = to.clone();
        std::thread::spawn(move || forward(err, Stream::Stderr, &to));
    }
    drop(to);
    let until = Mutex::new(None);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let shown = {
            let until = &until;
            scope.spawn(move || show(&printed, output, until, heard))
        };
        if let (Some(to), Some(input)) = (stdin, input) {
            let done = &done;
            scope.spawn(move || feed(to, input, output, done));
        }
        let (end, usage, forced) = wait(&mut child, deadline, &|| output.cancelled(), asked);
        if forced {
            let when = match hurried() {
                true => "it is not waited for".to_owned(),
                false => format!("it still ran {} s later", GRACE.as_secs()),
            };
            output.line(Stream::Runix, &format!("asked to end, {when}: killed"));
        }
        done.store(true, Ordering::Relaxed);
        let stopped = matches!(end, End::TimedOut | End::Cancelled);
        if let Ok(mut until) = until.lock() {
            let more = if stopped {
                Duration::from_secs(1)
            } else {
                DRAIN
            };
            *until = Some(Instant::now() + more);
        }
        if !shown.join().unwrap_or(true) && !stopped {
            output.line(
                Stream::Runix,
                "the command has ended, and something it started still runs: what it writes from now on is not shown",
            );
        }
        let end = match sandbox.map_or(Ok(()), runix_sandbox::Sandbox::settled) {
            Ok(()) => end,
            Err(e) => End::Error(e),
        };
        #[cfg(windows)]
        let usage = usage.or_else(|| meter.as_ref()?.consumed());
        if measured && let Some((cpu_ms, memory)) = usage {
            output.consumed(cpu_ms, memory);
        }
        end
    })
}

/// What a command consumed: its CPU time (user and system) in milliseconds, and the
/// most memory its largest process held, in bytes; with those of the processes it
/// waited for.
type Consumed = Option<(u64, u64)>;

/// How often a job is looked at while its command runs, for whether it is cancelled.
pub const LOOK: Duration = Duration::from_millis(20);

/// Waits for the command, stopped at the deadline or when the job is cancelled, `asked`
/// first; and whether some of it had to be, though it was.
fn wait(
    child: &mut std::process::Child,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
    asked: Asked,
) -> (End, Consumed, bool) {
    let mut ending = Ending::of(child);
    loop {
        match reap(child, false) {
            Ok(Some((code, consumed))) => {
                return (
                    match code {
                        Ok(code) => End::Exited(code),
                        Err(signal) => End::Killed(signal),
                    },
                    consumed,
                    false,
                );
            }
            Ok(None) => {}
            Err(e) => return (End::Error(e.to_string()), None, false),
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            let (consumed, forced) = finish(child, asked);
            return (End::TimedOut, consumed, forced);
        }
        if cancelled() {
            let (consumed, forced) = finish(child, asked);
            return (End::Cancelled, consumed, forced);
        }
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        ending.wait(left.map_or(LOOK, |left| left.min(LOOK)));
    }
}

/// The end of the command, once it ended (waiting for it when `block`): its exit code
/// (or the signal that stopped it), and what it consumed, from `wait4`.
#[cfg(unix)]
fn reap(
    child: &mut std::process::Child,
    block: bool,
) -> std::io::Result<Option<(Result<i32, i32>, Consumed)>> {
    let pid =
        libc::pid_t::try_from(child.id()).map_err(|_| std::io::Error::other("no such process"))?;
    let mut status: libc::c_int = 0;
    // SAFETY: an all-zero rusage is a valid value of that plain C structure.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let flags = if block { 0 } else { libc::WNOHANG };
    loop {
        // SAFETY: `status` and `usage` are valid for writes; `pid` is our own child,
        // which nothing else reaps (its `Child` is not waited for elsewhere).
        let done = unsafe { libc::wait4(pid, &mut status, flags, &mut usage) };
        if done == 0 {
            return Ok(None);
        }
        if done < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        break;
    }
    let code = if libc::WIFEXITED(status) {
        Ok(libc::WEXITSTATUS(status))
    } else {
        Err(libc::WTERMSIG(status))
    };
    let millis = |t: libc::timeval| {
        u64::try_from(t.tv_sec).unwrap_or(0) * 1000 + u64::try_from(t.tv_usec).unwrap_or(0) / 1000
    };
    let peak = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    // Kilobytes on Linux, bytes on macOS.
    let memory = if cfg!(target_os = "macos") {
        peak
    } else {
        peak * 1024
    };
    Ok(Some((
        code,
        Some((millis(usage.ru_utime) + millis(usage.ru_stime), memory)),
    )))
}

/// The end of the command, once it ended (waiting for it when `block`): its exit code
/// (or the signal that stopped it); what it consumed is not said here, but by the Job Object
/// it is in ([`follow`]).
#[cfg(not(unix))]
fn reap(
    child: &mut std::process::Child,
    block: bool,
) -> std::io::Result<Option<(Result<i32, i32>, Consumed)>> {
    let status = if block {
        Some(child.wait()?)
    } else {
        child.try_wait()?
    };
    Ok(status.map(|s| (s.code().ok_or(0), None)))
}

/// Gives back to the system the memory this process no longer uses. The allocator of glibc
/// keeps it, thread by thread: an agent that once read very large reports would hold more
/// than a gigabyte until it stops, of a machine whose jobs need it.
pub fn give_back_memory() {
    // SAFETY: it takes no pointer, and may be called from any thread at any time.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read by pieces of any size, as a pipe gives them.
    struct Pieces(Vec<u8>, usize);

    impl Read for Pieces {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            let many = self.1.min(self.0.len()).min(into.len());
            into[..many].copy_from_slice(&self.0[..many]);
            self.0.drain(..many);
            Ok(many)
        }
    }

    #[test]
    fn a_line_written_over_itself_is_as_it_was_last() {
        let lines = |text: &[u8], piece: usize| -> Vec<(String, u64)> {
            let (to, from) = std::sync::mpsc::sync_channel(100);
            forward(Pieces(text.to_vec(), piece), Stream::Stdout, &to);
            drop(to);
            from.iter().map(|p| (p.text, p.over)).collect()
        };
        let text = b"one\r\ntwo\r\r\n\n\r 10%\r 50%\r100%\n1%\r2%\r\nafter\r";
        for piece in [1, 2, 3, 7, 1000] {
            let said: Vec<_> = (lines(text, piece).into_iter())
                .map(|(text, _)| text)
                .collect();
            assert_eq!(said, ["one", "two", "", "100%", "2%", "after"], "{piece}");
        }
        // The length of the bar is that of its last state, not of all it was.
        let bar = "[#####]\r".repeat(LONGEST) + "done\n";
        assert_eq!(lines(bar.as_bytes(), 4096), [("done".to_owned(), 0)]);
        let long = "a".repeat(LONGEST + 5) + "\r\n";
        assert_eq!(lines(long.as_bytes(), 4096), [("a".repeat(LONGEST), 5)]);
    }

    #[test]
    fn windows_powershell_is_not_handed_the_modules_of_another() {
        let own = r"C:\Program Files\WindowsPowerShell\Modules;C:\Windows\system32\WindowsPowerShell\v1.0\Modules;D:\ours";
        let all = format!(
            r"C:\Users\zoe\Documents\PowerShell\Modules;C:\Program Files\PowerShell\Modules;c:\program files\powershell\7\Modules;{own}"
        );
        assert_eq!(modules(&all), own);
        assert_eq!(modules(own), own);
    }

    /// Its end seen at the next look, no command that still ran at the first would take less
    /// than the time between them.
    #[cfg(unix)]
    #[test]
    fn a_command_is_over_when_it_ends_not_at_the_next_look() {
        let fastest = (0..200)
            .filter_map(|_| {
                let mut child = Command::new("sleep").arg("0.002").spawn().unwrap();
                let still = AtomicBool::new(false);
                let began = Instant::now();
                let looked = || {
                    still.store(true, Ordering::Relaxed);
                    false
                };
                let (end, consumed, _) = wait(&mut child, None, &looked, Asked::No);
                assert!(matches!(end, End::Exited(0)));
                assert!(consumed.is_some_and(|(_, memory)| memory > 0));
                still.load(Ordering::Relaxed).then(|| began.elapsed())
            })
            .min();
        assert!(fastest.is_some_and(|f| f < LOOK * 3 / 4), "{fastest:?}");
    }

    #[test]
    fn a_line_without_an_end_is_cut_and_the_others_are_whole() {
        let (to, printed) = sync_channel(8);
        let mut text = b"one\r\n\n".to_vec();
        // One byte, then characters of two: the last one kept is cut in half.
        text.push(b'x');
        text.extend("é".repeat(LONGEST).into_bytes());
        text.extend(b"\nlast");
        forward(&text[..], Stream::Stdout, &to);
        drop(to);
        let lines: Vec<Printed> = printed.iter().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!((lines[0].text.as_str(), lines[0].over), ("one", 0));
        assert_eq!((lines[1].text.as_str(), lines[1].over), ("", 0));
        assert_eq!((lines[3].text.as_str(), lines[3].over), ("last", 0));
        assert_eq!(lines[2].text.len(), LONGEST - 1);
        assert_eq!(
            lines[2].text.len() as u64 + lines[2].over,
            1 + 2 * LONGEST as u64
        );
        assert!(lines[2].text.chars().skip(1).all(|c| c == 'é'));
    }
}
