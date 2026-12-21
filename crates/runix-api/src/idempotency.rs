//! `Idempotency-Key`: a request that creates a pipeline, sent again with the same key by
//! the same caller (a client that lost the answer to a network error), gets the pipeline
//! it created the first time, not a second one; the same key with another request is
//! refused. The keys are kept a day, in PostgreSQL when there is a database, so a
//! restart of the server does not forget them.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, StatusCode};
use runix_runner::protocol::Submitted;

use crate::{Refusal, refuse};

/// The header that carries the key.
pub(crate) const HEADER: &str = "idempotency-key";
/// The header of an answer given again: `true`.
pub(crate) const REPLAYED: &str = "idempotent-replayed";
/// How long a key is kept.
pub(crate) const KEPT: Duration = Duration::from_secs(24 * 3600);

/// A request that created a pipeline, and its answer.
#[derive(Clone, Debug)]
pub(crate) struct Kept {
    request: [u8; 32],
    pub(crate) answer: Submitted,
    at: u64,
}

/// The keys, by caller and key.
pub(crate) type Keys = HashMap<(String, String), Kept>;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Since when the keys are kept (seconds since 1970).
pub(crate) fn since() -> u64 {
    now().saturating_sub(KEPT.as_secs())
}

/// The key of a request, if it has one: 1 to 255 visible ASCII characters.
pub(crate) fn key(headers: &HeaderMap) -> Result<Option<String>, Refusal> {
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

/// What a key already used says of a request: the answer it got, given again; or a
/// refusal, when the key was used for another request.
pub(crate) fn seen(
    keys: &Keys,
    caller: &str,
    key: &str,
    request: &[u8; 32],
) -> Option<Result<Submitted, Refusal>> {
    let kept = keys.get(&(caller.to_owned(), key.to_owned()))?;
    if kept.at < since() {
        return None;
    }
    Some(if &kept.request == request {
        Ok(kept.answer.clone())
    } else {
        Err(refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "the Idempotency-Key `{key}` was used for another request (pipeline {}): a new request needs a new key",
                kept.answer.pipeline
            ),
        ))
    })
}

/// Keeps the key of a request that created a pipeline, forgetting those too old; what
/// the database keeps.
pub(crate) fn keep(
    keys: &mut Keys,
    caller: &str,
    key: &str,
    request: [u8; 32],
    answer: &Submitted,
) -> runix_db::IdempotencyKey {
    let oldest = since();
    keys.retain(|_, kept| kept.at >= oldest);
    let at = now();
    keys.insert(
        (caller.to_owned(), key.to_owned()),
        Kept {
            request,
            answer: answer.clone(),
            at,
        },
    );
    runix_db::IdempotencyKey {
        caller: caller.to_owned(),
        key: key.to_owned(),
        request,
        pipeline: answer.pipeline,
        jobs: answer.jobs,
        created_at: at,
    }
}

/// The keys the database kept.
pub(crate) fn loaded(rows: Vec<runix_db::IdempotencyKey>) -> Keys {
    rows.into_iter()
        .map(|row| {
            (
                (row.caller, row.key),
                Kept {
                    request: row.request,
                    answer: Submitted {
                        pipeline: row.pipeline,
                        jobs: row.jobs,
                    },
                    at: row.created_at,
                },
            )
        })
        .collect()
}
