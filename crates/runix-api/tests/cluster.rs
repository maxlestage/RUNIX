//! Several nodes on one database: one leads, the other stands by and takes over when
//! the leader dies, in the middle of a job, which ends as if nothing happened.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{self, JobState, NodeView, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "cluster-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-cluster-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A node named `name`, on the database; it dies (its connections closed, its port
/// free) when the sender is dropped.
fn node(
    name: &str,
    database: &str,
    data: &std::path::Path,
) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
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
    let node = runix_api::Node {
        name: name.to_owned(),
        address: address.clone(),
    };
    let database = database.to_owned();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime
            .block_on(runix_api::node(config, &database, node))
            .unwrap();
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        });
        ready.send(()).unwrap();
        let _ = stopped.recv();
        // Killed: every task and connection of the node ends with its runtime.
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    (address, stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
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

fn nodes(server: &str) -> Vec<NodeView> {
    let (code, body) = get(server, protocol::NODES);
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn leader(server: &str) -> Option<String> {
    nodes(server)
        .into_iter()
        .find(|n| n.role == "leader" && n.online)
        .map(|n| n.name)
}

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_standby_node_takes_over_when_the_leader_dies() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    // The nodes share their files, as on one computer.
    let data = temp("data");
    let (a, kill_a) = node("a", &postgres.url, &data);
    wait("node a leads", || leader(&a).as_deref() == Some("a"));
    let (b, _keep_b) = node("b", &postgres.url, &data);
    wait("node b is there", || nodes(&a).len() == 2);
    // Without a token, nothing.
    assert_eq!(
        http()
            .get(format!("{b}{}", protocol::NODES))
            .call()
            .unwrap()
            .status(),
        401
    );
    // The standby answers 503 and says who leads.
    let (code, body) = get(&b, protocol::AGENTS);
    assert_eq!(code, 503);
    assert!(body.contains("node a leads"), "{body}");
    assert_eq!(get(&a, protocol::AGENTS).0, 200);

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
    let os = std::env::consts::OS;
    let id = http()
        .post(format!("{a}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: format!(
                "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: for i in $(seq 1 20); do echo line $i; sleep 0.1; done\n      - run: mkdir -p out && echo built > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
            ),
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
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
        .pipeline;

    // The agent knows both nodes; the standby first: it goes to the one that answers.
    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: format!("{b},{a}"),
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
    let log = |server: &str| {
        get(
            server,
            &protocol::log(protocol::Task {
                pipeline: id,
                job: 0,
            }),
        )
        .1
    };
    wait("the job prints on node a", || log(&a).contains("line 3"));

    // The leader dies in the middle of the job.
    drop(kill_a);
    let died = Instant::now();
    wait("node b leads", || leader(&b).as_deref() == Some("b"));
    let took_over = died.elapsed();
    assert!(took_over < Duration::from_secs(10), "{took_over:?}");

    let started = Instant::now();
    let v: PipelineView = loop {
        let (code, body) = get(&b, &protocol::pipeline(id));
        assert_eq!(code, 200, "{body}");
        let v: PipelineView = serde_json::from_str(&body).unwrap();
        if v.outcome.is_some() {
            break v;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{v:?}");
    assert_eq!(v.jobs[0].attempts, 1);
    assert_eq!(v.jobs[0].artifacts.len(), 1, "{v:?}");
    let text = log(&b);
    for i in 1..=20 {
        let wanted = format!("line {i}");
        assert_eq!(
            text.lines().filter(|l| l.ends_with(&wanted)).count(),
            1,
            "{wanted}: {text}"
        );
    }
    // The artifact, sent to node b, is there to download.
    let artifact = &v.jobs[0].artifacts[0];
    let (code, body) = get(
        &b,
        &protocol::artifact_file(
            protocol::Task {
                pipeline: id,
                job: 0,
            },
            &artifact.name,
            &artifact.files[0].path,
        ),
    );
    assert_eq!((code, body.as_str()), (200, "built\n"));

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

#[test]
fn the_nodes_are_not_told_to_who_guesses_tokens() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let data = temp("guess-data");
    let (a, _keep_a) = node("a", &postgres.url, &data);
    wait("node a leads", || leader(&a).as_deref() == Some("a"));
    assert_eq!(get(&a, protocol::AGENTS).0, 200);
    let guess = |token: u32| {
        http()
            .get(format!("{a}{}", protocol::NODES))
            .header("Authorization", format!("Bearer guessed-{token}"))
            .call()
            .unwrap()
            .status()
            .as_u16()
    };
    let most = runix_api::Limits::default().auth_failures;
    for token in 0..most {
        assert_eq!(guess(token), 401);
    }
    assert_eq!(guess(most), 429);
    // Locked out of everything the node serves, not of this route alone.
    assert_eq!(get(&a, protocol::NODES).0, 429);
    assert_eq!(get(&a, protocol::AGENTS).0, 429);
}

#[test]
fn a_named_token_is_told_the_nodes_by_each_of_them() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let data = temp("named-data");
    let (a, _keep_a) = node("a", &postgres.url, &data);
    wait("node a leads", || leader(&a).as_deref() == Some("a"));
    let (b, _keep_b) = node("b", &postgres.url, &data);
    wait("node b is there", || nodes(&a).len() == 2);
    let make = |name: &str, role: &str, projects: &[&str]| -> String {
        let mut answer = http()
            .post(format!("{a}{}", protocol::TOKENS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(serde_json::json!({
                "name": name, "role": role, "projects": projects,
            }))
            .unwrap();
        assert_eq!(answer.status(), 201);
        let body: serde_json::Value = answer.body_mut().read_json().unwrap();
        body["token"].as_str().unwrap().to_owned()
    };
    let asks = |token: &str, node: &str, path: &str| {
        http()
            .get(format!("{node}{path}"))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap()
            .status()
            .as_u16()
    };
    let watcher = make("watcher", "viewer", &[]);
    let limited = make("web-watcher", "viewer", &["acme/web"]);
    // It registers agents: it reads nothing, on a node that stands by either.
    let enrol = make("enrol", "runner", &[]);
    for node in [&a, &b] {
        assert_eq!(asks(&enrol, node, protocol::NODES), 403);
    }
    // As often as a script that watches the nodes: it locks nobody out.
    for _ in 0..=runix_api::Limits::default().auth_failures {
        for node in [&a, &b] {
            assert_eq!(asks(&watcher, node, protocol::NODES), 200);
            // The nodes belong to every project.
            assert_eq!(asks(&limited, node, protocol::NODES), 403);
        }
    }
    assert_eq!(asks(&watcher, &a, protocol::AGENTS), 200);
    // Revoked on the node that leads, it is nobody on either.
    let revoked = http()
        .delete(format!("{a}{}/watcher", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(revoked.status(), 200);
    for node in [&a, &b] {
        assert_eq!(asks(&watcher, node, protocol::NODES), 401);
    }
}
