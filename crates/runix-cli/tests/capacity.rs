//! What the jobs running on a machine ask for is held, with the real server and a real
//! agent: a second job that asks for the same CPUs waits for the first to end, though the
//! agent may run four at once, while a job that asks for nothing runs beside it; a server
//! killed and started again still knows it. And a machine whose owner works on it gets
//! its jobs last.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{self, AgentView, JobState, JobView, PipelineView};

const TOKEN: &str = "cli-capacity-token-0123456789";

/// Stopped when the test ends, whatever its end.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runix(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .env("NO_COLOR", "1")
        .env("HOME", home)
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null());
    command
}

fn done(command: &mut Command) -> String {
    let out = command.output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    said
}

/// A home, and a project in git with the workflow made for the folder they are in.
fn project(name: &str, workflow: impl Fn(&Path) -> String) -> (Folder, PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("runix-capacity-{name}-{}", std::process::id()));
    let dir = Folder(dir);
    let _ = std::fs::remove_dir_all(&dir.0);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(app.join(".runix/pipeline.yml"), workflow(&dir.0)).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        done(
            Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app),
        );
    }
    (dir, home, app)
}

/// An address of this machine nothing listens on.
fn address() -> String {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string()
}

/// A server on `listen`, with a database if any, once it answers.
fn server(home: &Path, listen: &str, data: &Path, database: Option<&str>) -> Running {
    let mut command = runix(home);
    command
        .args(["server", "--listen", listen, "--data"])
        .arg(data)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(database) = database {
        command.env("RUNIX_DATABASE_URL", database);
    }
    let server = Running(command.spawn().unwrap());
    until("the server never answered", || {
        get(&format!("http://{listen}"), "/health")
    });
    server
}

fn agent(home: &Path, server: &str, name: &str, work: &Path, capacity: &str) -> Running {
    Running(
        runix(home)
            .args(["agent", "run", "--name", name, "--server", server])
            .args(["--capacity", capacity, "--work"])
            .arg(work)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

fn get(server: &str, path: &str) -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    agent
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .ok()
        .filter(|r| r.status() == 200)
        .and_then(|mut r| r.body_mut().read_to_string().ok())
}

/// Waits until `what` gives something.
fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn pipeline(server: &str, id: u64) -> Option<PipelineView> {
    serde_json::from_str(&get(server, &protocol::pipeline(id))?).ok()
}

fn job<'a>(view: &'a PipelineView, id: &str) -> &'a JobView {
    view.jobs.iter().find(|j| j.id == id).unwrap()
}

fn agents(server: &str) -> Vec<AgentView> {
    get(server, protocol::AGENTS)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The metric `runix_agent_resource` of the agent `box`.
fn resource(server: &str, resource: &str, kind: &str) -> String {
    let start =
        format!("runix_agent_resource{{agent=\"box\",resource=\"{resource}\",kind=\"{kind}\"}} ");
    let metrics = get(server, "/metrics").unwrap();
    metrics
        .lines()
        .find_map(|l| l.strip_prefix(&start))
        .unwrap_or_else(|| panic!("no {start} in {metrics}"))
        .to_owned()
}

/// Two jobs that each ask for every CPU, and a light one, on an agent that may run four:
/// they wait for a file each, so that however slow this machine is, what runs together is
/// known. With `database`, the server is killed while the first one runs.
fn the_cpus_of_a_running_job_are_held(name: &str, database: Option<&str>) {
    let cpus = std::thread::available_parallelism().unwrap().get();
    let (dir, home, app) = project(name, |dir| {
        let waits = |job: &str| {
            format!(
                "    steps:\n      - run: until [ -f {0}/{job} ] || [ ! -d {0} ]; do sleep 0.1; done\n",
                dir.display()
            )
        };
        let whole = format!("    resources: {{ cpu: {cpus}, memory: 256MB }}\n");
        let os = std::env::consts::OS;
        format!(
            "jobs:\n  a:\n    runner: {os}\n{whole}{}  b:\n    runner: {os}\n{whole}{}  light:\n    runner: {os}\n{}",
            waits("a"),
            waits("b"),
            waits("light"),
        )
    });
    let listen = address();
    let url = format!("http://{listen}");
    let data = dir.0.join("data");
    let mut running = server(&home, &listen, &data, database);
    let _agent = agent(&home, &url, "box", &dir.0.join("work"), "4");
    until("no agent", || (!agents(&url).is_empty()).then_some(()));
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &url])
            .current_dir(&app),
    );

    // The light job runs beside the first one; the second waits, and says for what.
    let held = |url: &str| {
        let view = until("a and light never ran together", || {
            pipeline(url, 1).filter(|v| {
                job(v, "a").state == JobState::Running && job(v, "light").state == JobState::Running
            })
        });
        let b = job(&view, "b");
        assert_eq!(b.state, JobState::Queued, "{view:?}");
        let why = b.waiting.clone().unwrap_or_default();
        let s = if cpus == 1 { "" } else { "s" };
        assert!(
            why.ends_with(&format!(
                ": 0 of {cpus} CPU{s} free, the job asks for {cpus}"
            )),
            "{why}"
        );
        // And what is held is said where the capacity is.
        let list: Vec<AgentView> = serde_json::from_str(&done(
            runix(&home).args(["agent", "list", "--json", "--server", url]),
        ))
        .unwrap();
        assert_eq!((list[0].running, list[0].capacity), (2, 4));
        assert_eq!(list[0].cpus, cpus);
        assert_eq!(list[0].reserved.cpus, cpus as u64);
        assert_eq!(list[0].reserved.memory, 256 << 20);
        let line = done(runix(&home).args(["agent", "list", "--server", url]));
        assert!(
            line.contains(&format!(
                "2/4 running · {cpus} of {cpus} CPU{s}, 256 MB of "
            )),
            "{line}"
        );
        for (kind, value) in [("total", cpus), ("reserved", cpus)] {
            assert_eq!(resource(url, "cpus", kind), value.to_string());
        }
        assert_eq!(
            resource(url, "memory", "reserved"),
            (256u64 << 20).to_string()
        );
        view
    };
    held(&url);
    if database.is_some() {
        drop(running);
        assert!(get(&url, "/health").is_none());
        running = server(&home, &listen, &data, database);
        let view = held(&url);
        assert_eq!(job(&view, "a").attempts, 1, "{view:?}");
        // Several times more than the agent needs to ask for a job.
        std::thread::sleep(Duration::from_secs(4));
        held(&url);
    }

    // The first one ends: the second has the CPUs.
    std::fs::write(dir.0.join("a"), "").unwrap();
    until("b never started", || {
        pipeline(&url, 1).filter(|v| job(v, "b").state == JobState::Running)
    });
    for name in ["b", "light"] {
        std::fs::write(dir.0.join(name), "").unwrap();
    }
    let view = until("the pipeline never ended", || {
        pipeline(&url, 1).filter(|v| v.outcome.is_some())
    });
    let ran = |id: &str| {
        let job = job(&view, id);
        assert_eq!(job.state, JobState::Done(Status::Passed), "{view:?}");
        (job.started_at.unwrap(), job.ended_at.unwrap())
    };
    let (a, b, light) = (ran("a"), ran("b"), ran("light"));
    assert!(a.1 <= b.0, "they ran together: {view:?}");
    assert!(light.0 < a.1, "it waited for the first: {view:?}");
    until("something is still held", || {
        (agents(&url)[0].reserved == protocol::Reserved::default()).then_some(())
    });
    assert_eq!(resource(&url, "cpus", "reserved"), "0");
    let line = done(runix(&home).args(["agent", "list", "--server", &url]));
    assert!(!line.contains("reserved"), "{line}");
    drop(running);
}

#[test]
fn a_job_waits_for_the_cpus_another_one_holds() {
    the_cpus_of_a_running_job_are_held("cpus", None);
}

#[test]
fn what_a_running_job_holds_is_known_to_a_server_killed_and_started_again() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    the_cpus_of_a_running_job_are_held("killed", Some(&postgres.url));
}

/// Two real agents of one computer measure the same load, so the binaries alone cannot
/// show the choice between two machines: here the loaded one is played by a client of the
/// API, and only the idle one is real. Where this computer is itself under strain, the
/// two are equal: the cache decides, as it does without any measure.
#[test]
fn a_loaded_machine_that_holds_the_cache_comes_after_an_idle_one() {
    let os = std::env::consts::OS;
    let (dir, home, app) = project("load", |_| {
        format!(
            "jobs:\n  build:\n    runner: {os}\n    cache: true\n    steps:\n      - run: echo built here\n"
        )
    });
    let listen = address();
    let url = format!("http://{listen}");
    let _server = server(&home, &listen, &dir.0.join("data"), None);
    let mut profile = runix_runner_agent::detect(&dir.0);
    profile.machine.cpus = 4;
    let mut busy = runix_runner::Client::new(&url);
    busy.register(&protocol::Register {
        secret: None,
        token: TOKEN.into(),
        name: "busy".into(),
        capacity: 1,
        organisations: Vec::new(),
        projects: Vec::new(),
        profile,
    })
    .unwrap();
    let submit = || {
        done(
            runix(&home)
                .args(["pipeline", "submit", "--server", &url])
                .current_dir(&app),
        )
    };
    let passed = || runix_executor::JobResult {
        id: "build".into(),
        status: Status::Passed,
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
    submit();
    let given = busy.next().unwrap().expect("the first job");
    busy.finish(given.task, passed()).unwrap();

    let _idle = agent(&home, &url, "idle", &dir.0.join("work"), "1");
    let cpus = std::thread::available_parallelism().unwrap().get();
    // Whether the real machine is under strain, as it last said.
    let strained = || {
        until("the real agent measured nothing", || {
            let list = agents(&url);
            let load = list.iter().find(|a| a.name == "idle")?.machine.as_ref()?;
            load.load
        })[0]
            .round()
            >= (2 * cpus) as f64
    };
    let mut decided = 0;
    // Its load may cross the limit while a job is placed: then, once more.
    for id in 2..30 {
        let before = strained();
        busy.heartbeat(
            Vec::new(),
            Some(protocol::MachineLoad {
                memory_total: 64 << 30,
                memory_available: 32 << 30,
                load: Some([1000.0, 1000.0, 1000.0]),
                disk_total: 100 << 30,
                disk_available: 50 << 30,
            }),
        )
        .unwrap();
        submit();
        let on = until("nobody took the job", || {
            if let Some(given) = busy.next().unwrap() {
                busy.finish(given.task, passed()).unwrap();
            }
            let view = pipeline(&url, id)?;
            view.outcome.is_some().then(|| view.jobs[0].agent.clone())?
        });
        if strained() != before {
            continue;
        }
        let log = done(
            runix(&home)
                .args(["pipeline", "logs", &id.to_string(), "--server", &url])
                .current_dir(&dir.0),
        );
        if before {
            eprintln!("this machine is under strain itself: the cache decides");
            assert_eq!(on, "busy", "{log}");
        } else {
            assert_eq!(on, "idle", "{log}");
            assert!(
                log.contains("placed on idle, the least loaded: load ")
                    && log.contains("(busy holds its cache, but is at load 1000.0 on 4 CPUs)"),
                "{log}"
            );
        }
        decided += 1;
        // From here on, the real machine may hold the cache too.
        break;
    }
    assert_eq!(decided, 1, "the load of this machine never settled");
}
