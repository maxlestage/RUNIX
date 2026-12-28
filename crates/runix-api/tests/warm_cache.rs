//! The cache of the agents, on a real server, real agents and a real Git repository: an
//! agent keeps the cache of a job from one clone to the next, the server sends the job
//! back to the machine that holds its cache, and the result is reused there.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::Config;
use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "test-warm-cache-token";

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
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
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

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-warm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A Git repository with one commit; returns its path and the commit.
fn repository() -> (PathBuf, String) {
    let dir = temp("repo");
    std::fs::write(dir.join("hello.txt"), "hello from git\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "first"]);
    let commit = git(&["rev-parse", "HEAD"]);
    (dir, commit)
}

/// A real agent, in a thread, until `stop`.
fn agent(server: &str, name: &str, stop: &Arc<AtomicBool>) -> PathBuf {
    let work = temp(name);
    let config = Config {
        projects: Vec::new(),
        server: server.to_owned(),
        token: TOKEN.into(),
        name: name.into(),
        capacity: 1,
        work: work.clone(),
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
    };
    let mut profile = runix_runner_agent::detect(&work);
    // Both agents measure the load of this computer, at two moments: between them, it may
    // cross the limit from which a machine comes last. Here, only the cache decides.
    profile.machine.cpus = 10_000;
    let stop = stop.clone();
    std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}));
    work
}

fn submit(server: &str, workflow: &str, source: &Source) -> u64 {
    let mut response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.to_owned(),
            source: source.clone(),
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    response
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline
}

fn get(server: &str, path: &str) -> ureq::http::Response<ureq::Body> {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
}

/// The pipeline, once it ended.
fn ended(server: &str, id: u64) -> PipelineView {
    let start = Instant::now();
    loop {
        let view: PipelineView = get(server, &protocol::pipeline(id))
            .body_mut()
            .read_json()
            .unwrap();
        if view.outcome.is_some() {
            return view;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the pipeline never ended: {view:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log(server: &str, pipeline: u64) -> String {
    get(server, &protocol::log(protocol::Task { pipeline, job: 0 }))
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn a_job_goes_back_to_the_machine_that_holds_its_cache_and_is_reused_there() {
    let server = start();
    let (repo, commit) = repository();
    let source = Source {
        repository: repo.display().to_string(),
        revision: commit,
    };
    let os = std::env::consts::OS;
    let workflow = format!(
        "pipeline:\n  name: cached\n  jobs:\n    build:\n      runner: {os}\n      cache: true\n      steps:\n        - checkout\n        - run: cat hello.txt\n"
    );
    let stop = Arc::new(AtomicBool::new(false));

    // Alone, the first machine runs it, and keeps its result out of the clone.
    let warm_work = agent(&server, "warm-box", &stop);
    let first = submit(&server, &workflow, &source);
    let view = ended(&server, first);
    assert_eq!(
        view.jobs[0].state,
        JobState::Done(Status::Passed),
        "{}",
        log(&server, first)
    );
    assert_eq!(view.jobs[0].agent.as_deref(), Some("warm-box"));
    assert!(log(&server, first).contains("cache: result recorded"));
    let kept = runix_runner::cache_dir(&warm_work.join("job"), &source.repository);
    assert!(
        std::fs::read_dir(&kept).unwrap().count() > 0,
        "nothing in {}",
        kept.display()
    );

    // Another machine, free as well: the job goes back where its cache is, and its
    // result is reused there, from the first run.
    let _cold_work = agent(&server, "cold-box", &stop);
    let start = Instant::now();
    loop {
        let agents: Vec<protocol::AgentView> = get(&server, protocol::AGENTS)
            .body_mut()
            .read_json()
            .unwrap();
        if agents.iter().filter(|a| a.online).count() == 2 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{agents:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    for _ in 0..3 {
        let again = submit(&server, &workflow, &source);
        let view = ended(&server, again);
        let said = log(&server, again);
        assert_eq!(view.jobs[0].agent.as_deref(), Some("warm-box"), "{said}");
        assert_eq!(
            view.jobs[0].state,
            JobState::Done(Status::Reused(u32::try_from(first).unwrap())),
            "{said}"
        );
        assert!(
            said.contains("placed on warm-box, which holds its cache"),
            "{said}"
        );
    }
    stop.store(true, Ordering::Relaxed);
}
