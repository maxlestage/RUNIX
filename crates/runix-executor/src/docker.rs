//! The Docker executor: the steps of a job run in a new container, destroyed afterwards.
//!
//! `checkout` copies the project into the container, each `run` step is a `docker exec`
//! in `/workspace`, and artifacts are copied out of it. The resources of the job are
//! enforced by Docker: CPUs, memory (without extra swap), processes, and the network.
//! Its disk is what the container writes (its writable layer, the workspace included, and
//! the volumes of its image), measured every [`runix_sandbox::DISK_WATCH`]: beyond the
//! limit, the step that runs is stopped, with its container when nothing else stops it,
//! and the log says so. Docker is driven through its command line.
//!
//! What a job runs in a container, or as a service, is held whatever the daemon gives by
//! default: only the capabilities that installing and serving something need
//! ([`CAPABILITIES`]), none to gain. And two jobs never reach each other: their
//! containers are on a network where none speaks to another ([`NETWORK`]).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use runix_workflow::model::{Network, Resources};
use runix_workflow::units::parse_size;

use crate::ending::Ending;
use crate::process::{self, End};
use crate::{Output, Stream, Usage, again};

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

/// How long the shell of a container has to kill what runs there, before the container
/// itself is killed.
const KILL_WAIT: Duration = Duration::from_secs(10);

/// The largest packet of a network of Docker told nothing.
const USUAL_MTU: u32 = 1500;

/// Whether this Docker can run the containers of jobs with the runtime `name`, or why not.
/// One of containerd (`io.containerd.kata.v2`) is not among those Docker lists: it is taken
/// as it is, and a container says whether it is there.
pub fn runtime(name: &str) -> Result<(), String> {
    let known = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if name.is_empty() || name.starts_with('-') || !name.chars().all(known) {
        return Err(format!("`{name}` is not the name of a runtime"));
    }
    let said = docker()
        .args(["info", "--format", "{{json .Runtimes}}"])
        .output()
        .map_err(|e| format!("docker: {e}"))?;
    if !said.status.success() {
        return Err(reason(&said));
    }
    let there: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&said.stdout).map_err(|e| format!("docker info: {e}"))?;
    match there.get(name) {
        Some(this) => shares_its_files(name, this),
        None if name.starts_with("io.containerd.") => Ok(()),
        None => Err(format!(
            "this Docker has no runtime `{name}` (it has {})",
            there.keys().cloned().collect::<Vec<_>>().join(", ")
        )),
    }
}

/// How the containers of jobs are kept further apart than Docker does, as the owner of the
/// machine chose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Apart {
    /// The runtime that runs them ([`runtime`]): the usual one when none.
    pub runtime: Option<String>,
    /// The profile of AppArmor that holds them ([`apparmor`]): that of Docker when none.
    pub apparmor: Option<String>,
    /// Whether the registry of an image that is here is asked if its tag moved, as an agent
    /// does: `app:latest` is the one of the day on every machine. On the machine of who
    /// writes the workflow, the image that is there is used.
    pub asked_again: bool,
}

/// Whether this Docker can hold the containers of jobs by the profile `name` of AppArmor,
/// or why not. Whether the kernel has that profile, only root may read: a container says so
/// when it starts, and does not.
pub fn apparmor(name: &str) -> Result<(), String> {
    let known = |c: char| c.is_ascii_alphanumeric() || "._-/".contains(c);
    if name.is_empty() || name.starts_with('-') || !name.chars().all(known) {
        return Err(format!("`{name}` is not the name of a profile"));
    }
    if name == "unconfined" {
        return Err("`unconfined` is no profile: it takes that of Docker away".into());
    }
    let said = docker()
        .args(["info", "--format", "{{json .SecurityOptions}}"])
        .output()
        .map_err(|e| format!("docker: {e}"))?;
    if !said.status.success() {
        return Err(reason(&said));
    }
    let options: Vec<String> = serde_json::from_slice(&said.stdout).unwrap_or_default();
    if (options.iter()).any(|o| o.split(',').any(|part| part == "name=apparmor")) {
        Ok(())
    } else {
        Err("this Docker has no AppArmor (nor has its kernel, or it is not turned on)".into())
    }
}

/// What gVisor needs told to share the files of its containers with Docker.
const SHARES: [&str; 2] = ["--overlay2=none", "--file-access=shared"];

/// gVisor keeps what a container writes in its own memory unless told otherwise: Docker
/// then finds no artifact to copy, nor a disk to measure.
fn shares_its_files(name: &str, runtime: &serde_json::Value) -> Result<(), String> {
    let path = runtime["path"].as_str().unwrap_or_default();
    if Path::new(path).file_name().is_none_or(|f| f != "runsc") {
        return Ok(());
    }
    let told = |option: &&str| {
        (runtime["runtimeArgs"].as_array())
            .is_some_and(|args| args.iter().any(|a| a.as_str() == Some(option)))
    };
    let missing: Vec<&str> = SHARES.into_iter().filter(|o| !told(o)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "`{name}` is gVisor without {}: RUNIX could not read what a job writes. Add it to the `runtimeArgs` of `{name}` in the configuration of Docker (/etc/docker/daemon.json), then restart Docker",
        missing.join(" ")
    ))
}

/// Whether the containers of this runtime have a kernel of their own, where the names Docker
/// gives (its resolver at 127.0.0.11, made of rules of the kernel of the machine) do not
/// answer: any but the usual one.
pub(crate) fn names_itself(runtime: &str) -> bool {
    !matches!(runtime, "runc" | "io.containerd.runc.v2")
}

/// The `docker run` options that name these addresses.
pub(crate) fn hosts(named: &[(String, String)]) -> Vec<String> {
    (named.iter())
        .map(|(name, address)| format!("--add-host={name}:{address}"))
        .collect()
}

/// The volumes of a job, made empty for it and shared by its containers, removed once those
/// are gone.
pub(crate) struct Shared {
    prefix: String,
    names: Vec<String>,
}

impl Shared {
    /// Those `job` and its services name, each made once; named after `prefix`.
    pub(crate) fn make(job: &runix_workflow::PlannedJob, prefix: &str) -> Result<Shared, String> {
        let mut this = Shared {
            prefix: prefix.to_owned(),
            names: Vec::new(),
        };
        let services = job.services.iter().flat_map(|s| &s.volumes);
        for mount in job.volumes.iter().chain(services) {
            let name = this.named(&mount.name);
            if this.names.contains(&name) {
                continue;
            }
            let out = docker()
                .args(["volume", "create", "--label", "runix=job"])
                .args(crate::leftovers::labels())
                .arg(&name)
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "cannot create the volume {}: {}",
                    mount.name,
                    reason(&out)
                ));
            }
            this.names.push(name);
        }
        Ok(this)
    }

    fn named(&self, volume: &str) -> String {
        format!("{}-vol-{volume}", self.prefix)
    }

    /// The `docker run` options that give a container these of them.
    pub(crate) fn options(&self, mounts: &[runix_workflow::Mount]) -> Vec<String> {
        (mounts.iter())
            .map(|m| {
                let only = if m.read_only { ",readonly" } else { "" };
                format!(
                    "--mount=type=volume,source={},target={}{only}",
                    self.named(&m.name),
                    m.path
                )
            })
            .collect()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if self.names.is_empty() {
            return;
        }
        let _ = docker()
            .args(["volume", "rm", "--force"])
            .args(&self.names)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// The address of a container on a network.
pub(crate) fn address(name: &str, network: &str) -> Result<String, String> {
    let format = format!("{{{{(index .NetworkSettings.Networks \"{network}\").IPAddress}}}}");
    let out = docker()
        .args(["inspect", "--format", &format, name])
        .output()
        .map_err(|e| e.to_string())?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || said.is_empty() {
        return Err(format!("no address: {}", reason(&out)));
    }
    Ok(said)
}

/// The resolvers of a machine, from its `resolv.conf`, that its containers may reach: not
/// those of its loopback, whose own are then in the file of systemd-resolved; as Docker,
/// public ones when there is none.
fn resolvers(files: &[&str]) -> String {
    for file in files {
        let kept: Vec<&str> = (file.lines().map(str::trim))
            .filter(|line| {
                let mut words = line.split_whitespace();
                match (words.next(), words.next()) {
                    (Some("nameserver"), Some(at)) => at
                        .split('%')
                        .next()
                        .and_then(|a| a.parse::<std::net::IpAddr>().ok())
                        .is_some_and(|a| !a.is_loopback()),
                    (Some("search" | "options"), Some(_)) => true,
                    _ => false,
                }
            })
            .collect();
        if kept.iter().any(|line| line.starts_with("nameserver")) {
            return kept.join("\n") + "\n";
        }
    }
    "nameserver 8.8.8.8\nnameserver 8.8.4.4\n".to_owned()
}

/// Gives a container the resolvers of this machine, in the place of that of Docker.
fn resolve_itself(name: &str) -> Result<(), String> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let (own, systemd) = (
        read("/etc/resolv.conf"),
        read("/run/systemd/resolve/resolv.conf"),
    );
    let out = docker()
        .args(["exec", "--user", "0", name, "sh", "-c"])
        .args(["printf %s \"$1\" > /etc/resolv.conf", "sh"])
        .arg(resolvers(&[&own, &systemd]))
        .output()
        .map_err(|e| e.to_string())?;
    out.status
        .success()
        .then_some(())
        .ok_or_else(|| reason(&out))
}

/// The `docker run` options that hold any container of a job, its services included; as the
/// owner of the machine chose.
pub(crate) fn held(processes: &str, apart: &Apart) -> Vec<String> {
    let runtime = (apart.runtime.iter()).map(|name| format!("--runtime={name}"));
    let profile = (apart.apparmor.iter()).map(|name| format!("--security-opt=apparmor={name}"));
    let mut args = Vec::from_iter(runtime.chain(profile));
    args.extend([
        "--pids-limit".to_owned(),
        processes.to_owned(),
        "--security-opt".to_owned(),
        "no-new-privileges".to_owned(),
        "--ipc".to_owned(),
        "private".to_owned(),
        "--cap-drop".to_owned(),
        "ALL".to_owned(),
    ]);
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

/// How the network containers are on when none is named is set in this Docker, by who
/// administers its daemon: the networks made here are as it is.
pub(crate) struct Usual {
    /// Its largest packet, when it is not that of a network told nothing: the way out
    /// takes no larger one.
    mtu: Option<u32>,
    ipv6: bool,
}

impl Usual {
    /// Read from Docker.
    pub(crate) fn read() -> Usual {
        Usual::of("bridge")
    }

    fn of(network: &str) -> Usual {
        let ipv6 = docker()
            .args(["network", "inspect", "--format", "{{.EnableIPv6}}", network])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "true");
        Usual {
            // The usual 1500 is not said again: that would win over what is set for the
            // networks made later (`default-network-opts`).
            mtu: option(network, MTU)
                .and_then(|m| m.parse().ok())
                .filter(|m| *m != USUAL_MTU),
            ipv6,
        }
    }
}

/// Makes the network `name`, for the containers of jobs or for services, as the usual one
/// is. A Docker that cannot give IPv6 to a new network makes it without: the note
/// returned says so.
pub(crate) fn make_network(
    name: &str,
    options: &[String],
    usual: &Usual,
) -> Result<Option<String>, String> {
    let create = |ipv6: bool| {
        let mut create = docker();
        create.args(["network", "create"]).args(options);
        if let Some(mtu) = usual.mtu {
            create.args(["--opt", &format!("{MTU}={mtu}")]);
        }
        if ipv6 {
            create.arg("--ipv6");
        }
        let created = create
            .arg(name)
            .output()
            .map_err(|e| format!("the docker command is missing ({e})"))?;
        if created.status.success() {
            Ok(())
        } else {
            Err(reason(&created))
        }
    };
    if !usual.ipv6 {
        return create(false).map(|()| None);
    }
    match create(true) {
        Ok(()) => Ok(None),
        Err(why) => create(false).map(|()| {
            Some(format!(
                "no IPv6 in the network `{name}`, this Docker cannot make it with: {why}"
            ))
        }),
    }
}

/// Makes [`NETWORK`] unless it is there, with what is to be said of it; an error when it
/// does not hold.
fn network() -> Result<Option<String>, String> {
    let there = || match option(NETWORK, BETWEEN).as_deref() {
        Some("false") => Some(Ok(None)),
        Some(_) => Some(Err(format!(
            "the network `{NETWORK}` of this Docker lets its containers speak to each other"
        ))),
        None => None,
    };
    if let Some(known) = there() {
        return known;
    }
    let options = [
        "--label".to_owned(),
        "runix=jobs".to_owned(),
        "--opt".to_owned(),
        format!("{BETWEEN}=false"),
    ];
    // Not made: another job made it meanwhile.
    make_network(NETWORK, &options, &Usual::read()).or_else(|why| there().unwrap_or(Err(why)))
}

/// What a command of docker says once it ended; stopped when `over` says so. What runs in
/// a container is what its image, or a step, put there: it may never end.
pub(crate) fn answer(
    mut command: Command,
    over: &dyn Fn() -> bool,
) -> Result<std::process::Output, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Read meanwhile: a command nobody reads waits.
    let read = |from: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut said = Vec::new();
            if let Some(mut from) = from {
                let _ = from.read_to_end(&mut said);
            }
            said
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as _));
    let mut ending = Ending::of(&child);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if over() => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it did not end in time".into());
            }
            Ok(None) => ending.wait(process::LOOK),
            Err(e) => return Err(e.to_string()),
        }
    };
    Ok(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Whether a job is over, its time passed or cancelled: what is done for it ends too.
fn over(deadline: Option<Instant>, output: &Output) -> bool {
    output.cancelled() || deadline.is_some_and(|d| Instant::now() >= d)
}

/// Whether a variable of a job may be given to the `docker` command under its own name.
/// That command runs on the machine, as the agent: `DOCKER_HOST` would send it to
/// another Docker, `LD_PRELOAD` run a library of the job in it, `HOME` give it other
/// credentials. Only those it does not read are, and those a shell would not let be set.
fn unread(name: &str) -> bool {
    const SET_BY_SHELLS: [&str; 11] = [
        "BASHOPTS",
        "BASH_VERSINFO",
        "EUID",
        "IFS",
        "LANG",
        "LINENO",
        "OPTIND",
        "PPID",
        "RANDOM",
        "SHELLOPTS",
        "UID",
    ];
    let ours = name.starts_with("RUNIX") && !name.starts_with(runix_sandbox::GIVEN);
    ours || name.starts_with("LC_") || SET_BY_SHELLS.contains(&name)
}

/// Runs a `docker` command that gives a container `env`: read as a file (its standard
/// input), so that the command neither takes one for itself ([`unread`]) nor has the
/// values among its arguments, which any user of the machine can list. A value of
/// several lines, or too long, that such a file cannot hold, is there all the same; so are all of
/// them on Windows, which has no such file.
pub(crate) fn with_env(
    mut command: Command,
    env: impl Iterator<Item = (String, String)>,
    then: &[&str],
) -> std::io::Result<std::process::Output> {
    /// Docker reads no longer line.
    const LINE: usize = 32 * 1024;
    let mut file = String::new();
    for (key, value) in env {
        if cfg!(unix) && !value.contains(['\n', '\r']) && value.len() < LINE {
            file += &format!("{key}={value}\n");
        } else {
            command.arg("--env").arg(format!("{key}={value}"));
        }
    }
    if file.is_empty() {
        return command.args(then).stdin(Stdio::null()).output();
    }
    let mut child = command
        .args(["--env-file", "/dev/stdin"])
        .args(then)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let wrote = child
        .stdin
        .take()
        .map(|mut to| to.write_all(file.as_bytes()));
    let output = child.wait_with_output()?;
    // Closed before it read all: it says why itself.
    match wrote {
        Some(Err(e)) if output.status.success() => Err(e),
        _ => Ok(output),
    }
}

pub(crate) fn docker() -> Command {
    let mut command = Command::new("docker");
    command.stdin(Stdio::null());
    command
}

/// What a command that only looks says, if it succeeds within `limit`: a Docker that
/// hangs is one that does not answer. What it says is short: it never fills a pipe.
fn looked(mut command: Command, limit: Duration) -> Option<String> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut said = String::new();
                child.stdout.as_mut()?.read_to_string(&mut said).ok()?;
                return status.success().then_some(said);
            }
            Ok(None) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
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

/// The CPUs this Docker has, asked once: it refuses a container more of them, and its
/// machine is not always the one of the agent. None when it does not say.
pub(crate) fn cpus() -> Option<u32> {
    static CPUS: OnceLock<u32> = OnceLock::new();
    if let Some(cpus) = CPUS.get() {
        return Some(*cpus);
    }
    let out = docker()
        .args(["info", "--format", "{{.NCPU}}"])
        .output()
        .ok()?;
    let cpus = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    (cpus > 0).then(|| *CPUS.get_or_init(|| cpus))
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

/// The word of Docker for an architecture a job names: `amd64` for `x86_64`.
fn architecture(arch: &str) -> &str {
    match arch {
        "x86_64" => "amd64",
        other => other,
    }
}

/// Pulls the image, unless it is here already; for `arch` when the job names one: a tag
/// is here for one architecture at a time, perhaps another one, pulled by hand. Asked
/// again while its registry fails, until the deadline or the end of the job.
pub(crate) fn pull(
    image: &str,
    arch: Option<&str>,
    ask: bool,
    deadline: Option<Instant>,
    output: &Output,
) -> Result<(), String> {
    // Never an option of the docker command (`--privileged`).
    if !image.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err(format!("`{image}` is not an image name"));
    }
    let arch = arch.map(architecture);
    let here = here(image).filter(|(has, _)| arch.is_none_or(|a| has == a));
    let mine = crate::images::used(image);
    if let Some((has, id)) = &here {
        // A digest never moves.
        if ask && !image.contains('@') {
            moved(image, has, id, mine.as_ref(), deadline, output);
        }
    } else {
        let platform = arch.map(|a| format!("--platform=linux/{a}"));
        output.line(
            Stream::Runix,
            &match &platform {
                Some(platform) => format!("$ docker pull {platform} {image}"),
                None => format!("$ docker pull {image}"),
            },
        );
        let mut tries = 0;
        loop {
            let mut pull = docker();
            pull.args(["pull", "--quiet"]).args(&platform).arg(image);
            let (end, said) = process::run_command_heard(pull, deadline, output);
            let why = match end {
                End::Exited(0) => break,
                End::Exited(code) => match again::wait(&said, tries) {
                    Some(wait) => {
                        tries += 1;
                        let s = wait.as_secs();
                        output.line(
                            Stream::Runix,
                            &format!("the registry fails for now: asked again in {s} s"),
                        );
                        again::pause(wait, &|| over(deadline, output));
                        continue;
                    }
                    None if tries > 0 => {
                        format!(" (exit code {code}, asked {} times)", tries + 1)
                    }
                    None => format!(" (exit code {code})"),
                },
                End::TimedOut => ": out of time: stopped".to_owned(),
                End::Cancelled => ": cancelled: stopped".to_owned(),
                End::Killed(_) => String::new(),
                End::Error(e) => format!(": {e}"),
            };
            // Of the catalogue of RUNIX: on no registry, but where each has built it.
            let ours = image
                .strip_prefix("runix-linux-")
                .map_or(String::new(), |i| {
                    let name = i.split([':', '@']).next().unwrap_or(i);
                    format!("; `runix images build {name}` makes it on this machine")
                });
            return Err(format!("cannot pull {image}{why}{ours}"));
        }
        new(image, output);
    }
    let used = used(image);
    if let Ok(mut images) = output.images.lock()
        && !images.contains(&used)
    {
        images.push(used);
    }
    Ok(())
}

/// The architecture and the identifier of an image that is here.
fn here(image: &str) -> Option<(String, String)> {
    let mut inspect = docker();
    let what = "{{.Architecture}} {{.Id}}";
    inspect.args(["image", "inspect", "--format", what, image]);
    let said = looked(inspect, Duration::from_secs(60))?;
    let (arch, id) = said.trim().split_once(' ')?;
    Some((arch.to_owned(), id.to_owned()))
}

/// One more image on the disk, pulled for a job: noted, and those no job has used for long
/// make room.
fn new(image: &str, output: &Output) {
    if let Some((_, id)) = here(image) {
        crate::images::pulled(image, &id);
    }
    if let Some(line) = unused_images(false) {
        output.line(Stream::Runix, &line);
    }
}

/// Removes the images RUNIX pulled that no job has used for long (see [`crate::images`]).
pub(crate) fn unused_images(full: bool) -> Option<String> {
    crate::images::unused(full, remove_image)
}

/// Removes an image that no container uses.
fn remove_image(image: &str) -> crate::images::Removed {
    use crate::images::Removed;
    let mut size = docker();
    size.args(["image", "inspect", "--format", "{{.Size}}", image]);
    let took = looked(size, Duration::from_secs(60)).and_then(|said| said.trim().parse().ok());
    let mut remove = docker();
    remove.args(["image", "rm", image]);
    let began = Instant::now();
    match answer(remove, &|| began.elapsed() >= Duration::from_secs(60)) {
        Ok(out) if out.status.success() => Removed::Gone(took.unwrap_or(0)),
        Ok(out) if reason(&out).to_lowercase().contains("no such image") => Removed::Unknown,
        _ => Removed::Kept,
    }
}

/// When a registry that did not answer, by its name, is asked again whether a tag moved.
static SILENT: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());
const SILENT_FOR: Duration = Duration::from_secs(300);

/// Asks the registry of `image`, that is here (`has`, its architecture, and `id`), whether
/// its tag is of another image now, that then takes its place; the one that is here is used
/// when the registry does not say: it has none of that name, or does not answer. `mine` is
/// what the tag was when RUNIX pulled it.
fn moved(
    image: &str,
    has: &str,
    id: &str,
    mine: Option<&String>,
    deadline: Option<Instant>,
    output: &Output,
) {
    // `ci.example.org/app:1`; that of Docker for `rust:1` and `acme/app:1`.
    let registry = match image.split_once('/') {
        Some((host, _)) if host.contains(['.', ':']) || host == "localhost" => host,
        _ => "docker.io",
    };
    let silent = |at: &Instant| at.elapsed() < SILENT_FOR;
    if SILENT
        .lock()
        .is_ok_and(|s| s.get(registry).is_some_and(silent))
    {
        return;
    }
    let mut pull = docker();
    pull.args(["pull", "--quiet"]);
    // The one that is here may be of another machine than this one, on purpose.
    if has != architecture(std::env::consts::ARCH) {
        pull.arg(format!("--platform=linux/{has}"));
    }
    pull.arg(image);
    let (began, told) = (Instant::now(), std::cell::Cell::new(false));
    let said = answer(pull, &|| {
        if !told.get() && began.elapsed() >= Duration::from_secs(3) {
            told.set(true);
            output.line(
                Stream::Runix,
                &format!("image {image}: is there a newer one? its registry is asked"),
            );
        }
        over(deadline, output)
    });
    let why = match said {
        Ok(out) if out.status.success() => {
            let Some((_, now)) = here(image).filter(|(_, now)| now != id) else {
                return;
            };
            output.line(
                Stream::Runix,
                &format!("$ docker pull {image}: its tag moved, this is the new one"),
            );
            if let Some(mine) = mine {
                // Nothing names the one RUNIX had pulled any more.
                if mine == id {
                    let _ = remove_image(id);
                }
                crate::images::pulled(image, &now);
            }
            return;
        }
        Ok(out) => reason(&out),
        Err(why) => why,
    };
    if over(deadline, output) {
        return;
    }
    if told.get()
        && again::silent(&why)
        && let Ok(mut silent) = SILENT.lock()
    {
        silent.insert(registry.to_owned(), Instant::now());
    }
    output.line(
        Stream::Runix,
        &format!("image {image}: the one this machine has, its registry did not give it ({why})"),
    );
}

/// What an image that is here is: its digest, as Docker keeps it from the registry it
/// came from; none for one built here.
fn used(image: &str) -> crate::UsedImage {
    if let Some((name, digest)) = image.split_once('@') {
        return crate::UsedImage {
            name: name.to_owned(),
            digest: Some(digest.to_owned()),
            locked: true,
        };
    }
    let mut inspect = docker();
    inspect.args([
        "image",
        "inspect",
        "--format",
        "{{join .RepoDigests \"\\n\"}}",
        image,
    ]);
    let said = looked(inspect, Duration::from_secs(60)).unwrap_or_default();
    // `rust:1` is `rust@sha256:…`; an image named twice has a digest for each name.
    let bare = match image.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => name,
        _ => image,
    };
    let digests: Vec<(&str, &str)> = said
        .lines()
        .filter_map(|l| l.trim().split_once('@'))
        .collect();
    crate::UsedImage {
        name: image.to_owned(),
        digest: digests
            .iter()
            .find(|(name, _)| *name == bare || name.ends_with(&format!("/{bare}")))
            .or(digests.first())
            .map(|(_, digest)| (*digest).to_owned()),
        locked: false,
    }
}

/// A running container, removed when dropped.
pub(crate) struct Container {
    pub(crate) name: String,
    /// The user and the group of its image, when it is not root (`1000:1000`).
    user: Option<String>,
    disk: Option<DiskWatch>,
    /// With `network: restricted`: its way out to the hosts it may reach.
    egress: Mutex<Option<runix_sandbox::egress::Proxy>>,
}

/// The user and the group the steps of a container run as, when its image names a user
/// that is not root.
fn user_of(name: &str, over: &dyn Fn() -> bool) -> Option<String> {
    let out = docker()
        .args(["inspect", "--format", "{{.Config.User}}", name])
        .output()
        .ok()?;
    if String::from_utf8_lossy(&out.stdout).trim().is_empty() {
        return None;
    }
    let mut exec = docker();
    exec.args(["exec", name, "sh", "-c", "echo $(id -u):$(id -g)"]);
    let out = answer(exec, over).ok()?;
    let user = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let (uid, gid) = user.split_once(':')?;
    let known = uid.parse::<u32>().is_ok_and(|uid| uid != 0) && gid.parse::<u32>().is_ok();
    known.then_some(user)
}

/// Gives the workspace to `user`: Docker makes it, and copies into it, as root. A link is
/// given itself, never what it leads to.
fn give_workspace(name: &str, user: Option<&str>, deadline: Option<Instant>, output: &Output) {
    let Some(user) = user else {
        return;
    };
    let mut chown = docker();
    chown
        .args(["exec", "--user", "0", name])
        .args(["chown", "-Rh", user, WORKSPACE]);
    let why = match answer(chown, &|| over(deadline, output)) {
        Ok(given) if given.status.success() => return,
        Ok(given) => reason(&given),
        Err(e) => e,
    };
    output.line(
        Stream::Runix,
        &format!(
            "note: the workspace stays that of root, not of the user {user} of the image: {why}"
        ),
    );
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
    /// The step that runs, by its number; 0: none.
    now: Arc<AtomicU64>,
    /// The number of the last step begun.
    last: AtomicU64,
    stopped: Arc<Mutex<Stopped>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// What was stopped in a container beyond its disk. Held while something is stopped: the
/// end of a step then waits to know why it ended.
#[derive(Default)]
struct Stopped {
    /// The last step whose processes were killed, by its number.
    step: u64,
    /// The container itself was.
    container: bool,
}

/// The volumes of a container, those its image declares: what is written there is not in
/// its writable layer.
#[derive(Default)]
struct Volumes {
    /// Where they are on this machine, and what each held at first (from the image).
    counted: Vec<(PathBuf, u64)>,
    /// Those this agent cannot read, by their place in the container.
    unread: Vec<String>,
}

impl Volumes {
    fn of(name: &str) -> Volumes {
        const EACH: &str = r#"{{range .Mounts}}{{if eq .Type "volume"}}{{.Source}}{{"\t"}}{{.Destination}}{{"\n"}}{{end}}{{end}}"#;
        let mut volumes = Volumes::default();
        let Ok(out) = docker().args(["inspect", "--format", EACH, name]).output() else {
            return volumes;
        };
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some((source, place)) = line.split_once('\t') else {
                continue;
            };
            // Elsewhere (Docker on another machine), or root's when the agent is not.
            if std::fs::read_dir(source).is_ok() {
                let source = PathBuf::from(source);
                let first = runix_sandbox::taken(&source);
                volumes.counted.push((source, first));
            } else {
                volumes.unread.push(place.to_owned());
            }
        }
        volumes
    }

    /// The bytes written there since.
    fn written(&self) -> u64 {
        self.counted
            .iter()
            .map(|(source, first)| runix_sandbox::taken(source).saturating_sub(*first))
            .sum()
    }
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

/// Kills what runs in a container but its first process, which waits for the steps, as
/// its root; whether it could be: an image, or a step, may leave no `sh` there, or one
/// that never ends ([`KILL_WAIT`]).
fn kill_inside(name: &str) -> bool {
    let mut exec = docker();
    exec.args(["exec", "--user", "0", name, "sh", "-c", "kill -9 -1"]);
    let began = Instant::now();
    answer(exec, &|| began.elapsed() >= KILL_WAIT).is_ok_and(|out| out.status.success())
}

/// Asks what runs in a container, but its first process, to end; what still does after
/// [`process::GRACE`] is killed: whether some was.
fn end_inside(name: &str) -> bool {
    // Looked at every 0.2 s for what is left (some `sleep` only count whole seconds). What
    // ended and nobody waits for is not; nor the `sleep` of the first process, which starts
    // another one.
    let ask = format!(
        r#"left() {{
  for p in /proc/[0-9]*; do
    case ${{p#/proc/}} in 1|$$) continue;; esac
    s=; {{ read -r s < $p/stat; }} 2>/dev/null
    case $s in ''|*") Z "*|*"(sleep) "?" 1 "*) ;; *) return 0;; esac
  done
  return 1
}}
kill -15 -1; n=0; end=0
while left; do
  [ $n -lt {} ] || {{ end=3; break; }}
  n=$((n+1)); sleep 0.2 2>/dev/null || sleep 1 || exit 4
done
kill -9 -1; exit $end"#,
        process::GRACE.as_millis() / 200
    );
    let mut exec = docker();
    exec.args(["exec", "--user", "0", name, "sh", "-c", &ask]);
    let began = Instant::now();
    let said = answer(exec, &|| {
        process::hurried() || began.elapsed() >= process::GRACE + Duration::from_secs(5)
    });
    match said.map(|out| out.status.code()) {
        Ok(Some(0)) => false,
        Ok(Some(3)) => true,
        // An image without `sleep`, a shell that a step removed.
        _ => {
            kill_inside(name);
            process::hurried()
        }
    }
}

/// Kills a container, with all that runs in it.
fn kill(name: &str) -> bool {
    docker()
        .args(["kill", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

impl DiskWatch {
    fn start(name: &str, limit: u64, volumes: Volumes) -> DiskWatch {
        let stop = Arc::new(AtomicBool::new(false));
        let now = Arc::new(AtomicU64::new(0));
        let stopped = Arc::new(Mutex::new(Stopped::default()));
        let thread = {
            let (stop, now, stopped, name) =
                (stop.clone(), now.clone(), stopped.clone(), name.to_owned());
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
                        let step = now.load(Ordering::SeqCst);
                        if step == 0 || written(&name).unwrap_or(0) + volumes.written() <= limit {
                            continue;
                        }
                        let Ok(mut stopped) = stopped.lock() else {
                            return;
                        };
                        let runs = || now.load(Ordering::SeqCst) == step;
                        if !runs() {
                            continue;
                        }
                        // Its processes first: the steps that run after a failure still
                        // have their container. Then the container, when this cannot be
                        // done, or did not end the step.
                        if stopped.step != step {
                            if kill_inside(&name) {
                                stopped.step = step;
                                continue;
                            }
                            // Nothing to kill, perhaps: it was ending.
                            for _ in 0..20 {
                                if !runs() {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                        if runs() && kill(&name) {
                            stopped.step = step;
                            stopped.container = true;
                            return;
                        }
                    }
                })
                .ok()
        };
        DiskWatch {
            limit,
            stop,
            now,
            last: AtomicU64::new(0),
            stopped,
            thread,
        }
    }

    /// A step begins; false when its container was killed.
    fn begin(&self) -> bool {
        if self.stopped.lock().is_ok_and(|s| s.container) {
            return false;
        }
        let step = self.last.fetch_add(1, Ordering::SeqCst) + 1;
        self.now.store(step, Ordering::SeqCst);
        true
    }

    /// The step ended as `end`: how it did, once what was stopped is known, and said.
    fn end(&self, end: End, output: &Output) -> End {
        self.now.store(0, Ordering::SeqCst);
        let Ok(stopped) = self.stopped.lock() else {
            return end;
        };
        if stopped.step != self.last.load(Ordering::SeqCst) {
            return end;
        }
        let may = format!("the job may write {} in it", size(self.limit));
        match (end, stopped.container) {
            (end, true) => {
                output.line(
                    Stream::Runix,
                    &format!("container: killed for lack of disk ({may})"),
                );
                // Killed as it ended well: the job has no container any more.
                match end {
                    End::Exited(0) => End::Exited(137),
                    end => end,
                }
            }
            // It had ended: only what it left running was killed.
            (End::Exited(0), false) => End::Exited(0),
            (end, false) => {
                output.line(
                    Stream::Runix,
                    &format!("container: stopped for lack of disk ({may})"),
                );
                end
            }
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

/// Asks a container what it consumed: a name and a number by line, the files of cgroup v2
/// then those of v1.
const CONSUMED: &str = "cd /sys/fs/cgroup 2>/dev/null && {
  grep ^usage_usec cpu.stat
  echo \"usage_nsec $(cat cpuacct/cpuacct.usage)\"
  echo \"memory $(cat memory.peak || cat memory/memory.max_usage_in_bytes)\"
} 2>/dev/null
cd - >/dev/null
echo \"disk $(du -sk . 2>/dev/null | cut -f1)\"
cat /proc/net/dev 2>/dev/null";

/// What a container received and sent, in bytes, by its interfaces but its loopback, as
/// `/proc/net/dev` says it.
fn carried(answer: &str) -> Option<(u64, u64)> {
    let interfaces = answer.lines().filter_map(|line| {
        let (name, numbers) = line.split_once(':')?;
        let numbers: Vec<u64> = numbers
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        Some((name.trim(), *numbers.first()?, *numbers.get(8)?))
    });
    interfaces.fold(None, |all, (name, received, sent)| {
        let (r, s) = all.unwrap_or_default();
        Some(match name {
            "lo" => (r, s),
            _ => (r + received, s + sent),
        })
    })
}

/// What [`CONSUMED`] answered.
fn told(answer: &str) -> Option<(u64, u64, Option<u64>)> {
    let read = |name: &str| {
        answer.lines().find_map(|line| {
            let (said, number) = line.split_once(' ')?;
            (said == name).then(|| number.trim().parse::<u64>().ok())?
        })
    };
    let cpu_ms = read("usage_usec")
        .map(|us| us / 1000)
        .or_else(|| read("usage_nsec").map(|ns| ns / 1_000_000))?;
    Some((cpu_ms, read("memory")?, read("disk").map(|kb| kb * 1024)))
}

impl Container {
    /// Pulls the image if needed, then starts a container that waits for the steps; of
    /// the architecture `arch`, when the job names one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        image: &str,
        arch: Option<&str>,
        name: &str,
        resources: Option<&Resources>,
        services: Option<&crate::services::Services>,
        volumes: &[String],
        internal: &[String],
        apart: &Apart,
        deadline: Option<Instant>,
        output: &Output,
    ) -> Result<Container, String> {
        let runtime = apart.runtime.as_deref();
        pull(image, arch, apart.asked_again, deadline, output)?;
        let (args, notes) = limits(resources);
        for note in notes {
            output.line(Stream::Runix, &format!("note: {note}"));
        }
        let mut run = docker();
        // Its own network when it has one: out of the reach of the other jobs.
        let own = args.iter().any(|a| a == "--network");
        if let Some(services) = services.filter(|_| !own) {
            run.arg("run").args(services.network());
        } else if !args.iter().any(|a| a == "--network") {
            match network() {
                Ok(note) => {
                    if let Some(note) = note {
                        output.line(Stream::Runix, &format!("note: {note}"));
                    }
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
        // What a step writes to its first process is read by nobody: not kept either, on
        // the disk of the machine (its steps are heard through `docker exec`).
        run.args(["--detach", "--name", name, "--label", "runix=job"])
            .args(["--log-driver", "none"])
            .args(held(PIDS_LIMIT, apart))
            .args(crate::leftovers::labels())
            .args(["--workdir", WORKSPACE])
            .args(arch.map(|a| format!("--platform=linux/{}", architecture(a))))
            .args(volumes)
            .args(&args)
            .args(["--entrypoint", "sh", image, "-c"])
            .arg(WAIT_FOR_STEPS);
        let started = run.output().map_err(|e| e.to_string())?;
        if !started.status.success() {
            // Made, though it does not start.
            remove(name);
            return Err(format!(
                "cannot start a container of {image}: {}",
                reason(&started)
            ));
        }
        output.line(
            Stream::Runix,
            &format!(
                "container {name} started from {image}{}{}{}",
                runtime.map_or(String::new(), |r| format!(" by {r}")),
                (apart.apparmor.as_deref()).map_or(String::new(), |p| format!(
                    " under the AppArmor profile {p}"
                )),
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
                let volumes = Volumes::of(name);
                output.line(
                    Stream::Runix,
                    &format!(
                        "disk {}: what the container writes{}, measured every {} s",
                        size(limit),
                        if volumes.counted.is_empty() {
                            ""
                        } else {
                            " (its volumes included)"
                        },
                        runix_sandbox::DISK_WATCH.as_secs()
                    ),
                );
                if !volumes.unread.is_empty() {
                    output.line(
                        Stream::Runix,
                        &format!(
                            "note: what it writes in the volumes of its image is not counted, this agent cannot read them: {}",
                            volumes.unread.join(", ")
                        ),
                    );
                }
                DiskWatch::start(name, limit, volumes)
            });
        if !own
            && runtime.is_some_and(names_itself)
            && let Err(e) = resolve_itself(name)
        {
            output.line(Stream::Runix, &format!("note: it resolves no name: {e}"));
        }
        let user = user_of(name, &|| over(deadline, output));
        give_workspace(name, user.as_deref(), deadline, output);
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
            // Its loopback is in its own kernel: no proxy of the agent listens there.
            let own = runtime.filter(|r| names_itself(r));
            let proxy = match own {
                Some(r) => Err(format!("not with the runtime {r}")),
                None => egress(name, hosts),
            };
            match proxy {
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
            user,
            disk,
            egress: Mutex::new(egress),
        })
    }

    /// Runs a command of the shell of the container, in the workspace.
    pub(crate) fn run(
        &self,
        shell: process::Shell,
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
        self.exec(
            process::Shell::Sh,
            command,
            env,
            deadline,
            output,
            Some(input),
        )
    }

    fn exec(
        &self,
        shell: process::Shell,
        command: &str,
        env: &[(String, String)],
        deadline: Option<Instant>,
        output: &Output,
        input: Option<&process::Input>,
    ) -> End {
        if self.disk.as_ref().is_some_and(|disk| !disk.begin()) {
            return End::Error("the container of the job was killed for lack of disk".into());
        }
        let mut exec = docker();
        exec.args(["exec", "--workdir", WORKSPACE]);
        if input.is_some() {
            exec.arg("--interactive");
        }
        // The names only: the values go through the environment of the docker
        // command, never its arguments (which any user of the machine can list); under
        // names it does not read, given back in the container.
        let proxy = self
            .egress
            .lock()
            .ok()
            .and_then(|p| p.as_ref().map(runix_sandbox::egress::Proxy::env))
            .unwrap_or_default();
        let mut back = String::new();
        for (key, value) in env.iter().chain(&proxy) {
            let name = if unread(key) {
                key.clone()
            } else {
                let given = format!("{}{key}", runix_sandbox::GIVEN);
                back += &format!("export {key}=\"${given}\"; unset {given}; ");
                given
            };
            exec.arg("--env").arg(&name);
            exec.env(&name, value);
        }
        if back.is_empty() {
            exec.args([&self.name, shell.name()]);
        } else {
            back += "exec \"$0\" \"$@\"";
            exec.args([&self.name, "sh", "-c", &back, shell.name()]);
        }
        exec.args(shell.strict()).args(["-c", command]);
        let ask = || end_inside(&self.name);
        let asked = process::Asked::By(&ask);
        let end = match input {
            Some(input) => process::run_command_fed(exec, deadline, output, input, asked),
            None => process::run_command(exec, deadline, output, asked),
        };
        if let Ok(mut proxy) = self.egress.lock()
            && let Some(proxy) = proxy.as_mut()
        {
            for line in proxy.refused() {
                output.line(Stream::Runix, &line);
            }
        }
        match &self.disk {
            Some(disk) => disk.end(end, output),
            None => end,
        }
    }

    /// Copies the content of `dir` into the workspace, given to the user of the image.
    pub(crate) fn copy_in(
        &self,
        dir: &Path,
        deadline: Option<Instant>,
        output: &Output,
    ) -> Result<(), String> {
        let copied = docker()
            .arg("cp")
            .arg(format!("{}/.", dir.display()))
            .arg(format!("{}:{WORKSPACE}", self.name))
            .output()
            .map_err(|e| e.to_string())?;
        if !copied.status.success() {
            return Err(reason(&copied));
        }
        give_workspace(&self.name, self.user.as_deref(), deadline, output);
        Ok(())
    }

    /// What a command of RUNIX itself writes, run in the workspace as the user of the
    /// image.
    pub(crate) fn ask(&self, script: &str) -> Result<String, String> {
        let out = docker()
            .args(["exec", "--workdir", WORKSPACE, &self.name, "sh", "-c"])
            .arg(script)
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(reason(&out))
        }
    }

    /// What ran in it consumed: the CPU time in milliseconds, the most memory it held at
    /// once and what its workspace holds, in bytes. The kernel says it to the container
    /// itself, wherever its Docker is; none when its image has no `cat`, or its runtime a
    /// kernel of its own.
    pub(crate) fn consumed(&self) -> Option<Usage> {
        let mut asked = docker();
        asked.args([
            "exec",
            "--workdir",
            WORKSPACE,
            &self.name,
            "sh",
            "-c",
            CONSUMED,
        ]);
        let answer = looked(asked, Duration::from_secs(10))?;
        let (cpu_ms, memory, disk) = told(&answer)?;
        // Its only way out, when it has a proxy to some hosts.
        let through = self.egress.lock().ok();
        let through = through.and_then(|p| p.as_ref().map(|p| p.carried()));
        let network = through.or_else(|| carried(&answer));
        Some(Usage {
            cpu_ms,
            memory,
            disk,
            received: network.map(|n| n.0),
            sent: network.map(|n| n.1),
        })
    }

    /// What the step that ended wrote for RUNIX ([`crate::handed`]), no longer there then:
    /// the variables, and the artifacts.
    pub(crate) fn handed(
        &self,
        deadline: Option<Instant>,
        output: &Output,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let (file, uploads) = (crate::handed::FILE, crate::handed::UPLOADS);
        let most = crate::handed::MOST + 1;
        let mut exec = docker();
        exec.args(["exec", "--workdir", WORKSPACE, &self.name, "sh", "-c"])
            .arg(format!(
                "take() {{ if [ -f $1 ]; then head -c {most} $1 && rm -f $1; fi; }}; take {file} && printf '\\000' && take {uploads}"
            ));
        let began = Instant::now();
        let out = answer(exec, &|| {
            over(deadline, output) || began.elapsed() >= KILL_WAIT
        })?;
        if !out.status.success() {
            return Err(reason(&out));
        }
        // The last one is ours; another is that of a file that is no text, and refused.
        let between = out.stdout.iter().rposition(|b| *b == 0);
        let between = between.ok_or("what the step wrote for the next ones is cut")?;
        Ok((
            out.stdout[..between].to_vec(),
            out.stdout[between + 1..].to_vec(),
        ))
    }

    /// Puts in the workspace what `make` writes, a tar archive, given to the user of the
    /// image. Nothing of it is written on this machine.
    pub(crate) fn put(
        &self,
        make: impl FnOnce(&mut dyn Write) -> Result<(), String>,
        deadline: Option<Instant>,
        output: &Output,
    ) -> Result<(), String> {
        let mut cp = docker();
        cp.args(["cp", "-", &format!("{}:{WORKSPACE}", self.name)])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cp.spawn().map_err(|e| e.to_string())?;
        let made = match child.stdin.take() {
            Some(mut to) => make(&mut to),
            None => Err("nothing to write to".into()),
        };
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        both(made, &out)?;
        give_workspace(&self.name, self.user.as_deref(), deadline, output);
        Ok(())
    }

    /// Gives `take` `relative` (a path of the workspace, `.` for all of it) as a tar
    /// archive, as it is read: nothing of it is written on this machine.
    pub(crate) fn get<T>(
        &self,
        relative: &str,
        take: impl FnOnce(&mut dyn Read) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut cp = docker();
        cp.args(["cp", &format!("{}:{WORKSPACE}/{relative}", self.name), "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cp.spawn().map_err(|e| e.to_string())?;
        let taken = match child.stdout.take() {
            Some(mut from) => take(&mut from),
            None => Err("nothing to read from".into()),
        };
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        both(taken, &out)
    }

    /// Stops what the steps left running in it (a daemon of Gradle…), that would write
    /// in the folders as they are read.
    pub(crate) fn quiet(&self) {
        kill_inside(&self.name);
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

/// How a copy ended, this side of its pipe and that of Docker: when both failed, the one
/// that failed first says why, the other says that its pipe was closed.
fn both<T>(here: Result<T, String>, there: &std::process::Output) -> Result<T, String> {
    if there.status.success() {
        return here;
    }
    let why = reason(there);
    match here {
        Err(e) if why.contains("pipe") || why.contains("EOF") => Err(e),
        _ => Err(why),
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
        remove(&self.name);
    }
}

/// Removes a container, with the volumes of its image.
fn remove(name: &str) {
    let _ = docker()
        .args(["rm", "--force", "--volumes", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A network of Docker, removed when the test ends.
    struct Made(String);

    impl Made {
        fn named(what: &str) -> Made {
            Made(format!("runix-test-{what}-{}", std::process::id()))
        }

        fn inspect(&self, format: &str) -> String {
            let out = docker()
                .args(["network", "inspect", "--format", format, &self.0])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", reason(&out));
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }
    }

    impl Drop for Made {
        fn drop(&mut self) {
            let _ = docker().args(["network", "rm", &self.0]).output();
        }
    }

    /// With the real Docker: networks set as an administrator sets the usual one, and
    /// those made on their model.
    #[test]
    fn what_a_container_says_it_consumed_is_read_with_either_cgroup() {
        let two = "usage_usec 1234567\nusage_nsec \nmemory 104857600\ndisk 2048\n";
        assert_eq!(told(two), Some((1234, 104_857_600, Some(2_097_152))));
        let one = "usage_nsec 2500000000\nmemory 4096\ndisk \n";
        assert_eq!(told(one), Some((2500, 4096, None)));
        let devices = "disk 2048\nInter-|   Receive  |  Transmit\n face |bytes    packets|bytes packets\n    lo:     700 9 0 0 0 0 0 0     700 9 0 0 0 0 0 0\n  eth0: 5000000 4000 0 0 0 0 0 0   60000 900 0 0 0 0 0 0\n  eth1:      10 1 0 0 0 0 0 0   5 1 0 0 0 0 0 0\n";
        assert_eq!(carried(devices), Some((5_000_010, 60_005)));
        assert_eq!(
            carried("    lo: 7 1 0 0 0 0 0 0 7 1 0 0 0 0 0 0\n"),
            Some((0, 0))
        );
        assert_eq!(carried(two), None);
        // A kernel of its own, that says nothing.
        for nothing in [
            "",
            "usage_nsec \nmemory \ndisk 12\n",
            "usage_usec 12\nmemory \n",
        ] {
            assert_eq!(told(nothing), None);
        }
    }

    #[test]
    fn gvisor_shares_its_files_or_is_refused() {
        let runtime =
            |path: &str, args: &[&str]| serde_json::json!({ "path": path, "runtimeArgs": args });
        let shares = |path, args| super::shares_its_files("strong", &runtime(path, args));
        assert_eq!(shares("runc", &[]), Ok(()));
        assert_eq!(
            shares(
                "/usr/bin/runsc",
                &["--overlay2=none", "--file-access=shared"]
            ),
            Ok(())
        );
        let e = shares("/usr/bin/runsc", &["--file-access=shared"]).unwrap_err();
        assert!(
            e.starts_with("`strong` is gVisor without --overlay2=none: "),
            "{e}"
        );
        let none = serde_json::json!({ "path": "runsc" });
        assert!(super::shares_its_files("runsc", &none).is_err());
    }

    #[test]
    fn the_resolvers_a_container_can_reach() {
        let own = "# made by\nnameserver 127.0.0.53\nsearch lan\noptions edns0\n";
        let systemd =
            "nameserver 192.168.1.1\nnameserver fe80::1%eth0\nnameserver ::1\nsearch lan\n";
        assert_eq!(
            super::resolvers(&[own, systemd]),
            "nameserver 192.168.1.1\nnameserver fe80::1%eth0\nsearch lan\n"
        );
        assert_eq!(
            super::resolvers(&["nameserver 10.0.0.2\n", systemd]),
            "nameserver 10.0.0.2\n"
        );
        assert!(super::resolvers(&[own, ""]).contains("8.8.8.8"));
    }

    #[test]
    fn a_network_is_made_as_the_usual_one_is() {
        if let Err(e) = available() {
            eprintln!("skipped: Docker: {e}");
            return;
        }
        let label = ["--label".to_owned(), "runix=test".to_owned()];
        // The usual size of a packet is not said, a smaller one is.
        for (what, mtu, said) in [("small", 1400, "1400"), ("same", 1500, "")] {
            let usual = Made::named(&format!("usual-{what}"));
            let set = Usual {
                mtu: Some(mtu),
                ipv6: false,
            };
            assert_eq!(make_network(&usual.0, &label, &set), Ok(None));
            let made = Made::named(what);
            assert_eq!(
                make_network(&made.0, &label, &Usual::of(&usual.0)),
                Ok(None)
            );
            assert_eq!(option(&made.0, MTU).as_deref(), Some(said));
            assert_eq!(made.inspect("{{index .Labels \"runix\"}}"), "test");
        }
        // With IPv6 when the usual one has it; without, and said, where Docker cannot.
        let made = Made::named("six");
        let six = Usual {
            mtu: Some(1400),
            ipv6: true,
        };
        let note = make_network(&made.0, &label, &six).unwrap();
        assert_eq!(option(&made.0, MTU).as_deref(), Some("1400"));
        match note {
            None => {
                assert_eq!(made.inspect("{{.EnableIPv6}}"), "true");
                assert!(Usual::of(&made.0).ipv6);
            }
            Some(note) => {
                assert_eq!(made.inspect("{{.EnableIPv6}}"), "false");
                assert!(note.starts_with("no IPv6 in the network `runix-test-six-"));
                eprintln!("{note}");
            }
        }
        // One that is there already is not made again, with a reason.
        let why = make_network(&made.0, &label, &six).unwrap_err();
        assert!(why.contains("already exists"), "{why}");
    }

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
        let text = held(PIDS_LIMIT, &Apart::default()).join(" ");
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
