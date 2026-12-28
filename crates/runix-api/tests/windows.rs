//! The agent of a Windows machine, for real: it joins a server as a `windows` machine,
//! takes the jobs that ask for Windows (`runner: windows`) and only those, checks out
//! their source, and runs their steps in PowerShell, or in `cmd` when a job names it.
#![cfg(windows)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, AgentView, JobState, PipelineView, Source, Submit, Submitted, Task,
};

const TOKEN: &str = "windows-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-windows-{name}-{}", std::process::id()));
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

fn get(server: &str, path: &str) -> String {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn a_windows_agent_runs_the_windows_jobs_in_powershell_and_cmd() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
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

    // A repository to check out.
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
    std::fs::write(repo.join("README.md"), "the project on Windows\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);

    // The agent of this machine.
    let work = temp("work");
    let profile = runix_runner_agent::detect(&work);
    assert_eq!(profile.machine.platform, "windows");
    let agent_config = runix_runner::Config {
        server: server.clone(),
        token: TOKEN.into(),
        name: "windows-machine".into(),
        capacity: 2,
        work,
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let agent = std::thread::spawn(move || {
        runix_runner::serve(&agent_config, &profile, &stopping, &|_| {})
    });

    let workflow = r#"jobs:
  powershell:
    runner: windows
    steps:
      - checkout
      - run: |
          $text = Get-Content README.md
          Write-Output "read: $text"
          Write-Output "system: $env:OS"
  batch:
    runner: windows
    shell: cmd
    steps:
      - checkout
      - run: |
          type README.md
          echo job %RUNIX_JOB%
  elsewhere:
    runner: linux
    steps:
      - run: "true"
"#;
    let submitted: Submitted = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.to_owned(),
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let id = submitted.pipeline;

    // Its two Windows jobs pass; the Linux one waits for a Linux machine.
    let started = Instant::now();
    let view = loop {
        let view: PipelineView =
            serde_json::from_str(&get(&server, &protocol::pipeline(id))).unwrap();
        let done = |i: usize| matches!(view.jobs[i].state, JobState::Done(_));
        if done(0) && done(1) && view.jobs[2].waiting.is_some() {
            break view;
        }
        assert!(
            started.elapsed() < Duration::from_secs(180),
            "never ran: {view:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let log = |job: usize| get(&server, &protocol::log(Task { pipeline: id, job }));
    for job in [0, 1] {
        assert_eq!(
            view.jobs[job].state,
            JobState::Done(runix_executor::Status::Passed),
            "{}",
            log(job)
        );
        assert_eq!(view.jobs[job].agent.as_deref(), Some("windows-machine"));
    }
    let powershell = log(0);
    assert!(
        powershell.contains("read: the project on Windows"),
        "{powershell}"
    );
    assert!(powershell.contains("system: Windows_NT"), "{powershell}");
    let batch = log(1);
    assert!(batch.contains("shell: cmd"), "{batch}");
    assert!(batch.contains("the project on Windows"), "{batch}");
    assert!(batch.contains("job batch"), "{batch}");
    let waiting = view.jobs[2].waiting.clone().unwrap();
    assert!(
        waiting.contains("needs linux, this machine runs windows"),
        "{waiting}"
    );
    assert_eq!(view.jobs[2].state, JobState::Queued);

    // The server knows it as a Windows machine.
    let agents: Vec<AgentView> = serde_json::from_str(&get(&server, protocol::AGENTS)).unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].platform, "windows");
    assert!(agents[0].online);

    stop.store(true, Ordering::SeqCst);
    agent.join().unwrap().unwrap();
}
