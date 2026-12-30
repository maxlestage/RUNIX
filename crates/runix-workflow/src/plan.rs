//! The plan of a workflow: every job with its matrix expanded, placed in stages so that
//! a job only starts once the jobs it depends on are done. Jobs of a stage may run in
//! parallel.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::Workflow;
use crate::condition::{self, Context};
use crate::model::{Execution, Job, Matrix, Resources, RetryReason, Runner, Scalar, Step};
use crate::units;

/// Why a job will not run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "reason", content = "detail")]
pub enum Skip {
    /// Its `if:` is false for this pipeline.
    Condition(String),
    /// A job it depends on will not run.
    Dependency(String),
    /// No change touches its packages, nor what they depend on.
    Unaffected(String),
}

/// A step of a job of the plan, with the matrix values filled in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Action {
    /// A built-in action, e.g. `checkout`.
    Builtin { name: String },
    /// A command, run by the shell of the machine.
    Run {
        /// What its workflow calls it (`name: Install the tools`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        command: String,
        with: IndexMap<String, String>,
        /// After which steps it runs.
        #[serde(default, skip_serializing_if = "When::is_success")]
        when: When,
    },
    /// Files kept after the job, under a name; on a server, for `expire_in` seconds
    /// (its retention otherwise).
    Artifact {
        upload: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expire_in: Option<u64>,
        /// After which steps it is kept: with `failure` or `always`, from a job that
        /// failed too (its diagnostics).
        #[serde(default, skip_serializing_if = "When::is_success")]
        when: When,
    },
    /// An artifact an earlier job of the pipeline kept, brought into the workspace.
    Download {
        name: String,
        /// The job of the plan that keeps it (its `id`); as its workflow says it when
        /// none does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// The folder its files come into.
        to: String,
        /// The pipeline of that job, for one that runs alone in another (built again, or
        /// to be debugged).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pipeline: Option<u64>,
        /// The files of this release instead, for a deployment: never from a workflow.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release: Option<String>,
    },
    /// A test report to read (JUnit XML, `go test -json`, TRX, or the JSON of `rythme test`
    /// or `rythme verify`): a file, or a folder of them.
    Tests {
        report: String,
        /// The artifact the reports are kept in too (whether the job passes or not).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact: Option<String>,
    },
    /// A coverage report to read (LCOV, Cobertura, Clover, JaCoCo, or the profile of Go).
    Coverage {
        report: String,
        /// The job fails when less of the lines, in percent, ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_least: Option<u8>,
    },
    /// A report of an analysis of the code to read (SARIF).
    Sarif {
        report: String,
        /// The job fails on a finding this serious, or more.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fail_on: Option<String>,
    },
    /// The report of a tool that changes the code to try its tests (cargo-mutants, Stryker,
    /// PIT).
    Mutants {
        report: String,
        /// The job fails when fewer of the mutants, in percent, are noticed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_least: Option<u8>,
    },
    /// The report of a benchmark or of a load test.
    Measures {
        report: String,
        /// The job fails when a measure is worse than usual by more than this, in percent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worse_by: Option<u16>,
    },
    /// What of a list is for this part of its job ([`crate::shards`]).
    Split {
        /// Patterns of files of the project.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        /// Or the file that lists them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        names: Option<String>,
        to: String,
    },
    /// A plugin (`greet`, `greet@1.2`), found in the project or on the machine, with
    /// its inputs.
    Plugin {
        plugin: String,
        with: IndexMap<String, String>,
    },
    /// A pipeline run by another RUNIX (a peer of the server), at the same commit, from
    /// a workflow file of the project; the step waits for it and takes its result.
    Federate {
        peer: String,
        workflow: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event: Option<String>,
        /// Its artifacts brought into the workspace once it passed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        artifacts: Vec<String>,
    },
}

/// When a `run` step runs, after the steps before it; or a job, after those it depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    /// While every step before it passed.
    #[default]
    Success,
    /// Only once a step before it failed (Travis CI's `after_failure`).
    Failure,
    /// Whether the steps before it passed or not (Travis CI's `after_script`).
    Always,
}

impl std::fmt::Display for When {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            When::Success => "success",
            When::Failure => "failure",
            When::Always => "always",
        })
    }
}

impl When {
    pub const NAMES: [&str; 3] = ["success", "failure", "always"];

    pub fn named(name: &str) -> Option<Self> {
        match name.trim() {
            "success" => Some(When::Success),
            "failure" => Some(When::Failure),
            "always" => Some(When::Always),
            _ => None,
        }
    }

    pub fn is_success(&self) -> bool {
        *self == When::Success
    }
}

/// The workflow a `federate` step runs when it names none.
pub const FEDERATED_WORKFLOW: &str = ".runix/pipeline.yml";

/// What a cached job reads: globs of files of the project, all of them when empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheRule {
    pub inputs: Vec<String>,
}

/// `cache: { directories: [target], key: [Cargo.lock] }`: folders of the workspace of a
/// job restored before its steps and kept after it passed, under a key made of the job,
/// its machine and the content of its key files. `tools` ([`crate::model::CACHED_TOOLS`])
/// add theirs, once the project is there to be looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folders {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    pub directories: Vec<String>,
    #[serde(default)]
    pub key: Vec<String>,
    /// Restored, never kept: the job of a pull request from a fork reads the cache and
    /// never writes it (its code could put anything in it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// The branch the job runs for: it keeps its folders apart from those of the other
    /// branches, and restores its own first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The branch whose folders it restores when its own has none: the branch a pull
    /// request targets, or the default branch of the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
}

/// When a failed job runs again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// Runs again at most this many times.
    pub max: u32,
    pub on: Vec<RetryReason>,
}

/// A job of the plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannedJob {
    /// `test`, or `test (linux, stable)` for a job of a matrix.
    pub id: String,
    /// The job of the workflow it comes from.
    pub job: String,
    /// The values of its matrix, if any.
    pub matrix: IndexMap<String, String>,
    /// Its failure does not fail the pipeline, nor stop the jobs that depend on it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
    /// Indexes, in the plan, of the jobs it waits for.
    pub needs: Vec<usize>,
    /// Its stage, from 0.
    pub stage: usize,
    /// Where it runs: `linux`, `macos · mac-native`…
    pub target: String,
    pub execution: Execution,
    /// Waits for an approval.
    pub manual: bool,
    /// The commands of its steps, with the matrix values filled in.
    pub steps: Vec<String>,
    /// The same steps, as the executor runs them.
    pub actions: Vec<Action>,
    /// The operating system it needs, when it names one: `linux`, `macos`, `windows`.
    pub os: Option<String>,
    /// The image of the container its steps run in, if any.
    pub container: Option<String>,
    /// The volumes of the job in that container.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Mount>,
    /// The architecture it needs (`arm64`, `x86_64`), when it names one.
    pub arch: Option<String>,
    /// The pool of machines it runs in (`mac-native`…), when it names one.
    pub pool: Option<String>,
    /// The tags its machine must have, all of them (`runner: { labels: [gpu] }`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// The longest it may run, in seconds.
    pub timeout: Option<u64>,
    pub retry: Option<RetryPolicy>,
    pub resources: Option<Resources>,
    pub skip: Option<Skip>,
    /// When it runs, after the jobs it depends on.
    #[serde(default, skip_serializing_if = "When::is_success")]
    pub when: When,
    /// Its condition, when what the jobs before it give decides it: read once they ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// Its result may be reused when its steps and inputs are unchanged.
    #[serde(default)]
    pub cache: Option<CacheRule>,
    /// Folders of its workspace kept from one run to the next on its machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<Folders>,
    /// The secrets it asks for, by name.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// What it signs with on a Mac: secrets among the former, that its steps do not get.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing: Option<crate::model::Signing>,
    /// The packages of the monorepo it is about.
    #[serde(default)]
    pub packages: Vec<String>,
    /// The containers started before its steps and removed after them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<PlannedService>,
    /// The variables given to its steps, the matrix values filled in.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,
    /// The variables it gives to the jobs that depend on it ([`crate::outputs`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    /// Those of `env` that jobs it depends on gave it, and which, once it is to run: said at
    /// the start of its log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub given: Vec<String>,
    /// Which part of a `parallel:` job it is, from 1, and of how many.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shard: Option<(u32, u32)>,
    /// How long its tests usually take, for its `split:` steps, once it is to run.
    #[serde(default, skip_serializing_if = "crate::shards::Times::is_empty")]
    pub times: crate::shards::Times,
    /// The toolchains its steps use, by language, their versions as asked (`22`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub toolchains: IndexMap<String, String>,
    /// The shell its steps run in, when it names one (`pwsh`); else that of its machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Run to be debugged (`runix job debug`): its `checkout` steps, then a shell fed
    /// by the person who debugs it, instead of its other steps (written for that shell
    /// in `$RUNIX_STEPS`). Its `timeout` is how long the shell may stay open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub debug: bool,
    /// Built from nothing (no cache, the date of its commit, the same names of folders),
    /// then again elsewhere and compared.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reproducible: bool,
    /// What the server changed in it by its policy, said at the start of its log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy: Vec<String>,
}

/// A service of a job, as the executor starts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannedService {
    /// Its name: the steps reach it through `RUNIX_SERVICE_{NAME}_HOST` and `_PORT`.
    pub name: String,
    pub image: String,
    pub env: IndexMap<String, String>,
    pub ports: Vec<u16>,
    /// The command run in it until it succeeds.
    pub ready: Option<String>,
    /// How long it may take to be ready, in seconds.
    pub timeout: u64,
    /// The volumes of the job in it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Mount>,
}

/// A volume of a job, in one of its containers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub name: String,
    /// Its path in the container.
    pub path: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}

fn mounts(volumes: &IndexMap<String, crate::model::Volume>) -> Vec<Mount> {
    (volumes.iter())
        .map(|(name, volume)| Mount {
            name: name.clone(),
            path: volume.path().to_owned(),
            read_only: volume.read_only(),
        })
        .collect()
}

/// How long a service may take to be ready, when its workflow does not say.
pub const SERVICE_TIMEOUT: u64 = 60;

/// The jobs of a pipeline, in stages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub name: String,
    /// Its jobs before those of pipelines of a lower priority.
    #[serde(default)]
    pub priority: crate::model::Priority,
    /// On a server: no more pipelines of its group than that at a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<crate::model::Concurrency>,
    /// It ends once its jobs that must pass are done: those allowed to fail that still
    /// run are cancelled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast_finish: bool,
    /// Its parameters, and their values.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub parameters: IndexMap<String, String>,
    /// What it was started for.
    #[serde(default, skip_serializing_if = "Context::is_empty")]
    pub context: Context,
    pub jobs: Vec<PlannedJob>,
    /// How long the tests of its jobs that share them out usually took when it was started,
    /// by job: the same for all the parts of one, whenever each runs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub times: BTreeMap<String, crate::shards::Times>,
    /// Indexes of the jobs of each stage.
    pub stages: Vec<Vec<usize>>,
}

impl PlannedJob {
    /// Its `split:` steps, and whether one shares out names, not files.
    pub fn splits(&self) -> Option<bool> {
        let split = |action: &Action| match action {
            Action::Split { names, .. } => Some(names.is_some()),
            _ => None,
        };
        self.actions.iter().filter_map(split).max()
    }
}

/// A step as it is told, from 1, by what its workflow calls it.
pub fn step_told(step: usize, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("step {step} \"{name}\""),
        None => format!("step {step}"),
    }
}

impl PlannedJob {
    /// What its workflow calls a step, from 1, when it names it.
    pub fn step_name(&self, step: usize) -> Option<&str> {
        match self.actions.get(step.checked_sub(1)?)? {
            Action::Run { name, .. } => name.as_deref(),
            _ => None,
        }
    }

    /// A step as it is told, from 1: `step 2`, or `step 2 "Install the tools"`.
    pub fn step(&self, step: usize) -> String {
        step_told(step, self.step_name(step))
    }
}

impl Plan {
    /// The condition that leaves out job `job`, once those before it ended and gave what
    /// `of` says.
    pub fn left_out<'a>(
        &'a self,
        job: usize,
        of: impl Fn(usize) -> Option<&'a BTreeMap<String, String>>,
    ) -> Option<&'a str> {
        let text = self.jobs[job].condition.as_deref()?;
        let given = crate::outputs::given(&self.jobs, job, of);
        let given = given.into_iter().map(|(_, name, value)| (name, value));
        let holds = condition::parse(text).is_ok_and(|condition| {
            condition.eval_with(&self.context, &self.parameters, &given.collect())
        });
        (!holds).then_some(text)
    }

    /// The jobs `job` waits for, and those they wait for, in the order of the plan.
    pub fn before(&self, job: usize) -> Vec<usize> {
        crate::downloads::before(&self.jobs, job)
    }

    /// The jobs, each after those it needs: what one decides is known by the next.
    pub fn in_order(&self) -> Vec<usize> {
        let order: Vec<usize> = self.stages.iter().flatten().copied().collect();
        if order.len() == self.jobs.len() {
            order
        } else {
            (0..self.jobs.len()).collect()
        }
    }
}

impl Plan {
    /// Jobs that will run.
    pub fn runnable(&self) -> usize {
        self.jobs.iter().filter(|j| j.skip.is_none()).count()
    }
}

/// Every combination of a matrix: those of its axes, in their order, but the
/// excluded ones, then the included ones that are not there yet.
pub fn combinations(matrix: &Matrix) -> Vec<IndexMap<String, String>> {
    let mut out = if matrix.axes.is_empty() {
        Vec::new()
    } else {
        product(&matrix.axes)
    };
    out.retain(|combination| !matrix.exclude.iter().any(|e| matches(combination, e)));
    for added in &matrix.include {
        // The axes first, in their order, then its own values.
        let mut combination: IndexMap<String, String> = matrix
            .axes
            .keys()
            .filter_map(|axis| Some((axis.clone(), added.get(axis)?.to_string())))
            .collect();
        for (key, value) in added {
            if !combination.contains_key(key) {
                combination.insert(key.clone(), value.to_string());
            }
        }
        if !out.contains(&combination) {
            out.push(combination);
        }
    }
    out
}

/// The combination has every value of `pattern`.
pub fn matches(combination: &IndexMap<String, String>, pattern: &IndexMap<String, Scalar>) -> bool {
    pattern
        .iter()
        .all(|(key, value)| combination.get(key) == Some(&value.to_string()))
}

/// Every combination of the values of the axes, in their order.
fn product(axes: &IndexMap<String, Vec<Scalar>>) -> Vec<IndexMap<String, String>> {
    let mut out = vec![IndexMap::new()];
    // Known first: not after the combinations of all the axes before it.
    if axes.values().any(Vec::is_empty) {
        return Vec::new();
    }
    for (axis, values) in axes {
        let mut next = Vec::with_capacity(out.len() * values.len());
        for partial in &out {
            for value in values {
                let mut combination = partial.clone();
                combination.insert(axis.clone(), value.to_string());
                next.push(combination);
            }
        }
        out = next;
    }
    out
}

/// `text` with every `${{ matrix.NAME }}` replaced by its value.
pub(crate) fn fill(text: &str, values: &IndexMap<String, String>) -> String {
    replace(text, "matrix.", values)
}

/// `text` with every `${{ PREFIX.NAME }}` replaced by its value.
pub(crate) fn replace(text: &str, prefix: &str, values: &IndexMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${{") {
        let after = &rest[start + 3..];
        let Some(end) = after.find("}}") else {
            break;
        };
        out.push_str(&rest[..start]);
        // The reference may have spaces inside the braces.
        match after[..end].trim().strip_prefix(prefix) {
            Some(name) => out.push_str(values.get(name.trim()).map_or("", String::as_str)),
            None => out.push_str(&rest[start..start + 3 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// The group of a pipeline: `deploy-${{ parameters.target }}`, `${{ branch }}` (or its tag).
fn group(name: &str, context: &Context, parameters: &IndexMap<String, String>) -> String {
    let named = replace(name, crate::parameters::PREFIX, parameters);
    let on = context.branch.as_ref().or(context.tag.as_ref());
    // What is left of a reference to `branch` once its name is taken as a prefix: nothing.
    let on = IndexMap::from([(String::new(), on.cloned().unwrap_or_default())]);
    replace(&named, "branch", &on)
}

fn target(job: &Job, values: &IndexMap<String, String>) -> (String, Execution) {
    match (&job.runner, &job.machine) {
        (Some(Runner::Label(label)), _) => (fill(label, values), Execution::Real),
        (Some(Runner::Spec(spec)), _) => {
            let mut t = fill(&spec.os, values);
            if let Some(arch) = &spec.arch {
                t.push_str(&format!(" · {}", fill(arch, values)));
            }
            let mut seen: Vec<String> = Vec::new();
            for label in spec.labels.iter().map(|l| fill(l, values)) {
                if !seen.contains(&label) {
                    t.push_str(&format!(" · {label}"));
                    seen.push(label);
                }
            }
            (t, Execution::Real)
        }
        (None, Some(machine)) => {
            let mut t = fill(&machine.os, values);
            if let Some(pool) = &machine.pool {
                t.push_str(&format!(" · {}", fill(pool, values)));
            }
            (t, machine.execution)
        }
        (None, None) => (String::new(), Execution::Real),
    }
}

/// The tags the machine of a job must have. A name that is no operating system is one of
/// them (`runner: gpu`): a job never runs on a machine it did not ask for, were it for a
/// word mistyped.
fn labels(job: &Job, values: &IndexMap<String, String>) -> Vec<String> {
    let (system, tags) = match (&job.runner, &job.machine) {
        (Some(Runner::Label(name)), _) => (name, &[][..]),
        (Some(Runner::Spec(spec)), _) => (&spec.os, spec.labels.as_slice()),
        (None, Some(machine)) => (&machine.os, &[][..]),
        (None, None) => return Vec::new(),
    };
    let system = fill(system, values).trim().to_owned();
    let mut labels: Vec<String> = Vec::new();
    if !system.is_empty() && os_of(&system).is_none() {
        labels.push(system);
    }
    for tag in tags.iter().map(|t| fill(t, values)) {
        if !labels.contains(&tag) {
            labels.push(tag);
        }
    }
    labels
}

fn action(step: &Step, values: &IndexMap<String, String>) -> Option<Action> {
    Some(match step {
        Step::Action(name) => Action::Builtin { name: name.clone() },
        Step::Run(run) => Action::Run {
            name: run.name.as_ref().map(|n| fill(n.trim(), values)),
            command: fill(&run.run, values),
            with: run
                .with
                .iter()
                .map(|(k, v)| (k.clone(), fill(&v.to_string(), values)))
                .collect(),
            when: run
                .when
                .as_deref()
                .and_then(When::named)
                .unwrap_or_default(),
        },
        Step::Artifact(a) => Action::Artifact {
            upload: fill(&a.artifact.upload, values),
            name: fill(&a.artifact.name, values),
            expire_in: a
                .artifact
                .expire_in
                .as_deref()
                .and_then(|d| crate::units::parse_duration(d).ok()),
            when: a
                .artifact
                .when
                .as_deref()
                .and_then(When::named)
                .unwrap_or_default(),
        },
        Step::Download(d) => {
            let name = fill(&d.artifact.download, values);
            Action::Download {
                from: d.artifact.from.as_ref().map(|f| fill(f, values)),
                to: match &d.artifact.to {
                    Some(to) => fill(to, values),
                    None => name.clone(),
                },
                name,
                pipeline: None,
                release: None,
            }
        }
        Step::Tests(t) => Action::Tests {
            report: fill(&t.tests, values),
            artifact: t.artifact.as_ref().map(|a| fill(a, values)),
        },
        Step::Coverage(c) => Action::Coverage {
            report: fill(&c.coverage, values),
            at_least: c.at_least,
        },
        Step::Sarif(s) => Action::Sarif {
            report: fill(&s.sarif, values),
            fail_on: s.fail_on.clone(),
        },
        Step::Mutants(m) => Action::Mutants {
            report: fill(&m.mutants, values),
            at_least: m.at_least,
        },
        Step::Measures(m) => Action::Measures {
            report: fill(&m.measures, values),
            worse_by: m.worse_by,
        },
        Step::Split(s) => Action::Split {
            files: s.split.files.iter().map(|f| fill(f, values)).collect(),
            names: s.split.names.as_deref().map(|n| fill(n, values)),
            to: fill(&s.split.to, values),
        },
        Step::Plugin(p) => Action::Plugin {
            plugin: fill(&p.plugin, values),
            with: p
                .with
                .iter()
                .map(|(k, v)| (k.clone(), fill(&v.to_string(), values)))
                .collect(),
        },
        Step::Federate(f) => Action::Federate {
            peer: fill(&f.federate.peer, values),
            workflow: fill(
                f.federate.workflow.as_deref().unwrap_or(FEDERATED_WORKFLOW),
                values,
            ),
            branch: f.federate.branch.as_deref().map(|b| fill(b, values)),
            event: f.federate.event.as_deref().map(|e| fill(e, values)),
            artifacts: f
                .federate
                .artifacts
                .iter()
                .map(|a| fill(a, values))
                .collect(),
        },
        Step::Unknown(_) => return None,
    })
}

/// `aarch64` and `arm64` are the same architecture, as are `amd64` and `x86_64`.
pub fn normalize_arch(arch: &str) -> String {
    match arch.trim().to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" => "arm64".to_owned(),
        "amd64" | "x86_64" | "x64" => "x86_64".to_owned(),
        other => other.to_owned(),
    }
}

/// The architecture a target names after its system: `arm64` for `macos-arm64`, `x86_64`
/// for `linux-x64`. What follows may be something else (`macos-15`, `ubuntu-24.04`): none.
fn arch_of(target: &str) -> Option<String> {
    let first = target.split(" · ").next().unwrap_or("");
    let (system, arch) = first.split_once(['-', '_'])?;
    os_of(system)?;
    Some(normalize_arch(arch)).filter(|a| matches!(a.as_str(), "arm64" | "x86_64"))
}

/// The operating system a target names: `linux`, `macos` or `windows`.
pub(crate) fn os_of(target: &str) -> Option<String> {
    let first = target
        .split(" · ")
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let first = first.split(['-', '_']).next().unwrap_or("");
    match first {
        "linux" | "ubuntu" | "debian" => Some("linux".to_owned()),
        "macos" | "mac" | "darwin" | "osx" => Some("macos".to_owned()),
        "windows" | "win" => Some("windows".to_owned()),
        _ => None,
    }
}

/// The shortest of the timeouts of a job (its own, and that of its resources).
fn timeout_of(job: &Job) -> Option<u64> {
    let own = job
        .timeout
        .as_deref()
        .and_then(|t| units::parse_duration(t).ok());
    let resources = job
        .resources
        .as_ref()
        .and_then(|r| r.timeout.as_deref())
        .and_then(|t| units::parse_duration(t).ok());
    match (own, resources) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn step_text(step: &Step, values: &IndexMap<String, String>) -> String {
    match step {
        Step::Action(action) => action.clone(),
        Step::Run(run) => fill(&run.run, values),
        Step::Artifact(a) => format!(
            "artifact upload {} as {}{}",
            fill(&a.artifact.upload, values),
            fill(&a.artifact.name, values),
            match a.artifact.when.as_deref().and_then(When::named) {
                Some(when @ (When::Failure | When::Always)) => format!(" (when: {when})"),
                _ => String::new(),
            }
        ),
        Step::Download(d) => {
            let (d, fill) = (&d.artifact, |text: &str| fill(text, values));
            format!(
                "artifact download {}{} into {}",
                fill(&d.download),
                (d.from.as_deref()).map_or(String::new(), |from| format!(" of {}", fill(from))),
                fill(d.to.as_deref().unwrap_or(&d.download)),
            )
        }
        Step::Tests(t) => match &t.artifact {
            Some(artifact) => format!(
                "tests {}, kept as {}",
                fill(&t.tests, values),
                fill(artifact, values)
            ),
            None => format!("tests {}", fill(&t.tests, values)),
        },
        Step::Coverage(c) => format!("coverage {}", fill(&c.coverage, values)),
        Step::Sarif(s) => format!("sarif {}", fill(&s.sarif, values)),
        Step::Mutants(m) => format!("mutants {}", fill(&m.mutants, values)),
        Step::Measures(m) => format!("measures {}", fill(&m.measures, values)),
        Step::Split(s) => {
            let of = match &s.split.names {
                Some(names) => names.clone(),
                None => s.split.files.join(" "),
            };
            fill(&format!("split {of} to {}", s.split.to), values)
        }
        Step::Plugin(p) => format!("plugin {}", fill(&p.plugin, values)),
        Step::Federate(f) => format!(
            "federate {} to {}",
            fill(
                f.federate.workflow.as_deref().unwrap_or(FEDERATED_WORKFLOW),
                values
            ),
            fill(&f.federate.peer, values)
        ),
        Step::Unknown(_) => String::new(),
    }
}

/// The plan of a checked workflow, for a pipeline started in `context`.
pub fn plan(workflow: &Workflow, context: &Context) -> Plan {
    // Every job of the workflow becomes one or more jobs of the plan.
    let mut instances: Vec<Vec<usize>> = Vec::with_capacity(workflow.jobs.len());
    let mut jobs: Vec<PlannedJob> = Vec::new();
    let parameters = crate::parameters::values(workflow);
    for (name, job) in &workflow.jobs {
        let filled = (!parameters.is_empty()).then(|| crate::parameters::filled(job, &parameters));
        let job = filled.as_ref().unwrap_or(job);
        let mut mine = Vec::new();
        let combos = job
            .matrix
            .as_ref()
            .map_or_else(|| vec![IndexMap::new()], combinations);
        for values in combos {
            let allow_failure = job.allow_failure == Some(true)
                || job.matrix.as_ref().is_some_and(|m| {
                    m.allow_failures
                        .iter()
                        .any(|pattern| matches(&values, pattern))
                });
            let id = if values.is_empty() {
                name.clone()
            } else {
                let list: Vec<&str> = values.values().map(String::as_str).collect();
                format!("{name} ({})", list.join(", "))
            };
            let (target, execution) = target(job, &values);
            let holds = job.condition.as_ref().and_then(|text| {
                let condition = condition::parse(text).ok()?;
                Some((text, condition.eval(context, &parameters)))
            });
            let (skip, undecided) = match holds {
                Some((text, Some(false))) => (Some(Skip::Condition(text.clone())), None),
                Some((text, None)) => (None, Some(text.clone())),
                _ => (None, None),
            };
            let shard = crate::shards::part(job, &values);
            let parts = shard.map(|(part, parts)| [("RUNIX_SHARD", part), ("RUNIX_SHARDS", parts)]);
            let parts = parts.into_iter().flatten();
            mine.push(jobs.len());
            jobs.push(PlannedJob {
                debug: false,
                policy: Vec::new(),
                id,
                job: name.clone(),
                steps: job.steps.iter().map(|s| step_text(s, &values)).collect(),
                actions: job
                    .steps
                    .iter()
                    .filter_map(|s| action(s, &values))
                    .collect(),
                os: os_of(&target),
                container: job.container.as_ref().map(|c| fill(c.image(), &values)),
                volumes: (job.container.as_ref())
                    .and_then(|c| c.volumes())
                    .map_or_else(Vec::new, mounts),
                arch: match (&job.runner, &job.machine) {
                    (Some(Runner::Spec(spec)), _) => spec.arch.as_ref(),
                    (None, Some(machine)) => machine.architecture.as_ref(),
                    _ => None,
                }
                .map(|a| normalize_arch(&fill(a, &values)))
                .or_else(|| arch_of(&target)),
                pool: job
                    .machine
                    .as_ref()
                    .and_then(|m| m.pool.as_ref())
                    .map(|p| fill(p, &values)),
                labels: labels(job, &values),
                timeout: timeout_of(job),
                retry: job.retry.as_ref().map(|r| RetryPolicy {
                    max: r.max,
                    on: r.on.clone(),
                }),
                resources: job.resources.clone(),
                secrets: (job.secrets.iter())
                    .chain(job.signing.iter().flat_map(|s| s.secrets()))
                    .cloned()
                    .collect(),
                signing: job.signing.clone(),
                outputs: job.outputs.iter().map(|o| fill(o, &values)).collect(),
                given: Vec::new(),
                env: job
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), fill(&v.to_string(), &values)))
                    .chain(parts.map(|(k, v)| (k.to_owned(), v.to_string())))
                    .collect(),
                shard,
                times: Default::default(),
                toolchains: job
                    .toolchains
                    .iter()
                    .map(|(l, v)| (l.clone(), fill(&v.to_string(), &values)))
                    .collect(),
                shell: job.shell.clone(),
                packages: job.packages.clone(),
                services: job
                    .services
                    .iter()
                    .map(|(name, service)| PlannedService {
                        name: name.clone(),
                        image: fill(&service.image, &values),
                        env: service
                            .env
                            .iter()
                            .map(|(k, v)| (k.clone(), fill(&v.to_string(), &values)))
                            .collect(),
                        ports: service.ports.clone(),
                        ready: service.ready.as_ref().map(|r| fill(r, &values)),
                        timeout: service
                            .timeout
                            .as_deref()
                            .and_then(|t| crate::units::parse_duration(t).ok())
                            .unwrap_or(SERVICE_TIMEOUT),
                        volumes: mounts(&service.volumes),
                    })
                    .collect(),
                cache: match &job.cache {
                    Some(crate::model::Cache::On(true)) => Some(CacheRule { inputs: Vec::new() }),
                    Some(crate::model::Cache::Spec(spec)) => match &spec.inputs {
                        Some(inputs) => Some(CacheRule {
                            inputs: inputs.iter().map(|i| fill(i, &values)).collect(),
                        }),
                        None if spec.directories.is_empty() && spec.tools.is_empty() => {
                            Some(CacheRule { inputs: Vec::new() })
                        }
                        None => None,
                    },
                    _ => None,
                }
                .filter(|_| job.reproducible != Some(true)),
                folders: job
                    .cache
                    .as_ref()
                    .filter(|_| job.reproducible != Some(true))
                    .and_then(|cache| {
                        let (directories, key): (Vec<String>, Vec<String>) = match cache {
                            crate::model::Cache::Spec(s) => {
                                let each = |paths: &[String]| {
                                    paths.iter().map(|p| fill(p, &values)).collect()
                                };
                                (each(&s.directories), each(&s.key))
                            }
                            _ => Default::default(),
                        };
                        let tools = cache.tools();
                        (!tools.is_empty() || !directories.is_empty()).then(|| Folders {
                            tools,
                            directories,
                            key,
                            read_only: false,
                            branch: context.branch.clone(),
                            fallback: None,
                        })
                    }),
                matrix: values,
                allow_failure,
                needs: Vec::new(),
                stage: 0,
                target,
                execution,
                manual: job.manual == Some(true),
                reproducible: job.reproducible == Some(true),
                skip,
                when: (job.when.as_deref().and_then(When::named)).unwrap_or_default(),
                condition: undecided,
            });
        }
        instances.push(mine);
    }
    // The jobs each depends on, those whose matrix makes none left out.
    let depends: Vec<Vec<usize>> = workflow
        .jobs
        .values()
        .map(|job| {
            job.depends_on
                .iter()
                .filter_map(|d| workflow.jobs.get_index_of(d))
                .filter(|&d| !instances[d].is_empty())
                .collect()
        })
        .collect();
    // A job waits for every instance of the jobs it depends on.
    for (mine, depends) in instances.iter().zip(&depends) {
        let needs: Vec<usize> = depends
            .iter()
            .flat_map(|&d| instances[d].iter().copied())
            .collect();
        for &i in mine {
            jobs[i].needs = needs.clone();
        }
    }
    // Stages, in the order of the graph (the workflow was checked: no cycle). The
    // instances of a job have the same: each job is seen once, after those it needs.
    let mut before: Vec<usize> = depends.iter().map(Vec::len).collect();
    let mut after = vec![Vec::new(); depends.len()];
    for (job, depends) in depends.iter().enumerate() {
        for &d in depends {
            after[d].push(job);
        }
    }
    let mut free: Vec<usize> = (0..depends.len()).filter(|&j| before[j] == 0).collect();
    while let Some(job) = free.pop() {
        let firsts = || depends[job].iter().map(|&d| instances[d][0]);
        let stage = firsts().map(|n| jobs[n].stage + 1).max().unwrap_or(0);
        let blocked = firsts()
            .find(|&n| jobs[n].skip.is_some())
            .map(|n| Skip::Dependency(jobs[n].id.clone()));
        for &i in &instances[job] {
            jobs[i].stage = stage;
            // After a failure, or always: what becomes of those before says it then.
            if jobs[i].skip.is_none() && jobs[i].when.is_success() {
                jobs[i].skip = blocked.clone();
            }
        }
        for &next in &after[job] {
            before[next] -= 1;
            if before[next] == 0 {
                free.push(next);
            }
        }
    }
    let count = jobs.iter().map(|j| j.stage + 1).max().unwrap_or(0);
    let mut stages = vec![Vec::new(); count];
    for (i, job) in jobs.iter().enumerate() {
        stages[job.stage].push(i);
    }
    crate::downloads::resolve(&mut jobs, &stages);
    crate::outputs::resolve(&mut jobs, &stages);
    Plan {
        context: context.clone(),
        name: workflow.name.clone(),
        priority: workflow.priority,
        concurrency: workflow
            .concurrency
            .clone()
            .map(|c| crate::model::Concurrency {
                group: group(&c.group, context, &parameters),
                ..c
            }),
        fast_finish: workflow.fast_finish,
        parameters,
        jobs,
        times: BTreeMap::new(),
        stages,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_is_that_of_a_branch_or_of_what_was_given() {
        let source = "parameters:\n  to: staging\npipeline:\n  concurrency: { group: \"deploy ${{ parameters.to }} of ${{branch}}\", limit: 1 }\n  jobs:\n    a:\n      runner: linux\n      steps: [checkout]\n";
        let mut workflow = crate::parse(source).unwrap();
        let group = |workflow: &Workflow, branch: Option<&str>, tag: Option<&str>| {
            let context = Context {
                branch: branch.map(Into::into),
                tag: tag.map(Into::into),
                ..Context::default()
            };
            plan(workflow, &context).concurrency.unwrap().group
        };
        assert_eq!(
            group(&workflow, Some("main"), None),
            "deploy staging of main"
        );
        let given = [("to".to_owned(), "production".to_owned())].into();
        crate::parameters::give(&mut workflow, &given).unwrap();
        assert_eq!(
            group(&workflow, None, Some("v1")),
            "deploy production of v1"
        );
        // What it may not hold is said, never taken as a name.
        for (wrong, told) in [
            ("parameters.where", "`where` is not a parameter (to)"),
            ("matrix.os", "`${{ matrix.os }}`: a group may hold"),
            ("branches", "`${{ branches }}`: a group may hold"),
        ] {
            let found = crate::parse(&source.replace("branch", wrong)).unwrap_err();
            let found = found.problems().join("\n");
            assert!(found.contains(told), "{found}");
        }
    }

    #[test]
    fn a_step_is_told_as_its_workflow_calls_it() {
        let of = |name: &str| {
            crate::parse(&format!(
                "jobs:\n  a:\n    runner: linux\n    matrix:\n      rust: [stable]\n    steps:\n      - run: make\n      - name: {name}\n        run: make check\n"
            ))
        };
        let planned = plan(
            &of("'Check with ${{ matrix.rust }} '").unwrap(),
            &crate::Context::default(),
        );
        let job = &planned.jobs[0];
        assert_eq!(job.step(1), "step 1");
        assert_eq!(job.step(2), "step 2 \"Check with stable\"");
        // Not a step of it.
        assert_eq!(
            (job.step(0), job.step(3)),
            ("step 0".into(), "step 3".into())
        );
        // An agent of before reads it; one of now, a plan of before.
        let json = serde_json::to_value(&job.actions).unwrap();
        assert!(json[0].get("name").is_none(), "{json}");
        assert_eq!(json[1]["name"], "Check with stable");
        let back: Vec<Action> = serde_json::from_value(json).unwrap();
        assert_eq!(back, job.actions);

        for (name, why) in [
            ("''", "step 2: `name` is a text of one line"),
            ("\"a\\nb\"", "step 2: `name` is a text of one line"),
            (
                "Check ${{ github.ref }}",
                "`${{ github.ref }}` is not filled in",
            ),
        ] {
            let e = of(name).unwrap_err().to_string();
            assert!(e.contains(why), "{name}: {e}");
        }
    }

    #[test]
    fn when_reaches_the_agent_and_is_left_out_by_default() {
        let workflow = crate::parse(
            "jobs:\n  a:\n    runner: linux\n    steps:\n      - run: make\n      - run: cat log\n        when: failure\n      - run: rm -rf tmp\n        when: always\n",
        )
        .unwrap();
        let planned = plan(&workflow, &crate::Context::default());
        let json = serde_json::to_value(&planned.jobs[0].actions).unwrap();
        assert!(json[0].get("when").is_none(), "{json}");
        assert_eq!(json[1]["when"], "failure", "{json}");
        let back: Vec<Action> = serde_json::from_value(json).unwrap();
        assert_eq!(back, planned.jobs[0].actions);
        let whens: Vec<When> = back
            .iter()
            .map(|a| match a {
                Action::Run { when, .. } => *when,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(whens, [When::Success, When::Failure, When::Always]);
    }

    #[test]
    fn a_runner_keeps_the_architecture_it_names() {
        let of = |job: &str| {
            let workflow = crate::parse(&format!(
                "jobs:\n  a:\n{job}    steps:\n      - run: make\n"
            ))
            .unwrap();
            plan(&workflow, &crate::Context::default())
                .jobs
                .into_iter()
                .map(|j| (j.os.unwrap_or_default(), j.arch.unwrap_or_default()))
                .collect::<Vec<_>>()
        };
        for (runner, os, arch) in [
            ("macos-arm64", "macos", "arm64"),
            ("macos-x86_64", "macos", "x86_64"),
            ("linux-arm64", "linux", "arm64"),
            ("linux-aarch64", "linux", "arm64"),
            ("linux-amd64", "linux", "x86_64"),
            ("linux-x64", "linux", "x86_64"),
            ("Linux_ARM64", "linux", "arm64"),
            ("linux", "linux", ""),
            ("macos-15", "macos", ""),
            ("ubuntu-24.04", "linux", ""),
            ("{ os: linux, arch: aarch64 }", "linux", "arm64"),
            ("{ os: macos-arm64 }", "macos", "arm64"),
            // Said twice, and not the same: `arch` is the word for it.
            ("{ os: linux-arm64, arch: x64 }", "linux", "x86_64"),
        ] {
            assert_eq!(
                of(&format!("    runner: {runner}\n")),
                [(os.to_owned(), arch.to_owned())],
                "{runner}"
            );
        }
        // From a matrix, read once its values are there.
        let two = [
            ("linux".to_owned(), "arm64".to_owned()),
            ("macos".to_owned(), "x86_64".to_owned()),
        ];
        assert_eq!(
            of(
                "    runner: '${{ matrix.on }}'\n    matrix:\n      on: [linux-arm64, macos-x86_64]\n"
            ),
            two
        );
        assert_eq!(
            of("    runner: 'linux-${{ matrix.arch }}'\n    matrix:\n      arch: [arm64, amd64]\n"),
            [two[0].clone(), ("linux".to_owned(), "x86_64".to_owned())]
        );
    }

    #[test]
    fn tools_are_named_alone_in_a_list_or_beside_the_other_fields() {
        let planned = |cache: &str| {
            let text = format!(
                "jobs:\n  a:\n    runner: linux\n    cache: {cache}\n    steps:\n      - run: 'true'\n"
            );
            crate::parse(&text).map(|w| plan(&w, &crate::Context::default()).jobs[0].clone())
        };
        let one = planned("cargo").unwrap();
        // Its steps run each time: no result is reused.
        assert_eq!(one.cache, None);
        let json = serde_json::to_value(&one).unwrap();
        let folders = serde_json::json!({ "tools": ["cargo"], "directories": [], "key": [] });
        assert_eq!(json["folders"], folders);
        assert_eq!(serde_json::from_value::<PlannedJob>(json).unwrap(), one);
        let two = planned("[cargo, npm, cargo]").unwrap().folders.unwrap();
        assert_eq!(two.tools, ["cargo", "npm"]);
        let all = "{ tools: [swift], directories: [out], key: [v], inputs: ['src/**'] }";
        let all = planned(all).unwrap();
        assert_eq!(all.cache.unwrap().inputs, ["src/**"]);
        let folders = all.folders.unwrap();
        assert_eq!(folders.tools, ["swift"]);
        assert_eq!(
            (folders.directories, folders.key),
            (vec!["out".into()], vec!["v".into()])
        );
        // Each job of a matrix has those of its values.
        let of = "[{ run: make }]\n    matrix: { of: [api, web/app] }\n    cache:\n      inputs: ['${{ matrix.of }}/**']\n      directories: ['${{ matrix.of }}/out']\n      key: ['${{ matrix.of }}/lock']";
        let source = format!("jobs:\n  a:\n    runner: linux\n    steps: {of}\n");
        let both = plan(&crate::parse(&source).unwrap(), &Context::default()).jobs;
        for (job, of) in both.iter().zip(["api", "web/app"]) {
            let folders = job.folders.as_ref().unwrap();
            assert_eq!(job.cache.as_ref().unwrap().inputs, [format!("{of}/**")]);
            assert_eq!(folders.directories, [format!("{of}/out")]);
            assert_eq!(folders.key, [format!("{of}/lock")]);
        }
        assert_eq!(both.len(), 2);
        // The key of a tool may have more files, without any folder.
        assert!(planned("{ tools: [cargo], key: [rust-toolchain.toml] }").is_ok());
        // A plan made before there were tools.
        let before = r#"{ "directories": ["target"], "key": [] }"#;
        assert!(
            serde_json::from_str::<Folders>(before)
                .unwrap()
                .tools
                .is_empty()
        );

        for cache in ["bazel", "[cargo, bazel]", "{ tools: [bazel] }"] {
            let error = planned(cache).unwrap_err().to_string();
            assert!(
                error.contains(
                    "job `a`: cache: no tool `bazel`: those known are cargo, npm, pnpm, yarn, python, maven, gradle, swift, rythme, go, bundler, composer, nuget, bun"
                ),
                "{error}"
            );
        }
        for cache in ["{ tools: cargo }", "3"] {
            let error = planned(cache).unwrap_err().to_string();
            assert!(error.contains("a list of them ([cargo, npm])"), "{error}");
        }
        let error = planned("[]").unwrap_err().to_string();
        assert!(error.contains("cache: the list names no tool"), "{error}");
    }

    #[test]
    fn the_labels_of_a_runner_are_the_tags_its_machine_needs() {
        let workflow = crate::parse(
            "jobs:\n  train:\n    runner: { os: linux, labels: [gpu, 'cuda-${{ matrix.cuda }}', gpu] }\n    matrix:\n      cuda: ['12']\n    steps:\n      - run: nvidia-smi\n  lint:\n    runner: linux\n    steps:\n      - run: make lint\n",
        )
        .unwrap();
        let planned = plan(&workflow, &crate::Context::default());
        let train = planned.jobs.iter().find(|j| j.job == "train").unwrap();
        assert_eq!(train.labels, ["gpu", "cuda-12"]);
        assert_eq!(train.target, "linux · gpu · cuda-12");
        assert_eq!(train.os.as_deref(), Some("linux"));
        let lint = planned.jobs.iter().find(|j| j.job == "lint").unwrap();
        assert!(lint.labels.is_empty());
        // No operating system: a tag.
        for (runner, os, labels) in [
            ("runner: gpu", None, &["gpu"][..]),
            ("runner: ubuntu-24.04", Some("linux"), &[]),
            (
                "runner: { os: freebsd, labels: [big] }",
                None,
                &["freebsd", "big"],
            ),
            ("machine: { os: linux, pool: macs }", Some("linux"), &[]),
        ] {
            let text = format!("jobs:\n  a:\n    {runner}\n    steps:\n      - run: make\n");
            let job = plan(&crate::parse(&text).unwrap(), &Context::default())
                .jobs
                .remove(0);
            assert_eq!(
                (job.os.as_deref(), &job.labels[..]),
                (
                    os,
                    &labels.iter().map(|l| l.to_string()).collect::<Vec<_>>()[..]
                ),
                "{runner}"
            );
        }
        // Kept as JSON without them when there are none, and read back.
        let json = serde_json::to_value(lint).unwrap();
        assert!(json.get("labels").is_none(), "{json}");
        let back: PlannedJob =
            serde_json::from_value(serde_json::to_value(train).unwrap()).unwrap();
        assert_eq!(back.labels, train.labels);
    }
}
