//! `Idempotency-Key`: a request of the API that changes something, sent again with the
//! same key by the same caller (a client that lost the answer to a network error), gets
//! the answer it got the first time, and is not done a second time; the same key with
//! another request is refused. Sent twice at once, it is done once. A client that goes away
//! meanwhile changes nothing: the request is done, and its answer kept, apart from the
//! connection it came by ([`crate::guard::audit`]). Only an answer that succeeded is kept
//! (a request refused changed nothing: sent again, it is tried again), a day, in PostgreSQL
//! when there is a database, so a restart of the server does not forget it.
//!
//! The key is kept before the request is done, its answer after. A server stopped in
//! between does not know, started again, how far the request went. What it does then of the
//! same request:
//!
//! - one that makes a pipeline or a deployment ([`makes`]): the key is written with it, all
//!   or nothing ([`Asked`]). It is there, and the answer is known; or it is not, and the
//!   request is done;
//! - one that says how things are to be, or that is refused once it was done
//!   ([`repeats`]): it is done, again or not, which changes nothing more. Refused then, it
//!   says that it may have been done the first time;
//! - any other: it says that it does not know (409), rather than do it a second time.
//!
//! Where an answer holds a secret (a new token, the code of an invitation) or a request
//! does (a secret set), the server keeps neither, and refuses the key there.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol;
use sha2::{Digest, Sha256};

use crate::{Refusal, Shared, refuse};

/// The header that carries the key.
pub(crate) const HEADER: &str = "idempotency-key";
/// The header of an answer given again: `true`.
pub(crate) const REPLAYED: &str = "idempotent-replayed";
/// How long an answer is kept.
pub(crate) const KEPT: Duration = Duration::from_secs(24 * 3600);
/// The largest request, and the largest answer, a key holds for.
const LIMIT: usize = 1 << 20;
/// The most a caller has kept: beyond either, its oldest answers go.
const MOST_KEYS: usize = 10_000;
const MOST_BYTES: usize = 64 << 20;
/// How often what is older than [`KEPT`] is looked for, in seconds.
const PURGE_EVERY: u64 = 60;
/// How long before what the database did not take is written again.
const WRITE_AGAIN: Duration = Duration::from_secs(5);

/// An answer kept.
#[derive(Clone, Debug)]
struct Answer {
    status: u16,
    content_type: String,
    body: Bytes,
    /// What the audit trail was told the request was on.
    object: Option<String>,
}

/// What is kept of a key: the request sent with it, and its answer.
#[derive(Clone, Debug)]
struct Kept {
    request: [u8; 32],
    /// None while the request is being done. Found without one when nobody does it any
    /// more, its answer was never kept: whether it was done is not known.
    answer: Option<Answer>,
    at: u64,
}

impl Kept {
    fn bytes(&self) -> usize {
        self.answer.as_ref().map_or(0, |a| {
            a.body.len() + a.content_type.len() + a.object.as_ref().map_or(0, String::len)
        })
    }
}

/// Of a caller, a key.
pub(crate) type Name = (String, String);

/// The key of a request, for what it makes to be kept with it.
#[derive(Clone)]
pub(crate) struct Asked(pub(crate) Arc<Name>);

/// What a route makes, when that is all it does, and the status it then answers with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Makes {
    Pipeline(StatusCode),
    Deployment(StatusCode),
}

fn makes(method: &Method, route: &str, path: &str) -> Option<Makes> {
    if method != Method::POST {
        return None;
    }
    match route {
        protocol::PIPELINES | protocol::START => Some(Makes::Pipeline(StatusCode::OK)),
        "/api/v1/pipelines/{pipeline}/replay" | "/api/v1/pipelines/{pipeline}/jobs/{job}/debug" => {
            Some(Makes::Pipeline(StatusCode::CREATED))
        }
        "/api/v1/environments/{name}/deploy" => Some(Makes::Deployment(StatusCode::CREATED)),
        "/api/v1/environments/{name}/{action}" if path.ends_with("/rollback") => {
            Some(Makes::Deployment(StatusCode::OK))
        }
        _ => None,
    }
}

/// Whether a request done a second time changes nothing more: it says how something is to
/// be (paused, locked, its quota), or is refused once it was done (approved, resolved,
/// a release of that version made). A `PUT` and a `DELETE` always are such.
fn repeats(method: &Method, route: &str) -> bool {
    if method != Method::POST {
        return true;
    }
    matches!(
        route,
        protocol::COLLECT
            | protocol::ARTIFACTS_REPAIR
            | protocol::RELEASES
            | protocol::PROJECTS
            // The faults of the lab end with the server that had them.
            | protocol::FAULTS
            | "/api/v1/agents/{agent}/pause"
            | "/api/v1/agents/{agent}/quarantine"
            | "/api/v1/agents/{agent}/resume"
            | "/api/v1/runner-groups/{name}/pause"
            | "/api/v1/runner-groups/{name}/resume"
            | "/api/v1/pipelines/{pipeline}/cancel"
            | "/api/v1/pipelines/{pipeline}/pause"
            | "/api/v1/pipelines/{pipeline}/resume"
            | "/api/v1/pipelines/{pipeline}/approve"
            | "/api/v1/pipelines/{pipeline}/jobs/{job}/cancel"
            | "/api/v1/pipelines/{pipeline}/jobs/{job}/approve"
            | "/api/v1/releases/{version}/publish"
            | "/api/v1/releases/{version}/unpublish"
            // `rollback` is known by what it makes.
            | "/api/v1/environments/{name}/{action}"
            | "/api/v1/deployments/{id}/{action}"
            | "/api/v1/incidents/{id}/{action}"
            | "/api/v1/alerts/{id}/acknowledge"
    )
}

/// The answer to the request that made a pipeline or a deployment, were it lost with the
/// server that made it.
async fn made(server: &Shared, name: &Name, makes: Makes) -> Option<Answer> {
    let inner = server.inner.lock().await;
    let (status, body, object) = match makes {
        Makes::Pipeline(status) => {
            let mut newest = inner.pipelines.iter().rev();
            let made = newest.find(|p| p.asked.as_deref() == Some(name))?;
            let body = serde_json::to_vec(&protocol::Submitted {
                pipeline: made.id,
                jobs: made.jobs.len(),
            });
            (status, body.ok()?, Some(format!("pipeline {}", made.id)))
        }
        // What it is on is in its path.
        Makes::Deployment(status) => (status, crate::deploys::made(&inner, name)?, None),
    };
    Some(Answer {
        status: status.as_u16(),
        content_type: "application/json".into(),
        body: body.into(),
        object,
    })
}

/// What is kept of one caller.
#[derive(Default)]
struct Caller {
    /// By key, each with its number in `order`.
    kept: HashMap<String, (u64, Kept)>,
    /// The keys as they were kept, the oldest first.
    order: BTreeMap<u64, String>,
    bytes: usize,
}

impl Caller {
    fn remove(&mut self, key: &str) {
        if let Some((number, kept)) = self.kept.remove(key) {
            self.order.remove(&number);
            self.bytes -= key.len() + kept.bytes();
        }
    }

    /// The oldest key, and when it was kept.
    fn oldest(&self) -> Option<(String, u64)> {
        let key = self.order.values().next()?;
        Some((key.clone(), self.kept.get(key)?.1.at))
    }
}

/// The answers kept, by caller and key; and the requests being answered now, so that
/// the same one sent twice at once waits for the first.
#[derive(Default)]
pub(crate) struct Keys {
    callers: HashMap<String, Caller>,
    /// How many were ever kept: the number of the next one.
    count: u64,
    /// When what is too old was last looked for.
    purged: u64,
    busy: HashMap<Name, Arc<tokio::sync::Mutex<()>>>,
}

impl Keys {
    fn get(&self, name: &Name) -> Option<Kept> {
        let (_, kept) = self.callers.get(&name.0)?.kept.get(&name.1)?;
        (kept.at >= since()).then(|| kept.clone())
    }

    /// Keeps it, in the place of what was kept of its key; the oldest keys of its caller
    /// that went to make room for it.
    fn put(&mut self, name: &Name, kept: Kept) -> Vec<String> {
        self.count += 1;
        let caller = self.callers.entry(name.0.clone()).or_default();
        caller.remove(&name.1);
        caller.bytes += name.1.len() + kept.bytes();
        caller.order.insert(self.count, name.1.clone());
        caller.kept.insert(name.1.clone(), (self.count, kept));
        let mut gone = Vec::new();
        while (caller.kept.len() > MOST_KEYS || caller.bytes > MOST_BYTES) && caller.kept.len() > 1
        {
            let Some((key, _)) = caller.oldest() else {
                break;
            };
            caller.remove(&key);
            gone.push(key);
        }
        gone
    }

    fn remove(&mut self, name: &Name) {
        if let Some(caller) = self.callers.get_mut(&name.0) {
            caller.remove(&name.1);
        }
    }

    /// Forgets what is too old, once in [`PURGE_EVERY`]: before when, when it did.
    fn purge(&mut self) -> Option<u64> {
        let now = now();
        if now.abs_diff(self.purged) < PURGE_EVERY {
            return None;
        }
        self.purged = now;
        let before = since();
        self.callers.retain(|_, caller| {
            while let Some((key, _)) = caller.oldest().filter(|(_, at)| *at < before) {
                caller.remove(&key);
            }
            !caller.kept.is_empty()
        });
        Some(before)
    }
}

/// The turn of a request among those of the same key: one at a time, the next one finds
/// what the one before kept. Its place goes with the last of them, however it ends.
struct Turn {
    keys: Arc<std::sync::Mutex<Keys>>,
    name: Name,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Turn {
    fn of(keys: &Arc<std::sync::Mutex<Keys>>, name: &Name) -> Option<Turn> {
        let lock = keys
            .lock()
            .ok()?
            .busy
            .entry(name.clone())
            .or_default()
            .clone();
        Some(Turn {
            keys: keys.clone(),
            name: name.clone(),
            lock,
        })
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Ok(mut keys) = self.keys.lock() {
            // Given back while the keys are held: of two that end at once, the last sees
            // that it is.
            drop(std::mem::take(&mut self.lock));
            if keys
                .busy
                .get(&self.name)
                .is_some_and(|place| Arc::strong_count(place) == 1)
            {
                keys.busy.remove(&self.name);
            }
        }
    }
}

/// The turn of what is done once, whoever asks: held until dropped.
pub(crate) struct Held {
    // Given back before the turn looks whether anyone waits for it.
    _lock: tokio::sync::OwnedMutexGuard<()>,
    _turn: Turn,
}

/// Waits for the turn of `name`.
pub(crate) async fn turn(server: &Shared, name: &Name) -> Option<Held> {
    let turn = Turn::of(&server.idempotent, name)?;
    let lock = turn.lock.clone().lock_owned().await;
    Some(Held {
        _lock: lock,
        _turn: turn,
    })
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Since when the answers are kept (seconds since 1970).
pub(crate) fn since() -> u64 {
    now().saturating_sub(KEPT.as_secs())
}

/// The key of a request, if it has one: 1 to 255 visible ASCII characters.
fn key(headers: &HeaderMap) -> Result<Option<String>, Refusal> {
    let Some(value) = headers.get(HEADER) else {
        return Ok(None);
    };
    match value.to_str() {
        Ok(key) if (1..=255).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic()) => {
            Ok(Some(key.to_owned()))
        }
        _ => Err(refuse(
            StatusCode::BAD_REQUEST,
            "Idempotency-Key: 1 to 255 visible ASCII characters (a UUID, say)",
        )),
    }
}

/// Whether the server keeps nothing of this route: its answer holds a secret shown
/// once, or its request does.
fn secret(method: &Method, route: &str) -> bool {
    (method == Method::POST && (route == protocol::TOKENS || route == protocol::INVITATIONS))
        || (method == Method::PUT && route == "/api/v1/secrets/{name}")
}

/// Whether this route changes nothing, though it is asked with a `POST`: done again, it
/// makes nothing twice, and nothing of it is kept.
fn changes_nothing(route: &str) -> bool {
    matches!(
        route,
        protocol::SIMULATE
            | "/api/v1/pipelines/{pipeline}/jobs/{job}/explain"
            | "/api/v1/pipelines/{pipeline}/summary"
            | "/api/v1/releases/{version}/summary"
            | protocol::WRITE
    )
}

/// What the database kept, the oldest first.
pub(crate) fn loaded(rows: Vec<runix_db::IdempotentAnswer>) -> Keys {
    let mut keys = Keys::default();
    for row in rows {
        let answer = row.status.map(|status| Answer {
            status,
            content_type: row.content_type,
            body: row.body.into(),
            object: row.object,
        });
        keys.put(
            &(row.caller, row.key),
            Kept {
                request: row.request,
                answer,
                at: row.created_at,
            },
        );
    }
    keys
}

fn again(answer: &Answer) -> Response {
    let mut response = Response::new(Body::from(answer.body.clone()));
    *response.status_mut() = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::OK);
    if let Ok(kind) = HeaderValue::from_str(&answer.content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    response
        .headers_mut()
        .insert(REPLAYED, HeaderValue::from_static("true"));
    if let Some(object) = &answer.object {
        response
            .extensions_mut()
            .insert(crate::guard::Object(object.clone()));
    }
    response
}

/// Every request of the API that changes something and has a key: answered as it was
/// the first time, or done and its answer kept. After the credentials and the
/// permission of the route were checked: a key gives nothing to who may not ask. The
/// audit trail, around it, runs it apart from the connection of its client.
pub(crate) async fn replay(State(server): State<Shared>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let changes = matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) && !changes_nothing(&route);
    // The API of the people: an agent, a forge and a code check credentials of their own.
    if !changes || !route.starts_with("/api/") || crate::access::required(&method, &route).is_none()
    {
        return next.run(request).await;
    }
    let key = match key(request.headers()) {
        Ok(Some(key)) => key,
        Ok(None) => return next.run(request).await,
        Err(refusal) => return refusal.into_response(),
    };
    if secret(&method, &route) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "Idempotency-Key: this route gives or takes a secret, which the server does not keep: send the request without a key",
        )
        .into_response();
    }
    let caller = match crate::access::caller(&server, request.headers()) {
        Ok(who) => who.name,
        Err(refusal) => return refusal.into_response(),
    };
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, LIMIT).await else {
        return refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Idempotency-Key: a request of more than 1 MiB is not kept: send it without a key",
        )
        .into_response();
    };
    let mut hash = Sha256::new();
    hash.update(method.as_str());
    hash.update(b" ");
    hash.update(parts.uri.path_and_query().map_or("", |p| p.as_str()));
    hash.update(b"\n");
    hash.update(&body);
    let digest: [u8; 32] = hash.finalize().into();
    let name = (caller, key);
    let mut request = Request::from_parts(parts, Body::from(body));
    let makes = makes(&method, &route, request.uri().path());
    let repeats = repeats(&method, &route);
    if makes.is_some() {
        request
            .extensions_mut()
            .insert(Asked(Arc::new(name.clone())));
    }
    let what = Doing {
        digest,
        makes,
        repeats,
    };
    once(server, name, what, request, next).await
}

/// A request about to be done, or done before.
struct Doing {
    digest: [u8; 32],
    makes: Option<Makes>,
    repeats: bool,
}

/// The answer kept of a request, or the request done and its answer kept.
async fn once(
    server: Shared,
    name: Name,
    Doing {
        digest,
        makes,
        repeats,
    }: Doing,
    request: Request,
    next: Next,
) -> Response {
    let broken = || refuse(StatusCode::INTERNAL_SERVER_ERROR, "idempotency").into_response();
    let Some(turn) = Turn::of(&server.idempotent, &name) else {
        return broken();
    };
    let _held = turn.lock.lock().await;
    let Ok(seen) = server.idempotent.lock().map(|keys| keys.get(&name)) else {
        return broken();
    };
    // Begun before, and not known to be done.
    let mut doubt = false;
    match seen {
        Some(kept) if kept.request != digest => {
            return refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "the Idempotency-Key `{}` was used for another request: a new request needs a new key",
                    name.1
                ),
            )
            .into_response();
        }
        Some(Kept {
            answer: Some(answer),
            ..
        }) => return again(&answer),
        // Nobody does it now (it would have the turn): stopped or failed on the way.
        Some(_) if let Some(makes) = makes => {
            if let Some(answer) = made(&server, &name, makes).await {
                let response = again(&answer);
                let kept = Kept {
                    request: digest,
                    answer: Some(answer),
                    at: now(),
                };
                let _ = keep(&server, &name, Some(kept)).await;
                return response;
            }
            // It made none: it is done now.
        }
        Some(_) if repeats => doubt = true,
        Some(_) => {
            return refuse(
                StatusCode::CONFLICT,
                format!(
                    "this request was begun with the Idempotency-Key `{}` before the server stopped, and its answer was not kept: whether it was done is not known. Look at what is there before sending it again with a new key",
                    name.1
                ),
            )
            .into_response();
        }
        None => {}
    }
    let begun = Kept {
        request: digest,
        answer: None,
        at: now(),
    };
    if let Err(e) = keep(&server, &name, Some(begun)).await {
        // Rather than do it without a trace of its key.
        if let Ok(mut keys) = server.idempotent.lock() {
            keys.remove(&name);
        }
        let mut response = refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "the database cannot keep the Idempotency-Key `{}` now ({e}): nothing was done, send the request again",
                name.1
            ),
        )
        .into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return response;
    }
    let response = next.run(request).await;
    // Refused, it changed nothing: sent again, it is tried again.
    if doubt && response.status().is_client_error() {
        // Because it was done the first time, maybe. Its key stays: sent again, it says so
        // again.
        return maybe_done(response).await;
    }
    if !response.status().is_success() {
        let _ = keep(&server, &name, None).await;
        return response;
    }
    // The size of a body that is all there; none for one that is still being made (a
    // stream). What is not kept stays begun: sent again, it is not done a second time.
    let size = response.body().size_hint().upper();
    if size.is_none_or(|s| s > LIMIT as u64) {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(body) = axum::body::to_bytes(body, LIMIT).await else {
        return refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the answer could not be read",
        )
        .into_response();
    };
    let kept = Kept {
        request: digest,
        answer: Some(Answer {
            status: parts.status.as_u16(),
            content_type: parts
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|t| t.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned(),
            body: body.clone(),
            object: parts
                .extensions
                .get::<crate::guard::Object>()
                .map(|o| o.0.clone()),
        }),
        at: now(),
    };
    let _ = keep(&server, &name, Some(kept)).await;
    Response::from_parts(parts, Body::from(body))
}

/// The refusal of a request that was begun before the server stopped: it says so.
async fn maybe_done(response: Response) -> Response {
    let (mut parts, body) = response.into_parts();
    let Ok(body) = axum::body::to_bytes(body, LIMIT).await else {
        return parts.status.into_response();
    };
    let plain = (parts.headers.get(header::CONTENT_TYPE))
        .is_none_or(|t| t.to_str().is_ok_and(|t| t.starts_with("text/plain")));
    if !plain {
        return Response::from_parts(parts, Body::from(body));
    }
    parts.headers.remove(header::CONTENT_LENGTH);
    let said = String::from_utf8_lossy(&body);
    let text = format!(
        "{said} (this request was begun before the server stopped: it may have been done then)"
    );
    Response::from_parts(parts, Body::from(text))
}

/// Keeps what is known of a key (none: nothing any more), in memory then in the
/// database when there is one (later, when it does not take it now); what is too old or
/// too much goes on the way.
async fn keep(server: &Shared, name: &Name, kept: Option<Kept>) -> Result<(), runix_db::Error> {
    let (gone, expired) = match server.idempotent.lock() {
        Ok(mut keys) => {
            let gone = match kept.clone() {
                Some(kept) => keys.put(name, kept),
                None => {
                    keys.remove(name);
                    Vec::new()
                }
            };
            (gone, keys.purge())
        }
        Err(_) => (Vec::new(), None),
    };
    let Some(db) = &server.db else { return Ok(()) };
    // What stays there too long is only forgotten later, or at the next start.
    let forgotten = async {
        if !gone.is_empty() {
            db.forget_idempotent_keys(&name.0, &gone).await?;
        }
        if let Some(before) = expired {
            db.expire_idempotent_answers(before).await?;
        }
        Ok::<_, runix_db::Error>(())
    }
    .await;
    if let Err(e) = forgotten {
        tracing::warn!("old Idempotency-Keys stay in the database: {e}");
    }
    let written = write(db, name, kept).await;
    if let Err(e) = &written {
        tracing::warn!(
            "the Idempotency-Key {} is not in the database yet: {e}",
            name.1
        );
        write_later(server, name);
    }
    written
}

/// Writes what is known of a key to the database.
async fn write(db: &runix_db::Db, name: &Name, kept: Option<Kept>) -> Result<(), runix_db::Error> {
    let Some(kept) = kept else {
        return db
            .forget_idempotent_keys(&name.0, std::slice::from_ref(&name.1))
            .await;
    };
    let (status, answer) = match kept.answer {
        Some(answer) => (Some(answer.status), answer),
        None => (
            None,
            Answer {
                status: 0,
                content_type: String::new(),
                body: Bytes::new(),
                object: None,
            },
        ),
    };
    db.save_idempotent_answer(&runix_db::IdempotentAnswer {
        caller: name.0.clone(),
        key: name.1.clone(),
        request: kept.request,
        status,
        content_type: answer.content_type,
        body: answer.body.to_vec(),
        object: answer.object,
        created_at: kept.at,
    })
    .await
}

/// Writes what memory holds of a key to the database once it takes it.
fn write_later(server: &Shared, name: &Name) {
    let (server, name) = (Arc::downgrade(server), name.clone());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(WRITE_AGAIN).await;
            let Some(server) = crate::there(&server) else {
                return;
            };
            // Not while a request with that key is being done: it writes its own.
            let Some(turn) = Turn::of(&server.idempotent, &name) else {
                return;
            };
            let _held = turn.lock.lock().await;
            let Ok(now) = server.idempotent.lock().map(|keys| keys.get(&name)) else {
                return;
            };
            let Some(db) = &server.db else { return };
            if write(db, &name, now).await.is_ok() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_short_and_visible_and_some_routes_keep_nothing() {
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(HEADER, HeaderValue::from_str(value).unwrap());
            key(&headers)
        };
        assert_eq!(key(&HeaderMap::new()).ok().flatten(), None);
        assert_eq!(with("a-uuid-1").ok().flatten().as_deref(), Some("a-uuid-1"));
        assert!(with("two words").is_err());
        assert!(with(&"k".repeat(256)).is_err());
        assert!(secret(&Method::POST, protocol::TOKENS));
        assert!(secret(&Method::POST, protocol::INVITATIONS));
        assert!(secret(&Method::PUT, "/api/v1/secrets/{name}"));
        // Removed, a secret is in neither its request nor its answer.
        assert!(!secret(&Method::DELETE, "/api/v1/secrets/{name}"));
        assert!(!secret(&Method::DELETE, "/api/v1/tokens/{name}"));
        assert!(!secret(&Method::POST, protocol::PIPELINES));
    }

    /// Every route of the people that is asked with a `POST` is known for what it does when
    /// it is done again: a new one is thought of.
    #[test]
    fn what_each_route_does_when_done_again_is_known() {
        // Another attempt of a job, more lines typed: done twice, they are there twice.
        let not_known = [
            "/api/v1/pipelines/{pipeline}/jobs/{job}/retry",
            "/api/v1/pipelines/{pipeline}/jobs/{job}/input",
        ];
        let docs = include_str!("../../../docs/api.md");
        let mut seen = 0;
        for line in docs.lines() {
            let Some(rest) = line.strip_prefix("| `POST` | `/api/") else {
                continue;
            };
            let route = format!("/api/{}", rest.split('`').next().unwrap());
            if crate::access::required(&Method::POST, &route).is_none() {
                continue;
            }
            seen += 1;
            let path = match route.contains("{action}") {
                true => route.replace("{action}", "lock"),
                false => route.clone(),
            };
            let ways = [
                secret(&Method::POST, &route),
                changes_nothing(&route),
                makes(&Method::POST, &route, &path).is_some(),
                repeats(&Method::POST, &route),
                not_known.contains(&route.as_str()),
            ];
            assert_eq!(ways.iter().filter(|w| **w).count(), 1, "{route}: {ways:?}");
        }
        assert!(seen > 25, "{seen}");
        let action = "/api/v1/environments/{name}/{action}";
        let on = |path| makes(&Method::POST, action, path);
        assert_eq!(
            on("/api/v1/environments/production/rollback"),
            Some(Makes::Deployment(StatusCode::OK))
        );
        assert_eq!(on("/api/v1/environments/rollback/lock"), None);
        assert!(repeats(&Method::PUT, "/api/v1/teams/{name}"));
        assert!(repeats(&Method::DELETE, "/api/v1/teams/{name}"));
    }

    fn kept(size: usize, at: u64) -> Kept {
        Kept {
            request: [0; 32],
            answer: Some(Answer {
                status: 200,
                content_type: String::new(),
                body: vec![0; size].into(),
                object: None,
            }),
            at,
        }
    }

    fn name(caller: &str, key: impl ToString) -> Name {
        (caller.to_owned(), key.to_string())
    }

    #[test]
    fn a_caller_keeps_so_many_answers_and_so_many_bytes_the_oldest_go() {
        let mut keys = Keys::default();
        let at = now();
        keys.put(&name("other", "o"), kept(1, at));
        for i in 0..MOST_KEYS {
            assert!(keys.put(&name("ci", i), kept(1, at)).is_empty());
        }
        assert_eq!(keys.put(&name("ci", "one-more"), kept(1, at)), ["0"]);
        assert!(keys.get(&name("ci", 0)).is_none());
        assert!(keys.get(&name("ci", 1)).is_some());
        // Kept again (begun, then answered), a key counts once, as the newest.
        assert!(keys.put(&name("ci", 1), kept(1, at)).is_empty());
        assert_eq!(keys.put(&name("ci", "another"), kept(1, at)), ["2"]);
        assert_eq!(keys.callers["ci"].kept.len(), MOST_KEYS);
        assert_eq!(keys.callers["ci"].order.len(), MOST_KEYS);

        // By their size, whatever their number.
        for i in 0..64 {
            keys.put(&name("big", i), kept(LIMIT, at));
        }
        let big = &keys.callers["big"];
        assert!(
            big.bytes <= MOST_BYTES && big.kept.len() == 63,
            "{}",
            big.bytes
        );
        assert!(keys.get(&name("big", 0)).is_none());
        // Nobody pays for another.
        assert!(keys.get(&name("other", "o")).is_some());
        keys.remove(&name("other", "o"));
        assert_eq!(keys.callers["other"].bytes, 0);
    }

    #[test]
    fn what_is_too_old_goes_once_a_minute_at_most() {
        let mut keys = Keys::default();
        let at = now();
        keys.put(&name("ci", "old"), kept(1, at - KEPT.as_secs() - 60));
        keys.put(&name("ci", "new"), kept(1, at));
        keys.put(&name("gone", "old"), kept(1, at - KEPT.as_secs() - 60));
        // Too old, it is not given again, there or not.
        assert!(keys.get(&name("ci", "old")).is_none());
        assert!(keys.purge().is_some());
        assert_eq!(keys.callers["ci"].kept.len(), 1);
        assert!(!keys.callers.contains_key("gone"));
        assert!(keys.purge().is_none(), "looked for a moment ago");
    }

    #[tokio::test]
    async fn the_place_of_a_key_goes_with_the_last_that_wants_it_however_it_ends() {
        let keys = Arc::new(std::sync::Mutex::new(Keys::default()));
        let places = || keys.lock().unwrap().busy.len();
        let name = name("ci", "a");
        let first = Turn::of(&keys, &name).unwrap();
        let held = first.lock.lock().await;
        // Another waits for it, and is dropped before its turn comes.
        let second = Turn::of(&keys, &name).unwrap();
        assert!(second.lock.try_lock().is_err(), "one at a time");
        let waits = tokio::spawn(async move {
            let _held = second.lock.lock().await;
        });
        tokio::task::yield_now().await;
        waits.abort();
        assert!(waits.await.unwrap_err().is_cancelled());
        assert_eq!(places(), 1, "the first still has it");
        drop(held);
        drop(first);
        assert_eq!(places(), 0);
        // The one that has it panics.
        let third = Turn::of(&keys, &name).unwrap();
        let failed = tokio::spawn(async move {
            let _held = third.lock.lock().await;
            panic!("the handler failed");
        });
        assert!(failed.await.unwrap_err().is_panic());
        assert_eq!(places(), 0);
    }

    #[test]
    fn what_changes_nothing_is_not_kept() {
        assert!(changes_nothing(protocol::SIMULATE));
        assert!(changes_nothing(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/explain"
        ));
        assert!(!changes_nothing(protocol::PIPELINES));
    }
}
