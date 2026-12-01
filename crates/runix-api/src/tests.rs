//! The memory of the tests on the server: every pipeline is a run of its commit, every
//! job brings the tests of its reports. Looked at by branch, by runner (the agent that
//! ran the job) and by platform, it tells the failed, slow and flaky tests (passed and
//! failed on the same commit) and the duration regressions.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::{Inner, Shared};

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

/// The runs (pipelines, the latest first) with the tests the filter keeps.
pub(crate) fn memory(inner: &Inner, filter: &Filter) -> Vec<runix_tests::Run> {
    let limit = filter.runs.unwrap_or(50).clamp(1, 500);
    let mut runs = Vec::new();
    for pipeline in inner.pipelines.iter().rev() {
        if let Some(branch) = Filter::set(&filter.branch)
            && pipeline.branch.as_deref() != Some(branch)
        {
            continue;
        }
        let mut cases = Vec::new();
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
            cases.extend(job.tests.iter().map(|t| runix_tests::TestCase {
                suite: format!("{} › {}", planned.id, t.suite),
                ..t.clone()
            }));
        }
        if cases.is_empty() {
            continue;
        }
        runs.push(runix_tests::Run {
            run: u32::try_from(pipeline.id).unwrap_or(u32::MAX),
            // A pipeline runs a commit, as it is: the same code from run to run.
            commit: Some(pipeline.source.revision.clone()),
            cases,
        });
        if runs.len() >= limit {
            break;
        }
    }
    runs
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
    let inner = server.inner.lock().await;
    Json(runix_tests::analyze(&memory(&inner, &filter), 5)).into_response()
}
