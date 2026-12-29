//! The scheduler places each job on a machine that can run it. A job is not sent to the
//! first free machine: it goes to a compatible one (operating system, architecture,
//! pool, Docker for a container), the least loaded of them. When no machine fits, the
//! scheduler says why, machine by machine.
//!
//! A machine has room for a job while it runs fewer jobs than its capacity, and while
//! the CPUs, the memory, the disk and the GPUs the job asks for are not held by those it
//! runs ([`Taken`]). An idle machine always has room.
//!
//! It learns from the jobs that passed: between free machines, a job that keeps a cache
//! goes first to a machine that holds it (its result may be reused there), then to the
//! one where it passed the fastest (the median of its last runs there, [`History`]); a
//! job no machine has run yet goes to the least loaded. A machine under strain, as its
//! agent measured it ([`Measured`]), comes after those that are not.
//!
//! It predicts, too: among the jobs ready to run, those that failed the most in their
//! last runs are handed out first, so that a failure is known sooner. Nothing is
//! skipped for it: a job that did not run never counts as passed.
//!
//! Simulated jobs are not placed: no machine runs them.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, SystemTime};

use runix_runner_agent::{Most, Profile};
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

    /// How long the job takes, whichever machine runs it: the median of its last runs
    /// on each, when there are three at least to tell from.
    pub fn usual(&self, key: &JobKey) -> Option<Duration> {
        let mut runs: Vec<Duration> = self.runs.get(key)?.values().flatten().copied().collect();
        if runs.len() < 3 {
            return None;
        }
        runs.sort();
        Some(runs[runs.len() / 2])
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
    /// Its repository is cloned there first: the machine needs Git.
    pub cloned: bool,
}

impl Need {
    /// A job a server hands out: the machine clones its repository first.
    pub fn cloned(job: &PlannedJob) -> Need {
        Need {
            cloned: true,
            ..Need::of(job)
        }
    }

    pub fn of(job: &PlannedJob) -> Need {
        Need {
            cloned: false,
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

/// What jobs hold of a machine while they run there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    pub cpus: u64,
    /// Bytes.
    pub memory: u64,
    /// Bytes.
    pub disk: u64,
    pub gpus: u64,
}

impl Taken {
    /// What a job holds of a machine whose owner gives each job `most`: what it asks
    /// for, or else that limit; and that limit for each of its services, which have it
    /// too. A job that asks for nothing, where there is no limit, holds nothing.
    pub fn by(job: &PlannedJob, most: &Most) -> Taken {
        let need = Need::of(job);
        let services = job.services.len() as u64;
        let cpus = most.cpus.map_or(0, u64::from);
        let memory = most.memory.unwrap_or(0);
        Taken {
            cpus: need
                .cpu
                .map_or(cpus, u64::from)
                .saturating_add(cpus.saturating_mul(services)),
            memory: need
                .memory
                .unwrap_or(memory)
                .saturating_add(memory.saturating_mul(services)),
            disk: need.disk.or(most.disk).unwrap_or(0),
            gpus: need.gpu.map_or(0, u64::from),
        }
    }

    pub fn is_none(&self) -> bool {
        *self == Taken::default()
    }

    /// What is held of a machine that has `cpus`, `memory` and `gpus`, when something is:
    /// `4 of 8 CPUs, 8 GB of 16 GB reserved`.
    pub fn of_machine(&self, cpus: usize, memory: u64, gpus: u32) -> Option<String> {
        let mut held = Vec::new();
        for (what, taken, total) in [
            ("CPU", self.cpus, cpus as u64),
            ("GPU", self.gpus, u64::from(gpus)),
        ] {
            if taken > 0 {
                let s = if total == 1 { "" } else { "s" };
                held.push(format!("{taken} of {total} {what}{s}"));
            }
        }
        if self.memory > 0 {
            let of = match memory {
                0 => " of memory".to_owned(),
                total => format!(" of {}", size(total)),
            };
            held.insert(
                usize::from(self.cpus > 0),
                format!("{}{of}", size(self.memory)),
            );
        }
        if self.disk > 0 {
            held.push(format!("{} of disk", size(self.disk)));
        }
        (!held.is_empty()).then(|| format!("{} reserved", held.join(", ")))
    }
}

impl std::iter::Sum for Taken {
    fn sum<I: Iterator<Item = Taken>>(jobs: I) -> Taken {
        jobs.fold(Taken::default(), |a, b| Taken {
            cpus: a.cpus.saturating_add(b.cpus),
            memory: a.memory.saturating_add(b.memory),
            disk: a.disk.saturating_add(b.disk),
            gpus: a.gpus.saturating_add(b.gpus),
        })
    }
}

/// What a machine uses now, as its agent measured it a moment ago.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Measured {
    /// Its load average over one minute, once it is known.
    pub load: Option<f64>,
    /// The memory new work can still have, in bytes; none when it was not measured.
    pub memory: Option<u64>,
}

/// What a machine misses to join a pool.
fn pool_requirement(pool: &str) -> &'static str {
    match pool {
        "linux-general" => "a Linux machine",
        "linux-heavy" => "a Linux machine with Docker",
        "mac-native" => "a Mac with Xcode",
        "mac-ios" => "a Mac with Xcode and iOS simulators",
        "mac-release" => {
            "a Mac with Xcode and a signing configuration, which no agent looks for yet: none joins it"
        }
        "mac-tvos" => "a Mac with Xcode and tvOS simulators",
        "mac-watchos" => "a Mac with Xcode and watchOS simulators",
        "mac-visionos" => "a Mac with Xcode and visionOS simulators",
        _ => "a machine of the runner group of that name",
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
    // Only when its agent says so: every job would fail there, at once.
    if need.cloned
        && let Some(git) = profile.capabilities.iter().find(|c| c.name == "git")
        && !git.available
    {
        return Err(format!(
            "{}: {}: it cannot clone the repository",
            m.name, git.detail
        ));
    }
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
#[derive(Clone, Debug, PartialEq)]
pub struct Slot<'a> {
    pub profile: &'a Profile,
    pub online: bool,
    /// Online, it asks for no job any more: none is kept for it, it may be gone.
    pub away: bool,
    /// Jobs running on it now.
    pub running: usize,
    /// Jobs it may run at the same time.
    pub capacity: usize,
    /// What the jobs running on it hold.
    pub taken: Taken,
    /// What it measured of itself; none when it says nothing, or no longer does.
    pub measured: Option<Measured>,
}

/// Why a machine that can run a job has no room for it now.
enum Full {
    /// It runs as many jobs as it may.
    Jobs,
    /// It has room, and asks for no job any more.
    Away,
    /// It may run one more, but not one that asks for so much: why.
    Short(String),
}

impl Slot<'_> {
    /// Whether a job this machine can run ([`fits`]) has room there now. A machine that
    /// runs nothing always has: what it has in all was looked at already.
    fn room(&self, need: &Need) -> Result<(), Full> {
        if self.running >= self.capacity {
            return Err(Full::Jobs);
        }
        if self.away {
            return Err(Full::Away);
        }
        if self.running == 0 {
            return Ok(());
        }
        let m = &self.profile.machine;
        let short = |what: String| Err(Full::Short(format!("{}: {what}", m.name)));
        for (what, asked, total, taken) in [
            ("CPU", need.cpu, m.cpus as u64, self.taken.cpus),
            ("GPU", need.gpu, u64::from(m.gpus), self.taken.gpus),
        ] {
            let free = total.saturating_sub(taken);
            if let Some(asked) = asked.map(u64::from)
                && asked > free
            {
                return short(format!(
                    "{free} of {total} {what}{} free, the job asks for {asked}",
                    if total == 1 { "" } else { "s" }
                ));
            }
        }
        // 0: the machine did not say how much it has.
        if let Some(asked) = need.memory
            && m.memory > 0
        {
            let free = m.memory.saturating_sub(self.taken.memory);
            if asked > free {
                return short(format!(
                    "{} of {} of memory free, the job asks for {}",
                    size(free),
                    size(m.memory),
                    size(asked)
                ));
            }
        }
        // What the running jobs wrote already is counted twice, as written and as held:
        // the job may wait a little longer, the disk is never promised twice.
        if let Some(asked) = need.disk
            && m.disk_free > 0
        {
            let free = m.disk_free.saturating_sub(self.taken.disk);
            if asked > free {
                return short(format!(
                    "{} of disk free beside its running jobs, the job asks for {}",
                    size(free),
                    size(asked)
                ));
            }
        }
        // Whatever uses it, jobs or not, it is not there.
        match self.lacks_memory(need) {
            Some(why) => short(why),
            None => Ok(()),
        }
    }

    /// The memory a job asks for is not available on the machine, as it measured it.
    fn lacks_memory(&self, need: &Need) -> Option<String> {
        let (asked, available) = (need.memory?, self.measured?.memory?);
        (asked > available).then(|| {
            format!(
                "{} of memory available now, the job asks for {}",
                size(available),
                size(asked)
            )
        })
    }

    /// Why the machine is under strain for this job, if it is: its load is at least
    /// twice its CPUs (well above them, since the load stays high for a minute after a
    /// job), or it has less memory available than the job asks for.
    pub fn strained(&self, need: &Need) -> Option<String> {
        let cpus = self.profile.machine.cpus;
        if let Some(load) = self.measured.and_then(|m| m.load)
            && cpus > 0
            && load.round() >= (2 * cpus) as f64
        {
            return Some(format!("is at {}", self.load(load)));
        }
        self.lacks_memory(need).map(|why| format!("has {why}"))
    }

    /// `load 0.4 on 8 CPUs`.
    fn load(&self, load: f64) -> String {
        let cpus = self.profile.machine.cpus;
        format!(
            "load {load:.1} on {cpus} CPU{}",
            if cpus == 1 { "" } else { "s" }
        )
    }
}

/// Where a job goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// On this machine (an index of the slots).
    On(usize),
    /// Compatible machines exist, but none is free now: the job waits in the queue.
    Wait(String),
    /// Compatible machines may run one more job, but none has free what this one asks
    /// for, or is given to it now: it waits, and why, machine by machine.
    NoRoom(String),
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
/// compatible machines that have room: those under strain last ([`Slot::strained`]);
/// those that hold its cache first; then the one where it passed the fastest, machines it
/// never passed on after them; then the least loaded. With nothing known, [`place`].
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
    let mut free = Vec::new();
    let mut full = Vec::new();
    let mut short = Vec::new();
    let mut away = Vec::new();
    for &i in &compatible {
        match slots[i].room(need) {
            Ok(()) => free.push((i, slots[i].strained(need).is_some())),
            Err(Full::Jobs) => full.push(i),
            Err(Full::Away) => away.push(format!(
                "{}: asks for no job any more (stopped, or cut off from the server)",
                slots[i].profile.machine.name
            )),
            Err(Full::Short(why)) => short.push(why),
        }
    }
    // Not under strain first, which orders and refuses nothing: when all are, or none
    // says, the rest decides. Its cache next; the fastest it passed; then the lowest load
    // (running / capacity), then the first registered.
    let time = |i: usize| known.took(i);
    let best = free.into_iter().min_by(|&(a, tired_a), &(b, tired_b)| {
        let load = |i: usize| slots[i].running as f64 / slots[i].capacity.max(1) as f64;
        let by_time = match (time(a), time(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        tired_a
            .cmp(&tired_b)
            .then(known.warm(b).cmp(&known.warm(a)))
            .then(by_time)
            .then(load(a).total_cmp(&load(b)))
            .then(a.cmp(&b))
    });
    if let Some((i, _)) = best {
        return Placement::On(i);
    }
    let busy = |i: usize| format!("{}: busy", slots[i].profile.machine.name);
    if short.is_empty() && !away.is_empty() {
        away.extend(full.into_iter().map(busy));
        return Placement::Wait(away.join("; "));
    }
    if short.is_empty() {
        return Placement::Wait(format!(
            "{} compatible, all busy",
            if compatible.len() == 1 {
                "1 machine".to_owned()
            } else {
                format!("{} machines", compatible.len())
            }
        ));
    }
    short.extend(away);
    short.extend(full.into_iter().map(busy));
    Placement::NoRoom(short.join("; "))
}

/// The machine to leave empty itself for a job that no machine has room for: of those
/// that can run it, the one that runs the fewest jobs, then the first. Given no other
/// job, it runs fewer and fewer: it stays the one, until it has room.
pub fn to_empty(need: &Need, slots: &[Slot]) -> Option<usize> {
    slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.online && !s.away && fits(need, s.profile).is_ok())
        .min_by_key(|(_, s)| s.running)
        .map(|(i, _)| i)
}

/// Why the job goes to machine `on` rather than to the one it would go to if no machine
/// said how loaded it is, when that decided. `names` are those of the slots.
pub fn moved(
    need: &Need,
    slots: &[Slot],
    known: &Known,
    names: &[&str],
    on: usize,
) -> Option<String> {
    if slots.iter().all(|s| s.measured.is_none()) {
        return None;
    }
    let blind: Vec<Slot> = slots
        .iter()
        .map(|s| Slot {
            measured: None,
            ..s.clone()
        })
        .collect();
    let Placement::On(other) = place_known(need, &blind, known) else {
        return None;
    };
    if other == on {
        return None;
    }
    let strain = slots[other].strained(need)?;
    let load = slots[on]
        .measured
        .and_then(|m| m.load)
        .map_or(String::new(), |l| format!(": {}", slots[on].load(l)));
    let why = if known.warm(other) {
        "holds its cache".to_owned()
    } else if let Some(took) = known.took(other) {
        format!("passed it in {}", readable(took))
    } else {
        "runs fewer jobs".to_owned()
    };
    Some(format!(
        "placed on {}, the least loaded{load} ({} {why}, but {strain})",
        names[on], names[other]
    ))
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
            away: false,
            running: 0,
            capacity: 2,
            taken: Taken::default(),
            measured: None,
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
            cloned: false,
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
    fn no_job_is_kept_for_a_machine_that_asks_for_none() {
        let mut fleet = fleet();
        let any_linux = need(Some("linux"), None, None, false);
        assert_eq!(place(&any_linux, &fleet), Placement::On(0));
        fleet[0].away = true;
        assert_eq!(place(&any_linux, &fleet), Placement::On(1));
        // None other: it is waited for, and why is said.
        fleet[1].running = fleet[1].capacity;
        let Placement::Wait(why) = place(&any_linux, &fleet) else {
            panic!("placed");
        };
        assert_eq!(
            why,
            "linux-01: asks for no job any more (stopped, or cut off from the server); linux-02: busy"
        );
        // Nor is it the one left to empty itself.
        assert_eq!(to_empty(&any_linux, &fleet), Some(1));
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
    fn a_machine_without_git_gets_no_job_of_a_repository() {
        let mut bare = machine("box", "linux", "x86_64", &["git"]);
        let any = need(None, None, None, false);
        let cloned = Need {
            cloned: true,
            ..any.clone()
        };
        assert_eq!(fits(&cloned, &bare), Ok(()));
        bare.capabilities[0].available = false;
        bare.capabilities[0].detail = "git is not installed".into();
        assert_eq!(
            fits(&cloned, &bare).unwrap_err(),
            "box: git is not installed: it cannot clone the repository"
        );
        // A job run in the folder where it is started clones nothing.
        assert_eq!(fits(&any, &bare), Ok(()));
        // Not said by its agent: it is not refused for it.
        bare.capabilities.clear();
        assert_eq!(fits(&cloned, &bare), Ok(()));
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
            &"mac-01: not in pool mac-release (it needs a Mac with Xcode and a signing configuration, which no agent looks for yet: none joins it)"
                .to_owned()
        ));
        assert!(reasons.contains(&"mac-02: not in pool mac-release (it needs a Mac with Xcode and a signing configuration, which no agent looks for yet: none joins it)".to_owned()));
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
            away: false,
            running: 0,
            capacity: 2,
            taken: Taken::default(),
            measured: None,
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
            away: false,
            running: 0,
            capacity: 2,
            taken: Taken::default(),
            measured: None,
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
            away: false,
            running: 0,
            capacity: 2,
            taken: Taken::default(),
            measured: None,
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

    /// A machine of 4 CPUs, 8 GB, 100 GB of disk and `gpus`, four jobs at once, where jobs
    /// run and hold `taken`.
    fn holding(gpus: u32, running: usize, taken: Taken) -> Slot<'static> {
        let mut profile = machine("box", "linux", "x86_64", &["git"]);
        profile.machine.gpus = gpus;
        Slot {
            profile: Box::leak(Box::new(profile)),
            online: true,
            away: false,
            running,
            capacity: 4,
            taken,
            measured: None,
        }
    }

    #[test]
    fn a_job_waits_for_what_the_running_jobs_hold() {
        let gb = 1u64 << 30;
        let taken = Taken {
            cpus: 2,
            memory: 6 * gb,
            disk: 70 * gb,
            gpus: 1,
        };
        let asks = |f: &dyn Fn(&mut Need)| {
            let mut n = need(Some("linux"), None, None, false);
            f(&mut n);
            n
        };
        for (n, why) in [
            (
                asks(&|n| n.cpu = Some(3)),
                "box: 2 of 4 CPUs free, the job asks for 3",
            ),
            (
                asks(&|n| n.memory = Some(3 * gb)),
                "box: 2 GB of 8 GB of memory free, the job asks for 3 GB",
            ),
            (
                asks(&|n| n.disk = Some(40 * gb)),
                "box: 30 GB of disk free beside its running jobs, the job asks for 40 GB",
            ),
            (
                asks(&|n| n.gpu = Some(2)),
                "box: 1 of 2 GPUs free, the job asks for 2",
            ),
        ] {
            let slot = holding(2, 1, taken);
            assert_eq!(
                place(&n, std::slice::from_ref(&slot)),
                Placement::NoRoom(why.into())
            );
            // Idle, it always has room, whatever is said to be held.
            assert_eq!(place(&n, &[holding(2, 0, taken)]), Placement::On(0));
        }
        // What is left is given to the last byte; a job that asks for nothing only needs
        // a place; and with no place left, that is why it waits.
        let slot = holding(2, 3, taken);
        let all = asks(&|n| {
            n.cpu = Some(2);
            n.memory = Some(2 * gb);
            n.disk = Some(30 * gb);
            n.gpu = Some(1);
        });
        assert_eq!(place(&all, std::slice::from_ref(&slot)), Placement::On(0));
        let full = holding(2, 4, taken);
        assert_eq!(
            place(&all, std::slice::from_ref(&full)),
            Placement::Wait("1 machine compatible, all busy".into())
        );
        let much = asks(&|n| n.cpu = Some(4));
        assert_eq!(
            place(&asks(&|_| {}), std::slice::from_ref(&slot)),
            Placement::On(0)
        );
        assert_eq!(
            place(&much, &[slot, full]),
            Placement::NoRoom("box: 2 of 4 CPUs free, the job asks for 4; box: busy".into())
        );
        // A machine that did not say how much memory it has holds none back.
        let mut unknown = holding(0, 1, taken);
        let mut profile = unknown.profile.clone();
        profile.machine.memory = 0;
        profile.machine.disk_free = 0;
        unknown.profile = Box::leak(Box::new(profile));
        let n = asks(&|n| {
            n.memory = Some(64 * gb);
            n.disk = Some(640 * gb);
        });
        assert_eq!(place(&n, &[unknown]), Placement::On(0));
    }

    #[test]
    fn a_job_holds_what_it_asks_or_what_its_machine_gives() {
        let workflow = runix_workflow::parse(
            "jobs:\n  asks:\n    runner: linux\n    resources: { cpu: 2, memory: 1GB, disk: 5GB, gpu: 1 }\n    steps: [{ run: make }]\n  silent:\n    runner: linux\n    steps: [{ run: make }]\n  served:\n    runner: linux\n    services:\n      db: { image: 'postgres:17' }\n      cache: { image: 'redis:7' }\n    steps: [{ run: make }]\n",
        )
        .unwrap();
        let jobs = runix_workflow::plan(&workflow, &Default::default()).jobs;
        let gb = 1u64 << 30;
        let free = Most::default();
        let asks = Taken {
            cpus: 2,
            memory: gb,
            disk: 5 * gb,
            gpus: 1,
        };
        assert_eq!(Taken::by(&jobs[0], &free), asks);
        assert!(Taken::by(&jobs[1], &free).is_none());
        assert_eq!(
            asks.of_machine(8, 16 * gb, 2).unwrap(),
            "2 of 8 CPUs, 1 GB of 16 GB, 1 of 2 GPUs, 5 GB of disk reserved"
        );
        assert_eq!(Taken::default().of_machine(8, 16 * gb, 2), None);
        assert!(Taken::by(&jobs[2], &free).is_none());
        let most = Most {
            cpus: Some(3),
            memory: Some(2 * gb),
            disk: None,
        };
        assert_eq!(Taken::by(&jobs[0], &most), asks);
        let limit = Taken {
            cpus: 3,
            memory: 2 * gb,
            disk: 0,
            gpus: 0,
        };
        assert_eq!(Taken::by(&jobs[1], &most), limit);
        // Each of its services has that limit too.
        assert_eq!(
            Taken::by(&jobs[2], &most),
            [limit, limit, limit].into_iter().sum()
        );
    }

    #[test]
    fn a_machine_under_strain_comes_last_and_is_never_refused_idle() {
        let load = |load: f64| {
            Some(Measured {
                load: Some(load),
                memory: Some(4 << 30),
            })
        };
        let mut a = holding(0, 0, Taken::default());
        let mut b = holding(0, 1, Taken::default());
        let known = Known {
            warm: vec![true, false],
            took: Vec::new(),
        };
        let names = ["mac-a", "mac-b"];
        let n = need(Some("linux"), None, None, false);
        let both = |a: &Slot<'static>, b: &Slot<'static>| [a.clone(), b.clone()];
        // Nothing measured, or below twice its CPUs (4): where its cache is, as ever.
        a.measured = load(7.4);
        for slots in [both(&a, &b), {
            let mut old = both(&a, &b);
            old[0].measured = None;
            old
        }] {
            assert_eq!(place_known(&n, &slots, &known), Placement::On(0));
            assert_eq!(moved(&n, &slots, &known, &names, 0), None);
        }
        // Under strain: the other, even one that runs a job and says nothing of itself.
        a.measured = load(30.1);
        let slots = both(&a, &b);
        assert_eq!(place_known(&n, &slots, &known), Placement::On(1));
        assert_eq!(
            moved(&n, &slots, &known, &names, 1).unwrap(),
            "placed on mac-b, the least loaded (mac-a holds its cache, but is at load 30.1 on 4 CPUs)"
        );
        b.measured = load(0.4);
        assert_eq!(
            moved(&n, &both(&a, &b), &known, &names, 1).unwrap(),
            "placed on mac-b, the least loaded: load 0.4 on 4 CPUs (mac-a holds its cache, but is at load 30.1 on 4 CPUs)"
        );
        // Both under strain: the order as without measures; alone, it has the job.
        b.measured = load(99.0);
        assert_eq!(place_known(&n, &both(&a, &b), &known), Placement::On(0));
        assert_eq!(place(&n, std::slice::from_ref(&a)), Placement::On(0));

        // Less memory available than the job asks: last while idle, and no room beside
        // another job.
        let mut n = n;
        n.memory = Some(6 << 30);
        a.measured = load(0.1);
        b.measured = None;
        let slots = both(&a, &b);
        assert_eq!(place_known(&n, &slots, &known), Placement::On(1));
        assert_eq!(
            moved(&n, &slots, &known, &names, 1).unwrap(),
            "placed on mac-b, the least loaded (mac-a holds its cache, but has 4 GB of memory available now, the job asks for 6 GB)"
        );
        assert_eq!(place(&n, std::slice::from_ref(&a)), Placement::On(0));
        a.running = 1;
        assert_eq!(
            place(&n, &[a]),
            Placement::NoRoom("box: 4 GB of memory available now, the job asks for 6 GB".into())
        );
    }

    #[test]
    fn the_machine_left_to_empty_itself_is_the_one_that_runs_the_fewest_jobs() {
        let mut n = need(Some("linux"), None, None, false);
        n.cpu = Some(4);
        let slots = |running: [usize; 3]| running.map(|r| holding(0, r, Taken::default()));
        assert_eq!(to_empty(&n, &slots([3, 1, 2])), Some(1));
        assert_eq!(to_empty(&n, &slots([2, 1, 1])), Some(1));
        let mut gone = slots([3, 1, 2]);
        gone[1].online = false;
        assert_eq!(to_empty(&n, &gone), Some(2));
        n.cpu = Some(5);
        assert_eq!(to_empty(&n, &slots([3, 1, 2])), None);
    }

    /// Two Macs with Xcode, one Intel and one with an Apple chip: a job of the pool that
    /// names an architecture goes to that one, and says why not to the other.
    #[test]
    fn the_macs_of_a_pool_are_told_apart_by_their_architecture() {
        let macs = [
            holding_mac("mac-intel", "x86_64"),
            holding_mac("mac-apple", "arm64"),
        ];
        for (i, arch) in ["x86_64", "arm64"].into_iter().enumerate() {
            let n = need(Some("macos"), Some(arch), Some("mac-native"), false);
            assert_eq!(place(&n, &macs), Placement::On(i));
        }
        let n = need(Some("macos"), Some("arm64"), Some("mac-native"), false);
        assert_eq!(
            place(&n, &macs[..1]),
            Placement::Nowhere(vec![
                "mac-intel: needs arm64, this machine is x86_64".into()
            ])
        );
    }

    fn holding_mac(name: &str, arch: &str) -> Slot<'static> {
        Slot {
            profile: Box::leak(Box::new(machine(name, "macos", arch, &["xcode"]))),
            ..holding(0, 0, Taken::default())
        }
    }
}
