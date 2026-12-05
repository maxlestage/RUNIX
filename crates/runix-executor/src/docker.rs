//! The Docker executor: the steps of a job run in a new container, destroyed afterwards.
//!
//! `checkout` copies the project into the container, each `run` step is a `docker exec`
//! in `/workspace`, and artifacts are copied out of it. The resources of the job are
//! enforced by Docker: CPUs, memory (without extra swap), processes, and the network.
//! Its disk is what the container writes (its writable layer, the workspace included),
//! measured every [`runix_sandbox::DISK_WATCH`]: beyond the limit, the step that runs
//! is stopped, and the log says so. Docker is driven through its command line.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use runix_workflow::model::{Network, Resources};
use runix_workflow::units::parse_size;

use crate::process::{self, End};
use crate::{Output, Stream};

/// Where the job works, inside its container.
pub const WORKSPACE: &str = "/workspace";

/// The most processes a job may start, whatever its resources say.
const PIDS_LIMIT: &str = "1024";

pub(crate) fn docker() -> Command {
    let mut command = Command::new("docker");
    command.stdin(Stdio::null());
    command
}

/// The first line of what a failed command wrote.
pub(crate) fn reason(output: &std::process::Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    text.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no message")
        .trim()
        .to_owned()
}

/// Whether Docker can run containers here.
pub fn available() -> Result<(), String> {
    let output = docker()
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .map_err(|e| format!("the docker command is missing ({e})"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "the Docker daemon does not answer ({})",
            reason(&output)
        ))
    }
}

/// The `docker run` options that enforce the resources of a job, and what they cannot
/// enforce (said in the log of the job).
pub fn limits(resources: Option<&Resources>) -> (Vec<String>, Vec<String>) {
    let mut args = vec![
        "--pids-limit".to_owned(),
        PIDS_LIMIT.to_owned(),
        "--security-opt".to_owned(),
        "no-new-privileges".to_owned(),
    ];
    let mut notes = Vec::new();
    let Some(resources) = resources else {
        return (args, notes);
    };
    if let Some(cpu) = resources.cpu {
        args.extend(["--cpus".to_owned(), cpu.to_string()]);
    }
    if let Some(memory) = resources.memory.as_deref().and_then(|m| parse_size(m).ok()) {
        // The same value for memory and swap: no swap beyond the limit.
        args.extend(["--memory".to_owned(), format!("{memory}b")]);
        args.extend(["--memory-swap".to_owned(), format!("{memory}b")]);
    }
    match resources.network {
        Some(Network::None) => args.extend(["--network".to_owned(), "none".to_owned()]),
        Some(Network::Restricted) => {
            args.extend(["--network".to_owned(), "none".to_owned()]);
            notes.push(
                "network: restricted is enforced as no network, until allow-lists exist".to_owned(),
            );
        }
        Some(Network::Full) | None => {}
    }
    (args, notes)
}

/// Pulls the image, unless it is here already.
pub(crate) fn pull(image: &str, output: &Output) -> Result<(), String> {
    let present = docker()
        .args(["image", "inspect", "--format", "{{.Id}}", image])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !present {
        output.line(Stream::Runix, &format!("$ docker pull {image}"));
        let mut pull = docker();
        pull.args(["pull", "--quiet", image]);
        match process::run_command(pull, None, output) {
            End::Exited(0) => {}
            End::Exited(code) => return Err(format!("cannot pull {image} (exit code {code})")),
            End::Killed | End::TimedOut | End::Cancelled => {
                return Err(format!("cannot pull {image}"));
            }
            End::Error(e) => return Err(format!("cannot pull {image}: {e}")),
        }
    }
    Ok(())
}

/// A running container, removed when dropped.
pub(crate) struct Container {
    pub(crate) name: String,
    disk: Option<DiskWatch>,
}

/// The watcher of what a container writes: beyond `limit` bytes, while a step runs, it
/// is stopped.
struct DiskWatch {
    limit: u64,
    stop: Arc<AtomicBool>,
    /// A step runs.
    running: Arc<AtomicBool>,
    kills: Arc<AtomicU64>,
    seen: AtomicU64,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The bytes a container wrote: its writable layer.
pub fn written(name: &str) -> Option<u64> {
    let out = docker()
        .args([
            "container",
            "inspect",
            "--size",
            "--format",
            "{{.SizeRw}}",
            name,
        ])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

impl DiskWatch {
    fn start(name: &str, limit: u64) -> DiskWatch {
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));
        let kills = Arc::new(AtomicU64::new(0));
        let thread = {
            let (stop, running, kills, name) = (
                stop.clone(),
                running.clone(),
                kills.clone(),
                name.to_owned(),
            );
            std::thread::Builder::new()
                .name("runix-container-disk".into())
                .spawn(move || {
                    let mut waited = Duration::ZERO;
                    while !stop.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(50));
                        waited += Duration::from_millis(50);
                        if waited < runix_sandbox::DISK_WATCH {
                            continue;
                        }
                        waited = Duration::ZERO;
                        if !running.load(Ordering::SeqCst)
                            || written(&name).is_none_or(|bytes| bytes <= limit)
                        {
                            continue;
                        }
                        // Counted first: the step is seen to end once stopped. Every
                        // process of the container but its first (which waits for the
                        // steps) is stopped.
                        kills.fetch_add(1, Ordering::SeqCst);
                        let _ = docker()
                            .args(["exec", &name, "sh", "-c", "kill -9 -1"])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                })
                .ok()
        };
        DiskWatch {
            limit,
            stop,
            running,
            kills,
            seen: AtomicU64::new(0),
            thread,
        }
    }
}

impl Drop for DiskWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Container {
    /// Pulls the image if needed, then starts a container that waits for the steps.
    pub(crate) fn start(
        image: &str,
        name: &str,
        resources: Option<&Resources>,
        output: &Output,
    ) -> Result<Container, String> {
        pull(image, output)?;
        let (args, notes) = limits(resources);
        for note in notes {
            output.line(Stream::Runix, &format!("note: {note}"));
        }
        let mut run = docker();
        run.args(["run", "--detach", "--name", name, "--label", "runix=job"])
            .args(["--workdir", WORKSPACE])
            .args(&args)
            .args(["--entrypoint", "sh", image, "-c"])
            .arg("trap 'exit 0' TERM; while :; do sleep 3600; done");
        let started = run.output().map_err(|e| e.to_string())?;
        if !started.status.success() {
            return Err(format!(
                "cannot start a container of {image}: {}",
                reason(&started)
            ));
        }
        output.line(
            Stream::Runix,
            &format!(
                "container {name} started from {image}{}",
                if args.len() > 4 {
                    format!(" · {}", args[4..].join(" "))
                } else {
                    String::new()
                }
            ),
        );
        let disk = resources
            .and_then(|r| r.disk.as_deref())
            .and_then(|d| parse_size(d).ok())
            .map(|limit| {
                output.line(
                    Stream::Runix,
                    &format!(
                        "disk {}: what the container writes, measured every {} s",
                        size(limit),
                        runix_sandbox::DISK_WATCH.as_secs()
                    ),
                );
                DiskWatch::start(name, limit)
            });
        Ok(Container {
            name: name.to_owned(),
            disk,
        })
    }

    /// Runs a command of the shell of the container, in the workspace.
    pub(crate) fn run(
        &self,
        shell: &str,
        command: &str,
        env: &[(String, String)],
        deadline: Option<Instant>,
        output: &Output,
    ) -> End {
        self.exec(shell, command, env, deadline, output, None)
    }

    /// [`Container::run`], fed with `input` (see [`process::run_fed`]).
    pub(crate) fn run_fed(
        &self,
        command: &str,
        env: &[(String, String)],
        deadline: Option<Instant>,
        output: &Output,
        input: &process::Input,
    ) -> End {
        self.exec("sh", command, env, deadline, output, Some(input))
    }

    fn exec(
        &self,
        shell: &str,
        command: &str,
        env: &[(String, String)],
        deadline: Option<Instant>,
        output: &Output,
        input: Option<&process::Input>,
    ) -> End {
        let mut exec = docker();
        exec.args(["exec", "--workdir", WORKSPACE]);
        if input.is_some() {
            exec.arg("--interactive");
        }
        // The names only: the values go through the environment of the docker
        // command, never its arguments (which any user of the machine can list).
        for (key, value) in env {
            exec.arg("--env").arg(key);
            exec.env(key, value);
        }
        exec.args([&self.name, shell, "-c", command]);
        if let Some(disk) = &self.disk {
            disk.running.store(true, Ordering::SeqCst);
        }
        let end = match input {
            Some(input) => process::run_command_fed(exec, deadline, output, input),
            None => process::run_command(exec, deadline, output),
        };
        if let Some(disk) = &self.disk {
            disk.running.store(false, Ordering::SeqCst);
            let kills = disk.kills.load(Ordering::SeqCst);
            if kills > disk.seen.swap(kills, Ordering::SeqCst) {
                output.line(
                    Stream::Runix,
                    &format!(
                        "container: stopped for lack of disk (the job may write {} in it)",
                        size(disk.limit)
                    ),
                );
            }
        }
        end
    }

    /// Copies the content of `dir` into the workspace.
    pub(crate) fn copy_in(&self, dir: &Path) -> Result<(), String> {
        let output = docker()
            .arg("cp")
            .arg(format!("{}/.", dir.display()))
            .arg(format!("{}:{WORKSPACE}", self.name))
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(reason(&output))
        }
    }

    /// Copies `relative` (a path of the workspace) to `target`.
    pub(crate) fn copy_out(&self, relative: &str, target: &Path) -> Result<(), String> {
        let output = docker()
            .arg("cp")
            .arg(format!("{}:{WORKSPACE}/{relative}", self.name))
            .arg(target)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(reason(&output))
        }
    }
}

/// A size, for the log: `10 MB`, `2 GB`.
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

impl Drop for Container {
    fn drop(&mut self) {
        self.disk.take();
        let _ = docker()
            .args(["rm", "--force", "--volumes", &self.name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resources_become_docker_options() {
        let resources = Resources {
            cpu: Some(4),
            memory: Some("8GB".into()),
            disk: Some("20GB".into()),
            timeout: None,
            network: Some(Network::Restricted),
        };
        let (args, notes) = limits(Some(&resources));
        let text = args.join(" ");
        assert!(text.contains("--cpus 4"), "{text}");
        assert!(
            text.contains("--memory 8589934592b --memory-swap 8589934592b"),
            "{text}"
        );
        assert!(text.contains("--network none"), "{text}");
        assert!(text.starts_with("--pids-limit 1024 --security-opt no-new-privileges"));
        // Restricted network is cut (the disk is measured once the container runs).
        assert_eq!(notes.len(), 1, "{notes:?}");
        let (args, notes) = limits(None);
        assert_eq!(args.len(), 4);
        assert!(notes.is_empty());
    }
}
