//! The scheduler places each job on a machine that can run it. A job is not sent to the
//! first free machine: it goes to a compatible one (operating system, architecture,
//! pool, Docker for a container), the least loaded of them. When no machine fits, the
//! scheduler says why, machine by machine.
//!
//! It learns from the jobs that passed: between free machines, a job that keeps a cache
//! goes first to a machine that holds it (its result may be reused there), then to the
//! one where it passed the fastest (the median of its last runs there, [`History`]); a
//! job no machine has run yet goes to the least loaded.
//!
//! It predicts, too: among the jobs ready to run, those that failed the most in their
//! last runs are handed out first, so that a failure is known sooner. Nothing is
//! skipped for it: a job that did not run never counts as passed.
//!
//! Simulated jobs are not placed: no machine runs them.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, SystemTime};

use runix_runner_agent::Profile;
use runix_workflow::PlannedJob;

/// The runs of a job remembered per machine: its median is taken over these.
pub const REMEMBERED: usize = 5;

/// The last results of a job remembered, for its prediction.
pub const OUTCOMES: usize = 10;

/// How long the cache of an agent keeps a result (that of `runix-cache`): a machine
/// is no longer counted as holding it after that.
pub const CACHE_KEPT: Duration = Duration::from_secs(30 * 24 * 3600);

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
    /// The machines that hold the cache of a job, and since when.
    caches: HashMap<JobKey, HashMap<String, SystemTime>>,
    /// Its last results, on any machine: passed or not.
    outcomes: HashMap<JobKey, VecDeque<bool>>,
}

/// How a job did in its last runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub failed: usize,
    pub runs: usize,
}

impl Record {
    /// How likely it is to fail, from 0 to 1000 (failed / runs).
    pub fn risk(self) -> usize {
        (self.failed * 1000).checked_div(self.runs).unwrap_or(0)
    }
}

/// What is known of a job on each machine, in the order of the slots: empty when
/// nothing is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Known {
    /// It holds the cache of the job.
    pub warm: Vec<bool>,
    /// How long it took there (the median of its last runs).
    pub took: Vec<Option<Duration>>,
}

impl Known {
    pub fn warm(&self, slot: usize) -> bool {
        self.warm.get(slot).copied().unwrap_or(false)
    }

    pub fn took(&self, slot: usize) -> Option<Duration> {
        self.took.get(slot).copied().flatten()
    }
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

    /// The job ended on a machine that ran it: passed, or not (failed, out of time).
    pub fn record_outcome(&mut self, key: JobKey, passed: bool) {
        let outcomes = self.outcomes.entry(key).or_default();
        outcomes.push_back(passed);
        while outcomes.len() > OUTCOMES {
            outcomes.pop_front();
        }
    }

    /// How the job did in its last runs, if it ran.
    pub fn record_of(&self, key: &JobKey) -> Option<Record> {
        let outcomes = self.outcomes.get(key).filter(|o| !o.is_empty())?;
        Some(Record {
            failed: outcomes.iter().filter(|passed| !**passed).count(),
            runs: outcomes.len(),
        })
    }

    /// The order in which ready jobs are handed out: the most likely to fail first,
    /// then in the order given. `jobs` are indexes, with their keys.
    pub fn predicted_order(&self, jobs: &[(usize, &JobKey)]) -> Vec<usize> {
        let mut order: Vec<(usize, usize)> = jobs
            .iter()
            .map(|(i, key)| (*i, self.record_of(key).map_or(0, Record::risk)))
            .collect();
        // Stable: equals keep their order.
        order.sort_by_key(|&(_, risk)| std::cmp::Reverse(risk));
        order.into_iter().map(|(i, _)| i).collect()
    }

    /// The machine kept the result of the job in its cache, `at` that time.
    pub fn record_cache(&mut self, key: JobKey, machine: &str, at: SystemTime) {
        self.caches
            .entry(key)
            .or_default()
            .insert(machine.to_owned(), at);
    }

    /// Whether the machine holds the cache of the job (kept less than [`CACHE_KEPT`]
    /// ago).
    pub fn holds_cache(&self, key: &JobKey, machine: &str) -> bool {
        self.caches
            .get(key)
            .and_then(|m| m.get(machine))
            .is_some_and(|at| at.elapsed().is_ok_and(|age| age < CACHE_KEPT))
    }

    /// What is known of the job on each of the machines, in their order.
    pub fn known(&self, key: &JobKey, machines: &[&str]) -> Known {
        let warm = if self.caches.contains_key(key) {
            machines.iter().map(|m| self.holds_cache(key, m)).collect()
        } else {
            Vec::new()
        };
        Known {
            warm,
            took: self.of(key, machines),
        }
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
    /// The tags the machine must have, all of them (`gpu`, `eu-west`).
    pub labels: Vec<String>,
    /// The CPUs its `resources` give it: the machine has at least as many.
    pub cpu: Option<u32>,
    /// The memory its `resources` give it, in bytes: the machine has at least as much.
    pub memory: Option<u64>,
    /// The disk its `resources` give it, in bytes: the machine has at least as much free.
    pub disk: Option<u64>,
    /// The GPUs its `resources` ask for: the machine has at least as many.
    pub gpu: Option<u32>,
}

impl Need {
    pub fn of(job: &PlannedJob) -> Need {
        Need {
            os: job.os.clone(),
            arch: job.arch.clone(),
            pool: job.pool.clone(),
            docker: job.container.is_some(),
            services: !job.services.is_empty(),
            labels: job.labels.clone(),
            cpu: job.resources.as_ref().and_then(|r| r.cpu),
            gpu: job.resources.as_ref().and_then(|r| r.gpu),
            memory: job
                .resources
                .as_ref()
                .and_then(|r| r.memory.as_deref())
                .and_then(|m| runix_workflow::units::parse_size(m).ok()),
            disk: job
                .resources
                .as_ref()
                .and_then(|r| r.disk.as_deref())
                .and_then(|d| runix_workflow::units::parse_size(d).ok()),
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

/// A size in bytes as a job writes it: `512 MB`, `16 GB`, `1.5 TB` (powers of 1024).
pub fn size(bytes: u64) -> String {
    let units = [
        ("TB", 1u64 << 40),
        ("GB", 1 << 30),
        ("MB", 1 << 20),
        ("KB", 1 << 10),
    ];
    for (unit, factor) in units {
        if bytes >= factor {
            let value = bytes as f64 / factor as f64;
            return if (value - value.round()).abs() < 0.05 {
                format!("{} {unit}", value.round())
            } else {
                format!("{value:.1} {unit}")
            };
        }
    }
    format!("{bytes} B")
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
    // What it asks, against the most its owner gives a job.
    let most = &profile.most;
    let beyond = |asked: Option<u64>, most: Option<u64>| match (asked, most) {
        (Some(asked), Some(most)) if asked > most => Some((asked, most)),
        _ => None,
    };
    if let Some((asked, most)) = beyond(need.cpu.map(u64::from), most.cpus.map(u64::from)) {
        return Err(format!(
            "{}: a job gets {most} CPU{} at most there, this one asks for {asked}",
            m.name,
            if most == 1 { "" } else { "s" }
        ));
    }
    for (what, asked, most) in [
        ("memory", need.memory, most.memory),
        ("disk", need.disk, most.disk),
    ] {
        if let Some((asked, most)) = beyond(asked, most) {
            return Err(format!(
                "{}: a job gets {} of {what} at most there, this one asks for {}",
                m.name,
                size(most),
                size(asked)
            ));
        }
    }
    // What it asks of the machine, against what the machine has (0: it did not say).
    if let Some(cpu) = need.cpu
        && cpu as usize > m.cpus
    {
        return Err(format!(
            "{}: {} CPU{}, the job asks for {cpu}",
            m.name,
            m.cpus,
            if m.cpus == 1 { "" } else { "s" }
        ));
    }
    if let Some(gpu) = need.gpu
        && gpu > m.gpus
    {
        return Err(match m.gpus {
            0 => format!("{}: no GPU, the job asks for {gpu}", m.name),
            1 => format!("{}: 1 GPU, the job asks for {gpu}", m.name),
            n => format!("{}: {n} GPUs, the job asks for {gpu}", m.name),
        });
    }
    if let Some(memory) = need.memory
        && m.memory > 0
        && memory > m.memory
    {
        return Err(format!(
            "{}: {} of memory, the job asks for {}",
            m.name,
            size(m.memory),
            size(memory)
        ));
    }
    if let Some(disk) = need.disk
        && m.disk_free > 0
        && disk > m.disk_free
    {
        return Err(format!(
            "{}: {} of disk free, the job asks for {}",
            m.name,
            size(m.disk_free),
            size(disk)
        ));
    }
    let missing: Vec<&str> = need
        .labels
        .iter()
        .filter(|l| !profile.tags.contains(l))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{}: no tag {} ({})",
            m.name,
            missing.join(", "),
            if profile.tags.is_empty() {
                "it has none".to_owned()
            } else {
                format!("it has {}", profile.tags.join(", "))
            }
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
    place_known(need, slots, &Known::default())
}

/// [`place_known`], with only the times it took.
pub fn place_timed(need: &Need, slots: &[Slot], took: &[Option<Duration>]) -> Placement {
    place_known(
        need,
        slots,
        &Known {
            warm: Vec::new(),
            took: took.to_vec(),
        },
    )
}

/// Places a job that ran before, with what is known of it on each slot. Among the
/// compatible machines that have room: those that hold its cache first; then the one
/// where it passed the fastest, machines it never passed on after them; then the least
/// loaded. With nothing known, [`place`].
pub fn place_known(need: &Need, slots: &[Slot], known: &Known) -> Placement {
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
    // Its cache first; the fastest it passed next; then the lowest load (running /
    // capacity), then the first registered.
    let time = |i: usize| known.took(i);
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
            known
                .warm(b)
                .cmp(&known.warm(a))
                .then(by_time)
                .then(load(a).total_cmp(&load(b)))
                .then(a.cmp(&b))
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
            tags: Vec::new(),
            most: Default::default(),
            machine: Machine {
                gpus: 0,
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
            labels: Vec::new(),
            cpu: None,
            memory: None,
            disk: None,
            gpu: None,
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
    fn a_job_goes_first_where_its_cache_is() {
        let mut fleet = fleet();
        let any_linux = need(Some("linux"), None, None, false);
        let secs = |s| Some(Duration::from_secs(s));
        // Its cache on linux-02, though it passed faster on linux-01.
        let known = Known {
            warm: vec![false, true, false, false],
            took: vec![secs(10), secs(60), None, None],
        };
        assert_eq!(place_known(&any_linux, &fleet, &known), Placement::On(1));
        // Full: the fastest of the others.
        fleet[1].running = 2;
        assert_eq!(place_known(&any_linux, &fleet, &known), Placement::On(0));
        // A cache on a machine that cannot run it changes nothing.
        fleet[1].running = 0;
        let elsewhere = Known {
            warm: vec![false, false, true, false],
            took: Vec::new(),
        };
        assert_eq!(
            place_known(&any_linux, &fleet, &elsewhere),
            Placement::On(0)
        );
    }

    #[test]
    fn a_cache_is_held_for_a_while() {
        let mut history = History::default();
        let build = key("build");
        assert_eq!(history.known(&build, &["a", "b"]), Known::default());
        let now = SystemTime::now();
        history.record_cache(build.clone(), "a", now);
        history.record_cache(
            build.clone(),
            "b",
            now - CACHE_KEPT - Duration::from_secs(1),
        );
        assert!(history.holds_cache(&build, "a"));
        assert!(!history.holds_cache(&build, "b"), "expired");
        assert!(!history.holds_cache(&key("test"), "a"));
        assert_eq!(
            history.known(&build, &["b", "a", "c"]),
            Known {
                warm: vec![false, true, false],
                took: Vec::new(),
            }
        );
    }

    #[test]
    fn the_jobs_that_fail_the_most_are_handed_out_first() {
        let mut history = History::default();
        let (lint, build, test) = (key("lint"), key("build"), key("test"));
        assert_eq!(history.record_of(&build), None);
        // Nothing known: the order of the plan.
        assert_eq!(
            history.predicted_order(&[(0, &lint), (1, &build), (2, &test)]),
            [0, 1, 2]
        );
        for passed in [true, false, true, false] {
            history.record_outcome(build.clone(), passed);
        }
        history.record_outcome(test.clone(), false);
        for _ in 0..3 {
            history.record_outcome(test.clone(), true);
        }
        history.record_outcome(lint.clone(), true);
        assert_eq!(
            history.record_of(&build),
            Some(Record { failed: 2, runs: 4 })
        );
        assert_eq!(history.record_of(&test).map(Record::risk), Some(250));
        assert_eq!(
            history.predicted_order(&[(0, &lint), (1, &build), (2, &test)]),
            [1, 2, 0]
        );
        // Only the last runs count: a job fixed since is not ahead any more.
        for _ in 0..OUTCOMES {
            history.record_outcome(build.clone(), true);
        }
        assert_eq!(
            history.record_of(&build),
            Some(Record {
                failed: 0,
                runs: OUTCOMES
            })
        );
        assert_eq!(
            history.predicted_order(&[(0, &lint), (1, &build), (2, &test)]),
            [2, 0, 1]
        );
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

    #[test]
    fn a_job_with_labels_goes_only_to_a_machine_with_those_tags() {
        let mut fleet = fleet();
        let mut gpu = machine("linux-03", "linux", "x86_64", &["git"]);
        gpu.tags = vec!["gpu".to_owned(), "eu-west".to_owned()];
        fleet.push(Slot {
            profile: Box::leak(Box::new(gpu)),
            online: true,
            running: 0,
            capacity: 2,
        });
        let mut n = need(Some("linux"), None, None, false);
        n.labels = vec!["gpu".to_owned()];
        // linux-01 comes first and is as free: without the label, it would get the job.
        assert_eq!(place(&n, &fleet), Placement::On(4));
        n.labels.push("eu-west".to_owned());
        assert_eq!(place(&n, &fleet), Placement::On(4));
        n.labels = vec!["tpu".to_owned(), "gpu".to_owned()];
        match place(&n, &fleet) {
            Placement::Nowhere(why) => {
                assert!(
                    why.contains(&"linux-01: no tag tpu, gpu (it has none)".to_owned()),
                    "{why:?}"
                );
                assert!(
                    why.contains(&"linux-03: no tag tpu (it has gpu, eu-west)".to_owned()),
                    "{why:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        // Without labels, a tagged machine runs any job it can.
        let plain = need(Some("linux"), Some("x86_64"), None, false);
        assert!(fits(&plain, fleet[4].profile).is_ok());
    }

    #[test]
    fn a_job_goes_only_to_a_machine_with_the_resources_it_asks_for() {
        // The fleet: 4 CPUs, 8 GB of memory and 100 GB free each.
        let fleet = fleet();
        let mut big = machine("linux-03", "linux", "x86_64", &["git"]);
        big.machine.cpus = 16;
        big.machine.memory = 64 << 30;
        big.machine.disk_free = 500 << 30;
        let big = Slot {
            profile: Box::leak(Box::new(big)),
            online: true,
            running: 0,
            capacity: 2,
        };
        let fleet: Vec<Slot> = fleet.into_iter().chain([big]).collect();
        let mut n = need(Some("linux"), None, None, false);
        n.cpu = Some(4);
        n.memory = Some(8 << 30);
        n.disk = Some(100 << 30);
        // Exactly what the small ones have: the first of them.
        assert_eq!(place(&n, &fleet), Placement::On(0));
        n.cpu = Some(8);
        assert_eq!(place(&n, &fleet), Placement::On(4));
        assert_eq!(
            fits(&n, fleet[0].profile),
            Err("linux-01: 4 CPUs, the job asks for 8".to_owned())
        );
        n.cpu = None;
        n.memory = Some(12 << 30);
        assert_eq!(
            fits(&n, fleet[1].profile),
            Err("linux-02: 8 GB of memory, the job asks for 12 GB".to_owned())
        );
        assert_eq!(place(&n, &fleet), Placement::On(4));
        n.memory = None;
        n.disk = Some(150 << 30);
        assert_eq!(
            fits(&n, fleet[0].profile),
            Err("linux-01: 100 GB of disk free, the job asks for 150 GB".to_owned())
        );
        n.disk = Some(1 << 40);
        match place(&n, &fleet) {
            Placement::Nowhere(why) => assert!(
                why.contains(&"linux-03: 500 GB of disk free, the job asks for 1 TB".to_owned()),
                "{why:?}"
            ),
            other => panic!("{other:?}"),
        }
        // The most its owner gives a job counts before what the machine has.
        let mut held = machine("linux-05", "linux", "x86_64", &[]);
        held.most = runix_runner_agent::Most {
            cpus: Some(1),
            memory: Some(2 << 30),
            disk: None,
        };
        let mut asks = need(Some("linux"), None, None, false);
        assert!(fits(&asks, &held).is_ok());
        (asks.cpu, asks.memory) = (Some(1), Some(2 << 30));
        assert!(fits(&asks, &held).is_ok());
        asks.memory = Some(3 << 30);
        assert_eq!(
            fits(&asks, &held),
            Err(
                "linux-05: a job gets 2 GB of memory at most there, this one asks for 3 GB"
                    .to_owned()
            )
        );
        asks.cpu = Some(2);
        assert_eq!(
            fits(&asks, &held),
            Err("linux-05: a job gets 1 CPU at most there, this one asks for 2".to_owned())
        );
        // A machine that does not say its memory or its disk is not held to them.
        let mut unknown = machine("linux-04", "linux", "x86_64", &[]);
        unknown.machine.memory = 0;
        unknown.machine.disk_free = 0;
        n.memory = Some(1 << 40);
        assert!(fits(&n, &unknown).is_ok());
        assert_eq!(size(1536 << 20), "1.5 GB");
        assert_eq!(size(512 << 20), "512 MB");
        assert_eq!(size(10), "10 B");
    }

    #[test]
    fn a_job_that_asks_for_gpus_goes_to_a_machine_that_has_them() {
        let fleet = fleet();
        let mut gpu = machine("linux-gpu", "linux", "x86_64", &["git"]);
        gpu.machine.gpus = 2;
        let gpu = Slot {
            profile: Box::leak(Box::new(gpu)),
            online: true,
            running: 0,
            capacity: 2,
        };
        let fleet: Vec<Slot> = fleet.into_iter().chain([gpu]).collect();
        let mut n = need(Some("linux"), None, None, false);
        n.gpu = Some(1);
        assert_eq!(place(&n, &fleet), Placement::On(4));
        assert_eq!(
            fits(&n, fleet[0].profile),
            Err("linux-01: no GPU, the job asks for 1".to_owned())
        );
        n.gpu = Some(4);
        assert_eq!(
            fits(&n, fleet[4].profile),
            Err("linux-gpu: 2 GPUs, the job asks for 4".to_owned())
        );
        assert!(matches!(place(&n, &fleet), Placement::Nowhere(_)));
    }
}
