//! An agent that delivers results to its server: however long a file takes, and whatever
//! the server answers for one of them, the agent goes on saying it is alive and
//! delivering the others. The server is a small one of this test, which says when each
//! request came.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_executor::{Artifact, JobResult, Status};
use runix_runner::protocol::{self, Assignment, Source, Task};
use runix_runner::{Config, Error, Play};

/// A request: when it came, its path, its body.
type Request = (Instant, String, Vec<u8>);

/// What a server answers a request: its status and its body, after what it does first.
type Answer = dyn Fn(&str, &[u8]) -> (u16, String) + Send + Sync;

struct Server {
    address: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

/// A request read whole: its length said, or in chunks.
fn read(stream: &mut BufReader<TcpStream>) -> Option<(String, Vec<u8>)> {
    let mut line = String::new();
    stream.read_line(&mut line).ok().filter(|n| *n > 0)?;
    let path = line.split_whitespace().nth(1)?.to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).ok()?;
        match line.trim().split_once(':') {
            Some((name, value)) => {
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned())
            }
            None => break,
        };
    }
    let mut body = Vec::new();
    if headers.contains_key("transfer-encoding") {
        loop {
            let mut size = String::new();
            stream.read_line(&mut size).ok()?;
            let size = usize::from_str_radix(size.trim(), 16).ok()?;
            let mut chunk = vec![0; size + 2];
            stream.read_exact(&mut chunk).ok()?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    } else if let Some(length) = headers.get("content-length") {
        body = vec![0; length.parse().ok()?];
        stream.read_exact(&mut body).ok()?;
    }
    Some((path, body))
}

fn serve(answer: Arc<Answer>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<Request>>> = Arc::default();
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (answer, seen) = (answer.clone(), seen.clone());
            std::thread::spawn(move || {
                let mut stream = BufReader::new(stream);
                while let Some((path, body)) = read(&mut stream) {
                    seen.lock()
                        .unwrap()
                        .push((Instant::now(), path.clone(), body.clone()));
                    let (status, text) = answer(&path, &body);
                    // In one piece: in several, each answer waits 40 ms for the network.
                    let answer = format!(
                        "HTTP/1.1 {status} -\r\nContent-Length: {}\r\n\r\n{text}",
                        text.len()
                    );
                    if stream.get_mut().write_all(answer.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    Server { address, requests }
}

impl Server {
    /// When the requests of this path came.
    fn when(&self, path: &str) -> Vec<Instant> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p, _)| p == path)
            .map(|(at, _, _)| *at)
            .collect()
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-deliver-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What the server answers besides: an agent registered, heard from every second, and
/// one job of each name, `jobs`, handed out in order.
fn usual(path: &str, jobs: &Mutex<Vec<&'static str>>) -> (u16, String) {
    match path {
        protocol::REGISTER => (
            200,
            serde_json::json!({ "agent": "a", "secret": "s", "offline_after": 3 }).to_string(),
        ),
        protocol::HEARTBEAT => (200, r#"{"cancel":[]}"#.into()),
        protocol::NEXT => {
            let mut jobs = jobs.lock().unwrap();
            if jobs.is_empty() {
                return (204, String::new());
            }
            let name = jobs.remove(0);
            let plan = runix_workflow::plan(
                &runix_workflow::parse(&format!(
                    "jobs:\n  {name}:\n    runner: linux\n    steps:\n      - run: echo\n"
                ))
                .unwrap(),
                &runix_workflow::Context::default(),
            );
            let assignment = Assignment {
                variables: Vec::new(),
                task: Task {
                    pipeline: name.len() as u64,
                    job: 0,
                },
                pipeline: "p".into(),
                source: Source {
                    repository: "r".into(),
                    revision: "v".into(),
                },
                job: plan.jobs[0].clone(),
                attempt: 1,
                secrets: Vec::new(),
                peers: Vec::new(),
                git: None,
                fork: false,
                source_here: false,
                cache: None,
                folders_key: None,
                usual: Vec::new(),
            };
            (200, serde_json::to_string(&assignment).unwrap())
        }
        _ => (204, String::new()),
    }
}

/// Every job passes at once; the one named `large` keeps an artifact.
fn play() -> Play {
    Arc::new(|assignment, dir, _, _, _, _, _| {
        let artifacts = if assignment.job.id == "large" {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("app"), "built").unwrap();
            vec![Artifact {
                name: "dist".into(),
                dir: dir.to_path_buf(),
                files: vec![("app".into(), "ab".repeat(32))],
            }]
        } else {
            Vec::new()
        };
        JobResult {
            id: assignment.job.id.clone(),
            status: Status::Passed,
            attempts: 1,
            duration: Duration::ZERO,
            log: None,
            artifacts,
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
    })
}

fn config(server: &Server, work: &Path) -> Config {
    Config {
        server: server.address.clone(),
        token: "t".into(),
        name: "box".into(),
        capacity: 2,
        work: work.to_path_buf(),
        poll: Duration::from_millis(20),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
    }
}

/// An agent that keeps its results in `work`, until `done` says so; what it said.
fn work(
    server: &Server,
    work: &Path,
    done: impl Fn(&[String]) -> bool,
) -> (Result<(), Error>, Vec<String>) {
    work_with(server, work, play(), done)
}

/// [`work`], with another way to play its jobs.
fn work_with(
    server: &Server,
    work: &Path,
    play: Play,
    done: impl Fn(&[String]) -> bool,
) -> (Result<(), Error>, Vec<String>) {
    let stop = Arc::new(AtomicBool::new(false));
    let said: Arc<Mutex<Vec<String>>> = Arc::default();
    let agent = {
        let (config, stop, said) = (config(server, work), stop.clone(), said.clone());
        std::thread::spawn(move || {
            runix_runner::serve_as(
                &config,
                &runix_runner_agent::detect(&config.work),
                Some(&config.work.join(runix_runner::IDENTITY)),
                &stop,
                &|text| said.lock().unwrap().push(text.to_owned()),
                play,
            )
        })
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(&said.lock().unwrap()) && !agent.is_finished() {
        assert!(Instant::now() < deadline, "{:?}", said.lock().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.store(true, Ordering::Relaxed);
    let ended = agent.join().unwrap();
    let said = said.lock().unwrap().clone();
    (ended, said)
}

fn finished(name: &str) -> String {
    protocol::finish(Task {
        pipeline: name.len() as u64,
        job: 0,
    })
}

#[test]
fn an_agent_is_heard_from_and_works_while_a_file_goes_to_its_server() {
    let dir = folder("slow");
    let blob = protocol::blob(&"ab".repeat(32));
    let jobs = Mutex::new(vec!["large", "ok"]);
    let server = serve(Arc::new(move |path: &str, body: &[u8]| {
        if path == protocol::BLOBS_MISSING {
            return (200, String::from_utf8_lossy(body).into_owned());
        }
        if path == blob {
            // Longer than the time after which the server gives the jobs of a silent
            // agent back (3 s here).
            std::thread::sleep(Duration::from_secs(5));
            return (201, String::new());
        }
        usual(path, &jobs)
    }));
    let (ended, said) = work(&server, &dir, |_| {
        !server.when(&finished("large")).is_empty() && !server.when(&finished("ok")).is_empty()
    });
    ended.unwrap();
    let sent = server.when(&protocol::blob(&"ab".repeat(32)));
    assert_eq!(sent.len(), 1, "sent once: {said:?}");
    let large = server.when(&finished("large"))[0];
    assert!(large - sent[0] >= Duration::from_secs(5));
    // The other job was taken, run and delivered meanwhile.
    assert!(server.when(&finished("ok"))[0] < large, "{said:?}");
    // Never silent for as long as the server waits for.
    let beats: Vec<Instant> = server
        .when(protocol::HEARTBEAT)
        .into_iter()
        .filter(|at| (sent[0]..large).contains(at))
        .collect();
    assert!(beats.len() >= 3, "{} heartbeats", beats.len());
    let mut last = sent[0];
    for at in beats.into_iter().chain([large]) {
        assert!(
            at - last < Duration::from_secs(3),
            "silent: {:?}",
            at - last
        );
        last = at;
    }
    // Each of them names the job whose file is on its way: it is not an orphan.
    for (at, path, body) in server.requests.lock().unwrap().iter() {
        if path == protocol::HEARTBEAT && (sent[0]..large).contains(at) {
            let beat: protocol::Heartbeat = serde_json::from_slice(body).unwrap();
            assert!(beat.running.iter().any(|t| t.pipeline == 5), "{beat:?}");
        }
    }
    assert_eq!(
        std::fs::read_dir(dir.join(runix_runner::QUEUE))
            .unwrap()
            .count(),
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_result_that_never_passes_stops_neither_the_others_nor_the_agent() {
    let dir = folder("never");
    let refuse = Arc::new(AtomicBool::new(true));
    let refusing = refuse.clone();
    // `never`: the server fails each time; `bad`: it refuses it for good; `ok`: taken.
    let jobs = Mutex::new(vec!["never", "bad", "ok"]);
    let server = serve(Arc::new(move |path: &str, _: &[u8]| {
        if path == finished("never") && refusing.load(Ordering::Relaxed) {
            return (500, "no".into());
        }
        if path == finished("bad") {
            return (422, "not a result".into());
        }
        usual(path, &jobs)
    }));
    let given_up = |said: &[String]| said.iter().any(|l| l.contains("tried 10 times"));
    let (ended, said) = work(&server, &dir, given_up);
    ended.unwrap();
    assert_eq!(server.when(&finished("never")).len(), 10, "{said:?}");
    assert_eq!(server.when(&finished("ok")).len(), 1, "{said:?}");
    assert!(
        server.when(&finished("ok"))[0] < server.when(&finished("never"))[3],
        "the others did not wait: {said:?}"
    );
    // Refused as it is: not sent again, not kept.
    assert_eq!(server.when(&finished("bad")).len(), 1, "{said:?}");
    let queue = dir.join(runix_runner::QUEUE);
    assert_eq!(std::fs::read_dir(&queue).unwrap().count(), 1);
    // Kept for its next start, and delivered then.
    refuse.store(false, Ordering::Relaxed);
    let (ended, said) = work(&server, &dir, |_| {
        std::fs::read_dir(&queue).unwrap().count() == 0
    });
    ended.unwrap();
    assert_eq!(server.when(&finished("never")).len(), 11, "{said:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The page of a proxy is said in its title; what the server says, as it is.
#[test]
fn a_refusal_of_a_proxy_is_told_from_one_of_the_server() {
    let page = "<html>\r\n<head><title>413 Request Entity\n Too Large</title></head>\r\n<body><hr><center>nginx</center></body></html>";
    let told = runix_runner::told(413, page.into());
    assert!(
        told.starts_with(
            "413 Request Entity Too Large (said by a proxy before the server: it takes smaller"
        ),
        "{told}"
    );
    assert_eq!(
        runix_runner::told(403, "<!DOCTYPE html><p>no".into()),
        "a page (said by a proxy before the server)"
    );
    for said in ["no such job", "", "<é", "{\"error\": \"no\"}"] {
        assert_eq!(runix_runner::told(404, said.into()), said);
    }
}

/// A result the server, or a proxy before it, finds too large: dropped, its job would be run
/// again and again.
#[test]
fn a_result_too_large_goes_without_its_reports_then_without_its_artifacts() {
    let dir = folder("large");
    let jobs = Mutex::new(vec!["large", "tested"]);
    let most = Arc::new(Mutex::new(Vec::new()));
    let told = most.clone();
    let server = serve(Arc::new(move |path: &str, body: &[u8]| {
        if path == protocol::BLOBS_MISSING {
            return (200, "[]".into());
        }
        if path == finished("large") || path == finished("tested") {
            let finish: serde_json::Value = serde_json::from_slice(body).unwrap();
            let count = |of: &serde_json::Value| of.as_array().unwrap().len();
            let (tests, artifacts) = (
                count(&finish["result"]["tests"]),
                count(&finish["artifacts"]),
            );
            let status = finish["result"]["status"].clone();
            told.lock().unwrap().push((tests, artifacts, status));
            if tests + artifacts > 0 {
                return (413, "<html>413 Request Entity Too Large</html>".into());
            }
        }
        usual(path, &jobs)
    }));
    let play: Play = Arc::new(|assignment, dir, a, b, c, d, client| {
        let mut result = play()(assignment, dir, a, b, c, d, client);
        result.tests = vec![runix_tests::TestCase {
            flaky: None,
            tried_again: false,
            suite: "s".into(),
            name: "t".into(),
            outcome: runix_tests::Outcome::Passed,
            duration: Duration::ZERO,
            message: None,
            file: None,
        }];
        result
    });
    let (ended, said) = work_with(&server, &dir, play, |_| most.lock().unwrap().len() == 5);
    ended.unwrap();
    let told = most.lock().unwrap().clone();
    let passed = serde_json::to_value(Status::Passed).unwrap();
    // `large` has an artifact: it fails without it; `tested` has none.
    for (tests, artifacts, failed) in [(1, 1, false), (0, 1, false), (0, 0, true), (1, 0, false)] {
        assert!(
            (told.iter()).any(|t| (t.0, t.1) == (tests, artifacts) && (t.2 != passed) == failed),
            "{tests} {artifacts}: {told:?} {said:?}"
        );
    }
    let lines: String = (server.requests.lock().unwrap().iter())
        .filter(|(_, path, _)| path.contains("/lines"))
        .map(|(_, _, body)| String::from_utf8_lossy(body).into_owned())
        .collect();
    assert!(lines.contains("reports not kept (tests)"), "{lines}");
    assert!(
        lines.contains("artifacts not kept: the names of their 1 file(s)"),
        "{lines}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_job_whose_files_never_pass_fails_and_says_so() {
    let dir = folder("cut");
    let jobs = Mutex::new(vec!["large"]);
    let server = serve(Arc::new(move |path: &str, body: &[u8]| {
        if path == protocol::BLOBS_MISSING {
            return (200, String::from_utf8_lossy(body).into_owned());
        }
        // A proxy in between that lets no file through.
        if path.starts_with("/api/v1/agents/blobs/") {
            return (502, String::new());
        }
        usual(path, &jobs)
    }));
    let (ended, said) = work(&server, &dir, |_| {
        !server.when(&finished("large")).is_empty()
    });
    ended.unwrap();
    let requests = server.requests.lock().unwrap();
    let count = |wanted: &str| requests.iter().filter(|(_, p, _)| p == wanted).count();
    assert_eq!(count(&protocol::blob(&"ab".repeat(32))), 10, "{said:?}");
    let lines: String = requests
        .iter()
        .filter(|(_, p, _)| p.contains("/lines"))
        .map(|(_, _, body)| String::from_utf8_lossy(body).into_owned())
        .collect();
    assert!(
        lines.contains("artifacts not sent, tried 10 times"),
        "{lines}"
    );
    let told = requests.iter().find(|(_, p, _)| *p == finished("large"));
    let told: serde_json::Value = serde_json::from_slice(&told.unwrap().2).unwrap();
    let status = told["result"]["status"].to_string();
    assert!(status.to_lowercase().contains("failed"), "{status}");
    drop(requests);
    let _ = std::fs::remove_dir_all(&dir);
}

/// How an agent sent 1,500 small files and a large one to a server that answers `together`
/// to those that come together: the requests of each kind, and the files they had.
fn many_files(name: &str, together: u16) -> (Vec<usize>, Vec<String>, HashSet<String>) {
    let dir = folder(name);
    let jobs = Mutex::new(vec!["many"]);
    let server = serve(Arc::new(move |path: &str, body: &[u8]| match path {
        protocol::BLOBS_MISSING => (200, String::from_utf8_lossy(body).into_owned()),
        protocol::BLOBS_TOGETHER => (together, String::new()),
        _ if path.starts_with("/api/v1/agents/blobs/") => (201, String::new()),
        _ => usual(path, &jobs),
    }));
    let usual_play = play();
    let play: Play = Arc::new(move |assignment, dir, a, b, c, d, e| {
        std::fs::create_dir_all(dir).unwrap();
        let mut files = Vec::new();
        for n in 0..1501 {
            let content = match n {
                0 => "large".repeat(20_000),
                n => format!("file {n}"),
            };
            std::fs::write(dir.join(n.to_string()), &content).unwrap();
            let sha256 = runix_artifacts::sha256_of_bytes(content.as_bytes());
            files.push((n.to_string(), sha256));
        }
        let mut result = usual_play(assignment, dir, a, b, c, d, e);
        result.artifacts = vec![Artifact {
            name: "dist".into(),
            dir: dir.to_path_buf(),
            files,
        }];
        result
    });
    let (ended, said) = work_with(&server, &dir, play, |_| {
        !server.when(&finished("many")).is_empty()
    });
    ended.unwrap();
    let requests = server.requests.lock().unwrap();
    let mut lots = Vec::new();
    let mut alone = Vec::new();
    let mut all = HashSet::new();
    for (_, path, body) in requests.iter() {
        if path == protocol::BLOBS_TOGETHER {
            // Compressed or not: they are read as they came.
            let lot =
                runix_artifacts::transfer::inflated(body, 1 << 20).unwrap_or_else(|_| body.clone());
            let files = runix_artifacts::transfer::unbundle(&lot).unwrap();
            lots.push(files.len());
            all.extend(files.iter().map(|(sha256, _)| (*sha256).to_owned()));
        } else if let Some(sha256) = path.strip_prefix("/api/v1/agents/blobs/")
            && path != protocol::BLOBS_MISSING
        {
            alone.push(sha256.to_owned());
        }
    }
    let finish = requests.iter().filter(|(_, p, _)| *p == finished("many"));
    let finish: Vec<_> = finish.collect();
    let body = String::from_utf8_lossy(&finish[0].2).into_owned();
    assert!(body.contains("\"1500\""), "{said:?} {body:.300}");
    drop(requests);
    let _ = std::fs::remove_dir_all(&dir);
    (lots, alone, all)
}

#[test]
fn small_files_go_together_and_one_by_one_to_a_server_that_does_not_know() {
    let large = runix_artifacts::sha256_of_bytes("large".repeat(20_000).as_bytes());
    let (lots, alone, all) = many_files("together", 201);
    assert_eq!(lots, [1000, 500]);
    assert_eq!(alone, std::slice::from_ref(&large));
    assert_eq!(all.len(), 1500);

    // A server of before: asked once, then given each.
    let (lots, alone, _) = many_files("alone", 405);
    assert_eq!(lots, [1000]);
    let each: HashSet<&String> = alone.iter().collect();
    assert_eq!((alone.len(), each.len()), (1501, 1501));
    assert!(each.contains(&large));
}

/// A server that forgot its agent, then answers that there are too many requests, or is
/// behind a proxy that has nobody to ask: the agent keeps its jobs and registers later.
#[test]
fn an_agent_forgotten_registers_again_once_the_server_answers() {
    let jobs = Mutex::new(vec!["job"]);
    let registered = Mutex::new(0);
    let server = serve(Arc::new(move |path, _| {
        let mut registered = registered.lock().unwrap();
        match path {
            protocol::REGISTER => {
                *registered += 1;
                match *registered {
                    2 => (429, String::new()),
                    3 => (502, String::new()),
                    _ => usual(path, &jobs),
                }
            }
            // Known once, forgotten, then known again.
            protocol::NEXT if *registered == 1 => (401, String::new()),
            _ => usual(path, &jobs),
        }
    }));
    let folder = folder("forgotten");
    let name = finished("job");
    let (result, said) = work(&server, &folder, |_| !server.when(&name).is_empty());
    assert!(result.is_ok(), "{result:?} {said:?}");
    assert_eq!(server.when(protocol::REGISTER).len(), 4, "{said:?}");
    let _ = std::fs::remove_dir_all(folder);
}

/// How long each request for a job said it accepts to wait.
fn waits(server: &Server) -> Vec<u64> {
    let requests = server.requests.lock().unwrap();
    let asked = requests.iter().filter(|(_, p, _)| p == protocol::NEXT);
    asked
        .map(|(_, _, body)| serde_json::from_slice::<protocol::Ask>(body).unwrap().wait)
        .collect()
}

/// A server of before answers at once that there is no job: it is asked again at the
/// rhythm of the agent, no faster.
#[test]
fn a_server_that_does_not_make_requests_wait_is_not_asked_without_end() {
    let dir = folder("before");
    let jobs = Mutex::new(vec!["ok"]);
    let server = serve(Arc::new(move |path: &str, _: &[u8]| usual(path, &jobs)));
    // From its first request: a Mac takes seconds to say what it has, before that.
    let (ended, said) = work(&server, &dir, |_| {
        let first = server.when(protocol::NEXT).first().copied();
        first.is_some_and(|t| t.elapsed() > Duration::from_secs(3))
    });
    let first = server.when(protocol::NEXT)[0];
    let turns = first.elapsed().as_millis() as usize / 20;
    ended.unwrap();
    assert_eq!(server.when(&finished("ok")).len(), 1, "{said:?}");
    let asked = server.when(protocol::NEXT).len();
    assert!((2..=turns + 5).contains(&asked), "{asked} in {turns} turns");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A proxy that lets no request say nothing for long: the agent waits less, says so, and
/// has its jobs; the server is not taken to be away. One cut alone changes nothing: the
/// server may have started again.
#[test]
fn a_request_a_proxy_cuts_waits_less_the_next_time() {
    let dir = folder("proxy");
    let jobs = Mutex::new(vec!["ok"]);
    let server = serve(Arc::new(move |path: &str, body: &[u8]| {
        if path == protocol::NEXT {
            let asked: protocol::Ask = serde_json::from_slice(body).unwrap();
            if asked.wait > 1 {
                std::thread::sleep(Duration::from_secs(2));
                return (504, String::new());
            }
        }
        usual(path, &jobs)
    }));
    let (ended, said) = work(&server, &dir, |_| !server.when(&finished("ok")).is_empty());
    ended.unwrap();
    let asked = waits(&server);
    let whole = runix_runner::WAIT.as_secs();
    assert_eq!(asked[..3], [whole, whole, 1], "{said:?}");
    assert!(asked[3..].iter().all(|w| *w == 1), "{asked:?}");
    assert!(
        said.iter()
            .any(|l| l.contains("are cut after 2 s") && l.contains("504")),
        "{said:?}"
    );
    assert!(
        !said.iter().any(|l| l.contains("unreachable")),
        "{asked:?} {said:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Batches of lines the server could not take are sent again, with what the job printed
/// since: each line has its number, whatever failed in between.
#[test]
fn lines_sent_again_keep_their_place_before_those_printed_since() {
    const PRINTED: usize = 6_000;
    let dir = folder("lines");
    let jobs = Mutex::new(vec!["chatty"]);
    let task = Task {
        pipeline: 6,
        job: 0,
    };
    let kept: Arc<Mutex<Vec<String>>> = Arc::default();
    let server = {
        let kept = kept.clone();
        let batches = Mutex::new(0);
        serve(Arc::new(move |path: &str, body: &[u8]| {
            let Some(from) = path
                .strip_prefix(&protocol::lines(task))
                .and_then(|rest| rest.split_once("from="))
            else {
                return usual(path, &jobs);
            };
            let mut batches = batches.lock().unwrap();
            *batches += 1;
            if *batches % 2 == 0 {
                return (503, String::new());
            }
            let from: usize = from.1.parse().unwrap();
            let lines: Vec<protocol::Line> = serde_json::from_slice(body).unwrap();
            let mut kept = kept.lock().unwrap();
            assert_eq!(from, kept.len(), "the number of its first line");
            kept.extend(lines.into_iter().map(|l| l.text));
            (204, String::new())
        }))
    };
    let prints: Play = {
        let usual = play();
        Arc::new(move |assignment, dir, keep, lines, cancel, input, client| {
            for n in 0..PRINTED {
                let line = protocol::Line::now(runix_executor::Stream::Stdout, format!("line {n}"));
                lines.lock().unwrap().push(line);
                if n % 100 == 0 {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            usual(assignment, dir, keep, lines, cancel, input, client)
        })
    };
    let (ended, said) = work_with(&server, &dir, prints, |_| {
        !server.when(&finished("chatty")).is_empty()
    });
    ended.unwrap();
    let kept = kept.lock().unwrap();
    assert_eq!(kept.len(), PRINTED, "{said:?}");
    for (n, line) in kept.iter().enumerate() {
        assert_eq!(*line, format!("line {n}"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A job is not started before the server knows that this agent has it: were the network
/// lost right then, the server gives it to another agent, and it would run twice.
#[test]
fn a_job_is_started_once_the_server_knows_this_agent_has_it() {
    let dir = folder("confirmed");
    let jobs = Mutex::new(vec!["gone", "job"]);
    let tries: Arc<Mutex<Vec<String>>> = Arc::default();
    let refused = AtomicBool::new(false);
    let server = {
        let tries = tries.clone();
        serve(Arc::new(move |path: &str, body: &[u8]| {
            if path == protocol::HEARTBEAT {
                let beat: protocol::Heartbeat = serde_json::from_slice(body).unwrap();
                let has = |name: &str| beat.running.iter().any(|t| t.pipeline == name.len() as u64);
                // Given to another agent before this one said that it has it.
                if has("gone") {
                    tries.lock().unwrap().push("gone".into());
                    let lost = serde_json::json!({ "cancel": [], "lost": beat.running });
                    return (200, lost.to_string());
                }
                // Not heard the first time.
                if has("job") && !refused.swap(true, Ordering::Relaxed) {
                    tries.lock().unwrap().push("unheard".into());
                    return (503, String::new());
                }
                if has("job") {
                    tries.lock().unwrap().push("heard".into());
                }
            }
            usual(path, &jobs)
        }))
    };
    let runs: Play = {
        let (usual, tries) = (play(), tries.clone());
        Arc::new(move |assignment, dir, keep, lines, cancel, input, client| {
            let id = &assignment.job.id;
            tries.lock().unwrap().push(format!("{id} runs"));
            usual(assignment, dir, keep, lines, cancel, input, client)
        })
    };
    let (ended, said) = work_with(&server, &dir, runs, |_| {
        !server.when(&finished("job")).is_empty()
    });
    ended.unwrap();
    let tries = tries.lock().unwrap();
    assert_eq!(
        tries[..4],
        ["gone", "unheard", "heard", "job runs"],
        "{said:?}"
    );
    assert!(!tries.contains(&"gone runs".to_owned()), "{tries:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A job that prints faster than its lines are sent: the agent goes on seeing to the rest,
/// and stops it when it is cancelled.
#[test]
fn a_job_that_prints_without_end_is_cancelled_all_the_same() {
    let dir = folder("endless");
    let jobs = Mutex::new(vec!["endless"]);
    let task = Task {
        pipeline: 7,
        job: 0,
    };
    let server = serve(Arc::new(move |path: &str, body: &[u8]| {
        if path == protocol::HEARTBEAT {
            let beat: protocol::Heartbeat = serde_json::from_slice(body).unwrap();
            let printed = beat.running.contains(&task);
            let cancel = if printed { vec![task] } else { Vec::new() };
            return (200, serde_json::json!({ "cancel": cancel }).to_string());
        }
        if path.starts_with(&protocol::lines(task)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        usual(path, &jobs)
    }));
    let endless: Play = {
        let usual = play();
        Arc::new(move |assignment, dir, keep, lines, cancel, input, client| {
            let began = Instant::now();
            // Without end, were it not for the test.
            while !cancel.load(Ordering::Relaxed) && began.elapsed() < Duration::from_secs(40) {
                let line = protocol::Line::now(runix_executor::Stream::Stdout, "y");
                lines.lock().unwrap().extend(vec![line; 200]);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(cancel.load(Ordering::Relaxed), "never cancelled");
            usual(assignment, dir, keep, lines, cancel, input, client)
        })
    };
    let (ended, said) = work_with(&server, &dir, endless, |said| {
        said.iter().any(|l| l.contains("cancelled, stopping it"))
            && !server.when(&finished("endless")).is_empty()
    });
    ended.unwrap();
    assert!(!said.iter().any(|l| l.contains("panicked")), "{said:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
