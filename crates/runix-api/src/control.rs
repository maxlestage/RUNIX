//! A pipeline, or one of its jobs, cancelled; a pipeline paused and resumed.
//!
//! - Cancelled: its jobs that had not ended end cancelled. A job that runs is stopped by
//!   its agent (told so by the answer to its next heartbeat, within a second while it
//!   runs jobs), which then reports it: it stays cancelled. What depends on a cancelled
//!   job does not run.
//! - Paused: none of its jobs is handed out (those running go on); resumed, they are.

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
        job.log.push(Line {
            stream: Stream::Runix,
            text: if running {
                format!("{why}: its agent stops it")
            } else {
                why.to_owned()
            },
        });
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
    if let Err(refusal) = what(pipeline) {
        return refusal.into_response();
    }
    settle(pipeline);
    let paused = pipeline.paused;
    if let Some(db) = &server.db
        && let Err(e) = db.set_paused(id, paused).await
    {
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

/// `POST /api/v1/pipelines/{pipeline}/resume`.
pub(crate) async fn resume(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    act(&server, &headers, id, |pipeline| {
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
