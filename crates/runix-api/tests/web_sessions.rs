//! A session of the web interface outlives the server that opened it: signed in once, one
//! stays signed in after an upgrade, as long as what the session was opened with is there.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use sha2::{Digest, Sha256};

const TOKEN: &str = "web-sessions-test-token-0123456789";

fn oidc(allow: &str) -> runix_api::Oidc {
    runix_api::Oidc {
        issuer: "https://id.example.org".into(),
        client_id: "runix".into(),
        client_secret: None,
        public_url: "https://ci.example.org".into(),
        allow: vec![allow.to_owned()],
        role: runix_auth::Role::Developer,
    }
}

fn config(data: PathBuf, token: &str, allow: &str) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![token.to_owned()],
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
        oidc: Some(oidc(allow)),
        github: None,
        bucket: None,
    }
}

/// A server on the database at `url`: its address, and what stops it once dropped.
fn start(config: runix_api::Config, url: &str) -> (String, std::sync::mpsc::Sender<()>) {
    let url = url.to_owned();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let db = runix_db::Db::connect(&url).await.unwrap();
            let app = runix_api::open(config, db).await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            ready.send(listener.local_addr().unwrap()).unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
        });
        let _ = stopped.recv();
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    let address = started.recv_timeout(Duration::from_secs(60)).unwrap();
    (format!("http://{address}"), stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

/// Signs in: the cookie.
fn sign_in(server: &str, token: &str) -> String {
    let answer = http()
        .post(format!("{server}/login"))
        .send_form([("token", token)])
        .unwrap();
    assert_eq!(answer.headers()["location"], "/");
    let set = answer.headers()["set-cookie"].to_str().unwrap();
    set.split(';').next().unwrap().to_owned()
}

/// Whether that cookie opens the web interface.
fn opens(server: &str, cookie: &str) -> bool {
    let home = http()
        .get(format!("{server}/"))
        .header("Cookie", cookie)
        .call()
        .unwrap();
    home.status() == 200
}

fn hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn a_session_outlives_its_server_and_ends_with_what_opened_it() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let data = std::env::temp_dir().join(format!("runix-web-sessions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let open = |token: &str, allow: &str| start(config(data.clone(), token, allow), &postgres.url);
    let (server, running) = open(TOKEN, "zoe@example.org");
    let token = |name: &str| -> String {
        let made: serde_json::Value = http()
            .post(format!("{server}/api/v1/tokens"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(json!({ "name": name, "role": "developer" }))
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        made["token"].as_str().unwrap().to_owned()
    };
    let (kept, revoked) = (token("kept"), token("revoked"));
    let owner = sign_in(&server, TOKEN);
    let [stays, left, ends] = [&kept, &kept, &revoked].map(|t| sign_in(&server, t));
    let provided = "runix_session=opened-by-the-provider";
    // As a sign-in at the provider leaves it, with the settings of this server.
    let with = hex(&format!("{:?}", oidc("zoe@example.org")));
    postgres
        .psql(&format!(
            "INSERT INTO web_sessions (secret, who, opened_with, provider, until) VALUES
             ('\\x{}', '{{\"name\":\"zoe@example.org\",\"role\":\"developer\"}}', '\\x{with}', true,
              now() + interval '1 hour')",
            hex("opened-by-the-provider")
        ))
        .unwrap();
    let out = http()
        .post(format!("{server}/logout"))
        .header("Cookie", &left)
        .send_empty()
        .unwrap();
    assert_eq!(out.status(), 303);
    let gone = http()
        .delete(format!("{server}/api/v1/tokens/revoked"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(gone.status(), 200);
    // No cookie in the database, nor a token: their SHA-256.
    let dump = postgres
        .psql("SELECT string_agg(w::text, ' ') FROM web_sessions w")
        .unwrap();
    for cookie in [&owner, &stays] {
        let value = cookie.split_once('=').unwrap().1;
        assert!(
            !dump.contains(value) && dump.contains(&hex(value)),
            "{dump}"
        );
    }
    assert!(!dump.contains(&kept), "{dump}");
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // Another server on the same database: signed in still, but who signed out or whose
    // token was revoked.
    let (server, running) = open(TOKEN, "zoe@example.org");
    let now = [&owner, &stays, provided, &left, &ends].map(|c| opens(&server, c));
    assert_eq!(now, [true, true, true, false, false]);
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // Started with another token, and other people allowed at the provider: what was
    // opened with the former ones ends. So does one whose time is up.
    let (server, running) = open("another-token-0123456789", "ada@example.org");
    let now = [&owner, &stays, provided].map(|c| opens(&server, c));
    assert_eq!(now, [false, true, false]);
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));
    postgres
        .psql("UPDATE web_sessions SET until = now() - interval '1 second'")
        .unwrap();
    let (server, _running) = open(TOKEN, "zoe@example.org");
    assert!(!opens(&server, &stays));
    let _ = std::fs::remove_dir_all(&data);
}
