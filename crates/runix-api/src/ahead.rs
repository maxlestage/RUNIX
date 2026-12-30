//! The needs of a job foreseen: while the jobs it depends on still run, a machine that has
//! room and will most likely run it is told of it, with its heartbeat, and fetches the
//! folders it keeps (`cache: { directories }`) before it is given the job. Only a guess:
//! the job goes to whichever machine asks for it once it is ready, and what was fetched
//! for nothing serves the next job of the repository there.

use runix_executor::Status;
use runix_executor::rule::Fate;
use runix_runner::protocol::{Ahead, JobState, Task};
use runix_scheduler::{Need, Placement, Slot};
use runix_workflow::Execution;

use crate::{Agent, Inner, Pipeline, Server, among, approved, fate, is_simulated, job_key, room};

/// Job `i` of `pipeline` keeps folders and has yet to run.
fn to_run(pipeline: &Pipeline, i: usize) -> bool {
    let planned = &pipeline.plan.jobs[i];
    pipeline.jobs[i].state == JobState::Queued
        && planned.folders.is_some()
        && planned.execution != Execution::Simulated
        && (!planned.manual || approved(&pipeline.approve, planned))
        && !matches!(fate(pipeline, i), Fate::Left(_))
}

/// It waits only for jobs that run: next, if they pass.
fn next(pipeline: &Pipeline, i: usize) -> bool {
    let planned = &pipeline.plan.jobs[i];
    // One for after a failure is not foreseen.
    planned.when.is_success()
        && planned
            .needs
            .iter()
            .all(|&n| match &pipeline.jobs[n].state {
                JobState::Queued => false,
                JobState::Running => true,
                JobState::Done(status) => !matches!(status, Status::Cancelled(_)),
            })
        && (planned.needs.iter()).any(|&n| pipeline.jobs[n].state == JobState::Running)
        && to_run(pipeline, i)
}

/// Whether agent `me` may be given real jobs now.
fn takes_jobs(inner: &mut Inner, me: usize) -> bool {
    let agent = &inner.agents[me];
    agent.running.len() < agent.capacity
        && !agent.stopped
        && !agent.paused
        && agent.settings.quarantine.is_none()
        && agent.noncompliant.is_none()
        && !is_simulated(agent)
        && !inner.sidelined(me)
}

/// Whether agent `me` may read the folders of the job of `task` before it is given it.
pub(crate) fn may_prepare(inner: &mut Inner, me: usize, task: Task) -> bool {
    if !takes_jobs(inner, me) {
        return false;
    }
    let agent = &inner.agents[me];
    (inner.pipelines.iter())
        .find(|p| p.id == task.pipeline && !p.done)
        .filter(|p| task.job < p.jobs.len() && to_run(p, task.job))
        .is_some_and(|p| {
            agent.serves(&runix_auth::project_of(&p.source.repository))
                && runix_scheduler::fits(&Need::cloned(&p.plan.jobs[task.job]), &agent.profile)
                    .is_ok()
        })
}

/// The jobs foreseen that would be placed on agent `me` as things are, the first to be
/// given first.
pub(crate) fn foreseen(inner: &mut Inner, me: usize) -> Vec<Task> {
    // Said with each heartbeat: most of the time, there is none.
    let live = (inner.pipelines.iter()).filter(|p| !p.done && !p.paused);
    let mut coming: Vec<(&Pipeline, usize)> = live
        .flat_map(|p| (0..p.jobs.len()).map(move |i| (p, i)))
        .filter(|(p, i)| next(p, *i))
        .collect();
    coming.sort_by_key(|(p, _)| std::cmp::Reverse(p.plan.priority));
    let coming: Vec<Task> = coming
        .into_iter()
        .map(|(p, job)| Task {
            pipeline: p.id,
            job,
        })
        .collect();
    if coming.is_empty() || !takes_jobs(inner, me) {
        return Vec::new();
    }
    let sidelined: Vec<bool> = (0..inner.agents.len())
        .map(|i| inner.sidelined(i))
        .collect();
    let taken = room::taken(&inner.agents, &inner.pipelines);
    let mine = inner.agents[me].seq;
    // The same order for whichever agent is asked about, for the same answer.
    let real = (inner.agents.iter().enumerate()).filter(|(_, a)| !is_simulated(a));
    let (mut slots, agents): (Vec<Slot>, Vec<&Agent>) = real
        .map(|(n, a)| (a.slot(sidelined[n], taken[n]), a))
        .unzip();
    let mut found = Vec::new();
    for task in coming {
        let Some(p) = inner.pipelines.iter().find(|p| p.id == task.pipeline) else {
            continue;
        };
        let project = runix_auth::project_of(&p.source.repository);
        let (kept, serving, _) = among(&slots, &agents, &project);
        let names: Vec<&str> = serving.iter().map(|a| a.name.as_str()).collect();
        let known = inner.history.known(&job_key(p, task.job), &names);
        let need = Need::cloned(&p.plan.jobs[task.job]);
        if let Placement::On(on) = room::place(&need, &kept, &serving, &known, &[]) {
            let on = serving[on].seq;
            if on == mine {
                found.push(task);
            }
            // The next one goes elsewhere if this one fills it.
            if let Some(at) = agents.iter().position(|a| a.seq == on) {
                slots[at].running += 1;
            }
        }
    }
    found
}

/// What agent `me` is told to prepare: the first job foreseen for it whose folders the
/// server keeps.
pub(crate) fn told(server: &Server, inner: &mut Inner, me: usize) -> Option<Ahead> {
    let vault = server.vault.as_ref().ok()?;
    foreseen(inner, me).into_iter().find_map(|task| {
        let scope = crate::folders::scope_of(inner, me, task).ok()?;
        let kept = server.folders.lock().ok()?;
        if !kept.has(&scope) {
            return None;
        }
        let p = inner.pipelines.iter().find(|p| p.id == task.pipeline)?;
        Some(Ahead {
            task,
            pipeline: p.plan.name.clone(),
            job: p.plan.jobs[task.job].id.clone(),
            repository: p.source.repository.clone(),
            folders_key: vault.folders_key(&p.source.repository),
        })
    })
}
