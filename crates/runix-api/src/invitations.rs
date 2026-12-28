//! Invitations: an owner or an admin invites someone with a code, of a role and its
//! projects, that lasts 7 days unless said otherwise; the person invited takes it once,
//! without any token, for a named token of their own. The server keeps the SHA-256 of
//! each code only; a code that is unknown, taken, revoked or expired is a failed
//! authentication. A machine that registers its agent takes one the same way, without
//! any token either (see [`take`]).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_auth::{Accept, InvitationInfo, Invited, NewInvitation, TokenInfo};

use crate::access::{caller, grant, issue};
use crate::{Shared, refuse};

/// An invitation, as the server keeps it.
pub(crate) struct Invitation {
    pub(crate) info: InvitationInfo,
    pub(crate) hash: [u8; 32],
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What a code that opens nothing is told.
const CLOSED: &str = "this invitation is unknown, taken, revoked or expired";

/// The invitation of `code`, whatever became of it.
pub(crate) fn of(server: &crate::Server, code: &str) -> Option<InvitationInfo> {
    let given = crate::hash(code);
    let all = server.invitations.read().ok()?;
    found(&all, &given).map(|i| all[i].info.clone())
}

/// Every code is compared, so the time taken says nothing of which matched.
fn found(all: &[Invitation], given: &[u8; 32]) -> Option<usize> {
    let mut found = None;
    for (i, invitation) in all.iter().enumerate() {
        if crate::same(&invitation.hash, given) {
            found = Some(i);
        }
    }
    found
}

/// Takes the invitation of `code` for `name`, the token it gives or the agent it
/// registers: under the lock, so once however many ask at once. Given back
/// ([`give_back`]) when what it is for cannot be made.
pub(crate) fn take(
    server: &crate::Server,
    code: &str,
    name: &str,
) -> Result<(InvitationInfo, [u8; 32]), crate::Refusal> {
    let given = crate::hash(code);
    let at = now();
    let Ok(mut all) = server.invitations.write() else {
        return Err(refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the invitations are unreadable",
        ));
    };
    match found(&all, &given).map(|i| &mut all[i]) {
        Some(invitation) if invitation.info.open(at) => {
            invitation.info.accepted_by = Some(name.to_owned());
            invitation.info.accepted_at = Some(at);
            Ok((invitation.info.clone(), invitation.hash))
        }
        _ => Err(refuse(StatusCode::UNAUTHORIZED, CLOSED)),
    }
}

/// An invitation taken for what could not be made: open again.
pub(crate) fn give_back(server: &crate::Server, id: &str) {
    if let Ok(mut all) = server.invitations.write()
        && let Some(i) = all.iter_mut().find(|i| i.info.id == id)
    {
        i.info.accepted_by = None;
        i.info.accepted_at = None;
    }
}

/// Who a machine that registers with `code` is: the role and the projects of its
/// invitation, or those its team has now.
pub(crate) fn machine(
    server: &crate::Server,
    code: &str,
) -> Result<runix_auth::Identity, crate::Refusal> {
    let info = of(server, code).filter(|i| i.open(now())).ok_or_else(|| {
        // Its answer may have been lost on its way: the code is taken all the same.
        refuse(
            StatusCode::UNAUTHORIZED,
            format!("{CLOSED}: a code registers one machine, once; ask for another one"),
        )
    })?;
    let (role, projects) = match &info.team {
        None => (info.role, info.projects),
        Some(team) => server
            .teams
            .read()
            .ok()
            .and_then(|teams| {
                teams
                    .iter()
                    .find(|t| t.name == *team)
                    .map(|t| (t.role, t.projects.clone()))
            })
            .ok_or_else(|| no_team(team))?,
    };
    Ok(runix_auth::Identity {
        name: info.id,
        role,
        projects,
        team: info.team,
    })
}

fn no_team(team: &str) -> crate::Refusal {
    refuse(
        StatusCode::CONFLICT,
        format!("the team {team} of this invitation no longer exists"),
    )
}

async fn keep(server: &Shared, info: &InvitationInfo, hash: &[u8; 32]) -> Result<(), String> {
    match &server.db {
        Some(db) => db
            .save_invitation(info, hash)
            .await
            .map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

/// `POST /api/v1/invitations`: a new invitation; its code is in the answer, only there.
pub(crate) async fn create(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(new): Json<NewInvitation>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    match invite(&server, &who, new).await {
        Ok(invited) => (StatusCode::CREATED, Json(invited)).into_response(),
        Err(r) => r.into_response(),
    }
}

/// An invitation of `who`: its code, shown this once.
pub(crate) async fn invite(
    server: &Shared,
    who: &runix_auth::Identity,
    new: NewInvitation,
) -> Result<Invited, crate::Refusal> {
    let role = grant(server, who, new.role, &new.projects, new.team.as_deref())?;
    if new.expires_in == Some(0) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "it expires after at least a second",
        ));
    }
    let code = runix_auth::generate_invitation()
        .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let hash = crate::hash(&code);
    let at = now();
    let info = InvitationInfo {
        id: hash[..6].iter().map(|b| format!("{b:02x}")).collect(),
        role,
        projects: new.projects,
        team: new.team,
        created_at: at,
        created_by: who.name.clone(),
        expires_at: at.saturating_add(new.expires_in.unwrap_or(runix_auth::INVITATION_LIFETIME)),
        accepted_by: None,
        accepted_at: None,
        revoked_at: None,
    };
    keep(server, &info, &hash)
        .await
        .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let Ok(mut all) = server.invitations.write() {
        all.push(Invitation {
            info: info.clone(),
            hash,
        });
    }
    Ok(Invited { code, info })
}

/// `GET /api/v1/invitations`: the invitations (never their codes).
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = caller(&server, &headers) {
        return r.into_response();
    }
    let list: Vec<InvitationInfo> = server
        .invitations
        .read()
        .map(|all| all.iter().map(|i| i.info.clone()).collect())
        .unwrap_or_default();
    Json(list).into_response()
}

/// `DELETE /api/v1/invitations/{id}`: revoked; it can no longer be taken.
pub(crate) async fn revoke(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let who = match caller(&server, &headers) {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    let changed = {
        let Ok(mut all) = server.invitations.write() else {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the invitations are unreadable",
            )
            .into_response();
        };
        let Some(invitation) = all.iter_mut().find(|i| i.info.id == id) else {
            return refuse(StatusCode::NOT_FOUND, format!("no invitation {id}")).into_response();
        };
        if !who.role.may_grant(invitation.info.role) {
            return refuse(
                StatusCode::FORBIDDEN,
                format!(
                    "the token `{}` ({}) may not revoke an invitation to the role {}",
                    who.name, who.role, invitation.info.role
                ),
            )
            .into_response();
        }
        if let Some(name) = &invitation.info.accepted_by {
            return refuse(
                StatusCode::CONFLICT,
                format!(
                    "{id} is taken already, by {name}: revoke that token, or that agent, instead"
                ),
            )
            .into_response();
        }
        if invitation.info.revoked_at.is_some() {
            return refuse(StatusCode::CONFLICT, format!("{id} is revoked already"))
                .into_response();
        }
        // Taken by nobody meanwhile, whether it is kept or not.
        invitation.info.revoked_at = Some(now());
        (invitation.info.clone(), invitation.hash)
    };
    if let Err(e) = keep(&server, &changed.0, &changed.1).await {
        // Not kept, it is not done: asked again, it is done then.
        if let Ok(mut all) = server.invitations.write()
            && let Some(invitation) = all.iter_mut().find(|i| i.info.id == id)
        {
            invitation.info.revoked_at = None;
        }
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{id} is not revoked, ask again: the database does not answer ({e})"),
        )
        .into_response();
    }
    Json(changed.0).into_response()
}

/// `POST /api/v1/invitations/accept`: an invitation taken, once, for a named token of its
/// role and projects; its value is in the answer, only there.
pub(crate) async fn accept(State(server): State<Shared>, Json(taken): Json<Accept>) -> Response {
    if !runix_auth::valid_name(&taken.name) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "a token name is in lowercase letters, digits, `-`, `_` and `.` (64 at most), and not `server`",
        )
        .into_response();
    }
    // Taken, so a code gives one token, however many ask at once; given back if the token
    // cannot be made.
    let invitation = match take(&server, &taken.code, &taken.name) {
        Ok(i) => i,
        Err(refusal) => {
            let mut refused = refusal.into_response();
            refused
                .extensions_mut()
                .insert(crate::guard::Tried(crate::hash(&taken.code)));
            return refused;
        }
    };
    let token = TokenInfo {
        name: taken.name.clone(),
        role: invitation.0.role,
        created_at: invitation.0.accepted_at.unwrap_or_default(),
        created_by: invitation.0.created_by.clone(),
        expires_at: None,
        revoked_at: None,
        projects: invitation.0.projects.clone(),
        team: invitation.0.team.clone(),
    };
    let gone = token.team.as_ref().filter(|name| {
        server
            .teams
            .read()
            .map_or(true, |teams| !teams.iter().any(|t| t.name == **name))
    });
    let made = match gone {
        Some(name) => Err(no_team(name)),
        None => issue(&server, token, Some(&invitation)).await,
    };
    let created = match made {
        Ok(c) => c,
        Err(refusal) => {
            give_back(&server, &invitation.0.id);
            return refusal.into_response();
        }
    };
    (StatusCode::CREATED, Json(created)).into_response()
}
