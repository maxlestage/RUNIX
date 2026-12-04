//! Runs one command in the shell of the machine, line by line, within a deadline.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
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

fn shell(command: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    }
}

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

/// Runs a command of the shell in `workdir`.
pub fn run(
    command: &str,
    workdir: &Path,
    env: &[(String, String)],
    deadline: Option<Instant>,
    output: &Output,
    sandbox: Option<&runix_sandbox::Sandbox>,
) -> End {
    let mut cmd = match sandbox {
        Some(sandbox) if !cfg!(windows) => sandbox.command("sh", &["-c", command]),
        _ => shell(command),
    };
    cmd.current_dir(workdir)
        .envs(env.iter().map(|(k, v)| (k, v)));
    follow(cmd, deadline, output, sandbox)
}

/// Runs a prepared command: its lines go to the output, and it is stopped at the
/// deadline.
pub fn run_command(cmd: Command, deadline: Option<Instant>, output: &Output) -> End {
    follow(cmd, deadline, output, None)
}

/// [`run_command`], its process group followed by the sandbox of the job.
fn follow(
    mut cmd: Command,
    deadline: Option<Instant>,
    output: &Output,
    sandbox: Option<&runix_sandbox::Sandbox>,
) -> End {
    cmd.stdin(Stdio::null())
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
    std::thread::scope(|scope| {
        if let Some(out) = stdout {
            scope.spawn(|| forward(out, Stream::Stdout, output));
        }
        if let Some(err) = stderr {
            scope.spawn(|| forward(err, Stream::Stderr, output));
        }
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return match status.code() {
                        Some(code) => End::Exited(code),
                        None => End::Killed,
                    };
                }
                Ok(None) => {}
                Err(e) => return End::Error(e.to_string()),
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                stop(&mut child);
                let _ = child.wait();
                return End::TimedOut;
            }
            if output.cancelled() {
                stop(&mut child);
                let _ = child.wait();
                return End::Cancelled;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })
}
