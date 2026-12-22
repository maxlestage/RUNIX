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

use std::collections::BTreeMap;
use std::sync::Weak;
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

/// The schedules of a branch, and what the last of them started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) repository: String,
    pub(crate) branch: String,
    pub(crate) cron: Vec<String>,
    /// The commit whose workflow they come from.
    pub(crate) commit: String,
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

/// The schedules, by repository and branch.
pub(crate) type Schedules = BTreeMap<(String, String), Entry>;

/// The schedules kept in the database.
pub(crate) fn loaded(rows: Vec<serde_json::Value>) -> Schedules {
    rows.into_iter()
        .filter_map(|row| serde_json::from_value::<Entry>(row).ok())
        .map(|e| ((e.repository.clone(), e.branch.clone()), e))
        .collect()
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
    let key = (repository.to_owned(), branch.to_owned());
    let changed = {
        let Ok(mut schedules) = server.schedules.lock() else {
            return;
        };
        if cron.is_empty() {
            schedules.remove(&key).map(|_| None)
        } else {
            let old = schedules.get(&key).cloned();
            let entry = Entry {
                repository: repository.to_owned(),
                branch: branch.to_owned(),
                cron,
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
                "schedules of {repository} {branch}: {}",
                entry.cron.join(", ")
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
        loop {
            tokio::time::sleep(TICK).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            tick(&server, crate::seconds_now()).await;
        }
    });
}

/// The schedules due at the minute of `now`, not yet started for it: started.
async fn tick(server: &Shared, now: u64) {
    let minute = now / 60 * 60;
    let at = Minute::of(minute);
    let due: Vec<Entry> = {
        let Ok(mut schedules) = server.schedules.lock() else {
            return;
        };
        schedules
            .values_mut()
            .filter(|e| e.last != Some(minute))
            .filter(|e| {
                e.cron
                    .iter()
                    .filter_map(|c| Schedule::parse(c).ok())
                    .any(|s| s.matches(&at))
            })
            .map(|e| {
                e.last = Some(minute);
                e.pipeline = None;
                e.skipped = None;
                e.clone()
            })
            .collect()
    };
    for entry in due {
        save(server, &entry).await;
        let server = server.clone();
        tokio::spawn(async move { fire(&server, entry, minute).await });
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
                },
                None,
                Origin::default(),
            )
            .await;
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
    crate::guard::record(
        server,
        AuditEntry {
            at: crate::seconds_now(),
            actor: "cron".into(),
            ip: "-".into(),
            method: "-".into(),
            route: "-".into(),
            path: "-".into(),
            status: if pipeline.is_some() { 201 } else { 200 },
            action: if pipeline.is_some() {
                "pipeline.create".into()
            } else {
                "pipeline.skip".into()
            },
            object: Some(match pipeline {
                Some(id) => format!("pipeline {id}"),
                None => format!("branch {}", entry.branch),
            }),
            origin: "cron".into(),
            project: Some(runix_auth::project_of(&entry.repository)),
        },
    )
    .await;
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
            commit: e.commit,
            pipeline: e.pipeline,
            skipped: e.skipped,
        })
        .collect();
    Json(views).into_response()
}
