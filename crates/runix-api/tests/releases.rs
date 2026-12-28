//! Releases through a real server and a real agent: made from a pipeline, with the
//! checksums of its artifacts and its provenance; drafted, published, unpublished.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, NewRelease, PipelineView, Release, ReleaseState, Source, Submit, Submitted,
};

const TOKEN: &str = "releases-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-rel-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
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
        .max_redirects(0)
        .build()
        .into()
}

fn submit(server: &str, workflow: &str, source: &Source) -> u64 {
    http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
            source: source.clone(),
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline
}

fn done(server: &str, id: u64) -> PipelineView {
    let started = Instant::now();
    loop {
        let v: PipelineView = http()
            .get(format!("{server}{}", protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if v.outcome.is_some() {
            return v;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Status and body of a release request.
fn release(server: &str, request: NewRelease) -> (u16, String) {
    let mut r = http()
        .post(format!("{server}{}", protocol::RELEASES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(request)
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn action(server: &str, version: &str, what: &str) -> (u16, String) {
    let mut r = http()
        .post(format!("{server}{}/{what}", protocol::release(version)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

#[test]
fn a_release_carries_its_checksums_and_provenance_and_is_published_with_care() {
    let server = start();
    let repo = temp("repo");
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
    let os = std::env::consts::OS;
    let good = format!(
        "pipeline:\n  name: app\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: mkdir -p out && printf 'binary 1.0\\n' > out/app\n        - artifact: {{ upload: out, name: dist }}\n"
    );
    let next = format!(
        "pipeline:\n  name: app\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: mkdir -p out && printf 'binary 1.1\\n' > out/app && printf 'read me\\n' > out/README\n        - artifact: {{ upload: out, name: dist }}\n"
    );
    let bad = format!("jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: exit 1\n");
    let hybrid = format!(
        "jobs:\n  linux:\n    runner: {os}\n    steps:\n      - run: 'true'\n  ios:\n    machine: {{ os: macos, execution: simulated }}\n    steps:\n      - run: xcodebuild archive -scheme App\n"
    );

    let work = temp("work");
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
    let passed = submit(&server, &good, &source);
    let built = done(&server, passed);
    let failed = submit(&server, &bad, &source);
    done(&server, failed);
    let mixed = submit(&server, &hybrid, &source);
    done(&server, mixed);
    let later = submit(&server, &next, &source);
    let rebuilt = done(&server, later);
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    let new = |version: &str, pipeline: u64, simulated: bool| NewRelease {
        version: version.into(),
        pipeline,
        notes: None,
        simulated,
    };
    // A release of the passed pipeline: a draft, with checksums and provenance.
    let (code, body) = release(&server, new("1.0.0", passed, false));
    assert_eq!(code, 201, "{body}");
    let r: Release = serde_json::from_str(&body).unwrap();
    assert_eq!(r.state, ReleaseState::Draft);
    assert!(!r.simulated);
    assert_eq!(r.assets.len(), 1);
    let file = &built.jobs[0].artifacts[0].files[0];
    assert_eq!(
        (r.assets[0].path.as_str(), &r.assets[0].sha256),
        ("app", &file.sha256)
    );
    assert_eq!(r.provenance.commit, source.revision);
    assert_eq!(r.provenance.pipeline, passed);
    assert_eq!(r.provenance.jobs[0].agent.as_deref(), Some("builder"));
    assert!(
        r.provenance.jobs[0]
            .tools
            .iter()
            .any(|t| t.name == "system")
    );
    assert!(
        r.notes.contains(&format!("Built by pipeline #{passed}")),
        "{}",
        r.notes
    );
    let mut sums = http()
        .get(format!("{server}{}/SHA256SUMS", protocol::release("1.0.0")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(
        sums.body_mut().read_to_string().unwrap(),
        format!("{}  dist/app\n", file.sha256)
    );

    // Refused: a version made twice, a version that is not one, a failed pipeline, a
    // hybrid pipeline as a real release.
    assert_eq!(release(&server, new("1.0.0", passed, false)).0, 409);
    assert_eq!(release(&server, new("latest", passed, false)).0, 400);
    let (code, body) = release(&server, new("1.0.1", failed, false));
    assert_eq!(code, 409);
    assert!(body.contains("failed"), "{body}");
    let (code, body) = release(&server, new("1.0.2", mixed, false));
    assert_eq!(code, 409);
    assert!(body.contains("simulated"), "{body}");
    assert_eq!(release(&server, new("1.0.3", 99, false)).0, 404);

    // A simulated release of it: made, never published.
    let (code, body) = release(&server, new("1.1.0-sim", mixed, true));
    assert_eq!(code, 201, "{body}");
    let sim: Release = serde_json::from_str(&body).unwrap();
    assert!(sim.simulated);
    assert!(sim.notes.contains("(simulated)"));
    let (code, body) = action(&server, "1.1.0-sim", "publish");
    assert_eq!(code, 409);
    assert!(body.contains("never published"));

    // Published, unpublished, published again; never deleted.
    let (code, body) = action(&server, "1.0.0", "publish");
    assert_eq!(code, 200);
    let published: Release = serde_json::from_str(&body).unwrap();
    assert_eq!(published.state, ReleaseState::Published);
    assert!(published.published_at.is_some());
    // Signed when published, with the key the server says; a draft is not.
    assert_eq!(r.signature, None);
    let key: protocol::SigningKeyView = http()
        .get(format!("{server}{}", protocol::SIGNING_KEY))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(key.algorithm, "ed25519");
    assert_eq!(
        published.signed_by.as_deref(),
        Some(key.public_key.as_str())
    );
    let signature = published.signature.clone().expect("signed");
    runix_secrets::verify(&key.public_key, &published.statement(), &signature).unwrap();
    assert!(
        published
            .statement()
            .contains(&format!("{}  dist/app", file.sha256))
    );
    // Anything changed, and the signature no longer holds: a file, the commit.
    let mut forged = published.clone();
    forged.assets[0].sha256 = "0".repeat(64);
    assert!(runix_secrets::verify(&key.public_key, &forged.statement(), &signature).is_err());
    let mut forged = published.clone();
    forged.provenance.commit = "0".repeat(40);
    assert!(runix_secrets::verify(&key.public_key, &forged.statement(), &signature).is_err());
    assert_eq!(action(&server, "1.0.0", "unpublish").0, 200);
    assert_eq!(action(&server, "1.0.0", "unpublish").0, 409);
    assert_eq!(action(&server, "1.0.0", "publish").0, 200);
    let list: Vec<Release> = http()
        .get(format!("{server}{}", protocol::RELEASES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(
        list.iter().map(|r| r.version.as_str()).collect::<Vec<_>>(),
        ["1.1.0-sim", "1.0.0"]
    );

    // The web interface: the releases, a release, unpublished from there.
    let login = http()
        .post(format!("{server}/login"))
        .send_form([("token", TOKEN)])
        .unwrap();
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let page = |path: &str| {
        http()
            .get(format!("{server}{path}"))
            .header("Cookie", &cookie)
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap()
    };
    let html = page("/releases");
    assert!(html.contains("1.0.0") && html.contains("published") && html.contains("simulated"));
    let html = page("/releases/1.0.0");
    assert!(
        html.contains(&file.sha256) && html.contains("Unpublish"),
        "{html}"
    );
    let changed = http()
        .post(format!("{server}/releases/1.0.0/unpublish"))
        .header("Cookie", &cookie)
        .send_empty()
        .unwrap();
    assert_eq!(changed.status(), 303);
    assert!(page("/releases/1.0.0").contains("badge warn\">unpublished"));
    assert!(!page("/releases/1.1.0-sim").contains("<button>Publish"));

    // Two releases compared: the file that changed, the one added; the same commit.
    let (code, body) = release(&server, new("1.1.0", later, false));
    assert_eq!(code, 201, "{body}");
    let compare = |from: &str, to: &str| {
        let mut r = http()
            .get(format!(
                "{server}{}",
                protocol::release_comparison(from, to)
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    };
    let (code, body) = compare("1.0.0", "1.1.0");
    assert_eq!(code, 200, "{body}");
    let c: protocol::ReleaseComparison = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (c.from.version.as_str(), c.to.version.as_str()),
        ("1.0.0", "1.1.0")
    );
    assert_eq!((c.from.pipeline, c.to.pipeline), (passed, later));
    assert_eq!(c.from.commit, c.to.commit);
    let sha = |name: &str| {
        rebuilt.jobs[0].artifacts[0]
            .files
            .iter()
            .find(|f| f.path == name)
            .unwrap()
            .sha256
            .clone()
    };
    let files: Vec<(&str, protocol::Change, Option<&str>, Option<&str>)> = c
        .files
        .iter()
        .map(|f| {
            (
                f.name.as_str(),
                f.change,
                f.before.as_ref().map(|b| b.0.as_str()),
                f.after.as_ref().map(|a| a.0.as_str()),
            )
        })
        .collect();
    let (app, readme) = (sha("app"), sha("README"));
    assert_eq!(
        files,
        [
            (
                "dist/README",
                protocol::Change::Added,
                None,
                Some(readme.as_str())
            ),
            (
                "dist/app",
                protocol::Change::Changed,
                Some(file.sha256.as_str()),
                Some(app.as_str())
            ),
        ]
    );
    assert_eq!(c.same_files, 0);
    // The same build job, on the same machine: nothing else differs.
    assert!(c.jobs.is_empty() && c.tools.is_empty(), "{c:?}");
    // A release with itself: all the same.
    let (_, body) = compare("1.1.0", "1.1.0");
    let c: protocol::ReleaseComparison = serde_json::from_str(&body).unwrap();
    assert_eq!((c.files.len(), c.same_files), (0, 2));
    // The simulated one: other jobs, no file.
    let (_, body) = compare("1.0.0", "1.1.0-sim");
    let c: protocol::ReleaseComparison = serde_json::from_str(&body).unwrap();
    let jobs: Vec<(&str, protocol::Change)> =
        c.jobs.iter().map(|j| (j.id.as_str(), j.change)).collect();
    assert_eq!(
        jobs,
        [
            ("linux", protocol::Change::Added),
            ("ios", protocol::Change::Added),
            ("build", protocol::Change::Removed),
        ]
    );
    assert_eq!(c.files[0].change, protocol::Change::Removed);
    let (code, body) = compare("1.0.0", "9.9.9");
    assert_eq!(code, 404);
    assert!(body.contains("no release 9.9.9"), "{body}");
}
