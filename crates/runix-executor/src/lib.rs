//! Runs the jobs of a RUNIX pipeline on this machine.
//!
//! A job starts as soon as every job it depends on has passed, and several jobs run at
//! once. Each attempt of a job gets a new, empty working directory, removed afterwards;
//! `checkout` copies the project into it. Every line a step writes goes to the log of
//! the job and to the caller, and every step ends with its exit code. Jobs are stopped
//! when they run out of time, and run again when their retry policy allows it.
//!
//! What this machine cannot do is never pretended: a job marked `simulated` is not run
//! and its result says so, a job that needs another operating system is reported as
//! unavailable, and a job waiting for an approval waits.

pub mod again;
mod checkout;
pub mod docker;
mod ending;
pub mod federation;
pub mod folders;
mod handed;
mod history;
mod images;
mod inside;
pub mod leftovers;
pub mod pieces;
mod places;
mod process;
mod received;
pub mod room;
pub mod rule;
pub mod split;

pub use process::{End, give_back_memory, on_path, run_quietly, run_read};
/// What the shell of a job run to be debugged reads (see [`Single::input`]).
pub use process::{Input, Shell};
/// How a command of the agent itself is run.
pub use process::{Runs, hurry, runs_jobs};
pub use received::{Received, ReceivedFile, wanted};
/// Removes a folder a job may have made read-only in part.
pub use runix_sandbox::remove;
mod services;
mod signing;
mod sources;
pub mod tools;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_workflow::{Action, Context, Execution, Plan, PlannedJob, RetryReason, When};
use sha2::{Digest, Sha256};

use rule::Fate;

/// Where the runs, their logs and their artifacts are kept, inside the project.
pub const RUNS_DIR: &str = ".runix/runs";
pub const ARTIFACTS_DIR: &str = ".runix/artifacts";

/// What happened to a job.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Status {
    Passed,
    /// A step exited with an error (`code` is `None` when the process was killed by a
    /// signal, or could not start).
    Failed {
        step: usize,
        code: Option<i32>,
    },
    /// A step was stopped because the job ran out of time.
    TimedOut {
        step: usize,
    },
    /// Not run: the job is marked `simulated`. Never counted as a real success.
    Simulated,
    /// Not run, for the reason given.
    Skipped(String),
    /// This machine cannot run it, for the reason given.
    Unavailable(String),
    /// Waits for an approval (`manual: true`).
    WaitingApproval,
    /// Not run again: it passed in the run given, which this run retries.
    Reused(u32),
    /// Stopped, or never started, because someone cancelled it: who, or why.
    Cancelled(String),
}

impl Status {
    /// The jobs that depend on it may start.
    pub fn lets_through(&self) -> bool {
        matches!(self, Status::Passed | Status::Simulated | Status::Reused(_))
    }

    /// It failed, or ran out of time: what a job allowed to fail may do.
    pub fn is_failure(&self) -> bool {
        matches!(self, Status::Failed { .. } | Status::TimedOut { .. })
    }

    /// The jobs that depend on a job with this status may start, when it is allowed to
    /// fail (`allow_failure`) or not.
    pub fn lets_through_as(&self, allow_failure: bool) -> bool {
        self.lets_through() || (allow_failure && self.is_failure())
    }
}

/// The files of an artifact, with their SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Artifact {
    pub name: String,
    pub dir: PathBuf,
    /// Path inside the artifact, and its SHA-256 in hexadecimal.
    pub files: Vec<(String, String)>,
}

/// The result of a job.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JobResult {
    pub id: String,
    pub status: Status,
    /// How many times it ran (0 when it did not run).
    pub attempts: u32,
    pub duration: Duration,
    pub log: Option<PathBuf>,
    pub artifacts: Vec<Artifact>,
    /// The tests of its reports (`tests:` steps).
    #[serde(default)]
    pub tests: Vec<runix_tests::TestCase>,
    /// The coverage of its reports (`coverage:` steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<runix_tests::coverage::Coverage>,
    /// What the analysis of its code found (`sarif:` steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<runix_tests::sarif::Findings>,
    /// What its tests let through (`mutants:` steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutants: Option<runix_tests::mutants::Mutants>,
    /// What it gives to the jobs that depend on it (`outputs:`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String>,
    /// What it measured (`measures:` steps), beside what each measure usually is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measures: Option<runix_tests::measures::Measures>,
    /// What its cache decided, when it keeps one: reused, or what invalidated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<runix_cache::Note>,
    /// What its steps consumed on their machine, when it was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// The toolchains it was given, each at the version installed for it: what a replay
    /// installs again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toolchains: Vec<UsedToolchain>,
    /// The images its container and its services were started from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<UsedImage>,
    /// A `reproducible:` job that was built from nothing, as its agent says: an older one,
    /// that does not know the word, does not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clean: bool,
}

impl JobResult {
    /// What its reports say, without a secret: the names and the messages of its tests, of
    /// its findings, of its mutants and of its measures.
    pub fn hide(&mut self, hidden: impl Fn(&str) -> String) {
        for test in &mut self.tests {
            for text in [&mut test.suite, &mut test.name]
                .into_iter()
                .chain(&mut test.message)
                .chain(&mut test.flaky)
            {
                *text = hidden(text);
            }
        }
        for finding in self.findings.iter_mut().flat_map(|f| &mut f.list) {
            finding.message = hidden(&finding.message);
        }
        for survivor in self.mutants.iter_mut().flat_map(|m| &mut m.list) {
            survivor.change = hidden(&survivor.change);
        }
        for measure in self.measures.iter_mut().flat_map(|m| &mut m.list) {
            measure.name = hidden(&measure.name);
        }
    }
}

/// A toolchain a job was given: its language, the version its workflow asked for
/// (`lts`, `22`) and the one it got (`22.12.0`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UsedToolchain {
    pub language: String,
    pub wanted: String,
    pub version: String,
    /// The date of its build, for Python.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// The SHA-256 of the archive it was installed from, on this machine, one day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Where this archive was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// It is the one of `.runix/lock.toml`: the agent says so, an older one does not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

/// An image a job ran in, or a service of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UsedImage {
    /// As its workflow names it.
    pub name: String,
    /// What it was, as its registry names it (`sha256:…`): none for an image built on the
    /// machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// It was asked for by this digest, from `.runix/lock.toml` or the workflow.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

/// What the steps of a job consumed, all its attempts together: on their machine, or in
/// their container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    /// CPU time, user and system, of its steps and the processes they waited for, in
    /// milliseconds.
    pub cpu_ms: u64,
    /// The most memory held at once, in bytes: by one of its processes (its resident
    /// set; on Windows, what it was given), or by its whole container.
    pub memory: u64,
    /// What its workspace held once its steps ended, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<u64>,
    /// What its steps received from the network, in bytes, where they have one of their
    /// own: a container, or a job held to some hosts. That of a machine does not say
    /// what is whose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received: Option<u64>,
    /// What they sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<u64>,
}

/// The size of the files under `dir`, links not followed.
fn size_of(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => size_of(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// The result of the whole pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    /// Every job that had to run really ran and passed.
    Passed,
    /// Passed, but some results are simulated: nothing to publish from them.
    Hybrid,
    Failed,
    /// Stopped at a job that waits for an approval.
    Waiting,
    /// Cancelled before its end.
    Cancelled,
}

/// The report of a run.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    /// The number of the run in this project: 1, 2, 3…
    pub run: u32,
    pub pipeline: String,
    pub branch: Option<String>,
    pub tag: Option<String>,
    pub event: Option<String>,
    /// Its parameters, and their values.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub parameters: std::collections::BTreeMap<String, String>,
    /// When it started, in seconds since 1970.
    pub started_at: u64,
    /// The run this one retries.
    pub retry_of: Option<u32>,
    /// The commit the project was at, when nothing was uncommitted: runs of the same
    /// commit run the same code (what flaky tests are found by).
    #[serde(default)]
    pub commit: Option<String>,
    /// `.runix/runs/<run>`: the logs.
    pub dir: PathBuf,
    pub jobs: Vec<JobResult>,
    pub duration: Duration,
    pub outcome: Outcome,
}

/// Which output a line came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    /// What RUNIX itself says (`$ cargo test`, notes).
    Runix,
    Stdout,
    Stderr,
}

/// What happens during a run, as it happens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Started {
        job: String,
        attempt: u32,
    },
    Line {
        job: String,
        stream: Stream,
        text: String,
    },
    Finished(Box<JobResult>),
}

/// How to run a pipeline.
pub struct Options {
    /// The project: what `checkout` copies, and where `.runix/` is.
    pub project: PathBuf,
    /// Jobs that may run at the same time.
    pub parallel: usize,
    /// Jobs approved in advance (`manual: true`), by name or id; `all` approves them all.
    pub approve: Vec<String>,
    /// Keep the working directories, to look at them afterwards.
    pub keep: bool,
    /// The operating system of this machine (`std::env::consts::OS`).
    pub os: String,
    /// Receives every event.
    pub on_event: Arc<dyn Fn(&Event) + Send + Sync>,
    /// What the pipeline runs for, kept in the record of the run.
    pub context: Context,
    /// The workflow file as it was, kept with the run so that it can be retried as it ran.
    pub source: Option<String>,
    /// Retrying this run: its passing jobs are reused, not run again.
    pub retry: Option<Report>,
    /// What this machine is (detected by its agent): the scheduler checks every job
    /// against it. Without it, only the operating system and Docker are checked.
    pub machine: Option<runix_runner_agent::Profile>,
    /// The secrets available to this run, by name. A job gets only those it names.
    pub secrets: Vec<(String, runix_secrets::Value)>,
    /// The commit of the project, when it is a clean checkout of it.
    pub commit: Option<String>,
    /// The other RUNIX a `federate` step may run a pipeline on (`--peers`).
    pub peers: Vec<federation::Peer>,
    /// The addresses and networks inside a job with `network: restricted` may reach
    /// ([`internal_networks`] of this machine, by default).
    pub internal: Vec<String>,
    /// What its jobs run on this machine see of it, kept apart ([`Single::private`]);
    /// none: they see the machine as their user does.
    pub private: Option<View>,
    /// Set to stop the run: the jobs that run are asked to end, no other starts.
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
}

/// The variable of the agent's environment that names the addresses and networks inside
/// (`10.1.2.0/24, 10.0.0.7`) its jobs with `network: restricted` may reach.
pub const INTERNAL_NETWORKS: &str = "RUNIX_INTERNAL_NETWORKS";

/// The addresses and networks inside the jobs of this machine may reach (none, unless
/// [`INTERNAL_NETWORKS`] names some).
pub fn internal_networks() -> Vec<String> {
    std::env::var(INTERNAL_NETWORKS)
        .unwrap_or_default()
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Options {
    pub fn new(project: impl Into<PathBuf>) -> Options {
        Options {
            project: project.into(),
            parallel: std::thread::available_parallelism().map_or(2, |n| n.get()),
            approve: Vec::new(),
            keep: false,
            os: std::env::consts::OS.to_owned(),
            on_event: Arc::new(|_| {}),
            context: Context::default(),
            source: None,
            retry: None,
            machine: None,
            secrets: Vec::new(),
            commit: None,
            peers: Vec::new(),
            internal: internal_networks(),
            private: None,
            cancel: Arc::default(),
        }
    }

    fn approved(&self, job: &PlannedJob) -> bool {
        self.approve
            .iter()
            .any(|a| a == "all" || *a == job.job || *a == job.id)
    }
}

/// `test (linux, stable)` → `test-linux-stable`: a name for files.
pub fn slug(id: &str) -> String {
    let mut out = String::new();
    for c in id.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

/// The next run number of the project, and its folder.
fn new_run(project: &Path) -> std::io::Result<(u32, PathBuf)> {
    let runs = project.join(RUNS_DIR);
    fs::create_dir_all(&runs)?;
    let last = fs::read_dir(&runs)?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    let mut run = last + 1;
    loop {
        let dir = runs.join(run.to_string());
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((run, dir)),
            // Another run of the project has begun since.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => run += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Runs a pipeline and returns its report.
pub fn run(plan: &Plan, options: &Options) -> std::io::Result<Report> {
    let started = Instant::now();
    let started_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (run, dir) = new_run(&options.project)?;
    if let Some(source) = &options.source {
        fs::write(dir.join(WORKFLOW_FILE), source)?;
    }
    let emit = options.on_event.clone();
    // Asked once, when a job needs it.
    let docker = plan
        .jobs
        .iter()
        .any(|j| j.container.is_some() || !j.services.is_empty())
        .then(docker::available);
    let mut results: Vec<Option<JobResult>> = vec![None; plan.jobs.len()];
    // Jobs handed to a thread.
    let mut handed = vec![false; plan.jobs.len()];
    let mut running = 0usize;
    // Each job can be stopped on its own (fast_finish), or all with the run.
    let stops: Vec<Arc<std::sync::atomic::AtomicBool>> = plan
        .jobs
        .iter()
        .map(|_| Arc::new(std::sync::atomic::AtomicBool::new(false)))
        .collect();
    // fast_finish: the jobs that must pass are done; those still running are stopped.
    let mut finished = false;
    // The run itself was: the same, of all of them.
    let mut interrupted = false;
    let _runs = process::Runs::new();
    let (done_tx, done_rx) = mpsc::channel::<(usize, JobResult)>();
    let context = Arc::new(RunContext {
        run,
        variables: options.context.variables(),
        dir: dir.clone(),
        pipeline: plan.name.clone(),
        project: options.project.clone(),
        keep: options.keep,
        emit: emit.clone(),
        secrets: options.secrets.clone(),
        // Of each job (`stops`).
        cancel: options.cancel.clone(),
        cache: options.project.join(runix_cache::DIR),
        // A peer clones the project where it is, at its commit.
        source: options
            .commit
            .clone()
            .map(|commit| (options.project.display().to_string(), commit)),
        peers: {
            let repository = options.project.display().to_string();
            options
                .peers
                .iter()
                .filter(|p| p.allows(&repository))
                .map(|p| federation::PeerAccess {
                    name: p.name.clone(),
                    url: p.url.clone(),
                    token: p.token.clone(),
                })
                .collect()
        },
        // Of each job, once those it needs are done.
        received: Vec::new(),
        usual: Vec::new(),
        // Nobody types in a local run.
        input: None,
        internal: options.internal.clone(),
        private: options.private.clone(),
        cloned: false,
        most: Most::default(),
        apart: docker::Apart::default(),
        unlimited: false,
    });

    let times = split::local(plan, options);

    loop {
        // Every job whose fate is now known without running it.
        let mut changed = true;
        while changed {
            changed = false;
            for (i, job) in plan.jobs.iter().enumerate() {
                if results[i].is_some() || handed[i] {
                    continue;
                }
                let decided = decide(i, &results, plan, options, docker.as_ref());
                if let Some(status) = decided {
                    // A job that passed before, its artifacts too: those after it may
                    // work on them.
                    let before = match (&status, &options.retry) {
                        (Status::Reused(_), Some(previous)) => {
                            previous.jobs.iter().find(|j| j.id == job.id)
                        }
                        _ => None,
                    };
                    let result = JobResult {
                        id: job.id.clone(),
                        status,
                        attempts: 0,
                        duration: Duration::ZERO,
                        log: None,
                        artifacts: before.map_or_else(Vec::new, |j| j.artifacts.clone()),
                        tests: Vec::new(),
                        coverage: None,
                        findings: None,
                        mutants: None,
                        outputs: before.map(|j| j.outputs.clone()).unwrap_or_default(),
                        measures: None,
                        cache: None,
                        usage: None,
                        toolchains: Vec::new(),
                        images: Vec::new(),
                        clean: false,
                    };
                    emit(&Event::Finished(Box::new(result.clone())));
                    results[i] = Some(result);
                    changed = true;
                }
            }
        }
        let mut stop_all = None;
        // fast_finish: once every job that must pass is done, the pipeline ends; the
        // jobs allowed to fail that are not done are cancelled.
        if plan.fast_finish
            && !finished
            && plan
                .jobs
                .iter()
                .zip(&results)
                .all(|(job, result)| job.allow_failure || result.is_some())
        {
            finished = true;
            stop_all = Some(FAST_FINISH);
        }
        if !interrupted && options.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            interrupted = true;
            stop_all = Some(INTERRUPTED);
        }
        if let Some(why) = stop_all {
            for (i, job) in plan.jobs.iter().enumerate() {
                if results[i].is_some() {
                    continue;
                }
                if handed[i] {
                    stops[i].store(true, std::sync::atomic::Ordering::Relaxed);
                } else {
                    let result = JobResult {
                        id: job.id.clone(),
                        status: Status::Cancelled(why.to_owned()),
                        attempts: 0,
                        duration: Duration::ZERO,
                        log: None,
                        artifacts: Vec::new(),
                        tests: Vec::new(),
                        coverage: None,
                        findings: None,
                        mutants: None,
                        outputs: Default::default(),
                        measures: None,
                        cache: None,
                        usage: None,
                        toolchains: Vec::new(),
                        images: Vec::new(),
                        clean: false,
                    };
                    emit(&Event::Finished(Box::new(result.clone())));
                    results[i] = Some(result);
                }
            }
        }
        // Start what is ready, up to the limit.
        for (i, job) in plan.jobs.iter().enumerate() {
            if running >= options.parallel.max(1) {
                break;
            }
            if results[i].is_some() || handed[i] || fate(plan, i, &results) != Fate::Ready {
                continue;
            }
            handed[i] = true;
            running += 1;
            let mut job = job.clone();
            runix_workflow::outputs::give(&mut job, &plan.jobs, i, |n| {
                results[n].as_ref().map(|r| &r.outputs)
            });
            if let Some(times) = times.get(&job.job) {
                job.times = times.clone();
            }
            rule::tell(&mut job, plan, i, |n| {
                results[n].as_ref().map(|r| &r.status)
            });
            let context = RunContext {
                cancel: stops[i].clone(),
                received: received_from(&job, &results),
                ..(*context).clone()
            };
            let tx = done_tx.clone();
            std::thread::spawn(move || {
                let result = run_job(&job, &context);
                let _ = tx.send((i, result));
            });
        }
        if running == 0 {
            break;
        }
        let (i, result) = match done_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(done) => done,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        running -= 1;
        // Stopped by fast_finish: said so.
        let result = match result.status {
            Status::Cancelled(_) if finished || interrupted => JobResult {
                status: Status::Cancelled(
                    if interrupted {
                        INTERRUPTED
                    } else {
                        FAST_FINISH
                    }
                    .to_owned(),
                ),
                ..result
            },
            _ => result,
        };
        emit(&Event::Finished(Box::new(result.clone())));
        results[i] = Some(result);
    }

    let jobs: Vec<JobResult> = results
        .into_iter()
        .zip(&plan.jobs)
        .map(|(r, job)| {
            r.unwrap_or_else(|| JobResult {
                id: job.id.clone(),
                status: Status::Skipped("never started".to_owned()),
                attempts: 0,
                duration: Duration::ZERO,
                log: None,
                artifacts: Vec::new(),
                tests: Vec::new(),
                coverage: None,
                findings: None,
                mutants: None,
                outputs: Default::default(),
                measures: None,
                cache: None,
                usage: None,
                toolchains: Vec::new(),
                images: Vec::new(),
                clean: false,
            })
        })
        .collect();
    let outcome = outcome_of(plan, &jobs);
    let report = Report {
        run,
        pipeline: plan.name.clone(),
        branch: options.context.branch.clone(),
        tag: options.context.tag.clone(),
        event: options.context.event.clone(),
        parameters: (plan.parameters.iter())
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        started_at,
        retry_of: options.retry.as_ref().map(|r| r.run),
        commit: options.commit.clone(),
        dir,
        jobs,
        duration: started.elapsed(),
        outcome,
    };
    let record = serde_json::to_string_pretty(&report).map_err(std::io::Error::other)?;
    fs::write(report.dir.join(RECORD_FILE), record)?;
    Ok(report)
}

/// The record of a run, written when it ends.
pub const RECORD_FILE: &str = "run.json";
/// The workflow as it was when the run started.
pub const WORKFLOW_FILE: &str = "workflow.yml";

/// The record of run `run` of the project.
pub fn load(project: &Path, run: u32) -> std::io::Result<Report> {
    let path = project
        .join(RUNS_DIR)
        .join(run.to_string())
        .join(RECORD_FILE);
    let text = fs::read_to_string(&path)?;
    serde_json::from_str(&text).map_err(std::io::Error::other)
}

/// Every recorded run of the project, the latest first. A run still going, or stopped
/// before its end, has no record and is left out.
pub fn history(project: &Path) -> Vec<Report> {
    let Ok(entries) = fs::read_dir(project.join(RUNS_DIR)) else {
        return Vec::new();
    };
    let mut runs: Vec<u32> = entries
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    runs.sort_unstable_by(|a, b| b.cmp(a));
    runs.into_iter()
        .filter_map(|run| load(project, run).ok())
        .collect()
}

fn fate(plan: &Plan, i: usize, results: &[Option<JobResult>]) -> Fate {
    rule::fate(
        plan,
        i,
        |n| results[n].as_ref().map(|r| &r.status),
        |n| results[n].as_ref().map(|r| &r.outputs),
    )
}

/// The artifacts `job` downloads, as the jobs of this run kept them.
fn received_from(job: &PlannedJob, results: &[Option<JobResult>]) -> Vec<Received> {
    let kept = |from: &str, name: &str| {
        let result = results.iter().flatten().find(|r| r.id == from)?;
        let artifact = result.artifacts.iter().find(|a| a.name == name)?;
        Some(ReceivedFile::of(artifact))
    };
    received::wanted(job)
        .map(|(from, name)| Received {
            job: from.to_owned(),
            name: name.to_owned(),
            files: kept(from, name).ok_or_else(|| format!("job {from} kept no artifact `{name}`")),
        })
        .collect()
}

/// The status of a job that will not run, once that is known.
fn decide(
    i: usize,
    results: &[Option<JobResult>],
    plan: &Plan,
    options: &Options,
    docker: Option<&Result<(), String>>,
) -> Option<Status> {
    match fate(plan, i, results) {
        Fate::Left(status) => return Some(status),
        Fate::NotYet => return None,
        Fate::Ready => {}
    }
    let job = &plan.jobs[i];
    // What ran because of how the others ended does not stand for a run where one of them
    // runs again; nor does what came after it.
    let stands = || {
        let before = plan.before(i);
        let after = |n: &usize| !plan.jobs[*n].when.is_success();
        !(after(&i) || before.iter().any(after))
            || before.iter().all(|&n| {
                let status = results[n].as_ref().map(|r| &r.status);
                matches!(status, Some(Status::Reused(_) | Status::Skipped(_)))
            })
    };
    if let Some(previous) = &options.retry
        && stands()
        && let Some(done) = previous.jobs.iter().find(|j| j.id == job.id)
    {
        match done.status {
            Status::Passed => return Some(Status::Reused(previous.run)),
            Status::Reused(run) => return Some(Status::Reused(run)),
            _ => {}
        }
    }
    if job.execution == Execution::Simulated {
        return Some(Status::Simulated);
    }
    if let Some(machine) = &options.machine {
        // The scheduler decides, with what this machine really is.
        if let Err(reason) = runix_scheduler::fits(&runix_scheduler::Need::of(job), machine) {
            return Some(Status::Unavailable(reason));
        }
    } else if !job.services.is_empty()
        && let Some(Err(e)) = docker
    {
        return Some(Status::Unavailable(format!(
            "its services need Docker: {e}"
        )));
    } else if job.container.is_some() {
        // A container runs Linux, on any machine that runs Docker.
        if let Some(Err(e)) = docker {
            return Some(Status::Unavailable(format!("needs Docker: {e}")));
        }
    } else if let Some(os) = &job.os
        && *os != options.os
    {
        return Some(Status::Unavailable(format!(
            "needs a {os} machine; this one runs {}",
            options.os
        )));
    }
    if let Some(name) = job
        .secrets
        .iter()
        .find(|n| !options.secrets.iter().any(|(have, _)| have == *n))
    {
        return Some(Status::Unavailable(format!(
            "secret {name} is not available to this run"
        )));
    }
    if job.manual && !options.approved(job) {
        return Some(Status::WaitingApproval);
    }
    None
}

/// The outcome of a pipeline, from the results of its jobs.
pub fn outcome(jobs: &[JobResult]) -> Outcome {
    outcome_among(jobs.iter().map(|j| (&j.status, false)))
}

/// The outcome of a pipeline, from how its jobs ended, and whether each is allowed to
/// fail (see [`outcome_of`]).
pub fn outcome_among<'a>(jobs: impl Iterator<Item = (&'a Status, bool)>) -> Outcome {
    // The worst of them, in this order.
    let (mut cancelled, mut waiting, mut simulated) = (false, false, false);
    for (status, allowed) in jobs {
        match status {
            Status::Cancelled(why) if allowed && why == FAST_FINISH => {}
            s if allowed && s.is_failure() => {}
            Status::Failed { .. } | Status::TimedOut { .. } | Status::Unavailable(_) => {
                return Outcome::Failed;
            }
            Status::Cancelled(_) => cancelled = true,
            Status::WaitingApproval => waiting = true,
            Status::Simulated => simulated = true,
            _ => {}
        }
    }
    if cancelled {
        Outcome::Cancelled
    } else if waiting {
        Outcome::Waiting
    } else if simulated {
        Outcome::Hybrid
    } else {
        Outcome::Passed
    }
}

/// Why the jobs of a local run that was interrupted (Ctrl-C) did not end.
pub const INTERRUPTED: &str = "interrupted";
/// Why a job allowed to fail was cancelled by `fast_finish`.
pub const FAST_FINISH: &str = "fast_finish: the jobs that must pass are done";

/// The outcome of a pipeline of `plan`: the failures of its jobs allowed to fail
/// (`allow_failure`, `allow_failures` of a matrix) do not count, nor their cancelling
/// by `fast_finish`.
pub fn outcome_of(plan: &Plan, jobs: &[JobResult]) -> Outcome {
    outcome_among(jobs.iter().map(|j| {
        let allowed = plan.jobs.iter().any(|p| p.id == j.id && p.allow_failure);
        (&j.status, allowed)
    }))
}

/// Where one job runs, when it is handed over on its own (by a RUNIX server to an
/// agent) instead of as part of a whole pipeline.
pub struct Single {
    /// The number of the run, given to the steps as `RUNIX_RUN`.
    pub run: u32,
    pub pipeline: String,
    /// What the pipeline runs for, given to the steps as they are (`RUNIX_BRANCH`).
    pub variables: Vec<(String, String)>,
    /// The source of the job: what `checkout` copies, and where its artifacts are kept.
    pub project: PathBuf,
    /// Where its log is written.
    pub dir: PathBuf,
    pub keep: bool,
    pub on_event: Arc<dyn Fn(&Event) + Send + Sync>,
    /// The secrets the job asked for, given by the server.
    pub secrets: Vec<(String, runix_secrets::Value)>,
    /// Set to stop the job: its command is stopped, and it ends cancelled.
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Where the results of its cache are kept, when not in the project (an agent keeps
    /// them from one clone to the next).
    pub cache: Option<PathBuf>,
    /// Its repository and commit, as a peer clones them.
    pub source: Option<(String, String)>,
    /// The peers its `federate` steps may use, given by the server.
    pub peers: Vec<federation::PeerAccess>,
    /// The artifacts of earlier jobs its steps download.
    pub received: Vec<Received>,
    /// What its measures usually are, given by the server.
    pub usual: Vec<runix_tests::measures::Measure>,
    /// What the person who debugs it types, line by line, for a job run to be debugged
    /// (`debug`): its shell reads it.
    pub input: Option<Arc<process::Input>>,
    /// The addresses and networks inside it may reach, with `network: restricted`.
    pub internal: Vec<String>,
    /// What the job sees of its machine, when it runs on the machine itself and is kept
    /// apart from it: it then does not run unless that holds. None: it sees the machine
    /// as its user does.
    pub private: Option<View>,
    /// Whether `project` was cloned for this job (by an agent), not the folder of who
    /// runs it: its links are then those of someone else, and not followed.
    pub cloned: bool,
    /// The most the owner of its machine gives a job, and each of its services.
    pub most: Most,
    /// How its containers are kept further apart from the machine than Docker does, when
    /// its owner chose so.
    pub apart: docker::Apart,
}

/// `job`, given no more than `most`: what it does not limit itself is limited to it.
fn within(job: &PlannedJob, most: &Most) -> PlannedJob {
    let mut job = job.clone();
    if most.is_all() {
        return job;
    }
    let resources = job.resources.get_or_insert_default();
    if let Some(cpus) = most.cpus {
        resources.cpu = Some(resources.cpu.map_or(cpus, |own| own.min(cpus)));
    }
    let size = |own: &Option<String>, most: Option<u64>| {
        let own_bytes = own
            .as_deref()
            .and_then(|own| runix_workflow::units::parse_size(own).ok());
        match most {
            Some(most) if own_bytes.is_none_or(|own| own > most) => {
                Some(runix_workflow::units::size_text(most))
            }
            _ => own.clone(),
        }
    };
    resources.memory = size(&resources.memory, most.memory);
    resources.disk = size(&resources.disk, most.disk);
    job
}

/// Runs one job, its retries included, and returns its result. The caller has already
/// decided that it should run (dependencies, conditions, machine).
pub fn run_one(job: &PlannedJob, single: &Single) -> JobResult {
    let mut most = single.most;
    let mut held = within(job, &most);
    // More CPUs than this Docker has are all it has: it refuses such a container. What a
    // job asks for itself is not lowered: Docker says why it does not start.
    if (job.container.is_some() || !job.services.is_empty())
        && let Some(cpus) = most.cpus
        && let Some(there) = docker::cpus()
        && cpus > there
    {
        most.cpus = Some(there);
        let asks = job.resources.as_ref().is_some_and(|r| r.cpu.is_some());
        if job.container.is_some() && !asks {
            held = within(job, &most);
        }
    }
    let context = RunContext {
        run: single.run,
        variables: single.variables.clone(),
        dir: single.dir.clone(),
        pipeline: single.pipeline.clone(),
        project: single.project.clone(),
        keep: single.keep,
        emit: single.on_event.clone(),
        secrets: single.secrets.clone(),
        cancel: single.cancel.clone(),
        cache: single
            .cache
            .clone()
            .unwrap_or_else(|| single.project.join(runix_cache::DIR)),
        source: single.source.clone(),
        peers: single.peers.clone(),
        received: single.received.clone(),
        usual: single.usual.clone(),
        input: single.input.clone(),
        internal: single.internal.clone(),
        private: single.private.clone(),
        cloned: single.cloned,
        most,
        apart: single.apart.clone(),
        unlimited: job.resources.is_none(),
    };
    let result = run_job(&held, &context);
    (context.emit)(&Event::Finished(Box::new(result.clone())));
    result
}

/// What every job of a run shares.
#[derive(Clone)]
struct RunContext {
    run: u32,
    /// What the pipeline runs for, as variables of its steps.
    variables: Vec<(String, String)>,
    dir: PathBuf,
    pipeline: String,
    project: PathBuf,
    keep: bool,
    emit: Arc<dyn Fn(&Event) + Send + Sync>,
    secrets: Vec<(String, runix_secrets::Value)>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Where the results of the cache are kept.
    cache: PathBuf,
    /// The repository and the commit of the job, for a peer.
    source: Option<(String, String)>,
    peers: Vec<federation::PeerAccess>,
    /// The artifacts of earlier jobs its job downloads.
    received: Vec<Received>,
    /// What the measures of its job usually are; none in a local run.
    usual: Vec<runix_tests::measures::Measure>,
    /// What the shell of a job run to be debugged reads.
    input: Option<Arc<process::Input>>,
    /// The addresses and networks inside its jobs may reach (`network: restricted`).
    internal: Vec<String>,
    /// What its jobs run on the machine are kept apart from.
    private: Option<View>,
    /// Whether its project was cloned for it ([`Single::cloned`]).
    cloned: bool,
    /// What each of its services gets at most.
    most: Most,
    /// How its containers are kept apart from the machine.
    apart: docker::Apart,
    /// Its job sets no `resources` itself: those it has are what the owner of its machine
    /// gives it at most.
    unlimited: bool,
}

impl RunContext {
    /// The secrets a job asked for that this run has.
    fn secrets_of(&self, job: &PlannedJob) -> Vec<(String, String)> {
        self.secrets
            .iter()
            .filter(|(name, _)| job.secrets.contains(name))
            .map(|(name, value)| (name.clone(), value.0.clone()))
            .collect()
    }

    /// Its project, by the same name on every machine: its repository, or its folder.
    fn identity(&self) -> String {
        match &self.source {
            Some((repository, _)) => repository.clone(),
            None => self.project.display().to_string(),
        }
    }
}

/// Says what a `measures:` step read, the worst first, and whether the job fails for it:
/// a measure is worse than usual by more than `worse_by` percent.
fn measured(
    measures: &runix_tests::measures::Measures,
    worse_by: Option<u16>,
    output: &Output,
) -> bool {
    let say = |text: String| output.line(Stream::Runix, &text);
    say(format!("measures: {}", measures.summary()));
    let worst = measures.worst();
    let new = measures.list.iter().filter(|m| m.before.is_none());
    for measure in (worst.iter().map(|(m, _)| *m).chain(new)).take(FINDINGS_SAID) {
        say(format!("{}: {}", measure.name, measure.compared()));
    }
    let more = measures.list.len() - measures.list.len().min(FINDINGS_SAID);
    if more > 0 {
        say(format!("measures: and {more} more"));
    }
    let Some(percent) = worse_by else {
        return false;
    };
    if worst.is_empty() {
        say("measures: nothing to compare them with yet (worse_by)".to_owned());
    }
    let over = (worst.iter())
        .filter(|(_, worse)| *worse > f64::from(percent))
        .count();
    if over > 0 {
        say(format!(
            "measures: {over} worse than usual by more than {percent} %: the job fails (worse_by)"
        ));
    }
    over > 0
}

/// Writes to the log of a job and tells the caller, secrets masked.
struct Output {
    job: String,
    log: Mutex<File>,
    emit: Arc<dyn Fn(&Event) + Send + Sync>,
    /// The values of the secrets of the job, never written.
    masks: runix_secrets::Masks,
    /// The tests its reports gave, in its last attempt.
    tests: Mutex<Vec<runix_tests::TestCase>>,
    /// The coverage its reports gave, in its last attempt.
    coverage: Mutex<Option<runix_tests::coverage::Coverage>>,
    /// What its analyses found, in its last attempt.
    findings: Mutex<Option<runix_tests::sarif::Findings>>,
    mutants: Mutex<Option<runix_tests::mutants::Mutants>>,
    /// What it gives to the jobs that depend on it, in its last attempt.
    outputs: Mutex<BTreeMap<String, String>>,
    measures: Mutex<Option<runix_tests::measures::Measures>>,
    /// Set when the job is cancelled.
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// What its steps consumed, once one was measured.
    usage: Mutex<Option<Usage>>,
    /// The toolchains it was given, in its last attempt.
    toolchains: Mutex<Vec<UsedToolchain>>,
    /// The images it ran.
    images: Mutex<Vec<UsedImage>>,
    /// What its steps create has the usual modes (a job built twice).
    plain: bool,
}

impl Output {
    /// A step consumed `cpu_ms` of CPU time and held at most `memory` bytes.
    pub(crate) fn consumed(&self, cpu_ms: u64, memory: u64) {
        if let Ok(mut usage) = self.usage.lock() {
            let u = usage.get_or_insert_with(Usage::default);
            u.cpu_ms += cpu_ms;
            u.memory = u.memory.max(memory);
        }
    }

    /// Completes what its steps consumed, when it was measured.
    fn held(&self, more: impl FnOnce(&mut Usage)) {
        if let Ok(mut usage) = self.usage.lock()
            && let Some(usage) = usage.as_mut()
        {
            more(usage);
        }
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn line(&self, stream: Stream, text: &str) {
        let text = self.masks.hide(text);
        let mark = match stream {
            Stream::Runix => "runix",
            Stream::Stdout => "out",
            Stream::Stderr => "err",
        };
        // Whole, in one write: `writeln!` to a file makes one of each of its parts.
        let line = format!("{mark:>5} | {text}\n");
        if let Ok(mut log) = self.log.lock() {
            let _ = log.write_all(line.as_bytes());
        }
        (self.emit)(&Event::Line {
            job: self.job.clone(),
            stream,
            text,
        });
    }
}

/// How many findings of an analysis are said in the log of a job, the most serious.
const FINDINGS_SAID: usize = 20;

/// How an attempt ended.
enum Attempt {
    Passed(Vec<Artifact>),
    Failed { step: usize, code: Option<i32> },
    TimedOut { step: usize },
    Cancelled { step: usize },
}

fn run_job(job: &PlannedJob, context: &RunContext) -> JobResult {
    let started = Instant::now();
    let log_path = context.dir.join(format!("{}.log", slug(&job.id)));
    let output = match File::create(&log_path) {
        Ok(file) => Output {
            job: job.id.clone(),
            log: Mutex::new(file),
            emit: context.emit.clone(),
            masks: runix_secrets::Masks::new(runix_secrets::written(
                (context.secrets_of(job).into_iter())
                    .map(|(_, v)| v)
                    .chain(context.peers.iter().map(|p| p.token.clone())),
            )),
            tests: Mutex::new(Vec::new()),
            coverage: Mutex::new(None),
            findings: Mutex::new(None),
            mutants: Mutex::new(None),
            outputs: Mutex::default(),
            measures: Mutex::new(None),
            cancel: context.cancel.clone(),
            usage: Mutex::new(None),
            toolchains: Mutex::new(Vec::new()),
            images: Mutex::new(Vec::new()),
            plain: job.reproducible,
        },
        Err(e) => {
            (context.emit)(&Event::Line {
                job: job.id.clone(),
                stream: Stream::Runix,
                text: format!("cannot write the log: {e}"),
            });
            return JobResult {
                id: job.id.clone(),
                status: Status::Failed {
                    step: 0,
                    code: None,
                },
                attempts: 0,
                duration: started.elapsed(),
                log: None,
                artifacts: vec![],
                tests: Vec::new(),
                coverage: None,
                findings: None,
                mutants: None,
                outputs: Default::default(),
                measures: None,
                cache: None,
                usage: None,
                toolchains: Vec::new(),
                images: Vec::new(),
                clean: false,
            };
        }
    };
    // What it is built with, as the repository locks it: before anything else.
    let (job, given) = match given(job, &context.project) {
        Ok(given) => given,
        Err(why) => {
            output.line(Stream::Runix, &why);
            return JobResult {
                id: job.id.clone(),
                status: Status::Failed {
                    step: 0,
                    code: None,
                },
                attempts: 0,
                duration: started.elapsed(),
                log: Some(log_path),
                artifacts: Vec::new(),
                tests: Vec::new(),
                coverage: None,
                findings: None,
                mutants: None,
                outputs: Default::default(),
                measures: None,
                cache: None,
                usage: None,
                toolchains: Vec::new(),
                images: Vec::new(),
                clean: false,
            };
        }
    };
    let job = &*job;
    // The cache: reuse the earlier result when nothing it depends on changed.
    let mut caching = None;
    let mut note = None;
    if let Some(rule) = &job.cache {
        match look_up(
            job,
            &given,
            rule,
            &context.project,
            &context.cache,
            &context.received,
        ) {
            Ok((verdict, entry, key, signature, inputs)) => {
                let decision = match &verdict {
                    Ok((run, saved)) => runix_cache::Decision::Hit {
                        run: *run,
                        saved: *saved,
                    },
                    Err(cause) => runix_cache::Decision::Miss(cause.explain()),
                };
                output.line(Stream::Runix, &decision.explain());
                match verdict {
                    Ok((run, saved)) => {
                        let (artifacts, outputs) = entry
                            .map(|e| (serde_json::from_value(e.artifacts).ok(), e.outputs))
                            .unwrap_or_default();
                        let artifacts = artifacts.unwrap_or_default();
                        return JobResult {
                            id: job.id.clone(),
                            status: Status::Reused(run),
                            attempts: 0,
                            duration: started.elapsed(),
                            log: Some(log_path),
                            artifacts,
                            tests: Vec::new(),
                            coverage: None,
                            findings: None,
                            mutants: None,
                            outputs,
                            measures: None,
                            cache: Some(runix_cache::Note::hit(run, saved)),
                            usage: None,
                            toolchains: Vec::new(),
                            images: Vec::new(),
                            clean: false,
                        };
                    }
                    Err(cause) => note = Some(runix_cache::Note::miss(cause)),
                }
                caching = Some((key, signature, inputs));
            }
            Err(e) => {
                let cause = runix_cache::Cause::Unavailable { why: e };
                output.line(Stream::Runix, &cause.explain());
                note = Some(runix_cache::Note::miss(cause));
            }
        }
    }
    let max_attempts = 1 + job.retry.as_ref().map_or(0, |r| r.max);
    let mut attempt = 0;
    let status = loop {
        attempt += 1;
        (context.emit)(&Event::Started {
            job: job.id.clone(),
            attempt,
        });
        if attempt > 1 {
            output.line(
                Stream::Runix,
                &format!("attempt {attempt} of {max_attempts}"),
            );
        }
        let mut diagnostics = Vec::new();
        let result = run_attempt(job, &given, context, &output, attempt, &mut diagnostics);
        let result = match result {
            // Those after it would work without what they are told they have.
            Attempt::Passed(_) if !gave_all(job, &output) => Attempt::Failed {
                step: job.actions.len(),
                code: None,
            },
            other => other,
        };
        let reason = match &result {
            Attempt::Passed(artifacts) => {
                break (Status::Passed, artifacts.clone());
            }
            Attempt::Failed { .. } => RetryReason::Failure,
            Attempt::TimedOut { .. } => RetryReason::Timeout,
            // Never tried again.
            Attempt::Cancelled { step } => {
                break (
                    Status::Cancelled(format!("cancelled during step {step}")),
                    Vec::new(),
                );
            }
        };
        let retry = job
            .retry
            .as_ref()
            .is_some_and(|r| r.on.is_empty() || r.on.contains(&reason));
        if !retry || attempt >= max_attempts {
            // A job that failed keeps only what tells why: its artifacts `when: failure`
            // or `always`.
            break match result {
                Attempt::Failed { step, code } => (Status::Failed { step, code }, diagnostics),
                Attempt::TimedOut { step } => (Status::TimedOut { step }, diagnostics),
                Attempt::Passed(_) | Attempt::Cancelled { .. } => unreachable!(),
            };
        }
    };
    if let (Status::Passed, Some((key, signature, inputs))) = (&status.0, caching) {
        let mut entry =
            runix_cache::entry(&job.id, &signature, inputs, context.run, started.elapsed());
        entry.artifacts = serde_json::to_value(&status.1).unwrap_or_default();
        entry.outputs = output.outputs.lock().map(|o| o.clone()).unwrap_or_default();
        match runix_cache::Cache::in_dir(context.cache.clone()).store(&key, &entry) {
            Ok(()) => output.line(Stream::Runix, "cache: result recorded"),
            Err(e) => output.line(Stream::Runix, &format!("cache: not recorded: {e}")),
        }
    }
    let mut result = JobResult {
        id: job.id.clone(),
        status: status.0,
        attempts: attempt,
        duration: started.elapsed(),
        log: Some(log_path),
        artifacts: status.1,
        tests: output
            .tests
            .lock()
            .map(|mut t| std::mem::take(&mut *t))
            .unwrap_or_default(),
        coverage: (output.coverage.lock().ok().and_then(|mut c| c.take())).map(|c| c.kept()),
        findings: output.findings.lock().ok().and_then(|mut f| f.take()),
        mutants: output.mutants.lock().ok().and_then(|mut m| m.take()),
        outputs: gave(&output),
        measures: output.measures.lock().ok().and_then(|mut m| m.take()),
        cache: note,
        usage: output.usage.lock().ok().and_then(|u| *u),
        toolchains: output
            .toolchains
            .lock()
            .map(|mut t| std::mem::take(&mut *t))
            .unwrap_or_default(),
        images: output
            .images
            .lock()
            .map(|mut i| std::mem::take(&mut *i))
            .unwrap_or_default(),
        clean: job.reproducible && date_of(&context.project).is_some(),
    };
    result.hide(|text| output.masks.hide_said(text));
    result
}

/// The tests of a report (see [`runix_tests::parse`]), or of every one of a folder: its
/// `.xml` and `.trx` files, and those of its `.json` files that are reports. `root`: where the project was for the tool, that some name whole the files in.
fn read_reports(
    base: &Path,
    relative: &Path,
    held: bool,
    roots: &[String],
) -> Result<Vec<runix_tests::TestCase>, String> {
    let path = inside::read(base, relative, held)?;
    let folder = path.is_dir();
    let files: Vec<PathBuf> = if folder {
        let mut found: Vec<PathBuf> = fs::read_dir(&path)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| relative.join(e.file_name()))
            .filter(|p| {
                p.extension()
                    .is_some_and(|x| x == "xml" || x == "trx" || x == "json")
            })
            .collect();
        found.sort();
        found
    } else if path.exists() {
        vec![relative.to_owned()]
    } else {
        return Err(format!("no test report at {}", path.display()));
    };
    let mut cases = Vec::new();
    for file in files {
        let read = inside::text(base, &file, held);
        // A folder of reports may hold other JSON files, that are none of ours.
        if folder
            && file.extension().is_some_and(|x| x == "json")
            && !read.as_ref().is_ok_and(|text| runix_tests::is_report(text))
        {
            continue;
        }
        let text = read?;
        cases.extend(runix_tests::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?);
    }
    let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
    for file in cases.iter_mut().filter_map(|c| c.file.as_mut()) {
        if let Some(inside) = runix_tests::within(file, &roots) {
            *file = inside;
        }
    }
    Ok(cases)
}

/// The names of the folder of a job, for the reports of tools that write their paths whole:
/// the one it was given, and the one the machine knows it by, where a link leads to it.
fn names_of(container: bool, workdir: &Path) -> Vec<String> {
    if container {
        return vec![docker::WORKSPACE.to_owned()];
    }
    let given = workdir.display().to_string();
    let real = fs::canonicalize(workdir).map(|real| real.display().to_string());
    let real = real.ok().filter(|real| *real != given);
    [given].into_iter().chain(real).collect()
}

type LookUp = (
    Result<(u32, Duration), runix_cache::Cause>,
    Option<runix_cache::Entry>,
    String,
    String,
    std::collections::BTreeMap<String, String>,
);

/// The run a job would reuse and the time that saves, or why it would run; and the
/// entry the cache holds for it.
pub type CacheVerdict = (
    Result<(u32, Duration), runix_cache::Cause>,
    Option<runix_cache::Entry>,
);

/// What the cache of a project would decide now for a job that keeps one, on this
/// machine, without running anything (`runix cache inspect`): the run it would reuse and
/// the time that saves, or why it would run; and the entry it holds for the job. `None`
/// for a job that keeps no cache.
pub fn cache_verdict(job: &PlannedJob, project: &Path) -> Option<Result<CacheVerdict, String>> {
    let rule = job.cache.as_ref()?;
    if let Some((from, name)) = received::wanted(job).next() {
        return Some(Err(format!(
            "it works on the artifact {name} of job {from}: known once that job ran"
        )));
    }
    Some(given(job, project).and_then(|(job, given)| {
        let cache = project.join(runix_cache::DIR);
        look_up(&job, &given, rule, project, &cache, &[])
            .map(|(verdict, entry, ..)| (verdict, entry))
    }))
}

/// A toolchain a job asks for: its language, its version, and the build its repository
/// locks, if it locks any.
struct Given {
    language: String,
    wanted: String,
    locked: Option<runix_toolchains::lock::Locked>,
}

/// A job as `.runix/lock.toml` says it is built, when its repository has one: its images
/// by their digest, and its toolchains. What the lock does not hold is an error: a file
/// that is there is a promise for all of them.
fn given<'a>(
    job: &'a PlannedJob,
    project: &Path,
) -> Result<(std::borrow::Cow<'a, PlannedJob>, Vec<Given>), String> {
    use std::borrow::Cow;
    let used = !job.toolchains.is_empty() || job.container.is_some() || !job.services.is_empty();
    let lock = if used { lock_of(project)? } else { None };
    let toolchains = job
        .toolchains
        .iter()
        .map(|(language, wanted)| {
            Ok(Given {
                language: language.clone(),
                wanted: wanted.clone(),
                locked: match &lock {
                    Some(lock) => Some(lock.toolchain(language, wanted)?.clone()),
                    None => None,
                },
            })
        })
        .collect::<Result<Vec<Given>, String>>()?;
    let Some(lock) = lock else {
        return Ok((Cow::Borrowed(job), toolchains));
    };
    let mut job = job.clone();
    if let Some(image) = &mut job.container {
        *image = lock.image(image)?;
    }
    for service in &mut job.services {
        service.image = lock.image(&service.image)?;
    }
    Ok((Cow::Owned(job), toolchains))
}

/// The lock of a repository; none when it has none. Never a link: it would show what is
/// on the machine.
fn lock_of(project: &Path) -> Result<Option<runix_toolchains::lock::Lock>, String> {
    use runix_toolchains::lock::{FILE, LARGEST, Lock};
    let path = project.join(FILE);
    let about = match fs::symlink_metadata(&path) {
        Ok(about) => about,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{FILE}: {e}")),
    };
    let folder = path.parent().map(fs::symlink_metadata);
    if !about.is_file() || !matches!(folder, Some(Ok(f)) if f.is_dir()) || about.len() > LARGEST {
        return Err(format!("{FILE}: not a file `runix lock` wrote"));
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("{FILE}: {e}"))?;
    Lock::parse(&text).map(Some)
}

/// The decision of the cache for a job on this machine, with what to record if it runs.
fn look_up(
    job: &PlannedJob,
    given: &[Given],
    rule: &runix_workflow::CacheRule,
    project: &Path,
    cache: &Path,
    received: &[Received],
) -> Result<LookUp, String> {
    let arch = runix_workflow::normalize_arch(std::env::consts::ARCH);
    let key = runix_cache::Cache::key(&job.id, std::env::consts::OS, &arch);
    let files = checkout::files(project);
    let mut inputs = runix_cache::inputs(project, &files, &rule.inputs)?;
    inputs.extend(received::inputs(job, received)?);
    // What the job does: its steps (whatever they are called), its image, its matrix
    // values, its variables.
    let mut actions = job.actions.clone();
    for action in &mut actions {
        if let Action::Run { name, .. } = action {
            *name = None;
        }
    }
    let does = (&actions, &job.container, &job.matrix, &job.services);
    let mut said = if job.env.is_empty() {
        serde_json::to_string(&does)
    } else {
        serde_json::to_string(&(does, &job.env))
    }
    .map_err(|e| e.to_string())?;
    if !job.outputs.is_empty() {
        said += &format!("\noutputs {}", job.outputs.join(" "));
    }
    if !job.volumes.is_empty() {
        let volumes = serde_json::to_string(&job.volumes).map_err(|e| e.to_string())?;
        said += &format!("\nvolumes {volumes}");
    }
    // And what it does it with: a test that passed with a compiler says nothing of
    // another one.
    if let Some(shell) = &job.shell {
        said += &format!("\nshell {shell}");
    }
    for g in given {
        said += &format!("\ntoolchain {} {}", g.language, g.wanted);
        if let Some(locked) = &g.locked {
            let of = runix_toolchains::here_for(&g.language)
                .ok()
                .and_then(|p| locked.sum(p.name));
            said += &format!(" {} {}", locked.version, of.map_or("", String::as_str));
        }
    }
    let signature = runix_cache::sha256(said.as_bytes());
    let cache = runix_cache::Cache::in_dir(cache.to_path_buf());
    let mut verdict = cache.verdict(&key, &signature, &inputs);
    let entry = cache.get(&key);
    // A hit hands over the artifacts it kept: they must still be there.
    if let (Ok((run, _)), Some(e)) = (&verdict, &entry) {
        let kept: Vec<Artifact> = serde_json::from_value(e.artifacts.clone()).unwrap_or_default();
        if kept.iter().any(|a| !a.dir.is_dir()) {
            verdict = Err(runix_cache::Cause::ArtifactsGone { run: *run });
        }
    }
    Ok((verdict, entry, key, signature, inputs))
}

/// Copies `path` out of the container of a job, to `relative` in `base`: a folder made
/// anew each time, so that a link copied out before is never written through.
fn copied_out(
    container: &docker::Container,
    path: &str,
    base: &Path,
    relative: &Path,
) -> Result<(), String> {
    let _ = fs::remove_dir_all(base);
    new_folder(base, true).map_err(|e| format!("{}: {e}", base.display()))?;
    // The whole workspace (`.`): what is in it goes in that folder, made already.
    if relative.file_name().is_none() {
        return container.copy_out(".", base);
    }
    let target = inside::place(base, relative).map_err(|e| e.to_string())?;
    container.copy_out(path, &target)
}

/// What a job kept apart sees of its machine, and the homes of the user it hides.
pub use runix_runner_agent::Most;
pub use runix_sandbox::{AUTHORITIES, View, homes};

/// Removes the toolchains of the machine no job has used for `RUNIX_TOOLCHAINS_UNUSED`
/// (90 days; `never` keeps them all), a day when the disk is `full`; what to say of it, if
/// there is.
fn unused_toolchains(home: &Path, full: bool) -> Option<String> {
    use runix_toolchains::stored::{UNUSED, prune};
    let unused = match room::kept_for("RUNIX_TOOLCHAINS_UNUSED", UNUSED, full) {
        Ok(unused) => unused?,
        Err(why) => return Some(why),
    };
    let gone = prune(home, unused, false);
    let bytes: u64 = gone.iter().map(|one| one.bytes).sum();
    let names: Vec<String> = gone.iter().map(|one| one.name()).collect();
    (!gone.is_empty()).then(|| {
        format!(
            "toolchains no job has used for {}, removed: {} ({:.1} MB)",
            room::days(unused),
            names.join(", "),
            bytes as f64 / 1e6
        )
    })
}

/// Where the toolchains RUNIX installs on this machine are.
pub fn toolchains() -> PathBuf {
    runix_toolchains::home()
}

/// Where the plugins of this machine are.
pub fn plugins() -> Vec<PathBuf> {
    runix_plugin::folders(None)
        .into_iter()
        .map(|(folder, _)| folder)
        .collect()
}

/// The processes at once of a job that asks for no limit of its own, kept apart or held
/// by the owner of its machine: it is kept from filling the machine, not from building on
/// one of many cores.
const PROCESSES_APART: u64 = 16_384;

/// Makes a folder, one only its owner enters when it is `private`; an error when there
/// is something there.
fn new_folder(path: &Path, private: bool) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut folder = fs::DirBuilder::new();
    #[cfg(unix)]
    if private {
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    }
    #[cfg(not(unix))]
    let _ = private;
    folder.create(path)
}

/// What the sandbox holds a job on its machine to.
fn sandbox_limits(
    resources: &runix_workflow::model::Resources,
    workdir: &Path,
    internal: &[String],
) -> runix_sandbox::Limits {
    runix_sandbox::Limits {
        cpu: resources.cpu,
        memory: resources
            .memory
            .as_deref()
            .and_then(|m| runix_workflow::units::parse_size(m).ok()),
        processes: None,
        no_network: matches!(
            resources.network,
            Some(runix_workflow::model::Network::None | runix_workflow::model::Network::Restricted)
        ),
        hosts: resources
            .hosts
            .as_ref()
            .filter(|h| {
                resources.network == Some(runix_workflow::model::Network::Restricted)
                    && !h.allow.is_empty()
            })
            .map(|h| runix_sandbox::egress::Hosts {
                allow: h.allow.clone(),
                deny: h.deny.clone(),
                internal: internal.to_vec(),
            }),
        disk: resources
            .disk
            .as_deref()
            .and_then(|d| runix_workflow::units::parse_size(d).ok()),
        workspace: Some(workdir.to_path_buf()),
        view: None,
        launcher: None,
    }
}

/// Attempts started by this process: each one gets a folder (and a container) of its
/// own, even when two agents of one process run jobs of the same name and number.
pub(crate) static ATTEMPTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Where an attempt works, and what is said of it on the disk while it runs, for the
/// next agent to clean if this one is killed.
struct Place<'a> {
    attempt: &'a str,
    apart: String,
    containers: &'a str,
    private: bool,
    keep: bool,
}

/// The attempts of one job that work at once in folders of the same name but its number.
const TOGETHER: u32 = 64;

impl Place<'_> {
    /// The folder `name` of the temporary folder, new: never one someone else made there
    /// first. Kept apart, entered by its user only; otherwise as its user makes any (a
    /// container it starts may read it).
    fn make(&self, name: &str) -> std::io::Result<(PathBuf, Option<leftovers::Marker>)> {
        // Said before it is there.
        let marker = leftovers::Left {
            attempt: Some(self.attempt.to_owned()),
            // To be looked at, however this ends: an interrupted run keeps it too.
            folders: if self.keep {
                vec![]
            } else {
                vec![name.to_owned()]
            },
            temporary: vec![self.apart.clone()],
            work: None,
            containers: Some(self.containers.to_owned()),
        }
        .mark();
        let path = std::env::temp_dir().join(name);
        new_folder(&path, self.private)?;
        Ok((path, marker))
    }

    /// The same folder from one run of `job` of `project` to the next, and from one
    /// machine to another: what a tool built names where it was built, and Cargo builds
    /// again what moved. Another of its attempts there has the next number.
    fn same(
        &self,
        project: &str,
        job: &str,
    ) -> std::io::Result<(PathBuf, Option<leftovers::Marker>)> {
        use sha2::Digest;
        let project: String = sha2::Sha256::digest(project.as_bytes())[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        for number in 1..=TOGETHER {
            let name = format!("runix-{project}-{}-{number}", slug(job));
            // One a killed agent left is not taken before it is cleaned.
            if leftovers::listed(&name) {
                continue;
            }
            match self.make(&name) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                made => return made,
            }
        }
        self.make(self.attempt)
    }
}

/// The commit checked out in `project`: read there when Git says it plainly (a clone of an
/// agent), else asked of Git (a branch, a folder further down).
fn commit_of(project: &Path) -> Option<String> {
    let whole = |head: &str| {
        let head = head.trim();
        let whole = matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit());
        whole.then(|| head.to_owned())
    };
    let plain = fs::read_to_string(project.join(".git/HEAD")).ok();
    plain.as_deref().and_then(whole).or_else(|| {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .current_dir(project)
            .output()
            .ok()?;
        whole(&String::from_utf8_lossy(&out.stdout))
    })
}

/// The date of the commit of `project`, in seconds since 1970.
fn date_of(project: &Path) -> Option<u64> {
    let out = std::process::Command::new("git")
        .args(["-c", "log.showSignature=false", "log", "-1", "--format=%ct"])
        .current_dir(project)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Runs an attempt of `job`. When it does not pass, `diagnostics` gets the artifacts
/// it kept all the same (those of its steps `when: failure` or `always`).
fn run_attempt(
    job: &PlannedJob,
    given: &[Given],
    context: &RunContext,
    output: &Output,
    attempt: u32,
    diagnostics: &mut Vec<Artifact>,
) -> Attempt {
    // Only the tests and the coverage of the last attempt are kept.
    if let Ok(mut tests) = output.tests.lock() {
        tests.clear();
    }
    if let Ok(mut coverage) = output.coverage.lock() {
        *coverage = None;
    }
    if let Ok(mut findings) = output.findings.lock() {
        *findings = None;
    }
    if let Ok(mut mutants) = output.mutants.lock() {
        *mutants = None;
    }
    if let Ok(mut outputs) = output.outputs.lock() {
        outputs.clear();
    }
    if let Ok(mut measures) = output.measures.lock() {
        *measures = None;
    }
    let unique = ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tag = leftovers::tag();
    let name = format!(
        "runix-{}-{unique}-run{}-{}-{attempt}{tag}",
        std::process::id(),
        context.run,
        slug(&job.id)
    );
    // The name of its container, and how those of its services begin.
    let boxed = format!(
        "runix-{}-{unique}-{}-{}-{attempt}{tag}",
        std::process::id(),
        context.run,
        slug(&job.id)
    );
    // What names its sandbox: its folder and its group of processes are this process's
    // alone, whatever its number (each agent in a container is the number 1 of its own).
    let alone = format!("runix-{}-{unique}{tag}", std::process::id());
    let place = Place {
        attempt: &name,
        apart: format!("runix-apart-{alone}"),
        containers: &boxed,
        private: context.private.is_some(),
        keep: context.keep,
    };
    // Its marker is removed last, once nothing it lists is there any more.
    let made = fs::create_dir_all(std::env::temp_dir()).and_then(|()| {
        if (job.folders.is_some() || job.reproducible) && job.container.is_none() && !context.keep {
            place.same(&context.identity(), &job.id)
        } else {
            place.make(&name)
        }
    });
    let (workdir, _marker) = match made {
        Ok(made) => made,
        Err(e) => {
            output.line(
                Stream::Runix,
                &format!("cannot create the working directory: {e}"),
            );
            return Attempt::Failed {
                step: 0,
                code: None,
            };
        }
    };
    for variable in &job.given {
        output.line(Stream::Runix, &format!("given: {variable}"));
    }
    // What the server changed in it, by its policy.
    for note in &job.policy {
        output.line(Stream::Runix, &format!("policy: {note}"));
    }
    // The folders it keeps from one run to the next, back in its workspace.
    let restore = |workspace| {
        let kit = tools::kit(job, &context.project)?;
        for note in &kit.notes {
            output.line(Stream::Runix, note);
        }
        let (restored, line) =
            folders::restore(kit, job, &context.cache, &context.project, workspace);
        output.line(Stream::Runix, &line);
        Some(restored)
    };
    let mut kept = if job.container.is_none() {
        restore(folders::Workspace::Machine {
            workdir: &workdir,
            held: context.private.is_some(),
        })
    } else {
        None
    };
    let deadline = longest(job.timeout, context.cloned).map(|t| Instant::now() + t);
    // Cut from the network, by a policy of its server (a workflow that asks for it is
    // refused): a container cannot join its services, and a job on the machine finds
    // nothing at their address, but on a Mac, which leaves it the loopback.
    if !job.services.is_empty()
        && (job.container.is_some() || !cfg!(target_os = "macos"))
        && let Some(network) = job
            .resources
            .as_ref()
            .and_then(|r| r.network)
            .and_then(runix_workflow::model::Network::cut)
    {
        let why = format!("a job with `network: {network}` cannot reach its services");
        if job.container.is_some() {
            output.line(Stream::Runix, &why);
            let _ = runix_sandbox::remove(&workdir);
            return Attempt::Failed {
                step: 0,
                code: None,
            };
        }
        output.line(Stream::Runix, &format!("note: {why}"));
    }
    // What its containers share, removed after them.
    let volumes = match docker::Shared::make(job, &boxed) {
        Ok(volumes) => volumes,
        Err(e) => {
            output.line(Stream::Runix, &e);
            let _ = runix_sandbox::remove(&workdir);
            return not_begun(output, deadline);
        }
    };
    // Its services, ready, before its steps; removed when the attempt ends.
    let running_services = if job.services.is_empty() {
        None
    } else {
        match services::Services::start(
            &job.services,
            &boxed,
            job.container.as_deref(),
            &context.most,
            &volumes,
            &context.apart,
            deadline,
            output,
        ) {
            Ok(s) => Some(s),
            Err(e) => {
                output.line(Stream::Runix, &e);
                let _ = runix_sandbox::remove(&workdir);
                return not_begun(output, deadline);
            }
        }
    };
    // A container of the image, when the job asks for one; removed when the attempt ends.
    let container = match &job.container {
        Some(image) => {
            match docker::Container::start(
                image,
                job.arch.as_deref(),
                &boxed,
                job.resources.as_ref(),
                running_services.as_ref(),
                &volumes.options(&job.volumes),
                &context.internal,
                &context.apart,
                deadline,
                output,
            ) {
                Ok(container) => Some(container),
                Err(e) => {
                    output.line(Stream::Runix, &e);
                    let _ = runix_sandbox::remove(&workdir);
                    return not_begun(output, deadline);
                }
            }
        }
        None => None,
    };
    if let Some(container) = &container {
        kept = restore(folders::Workspace::Container(container, deadline, output));
    }
    // Kept apart, on the machine itself: its workspace, in what it sees of it.
    let view = context
        .private
        .clone()
        .filter(|_| container.is_none())
        .map(|mut view| {
            view.write.push(workdir.clone());
            view
        });
    // What it made in its workspace is then read without following a link out of it.
    let held = container.is_some() || view.is_some();
    // On the machine itself: the sandbox holds its resources, where the system allows.
    let mut sandbox = match (&container, &job.resources, &view) {
        (None, None, None) | (Some(_), _, _) => None,
        (None, resources, _) => {
            let none = runix_workflow::model::Resources::default();
            let mut limits = sandbox_limits(
                resources.as_ref().unwrap_or(&none),
                &workdir,
                &context.internal,
            );
            limits.view = view.clone();
            if resources.is_none() || context.unlimited {
                limits.processes = Some(PROCESSES_APART);
            }
            let sandbox = runix_sandbox::Sandbox::new(&alone, &limits);
            for line in sandbox.report() {
                output.line(Stream::Runix, &line);
            }
            Some(sandbox)
        }
    };
    // A job to keep apart runs apart, or not at all: its agent promised it.
    if view.is_some() && !sandbox.as_ref().is_some_and(runix_sandbox::Sandbox::apart) {
        output.line(
            Stream::Runix,
            "its agent keeps its jobs apart (--isolate), and this one cannot be: it does not run",
        );
        let _ = runix_sandbox::remove(&workdir);
        return Attempt::Failed {
            step: 0,
            code: None,
        };
    }
    let (workspace, handed) = if container.is_some() {
        let file = |name: &str| format!("{}/{name}", docker::WORKSPACE);
        let files = [file(handed::FILE), file(handed::UPLOADS)];
        (docker::WORKSPACE.to_owned(), files)
    } else {
        let file = |name: &str| workdir.join(name).display().to_string();
        let files = [file(handed::FILE), file(handed::UPLOADS)];
        (workdir.display().to_string(), files)
    };
    let [handed, uploads] = handed;
    let mut env: Vec<(String, String)> = vec![
        // What tools ask to know that nobody watches: no question, no watch mode, the
        // lockfile as it is.
        ("CI".into(), "true".into()),
        ("RUNIX".into(), "true".into()),
        ("RUNIX_RUN".into(), context.run.to_string()),
        ("RUNIX_PIPELINE".into(), context.pipeline.clone()),
        ("RUNIX_JOB".into(), job.id.clone()),
        ("RUNIX_WORKSPACE".into(), workspace),
        ("RUNIX_ENV".into(), handed),
        ("RUNIX_ARTIFACTS".into(), uploads),
        (leftovers::ATTEMPT.into(), name),
    ];
    if let Some(commit) = commit_of(&context.project) {
        env.push(("RUNIX_COMMIT".into(), commit));
    }
    env.extend(context.variables.iter().cloned());
    // The same for its two builds; the variables of the workflow win.
    let dated = if job.reproducible {
        date_of(&context.project)
    } else {
        None
    };
    if job.reproducible {
        env.extend([("TZ", "UTC"), ("LC_ALL", "C")].map(|(k, v)| (k.into(), v.into())));
        match dated {
            Some(at) => {
                for name in ["RUNIX_COMMIT_DATE", "SOURCE_DATE_EPOCH"] {
                    env.push((name.into(), at.to_string()));
                }
                output.line(
                    Stream::Runix,
                    "reproducible: built from nothing, no cache, SOURCE_DATE_EPOCH and the files at the date of the commit",
                );
            }
            None => output.line(
                Stream::Runix,
                "reproducible: this project has no commit, whose date its files would have",
            ),
        }
    }
    // The variables of its workflow.
    env.extend(job.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    // Those that put the downloads of its tools in the folders it keeps: none of the
    // workflow's is among them, but options they are added to.
    if let Some(kept) = &kept {
        let (variables, notes) = match &container {
            Some(container) => kept.kit().in_container(container),
            None => kept.kit().on_machine(&workdir, view.is_some()),
        };
        for note in notes {
            output.line(Stream::Runix, &note);
        }
        env.extend(variables);
    }
    // Its way out to the hosts it may reach (`network: restricted`).
    if let Some(sandbox) = &sandbox {
        env.extend(sandbox.env());
    }
    // Where its services are.
    if let Some(s) = &running_services {
        env.extend(s.env.iter().cloned());
    }
    // The secrets it asked for, as environment variables; but those it signs with, read
    // here and put in a keychain of its own, removed when the attempt ends.
    let mut secrets = context.secrets_of(job);
    let _signing = match &job.signing {
        None => None,
        Some(asked) => {
            let value = |name: &str| secrets.iter().find(|(n, _)| n == name).map(|s| s.1.clone());
            match signing::Signing::prepare(asked, value) {
                Ok((signing, lines)) => {
                    let shown = |sandbox: &runix_sandbox::Sandbox| {
                        sandbox.share(&signing.given())?;
                        (sandbox.home()).map_or(Ok(()), |home| signing.searched_in(&home))
                    };
                    if let Some(Err(e)) = sandbox.as_ref().map(shown) {
                        output.line(Stream::Runix, &format!("signing: {e}"));
                    }
                    for line in lines {
                        output.line(Stream::Runix, &line);
                    }
                    env.extend(signing.env());
                    secrets.retain(|(name, _)| !asked.secrets().any(|n| n == name));
                    Some(signing)
                }
                Err(e) => {
                    output.line(Stream::Runix, &format!("signing: {e}"));
                    if let Some(sandbox) = sandbox.take() {
                        sandbox.stop_all();
                    }
                    let _ = runix_sandbox::remove(&workdir);
                    return not_begun(output, deadline);
                }
            }
        }
    };
    env.extend(secrets);
    for (axis, value) in &job.matrix {
        env.push((format!("RUNIX_MATRIX_{}", variable(axis)), value.clone()));
    }
    // Its toolchains, from the cache of the machine or installed there, first in its PATH;
    // nobody removes them until it ends.
    let mut in_use = Vec::new();
    if !job.toolchains.is_empty() {
        let home = runix_toolchains::home();
        let _stopped = runix_toolchains::until(output.cancel.clone(), deadline);
        let mut bins = Vec::new();
        let mut used = Vec::new();
        let mut installed = false;
        for one in given {
            let ready = match &one.locked {
                Some(locked) => runix_toolchains::ensure_locked(&home, locked),
                None => runix_toolchains::ensure(&home, &one.language, &one.wanted),
            };
            match ready {
                Ok(toolchain) => {
                    let locked = if one.locked.is_some() {
                        " · locked"
                    } else {
                        ""
                    };
                    output.line(Stream::Runix, &format!("{}{locked}", toolchain.describe()));
                    used.push(UsedToolchain {
                        language: toolchain.language.clone(),
                        wanted: toolchain.wanted.clone(),
                        version: toolchain.version.clone(),
                        build: toolchain.build.clone(),
                        sha256: toolchain.sha256.clone(),
                        url: toolchain.url.clone(),
                        locked: one.locked.is_some(),
                    });
                    installed |= matches!(toolchain.how, runix_toolchains::How::Installed { .. });
                    // Flutter writes in its own folder, `npm install -g` in that of Node.js:
                    // a job kept apart does it for itself alone.
                    if let Some(sandbox) = &mut sandbox
                        && let Err(e) = sandbox.over(&toolchain.at)
                    {
                        output.line(
                            Stream::Runix,
                            &format!("its toolchains stay read-only: {e}"),
                        );
                    }
                    env.extend(toolchain.env);
                    bins.push(toolchain.bin);
                    bins.extend(toolchain.scripts);
                    in_use.push(toolchain.hold);
                }
                Err(e) => {
                    output.line(Stream::Runix, &e);
                    if let Some(sandbox) = sandbox.take() {
                        sandbox.stop_all();
                    }
                    let _ = runix_sandbox::remove(&workdir);
                    return not_begun(output, deadline);
                }
            }
        }
        if let Ok(mut t) = output.toolchains.lock() {
            *t = used;
        }
        // One more on the disk: those no job has used for long make room.
        if installed && let Some(line) = unused_toolchains(&home, false) {
            output.line(Stream::Runix, &line);
        }
        let path = (sandbox.as_ref().and_then(runix_sandbox::Sandbox::path))
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        let joined = std::env::join_paths(bins.into_iter().chain(std::env::split_paths(&path)))
            .unwrap_or(path);
        env.push(("PATH".into(), joined.to_string_lossy().into_owned()));
    }
    // Its shell: the one it names, or that of its machine (PowerShell on Windows).
    let shell = match job.shell.as_deref() {
        None if container.is_some() => Shell::Sh,
        None => Shell::here(),
        Some(name) => match Shell::named(name) {
            Some(shell) => shell,
            None => {
                output.line(Stream::Runix, &format!("shell: no `{name}`"));
                if let Some(sandbox) = sandbox.take() {
                    sandbox.stop_all();
                }
                let _ = runix_sandbox::remove(&workdir);
                return Attempt::Failed {
                    step: 0,
                    code: None,
                };
            }
        },
    };
    if shell != Shell::Sh {
        output.line(Stream::Runix, &format!("shell: {}", shell.name()));
    }
    let mut artifacts = Vec::new();
    let mut result = None;
    // The files of the project, once its checkout brought them.
    let mut checked_out: Option<Vec<PathBuf>> = None;
    let stage = Stage {
        workdir: &workdir,
        held,
        deadline,
        output,
        job,
        context,
        container: container.as_ref(),
    };
    for (index, action) in job.actions.iter().enumerate() {
        let step = index + 1;
        // After a failure, only the test reports are still read, and the steps that run
        // after one (`when: failure` or `always`); once cancelled, nothing more.
        if output.cancelled() {
            if !matches!(result, Some(Attempt::Cancelled { .. })) {
                output.line(Stream::Runix, "cancelled: no further step");
                result = Some(Attempt::Cancelled { step });
            }
            continue;
        }
        let report = matches!(
            action,
            Action::Tests { .. }
                | Action::Coverage { .. }
                | Action::Sarif { .. }
                | Action::Mutants { .. }
                | Action::Measures { .. }
        );
        let when = match action {
            Action::Run { when, .. } | Action::Artifact { when, .. } => *when,
            _ => When::Success,
        };
        match &result {
            Some(_) if !report && when == When::Success => continue,
            Some(Attempt::TimedOut { .. }) if !report => {
                output.line(
                    Stream::Runix,
                    &format!("step {step} not run (when: {when}): the job is out of time"),
                );
                continue;
            }
            Some(_) if !report => output.line(
                Stream::Runix,
                &format!("step {step} runs after the failure (when: {when})"),
            ),
            None if when == When::Failure => {
                output.line(
                    Stream::Runix,
                    &format!("step {step} skipped (when: failure): no step failed"),
                );
                continue;
            }
            _ => {}
        }
        // To be debugged: only its checkouts, and the artifacts it works on; the shell
        // does the rest.
        let brings = match action {
            Action::Builtin { name } => name == "checkout",
            Action::Download { .. } | Action::Split { .. } => true,
            _ => false,
        };
        if job.debug && !brings {
            continue;
        }
        match action {
            Action::Builtin { name } if name == "checkout" => {
                output.line(Stream::Runix, "$ checkout");
                let mut with_history = false;
                let copied = checkout::copy_project(&context.project, &workdir, context.cloned)
                    .map_err(|e| e.to_string())
                    .and_then(|files| {
                        if let Some(at) = dated {
                            sources::date(&files, &workdir, held, at);
                        }
                        let dated = kept
                            .as_mut()
                            .and_then(|kept| kept.checked_out(&files, &workdir, held));
                        // Once the files have their dates, that it notes.
                        let there = container.is_none() && view.is_none();
                        match history::give(&context.project, &workdir, there, context.cloned) {
                            Ok(at) => with_history = at.is_some(),
                            Err(e) => output.line(
                                Stream::Runix,
                                &format!("its Git history is not in the workspace: {e}"),
                            ),
                        }
                        // With their dates.
                        if let Some(c) = &container {
                            c.copy_in(&workdir, deadline, output)?;
                        }
                        Ok((files, dated))
                    });
                match copied {
                    Ok((files, dated)) => {
                        output.line(
                            Stream::Runix,
                            &format!(
                                "{} files copied{}",
                                files.len(),
                                if with_history {
                                    ", with their Git history"
                                } else {
                                    ""
                                }
                            ),
                        );
                        checked_out = Some(files);
                        if let Some(line) = dated {
                            output.line(Stream::Runix, &line);
                        }
                    }
                    Err(e) => {
                        output.line(Stream::Runix, &format!("checkout failed: {e}"));
                        result = Some(Attempt::Failed { step, code: None });
                        continue;
                    }
                }
            }
            Action::Builtin { name } => {
                output.line(Stream::Runix, &format!("unknown action `{name}`"));
                result = Some(Attempt::Failed { step, code: None });
                continue;
            }
            Action::Run {
                name,
                command,
                with,
                ..
            } => {
                if let Some(name) = name {
                    output.line(Stream::Runix, &format!("step {step}: {name}"));
                }
                output.line(Stream::Runix, &format!("$ {command}"));
                let mut step_env = env.clone();
                for (key, value) in with {
                    step_env.push((format!("RUNIX_WITH_{}", variable(key)), value.clone()));
                }
                // How the job is going, as Travis CI's TRAVIS_TEST_RESULT.
                step_env.push((
                    "RUNIX_JOB_STATUS".into(),
                    if result.is_some() {
                        "failure"
                    } else {
                        "success"
                    }
                    .into(),
                ));
                let end = match &container {
                    Some(c) => c.run(shell, command, &step_env, deadline, output),
                    None => {
                        let end = process::run(
                            shell,
                            command,
                            &workdir,
                            &step_env,
                            deadline,
                            output,
                            sandbox.as_ref(),
                        );
                        for line in sandbox.as_mut().map(|s| s.kills()).unwrap_or_default() {
                            output.line(Stream::Runix, &line);
                        }
                        end
                    }
                };
                let failed = ended(end, step, output);
                let failed = take_handed(&mut env, &mut artifacts, step, failed, &stage);
                if let Some(failed) = failed {
                    // The first failure is the one of the job.
                    result.get_or_insert(failed);
                    continue;
                }
            }
            Action::Plugin { plugin, with } => {
                output.line(Stream::Runix, &format!("$ plugin {plugin}"));
                // Looked for in the project (as checked out), then on the machine.
                let found = runix_plugin::Reference::parse(plugin).and_then(|reference| {
                    let manifest = Path::new(runix_plugin::PROJECT_DIR)
                        .join(&reference.name)
                        .join(runix_plugin::MANIFEST);
                    if inside::read(&workdir, &manifest, held)?.exists() {
                        inside::text(&workdir, &manifest, held)?;
                    }
                    let plugin =
                        runix_plugin::find(&reference, &runix_plugin::folders(Some(&workdir)))?;
                    let inputs = runix_plugin::inputs(&plugin.manifest, with)?;
                    Ok((plugin, inputs))
                });
                let (found, inputs) = match found {
                    Ok(found) => found,
                    Err(e) => {
                        output.line(Stream::Runix, &e);
                        result = Some(Attempt::Failed { step, code: None });
                        continue;
                    }
                };
                // In a container, only a plugin of the project is there.
                let dir = match (&container, found.origin) {
                    (None, _) => found.dir.display().to_string(),
                    (Some(_), runix_plugin::Origin::Project) => format!(
                        "{}/{}/{}",
                        docker::WORKSPACE,
                        runix_plugin::PROJECT_DIR,
                        found.manifest.name
                    ),
                    (Some(_), runix_plugin::Origin::Machine) => {
                        output.line(
                            Stream::Runix,
                            &format!(
                                "the plugin `{}` is on the machine, not in the container of the job: put it in {} of the project",
                                found.manifest.name,
                                runix_plugin::PROJECT_DIR
                            ),
                        );
                        result = Some(Attempt::Failed { step, code: None });
                        continue;
                    }
                };
                output.line(
                    Stream::Runix,
                    &format!(
                        "{} {} of the {} ({})",
                        found.manifest.name,
                        found.manifest.version,
                        found.origin,
                        found.dir.display()
                    ),
                );
                let mut step_env = env.clone();
                step_env.extend(inputs);
                step_env.push(("RUNIX_PLUGIN_DIR".into(), dir));
                let command = &found.manifest.run;
                let end = match &container {
                    Some(c) => c.run(Shell::Sh, command, &step_env, deadline, output),
                    None => {
                        let end = process::run(
                            Shell::here(),
                            command,
                            &workdir,
                            &step_env,
                            deadline,
                            output,
                            sandbox.as_ref(),
                        );
                        for line in sandbox.as_mut().map(|s| s.kills()).unwrap_or_default() {
                            output.line(Stream::Runix, &line);
                        }
                        end
                    }
                };
                let failed = ended(end, step, output);
                let failed = take_handed(&mut env, &mut artifacts, step, failed, &stage);
                if let Some(failed) = failed {
                    result = Some(failed);
                    continue;
                }
            }
            Action::Federate {
                peer,
                workflow,
                branch,
                event,
                artifacts,
            } => {
                output.line(Stream::Runix, &format!("$ federate {workflow} to {peer}"));
                let Some(access) = context.peers.iter().find(|p| p.name == *peer) else {
                    output.line(
                        Stream::Runix,
                        &format!(
                            "no access to the peer `{peer}`: it is not declared (--peers), or not for this repository"
                        ),
                    );
                    result = Some(Attempt::Failed { step, code: None });
                    continue;
                };
                let Some((repository, revision)) = &context.source else {
                    output.line(
                        Stream::Runix,
                        "a peer runs a commit: the project is not a clean checkout of one",
                    );
                    result = Some(Attempt::Failed { step, code: None });
                    continue;
                };
                let text = safe_relative(workflow).and_then(|relative| {
                    inside::text(&workdir, relative, held)
                        .map_err(|e| format!("{workflow}: {e} (is it checked out?)"))
                });
                let text = match text {
                    Ok(text) => text,
                    Err(e) => {
                        output.line(Stream::Runix, &e);
                        result = Some(Attempt::Failed { step, code: None });
                        continue;
                    }
                };
                let request = federation::Request {
                    peer: access,
                    workflow: text,
                    repository,
                    revision,
                    branch: branch.as_deref(),
                    event: event.as_deref(),
                    artifacts,
                    workdir: &workdir,
                };
                let ended = federation::run(
                    &request,
                    &|line| output.line(Stream::Runix, line),
                    deadline,
                    &|| output.cancelled(),
                );
                match ended {
                    federation::Ended::Passed => {}
                    federation::Ended::Failed(why) => {
                        output.line(Stream::Runix, &why);
                        result = Some(Attempt::Failed { step, code: None });
                        continue;
                    }
                    federation::Ended::TimedOut => {
                        output.line(
                            Stream::Runix,
                            "out of time: the pipeline of the peer is cancelled",
                        );
                        result = Some(Attempt::TimedOut { step });
                        continue;
                    }
                    federation::Ended::Cancelled => {
                        output.line(Stream::Runix, "cancelled: the pipeline of the peer too");
                        result = Some(Attempt::Cancelled { step });
                        continue;
                    }
                }
            }
            Action::Tests { report, artifact } => {
                output.line(Stream::Runix, &format!("$ tests {report}"));
                // From a container, the reports are copied out first.
                let base = match &container {
                    Some(_) => workdir.join(".runix-reports"),
                    None => workdir.clone(),
                };
                let read = safe_relative(report).and_then(|relative| match &container {
                    Some(c) => {
                        copied_out(c, report, &base, relative)?;
                        read_reports(&base, relative, held, &names_of(true, &base))
                    }
                    None => read_reports(&base, relative, held, &names_of(false, &base)),
                });
                match read {
                    Ok(cases) => {
                        // Its tool tried some again, and said in the end that they pass.
                        let cases = match result {
                            None => runix_tests::settled(cases),
                            Some(_) => cases,
                        };
                        for case in &cases {
                            let Some(why) = &case.flaky else { continue };
                            let why = match why.as_str() {
                                "" => String::new(),
                                why => format!(" ({why})"),
                            };
                            output.line(
                                Stream::Runix,
                                &format!(
                                    "unstable: {} failed, and passed when tried again{why}",
                                    case.key()
                                ),
                            );
                        }
                        let s = runix_tests::summary(&cases);
                        output.line(
                            Stream::Runix,
                            &format!(
                                "tests: {} passed, {} failed, {} skipped",
                                s.passed, s.failed, s.skipped
                            ),
                        );
                        for case in cases
                            .iter()
                            .filter(|c| c.outcome == runix_tests::Outcome::Failed)
                        {
                            output.line(
                                Stream::Runix,
                                &format!(
                                    "failed: {}{}",
                                    case.key(),
                                    case.message
                                        .as_deref()
                                        .map(|m| format!(" ({m})"))
                                        .unwrap_or_default()
                                ),
                            );
                        }
                        if let Ok(mut tests) = output.tests.lock() {
                            tests.extend(cases);
                        }
                        // Whatever the command that ran them said (`|| true`, a pipe).
                        if s.failed > 0 && result.is_none() {
                            output.line(
                                Stream::Runix,
                                "tests: the job fails: not all of its tests pass",
                            );
                            result = Some(Attempt::Failed { step, code: None });
                        }
                        // The reports themselves, kept as an artifact whether the job
                        // passes or not.
                        if let Some(name) = artifact {
                            match keep_artifact(&base, report, held, job, name, context, output) {
                                Ok(kept) => {
                                    output.line(
                                        Stream::Runix,
                                        &format!(
                                            "tests: {} report file{} kept as artifact {name}",
                                            kept.files.len(),
                                            if kept.files.len() == 1 { "" } else { "s" }
                                        ),
                                    );
                                    artifacts.push((kept, When::Always));
                                }
                                Err(e) => {
                                    output.line(Stream::Runix, &format!("artifact failed: {e}"));
                                    if result.is_none() {
                                        result = Some(Attempt::Failed { step, code: None });
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        output.line(Stream::Runix, &format!("tests: {e}"));
                        if result.is_none() {
                            result = Some(Attempt::Failed { step, code: None });
                        }
                    }
                }
            }
            Action::Coverage { report, at_least } => {
                output.line(Stream::Runix, &format!("$ coverage {report}"));
                let names = names_of(container.is_some(), &workdir);
                let read = safe_relative(report).and_then(|relative| {
                    let text = match &container {
                        Some(c) => {
                            let base = workdir.join(".runix-reports");
                            copied_out(c, report, &base, relative)?;
                            inside::text(&base, relative, held)?
                        }
                        None => inside::text(&workdir, relative, held)?,
                    };
                    let roots: Vec<&str> = names.iter().map(String::as_str).collect();
                    (runix_tests::coverage::parse(&text))
                        .map(|c| places::placed(c.inside(&roots), &workdir, held))
                });
                match read {
                    Ok(coverage) => {
                        let told = match coverage.lines {
                            0 => "coverage: no line of code in this report".to_owned(),
                            lines => format!(
                                "coverage: {:.1} % ({} of {lines} lines, {} files)",
                                coverage.percent(),
                                coverage.covered,
                                coverage.files.len()
                            ),
                        };
                        output.line(Stream::Runix, &told);
                        if let Some(percent) = at_least.filter(|p| coverage.below(*p)) {
                            output.line(
                                Stream::Runix,
                                &format!("coverage: less than {percent} % of the lines: the job fails (at_least)"),
                            );
                            if result.is_none() {
                                result = Some(Attempt::Failed { step, code: None });
                            }
                        }
                        if let Ok(mut c) = output.coverage.lock() {
                            match c.as_mut() {
                                Some(c) => c.merge(coverage),
                                None => *c = Some(coverage),
                            }
                        }
                    }
                    Err(e) => {
                        output.line(Stream::Runix, &format!("coverage: {e}"));
                        if result.is_none() {
                            result = Some(Attempt::Failed { step, code: None });
                        }
                    }
                }
            }
            Action::Sarif { report, fail_on } => {
                output.line(Stream::Runix, &format!("$ sarif {report}"));
                // Where the project is for a tool that writes its paths whole.
                let names = names_of(container.is_some(), &workdir);
                let read = safe_relative(report).and_then(|relative| {
                    let text = match &container {
                        Some(c) => {
                            let base = workdir.join(".runix-reports");
                            copied_out(c, report, &base, relative)?;
                            inside::text(&base, relative, held)?
                        }
                        None => inside::text(&workdir, relative, held)?,
                    };
                    let roots: Vec<&str> = names.iter().map(String::as_str).collect();
                    runix_tests::sarif::parse(&text, &roots)
                });
                match read {
                    Ok(mut findings) => {
                        for finding in &mut findings.list {
                            finding.message = output.masks.hide(&finding.message);
                        }
                        let refused = (fail_on.as_deref())
                            .and_then(runix_tests::sarif::Severity::parse)
                            .filter(|level| findings.at_least(*level) > 0);
                        output.line(Stream::Runix, &format!("sarif: {}", findings.summary()));
                        for finding in findings.list.iter().take(FINDINGS_SAID) {
                            output.line(
                                Stream::Runix,
                                &format!(
                                    "{}: {}{} ({}, {})",
                                    finding.severity.name(),
                                    (finding.place()).map_or(String::new(), |p| format!("{p}: ")),
                                    finding.message,
                                    finding.tool,
                                    finding.rule
                                ),
                            );
                        }
                        let more = findings.total() - findings.list.len().min(FINDINGS_SAID) as u64;
                        if more > 0 {
                            output.line(Stream::Runix, &format!("sarif: and {more} more"));
                        }
                        if let Some(level) = refused {
                            output.line(
                                Stream::Runix,
                                &format!(
                                    "sarif: {} at or above {}: the job fails (fail_on)",
                                    findings.at_least(level),
                                    level.name()
                                ),
                            );
                            if result.is_none() {
                                result = Some(Attempt::Failed { step, code: None });
                            }
                        }
                        if let Ok(mut f) = output.findings.lock() {
                            match f.as_mut() {
                                Some(f) => f.merge(findings),
                                None => *f = Some(findings),
                            }
                        }
                    }
                    Err(e) => {
                        output.line(Stream::Runix, &format!("sarif: {e}"));
                        if result.is_none() {
                            result = Some(Attempt::Failed { step, code: None });
                        }
                    }
                }
            }
            Action::Mutants { report, at_least } => {
                output.line(Stream::Runix, &format!("$ mutants {report}"));
                let names = names_of(container.is_some(), &workdir);
                let read = safe_relative(report).and_then(|relative| {
                    let text = match &container {
                        Some(c) => {
                            let base = workdir.join(".runix-reports");
                            copied_out(c, report, &base, relative)?;
                            inside::text(&base, relative, held)?
                        }
                        None => inside::text(&workdir, relative, held)?,
                    };
                    let roots: Vec<&str> = names.iter().map(String::as_str).collect();
                    runix_tests::mutants::parse(&text, &roots)
                });
                let failed = match read {
                    Ok(mut mutants) => {
                        for survivor in &mut mutants.list {
                            survivor.change = output.masks.hide(&survivor.change);
                        }
                        output.line(Stream::Runix, &format!("mutants: {}", mutants.summary()));
                        for survivor in mutants.list.iter().take(FINDINGS_SAID) {
                            let unseen = if survivor.unseen {
                                " (no test runs it)"
                            } else {
                                ""
                            };
                            output.line(
                                Stream::Runix,
                                &format!(
                                    "not noticed: {}: {}{unseen}",
                                    survivor.place(),
                                    survivor.change
                                ),
                            );
                        }
                        let more = mutants.survived - mutants.list.len().min(FINDINGS_SAID) as u64;
                        if more > 0 {
                            output.line(Stream::Runix, &format!("mutants: and {more} more"));
                        }
                        let below = at_least.filter(|percent| mutants.below(*percent));
                        if let Some(percent) = below {
                            output.line(
                                Stream::Runix,
                                &format!("mutants: fewer than {percent} % noticed: the job fails (at_least)"),
                            );
                        }
                        if let Ok(mut m) = output.mutants.lock() {
                            match m.as_mut() {
                                Some(m) => m.merge(mutants),
                                None => *m = Some(mutants),
                            }
                        }
                        below.is_some()
                    }
                    Err(e) => {
                        output.line(Stream::Runix, &format!("mutants: {e}"));
                        true
                    }
                };
                if failed && result.is_none() {
                    result = Some(Attempt::Failed { step, code: None });
                }
            }
            Action::Split { files, names, to } => {
                let asked = split::Asked {
                    files,
                    names: names.as_deref(),
                    to,
                };
                let place = split::Place {
                    workdir: &workdir,
                    held,
                    container: container.as_ref(),
                    deadline,
                };
                let told = (job.steps.get(step - 1)).map_or("split", String::as_str);
                output.line(Stream::Runix, &format!("$ {told}"));
                match split::step(job, &asked, checked_out.as_deref(), &place, output) {
                    Ok(said) => output.line(Stream::Runix, &said),
                    Err(e) => {
                        output.line(Stream::Runix, &format!("split: {e}"));
                        result = Some(Attempt::Failed { step, code: None });
                    }
                }
            }
            Action::Measures { report, worse_by } => {
                output.line(Stream::Runix, &format!("$ measures {report}"));
                let names = names_of(container.is_some(), &workdir);
                let read = safe_relative(report).and_then(|relative| {
                    let text = match &container {
                        Some(c) => {
                            let base = workdir.join(".runix-reports");
                            copied_out(c, report, &base, relative)?;
                            inside::text(&base, relative, held)?
                        }
                        None => inside::text(&workdir, relative, held)?,
                    };
                    let roots: Vec<&str> = names.iter().map(String::as_str).collect();
                    runix_tests::measures::parse(&text, &roots)
                });
                let failed = match read {
                    Ok(mut measures) => {
                        for measure in &mut measures.list {
                            measure.name = output.masks.hide(&measure.name);
                        }
                        measures.against(&context.usual);
                        let failed = measured(&measures, *worse_by, output);
                        if let Ok(mut m) = output.measures.lock() {
                            match m.as_mut() {
                                Some(m) => m.merge(measures),
                                None => *m = Some(measures),
                            }
                        }
                        failed
                    }
                    Err(e) => {
                        output.line(Stream::Runix, &format!("measures: {e}"));
                        true
                    }
                };
                if failed && result.is_none() {
                    result = Some(Attempt::Failed { step, code: None });
                }
            }
            Action::Download {
                name,
                from,
                to,
                release,
                ..
            } => {
                let from = from.as_deref().unwrap_or_default();
                let (said, whose) = match release {
                    Some(v) => (
                        format!("$ files of release {v} into {to}"),
                        format!("release {v}"),
                    ),
                    None => (
                        format!("$ artifact download {name} into {to}"),
                        format!("job {from}"),
                    ),
                };
                output.line(Stream::Runix, &said);
                let brought = received::bring(
                    &context.received,
                    (from, name, to),
                    &whose,
                    &workdir,
                    container.as_ref(),
                    (deadline, dated),
                    output,
                );
                match brought {
                    Ok(said) => output.line(Stream::Runix, &said),
                    Err(e) => {
                        output.line(Stream::Runix, &format!("artifact failed: {e}"));
                        result = Some(Attempt::Failed { step, code: None });
                    }
                }
            }
            Action::Artifact { upload, name, .. } => {
                match stage.keep(upload, name) {
                    Ok(artifact) => {
                        // One of the same name kept while it ran is this one now.
                        artifacts.retain(|(a, _): &(Artifact, When)| a.dir != artifact.dir);
                        artifacts.push((artifact, when));
                    }
                    // After a failure, the failure stays that of its step.
                    Err(e) => {
                        output.line(Stream::Runix, &format!("artifact failed: {e}"));
                        if result.is_none() {
                            result = Some(Attempt::Failed { step, code: None });
                        }
                        continue;
                    }
                }
            }
        }
    }
    if job.debug && result.is_none() {
        result = debug(
            job,
            context,
            output,
            &workdir,
            container.as_ref(),
            &mut sandbox,
            &env,
            deadline,
        );
    }
    if job.timeout.is_none() && matches!(result, Some(Attempt::TimedOut { .. })) {
        output.line(
            Stream::Runix,
            &format!(
                "a job that says no `timeout` has {}: say one to give it more",
                units_text(LONGEST.as_secs())
            ),
        );
    }
    // Its folders, once it passed, for the next run.
    if result.is_none()
        && !job.debug
        && let Some(kept) = &kept
    {
        let workspace = match &container {
            Some(container) => folders::Workspace::Container(container, deadline, output),
            None => folders::Workspace::Machine {
                workdir: &workdir,
                held,
            },
        };
        output.line(Stream::Runix, &folders::keep(kept, workspace));
    }
    // What its steps consumed, when it is not their machine that said it, one by one.
    match &container {
        Some(container) => {
            if let Some(told) = container.consumed() {
                output.consumed(told.cpu_ms, told.memory);
                output.held(|u| {
                    u.disk = told.disk;
                    u.received = told.received;
                    u.sent = told.sent;
                });
            }
        }
        None => {
            if let Some((cpu_ms, memory)) = sandbox.as_ref().and_then(|s| s.consumed()) {
                output.consumed(cpu_ms, memory);
            }
            if let Some((received, sent)) = sandbox.as_ref().and_then(|s| s.carried()) {
                output.held(|u| (u.received, u.sent) = (Some(received), Some(sent)));
            }
        }
    }
    // What the job left running is stopped with it.
    if let Some(sandbox) = sandbox.take() {
        let left = sandbox.stop_all();
        if left > 0 {
            output.line(
                Stream::Runix,
                &format!(
                    "sandbox: {left} process{} left running, stopped",
                    if left == 1 { "" } else { "es" }
                ),
            );
        }
    }
    // What its workspace holds now, when its steps ran on this machine.
    if container.is_none() {
        output.held(|u| u.disk = Some(size_of(&workdir)));
    }
    if context.keep {
        output.line(
            Stream::Runix,
            &format!("working directory kept: {}", workdir.display()),
        );
    } else {
        let _ = runix_sandbox::remove(&workdir);
    }
    match result {
        None => Attempt::Passed(artifacts.into_iter().map(|(a, _)| a).collect()),
        Some(ended) => {
            diagnostics.extend(
                artifacts
                    .into_iter()
                    .filter(|(_, when)| *when != When::Success)
                    .map(|(a, _)| a),
            );
            ended
        }
    }
}

/// The shell of a job run to be debugged: in its workspace (its container, its
/// sandbox), with its environment and its secrets, its steps written in `$RUNIX_STEPS`;
/// it reads what the person who debugs it types, until `exit`, or its time is up.
#[allow(clippy::too_many_arguments)]
fn debug(
    job: &PlannedJob,
    context: &RunContext,
    output: &Output,
    workdir: &Path,
    container: Option<&docker::Container>,
    sandbox: &mut Option<runix_sandbox::Sandbox>,
    env: &[(String, String)],
    deadline: Option<Instant>,
) -> Option<Attempt> {
    let step = job.actions.len() + 1;
    let Some(input) = &context.input else {
        output.line(Stream::Runix, "debug: nobody to type in its shell");
        return Some(Attempt::Failed { step, code: None });
    };
    // Its steps, one script each.
    let steps = workdir.join(DEBUG_STEPS);
    let mut written = Vec::new();
    let wrote = inside::folder(workdir, Path::new(DEBUG_STEPS))
        .map_err(|e| e.to_string())
        .and_then(|steps| {
            for (index, action) in job.actions.iter().enumerate() {
                let text = match job.step_name(index + 1) {
                    Some(name) => name.to_owned(),
                    None => job.steps.get(index).cloned().unwrap_or_default(),
                };
                if let Action::Run { command, with, .. } = action {
                    let mut script = String::new();
                    for (key, value) in with {
                        script.push_str(&format!(
                            "export RUNIX_WITH_{}='{}'\n",
                            variable(key),
                            value.replace('\'', "'\\''")
                        ));
                    }
                    script.push_str(command);
                    script.push('\n');
                    inside::place(&steps, Path::new(&format!("{}.sh", index + 1)))
                        .and_then(|place| fs::write(place, script))
                        .map_err(|e| e.to_string())?;
                    written.push((index + 1, Some(text)));
                } else {
                    written.push((index + 1, None::<String>));
                }
            }
            match container {
                Some(c) => c.copy_in(workdir, deadline, output),
                None => Ok(()),
            }
        });
    if let Err(e) = wrote {
        output.line(
            Stream::Runix,
            &format!("debug: cannot write its steps: {e}"),
        );
        return Some(Attempt::Failed { step, code: None });
    }
    let dir = match container {
        Some(_) => format!("{}/{DEBUG_STEPS}", docker::WORKSPACE),
        None => steps.display().to_string(),
    };
    output.line(
        Stream::Runix,
        &format!(
            "debug: a shell in the workspace of the job{}, until `exit`; its steps are in $RUNIX_STEPS:",
            job.timeout
                .map(|t| format!(" for {}", units_text(t)))
                .unwrap_or_default()
        ),
    );
    for (number, text) in &written {
        output.line(
            Stream::Runix,
            &match text {
                Some(text) => format!("  sh $RUNIX_STEPS/{number}.sh   # {text}"),
                None => {
                    let text = job.steps.get(number - 1).map_or("", String::as_str);
                    match job.actions.get(number - 1) {
                        Some(Action::Builtin { name }) if name == "checkout" => {
                            format!("  step {number} ({text}): done")
                        }
                        _ => format!("  step {number} ({text}): a step of RUNIX, not in the shell"),
                    }
                }
            },
        );
    }
    let mut env = env.to_vec();
    env.push(("RUNIX_STEPS".into(), dir));
    env.push(("RUNIX_DEBUG".into(), "true".into()));
    let command = DEBUG_SHELL;
    let end = match container {
        Some(c) => c.run_fed(command, &env, deadline, output, input),
        None => {
            let end = process::run_fed(
                command,
                workdir,
                &env,
                deadline,
                output,
                sandbox.as_ref(),
                input,
            );
            for line in sandbox.as_mut().map(|s| s.kills()).unwrap_or_default() {
                output.line(Stream::Runix, &line);
            }
            end
        }
    };
    if matches!(end, process::End::TimedOut) {
        output.line(Stream::Runix, "debug: the time is up");
    }
    ended(end, step, output)
}

/// The shell of a job run to be debugged, that goes on after a command that fails: one
/// command a line, each checked first, so
/// that a mistake does not end it (a shell reading a pipe stops at its first syntax
/// error, even `sh -i`); what a command changes (`cd`, variables) stays.
const DEBUG_SHELL: &str = r#"set +e; while IFS= read -r runix_line || [ -n "$runix_line" ]; do if (sh -n -c "$runix_line") 2>/dev/null; then eval "$runix_line"; else echo "debug: not a whole command (one a line): $runix_line" >&2; fi; done"#;

/// Where the steps of a job run to be debugged are written, in its workspace.
const DEBUG_STEPS: &str = ".runix-steps";

/// How long a job that says no `timeout` has on an agent: one that waits for ever (a test
/// that hangs, a program that asks something) does not keep its machine from the others.
const LONGEST: Duration = Duration::from_secs(6 * 3600);

/// How long a job has: what its `timeout` says; else [`LONGEST`] on an agent (`cloned`),
/// and no limit in the folder of who runs it, who sees it hang.
pub fn longest(timeout: Option<u64>, cloned: bool) -> Option<Duration> {
    timeout
        .map(Duration::from_secs)
        .or(cloned.then_some(LONGEST))
}

/// `5400` → `1h30m`.
fn units_text(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    let mut text = String::new();
    if h > 0 {
        text.push_str(&format!("{h}h"));
    }
    if m > 0 {
        text.push_str(&format!("{m}m"));
    }
    if s > 0 || text.is_empty() {
        text.push_str(&format!("{s}s"));
    }
    text
}

/// How an attempt ends whose container, services or toolchains could not be had: a job
/// cancelled meanwhile, or out of time, did not fail.
fn not_begun(output: &Output, deadline: Option<Instant>) -> Attempt {
    if output.cancelled() {
        Attempt::Cancelled { step: 0 }
    } else if deadline.is_some_and(|d| Instant::now() >= d) {
        Attempt::TimedOut { step: 0 }
    } else {
        Attempt::Failed {
            step: 0,
            code: None,
        }
    }
}

/// How a command of a step ended, when it did not pass.
fn ended(end: process::End, step: usize, output: &Output) -> Option<Attempt> {
    match end {
        process::End::Exited(0) => None,
        process::End::Exited(code) => {
            output.line(Stream::Runix, &format!("exit code {code}"));
            Some(Attempt::Failed {
                step,
                code: Some(code),
            })
        }
        process::End::Killed(by) => {
            let by = process::signal(by);
            output.line(Stream::Runix, &format!("stopped by {by}"));
            Some(Attempt::Failed { step, code: None })
        }
        process::End::TimedOut => {
            output.line(Stream::Runix, "out of time: stopped");
            Some(Attempt::TimedOut { step })
        }
        process::End::Cancelled => {
            output.line(Stream::Runix, "cancelled: stopped");
            Some(Attempt::Cancelled { step })
        }
        process::End::Error(e) => {
            output.line(Stream::Runix, &format!("cannot start: {e}"));
            Some(Attempt::Failed { step, code: None })
        }
    }
}

/// Where a job runs its steps.
struct Stage<'a> {
    workdir: &'a Path,
    held: bool,
    deadline: Option<Instant>,
    output: &'a Output,
    job: &'a PlannedJob,
    context: &'a RunContext,
    container: Option<&'a docker::Container>,
}

impl Stage<'_> {
    /// Keeps a file or a folder of the workspace as the artifact `name`.
    fn keep(&self, upload: &str, name: &str) -> Result<Artifact, String> {
        let (job, context, output) = (self.job, self.context, self.output);
        output.line(
            Stream::Runix,
            &format!("$ artifact upload {upload} as {name}"),
        );
        // From a container, the files are copied out first.
        let artifact = match self.container {
            Some(c) => {
                let relative = safe_relative(upload)?;
                let out = self.workdir.join(".runix-out");
                copied_out(c, upload, &out, relative)?;
                keep_artifact(&out, upload, self.held, job, name, context, output)?
            }
            None => keep_artifact(self.workdir, upload, self.held, job, name, context, output)?,
        };
        output.line(
            Stream::Runix,
            &format!(
                "{} files kept in {}",
                artifact.files.len(),
                artifact.dir.display()
            ),
        );
        Ok(artifact)
    }
}

/// Gives to the steps after `step` the variables it wrote for them ([`handed`]), and keeps
/// the artifacts it asked for, whether it passed or not: how it ended, failed too when
/// they cannot be read or kept.
fn take_handed(
    env: &mut Vec<(String, String)>,
    artifacts: &mut Vec<(Artifact, When)>,
    step: usize,
    end: Option<Attempt>,
    on: &Stage<'_>,
) -> Option<Attempt> {
    let job = on.job;
    // No time for them.
    let over = matches!(
        end,
        Some(Attempt::TimedOut { .. } | Attempt::Cancelled { .. })
    );
    if over {
        return end;
    }
    let taken = match on.container {
        Some(c) => c.handed(on.deadline, on.output),
        None => handed::take(on.workdir, handed::FILE, on.held)
            .and_then(|v| Ok((v, handed::take(on.workdir, handed::UPLOADS, on.held)?))),
    };
    let (read, uploads) = match taken {
        Ok((variables, uploads)) => (Ok(variables), uploads),
        Err(e) => (Err(e), Vec::new()),
    };
    // Nobody after it to give them to.
    let last = step >= job.actions.len();
    let end = if last && job.outputs.is_empty() && read.is_ok() {
        end
    } else {
        give_handed(env, (step, last), end, read, on)
    };
    let kept = handed::uploads(&uploads).and_then(|asked| {
        for (name, path) in asked {
            let artifact = on.keep(&path, &name)?;
            artifacts.retain(|(a, _)| a.dir != artifact.dir);
            // What a step that failed kept tells why.
            artifacts.push((artifact, When::Always));
        }
        Ok(())
    });
    match kept {
        Ok(()) => end,
        Err(e) => {
            on.output
                .line(Stream::Runix, &format!("artifact failed: {e}"));
            Some(end.unwrap_or(Attempt::Failed { step, code: None }))
        }
    }
}

/// The variables a step wrote, given to the next ones.
fn give_handed(
    env: &mut Vec<(String, String)>,
    (step, last): (usize, bool),
    end: Option<Attempt>,
    read: Result<Vec<u8>, String>,
    on: &Stage<'_>,
) -> Option<Attempt> {
    let job = on.job;
    // It says why already, as when its container was stopped.
    if read.is_err() && end.is_some() {
        return end;
    }
    let read = read.and_then(|bytes| {
        let variables = handed::read(&bytes, &job.secrets)?;
        give(job, &variables, on.output)?;
        Ok(variables)
    });
    match read {
        Ok(variables) if variables.is_empty() => end,
        Ok(variables) => {
            let mut names: Vec<String> = Vec::new();
            for (name, value) in variables {
                env.retain(|(known, _)| *known != name);
                if !names.contains(&name) {
                    names.push(name.clone());
                }
                env.push((name, value));
            }
            if !last {
                on.output.line(
                    Stream::Runix,
                    &format!("for the next steps: {}", names.join(", ")),
                );
            }
            end
        }
        Err(e) => {
            on.output.line(Stream::Runix, &format!("$RUNIX_ENV: {e}"));
            Some(end.unwrap_or(Attempt::Failed { step, code: None }))
        }
    }
}

/// Keeps, out of the variables a step wrote, those its job gives to the jobs that depend on
/// it: a secret is never one of them, whatever its name there.
fn give(job: &PlannedJob, variables: &[(String, String)], output: &Output) -> Result<(), String> {
    let given = variables.iter().filter(|(n, _)| job.outputs.contains(n));
    let Ok(mut outputs) = output.outputs.lock() else {
        return Ok(());
    };
    for (name, value) in given {
        if output.masks.hide(value) != *value {
            return Err(format!(
                "`{name}` holds a secret, and the job gives it to others (`outputs:`)"
            ));
        }
        outputs.insert(name.clone(), value.clone());
    }
    let size: usize = outputs.iter().map(|(n, v)| n.len() + v.len()).sum();
    if size > handed::MOST {
        return Err(format!(
            "the job gives more than {} KB to others (`outputs:`)",
            handed::MOST / 1024
        ));
    }
    Ok(())
}

/// Whether a job that passed gave all it says it gives: said in its log, or why not.
fn gave_all(job: &PlannedJob, output: &Output) -> bool {
    if job.outputs.is_empty() {
        return true;
    }
    let missing: Vec<&str> = {
        let outputs = output.outputs.lock().unwrap_or_else(|e| e.into_inner());
        let missing = job.outputs.iter().filter(|o| !outputs.contains_key(*o));
        missing.map(String::as_str).collect()
    };
    if missing.is_empty() {
        output.line(
            Stream::Runix,
            &format!("for the jobs after this one: {}", job.outputs.join(", ")),
        );
        return true;
    }
    output.line(
        Stream::Runix,
        &format!(
            "outputs: no step wrote {} in $RUNIX_ENV (NAME=VALUE): the job fails",
            missing.join(", ")
        ),
    );
    false
}

/// What it gives, as its last attempt left it.
fn gave(output: &Output) -> BTreeMap<String, String> {
    let mut outputs = output.outputs.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *outputs)
}

/// `destination` → `DESTINATION`, `dry-run` → `DRY_RUN`.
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

/// `upload` as a path inside the working directory, or why it is not one.
fn safe_relative(upload: &str) -> Result<&Path, String> {
    let relative = Path::new(upload);
    if upload.trim().is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "`{upload}` must be a path inside the working directory"
        ));
    }
    Ok(relative)
}

/// Copies `upload` (a file or a folder of the working directory) to the artifacts of
/// the run, with the SHA-256 of every file in `SHA256SUMS`.
#[allow(clippy::too_many_arguments)]
fn keep_artifact(
    workdir: &Path,
    upload: &str,
    held: bool,
    job: &PlannedJob,
    name: &str,
    context: &RunContext,
    output: &Output,
) -> Result<Artifact, String> {
    let relative = safe_relative(upload)?;
    let source = inside::read(workdir, relative, held)?;
    if !source.exists() {
        return Err(format!("`{upload}` does not exist"));
    }
    let kept = Path::new(ARTIFACTS_DIR)
        .join(context.run.to_string())
        // Each job its own: two jobs of a run that keep an artifact of the same name
        // at the same time never take each other's files.
        .join(slug(&job.id))
        .join(slug(name));
    // Through no link of a project an agent cloned: it would have it write elsewhere.
    let dir = if context.cloned {
        inside::folder(&context.project, &kept).map_err(|e| e.to_string())?
    } else {
        context.project.join(kept)
    };
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Where each one is in the workspace, and its name in the artifact.
    let list: Vec<(PathBuf, String)> = if source.is_dir() {
        checkout::walk_with_links(&source)
            .into_iter()
            .filter_map(|file| {
                let inside = file.strip_prefix(&source).ok()?;
                // The whole workspace is not what its tools downloaded, unless that is
                // what is asked for.
                let downloaded = |path: &Path| {
                    let mut parts = path.components();
                    let first = parts.find(|c| *c != std::path::Component::CurDir);
                    first.is_some_and(|c| c.as_os_str() == tools::FOLDER)
                };
                if !downloaded(relative) && downloaded(&relative.join(inside)) {
                    return None;
                }
                Some((
                    relative.join(inside),
                    checkout::slashes(&inside.to_string_lossy()),
                ))
            })
            .collect()
    } else {
        let name = relative.file_name().unwrap_or(relative.as_os_str());
        vec![(relative.to_owned(), name.to_string_lossy().into_owned())]
    };
    // No more than the job may have on its disk: a file may say it holds more than it
    // takes there.
    let most = job
        .resources
        .as_ref()
        .and_then(|r| r.disk.as_deref())
        .and_then(|d| runix_workflow::units::parse_size(d).ok());
    let mut total = 0;
    let mut left_out = Vec::new();
    let mut files = Vec::new();
    for (path, inside) in list {
        // Never kept under another name, that two of them could share.
        let named = path.file_name().map(std::ffi::OsStr::to_str);
        let why = match named {
            Some(None) => Some("is no text (UTF-8)"),
            _ if inside.chars().any(char::is_control) => Some("holds a control character"),
            _ => None,
        };
        if let Some(why) = why {
            return Err(format!(
                "the name {inside:?} {why}, which its checksums cannot carry: rename the file"
            ));
        }
        // In a folder, a link is kept as the file it leads to in the workspace; one to
        // a folder, to nothing or out of it is left out, and said.
        let link = source.is_dir()
            && workdir
                .join(&path)
                .symlink_metadata()
                .is_ok_and(|m| m.is_symlink());
        let mut from = match inside::open(workdir, &path, held || link) {
            Err(_) if link => {
                left_out.push(inside);
                continue;
            }
            file => file?,
        };
        let failed = |e: std::io::Error| format!("{inside}: {e}");
        total += from.metadata().map_err(failed)?.len();
        if most.is_some_and(|most| total > most) {
            return Err(format!("`{upload}` is beyond the disk of the job"));
        }
        let target = dir.join(&inside);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut to = fs::File::create_new(&target).map_err(failed)?;
        // A program stays one.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if from.metadata().map_err(failed)?.permissions().mode() & 0o100 != 0 {
                to.set_permissions(fs::Permissions::from_mode(0o755))
                    .map_err(failed)?;
            }
        }
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let read = from.read(&mut buffer).map_err(failed)?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
            to.write_all(&buffer[..read]).map_err(failed)?;
        }
        let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        files.push((inside, hash));
    }
    if !left_out.is_empty() {
        let shown = left_out
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        output.line(
            Stream::Runix,
            &format!(
                "{} link{} to no file of the workspace left out: {shown}{}",
                left_out.len(),
                if left_out.len() == 1 { "" } else { "s" },
                if left_out.len() > 5 { "…" } else { "" }
            ),
        );
    }
    files.sort();
    let sums: String = files
        .iter()
        .map(|(path, hash)| format!("{hash}  {path}\n"))
        .collect();
    fs::write(dir.join("SHA256SUMS"), sums).map_err(|e| e.to_string())?;
    Ok(Artifact {
        name: name.to_owned(),
        dir,
        files,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_job_that_says_no_timeout_does_not_hold_an_agent_for_ever() {
        use std::time::Duration;
        let hours = |n: u64| Some(Duration::from_secs(n * 3600));
        assert_eq!(super::longest(None, true), hours(6));
        assert_eq!(super::longest(None, false), None);
        assert_eq!(super::longest(Some(12 * 3600), true), hours(12));
        assert_eq!(super::longest(Some(3600), false), hours(1));
    }

    /// Two runs begun together in a project, by two terminals: each has its own folder.
    #[test]
    fn runs_begun_together_have_numbers_of_their_own() {
        let project = std::env::temp_dir().join(format!("runix-exec-runs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&project);
        let begin = std::sync::Barrier::new(8);
        let one = || {
            begin.wait();
            let runs = (0..20).map(|_| super::new_run(&project).unwrap().0);
            runs.collect::<Vec<_>>()
        };
        let mut runs: Vec<u32> = std::thread::scope(|s| {
            let all: Vec<_> = (0..8).map(|_| s.spawn(one)).collect();
            all.into_iter().flat_map(|t| t.join().unwrap()).collect()
        });
        runs.sort_unstable();
        assert_eq!(runs, (1..=160).collect::<Vec<u32>>());
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn a_job_gets_no_more_than_the_owner_of_its_machine_gives() {
        let workflow = runix_workflow::parse(
            "jobs:\n  a:\n    runner: linux\n    resources: { cpu: 8, memory: 512MB }\n    steps: [{ run: 'true' }]\n",
        )
        .unwrap();
        let job = &runix_workflow::plan(&workflow, &Default::default()).jobs[0];
        let most = Most {
            cpus: Some(2),
            memory: Some(4 << 30),
            disk: Some(20 << 30),
        };
        let held = within(job, &most).resources.unwrap();
        assert_eq!(held.cpu, Some(2));
        assert_eq!(held.memory.as_deref(), Some("512MB"));
        assert_eq!(held.disk.as_deref(), Some("20GB"));
        assert_eq!(within(job, &Most::default()).resources, job.resources);
    }

    use super::*;

    #[test]
    fn slugs_and_variables() {
        assert_eq!(slug("test (linux, stable)"), "test-linux-stable");
        assert_eq!(slug("ios_build"), "ios_build");
        assert_eq!(variable("dry-run"), "DRY_RUN");
    }

    /// Several writes a line cost as many system calls, for a log of thousands of them.
    #[cfg(unix)]
    #[test]
    fn a_line_goes_to_the_log_in_one_write() {
        // One datagram for each write.
        let (log, read) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let output = Output {
            job: "a".into(),
            log: Mutex::new(File::from(std::os::fd::OwnedFd::from(log))),
            emit: Arc::new(|_| {}),
            masks: runix_secrets::Masks::new(vec!["hunter22".into()]),
            tests: Mutex::default(),
            coverage: Mutex::default(),
            findings: Mutex::default(),
            mutants: Mutex::default(),
            outputs: Mutex::default(),
            measures: Mutex::default(),
            cancel: Arc::default(),
            usage: Mutex::default(),
            toolchains: Mutex::default(),
            images: Mutex::default(),
            plain: false,
        };
        output.line(Stream::Stdout, "one");
        output.line(Stream::Runix, "with hunter22");
        let mut bytes = [0; 256];
        let mut write = || {
            let n = read.recv(&mut bytes).unwrap();
            String::from_utf8(bytes[..n].to_vec()).unwrap()
        };
        assert_eq!(write(), "  out | one\n");
        assert_eq!(write(), "runix | with ***\n");
    }
}
