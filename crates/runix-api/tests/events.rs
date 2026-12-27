//! `GET /api/v1/events`: a real server, a real agent, real jobs; what changes is sent over
//! a WebSocket as it happens, once, to the tokens that may read it.

use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::{Outcome, Status, Stream};
use runix_runner::Config;
use runix_runner::protocol::{self, Event, JobState, Register};
use runix_runner_agent::{Machine, Profile};
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const TOKEN: &str = "events-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-events-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(name: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(&format!("{name}-data")),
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

fn post(server: &str, token: &str, path: &str, body: &Value) -> Value {
    let mut r = http()
        .post(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .send_json(body)
        .unwrap();
    let text = r.body_mut().read_to_string().unwrap();
    assert!(r.status().is_success(), "{}: {text}", r.status());
    serde_json::from_str(&text).unwrap()
}

fn submit(server: &str, workflow: &str, repository: &str, revision: &str) -> u64 {
    post(
        server,
        TOKEN,
        protocol::PIPELINES,
        &json!({
            "workflow": workflow,
            "source": { "repository": repository, "revision": revision },
            "branch": "main",
        }),
    )["pipeline"]
        .as_u64()
        .unwrap()
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// A WebSocket on the events of `server`, as `token` (none: no header); the code of the
/// answer when it is refused.
fn connect(server: &str, token: Option<&str>, query: &str) -> Result<Socket, (u16, String)> {
    let url = format!(
        "{}{}{query}",
        server.replacen("http://", "ws://", 1),
        protocol::EVENTS
    );
    let mut request = url.into_client_request().unwrap();
    if let Some(token) = token {
        request
            .headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    }
    match tungstenite::connect(request) {
        Ok((mut socket, _)) => {
            if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
                stream
                    .set_read_timeout(Some(Duration::from_millis(100)))
                    .unwrap();
            }
            Ok(socket)
        }
        Err(tungstenite::Error::Http(response)) => Err((
            response.status().as_u16(),
            String::from_utf8_lossy(response.body().as_deref().unwrap_or_default()).into(),
        )),
        Err(e) => panic!("{e}"),
    }
}

/// The events received, each checked to be the JSON of an [`Event`] and to read back the
/// same, until `done` says so (at most a minute).
fn read(socket: &mut Socket, events: &mut Vec<Event>, mut done: impl FnMut(&[Event]) -> bool) {
    let start = Instant::now();
    while !done(events) {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out; received {events:#?}"
        );
        match socket.read() {
            Ok(Message::Text(text)) => {
                let event: Event = serde_json::from_str(&text).unwrap();
                assert_eq!(serde_json::to_string(&event).unwrap(), text.as_str());
                events.push(event);
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    // Interrupted: the machine was suspended meanwhile.
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => panic!("{e}"),
        }
    }
}

/// What arrives in `time`.
fn during(socket: &mut Socket, time: Duration) -> Vec<Event> {
    let until = Instant::now() + time;
    let mut events = Vec::new();
    read(socket, &mut events, |_| Instant::now() >= until);
    events
}

fn ended(events: &[Event], id: u64) -> bool {
    events
        .iter()
        .any(|e| matches!(e, Event::Pipeline { pipeline, outcome: Some(_), .. } if *pipeline == id))
}

fn lines(events: &[Event], of: &str) -> Vec<(usize, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Line {
                job, number, text, ..
            } if job == of => Some((*number, text.clone())),
            _ => None,
        })
        .collect()
}

fn states(events: &[Event], of: &str) -> Vec<JobState> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Job { job, state, .. } if job == of => Some(state.clone()),
            _ => None,
        })
        .collect()
}

/// A Git repository with one commit; returns its path and the commit.
fn repository(name: &str) -> (PathBuf, String) {
    let dir = temp(name);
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

#[test]
fn the_events_say_what_happens_as_it_happens() {
    let server = start("live");
    // Nobody without a token; no pipeline that is not there.
    assert_eq!(connect(&server, None, "").err().unwrap().0, 401);
    let (code, body) = connect(&server, Some(TOKEN), "?pipeline=999")
        .err()
        .unwrap();
    assert_eq!(code, 404, "{body}");

    let mut all = connect(&server, Some(TOKEN), "?logs=true").unwrap();
    assert!(during(&mut all, Duration::from_millis(500)).is_empty());

    // An agent: it is told as it registers.
    let (repo, commit) = repository("live-repo");
    let work = temp("live-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "events-machine".into(),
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
    let mut seen = Vec::new();
    read(&mut all, &mut seen, |e| {
        e.iter().any(|e| {
            matches!(e, Event::Runner { name, online: true, paused: false, capacity: 1, .. }
                if name == "events-machine")
        })
    });
    // What its machine uses, as it measured it at its heartbeat.
    read(&mut all, &mut seen, |e| {
        e.iter().any(|e| {
            matches!(e, Event::Runner { name, machine: Some(m), .. }
                if name == "events-machine" && m.memory_total > 0 && m.disk_total > 0
                    && m.memory_available <= m.memory_total && m.disk_available <= m.disk_total)
        })
    });

    let os = std::env::consts::OS;
    let id = submit(
        &server,
        &format!(
            r#"
pipeline:
  name: live
  jobs:
    build:
      runner: {os}
      steps:
        - checkout
        - run: cat hello.txt && echo one && sleep 1 && echo two
    test:
      runner: {os}
      needs: [build]
      steps:
        - run: sleep 1 && echo three
"#
        ),
        &repo.display().to_string(),
        &commit,
    );
    let mut events = Vec::new();
    read(&mut all, &mut events, |e| ended(e, id));

    // The pipeline first, as it is made; its outcome last, once its jobs said how they
    // ended and wrote all they wrote.
    let pipelines: Vec<&Event> = events
        .iter()
        .filter(|e| matches!(e, Event::Pipeline { .. }))
        .collect();
    assert!(
        matches!(pipelines[0], Event::Pipeline { pipeline, name, branch: Some(b), outcome: None, paused: false, .. }
            if *pipeline == id && name == "live" && b == "main"),
        "{events:#?}"
    );
    assert!(
        matches!(
            events.last().unwrap(),
            Event::Pipeline {
                outcome: Some(Outcome::Passed),
                done: 2,
                jobs: 2,
                ..
            }
        ),
        "{events:#?}"
    );
    // Its progress: none of its 2 jobs done at first, then one, then both; never back.
    let progress: Vec<usize> = pipelines
        .iter()
        .map(|e| match e {
            Event::Pipeline { done, jobs: 2, .. } => *done,
            _ => panic!("{e:?}"),
        })
        .collect();
    assert_eq!(progress.first(), Some(&0), "{progress:?}");
    assert!(progress.contains(&1), "{progress:?}");
    assert!(progress.windows(2).all(|w| w[0] <= w[1]), "{progress:?}");
    // Then what the server noticed: it passed, as the channels are told.
    let mut noticed = Vec::new();
    read(&mut all, &mut noticed, |e| {
        e.iter().any(|e| matches!(e, Event::Notification { .. }))
    });
    let notice = noticed
        .iter()
        .find_map(|e| match e {
            Event::Notification { notice } => Some(notice),
            _ => None,
        })
        .unwrap();
    assert_eq!(notice.event, "passed");
    assert_eq!(notice.title, format!("live #{id} passed"));
    assert_eq!(
        notice.path.as_deref(),
        Some(format!("/pipelines/{id}").as_str())
    );
    assert_eq!(notice.branch.as_deref(), Some("main"));
    let wire = serde_json::to_value(
        noticed
            .iter()
            .find(|e| matches!(e, Event::Notification { .. }))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(wire["type"], "notification");
    assert_eq!(wire["event"], "passed");
    assert!(wire["at"].as_u64().unwrap() > 0);
    // Each job run by the agent, then done; each state once.
    for job in ["build", "test"] {
        let states = states(&events, job);
        // A job taken as soon as it is made may be seen running first: the server is
        // looked at every 200 ms. `test` waits for `build`: it is seen queued.
        if job == "test" {
            assert_eq!(states.first(), Some(&JobState::Queued), "{events:#?}");
        }
        assert!(states.contains(&JobState::Running), "{events:#?}");
        assert_eq!(
            states.last(),
            Some(&JobState::Done(Status::Passed)),
            "{events:#?}"
        );
        assert!(states.windows(2).all(|w| w[0] != w[1]), "{states:?}");
    }
    assert!(events.iter().any(|e| matches!(e,
        Event::Job { job, state: JobState::Running, agent: Some(a), attempts: 1, .. }
            if job == "build" && a == "events-machine")));
    // Their lines, numbered from 1, in order, once.
    let build = lines(&events, "build");
    let texts: Vec<&str> = build.iter().map(|(_, t)| t.as_str()).collect();
    for wanted in ["hello from git", "one", "two"] {
        assert!(texts.contains(&wanted), "{build:?}");
    }
    // As they are written: `one` before the job ends, a second before `two`.
    let one = events
        .iter()
        .position(|e| matches!(e, Event::Line { text, .. } if text == "one"))
        .unwrap();
    let build_ends = events
        .iter()
        .position(
            |e| matches!(e, Event::Job { job, state: JobState::Done(_), .. } if job == "build"),
        )
        .unwrap();
    assert!(one < build_ends);
    let at = |text: &str| {
        events.iter().find_map(|e| match e {
            Event::Line { text: t, at, .. } if t == text => *at,
            _ => None,
        })
    };
    if let (Some(one), Some(two)) = (at("one"), at("two")) {
        assert!(two >= one + 900, "{one} {two}");
    }
    let numbers: Vec<usize> = build.iter().map(|(n, _)| *n).collect();
    assert_eq!(numbers, (1..=build.len()).collect::<Vec<_>>());
    assert!(lines(&events, "test").iter().any(|(_, t)| t == "three"));
    // The test job begins once the build is done: the order is the order of the server.
    let build_done = events
        .iter()
        .position(
            |e| matches!(e, Event::Job { job, state: JobState::Done(_), .. } if job == "build"),
        )
        .unwrap();
    let test_runs = events
        .iter()
        .position(
            |e| matches!(e, Event::Job { job, state: JobState::Running, .. } if job == "test"),
        )
        .unwrap();
    assert!(build_done < test_runs);

    // The wire: a job says its state as the API does.
    let done: Value = serde_json::to_value(
        events
            .iter()
            .find(
                |e| matches!(e, Event::Job { job, state: JobState::Done(_), .. } if job == "test"),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(done["type"], "job");
    assert_eq!(done["state"], "done");
    assert_eq!(done["detail"], "Passed");
    assert_eq!(done["agent"], "events-machine");
    let line = serde_json::to_value(
        events
            .iter()
            .find(|e| matches!(e, Event::Line { .. }))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(line["type"], "line");
    assert!(matches!(
        serde_json::from_value::<Event>(line.clone()).unwrap(),
        Event::Line {
            stream: Stream::Runix | Stream::Stdout | Stream::Stderr,
            ..
        }
    ));

    // Nothing more about it once it ended.
    let after = during(&mut all, Duration::from_millis(600));
    assert!(
        !after.iter().any(|e| !matches!(e, Event::Runner { .. })),
        "{after:#?}"
    );

    // Asked for later, one pipeline: all of it, its log so far, its outcome last.
    let mut one = connect(&server, Some(TOKEN), &format!("?pipeline={id}&logs=true")).unwrap();
    let mut again = Vec::new();
    read(&mut one, &mut again, |e| ended(e, id));
    assert_eq!(lines(&again, "build"), build);
    assert_eq!(states(&again, "test"), [JobState::Done(Status::Passed)]);
    assert!(again.iter().all(|e| !matches!(e, Event::Runner { .. })));
    assert!(during(&mut one, Duration::from_millis(500)).is_empty());
    // Without the logs, no lines.
    let mut quiet = connect(&server, Some(TOKEN), &format!("?pipeline={id}")).unwrap();
    let mut short = Vec::new();
    read(&mut quiet, &mut short, |e| ended(e, id));
    assert!(lines(&short, "build").is_empty());

    // A connection made after it ended is not told of it.
    let mut late = connect(&server, Some(TOKEN), "?logs=true").unwrap();
    let news = during(&mut late, Duration::from_millis(600));
    assert!(
        news.iter().all(|e| matches!(e, Event::Runner { .. })),
        "{news:#?}"
    );
    assert!(!news.is_empty());

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = all.close(None);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

fn profile() -> Profile {
    Profile {
        tags: Vec::new(),
        most: Default::default(),
        machine: Machine {
            gpus: 0,
            name: "elsewhere".into(),
            platform: "linux".into(),
            execution: "real".into(),
            architecture: "x86_64".into(),
            os_version: String::new(),
            cpus: 4,
            memory: 8 << 30,
            disk_free: 50 << 30,
        },
        capabilities: Vec::new(),
        simulators: Vec::new(),
        pools: runix_runner_agent::pools("linux", |_| false),
    }
}

#[test]
fn a_token_limited_to_projects_hears_of_their_pipelines_only() {
    let server = start("limited");
    let workflow = "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n";
    // An agent registered, that never asks for work: the jobs stay queued.
    runix_runner::Client::new(&server)
        .register(&Register {
            token: TOKEN.into(),
            name: "idle".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let ours = submit(
        &server,
        workflow,
        "https://github.com/acme/app.git",
        "abc123",
    );
    let theirs = submit(&server, workflow, "git@github.com:other/app.git", "abc123");
    let acme = post(
        &server,
        TOKEN,
        protocol::TOKENS,
        &json!({ "name": "acme-ci", "role": "developer", "projects": ["acme/*"] }),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let pipelines = |events: &[Event]| -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Pipeline { pipeline, .. } => Some(*pipeline),
                _ => None,
            })
            .collect()
    };
    // The owner: both pipelines, and the agent.
    let mut owner = connect(&server, Some(TOKEN), "").unwrap();
    let mut events = Vec::new();
    read(&mut owner, &mut events, |e| {
        pipelines(e).len() == 2 && e.iter().any(|e| matches!(e, Event::Runner { .. }))
    });
    assert_eq!(pipelines(&events), [ours, theirs]);
    assert!(events.iter().any(|e| matches!(e,
        Event::Runner { name, online: true, running: 0, .. } if name == "idle")));
    assert!(events.iter().any(|e| matches!(e,
        Event::Job { pipeline, state: JobState::Queued, waiting: None, .. } if *pipeline == ours)));

    // The limited token: its project's pipeline, not the other, nor the agents.
    let mut limited = connect(&server, Some(&acme), "").unwrap();
    let events = during(&mut limited, Duration::from_secs(1));
    assert_eq!(pipelines(&events), [ours], "{events:#?}");
    assert!(events.iter().all(|e| match e {
        Event::Job { pipeline, .. } => *pipeline == ours,
        Event::Pipeline { .. } => true,
        _ => false,
    }));
    let (code, body) = connect(&server, Some(&acme), &format!("?pipeline={theirs}"))
        .err()
        .unwrap();
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("other/app is not one of them"), "{body}");
    assert!(connect(&server, Some(&acme), &format!("?pipeline={ours}")).is_ok());

    // A pipeline made while connected is told at once, to who may read it.
    let third = submit(
        &server,
        workflow,
        "https://github.com/acme/web.git",
        "def456",
    );
    let mut events = Vec::new();
    read(&mut limited, &mut events, |e| pipelines(e).contains(&third));
    let mut events = Vec::new();
    read(&mut owner, &mut events, |e| pipelines(e).contains(&third));
    let fourth = submit(
        &server,
        workflow,
        "https://github.com/other/web.git",
        "def456",
    );
    let mut events = Vec::new();
    read(&mut owner, &mut events, |e| pipelines(e).contains(&fourth));
    assert!(!pipelines(&during(&mut limited, Duration::from_millis(600))).contains(&fourth));

    // What is noticed: told to who may read its pipeline. Both cancelled; the owner
    // hears of both, the limited token of its project's only.
    for id in [theirs, ours] {
        post(
            &server,
            TOKEN,
            &format!("{}/{id}/cancel", protocol::PIPELINES),
            &json!({}),
        );
    }
    let cancelled = |events: &[Event]| -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Notification { notice } if notice.event == "cancelled" => {
                    notice.path.clone()
                }
                _ => None,
            })
            .collect()
    };
    let mut events = Vec::new();
    read(&mut owner, &mut events, |e| cancelled(e).len() == 2);
    assert_eq!(
        cancelled(&events),
        [format!("/pipelines/{theirs}"), format!("/pipelines/{ours}")]
    );
    let mut events = Vec::new();
    read(&mut limited, &mut events, |e| !cancelled(e).is_empty());
    events.extend(during(&mut limited, Duration::from_millis(600)));
    assert_eq!(
        cancelled(&events),
        [format!("/pipelines/{ours}")],
        "{events:#?}"
    );
    assert!(
        events.iter().all(|e| match e {
            Event::Notification { notice } => notice.path == Some(format!("/pipelines/{ours}")),
            Event::Pipeline { pipeline, .. } | Event::Job { pipeline, .. } => *pipeline == ours,
            _ => false,
        }),
        "{events:#?}"
    );
}

/// The events of `server` as server-sent events, as `token`: each `data:` line read
/// back as an [`Event`], sent on as it arrives.
fn subscribe(server: &str, token: &str, query: &str) -> std::sync::mpsc::Receiver<Event> {
    use std::io::BufRead;
    let response = http()
        .get(format!("{server}{}{query}", protocol::EVENTS))
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "text/event-stream")
        .call()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"].to_str().unwrap(),
        "text/event-stream"
    );
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reader = std::io::BufReader::new(response.into_body().into_reader());
        for line in reader.lines() {
            let Ok(line) = line else { return };
            if let Some(data) = line.strip_prefix("data: ") {
                let event: Event = serde_json::from_str(data).unwrap();
                assert_eq!(serde_json::to_string(&event).unwrap(), data);
                if send.send(event).is_err() {
                    return;
                }
            }
        }
    });
    receive
}

/// The events received until `done` says so (at most a minute).
fn until(
    events: &std::sync::mpsc::Receiver<Event>,
    seen: &mut Vec<Event>,
    done: impl Fn(&[Event]) -> bool,
) {
    let start = Instant::now();
    while !done(seen) {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out; received {seen:#?}"
        );
        if let Ok(event) = events.recv_timeout(Duration::from_millis(100)) {
            seen.push(event);
        }
    }
}

#[test]
fn the_same_events_are_sent_as_server_sent_events() {
    let server = start("sse");
    let workflow = "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n";
    runix_runner::Client::new(&server)
        .register(&Register {
            token: TOKEN.into(),
            name: "idle".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let ours = submit(
        &server,
        workflow,
        "https://github.com/acme/app.git",
        "abc123",
    );
    let pipelines = |events: &[Event]| -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Pipeline { pipeline, .. } => Some(*pipeline),
                _ => None,
            })
            .collect()
    };

    // At first the pipelines not done and the agent; then what changes, as it changes.
    let owner = subscribe(&server, TOKEN, "");
    let mut events = Vec::new();
    until(&owner, &mut events, |e| {
        pipelines(e) == [ours] && e.iter().any(|e| matches!(e, Event::Runner { .. }))
    });
    assert!(events.iter().any(|e| matches!(e,
        Event::Job { pipeline, state: JobState::Queued, .. } if *pipeline == ours)));
    let theirs = submit(&server, workflow, "git@github.com:other/app.git", "abc123");
    until(&owner, &mut events, |e| {
        e.iter().any(|e| {
            matches!(e,
            Event::Job { pipeline, state: JobState::Queued, .. } if *pipeline == theirs)
        })
    });
    assert!(pipelines(&events).contains(&theirs));

    // A token limited to a project: its pipeline only, and no agent.
    let acme = post(
        &server,
        TOKEN,
        protocol::TOKENS,
        &json!({ "name": "acme-ci", "role": "developer", "projects": ["acme/*"] }),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let limited = subscribe(&server, &acme, "");
    let mut events = Vec::new();
    until(&limited, &mut events, |e| pipelines(e) == [ours]);
    std::thread::sleep(Duration::from_millis(600));
    events.extend(limited.try_iter());
    assert_eq!(pipelines(&events), [ours], "{events:#?}");
    assert!(
        !events.iter().any(|e| matches!(e, Event::Runner { .. })),
        "{events:#?}"
    );

    // One pipeline asked for: all of it.
    let one = subscribe(&server, TOKEN, &format!("?pipeline={theirs}&logs=true"));
    let mut events = Vec::new();
    until(&one, &mut events, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Job { pipeline, .. } if *pipeline == theirs))
    });
    assert_eq!(pipelines(&events), [theirs]);

    // Neither a WebSocket nor server-sent events asked for, or no token: refused.
    let plain = http()
        .get(format!("{server}{}", protocol::EVENTS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert!(plain.status().is_client_error(), "{}", plain.status());
    let anonymous = http()
        .get(format!("{server}{}", protocol::EVENTS))
        .header("Accept", "text/event-stream")
        .call()
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    let other = http()
        .get(format!("{server}{}?pipeline={theirs}", protocol::EVENTS))
        .header("Authorization", format!("Bearer {acme}"))
        .header("Accept", "text/event-stream")
        .call()
        .unwrap();
    assert_eq!(other.status(), 403);
}

#[test]
fn a_stream_ends_with_the_token_it_was_opened_with() {
    let server = start("revoked");
    let id = submit(
        &server,
        "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
        "https://github.com/acme/app.git",
        "abc123",
    );
    let token = |name: &str| {
        post(
            &server,
            TOKEN,
            protocol::TOKENS,
            &json!({ "name": name, "role": "viewer" }),
        )["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let leaked = token("leaked");
    let mut socket = connect(&server, Some(&leaked), "?logs=true").unwrap();
    let mut events = Vec::new();
    read(&mut socket, &mut events, |e| !e.is_empty());
    let sse = subscribe(&server, &leaked, "");
    let mut heard = Vec::new();
    until(&sse, &mut heard, |e| !e.is_empty());
    let follow = http()
        .get(format!(
            "{server}/api/v1/pipelines/{id}/jobs/0/log?follow=true"
        ))
        .header("Authorization", format!("Bearer {leaked}"))
        .call()
        .unwrap();
    assert_eq!(follow.status(), 200);
    let (done, followed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        done.send(
            follow
                .into_body()
                .read_to_string()
                .map_err(|e| e.to_string()),
        )
    });
    // Another token goes on hearing.
    let kept = subscribe(&server, &token("kept"), "");

    let revoked = http()
        .delete(format!("{server}{}/leaked", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(revoked.status(), 200);
    // The WebSocket is closed, and says why.
    let deadline = Instant::now() + Duration::from_secs(20);
    let why = loop {
        assert!(Instant::now() < deadline, "still open");
        match socket.read() {
            Ok(Message::Close(why)) => break why.unwrap(),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    // Interrupted: the machine was suspended meanwhile.
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(why.reason.as_str(), "the token is no longer valid");
    // The server-sent events and the log followed end.
    loop {
        match sse.recv_timeout(Duration::from_secs(20)) {
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(e) => panic!("still open: {e}"),
        }
    }
    followed
        .recv_timeout(Duration::from_secs(20))
        .expect("still followed")
        .unwrap();
    let theirs = submit(
        &server,
        "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
        "https://github.com/acme/app.git",
        "def456",
    );
    let mut heard = Vec::new();
    until(&kept, &mut heard, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Pipeline { pipeline, .. } if *pipeline == theirs))
    });
}
