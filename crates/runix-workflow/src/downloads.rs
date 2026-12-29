//! `artifact: { download: NAME }`: which job keeps the artifact a job downloads. It is
//! one it depends on, near or far: nothing is downloaded from a job that may not have
//! run.

use crate::model::Execution;
use crate::plan::{Action, PlannedJob};

/// The names of the artifacts a job keeps.
fn kept(job: &PlannedJob) -> impl Iterator<Item = &str> {
    job.actions.iter().filter_map(|action| match action {
        Action::Artifact { name, .. }
        | Action::Tests {
            artifact: Some(name),
            ..
        } => Some(name.as_str()),
        _ => None,
    })
}

/// The jobs `job` waits for, and those they wait for, in the order of the plan.
pub(crate) fn before(jobs: &[PlannedJob], job: usize) -> Vec<usize> {
    let mut seen = vec![false; jobs.len()];
    let mut next = jobs[job].needs.clone();
    while let Some(n) = next.pop() {
        if !std::mem::replace(&mut seen[n], true) {
            next.extend(&jobs[n].needs);
        }
    }
    (0..jobs.len()).filter(|&n| seen[n]).collect()
}

pub(crate) fn list<'a>(ids: impl Iterator<Item = &'a str>) -> String {
    let ids: Vec<String> = ids.map(|id| format!("`{id}`")).collect();
    ids.join(", ")
}

/// The job that keeps the artifact `name` that `job` downloads (`from` it, when it
/// says), or why there is none.
fn source(
    jobs: &[PlannedJob],
    job: usize,
    name: &str,
    from: Option<&str>,
) -> Result<usize, String> {
    let named = |n: usize| from.is_none_or(|from| jobs[n].id == from || jobs[n].job == from);
    let keeps = |n: usize| kept(&jobs[n]).any(|k| k == name);
    let before = before(jobs, job);
    let found: Vec<usize> = (before.iter().copied())
        .filter(|&n| named(n) && keeps(n))
        .collect();
    match found.as_slice() {
        [one] => Ok(*one),
        [] => Err(why_none(jobs, job, name, from, &before)),
        several => Err(format!(
            "several jobs it depends on keep an artifact `{name}` ({}): {}give each its own name, with a value of the matrix (`{name}-${{{{ matrix.NAME }}}}`)",
            list(several.iter().map(|&n| jobs[n].id.as_str())),
            if from.is_none() {
                "say which with `from: JOB`, or "
            } else {
                ""
            }
        )),
    }
}

fn why_none(
    jobs: &[PlannedJob],
    job: usize,
    name: &str,
    from: Option<&str>,
    before: &[usize],
) -> String {
    let named = |n: usize| from.is_none_or(|from| jobs[n].id == from || jobs[n].job == from);
    if let Some(from) = from {
        if !(0..jobs.len()).any(named) {
            return format!("no job is named `{from}`");
        }
        if !before.iter().any(|&n| named(n)) {
            return format!("it does not depend on `{from}`: add it to its `depends_on`");
        }
    }
    let elsewhere =
        (0..jobs.len()).find(|&n| n != job && named(n) && kept(&jobs[n]).any(|k| k == name));
    if let Some(n) = elsewhere {
        return format!(
            "`{}` keeps the artifact `{name}`, and it does not depend on it: add `{}` to its `depends_on`",
            jobs[n].id, jobs[n].job
        );
    }
    let mut there: Vec<&str> = (before.iter().filter(|&&n| named(n)))
        .flat_map(|&n| kept(&jobs[n]))
        .collect();
    there.sort_unstable();
    there.dedup();
    match (from, there.is_empty()) {
        (None, true) => format!(
            "no job it depends on keeps an artifact `{name}`{}",
            if before.is_empty() {
                " (it depends on none: `depends_on: [JOB]`)"
            } else {
                ""
            }
        ),
        (None, false) => format!(
            "no job it depends on keeps an artifact `{name}` (they keep {})",
            list(there.into_iter())
        ),
        (Some(from), true) => format!("`{from}` keeps no artifact `{name}`"),
        (Some(from), false) => format!(
            "`{from}` keeps no artifact `{name}` (it keeps {})",
            list(there.into_iter())
        ),
    }
}

/// Says in each step that downloads an artifact the very job that keeps it. A job that
/// downloads what a simulated job would have made is simulated too: there is nothing for
/// it to work on. `stages`: the jobs, each after those it needs.
pub(crate) fn resolve(jobs: &mut [PlannedJob], stages: &[Vec<usize>]) {
    for &job in stages.iter().flatten() {
        for step in 0..jobs[job].actions.len() {
            let Action::Download { name, from, .. } = &jobs[job].actions[step] else {
                continue;
            };
            let Ok(found) = source(jobs, job, name, from.as_deref()) else {
                continue;
            };
            let id = jobs[found].id.clone();
            let simulated = jobs[found].execution == Execution::Simulated;
            if let Action::Download { from, .. } = &mut jobs[job].actions[step] {
                *from = Some(id);
            }
            if simulated {
                jobs[job].execution = Execution::Simulated;
            }
        }
    }
}

/// What is wrong with the artifacts the jobs of a plan download: of a matrix, said for
/// its first job.
pub(crate) fn check(jobs: &[PlannedJob]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut said = std::collections::HashSet::new();
    for (i, job) in jobs.iter().enumerate() {
        for (step, action) in job.actions.iter().enumerate() {
            if let Action::Download { name, from, .. } = action
                && let Err(why) = source(jobs, i, name, from.as_deref())
                && said.insert((&job.job, step))
            {
                problems.push(format!(
                    "job `{}`: step {}: download: {why}",
                    job.id,
                    step + 1
                ));
            }
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use crate::{Action, Context, Execution, parse, plan};

    /// The jobs of a workflow: `build` keeps `app`, `deploy` downloads.
    fn workflow(build: &str, deploy: &str, download: &str) -> String {
        format!(
            "jobs:\n  build:\n    runner: linux\n{build}    steps:\n      - run: make\n      - artifact: {{ upload: app, name: app }}\n  test:\n    runner: linux\n    depends_on: [build]\n    steps:\n      - tests: report.xml\n        artifact: reports\n  deploy:\n    runner: linux\n{deploy}    steps:\n      - artifact: {{ download: {download} }}\n"
        )
    }

    fn refused(text: &str) -> String {
        parse(text).unwrap_err().to_string()
    }

    #[test]
    fn a_download_names_the_job_that_keeps_the_artifact() {
        // Of a job it depends on, near or far; the reports of tests are one too.
        for (depends, download, from, to) in [
            ("[build]", "app", "build", "app"),
            ("[test]", "app", "build", "app"),
            (
                "[test]",
                "app, from: build, to: dist/bin",
                "build",
                "dist/bin",
            ),
            ("[test]", "reports, to: .", "test", "."),
        ] {
            let text = workflow("", &format!("    depends_on: {depends}\n"), download);
            let plan = plan(&parse(&text).unwrap(), &Context::default());
            let deploy = &plan.jobs[2];
            assert_eq!(
                deploy.actions[0],
                Action::Download {
                    name: download.split(',').next().unwrap().into(),
                    from: Some(from.into()),
                    to: to.into(),
                    pipeline: None,
                    release: None,
                }
            );
        }
    }

    #[test]
    fn a_download_that_nothing_can_give_is_refused_with_what_to_do() {
        let after = |job: &str| format!("    depends_on: [{job}]\n");
        for (deploy, download, said) in [
            (
                String::new(),
                "app",
                "job `deploy`: step 1: download: `build` keeps the artifact `app`, and it does not depend on it: add `build` to its `depends_on`",
            ),
            (
                String::new(),
                "none",
                "no job it depends on keeps an artifact `none` (it depends on none: `depends_on: [JOB]`)",
            ),
            (
                after("test"),
                "ap",
                "no job it depends on keeps an artifact `ap` (they keep `app`, `reports`)",
            ),
            (
                after("test"),
                "app, from: test",
                "`test` keeps no artifact `app` (it keeps `reports`)",
            ),
            (
                after("build"),
                "reports, from: test",
                "it does not depend on `test`: add it to its `depends_on`",
            ),
            (
                after("build"),
                "app, from: biuld",
                "no job is named `biuld`",
            ),
            (
                after("build"),
                "app, to: ../out",
                "step 1: to: a folder inside the working directory, not `../out`",
            ),
            (
                after("build"),
                "app, name: app",
                "or `artifact: { download: NAME }`, with `from` and `to` when needed",
            ),
        ] {
            let text = refused(&workflow("", &deploy, download));
            assert!(text.contains(said), "{download}: {text}");
        }
    }

    #[test]
    fn the_jobs_of_a_matrix_each_give_their_own() {
        let matrix = "    matrix: { os: [debian, alpine] }\n";
        let after = "    depends_on: [build]\n";
        // One name for two jobs: which one is not known.
        let same = refused(&workflow(matrix, after, "app"));
        assert!(
            same.contains("several jobs it depends on keep an artifact `app` (`build (debian)`, `build (alpine)`): say which with `from: JOB`, or give each its own name, with a value of the matrix (`app-${{ matrix.NAME }}`)"),
            "{same}"
        );
        assert!(refused(&workflow(matrix, after, "app, from: build")).contains("several jobs"));
        assert!(parse(&workflow(matrix, after, "app, from: build (alpine)")).is_ok());
        let named = workflow(
            matrix,
            &format!("{after}{matrix}"),
            "\"app-${{ matrix.os }}\"",
        )
        .replace("name: app ", "name: \"app-${{ matrix.os }}\" ");
        let plan = plan(&parse(&named).unwrap(), &Context::default());
        for job in plan.jobs.iter().filter(|j| j.job == "deploy") {
            let Action::Download { from, to, .. } = &job.actions[0] else {
                panic!("{job:?}");
            };
            let os = &job.matrix["os"];
            assert_eq!(from.as_deref(), Some(format!("build ({os})").as_str()));
            assert_eq!(*to, format!("app-{os}"));
        }
    }

    #[test]
    fn what_works_on_what_was_simulated_is_simulated() {
        let text = workflow("", "    depends_on: [build]\n", "app").replacen(
            "    runner: linux\n",
            "    machine: { os: macos, execution: simulated }\n",
            1,
        );
        let plan = plan(&parse(&text).unwrap(), &Context::default());
        let of = |id: &str| plan.jobs.iter().find(|j| j.id == id).unwrap().execution;
        assert_eq!(of("deploy"), Execution::Simulated);
        // It downloads nothing: it runs.
        assert_eq!(of("test"), Execution::Real);
    }
}
