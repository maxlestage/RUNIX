//! A phone is told by the push service of its browser: here one of the test, that reads
//! what it is sent as the browser would.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdsa::signature::Verifier;
use p256::{PublicKey, SecretKey};
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "devices-test-token-0123456789";

/// What came for a device: its name, the headers and the body.
type Came = (String, HeaderMap, Vec<u8>);

#[derive(Clone, Default)]
struct Service {
    came: Arc<Mutex<Vec<Came>>>,
    /// What it answers next, before it takes them again.
    answers: Arc<Mutex<Vec<u16>>>,
}

/// A push service, and where it is.
fn service() -> (String, Service) {
    let service = Service::default();
    let app = axum::Router::new()
        .route(
            "/push/{device}",
            axum::routing::post(
                |State(s): State<Service>,
                 AxumPath(device): AxumPath<String>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    let mut answers = s.answers.lock().unwrap();
                    if !answers.is_empty() {
                        return StatusCode::from_u16(answers.remove(0)).unwrap();
                    }
                    s.came
                        .lock()
                        .unwrap()
                        .push((device, headers, body.to_vec()));
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(service.clone());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        })
    });
    (address, service)
}

/// The browser of a phone: its address, and the keys it keeps.
struct Phone {
    name: String,
    endpoint: String,
    key: SecretKey,
    auth: [u8; 16],
}

fn uncompressed(key: &PublicKey) -> Vec<u8> {
    p256::Sec1Point::from(key).as_bytes().to_vec()
}

impl Phone {
    fn new(service: &str, name: &str, seed: u8) -> Phone {
        Phone {
            name: name.to_owned(),
            endpoint: format!("{service}/push/{name}"),
            key: SecretKey::from_slice(&[seed; 32]).unwrap(),
            auth: [seed; 16],
        }
    }

    fn subscription(&self) -> Value {
        json!({ "endpoint": self.endpoint, "expirationTime": null, "keys": {
            "p256dh": URL_SAFE_NO_PAD.encode(uncompressed(&self.key.public_key())),
            "auth": URL_SAFE_NO_PAD.encode(self.auth),
        } })
    }

    /// Reads a message as RFC 8291 has a browser do it.
    fn read(&self, body: &[u8]) -> Value {
        let (salt, rest) = body.split_at(16);
        assert_eq!(rest[..5], [0, 0, 16, 0, 65]);
        let (theirs, sealed) = rest[5..].split_at(65);
        let shared = (self.key).diffie_hellman(&PublicKey::from_sec1_bytes(theirs).unwrap());
        let ours = uncompressed(&self.key.public_key());
        let mut secret = [0; 32];
        Hkdf::<Sha256>::new(Some(&self.auth), shared.raw_secret_bytes())
            .expand(
                &[b"WebPush: info\0", &ours[..], theirs].concat(),
                &mut secret,
            )
            .unwrap();
        let from = Hkdf::<Sha256>::new(Some(salt), &secret);
        let (mut key, mut nonce) = ([0; 16], [0; 12]);
        from.expand(b"Content-Encoding: aes128gcm\0", &mut key)
            .unwrap();
        from.expand(b"Content-Encoding: nonce\0", &mut nonce)
            .unwrap();
        let mut said = Aes128Gcm::new_from_slice(&key)
            .unwrap()
            .decrypt(&Nonce::from(nonce), sealed)
            .unwrap();
        assert_eq!(said.pop(), Some(2));
        serde_json::from_slice(&said).unwrap()
    }

    /// What it was told, once there are `count` messages.
    fn told(&self, service: &Service, count: usize) -> Vec<Value> {
        let begun = Instant::now();
        loop {
            let came = service.came.lock().unwrap();
            let mine: Vec<Value> = (came.iter())
                .filter(|(device, _, _)| *device == self.name)
                .map(|(_, _, body)| self.read(body))
                .collect();
            if mine.len() >= count {
                assert_eq!(mine.len(), count, "{mine:?}");
                return mine;
            }
            drop(came);
            assert!(
                begun.elapsed() < Duration::from_secs(60),
                "{}: {mine:?}",
                self.name
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn config(data: &Path, service: &str) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: data.to_owned(),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::settings(&format!("push_services: ['{service}']")).unwrap(),
        oidc: None,
        github: None,
        bucket: None,
    }
}

/// A server, on a database if there is one: its address, and what stops it once dropped.
fn start(config: runix_api::Config, url: Option<&str>) -> (String, std::sync::mpsc::Sender<()>) {
    let url = url.map(str::to_owned);
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let app = match url {
                Some(url) => {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config, db).await.unwrap()
                }
                None => runix_api::router(config),
            };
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

fn sign_in(server: &str, token: &str) -> String {
    let answer = http()
        .post(format!("{server}/login"))
        .send_form([("token", token)])
        .unwrap();
    assert_eq!(answer.status(), 303);
    let set = answer.headers()["set-cookie"].to_str().unwrap();
    set.split(';').next().unwrap().to_owned()
}

/// What the script of the page asks: the status, and the answer.
fn ask(server: &str, cookie: &str, body: &Value) -> (u16, Value) {
    let mut answer = http()
        .post(format!("{server}/notifications/devices"))
        .header("Cookie", cookie)
        .header(
            "User-Agent",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/605.1.15",
        )
        .send_json(body)
        .unwrap();
    (
        answer.status().as_u16(),
        answer.body_mut().read_json().unwrap_or_default(),
    )
}

fn page(server: &str, cookie: &str) -> (String, String) {
    let mut answer = http()
        .get(format!("{server}/notifications"))
        .header("Cookie", cookie)
        .call()
        .unwrap();
    let policy = answer.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    (answer.body_mut().read_to_string().unwrap(), policy)
}

fn token(server: &str, name: &str, projects: &[&str]) -> String {
    let made: Value = http()
        .post(format!("{server}/api/v1/tokens"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(json!({ "name": name, "role": "viewer", "projects": projects }))
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    made["token"].as_str().unwrap().to_owned()
}

/// A pipeline of that project whose only job waits for an approval.
fn waits(server: &str, project: &str) -> u64 {
    let plan = "pipeline:\n  name: app\n  jobs:\n    ship:\n      runner: linux\n      manual: true\n      steps:\n        - run: 'true'\n";
    let mut answer = http()
        .post(format!("{server}/api/v1/pipelines"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(json!({ "workflow": plan, "source": {
            "repository": format!("https://git.example.org/{project}.git"), "revision": "a".repeat(40) } }))
        .unwrap();
    let said: Value = answer.body_mut().read_json().unwrap();
    said["pipeline"]
        .as_u64()
        .unwrap_or_else(|| panic!("{said}"))
}

fn and(mut one: Value, other: Value) -> Value {
    let more = other.as_object().unwrap().clone();
    one.as_object_mut().unwrap().extend(more);
    one
}

#[test]
fn a_phone_is_told_what_its_owner_may_see() {
    let data = std::env::temp_dir().join(format!("runix-devices-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let (at, service) = service();
    let (server, _running) = start(config(&data, &at), None);
    let admin = sign_in(&server, TOKEN);

    // The page: one script, from this server, and no phone yet.
    let (html, policy) = page(&server, &admin);
    assert!(policy.contains("script-src 'self';"), "{policy}");
    assert!(!html.contains("Your devices"), "{html}");
    let key = html.split("data-key=\"").nth(1).unwrap();
    let key = key.split('"').next().unwrap().to_owned();
    for (path, kind) in [
        ("/device.js", "text/javascript"),
        ("/worker.js", "text/javascript"),
        ("/manifest.webmanifest", "application/manifest+json"),
        ("/icons/icon-192.png", "image/png"),
        ("/icons/apple-touch-icon.png", "image/png"),
    ] {
        let answer = http().get(format!("{server}{path}")).call().unwrap();
        assert_eq!(answer.status(), 200, "{path}");
        let said = answer.headers()["content-type"].to_str().unwrap();
        assert!(said.starts_with(kind), "{path}: {said}");
    }

    // Refused: signed out, another address than a push service, of nothing.
    let mine = Phone::new(&at, "mine", 1);
    let wanted = json!({ "events": ["approval", "nothing"] });
    assert_eq!(
        ask(&server, "", &and(mine.subscription(), wanted.clone())).0,
        303
    );
    let inside = Phone::new("http://127.0.0.1:1", "x", 1);
    let (code, said) = ask(&server, &admin, &and(inside.subscription(), wanted.clone()));
    assert_eq!(code, 400, "{said}");
    assert_eq!(ask(&server, &admin, &mine.subscription()).0, 400);
    let again = and(mine.subscription(), json!({ "again": true }));
    assert_eq!(ask(&server, &admin, &again).0, 404);

    // Told at once that it is told, by the server its browser knows.
    let (code, said) = ask(&server, &admin, &and(mine.subscription(), wanted));
    assert_eq!(
        (code, &said["events"]),
        (200, &json!(["approval"])),
        "{said}"
    );
    let hello = &mine.told(&service, 1)[0];
    assert_eq!(hello["title"], "RUNIX tells this device");
    let headers = service.came.lock().unwrap()[0].1.clone();
    assert_eq!(headers["content-encoding"], "aes128gcm");
    assert_eq!(headers["ttl"], "86400");
    let said = headers["authorization"].to_str().unwrap();
    let (signed, by) = (said.strip_prefix("vapid t=").unwrap())
        .split_once(", k=")
        .unwrap();
    assert_eq!(by, key);
    let (claims, signature) = signed.rsplit_once('.').unwrap();
    let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
    p256::ecdsa::VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(by).unwrap())
        .unwrap()
        .verify(
            claims.as_bytes(),
            &p256::ecdsa::Signature::from_slice(&signature).unwrap(),
        )
        .unwrap();

    // Two others, one limited to a project; each is told what it may see.
    let (zoe, sam) = (
        token(&server, "zoe", &["acme/app"]),
        token(&server, "sam", &[]),
    );
    let phone = |name: &str, seed: u8, token: &str| {
        let phone = Phone::new(&at, name, seed);
        let cookie = sign_in(&server, token);
        let wanted = json!({ "events": ["approval", "cancelled"] });
        let (code, said) = ask(&server, &cookie, &and(phone.subscription(), wanted));
        assert_eq!(code, 200, "{said}");
        phone.told(&service, 1);
        (phone, cookie)
    };
    let (zoes, zoe_is) = phone("zoes", 2, &zoe);
    let (sams, sam_is) = phone("sams", 3, &sam);
    let first = waits(&server, "acme/app");
    mine.told(&service, 2);
    waits(&server, "acme/other");
    let said = mine.told(&service, 3);
    assert_eq!(said[1]["path"], format!("/pipelines/{first}"));
    assert_eq!(
        said[1]["title"],
        format!("app #{first}: ship waits for an approval")
    );
    assert_eq!(sams.told(&service, 3).len(), 3);
    assert_eq!(zoes.told(&service, 2)[1], said[1]);

    // Its owner sees it on the page, others do not, nor forget it.
    let (html, _) = page(&server, &zoe_is);
    assert!(html.contains("Safari on iPhone"), "{html}");
    assert_eq!(html.matches("devices/forget").count(), 1);
    let id = html.split("name=\"id\" value=\"").nth(1).unwrap();
    let id = id.split('"').next().unwrap();
    let forget = |cookie: &str| {
        let answer = http()
            .post(format!("{server}/notifications/devices/forget"))
            .header("Cookie", cookie)
            .send_form([("id", id)])
            .unwrap();
        assert_eq!(answer.status(), 303);
        page(&server, &zoe_is).0.contains("Safari on iPhone")
    };
    assert!(forget(&sam_is));
    assert!(!forget(&zoe_is));

    // Whoever signs in on the same browser has it to themselves; signed out, or their
    // token revoked, they are not told there any more.
    let (code, said) = ask(
        &server,
        &admin,
        &and(sams.subscription(), json!({ "again": true })),
    );
    assert_eq!(
        (code, &said["events"]),
        (200, &json!(["cancelled", "approval"]))
    );
    assert!(!page(&server, &sam_is).0.contains("Your devices"));
    assert_eq!(page(&server, &admin).0.matches("devices/forget").count(), 2);
    // Signed out later, by another session of the same browser, which says what device it is.
    let asked = http()
        .post(format!("{server}/notifications/devices"))
        .header("Cookie", sign_in(&server, TOKEN))
        .send_json(and(sams.subscription(), json!({ "again": true })))
        .unwrap();
    assert_eq!(asked.status(), 200);
    let device = asked.headers()["set-cookie"].to_str().unwrap();
    assert!(device.ends_with("; HttpOnly; SameSite=Strict; Path=/logout; Max-Age=31536000"));
    let device = device.split(';').next().unwrap();
    let out = http()
        .post(format!("{server}/logout"))
        .header("Cookie", format!("{}; {device}", sign_in(&server, TOKEN)))
        .send_empty()
        .unwrap();
    assert_eq!(out.headers()["clear-site-data"], "\"storage\"");
    assert_eq!(page(&server, &admin).0.matches("devices/forget").count(), 1);
    let (_, zoe_is) = phone("zoes-other", 4, &zoe);
    assert!(page(&server, &zoe_is).0.contains("Your devices"));
    let revoked = http()
        .delete(format!("{server}/api/v1/tokens/zoe"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert!(revoked.status().is_success(), "{revoked:?}");

    // A service that is down is asked again; one that says the browser is no more is not.
    *service.answers.lock().unwrap() = vec![503];
    waits(&server, "acme/app");
    assert_eq!(mine.told(&service, 4).len(), 4);
    *service.answers.lock().unwrap() = vec![410];
    waits(&server, "acme/app");
    let begun = Instant::now();
    while page(&server, &admin).0.contains("Your devices") {
        assert!(begun.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(50));
    }
    waits(&server, "acme/app");
    std::thread::sleep(Duration::from_millis(500));
    // Nobody else was told of anything since.
    assert_eq!(mine.told(&service, 4).len(), 4);
    assert_eq!(sams.told(&service, 3).len(), 3);
    assert_eq!(zoes.told(&service, 2).len(), 2);
    let metrics = http()
        .get(format!("{server}/metrics"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    for line in [
        "runix_devices 0",
        "runix_device_messages_total{result=\"lost\"} 1",
        "runix_device_messages_total{result=\"again\"} 1",
        "runix_device_messages_waiting 0",
    ] {
        assert!(metrics.contains(line), "{line}");
    }
    let _ = std::fs::remove_dir_all(&data);
}

/// The server started again tells the phones it told.
#[test]
fn a_phone_is_told_by_the_next_server_too() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let data = std::env::temp_dir().join(format!("runix-devices-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let (at, service) = service();
    let phone = Phone::new(&at, "phone", 5);
    let (server, running) = start(config(&data, &at), Some(&postgres.url));
    let cookie = sign_in(&server, TOKEN);
    let wanted = json!({ "events": ["approval"] });
    assert_eq!(
        ask(&server, &cookie, &and(phone.subscription(), wanted)).0,
        200
    );
    phone.told(&service, 1);
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    let (server, running) = start(config(&data, &at), Some(&postgres.url));
    waits(&server, "acme/app");
    phone.told(&service, 2);
    // Signed out just before it stops: it is told no more by the next one either.
    let other = Phone::new(&at, "other", 6);
    let leaves = sign_in(&server, TOKEN);
    let wanted = json!({ "events": ["approval"] });
    assert_eq!(
        ask(&server, &leaves, &and(other.subscription(), wanted)).0,
        200
    );
    let forgotten = |server: &str| page(server, &cookie).0.matches("devices/forget").count();
    assert_eq!(forgotten(&server), 2);
    let out = http()
        .post(format!("{server}/logout"))
        .header("Cookie", &leaves)
        .send_empty()
        .unwrap();
    assert_eq!(out.status(), 303);
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));
    let (server, running) = start(config(&data, &at), Some(&postgres.url));
    assert_eq!(forgotten(&server), 1);
    drop(running);
    std::thread::sleep(Duration::from_millis(1_300));

    // One with another key is not one its browser takes anything from.
    std::fs::remove_file(data.join("signing.key")).unwrap();
    let (server, _running) = start(config(&data, &at), Some(&postgres.url));
    assert!(!page(&server, &cookie).0.contains("Your devices"));
    let _ = std::fs::remove_dir_all(&data);
}

/// The page a link, or a notification, opens is there once signed in.
#[test]
fn signing_in_leads_to_the_page_that_was_wanted() {
    let data = std::env::temp_dir().join(format!("runix-wanted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let (server, _running) = start(config(&data, "http://127.0.0.1:1"), None);
    let wanted = |path: &str| {
        let answer = http().get(format!("{server}{path}")).call().unwrap();
        assert_eq!(answer.status(), 303, "{path}");
        assert_eq!(answer.headers()["location"], "/login");
        (answer.headers().get("set-cookie"))
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned())
    };
    let lands = |cookie: &str| {
        let answer = http()
            .post(format!("{server}/login"))
            .header("Cookie", cookie)
            .send_form([("token", TOKEN)])
            .unwrap();
        answer.headers()["location"].to_str().unwrap().to_owned()
    };
    let kept = wanted("/notifications?event=approval").unwrap();
    assert_eq!(lands(&kept), "/notifications?event=approval");
    assert_eq!(wanted("/"), None);
    assert_eq!(lands(""), "/");
    // Not elsewhere, whoever wrote the cookie.
    for bad in [
        "//example.org",
        "https://example.org",
        "/\\example.org",
        "x",
    ] {
        assert_eq!(lands(&format!("runix_wanted={bad}")), "/", "{bad}");
    }
    let _ = std::fs::remove_dir_all(&data);
}
