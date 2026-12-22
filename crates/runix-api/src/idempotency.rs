//! `Idempotency-Key`: a request of the API that changes something, sent again with the
//! same key by the same caller (a client that lost the answer to a network error), gets
//! the answer it got the first time, and is not done a second time; the same key with
//! another request is refused. Sent twice at once, it is done once. Only an answer
//! that succeeded is kept (a request refused changed nothing: sent again, it is tried
//! again), a day, in PostgreSQL when there is a database, so a restart of the server
//! does not forget it.
//!
//! Where an answer holds a secret (a new token, the code of an invitation) or a request
//! does (a secret set), the server keeps neither, and refuses the key there.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::{Body, HttpBody};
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

/// An answer kept, and the request it answered.
#[derive(Clone, Debug)]
struct Kept {
    request: [u8; 32],
    status: u16,
    content_type: String,
    body: Vec<u8>,
    at: u64,
}

type Name = (String, String);

/// The answers kept, by caller and key; and the requests being answered now, so that
/// the same one sent twice at once waits for the first.
#[derive(Default)]
pub(crate) struct Keys {
    answers: HashMap<Name, Kept>,
    busy: HashMap<Name, Arc<tokio::sync::Mutex<()>>>,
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
        || route == "/api/v1/secrets/{name}"
}

/// The answers the database kept.
pub(crate) fn loaded(rows: Vec<runix_db::IdempotentAnswer>) -> Keys {
    Keys {
        answers: rows
            .into_iter()
            .map(|row| {
                (
                    (row.caller, row.key),
                    Kept {
                        request: row.request,
                        status: row.status,
                        content_type: row.content_type,
                        body: row.body,
                        at: row.created_at,
                    },
                )
            })
            .collect(),
        busy: HashMap::new(),
    }
}

fn again(kept: &Kept) -> Response {
    let mut response = Response::new(Body::from(kept.body.clone()));
    *response.status_mut() = StatusCode::from_u16(kept.status).unwrap_or(StatusCode::OK);
    if let Ok(kind) = HeaderValue::from_str(&kept.content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    response
        .headers_mut()
        .insert(REPLAYED, HeaderValue::from_static("true"));
    response
}

/// Every request of the API that changes something and has a key: answered as it was
/// the first time, or done and its answer kept. After the credentials and the
/// permission of the route were checked: a key gives nothing to who may not ask.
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
    );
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

    // One at a time for a key: the second waits, then finds the answer of the first.
    let turn = {
        let Ok(mut keys) = server.idempotent.lock() else {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, "idempotency").into_response();
        };
        keys.busy.entry(name.clone()).or_default().clone()
    };
    let held = turn.lock().await;
    let seen = server
        .idempotent
        .lock()
        .ok()
        .and_then(|keys| keys.answers.get(&name).filter(|k| k.at >= since()).cloned());
    let response = match seen {
        Some(kept) if kept.request == digest => again(&kept),
        Some(_) => refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "the Idempotency-Key `{}` was used for another request: a new request needs a new key",
                name.1
            ),
        )
        .into_response(),
        None => {
            let response = next
                .run(Request::from_parts(parts, Body::from(body)))
                .await;
            keep(&server, &name, digest, response).await
        }
    };
    drop(held);
    if let Ok(mut keys) = server.idempotent.lock()
        && Arc::strong_count(&turn) <= 2
    {
        keys.busy.remove(&name);
    }
    response
}

/// Keeps an answer that succeeded and is small enough to be read; the answer, as it
/// goes on.
async fn keep(server: &Shared, name: &Name, request: [u8; 32], response: Response) -> Response {
    // The size of a body that is all there; none for one that is still being made (a
    // stream), which goes on as it is.
    let size = response.body().size_hint().upper();
    if !response.status().is_success() || size.is_none_or(|s| s > LIMIT as u64) {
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
        request,
        status: parts.status.as_u16(),
        content_type: parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|t| t.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned(),
        body: body.to_vec(),
        at: now(),
    };
    let oldest = since();
    if let Ok(mut keys) = server.idempotent.lock() {
        keys.answers.retain(|_, k| k.at >= oldest);
        keys.answers.insert(name.clone(), kept.clone());
    }
    if let Some(db) = &server.db {
        let row = runix_db::IdempotentAnswer {
            caller: name.0.clone(),
            key: name.1.clone(),
            request,
            status: kept.status,
            content_type: kept.content_type,
            body: kept.body,
            created_at: kept.at,
        };
        if let Err(e) = db.save_idempotent_answer(&row, oldest).await {
            tracing::warn!(
                "the answer of the Idempotency-Key {} is not kept: {e}",
                name.1
            );
        }
    }
    Response::from_parts(parts, Body::from(body))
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
        assert!(!secret(&Method::DELETE, "/api/v1/tokens/{name}"));
        assert!(!secret(&Method::POST, protocol::PIPELINES));
    }
}
