//! The room of the machines. What the jobs running on each hold of it is worked out from
//! those jobs and their plans, every time it is asked: nothing more is kept, so it holds
//! after a restart and on another node.
//!
//! A job that asks for much could wait for ever on machines that small jobs keep busy.
//! Once it has waited [`MAKE_ROOM_AFTER`] for room, it has a [`Claim`] on one machine:
//! given no job that comes after it, that machine empties itself until the job fits. A job
//! kept out for it waits for room too: it has its turn before those that came later.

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
    // Those that run: a server keeps the pipelines of years.
    let live = pipelines.iter().filter(|p| !p.done);
    let plans: HashMap<u64, &Plan> = live.map(|p| (p.id, &*p.plan)).collect();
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
            away: self.asks.away(self.last_seen),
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
    let held = crate::turns::held(&inner.pipelines, &inner.agents);
    for p in (inner.pipelines.iter()).filter(|p| !p.done && !p.paused && !held.contains_key(&p.id))
    {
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
    let machines = |simulated: bool| -> (Vec<Slot>, Vec<&Agent>) {
        inner
            .agents
            .iter()
            .enumerate()
            .filter(|(_, a)| is_simulated(a) == simulated)
            .map(|(n, a)| (a.slot(sidelined[n], taken[n]), a))
            .unzip()
    };
    let (real, played) = (machines(false), machines(true));
    // Every agent that asks for a job comes here: the jobs alike are looked at once.
    let mut projects: Vec<(bool, String)> = Vec::new();
    let mut serving: Vec<(Vec<Slot>, Vec<&Agent>)> = Vec::new();
    let mut found: Vec<((usize, Need, Known), Option<u64>)> = Vec::new();
    let mut claims = Vec::new();
    for (p, i, _) in waiting {
        let planned = &p.plan.jobs[i];
        let simulated = planned.execution == Execution::Simulated;
        if !simulated && over_quota(&inner.quotas, running, &p.source.repository).is_some() {
            continue;
        }
        let whose = (simulated, runix_auth::project_of(&p.source.repository));
        let those = match projects.iter().position(|p| *p == whose) {
            Some(those) => those,
            None => {
                let (slots, agents) = if simulated { &played } else { &real };
                let (slots, agents, _) = among(slots, agents, &whose.1);
                serving.push((slots, agents));
                projects.push(whose);
                serving.len() - 1
            }
        };
        let (slots, agents) = &serving[those];
        let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
        let need = Need::cloned(planned);
        // A replay for some machines only: nothing is held for it on another.
        if let Some((_, those, _)) = crate::rebuild::chosen(p, i, &need, slots, agents)
            && those.len() != agents.len()
        {
            continue;
        }
        let known = inner.history.known(&job_key(p, i), &names);
        let alike = (those, need, known);
        let agent = match found.iter().find(|(a, _)| *a == alike) {
            Some((_, agent)) => *agent,
            None => {
                let (_, need, known) = &alike;
                let on = match runix_scheduler::place_known(need, slots, known) {
                    Placement::On(on) => Some(on),
                    Placement::Wait(_) | Placement::NoRoom(_) => {
                        runix_scheduler::to_empty(need, slots)
                    }
                    Placement::Nowhere(_) => None,
                };
                let agent = on.map(|on| agents[on].seq);
                found.push((alike, agent));
                agent
            }
        };
        if let Some(agent) = agent {
            claims.push(Claim {
                agent,
                priority: p.plan.priority,
                task: Task {
                    pipeline: p.id,
                    job: i,
                },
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
/// by the jobs that go before it. When it waits for that, it waits for room, and says so:
/// with the number of the pipeline alone, as whoever reads it may not see its project.
pub(crate) fn place(
    need: &Need,
    slots: &[Slot],
    agents: &[&Agent],
    known: &Known,
    claims: &[Claim],
) -> Placement {
    let placement = runix_scheduler::place_known(need, slots, known);
    if !matches!(placement, Placement::On(on) if claims.iter().any(|c| c.agent == agents[on].seq)) {
        return placement;
    }
    // The first claim on each machine.
    let claimed: HashMap<u64, &Claim> = claims.iter().rev().map(|c| (c.agent, c)).collect();
    let claim = |i: usize| claimed.get(&agents[i].seq);
    let left: Vec<usize> = (0..slots.len()).filter(|&i| claim(i).is_none()).collect();
    let others: Vec<Slot> = left.iter().map(|&i| slots[i].clone()).collect();
    let of_others = Known {
        warm: left.iter().map(|&i| known.warm(i)).collect(),
        took: left.iter().map(|&i| known.took(i)).collect(),
    };
    let mut why = match runix_scheduler::place_known(need, &others, &of_others) {
        Placement::On(on) => return Placement::On(left[on]),
        Placement::Wait(why) | Placement::NoRoom(why) => vec![why],
        Placement::Nowhere(_) => Vec::new(),
    };
    why.extend((0..slots.len()).filter_map(|i| {
        let claim = claim(i)?;
        let able = slots[i].online && runix_scheduler::fits(need, slots[i].profile).is_ok();
        able.then(|| {
            format!(
                "{}: left to empty itself for pipeline {}, which waited longer for room",
                slots[i].profile.machine.name, claim.task.pipeline
            )
        })
    }));
    Placement::NoRoom(why.join("; "))
}
