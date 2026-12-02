//! The scheduler places each job on a machine that can run it. A job is not sent to the
//! first free machine: it goes to a compatible one (operating system, architecture,
//! pool, Docker for a container), the least loaded of them. When no machine fits, the
//! scheduler says why, machine by machine.
//!
//! Simulated jobs are not placed: no machine runs them.

use runix_runner_agent::Profile;
use runix_workflow::PlannedJob;

/// What a job needs from a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Need {
    /// `linux`, `macos`, `windows`.
    pub os: Option<String>,
    /// `arm64`, `x86_64`.
    pub arch: Option<String>,
    /// `mac-native`, `mac-ios`, `linux-heavy`…
    pub pool: Option<String>,
    /// Runs in a container: the machine needs Docker (and the job runs Linux, whatever
    /// the machine runs).
    pub docker: bool,
    /// Starts services (containers) next to its steps: the machine needs Docker.
    pub services: bool,
}

impl Need {
    pub fn of(job: &PlannedJob) -> Need {
        Need {
            os: job.os.clone(),
            arch: job.arch.clone(),
            pool: job.pool.clone(),
            docker: job.container.is_some(),
            services: !job.services.is_empty(),
        }
    }
}

/// What a machine misses to join a pool.
fn pool_requirement(pool: &str) -> &'static str {
    match pool {
        "linux-general" => "a Linux machine",
        "linux-heavy" => "a Linux machine with Docker",
        "mac-native" => "a Mac with Xcode",
        "mac-ios" => "a Mac with Xcode and iOS simulators",
        "mac-release" => "a Mac with Xcode and a signing configuration",
        _ => "a machine registered in it",
    }
}

/// Whether `profile` can run a job that needs `need`, or why not.
pub fn fits(need: &Need, profile: &Profile) -> Result<(), String> {
    let m = &profile.machine;
    if need.services && !profile.has("docker") {
        return Err(format!("{}: no Docker to run its services", m.name));
    }
    if need.docker {
        if !profile.has("docker") {
            return Err(format!("{}: no Docker to run the container", m.name));
        }
        // A container runs Linux on any machine that runs Docker.
        if let Some(os) = &need.os
            && os != "linux"
        {
            return Err(format!("{}: a container runs Linux, not {os}", m.name));
        }
    } else if let Some(os) = &need.os
        && *os != m.platform
    {
        return Err(format!(
            "{}: needs {os}, this machine runs {}",
            m.name, m.platform
        ));
    }
    if let Some(arch) = &need.arch
        && *arch != m.architecture
    {
        return Err(format!(
            "{}: needs {arch}, this machine is {}",
            m.name, m.architecture
        ));
    }
    if let Some(pool) = &need.pool
        && !profile.pools.iter().any(|p| p == pool)
    {
        return Err(format!(
            "{}: not in pool {pool} (it needs {})",
            m.name,
            pool_requirement(pool)
        ));
    }
    Ok(())
}

/// A machine known to the scheduler, and how busy it is. Its profile is borrowed: a
/// placement among a thousand machines copies none of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot<'a> {
    pub profile: &'a Profile,
    pub online: bool,
    /// Jobs running on it now.
    pub running: usize,
    /// Jobs it may run at the same time.
    pub capacity: usize,
}

/// Where a job goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// On this machine (an index of the slots).
    On(usize),
    /// Compatible machines exist, but none is free now: the job waits in the queue.
    Wait(String),
    /// No machine can run it, and why, machine by machine.
    Nowhere(Vec<String>),
}

/// Places a job: the least loaded compatible machine that is online and has room.
pub fn place(need: &Need, slots: &[Slot]) -> Placement {
    let mut reasons = Vec::new();
    let mut compatible = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        if !slot.online {
            reasons.push(format!("{}: offline", slot.profile.machine.name));
            continue;
        }
        match fits(need, slot.profile) {
            Ok(()) => compatible.push(i),
            Err(reason) => reasons.push(reason),
        }
    }
    if compatible.is_empty() {
        if reasons.is_empty() {
            reasons.push("no machine is registered".to_owned());
        }
        return Placement::Nowhere(reasons);
    }
    // The lowest load first (running / capacity), then the first registered.
    let free = compatible
        .iter()
        .copied()
        .filter(|&i| slots[i].running < slots[i].capacity)
        .min_by(|&a, &b| {
            let load = |i: usize| slots[i].running as f64 / slots[i].capacity.max(1) as f64;
            load(a).total_cmp(&load(b)).then(a.cmp(&b))
        });
    match free {
        Some(i) => Placement::On(i),
        None => Placement::Wait(format!(
            "{} compatible, all busy",
            if compatible.len() == 1 {
                "1 machine".to_owned()
            } else {
                format!("{} machines", compatible.len())
            }
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runix_runner_agent::{Capability, Machine};

    fn machine(name: &str, platform: &str, arch: &str, caps: &[&'static str]) -> Profile {
        let capabilities: Vec<Capability> = caps
            .iter()
            .map(|&name| Capability {
                name: name.to_owned(),
                available: true,
                detail: "test".to_owned(),
            })
            .collect();
        let pools = runix_runner_agent::pools(platform, |n| caps.contains(&n));
        Profile {
            machine: Machine {
                name: name.to_owned(),
                platform: platform.to_owned(),
                execution: "real".to_owned(),
                architecture: arch.to_owned(),
                os_version: platform.to_owned(),
                cpus: 4,
                memory: 8 << 30,
                disk_free: 100 << 30,
            },
            capabilities,
            simulators: Vec::new(),
            pools,
        }
    }

    fn fleet() -> Vec<Slot<'static>> {
        let slot = |profile| Slot {
            profile: Box::leak(Box::new(profile)),
            online: true,
            running: 0,
            capacity: 2,
        };
        vec![
            slot(machine("linux-01", "linux", "x86_64", &["docker", "git"])),
            slot(machine("linux-02", "linux", "arm64", &["git"])),
            slot(machine(
                "mac-01",
                "macos",
                "arm64",
                &["xcode", "ios_simulator", "archive"],
            )),
            slot(machine("mac-02", "macos", "x86_64", &[])),
        ]
    }

    fn need(os: Option<&str>, arch: Option<&str>, pool: Option<&str>, docker: bool) -> Need {
        Need {
            os: os.map(str::to_owned),
            arch: arch.map(str::to_owned),
            pool: pool.map(str::to_owned),
            docker,
            services: false,
        }
    }

    #[test]
    fn places_each_job_on_a_compatible_machine() {
        let fleet = fleet();
        assert_eq!(
            place(&need(Some("linux"), None, None, false), &fleet),
            Placement::On(0)
        );
        assert_eq!(
            place(&need(Some("linux"), Some("arm64"), None, false), &fleet),
            Placement::On(1)
        );
        assert_eq!(
            place(&need(Some("macos"), None, Some("mac-ios"), false), &fleet),
            Placement::On(2)
        );
        // A container runs on the machine with Docker only.
        assert_eq!(
            place(&need(Some("linux"), None, None, true), &fleet),
            Placement::On(0)
        );
        // A job that names nothing goes anywhere: the first, least loaded machine.
        assert_eq!(place(&Need::default(), &fleet), Placement::On(0));
    }

    #[test]
    fn explains_why_no_machine_fits() {
        let fleet = fleet();
        let Placement::Nowhere(reasons) = place(
            &need(Some("macos"), None, Some("mac-release"), false),
            &fleet,
        ) else {
            panic!("no machine can sign");
        };
        assert_eq!(reasons.len(), 4, "{reasons:#?}");
        assert!(reasons.contains(&"linux-01: needs macos, this machine runs linux".to_owned()));
        assert!(reasons.contains(
            &"mac-01: not in pool mac-release (it needs a Mac with Xcode and a signing configuration)"
                .to_owned()
        ));
        assert!(reasons.contains(&"mac-02: not in pool mac-release (it needs a Mac with Xcode and a signing configuration)".to_owned()));
        let Placement::Nowhere(reasons) = place(&need(Some("windows"), None, None, false), &[])
        else {
            panic!();
        };
        assert_eq!(reasons, ["no machine is registered"]);
    }

    #[test]
    fn the_least_loaded_machine_wins_and_a_full_pool_waits() {
        let mut fleet = fleet();
        let any_linux = need(Some("linux"), None, None, false);
        fleet[0].running = 1;
        assert_eq!(place(&any_linux, &fleet), Placement::On(1));
        fleet[1].running = 2;
        assert_eq!(place(&any_linux, &fleet), Placement::On(0));
        fleet[0].running = 2;
        assert_eq!(
            place(&any_linux, &fleet),
            Placement::Wait("2 machines compatible, all busy".to_owned())
        );
        fleet[0].online = false;
        fleet[1].online = false;
        let Placement::Nowhere(reasons) = place(&any_linux, &fleet) else {
            panic!();
        };
        assert!(reasons.contains(&"linux-01: offline".to_owned()));
    }

    #[test]
    fn services_need_docker_on_any_system() {
        let mut n = need(Some("macos"), None, None, false);
        n.services = true;
        assert_eq!(
            fits(&n, &machine("mac-02", "macos", "x86_64", &[])),
            Err("mac-02: no Docker to run its services".to_owned())
        );
        assert_eq!(
            fits(&n, &machine("mac-03", "macos", "arm64", &["docker"])),
            Ok(())
        );
    }

    #[test]
    fn a_container_never_lands_on_a_mac_job() {
        let fleet = fleet();
        assert_eq!(
            fits(&need(Some("macos"), None, None, true), fleet[0].profile),
            Err("linux-01: a container runs Linux, not macos".to_owned())
        );
        assert_eq!(
            fits(&need(None, None, None, true), fleet[1].profile),
            Err("linux-02: no Docker to run the container".to_owned())
        );
    }
}
