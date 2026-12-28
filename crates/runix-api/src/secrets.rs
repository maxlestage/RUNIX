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

use crate::external::Unrevoked;
use crate::{Shared, refuse};

/// The job that asks for secrets, and where it runs.
pub(crate) struct Asking<'a> {
    pub repository: &'a str,
    pub branch: Option<&'a str>,
    /// The environment its pipeline deploys to.
    pub environment: Option<&'a str>,
    /// The name of its pipeline.
    pub pipeline: &'a str,
    /// Its id.
    pub job: &'a str,
    /// A manual job a person approved.
    pub approved: bool,
}

/// The secrets a job asked for: the values of those kept, and the names and the
/// references of the dynamic ones, which Vault issues for it.
pub(crate) type Given = (Vec<(String, Value)>, Vec<(String, String)>);

/// The secrets a job asked for, or why one is missing.
pub(crate) fn given(
    vault: Result<&Vault, &String>,
    sealed: &[Sealed],
    asking: &Asking,
    names: &[String],
) -> Result<Given, String> {
    let Asking {
        repository,
        branch,
        environment,
        pipeline,
        job,
        approved,
    } = *asking;
    if names.is_empty() {
        return Ok((Vec::new(), Vec::new()));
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
            // The environment's own first, then the repository's before the
            // organisation's.
            let found = in_scope
                .into_iter()
                .filter(|s| !runix_secrets::expired(s, now))
                .max_by_key(|s| (s.environment.is_some(), s.organisation.is_none()))
                .ok_or_else(|| {
                    format!(
                        "secret {name} is not available to this pipeline ({repository}{}{})",
                        branch.map(|b| format!(", branch {b}")).unwrap_or_default(),
                        environment
                            .map(|e| format!(", deploying to {e}"))
                            .unwrap_or_default()
                    )
                })?;
            // Kept for other pipelines, like for other jobs below.
            if !runix_secrets::for_pipeline(found, pipeline) {
                return Err(format!(
                    "secret {name} is kept from the pipeline {pipeline}: it is given only to {}",
                    found.pipelines.join(", ")
                ));
            }
            // Kept for other jobs: this one does not get it, nor a wider one instead.
            if !runix_secrets::for_job(found, job) {
                return Err(format!(
                    "secret {name} is kept from the job {job}: it is given only to {}",
                    found.jobs.join(", ")
                ));
            }
            // Kept until a person has looked: a job nobody approved does not get it.
            if found.approval && !approved {
                return Err(format!(
                    "secret {name} is given only to a manual job a person approved: {job} was not"
                ));
            }
            // Issued for each job: nothing kept to open.
            if let Some(reference) = found
                .external
                .as_deref()
                .filter(|r| crate::external::is_dynamic(r))
            {
                return Ok(Err((name.clone(), reference.to_owned())));
            }
            Ok(Ok((name.clone(), vault.open_secret(found)?)))
        })
        .collect::<Result<Vec<_>, String>>()
        .map(|all| {
            let (kept, issued): (Vec<_>, Vec<_>) = all.into_iter().partition(Result::is_ok);
            (
                kept.into_iter().filter_map(Result::ok).collect(),
                issued.into_iter().filter_map(Result::err).collect(),
            )
        })
}

fn view(s: &Sealed) -> SecretView {
    SecretView {
        name: s.name.clone(),
        repository: s.repository.clone(),
        organisation: s.organisation.clone(),
        branches: s.branches.clone(),
        jobs: s.jobs.clone(),
        pipelines: s.pipelines.clone(),
        environment: s.environment.clone(),
        expires_at: s.expires_at,
        approval: s.approval,
        from: s.external.clone(),
        updated_at: s.updated_at,
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The same secret: of the same repository or organisation, name and environment.
fn same(
    s: &Sealed,
    repository: &str,
    organisation: Option<&str>,
    name: &str,
    environment: Option<&str>,
) -> bool {
    s.repository == repository
        && s.organisation.as_deref() == organisation
        && s.name == name
        && s.environment.as_deref() == environment
}

/// Refused (403) when `who` does not reach the repository, or every repository of the
/// organisation (`acme/*`), the secret is for.
fn may_hold(
    who: &runix_auth::Identity,
    repository: &str,
    organisation: Option<&str>,
) -> Result<(), crate::Refusal> {
    match organisation {
        None => crate::access::within(who, repository),
        Some(organisation) if runix_auth::covers_organisation(&who.projects, organisation) => {
            Ok(())
        }
        Some(organisation) => Err(refuse(
            StatusCode::FORBIDDEN,
            format!(
                "the token `{}` is limited to the projects {}: a secret of the organisation {organisation} needs {organisation}/*",
                who.name,
                who.projects.join(", ")
            ),
        )),
    }
}

/// How often the temporary secrets whose time is up are removed, the secrets kept in an
/// external system read again, and the leases of the jobs that ended revoked.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(5);
/// When a lease is revoked again, Vault not having answered.
const REVOKE_AGAIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Removes the temporary secrets whose time is up, from the server and its database,
/// now and then (until then they are already given to no job); reads again those kept
/// in an external system; and revokes the leases of the dynamic secrets of the jobs
/// that ended.
pub(crate) fn schedule(server: std::sync::Weak<crate::Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(SWEEP_EVERY).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            sweep(&server).await;
        }
    });
}

/// The temporary secrets whose time is up, removed; the leases of the jobs that ended,
/// revoked; the secrets of Vault, read again.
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
                .delete_secret_of(
                    &s.repository,
                    s.organisation.as_deref(),
                    &s.name,
                    s.environment.as_deref(),
                )
                .await
        {
            tracing::warn!("secret {} of {}: not removed: {e}", s.name, s.repository);
            continue;
        }
        inner.secrets.retain(|kept| {
            !same(
                kept,
                &s.repository,
                s.organisation.as_deref(),
                &s.name,
                s.environment.as_deref(),
            )
        });
        tracing::info!("secret {} of {} expired: removed", s.name, s.repository);
    }
    let ended = crate::ended_leases(&inner);
    drop(inner);
    revoke(server, ended).await;
    reread(server).await;
}

/// The leases of the dynamic secrets of jobs that ended, revoked: what Vault issued for
/// them stops working.
async fn revoke(server: &crate::Server, leases: Vec<String>) {
    let Some(external) = server.external.clone() else {
        return;
    };
    if leases.is_empty() {
        return;
    }
    let done = tokio::task::spawn_blocking(move || {
        let mut done = Vec::new();
        for lease in leases {
            let over = match external.revoke(&lease) {
                Ok(()) => {
                    tracing::info!("lease {lease} of a job that ended: revoked");
                    true
                }
                Err(Unrevoked::Refused(e)) => {
                    // Vault knows it no more, or does not let it be: it ends at its time.
                    tracing::warn!("{e}");
                    true
                }
                Err(Unrevoked::Away(e)) => {
                    tracing::warn!("{e}: asked again in half a minute");
                    false
                }
            };
            done.push((lease, over));
        }
        done
    })
    .await
    .unwrap_or_default();
    let mut inner = server.inner.lock().await;
    let again = std::time::Instant::now() + REVOKE_AGAIN;
    for (lease, over) in &done {
        if *over {
            inner.leases.retain(|l| l.id != *lease);
        } else if let Some(l) = inner.leases.iter_mut().find(|l| l.id == *lease) {
            l.again = Some(again);
        }
    }
    if done.iter().any(|(_, over)| *over) {
        crate::keep_leases(server, &inner).await;
    }
}

/// The secrets kept in an external system, read there again: a value changed there is
/// sealed in place of the old one (and kept, the old one, when it cannot be read).
async fn reread(server: &crate::Server) {
    let (Some(external), Ok(vault)) = (server.external.clone(), &server.vault) else {
        return;
    };
    let kept: Vec<Sealed> = server
        .inner
        .lock()
        .await
        .secrets
        .iter()
        .filter(|s| {
            s.external
                .as_deref()
                .is_some_and(|r| !crate::external::is_dynamic(r))
        })
        .cloned()
        .collect();
    if kept.is_empty() {
        return;
    }
    // Read without holding the server: Vault may be slow.
    let read = tokio::task::spawn_blocking(move || {
        kept.into_iter()
            .map(|s| {
                let value = external.read(s.external.as_deref().unwrap_or_default());
                (s, value)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    for (old, value) in read {
        let value = match value {
            Ok(value) => value,
            Err(e) => {
                tracing::warn!(
                    "secret {} of {}: not read again: {e}",
                    old.name,
                    old.repository
                );
                continue;
            }
        };
        if vault.open_secret(&old).is_ok_and(|v| v.0 == value) {
            continue;
        }
        let sealed = match vault.seal_scoped(old.scope(), &old.name, &value) {
            Ok(sealed) => sealed,
            Err(e) => {
                tracing::warn!("secret {}: {e}", old.name);
                continue;
            }
        };
        let mut inner = server.inner.lock().await;
        // Set or removed meanwhile: what was done meanwhile stands.
        let Some(i) = inner.secrets.iter().position(|s| *s == old) else {
            continue;
        };
        if let Some(db) = &server.db
            && let Err(e) = db.save_secret(&sealed).await
        {
            tracing::warn!("secret {} of {}: not saved: {e}", old.name, old.repository);
            continue;
        }
        inner.secrets[i] = sealed;
        tracing::info!(
            "secret {} of {}: changed in Vault, sealed again",
            old.name,
            old.repository
        );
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
            .filter(|s| may_hold(&who, &s.repository, s.organisation.as_deref()).is_ok())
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
    match (&request.organisation, request.repository.is_empty()) {
        (None, true) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "the repository is needed, or the organisation",
            )
            .into_response();
        }
        (Some(_), false) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "a secret is of a repository or of an organisation, not both",
            )
            .into_response();
        }
        (Some(organisation), true) if !crate::organisations::valid(organisation) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "an organisation is named in letters, digits, `-`, `_` and `.`",
            )
            .into_response();
        }
        _ => {}
    }
    if let Some(bad) = request
        .jobs
        .iter()
        .find(|p| !runix_secrets::valid_job_pattern(p))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!("jobs: `{bad}` is not a pattern of job ids"),
        )
        .into_response();
    }
    if let Some(bad) = request
        .pipelines
        .iter()
        .find(|p| !runix_secrets::valid_job_pattern(p))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!("pipelines: `{bad}` is not a pattern of pipeline names"),
        )
        .into_response();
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
        .and_then(|who| may_hold(&who, &request.repository, request.organisation.as_deref()))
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
    // Kept in an external system: its value is read there.
    let value = match &request.from {
        None => request.value.0,
        Some(_) if !request.value.0.is_empty() => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "a secret has a value, or is read `from` an external system, not both",
            )
            .into_response();
        }
        Some(reference)
            if crate::external::parse(reference).is_none()
                && crate::external::dynamic(reference).is_none() =>
        {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("from: `{reference}` is not vault:PATH#FIELD, nor vault-dynamic:PATH[#FIELD] (the path of the Vault API after /v1/)"),
            )
            .into_response();
        }
        Some(reference) => {
            let Some(external) = server.external.clone() else {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    "no Vault on this server: it is started with VAULT_ADDR and VAULT_TOKEN",
                )
                .into_response();
            };
            let reference = reference.clone();
            let named = name.clone();
            // Dynamic: issued once to see that it can be, taken back at once, and kept
            // without a value.
            let read = move || {
                if crate::external::is_dynamic(&reference) {
                    let (lease, _) = external.issue(&named, &reference)?;
                    if let Some(lease) = lease {
                        external.revoke(&lease).map_err(Unrevoked::why)?;
                    }
                    Ok(String::new())
                } else {
                    external.read(&reference)
                }
            };
            match tokio::task::spawn_blocking(read).await {
                Ok(Ok(value)) => value,
                Ok(Err(e)) => return refuse(StatusCode::BAD_GATEWAY, e).into_response(),
                Err(e) => {
                    return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                        .into_response();
                }
            }
        }
    };
    let scope = runix_secrets::Scope {
        repository: request.repository,
        organisation: request.organisation,
        branches: request.branches,
        jobs: request.jobs,
        pipelines: request.pipelines,
        environment: request.environment,
        expires_at,
        approval: request.approval,
        external: request.from,
    };
    let sealed = match vault.seal_scoped(scope, &name, &value) {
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
        same(
            s,
            &sealed.repository,
            sealed.organisation.as_deref(),
            &sealed.name,
            sealed.environment.as_deref(),
        )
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
    #[serde(default)]
    repository: String,
    /// The secret of this organisation, instead of a repository.
    organisation: Option<String>,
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
        .and_then(|who| may_hold(&who, &which.repository, which.organisation.as_deref()))
    {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    if let Some(db) = &server.db
        && let Err(e) = db
            .delete_secret_of(
                &which.repository,
                which.organisation.as_deref(),
                &name,
                which.environment.as_deref(),
            )
            .await
    {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")).into_response();
    }
    let before = inner.secrets.len();
    inner.secrets.retain(|s| {
        !same(
            s,
            &which.repository,
            which.organisation.as_deref(),
            &name,
            which.environment.as_deref(),
        )
    });
    if inner.secrets.len() < before {
        StatusCode::NO_CONTENT.into_response()
    } else {
        refuse(StatusCode::NOT_FOUND, "no such secret").into_response()
    }
}
