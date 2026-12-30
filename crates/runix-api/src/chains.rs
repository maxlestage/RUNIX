//! Pipelines started by the end of others: `trigger: pipeline:` of a workflow names
//! pipelines of other repositories (`{ repository, name, branches, when }`), and one of
//! its own starts at the head of its branch each time one of them ends so, with the event
//! `pipeline`.
//!
//! What a branch waits for is kept as its schedules are, from the workflow a push brings
//! ([`crate::cron::remember`]), and looked at as often. A pipeline names the one that
//! started it, and how that one ended ([`name`]), written with it: a server that starts
//! again knows what it had started, and starts what ended meanwhile.
//!
//! Only between repositories of one owner, on one host: whoever writes a workflow would
//! learn how the pipelines of others end. Pull requests start none, nor do replays. A
//! branch does not start again from what it started itself.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use runix_executor::Outcome;
use runix_runner::protocol::Source;
use runix_workflow::model::After;
use runix_workflow::{Context, GitEvent};

use crate::cron::{Entry, LATE};
use crate::{Inner, Origin, Pipeline, Shared};

/// Under what a pipeline keeps the one that started it. No token has such a name.
const BY: &str = "(pipeline)";

/// The pipeline that ended, for the one it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Upstream {
    id: u64,
    repository: String,
    branch: Option<String>,
    commit: String,
    result: &'static str,
}

impl Upstream {
    /// The variables that say it, in every step.
    pub(crate) fn variables(&self) -> [(&'static str, String); 5] {
        [
            ("RUNIX_UPSTREAM_PIPELINE", self.id.to_string()),
            ("RUNIX_UPSTREAM_REPOSITORY", self.repository.clone()),
            (
                "RUNIX_UPSTREAM_BRANCH",
                self.branch.clone().unwrap_or_default(),
            ),
            ("RUNIX_UPSTREAM_COMMIT", self.commit.clone()),
            ("RUNIX_UPSTREAM_RESULT", self.result.to_owned()),
        ]
    }
}

/// What names, in the pipeline of a branch, the one that started it and how it ended: run
/// again and passed this time, it starts another.
fn name(upstream: &Upstream, entry: &Entry) -> crate::idempotency::Name {
    let Upstream { id, result, .. } = upstream;
    let key = format!("{id} {result} {} {}", entry.repository, entry.branch);
    (BY.into(), key)
}

/// The pipeline whose end started this one.
pub(crate) fn started_by(p: &Pipeline) -> Option<u64> {
    let (by, key) = p.asked.as_deref()?;
    (by == BY).then(|| key.split(' ').next()?.parse().ok())?
}

/// How a pipeline ended, in the words of `when:`.
fn result(outcome: Outcome) -> Option<&'static str> {
    match outcome {
        Outcome::Passed | Outcome::Hybrid => Some("passed"),
        Outcome::Failed => Some("failed"),
        Outcome::Cancelled => Some("cancelled"),
        // It goes on once it is approved.
        Outcome::Waiting => None,
    }
}

/// Whether what `after` names is that pipeline, for a branch of `repository`.
fn wants(after: &After, repository: &str, p: &Pipeline, result: &str) -> bool {
    use runix_auth::{organisation_of, project_of};
    let upstream = &p.source.repository;
    project_of(&after.repository) == project_of(upstream)
        && runix_runner::same_host(&after.repository, upstream)
        && runix_runner::same_host(upstream, repository)
        && organisation_of(upstream) == organisation_of(repository)
        && after.accepts(&p.plan.name, p.branch.as_deref(), result)
}

/// The branches `p` comes from, itself first: `acme/lib main`, then what started it…
fn line(inner: &Inner, p: &Pipeline) -> Vec<(String, String)> {
    let mut line = Vec::new();
    let mut at = Some(p);
    while let Some(p) = at {
        line.push((
            runix_auth::project_of(&p.source.repository),
            p.branch.clone().unwrap_or_default(),
        ));
        // Each was started after the one before it.
        at = started_by(p)
            .filter(|&id| id < p.id)
            .and_then(|id| inner.pipelines.iter().find(|p| p.id == id));
    }
    line
}

/// Looks for the pipelines that ended and that a branch waits for, not told yet.
pub(crate) async fn tick(server: &Shared, told: &mut HashSet<(u64, String)>) {
    let waiting: Vec<Entry> = {
        let Ok(schedules) = server.schedules.lock() else {
            return;
        };
        (schedules.values())
            .filter(|e| !e.after.is_empty())
            .cloned()
            .collect()
    };
    if waiting.is_empty() {
        return;
    }
    let now = SystemTime::now();
    let mut due: Vec<(Entry, Upstream, Option<String>)> = Vec::new();
    {
        let inner = server.inner.lock().await;
        told.retain(|(id, _)| inner.pipelines.iter().any(|p| p.id == *id));
        for p in &inner.pipelines {
            // What a stranger proposes, and what is only looked at again.
            if !p.done || p.pull_request.is_some() || p.replay_of.is_some() || p.rebuild.is_some() {
                continue;
            }
            let Some(result) = crate::outcome(p).and_then(result) else {
                continue;
            };
            let Some(ended) = p.jobs.iter().filter_map(|j| j.ended).max() else {
                continue;
            };
            if now.duration_since(ended).unwrap_or_default() > Duration::from_secs(LATE) {
                continue;
            }
            let at = (ended.duration_since(SystemTime::UNIX_EPOCH)).map_or(0, |d| d.as_secs());
            for entry in &waiting {
                if entry.waits_since.is_some_and(|since| at < since)
                    || !(entry.after.iter()).any(|a| wants(a, &entry.repository, p, result))
                {
                    continue;
                }
                let upstream = Upstream {
                    id: p.id,
                    repository: runix_auth::project_of(&p.source.repository),
                    branch: p.branch.clone(),
                    commit: p.source.revision.clone(),
                    result,
                };
                let name = name(&upstream, entry);
                if told.contains(&(p.id, name.1.clone()))
                    || (inner.pipelines.iter()).any(|p| p.asked.as_deref() == Some(&name))
                {
                    continue;
                }
                told.insert((p.id, name.1));
                let line = line(&inner, p);
                let own = (
                    runix_auth::project_of(&entry.repository),
                    entry.branch.clone(),
                );
                let circle = line.contains(&own).then(|| {
                    let said: Vec<String> = (line.iter().rev())
                        .chain([&own])
                        .map(|(project, branch)| format!("{project} {branch}"))
                        .collect();
                    format!("pipelines that start each other: {}", said.join(" → "))
                });
                due.push((entry.clone(), upstream, circle));
            }
        }
    }
    for (entry, upstream, circle) in due {
        let server = server.clone();
        tokio::spawn(async move { fire(&server, entry, upstream, circle).await });
    }
}

/// The pipeline of a branch, at its head, for one that ended.
async fn fire(server: &Shared, entry: Entry, upstream: Upstream, circle: Option<String>) {
    let Entry {
        repository, branch, ..
    } = &entry;
    let id = upstream.id;
    let (pipeline, skipped) = match circle {
        Some(why) => (None, Some(why)),
        None => match head(server, repository, branch).await {
            Err(why) => (None, Some(why)),
            Ok(commit) => {
                let response = crate::hooks::start(
                    server,
                    Source {
                        repository: repository.clone(),
                        revision: commit,
                    },
                    format!("refs/heads/{branch}"),
                    GitEvent::Pipeline {
                        branch: branch.clone(),
                    },
                    Context {
                        branch: Some(branch.clone()),
                        tag: None,
                        event: Some("pipeline".into()),
                        languages: None,
                    },
                    None,
                    Origin {
                        asked: Some(Arc::new(name(&upstream, &entry))),
                        upstream: Some(upstream),
                        ..Origin::default()
                    },
                )
                .await;
                crate::cron::made(response).await
            }
        },
    };
    match (&pipeline, &skipped) {
        (Some(new), _) => {
            tracing::info!("pipeline {id} ended: {repository} {branch}: pipeline {new}")
        }
        (None, Some(why)) => {
            tracing::warn!("pipeline {id} ended: {repository} {branch}: no pipeline: {why}");
        }
        _ => {}
    }
    crate::cron::record(server, "pipeline", repository, branch, pipeline).await;
}

async fn head(server: &Shared, repository: &str, branch: &str) -> Result<String, String> {
    let credential = crate::hooks::credential_for(server, repository);
    let (at, of) = (repository.to_owned(), branch.to_owned());
    tokio::task::spawn_blocking(move || crate::hooks::head_of(&at, &of, credential.as_ref()))
        .await
        .map_err(|e| e.to_string())
        .and_then(|head| head)
        .map_err(|e| format!("the head of {branch}: {e}"))
}
