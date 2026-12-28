//! Pipeline simulation on a real server with a real agent: before anything ran, the
//! plan, the machine each job would go to, a job no machine can run and a secret the
//! server does not have; once the jobs ran, their usual times and the time of the
//! whole; with the secret set, nothing stops it; with the agent gone, it says so. And a
//! simulation never queues anything.

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, PipelineView, SetSecret, Simulation, Source, Submit, Submitted,
};

const TOKEN: &str = "simulation-test-token-0123456789";

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-simulation-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start() -> String {
    start_with("data", Duration::from_secs(2))
}

fn start_with(name: &str, offline_after: Duration) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after,
        webhook_secret: None,
        data: temp(name),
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

fn post<B: serde::Serialize>(url: &str, body: &B) -> (u16, String) {
    let mut r = http()
        .post(url)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(body)
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn get(url: &str) -> String {
    http()
        .get(url)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn a_pipeline_is_simulated_on_the_server_before_it_runs() {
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
    let other = if os == "macos" { "windows" } else { "macos" };
    let submit = |workflow: String| Submit {
        workflow,
        source: source.clone(),
        branch: Some("main".into()),
        tag: None,
        event: Some("push".into()),
        approve: Vec::new(),
        parameters: Default::default(),
    };
    let built = format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: sleep 0.3\n  test:\n    runner: {os}\n    needs: [build]\n    steps:\n      - run: sleep 0.2\n"
    );
    let full = format!(
        "{built}  bundle:\n    runner: {other}\n    steps:\n      - run: 'true'\n  docs:\n    runner: {os}\n    if: branch == \"release\"\n    steps:\n      - run: 'true'\n  deploy:\n    runner: {os}\n    needs: [test]\n    manual: true\n    secrets: [DEPLOY_KEY]\n    steps:\n      - run: 'true'\n"
    );
    let simulate = |workflow: &str| -> Simulation {
        let (code, body) = post(
            &format!("{server}{}", protocol::SIMULATE),
            &submit(workflow.to_owned()),
        );
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };

    let stop = Arc::new(AtomicBool::new(false));
    let work = temp("work");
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
    while !get(&format!("{server}{}", protocol::AGENTS)).contains("builder") {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(50));
    }

    // Before anything ran: where each job would go, and what would stop it.
    let s = simulate(&full);
    let fates: Vec<(&str, usize, &str, Option<&str>)> = s
        .jobs
        .iter()
        .map(|j| {
            (
                j.id.as_str(),
                j.stage,
                j.fate.as_str(),
                j.placement.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        fates,
        [
            ("build", 0, "runs", Some("builder")),
            ("bundle", 0, "runs", None),
            ("docs", 0, "skipped: if branch == \"release\"", None),
            ("test", 1, "runs", Some("builder")),
            ("deploy", 2, "waits for an approval", Some("builder")),
        ],
        "{s:#?}"
    );
    assert_eq!(s.jobs[3].needs, ["build"]);
    assert_eq!(s.jobs[0].machines, ["builder"]);
    assert_eq!(s.jobs[0].online, 1);
    assert!(s.jobs[1].machines.is_empty());
    assert_eq!(s.problems.len(), 2, "{s:#?}");
    assert!(
        s.problems[0].starts_with("bundle: no machine of the server can run it ("),
        "{}",
        s.problems[0]
    );
    assert!(s.problems[1].starts_with("deploy: "), "{}", s.problems[1]);
    assert!(s.problems[1].contains("DEPLOY_KEY"), "{}", s.problems[1]);
    assert_eq!((s.duration_ms, s.machine_ms, s.unknown), (None, 0, 4));
    assert!(
        s.notes
            .iter()
            .any(|n| n
                == "4 jobs never passed on this server: their times are not counted in the times"),
        "{:?}",
        s.notes
    );
    // Nothing was queued.
    let list: Vec<PipelineView> =
        serde_json::from_str(&get(&format!("{server}{}", protocol::PIPELINES))).unwrap();
    assert!(list.is_empty());

    // Once build and test ran: their usual times, and the time of the whole.
    let (code, body) = post(
        &format!("{server}{}", protocol::PIPELINES),
        &submit(built.clone()),
    );
    assert_eq!(code, 200, "{body}");
    let id = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let started = Instant::now();
    loop {
        let v: PipelineView =
            serde_json::from_str(&get(&format!("{server}{}", protocol::pipeline(id)))).unwrap();
        if v.outcome.is_some() {
            assert_eq!(v.outcome, Some(runix_executor::Outcome::Passed), "{v:?}");
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let s = simulate(&built);
    assert_eq!(s.problems, Vec::<String>::new());
    let (build, test) = (
        s.jobs[0].estimate_ms.unwrap(),
        s.jobs[1].estimate_ms.unwrap(),
    );
    assert!(build >= 300 && test >= 200, "{s:#?}");
    assert_eq!(s.duration_ms, Some(build + test));
    assert_eq!(s.machine_ms, build + test);
    assert_eq!(s.unknown, 0);
    assert_eq!(
        s.jobs[0].history.as_deref(),
        Some("failed 0 of its last 1 run")
    );

    // With the secret, deploy may run: only the job no machine can run stops it.
    let mut r = http()
        .put(format!("{server}{}", protocol::secret("DEPLOY_KEY")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(SetSecret {
            repository: source.repository.clone(),
            organisation: None,
            branches: Vec::new(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: false,
            pipelines: Vec::new(),
            from: None,
            value: runix_secrets::Value("s3cret".into()),
        })
        .unwrap();
    assert!(
        r.status().is_success(),
        "{}",
        r.body_mut().read_to_string().unwrap()
    );
    let s = simulate(&full);
    assert_eq!(s.problems.len(), 1, "{s:#?}");
    assert!(s.problems[0].starts_with("bundle: "));
    // build, then test, then deploy (whose time is not known): the longest chain.
    assert_eq!(s.duration_ms, Some(build + test));
    assert_eq!(s.unknown, 2);

    // The agent gone: its jobs have nowhere to go now.
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let s = simulate(&built);
    assert_eq!(s.jobs[0].online, 0);
    assert!(
        s.notes
            .iter()
            .any(|n| n == "build: its machines (builder) are offline now"),
        "{:?}",
        s.notes
    );

    // A workflow that does not hold is refused, as a submission would be.
    let (code, body) = post(
        &format!("{server}{}", protocol::SIMULATE),
        &submit("jobs:\n  a:\n    needs: [nowhere]\n".into()),
    );
    assert_eq!(code, 422, "{body}");
    let list: Vec<PipelineView> =
        serde_json::from_str(&get(&format!("{server}{}", protocol::PIPELINES))).unwrap();
    assert_eq!(list.len(), 1);
}

/// The machines a job would not be given to are not where a simulation sends it: paused,
/// or reserved to others, they are said.
#[test]
fn a_simulation_leaves_out_the_machines_the_server_would() {
    let server = start_with("left-out", Duration::from_secs(30));
    let machine = |name: &str, organisations: &[&str]| {
        let mut client = runix_runner::Client::new(&server);
        client
            .register(&protocol::Register {
                secret: None,
                token: TOKEN.into(),
                name: name.into(),
                capacity: 1,
                organisations: organisations.iter().map(|o| (*o).to_owned()).collect(),
                projects: Vec::new(),
                profile: runix_runner_agent::detect(&std::env::temp_dir()),
            })
            .unwrap();
        client
    };
    let simulate = |owner: &str| -> Simulation {
        let (code, body) = post(
            &format!("{server}{}", protocol::SIMULATE),
            &Submit {
                workflow: format!(
                    "jobs:\n  build:\n    runner: {}\n    steps: [{{ run: 'true' }}]\n",
                    std::env::consts::OS
                ),
                source: Source {
                    repository: format!("https://github.com/{owner}/app.git"),
                    revision: "abc123".into(),
                },
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            },
        );
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    let _own = machine("theirs", &["acme"]);
    let s = simulate("acme");
    assert_eq!(s.jobs[0].placement.as_deref(), Some("theirs"), "{s:#?}");
    assert_eq!(s.problems, Vec::<String>::new());
    let s = simulate("other");
    assert_eq!(s.jobs[0].placement, None, "{s:#?}");
    assert!(s.jobs[0].machines.is_empty(), "{s:#?}");
    assert_eq!(
        s.problems,
        ["build: no machine of the server can run it (1 machine is reserved to others)"]
    );

    // One for all, paused: the same, until it is resumed.
    let _shared = machine("shared", &[]);
    assert_eq!(
        simulate("other").jobs[0].placement.as_deref(),
        Some("shared")
    );
    let turn = |to: &str| {
        let (code, body) = post(
            &format!("{server}{}/shared/{to}", protocol::AGENTS),
            &serde_json::json!({}),
        );
        assert_eq!(code, 200, "{body}");
    };
    turn("pause");
    assert_eq!(
        simulate("other").problems,
        [
            "build: no machine of the server can run it (shared: paused; 1 machine is reserved to others)"
        ]
    );
    turn("resume");
    assert_eq!(
        simulate("other").jobs[0].placement.as_deref(),
        Some("shared")
    );
}
