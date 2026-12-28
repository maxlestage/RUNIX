//! The organisations: the owners of the projects. What each has and runs, its quota, who
//! reaches it; by the API, and on the pages where an admin manages them.

use std::fmt::Write as _;

use axum::Json;
use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use runix_runner::protocol;

use crate::{Quota, Refusal, Shared, projects, quota_of, refuse, running_by_organisation, ui};

/// The owners of the projects of the pipelines, their
/// projects, their jobs running now, those waiting for their quota and the machines
/// reserved to them. A token limited to some projects sees the organisations it reaches
/// whole, and their machines when it manages runners.
async fn all(server: &Shared, who: &runix_auth::Identity) -> Vec<protocol::OrganisationView> {
    let machines = who.projects.is_empty() || who.role.can(runix_auth::Permission::Runners);
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    let mut all: std::collections::BTreeMap<String, protocol::OrganisationView> =
        std::collections::BTreeMap::new();
    // Those with a quota, even without a pipeline yet.
    for q in inner.quotas.iter().filter(|q| q.organisation != "*") {
        all.entry(q.organisation.clone())
            .or_insert_with(|| protocol::OrganisationView {
                name: q.organisation.clone(),
                projects: Vec::new(),
                pipelines: 0,
                running: 0,
                held: 0,
                quota: None,
                agents: Vec::new(),
            });
    }
    // Those of the projects made, even without a pipeline yet.
    for project in projects::all(server) {
        let name = runix_auth::organisation_of(&project.repository);
        let view = all
            .entry(name.clone())
            .or_insert_with(|| protocol::OrganisationView {
                name,
                projects: Vec::new(),
                pipelines: 0,
                running: 0,
                held: 0,
                quota: None,
                agents: Vec::new(),
            });
        if !view.projects.contains(&project.name) {
            view.projects.push(project.name);
        }
    }
    for p in &inner.pipelines {
        let name = runix_auth::organisation_of(&p.source.repository);
        let view = all
            .entry(name.clone())
            .or_insert_with(|| protocol::OrganisationView {
                name,
                projects: Vec::new(),
                pipelines: 0,
                running: 0,
                held: 0,
                quota: None,
                agents: Vec::new(),
            });
        let project = runix_auth::project_of(&p.source.repository);
        if !view.projects.contains(&project) {
            view.projects.push(project);
        }
        view.pipelines += 1;
        view.held += p
            .jobs
            .iter()
            .filter(|j| {
                j.waiting
                    .as_deref()
                    .is_some_and(|w| w.starts_with("the quota of the organisation"))
            })
            .count();
    }
    // As they count for its quota.
    let running = running_by_organisation(&inner.pipelines);
    all.into_values()
        .filter(|v| runix_auth::covers_organisation(&who.projects, &v.name))
        .map(|mut v| {
            if machines {
                v.agents = inner
                    .agents
                    .iter()
                    .filter(|a| a.reserved_to(&v.name) && a.managed_by(who))
                    .map(|a| a.name.clone())
                    .collect();
            }
            v.running = running.get(&v.name).copied().unwrap_or(0);
            v.projects.sort();
            v.quota = quota_of(&inner.quotas, &v.name).map(|q| q.jobs);
            v
        })
        .collect()
}

/// `GET /api/v1/organisations`: the organisations.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    match crate::access::caller(&server, &headers) {
        Ok(who) => Json(all(&server, &who).await).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// The quotas once `organisation` has `jobs` at once, or none.
pub(crate) fn with_quota(quotas: &mut Vec<Quota>, organisation: &str, jobs: Option<usize>) {
    quotas.retain(|q| q.organisation != organisation);
    if let Some(jobs) = jobs {
        quotas.push(Quota {
            organisation: organisation.to_owned(),
            jobs,
        });
    }
    quotas.sort_by(|a, b| a.organisation.cmp(&b.organisation));
}

/// `PUT /api/v1/organisations/{name}/quota`: the most of its jobs that run at once (`*`
/// for every organisation without one of its own), changed while the server runs and
/// kept over a restart; `{"jobs": null}` removes it. The jobs waiting for it are placed
/// at once if it rises.
pub(crate) async fn set_quota(
    State(server): State<Shared>,
    Path(name): Path<String>,
    Json(set): Json<protocol::SetQuota>,
) -> Response {
    match change(&server, &name, set.jobs).await {
        Ok(quota) => Json(quota).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// The quota of an organisation changed: the one it has then.
async fn change(
    server: &Shared,
    name: &str,
    jobs: Option<usize>,
) -> Result<protocol::QuotaView, Refusal> {
    let text = format!("{name}={}", jobs.unwrap_or(1));
    let organisation = match Quota::parse(&text) {
        Ok(q) => q.organisation,
        Err(e) => return Err(refuse(StatusCode::BAD_REQUEST, e)),
    };
    if jobs == Some(0) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "at least one job at once: no number for no quota",
        ));
    }
    if let Some(db) = &server.db
        && let Err(e) = db
            .save_quota(
                &organisation,
                jobs.map(|j| u32::try_from(j).unwrap_or(u32::MAX)),
            )
            .await
    {
        return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
    }
    let mut inner = server.inner.lock().await;
    with_quota(&mut inner.quotas, &organisation, jobs);
    inner.explain();
    server.persist(&mut inner).await;
    Ok(protocol::QuotaView {
        jobs: quota_of(&inner.quotas, &organisation).map(|q| q.jobs),
        organisation,
    })
}

/// Whether `name` can be an organisation: the owner of projects, as their paths begin.
pub(crate) fn valid(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// `GET /api/v1/organisations/{name}/members`: who reaches its projects.
pub(crate) async fn members(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = crate::access::caller(&server, &headers) {
        return r.into_response();
    }
    if !valid(&name) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "an organisation is a name of letters, digits, `-`, `_` and `.`",
        )
        .into_response();
    }
    Json(reaching(&server, &name)).into_response()
}

/// Who reaches the projects of an organisation, with the role it holds there and how: the
/// tokens the server started with, and every named token that works whose projects (its
/// own, or its team's now) include some of the organisation's or are every project. Never
/// their values.
fn reaching(server: &Shared, name: &str) -> Vec<runix_auth::Member> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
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
            let projects = runix_auth::within_organisation(&projects, name)?;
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
    members
}

/// `GET /organisations`: the organisations, as a page.
pub(crate) async fn page(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let Some(who) = ui::session(&server, &mut *server.inner.lock().await, &headers) else {
        return ui::to_login();
    };
    let views = all(&server, &who).await;
    let mut body = String::from(
        "<a class=\"back\" href=\"/\">← Pipelines</a><h1>Organisations</h1><p class=\"sub\">The owners of the projects: what runs for each, how many of its jobs at once, and its machines.</p>",
    );
    if views.is_empty() {
        body.push_str("<p class=\"empty\">No organisation yet: the first pipeline, or <code>runix project create acme/app --server …</code>, makes one.</p>");
    } else {
        body.push_str("<ul class=\"list\">");
        for v in &views {
            let _ = write!(
                body,
                "<li><a class=\"card\" href=\"/organisations/{}\"><div class=\"row\"><span class=\"name\">{}</span>",
                ui::esc(&protocol::encode(&v.name)),
                ui::esc(&v.name)
            );
            if v.held > 0 {
                ui::badge(
                    &mut body,
                    ("wait", &format!("{} held by its quota", v.held)),
                );
            }
            let _ = write!(
                body,
                "</div><p class=\"meta\">{} · {} · {}</p></a></li>",
                count(v.projects.len(), "project"),
                count(v.pipelines, "pipeline"),
                running(v),
            );
        }
        body.push_str("</ul>");
    }
    ui::page(StatusCode::OK, "Organisations", false, true, &body)
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// `2 of 4 jobs running`.
fn running(v: &protocol::OrganisationView) -> String {
    match v.quota {
        Some(quota) => format!("{} of {} running", v.running, count(quota, "job")),
        None => format!("{} running", count(v.running, "job")),
    }
}

/// Whoever is signed in, and the organisation, when there is one it may see.
async fn seen(
    server: &Shared,
    headers: &HeaderMap,
    name: &str,
) -> Result<(runix_auth::Identity, protocol::OrganisationView), Box<Response>> {
    let who = ui::session(server, &mut *server.inner.lock().await, headers)
        .ok_or_else(|| Box::new(ui::to_login()))?;
    let view = all(server, &who)
        .await
        .into_iter()
        .find(|v| v.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| Box::new(ui::not_found("No such organisation")))?;
    Ok((who, view))
}

/// `GET /organisations/{name}`: its projects, its machines; for an admin, its quota, who
/// reaches it, and how to invite someone.
pub(crate) async fn one(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    match seen(&server, &headers, &name).await {
        Ok((who, view)) => shown(&server, &who, &view, StatusCode::OK, ""),
        Err(response) => *response,
    }
}

/// The page of an organisation, with what was just done above it.
fn shown(
    server: &Shared,
    who: &runix_auth::Identity,
    v: &protocol::OrganisationView,
    code: StatusCode,
    said: &str,
) -> Response {
    let at = ui::esc(&protocol::encode(&v.name));
    let mut body = format!(
        "<a class=\"back\" href=\"/organisations\">← Organisations</a><h1>{}</h1><p class=\"sub\">{} · {}{}</p>{said}",
        ui::esc(&v.name),
        count(v.pipelines, "pipeline"),
        running(v),
        if v.held > 0 {
            format!(" · {} held by its quota", v.held)
        } else {
            String::new()
        }
    );
    let names = |body: &mut String, title: &str, of: &[String], none: &str| {
        let _ = write!(body, "<h2>{title}</h2>");
        if of.is_empty() {
            let _ = write!(body, "<p class=\"empty\">{none}</p>");
        } else {
            let names: Vec<String> = of.iter().map(|n| ui::esc(n)).collect();
            let _ = write!(body, "<p>{}</p>", names.join(" · "));
        }
    };
    names(&mut body, "Projects", &v.projects, "None.");
    names(
        &mut body,
        "Machines of its own",
        &v.agents,
        "None: its jobs run on the shared ones.",
    );
    if !who.role.can(runix_auth::Permission::Admin) {
        return ui::page(code, &v.name, false, true, &body);
    }
    let _ = write!(
        body,
        "<h2>Jobs at once</h2><form class=\"logs\" method=\"post\" action=\"/organisations/{at}/quota\"><div><label for=\"jobs\">The most of its jobs that run at once (nothing: that of every organisation, if there is one)</label><input id=\"jobs\" name=\"jobs\" type=\"number\" min=\"1\" inputmode=\"numeric\" value=\"{}\"></div><button>Change</button></form>",
        v.quota.map_or(String::new(), |q| q.to_string())
    );
    body.push_str("<h2>Who reaches it</h2><ul class=\"list\">");
    for member in reaching(server, &v.name) {
        let _ = write!(
            body,
            "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
            ui::esc(&member.name)
        );
        ui::badge(&mut body, ("off", member.role.name()));
        let _ = write!(
            body,
            "</div><p class=\"meta\">{}{}{}</p>",
            if member.projects.is_empty() {
                "every project".to_owned()
            } else {
                ui::esc(&member.projects.join(", "))
            },
            member
                .team
                .map_or(String::new(), |t| format!(" · team {}", ui::esc(&t))),
            member.expires_at.map_or(String::new(), |at| format!(
                " · until {}",
                crate::guard::iso8601(at)
            )),
        );
        // Those the server started with end with it; and nobody cuts their own access.
        if member.name != runix_auth::SERVER
            && member.name != who.name
            && who.role.may_grant(member.role)
        {
            let _ = write!(
                body,
                "<form class=\"actions\" method=\"post\" action=\"/organisations/{at}/members/{}/revoke\"><button class=\"quiet\">Revoke</button></form>",
                ui::esc(&protocol::encode(&member.name))
            );
        }
        body.push_str("</li>");
    }
    let _ = write!(
        body,
        "</ul><h2>Invite someone</h2><form class=\"logs\" method=\"post\" action=\"/organisations/{at}/invite\"><div><label for=\"projects\">Projects, separated by commas</label><input id=\"projects\" name=\"projects\" value=\"{}/*\" required></div><div><label for=\"role\">Role</label><select id=\"role\" name=\"role\">",
        ui::esc(&v.name)
    );
    for role in ROLES.iter().filter(|r| who.role.may_grant(**r)) {
        let _ = write!(
            body,
            "<option{}>{}</option>",
            if *role == runix_auth::Role::Developer {
                " selected"
            } else {
                ""
            },
            role.name()
        );
    }
    body.push_str("</select></div><button>Invite</button></form>");
    ui::page(code, &v.name, false, true, &body)
}

/// The roles that mean something for the projects of one organisation.
const ROLES: [runix_auth::Role; 6] = [
    runix_auth::Role::Viewer,
    runix_auth::Role::Developer,
    runix_auth::Role::Maintainer,
    runix_auth::Role::RunnerAdmin,
    runix_auth::Role::SecurityAdmin,
    runix_auth::Role::Runner,
];

/// What was refused, on the page it was asked on.
fn refused(
    server: &Shared,
    who: &runix_auth::Identity,
    view: &protocol::OrganisationView,
    Refusal(code, why): Refusal,
) -> Response {
    let said = format!("<p class=\"error\">{}</p>", ui::esc(&why));
    shown(server, who, view, code, &said)
}

/// The number of a form, or nothing.
#[derive(serde::Deserialize)]
pub(crate) struct Jobs {
    #[serde(default)]
    jobs: String,
}

/// `POST /organisations/{name}/quota`.
pub(crate) async fn quota(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(asked): Form<Jobs>,
) -> Response {
    let (who, view) = match seen(&server, &headers, &name).await {
        Ok(seen) => seen,
        Err(response) => return *response,
    };
    let jobs = match asked.jobs.trim() {
        "" => Ok(None),
        text => text.parse().map(Some).map_err(|_| {
            refuse(
                StatusCode::BAD_REQUEST,
                format!("`{text}` is not a number of jobs"),
            )
        }),
    };
    let changed = match jobs {
        Ok(jobs) => change(&server, &view.name, jobs).await.map(|_| ()),
        Err(refusal) => Err(refusal),
    };
    match changed {
        Ok(()) => back(&view.name),
        Err(refusal) => refused(&server, &who, &view, refusal),
    }
}

fn back(name: &str) -> Response {
    Redirect::to(&format!("/organisations/{}", protocol::encode(name))).into_response()
}

#[derive(serde::Deserialize)]
pub(crate) struct Invite {
    role: runix_auth::Role,
    projects: String,
}

/// `POST /organisations/{name}/invite`: its code is on the page that answers, only there.
pub(crate) async fn invite(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Form(asked): Form<Invite>,
) -> Response {
    let (who, view) = match seen(&server, &headers, &name).await {
        Ok(seen) => seen,
        Err(response) => return *response,
    };
    let projects: Vec<String> = asked
        .projects
        .split(',')
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    // From here, to its projects only: none would be every project of the server.
    let ours = runix_auth::within_organisation(&projects, &view.name)
        .is_some_and(|ours| !ours.is_empty() && ours.len() == projects.len());
    if !ours {
        let why = format!("the projects of {0} only: {0}/*, {0}/app", view.name);
        return refused(&server, &who, &view, refuse(StatusCode::BAD_REQUEST, why));
    }
    let new = runix_auth::NewInvitation {
        role: Some(asked.role),
        projects,
        team: None,
        expires_in: None,
    };
    match crate::invitations::invite(&server, &who, new).await {
        Ok(invited) => {
            let code = ui::esc(&invited.code);
            // A machine takes its own by registering.
            let taken = if invited.info.role == runix_auth::Role::Runner {
                let at = crate::install::address(&headers).unwrap_or_else(|| "…".into());
                let at = ui::esc(&at);
                format!(
                    "curl -fsSL {at}/install | RUNIX_TOKEN={code} sh</code></p><p>or, on Windows, in PowerShell opened as administrator</p><p><code>$env:RUNIX_TOKEN = &#39;{code}&#39;; irm {at}/install.ps1 | iex"
                )
            } else {
                format!("runix invite accept {code} --name NAME --server …")
            };
            let said = format!(
                "<div class=\"card\"><p>Invited as {}, for seven days. Its code is shown this once: it is taken with</p><p><code>{taken}</code></p></div>",
                invited.info.role,
            );
            shown(&server, &who, &view, StatusCode::CREATED, &said)
        }
        Err(refusal) => refused(&server, &who, &view, refusal),
    }
}

/// `POST /organisations/{name}/members/{token}/revoke`.
pub(crate) async fn revoke(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, token)): Path<(String, String)>,
) -> Response {
    let (who, view) = match seen(&server, &headers, &name).await {
        Ok(seen) => seen,
        Err(response) => return *response,
    };
    let member = token != who.name
        && reaching(&server, &view.name)
            .iter()
            .any(|m| m.name == token);
    if !member {
        let why = format!("no one named {token} to revoke here");
        return refused(&server, &who, &view, refuse(StatusCode::NOT_FOUND, why));
    }
    match crate::access::withdraw(&server, &who, &token).await {
        Ok(_) => back(&view.name),
        Err(refusal) => refused(&server, &who, &view, refusal),
    }
}
