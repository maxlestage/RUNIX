//! When a job may start, and when it never will: the one rule of a pipeline, followed by
//! `runix run` on this machine as by the server for its agents. Its tests go through every
//! pipeline of three jobs.

use std::collections::BTreeMap;

use runix_workflow::{Plan, PlannedJob, Skip, When};

use crate::Status;

/// What becomes of a job that has not started, from what became of the others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fate {
    /// It will not run: its own condition leaves it out, or a job it needs did not let it
    /// through.
    Left(Status),
    /// A job it needs is not done.
    NotYet,
    /// Every job it needs let it through: it may start.
    Ready,
}

/// The fate of job `i` of the plan, given how each job ended (none while it has not), and
/// what it gave to those after it.
pub fn fate<'a>(
    plan: &'a Plan,
    i: usize,
    ended: impl Fn(usize) -> Option<&'a Status>,
    gave: impl Fn(usize) -> Option<&'a BTreeMap<String, String>>,
) -> Fate {
    let job = &plan.jobs[i];
    if let Some(skip) = &job.skip {
        return Fate::Left(Status::Skipped(match skip {
            Skip::Condition(condition) => format!("if {condition}"),
            Skip::Unaffected(why) => format!("not affected: {why}"),
            Skip::Dependency(other) => format!("{other} will not run"),
        }));
    }
    let mut fate = Fate::Ready;
    if !job.when.is_success() {
        // However those it depends on ended, but for one that waits for somebody: it is as
        // if it had not ended.
        let before = plan.before(i);
        let waits = |n: &&usize| ended(**n) == Some(&Status::WaitingApproval);
        if let Some(&n) = before.iter().find(waits) {
            let other = &plan.jobs[n].id;
            return Fate::Left(Status::Skipped(format!("{other} waits for an approval")));
        }
        // Near or far: one its own condition leaves out has ended before those it needs.
        if before.iter().any(|&n| ended(n).is_none()) {
            return Fate::NotYet;
        }
        if job.when == When::Failure && !failed_before(plan, i, &ended) {
            return Fate::Left(Status::Skipped("no job before it failed".to_owned()));
        }
    }
    for &n in job.needs.iter().filter(|_| job.when.is_success()) {
        match ended(n) {
            None => fate = Fate::NotYet,
            Some(status) if status.lets_through_as(plan.jobs[n].allow_failure) => {}
            Some(status) => {
                let other = &plan.jobs[n].id;
                if matches!(status, Status::Skipped(_)) {
                    return Fate::Left(Status::Skipped(format!("{other} did not run")));
                }
                return Fate::Left(Status::Skipped(match status {
                    Status::WaitingApproval => format!("{other} waits for an approval"),
                    _ => format!("{other} did not pass"),
                }));
            }
        }
    }
    // What a simulated job would give is not known: nor is what depends on it left out.
    let simulated = || {
        let mut before = runix_workflow::outputs::givers(&plan.jobs, i);
        before.any(|n| ended(n) == Some(&Status::Simulated))
    };
    if fate == Fate::Ready
        && let Some(condition) = plan.left_out(i, gave)
        && !simulated()
    {
        return Fate::Left(Status::Skipped(format!("if {condition}")));
    }
    fate
}

/// Whether a job before `i`, near or far, failed without being allowed to, or found no
/// machine.
fn failed_before<'a>(plan: &Plan, i: usize, ended: impl Fn(usize) -> Option<&'a Status>) -> bool {
    plan.before(i).into_iter().any(|n| match ended(n) {
        Some(Status::Unavailable(_)) => true,
        Some(status) => status.is_failure() && !plan.jobs[n].allow_failure,
        None => false,
    })
}

/// The variable that says how the jobs before one that runs after a failure, or always,
/// ended: `success` or `failure`.
pub const BEFORE_STATUS: &str = "RUNIX_BEFORE_STATUS";

/// Tells it to `planned`, the job `i` of the plan, about to start.
pub fn tell<'a>(
    planned: &mut PlannedJob,
    plan: &Plan,
    i: usize,
    ended: impl Fn(usize) -> Option<&'a Status>,
) {
    if !planned.when.is_success() {
        let status = match failed_before(plan, i, ended) {
            true => When::Failure,
            false => When::Success,
        };
        planned
            .env
            .insert(BEFORE_STATUS.to_owned(), status.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FAST_FINISH, Outcome, outcome_among};

    /// How a job may end when it is given its turn.
    fn endings() -> [Status; 8] {
        [
            Status::Passed,
            Status::Failed {
                step: 1,
                code: Some(1),
            },
            Status::TimedOut { step: 1 },
            Status::Unavailable("no machine".into()),
            Status::Cancelled("by hand".into()),
            Status::WaitingApproval,
            Status::Simulated,
            Status::Reused(1),
        ]
    }

    /// Every way a job may be: how it ends, whether its failure is allowed, whether its
    /// own condition leaves it out.
    fn kinds() -> Vec<(Status, bool, bool)> {
        let mut kinds = Vec::new();
        for ending in endings() {
            for allowed in [false, true] {
                for left in [false, true] {
                    kinds.push((ending.clone(), allowed, left));
                }
            }
        }
        kinds
    }

    fn three_jobs() -> Plan {
        let job = |name: &str| format!("  {name}: {{ runner: linux, steps: [checkout] }}\n");
        let source = format!("jobs:\n{}{}{}", job("a"), job("b"), job("c"));
        let workflow = runix_workflow::parse(&source).unwrap();
        runix_workflow::plan(&workflow, &runix_workflow::Context::default())
    }

    /// Every pipeline of three jobs: who needs whom (a job needs jobs before it), and the
    /// kind of each.
    fn every_pipeline(mut look: impl FnMut(&Plan, [&Status; 3])) -> usize {
        let kinds = kinds();
        let mut plan = three_jobs();
        let mut seen = 0;
        for needs in 0..8 {
            let needed = |bit: usize, n: usize| (needs >> bit & 1 == 1).then_some(n);
            plan.jobs[1].needs = needed(0, 0).into_iter().collect();
            plan.jobs[2].needs = needed(1, 0).into_iter().chain(needed(2, 1)).collect();
            for a in &kinds {
                for b in &kinds {
                    for c in &kinds {
                        for (job, kind) in plan.jobs.iter_mut().zip([a, b, c]) {
                            job.allow_failure = kind.1;
                            job.skip = kind.2.then(|| Skip::Condition("tag".into()));
                        }
                        look(&plan, [&a.0, &b.0, &c.0]);
                        seen += 1;
                    }
                }
            }
        }
        seen
    }

    /// Runs the plan: of the jobs that may start, the first ends, or the last.
    fn run(plan: &Plan, endings: [&Status; 3], last_first: bool) -> [Status; 3] {
        let mut ended: [Option<Status>; 3] = [None, None, None];
        while ended.iter().any(Option::is_none) {
            let mut turn = None;
            let mut told = false;
            for i in 0..3 {
                if ended[i].is_some() {
                    continue;
                }
                match fate(plan, i, |n| ended[n].as_ref(), |_| None) {
                    Fate::Left(status) => {
                        ended[i] = Some(status);
                        told = true;
                    }
                    Fate::Ready if turn.is_none() || last_first => turn = Some(i),
                    Fate::Ready | Fate::NotYet => {}
                }
            }
            match turn {
                Some(i) => ended[i] = Some(endings[i].clone()),
                None => assert!(told, "nobody can go on: {ended:?}"),
            }
        }
        ended.map(Option::unwrap)
    }

    fn outcome(plan: &Plan, ended: &[Status; 3]) -> Outcome {
        outcome_among(ended.iter().zip(plan.jobs.iter().map(|j| j.allow_failure)))
    }

    #[test]
    fn a_pipeline_says_what_became_of_its_jobs() {
        let seen = every_pipeline(|plan, endings| {
            let ended = run(plan, endings, false);
            let through = |i: usize| ended[i].lets_through_as(plan.jobs[i].allow_failure);
            let say = || {
                let jobs = plan
                    .jobs
                    .iter()
                    .map(|j| (&j.needs, j.allow_failure, &j.skip));
                format!("{:?}\n{endings:?}\n{ended:?}", jobs.collect::<Vec<_>>())
            };
            for (i, job) in plan.jobs.iter().enumerate() {
                // It has its turn when nothing leaves it out and all it needs let it
                // through, and only then.
                let turn = job.skip.is_none() && job.needs.iter().all(|&n| through(n));
                if turn {
                    assert_eq!(&ended[i], endings[i], "{}", say());
                } else {
                    assert!(matches!(ended[i], Status::Skipped(_)), "{}", say());
                }
            }
            // The worst of its jobs, a failure that is allowed set aside.
            let any = |what: fn(&Status) -> bool| {
                (0..3).any(|i| {
                    what(&ended[i]) && !(plan.jobs[i].allow_failure && ended[i].is_failure())
                })
            };
            let worst = if any(|s| s.is_failure() || matches!(s, Status::Unavailable(_))) {
                Outcome::Failed
            } else if any(|s| matches!(s, Status::Cancelled(_))) {
                Outcome::Cancelled
            } else if any(|s| *s == Status::WaitingApproval) {
                Outcome::Waiting
            } else if any(|s| *s == Status::Simulated) {
                Outcome::Hybrid
            } else {
                Outcome::Passed
            };
            let said = outcome(plan, &ended);
            assert_eq!(said, worst, "{}", say());
            // Green means done: where no condition leaves a job out, each had its turn, and
            // passed or was allowed to fail.
            if matches!(said, Outcome::Passed | Outcome::Hybrid)
                && plan.jobs.iter().all(|j| j.skip.is_none())
            {
                assert!((0..3).all(through), "{}", say());
            }
        });
        assert_eq!(seen, 8 * 32 * 32 * 32);
    }

    /// A job that runs after a failure, or always, after two others that need each other or
    /// not, in every way they may end.
    #[test]
    fn a_job_runs_after_a_failure_only_or_always() {
        let mut turns = [0; 2];
        every_pipeline(|plan, endings| {
            // The kinds of the last are those of this test.
            if plan.jobs[2].allow_failure || plan.jobs[2].skip.is_some() {
                return;
            }
            let mut plan = plan.clone();
            for (when, turns) in [When::Failure, When::Always].into_iter().zip(&mut turns) {
                plan.jobs[2].when = when;
                let ended = run(&plan, endings, false);
                assert!(
                    run(&plan, endings, true)
                        .iter()
                        .zip(&ended)
                        .all(|(one, other)| one == other
                            || matches!((one, other), (Status::Skipped(_), Status::Skipped(_))))
                );
                let before = plan.before(2);
                let any = |what: &dyn Fn(usize) -> bool| before.iter().any(|&n| what(n));
                let waits = any(&|n| ended[n] == Status::WaitingApproval);
                let failed = any(&|n| match &ended[n] {
                    Status::Failed { .. } | Status::TimedOut { .. } => !plan.jobs[n].allow_failure,
                    Status::Unavailable(_) => true,
                    _ => false,
                });
                let turn = !waits && (failed || when == When::Always);
                if turn {
                    assert_eq!(&ended[2], endings[2], "{when} {ended:?}");
                    *turns += 1;
                } else {
                    let why = if waits {
                        "waits for an approval"
                    } else {
                        "no job before it failed"
                    };
                    assert!(
                        matches!(&ended[2], Status::Skipped(said) if said.ends_with(why)),
                        "{when} {ended:?}"
                    );
                }
                // It hides nothing of what it runs after.
                if failed && !waits {
                    assert_eq!(outcome(&plan, &ended), Outcome::Failed, "{ended:?}");
                }
            }
        });
        assert!(turns.iter().all(|&n| n > 1000), "{turns:?}");
    }

    #[test]
    fn the_order_in_which_jobs_end_changes_nothing() {
        every_pipeline(|plan, endings| {
            let (first, last) = (run(plan, endings, false), run(plan, endings, true));
            // Of two jobs that stop a third, either may be the one that is named.
            for (one, other) in first.iter().zip(&last) {
                let skipped = |s: &Status| matches!(s, Status::Skipped(_));
                assert!(
                    one == other || skipped(one) && skipped(other),
                    "{first:?}\n{last:?}"
                );
            }
            let [a, b, c] = first.clone();
            let allowed = plan
                .jobs
                .iter()
                .map(|j| j.allow_failure)
                .collect::<Vec<_>>();
            let told = [(&c, allowed[2]), (&a, allowed[0]), (&b, allowed[1])];
            assert_eq!(outcome_among(told.into_iter()), outcome(plan, &first));
        });
    }

    #[test]
    fn fast_finish_hides_no_job_that_must_pass() {
        let stopped = Status::Cancelled(FAST_FINISH.into());
        every_pipeline(|plan, endings| {
            // The jobs allowed to fail are stopped, all of them, or have ended.
            let whole = run(plan, endings, false);
            let required = || (0..3).filter(|&i| !plan.jobs[i].allow_failure);
            let mut fast = whole.clone();
            for i in 0..3 {
                if plan.jobs[i].allow_failure {
                    fast[i] = stopped.clone();
                }
            }
            let alone = outcome_among(required().map(|i| (&whole[i], false)));
            assert_eq!(outcome(plan, &fast), alone, "{whole:?}");
        });
    }
}
