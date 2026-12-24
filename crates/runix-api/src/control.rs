//! A pipeline, or one of its jobs, cancelled; a pipeline paused and resumed.
//!
//! - Cancelled: its jobs that had not ended end cancelled. A job that runs is stopped by
//!   its agent (told so by the answer to its next heartbeat, within a second while it
//!   runs jobs), which then reports it: it stays cancelled. What depends on a cancelled
//!   job does not run.
//! - Paused: none of its jobs is handed out (those running go on); resumed, they are.
//! - A manual job approved: it is queued, and so are the jobs left out because it
//!   waited (and those left out because of them); the approval is kept with the
//!   pipeline, so a restart keeps it.
//! - What cannot be written to the database is refused (503), and undone: nothing runs that
//!   whoever asked was told did not happen.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_executor::{Status, Stream};
use runix_runner::protocol::{JobState, Line};

use crate::{Pipeline, Refusal, Shared, refuse, settle, view};

/// Cancels a job that has not ended.
fn cancel_job(pipeline: &mut Pipeline, job: usize, why: &str) -> bool {
    let state = &pipeline.jobs[job].state;
    let open = matches!(
        state,
        JobState::Queued | JobState::Running | JobState::Done(Status::WaitingApproval)
    );
    if open {
        let running = *state == JobState::Running;
        let job = &mut pipeline.jobs[job];
        job.state = JobState::Done(Status::Cancelled(why.to_owned()));
        job.waiting = None;
        job.log.push(Line::now(
            Stream::Runix,
            if running {
                format!("{why}: its agent stops it")
            } else {
                why.to_owned()
            },
        ));
    }
    open
}

async fn act(
    server: &crate::Server,
    headers: &HeaderMap,
    id: u64,
    what: impl FnOnce(&mut Pipeline) -> Result<(), Refusal>,
) -> Response {
    if let Err(refusal) = server.user(headers) {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    let Some(pipeline) = inner.pipelines.iter_mut().find(|p| p.id == id) else {
        return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
    };
    let before = server.db.as_ref().map(|_| pipeline.clone());
    if let Err(refusal) = what(pipeline) {
        return refusal.into_response();
    }
    settle(pipeline);
    let paused = pipeline.paused;
    if let (Some(db), Some(before)) = (&server.db, before)
        && let Err(e) = db.set_paused(id, paused).await
    {
        *pipeline = before;
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")).into_response();
    }
    inner.explain();
    server.persist(&mut inner).await;
    let pipeline = inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .expect("found above");
    Json(view(pipeline)).into_response()
}

fn done(pipeline: &Pipeline) -> Result<(), Refusal> {
    if pipeline.done {
        Err(refuse(
            StatusCode::CONFLICT,
            format!("pipeline #{} is done: nothing to change", pipeline.id),
        ))
    } else {
        Ok(())
    }
}

/// `POST /api/v1/pipelines/{pipeline}/cancel`.
pub(crate) async fn cancel(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    act(&server, &headers, id, |pipeline| {
        done(pipeline)?;
        for job in 0..pipeline.jobs.len() {
            cancel_job(pipeline, job, "cancelled with its pipeline");
        }
        Ok(())
    })
    .await
}

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/cancel`.
pub(crate) async fn cancel_one(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, job)): Path<(u64, usize)>,
) -> Response {
    act(&server, &headers, id, |pipeline| {
        if job >= pipeline.jobs.len() {
            return Err(refuse(StatusCode::NOT_FOUND, "no such job"));
        }
        if cancel_job(pipeline, job, "cancelled") {
            Ok(())
        } else {
            Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "job {} has ended: nothing to cancel",
                    pipeline.plan.jobs[job].id
                ),
            ))
        }
    })
    .await
}

/// Queues job `job` again, as new, and the jobs left out because of it (skipped for
/// what they need, not by their own condition), and those left out because of them.
fn requeue(pipeline: &mut Pipeline, job: usize, first: String, others: &str) {
    let mut again = vec![false; pipeline.jobs.len()];
    again[job] = true;
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..pipeline.jobs.len() {
            if again[i]
                || pipeline.plan.jobs[i].skip.is_some()
                || !matches!(pipeline.jobs[i].state, JobState::Done(Status::Skipped(_)))
            {
                continue;
            }
            if pipeline.plan.jobs[i].needs.iter().any(|&n| again[n]) {
                again[i] = true;
                changed = true;
            }
        }
    }
    // It ends again later: its times, its status at the forge and its trace then.
    pipeline.traced = false;
    pipeline.untold.forget();
    for (i, j) in pipeline.jobs.iter_mut().enumerate() {
        if !again[i] {
            continue;
        }
        j.state = JobState::Queued;
        j.waiting = None;
        j.agent = None;
        j.agent_id = None;
        j.started = None;
        j.ended = None;
        j.queued = Some(std::time::SystemTime::now());
        j.queued_at = Some(std::time::Instant::now());
        j.no_room_since = None;
        // What the attempt before kept is not this one's.
        j.artifacts.clear();
        j.tests.clear();
        j.coverage = None;
        j.usage = None;
        j.cache = None;
        j.tools = Default::default();
        j.log.push(Line::now(
            Stream::Runix,
            if i == job {
                first.clone()
            } else {
                others.to_owned()
            },
        ));
    }
}

/// Runs again a job that ended without passing (failed, out of time, cancelled, or no
/// machine for it): it is queued for a new attempt, and so are the jobs left out
/// because it did not pass.
pub(crate) fn retry_job(pipeline: &mut Pipeline, job: usize) -> Result<(), Refusal> {
    let Some(planned) = pipeline.plan.jobs.get(job) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such job"));
    };
    let retried = matches!(
        pipeline.jobs[job].state,
        JobState::Done(
            Status::Failed { .. }
                | Status::TimedOut { .. }
                | Status::Cancelled(_)
                | Status::Unavailable(_)
        )
    );
    if !retried {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "job {} is {}: only a job that ended without passing runs again",
                planned.id,
                crate::observe::state_name(&pipeline.jobs[job].state).replace('_', " ")
            ),
        ));
    }
    let attempt = pipeline.jobs[job].attempts + 1;
    requeue(
        pipeline,
        job,
        format!("run again by hand: attempt {attempt} queued"),
        "queued again: what it waited for runs again",
    );
    Ok(())
}

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/retry`: a job run again.
pub(crate) async fn retry(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, job)): Path<(u64, usize)>,
) -> Response {
    act(&server, &headers, id, |pipeline| retry_job(pipeline, job)).await
}

/// Approves a manual job waiting for an approval: it, and the jobs left out because it
/// waited, are queued again.
pub(crate) fn approve_job(pipeline: &mut Pipeline, job: usize) -> Result<(), Refusal> {
    let Some(planned) = pipeline.plan.jobs.get(job) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such job"));
    };
    if pipeline.jobs[job].state != JobState::Done(Status::WaitingApproval) {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("job {} does not wait for an approval", planned.id),
        ));
    }
    let name = planned.id.clone();
    if !pipeline.approve.contains(&name) {
        pipeline.approve.push(name);
    }
    requeue(
        pipeline,
        job,
        "approved: queued".to_owned(),
        "queued again: what it waited for was approved",
    );
    Ok(())
}

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/approve`: a manual job approved.
pub(crate) async fn approve(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, job)): Path<(u64, usize)>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    match approved(&server, id, job).await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// Approves job `job` of pipeline `id`, keeps the approval, and gives the pipeline.
pub(crate) async fn approved(
    server: &crate::Server,
    id: u64,
    job: usize,
) -> Result<runix_runner::protocol::PipelineView, Refusal> {
    let mut inner = server.inner.lock().await;
    let Some(pipeline) = inner.pipelines.iter_mut().find(|p| p.id == id) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such pipeline"));
    };
    let before = server.db.as_ref().map(|_| pipeline.clone());
    approve_job(pipeline, job)?;
    settle(pipeline);
    let approve = pipeline.approve.clone();
    if let (Some(db), Some(before)) = (&server.db, before)
        && let Err(e) = db.set_approve(id, &approve).await
    {
        *pipeline = before;
        return Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("database: {e}"),
        ));
    }
    inner.explain();
    server.persist(&mut inner).await;
    let pipeline = inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .expect("found above");
    Ok(view(pipeline))
}

/// `POST /api/v1/pipelines/{pipeline}/pause`.
pub(crate) async fn pause(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    act(&server, &headers, id, |pipeline| {
        done(pipeline)?;
        pipeline.paused = true;
        Ok(())
    })
    .await
}

/// `POST /api/v1/pipelines/{pipeline}/approve`: a pipeline of a pull request from a
/// fork that waits for an approval runs. The audit trail says who approved it.
pub(crate) async fn approve_pipeline(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    let Some(pipeline) = inner.pipelines.iter_mut().find(|p| p.id == id) else {
        return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
    };
    if !pipeline.held {
        return refuse(
            StatusCode::CONFLICT,
            format!("pipeline {id} does not wait for an approval"),
        )
        .into_response();
    }
    let before = server.db.as_ref().map(|_| pipeline.clone());
    pipeline.held = false;
    pipeline.paused = false;
    for job in &mut pipeline.jobs {
        if job.waiting.as_deref() == Some(crate::HELD) {
            job.waiting = None;
        }
    }
    settle(pipeline);
    if let (Some(db), Some(before)) = (&server.db, before)
        && let Err(e) = db.set_held(id, false, false).await
    {
        *pipeline = before;
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")).into_response();
    }
    inner.explain();
    server.persist(&mut inner).await;
    let pipeline = inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .expect("found above");
    Json(view(pipeline)).into_response()
}

/// `POST /api/v1/pipelines/{pipeline}/resume`.
pub(crate) async fn resume(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    act(&server, &headers, id, |pipeline| {
        if pipeline.held {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "pipeline {id} is of a pull request from a fork and waits for an approval, not a resume: `runix pipeline approve {id}`, by someone with the approve permission"
                ),
            ));
        }
        pipeline.paused = false;
        for job in &mut pipeline.jobs {
            if job.waiting.as_deref() == Some("the pipeline is paused") {
                job.waiting = None;
            }
        }
        Ok(())
    })
    .await
}
