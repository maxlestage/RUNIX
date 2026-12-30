//! The pipelines a schedule starts (`trigger: cron:`), as the cron builds of Travis CI.
//!
//! A push to a branch, received by the Git webhook, tells the server the schedules of
//! the workflow it brings: the server keeps them, by repository and branch (in PostgreSQL
//! when there is one, so that they outlive a restart and a change of leader), and a push
//! whose workflow has none forgets them. Every [`TICK`], it looks at the minute it is
//! (UTC): each branch with a schedule due then, and not yet started for that minute, gets
//! a pipeline, at the commit its branch is at then (asked of the repository with
//! `git ls-remote`, not the commit of the push), with the event `cron`, when the workflow
//! there still has a `cron:` (its schedules are then those the server keeps). Every job
//! runs: nothing tells what changed. What it started, or why not, is kept beside the
//! schedule, for `GET /api/v1/schedules`, and the audit trail says it (`cron`).
//!
//! What came due while no server ran is started once one does ([`LATE`]), once for each
//! branch, however many times it came due. A server killed as it started one leaves its
//! minute without a pipeline nor a reason: the pipeline is known by that minute
//! ([`Entry::name`]), written with it; it is there, or it is started.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{AuditEntry, ScheduleView, Source};
use runix_workflow::cron::{Minute, Schedule};
use runix_workflow::{Context, GitEvent};
use serde::{Deserialize, Serialize};

use crate::{Origin, Server, Shared};

/// How often the schedules are looked at.
const TICK: Duration = Duration::from_secs(5);
/// How late a schedule missed is started, in seconds: a day.
pub(crate) const LATE: u64 = 24 * 3600;

/// The schedules of a branch, and what the last of them started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) repository: String,
    pub(crate) branch: String,
    pub(crate) cron: Vec<String>,
    /// The pipelines whose end starts one of its own ([`crate::chains`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) after: Vec<runix_workflow::model::After>,
    /// Since when it waits for these: those that ended before start nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) waits_since: Option<u64>,
    /// The commit whose workflow they come from.
    pub(crate) commit: String,
    /// Since when it is scheduled so: what was due before is not missed.
    #[serde(default)]
    pub(crate) since: Option<u64>,
    /// The last minute (seconds since 1970) one of them came due.
    #[serde(default)]
    pub(crate) last: Option<u64>,
    /// The pipeline it started then.
    #[serde(default)]
    pub(crate) pipeline: Option<u64>,
    /// Or why it started none.
    #[serde(default)]
    pub(crate) skipped: Option<String>,
}

impl Entry {
    /// The last minute it came due up to `minute`, after `looked` and not started yet.
    fn due(&self, looked: u64, minute: u64) -> Option<u64> {
        // A clock put back is not waited for.
        let last = self.last.filter(|last| *last <= minute);
        let after = [Some(looked), last, self.since]
            .into_iter()
            .flatten()
            .max()?;
        let schedules: Vec<Schedule> = (self.cron.iter())
            .filter_map(|c| Schedule::parse(c).ok())
            .collect();
        std::iter::successors(Some(minute), |at| at.checked_sub(60))
            .take_while(|at| *at > after)
            .find(|at| schedules.iter().any(|s| s.matches(&Minute::of(*at))))
    }

    /// The minute it came due and nothing was kept of: neither a pipeline nor why none.
    fn unfinished(&self, minute: u64) -> Option<u64> {
        let last = self.last?;
        let known = self.pipeline.is_some() || self.skipped.is_some();
        (!known && last <= minute && last + LATE > minute).then_some(last)
    }

    /// What its pipeline of that minute keeps of what made it. No token has such a name.
    fn name(&self, minute: u64) -> crate::idempotency::Name {
        let key = format!("{} {} {minute}", self.repository, self.branch);
        ("(cron)".into(), key)
    }
}

/// The schedules, by repository and branch.
pub(crate) type Schedules = BTreeMap<(String, String), Entry>;

/// The schedules kept in the database.
pub(crate) fn loaded(rows: Vec<serde_json::Value>) -> Schedules {
    rows.into_iter()
        .filter_map(|row| serde_json::from_value::<Entry>(row).ok())
        .map(|mut e| {
            // Kept before that was: from now on.
            e.since = e.since.or_else(|| Some(just_before(crate::seconds_now())));
            e
        })
        .map(|e| ((e.repository.clone(), e.branch.clone()), e))
        .collect()
}

/// The second before the minute of `now`, which is still to come due then.
fn just_before(now: u64) -> u64 {
    (now / 60 * 60).saturating_sub(1)
}

async fn save(server: &Server, entry: &Entry) {
    if let Some(db) = &server.db
        && let Err(e) = db
            .save_schedule(
                &entry.repository,
                &entry.branch,
                &serde_json::to_value(entry).unwrap_or_default(),
            )
            .await
    {
        tracing::error!("schedules: {e}");
    }
}

/// What the workflow of a commit of a branch schedules, from now on: kept, or forgotten
/// when it schedules nothing.
pub(crate) async fn remember(
    server: &Server,
    repository: &str,
    branch: &str,
    commit: &str,
    workflow: &runix_workflow::Workflow,
) {
    let cron: Vec<String> = workflow
        .trigger
        .as_ref()
        .map(|t| t.cron.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|c| Schedule::parse(c).is_ok())
        .collect();
    let after = (workflow.trigger.as_ref())
        .map(|t| t.pipeline.clone())
        .unwrap_or_default();
    let key = (repository.to_owned(), branch.to_owned());
    let changed = {
        let Ok(mut schedules) = server.schedules.lock() else {
            return;
        };
        if cron.is_empty() && after.is_empty() {
            schedules.remove(&key).map(|_| None)
        } else {
            let old = schedules.get(&key).cloned();
            let same = old.as_ref().is_some_and(|o| o.cron == cron);
            let waits = old.as_ref().is_some_and(|o| o.after == after);
            let entry = Entry {
                since: (old.as_ref().filter(|_| same))
                    .and_then(|o| o.since)
                    .or_else(|| Some(just_before(crate::seconds_now()))),
                repository: repository.to_owned(),
                branch: branch.to_owned(),
                cron,
                waits_since: (old.as_ref().filter(|_| waits))
                    .and_then(|o| o.waits_since)
                    .or_else(|| (!after.is_empty()).then(crate::seconds_now)),
                after,
                commit: commit.to_owned(),
                last: old.as_ref().and_then(|o| o.last),
                pipeline: old.as_ref().and_then(|o| o.pipeline),
                skipped: old.as_ref().and_then(|o| o.skipped.clone()),
            };
            (old.as_ref() != Some(&entry)).then(|| {
                schedules.insert(key.clone(), entry.clone());
                Some(entry)
            })
        }
    };
    match changed {
        Some(Some(entry)) => {
            tracing::info!(
                "schedules of {repository} {branch}: {}; after pipelines of: {}",
                entry.cron.join(", "),
                (entry.after.iter())
                    .map(|a| a.repository.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            save(server, &entry).await;
        }
        Some(None) => {
            tracing::info!("schedules of {repository} {branch}: none any more");
            if let Some(db) = &server.db
                && let Err(e) = db.delete_schedule(repository, branch).await
            {
                tracing::error!("schedules: {e}");
            }
        }
        None => {}
    }
}

/// Looks at the schedules every [`TICK`], for as long as the server runs.
pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        let mut looked = None;
        let mut told = Default::default();
        loop {
            tokio::time::sleep(TICK).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            let minute = crate::seconds_now() / 60 * 60;
            tick(&server, looked, minute).await;
            crate::chains::tick(&server, &mut told).await;
            looked = Some(minute);
        }
    });
}

/// The schedules due up to `minute`, not yet started: started. `looked` is the minute they
/// were looked at last; none when this server just started.
async fn tick(server: &Shared, looked: Option<u64>, minute: u64) {
    if looked.is_none() {
        finish(server, minute).await;
    }
    // The minute looked at last again: a push may have scheduled something in it since.
    let after = looked.map_or(minute.saturating_sub(LATE), |at| at.saturating_sub(60));
    let due: Vec<(Entry, u64)> = {
        let Ok(mut schedules) = server.schedules.lock() else {
            return;
        };
        schedules
            .values_mut()
            .filter_map(|e| {
                let due = e.due(after, minute)?;
                e.last = Some(due);
                e.pipeline = None;
                e.skipped = None;
                Some((e.clone(), due))
            })
            .collect()
    };
    for (entry, due) in due {
        save(server, &entry).await;
        let server = server.clone();
        tokio::spawn(async move { fire(&server, entry, due).await });
    }
}

/// What the server that ran before was starting when it was killed: its pipeline is there,
/// or it is started now, unless its schedule came due again since.
async fn finish(server: &Shared, minute: u64) {
    let unfinished: Vec<(Entry, u64)> = {
        let Ok(schedules) = server.schedules.lock() else {
            return;
        };
        schedules
            .values()
            .filter(|e| e.due(minute.saturating_sub(LATE), minute).is_none())
            .filter_map(|e| Some((e.clone(), e.unfinished(minute)?)))
            .collect()
    };
    for (entry, due) in unfinished {
        let name = entry.name(due);
        let made = (server.inner.lock().await.pipelines.iter())
            .find(|p| p.asked.as_deref() == Some(&name))
            .map(|p| p.id);
        match made {
            Some(id) => keep(server, &entry, due, Some(id), None).await,
            None => {
                let server = server.clone();
                tokio::spawn(async move { fire(&server, entry, due).await });
            }
        }
    }
}

/// The pipeline of a schedule that came due, at the head of its branch.
async fn fire(server: &Shared, entry: Entry, minute: u64) {
    let credential = crate::hooks::credential_for(server, &entry.repository);
    let (repository, branch) = (entry.repository.clone(), entry.branch.clone());
    let head = tokio::task::spawn_blocking(move || {
        crate::hooks::head_of(&repository, &branch, credential.as_ref())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    let (pipeline, skipped) = match head {
        Err(e) => (None, Some(format!("the head of {}: {e}", entry.branch))),
        Ok(commit) => {
            let response = crate::hooks::start(
                server,
                Source {
                    repository: entry.repository.clone(),
                    revision: commit,
                },
                format!("refs/heads/{}", entry.branch),
                GitEvent::Cron {
                    branch: entry.branch.clone(),
                },
                Context {
                    branch: Some(entry.branch.clone()),
                    tag: None,
                    event: Some("cron".into()),
                    languages: None,
                },
                None,
                Origin {
                    asked: Some(Arc::new(entry.name(minute))),
                    ..Origin::default()
                },
            )
            .await;
            made(response).await
        }
    };
    match (&pipeline, &skipped) {
        (Some(id), _) => tracing::info!(
            "schedule of {} {}: pipeline {id}",
            entry.repository,
            entry.branch
        ),
        (None, Some(why)) => tracing::warn!(
            "schedule of {} {}: no pipeline: {why}",
            entry.repository,
            entry.branch
        ),
        _ => {}
    }
    record(server, "cron", &entry.repository, &entry.branch, pipeline).await;
    keep(server, &entry, minute, pipeline, skipped).await;
}

/// What the server started of itself: its pipeline, or why there is none.
pub(crate) async fn made(response: Response) -> (Option<u64>, Option<String>) {
    let status = response.status();
    let id = response
        .extensions()
        .get::<crate::guard::Object>()
        .and_then(|o| o.0.strip_prefix("pipeline ")?.parse::<u64>().ok());
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let said = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("skipped")
                .or_else(|| v.get("error"))
                .and_then(|s| s.as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
    match (status, id) {
        (StatusCode::CREATED, Some(id)) => (Some(id), None),
        _ => (None, Some(said)),
    }
}

/// That, into the audit trail: `why` the server did it, for a branch (or a tag).
pub(crate) async fn record(
    server: &Server,
    why: &str,
    repository: &str,
    branch: &str,
    pipeline: Option<u64>,
) {
    let (status, action, object) = match pipeline {
        Some(id) => (201, "pipeline.create", format!("pipeline {id}")),
        None => (200, "pipeline.skip", format!("branch {branch}")),
    };
    crate::guard::record(
        server,
        AuditEntry {
            at: crate::seconds_now(),
            actor: why.into(),
            ip: "-".into(),
            method: "-".into(),
            route: "-".into(),
            path: "-".into(),
            status,
            action: action.into(),
            object: Some(object),
            origin: "cron".into(),
            project: Some(runix_auth::project_of(repository)),
        },
    )
    .await;
}

/// Keeps what a schedule started at that minute, or why not, unless it came due again.
async fn keep(
    server: &Server,
    entry: &Entry,
    minute: u64,
    pipeline: Option<u64>,
    skipped: Option<String>,
) {
    let kept = {
        let Ok(mut schedules) = server.schedules.lock() else {
            return;
        };
        let key = (entry.repository.clone(), entry.branch.clone());
        match schedules.get_mut(&key) {
            Some(e) if e.last == Some(minute) => {
                e.pipeline = pipeline;
                e.skipped = skipped;
                Some(e.clone())
            }
            _ => None,
        }
    };
    if let Some(entry) = kept {
        save(server, &entry).await;
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Asked {
    /// Of this repository only.
    #[serde(default)]
    repository: Option<String>,
}

/// `GET /api/v1/schedules`: the schedules kept, with their next minute and what the
/// last started; a token limited to some projects sees theirs only.
pub(crate) async fn list(
    State(server): State<Shared>,
    headers: HeaderMap,
    axum::extract::Query(asked): axum::extract::Query<Asked>,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let now = crate::seconds_now();
    let entries: Vec<Entry> = server
        .schedules
        .lock()
        .map(|s| s.values().cloned().collect())
        .unwrap_or_default();
    let views: Vec<ScheduleView> = entries
        .into_iter()
        .filter(|e| who.covers(&e.repository))
        .filter(|e| {
            asked
                .repository
                .as_deref()
                .is_none_or(|r| e.repository == r || runix_auth::project_of(&e.repository) == r)
        })
        .map(|e| ScheduleView {
            next: e
                .cron
                .iter()
                .filter_map(|c| Schedule::parse(c).ok()?.next_after(now))
                .min()
                .map(|s| Minute::of(s).to_string()),
            last: e.last.map(|s| Minute::of(s).to_string()),
            repository: e.repository,
            branch: e.branch,
            cron: e.cron,
            after: e.after,
            commit: e.commit,
            pipeline: e.pipeline,
            skipped: e.skipped,
        })
        .collect();
    Json(views).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_came_due_while_no_server_ran_is_known_once() {
        // 2026-12-28T00:00:00Z, a Monday.
        const DAY: u64 = 1_798_416_000;
        const AT_THREE: u64 = DAY + 3 * 3600;
        let entry = |since: u64, last: Option<u64>| Entry {
            repository: "r".into(),
            branch: "main".into(),
            cron: vec!["0 3 * * *".into()],
            after: Vec::new(),
            waits_since: None,
            commit: "c".into(),
            since: Some(since),
            last,
            pipeline: None,
            skipped: None,
        };
        let long_ago = DAY - 10 * 86_400;
        // Looked at every few seconds: at its minute, then no more.
        assert_eq!(
            entry(long_ago, None).due(AT_THREE - 60, AT_THREE),
            Some(AT_THREE)
        );
        assert_eq!(
            entry(long_ago, Some(AT_THREE)).due(AT_THREE - 60, AT_THREE),
            None
        );
        assert_eq!(entry(long_ago, None).due(AT_THREE, AT_THREE + 60), None);
        // A server that starts at 07:00 looks at the day before.
        let seven = DAY + 7 * 3600;
        let started = |e: &Entry| e.due(seven - LATE, seven);
        assert_eq!(started(&entry(long_ago, None)), Some(AT_THREE));
        assert_eq!(
            started(&entry(long_ago, Some(AT_THREE - 86_400))),
            Some(AT_THREE)
        );
        assert_eq!(started(&entry(long_ago, Some(AT_THREE))), None);
        // Scheduled at 05:00 only: nothing was missed. In its very minute: it is due.
        assert_eq!(started(&entry(DAY + 5 * 3600, None)), None);
        assert_eq!(
            started(&entry(just_before(AT_THREE + 59), None)),
            Some(AT_THREE)
        );
        // Due many times: the last one.
        let mut often = entry(long_ago, Some(DAY));
        often.cron = vec!["5-59/7 * * * *".into(), "0 3 * * *".into()];
        assert_eq!(started(&often), Some(seven - 6 * 60));
        // A clock put back.
        assert_eq!(
            started(&entry(long_ago, Some(seven + 3600))),
            Some(AT_THREE)
        );

        // Killed as it started it.
        let mut killed = entry(long_ago, Some(AT_THREE));
        assert_eq!(killed.unfinished(seven), Some(AT_THREE));
        assert_eq!(killed.unfinished(AT_THREE + LATE), None);
        killed.skipped = Some("why".into());
        assert_eq!(killed.unfinished(seven), None);
        assert_eq!(entry(long_ago, None).unfinished(seven), None);
    }
}
