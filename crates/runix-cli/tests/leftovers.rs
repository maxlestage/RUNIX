//! An agent killed without warning (SIGKILL) while it runs jobs, then one started
//! again on the same machine: what the first left (the processes its jobs started, a
//! container, their folders, a clone under way and its key) is cleaned before anything
//! runs, and the job the server gives again runs alone, and passes. What it did not leave
//! behind stays: what a job that ended started, a folder kept on purpose, a container of
//! an agent of another container. The same for an agent in a container started again in
//! place, where each agent is the process 1 of a namespace of its own.
//!
//! The agents of each test have a temporary folder of their own: another agent of the
//! machine that starts meanwhile finds none of it but the containers.

#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{JobState, PipelineView};

const TOKEN: &str = "leftovers-test-token-0123456789";

/// Killed (SIGKILL) when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What a test leaves on the machine on purpose, removed when dropped, whether it passed
/// or not.
struct Mess {
    dir: PathBuf,
    /// Words of the command lines of its processes that no other process has.
    processes: Vec<String>,
    /// How the names of its containers begin.
    containers: Vec<String>,
    /// Its agents keep their jobs apart (`--isolate`).
    isolate: bool,
}

impl Mess {
    fn new(name: &str) -> Mess {
        let dir =
            std::env::temp_dir().join(format!("runix-leftovers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tmp")).unwrap();
        Mess {
            dir,
            processes: Vec::new(),
            containers: Vec::new(),
            isolate: false,
        }
    }

    /// The `sleep` that lasts longer than any other of the machine.
    /// `millions`: another for each of this file, whose tests run at once in one process.
    fn sleep(&mut self, millions: u32) -> String {
        let command = format!("sleep {}", millions * 1_000_000 + std::process::id());
        self.processes.push(command.clone());
        command
    }

    /// The temporary folder of its agents.
    fn temp(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    /// What is in it that belongs to jobs: not the folders of the markers, of the tools.
    fn left(&self, prefix: &str) -> Vec<String> {
        std::fs::read_dir(self.temp())
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|n| n.starts_with(prefix))
            .collect()
    }
}

impl Drop for Mess {
    fn drop(&mut self) {
        for pid in self.processes.iter().flat_map(|word| running(word)) {
            let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
        }
        for name in &self.containers {
            let ids = docker(&["ps", "-a", "-q", "--filter", &format!("name=^{name}")]);
            for id in ids.unwrap_or_default().lines() {
                docker(&["rm", "-f", "-v", id]);
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn runix(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

/// The processes whose command line has `word`.
fn running(word: &str) -> Vec<u32> {
    processes(|line| line.contains(word))
}

/// Whether this command itself runs: not only the shell that is to start it, which has
/// it in its own line before it did what comes first.
fn reached(command: &str) -> bool {
    !processes(|line| line.starts_with(command)).is_empty()
}

fn processes(which: impl Fn(&str) -> bool) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            let line = std::fs::read(e.path().join("cmdline")).ok()?;
            which(&String::from_utf8_lossy(&line).replace('\0', " ")).then_some(pid)
        })
        .collect()
}

fn docker(args: &[&str]) -> Option<String> {
    let out = Command::new("docker").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A server of the test, and its address.
fn server(dir: &Path, more: &[&str], env: &[(&str, &str)]) -> (Child, String) {
    let mut server = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["server", "--listen", "127.0.0.1:0", "--offline-after", "6"])
            .arg("--data")
            .arg(dir.join("server-data"))
            .args(more)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    (server, address)
}

/// A project of its own, with this workflow, committed.
fn project(dir: PathBuf, workflow: &str) -> PathBuf {
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(dir.join(".runix/pipeline.yml"), workflow).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    dir
}

fn register(mess: &Mess, address: &str) {
    let work = mess.dir.join("work");
    let (ok, said) = runix(
        &mess.dir,
        &[
            "agent",
            "register",
            "--server",
            address,
            "--name",
            "box",
            "--capacity",
            "3",
            "--work",
            work.to_str().unwrap(),
        ],
    );
    assert!(ok, "{said}");
}

/// The agent registered, started; what it says, line by line.
fn agent(mess: &Mess, address: &str, path: Option<&Path>) -> (Child, Receiver<String>) {
    agent_in(&[env!("CARGO_BIN_EXE_runix")], mess, address, path)
}

/// The same, started by `launcher`, whose last word is the program itself.
fn agent_in(
    launcher: &[&str],
    mess: &Mess,
    address: &str,
    path: Option<&Path>,
) -> (Child, Receiver<String>) {
    let mut command = Command::new(launcher[0]);
    command
        .args(&launcher[1..])
        .args(["agent", "run", "--server", address, "--capacity", "3"])
        .arg("--work")
        .arg(mess.dir.join("work"))
        .env("NO_COLOR", "1")
        .env("TMPDIR", mess.temp())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if mess.isolate {
        command.arg("--isolate");
    }
    if let Some(first) = path {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let all = std::iter::once(first.to_path_buf()).chain(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(all).unwrap());
    }
    let mut agent = Child(command.spawn().unwrap());
    let out = std::io::BufReader::new(agent.0.stdout.take().unwrap());
    let (to, said) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            let _ = to.send(line);
        }
    });
    (agent, said)
}

/// The line that says what an agent cleaned, within 60 s.
fn cleaned(said: &Receiver<String>) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut lines = Vec::new();
    loop {
        match said.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) if line.contains("cleaned what an agent stopped here left") => return line,
            Ok(line) => lines.push(line),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                panic!("it never said what it cleaned: {lines:#?}")
            }
        }
    }
}

fn view(address: &str) -> Option<PipelineView> {
    ureq::get(format!("{address}/api/v1/pipelines/1"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .config()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .call()
        .ok()?
        .body_mut()
        .read_json()
        .ok()
}

#[test]
fn what_a_killed_agent_left_is_cleaned_by_the_next_one() {
    let mut mess = Mess::new("agent");
    let (server, address) = server(&mess.dir, &[], &[]);
    // With Docker here and its image at hand, a job in a container too.
    let boxed = docker(&["image", "inspect", "--format", "{{.Id}}", "alpine:3"]).is_some();
    // Sleeps no other process of the machine has: this test's own.
    let (behind, held, daemon) = (mess.sleep(1), mess.sleep(2), mess.sleep(3));
    let mark = mess.dir.join("ran-once");
    // The first time, it starts a process behind it and waits; given again, it passes.
    // Another job ends at once, and leaves a process that is to go on.
    let mut workflow = format!(
        "jobs:\n  native:\n    runner: linux\n    retry: {{ max: 1, on: [runner_lost] }}\n    steps:\n      - run: 'if [ -f {mark} ]; then echo given again; else touch {mark}; ({behind} &); {held}; fi'\n  starts:\n    runner: linux\n    steps:\n      - run: ({daemon} > /dev/null 2>&1 &)\n",
        mark = mark.display()
    );
    if boxed {
        workflow.push_str(
            "  boxed:\n    runner: linux\n    container: { image: alpine:3, volumes: { data: /data } }\n    steps:\n      - run: sleep 3000\n",
        );
    }
    let app = project(mess.dir.join("app"), &workflow);
    register(&mess, &address);

    // A folder kept on purpose by a run that ended, in the same temporary folder.
    let kept = project(
        mess.dir.join("kept"),
        "jobs:\n  keep:\n    runner: linux\n    steps:\n      - run: echo kept > file\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["pipeline", "run", "--keep"])
        .current_dir(&kept)
        .env("NO_COLOR", "1")
        .env("TMPDIR", mess.temp())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let kept = text
        .split_once("working directory kept: ")
        .and_then(|(_, rest)| rest.lines().next())
        .map(|path| PathBuf::from(path.trim()))
        .unwrap_or_else(|| panic!("{out:?}"));
    assert!(kept.starts_with(mess.temp()), "{}", kept.display());
    // Another one, interrupted while a step hangs: kept as well.
    let hangs = mess.sleep(5);
    let interrupted = project(
        mess.dir.join("interrupted"),
        &format!(
            "jobs:\n  hangs:\n    runner: linux\n    steps:\n      - run: echo kept > file && {hangs}\n"
        ),
    );
    let run = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["pipeline", "run", "--keep"])
            .current_dir(&interrupted)
            .env("NO_COLOR", "1")
            .env("TMPDIR", mess.temp())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    until("the step never started", || reached(&hangs).then_some(()));
    let interrupted = mess.left(&format!("runix-{}-", run.0.id()));
    assert_eq!(interrupted.len(), 1, "{interrupted:?}");
    drop(run);

    let (first, _said) = agent(&mess, &address, None);
    let killed = first.0.id();
    let mine = format!("runix-{killed}-");
    mess.containers.push(mine.clone());
    let (ok, said) = runix(&app, &["pipeline", "submit", "--server", &address]);
    assert!(ok, "{said}");
    until("the jobs never started", || {
        (reached(&held)
            && reached(&behind)
            && view(&address)?.jobs[1].state == JobState::Done(Status::Passed))
        .then_some(())
    });
    assert!(!running(&daemon).is_empty());
    let container = format!("name=^{mine}");
    // Beside it, one like it whose agent has the same number in another container of this
    // machine: this one cannot tell whether it runs.
    let elsewhere = format!("runix-leftovers-elsewhere-{}", std::process::id());
    if boxed {
        let id = until("its container never started", || {
            docker(&["ps", "-q", "--filter", &container]).filter(|ids| !ids.is_empty())
        });
        let owner = docker(&[
            "inspect",
            "--format",
            "{{index .Config.Labels \"runix.owner\"}}",
            &id,
        ])
        .unwrap();
        let mut parts: Vec<&str> = owner.split('/').collect();
        assert_eq!(parts.len(), 5, "{owner}");
        assert_eq!(parts[3], killed.to_string(), "{owner}");
        parts[2] = "1";
        let volumes = docker(&["volume", "ls", "-q", "--filter", &format!("name={mine}")]);
        assert!(volumes.is_some_and(|v| v.ends_with("-vol-data")));
        mess.containers.push(elsewhere.clone());
        docker(&[
            "run",
            "-d",
            "--name",
            &elsewhere,
            "--label",
            "runix=job",
            "--label",
            &format!("runix.owner={}", parts.join("/")),
            "alpine:3",
            "sleep",
            "3000",
        ])
        .expect("a container beside");
    }
    assert!(!mess.left(&mine).is_empty());

    // Killed: what its job started runs on without it (the process it put behind, the
    // one its shell waited for), and its folders are there.
    drop(first);
    std::thread::sleep(Duration::from_millis(500));
    assert!(reached(&behind));
    assert!(reached(&held));
    assert!(!mess.left(&mine).is_empty());

    // The next agent cleans, says so, and runs the job the server gives again.
    let (second, said) = agent(&mess, &address, None);
    let line = cleaned(&said);
    let processes: usize = line
        .split_once("left: ")
        .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or_else(|| panic!("{line}"));
    assert!(processes >= 2, "{line}");
    if boxed {
        // By this agent, or by another one of the machine that started meanwhile.
        assert_eq!(
            docker(&["ps", "-a", "-q", "--filter", &container]).as_deref(),
            Some("")
        );
        assert_eq!(
            docker(&["volume", "ls", "-q", "--filter", &format!("name={mine}")]).as_deref(),
            Some("")
        );
        let beside = docker(&["ps", "-q", "--filter", &format!("name=^{elsewhere}")]);
        assert!(beside.is_some_and(|ids| !ids.is_empty()), "removed");
    }
    assert!(running(&behind).is_empty());
    assert!(running(&held).is_empty());
    assert!(mess.left(&mine).is_empty(), "{:?}", mess.left(&mine));
    // What was not left by a job cut short is there.
    assert!(!running(&daemon).is_empty(), "of a job that ended");
    assert!(kept.join("file").exists(), "kept on purpose");
    assert!(
        mess.temp().join(&interrupted[0]).join("file").exists(),
        "kept on purpose, and interrupted"
    );
    // Its step was still running, for nobody.
    assert!(running(&hangs).is_empty());

    let view = until("the job was never given again", || {
        view(&address).filter(|v| v.jobs[0].state == JobState::Done(Status::Passed))
    });
    // Its second attempt, alone on the machine.
    assert_eq!(view.jobs[0].attempts, 2, "{view:?}");
    assert!(running(&held).is_empty());
    drop(second);
    drop(server);
}

/// What starts a program as the process 1 of a namespace of processes, which ends with
/// it: as a container does. None where this user may not.
fn contained() -> Option<Vec<&'static str>> {
    let alone = ["unshare", "--pid", "--fork", "--mount-proc", "--kill-child"];
    [&[][..], &["--user", "--map-root-user"]]
        .into_iter()
        .map(|user| [&alone, user].concat())
        .find(|launcher| {
            Command::new(launcher[0])
                .args(&launcher[1..])
                .arg("true")
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
}

#[test]
fn what_the_agent_of_a_container_left_is_cleaned_when_it_starts_again_in_place() {
    let Some(mut launcher) = contained() else {
        eprintln!("skipped: no namespace of processes for this user here");
        return;
    };
    launcher.push(env!("CARGO_BIN_EXE_runix"));
    let mut mess = Mess::new("container");
    let (server, address) = server(&mess.dir, &[], &[]);
    let boxed = docker(&["image", "inspect", "--format", "{{.Id}}", "alpine:3"]).is_some();
    let held = mess.sleep(6);
    let mut workflow = format!(
        "jobs:\n  native:\n    runner: linux\n    steps:\n      - run: echo secret > left && {held}\n"
    );
    // Each agent is the process 1: the name of the job tells its container from those of
    // other tests.
    let job = format!("boxed{}", std::process::id());
    let container = format!("runix-1-.*{job}");
    if boxed {
        workflow.push_str(&format!(
            "  {job}:\n    runner: linux\n    container: alpine:3\n    steps:\n      - run: sleep 3000\n"
        ));
        mess.containers.push(container.clone());
    }
    let app = project(mess.dir.join("app"), &workflow);
    register(&mess, &address);
    let (first, _said) = agent_in(&launcher, &mess, &address, None);
    let (ok, said) = runix(&app, &["pipeline", "submit", "--server", &address]);
    assert!(ok, "{said}");
    let filter = format!("name=^{container}");
    let ids = || docker(&["ps", "-a", "-q", "--filter", &filter]).filter(|ids| !ids.is_empty());
    until("the jobs never started", || {
        (reached(&held) && (!boxed || ids().is_some())).then_some(())
    });
    let left = mess.left("runix-1-");
    assert!(!left.is_empty());

    // Another one beside it, with the same temporary folder: the first still runs.
    let beside = Mess::new("beside");
    std::fs::remove_dir(beside.temp()).unwrap();
    std::os::unix::fs::symlink(mess.temp(), beside.temp()).unwrap();
    register(&beside, &address);
    let (other, said) = agent_in(&launcher, &beside, &address, None);
    until("the agent beside never started", || said.try_recv().ok());
    std::thread::sleep(Duration::from_secs(1));
    drop(other);
    for name in &left {
        assert!(mess.temp().join(name).exists(), "{name}");
    }
    assert!(!boxed || ids().is_some());

    // The container stopped (its processes end with it), then started again.
    drop(first);
    until("its processes never ended", || {
        running(&held).is_empty().then_some(())
    });
    assert_eq!(mess.left("runix-1-").len(), left.len());
    let (second, said) = agent_in(&launcher, &mess, &address, None);
    let line = cleaned(&said);
    for name in &left {
        assert!(!mess.temp().join(name).exists(), "{name}: {line}");
    }
    assert!(ids().is_none(), "{line}");
    drop(second);
    drop(server);
}

#[test]
fn the_clone_of_a_killed_agent_and_its_key_do_not_outlive_it_for_long() {
    let mut mess = Mess::new("clone");
    let held = mess.sleep(4);
    let app = project(
        mess.dir.join("app"),
        "jobs:\n  build:\n    runner: linux\n    retry: { max: 1, on: [runner_lost] }\n    steps:\n      - checkout\n      - run: test -f .runix/pipeline.yml\n",
    );
    // A git that never ends its first clone, and clones the project here afterwards: its
    // repository is on a host nobody reaches.
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .unwrap();
    let bin = mess.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = clone ]; then\n  if [ ! -f {once} ]; then touch {once}; {held}; exit 1; fi\n  for into; do :; done\n  exec {real} clone --quiet --no-checkout {app} \"$into\"\nfi\nexec {real} \"$@\"\n",
            once = mess.dir.join("cloned-once").display(),
            real = real.display(),
            app = app.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        bin.join("git"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let credentials = mess.dir.join("git.yml");
    std::fs::write(
        &credentials,
        "credentials:\n  - url: git@git.example.org:acme/\n    ssh_key_env: ACME_KEY\n    known_hosts_env: ACME_HOSTS\n",
    )
    .unwrap();
    let (server, address) = server(
        &mess.dir,
        &["--git-credentials", credentials.to_str().unwrap()],
        &[
            (
                "ACME_KEY",
                "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ\n-----END OPENSSH PRIVATE KEY-----",
            ),
            ("ACME_HOSTS", "git.example.org ssh-ed25519 AAAAC3Nza"),
        ],
    );
    register(&mess, &address);
    let (first, _said) = agent(&mess, &address, Some(&bin));
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&app)
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let (ok, said) = runix(
        &app,
        &[
            "pipeline",
            "submit",
            "--server",
            &address,
            "--repository",
            "git@git.example.org:acme/app.git",
            "--revision",
            head.trim(),
        ],
    );
    assert!(ok, "{said}");
    until("its clone never started", || reached(&held).then_some(()));
    assert_eq!(mess.left("runix-ssh-").len(), 1);

    drop(first);
    std::thread::sleep(Duration::from_millis(500));
    assert!(reached(&held));
    assert_eq!(mess.left("runix-ssh-").len(), 1);

    let (second, said) = agent(&mess, &address, Some(&bin));
    let line = cleaned(&said);
    // Git, and what it had started.
    assert!(line.contains("left: 2 process(es)"), "{line}");
    assert!(running(&held).is_empty());
    let view = until("the job was never given again", || {
        view(&address).filter(|v| matches!(v.jobs[0].state, JobState::Done(_)))
    });
    assert_eq!(
        view.jobs[0].state,
        JobState::Done(Status::Passed),
        "{view:?}"
    );
    assert_eq!(view.jobs[0].attempts, 2, "{view:?}");
    // The key of the first clone went with it, that of the second when it ended.
    assert!(mess.left("runix-ssh-").is_empty());
    drop(second);
    drop(server);
}

/// What a job kept apart has of its own (its home, its temporary folder), and what it
/// made read-only there as the tools of Go do.
#[test]
fn what_a_job_kept_apart_had_goes_with_its_killed_agent() {
    let mut mess = Mess::new("apart");
    if contained().is_none() {
        return;
    }
    mess.isolate = true;
    let (_server, address) = server(&mess.dir, &[], &[]);
    let held = mess.sleep(7);
    let app = project(
        mess.dir.join("app"),
        &format!(
            "jobs:\n  apart:\n    runner: linux\n    steps:\n      - run: 'mkdir -p ~/go/mod && echo secret > ~/go/mod/file && chmod -R a-w ~/go && {held}'\n"
        ),
    );
    register(&mess, &address);
    let (first, _said) = agent(&mess, &address, None);
    let (ok, said) = runix(&app, &["pipeline", "submit", "--server", &address]);
    assert!(ok, "{said}");
    until("the job never started", || reached(&held).then_some(()));
    assert_eq!(mess.left("runix-apart-").len(), 1);
    assert!(mess.dir.join("work/p1-0-apart/source/.git").exists());
    drop(first);
    // Its processes end with it, without the next one.
    until("its job goes on", || {
        running(&held).is_empty().then_some(())
    });
    let (_second, said) = agent(&mess, &address, None);
    let line = cleaned(&said);
    // Its workspace, what it had of its own, and its folder in that of the agent: the
    // source of the project, its logs.
    assert!(line.contains("3 folder(s)"), "{line}");
    assert!(!mess.dir.join("work/p1-0-apart").exists());
}
