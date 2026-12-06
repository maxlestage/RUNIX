//! Replays: a past pipeline run again at the same commit with the same plan (the
//! inputs, matrix values and conditions as they were declared), then compared with it,
//! job by job: the same result? the same artifacts, byte for byte (by SHA-256)? and,
//! for context, which tools or system changed on the machine that ran it.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_executor::Status;
use runix_runner::protocol::{Comparison, JobComparison, JobState, JobView, Submitted, Verdict};

use crate::{Job, Pipeline, Shared, refuse, settle, view};

pub(crate) fn describe(status: &Status) -> String {
    match status {
        Status::Passed => "passed".into(),
        Status::Failed { step, code } => match code {
            Some(code) => format!("failed at step {step} (exit code {code})"),
            None => format!("failed at step {step}"),
        },
        Status::TimedOut { step } => format!("out of time at step {step}"),
        Status::Simulated => "simulated".into(),
        Status::Skipped(why) => format!("skipped ({why})"),
        Status::Unavailable(why) => format!("unavailable ({why})"),
        Status::WaitingApproval => "waiting for approval".into(),
        Status::Reused(run) => format!("reused from #{run}"),
        Status::Cancelled(why) => format!("cancelled ({why})"),
    }
}

fn files(job: &JobView) -> BTreeMap<String, String> {
    job.artifacts
        .iter()
        .flat_map(|a| {
            a.files
                .iter()
                .map(move |f| (format!("{}/{}", a.name, f.path), f.sha256.clone()))
        })
        .collect()
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

/// One job of a replay against the same job of the original.
pub(crate) fn compare_job(original: &JobView, replay: &JobView) -> JobComparison {
    let (JobState::Done(before), JobState::Done(after)) = (&original.state, &replay.state) else {
        return JobComparison {
            id: replay.id.clone(),
            verdict: Verdict::Pending,
            differences: Vec::new(),
        };
    };
    let mut differences = Vec::new();
    let mut same = true;
    // The same kind of result (a failure at another step is another result).
    if before != after {
        same = false;
        differences.push(format!(
            "result: {} → {}",
            describe(before),
            describe(after)
        ));
    }
    let (a, b) = (files(original), files(replay));
    for (path, sha) in &a {
        match b.get(path) {
            Some(other) if other != sha => {
                same = false;
                differences.push(format!(
                    "artifact {path}: sha256 {} → {}",
                    short(sha),
                    short(other)
                ));
            }
            None => {
                same = false;
                differences.push(format!("artifact {path}: missing in the replay"));
            }
            _ => {}
        }
    }
    for path in b.keys().filter(|p| !a.contains_key(*p)) {
        same = false;
        differences.push(format!("artifact {path}: new in the replay"));
    }
    // Tools: context, not a difference of the result.
    let tools = |job: &JobView| -> BTreeMap<String, String> {
        job.tools
            .iter()
            .map(|t| (t.name.clone(), t.version.clone()))
            .collect()
    };
    let (ta, tb) = (tools(original), tools(replay));
    for (name, version) in &ta {
        match tb.get(name) {
            Some(other) if other != version => {
                differences.push(format!("tool {name}: {version} → {other}"));
            }
            None if !tb.is_empty() => differences.push(format!("tool {name}: no longer there")),
            _ => {}
        }
    }
    if !ta.is_empty() {
        for name in tb.keys().filter(|n| !ta.contains_key(*n)) {
            differences.push(format!("tool {name}: new ({})", tb[name]));
        }
    }
    JobComparison {
        id: replay.id.clone(),
        verdict: if same {
            Verdict::Identical
        } else {
            Verdict::Different
        },
        differences,
    }
}

/// A replay against its original.
pub(crate) fn comparison(original: &Pipeline, replay: &Pipeline) -> Comparison {
    let (a, b) = (view(original), view(replay));
    let jobs: Vec<JobComparison> = a
        .jobs
        .iter()
        .zip(&b.jobs)
        .map(|(x, y)| compare_job(x, y))
        .collect();
    let reproducible = if jobs.iter().any(|j| j.verdict == Verdict::Pending) {
        None
    } else {
        Some(jobs.iter().all(|j| j.verdict == Verdict::Identical))
    };
    Comparison {
        pipeline: replay.id,
        original: original.id,
        reproducible,
        jobs,
    }
}

/// A new pipeline replaying `id`; its id.
pub(crate) async fn start(server: &crate::Server, id: u64) -> Option<(u64, usize)> {
    let mut inner = server.inner.lock().await;
    let original = inner.pipelines.iter().find(|p| p.id == id)?;
    let new = inner.pipelines.last().map_or(1, |p| p.id + 1);
    let mut pipeline = Pipeline {
        id: new,
        source: original.source.clone(),
        branch: original.branch.clone(),
        tag: original.tag.clone(),
        plan: original.plan.clone(),
        approve: original.approve.clone(),
        jobs: original.plan.jobs.iter().map(|_| Job::queued()).collect(),
        replay_of: Some(id),
        stored: false,
        done: false,
        created: std::time::SystemTime::now(),
        traced: false,
        paused: false,
        pull_request: original.pull_request,
        fork: original.fork,
        status_url: None,
        comments_url: None,
        workflow: None,
    };
    settle(&mut pipeline);
    let count = pipeline.jobs.len();
    inner.pipelines.push(pipeline);
    inner.explain();
    server.persist(&mut inner).await;
    Some((new, count))
}

/// `POST /api/v1/pipelines/{id}/replay`.
pub(crate) async fn replay(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    match start(&server, id).await {
        Some((pipeline, jobs)) => {
            (StatusCode::CREATED, Json(Submitted { pipeline, jobs })).into_response()
        }
        None => refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response(),
    }
}

/// `GET /api/v1/pipelines/{id}/compare`.
pub(crate) async fn compare(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let inner = server.inner.lock().await;
    let Some(replay) = inner.pipelines.iter().find(|p| p.id == id) else {
        return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
    };
    let Some(original) = replay
        .replay_of
        .and_then(|o| inner.pipelines.iter().find(|p| p.id == o))
    else {
        return refuse(StatusCode::BAD_REQUEST, "this pipeline is not a replay").into_response();
    };
    Json(comparison(original, replay)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use runix_runner::protocol::{StoredArtifact, StoredFile, Tool};

    fn job(state: JobState, files: &[(&str, &str)], tools: &[(&str, &str)]) -> JobView {
        JobView {
            allow_failure: false,
            id: "build".into(),
            state,
            agent: None,
            attempts: 1,
            waiting: None,
            artifacts: vec![StoredArtifact {
                name: "dist".into(),
                files: files
                    .iter()
                    .map(|(p, s)| StoredFile {
                        path: p.to_string(),
                        sha256: s.repeat(64 / s.len()),
                        size: 1,
                    })
                    .collect(),
                kept_at: None,
                expires_at: None,
                leaks: Vec::new(),
                signature: None,
            }],
            tools: tools
                .iter()
                .map(|(n, v)| Tool {
                    name: n.to_string(),
                    version: v.to_string(),
                })
                .collect(),
            tests: Vec::new(),
            coverage: None,
            runner: None,
            queued_at: None,
            ready_at: None,
            started_at: None,
            ended_at: None,
            cache: None,
            usage: None,
        }
    }

    #[test]
    fn same_result_and_same_bytes_is_identical_tool_changes_are_noted() {
        let passed = JobState::Done(Status::Passed);
        let a = job(passed.clone(), &[("app", "a")], &[("cargo", "1.90")]);
        let b = job(passed.clone(), &[("app", "a")], &[("cargo", "1.91")]);
        let c = compare_job(&a, &b);
        assert_eq!(c.verdict, Verdict::Identical);
        assert_eq!(c.differences, ["tool cargo: 1.90 → 1.91"]);
    }

    #[test]
    fn other_bytes_or_another_result_is_different() {
        let passed = JobState::Done(Status::Passed);
        let a = job(passed.clone(), &[("app", "a"), ("old", "c")], &[]);
        let b = job(passed.clone(), &[("app", "b"), ("new", "d")], &[]);
        let c = compare_job(&a, &b);
        assert_eq!(c.verdict, Verdict::Different);
        assert_eq!(
            c.differences,
            [
                "artifact dist/app: sha256 aaaaaaaaaaaa → bbbbbbbbbbbb",
                "artifact dist/old: missing in the replay",
                "artifact dist/new: new in the replay",
            ]
        );
        let failed = JobState::Done(Status::Failed {
            step: 2,
            code: Some(1),
        });
        let c = compare_job(&a, &job(failed, &[("app", "a"), ("old", "c")], &[]));
        assert_eq!(c.verdict, Verdict::Different);
        assert_eq!(
            c.differences,
            ["result: passed → failed at step 2 (exit code 1)"]
        );
        let running = job(JobState::Running, &[], &[]);
        assert_eq!(compare_job(&a, &running).verdict, Verdict::Pending);
    }
}
