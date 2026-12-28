//! A job that prints a credential: the server keeps it redacted, says so in the log,
//! and raises an alert.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, Alert, PipelineView, Source, Submit, Submitted, Task};

const TOKEN: &str = "leaks-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-leaks-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn get(server: &str, path: &str) -> String {
    ureq::get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn a_credential_printed_by_a_job_is_redacted_and_raised() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            block_leaks: true,
            ..runix_api::Policy::default()
        },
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
    // The key is only whole when the shell prints it.
    let workflow = format!(
        "jobs:\n  debug:\n    runner: {os}\n    steps:\n      - run: echo \"using AKIA$(printf IOSFODNN7EXAMPLE) now\"\n      - run: mkdir -p out && echo app > out/app && printf 'name=app\\nid=AKIA%s\\n' IOSFODNN7EXAMPLE > out/settings.env\n      - artifact: {{ upload: out, name: dist }}\n"
    );
    let submit = |workflow: String| -> u64 {
        ureq::post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow,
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
            .pipeline
    };
    let id = submit(workflow);
    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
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
    let done = |id: u64| -> PipelineView {
        let started = Instant::now();
        loop {
            let v: PipelineView =
                serde_json::from_str(&get(&server, &protocol::pipeline(id))).unwrap();
            if v.outcome.is_some() {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let v = done(id);
    // The artifact is kept, with what was found in it (never the credential).
    let dist = &v.jobs[0].artifacts[0];
    assert_eq!(
        dist.leaks,
        ["settings.env:2 aws-access-key-id AKIA… (20 characters)"]
    );
    let log = get(
        &server,
        &protocol::log(Task {
            pipeline: id,
            job: 0,
        }),
    );
    let key = format!("AKIA{}", "IOSFODNN7EXAMPLE");
    assert!(!log.contains(&key), "{log}");
    assert!(
        log.contains("using [redacted: aws-access-key-id] now"),
        "{log}"
    );
    assert!(
        log.contains("a secret leaked (aws-access-key-id) in the line above: redacted"),
        "{log}"
    );
    let alerts: Vec<Alert> = serde_json::from_str(&get(&server, protocol::ALERTS)).unwrap();
    let alert = alerts
        .iter()
        .find(|a| a.name == "secrets-in-logs")
        .unwrap_or_else(|| panic!("{alerts:?}"));
    assert!(alert.summary.contains(&format!("#{id} debug")), "{alert:?}");
    assert!(
        alerts
            .iter()
            .any(|a| a.name == "secrets-in-artifacts" && a.summary.contains(&format!("#{id} dist"))),
        "{alerts:?}"
    );
    assert!(
        log.contains("a secret leaked in artifact dist: settings.env:2"),
        "{log}"
    );

    // Its release is not published; a clean one is.
    let release = |version: &str, pipeline: u64| -> (u16, String) {
        let r = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent()
            .post(format!("{server}{}", protocol::RELEASES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(protocol::NewRelease {
                version: version.into(),
                pipeline,
                notes: None,
                simulated: false,
            })
            .unwrap();
        assert_eq!(r.status(), 201);
        let mut r = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent()
            .post(format!("{server}{}/publish", protocol::release(version)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_empty()
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    };
    let (code, body) = release("1.0.0", id);
    assert_eq!(code, 409);
    assert!(
        body.contains("holds credentials in its files: dist/settings.env:2 aws-access-key-id"),
        "{body}"
    );
    assert!(!body.contains(&key));
    let clean = submit(format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: mkdir -p out && echo app > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
    ));
    assert!(done(clean).jobs[0].artifacts[0].leaks.is_empty());
    assert_eq!(release("1.1.0", clean).0, 200);

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
