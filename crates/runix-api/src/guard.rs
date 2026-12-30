//! Hardening: limits per client address, a lock-out after repeated failed
//! authentications, an audit trail of every action, and security headers.
//!
//! - Every address has a bucket of requests (`Limits::per_second`, `Limits::burst`):
//!   beyond, 429 with `Retry-After`. An agent that proved who it is has one of its own:
//!   the machines of an office or of a cloud often share one address.
//! - An address whose authentications fail `Limits::auth_failures` times within a
//!   minute gets 429 for every request until the minute ends: tokens, agent secrets and
//!   the secret of the webhooks cannot be guessed at speed, wherever they are given. The
//!   same credential refused again counts once: a machine that asks again and again with
//!   one that expired guesses nothing, and does not lock out the others of its address.
//! - Every request that changes something (POST, PUT, PATCH, DELETE), except the
//!   traffic of the agents about their jobs, goes into the audit trail: when, who (the
//!   name of the token, or a fingerprint, never the token), from where (as the server
//!   is told to keep it), the action and its object, and the answer. In the database
//!   when there is one (it survives restarts and a change of leader); searched by time,
//!   actor and action, exported in CSV or JSON Lines, and expired after its retention.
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

pub use runix_audit::Addresses;
pub(crate) use runix_audit::iso8601;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Shared;

/// How much one client address may ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Requests per second, on average; 0: no limit.
    pub per_second: u32,
    /// Requests at once, above the average.
    pub burst: u32,
    /// Failed authentications in a minute, the same credential counting once, before the
    /// address is locked out until the minute ends; 0: never.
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
    /// The most requests at once.
    fn capacity(self) -> f64 {
        f64::from(self.burst.max(self.per_second))
    }

    /// No limit at all (benchmarks).
    pub const NONE: Limits = Limits {
        per_second: 0,
        burst: 0,
        auth_failures: 0,
    };
}

/// What an action was on, as its handler tells the audit trail when only the body of the
/// request says it.
#[derive(Clone)]
pub(crate) struct Object(pub(crate) String);

/// Who did it, as its handler tells the audit trail when the credential was in the body
/// of the request: `token:build-machines`.
#[derive(Clone)]
pub(crate) struct Actor(pub(crate) String);

/// The credential the body of a request gave, as its handler tells the count of the failed
/// authentications: its SHA-256.
#[derive(Clone)]
pub(crate) struct Tried(pub(crate) [u8; 32]);

/// More the audit trail keeps of a request than what it was: each action on its object,
/// by the same actor (a change of the workflow a pipeline was made of).
#[derive(Clone)]
pub(crate) struct Also(pub(crate) Vec<(&'static str, String)>);

/// What an agent did that the audit trail keeps, said by the handler of its request:
/// the agent, and each action (`job.start`, `job.finish`, `artifact.publish`) on its
/// object. The rest of the traffic of the agents (heartbeats, lines) is not kept.
#[derive(Clone)]
pub(crate) struct AgentActions {
    pub(crate) agent: String,
    pub(crate) actions: Vec<(&'static str, String)>,
}

/// What an action was, and on what, from its method, its route and its path.
pub(crate) fn describe(method: &Method, route: &str, path: &str) -> (String, Option<String>) {
    // The values of the parameters of the route, in order.
    let values: Vec<&str> = route
        .split('/')
        .zip(path.split('/'))
        .filter(|(r, _)| r.starts_with('{'))
        .map(|(_, p)| p)
        .collect();
    let first = values.first().copied();
    let last = path.rsplit('/').next().unwrap_or("");
    let on = |kind: &str| first.map(|v| format!("{kind} {v}"));
    let (action, object) = match (method.as_str(), route) {
        ("POST", protocol::REGISTER) => ("agent.register".to_owned(), None),
        ("POST", protocol::PIPELINES) => ("pipeline.create".to_owned(), None),
        ("POST", protocol::START | "/start") => ("pipeline.start".to_owned(), None),
        ("POST", protocol::SIMULATE) => ("pipeline.simulate".to_owned(), None),
        ("POST", "/api/v1/pipelines/{pipeline}/jobs/{job}/debug") => (
            "job.debug".to_owned(),
            values
                .get(1)
                .map(|j| format!("job {j} of pipeline {}", values[0])),
        ),
        // Who typed in the shell of a job, not what.
        ("POST", "/api/v1/pipelines/{pipeline}/jobs/{job}/input") => (
            "job.input".to_owned(),
            values
                .get(1)
                .map(|j| format!("job {j} of pipeline {}", values[0])),
        ),
        (
            "POST",
            "/api/v1/pipelines/{pipeline}/jobs/{job}/approve"
            | "/pipelines/{pipeline}/jobs/{job}/approve",
        ) => (
            "job.approve".to_owned(),
            values
                .get(1)
                .map(|j| format!("job {j} of pipeline {}", values[0])),
        ),
        (
            "POST",
            "/api/v1/pipelines/{pipeline}/jobs/{job}/retry"
            | "/pipelines/{pipeline}/jobs/{job}/retry",
        ) => (
            "job.retry".to_owned(),
            values
                .get(1)
                .map(|j| format!("job {j} of pipeline {}", values[0])),
        ),
        (
            "POST",
            "/api/v1/pipelines/{pipeline}/jobs/{job}/cancel"
            | "/pipelines/{pipeline}/jobs/{job}/cancel"
            // Told to the model of the server, which explains the failure.
            | "/api/v1/pipelines/{pipeline}/jobs/{job}/explain"
            | "/pipelines/{pipeline}/jobs/{job}/explain",
        ) => (
            format!("job.{last}"),
            values
                .get(1)
                .map(|j| format!("job {j} of pipeline {}", values[0])),
        ),
        ("POST", "/api/v1/pipelines/{pipeline}/replay" | "/pipelines/{pipeline}/replay")
        | ("POST", "/api/v1/pipelines/{pipeline}/cancel" | "/pipelines/{pipeline}/cancel")
        | ("POST", "/api/v1/pipelines/{pipeline}/pause" | "/pipelines/{pipeline}/pause")
        | ("POST", "/api/v1/pipelines/{pipeline}/resume" | "/pipelines/{pipeline}/resume")
        | ("POST", "/api/v1/pipelines/{pipeline}/summary" | "/pipelines/{pipeline}/summary")
        | ("POST", "/api/v1/pipelines/{pipeline}/approve" | "/pipelines/{pipeline}/approve") => {
            (format!("pipeline.{last}"), on("pipeline"))
        }
        ("PUT", "/api/v1/environments/{name}") => ("environment.set".to_owned(), on("environment")),
        ("POST", "/api/v1/environments/{name}/deploy" | "/environments/{name}/deploy") => {
            ("deployment.create".to_owned(), on("environment"))
        }
        ("POST", "/api/v1/environments/{name}/{action}" | "/environments/{name}/{action}") => {
            (format!("environment.{last}"), on("environment"))
        }
        ("POST", "/api/v1/incidents/{id}/{action}" | "/incidents/{id}/{action}") => {
            (format!("incident.{last}"), on("incident"))
        }
        ("POST", "/api/v1/alerts/{id}/acknowledge" | "/alerts/{id}/acknowledge") => {
            (format!("alert.{last}"), on("alert"))
        }
        ("POST", "/api/v1/deployments/{id}/{action}" | "/deployments/{id}/{action}") => {
            (format!("deployment.{last}"), on("deployment"))
        }
        ("POST", protocol::RELEASES) => ("release.create".to_owned(), None),
        (
            "POST",
            "/api/v1/releases/{version}/publish"
            | "/api/v1/releases/{version}/unpublish"
            | "/api/v1/releases/{version}/summary"
            | "/releases/{version}/summary"
            | "/releases/{version}/{action}",
        ) => (format!("release.{last}"), on("release")),
        ("PUT", "/api/v1/secrets/{name}") => ("secret.set".to_owned(), on("secret")),
        ("DELETE", "/api/v1/secrets/{name}") => ("secret.delete".to_owned(), on("secret")),
        ("POST", protocol::TOKENS) => ("token.create".to_owned(), None),
        ("PUT", protocol::POLICIES) => ("policy.set".to_owned(), None),
        ("PUT", "/api/v1/signing-keys/{key}") => ("signing-key.set".to_owned(), on("signing key")),
        (
            "POST",
            "/api/v1/agents/{agent}/pause"
            | "/api/v1/agents/{agent}/quarantine"
            | "/api/v1/agents/{agent}/resume"
            | "/agents/{agent}/pause"
            | "/agents/{agent}/quarantine"
            | "/agents/{agent}/resume",
        ) => (format!("agent.{last}"), on("agent")),
        ("PUT", "/api/v1/agents/{agent}") => ("agent.set".to_owned(), on("agent")),
        ("DELETE", "/api/v1/agents/{agent}") => ("agent.revoke".to_owned(), on("agent")),
        ("PUT", "/api/v1/runner-groups/{name}") => ("group.set".to_owned(), on("runner group")),
        ("DELETE", "/api/v1/runner-groups/{name}") => {
            ("group.delete".to_owned(), on("runner group"))
        }
        ("POST", "/api/v1/runner-groups/{name}/pause" | "/api/v1/runner-groups/{name}/resume") => {
            (format!("group.{last}"), on("runner group"))
        }
        ("PUT", "/api/v1/teams/{name}") => ("team.set".to_owned(), on("team")),
        ("DELETE", "/api/v1/teams/{name}") => ("team.delete".to_owned(), on("team")),
        ("POST", protocol::PROJECTS) => ("project.create".to_owned(), None),
        ("DELETE", "/api/v1/projects/{*name}") => (
            "project.delete".to_owned(),
            path.strip_prefix("/api/v1/projects/")
                .map(|name| format!("project {name}")),
        ),
        ("POST", protocol::INVITATIONS) => ("invitation.create".to_owned(), None),
        ("DELETE", "/api/v1/invitations/{id}") => {
            ("invitation.revoke".to_owned(), on("invitation"))
        }
        ("POST", protocol::ACCEPT) => ("invitation.accept".to_owned(), None),
        ("PUT", "/api/v1/organisations/{name}/quota") | ("POST", "/organisations/{name}/quota") => {
            ("organisation.quota".to_owned(), on("organisation"))
        }
        ("POST", "/organisations/{name}/invite") => {
            ("invitation.create".to_owned(), on("organisation"))
        }
        ("POST", "/organisations/{name}/members/{token}/revoke") => (
            "token.revoke".to_owned(),
            values.get(1).map(|t| format!("token {t}")),
        ),
        ("DELETE", "/api/v1/tokens/{name}") => ("token.revoke".to_owned(), on("token")),
        ("POST", protocol::FAULTS) => ("lab.fault.inject".to_owned(), None),
        ("DELETE", protocol::FAULTS) => ("lab.fault.clear".to_owned(), None),
        ("POST", protocol::WRITE | "/write") => ("workflow.write".to_owned(), None),
        ("DELETE", protocol::CACHES) => ("cache.forget".to_owned(), None),
        ("POST", protocol::COLLECT) => ("artifacts.collect".to_owned(), None),
        ("POST", protocol::ARTIFACTS_REPAIR) => ("artifacts.repair".to_owned(), None),
        ("PUT", "/registry/cargo/api/v1/crates/new") => ("package.publish".to_owned(), None),
        (
            "DELETE" | "PUT",
            "/registry/cargo/api/v1/crates/{name}/{version}/yank"
            | "/registry/cargo/api/v1/crates/{name}/{version}/unyank",
        ) => (
            format!("package.{last}"),
            values.get(1).map(|v| format!("crate {}@{v}", values[0])),
        ),
        ("POST", "/registry/pypi/legacy/") => ("package.publish".to_owned(), None),
        ("POST", "/registry/rubygems/api/v1/gems") => ("package.publish".to_owned(), None),
        ("PUT", "/registry/nuget/package/") => ("package.publish".to_owned(), None),
        ("DELETE" | "POST", "/registry/nuget/package/{id}/{version}") => (
            if method == "DELETE" {
                "package.unlist".to_owned()
            } else {
                "package.relist".to_owned()
            },
            values.get(1).map(|v| format!("nuget {} {v}", values[0])),
        ),
        ("PUT", "/registry/maven/{*path}") => {
            let rest = path.strip_prefix("/registry/maven/").unwrap_or("");
            match runix_registry::maven::kind(rest) {
                Ok(runix_registry::maven::Kind::File { .. }) => {
                    ("package.publish".to_owned(), Some(format!("maven {rest}")))
                }
                Ok(_) => ("package.metadata".to_owned(), Some(format!("maven {rest}"))),
                Err(_) => ("put /registry/maven/".to_owned(), None),
            }
        }
        ("PUT", "/registry/releases/{version}/{*file}") => ("release.attach".to_owned(), None),
        ("PUT", "/registry/generic/{*rest}") => {
            use runix_registry::generic::Route;
            let rest = path.strip_prefix("/registry/generic/").unwrap_or("");
            match runix_registry::generic::route(rest) {
                Some(Route::File {
                    package,
                    version,
                    file,
                }) => (
                    "package.publish".to_owned(),
                    Some(format!("generic {package}@{version}/{file}")),
                ),
                _ => ("put /registry/generic/".to_owned(), None),
            }
        }
        (m, "/registry/npm/{*rest}") => {
            use runix_registry::npm::Route;
            let rest = path.strip_prefix("/registry/npm/").unwrap_or("");
            match (m, runix_registry::npm::route(rest)) {
                ("PUT", Some(Route::Package(name))) => {
                    ("package.publish".to_owned(), Some(format!("npm {name}")))
                }
                ("PUT", Some(Route::Tag(name, tag))) => {
                    ("package.tag".to_owned(), Some(format!("npm {name} {tag}")))
                }
                ("DELETE", Some(Route::Tag(name, tag))) => (
                    "package.untag".to_owned(),
                    Some(format!("npm {name} {tag}")),
                ),
                (m, _) => (format!("{} /registry/npm/", m.to_lowercase()), None),
            }
        }
        (m, "/v2/{*rest}") => {
            use runix_registry::oci::Route;
            let image = |name: &str, reference: &str| {
                let at = if reference.starts_with("sha256:") {
                    '@'
                } else {
                    ':'
                };
                Some(format!("image {name}{at}{reference}"))
            };
            match (
                m,
                runix_registry::oci::route(path.strip_prefix("/v2/").unwrap_or("")),
            ) {
                ("PUT", Some(Route::Manifest(name, reference))) => {
                    ("image.push".to_owned(), image(&name, &reference))
                }
                ("DELETE", Some(Route::Manifest(name, reference))) => {
                    ("image.delete".to_owned(), image(&name, &reference))
                }
                ("POST" | "PATCH" | "PUT", Some(Route::Uploads(name) | Route::Upload(name, _))) => {
                    (
                        "image.upload".to_owned(),
                        Some(format!("repository {name}")),
                    )
                }
                ("DELETE", Some(Route::Upload(name, _))) => (
                    "image.upload.cancel".to_owned(),
                    Some(format!("repository {name}")),
                ),
                (m, _) => (format!("{} /v2/", m.to_lowercase()), None),
            }
        }
        ("POST", "/api/v1/hooks/git") => ("webhook.receive".to_owned(), None),
        ("POST", "/login") => ("session.open".to_owned(), None),
        ("POST", "/notifications/devices") => ("device.change".to_owned(), None),
        ("POST", "/notifications/devices/forget") => ("device.forget".to_owned(), None),
        ("POST", "/logout") => ("session.close".to_owned(), None),
        (m, r) => (format!("{} {r}", m.to_lowercase()), None),
    };
    (action, object)
}

/// Removes the actions older than the retention of the audit trail; how many.
pub(crate) async fn expire(server: &crate::Server, keep: Option<Duration>) -> u64 {
    let Some(keep) = keep else { return 0 };
    let before = SystemTime::now()
        .checked_sub(keep)
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    match &server.db {
        Some(db) => db.expire_audit(before).await.unwrap_or_else(|e| {
            tracing::error!("audit trail: not expired: {e}");
            0
        }),
        None => server.guard.lock().map_or(0, |mut g| {
            let was = g.trail.len();
            g.trail.retain(|e| e.at >= before);
            (was - g.trail.len()) as u64
        }),
    }
}

/// What an address did lately.
struct Client {
    /// Its requests, but those of the agents that proved who they are.
    asked: Bucket,
    /// Failed authentications since `window`, each credential once.
    failures: u32,
    /// Those credentials: the start of their SHA-256.
    refused: Vec<[u8; 8]>,
    window: Instant,
}

/// What may still be asked: refilled as time goes.
struct Bucket {
    tokens: f64,
    refilled: Instant,
}

impl Bucket {
    fn full(limits: Limits, now: Instant) -> Bucket {
        Bucket {
            tokens: limits.capacity(),
            refilled: now,
        }
    }

    /// Takes one request of it; false when there is none left.
    fn take(&mut self, limits: Limits, now: Instant) -> bool {
        if limits.per_second == 0 {
            return true;
        }
        let elapsed = now.duration_since(self.refilled).as_secs_f64();
        self.tokens = (self.tokens + elapsed * f64::from(limits.per_second)).min(limits.capacity());
        self.refilled = now;
        let left = self.tokens >= 1.0;
        if left {
            self.tokens -= 1.0;
        }
        left
    }

    /// Whether nothing was asked of it for long: full again, it says nothing.
    fn idle(&self, now: Instant) -> bool {
        now.duration_since(self.refilled) >= Duration::from_secs(600)
    }
}

/// The most addresses, and the most agents, remembered before those idle are forgotten.
const REMEMBERED: usize = 100_000;

#[derive(Default)]
pub(crate) struct Guard {
    clients: HashMap<String, Client>,
    /// The agents that proved who they are, by the SHA-256 of what they send for it.
    agents: HashMap<[u8; 32], Bucket>,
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

/// Whether the request gives a credential, wherever it is given: refused, it is a
/// failed authentication. One without any is asked for them (as Docker and Cargo are
/// first): it guesses nothing.
fn tries(request: &Request) -> bool {
    let headers = request.headers();
    headers.contains_key(header::AUTHORIZATION)
        || in_body(request)
        // The secret of the webhooks, or what it signed.
        || ["x-gitlab-token", "x-hub-signature", "x-hub-signature-256"]
            .iter()
            .any(|name| headers.contains_key(*name))
        // In the address (a badge), read as the handlers read it.
        || Query::<HashMap<String, String>>::try_from_uri(request.uri())
            .is_ok_and(|query| query.contains_key("token"))
}

/// Whether its credential is in its body: a token, the code of an invitation.
fn in_body(request: &Request) -> bool {
    matches!(
        request.uri().path(),
        "/login" | protocol::ACCEPT | protocol::REGISTER
    )
}

/// All the credentials it gives out of its body, to tell a guess from the same one again.
/// None for a signature: the same one over another body is another guess.
fn given(request: &Request) -> Option<Vec<u8>> {
    let headers = request.headers();
    if ["x-hub-signature", "x-hub-signature-256"]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return None;
    }
    let mut given = Vec::new();
    for name in ["authorization", "x-gitlab-token"] {
        for value in headers.get_all(name) {
            given.extend_from_slice(name.as_bytes());
            given.extend_from_slice(&crate::hash(&String::from_utf8_lossy(value.as_bytes())));
        }
    }
    if let Ok(query) = Query::<HashMap<String, String>>::try_from_uri(request.uri())
        && let Some(token) = query.get("token")
    {
        given.extend_from_slice(b"token");
        given.extend_from_slice(&crate::hash(token));
    }
    Some(given)
}

/// The limits, around every request.
pub(crate) async fn limit(State(server): State<Shared>, request: Request, next: Next) -> Response {
    limited(&server.guard, server.config.limits, request, next).await
}

/// The limits of what `counts` remembers of each address, around a request.
pub(crate) async fn limited(
    counts: &std::sync::Mutex<Guard>,
    limits: Limits,
    request: Request,
    next: Next,
) -> Response {
    let ip = address(&request);
    let now = Instant::now();
    let secret = crate::bearer(request.headers()).map(|s| crate::hash(&s));
    // Only an agent is answered well there.
    let proves = request.method() == Method::POST
        && matches!(request.uri().path(), protocol::HEARTBEAT | protocol::NEXT);
    if let Ok(mut guard) = counts.lock() {
        let Guard {
            clients, agents, ..
        } = &mut *guard;
        if clients.len() > REMEMBERED {
            clients.retain(|_, c| !c.asked.idle(now));
        }
        let client = clients.entry(ip.clone()).or_insert_with(|| Client {
            asked: Bucket::full(limits, now),
            failures: 0,
            refused: Vec::new(),
            window: now,
        });
        if now.duration_since(client.window) >= MINUTE {
            client.failures = 0;
            client.refused.clear();
            client.window = now;
        }
        if limits.auth_failures > 0 && client.failures >= limits.auth_failures {
            let left = MINUTE.saturating_sub(now.duration_since(client.window));
            return too_many(
                left.as_secs() + 1,
                "too many failed authentications from this address: wait",
            );
        }
        let (budget, whose) = match secret.and_then(|s| agents.get_mut(&s)) {
            Some(own) => (own, "too many requests from this agent: slow down"),
            None => (
                &mut client.asked,
                "too many requests from this address: slow down",
            ),
        };
        if !budget.take(limits, now) {
            return too_many(1, whose);
        }
    }
    let tried = tries(&request);
    let (given, in_body) = (given(&request).filter(|_| tried), in_body(&request));
    let mut response = next.run(request).await;
    if limits.per_second > 0
        && let Some(secret) = secret
    {
        let status = response.status();
        let refused = [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN].contains(&status);
        if let Ok(mut guard) = counts.lock() {
            if refused {
                guard.agents.remove(&secret);
            } else if proves && status.is_success() && !guard.agents.contains_key(&secret) {
                if guard.agents.len() > REMEMBERED {
                    guard.agents.retain(|_, own| !own.idle(now));
                }
                guard.agents.insert(secret, Bucket::full(limits, now));
            }
        }
    }
    // Nothing to remember when nothing locks out.
    if tried
        && limits.auth_failures > 0
        && response.status() == StatusCode::UNAUTHORIZED
        && let Ok(mut guard) = counts.lock()
        && let Some(client) = guard.clients.get_mut(&ip)
    {
        // One whose body was not read is a guess each time.
        let body = response.extensions().get::<Tried>();
        let same = given.filter(|_| body.is_some() == in_body).map(|mut all| {
            all.extend(body.iter().flat_map(|Tried(sha)| sha));
            let sha: [u8; 32] = Sha256::digest(&all).into();
            let mut start = [0; 8];
            start.copy_from_slice(&sha[..8]);
            start
        });
        match same {
            Some(same) if client.refused.contains(&same) => {}
            Some(same) => {
                client.refused.push(same);
                client.failures += 1;
            }
            None => client.failures += 1,
        }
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

/// Who holds this token, without any secret.
pub(crate) fn holder(server: &crate::Server, token: &str) -> String {
    // The code of an invitation, even one that opens nothing any more.
    if token.starts_with(runix_auth::INVITATION_PREFIX)
        && let Some(invitation) = crate::invitations::of(server, token)
    {
        return format!("invitation:{}", invitation.id);
    }
    match server.identity(token) {
        // A token the server started with: told apart by the start of its SHA-256.
        Some(who) if who.name == runix_auth::SERVER => {
            let sha = crate::hash(token);
            let hex: String = sha[..4].iter().map(|b| format!("{b:02x}")).collect();
            format!("token:{hex}")
        }
        Some(who) => format!("token:{}", who.name),
        None => "unknown credentials".into(),
    }
}

/// Who sent the request, without any secret.
async fn actor(server: &crate::Server, headers: &HeaderMap, route: &str) -> String {
    let session = || async {
        let who = crate::ui::session(server, &mut *server.inner.lock().await, headers)?;
        Some(if who.name == runix_auth::SERVER {
            "web".to_owned()
        } else {
            format!("web:{}", who.name)
        })
    };
    if crate::access::by_session(route)
        && let Some(who) = session().await
    {
        return who;
    }
    if let Some(token) = crate::bearer(headers) {
        return holder(server, &token);
    }
    if route == "/api/v1/hooks/git" {
        return "webhook".into();
    }
    session().await.unwrap_or_else(|| "anonymous".into())
}

/// Through what a request came: `webhook`, `web` (a session, or a page of the web
/// interface), `cli` (the `runix` command says so in its `User-Agent`), or `api`.
pub(crate) fn origin(actor: &str, route: &str, headers: &HeaderMap) -> String {
    let api =
        route.starts_with("/api/") || route.starts_with("/registry/") || route.starts_with("/v2");
    let origin = if route == "/api/v1/hooks/git" {
        "webhook"
    } else if actor == "web" || actor.starts_with("web:") || !api {
        "web"
    } else if headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ua| ua.starts_with("runix/"))
    {
        "cli"
    } else {
        "api"
    };
    origin.to_owned()
}

/// The pipeline an action names: that of its route, or the first `pipeline N` of its
/// object.
fn pipeline_named(route: &str, path: &str, object: Option<&str>) -> Option<u64> {
    if let Some(at) = route.split('/').position(|r| r == "{pipeline}") {
        return path.split('/').nth(at)?.parse().ok();
    }
    let object = object?;
    let rest = &object[object.find("pipeline ")? + "pipeline ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The project an action is about: that of the pipeline it names, or the project it
/// made or removed.
async fn project(
    server: &crate::Server,
    route: &str,
    path: &str,
    object: Option<&str>,
) -> Option<String> {
    if let Some(name) = object.and_then(|o| o.strip_prefix("project ")) {
        return Some(name.to_owned());
    }
    let id = pipeline_named(route, path, object)?;
    let inner = server.inner.lock().await;
    inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .map(|p| runix_auth::project_of(&p.source.repository))
}

/// The routes of the agents about their jobs: kept only for what their handler says
/// the agent did ([`AgentActions`]). The others under `/api/v1/agents/` are what people do
/// to an agent.
fn agent_traffic(route: &str) -> bool {
    matches!(
        route,
        protocol::RENEW | protocol::LEAVE | protocol::HEARTBEAT
    ) || route.starts_with("/api/v1/agents/jobs/")
        || route.starts_with("/api/v1/agents/blobs/")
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
    let ip = server
        .config
        .retention
        .audit_addresses
        .keep(&address(&request));
    let path = request.uri().path().to_owned();
    if agent_traffic(&route) {
        let response = next.run(request).await;
        if let Some(done) = response.extensions().get::<AgentActions>() {
            let at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            for (action, object) in &done.actions {
                keep(
                    &server,
                    AuditEntry {
                        at,
                        actor: format!("agent:{}", done.agent),
                        ip: ip.clone(),
                        method: method.to_string(),
                        route: route.clone(),
                        path: path.clone(),
                        status: response.status().as_u16(),
                        action: (*action).to_owned(),
                        object: Some(object.clone()),
                        origin: "agent".to_owned(),
                        project: project(&server, &route, &path, Some(object)).await,
                    },
                )
                .await;
            }
        }
        return response;
    }
    // In a task of its own: begun, the action goes to its end, its answer is kept (with an
    // `Idempotency-Key`) and it is written in the trail, even when its client goes away
    // (what waits for it here is then dropped, never that task).
    tokio::spawn(act(server, request, next, route, path, ip))
        .await
        .unwrap_or_else(|_| {
            crate::refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server failed while it did this: look at what was done",
            )
            .into_response()
        })
}

/// An action, done then written in the trail.
async fn act(
    server: Shared,
    request: Request,
    next: Next,
    route: String,
    path: String,
    ip: String,
) -> Response {
    let method = request.method().clone();
    let mut who = actor(&server, request.headers(), &route).await;
    let origin = origin(&who, &route, request.headers());
    let response = next.run(request).await;
    if let Some(Actor(said)) = response.extensions().get::<Actor>() {
        who.clone_from(said);
    }
    let (mut action, mut object) = describe(&method, &route, &path);
    // The answer of a request done before, given again: not done a second time.
    if response
        .headers()
        .contains_key(crate::idempotency::REPLAYED)
    {
        action.push_str(".replayed");
    }
    // What the handler found out (in the body) of what was acted on.
    if object.is_none() {
        object = response.extensions().get::<Object>().map(|o| o.0.clone());
    }
    let about = project(&server, &route, &path, object.as_deref()).await;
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
        project: about,
        action,
        object,
        origin,
    };
    let also = response.extensions().get::<Also>().cloned();
    for (action, object) in also.map(|a| a.0).unwrap_or_default() {
        let project = match project(&server, &entry.route, &entry.path, Some(&object)).await {
            Some(p) => Some(p),
            None => entry.project.clone(),
        };
        keep(
            &server,
            AuditEntry {
                action: action.to_owned(),
                object: Some(object),
                project,
                ..entry.clone()
            },
        )
        .await;
    }
    keep(&server, entry).await;
    response
}

/// An action the server did of itself (a schedule that came due), into the audit trail.
pub(crate) async fn record(server: &crate::Server, entry: AuditEntry) {
    keep(server, entry).await;
}

/// An action, into the audit trail: PostgreSQL when there is one, the memory of the
/// server otherwise.
async fn keep(server: &crate::Server, entry: AuditEntry) {
    match &server.db {
        Some(db) => {
            if let Err(e) = db.audit(&entry).await {
                tracing::error!("audit trail: {e}");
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
}

#[derive(Deserialize)]
pub(crate) struct Trail {
    /// How many: 100 by default, every one (up to a million) in an export.
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    since: Option<u64>,
    #[serde(default)]
    until: Option<u64>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    project: Option<String>,
    /// `json` (the default), `jsonl` or `csv`.
    #[serde(default)]
    format: Option<String>,
}

/// The most actions one export gives.
const EXPORT: usize = 1_000_000;

/// `GET /api/v1/audit`: the trail, the newest first, narrowed by time, actor and
/// action; or exported (`format=csv` or `jsonl`), the oldest first.
pub(crate) async fn trail(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<Trail>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let format = query.format.as_deref().unwrap_or("json");
    if !matches!(format, "json" | "jsonl" | "csv") {
        return crate::refuse(StatusCode::BAD_REQUEST, "format: json, jsonl or csv")
            .into_response();
    }
    let filter = protocol::AuditFilter {
        since: query.since,
        until: query.until,
        actor: query.actor,
        action: query.action,
        project: query.project,
    };
    let limit = query
        .limit
        .unwrap_or(if format == "json" { 100 } else { EXPORT })
        .clamp(1, EXPORT);
    let mut entries: Vec<AuditEntry> = match &server.db {
        Some(db) => match db.audit_trail(limit, &filter).await {
            Ok(e) => e,
            Err(e) => {
                return crate::refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                    .into_response();
            }
        },
        None => server
            .guard
            .lock()
            .map(|g| {
                g.trail
                    .iter()
                    .rev()
                    .filter(|e| filter.keeps(e))
                    .take(limit)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
    };
    if format == "json" {
        return Json(entries).into_response();
    }
    entries.reverse();
    let (body, kind, name) = if format == "csv" {
        (
            runix_audit::csv(&entries),
            "text/csv; charset=utf-8",
            "audit.csv",
        )
    } else {
        (
            runix_audit::jsonl(&entries),
            "application/jsonl",
            "audit.jsonl",
        )
    };
    (
        [
            (header::CONTENT_TYPE, kind.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn each_action_is_named_with_its_object() {
        let d = |m: Method, route: &str, path: &str| describe(&m, route, path);
        // Governance: the runners, the permissions, the quotas, the policies.
        assert_eq!(
            d(
                Method::DELETE,
                "/api/v1/agents/{agent}",
                "/api/v1/agents/agent-3"
            ),
            ("agent.revoke".into(), Some("agent agent-3".into()))
        );
        assert_eq!(
            d(
                Method::POST,
                "/api/v1/agents/{agent}/pause",
                "/api/v1/agents/mac-mini/pause"
            ),
            ("agent.pause".into(), Some("agent mac-mini".into()))
        );
        assert_eq!(
            d(
                Method::PUT,
                "/api/v1/agents/{agent}",
                "/api/v1/agents/mac-mini"
            ),
            ("agent.set".into(), Some("agent mac-mini".into()))
        );
        assert_eq!(
            d(
                Method::PUT,
                "/api/v1/runner-groups/{name}",
                "/api/v1/runner-groups/macs"
            ),
            ("group.set".into(), Some("runner group macs".into()))
        );
        assert_eq!(
            d(
                Method::POST,
                "/api/v1/runner-groups/{name}/pause",
                "/api/v1/runner-groups/macs/pause"
            ),
            ("group.pause".into(), Some("runner group macs".into()))
        );
        assert_eq!(
            d(Method::PUT, "/api/v1/teams/{name}", "/api/v1/teams/backend"),
            ("team.set".into(), Some("team backend".into()))
        );
        assert_eq!(
            d(
                Method::PUT,
                "/api/v1/organisations/{name}/quota",
                "/api/v1/organisations/acme/quota"
            ),
            (
                "organisation.quota".into(),
                Some("organisation acme".into())
            )
        );
        assert_eq!(
            d(
                Method::DELETE,
                "/api/v1/projects/{*name}",
                "/api/v1/projects/acme/app"
            ),
            ("project.delete".into(), Some("project acme/app".into()))
        );
        assert_eq!(
            d(Method::PUT, protocol::POLICIES, protocol::POLICIES),
            ("policy.set".into(), None)
        );
        assert_eq!(
            d(
                Method::DELETE,
                "/api/v1/tokens/{name}",
                "/api/v1/tokens/ci-bot"
            ),
            ("token.revoke".into(), Some("token ci-bot".into()))
        );
        assert_eq!(
            d(
                Method::POST,
                "/api/v1/pipelines/{pipeline}/pause",
                "/api/v1/pipelines/12/pause"
            ),
            ("pipeline.pause".into(), Some("pipeline 12".into()))
        );
        assert_eq!(
            d(
                Method::POST,
                "/api/v1/pipelines/{pipeline}/jobs/{job}/cancel",
                "/api/v1/pipelines/12/jobs/3/cancel"
            ),
            ("job.cancel".into(), Some("job 3 of pipeline 12".into()))
        );
        assert_eq!(
            d(
                Method::POST,
                "/api/v1/environments/{name}/{action}",
                "/api/v1/environments/prod/rollback"
            ),
            (
                "environment.rollback".into(),
                Some("environment prod".into())
            )
        );
        assert_eq!(
            d(
                Method::POST,
                "/releases/{version}/{action}",
                "/releases/1.2.0/publish"
            ),
            ("release.publish".into(), Some("release 1.2.0".into()))
        );
        assert_eq!(
            d(
                Method::PUT,
                "/api/v1/secrets/{name}",
                "/api/v1/secrets/DEPLOY_KEY"
            ),
            ("secret.set".into(), Some("secret DEPLOY_KEY".into()))
        );
        assert_eq!(
            d(Method::PATCH, "/api/v1/new", "/api/v1/new"),
            ("patch /api/v1/new".into(), None)
        );
    }

    /// The table of `docs/api.md` names every route (`tests/docs.rs`).
    #[test]
    fn every_action_has_a_name_the_same_from_the_web_and_the_api() {
        let docs = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/api.md");
        let docs = std::fs::read_to_string(docs).unwrap();
        let code = |cell: &str| Some(cell.trim().strip_prefix('`')?.strip_suffix('`')?.to_owned());
        let actions: std::collections::BTreeMap<(String, String), String> = docs
            .lines()
            .filter_map(|line| {
                let mut cells = line.split('|').skip(1);
                let (method, route) = (code(cells.next()?)?, code(cells.next()?)?);
                // What the path of a registry names is told by the registry; what it never
                // lets be done has no name.
                if method == "GET" || agent_traffic(&route) || route.contains("{*") {
                    return None;
                }
                let path: Vec<&str> = (route.split('/'))
                    .map(|part| if part.starts_with('{') { "1" } else { part })
                    .collect();
                let of = Method::from_bytes(method.as_bytes()).unwrap();
                let (action, _) = describe(&of, &route, &path.join("/"));
                Some(((method, route), action))
            })
            .collect();
        assert!(actions.len() > 80, "{}", actions.len());
        let unnamed: Vec<_> = actions.iter().filter(|(_, a)| a.contains(' ')).collect();
        let other: Vec<_> = (actions.iter())
            .filter(|((method, route), action)| {
                let twin = (method.clone(), format!("/api/v1{route}"));
                actions.get(&twin).is_some_and(|a| a != *action)
            })
            .collect();
        assert!(
            unnamed.is_empty() && other.is_empty(),
            "without a name: {unnamed:#?}\nanother name than by the API: {other:#?}"
        );
    }

    #[test]
    fn what_is_done_to_an_agent_is_kept_and_not_its_own_traffic() {
        for route in [
            protocol::REGISTER,
            "/api/v1/agents/{agent}",
            "/api/v1/agents/{agent}/pause",
            "/api/v1/agents/{agent}/resume",
        ] {
            assert!(!agent_traffic(route), "{route}");
        }
        for route in [
            protocol::RENEW,
            protocol::LEAVE,
            protocol::HEARTBEAT,
            protocol::NEXT,
            protocol::BLOBS_MISSING,
            "/api/v1/agents/blobs/{sha256}",
            "/api/v1/agents/jobs/{pipeline}/{job}/finish",
        ] {
            assert!(agent_traffic(route), "{route}");
        }
    }

    #[test]
    fn where_an_action_came_from_and_its_pipeline() {
        let mut cli = HeaderMap::new();
        cli.insert(header::USER_AGENT, HeaderValue::from_static("runix/0.1.0"));
        let none = HeaderMap::new();
        assert_eq!(origin("token:ci", protocol::PIPELINES, &cli), "cli");
        assert_eq!(origin("token:ci", protocol::PIPELINES, &none), "api");
        assert_eq!(origin("token:ci", "/v2/{*rest}", &none), "api");
        assert_eq!(origin("web:alice", "/api/v1/tokens", &none), "web");
        assert_eq!(origin("anonymous", "/login", &none), "web");
        assert_eq!(origin("webhook", "/api/v1/hooks/git", &none), "webhook");
        assert_eq!(
            pipeline_named(
                "/api/v1/pipelines/{pipeline}/cancel",
                "/api/v1/pipelines/12/cancel",
                None
            ),
            Some(12)
        );
        assert_eq!(
            pipeline_named(protocol::PIPELINES, "/api/v1/pipelines", Some("pipeline 7")),
            Some(7)
        );
        assert_eq!(
            pipeline_named("/x", "/x", Some("job build of pipeline 31")),
            Some(31)
        );
        assert_eq!(pipeline_named("/x", "/x", Some("secret K")), None);
    }
}
