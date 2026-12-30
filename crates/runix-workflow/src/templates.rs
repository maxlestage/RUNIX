//! What several jobs share, written once: `templates:` holds jobs that do not run by
//! themselves, and a job (or another template) takes one with `extends:`.
//!
//! ```yaml
//! templates:
//!   rust:
//!     runner: linux
//!     toolchains: { rust: stable }
//!     cache: cargo
//!
//! jobs:
//!   test:
//!     extends: rust
//!     steps: [checkout, { run: cargo test }]
//! ```
//!
//! `defaults:` is what every job has unless it, or its templates, say otherwise: a template
//! all extend, under the others, but for a job that says `defaults: false`.
//!
//! What the job says takes the place of what its template says; only `env`, `toolchains`
//! and `services` are put together, name by name.

use indexmap::IndexMap;

use crate::model::Job;
use crate::{Error, size};

type Jobs = IndexMap<String, Job>;

/// The most templates that extend each other, one from the next.
const MOST_NESTED: usize = 50;

/// Gives each job what it takes from its templates; an error when that is more than a
/// workflow may hold.
pub(crate) fn extend(
    jobs: &mut Jobs,
    templates: &Jobs,
    defaults: Option<&Job>,
    copied: &mut size::Copied,
    problems: &mut Vec<String>,
) -> Result<(), Error> {
    let mut whole = Jobs::new();
    for name in templates.keys() {
        let mut way = Vec::new();
        template(name, templates, &mut whole, &mut way, copied, problems)?;
    }
    let mut defaults = defaults.cloned();
    if let Some(defaults) = &mut defaults {
        for (key, said) in [
            ("defaults", defaults.defaults.is_some()),
            ("depends_on", !defaults.depends_on.is_empty()),
            ("steps", !defaults.steps.is_empty()),
            ("outputs", !defaults.outputs.is_empty()),
            ("when", defaults.when.is_some()),
        ] {
            if said {
                problems.push(format!(
                    "`defaults:` is what every job has: `{key}` is that of a job, or of a template"
                ));
            }
        }
        for name in std::mem::take(&mut defaults.extends).into_iter().rev() {
            match whole.get(&name) {
                Some(template) => under(defaults, template, copied)?,
                None if templates.contains_key(&name) => {}
                None => problems.push(format!("`defaults:`: {}", unknown(&name, templates))),
            }
        }
    }
    for (id, job) in jobs {
        for name in std::mem::take(&mut job.extends).into_iter().rev() {
            match whole.get(&name) {
                Some(template) => under(job, template, copied)?,
                None if templates.contains_key(&name) => {}
                None => problems.push(format!("job `{id}`: {}", unknown(&name, templates))),
            }
        }
        if let Some(defaults) = &defaults
            && job.defaults != Some(false)
        {
            under(job, defaults, copied)?;
        }
    }
    Ok(())
}

fn unknown(name: &str, templates: &Jobs) -> String {
    let known: Vec<&str> = templates.keys().map(String::as_str).collect();
    if known.is_empty() {
        format!("it extends `{name}`, and the workflow has no `templates:`")
    } else {
        format!(
            "it extends `{name}`, which is not a template ({})",
            known.join(", ")
        )
    }
}

/// A template with what it takes from others, kept in `whole`; not when it takes itself.
fn template(
    name: &str,
    templates: &Jobs,
    whole: &mut Jobs,
    way: &mut Vec<String>,
    copied: &mut size::Copied,
    problems: &mut Vec<String>,
) -> Result<(), Error> {
    if whole.contains_key(name) {
        return Ok(());
    }
    let Some(written) = templates.get(name) else {
        return Ok(());
    };
    if let Some(at) = way.iter().position(|w| w == name) {
        let mut round = way[at..].to_vec();
        round.push(name.to_owned());
        // Said once, by the first of them.
        if round.iter().min() == Some(&round[0]) {
            problems.push(format!(
                "templates that extend each other: {}",
                round.join(" → ")
            ));
        }
        return Ok(());
    }
    if way.len() >= MOST_NESTED {
        return Err(Error::Invalid(vec![format!(
            "template `{name}`: more than {MOST_NESTED} templates that extend one another"
        )]));
    }
    way.push(name.to_owned());
    let mut job = written.clone();
    for parent in std::mem::take(&mut job.extends).into_iter().rev() {
        if !templates.contains_key(&parent) {
            problems.push(format!(
                "template `{name}`: {}",
                unknown(&parent, templates)
            ));
            continue;
        }
        template(&parent, templates, whole, way, copied, problems)?;
        if let Some(parent) = whole.get(&parent) {
            under(&mut job, parent, copied)?;
        }
    }
    way.pop();
    whole.insert(name.to_owned(), job);
    Ok(())
}

/// Puts the defaults of a file under those of another; the templates they extend, before
/// its own.
pub(crate) fn put(own: &mut Job, before: &Job, copied: &mut size::Copied) -> Result<(), Error> {
    let mut extends = before.extends.clone();
    extends.append(&mut own.extends);
    under(own, before, copied)?;
    own.extends = extends;
    Ok(())
}

/// Fills in what `job` does not say with what `template` says.
fn under(job: &mut Job, template: &Job, copied: &mut size::Copied) -> Result<(), Error> {
    if !copied.fits(template) {
        return Err(Error::Invalid(vec![size::too_long()]));
    }
    // Every field is named: a new one is not forgotten here.
    let Job {
        extends: _,
        defaults,
        runner,
        machine,
        container,
        depends_on,
        condition,
        when,
        manual,
        matrix,
        parallel,
        allow_failure,
        reproducible,
        steps,
        resources,
        retry,
        timeout,
        cache,
        secrets,
        signing,
        env,
        outputs,
        toolchains,
        shell,
        packages,
        services,
    } = template;
    fn option<T: Clone>(own: &mut Option<T>, other: &Option<T>) {
        if own.is_none() {
            own.clone_from(other);
        }
    }
    fn list<T: Clone>(own: &mut Vec<T>, other: &[T]) {
        if own.is_empty() {
            *own = other.to_vec();
        }
    }
    fn map<T: Clone>(own: &mut IndexMap<String, T>, other: &IndexMap<String, T>) {
        let mine = std::mem::replace(own, other.clone());
        own.extend(mine);
    }
    // Two ways to say where a job runs: the job says it one way, the template is not heard.
    if job.runner.is_none() && job.machine.is_none() {
        job.runner.clone_from(runner);
        job.machine.clone_from(machine);
    }
    option(&mut job.defaults, defaults);
    option(&mut job.container, container);
    list(&mut job.depends_on, depends_on);
    option(&mut job.condition, condition);
    option(&mut job.when, when);
    option(&mut job.manual, manual);
    option(&mut job.matrix, matrix);
    option(&mut job.parallel, parallel);
    option(&mut job.allow_failure, allow_failure);
    option(&mut job.reproducible, reproducible);
    list(&mut job.steps, steps);
    option(&mut job.resources, resources);
    option(&mut job.retry, retry);
    option(&mut job.timeout, timeout);
    option(&mut job.cache, cache);
    list(&mut job.secrets, secrets);
    option(&mut job.signing, signing);
    map(&mut job.env, env);
    list(&mut job.outputs, outputs);
    map(&mut job.toolchains, toolchains);
    option(&mut job.shell, shell);
    list(&mut job.packages, packages);
    map(&mut job.services, services);
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{model::Scalar, parse};

    #[test]
    fn every_job_has_the_defaults_unless_it_says_otherwise() {
        let workflow = parse(
            r#"
env: { A: workflow, B: workflow }
defaults:
  extends: base
  timeout: 10m
  retry: { max: 2 }
  env: { A: defaults, C: defaults }
templates:
  base: { runner: linux, shell: bash }
  slow: { timeout: 2h }
  apart: { defaults: false, runner: windows }
jobs:
  usual: { steps: [checkout] }
  slow: { extends: slow, env: { C: job }, steps: [checkout] }
  own: { timeout: 1m, runner: macos, steps: [checkout] }
  none: { defaults: false, runner: macos, steps: [checkout] }
  apart: { extends: apart, steps: [checkout] }
"#,
        )
        .unwrap();
        let of = |id: &str| {
            let job = &workflow.jobs[id];
            let env: Vec<String> = (job.env.iter()).map(|(k, v)| format!("{k}={v}")).collect();
            (
                job.timeout.clone(),
                job.shell.clone(),
                job.retry.is_some(),
                env.join(" "),
            )
        };
        let (ten, bash) = (Some("10m".to_owned()), Some("bash".to_owned()));
        // The variables of the workflow go before those of the defaults.
        let env = "A=workflow C=defaults B=workflow".to_owned();
        assert_eq!(of("usual"), (ten, bash.clone(), true, env.clone()));
        assert_eq!(
            of("slow"),
            (
                Some("2h".into()),
                bash.clone(),
                true,
                "A=workflow C=job B=workflow".into()
            )
        );
        assert_eq!(of("own"), (Some("1m".into()), bash, true, env));
        let nothing = (None, None, false, "A=workflow B=workflow".to_owned());
        assert_eq!(of("none"), nothing);
        assert_eq!(of("apart"), nothing);
    }

    #[test]
    fn what_defaults_cannot_say_is_refused() {
        let said = |defaults: &str| {
            let text =
                format!("defaults: {defaults}\njobs:\n  a: {{ runner: linux, steps: [checkout] }}");
            parse(&text).unwrap_err().to_string()
        };
        assert!(said("{ steps: [checkout] }").contains("`steps` is that of a job"));
        assert!(said("{ depends_on: [a] }").contains("`depends_on` is that of a job"));
        assert!(said("{ defaults: false }").contains("`defaults` is that of a job"));
        assert!(said("{ extends: x }").contains("`defaults:`: it extends `x`"));
        assert!(said("{ timeouts: 1m }").contains("timeouts"));
    }

    #[test]
    fn a_job_has_what_its_templates_say_and_what_it_says_itself_first() {
        let text = r#"
env: { LEVEL: workflow, HOME_PAGE: a }
templates:
  base:
    runner: linux
    timeout: 10m
    env: { LEVEL: base, BASE: "1" }
  rust:
    extends: base
    toolchains: { rust: "1.90", node: 22 }
    cache: cargo
    allow_failure: true
    timeout: 20m
    env: { LEVEL: rust }
  slow: { retry: { max: 2 }, timeout: 1h, manual: true }
jobs:
  test:
    extends: [rust, slow]
    toolchains: { rust: stable }
    allow_failure: false
    env: { OWN: "1" }
    steps: [checkout, { run: cargo test }]
  mac:
    extends: rust
    machine: { os: macos }
    steps: [{ run: "true" }]
  alone:
    runner: linux
    steps: [{ run: "true" }]
"#;
        let workflow = parse(text).unwrap();
        assert_eq!(
            workflow.jobs.keys().collect::<Vec<_>>(),
            ["test", "mac", "alone"]
        );
        let test = &workflow.jobs["test"];
        // The last template named wins over the first, the job over both.
        assert_eq!(test.timeout.as_deref(), Some("1h"));
        assert_eq!(test.manual, Some(true));
        assert_eq!(test.allow_failure, Some(false));
        assert_eq!(test.toolchains["rust"], Scalar::Text("stable".into()));
        assert_eq!(test.toolchains["node"].to_string(), "22");
        assert!(test.cache.is_some() && test.retry.is_some() && test.runner.is_some());
        let env: Vec<String> = test.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(env, ["LEVEL=rust", "HOME_PAGE=a", "BASE=1", "OWN=1"]);
        let mac = &workflow.jobs["mac"];
        assert!(mac.runner.is_none() && mac.machine.is_some());
        assert_eq!(mac.timeout.as_deref(), Some("20m"));
        assert_eq!(mac.allow_failure, Some(true));
        let alone = &workflow.jobs["alone"];
        assert_eq!(alone.env["LEVEL"].to_string(), "workflow");
        assert!(alone.timeout.is_none());

        // The other layout: beside `pipeline:`.
        let text = "templates:\n  t: { runner: linux, steps: [checkout] }\npipeline:\n  name: ci\n  jobs:\n    a: { extends: t }\n";
        assert_eq!(parse(text).unwrap().jobs["a"].steps.len(), 1);
    }

    #[test]
    fn a_template_that_is_not_there_or_takes_itself_is_said() {
        let said = |text: &str| parse(text).unwrap_err().problems().join("\n");
        let job = "jobs:\n  a: { extends: t, runner: linux, steps: [checkout] }\n";
        assert_eq!(
            said(job),
            "job `a`: it extends `t`, and the workflow has no `templates:`"
        );
        assert_eq!(
            said(&format!("templates:\n  u: {{ timeout: 1m }}\n{job}")),
            "job `a`: it extends `t`, which is not a template (u)"
        );
        assert_eq!(
            said(&format!("templates:\n  t: {{ extends: v }}\n{job}")),
            "template `t`: it extends `v`, which is not a template (t)"
        );
        assert_eq!(
            said(&format!(
                "templates:\n  t: {{ extends: u }}\n  u: {{ extends: v }}\n  v: {{ extends: t }}\n{job}"
            )),
            "templates that extend each other: t → u → v → t"
        );
        // Where it is wrong is said, as in a job.
        assert!(said(&format!("templates:\n  t:\n    runer: linux\n{job}")).contains("runer"));
    }
}
