//! Release lineage, for real: a release built by a real agent (its tests, two artifacts,
//! one of them its SBOM), published, deployed to an environment; its lineage links the
//! commit, the pipeline, the job, the artifacts, the SBOM, the signature and the
//! deployment, and holds. A file of the server changed since: the link breaks there.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_deploy::{DeployRequest, DeploymentState, DeploymentView, Environment, Strategy};
use runix_runner::protocol::{
    self, Lineage, LinkCheck, NewRelease, PipelineView, Source, Submit, Submitted,
};

const TOKEN: &str = "lineage-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-lineage-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(data: &Path) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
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

struct Api(String);

impl Api {
    fn http() -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into()
    }

    fn send<B: serde::Serialize>(&self, method: &str, path: &str, body: &B) -> (u16, String) {
        let url = format!("{}{path}", self.0);
        let auth = format!("Bearer {TOKEN}");
        let mut r = match method {
            "PUT" => Api::http()
                .put(url)
                .header("Authorization", &auth)
                .send_json(body),
            _ => Api::http()
                .post(url)
                .header("Authorization", &auth)
                .send_json(body),
        }
        .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    }

    fn get(&self, path: &str) -> (u16, String) {
        let mut r = Api::http()
            .get(format!("{}{path}", self.0))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    }

    fn lineage(&self, version: &str) -> Lineage {
        let (code, body) = self.get(&format!("{}/lineage", protocol::release(version)));
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }
}

fn check<'a>(l: &'a Lineage, kind: &str, name: &str) -> &'a LinkCheck {
    &l.links
        .iter()
        .find(|k| k.kind == kind && k.name == name)
        .unwrap_or_else(|| panic!("{kind} {name} in {l:#?}"))
        .check
}

#[test]
fn a_release_is_traced_from_its_commit_to_where_it_runs() {
    let data = temp("data");
    let server = start(&data);
    let api = Api(server.clone());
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
    std::fs::write(
        repo.join("bom.json"),
        serde_json::json!({
            "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1,
            "components": [
                { "type": "library", "name": "serde", "version": "1.0.228", "purl": "pkg:cargo/serde@1.0.228" },
                { "type": "library", "name": "tokio", "version": "1.48.0", "purl": "pkg:cargo/tokio@1.48.0" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "lineage-agent".into(),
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

    let workflow = format!(
        r#"jobs:
  build:
    runner: {os}
    steps:
      - checkout
      - run: |
          mkdir -p dist sbom && echo app > dist/app && cp bom.json sbom/
          printf '<testsuites><testsuite name="app"><testcase classname="app" name="health" time="0.01"/></testsuite></testsuites>' > junit.xml
      - tests: junit.xml
      - artifact: {{ upload: dist, name: dist }}
      - artifact: {{ upload: sbom, name: sbom }}
"#
    );
    let (code, body) = api.send(
        "POST",
        protocol::PIPELINES,
        &Submit {
            workflow,
            source: source.clone(),
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        },
    );
    assert_eq!(code, 200, "{body}");
    let pipeline = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let started = Instant::now();
    let view = loop {
        let v: PipelineView =
            serde_json::from_str(&api.get(&protocol::pipeline(pipeline)).1).unwrap();
        if v.outcome.is_some() {
            break v;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(
        view.outcome,
        Some(runix_executor::Outcome::Passed),
        "{view:?}"
    );
    for version in ["1.0.0", "2.0.0"] {
        let (code, body) = api.send(
            "POST",
            protocol::RELEASES,
            &NewRelease {
                version: version.into(),
                pipeline,
                notes: None,
                simulated: false,
            },
        );
        assert_eq!(code, 201, "{body}");
    }
    let (code, body) = api.send(
        "POST",
        &format!("{}/publish", protocol::release("1.0.0")),
        &(),
    );
    assert_eq!(code, 200, "{body}");

    // Deployed to staging.
    let staging = Environment {
        name: "staging".into(),
        strategy: Strategy::Rolling,
        instances: 1,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: "true".into(),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: None,
        stop: None,
        switch: None,
        runner: os.into(),
        approval: false,
        locked: false,
        published_only: true,
        check_timeout: None,
        auto_rollback: false,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: None,
    };
    let (code, body) = api.send("PUT", &protocol::environment("staging"), &staging);
    assert_eq!(code, 201, "{body}");
    let (code, body) = api.send(
        "POST",
        &format!("{}/deploy", protocol::environment("staging")),
        &DeployRequest {
            version: "1.0.0".into(),
        },
    );
    assert_eq!(code, 201, "{body}");
    let id = serde_json::from_str::<DeploymentView>(&body)
        .unwrap()
        .deployment
        .id;
    let started = Instant::now();
    loop {
        let v: DeploymentView =
            serde_json::from_str(&api.get(&protocol::deployment(id)).1).unwrap();
        if v.deployment.state == DeploymentState::Succeeded {
            break;
        }
        assert_eq!(v.deployment.state, DeploymentState::Running, "{v:?}");
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    // From the commit to where it runs, every link holds.
    let l = api.lineage("1.0.0");
    assert!(l.holds, "{l:#?}");
    let kinds: Vec<(&str, &str)> = l
        .links
        .iter()
        .map(|k| (k.kind.as_str(), k.name.as_str()))
        .collect();
    let key = l.links.last().unwrap().name.as_str();
    assert_eq!(
        kinds,
        [
            ("commit", source.revision.as_str()),
            ("pipeline", format!("#{pipeline}").as_str()),
            ("job", "build"),
            ("artifact", "build/dist"),
            ("artifact", "build/sbom"),
            ("sbom", "sbom/bom.json"),
            ("signature", key),
        ]
    );
    assert_eq!(key.len(), 64);
    assert!(
        l.links.iter().all(|k| k.check == LinkCheck::Holds),
        "{l:#?}"
    );
    assert_eq!(
        l.links[0].detail,
        format!("{} · branch main", source.repository)
    );
    assert_eq!(l.links[1].detail, "main · passed");
    assert!(
        l.links[2]
            .detail
            .starts_with("passed · on lineage-agent · tests 1 passed, 0 failed, 0 skipped"),
        "{}",
        l.links[2].detail
    );
    assert_eq!(l.links[3].detail, "1 file, 4 bytes");
    assert_eq!(l.links[5].detail, "cyclonedx · 2 packages");
    assert_eq!(l.deployments.len(), 1, "{l:#?}");
    let d = &l.deployments[0];
    assert_eq!(
        (d.environment.as_str(), d.kind.as_str(), d.state.as_str()),
        ("staging", "deploy", "succeeded")
    );
    assert_eq!(d.check, LinkCheck::Holds);
    assert_eq!(l.active_in, ["staging"]);

    // A draft: not signed yet, never deployed; nothing is broken.
    let draft = api.lineage("2.0.0");
    assert!(draft.holds, "{draft:#?}");
    assert_eq!(
        check(&draft, "signature", ""),
        &LinkCheck::Unchecked("a draft: signed when it is published".into())
    );
    assert!(draft.deployments.is_empty() && draft.active_in.is_empty());

    // The file of `dist/app` changed on the disk of the server: the lineage breaks at
    // that artifact, and only there.
    let sha = &view.jobs[0].artifacts[0].files[0].sha256;
    let blob = data.join("artifacts/blobs").join(&sha[..2]).join(sha);
    std::fs::write(&blob, "evil\n").unwrap();
    let l = api.lineage("1.0.0");
    assert!(!l.holds);
    match check(&l, "artifact", "build/dist") {
        LinkCheck::Broken(why) => assert!(why.starts_with("app: damaged"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(check(&l, "artifact", "build/sbom"), &LinkCheck::Holds);
    assert_eq!(check(&l, "signature", key), &LinkCheck::Holds);

    let (code, _) = api.get(&format!("{}/lineage", protocol::release("9.9.9")));
    assert_eq!(code, 404);
}
