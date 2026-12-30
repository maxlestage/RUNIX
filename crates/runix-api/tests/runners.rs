//! Managing the runners: a real server, real agents asking for jobs.
//!
//! A machine reserved to acme takes the jobs of acme only; the shared ones take every
//! job, and a job of another organisation is placed among them alone, whatever the
//! reserved machine has free. A job no shared machine can take says how many are reserved,
//! never which nor to whom.
//!
//! A machine paused takes no new job, and the jobs waiting say so; resumed, it takes them
//! again. A machine revoked is refused (told so), and the job it ran goes back to the
//! queue. Only a role with `runners` manages them.
//!
//! A machine renews its secret: the one it used stays accepted until it uses the new one
//! (a renewal whose answer was lost locks it out of nothing), then is refused; revoked,
//! both are; a server that restarts in between holds to the same, from its database.
//!
//! An ephemeral machine leaves by itself once it ran its job (not while it runs it): it
//! is no longer an agent, and its secret is refused, told why, after a restart too.
//!
//! A machine that does not comply with the policies of the runners (a capability, the
//! version of its agent) is given no job, and the jobs waiting say why; it is held to
//! them again as soon as they change.
//!
//! A machine offline as its server stops is not brought back by the next one; one with no
//! room on its disk, a wrong clock or other tools is as its last heartbeats say.
//!
//! The server changes the tags, the reservations, the group and the capacity of a machine
//! without touching it: they hold at once, over a new registration and a restart, until
//! they are given back. A group reserves and pauses its machines together, and is a pool.

use std::time::Duration;

use runix_runner::protocol::{
    self, AgentView, JobState, PipelineView, Register, Source, Submit, Submitted,
};
use runix_runner::{Client, Error};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "reserved-owner-token-0123456789";

fn start() -> String {
    let (address, stop) = start_at(None);
    // Serves until the test ends.
    std::mem::forget(stop);
    format!("http://{address}")
}

/// A server on the database at `database` if any; it stops when the sender is dropped.
fn start_at(database: Option<&str>) -> (String, std::sync::mpsc::Sender<()>) {
    start_with(database, Duration::from_secs(30))
}

/// The same, an agent not heard from for `offline_after` taken to be offline.
fn start_with(
    database: Option<&str>,
    offline_after: Duration,
) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after,
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-runners-{}", std::process::id())),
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
    let database = database.map(str::to_owned);
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(async {
            match database {
                Some(url) => {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config, db).await.unwrap()
                }
                None => runix_api::router(config),
            }
        });
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        });
        ready.send(()).unwrap();
        let _ = stopped.recv();
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    (address, stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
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

fn text(server: &str, path: &str) -> String {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

fn submit(server: &str, repository: &str) -> u64 {
    let submitted: Submitted = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n".into(),
            source: Source {
                repository: repository.into(),
                revision: "abc123".into(),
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
    submitted.pipeline
}

fn waiting(server: &str, pipeline: u64) -> Option<String> {
    let view: PipelineView = get(server, &format!("/api/v1/pipelines/{pipeline}"));
    view.jobs[0].waiting.clone()
}

fn registration(name: &str, capacity: usize, organisations: &[&str]) -> Register {
    Register {
        projects: Vec::new(),
        token: TOKEN.into(),
        name: name.into(),
        capacity,
        organisations: organisations.iter().map(|o| (*o).to_owned()).collect(),
        profile: Profile {
            tags: Vec::new(),
            most: Default::default(),
            machine: Machine {
                gpus: 0,
                name: name.into(),
                platform: "linux".into(),
                execution: "real".into(),
                architecture: "x86_64".into(),
                os_version: String::new(),
                cpus: 4,
                memory: 8 << 30,
                disk_free: 50 << 30,
            },
            capabilities: vec![Capability {
                name: "docker".into(),
                available: false,
                detail: "test".into(),
            }],
            simulators: Vec::new(),
            pools: runix_runner_agent::pools("linux", |_| false),
        },
        secret: None,
    }
}

fn register(
    server: &str,
    name: &str,
    capacity: usize,
    organisations: &[&str],
) -> Result<Client, Error> {
    let mut client = Client::new(server);
    client.register(&registration(name, capacity, organisations))?;
    Ok(client)
}

#[test]
fn a_runner_reserved_to_an_organisation_takes_its_jobs_only() {
    let server = start();
    for bad in ["a/b", "*", "", "a b"] {
        match register(&server, "bad", 1, &[bad]) {
            Err(Error::Refused(400, why)) => assert!(why.contains("not an organisation"), "{why}"),
            Err(e) => panic!("{bad}: {e}"),
            Ok(_) => panic!("{bad}: registered"),
        }
    }
    let acme = register(&server, "acme-box", 4, &["ACME", "acme"]).unwrap();

    // Only a machine reserved to acme: a job of another organisation waits, and says why.
    let zero = submit(&server, "https://github.com/other/zero.git");
    assert!(acme.next().unwrap().is_none());
    assert_eq!(
        waiting(&server, zero).as_deref(),
        Some("1 machine is reserved to others")
    );

    // A shared machine takes it.
    let shared = register(&server, "shared", 2, &[]).unwrap();
    let a = shared.next().unwrap().expect("the job of other");
    assert_eq!(a.task.pipeline, zero);

    // Another one goes to the shared machine, busier than the reserved one: it is not for
    // the reserved one, so it does not wait for it.
    let two = submit(&server, "https://github.com/other/two.git");
    let b = shared.next().unwrap().expect("the second job of other");
    assert_eq!(b.task.pipeline, two);

    // The shared machine full, a third waits for it, not for the reserved one.
    let three = submit(&server, "https://github.com/other/three.git");
    assert!(acme.next().unwrap().is_none());
    assert!(shared.next().unwrap().is_none());
    let why = waiting(&server, three).expect("it waits");
    assert!(!why.contains("acme-box"), "{why}");

    // A job of acme goes to the machine reserved to it.
    let mine = submit(&server, "git@github.com:acme/api.git");
    let c = acme.next().unwrap().expect("the job of acme");
    assert_eq!(c.task.pipeline, mine);
    assert_eq!(waiting(&server, three), Some(why));

    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    let reserved: Vec<(&str, Vec<String>)> = agents
        .iter()
        .map(|a| (a.name.as_str(), a.organisations.clone()))
        .collect();
    assert_eq!(
        reserved,
        [
            ("acme-box", vec!["acme".to_owned()]),
            ("shared", Vec::new())
        ]
    );
}

#[test]
fn a_runner_reserved_to_a_project_takes_its_jobs_only() {
    let server = start();
    let reserved_to = |name: &str, organisations: &[&str], projects: &[&str]| {
        let mut client = Client::new(&server);
        let mut register = registration(name, 4, organisations);
        register.projects = projects.iter().map(|p| (*p).to_owned()).collect();
        client.register(&register).map(|_| client)
    };
    for bad in ["acme", "acme/", "*/api", "acme/*/web", "a b/c", "/api"] {
        match reserved_to("bad", &[], &[bad]) {
            Err(Error::Refused(400, why)) => assert!(why.contains("is not a project"), "{why}"),
            Err(e) => panic!("{bad}: {e}"),
            Ok(_) => panic!("{bad}: registered"),
        }
    }
    // Reserved to acme/api (as its repository is written, or its path) and to the
    // organisation tools.
    let api = reserved_to(
        "api-box",
        &["tools"],
        &["https://github.com/ACME/api.git", "acme/api"],
    )
    .unwrap();

    // Another project of acme waits, and says why.
    let web = submit(&server, "https://github.com/acme/web.git");
    assert!(api.next().unwrap().is_none());
    assert_eq!(
        waiting(&server, web).as_deref(),
        Some("1 machine is reserved to others")
    );
    // Its project, and its organisation, go to it.
    let mine = submit(&server, "git@github.com:acme/api.git");
    let job = api.next().unwrap().expect("the job of acme/api");
    assert_eq!(job.task.pipeline, mine);
    let lint = submit(&server, "https://github.com/tools/lint.git");
    let job = api.next().unwrap().expect("the job of tools");
    assert_eq!(job.task.pipeline, lint);
    assert!(api.next().unwrap().is_none());
    assert!(waiting(&server, web).is_some());

    // A shared machine takes the other project.
    let shared = reserved_to("shared", &[], &[]).unwrap();
    let job = shared.next().unwrap().expect("the job of acme/web");
    assert_eq!(job.task.pipeline, web);

    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(
        agents
            .iter()
            .map(|a| (a.name.as_str(), a.organisations.clone(), a.projects.clone()))
            .collect::<Vec<_>>(),
        [
            (
                "api-box",
                vec!["tools".to_owned()],
                vec!["acme/api".to_owned()]
            ),
            ("shared", Vec::new(), Vec::new())
        ]
    );
}

#[test]
fn a_runner_reserved_to_a_group_of_projects_takes_theirs_only() {
    let server = start();
    let mut client = Client::new(&server);
    let mut register = registration("mobile-box", 4, &[]);
    register.projects = vec!["ACME/Mobile/*".into()];
    client.register(&register).unwrap();
    let mobile = client;

    // Every project of the group, however deep, goes to it.
    let ios = submit(&server, "https://github.com/acme/mobile/ios.git");
    assert_eq!(
        mobile
            .next()
            .unwrap()
            .expect("acme/mobile/ios")
            .task
            .pipeline,
        ios
    );
    let deep = submit(&server, "git@gitlab.com:acme/mobile/shared/kit.git");
    assert_eq!(
        mobile
            .next()
            .unwrap()
            .expect("acme/mobile/shared/kit")
            .task
            .pipeline,
        deep
    );
    // Neither the group itself as a project, nor a group whose name starts the same,
    // nor another project of acme.
    for other in [
        "https://github.com/acme/mobile.git",
        "https://github.com/acme/mobile-web/app.git",
        "https://github.com/acme/api.git",
    ] {
        let id = submit(&server, other);
        assert!(mobile.next().unwrap().is_none(), "{other}");
        assert_eq!(
            waiting(&server, id).as_deref(),
            Some("1 machine is reserved to others"),
            "{other}"
        );
    }
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(agents[0].projects, ["acme/mobile/*"]);
}

#[test]
fn a_job_its_agent_no_longer_runs_is_given_back() {
    let server = start();
    let box_ = register(&server, "box", 2, &[]).unwrap();
    let submit_with = |workflow: &str| -> u64 {
        let submitted: Submitted = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: workflow.into(),
                source: Source {
                    repository: "https://github.com/acme/app.git".into(),
                    revision: "abc123".into(),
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
        submitted.pipeline
    };
    // One job may run again when its runner is lost, the other not.
    let again = submit_with(
        "jobs:\n  build:\n    runner: linux\n    retry: { max: 1, on: [runner_lost] }\n    steps: [{ run: 'true' }]\n",
    );
    let once = submit_with("jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n");
    let first = box_.next().unwrap().expect("a job");
    let second = box_.next().unwrap().expect("another job");
    let (kept, lost) = if first.task.pipeline == again {
        (second.task, first.task)
    } else {
        (first.task, second.task)
    };
    assert_eq!(lost.pipeline, again);
    assert_eq!(kept.pipeline, once);
    let state = |id: u64| -> PipelineView { get(&server, &format!("/api/v1/pipelines/{id}")) };

    // It has them both.
    box_.heartbeat(vec![lost, kept], None).unwrap();
    // Its heartbeats list one of them only (it restarted while running the other, say).
    // Twice is not yet enough: a heartbeat may cross the answer that gave a job.
    for _ in 0..2 {
        box_.heartbeat(vec![kept], None).unwrap();
    }
    assert_eq!(state(again).jobs[0].state, protocol::JobState::Running);
    box_.heartbeat(vec![kept], None).unwrap();
    // The third time, an orphan: back in the queue, as its retry allows, and said.
    let view = state(again);
    assert_eq!(view.jobs[0].state, protocol::JobState::Queued, "{view:?}");
    assert_eq!(view.jobs[0].agent, None);
    let log: String = http()
        .get(format!("{server}/api/v1/pipelines/{again}/jobs/0/log"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        log.contains(
            "agent box no longer runs it (it restarted, or lost it): the job goes back to the queue"
        ),
        "{log}"
    );
    // The one it still runs is still its own.
    assert_eq!(state(once).jobs[0].state, protocol::JobState::Running);
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(agents[0].running, 1);
    // Taken again, as a second attempt.
    let taken = box_.next().unwrap().expect("the orphan, again");
    assert_eq!(taken.task, lost);
    assert_eq!(state(again).jobs[0].attempts, 2);

    // Without a retry, an orphan is unavailable, and says why.
    for _ in 0..3 {
        box_.heartbeat(vec![lost], None).unwrap();
    }
    let view = state(once);
    assert_eq!(
        view.jobs[0].state,
        protocol::JobState::Done(runix_executor::Status::Unavailable(
            "agent box no longer runs it (it restarted, or lost it)".into()
        )),
        "{view:?}"
    );
    let log: String = http()
        .get(format!("{server}/api/v1/agents/box/log"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        log.contains("1 job(s) it no longer runs (it restarted, or lost them): given back"),
        "{log}"
    );
}

/// An agent acts only on the jobs it runs: another one, registered with the same server,
/// can neither write in the log of its job, nor end it, nor read or keep its folders,
/// nor take what is typed in its shell. Nor can an agent once its job is over.
#[test]
fn an_agent_acts_only_on_the_jobs_it_runs() {
    use runix_executor::{JobResult, Status, Stream};
    let server = start();
    let mine = register(&server, "mine", 1, &[]).unwrap();
    let other = register(&server, "other", 1, &[]).unwrap();
    let pipeline = submit(&server, "https://github.com/acme/app.git");
    let job = mine.next().unwrap().expect("the job");
    assert_eq!(job.task.pipeline, pipeline);
    let line = |text: &str| protocol::Line {
        stream: Stream::Stdout,
        text: text.into(),
        at: None,
    };
    let result = |status: Status| JobResult {
        id: "build".into(),
        status,
        attempts: 1,
        duration: Duration::ZERO,
        log: None,
        artifacts: Vec::new(),
        tests: Vec::new(),
        coverage: None,
        findings: None,
        mutants: None,
        outputs: Default::default(),
        measures: None,
        cache: None,
        usage: None,
        toolchains: Vec::new(),
        images: Vec::new(),
        clean: false,
    };
    let not_its_job = |refused: Result<(), Error>, what: &str| match refused {
        Err(Error::Refused(409, why)) => {
            assert!(why.contains("not running on this agent"), "{what}: {why}")
        }
        other => panic!("{what}: {other:?}"),
    };
    // The other agent, with its own secret, on the job of the first.
    not_its_job(other.lines(job.task, &[line("forged")]), "lines");
    not_its_job(
        other.lines_from(job.task, 1, 0, &[line("forged")]),
        "lines of an attempt",
    );
    not_its_job(
        other.finish(
            job.task,
            result(Status::Failed {
                step: 0,
                code: Some(1),
            }),
        ),
        "finish",
    );
    not_its_job(
        other.report(job.task, 1, result(Status::Passed), Vec::new()),
        "report",
    );
    // Its folders and its shell, asked as the other agent.
    let secret = {
        let mut third = Client::new(&server);
        third
            .register(&registration("third", 1, &[]))
            .unwrap()
            .secret
    };
    let base = format!(
        "{server}/api/v1/agents/jobs/{}/{}",
        job.task.pipeline, job.task.job
    );
    for (method, path, body) in [
        ("get", "/folders?key=cargo", serde_json::Value::Null),
        (
            "post",
            "/folders",
            serde_json::json!({ "key": "cargo", "sha256": "a".repeat(64), "size": 1 }),
        ),
        ("post", "/input", serde_json::json!({})),
    ] {
        let url = format!("{base}{path}");
        let mut answer = match method {
            "get" => http()
                .get(&url)
                .header("Authorization", format!("Bearer {secret}"))
                .call(),
            _ => http()
                .post(&url)
                .header("Authorization", format!("Bearer {secret}"))
                .send_json(body),
        }
        .unwrap();
        let status = answer.status().as_u16();
        let said = answer.body_mut().read_to_string().unwrap();
        assert!(
            status == 409 && said.contains("not running on this agent")
                // What the request is malformed for is said before whose job it is.
                || status == 422
                || status == 400,
            "{method} {path}: {status} {said}"
        );
        assert_ne!(status, 200, "{method} {path}");
    }
    // Nothing of it reached the job: still running on its agent, its log its own.
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{pipeline}"));
    assert_eq!(view.jobs[0].state, protocol::JobState::Running);
    assert_eq!(view.jobs[0].agent.as_deref(), Some("mine"));
    mine.lines(job.task, &[line("built by mine")]).unwrap();
    let log: String = http()
        .get(format!("{server}/api/v1/pipelines/{pipeline}/jobs/0/log"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        log.contains("built by mine") && !log.contains("forged"),
        "{log}"
    );

    // Its own agent ends it; then the job is no one's to write in.
    mine.finish(job.task, result(Status::Passed)).unwrap();
    not_its_job(
        mine.lines(job.task, &[line("after the end")]),
        "lines once over",
    );
    not_its_job(
        other.lines(job.task, &[line("forged")]),
        "lines once over, other",
    );
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{pipeline}"));
    assert_eq!(
        view.jobs[0].state,
        protocol::JobState::Done(Status::Passed),
        "{view:?}"
    );
}

/// `POST /api/v1/agents/{agent}/{action}`, or `DELETE /api/v1/agents/{agent}`.
fn manage(server: &str, token: &str, agent: &str, action: &str) -> (u16, String) {
    let request = if action == "revoke" {
        http()
            .delete(format!("{server}{}/{agent}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {token}"))
            .call()
    } else {
        http()
            .post(format!("{server}{}/{agent}/{action}", protocol::AGENTS))
            .header("Authorization", format!("Bearer {token}"))
            .send_json(serde_json::json!({}))
    };
    let mut answer = request.unwrap();
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
    )
}

#[test]
fn a_runner_paused_takes_no_job_and_one_revoked_is_refused() {
    let server = start();
    let a = register(&server, "a", 1, &[]).unwrap();
    let b = register(&server, "b", 1, &[]).unwrap();

    // Only a role with `runners` manages them.
    let viewer: runix_auth::Created = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "name": "watcher", "role": "viewer" }))
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let (status, body) = manage(&server, &viewer.token, "a", "pause");
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("register or manage agents"), "{body}");
    assert_eq!(manage(&server, TOKEN, "nobody", "pause").0, 404);

    // Both paused: the job waits, and says why.
    let first = submit(&server, "https://github.com/acme/api.git");
    let (status, body) = manage(&server, TOKEN, "a", "pause");
    assert_eq!(status, 200, "{body}");
    let view: AgentView = serde_json::from_str(&body).unwrap();
    assert!(view.paused);
    let (status, _) = manage(&server, TOKEN, "agent-2", "pause");
    assert_eq!(status, 200);
    assert!(a.next().unwrap().is_none());
    assert!(b.next().unwrap().is_none());
    assert_eq!(
        waiting(&server, first).as_deref(),
        Some("a: paused; b: paused")
    );

    // b resumed takes it.
    assert_eq!(manage(&server, TOKEN, "b", "resume").0, 200);
    let job = b.next().unwrap().expect("the job, once b is resumed");
    assert_eq!(job.task.pipeline, first);
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(
        agents
            .iter()
            .map(|a| (a.name.as_str(), a.paused, a.running))
            .collect::<Vec<_>>(),
        [("a", true, 0), ("b", false, 1)]
    );

    // b revoked: its job goes back to the queue, and b is refused from then on.
    let (status, body) = manage(&server, TOKEN, "b", "revoke");
    assert_eq!(status, 200, "{body}");
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{first}"));
    assert_eq!(view.jobs[0].state, protocol::JobState::Queued);
    match b.next() {
        Err(Error::Refused(403, why)) => assert!(why.contains("the agent b is revoked"), "{why}"),
        other => panic!("b is not refused: {other:?}"),
    }
    assert_eq!(manage(&server, TOKEN, "b", "resume").0, 404);
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(agents.len(), 1);

    // a resumed takes the job b gave back.
    assert_eq!(manage(&server, TOKEN, "a", "resume").0, 200);
    let again = a.next().unwrap().expect("the job b gave back");
    assert_eq!(again.task.pipeline, first);
    let log: String = http()
        .get(format!("{server}/api/v1/pipelines/{first}/jobs/0/log"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        log.contains("agent b was revoked: the job goes back to the queue"),
        "{log}"
    );
}

#[test]
fn a_runner_in_quarantine_loses_its_jobs_at_once_and_says_why() {
    let server = start();
    let a = register(&server, "a", 1, &[]).unwrap();
    let first = submit(&server, "https://github.com/acme/api.git");
    let job = a.next().unwrap().expect("the job");
    a.lines(
        job.task,
        &[protocol::Line::now(
            runix_executor::Stream::Stdout,
            "it began",
        )],
    )
    .unwrap();

    let quarantine = |body: &str| {
        let mut r = http()
            .post(format!("{server}{}/a/quarantine", protocol::AGENTS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send(body)
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    };
    assert_eq!(quarantine("{").0, 400);
    let long = serde_json::json!({ "reason": "x".repeat(501) }).to_string();
    assert_eq!(quarantine(&long).0, 400);
    let (status, body) = quarantine(r#"{"reason":"it  mines\ncoins"}"#);
    assert_eq!(status, 200, "{body}");
    let view: AgentView = serde_json::from_str(&body).unwrap();
    let set = view.quarantine.expect("in quarantine");
    // On one line, whatever was typed.
    assert_eq!(set.reason.as_deref(), Some("it mines coins"));
    assert_eq!((view.running, view.paused), (0, false));

    // Its job is in the queue again, though its workflow asks for no retry; what the agent
    // says of it counts no more, and its next heartbeat tells it to stop it.
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{first}"));
    assert_eq!(view.jobs[0].state, protocol::JobState::Queued);
    assert_eq!(
        waiting(&server, first).as_deref(),
        Some("a: in quarantine: it mines coins")
    );
    assert_eq!(
        a.heartbeat(vec![job.task], None).unwrap().lost,
        [job.task],
        "it is not told to stop"
    );
    assert!(a.next().unwrap().is_none());

    // Said again without a reason, it is there since the first time.
    let (status, body) = quarantine("");
    assert_eq!(status, 200);
    let view: AgentView = serde_json::from_str(&body).unwrap();
    let again = view.quarantine.unwrap();
    assert_eq!((again.reason, again.since), (None, set.since));

    // Paused and resumed as any other: resuming ends both.
    assert_eq!(manage(&server, TOKEN, "a", "pause").0, 200);
    let (_, body) = manage(&server, TOKEN, "a", "resume");
    let view: AgentView = serde_json::from_str(&body).unwrap();
    assert!(!view.paused && view.quarantine.is_none());
    let again = a.next().unwrap().expect("the job, once resumed");
    assert_eq!((again.task, again.attempt), (job.task, 2));
    let said = http()
        .get(format!("{server}/api/v1/pipelines/{first}/jobs/0/log"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        said.contains(
            "agent a was put in quarantine: it mines coins: the job goes back to the queue"
        ),
        "{said}"
    );
}

#[test]
fn a_runner_paused_or_revoked_stays_so_over_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    let mut a = Client::new(&server);
    let mut reserved = registration("a", 1, &["acme"]);
    reserved.projects = vec!["other/lib".into()];
    a.register(&reserved).unwrap();
    let mut b = Client::new(&server);
    let secret = b.register(&registration("b", 1, &[])).unwrap().secret;
    let c = register(&server, "c", 1, &[]).unwrap();
    assert_eq!(manage(&server, TOKEN, "a", "pause").0, 200);
    assert_eq!(manage(&server, TOKEN, "b", "revoke").0, 200);
    assert_eq!(manage(&server, TOKEN, "c", "quarantine").0, 200);
    drop(first);

    // Another server on the same database: a still paused and reserved, b still refused,
    // c still in quarantine; a new agent does not take the number of one before it.
    let (address, _second) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(
        agents
            .iter()
            .map(|a| (
                a.id.as_str(),
                a.name.as_str(),
                a.paused,
                a.organisations.clone(),
                a.projects.clone()
            ))
            .collect::<Vec<_>>(),
        [
            (
                "agent-1",
                "a",
                true,
                vec!["acme".to_owned()],
                vec!["other/lib".to_owned()]
            ),
            ("agent-3", "c", false, Vec::new(), Vec::new()),
        ]
    );
    assert_eq!(
        agents
            .iter()
            .map(|a| a.quarantine.is_some())
            .collect::<Vec<_>>(),
        [false, true]
    );
    let mut refused = http()
        .post(format!("{server}{}", protocol::NEXT))
        .header("Authorization", format!("Bearer {secret}"))
        .send_json(serde_json::json!({}))
        .unwrap();
    assert_eq!(refused.status().as_u16(), 403);
    let why = refused.body_mut().read_to_string().unwrap();
    assert!(why.contains("the agent b is revoked"), "{why}");
    let d = register(&server, "d", 1, &[]).unwrap();
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(agents.last().map(|a| a.id.as_str()), Some("agent-4"));
    drop((a, b, c, d));
}

#[test]
fn the_periods_a_runner_was_online_are_kept_over_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_with(Some(&postgres.url), Duration::from_millis(500));
    let server = format!("http://{address}");
    let registered = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    // Heard from for a second and a half, then silent.
    let box_ = register(&server, "box", 1, &[]).unwrap();
    for _ in 0..6 {
        assert!(box_.next().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(250));
    }
    let online = |server: &str| -> AgentView {
        get::<Vec<AgentView>>(server, protocol::AGENTS)
            .into_iter()
            .find(|a| a.name == "box")
            .unwrap()
    };
    // While it is heard from: one period, going on.
    let now = online(&server);
    assert!(now.online);
    assert_eq!(now.presence.len(), 1, "{:?}", now.presence);
    std::thread::sleep(Duration::from_millis(1_000));
    // Offline: the period ends when it was last heard from.
    let gone = online(&server);
    assert!(!gone.online);
    assert_eq!(gone.presence.len(), 1, "{:?}", gone.presence);
    let (from, to) = gone.presence[0];
    assert!(
        from >= registered && from < registered + 500,
        "{from} {registered}"
    );
    assert!((1_200..2_200).contains(&(to - from)), "{}", to - from);
    drop(first);

    // Another server on the same database: the period it was online is still there, and it
    // is offline, as it was.
    let (address, second) = start_with(Some(&postgres.url), Duration::from_secs(3));
    let server = format!("http://{address}");
    let back = online(&server);
    assert!(!back.online);
    assert_eq!(back.presence, [(from, to)]);
    let heard = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(back.last_seen.abs_diff((heard - to) / 1000) <= 1);
    // One that is online as its server stops is as the next one starts: the same period.
    let still = register(&server, "still", 1, &[]).unwrap();
    still.heartbeat(Vec::new(), None).unwrap();
    let of = |server: &str| -> AgentView {
        get::<Vec<AgentView>>(server, protocol::AGENTS)
            .into_iter()
            .find(|a| a.name == "still")
            .unwrap()
    };
    let since = of(&server).presence[0].0;
    drop(second);
    let (address, _third) = start_with(Some(&postgres.url), Duration::from_secs(3));
    let server = format!("http://{address}");
    let now = of(&server);
    assert!(now.online);
    assert_eq!(now.presence.len(), 1, "{:?}", now.presence);
    assert_eq!(now.presence[0].0, since);
    assert!(!online(&server).online);
    // Nothing is heard from it any more: it is lost as usual.
    std::thread::sleep(Duration::from_millis(3_600));
    let gone = of(&server);
    assert!(!gone.online);
    assert_eq!(gone.presence.len(), 1, "{:?}", gone.presence);
}

/// A heartbeat, as an agent of any version may write it.
fn beat(server: &str, secret: &str, body: serde_json::Value) {
    let answer = http()
        .post(format!("{server}{}", protocol::HEARTBEAT))
        .header("Authorization", format!("Bearer {secret}"))
        .send_json(body)
        .unwrap();
    assert_eq!(answer.status().as_u16(), 200);
}

#[test]
fn a_machine_is_as_its_last_heartbeats_say() {
    let server = start();
    let mut box_ = Client::new(&server);
    let secret = box_.register(&registration("box", 1, &[])).unwrap().secret;
    let agent = || -> AgentView { get::<Vec<AgentView>>(&server, protocol::AGENTS).remove(0) };
    let alerts = || -> Vec<String> {
        get::<Vec<protocol::Alert>>(&server, protocol::ALERTS)
            .into_iter()
            .map(|a| format!("{}: {}", a.name, a.summary))
            .collect()
    };
    let first = submit(&server, "https://github.com/acme/app.git");
    let why = || -> String {
        get::<PipelineView>(&server, &format!("{}/{first}", protocol::PIPELINES)).jobs[0]
            .waiting
            .clone()
            .unwrap_or_default()
    };
    // Its disk has no room for a job: it is given none, and that is why the job waits.
    let disk = |available: u64| {
        serde_json::json!({
            "running": [],
            "machine": {
                "memory_total": 8u64 << 30, "memory_available": 4u64 << 30,
                "disk_total": 50u64 << 30, "disk_available": available,
            }
        })
    };
    for available in [0, 80 << 20] {
        beat(&server, &secret, disk(available));
        assert!(box_.next().unwrap().is_none());
        assert!(
            why().contains("box: its disk is nearly full ("),
            "{}",
            why()
        );
    }
    // Room again: it is.
    beat(&server, &secret, disk(20 << 30));
    let job = box_.next().unwrap().unwrap();

    // Its clock is ten minutes late: said once two heartbeats agree, one may be late.
    let late = || {
        let at = protocol::now_millis() - 600_000;
        let line = serde_json::json!({ "stream": "stdout", "text": "all well", "at": at });
        serde_json::json!({ "running": [job.task], "at": at, "log": [line] })
    };
    beat(&server, &secret, late());
    assert_eq!(agent().clock, None);
    beat(&server, &secret, late());
    let clock = agent().clock.unwrap();
    assert!((-601..=-599).contains(&clock), "{clock}");
    let said = alerts().join("\n");
    assert!(
        said.contains("agent-clock-wrong: the clock of agents is wrong: box ("),
        "{said}"
    );
    // Its lines are dated by the clock of the server.
    let log = text(&server, "/api/v1/agents/box/log?format=jsonl");
    let at: Vec<u64> = log
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|l| l["text"] == "all well")
        .map(|l| l["at"].as_u64().unwrap())
        .collect();
    assert!(!at.is_empty());
    assert!(at.iter().all(|at| protocol::now_millis() - at < 60_000));
    // An agent of before says nothing of its clock nor of its tools: nothing changes.
    beat(
        &server,
        &secret,
        serde_json::json!({ "running": [job.task] }),
    );
    assert_eq!(agent().clock, Some(clock));
    for _ in 0..2 {
        let now = protocol::now_millis();
        beat(
            &server,
            &secret,
            serde_json::json!({ "running": [job.task], "at": now }),
        );
    }
    assert_eq!(agent().clock, None);
    assert!(!alerts().join("\n").contains("agent-clock-wrong"));

    // Its tools changed: its pools follow, but nothing its owner alone decides.
    let before = agent();
    beat(
        &server,
        &secret,
        serde_json::json!({
            "running": [job.task],
            "tools": {
                "capabilities": [{ "name": "docker", "available": true, "detail": "Docker 29" }],
                "tags": ["gpu"], "platform": "macos",
            },
        }),
    );
    let after = agent();
    assert!(after.pools.contains(&"linux-heavy".to_owned()), "{after:?}");
    assert_eq!(after.capabilities[0].detail, "Docker 29");
    assert_eq!((after.tags, after.platform), (before.tags, before.platform));
    let metrics = text(&server, "/metrics");
    assert!(metrics.contains("runix_agent_online{agent=\"box\"} 1"));
}

#[test]
fn a_runner_that_does_not_comply_is_given_no_job() {
    let server = start();
    let policies = |body: serde_json::Value| -> (u16, String) {
        let mut r = http()
            .put(format!("{server}{}", protocol::POLICIES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(body)
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    };
    let agents = || -> Vec<AgentView> { get(&server, protocol::AGENTS) };
    let noncompliant = |name: &str| {
        agents()
            .into_iter()
            .find(|a| a.name == name)
            .unwrap()
            .noncompliant
    };
    // The runners need Docker, and an agent of 0.2.0 at least.
    let (code, body) = policies(
        serde_json::json!({ "runner_capabilities": ["docker"], "min_agent_version": "0.2.0" }),
    );
    assert_eq!(code, 200, "{body}");
    let (code, body) = policies(serde_json::json!({ "min_agent_version": "newest" }));
    assert_eq!(code, 400, "{body}");

    // A machine without Docker, whose agent does not say its version: registered, but
    // given no job, and the job says why.
    let old = register(&server, "old-box", 1, &[]).unwrap();
    let first = submit(&server, "https://github.com/acme/app.git");
    assert!(old.next().unwrap().is_none());
    let why = "no docker, its agent does not say its version, and 0.2.0 is required";
    assert_eq!(noncompliant("old-box").as_deref(), Some(why));
    assert_eq!(
        waiting(&server, first),
        Some(format!("old-box: not compliant ({why})"))
    );

    // A machine that complies takes it.
    let mut compliant = registration("new-box", 1, &[]);
    compliant.profile.capabilities = vec![
        Capability {
            name: runix_runner_agent::AGENT.into(),
            available: true,
            detail: "0.2.1".into(),
        },
        Capability {
            name: "docker".into(),
            available: true,
            detail: "27.0".into(),
        },
    ];
    let mut new = Client::new(&server);
    new.register(&compliant).unwrap();
    assert_eq!(noncompliant("new-box"), None);
    assert_eq!(new.next().unwrap().expect("the job").task.pipeline, first);

    // The version required raised while it runs: it is no longer given jobs either.
    let (code, body) = policies(serde_json::json!({ "min_agent_version": "0.3" }));
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        noncompliant("new-box").as_deref(),
        Some("agent 0.2.1, older than 0.3")
    );
    let second = submit(&server, "https://github.com/acme/app.git");
    assert!(old.next().unwrap().is_none());
    let said = waiting(&server, second).unwrap();
    assert!(
        said.contains("new-box: not compliant (agent 0.2.1, older than 0.3)")
            && said.contains("old-box: not compliant (no docker"),
        "{said}"
    );

    // The policies lifted: the old machine takes it at once, as the new one is busy.
    let (code, body) =
        policies(serde_json::json!({ "runner_capabilities": [], "min_agent_version": "off" }));
    assert_eq!(code, 200, "{body}");
    assert!(agents().iter().all(|a| a.noncompliant.is_none()));
    assert_eq!(old.next().unwrap().expect("the job").task.pipeline, second);
}

/// What the server answers a request for a job with this secret.
fn asking_with(server: &str, secret: &str) -> u16 {
    http()
        .post(format!("{server}{}", protocol::NEXT))
        .header("Authorization", format!("Bearer {secret}"))
        .send_json(serde_json::json!({}))
        .unwrap()
        .status()
        .as_u16()
}

#[test]
fn a_runner_renews_its_secret_and_the_one_before_is_refused_once_it_used_the_new_one() {
    let server = start();
    let mut a = Client::new(&server);
    let registered = a.register(&registration("a", 1, &[])).unwrap();
    // Every day, unless the server is told otherwise.
    assert_eq!(registered.renew_every, 86_400);
    let first = registered.secret;

    // Renewed: the secret before is still accepted, the new one not used yet.
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let lost = a.renew().unwrap();
    assert_ne!(lost.secret, first);
    assert_eq!(lost.renew_every, 86_400);
    assert_eq!(asking_with(&server, &first), 204);
    // Its answer lost: renewed again with the secret before; the one lost is unknown.
    let renewed = a.renew().unwrap();
    assert_ne!(renewed.secret, lost.secret);
    assert_eq!(asking_with(&server, &lost.secret), 401);
    assert_eq!(asking_with(&server, &first), 204);
    // The new one used: the one before is refused from then on.
    a.use_secret(&renewed.secret);
    assert!(a.next().unwrap().is_none());
    assert_eq!(asking_with(&server, &first), 401);
    assert_eq!(asking_with(&server, &renewed.secret), 204);
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    let renewed_at = agents[0].renewed_at.expect("when it renewed its secret");
    assert!(
        renewed_at >= before && renewed_at < before + 60,
        "{renewed_at}"
    );
    // Its log says so.
    let log: String = http()
        .get(format!("{server}{}/a/log", protocol::AGENTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert_eq!(log.matches("secret renewed").count(), 2, "{log}");

    // Renewed, then revoked before it used the new one: both are refused, told so.
    let mut b = Client::new(&server);
    let old = b.register(&registration("b", 1, &[])).unwrap().secret;
    let new = b.renew().unwrap().secret;
    assert_eq!(manage(&server, TOKEN, "b", "revoke").0, 200);
    assert_eq!(asking_with(&server, &old), 403);
    assert_eq!(asking_with(&server, &new), 403);
    // Nobody renews without a secret of an agent.
    let mut nobody = Client::new(&server);
    assert!(matches!(nobody.renew(), Err(Error::Refused(401, _))));
}

#[test]
fn a_renewed_secret_holds_over_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    let mut a = Client::new(&server);
    let old = a.register(&registration("a", 1, &[])).unwrap().secret;
    let new = a.renew().unwrap().secret;
    drop(first);

    // Another server on the same database: the new secret, not used yet, and the one
    // before are both accepted; once the new one is used, the one before is not.
    let (address, second) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    assert_eq!(asking_with(&server, &old), 204);
    assert_eq!(asking_with(&server, &new), 204);
    assert_eq!(asking_with(&server, &old), 401);
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert!(agents[0].renewed_at.is_some());
    drop(second);

    // Nor after another restart.
    let (address, _third) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    assert_eq!(asking_with(&server, &old), 401);
    assert_eq!(asking_with(&server, &new), 204);
}

#[test]
fn an_ephemeral_runner_leaves_once_it_ran_its_job_and_is_refused_from_then_on() {
    let postgres = runix_db::scratch::Postgres::start().ok();
    let (address, first) = start_at(postgres.as_ref().map(|p| p.url.as_str()));
    let server = format!("http://{address}");
    let mut one = Client::new(&server);
    let secret = one.register(&registration("one", 1, &[])).unwrap().secret;
    let other = register(&server, "other", 1, &[]).unwrap();

    // Not while it runs a job.
    submit(&server, "https://github.com/acme/api.git");
    let job = one.next().unwrap().expect("the job");
    match one.leave() {
        Err(Error::Refused(409, why)) => assert!(why.contains("still runs 1 job"), "{why}"),
        other => panic!("left while it ran a job: {other:?}"),
    }
    let result = runix_executor::JobResult {
        id: job.job.id.clone(),
        status: runix_executor::Status::Passed,
        attempts: 1,
        duration: Duration::from_millis(10),
        log: None,
        artifacts: Vec::new(),
        tests: Vec::new(),
        coverage: None,
        findings: None,
        mutants: None,
        outputs: Default::default(),
        measures: None,
        cache: None,
        usage: None,
        toolchains: Vec::new(),
        images: Vec::new(),
        clean: false,
    };
    one.report(job.task, job.attempt, result, Vec::new())
        .unwrap();

    // Its job reported: it leaves, and is refused from then on, told why.
    one.leave().unwrap();
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(
        agents.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        ["other"]
    );
    let refused = |server: &str| {
        let mut answer = http()
            .post(format!("{server}{}", protocol::NEXT))
            .header("Authorization", format!("Bearer {secret}"))
            .send_json(serde_json::json!({}))
            .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    let (status, why) = refused(&server);
    assert_eq!(status, 403, "{why}");
    assert!(
        why.contains("the agent one left once it ran its job (ephemeral)"),
        "{why}"
    );
    // The job it ran says who ran it.
    let view: PipelineView = get(&server, "/api/v1/pipelines/1");
    assert_eq!(
        view.jobs[0].state,
        protocol::JobState::Done(runix_executor::Status::Passed)
    );
    assert_eq!(view.jobs[0].agent.as_deref(), Some("one"));
    drop(other);

    // Another server on the same database: still refused, told why.
    let Some(postgres) = postgres else {
        eprintln!("restart skipped: no PostgreSQL in Docker here");
        return;
    };
    drop(first);
    let (address, _second) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    let (status, why) = refused(&server);
    assert_eq!(status, 403, "{why}");
    assert!(
        why.contains("left once it ran its job (ephemeral)"),
        "{why}"
    );
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(agents.len(), 1);
}

/// Registers `name` again, as the agent of `secret`: its new secret, and its id.
fn again(
    server: &str,
    secret: &str,
    change: impl Fn(&mut Register),
) -> Result<(String, String), Error> {
    let mut request = registration("mac", 1, &[]);
    request.secret = Some(secret.to_owned());
    change(&mut request);
    let done = Client::new(server).register(&request)?;
    Ok((done.agent, done.secret))
}

#[test]
fn a_machine_that_registers_again_is_the_same_agent() {
    let postgres = runix_db::scratch::Postgres::start().ok();
    let url = postgres.as_ref().map(|p| p.url.as_str());
    let (address, first) = start_at(url);
    let server = format!("http://{address}");
    let mut mac = Client::new(&server);
    let kept = mac.register(&registration("mac", 1, &[])).unwrap().secret;
    // It runs a job as it stops.
    let one = submit(&server, "https://github.com/acme/api.git");
    let job = mac.next().unwrap().expect("the job");
    assert_eq!(manage(&server, TOKEN, "mac", "pause").0, 200);

    // Its tools changed, its name, its capacity, whom it is for: still agent-1, paused.
    let (id, secret) = again(&server, &kept, |r| {
        r.name = "studio".into();
        r.capacity = 3;
        r.organisations = vec!["acme".into()];
        r.profile.tags = vec!["gpu".into()];
        r.profile.capabilities[0].detail = "another version".into();
    })
    .unwrap();
    assert_eq!(id, "agent-1");
    assert_ne!(secret, kept);
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert_eq!(agents.len(), 1, "{agents:?}");
    let now = &agents[0];
    assert!(now.paused && now.online, "{now:?}");
    assert_eq!(
        (now.name.as_str(), now.capacity, now.running),
        ("studio", 3, 1)
    );
    assert_eq!(now.organisations, ["acme"]);
    assert_eq!(now.tags, ["gpu"]);
    // The answer lost: the secret before still registers it; once the new one is used,
    // it is nobody's.
    let (id, secret) = again(&server, &kept, |_| {}).unwrap();
    assert_eq!(id, "agent-1");
    assert_eq!(asking_with(&server, &secret), 204);
    assert_eq!(asking_with(&server, &kept), 401);

    // The result of the job it ended meanwhile is taken from it.
    let result = runix_executor::JobResult {
        id: job.job.id.clone(),
        status: runix_executor::Status::Passed,
        attempts: 1,
        duration: Duration::from_secs(1),
        log: None,
        artifacts: Vec::new(),
        tests: Vec::new(),
        coverage: None,
        findings: None,
        mutants: None,
        outputs: Default::default(),
        measures: None,
        cache: None,
        usage: None,
        toolchains: Vec::new(),
        images: Vec::new(),
        clean: false,
    };
    Client::resume(&server, &secret)
        .report(job.task, job.attempt, result, Vec::new())
        .unwrap();
    let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{one}"));
    assert_eq!(view.outcome, Some(runix_executor::Outcome::Passed));

    // The secret is not enough: without a valid token, nothing changes.
    let refused = again(&server, &secret, |r| r.token = "nobody".into());
    assert!(
        matches!(refused, Err(Error::Refused(401, _))),
        "{refused:?}"
    );
    // The secret of nobody, or none (an agent of a version before): a new agent.
    assert_eq!(again(&server, "unknown", |_| {}).unwrap().0, "agent-2");
    let mut older = serde_json::to_value(registration("older", 1, &[])).unwrap();
    assert!(older.as_object_mut().unwrap().remove("secret").is_none());
    let answer: serde_json::Value = http()
        .post(format!("{server}{}", protocol::REGISTER))
        .send_json(&older)
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(answer["agent"], "agent-3");

    // Over a restart of the server, it is still that agent, paused; revoked, it is refused
    // whatever changed, and told how to begin again.
    let server = if url.is_some() {
        drop(first);
        let (address, second) = start_at(url);
        std::mem::forget(second);
        format!("http://{address}")
    } else {
        std::mem::forget(first);
        server
    };
    let (id, secret) = again(&server, &secret, |r| r.capacity = 2).unwrap();
    assert_eq!(id, "agent-1");
    let agents: Vec<AgentView> = get(&server, protocol::AGENTS);
    assert!(agents[0].paused && agents[0].capacity == 2, "{agents:?}");
    assert_eq!(manage(&server, TOKEN, "agent-1", "revoke").0, 200);
    match again(&server, &secret, |r| r.capacity = 4) {
        Err(Error::Refused(403, why)) => assert_eq!(
            why,
            "the agent mac is revoked: remove agent.json from its working folder to register this machine as a new one"
        ),
        other => panic!("a revoked agent registered: {other:?}"),
    }
    assert_eq!(get::<Vec<AgentView>>(&server, protocol::AGENTS).len(), 2);
}

#[test]
fn a_job_the_machine_no_longer_runs_is_given_back_though_it_registered_again() {
    let server = start();
    let mut mac = Client::new(&server);
    let kept = mac.register(&registration("mac", 1, &[])).unwrap().secret;
    let pipeline = submit(&server, "https://github.com/acme/api.git");
    let job = mac.next().unwrap().expect("the job");

    // Killed as it ran it, its tools changed, started again: its heartbeats leave it out.
    let (_, secret) = again(&server, &kept, |r| r.profile.simulators = vec!["x".into()]).unwrap();
    let mac = Client::resume(&server, &secret);
    let state = || -> JobState {
        let view: PipelineView = get(&server, &format!("/api/v1/pipelines/{pipeline}"));
        view.jobs[0].state.clone()
    };
    for _ in 0..2 {
        mac.heartbeat(Vec::new(), None).unwrap();
        assert_eq!(state(), JobState::Running);
    }
    mac.heartbeat(Vec::new(), None).unwrap();
    assert_eq!(state(), JobState::Queued);
    let given = mac.next().unwrap().expect("the job, given back");
    assert_eq!((given.task, given.attempt), (job.task, 2));
}

#[test]
fn what_is_done_to_a_runner_is_in_the_audit_trail_with_who_did_it() {
    let server = start();
    let created: serde_json::Value = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "name": "build-machines", "role": "runner-admin" }))
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let token = created["token"].as_str().unwrap();
    let mut request = registration("mac", 1, &[]);
    request.token = token.to_owned();
    let mut mac = Client::new(&server);
    mac.register(&request).unwrap();
    mac.heartbeat(Vec::new(), None).unwrap();
    assert_eq!(manage(&server, token, "mac", "pause").0, 200);
    assert_eq!(manage(&server, token, "agent-1", "resume").0, 200);
    assert_eq!(manage(&server, token, "mac", "revoke").0, 200);
    assert_eq!(manage(&server, token, "mac", "revoke").0, 404);
    request.token = "nobody".into();
    assert!(Client::new(&server).register(&request).is_err());

    let trail: Vec<protocol::AuditEntry> = get(&server, protocol::AUDIT);
    let done: Vec<(&str, Option<&str>, &str, u16)> = trail
        .iter()
        .rev()
        .filter(|e| e.action.starts_with("agent."))
        .map(|e| {
            (
                e.action.as_str(),
                e.object.as_deref(),
                e.actor.as_str(),
                e.status,
            )
        })
        .collect();
    let by = "token:build-machines";
    assert_eq!(
        done,
        [
            ("agent.register", Some("agent agent-1 mac"), by, 200),
            ("agent.pause", Some("agent mac"), by, 200),
            ("agent.resume", Some("agent agent-1"), by, 200),
            ("agent.revoke", Some("agent mac"), by, 200),
            ("agent.revoke", Some("agent mac"), by, 404),
            ("agent.register", None, "unknown credentials", 401),
        ]
    );
}

/// Why a job waits names a machine as it registered, not by the name of its host: the one
/// `runix agent list` shows, over a restart too.
#[test]
fn a_reason_names_a_machine_as_it_registered() {
    let postgres = runix_db::scratch::Postgres::start().ok();
    let url = postgres.as_ref().map(|p| p.url.as_str());
    let (address, first) = start_at(url);
    let mut server = format!("http://{address}");
    let mut request = registration("mac-mini", 1, &[]);
    request.profile.machine.name = "MacBook-Pro-7.local".into();
    request.profile.pools.clear();
    request.profile.machine.platform = "macos".into();
    Client::new(&server).register(&request).unwrap();
    let pipeline = submit(&server, "https://github.com/acme/api.git");
    let named = |server: &str| {
        let why = waiting(server, pipeline).expect("it waits");
        assert!(
            why.contains("mac-mini: ") && !why.contains("MacBook"),
            "{why}"
        );
    };
    named(&server);
    if let Some(postgres) = &postgres {
        drop(first);
        // As a server of before kept it.
        postgres
            .psql(
                "UPDATE agents SET profile = jsonb_set(profile, '{machine,name}', '\"MacBook-Pro-7.local\"')",
            )
            .unwrap();
        let (address, second) = start_at(url);
        std::mem::forget(second);
        server = format!("http://{address}");
        submit(&server, "https://github.com/acme/api.git");
        named(&server);
    } else {
        std::mem::forget(first);
    }
}

/// Sends `body` to a route of the API with `method`: the status and the answer.
fn call(server: &str, method: &str, path: &str, body: serde_json::Value) -> (u16, String) {
    let request = ureq::http::Request::builder()
        .method(method)
        .uri(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .unwrap();
    let mut answer = http().run(request).unwrap();
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
    )
}

fn set(server: &str, agent: &str, body: serde_json::Value) -> (u16, String) {
    call(server, "PUT", &protocol::agent(agent), body)
}

fn group(server: &str, name: &str, body: serde_json::Value) -> (u16, String) {
    call(
        server,
        "PUT",
        &format!("{}/{name}", protocol::RUNNER_GROUPS),
        body,
    )
}

fn agent_named(server: &str, name: &str) -> AgentView {
    get::<Vec<AgentView>>(server, protocol::AGENTS)
        .into_iter()
        .find(|a| a.name == name)
        .unwrap()
}

/// [`submit`], for a job on the machine `runner` asks for.
fn submit_on(server: &str, repository: &str, runner: &str) -> u64 {
    let (status, body) = call(
        server,
        "POST",
        protocol::PIPELINES,
        serde_json::json!({
            "workflow": format!("jobs:\n  build:\n    {runner}\n    steps: [{{ run: 'true' }}]\n"),
            "source": { "repository": repository, "revision": "abc123" },
        }),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Submitted>(&body).unwrap().pipeline
}

#[test]
fn a_machine_is_set_from_the_server() {
    use serde_json::json;
    let server = start();
    let a = register(&server, "a", 2, &[]).unwrap();

    // Refused, and nothing changes.
    for (body, why) in [
        (json!({}), "nothing to change"),
        (json!({ "capacity": 3 }), "a takes 2 at once at most"),
        (json!({ "capacity": 0 }), "a capacity of at least 1"),
        (json!({ "tags": ["two words"] }), "is not a tag"),
        (
            json!({ "tags": ["gpu"], "organisations": ["a/b"] }),
            "is not an organisation",
        ),
        (json!({ "projects": ["acme"] }), "is not a project"),
        (json!({ "group": "macs" }), "no runner group macs"),
    ] {
        let (status, said) = set(&server, "a", body.clone());
        assert_eq!(status, 400, "{body}: {said}");
        assert!(said.contains(why), "{body}: {said}");
    }
    assert_eq!(set(&server, "nobody", json!({ "capacity": 1 })).0, 404);
    let view = agent_named(&server, "a");
    assert_eq!((view.capacity, view.tags, view.group), (2, vec![], None));

    // Its tags: a job that waited for them goes to it at once.
    let tagged = submit_on(
        &server,
        "https://github.com/acme/api.git",
        "runner: { os: linux, labels: [gpu] }",
    );
    assert!(a.next().unwrap().is_none());
    assert_eq!(
        waiting(&server, tagged).as_deref(),
        Some("a: no tag gpu (it has none)")
    );
    let (status, body) = set(&server, "a", json!({ "tags": ["gpu", "gpu"] }));
    assert_eq!(status, 200, "{body}");
    let view: AgentView = serde_json::from_str(&body).unwrap();
    assert_eq!(view.tags, ["gpu"]);
    assert_eq!(a.next().unwrap().expect("gpu").task.pipeline, tagged);

    // Its capacity, below what the machine offers: one job runs, it is given no other.
    assert_eq!(set(&server, "a", json!({ "capacity": 1 })).0, 200);
    let next = submit(&server, "https://github.com/acme/api.git");
    assert!(a.next().unwrap().is_none());
    // Given back: as its machine registered it; the rest stays.
    let (status, body) = set(&server, "a", json!({ "capacity": null }));
    assert_eq!(status, 200, "{body}");
    let view: AgentView = serde_json::from_str(&body).unwrap();
    assert_eq!((view.capacity, view.tags), (2, vec!["gpu".to_owned()]));
    assert_eq!(a.next().unwrap().expect("room").task.pipeline, next);

    // Reserved from the server; an empty list is not what the machine says: with none, it
    // is shared again.
    let (status, body) = set(&server, "a", json!({ "organisations": ["ACME"] }));
    assert_eq!(status, 200, "{body}");
    let view: AgentView = serde_json::from_str(&body).unwrap();
    assert_eq!(view.organisations, ["acme"]);
    let other = submit(&server, "https://github.com/other/app.git");
    assert_eq!(
        waiting(&server, other).as_deref(),
        Some("1 machine is reserved to others")
    );
    assert_eq!(set(&server, "a", json!({ "organisations": [] })).0, 200);
    assert_ne!(
        waiting(&server, other).as_deref(),
        Some("1 machine is reserved to others")
    );

    // Its log says it, and the audit trail who did it.
    let log: String = http()
        .get(format!("{server}{}/a/log", protocol::AGENTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(log.contains("set from the server: tags gpu"), "{log}");
    assert!(
        log.contains("set from the server: capacity 2, as its machine registered"),
        "{log}"
    );
    let trail: Vec<protocol::AuditEntry> =
        get(&server, &format!("{}?action=agent.set", protocol::AUDIT));
    assert_eq!(trail[0].object.as_deref(), Some("agent a"));
    assert_eq!(trail[0].status, 200);
    assert!(trail[0].actor.starts_with("token:"), "{:?}", trail[0]);
}

#[test]
fn a_group_reserves_and_pauses_its_machines_together() {
    use serde_json::json;
    let server = start();
    let a = register(&server, "a", 1, &[]).unwrap();
    let b = register(&server, "b", 1, &["other"]).unwrap();
    let c = register(&server, "c", 1, &[]).unwrap();
    let groups = || -> Vec<protocol::RunnerGroup> { get(&server, protocol::RUNNER_GROUPS) };
    let turn = |to: &str| {
        let path = format!("{}/builders{to}", protocol::RUNNER_GROUPS);
        let method = if to.is_empty() { "DELETE" } else { "POST" };
        call(&server, method, &path, json!({}))
    };

    for (name, body, why) in [
        ("mac-ios", json!({}), "a pool machines join by what they"),
        ("Two%20words", json!({}), "a group name is"),
        ("builders", json!({ "projects": ["acme"] }), "not a project"),
    ] {
        let (status, said) = group(&server, name, body);
        assert_eq!(status, 400, "{name}: {said}");
        assert!(said.contains(why), "{name}: {said}");
    }
    assert_eq!(turn("/pause").0, 404);
    assert!(groups().is_empty());

    // Its name is a pool: a job asks for it, and says what it lacks until it has one.
    let pooled = submit_on(
        &server,
        "https://github.com/acme/api.git",
        "machine: { os: linux, pool: builders }",
    );
    assert!(c.next().unwrap().is_none());
    let why = waiting(&server, pooled).unwrap();
    assert!(
        why.contains(
            "c: not in pool builders (it needs a machine of the runner group of that name)"
        ),
        "{why}"
    );
    let (status, body) = group(&server, "builders", json!({ "organisations": ["acme"] }));
    assert_eq!(status, 201, "{body}");
    for name in ["a", "b"] {
        let (status, body) = set(&server, name, json!({ "group": "builders" }));
        assert_eq!(status, 200, "{body}");
        let view: AgentView = serde_json::from_str(&body).unwrap();
        assert_eq!(view.group.as_deref(), Some("builders"));
        assert!(view.pools.contains(&"builders".to_owned()), "{body}");
    }
    assert_eq!(
        groups(),
        [protocol::RunnerGroup {
            name: "builders".into(),
            organisations: vec!["acme".into()],
            projects: Vec::new(),
            paused: false,
            agents: vec!["a".into(), "b".into()],
            online: 2,
            running: 0,
            capacity: 2,
        }]
    );
    // b is reserved to other, its group to acme: it takes the jobs of neither, as the
    // group opens nothing its owner closed.
    assert!(b.next().unwrap().is_none());
    let others = submit(&server, "https://github.com/other/app.git");
    assert!(b.next().unwrap().is_none());
    assert!(a.next().unwrap().expect("pooled").task.pipeline == pooled);
    assert!(c.next().unwrap().expect("others").task.pipeline == others);

    // Paused: it takes nothing more, the jobs that wait say so, and what it runs goes on.
    let (status, body) = turn("/pause");
    assert_eq!(status, 200, "{body}");
    let view = agent_named(&server, "a");
    assert_eq!(
        (view.paused, view.group_paused, view.running),
        (false, true, 1)
    );
    let next = submit_on(
        &server,
        "https://github.com/acme/api.git",
        "machine: { os: linux, pool: builders }",
    );
    let why = waiting(&server, next).unwrap();
    assert!(why.contains("a: its group builders is paused"), "{why}");
    assert!(!why.contains("b:"), "{why}");
    // Changed meanwhile, it stays paused.
    let (status, body) = group(&server, "builders", json!({ "projects": ["acme/*"] }));
    assert_eq!(status, 200, "{body}");
    let now = &groups()[0];
    assert!(now.paused && now.organisations.is_empty(), "{now:?}");
    let (status, body) = turn("/resume");
    assert_eq!(status, 200, "{body}");

    // Not removed while machines are in it: they would be open to all.
    let (status, body) = turn("");
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("2 machines are in builders"), "{body}");
    for name in ["a", "b"] {
        assert_eq!(set(&server, name, json!({ "group": null })).0, 200);
    }
    assert_eq!(turn("").0, 200);
    assert!(groups().is_empty());
    let view = agent_named(&server, "a");
    assert_eq!(view.group, None);
    assert!(!view.pools.contains(&"builders".to_owned()));

    // Who did what.
    let trail: Vec<protocol::AuditEntry> = get(&server, protocol::AUDIT);
    for action in ["group.set", "group.pause", "group.resume", "group.delete"] {
        assert!(
            trail.iter().any(|e| e.action == action
                && e.object.as_deref() == Some("runner group builders")),
            "{action}: {trail:?}"
        );
    }
}

#[test]
fn what_the_server_set_outlives_a_registration_and_a_restart() {
    use serde_json::json;
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (address, first) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    let mut a = Client::new(&server);
    let mut machine = registration("a", 4, &["acme"]);
    machine.profile.tags = vec!["slow".into()];
    let secret = a.register(&machine).unwrap().secret;
    assert_eq!(
        group(&server, "builders", json!({ "projects": ["acme/api"] })).0,
        201
    );
    assert_eq!(
        call(
            &server,
            "POST",
            &format!("{}/builders/pause", protocol::RUNNER_GROUPS),
            json!({})
        )
        .0,
        200
    );
    let (status, body) = set(
        &server,
        "a",
        json!({ "tags": ["gpu"], "group": "builders", "capacity": 2 }),
    );
    assert_eq!(status, 200, "{body}");
    let as_set = |server: &str| {
        let view = agent_named(server, "a");
        assert_eq!(view.id, "agent-1");
        assert_eq!((view.capacity, view.tags), (2, vec!["gpu".to_owned()]));
        assert_eq!(view.organisations, ["acme"]);
        assert_eq!(view.group.as_deref(), Some("builders"));
        assert!(view.group_paused);
        assert_eq!(view.pools, ["linux-general", "builders"]);
    };
    as_set(&server);

    // Its machine changed, and registers again: the same, and what it offers now counts.
    machine.secret = Some(secret);
    machine.profile.machine.cpus = 8;
    machine.capacity = 3;
    let secret = a.register(&machine).unwrap().secret;
    as_set(&server);
    drop(first);

    // Another server on the same database.
    let (address, second) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    as_set(&server);
    let groups: Vec<protocol::RunnerGroup> = get(&server, protocol::RUNNER_GROUPS);
    assert_eq!(groups[0].projects, ["acme/api"]);
    assert!(groups[0].paused);
    assert_eq!(groups[0].agents, ["a"]);

    // Given back, it is what its machine registered last, never what was set.
    let (status, body) = set(
        &server,
        "a",
        json!({ "tags": null, "group": null, "capacity": null }),
    );
    assert_eq!(status, 200, "{body}");
    let given_back = |server: &str| {
        let view = agent_named(server, "a");
        assert_eq!((view.capacity, view.tags), (3, vec!["slow".to_owned()]));
        assert_eq!(view.pools, ["linux-general"]);
        assert_eq!(view.group, None);
    };
    given_back(&server);
    // A machine that offers less than it is set to is not given more.
    assert_eq!(set(&server, "a", json!({ "capacity": 3 })).0, 200);
    machine.secret = Some(secret);
    machine.capacity = 1;
    let mut a = Client::new(&server);
    a.register(&machine).unwrap();
    assert_eq!(agent_named(&server, "a").capacity, 1);
    drop(second);

    // With the database away: an error, and nothing changed.
    let (address, _third) = start_at(Some(&postgres.url));
    let server = format!("http://{address}");
    drop(postgres);
    let (status, body) = set(&server, "a", json!({ "tags": ["gpu"] }));
    assert_eq!(status, 500, "{body}");
    assert_eq!(group(&server, "macs", json!({})).0, 500);
    assert_eq!(agent_named(&server, "a").tags, ["slow"]);
    let groups: Vec<protocol::RunnerGroup> = get(&server, protocol::RUNNER_GROUPS);
    assert_eq!(groups.len(), 1);
}
