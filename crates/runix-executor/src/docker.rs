//! The Docker executor: the steps of a job run in a new container, destroyed afterwards.
//!
//! `checkout` copies the project into the container, each `run` step is a `docker exec`
//! in `/workspace`, and artifacts are copied out of it. The resources of the job are
//! enforced by Docker: CPUs, memory (without extra swap), processes, and the network.
//! Its disk is what the container writes (its writable layer, the workspace included),
//! measured every [`runix_sandbox::DISK_WATCH`]: beyond the limit, the step that runs
//! is stopped, and the log says so. Docker is driven through its command line.
//!
//! What a job runs in a container, or as a service, is held whatever the daemon gives by
//! default: only the capabilities that installing and serving something need
//! ([`CAPABILITIES`]), none to gain. And two jobs never reach each other: their
//! containers are on a network where none speaks to another ([`NETWORK`]).

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_workflow::model::{Network, Resources};
use runix_workflow::units::parse_size;

use crate::process::{self, End};
use crate::{Output, Stream};

/// Where the job works, inside its container.
pub const WORKSPACE: &str = "/workspace";

/// The most processes a job may start, whatever its resources say.
const PIDS_LIMIT: &str = "1024";

/// The most processes (and threads) a service may start.
pub(crate) const SERVICE_PIDS_LIMIT: &str = "4096";

/// What the root of a container may do of what root does: own and read any of its files,
/// become another user, listen on any port, stop its processes. Not the rest of what
/// Docker gives by default: raw packets (`NET_RAW`: to pass for another container of the
/// same network), devices (`MKNOD`), the audit log.
const CAPABILITIES: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "NET_BIND_SERVICE",
    "SETFCAP",
    "SETGID",
    "SETPCAP",
    "SETUID",
    "SYS_CHROOT",
];

/// The network of the containers of jobs, made by the first one that needs it: each
/// reaches the outside, none reaches another.
const NETWORK: &str = "runix-jobs";
const BETWEEN: &str = "com.docker.network.bridge.enable_icc";
const MTU: &str = "com.docker.network.driver.mtu";

/// The `docker run` options that hold any container of a job, its services included.
pub(crate) fn held(processes: &str) -> Vec<String> {
    let mut args = vec![
        "--pids-limit".to_owned(),
        processes.to_owned(),
        "--security-opt".to_owned(),
        "no-new-privileges".to_owned(),
        "--ipc".to_owned(),
        "private".to_owned(),
        "--cap-drop".to_owned(),
        "ALL".to_owned(),
    ];
    for capability in CAPABILITIES {
        args.extend(["--cap-add".to_owned(), (*capability).to_owned()]);
    }
    args
}

/// An option of a Docker network; none when there is no such network.
fn option(network: &str, name: &str) -> Option<String> {
    let format = format!("{{{{index .Options \"{name}\"}}}}");
    let out = docker()
        .args(["network", "inspect", "--format", &format, network])
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    out.status.success().then_some(value)
}

/// Makes [`NETWORK`] unless it is there; an error when it does not hold.
fn network() -> Result<(), String> {
    let there = || match option(NETWORK, BETWEEN).as_deref() {
        Some("false") => Some(Ok(())),
        Some(_) => Some(Err(format!(
            "the network `{NETWORK}` of this Docker lets its containers speak to each other"
        ))),
        None => None,
    };
    if let Some(known) = there() {
        return known;
    }
    let mut create = docker();
    create
        .args(["network", "create", "--label", "runix=jobs"])
        .args(["--opt", &format!("{BETWEEN}=false")]);
    // As large a packet as on the usual network of this Docker: its daemon may have been
    // told that the way out takes no larger one.
    if let Some(mtu) = option("bridge", MTU).filter(|m| m.parse::<u32>().is_ok()) {
        create.args(["--opt", &format!("{MTU}={mtu}")]);
    }
    let created = create.arg(NETWORK).output().map_err(|e| e.to_string())?;
    if created.status.success() {
        return Ok(());
    }
    // Another job made it meanwhile.
    there().unwrap_or_else(|| Err(reason(&created)))
}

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

/// The `docker run` options for so many CPUs and so much memory.
pub(crate) fn given(cpus: Option<u32>, memory: Option<u64>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(cpus) = cpus {
        args.extend(["--cpus".to_owned(), cpus.to_string()]);
    }
    if let Some(memory) = memory {
        // The same value for memory and swap: no swap beyond the limit.
        args.extend(["--memory".to_owned(), format!("{memory}b")]);
        args.extend(["--memory-swap".to_owned(), format!("{memory}b")]);
    }
    args
}

/// The `docker run` options that enforce the resources of a job, and what they cannot
/// enforce (said in the log of the job).
pub fn limits(resources: Option<&Resources>) -> (Vec<String>, Vec<String>) {
    let mut args = Vec::new();
    let mut notes = Vec::new();
    let Some(resources) = resources else {
        return (args, notes);
    };
    let memory = resources.memory.as_deref().and_then(|m| parse_size(m).ok());
    args.extend(given(resources.cpu, memory));
    // Its GPUs, through the NVIDIA runtime of Docker.
    if let Some(gpu) = resources.gpu {
        args.extend(["--gpus".to_owned(), gpu.to_string()]);
    }
    match resources.network {
        Some(Network::None) => args.extend(["--network".to_owned(), "none".to_owned()]),
        Some(Network::Restricted) => {
            // Cut; the hosts it may reach go through its proxy, once it runs.
            args.extend(["--network".to_owned(), "none".to_owned()]);
            if resources.hosts.as_ref().is_none_or(|h| h.allow.is_empty()) {
                notes.push("network: restricted, and no host allowed (`hosts`): no network".into());
            }
        }
        Some(Network::Full) | None => {}
    }
    (args, notes)
}

/// Pulls the image, unless it is here already.
pub(crate) fn pull(image: &str, output: &Output) -> Result<(), String> {
    // Never an option of the docker command (`--privileged`).
    if !image.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err(format!("`{image}` is not an image name"));
    }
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
    /// With `network: restricted`: its way out to the hosts it may reach.
    egress: Mutex<Option<runix_sandbox::egress::Proxy>>,
}

/// The entrypoint of a container of a job: it waits for the steps.
const WAIT_FOR_STEPS: &str = "trap 'exit 0' TERM; while :; do sleep 3600; done";

/// A proxy of its own, listening in the network of container `name` (on its loopback),
/// to the hosts it may reach: the agent goes there from a thread, so it must run as root
/// on the machine of Docker, and see its processes.
fn egress(
    name: &str,
    hosts: runix_sandbox::egress::Hosts,
) -> Result<runix_sandbox::egress::Proxy, String> {
    let out = docker()
        .args(["inspect", "--format", "{{.State.Pid}}", name])
        .output()
        .map_err(|e| e.to_string())?;
    let pid: u32 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .map_err(|_| format!("no process of the container ({})", reason(&out)))?;
    // Its process, seen from here: not another one of the same number elsewhere.
    let command = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    if !String::from_utf8_lossy(&command).contains(WAIT_FOR_STEPS) {
        return Err("the processes of Docker are not seen from this agent".into());
    }
    let listener = listen_in(pid)?;
    runix_sandbox::egress::Proxy::serve(listener, hosts).map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
fn listen_in(pid: u32) -> Result<std::net::TcpListener, String> {
    runix_sandbox::egress::listen_in_namespace_of(pid)
}

#[cfg(not(target_os = "linux"))]
fn listen_in(_: u32) -> Result<std::net::TcpListener, String> {
    Err("the agent reaches the network of a container on Linux only".into())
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
        internal: &[String],
        output: &Output,
    ) -> Result<Container, String> {
        pull(image, output)?;
        let (args, notes) = limits(resources);
        for note in notes {
            output.line(Stream::Runix, &format!("note: {note}"));
        }
        let mut run = docker();
        // Its own network when it has one: out of the reach of the other jobs.
        if !args.iter().any(|a| a == "--network") {
            match network() {
                Ok(()) => {
                    run.args(["run", "--network", NETWORK]);
                }
                Err(e) => {
                    output.line(
                        Stream::Runix,
                        &format!("note: the other containers of this Docker may reach it: {e}"),
                    );
                    run.arg("run");
                }
            }
        } else {
            run.arg("run");
        }
        run.args(["--detach", "--name", name, "--label", "runix=job"])
            .args(held(PIDS_LIMIT))
            .args(crate::leftovers::labels())
            .args(["--workdir", WORKSPACE])
            .args(&args)
            .args(["--entrypoint", "sh", image, "-c"])
            .arg(WAIT_FOR_STEPS);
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
                if args.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", args.join(" "))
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
        let hosts = resources
            .filter(|r| r.network == Some(Network::Restricted))
            .and_then(|r| r.hosts.as_ref())
            .filter(|h| !h.allow.is_empty())
            .map(|h| runix_sandbox::egress::Hosts {
                allow: h.allow.clone(),
                deny: h.deny.clone(),
                internal: internal.to_vec(),
            });
        let egress = hosts.and_then(|hosts| {
            let described = hosts.describe();
            match egress(name, hosts) {
                Ok(proxy) => {
                    output.line(
                        Stream::Runix,
                        &format!("network only through its proxy, to {described}"),
                    );
                    Some(proxy)
                }
                Err(e) => {
                    output.line(
                        Stream::Runix,
                        &format!(
                            "note: network: restricted: no way to its allow-list ({e}): no network"
                        ),
                    );
                    None
                }
            }
        });
        Ok(Container {
            name: name.to_owned(),
            disk,
            egress: Mutex::new(egress),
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
        let proxy = self
            .egress
            .lock()
            .ok()
            .and_then(|p| p.as_ref().map(runix_sandbox::egress::Proxy::env))
            .unwrap_or_default();
        for (key, value) in env.iter().chain(&proxy) {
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
        if let Ok(mut proxy) = self.egress.lock()
            && let Some(proxy) = proxy.as_mut()
        {
            for line in proxy.refused() {
                output.line(Stream::Runix, &line);
            }
        }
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
            gpu: Some(2),
            cpu: Some(4),
            memory: Some("8GB".into()),
            disk: Some("20GB".into()),
            timeout: None,
            network: Some(Network::Restricted),
            hosts: None,
        };
        let (args, notes) = limits(Some(&resources));
        let text = args.join(" ");
        assert!(
            text.contains("--cpus 4 ") && text.contains("--gpus 2"),
            "{text}"
        );
        assert!(
            text.contains("--memory 8589934592b --memory-swap 8589934592b"),
            "{text}"
        );
        assert!(text.contains("--network none"), "{text}");
        let text = held(PIDS_LIMIT).join(" ");
        assert!(text.starts_with("--pids-limit 1024 --security-opt no-new-privileges"));
        assert!(text.contains("--cap-drop ALL --cap-add CHOWN"), "{text}");
        assert!(!text.contains("NET_RAW"), "{text}");
        // Restricted network is cut, and without hosts said to be no network (the disk
        // is measured once the container runs).
        assert_eq!(notes.len(), 1, "{notes:?}");
        let resources = Resources {
            hosts: Some(runix_workflow::model::Hosts {
                allow: vec!["github.com".into()],
                deny: Vec::new(),
            }),
            ..resources
        };
        let (args, notes) = limits(Some(&resources));
        assert!(args.join(" ").contains("--network none"));
        assert!(notes.is_empty(), "{notes:?}");
        let (args, notes) = limits(None);
        assert!(args.is_empty());
        assert!(notes.is_empty());
    }
}
