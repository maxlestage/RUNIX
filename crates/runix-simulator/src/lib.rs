//! RUNIX LAB: the machine simulator.
//!
//! A simulated agent registers like a real one, with the profile of a machine that is
//! not there (written as in the specification, or one of the built-in profiles: Mac
//! Mini, Mac Pro, ARM…). It is marked `simulated`: the server only hands it the jobs
//! marked `execution: simulated`, never a real one. It plays their steps with
//! deterministic durations, writes logs where every line says it is simulated, and can
//! simulate failures and exit codes, reproducibly (a seed). A simulated result is never
//! presented as a real one.

pub mod apple;
pub mod mac;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_executor::{JobResult, Status, Stream};
use runix_runner::protocol::{Assignment, FAULT_STEP, Line};
use runix_runner_agent::{Capability, Machine, Profile};
use runix_workflow::Action;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// What every line of a simulated job starts with.
pub const MARK: &str = "[simulated]";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    machine: Spec,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    name: String,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    os: Os,
    architecture: String,
    #[serde(default)]
    resources: Option<Resources>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Os {
    name: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resources {
    #[serde(default)]
    cpu: Option<u32>,
    #[serde(default)]
    memory: Option<String>,
    #[serde(default)]
    disk: Option<String>,
}

fn bytes(size: &Option<String>) -> u64 {
    size.as_deref()
        .and_then(|s| runix_workflow::units::parse_size(s).ok())
        .unwrap_or(0)
}

/// What a capability of a profile stands for, among the names the agents detect.
fn capability_names(name: &str) -> Vec<&str> {
    match name {
        "ios" => vec!["ios_build", "ios_simulator"],
        "macos" => vec!["xcode"],
        other => vec![other],
    }
}

/// A machine profile, as written in the specification (`machine: { name, type, os,
/// architecture, resources, capabilities, labels }`).
pub fn parse_profile(text: &str) -> Result<Profile, String> {
    // A number between quotes is that number.
    let options = serde_saphyr::options! { coerce_quoted_scalars: true };
    let file: File =
        serde_saphyr::from_str_with_options(text, options).map_err(|e| e.to_string())?;
    let spec = file.machine;
    if let Some(kind) = &spec.kind
        && kind != "simulated"
    {
        return Err(format!(
            "type `{kind}`: the simulator only stands for simulated machines"
        ));
    }
    let platform = match spec.os.name.to_lowercase().as_str() {
        "macos" | "mac" | "darwin" => "macos".to_owned(),
        "linux" => "linux".to_owned(),
        "windows" => "windows".to_owned(),
        other => return Err(format!("unknown system `{other}`")),
    };
    let mut names: Vec<String> = Vec::new();
    for c in spec.capabilities.iter().chain(&spec.labels) {
        for n in capability_names(c) {
            if !names.iter().any(|x| x == n) {
                names.push(n.to_owned());
            }
        }
    }
    let capabilities: Vec<Capability> = names
        .iter()
        .map(|n| Capability {
            name: n.clone(),
            available: true,
            detail: "simulated".into(),
        })
        .collect();
    let has = |n: &str| names.iter().any(|x| x == n);
    let pools = runix_runner_agent::pools(&platform, has);
    let simulators = if platform == "macos" {
        mac::devices(has)
    } else {
        Vec::new()
    };
    let resources = spec.resources.unwrap_or(Resources {
        cpu: None,
        memory: None,
        disk: None,
    });
    Ok(Profile {
        tags: Vec::new(),
        most: Default::default(),
        machine: Machine {
            gpus: 0,
            name: spec.name,
            os_version: format!(
                "{} {} (simulated)",
                spec.os.name,
                spec.os.version.unwrap_or_default()
            )
            .replace("  ", " "),
            platform,
            execution: "simulated".into(),
            architecture: runix_workflow::normalize_arch(&spec.architecture),
            cpus: resources.cpu.unwrap_or(1) as usize,
            memory: bytes(&resources.memory),
            disk_free: bytes(&resources.disk),
        },
        capabilities,
        simulators,
        pools,
    })
}

/// The built-in profiles, by name, from the hardware profiles of RUNIX LAB.
pub const BUILT_IN: [&str; 9] = [
    "mac-mini",
    "mac-pro",
    "mac-intel",
    "arm",
    "tiny",
    "small",
    "medium",
    "large",
    "heavy",
];

pub fn built_in(name: &str) -> Option<Profile> {
    let (title, os, version, arch, cpu, memory, caps): (&str, &str, &str, &str, u32, &str, &str) =
        match name {
            "mac-mini" => (
                "mac-mini-simulator",
                "macOS",
                "15.5",
                "arm64",
                8,
                "16GB",
                "[swift, xcode, ios, xctest]",
            ),
            "mac-pro" => (
                "mac-pro-simulator",
                "macOS",
                "15.5",
                "arm64",
                16,
                "64GB",
                "[swift, xcode, ios, xctest, xcuitest, archive, ipa_export, watchos, tvos, visionos, notarization]",
            ),
            "arm" => (
                "arm-simulator",
                "Linux",
                "",
                "arm64",
                8,
                "16GB",
                "[git, docker]",
            ),
            "mac-intel" => (
                "mac-intel-simulator",
                "macOS",
                "15.5",
                "x86_64",
                8,
                "16GB",
                "[swift, xcode, ios, xctest]",
            ),
            "tiny" | "small" | "medium" | "large" | "heavy" => {
                let (title, cpu, memory) = match name {
                    "tiny" => ("tiny-simulator", 2, "2GB"),
                    "small" => ("small-simulator", 2, "4GB"),
                    "medium" => ("medium-simulator", 4, "8GB"),
                    "large" => ("large-simulator", 8, "16GB"),
                    _ => ("heavy-simulator", 16, "32GB"),
                };
                (title, "Linux", "", "x86_64", cpu, memory, "[git, docker]")
            }
            _ => return None,
        };
    parse_profile(&format!(
        "machine:\n  name: {title}\n  type: simulated\n  os:\n    name: {os}\n    version: \"{version}\"\n  architecture: {arch}\n  resources:\n    cpu: {cpu}\n    memory: {memory}\n  capabilities: {caps}\n"
    ))
    .ok()
}

/// How the simulator plays jobs.
#[derive(Clone, Debug)]
pub struct Settings {
    /// How long each step takes.
    pub step: Duration,
    /// The share of jobs that fail, from 0 to 1.
    pub failure_rate: f64,
    /// Makes the failures reproducible: the same seed, the same failures.
    pub seed: u64,
    /// The simulated machine: on a Mac, the Apple tools are simulated against it (its
    /// SDKs, its devices).
    pub machine: Option<Profile>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            step: Duration::from_millis(200),
            failure_rate: 0.0,
            seed: 0,
            machine: None,
        }
    }
}

/// A number in [0, 1) that depends only on the seed, the job and the attempt.
fn draw(settings: &Settings, job: &str, attempt: u32) -> f64 {
    let digest = Sha256::digest(format!("{}\n{job}\n{attempt}", settings.seed));
    let n = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"));
    (n >> 11) as f64 / (1u64 << 53) as f64
}

/// The result of a job played: it left nothing.
fn ended(job: &runix_workflow::PlannedJob, status: Status, started: Instant) -> JobResult {
    JobResult {
        id: job.id.clone(),
        status,
        attempts: 1,
        duration: started.elapsed(),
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
    }
}

/// Plays a job: every step logged as simulated, a failure where the settings say so.
///
/// `fetch` gives the source of the job, read, for a simulated Mac to check what its Apple
/// tools are asked for: it is asked for once, by the first command that needs it.
pub fn play(
    settings: &Settings,
    assignment: &Assignment,
    lines: &Mutex<Vec<Line>>,
    cancel: &std::sync::atomic::AtomicBool,
    fetch: &dyn Fn() -> Result<Arc<apple::Source>, String>,
) -> JobResult {
    let started = Instant::now();
    let say = |text: String| {
        if let Ok(mut lines) = lines.lock() {
            lines.push(Line {
                stream: Stream::Runix,
                text: format!("{MARK} {text}"),
                at: None,
            });
        }
    };
    let job = &assignment.job;
    say(format!(
        "{} is not run: this machine is simulated, its result is marked as simulated",
        job.id
    ));
    let steps = job.actions.len().max(1);
    let fails = draw(settings, &job.id, assignment.attempt) < settings.failure_rate;
    // The step that fails, and its exit code, follow from the same seed.
    let failing_step = if fails {
        1 + (draw(settings, &format!("{}#step", job.id), assignment.attempt) * steps as f64)
            as usize
    } else {
        0
    };
    if job.signing.is_some() {
        say("signing: a keychain of this job alone (simulated: no certificate read)".into());
    }
    let mut work: Option<Option<apple::Work>> = None;
    for (index, action) in job.actions.iter().enumerate() {
        let step = index + 1;
        std::thread::sleep(settings.step);
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            say(format!("cancelled: step {step} is not played"));
            return ended(
                job,
                Status::Cancelled(format!("cancelled during step {step}")),
                started,
            );
        }
        match action {
            Action::Builtin { name } => say(format!("$ {name}")),
            Action::Run { command, .. } => {
                say(format!("$ {command}"));
                if let Some(fault) = command.strip_prefix(FAULT_STEP) {
                    // As a real machine would end, without running it.
                    let code = fault.split_once("exit code ").map(|(_, rest)| {
                        let digits = rest.find(|c: char| !c.is_ascii_digit());
                        rest[..digits.unwrap_or(rest.len())].parse().unwrap_or(1)
                    });
                    let status = match code {
                        Some(code) => Status::Failed {
                            step,
                            code: Some(code),
                        },
                        None => Status::TimedOut { step },
                    };
                    return ended(job, status, started);
                }
                // On a simulated Mac, what the Apple tools would answer.
                if let Some(machine) = settings
                    .machine
                    .as_ref()
                    .filter(|m| m.machine.platform == "macos")
                {
                    let pick = |key: &str| {
                        draw(settings, &format!("{}#{key}", job.id), assignment.attempt)
                    };
                    // Each step begins at the top of the project.
                    if let Some(Some(work)) = &mut work {
                        work.at = Default::default();
                    }
                    for part in apple::commands(command) {
                        let words = mac::tool(&part.text);
                        let first = words.first().map(String::as_str);
                        if work.is_none()
                            && (first == Some("xcodebuild")
                                || first == Some("swift")
                                    && words.get(1).is_some_and(|w| w == "build" || w == "test"))
                        {
                            work = Some(read(fetch, &job.actions[..index], command, &part, &say));
                        }
                        let known = work.as_mut().and_then(Option::as_mut);
                        if let Some(work) = known {
                            work.after(&words);
                        }
                        let known = work.as_ref().and_then(Option::as_ref);
                        let Some(ran) = mac::run(&part.text, machine, &pick, known) else {
                            continue;
                        };
                        for line in ran.lines {
                            say(line);
                        }
                        if ran.code != 0 && !part.forgiven {
                            say(format!("exit code {} (simulated)", ran.code));
                            return ended(
                                job,
                                Status::Failed {
                                    step,
                                    code: Some(ran.code),
                                },
                                started,
                            );
                        }
                    }
                }
            }
            Action::Coverage { report, .. } => {
                say(format!("$ coverage {report} (simulated: no report read)"));
            }
            Action::Sarif { report, .. } => {
                say(format!("$ sarif {report} (simulated: no report read)"));
            }
            Action::Mutants { report, .. } => {
                say(format!("$ mutants {report} (simulated: no report read)"));
            }
            Action::Split { to, .. } => {
                say(format!("$ split to {to} (simulated: nothing shared out)"));
            }
            Action::Measures { report, .. } => {
                say(format!("$ measures {report} (simulated: no report read)"));
            }
            Action::Tests { report, .. } => {
                say(format!("$ tests {report} (simulated: no report read)"));
            }
            Action::Plugin { plugin, .. } => {
                say(format!("$ plugin {plugin} (simulated: not run)"));
            }
            Action::Federate { peer, workflow, .. } => {
                say(format!(
                    "$ federate {workflow} to {peer} (simulated: nothing submitted)"
                ));
            }
            Action::Download { name, to, .. } => {
                say(format!(
                    "$ artifact download {name} into {to} (simulated: nothing brought)"
                ));
            }
            Action::Artifact { upload, name, .. } => {
                say(format!(
                    "$ artifact upload {upload} as {name} (nothing kept: simulated)"
                ));
            }
        }
        if step == failing_step {
            let code = 1
                + (draw(settings, &format!("{}#code", job.id), assignment.attempt) * 125.0) as i32;
            say(format!("exit code {code} (simulated failure)"));
            return ended(
                job,
                Status::Failed {
                    step,
                    code: Some(code),
                },
                started,
            );
        }
    }
    say(format!(
        "done in {:.1}s (simulated)",
        started.elapsed().as_secs_f64()
    ));
    ended(job, Status::Simulated, started)
}

/// The project of a job, as it is when `part` of the script `command` runs, after the
/// steps `before`.
fn read(
    fetch: &dyn Fn() -> Result<Arc<apple::Source>, String>,
    before: &[Action],
    command: &str,
    part: &apple::Part,
    say: &dyn Fn(String),
) -> Option<apple::Work> {
    let brought = |a: &Action| matches!(a, Action::Builtin { name } if name == "checkout");
    if !before.iter().any(brought) {
        say("the project is not checked: no `checkout` before".into());
        return None;
    }
    let source = match fetch() {
        Ok(source) if source.is_empty() => {
            say("the source has no Apple project: a real Mac would refuse this".into());
            return None;
        }
        Ok(source) => source,
        Err(why) => {
            say(format!("the project is not checked: {why}"));
            return None;
        }
    };
    let mut work = apple::Work::new(source);
    for action in before {
        match action {
            Action::Run { command, .. } => {
                for part in apple::commands(command) {
                    work.after(&mac::tool(&part.text));
                }
                // The next step begins at the top of the project.
                work.at = Default::default();
            }
            Action::Plugin { .. } | Action::Download { .. } => work.certain = false,
            _ => {}
        }
    }
    for earlier in apple::commands(command) {
        if earlier == *part {
            break;
        }
        work.after(&mac::tool(&earlier.text));
    }
    Some(work)
}

/// The last sources read, by their repository and their revision: the jobs of a pipeline
/// have the same, and one that cannot be fetched is not asked for by each of them.
type Known = Mutex<VecDeque<((String, String), Result<Arc<apple::Source>, String>)>>;

/// The source of a job, fetched and read once; nothing of it is kept on the disk.
fn source(
    known: &Known,
    assignment: &Assignment,
    dir: &Path,
    cancel: &Arc<std::sync::atomic::AtomicBool>,
    client: &runix_runner::Client,
) -> Result<Arc<apple::Source>, String> {
    let key = (
        assignment.source.repository.clone(),
        assignment.source.revision.clone(),
    );
    // Held while it is fetched: the others wait for it, and have it.
    let mut known = known.lock().map_err(|e| e.to_string())?;
    if let Some((_, read)) = known.iter().find(|(k, _)| *k == key) {
        return read.clone();
    }
    let into = dir.join("source");
    let within = Duration::from_secs(60);
    let fetched = runix_runner::fetch(assignment, &into, within, cancel, client);
    let read = fetched.map(|()| Arc::new(apple::Source::read(&into)));
    let _ = runix_executor::remove(&into);
    if !cancel.load(std::sync::atomic::Ordering::Relaxed) {
        known.push_front((key, read.clone()));
        known.truncate(8);
    }
    read
}

/// The way a simulated agent plays the jobs, for [`runix_runner::serve_with`].
pub fn player(settings: Settings) -> runix_runner::Play {
    let known = Known::default();
    Arc::new(
        move |assignment: &Assignment,
              dir: &Path,
              _keep: bool,
              lines: Arc<Mutex<Vec<Line>>>,
              cancel: Arc<std::sync::atomic::AtomicBool>,
              _input: Option<Arc<runix_executor::Input>>,
              client: &runix_runner::Client| {
            let fetch = || source(&known, assignment, dir, &cancel, client);
            play(&settings, assignment, &lines, &cancel, &fetch)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use runix_runner::protocol::{Source, Task};

    /// The profile of a simulated machine, exactly as in the specification of RUNIX LAB.
    const SPEC: &str = r#"machine:
  name: macos-simulator-01
  type: simulated
  os:
    name: macOS
    version: "15.5"
  architecture: arm64
  resources:
    cpu: 8
    memory: 16GB
    disk: 100GB
  capabilities:
    - swift
    - xcode
    - ios
    - xctest
  labels:
    - macos
    - apple
    - simulator"#;

    #[test]
    fn the_profile_of_the_specification_is_read() {
        let p = parse_profile(SPEC).unwrap();
        assert_eq!(p.machine.name, "macos-simulator-01");
        assert_eq!(p.machine.platform, "macos");
        assert_eq!(p.machine.execution, "simulated");
        assert_eq!(p.machine.architecture, "arm64");
        assert_eq!(p.machine.cpus, 8);
        assert_eq!(p.machine.memory, 16 << 30);
        assert_eq!(p.machine.os_version, "macOS 15.5 (simulated)");
        assert!(p.has("xcode") && p.has("ios_simulator") && p.has("xctest"));
        assert!(p.pools.iter().any(|x| x == "mac-native"));
        assert!(p.pools.iter().any(|x| x == "mac-ios"));
        assert!(parse_profile(&SPEC.replace("type: simulated", "type: real")).is_err());
        for name in BUILT_IN {
            assert_eq!(
                built_in(name).unwrap().machine.execution,
                "simulated",
                "{name}"
            );
        }
        assert!(built_in("cray").is_none());
    }

    fn none() -> Result<Arc<apple::Source>, String> {
        Err("there is none".into())
    }

    fn assignment(job: &str) -> Assignment {
        let workflow = runix_workflow::parse(&format!(
            "jobs:\n  {job}:\n    machine: {{ os: macos, execution: simulated }}\n    steps:\n      - checkout\n      - run: swift test\n      - run: xcodebuild archive\n"
        ))
        .unwrap();
        let plan = runix_workflow::plan(&workflow, &Default::default());
        Assignment {
            folders_key: None,
            variables: Vec::new(),
            task: Task {
                pipeline: 1,
                job: 0,
            },
            pipeline: "p".into(),
            source: Source {
                repository: "r".into(),
                revision: "c".into(),
            },
            job: plan.jobs[0].clone(),
            attempt: 1,
            secrets: Vec::new(),
            peers: Vec::new(),
            git: None,
            fork: false,
            source_here: false,
            cache: None,
            usual: Vec::new(),
        }
    }

    #[test]
    fn a_job_is_played_with_every_line_marked() {
        let settings = Settings {
            step: Duration::ZERO,
            ..Settings::default()
        };
        let lines = Mutex::new(Vec::new());
        let result = play(
            &settings,
            &assignment("ios"),
            &lines,
            &Default::default(),
            &none,
        );
        assert_eq!(result.status, Status::Simulated);
        let lines = lines.into_inner().unwrap();
        assert!(lines.iter().all(|l| l.text.starts_with(MARK)), "{lines:?}");
        assert!(lines.iter().any(|l| l.text == "[simulated] $ swift test"));
    }

    #[test]
    fn an_injected_fault_ends_a_simulated_job_as_told() {
        let settings = Settings {
            step: Duration::ZERO,
            ..Settings::default()
        };
        for (said, status) in [
            (
                "this job fails with exit code 42'; exit 42",
                Status::Failed {
                    step: 1,
                    code: Some(42),
                },
            ),
            (
                "this job runs out of time'; sleep 600",
                Status::TimedOut { step: 1 },
            ),
        ] {
            let mut given = assignment("ios");
            given.job.actions.insert(
                0,
                Action::Run {
                    name: None,
                    command: format!("{FAULT_STEP}{said}"),
                    with: Default::default(),
                    when: Default::default(),
                },
            );
            let lines = Mutex::new(Vec::new());
            let result = play(&settings, &given, &lines, &Default::default(), &none);
            assert_eq!(result.status, status);
            // Nothing after it is played.
            let lines = lines.into_inner().unwrap();
            assert!(!lines.iter().any(|l| l.text.contains("swift")), "{lines:?}");
        }
    }

    #[test]
    fn failures_are_simulated_reproducibly() {
        let settings = Settings {
            step: Duration::ZERO,
            failure_rate: 1.0,
            seed: 42,
            ..Settings::default()
        };
        let a = play(
            &settings,
            &assignment("ios"),
            &Mutex::new(Vec::new()),
            &Default::default(),
            &none,
        );
        let b = play(
            &settings,
            &assignment("ios"),
            &Mutex::new(Vec::new()),
            &Default::default(),
            &none,
        );
        assert!(matches!(a.status, Status::Failed { code: Some(c), .. } if (1..=126).contains(&c)));
        assert_eq!(a.status, b.status);
        // With a rate of a half, some jobs fail and others do not.
        let half = Settings {
            failure_rate: 0.5,
            ..settings
        };
        let outcomes: Vec<bool> = (0..40)
            .map(|i| {
                let r = play(
                    &half,
                    &assignment(&format!("job{i}")),
                    &Mutex::new(Vec::new()),
                    &Default::default(),
                    &none,
                );
                r.status == Status::Simulated
            })
            .collect();
        assert!(outcomes.iter().any(|x| *x) && outcomes.iter().any(|x| !*x));
    }
}
