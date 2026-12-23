//! The container registry against the official client: `docker login`, `docker push`
//! and `docker pull` with a real server, the refusals (a viewer pushing, a blob that is
//! not its digest, a manifest without its blobs, no credentials), and the images kept
//! across a restart on PostgreSQL. Skipped where Docker is not available.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const OWNER: &str = "oci-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-oci-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(data: PathBuf) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![OWNER.to_owned()],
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

/// Serves what `app` makes; its address, `127.0.0.1:PORT`.
fn serve(app: impl FnOnce() -> axum::Router + Send + 'static) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let app = app();
                ready.send(()).unwrap();
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, app).await
            })
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    address
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

fn docker_here() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `docker ARGS` with the configuration (the logins) in `config`.
fn docker(config: &Path, args: &[&str], input: Option<&str>) -> (bool, String) {
    let mut child = Command::new("docker")
        .arg("--config")
        .arg(config)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(text) = input {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    } else {
        drop(child.stdin.take());
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn sha(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

#[test]
fn docker_pushes_and_pulls_with_the_registry() {
    if !docker_here() {
        eprintln!("skipped: no Docker here");
        return;
    }
    let root = temp("docker");
    let data = root.join("data");
    let registry = serve(move || runix_api::router(config(data)));
    let server = format!("http://{registry}");
    let viewer = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {OWNER}"))
        .send_json(json!({ "name": "dashboard", "role": "viewer" }))
        .unwrap()
        .body_mut()
        .read_json::<Value>()
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Without credentials: asked for them, as Docker expects.
    let asked = http().get(format!("{server}/v2/")).call().unwrap();
    assert_eq!(asked.status(), 401);
    assert_eq!(asked.headers()["www-authenticate"], "Basic realm=\"RUNIX\"");

    let owner_config = root.join("owner");
    let (ok, said) = docker(
        &owner_config,
        &["login", &registry, "-u", "ci", "--password-stdin"],
        Some(OWNER),
    );
    assert!(ok, "{said}");
    assert!(said.contains("Login Succeeded"), "{said}");
    let (ok, _) = docker(
        &root.join("nobody"),
        &["login", &registry, "-u", "ci", "--password-stdin"],
        Some("not-a-token"),
    );
    assert!(!ok);

    // An image made here, without the network: one file.
    let files = root.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let text = format!("hello from the RUNIX registry {}\n", std::process::id());
    std::fs::write(files.join("hello.txt"), &text).unwrap();
    let tarball = root.join("image.tar");
    let made = Command::new("tar")
        .arg("-cf")
        .arg(&tarball)
        .arg("-C")
        .arg(&files)
        .arg("hello.txt")
        .status()
        .unwrap();
    assert!(made.success());
    let repository = format!("team/hello-{}", std::process::id());
    let image = format!("{registry}/{repository}:1.0");
    let (ok, said) = docker(
        &owner_config,
        &["import", tarball.to_str().unwrap(), &image],
        None,
    );
    assert!(ok, "{said}");

    let (ok, said) = docker(&owner_config, &["push", &image], None);
    assert!(ok, "{said}");
    let pushed_digest = said
        .split_whitespace()
        .find(|w| w.starts_with("sha256:") && w.len() == 71)
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no digest in {said}"));

    // Gone from here, pulled back from the registry, the same file in it.
    let (ok, said) = docker(&owner_config, &["image", "rm", &image], None);
    assert!(ok, "{said}");
    let viewer_config = root.join("viewer");
    let (ok, said) = docker(
        &viewer_config,
        &["login", &registry, "-u", "dashboard", "--password-stdin"],
        Some(&viewer),
    );
    assert!(ok, "{said}");
    let (ok, said) = docker(&viewer_config, &["pull", &image], None);
    assert!(ok, "{said}");
    assert!(said.contains(&pushed_digest), "{said}");
    let container = format!("runix-oci-{}", std::process::id());
    let (ok, said) = docker(
        &viewer_config,
        &["create", "--name", &container, &image, "/nothing"],
        None,
    );
    assert!(ok, "{said}");
    let out = root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let (ok, said) = docker(
        &viewer_config,
        &[
            "cp",
            &format!("{container}:/hello.txt"),
            out.to_str().unwrap(),
        ],
        None,
    );
    let _ = docker(&viewer_config, &["rm", &container], None);
    assert!(ok, "{said}");
    assert_eq!(
        std::fs::read_to_string(out.join("hello.txt")).unwrap(),
        text
    );

    // A viewer pulls, and may not push.
    let second = format!("{registry}/{repository}:2.0");
    let (ok, said) = docker(&viewer_config, &["tag", &image, &second], None);
    assert!(ok, "{said}");
    let (ok, said) = docker(&viewer_config, &["push", &second], None);
    assert!(!ok, "{said}");
    assert!(said.contains("release"), "{said}");
    let _ = docker(&owner_config, &["image", "rm", &image, &second], None);

    // The registry, as its API says.
    let get = |path: &str| {
        let mut r = http()
            .get(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {OWNER}"))
            .call()
            .unwrap();
        let status = r.status().as_u16();
        let digest = r
            .headers()
            .get("docker-content-digest")
            .map(|v| v.to_str().unwrap().to_owned());
        (
            status,
            digest,
            r.body_mut().read_to_string().unwrap_or_default(),
        )
    };
    let (status, _, tags) = get(&format!("/v2/{repository}/tags/list"));
    assert_eq!(status, 200, "{tags}");
    assert_eq!(
        serde_json::from_str::<Value>(&tags).unwrap(),
        json!({ "name": repository, "tags": ["1.0"] })
    );
    let (_, _, catalog) = get("/v2/_catalog");
    assert!(catalog.contains(&repository), "{catalog}");
    let (status, digest, manifest) = get(&format!("/v2/{repository}/manifests/1.0"));
    assert_eq!(status, 200);
    assert_eq!(digest.as_deref(), Some(pushed_digest.as_str()));
    assert_eq!(sha(manifest.as_bytes()), pushed_digest);

    // A blob that is not what its digest says; a manifest whose blob was never pushed.
    let wrong = format!("sha256:{}", "0".repeat(64));
    let r = http()
        .post(format!(
            "{server}/v2/{repository}/blobs/uploads/?digest={wrong}"
        ))
        .header("Authorization", format!("Bearer {OWNER}"))
        .send("not this".as_bytes())
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = http()
        .put(format!("{server}/v2/{repository}/manifests/broken"))
        .header("Authorization", format!("Bearer {OWNER}"))
        .content_type("application/vnd.oci.image.manifest.v1+json")
        .send(
            json!({ "schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
                    "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": wrong, "size": 2 },
                    "layers": [] })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(r.status(), 400);
    let said = r.into_body().read_to_string().unwrap();
    assert!(said.contains("MANIFEST_BLOB_UNKNOWN"), "{said}");

    // The audit trail says who pushed what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=500", protocol::AUDIT))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |actor: &str, object: String, status: u16| {
        trail.iter().any(|e| {
            e.action == "image.push"
                && e.actor.starts_with(actor)
                && e.object.as_deref() == Some(object.as_str())
                && e.status == status
        })
    };
    assert!(
        seen("token:", format!("image {repository}:1.0"), 201),
        "{trail:#?}"
    );
    assert!(
        seen("token:dashboard", format!("image {repository}:2.0"), 403),
        "{trail:#?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Pushes a blob in chunks (POST, PATCH, PUT) and a manifest that uses it, by HTTP.
fn push_by_hand(server: &str, repository: &str) -> (String, String) {
    let auth = format!("Bearer {OWNER}");
    let layer = b"a layer, sent in two pieces".to_vec();
    let layer_digest = sha(&layer);
    let started = http()
        .post(format!("{server}/v2/{repository}/blobs/uploads/"))
        .header("Authorization", &auth)
        .send_empty()
        .unwrap();
    assert_eq!(started.status(), 202);
    let mut at = started.headers()["location"].to_str().unwrap().to_owned();
    for piece in [&layer[..10], &layer[10..]] {
        let r = http()
            .patch(format!("{server}{at}"))
            .header("Authorization", &auth)
            .send(piece)
            .unwrap();
        assert_eq!(r.status(), 202);
        at = r.headers()["location"].to_str().unwrap().to_owned();
    }
    let r = http()
        .put(format!("{server}{at}?digest={layer_digest}"))
        .header("Authorization", &auth)
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 201);
    // The configuration, in one piece.
    let config =
        br#"{"architecture":"amd64","os":"linux","rootfs":{"type":"layers","diff_ids":[]}}"#;
    let config_digest = sha(config);
    let r = http()
        .post(format!(
            "{server}/v2/{repository}/blobs/uploads/?digest={config_digest}"
        ))
        .header("Authorization", &auth)
        .send(&config[..])
        .unwrap();
    assert_eq!(r.status(), 201);
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": config_digest, "size": config.len() },
        "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar", "digest": layer_digest, "size": layer.len() }],
    })
    .to_string();
    let r = http()
        .put(format!("{server}/v2/{repository}/manifests/stable"))
        .header("Authorization", &auth)
        .content_type("application/vnd.oci.image.manifest.v1+json")
        .send(manifest.as_bytes())
        .unwrap();
    assert_eq!(r.status(), 201);
    let digest = r.headers()["docker-content-digest"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(digest, sha(manifest.as_bytes()));
    (digest, layer_digest)
}

#[test]
fn chunks_tags_deletions_and_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let root = temp("restart");
    let on_db = || {
        let url = postgres.url.clone();
        let data = root.join("data");
        let address = serve(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config(data), db).await.unwrap()
                })
            })
        });
        format!("http://{address}")
    };
    let first = on_db();
    let (digest, layer) = push_by_hand(&first, "apps/web");
    let auth = format!("Bearer {OWNER}");

    let second = on_db();
    let r = http()
        .get(format!("{second}/v2/apps/web/manifests/stable"))
        .header("Authorization", &auth)
        .header("Accept", "application/vnd.oci.image.manifest.v1+json")
        .call()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["content-type"],
        "application/vnd.oci.image.manifest.v1+json"
    );
    assert_eq!(r.headers()["docker-content-digest"], digest.as_str());
    let mut blob = http()
        .get(format!("{second}/v2/apps/web/blobs/{layer}"))
        .header("Authorization", &auth)
        .call()
        .unwrap();
    assert_eq!(
        blob.body_mut().read_to_string().unwrap(),
        "a layer, sent in two pieces"
    );
    let head = http()
        .head(format!("{second}/v2/apps/web/blobs/{layer}"))
        .header("Authorization", &auth)
        .call()
        .unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()["content-length"], "27");

    // The tag removed, then the manifest: the repository is empty.
    let delete = |what: &str| {
        http()
            .delete(format!("{second}/v2/apps/web/manifests/{what}"))
            .header("Authorization", &auth)
            .call()
            .unwrap()
            .status()
    };
    assert_eq!(delete("stable"), 202);
    let mut tags = http()
        .get(format!("{second}/v2/apps/web/tags/list"))
        .header("Authorization", &auth)
        .call()
        .unwrap();
    assert_eq!(
        tags.body_mut().read_json::<Value>().unwrap()["tags"],
        json!([])
    );
    assert_eq!(delete(&digest), 202);
    assert_eq!(delete(&digest), 404);
    let third = on_db();
    let r = http()
        .get(format!("{third}/v2/apps/web/tags/list"))
        .header("Authorization", &auth)
        .call()
        .unwrap();
    assert_eq!(r.status(), 404);
    let _ = std::fs::remove_dir_all(&root);
}

/// A blob nobody has is not there; one whose place does not answer may be.
#[test]
fn a_blob_whose_place_does_not_answer_is_not_said_to_be_missing() {
    let digest = format!("sha256:{}", "0".repeat(64));
    let ask = |bucket| {
        let mut config = config(temp(if bucket { "away" } else { "none" }));
        if bucket {
            // Nobody listens there.
            let url = "http://127.0.0.1:1/images";
            config.bucket = Some(
                runix_artifacts::Bucket::new(url, "us-east-1", "key", "secret")
                    .unwrap()
                    .into(),
            );
        }
        let server = serve(move || runix_api::router(config));
        let mut answer = http()
            .get(format!("http://{server}/v2/acme/app/blobs/{digest}"))
            .header("Authorization", format!("Bearer {OWNER}"))
            .call()
            .unwrap();
        (
            answer.status().as_u16(),
            answer.headers().contains_key("retry-after"),
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    let (status, _, said) = ask(false);
    assert!(status == 404 && said.contains("BLOB_UNKNOWN"), "{said}");
    let (status, again, said) = ask(true);
    assert!(
        status == 503 && again && said.contains("cannot be read now"),
        "{said}"
    );
}
