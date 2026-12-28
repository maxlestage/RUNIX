//! Artifacts kept in a bucket of an S3-compatible object store (RustFS, in Docker): a
//! job's artifact reaches the bucket, is served again once the server's folder is
//! emptied, and a second server with a folder of its own already has it. And a bucket
//! that takes long (a small one of this test): the server answers the others meanwhile.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_artifacts::Bucket;
use runix_executor::Outcome;
use runix_runner::protocol::{self, PipelineView, Source, Submit, Task};

const TOKEN: &str = "bucket-test-token-0123456789";
const RUSTFS: &str = "rustfs/rustfs:1.0.7";
const KEY: &str = "runix-test-access";
const SECRET: &str = "runix-test-secret-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-bucket-api-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct RustFs(String);

impl Drop for RustFs {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.0])
            .output();
    }
}

/// An S3 server in Docker and a bucket created there.
fn rustfs() -> Result<(RustFs, Bucket), String> {
    let out = Command::new("docker")
        .args(["run", "--detach", "--rm", "--publish", "127.0.0.1::9000"])
        .args(["--env", &format!("RUSTFS_ACCESS_KEY={KEY}")])
        .args(["--env", &format!("RUSTFS_SECRET_KEY={SECRET}"), RUSTFS])
        .output()
        .map_err(|e| format!("docker: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let container = RustFs(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    let port = Command::new("docker")
        .args(["port", &container.0, "9000/tcp"])
        .output()
        .map_err(|e| e.to_string())?;
    let port = String::from_utf8_lossy(&port.stdout)
        .lines()
        .next()
        .and_then(|l| l.rsplit(':').next().map(str::to_owned))
        .ok_or("no port")?;
    let bucket = Bucket::new(
        &format!("http://127.0.0.1:{port}/artifacts"),
        "us-east-1",
        KEY,
        SECRET,
    )?;
    let started = Instant::now();
    while let Err(e) = bucket.create() {
        if started.elapsed() > Duration::from_secs(60) {
            return Err(format!("RustFS did not start: {e}"));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok((container, bucket))
}

fn start(data: PathBuf, bucket: Bucket) -> String {
    let cpus = std::thread::available_parallelism().map_or(2, usize::from);
    start_on(cpus, data, bucket)
}

/// A server on a machine of so many CPUs: as many threads answer.
fn start_on(cpus: usize, data: PathBuf, bucket: Bucket) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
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
        github: None,
        bucket: Some(bucket.into()),
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(cpus)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, runix_api::router(config)).await
            })
    });
    format!("http://{address}")
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn view(server: &str, id: u64) -> PipelineView {
    http()
        .get(format!("{server}{}", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

fn download(server: &str, path: &str) -> (u16, Vec<u8>) {
    let mut response = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_to_vec().unwrap(),
    )
}

#[test]
fn artifacts_are_kept_in_a_bucket_and_served_from_it() {
    let (_rustfs, bucket) = match rustfs() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("skipped: no S3 server in Docker here ({e})");
            return;
        }
    };
    let data = temp("data");
    let server = start(data.clone(), bucket.clone());

    let repo = temp("repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    let workflow = format!(
        r#"pipeline:
  name: release
  jobs:
    build:
      runner: {os}
      steps:
        - run: mkdir -p out && printf 'the binary\n' > out/app
        - artifact: {{ upload: out, name: build }}
"#
    );
    std::fs::write(repo.join(".runix/pipeline.yml"), &workflow).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "release"]);
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<protocol::Submitted>()
        .unwrap()
        .pipeline;

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let started = Instant::now();
    while view(&server, id).outcome.is_none() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let v = view(&server, id);
    assert_eq!(v.outcome, Some(Outcome::Passed), "{:?}", v.jobs[0].state);
    let app = v.jobs[0].artifacts[0].files[0].clone();

    // Received by the server: in the bucket too.
    assert_eq!(bucket.size(&app.sha256).unwrap(), Some(app.size));

    // The server's folder emptied (a new disk, another node): served from the bucket.
    std::fs::remove_dir_all(data.join("artifacts")).unwrap();
    let url = protocol::artifact_file(
        Task {
            pipeline: id,
            job: 0,
        },
        "build",
        "app",
    );
    assert_eq!(download(&server, &url), (200, b"the binary\n".to_vec()));
    // Damaged in the folder: fetched again, never served damaged.
    let cached = data
        .join("artifacts/blobs")
        .join(&app.sha256[..2])
        .join(&app.sha256);
    std::fs::write(&cached, b"tampered\n").unwrap();
    assert_eq!(download(&server, &url), (200, b"the binary\n".to_vec()));

    // A second server, with a folder of its own: an agent need not send it again.
    let other = start(temp("other"), bucket.clone());
    let registered: protocol::Registered = http()
        .post(format!("{other}{}", protocol::REGISTER))
        .send_json(protocol::Register {
            token: TOKEN.into(),
            name: "elsewhere".into(),
            capacity: 1,
            profile: runix_runner_agent::detect(&work),
            organisations: Vec::new(),
            projects: Vec::new(),
            secret: None,
        })
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let wanted = vec![app.sha256.clone(), "0".repeat(64)];
    let missing: Vec<String> = http()
        .post(format!("{other}/api/v1/agents/blobs/missing"))
        .header("Authorization", format!("Bearer {}", registered.secret))
        .send_json(&wanted)
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(missing, vec!["0".repeat(64)]);

    // The health of the server says so.
    let health: serde_json::Value = http()
        .get(format!("{server}/api/v1/health"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let checks = health["checks"].as_array().expect("checks");
    let store = checks
        .iter()
        .find(|c| c["service"] == "object storage")
        .unwrap_or_else(|| panic!("{health}"));
    assert_eq!(store["ok"], true, "{store}");
    assert!(
        store["detail"].as_str().unwrap().contains(&bucket.url()),
        "{store}"
    );

    // A crate published to the registry of the server: in the bucket too, and served
    // again once the folder of the registries is emptied, checked on the way.
    let package = temp("crate");
    std::fs::create_dir_all(package.join("src")).unwrap();
    std::fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"hello-bucket\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
         description = \"a crate\"\nlicense = \"MIT\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(package.join("src/lib.rs"), "pub fn hello() {}\n").unwrap();
    let packaged = Command::new("cargo")
        .args([
            "package",
            "--no-verify",
            "--allow-dirty",
            "--offline",
            "--quiet",
        ])
        .current_dir(&package)
        .output()
        .unwrap();
    assert!(packaged.status.success(), "{packaged:?}");
    let crate_file =
        std::fs::read(package.join("target/package/hello-bucket-0.1.0.crate")).unwrap();
    let meta = serde_json::to_vec(&serde_json::json!({ "name": "hello-bucket", "vers": "0.1.0" }))
        .unwrap();
    let mut body = (meta.len() as u32).to_le_bytes().to_vec();
    body.extend(meta);
    body.extend((crate_file.len() as u32).to_le_bytes());
    body.extend(&crate_file);
    let mut published = http()
        .put(format!("{server}/registry/cargo/api/v1/crates/new"))
        .header("Authorization", TOKEN)
        .send(&body[..])
        .unwrap();
    assert_eq!(
        published.status(),
        200,
        "{}",
        published.body_mut().read_to_string().unwrap()
    );
    let key = "registry/cargo/hello-bucket/0.1.0.crate";
    assert_eq!(
        bucket.object_size(key).unwrap(),
        Some(crate_file.len() as u64)
    );
    let crate_url = format!("{server}/registry/cargo/api/v1/crates/hello-bucket/0.1.0/download");
    let fetch = || {
        let mut response = http()
            .get(&crate_url)
            .header("Authorization", TOKEN)
            .call()
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response
            .body_mut()
            .with_config()
            .limit(1 << 24)
            .read_to_vec()
            .unwrap();
        (status, bytes)
    };
    std::fs::remove_dir_all(data.join("registry")).unwrap();
    assert_eq!(fetch(), (200, crate_file.clone()));
    let local = data.join("registry/cargo/hello-bucket/0.1.0.crate");
    assert_eq!(std::fs::read(&local).unwrap(), crate_file);
    std::fs::write(&local, b"tampered").unwrap();
    assert_eq!(fetch(), (200, crate_file.clone()));
    // Damaged in the bucket and gone from the folder: refused, never served.
    let damaged = package.join("damaged");
    std::fs::write(&damaged, b"not the crate").unwrap();
    bucket.put_object(key, &damaged).unwrap();
    std::fs::remove_file(&local).unwrap();
    let (status, said) = fetch();
    assert_eq!(status, 500);
    assert!(
        String::from_utf8_lossy(&said).contains("damaged in the bucket"),
        "{}",
        String::from_utf8_lossy(&said)
    );

    // An npm package too: its tarball in the bucket, served from it once the folder
    // is emptied, checked against the integrity it was published with.
    let npm_dir = temp("npm");
    std::fs::write(
        npm_dir.join("package.json"),
        r#"{ "name": "hello-bucket-npm", "version": "1.0.0", "main": "index.js" }"#,
    )
    .unwrap();
    std::fs::write(npm_dir.join("index.js"), "module.exports = 1;\n").unwrap();
    match Command::new("npm")
        .args(["pack", "--offline", "--silent"])
        .current_dir(&npm_dir)
        .output()
    {
        Ok(out) if out.status.success() => {
            use base64::Engine;
            let tarball = std::fs::read(npm_dir.join("hello-bucket-npm-1.0.0.tgz")).unwrap();
            let document = serde_json::json!({
                "name": "hello-bucket-npm",
                "versions": { "1.0.0": { "name": "hello-bucket-npm", "version": "1.0.0" } },
                "dist-tags": { "latest": "1.0.0" },
                "_attachments": { "hello-bucket-npm-1.0.0.tgz": {
                    "data": base64::engine::general_purpose::STANDARD.encode(&tarball),
                } },
            });
            let mut put = http()
                .put(format!("{server}/registry/npm/hello-bucket-npm"))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .send_json(&document)
                .unwrap();
            assert_eq!(
                put.status(),
                201,
                "{}",
                put.body_mut().read_to_string().unwrap()
            );
            let key = "registry/npm/hello-bucket-npm/hello-bucket-npm-1.0.0.tgz";
            assert_eq!(bucket.object_size(key).unwrap(), Some(tarball.len() as u64));
            std::fs::remove_dir_all(data.join("registry/npm")).unwrap();
            let url =
                format!("{server}/registry/npm/hello-bucket-npm/-/hello-bucket-npm-1.0.0.tgz");
            let get = || {
                let mut r = http()
                    .get(&url)
                    .header("Authorization", format!("Bearer {TOKEN}"))
                    .call()
                    .unwrap();
                (r.status().as_u16(), r.body_mut().read_to_vec().unwrap())
            };
            assert_eq!(get(), (200, tarball.clone()));
            // Damaged in the bucket and gone from the folder: refused.
            bucket.put_object(key, &damaged).unwrap();
            std::fs::remove_dir_all(data.join("registry/npm")).unwrap();
            assert_eq!(get().0, 500);
        }
        other => eprintln!("skipped the npm part: no npm here ({other:?})"),
    }

    // Files streamed in (the generic and Maven registries): in the bucket too, fetched
    // from it as a stream once the folder lacks them, checked before they are served.
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    for (path, key) in [
        (
            "generic/tools/1.0.0/tool.bin",
            "registry/generic/tools/1.0.0/tool.bin",
        ),
        (
            "maven/com/acme/app/1.0.0/app-1.0.0.jar",
            "registry/maven/com/acme/app/1.0.0/app-1.0.0.jar",
        ),
    ] {
        let url = format!("{server}/registry/{path}");
        let mut put = http()
            .put(&url)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send(&big[..])
            .unwrap();
        assert!(
            put.status().is_success(),
            "{path}: {} {}",
            put.status(),
            put.body_mut().read_to_string().unwrap()
        );
        assert_eq!(
            bucket.object_size(key).unwrap(),
            Some(big.len() as u64),
            "{path}"
        );
        let get = || {
            let mut r = http()
                .get(&url)
                .header("Authorization", format!("Bearer {TOKEN}"))
                .call()
                .unwrap();
            let status = r.status().as_u16();
            (
                status,
                r.body_mut()
                    .with_config()
                    .limit(1 << 24)
                    .read_to_vec()
                    .unwrap(),
            )
        };
        let local = data.join("registry").join(path);
        std::fs::remove_file(&local).unwrap();
        assert_eq!(get(), (200, big.clone()), "{path}");
        assert_eq!(std::fs::read(&local).unwrap(), big, "{path}");
        // Damaged in the folder: fetched again from the bucket, never served damaged.
        std::fs::write(&local, b"damaged on this disk").unwrap();
        assert_eq!(get(), (200, big.clone()), "{path}");
        assert_eq!(std::fs::read(&local).unwrap(), big, "{path}");
        bucket.put_object(key, &damaged).unwrap();
        std::fs::remove_file(&local).unwrap();
        assert_eq!(get().0, 500, "{path}");
        // Nothing damaged is left in the folder.
        assert!(!local.exists(), "{path}");
    }

    // An image of the container registry: its blob and its manifest in the bucket,
    // pulled again once the folder of the registry lacks them, checked first.
    let sha = |bytes: &[u8]| format!("sha256:{}", runix_artifacts::sha256_of_bytes(bytes));
    let config = br#"{"architecture":"amd64","os":"linux"}"#.to_vec();
    let config_digest = sha(&config);
    let pushed = http()
        .post(format!(
            "{server}/v2/acme/app/blobs/uploads/?digest={config_digest}"
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send(&config[..])
        .unwrap();
    assert_eq!(pushed.status(), 201);
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json", "digest": config_digest, "size": config.len() },
        "layers": [],
    })
    .to_string();
    let manifest_digest = sha(manifest.as_bytes());
    let mut tagged = http()
        .put(format!("{server}/v2/acme/app/manifests/1.0"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .content_type("application/vnd.oci.image.manifest.v1+json")
        .send(manifest.as_bytes())
        .unwrap();
    assert_eq!(
        tagged.status(),
        201,
        "{}",
        tagged.body_mut().read_to_string().unwrap()
    );
    for digest in [&config_digest, &manifest_digest] {
        let key = format!("registry/oci/blobs/sha256/{}", &digest[7..]);
        assert!(bucket.object_size(&key).unwrap().is_some(), "{key}");
    }
    std::fs::remove_dir_all(data.join("registry/oci/blobs")).unwrap();
    let pull = |path: &str| {
        let mut r = http()
            .get(format!("{server}/v2/acme/app/{path}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Accept", "application/vnd.oci.image.manifest.v1+json")
            .call()
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_vec().unwrap())
    };
    assert_eq!(pull("manifests/1.0"), (200, manifest.clone().into_bytes()));
    assert_eq!(
        pull(&format!("blobs/{config_digest}")),
        (200, config.clone())
    );
    // Damaged in the folder: fetched again from the bucket.
    let config_local = data.join(format!("registry/oci/blobs/sha256/{}", &config_digest[7..]));
    std::fs::write(&config_local, b"damaged on this disk").unwrap();
    assert_eq!(
        pull(&format!("blobs/{config_digest}")),
        (200, config.clone())
    );
    assert_eq!(std::fs::read(&config_local).unwrap(), config);
    // Damaged in the bucket and gone from the folder: refused, never served.
    let config_key = format!("registry/oci/blobs/sha256/{}", &config_digest[7..]);
    bucket.put_object(&config_key, &damaged).unwrap();
    std::fs::remove_dir_all(data.join("registry/oci/blobs")).unwrap();
    assert_eq!(pull(&format!("blobs/{config_digest}")).0, 500);

    // What was asked of the bucket, in the metrics: every operation, the bytes both ways.
    let metrics = http()
        .get(format!("{server}/metrics"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    let value = |line: &str| -> u64 {
        metrics
            .lines()
            .find_map(|l| l.strip_prefix(line)?.trim().parse().ok())
            .unwrap_or_else(|| panic!("no {line} in\n{metrics}"))
    };
    for (operation, result) in [
        ("put", "ok"),
        ("get", "ok"),
        ("head", "ok"),
        ("head", "missing"),
        ("check", "ok"),
    ] {
        let line = format!(
            "runix_object_storage_requests_total{{operation=\"{operation}\",result=\"{result}\"}}"
        );
        assert!(value(&line) > 0, "{line}");
    }
    // At least the files sent and pulled back above.
    assert!(value("runix_object_storage_bytes_total{direction=\"sent\"}") >= 2 * big.len() as u64);
    assert!(
        value("runix_object_storage_bytes_total{direction=\"received\"}") >= 2 * big.len() as u64
    );

    for dir in [data, repo, work, package, npm_dir, temp("other")] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A bucket that has nothing, and that takes `slow` to say it has a file sent to it;
/// true once one came.
fn slow_bucket(slow: Duration) -> (Bucket, Arc<AtomicBool>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/artifacts", listener.local_addr().unwrap());
    let came = Arc::new(AtomicBool::new(false));
    let seen = came.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut stream = BufReader::new(stream);
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                let _ = stream.read_exact(&mut vec![0; length]);
                let status = if head.starts_with("PUT") {
                    seen.store(true, Ordering::Relaxed);
                    std::thread::sleep(slow);
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let _ = write!(
                    stream.get_mut(),
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            });
        }
    });
    (Bucket::new(&url, "us-east-1", KEY, SECRET).unwrap(), came)
}

#[test]
fn the_agents_are_answered_while_a_file_goes_to_the_bucket() {
    let slow = Duration::from_secs(4);
    let (bucket, came) = slow_bucket(slow);
    let dir = temp("slow");
    // One thread for everybody.
    let server = start_on(1, dir.join("data"), bucket);
    let mut agent = runix_runner::Client::new(&server);
    agent
        .register(&protocol::Register {
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            profile: runix_runner_agent::detect(&dir),
            organisations: Vec::new(),
            projects: Vec::new(),
            secret: None,
        })
        .unwrap();
    let file = dir.join("app");
    std::fs::write(&file, "built").unwrap();
    let sending = {
        let (agent, file) = (agent.clone(), file.clone());
        std::thread::spawn(move || agent.upload(&runix_artifacts::sha256_of_bytes(b"built"), &file))
    };
    let began = Instant::now();
    while !came.load(Ordering::Relaxed) {
        assert!(began.elapsed() < Duration::from_secs(30), "never sent");
        std::thread::sleep(Duration::from_millis(10));
    }
    for _ in 0..5 {
        let asked = Instant::now();
        agent.heartbeat(Vec::new(), None).unwrap();
        assert!(
            asked.elapsed() < slow / 2,
            "answered after {:?}",
            asked.elapsed()
        );
    }
    assert!(!sending.is_finished(), "the bucket has it already");
    assert_eq!(sending.join().unwrap().unwrap(), 5);
    let _ = std::fs::remove_dir_all(&dir);
}
