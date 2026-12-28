//! An agent started before its server (a pod, a service at boot) waits for it: it tries
//! again, less and less often, registers once the server answers, and runs its jobs.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "agent-waits-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-waits-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_agent_waits_for_a_server_that_starts_after_it() {
    // An address where nothing listens yet.
    let address = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let server = format!("http://{address}");

    let work = temp("work");
    let profile = runix_runner_agent::detect(&work);
    let config = runix_runner::Config {
        projects: Vec::new(),
        server: server.clone(),
        token: TOKEN.into(),
        name: "early-agent".into(),
        capacity: 1,
        work,
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
    };
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let (said, stop) = (said.clone(), stop.clone());
        std::thread::spawn(move || {
            runix_runner::serve(&config, &profile, &stop, &|line| {
                said.lock().unwrap().push(line.to_owned());
            })
        })
    };

    // The server starts two seconds later, on that address.
    std::thread::sleep(Duration::from_secs(2));
    let listener = std::net::TcpListener::bind(address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let data = temp("data");
    std::thread::spawn(move || {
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
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, runix_api::router(config)).await
            })
    });

    // It registers, and runs a job.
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
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let started = Instant::now();
    let submitted: Submitted = loop {
        let answer = http
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: "jobs:\n  a:\n    runner: linux\n    steps:\n      - run: echo waited\n"
                    .replace("linux", std::env::consts::OS),
                source: Source {
                    repository: repo.display().to_string(),
                    revision: git(&["rev-parse", "HEAD"]),
                },
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            });
        if let Ok(mut answer) = answer {
            break answer.body_mut().read_json().unwrap();
        }
        assert!(started.elapsed() < Duration::from_secs(10), "no server");
        std::thread::sleep(Duration::from_millis(100));
    };
    let view = loop {
        let view: PipelineView = http
            .get(format!(
                "{server}{}",
                protocol::pipeline(submitted.pipeline)
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if matches!(view.jobs[0].state, JobState::Done(_)) {
            break view;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "never ran: {view:?} {:?}",
            said.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        view.jobs[0].state,
        JobState::Done(runix_executor::Status::Passed)
    );
    assert_eq!(view.jobs[0].agent.as_deref(), Some("early-agent"));

    let said = said.lock().unwrap().clone();
    assert!(
        said.iter()
            .any(|l| l.contains("server unreachable") && l.contains("trying again in 1 s")),
        "{said:?}"
    );
    assert!(
        said.iter().any(|l| l.starts_with("registered with")),
        "{said:?}"
    );
    stop.store(true, Ordering::SeqCst);
    agent.join().unwrap().unwrap();
}
