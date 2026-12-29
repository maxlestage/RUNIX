//! `runix lab benchmark`: RUNIX under load, on one computer.
//!
//! Each benchmark runs against the real code: the scheduler itself, or a real RUNIX
//! server started in this process (with its HTTP API, its queue and its scheduler),
//! driven by real agents that register, ask for jobs and report them through the API.
//! A report says how many, how long, how fast (throughput, median, p95 and p99
//! latency), what it cost (memory and CPU of this process), what failed, how full the
//! queue got (saturation), and how it compares with the previous report of the same
//! benchmark, kept in `.runix/benchmarks/`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, Register, Source, Submit};
use serde::{Deserialize, Serialize};

use crate::Paint;

/// How big a benchmark is.
#[derive(Clone, Debug)]
pub struct Size {
    pub pipelines: usize,
    pub jobs: usize,
    pub machines: usize,
    pub workers: usize,
}

/// What a benchmark measured.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub benchmark: String,
    /// The version of RUNIX, and the commit when known.
    pub version: String,
    pub at: u64,
    /// What was counted: jobs, requests, placements.
    pub unit: String,
    pub count: u64,
    pub duration_ms: u64,
    /// Per second.
    pub throughput: f64,
    pub median_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    /// The peak resident memory of this process, in kilobytes, and its CPU time.
    pub memory_kb: Option<u64>,
    pub cpu_ms: Option<u64>,
    pub failures: u64,
    /// The most jobs waiting in the queue at once.
    pub saturation: Option<u64>,
    pub machines: usize,
}

fn percentile(sorted: &[Duration], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    u64::try_from(sorted[i].as_micros()).unwrap_or(u64::MAX)
}

/// Peak resident memory (kB) and CPU time (ms) of this process, where the system says.
fn usage() -> (Option<u64>, Option<u64>) {
    let memory = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        });
    // utime and stime, fields 14 and 15, in ticks of 1/100 s on Linux.
    let cpu = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let after = s.rsplit_once(')')?.1;
            let fields: Vec<&str> = after.split_whitespace().collect();
            let utime: u64 = fields.get(11)?.parse().ok()?;
            let stime: u64 = fields.get(12)?.parse().ok()?;
            Some((utime + stime) * 10)
        });
    (memory, cpu)
}

fn version() -> String {
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    match commit {
        Some(c) => format!("{} ({c})", env!("CARGO_PKG_VERSION")),
        None => env!("CARGO_PKG_VERSION").to_owned(),
    }
}

fn report(
    benchmark: &str,
    unit: &str,
    latencies: &mut [Duration],
    duration: Duration,
    failures: u64,
    saturation: Option<u64>,
    machines: usize,
) -> Report {
    latencies.sort_unstable();
    let count = latencies.len() as u64;
    let (memory_kb, cpu_ms) = usage();
    Report {
        benchmark: benchmark.to_owned(),
        version: version(),
        at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        unit: unit.to_owned(),
        count,
        duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        throughput: count as f64 / duration.as_secs_f64().max(1e-9),
        median_us: percentile(latencies, 0.5),
        p95_us: percentile(latencies, 0.95),
        p99_us: percentile(latencies, 0.99),
        memory_kb,
        cpu_ms,
        failures,
        saturation,
        machines,
    }
}

/// A simulated machine for the benchmarks (a Linux box, or a Mac every fourth).
fn machine(i: usize) -> runix_runner_agent::Profile {
    let mut p = runix_simulator::built_in(if i % 4 == 3 { "mac-mini" } else { "arm" })
        .expect("built-in profile");
    p.machine.name = format!("bench-{i:04}");
    p
}

/// The scheduler alone: `jobs` placements among `machines` machines.
fn scheduler(size: &Size) -> Report {
    let profiles: Vec<runix_runner_agent::Profile> = (0..size.machines).map(machine).collect();
    let slots: Vec<runix_scheduler::Slot> = profiles
        .iter()
        .enumerate()
        .map(|(i, profile)| runix_scheduler::Slot {
            profile,
            online: true,
            away: false,
            running: i % 3,
            capacity: 4,
            taken: Default::default(),
            measured: None,
        })
        .collect();
    let workflow = runix_workflow::parse(
        "jobs:\n  linux:\n    machine: { os: linux, execution: simulated }\n    steps:\n      - run: 'true'\n  ios:\n    machine: { os: macos, execution: simulated, pool: mac-ios }\n    steps:\n      - run: 'true'\n  nowhere:\n    machine: { os: windows, execution: simulated }\n    steps:\n      - run: 'true'\n",
    )
    .expect("benchmark workflow");
    let plan = runix_workflow::plan(&workflow, &Default::default());
    let needs: Vec<runix_scheduler::Need> =
        plan.jobs.iter().map(runix_scheduler::Need::of).collect();
    let mut latencies = Vec::with_capacity(size.jobs);
    let started = Instant::now();
    for i in 0..size.jobs {
        let need = &needs[i % needs.len()];
        let t = Instant::now();
        // A job no machine can run is not a failure: it is said, with why.
        let _ = runix_scheduler::place(need, &slots);
        latencies.push(t.elapsed());
    }
    report(
        "scheduler",
        "placements",
        &mut latencies,
        started.elapsed(),
        0,
        None,
        size.machines,
    )
}

/// A real server in this process, with the lab on; its address.
fn server(token: &str) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    let token = token.to_owned();
    std::thread::spawn(move || {
        let config = runix_api::Config {
            tokens: vec![token],
            offline_after: Duration::from_secs(300),
            webhook_secret: None,
            data: std::env::temp_dir().join(format!("runix-bench-{}", std::process::id())),
            lab: true,
            limits: runix_api::Limits::NONE,
            retention: runix_api::Retention::default(),
            otlp: None,
            policy: runix_api::Policy::default(),
            forge: runix_api::Forge::default(),
            notify: runix_notifications::Settings::default(),
            oidc: None,
            github: None,
            bucket: None,
        };
        let _ = runix_api::run("127.0.0.1:0", config, None, None, move |address| {
            let _ = tx.send(address);
        });
    });
    let address = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the benchmark server starts");
    format!("http://{address}")
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Registers `count` simulated machines; their clients.
fn register(
    url: &str,
    token: &str,
    count: usize,
) -> (Vec<runix_runner::Client>, Vec<Duration>, u64) {
    let mut clients = Vec::with_capacity(count);
    let mut latencies = Vec::with_capacity(count);
    let mut failures = 0;
    for i in 0..count {
        let mut client = runix_runner::Client::new(url);
        let t = Instant::now();
        let done = client.register(&Register {
            projects: Vec::new(),
            token: token.to_owned(),
            name: format!("bench-{i:04}"),
            capacity: 4,
            organisations: Vec::new(),
            profile: machine(i),
            secret: None,
        });
        latencies.push(t.elapsed());
        match done {
            Ok(_) => clients.push(client),
            Err(_) => failures += 1,
        }
    }
    (clients, latencies, failures)
}

/// Machines: `machines` simulated machines register, then each sends a heartbeat.
fn machines(size: &Size) -> Report {
    let token = "benchmark-token-0123456789";
    let url = server(token);
    let started = Instant::now();
    let (clients, mut latencies, mut failures) = register(&url, token, size.machines);
    for client in &clients {
        let t = Instant::now();
        if client.heartbeat(Vec::new(), None).is_err() {
            failures += 1;
        }
        latencies.push(t.elapsed());
    }
    report(
        "machine",
        "requests",
        &mut latencies,
        started.elapsed(),
        failures,
        None,
        size.machines,
    )
}

/// The API: `jobs` reads of a pipeline and of the agents, by `workers` at once.
fn api(size: &Size) -> Report {
    let token = "benchmark-token-0123456789";
    let url = server(token);
    let auth = format!("Bearer {token}");
    let submitted = http()
        .post(format!("{url}{}", protocol::PIPELINES))
        .header("Authorization", &auth)
        .send_json(Submit {
            workflow: "jobs:\n  a:\n    machine: { os: linux, execution: simulated }\n    steps:\n      - run: 'true'\n".into(),
            source: Source {
                repository: "benchmark".into(),
                revision: "0".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        });
    let mut failures = u64::from(submitted.is_err());
    let next = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let all = Arc::new(Mutex::new(Vec::with_capacity(size.jobs)));
    let started = Instant::now();
    let workers: Vec<_> = (0..size.workers.max(1))
        .map(|_| {
            let (next, failed, all, url, auth) = (
                next.clone(),
                failed.clone(),
                all.clone(),
                url.clone(),
                auth.clone(),
            );
            let total = size.jobs;
            std::thread::spawn(move || {
                let agent = http();
                let mut mine = Vec::new();
                while next.fetch_add(1, Ordering::Relaxed) < total {
                    let t = Instant::now();
                    let ok = agent
                        .get(format!("{url}{}", protocol::pipeline(1)))
                        .header("Authorization", &auth)
                        .call()
                        .is_ok_and(|r| r.status() == 200);
                    mine.push(t.elapsed());
                    if !ok {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
                all.lock().expect("latencies").extend(mine);
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
    let duration = started.elapsed();
    failures += failed.load(Ordering::Relaxed);
    let mut latencies = std::mem::take(&mut *all.lock().expect("latencies"));
    report(
        "api",
        "requests",
        &mut latencies,
        duration,
        failures,
        None,
        0,
    )
}

/// Pipelines through the queue and the scheduler: `pipelines` pipelines of `jobs`
/// jobs each in all, taken and reported by `machines` simulated machines through the
/// API. The latency is that of a job given to a machine.
fn pipeline(size: &Size, name: &str) -> Report {
    let token = "benchmark-token-0123456789";
    let url = server(token);
    let auth = format!("Bearer {token}");
    let (clients, _, mut failures) = register(&url, token, size.machines);
    let per_pipeline = (size.jobs / size.pipelines.max(1)).max(1);
    let mut workflow = String::from("jobs:\n");
    for j in 0..per_pipeline {
        workflow.push_str(&format!(
            "  job-{j}:\n    machine: {{ os: linux, execution: simulated }}\n    steps:\n      - run: 'true'\n"
        ));
    }
    let total = (per_pipeline * size.pipelines.max(1)) as u64;
    let started = Instant::now();
    for _ in 0..size.pipelines.max(1) {
        let ok = http()
            .post(format!("{url}{}", protocol::PIPELINES))
            .header("Authorization", &auth)
            .send_json(Submit {
                workflow: workflow.clone(),
                source: Source {
                    repository: "benchmark".into(),
                    revision: "0".into(),
                },
                branch: None,
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .is_ok_and(|r| r.status() == 200);
        if !ok {
            failures += 1;
        }
    }
    // The machines, shared among the workers: each asks for a job and reports it.
    let done = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let peak = Arc::new(AtomicU64::new(0));
    let all = Arc::new(Mutex::new(Vec::with_capacity(total as usize)));
    let clients = Arc::new(clients);
    let workers = size.workers.max(1).min(clients.len().max(1));
    let handles: Vec<_> = (0..workers)
        .map(|w| {
            let (done, failed, peak, all, clients) = (
                done.clone(),
                failed.clone(),
                peak.clone(),
                all.clone(),
                clients.clone(),
            );
            std::thread::spawn(move || {
                let mut mine = Vec::new();
                let mut idle_rounds = 0;
                while done.load(Ordering::Relaxed) < total && idle_rounds < 200 {
                    let mut took = false;
                    for client in clients.iter().skip(w).step_by(workers) {
                        let t = Instant::now();
                        match client.next() {
                            Ok(Some(assignment)) => {
                                mine.push(t.elapsed());
                                took = true;
                                let finished = runix_executor::JobResult {
                                    id: assignment.job.id.clone(),
                                    status: runix_executor::Status::Simulated,
                                    attempts: 1,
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
                                if client.finish(assignment.task, finished).is_err() {
                                    failed.fetch_add(1, Ordering::Relaxed);
                                }
                                let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                                peak.fetch_max(total.saturating_sub(d), Ordering::Relaxed);
                            }
                            Ok(None) => {}
                            Err(_) => {
                                failed.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        if done.load(Ordering::Relaxed) >= total {
                            break;
                        }
                    }
                    idle_rounds = if took { 0 } else { idle_rounds + 1 };
                }
                all.lock().expect("latencies").extend(mine);
            })
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
    let duration = started.elapsed();
    failures += failed.load(Ordering::Relaxed) + total.saturating_sub(done.load(Ordering::Relaxed));
    let mut latencies = std::mem::take(&mut *all.lock().expect("latencies"));
    let saturation =
        Some(
            peak.load(Ordering::Relaxed)
                .max(if latencies.is_empty() { total } else { 0 }),
        );
    report(
        name,
        "jobs",
        &mut latencies,
        duration,
        failures,
        saturation,
        size.machines,
    )
}

/// The history of a benchmark in this project.
fn history_file(name: &str) -> PathBuf {
    crate::project()
        .join(".runix/benchmarks")
        .join(format!("{name}.json"))
}

fn print(r: &Report, previous: Option<&Report>, paint: &Paint) {
    let ms = |us: u64| format!("{:.2} ms", us as f64 / 1000.0);
    println!(
        "{} benchmark {} · RUNIX {}",
        paint.ok("●"),
        r.benchmark,
        r.version
    );
    println!("  {}: {}", r.unit, r.count);
    if r.machines > 0 {
        println!("  machines: {}", r.machines);
    }
    println!("  duration: {:.2} s", r.duration_ms as f64 / 1000.0);
    println!("  throughput: {:.0} {}/s", r.throughput, r.unit);
    println!(
        "  latency: median {} · p95 {} · p99 {}",
        ms(r.median_us),
        ms(r.p95_us),
        ms(r.p99_us)
    );
    match (r.memory_kb, r.cpu_ms) {
        (Some(m), Some(c)) => println!(
            "  memory: {:.1} MB peak · CPU: {:.2} s (this process)",
            m as f64 / 1024.0,
            c as f64 / 1000.0
        ),
        _ => println!("  memory and CPU: not measured on this system"),
    }
    println!(
        "  failures: {}",
        if r.failures == 0 {
            paint.ok("0")
        } else {
            paint.err(&r.failures.to_string())
        }
    );
    if let Some(s) = r.saturation {
        println!("  saturation: {s} jobs waiting at most");
    }
    match previous {
        Some(p) => {
            let change = |now: f64, before: f64| {
                if before == 0.0 {
                    "n/a".to_owned()
                } else {
                    format!("{:+.1}%", (now - before) / before * 100.0)
                }
            };
            println!(
                "  compared with {} : throughput {} · p95 {}",
                p.version,
                change(r.throughput, p.throughput),
                change(r.p95_us as f64, p.p95_us as f64)
            );
        }
        None => println!("  {}", paint.dim("first report of this benchmark here")),
    }
}

/// `runix lab benchmark NAME`.
pub fn run(name: &str, size: &Size, json: bool, paint: &Paint) -> std::process::ExitCode {
    let report = match name {
        "scheduler" => scheduler(size),
        "queue" => pipeline(
            &Size {
                pipelines: 1,
                ..size.clone()
            },
            "queue",
        ),
        "pipeline" => pipeline(size, "pipeline"),
        "api" => api(size),
        "machine" => machines(size),
        _ => {
            eprintln!(
                "{} benchmarks: scheduler, queue, pipeline, api, machine",
                paint.err("✗")
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    let file = history_file(name);
    let mut history: Vec<Report> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let previous = history.last().cloned();
    history.push(report.clone());
    if let Some(dir) = file.parent()
        && std::fs::create_dir_all(dir).is_ok()
    {
        let _ = std::fs::write(
            &file,
            serde_json::to_string_pretty(&history).unwrap_or_default(),
        );
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        print(&report, previous.as_ref(), paint);
    }
    if report.failures == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
