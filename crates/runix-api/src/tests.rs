//! The memory of the tests on the server: every pipeline is a run of its commit, every
//! job brings the tests of its reports. Looked at by branch, by runner (the agent that
//! ran the job) and by platform, it tells the failed, slow and flaky tests (passed and
//! failed on the same commit), the duration regressions, and whether the coverage
//! dropped since the pipeline before.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::measured::same_project;
use crate::{Inner, Pipeline, Shared};

/// Which pipelines and jobs to look at.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Filter {
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub runner: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub runs: Option<usize>,
}

impl Filter {
    fn set(value: &Option<String>) -> Option<&str> {
        value.as_deref().filter(|v| !v.is_empty())
    }
}

/// A pipeline that had tests: its number, its commit, and the tests of its jobs, by name.
/// They are shared, not copied: there may be very many, and it is asked for under the lock
/// of the server.
pub(crate) struct Kept(u32, String, Vec<(String, Arc<[runix_tests::TestCase]>)>);

impl Kept {
    /// As a run, each test after the job it is of.
    fn run(self) -> runix_tests::Run {
        let Kept(run, commit, jobs) = self;
        let named = |(job, tests): &(String, Arc<[runix_tests::TestCase]>)| {
            let case = |t: &runix_tests::TestCase| runix_tests::TestCase {
                flaky: None,
                tried_again: false,
                suite: format!("{job} › {}", t.suite),
                ..t.clone()
            };
            tests.iter().map(case).collect::<Vec<_>>()
        };
        runix_tests::Run {
            run,
            // A pipeline runs a commit, as it is: the same code from run to run.
            commit: Some(commit),
            cases: jobs.iter().flat_map(named).collect(),
        }
    }
}

/// The runs (pipelines, the latest first) with the tests the filter keeps.
pub(crate) fn memory(inner: &Inner, filter: &Filter) -> Vec<Kept> {
    let limit = filter.runs.unwrap_or(50).clamp(1, 500);
    let mut runs = Vec::new();
    for pipeline in inner.pipelines.iter().rev() {
        if let Some(branch) = Filter::set(&filter.branch)
            && pipeline.branch.as_deref() != Some(branch)
        {
            continue;
        }
        let mut jobs = Vec::new();
        for (job, planned) in pipeline.jobs.iter().zip(&pipeline.plan.jobs) {
            if job.tests.is_empty() {
                continue;
            }
            if let Some(runner) = Filter::set(&filter.runner)
                && job.agent.as_deref() != Some(runner)
            {
                continue;
            }
            if let Some(platform) = Filter::set(&filter.platform) {
                let on = job
                    .agent_id
                    .as_ref()
                    .and_then(|id| inner.agents.iter().find(|a| &a.id == id))
                    .map(|a| a.profile.machine.platform.as_str());
                if on != Some(platform) {
                    continue;
                }
            }
            jobs.push((planned.id.clone(), job.tests.clone()));
        }
        if jobs.is_empty() {
            continue;
        }
        let run = u32::try_from(pipeline.id).unwrap_or(u32::MAX);
        runs.push(Kept(run, pipeline.source.revision.clone(), jobs));
        if runs.len() >= limit {
            break;
        }
    }
    runs
}

/// How long the tests of the jobs of a new pipeline that share them out between their parts
/// (`split:`) usually take, by the pipelines of the project before it.
pub(crate) fn times(
    before: &[Pipeline],
    new: &Pipeline,
) -> BTreeMap<String, runix_workflow::shards::Times> {
    let of = |job: &str| {
        let runs = before.iter().rev().filter(|p| same_project(p, new));
        let tests = |p: &Pipeline| {
            let jobs = p.jobs.iter().zip(&p.plan.jobs);
            jobs.filter(|(_, planned)| planned.job == job)
                .flat_map(|(ran, _)| ran.tests.iter().cloned())
                .collect::<Vec<_>>()
        };
        let runs = runs.map(tests).filter(|tests| !tests.is_empty());
        runs.take(20).collect::<Vec<_>>()
    };
    (runix_executor::split::sharing(&new.plan).into_iter())
        .map(|(job, names)| {
            let times = runix_executor::split::usual(&of(job), names);
            (job.to_owned(), times)
        })
        .filter(|(_, times)| !times.is_empty())
        .collect()
}

/// The coverage of the last two pipelines the filter keeps that had a coverage report
/// (the latest first): their jobs' reports added up, line by line.
pub(crate) fn coverages(
    inner: &Inner,
    filter: &Filter,
) -> Vec<(u32, runix_tests::coverage::Coverage)> {
    let mut found = Vec::new();
    for pipeline in inner.pipelines.iter().rev() {
        if let Some(branch) = Filter::set(&filter.branch)
            && pipeline.branch.as_deref() != Some(branch)
        {
            continue;
        }
        // Of one job, it is not that of the project.
        if pipeline.alone() {
            continue;
        }
        let mut total: Option<runix_tests::coverage::Coverage> = None;
        for job in &pipeline.jobs {
            let Some(coverage) = &job.coverage else {
                continue;
            };
            if let Some(runner) = Filter::set(&filter.runner)
                && job.agent.as_deref() != Some(runner)
            {
                continue;
            }
            if let Some(platform) = Filter::set(&filter.platform) {
                let on = job
                    .agent_id
                    .as_ref()
                    .and_then(|id| inner.agents.iter().find(|a| &a.id == id))
                    .map(|a| a.profile.machine.platform.as_str());
                if on != Some(platform) {
                    continue;
                }
            }
            total
                .get_or_insert_with(Default::default)
                .merge(coverage.clone());
        }
        if let Some(total) = total {
            found.push((u32::try_from(pipeline.id).unwrap_or(u32::MAX), total));
            if found.len() == 2 {
                break;
            }
        }
    }
    found
}

/// What the memory says for `filter`: the tests, and the coverage. Thousands of tests over
/// hundreds of runs take a while to compare: without the lock of the server, nobody waits.
pub(crate) async fn report(server: &Shared, filter: &Filter, slow: usize) -> runix_tests::Report {
    let (runs, coverages) = {
        let inner = server.inner.lock().await;
        (memory(&inner, filter), coverages(&inner, filter))
    };
    crate::aside(move || {
        let runs: Vec<runix_tests::Run> = runs.into_iter().map(Kept::run).collect();
        let mut report = runix_tests::analyze(&runs, slow);
        report.coverage = runix_tests::coverage_trend(&coverages);
        report
    })
    .await
}

/// `GET /api/v1/tests?branch=&runner=&platform=&runs=`.
pub(crate) async fn api(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(filter): Query<Filter>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    Json(report(&server, &filter, 5).await).into_response()
}
