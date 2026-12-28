//! What a job, a network or a source may do to an agent, with a real server and a real
//! agent that runs real jobs: a job that writes without ever ending its line, one that
//! leaves a program behind it, a Git server that never answers, thousands of files, a
//! network cut for longer than the server waits. The agent goes on, and so do its other
//! jobs.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "hardy-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-hardy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn server(name: &str, offline_after: u64, limits: runix_api::Limits) -> SocketAddr {
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(offline_after),
        webhook_secret: None,
        data: temp(&format!("{name}-data")),
        lab: false,
        limits,
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: Default::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, runix_api::router(config)).await
            })
    });
    address
}

/// An agent of the test, stopped when dropped.
struct Agent {
    stop: Arc<AtomicBool>,
    said: Arc<Mutex<Vec<String>>>,
    thread: Option<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
    work: PathBuf,
}

fn agent(name: &str, server: SocketAddr, capacity: usize) -> Agent {
    let work = temp(&format!("{name}-work"));
    let config = runix_runner::Config {
        server: format!("http://{server}"),
        token: TOKEN.into(),
        name: name.into(),
        capacity,
        work: work.clone(),
        poll: Duration::from_millis(50),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
    };
    let profile = runix_runner_agent::detect(&work);
    let (stop, said) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(Mutex::new(Vec::new())),
    );
    let thread = {
        let (stop, said) = (stop.clone(), said.clone());
        Some(std::thread::spawn(move || {
            runix_runner::serve(&config, &profile, &stop, &|line| {
                said.lock().unwrap().push(line.to_owned());
            })
        }))
    };
    Agent {
        stop,
        said,
        thread,
        work,
    }
}

impl Agent {
    fn said(&self) -> String {
        self.said.lock().unwrap().join("\n")
    }

    /// Whether it still runs: nothing its jobs did stopped it.
    fn works(&self) -> bool {
        !self.thread.as_ref().unwrap().is_finished()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

fn repo(name: &str) -> Source {
    let repo = temp(&format!("{name}-repo"));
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
        revision: git(&["rev-parse", "HEAD"]),
        repository: repo.display().to_string(),
    }
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn submit(server: SocketAddr, source: Source, workflow: &str) -> u64 {
    let mut answer = http()
        .post(format!("http://{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow
                .replace("runner: here", &format!("runner: {}", std::env::consts::OS)),
            source,
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    let text = answer.body_mut().read_to_string().unwrap();
    serde_json::from_str::<Submitted>(&text)
        .unwrap_or_else(|e| panic!("{e}: {text}"))
        .pipeline
}

fn get(server: SocketAddr, path: &str) -> String {
    http()
        .get(format!("http://{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_string()
        .unwrap()
}

/// The pipeline, once every job of it ended, within `seconds`.
fn done(server: SocketAddr, pipeline: u64, seconds: u64, agent: &Agent) -> PipelineView {
    let started = Instant::now();
    loop {
        let view: PipelineView =
            serde_json::from_str(&get(server, &protocol::pipeline(pipeline))).unwrap();
        if view
            .jobs
            .iter()
            .all(|j| matches!(j.state, JobState::Done(_)))
        {
            return view;
        }
        assert!(
            started.elapsed() < Duration::from_secs(seconds) && agent.works(),
            "{:?}\n{}",
            view.jobs.iter().map(|j| &j.state).collect::<Vec<_>>(),
            agent.said()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn log(server: SocketAddr, pipeline: u64, job: usize) -> String {
    get(
        server,
        &format!("/api/v1/pipelines/{pipeline}/jobs/{job}/log"),
    )
}

fn kill(pid: &Path) {
    if let Ok(pid) = std::fs::read_to_string(pid) {
        let _ = Command::new("kill").args(["-9", pid.trim()]).status();
    }
}

/// A workflow is written by whoever may push to a repository: whatever it says, it is
/// read or refused, and the server goes on for the others.
#[test]
fn no_workflow_stops_the_server() {
    let server = server("workflows", 30, runix_api::Limits::default());
    let on = |condition: &str| {
        format!(
            "jobs:\n  a:\n    runner: linux\n    if: '{condition}'\n    steps:\n      - checkout\n"
        )
    };
    let chain: String = (0..12_000)
        .map(|i| match i {
            11_999 => "  j11999: { runner: linux, steps: [checkout] }\n".to_owned(),
            _ => format!(
                "  j{i}: {{ runner: linux, needs: [j{}], steps: [checkout] }}\n",
                i + 1
            ),
        })
        .collect();
    for (workflow, taken) in [
        (on(&format!("{}true", "!".repeat(100_000))), false),
        (on(&format!("{}true", "!".repeat(900))), false),
        (
            on(&format!("{}true{}", "(".repeat(400), ")".repeat(400))),
            false,
        ),
        (on(&vec!["true"; 60_000].join(" && ")), false),
        (on(&vec!["true"; 400].join(" && ")), true),
        (format!("jobs:\n{chain}"), true),
        // Forty axes and an empty one: 2^40 combinations before it is seen.
        (
            format!(
                "jobs:\n  a:\n    runner: linux\n    matrix:\n{}      z: []\n    steps: [checkout]\n",
                (0..40)
                    .map(|i| format!("      a{i}: [1, 2]\n"))
                    .collect::<String>()
            ),
            false,
        ),
        (
            format!(
                "templates:\n{}  t30000: {{ runner: linux }}\njobs:\n  a: {{ extends: t0, steps: [checkout] }}\n",
                (0..30_000)
                    .map(|i| format!("  t{i}: {{ extends: t{} }}\n", i + 1))
                    .collect::<String>()
            ),
            false,
        ),
        (
            format!("jobs: {}{}", "[".repeat(50_000), "]".repeat(50_000)),
            false,
        ),
        (
            format!("jobs: {}{}", "{a: ".repeat(50_000), "}".repeat(50_000)),
            false,
        ),
    ] {
        let start: String = workflow.chars().take(80).collect();
        let answer = http()
            .post(format!("http://{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow,
                source: Source {
                    repository: "https://git.example/app".into(),
                    revision: "0".repeat(40),
                },
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap_or_else(|e| panic!("the server did not answer: {e}\n{start}"));
        assert_eq!(
            answer.status().is_success(),
            taken,
            "{}: {start}",
            answer.status()
        );
        assert!(!get(server, "/health").is_empty());
    }
}

#[test]
fn what_a_job_writes_never_stops_the_agent_nor_its_other_jobs() {
    let server = server("lines", 30, runix_api::Limits::default());
    let agent = agent("lines", server, 2);
    let pipeline = submit(
        server,
        repo("lines"),
        r#"jobs:
  beside:
    runner: here
    steps:
      - run: sleep 4; echo still here
  bundle:
    runner: here
    steps:
      - run: head -c 5000000 /dev/zero | tr '\0' x; echo; echo after it
      - run: 'line=$(head -c 200000 /dev/zero | tr "\0" y); for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do echo "$line"; done; echo the end'
"#,
    );
    let view = done(server, pipeline, 60, &agent);
    for job in &view.jobs {
        assert_eq!(
            job.state,
            JobState::Done(Status::Passed),
            "{}",
            agent.said()
        );
    }
    assert!(log(server, pipeline, 0).contains("still here"));
    let bundle = log(server, pipeline, 1);
    assert!(
        bundle.contains("… (a line of 5000000 bytes: its end is not kept)"),
        "{}",
        bundle.len()
    );
    assert!(bundle.contains("after it"));
    // Lines that are long, but not that long: all of each, in as many requests as needed.
    assert_eq!(bundle.matches(&"y".repeat(200_000)).count(), 15);
    assert!(bundle.contains("the end"));
    assert!(agent.works(), "{}", agent.said());
}

#[test]
fn a_program_left_behind_holds_neither_its_step_nor_the_time_of_its_job() {
    let server = server("behind", 30, runix_api::Limits::default());
    let agent = agent("behind", server, 2);
    let pids = temp("behind-pids");
    let (one, two) = (pids.join("one"), pids.join("two"));
    let started = Instant::now();
    let pipeline = submit(
        server,
        repo("behind"),
        &format!(
            r#"jobs:
  behind:
    runner: here
    steps:
      - run: (while :; do sleep 1; echo served; done) & echo $! > {one}; echo started
      - run: echo tested; sleep 2; kill -0 $(cat {one}) && echo it still serves
  late:
    runner: here
    timeout: 2s
    steps:
      - run: '{leaves} & echo $! > {two}; sleep 100'
"#,
            one = one.display(),
            two = two.display(),
            // Out of the group of the step, where the system has what does it.
            leaves = if cfg!(target_os = "linux") {
                "setsid sleep 90"
            } else {
                "sleep 90"
            },
        ),
    );
    let view = done(server, pipeline, 40, &agent);
    let took = started.elapsed();
    let logs = [log(server, pipeline, 0), log(server, pipeline, 1)];
    kill(&one);
    kill(&two);
    assert_eq!(view.jobs[0].state, JobState::Done(Status::Passed));
    for line in [
        "started",
        "something it started still runs",
        "tested",
        "it still serves",
    ] {
        assert!(logs[0].contains(line), "{line}: {}", logs[0]);
    }
    assert_eq!(
        view.jobs[1].state,
        JobState::Done(Status::TimedOut { step: 1 }),
        "{}",
        logs[1]
    );
    assert!(took < Duration::from_secs(30), "{took:?}");
}

#[test]
fn a_git_server_that_never_answers_holds_the_agent_no_longer_than_the_job() {
    let server = server("silent", 30, runix_api::Limits::default());
    let agent = agent("silent", server, 1);
    // It takes the connections, and says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let held: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
    {
        let held = held.clone();
        std::thread::spawn(move || {
            for stream in silent.incoming().flatten() {
                held.lock().unwrap().push(stream);
            }
        });
    }
    let source = || Source {
        repository: format!("git://127.0.0.1:{port}/app.git"),
        revision: "0123456789012345678901234567890123456789".into(),
    };
    let steps = "    runner: here\n    steps:\n      - run: echo never\n";
    let late = submit(
        server,
        source(),
        &format!("jobs:\n  late:\n    timeout: 2s\n{steps}"),
    );
    let view = done(server, late, 20, &agent);
    assert_eq!(
        view.jobs[0].state,
        JobState::Done(Status::TimedOut { step: 0 }),
        "{}",
        log(server, late, 0)
    );

    let cancelled = submit(server, source(), &format!("jobs:\n  stopped:\n{steps}"));
    let started = Instant::now();
    while held.lock().unwrap().len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(20), "never cloned");
        std::thread::sleep(Duration::from_millis(50));
    }
    http()
        .post(format!(
            "http://{server}/api/v1/pipelines/{cancelled}/cancel"
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap();
    // The only place of this agent is free again: another job runs.
    let next = submit(server, repo("silent"), &format!("jobs:\n  next:\n{steps}"));
    let view = done(server, next, 20, &agent);
    assert_eq!(view.jobs[0].state, JobState::Done(Status::Passed));
}

#[test]
fn an_artifact_of_thousands_of_files_arrives_with_the_result_of_its_job() {
    // Fewer requests than files: the agent waits, and goes on.
    let limits = runix_api::Limits {
        per_second: 800,
        burst: 400,
        ..runix_api::Limits::default()
    };
    let server = server("files", 30, limits);
    let agent = agent("files", server, 1);
    let folder = "a-long-name-as-those-of-a-generated-documentation-have/".repeat(3);
    let pipeline = submit(
        server,
        repo("files"),
        &format!(
            r#"jobs:
  docs:
    runner: here
    steps:
      - run: mkdir -p site/{folder} && for i in $(seq 1 9000); do echo $i > site/{folder}$i.html; done
      - artifact: {{ upload: site, name: site }}
"#
        ),
    );
    let view = done(server, pipeline, 100, &agent);
    assert_eq!(
        view.jobs[0].state,
        JobState::Done(Status::Passed),
        "{}",
        agent.said()
    );
    assert_eq!(view.jobs[0].attempts, 1);
    assert_eq!(view.jobs[0].artifacts[0].files.len(), 9000);
    assert!(
        log(server, pipeline, 0).contains("1 artifact sent to the server (9000 files"),
        "{}",
        agent.said()
    );
}

/// Between the agent and its server: what passes, until it is cut.
fn relay(to: SocketAddr) -> (SocketAddr, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let cut = Arc::new(AtomicBool::new(false));
    let is_cut = cut.clone();
    std::thread::spawn(move || {
        for from in listener.incoming().flatten() {
            if is_cut.load(Ordering::SeqCst) {
                continue;
            }
            let there = TcpStream::connect(to).unwrap();
            for (mut one, mut other) in [
                (from.try_clone().unwrap(), there.try_clone().unwrap()),
                (there, from),
            ] {
                let is_cut = is_cut.clone();
                std::thread::spawn(move || {
                    let mut buffer = [0; 1 << 14];
                    while let Ok(n) = one.read(&mut buffer) {
                        if n == 0
                            || is_cut.load(Ordering::SeqCst)
                            || other.write_all(&buffer[..n]).is_err()
                        {
                            break;
                        }
                    }
                    let _ = one.shutdown(Shutdown::Both);
                    let _ = other.shutdown(Shutdown::Both);
                });
            }
        }
    });
    (address, cut)
}

/// The server gave the job back while the agent was out of touch, and gives it to the
/// same one when it is back: it stops the first attempt before it starts the second.
#[test]
fn a_job_given_again_to_the_agent_that_still_runs_it_never_runs_twice_at_once() {
    let server = server("twice", 3, runix_api::Limits::default());
    let (between, cut) = relay(server);
    let agent = agent("twice", between, 2);
    let trace = temp("twice-trace").join("trace");
    let pipeline = submit(
        server,
        repo("twice"),
        &format!(
            r#"jobs:
  deploy:
    runner: here
    retry: {{ max: 1, on: [runner_lost] }}
    steps:
      - run: echo start >> {trace}; for i in $(seq 1 60); do sleep 0.2; echo $i; done; echo end >> {trace}
"#,
            trace = trace.display()
        ),
    );
    let read = || std::fs::read_to_string(&trace).unwrap_or_default();
    let started = Instant::now();
    while read().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    cut.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(6));
    cut.store(false, Ordering::SeqCst);
    let view = done(server, pipeline, 60, &agent);
    assert_eq!(
        view.jobs[0].state,
        JobState::Done(Status::Passed),
        "{}",
        agent.said()
    );
    assert_eq!(view.jobs[0].attempts, 2);
    // Longer than the first would have taken to end.
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(read(), "start\nstart\nend\n", "{}", agent.said());
}
