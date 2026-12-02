//! What the server tells the channels of `--notify`: a pipeline that ended, a job that
//! waits for an approval, a deployment that succeeded or failed, a credential found.
//! Each event once; what was already there when the server started is not told again.

use std::collections::HashSet;

use runix_deploy::DeploymentState;
use runix_executor::{Outcome, Status};
use runix_notifications::Notification;
use runix_runner::protocol::JobState;

use crate::{Inner, Server, view};

/// The events of the state as it is, each with its key.
fn events(
    public_url: Option<&str>,
    stuck_after: std::time::Duration,
    inner: &Inner,
) -> Vec<(String, Notification)> {
    let now = std::time::SystemTime::now();
    let link = |path: String| public_url.map(|u| format!("{}{path}", u.trim_end_matches('/')));
    let mut out = Vec::new();
    for p in &inner.pipelines {
        let base = |event: &'static str, title: String, text: String| Notification {
            event,
            title,
            text,
            link: link(format!("/pipelines/{}", p.id)),
            pipeline: Some(p.plan.name.clone()),
            branch: p.branch.clone(),
            environment: None,
        };
        for (job, planned) in p.jobs.iter().zip(&p.plan.jobs) {
            if job.state == JobState::Done(Status::WaitingApproval) {
                out.push((
                    format!("approval:{}:{}", p.id, planned.id),
                    base(
                        "approval",
                        format!("{} #{}: {} waits for an approval", p.plan.name, p.id, planned.id),
                        format!("approve it with `runix pipeline submit --approve {}` or in the web interface", planned.id),
                    ),
                ));
            }
        }
        // A job no online machine can run (not one that waits for a busy one), for
        // long enough.
        if !p.done && !p.paused {
            for (job, planned) in p.jobs.iter().zip(&p.plan.jobs) {
                let Some(why) = job.waiting.as_deref() else {
                    continue;
                };
                let long = job
                    .queued
                    .and_then(|q| now.duration_since(q).ok())
                    .is_some_and(|waited| waited >= stuck_after);
                if job.state == JobState::Queued && !why.contains("busy") && long {
                    out.push((
                        format!("stuck:{}:{}", p.id, planned.id),
                        base(
                            "stuck",
                            format!("{} #{}: {} is stuck", p.plan.name, p.id, planned.id),
                            format!("no online machine can run it: {why}"),
                        ),
                    ));
                }
            }
        }
        if !p.done {
            continue;
        }
        let outcome = view(p).outcome;
        let ended = match outcome {
            Some(Outcome::Failed) => Some("failed"),
            Some(Outcome::Passed | Outcome::Hybrid) => Some("passed"),
            Some(Outcome::Cancelled) => Some("cancelled"),
            _ => None,
        };
        if let Some(event) = ended {
            let jobs: Vec<String> = p
                .jobs
                .iter()
                .zip(&p.plan.jobs)
                .filter_map(|(j, planned)| match &j.state {
                    JobState::Done(
                        s @ (Status::Failed { .. }
                        | Status::TimedOut { .. }
                        | Status::Unavailable(_)),
                    ) => Some(format!("{}: {}", planned.id, crate::replay::describe(s))),
                    _ => None,
                })
                .collect();
            let text = if jobs.is_empty() {
                format!(
                    "{} jobs, at {}",
                    p.jobs.len(),
                    &p.source.revision[..p.source.revision.len().min(12)]
                )
            } else {
                jobs.join("\n")
            };
            out.push((
                format!("pipeline:{}", p.id),
                base(event, format!("{} #{} {event}", p.plan.name, p.id), text),
            ));
            let leaked = p.jobs.iter().any(|j| {
                j.log.iter().any(|l| {
                    l.stream == runix_executor::Stream::Runix && l.text.starts_with(crate::LEAKED)
                }) || j.artifacts.iter().any(|a| !a.leaks.is_empty())
            });
            if leaked {
                out.push((
                    format!("security:{}", p.id),
                    base(
                        "security",
                        format!("{} #{}: a credential leaked", p.plan.name, p.id),
                        "found in a log or an artifact (redacted): revoke it".into(),
                    ),
                ));
            }
        }
    }
    for d in &inner.deployments {
        let word = match d.state {
            DeploymentState::Succeeded => "succeeded",
            DeploymentState::Failed => "failed",
            _ => continue,
        };
        let why = d.reason.clone().unwrap_or_default();
        out.push((
            format!("deployment:{}", d.id),
            Notification {
                event: "deployment",
                title: format!(
                    "{} {} to {}: {word}",
                    if d.rolls_back.is_some() {
                        "rollback of"
                    } else {
                        "deployment of"
                    },
                    d.version,
                    d.environment
                ),
                text: if why.is_empty() {
                    format!("from {}", d.from.as_deref().unwrap_or("nothing"))
                } else {
                    why
                },
                link: link("/environments".into()),
                pipeline: None,
                branch: None,
                environment: Some(d.environment.clone()),
            },
        ));
    }
    out
}

/// What was there already: not told.
pub(crate) fn seed(inner: &Inner, stuck_after: std::time::Duration) -> HashSet<String> {
    events(None, stuck_after, inner)
        .into_iter()
        .map(|(k, _)| k)
        .collect()
}

/// Tells what is new.
pub(crate) fn notify(server: &Server, inner: &Inner) {
    if server.notifier.is_empty() {
        return;
    }
    let Ok(mut told) = server.notified.lock() else {
        return;
    };
    for (key, n) in events(
        server.config.forge.public_url.as_deref(),
        server.config.notify.stuck_after,
        inner,
    ) {
        if told.insert(key) {
            server.notifier.send(&n);
        }
    }
}

/// Looks for what is new on its own too: a job is stuck even when nobody asks.
pub(crate) fn schedule(server: std::sync::Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(every) = server.upgrade().and_then(|s| {
        (!s.notifier.is_empty()).then(|| {
            (s.config.notify.stuck_after / 4).clamp(
                std::time::Duration::from_millis(200),
                std::time::Duration::from_secs(30),
            )
        })
    }) else {
        return;
    };
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let Some(server) = server.upgrade() else {
                break;
            };
            let mut inner = server.inner.lock().await;
            inner.explain();
            notify(&server, &inner);
        }
    });
}
