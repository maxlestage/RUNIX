//! A database that goes away while the server works, by a wire the test cuts and joins
//! again: what cannot be written is refused, never said to be done, and nothing is lost
//! once it is back; a server killed at the worst time; a node that loses the lead with a
//! stream still open.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_executor::{JobResult, Status, Stream};
use runix_runner::protocol::{
    self, JobState, Line, NodeView, PipelineView, Register, Source, Submit, Submitted,
};
use runix_runner::{Client, Error};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "away-test-token-0123456789";
const ANY: &str = "127.0.0.1:0";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-away-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A PostgreSQL, or none (no Docker here): the test is skipped, and says so.
fn postgres() -> Option<runix_db::scratch::Postgres> {
    runix_db::scratch::Postgres::start()
        .inspect_err(|e| eprintln!("skipped: no PostgreSQL in Docker here ({e})"))
        .ok()
}

/// A wire to the database, cut and joined at will.
struct Wire {
    /// The address of the database, through it.
    url: String,
    cut: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

fn wire(url: &str) -> Wire {
    let host = url.split('@').nth(1).unwrap().split('/').next().unwrap();
    let to = host.to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = url.replace(host, &listener.local_addr().unwrap().to_string());
    let cut = Arc::new(AtomicBool::new(false));
    let open: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
    {
        let (cut, open) = (cut.clone(), open.clone());
        std::thread::spawn(move || {
            for near in listener.incoming().map_while(Result::ok) {
                if cut.load(Ordering::SeqCst) {
                    continue;
                }
                let Ok(far) = TcpStream::connect(&to) else {
                    continue;
                };
                for (mut from, mut into) in [
                    (near.try_clone().unwrap(), far.try_clone().unwrap()),
                    (far.try_clone().unwrap(), near.try_clone().unwrap()),
                ] {
                    std::thread::spawn(move || {
                        let mut bytes = [0; 16 * 1024];
                        while let Ok(n @ 1..) = from.read(&mut bytes) {
                            if into.write_all(&bytes[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = into.shutdown(Shutdown::Both);
                    });
                }
                open.lock().unwrap().extend([near, far]);
            }
        });
    }
    Wire { url, cut, open }
}

impl Wire {
    fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn join(&self) {
        self.cut.store(false, Ordering::SeqCst);
    }
}

/// A server on `database` (a node of a cluster when it has a name), listening on
/// `listen`, gone when the sender is dropped, as if it were killed.
fn start(
    listen: &str,
    database: &str,
    node: Option<&str>,
    data: &std::path::Path,
    offline_after: u64,
) -> (String, std::sync::mpsc::Sender<()>) {
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(offline_after),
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
    let listener = TcpListener::bind(listen).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let node = node.map(|name| runix_api::Node {
        name: name.to_owned(),
        address: address.clone(),
    });
    let database = database.to_owned();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(async {
            match node {
                Some(node) => runix_api::node(config, &database, node).await.unwrap(),
                None => {
                    let db = runix_db::Db::connect(&database).await.unwrap();
                    runix_api::open(config, db).await.unwrap()
                }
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
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

fn get(server: &str, path: &str) -> (u16, String) {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn post(server: &str, path: &str) -> (u16, String) {
    let mut r = http()
        .post(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn submit(server: &str, workflow: &str) -> u64 {
    http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "abc123".into(),
            },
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

fn view(server: &str, id: u64) -> PipelineView {
    let (code, body) = get(server, &protocol::pipeline(id));
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn registration(name: &str, capacity: usize) -> Register {
    Register {
        token: TOKEN.into(),
        name: name.into(),
        capacity,
        organisations: Vec::new(),
        projects: Vec::new(),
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
                cpus: 2,
                memory: 4 << 30,
                disk_free: 20 << 30,
            },
            capabilities: vec![Capability {
                name: "git".into(),
                available: true,
                detail: "test".into(),
            }],
            simulators: Vec::new(),
            pools: runix_runner_agent::pools("linux", |n| n == "git"),
        },
        secret: None,
    }
}

fn register(server: &str, name: &str, capacity: usize) -> Client {
    let mut agent = Client::new(server);
    agent.register(&registration(name, capacity)).unwrap();
    agent
}

fn passed(id: &str) -> JobResult {
    JobResult {
        id: id.into(),
        status: Status::Passed,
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
    }
}

fn line(text: &str) -> Line {
    Line {
        stream: Stream::Stdout,
        text: text.into(),
        at: None,
    }
}

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn away<T: std::fmt::Debug>(answer: Result<T, Error>) {
    match answer {
        Err(Error::Unreachable(why)) => assert!(why.contains("503"), "{why}"),
        other => panic!("not refused for now: {other:?}"),
    }
}

#[test]
fn what_cannot_be_written_is_refused_and_nothing_of_it_is_lost() {
    let Some(postgres) = postgres() else { return };
    let wire = wire(&postgres.url);
    let data = temp("written");
    let (server, stop) = start(ANY, &wire.url, None, &data, 30);
    let agent = register(&server, "builder", 2);
    let one = "jobs:\n  build:\n    runner: linux\n    steps: [{ run: make }]\n";
    let built = submit(&server, one);
    let manual = submit(
        &server,
        "jobs:\n  deploy:\n    runner: linux\n    manual: true\n    steps: [{ run: make }]\n",
    );
    let job = agent.next().unwrap().expect("a job");
    assert_eq!(job.task.pipeline, built);
    // Printed by a program that writes anything: kept, whatever the database takes.
    agent
        .lines_from(job.task, 1, 0, &[line("one\0two")])
        .unwrap();

    wire.cut();
    // At once, as an agent, someone, and another agent would.
    std::thread::scope(|all| {
        all.spawn(|| away(agent.lines_from(job.task, 1, 1, &[line("three")])));
        all.spawn(|| away(agent.report(job.task, 1, passed("build"), Vec::new())));
    });
    let (code, said) = post(
        &server,
        &format!("/api/v1/pipelines/{manual}/jobs/0/approve"),
    );
    assert_eq!(code, 503, "{said}");
    wire.join();

    // Refused, and undone: nobody approved it.
    assert_eq!(
        view(&server, manual).jobs[0].state,
        JobState::Done(Status::WaitingApproval)
    );
    assert!(agent.next().unwrap().is_none());
    // Sent again, they are received, once.
    agent
        .lines_from(job.task, 1, 1, &[line("three")])
        .or_else(|e| match e {
            // Its end was heard already: its lines were too.
            Error::Refused(409, _) => Ok(()),
            e => Err(e),
        })
        .unwrap();
    agent
        .report(job.task, 1, passed("build"), Vec::new())
        .unwrap();

    // A job is not handed out either by a server that cannot say it was.
    let other = submit(&server, one);
    wire.cut();
    away(agent.next());
    wire.join();
    let job = agent.next().unwrap().expect("the job stayed in the queue");
    assert_eq!((job.task.pipeline, job.attempt), (other, 1));

    // And what was said to be received outlives the server.
    drop(stop);
    let (server, _stop) = start(ANY, &postgres.url, None, &data, 30);
    assert_eq!(
        view(&server, built).jobs[0].state,
        JobState::Done(Status::Passed)
    );
    let (_, log) = get(
        &server,
        &protocol::log(protocol::Task {
            pipeline: built,
            job: 0,
        }),
    );
    assert!(log.contains("one\u{fffd}two"), "{log}");
    assert_eq!(view(&server, other).jobs[0].state, JobState::Running);
}

#[test]
fn a_registration_the_database_does_not_keep_is_refused_and_changes_nothing() {
    let Some(postgres) = postgres() else { return };
    let wire = wire(&postgres.url);
    let data = temp("registered");
    let (server, stop) = start(ANY, &wire.url, None, &data, 60);
    let first = Client::new(&server)
        .register(&registration("mac", 1))
        .unwrap();
    let mut again = registration("studio", 4);
    again.secret = Some(first.secret.clone());
    // Another machine has the code of an invitation: refused, it is not used up.
    let mut other = registration("other", 1);
    let invited: serde_json::Value = http()
        .post(format!("{server}{}", protocol::INVITATIONS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "role": "runner" }))
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    other.token = invited["code"].as_str().unwrap().to_owned();

    wire.cut();
    std::thread::scope(|all| {
        all.spawn(|| away(Client::new(&server).register(&other)));
        all.spawn(|| away(Client::new(&server).register(&again)));
    });
    wire.join();

    // Neither a machine more, nor a change of the one there is.
    let agents = |server: &str| -> Vec<(String, String, usize)> {
        let (code, body) = get(server, protocol::AGENTS);
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Vec<protocol::AgentView>>(&body)
            .unwrap()
            .into_iter()
            .map(|a| (a.id, a.name, a.capacity))
            .collect()
    };
    let one = |id: &str, name: &str, capacity| (id.to_owned(), name.to_owned(), capacity);
    assert_eq!(agents(&server), [one("agent-1", "mac", 1)]);
    assert!(
        Client::resume(&server, &first.secret)
            .next()
            .unwrap()
            .is_none()
    );
    // Asked again: done, and there after a restart.
    let done = Client::new(&server).register(&again).unwrap();
    assert_eq!(done.agent, "agent-1");
    let done = Client::new(&server).register(&other).unwrap();
    assert_eq!(done.agent, "agent-2");
    drop(stop);
    let (server, _stop) = start(ANY, &wire.url, None, &data, 60);
    // Taken, after a restart too.
    let twice = Client::new(&server).register(&other);
    assert!(matches!(twice, Err(Error::Refused(401, _))), "{twice:?}");
    assert_eq!(
        agents(&server),
        [one("agent-1", "studio", 4), one("agent-2", "other", 1)]
    );
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn a_database_away_for_long_loses_no_agent() {
    let Some(postgres) = postgres() else { return };
    let wire = wire(&postgres.url);
    // The first request waits for the database longer than an agent may be silent.
    let (server, _stop) = start(ANY, &wire.url, None, &temp("long"), 4);
    let agent = register(&server, "builder", 1);
    let id = submit(
        &server,
        "jobs:\n  build:\n    runner: linux\n    steps: [{ run: make }]\n",
    );
    let job = agent.next().unwrap().expect("a job");
    let over = AtomicBool::new(false);
    std::thread::scope(|all| {
        // An agent that runs its job, and says so.
        all.spawn(|| {
            while !over.load(Ordering::SeqCst) {
                let _ = agent.heartbeat(vec![job.task], None);
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        std::thread::sleep(Duration::from_millis(700));
        wire.cut();
        // Something to write: whoever asks next holds the server until it gives up.
        let said = agent.lines_from(job.task, 1, 0, &[line("one")]);
        wire.join();
        over.store(true, Ordering::SeqCst);
        away(said);
        let v = view(&server, id);
        assert_eq!(v.jobs[0].state, JobState::Running, "{v:?}");
        assert_eq!(v.jobs[0].attempts, 1);
    });
    agent
        .report(job.task, 1, passed("build"), Vec::new())
        .unwrap();
    assert_eq!(
        view(&server, id).jobs[0].state,
        JobState::Done(Status::Passed)
    );
}

#[test]
fn a_server_killed_at_the_worst_time_leaves_no_job_behind() {
    let Some(postgres) = postgres() else { return };
    let data = temp("killed");
    let (server, stop) = start(ANY, &postgres.url, None, &data, 30);
    let agent = register(&server, "builder", 2);
    let id = submit(
        &server,
        "jobs:\n  a:\n    runner: linux\n    steps: [{ run: make }]\n  b:\n    runner: linux\n    needs: [a]\n    steps: [{ run: make }]\n",
    );
    let alone = submit(
        &server,
        "jobs:\n  build:\n    runner: linux\n    steps: [{ run: make }]\n",
    );
    // The answers that gave these jobs never came: nobody runs them.
    let first = agent.next().unwrap().expect("a job");
    assert_eq!(agent.next().unwrap().expect("a job").task.pipeline, alone);
    drop(stop);
    // Its database as it was, were it killed between the two: `a` failed, and `b` is not
    // told yet.
    let row = |db: &runix_db::Db, runtime: &tokio::runtime::Runtime| {
        let kept = runtime.block_on(db.pipelines()).unwrap();
        let p = kept.into_iter().find(|p| p.pipeline.id == id).unwrap();
        p.jobs[0].0.clone()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = runtime
        .block_on(runix_db::Db::connect(&postgres.url))
        .unwrap();
    let mut a = row(&db, &runtime);
    a.state = JobState::Done(Status::Failed {
        step: 1,
        code: Some(1),
    });
    runtime
        .block_on(db.save_job(id, first.task.job, "a", &a))
        .unwrap();

    let listen = server.trim_start_matches("http://");
    let (server, _stop) = start(listen, &postgres.url, None, &data, 30);
    let v = view(&server, id);
    assert!(
        matches!(v.jobs[1].state, JobState::Done(Status::Skipped(_))) && v.outcome.is_some(),
        "{v:?}"
    );
    // The agent knows nothing of the job it was given.
    for _ in 0..3 {
        agent.heartbeat(Vec::new(), None).unwrap();
    }
    let v = view(&server, alone);
    assert_eq!(v.jobs[0].state, JobState::Queued, "{v:?}");
    let job = agent.next().unwrap().expect("given again");
    assert_eq!((job.task.pipeline, job.attempt), (alone, 2));
}

#[test]
fn a_node_that_lost_the_lead_ends_what_it_had_open() {
    let Some(postgres) = postgres() else { return };
    let wire = wire(&postgres.url);
    let data = temp("lead");
    let nodes = |server: &str| -> Vec<NodeView> {
        serde_json::from_str(&get(server, protocol::NODES).1).unwrap_or_default()
    };
    let leads = |server: &str, name: &str| {
        nodes(server)
            .iter()
            .any(|n| n.name == name && n.role == "leader" && n.online)
    };
    let (a, _keep_a) = start(ANY, &wire.url, Some("a"), &data, 60);
    wait("node a leads", || leads(&a, "a"));
    let (b, _keep_b) = start(ANY, &postgres.url, Some("b"), &data, 60);
    wait("node b is there", || nodes(&b).len() == 2);

    // Someone follows the events, and never lets go.
    let events = http()
        .get(format!("{a}{}", protocol::EVENTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Accept", "text/event-stream")
        .config()
        .timeout_global(None)
        .build()
        .call()
        .unwrap();
    assert_eq!(events.status(), 200);
    let (ended, end) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in BufReader::new(events.into_body().into_reader()).lines() {}
        let _ = ended.send(());
    });
    assert!(end.recv_timeout(Duration::from_secs(1)).is_err());
    // And an agent waits there for a job, 20 seconds.
    let agent = register(&a, "builder", 1);
    let waiting = std::thread::spawn(move || {
        let began = Instant::now();
        (agent.next_within(runix_runner::WAIT), began.elapsed())
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!waiting.is_finished());

    wire.cut();
    let (answer, waited) = waiting.join().unwrap();
    away(answer);
    assert!(waited < Duration::from_secs(15), "let go after {waited:?}");
    wait("node b leads", || leads(&b, "b"));
    assert!(
        end.recv_timeout(Duration::from_secs(10)).is_ok(),
        "node a still shows a state of the past"
    );
    assert_eq!(get(&b, protocol::AGENTS).0, 200);
    // Back, it stands by: one leads.
    wire.join();
    wait("node a is back", || {
        let seen = nodes(&b);
        seen.iter().all(|n| n.online) && seen.iter().filter(|n| n.role == "leader").count() == 1
    });
    assert_eq!(get(&a, protocol::AGENTS).0, 503);
}
