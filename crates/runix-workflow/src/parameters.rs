//! The parameters of a workflow: values given when one of its pipelines is started, by
//! hand or by another system, declared with what they may be.
//!
//! ```yaml
//! parameters:
//!   target:
//!     options: [staging, production]
//!     default: staging
//!   dry_run: true
//!   version: { description: The version to publish }
//! ```
//!
//! Each step has them in its environment (`RUNIX_PARAMETER_TARGET`), an `if:` tests them
//! (`parameters.target == "production"`), and `${{ parameters.target }}` puts one in what
//! a job declares: its runner, its image, its variables. Never in a command: its shell
//! would read what somebody wrote as if the author of the workflow had.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::model::{Job, Scalar, Step, Trigger};
use crate::{Workflow, references};

/// The most parameters of a workflow, and the longest value of one.
pub const MOST: usize = 100;
pub const LONGEST: usize = 4096;

/// What starts a reference to one, in `${{ }}` and in a condition.
pub(crate) const PREFIX: &str = "parameters.";

/// A parameter, as it is written: its default alone, or what it is.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "a parameter is a default (a text, a number, true or false), or { type, default, options, description }"
)]
pub enum Written {
    Default(Scalar),
    #[serde(deserialize_with = "crate::model::keyed")]
    Declared(Declared),
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Declared {
    /// That of its default, or a text.
    #[serde(default, rename = "type")]
    pub kind: Option<Kind>,
    /// Without one, whoever starts the pipeline gives it.
    #[serde(default)]
    pub default: Option<Scalar>,
    /// The only values it may have.
    #[serde(default)]
    pub options: Vec<Scalar>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Text,
    Number,
    Boolean,
}

/// A parameter of a workflow that was read, and its value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parameter {
    pub kind: Kind,
    pub options: Vec<String>,
    pub description: Option<String>,
    /// Its default, then what was given.
    pub value: Option<String>,
}

impl Parameter {
    /// Why it cannot be `value`.
    fn refuses(&self, value: &str) -> Result<(), String> {
        if !self.options.is_empty() {
            return if self.options.iter().any(|o| o == value) {
                Ok(())
            } else {
                Err(format!(
                    "is one of {}, not `{}`",
                    self.options.join(", "),
                    short(value)
                ))
            };
        }
        match self.kind {
            Kind::Number if value.parse::<f64>().is_ok_and(f64::is_finite) => Ok(()),
            Kind::Number => Err(format!("is a number, not `{}`", short(value))),
            Kind::Boolean if matches!(value, "true" | "false") => Ok(()),
            Kind::Boolean => Err(format!("is true or false, not `{}`", short(value))),
            Kind::Text if value.len() > LONGEST => Err(format!("is longer than {LONGEST} bytes")),
            Kind::Text if value.chars().any(char::is_control) => {
                Err("holds a line break, or another control character".into())
            }
            Kind::Text if value.contains("${{") => Err("holds `${{`".into()),
            Kind::Text => Ok(()),
        }
    }
}

/// The start of a value, to show it.
fn short(value: &str) -> String {
    let start: String = value.chars().filter(|c| !c.is_control()).take(40).collect();
    if start.len() < value.len() {
        format!("{start}…")
    } else {
        start
    }
}

/// The variable a step has the parameter `name` in.
pub fn variable(name: &str) -> String {
    format!("RUNIX_PARAMETER_{}", name.to_ascii_uppercase())
}

/// The parameters of a workflow, as they are written, checked.
pub(crate) fn read(
    written: IndexMap<String, Option<Written>>,
    trigger: Option<&Trigger>,
    problems: &mut Vec<String>,
) -> IndexMap<String, Parameter> {
    if written.len() > MOST {
        problems.push(format!("parameters: more than {MOST}"));
        return IndexMap::new();
    }
    let mut variables: IndexMap<String, String> = IndexMap::new();
    let mut parameters = IndexMap::new();
    for (name, written) in written {
        let mut say = |problem: String| problems.push(format!("parameter `{name}`: {problem}"));
        let named = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit());
        if name.is_empty() || !named {
            say(
                "a name is made of letters, digits and `_`, and does not start with a digit".into(),
            );
            continue;
        }
        if let Some(other) = variables.insert(variable(&name), name.clone()) {
            say(format!(
                "its variable, {}, is that of `{other}` too",
                variable(&name)
            ));
        }
        let declared = match written {
            None => Declared::default(),
            Some(Written::Default(value)) => Declared {
                default: Some(value),
                ..Declared::default()
            },
            Some(Written::Declared(declared)) => declared,
        };
        let kind = declared.kind.unwrap_or(match &declared.default {
            Some(Scalar::Bool(_)) => Kind::Boolean,
            Some(Scalar::Int(_) | Scalar::Float(_)) if declared.options.is_empty() => Kind::Number,
            _ => Kind::Text,
        });
        let mut parameter = Parameter {
            kind,
            options: Vec::new(),
            description: declared.description,
            value: None,
        };
        // Each of them is of its type; then it is one of them.
        let options: Vec<String> = declared.options.iter().map(ToString::to_string).collect();
        for option in &options {
            if let Err(why) = parameter.refuses(option) {
                say(format!("options: it {why}"));
            }
        }
        parameter.options = options;
        parameter.value = declared.default.map(|d| d.to_string());
        if let Some(default) = &parameter.value
            && let Err(why) = parameter.refuses(default)
        {
            say(format!("default: it {why}"));
        }
        // Nobody is there to give it when a push, or an hour, starts the pipeline.
        if parameter.value.is_none()
            && let Some(what) = trigger.and_then(alone)
        {
            say(format!(
                "without a `default`, a pipeline started by `{what}:` has no value for it"
            ));
        }
        parameters.insert(name, parameter);
    }
    parameters
}

/// What starts the workflow without anybody to give it a value.
fn alone(trigger: &Trigger) -> Option<&'static str> {
    [
        ("push", trigger.push.is_some()),
        ("pull_request", trigger.pull_request.is_some()),
        ("merge_request", trigger.merge_request.is_some()),
        ("tag", trigger.tag.is_some()),
        ("release", trigger.release == Some(true)),
        ("pipeline", !trigger.pipeline.is_empty()),
        ("cron", !trigger.cron.is_empty()),
    ]
    .into_iter()
    .find_map(|(name, there)| there.then_some(name))
}

/// The references of a job to parameters: all of them are declared, and none is in a
/// command.
pub(crate) fn check(
    job: &Job,
    declared: &IndexMap<String, Parameter>,
    say: &mut dyn FnMut(String),
) {
    let commands = job.steps.iter().filter_map(|step| match step {
        Step::Run(run) => Some(run.run.as_str()),
        _ => None,
    });
    let ready = job.services.values().filter_map(|s| s.ready.as_deref());
    let mut wrong = Vec::new();
    for name in commands
        .chain(ready)
        .flat_map(|text| references(text, PREFIX))
    {
        if !wrong.contains(&name) {
            say(format!(
                "`parameters.{name}` is used in a command, whose shell would read its value: use the variable {} there",
                variable(&name)
            ));
            wrong.push(name);
        }
    }
    for name in crate::job_texts(job)
        .into_iter()
        .flat_map(|text| references(text, PREFIX))
    {
        if !declared.contains_key(&name) && !wrong.contains(&name) {
            say(unknown(&name, declared));
            wrong.push(name);
        }
    }
}

pub(crate) fn unknown(name: &str, declared: &IndexMap<String, Parameter>) -> String {
    let known: Vec<&str> = declared.keys().map(String::as_str).collect();
    if known.is_empty() {
        format!("`{name}` is not a parameter: the workflow declares none")
    } else {
        format!("`{name}` is not a parameter ({})", known.join(", "))
    }
}

/// Gives its parameters those values, and what is wrong with them otherwise: one it does
/// not declare, one it refuses, one that is missing.
pub fn give(workflow: &mut Workflow, values: &BTreeMap<String, String>) -> Result<(), Vec<String>> {
    let mut problems = Vec::new();
    for (name, value) in values {
        let Some(parameter) = workflow.parameters.get(name) else {
            problems.push(unknown(name, &workflow.parameters));
            continue;
        };
        match parameter.refuses(value) {
            Ok(()) => workflow.parameters[name].value = Some(value.clone()),
            Err(why) => problems.push(format!("parameter `{name}`: it {why}")),
        }
    }
    for (name, parameter) in &workflow.parameters {
        if parameter.value.is_none() && !values.contains_key(name) {
            let about = parameter.description.as_ref().map(|d| format!(" ({d})"));
            problems.push(format!(
                "parameter `{name}`{} has no value, and no default: give it one",
                about.unwrap_or_default()
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// The values of the parameters of a workflow.
pub(crate) fn values(workflow: &Workflow) -> IndexMap<String, String> {
    (workflow.parameters.iter())
        .filter_map(|(name, p)| Some((name.clone(), p.value.clone()?)))
        .collect()
}

/// The job with those values where it names them, and in its variables.
pub(crate) fn filled(job: &Job, values: &IndexMap<String, String>) -> Job {
    let mut job = job.clone();
    for text in texts(&mut job) {
        if text.contains("${{") {
            *text = crate::plan::replace(text, PREFIX, values);
        }
    }
    for (name, value) in values {
        job.env.insert(variable(name), Scalar::Text(value.clone()));
    }
    job
}

/// Those of [`crate::job_texts`], to change them.
fn texts(job: &mut Job) -> Vec<&mut String> {
    fn of(values: &mut IndexMap<String, Scalar>) -> impl Iterator<Item = &mut String> {
        values.values_mut().filter_map(|v| match v {
            Scalar::Text(t) => Some(t),
            _ => None,
        })
    }
    let mut texts: Vec<&mut String> = Vec::new();
    match &mut job.runner {
        Some(crate::model::Runner::Label(label)) => texts.push(label),
        Some(crate::model::Runner::Spec(spec)) => {
            texts.push(&mut spec.os);
            texts.extend(spec.arch.as_mut());
            texts.extend(spec.labels.iter_mut());
        }
        None => {}
    }
    if let Some(container) = &mut job.container {
        texts.push(container.image_mut());
    }
    texts.extend(of(&mut job.env));
    texts.extend(job.outputs.iter_mut());
    texts.extend(of(&mut job.toolchains));
    for service in job.services.values_mut() {
        texts.push(&mut service.image);
        texts.extend(service.ready.as_mut());
        texts.extend(of(&mut service.env));
    }
    if let Some(machine) = &mut job.machine {
        texts.push(&mut machine.os);
        texts.extend(machine.pool.as_mut());
        texts.extend(machine.architecture.as_mut());
    }
    if let Some(crate::model::Cache::Spec(cache)) = &mut job.cache {
        texts.extend(cache.inputs.iter_mut().flatten());
        texts.extend(cache.directories.iter_mut());
        texts.extend(cache.key.iter_mut());
    }
    for step in &mut job.steps {
        match step {
            Step::Action(action) => texts.push(action),
            Step::Run(run) => {
                texts.push(&mut run.run);
                texts.extend(run.name.as_mut());
                texts.extend(of(&mut run.with));
            }
            Step::Artifact(a) => {
                texts.push(&mut a.artifact.upload);
                texts.push(&mut a.artifact.name);
            }
            Step::Download(d) => {
                texts.push(&mut d.artifact.download);
                texts.extend(d.artifact.from.as_mut());
                texts.extend(d.artifact.to.as_mut());
            }
            Step::Tests(t) => {
                texts.push(&mut t.tests);
                texts.extend(t.artifact.as_mut());
            }
            Step::Coverage(c) => texts.push(&mut c.coverage),
            Step::Sarif(s) => texts.push(&mut s.sarif),
            Step::Mutants(m) => texts.push(&mut m.mutants),
            Step::Measures(m) => texts.push(&mut m.measures),
            Step::Split(s) => {
                texts.extend(&mut s.split.files);
                texts.extend(&mut s.split.names);
                texts.push(&mut s.split.to);
            }
            Step::Federate(f) => {
                texts.push(&mut f.federate.peer);
                texts.extend(f.federate.workflow.as_mut());
                texts.extend(f.federate.branch.as_mut());
                texts.extend(f.federate.event.as_mut());
                texts.extend(f.federate.artifacts.iter_mut());
            }
            Step::Plugin(p) => {
                texts.push(&mut p.plugin);
                texts.extend(of(&mut p.with));
            }
            Step::Unknown(_) => {}
        }
    }
    texts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Context, Skip, parse, plan};

    const HEAD: &str = "parameters:\n  target:\n    description: Where it goes\n    options: [staging, production]\n    default: staging\n  dry_run: true\n  count: 3\n  version:\n";

    fn given(values: &[(&str, &str)]) -> BTreeMap<String, String> {
        values
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    #[test]
    fn each_job_has_what_was_given() {
        let source = format!(
            "{HEAD}jobs:\n  deploy:\n    runner: \"${{{{ parameters.target }}}}\"\n    if: parameters.target == \"production\" && !parameters.dry_run\n    env: {{ WHERE: \"to ${{{{ parameters.target }}}} ×${{{{ parameters.count }}}}\" }}\n    steps: [{{ run: ./deploy \"$RUNIX_PARAMETER_VERSION\" }}]\n  look:\n    runner: linux\n    if: parameters.dry_run\n    steps: [{{ run: a }}]\n"
        );
        let mut workflow = parse(&source).unwrap();
        // One of them has no default: said, with what it is.
        assert_eq!(
            give(&mut workflow, &given(&[])).unwrap_err(),
            ["parameter `version` has no value, and no default: give it one"]
        );
        give(&mut workflow, &given(&[("version", "1.0")])).unwrap();
        let planned = plan(&workflow, &Context::default());
        assert!(matches!(planned.jobs[0].skip, Some(Skip::Condition(_))));
        assert_eq!(planned.jobs[1].skip, None);
        give(
            &mut workflow,
            &given(&[
                ("version", "2; rm -rf /"),
                ("target", "production"),
                ("dry_run", "false"),
            ]),
        )
        .unwrap();
        let planned = plan(&workflow, &Context::default());
        let job = &planned.jobs[0];
        assert_eq!((&job.skip, job.target.as_str()), (&None, "production"));
        assert_eq!(job.env["WHERE"], "to production ×3");
        assert_eq!(job.env["RUNIX_PARAMETER_VERSION"], "2; rm -rf /");
        assert_eq!(job.env["RUNIX_PARAMETER_DRY_RUN"], "false");
        assert!(planned.jobs[1].skip.is_some());
        assert_eq!(planned.parameters["target"], "production");
    }

    #[test]
    fn a_value_is_what_it_was_declared_to_be() {
        let workflow = parse(&format!(
            "{HEAD}jobs:\n  a:\n    runner: linux\n    steps: [{{ run: a }}]\n"
        ))
        .unwrap();
        let long = "x".repeat(LONGEST + 1);
        for (name, value, why) in [
            (
                "target",
                "prod",
                "parameter `target`: it is one of staging, production, not `prod`",
            ),
            (
                "dry_run",
                "yes",
                "parameter `dry_run`: it is true or false, not `yes`",
            ),
            (
                "count",
                "many",
                "parameter `count`: it is a number, not `many`",
            ),
            (
                "count",
                "nan",
                "parameter `count`: it is a number, not `nan`",
            ),
            ("version", "1\n2", "holds a line break"),
            ("version", "${{ matrix.x }}", "holds `${{`"),
            ("version", &long, "is longer than 4096 bytes"),
            (
                "versoin",
                "1",
                "`versoin` is not a parameter (target, dry_run, count, version)",
            ),
        ] {
            let mut workflow = workflow.clone();
            let said = give(&mut workflow, &given(&[("version", "1"), (name, value)])).unwrap_err();
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said[0].contains(why), "{said:?}");
        }
    }

    #[test]
    fn what_is_wrong_with_them_is_said_when_the_workflow_is_read() {
        let steps = "    runner: linux\n    steps: [{ run: a }]\n";
        for (source, why) in [
            (
                "parameters: { a-b: 1 }\njobs: {}\n".to_owned(),
                "parameter `a-b`: a name is made of",
            ),
            (
                "parameters: { a: 1, A: 2 }\njobs: {}\n".to_owned(),
                "its variable, RUNIX_PARAMETER_A, is that of `a` too",
            ),
            (
                "parameters: { a: { options: [one, two], default: z } }\njobs: {}\n".to_owned(),
                "default: it is one of one, two, not `z`",
            ),
            (
                "parameters: { a: { type: number, options: [x] } }\njobs: {}\n".to_owned(),
                "options: it is a number, not `x`",
            ),
            (
                "parameters: { a: { kind: number } }\njobs: {}\n".to_owned(),
                "a parameter is a default",
            ),
            (
                "pipeline:\n  trigger: { push: {}, manual: true }\n  parameters: { a: }\n  jobs: {}\n".to_owned(),
                "without a `default`, a pipeline started by `push:` has no value for it",
            ),
            (
                format!("jobs:\n  j:\n    if: parameters.a\n{steps}"),
                "`a` is not a parameter: the workflow declares none",
            ),
            (
                format!(
                    "parameters: {{ b: 1 }}\njobs:\n  j:\n    env: {{ X: \"${{{{ parameters.a }}}}\" }}\n{steps}"
                ),
                "`a` is not a parameter (b)",
            ),
            (
                "parameters: { b: 1 }\njobs:\n  j:\n    runner: linux\n    steps: [{ run: \"echo ${{ parameters.b }}\" }]\n".to_owned(),
                "use the variable RUNIX_PARAMETER_B there",
            ),
            (
                "parameters: { b: 1 }\npipeline:\n  parameters: { c: 1 }\n  jobs: {}\n".to_owned(),
                "parameters are declared twice",
            ),
        ] {
            let said = parse(&source)
                .map(|w| w.name)
                .expect_err(&source)
                .problems()
                .join("\n");
            assert!(said.contains(why), "{source}\n{said}");
        }
    }

    /// What is checked is what is filled in.
    #[test]
    fn the_texts_of_a_job_are_the_same_to_read_and_to_change() {
        let source = "jobs:\n  a:\n    runner: { os: t0, arch: arm64, labels: [t2, t3] }\n    container: t4\n    env: { A: t5, B: 6 }\n    toolchains: { rust: t6 }\n    services: { db: { image: t7, ready: t8, env: { C: t9 } } }\n    steps:\n      - checkout\n      - { run: t10, with: { shell: bash } }\n      - artifact: { upload: t11, name: t12 }\n      - { tests: t13, artifact: t14 }\n      - coverage: t15\n      - federate: { peer: t16, workflow: t17, branch: t18, event: t19, artifacts: [t20] }\n      - { plugin: t21@1.0.0, with: { x: t22 } }\n";
        let document: crate::model::Document = serde_saphyr::from_str(source).unwrap();
        let mut job = document.jobs.unwrap().swap_remove("a").unwrap();
        let read: Vec<String> = crate::job_texts(&job)
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(read.len(), 25, "{read:?}");
        let change: Vec<String> = texts(&mut job).into_iter().map(|t| t.clone()).collect();
        assert_eq!(change, read);
    }
}
