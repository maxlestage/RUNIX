//! Invitations: an owner or an admin invites someone with a code, of a role and its
//! projects, that lasts 7 days unless said otherwise; the person invited takes it once,
//! without any token, for a named token of their own. The server keeps the SHA-256 of
//! each code only; a code that is unknown, taken, revoked or expired is a failed
//! authentication.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_auth::{Accept, InvitationInfo, Invited, NewInvitation, TokenInfo};

use crate::access::{caller, issue};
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
    if !who.role.may_grant(new.role) {
        return refuse(
            StatusCode::FORBIDDEN,
            format!(
                "the token `{}` ({}) may not invite to the role {}",
                who.name, who.role, new.role
            ),
        )
        .into_response();
    }
    if let Some(bad) = new.projects.iter().find(|p| !runix_auth::valid_project(p)) {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "`{bad}` is not a project: the path of its repositories, `owner/name`, or `owner/*` for all those of an owner"
            ),
        )
        .into_response();
    }
    if new.expires_in == Some(0) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "it expires after at least a second",
        )
        .into_response();
    }
    let code = match runix_auth::generate_invitation() {
        Ok(c) => c,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    };
    let hash = crate::hash(&code);
    let at = now();
    let info = InvitationInfo {
        id: hash[..6].iter().map(|b| format!("{b:02x}")).collect(),
        role: new.role,
        projects: new.projects,
        created_at: at,
        created_by: who.name,
        expires_at: at.saturating_add(new.expires_in.unwrap_or(runix_auth::INVITATION_LIFETIME)),
        accepted_by: None,
        accepted_at: None,
        revoked_at: None,
    };
    if let Err(e) = keep(&server, &info, &hash).await {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
    }
    if let Ok(mut all) = server.invitations.write() {
        all.push(Invitation {
            info: info.clone(),
            hash,
        });
    }
    (StatusCode::CREATED, Json(Invited { code, info })).into_response()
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
                format!("{id} is taken already, by the token {name}: revoke the token"),
            )
            .into_response();
        }
        if invitation.info.revoked_at.is_some() {
            return refuse(StatusCode::CONFLICT, format!("{id} is revoked already"))
                .into_response();
        }
        invitation.info.revoked_at = Some(now());
        (invitation.info.clone(), invitation.hash)
    };
    if let Err(e) = keep(&server, &changed.0, &changed.1).await {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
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
    let given = crate::hash(&taken.code);
    let at = now();
    // Taken under the lock, so a code gives one token, however many ask at once; given
    // back if the token cannot be made.
    let invitation = {
        let Ok(mut all) = server.invitations.write() else {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the invitations are unreadable",
            )
            .into_response();
        };
        // Every code is compared, so the time taken says nothing of which matched.
        let mut found = None;
        for (i, invitation) in all.iter().enumerate() {
            if crate::same(&invitation.hash, &given) {
                found = Some(i);
            }
        }
        match found.map(|i| &mut all[i]) {
            Some(invitation) if invitation.info.open(at) => {
                invitation.info.accepted_by = Some(taken.name.clone());
                invitation.info.accepted_at = Some(at);
                (invitation.info.clone(), invitation.hash)
            }
            _ => {
                return refuse(
                    StatusCode::UNAUTHORIZED,
                    "this invitation is unknown, taken, revoked or expired",
                )
                .into_response();
            }
        }
    };
    let token = TokenInfo {
        name: taken.name.clone(),
        role: invitation.0.role,
        created_at: at,
        created_by: invitation.0.created_by.clone(),
        expires_at: None,
        revoked_at: None,
        projects: invitation.0.projects.clone(),
    };
    let created = match issue(&server, token).await {
        Ok(c) => c,
        Err(refusal) => {
            if let Ok(mut all) = server.invitations.write()
                && let Some(i) = all.iter_mut().find(|i| i.info.id == invitation.0.id)
            {
                i.info.accepted_by = None;
                i.info.accepted_at = None;
            }
            return refusal.into_response();
        }
    };
    if let Err(e) = keep(&server, &invitation.0, &invitation.1).await {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
    }
    (StatusCode::CREATED, Json(created)).into_response()
}
