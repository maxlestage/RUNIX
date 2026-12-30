//! Observability of the platform itself: Prometheus metrics, health checks of every
//! service, and alerts.
//!
//! - `GET /metrics` (with a token): the Prometheus text format. HTTP requests by route,
//!   method and status, with a histogram of their durations; agents, jobs and
//!   pipelines by state; how long the jobs ran and the pipelines took (histograms); scheduler placements and the time jobs waited in the queue
//!   (a histogram), the jobs ready and the oldest wait; artifact uploads; deployments;
//!   faults of the lab; the cache (jobs that reused a result, of their machine or of
//!   another, or ran again, the time saved, the results shared); what each registry
//!   holds; the deliveries of the forges; the jobs running and the quota of each
//!   organisation; the agents paused; what the server process uses (the standard
//!   `process_*` metrics) and its machine (CPUs, memory, load, the disk of its data).
//! - `GET /api/v1/health`: every service checked for real: the database (a query),
//!   the artifact store (a file written and read back), the disk of the data (room
//!   left), the secrets vault, the agents,
//!   the queue (refused when jobs are ready and no machine takes any), the scheduler
//!   (every ready job placed again, timed), the cache, the registries, the webhooks
//!   (refused when the last delivery could not be handled).
//! - `GET /api/v1/alerts`: what needs attention now (see [`crate::alerts`]).

use std::collections::BTreeMap;
use std::fmt::Write;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_executor::{Outcome, Status};
use runix_runner::protocol::{self, Alert, Check, Health, JobState};

use crate::Shared;

/// The upper bounds of the buckets of the histograms, in seconds.
const BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// A Prometheus histogram.
#[derive(Clone, Debug, Default)]
pub(crate) struct Histogram {
    /// Observations at most each bound (cumulative when written).
    counts: [u64; BUCKETS.len()],
    sum: f64,
    count: u64,
}

impl Histogram {
    pub(crate) fn observe(&mut self, value: Duration) {
        let v = value.as_secs_f64();
        for (i, bound) in BUCKETS.iter().enumerate() {
            if v <= *bound {
                self.counts[i] += 1;
            }
        }
        self.sum += v;
        self.count += 1;
    }

    fn write(&self, out: &mut String, name: &str, labels: &str) {
        let sep = if labels.is_empty() { "" } else { "," };
        for (i, bound) in BUCKETS.iter().enumerate() {
            let _ = writeln!(
                out,
                "{name}_bucket{{{labels}{sep}le=\"{bound}\"}} {}",
                self.counts[i]
            );
        }
        let _ = writeln!(
            out,
            "{name}_bucket{{{labels}{sep}le=\"+Inf\"}} {}",
            self.count
        );
        let braces = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{labels}}}")
        };
        let _ = writeln!(out, "{name}_sum{braces} {}", self.sum);
        let _ = writeln!(out, "{name}_count{braces} {}", self.count);
    }
}

/// The bounds of the histograms of the jobs and pipelines, in seconds: from a second
/// to an hour.
const RUN_BUCKETS: [f64; 11] = [
    1.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0,
];

/// A histogram of lengths of time, over [`RUN_BUCKETS`].
#[derive(Clone, Copy, Default)]
struct Spread {
    /// How many are under each bound.
    under: [u64; RUN_BUCKETS.len()],
    count: u64,
    seconds: f64,
}

impl Spread {
    fn add(&mut self, seconds: f64) {
        for (under, bound) in self.under.iter_mut().zip(RUN_BUCKETS) {
            *under += u64::from(seconds <= bound);
        }
        self.count += 1;
        self.seconds += seconds;
    }

    fn merge(&mut self, other: &Spread) {
        for (under, more) in self.under.iter_mut().zip(other.under) {
            *under += more;
        }
        self.count += other.count;
        self.seconds += other.seconds;
    }

    fn write(&self, out: &mut String, name: &str, labels: &str) {
        for (bound, n) in RUN_BUCKETS.iter().zip(self.under) {
            let _ = writeln!(out, "{name}_bucket{{{labels},le=\"{bound}\"}} {n}");
        }
        let _ = writeln!(out, "{name}_bucket{{{labels},le=\"+Inf\"}} {}", self.count);
        let _ = writeln!(out, "{name}_sum{{{labels}}} {}", self.seconds);
        let _ = writeln!(out, "{name}_count{{{labels}}} {}", self.count);
    }
}

/// What the metrics count of the jobs of a pipeline.
#[derive(Default)]
pub(crate) struct Tally {
    /// How many are in each state.
    states: BTreeMap<&'static str, u64>,
    /// How long those that ended ran, by result and execution.
    ran: BTreeMap<(&'static str, &'static str), Spread>,
    cache: CacheCount,
}

/// The tally of the jobs of `p`, counted once until one of them changes.
fn tally(p: &crate::Pipeline) -> &Tally {
    p.jobs.known.tally.get_or_init(|| {
        let mut t = Tally::default();
        for (j, planned) in p.jobs.iter().zip(&p.plan.jobs) {
            let state = state_name(&j.state);
            *t.states.entry(state).or_default() += 1;
            if let (JobState::Done(_), Some(started), Some(ended)) = (&j.state, j.started, j.ended)
                && let Ok(d) = ended.duration_since(started)
            {
                let execution = match planned.execution {
                    runix_workflow::Execution::Simulated => "simulated",
                    _ => "real",
                };
                let ran = t.ran.entry((state, execution)).or_default();
                ran.add(d.as_secs_f64());
            }
            if let Some(note) = &j.cache {
                t.cache.add(note);
            }
        }
        std::sync::Arc::new(t)
    })
}

/// What is counted as it happens.
#[derive(Default)]
pub(crate) struct Metrics {
    requests: BTreeMap<(String, String, u16), u64>,
    durations: BTreeMap<String, Histogram>,
    pub(crate) placements: u64,
    pub(crate) queue_wait: Histogram,
    pub(crate) uploads: BTreeMap<&'static str, u64>,
    pub(crate) traces: BTreeMap<&'static str, u64>,
    /// The deliveries of the forges, by forge and answer.
    webhooks: BTreeMap<(&'static str, u16), u64>,
    /// The last one: when, from which forge, and its answer.
    last_webhook: Option<(Instant, &'static str, u16)>,
}

impl Metrics {
    /// A delivery of `forge`, answered `status`.
    pub(crate) fn webhook(&mut self, forge: &'static str, status: u16) {
        *self.webhooks.entry((forge, status)).or_default() += 1;
        self.last_webhook = Some((Instant::now(), forge, status));
    }
}

/// What the jobs kept say of their cache.
#[derive(Default)]
struct CacheCount {
    /// Jobs that reused a result instead of running.
    reused: u64,
    /// Of them, a result made on another machine (the shared cache).
    shared: u64,
    /// Jobs that ran again, their cache invalidated.
    missed: u64,
    /// The time the reuses saved.
    saved_ms: u64,
}

impl CacheCount {
    /// One more job, and what its cache decided.
    fn add(&mut self, note: &runix_cache::Note) {
        if note.reused.is_some() {
            self.reused += 1;
            self.saved_ms += note.saved_ms;
            self.shared += u64::from(note.shared);
        } else if note.miss.is_some() {
            self.missed += 1;
        }
    }

    fn merge(&mut self, other: &CacheCount) {
        self.reused += other.reused;
        self.shared += other.shared;
        self.missed += other.missed;
        self.saved_ms += other.saved_ms;
    }
}

fn cache_count(inner: &crate::Inner) -> CacheCount {
    let mut c = CacheCount::default();
    for p in &inner.pipelines {
        c.merge(&tally(p).cache);
    }
    c
}

/// The packages, images and files of each registry.
fn registries(inner: &crate::Inner) -> [(&'static str, usize); 8] {
    [
        ("cargo", inner.crates.len()),
        ("maven", inner.maven.len()),
        ("npm", inner.npm.len()),
        ("oci", inner.images.len()),
        ("pypi", inner.pypi.len()),
        ("rubygems", inner.gems.len()),
        ("nuget", inner.nuget.len()),
        ("generic", inner.generic.len()),
    ]
}

/// The real jobs ready to run, and how long the oldest has waited.
fn ready_jobs(inner: &crate::Inner) -> (usize, Duration) {
    let mut ready = 0;
    let mut oldest = Duration::ZERO;
    // One whose turn has not come waits for no machine.
    let held = crate::turns::held(&inner.pipelines, &inner.agents);
    for p in (inner.pipelines.iter()).filter(|p| !p.done && !p.paused && !held.contains_key(&p.id))
    {
        for (i, j) in p.jobs.iter().enumerate() {
            if crate::ready(p, i)
                && p.plan.jobs[i].execution != runix_workflow::Execution::Simulated
            {
                ready += 1;
                if let Some(at) = j.queued_at {
                    oldest = oldest.max(at.elapsed());
                }
            }
        }
    }
    (ready, oldest)
}

/// A label value, escaped as the format wants.
fn label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// How long a request waited, on purpose, for something to answer ([`crate::waits`]).
#[derive(Clone, Copy)]
pub(crate) struct Waited(pub(crate) Duration);

/// Counts every request of a route (its method, its status, its duration) and logs it:
/// by its route, never its path, which may hold a code or a name not to be written down.
/// The traffic of the agents about their jobs and the scrapes of the monitoring are
/// logged at `debug`, the others at `info`, those the server failed at `error`.
pub(crate) async fn measure(
    State(server): State<Shared>,
    request: Request,
    next: Next,
) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".into());
    let method = request.method().to_string();
    let started = Instant::now();
    let response = next.run(request).await;
    // What an agent waited for a job is not what its answer took.
    let waited = response.extensions().get::<Waited>().map(|w| w.0);
    let elapsed = started.elapsed().saturating_sub(waited.unwrap_or_default());
    let status = response.status().as_u16();
    // Milliseconds, to the microsecond.
    let millis = (elapsed.as_secs_f64() * 1e6).round() / 1000.0;
    if status >= 500 {
        tracing::error!(target: "runix::http", %method, %route, status, millis, "request");
    } else if route.starts_with("/api/v1/agents/jobs/")
        || route.starts_with("/api/v1/agents/blobs/")
        || [
            protocol::HEARTBEAT,
            protocol::BLOBS_MISSING,
            protocol::METRICS,
            protocol::HEALTH,
        ]
        .contains(&route.as_str())
    {
        tracing::debug!(target: "runix::http", %method, %route, status, millis, "request");
    } else {
        tracing::info!(target: "runix::http", %method, %route, status, millis, "request");
    }
    if let Ok(mut m) = server.metrics.lock() {
        *m.requests
            .entry((route.clone(), method, status))
            .or_default() += 1;
        m.durations.entry(route).or_default().observe(elapsed);
    }
    response
}

fn metric(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

/// How long a pipeline took: from the queueing of its first job to the end of its last.
pub(crate) fn took_time(p: &crate::Pipeline) -> Option<Duration> {
    *p.jobs.known.took.get_or_init(|| {
        let first = p.jobs.iter().filter_map(|j| j.queued).min()?;
        let last = p.jobs.iter().filter_map(|j| j.ended).max()?;
        last.duration_since(first).ok()
    })
}

pub(crate) fn state_name(state: &JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Done(status) => match status {
            Status::Passed => "passed",
            Status::Failed { .. } => "failed",
            Status::TimedOut { .. } => "timed_out",
            Status::Simulated => "simulated",
            Status::Skipped(_) => "skipped",
            Status::Unavailable(_) => "unavailable",
            Status::WaitingApproval => "waiting_approval",
            Status::Reused(_) => "reused",
            Status::Cancelled(_) => "cancelled",
        },
    }
}

/// `GET /metrics`.
pub(crate) async fn metrics(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        measured(&server).await,
    )
        .into_response()
}

/// What the server measures, in the text format of Prometheus.
pub(crate) async fn measured(server: &crate::Server) -> String {
    let mut out = String::new();
    metric(
        &mut out,
        "runix_build_info",
        "gauge",
        "The version of the RUNIX server.",
    );
    let _ = writeln!(
        out,
        "runix_build_info{{version=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION")
    );
    let data = server.config.data.clone();
    if let Ok((usage, host, disk)) = tokio::task::spawn_blocking(move || {
        use runix_runner_agent::system;
        (system::usage(), system::host(), system::disk(&data))
    })
    .await
    {
        system_metrics(&mut out, usage, &host, disk);
    }
    {
        let mut inner = server.inner.lock().await;
        inner.sweep(server.config.offline_after);
        let mut agents: BTreeMap<(&str, &str), u64> = BTreeMap::new();
        for a in &inner.agents {
            let execution = if a.profile.machine.execution == "simulated" {
                "simulated"
            } else {
                "real"
            };
            *agents
                .entry((if a.online { "online" } else { "offline" }, execution))
                .or_default() += 1;
        }
        metric(
            &mut out,
            "runix_agents",
            "gauge",
            "Agents, by state and execution.",
        );
        for ((state, execution), n) in &agents {
            let _ = writeln!(
                out,
                "runix_agents{{state=\"{state}\",execution=\"{execution}\"}} {n}"
            );
        }
        metric(
            &mut out,
            "runix_agent_running_jobs",
            "gauge",
            "Jobs running on each agent.",
        );
        metric(
            &mut out,
            "runix_agent_capacity",
            "gauge",
            "Jobs each agent may run at once.",
        );
        metric(
            &mut out,
            "runix_agent_online",
            "gauge",
            "Whether each agent is online: 1, or 0 once it was not heard from for too long.",
        );
        for a in &inner.agents {
            let name = label(&a.name);
            let _ = writeln!(
                out,
                "runix_agent_online{{agent=\"{name}\"}} {}",
                u8::from(a.online)
            );
            let _ = writeln!(
                out,
                "runix_agent_running_jobs{{agent=\"{name}\"}} {}",
                a.running.len()
            );
            let _ = writeln!(
                out,
                "runix_agent_capacity{{agent=\"{name}\"}} {}",
                a.capacity
            );
        }
        metric(
            &mut out,
            "runix_agent_resource",
            "gauge",
            "What the machine of each agent has, as it registered, and what its running jobs hold of it: CPUs, bytes of memory and of disk, GPUs.",
        );
        for (a, taken) in inner
            .agents
            .iter()
            .zip(crate::room::taken(&inner.agents, &inner.pipelines))
        {
            let (name, m) = (label(&a.name), &a.profile.machine);
            for (resource, total, reserved) in [
                ("cpus", Some(m.cpus as u64), taken.cpus),
                ("memory", Some(m.memory), taken.memory),
                // Its size is with what is measured of it.
                ("disk", None, taken.disk),
                ("gpus", Some(u64::from(m.gpus)), taken.gpus),
            ] {
                if let Some(total) = total {
                    let _ = writeln!(
                        out,
                        "runix_agent_resource{{agent=\"{name}\",resource=\"{resource}\",kind=\"total\"}} {total}"
                    );
                }
                let _ = writeln!(
                    out,
                    "runix_agent_resource{{agent=\"{name}\",resource=\"{resource}\",kind=\"reserved\"}} {reserved}"
                );
            }
        }
        // What the machines use, as their agents measured it at their last heartbeat: not
        // what one that is gone used.
        let measured: Vec<_> = inner
            .agents
            .iter()
            .filter(|a| a.online)
            .filter_map(|a| Some((label(&a.name), a.machine.as_ref()?)))
            .collect();
        if !measured.is_empty() {
            metric(
                &mut out,
                "runix_agent_memory_bytes",
                "gauge",
                "Memory of the machine of each agent: all of it, and what new work can still have.",
            );
            for (name, m) in &measured {
                let _ = writeln!(
                    out,
                    "runix_agent_memory_bytes{{agent=\"{name}\",kind=\"total\"}} {}",
                    m.memory_total
                );
                let _ = writeln!(
                    out,
                    "runix_agent_memory_bytes{{agent=\"{name}\",kind=\"available\"}} {}",
                    m.memory_available
                );
            }
            metric(
                &mut out,
                "runix_agent_disk_bytes",
                "gauge",
                "The disk each agent works on: its size, and what can still be written.",
            );
            for (name, m) in &measured {
                let _ = writeln!(
                    out,
                    "runix_agent_disk_bytes{{agent=\"{name}\",kind=\"total\"}} {}",
                    m.disk_total
                );
                let _ = writeln!(
                    out,
                    "runix_agent_disk_bytes{{agent=\"{name}\",kind=\"available\"}} {}",
                    m.disk_available
                );
            }
            metric(
                &mut out,
                "runix_agent_load",
                "gauge",
                "Load average of the machine of each agent, over 1, 5 and 15 minutes.",
            );
            for (name, load) in measured.iter().filter_map(|(n, m)| Some((n, m.load?))) {
                for (period, l) in ["1m", "5m", "15m"].iter().zip(load) {
                    let _ = writeln!(
                        out,
                        "runix_agent_load{{agent=\"{name}\",period=\"{period}\"}} {l}"
                    );
                }
            }
        }
        let mut jobs: BTreeMap<&str, u64> = BTreeMap::new();
        let mut outcomes: BTreeMap<&str, u64> = BTreeMap::new();
        // How long the jobs ran, by result and execution, and the pipelines took, from
        // the queueing of their first job to the end of their last, by outcome: from
        // the times kept with each job, so a restart loses none.
        let mut ran: BTreeMap<(&str, &str), Spread> = BTreeMap::new();
        let mut took: BTreeMap<&str, Spread> = BTreeMap::new();
        for p in &inner.pipelines {
            let tally = tally(p);
            for (state, n) in &tally.states {
                *jobs.entry(state).or_default() += n;
            }
            for (of, spread) in &tally.ran {
                ran.entry(*of).or_default().merge(spread);
            }
            let outcome = match crate::outcome(p) {
                None => "running",
                Some(Outcome::Passed) => "passed",
                Some(Outcome::Failed) => "failed",
                Some(Outcome::Hybrid) => "hybrid",
                Some(Outcome::Waiting) => "waiting",
                Some(Outcome::Cancelled) => "cancelled",
            };
            *outcomes.entry(outcome).or_default() += 1;
            if !["running", "waiting"].contains(&outcome)
                && let Some(d) = took_time(p)
            {
                took.entry(outcome).or_default().add(d.as_secs_f64());
            }
        }
        metric(
            &mut out,
            "runix_job_duration_seconds",
            "histogram",
            "How long the jobs kept ran on their machine, by result and execution.",
        );
        for ((result, execution), spread) in &ran {
            spread.write(
                &mut out,
                "runix_job_duration_seconds",
                &format!("result=\"{result}\",execution=\"{execution}\""),
            );
        }
        metric(
            &mut out,
            "runix_pipeline_duration_seconds",
            "histogram",
            "How long the pipelines kept took, from the queueing of their first job to the end of their last, by outcome.",
        );
        for (outcome, spread) in &took {
            spread.write(
                &mut out,
                "runix_pipeline_duration_seconds",
                &format!("outcome=\"{outcome}\""),
            );
        }
        metric(
            &mut out,
            "runix_jobs",
            "gauge",
            "Jobs of the pipelines kept, by state.",
        );
        for (state, n) in &jobs {
            let _ = writeln!(out, "runix_jobs{{state=\"{state}\"}} {n}");
        }
        metric(
            &mut out,
            "runix_pipelines",
            "gauge",
            "Pipelines kept, by outcome.",
        );
        for (outcome, n) in &outcomes {
            let _ = writeln!(out, "runix_pipelines{{outcome=\"{outcome}\"}} {n}");
        }
        let mut deployments: BTreeMap<String, u64> = BTreeMap::new();
        for d in &inner.deployments {
            *deployments
                .entry(format!("{:?}", d.state).to_lowercase())
                .or_default() += 1;
        }
        metric(
            &mut out,
            "runix_deployments",
            "gauge",
            "Deployments of the journal, by state.",
        );
        for (state, n) in &deployments {
            let _ = writeln!(out, "runix_deployments{{state=\"{state}\"}} {n}");
        }
        metric(
            &mut out,
            "runix_lab_faults",
            "gauge",
            "Faults of the lab in force.",
        );
        let _ = writeln!(out, "runix_lab_faults {}", inner.faults().len());
        metric(
            &mut out,
            "runix_agents_paused",
            "gauge",
            "Agents paused: they take no new job.",
        );
        let _ = writeln!(
            out,
            "runix_agents_paused {}",
            inner.agents.iter().filter(|a| a.on_pause()).count()
        );
        let (ready, oldest) = ready_jobs(&inner);
        metric(
            &mut out,
            "runix_queue_ready_jobs",
            "gauge",
            "Real jobs ready to run, waiting for a machine.",
        );
        let _ = writeln!(out, "runix_queue_ready_jobs {ready}");
        metric(
            &mut out,
            "runix_queue_oldest_wait_seconds",
            "gauge",
            "How long the oldest ready job has waited.",
        );
        let _ = writeln!(
            out,
            "runix_queue_oldest_wait_seconds {}",
            oldest.as_secs_f64()
        );
        let cache = cache_count(&inner);
        metric(
            &mut out,
            "runix_cache_jobs",
            "gauge",
            "Jobs kept, by what their cache did: reused a result (of this machine or of another, shared), or ran again (missed).",
        );
        let _ = writeln!(
            out,
            "runix_cache_jobs{{result=\"reused\"}} {}",
            cache.reused - cache.shared
        );
        let _ = writeln!(
            out,
            "runix_cache_jobs{{result=\"shared\"}} {}",
            cache.shared
        );
        let _ = writeln!(
            out,
            "runix_cache_jobs{{result=\"missed\"}} {}",
            cache.missed
        );
        metric(
            &mut out,
            "runix_cache_saved_seconds",
            "gauge",
            "The time the jobs kept saved by reusing a result.",
        );
        let _ = writeln!(
            out,
            "runix_cache_saved_seconds {}",
            cache.saved_ms as f64 / 1000.0
        );
        metric(
            &mut out,
            "runix_cache_shared_entries",
            "gauge",
            "Results the server keeps to share between machines.",
        );
        let _ = writeln!(out, "runix_cache_shared_entries {}", inner.shared.len());
        metric(
            &mut out,
            "runix_registry_entries",
            "gauge",
            "What each registry holds: crates, Maven files, npm packages, images, Python files, gems, NuGet packages, generic files.",
        );
        for (registry, n) in registries(&inner) {
            let _ = writeln!(out, "runix_registry_entries{{registry=\"{registry}\"}} {n}");
        }
        let running = crate::running_by_organisation(&inner.pipelines);
        let mut organisations: std::collections::BTreeSet<&str> =
            running.keys().map(String::as_str).collect();
        organisations.extend(
            inner
                .quotas
                .iter()
                .filter(|q| q.organisation != "*")
                .map(|q| q.organisation.as_str()),
        );
        metric(
            &mut out,
            "runix_organisation_running_jobs",
            "gauge",
            "Real jobs running now, by organisation (the owner of the projects): those its quota counts.",
        );
        metric(
            &mut out,
            "runix_organisation_quota",
            "gauge",
            "The most jobs of an organisation that run at once, where it has a quota.",
        );
        for o in organisations {
            let name = label(o);
            let _ = writeln!(
                out,
                "runix_organisation_running_jobs{{organisation=\"{name}\"}} {}",
                running.get(o).copied().unwrap_or(0)
            );
            if let Some(q) = crate::quota_of(&inner.quotas, o) {
                let _ = writeln!(
                    out,
                    "runix_organisation_quota{{organisation=\"{name}\"}} {}",
                    q.jobs
                );
            }
        }
    }
    if let Ok(m) = server.metrics.lock() {
        metric(
            &mut out,
            "runix_scheduler_placements_total",
            "counter",
            "Jobs handed to an agent.",
        );
        let _ = writeln!(out, "runix_scheduler_placements_total {}", m.placements);
        metric(
            &mut out,
            "runix_queue_wait_seconds",
            "histogram",
            "How long a job waited in the queue before an agent took it.",
        );
        m.queue_wait.write(&mut out, "runix_queue_wait_seconds", "");
        metric(
            &mut out,
            "runix_artifact_uploads_total",
            "counter",
            "Files sent to the artifact store, by result.",
        );
        for (result, n) in &m.uploads {
            let _ = writeln!(
                out,
                "runix_artifact_uploads_total{{result=\"{result}\"}} {n}"
            );
        }
        metric(
            &mut out,
            "runix_traces_total",
            "counter",
            "Traces of pipelines sent to the OpenTelemetry collector, by result.",
        );
        for (result, n) in &m.traces {
            let _ = writeln!(out, "runix_traces_total{{result=\"{result}\"}} {n}");
        }
        if !server.notifier.is_empty() {
            metric(
                &mut out,
                "runix_notifications_total",
                "counter",
                "Notifications, by channel (its place in the file) and what became of them: sent, lost, or tried again.",
            );
            for (i, (channel, counts)) in server.notifier.counts().enumerate() {
                for (result, n) in [
                    ("sent", counts.sent),
                    ("lost", counts.lost),
                    ("again", counts.again),
                ] {
                    let _ = writeln!(
                        out,
                        "runix_notifications_total{{channel=\"{}\",kind=\"{}\",result=\"{result}\"}} {n}",
                        i + 1,
                        channel.kind.name()
                    );
                }
            }
            metric(
                &mut out,
                "runix_notifications_waiting",
                "gauge",
                "Notifications that wait for their channel.",
            );
            for (i, (channel, counts)) in server.notifier.counts().enumerate() {
                let _ = writeln!(
                    out,
                    "runix_notifications_waiting{{channel=\"{}\",kind=\"{}\"}} {}",
                    i + 1,
                    channel.kind.name(),
                    counts.waiting
                );
            }
        }
        let (devices, waiting, counts) = server.devices.counts();
        metric(
            &mut out,
            "runix_devices",
            "gauge",
            "Phones and computers told by their browser.",
        );
        let _ = writeln!(out, "runix_devices {devices}");
        metric(
            &mut out,
            "runix_device_messages_total",
            "counter",
            "Messages to them, and what became of them: sent, lost, or tried again.",
        );
        for (result, n) in [
            ("sent", counts.sent),
            ("lost", counts.lost),
            ("again", counts.again),
        ] {
            let _ = writeln!(
                out,
                "runix_device_messages_total{{result=\"{result}\"}} {n}"
            );
        }
        metric(
            &mut out,
            "runix_device_messages_waiting",
            "gauge",
            "Messages to them that wait for their push service.",
        );
        let _ = writeln!(out, "runix_device_messages_waiting {waiting}");
        metric(
            &mut out,
            "runix_webhook_deliveries_total",
            "counter",
            "Deliveries of the forges, by forge and the status the server answered.",
        );
        for ((forge, status), n) in &m.webhooks {
            let _ = writeln!(
                out,
                "runix_webhook_deliveries_total{{forge=\"{forge}\",status=\"{status}\"}} {n}"
            );
        }
        metric(
            &mut out,
            "runix_http_requests_total",
            "counter",
            "HTTP requests, by route, method and status.",
        );
        for ((route, method, status), n) in &m.requests {
            let _ = writeln!(
                out,
                "runix_http_requests_total{{route=\"{}\",method=\"{method}\",status=\"{status}\"}} {n}",
                label(route)
            );
        }
        metric(
            &mut out,
            "runix_http_request_duration_seconds",
            "histogram",
            "Durations of the HTTP requests, by route.",
        );
        for (route, h) in &m.durations {
            h.write(
                &mut out,
                "runix_http_request_duration_seconds",
                &format!("route=\"{}\"", label(route)),
            );
        }
    }
    storage_metrics(&mut out, server);
    out
}

/// The bucket where the artifacts and the files of the registries are also kept, and its
/// replicas (each series then says its `place`); and what is known of the copies.
fn storage_metrics(out: &mut String, server: &crate::Server) {
    let copies = server.store.copies();
    let places = copies.places();
    let replicated = places.len() > 1;
    // Alone, the bucket needs no name.
    let with = |place: &str, labels: &str| match (replicated, labels) {
        (false, "") => String::new(),
        (false, labels) => format!("{{{labels}}}"),
        (true, "") => format!("{{place=\"{place}\"}}"),
        (true, labels) => format!("{{place=\"{place}\",{labels}}}"),
    };
    if !places.is_empty() {
        metric(
            out,
            "runix_object_storage_requests_total",
            "counter",
            "Requests to the bucket of object storage, by operation and result (ok, missing, error).",
        );
        for p in &places {
            for (operation, result, n) in &p.usage.requests {
                let labels = format!("operation=\"{operation}\",result=\"{result}\"");
                let labels = with(&p.name, &labels);
                let _ = writeln!(out, "runix_object_storage_requests_total{labels} {n}");
            }
        }
        metric(
            out,
            "runix_object_storage_bytes_total",
            "counter",
            "Bytes sent to the bucket and received from it.",
        );
        for p in &places {
            for (direction, n) in [("sent", p.usage.sent), ("received", p.usage.received)] {
                let labels = with(&p.name, &format!("direction=\"{direction}\""));
                let _ = writeln!(out, "runix_object_storage_bytes_total{labels} {n}");
            }
        }
        metric(
            out,
            "runix_object_storage_up",
            "gauge",
            "Whether the bucket answered the last time it was asked something.",
        );
        for p in &places {
            let labels = with(&p.name, "");
            let up = u8::from(p.down.is_none());
            let _ = writeln!(out, "runix_object_storage_up{labels} {up}");
        }
        metric(
            out,
            "runix_object_storage_files_behind",
            "gauge",
            "Files the bucket is known to lack and is to be sent.",
        );
        for p in &places {
            let labels = with(&p.name, "");
            let _ = writeln!(
                out,
                "runix_object_storage_files_behind{labels} {}",
                p.behind
            );
        }
    }
    let [checked, repaired] = copies.tallies();
    for (name, help, counts) in [
        (
            "runix_store_copies_checked_total",
            "Copies of files read and checked against their digest, by place (folder, bucket, replica-1...).",
            checked,
        ),
        (
            "runix_store_copies_repaired_total",
            "Copies missing or damaged put back from a sound one, by place.",
            repaired,
        ),
    ] {
        if !counts.is_empty() {
            metric(out, name, "counter", help);
        }
        for (place, n) in counts {
            let _ = writeln!(out, "{name}{{place=\"{place}\"}} {n}");
        }
    }
    metric(
        out,
        "runix_store_files_lost",
        "gauge",
        "Files the server uses of which no sound copy is left.",
    );
    let lost = crate::upkeep::how_many_lost(server);
    let _ = writeln!(out, "runix_store_files_lost {lost}");
    if server.config.retention.store_check.is_none() {
        return;
    }
    let Ok(known) = server.upkeep.lock() else {
        return;
    };
    metric(
        out,
        "runix_store_check_files",
        "gauge",
        "Files the background check looked at since it last began.",
    );
    let _ = writeln!(out, "runix_store_check_files {}", known.files);
    metric(
        out,
        "runix_store_check_running",
        "gauge",
        "Whether the background check is under way.",
    );
    let _ = writeln!(
        out,
        "runix_store_check_running {}",
        u8::from(known.at.is_some())
    );
    if known.ended > 0 {
        metric(
            out,
            "runix_store_check_completed_timestamp_seconds",
            "gauge",
            "When the background check last looked at every file.",
        );
        let _ = writeln!(
            out,
            "runix_store_check_completed_timestamp_seconds {}",
            known.ended
        );
    }
}

/// The machine the server runs on and what the server itself uses: the standard
/// `process_*` metrics of Prometheus, then the memory, load and CPUs of the machine and
/// the disk of the data of the server.
fn system_metrics(
    out: &mut String,
    usage: Option<runix_runner_agent::system::Usage>,
    host: &runix_runner_agent::system::Host,
    disk: Option<runix_runner_agent::system::Disk>,
) {
    if let Some(u) = usage {
        metric(
            out,
            "process_cpu_seconds_total",
            "counter",
            "CPU time the server spent, user and system, in seconds.",
        );
        let _ = writeln!(out, "process_cpu_seconds_total {}", u.cpu_seconds);
        metric(
            out,
            "process_resident_memory_bytes",
            "gauge",
            "Memory the server holds resident, in bytes.",
        );
        let _ = writeln!(out, "process_resident_memory_bytes {}", u.resident);
        metric(
            out,
            "process_virtual_memory_bytes",
            "gauge",
            "Virtual memory of the server, in bytes.",
        );
        let _ = writeln!(out, "process_virtual_memory_bytes {}", u.virtual_memory);
        metric(
            out,
            "process_start_time_seconds",
            "gauge",
            "When the server started, in seconds since the Unix epoch.",
        );
        let _ = writeln!(out, "process_start_time_seconds {}", u.started);
        if let Some(n) = u.open_files {
            metric(
                out,
                "process_open_fds",
                "gauge",
                "Files the server holds open.",
            );
            let _ = writeln!(out, "process_open_fds {n}");
        }
        if let Some(n) = u.threads {
            metric(out, "process_threads", "gauge", "Threads of the server.");
            let _ = writeln!(out, "process_threads {n}");
        }
    }
    metric(
        out,
        "runix_system_cpus",
        "gauge",
        "Logical CPUs of the machine the server can use.",
    );
    let _ = writeln!(out, "runix_system_cpus {}", host.cpus);
    metric(
        out,
        "runix_system_memory_bytes",
        "gauge",
        "Memory of the machine of the server: all of it, and what new work can still have.",
    );
    let _ = writeln!(
        out,
        "runix_system_memory_bytes{{kind=\"total\"}} {}",
        host.memory_total
    );
    let _ = writeln!(
        out,
        "runix_system_memory_bytes{{kind=\"available\"}} {}",
        host.memory_available
    );
    if let Some(load) = host.load {
        metric(
            out,
            "runix_system_load",
            "gauge",
            "Load average of the machine of the server, over 1, 5 and 15 minutes.",
        );
        for (period, l) in ["1m", "5m", "15m"].iter().zip(load) {
            let _ = writeln!(out, "runix_system_load{{period=\"{period}\"}} {l}");
        }
    }
    if let Some(d) = disk {
        metric(
            out,
            "runix_data_disk_bytes",
            "gauge",
            "The disk the data of the server is on: its size, and what can still be written.",
        );
        let mount = label(&d.mount.to_string_lossy());
        let _ = writeln!(
            out,
            "runix_data_disk_bytes{{mount=\"{mount}\",kind=\"total\"}} {}",
            d.total
        );
        let _ = writeln!(
            out,
            "runix_data_disk_bytes{{mount=\"{mount}\",kind=\"available\"}} {}",
            d.available
        );
    }
}

/// Whether a disk still has room enough for the server to write: down below 1 % or
/// below 100 MB free, whichever is larger.
fn disk_ok(total: u64, available: u64) -> bool {
    available >= (total / 100).max(100_000_000)
}

/// A size for people: 26.1 GB, 512.0 MB.
fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e12 {
        format!("{:.1} TB", b / 1e12)
    } else if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else {
        format!("{:.1} MB", b / 1e6)
    }
}

/// The bucket where the artifacts are also kept, and each of its replicas: it exists, the
/// keys may use it (the file just written goes there too), and it takes what it lacks:
/// how many files each was `behind`.
async fn storage(server: &crate::Server, behind: &[usize]) -> Vec<Check> {
    let copies = server.store.copies().clone();
    if copies.is_empty() {
        return Vec::new();
    }
    let asked = copies.clone();
    let answers = tokio::task::spawn_blocking(move || asked.check()).await;
    let mut answers = answers.unwrap_or_default().into_iter();
    let places = copies.places().into_iter().enumerate();
    places
        .map(|(at, place)| {
            let (service, what) = match at {
                0 => ("object storage".to_owned(), "bucket"),
                n => (format!("object storage replica {n}"), "replica"),
            };
            let url = &place.url;
            let (ok, mut detail) = match (answers.next(), &place.refused) {
                (Some(Ok(())), None) => (true, format!("{what} {url} answers")),
                (Some(Ok(())), Some(why)) => {
                    (false, format!("{what} {url} does not take a file: {why}"))
                }
                (Some(Err(e)), _) => (false, format!("{what} {url}: {e}")),
                (None, _) => (false, format!("{what} {url}: not asked")),
            };
            if let Some(&behind) = behind.get(at).filter(|n| **n > 0) {
                let files = if behind == 1 { "file" } else { "files" };
                detail.push_str(&format!(", {behind} {files} behind"));
            }
            Check {
                service,
                ok,
                detail,
            }
        })
        .collect()
}

async fn checks(server: &crate::Server) -> Vec<Check> {
    let mut checks = vec![Check {
        service: "api".into(),
        ok: true,
        detail: format!("RUNIX {}", env!("CARGO_PKG_VERSION")),
    }];
    checks.push(match &server.db {
        None => Check {
            service: "database".into(),
            ok: true,
            detail: "none: the state is in memory".into(),
        },
        Some(db) => match tokio::time::timeout(Duration::from_secs(3), db.ping()).await {
            Ok(Ok(t)) => Check {
                service: "database".into(),
                ok: true,
                detail: format!("PostgreSQL answered in {:.1} ms", t.as_secs_f64() * 1000.0),
            },
            Ok(Err(e)) => Check {
                service: "database".into(),
                ok: false,
                detail: e.to_string(),
            },
            Err(_) => Check {
                service: "database".into(),
                ok: false,
                detail: "no answer in 3 s".into(),
            },
        },
    });
    // Before the file below, which the replicas are not sent yet.
    let behind: Vec<usize> = server
        .store
        .copies()
        .places()
        .iter()
        .map(|p| p.behind)
        .collect();
    // The artifact store: a small file written, then read back and checked.
    let store = server.store.clone();
    let written = tokio::task::spawn_blocking(move || {
        let probe = format!("runix health {}", std::process::id());
        let sha = runix_artifacts::sha256_of_bytes(probe.as_bytes());
        store
            .put(&sha, probe.as_bytes())
            .map_err(|e| e.to_string())?;
        store.checked(&sha).map(|_| ()).map_err(|e| e.to_string())
    })
    .await;
    checks.push(match written {
        Ok(Ok(())) => Check {
            service: "artifact store".into(),
            ok: true,
            detail: "a file written, read back and checked".into(),
        },
        Ok(Err(e)) => Check {
            service: "artifact store".into(),
            ok: false,
            detail: e,
        },
        Err(e) => Check {
            service: "artifact store".into(),
            ok: false,
            detail: e.to_string(),
        },
    });
    checks.extend(storage(server, &behind).await);
    // The disk of the data of the server: room left to write.
    let data = server.config.data.clone();
    let disk = tokio::task::spawn_blocking(move || runix_runner_agent::system::disk(&data))
        .await
        .ok()
        .flatten();
    checks.push(match disk {
        Some(d) => Check {
            service: "disk".into(),
            ok: disk_ok(d.total, d.available),
            detail: format!(
                "{} free of {} on {} ({:.0} %)",
                size(d.available),
                size(d.total),
                d.mount.display(),
                if d.total == 0 {
                    0.0
                } else {
                    d.available as f64 * 100.0 / d.total as f64
                }
            ),
        },
        None => Check {
            service: "disk".into(),
            ok: true,
            detail: "the disk of the data could not be found".into(),
        },
    });
    checks.push(match &server.vault {
        Ok(_) => Check {
            service: "secrets".into(),
            ok: true,
            detail: "the key opens".into(),
        },
        Err(e) => Check {
            service: "secrets".into(),
            ok: false,
            detail: e.clone(),
        },
    });
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    let online = inner.agents.iter().filter(|a| a.online).count();
    let taking = inner
        .agents
        .iter()
        .filter(|a| {
            a.online
                && !a.on_pause()
                && a.noncompliant.is_none()
                && a.disk_full().is_none()
                && a.profile.machine.execution != "simulated"
        })
        .count();
    let paused = inner.agents.iter().filter(|a| a.on_pause()).count();
    checks.push(Check {
        service: "agents".into(),
        ok: true,
        detail: format!(
            "{online} online of {}{}",
            inner.agents.len(),
            if paused > 0 {
                format!(", {paused} paused")
            } else {
                String::new()
            }
        ),
    });
    // The queue: the jobs ready, and whether a machine takes jobs at all.
    let (ready, oldest) = ready_jobs(&inner);
    checks.push(Check {
        service: "queue".into(),
        ok: ready == 0 || taking > 0,
        detail: match ready {
            0 => "no job waiting".into(),
            n => format!(
                "{n} job{} ready, the oldest waiting {} s{}",
                if n == 1 { "" } else { "s" },
                oldest.as_secs(),
                if taking == 0 {
                    ": no machine takes jobs"
                } else {
                    ""
                }
            ),
        },
    });
    // The scheduler: every ready job placed again, timed.
    let started = Instant::now();
    inner.explain();
    checks.push(Check {
        service: "scheduler".into(),
        ok: true,
        detail: format!(
            "the ready jobs placed in {:.1} ms",
            started.elapsed().as_secs_f64() * 1000.0
        ),
    });
    let cache = cache_count(&inner);
    checks.push(Check {
        service: "cache".into(),
        ok: true,
        detail: format!(
            "{} job(s) reused a result ({} from another machine, {} s saved), {} ran again; {} result(s) shared between machines",
            cache.reused,
            cache.shared,
            cache.saved_ms / 1000,
            cache.missed,
            inner.shared.len()
        ),
    });
    let held: Vec<String> = registries(&inner)
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(r, n)| format!("{r} {n}"))
        .collect();
    checks.push(Check {
        service: "registry".into(),
        ok: true,
        detail: if held.is_empty() {
            "empty".into()
        } else {
            format!("its files in the artifact store: {}", held.join(", "))
        },
    });
    drop(inner);
    let last = server.metrics.lock().ok().and_then(|m| m.last_webhook);
    checks.push(Check {
        service: "webhooks".into(),
        // A delivery the server could not handle.
        ok: last.is_none_or(|(_, _, status)| status < 500),
        detail: match (server.config.webhook_secret.is_some(), last) {
            (false, _) => "not enabled (no --webhook-secret)".into(),
            (true, None) => "enabled; no delivery yet".into(),
            (true, Some((at, forge, status))) => format!(
                "enabled; the last delivery, from {forge}, {} s ago: answered {status}",
                at.elapsed().as_secs()
            ),
        },
    });
    checks
}

/// `GET /api/v1/health`.
pub(crate) async fn health(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let checks = checks(&server).await;
    let ok = checks.iter().all(|c| c.ok);
    let code = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(Health {
            status: if ok { "ok" } else { "degraded" }.into(),
            checks,
        }),
    )
        .into_response()
}

/// The built-in rules of the alerts, evaluated now: what is wrong.
pub(crate) async fn evaluate(server: &crate::Server) -> Vec<Alert> {
    let mut alerts = Vec::new();
    for check in checks(server).await.into_iter().filter(|c| !c.ok) {
        // The server goes on without a replica: the bucket has every file.
        let replica = check.service.starts_with("object storage replica");
        alerts.push(Alert {
            name: format!("{}-unhealthy", check.service.replace(' ', "-")),
            severity: if replica { "warning" } else { "critical" }.into(),
            summary: format!("{}: {}", check.service, check.detail),
        });
    }
    if let Some(why) = crate::upkeep::alert(server) {
        alerts.push(Alert {
            name: "files-lost".into(),
            severity: "critical".into(),
            summary: why,
        });
    }
    if let Some((name, why)) = crate::backups::alert(server) {
        alerts.push(Alert {
            name: name.into(),
            severity: "critical".into(),
            summary: why,
        });
    }
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    let queued = inner
        .pipelines
        .iter()
        .flat_map(|p| p.jobs.iter().zip(&p.plan.jobs))
        .filter(|(j, planned)| {
            j.state == JobState::Queued && planned.execution == runix_workflow::Execution::Real
        })
        .count();
    let online_real = inner
        .agents
        .iter()
        .filter(|a| a.online && a.profile.machine.execution != "simulated")
        .count();
    if queued > 0 && online_real == 0 {
        // Said once: the queue is unhealthy for that very reason.
        alerts.retain(|a| a.name != "queue-unhealthy");
        alerts.push(Alert {
            name: "no-agent-online".into(),
            severity: "critical".into(),
            summary: format!(
                "{} and no agent is online",
                if queued == 1 {
                    "1 job waits".to_owned()
                } else {
                    format!("{queued} jobs wait")
                }
            ),
        });
    }
    let stuck: Vec<String> = inner
        .pipelines
        .iter()
        .flat_map(|p| {
            p.jobs
                .iter()
                .zip(&p.plan.jobs)
                .map(move |(j, planned)| (p.id, j, planned))
        })
        .filter(|(_, j, _)| {
            j.state == JobState::Queued
                && j.no_room_since.is_none()
                && j.waiting.as_deref().is_some_and(|w| !w.contains("busy"))
        })
        .map(|(id, _, planned)| format!("#{id} {}", planned.id))
        .collect();
    if !stuck.is_empty() && online_real > 0 {
        alerts.push(Alert {
            name: "jobs-without-machine".into(),
            severity: "warning".into(),
            summary: format!(
                "{} no online machine can run: {}",
                crate::plural(stuck.len(), "job"),
                stuck.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
            ),
        });
    }
    let finished: Vec<Outcome> = inner
        .pipelines
        .iter()
        .rev()
        .filter_map(crate::outcome)
        .take(20)
        .collect();
    // Jobs whose log held a credential (redacted when it arrived).
    let leaked: Vec<String> = inner
        .pipelines
        .iter()
        .filter(|p| p.jobs.leaked())
        .flat_map(|p| {
            p.jobs
                .iter()
                .zip(&p.plan.jobs)
                .filter(|(j, _)| j.log.leaked())
                .map(move |(_, planned)| format!("#{} {}", p.id, planned.id))
        })
        .collect();
    let in_artifacts: Vec<String> = inner
        .pipelines
        .iter()
        .flat_map(|p| {
            p.jobs.iter().flat_map(move |j| {
                j.artifacts
                    .iter()
                    .filter(|a| !a.leaks.is_empty())
                    .map(move |a| format!("#{} {}", p.id, a.name))
            })
        })
        .collect();
    if !in_artifacts.is_empty() {
        alerts.push(Alert {
            name: "secrets-in-artifacts".into(),
            severity: "warning".into(),
            summary: format!(
                "{} with a credential in (to revoke): {}",
                crate::plural(in_artifacts.len(), "artifact"),
                in_artifacts
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    if !leaked.is_empty() {
        alerts.push(Alert {
            name: "secrets-in-logs".into(),
            severity: "warning".into(),
            summary: format!(
                "{} printed a credential (redacted, but to revoke): {}",
                crate::plural(leaked.len(), "job"),
                leaked
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    // The machines of agents online whose disk is nearly full: their next jobs may fail
    // to write.
    let full: Vec<String> = inner
        .agents
        .iter()
        .filter(|a| a.online)
        .filter_map(|a| {
            let m = a.machine.as_ref()?;
            let low = m.disk_total > 0 && !disk_ok(m.disk_total, m.disk_available);
            (low || a.disk_full().is_some()).then(|| {
                format!(
                    "{} ({} free of {})",
                    a.name,
                    size(m.disk_available),
                    size(m.disk_total)
                )
            })
        })
        .collect();
    if !full.is_empty() {
        alerts.push(Alert {
            name: "agent-disk-full".into(),
            severity: "warning".into(),
            summary: format!("the disk of agents is nearly full: {}", full.join(", ")),
        });
    }
    // Those whose clock is wrong: the dates of what they do are.
    let clocks: Vec<String> = inner
        .agents
        .iter()
        .filter(|a| a.online)
        .filter_map(|a| {
            let said = runix_runner::protocol::clock_said(a.clock()?);
            Some(format!("{} ({said} that of the server)", a.name))
        })
        .collect();
    if !clocks.is_empty() {
        alerts.push(Alert {
            name: "agent-clock-wrong".into(),
            severity: "warning".into(),
            summary: format!("the clock of agents is wrong: {}", clocks.join(", ")),
        });
    }
    let failed = finished.iter().filter(|o| **o == Outcome::Failed).count();
    if finished.len() >= 4 && failed * 2 > finished.len() {
        alerts.push(Alert {
            name: "failure-rate".into(),
            severity: "warning".into(),
            summary: format!("{failed} of the last {} pipelines failed", finished.len()),
        });
    }
    let faults = inner.faults().len();
    if faults > 0 {
        alerts.push(Alert {
            name: "lab-faults".into(),
            severity: "info".into(),
            summary: format!("{faults} faults of the lab in force"),
        });
    }
    alerts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_down_below_one_percent_or_100_mb_free() {
        // A large disk: 1 % of it is the floor.
        assert!(disk_ok(1_000_000_000_000, 10_000_000_000));
        assert!(!disk_ok(1_000_000_000_000, 9_999_999_999));
        // A small disk: 100 MB is the floor.
        assert!(disk_ok(1_000_000_000, 100_000_000));
        assert!(!disk_ok(1_000_000_000, 99_999_999));
        assert!(!disk_ok(0, 0));
    }

    #[test]
    fn sizes_read_for_people() {
        assert_eq!(size(26_100_000_000), "26.1 GB");
        assert_eq!(size(512_000_000), "512.0 MB");
        assert_eq!(size(2_500_000_000_000), "2.5 TB");
    }
}
