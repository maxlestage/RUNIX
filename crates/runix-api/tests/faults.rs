//! RUNIX LAB: faults injected into a real server, with a real agent, and their real
//! effects.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{
    self, AgentView, FaultKind, FaultRequest, JobState, PipelineView, Source, Submit, Submitted,
    Task,
};

const TOKEN: &str = "faults-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-fault-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(lab: bool, offline_after: Duration) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after,
        webhook_secret: None,
        data: temp(if lab { "data-lab" } else { "data" }),
        lab,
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

fn fault(
    server: &str,
    kind: FaultKind,
    target: Option<&str>,
    ms: Option<u64>,
    code: Option<i32>,
) -> u16 {
    http()
        .post(format!("{server}{}", protocol::FAULTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(FaultRequest {
            kind,
            target: target.map(str::to_owned),
            ms,
            code,
            duration: None,
        })
        .unwrap()
        .status()
        .as_u16()
}

fn clear(server: &str) {
    let r = http()
        .delete(format!("{server}{}", protocol::FAULTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 204);
}

fn get<T: serde::de::DeserializeOwned>(server: &str, path: &str) -> T {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

fn submit(server: &str, workflow: &str, source: &Source) -> u64 {
    http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
            source: source.clone(),
            branch: None,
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

fn finished(server: &str, id: u64) -> PipelineView {
    let started = Instant::now();
    loop {
        let v: PipelineView = get(server, &protocol::pipeline(id));
        if v.outcome.is_some() {
            return v;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "timed out: {v:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log(server: &str, id: u64) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(Task {
                pipeline: id,
                job: 0
            })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn injected_faults_have_real_effects_and_clear_away() {
    let server = start(true, Duration::from_secs(2));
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
    let workflow = |job: &str| {
        format!(
            "jobs:\n  {job}:\n    runner: {os}\n    steps:\n      - run: mkdir -p out && echo built > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
        )
    };

    let work = temp("work");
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

    // A job that fails, with the exit code asked for.
    assert_eq!(
        fault(&server, FaultKind::JobFail, Some("test"), None, Some(42)),
        201
    );
    let failed = finished(&server, submit(&server, &workflow("test"), &source));
    assert_eq!(
        failed.jobs[0].state,
        JobState::Done(Status::Failed {
            step: 1,
            code: Some(42)
        })
    );
    assert!(log(&server, failed.id).contains("fault injected"));
    // Another job is not touched.
    let other = finished(&server, submit(&server, &workflow("build"), &source));
    assert_eq!(other.jobs[0].state, JobState::Done(Status::Passed));
    clear(&server);

    // A job that runs out of time.
    fault(&server, FaultKind::JobTimeout, Some("test"), None, None);
    let slow = finished(&server, submit(&server, &workflow("test"), &source));
    assert_eq!(
        slow.jobs[0].state,
        JobState::Done(Status::TimedOut { step: 1 })
    );
    clear(&server);

    // The artifact store is full: the artifacts of the job are not kept, and it fails (a new
    // content: one already stored needs no room, deduplicated).
    fault(&server, FaultKind::DiskFull, None, None, None);
    let fresh = format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: mkdir -p out && od -An -N16 -tx1 /dev/urandom > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
    );
    let full = finished(&server, submit(&server, &fresh, &source));
    assert_eq!(
        full.jobs[0].state,
        JobState::Done(Status::Failed {
            step: 0,
            code: None
        })
    );
    assert!(full.jobs[0].artifacts.is_empty());
    assert!(
        log(&server, full.id).contains("disk full"),
        "{}",
        log(&server, full.id)
    );
    clear(&server);

    // Every answer comes late.
    fault(&server, FaultKind::NetworkLatency, None, Some(400), None);
    let started = Instant::now();
    let _: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert!(started.elapsed() >= Duration::from_millis(400));
    clear(&server);
    let started = Instant::now();
    let _: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert!(started.elapsed() < Duration::from_millis(400));

    // The machine is cut off: it is lost, and the job waits; cleared, it comes back
    // and runs it.
    fault(
        &server,
        FaultKind::MachineOffline,
        Some("machine-a"),
        None,
        None,
    );
    let waiting = submit(&server, &workflow("build"), &source);
    std::thread::sleep(Duration::from_millis(2600));
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert!(!agents[0].online, "{agents:?}");
    let v: PipelineView = get(&server, &protocol::pipeline(waiting));
    assert_eq!(v.jobs[0].state, JobState::Queued);
    let faults: Vec<protocol::Fault> = get(&server, protocol::FAULTS);
    assert_eq!(faults.len(), 1);
    clear(&server);
    let back = finished(&server, waiting);
    assert_eq!(back.jobs[0].state, JobState::Done(Status::Passed));
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert!(agents[0].online);

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

#[test]
fn a_server_without_the_lab_refuses_every_fault() {
    let server = start(false, Duration::from_secs(30));
    assert_eq!(fault(&server, FaultKind::DiskFull, None, None, None), 404);
    // And a machine fault needs its machine, on a lab server.
    let lab = start(true, Duration::from_secs(30));
    assert_eq!(
        fault(&lab, FaultKind::MachineOffline, None, None, None),
        400
    );
}
