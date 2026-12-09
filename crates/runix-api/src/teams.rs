//! Teams: a role and the projects it holds for, which the tokens of their members take,
//! whatever they become. A token (or an invitation) made with `team` has no role nor
//! projects of its own; changing the team changes all its members at once, and removing
//! it leaves their tokens refused.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_auth::{SetTeam, Team};

use crate::access::caller;
use crate::{Shared, refuse};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The names of the tokens of a team that still work.
fn members(server: &Shared, team: &str) -> Vec<String> {
    let now = now();
    server
        .named
        .read()
        .map(|named| {
            named
                .iter()
                .filter(|t| t.info.team.as_deref() == Some(team) && t.info.active(now))
                .map(|t| t.info.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Their web sessions end: they would keep the role the team had.
async fn sign_out(server: &Shared, members: &[String]) {
    let mut inner = server.inner.lock().await;
    for name in members {
        crate::ui::end_sessions(&mut inner, name);
    }
}

/// `GET /api/v1/teams`: the teams, with their members.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = caller(&server, &headers) {
        return r.into_response();
    }
    let teams: Vec<Team> = server.teams.read().map(|t| t.clone()).unwrap_or_default();
    let teams: Vec<Team> = teams
        .into_iter()
        .map(|mut team| {
            team.members = members(&server, &team.name);
            team
        })
        .collect();
    Json(teams).into_response()
}

/// `PUT /api/v1/teams/{name}`: a team made, or changed: its members take its new role and
/// projects at once.
pub(crate) async fn set(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(set): Json<SetTeam>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    if !runix_auth::valid_name(&name) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "a team name is in lowercase letters, digits, `-`, `_` and `.` (64 at most)",
        )
        .into_response();
    }
    if let Some(bad) = set.projects.iter().find(|p| !runix_auth::valid_project(p)) {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "`{bad}` is not a project: the path of its repositories, `owner/name`, or `owner/*` for all those of an owner"
            ),
        )
        .into_response();
    }
    let before = server
        .teams
        .read()
        .ok()
        .and_then(|teams| teams.iter().find(|t| t.name == name).cloned());
    // It gives its role to its members: who changes it must be able to give the role it
    // had, and the one it gets.
    for role in before.iter().map(|t| t.role).chain([set.role]) {
        if !who.role.may_grant(role) {
            return refuse(
                StatusCode::FORBIDDEN,
                format!(
                    "the token `{}` ({}) may not give the role {role}",
                    who.name, who.role
                ),
            )
            .into_response();
        }
    }
    let team = Team {
        name: name.clone(),
        role: set.role,
        projects: set.projects,
        created_at: before.as_ref().map_or_else(now, |t| t.created_at),
        created_by: before
            .as_ref()
            .map_or_else(|| who.name.clone(), |t| t.created_by.clone()),
        members: Vec::new(),
    };
    if let Some(db) = &server.db
        && let Err(e) = db.save_team(&team).await
    {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    if let Ok(mut teams) = server.teams.write() {
        match teams.iter_mut().find(|t| t.name == name) {
            Some(t) => *t = team.clone(),
            None => teams.push(team.clone()),
        }
        teams.sort_by(|a, b| a.name.cmp(&b.name));
    }
    let members = members(&server, &name);
    if before.is_some() {
        sign_out(&server, &members).await;
    }
    let code = if before.is_some() {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    (code, Json(Team { members, ..team })).into_response()
}

/// `DELETE /api/v1/teams/{name}`: removed; the tokens of its members are refused from now on.
pub(crate) async fn remove(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    let Some(team) = server
        .teams
        .read()
        .ok()
        .and_then(|teams| teams.iter().find(|t| t.name == name).cloned())
    else {
        return refuse(StatusCode::NOT_FOUND, format!("no team named {name}")).into_response();
    };
    if !who.role.may_grant(team.role) {
        return refuse(
            StatusCode::FORBIDDEN,
            format!(
                "the token `{}` ({}) may not remove a team of the role {}",
                who.name, who.role, team.role
            ),
        )
        .into_response();
    }
    if let Some(db) = &server.db
        && let Err(e) = db.delete_team(&name).await
    {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    let members = members(&server, &name);
    if let Ok(mut teams) = server.teams.write() {
        teams.retain(|t| t.name != name);
    }
    sign_out(&server, &members).await;
    Json(Team { members, ..team }).into_response()
}

/// Whether `name` can be an organisation: the owner of projects, as their paths begin.
pub(crate) fn valid_organisation(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// `GET /api/v1/organisations/{name}/members`: who reaches its projects, with the role it
/// holds there and how: the tokens the server started with, and every named token that
/// works whose projects (its own, or its team's now) include some of the organisation's
/// or are every project. Never their values.
pub(crate) async fn organisation_members(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = caller(&server, &headers) {
        return r.into_response();
    }
    if !valid_organisation(&name) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "an organisation is a name of letters, digits, `-`, `_` and `.`",
        )
        .into_response();
    }
    let now = now();
    let mut members = vec![runix_auth::Member {
        name: runix_auth::SERVER.to_owned(),
        role: runix_auth::Role::Owner,
        team: None,
        projects: Vec::new(),
        expires_at: None,
    }];
    let named: Vec<runix_auth::TokenInfo> = server
        .named
        .read()
        .map(|n| n.iter().map(|t| t.info.clone()).collect())
        .unwrap_or_default();
    let mut found: Vec<runix_auth::Member> = named
        .into_iter()
        .filter(|info| info.active(now))
        .filter_map(|info| {
            // A member of a team that is gone holds nothing.
            let (role, projects) = server.held(&info)?;
            let projects = runix_auth::within_organisation(&projects, &name)?;
            Some(runix_auth::Member {
                name: info.name,
                role,
                team: info.team,
                projects,
                expires_at: info.expires_at,
            })
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    members.extend(found);
    Json(members).into_response()
}
