//! The turns of the pipelines: `concurrency: { group: main, limit: 1 }` in a workflow says
//! that at most one pipeline of that group runs at a time. A group is of a repository: two
//! repositories that name theirs alike do not wait for each other, and a fork, which writes
//! its workflow as it likes, holds none of the pipelines of the repository it comes from.
//!
//! A pipeline has a place while it has something to do: a job that runs, or one ready to.
//! Cancelled, it keeps it until the agents have stopped its jobs: two deployments of a
//! group never cross.
//! Paused, or waiting for someone's approval, it lets the next one go, and waits for a
//! place again once it is resumed or approved. Places go first to those that run, then to
//! those that began, then by priority, then to the oldest.
//!
//! Nothing of it is kept: it is known from the pipelines as they are, after a restart too.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use runix_runner::protocol::JobState;

use crate::{Agent, Pipeline, ready};

/// How the reason a job waits for the group of its pipeline starts.
pub(crate) const GROUP_WAIT: &str = "the concurrency group ";

/// The pipelines whose jobs are not handed out for now, by id, and why.
pub(crate) fn held(pipelines: &[Pipeline], agents: &[Agent]) -> HashMap<u64, String> {
    // Those of which an agent has a job, whatever became of it for the server.
    let on_agents: HashSet<u64> = (agents.iter().filter(|a| a.online))
        .flat_map(|a| a.running.iter().map(|t| t.pipeline))
        .collect();
    let mut groups: HashMap<(String, &str), Vec<_>> = HashMap::new();
    for p in pipelines {
        let Some(concurrency) = &p.plan.concurrency else {
            continue;
        };
        let stops = on_agents.contains(&p.id);
        if p.done && !stops {
            continue;
        }
        let runs = stops || p.jobs.iter().any(|j| j.state == JobState::Running);
        if !runs && (p.paused || !(0..p.jobs.len()).any(|i| ready(p, i))) {
            continue;
        }
        let began = p.jobs.iter().any(|j| j.started.is_some());
        let rank = (!runs, !began, Reverse(p.plan.priority), p.id);
        groups
            .entry((
                runix_auth::project_of(&p.source.repository),
                concurrency.group.trim(),
            ))
            .or_default()
            .push((rank, concurrency.limit));
    }
    let mut held = HashMap::new();
    for ((_, group), mut pipelines) in groups {
        pipelines.sort_by_key(|(rank, _)| *rank);
        let mut in_place: Vec<String> = Vec::new();
        for ((.., id), limit) in pipelines {
            // Each as its own workflow says, which may have changed since the others.
            if in_place.len() < limit as usize {
                in_place.push(format!("#{id}"));
                continue;
            }
            let many = if limit == 1 { "" } else { "s" };
            let why = format!(
                "{GROUP_WAIT}{group}: {limit} pipeline{many} at once, {} before it",
                in_place.join(", ")
            );
            held.insert(id, why);
        }
    }
    held
}
