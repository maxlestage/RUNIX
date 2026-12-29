//! What the measures of a job usually are (`measures:`): the median of the last runs of the
//! same job on the branch it is compared with, that a pull request targets or else its own.

use std::collections::BTreeMap;

use runix_tests::measures::{self, Measure, Measures};
use runix_workflow::Action;

use crate::Pipeline;

/// Where the results of a pipeline go, its commit aside: the repository its forge has it in,
/// that of the target for a pull request of a fork.
fn place(p: &Pipeline) -> Option<String> {
    let url = p.status_url.as_ref()?;
    Some(url.replace(&p.source.revision, ""))
}

fn same_project(a: &Pipeline, b: &Pipeline) -> bool {
    a.plan.name == b.plan.name
        && (a.source.repository == b.source.repository
            || place(a).is_some_and(|mine| place(b) == Some(mine)))
}

/// For each job of the pipeline at `p` that has a `measures:` step, what its measures
/// usually are.
pub(crate) fn usual(pipelines: &[Pipeline], p: usize) -> BTreeMap<usize, Vec<Measure>> {
    let pipeline = &pipelines[p];
    let measuring = (pipeline.plan.jobs.iter().enumerate())
        .filter(|(_, job)| (job.actions.iter()).any(|a| matches!(a, Action::Measures { .. })));
    let Some(branch) = pipeline.base.as_deref().or(pipeline.branch.as_deref()) else {
        return BTreeMap::new();
    };
    measuring
        .map(|(i, job)| {
            let runs = (pipelines.iter().rev())
                .filter(|p| p.id < pipeline.id && p.pull_request.is_none())
                .filter(|p| p.branch.as_deref() == Some(branch) && same_project(p, pipeline))
                .filter_map(|p| {
                    let at = p.plan.jobs.iter().position(|j| j.id == job.id)?;
                    p.jobs[at].measures.as_ref()
                });
            (i, measures::usual(runs))
        })
        .collect()
}

/// The measures of a pipeline that are not what they usually are, the worst first, with
/// their job and how much worse they are, in percent.
pub(crate) fn changed(pipeline: &Pipeline) -> Vec<(&str, &Measure, f64)> {
    let mut all: Vec<_> = (pipeline.plan.jobs.iter().zip(pipeline.jobs.iter()))
        .filter_map(|(planned, job)| Some((planned.id.as_str(), job.measures.as_ref()?)))
        .flat_map(|(id, m)| m.worst().into_iter().map(move |(m, worse)| (id, m, worse)))
        .filter(|(_, _, worse)| worse.abs() >= measures::NOTABLE)
        .collect();
    all.sort_by(|a, b| b.2.total_cmp(&a.2));
    all
}

/// All the measures of a pipeline: its jobs that have some.
pub(crate) fn of(pipeline: &Pipeline) -> impl Iterator<Item = (&str, &Measures)> {
    (pipeline.plan.jobs.iter().zip(pipeline.jobs.iter()))
        .filter_map(|(planned, job)| Some((planned.id.as_str(), job.measures.as_ref()?)))
}
