//! Signing in to the web interface with GitHub (OAuth2), against a GitHub served here
//! as GitHub Enterprise Server answers (`/login/oauth/…`, its API under `/api/v3`): the
//! authorization code flow with PKCE, the code traded with the secret of the OAuth App,
//! who the token is and which addresses GitHub verified; and what it refuses.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get as route_get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TOKEN: &str = "github-test-owner-token-0123456789";
const CLIENT: &str = "Iv1.runixclient";
const SECRET: &str = "the-oauth-app-secret";
const ACCESS: &str = "gho_accesstoken";

/// What GitHub does wrong, if anything.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wrong {
    Nothing,
    /// The code refused, with a 200 as GitHub does.
    BadCode,
    /// Its API does not take the token.
    Api,
}

struct Hub {
    url: String,
    login: String,
    /// The addresses of the account, and whether GitHub verified each.
    emails: Vec<(String, bool)>,
    wrong: Wrong,
    asked: Option<Value>,
    /// The code given, with the challenge it was asked with.
    codes: Vec<(String, String)>,
    traded: Option<Value>,
    /// The tokens the API was asked with, and the paths.
    api: Vec<(String, String)>,
}

type Shared = Arc<Mutex<Hub>>;

/// The person agrees at once: back to the OAuth App with a code.
async fn authorize(
    State(hub): State<Shared>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    let code = format!("code{}", hub.codes.len());
    hub.codes.push((
        code.clone(),
        query.get("code_challenge").cloned().unwrap_or_default(),
    ));
    hub.asked = Some(serde_json::to_value(&query).unwrap());
    let back = format!(
        "{}?code={code}&state={}",
        query["redirect_uri"], query["state"]
    );
    (StatusCode::FOUND, [(header::LOCATION, back)]).into_response()
}

async fn access_token(
    State(hub): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<std::collections::HashMap<String, String>>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    hub.traded = Some(serde_json::to_value(&form).unwrap());
    assert_eq!(headers["accept"], "application/json");
    let refuse = |why: &str| {
        axum::Json(json!({ "error": "bad_verification_code", "error_description": why }))
            .into_response()
    };
    if form.get("client_id").map(String::as_str) != Some(CLIENT)
        || form.get("client_secret").map(String::as_str) != Some(SECRET)
    {
        return axum::Json(json!({ "error": "incorrect_client_credentials" })).into_response();
    }
    let Some(at) = hub
        .codes
        .iter()
        .position(|(c, _)| form.get("code") == Some(c))
    else {
        return refuse("The code passed is incorrect or expired.");
    };
    let (_, challenge) = hub.codes.remove(at);
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge {
        return refuse("The code_verifier does not match the challenge.");
    }
    if hub.wrong == Wrong::BadCode {
        return refuse("The code passed is incorrect or expired.");
    }
    axum::Json(
        json!({ "access_token": ACCESS, "token_type": "bearer", "scope": "read:user,user:email" }),
    )
    .into_response()
}

fn bearer(hub: &mut Hub, headers: &HeaderMap, path: &str) -> bool {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    hub.api.push((token.clone(), path.into()));
    assert_eq!(headers["user-agent"], "RUNIX");
    token == format!("Bearer {ACCESS}") && hub.wrong != Wrong::Api
}

async fn user(State(hub): State<Shared>, headers: HeaderMap) -> Response {
    let mut hub = hub.lock().unwrap();
    if !bearer(&mut hub, &headers, "/user") {
        return (StatusCode::UNAUTHORIZED, "Bad credentials").into_response();
    }
    axum::Json(json!({ "login": hub.login, "id": 583231, "type": "User" })).into_response()
}

async fn emails(State(hub): State<Shared>, headers: HeaderMap) -> Response {
    let mut hub = hub.lock().unwrap();
    if !bearer(&mut hub, &headers, "/user/emails") {
        return (StatusCode::UNAUTHORIZED, "Bad credentials").into_response();
    }
    let list: Vec<Value> = hub
        .emails
        .iter()
        .enumerate()
        .map(|(i, (e, verified))| {
            json!({ "email": e, "verified": verified, "primary": i == 0, "visibility": null })
        })
        .collect();
    axum::Json(Value::Array(list)).into_response()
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

fn github() -> Shared {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hub = Arc::new(Mutex::new(Hub {
        url: format!("http://{}", listener.local_addr().unwrap()),
        login: "octocat".into(),
        emails: vec![("octocat@github.example".into(), true)],
        wrong: Wrong::Nothing,
        asked: None,
        codes: Vec::new(),
        traded: None,
        api: Vec::new(),
    }));
    let app = axum::Router::new()
        .route("/login/oauth/authorize", route_get(authorize))
        .route("/login/oauth/access_token", post(access_token))
        .route("/api/v3/user", route_get(user))
        .route("/api/v3/user/emails", route_get(emails))
        .with_state(hub.clone());
    serve(app, listener);
    hub
}

/// A RUNIX server; GitHub at `hub`, these allowed, if any.
fn runix(name: &str, hub: Option<(&str, &[&str])>) -> String {
    let data = std::env::temp_dir().join(format!("runix-github-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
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
        oidc: None,
        github: hub.map(|(hub, allow)| runix_api::GitHubLogin {
            url: hub.to_owned(),
            api: format!("{hub}/api/v3"),
            client_id: CLIENT.into(),
            client_secret: SECRET.into(),
            public_url: url.clone(),
            allow: allow.iter().map(|a| a.to_string()).collect(),
            role: runix_auth::Role::Developer,
        }),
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

fn cookie(answer: &Answer, name: &str) -> Option<String> {
    answer
        .cookies
        .iter()
        .find(|c| c.starts_with(&format!("{name}=")))
        .map(|c| c.split(';').next().unwrap().to_owned())
}

/// Begins a sign-in, goes through GitHub; where it is sent back to, and the binding.
fn to_github_and_back(server: &str) -> (String, String) {
    let begin = get(&format!("{server}/login/github"), None);
    assert_eq!(begin.code, 303, "{}", begin.body);
    let binding = cookie(&begin, "runix_github").expect("a binding cookie");
    let at_github = get(&begin.location.unwrap(), None);
    assert_eq!(at_github.code, 302);
    (at_github.location.unwrap(), binding)
}

#[test]
fn a_person_signs_in_with_github() {
    let hub = github();
    let url = hub.lock().unwrap().url.clone();
    let server = runix("in", Some((&url, &["octocat", "@acme.com"])));

    let login = get(&format!("{server}/login"), None);
    assert!(
        login.body.contains("href=\"/login/github\""),
        "{}",
        login.body
    );
    assert!(!login.body.contains("/login/oidc"));

    let begin = get(&format!("{server}/login/github"), None);
    assert_eq!(begin.code, 303);
    assert!(
        begin
            .location
            .as_deref()
            .unwrap()
            .starts_with(&format!("{url}/login/oauth/authorize?"))
    );
    let binding = cookie(&begin, "runix_github").unwrap();
    assert!(begin.cookies.iter().any(|c| c.contains("HttpOnly")
        && c.contains("SameSite=Lax")
        && c.contains("Path=/login/github")));
    let at_github = get(&begin.location.clone().unwrap(), None);
    // What was asked: for this OAuth App, back here, who it is and its addresses, PKCE.
    let asked = hub.lock().unwrap().asked.clone().unwrap();
    assert_eq!(asked["client_id"], CLIENT);
    assert_eq!(
        asked["redirect_uri"],
        format!("{server}/login/github/callback")
    );
    assert_eq!(asked["scope"], "read:user user:email");
    assert_eq!(asked["code_challenge_method"], "S256");
    assert_eq!(
        format!("runix_github={}", asked["state"].as_str().unwrap()),
        binding
    );

    let back = get(&at_github.location.unwrap(), Some(&binding));
    assert_eq!(back.code, 200, "{}", back.body);
    assert!(back.body.contains("As github:octocat."), "{}", back.body);
    assert_eq!(back.refresh.as_deref(), Some("0; url=/"));
    let session = cookie(&back, "runix_session").expect("a session");
    assert!(back.cookies.iter().any(|c| c.starts_with("runix_github=;")));
    // The code traded with the secret and the verifier; the API asked with the token.
    let traded = hub.lock().unwrap().traded.clone().unwrap();
    assert_eq!(traded["client_secret"], SECRET);
    assert_eq!(
        traded["redirect_uri"],
        format!("{server}/login/github/callback")
    );
    let api = hub.lock().unwrap().api.clone();
    assert_eq!(
        api,
        [
            (format!("Bearer {ACCESS}"), "/user".to_owned()),
            (format!("Bearer {ACCESS}"), "/user/emails".to_owned())
        ]
    );

    // Signed in, as a developer: the overview, not what needs an admin.
    let home = get(&format!("{server}/"), Some(&session));
    assert_eq!(home.code, 200);
    assert!(home.body.contains("Sign out"), "{}", home.body);
    assert_eq!(get(&format!("{server}/system"), Some(&session)).code, 403);

    // The same answer twice: refused the second time.
    let (back, binding) = to_github_and_back(&server);
    assert_eq!(get(&back, Some(&binding)).code, 200);
    let again = get(&back, Some(&binding));
    assert_eq!(again.code, 400);
    assert!(again.body.contains("unknown or expired"), "{}", again.body);

    // Back in another browser: refused.
    let (back, _) = to_github_and_back(&server);
    let other = get(&back, Some("runix_github=forged"));
    assert_eq!(other.code, 400);
    assert!(other.body.contains("another browser"), "{}", other.body);

    // Another login, allowed by an address GitHub verified.
    {
        let mut hub = hub.lock().unwrap();
        hub.login = "alice-dev".into();
        hub.emails = vec![
            ("alice@personal.example".into(), true),
            ("alice@acme.com".into(), true),
        ];
    }
    let (back, binding) = to_github_and_back(&server);
    let alice = get(&back, Some(&binding));
    assert_eq!(alice.code, 200, "{}", alice.body);
    assert!(alice.body.contains("As github:alice-dev."));
}

#[test]
fn github_refusing_or_someone_not_allowed_opens_no_session() {
    let hub = github();
    let url = hub.lock().unwrap().url.clone();
    let server = runix("refused", Some((&url, &["octocat", "@acme.com"])));
    for (wrong, login, emails, said) in [
        (
            Wrong::Nothing,
            "mallory",
            vec![("mallory@evil.example", true)],
            "mallory may not sign in",
        ),
        // An address of the domain that GitHub did not verify is not taken.
        (
            Wrong::Nothing,
            "mallory",
            vec![("mallory@acme.com", false)],
            "mallory may not sign in",
        ),
        (
            Wrong::BadCode,
            "octocat",
            vec![],
            "GitHub refused the code: The code passed is incorrect or expired.",
        ),
        (
            Wrong::Api,
            "octocat",
            vec![],
            "GitHub answered 401 to /user",
        ),
    ] {
        {
            let mut hub = hub.lock().unwrap();
            hub.wrong = wrong;
            hub.login = login.into();
            hub.emails = emails.iter().map(|(e, v)| (e.to_string(), *v)).collect();
        }
        let (back, binding) = to_github_and_back(&server);
        let answer = get(&back, Some(&binding));
        assert_eq!(answer.code, 403, "{wrong:?}: {}", answer.body);
        assert!(answer.body.contains(said), "{wrong:?}: {}", answer.body);
        assert!(cookie(&answer, "runix_session").is_none(), "{wrong:?}");
    }
    // The person said no at GitHub.
    hub.lock().unwrap().wrong = Wrong::Nothing;
    let (back, binding) = to_github_and_back(&server);
    let state = back.split("state=").nth(1).unwrap().to_owned();
    let refused = get(
        &format!(
            "{server}/login/github/callback?error=access_denied&error_description=The%20user%20has%20denied%20your%20application%20access.&state={state}"
        ),
        Some(&binding),
    );
    assert_eq!(refused.code, 403);
    assert!(
        refused
            .body
            .contains("GitHub refused: The user has denied your application access."),
        "{}",
        refused.body
    );

    // Without GitHub configured: nothing to sign in with.
    let none = runix("none", None);
    assert!(
        !get(&format!("{none}/login"), None)
            .body
            .contains("/login/github")
    );
    assert_eq!(get(&format!("{none}/login/github"), None).code, 404);
    assert_eq!(
        get(
            &format!("{none}/login/github/callback?code=x&state=y"),
            None
        )
        .code,
        404
    );
}
