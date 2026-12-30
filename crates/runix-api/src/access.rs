//! Who may do what: every request made with a token (or from a session of the web
//! interface) needs the permission its route asks for, and the role of the token must
//! give it; otherwise it is refused (403), and the audit trail keeps the refusal.
//!
//! The tokens the server started with are owner tokens. Owners and admins make named
//! tokens (`POST /api/v1/tokens`), each with a role and, if wanted, an expiry, list them
//! and revoke them; the server keeps only their SHA-256.

use axum::Json;
use axum::extract::{FromRequestParts, MatchedPath, Path, RawPathParams, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_auth::{Created, Identity, NewToken, Permission, Role, Team, TokenInfo, WhoAmI};
use runix_runner::protocol;

use crate::{Shared, refuse};

/// A named token, as the server keeps it.
pub(crate) struct Named {
    pub(crate) info: TokenInfo,
    pub(crate) hash: [u8; 32],
}

/// The named tokens, as the database keeps them.
pub(crate) fn loaded(rows: Vec<(TokenInfo, Vec<u8>)>) -> Vec<Named> {
    rows.into_iter()
        .filter_map(|(info, stored)| {
            let hash = stored.as_slice().try_into().ok()?;
            Some(Named { info, hash })
        })
        .collect()
}

/// The role of a named token and the projects it holds for: those of its team, whatever
/// they are now; none when its team no longer exists.
pub(crate) fn held(teams: &[Team], info: &TokenInfo) -> Option<(Role, Vec<String>)> {
    match &info.team {
        None => Some((info.role, info.projects.clone())),
        Some(name) => teams
            .iter()
            .find(|t| t.name == *name)
            .map(|t| (t.role, t.projects.clone())),
    }
}

/// Who holds the named token of that SHA-256, when it is neither revoked nor expired.
pub(crate) fn holder(named: &[Named], teams: &[Team], given: &[u8; 32]) -> Option<Identity> {
    // Every token is compared, so the time taken says nothing of which matched.
    let mut found = None;
    for t in named {
        if crate::same(&t.hash, given) {
            found = Some(&t.info);
        }
    }
    let info = found.filter(|info| info.active(now()))?;
    let (role, projects) = held(teams, info)?;
    Some(Identity {
        name: info.name.clone(),
        role,
        projects,
        team: info.team.clone(),
    })
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The routes that manage the runners: setting, pausing, resuming or revoking an agent,
/// reading its log; the groups of them.
fn manages(route: &str) -> bool {
    matches!(
        route,
        "/api/v1/agents/{agent}"
            | "/api/v1/agents/{agent}/pause"
            | "/api/v1/agents/{agent}/quarantine"
            | "/api/v1/agents/{agent}/resume"
            | "/api/v1/agents/{agent}/log"
            | "/agents/{agent}"
            | "/agents/{agent}/pause"
            | "/agents/{agent}/quarantine"
            | "/agents/{agent}/resume"
            | protocol::RUNNER_GROUPS
            | "/api/v1/runner-groups/{name}"
            | "/api/v1/runner-groups/{name}/pause"
            | "/api/v1/runner-groups/{name}/resume"
    )
}

/// The permission a route asks for; none for those that are not a person's (the agents
/// about their jobs, the webhooks of the forge) or that anyone may reach.
pub(crate) fn required(method: &Method, route: &str) -> Option<Permission> {
    use Permission::*;
    if manages(route) {
        return Some(Permission::Runners);
    }
    // The agents about their jobs use the secret of their registration; registering
    // (a token in the body) is checked where it is handled.
    if route.starts_with("/api/v1/agents/") {
        return None;
    }
    if matches!(
        route,
        "" | "/health"
            | "/login"
            // Who signs in there is checked where it is handled.
            | "/login/oidc"
            | "/login/oidc/callback"
            | "/login/github"
            | "/login/github/callback"
            | "/logout"
            | "/ui.css"
            // The interface as an application: its name, its icons and its scripts.
            | "/device.js"
            | "/worker.js"
            | "/manifest.webmanifest"
            | "/icons/{name}"
            | "/api/v1/hooks/git"
            // Its code is its credential: checked where it is taken.
            | protocol::ACCEPT
            // Its token may be in its address: checked where it is served.
            | "/badge.svg"
            // The `runix` command itself, for a machine that has no token yet.
            | "/install"
            | "/install.ps1"
            | "/install/{program}"
            // A public key: for whoever checks what the server built.
            | protocol::SIGNING_KEY_PEM
            // What the server can do, never what it holds.
            | protocol::OPENAPI
    ) {
        return None;
    }
    if method == Method::GET || method == Method::HEAD {
        return Some(match route {
            protocol::AUDIT => Audit,
            protocol::TOKENS | protocol::INVITATIONS | protocol::TEAMS => Admin,
            // Who reaches an organisation: the names of the tokens, as their list.
            "/api/v1/organisations/{name}/members" => Admin,
            // The log of the server: its own events, for those who run it.
            "/api/v1/system/log" | "/system" => Admin,
            // Every file of every project, checked: for those who run the server.
            protocol::ARTIFACTS_CHECK => Admin,
            _ => Read,
        });
    }
    Some(match route {
        // A simulation changes nothing.
        protocol::SIMULATE => Read,
        // Of what one may see, told on one's own phone.
        "/notifications/devices" | "/notifications/devices/forget" => Read,
        // They change nothing either, but they send something to the model of the server,
        // and have it work: more than reading.
        "/api/v1/pipelines/{pipeline}/jobs/{job}/explain"
        | "/api/v1/pipelines/{pipeline}/summary"
        | "/api/v1/releases/{version}/summary"
        | "/pipelines/{pipeline}/jobs/{job}/explain"
        | "/pipelines/{pipeline}/summary"
        | "/releases/{version}/summary"
        | "/write"
        | protocol::WRITE => Run,
        protocol::PIPELINES
        | protocol::START
        | "/start"
        | "/api/v1/pipelines/{pipeline}/replay"
        | "/api/v1/pipelines/{pipeline}/cancel"
        | "/api/v1/pipelines/{pipeline}/pause"
        | "/api/v1/pipelines/{pipeline}/resume"
        | "/api/v1/pipelines/{pipeline}/jobs/{job}/cancel"
        | "/api/v1/pipelines/{pipeline}/jobs/{job}/retry"
        | "/pipelines/{pipeline}/jobs/{job}/retry"
        | "/pipelines/{pipeline}/replay"
        | "/pipelines/{pipeline}/cancel"
        | "/pipelines/{pipeline}/pause"
        | "/pipelines/{pipeline}/resume"
        | "/pipelines/{pipeline}/jobs/{job}/cancel" => Run,
        "/api/v1/deployments/{id}/{action}"
        | "/deployments/{id}/{action}"
        | "/api/v1/pipelines/{pipeline}/approve"
        | "/pipelines/{pipeline}/approve"
        | "/api/v1/pipelines/{pipeline}/jobs/{job}/approve"
        | "/pipelines/{pipeline}/jobs/{job}/approve" => Approve,
        "/api/v1/pipelines/{pipeline}/jobs/{job}/debug"
        | "/api/v1/pipelines/{pipeline}/jobs/{job}/input" => Debug,
        "/api/v1/environments/{name}"
        | "/api/v1/environments/{name}/deploy"
        | "/api/v1/environments/{name}/{action}"
        | "/environments/{name}/deploy"
        | "/environments/{name}/{action}"
        | "/api/v1/incidents/{id}/{action}"
        | "/incidents/{id}/{action}"
        // Someone is on it, as for an incident.
        | "/api/v1/alerts/{id}/acknowledge"
        | "/alerts/{id}/acknowledge" => Deploy,
        protocol::RELEASES
        | "/api/v1/releases/{version}/publish"
        | "/api/v1/releases/{version}/unpublish"
        | "/releases/{version}/{action}" => Release,
        "/api/v1/secrets/{name}" => Secrets,
        protocol::POLICIES | "/api/v1/signing-keys/{key}" => Policies,
        // Forgetting the folders kept costs only the time to make them again.
        protocol::CACHES => Run,
        // Publishing a crate (or yanking one) is releasing it.
        "/registry/cargo/api/v1/crates/new"
        | "/registry/cargo/api/v1/crates/{name}/{version}/yank"
        | "/registry/cargo/api/v1/crates/{name}/{version}/unyank"
        // Publishing an npm package, changing its dist-tags.
        | "/registry/npm/{*rest}"
        // Uploading a Python distribution, putting a file of a generic package.
        | "/registry/pypi/legacy/"
        // Pushing a gem.
        | "/registry/rubygems/api/v1/gems"
        // Pushing a NuGet package, hiding one or showing it again.
        | "/registry/nuget/package/"
        | "/registry/nuget/package/{id}/{version}"
        | "/registry/generic/{*rest}"
        // Deploying to the Maven repository.
        | "/registry/maven/{*path}"
        // Attaching a file to the draft of a release.
        | "/registry/releases/{version}/{*file}"
        // Pushing an image (or deleting one).
        | "/v2/"
        | "/v2/{*rest}" => Release,
        // The tokens, the faults of the lab, the collection of artifacts, and whatever
        // else changes something.
        _ => Admin,
    })
}

/// The routes a session of the web interface opens: its pages, and the files of the
/// releases. The API, the metrics and the other registries take a token alone.
pub(crate) fn by_session(route: &str) -> bool {
    let token_only = ["/api/", "/v2/", "/registry/"]
        .iter()
        .any(|p| route.starts_with(p))
        || route == protocol::METRICS;
    !token_only || route.starts_with("/registry/releases/")
}

/// Who sends a request: whoever opened its session, on the routes one opens; or its
/// token. The session first: the pages know nobody else, and the `Authorization` header
/// a browser sends there may be meant for a proxy in front of the server.
pub(crate) async fn who(server: &Shared, headers: &HeaderMap, route: &str) -> Option<Identity> {
    if by_session(route)
        && let Some(who) = crate::ui::session(server, &mut *server.inner.lock().await, headers)
    {
        return Some(who);
    }
    crate::bearer(headers).and_then(|t| server.identity(&t))
}

/// Who holds a token, asked again as long as what was opened with it lasts (a stream of
/// events, a log followed).
pub(crate) struct Holder {
    token: String,
    who: Identity,
    asked: std::time::Instant,
}

impl Holder {
    /// How long an answer holds.
    const ASKED_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

    /// Whoever sent the request, when its token is valid.
    pub(crate) fn of(server: &Shared, headers: &HeaderMap) -> Result<Holder, crate::Refusal> {
        let who = caller(server, headers)?;
        Ok(Holder {
            token: crate::bearer(headers).unwrap_or_default().into_owned(),
            who,
            asked: std::time::Instant::now(),
        })
    }

    /// Who it is now, with the role and projects its team has now; none once the token
    /// is revoked or expired, or this node no longer leads.
    pub(crate) fn now(&mut self, server: &crate::Server) -> Option<&Identity> {
        // Another node leads: asked again, it is that one that answers.
        if server.retired() {
            return None;
        }
        if self.asked.elapsed() >= Self::ASKED_EVERY {
            self.who = server.identity(&self.token)?;
            self.asked = std::time::Instant::now();
        }
        Some(&self.who)
    }
}

/// Every request: refused when its token (or its session) may not do what its route
/// asks, and refused here too when it has no credentials the server knows: what needs a
/// permission needs someone, whatever its handler checks. On the API (and `/metrics`)
/// that is a 401; in the web interface, the way to sign in. Only a registry answers
/// such a request itself, as its clients expect to be asked for their credentials.
pub(crate) async fn check(State(server): State<Shared>, request: Request, next: Next) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let Some(need) = required(request.method(), &route) else {
        return next.run(request).await;
    };
    let who = who(&server, request.headers(), &route).await;
    let registry = route.starts_with("/v2/") || route.starts_with("/registry/");
    if who.is_none() && !registry {
        return if route.starts_with("/api/") || route == protocol::METRICS {
            refuse(StatusCode::UNAUTHORIZED, "a token of the server is needed").into_response()
        } else {
            crate::ui::sign_in_for(&request)
        };
    }
    match who {
        Some(who) if !who.role.can(need) => {
            let why = format!(
                "the token `{}` ({}) may not {}: it needs the `{need}` permission",
                who.name,
                who.role,
                describe(need)
            );
            // Each registry answers as its clients read it.
            if route.starts_with("/v2/") {
                crate::oci::error(StatusCode::FORBIDDEN, "DENIED", why)
            } else if route.starts_with("/registry/npm/") {
                crate::npm::error(StatusCode::FORBIDDEN, why)
            } else if route.starts_with("/registry/maven/") {
                crate::maven::error(StatusCode::FORBIDDEN, why)
            } else if route.starts_with("/registry/generic/") {
                crate::generic::error(StatusCode::FORBIDDEN, why)
            } else if route.starts_with("/registry/rubygems/") {
                crate::rubygems::error(StatusCode::FORBIDDEN, why)
            } else if route.starts_with("/registry/nuget/") {
                crate::nuget::error(StatusCode::FORBIDDEN, why)
            } else if route.starts_with("/registry/pypi/") {
                crate::pypi::error(StatusCode::FORBIDDEN, why)
            } else if route.starts_with("/registry/cargo/") {
                crate::registry::error(StatusCode::FORBIDDEN, why)
            } else {
                forbidden(&route, why)
            }
        }
        Some(who) if !who.projects.is_empty() => {
            let (mut parts, body) = request.into_parts();
            let pipeline = match RawPathParams::from_request_parts(&mut parts, &server).await {
                Ok(params) => params
                    .iter()
                    .find(|(k, _)| *k == "pipeline")
                    .and_then(|(_, v)| v.parse::<u64>().ok()),
                Err(_) => None,
            };
            if let Some(why) = beyond(&server, &who, parts.method.clone(), &route, pipeline).await {
                return forbidden(&route, why);
            }
            next.run(Request::from_parts(parts, body)).await
        }
        _ => next.run(request).await,
    }
}

/// A text for a program, a page for a person.
fn forbidden(route: &str, why: String) -> Response {
    let refusal = refuse(StatusCode::FORBIDDEN, why);
    let program = ["/api/", "/v2/", "/registry/"];
    if route == protocol::METRICS || program.iter().any(|p| route.starts_with(p)) {
        refusal.into_response()
    } else {
        crate::ui::refused(refusal, "/")
    }
}

/// Why a token limited to some projects may not make this request, if it may not: it
/// reaches the pipelines of its projects (their jobs, logs, artifacts…), the list of
/// pipelines and their analytics (theirs only), a new pipeline of one of them, their secrets as its role
/// allows, their projects as its role allows, and who it is; nothing that belongs to every project (agents, environments,
/// releases, registries, tokens…).
async fn beyond(
    server: &Shared,
    who: &Identity,
    method: Method,
    route: &str,
    pipeline: Option<u64>,
) -> Option<String> {
    let limited = format!(
        "the token `{}` is limited to the projects {}",
        who.name,
        who.projects.join(", ")
    );
    if route.contains("{pipeline}") {
        let id = pipeline?;
        let repository = server
            .inner
            .lock()
            .await
            .pipeline(id)
            .map(|p| p.source.repository.clone())?;
        return (!who.covers(&repository)).then(|| {
            format!(
                "{limited}: pipeline {id} is of {}",
                runix_auth::project_of(&repository)
            )
        });
    }
    // The lists, a new pipeline, the secrets of a repository and the machines are checked
    // where they are handled.
    let reached = match route {
        // The machines and the groups reserved to its projects, for who manages runners.
        _ if manages(route) => true,
        protocol::AGENTS => who.role.can(Permission::Runners),
        protocol::PIPELINES
        | protocol::START
        | "/start"
        | protocol::SECRETS
        | protocol::PROJECTS
        | protocol::CACHES => true,
        "/api/v1/secrets/{name}" | "/api/v1/projects/{*name}" => true,
        // A workflow written from their own words.
        protocol::WRITE | "/write" => true,
        // Told of their pipelines only.
        "/notifications/devices" | "/notifications/devices/forget" => true,
        // The analytics count the pipelines of its projects only.
        // The events of the pipelines of its projects only; their artifacts too.
        protocol::WHOAMI
        | protocol::EVENTS
        | protocol::ARTIFACTS
        | protocol::LATEST_ARTIFACT
        | protocol::LATEST_ARTIFACT_FILE
        | protocol::SCHEDULES
        // The organisations it reaches whole only.
        | protocol::ORGANISATIONS
        | "/"
        | "/analytics"
        // The advice on their pipelines only.
        | protocol::ADVICE
        | "/advice"
        | "/organisations"
        | "/organisations/{name}"
        | "/notifications"
        | protocol::NOTIFICATIONS => method == Method::GET || method == Method::HEAD,
        _ => false,
    };
    (!reached).then(|| format!("{limited}: it reaches only their pipelines"))
}

fn describe(p: Permission) -> &'static str {
    match p {
        Permission::Read => "read this",
        Permission::Run => "run or stop pipelines",
        Permission::Approve => "approve",
        Permission::Deploy => "deploy",
        Permission::Release => "change releases, crates or images",
        Permission::Secrets => "change secrets",
        Permission::Runners => "register or manage agents",
        Permission::Audit => "read the audit trail",
        Permission::Admin => "do this",
        Permission::Debug => "debug jobs",
        Permission::Policies => "change the security policies",
    }
}

/// Refused (403) when `who` is limited to projects and `repository` is not one of them.
pub(crate) fn within(who: &Identity, repository: &str) -> Result<(), crate::Refusal> {
    if who.covers(repository) {
        return Ok(());
    }
    Err(refuse(
        StatusCode::FORBIDDEN,
        format!(
            "the token `{}` is limited to the projects {}: {} is not one of them",
            who.name,
            who.projects.join(", "),
            runix_auth::project_of(repository)
        ),
    ))
}

/// The identity of the request, when its token is valid.
pub(crate) fn caller(server: &Shared, headers: &HeaderMap) -> Result<Identity, crate::Refusal> {
    crate::bearer(headers)
        .and_then(|t| server.identity(&t))
        .ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "a token of the server is needed"))
}

/// `GET /api/v1/whoami`: the name, role and permissions of the token.
pub(crate) async fn whoami(State(server): State<Shared>, headers: HeaderMap) -> Response {
    match caller(&server, &headers) {
        Ok(who) => Json(WhoAmI {
            permissions: who.role.permissions().to_vec(),
            name: who.name,
            role: who.role,
            projects: who.projects,
            team: who.team,
        })
        .into_response(),
        Err(r) => r.into_response(),
    }
}

/// `GET /api/v1/tokens`: the named tokens (never their values).
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = caller(&server, &headers) {
        return r.into_response();
    }
    let mut list: Vec<TokenInfo> = server
        .named
        .read()
        .map(|n| n.iter().map(|t| t.info.clone()).collect())
        .unwrap_or_default();
    // The role of a member is that of its team now.
    for info in list.iter_mut().filter(|i| i.team.is_some()) {
        if let Some((role, _)) = server.held(info) {
            info.role = role;
        }
    }
    Json(list).into_response()
}

/// `POST /api/v1/tokens`: a new named token; its value is in the answer, and only there.
pub(crate) async fn create(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(new): Json<NewToken>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    if !runix_auth::valid_name(&new.name) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "a token name is in lowercase letters, digits, `-`, `_` and `.` (64 at most), and not `server`",
        )
        .into_response();
    }
    let role = match grant(&server, &who, new.role, &new.projects, new.team.as_deref()) {
        Ok(role) => role,
        Err(r) => return r.into_response(),
    };
    if new.expires_in == Some(0) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "it expires after at least a second",
        )
        .into_response();
    }
    let at = now();
    let info = TokenInfo {
        name: new.name.clone(),
        role,
        created_at: at,
        created_by: who.name,
        expires_at: new.expires_in.map(|s| at.saturating_add(s)),
        revoked_at: None,
        projects: new.projects.clone(),
        team: new.team.clone(),
    };
    match issue(&server, info, None).await {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(r) => r.into_response(),
    }
}

/// The role a token (or an invitation) of `who` may be given: `role` with `projects`, or
/// that of `team` (which then gives its projects too), within what `who` may grant.
pub(crate) fn grant(
    server: &Shared,
    who: &Identity,
    role: Option<Role>,
    projects: &[String],
    team: Option<&str>,
) -> Result<Role, crate::Refusal> {
    let role = match (role, team) {
        (Some(role), None) => role,
        (None, Some(name)) => {
            if !projects.is_empty() {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    format!("the projects are those of the team {name}"),
                ));
            }
            server
                .teams
                .read()
                .ok()
                .and_then(|teams| teams.iter().find(|t| t.name == name).map(|t| t.role))
                .ok_or_else(|| refuse(StatusCode::NOT_FOUND, format!("no team named {name}")))?
        }
        _ => {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "a role, or a team whose role it takes: one of them",
            ));
        }
    };
    if !who.role.may_grant(role) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            format!(
                "the token `{}` ({}) may not give the role {role}",
                who.name, who.role
            ),
        ));
    }
    if let Some(bad) = projects.iter().find(|p| !runix_auth::valid_project(p)) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "`{bad}` is not a project: the path of its repositories, `owner/name`, or `owner/*` for all those of an owner"
            ),
        ));
    }
    Ok(role)
}

/// A new named token of `info`, kept (by its SHA-256), with the invitation taken for it, if
/// it comes from one: its value, shown this once.
pub(crate) async fn issue(
    server: &Shared,
    info: TokenInfo,
    invitation: Option<&(runix_auth::InvitationInfo, [u8; 32])>,
) -> Result<Created, crate::Refusal> {
    let token = runix_auth::generate().map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let hash = crate::hash(&token);
    {
        let Ok(mut named) = server.named.write() else {
            return Err(refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the tokens are unreadable",
            ));
        };
        if named.iter().any(|t| t.info.name == info.name) {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("there is a token named {} already", info.name),
            ));
        }
        named.push(Named {
            info: info.clone(),
            hash,
        });
    }
    let kept = match (&server.db, invitation) {
        (None, _) => Ok(()),
        (Some(db), None) => db.save_token(&info, &hash).await,
        (Some(db), Some((taken, code))) => db.redeem((&info, &hash), (taken, code)).await,
    };
    if let Err(e) = kept {
        if let Ok(mut named) = server.named.write() {
            named.retain(|t| t.info.name != info.name);
        }
        return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
    }
    Ok(Created { token, info })
}

/// `DELETE /api/v1/tokens/{name}`: revoked, from now on; its sessions end.
pub(crate) async fn revoke(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    match withdraw(&server, &who, &name).await {
        Ok(info) => Json(info).into_response(),
        Err(r) => r.into_response(),
    }
}

/// A named token revoked by `who`; its sessions end.
pub(crate) async fn withdraw(
    server: &Shared,
    who: &Identity,
    name: &str,
) -> Result<TokenInfo, crate::Refusal> {
    let info = {
        let Ok(named) = server.named.read() else {
            return Err(refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the tokens are unreadable",
            ));
        };
        let Some(token) = named.iter().find(|t| t.info.name == name) else {
            return Err(refuse(
                StatusCode::NOT_FOUND,
                format!("no token named {name}"),
            ));
        };
        // The role it holds now: that of its team, if it has one.
        let role = server.held(&token.info).map_or(token.info.role, |(r, _)| r);
        if !who.role.may_grant(role) {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                format!(
                    "the token `{}` ({}) may not revoke a token of the role {role}",
                    who.name, who.role
                ),
            ));
        }
        if token.info.revoked_at.is_some() {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("{name} is revoked already"),
            ));
        }
        let mut info = token.info.clone();
        info.revoked_at = Some(now());
        (info, token.hash)
    };
    // Kept first: revoked here only, it would open the server again once it restarts, and
    // asked again, it would be said revoked already.
    if let Some(db) = &server.db
        && let Err(e) = db.save_token(&info.0, &info.1).await
    {
        return Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{name} is not revoked, ask again: the database does not answer ({e})"),
        ));
    }
    if let Ok(mut named) = server.named.write()
        && let Some(token) = named.iter_mut().find(|t| t.info.name == name)
    {
        token.info.revoked_at = info.0.revoked_at;
    }
    crate::ui::end_sessions(server, name).await;
    Ok(info.0)
}

/// Who registers an agent, as a refusal names it: a token, or the invitation whose code a
/// machine has.
pub(crate) fn registrant(who: &Identity, code: bool) -> String {
    if code {
        format!("the invitation {}", who.name)
    } else {
        format!("the token `{}`", who.name)
    }
}

/// The organisations a machine or a group is reserved to, as they are written: each once.
pub(crate) fn organisations(given: &[String]) -> Result<Vec<String>, crate::Refusal> {
    let mut organisations = Vec::new();
    for o in given {
        let o = o.trim().to_ascii_lowercase();
        if o == "*" || crate::Quota::parse(&format!("{o}=1")).is_err() {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                format!(
                    "`{o}` is not an organisation: the owner of projects, as acme for acme/api"
                ),
            ));
        }
        if !organisations.contains(&o) {
            organisations.push(o);
        }
    }
    organisations.sort();
    Ok(organisations)
}

/// The projects it is reserved to: paths of repositories, `acme/api`, or groups of them,
/// `acme/mobile/*`; each once.
pub(crate) fn projects(given: &[String]) -> Result<Vec<String>, crate::Refusal> {
    let mut projects = Vec::new();
    for p in given {
        let p = runix_auth::project_of(p);
        if !runix_auth::valid_project(&p) {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                format!(
                    "`{p}` is not a project: the path of a repository, as acme/api, or of a group of them, as acme/mobile/*"
                ),
            ));
        }
        if !projects.contains(&p) {
            projects.push(p);
        }
    }
    projects.sort();
    Ok(projects)
}

/// Why what is reserved to these takes the jobs of projects `who` does not reach, if it
/// does: a token limited to some would have the code and the secrets of others there.
pub(crate) fn outside(
    who: &Identity,
    organisations: &[String],
    projects: &[String],
) -> Option<String> {
    if who.projects.is_empty() {
        return None;
    }
    if organisations.is_empty() && projects.is_empty() {
        return Some("it would take the jobs of every project, reserved to none".to_owned());
    }
    if let Some(p) = projects.iter().find(|p| !who.covers(p)) {
        return Some(format!("{p} is not one of them"));
    }
    organisations
        .iter()
        .find(|o| !runix_auth::covers_organisation(&who.projects, o))
        .map(|o| format!("it does not reach the whole organisation {o}"))
}

/// Refused (403) when `who`, named `registrant`, is limited to projects and the agent it
/// registers is not reserved to them.
pub(crate) fn may_reserve(
    who: &Identity,
    registrant: &str,
    organisations: &[String],
    projects: &[String],
) -> Result<(), crate::Refusal> {
    match outside(who, organisations, projects) {
        None => Ok(()),
        Some(wrong) => Err(refuse(
            StatusCode::FORBIDDEN,
            format!(
                "{registrant} is limited to the projects {}: {wrong}. It registers only an agent reserved to its projects: add --projects '{}', or some of them",
                who.projects.join(", "),
                who.projects.join(","),
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_route_asks_for_what_it_does() {
        use Permission::*;
        let post = Method::POST;
        assert_eq!(required(&Method::GET, protocol::PIPELINES), Some(Read));
        assert_eq!(required(&post, protocol::PIPELINES), Some(Run));
        assert_eq!(required(&post, protocol::SIMULATE), Some(Read));
        assert_eq!(
            required(&post, "/api/v1/pipelines/{pipeline}/jobs/{job}/explain"),
            Some(Run)
        );
        assert_eq!(required(&Method::GET, protocol::AUDIT), Some(Audit));
        assert_eq!(required(&Method::GET, protocol::TOKENS), Some(Admin));
        assert_eq!(required(&post, protocol::TOKENS), Some(Admin));
        assert_eq!(required(&post, "/deployments/{id}/{action}"), Some(Approve));
        assert_eq!(
            required(&post, "/environments/{name}/{action}"),
            Some(Deploy)
        );
        assert_eq!(
            required(&post, "/pipelines/{pipeline}/approve"),
            Some(Approve)
        );
        assert_eq!(required(&post, "/pipelines/{pipeline}/cancel"), Some(Run));
        assert_eq!(required(&post, "/incidents/{id}/{action}"), Some(Deploy));
        assert_eq!(
            required(&Method::PUT, "/api/v1/environments/{name}"),
            Some(Deploy)
        );
        assert_eq!(
            required(&Method::DELETE, "/api/v1/secrets/{name}"),
            Some(Secrets)
        );
        assert_eq!(
            required(&post, "/releases/{version}/{action}"),
            Some(Release)
        );
        assert_eq!(required(&post, protocol::FAULTS), Some(Admin));
        assert_eq!(required(&Method::GET, protocol::CACHES), Some(Read));
        assert_eq!(required(&Method::DELETE, protocol::CACHES), Some(Run));
        assert_eq!(
            required(&Method::PUT, "/registry/cargo/api/v1/crates/new"),
            Some(Release)
        );
        assert_eq!(
            required(&Method::GET, "/registry/cargo/index/{*path}"),
            Some(Read)
        );
        assert_eq!(required(&Method::HEAD, "/v2/{*rest}"), Some(Read));
        assert_eq!(required(&Method::PATCH, "/v2/{*rest}"), Some(Release));
        assert_eq!(required(&post, protocol::HEARTBEAT), None);
        assert_eq!(required(&post, protocol::REGISTER), None);
        assert_eq!(required(&post, "/api/v1/hooks/git"), None);
        assert_eq!(required(&post, "/login"), None);
        // Something new that changes something: the most it can need.
        assert_eq!(required(&post, "/api/v1/something/new"), Some(Admin));
    }
}
