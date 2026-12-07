//! Signing in to the web interface with an identity provider (OpenID Connect), against a
//! real provider served here: its discovery, its keys (Ed25519), the authorization code
//! flow with PKCE, and every way an ID token can be wrong.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get as route_get, post};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TOKEN: &str = "oidc-test-owner-token-0123456789";
const CLIENT: &str = "runix-web";
const SECRET: &str = "the-client-secret";

/// What the provider does wrong, if anything.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wrong {
    Nothing,
    Nonce,
    Audience,
    Issuer,
    Expired,
    OtherKey,
    SharedSecret,
    Unverified,
}

struct Idp {
    url: String,
    email: String,
    wrong: Wrong,
    /// The last authorization asked: its query.
    asked: Option<Value>,
    /// The code given, with the nonce and the challenge it was asked with.
    codes: Vec<(String, String, String)>,
    /// What the token endpoint was sent.
    traded: Option<(Option<String>, Value)>,
}

type Shared = Arc<Mutex<Idp>>;

fn key() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn jwt(header: &Value, claims: &Value, key: &SigningKey) -> String {
    let b64 = |v: &Value| URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap());
    let message = format!("{}.{}", b64(header), b64(claims));
    let signature = URL_SAFE_NO_PAD.encode(key.sign(message.as_bytes()).to_bytes());
    format!("{message}.{signature}")
}

async fn discovery(State(idp): State<Shared>) -> Response {
    let url = idp.lock().unwrap().url.clone();
    axum::Json(json!({
        "issuer": url,
        "authorization_endpoint": format!("{url}/authorize"),
        "token_endpoint": format!("{url}/token"),
        "jwks_uri": format!("{url}/jwks"),
        "response_types_supported": ["code"],
        "id_token_signing_alg_values_supported": ["EdDSA"],
    }))
    .into_response()
}

async fn jwks() -> Response {
    let x = URL_SAFE_NO_PAD.encode(key().verifying_key().to_bytes());
    axum::Json(json!({ "keys": [
        { "kty": "OKP", "crv": "Ed25519", "x": x, "kid": "k1", "alg": "EdDSA", "use": "sig" }
    ]}))
    .into_response()
}

/// The person agrees at once: back to the client with a code.
async fn authorize(
    State(idp): State<Shared>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let mut idp = idp.lock().unwrap();
    let code = format!("code-{}", idp.codes.len());
    idp.codes.push((
        code.clone(),
        query.get("nonce").cloned().unwrap_or_default(),
        query.get("code_challenge").cloned().unwrap_or_default(),
    ));
    idp.asked = Some(serde_json::to_value(&query).unwrap());
    let back = format!(
        "{}?code={code}&state={}",
        query["redirect_uri"], query["state"]
    );
    (StatusCode::FOUND, [(header::LOCATION, back)]).into_response()
}

async fn token(
    State(idp): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<std::collections::HashMap<String, String>>,
) -> Response {
    let mut idp = idp.lock().unwrap();
    let auth = headers
        .get(header::AUTHORIZATION)
        .map(|v| v.to_str().unwrap().to_owned());
    idp.traded = Some((auth.clone(), serde_json::to_value(&form).unwrap()));
    if auth
        != Some(format!(
            "Basic {}",
            STANDARD.encode(format!("{CLIENT}:{SECRET}"))
        ))
    {
        return (StatusCode::UNAUTHORIZED, "invalid_client").into_response();
    }
    // The code, once, with the verifier of its challenge.
    let Some(at) = idp
        .codes
        .iter()
        .position(|(c, _, _)| form.get("code") == Some(c))
    else {
        return (StatusCode::BAD_REQUEST, "invalid_grant").into_response();
    };
    let (_, nonce, challenge) = idp.codes.remove(at);
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge {
        return (StatusCode::BAD_REQUEST, "invalid_grant: PKCE").into_response();
    }
    let wrong = idp.wrong;
    let claims = json!({
        "iss": if wrong == Wrong::Issuer { "https://elsewhere.example" } else { idp.url.as_str() },
        "aud": if wrong == Wrong::Audience { "another-client" } else { CLIENT },
        "sub": "248289761001",
        "exp": if wrong == Wrong::Expired { now() - 3600 } else { now() + 300 },
        "iat": now(),
        "nonce": if wrong == Wrong::Nonce { "not-the-nonce".to_owned() } else { nonce },
        "email": idp.email,
        "email_verified": wrong != Wrong::Unverified,
    });
    let id_token = match wrong {
        Wrong::OtherKey => jwt(
            &json!({ "alg": "EdDSA", "kid": "k1", "typ": "JWT" }),
            &claims,
            &SigningKey::from_bytes(&[9u8; 32]),
        ),
        Wrong::SharedSecret => jwt(&json!({ "alg": "HS256", "typ": "JWT" }), &claims, &key()),
        _ => jwt(
            &json!({ "alg": "EdDSA", "kid": "k1", "typ": "JWT" }),
            &claims,
            &key(),
        ),
    };
    axum::Json(json!({ "access_token": "at", "token_type": "Bearer", "id_token": id_token }))
        .into_response()
}

fn serve(app: axum::Router, listener: std::net::TcpListener) {
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, app).await
            })
    });
}

fn provider() -> Shared {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let idp = Arc::new(Mutex::new(Idp {
        url: format!("http://{}", listener.local_addr().unwrap()),
        email: "alice@acme.com".into(),
        wrong: Wrong::Nothing,
        asked: None,
        codes: Vec::new(),
        traded: None,
    }));
    let app = axum::Router::new()
        .route("/.well-known/openid-configuration", route_get(discovery))
        .route("/jwks", route_get(jwks))
        .route("/authorize", route_get(authorize))
        .route("/token", post(token))
        .with_state(idp.clone());
    serve(app, listener);
    idp
}

fn runix(name: &str, oidc: Option<(&str, &[&str])>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let data = std::env::temp_dir().join(format!("runix-oidc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: oidc.map(|(issuer, allow)| runix_api::Oidc {
            issuer: issuer.to_owned(),
            client_id: CLIENT.into(),
            client_secret: Some(SECRET.into()),
            public_url: url.clone(),
            allow: allow.iter().map(|a| a.to_string()).collect(),
            role: runix_auth::Role::Viewer,
        }),
        github: None,
        bucket: None,
    };
    serve(runix_api::router(config), listener);
    url
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

struct Answer {
    code: u16,
    location: Option<String>,
    cookies: Vec<String>,
    refresh: Option<String>,
    body: String,
}

fn get(url: &str, cookie: Option<&str>) -> Answer {
    let mut request = http().get(url);
    if let Some(cookie) = cookie {
        request = request.header("Cookie", cookie);
    }
    let mut r = request.call().unwrap();
    let headers = r.headers().clone();
    let value = |name: &str| headers.get(name).map(|v| v.to_str().unwrap().to_owned());
    Answer {
        code: r.status().as_u16(),
        location: value("location"),
        refresh: value("refresh"),
        cookies: headers
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect(),
        body: r.body_mut().read_to_string().unwrap_or_default(),
    }
}

/// `name=value` of the cookie `name` an answer sets.
fn cookie(answer: &Answer, name: &str) -> Option<String> {
    answer
        .cookies
        .iter()
        .find(|c| c.starts_with(&format!("{name}=")))
        .map(|c| c.split(';').next().unwrap().to_owned())
}

/// Begins a sign-in, goes through the provider; the address it is sent back to and the
/// cookie that binds it to this browser.
fn to_the_provider_and_back(server: &str) -> (String, String) {
    let begin = get(&format!("{server}/login/oidc"), None);
    assert_eq!(begin.code, 303, "{}", begin.body);
    let binding = cookie(&begin, "runix_oidc").expect("a binding cookie");
    let at_provider = get(&begin.location.unwrap(), None);
    assert_eq!(at_provider.code, 302);
    (at_provider.location.unwrap(), binding)
}

#[test]
fn a_person_signs_in_with_the_identity_provider() {
    let idp = provider();
    let issuer = idp.lock().unwrap().url.clone();
    let server = runix("in", Some((&issuer, &["@acme.com", "bob@example.com"])));

    // The page of signing in offers it.
    let login = get(&format!("{server}/login"), None);
    assert!(
        login.body.contains("href=\"/login/oidc\""),
        "{}",
        login.body
    );

    let begin = get(&format!("{server}/login/oidc"), None);
    assert_eq!(begin.code, 303);
    let binding = cookie(&begin, "runix_oidc").unwrap();
    assert!(
        begin
            .cookies
            .iter()
            .any(|c| c.contains("HttpOnly") && c.contains("SameSite=Lax"))
    );
    let at_provider = get(&begin.location.clone().unwrap(), None);
    // What was asked: a code, for this client, back here, with PKCE (S256).
    let asked = idp.lock().unwrap().asked.clone().unwrap();
    assert_eq!(asked["response_type"], "code");
    assert_eq!(asked["client_id"], CLIENT);
    assert_eq!(
        asked["redirect_uri"],
        format!("{server}/login/oidc/callback")
    );
    assert_eq!(asked["scope"], "openid email profile");
    assert_eq!(asked["code_challenge_method"], "S256");
    assert_eq!(asked["code_challenge"].as_str().unwrap().len(), 43);
    assert_eq!(
        format!("runix_oidc={}", asked["state"].as_str().unwrap()),
        binding
    );
    assert!(asked["nonce"].as_str().unwrap().len() >= 43);

    let back = get(&at_provider.location.unwrap(), Some(&binding));
    assert_eq!(back.code, 200, "{}", back.body);
    assert!(back.body.contains("As alice@acme.com."), "{}", back.body);
    assert_eq!(back.refresh.as_deref(), Some("0; url=/"));
    let session = cookie(&back, "runix_session").expect("a session");
    assert!(
        back.cookies
            .iter()
            .any(|c| c.starts_with("runix_session=") && c.contains("SameSite=Strict"))
    );
    // The binding is spent.
    assert!(back.cookies.iter().any(|c| c.starts_with("runix_oidc=;")));
    // The code was traded by this server as a confidential client, with the verifier.
    let (_, form) = idp.lock().unwrap().traded.clone().unwrap();
    assert_eq!(form["grant_type"], "authorization_code");
    assert!(form.get("client_id").is_none());

    // Signed in, as a viewer: the overview, not what needs more.
    let home = get(&format!("{server}/"), Some(&session));
    assert_eq!(home.code, 200);
    assert!(home.body.contains("Sign out"), "{}", home.body);
    assert_eq!(get(&format!("{server}/system"), Some(&session)).code, 403);

    // The same answer twice: the sign-in it answered is gone.
    let (back, binding) = to_the_provider_and_back(&server);
    assert_eq!(get(&back, Some(&binding)).code, 200);
    let again = get(&back, Some(&binding));
    assert_eq!(again.code, 400);
    assert!(again.body.contains("unknown or expired"), "{}", again.body);
    assert!(cookie(&again, "runix_session").is_none());

    // Sent back to another browser (no binding, or another one): refused.
    let (back, _) = to_the_provider_and_back(&server);
    let other = get(&back, None);
    assert_eq!(other.code, 400);
    assert!(other.body.contains("another browser"), "{}", other.body);
    let (back, _) = to_the_provider_and_back(&server);
    assert_eq!(get(&back, Some("runix_oidc=forged")).code, 400);

    // Another address the server allows.
    idp.lock().unwrap().email = "bob@example.com".into();
    let (back, binding) = to_the_provider_and_back(&server);
    let bob = get(&back, Some(&binding));
    assert_eq!(bob.code, 200);
    assert!(bob.body.contains("As bob@example.com."));
}

#[test]
fn an_id_token_that_does_not_hold_opens_no_session() {
    let idp = provider();
    let issuer = idp.lock().unwrap().url.clone();
    let server = runix("refused", Some((&issuer, &["@acme.com"])));
    for (wrong, email, said) in [
        (
            Wrong::Nothing,
            "eve@evil.com",
            "eve@evil.com may not sign in",
        ),
        (Wrong::Nothing, "eve@acme.com.evil.com", "may not sign in"),
        (
            Wrong::Unverified,
            "alice@acme.com",
            "is not verified by the provider",
        ),
        (
            Wrong::Nonce,
            "alice@acme.com",
            "not the nonce of this sign-in",
        ),
        (Wrong::Audience, "alice@acme.com", "ID token: "),
        (Wrong::Issuer, "alice@acme.com", "ID token: "),
        (Wrong::Expired, "alice@acme.com", "ID token: "),
        (Wrong::OtherKey, "alice@acme.com", "ID token: "),
        (
            Wrong::SharedSecret,
            "alice@acme.com",
            "a key of the provider is needed",
        ),
    ] {
        {
            let mut idp = idp.lock().unwrap();
            idp.wrong = wrong;
            idp.email = email.into();
        }
        let (back, binding) = to_the_provider_and_back(&server);
        let answer = get(&back, Some(&binding));
        assert_eq!(answer.code, 403, "{wrong:?}: {}", answer.body);
        assert!(answer.body.contains(said), "{wrong:?}: {}", answer.body);
        assert!(cookie(&answer, "runix_session").is_none(), "{wrong:?}");
    }
    // Each wrong ID token said why, in its own words.
    idp.lock().unwrap().wrong = Wrong::Expired;
    let (back, binding) = to_the_provider_and_back(&server);
    let expired = get(&back, Some(&binding));
    assert!(
        expired.body.to_lowercase().contains("expired"),
        "{}",
        expired.body
    );

    // The provider refuses: said.
    let (back, binding) = to_the_provider_and_back(&server);
    let state = back.split("state=").nth(1).unwrap().to_owned();
    let refused = get(
        &format!(
            "{server}/login/oidc/callback?error=access_denied&error_description=Not%20today&state={state}"
        ),
        Some(&binding),
    );
    assert_eq!(refused.code, 403);
    assert!(
        refused
            .body
            .contains("The identity provider refused: Not today"),
        "{}",
        refused.body
    );
}

#[test]
fn without_a_provider_there_is_nothing_to_sign_in_with() {
    let server = runix("none", None);
    let login = get(&format!("{server}/login"), None);
    assert!(!login.body.contains("/login/oidc"));
    assert_eq!(get(&format!("{server}/login/oidc"), None).code, 404);
    assert_eq!(
        get(
            &format!("{server}/login/oidc/callback?code=x&state=y"),
            None
        )
        .code,
        404
    );
    // A provider that does not answer: said, nothing begun.
    let server = runix("gone", Some(("http://127.0.0.1:9", &["@acme.com"])));
    let begin = get(&format!("{server}/login/oidc"), None);
    assert_eq!(begin.code, 502);
    assert!(begin.body.contains("does not answer"));
    assert!(cookie(&begin, "runix_oidc").is_none());
}
