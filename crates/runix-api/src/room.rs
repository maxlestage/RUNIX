//! The room of the machines. What the jobs running on each hold of it is worked out from
//! those jobs and their plans, every time it is asked: nothing more is kept, so it holds
//! after a restart and on another node.
//!
//! A job that asks for much could wait for ever on machines that small jobs keep busy.
//! Once it has waited [`MAKE_ROOM_AFTER`] for room, it has a [`Claim`] on one machine:
//! given no job that comes after it, that machine empties itself until the job fits.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use runix_runner::protocol::{MachineLoad, Task};
use runix_scheduler::{Known, Measured, Need, Placement, Slot, Taken};
use runix_workflow::{Execution, Plan, Priority};

use crate::{Agent, Inner, Pipeline, among, is_simulated, job_key, over_quota, ready};

/// How long a job waits for room before a machine is left to empty itself for it.
pub const MAKE_ROOM_AFTER: Duration = Duration::from_secs(5 * 60);

/// What the jobs each agent runs hold of its machine, in the order of `agents`. A job
/// that was cancelled still holds it, until its agent has stopped it.
pub(crate) fn taken(agents: &[Agent], pipelines: &[Pipeline]) -> Vec<Taken> {
    if agents.iter().all(|a| a.running.is_empty()) {
        return vec![Taken::default(); agents.len()];
    }
    let plans: HashMap<u64, &Plan> = pipelines.iter().map(|p| (p.id, &p.plan)).collect();
    agents
        .iter()
        .map(|a| {
            a.running
                .iter()
                .filter_map(|t| plans.get(&t.pipeline)?.jobs.get(t.job))
                .map(|job| Taken::by(job, &a.profile.most))
                .sum()
        })
        .collect()
}

/// [`taken`], for one agent.
pub(crate) fn taken_by(agent: &Agent, pipelines: &[Pipeline]) -> Taken {
    taken(std::slice::from_ref(agent), pipelines)
        .into_iter()
        .sum()
}

impl Agent {
    /// Its machine, as the scheduler sees it; `sidelined` by a fault of the lab.
    pub(crate) fn slot(&self, sidelined: bool, taken: Taken) -> Slot<'_> {
        Slot {
            profile: &self.profile,
            online: self.online && !self.stopped && !sidelined,
            running: self.running.len(),
            capacity: self.capacity,
            taken,
            // Too old a measure says nothing of now.
            measured: self
                .machine
                .as_ref()
                .filter(|_| self.measured_until.is_some_and(|t| Instant::now() < t))
                .map(measured),
        }
    }
}

fn measured(m: &MachineLoad) -> Measured {
    Measured {
        load: m.load.map(|l| l[0]),
        memory: (m.memory_total > 0).then_some(m.memory_available),
    }
}

/// A job that waited long enough for room, and the machine it has a claim on: the one
/// that has room for it now, or the one left to empty itself for it.
pub(crate) struct Claim {
    /// The agent, by its order of registration.
    agent: u64,
    priority: Priority,
    task: Task,
    /// `build of pipeline 12`.
    job: String,
}

/// The claims there are now, those that go first at the head: the highest priority, then
/// the longest wait. Each is on one machine, and jobs alike claim the same one.
pub(crate) fn claims(
    inner: &Inner,
    sidelined: &[bool],
    taken: &[Taken],
    running: &HashMap<String, usize>,
) -> Vec<Claim> {
    let mut waiting: Vec<(&Pipeline, usize, Instant)> = Vec::new();
    for p in inner.pipelines.iter().filter(|p| !p.done && !p.paused) {
        for (i, job) in p.jobs.iter().enumerate() {
            if let Some(since) = job.no_room_since
                && since.elapsed() >= inner.make_room_after
                && ready(p, i)
            {
                waiting.push((p, i, since));
            }
        }
    }
    if waiting.is_empty() {
        return Vec::new();
    }
    waiting.sort_by_key(|(p, i, since)| (std::cmp::Reverse(p.plan.priority), *since, p.id, *i));
    let mut claims = Vec::new();
    for (p, i, _) in waiting {
        let planned = &p.plan.jobs[i];
        let simulated = planned.execution == Execution::Simulated;
        if !simulated && over_quota(&inner.quotas, running, &p.source.repository).is_some() {
            continue;
        }
        let (slots, agents): (Vec<Slot>, Vec<&Agent>) = inner
            .agents
            .iter()
            .enumerate()
            .filter(|(_, a)| is_simulated(a) == simulated)
            .map(|(n, a)| (a.slot(sidelined[n], taken[n]), a))
            .unzip();
        let project = runix_auth::project_of(&p.source.repository);
        let (slots, agents, _) = among(&slots, &agents, &project);
        let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
        let need = Need::of(planned);
        let known = inner.history.known(&job_key(p, i), &names);
        let on = match runix_scheduler::place_known(&need, &slots, &known) {
            Placement::On(on) => Some(on),
            Placement::Wait(_) | Placement::NoRoom(_) => runix_scheduler::to_empty(&need, &slots),
            Placement::Nowhere(_) => None,
        };
        if let Some(on) = on {
            claims.push(Claim {
                agent: agents[on].seq,
                priority: p.plan.priority,
                task: Task {
                    pipeline: p.id,
                    job: i,
                },
                job: format!("{} of pipeline {}", planned.id, p.id),
            });
        }
    }
    claims
}

/// The claims that go before a job: those before its own if it has one, those of its
/// priority or a higher one otherwise.
pub(crate) fn before(claims: &[Claim], task: Task, priority: Priority) -> &[Claim] {
    match claims.iter().position(|c| c.task == task) {
        Some(n) => &claims[..n],
        None => ahead(claims, priority),
    }
}

/// The claims that go before a job that has none.
pub(crate) fn ahead(claims: &[Claim], priority: Priority) -> &[Claim] {
    &claims[..claims.partition_point(|c| c.priority >= priority)]
}

/// Places a job among the machines `slots`, those of `agents`, without the ones claimed
/// by the jobs that go before it; when it waits for that, says so.
pub(crate) fn place(
    need: &Need,
    slots: &[Slot],
    agents: &[&Agent],
    known: &Known,
    claims: &[Claim],
) -> Placement {
    let placement = runix_scheduler::place_known(need, slots, known);
    let claim = |i: usize| claims.iter().find(|c| c.agent == agents[i].seq);
    if !matches!(placement, Placement::On(on) if claim(on).is_some()) {
        return placement;
    }
    let left: Vec<Slot> = slots
        .iter()
        .enumerate()
        .map(|(i, slot)| Slot {
            // No place for this job there.
            capacity: match claim(i) {
                Some(_) => slot.running,
                None => slot.capacity,
            },
            ..slot.clone()
        })
        .collect();
    let kept = || {
        (0..slots.len())
            .filter(|&i| slots[i].online && runix_scheduler::fits(need, slots[i].profile).is_ok())
            .filter_map(|i| {
                Some(format!(
                    "{}: left to empty itself for {}, which waited longer for room",
                    slots[i].profile.machine.name,
                    claim(i)?.job
                ))
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    match runix_scheduler::place_known(need, &left, known) {
        Placement::Wait(why) => Placement::Wait(format!("{why}; {}", kept())),
        Placement::NoRoom(why) => Placement::NoRoom(format!("{why}; {}", kept())),
        placed => placed,
    }
}
