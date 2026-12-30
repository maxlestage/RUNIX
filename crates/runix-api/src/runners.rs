//! Managing the runners: an agent paused takes no new job and finishes those it runs; one
//! in quarantine has them stopped at once as well, and they go back to the queue; one
//! resumed takes jobs again; one revoked is refused from then on (it is told so, and
//! stops), and the jobs it ran go back to the queue. Kept over a restart.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_auth::Identity;
use runix_executor::Stream;
use runix_runner::protocol::{
    AGENT_HISTORY, AgentDetail, AgentJob, AgentTotals, JobState, Line, Quarantine, SetQuarantine,
    Task,
};

use crate::{Inner, Refusal, Revoked, Shared, refuse, settle};

/// The agent named by its id, or by its name when no other has it, among those `who`
/// manages: one reserved to others is not there.
pub(crate) fn find(inner: &Inner, who: &Identity, agent: &str) -> Result<usize, Refusal> {
    let managed: Vec<usize> = (0..inner.agents.len())
        .filter(|&i| inner.agents[i].managed_by(who))
        .collect();
    if let Some(&i) = managed.iter().find(|&&i| inner.agents[i].id == agent) {
        return Ok(i);
    }
    let named: Vec<usize> = managed
        .into_iter()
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

/// What is asked of an agent.
pub(crate) enum Turn {
    Pause,
    /// It takes jobs again, paused or in quarantine.
    Resume,
    /// For the reason given.
    Quarantine(Option<String>),
}

async fn turned(server: Shared, headers: HeaderMap, agent: String, to: Turn) -> Response {
    let turned = async {
        let who = crate::access::caller(&server, &headers)?;
        let mut inner = server.inner.lock().await;
        let i = turn(&server, &mut inner, &who, &agent, to).await?;
        let taken = crate::room::taken_by(&inner.agents[i], &inner.pipelines);
        Ok::<_, Refusal>(crate::agent_view(&inner.agents[i], taken))
    };
    match turned.await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// The longest reason kept.
const REASON: usize = 500;

/// Pauses, sets aside or resumes an agent `who` manages: where it is.
pub(crate) async fn turn(
    server: &Shared,
    inner: &mut Inner,
    who: &Identity,
    agent: &str,
    to: Turn,
) -> Result<usize, Refusal> {
    let i = find(inner, who, agent)?;
    let was = (
        inner.agents[i].paused,
        inner.agents[i].settings.quarantine.clone(),
    );
    let is = match to {
        Turn::Pause => (true, was.1.clone()),
        Turn::Resume => (false, None),
        Turn::Quarantine(reason) => {
            let reason = reason
                .map(|r| r.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|r| !r.is_empty());
            if reason.as_ref().is_some_and(|r| r.chars().count() > REASON) {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    format!("a reason of {REASON} characters at most"),
                ));
            }
            // Asked again, it is there since the first time.
            let since = was.1.as_ref().map_or_else(
                || crate::epoch_millis(std::time::SystemTime::now()),
                |q| q.since,
            );
            let quarantine = Quarantine {
                reason,
                by: who.name.clone(),
                since,
            };
            (was.0, Some(quarantine))
        }
    };
    if let Some(db) = &server.db {
        let mut row = inner.agents[i].row();
        row.paused = is.0;
        row.settings.quarantine = is.1.clone();
        db.save_agent(&row)
            .await
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    inner.agents[i].paused = is.0;
    inner.agents[i].settings.quarantine = is.1.clone();
    match &is.1 {
        Some(quarantine) if was.1.as_ref() != Some(quarantine) => {
            let its = std::mem::take(&mut inner.agents[i].running);
            let name = inner.agents[i].name.clone();
            let said = quarantine.said();
            inner.agents[i].note(match its.len() {
                0 => format!("{said}: it takes no new job"),
                n => format!("{said}: it takes no new job, and the {n} it runs are taken from it"),
            });
            for task in its {
                inner.agents[i].unseen.remove(&task);
                requeue(inner, task, &format!("agent {name} was put {said}"));
            }
            inner.news = true;
        }
        Some(_) => {}
        None if was != is => inner.agents[i].note(if is.0 {
            "paused: it takes no new job"
        } else {
            "resumed: it takes jobs again"
        }),
        None => {}
    }
    // The jobs waiting say so at once.
    inner.explain();
    server.persist(inner).await;
    server.waits.look();
    Ok(i)
}

/// A job taken from its agent by whoever manages it. Not the fault of the job: it goes back
/// to the queue, whatever its retry.
fn requeue(inner: &mut Inner, task: Task, why: &str) {
    let Some(pipeline) = inner.pipeline(task.pipeline) else {
        return;
    };
    let job = &mut pipeline.jobs[task.job];
    if job.state != JobState::Running {
        return;
    }
    job.state = JobState::Queued;
    job.agent = None;
    job.agent_id = None;
    job.queued_at = Some(std::time::Instant::now());
    job.queued = Some(std::time::SystemTime::now());
    job.started = None;
    job.log.push(Line::now(
        Stream::Runix,
        format!("{why}: the job goes back to the queue"),
    ));
    settle(pipeline);
}

/// `POST /api/v1/agents/{agent}/pause`: it takes no new job; it finishes those it runs.
pub(crate) async fn pause(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
) -> Response {
    turned(server, headers, agent, Turn::Pause).await
}

/// `POST /api/v1/agents/{agent}/quarantine`: set aside at once. The jobs it runs are stopped
/// and go back to the queue, and it takes no other until it is resumed.
pub(crate) async fn quarantine(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
    body: Bytes,
) -> Response {
    let asked: SetQuarantine = if body.is_empty() {
        SetQuarantine::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(asked) => asked,
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        }
    };
    turned(server, headers, agent, Turn::Quarantine(asked.reason)).await
}

/// `GET /api/v1/agents/{agent}/log`: the log of an agent, what it said and what the
/// server noted about it, as a job's log is given (`?timestamps=`, `?level=`,
/// `?format=jsonl`).
pub(crate) async fn log(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
    Query(asked): Query<crate::LogText>,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let how = match asked.rendering() {
        Ok(how) => how,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e).into_response(),
    };
    let inner = server.inner.lock().await;
    let i = match find(&inner, &who, &agent) {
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

/// `GET /api/v1/agents/{agent}`: the agent, the jobs it ran (those whose last attempt it
/// ran, of the pipelines the token sees), the newest first, and what they add up to.
pub(crate) async fn show(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    let i = match find(&inner, &who, &agent) {
        Ok(i) => i,
        Err(r) => return r.into_response(),
    };
    let a = &inner.agents[i];
    let now = crate::epoch_millis(std::time::SystemTime::now());
    let mut totals = AgentTotals::default();
    let mut jobs: Vec<AgentJob> = Vec::new();
    for p in inner
        .pipelines
        .iter()
        .filter(|p| who.covers(&p.source.repository))
    {
        for (n, (j, planned)) in p.jobs.iter().zip(&p.plan.jobs).enumerate() {
            if j.agent_id.as_deref() != Some(a.id.as_str()) {
                continue;
            }
            let started_at = j.started.map(crate::epoch_millis);
            let ended_at = j.ended.map(crate::epoch_millis);
            totals.jobs += 1;
            match &j.state {
                JobState::Running => totals.running += 1,
                JobState::Done(s) if s.is_failure() => totals.failed += 1,
                JobState::Done(s) if s.lets_through() => totals.passed += 1,
                JobState::Done(_) => totals.other += 1,
                JobState::Queued => {}
            }
            if let Some(from) = started_at {
                let to = match j.state {
                    JobState::Running => now,
                    _ => ended_at.unwrap_or(from),
                };
                totals.busy += to.saturating_sub(from);
            }
            jobs.push(AgentJob {
                pipeline: p.id,
                pipeline_name: p.plan.name.clone(),
                repository: p.source.repository.clone(),
                job: n,
                job_id: planned.id.clone(),
                state: j.state.clone(),
                attempts: j.attempts,
                started_at,
                ended_at,
            });
        }
    }
    // The newest first: by when they started, then by pipeline.
    jobs.sort_by_key(|x| std::cmp::Reverse((x.started_at, x.pipeline, x.job)));
    jobs.truncate(AGENT_HISTORY);
    Json(AgentDetail {
        agent: crate::agent_view(a, crate::room::taken_by(a, &inner.pipelines)),
        totals,
        jobs,
    })
    .into_response()
}

/// `POST /api/v1/agents/{agent}/resume`: it takes jobs again.
pub(crate) async fn resume(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
) -> Response {
    turned(server, headers, agent, Turn::Resume).await
}

/// `DELETE /api/v1/agents/{agent}`: revoked. Its secret is refused from then on (it is
/// told so, and stops); the jobs it ran go back to the queue.
pub(crate) async fn revoke(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let mut guard = server.inner.lock().await;
    let inner = &mut *guard;
    let i = match find(inner, &who, &agent) {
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
    let taken = crate::room::taken_by(&gone, &inner.pipelines);
    let view = crate::agent_view(&gone, taken);
    for task in &gone.running {
        requeue(inner, *task, &format!("agent {} was revoked", gone.name));
    }
    inner.revoked.push(Revoked {
        name: gone.name,
        secret: gone.secret,
        previous: gone.previous,
        left: false,
    });
    server.waits.end(gone.seq);
    inner.explain();
    server.persist(inner).await;
    Json(view).into_response()
}

/// `POST /api/v1/agents/leave`: an agent leaves by itself (an ephemeral agent, once it
/// ran its job): it is forgotten as an agent, and its secret refused from then on, as a
/// revoked one, told why. Not while it runs a job.
pub(crate) async fn leave(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let mut guard = server.inner.lock().await;
    let inner = &mut *guard;
    let i = match inner.agent(&headers) {
        Ok(i) => i,
        Err(r) => return r.into_response(),
    };
    let running = inner.agents[i].running.len();
    if running > 0 {
        return refuse(
            StatusCode::CONFLICT,
            format!("it still runs {running} job(s): it leaves once they ended"),
        )
        .into_response();
    }
    if let Some(db) = &server.db {
        let mut row = inner.agents[i].row();
        row.revoked_at = Some(seconds_now());
        row.left = true;
        if let Err(e) = db.save_agent(&row).await {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    }
    let gone = inner.agents.remove(i);
    inner.revoked.push(Revoked {
        name: gone.name,
        secret: gone.secret,
        previous: gone.previous,
        left: true,
    });
    server.waits.end(gone.seq);
    inner.explain();
    server.persist(inner).await;
    StatusCode::NO_CONTENT.into_response()
}
