//! The secrets of the server: set (or replaced, for a rotation), listed without their
//! values, removed (revocation); given to a job only when it names them and its
//! pipeline is in their scope. A secret of an environment goes to the deployments to
//! it only, and comes before a secret of the same name of the whole repository.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{SecretView, SetSecret};
use runix_secrets::{Sealed, Value, Vault};

use crate::{Shared, refuse};

/// The values of the secrets a job asked for, or why one is missing.
pub(crate) fn given(
    vault: Result<&Vault, &String>,
    sealed: &[Sealed],
    repository: &str,
    branch: Option<&str>,
    environment: Option<&str>,
    names: &[String],
) -> Result<Vec<(String, Value)>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let vault = vault.map_err(|e| format!("secrets unavailable on this server: {e}"))?;
    let now = now();
    names
        .iter()
        .map(|name| {
            let in_scope: Vec<&Sealed> = sealed
                .iter()
                .filter(|s| {
                    s.name == *name && runix_secrets::in_scope(s, repository, branch, environment)
                })
                .collect();
            // A temporary secret whose time is up is given no more.
            if !in_scope.is_empty() && in_scope.iter().all(|s| runix_secrets::expired(s, now)) {
                return Err(format!(
                    "secret {name} has expired: it is given to no job any more"
                ));
            }
            // The environment's own first.
            let found = in_scope
                .into_iter()
                .filter(|s| !runix_secrets::expired(s, now))
                .max_by_key(|s| s.environment.is_some())
                .ok_or_else(|| {
                    format!(
                        "secret {name} is not available to this pipeline ({repository}{}{})",
                        branch.map(|b| format!(", branch {b}")).unwrap_or_default(),
                        environment
                            .map(|e| format!(", deploying to {e}"))
                            .unwrap_or_default()
                    )
                })?;
            Ok((name.clone(), vault.open_secret(found)?))
        })
        .collect()
}

fn view(s: &Sealed) -> SecretView {
    SecretView {
        name: s.name.clone(),
        repository: s.repository.clone(),
        branches: s.branches.clone(),
        environment: s.environment.clone(),
        expires_at: s.expires_at,
        updated_at: s.updated_at,
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How often the temporary secrets whose time is up are removed.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// Removes the temporary secrets whose time is up, from the server and its database,
/// now and then; until then they are already given to no job.
pub(crate) fn schedule(server: std::sync::Weak<crate::Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(SWEEP_EVERY).await;
            let Some(server) = server.upgrade() else {
                break;
            };
            sweep(&server).await;
        }
    });
}

/// The temporary secrets whose time is up, removed.
async fn sweep(server: &crate::Server) {
    let now = now();
    let mut inner = server.inner.lock().await;
    let gone: Vec<Sealed> = inner
        .secrets
        .iter()
        .filter(|s| runix_secrets::expired(s, now))
        .cloned()
        .collect();
    for s in gone {
        if let Some(db) = &server.db
            && let Err(e) = db
                .delete_secret(&s.repository, &s.name, s.environment.as_deref())
                .await
        {
            tracing::warn!("secret {} of {}: not removed: {e}", s.name, s.repository);
            continue;
        }
        inner.secrets.retain(|kept| {
            !(kept.repository == s.repository
                && kept.name == s.name
                && kept.environment == s.environment)
        });
        tracing::info!("secret {} of {} expired: removed", s.name, s.repository);
    }
}

pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let inner = server.inner.lock().await;
    // A token limited to some projects sees their secrets only.
    Json(
        inner
            .secrets
            .iter()
            .filter(|s| who.covers(&s.repository))
            .map(view)
            .collect::<Vec<_>>(),
    )
    .into_response()
}

pub(crate) async fn set(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(request): Json<SetSecret>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    if !runix_secrets::valid_name(&name) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "a secret name is in capitals, digits and `_`, and does not start with RUNIX",
        )
        .into_response();
    }
    if request.repository.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, "the repository is needed").into_response();
    }
    if let Some(environment) = &request.environment {
        if !runix_deploy::valid_name(environment) {
            return refuse(
                StatusCode::BAD_REQUEST,
                "an environment is named in lowercase letters, digits and `-`",
            )
            .into_response();
        }
        if !request.branches.is_empty() {
            return refuse(
                StatusCode::BAD_REQUEST,
                "a secret of an environment goes to the deployments to it, not to branches",
            )
            .into_response();
        }
    }
    if let Err(refusal) = crate::access::caller(&server, &headers)
        .and_then(|who| crate::access::within(&who, &request.repository))
    {
        return refusal.into_response();
    }
    let vault = match &server.vault {
        Ok(v) => v,
        Err(e) => {
            return refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("no secrets key: {e}"),
            )
            .into_response();
        }
    };
    if request.expires_in == Some(0) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "expires_in: a temporary secret lasts at least a second",
        )
        .into_response();
    }
    let expires_at = request
        .expires_in
        .map(|seconds| now().saturating_add(seconds));
    let sealed = match vault.seal_until(
        &request.repository,
        &name,
        request.branches,
        request.environment.as_deref(),
        expires_at,
        &request.value.0,
    ) {
        Ok(s) => s,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    let mut inner = server.inner.lock().await;
    if let Some(db) = &server.db
        && let Err(e) = db.save_secret(&sealed).await
    {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")).into_response();
    }
    let replaced = inner.secrets.iter().position(|s| {
        s.repository == sealed.repository
            && s.name == sealed.name
            && s.environment == sealed.environment
    });
    let code = match replaced {
        Some(i) => {
            inner.secrets[i] = sealed.clone();
            StatusCode::OK
        }
        None => {
            inner.secrets.push(sealed.clone());
            StatusCode::CREATED
        }
    };
    (code, Json(view(&sealed))).into_response()
}

#[derive(serde::Deserialize)]
pub(crate) struct Which {
    repository: String,
    /// The secret of this environment, not the one of the whole repository.
    environment: Option<String>,
}

pub(crate) async fn remove(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(which): Query<Which>,
) -> Response {
    if let Err(refusal) = crate::access::caller(&server, &headers)
        .and_then(|who| crate::access::within(&who, &which.repository))
    {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    if let Some(db) = &server.db
        && let Err(e) = db
            .delete_secret(&which.repository, &name, which.environment.as_deref())
            .await
    {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")).into_response();
    }
    let before = inner.secrets.len();
    inner.secrets.retain(|s| {
        !(s.repository == which.repository && s.name == name && s.environment == which.environment)
    });
    if inner.secrets.len() < before {
        StatusCode::NO_CONTENT.into_response()
    } else {
        refuse(StatusCode::NOT_FOUND, "no such secret").into_response()
    }
}
