//! `outputs: [VERSION]`: the variables a job gives to the jobs that depend on it, near or
//! far, out of those its steps write in `$RUNIX_ENV`.

use std::collections::BTreeMap;

use crate::downloads::{before, list};
use crate::model::Execution;
use crate::plan::PlannedJob;

/// The most a job gives.
pub const MOST: usize = 64;

/// The jobs `job` is given variables by, in the order of the plan.
pub fn givers(jobs: &[PlannedJob], job: usize) -> impl Iterator<Item = usize> {
    let before = before(jobs, job);
    before.into_iter().filter(|&n| !jobs[n].outputs.is_empty())
}

/// The variables the jobs `job` depends on gave it, as `of` says what each gave: the job
/// that gave it, its name and its value.
pub fn given<'a>(
    jobs: &'a [PlannedJob],
    job: usize,
    of: impl Fn(usize) -> Option<&'a BTreeMap<String, String>>,
) -> Vec<(usize, &'a str, &'a str)> {
    let mut given = Vec::new();
    // Most plans have none: nothing is looked for.
    if jobs.iter().all(|j| j.outputs.is_empty()) {
        return given;
    }
    for giver in givers(jobs, job) {
        let Some(values) = of(giver) else { continue };
        for name in &jobs[giver].outputs {
            if let Some(value) = values.get(name) {
                given.push((giver, name.as_str(), value.as_str()));
            }
        }
    }
    given
}

/// `planned`, the job `job` of the plan, with the variables the jobs it depends on gave it:
/// instead of those of the workflow of the same name.
pub fn give<'a>(
    planned: &mut PlannedJob,
    jobs: &'a [PlannedJob],
    job: usize,
    of: impl Fn(usize) -> Option<&'a BTreeMap<String, String>>,
) {
    for (giver, name, value) in given(jobs, job, of) {
        planned.env.insert(name.to_owned(), value.to_owned());
        planned
            .given
            .push(format!("{name}, from {}", jobs[giver].id));
    }
}

/// A job given variables by a simulated job is simulated too: there is nothing for it to
/// work on. `stages`: the jobs, each after those it needs.
pub(crate) fn resolve(jobs: &mut [PlannedJob], stages: &[Vec<usize>]) {
    if jobs.iter().all(|j| j.outputs.is_empty()) {
        return;
    }
    for &job in stages.iter().flatten() {
        if givers(jobs, job).any(|n| jobs[n].execution == Execution::Simulated) {
            jobs[job].execution = Execution::Simulated;
        }
    }
}

/// What is wrong with what the jobs of a plan give: of a matrix, said for its first job.
pub(crate) fn check(jobs: &[PlannedJob]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut said = std::collections::HashSet::new();
    for (i, job) in jobs.iter().enumerate() {
        let mut say = |what: &str, message: String| {
            if said.insert((job.job.clone(), what.to_owned())) {
                problems.push(format!("job `{}`: {message}", job.id));
            }
        };
        if job.outputs.len() > MOST {
            say("", format!("outputs: more than {MOST} variables"));
        }
        for (at, name) in job.outputs.iter().enumerate() {
            if let Err(why) = crate::named(name) {
                say(name, format!("output `{name}`: {why}"));
            } else if job.secrets.contains(name) {
                say(
                    name,
                    format!("output `{name}`: a secret is given to no other job"),
                );
            } else if job.outputs[..at].contains(name) {
                say(name, format!("output `{name}`: it is there twice"));
            }
        }
        let mut from: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for giver in givers(jobs, i) {
            for name in &jobs[giver].outputs {
                from.entry(name).or_default().push(&jobs[giver].id);
            }
        }
        let tested = (job.condition.as_deref()).and_then(|c| crate::condition::parse(c).ok());
        for name in tested.iter().flat_map(|c| c.outputs()) {
            if !from.contains_key(name) {
                say(
                    name,
                    format!(
                        "if: no job it depends on gives `{name}` (its `outputs: [{name}]`){}",
                        if from.is_empty() {
                            String::new()
                        } else {
                            format!(", they give {}", list(from.keys().copied()))
                        }
                    ),
                );
            }
        }
        for (name, givers) in from {
            if givers.len() > 1 && givers.iter().any(|g| *g != givers[0]) {
                let matrix = jobs
                    .iter()
                    .any(|j| j.id == givers[0] && !j.matrix.is_empty());
                say(
                    name,
                    format!(
                        "several jobs it depends on give it `{name}` ({}): give each a name of its own{}",
                        list(givers.into_iter()),
                        if matrix {
                            format!(
                                ", with a value of the matrix (`{name}_${{{{ matrix.NAME }}}}`)"
                            )
                        } else {
                            String::new()
                        }
                    ),
                );
            } else if job.secrets.iter().any(|s| s == name) {
                say(
                    name,
                    format!(
                        "`{name}` is a secret of it, and what `{}` gives it",
                        givers[0]
                    ),
                );
            }
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Context, parse, plan};

    const CHAIN: &str = "
env: { VERSION: none }
jobs:
  version: { runner: linux, outputs: [VERSION, NOTES], steps: [run: 'x'] }
  build: { runner: linux, depends_on: version, steps: [run: 'x'] }
  ship: { runner: linux, depends_on: build, env: { VERSION: mine }, steps: [run: 'x'] }
  apart: { runner: linux, steps: [run: 'x'] }
";

    #[test]
    fn a_job_is_given_what_those_before_it_gave_near_or_far() {
        let plan = plan(&parse(CHAIN).unwrap(), &Context::default());
        let gave = BTreeMap::from([
            ("VERSION".to_owned(), "1.2".to_owned()),
            // Not one it says it gives.
            ("OTHER".to_owned(), "x".to_owned()),
        ]);
        let of = |i: usize| {
            let mut job = plan.jobs[i].clone();
            give(&mut job, &plan.jobs, i, |n| (n == 0).then_some(&gave));
            (job.env["VERSION"].clone(), job.env.len(), job.given)
        };
        let from = vec!["VERSION, from version".to_owned()];
        assert_eq!(of(0), ("none".into(), 1, vec![]));
        assert_eq!(of(1), ("1.2".into(), 1, from.clone()));
        assert_eq!(of(2), ("1.2".into(), 1, from));
        assert_eq!(of(3), ("none".into(), 1, vec![]));
    }

    #[test]
    fn each_job_of_a_matrix_gives_a_name_of_its_own() {
        let text = |name: &str| {
            format!(
                "jobs:\n  build:\n    runner: linux\n    matrix: {{ cpu: [arm64, x86_64] }}\n    outputs: ['{name}']\n    steps: [run: x]\n  ship: {{ runner: linux, depends_on: build, steps: [run: x] }}\n"
            )
        };
        let workflow = parse(&text("DIGEST_${{ matrix.cpu }}")).unwrap();
        let plan = plan(&workflow, &Context::default());
        assert_eq!(plan.jobs[0].outputs, ["DIGEST_arm64"]);
        assert_eq!(plan.jobs[1].outputs, ["DIGEST_x86_64"]);
        let e = parse(&text("DIGEST")).unwrap_err().to_string();
        assert!(
            e.contains(
                "several jobs it depends on give it `DIGEST` (`build (arm64)`, `build (x86_64)`)"
            ),
            "{e}"
        );
        assert!(e.contains("DIGEST_${{ matrix.NAME }}"), "{e}");
    }

    #[test]
    fn what_cannot_be_given_is_refused() {
        for (job, after, why) in [
            ("outputs: [1A]", "", "a name of letters, digits and `_`"),
            ("outputs: [A-B]", "", "a name of letters, digits and `_`"),
            ("outputs: [RUNIX_RUN]", "", "the names starting with RUNIX"),
            ("outputs: [PATH]", "", "RUNIX sets it"),
            ("outputs: [A, A]", "", "there twice"),
            (
                "outputs: [T], secrets: [T]",
                "",
                "a secret is given to no other job",
            ),
            (
                "outputs: [T]",
                ", secrets: [T]",
                "`T` is a secret of it, and what `a` gives it",
            ),
        ] {
            let text = format!(
                "jobs:\n  a: {{ runner: linux, {job}, steps: [run: x] }}\n  b: {{ runner: linux, depends_on: a{after}, steps: [run: x] }}\n"
            );
            let e = parse(&text).unwrap_err().to_string();
            assert!(e.contains(why), "{job}: {e}");
        }
        for (condition, why) in [
            (
                "outputs.B",
                "if: no job it depends on gives `B` (its `outputs: [B]`), they give `A`",
            ),
            ("outputs.A == 'x' && nothing", "unknown variable `nothing`"),
        ] {
            let text = format!(
                "jobs:\n  a: {{ runner: linux, outputs: [A], steps: [run: x] }}\n  b: {{ runner: linux, depends_on: a, if: \"{condition}\", steps: [run: x] }}\n"
            );
            let e = parse(&text).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        let alone = "jobs:\n  b: { runner: linux, if: outputs.B, steps: [run: x] }\n";
        let e = parse(alone).unwrap_err().to_string();
        assert!(e.contains("if: no job it depends on gives `B`"), "{e}");
        let e =
            parse("defaults: { outputs: [A] }\njobs:\n  a: { runner: linux, steps: [run: x] }\n")
                .unwrap_err()
                .to_string();
        assert!(e.contains("`outputs` is that of a job"), "{e}");
    }

    #[test]
    fn what_a_simulated_job_would_give_is_given_to_simulated_jobs() {
        let text = "
jobs:
  a: { machine: { os: linux, execution: simulated }, outputs: [A], steps: [run: x] }
  b: { runner: linux, depends_on: a, steps: [run: x] }
  c: { runner: linux, depends_on: b, steps: [run: x] }
  d: { runner: linux, steps: [run: x] }
";
        let plan = plan(&parse(text).unwrap(), &Context::default());
        let simulated = |i: usize| plan.jobs[i].execution == Execution::Simulated;
        assert_eq!([0, 1, 2, 3].map(simulated), [true, true, true, false]);
    }
}
