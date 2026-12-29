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

fn start(data: PathBuf, hashes: Vec<runix_artifacts::Hash>) -> String {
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
        policy: runix_api::Policy {
            artifact_hashes: hashes,
            ..runix_api::Policy::default()
        },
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
                runix_api::serve(listener, runix_api::router(config)).await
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
    // The policy asks for SHA-512 and BLAKE3 too.
    let server = start(
        data.clone(),
        vec![runix_artifacts::Hash::Sha512, runix_artifacts::Hash::Blake3],
    );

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
            parameters: Default::default(),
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
            projects: Vec::new(),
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
    // With the other hashes of the policy, computed by the server.
    let (_, _, expected) = runix_artifacts::digests(
        &mut &b"the binary\n"[..],
        &[runix_artifacts::Hash::Sha512, runix_artifacts::Hash::Blake3],
    )
    .unwrap();
    assert_eq!(app.hashes, expected);
    assert_eq!(app.hashes["blake3"].len(), 64);
    assert_eq!(app.hashes["sha512"].len(), 128);
    let response = http()
        .get(format!("{server}{url}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    for (header, hash) in [
        ("x-checksum-sha512", "sha512"),
        ("x-checksum-blake3", "blake3"),
    ] {
        assert_eq!(
            response.headers().get(header).unwrap().to_str().unwrap(),
            app.hashes[hash]
        );
    }
    assert!(response.headers().get("x-checksum-sha3-256").is_none());
    let (_, log, _) = download(&server, &protocol::log(task), Some(TOKEN));
    let log = String::from_utf8(log).unwrap();
    assert!(
        log.contains(
            "artifact release build: its files hashed with SHA-512, BLAKE3 too, as the policy asks"
        ),
        "{log}"
    );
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

    // All of them as one archive, ZIP, TAR or TAR.GZ, with the SHA256SUMS of what it holds.
    let archive = |query: &str| {
        let (code, body, _) = download(
            &server,
            &format!("{}/archive{query}", protocol::pipeline(id)),
            Some(TOKEN),
        );
        (code, body)
    };
    let sha = |path: &str| {
        all.iter()
            .flat_map(|e| e.artifact.files.iter().map(move |f| (e, f)))
            .find(|(e, f)| format!("{}/{}/{}", e.job_id, e.artifact.name, f.path) == path)
            .map(|(_, f)| f.sha256.clone())
            .unwrap()
    };
    let wanted = [
        ("build/release build/NOTES.txt", "same notes\n"),
        ("build/release build/bin/app", "the binary\n"),
        ("docs/docs/NOTES.txt", "same notes\n"),
    ];
    let sums: String = wanted
        .iter()
        .map(|(path, _)| format!("{}  {path}\n", sha(path)))
        .collect();
    let listed = |hash: &str| -> String {
        wanted
            .iter()
            .map(|(path, text)| {
                let (_, _, h) =
                    runix_artifacts::digests(&mut text.as_bytes(), &[hash.parse().unwrap()])
                        .unwrap();
                format!("{}  {path}\n", h[hash])
            })
            .collect()
    };
    let unpacked = |format: &str, body: Vec<u8>| -> Vec<(String, String)> {
        use std::io::Read;
        let mut found = Vec::new();
        if format == "zip" {
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(body)).unwrap();
            for i in 0..archive.len() {
                let mut file = archive.by_index(i).unwrap();
                let mut text = String::new();
                file.read_to_string(&mut text).unwrap();
                found.push((file.name().unwrap().into_owned(), text));
            }
        } else {
            let from: Box<dyn Read + '_> = if format == "tar" {
                Box::new(&body[..])
            } else {
                Box::new(flate2::read::GzDecoder::new(&body[..]))
            };
            let mut archive = tar::Archive::new(from);
            for entry in archive.entries().unwrap() {
                let mut entry = entry.unwrap();
                let mut text = String::new();
                entry.read_to_string(&mut text).unwrap();
                found.push((entry.path().unwrap().display().to_string(), text));
            }
        }
        found.sort();
        found
    };
    let mut expected: Vec<(String, String)> = wanted
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    expected.push(("SHA256SUMS".into(), sums.clone()));
    expected.push(("SHA512SUMS".into(), listed("sha512")));
    expected.push(("B3SUMS".into(), listed("blake3")));
    expected.sort();
    for (query, format) in [
        ("", "zip"),
        ("?format=tar", "tar"),
        ("?format=tar.gz", "tar.gz"),
        ("?format=tgz", "tar.gz"),
    ] {
        let (code, body) = archive(query);
        assert_eq!(code, 200, "{query}");
        // A plain TAR is not compressed: its first header is there as it is.
        assert_eq!(&body[257..262] == b"ustar", format == "tar", "{query}");
        // Checked as the command line checks it, once written.
        let file = repo.join(format!("all.{format}"));
        std::fs::write(&file, &body).unwrap();
        assert_eq!(
            runix_artifacts::bundle::check(&file).unwrap(),
            runix_artifacts::bundle::Checked {
                files: 3,
                bytes: 33,
                hashes: vec![runix_artifacts::Hash::Sha512, runix_artifacts::Hash::Blake3]
            }
        );
        assert_eq!(unpacked(format, body), expected, "{query}");
    }
    let mut response = http()
        .get(format!("{server}{}/archive", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(header("content-type"), "application/zip");
    assert_eq!(
        header("content-disposition"),
        format!("attachment; filename=\"pipeline-{id}-artifacts.zip\"")
    );
    let _ = response.body_mut().read_to_vec();
    // Of a job, of a name.
    let names = |query: &str| -> Vec<String> {
        let (code, body) = archive(query);
        assert_eq!(code, 200, "{query}");
        unpacked("zip", body).into_iter().map(|(n, _)| n).collect()
    };
    assert_eq!(
        names("?job=docs"),
        ["B3SUMS", "SHA256SUMS", "SHA512SUMS", "docs/docs/NOTES.txt"]
    );
    assert_eq!(
        names("?name=release%20build&format=zip"),
        [
            "B3SUMS",
            "SHA256SUMS",
            "SHA512SUMS",
            "build/release build/NOTES.txt",
            "build/release build/bin/app"
        ]
    );
    // Nothing of that name, another format, no token, no pipeline.
    assert_eq!(archive("?name=nothing").0, 404);
    let (code, body) = archive("?format=rar");
    assert_eq!(code, 400);
    assert!(String::from_utf8_lossy(&body).contains("zip, tar or tar.gz"));
    assert_eq!(
        download(
            &server,
            &format!("{}/archive", protocol::pipeline(id)),
            None
        )
        .0,
        401
    );
    assert_eq!(
        download(
            &server,
            &format!("{}/archive", protocol::pipeline(99)),
            Some(TOKEN)
        )
        .0,
        404
    );

    // A stored file damaged on disk is refused, never served.
    let blob = data
        .join("artifacts/blobs")
        .join(&app.sha256[..2])
        .join(&app.sha256);
    std::fs::write(&blob, b"tampered\n").unwrap();
    let (code, body, _) = download(&server, &url, Some(TOKEN));
    assert_eq!(code, 500);
    assert!(String::from_utf8_lossy(&body).contains("damaged"));
    // Nor put in an archive: there is none.
    let (code, body) = archive("");
    assert_eq!(code, 500);
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("the archive is not made: build/release build/bin/app:"),
        "{body}"
    );
    assert_eq!(names("?job=docs").len(), 4);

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
    let server = start(data.clone(), Vec::new());
    let mut agent = runix_runner::Client::new(&server);
    let profile = runix_runner_agent::Profile {
        tags: Vec::new(),
        most: Default::default(),
        machine: runix_runner_agent::Machine {
            gpus: 0,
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
            projects: Vec::new(),
            profile,
            secret: None,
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
    // Sent compressed (a large text), it is checked on what it inflates to: refused too.
    let text = data.join("liar.log");
    std::fs::write(&text, "a line of a log that lies\n".repeat(4000)).unwrap();
    assert!(runix_artifacts::transfer::compressible(&text).unwrap());
    let refused = agent.upload(&announced, &text);
    assert!(
        matches!(&refused, Err(runix_runner::Error::Refused(422, why)) if why.contains("SHA-256")),
        "{refused:?}"
    );
    // Among others in one request too; those that are what they claim can be kept.
    let honest = data.join("honest.txt");
    std::fs::write(&honest, "what was announced").unwrap();
    let good = runix_artifacts::sha256_of_bytes(b"what was announced");
    let lot = [
        (good.as_str(), honest.as_path()),
        (announced.as_str(), text.as_path()),
    ];
    let refused = agent.upload_together(&lot);
    assert!(
        matches!(&refused, Err(runix_runner::Error::Refused(422, why)) if why.contains("SHA-256")),
        "{refused:?}"
    );
    let both = [good.clone(), announced.clone()];
    assert!(agent.missing(&both).unwrap().contains(&announced));
    agent.upload_together(&lot[..1]).unwrap();
    assert_eq!(
        agent.missing(&both).unwrap(),
        std::slice::from_ref(&announced)
    );
    // An unknown agent cannot send files.
    let stranger = runix_runner::Client::resume(&server, "made-up");
    assert!(stranger.upload(&announced, &file).is_err());
    assert!(stranger.upload_together(&lot[..1]).is_err());
    let _ = std::fs::remove_dir_all(data);
}

/// A pipeline of one job, taken by an agent played by hand, whose result, with an artifact
/// `out` of these files, is yet to be sent: the number of the pipeline, and what sends it.
fn about_to_end(server: &str, files: Vec<(String, String)>) -> (u64, impl FnOnce() + Send + use<>) {
    let mut agent = runix_runner::Client::new(server);
    let mut profile = runix_runner_agent::detect(&std::env::temp_dir());
    profile.machine.platform = "linux".into();
    profile.pools = runix_runner_agent::pools("linux", |_| false);
    agent
        .register(&protocol::Register {
            token: TOKEN.into(),
            name: "a".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile,
            secret: None,
        })
        .unwrap();
    let submitted: protocol::Submitted = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(protocol::Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - artifact: { upload: out, name: out }\n"
                .into(),
            source: protocol::Source {
                repository: "r".into(),
                revision: "v".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let given = agent.next().unwrap().expect("its job");
    let files: Vec<protocol::StoredFile> = files
        .into_iter()
        .map(|(path, text)| {
            let sha256 = runix_artifacts::sha256_of_bytes(text.as_bytes());
            let size = text.len() as u64;
            agent.upload_bytes(&sha256, text.into_bytes()).unwrap();
            serde_json::from_value(serde_json::json!({
                "path": path, "sha256": sha256, "size": size,
            }))
            .unwrap()
        })
        .collect();
    let artifact: protocol::StoredArtifact =
        serde_json::from_value(serde_json::json!({ "name": "out", "files": files })).unwrap();
    let result = runix_executor::JobResult {
        id: "build".into(),
        status: runix_executor::Status::Passed,
        attempts: 1,
        duration: Duration::ZERO,
        log: None,
        artifacts: Vec::new(),
        tests: Vec::new(),
        coverage: None,
        findings: None,
        mutants: None,
        outputs: Default::default(),
        measures: None,
        cache: None,
        usage: None,
        toolchains: Vec::new(),
        images: Vec::new(),
        clean: false,
    };
    let send = move || {
        agent
            .report_cached(given.task, given.attempt, result, vec![artifact], None)
            .unwrap();
    };
    (submitted.pipeline, send)
}

/// A file is answered in several parts, its headers first: none waits for the network to
/// say it had the one before (40 ms each time).
#[test]
fn small_files_come_one_after_the_other_without_a_wait() {
    let data = temp("nodelay");
    let server = start(data.clone(), Vec::new());
    let files = (0..100).map(|n| (format!("{n}.txt"), format!("file {n}\n")));
    let (pipeline, send) = about_to_end(&server, files.collect());
    send();
    let agent = http();
    let from = Instant::now();
    for n in 0..100 {
        let task = Task { pipeline, job: 0 };
        let path = protocol::artifact_file(task, "out", &format!("{n}.txt"));
        let text = agent
            .get(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
        assert_eq!(text, format!("file {n}\n"));
    }
    let took = from.elapsed();
    assert!(took < Duration::from_secs(3), "100 small files in {took:?}");
    let _ = std::fs::remove_dir_all(data);
}

/// The files of a job are read by the server when it ends, for the credentials in them:
/// large ones take seconds, during which the others are answered.
#[test]
fn the_server_answers_while_it_reads_the_files_of_a_job() {
    let data = temp("reads");
    let server = start(data.clone(), Vec::new());
    // 16 MB of text, and a credential at the end of one file.
    let files = (0..4).map(|n| {
        let mut text = format!("file {n}: a line of a long log, as there are so many\n");
        text = text.repeat((4 << 20) / text.len());
        if n == 2 {
            text.push_str(&format!("key {}{}\n", "AKIA", "Z7QWERTYUIOPASDF"));
        }
        (format!("{n}.log"), text)
    });
    let (pipeline, send) = about_to_end(&server, files.collect());
    let sending = std::thread::spawn(move || {
        let from = Instant::now();
        send();
        from.elapsed()
    });
    let mut longest = Duration::ZERO;
    let mut asked = 0;
    while !sending.is_finished() {
        let from = Instant::now();
        view(&server, pipeline);
        longest = longest.max(from.elapsed());
        asked += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    let took = sending.join().unwrap();
    assert!(
        asked > 5 && longest < took / 2,
        "{asked} answers, {longest:?} at the most, in {took:?}"
    );
    // Read all the same.
    let build = &view(&server, pipeline).jobs[0];
    assert_eq!(build.artifacts[0].files.len(), 4);
    let leaks = &build.artifacts[0].leaks;
    assert!(
        leaks.len() == 1 && leaks[0].starts_with("2.log:"),
        "{leaks:?}"
    );
    let _ = std::fs::remove_dir_all(data);
}

/// A job that fails sends the artifacts that tell why (`when: failure` or `always`),
/// and the server keeps them, as it keeps those of a job that passed.
#[test]
fn a_failed_job_keeps_what_tells_why() {
    let data = temp("diag-data");
    let server = start(data.clone(), Vec::new());
    let repo = temp("diag-repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"jobs:
  tests:
    runner: {os}
    steps:
      - run: mkdir -p out logs reports && printf 'app\n' > out/app && printf 'step 1\n' > logs/run.log
      - artifact: {{ upload: out, name: app }}
      - run: printf '<testsuite name="unit"><testcase classname="a" name="broke"><failure message="no"/></testcase></testsuite>\n' > reports/unit.xml && printf 'it broke\n' >> logs/run.log && exit 2
      - tests: reports
        artifact: test-reports
      - artifact: {{ upload: logs, name: diagnostics, when: failure }}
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
    git(&["commit", "--quiet", "-m", "tests"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let workflow = std::fs::read_to_string(repo.join(".runix/pipeline.yml")).unwrap();
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: commit,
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
    let work = temp("diag-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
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
    assert_eq!(v.outcome, Some(Outcome::Failed));
    // Only what tells why: not the build kept before it failed.
    let kept: Vec<&str> = v.jobs[0]
        .artifacts
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(kept, ["test-reports", "diagnostics"]);
    let diagnostics = &v.jobs[0].artifacts[1];
    assert_eq!(v.jobs[0].artifacts[0].files[0].path, "unit.xml");
    assert!(diagnostics.signature.is_some());
    assert!(diagnostics.expires_at.is_some());
    let task = Task {
        pipeline: id,
        job: 0,
    };
    let (code, body, _) = download(
        &server,
        &protocol::artifact_file(task, "diagnostics", "run.log"),
        Some(TOKEN),
    );
    assert_eq!(code, 200);
    assert_eq!(body, b"step 1\nit broke\n");
    let (_, log, _) = download(&server, &protocol::log(task), Some(TOKEN));
    let log = String::from_utf8(log).unwrap();
    for line in [
        "step 5 runs after the failure (when: failure)",
        "tests: 1 report file kept as artifact test-reports",
        "artifact test-reports kept from the failed job, to tell why",
        "artifact diagnostics kept from the failed job, to tell why",
    ] {
        assert!(log.contains(line), "{line}\n{log}");
    }
    // In the archive of the pipeline too.
    let (code, _, _) = download(
        &server,
        &format!("{}/archive", protocol::pipeline(id)),
        Some(TOKEN),
    );
    assert_eq!(code, 200);
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

/// A GET in HTTP/1.0, as it comes: its head and its body, not decoded.
fn raw(server: &str, path: &str, accept: &str) -> (String, Vec<u8>) {
    use std::io::{Read, Write};
    let address = server.trim_start_matches("http://");
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: {address}\r\nAuthorization: Bearer {TOKEN}\r\nAccept-Encoding: {accept}\r\n\r\n"
    )
    .unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&answer[..end]).to_lowercase();
    (head, answer[end + 4..].to_vec())
}

/// The files of the artifacts travel compressed when that makes them smaller: sent by
/// the agent, served to whoever takes gzip; checked against their SHA-256 all the same.
#[test]
fn artifacts_travel_compressed_when_they_shrink() {
    use std::io::Read;
    let data = temp("gzip-data");
    let server = start(data.clone(), Vec::new());
    let repo = temp("gzip-repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"jobs:
  build:
    runner: {os}
    steps:
      - run: mkdir -p out && for i in $(seq 1 4000); do echo "line $i of the build log"; done > out/build.log && head -c 65536 /dev/urandom > out/noise.bin
      - artifact: {{ upload: out, name: out }}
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
    git(&["commit", "--quiet", "-m", "build"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let workflow = std::fs::read_to_string(repo.join(".runix/pipeline.yml")).unwrap();
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: commit,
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
    let work = temp("gzip-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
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
    let files = &v.jobs[0].artifacts[0].files;
    let log_file = files.iter().find(|f| f.path == "build.log").unwrap();
    let noise = files.iter().find(|f| f.path == "noise.bin").unwrap();
    let task = Task {
        pipeline: id,
        job: 0,
    };
    // The log of the job says what went: the text compressed, the noise as it was.
    let (_, log, _) = download(&server, &protocol::log(task), Some(TOKEN));
    let log = String::from_utf8(log).unwrap();
    let line = log
        .lines()
        .find(|l| l.contains("1 artifact sent to the server"))
        .unwrap_or_else(|| panic!("{log}"));
    assert!(line.contains("(2 files; 2 files of "), "{line}");
    let sent: f64 = line
        .rsplit_once(" new, ")
        .and_then(|(_, rest)| rest.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("{line}"));
    // About 64 KB of noise and 100 KB of text: a good deal less than both.
    assert!(line.ends_with("KB sent compressed)"), "{line}");
    assert!(sent < 100.0, "{line}");
    let kept = std::fs::read(
        data.join("artifacts/blobs")
            .join(&log_file.sha256[..2])
            .join(&log_file.sha256),
    )
    .unwrap();
    assert_eq!(kept.len() as u64, log_file.size);
    assert!(kept.starts_with(b"line 1 of the build log\n"));

    // Served as gzip to whoever takes it, when it shrinks; as it is otherwise.
    let path = protocol::artifact_file(task, "out", "build.log");
    let (head, body) = raw(&server, &path, "gzip, deflate");
    assert!(
        head.starts_with("http/1.0 200") || head.starts_with("http/1.1 200"),
        "{head}"
    );
    assert!(head.contains("content-encoding: gzip"), "{head}");
    assert!(head.contains("vary: accept-encoding"), "{head}");
    assert!(
        head.contains(&format!("x-checksum-sha256: {}", log_file.sha256)),
        "{head}"
    );
    assert!((body.len() as u64) * 5 < log_file.size, "{}", body.len());
    let mut inflated = Vec::new();
    flate2::read::GzDecoder::new(&body[..])
        .read_to_end(&mut inflated)
        .unwrap();
    assert_eq!(inflated, kept);
    let (head, body) = raw(&server, &path, "identity");
    assert!(!head.contains("content-encoding"), "{head}");
    assert!(
        head.contains(&format!("content-length: {}", log_file.size)),
        "{head}"
    );
    assert_eq!(body, kept);
    let (head, _) = raw(&server, &path, "gzip;q=0");
    assert!(!head.contains("content-encoding"), "{head}");
    let noisy = protocol::artifact_file(task, "out", "noise.bin");
    let (head, body) = raw(&server, &noisy, "gzip");
    assert!(!head.contains("content-encoding"), "{head}");
    assert_eq!(body.len() as u64, noise.size);
    // A client that decodes gzip gets the file, whole.
    let (code, body, _) = download(&server, &path, Some(TOKEN));
    assert_eq!(code, 200);
    assert_eq!(body, kept);

    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

/// The newest version of an artifact, at an address that does not change: of a
/// branch, of a job, kept by a job that passed.
#[test]
fn the_newest_version_of_an_artifact_has_a_stable_address() {
    let data = temp("latest-data");
    let server = start(data.clone(), Vec::new());
    let repo = temp("latest-repo");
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
    std::fs::write(repo.join("README"), "app\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let os = std::env::consts::OS;
    // Version N of the app, on a branch; the last one fails, its artifact kept all the
    // same (when: always).
    let submit = |version: u32, branch: &str, fails: bool| -> u64 {
        let workflow = format!(
            r#"jobs:
  build:
    runner: {os}
    steps:
      - run: mkdir -p out && printf 'version {version}\n' > out/app{}
      - artifact: {{ upload: out, name: app, when: always }}
"#,
            if fails { " && exit 1" } else { "" }
        );
        http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow,
                source: Source {
                    repository: repo.display().to_string(),
                    revision: commit.clone(),
                },
                branch: Some(branch.into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json::<protocol::Submitted>()
            .unwrap()
            .pipeline
    };
    let work = temp("latest-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let mut ids = Vec::new();
    for (version, branch, fails) in [
        (1, "main", false),
        (2, "main", false),
        (3, "dev", false),
        (4, "main", true),
    ] {
        let id = submit(version, branch, fails);
        let started = Instant::now();
        while view(&server, id).outcome.is_none() {
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        ids.push(id);
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    assert_eq!(view(&server, ids[3]).outcome, Some(Outcome::Failed));
    assert_eq!(view(&server, ids[3]).jobs[0].artifacts.len(), 1);

    let latest = |query: &str| -> (u16, String) {
        let mut response = http()
            .get(format!(
                "{server}{}{query}",
                protocol::latest_artifact("app")
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        (
            response.status().as_u16(),
            response.body_mut().read_to_string().unwrap(),
        )
    };
    // Of main: the second (the fourth failed); of any branch: the third.
    let (code, body) = latest("?branch=main");
    assert_eq!(code, 200, "{body}");
    let entry: protocol::ArtifactEntry = serde_json::from_str(&body).unwrap();
    assert_eq!(entry.pipeline, ids[1]);
    assert_eq!(entry.job_id, "build");
    assert_eq!(entry.branch.as_deref(), Some("main"));
    assert_eq!(entry.commit, commit);
    let (_, body) = latest("");
    let entry: protocol::ArtifactEntry = serde_json::from_str(&body).unwrap();
    assert_eq!(entry.pipeline, ids[2]);
    let (_, body) = latest("?job=build&project=nobody/else");
    assert!(
        body.contains("no artifact app kept by a job that passed (project nobody/else, job build)"),
        "{body}"
    );
    let (code, body) = latest("?branch=nope&job=build");
    assert_eq!(code, 404);
    assert!(
        body.contains("no artifact app kept by a job that passed (branch nope, job build)"),
        "{body}"
    );

    // A file of it, at an address that does not change, saying where it comes from.
    let file = |branch: &str| {
        http()
            .get(format!(
                "{server}{}?branch={branch}",
                protocol::latest_artifact_file("app", "app")
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
    };
    let mut response = file("main");
    assert_eq!(response.status(), 200);
    let header = |r: &ureq::http::Response<ureq::Body>, name: &str| {
        r.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    assert_eq!(
        header(&response, "x-runix-pipeline"),
        Some(ids[1].to_string())
    );
    assert_eq!(header(&response, "x-runix-job").as_deref(), Some("build"));
    assert_eq!(header(&response, "x-runix-commit"), Some(commit.clone()));
    assert_eq!(response.body_mut().read_to_string().unwrap(), "version 2\n");
    let mut response = file("dev");
    assert_eq!(response.body_mut().read_to_string().unwrap(), "version 3\n");
    let response = http()
        .get(format!(
            "{server}{}",
            protocol::latest_artifact_file("app", "missing")
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(response.status(), 404);
    assert!(header(&response, "x-runix-pipeline").is_none());
    assert_eq!(
        download(&server, &protocol::latest_artifact("app"), None).0,
        401
    );

    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

/// The files a report names are read only for the agent that runs the job: whoever has no
/// secret of one is refused before.
#[cfg(unix)]
#[test]
fn a_report_of_nobody_reads_no_file() {
    let data = temp("unread");
    // 100 GB of nothing (sparse): read, they take many seconds.
    let sha256 = "ab".repeat(32);
    let blob = data.join("artifacts/blobs/ab").join(&sha256);
    std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
    std::fs::File::create(&blob)
        .unwrap()
        .set_len(100_000_000_000)
        .unwrap();
    let server = start(data.clone(), vec![runix_artifacts::Hash::Sha512]);
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let r = http
        .post(format!("{server}/api/v1/agents/jobs/1/0/finish"))
        .header("Authorization", "Bearer not-an-agent")
        .send_json(serde_json::json!({
            "result": {
                "id": "build", "status": "Passed", "attempts": 1,
                "duration": { "secs": 1, "nanos": 0 }, "log": null, "artifacts": [],
            },
            "artifacts": [{
                "name": "dist",
                "files": [{ "path": "app", "sha256": sha256, "size": 100_000_000_000u64 }],
            }],
        }))
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    let _ = std::fs::remove_dir_all(&data);
}
