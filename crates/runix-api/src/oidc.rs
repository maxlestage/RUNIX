//! Signing in to the web interface with an identity provider (spec §18: OAuth2, OIDC):
//! the authorization code flow of OpenID Connect, with PKCE (S256), a `state` bound to
//! the browser by a cookie, and a `nonce`. The server finds the provider by its issuer
//! (`/.well-known/openid-configuration`), sends the person there, takes the code back at
//! `/login/oidc/callback`, trades it for an ID token, and opens a session only when that
//! token holds: signed by a key of the provider (RSA, ECDSA or EdDSA; never a shared
//! secret, never `none`), of this issuer, for this client, not expired, with the nonce
//! it was given, and naming an email the provider verified that the server allows (an
//! address, or `@domain`). The session holds the role the server gives these people.

use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use runix_auth::{Identity, Role};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Shared;

/// How to sign in with an identity provider.
#[derive(Clone, Debug)]
pub struct Oidc {
    /// The issuer of the provider (`https://accounts.example.com`).
    pub issuer: String,
    /// This server, as a client of the provider.
    pub client_id: String,
    /// Its secret, for a confidential client; none for a public one (PKCE alone).
    pub client_secret: Option<String>,
    /// The address of this server as people reach it: the provider sends them back to
    /// `{public_url}/login/oidc/callback`.
    pub public_url: String,
    /// Who may sign in: an email address, or every address of a domain (`@acme.com`).
    pub allow: Vec<String>,
    /// The role of their sessions.
    pub role: Role,
}

/// How long the provider has to send the person back.
const PENDING: Duration = Duration::from_secs(600);
/// The cookie that binds a sign-in to the browser that began it.
const COOKIE: &str = "runix_oidc";
/// The algorithms of keys of a provider that are taken: none of a shared secret.
const SIGNED: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// A sign-in begun, waiting for the provider to send the person back.
pub(crate) struct Pending {
    state: String,
    nonce: String,
    verifier: String,
    until: Instant,
}

/// What the provider says of itself.
#[derive(Debug, Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
}

#[derive(Debug, Deserialize)]
struct Tokens {
    id_token: String,
}

#[derive(Debug, Deserialize)]
struct Claims {
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
}

/// Random bytes, as URL-safe text.
pub(crate) fn random() -> Option<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

/// A value in a query or a form: what is not a letter, a digit or `-._~` percent-encoded.
pub(crate) fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

pub(crate) fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into()
}

fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    let mut r = http().get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let code = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap_or_default();
    if code != 200 {
        return Err(format!("{url}: {code}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("{url}: {e}"))
}

/// What the provider at `issuer` says of itself; refused when it names another issuer.
fn discover(issuer: &str) -> Result<Discovery, String> {
    let issuer = issuer.trim_end_matches('/');
    let found: Discovery = get_json(&format!("{issuer}/.well-known/openid-configuration"))?;
    if found.issuer.trim_end_matches('/') != issuer {
        return Err(format!(
            "the provider names itself {}, not {issuer}",
            found.issuer
        ));
    }
    Ok(found)
}

fn redirect_uri(config: &Oidc) -> String {
    format!(
        "{}/login/oidc/callback",
        config.public_url.trim_end_matches('/')
    )
}

/// Whether `email` may sign in.
pub(crate) fn allowed(allow: &[String], email: &str) -> bool {
    let email = email.to_ascii_lowercase();
    allow.iter().any(|a| {
        let a = a.trim().to_ascii_lowercase();
        match a.strip_prefix('@') {
            Some(domain) => email
                .rsplit_once('@')
                .is_some_and(|(local, d)| !local.is_empty() && d == domain),
            None => a == email,
        }
    })
}

/// The email the ID token names, once it holds.
fn verify(
    id_token: &str,
    keys: &JwkSet,
    config: &Oidc,
    issuer: &str,
    nonce: &str,
) -> Result<String, String> {
    let header = jsonwebtoken::decode_header(id_token).map_err(|e| format!("ID token: {e}"))?;
    if !SIGNED.contains(&header.alg) {
        return Err(format!(
            "ID token signed with {:?}: a key of the provider is needed",
            header.alg
        ));
    }
    let jwk = match &header.kid {
        Some(kid) => keys.find(kid),
        None if keys.keys.len() == 1 => keys.keys.first(),
        None => None,
    }
    .ok_or("ID token: no key of the provider signed it")?;
    let key = DecodingKey::from_jwk(jwk).map_err(|e| format!("key of the provider: {e}"))?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[&config.client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = 60;
    let claims = jsonwebtoken::decode::<Claims>(id_token, &key, &validation)
        .map_err(|e| format!("ID token: {e}"))?
        .claims;
    if claims.nonce.as_deref() != Some(nonce) {
        return Err("ID token: not the nonce of this sign-in".into());
    }
    let email = claims.email.ok_or("ID token: no email")?;
    if claims.email_verified == Some(false) {
        return Err(format!("{email} is not verified by the provider"));
    }
    if !allowed(&config.allow, &email) {
        return Err(format!("{email} may not sign in to this server"));
    }
    Ok(email)
}

/// The value of the cookie `name` the browser sent.
pub(crate) fn binding<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
}

pub(crate) fn secure(headers: &HeaderMap) -> &'static str {
    if headers
        .get("x-forwarded-proto")
        .is_some_and(|v| v.as_bytes() == b"https")
    {
        "; Secure"
    } else {
        ""
    }
}

/// `GET /login/oidc`: to the provider.
pub(crate) async fn begin(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let Some(config) = server.config.oidc.clone() else {
        return crate::ui::login_refused(
            &server,
            StatusCode::NOT_FOUND,
            "No identity provider here.",
        );
    };
    let issuer = config.issuer.clone();
    let found = match tokio::task::spawn_blocking(move || discover(&issuer)).await {
        Ok(Ok(found)) => found,
        Ok(Err(e)) => {
            tracing::warn!(target: "runix::oidc", error = %e, "the identity provider does not answer");
            return crate::ui::login_refused(
                &server,
                StatusCode::BAD_GATEWAY,
                "The identity provider does not answer.",
            );
        }
        Err(_) => {
            return crate::ui::login_refused(
                &server,
                StatusCode::INTERNAL_SERVER_ERROR,
                "Signing in failed.",
            );
        }
    };
    let (Some(state), Some(nonce), Some(verifier)) = (random(), random(), random()) else {
        return crate::ui::login_refused(
            &server,
            StatusCode::INTERNAL_SERVER_ERROR,
            "No randomness on this server.",
        );
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let separator = if found.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let to = format!(
        "{}{separator}response_type=code&client_id={}&redirect_uri={}&scope=openid%20email%20profile&state={}&nonce={}&code_challenge={challenge}&code_challenge_method=S256",
        found.authorization_endpoint,
        encode(&config.client_id),
        encode(&redirect_uri(&config)),
        encode(&state),
        encode(&nonce),
    );
    {
        let now = Instant::now();
        let mut pending = server.oidc.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|p| p.until > now);
        // At most so many sign-ins under way: the oldest go first.
        if pending.len() >= 1000 {
            pending.remove(0);
        }
        pending.push(Pending {
            state: state.clone(),
            nonce,
            verifier,
            until: now + PENDING,
        });
    }
    let mut response = Redirect::to(&to).into_response();
    // Lax: sent back when the provider sends the person back, a top-level GET.
    let cookie = format!(
        "{COOKIE}={state}; HttpOnly; SameSite=Lax; Path=/login/oidc; Max-Age={}{}",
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

/// `GET /login/oidc/callback`: the person back from the provider, with a code.
pub(crate) async fn callback(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(back): Query<Back>,
) -> Response {
    let Some(config) = server.config.oidc.clone() else {
        return crate::ui::login_refused(
            &server,
            StatusCode::NOT_FOUND,
            "No identity provider here.",
        );
    };
    // Once: the sign-in it answers, and this browser's.
    let pending = {
        let now = Instant::now();
        let mut pending = server.oidc.lock().unwrap_or_else(|e| e.into_inner());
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
            &format!("The identity provider refused: {why}"),
        );
    }
    let Some(code) = back.code else {
        return crate::ui::login_refused(&server, StatusCode::BAD_REQUEST, "No code was given.");
    };
    let checked = {
        let config = config.clone();
        tokio::task::spawn_blocking(move || -> Result<String, String> {
            let found = discover(&config.issuer)?;
            let mut form = vec![
                ("grant_type", "authorization_code".to_owned()),
                ("code", code),
                ("redirect_uri", redirect_uri(&config)),
                ("code_verifier", pending.verifier.clone()),
                ("client_id", config.client_id.clone()),
            ];
            let mut request = http()
                .post(&found.token_endpoint)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .header("Accept", "application/json");
            if let Some(secret) = &config.client_secret {
                // client_secret_basic, as OpenID Connect has it by default.
                let pair = format!("{}:{}", encode(&config.client_id), encode(secret));
                request = request.header(
                    "Authorization",
                    format!(
                        "Basic {}",
                        base64::engine::general_purpose::STANDARD.encode(pair)
                    ),
                );
                form.retain(|(k, _)| *k != "client_id");
            }
            let body = form
                .iter()
                .map(|(k, v)| format!("{k}={}", encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            let mut r = request
                .send(body)
                .map_err(|e| format!("{}: {e}", found.token_endpoint))?;
            let status = r.status().as_u16();
            let text = r.body_mut().read_to_string().unwrap_or_default();
            if status != 200 {
                return Err(format!("the provider refused the code ({status}): {text}"));
            }
            let tokens: Tokens =
                serde_json::from_str(&text).map_err(|e| format!("token answer: {e}"))?;
            let keys: JwkSet = get_json(&found.jwks_uri)?;
            verify(
                &tokens.id_token,
                &keys,
                &config,
                &found.issuer,
                &pending.nonce,
            )
        })
        .await
    };
    let email = match checked {
        Ok(Ok(email)) => email,
        Ok(Err(why)) => {
            tracing::warn!(target: "runix::oidc", reason = %why, "sign-in refused");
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
    tracing::info!(target: "runix::oidc", email = %email, role = ?config.role, "signed in");
    let who = Identity {
        name: email,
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
    // The binding is spent.
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{COOKIE}=; HttpOnly; SameSite=Lax; Path=/login/oidc; Max-Age=0{}",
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
        let allow = vec!["Alice@Example.com".to_owned(), "@acme.com".to_owned()];
        assert!(allowed(&allow, "alice@example.com"));
        assert!(allowed(&allow, "bob@ACME.com"));
        assert!(!allowed(&allow, "bob@example.com"));
        assert!(!allowed(&allow, "bob@notacme.com"));
        assert!(!allowed(&allow, "bob@acme.com.evil"));
        assert!(!allowed(&allow, "@acme.com"));
        assert!(!allowed(&[], "alice@example.com"));
    }
}
