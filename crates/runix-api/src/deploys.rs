//! Deployments: a release deployed to an environment through a real pipeline cut by
//! the strategy of the environment, run by the agents. Approvals, locks, a journal, a
//! way back (by hand, or by itself when a deployment fails), and what changes from the
//! version before.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_deploy::{
    DeployRequest, Deployment, DeploymentState, DeploymentView, Environment, EnvironmentView, Kind,
};
use runix_executor::{Outcome, Status};
use runix_runner::protocol::{JobState, Release, ReleaseState, Source};
use runix_workflow::Context;

use crate::{Inner, Refusal, Shared, refuse, view};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Starts a deployment: its pipeline, at the commit of its release.
fn start(inner: &mut Inner, index: usize) -> Result<(), String> {
    let d = inner.deployments[index].clone();
    let env = inner
        .environments
        .iter()
        .find(|e| e.name == d.environment)
        .cloned()
        .ok_or("the environment is gone")?;
    let release = inner
        .releases
        .iter()
        .find(|r| r.version == d.version)
        .cloned()
        .ok_or("the release is gone")?;
    let text = runix_deploy::workflow(&env, &d.version, d.kind);
    let workflow = runix_workflow::parse(&text).map_err(|e| e.to_string())?;
    let source = Source {
        repository: release.provenance.repository.clone(),
        revision: release.provenance.commit.clone(),
    };
    let context = Context {
        branch: None,
        tag: Some(d.version.clone()),
        event: Some("deploy".into()),
    };
    let (pipeline, _) = inner.add_pipeline(&workflow, source, &context, Vec::new());
    let d = &mut inner.deployments[index];
    d.pipeline = Some(pipeline);
    d.state = DeploymentState::Running;
    if env.strategy == runix_deploy::Strategy::BlueGreen {
        d.slot = Some(env.idle_slot().to_owned());
    }
    inner.deploys_changed = true;
    Ok(())
}

/// A new deployment in the journal; its index.
fn record(
    inner: &mut Inner,
    env: &Environment,
    version: &str,
    kind: Kind,
    rolls_back: Option<u64>,
) -> usize {
    let id = inner.deployments.last().map_or(1, |d| d.id + 1);
    inner.deployments.push(Deployment {
        id,
        environment: env.name.clone(),
        version: version.to_owned(),
        from: env.active.clone(),
        kind,
        strategy: env.strategy,
        state: DeploymentState::WaitingApproval,
        pipeline: None,
        rolls_back,
        slot: None,
        created_at: now(),
        finished_at: None,
        reason: None,
    });
    inner.deploys_changed = true;
    inner.deployments.len() - 1
}

/// Starts it, or says why it could not.
fn start_or_fail(inner: &mut Inner, index: usize) {
    if let Err(reason) = start(inner, index) {
        let d = &mut inner.deployments[index];
        d.state = DeploymentState::Failed;
        d.reason = Some(reason);
        d.finished_at = Some(now());
    }
}

/// The deployments whose pipeline ended: the environment moves to the new version,
/// or the deployment fails, and rolls back by itself when the environment says so.
pub(crate) fn progress(inner: &mut Inner) {
    let mut rollbacks = Vec::new();
    for index in 0..inner.deployments.len() {
        let d = &inner.deployments[index];
        if d.state != DeploymentState::Running {
            continue;
        }
        let Some(p) = d
            .pipeline
            .and_then(|id| inner.pipelines.iter().find(|p| p.id == id))
        else {
            continue;
        };
        let v = view(p);
        let Some(outcome) = v.outcome else { continue };
        let failure = p
            .jobs
            .iter()
            .zip(&p.plan.jobs)
            .find_map(|(job, planned)| match &job.state {
                JobState::Done(Status::Failed { step, code }) => Some(format!(
                    "{} failed at step {step}{}",
                    planned.id,
                    code.map(|c| format!(" (exit code {c})"))
                        .unwrap_or_default()
                )),
                JobState::Done(Status::TimedOut { .. }) => {
                    Some(format!("{} ran out of time", planned.id))
                }
                JobState::Done(Status::Unavailable(why)) => Some(format!("{}: {why}", planned.id)),
                _ => None,
            });
        let (version, env_name, kind, id, slot) = (
            d.version.clone(),
            d.environment.clone(),
            d.kind,
            d.id,
            d.slot.clone(),
        );
        let d = &mut inner.deployments[index];
        d.finished_at = Some(now());
        inner.deploys_changed = true;
        let env_index = inner.environments.iter().position(|e| e.name == env_name);
        if outcome == Outcome::Passed {
            d.state = DeploymentState::Succeeded;
            if let Some(e) = env_index {
                let env = &mut inner.environments[e];
                env.active = Some(version);
                if slot.is_some() {
                    env.slot = slot;
                }
            }
        } else {
            d.state = DeploymentState::Failed;
            d.reason = Some(failure.unwrap_or_else(|| format!("its pipeline ended {outcome:?}")));
            if let Some(e) = env_index
                && kind == Kind::Deploy
                && inner.environments[e].auto_rollback
                && let Some(previous) = inner.deployments[index].from.clone()
            {
                rollbacks.push((e, previous, id));
            }
        }
    }
    for (e, previous, id) in rollbacks {
        let env = inner.environments[e].clone();
        let index = record(inner, &env, &previous, Kind::Rollback, Some(id));
        start_or_fail(inner, index);
    }
}

/// What changes between two releases: their files, by SHA-256.
fn changes(from: Option<&Release>, to: Option<&Release>) -> Vec<String> {
    let files = |r: Option<&Release>| -> BTreeMap<String, String> {
        r.map(|r| {
            r.assets
                .iter()
                .map(|a| (format!("{}/{}", a.artifact, a.path), a.sha256.clone()))
                .collect()
        })
        .unwrap_or_default()
    };
    let (a, b) = (files(from), files(to));
    let mut out = Vec::new();
    for (path, sha) in &b {
        match a.get(path) {
            Some(old) if old != sha => {
                out.push(format!("{path}: sha256 {} → {}", &old[..12], &sha[..12]))
            }
            None => out.push(format!("{path}: new")),
            _ => {}
        }
    }
    for path in a.keys().filter(|p| !b.contains_key(*p)) {
        out.push(format!("{path}: removed"));
    }
    out
}

fn env_view(inner: &Inner, env: &Environment) -> EnvironmentView {
    EnvironmentView {
        environment: env.clone(),
        journal: inner
            .deployments
            .iter()
            .rev()
            .filter(|d| d.environment == env.name)
            .cloned()
            .collect(),
    }
}

pub(crate) fn deployment_view(inner: &Inner, d: &Deployment) -> DeploymentView {
    let release = |v: &Option<String>| {
        v.as_ref()
            .and_then(|v| inner.releases.iter().find(|r| &r.version == v))
    };
    DeploymentView {
        deployment: d.clone(),
        changes: changes(release(&d.from), release(&Some(d.version.clone()))),
    }
}

/// `GET /api/v1/environments`.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    Json(server.inner.lock().await.environments.clone()).into_response()
}

/// `PUT /api/v1/environments/{name}`: creates it, or changes how it deploys (its
/// active version and colour stay).
pub(crate) async fn set(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(mut env): Json<Environment>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    env.name = name;
    let problems = env.problems();
    if !problems.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, problems.join("\n")).into_response();
    }
    let mut inner = server.inner.lock().await;
    let code = match inner.environments.iter_mut().find(|e| e.name == env.name) {
        Some(existing) => {
            env.active = existing.active.clone();
            env.slot = existing.slot.clone();
            *existing = env.clone();
            StatusCode::OK
        }
        None => {
            env.active = None;
            env.slot = None;
            inner.environments.push(env.clone());
            StatusCode::CREATED
        }
    };
    inner.deploys_changed = true;
    server.persist(&mut inner).await;
    (code, Json(env)).into_response()
}

/// `GET /api/v1/environments/{name}`: with its journal.
pub(crate) async fn get(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let inner = server.inner.lock().await;
    match inner.environments.iter().find(|e| e.name == name) {
        Some(env) => Json(env_view(&inner, env)).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no such environment").into_response(),
    }
}

/// Asks for a deployment of `version` to `name`: refused, waiting for an approval, or
/// started.
pub(crate) fn deploy(inner: &mut Inner, name: &str, version: &str) -> Result<Deployment, Refusal> {
    let env = inner
        .environments
        .iter()
        .find(|e| e.name == name)
        .cloned()
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such environment"))?;
    if env.locked {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("{name} is locked: no deployment"),
        ));
    }
    let release = inner
        .releases
        .iter()
        .find(|r| r.version == version)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, format!("no release {version}")))?;
    if release.simulated {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("release {version} is simulated: it is never deployed"),
        ));
    }
    if env.published_only && release.state != ReleaseState::Published {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("{name} only takes published releases, and {version} is not"),
        ));
    }
    if inner
        .deployments
        .iter()
        .any(|d| d.environment == name && matches!(d.state, DeploymentState::Running))
    {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("a deployment to {name} is already running"),
        ));
    }
    let index = record(inner, &env, version, Kind::Deploy, None);
    if !env.approval {
        start_or_fail(inner, index);
    }
    Ok(inner.deployments[index].clone())
}

/// `POST /api/v1/environments/{name}/deploy`.
pub(crate) async fn deploy_route(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(request): Json<DeployRequest>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let mut inner = server.inner.lock().await;
    let result = deploy(&mut inner, &name, &request.version);
    server.persist(&mut inner).await;
    match result {
        Ok(d) => (StatusCode::CREATED, Json(deployment_view(&inner, &d))).into_response(),
        Err(r) => r.into_response(),
    }
}

/// Back to the version before the active one: the latest that succeeded there.
pub(crate) fn rollback(inner: &mut Inner, name: &str) -> Result<Deployment, Refusal> {
    let env = inner
        .environments
        .iter()
        .find(|e| e.name == name)
        .cloned()
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such environment"))?;
    let previous = inner
        .deployments
        .iter()
        .rev()
        .filter(|d| d.environment == name && d.state == DeploymentState::Succeeded)
        .map(|d| d.version.clone())
        .find(|v| Some(v) != env.active.as_ref())
        .ok_or_else(|| refuse(StatusCode::CONFLICT, format!("no version before on {name}")))?;
    let index = record(inner, &env, &previous, Kind::Rollback, None);
    start_or_fail(inner, index);
    Ok(inner.deployments[index].clone())
}

/// `POST /api/v1/environments/{name}/{action}`: rollback, lock, unlock.
pub(crate) async fn action(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, action)): Path<(String, String)>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let mut inner = server.inner.lock().await;
    let result = match action.as_str() {
        "rollback" => {
            rollback(&mut inner, &name).map(|d| Json(deployment_view(&inner, &d)).into_response())
        }
        "lock" | "unlock" => match inner.environments.iter_mut().find(|e| e.name == name) {
            Some(env) => {
                env.locked = action == "lock";
                let env = env.clone();
                inner.deploys_changed = true;
                Ok(Json(env).into_response())
            }
            None => Err(refuse(StatusCode::NOT_FOUND, "no such environment")),
        },
        _ => Err(refuse(StatusCode::NOT_FOUND, "no such action")),
    };
    server.persist(&mut inner).await;
    result.unwrap_or_else(|r| r.into_response())
}

/// Approves or cancels a deployment that waits for an approval.
pub(crate) fn decide(inner: &mut Inner, id: u64, approve: bool) -> Result<Deployment, Refusal> {
    let index = inner
        .deployments
        .iter()
        .position(|d| d.id == id)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such deployment"))?;
    if inner.deployments[index].state != DeploymentState::WaitingApproval {
        return Err(refuse(
            StatusCode::CONFLICT,
            "this deployment does not wait for an approval",
        ));
    }
    if approve {
        let env = inner.deployments[index].environment.clone();
        if inner.environments.iter().any(|e| e.name == env && e.locked) {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("{env} is locked: no deployment"),
            ));
        }
        start_or_fail(inner, index);
    } else {
        let d = &mut inner.deployments[index];
        d.state = DeploymentState::Cancelled;
        d.reason = Some("cancelled before it started".into());
        d.finished_at = Some(now());
        inner.deploys_changed = true;
    }
    Ok(inner.deployments[index].clone())
}

/// `GET /api/v1/deployments/{id}`.
pub(crate) async fn deployment(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let inner = server.inner.lock().await;
    match inner.deployments.iter().find(|d| d.id == id) {
        Some(d) => Json(deployment_view(&inner, d)).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no such deployment").into_response(),
    }
}

/// `POST /api/v1/deployments/{id}/{approve|cancel}`.
pub(crate) async fn deployment_action(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, action)): Path<(u64, String)>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let approve = match action.as_str() {
        "approve" => true,
        "cancel" => false,
        _ => return refuse(StatusCode::NOT_FOUND, "no such action").into_response(),
    };
    let mut inner = server.inner.lock().await;
    let result = decide(&mut inner, id, approve);
    server.persist(&mut inner).await;
    match result {
        Ok(d) => Json(deployment_view(&inner, &d)).into_response(),
        Err(r) => r.into_response(),
    }
}
