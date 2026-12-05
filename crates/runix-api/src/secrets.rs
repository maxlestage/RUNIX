//! The secrets of the server: set (or replaced, for a rotation), listed without their
//! values, removed (revocation); given to a job only when it names them and its
//! pipeline is in their scope.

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
    names: &[String],
) -> Result<Vec<(String, Value)>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let vault = vault.map_err(|e| format!("secrets unavailable on this server: {e}"))?;
    names
        .iter()
        .map(|name| {
            let found = sealed
                .iter()
                .find(|s| s.name == *name && runix_secrets::in_scope(s, repository, branch))
                .ok_or_else(|| {
                    format!(
                        "secret {name} is not available to this pipeline ({repository}{})",
                        branch.map(|b| format!(", branch {b}")).unwrap_or_default()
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
        updated_at: s.updated_at,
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
    let sealed = match vault.seal(
        &request.repository,
        &name,
        request.branches,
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
    let replaced = inner
        .secrets
        .iter()
        .position(|s| s.repository == sealed.repository && s.name == sealed.name);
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
        && let Err(e) = db.delete_secret(&which.repository, &name).await
    {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")).into_response();
    }
    let before = inner.secrets.len();
    inner
        .secrets
        .retain(|s| !(s.repository == which.repository && s.name == name));
    if inner.secrets.len() < before {
        StatusCode::NO_CONTENT.into_response()
    } else {
        refuse(StatusCode::NOT_FOUND, "no such secret").into_response()
    }
}
