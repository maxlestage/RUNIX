//! What the database refuses is not done: the server says so and shows what was there
//! before; asked again, it does it, and another server on the same database says the same.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TOKEN: &str = "kept-test-token-0123456789";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

fn config(data: PathBuf) -> runix_api::Config {
    runix_api::Config {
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
        github: None,
        bucket: None,
    }
}

/// A server on the database at `url`: its address, and what stops it once dropped.
fn start(data: PathBuf, url: &str) -> (String, std::sync::mpsc::Sender<()>) {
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
            let app = runix_api::open(config(data), db).await.unwrap();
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

/// A request, whatever it answers: its status and its body, as JSON if it is.
fn ask(server: &str, method: &str, path: &str, body: Option<(&str, &[u8])>) -> (u16, Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let request = ureq::http::Request::builder()
        .method(method)
        .uri(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"));
    let mut answer = match body {
        Some((kind, bytes)) => agent.run(request.header("Content-Type", kind).body(bytes).unwrap()),
        None => agent.run(request.body(()).unwrap()),
    }
    .unwrap();
    let text = answer.body_mut().read_to_string().unwrap();
    (
        answer.status().as_u16(),
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn sent(server: &str, method: &str, path: &str, body: &Value) -> Value {
    let (code, answer) = ask(
        server,
        method,
        path,
        Some(("application/json", body.to_string().as_bytes())),
    );
    assert!(code < 300, "{method} {path}: {code} {answer}");
    answer
}

fn sha(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// A draft, in the database before any server.
async fn a_draft(url: &str) {
    let release = json!({
        "version": "1.0.0", "state": "draft", "simulated": false, "notes": "", "assets": [],
        "provenance": {
            "repository": "https://github.com/acme/app.git",
            "commit": "0123456789012345678901234567890123456789",
            "pipeline": 1, "pipeline_name": "app", "jobs": [], "outcome": "Passed",
        },
        "created_at": 1, "published_at": null,
    });
    let db = runix_db::Db::connect(url).await.unwrap();
    db.save_release(&serde_json::from_value(release).unwrap())
        .await
        .unwrap();
}

#[test]
fn what_the_database_refuses_is_not_done_and_is_done_when_asked_again() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(a_draft(&postgres.url));
    let data = std::env::temp_dir().join(format!("runix-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let (server, running) = start(data.clone(), &postgres.url);

    // A named token, an invitation, and two manifests, the tag at the first.
    sent(
        &server,
        "POST",
        "/api/v1/tokens",
        &json!({ "name": "ci", "role": "developer" }),
    );
    let invited = sent(
        &server,
        "POST",
        "/api/v1/invitations",
        &json!({ "role": "developer" }),
    );
    let invitation = format!(
        "/api/v1/invitations/{}",
        (invited["info"]["id"].as_str().or(invited["id"].as_str())).unwrap()
    );
    let configuration: &[u8] = br#"{"architecture":"amd64","os":"linux"}"#;
    let blob = format!("/v2/acme/app/blobs/uploads/?digest={}", sha(configuration));
    let (code, answer) = ask(
        &server,
        "POST",
        &blob,
        Some(("application/octet-stream", configuration)),
    );
    assert_eq!(code, 201, "{answer}");
    let manifest = |number: u8| {
        json!({
            "schemaVersion": 2, "mediaType": MANIFEST, "layers": [],
            "config": {
                "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": sha(configuration), "size": configuration.len(),
            },
            "annotations": { "number": number.to_string() },
        })
        .to_string()
    };
    let (one, two) = (manifest(1), manifest(2));
    let tag = "/v2/acme/app/manifests/stable";
    let (code, answer) = ask(&server, "PUT", tag, Some((MANIFEST, one.as_bytes())));
    assert_eq!(code, 201, "{answer}");

    let policies = json!({ "require_sbom": true, "block_vulnerabilities": "high" }).to_string();
    let whole = format!("/v2/acme/app/manifests/{}", sha(two.as_bytes()));
    let json = "application/json";
    type Body<'a> = Option<(&'a str, &'a [u8])>;
    // What is asked, the table that refuses it (which of its rows), and where it shows.
    let changes: [(&str, &str, Body, &str, String, &str); 8] = [
        (
            "POST",
            "/api/v1/releases/1.0.0/publish",
            None,
            "releases",
            "true".into(),
            "/api/v1/releases/1.0.0",
        ),
        (
            "POST",
            "/api/v1/releases/1.0.0/unpublish",
            None,
            "releases",
            "true".into(),
            "/api/v1/releases/1.0.0",
        ),
        (
            "DELETE",
            "/api/v1/tokens/ci",
            None,
            "tokens",
            "true".into(),
            "/api/v1/tokens",
        ),
        (
            "DELETE",
            &invitation,
            None,
            "invitations",
            "true".into(),
            "/api/v1/invitations",
        ),
        // Of the two, only the second is refused: none is changed.
        (
            "PUT",
            "/api/v1/policies",
            Some((json, policies.as_bytes())),
            "policies",
            "NEW.name = 'block_vulnerabilities'".into(),
            "/api/v1/policies",
        ),
        // The tag leaves the first manifest for the second one, which is refused.
        (
            "PUT",
            tag,
            Some((MANIFEST, two.as_bytes())),
            "images",
            format!("NEW.digest = '{}'", sha(two.as_bytes())),
            tag,
        ),
        (
            "DELETE",
            tag,
            None,
            "images",
            "true".into(),
            "/v2/acme/app/tags/list",
        ),
        ("DELETE", &whole, None, "images", "true".into(), &whole),
    ];
    let sql = |text: &str| postgres.psql(text).unwrap();
    sql("CREATE FUNCTION no() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$");
    let shown = |at: &str| ask(&server, "GET", at, None);
    let mut done = Vec::new();
    for (method, path, body, table, which, at) in &changes {
        let before = shown(at);
        let row = if which == "true" {
            "INSERT OR UPDATE OR DELETE"
        } else {
            "INSERT OR UPDATE"
        };
        sql(&format!(
            "CREATE TRIGGER no BEFORE {row} ON {table} FOR EACH ROW WHEN ({which})
             EXECUTE FUNCTION no()"
        ));
        let (code, answer) = ask(&server, method, path, *body);
        assert!(code >= 500, "{method} {path}: {code} {answer}");
        assert_eq!(shown(at), before, "{method} {path}, refused");
        sql(&format!("DROP TRIGGER no ON {table}"));
        let (code, answer) = ask(&server, method, path, *body);
        assert!(code < 300, "{method} {path}, again: {code} {answer}");
        assert_ne!(shown(at), before, "{method} {path}, done");
        done.push(*at);
    }
    // The code of an invitation gives its token when both can be kept, and not one of them.
    let invited = sent(
        &server,
        "POST",
        "/api/v1/invitations",
        &json!({ "role": "viewer" }),
    );
    let taken = json!({ "code": invited["code"], "name": "zoe" }).to_string();
    let accept = || {
        let path = "/api/v1/invitations/accept";
        ask(&server, "POST", path, Some((json, taken.as_bytes())))
    };
    sql("CREATE TRIGGER no BEFORE UPDATE ON invitations FOR EACH ROW EXECUTE FUNCTION no()");
    let (code, answer) = accept();
    assert!(code >= 500, "{code} {answer}");
    let kept = "SELECT count(*) FROM tokens WHERE name = 'zoe'";
    assert_eq!(sql(kept).trim(), "0");
    sql("DROP TRIGGER no ON invitations");
    let (code, answer) = accept();
    assert_eq!((code, sql(kept).trim()), (201, "1"), "{answer}");
    assert_eq!(accept().0, 401);

    let said: Vec<_> = done.iter().map(|at| shown(at)).collect();
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // Another server on the same database: the same of each.
    let (server, _running) = start(data.clone(), &postgres.url);
    for (at, said) in done.iter().zip(said) {
        assert_eq!(ask(&server, "GET", at, None), said, "{at}, after a restart");
    }
    let _ = std::fs::remove_dir_all(&data);
}
