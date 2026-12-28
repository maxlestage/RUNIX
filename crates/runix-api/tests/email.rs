//! Notifications by email, to a real SMTP server (Mailpit, in Docker), read back from
//! its API: a job that is stuck, then a pipeline that fails.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, Source, Submit, Submitted};
use serde_json::Value;

const TOKEN: &str = "email-test-token-0123456789";
const MAILPIT: &str = "axllent/mailpit:v1.34.1";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-email-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Mailpit {
    container: String,
    smtp: String,
    api: String,
}

impl Mailpit {
    fn start() -> Result<Mailpit, String> {
        let out = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--rm",
                "--publish",
                "127.0.0.1::1025",
                "--publish",
                "127.0.0.1::8025",
                MAILPIT,
            ])
            .output()
            .map_err(|e| format!("docker: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        let container = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let port = |inner: &str| -> Result<String, String> {
            let out = Command::new("docker")
                .args(["port", &container, inner])
                .output()
                .map_err(|e| e.to_string())?;
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .and_then(|l| l.rsplit(':').next().map(str::to_owned))
                .ok_or_else(|| "no port".to_owned())
        };
        let m = Mailpit {
            smtp: format!("smtp://127.0.0.1:{}", port("1025/tcp")?),
            api: format!("http://127.0.0.1:{}", port("8025/tcp")?),
            container,
        };
        let started = Instant::now();
        while ureq::get(format!("{}/api/v1/messages", m.api))
            .call()
            .is_err()
        {
            if started.elapsed() > Duration::from_secs(60) {
                return Err("Mailpit did not start".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(m)
    }

    /// The messages it received, the oldest first: subject, recipients, text.
    fn messages(&self) -> Vec<(String, Vec<String>, String)> {
        let list: Value = ureq::get(format!("{}/api/v1/messages", self.api))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        let mut out: Vec<(String, Vec<String>, String)> = list["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                let full: Value = ureq::get(format!(
                    "{}/api/v1/message/{}",
                    self.api,
                    m["ID"].as_str().unwrap()
                ))
                .call()
                .unwrap()
                .body_mut()
                .read_json()
                .unwrap();
                (
                    m["Subject"].as_str().unwrap().to_owned(),
                    m["To"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t["Address"].as_str().unwrap().to_owned())
                        .collect(),
                    full["Text"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        out.reverse();
        out
    }
}

impl Drop for Mailpit {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.container])
            .output();
    }
}

#[test]
fn a_stuck_job_and_a_failure_arrive_by_email() {
    let mailpit = match Mailpit::start() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("skipped: no SMTP server in Docker here ({e})");
            return;
        }
    };
    let settings = runix_notifications::settings(&format!(
        "stuck_after: 1s\nchannels:\n  - kind: email\n    url: {}\n    from: RUNIX <ci@example.org>\n    to: [team@example.org, lead@example.org]\n    events: [failed, stuck]\n",
        mailpit.smtp
    ))
    .unwrap();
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
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge {
            token: None,
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
        },
        notify: settings,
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
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let submit = |jobs: String| -> u64 {
        ureq::post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!("pipeline:\n  name: app\n  jobs:\n{jobs}"),
                source: source.clone(),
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
            .pipeline
    };
    let wait = |count: usize| {
        let started = Instant::now();
        loop {
            let m = mailpit.messages();
            if m.len() >= count {
                return m;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{m:?}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };

    // No machine at all: after a second, the job is stuck, said by email, once.
    let stuck =
        submit("    port:\n      runner: linux\n      steps:\n        - run: make\n".into());
    let mail = wait(1);
    assert_eq!(mail[0].0, format!("[RUNIX] app #{stuck}: port is stuck"));
    assert_eq!(mail[0].1, ["team@example.org", "lead@example.org"]);
    assert!(
        mail[0].2.contains("no online machine can run it"),
        "{}",
        mail[0].2
    );
    assert!(
        mail[0]
            .2
            .contains(&format!("https://ci.example.org/pipelines/{stuck}"))
    );

    // A machine comes, the job runs; another pipeline fails: by email.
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
    let os = std::env::consts::OS;
    let failed = submit(format!(
        "    test:\n      runner: {os}\n      steps:\n        - run: exit 4\n"
    ));
    // The first pipeline runs now too (and fails, without a Makefile): its mail may come
    // first, so the one of the second is waited for itself.
    let started = Instant::now();
    loop {
        let mail = mailpit.messages();
        if mail.iter().any(|m| {
            m.0 == format!("[RUNIX] app #{failed} failed")
                && m.2.contains("test: failed at step 1 (exit code 4)")
        }) {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{mail:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        mailpit
            .messages()
            .iter()
            .filter(|m| m.0.contains("is stuck"))
            .count(),
        1,
        "once"
    );
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
