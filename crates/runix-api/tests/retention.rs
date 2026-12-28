//! Retention of the artifacts on a real server, with a real agent: what expires, what
//! a release keeps, what the quota drops, and the files deleted.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{
    self, Collection, JobState, NewRelease, PipelineView, Source, Submit, Submitted,
};

const TOKEN: &str = "retention-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-retention-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Lab {
    server: String,
    data: PathBuf,
    source: Source,
    stop: Arc<AtomicBool>,
    agent: Option<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
}

impl Lab {
    fn start(name: &str, retention: runix_api::Retention) -> Lab {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let data = temp(&format!("{name}-data"));
        let config = runix_api::Config {
            tokens: vec![TOKEN.to_owned()],
            offline_after: Duration::from_secs(30),
            webhook_secret: None,
            data: data.clone(),
            lab: false,
            limits: runix_api::Limits::default(),
            retention,
            otlp: None,
            policy: runix_api::Policy::default(),
            forge: runix_api::Forge::default(),
            notify: runix_notifications::Settings::default(),
            oidc: None,
            github: None,
            bucket: None,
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
        let repo = temp(&format!("{name}-repo"));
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
        std::fs::write(repo.join("README.md"), "app\n").unwrap();
        git(&["init", "--quiet"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "app"]);
        let source = Source {
            repository: repo.display().to_string(),
            revision: git(&["rev-parse", "HEAD"]),
        };
        let work = temp(&format!("{name}-work"));
        let stop = Arc::new(AtomicBool::new(false));
        let agent = {
            let config = runix_runner::Config {
                projects: Vec::new(),
                server: server.clone(),
                token: TOKEN.into(),
                name: "machine-a".into(),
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
        Lab {
            server,
            data,
            source,
            stop,
            agent: Some(agent),
        }
    }

    fn http() -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into()
    }

    fn get(&self, path: &str) -> (u16, String) {
        let mut r = Self::http()
            .get(format!("{}{path}", self.server))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        let bytes = r.body_mut().read_to_vec().unwrap();
        (
            r.status().as_u16(),
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    fn post<T: serde::Serialize>(&self, path: &str, body: &T) -> (u16, String) {
        let mut r = Self::http()
            .post(format!("{}{path}", self.server))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(body)
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    }

    /// A pipeline run to its end.
    fn run(&self, workflow: &str) -> PipelineView {
        let (code, body) = self.post(
            protocol::PIPELINES,
            &Submit {
                workflow: workflow.into(),
                source: self.source.clone(),
                branch: None,
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            },
        );
        assert_eq!(code, 200, "{body}");
        let id = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
        let started = Instant::now();
        loop {
            let v: PipelineView =
                serde_json::from_str(&self.get(&protocol::pipeline(id)).1).unwrap();
            if v.outcome.is_some() {
                let log = self
                    .get(&protocol::log(protocol::Task {
                        pipeline: id,
                        job: 0,
                    }))
                    .1;
                assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{log}");
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn collect(&self) -> Collection {
        let (code, body) = self.post(protocol::COLLECT, &serde_json::json!({}));
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn download(&self, pipeline: u64, name: &str) -> u16 {
        let task = protocol::Task { pipeline, job: 0 };
        self.get(&protocol::artifact_file(task, name, "file")).0
    }

    fn blobs(&self) -> usize {
        walk(&self.data.join("artifacts/blobs"))
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(agent) = self.agent.take() {
            let _ = agent.join();
        }
    }
}

fn walk(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .map(|e| {
                if e.path().is_dir() {
                    walk(&e.path())
                } else {
                    1
                }
            })
            .sum()
    })
}

/// A job with two artifacts of fresh content: `short` (the retention of the server)
/// and `long` (a day).
fn two_artifacts() -> String {
    let os = std::env::consts::OS;
    format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: mkdir -p s l && head -c 48 /dev/urandom > s/file && head -c 48 /dev/urandom > l/file\n      - artifact: {{ upload: s, name: short }}\n      - artifact: {{ upload: l, name: long, expire_in: 1d }}\n"
    )
}

/// The retention of the first test, long enough for a slow machine to run two
/// pipelines before it.
const KEEP: u64 = 8;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn artifacts_expire_but_a_release_keeps_its_own() {
    let lab = Lab::start(
        "expiry",
        runix_api::Retention {
            keep: Some(Duration::from_secs(KEEP)),
            quota: None,
            every: Duration::from_secs(3600),
            grace: Duration::ZERO,
            ..runix_api::Retention::default()
        },
    );
    let first = lab.run(&two_artifacts());
    let short = &first.jobs[0].artifacts[0];
    let long = &first.jobs[0].artifacts[1];
    let kept_at = short.kept_at.unwrap();
    assert_eq!(short.expires_at, Some(kept_at + KEEP));
    assert_eq!(long.expires_at, Some(long.kept_at.unwrap() + 86_400));
    let second = lab.run(&two_artifacts());
    let (code, body) = lab.post(
        protocol::RELEASES,
        &NewRelease {
            version: "1.0.0".into(),
            pipeline: second.id,
            notes: None,
            simulated: false,
        },
    );
    assert_eq!(code, 201, "{body}");
    assert_eq!(lab.blobs(), 4);

    // Nothing is due yet (unless this machine took the whole retention to get here).
    if now() < kept_at + KEEP {
        assert_eq!(lab.collect(), Collection::default());
    }
    let due = kept_at + KEEP + 1;
    if let Some(wait) = due.checked_sub(now()) {
        std::thread::sleep(Duration::from_secs(wait));
    }
    let done = lab.collect();
    assert_eq!(done.expired, [format!("#{} build/short", first.id)]);
    assert_eq!(done.deleted_files, 1);
    assert_eq!(lab.blobs(), 3);
    assert_eq!(lab.download(first.id, "short"), 404);
    assert_eq!(lab.download(first.id, "long"), 200);
    // The release keeps the artifacts of its pipeline, expired or not.
    assert_eq!(lab.download(second.id, "short"), 200);
    let v: PipelineView = serde_json::from_str(&lab.get(&protocol::pipeline(first.id)).1).unwrap();
    assert_eq!(v.jobs[0].artifacts.len(), 1);
    let log = lab
        .get(&protocol::log(protocol::Task {
            pipeline: first.id,
            job: 0,
        }))
        .1;
    assert!(
        log.contains("artifact short expired: its files are deleted"),
        "{log}"
    );
    // Once is enough.
    assert_eq!(lab.collect(), Collection::default());
}

#[test]
fn over_its_quota_the_store_drops_the_oldest_first() {
    let lab = Lab::start(
        "quota",
        runix_api::Retention {
            keep: None,
            // Every artifact here is 48 bytes, on every system: room for three.
            quota: Some(150),
            every: Duration::from_secs(3600),
            grace: Duration::ZERO,
            ..runix_api::Retention::default()
        },
    );
    let first = lab.run(&two_artifacts());
    assert_eq!(first.jobs[0].artifacts[0].expires_at, None);
    std::thread::sleep(Duration::from_millis(1100));
    let second = lab.run(&two_artifacts());
    let done = lab.collect();
    assert_eq!(done.expired.len(), 1, "{done:?}");
    assert!(
        done.expired[0].starts_with(&format!("#{} build/", first.id)),
        "{done:?}"
    );
    assert_eq!(done.deleted_files, 1);
    assert_eq!(lab.blobs(), 3);
    assert_eq!(lab.download(second.id, "short"), 200);
    assert_eq!(lab.download(second.id, "long"), 200);
}

/// They go a few at a time, for the others not to wait: all of them go all the same.
#[test]
fn many_artifacts_expire_in_one_collection() {
    let lab = Lab::start(
        "many",
        runix_api::Retention {
            keep: Some(Duration::ZERO),
            quota: None,
            every: Duration::from_secs(3600),
            grace: Duration::ZERO,
            ..runix_api::Retention::default()
        },
    );
    let os = std::env::consts::OS;
    let mut workflow = format!("jobs:\n  build:\n    runner: {os}\n    steps:\n");
    for i in 0..40 {
        workflow += &format!(
            "      - run: echo {i} > {i}.txt\n      - artifact: {{ name: a{i}, upload: {i}.txt }}\n"
        );
    }
    let run = lab.run(&workflow);
    assert_eq!(run.jobs[0].artifacts.len(), 40);
    assert_eq!(lab.blobs(), 40);
    let done = lab.collect();
    assert_eq!(done.expired.len(), 40, "{done:?}");
    assert_eq!(done.deleted_files, 40);
    assert_eq!(lab.blobs(), 0);
    assert_eq!(lab.collect(), Collection::default());
}

/// What a release keeps does not count, and is not taken, though it is the oldest.
#[test]
fn over_the_quota_a_release_keeps_its_artifacts() {
    let lab = Lab::start(
        "released",
        runix_api::Retention {
            keep: None,
            // Every artifact here is 48 bytes: room for one, besides those of the release.
            quota: Some(50),
            every: Duration::from_secs(3600),
            grace: Duration::ZERO,
            ..runix_api::Retention::default()
        },
    );
    let released = lab.run(&two_artifacts());
    let (code, body) = lab.post(
        protocol::RELEASES,
        &NewRelease {
            version: "1.0.0".into(),
            pipeline: released.id,
            notes: None,
            simulated: false,
        },
    );
    assert_eq!(code, 201, "{body}");
    assert_eq!(lab.collect(), Collection::default());
    let other = lab.run(&two_artifacts());
    let done = lab.collect();
    assert_eq!(done.expired.len(), 1, "{done:?}");
    assert!(done.expired[0].starts_with(&format!("#{} build/", other.id)));
    assert_eq!((done.deleted_files, lab.blobs()), (1, 3));
    for name in ["short", "long"] {
        assert_eq!(lab.download(released.id, name), 200);
    }
    assert_eq!(lab.collect(), Collection::default());
}

/// The whole list, of more artifacts than a page holds, is that of the pages, filters
/// included.
#[test]
fn the_whole_list_of_artifacts_is_that_of_its_pages() {
    let lab = Lab::start("whole", runix_api::Retention::default());
    let os = std::env::consts::OS;
    let steps: String = (0..60)
        .map(|n| format!("      - artifact: {{ upload: s, name: a{n} }}\n"))
        .collect();
    let workflow = format!(
        "jobs:\n  one:\n    runner: {os}\n    steps:\n      - run: mkdir s && echo 1 > s/file\n{steps}  two:\n    runner: {os}\n    steps:\n      - run: mkdir s && echo 2 > s/file\n      - artifact: {{ upload: s, name: a7 }}\n"
    );
    let runs = [lab.run(&workflow).id, lab.run(&workflow).id];
    let list = |query: &str| -> Vec<serde_json::Value> {
        let (code, body) = lab.get(&format!("{}{query}", protocol::ARTIFACTS));
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    let whole = list("");
    assert_eq!(whole.len(), 122);
    let mut pages = list("?per_page=100");
    pages.extend(list("?per_page=100&page=2"));
    assert_eq!(whole, pages);
    // The newest pipeline first, its jobs in their order.
    assert_eq!(whole[0]["pipeline"], runs[1]);
    assert_eq!(whole[60]["job_id"], "two");
    assert_eq!(whole[61]["pipeline"], runs[0]);
    let named = list("?artifact=a7");
    assert_eq!(named.len(), 4);
    assert!(named.iter().all(|e| e["artifact"]["name"] == "a7"));
}

#[test]
fn a_file_just_received_is_never_deleted() {
    let lab = Lab::start("grace", runix_api::Retention::default());
    // A file sent by an agent that has not reported its artifact yet.
    let mut client = runix_runner::Client::new(&lab.server);
    client
        .register(&protocol::Register {
            token: TOKEN.into(),
            name: "uploader".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: runix_runner_agent::detect(&temp("grace-probe")),
            secret: None,
        })
        .unwrap();
    let file = temp("grace-file").join("stray");
    std::fs::write(&file, "on its way\n").unwrap();
    let sha = runix_artifacts::sha256_of(&file).unwrap();
    client.upload(&sha, &file).unwrap();
    assert_eq!(lab.collect().deleted_files, 0);
    assert_eq!(lab.blobs(), 1);
}
