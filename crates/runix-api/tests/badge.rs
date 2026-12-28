//! The badge of a branch, served by a real server whose pipelines a real agent runs:
//! what it says follows the last pipeline of its branch that ended.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "badge-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-badge-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

struct Lab {
    server: String,
    source: Source,
    stop: Arc<AtomicBool>,
    agent: Option<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
}

impl Lab {
    fn start(name: &str, public_badges: bool) -> Lab {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let config = runix_api::Config {
            tokens: vec![TOKEN.to_owned()],
            offline_after: Duration::from_secs(30),
            webhook_secret: None,
            data: temp(&format!("{name}-data")),
            lab: false,
            limits: runix_api::Limits::default(),
            retention: runix_api::Retention::default(),
            otlp: None,
            policy: runix_api::Policy {
                public_badges,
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
        let work = temp(&format!("{name}-work"));
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let agent =
            std::thread::spawn(move || runix_runner::serve(&config, &profile, &stopping, &|_| {}));
        Lab {
            server,
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            stop,
            agent: Some(agent),
        }
    }

    fn submit(&self, branch: &str, workflow: &str) -> u64 {
        let mut r = http()
            .post(format!("{}{}", self.server, protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: workflow
                    .replace("runner: here", &format!("runner: {}", std::env::consts::OS)),
                source: self.source.clone(),
                branch: Some(branch.to_owned()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap();
        r.body_mut().read_json::<Submitted>().unwrap().pipeline
    }

    fn view(&self, id: u64) -> PipelineView {
        http()
            .get(format!("{}{}", self.server, protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    }

    /// Waits for a pipeline to end.
    fn ended(&self, id: u64) -> PipelineView {
        let started = Instant::now();
        loop {
            let view = self.view(id);
            if view.outcome.is_some() {
                return view;
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "never ended: {id}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The status, type and text of a badge, asked for with the query given.
    fn get(&self, query: &str, header: Option<&str>) -> (u16, String, String) {
        let mut request = http().get(format!("{}/badge.svg{query}", self.server));
        if let Some(token) = header {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let mut r = request.call().unwrap();
        let kind = r
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        (
            r.status().as_u16(),
            kind,
            r.body_mut().read_to_string().unwrap(),
        )
    }

    /// What the badge says (`build: passing`), with the server's token.
    fn says(&self, query: &str) -> String {
        let sep = if query.is_empty() { "?" } else { "&" };
        let (code, kind, svg) = self.get(&format!("{query}{sep}token={TOKEN}"), None);
        assert_eq!(
            (code, kind.as_str()),
            (200, "image/svg+xml;charset=utf-8"),
            "{svg}"
        );
        svg.split("aria-label=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap_or_else(|| panic!("no label: {svg}"))
            .to_owned()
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

const PASS: &str = "jobs:\n  build:\n    runner: here\n    steps: [{ run: 'true' }]\n";
const FAIL: &str = "jobs:\n  build:\n    runner: here\n    steps: [{ run: 'exit 3' }]\n";

#[test]
fn the_badge_of_a_branch_follows_its_last_pipeline_that_ended() {
    let lab = Lab::start("follow", false);

    // Read with a token only: in the header, or in its address (for an image).
    let (code, _, body) = lab.get("?branch=main", None);
    assert_eq!(code, 401, "{body}");
    let (code, _, body) = lab.get("?branch=main&token=not-a-token", None);
    assert_eq!(code, 401, "{body}");
    let (code, kind, _) = lab.get("?branch=main", Some(TOKEN));
    assert_eq!((code, kind.as_str()), (200, "image/svg+xml;charset=utf-8"));

    // Nothing ended yet.
    assert_eq!(lab.says("?branch=main"), "build: unknown");

    let passed = lab.submit("main", PASS);
    assert_eq!(
        lab.ended(passed).outcome,
        Some(runix_executor::Outcome::Passed)
    );
    assert_eq!(lab.says("?branch=main"), "build: passing");

    let failed = lab.submit("main", FAIL);
    assert_eq!(
        lab.ended(failed).outcome,
        Some(runix_executor::Outcome::Failed)
    );
    assert_eq!(lab.says("?branch=main"), "build: failing");

    // Another branch has its own badge.
    let feature = lab.submit("feature/login", PASS);
    lab.ended(feature);
    assert_eq!(lab.says("?branch=feature/login"), "build: passing");
    assert_eq!(lab.says("?branch=main"), "build: failing");
    assert_eq!(lab.says("?branch=nowhere"), "build: unknown");

    // A pipeline still running does not change it; cancelled, it does.
    let long = lab.submit(
        "main",
        "jobs:\n  build:\n    runner: here\n    steps: [{ run: 'sleep 30' }]\n",
    );
    let started = Instant::now();
    while lab.view(long).jobs[0].state != protocol::JobState::Running {
        assert!(started.elapsed() < Duration::from_secs(30), "never ran");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(lab.says("?branch=main"), "build: failing");
    let mut r = http()
        .post(format!("{}/api/v1/pipelines/{long}/cancel", lab.server))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        200,
        "{}",
        r.body_mut().read_to_string().unwrap()
    );
    lab.ended(long);
    assert_eq!(lab.says("?branch=main"), "build: cancelled");

    // The pipelines of one name only, and a label of its own.
    let docs = lab.submit(
        "main",
        "name: docs\njobs:\n  site:\n    runner: here\n    steps: [{ run: 'true' }]\n",
    );
    assert_eq!(lab.ended(docs).name, "docs");
    assert_eq!(lab.says("?branch=main"), "build: passing");
    let named = lab.view(failed).name;
    assert_eq!(
        lab.says(&format!("?branch=main&pipeline={named}&label=tests")),
        "tests: cancelled"
    );
    assert_eq!(
        lab.says("?branch=main&pipeline=docs&label=docs"),
        "docs: passing"
    );

    // A token limited to projects says nothing of the others, not even their names.
    let mut limited = http()
        .post(format!("{}{}", lab.server, protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({
            "name": "elsewhere", "role": "viewer", "projects": ["acme/app"],
        }))
        .unwrap();
    let limited: serde_json::Value = limited.body_mut().read_json().unwrap();
    let (code, _, svg) = lab.get("?branch=main", limited["token"].as_str());
    assert_eq!(code, 200);
    assert!(svg.contains("aria-label=\"build: unknown\""), "{svg}");
}

#[test]
fn public_badges_need_no_token() {
    let lab = Lab::start("public", true);
    let passed = lab.submit("main", PASS);
    lab.ended(passed);
    let (code, kind, svg) = lab.get("?branch=main", None);
    assert_eq!((code, kind.as_str()), (200, "image/svg+xml;charset=utf-8"));
    assert!(svg.contains("aria-label=\"build: passing\""), "{svg}");
    // Only the badge: the rest still needs a token.
    let r = http()
        .get(format!("{}{}", lab.server, protocol::pipeline(passed)))
        .call()
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
}
