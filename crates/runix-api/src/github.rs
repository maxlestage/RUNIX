//! Signing in to the web interface with GitHub (spec §18: OAuth2): GitHub signs people
//! in with OAuth 2.0, not OpenID Connect, so the server follows the authorization code
//! flow of an OAuth App (with PKCE, S256, and a `state` bound to the browser by a
//! cookie), trades the code for an access token at `/login/oauth/access_token`, asks the
//! API who it is (`/user`) and which addresses GitHub verified (`/user/emails`), and
//! opens a session only for who the server allows: a GitHub login, a verified address,
//! or every verified address of a domain (`@acme.com`). The access token is used for
//! these two questions only and kept nowhere. GitHub Enterprise Server works the same,
//! at its own addresses.

use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use runix_auth::{Identity, Role};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Shared;
use crate::oidc::{binding, encode, http, random, secure};

/// How to sign in with GitHub: an OAuth App of GitHub (or of a GitHub Enterprise
/// Server) whose callback is `{public_url}/login/github/callback`.
#[derive(Clone, Debug)]
pub struct GitHubLogin {
    /// Where people sign in: `https://github.com`, or a GitHub Enterprise Server.
    pub url: String,
    /// Its API: `https://api.github.com`, or `https://HOST/api/v3`.
    pub api: String,
    /// The OAuth App.
    pub client_id: String,
    pub client_secret: String,
    /// The address of this server as people reach it.
    pub public_url: String,
    /// Who may sign in: a GitHub login (`octocat`), an address GitHub verified, or every
    /// verified address of a domain (`@acme.com`).
    pub allow: Vec<String>,
    /// The role of their sessions.
    pub role: Role,
}

/// How long GitHub has to send the person back.
const PENDING: Duration = Duration::from_secs(600);
/// The cookie that binds a sign-in to the browser that began it.
const COOKIE: &str = "runix_github";

/// A sign-in begun, waiting for GitHub to send the person back.
pub(crate) struct Pending {
    state: String,
    verifier: String,
    until: Instant,
}

/// What GitHub answers for a code: a token, or why not (with a 200 all the same).
#[derive(Debug, Deserialize)]
struct Answer {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct User {
    login: String,
}

#[derive(Debug, Deserialize)]
struct Email {
    email: String,
    #[serde(default)]
    verified: bool,
}

fn redirect_uri(config: &GitHubLogin) -> String {
    format!(
        "{}/login/github/callback",
        config.public_url.trim_end_matches('/')
    )
}

/// Whether the person, `login` with these verified addresses, may sign in.
pub(crate) fn allowed(allow: &[String], login: &str, verified: &[String]) -> bool {
    allow.iter().any(|a| {
        let a = a.trim();
        if a.contains('@') {
            verified
                .iter()
                .any(|e| crate::oidc::allowed(std::slice::from_ref(&a.to_owned()), e))
        } else {
            !a.is_empty() && a.eq_ignore_ascii_case(login)
        }
    })
}

/// A question to the API of GitHub, with the access token.
fn ask<T: serde::de::DeserializeOwned>(api: &str, path: &str, token: &str) -> Result<T, String> {
    let url = format!("{}{path}", api.trim_end_matches('/'));
    let mut r = http()
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "RUNIX")
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    let code = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap_or_default();
    if code != 200 {
        return Err(format!("GitHub answered {code} to {path}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))
}

/// The code traded for a token, and who it is: its login, once allowed.
fn check(config: &GitHubLogin, code: &str, verifier: &str) -> Result<String, String> {
    let url = format!(
        "{}/login/oauth/access_token",
        config.url.trim_end_matches('/')
    );
    let body = [
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("code", code),
        ("redirect_uri", &redirect_uri(config)),
        ("code_verifier", verifier),
    ]
    .iter()
    .map(|(k, v)| format!("{k}={}", encode(v)))
    .collect::<Vec<_>>()
    .join("&");
    let mut r = http()
        .post(&url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .header("User-Agent", "RUNIX")
        .send(body)
        .map_err(|e| format!("{url}: {e}"))?;
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap_or_default();
    if status != 200 {
        return Err(format!("GitHub refused the code ({status})"));
    }
    let answer: Answer = serde_json::from_str(&text).map_err(|e| format!("token answer: {e}"))?;
    let token = match (answer.access_token, answer.error) {
        (Some(token), None) if !token.is_empty() => token,
        (_, error) => {
            return Err(format!(
                "GitHub refused the code: {}",
                answer
                    .error_description
                    .or(error)
                    .unwrap_or_else(|| "no access token".into())
            ));
        }
    };
    let user: User = ask(&config.api, "/user", &token)?;
    let emails: Vec<Email> = ask(&config.api, "/user/emails", &token)?;
    let verified: Vec<String> = emails
        .into_iter()
        .filter(|e| e.verified)
        .map(|e| e.email)
        .collect();
    if !allowed(&config.allow, &user.login, &verified) {
        return Err(format!(
            "{} may not sign in to this server (the GitHub login, or an address GitHub verified, must be allowed)",
            user.login
        ));
    }
    Ok(user.login)
}

/// `GET /login/github`: to GitHub.
pub(crate) async fn begin(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let Some(config) = server.config.github.clone() else {
        return crate::ui::login_refused(&server, StatusCode::NOT_FOUND, "No GitHub sign-in here.");
    };
    let (Some(state), Some(verifier)) = (random(), random()) else {
        return crate::ui::login_refused(
            &server,
            StatusCode::INTERNAL_SERVER_ERROR,
            "No randomness on this server.",
        );
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let to = format!(
        "{}/login/oauth/authorize?client_id={}&redirect_uri={}&scope=read%3Auser%20user%3Aemail&state={}&code_challenge={challenge}&code_challenge_method=S256&allow_signup=false",
        config.url.trim_end_matches('/'),
        encode(&config.client_id),
        encode(&redirect_uri(&config)),
        encode(&state),
    );
    {
        let now = Instant::now();
        let mut pending = server.github.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|p| p.until > now);
        if pending.len() >= 1000 {
            pending.remove(0);
        }
        pending.push(Pending {
            state: state.clone(),
            verifier,
            until: now + PENDING,
        });
    }
    let mut response = Redirect::to(&to).into_response();
    let cookie = format!(
        "{COOKIE}={state}; HttpOnly; SameSite=Lax; Path=/login/github; Max-Age={}{}",
        PENDING.as_secs(),
        secure(&headers)
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, v);
    }
    response
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Back {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `GET /login/github/callback`: the person back from GitHub, with a code.
pub(crate) async fn callback(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(back): Query<Back>,
) -> Response {
    let Some(config) = server.config.github.clone() else {
        return crate::ui::login_refused(&server, StatusCode::NOT_FOUND, "No GitHub sign-in here.");
    };
    let pending = {
        let now = Instant::now();
        let mut pending = server.github.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|p| p.until > now);
        let state = back.state.as_deref().unwrap_or_default();
        let at = pending
            .iter()
            .position(|p| !state.is_empty() && p.state == state);
        at.map(|at| pending.remove(at))
    };
    let Some(pending) = pending else {
        return crate::ui::login_refused(
            &server,
            StatusCode::BAD_REQUEST,
            "This sign-in is unknown or expired: sign in again.",
        );
    };
    if binding(&headers, COOKIE) != Some(pending.state.as_str()) {
        return crate::ui::login_refused(
            &server,
            StatusCode::BAD_REQUEST,
            "This sign-in was begun in another browser.",
        );
    }
    if let Some(error) = back.error {
        let why = back.error_description.unwrap_or(error);
        return crate::ui::login_refused(
            &server,
            StatusCode::FORBIDDEN,
            &format!("GitHub refused: {why}"),
        );
    }
    let Some(code) = back.code else {
        return crate::ui::login_refused(&server, StatusCode::BAD_REQUEST, "No code was given.");
    };
    let checked = {
        let config = config.clone();
        tokio::task::spawn_blocking(move || check(&config, &code, &pending.verifier)).await
    };
    let login = match checked {
        Ok(Ok(login)) => login,
        Ok(Err(why)) => {
            tracing::warn!(target: "runix::github", reason = %why, "sign-in refused");
            return crate::ui::login_refused(&server, StatusCode::FORBIDDEN, &why);
        }
        Err(_) => {
            return crate::ui::login_refused(
                &server,
                StatusCode::INTERNAL_SERVER_ERROR,
                "Signing in failed.",
            );
        }
    };
    tracing::info!(target: "runix::github", login = %login, role = ?config.role, "signed in");
    let who = Identity {
        name: format!("github:{login}"),
        role: config.role,
        projects: Vec::new(),
        team: None,
    };
    let mut response = crate::ui::open_session(
        &server,
        &headers,
        who,
        crate::ui::Opened::Provider(crate::ui::provider(&config)),
        true,
    )
    .await;
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{COOKIE}=; HttpOnly; SameSite=Lax; Path=/login/github; Max-Age=0{}",
        secure(&headers)
    )) {
        response.headers_mut().append(header::SET_COOKIE, v);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_may_sign_in() {
        let allow = vec!["Octocat".to_owned(), "@acme.com".to_owned()];
        assert!(allowed(&allow, "octocat", &[]));
        assert!(allowed(&allow, "someone", &["bob@ACME.com".into()]));
        assert!(!allowed(&allow, "someone", &["bob@example.com".into()]));
        assert!(!allowed(&allow, "octocat2", &[]));
        assert!(!allowed(&["".into()], "", &[]));
        let address = vec!["alice@example.com".to_owned()];
        assert!(allowed(&address, "x", &["Alice@example.com".into()]));
        assert!(!allowed(&address, "alice@example.com", &[]));
    }
}
