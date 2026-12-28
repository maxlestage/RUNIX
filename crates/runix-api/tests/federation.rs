//! Pipeline federation, for real: two RUNIX servers, each with its own agent. A job on
//! the first runs a pipeline on the second (its peer), at the same commit, and takes
//! its result; only the repositories the peer is declared for may use it.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use runix_executor::federation::Peer;
use runix_runner::protocol::{self, PipelineView, Source, Submit, Submitted};

const HOME_TOKEN: &str = "federation-home-token-0123456789";
const PEER_TOKEN: &str = "federation-peer-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-federation-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A server with its own token and peers, and an agent of its own.
fn start(
    name: &str,
    token: &str,
    peers: Vec<Peer>,
    stop: &Arc<AtomicBool>,
) -> (String, JoinHandle<Result<(), runix_runner::Error>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![token.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(&format!("{name}-data")),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            peers,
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
    let work = temp(&format!("{name}-work"));
    let agent = {
        let config = runix_runner::Config {
            server: address.clone(),
            token: token.into(),
            name: format!("{name}-machine"),
            capacity: 2,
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
    (address, agent)
}

fn submit(server: &str, workflow: &str, source: &Source) -> u64 {
    ureq::post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {HOME_TOKEN}"))
        .send_json(Submit {
            workflow: workflow.to_owned(),
            source: source.clone(),
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline
}

/// The pipeline once it ended, and the log of its first job.
fn finished(server: &str, token: &str, id: u64) -> (PipelineView, String) {
    let started = Instant::now();
    loop {
        let view: PipelineView = ureq::get(format!("{server}{}", protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if view.outcome.is_some() {
            let log = ureq::get(format!(
                "{server}{}",
                protocol::log(protocol::Task {
                    pipeline: id,
                    job: 0
                })
            ))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
            return (view, log);
        }
        assert!(started.elapsed() < Duration::from_secs(90), "{view:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
#[test]
fn a_job_runs_a_pipeline_on_a_peer_and_takes_its_result() {
    let os = std::env::consts::OS;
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
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::create_dir_all(repo.join("ci")).unwrap();
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: on-the-peer\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - checkout\n        - run: test -f README.md && echo built by the peer\n    test:\n      runner: {os}\n      needs: [build]\n      steps:\n        - run: echo tested by the peer\n"
        ),
    )
    .unwrap();
    std::fs::write(
        repo.join("ci/firmware.yml"),
        format!(
            "jobs:\n  firmware:\n    runner: {os}\n    steps:\n      - run: mkdir -p out/nested && printf 'firmware of the peer' > out/firmware.bin && printf 'with a space' > 'out/nested/a b.txt'\n      - artifact: {{ upload: out, name: firmware }}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        repo.join("ci/failing.yml"),
        format!("jobs:\n  release:\n    runner: {os}\n    steps:\n      - run: exit 3\n"),
    )
    .unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };

    let stop = Arc::new(AtomicBool::new(false));
    // The peer: its own server, its own token, its own machine.
    let (peer, peer_agent) = start("peer", PEER_TOKEN, Vec::new(), &stop);
    // Home knows the peer, with a token of the peer, for this repository only.
    let (home, home_agent) = start(
        "home",
        HOME_TOKEN,
        vec![Peer {
            name: "eu".into(),
            url: peer.clone(),
            token: PEER_TOKEN.into(),
            repositories: vec![source.repository.clone()],
        }],
        &stop,
    );

    let federated = |workflow: &str| {
        format!(
            "pipeline:\n  name: home\n  jobs:\n    federated:\n      runner: {os}\n      steps:\n        - checkout\n        - federate: {{ peer: eu{workflow} }}\n        - run: echo after the peer\n"
        )
    };
    // A pipeline of the peer that passes: the step passes, the job goes on.
    let id = submit(&home, &federated(""), &source);
    let (view, log) = finished(&home, HOME_TOKEN, id);
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed), "{log}");
    assert!(
        log.contains("runix | $ federate .runix/pipeline.yml to eu"),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "runix | pipeline #1 of eu ({peer}/pipelines/1) · 2 jobs"
        )),
        "{log}"
    );
    assert!(
        log.contains("runix | eu #1: build passed on peer-machine"),
        "{log}"
    );
    assert!(
        log.contains("runix | eu #1: test passed on peer-machine"),
        "{log}"
    );
    assert!(log.contains("  out | after the peer"), "{log}");
    assert!(!log.contains(PEER_TOKEN), "{log}");
    // On the peer, the pipeline ran at the same commit, on its own machine.
    let (remote, remote_log) = finished(&peer, PEER_TOKEN, 1);
    assert_eq!(remote.outcome, Some(runix_executor::Outcome::Passed));
    assert_eq!(remote.name, "on-the-peer");
    assert_eq!(remote.source, source);
    assert!(remote_log.contains("built by the peer"), "{remote_log}");

    // A pipeline of the peer that fails: the step fails, and says which.
    let id = submit(&home, &federated(", workflow: ci/failing.yml"), &source);
    let (view, log) = finished(&home, HOME_TOKEN, id);
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Failed), "{log}");
    assert_eq!(
        view.jobs[0].state,
        protocol::JobState::Done(runix_executor::Status::Failed {
            step: 2,
            code: None
        })
    );
    assert!(
        log.contains("runix | eu #2: release failed on peer-machine"),
        "{log}"
    );
    assert!(log.contains("runix | pipeline #2 of eu failed"), "{log}");
    assert!(!log.contains("after the peer"), "{log}");

    // Its artifacts come into the workspace, each file checked, for the steps after it.
    let fetching = |artifacts: &str| {
        format!(
            "jobs:\n  federated:\n    runner: {os}\n    steps:\n      - checkout\n      - federate: {{ peer: eu, workflow: ci/firmware.yml, artifacts: [{artifacts}] }}\n      - run: cat firmware/firmware.bin && echo && cat 'firmware/nested/a b.txt' && echo\n"
        )
    };
    let id = submit(&home, &fetching("firmware"), &source);
    let (view, log) = finished(&home, HOME_TOKEN, id);
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed), "{log}");
    assert!(
        log.contains(
            "runix | artifact firmware of eu (job firmware): 2 files, 32 bytes, in firmware/"
        ),
        "{log}"
    );
    assert!(log.contains("  out | firmware of the peer"), "{log}");
    assert!(log.contains("  out | with a space"), "{log}");
    // One it did not keep: the step fails, and says so.
    let id = submit(&home, &fetching("firmware, missing"), &source);
    let (view, log) = finished(&home, HOME_TOKEN, id);
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Failed), "{log}");
    assert!(
        log.contains("runix | pipeline #4 of eu kept no artifact `missing`"),
        "{log}"
    );
    assert!(!log.contains("firmware of the peer"), "{log}");

    // Another repository: the peer is not declared for it, its job gets no access.
    let other = Source {
        repository: format!("{}/", source.repository),
        revision: source.revision.clone(),
    };
    let id = submit(&home, &federated(""), &other);
    let (view, log) = finished(&home, HOME_TOKEN, id);
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Failed), "{log}");
    assert!(
        log.contains(
            "no access to the peer `eu`: it is not declared (--peers), or not for this repository"
        ),
        "{log}"
    );
    // A peer that the token of home cannot use refuses the pipeline.
    let (stranger, stranger_agent) = start(
        "stranger",
        "another-token-of-its-own-01234",
        Vec::new(),
        &stop,
    );
    let (wrong, wrong_agent) = start(
        "wrong",
        HOME_TOKEN,
        vec![Peer {
            name: "eu".into(),
            url: stranger,
            token: PEER_TOKEN.into(),
            repositories: vec!["*".into()],
        }],
        &stop,
    );
    let id = submit(&wrong, &federated(""), &source);
    let (view, log) = finished(&wrong, HOME_TOKEN, id);
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Failed), "{log}");
    assert!(log.contains("eu refused the pipeline (401"), "{log}");

    stop.store(true, Ordering::Relaxed);
    for agent in [peer_agent, home_agent, stranger_agent, wrong_agent] {
        agent.join().unwrap().unwrap();
    }
}
