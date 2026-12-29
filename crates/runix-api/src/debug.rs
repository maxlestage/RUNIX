//! A job debugged, as Travis CI's debug mode: run again, alone, on a machine that can
//! run it, with its environment, its secrets, its container and its services; its
//! checkouts done, a shell opens in its workspace instead of its other steps (written in
//! `$RUNIX_STEPS`, to run one by one), for a limited time. What a person types goes to
//! the server, which hands it to the agent; what the shell prints is the log of the job.
//!
//! Only the roles with the `debug` permission may (owner, admin, maintainer): a shell
//! there sees what the job sees. The audit trail says who opened it and who typed in it,
//! never what.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{self, DebugRequest, JobState, Submitted, Task, Typed};

use crate::{Job, Pipeline, Report, Shared, refuse, running_on, settle};

/// The shell of a job is open for this long when not said.
const DEFAULT_TIME: u64 = 30 * 60;

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/debug`: a new pipeline, of that job
/// alone, to be debugged.
pub(crate) async fn start(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, job)): Path<(u64, usize)>,
    with_key: Option<axum::Extension<crate::idempotency::Asked>>,
    body: Option<Json<DebugRequest>>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let request = body.map(|Json(b)| b).unwrap_or_default();
    let seconds = match request.time.as_deref() {
        None => DEFAULT_TIME,
        Some(text) => match runix_workflow::units::parse_duration(text) {
            Ok(0) => {
                return refuse(StatusCode::BAD_REQUEST, "time: no time at all").into_response();
            }
            Ok(s) if s > protocol::DEBUG_MAX => {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    format!("time: {text} is more than the 2h a shell may stay open"),
                )
                .into_response();
            }
            Ok(s) => s,
            Err(e) => return refuse(StatusCode::BAD_REQUEST, format!("time: {e}")).into_response(),
        },
    };
    let approve_forks = server.rules().approve_forks;
    let mut inner = server.inner.lock().await;
    let Some(original) = inner.pipelines.iter().find(|p| p.id == id) else {
        return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
    };
    if job >= original.plan.jobs.len() {
        return refuse(StatusCode::NOT_FOUND, "no such job").into_response();
    }
    let mut planned = crate::given_to(&original.plan, job, &original.jobs);
    planned.debug = true;
    // Whoever types there gives nothing: no job is after it.
    planned.outputs.clear();
    crate::received::apart(&mut planned, id);
    planned.timeout = Some(seconds);
    planned.needs.clear();
    planned.stage = 0;
    planned.manual = false;
    planned.retry = None;
    planned.cache = None;
    planned.skip = None;
    planned.condition = None;
    planned.when = Default::default();
    planned.allow_failure = false;
    let mut plan = runix_workflow::Plan::clone(&original.plan);
    plan.jobs = vec![planned];
    plan.stages = vec![vec![0]];
    plan.fast_finish = false;
    // A shell open for an hour holds no pipeline back, and waits for none.
    plan.concurrency = None;
    let new = inner.pipelines.last().map_or(1, |p| p.id + 1);
    let mut pipeline = Pipeline {
        id: new,
        source: original.source.clone(),
        branch: original.branch.clone(),
        tag: original.tag.clone(),
        plan: std::sync::Arc::new(plan),
        approve: Vec::new(),
        jobs: vec![Job::queued()].into(),
        replay_of: None,
        rebuild: None,
        stored: false,
        done: false,
        created: std::time::SystemTime::now(),
        traced: false,
        // The code of a fork, run again: it waits for an approval again.
        paused: original.fork && approve_forks,
        held: original.fork && approve_forks,
        pull_request: original.pull_request,
        base: None,
        target: original.target.clone(),
        over: original.over,
        changes: None,
        fork: original.fork,
        // Its result is reported nowhere: it is not a result of the branch.
        status_url: None,
        comments_url: None,
        workflow: None,
        // Its commands are typed by hand: nothing is said of what it makes.
        proven: None,
        attested: None,
        sealed: false,
        proven_saved: false,
        untold: Default::default(),
        asked: with_key.map(|k| k.0.0),
    };
    settle(&mut pipeline);
    inner.keep(pipeline);
    inner.explain();
    server.persist(&mut inner).await;
    (
        StatusCode::CREATED,
        Json(Submitted {
            pipeline: new,
            jobs: 1,
        }),
    )
        .into_response()
}

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/input`: lines typed in its shell.
pub(crate) async fn input(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, job)): Path<(u64, usize)>,
    Json(typed): Json<Typed>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    let Some(pipeline) = inner.pipeline(id) else {
        return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
    };
    if !pipeline.plan.jobs.get(job).is_some_and(|j| j.debug) {
        return refuse(
            StatusCode::CONFLICT,
            "this job is not run to be debugged (`runix job debug`)",
        )
        .into_response();
    }
    let job = &mut pipeline.jobs[job];
    if matches!(job.state, JobState::Done(_)) {
        return refuse(StatusCode::CONFLICT, "its shell is closed: the job ended").into_response();
    }
    if job.typed_end {
        return refuse(StatusCode::CONFLICT, "its input was already ended").into_response();
    }
    job.typed.extend(typed.lines);
    job.typed_end = typed.end;
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/v1/agents/jobs/{pipeline}/{job}/input`: for its agent, what was typed
/// since it last asked.
pub(crate) async fn take(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
    Query(batch): Query<protocol::Batch>,
    // Read, unused: one left unread may close the connection the agent keeps open.
    _body: axum::body::Bytes,
) -> Response {
    let task = Task { pipeline, job };
    let mut inner = server.inner.lock().await;
    match running_on(&mut inner, &headers, task, batch.attempt) {
        Ok(Report::Running(_)) => {}
        Ok(Report::Again) => return Json(Typed::default()).into_response(),
        Err(refusal) => return refusal.into_response(),
    }
    let Some(job) = inner.pipeline(pipeline).and_then(|p| p.jobs.get_mut(job)) else {
        return refuse(StatusCode::NOT_FOUND, "no such job").into_response();
    };
    Json(Typed {
        lines: std::mem::take(&mut job.typed),
        end: job.typed_end,
    })
    .into_response()
}
