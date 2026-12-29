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
use runix_tests::coverage::Coverage;
use serde::Deserialize;

use crate::folded::{Folded, Tests};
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
pub(crate) struct Kept(u32, String, Vec<(String, Tests)>);

impl Kept {
    /// As a run, each test after the job it is of.
    fn run(self) -> runix_tests::Run {
        let Kept(run, commit, jobs) = self;
        let named = |(job, tests): &(String, Tests)| {
            let case = |t: &runix_tests::TestCase| runix_tests::TestCase {
                flaky: None,
                tried_again: false,
                suite: format!("{job} › {}", t.suite),
                ..t.clone()
            };
            tests.glance().iter().map(case).collect::<Vec<_>>()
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

/// The tests of these runs. They stay open for the next pipeline; those that were folded
/// are opened at once, on every processor: the server waits for them.
fn open(runs: &[Vec<Tests>]) -> Vec<Vec<runix_tests::TestCase>> {
    let of = |run: &Vec<Tests>| {
        let tests: Vec<Arc<Vec<_>>> = run.iter().map(Tests::open).collect();
        tests.iter().flat_map(|t| t.iter().cloned()).collect()
    };
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    let part = runs.len().div_ceil(processors).max(1);
    std::thread::scope(|scope| {
        let parts: Vec<_> = (runs.chunks(part))
            .map(|some| scope.spawn(move || some.iter().map(of).collect::<Vec<_>>()))
            .collect();
        (parts.into_iter())
            .flat_map(|p| p.join().unwrap_or_default())
            .collect()
    })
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
            jobs.filter(|(ran, planned)| planned.job == job && !ran.tests.is_empty())
                .map(|(ran, _)| ran.tests.clone())
                .collect::<Vec<Tests>>()
        };
        let runs = runs.map(tests).filter(|tests| !tests.is_empty());
        open(&runs.take(20).collect::<Vec<_>>())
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
/// (the latest first): the reports of their jobs.
pub(crate) fn coverages(inner: &Inner, filter: &Filter) -> Vec<(u32, Vec<Folded<Coverage>>)> {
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
        let mut reports = Vec::new();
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
            reports.push(coverage.clone());
        }
        if !reports.is_empty() {
            found.push((u32::try_from(pipeline.id).unwrap_or(u32::MAX), reports));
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
        // Added up, line by line.
        let whole = |(run, reports): (u32, Vec<Folded<Coverage>>)| {
            let mut all = Coverage::default();
            for report in reports {
                all.merge((*report.glance()).clone());
            }
            (run, all)
        };
        let coverages: Vec<_> = coverages.into_iter().map(whole).collect();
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
