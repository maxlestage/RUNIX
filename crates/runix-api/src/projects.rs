//! Projects made on the server (`runix project create`): by the path of their repository
//! (`acme/app`), the name that tokens, teams and secrets are restricted to. A project is
//! there before its first pipeline, in its organisation; removing it removes none of its
//! pipelines.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_auth::{NewProject, Project};

use crate::access::caller;
use crate::{Shared, refuse};

/// The longest description of a project.
const DESCRIPTION: usize = 500;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The projects made, as they are now.
pub(crate) fn all(server: &Shared) -> Vec<Project> {
    server
        .projects
        .read()
        .map(|p| p.clone())
        .unwrap_or_default()
}

/// `GET /api/v1/projects`: the projects the token reaches, each with its pipelines.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    let mut projects: Vec<Project> = all(&server)
        .into_iter()
        .filter(|p| who.covers(&p.repository))
        .collect();
    let inner = server.inner.lock().await;
    for project in &mut projects {
        project.pipelines = inner
            .pipelines
            .iter()
            .filter(|p| runix_auth::project_of(&p.source.repository) == project.name)
            .count();
    }
    Json(projects).into_response()
}

/// `POST /api/v1/projects`: a project made from its repository; its name is the path of
/// that repository.
pub(crate) async fn create(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(new): Json<NewProject>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    let repository = new.repository.trim().to_owned();
    let name = runix_auth::project_of(&repository);
    if !runix_auth::valid_project(&name) || name.ends_with("/*") {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "`{repository}` is not a repository whose path is `owner/name` (https://github.com/acme/app.git, git@host:acme/app)"
            ),
        )
        .into_response();
    }
    let description = new
        .description
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty());
    if description
        .as_ref()
        .is_some_and(|d| d.chars().count() > DESCRIPTION || d.contains(['\n', '\r']))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!("a description is one line of {DESCRIPTION} characters at most"),
        )
        .into_response();
    }
    if let Err(r) = crate::access::within(&who, &repository) {
        return r.into_response();
    }
    if all(&server).iter().any(|p| p.name == name) {
        return refuse(
            StatusCode::CONFLICT,
            format!("the project {name} exists already"),
        )
        .into_response();
    }
    let project = Project {
        name: name.clone(),
        repository,
        description,
        created_at: now(),
        created_by: who.name.clone(),
        pipelines: 0,
    };
    if let Some(db) = &server.db
        && let Err(e) = db.save_project(&project).await
    {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    if let Ok(mut projects) = server.projects.write() {
        projects.push(project.clone());
        projects.sort_by(|a, b| a.name.cmp(&b.name));
    }
    let pipelines = server
        .inner
        .lock()
        .await
        .pipelines
        .iter()
        .filter(|p| runix_auth::project_of(&p.source.repository) == name)
        .count();
    let mut response = (
        StatusCode::CREATED,
        Json(Project {
            pipelines,
            ..project
        }),
    )
        .into_response();
    response
        .extensions_mut()
        .insert(crate::guard::Object(format!("project {name}")));
    response
}

/// `DELETE /api/v1/projects/{owner}/{name}`: the project removed; its pipelines stay.
pub(crate) async fn remove(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    let name = name.trim_matches('/').to_ascii_lowercase();
    let Some(project) = all(&server).into_iter().find(|p| p.name == name) else {
        return refuse(StatusCode::NOT_FOUND, format!("no project {name}")).into_response();
    };
    if let Err(r) = crate::access::within(&who, &project.repository) {
        return r.into_response();
    }
    if let Some(db) = &server.db
        && let Err(e) = db.delete_project(&name).await
    {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    if let Ok(mut projects) = server.projects.write() {
        projects.retain(|p| p.name != name);
    }
    Json(project).into_response()
}
