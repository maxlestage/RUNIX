//! Hardening: limits per client address, a lock-out after repeated failed
//! authentications, an audit trail of every action, and security headers.
//!
//! - Every address has a bucket of requests (`Limits::per_second`, `Limits::burst`):
//!   beyond, 429 with `Retry-After`.
//! - An address whose authentications fail `Limits::auth_failures` times within a
//!   minute gets 429 for every request until the minute ends: tokens and agent secrets
//!   cannot be guessed at speed.
//! - Every request that changes something (POST, PUT, PATCH, DELETE), except the
//!   traffic of the agents about their jobs, goes into the audit trail: when, who (a
//!   fingerprint of the token, never the token), from where, what, and the answer. In
//!   the database when there is one (it survives restarts and a change of leader).
//! - Every answer says `nosniff`, no framing, no referrer.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{ConnectInfo, MatchedPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{self, AuditEntry};
use serde::Deserialize;

use crate::Shared;

/// How much one client address may ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Requests per second, on average; 0: no limit.
    pub per_second: u32,
    /// Requests at once, above the average.
    pub burst: u32,
    /// Failed authentications in a minute before the address is locked out until the
    /// minute ends; 0: never.
    pub auth_failures: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            per_second: 200,
            burst: 400,
            auth_failures: 20,
        }
    }
}

impl Limits {
    /// No limit at all (benchmarks).
    pub const NONE: Limits = Limits {
        per_second: 0,
        burst: 0,
        auth_failures: 0,
    };
}

/// What an address did lately.
struct Client {
    tokens: f64,
    refilled: Instant,
    /// Failed authentications since `window`.
    failures: u32,
    window: Instant,
}

#[derive(Default)]
pub(crate) struct Guard {
    clients: HashMap<String, Client>,
    /// The audit trail, when there is no database: the last actions.
    trail: VecDeque<AuditEntry>,
}

/// The most actions kept in memory.
const TRAIL: usize = 10_000;
const MINUTE: Duration = Duration::from_secs(60);

fn address(request: &Request) -> String {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_else(|| "local".into())
}

fn too_many(seconds: u64, why: &str) -> Response {
    let mut response = crate::refuse(StatusCode::TOO_MANY_REQUESTS, why).into_response();
    if let Ok(v) = HeaderValue::from_str(&seconds.max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, v);
    }
    response
}

/// The limits, around every request.
pub(crate) async fn limit(State(server): State<Shared>, request: Request, next: Next) -> Response {
    let limits = server.config.limits;
    let ip = address(&request);
    let now = Instant::now();
    if let Ok(mut guard) = server.guard.lock() {
        if guard.clients.len() > 100_000 {
            guard
                .clients
                .retain(|_, c| now.duration_since(c.refilled) < Duration::from_secs(600));
        }
        let client = guard.clients.entry(ip.clone()).or_insert(Client {
            tokens: f64::from(limits.burst.max(limits.per_second)),
            refilled: now,
            failures: 0,
            window: now,
        });
        if now.duration_since(client.window) >= MINUTE {
            client.failures = 0;
            client.window = now;
        }
        if limits.auth_failures > 0 && client.failures >= limits.auth_failures {
            let left = MINUTE.saturating_sub(now.duration_since(client.window));
            return too_many(
                left.as_secs() + 1,
                "too many failed authentications from this address: wait",
            );
        }
        if limits.per_second > 0 {
            let capacity = f64::from(limits.burst.max(limits.per_second));
            let elapsed = now.duration_since(client.refilled).as_secs_f64();
            client.tokens = (client.tokens + elapsed * f64::from(limits.per_second)).min(capacity);
            client.refilled = now;
            if client.tokens < 1.0 {
                return too_many(1, "too many requests from this address: slow down");
            }
            client.tokens -= 1.0;
        }
    }
    let mut response = next.run(request).await;
    if response.status() == StatusCode::UNAUTHORIZED
        && let Ok(mut guard) = server.guard.lock()
        && let Some(client) = guard.clients.get_mut(&ip)
    {
        client.failures += 1;
    }
    let headers = response.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// Who sent the request, without any secret.
async fn actor(server: &crate::Server, headers: &HeaderMap, route: &str) -> String {
    if let Some(token) = crate::bearer(headers) {
        return match server.identity(token) {
            // A token the server started with: told apart by the start of its SHA-256.
            Some(who) if who.name == runix_auth::SERVER => {
                let sha = crate::hash(token);
                let hex: String = sha[..4].iter().map(|b| format!("{b:02x}")).collect();
                format!("token:{hex}")
            }
            Some(who) => format!("token:{}", who.name),
            None => "unknown credentials".into(),
        };
    }
    if route == "/api/v1/hooks/git" {
        return "webhook".into();
    }
    if let Some(who) = crate::ui::session(&mut *server.inner.lock().await, headers) {
        return if who.name == runix_auth::SERVER {
            "web".into()
        } else {
            format!("web:{}", who.name)
        };
    }
    "anonymous".into()
}

/// The routes of the agents about their jobs: not actions of a person.
fn agent_traffic(route: &str) -> bool {
    route.starts_with("/api/v1/agents/") && route != protocol::REGISTER
}

/// Every action, into the audit trail.
pub(crate) async fn audit(State(server): State<Shared>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    if !matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        return next.run(request).await;
    }
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    if agent_traffic(&route) {
        return next.run(request).await;
    }
    let ip = address(&request);
    let path = request.uri().path().to_owned();
    let who = actor(&server, request.headers(), &route).await;
    let response = next.run(request).await;
    let entry = AuditEntry {
        at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        actor: who,
        ip,
        method: method.to_string(),
        route,
        path,
        status: response.status().as_u16(),
    };
    match &server.db {
        Some(db) => {
            if let Err(e) = db.audit(&entry).await {
                eprintln!("audit trail: {e}");
            }
        }
        None => {
            if let Ok(mut guard) = server.guard.lock() {
                if guard.trail.len() >= TRAIL {
                    guard.trail.pop_front();
                }
                guard.trail.push_back(entry);
            }
        }
    }
    response
}

#[derive(Deserialize)]
pub(crate) struct Trail {
    #[serde(default = "hundred")]
    limit: usize,
}

fn hundred() -> usize {
    100
}

/// `GET /api/v1/audit?limit=N`.
pub(crate) async fn trail(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(Trail { limit }): Query<Trail>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let limit = limit.clamp(1, TRAIL);
    let entries = match &server.db {
        Some(db) => match db.audit_trail(limit).await {
            Ok(e) => e,
            Err(e) => {
                return crate::refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                    .into_response();
            }
        },
        None => server
            .guard
            .lock()
            .map(|g| g.trail.iter().rev().take(limit).cloned().collect())
            .unwrap_or_default(),
    };
    Json(entries).into_response()
}
