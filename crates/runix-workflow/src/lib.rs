//! RUNIX workflows: the YAML format a project describes its pipeline with, the checks
//! made when it is read, and its plan, a DAG of jobs in stages.
//!
//! ```
//! let workflow = runix_workflow::parse(r#"
//! jobs:
//!   lint:
//!     runner: linux
//!     steps:
//!       - run: cargo clippy
//!   test:
//!     runner: linux
//!     depends_on: [lint]
//!     steps:
//!       - run: cargo test
//! "#).unwrap();
//! let plan = runix_workflow::plan(&workflow, &runix_workflow::Context::default());
//! assert_eq!(plan.stages.len(), 2);
//! ```

pub mod condition;
pub mod cron;
mod downloads;
mod filled;
pub mod include;
pub mod languages;
pub mod model;
pub mod outputs;
pub mod parameters;
mod plan;
pub mod shards;
mod size;
mod templates;
pub mod trigger;
pub mod units;

use std::collections::HashSet;
use std::fmt;

use indexmap::IndexMap;

pub use condition::Context;
pub use model::{Execution, Job, Step};
pub use model::{Priority, RetryReason};
pub use plan::{
    Action, CacheRule, FEDERATED_WORKFLOW, Folders, Mount, Plan, PlannedJob, PlannedService,
    RetryPolicy, Skip, When, normalize_arch, plan, step_told,
};
pub use trigger::{GitEvent, starts};

/// The workflow format this version of RUNIX reads.
pub const VERSION: u32 = 1;

/// A workflow that was read and checked: every job exists, the graph has no cycle, and
/// every value is understood.
#[derive(Clone, Debug, PartialEq)]
pub struct Workflow {
    pub version: u32,
    pub project: Option<String>,
    pub name: String,
    pub trigger: Option<model::Trigger>,
    pub concurrency: Option<model::Concurrency>,
    /// Its jobs before those of pipelines of a lower priority.
    pub priority: model::Priority,
    /// It ends once its jobs that must pass are done: those allowed to fail that still
    /// run are cancelled.
    pub fast_finish: bool,
    /// What whoever starts it may give, and their values ([`parameters::give`]).
    pub parameters: IndexMap<String, parameters::Parameter>,
    pub jobs: IndexMap<String, Job>,
}

/// Why a workflow cannot be used.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The file is not valid YAML, or does not have the shape of a workflow.
    Syntax(String),
    /// The file is read, but some of it is wrong: every problem, not only the first.
    Invalid(Vec<String>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax(message) => write!(f, "{message}"),
            Error::Invalid(problems) => f.write_str(&problems.join("\n")),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// Every problem, one per line.
    pub fn problems(&self) -> Vec<String> {
        match self {
            Error::Syntax(message) => vec![message.clone()],
            Error::Invalid(problems) => problems.clone(),
        }
    }
}

/// Reads and checks a workflow: its text, or that and those of the files it includes
/// ([`include::bundle`]).
pub fn parse(source: &str) -> Result<Workflow, Error> {
    let document = include::document(source)?;
    let mut problems = Vec::new();

    let version = match &document.version {
        None => VERSION,
        Some(value) => match value.to_string().parse::<u32>() {
            Ok(VERSION) => VERSION,
            _ => {
                problems.push(format!(
                    "version {value} is not supported: this RUNIX reads version {VERSION}"
                ));
                VERSION
            }
        },
    };
    let top_fast_finish = document.fast_finish;
    let top_env = document.env;
    let mut written = document.parameters;
    let (name, trigger, concurrency, priority, fast_finish, env, mut jobs) = match (
        document.pipeline,
        document.jobs,
    ) {
        (Some(_), Some(_)) => {
            return Err(Error::Invalid(vec![
                "jobs are declared twice: under `pipeline:` and at the top of the file".into(),
            ]));
        }
        (Some(mut pipeline), None) => {
            if !pipeline.parameters.is_empty() {
                if !written.is_empty() {
                    problems.push(
                        "parameters are declared twice: under `pipeline:` and at the top of the file"
                            .into(),
                    );
                }
                written = std::mem::take(&mut pipeline.parameters);
            }
            (
                pipeline.name.or(document.name),
                pipeline.trigger,
                pipeline.concurrency,
                pipeline.priority.unwrap_or_default(),
                pipeline.fast_finish.or(top_fast_finish).unwrap_or(false),
                if pipeline.env.is_empty() {
                    top_env
                } else {
                    if !top_env.is_empty() {
                        problems.push(
                            "variables are declared twice: under `pipeline:` and at the top of the file"
                                .into(),
                        );
                    }
                    pipeline.env
                },
                pipeline.jobs,
            )
        }
        (None, Some(jobs)) => (
            document.name,
            None,
            None,
            Default::default(),
            top_fast_finish.unwrap_or(false),
            top_env,
            jobs,
        ),
        (None, None) => (
            document.name,
            None,
            None,
            Default::default(),
            false,
            top_env,
            IndexMap::new(),
        ),
    };
    let mut copied = size::Copied::default();
    // The variables of the defaults go under those of the workflow.
    let mut defaults = document.defaults;
    let usual = (defaults.as_mut()).map_or_else(IndexMap::new, |d| std::mem::take(&mut d.env));
    templates::extend(
        &mut jobs,
        &document.templates,
        defaults.as_deref(),
        &mut copied,
        &mut problems,
    )?;
    for (id, job) in &mut jobs {
        if let Err(e) = shards::lay_out(job) {
            problems.push(format!("job `{id}`: {e}"));
        }
    }
    // The variables of the workflow go to every job, under those it declares itself.
    let workflow = env;
    let mut both = usual;
    both.extend(workflow.clone());
    for job in jobs.values_mut() {
        let env = if job.defaults == Some(false) {
            &workflow
        } else {
            &both
        };
        if !copied.fits(env) {
            return Err(Error::Invalid(vec![size::too_long()]));
        }
        let own = std::mem::take(&mut job.env);
        job.env = env.clone();
        job.env.extend(own);
    }
    let parameters = parameters::read(written, trigger.as_ref(), &mut problems);
    let workflow = Workflow {
        version,
        project: document.project,
        name: name.unwrap_or_else(|| "main".to_owned()),
        trigger,
        concurrency,
        priority,
        fast_finish,
        parameters,
        jobs,
    };
    check(&workflow, &mut problems);
    if let Some(trigger) = &workflow.trigger {
        trigger::check(trigger, &mut problems);
    }
    // The artifacts its jobs download are told apart once its matrices are laid out.
    let downloads = |job: &Job| job.steps.iter().any(|s| matches!(s, Step::Download(_)));
    // And so are the names of what they give one another.
    let gives = |job: &Job| {
        let tests = |c: &String| c.contains("outputs.");
        !job.outputs.is_empty() || job.condition.as_ref().is_some_and(tests)
    };
    if problems.is_empty() && workflow.jobs.values().any(|j| downloads(j) || gives(j)) {
        let jobs = plan::plan(&workflow, &Context::default()).jobs;
        problems = downloads::check(&jobs);
        problems.extend(outputs::check(&jobs));
    }
    if problems.is_empty() {
        Ok(workflow)
    } else {
        Err(Error::Invalid(problems))
    }
}

/// What is wrong with the volumes of a container.
fn volumes(named: &IndexMap<String, model::Volume>) -> Vec<String> {
    let mut problems = Vec::new();
    let mut taken: Vec<(&str, &str)> = Vec::new();
    for (name, volume) in named {
        let of = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || name.len() > 32 || !name.chars().all(of) {
            problems.push(format!(
                "volume `{name}`: its name has lowercase letters, digits and `-`, 32 at most (a folder of the machine cannot be given)"
            ));
        }
        let path = volume.path();
        let part = |p: &str| {
            !matches!(p, "" | "." | "..")
                && (p.chars()).all(|c| c.is_ascii_alphanumeric() || "._-+@".contains(c))
        };
        let parts: Vec<&str> = path
            .strip_prefix('/')
            .unwrap_or_default()
            .split('/')
            .collect();
        if !parts.iter().all(|p| part(p)) {
            problems.push(format!(
                "volume `{name}`: `{path}` is not a path from the root of the container (`/srv/data`: letters, digits, `.`, `_`, `-`, `+` and `@`)"
            ));
            continue;
        }
        if ["proc", "sys", "dev", "workspace"].contains(&parts[0]) {
            problems.push(format!(
                "volume `{name}`: `/{}` is not the place of a volume",
                parts[0]
            ));
        }
        if let Some((other, _)) = taken.iter().find(|(_, p)| *p == path) {
            problems.push(format!(
                "volume `{name}`: `{path}` is already that of `{other}`"
            ));
        }
        taken.push((name, path));
    }
    problems
}

/// Every `${{ matrix.NAME }}` of a text.
pub(crate) fn matrix_references(text: &str) -> Vec<String> {
    references(text, "matrix.")
}

/// Every NAME of the `${{ PREFIX.NAME }}` of a text.
pub(crate) fn references(text: &str, prefix: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${{") {
        let after = &rest[start + 3..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let inner = after[..end].trim();
        if let Some(name) = inner.strip_prefix(prefix) {
            found.push(name.trim().to_owned());
        }
        rest = &after[end + 2..];
    }
    found
}

/// Why a variable cannot have that name.
pub(crate) fn named(name: &str) -> Result<(), &'static str> {
    let mut chars = name.chars();
    let ok = matches!(chars.next(), Some('A'..='Z' | 'a'..='z' | '_'))
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        Err("a name of letters, digits and `_`, not starting with a digit")
    } else if name.to_ascii_uppercase().starts_with("RUNIX") {
        Err("the names starting with RUNIX are those RUNIX gives")
    } else if name == "PATH" {
        Err("RUNIX sets it (its `toolchains:` come first in it)")
    } else {
        Ok(())
    }
}

/// The texts of a job where `${{ matrix.* }}` and `${{ parameters.* }}` may appear.
pub(crate) fn job_texts(job: &Job) -> Vec<&str> {
    let mut texts = Vec::new();
    match &job.runner {
        Some(model::Runner::Label(label)) => texts.push(label.as_str()),
        Some(model::Runner::Spec(spec)) => {
            texts.push(spec.os.as_str());
            texts.extend(spec.arch.as_deref());
            texts.extend(spec.labels.iter().map(String::as_str));
        }
        None => {}
    }
    if let Some(container) = &job.container {
        texts.push(container.image());
    }
    texts.extend(job.env.values().filter_map(|v| match v {
        model::Scalar::Text(t) => Some(t.as_str()),
        _ => None,
    }));
    texts.extend(job.outputs.iter().map(String::as_str));
    texts.extend(job.toolchains.values().filter_map(|v| match v {
        model::Scalar::Text(t) => Some(t.as_str()),
        _ => None,
    }));
    for service in job.services.values() {
        texts.push(&service.image);
        texts.extend(service.ready.as_deref());
        texts.extend(service.env.values().filter_map(|v| match v {
            model::Scalar::Text(t) => Some(t.as_str()),
            _ => None,
        }));
    }
    if let Some(machine) = &job.machine {
        texts.push(machine.os.as_str());
        texts.extend(machine.pool.as_deref());
        texts.extend(machine.architecture.as_deref());
    }
    if let Some(model::Cache::Spec(cache)) = &job.cache {
        let inputs = cache.inputs.iter().flatten();
        texts.extend(
            inputs
                .chain(&cache.directories)
                .chain(&cache.key)
                .map(String::as_str),
        );
    }
    for step in &job.steps {
        match step {
            Step::Action(action) => texts.push(action),
            Step::Run(run) => {
                texts.push(&run.run);
                texts.extend(run.name.as_deref());
                texts.extend(run.with.values().filter_map(|v| match v {
                    model::Scalar::Text(t) => Some(t.as_str()),
                    _ => None,
                }));
            }
            Step::Artifact(a) => {
                texts.push(&a.artifact.upload);
                texts.push(&a.artifact.name);
            }
            Step::Download(d) => {
                texts.push(&d.artifact.download);
                texts.extend(d.artifact.from.as_deref());
                texts.extend(d.artifact.to.as_deref());
            }
            Step::Tests(t) => {
                texts.push(&t.tests);
                texts.extend(t.artifact.as_deref());
            }
            Step::Coverage(c) => texts.push(&c.coverage),
            Step::Sarif(s) => texts.push(&s.sarif),
            Step::Mutants(m) => texts.push(&m.mutants),
            Step::Measures(m) => texts.push(&m.measures),
            Step::Split(s) => {
                texts.extend(s.split.files.iter().map(String::as_str));
                texts.extend(s.split.names.as_deref());
                texts.push(&s.split.to);
            }
            Step::Federate(f) => {
                texts.push(&f.federate.peer);
                texts.extend(f.federate.workflow.as_deref());
                texts.extend(f.federate.branch.as_deref());
                texts.extend(f.federate.event.as_deref());
                texts.extend(f.federate.artifacts.iter().map(String::as_str));
            }
            Step::Plugin(p) => {
                texts.push(&p.plugin);
                texts.extend(p.with.values().filter_map(|v| match v {
                    model::Scalar::Text(t) => Some(t.as_str()),
                    _ => None,
                }));
            }
            Step::Unknown(_) => {}
        }
    }
    texts
}

/// How each step that is not an action is written: what to say of one that has a key too
/// many, or lacks one.
const WRITTEN: [(&str, &str); 9] = [
    (
        "run",
        "`run: COMMAND`, with `name`, `with` and `when` when needed; a command that is only `true` or a number is given between quotes: `run: \"true\"`",
    ),
    (
        "artifact",
        "`artifact: { upload: FILE_OR_FOLDER, name: NAME }`, with `expire_in` and `when` when needed, or `artifact: { download: NAME }`, with `from` and `to` when needed",
    ),
    (
        "tests",
        "`tests: REPORT`, with `artifact: NAME` when needed",
    ),
    (
        "coverage",
        "`coverage: REPORT`, with `at_least` when needed",
    ),
    ("sarif", "`sarif: REPORT`, with `fail_on` when needed"),
    ("mutants", "`mutants: REPORT`, with `at_least` when needed"),
    (
        "measures",
        "`measures: REPORT`, with `worse_by` when needed",
    ),
    (
        "plugin",
        "`plugin: NAME@VERSION`, with `name` and `with` when needed",
    ),
    (
        "federate",
        "`federate: { peer: NAME }`, with `workflow`, `branch`, `event` and `artifacts` when needed",
    ),
];

/// How serious the finding of an analysis can be.
const SEVERITIES: [&str; 4] = ["critical", "high", "medium", "low"];

/// The built-in actions a step can name.
pub const ACTIONS: [&str; 1] = ["checkout"];

/// The largest number of jobs one matrix may produce.
pub const MAX_MATRIX: usize = 256;

/// The most names a matrix may have (its axes, and those of the combinations it includes),
/// and the most lines in each of its `include`, `exclude` and `allow_failures`.
pub const MAX_AXES: usize = 64;
pub const MAX_COMBINATIONS: usize = 1024;

/// The largest number of jobs a workflow may make, every combination of its matrices
/// counted, those they exclude too.
pub const MAX_JOBS: usize = 20_000;

/// The largest number of dependencies between them: a matrix of 256 that needs another of
/// 256 makes 65,536.
pub const MAX_LINKS: usize = 1_000_000;

/// The most its jobs may hold, in bytes, once each has what its templates, the variables
/// of the workflow and its matrix give it.
pub const MAX_TEXT: usize = 64 << 20;

/// The system a job runs on, when its `runner` or its `machine` names one.
fn target_os(job: &model::Job) -> Option<String> {
    let target = match (&job.runner, &job.machine) {
        (Some(model::Runner::Label(label)), _) => label.as_str(),
        (Some(model::Runner::Spec(spec)), _) => spec.os.as_str(),
        (None, Some(machine)) => machine.os.as_str(),
        _ => return None,
    };
    plan::os_of(target)
}

fn check(workflow: &Workflow, problems: &mut Vec<String>) {
    if workflow.jobs.is_empty() {
        problems.push("the workflow has no job".to_owned());
        return;
    }
    if let Some(c) = &workflow.concurrency {
        if c.group.trim().is_empty() {
            problems.push("concurrency: the group needs a name".to_owned());
        }
        if c.limit == 0 {
            problems.push("concurrency: the limit must be at least 1".to_owned());
        }
        for name in references(&c.group, "") {
            match name.strip_prefix(parameters::PREFIX) {
                Some(name) if workflow.parameters.contains_key(name) => {}
                Some(name) => problems.push(format!(
                    "concurrency: {}",
                    parameters::unknown(name, &workflow.parameters)
                )),
                None if name == "branch" => {}
                None => problems.push(format!(
                    "concurrency: `${{{{ {name} }}}}`: a group may hold `${{{{ branch }}}}` and `${{{{ parameters.NAME }}}}`"
                )),
            }
        }
    }
    let mut made: usize = 0;
    for (id, job) in &workflow.jobs {
        // Before anything is made of its matrix, with those of the jobs before it.
        made = made.saturating_add(match &job.matrix {
            Some(matrix) => size::combinations(matrix)
                .saturating_add(matrix.include.len())
                .clamp(1, MAX_MATRIX),
            None => 1,
        });
        if made > MAX_JOBS {
            problems.push(format!("the workflow makes more than {MAX_JOBS} jobs"));
            return;
        }
        let mut say = |message: String| problems.push(format!("job `{id}`: {message}"));
        for name in (job.secrets.iter()).chain(job.signing.iter().flat_map(|s| s.secrets())) {
            let mut chars = name.chars();
            let ok = matches!(chars.next(), Some('A'..='Z' | '_'))
                && chars.all(|c| matches!(c, 'A'..='Z' | '0'..='9' | '_'))
                && !name.starts_with("RUNIX");
            if !ok {
                say(format!(
                    "secret `{name}`: a name in capitals, digits and `_`, not starting with RUNIX"
                ));
            }
        }
        if let Some(signing) = &job.signing {
            if job.container.is_some() || target_os(job).as_deref() != Some("macos") {
                say("signing: only a job on a Mac signs for Apple (`runner: macos`), out of a container".into());
            }
            let mut names: Vec<&String> = signing.secrets().collect();
            for name in &names {
                if job.secrets.contains(name) {
                    say(format!(
                        "signing: `{name}` is in its `secrets` too: RUNIX reads it, its steps have no use for it"
                    ));
                }
            }
            names.sort();
            if names.windows(2).any(|w| w[0] == w[1]) {
                say("signing: a secret is named twice".into());
            }
        }
        for name in job.env.keys() {
            if let Err(why) = named(name) {
                say(format!("variable `{name}`: {why}"));
            } else if job.secrets.contains(name)
                || job.signing.iter().any(|s| s.secrets().any(|n| n == name))
            {
                say(format!("`{name}` is both a variable and a secret"));
            }
        }
        if matches!(&job.cache, Some(model::Cache::Tools(tools)) if tools.is_empty()) {
            say("cache: the list names no tool".into());
        }
        for tool in job.cache.iter().flat_map(model::Cache::tools) {
            if !model::CACHED_TOOLS.contains(&tool.as_str()) {
                say(format!(
                    "cache: no tool `{tool}`: those known are {}",
                    model::CACHED_TOOLS.join(", ")
                ));
            }
        }
        if let Some(model::Cache::Spec(spec)) = &job.cache {
            // Each as every job of the matrix has it: a value is a part of a path, or
            // several (`services/api`), and `..` is not one.
            let combos: Vec<_> = (job.matrix.as_ref())
                .filter(|m| size::combinations(m) <= MAX_MATRIX && m.include.len() <= MAX_MATRIX)
                .map(plan::combinations)
                .unwrap_or_default();
            let named = spec.inputs.iter().flatten();
            let named = named.chain(&spec.directories).chain(&spec.key);
            if named.filter(|t| t.contains("${{")).count() > MAX_MATRIX {
                say(format!(
                    "cache: more than {MAX_MATRIX} of its paths have a value of the matrix"
                ));
                continue;
            }
            let each = |text: &String| -> std::collections::BTreeSet<String> {
                if text.contains("${{") {
                    combos.iter().map(|c| plan::fill(text, c)).collect()
                } else {
                    [text.clone()].into()
                }
            };
            for pattern in spec.inputs.iter().flatten().flat_map(each) {
                if let Err(e) = trigger::glob(&pattern) {
                    say(format!("cache: {e}"));
                }
            }
            // Paths inside the workspace, never out of it.
            let inside = |path: &str| {
                let p = std::path::Path::new(path.trim());
                !path.trim().is_empty()
                    && !path.trim().starts_with('~')
                    && p.components().all(|c| {
                        matches!(
                            c,
                            std::path::Component::Normal(_) | std::path::Component::CurDir
                        )
                    })
                    && p.components()
                        .any(|c| matches!(c, std::path::Component::Normal(_)))
            };
            for dir in spec.directories.iter().flat_map(each) {
                if !inside(&dir) {
                    say(format!(
                        "cache: directories: `{dir}` is not a folder of the workspace (a relative path, without `..`)"
                    ));
                }
            }
            for file in spec.key.iter().flat_map(each) {
                if !inside(&file) {
                    say(format!(
                        "cache: key: `{file}` is not a file of the project (a relative path, without `..`)"
                    ));
                }
            }
            if spec.directories.is_empty() && spec.tools.is_empty() && !spec.key.is_empty() {
                say("cache: key: names the content of `directories`, which are missing".into());
            }
        }
        if id.is_empty()
            || id.len() > 64
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            say("a job name uses letters, digits, `-` and `_` (64 at most)".to_owned());
        }
        match (&job.runner, &job.machine) {
            (None, None) => say("say where it runs, with `runner:` or `machine:`".to_owned()),
            (Some(_), Some(_)) => say("use `runner:` or `machine:`, not both".to_owned()),
            _ => {}
        }
        if let Some(model::Runner::Spec(spec)) = &job.runner {
            for label in &spec.labels {
                // `${{ matrix.* }}` is filled in later: the text around it is checked.
                let mut bare = label.trim().to_owned();
                while let (Some(start), Some(end)) = (bare.find("${{"), bare.find("}}")) {
                    if end < start {
                        break;
                    }
                    bare.replace_range(start..end + 2, "x");
                }
                let tag = !bare.is_empty()
                    && bare.len() <= 64
                    && bare
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'));
                if !tag {
                    say(format!(
                        "runner: `{label}` is not a tag (letters, digits, `.`, `_`, `-` and `:`, 64 at most)"
                    ));
                }
            }
        }
        if job.steps.is_empty() {
            say("it has no step".to_owned());
        }
        if let Some(container) = &job.container {
            let image = container.image().trim();
            // `${{ matrix.* }}` has spaces of its own: the name around it has none.
            let mut bare = image.to_owned();
            while let (Some(start), Some(end)) = (bare.find("${{"), bare.find("}}")) {
                if end < start {
                    break;
                }
                bare.replace_range(start..end + 2, "x");
            }
            if image.is_empty() || image.starts_with('-') || bare.contains(char::is_whitespace) {
                say(format!("container: `{image}` is not an image name"));
            }
            for problem in container.volumes().into_iter().flat_map(volumes) {
                say(format!("container: {problem}"));
            }
            let os = match (&job.runner, &job.machine) {
                (Some(model::Runner::Label(label)), _) => Some(label.as_str()),
                (Some(model::Runner::Spec(spec)), _) => Some(spec.os.as_str()),
                (None, Some(machine)) => Some(machine.os.as_str()),
                _ => None,
            };
            if let Some(os) = os
                && (os.starts_with("mac") || os.starts_with("windows") || os == "darwin")
            {
                say(format!(
                    "container: a container runs Linux, not {os} (a Mac job needs the Mac runner)"
                ));
            }
        }
        for (language, version) in &job.toolchains {
            if !model::TOOLCHAINS.contains(&language.as_str()) {
                say(format!(
                    "toolchains: no `{language}`: RUNIX installs {}",
                    model::TOOLCHAINS.join(", ")
                ));
            }
            match version {
                model::Scalar::Text(t) if t.trim().is_empty() => {
                    say(format!("toolchains: `{language}` has no version"));
                }
                model::Scalar::Bool(_) => say(format!(
                    "toolchains: `{language}` wants a version (`22`, `\"1.23\"`, `lts`, `latest`)"
                )),
                _ => {}
            }
        }
        if let Some(shell) = &job.shell {
            if !model::SHELLS.contains(&shell.as_str()) {
                say(format!(
                    "shell: no `{shell}`: the steps run in {}",
                    model::SHELLS.join(", ")
                ));
            } else if job.container.is_some() && !matches!(shell.as_str(), "sh" | "bash") {
                say(format!(
                    "shell: a container runs `sh` or `bash`, not `{shell}`"
                ));
            } else if matches!(shell.as_str(), "cmd" | "powershell")
                && let Some(os) = target_os(job)
                && os != "windows"
            {
                say(format!(
                    "shell: `{shell}` is a shell of Windows, not of {os}"
                ));
            }
        }
        if !job.toolchains.is_empty() && job.container.is_some() {
            say(
                "toolchains: a container brings its own tools (use an image that has them)"
                    .to_owned(),
            );
        }
        // Its services are on a network, and its own is cut: a container cannot join
        // theirs, and what they publish on the machine is out of its reach. But on a Mac,
        // which leaves a job its loopback.
        if !job.services.is_empty()
            && (job.container.is_some() || target_os(job).as_deref() != Some("macos"))
            && let Some(network) = job.resources.as_ref().and_then(|r| r.network)
            && let Some(network) = network.cut()
        {
            say(format!(
                "services: a job with `network: {network}` cannot reach them (leave out its `network`, or its `services`)"
            ));
        }
        for (name, service) in &job.services {
            let mut say = |m: String| say(format!("service `{name}`: {m}"));
            volumes(&service.volumes).into_iter().for_each(&mut say);
            if name.is_empty()
                || name.len() > 32
                || !name.starts_with(|c: char| c.is_ascii_lowercase())
                || !name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                say(
                    "a name in lowercase letters, digits and `-`, from a letter (32 at most)"
                        .into(),
                );
            }
            let image = service.image.trim();
            if image.is_empty() {
                say("its image is needed".into());
            } else if image.starts_with('-')
                || !image.contains("${{") && image.contains(char::is_whitespace)
            {
                say(format!("`{image}` is not an image name"));
            }
            if service.ports.contains(&0) {
                say("a port from 1 to 65535".into());
            }
            // `discovery.type` of Elasticsearch: no shell reads them.
            for key in service.env.keys() {
                let mut chars = key.chars();
                let ok = matches!(chars.next(), Some('A'..='Z' | 'a'..='z' | '_'))
                    && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
                if !ok {
                    say(format!("env `{key}`: letters, digits, `_`, `.` and `-`"));
                }
            }
            if service
                .ready
                .as_deref()
                .is_some_and(|r| r.trim().is_empty())
            {
                say("ready: the command is empty".into());
            }
            if let Some(text) = &service.timeout {
                match units::parse_duration(text) {
                    Err(e) => say(format!("timeout: {e}")),
                    Ok(0) => say(format!("timeout: `{text}` is no time at all")),
                    Ok(_) => {}
                }
            }
        }
        // Its second build is made by the server alone, of the same source: what it could
        // not have twice is refused.
        if job.reproducible == Some(true) {
            if !job.secrets.is_empty() || job.signing.is_some() {
                say("reproducible: a job with secrets is not built again: build in this job, and use the secrets in one that needs it".into());
            }
            if job.manual == Some(true) {
                say("reproducible: a manual job waits for someone, its second build would too: build in this job, approve in one that needs it".into());
            }
            if job.steps.iter().any(|s| matches!(s, Step::Federate(_))) {
                say(
                    "reproducible: a `federate` step runs elsewhere, it is not built again here"
                        .into(),
                );
            }
        }
        for (index, step) in job.steps.iter().enumerate() {
            let n = index + 1;
            match step {
                Step::Action(action) if !ACTIONS.contains(&action.as_str()) => say(format!(
                    "step {n}: unknown action `{action}` (built-in: {})",
                    ACTIONS.join(", ")
                )),
                Step::Run(run) if run.run.trim().is_empty() => {
                    say(format!("step {n}: `run` is empty"));
                }
                Step::Run(run)
                    if run
                        .name
                        .as_deref()
                        .is_some_and(|t| t.trim().is_empty() || t.contains(char::is_control)) =>
                {
                    say(format!("step {n}: `name` is a text of one line"));
                }
                Step::Run(run)
                    if run
                        .when
                        .as_deref()
                        .is_some_and(|w| plan::When::named(w).is_none()) =>
                {
                    say(format!(
                        "step {n}: when: `{}` is not {}",
                        run.when.as_deref().unwrap_or_default(),
                        plan::When::NAMES.join(", ")
                    ));
                }
                Step::Artifact(a)
                    if a.artifact
                        .when
                        .as_deref()
                        .is_some_and(|w| plan::When::named(w).is_none()) =>
                {
                    say(format!(
                        "step {n}: when: `{}` is not {}",
                        a.artifact.when.as_deref().unwrap_or_default(),
                        plan::When::NAMES.join(", ")
                    ));
                }
                Step::Artifact(a) if a.artifact.expire_in.is_some() => {
                    let text = a.artifact.expire_in.as_deref().unwrap_or_default();
                    match units::parse_duration(text) {
                        Err(e) => say(format!("step {n}: expire_in: {e}")),
                        Ok(0) => say(format!("step {n}: expire_in: `{text}` is no time at all")),
                        Ok(_) => {}
                    }
                }
                Step::Download(d) => {
                    let d = &d.artifact;
                    if d.download.trim().is_empty() {
                        say(format!("step {n}: download: the name of an artifact"));
                    }
                    let to = d.to.as_deref().unwrap_or(&d.download);
                    if to.trim().is_empty()
                        || to.starts_with(['/', '\\'])
                        || to.contains(char::is_control)
                        || to.split(['/', '\\']).any(|p| p == ".." || p.ends_with(':'))
                    {
                        say(match &d.to {
                            Some(_) => format!(
                                "step {n}: to: a folder inside the working directory, not `{to}`"
                            ),
                            None => format!(
                                "step {n}: download: `{to}` cannot be the name of a folder: say where its files go with `to:`"
                            ),
                        });
                    }
                }
                Step::Tests(t) if t.artifact.as_deref().is_some_and(|a| a.trim().is_empty()) => {
                    say(format!(
                        "step {n}: `artifact` of `tests` is empty: the name of the artifact the reports are kept in"
                    ));
                }
                Step::Tests(t)
                    if t.tests.trim().is_empty()
                        || t.tests.starts_with('/')
                        || t.tests.split('/').any(|p| p == "..") =>
                {
                    say(format!(
                        "step {n}: `tests` is a path inside the working directory, not `{}`",
                        t.tests
                    ));
                }
                Step::Coverage(c)
                    if c.coverage.trim().is_empty()
                        || c.coverage.starts_with('/')
                        || c.coverage.split('/').any(|p| p == "..") =>
                {
                    say(format!(
                        "step {n}: `coverage` is a path inside the working directory, not `{}`",
                        c.coverage
                    ));
                }
                Step::Coverage(c) if c.at_least.is_some_and(|percent| percent > 100) => {
                    say(format!(
                        "step {n}: `at_least` is a share of the lines, from 0 to 100"
                    ));
                }
                Step::Coverage(c) if c.at_least.is_some() && job.parallel.is_some() => {
                    say(format!(
                        "step {n}: `at_least` in a `parallel` job: each part covers only the lines its tests run (`runix policy set --min-coverage` is for the parts together)"
                    ));
                }
                Step::Sarif(s)
                    if s.sarif.trim().is_empty()
                        || s.sarif.starts_with('/')
                        || s.sarif.split('/').any(|p| p == "..") =>
                {
                    say(format!(
                        "step {n}: `sarif` is a path inside the working directory, not `{}`",
                        s.sarif
                    ));
                }
                Step::Sarif(s)
                    if (s.fail_on.as_deref()).is_some_and(|l| !SEVERITIES.contains(&l)) =>
                {
                    say(format!(
                        "step {n}: `fail_on` is one of {}, not `{}`",
                        SEVERITIES.join(", "),
                        s.fail_on.as_deref().unwrap_or_default()
                    ));
                }
                Step::Mutants(m)
                    if m.mutants.trim().is_empty()
                        || m.mutants.starts_with('/')
                        || m.mutants.split('/').any(|p| p == "..") =>
                {
                    say(format!(
                        "step {n}: `mutants` is a path inside the working directory, not `{}`",
                        m.mutants
                    ));
                }
                Step::Mutants(m) if m.at_least.is_some_and(|percent| percent > 100) => {
                    say(format!(
                        "step {n}: `at_least` is a share of the mutants, from 0 to 100"
                    ));
                }
                Step::Measures(m)
                    if m.measures.trim().is_empty()
                        || m.measures.starts_with('/')
                        || m.measures.split('/').any(|p| p == "..") =>
                {
                    say(format!(
                        "step {n}: `measures` is a path inside the working directory, not `{}`",
                        m.measures
                    ));
                }
                Step::Measures(m) if m.worse_by.is_some_and(|percent| percent > 1000) => {
                    say(format!(
                        "step {n}: `worse_by` is a change in percent, from 0 to 1000"
                    ));
                }
                // A plugin of a matrix is checked once filled in, when it runs.
                Step::Plugin(p) if !p.plugin.contains("${{") => {
                    if let Err(e) = runix_plugin::Reference::parse(&p.plugin) {
                        say(format!("step {n}: plugin: {e}"));
                    }
                }
                Step::Federate(f) => {
                    let peer = &f.federate.peer;
                    if !peer.contains("${{")
                        && (peer.is_empty()
                            || peer.len() > 64
                            || !peer
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
                    {
                        say(format!(
                            "step {n}: federate: `{peer}` is not the name of a peer (lowercase letters, digits and `-`)"
                        ));
                    }
                    if let Some(w) = &f.federate.workflow
                        && (w.trim().is_empty()
                            || w.starts_with('/')
                            || w.split('/').any(|p| p == ".."))
                    {
                        say(format!(
                            "step {n}: federate: the workflow is a file of the project, not `{w}`"
                        ));
                    }
                    for name in &f.federate.artifacts {
                        if name.trim().is_empty()
                            || name == "."
                            || name == ".."
                            || name.contains(['/', '\\'])
                        {
                            say(format!(
                                "step {n}: federate: artifacts: `{name}` is not the name of an artifact (it is the folder it comes into)"
                            ));
                        }
                    }
                    let mut names = f.federate.artifacts.clone();
                    names.sort();
                    if names.windows(2).any(|w| w[0] == w[1]) {
                        say(format!(
                            "step {n}: federate: artifacts: a name is given twice"
                        ));
                    }
                }
                Step::Unknown(keys) => {
                    let written = WRITTEN.iter().find(|(name, _)| keys.contains_key(*name));
                    let keys: Vec<String> = keys.keys().map(|k| format!("`{k}`")).collect();
                    if let Some((name, how)) = written {
                        say(format!(
                            "step {n}: {} is not a step: `{name}` is written {how}",
                            keys.join(", ")
                        ));
                        continue;
                    }
                    say(format!(
                        "step {n}: {} is not a step (use an action such as `checkout`, `run`, `artifact`, `tests`, `plugin` or `federate`)",
                        keys.join(", ")
                    ));
                }
                _ => {}
            }
        }
        let mut seen = HashSet::new();
        for dependency in &job.depends_on {
            if dependency == id {
                say("it depends on itself".to_owned());
            } else if !workflow.jobs.contains_key(dependency) {
                say(format!(
                    "it depends on `{dependency}`, which does not exist"
                ));
            } else if !seen.insert(dependency) {
                say(format!(
                    "`{dependency}` is listed twice in its dependencies"
                ));
            }
        }
        if let Some(when) = &job.when {
            match plan::When::named(when) {
                None => say(format!(
                    "when: `{when}` is not {}",
                    plan::When::NAMES.join(", ")
                )),
                Some(when) if !when.is_success() && job.depends_on.is_empty() => say(format!(
                    "when: {when}: it depends on no job (`depends_on: [JOB]`)"
                )),
                Some(_) => {}
            }
        }
        if let Some(condition) = &job.condition {
            match condition::parse(condition) {
                Ok(read) => {
                    for name in read.parameters() {
                        if !workflow.parameters.contains_key(name) {
                            say(format!(
                                "if: {}",
                                parameters::unknown(name, &workflow.parameters)
                            ));
                        }
                    }
                }
                Err(e) => say(format!("if: {e}")),
            }
        }
        shards::check(job).into_iter().for_each(&mut say);
        // The names a step may use: the axes, and the values of the included combinations.
        let mut axes: HashSet<&String> = HashSet::new();
        if let Some(matrix) = &job.matrix {
            axes.extend(matrix.axes.keys());
            for added in &matrix.include {
                axes.extend(added.keys());
            }
            if matrix.axes.is_empty() && matrix.include.is_empty() {
                say("the matrix has no axis".to_owned());
            }
            for (axis, values) in &matrix.axes {
                if values.is_empty() {
                    say(format!("matrix axis `{axis}` has no value"));
                }
            }
            let product = size::combinations(matrix);
            let lines = [&matrix.include, &matrix.exclude, &matrix.allow_failures];
            if axes.len() > MAX_AXES {
                say(format!(
                    "the matrix has {} names, more than {MAX_AXES}",
                    axes.len()
                ));
            } else if let Some(many) = lines.iter().find(|l| l.len() > MAX_COMBINATIONS) {
                say(format!(
                    "the matrix lists {} combinations to include, exclude or allow to fail, more than {MAX_COMBINATIONS}",
                    many.len()
                ));
            } else if product > MAX_MATRIX {
                say(format!(
                    "the matrix makes {product} jobs, more than {MAX_MATRIX}"
                ));
            } else {
                let all = plan::combinations(matrix);
                if all.len() > MAX_MATRIX {
                    say(format!(
                        "the matrix makes {} jobs, more than {MAX_MATRIX}",
                        all.len()
                    ));
                }
                let before_exclude = model::Matrix {
                    exclude: Vec::new(),
                    ..matrix.clone()
                };
                let every = plan::combinations(&before_exclude);
                for (word, patterns, among) in [
                    ("exclude", &matrix.exclude, &every),
                    ("allow_failures", &matrix.allow_failures, &all),
                ] {
                    for pattern in patterns {
                        let shown = pattern
                            .iter()
                            .map(|(k, v)| format!("{k}: {v}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        if pattern.is_empty() {
                            say(format!("matrix {word}: an empty combination"));
                        } else if let Some(key) = pattern.keys().find(|k| !axes.contains(k)) {
                            say(format!(
                                "matrix {word} {{ {shown} }}: `{key}` is not an axis of the matrix"
                            ));
                        } else if !among.iter().any(|c| plan::matches(c, pattern)) {
                            say(format!(
                                "matrix {word} {{ {shown} }} matches no combination"
                            ));
                        }
                    }
                }
                for added in &matrix.include {
                    if added.is_empty() {
                        say("matrix include: an empty combination".to_owned());
                    }
                }
            }
        }
        parameters::check(job, &workflow.parameters, &mut say);
        filled::check(job, &mut say);
        for text in job_texts(job) {
            for name in matrix_references(text) {
                if job.matrix.is_none() {
                    say(format!(
                        "`matrix.{name}` is used, but the job has no matrix"
                    ));
                } else if !axes.contains(&name) {
                    say(format!("`matrix.{name}` is not an axis of the matrix"));
                }
            }
        }
        if let Some(timeout) = &job.timeout
            && let Err(e) = units::parse_duration(timeout)
        {
            say(format!("timeout: {e}"));
        }
        if let Some(r) = &job.resources {
            if r.cpu == Some(0) {
                say("resources: cpu must be at least 1".to_owned());
            }
            if r.gpu == Some(0) {
                say("resources: gpu must be at least 1 (leave it out for none)".to_owned());
            }
            for (what, size) in [("memory", &r.memory), ("disk", &r.disk)] {
                if let Some(size) = size
                    && let Err(e) = units::parse_size(size)
                {
                    say(format!("resources: {what}: {e}"));
                }
            }
            if let Some(timeout) = &r.timeout
                && let Err(e) = units::parse_duration(timeout)
            {
                say(format!("resources: timeout: {e}"));
            }
            if let Some(hosts) = &r.hosts {
                if r.network != Some(model::Network::Restricted) {
                    say("resources: hosts: only with `network: restricted`".to_owned());
                }
                for pattern in hosts.allow.iter().chain(&hosts.deny) {
                    if let Err(e) = model::Hosts::valid(pattern) {
                        say(format!("resources: hosts: {e}"));
                    }
                }
            }
        }
        if let Some(retry) = &job.retry
            && !(1..=10).contains(&retry.max)
        {
            say("retry: max must be between 1 and 10".to_owned());
        }
    }
    // Counted only when nothing else is wrong: every matrix is then a small one.
    if problems.is_empty() {
        size::check(&workflow.jobs, problems);
    }
    if let Some(mut cycle) = find_cycle(&workflow.jobs) {
        // Enough of a long one to find it.
        if cycle.len() > 12 {
            let more = format!("({} more)", cycle.len() - 11);
            cycle.splice(8..cycle.len() - 3, [more]);
        }
        problems.push(format!(
            "the jobs depend on each other in a cycle: {}",
            cycle.join(" → ")
        ));
    }
}

/// A cycle of dependencies, if there is one: `a → b → a`. The jobs being visited are kept
/// in a list, not in calls one in another: a chain of jobs may be long.
fn find_cycle(jobs: &IndexMap<String, Job>) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Open,
        Done,
    }
    let name = |i: usize| jobs.get_index(i).map_or(String::new(), |(n, _)| n.clone());
    let mut marks = vec![Mark::New; jobs.len()];
    for start in 0..jobs.len() {
        if marks[start] != Mark::New {
            continue;
        }
        marks[start] = Mark::Open;
        // The jobs from `start` to the one visited, and how many of their dependencies
        // were followed.
        let mut path = vec![(start, 0)];
        while let Some((at, followed)) = path.last_mut() {
            let at = *at;
            let Some(dependency) = jobs[at].depends_on.get(*followed) else {
                marks[at] = Mark::Done;
                path.pop();
                continue;
            };
            *followed += 1;
            let Some(next) = jobs.get_index_of(dependency).filter(|&next| next != at) else {
                continue;
            };
            match marks[next] {
                Mark::Open => {
                    let from = path.iter().position(|&(p, _)| p == next).unwrap_or(0);
                    let mut cycle: Vec<String> =
                        path[from..].iter().map(|&(i, _)| name(i)).collect();
                    cycle.push(name(next));
                    return Some(cycle);
                }
                Mark::New => {
                    marks[next] = Mark::Open;
                    path.push((next, 0));
                }
                Mark::Done => {}
            }
        }
    }
    None
}

#[cfg(test)]
mod needs {
    #[test]
    fn a_job_may_depend_on_one_named_without_a_list() {
        let of = |needs: &str| {
            crate::parse(&format!(
                "jobs:\n  a:\n    runner: linux\n    steps: [{{ run: a }}]\n  b:\n    needs: {needs}\n    runner: linux\n    steps: [{{ run: b }}]\n"
            ))
            .map(|w| w.jobs["b"].depends_on.clone())
            .map_err(|e| e.problems().join("\n"))
        };
        assert_eq!(of("a").unwrap(), ["a"]);
        assert_eq!(of("[a]").unwrap(), ["a"]);
        assert!(of("nobody").unwrap_err().contains("nobody"));
        let said = of("{ a: 1 }").unwrap_err();
        assert!(
            said.contains("the name of a job, or a list of them"),
            "{said}"
        );
    }
}

#[cfg(test)]
mod expiry {
    #[test]
    fn expire_in_is_a_duration_checked_when_read() {
        let ok = "jobs:\n  b:\n    runner: linux\n    steps:\n      - artifact: { upload: out, name: app, expire_in: 1d12h }\n";
        let plan = crate::plan(&crate::parse(ok).unwrap(), &Default::default());
        assert!(matches!(
            plan.jobs[0].actions[0],
            crate::Action::Artifact {
                expire_in: Some(129_600),
                ..
            }
        ));
        for bad in ["soon", "0d"] {
            let text = ok.replace("1d12h", bad);
            let problems = crate::parse(&text).unwrap_err().problems().join("\n");
            assert!(problems.contains("expire_in"), "{bad}: {problems}");
        }
    }

    #[test]
    fn the_reports_of_the_tests_can_be_kept_as_an_artifact() {
        let text = "jobs:\n  b:\n    runner: linux\n    steps:\n      - tests: target/junit\n        artifact: reports\n      - tests: other.xml\n";
        let plan = crate::plan(&crate::parse(text).unwrap(), &Default::default());
        assert_eq!(
            plan.jobs[0].actions[0],
            crate::Action::Tests {
                report: "target/junit".into(),
                artifact: Some("reports".into())
            }
        );
        assert_eq!(
            plan.jobs[0].actions[1],
            crate::Action::Tests {
                report: "other.xml".into(),
                artifact: None
            }
        );
        assert_eq!(plan.jobs[0].steps[0], "tests target/junit, kept as reports");
        let problems = crate::parse(&text.replace("artifact: reports", "artifact: ' '"))
            .unwrap_err()
            .problems()
            .join("\n");
        assert!(
            problems.contains("step 1: `artifact` of `tests` is empty"),
            "{problems}"
        );
    }

    #[test]
    fn an_artifact_kept_when_a_step_failed_is_read() {
        let text = "jobs:\n  b:\n    runner: linux\n    steps:\n      - artifact: { upload: logs, name: diagnostics, when: failure }\n      - artifact: { upload: out, name: app }\n";
        let plan = crate::plan(&crate::parse(text).unwrap(), &Default::default());
        assert!(matches!(
            plan.jobs[0].actions[0],
            crate::Action::Artifact {
                when: crate::plan::When::Failure,
                ..
            }
        ));
        assert!(matches!(
            plan.jobs[0].actions[1],
            crate::Action::Artifact {
                when: crate::plan::When::Success,
                ..
            }
        ));
        assert_eq!(
            plan.jobs[0].steps[0],
            "artifact upload logs as diagnostics (when: failure)"
        );
        let problems = crate::parse(&text.replace("when: failure", "when: never"))
            .unwrap_err()
            .problems()
            .join("\n");
        assert!(
            problems.contains("step 1: when: `never` is not success, failure, always"),
            "{problems}"
        );
    }
}

#[cfg(test)]
mod services {
    const OK: &str = r#"jobs:
  test:
    runner: linux
    matrix: { pg: [17, 18] }
    services:
      db:
        image: postgres:${{ matrix.pg }}-alpine
        env: { POSTGRES_PASSWORD: secret, PGPORT: 5432, POSTGRES_DB: 'shop-${{ matrix.pg }}' }
        ports: [5432]
        ready: pg_isready -U postgres
      cache:
        image: redis:8-alpine
        ports: [6379]
        timeout: 2m
    steps: [{ run: ./test.sh }]
"#;

    #[test]
    fn services_are_planned_per_job_of_the_matrix() {
        let plan = crate::plan(&crate::parse(OK).unwrap(), &Default::default());
        assert_eq!(plan.jobs.len(), 2);
        let services = &plan.jobs[1].services;
        assert_eq!(services.len(), 2);
        let db = &services[0];
        assert_eq!(
            (db.name.as_str(), db.image.as_str(), &db.ports[..]),
            ("db", "postgres:18-alpine", &[5432][..])
        );
        assert_eq!(db.env["PGPORT"], "5432");
        assert_eq!(db.env["POSTGRES_DB"], "shop-18");
        assert_eq!(db.ready.as_deref(), Some("pg_isready -U postgres"));
        assert_eq!(db.timeout, crate::plan::SERVICE_TIMEOUT);
        assert_eq!(services[1].timeout, 120);
        assert!(services[1].ready.is_none());
    }

    #[test]
    fn a_host_may_be_named_with_its_port() {
        use crate::model::Hosts;
        for good in [
            "github.com",
            "github.com:443",
            "*.crates.io:443",
            "10.0.0.7:5432",
            "2001:db8::7",
            "[2001:db8::7]:5432",
        ] {
            assert_eq!(Hosts::valid(good), Ok(()), "{good}");
        }
        for (bad, why) in [
            ("github.com:", "a port is"),
            ("github.com:0", "a port is"),
            ("github.com:+80", "a port is"),
            ("github.com:65536", "a port is"),
            ("github.com:https", "a port is"),
            ("https://github.com", "is not a host"),
            (":443", "is not a host"),
            ("a:b:443", "is not a host"),
            ("2001:db8::zz:443", "is not a host"),
            ("[github.com]:443", "is not a host"),
            ("*.10.0.0.7:22", "no hosts under it"),
            ("*.2001:db8::7", "is not a host"),
        ] {
            let said = Hosts::valid(bad).unwrap_err();
            assert!(said.contains(why), "{bad}: {said}");
        }
    }

    #[test]
    fn a_job_and_its_services_share_volumes() {
        let of = |volumes: &str| {
            crate::parse(&format!(
                "jobs:\n  a:\n    runner: linux\n    container: {{ image: alpine, volumes: {volumes} }}\n    services: {{ web: {{ image: nginx, volumes: {{ site: {{ path: /srv/site, read_only: true }} }} }} }}\n    steps: [checkout]\n"
            ))
        };
        let planned = crate::plan(
            &of("{ site: /out, more: /var/lib/more }").unwrap(),
            &crate::Context::default(),
        );
        let job = &planned.jobs[0];
        let mount = |name: &str, path: &str, read_only| crate::plan::Mount {
            name: name.into(),
            path: path.into(),
            read_only,
        };
        assert_eq!(
            job.volumes,
            [
                mount("site", "/out", false),
                mount("more", "/var/lib/more", false)
            ]
        );
        assert_eq!(job.services[0].volumes, [mount("site", "/srv/site", true)]);
        for (volumes, why) in [
            ("{ /etc: /etc }", "a folder of the machine cannot be given"),
            ("{ Site: /a }", "its name has lowercase letters"),
            ("{ a: / }", "is not a path from the root"),
            ("{ a: b }", "is not a path from the root"),
            ("{ a: /b/../c }", "is not a path from the root"),
            ("{ a: '/b,readonly' }", "is not a path from the root"),
            ("{ a: '/b:ro' }", "is not a path from the root"),
            ("{ a: /b/ }", "is not a path from the root"),
            ("{ a: /proc/x }", "`/proc` is not the place of a volume"),
            ("{ a: /workspace }", "`/workspace` is not the place"),
            ("{ a: /x, b: /x }", "`/x` is already that of `a`"),
            ("{ a: { at: /x } }", "container: takes an image"),
        ] {
            let e = of(volumes).unwrap_err().to_string();
            assert!(e.contains(why), "{volumes}: {e}");
        }
    }

    #[test]
    fn a_job_cut_from_the_network_has_no_services() {
        let said = "job `test`: services: a job with `network: ";
        for container in ["", "    container: alpine:3\n"] {
            for (network, refused) in [
                ("none", true),
                ("restricted\n      hosts: { allow: [example.org] }", true),
                ("full", false),
            ] {
                let text = OK.replace(
                    "    services:\n",
                    &format!(
                        "{container}    resources:\n      network: {network}\n    services:\n"
                    ),
                );
                match crate::parse(&text) {
                    Ok(_) => assert!(!refused, "{text}"),
                    Err(e) => {
                        let e = e.to_string();
                        assert!(refused && e.contains(said), "{e}");
                    }
                }
            }
        }
        // On a Mac, a job cut from the network keeps the loopback, where its services are
        // published; a container has only its own.
        for (container, refused) in [("", false), ("    container: alpine:3\n", true)] {
            for runner in ["macos", "{ os: macos, arch: arm64 }"] {
                let text = OK
                    .replace("runner: linux", &format!("runner: {runner}"))
                    .replace(
                        "    services:\n",
                        &format!("{container}    resources: {{ network: none }}\n    services:\n"),
                    );
                assert!(text.contains(runner), "{text}");
                match crate::parse(&text) {
                    Ok(_) => assert!(!refused, "{text}"),
                    Err(e) => assert!(refused && e.to_string().contains(said), "{e}"),
                }
            }
        }
        // Without services, cut as it asks.
        crate::parse(
            "jobs:\n  a:\n    runner: linux\n    resources: { network: none }\n    steps: [{ run: 'true' }]\n",
        )
        .unwrap();
    }

    #[test]
    fn a_wrong_service_is_said() {
        for (from, to, said) in [
            (
                "      db:\n",
                "      Db_1:\n",
                "service `Db_1`: a name in lowercase",
            ),
            (
                "image: redis:8-alpine",
                "image: ' '",
                "service `cache`: its image is needed",
            ),
            (
                "image: redis:8-alpine",
                "image: redis 8",
                "`redis 8` is not an image name",
            ),
            (
                "image: redis:8-alpine",
                "image: --privileged",
                "`--privileged` is not an image name",
            ),
            ("ports: [6379]", "ports: [0]", "a port from 1 to 65535"),
            ("POSTGRES_PASSWORD:", "'BAD KEY':", "env `BAD KEY`"),
            ("timeout: 2m", "timeout: soon", "service `cache`: timeout"),
            (
                "ready: pg_isready -U postgres",
                "ready: ' '",
                "ready: the command is empty",
            ),
            ("ports: [6379]", "volumes: [/data]", "volumes"),
        ] {
            let text = OK.replace(from, to);
            assert_ne!(text, OK, "{from}");
            let problems = match crate::parse(&text) {
                Ok(_) => String::new(),
                Err(e) => e.problems().join("\n"),
            };
            assert!(problems.contains(said), "{to}: {problems}");
        }
    }
}

#[cfg(test)]
mod labels {
    #[test]
    fn the_labels_of_a_runner_are_tags() {
        let ok = "jobs:\n  b:\n    runner: { os: linux, labels: [gpu, 'cuda:${{ matrix.v }}'] }\n    matrix:\n      v: ['12.4']\n    steps:\n      - run: make\n";
        assert!(crate::parse(ok).is_ok());
        let bad = ok.replace("gpu,", "'two words',");
        let problems = crate::parse(&bad).unwrap_err().problems().join("\n");
        assert!(
            problems.contains("runner: `two words` is not a tag"),
            "{problems}"
        );
    }
}

#[cfg(test)]
mod gpus {
    #[test]
    fn a_job_asks_for_one_gpu_or_more() {
        let ok = "jobs:\n  t:\n    runner: linux\n    resources:\n      gpu: 2\n    steps:\n      - run: nvidia-smi\n";
        let plan = crate::plan(&crate::parse(ok).unwrap(), &Default::default());
        assert_eq!(plan.jobs[0].resources.as_ref().unwrap().gpu, Some(2));
        let problems = crate::parse(&ok.replace("gpu: 2", "gpu: 0"))
            .unwrap_err()
            .problems()
            .join("\n");
        assert!(
            problems.contains("resources: gpu must be at least 1"),
            "{problems}"
        );
    }

    #[test]
    fn the_reports_of_mutants_and_measures_are_checked() {
        let problems = |step: &str| {
            let text = format!(
                "jobs:\n  t:\n    runner: linux\n    steps:\n      - checkout\n      - {step}\n"
            );
            super::parse(&text).map_or_else(|e| e.to_string(), |_| String::new())
        };
        assert_eq!(problems("{ mutants: out/m.json, at_least: 100 }"), "");
        assert_eq!(problems("{ measures: out/m.json, worse_by: 10 }"), "");
        assert_eq!(problems("{ coverage: lcov.info, at_least: 80 }"), "");
        let text = "jobs:\n  t:\n    runner: linux\n    parallel: 2\n    steps:\n      - { coverage: lcov.info, at_least: 80 }\n";
        let said = super::parse(text).unwrap_err().to_string();
        assert!(said.contains("each part covers only"), "{said}");
        for (step, why) in [
            ("{ mutants: /m.json }", "path inside the working directory"),
            (
                "{ mutants: ../m.json }",
                "path inside the working directory",
            ),
            ("{ mutants: m.json, at_least: 101 }", "from 0 to 100"),
            ("{ coverage: c.xml, at_least: 101 }", "a share of the lines"),
            (
                "{ coverage: c.xml, below: 80 }",
                "`coverage: REPORT`, with `at_least`",
            ),
            (
                "{ measures: a/../../m }",
                "path inside the working directory",
            ),
            ("{ measures: m.json, worse_by: 1001 }", "from 0 to 1000"),
            (
                "{ measures: m.json, worse: 5 }",
                "`measures: REPORT`, with `worse_by`",
            ),
            (
                "{ mutants: m.json, atleast: 80 }",
                "`mutants: REPORT`, with `at_least`",
            ),
        ] {
            let said = problems(step);
            assert!(said.contains(why), "{step}: {said}");
        }
    }

    #[test]
    fn what_is_wrong_is_said_to_who_wrote_it() {
        let said = |text: &str| super::parse(text).unwrap_err().to_string();
        let twice = said("jobs:\n  a: { runner: linux }\n  a: { runner: linux }\n");
        assert!(twice.contains("duplicate mapping key: a"), "{twice}");
        assert!(!twice.contains("Policy"), "{twice}");
        let itself = said("jobs:\n  a: &a\n    <<: *a\n");
        assert!(itself.contains("an anchor cannot hold itself"), "{itself}");
        // A long cycle, cut: each name in it is a job or how many are left out.
        let jobs: String = (0..500)
            .map(|i| {
                let next = (i + 1) % 500;
                format!("  j{i}: {{ runner: linux, needs: j{next}, steps: [{{ run: a }}] }}\n")
            })
            .collect();
        let cycle = said(&format!("jobs:\n{jobs}"));
        assert!(
            cycle.ends_with("j6 → j7 → (490 more) → j498 → j499 → j0"),
            "{cycle}"
        );
    }
}
