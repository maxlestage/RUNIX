//! What the server tells the channels of `--notify`: a pipeline that ended, a job that
//! waits for an approval, a deployment that succeeded or failed, a credential found, an
//! agent that went offline or came back, an incident opened, acknowledged or resolved,
//! an alert raised or over.
//! Each event once; what was already there when the server started is not told again.

use std::collections::{HashMap, HashSet};

use runix_deploy::DeploymentState;
use runix_executor::{Outcome, Status};
use runix_notifications::Notification;
use runix_runner::protocol::JobState;

use crate::{Inner, Server};

/// The events of the state as it is, each with its key; a pipeline over for which
/// `known` says its end was told already is not looked at again (its log scanned).
fn events(
    public_url: Option<&str>,
    settings: &runix_notifications::Settings,
    inner: &Inner,
    known: &Known,
) -> Vec<(String, Notification)> {
    let now = std::time::SystemTime::now();
    let (stuck_after, slow_after) = (settings.stuck_after, settings.slow_after);
    let link = |path: String| public_url.map(|u| format!("{}{path}", u.trim_end_matches('/')));
    let mut out = Vec::new();
    for p in inner
        .pipelines
        .iter()
        .filter(|p| !(p.done && known.pipelines.contains(&p.id)))
    {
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
        // Jobs held by the quota of the organisation: told once for the pipeline.
        if !p.done && !p.paused {
            let held = p
                .jobs
                .iter()
                .zip(&p.plan.jobs)
                .filter(|(job, _)| job.state == JobState::Queued)
                .filter_map(|(job, planned)| {
                    let why = job.waiting.as_deref()?;
                    why.starts_with(crate::QUOTA_WAIT).then_some((planned, why))
                })
                .collect::<Vec<_>>();
            if let Some((_, why)) = held.first() {
                let jobs: Vec<&str> = held
                    .iter()
                    .map(|(planned, _)| planned.id.as_str())
                    .collect();
                out.push((
                    format!("quota:{}", p.id),
                    base(
                        "quota",
                        format!(
                            "{} #{} waits for the quota of its organisation",
                            p.plan.name, p.id
                        ),
                        format!("{}: {why}", jobs.join(", ")),
                    ),
                ));
            }
        }
        // A job no online machine can run (not one that waits for a busy one, for room,
        // nor for the quota of its organisation, nor for the turn of its pipeline), for
        // long enough.
        if !p.done && !p.paused {
            for (job, planned) in p.jobs.iter().zip(&p.plan.jobs) {
                let Some(why) = job
                    .waiting
                    .as_deref()
                    .filter(|why| !why.starts_with(crate::QUOTA_WAIT))
                    .filter(|why| !why.starts_with(crate::turns::GROUP_WAIT))
                else {
                    continue;
                };
                let long = job
                    .queued
                    .and_then(|q| now.duration_since(q).ok())
                    .is_some_and(|waited| waited >= stuck_after);
                if job.state == JobState::Queued
                    && job.no_room_since.is_none()
                    && !why.contains("busy")
                    && long
                {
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
        // A job that runs for longer than it should.
        for (i, (job, planned)) in p.jobs.iter().zip(&p.plan.jobs).enumerate() {
            let Some(running) = job
                .started
                .filter(|_| job.state == JobState::Running)
                .and_then(|s| now.duration_since(s).ok())
            else {
                continue;
            };
            // Much longer than it usually takes, or than any job should.
            let times = settings.slower_than_usual;
            let usual = (times > 0 && running >= settings.slower_by)
                .then(|| inner.history.usual(&crate::job_key(p, i)))
                .flatten()
                .filter(|usual| {
                    running >= *usual * times && running >= *usual + settings.slower_by
                });
            if running >= slow_after || usual.is_some() {
                out.push((
                    format!("slow:{}:{}:{}", p.id, planned.id, job.attempts),
                    base(
                        "slow",
                        format!("{} #{}: {} is slow", p.plan.name, p.id, planned.id),
                        format!(
                            "running for {} on {}{}",
                            span(crate::millis(running)),
                            job.agent.as_deref().unwrap_or("an agent"),
                            usual.map_or(String::new(), |u| format!(
                                ", it usually takes {}",
                                span(crate::millis(u))
                            ))
                        ),
                    ),
                ));
            }
        }
        if !p.done {
            continue;
        }
        let outcome = crate::outcome(p);
        let ended = match outcome {
            Some(Outcome::Failed) => Some("failed"),
            Some(Outcome::Passed | Outcome::Hybrid) => Some("passed"),
            Some(Outcome::Cancelled) => Some("cancelled"),
            _ => None,
        };
        // The second build of a job is nobody's push: only its failure is news.
        let ended =
            ended.filter(|e| *e == "failed" || p.rebuild.as_ref().is_none_or(|r| !r.automatic));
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
                    ) => Some(format!(
                        "{}: {}",
                        planned.id,
                        crate::replay::ended(s, planned)
                    )),
                    _ => None,
                })
                .collect();
            let text = if jobs.is_empty() {
                format!(
                    "{}, at {}",
                    crate::plural(p.jobs.len(), "job"),
                    &p.source.revision[..p.source.revision.len().min(12)]
                )
            } else {
                jobs.join("\n")
            };
            out.push((
                format!("pipeline:{}", p.id),
                base(event, format!("{} #{} {event}", p.plan.name, p.id), text),
            ));
            let leaked = p.jobs.leaked()
                || p.jobs
                    .iter()
                    .any(|j| j.artifacts.iter().any(|a| !a.leaks.is_empty()));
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
    // What OSV says now of a release already published, that the policies refuse.
    for r in &inner.releases {
        let mut told: std::collections::BTreeMap<u64, Vec<&runix_runner::protocol::Flaw>> =
            Default::default();
        for f in r.checked.iter().flat_map(|c| &c.findings) {
            if inner.refusing.refuses(f) {
                told.entry(f.since).or_default().push(f);
            }
        }
        if told.is_empty() {
            continue;
        }
        let runs: Vec<&str> = inner
            .environments
            .iter()
            .filter(|e| e.active.as_deref() == Some(r.version.as_str()))
            .map(|e| e.name.as_str())
            .collect();
        for (since, flaws) in told {
            let named: Vec<String> = flaws
                .iter()
                .map(|f| {
                    let kind = if f.malicious {
                        "malicious"
                    } else {
                        &f.severity
                    };
                    let id = f.ids.first().map_or("", String::as_str);
                    let fixed = match f.fixed.first() {
                        Some(first) => format!(", fixed in {first}"),
                        None => String::new(),
                    };
                    format!("{kind} {id} ({}{fixed})", f.package)
                })
                .collect();
            let malicious = flaws.iter().any(|f| f.malicious);
            out.push((
                format!("flaw:{}:{since}", r.version),
                Notification {
                    event: "security",
                    title: format!(
                        "release {}: {}{}",
                        r.version,
                        if malicious {
                            "a malicious package"
                        } else {
                            "a known vulnerability"
                        },
                        if runs.is_empty() {
                            String::new()
                        } else {
                            format!(", in service on {}", runs.join(", "))
                        }
                    ),
                    text: crate::compliance::first(&named, 10),
                    link: link(format!(
                        "/releases/{}",
                        runix_runner::protocol::encode(&r.version)
                    )),
                    pipeline: None,
                    branch: None,
                    environment: None,
                },
            ));
        }
    }
    for d in &inner.deployments {
        if known.deployments.contains(&d.id) {
            continue;
        }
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
                title: match (d.kind, d.pull_request) {
                    (runix_deploy::Kind::Preview, Some(n)) => {
                        format!("preview of pull request #{n} on {}: {word}", d.environment)
                    }
                    (runix_deploy::Kind::Teardown, Some(n)) => format!(
                        "teardown of the preview of pull request #{n} on {}: {word}",
                        d.environment
                    ),
                    _ => format!(
                        "{} {} to {}: {word}",
                        if d.rolls_back.is_some() {
                            "rollback of"
                        } else {
                            "deployment of"
                        },
                        d.version,
                        d.environment
                    ),
                },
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
    // The incidents: opened, then acknowledged and resolved, each told once.
    for i in &inner.incidents {
        let base = |step: &str, title: String, text: String| {
            (
                format!("incident:{}:{step}", i.id),
                Notification {
                    event: "incident",
                    title,
                    text,
                    link: link(format!("/incidents/{}", i.id)),
                    pipeline: None,
                    branch: None,
                    environment: Some(i.environment.clone()),
                },
            )
        };
        let opened = i
            .timeline
            .first()
            .map(|e| e.what.clone())
            .unwrap_or_default();
        out.push(base(
            "opened",
            format!("incident #{} opened on {}", i.id, i.environment),
            opened,
        ));
        for step in ["acknowledged", "resolved"] {
            let Some(e) = i.timeline.iter().find(|e| {
                e.what == step
                    || e.what
                        .strip_prefix(step)
                        .is_some_and(|r| r.starts_with(':'))
            }) else {
                continue;
            };
            let by = e.by.as_deref().unwrap_or("someone");
            let note = e.what[step.len()..].trim_start_matches(':').trim();
            out.push(base(
                step,
                format!("incident #{} on {} {step} by {by}", i.id, i.environment),
                if note.is_empty() {
                    "without a note".to_owned()
                } else {
                    note.to_owned()
                },
            ));
        }
    }
    // The alerts: raised, someone on it, over.
    for a in inner
        .alerts
        .iter()
        .filter(|a| crate::alerts::told(&a.alert))
    {
        let (Some(id), Some(since)) = (a.id, a.since) else {
            continue;
        };
        let name = &a.alert.name;
        let base = |step: &str, title: String, text: String| {
            (
                format!("alert:{id}:{step}"),
                Notification {
                    event: "alert",
                    title,
                    text,
                    link: link("/alerts".into()),
                    pipeline: None,
                    branch: None,
                    environment: None,
                },
            )
        };
        out.push(base(
            "raised",
            format!("{} alert #{id}: {name}", a.alert.severity),
            a.alert.summary.clone(),
        ));
        if let Some(on) = &a.acknowledged {
            out.push(base(
                "acknowledged",
                format!("alert #{id} {name} acknowledged by {}", on.by),
                on.note.clone().unwrap_or_else(|| "without a note".into()),
            ));
        }
        if let Some(until) = a.until {
            out.push(base(
                "over",
                format!("alert #{id} {name} is over"),
                format!("it lasted {}", span(until.saturating_sub(since))),
            ));
        }
    }
    // The agents: each time one went offline (a period it was online ended), and each
    // time it came back (a period after the first began).
    let now_ms = crate::epoch_millis(now);
    for a in &inner.agents {
        let base = |title: String, text: String| Notification {
            event: "runner",
            title,
            text,
            link: link(format!(
                "/agents/{}",
                runix_runner::protocol::encode(&a.name)
            )),
            pipeline: None,
            branch: None,
            environment: None,
        };
        for &(from, to) in &a.presence {
            out.push((
                format!("runner-offline:{}:{to}", a.id),
                base(
                    format!("the runner {} is offline", a.name),
                    format!(
                        "not heard from since {}, after {} online",
                        crate::guard::iso8601(to / 1000),
                        span(to - from)
                    ),
                ),
            ));
        }
        let periods = a.online_periods(now_ms);
        for pair in periods.windows(2) {
            let ((_, gone), (back, _)) = (pair[0], pair[1]);
            out.push((
                format!("runner-online:{}:{back}", a.id),
                base(
                    format!("the runner {} is back online", a.name),
                    format!("after {} offline", span(back.saturating_sub(gone))),
                ),
            ));
        }
    }
    out
}

/// A length of time read by people: `42 s`, `3 min`, `2 h 05 min`.
pub(crate) fn span(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
    }
}

/// The events already told, by key; the end of a pipeline or of a deployment by its number
/// too, so that those of years are passed over at once.
#[derive(Default)]
pub(crate) struct Known {
    keys: HashSet<String>,
    pipelines: HashSet<u64>,
    deployments: HashSet<u64>,
    /// What a server that stopped had told, by key, with which event: told by the time the
    /// database had it, and perhaps not what it tells of. The same is not told again.
    before: HashMap<String, String>,
}

impl Known {
    fn insert(&mut self, key: &str) {
        self.keys.insert(key.to_owned());
        match key.split_once(':') {
            Some(("pipeline", id)) => self.pipelines.extend(id.parse::<u64>()),
            Some(("deployment", id)) => self.deployments.extend(id.parse::<u64>()),
            _ => {}
        }
    }
}

/// What was there already: not told.
pub(crate) fn seed(inner: &Inner, settings: &runix_notifications::Settings) -> Known {
    let mut known = Known::default();
    for (key, _) in events(None, settings, inner, &Known::default()) {
        known.insert(&key);
    }
    known
}

/// An event the server noticed, for its web interface and its API.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Notice {
    /// Its number, from 1: each one noticed after the one before.
    pub(crate) seq: u64,
    /// What tells it from the others ([`events`]); empty once it may be told again.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) key: String,
    /// When, in milliseconds since 1970.
    pub(crate) at: u64,
    /// The repository of its pipeline; none for what belongs to every project (a
    /// deployment, a runner).
    pub(crate) repository: Option<String>,
    /// Where to look on the server.
    pub(crate) path: Option<String>,
    pub(crate) notification: Notification,
}

/// The events noticed that `who` may see (those of its projects; what belongs to every
/// project only when it is not limited to some), of kind `event` if given, the newest
/// first.
pub(crate) fn noticed(
    server: &Server,
    who: &runix_auth::Identity,
    event: Option<&str>,
) -> Vec<runix_runner::protocol::NoticeView> {
    let Ok(notices) = server.notices.lock() else {
        return Vec::new();
    };
    notices
        .iter()
        .rev()
        .filter(|n| may_see(who, n))
        .filter(|n| event.is_none_or(|e| n.notification.event == e))
        .map(notice_view)
        .collect()
}

/// Whether `who` may see it: one of its projects, or what belongs to every project
/// when it is not limited to some.
pub(crate) fn may_see(who: &runix_auth::Identity, n: &Notice) -> bool {
    match &n.repository {
        Some(repository) => who.covers(repository),
        None => who.projects.is_empty(),
    }
}

fn notice_view(n: &Notice) -> runix_runner::protocol::NoticeView {
    runix_runner::protocol::NoticeView {
        at: n.at,
        event: n.notification.event.to_owned(),
        title: n.notification.title.clone(),
        text: n.notification.text.clone(),
        path: n.path.clone(),
        pipeline: n.notification.pipeline.clone(),
        branch: n.notification.branch.clone(),
        environment: n.notification.environment.clone(),
    }
}

/// The number of the last event noticed; 0 before any.
pub(crate) fn last_noticed(server: &Server) -> u64 {
    server
        .notices
        .lock()
        .ok()
        .and_then(|n| n.back().map(|n| n.seq))
        .unwrap_or(0)
}

/// The events noticed after the one numbered `after` that `who` may see, the oldest
/// first, and the number of the last one noticed.
pub(crate) fn noticed_after(
    server: &Server,
    who: &runix_auth::Identity,
    after: u64,
) -> (Vec<runix_runner::protocol::NoticeView>, u64) {
    let Ok(notices) = server.notices.lock() else {
        return (Vec::new(), after);
    };
    let last = notices.back().map_or(after, |n| n.seq);
    let new = notices
        .iter()
        .filter(|n| n.seq > after && may_see(who, n))
        .map(notice_view)
        .collect();
    (new, last)
}

/// How many of the events noticed a server keeps.
pub(crate) const NOTICES: usize = 200;

/// The pipeline an event is about, from its key (`failed:12`, `stuck:12:build`…).
fn pipeline_of(key: &str) -> Option<u64> {
    let (kind, rest) = key.split_once(':')?;
    matches!(
        kind,
        "pipeline" | "approval" | "stuck" | "slow" | "quota" | "security"
    )
    .then(|| rest.split(':').next()?.parse().ok())
    .flatten()
}

/// Tells what is new: kept for the web interface, sent to the channels.
pub(crate) fn notify(server: &Server, inner: &Inner) {
    let Ok(mut told) = server.notified.lock() else {
        return;
    };
    let new: Vec<(String, Notification)> = events(
        server.config.forge.public_url.as_deref(),
        &server.config.notify,
        inner,
        &told,
    )
    .into_iter()
    .filter(|(key, _)| !told.keys.contains(key))
    .collect();
    for (key, _) in &new {
        told.insert(key);
    }
    let new: Vec<(String, Notification)> = new
        .into_iter()
        .filter(|(key, n)| told.before.remove(key).is_none_or(|event| event != n.event))
        .collect();
    drop(told);
    if !new.is_empty()
        && let Ok(mut notices) = server.notices.lock()
    {
        let at = crate::epoch_millis(std::time::SystemTime::now());
        for (key, n) in new {
            let pipeline =
                pipeline_of(&key).and_then(|id| inner.pipelines.iter().find(|p| p.id == id));
            let path = match pipeline {
                Some(p) => Some(format!("/pipelines/{}", p.id)),
                None if key.starts_with("deployment:") || key.starts_with("incident:") => {
                    Some("/environments".to_owned())
                }
                None if key.starts_with("alert:") => Some("/alerts".to_owned()),
                None if key.starts_with("flaw:") => key
                    .split(':')
                    .nth(1)
                    .map(|v| format!("/releases/{}", runix_runner::protocol::encode(v))),
                None => key
                    .strip_prefix("runner-offline:")
                    .or_else(|| key.strip_prefix("runner-online:"))
                    .and_then(|rest| rest.split(':').next())
                    .and_then(|id| inner.agents.iter().find(|a| a.id == id))
                    .map(|a| format!("/agents/{}", runix_runner::protocol::encode(&a.name))),
            };
            if !server.notifier.is_empty() {
                server.notifier.send(&n);
            }
            let notice = Notice {
                seq: notices.back().map_or(1, |n| n.seq + 1),
                key,
                at,
                repository: pipeline.map(|p| p.source.repository.clone()),
                path,
                notification: n,
            };
            crate::devices::tell(server, &notice);
            notices.push_back(notice);
            while notices.len() > NOTICES {
                notices.pop_front();
            }
        }
    }
    if !server.notifier.is_empty() {
        digests(server, inner);
    }
    // Else once the database has it.
    if server.db.is_none() {
        server.notifier.go();
    }
}

/// A pipeline that had ended runs again (a job by hand, one approved): how it ends then is
/// told as well.
pub(crate) fn ends_again(server: &Server, pipeline: u64) {
    let key = format!("pipeline:{pipeline}");
    if let Ok(mut told) = server.notified.lock() {
        told.keys.remove(&key);
        told.pipelines.remove(&pipeline);
        told.before.remove(&key);
    }
    let mut changed = false;
    if let Ok(mut notices) = server.notices.lock() {
        for n in notices.iter_mut().filter(|n| n.key == key) {
            n.key.clear();
            changed = true;
        }
    }
    // Written again, though none was noticed since.
    if changed && let Ok(mut kept) = server.kept_notes.lock() {
        kept.noticed = 0;
    }
}

/// When its pipeline ended: its last job.
fn ended(p: &crate::Pipeline) -> Option<std::time::SystemTime> {
    p.jobs.iter().filter_map(|j| j.ended).max()
}

/// The digest of every channel whose period is over: what happened since the last one.
fn digests(server: &Server, inner: &Inner) {
    let now = std::time::SystemTime::now();
    let Ok(mut last) = server.digests.lock() else {
        return;
    };
    for (index, (key, channel)) in server.notifier.keys().enumerate() {
        let Some(period) = server
            .config
            .notify
            .digest_period
            .filter(|_| channel.digest.is_some())
            .or_else(|| channel.digest_every())
        else {
            continue;
        };
        let since = crate::from_millis(
            *last
                .entry(key.to_owned())
                .or_insert(crate::epoch_millis(now)),
        );
        if now.duration_since(since).unwrap_or_default() < period {
            continue;
        }
        last.insert(key.to_owned(), crate::epoch_millis(now));
        let finished: Vec<&crate::Pipeline> = inner
            .pipelines
            .iter()
            .filter(|p| p.done && ended(p).is_some_and(|e| e >= since && e < now))
            .collect();
        let count = |o: Outcome| {
            finished
                .iter()
                .filter(|p| crate::outcome(p) == Some(o))
                .count()
        };
        let (passed, failed, cancelled) = (
            count(Outcome::Passed) + count(Outcome::Hybrid),
            count(Outcome::Failed),
            count(Outcome::Cancelled),
        );
        let mut text = format!(
            "{}: {passed} passed, {failed} failed, {cancelled} cancelled",
            crate::plural(finished.len(), "pipeline")
        );
        let failures: Vec<String> = finished
            .iter()
            .filter(|p| crate::outcome(p) == Some(Outcome::Failed))
            .take(10)
            .map(|p| {
                format!(
                    "#{} {} ({})",
                    p.id,
                    p.plan.name,
                    p.branch.as_deref().unwrap_or("no branch")
                )
            })
            .collect();
        if !failures.is_empty() {
            text.push_str(&format!("\nfailed: {}", failures.join(", ")));
        }
        let since_secs = since
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let deployed: Vec<String> = inner
            .deployments
            .iter()
            .filter(|d| d.finished_at.is_some_and(|f| f >= since_secs))
            .map(|d| format!("{} to {}: {:?}", d.version, d.environment, d.state).to_lowercase())
            .collect();
        if !deployed.is_empty() {
            text.push_str(&format!("\ndeployments: {}", deployed.join(", ")));
        }
        let waiting = inner
            .pipelines
            .iter()
            .flat_map(|p| p.jobs.iter())
            .filter(|j| j.state == JobState::Done(Status::WaitingApproval))
            .count();
        if waiting > 0 {
            text.push_str(&format!(
                "\nwaiting for an approval now: {}",
                crate::plural(waiting, "job")
            ));
        }
        let period_name = channel.digest.clone().unwrap_or_default();
        server.notifier.send_to(
            index,
            &Notification {
                event: "digest",
                title: format!("RUNIX {period_name} digest"),
                text,
                link: server
                    .config
                    .forge
                    .public_url
                    .as_deref()
                    .map(|u| format!("{}/", u.trim_end_matches('/'))),
                pipeline: None,
                branch: None,
                environment: None,
            },
        );
    }
}

/// Looks for what is new on its own too: a job is stuck, or slow, even when nobody asks
/// anything. A thread of its own, so that it runs whatever runtime the server has.
pub(crate) fn schedule(server: std::sync::Weak<Server>) {
    let Some(every) = server.upgrade().map(|s| {
        let shortest = [
            Some(s.config.notify.stuck_after),
            Some(s.config.notify.slow_after),
            (s.config.notify.slower_than_usual > 0).then_some(s.config.notify.slower_by),
            s.config.notify.digest_period,
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(std::time::Duration::from_secs(120));
        (shortest / 4).clamp(
            std::time::Duration::from_millis(200),
            std::time::Duration::from_secs(30),
        )
    }) else {
        return;
    };
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(every);
            let Some(server) = crate::there(&server) else {
                break;
            };
            // Nobody to tell: whoever looks finds it then.
            if server.notifier.is_empty() && server.devices.is_empty() {
                continue;
            }
            let mut inner = server.inner.blocking_lock();
            inner.explain();
            notify(&server, &inner);
        }
    });
}

/// What the database keeps of the notifications, by name.
const WAITING: &str = "notifications";
const NOTICED: &str = "noticed";
const DIGESTS: &str = "digests";

/// When each digest went last, or began, in milliseconds since 1970, by the key of its
/// channel.
pub(crate) type Digests = std::collections::HashMap<String, u64>;

/// What the database has of the notifications.
#[derive(Default)]
pub(crate) struct Kept {
    waiting: u64,
    noticed: u64,
    digests: Digests,
}

/// Something of [`Kept`] once it is written.
pub(crate) enum Part {
    Waiting(u64),
    Noticed(u64),
    Digests(Digests),
}

impl Kept {
    pub(crate) fn has(&mut self, part: Part) {
        match part {
            Part::Waiting(n) => self.waiting = n,
            Part::Noticed(n) => self.noticed = n,
            Part::Digests(d) => self.digests = d,
        }
    }
}

/// Goes on where the server that stopped was: what was on its way goes, the last events
/// are shown, and the digests keep their day.
pub(crate) fn resume(
    server: &Server,
    mut states: std::collections::HashMap<String, serde_json::Value>,
) {
    fn read<T: serde::de::DeserializeOwned + Default>(value: Option<serde_json::Value>) -> T {
        value
            .and_then(|v| {
                serde_json::from_value(v)
                    .inspect_err(|e| tracing::error!("what was kept of the notifications: {e}"))
                    .ok()
            })
            .unwrap_or_default()
    }
    let Ok(mut kept) = server.kept_notes.lock() else {
        return;
    };
    server
        .devices
        .resume(states.remove(crate::devices::DEVICES));
    kept.digests = read(states.remove(DIGESTS));
    if let Ok(mut digests) = server.digests.lock() {
        digests.clone_from(&kept.digests);
    }
    if let Ok(mut notices) = server.notices.lock() {
        *notices = read(states.remove(NOTICED));
        kept.noticed = notices.back().map_or(0, |n| n.seq);
        if let Ok(mut told) = server.notified.lock() {
            let keyed = notices.iter().filter(|n| !n.key.is_empty());
            told.before = keyed
                .filter(|n| !told.keys.contains(&n.key))
                .map(|n| (n.key.clone(), n.notification.event.to_owned()))
                .collect();
        }
    }
    server.notifier.resume(read(states.remove(WAITING)));
}

/// What changed since the database was written: its name, its value, and what [`Kept`] has
/// once it is written.
pub(crate) fn unsaved(server: &Server) -> Vec<(&'static str, serde_json::Value, Part)> {
    let (Ok(kept), Ok(notices), Ok(digests)) = (
        server.kept_notes.lock(),
        server.notices.lock(),
        server.digests.lock(),
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut keep = |name, value: Result<serde_json::Value, serde_json::Error>, part| {
        out.extend(value.ok().map(|value| (name, value, part)));
    };
    // Its number before what it numbers: what changes in between is written next time.
    let waiting = server.notifier.changes();
    if waiting != kept.waiting {
        let value = serde_json::to_value(server.notifier.waiting());
        keep(WAITING, value, Part::Waiting(waiting));
    }
    let noticed = notices.back().map_or(0, |n| n.seq);
    if noticed != kept.noticed {
        let value = serde_json::to_value(&*notices);
        keep(NOTICED, value, Part::Noticed(noticed));
    }
    if *digests != kept.digests {
        let value = serde_json::to_value(&*digests);
        keep(DIGESTS, value, Part::Digests(digests.clone()));
    }
    out
}

/// How often what goes, or went, on its way to the channels is looked at: a number read, and
/// a server killed within that time of a message says it again.
const TICK: std::time::Duration = std::time::Duration::from_millis(100);

/// Writes what was sent soon after it was, though nobody asks anything: were the server
/// killed later, it would send it again.
pub(crate) fn follow(server: std::sync::Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            if server.db.is_none() {
                break;
            }
            if server
                .kept_notes
                .lock()
                .is_ok_and(|kept| kept.waiting == server.notifier.changes())
            {
                continue;
            }
            let mut inner = server.inner.lock().await;
            // The database is away: the next request finds out whether it is back.
            if !inner.unwritten {
                server.persist_quietly(&mut inner).await;
            } else if !server.retired() {
                server.notifier.go();
            }
        }
    });
}
