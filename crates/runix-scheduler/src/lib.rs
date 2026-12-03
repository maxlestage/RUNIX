//! The scheduler places each job on a machine that can run it. A job is not sent to the
//! first free machine: it goes to a compatible one (operating system, architecture,
//! pool, Docker for a container), the least loaded of them. When no machine fits, the
//! scheduler says why, machine by machine.
//!
//! It learns from the jobs that passed: between free machines, a job goes to the one
//! where it passed the fastest (the median of its last runs there, [`History`]); a job
//! no machine has run yet goes to the least loaded.
//!
//! Simulated jobs are not placed: no machine runs them.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use runix_runner_agent::Profile;
use runix_workflow::PlannedJob;

/// The runs of a job remembered per machine: its median is taken over these.
pub const REMEMBERED: usize = 5;

/// A job, from one pipeline to the next: the repository, the pipeline, the job (its
/// id, with the values of its matrix).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobKey {
    pub repository: String,
    pub pipeline: String,
    pub job: String,
}

/// How long the jobs took when they passed, machine by machine: the last
/// [`REMEMBERED`] runs of each job on each machine.
#[derive(Clone, Debug, Default)]
pub struct History {
    runs: HashMap<JobKey, HashMap<String, VecDeque<Duration>>>,
}

impl History {
    /// The job passed on the machine, in `took`.
    pub fn record(&mut self, key: JobKey, machine: &str, took: Duration) {
        let runs = self
            .runs
            .entry(key)
            .or_default()
            .entry(machine.to_owned())
            .or_default();
        runs.push_back(took);
        while runs.len() > REMEMBERED {
            runs.pop_front();
        }
    }

    /// How long the job takes on the machine: the median of its last runs there.
    pub fn typical(&self, key: &JobKey, machine: &str) -> Option<Duration> {
        let mut runs: Vec<Duration> = self.runs.get(key)?.get(machine)?.iter().copied().collect();
        if runs.is_empty() {
            return None;
        }
        runs.sort();
        let middle = runs.len() / 2;
        Some(if runs.len() % 2 == 1 {
            runs[middle]
        } else {
            (runs[middle - 1] + runs[middle]) / 2
        })
    }

    /// Whether any machine ran the job.
    pub fn knows(&self, key: &JobKey) -> bool {
        self.runs.get(key).is_some_and(|m| !m.is_empty())
    }

    /// How long the job takes on each of the machines (its median there), in their
    /// order; empty when no machine ran it.
    pub fn of(&self, key: &JobKey, machines: &[&str]) -> Vec<Option<Duration>> {
        if !self.knows(key) {
            return Vec::new();
        }
        machines.iter().map(|m| self.typical(key, m)).collect()
    }
}

/// A duration as people read it: `850 ms`, `42 s`, `3 min 5 s`.
pub fn readable(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", d.as_secs_f64())
    } else {
        let s = d.as_secs();
        format!("{} min {} s", s / 60, s % 60)
    }
}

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
    place_timed(need, slots, &[])
}

/// Places a job that ran before: `took` says how long it takes on each slot (the same
/// order; `None` where it never passed). Among the compatible machines that have room,
/// the one where it passed the fastest; machines it never ran on come after them, the
/// least loaded first. With no time at all, [`place`].
pub fn place_timed(need: &Need, slots: &[Slot], took: &[Option<Duration>]) -> Placement {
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
    // The fastest it passed first; then the lowest load (running / capacity), then the
    // first registered.
    let time = |i: usize| took.get(i).copied().flatten();
    let free = compatible
        .iter()
        .copied()
        .filter(|&i| slots[i].running < slots[i].capacity)
        .min_by(|&a, &b| {
            let load = |i: usize| slots[i].running as f64 / slots[i].capacity.max(1) as f64;
            let by_time = match (time(a), time(b)) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            };
            by_time.then(load(a).total_cmp(&load(b))).then(a.cmp(&b))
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

    fn key(job: &str) -> JobKey {
        JobKey {
            repository: "https://example.org/app.git".into(),
            pipeline: "ci".into(),
            job: job.into(),
        }
    }

    #[test]
    fn the_history_keeps_the_median_of_the_last_runs() {
        let mut history = History::default();
        let build = key("build");
        assert_eq!(history.typical(&build, "linux-01"), None);
        assert!(!history.knows(&build));
        for s in [10, 30, 20] {
            history.record(build.clone(), "linux-01", Duration::from_secs(s));
        }
        assert_eq!(
            history.typical(&build, "linux-01"),
            Some(Duration::from_secs(20))
        );
        history.record(build.clone(), "linux-01", Duration::from_secs(40));
        assert_eq!(
            history.typical(&build, "linux-01"),
            Some(Duration::from_secs(25))
        );
        // Only the last runs count: a slow start is forgotten.
        for _ in 0..REMEMBERED {
            history.record(build.clone(), "linux-01", Duration::from_secs(5));
        }
        assert_eq!(
            history.typical(&build, "linux-01"),
            Some(Duration::from_secs(5))
        );
        assert_eq!(history.typical(&build, "linux-02"), None);
        assert_eq!(history.typical(&key("test"), "linux-01"), None);
        let fleet = ["linux-01", "linux-02", "mac-01"];
        assert_eq!(
            history.of(&build, &fleet),
            vec![Some(Duration::from_secs(5)), None, None]
        );
        assert!(history.of(&key("test"), &fleet).is_empty());
    }

    #[test]
    fn a_job_goes_where_it_passed_the_fastest() {
        let mut fleet = fleet();
        let any_linux = need(Some("linux"), None, None, false);
        let secs = |s| Some(Duration::from_secs(s));
        // Faster on linux-02: it goes there, though linux-01 comes first.
        assert_eq!(
            place_timed(&any_linux, &fleet, &[secs(90), secs(30), None, None]),
            Placement::On(1)
        );
        // Even busier, as long as it has room.
        fleet[1].running = 1;
        assert_eq!(
            place_timed(&any_linux, &fleet, &[secs(90), secs(30), None, None]),
            Placement::On(1)
        );
        // Full: the next fastest.
        fleet[1].running = 2;
        assert_eq!(
            place_timed(&any_linux, &fleet, &[secs(90), secs(30), None, None]),
            Placement::On(0)
        );
        // A machine it passed on comes before one it never ran on.
        fleet[1].running = 0;
        assert_eq!(
            place_timed(&any_linux, &fleet, &[None, secs(300), None, None]),
            Placement::On(1)
        );
        // A time on a machine that cannot run it changes nothing.
        assert_eq!(
            place_timed(&any_linux, &fleet, &[None, None, secs(1), None]),
            Placement::On(0)
        );
        // No time: the least loaded, as always.
        fleet[0].running = 1;
        assert_eq!(place_timed(&any_linux, &fleet, &[]), Placement::On(1));
    }

    #[test]
    fn durations_read_as_people_say_them() {
        assert_eq!(readable(Duration::from_millis(850)), "850 ms");
        assert_eq!(readable(Duration::from_millis(42_300)), "42.3 s");
        assert_eq!(readable(Duration::from_secs(185)), "3 min 5 s");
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
