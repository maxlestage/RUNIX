//! `trigger: pipeline:`: the end of a pipeline of another repository starts one of a
//! branch that waits for it, on a real server, with real repositories.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use runix_executor::{JobResult, Status};
use runix_runner::Client;
use runix_runner::protocol::{self, AuditEntry, PipelineView, Register, ScheduleView};
use runix_runner_agent::{Capability, Machine, Profile};
use sha2::Sha256;

const TOKEN: &str = "chains-owner-token-0123456789";
const SECRET: &str = "a-secret-shared-with-the-forge";

fn config(name: &str) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(SECRET.to_owned()),
        data: std::env::temp_dir().join(format!("runix-chains-{}-{name}-data", std::process::id())),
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
    }
}

/// A server, in memory or on the database at `url`; it stops when the sender is dropped.
fn start(name: &'static str, url: Option<&str>) -> (String, std::sync::mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let url = url.map(str::to_owned);
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = runtime.block_on(async {
            match url {
                None => runix_api::router(config(name)),
                Some(url) => {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config(name), db).await.unwrap()
                }
            }
        });
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        });
        let _ = stopped.recv();
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    (address, stop)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get<T: serde::de::DeserializeOwned>(server: &str, path: &str, token: &str) -> T {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200, "{path}");
    r.body_mut().read_json().unwrap()
}

/// A push of `after` to `main`, signed as GitHub signs it; the status and the answer.
fn push(server: &str, repo: &Path, after: &str) -> (u16, serde_json::Value) {
    let body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "before": "0000000000000000000000000000000000000000",
        "after": after,
        "deleted": false,
        "repository": { "clone_url": repo.display().to_string(), "full_name": "x/x" },
        "commits": [{ "id": after, "added": [], "modified": [".runix/pipeline.yml"], "removed": [] }],
    }))
    .unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(&body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut r = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", "push")
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .unwrap();
    let code = r.status().as_u16();
    let text = r.body_mut().read_to_string().unwrap_or_default();
    (
        code,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn agent(server: &str) -> Client {
    let mut client = Client::new(server);
    client
        .register(&Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 9,
            organisations: Vec::new(),
            profile: Profile {
                tags: Vec::new(),
                most: Default::default(),
                machine: Machine {
                    gpus: 0,
                    name: "builder".into(),
                    platform: "linux".into(),
                    execution: "real".into(),
                    architecture: "x86_64".into(),
                    os_version: String::new(),
                    cpus: 8,
                    memory: 8 << 30,
                    disk_free: 50 << 30,
                },
                capabilities: vec![Capability {
                    name: "docker".into(),
                    available: false,
                    detail: "test".into(),
                }],
                simulators: Vec::new(),
                pools: runix_runner_agent::pools("linux", |_| false),
            },
            secret: None,
        })
        .unwrap();
    client
}

/// A repository `owner/name` in a folder of the test, whose pipeline is `workflow`.
struct Repo(PathBuf);

impl Repo {
    fn new(of: &Path, name: &str, workflow: &str) -> Repo {
        let dir = of.join(name);
        std::fs::create_dir_all(dir.join(".runix")).unwrap();
        git(&dir, &["init", "--quiet", "--initial-branch=main"]);
        let repo = Repo(dir);
        repo.commit(workflow);
        repo
    }

    fn commit(&self, workflow: &str) -> String {
        std::fs::write(self.0.join(".runix/pipeline.yml"), workflow).unwrap();
        git(&self.0, &["add", "."]);
        git(
            &self.0,
            &["commit", "--quiet", "--allow-empty", "-m", "change"],
        );
        self.head()
    }

    fn head(&self) -> String {
        git(&self.0, &["rev-parse", "HEAD"])
    }

    /// Its head, told to the server; its pipeline if it starts one.
    fn push(&self, server: &str) -> Option<u64> {
        let (code, answer) = push(server, &self.0, &self.head());
        assert!(code == 200 || code == 201, "{code} {answer}");
        answer["pipeline"].as_u64()
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-chains-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// A pipeline `name` started by `trigger`.
fn workflow(name: &str, trigger: &str) -> String {
    format!(
        "pipeline:\n  name: {name}\n  trigger: {{ {trigger} }}\n  jobs:\n    build:\n      runner: linux\n      steps: [{{ run: 'true' }}]\n    chained:\n      runner: linux\n      if: event == \"pipeline\"\n      steps: [{{ run: 'true' }}]\n"
    )
}

/// Does all there is to do, `status` for each job; the pipelines it worked for.
fn work(agent: &Client, status: Status) -> Vec<u64> {
    let mut of = Vec::new();
    while let Some(given) = agent.next().unwrap() {
        if given.job.env.contains_key("RUNIX_UPSTREAM_PIPELINE") {
            assert_eq!(given.job.env["RUNIX_UPSTREAM_BRANCH"].to_string(), "main");
        }
        of.push(given.task.pipeline);
        let result = JobResult {
            id: given.job.id.clone(),
            status: status.clone(),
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
        };
        agent.finish(given.task, result).unwrap();
    }
    of
}

fn pipelines(server: &str) -> Vec<PipelineView> {
    get(server, protocol::PIPELINES, TOKEN)
}

/// The pipelines, once there are that many.
fn once_there_are(server: &str, count: usize) -> Vec<PipelineView> {
    let started = Instant::now();
    loop {
        let all = pipelines(server);
        if all.len() >= count {
            assert_eq!(all.len(), count, "{all:?}");
            return all;
        }
        assert!(started.elapsed() < Duration::from_secs(40), "{all:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A page of the server, signed in.
fn page(server: &str, path: &str) -> String {
    let browser: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let signed = browser
        .post(format!("{server}/login"))
        .send_form([("token", TOKEN)])
        .unwrap();
    let cookie = signed.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    browser
        .get(format!("{server}{path}"))
        .header("Cookie", cookie)
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

/// Long enough for the server to have looked twice.
fn a_while() {
    std::thread::sleep(Duration::from_secs(11));
}

#[test]
fn the_end_of_a_pipeline_starts_the_ones_that_wait_for_it() {
    let (server, _stop) = start("ends", None);
    let agent = agent(&server);
    let base = folder("ends");
    let lib = Repo::new(&base, "acme/lib", &workflow("lib", "push: true"));
    let after = |more: &str| {
        let address = lib.0.display();
        format!("pipeline: {{ repository: \"{address}\"{more} }}")
    };
    let app = Repo::new(
        &base,
        "acme/app",
        &workflow("app", &after(", name: lib, branches: [main]")),
    );
    let alarm = Repo::new(
        &base,
        "acme/alarm",
        &workflow("alarm", &after(", when: failed")),
    );
    // What another owner does is not told to this one: the owner of a folder is the first
    // one of its address (`tmp` on Linux; `var` on a Mac, whose temporary folder is there).
    let owner = |dir: &Path| dir.iter().nth(1).map(|name| name.to_owned());
    let elsewhere = ["/var/tmp", "/tmp"]
        .map(Path::new)
        .into_iter()
        .find(|dir| owner(dir) != owner(&base))
        .unwrap()
        .join(base.file_name().unwrap());
    let _ = std::fs::remove_dir_all(&elsewhere);
    let spy = Repo::new(
        &elsewhere,
        "other/spy",
        &workflow("spy", &after(", when: ended")),
    );
    let not_it = Repo::new(
        &base,
        "acme/docs",
        &workflow("docs", &after(", name: nightly")),
    );

    // It ended before anybody waited for it.
    let before = lib.push(&server).unwrap();
    assert_eq!(work(&agent, Status::Passed), [before]);
    std::thread::sleep(Duration::from_millis(1100));
    for repo in [&app, &alarm, &spy, &not_it] {
        assert_eq!(repo.push(&server), None);
    }
    let waiting: Vec<ScheduleView> = get(&server, protocol::SCHEDULES, TOKEN);
    assert_eq!(waiting.len(), 4);
    let of_app = waiting
        .iter()
        .find(|w| w.repository.ends_with("acme/app"))
        .unwrap();
    assert_eq!(of_app.after[0].name.as_deref(), Some("lib"));
    a_while();
    assert_eq!(pipelines(&server).len(), 1);

    // It passes: the one that waits for that runs, at its own head, once.
    let head = app.commit(&workflow("app", &after(", name: lib")));
    let first = lib.push(&server);
    // The same commit is the same pipeline: another one.
    lib.commit(&workflow("lib", "push: true"));
    let up = first
        .filter(|id| *id != before)
        .or_else(|| lib.push(&server))
        .unwrap();
    assert_eq!(work(&agent, Status::Passed).last(), Some(&up));
    let already = pipelines(&server)
        .iter()
        .filter(|p| p.name == "lib")
        .count();
    let all = once_there_are(&server, already + already - 1);
    let started = all
        .iter()
        .find(|p| p.after == Some(up))
        .expect("the pipeline of app");
    assert_eq!(
        (started.name.as_str(), &started.source.revision),
        ("app", &head)
    );
    // Its event is `pipeline`, and its steps know what ended.
    assert!(
        !matches!(started.jobs[1].state, protocol::JobState::Done(_)),
        "{started:?}"
    );
    a_while();
    let count = pipelines(&server).len();
    assert_eq!(count, all.len());
    let page = page(&server, &format!("/pipelines/{}", started.id));
    assert!(
        page.contains(&format!("after <a href=\"/pipelines/{up}\">#{up}</a>")),
        "{page}"
    );
    work(&agent, Status::Passed);
    let trail: Vec<AuditEntry> = get(
        &server,
        &format!("{}?actor=pipeline", protocol::AUDIT),
        TOKEN,
    );
    let object = format!("pipeline {}", started.id);
    assert!(
        trail.iter().any(|e| e.object.as_deref() == Some(&object)),
        "{trail:?}"
    );

    // It fails: the one that waits for that.
    lib.commit(&workflow("lib", "push: true"));
    let failed = lib.push(&server).unwrap();
    work(
        &agent,
        Status::Failed {
            step: 0,
            code: Some(1),
        },
    );
    let all = once_there_are(&server, count + 2);
    let started = all.iter().find(|p| p.after == Some(failed)).unwrap();
    assert_eq!(started.name, "alarm");
    let _ = std::fs::remove_dir_all(&elsewhere);
    let _ = std::fs::remove_dir_all(&base);
}

/// `a` starts `b`, which starts `a`: once round, and no more.
#[test]
fn pipelines_that_start_each_other_stop() {
    let (server, _stop) = start("circle", None);
    let agent = agent(&server);
    let base = folder("circle");
    let after = |name: &str| {
        let address = base.join("acme").join(name).display().to_string();
        format!("push: true, pipeline: {{ repository: \"{address}\" }}")
    };
    let a = Repo::new(&base, "acme/a", &workflow("a", &after("b")));
    let b = Repo::new(&base, "acme/b", &workflow("b", &after("a")));
    b.push(&server).unwrap();
    a.push(&server).unwrap();
    work(&agent, Status::Passed);
    // Each starts the other; what they started would start themselves again.
    for _ in 0..4 {
        a_while();
        work(&agent, Status::Passed);
    }
    let all = pipelines(&server);
    assert_eq!(all.len(), 4, "{all:?}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn what_ended_is_not_lost_nor_told_twice_by_a_server_that_starts_again() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let base = folder("again");
    let lib = Repo::new(&base, "acme/lib", &workflow("lib", "push: true"));
    let address = lib.0.display();
    let app = Repo::new(
        &base,
        "acme/app",
        &workflow("app", &format!("pipeline: {{ repository: \"{address}\" }}")),
    );
    let (server, stop) = start("again", Some(&postgres.url));
    app.push(&server);
    let up = lib.push(&server).unwrap();
    assert_eq!(work(&agent(&server), Status::Passed), [up]);
    // Before it looked, most often; it is started once in any case.
    drop(stop);
    std::thread::sleep(Duration::from_millis(1500));
    for _ in 0..2 {
        let (server, stop) = start("again", Some(&postgres.url));
        let all = once_there_are(&server, 2);
        assert_eq!((all[1].name.as_str(), all[1].after), ("app", Some(up)));
        a_while();
        assert_eq!(pipelines(&server).len(), 2);
        drop(stop);
        std::thread::sleep(Duration::from_millis(1500));
    }
    let _ = std::fs::remove_dir_all(&base);
}
