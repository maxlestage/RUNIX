//! A server whose files are kept in a bucket and in a replica of it, two real
//! S3-compatible servers (RustFS, in Docker): one stopped while a job uploads and
//! another downloads, one that missed files and deletions, and copies damaged in each
//! place, found by a check asked for and by the one in the background.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use runix_api::Retention;
use runix_artifacts::{Bucket, Copies, sha256_of_bytes};
use runix_executor::Outcome;
use runix_runner::protocol::{self, Alert, Health, PipelineView, Source, StoreCheck, Submit, Task};

#[path = "../../runix-artifacts/tests/rustfs/mod.rs"]
mod rustfs;
use rustfs::{Rustfs, blob, eventually};

const TOKEN: &str = "replicas-test-token-0123456789";
const BUCKET: &str = "artifacts";

/// Removed when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir =
            std::env::temp_dir().join(format!("runix-replicas-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Two S3 servers, and the bucket of each; none without Docker.
struct Two {
    first: Rustfs,
    second: Rustfs,
    bucket: Bucket,
    replica: Bucket,
}

fn two(name: &str) -> Option<Two> {
    let start = |which: &str| Rustfs::start(&format!("{name}-{which}"));
    match (start("first"), start("second")) {
        (Ok(first), Ok(second)) => Some(Two {
            bucket: first.bucket(BUCKET),
            replica: second.bucket(BUCKET),
            first,
            second,
        }),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipped: no S3 server in Docker here ({e})");
            None
        }
    }
}

impl Two {
    fn server(&self, data: &Path, retention: Retention) -> Server {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let copies = Copies::new(self.bucket.clone(), vec![self.replica.clone()]);
        let config = runix_api::Config {
            tokens: vec![TOKEN.to_owned()],
            offline_after: Duration::from_secs(30),
            webhook_secret: None,
            data: data.to_owned(),
            lab: false,
            limits: runix_api::Limits::default(),
            retention,
            otlp: None,
            policy: runix_api::Policy::default(),
            forge: runix_api::Forge::default(),
            notify: runix_notifications::Settings::default(),
            oidc: None,
            github: None,
            bucket: Some(copies),
        };
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    axum::serve(listener, runix_api::router(config)).await
                })
        });
        Server(format!("http://{address}"))
    }
}

struct Server(String);

impl Server {
    fn http() -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into()
    }

    fn get(&self, path: &str) -> (u16, Vec<u8>) {
        let mut r = Server::http()
            .get(format!("{}{path}", self.0))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        let body = r.body_mut().with_config().limit(1 << 28).read_to_vec();
        (r.status().as_u16(), body.unwrap())
    }

    fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let (_, body) = self.get(path);
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("{path}: {e}: {}", String::from_utf8_lossy(&body)))
    }

    fn put(&self, path: &str, body: &[u8]) -> u16 {
        let r = Server::http()
            .put(format!("{}{path}", self.0))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send(body)
            .unwrap();
        r.status().as_u16()
    }

    fn repair(&self) -> StoreCheck {
        let mut r = Server::http()
            .post(format!("{}{}", self.0, protocol::ARTIFACTS_REPAIR))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_empty()
            .unwrap();
        r.body_mut().read_json().unwrap()
    }

    fn health(&self, service: &str) -> (bool, String) {
        let health: Health = self.json("/api/v1/health");
        let check = health.checks.iter().find(|c| c.service == service);
        let check = check.unwrap_or_else(|| panic!("no {service} in {health:?}"));
        (check.ok, check.detail.clone())
    }

    fn alerts(&self) -> Vec<Alert> {
        self.json("/api/v1/alerts")
    }

    /// The value of a series of `/metrics`.
    fn metric(&self, series: &str) -> Option<f64> {
        let (_, body) = self.get("/metrics");
        String::from_utf8(body)
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
    }

    fn view(&self, id: u64) -> PipelineView {
        self.json(&protocol::pipeline(id))
    }

    fn log(&self, pipeline: u64, job: usize) -> String {
        let (_, body) = self.get(&protocol::log(Task { pipeline, job }));
        String::from_utf8_lossy(&body).into_owned()
    }

    fn submit(&self, repo: &Path, workflow: &str) -> u64 {
        std::fs::create_dir_all(repo.join(".runix")).unwrap();
        std::fs::write(repo.join(".runix/pipeline.yml"), workflow).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(repo)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--quiet"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "--allow-empty", "-m", "one"]);
        let mut answer = Server::http()
            .post(format!("{}{}", self.0, protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: workflow.to_owned(),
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
            .unwrap();
        let said = answer.body_mut().read_to_string().unwrap();
        let submitted: protocol::Submitted =
            serde_json::from_str(&said).unwrap_or_else(|e| panic!("{e}: {said}"));
        submitted.pipeline
    }

    /// A real agent of this server, until dropped.
    fn agent(&self, work: &Path) -> Agent {
        let stop = Arc::new(AtomicBool::new(false));
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: self.0.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 2,
            work: work.to_owned(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(work);
        let stopped = stop.clone();
        let agent =
            std::thread::spawn(move || runix_runner::serve(&config, &profile, &stopped, &|_| {}));
        Agent(stop, Some(agent))
    }

    fn passes(&self, id: u64) {
        eventually("the pipeline ends", || self.view(id).outcome.is_some());
        let v = self.view(id);
        assert_eq!(
            v.outcome,
            Some(Outcome::Passed),
            "{}\n{}",
            self.log(id, 0),
            self.log(id, v.jobs.len() - 1)
        );
    }
}

struct Agent(
    Arc<AtomicBool>,
    Option<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
);

impl Drop for Agent {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        if let Some(agent) = self.1.take() {
            let _ = agent.join();
        }
    }
}

fn has(bucket: &Bucket, sha: &str) -> bool {
    bucket.size(sha).unwrap().is_some()
}

#[test]
fn a_bucket_stopped_while_jobs_upload_and_download_stops_none() {
    let Some(two) = two("stopped") else { return };
    let dir = Folder::new("stopped");
    let data = dir.0.join("data");
    let server = two.server(&data, Retention::default());
    assert!(server.health("object storage").0);
    assert!(server.health("object storage replica 1").0);

    // A job keeps a folder of 40 MB, for the next machine.
    let os = std::env::consts::OS;
    let cached = format!(
        r#"pipeline:
  name: deps
  jobs:
    deps:
      runner: {os}
      cache:
        directories: [deps]
        key: [deps.lock]
      steps:
        - checkout
        - run: if [ -f deps/one ]; then echo "deps from the cache"; else mkdir -p deps && head -c 40000000 /dev/urandom > deps/one; fi
"#
    );
    let deps = dir.0.join("deps");
    std::fs::create_dir_all(&deps).unwrap();
    std::fs::write(deps.join("deps.lock"), "v1").unwrap();
    {
        let _agent = server.agent(&dir.0.join("one"));
        let id = server.submit(&deps, &cached);
        server.passes(id);
        assert!(server.log(id, 0).contains("sent to the server"));
    }
    // A job uploads forty files: the bucket is stopped as soon as one is there.
    let _agent = server.agent(&dir.0.join("two"));
    let before = two.bucket.list().unwrap().len();
    let id = server.submit(
        &dir.0.join("repo"),
        &format!(
            r#"pipeline:
  name: release
  jobs:
    build:
      runner: {os}
      steps:
        - run: mkdir out && for i in $(seq 40); do (echo "file $i" && head -c 300000 /dev/urandom) > out/$i; done
        - artifact: {{ upload: out, name: dist }}
"#
        ),
    );
    eventually("a file reaches the bucket", || {
        two.bucket.list().unwrap().len() > before
    });
    two.first.stop();
    server.passes(id);
    let files = server.view(id).jobs[0].artifacts[0].files.clone();
    assert_eq!(files.len(), 40);
    eventually("the replica has them", || {
        files.iter().all(|f| has(&two.replica, &f.sha256))
    });

    // Said so, by place, without a key.
    let (ok, detail) = server.health("object storage");
    assert!(!ok && detail.contains(&two.bucket.url()), "{detail}");
    assert!(server.health("object storage replica 1").0);
    assert!(server.health("artifact store").0);
    let unhealthy = |name: &str| server.alerts().into_iter().find(|a| a.name == name);
    let alert = unhealthy("object-storage-unhealthy").unwrap();
    assert_eq!(alert.severity, "critical");
    assert!(!format!("{alert:?}{detail}").contains(&two.first.secret));
    let up = |place: &str| server.metric(&format!("runix_object_storage_up{{place=\"{place}\"}}"));
    assert_eq!((up("bucket"), up("replica-1")), (Some(0.0), Some(1.0)));
    let behind = "runix_object_storage_files_behind{place=\"bucket\"}";
    assert!(server.metric(behind).unwrap() >= 1.0);

    // Back: it is sent what it missed, by itself.
    two.first.start_again(BUCKET);
    eventually("the bucket caught up", || {
        files.iter().all(|f| has(&two.bucket, &f.sha256))
    });
    eventually("nothing is behind", || server.metric(behind) == Some(0.0));
    let replica = "runix_object_storage_files_behind{place=\"replica-1\"}";
    eventually("nor in the replica", || server.metric(replica) == Some(0.0));
    // Nor said to be: the file the check of the store writes is not counted.
    for place in ["object storage", "object storage replica 1"] {
        let (ok, detail) = server.health(place);
        assert!(ok && !detail.contains("behind"), "{detail}");
        eventually("the file of the check is sent", || {
            server.metric(replica) == Some(0.0) && server.metric(behind) == Some(0.0)
        });
    }
    assert!(unhealthy("object-storage-unhealthy").is_none());

    // The folder of the server emptied, a machine that never ran the job gets the folder
    // it keeps: the bucket is stopped as soon as a piece came from it.
    let blobs = data.join("artifacts/blobs");
    std::fs::remove_dir_all(&blobs).unwrap();
    let id = server.submit(&deps, &cached);
    eventually("a piece comes", || {
        std::fs::read_dir(&blobs).is_ok_and(|dir| dir.count() > 1)
    });
    two.first.stop();
    server.passes(id);
    let log = server.log(id, 0);
    assert!(log.contains("fetched and decrypted"), "{log}");
    assert!(log.contains("deps from the cache"), "{log}");
    // And an artifact, checked.
    let file = protocol::artifact_file(
        Task {
            pipeline: 2,
            job: 0,
        },
        "dist",
        "40",
    );
    let (status, bytes) = server.get(&file);
    assert_eq!(status, 200);
    assert!(bytes.starts_with(b"file 40\n"));
    two.first.start_again(BUCKET);
    eventually("it is seen back", || server.health("object storage").0);
    // The other one down is only a warning.
    two.second.stop();
    let alert = unhealthy("object-storage-replica-1-unhealthy").unwrap();
    assert_eq!(alert.severity, "warning");
}

#[test]
fn a_bucket_that_hangs_holds_up_who_needs_it_and_not_the_server() {
    let Some(two) = two("hangs") else { return };
    let dir = Folder::new("hangs");
    let data = dir.0.join("data");
    let server = two.server(&data, Retention::default());
    let path = "/registry/maven/g/a/maven-metadata.xml";
    let key = "registry/maven/g/a/maven-metadata.xml";
    let metadata = b"<metadata><groupId>g</groupId><artifactId>a</artifactId></metadata>";
    assert!(matches!(server.put(path, metadata), 200..300));
    eventually("the replica has it", || {
        two.replica.object_size(key).unwrap().is_some()
    });
    // Read where the folder lacks it, once the bucket no longer answers.
    std::fs::remove_file(data.join(key)).unwrap();
    two.first.hang();
    let (read, longest) = std::thread::scope(|scope| {
        let reader = scope.spawn(|| server.get(path));
        let mut longest = Duration::ZERO;
        while !reader.is_finished() {
            let asked = std::time::Instant::now();
            assert_eq!(server.get(protocol::PIPELINES).0, 200);
            longest = longest.max(asked.elapsed());
            std::thread::sleep(Duration::from_millis(100));
        }
        (reader.join().unwrap(), longest)
    });
    two.first.go_on();
    assert_eq!(read, (200, metadata.to_vec()));
    assert!(longest < Duration::from_secs(10), "{longest:?}");
}

#[test]
fn a_replica_back_gets_the_files_and_the_deletions_it_missed() {
    let Some(two) = two("missed") else { return };
    let dir = Folder::new("missed");
    let retention = Retention {
        every: Duration::from_millis(500),
        grace: Duration::from_secs(3),
        ..Retention::default()
    };
    let server = two.server(&dir.0.join("data"), retention);
    let mut agent = runix_runner::Client::new(&server.0);
    agent
        .register(&protocol::Register {
            secret: None,
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            profile: runix_runner_agent::detect(&dir.0),
            organisations: Vec::new(),
            projects: Vec::new(),
        })
        .unwrap();
    // A file nothing uses, in both places until the collection.
    let sha = sha256_of_bytes(b"used by nothing");
    let file = dir.0.join("file");
    std::fs::write(&file, b"used by nothing").unwrap();
    agent.upload(&sha, &file).unwrap();
    eventually("the replica has it", || has(&two.replica, &sha));
    two.second.stop();
    // Deleted, and a package published, while the replica is down.
    eventually("it is collected", || !has(&two.bucket, &sha));
    let path = "/registry/generic/tools/1.0.0/tool.bin";
    let key = "registry/generic/tools/1.0.0/tool.bin";
    let there = |b: &Bucket| b.object_size(key).unwrap().is_some();
    assert!(matches!(server.put(path, b"a tool"), 200..300));
    assert!(there(&two.bucket));

    two.second.start_again(BUCKET);
    eventually("the replica has the package", || there(&two.replica));
    eventually("the file is deleted there too", || !has(&two.replica, &sha));
    // It never came back.
    std::thread::sleep(Duration::from_secs(2));
    assert!(!has(&two.bucket, &sha) && !has(&two.replica, &sha));
    assert!(there(&two.bucket) && there(&two.replica));
}

#[test]
fn a_check_finds_the_copies_damaged_in_any_place_and_a_repair_puts_them_back() {
    let Some(two) = two("check") else { return };
    let dir = Folder::new("check");
    let data = dir.0.join("data");
    let server = two.server(&data, Retention::default());
    // An artifact, and a package.
    let os = std::env::consts::OS;
    let id = server.submit(
        &dir.0.join("repo"),
        &format!(
            r#"pipeline:
  name: release
  jobs:
    build:
      runner: {os}
      steps:
        - run: mkdir out && echo built > out/app
        - artifact: {{ upload: out, name: dist }}
"#
        ),
    );
    {
        let _agent = server.agent(&dir.0.join("work"));
        server.passes(id);
    }
    let sha = sha256_of_bytes(b"built\n");
    let path = "/registry/generic/tools/1.0.0/tool.bin";
    let key = "registry/generic/tools/1.0.0/tool.bin";
    assert!(matches!(server.put(path, b"a tool"), 200..300));
    eventually("the replica has both", || {
        has(&two.replica, &sha) && two.replica.object_size(key).unwrap().is_some()
    });
    let check = || server.json::<StoreCheck>(protocol::ARTIFACTS_CHECK);
    let sound = check();
    assert_eq!((sound.files, sound.sound), (2, 2), "{sound:?}");
    assert!(sound.copies.is_empty() && sound.problems.is_empty());

    // The artifact damaged in the bucket and missing from the replica, the package
    // damaged in the folder: said, then put back.
    two.first.damage(BUCKET, &blob(&sha), b"b*ilt\n");
    two.replica.delete(&sha).unwrap();
    std::fs::write(data.join(key), b"a t**l").unwrap();
    let places = |c: &StoreCheck| -> Vec<(String, String, bool)> {
        let copies = c.copies.iter();
        copies
            .map(|c| (c.place.clone(), c.state.clone(), c.repaired))
            .collect()
    };
    let expected = |repaired: bool| {
        [
            ("bucket", "damaged"),
            ("replica-1", "missing"),
            ("folder", "damaged"),
        ]
        .map(|(place, state)| (place.to_owned(), state.to_owned(), repaired))
    };
    let found = check();
    assert_eq!(places(&found), expected(false), "{found:?}");
    assert_eq!((found.sound, found.problems.len()), (2, 0));
    let repaired = server.repair();
    assert_eq!(places(&repaired), expected(true), "{repaired:?}");
    assert!(check().copies.is_empty());
    assert!(has(&two.replica, &sha));
    assert_eq!(server.get(path), (200, b"a tool".to_vec()));
    let series = "runix_store_copies_repaired_total{place=\"bucket\"}";
    assert_eq!(server.metric(series), Some(1.0));

    // Damaged everywhere: nothing can repair it, and it stays said until it is.
    two.first.damage(BUCKET, key, b"a t**l");
    two.second.damage(BUCKET, key, b"a t**l");
    std::fs::write(data.join(key), b"a t**l").unwrap();
    let lost = server.repair();
    assert_eq!(lost.problems.len(), 1, "{lost:?}");
    assert_eq!(lost.problems[0].state, "damaged");
    assert_eq!(lost.problems[0].used_by, ["generic tools@1.0.0/tool.bin"]);
    let alert = || server.alerts().into_iter().find(|a| a.name == "files-lost");
    eventually("the alert", || alert().is_some());
    assert!(
        alert()
            .unwrap()
            .summary
            .contains("generic tools@1.0.0/tool.bin")
    );
    assert_eq!(server.metric("runix_store_files_lost"), Some(1.0));
    assert_eq!(server.get(path).0, 500);
    std::fs::write(data.join(key), b"a tool").unwrap();
    let back = server.repair();
    assert!(back.problems.is_empty(), "{back:?}");
    assert_eq!(back.copies.iter().filter(|c| c.repaired).count(), 2);
    assert!(alert().is_none());

    // A place that does not answer: said, once.
    two.second.stop();
    let silent = check();
    assert_eq!(silent.silent.len(), 1, "{silent:?}");
    assert!(silent.silent[0].starts_with("replica-1: "), "{silent:?}");
    assert_eq!(silent.sound, 2);
}

#[test]
fn the_background_check_finds_and_repairs_what_nobody_reads() {
    let Some(two) = two("background") else { return };
    let dir = Folder::new("background");
    let data = dir.0.join("data");
    let retention = Retention {
        store_check: Some(Duration::from_secs(1)),
        ..Retention::default()
    };
    let server = two.server(&data, retention);
    let path = "/registry/generic/tools/1.0.0/tool.bin";
    let key = "registry/generic/tools/1.0.0/tool.bin";
    assert!(matches!(server.put(path, b"a tool"), 200..300));
    eventually("the replica has it", || {
        two.replica.object_size(key).unwrap().is_some()
    });
    let repaired = |place: &str| {
        let series = format!("runix_store_copies_repaired_total{{place=\"{place}\"}}");
        server.metric(&series).unwrap_or(0.0)
    };
    two.second.damage(BUCKET, key, b"a t**l");
    eventually("the replica is repaired", || repaired("replica-1") == 1.0);
    two.first.damage(BUCKET, key, b"a t**l");
    eventually("the bucket is repaired", || repaired("bucket") == 1.0);
    std::fs::write(data.join(key), b"a t**l").unwrap();
    eventually("the folder is repaired", || repaired("folder") == 1.0);
    assert_eq!(std::fs::read(data.join(key)).unwrap(), b"a tool");
    eventually("a check ends", || {
        server
            .metric("runix_store_check_completed_timestamp_seconds")
            .is_some()
    });

    // Damaged everywhere, while nobody reads it: an alert.
    two.first.damage(BUCKET, key, b"a t**l");
    two.second.stop();
    std::fs::write(data.join(key), b"a t**l").unwrap();
    // The replica may have a sound one: not lost yet.
    std::thread::sleep(Duration::from_secs(3));
    let lost = || server.alerts().iter().any(|a| a.name == "files-lost");
    assert!(!lost());
    two.second.start_again(BUCKET);
    eventually("it is repaired from the replica", || {
        std::fs::read(data.join(key)).unwrap() == b"a tool"
    });
    assert!(!lost());
    for damage in [&two.first, &two.second] {
        damage.damage(BUCKET, key, b"a t**l");
    }
    std::fs::write(data.join(key), b"a t**l").unwrap();
    // One of them may have been repaired before the last was damaged.
    eventually("the alert", || {
        if lost() {
            return true;
        }
        for damage in [&two.first, &two.second] {
            damage.damage(BUCKET, key, b"a t**l");
        }
        std::fs::write(data.join(key), b"a t**l").unwrap();
        std::thread::sleep(Duration::from_secs(2));
        lost()
    });
}
