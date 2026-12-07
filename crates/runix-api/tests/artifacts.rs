//! Artifacts: made by a job on an agent, sent to the server, downloaded, checked.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Outcome;
use runix_runner::protocol::{self, PipelineView, Source, Submit, Task};

const TOKEN: &str = "artifacts-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-art-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(data: PathBuf) -> String {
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

/// Status, body and SHA-256 header of a download.
fn download(server: &str, path: &str, token: Option<&str>) -> (u16, Vec<u8>, Option<String>) {
    let mut request = http().get(format!("{server}{path}"));
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request.call().unwrap();
    let sha = response
        .headers()
        .get("x-checksum-sha256")
        .map(|v| v.to_str().unwrap().to_owned());
    (
        response.status().as_u16(),
        response.body_mut().read_to_vec().unwrap(),
        sha,
    )
}

#[test]
fn artifacts_go_from_the_agent_to_the_server_and_back() {
    let data = temp("data");
    let server = start(data.clone());

    // A repository whose jobs build two artifacts, one file being the same in both.
    let repo = temp("repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"pipeline:
  name: release
  jobs:
    build:
      runner: {os}
      steps:
        - run: mkdir -p out/bin && printf 'the binary\n' > out/bin/app && printf 'same notes\n' > out/NOTES.txt
        - artifact: {{ upload: out, name: release build }}
    docs:
      runner: {os}
      steps:
        - run: mkdir -p site && printf 'same notes\n' > site/NOTES.txt
        - artifact: {{ upload: site, name: docs }}
"#
        ),
    )
    .unwrap();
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
    let commit = git(&["rev-parse", "HEAD"]);
    let workflow = std::fs::read_to_string(repo.join(".runix/pipeline.yml")).unwrap();
    let mut response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: commit.clone(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
        })
        .unwrap();
    let id = response
        .body_mut()
        .read_json::<protocol::Submitted>()
        .unwrap()
        .pipeline;

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 2,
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
    assert_eq!(v.outcome, Some(Outcome::Passed));
    // Nothing is left on the agent: the files are on the server.
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

    let build = &v.jobs[0].artifacts;
    assert_eq!(build.len(), 1);
    assert_eq!(build[0].name, "release build");
    let mut paths: Vec<&str> = build[0].files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["NOTES.txt", "bin/app"]);

    // Downloaded with a token, with its SHA-256.
    let task = Task {
        pipeline: id,
        job: 0,
    };
    let app = build[0].files.iter().find(|f| f.path == "bin/app").unwrap();
    let url = protocol::artifact_file(task, "release build", "bin/app");
    assert!(url.contains("release%20build/bin/app"), "{url}");
    let (code, body, sha) = download(&server, &url, Some(TOKEN));
    assert_eq!(code, 200);
    assert_eq!(body, b"the binary\n");
    assert_eq!(sha.as_deref(), Some(app.sha256.as_str()));
    assert_eq!(download(&server, &url, None).0, 401);
    // Only recorded files: no way out of the artifact.
    for wrong in [
        protocol::artifact_file(task, "release build", "../docs/NOTES.txt"),
        protocol::artifact_file(task, "release build", "missing"),
        protocol::artifact_file(
            Task {
                pipeline: id,
                job: 9,
            },
            "release build",
            "bin/app",
        ),
    ] {
        assert_eq!(download(&server, &wrong, Some(TOKEN)).0, 404, "{wrong}");
    }

    // Every artifact kept, the newest pipeline first, with where it comes from.
    let list = |query: &str| -> (Vec<protocol::ArtifactEntry>, Option<String>, Option<String>) {
        let mut response = http()
            .get(format!("{server}{}{query}", protocol::ARTIFACTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        assert_eq!(response.status(), 200);
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map(|v| v.to_str().unwrap().to_owned())
        };
        let (total, link) = (header("x-total-count"), header("link"));
        (response.body_mut().read_json().unwrap(), total, link)
    };
    let (all, total, _) = list("");
    assert_eq!(total.as_deref(), Some("2"));
    let names: Vec<(&str, &str)> = all
        .iter()
        .map(|e| (e.job_id.as_str(), e.artifact.name.as_str()))
        .collect();
    assert_eq!(names, [("build", "release build"), ("docs", "docs")]);
    assert_eq!(all[0].pipeline, id);
    assert_eq!(all[0].pipeline_name, "release");
    assert_eq!(all[0].job, 0);
    assert_eq!(all[0].repository, repo.display().to_string());
    assert_eq!(all[0].commit, commit);
    assert_eq!(all[0].artifact, build[0]);
    let (docs, ..) = list("?artifact=docs");
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].job, 1);
    assert!(list("?artifact=nothing").0.is_empty());
    assert!(list("?name=other").0.is_empty());
    assert!(list("?project=someone/else").0.is_empty());
    let (page, total, link) = list("?per_page=1&page=2");
    assert_eq!(page, docs);
    assert_eq!(total.as_deref(), Some("2"));
    let link = link.unwrap();
    assert!(
        link.contains("/api/v1/artifacts?page=1&per_page=1>; rel=\"prev\""),
        "{link}"
    );
    let refused = http()
        .get(format!("{server}{}", protocol::ARTIFACTS))
        .call()
        .unwrap();
    assert_eq!(refused.status(), 401);

    // The same notes in both jobs: kept once.
    let blobs: usize = walk(&data.join("artifacts/blobs"));
    assert_eq!(blobs, 2, "two different contents, three files");

    // A stored file damaged on disk is refused, never served.
    let blob = data
        .join("artifacts/blobs")
        .join(&app.sha256[..2])
        .join(&app.sha256);
    std::fs::write(&blob, b"tampered\n").unwrap();
    let (code, body, _) = download(&server, &url, Some(TOKEN));
    assert_eq!(code, 500);
    assert!(String::from_utf8_lossy(&body).contains("damaged"));

    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

fn walk(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| {
            if e.path().is_dir() {
                walk(&e.path())
            } else {
                1
            }
        })
        .sum()
}

#[test]
fn the_server_refuses_a_file_that_is_not_what_it_claims() {
    let data = temp("refuse");
    let server = start(data.clone());
    let mut agent = runix_runner::Client::new(&server);
    let profile = runix_runner_agent::Profile {
        machine: runix_runner_agent::Machine {
            name: "a".into(),
            platform: "linux".into(),
            execution: "real".into(),
            architecture: "x86_64".into(),
            os_version: String::new(),
            cpus: 1,
            memory: 1,
            disk_free: 1,
        },
        capabilities: Vec::new(),
        simulators: Vec::new(),
        pools: Vec::new(),
    };
    agent
        .register(&protocol::Register {
            token: TOKEN.into(),
            name: "a".into(),
            capacity: 1,
            organisations: Vec::new(),
            profile,
        })
        .unwrap();
    let file = data.join("liar.txt");
    std::fs::write(&file, "not what was announced").unwrap();
    let announced = "0".repeat(64);
    assert_eq!(
        agent.missing(std::slice::from_ref(&announced)).unwrap(),
        vec![announced.clone()]
    );
    let refused = agent.upload(&announced, &file);
    assert!(
        matches!(refused, Err(runix_runner::Error::Refused(422, _))),
        "{refused:?}"
    );
    assert_eq!(
        agent
            .missing(std::slice::from_ref(&announced))
            .unwrap()
            .len(),
        1
    );
    // An unknown agent cannot send files.
    let stranger = runix_runner::Client::resume(&server, "made-up");
    assert!(stranger.upload(&announced, &file).is_err());
    let _ = std::fs::remove_dir_all(data);
}
