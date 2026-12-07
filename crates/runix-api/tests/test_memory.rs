//! The memory of the tests on a real server: reports from a real agent, flaky tests
//! found across pipelines of the same commit, filtered by branch and runner.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "test-memory-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-tmem-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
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
        .max_redirects(0)
        .build()
        .into()
}

fn get_json<T: serde::de::DeserializeOwned>(server: &str, path: &str) -> T {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

#[test]
fn flaky_tests_are_found_across_pipelines_of_the_same_commit() {
    let server = start();
    let repo = temp("repo");
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    // `login` fails in even pipelines, on the same commit: flaky.
    let workflow = format!(
        r#"jobs:
  test:
    runner: {os}
    steps:
      - run: |
          if [ $((RUNIX_RUN % 2)) -eq 0 ]; then login='<testcase classname="app" name="login" time="0.4"><failure message="timeout"/></testcase>'; code=1; else login='<testcase classname="app" name="login" time="0.3"/>'; code=0; fi
          printf '<testsuites><testsuite name="app"><testcase classname="app" name="health" time="0.01"/>%s</testsuite></testsuites>' "$login" > junit.xml
          exit $code
      - tests: junit.xml
"#
    );
    std::fs::write(repo.join(".runix/pipeline.yml"), &workflow).unwrap();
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
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "tests"]);
    let commit = git(&["rev-parse", "HEAD"]);

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "tester".into(),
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
    for _ in 0..3 {
        let id = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: workflow.clone(),
                source: Source {
                    repository: repo.display().to_string(),
                    revision: commit.clone(),
                },
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
            })
            .unwrap()
            .body_mut()
            .read_json::<Submitted>()
            .unwrap()
            .pipeline;
        let started = Instant::now();
        while get_json::<PipelineView>(&server, &protocol::pipeline(id))
            .outcome
            .is_none()
        {
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    // The failed pipeline kept the tests of its report.
    let second: PipelineView = get_json(&server, &protocol::pipeline(2));
    assert_eq!(second.jobs[0].tests.len(), 2);

    let report: runix_tests::Report = get_json(&server, protocol::TESTS);
    assert_eq!(report.runs, 3);
    assert_eq!(report.run, Some(3));
    assert_eq!(report.summary.passed, 2);
    assert_eq!(report.flaky.len(), 1, "{report:?}");
    let flaky = &report.flaky[0];
    assert_eq!(flaky.test, "test › app::login");
    assert_eq!(
        (flaky.passed_in.clone(), flaky.failed_in.clone()),
        (vec![1, 3], vec![2])
    );
    assert_eq!(flaky.commit, commit);

    // Filters: another branch, another runner: nothing.
    let other: runix_tests::Report = get_json(&server, &format!("{}?branch=dev", protocol::TESTS));
    assert_eq!(other.runs, 0);
    let other: runix_tests::Report =
        get_json(&server, &format!("{}?runner=someone", protocol::TESTS));
    assert_eq!(other.runs, 0);
    let mine: runix_tests::Report = get_json(
        &server,
        &format!("{}?runner=tester&platform={os}&runs=2", protocol::TESTS),
    );
    assert_eq!(mine.runs, 2);
    // Without a token: nothing.
    assert_eq!(
        http()
            .get(format!("{server}{}", protocol::TESTS))
            .call()
            .unwrap()
            .status(),
        401
    );

    // The web interface shows them.
    let login = http()
        .post(format!("{server}/login"))
        .send_form([("token", TOKEN)])
        .unwrap();
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let mut page = http()
        .get(format!("{server}/tests"))
        .header("Cookie", &cookie)
        .call()
        .unwrap();
    let html = page.body_mut().read_to_string().unwrap();
    assert!(
        html.contains("test › app::login") && html.contains("flaky"),
        "{html}"
    );
    let mut job = http()
        .get(format!("{server}/pipelines/2/jobs/0"))
        .header("Cookie", &cookie)
        .call()
        .unwrap();
    let html = job.body_mut().read_to_string().unwrap();
    assert!(
        html.contains("1 failed") && html.contains("timeout"),
        "{html}"
    );
}
