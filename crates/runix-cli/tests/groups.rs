//! The machines managed from their server, with the real server and real agents: tagged,
//! put in a group, reserved and paused together without touching any of them; it lasts
//! over a registration of the machine and a restart of the server.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{self, AgentView, JobState, JobView, PipelineView};

const TOKEN: &str = "cli-groups-token-0123456789";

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

/// A server, the home of its agents, and a project that they clone as that of any owner.
struct Fleet {
    dir: Folder,
    listen: String,
    server: Option<Running>,
}

impl Fleet {
    fn new(name: &str, database: Option<&str>) -> Fleet {
        let dir = std::env::temp_dir().join(format!("runix-groups-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut fleet = Fleet {
            dir: Folder(dir),
            listen: std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .to_string(),
            server: None,
        };
        let app = fleet.path("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(fleet.path("home")).unwrap();
        // Any of these repositories is the one here.
        let insteads: String = ["acme", "other"]
            .map(|owner| format!("\tinsteadOf = https://git.invalid/{owner}/app.git\n"))
            .concat();
        std::fs::write(
            fleet.path("home/.gitconfig"),
            format!("[url \"{}\"]\n{insteads}", app.display()),
        )
        .unwrap();
        let os = std::env::consts::OS;
        for (file, runner, step) in [
            ("any", format!("runner: {os}"), "echo ran".to_owned()),
            (
                "gpu",
                format!("runner: {{ os: {os}, labels: [gpu] }}"),
                "echo ran".to_owned(),
            ),
            (
                "pool",
                format!("machine: {{ os: {os}, pool: macs }}"),
                "echo ran".to_owned(),
            ),
            // Ends once a file is there, or its folder is gone with the test.
            (
                "slow",
                format!("machine: {{ os: {os}, pool: macs }}"),
                format!(
                    "until [ -f {0}/end ] || [ ! -d {0} ]; do sleep 0.1; done",
                    fleet.dir.0.display()
                ),
            ),
        ] {
            std::fs::write(
                app.join(format!("{file}.yml")),
                format!("jobs:\n  build:\n    {runner}\n    steps:\n      - run: '{step}'\n"),
            )
            .unwrap();
        }
        for args in [
            &["init", "--quiet"][..],
            &["add", "."],
            &["commit", "--quiet", "-m", "pipeline"],
        ] {
            let out = Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        fleet.start(database);
        fleet
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    fn url(&self) -> String {
        format!("http://{}", self.listen)
    }

    fn command(&self, token: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
        command
            .env("NO_COLOR", "1")
            .env("HOME", self.path("home"))
            .env("RUNIX_TOKEN", token)
            .current_dir(self.path("app"))
            .stdin(Stdio::null());
        command
    }

    /// The server, once it answers; an agent not heard from for 5 seconds is offline.
    fn start(&mut self, database: Option<&str>) {
        let mut command = self.command(TOKEN);
        command
            .args(["server", "--listen", &self.listen, "--offline-after", "5"])
            .arg("--data")
            .arg(self.path("data"))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(database) = database {
            command.env("RUNIX_DATABASE_URL", database);
        }
        self.server = Some(Running(command.spawn().unwrap()));
        until("the server never answered", || self.get("/health"));
    }

    /// An agent, once it is online.
    fn agent(&self, name: &str, token: &str, args: &[&str], path: Option<&Path>) -> Running {
        let mut command = self.command(token);
        command
            .args(["agent", "run", "--name", name, "--server", &self.url()])
            .args(args)
            .arg("--work")
            .arg(self.path(&format!("work-{name}")))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(path) = path {
            let mut all = vec![path.to_owned()];
            all.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
            command.env("PATH", std::env::join_paths(all).unwrap());
        }
        let agent = Running(command.spawn().unwrap());
        until(&format!("{name} never came"), || {
            self.agents()
                .into_iter()
                .find(|a| a.name == name && a.online)
        });
        agent
    }

    /// `runix ARGS --server …`: whether it did it, and what it said.
    fn runix(&self, token: &str, args: &[&str]) -> (bool, String) {
        let out = self
            .command(token)
            .args(args)
            .args(["--server", &self.url()])
            .output()
            .unwrap();
        (
            out.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn does(&self, args: &[&str]) -> String {
        let (done, said) = self.runix(TOKEN, args);
        assert!(done, "{args:?}: {said}");
        said
    }

    fn get(&self, path: &str) -> Option<String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .into();
        agent
            .get(format!("{}{path}", self.url()))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .ok()
            .filter(|r| r.status() == 200)
            .and_then(|mut r| r.body_mut().read_to_string().ok())
    }

    fn agents(&self) -> Vec<AgentView> {
        self.get(protocol::AGENTS)
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// A pipeline of one job, of `owner`: its number, from the list, where it is last.
    fn submit(&self, file: &str, owner: &str) -> u64 {
        self.does(&[
            "pipeline",
            "submit",
            &format!("{file}.yml"),
            "--repository",
            &format!("https://git.invalid/{owner}/app.git"),
        ]);
        let all: Vec<PipelineView> =
            serde_json::from_str(&self.get(protocol::PIPELINES).unwrap()).unwrap();
        all.last().unwrap().id
    }

    fn job(&self, pipeline: u64) -> JobView {
        let text = self.get(&protocol::pipeline(pipeline)).unwrap();
        let view: PipelineView = serde_json::from_str(&text).unwrap();
        view.jobs[0].clone()
    }

    /// The machine a job passed on, once it did.
    fn passed(&self, pipeline: u64) -> String {
        let job = until(&format!("pipeline {pipeline} never ended"), || {
            Some(self.job(pipeline)).filter(|j| matches!(j.state, JobState::Done(_)))
        });
        assert_eq!(job.state, JobState::Done(Status::Passed), "{job:?}");
        job.agent.unwrap()
    }

    /// Why a job waits, once it is for `why`; and nobody takes it for a while.
    fn waits(&self, pipeline: u64, why: &str) -> String {
        let said = until(
            &format!("pipeline {pipeline} never waited for `{why}`"),
            || self.job(pipeline).waiting.filter(|w| w.contains(why)),
        );
        // Several times what an agent needs to ask for a job.
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(self.job(pipeline).state, JobState::Queued);
        said
    }
}

/// The whole of it; with `database`, the server is killed and started again on the way.
fn machines_are_managed_together(name: &str, database: Option<&str>) {
    let mut fleet = Fleet::new(name, database);
    let a = fleet.agent("a", TOKEN, &["--capacity", "2"], None);
    let _b = fleet.agent("b", TOKEN, &[], None);
    let c = fleet.agent("c", TOKEN, &[], None);

    // A tag given from here: the job that waited for it runs, on an agent never restarted.
    let tagged = fleet.submit("gpu", "acme");
    fleet.waits(tagged, "a: no tag gpu");
    let said = fleet.does(&["agent", "set", "a", "--tags", "gpu"]);
    assert!(
        said.contains(" a · ") && said.contains("tags gpu"),
        "{said}"
    );
    assert_eq!(fleet.passed(tagged), "a");

    // Fewer jobs at once than it offers, never more.
    let said = fleet.does(&["agent", "set", "a", "--capacity", "1"]);
    assert!(said.contains("0/1 running"), "{said}");
    let (done, said) = fleet.runix(TOKEN, &["agent", "set", "a", "--capacity", "3"]);
    assert!(
        !done && said.contains("a takes 2 at once at most"),
        "{said}"
    );
    let (done, said) = fleet.runix(
        TOKEN,
        &[
            "agent",
            "set",
            "a",
            "--capacity",
            "1",
            "--reset",
            "capacity",
        ],
    );
    assert!(!done && said.contains("one or the other"), "{said}");
    let (done, said) = fleet.runix(TOKEN, &["agent", "set", "a"]);
    assert!(!done && said.contains("nothing to change"), "{said}");
    let said = fleet.does(&["agent", "set", "a", "--reset", "capacity"]);
    assert!(said.contains("0/2 running"), "{said}");

    // a and b, reserved to acme as one: the job of another goes to c alone, or waits.
    let said = fleet.does(&["agent", "group", "set", "macs", "--organisations", "acme"]);
    assert!(
        said.contains("macs · reserved to acme · no machine"),
        "{said}"
    );
    for one in ["a", "b"] {
        let said = fleet.does(&["agent", "set", one, "--group", "macs"]);
        assert!(said.contains("group macs"), "{said}");
    }
    let others = fleet.submit("any", "other");
    assert_eq!(fleet.passed(others), "c");
    drop(c);
    until("c never went offline", || {
        fleet
            .agents()
            .iter()
            .find(|a| a.name == "c" && !a.online)
            .map(|_| ())
    });
    let others = fleet.submit("any", "other");
    let why = fleet.waits(others, "2 machines are reserved to others");
    assert!(!why.contains("acme") && !why.contains("macs"), "{why}");
    let pooled = fleet.submit("pool", "acme");
    let on = fleet.passed(pooled);
    assert!(on == "a" || on == "b", "{on}");

    // Paused as one: what runs ends, what waits says why.
    let slow = fleet.submit("slow", "acme");
    until("the slow job never started", || {
        (fleet.job(slow).state == JobState::Running).then_some(())
    });
    let said = fleet.does(&["agent", "group", "pause", "macs"]);
    assert!(
        said.contains("macs · paused · reserved to acme · a, b (2 online of 2) · 1/3 running"),
        "{said}"
    );
    let next = fleet.submit("pool", "acme");
    let why = fleet.waits(next, "a: its group macs is paused");
    assert!(why.contains("b: its group macs is paused"), "{why}");
    assert_eq!(fleet.job(slow).state, JobState::Running);
    std::fs::write(fleet.path("end"), "").unwrap();
    fleet.passed(slow);

    // The machine a started again, with a tool more: another registration, the same agent.
    drop(a);
    let tools = fleet.path("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let node = tools.join("node");
    std::fs::write(&node, "#!/bin/sh\necho v98.7.6\n").unwrap();
    std::fs::set_permissions(&node, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let _a = fleet.agent("a", TOKEN, &["--capacity", "2"], Some(&tools));
    let again = until("a never registered again", || {
        let log = fleet.does(&["agent", "logs", "a"]);
        log.contains("registered again, still agent-1")
            .then_some(log)
    });
    assert!(again.contains("its group macs is paused"), "{again}");
    if database.is_some() {
        drop(fleet.server.take());
        assert!(fleet.get("/health").is_none());
        fleet.start(database);
    }
    let list = fleet.does(&["agent", "list"]);
    let line = list
        .lines()
        .find(|l| l.starts_with("agent-1 a · "))
        .unwrap();
    assert!(
        line.contains("group macs (paused)") && line.contains("tags gpu"),
        "{list}"
    );
    let groups = fleet.does(&["agent", "group", "list"]);
    assert!(
        groups.contains("macs · paused · reserved to acme · a, b ("),
        "{groups}"
    );
    fleet.waits(next, "a: its group macs is paused");
    fleet.does(&["agent", "group", "resume", "macs"]);
    fleet.passed(next);

    // Taken apart: the job of the other has a machine again.
    let (done, said) = fleet.runix(TOKEN, &["agent", "group", "delete", "macs"]);
    assert!(!done && said.contains("2 machines are in macs"), "{said}");
    for one in ["a", "b"] {
        fleet.does(&["agent", "set", one, "--reset", "group"]);
    }
    fleet.does(&["agent", "group", "delete", "macs"]);
    fleet.passed(others);
    assert!(
        fleet
            .does(&["agent", "group", "list"])
            .contains("no runner group")
    );
}

#[test]
fn machines_are_tagged_reserved_and_paused_from_their_server() {
    machines_are_managed_together("memory", None);
}

#[test]
fn what_was_set_is_still_there_after_a_restart_of_the_server() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    machines_are_managed_together("restart", Some(&postgres.url));
}

/// Two organisations on one server, each with its machine: the one who keeps the machines
/// of acme sees and pauses its own, and those of the other work on.
#[test]
fn an_organisation_keeps_its_own_machines() {
    let mut fleet = Fleet::new("organisations", None);
    let said = fleet.does(&[
        "token",
        "create",
        "acme-machines",
        "--role",
        "runner-admin",
        "--projects",
        "acme/*",
    ]);
    let acme = said
        .split_whitespace()
        .find(|w| w.len() >= 32 && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or_else(|| panic!("{said}"))
        .to_owned();
    // Its machine registers with its own token, reserved to its projects.
    let _ours = fleet.agent("acme-box", &acme, &["--organisations", "acme"], None);
    let _theirs = fleet.agent("other-box", TOKEN, &["--organisations", "other"], None);
    let as_acme = |args: &[&str]| fleet.runix(&acme, args);

    let (done, said) = as_acme(&["agent", "list"]);
    assert!(
        done && said.contains("acme-box") && !said.contains("other"),
        "{said}"
    );
    let (done, said) = as_acme(&["agent", "pause", "other-box"]);
    assert!(!done && said.contains("no agent other-box"), "{said}");

    // Paused by them, its jobs wait; those of the other pass meanwhile.
    let (done, said) = as_acme(&["agent", "pause", "acme-box"]);
    assert!(done, "{said}");
    let waiting = fleet.submit("any", "acme");
    fleet.waits(waiting, "acme-box: paused");
    let theirs = fleet.submit("any", "other");
    assert_eq!(fleet.passed(theirs), "other-box");
    let (done, said) = as_acme(&["agent", "resume", "acme-box"]);
    assert!(done, "{said}");
    assert_eq!(fleet.passed(waiting), "acme-box");

    // Its organisation alone, with its machine.
    let (done, said) = as_acme(&["org", "list"]);
    assert!(done, "{said}");
    assert!(
        said.contains("acme") && said.contains("its machines: acme-box"),
        "{said}"
    );
    assert!(!said.contains("other"), "{said}");
    let (done, said) = as_acme(&["agent", "set", "acme-box", "--organisations", "other"]);
    assert!(!done && said.contains("limited to the projects"), "{said}");
}
