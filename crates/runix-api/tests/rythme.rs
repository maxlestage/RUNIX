//! A project in Rythme, from its repository to the results of its tests: a real server, a
//! real agent, the Rythme its site publishes last. A second run without a network finds the
//! program and the packages kept by the first; its test that fails says why in the log of
//! the job and among its tests.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, PipelineView, Source, Submit, Submitted, Task};

const TOKEN: &str = "rythme-pipeline-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-rythme-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(data: PathBuf) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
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

fn view(server: &str, id: u64) -> PipelineView {
    http()
        .get(format!("{server}{}", protocol::pipeline(id)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

fn wait(server: &str, id: u64) {
    let started = Instant::now();
    while view(server, id).outcome.is_none() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log(server: &str, pipeline: u64) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(Task { pipeline, job: 0 })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The commit of all the files of `dir`.
fn commit(dir: &Path) -> String {
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "one"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn submit(server: &str, repo: &Path, workflow: String) -> u64 {
    write(repo.join(".runix/pipeline.yml"), &workflow);
    let revision = commit(repo);
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision,
            },
            branch: Some("main".into()),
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
    wait(server, id);
    id
}

#[test]
fn a_project_in_rythme_is_tested_then_again_without_a_network() {
    // The cache of the toolchains of this machine, for this test only (the only test of
    // this file, so nothing else reads the variable).
    let home = temp("toolchains");
    unsafe { std::env::set_var("RUNIX_TOOLCHAINS", &home) };

    // A package in a repository of its own, that the project locks at its commit.
    let library = temp("greetings");
    write(
        library.join("rythme.toml"),
        "name = \"greetings\"\nversion = \"1.0.0\"\n",
    );
    write(library.join("src/main.ry"), "print(\"greetings\")\n");
    write(
        library.join("src/words.ry"),
        "fn hello(name) = \"Hello, {name}!\"\n",
    );
    git(&library, &["init", "--quiet"]);
    let locked = commit(&library);
    let address = format!("file://{}", library.display());

    let repo = temp("repo");
    write(
        repo.join("rythme.toml"),
        &format!(
            "name = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ngreetings = {{ git = \"{address}\", commit = \"{locked}\" }}\n"
        ),
    );
    write(
        repo.join("rythme.lock"),
        &format!("[[package]]\nname = \"greetings\"\ngit = \"{address}\"\ncommit = \"{locked}\"\n"),
    );
    write(
        repo.join("src/main.ry"),
        "use greetings/words\n\nprint(words.hello(\"RUNIX\"))\n",
    );
    let tests = |greeting: &str| {
        write(
            repo.join("tests/words_test.ry"),
            &format!(
                "use greetings/words\n\ntest \"greets\" = assert_eq(words.hello(\"Ada\") \"{greeting}, Ada!\")\ntest \"is not empty\" = words.hello(\"\") != \"\"\n"
            ),
        );
    };
    git(&repo, &["init", "--quiet"]);
    let workflow = |version: &str, more: &str| {
        format!(
            r#"pipeline:
  name: app
  jobs:
    tests:
      runner: {}
      toolchains: {{ rythme: "{version}" }}
      cache: rythme
{more}      steps:
        - checkout
        - run: rythme install
        - run: rythme run
        - run: rythme test --format json > tests.json
        - tests: tests.json
"#,
            std::env::consts::OS
        )
    };

    let server = start(temp("data"));
    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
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

    tests("Hello");
    let id = submit(&server, &repo, workflow("latest", ""));
    let (first, said) = (view(&server, id), log(&server, id));
    assert_eq!(
        first.outcome,
        Some(runix_executor::Outcome::Passed),
        "{said}"
    );
    let used = &first.jobs[0].toolchains;
    assert_eq!(used.len(), 1, "{used:?}");
    let version = used[0].version.clone();
    for line in [
        &format!("toolchain rythme latest → {version}: installed from https://"),
        "(downloaded)",
        "Hello, RUNIX!",
        "tests: 2 passed, 0 failed, 0 skipped",
        "cache directories: rythme kept (key ",
    ] {
        assert!(said.contains(line), "{line}\n{said}");
    }

    // One test expects another greeting. The package is nowhere any more, the network of
    // the job is cut (where this machine can: its log says when not), and its whole
    // version is asked of nobody.
    std::fs::remove_dir_all(&library).unwrap();
    tests("Good day");
    let id = submit(
        &server,
        &repo,
        workflow(&version, "      resources: { network: none }\n"),
    );
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let (second, said) = (view(&server, id), log(&server, id));
    assert_eq!(
        second.outcome,
        Some(runix_executor::Outcome::Failed),
        "{said}"
    );
    let why = "assertion failed: the values are different; got: \"Hello, Ada!\", expected: \"Good day, Ada!\" [E015 tests/words_test.ry:3:17]";
    for line in [
        &format!("toolchain rythme {version}: in the cache of the machine"),
        "cache directories: rythme restored (key ",
        "(already there)",
        "Hello, RUNIX!",
        "tests: 1 passed, 1 failed, 0 skipped",
        &format!("failed: tests/words_test.ry::greets ({why})"),
    ] {
        assert!(said.contains(line), "{line}\n{said}");
    }
    let cases: Vec<(String, runix_tests::Outcome, Option<&str>)> = second.jobs[0]
        .tests
        .iter()
        .map(|t| (t.key(), t.outcome, t.message.as_deref()))
        .collect();
    assert_eq!(
        cases,
        [
            (
                "tests/words_test.ry::greets".to_owned(),
                runix_tests::Outcome::Failed,
                Some(why)
            ),
            (
                "tests/words_test.ry::is not empty".to_owned(),
                runix_tests::Outcome::Passed,
                None
            ),
        ]
    );
    for dir in [repo, work, home] {
        let _ = std::fs::remove_dir_all(dir);
    }
}
