//! Secrets through a real server and a real agent: scoped, given by name, masked.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::{Outcome, Status};
use runix_runner::protocol::{
    self, JobState, PipelineView, SecretView, SetSecret, Source, Submit, Task,
};
use runix_secrets::Value;

const TOKEN: &str = "secrets-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-sec-{name}-{}", std::process::id()));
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

fn set(server: &str, name: &str, repository: &str, branches: &[&str], value: &str) -> u16 {
    http()
        .put(format!("{server}{}", protocol::secret(name)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(SetSecret {
            repository: repository.into(),
            organisation: None,
            branches: branches.iter().map(|b| b.to_string()).collect(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: false,
            pipelines: Vec::new(),
            from: None,
            value: Value(value.into()),
        })
        .unwrap()
        .status()
        .as_u16()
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

fn log(server: &str, id: u64, job: usize) -> String {
    http()
        .get(format!(
            "{server}{}",
            protocol::log(Task { pipeline: id, job })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn secrets_are_scoped_given_by_name_and_masked() {
    let data = temp("data");
    let server = start(data.clone());
    let repo = temp("repo");
    let repository = repo.display().to_string();

    // Set, then replaced (rotation); scoped to main; another one for release/* only.
    assert_eq!(
        set(
            &server,
            "DEPLOY_TOKEN",
            &repository,
            &["main"],
            "old-value-1"
        ),
        201
    );
    assert_eq!(
        set(
            &server,
            "DEPLOY_TOKEN",
            &repository,
            &["main"],
            "dt-9f8e7d6c"
        ),
        200
    );
    assert_eq!(
        set(
            &server,
            "RELEASE_KEY",
            &repository,
            &["release/*"],
            "rk-5555"
        ),
        201
    );
    assert_eq!(set(&server, "bad-name", &repository, &[], "x"), 400);
    let mut listed = http()
        .get(format!("{server}{}", protocol::SECRETS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let text = listed.body_mut().read_to_string().unwrap();
    assert!(
        !text.contains("dt-9f8e7d6c") && !text.contains("rk-5555"),
        "{text}"
    );
    let list: Vec<SecretView> = serde_json::from_str(&text).unwrap();
    assert_eq!(list.len(), 2);
    // Without a token: nothing.
    assert_eq!(
        http()
            .get(format!("{server}{}", protocol::SECRETS))
            .call()
            .unwrap()
            .status(),
        401
    );
    // Nothing in clear on disk: the key and the values are not side by side in text.
    for entry in walk(&data) {
        let bytes = std::fs::read(&entry).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("dt-9f8e7d6c"),
            "{entry:?}"
        );
    }

    let os = std::env::consts::OS;
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            r#"pipeline:
  name: deploy
  jobs:
    deploy:
      runner: {os}
      secrets: [DEPLOY_TOKEN]
      steps:
        - run: 'echo "using $DEPLOY_TOKEN" && test "$DEPLOY_TOKEN" = dt-9f8e7d6c && test -z "$RELEASE_KEY"'
        - run: |
            mkdir out
            echo "<testsuite><testcase name='signs in'><failure message='refused: app:$DEPLOY_TOKEN@db'/></testcase></testsuite>" > out/junit.xml
        - tests: out/junit.xml
          artifact: reports
    release:
      runner: {os}
      secrets: [RELEASE_KEY]
      steps:
        - run: echo "$RELEASE_KEY"
"#
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "deploy"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let workflow = std::fs::read_to_string(repo.join(".runix/pipeline.yml")).unwrap();
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repository.clone(),
                revision: commit,
            },
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<protocol::Submitted>()
        .unwrap()
        .pipeline;

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let started = Instant::now();
    while view(&server, id).outcome.is_none() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    let v = view(&server, id);
    // By its report, that says so.
    let failed = Status::Failed {
        step: 3,
        code: None,
    };
    assert_eq!(v.jobs[0].state, JobState::Done(failed));
    let deploy = log(&server, id, 0);
    assert!(deploy.contains("using ***"), "{deploy}");
    assert!(!deploy.contains("dt-9f8e7d6c"));
    // Nor in what its reports say; and the file that holds it is told.
    let said = v.jobs[0].tests[0].message.as_deref();
    assert_eq!(said, Some("refused: app:***@db"));
    assert_eq!(
        v.jobs[0].artifacts[0].leaks,
        ["junit.xml:1 a secret given to the job"]
    );
    // On main, the release secret is out of its scope: the job does not run.
    match &v.jobs[1].state {
        JobState::Done(Status::Unavailable(why)) => {
            assert!(
                why.contains("RELEASE_KEY") && why.contains("branch main"),
                "{why}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(v.outcome, Some(Outcome::Failed));

    // Revocation.
    let removed = http()
        .delete(format!(
            "{server}{}?repository={}",
            protocol::secret("DEPLOY_TOKEN"),
            protocol::encode(&repository)
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(removed.status(), 204);
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

/// A temporary secret: given while its time lasts, refused once it is up, then removed.
#[test]
fn a_temporary_secret_is_given_until_its_time_is_up() {
    let data = temp("brief-data");
    let server = start(data.clone());
    let repo = temp("brief-repo");
    let repository = repo.display().to_string();
    let brief = |expires_in: Option<u64>| {
        http()
            .put(format!("{server}{}", protocol::secret("BRIEF_TOKEN")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.clone(),
                organisation: None,
                branches: Vec::new(),
                jobs: Vec::new(),
                environment: None,
                expires_in,
                approval: false,
                pipelines: Vec::new(),
                from: None,
                value: Value("brief-5f4e3d2c".into()),
            })
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(brief(Some(0)), 400);
    let set_at = Instant::now();
    assert_eq!(brief(Some(8)), 201);
    let listed = || -> Vec<SecretView> {
        http()
            .get(format!("{server}{}", protocol::SECRETS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let at = listed()[0].expires_at.unwrap();
    assert!((now + 7..=now + 9).contains(&at), "{at} {now}");

    std::fs::write(repo.join("README.md"), "app\n").unwrap();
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
    git(&["commit", "--quiet", "-m", "app"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let work = temp("brief-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "brief".into(),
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
    let os = std::env::consts::OS;
    let run = || -> PipelineView {
        let id = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "jobs:\n  use:\n    runner: {os}\n    secrets: [BRIEF_TOKEN]\n    steps:\n      - run: 'test \"$BRIEF_TOKEN\" = brief-5f4e3d2c'\n"
                ),
                source: Source {
                    repository: repository.clone(),
                    revision: commit.clone(),
                },
                branch: Some("main".into()),
                tag: None,
                event: Some("push".into()),
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json::<protocol::Submitted>()
            .unwrap()
            .pipeline;
        let started = Instant::now();
        while view(&server, id).outcome.is_none() {
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        view(&server, id)
    };
    // While its time lasts.
    let v = run();
    assert!(
        set_at.elapsed() < Duration::from_secs(8),
        "too slow to tell"
    );
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{v:?}");
    // Its time up: refused, then removed.
    std::thread::sleep(Duration::from_secs(9).saturating_sub(set_at.elapsed()));
    let v = run();
    match &v.jobs[0].state {
        JobState::Done(Status::Unavailable(why)) => {
            assert!(why.contains("secret BRIEF_TOKEN has expired"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    let started = Instant::now();
    while !listed().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "never removed");
        std::thread::sleep(Duration::from_millis(200));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

/// A secret of an organisation: given to the pipelines of all its repositories, after
/// a secret of the same name of the repository itself.
#[test]
fn a_secret_of_an_organisation_goes_to_all_its_repositories() {
    let data = temp("org-data");
    let server = start(data.clone());
    let os = std::env::consts::OS;
    // Two repositories side by side: the same organisation.
    let repository = |name: &str| -> (String, String) {
        let repo = temp(name);
        std::fs::write(repo.join("README.md"), "app\n").unwrap();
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
        git(&["commit", "--quiet", "-m", "app"]);
        (repo.display().to_string(), git(&["rev-parse", "HEAD"]))
    };
    let (first, first_commit) = repository("org-first");
    let (second, second_commit) = repository("org-second");
    let organisation = runix_auth::organisation_of(&first);
    assert_eq!(organisation, runix_auth::organisation_of(&second));
    let put = |repository: &str, organisation: Option<&str>, value: &str| {
        http()
            .put(format!("{server}{}", protocol::secret("SHARED_TOKEN")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.into(),
                organisation: organisation.map(str::to_owned),
                branches: Vec::new(),
                jobs: Vec::new(),
                environment: None,
                expires_in: None,
                approval: false,
                pipelines: Vec::new(),
                from: None,
                value: Value(value.into()),
            })
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(put("", Some(&organisation), "org-wide-1234"), 201);
    assert_eq!(put(&second, None, "second-own-5678"), 201);

    let work = temp("org-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "org".into(),
            capacity: 2,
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
    let run = |repository: &str, commit: &str, expected: &str| -> PipelineView {
        let id = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "jobs:\n  use:\n    runner: {os}\n    secrets: [SHARED_TOKEN]\n    steps:\n      - run: 'echo \"got $SHARED_TOKEN\" && test \"$SHARED_TOKEN\" = {expected}'\n"
                ),
                source: Source {
                    repository: repository.into(),
                    revision: commit.into(),
                },
                branch: Some("main".into()),
                tag: None,
                event: Some("push".into()),
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json::<protocol::Submitted>()
            .unwrap()
            .pipeline;
        let started = Instant::now();
        while view(&server, id).outcome.is_none() {
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        let v = view(&server, id);
        let said = log(&server, id, 0);
        assert!(said.contains("got ***"), "{said}");
        v
    };
    // The first has none of its own: the organisation's. The second, its own.
    let v = run(&first, &first_commit, "org-wide-1234");
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{v:?}");
    let v = run(&second, &second_commit, "second-own-5678");
    assert_eq!(v.jobs[0].state, JobState::Done(Status::Passed), "{v:?}");
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(work);
}

/// A secret kept for some jobs: another job of the same pipeline that names it does not
/// run, and says why.
#[test]
fn a_secret_kept_for_some_jobs_is_kept_from_the_others() {
    let data = temp("jobs-data");
    let server = start(data.clone());
    let repo = temp("jobs-repo");
    let repository = repo.display().to_string();
    let put = |jobs: &[&str]| {
        http()
            .put(format!("{server}{}", protocol::secret("SIGNING_KEY")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.clone(),
                organisation: None,
                branches: Vec::new(),
                jobs: jobs.iter().map(|j| j.to_string()).collect(),
                environment: None,
                expires_in: None,
                approval: false,
                pipelines: Vec::new(),
                from: None,
                value: Value("sign-9a8b7c6d".into()),
            })
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(put(&["a[b"]), 400);
    assert_eq!(put(&["release-*"]), 201);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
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
    git(&["commit", "--quiet", "-m", "app"]);
    let os = std::env::consts::OS;
    let id = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: format!(
                "jobs:\n  release-linux:\n    runner: {os}\n    secrets: [SIGNING_KEY]\n    steps:\n      - run: 'test \"$SIGNING_KEY\" = sign-9a8b7c6d'\n  test:\n    runner: {os}\n    secrets: [SIGNING_KEY]\n    steps:\n      - run: 'echo \"$SIGNING_KEY\"'\n"
            ),
            source: Source {
                repository: repository.clone(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<protocol::Submitted>()
        .unwrap()
        .pipeline;
    let work = temp("jobs-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "jobs".into(),
            capacity: 2,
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
    let started = Instant::now();
    while view(&server, id).outcome.is_none() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let v = view(&server, id);
    let state = |job: &str| &v.jobs.iter().find(|j| j.id == job).unwrap().state;
    assert_eq!(
        state("release-linux"),
        &JobState::Done(Status::Passed),
        "{v:?}"
    );
    match state("test") {
        JobState::Done(Status::Unavailable(why)) => assert_eq!(
            why,
            "secret SIGNING_KEY is kept from the job test: it is given only to release-*"
        ),
        other => panic!("{other:?}"),
    }
    let listed: Vec<SecretView> = http()
        .get(format!("{server}{}", protocol::SECRETS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(listed[0].jobs, ["release-*"]);
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if entry.path().is_dir() {
            out.extend(walk(&entry.path()));
        } else {
            out.push(entry.path());
        }
    }
    out
}

/// A secret given only after a person's approval: a job that runs on its own does not
/// get it, a manual one gets it once approved; a developer cannot approve in advance.
#[test]
fn a_secret_kept_for_approved_jobs_waits_for_a_person() {
    let data = temp("approval-data");
    let server = start(data.clone());
    let repo = temp("approval-repo");
    let repository = repo.display().to_string();
    let put = http()
        .put(format!("{server}{}", protocol::secret("PUBLISH_TOKEN")))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(SetSecret {
            repository: repository.clone(),
            organisation: None,
            branches: Vec::new(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: true,
            pipelines: Vec::new(),
            from: None,
            value: Value("publish-1a2b3c4d".into()),
        })
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(put, 201);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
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
    git(&["commit", "--quiet", "-m", "app"]);
    let os = std::env::consts::OS;
    let submit = |token: &str, approve: Vec<String>| {
        let mut response = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {token}"))
            .send_json(Submit {
                workflow: format!(
                    "jobs:\n  publish:\n    runner: {os}\n    manual: true\n    secrets: [PUBLISH_TOKEN]\n    steps:\n      - run: 'test \"$PUBLISH_TOKEN\" = publish-1a2b3c4d'\n  check:\n    runner: {os}\n    secrets: [PUBLISH_TOKEN]\n    steps:\n      - run: 'echo \"$PUBLISH_TOKEN\"'\n"
                ),
                source: Source {
                    repository: repository.clone(),
                    revision: git(&["rev-parse", "HEAD"]),
                },
                branch: Some("main".into()),
                tag: None,
                event: Some("push".into()),
                approve,
                parameters: Default::default(),
            })
            .unwrap();
        let code = response.status().as_u16();
        (code, response.body_mut().read_to_string().unwrap())
    };
    // A developer may run pipelines, not approve their jobs in advance.
    let (code, body) = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "name": "dev", "role": "developer" }))
        .map(|mut r| (r.status().as_u16(), r.body_mut().read_to_string().unwrap()))
        .unwrap();
    assert_eq!(code, 201, "{body}");
    let developer = serde_json::from_str::<serde_json::Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (code, body) = submit(&developer, vec!["publish".into()]);
    assert_eq!(code, 403, "{body}");
    assert!(
        body.contains("approving jobs in advance (publish) needs the approve permission"),
        "{body}"
    );
    let (code, body) = submit(&developer, Vec::new());
    assert_eq!(code, 200, "{body}");
    let id = serde_json::from_str::<protocol::Submitted>(&body)
        .unwrap()
        .pipeline;
    let work = temp("approval-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "approval".into(),
            capacity: 2,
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
    let state = |job: &str| {
        view(&server, id)
            .jobs
            .into_iter()
            .find(|j| j.id == job)
            .unwrap()
            .state
    };
    // The job that runs on its own does not get it; the manual one waits.
    let started = Instant::now();
    while !matches!(state("check"), JobState::Done(_)) {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    match state("check") {
        JobState::Done(Status::Unavailable(why)) => assert_eq!(
            why,
            "secret PUBLISH_TOKEN is given only to a manual job a person approved: check was not"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        state("publish"),
        JobState::Done(Status::WaitingApproval),
        "{:?}",
        view(&server, id)
    );
    // Approved by a person: it gets it.
    let index = view(&server, id)
        .jobs
        .iter()
        .position(|j| j.id == "publish")
        .unwrap();
    let approved = http()
        .post(format!(
            "{server}{}/jobs/{index}/approve",
            protocol::pipeline(id)
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_empty()
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(approved, 200);
    let started = Instant::now();
    while !matches!(
        state("publish"),
        JobState::Done(s) if s != Status::WaitingApproval
    ) {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    assert_eq!(
        state("publish"),
        JobState::Done(Status::Passed),
        "{}",
        log(&server, id, index)
    );
    let listed: Vec<SecretView> = http()
        .get(format!("{server}{}", protocol::SECRETS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert!(listed[0].approval);
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

/// A secret kept for some pipelines: another pipeline of the same repository that
/// names it does not get it, and says why.
#[test]
fn a_secret_kept_for_some_pipelines_is_kept_from_the_others() {
    let data = temp("pipelines-data");
    let server = start(data.clone());
    let repo = temp("pipelines-repo");
    let repository = repo.display().to_string();
    let put = |pipelines: &[&str]| {
        http()
            .put(format!("{server}{}", protocol::secret("NIGHTLY_KEY")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.clone(),
                organisation: None,
                branches: Vec::new(),
                jobs: Vec::new(),
                pipelines: pipelines.iter().map(|p| p.to_string()).collect(),
                from: None,
                environment: None,
                expires_in: None,
                approval: false,
                value: Value("nightly-4e5f6a7b".into()),
            })
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(put(&["a[b"]), 400);
    assert_eq!(put(&["nightly"]), 201);
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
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
    git(&["commit", "--quiet", "-m", "app"]);
    let os = std::env::consts::OS;
    let submit = |name: Option<&str>, run: &str| {
        let jobs = format!(
            "  jobs:\n    build:\n      runner: {os}\n      secrets: [NIGHTLY_KEY]\n      steps:\n        - run: '{run}'\n"
        );
        let workflow = match name {
            Some(name) => format!("pipeline:\n  name: {name}\n{jobs}"),
            None => format!("pipeline:\n{jobs}"),
        };
        http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow,
                source: Source {
                    repository: repository.clone(),
                    revision: git(&["rev-parse", "HEAD"]),
                },
                branch: Some("main".into()),
                tag: None,
                event: Some("push".into()),
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json::<protocol::Submitted>()
            .unwrap()
            .pipeline
    };
    let nightly = submit(Some("nightly"), "test \"$NIGHTLY_KEY\" = nightly-4e5f6a7b");
    let main = submit(None, "echo \"$NIGHTLY_KEY\"");
    let work = temp("pipelines-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "pipelines".into(),
            capacity: 2,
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
    let started = Instant::now();
    while view(&server, nightly).outcome.is_none() || view(&server, main).outcome.is_none() {
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    assert_eq!(
        view(&server, nightly).jobs[0].state,
        JobState::Done(Status::Passed),
        "{}",
        log(&server, nightly, 0)
    );
    match &view(&server, main).jobs[0].state {
        JobState::Done(Status::Unavailable(why)) => assert_eq!(
            why,
            "secret NIGHTLY_KEY is kept from the pipeline main: it is given only to nightly"
        ),
        other => panic!("{other:?}"),
    }
    let listed: Vec<SecretView> = http()
        .get(format!("{server}{}", protocol::SECRETS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(listed[0].pipelines, ["nightly"]);
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.0])
            .output();
    }
}

const VAULT_TOKEN: &str = "root-runix-0123456789";

/// The tests of Vault, one at a time: the server finds its Vault in the environment,
/// the same for every test of this file.
static VAULT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A HashiCorp Vault in Docker (dev mode, KV version 2 at `secret/`), and its address.
fn hashicorp_vault() -> Result<(Container, String), String> {
    hashicorp_vault_on(None)
}

/// A Vault, on a network of Docker when one is named.
fn hashicorp_vault_on(network: Option<&str>) -> Result<(Container, String), String> {
    let out = Command::new("docker")
        .args(["run", "--detach", "--rm", "--publish", "127.0.0.1::8200"])
        .args(network.map(|n| format!("--network={n}")))
        .args(["--env", &format!("VAULT_DEV_ROOT_TOKEN_ID={VAULT_TOKEN}")])
        .args(["--env", "SKIP_SETCAP=true", "hashicorp/vault:1.18"])
        .output()
        .map_err(|e| format!("docker: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let container = Container(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    let port = Command::new("docker")
        .args(["port", &container.0, "8200/tcp"])
        .output()
        .map_err(|e| e.to_string())?;
    let port = String::from_utf8_lossy(&port.stdout)
        .lines()
        .next()
        .and_then(|l| l.rsplit(':').next().map(str::to_owned))
        .ok_or("no port")?;
    let address = format!("http://127.0.0.1:{port}");
    let started = Instant::now();
    while http()
        .get(format!("{address}/v1/sys/health"))
        .call()
        .map_or(true, |r| r.status() != 200)
    {
        if started.elapsed() > Duration::from_secs(60) {
            return Err("Vault did not start".into());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok((container, address))
}

/// A secret kept in Vault: read there when it is set, given to the jobs like any
/// other, and read again once changed there.
#[test]
fn a_secret_kept_in_vault_follows_its_value_there() {
    let _one = VAULT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_vault, address) = match hashicorp_vault() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("skipped: no Vault in Docker here ({e})");
            return;
        }
    };
    let write = |password: &str| {
        let code = http()
            .post(format!("{address}/v1/secret/data/app"))
            .header("X-Vault-Token", VAULT_TOKEN)
            .send_json(serde_json::json!({ "data": { "password": password } }))
            .unwrap()
            .status()
            .as_u16();
        assert_eq!(code, 200);
    };
    write("first-7c6b5a49");
    // The Vault of the server, as it is started.
    unsafe {
        std::env::set_var("VAULT_ADDR", &address);
        std::env::set_var("VAULT_TOKEN", VAULT_TOKEN);
    }
    let data = temp("vault-data");
    let server = start(data.clone());
    let repo = temp("vault-repo");
    let repository = repo.display().to_string();
    let put = |from: &str, value: &str| {
        let mut response = http()
            .put(format!("{server}{}", protocol::secret("DB_PASSWORD")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.clone(),
                organisation: None,
                branches: Vec::new(),
                jobs: Vec::new(),
                pipelines: Vec::new(),
                environment: None,
                expires_in: None,
                approval: false,
                from: Some(from.to_owned()),
                value: Value(value.into()),
            })
            .unwrap();
        let code = response.status().as_u16();
        (code, response.body_mut().read_to_string().unwrap())
    };
    let (code, body) = put("vault:secret/data/app#password", "typed");
    assert_eq!(code, 400, "{body}");
    let (code, body) = put("vault:secret/../sys/seal#password", "");
    assert_eq!(code, 400, "{body}");
    let (code, body) = put("vault:secret/data/app#user", "");
    assert_eq!(code, 502, "{body}");
    assert!(body.contains("secret/data/app has no field user"), "{body}");
    let (code, body) = put("vault:secret/data/missing#password", "");
    assert_eq!(code, 502, "{body}");
    assert!(body.contains("answered 404"), "{body}");
    let (code, body) = put("vault:secret/data/app#password", "");
    assert_eq!(code, 201, "{body}");
    let listed = || -> Vec<SecretView> {
        http()
            .get(format!("{server}{}", protocol::SECRETS))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };
    let first = listed();
    assert_eq!(
        first[0].from.as_deref(),
        Some("vault:secret/data/app#password")
    );
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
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
    git(&["commit", "--quiet", "-m", "app"]);
    let os = std::env::consts::OS;
    let work = temp("vault-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "vault".into(),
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
    let run = |expected: &str| {
        let id = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "jobs:\n  migrate:\n    runner: {os}\n    secrets: [DB_PASSWORD]\n    steps:\n      - run: 'test \"$DB_PASSWORD\" = {expected} && echo \"got $DB_PASSWORD\"'\n"
                ),
                source: Source {
                    repository: repository.clone(),
                    revision: git(&["rev-parse", "HEAD"]),
                },
                branch: Some("main".into()),
                tag: None,
                event: Some("push".into()),
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json::<protocol::Submitted>()
            .unwrap()
            .pipeline;
        let started = Instant::now();
        while view(&server, id).outcome.is_none() {
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        let said = log(&server, id, 0);
        assert_eq!(
            view(&server, id).jobs[0].state,
            JobState::Done(Status::Passed),
            "{said}"
        );
        // Masked like any other.
        assert!(
            said.contains("got ***") && !said.contains(expected),
            "{said}"
        );
    };
    run("first-7c6b5a49");
    // Rotated in Vault: the server reads the new value, and the next job gets it. (In
    // a later second than the first was read, for its time to show the change.)
    while std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        <= first[0].updated_at
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    write("second-3d2e1f08");
    let started = Instant::now();
    while listed()[0].updated_at == first[0].updated_at {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the new value was not read"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    run("second-3d2e1f08");
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
}

/// A network of Docker, removed when dropped (after its containers).
struct Network(String);

impl Drop for Network {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["network", "rm", &self.0])
            .output();
    }
}

/// A dynamic secret: Vault issues a user of PostgreSQL for each job that asks for it,
/// a new one each time, which stops existing once the job has ended.
#[test]
fn a_dynamic_secret_is_issued_for_each_job_and_revoked_after_it() {
    let _one = VAULT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let name = format!("runix-dynamic-{}", std::process::id());
    let network = match Command::new("docker")
        .args(["network", "create", &name])
        .output()
    {
        Ok(out) if out.status.success() => Network(name.clone()),
        other => {
            eprintln!("skipped: no network of Docker here ({other:?})");
            return;
        }
    };
    let pg = format!("{name}-pg");
    let out = Command::new("docker")
        .args(["run", "--detach", "--rm", "--name", &pg])
        .arg(format!("--network={}", network.0))
        .args(["--env", "POSTGRES_PASSWORD=pg-6d1e", "postgres:18-alpine"])
        .output()
        .unwrap();
    if !out.status.success() {
        eprintln!(
            "skipped: no PostgreSQL in Docker here ({})",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return;
    }
    let _pg = Container(pg.clone());
    let (_vault, address) = match hashicorp_vault_on(Some(&network.0)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("skipped: no Vault in Docker here ({e})");
            return;
        }
    };
    let vault = |path: &str, body: serde_json::Value| {
        http()
            .post(format!("{address}/v1/{path}"))
            .header("X-Vault-Token", VAULT_TOKEN)
            .send_json(body)
            .map(|r| r.status().as_u16())
            .unwrap_or(0)
    };
    assert_eq!(
        vault(
            "sys/mounts/database",
            serde_json::json!({ "type": "database" })
        ),
        204
    );
    // The database engine, connected to PostgreSQL once it accepts connections.
    let started = Instant::now();
    while !matches!(
        vault(
            "database/config/pg",
            serde_json::json!({
                "plugin_name": "postgresql-database-plugin",
                "connection_url": format!("postgresql://{{{{username}}}}:{{{{password}}}}@{pg}:5432/postgres?sslmode=disable"),
                "allowed_roles": ["ci"],
                "username": "postgres",
                "password": "pg-6d1e",
            }),
        ),
        200 | 204
    ) {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "PostgreSQL did not start"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    assert_eq!(
        vault(
            "database/roles/ci",
            serde_json::json!({
                "db_name": "pg",
                "creation_statements": ["CREATE ROLE \"{{name}}\" WITH LOGIN PASSWORD '{{password}}' VALID UNTIL '{{expiration}}';"],
                "default_ttl": "1h",
                "max_ttl": "2h",
            }),
        ),
        204
    );
    // The users Vault made in PostgreSQL, and whether one can sign in.
    let psql = |args: &[&str], sql: &str| {
        let out = Command::new("docker")
            .args(["exec", &pg, "psql", "-h", "127.0.0.1", "-d", "postgres"])
            .args(args)
            .args(["-tAc", sql])
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        )
    };
    let made = || {
        psql(
            &["-U", "postgres"],
            "select count(*) from pg_roles where rolname like 'v-%'",
        )
        .1
    };
    unsafe {
        std::env::set_var("VAULT_ADDR", &address);
        std::env::set_var("VAULT_TOKEN", VAULT_TOKEN);
    }
    let data = temp("dynamic-data");
    let server = start(data.clone());
    let repo = temp("dynamic-repo");
    let repository = repo.display().to_string();
    let put = |from: &str, value: &str| {
        let mut response = http()
            .put(format!("{server}{}", protocol::secret("DB")))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(SetSecret {
                repository: repository.clone(),
                organisation: None,
                branches: Vec::new(),
                jobs: Vec::new(),
                pipelines: Vec::new(),
                environment: None,
                expires_in: None,
                approval: false,
                from: Some(from.to_owned()),
                value: Value(value.into()),
            })
            .unwrap();
        let code = response.status().as_u16();
        (code, response.body_mut().read_to_string().unwrap())
    };
    let (code, body) = put("vault-dynamic:database/creds/ci", "typed");
    assert_eq!(code, 400, "{body}");
    let (code, body) = put("vault-dynamic:database/../sys/seal", "");
    assert_eq!(code, 400, "{body}");
    let (code, body) = put("vault-dynamic:database/creds/missing", "");
    assert_eq!(code, 502, "{body}");
    let (code, body) = put("vault-dynamic:database/creds/ci#token", "");
    assert_eq!(code, 502, "{body}");
    assert!(
        body.contains("database/creds/ci has no field token"),
        "{body}"
    );
    let (code, body) = put("vault-dynamic:database/creds/ci", "");
    assert_eq!(code, 201, "{body}");
    // Issued once to see that it can be, and taken back at once.
    assert_eq!(made(), "0");
    let listed: Vec<SecretView> = http()
        .get(format!("{server}{}", protocol::SECRETS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(
        listed[0].from.as_deref(),
        Some("vault-dynamic:database/creds/ci")
    );
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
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
    git(&["commit", "--quiet", "-m", "app"]);
    let os = std::env::consts::OS;
    let work = temp("dynamic-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "dynamic".into(),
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
    let meeting = temp("dynamic-meeting");
    std::fs::create_dir_all(&meeting).unwrap();
    let run = || -> String {
        let _ = std::fs::remove_file(meeting.join("given"));
        let _ = std::fs::remove_file(meeting.join("seen"));
        let at = meeting.display();
        let id = http()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "jobs:\n  migrate:\n    runner: {os}\n    secrets: [DB]\n    steps:\n      - run: 'printf \"%s %s\" \"$DB_USERNAME\" \"$DB_PASSWORD\" > {at}/given.part && mv {at}/given.part {at}/given && echo \"signed in as $DB_USERNAME\" && for i in $(seq 600); do test -f {at}/seen && exit 0; sleep 0.1; done; exit 1'\n"
                ),
                source: Source {
                    repository: repository.clone(),
                    revision: git(&["rev-parse", "HEAD"]),
                },
                branch: Some("main".into()),
                tag: None,
                event: Some("push".into()),
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap()
            .body_mut()
            .read_json::<protocol::Submitted>()
            .unwrap()
            .pipeline;
        // While the job runs, its user exists and signs in.
        let started = Instant::now();
        let given = loop {
            if let Ok(given) = std::fs::read_to_string(meeting.join("given")) {
                break given;
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "no user given: {}",
                log(&server, id, 0)
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        let (user, password) = given.split_once(' ').unwrap();
        assert!(user.starts_with("v-") && !password.is_empty(), "{given}");
        let signed = Command::new("docker")
            .args(["exec", "--env", &format!("PGPASSWORD={password}"), &pg])
            // By its name on the network: with its password, not trusted as local.
            .args(["psql", "-h", &pg, "-d", "postgres", "-U", user])
            .args(["-tAc", "select current_user"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&signed.stdout).trim(),
            user,
            "{user} cannot sign in: {signed:?}"
        );
        std::fs::write(meeting.join("seen"), "").unwrap();
        while view(&server, id).outcome.is_none() {
            assert!(started.elapsed() < Duration::from_secs(90), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        let said = log(&server, id, 0);
        assert_eq!(
            view(&server, id).jobs[0].state,
            JobState::Done(Status::Passed),
            "{said}"
        );
        // Masked like any other.
        assert!(
            said.contains("signed in as ***") && !said.contains(user),
            "{said}"
        );
        // Once it ended, its lease is revoked: the user is no more.
        let ended = Instant::now();
        while made() != "0" {
            assert!(
                ended.elapsed() < Duration::from_secs(30),
                "{user} was not dropped"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
        user.to_owned()
    };
    let first = run();
    let second = run();
    assert_ne!(first, second, "each job its own user");
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(data);
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(work);
    let _ = std::fs::remove_dir_all(meeting);
}
