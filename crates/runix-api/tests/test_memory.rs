//! The memory of the tests on a real server: reports from a real agent, flaky tests
//! found across pipelines of the same commit, filtered by branch and runner; and the
//! coverage of the last pipeline against the one before, its drop and where, and
//! the tests to run first, those possibly useless, the duration of its tests
//! estimated, and the shards they would split into.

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
    // `login` fails in even pipelines, on the same commit: flaky; `legacy` never runs.
    let workflow = format!(
        r#"jobs:
  test:
    runner: {os}
    steps:
      - run: |
          if [ $((RUNIX_RUN % 2)) -eq 0 ]; then login='<testcase classname="app" name="login" time="0.4"><failure message="timeout"/></testcase>'; code=1; else login='<testcase classname="app" name="login" time="0.3"/>'; code=0; fi
          printf '<testsuites><testsuite name="app"><testcase classname="app" name="health" time="0.01"/>%s<testcase classname="app" name="legacy" time="0"><skipped/></testcase></testsuite></testsuites>' "$login" > junit.xml
          if [ "$RUNIX_RUN" -ge 3 ]; then hit=4; else hit=8; fi
          {{ echo SF:src/app.rs; i=1; while [ $i -le 10 ]; do if [ $i -le $hit ]; then echo "DA:$i,1"; else echo "DA:$i,0"; fi; i=$((i+1)); done; echo end_of_record
            echo SF:src/util.rs; for i in 1 2 3 4 5; do echo "DA:$i,1"; done; echo end_of_record; }} > lcov.info
          exit $code
      - tests: junit.xml
      - coverage: lcov.info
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
            projects: Vec::new(),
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
                parameters: Default::default(),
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
    assert_eq!(second.jobs[0].tests.len(), 3);
    // Asked without what the reports hold: the same, and nothing of them.
    let mut whole = second.clone();
    whole.left_ms = None;
    let job = &mut whole.jobs[0];
    assert!(job.coverage.take().is_some());
    job.tests.clear();
    let whole = serde_json::to_value(&whole).unwrap();
    let brief = |path: &str| {
        let answer: serde_json::Value = get_json(&server, path);
        answer
    };
    assert_eq!(brief(&protocol::brief(2)), whole);
    let list = brief(&format!("{}?brief=true", protocol::PIPELINES));
    assert_eq!(list[1]["jobs"][0]["tests"], serde_json::json!([]));
    assert!(list[1]["jobs"][0].get("coverage").is_none());

    let report: runix_tests::Report = get_json(&server, protocol::TESTS);
    assert_eq!(report.runs, 3);
    assert_eq!(report.run, Some(3));
    assert_eq!(report.summary.passed, 2);
    assert_eq!(report.summary.skipped, 1);
    assert_eq!(report.flaky.len(), 1, "{report:?}");
    let flaky = &report.flaky[0];
    assert_eq!(flaky.test, "test › app::login");
    assert_eq!(
        (flaky.passed_in.clone(), flaky.failed_in.clone()),
        (vec![1, 3], vec![2])
    );
    assert_eq!(flaky.commit, commit);
    // How it evolved: flaky on that commit, 1 failure in 3 pipelines, passed since.
    assert_eq!(
        report.flakiness,
        [runix_tests::Flakiness {
            test: "test › app::login".into(),
            commits: vec![commit.clone()],
            runs: 3,
            failures: 1,
            last_failure: 2,
            passed_since: 1,
        }]
    );

    // The coverage of the last pipeline (9 lines of 15), against the one before (13).
    let coverage = report.coverage.clone().expect("the coverage");
    assert_eq!((coverage.run, coverage.covered, coverage.lines), (3, 9, 15));
    let (before, was) = coverage.before.unwrap();
    assert_eq!(before, 2);
    assert!((was - 13.0 / 15.0 * 100.0).abs() < 1e-9, "{was}");
    let dropped = coverage.dropped.expect("a drop");
    assert!((dropped - 4.0 / 15.0 * 100.0).abs() < 1e-9, "{dropped}");
    assert_eq!(coverage.files, [("src/app.rs".to_owned(), 80.0, 40.0)]);
    // Two tests, one taking nearly all the time: no split worth it.
    // `legacy` was skipped in each of the 3 pipelines: possibly useless.
    assert_eq!(
        report.unneeded,
        [runix_tests::Unneeded {
            test: "test › app::legacy".into(),
            why: runix_tests::Why::Skipped { runs: 3, since: 1 },
        }]
    );
    // `login` failed in #2: it comes first; `health` always passed.
    assert_eq!(report.first.len(), 1, "{:?}", report.first);
    let first = &report.first[0];
    assert_eq!(
        (
            first.test.as_str(),
            first.name.as_str(),
            first.failed.as_slice(),
            first.new
        ),
        ("test › app::login", "login", &[2][..], false)
    );
    assert_eq!(first.duration, Duration::from_millis(300));
    // `login` took 0.3 s, 0.4 s, then 0.3 s: its usual duration is 0.3 s.
    let estimate = report.estimate.clone().expect("the estimate");
    assert_eq!(
        (estimate.run, estimate.runs, estimate.tests, estimate.new),
        (3, 3, 2, 0)
    );
    assert_eq!(
        (estimate.total, estimate.low, estimate.high),
        (
            Duration::from_millis(310),
            Duration::from_millis(310),
            Duration::from_millis(410)
        )
    );
    let parallelism = report.parallelism.clone().expect("the parallelism");
    let ms = Duration::from_millis;
    assert_eq!(
        (
            parallelism.run,
            parallelism.tests,
            parallelism.total,
            parallelism.longest
        ),
        (3, 2, ms(310), ms(300))
    );
    assert_eq!(parallelism.options, [(1, ms(310)), (2, ms(300))]);
    assert_eq!(parallelism.shards, 1);
    assert_eq!(
        parallelism.split[0].tests,
        ["test › app::login", "test › app::health"]
    );

    // Filters: another branch, another runner: nothing.
    let other: runix_tests::Report = get_json(&server, &format!("{}?branch=dev", protocol::TESTS));
    assert_eq!(other.runs, 0);
    assert_eq!(other.coverage, None);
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
    assert!(
        html.contains("Flaky over time")
            && html.contains("passed 1 run since")
            && html.contains("flaky on 1 commit · failed in 1 of 3 runs"),
        "{html}"
    );
    assert!(
        html.contains("60.0% of the lines (9 of 15)")
            && html.contains("down 26.7 points since #2")
            && html.contains("src/app.rs")
            && html.contains("80.0% → 40.0%"),
        "{html}"
    );
    assert!(
        html.contains("Possibly useless")
            && html.contains("test › app::legacy")
            && html.contains("skipped in each of its 3 runs since #1"),
        "{html}"
    );
    assert!(
        html.contains("Run first") && html.contains("failed 1×"),
        "{html}"
    );
    assert!(
        html.contains("About 0.3s for 2 tests") && html.contains("0.3s to 0.4s"),
        "{html}"
    );
    assert!(
        html.contains("Parallelism")
            && html.contains("2 tests, 0.3s in all")
            && html.contains("no split worth it")
            && html.contains("1: 0.3s · 2: 0.3s"),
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
