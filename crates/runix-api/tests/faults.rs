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
            percent: None,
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

/// A project of one commit.
fn project(name: &str) -> Source {
    let repo = temp(name);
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
    Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    }
}

/// A real agent of the server, in this process.
struct Machine {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Result<(), runix_runner::Error>>,
}

impl Machine {
    fn leaves(self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().unwrap().unwrap();
    }
}

fn agent(server: &str, name: &str) -> Machine {
    let work = temp(name);
    let config = runix_runner::Config {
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
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = stop.clone();
        let profile = runix_runner_agent::detect(&work);
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let begun = Instant::now();
    while !get::<Vec<AgentView>>(server, protocol::AGENTS)
        .iter()
        .any(|a| a.name == name && a.online)
    {
        assert!(begun.elapsed() < Duration::from_secs(30), "{name}");
        std::thread::sleep(Duration::from_millis(20));
    }
    Machine { stop, thread }
}

/// A fault in full: the answer, and what it says.
fn inject(server: &str, request: &FaultRequest) -> (u16, String) {
    let mut r = http()
        .post(format!("{server}{}", protocol::FAULTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(request)
        .unwrap();
    (
        r.status().as_u16(),
        r.body_mut().read_to_string().unwrap_or_default(),
    )
}

fn request(kind: FaultKind, target: Option<&str>) -> FaultRequest {
    FaultRequest {
        kind,
        target: target.map(str::to_owned),
        ms: None,
        code: None,
        percent: None,
        duration: None,
    }
}

/// What the server answers to a path: its status, or that the connection was cut.
fn asked(server: &str, path: &str) -> Result<u16, String> {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    r.body_mut().read_to_vec().map_err(|e| e.to_string())?;
    Ok(status)
}

#[test]
fn injected_faults_have_real_effects_and_clear_away() {
    let server = start(true, Duration::from_secs(2));
    let source = project("repo");
    let os = std::env::consts::OS;
    let workflow = |job: &str| {
        format!(
            "jobs:\n  {job}:\n    runner: {os}\n    steps:\n      - run: mkdir -p out && echo built > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
        )
    };

    let machine = agent(&server, "machine-a");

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

    machine.leaves();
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

#[test]
fn a_service_taken_away_takes_nothing_else_with_it() {
    let server = start(true, Duration::from_secs(30));
    let there = |path: &str| asked(&server, path);
    let caches = protocol::CACHES;
    let paths = [
        ("/api/v1/blobs/00", FaultKind::StorageUnavailable),
        (caches, FaultKind::CacheUnavailable),
        ("/v2/", FaultKind::RegistryUnavailable),
    ];
    for (path, kind) in &paths {
        assert_eq!(fault(&server, *kind, None, None, None), 201);
        for (other, its) in &paths {
            let is = there(other).unwrap();
            assert_eq!(is == 503, its == kind, "{path}: {other} answers {is}");
        }
        assert_eq!(there(protocol::PIPELINES), Ok(200));
        clear(&server);
        assert_ne!(there(path), Ok(503));
    }

    // The whole API: what clears the faults still answers.
    fault(&server, FaultKind::ApiFailure, None, None, None);
    assert_eq!(there(protocol::PIPELINES), Ok(503));
    assert_eq!(there(protocol::FAULTS), Ok(200));
    clear(&server);

    // Some of the requests, and one in two at that.
    let some = FaultRequest {
        percent: Some(50),
        ..request(FaultKind::ApiFailure, None)
    };
    assert_eq!(inject(&server, &some).0, 201);
    let lost = (0..200)
        .filter(|_| there(protocol::PIPELINES) == Ok(503))
        .count();
    assert!((50..150).contains(&lost), "{lost} of 200");
    clear(&server);

    // The network loses everything: a cut connection, never a wrong answer.
    let all = FaultRequest {
        percent: Some(100),
        ..request(FaultKind::NetworkLoss, None)
    };
    assert_eq!(inject(&server, &all).0, 201);
    assert!(there(protocol::PIPELINES).is_err());
    clear(&server);
    assert_eq!(there(protocol::PIPELINES), Ok(200));

    // It ends by itself.
    let short = FaultRequest {
        duration: Some("1s".into()),
        ..request(FaultKind::ApiFailure, None)
    };
    assert_eq!(inject(&server, &short).0, 201);
    let begun = Instant::now();
    while there(protocol::PIPELINES) != Ok(200) {
        assert!(begun.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(50));
    }

    // What means nothing is refused, with why.
    let none = FaultRequest {
        percent: Some(0),
        ..request(FaultKind::NetworkLoss, None)
    };
    assert_eq!(inject(&server, &none).0, 400);
    let (status, said) = inject(
        &server,
        &request(FaultKind::MachineQuarantine, Some("nobody")),
    );
    assert_eq!((status, said.contains("no agent nobody")), (404, true));
    let (status, said) = inject(&server, &request(FaultKind::DatabaseUnavailable, None));
    assert_eq!((status, said.contains("in memory")), (409, true), "{said}");
}

#[test]
#[cfg(unix)]
fn each_job_fault_ends_as_the_real_thing_does() {
    let server = start(true, Duration::from_secs(30));
    let source = project("repo-jobs");
    let machine = agent(&server, "machine-jobs");
    let os = std::env::consts::OS;
    let workflow = |script: &str| {
        format!("jobs:\n  test:\n    runner: {os}\n    steps:\n      - run: {script}\n")
    };
    for (kind, code, said) in [
        // Killed, as by the system: it has no exit code of its own.
        (FaultKind::JobOutOfMemory, None, "SIGKILL"),
        (FaultKind::JobPermissionDenied, Some(126), "may not"),
        (FaultKind::JobDiskFull, Some(1), "disk of this job is full"),
    ] {
        fault(&server, kind, Some("test"), None, None);
        let v = finished(&server, submit(&server, &workflow("echo ran"), &source));
        let log = log(&server, v.id);
        assert_eq!(
            v.jobs[0].state,
            JobState::Done(Status::Failed { step: 1, code }),
            "{kind:?}: {log}"
        );
        assert!(log.contains(said) && !log.contains("ran\n"), "{log}");
        clear(&server);
    }

    // Without network: what goes through a proxy finds none.
    fault(&server, FaultKind::JobOffline, Some("test"), None, None);
    let v = finished(
        &server,
        submit(
            &server,
            &workflow("echo \"through $https_proxy, but <$no_proxy>\""),
            &source,
        ),
    );
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed));
    let said = log(&server, v.id);
    assert!(
        said.contains("through http://127.0.0.1:9, but <>") && said.contains("downloads nothing"),
        "{said}"
    );
    machine.leaves();
}

#[test]
fn a_machine_in_quarantine_gives_its_job_to_another_one() {
    let server = start(true, Duration::from_secs(30));
    let source = project("repo-quarantine");
    let first = agent(&server, "machine-first");
    let os = std::env::consts::OS;
    // Long on the first machine only, however long the second one takes to come.
    let first_did =
        std::env::temp_dir().join(format!("runix-quarantine-begun-{}", std::process::id()));
    let _ = std::fs::remove_dir(&first_did);
    let at = first_did.display();
    let id = submit(
        &server,
        &format!(
            "jobs:\n  build:\n    runner: {os}\n    retry: {{ max: 2, on: [runner_lost] }}\n    steps:\n      - run: 'if mkdir {at}; then sleep 60; fi'\n"
        ),
        &source,
    );
    let begun = Instant::now();
    loop {
        let v: PipelineView = get(&server, &protocol::pipeline(id));
        if v.jobs[0].state == JobState::Running && first_did.is_dir() {
            break;
        }
        assert!(begun.elapsed() < Duration::from_secs(30), "{v:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let second = agent(&server, "machine-second");
    let (status, _) = inject(
        &server,
        &request(FaultKind::MachineQuarantine, Some("machine-first")),
    );
    assert_eq!(status, 201);
    let v = finished(&server, id);
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed));
    assert_eq!(v.jobs[0].agent.as_deref(), Some("machine-second"));
    assert_eq!(v.jobs[0].attempts, 2);
    let said = log(&server, id);
    assert!(said.contains("is in quarantine"), "{said}");
    first.leaves();
    second.leaves();
    let _ = std::fs::remove_dir(&first_did);
}

#[test]
fn a_simulated_job_waits_for_a_machine_that_only_gets_none_for_now() {
    let server = start(true, Duration::from_secs(30));
    let stop = Arc::new(AtomicBool::new(false));
    let mut mac = runix_simulator::built_in("mac-mini").unwrap();
    mac.machine.name = "mac-01".into();
    let settings = runix_simulator::Settings {
        step: Duration::ZERO,
        ..Default::default()
    };
    let config = runix_runner::Config {
        projects: Vec::new(),
        server: server.clone(),
        token: TOKEN.into(),
        name: "mac-01".into(),
        capacity: 1,
        work: temp("mac-01"),
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
    };
    let played = {
        let stop = stop.clone();
        let play = runix_simulator::player(settings);
        std::thread::spawn(move || {
            runix_runner::serve_as(&config, &mac, None, &stop, &|_| {}, play)
        })
    };
    let begun = Instant::now();
    while get::<Vec<AgentView>>(&server, protocol::AGENTS).is_empty() {
        assert!(begun.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
    fault(
        &server,
        FaultKind::MachineUnhealthy,
        Some("mac-01"),
        None,
        None,
    );
    let id = submit(
        &server,
        "jobs:\n  ios:\n    machine: { os: macos, execution: simulated }\n    steps:\n      - run: xcodebuild\n",
        &project("repo-mac"),
    );
    std::thread::sleep(Duration::from_millis(300));
    let v: PipelineView = get(&server, &protocol::pipeline(id));
    assert_eq!(v.jobs[0].state, JobState::Queued, "{v:?}");
    assert!(v.jobs[0].waiting.is_some());
    clear(&server);
    let v = finished(&server, id);
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Simulated));
    assert!(log(&server, id).contains("$ xcodebuild"));
    stop.store(true, Ordering::Relaxed);
    played.join().unwrap().unwrap();
}

/// Not a fault: the quarantine of a real machine, by whoever manages it.
#[test]
#[cfg(unix)]
fn a_machine_put_in_quarantine_stops_what_it_runs() {
    let server = start(false, Duration::from_secs(30));
    let source = project("repo-aside");
    let machine = agent(&server, "machine-aside");
    let os = std::env::consts::OS;
    let begun_at = temp("aside").join("pid");
    let id = submit(
        &server,
        &format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: echo $$ > {0}.part && mv {0}.part {0} && sleep 600\n",
            begun_at.display()
        ),
        &source,
    );
    let begun = Instant::now();
    while !begun_at.exists() {
        assert!(begun.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = std::fs::read_to_string(&begun_at).unwrap();
    let r = http()
        .post(format!(
            "{server}{}/machine-aside/quarantine",
            protocol::AGENTS
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 200);
    let begun = Instant::now();
    let runs = || {
        let there = Command::new("kill").args(["-0", pid.trim()]).output();
        there.unwrap().status.success()
    };
    while runs() {
        assert!(begun.elapsed() < Duration::from_secs(20), "it still runs");
        std::thread::sleep(Duration::from_millis(50));
    }
    let v: PipelineView = get(&server, &protocol::pipeline(id));
    assert_eq!(v.jobs[0].state, JobState::Queued);
    let why = v.jobs[0].waiting.clone().unwrap_or_default();
    assert!(why.contains("machine-aside: in quarantine"), "{why}");
    machine.leaves();
}
