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

/// What is asked of a pipeline as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    Cancel,
    Pause,
    Resume,
    /// One of a pull request from a fork, that waits for it, runs.
    Approve,
}

/// The answer of the API: the pipeline as it is now.
async fn act(server: &crate::Server, headers: &HeaderMap, id: u64, what: Act) -> Response {
    if let Err(refusal) = server.user(headers) {
        return refusal.into_response();
    }
    match turned(server, id, what).await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// Does it: the pipeline as it is then.
pub(crate) async fn turned(
    server: &crate::Server,
    id: u64,
    what: Act,
) -> Result<runix_runner::protocol::PipelineView, Refusal> {
    changed(server, id, |pipeline| match what {
        Act::Cancel => {
            done(pipeline)?;
            for job in 0..pipeline.jobs.len() {
                cancel_job(pipeline, job, "cancelled with its pipeline");
            }
            Ok(())
        }
        Act::Pause => {
            done(pipeline)?;
            pipeline.paused = true;
            Ok(())
        }
        Act::Resume => resumed(pipeline),
        Act::Approve => {
            if !pipeline.held {
                return Err(refuse(
                    StatusCode::CONFLICT,
                    format!("pipeline {id} does not wait for an approval"),
                ));
            }
            pipeline.held = false;
            pipeline.paused = false;
            no_longer(pipeline, crate::HELD);
            Ok(())
        }
    })
    .await
}

/// Cancels one of its jobs.
pub(crate) async fn cancelled(
    server: &crate::Server,
    id: u64,
    job: usize,
) -> Result<runix_runner::protocol::PipelineView, Refusal> {
    changed(server, id, |pipeline| {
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

async fn changed(
    server: &crate::Server,
    id: u64,
    what: impl FnOnce(&mut Pipeline) -> Result<(), Refusal>,
) -> Result<runix_runner::protocol::PipelineView, Refusal> {
    let mut inner = server.inner.lock().await;
    let Some(pipeline) = inner.pipelines.iter_mut().find(|p| p.id == id) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such pipeline"));
    };
    let before = server.db.as_ref().map(|_| pipeline.clone());
    what(pipeline)?;
    settle(pipeline);
    let (paused, held) = (pipeline.paused, pipeline.held);
    if let (Some(db), Some(before)) = (&server.db, before) {
        let written = if before.held == held {
            db.set_paused(id, paused).await
        } else {
            db.set_held(id, held, paused).await
        };
        if let Err(e) = written {
            *pipeline = before;
            return Err(refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("database: {e}"),
            ));
        }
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

/// Its jobs that waited for that reason wait for it no more.
fn no_longer(pipeline: &mut Pipeline, why: &str) {
    for job in &mut pipeline.jobs {
        if job.waiting.as_deref() == Some(why) {
            job.waiting = None;
        }
    }
}

fn resumed(pipeline: &mut Pipeline) -> Result<(), Refusal> {
    if pipeline.held {
        let id = pipeline.id;
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "pipeline {id} is of a pull request from a fork and waits for an approval, not a resume: `runix pipeline approve {id}`, by someone with the approve permission"
            ),
        ));
    }
    pipeline.paused = false;
    no_longer(pipeline, "the pipeline is paused");
    Ok(())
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
    act(&server, &headers, id, Act::Cancel).await
}

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/cancel`.
pub(crate) async fn cancel_one(
    State(server): State<Shared>,
    headers: HeaderMap,
    crate::JobAt(id, job): crate::JobAt,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    match cancelled(&server, id, job).await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// The jobs that go with job `job` when it is queued again: those left out because of it
/// (skipped for what they need, not by their own condition), and those left out because of
/// them; those that ran because of how it ended (`when: failure`, `when: always`), and those
/// after them.
fn goes_with(pipeline: &Pipeline, job: usize) -> Vec<bool> {
    let mut again = vec![false; pipeline.jobs.len()];
    again[job] = true;
    // Those that ran, and run again.
    let mut ran = vec![false; pipeline.jobs.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..pipeline.jobs.len() {
            let planned = &pipeline.plan.jobs[i];
            if again[i] || planned.skip.is_some() {
                continue;
            }
            let left = matches!(pipeline.jobs[i].state, JobState::Done(Status::Skipped(_)));
            let turned = if planned.when.is_success() {
                let mut needs = planned.needs.iter();
                needs.any(|&n| again[n] && (left || ran[n]))
            } else {
                pipeline.plan.before(i).iter().any(|&n| again[n])
            };
            if turned {
                again[i] = true;
                ran[i] = !left;
                changed = true;
            }
        }
    }
    again
}

/// Queues job `job` again, as new, and those that go with it ([`goes_with`]).
fn requeue(pipeline: &mut Pipeline, job: usize, first: String, others: &str) {
    let again = goes_with(pipeline, job);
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
        j.tests = Default::default();
        j.coverage = None;
        j.findings = None;
        j.mutants = None;
        j.outputs.clear();
        j.measures = None;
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
///
/// A manual job waits for an approval again, unless whoever asks may give it (`approves`):
/// the one it had was for the attempt that ended, perhaps because somebody stopped it.
fn retry_job(pipeline: &mut Pipeline, job: usize, approves: bool) -> Result<(), Refusal> {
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
    let with = goes_with(pipeline, job);
    if let Some(running) = (0..with.len())
        .find(|&i| i != job && with[i] && pipeline.jobs[i].state == JobState::Running)
    {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "job {} runs because of how {} ended, and runs again with it: wait for its end, or cancel it",
                pipeline.plan.jobs[running].id, planned.id
            ),
        ));
    }
    let again = !approves && crate::approved(&pipeline.approve, planned);
    if again {
        // Approved with others (`all`, or every job of its matrix): those still are.
        pipeline.approve = (pipeline.plan.jobs.iter().enumerate())
            .filter(|(i, other)| *i != job && crate::approved(&pipeline.approve, other))
            .map(|(_, other)| other.id.clone())
            .collect();
    }
    let attempt = pipeline.jobs[job].attempts + 1;
    requeue(
        pipeline,
        job,
        if again {
            format!("run again by hand: attempt {attempt} waits for an approval")
        } else {
            format!("run again by hand: attempt {attempt} queued")
        },
        "queued again: what it waited for runs again",
    );
    Ok(())
}

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/retry`: a job run again.
pub(crate) async fn retry(
    State(server): State<Shared>,
    headers: HeaderMap,
    crate::JobAt(id, job): crate::JobAt,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    match retried(&server, &who, id, job).await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// Runs job `job` of pipeline `id` again for `who`, and gives the pipeline.
pub(crate) async fn retried(
    server: &crate::Server,
    who: &runix_auth::Identity,
    id: u64,
    job: usize,
) -> Result<runix_runner::protocol::PipelineView, Refusal> {
    let approves = who.role.can(runix_auth::Permission::Approve);
    decided(server, id, |pipeline| {
        retry_job(pipeline, job, approves)?;
        crate::notify::ends_again(server, id);
        Ok(())
    })
    .await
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
    crate::JobAt(id, job): crate::JobAt,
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
    decided(server, id, |pipeline| {
        approve_job(pipeline, job)?;
        crate::notify::ends_again(server, id);
        Ok(())
    })
    .await
}

/// What somebody decides of a pipeline, its approvals kept, and the pipeline then.
async fn decided(
    server: &crate::Server,
    id: u64,
    what: impl FnOnce(&mut Pipeline) -> Result<(), Refusal>,
) -> Result<runix_runner::protocol::PipelineView, Refusal> {
    let mut inner = server.inner.lock().await;
    let Some(pipeline) = inner.pipelines.iter_mut().find(|p| p.id == id) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such pipeline"));
    };
    let before = server.db.as_ref().map(|_| pipeline.clone());
    what(pipeline)?;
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
    act(&server, &headers, id, Act::Pause).await
}

/// `POST /api/v1/pipelines/{pipeline}/approve`: a pipeline of a pull request from a
/// fork that waits for an approval runs. The audit trail says who approved it.
pub(crate) async fn approve_pipeline(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    act(&server, &headers, id, Act::Approve).await
}

/// `POST /api/v1/pipelines/{pipeline}/resume`.
pub(crate) async fn resume(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    act(&server, &headers, id, Act::Resume).await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use runix_workflow::{Context, Skip, When};

    use super::*;
    use crate::{Inner, ready};

    fn failed() -> Status {
        Status::Failed {
            step: 1,
            code: Some(1),
        }
    }

    fn three_jobs() -> Pipeline {
        let job = |name: &str| format!("  {name}: {{ runner: linux, steps: [checkout] }}\n");
        let source = format!("jobs:\n{}{}{}", job("a"), job("b"), job("c"));
        let mut inner = Inner::default();
        inner.add_pipeline(
            &runix_workflow::parse(&source).unwrap(),
            runix_runner::protocol::Source {
                repository: "https://git.example/app".into(),
                revision: "0".repeat(40),
            },
            &Context::default(),
            Vec::new(),
        );
        inner.pipelines.pop().unwrap()
    }

    /// Runs what may start until the pipeline is done, each job ending as said.
    fn go(pipeline: &mut Pipeline, endings: &[Status; 3]) {
        loop {
            settle(pipeline);
            if pipeline.done {
                return;
            }
            let turn = (0..3).find(|&i| ready(pipeline, i));
            let turn = turn.expect("nobody can go on");
            pipeline.jobs[turn].state = JobState::Done(endings[turn].clone());
        }
    }

    /// The jobs ended the same way; of two jobs that stop a third, either may be named.
    fn same(one: &JobState, other: &JobState) -> bool {
        let skipped = |s: &JobState| matches!(s, JobState::Done(Status::Skipped(_)));
        one == other || skipped(one) && skipped(other)
    }

    /// Every pipeline of three jobs, each run again or approved where it may be: it ends
    /// as a new one whose job ended so the first time.
    #[test]
    fn a_job_run_again_leaves_the_pipeline_as_a_new_one_would() {
        let mut kinds = Vec::new();
        for ending in [
            Status::Passed,
            failed(),
            Status::Unavailable("no machine".into()),
            Status::WaitingApproval,
        ] {
            for (allowed, left, when) in [
                (false, false, When::Success),
                (true, false, When::Success),
                (false, true, When::Success),
                (false, false, When::Failure),
                (false, false, When::Always),
            ] {
                kinds.push((ending.clone(), allowed, left, when));
            }
        }
        let template = three_jobs();
        let look = |needs: usize| {
            let mut again = 0;
            let mut start = template.clone();
            {
                let needed = |bit: usize, n: usize| (needs >> bit & 1 == 1).then_some(n);
                let jobs = &mut Arc::make_mut(&mut start.plan).jobs;
                jobs[1].needs = needed(0, 0).into_iter().collect();
                jobs[2].needs = needed(1, 0).into_iter().chain(needed(2, 1)).collect();
            }
            for case in 0..kinds.len().pow(3) {
                let n = kinds.len();
                let of = [case / n / n, case / n % n, case % n].map(|k| &kinds[k]);
                let endings = of.map(|k| k.0.clone());
                let mut first = start.clone();
                for (job, kind) in Arc::make_mut(&mut first.plan).jobs.iter_mut().zip(of) {
                    job.manual = kind.0 == Status::WaitingApproval;
                    job.allow_failure = kind.1;
                    job.skip = kind.2.then(|| Skip::Condition("tag".into()));
                    job.when = kind.3;
                }
                let fresh = first.clone();
                go(&mut first, &endings);
                for job in 0..3 {
                    let JobState::Done(before) = first.jobs[job].state.clone() else {
                        panic!("not done");
                    };
                    for now in [Status::Passed, failed()] {
                        let mut second = first.clone();
                        let taken = if before == Status::WaitingApproval {
                            approve_job(&mut second, job)
                        } else {
                            retry_job(&mut second, job, true)
                        };
                        assert_eq!(
                            taken.is_ok(),
                            !matches!(before, Status::Passed | Status::Skipped(_))
                        );
                        if taken.is_err() {
                            continue;
                        }
                        let mut endings = endings.clone();
                        endings[job] = now;
                        go(&mut second, &endings);
                        let mut new = fresh.clone();
                        new.approve = second.approve.clone();
                        go(&mut new, &endings);
                        // The jobs after one whose failure is allowed have run: they stay.
                        let had = before.lets_through_as(fresh.plan.jobs[job].allow_failure);
                        for i in (0..3).filter(|&i| !had || i == job) {
                            assert!(
                                same(&second.jobs[i].state, &new.jobs[i].state),
                                "job {i} once {job} runs again, needs {needs}, {of:?}: {:?}, not {:?}",
                                second.jobs[i].state,
                                new.jobs[i].state
                            );
                        }
                        again += 1;
                    }
                }
            }
            again
        };
        let again: usize = std::thread::scope(|scope| {
            let all: Vec<_> = (0..8)
                .map(|needs| scope.spawn(move || look(needs)))
                .collect();
            all.into_iter().map(|one| one.join().unwrap()).sum()
        });
        assert!(again > 20_000, "{again}");
    }
}
