//! The scenarios of RUNIX LAB: what goes wrong in a CI infrastructure, played on the lab that
//! runs here, with real pipelines, and what RUNIX must do of it checked. Each starts from a
//! lab in order, and leaves it so.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use runix_executor::{Outcome, Status};
use runix_runner::protocol::{
    self, AgentView, FaultKind, FaultRequest, JobState, JobView, PipelineView,
};
use serde::Serialize;

use crate::remote::Calls;
use crate::{Paint, plural};

/// A scenario.
struct Scenario {
    name: &'static str,
    what: &'static str,
    play: fn(&Stage) -> Played,
}

/// Why it did not go as it must, or could not be played.
enum Not {
    /// The lab lacks what it takes.
    Possible(String),
    Right(String),
}

type Played = Result<(), Not>;

impl From<String> for Not {
    fn from(why: String) -> Not {
        Not::Right(why)
    }
}

const ALL: [Scenario; 13] = [
    Scenario {
        name: "hybrid",
        what: "a job really runs, the next on a simulated Mac: the pipeline is hybrid",
        play: hybrid,
    },
    Scenario {
        name: "machine-lost",
        what: "a machine loses its power in the middle of a job: the job runs again",
        play: machine_lost,
    },
    Scenario {
        name: "quarantine",
        what: "a machine is taken out in the middle of a job: another one takes it",
        play: quarantine,
    },
    Scenario {
        name: "partition",
        what: "half of the machines are cut off: the others do the work, then they come back",
        play: partition,
    },
    Scenario {
        name: "bad-network",
        what: "one request in five is lost, and each answer is 200 ms late: nothing else shows",
        play: bad_network,
    },
    Scenario {
        name: "api-outage",
        what: "the server only answers errors for 5 s: the jobs that run lose nothing",
        play: api_outage,
    },
    Scenario {
        name: "storage-outage",
        what: "no artifact is taken nor given for 5 s: they are sent again",
        play: storage_outage,
    },
    Scenario {
        name: "mac-missing",
        what: "every Mac is unhealthy: their job waits, says why, and runs once one is back",
        play: mac_missing,
    },
    Scenario {
        name: "bad-jobs",
        what: "jobs that fail, last too long, take all the memory, fill the disk: each is told",
        play: bad_jobs,
    },
    Scenario {
        name: "cancelled",
        what: "a pipeline is cancelled as it runs: its machine is free at once",
        play: cancelled,
    },
    Scenario {
        name: "saturation",
        what: "40 pipelines at once: each runs, in turn, and none is forgotten",
        play: saturation,
    },
    Scenario {
        name: "server-lost",
        what: "the server is killed as a job runs: neither the pipeline nor the job is lost",
        play: server_lost,
    },
    Scenario {
        name: "database-outage",
        what: "the database is out of reach for 5 s: what happened meanwhile is kept",
        play: database_outage,
    },
];

/// The lab a scenario is played on.
pub struct Stage<'a> {
    pub calls: Calls,
    /// The project its pipelines run: a repository of the lab.
    pub project: PathBuf,
    /// Whether its server keeps its state in a database.
    pub kept: bool,
    /// Makes the server, or a machine, end as when its power is cut.
    pub crash: &'a dyn Fn(&str) -> Result<(), String>,
    /// Tells each thing that is done.
    pub said: bool,
    pub paint: &'a Paint,
}

/// `runix lab scenario list`.
pub fn list(json: bool) {
    if json {
        let all = ALL.map(|s| serde_json::json!({ "name": s.name, "what": s.what }));
        println!("{:#}", serde_json::Value::from(all.to_vec()));
        return;
    }
    let wide = ALL.iter().map(|s| s.name.len()).max().unwrap_or(0);
    for s in &ALL {
        println!("{:<wide$}  {}", s.name, s.what);
    }
}

/// How a scenario went.
#[derive(Serialize)]
struct Told {
    scenario: &'static str,
    /// `passed`, `failed` or `skipped`.
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    seconds: f64,
}

/// `runix lab scenario run`: whether each went as it must.
pub fn run(stage: &Stage, names: &[String], json: bool) -> Result<bool, String> {
    let wanted: Vec<&Scenario> = if names.iter().any(|n| n == "all") {
        ALL.iter().collect()
    } else {
        names
            .iter()
            .map(|n| {
                ALL.iter()
                    .find(|s| s.name == n)
                    .ok_or_else(|| format!("no scenario {n}: runix lab scenario list"))
            })
            .collect::<Result<_, _>>()?
    };
    stage.make_project()?;
    let paint = stage.paint;
    let mut told = Vec::new();
    for scenario in wanted {
        if !json {
            println!(
                "{} {}: {}",
                paint.wrap("36", "▶"),
                scenario.name,
                scenario.what
            );
        }
        let begun = Instant::now();
        stage.clear()?;
        let went = (scenario.play)(stage);
        stage.clear()?;
        let seconds = begun.elapsed().as_secs_f64();
        let (mark, outcome, why) = match went {
            Ok(()) => (paint.ok("✓"), "passed", None),
            Err(Not::Possible(why)) => (paint.wrap("33", "○"), "skipped", Some(why)),
            Err(Not::Right(why)) => (paint.err("✗"), "failed", Some(why)),
        };
        if !json {
            println!(
                "{mark} {} {outcome} in {seconds:.1} s{}",
                scenario.name,
                why.as_ref().map_or(String::new(), |w| format!(": {w}"))
            );
        }
        told.push(Told {
            scenario: scenario.name,
            outcome,
            why,
            seconds,
        });
    }
    let count = |outcome: &str| told.iter().filter(|t| t.outcome == outcome).count();
    let failed = count("failed");
    if json {
        let text = serde_json::to_string_pretty(&told).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        println!(
            "{}: {} passed, {failed} failed, {} skipped",
            plural(told.len(), "scenario"),
            count("passed"),
            count("skipped")
        );
    }
    Ok(failed == 0)
}

/// How long a pipeline of a scenario has to end.
const ENDS: Duration = Duration::from_secs(180);

impl Stage<'_> {
    fn say(&self, text: &str) {
        if self.said {
            println!("  {}", self.paint.dim(text));
        }
    }

    /// A repository with a commit, made once.
    fn make_project(&self) -> Result<(), String> {
        if self.project.join(".git").exists() {
            return Ok(());
        }
        let failed = |e: std::io::Error| format!("{}: {e}", self.project.display());
        std::fs::create_dir_all(&self.project).map_err(failed)?;
        std::fs::write(
            self.project.join("README.md"),
            "The project of the scenarios of RUNIX LAB.\n",
        )
        .map_err(failed)?;
        self.git(&["init", "--quiet"])?;
        self.git(&["add", "README.md"])?;
        self.git(&["commit", "--quiet", "--no-gpg-sign", "-m", "The project"])?;
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=RUNIX LAB",
                "-c",
                "user.email=lab@localhost",
            ])
            .args(args)
            .current_dir(&self.project)
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        } else {
            Err(format!(
                "git {}: {}",
                args[0],
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    /// Asked until the server answers: it may be what the scenario breaks.
    fn ask<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let begun = Instant::now();
        loop {
            let answer = self
                .calls
                .get(path)
                .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
            match answer {
                Err(why) if begun.elapsed() > Duration::from_secs(60) => return Err(why),
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
                Ok(answer) => return Ok(answer),
            }
        }
    }

    fn agents(&self) -> Result<Vec<AgentView>, String> {
        self.ask(protocol::AGENTS)
    }

    /// The machines that are really there.
    fn real(&self) -> Result<Vec<AgentView>, String> {
        let mut all = self.agents()?;
        all.retain(|a| a.online && a.execution != "simulated");
        Ok(all)
    }

    /// Those there at least, or the scenario is not for this lab.
    fn needs(&self, real: usize) -> Result<Vec<AgentView>, Not> {
        let begun = Instant::now();
        loop {
            let all = self.real()?;
            if all.len() >= real {
                return Ok(all);
            }
            // One that starts again after its job (`--docker`) is there soon.
            if begun.elapsed() > Duration::from_secs(5) {
                return Err(Not::Possible(format!(
                    "it takes {} that really run",
                    plural(real, "machine")
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn needs_macs(&self) -> Result<Vec<AgentView>, Not> {
        let mut all = self.agents()?;
        all.retain(|a| a.online && a.execution == "simulated" && a.platform == "macos");
        if all.is_empty() {
            return Err(Not::Possible("it takes a simulated Mac".into()));
        }
        Ok(all)
    }

    fn needs_database(&self) -> Played {
        if self.kept {
            return Ok(());
        }
        Err(Not::Possible(
            "the state of this lab is in memory: runix lab start --database".into(),
        ))
    }

    fn submit(&self, workflow: &str) -> Result<u64, String> {
        let submit = protocol::Submit {
            workflow: workflow.to_owned(),
            source: protocol::Source {
                repository: self.project.to_string_lossy().into_owned(),
                revision: self.git(&["rev-parse", "HEAD"])?,
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        };
        let answer = self.calls.post(protocol::PIPELINES, &submit)?;
        serde_json::from_str::<protocol::Submitted>(&answer)
            .map(|s| s.pipeline)
            .map_err(|e| e.to_string())
    }

    fn view(&self, id: u64) -> Result<PipelineView, String> {
        self.ask(&protocol::brief(id))
    }

    /// The pipeline, once `is` says so.
    fn until(
        &self,
        id: u64,
        what: &str,
        is: impl Fn(&PipelineView) -> bool,
    ) -> Result<PipelineView, String> {
        let begun = Instant::now();
        loop {
            let view = self.view(id)?;
            if is(&view) {
                return Ok(view);
            }
            if view.outcome.is_some() || begun.elapsed() > ENDS {
                return Err(format!(
                    "pipeline #{id}, {what}: {}",
                    match view.outcome {
                        Some(o) => format!("it ended before ({o:?}; {})", jobs(&view)),
                        None => format!("not within {} s ({})", ENDS.as_secs(), jobs(&view)),
                    }
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The pipeline once it ended, as it must.
    fn ends(&self, id: u64, outcome: Outcome) -> Result<PipelineView, String> {
        let view = self.until(id, "its end", |v| v.outcome.is_some())?;
        if view.outcome == Some(outcome) {
            return Ok(view);
        }
        Err(format!(
            "pipeline #{id} is {:?}, not {outcome:?} ({})",
            view.outcome,
            jobs(&view)
        ))
    }

    /// The machine that runs a job, once one does.
    fn runs(&self, id: u64, job: &str) -> Result<String, String> {
        let is = |v: &PipelineView| {
            v.jobs
                .iter()
                .any(|j| j.id == job && j.state == JobState::Running && j.agent.is_some())
        };
        let view = self.until(id, &format!("{job} running"), is)?;
        // It has to have begun: what is broken is a job, not a promise of one.
        std::thread::sleep(Duration::from_millis(700));
        Ok(find(&view, job)?.agent.clone().unwrap_or_default())
    }

    fn fault(&self, kind: FaultKind, target: Option<&str>, seconds: Option<u64>) -> Played {
        self.say(&format!(
            "fault: {kind:?}{}{}",
            target.map(|t| format!(" {t}")).unwrap_or_default(),
            seconds.map(|s| format!(" for {s} s")).unwrap_or_default()
        ));
        let request = FaultRequest {
            kind,
            target: target.map(str::to_owned),
            ms: (kind == FaultKind::NetworkLatency).then_some(200),
            code: (kind == FaultKind::JobFail).then_some(42),
            percent: (kind == FaultKind::NetworkLoss).then_some(20),
            duration: seconds.map(|s| format!("{s}s")),
        };
        self.calls.post(protocol::FAULTS, &request)?;
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        self.calls.delete(protocol::FAULTS).map(|_| ())
    }

    fn crash(&self, of: &str) -> Result<(), String> {
        self.say(&format!("{of} loses its power"));
        (self.crash)(of)
    }

    /// No job of the pipeline ran twice. One whose machine never received it (the answer
    /// that gave it was lost) had not run.
    fn ran_once(&self, view: &PipelineView) -> Played {
        for (index, job) in view.jobs.iter().enumerate() {
            let task = protocol::Task {
                pipeline: view.id,
                job: index,
            };
            if job.attempts > 1 {
                let log = self.calls.get(&protocol::log(task))?;
                let unheard = log.lines().filter(|l| {
                    l.contains(" never received it: ") || l.contains(" never started it: ")
                });
                let ran = job.attempts as usize - unheard.count().min(job.attempts as usize - 1);
                check(ran == 1, || format!("{} ran {ran} times", job.id))?;
            }
        }
        Ok(())
    }

    /// Every machine heard again.
    fn whole(&self, machines: usize) -> Result<(), String> {
        let begun = Instant::now();
        loop {
            let online = self.agents()?.iter().filter(|a| a.online).count();
            if online >= machines {
                return Ok(());
            }
            if begun.elapsed() > ENDS {
                return Err(format!("{online} machines came back of {machines}"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn find<'a>(view: &'a PipelineView, job: &str) -> Result<&'a JobView, String> {
    view.jobs
        .iter()
        .find(|j| j.id == job)
        .ok_or_else(|| format!("pipeline #{} has no job {job}", view.id))
}

/// Its jobs, in a line.
fn jobs(view: &PipelineView) -> String {
    let each: Vec<String> = view
        .jobs
        .iter()
        .map(|j| {
            let waits = j.waiting.as_ref().map(|w| format!(", {w}"));
            format!("{} {:?}{}", j.id, j.state, waits.unwrap_or_default())
        })
        .collect();
    each.join("; ")
}

/// Checked, or why not.
fn check(is: bool, why: impl FnOnce() -> String) -> Played {
    if is { Ok(()) } else { Err(Not::Right(why())) }
}

/// A job that lasts, keeps a file, and that another machine may take again.
fn build(os: &str, seconds: u32) -> String {
    format!(
        "  build:\n    machine: {{ os: {os} }}\n    retry: {{ max: 3, on: [runner_lost] }}\n    steps:\n      - run: mkdir out\n      - run: echo built > out/app\n      - run: sleep {seconds}\n      - artifact: {{ upload: out, name: app }}\n"
    )
}

/// A job that takes what `build` kept.
fn test(os: &str) -> String {
    format!(
        "  test:\n    needs: [build]\n    machine: {{ os: {os} }}\n    retry: {{ max: 3, on: [runner_lost] }}\n    steps:\n      - artifact: {{ download: app, to: built }}\n      - run: cat built/app\n"
    )
}

const IOS: &str = "  ios:\n    machine: { os: macos, execution: simulated }\n    steps:\n      - run: xcodebuild build -scheme App\n";

fn workflow(name: &str, jobs: &[&str]) -> String {
    format!("name: {name}\njobs:\n{}", jobs.concat())
}

fn hybrid(on: &Stage) -> Played {
    let os = on.needs(1)?[0].platform.clone();
    on.needs_macs()?;
    let id = on.submit(&workflow("hybrid", &[&build(&os, 0), &test(&os), IOS]))?;
    let view = on.ends(id, Outcome::Hybrid)?;
    let passed = |job: &str| find(&view, job).map(|j| j.state == JobState::Done(Status::Passed));
    check(passed("build")? && passed("test")?, || jobs(&view))?;
    check(
        find(&view, "ios")?.state == JobState::Done(Status::Simulated),
        || jobs(&view),
    )
}

fn machine_lost(on: &Stage) -> Played {
    let machines = on.needs(1)?;
    let os = &machines[0].platform;
    let online = on.agents()?.iter().filter(|a| a.online).count();
    let id = on.submit(&workflow("machine-lost", &[&build(os, 4), &test(os)]))?;
    let name = on.runs(id, "build")?;
    on.crash(&name)?;
    let view = on.ends(id, Outcome::Passed)?;
    let tries = find(&view, "build")?.attempts;
    check(tries == 2, || {
        format!("build was tried {tries} times, not 2")
    })?;
    Ok(on.whole(online)?)
}

fn quarantine(on: &Stage) -> Played {
    let os = on.needs(2)?[0].platform.clone();
    let id = on.submit(&workflow("quarantine", &[&build(&os, 4)]))?;
    let name = on.runs(id, "build")?;
    on.fault(FaultKind::MachineQuarantine, Some(&name), None)?;
    let view = on.ends(id, Outcome::Passed)?;
    let then = find(&view, "build")?.agent.clone().unwrap_or_default();
    on.say(&format!("{then} took the job of {name}"));
    check(then != name, || format!("{name} ran it all the same"))
}

fn partition(on: &Stage) -> Played {
    let machines = on.needs(2)?;
    let os = &machines[0].platform;
    let online = on.agents()?.iter().filter(|a| a.online).count();
    let (far, near) = machines.split_at(machines.len() / 2);
    for machine in far {
        on.fault(FaultKind::MachineOffline, Some(&machine.name), None)?;
    }
    let ids: Vec<u64> = near
        .iter()
        .map(|_| on.submit(&workflow("partition", &[&build(os, 1)])))
        .collect::<Result<_, _>>()?;
    for id in ids {
        let view = on.ends(id, Outcome::Passed)?;
        let by = find(&view, "build")?.agent.clone().unwrap_or_default();
        check(near.iter().any(|a| a.name == by), || {
            format!("{by}, that is cut off, ran #{id}")
        })?;
    }
    on.clear()?;
    Ok(on.whole(online)?)
}

fn bad_network(on: &Stage) -> Played {
    let os = on.needs(1)?[0].platform.clone();
    let steps = workflow("bad-network", &[&build(&os, 2), &test(&os)]);
    let ids = [on.submit(&steps)?, on.submit(&steps)?];
    on.fault(FaultKind::NetworkLoss, None, None)?;
    on.fault(FaultKind::NetworkLatency, None, None)?;
    for id in ids {
        let view = on.ends(id, Outcome::Passed)?;
        on.ran_once(&view)?;
    }
    Ok(())
}

fn api_outage(on: &Stage) -> Played {
    outage(on, "api-outage", FaultKind::ApiFailure)
}

fn storage_outage(on: &Stage) -> Played {
    outage(on, "storage-outage", FaultKind::StorageUnavailable)
}

fn database_outage(on: &Stage) -> Played {
    on.needs_database()?;
    outage(on, "database-outage", FaultKind::DatabaseUnavailable)
}

/// The jobs end while what they need of the server is away, for 5 s: once each, and passed.
fn outage(on: &Stage, name: &str, kind: FaultKind) -> Played {
    let os = on.needs(1)?[0].platform.clone();
    let id = on.submit(&workflow(name, &[&build(&os, 2), &test(&os)]))?;
    on.runs(id, "build")?;
    on.fault(kind, None, Some(5))?;
    let view = on.ends(id, Outcome::Passed)?;
    on.ran_once(&view)
}

fn mac_missing(on: &Stage) -> Played {
    for mac in on.needs_macs()? {
        on.fault(FaultKind::MachineUnhealthy, Some(&mac.name), None)?;
    }
    let id = on.submit(&workflow("mac-missing", &[IOS]))?;
    let waits = |v: &PipelineView| v.jobs[0].waiting.is_some();
    let view = on.until(id, "why it waits", waits)?;
    on.say(&format!(
        "ios waits: {}",
        view.jobs[0].waiting.clone().unwrap_or_default()
    ));
    std::thread::sleep(Duration::from_secs(1));
    let state = &on.view(id)?.jobs[0].state;
    check(*state == JobState::Queued, || format!("ios is {state:?}"))?;
    on.clear()?;
    on.ends(id, Outcome::Hybrid)?;
    Ok(())
}

fn bad_jobs(on: &Stage) -> Played {
    let os = on.needs(1)?[0].platform.clone();
    type Is = fn(&Status) -> bool;
    let cases: [(&str, FaultKind, Is); 5] = [
        ("fails", FaultKind::JobFail, |s| {
            matches!(s, Status::Failed { code: Some(42), .. })
        }),
        ("lasts", FaultKind::JobTimeout, |s| {
            matches!(s, Status::TimedOut { .. })
        }),
        ("swells", FaultKind::JobOutOfMemory, |s| {
            matches!(s, Status::Failed { .. })
        }),
        ("fills", FaultKind::JobDiskFull, |s| {
            matches!(s, Status::Failed { .. })
        }),
        ("dares", FaultKind::JobPermissionDenied, |s| {
            matches!(s, Status::Failed { .. })
        }),
    ];
    let job = |name: &str| {
        format!("  {name}:\n    machine: {{ os: {os} }}\n    steps:\n      - run: echo done\n")
    };
    let mut steps: Vec<String> = cases.iter().map(|(name, ..)| job(name)).collect();
    steps.push(job("good"));
    for (name, kind, _) in &cases {
        on.fault(*kind, Some(name), None)?;
    }
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    let id = on.submit(&workflow("bad-jobs", &steps))?;
    let view = on.ends(id, Outcome::Failed)?;
    for (name, _, is) in &cases {
        let state = &find(&view, name)?.state;
        check(matches!(state, JobState::Done(s) if is(s)), || {
            format!("{name} is {state:?}")
        })?;
    }
    check(
        find(&view, "good")?.state == JobState::Done(Status::Passed),
        || jobs(&view),
    )
}

fn cancelled(on: &Stage) -> Played {
    let os = on.needs(1)?[0].platform.clone();
    let id = on.submit(&workflow("cancelled", &[&build(&os, 60)]))?;
    let name = on.runs(id, "build")?;
    on.calls.post(
        &format!("{}/cancel", protocol::pipeline(id)),
        &serde_json::json!({}),
    )?;
    on.ends(id, Outcome::Cancelled)?;
    let begun = Instant::now();
    while on.agents()?.iter().any(|a| a.name == name && a.running > 0) {
        check(begun.elapsed() < Duration::from_secs(30), || {
            format!("{name} still runs it")
        })?;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn saturation(on: &Stage) -> Played {
    let machines = on.needs(1)?;
    let os = &machines[0].platform;
    let quick =
        format!("  quick:\n    machine: {{ os: {os} }}\n    steps:\n      - run: echo done\n");
    let steps = workflow("saturation", &[&quick]);
    let ids: Vec<u64> = (0..40)
        .map(|_| on.submit(&steps))
        .collect::<Result<_, _>>()?;
    let begun = Instant::now();
    let mut waited = Vec::new();
    for id in ids {
        let view = on.ends(id, Outcome::Passed)?;
        let job = &view.jobs[0];
        waited.extend(
            job.ready_at
                .zip(job.started_at)
                .map(|(ready, started)| started.saturating_sub(ready)),
        );
    }
    let longest = waited.iter().max().copied().unwrap_or_default();
    on.say(&format!(
        "40 pipelines on {} in {:.1} s; the last waited {:.1} s",
        plural(machines.len(), "machine"),
        begun.elapsed().as_secs_f64(),
        longest as f64 / 1000.0
    ));
    Ok(())
}

fn server_lost(on: &Stage) -> Played {
    on.needs_database()?;
    let os = on.needs(1)?[0].platform.clone();
    let id = on.submit(&workflow("server-lost", &[&build(&os, 4), &test(&os)]))?;
    on.runs(id, "build")?;
    on.crash("server")?;
    let view = on.ends(id, Outcome::Passed)?;
    on.ran_once(&view)
}
