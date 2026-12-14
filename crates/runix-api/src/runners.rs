//! Managing the runners: an agent paused takes no new job and finishes those it runs; one
//! resumed takes jobs again; one revoked is refused from then on (it is told so, and
//! stops), and the jobs it ran go back to the queue. Kept over a restart.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use runix_executor::Stream;
use runix_runner::protocol::{JobState, Line};

use crate::{Inner, Refusal, Revoked, Shared, refuse, settle};

/// The agent named by its id, or by its name when no other has it.
fn find(inner: &Inner, agent: &str) -> Result<usize, Refusal> {
    if let Some(i) = inner.agents.iter().position(|a| a.id == agent) {
        return Ok(i);
    }
    let named: Vec<usize> = (0..inner.agents.len())
        .filter(|&i| inner.agents[i].name == agent)
        .collect();
    match named[..] {
        [i] => Ok(i),
        [] => Err(refuse(StatusCode::NOT_FOUND, format!("no agent {agent}"))),
        _ => Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "{} agents are named {agent}: name it by its id ({})",
                named.len(),
                named
                    .iter()
                    .map(|&i| inner.agents[i].id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

fn seconds_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

async fn set_paused(server: Shared, agent: String, paused: bool) -> Response {
    let mut inner = server.inner.lock().await;
    let i = match find(&inner, &agent) {
        Ok(i) => i,
        Err(r) => return r.into_response(),
    };
    if let Some(db) = &server.db {
        let mut row = inner.agents[i].row();
        row.paused = paused;
        if let Err(e) = db.save_agent(&row).await {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    }
    if inner.agents[i].paused != paused {
        inner.agents[i].note(if paused {
            "paused: it takes no new job"
        } else {
            "resumed: it takes jobs again"
        });
    }
    inner.agents[i].paused = paused;
    // The jobs waiting say so at once.
    inner.explain();
    let view = crate::agent_view(&inner.agents[i], std::time::Instant::now());
    Json(view).into_response()
}

/// `POST /api/v1/agents/{agent}/pause`: it takes no new job; it finishes those it runs.
pub(crate) async fn pause(State(server): State<Shared>, Path(agent): Path<String>) -> Response {
    set_paused(server, agent, true).await
}

/// `GET /api/v1/agents/{agent}/log`: the log of an agent, what it said and what the
/// server noted about it, as a job's log is given (`?timestamps=`, `?level=`,
/// `?format=jsonl`).
pub(crate) async fn log(
    State(server): State<Shared>,
    Path(agent): Path<String>,
    Query(asked): Query<crate::LogText>,
) -> Response {
    let how = match asked.rendering() {
        Ok(how) => how,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e).into_response(),
    };
    let inner = server.inner.lock().await;
    let i = match find(&inner, &agent) {
        Ok(i) => i,
        Err(r) => return r.into_response(),
    };
    let lines: Vec<_> = inner.agents[i].log.iter().cloned().collect();
    (
        [(axum::http::header::CONTENT_TYPE, crate::log_type(how))],
        crate::log_text(&lines, 0, how),
    )
        .into_response()
}

/// `POST /api/v1/agents/{agent}/resume`: it takes jobs again.
pub(crate) async fn resume(State(server): State<Shared>, Path(agent): Path<String>) -> Response {
    set_paused(server, agent, false).await
}

/// `DELETE /api/v1/agents/{agent}`: revoked. Its secret is refused from then on (it is
/// told so, and stops); the jobs it ran go back to the queue.
pub(crate) async fn revoke(State(server): State<Shared>, Path(agent): Path<String>) -> Response {
    let mut guard = server.inner.lock().await;
    let inner = &mut *guard;
    let i = match find(inner, &agent) {
        Ok(i) => i,
        Err(r) => return r.into_response(),
    };
    if let Some(db) = &server.db {
        let mut row = inner.agents[i].row();
        row.revoked_at = Some(seconds_now());
        if let Err(e) = db.save_agent(&row).await {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    }
    let gone = inner.agents.remove(i);
    let view = crate::agent_view(&gone, std::time::Instant::now());
    for task in &gone.running {
        let Some(pipeline) = inner.pipeline(task.pipeline) else {
            continue;
        };
        let job = &mut pipeline.jobs[task.job];
        if job.state != JobState::Running {
            continue;
        }
        // Not the fault of the job: it goes back to the queue, whatever its retry.
        job.state = JobState::Queued;
        job.agent = None;
        job.agent_id = None;
        job.queued_at = Some(std::time::Instant::now());
        job.queued = Some(std::time::SystemTime::now());
        job.started = None;
        job.log.push(Line::now(
            Stream::Runix,
            format!(
                "agent {} was revoked: the job goes back to the queue",
                gone.name
            ),
        ));
        settle(pipeline);
    }
    inner.revoked.push(Revoked {
        name: gone.name,
        secret: gone.secret,
        previous: gone.previous,
    });
    inner.explain();
    server.persist(inner).await;
    Json(view).into_response()
}
