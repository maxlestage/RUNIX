//! A job debugged, with a real server and a real agent: run again alone, its checkout
//! done, a shell in its workspace fed by a person with the `debug` permission, with its
//! secrets (masked in its log), its steps in `$RUNIX_STEPS`, for a limited time; in its
//! container too.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{
    self, DebugRequest, JobState, PipelineView, SetSecret, Source, Submit, Submitted, Task, Typed,
};
use serde_json::{Value, json};

const OWNER: &str = "debug-test-owner-token-0123456789";
const SECRET: &str = "s3cr3t-deploy-value";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-debug-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

struct Lab {
    server: String,
    source: Source,
    stop: Arc<AtomicBool>,
    agent: Option<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
}

impl Lab {
    fn start(name: &str) -> Lab {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let config = runix_api::Config {
            tokens: vec![OWNER.to_owned()],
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
        let work = temp(&format!("{name}-work"));
        let config = runix_runner::Config {
            server: server.clone(),
            token: OWNER.into(),
            name: "machine-a".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let agent =
            std::thread::spawn(move || runix_runner::serve(&config, &profile, &stopping, &|_| {}));
        Lab {
            server,
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            stop,
            agent: Some(agent),
        }
    }

    fn send(&self, method: &str, token: &str, path: &str, body: &Value) -> (u16, String) {
        let url = format!("{}{path}", self.server);
        let auth = format!("Bearer {token}");
        let mut r = match method {
            "GET" => http().get(&url).header("Authorization", &auth).call(),
            "PUT" => http()
                .put(&url)
                .header("Authorization", &auth)
                .send_json(body),
            _ => http()
                .post(&url)
                .header("Authorization", &auth)
                .send_json(body),
        }
        .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    }

    fn token(&self, name: &str, role: &str) -> String {
        let (code, body) = self.send(
            "POST",
            OWNER,
            protocol::TOKENS,
            &json!({ "name": name, "role": role }),
        );
        assert_eq!(code, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn submit(&self, workflow: &str) -> u64 {
        let (code, body) = self.send(
            "POST",
            OWNER,
            protocol::PIPELINES,
            &serde_json::to_value(Submit {
                workflow: workflow
                    .replace("runner: here", &format!("runner: {}", std::env::consts::OS)),
                source: self.source.clone(),
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap(),
        );
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Submitted>(&body).unwrap().pipeline
    }

    fn view(&self, id: u64) -> PipelineView {
        let (code, body) = self.send("GET", OWNER, &protocol::pipeline(id), &Value::Null);
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn log(&self, id: u64) -> String {
        self.send(
            "GET",
            OWNER,
            &protocol::log(Task {
                pipeline: id,
                job: 0,
            }),
            &Value::Null,
        )
        .1
    }

    /// The state of its first job, once it is done.
    fn ended(&self, id: u64) -> Status {
        let started = Instant::now();
        loop {
            if let JobState::Done(status) = &self.view(id).jobs[0].state {
                return status.clone();
            }
            assert!(
                started.elapsed() < Duration::from_secs(120),
                "never ended: {}",
                self.log(id)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Asks for job 0 of `id` to be debugged.
    fn debug(&self, token: &str, id: u64, time: Option<&str>) -> (u16, String) {
        self.send(
            "POST",
            token,
            &protocol::debug(Task {
                pipeline: id,
                job: 0,
            }),
            &serde_json::to_value(DebugRequest {
                time: time.map(str::to_owned),
            })
            .unwrap(),
        )
    }

    fn type_in(&self, token: &str, id: u64, lines: &[&str], end: bool) -> (u16, String) {
        self.send(
            "POST",
            token,
            &protocol::input(Task {
                pipeline: id,
                job: 0,
            }),
            &serde_json::to_value(Typed {
                lines: lines.iter().map(|l| l.to_string()).collect(),
                end,
            })
            .unwrap(),
        )
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(agent) = self.agent.take() {
            let _ = agent.join();
        }
    }
}

fn created(answer: (u16, String)) -> u64 {
    assert_eq!(answer.0, 201, "{}", answer.1);
    serde_json::from_str::<Submitted>(&answer.1)
        .unwrap()
        .pipeline
}

#[test]
fn a_failed_job_is_debugged_in_a_shell_with_its_secrets_by_a_maintainer_only() {
    let lab = Lab::start("shell");
    let (code, body) = lab.send(
        "PUT",
        OWNER,
        &protocol::secret("DEPLOY_TOKEN"),
        &serde_json::to_value(SetSecret {
            repository: lab.source.repository.clone(),
            organisation: None,
            branches: Vec::new(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: false,
            pipelines: Vec::new(),
            from: None,
            value: runix_secrets::Value(SECRET.into()),
        })
        .unwrap(),
    );
    assert!(code < 300, "{body}");
    let failed = lab.submit(
        "jobs:\n  build:\n    runner: here\n    secrets: [DEPLOY_TOKEN]\n    steps:\n      - checkout\n      - run: cat input.txt > out.txt\n      - run: test -f missing.txt\n",
    );
    assert!(matches!(lab.ended(failed), Status::Failed { step: 3, .. }));

    // Only the roles with the `debug` permission.
    let maintainer = lab.token("ops", "maintainer");
    let developer = lab.token("dev", "developer");
    let viewer = lab.token("eyes", "viewer");
    for token in [&developer, &viewer] {
        let (code, body) = lab.debug(token, failed, None);
        assert_eq!(code, 403, "{body}");
        assert!(body.contains("`debug` permission"), "{body}");
    }
    let (code, body) = lab.debug("not-a-token", failed, None);
    assert_eq!(code, 401, "{body}");
    // Its time is limited.
    assert_eq!(lab.debug(&maintainer, failed, Some("3h")).0, 400);
    assert_eq!(lab.debug(&maintainer, failed, Some("0s")).0, 400);
    // A job that is not debugged has no shell.
    let (code, body) = lab.type_in(&maintainer, failed, &["ls"], false);
    assert_eq!(code, 409, "{body}");

    let debugged = created(lab.debug(&maintainer, failed, Some("5m")));
    assert_ne!(debugged, failed);
    let (code, _) = lab.type_in(&developer, debugged, &["ls"], false);
    assert_eq!(code, 403);
    let (code, body) = lab.type_in(
        &maintainer,
        debugged,
        &[
            "ls",
            "sh $RUNIX_STEPS/2.sh && cat out.txt",
            "echo token=$DEPLOY_TOKEN",
            "if then",
            "echo still-open",
            "touch missing.txt",
            "sh $RUNIX_STEPS/3.sh && echo step-3-passes-now",
            "exit 0",
        ],
        false,
    );
    assert_eq!(code, 204, "{body}");
    assert_eq!(lab.ended(debugged), Status::Passed);
    let log = lab.log(debugged);
    for said in [
        "debug: a shell in the workspace of the job for 5m",
        "step 1 (checkout): done",
        "sh $RUNIX_STEPS/2.sh   # cat input.txt > out.txt",
        "sh $RUNIX_STEPS/3.sh   # test -f missing.txt",
        "> sh $RUNIX_STEPS/2.sh && cat out.txt",
        "  out | input.txt",
        "  out | hello",
        "debug: not a whole command (one a line): if then",
        "  out | still-open",
        "  out | step-3-passes-now",
    ] {
        assert!(log.contains(said), "{said}:\n{log}");
    }
    // Its secret was there, and never in its log.
    assert!(log.contains("  out | token="), "{log}");
    assert!(!log.contains(SECRET), "{log}");
    // Its shell is closed.
    let (code, body) = lab.type_in(&maintainer, debugged, &["ls"], false);
    assert_eq!(code, 409, "{body}");
    // Not a result of its branch: its plan says it was debugged.
    let view = lab.view(debugged);
    assert_eq!(view.branch.as_deref(), Some("main"));
    let (_, badge) = lab.send("GET", OWNER, "/badge.svg?branch=main", &Value::Null);
    assert!(badge.contains("build: failing"), "{badge}");
    // The audit trail says who opened it and who typed in it.
    let (_, trail) = lab.send("GET", OWNER, protocol::AUDIT, &Value::Null);
    let trail: Vec<Value> = serde_json::from_str(&trail).unwrap();
    for action in ["job.debug", "job.input"] {
        assert!(
            trail.iter().any(|e| e["action"] == action
                && e["actor"] == "token:ops"
                && e["status"] == 201
                || e["action"] == action && e["actor"] == "token:ops" && e["status"] == 204),
            "{action}: {trail:?}"
        );
    }
}

#[test]
fn a_shell_ends_at_the_end_of_its_input_or_of_its_time() {
    let lab = Lab::start("time");
    let job = lab.submit("jobs:\n  build:\n    runner: here\n    steps:\n      - run: 'false'\n");
    lab.ended(job);

    // Nothing more to read: it ends, with the status of its last command.
    let debugged = created(lab.debug(OWNER, job, None));
    lab.type_in(OWNER, debugged, &["echo before-the-end", "false"], true);
    assert!(matches!(
        lab.ended(debugged),
        Status::Failed { code: Some(1), .. }
    ));
    assert!(lab.log(debugged).contains("  out | before-the-end"));

    // Nobody types: it is stopped when its time is up.
    let started = Instant::now();
    let debugged = created(lab.debug(OWNER, job, Some("2s")));
    assert!(matches!(lab.ended(debugged), Status::TimedOut { .. }));
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(
        lab.log(debugged).contains("debug: the time is up"),
        "{}",
        lab.log(debugged)
    );
}

#[test]
fn a_job_in_a_container_is_debugged_in_its_container() {
    if cfg!(not(target_os = "linux")) {
        eprintln!("skipped: containers run on Linux");
        return;
    }
    let lab = Lab::start("container");
    let job = lab.submit(
        "jobs:\n  build:\n    runner: linux\n    container: alpine:3\n    steps:\n      - checkout\n      - run: grep -q alpine /etc/os-release && cat input.txt\n",
    );
    assert_eq!(lab.ended(job), Status::Passed, "{}", lab.log(job));
    let debugged = created(lab.debug(OWNER, job, None));
    lab.type_in(
        OWNER,
        debugged,
        &[
            "grep ^ID= /etc/os-release",
            "pwd",
            "sh $RUNIX_STEPS/2.sh",
            "exit",
        ],
        false,
    );
    assert_eq!(lab.ended(debugged), Status::Passed, "{}", lab.log(debugged));
    let log = lab.log(debugged);
    for said in ["  out | ID=alpine", "  out | /workspace", "  out | hello"] {
        assert!(log.contains(said), "{said}:\n{log}");
    }
}
