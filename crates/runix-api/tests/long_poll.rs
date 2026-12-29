//! Agents that wait on the server for a job: answered at once when one becomes ready for
//! them, whatever made it ready, and let go when they are not to be given any. Each waits
//! 20 seconds, and an agent asks every 20 seconds: a server or an agent that would only
//! see things then fails these tests, however slow the machine.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use runix_executor::{JobResult, Status};
use runix_runner::protocol::{
    self, Assignment, JobState, PipelineView, Register, Source, Submit, Submitted,
};
use runix_runner::{Client, Config, Error, WAIT};
use runix_runner_agent::{Machine, Profile};

const TOKEN: &str = "long-poll-test-token-0123456789";

/// At once, on a machine however loaded: well before the request would end by itself.
const SOON: Duration = Duration::from_secs(12);

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-long-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A server whose agents are lost after `offline_after` without a word.
fn start(name: &str, offline_after: Duration) -> String {
    serve(name, offline_after, false)
}

/// The same; made before what runs it is there (`early`), or by it.
fn serve(name: &str, offline_after: Duration, early: bool) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after,
        webhook_secret: None,
        data: temp(&format!("{name}-data")),
        lab: true,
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
    let config = move || runix_api::router(config);
    let made: Result<axum::Router, _> = if early { Ok(config()) } else { Err(config) };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let router = made.unwrap_or_else(|make| make());
                axum::serve(listener, router).await
            })
    });
    format!("http://{address}")
}

/// Long enough for a request to wait the 20 seconds it accepts.
const LONG: Duration = Duration::from_secs(60);

fn call(server: &str, method: &str, path: &str, body: serde_json::Value) -> String {
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let request = ureq::http::Request::builder()
        .method(method)
        .uri(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .unwrap();
    let mut answer = http.run(request).unwrap();
    let text = answer.body_mut().read_to_string().unwrap();
    assert!(
        answer.status().is_success(),
        "{method} {path}: {} {text}",
        answer.status()
    );
    text
}

fn post(server: &str, path: &str) {
    call(server, "POST", path, serde_json::json!({}));
}

fn submit_from(server: &str, source: Source, jobs: &str) -> u64 {
    let body = Submit {
        workflow: format!("jobs:\n{jobs}"),
        source,
        branch: Some("main".into()),
        tag: None,
        event: None,
        approve: Vec::new(),
        parameters: Default::default(),
    };
    let answer = call(
        server,
        "POST",
        protocol::PIPELINES,
        serde_json::to_value(body).unwrap(),
    );
    serde_json::from_str::<Submitted>(&answer).unwrap().pipeline
}

/// A pipeline of `jobs`, none of which is really run.
fn submit(server: &str, jobs: &str) -> u64 {
    let source = Source {
        repository: "https://example.com/acme/app".into(),
        revision: "abc".into(),
    };
    submit_from(server, source, jobs)
}

fn job(name: &str, more: &str) -> String {
    format!("  {name}:\n    runner: linux\n{more}    steps:\n      - run: echo {name}\n")
}

fn view(server: &str, id: u64) -> PipelineView {
    let text = call(
        server,
        "GET",
        &protocol::pipeline(id),
        serde_json::json!({}),
    );
    serde_json::from_str(&text).unwrap()
}

/// An agent of a Linux machine of 8 GB, by hand.
fn client(server: &str, name: &str, capacity: usize) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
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
                    cpus: 4,
                    memory: 8 << 30,
                    disk_free: 50 << 30,
                },
                capabilities: Vec::new(),
                simulators: Vec::new(),
                pools: runix_runner_agent::pools("linux", |_| false),
            },
            secret: None,
        })
        .unwrap();
    client
}

type Answer = Result<Option<Assignment>, Error>;

/// A request that waits, on a thread; its answer, and how long it took.
struct Waiting(JoinHandle<(Answer, Duration)>);

fn wait(client: &Client) -> Waiting {
    let client = client.clone();
    let waiting = std::thread::spawn(move || {
        let began = Instant::now();
        (client.next_within(WAIT), began.elapsed())
    });
    // There, before anything else happens.
    std::thread::sleep(Duration::from_millis(500));
    Waiting(waiting)
}

impl Waiting {
    fn waits(&self) -> bool {
        !self.0.is_finished()
    }

    /// Answered, before it would have been anyway.
    fn answer(self, what: &str) -> Answer {
        let (answer, took) = self.0.join().unwrap();
        assert!(took < SOON, "{what}: {took:?}, {answer:?}");
        answer
    }

    /// The job it was given at once.
    fn job(self, what: &str) -> Assignment {
        self.answer(what).unwrap().expect(what)
    }
}

fn finish(client: &Client, given: &Assignment, status: Status) {
    client
        .report(
            given.task,
            given.attempt,
            JobResult {
                id: given.job.id.clone(),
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
            },
            Vec::new(),
        )
        .unwrap();
}

/// Nothing could look for the agents that wait when it was made.
#[test]
fn a_server_made_before_what_runs_it_wakes_them_as_well() {
    let server = serve("early", LONG, true);
    let one = client(&server, "one", 1);
    let waiting = wait(&one);
    assert!(waiting.waits());
    submit(&server, &job("a", ""));
    assert_eq!(waiting.job("submitted").job.id, "a");
}

#[test]
fn a_job_goes_at_once_to_an_agent_that_waits_whatever_made_it_ready() {
    let server = start("ready", LONG);
    let one = client(&server, "one", 1);
    let two = client(&server, "two", 1);

    // An agent of before does not say that it waits: it does not.
    let began = Instant::now();
    assert!(one.next().unwrap().is_none());
    assert!(began.elapsed() < SOON);

    // Submitted.
    let waiting = wait(&one);
    assert!(waiting.waits());
    submit(
        &server,
        &(job("a", "") + &job("b", "    needs: [a]\n") + &job("c", "    needs: [b]\n")),
    );
    let a = waiting.job("submitted");
    assert_eq!(a.job.id, "a");

    // What it needs has passed, on another agent.
    let waiting = wait(&two);
    assert!(waiting.waits());
    finish(&one, &a, Status::Passed);
    let b = waiting.job("its needs done");
    assert_eq!(b.job.id, "b");

    // Retried, once failed: with what waited for it.
    let failed = Status::Failed {
        step: 0,
        code: Some(1),
    };
    finish(&two, &b, failed);
    let waiting = wait(&one);
    assert!(waiting.waits());
    post(
        &server,
        &format!("{}/jobs/1/retry", protocol::pipeline(b.task.pipeline)),
    );
    let again = waiting.job("retried");
    assert_eq!((again.job.id.as_str(), again.attempt), ("b", 2));
    let waiting = wait(&two);
    finish(&one, &again, Status::Passed);
    let c = waiting.job("after a retry");
    assert_eq!(c.job.id, "c");
    finish(&two, &c, Status::Passed);

    // Approved.
    let id = submit(&server, &job("deploy", "    manual: true\n"));
    let waiting = wait(&one);
    assert!(waiting.waits());
    post(
        &server,
        &format!("{}/jobs/0/approve", protocol::pipeline(id)),
    );
    let given = waiting.job("approved");
    finish(&one, &given, Status::Passed);

    // Its pipeline resumed.
    let hold = submit(
        &server,
        &(job("x", "") + &job("y", "    needs: [x]\n    manual: true\n")),
    );
    let x = one.next().unwrap().expect("a job");
    post(&server, &format!("{}/pause", protocol::pipeline(hold)));
    finish(&one, &x, Status::Passed);
    post(
        &server,
        &format!("{}/jobs/1/approve", protocol::pipeline(hold)),
    );
    let waiting = wait(&one);
    assert!(waiting.waits());
    post(&server, &format!("{}/resume", protocol::pipeline(hold)));
    let y = waiting.job("resumed");
    assert_eq!(y.job.id, "y");
    finish(&one, &y, Status::Passed);
}

#[test]
fn a_place_freed_is_taken_at_once_by_an_agent_that_waits() {
    let server = start("place", LONG);
    let one = client(&server, "one", 2);

    // The quota of the organisation: raised, then a job of it ended.
    call(
        &server,
        "PUT",
        "/api/v1/organisations/acme/quota",
        serde_json::json!({ "jobs": 1 }),
    );
    submit(&server, &(job("a", "") + &job("b", "") + &job("c", "")));
    let a = one.next().unwrap().expect("a job");
    let waiting = wait(&one);
    assert!(waiting.waits());
    finish(&one, &a, Status::Passed);
    let b = waiting.job("a quota freed");
    let waiting = wait(&one);
    assert!(waiting.waits());
    call(
        &server,
        "PUT",
        "/api/v1/organisations/acme/quota",
        serde_json::json!({ "jobs": null }),
    );
    let c = waiting.job("a quota raised");
    finish(&one, &b, Status::Passed);

    // Room: the other job of the machine holds most of its memory.
    finish(&one, &c, Status::Passed);
    let asks = "    resources:\n      memory: 5GB\n";
    submit(&server, &(job("large", asks) + &job("larger", asks)));
    let large = one.next().unwrap().expect("a job");
    let waiting = wait(&one);
    assert!(waiting.waits());
    finish(&one, &large, Status::Passed);
    let larger = waiting.job("room freed");
    finish(&one, &larger, Status::Passed);

    // Paused, it waits all the same, and has its job once resumed.
    post(&server, "/api/v1/agents/one/pause");
    submit(&server, &job("d", ""));
    let waiting = wait(&one);
    assert!(waiting.waits());
    post(&server, "/api/v1/agents/one/resume");
    let d = waiting.job("the agent resumed");
    finish(&one, &d, Status::Passed);

    // A fault that lasts its time: nothing but the clock says that it is over.
    call(
        &server,
        "POST",
        protocol::FAULTS,
        serde_json::json!({ "kind": "machine-unhealthy", "target": "one", "duration": "3s" }),
    );
    submit(&server, &job("e", ""));
    let waiting = wait(&one);
    assert!(waiting.waits());
    waiting.job("a fault that ended");
}

#[test]
fn one_job_ends_the_wait_of_one_agent() {
    let server = start("many", LONG);
    let agents: Vec<Client> = (0..12)
        .map(|n| client(&server, &format!("agent-{n}"), 1))
        .collect();
    let waiting: Vec<Waiting> = std::thread::scope(|scope| {
        let all: Vec<_> = agents.iter().map(|a| scope.spawn(|| wait(a))).collect();
        all.into_iter().map(|w| w.join().unwrap()).collect()
    });
    submit(&server, &(job("a", "") + &job("b", "") + &job("c", "")));
    let began = Instant::now();
    let there = |waiting: &[Waiting]| waiting.iter().filter(|w| !w.waits()).count();
    while there(&waiting) < 3 {
        assert!(began.elapsed() < SOON, "{} answered", there(&waiting));
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(there(&waiting), 3, "the others wait on");

    // What they waited is not taken for a slow server.
    let metrics = call(&server, "GET", protocol::METRICS, serde_json::json!({}));
    let took = metrics
        .lines()
        .find(|l| {
            l.starts_with("runix_http_request_duration_seconds_sum") && l.contains(protocol::NEXT)
        })
        .and_then(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
        .expect("the time of those requests");
    assert!(
        took < 1.5,
        "{took} s, three requests that waited 500 ms each at least"
    );
}

/// A request that waits, whose connection closes once dropped.
fn request(server: &str, secret: &str) -> std::net::TcpStream {
    let mut stream = std::net::TcpStream::connect(server.trim_start_matches("http://")).unwrap();
    let body = r#"{"wait":20}"#;
    write!(
        stream,
        "POST {} HTTP/1.1\r\nHost: runix\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        protocol::NEXT,
        body.len()
    )
    .unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    assert!(stream.read(&mut [0; 1]).is_err(), "it waits");
    stream
}

/// Its client gone, or its agent asking anew behind a proxy that kept it: a request that
/// waits is given nothing, which would be lost.
#[test]
fn a_request_nobody_listens_to_is_given_nothing() {
    let server = start("gone", LONG);
    let one = client(&server, "one", 1);

    // The agent asks anew: the request before it is answered, without a job.
    let old = wait(&one);
    assert!(old.waits());
    let new = wait(&one);
    assert!(old.answer("replaced").unwrap().is_none());
    assert!(new.waits());
    submit(&server, &job("a", ""));
    let a = new.job("the last request");
    finish(&one, &a, Status::Passed);

    // The connection closed.
    let mut agent = client(&server, "two", 1);
    let secret = agent.renew().unwrap().secret;
    agent.use_secret(&secret);
    drop(request(&server, &secret));
    std::thread::sleep(Duration::from_millis(500));
    let id = submit(&server, &job("b", ""));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(view(&server, id).jobs[0].state, JobState::Queued);
    assert_eq!(one.next().unwrap().expect("a job").job.id, "b");
}

/// A machine stopped as it waited for a job, long before it is taken to be offline: the
/// one it would go to, since it passed it there, asks for none any more, and another that
/// waits has it.
#[test]
fn no_job_is_kept_for_a_machine_that_asks_for_none_any_more() {
    let server = start("away", Duration::from_secs(120));
    let mut warm = client(&server, "warm", 1);
    submit(&server, &job("a", ""));
    let a = warm.next_within(WAIT).unwrap().expect("a");
    std::thread::sleep(Duration::from_millis(20));
    finish(&warm, &a, Status::Passed);

    // Both wait: it goes where it passed. Which asks anew as soon as it is answered.
    let cold = client(&server, "cold", 1);
    let waits = wait(&cold);
    let there = wait(&warm);
    submit(&server, &job("a", ""));
    let a = there.job("where it passed");
    finish(&warm, &a, Status::Passed);

    let secret = warm.renew().unwrap().secret;
    drop(request(&server, &secret));
    let id = submit(&server, &job("a", ""));
    let began = Instant::now();
    let a = waits.job("the other stopped");
    assert_eq!(a.task.pipeline, id);
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
    finish(&cold, &a, Status::Passed);

    // Alone, it is waited for: it says why, and the job is given to it once it is back.
    warm.use_secret(&secret);
    drop(request(&server, &secret));
    submit(&server, &(job("b", "") + &job("c", "")));
    let b = cold.next().unwrap().expect("a job");
    let id = b.task.pipeline;
    let began = Instant::now();
    let other = 1 - b.task.job;
    loop {
        let waiting = view(&server, id).jobs[other].waiting.clone();
        let said = "warm: asks for no job any more (stopped, or cut off from the server)";
        if waiting.as_ref().is_some_and(|w| w.contains(said)) {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(20), "{waiting:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(wait(&warm).job("it is back").task.job, other);
}

#[test]
fn an_agent_that_waits_is_heard_told_and_let_go() {
    let server = start("told", LONG);
    let mut one = client(&server, "one", 1);

    // Its secret renewed, and the new one used, while a request waits with the old one.
    let waiting = wait(&one);
    let secret = one.renew().unwrap().secret;
    one.use_secret(&secret);
    one.heartbeat(Vec::new(), None).unwrap();
    assert!(waiting.waits());
    submit(&server, &job("a", ""));
    let a = waiting.job("its secret renewed");
    finish(&one, &a, Status::Passed);

    // It stops: it is given nothing any more.
    let waiting = wait(&one);
    assert!(waiting.waits());
    one.stopping().unwrap();
    assert!(waiting.answer("stopping").unwrap().is_none());

    // Revoked: told so.
    let waiting = wait(&one);
    assert!(waiting.waits());
    call(
        &server,
        "DELETE",
        "/api/v1/agents/one",
        serde_json::json!({}),
    );
    match waiting.answer("revoked") {
        Err(Error::Refused(403, why)) => assert!(why.contains("revoked"), "{why}"),
        other => panic!("{other:?}"),
    }
}

/// A machine that died as its request waited, the connection not closed: the job it was
/// given meanwhile never started, and another agent has it, whatever its `retry`.
#[test]
fn a_job_given_to_a_machine_that_died_as_it_waited_goes_to_another() {
    let server = start("dead", Duration::from_secs(3));
    let dead = client(&server, "dead", 1);
    let waiting = {
        let dead = dead.clone();
        std::thread::spawn(move || {
            // Its wait is cut to half of what an agent may say nothing.
            loop {
                if let Some(given) = dead.next_within(WAIT).unwrap() {
                    return given;
                }
            }
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    let id = submit(&server, &job("a", ""));
    let given = waiting.join().unwrap();
    assert_eq!(given.task.pipeline, id);
    // Not a word of it.
    let began = Instant::now();
    let other = client(&server, "other", 1);
    let again = loop {
        assert!(began.elapsed() < Duration::from_secs(30));
        if let Some(again) = other.next_within(WAIT).unwrap() {
            break again;
        }
    };
    assert_eq!((again.task.pipeline, again.attempt), (id, 2));
    finish(&other, &again, Status::Passed);
    assert_eq!(
        view(&server, id).jobs[0].state,
        JobState::Done(Status::Passed)
    );
}

/// The answer that gave a job was lost on the way: the agent, which asks again, says that
/// it does not have it, and is given it at once. Not when it said it has it, nor when it
/// says nothing of what it has.
#[test]
fn a_job_that_never_reached_its_agent_is_given_again_as_soon_as_it_asks() {
    let server = start("reached", Duration::from_secs(120));
    let agent = client(&server, "box", 2);
    let id = submit(&server, &(job("a", "") + &job("b", "    needs: [a]\n")));
    let lost = agent.next_within(WAIT).unwrap().expect("a");
    // An agent of before: nothing is known, for as long as heartbeats do not tell.
    assert!(agent.next().unwrap().is_none());
    let began = Instant::now();
    let given = agent.next_having(WAIT, Some(Vec::new())).unwrap().unwrap();
    assert!(began.elapsed() < SOON, "{:?}", began.elapsed());
    assert_eq!((given.task, given.attempt), (lost.task, 2));
    let log = call(
        &server,
        "GET",
        &format!("/api/v1/pipelines/{id}/jobs/0/log"),
        serde_json::json!({}),
    );
    assert!(log.contains("never received it"), "{log}");
    // It has it now, and said so: whatever a request says that left before.
    agent.heartbeat(vec![given.task], None).unwrap();
    for has in [Some(vec![given.task]), Some(Vec::new()), None] {
        assert!(agent.next_having(Duration::ZERO, has).unwrap().is_none());
    }
    finish(&agent, &given, Status::Passed);
    let b = agent.next_having(WAIT, Some(Vec::new())).unwrap().unwrap();
    assert_eq!((b.job.id.as_str(), b.attempt), ("b", 1));
}

/// The same, once the agent said that it has the job: it may have run some of it, and it
/// is not run a second time unless its `retry` says so.
#[test]
fn a_job_its_agent_said_it_has_is_not_run_twice() {
    let server = start("confirmed", Duration::from_secs(6));
    let quiet = client(&server, "quiet", 1);
    // There as it asks: its wait is cut to half of what an agent may say nothing, and a
    // machine that is slow to submit would be after it.
    let id = submit(&server, &job("a", ""));
    let given = quiet.next_within(WAIT).unwrap().expect("submitted");
    quiet.heartbeat(vec![given.task], None).unwrap();
    let other = client(&server, "other", 1);
    let began = Instant::now();
    while view(&server, id).outcome.is_none() {
        assert!(began.elapsed() < Duration::from_secs(30));
        assert!(other.next().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(50));
    }
    match &view(&server, id).jobs[0].state {
        JobState::Done(Status::Unavailable(why)) => {
            assert!(why.contains("stopped answering"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

/// An agent that stops goes on with its jobs, and says so again and again: no job waits
/// for it meanwhile, though it has less to do than the others.
#[test]
fn no_job_waits_for_an_agent_that_stops_while_it_still_works() {
    let server = start("leaving", LONG);
    let leaving = client(&server, "leaving", 4);
    let staying = client(&server, "staying", 4);
    submit(&server, &(job("a", "") + &job("b", "") + &job("c", "")));
    let a = leaving.next().unwrap().expect("a job");
    for _ in 0..2 {
        staying.next().unwrap().expect("a job");
    }
    leaving.stopping().unwrap();
    let line = protocol::Line::now(runix_executor::Stream::Stdout, "still there");
    leaving.lines(a.task, &[line]).unwrap();
    let waiting = wait(&staying);
    submit(&server, &job("d", ""));
    assert_eq!(waiting.job("not left to the one that stops").job.id, "d");
}

/// A Git repository with one commit.
fn repository(name: &str) -> Source {
    let dir = temp(name);
    std::fs::write(dir.join("README.md"), "app\n").unwrap();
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
    git(&["commit", "--quiet", "-m", "app"]);
    Source {
        repository: dir.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    }
}

/// A real agent, that asks for a job every 20 seconds unless it waits for one.
fn agent(server: &str, name: &str, capacity: usize) -> (Arc<AtomicBool>, JoinHandle<()>) {
    let work = temp(&format!("{name}-work"));
    let config = Config {
        server: server.to_owned(),
        token: TOKEN.into(),
        name: name.into(),
        capacity,
        poll: Duration::from_secs(20),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
        work: work.clone(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let agent = std::thread::spawn(move || {
        let profile = runix_runner_agent::detect(&work);
        runix_runner::serve(&config, &profile, &stopped, &|_| {}).unwrap();
    });
    let began = Instant::now();
    while !call(server, "GET", protocol::AGENTS, serde_json::json!({})).contains(name) {
        assert!(began.elapsed() < SOON);
        std::thread::sleep(Duration::from_millis(20));
    }
    (stop, agent)
}

fn done(server: &str, id: u64, within: Duration) -> PipelineView {
    let began = Instant::now();
    loop {
        let view = view(server, id);
        if view.outcome.is_some() {
            for job in &view.jobs {
                assert_eq!(job.state, JobState::Done(Status::Passed), "{view:?}");
            }
            return view;
        }
        assert!(began.elapsed() < within, "{view:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_agent_starts_its_jobs_one_after_the_other_without_waiting_to_ask() {
    let server = start("chain", LONG);
    let source = repository("chain-repo");
    let os = std::env::consts::OS;
    let chain: String = (0..6)
        .map(|n| {
            let needs = match n {
                0 => String::new(),
                n => format!("    needs: [j{}]\n", n - 1),
            };
            job(&format!("j{n}"), &needs).replace("linux", os)
        })
        .collect();
    for (name, capacity) in [("single", 1), ("double", 2)] {
        let (stop, agent) = agent(&server, name, capacity);
        // Idle a while: it waits.
        std::thread::sleep(Duration::from_secs(1));
        let id = submit_from(&server, source.clone(), &chain);
        done(&server, id, Duration::from_secs(18));
        // With a job that runs and a free place: the next one all the same.
        if capacity > 1 {
            let long = job("long", "").replace("linux", os);
            let long = long.replace("echo long", "sleep 15");
            let long = submit_from(&server, source.clone(), &long);
            std::thread::sleep(Duration::from_secs(1));
            let next = submit_from(
                &server,
                source.clone(),
                &job("next", "").replace("linux", os),
            );
            done(&server, next, Duration::from_secs(12));
            assert!(view(&server, long).outcome.is_none(), "beside it");
            post(&server, &format!("{}/cancel", protocol::pipeline(long)));
        }
        // Asked to stop as it waits: it does not wait to.
        std::thread::sleep(Duration::from_secs(1));
        let asked = Instant::now();
        stop.store(true, Ordering::Relaxed);
        agent.join().unwrap();
        assert!(asked.elapsed() < SOON, "{:?}", asked.elapsed());
    }
}

/// Nothing to do, its request waits: the server hears from it all the same.
#[test]
fn an_agent_that_waits_is_never_taken_to_be_offline() {
    let server = start("beats", Duration::from_secs(6));
    let (stop, agent) = agent(&server, "idle", 1);
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(10) {
        let agents = call(&server, "GET", protocol::AGENTS, serde_json::json!({}));
        assert!(agents.contains(r#""online":true"#), "{agents}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let log = call(
        &server,
        "GET",
        "/api/v1/agents/idle/log",
        serde_json::json!({}),
    );
    assert!(!log.contains("offline"), "{log}");
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap();
}
