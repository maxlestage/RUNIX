//! How long the pipelines and the logs of their jobs are kept: a server that runs for years
//! has a database, and a memory, that end by holding what nobody reads. Past
//! `--log-retention` the lines of the logs go, and one says so; past `--pipeline-retention`
//! the pipelines go, whole.
//!
//! What still serves stays, however old: the pipeline of a release, that of what an
//! environment runs, the last one of each branch and the last that passed (what a badge
//! and a comparison tell), one that has artifacts, and one that another kept replays.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use axum::http::StatusCode;
use runix_deploy::DeploymentState;
use runix_executor::Stream;
use runix_runner::protocol::{JobState, Line};

use crate::{Inner, Outcome, Pipeline, Refusal, Server, epoch_millis, outcome, refuse};

/// How many pipelines go at once: the others wait for the server meanwhile.
const AT_ONCE: usize = 64;

/// The branches each repository has now, for those the server knows them of.
type Branches = HashMap<String, BTreeSet<String>>;

/// What went.
#[derive(Default)]
pub(crate) struct Gone {
    pub(crate) pipelines: u64,
    pub(crate) logs: u64,
}

impl Inner {
    /// Whether there was a pipeline `id`, not kept any more.
    pub(crate) fn had(&self, id: u64) -> bool {
        id > 0 && self.pipelines.last().is_some_and(|p| id < p.id)
    }

    /// Why there is no pipeline `id`: never made, or not kept any more.
    pub(crate) fn no_pipeline(&self, id: u64) -> Refusal {
        if self.had(id) {
            let why = format!("pipeline #{id} is not kept any more");
            return refuse(StatusCode::NOT_FOUND, why);
        }
        refuse(StatusCode::NOT_FOUND, "no such pipeline")
    }
}

/// When it began and when it ended, in milliseconds since 1970, as far as its jobs know.
fn times(p: &Pipeline) -> (Option<u64>, Option<u64>) {
    let first = p.jobs.iter().filter_map(|j| j.queued.or(j.started)).min();
    let last = p
        .jobs
        .iter()
        .filter_map(|j| j.ended.or(j.started).or(j.queued))
        .max();
    (first.map(epoch_millis), last.map(epoch_millis))
}

/// The pipelines that serve, whatever their age, but for their artifacts.
fn serving(inner: &Inner, branches: &Branches) -> HashSet<u64> {
    let mut kept: HashSet<u64> = (inner.releases.iter())
        .map(|r| r.provenance.pipeline)
        .collect();
    // Those that wait for somebody to approve one of their jobs are not over, unless
    // another came after them in the same place: that one is approved.
    let mut last = HashSet::new();
    for p in inner.pipelines.iter().rev() {
        let place = (
            &p.source.repository,
            &p.branch,
            &p.tag,
            p.pull_request,
            &p.plan.name,
        );
        if last.insert(place) && outcome(p) == Some(Outcome::Waiting) {
            kept.insert(p.id);
        }
    }
    // What each environment, each preview, runs, and the last thing asked of it.
    let (mut last, mut runs) = (HashSet::new(), HashSet::new());
    for d in inner.deployments.iter().rev() {
        let place = (&d.environment, d.pull_request);
        let newest = last.insert(place);
        let running = d.state == DeploymentState::Succeeded && runs.insert(place);
        let over = matches!(
            d.state,
            DeploymentState::Succeeded | DeploymentState::Failed | DeploymentState::Cancelled
        );
        if newest || running || !over {
            kept.extend(d.pipeline);
        }
    }
    let (mut last, mut passed) = (HashSet::new(), HashSet::new());
    for p in inner.pipelines.iter().rev() {
        // As the badges: what tells the state of a branch.
        if p.pull_request.is_some() || p.alone() || p.plan.jobs.iter().any(|j| j.debug) {
            continue;
        }
        let Some(outcome) = outcome(p) else { continue };
        let known = branches.get(&p.source.repository);
        if let (Some(known), Some(branch)) = (known, &p.branch)
            && !known.contains(branch)
        {
            continue;
        }
        let place = (&p.source.repository, &p.branch, &p.plan.name);
        let newest = last.insert(place);
        // Both asked: the newest may be the last that passed.
        let passes = outcome == Outcome::Passed && passed.insert(place);
        if newest || passes {
            kept.insert(p.id);
        }
    }
    kept
}

/// The pipelines that ended by `before` and that nothing needs, the newest first: one that
/// replays another goes before it.
fn leaving(inner: &Inner, before: u64, mut kept: HashSet<u64>, saved: bool) -> Vec<u64> {
    let mut leaving = Vec::new();
    // One whose jobs know no time (none ever ran) is no older than the next.
    let mut next = None;
    // The last one gives its number to the next: it stays.
    let mut last = true;
    for p in inner.pipelines.iter().rev() {
        let (began, ended) = times(p);
        let ended = ended.or(next);
        next = began.or(next);
        let goes = !std::mem::take(&mut last)
            && p.done
            && (p.stored || !saved)
            && ended.is_some_and(|at| at <= before)
            && !kept.contains(&p.id)
            && p.jobs.iter().all(|j| j.artifacts.is_empty());
        if goes {
            leaving.push(p.id);
        } else {
            kept.extend(p.replay_of);
        }
    }
    leaving
}

/// The logs to empty: those of the pipelines that ended by `before` and serve no more.
fn silent(inner: &Inner, before: u64, kept: &HashSet<u64>) -> Vec<(u64, Vec<usize>)> {
    let mut found = Vec::new();
    for p in &inner.pipelines {
        if !p.done || kept.contains(&p.id) || times(p).1.is_none_or(|at| at > before) {
            continue;
        }
        let jobs: Vec<usize> = (p.jobs.iter().enumerate())
            .filter(|(_, j)| matches!(j.state, JobState::Done(_)))
            // Packed, all of it: nothing of it is on its way to the database.
            .filter(|(_, j)| j.log.is_packed() && !j.to_pack() && !j.log.is_forgotten())
            .map(|(i, _)| i)
            .collect();
        if !jobs.is_empty() {
            found.push((p.id, jobs));
        }
    }
    found
}

/// The time before which something ended too long ago, in milliseconds since 1970.
fn limit(keep: Duration) -> u64 {
    let now = epoch_millis(std::time::SystemTime::now());
    now.saturating_sub(u64::try_from(keep.as_millis()).unwrap_or(u64::MAX))
}

/// A duration as a person says it.
fn long(keep: Duration) -> String {
    let seconds = keep.as_secs();
    let (n, unit) = match seconds {
        s if s >= 86_400 => (s / 86_400, "day"),
        s if s >= 3600 => (s / 3600, "hour"),
        s => (s, "second"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// Lets what is too old go, a few at a time. Stops when the database is away, or when
/// another node leads: the rest goes at a next collection.
pub(crate) async fn collect(server: &Server) -> Gone {
    let mut gone = Gone::default();
    let retention = server.config.retention;
    if retention.pipelines.is_none() && retention.logs.is_none() {
        return gone;
    }
    let branches = match branches(server).await {
        Ok(branches) => branches,
        Err(e) => {
            tracing::error!("the old pipelines and logs are not looked at: {e}");
            return gone;
        }
    };
    if let Some(keep) = retention.pipelines
        && let Err(e) = pipelines(server, limit(keep), &branches, &mut gone.pipelines).await
    {
        tracing::error!("the old pipelines are not all removed: {e}");
        return gone;
    }
    if let Some(keep) = retention.logs
        && let Err(e) = logs(server, keep, &branches, &mut gone.logs).await
    {
        tracing::error!("the old logs are not all removed: {e}");
    }
    gone
}

/// The branches there are, where a webhook tells of them.
async fn branches(server: &Server) -> Result<Branches, runix_db::Error> {
    let mut known = Branches::new();
    let Some(db) = &server.db else {
        return Ok(known);
    };
    for hooked in db.hooked().await? {
        if !hooked.heads {
            continue;
        }
        let heads = db.heads(&hooked.repository).await?;
        let names = (heads.keys())
            .filter_map(|r| r.strip_prefix("refs/heads/"))
            .map(str::to_owned);
        known.insert(hooked.repository, names.collect());
    }
    Ok(known)
}

async fn pipelines(
    server: &Server,
    before: u64,
    branches: &Branches,
    gone: &mut u64,
) -> Result<(), runix_db::Error> {
    loop {
        let mut inner = server.inner.lock().await;
        if server.retired() {
            return Ok(());
        }
        // Looked at again each time: a release, a replay may need one of them since.
        let kept = serving(&inner, branches);
        let mut some = leaving(&inner, before, kept, server.db.is_some());
        some.truncate(AT_ONCE);
        if some.is_empty() {
            return Ok(());
        }
        if let Some(db) = &server.db {
            db.delete_pipelines(&some).await?;
        }
        inner
            .pipelines
            .retain(|p| some.binary_search_by(|id| p.id.cmp(id)).is_err());
        *gone += some.len() as u64;
    }
}

async fn logs(
    server: &Server,
    keep: Duration,
    branches: &Branches,
    gone: &mut u64,
) -> Result<(), runix_db::Error> {
    let line = format!(
        "the log of this job is not kept any more: logs are kept {}",
        long(keep)
    );
    let line = runix_db::Packed::of(&[Line::now(Stream::Runix, line)])?;
    let found = {
        let inner = server.inner.lock().await;
        silent(&inner, limit(keep), &serving(&inner, branches))
    };
    for (id, jobs) in found {
        let mut inner = server.inner.lock().await;
        if server.retired() {
            return Ok(());
        }
        // A release may have been made of it, or a job run again, since.
        if inner.releases.iter().any(|r| r.provenance.pipeline == id) {
            continue;
        }
        let Some(p) = (inner.pipeline(id))
            .filter(|p| p.done && times(p).1.is_some_and(|at| at <= limit(keep)))
        else {
            continue;
        };
        let mut said = Vec::with_capacity(jobs.len());
        for index in jobs {
            let job = &p.jobs[index];
            if job.to_pack() || job.log.is_forgotten() {
                continue;
            }
            said.push((index, job.log.last_words(job.ended.map(epoch_millis))));
        }
        if let Some(db) = &server.db {
            db.forget_logs(id, &line, &said).await?;
        }
        *gone += said.len() as u64;
        for (index, said) in said {
            // Written already: nothing of it is to be written for that.
            let job = &mut p.jobs.list[index];
            job.log.forget(line.clone(), &said, server.place(id, index));
            job.saved_lines = line.lines;
            job.packed_upto = line.lines;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_is_said_as_a_person_does() {
        assert_eq!(long(Duration::from_secs(90 * 86_400)), "90 days");
        assert_eq!(long(Duration::from_secs(86_400)), "1 day");
        assert_eq!(long(Duration::from_secs(7200)), "2 hours");
        assert_eq!(long(Duration::ZERO), "0 seconds");
    }
}
