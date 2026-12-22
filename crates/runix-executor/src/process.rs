//! Runs one command in the shell of the machine, line by line, within a deadline.

use std::io::Write;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::{Output, Stream};

/// How a command ended.
pub enum End {
    Exited(i32),
    /// Stopped by a signal.
    Killed,
    TimedOut,
    /// Stopped because the job was cancelled.
    Cancelled,
    /// It could not start.
    Error(String),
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

    /// The program and its arguments that run `command`, and the script it is
    /// written to when this shell reads one from a file (removed when dropped).
    ///
    /// PowerShell stops at the first error (`$ErrorActionPreference = 'Stop'`) and
    /// ends with the exit code of the last program it ran, so that a program that
    /// fails fails the step; `cmd` ends with the exit code of its last command.
    pub fn program(self, command: &str) -> std::io::Result<(Vec<String>, Option<Script>)> {
        let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        Ok(match self {
            Shell::Sh | Shell::Bash => (owned(&[self.name(), "-c", command]), None),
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
    with_its_runner(&mut cmd);
    Ok((cmd, script))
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

/// Sends every line of `reader` to the output.
fn forward(reader: impl Read, stream: Stream, output: &Output) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                output.line(stream, text.trim_end_matches(['\n', '\r']));
            }
        }
    }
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
    follow(cmd, deadline, output, sandbox, None, true)
}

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
    follow(cmd, deadline, output, sandbox, Some(input), true)
}

/// [`run_command`], fed with `input` (see [`run_fed`]).
pub fn run_command_fed(
    cmd: Command,
    deadline: Option<Instant>,
    output: &Output,
    input: &Input,
) -> End {
    follow(cmd, deadline, output, None, Some(input), false)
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
/// deadline.
pub fn run_command(cmd: Command, deadline: Option<Instant>, output: &Output) -> End {
    follow(cmd, deadline, output, None, None, false)
}

/// [`run_command`], its process group followed by the sandbox of the job; what it
/// consumed counted in the usage of the job when it is `measured` (a step on this
/// machine, not a command that drives a container).
fn follow(
    mut cmd: Command,
    deadline: Option<Instant>,
    output: &Output,
    sandbox: Option<&runix_sandbox::Sandbox>,
    input: Option<&Input>,
    measured: bool,
) -> End {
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
        Err(e) => return End::Error(e.to_string()),
    };
    if let Some(sandbox) = sandbox {
        sandbox.track(child.id());
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        if let Some(out) = stdout {
            scope.spawn(|| forward(out, Stream::Stdout, output));
        }
        if let Some(err) = stderr {
            scope.spawn(|| forward(err, Stream::Stderr, output));
        }
        if let (Some(to), Some(input)) = (stdin, input) {
            let done = &done;
            scope.spawn(move || feed(to, input, output, done));
        }
        let (end, usage) = wait(&mut child, deadline, output);
        done.store(true, Ordering::Relaxed);
        let end = match sandbox.map_or(Ok(()), runix_sandbox::Sandbox::settled) {
            Ok(()) => end,
            Err(e) => End::Error(e),
        };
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

/// Waits for the command, stopped at the deadline or when the job is cancelled.
fn wait(
    child: &mut std::process::Child,
    deadline: Option<Instant>,
    output: &Output,
) -> (End, Consumed) {
    loop {
        match reap(child, false) {
            Ok(Some((code, consumed))) => {
                return (
                    match code {
                        Some(code) => End::Exited(code),
                        None => End::Killed,
                    },
                    consumed,
                );
            }
            Ok(None) => {}
            Err(e) => return (End::Error(e.to_string()), None),
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            stop(child);
            let consumed = reap(child, true).ok().flatten().and_then(|(_, c)| c);
            return (End::TimedOut, consumed);
        }
        if output.cancelled() {
            stop(child);
            let consumed = reap(child, true).ok().flatten().and_then(|(_, c)| c);
            return (End::Cancelled, consumed);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The end of the command, once it ended (waiting for it when `block`): its exit code
/// (none when a signal stopped it), and what it consumed, from `wait4`.
#[cfg(unix)]
fn reap(
    child: &mut std::process::Child,
    block: bool,
) -> std::io::Result<Option<(Option<i32>, Consumed)>> {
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
    let code = libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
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
/// (none when a signal stopped it); what it consumed is not measured here.
#[cfg(not(unix))]
fn reap(
    child: &mut std::process::Child,
    block: bool,
) -> std::io::Result<Option<(Option<i32>, Consumed)>> {
    let status = if block {
        Some(child.wait()?)
    } else {
        child.try_wait()?
    };
    Ok(status.map(|s| (s.code(), None)))
}
