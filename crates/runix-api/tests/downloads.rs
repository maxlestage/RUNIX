//! A job works on what an earlier one built (`artifact: { download: NAME }`): on another
//! machine, through the server, which gives its agent these files and no others.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use runix_executor::{Outcome, Status};
use runix_runner::Client;
use runix_runner::protocol::{self, Assignment, JobState, PipelineView, Source, Submit, Task};
use runix_runner::protocol::{Register, StoredArtifact, Submitted};
use serde_json::{Value, json};

const TOKEN: &str = "downloads-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-down-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Lab {
    server: String,
    source: Source,
    stop: Arc<AtomicBool>,
    agents: Vec<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
}

/// A bad link to `to`: each connection is cut once `most` bytes went one way. Its address,
/// and how many were cut.
fn bad_link(to: &str, most: usize) -> (String, Arc<AtomicUsize>) {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let to = to.trim_start_matches("http://").to_owned();
    let cuts = Arc::new(AtomicUsize::new(0));
    let counted = cuts.clone();
    std::thread::spawn(move || {
        for near in listener.incoming().map_while(Result::ok) {
            let Ok(far) = TcpStream::connect(&to) else {
                continue;
            };
            for (mut from, mut into) in [
                (near.try_clone().unwrap(), far.try_clone().unwrap()),
                (far.try_clone().unwrap(), near.try_clone().unwrap()),
            ] {
                let cuts = counted.clone();
                std::thread::spawn(move || {
                    let mut bytes = [0; 16 * 1024];
                    let mut went = 0;
                    while let Ok(n @ 1..) = from.read(&mut bytes) {
                        went += n;
                        if into.write_all(&bytes[..n]).is_err() {
                            break;
                        }
                        if went > most {
                            cuts.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                    let _ = from.shutdown(Shutdown::Both);
                    let _ = into.shutdown(Shutdown::Both);
                });
            }
        }
    });
    (address, cuts)
}

impl Lab {
    /// A server, and as many agents.
    fn start(name: &str, agents: usize) -> Lab {
        Lab::through(name, agents, str::to_owned)
    }

    /// A server, and as many agents that reach it at the address `by` makes of its own.
    fn through(name: &str, agents: usize, by: impl FnOnce(&str) -> String) -> Lab {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let config = runix_api::Config {
            tokens: vec![TOKEN.to_owned()],
            offline_after: Duration::from_secs(30),
            webhook_secret: None,
            data: temp(&format!("{name}-data")),
            lab: false,
            limits: runix_api::Limits::default(),
            retention: runix_api::Retention {
                every: Duration::from_secs(3600),
                grace: Duration::ZERO,
                ..runix_api::Retention::default()
            },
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
                    runix_api::serve(listener, runix_api::router(config)).await
                })
        });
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
        std::fs::write(repo.join("input.txt"), "hello\n").unwrap();
        git(&["init", "--quiet"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "app"]);
        let stop = Arc::new(AtomicBool::new(false));
        let seen = by(&server);
        let started = (0..agents).map(|n| {
            let work = temp(&format!("{name}-work-{n}"));
            let config = runix_runner::Config {
                server: seen.clone(),
                token: TOKEN.into(),
                name: format!("machine-{n}"),
                capacity: 1,
                poll: Duration::from_millis(50),
                keep: false,
                organisations: Vec::new(),
                projects: Vec::new(),
                work: work.clone(),
            };
            let profile = runix_runner_agent::detect(&work);
            let stop = stop.clone();
            std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
        });
        let agents = started.collect();
        Lab {
            server,
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            stop,
            agents,
        }
    }

    fn send(&self, method: &str, path: &str, body: &Value) -> (u16, String) {
        let url = format!("{}{path}", self.server);
        let http: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let auth = format!("Bearer {TOKEN}");
        let mut answer = match method {
            "GET" => http.get(&url).header("Authorization", &auth).call(),
            _ => http
                .post(&url)
                .header("Authorization", &auth)
                .send_json(body),
        }
        .unwrap();
        let text = answer.body_mut().read_to_string().unwrap();
        (answer.status().as_u16(), text)
    }

    fn submit(&self, workflow: &str) -> u64 {
        let submit = Submit {
            workflow: workflow
                .replace("runner: here", &format!("runner: {}", std::env::consts::OS)),
            source: self.source.clone(),
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        };
        let submit = serde_json::to_value(submit).unwrap();
        let (code, body) = self.send("POST", protocol::PIPELINES, &submit);
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Submitted>(&body).unwrap().pipeline
    }

    fn view(&self, id: u64) -> PipelineView {
        let (code, body) = self.send("GET", &protocol::pipeline(id), &Value::Null);
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn log(&self, pipeline: u64, job: usize) -> String {
        let path = protocol::log(Task { pipeline, job });
        self.send("GET", &path, &Value::Null).1
    }

    fn ended(&self, id: u64) -> PipelineView {
        let started = Instant::now();
        loop {
            let view = self.view(id);
            if view.outcome.is_some() {
                return view;
            }
            assert!(started.elapsed() < Duration::from_secs(120), "{view:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for agent in self.agents.drain(..) {
            let _ = agent.join();
        }
    }
}

/// Large and small files, one twice, a program: 1,503 files.
const BUILD: &str = "mkdir -p out/bin out/many && printf '#!/bin/sh\\necho it runs\\n' > out/bin/app && chmod +x out/bin/app && head -c 3000000 /dev/urandom > out/large && cp out/large out/again && for i in $(seq 1500); do echo $i > out/many/$i; done && (cd out && find . -type f | sort | xargs cksum) > sums";

#[test]
fn a_job_on_another_machine_works_on_the_very_files_an_earlier_one_built() {
    let lab = Lab::start("chain", 2);
    let id = lab.submit(&format!(
        "jobs:\n  build:\n    runner: here\n    steps:\n      - run: {}\n      - artifact: {{ upload: out, name: app }}\n      - artifact: {{ upload: sums, name: sums }}\n  test:\n    runner: here\n    depends_on: [build]\n    steps:\n      - artifact: {{ download: app, to: dist }}\n      - artifact: {{ download: sums, to: . }}\n      - run: dist/bin/app && (cd dist && find . -type f | sort | xargs cksum) | cmp - sums && ls dist/many | wc -l\n",
        serde_json::to_string(BUILD).unwrap()
    ));
    let view = lab.ended(id);
    let log = lab.log(id, 1);
    assert_eq!(view.outcome, Some(Outcome::Passed), "{log}");
    for line in ["it runs", "1500", "1503 files of job build, "] {
        assert!(log.contains(line), "{line}: {log}");
    }
    assert!(
        log.contains("artifacts received from the server: app of build, sums of build (1504 files"),
        "{log}"
    );

    // Run again alone: on what the build of the first pipeline kept.
    let (code, body) = lab.send("POST", &protocol::replay(id), &json!({ "job": "test" }));
    assert_eq!(code, 201, "{body}");
    let again = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let view = lab.ended(again);
    assert_eq!(view.jobs.len(), 1);
    assert_eq!(view.outcome, Some(Outcome::Passed), "{}", lab.log(again, 0));

    // Its shell has them too.
    let task = Task {
        pipeline: id,
        job: 1,
    };
    let (code, body) = lab.send("POST", &protocol::debug(task), &json!({ "time": "2m" }));
    assert_eq!(code, 201, "{body}");
    let shell = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let task = Task {
        pipeline: shell,
        job: 0,
    };
    let started = Instant::now();
    let typed = json!({ "lines": ["cat dist/many/1234 && dist/bin/app"], "end": true });
    while lab.send("POST", &protocol::input(task), &typed).0 != 204 {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    lab.ended(shell);
    let log = lab.log(shell, 0);
    assert!(log.contains("1234") && log.contains("it runs"), "{log}");
}

/// No request lives long enough for a large file: it gets there by pieces, both ways.
#[test]
fn a_file_cut_on_its_way_goes_on_from_there() {
    let mut cuts = Arc::default();
    let lab = Lab::through("cut", 2, |server| {
        let (address, counted) = bad_link(server, 1_200_000);
        cuts = counted;
        address
    });
    // One that nothing makes smaller, one that goes compressed.
    let id = lab.submit(
        "jobs:\n  build:\n    runner: here\n    steps:\n      - run: mkdir out && head -c 5000000 /dev/urandom > out/large && (seq 1 900000; head -c 2000000 /dev/urandom | od -An -tx1) > out/text && (cd out && cksum *) > sums\n      - artifact: { upload: out, name: app }\n      - artifact: { upload: sums, name: sums }\n  test:\n    runner: here\n    depends_on: [build]\n    steps:\n      - artifact: { download: app, to: dist }\n      - artifact: { download: sums, to: . }\n      - run: cd dist && cksum * | cmp - ../sums && echo the same\n",
    );
    let view = lab.ended(id);
    let log = lab.log(id, 0) + &lab.log(id, 1);
    assert_eq!(view.outcome, Some(Outcome::Passed), "{log}");
    assert!(log.contains("the same"), "{log}");
    assert!(cuts.load(Ordering::Relaxed) >= 8, "{cuts:?}");

    // Whoever downloads one may do the same.
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let get = |range: &str| {
        let mut answer = http
            .get(format!(
                "{}/api/v1/pipelines/{id}/jobs/0/artifacts/app/large",
                lab.server
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Range", range)
            .call()
            .unwrap();
        let said = answer.headers().get("content-range").cloned();
        let bytes = answer.body_mut().read_to_vec().unwrap();
        let said = said.map(|v| v.to_str().unwrap().to_owned());
        (answer.status().as_u16(), said.unwrap_or_default(), bytes)
    };
    let (code, _, whole) = get("bytes=0-1,5-6");
    assert_eq!((code, whole.len()), (200, 5_000_000));
    for (range, said, bytes) in [
        (
            "bytes=4999990-",
            "bytes 4999990-4999999/5000000",
            &whole[4_999_990..],
        ),
        ("bytes=10-19", "bytes 10-19/5000000", &whole[10..20]),
        (
            "bytes=-7",
            "bytes 4999993-4999999/5000000",
            &whole[4_999_993..],
        ),
        (
            "bytes=4999999-9999999",
            "bytes 4999999-4999999/5000000",
            &whole[4_999_999..],
        ),
    ] {
        assert_eq!(get(range), (206, said.to_owned(), bytes.to_vec()));
    }
    assert_eq!(
        get("bytes=5000000-"),
        (416, "bytes */5000000".into(), vec![])
    );
}

#[test]
fn a_job_that_kept_nothing_is_named_and_what_is_awaited_does_not_expire() {
    let lab = Lab::start("awaited", 1);
    let none = lab.submit("jobs:\n  build:\n    runner: here\n    allow_failure: true\n    steps:\n      - run: exit 3\n      - artifact: { upload: out, name: app }\n  test:\n    runner: here\n    depends_on: [build]\n    steps:\n      - artifact: { download: app }\n");
    let view = lab.ended(none);
    assert_eq!(view.outcome, Some(Outcome::Failed));
    let log = lab.log(none, 1);
    assert!(
        log.contains("artifact failed: job build kept no artifact `app`: it failed"),
        "{log}"
    );

    // Its time passes while another job is still to read it.
    let id = lab.submit("jobs:\n  build:\n    runner: here\n    steps:\n      - run: echo built > app\n      - artifact: { upload: app, name: app, expire_in: 1s }\n  slow:\n    runner: here\n    depends_on: [build]\n    steps:\n      - run: sleep 4\n  test:\n    runner: here\n    depends_on: [slow]\n    steps:\n      - artifact: { download: app, to: . }\n      - run: cat app\n");
    let started = Instant::now();
    while lab.view(id).jobs[1].state != JobState::Running {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_secs(2));
    let (code, body) = lab.send("POST", protocol::COLLECT, &Value::Null);
    assert_eq!(code, 200, "{body}");
    let view = lab.ended(id);
    assert_eq!(view.outcome, Some(Outcome::Passed), "{}", lab.log(id, 2));
    // Nobody waits for it any more.
    lab.send("POST", protocol::COLLECT, &Value::Null);
    assert!(lab.view(id).jobs[0].artifacts.is_empty());
    let (_, body) = lab.send("POST", &protocol::replay(id), &json!({ "job": "test" }));
    let again = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    assert_eq!(lab.ended(again).outcome, Some(Outcome::Failed));
    let log = lab.log(again, 0);
    assert!(
        log.contains("job build kept no artifact `app`, or it expired"),
        "{log}"
    );
}

/// An agent played by hand, and its secret.
fn agent(lab: &Lab, name: &str) -> (Client, String) {
    let mut client = Client::new(&lab.server);
    let mut profile = runix_runner_agent::detect(&std::env::temp_dir());
    profile.machine.name = name.into();
    let registered = client
        .register(&Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: name.into(),
            capacity: 1,
            organisations: Vec::new(),
            profile,
            secret: None,
        })
        .unwrap();
    (client, registered.secret)
}

fn next(agent: &Client) -> Assignment {
    let started = Instant::now();
    loop {
        if let Some(given) = agent.next().unwrap() {
            return given;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "nothing to do");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The job passed, with one file that holds `text`, as artifact `name`.
fn passed(agent: &Client, given: &Assignment, name: &str, text: &str) -> String {
    let sha256 = runix_artifacts::sha256_of_bytes(text.as_bytes());
    agent
        .upload_bytes(&sha256, text.as_bytes().to_vec())
        .unwrap();
    let artifact: StoredArtifact = serde_json::from_value(json!({
        "name": name,
        "files": [{ "path": "out", "sha256": sha256, "size": text.len() }],
    }))
    .unwrap();
    let result = serde_json::from_value(json!({
        "id": given.job.id,
        "status": Status::Passed,
        "attempts": 1,
        "duration": Duration::ZERO,
        "log": null,
        "artifacts": [],
    }))
    .unwrap();
    agent
        .finish_with(given.task, result, vec![artifact])
        .unwrap();
    sha256
}

#[test]
fn an_agent_is_given_the_files_its_job_downloads_and_no_others() {
    let lab = Lab::start("others", 0);
    let id = lab.submit("jobs:\n  public:\n    runner: here\n    steps:\n      - run: make\n      - artifact: { upload: out, name: public }\n  private:\n    runner: here\n    depends_on: [public]\n    steps:\n      - run: make\n      - artifact: { upload: out, name: private }\n  test:\n    runner: here\n    depends_on: [private]\n    steps:\n      - artifact: { download: public }\n");
    let ((one, first), (two, second)) = (agent(&lab, "one"), agent(&lab, "two"));
    let given = next(&one);
    let public = passed(&one, &given, "public", "for all\n");
    // A job that downloads nothing is given nothing.
    let given = next(&one);
    assert_eq!(given.job.id, "private");
    assert_eq!(one.received(given.task).unwrap(), []);
    let private = passed(&one, &given, "private", "for few\n");

    let given = next(&one);
    assert_eq!((given.job.id.as_str(), given.task.pipeline), ("test", id));
    let listed = one.received(given.task).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].job.as_str(), listed[0].name.as_str()),
        ("public", "public")
    );
    assert_eq!(listed[0].files[0].sha256, public);

    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let get = |secret: &str, sha256: &str| {
        let url = format!("{}{}/{sha256}", lab.server, protocol::received(given.task));
        let mut answer = http
            .get(&url)
            .header("Authorization", format!("Bearer {secret}"))
            .call()
            .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    let together = |secret: &str, all: &[&str]| {
        let url = format!("{}{}/together", lab.server, protocol::received(given.task));
        let mut answer = http
            .post(&url)
            .header("Authorization", format!("Bearer {secret}"))
            .send_json(all)
            .unwrap();
        let bytes = answer.body_mut().read_to_vec().unwrap();
        (answer.status().as_u16(), bytes)
    };
    assert_eq!(get(&first, &public), (200, "for all\n".into()));
    let (code, lot) = together(&first, &[&public]);
    assert_eq!(code, 200);
    assert_eq!(
        runix_artifacts::transfer::unbundle(&lot).unwrap(),
        [(public.as_str(), &b"for all\n"[..])]
    );
    // An artifact of the pipeline this job does not download; what is not there at all.
    assert_eq!(get(&first, &private).0, 404);
    assert_eq!(together(&first, &[&public, &private]).0, 404);
    assert_eq!(get(&first, "../../server.key").0, 404);
    // An agent that does not run this job; one that is none.
    let (code, body) = get(&second, &public);
    assert!((400..500).contains(&code), "{code} {body}");
    assert!(two.received(given.task).is_err());
    let url = format!("{}{}", lab.server, protocol::received(given.task));
    assert_eq!(http.get(&url).call().unwrap().status().as_u16(), 401);
    // Nor once it ended.
    passed(&one, &given, "none", "x");
    let (code, body) = get(&first, &public);
    assert!((400..500).contains(&code), "{code} {body}");
}

/// `outputs:`: what a job gives goes with those after it to their machines; run again
/// alone, one of them has it still; an agent that gives none of it fails its job.
#[test]
fn a_job_on_another_machine_is_given_the_variables_of_an_earlier_one() {
    const CHAIN: &str = "jobs:\n  version:\n    runner: here\n    cache: { inputs: [input.txt] }\n    outputs: [VERSION, NOTE]\n    steps:\n      - checkout\n      - run: |\n          echo \"VERSION=1.2 $(cat input.txt)\" >> \"$RUNIX_ENV\"\n          echo 'NOTE=<b>$HOME</b>' >> \"$RUNIX_ENV\"\n  build:\n    runner: here\n    depends_on: version\n    steps:\n      - run: echo \"built $VERSION\"\n  ship:\n    runner: here\n    depends_on: build\n    steps:\n      - run: echo \"shipped $VERSION $NOTE\"\n";
    let lab = Lab::start("outputs", 2);
    // The second time, its result is reused, on this machine or the other.
    for _ in 0..2 {
        let id = lab.submit(CHAIN);
        let view = lab.ended(id);
        let log = lab.log(id, 2);
        assert_eq!(view.outcome, Some(Outcome::Passed), "{log}");
        assert!(log.contains("shipped 1.2 hello <b>$HOME</b>"), "{log}");
        assert!(log.contains("given: VERSION, from version"), "{log}");
        assert!(lab.log(id, 1).contains("built 1.2 hello"));
        assert_eq!(view.jobs[0].outputs["VERSION"], "1.2 hello");
        assert!(view.jobs[1].outputs.is_empty());
    }
    // What it gave decides whether another runs.
    let id = lab.submit(&CHAIN.replace(
        "    depends_on: build\n",
        "    depends_on: build\n    if: outputs.VERSION == 'other'\n",
    ));
    let view = lab.ended(id);
    assert_eq!(view.outcome, Some(Outcome::Passed));
    let left = Status::Skipped("if outputs.VERSION == 'other'".into());
    assert_eq!(view.jobs[2].state, JobState::Done(left));
    let view = lab.view(2);
    assert!(
        matches!(view.jobs[0].state, JobState::Done(Status::Reused(_))),
        "{:?}",
        view.jobs[0].state
    );
    for (path, body) in [
        (protocol::replay(2), json!({ "job": "ship" })),
        (protocol::replay(2), json!({})),
    ] {
        let (_, body) = lab.send("POST", &path, &body);
        let again = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
        let view = lab.ended(again);
        let log = lab.log(again, view.jobs.len() - 1);
        assert_eq!(view.outcome, Some(Outcome::Passed), "{log}");
        assert!(log.contains("shipped 1.2 hello <b>$HOME</b>"), "{log}");
    }
    drop(lab);

    let lab = Lab::start("outputs-older", 0);
    let id = lab.submit(&CHAIN.replace("    cache: { inputs: [input.txt] }\n", ""));
    let (one, _) = agent(&lab, "one");
    let given = next(&one);
    assert_eq!(given.job.outputs, ["VERSION", "NOTE"]);
    passed(&one, &given, "none", "nothing\n");
    let view = lab.ended(id);
    assert_eq!(view.outcome, Some(Outcome::Failed));
    let log = lab.log(id, 0);
    assert!(log.contains("its agent gave no VERSION, NOTE"), "{log}");
    assert!(matches!(
        view.jobs[1].state,
        JobState::Done(Status::Skipped(_))
    ));
}

/// The parts of a job, on several machines, are told the same durations: those known when
/// the pipeline started, also when one runs again later.
#[test]
fn the_parts_of_a_job_on_several_machines_share_its_tests_out() {
    let lab = Lab::start("shared", 2);
    let hold = temp("shared-hold").join("broken");
    let workflow = |long: &str| {
        format!(
            r#"jobs:
  test:
    runner: here
    parallel: 2
    steps:
      - run: printf 'all::a\nall::b\nall::c\nall::d\n' > all.txt
      - split: {{ names: all.txt, to: mine.txt }}
      - run: |
          {{
            echo '<testsuite name="s">'
            while read -r test; do
              time=1
              if [ "$test" = "{long}" ]; then time=60; fi
              echo "<testcase classname=\"all\" name=\"${{test#all::}}\" time=\"$time\"/>"
            done < mine.txt
            echo '</testsuite>'
          }} > junit.xml
      - tests: junit.xml
      - run: echo "share:" $(cat mine.txt)
      - run: test ! -e {hold} || test "$RUNIX_SHARD" = 1
"#,
            hold = hold.display()
        )
    };
    let shares = |id: u64| {
        [0, 1].map(|job| {
            let log = lab.log(id, job);
            let share = log
                .lines()
                .rfind(|l| l.contains("share: ") && !l.contains('$'));
            let share = share.unwrap_or_else(|| panic!("{log}"));
            share.split_once("share: ").unwrap().1.trim().to_owned()
        })
    };
    let first = lab.submit(&workflow("all::a"));
    assert_eq!(lab.ended(first).outcome, Some(Outcome::Passed));
    assert_eq!(shares(first), ["all::a all::c", "all::b all::d"]);
    assert!(lab.log(first, 0).contains("is not known yet"));

    std::fs::write(&hold, "").unwrap();
    let second = lab.submit(&workflow("all::d"));
    assert_eq!(lab.ended(second).outcome, Some(Outcome::Failed));
    let known = ["all::a", "all::b all::c all::d"];
    assert_eq!(shares(second), known);
    let log = lab.log(second, 1);
    assert!(
        log.contains("split: 3 lines for part 2 of 2, 3.0 s of 1 min 3 s as they usually take"),
        "{log}"
    );
    std::fs::remove_file(&hold).unwrap();

    // Others have run since, that say otherwise.
    for _ in 0..3 {
        let id = lab.submit(&workflow("all::d"));
        assert_eq!(lab.ended(id).outcome, Some(Outcome::Passed));
    }
    let last = lab.submit(&workflow("all::d"));
    assert_eq!(lab.ended(last).outcome, Some(Outcome::Passed));
    assert_eq!(shares(last), ["all::d", "all::a all::b all::c"]);
    let (code, body) = lab.send(
        "POST",
        &format!("{}/jobs/1/retry", protocol::pipeline(second)),
        &Value::Null,
    );
    assert_eq!(code, 200, "{body}");
    let started = Instant::now();
    while lab.view(second).outcome != Some(Outcome::Passed) {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(shares(second), known);
}
