//! `GET /api/v1/events`: what changes on the server, as it happens, over a WebSocket
//! (spec §18): pipelines made and their outcomes, jobs and their states, the agents
//! (registered, online or not, paused, their load and what their machine uses), the
//! events noticed (what the channels of `--notify` are told) and, with `?logs=true`,
//! the lines of the logs. Each change once, an [`Event`] as JSON a message, to the
//! tokens that may read it: a token limited to some projects gets the events of their
//! pipelines and what was noticed of them only, and no agent (they belong to every
//! project). A pipeline says its progress: how many of its jobs are done, of how many.
//!
//! The same events are sent as server-sent events (`text/event-stream`, spec §27:
//! WebSocket / SSE) to a request that asks for them in its `Accept` header instead of
//! a WebSocket: an event a `data:` line, its JSON, then an empty line.
//!
//! It looks at the server as it is, every [`EVERY`], and sends what changed since it
//! last looked: whatever changed it (an agent, a retry, a cancellation, a restart), it
//! is seen. At first it sends the pipelines that are not done (all of one pipeline when
//! `?pipeline=` names it, with its log so far), and every agent; then what is noticed
//! from then on (not with `?pipeline=`).
//!
//! It lasts as long as the token it was opened with: revoked, expired or its team
//! removed, the stream is closed within seconds; its role and projects are followed.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{self, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use runix_auth::Identity;
use runix_runner::protocol::{Event, JobState};
use serde::Deserialize;

use crate::Shared;
use crate::access::Holder;

/// How often the server is looked at.
const EVERY: Duration = Duration::from_millis(200);

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Asked {
    /// Only this pipeline.
    pipeline: Option<u64>,
    /// The lines of the logs too.
    #[serde(default)]
    logs: bool,
}

/// What a connection was sent, to send only what changed.
#[derive(Default)]
struct Sent {
    pipelines: HashMap<u64, Event>,
    jobs: HashMap<(u64, usize), Event>,
    lines: HashMap<(u64, usize), usize>,
    runners: HashMap<String, Event>,
    /// Pipelines done whose last events were sent: not looked at again until they are
    /// not done any more (a retry).
    finished: HashSet<u64>,
    /// The number of the last event noticed that was looked at.
    noticed: u64,
}

pub(crate) async fn events(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let mut holder = match Holder::of(&server, &headers) {
        Ok(holder) => holder,
        Err(refusal) => return refusal.into_response(),
    };
    // The pipeline asked for: one there is, of the projects of the token.
    if let Some(id) = asked.pipeline {
        let repository = server
            .inner
            .lock()
            .await
            .pipeline(id)
            .map(|p| p.source.repository.clone());
        let Some(repository) = repository else {
            return crate::refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
        };
        if let Some(who) = holder.now(&server)
            && let Err(refusal) = crate::access::within(who, &repository)
        {
            return refusal.into_response();
        }
    }
    match upgrade {
        Ok(upgrade) => upgrade.on_upgrade(move |socket| stream(server, holder, asked, socket)),
        Err(rejection) if !wants_sse(&headers) => rejection.into_response(),
        Err(_) => sse_stream(server, holder, asked).await,
    }
}

/// The request asks for server-sent events.
fn wants_sse(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.split(';').next().unwrap_or("").trim() == "text/event-stream")
}

/// What is sent at first: nothing yet, and unless one pipeline is asked for, neither the
/// pipelines already done nor the lines already written.
async fn first(server: &Shared, asked: &Asked) -> Sent {
    let mut sent = Sent {
        noticed: crate::notify::last_noticed(server),
        ..Sent::default()
    };
    if asked.pipeline.is_none() {
        let inner = server.inner.lock().await;
        for p in inner.pipelines.iter().filter(|p| p.done) {
            sent.finished.insert(p.id);
        }
        for p in &inner.pipelines {
            for (i, job) in p.jobs.iter().enumerate() {
                sent.lines.insert((p.id, i), job.log.len());
            }
        }
    }
    sent
}

/// The events as server-sent events, until the other side goes away (the body is then
/// dropped) or its token is no longer valid; a comment every 15 seconds keeps the
/// connection open while nothing changes.
async fn sse_stream(server: Shared, holder: Holder, asked: Asked) -> Response {
    let sent = first(&server, &asked).await;
    let state = (
        server,
        holder,
        asked,
        sent,
        std::collections::VecDeque::new(),
        true,
    );
    let events = futures_util::stream::unfold(
        state,
        |(server, mut holder, asked, mut sent, mut queued, mut now)| async move {
            loop {
                if let Some(event) = queued.pop_front() {
                    let data = serde_json::to_string(&event).unwrap_or_default();
                    let event = sse::Event::default().data(data);
                    return Some((
                        Ok::<_, std::convert::Infallible>(event),
                        (server, holder, asked, sent, queued, now),
                    ));
                }
                if !now {
                    tokio::time::sleep(EVERY).await;
                }
                now = false;
                let who = holder.now(&server)?;
                queued.extend(changes(&server, who, &asked, &mut sent).await);
            }
        },
    );
    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn stream(server: Shared, mut holder: Holder, asked: Asked, mut socket: WebSocket) {
    let mut sent = first(&server, &asked).await;
    loop {
        let Some(who) = holder.now(&server) else {
            let why = if server.retired() {
                CloseFrame {
                    code: axum::extract::ws::close_code::RESTART,
                    reason: "this node no longer leads: another one answers".into(),
                }
            } else {
                CloseFrame {
                    code: axum::extract::ws::close_code::POLICY,
                    reason: "the token is no longer valid".into(),
                }
            };
            let _ = socket.send(Message::Close(Some(why))).await;
            return;
        };
        let news = changes(&server, who, &asked, &mut sent).await;
        for event in news {
            let Ok(text) = serde_json::to_string(&event) else {
                continue;
            };
            if socket.send(Message::Text(text.into())).await.is_err() {
                return;
            }
        }
        // Until the other side goes away; what it sends is not read otherwise.
        let until = Instant::now() + EVERY;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match tokio::time::timeout(left, socket.recv()).await {
                Err(_) => break,
                Ok(None | Some(Err(_)) | Some(Ok(Message::Close(_)))) => return,
                Ok(Some(Ok(_))) => {}
            }
        }
    }
}

/// What changed since `sent`, in order: pipelines, then their jobs and lines, then the
/// agents, then what was noticed.
async fn changes(server: &Shared, who: &Identity, asked: &Asked, sent: &mut Sent) -> Vec<Event> {
    let mut news = Vec::new();
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    for p in &inner.pipelines {
        if asked.pipeline.is_some_and(|id| id != p.id) || !who.covers(&p.source.repository) {
            continue;
        }
        if p.done && sent.finished.contains(&p.id) {
            continue;
        }
        sent.finished.remove(&p.id);
        let view = crate::view(p);
        let event = Event::Pipeline {
            pipeline: p.id,
            name: p.plan.name.clone(),
            repository: p.source.repository.clone(),
            branch: p.branch.clone(),
            outcome: view.outcome,
            paused: p.paused,
            done: p
                .jobs
                .iter()
                .filter(|j| matches!(j.state, JobState::Done(_)))
                .count(),
            jobs: p.jobs.len(),
        };
        // Its outcome once its jobs said how they ended: who waits for it has them all.
        let mut last = None;
        if sent.pipelines.get(&p.id) != Some(&event) {
            sent.pipelines.insert(p.id, event.clone());
            if view.outcome.is_some() {
                last = Some(event);
            } else {
                news.push(event);
            }
        }
        for (i, (job, planned)) in p.jobs.iter().zip(&p.plan.jobs).enumerate() {
            let event = Event::Job {
                pipeline: p.id,
                job: planned.id.clone(),
                state: job.state.clone(),
                agent: job.agent.clone(),
                attempts: job.attempts,
                waiting: job.waiting.clone(),
            };
            if sent.jobs.get(&(p.id, i)) != Some(&event) {
                sent.jobs.insert((p.id, i), event.clone());
                news.push(event);
            }
            if asked.logs {
                let from = sent.lines.get(&(p.id, i)).copied().unwrap_or(0);
                for (n, line) in job.log.iter().enumerate().skip(from) {
                    news.push(Event::Line {
                        pipeline: p.id,
                        job: planned.id.clone(),
                        number: n + 1,
                        stream: line.stream,
                        text: line.text.clone(),
                        at: line.at,
                    });
                }
                sent.lines.insert((p.id, i), job.log.len());
            }
        }
        news.extend(last);
        if p.done && p.jobs.iter().all(|j| matches!(j.state, JobState::Done(_))) {
            sent.finished.insert(p.id);
        }
    }
    // The agents belong to every project.
    if asked.pipeline.is_none() && who.projects.is_empty() {
        let now = Instant::now();
        for a in &inner.agents {
            // What its jobs hold is not in this event.
            let view = crate::agent_view(a, Default::default(), now);
            let event = Event::Runner {
                agent: view.id.clone(),
                name: view.name,
                online: view.online,
                paused: view.paused || view.group_paused,
                running: view.running,
                capacity: view.capacity,
                machine: view.machine,
            };
            if sent.runners.get(&view.id) != Some(&event) {
                sent.runners.insert(view.id, event.clone());
                news.push(event);
            }
        }
    }
    // What was noticed since.
    if asked.pipeline.is_none() {
        let (new, last) = crate::notify::noticed_after(server, who, sent.noticed);
        sent.noticed = last;
        news.extend(new.into_iter().map(|notice| Event::Notification { notice }));
    }
    news
}
