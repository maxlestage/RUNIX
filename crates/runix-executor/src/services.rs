//! The services of a job: containers (a database, a queue, a search engine…) started
//! before its steps, on a network of their own, and removed after them, whatever the
//! steps did.
//!
//! A job on the machine reaches a service through a port published on 127.0.0.1; a job
//! in a container joins the network of the services and reaches each one by its name.
//! Either way, the steps get `RUNIX_SERVICE_{NAME}_HOST`, `RUNIX_SERVICE_{NAME}_PORT`
//! (its first port) and `RUNIX_SERVICE_{NAME}_PORT_{PORT}` (each port).
//!
//! The steps start once every service is ready: its `ready` command succeeds in it, or,
//! without one, it runs and its published ports accept connections.

use std::net::{SocketAddr, TcpStream};
use std::process::Stdio;
use std::time::{Duration, Instant};

use runix_workflow::PlannedService;

use crate::docker::{self, docker, reason};
use crate::{Most, Output, Stream};

/// The services of one attempt of a job, removed when dropped.
pub(crate) struct Services {
    network: String,
    containers: Vec<String>,
    /// Their names and addresses there, for containers Docker does not name them to
    /// ([`docker::names_itself`]).
    hosts: Vec<(String, String)>,
    /// What the steps get to reach them.
    pub(crate) env: Vec<(String, String)>,
}

/// `db` → `DB`, `search-1` → `SEARCH_1`.
fn variable(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn running(name: &str) -> bool {
    docker()
        .args(["inspect", "--format", "{{.State.Running}}", name])
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
}

/// The last lines a service wrote: why it did not start.
fn last_words(name: &str, output: &Output) {
    if let Ok(logs) = docker().args(["logs", "--tail", "20", name]).output() {
        for text in [&logs.stdout, &logs.stderr] {
            for line in String::from_utf8_lossy(text).lines() {
                output.line(Stream::Runix, &format!("  {line}"));
            }
        }
    }
}

/// The address a port of a container is published at on this machine.
fn published(name: &str, port: u16) -> Result<SocketAddr, String> {
    let out = docker()
        .args(["port", name, &format!("{port}/tcp")])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(reason(&out));
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().parse::<SocketAddr>().ok())
        .ok_or_else(|| format!("port {port} is not published"))
}

/// What shows the ports that something listens on, in the network of whoever asks.
const PORTS: [&str; 5] = [
    "cat",
    "/proc/net/tcp",
    "/proc/net/tcp6",
    "/proc/net/udp",
    "/proc/net/udp6",
];

/// The ports open to others, as `/proc/net` tells them; none when it was not read. One of
/// the loopback alone is not: what a database is made ready with, before it opens.
fn open(told: &str) -> Option<Vec<u16>> {
    if !told.contains("local_address") {
        return None;
    }
    let port = |line: &str| {
        let mut words = line.split_whitespace().skip(1);
        let (address, port) = words.next()?.split_once(':')?;
        // Listens (TCP), or is bound (UDP).
        if !matches!(words.nth(1)?, "0A" | "07") {
            return None;
        }
        let loopback = match address.len() {
            8 => address.ends_with("7F"),
            _ => {
                address == "00000000000000000000000001000000"
                    || address.starts_with("0000000000000000FFFF0000") && address.ends_with("7F")
            }
        };
        (!loopback).then(|| u16::from_str_radix(port, 16).ok())?
    };
    Some(told.lines().filter_map(port).collect())
}

/// Whether something answers at `address`, behind the proxy of Docker, which takes every
/// connection and closes those that nothing answers.
fn answers(address: &SocketAddr) -> bool {
    use std::io::{ErrorKind, Read};
    let Ok(mut to) = TcpStream::connect_timeout(address, Duration::from_millis(500)) else {
        return false;
    };
    let _ = to.set_read_timeout(Some(Duration::from_millis(300)));
    match to.read(&mut [0]) {
        Ok(read) => read > 0,
        Err(e) => matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
    }
}

/// The port of a service that nothing listens on yet. `beside` is the image of the job,
/// that runs in a container; `over` says that it is not waited for any more.
fn closed(
    name: &str,
    ports: &[u16],
    beside: Option<&str>,
    addresses: &[SocketAddr],
    over: &dyn Fn() -> bool,
) -> Option<u16> {
    let ask = |of: &[&str]| {
        let mut command = docker();
        command.args(of).args(PORTS);
        docker::answer(command, over)
            .ok()
            .and_then(|out| open(&String::from_utf8_lossy(&out.stdout)))
    };
    let first = |open: &dyn Fn(usize, u16) -> bool| {
        let mut each = ports.iter().enumerate();
        each.find(|&(i, &p)| !open(i, p)).map(|(_, &p)| p)
    };
    let inside = ask(&["exec", name]).or_else(|| {
        // An image without `cat`: that of the job, in the network of the service.
        let network = format!("container:{name}");
        ask(&[
            "run",
            "--rm",
            "--label",
            "runix=service",
            "--network",
            &network,
            "--entrypoint",
            "",
            beside?,
        ])
    });
    match inside {
        Some(open) => first(&|_, port| open.contains(&port)),
        // Not known: no answer in time is not one.
        None if over() => ports.first().copied(),
        None => first(&|i, _| addresses.get(i).is_none_or(answers)),
    }
}

impl Services {
    /// Starts them, and waits until each one is ready. `prefix` names their containers
    /// and their network; `job` is the image of the container the steps run in, if they do
    /// (which then joins their network).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        services: &[PlannedService],
        prefix: &str,
        job: Option<&str>,
        most: &Most,
        volumes: &docker::Shared,
        apart: &docker::Apart,
        deadline: Option<Instant>,
        output: &Output,
    ) -> Result<Services, String> {
        let network = format!("{prefix}-net");
        let mut options = vec!["--label".to_owned(), "runix=service".to_owned()];
        options.extend(crate::leftovers::labels());
        // A job in a container goes out through it too.
        let note = docker::make_network(&network, &options, &docker::Usual::read())
            .map_err(|e| format!("cannot create the network of the services: {e}"))?;
        if let Some(note) = note {
            output.line(Stream::Runix, &format!("note: {note}"));
        }
        let mut this = Services {
            network,
            hosts: Vec::new(),
            containers: Vec::new(),
            env: Vec::new(),
        };
        for service in services {
            this.start_one(
                service,
                prefix,
                job.is_some(),
                most,
                volumes,
                apart,
                deadline,
                output,
            )?;
        }
        for service in services {
            this.wait(service, prefix, job, deadline, output)?;
        }
        Ok(this)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_one(
        &mut self,
        service: &PlannedService,
        prefix: &str,
        in_container: bool,
        most: &Most,
        volumes: &docker::Shared,
        apart: &docker::Apart,
        deadline: Option<Instant>,
        output: &Output,
    ) -> Result<(), String> {
        docker::pull(&service.image, None, apart.asked_again, deadline, output)?;
        let name = format!("{prefix}-{}", service.name);
        let mut run = docker();
        run.args(["run", "--detach", "--name", &name])
            .args(["--label", "runix=service"])
            .args(docker::held(docker::SERVICE_PIDS_LIMIT, apart))
            .args(docker::given(most.cpus, most.memory))
            .args(crate::leftovers::labels())
            .args(["--network", &self.network])
            .args(["--network-alias", &service.name])
            .args(volumes.options(&service.volumes))
            .args(docker::hosts(&self.hosts));
        if !in_container {
            for port in &service.ports {
                run.arg("--publish").arg(format!("127.0.0.1::{port}"));
            }
        }
        let env = service.env.iter().map(|(k, v)| (k.clone(), v.clone()));
        // Made, it may not start: removed all the same.
        self.containers.push(name.clone());
        let started = docker::with_env(run, env, &[&service.image]).map_err(|e| e.to_string())?;
        if !started.status.success() {
            return Err(format!(
                "service {}: cannot start {}: {}",
                service.name,
                service.image,
                reason(&started)
            ));
        }
        if (apart.runtime.as_deref()).is_some_and(docker::names_itself) {
            let address = docker::address(&name, &self.network)
                .map_err(|e| format!("service {}: {e}", service.name))?;
            self.hosts.push((service.name.clone(), address));
        }
        let key = variable(&service.name);
        let mut reached = Vec::new();
        for (index, &port) in service.ports.iter().enumerate() {
            let (host, at) = if in_container {
                (service.name.clone(), port)
            } else {
                let address =
                    published(&name, port).map_err(|e| format!("service {}: {e}", service.name))?;
                (address.ip().to_string(), address.port())
            };
            if index == 0 {
                self.env
                    .push((format!("RUNIX_SERVICE_{key}_HOST"), host.clone()));
                self.env
                    .push((format!("RUNIX_SERVICE_{key}_PORT"), at.to_string()));
            }
            self.env
                .push((format!("RUNIX_SERVICE_{key}_PORT_{port}"), at.to_string()));
            reached.push(format!("{port} → {host}:{at}"));
        }
        if service.ports.is_empty() {
            let host = if in_container {
                service.name.clone()
            } else {
                "127.0.0.1".to_owned()
            };
            self.env.push((format!("RUNIX_SERVICE_{key}_HOST"), host));
        }
        output.line(
            Stream::Runix,
            &format!(
                "service {} started from {}{}",
                service.name,
                service.image,
                if reached.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", reached.join(", "))
                }
            ),
        );
        Ok(())
    }

    fn wait(
        &self,
        service: &PlannedService,
        prefix: &str,
        job: Option<&str>,
        deadline: Option<Instant>,
        output: &Output,
    ) -> Result<(), String> {
        let name = format!("{prefix}-{}", service.name);
        let began = Instant::now();
        let mut limit = began + Duration::from_secs(service.timeout);
        if let Some(d) = deadline {
            limit = limit.min(d);
        }
        let addresses: Vec<SocketAddr> = if job.is_some() {
            Vec::new()
        } else {
            service
                .ports
                .iter()
                .filter_map(|&p| published(&name, p).ok())
                .collect()
        };
        loop {
            if output.cancelled() {
                return Err(format!("service {}: cancelled", service.name));
            }
            if !running(&name) {
                output.line(
                    Stream::Runix,
                    &format!("service {} stopped; its last words:", service.name),
                );
                last_words(&name, output);
                return Err(format!(
                    "service {} stopped before it was ready",
                    service.name
                ));
            }
            let mut shut = None;
            let ready = match &service.ready {
                Some(command) => docker()
                    .args(["exec", &name, "sh", "-c", command])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success()),
                None => {
                    shut = closed(&name, &service.ports, job, &addresses, &|| {
                        output.cancelled() || Instant::now() >= limit
                    });
                    shut.is_none()
                }
            };
            if ready {
                output.line(
                    Stream::Runix,
                    &format!(
                        "service {} ready after {:.1}s",
                        service.name,
                        began.elapsed().as_secs_f64()
                    ),
                );
                return Ok(());
            }
            if Instant::now() >= limit {
                output.line(
                    Stream::Runix,
                    &format!("service {} is not ready; its last words:", service.name),
                );
                last_words(&name, output);
                return Err(format!(
                    "service {} not ready after {}s{}",
                    service.name,
                    began.elapsed().as_secs(),
                    shut.map_or(String::new(), |port| format!(
                        ": nothing listens on its port {port}"
                    ))
                ));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// The `docker run` options of the container of a job that reaches them by their names:
    /// on their network, through which it goes out too.
    pub(crate) fn network(&self) -> Vec<String> {
        let mut args = vec!["--network".to_owned(), self.network.clone()];
        args.extend(docker::hosts(&self.hosts));
        args
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        for name in &self.containers {
            let _ = docker()
                .args(["rm", "--force", "--volumes", name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = docker()
            .args(["network", "rm", &self.network])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_ports_open_to_others_are_told() {
        const HEAD: &str =
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid\n";
        let line = |address: &str, state: &str| {
            format!("   0: {address} 00000000:0000 {state} 00000000:00000000 00:00000000 0 0 0\n")
        };
        let told = [
            HEAD.to_owned(),
            line("00000000:1538", "0A"),
            // The loopback alone, and a connection.
            line("0100007F:0CEA", "0A"),
            line("0200000A:18EB", "01"),
            line("00000000000000000000000000000000:23F0", "0A"),
            line("00000000000000000000000001000000:0050", "0A"),
            line("0000000000000000FFFF00000100007F:0051", "0A"),
            line("00000000:0035", "07"),
        ];
        assert_eq!(super::open(&told.concat()), Some(vec![5432, 9200, 53]));
        assert_eq!(super::open(HEAD), Some(vec![]));
        assert_eq!(super::open(""), None);
    }

    #[test]
    fn names_become_variables() {
        assert_eq!(super::variable("db"), "DB");
        assert_eq!(super::variable("search-1"), "SEARCH_1");
    }
}
