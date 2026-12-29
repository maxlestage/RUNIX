//! `runix agent install`, `runix server install` and their `uninstall`, the binary: the
//! service written as systemd (Linux) or launchd (macOS) reads it, its secrets in a file
//! only its owner reads, and the command it starts, run as the service would run it: an
//! agent registering with a real `runix server`, a server answering, on PostgreSQL when
//! Docker is here.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "install-test-token-0123456789";

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-install-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Stopped when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `runix ARGS` with `home` as HOME: whether it passed, and what it said.
fn runix(home: &Path, token: Option<&str>, args: &[&str]) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .args(args)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("RUNIX_TOKEN")
        .env("RUNIX_PLUGIN_PATH", home.join("plugins"))
        .env("NO_COLOR", "1");
    if let Some(t) = token {
        command.env("RUNIX_TOKEN", t);
    }
    let out = command.output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

/// A real `runix server` that keeps its state in `data` (and in PostgreSQL when
/// `database` says so): its address.
fn server(data: &Path, database: Option<&str>) -> (Child, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .args(["server", "--listen", "127.0.0.1:0", "--data"])
        .arg(data)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .env_remove("RUNIX_DATABASE_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(url) = database {
        command.env("RUNIX_DATABASE_URL", url);
    }
    let mut server = Child(command.spawn().unwrap());
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    let mut first = String::new();
    output.read_line(&mut first).unwrap();
    // The server keeps writing: read on, elsewhere.
    std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    (server, address)
}

/// A machine: its home, its temporary folder, what it says of itself.
struct Machine {
    home: PathBuf,
    server: String,
}

impl Machine {
    fn new(name: &str, server: &str) -> Machine {
        let home = folder(name);
        std::fs::create_dir_all(home.join("tmp")).unwrap();
        std::fs::create_dir_all(home.join("bin")).unwrap();
        Machine {
            home,
            server: server.to_owned(),
        }
    }

    /// The PATH of its shell: its own tools first.
    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.home.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    /// `runix ARGS --server …` in its shell.
    fn command(&self, token: Option<&str>, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
        command
            .args(args)
            .args(["--server", &self.server])
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("TMPDIR", self.home.join("tmp"))
            .env("PATH", self.path())
            .env("NO_COLOR", "1")
            .env_remove("RUNIX_TOKEN")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME");
        if let Some(token) = token {
            command.env("RUNIX_TOKEN", token);
        }
        command
    }

    /// Whether it passed, and what it said.
    fn runix(&self, token: Option<&str>, args: &[&str]) -> (bool, String) {
        let out = self.command(token, args).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr),
        )
    }

    /// The same, which passes.
    fn passes(&self, token: Option<&str>, args: &[&str]) -> String {
        let (ok, said) = self.runix(token, args);
        assert!(ok, "{args:?}: {said}");
        said
    }

    /// The command of its service, run as the service runs it: with the environment of its
    /// file, and nothing else but the home of its user.
    fn service(&self) -> Command {
        let (args, env) = service(&self.home, "agent");
        let mut command = Command::new(&args[0]);
        command
            .args(&args[1..])
            .env_clear()
            .envs(env)
            .env("HOME", &self.home)
            .current_dir("/")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// A tool of its own, first on its PATH, that says it is of this version.
    fn tool(&self, name: &str, version: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.home.join("bin").join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho '{version}'\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// What the server answers for its owner.
fn asked(address: &str, path: &str, token: &str) -> (u16, serde_json::Value) {
    let mut answer = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent()
        .get(format!("{address}{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .unwrap();
    let body = answer.body_mut().read_to_string().unwrap();
    (
        answer.status().as_u16(),
        serde_json::from_str(&body).unwrap_or(serde_json::Value::String(body)),
    )
}

/// The agents of the server once `ready` of them, within a minute.
fn agents(address: &str, ready: impl Fn(&[serde_json::Value]) -> bool) -> Vec<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (_, listed) = asked(address, "/api/v1/agents", TOKEN);
        let listed = listed.as_array().cloned().unwrap_or_default();
        if ready(&listed) {
            return listed;
        }
        assert!(Instant::now() < deadline, "never: {listed:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A repository of its own in `dir`, with this workflow.
fn repository(dir: &Path, workflow: &str) -> PathBuf {
    let app = dir.join("app");
    let _ = std::fs::remove_dir_all(&app);
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(app.join(".runix/pipeline.yml"), workflow).unwrap();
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
    app
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The words of a command line of systemd, each quoted.
fn systemd_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut word = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => word.extend(chars.next()),
                '"' => break,
                '%' | '$' => {
                    // %% and $$: one of each.
                    chars.next();
                    word.push(c);
                }
                c => word.push(c),
            }
        }
        words.push(word);
    }
    words
}

/// The command and environment the installed service `word` (agent, server) runs.
fn service(home: &Path, word: &str) -> (Vec<String>, Vec<(String, String)>) {
    if cfg!(target_os = "macos") {
        let plist = home.join(format!("Library/LaunchAgents/org.runix.{word}.plist"));
        assert_eq!(mode(&plist), 0o600);
        let lint = Command::new("plutil")
            .arg("-lint")
            .arg(&plist)
            .output()
            .unwrap();
        assert!(
            lint.status.success(),
            "{}",
            String::from_utf8_lossy(&lint.stdout)
        );
        let extract = |key: &str| -> serde_json::Value {
            let out = Command::new("plutil")
                .args(["-extract", key, "json", "-o", "-"])
                .arg(&plist)
                .output()
                .unwrap();
            assert!(out.status.success(), "{key}");
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let args = extract("ProgramArguments")
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect();
        let env = extract("EnvironmentVariables")
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        return (args, env);
    }
    let unit = home.join(format!(".config/systemd/user/runix-{word}.service"));
    let text = std::fs::read_to_string(&unit).unwrap();
    assert!(!text.contains(TOKEN), "{text}");
    // systemd reads it (as a unit of the system: there is no manager of the user here).
    if let Ok(out) = Command::new("systemd-analyze")
        .arg("verify")
        .arg(&unit)
        .output()
    {
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("ExecStart="))
        .unwrap();
    let environment = text
        .lines()
        .find_map(|l| l.strip_prefix("EnvironmentFile="))
        .unwrap();
    assert_eq!(
        Path::new(environment),
        home.join(format!(".config/runix/{word}.env"))
    );
    assert_eq!(mode(Path::new(environment)), 0o600);
    let env = std::fs::read_to_string(environment)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let (k, v) = l.split_once('=').unwrap();
            let v = v
                .trim_matches('"')
                .replace("\\\"", "\"")
                .replace("\\\\", "\\");
            (k.to_owned(), v)
        })
        .collect();
    (systemd_words(line), env)
}

#[test]
fn an_installed_agent_registers_with_its_server() {
    let dir = folder("server");
    let home = folder("home");
    let _server_guard;
    let address = {
        let mut server = Child(
            Command::new(env!("CARGO_BIN_EXE_runix"))
                .args(["server", "--listen", "127.0.0.1:0"])
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut first = String::new();
        let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
        output.read_line(&mut first).unwrap();
        // The server keeps writing: read on, elsewhere.
        std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
        _server_guard = server;
        first
            .split_whitespace()
            .find(|w| w.starts_with("http://"))
            .unwrap_or_else(|| panic!("{first}"))
            .to_owned()
    };

    // Refused: no token, not a server.
    let (ok, said) = runix(&home, None, &["agent", "install", "--server", &address]);
    assert!(!ok && said.contains("RUNIX_TOKEN"), "{said}");
    let (ok, said) = runix(&home, Some(TOKEN), &["agent", "install", "--server", "ci"]);
    assert!(
        !ok && said.contains("is not the address of a server"),
        "{said}"
    );

    let work = home.join("work");
    let (ok, said) = runix(
        &home,
        Some(TOKEN),
        &[
            "agent",
            "install",
            "--server",
            &address,
            "--name",
            "service agent",
            "--capacity",
            "2",
            "--work",
            work.to_str().unwrap(),
        ],
    );
    assert!(ok, "{said}");
    assert!(said.contains("the agent is installed"), "{said}");
    assert!(said.contains("start it:"), "{said}");

    // What the service runs, run as it would run it: no token but its own.
    let (args, env) = service(&home, "agent");
    assert_eq!(
        args[1..],
        [
            "agent",
            "run",
            "--server",
            &address,
            "--capacity",
            "2",
            "--name",
            "service agent",
            "--work",
            work.to_str().unwrap()
        ]
    );
    assert!(
        env.iter().any(|(k, v)| k == "RUNIX_TOKEN" && v == TOKEN),
        "{env:?}"
    );
    assert!(env.iter().any(|(k, _)| k == "PATH"), "{env:?}");
    // It finds the plugins of the machine this shell finds.
    assert!(
        env.iter()
            .any(|(k, v)| k == "RUNIX_PLUGIN_PATH" && Path::new(v) == home.join("plugins")),
        "{env:?}"
    );
    let _agent = Child(
        Command::new(&args[0])
            .args(&args[1..])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env("HOME", &home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let agents = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let listed: serde_json::Value = agents
            .get(format!("{address}/api/v1/agents"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        let found = listed
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["name"] == "service agent");
        if let Some(agent) = found {
            assert_eq!(agent["capacity"], 2, "{agent}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the agent never registered: {listed}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }

    // Uninstalled: nothing left of it.
    let (ok, said) = runix(&home, None, &["agent", "uninstall"]);
    assert!(
        ok && said.contains("its working folder is kept, with its identity"),
        "{said}"
    );
    let left: Vec<PathBuf> = [
        home.join(".config/systemd/user/runix-agent.service"),
        home.join(".config/runix/agent.env"),
        home.join("Library/LaunchAgents/org.runix.agent.plist"),
    ]
    .into_iter()
    .filter(|p| p.exists())
    .collect();
    assert!(left.is_empty(), "{left:?}");
    let (ok, said) = runix(&home, None, &["agent", "uninstall"]);
    assert!(ok && said.contains("no agent is installed here"), "{said}");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A machine registered once is installed without any token: none is written for its
/// service, whose folder lasts, and it is the agent it was, with its name and as many jobs
/// at once.
#[test]
fn a_registered_machine_is_installed_without_a_token() {
    let data = folder("kept-data");
    let (_server, address) = server(&data, None);
    let machine = Machine::new("kept-home", &address);

    // Not registered, no token: said.
    let (ok, said) = machine.runix(None, &["agent", "install"]);
    assert!(!ok && said.contains("RUNIX_TOKEN"), "{said}");

    let said = machine.passes(
        Some(TOKEN),
        &["agent", "register", "--name", "box", "--capacity", "2"],
    );
    let before = machine.home.join("tmp/runix-agent");
    assert!(before.join("agent.json").exists(), "{said}");
    // The very command it says: as many jobs at once as it registered with.
    let line = said
        .lines()
        .find_map(|l| l.trim().strip_suffix(" needs no token now"))
        .unwrap_or_else(|| panic!("{said}"));
    let words: Vec<&str> = line.split_whitespace().skip(1).collect();
    assert_eq!(words[..2], ["agent", "run"], "{line}");
    let mut agent = Command::new(env!("CARGO_BIN_EXE_runix"));
    let agent = Child(
        agent
            .args(&words)
            .env("HOME", &machine.home)
            .env("PATH", machine.path())
            .env_remove("RUNIX_TOKEN")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // Each waits for the other: they pass only when both run at once.
    let meeting = machine.home.join("meeting");
    std::fs::create_dir_all(&meeting).unwrap();
    let meets = |me: &str, other: &str| {
        format!(
            "  {me}:\n    runner: {}\n    timeout: 2m\n    steps:\n      - run: touch '{at}/{me}'; until [ -e '{at}/{other}' ]; do sleep 0.1; done\n",
            std::env::consts::OS,
            at = meeting.display()
        )
    };
    let app = repository(
        &machine.home,
        &format!("jobs:\n{}{}", meets("one", "two"), meets("two", "one")),
    );
    let out = machine
        .command(Some(TOKEN), &["pipeline", "submit", "--wait"])
        .current_dir(&app)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    // Another agent on its folder: refused, told what to do; the first goes on.
    let (ok, said) = machine.runix(None, &["agent", "run", "--work", before.to_str().unwrap()]);
    assert!(
        !ok && said.contains("another agent runs in") && said.contains("--work"),
        "{said}"
    );
    let (ok, said) = machine.runix(None, &["agent", "install"]);
    assert!(!ok && said.contains("another agent runs in"), "{said}");
    assert!(before.join("agent.json").exists());
    drop(agent);

    let said = machine.passes(None, &["agent", "install"]);
    assert!(said.contains("as agent-1: no token is kept"), "{said}");
    let work = if cfg!(target_os = "macos") {
        machine.home.join(".runix/agent")
    } else {
        machine.home.join(".local/state/runix/agent")
    };
    assert_eq!(mode(&work), 0o700);
    assert!(work.join("agent.json").exists());
    assert_eq!(mode(&work.join("agent.json")), 0o600);
    // Moved: not two folders with one secret.
    assert!(!before.join("agent.json").exists());
    let (args, env) = service(&machine.home, "agent");
    assert_eq!(
        args[1..],
        [
            "agent",
            "run",
            "--server",
            &address,
            "--capacity",
            "2",
            "--name",
            "box",
            "--work",
            work.to_str().unwrap()
        ]
    );
    assert!(!env.iter().any(|(k, _)| k == "RUNIX_TOKEN"), "{env:?}");
    let _agent = Child(machine.service().spawn().unwrap());
    let app = repository(
        &machine.home,
        &format!(
            "jobs:\n  hello:\n    runner: {}\n    steps:\n      - run: echo hello from the service\n",
            std::env::consts::OS
        ),
    );
    let out = machine
        .command(Some(TOKEN), &["pipeline", "submit", "--wait"])
        .current_dir(&app)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let listed = agents(&address, |all| all.iter().all(|a| a["online"] == true));
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["id"], "agent-1");
    assert_eq!(listed[0]["name"], "box");

    // Told more of itself, without what registers it: its server does not learn it, and it
    // is said, as it would take the jobs of anyone. The same as it has: nothing to say.
    let said = machine.passes(
        None,
        &[
            "agent",
            "install",
            "--projects",
            "acme/app",
            "--capacity",
            "4",
        ],
    );
    assert!(
        said.contains("--projects, --capacity: its server knows of it what it registered with"),
        "{said}"
    );
    let said = machine.passes(
        None,
        &["agent", "install", "--name", "box", "--capacity", "2"],
    );
    assert!(!said.contains("its server knows of it"), "{said}");
    // One that runs already takes what is installed now once it starts again, not before.
    assert!(
        cfg!(target_os = "macos") || said.contains("systemctl --user restart runix-agent.service"),
        "{said}"
    );
    // Registered by a version that kept neither its name nor its capacity: said, not
    // guessed in silence.
    let file = work.join("agent.json");
    let whole = std::fs::read_to_string(&file).unwrap();
    let mut older: serde_json::Value = serde_json::from_str(&whole).unwrap();
    for key in ["name", "capacity"] {
        older.as_object_mut().unwrap().remove(key).unwrap();
    }
    std::fs::write(&file, older.to_string()).unwrap();
    let said = machine.passes(None, &["agent", "install"]);
    assert!(
        said.contains("--name, --capacity: not kept by the runix that registered it")
            && said.contains("runix agent list says of agent-1"),
        "{said}"
    );
    let said = machine.passes(
        None,
        &["agent", "install", "--name", "box", "--capacity", "2"],
    );
    assert!(!said.contains("not kept by"), "{said}");
    std::fs::write(&file, whole).unwrap();
    // A folder of the state of its user said from nowhere is not taken for one.
    let out = machine
        .command(None, &["agent", "install"])
        .env("XDG_STATE_HOME", "state")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(machine.service().get_args().any(|a| a == work.as_os_str()));

    // Installed with a folder said from here: written as it is found from anywhere.
    machine.passes(
        Some(TOKEN),
        &["agent", "install", "--work", "elsewhere", "--name", "other"],
    );
    let (args, _) = service(&machine.home, "agent");
    let at = args.iter().position(|a| a == "--work").unwrap() + 1;
    assert!(Path::new(&args[at]).is_absolute(), "{args:?}");
    assert!(args[at].ends_with("/elsewhere"), "{args:?}");
    drop(_agent);
    let _ = std::fs::remove_dir_all(&machine.home);
    let _ = std::fs::remove_dir_all(&data);
}

/// A machine enrolled with the code of an invitation: the code registers it, once, and
/// neither it nor any token is kept with its service.
#[test]
fn a_machine_is_enrolled_with_a_code_that_serves_once() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let data = folder("code-data");
    let (_server, address) = server(&data, Some(&postgres.url));
    let machine = Machine::new("code-home", &address);
    let made = machine
        .command(
            Some(TOKEN),
            &["invite", "create", "--role", "runner", "--expires", "1h"],
        )
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let code = String::from_utf8(made.stdout).unwrap().trim().to_owned();
    assert!(code.starts_with("rnxi_"), "{code}");
    for path in ["/api/v1/pipelines", "/api/v1/agents"] {
        assert_eq!(asked(&address, path, &code).0, 401, "{path}");
    }

    let said = machine.passes(
        Some(&code),
        &["agent", "install", "--name", "mac-mini", "--capacity", "2"],
    );
    assert!(
        said.contains("mac-mini registered with") && said.contains("no token is kept"),
        "{said}"
    );
    let (args, env) = service(&machine.home, "agent");
    assert!(!env.iter().any(|(k, _)| k == "RUNIX_TOKEN"), "{env:?}");
    // Nowhere in its home, nor in what its service is given.
    let kept = Command::new("grep")
        .args(["-r", "-l", "rnxi_"])
        .arg(&machine.home)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&kept.stdout), "", "{args:?}");

    // The command of its service, with what its files say alone.
    let running = Child(machine.service().spawn().unwrap());
    let app = repository(
        &machine.home,
        &format!(
            "jobs:\n  hello:\n    runner: {}\n    steps:\n      - run: echo enrolled\n",
            std::env::consts::OS
        ),
    );
    let out = machine
        .command(Some(TOKEN), &["pipeline", "submit", "--wait"])
        .current_dir(&app)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let listed = agents(&address, |all| all.iter().all(|a| a["online"] == true));
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        (&listed[0]["id"], &listed[0]["name"], &listed[0]["capacity"]),
        (
            &serde_json::json!("agent-1"),
            &serde_json::json!("mac-mini"),
            &serde_json::json!(2)
        )
    );
    drop(running);

    // The same code on another machine: refused, and nothing is installed there.
    let other = Machine::new("code-other", &address);
    let (ok, said) = other.runix(Some(&code), &["agent", "install"]);
    assert!(
        !ok && said.contains("a code registers one machine, once"),
        "{said}"
    );
    assert!(!other.home.join(".config/systemd").exists());
    // On the one it registered: it is that agent still, installed again.
    let said = machine.passes(Some(&code), &["agent", "install"]);
    assert!(
        said.contains("registered already as agent-1") && said.contains("no token is kept"),
        "{said}"
    );
    assert!(machine.service().get_args().any(|a| a == "mac-mini"));
    // An agent run by hand with it is the agent it registered, too.
    let work = service(&machine.home, "agent").0;
    let work = &work[work.iter().position(|a| a == "--work").unwrap() + 1];
    let running = Child(
        machine
            .command(Some(&code), &["agent", "run", "--work", work])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let out = machine
        .command(Some(TOKEN), &["pipeline", "submit", "--wait"])
        .current_dir(&app)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    drop(running);
    assert_eq!(agents(&address, |_| true).len(), 1);
    let list = machine.passes(Some(TOKEN), &["invite", "list"]);
    assert!(list.contains("taken by agent-1"), "{list}");
    for made in [&machine.home, &other.home, &data] {
        let _ = std::fs::remove_dir_all(made);
    }
}

/// Whatever changes on a machine whose service holds a token, it is one agent for good:
/// paused, it stays paused; revoked, it stays out. Kept over a restart of the server, and
/// in the audit trail.
#[test]
fn a_machine_that_changes_stays_the_agent_it_was_paused_or_revoked() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let data = folder("same-data");
    let (first, address) = server(&data, Some(&postgres.url));
    let mut machine = Machine::new("same-home", &address);
    let created = machine.passes(
        Some(TOKEN),
        &[
            "token",
            "create",
            "build-machines",
            "--role",
            "runner-admin",
        ],
    );
    let token = created
        .split_whitespace()
        .find(|w| w.starts_with("rnx_"))
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    machine.tool("node", "v20.0.0");
    machine.passes(
        Some(&token),
        &["agent", "install", "--name", "mac-mini", "--capacity", "1"],
    );
    let running = Child(machine.service().spawn().unwrap());
    let online = |all: &[serde_json::Value]| all.iter().any(|a| a["online"] == true);
    agents(&address, online);
    machine.passes(Some(TOKEN), &["agent", "pause", "mac-mini"]);
    drop(running);

    // Another version of a tool: registered again, the same agent, still paused.
    machine.tool("node", "v22.1.0");
    let kept = || {
        let work = service(&machine.home, "agent").0;
        let at = work.iter().position(|a| a == "--work").unwrap() + 1;
        std::fs::read_to_string(Path::new(&work[at]).join("agent.json")).unwrap()
    };
    let was = kept();
    let running = Child(machine.service().spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    while kept() == was {
        assert!(Instant::now() < deadline, "it never registered again");
        std::thread::sleep(Duration::from_millis(100));
    }
    let list = machine.passes(Some(TOKEN), &["agent", "list"]);
    assert_eq!(list.lines().count(), 1, "{list}");
    assert!(
        list.starts_with("agent-1 mac-mini ·") && list.contains("online, paused"),
        "{list}"
    );
    drop(running);
    drop(first);

    // The server started again, on another port: the service told of it, and renamed.
    let (_second, address) = server(&data, Some(&postgres.url));
    machine.server = address.clone();
    let list = machine.passes(Some(TOKEN), &["agent", "list"]);
    assert_eq!(list.lines().count(), 1, "{list}");
    assert!(
        list.starts_with("agent-1 mac-mini ·") && list.contains("paused"),
        "{list}"
    );

    // Its identity is of the server at its address: told where it is now, as after a move.
    let (args, _) = service(&machine.home, "agent");
    let work = args[args.iter().position(|a| a == "--work").unwrap() + 1].clone();
    let file = Path::new(&work).join("agent.json");
    let mut identity: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    identity["server"] = address.clone().into();
    std::fs::write(&file, identity.to_string()).unwrap();
    machine.passes(Some(&token), &["agent", "install", "--name", "studio"]);
    let running = Child(machine.service().spawn().unwrap());
    let listed = agents(&address, |all| all.iter().any(|a| a["name"] == "studio"));
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["id"], "agent-1");
    assert_eq!(listed[0]["paused"], true);
    drop(running);

    // Revoked: whatever changes, its token does not let it back in.
    machine.passes(Some(TOKEN), &["agent", "revoke", "studio", "--yes"]);
    machine.tool("node", "v24.0.0");
    let mut command = machine.service();
    let out = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        said.contains("the agent studio is revoked: remove agent.json") && said.contains(&work),
        "{said}"
    );
    assert_eq!(agents(&address, |_| true).len(), 0);

    let (code, trail) = asked(&address, "/api/v1/audit?limit=200", TOKEN);
    assert_eq!(code, 200, "{trail}");
    let done: Vec<String> = trail
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(|e| {
            format!(
                "{} {} {}",
                e["action"].as_str().unwrap_or_default(),
                e["object"].as_str().unwrap_or("-"),
                e["actor"]
                    .as_str()
                    .unwrap_or_default()
                    .split(':')
                    .next()
                    .unwrap()
            )
        })
        .filter(|e| e.starts_with("agent."))
        .collect();
    for wanted in [
        "agent.register agent agent-1 mac-mini token",
        "agent.pause agent mac-mini token",
        "agent.register agent agent-1 studio token",
        "agent.revoke agent studio token",
    ] {
        assert!(done.iter().any(|e| e == wanted), "{wanted}: {done:#?}");
    }
    assert!(
        trail
            .as_array()
            .unwrap()
            .iter()
            .any(|e| { e["action"] == "agent.register" && e["actor"] == "token:build-machines" }),
        "{trail}"
    );
    let _ = std::fs::remove_dir_all(&machine.home);
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn an_installed_server_serves() {
    let home = folder("server-home");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    let postgres = runix_db::scratch::Postgres::start().ok();

    // Refused: a secret on the command line, what is not an option of the server.
    for (args, why) in [
        (
            &["--", "--database", "postgres://x"][..],
            "set RUNIX_DATABASE_URL instead",
        ),
        (&["--", "--token=abc"][..], "set RUNIX_TOKEN instead"),
        (&["--", "--data", "/tmp"][..], "give it before --"),
        (
            &["--", "--no-such-option"][..],
            "not options of `runix server`",
        ),
    ] {
        let (ok, said) = runix(
            &home,
            Some(TOKEN),
            &[&["server", "install"][..], args].concat(),
        );
        assert!(!ok && said.contains(why), "{args:?}: {said}");
    }
    let (ok, said) = runix(&home, None, &["server", "install"]);
    assert!(!ok && said.contains("RUNIX_TOKEN"), "{said}");
    // The peers of its `federate` steps: from a path it finds, their tokens set.
    let peers = home.join("peers.yml");
    std::fs::write(
        &peers,
        "peers:\n  - name: eu\n    url: https://ci-eu.example.org\n    token_env: RUNIX_PEER_EU_TOKEN\n    repositories: [\"*\"]\n",
    )
    .unwrap();
    let peers = peers.to_str().unwrap();
    let (ok, said) = runix(
        &home,
        Some(TOKEN),
        &["server", "install", "--", "--peers", "peers.yml"],
    );
    assert!(!ok && said.contains("give the path from /"), "{said}");
    let (ok, said) = runix(
        &home,
        Some(TOKEN),
        &["server", "install", "--", "--git-credentials", "git.yml"],
    );
    assert!(
        !ok && said.contains("--git-credentials git.yml: the service starts elsewhere"),
        "{said}"
    );
    let (ok, said) = runix(
        &home,
        Some(TOKEN),
        &["server", "install", "--", "--peers", peers],
    );
    assert!(
        !ok && said.contains("peer 1 (eu): RUNIX_PEER_EU_TOKEN is not set"),
        "{said}"
    );

    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .args([
            "server",
            "install",
            "--listen",
            &listen,
            "--",
            "--artifact-retention",
            "7d",
            "--peers",
            peers,
        ])
        .env("HOME", &home)
        .env("RUNIX_PEER_EU_TOKEN", "a-token-of-the-peer")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env("RUNIX_TOKEN", TOKEN)
        .env("NO_COLOR", "1");
    match &postgres {
        Some(db) => command.env("RUNIX_DATABASE_URL", &db.url),
        None => command.env_remove("RUNIX_DATABASE_URL"),
    };
    let out = command.output().unwrap();
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("the server is installed"), "{said}");

    let (args, env) = service(&home, "server");
    let data = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/RUNIX")
    } else {
        home.join(".local/share/runix")
    };
    assert_eq!(
        args[1..],
        [
            "server",
            "--listen",
            &listen,
            "--data",
            data.to_str().unwrap(),
            "--artifact-retention",
            "7d",
            "--peers",
            peers
        ]
    );
    assert!(data.is_dir());
    assert_eq!(mode(&data), 0o700);
    assert!(
        env.iter().any(|(k, v)| k == "RUNIX_TOKEN" && v == TOKEN),
        "{env:?}"
    );
    assert!(
        env.iter()
            .any(|(k, v)| k == "RUNIX_PEER_EU_TOKEN" && v == "a-token-of-the-peer"),
        "{env:?}"
    );
    if let Some(db) = &postgres {
        assert!(
            env.iter()
                .any(|(k, v)| k == "RUNIX_DATABASE_URL" && *v == db.url),
            "{env:?}"
        );
    }
    let server = Child(
        Command::new(&args[0])
            .args(&args[1..])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env("HOME", &home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let http = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let answer = http
            .get(format!("http://{listen}/api/v1/agents"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call();
        if let Ok(r) = answer
            && r.status() == 200
        {
            break;
        }
        assert!(Instant::now() < deadline, "the server never answered");
        std::thread::sleep(Duration::from_millis(250));
    }
    // On its database: a server of RUNIX is connected to it.
    if let Some(db) = &postgres {
        let plan = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(runix_db::upgrade_plan(&db.url))
            .unwrap();
        assert!(plan.servers > 0, "{plan:?}");
        assert!(plan.pending.is_empty(), "{plan:?}");
    }

    // `runix server status` and `start`, the manager of the services stood in for by
    // a program that notes what it is asked, and says the service runs.
    let managers = home.join("managers");
    std::fs::create_dir_all(&managers).unwrap();
    for name in ["systemctl", "launchctl"] {
        let script = managers.join(name);
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"{name} $*\" >> \"{}\"\ncase \"$*\" in\n  *is-active*) echo active ;;\n  print*) echo \"  state = running\" ;;\nesac\nexit 0\n",
                home.join("managed.log").display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let managed = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(args)
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("RUNIX_TOKEN")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    managers.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr),
        )
    };
    let (ok, said) = managed(&["server", "status"]);
    assert!(ok, "{said}");
    let state = if cfg!(target_os = "macos") {
        "running"
    } else {
        "active"
    };
    for wanted in [
        "✓ installed".to_owned(),
        format!("✓ service         {state}"),
        format!("✓ address         http://{listen}"),
        "✓ api ".to_owned(),
        "✓ artifact store".to_owned(),
        "✓ no alert".to_owned(),
    ] {
        assert!(said.contains(&wanted), "{wanted}: {said}");
    }
    let (ok, said) = managed(&["server", "start"]);
    assert!(ok, "{said}");
    assert!(
        said.contains(&format!("the server is started: http://{listen}")),
        "{said}"
    );
    let log = std::fs::read_to_string(home.join("managed.log")).unwrap();
    if cfg!(target_os = "macos") {
        assert!(log.contains("launchctl print gui/"), "{log}");
        assert!(log.contains("launchctl bootstrap gui/"), "{log}");
    } else {
        assert!(
            log.contains("systemctl --user is-active runix-server.service"),
            "{log}"
        );
        assert!(
            log.contains("systemctl --user start runix-server.service"),
            "{log}"
        );
    }
    // The server down: said, and a failure.
    drop(server);
    let (ok, said) = managed(&["server", "status"]);
    assert!(!ok && said.contains("cannot reach"), "{said}");

    let (ok, said) = runix(&home, None, &["server", "uninstall"]);
    assert!(
        ok && said.contains("its folder and its database are kept"),
        "{said}"
    );
    let (ok, said) = managed(&["server", "status"]);
    assert!(
        !ok && said.contains("no server is installed here: runix server install"),
        "{said}"
    );
    let (ok, said) = managed(&["server", "start"]);
    assert!(
        !ok && said.contains("no server is installed here: runix server install"),
        "{said}"
    );
    assert!(
        !home
            .join(".config/systemd/user/runix-server.service")
            .exists()
    );
    assert!(!home.join(".config/runix/server.env").exists());
    assert!(
        !home
            .join("Library/LaunchAgents/org.runix.server.plist")
            .exists()
    );
    assert!(data.is_dir());
    let _ = std::fs::remove_dir_all(&home);
}

/// `runix agent start`, `runix agent stop` and `runix server stop` ask the manager of the
/// services (here a `systemctl` that notes what it is asked, first on the PATH) to start
/// and stop the service installed, and say what it answered when it refuses.
#[cfg(target_os = "linux")]
#[test]
fn an_installed_agent_is_started_and_stopped_by_its_manager() {
    use std::os::unix::fs::PermissionsExt;

    let home = folder("start-stop");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let asked = home.join("asked");
    let fake = bin.join("systemctl");
    // It notes each call; it refuses to stop when `refuse` is there.
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{asked}'\nif [ \"$2\" = stop ] && [ -e '{refuse}' ]; then echo 'Failed to stop runix-agent.service: Access denied' >&2; exit 1; fi\n",
            asked = asked.display(),
            refuse = home.join("refuse").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let runix = |token: Option<&str>, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
        command
            .args(args)
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("PATH", &path)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("RUNIX_TOKEN")
            .env("NO_COLOR", "1");
        if let Some(t) = token {
            command.env("RUNIX_TOKEN", t);
        }
        let out = command.output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr),
        )
    };
    let calls = || std::fs::read_to_string(&asked).unwrap_or_default();

    // Nothing installed: nothing asked.
    for (args, word) in [
        (&["agent", "start"][..], "agent"),
        (&["agent", "stop"][..], "agent"),
        (&["server", "stop"][..], "server"),
    ] {
        let (ok, said) = runix(None, args);
        assert!(
            !ok && said.contains(&format!(
                "no {word} is installed here: runix {word} install"
            )),
            "{args:?}: {said}"
        );
    }
    assert_eq!(calls(), "");

    let (ok, said) = runix(
        Some(TOKEN),
        &["agent", "install", "--server", "http://127.0.0.1:7878"],
    );
    assert!(ok, "{said}");
    let before = calls().lines().count();
    let (ok, said) = runix(None, &["agent", "start"]);
    assert!(ok && said.contains("the agent is started"), "{said}");
    let (ok, said) = runix(None, &["agent", "stop"]);
    assert!(ok && said.contains("the agent is stopped"), "{said}");
    let asked_now: Vec<String> = calls().lines().skip(before).map(str::to_owned).collect();
    assert_eq!(
        asked_now,
        [
            "--user start runix-agent.service",
            "--user stop runix-agent.service"
        ]
    );
    // Refused by its manager: said, and a failure.
    std::fs::write(home.join("refuse"), "").unwrap();
    let (ok, said) = runix(None, &["agent", "stop"]);
    assert!(
        !ok && said.contains("Failed to stop runix-agent.service: Access denied"),
        "{said}"
    );
    std::fs::remove_file(home.join("refuse")).unwrap();
    // Still installed: it stops, it is not removed.
    assert!(
        home.join(".config/systemd/user/runix-agent.service")
            .exists()
    );
    let (ok, said) = runix(None, &["agent", "uninstall"]);
    assert!(ok, "{said}");
    let _ = std::fs::remove_dir_all(&home);
}

/// On a real Mac, with the real launchd: installed and started, the agent is online as
/// what this Mac is, runs a job (held awake meanwhile), stops, starts again as the same
/// agent, and leaves nothing once uninstalled.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_runs_its_agent_as_a_service_of_launchd() {
    let run = |program: &str, args: &[&str]| {
        let out = Command::new(program).args(args).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        )
    };
    let service = format!("gui/{}/org.runix.agent", run("id", &["-u"]).1);
    let loaded = || run("launchctl", &["print", &service]).0;
    if loaded() {
        eprintln!("skipped: this Mac has an agent installed already, left alone");
        return;
    }
    let data = folder("launchd-data");
    let (_server, address) = server(&data, None);
    let machine = Machine::new("launchd-home", &address);
    // There in the home of any user of a Mac.
    std::fs::create_dir_all(machine.home.join("Library/Logs")).unwrap();
    let without_server = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(args)
            .env("HOME", &machine.home)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    /// Not left on this Mac, whatever fails.
    struct Installed(String);
    impl Drop for Installed {
        fn drop(&mut self) {
            let _ = Command::new("launchctl")
                .args(["bootout", &self.0])
                .output();
        }
    }
    let _installed = Installed(service.clone());

    machine.passes(
        Some(TOKEN),
        &["agent", "install", "--name", "my-mac", "--start"],
    );
    let online = |all: &[serde_json::Value]| all.iter().any(|a| a["online"] == true);
    let listed = agents(&address, online);
    let architecture = run("uname", &["-m"]).1;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["name"], "my-mac");
    assert_eq!(listed[0]["platform"], "macos");
    assert_eq!(listed[0]["architecture"], architecture.as_str());

    let app = repository(
        &machine.home,
        // Held awake once it has the job: at once, but not before its first step for sure.
        "jobs:\n  hello:\n    runner: macos\n    timeout: 2m\n    steps:\n      - run: uname -s\n      - run: until ps -axo args= | grep '[c]affeinate -i -w'; do sleep 0.2; done\n",
    );
    let submit = || {
        let out = machine
            .command(Some(TOKEN), &["pipeline", "submit", "--wait"])
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    submit();
    let log = machine.passes(Some(TOKEN), &["pipeline", "logs", "1"]);
    assert!(log.contains("Darwin"), "{log}");

    let until = |what: &str, wanted: bool| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while loaded() != wanted {
            assert!(Instant::now() < deadline, "never {what}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    without_server(&["agent", "stop"]);
    until("stopped", false);
    without_server(&["agent", "start"]);
    until("started", true);
    submit();
    let listed = agents(&address, online);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["id"], "agent-1");

    without_server(&["agent", "uninstall"]);
    until("uninstalled", false);
    let left: Vec<_> = std::fs::read_dir(machine.home.join("Library/LaunchAgents"))
        .unwrap()
        .collect();
    assert!(left.is_empty(), "{left:?}");
    let _ = std::fs::remove_dir_all(&machine.home);
    let _ = std::fs::remove_dir_all(&data);
}

/// The name of the server behind a firewall: it resolves nowhere, only its proxy knows it.
const BEHIND: &str = "ci.runix.invalid";

/// The proxy of a firewall, on this machine: it speaks CONNECT and SOCKS 5, reaches `to`
/// under the name [`BEHIND`] and nothing else, and says what it was asked for.
fn firewall(to: &str) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let (to, said) = (to.to_owned(), asked.clone());
    let one = move |mut near: TcpStream| -> std::io::Result<()> {
        let mut first = [0; 1];
        near.read_exact(&mut first)?;
        let (target, accepted): (String, &[u8]) = if first == [5] {
            // SOCKS 5: how to sign in (nobody asked to), then a host by its name.
            let mut byte = [0; 1];
            near.read_exact(&mut byte)?;
            near.read_exact(&mut vec![0; byte[0] as usize])?;
            near.write_all(&[5, 0])?;
            let mut request = [0; 5];
            near.read_exact(&mut request)?;
            // By an address, it was resolved before the proxy: never here.
            assert_eq!(request[..4], [5, 1, 0, 3], "not a host by its name");
            let mut name = vec![0; request[4] as usize + 2];
            near.read_exact(&mut name)?;
            let at = name.split_off(request[4] as usize);
            let port = u16::from_be_bytes([at[0], at[1]]);
            (
                format!("socks {}:{port}", String::from_utf8_lossy(&name)),
                &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0],
            )
        } else {
            let mut head = first.to_vec();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0; 1];
                near.read_exact(&mut byte)?;
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let mut words = head.split_whitespace();
            (
                format!(
                    "{} {}",
                    words.next().unwrap_or_default(),
                    words.next().unwrap_or_default()
                ),
                b"HTTP/1.1 200 Connected\r\n\r\n",
            )
        };
        said.lock().unwrap().push(target.clone());
        let wanted = format!("{BEHIND}:443");
        if !["CONNECT", "socks"]
            .iter()
            .any(|how| target == format!("{how} {wanted}"))
        {
            return Ok(());
        }
        let far = TcpStream::connect(&to)?;
        near.write_all(accepted)?;
        for (mut from, mut into) in [
            (near.try_clone()?, far.try_clone()?),
            (far.try_clone()?, near.try_clone()?),
        ] {
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut from, &mut into);
                let _ = into.shutdown(Shutdown::Write);
            });
        }
        Ok(())
    };
    let one = Arc::new(one);
    std::thread::spawn(move || {
        for near in listener.incoming().flatten() {
            let one = one.clone();
            std::thread::spawn(move || one(near));
        }
    });
    (port, asked)
}

/// An authority, and the certificates it signs, as files of `dir`: for the server, and for
/// an agent.
fn certificates(dir: &Path) {
    let write = |name: &str, text: String| std::fs::write(dir.join(name), text).unwrap();
    let authority = rcgen::KeyPair::generate().unwrap();
    let mut root = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    root.distinguished_name
        .push(rcgen::DnType::CommonName, "RUNIX firewall authority");
    write("ca.pem", root.self_signed(&authority).unwrap().pem());
    let issuer = rcgen::Issuer::from_params(&root, &authority);
    for (file, names, usage) in [
        (
            "server",
            vec!["127.0.0.1".to_owned(), BEHIND.to_owned()],
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
        ),
        (
            "agent",
            Vec::new(),
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        ),
    ] {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(names).unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, file);
        params.extended_key_usages = vec![usage];
        let signed = params.signed_by(&key, &issuer).unwrap();
        write(&format!("{file}.pem"), signed.pem());
        write(&format!("{file}.key"), key.serialize_pem());
    }
}

/// The TCP ports the process `pid` listens on.
#[cfg(target_os = "linux")]
fn listening(pid: u32) -> Vec<String> {
    let open = format!("/proc/{pid}/fd");
    // An agent closes itself to the other programs of its user: only root reads what it
    // has open.
    let open: Vec<String> = match std::fs::read_dir(&open) {
        Ok(all) => all
            .flatten()
            .filter_map(|fd| {
                std::fs::read_link(fd.path())
                    .ok()?
                    .to_str()
                    .map(str::to_owned)
            })
            .collect(),
        Err(e) => {
            let out = Command::new("sudo")
                .args(["-n", "find", &open, "-type", "l", "-printf", "%l\\n"])
                .output()
                .unwrap_or_else(|sudo| panic!("{open}: {e}; sudo: {sudo}"));
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{open}: {e}; {said}");
            let links = String::from_utf8_lossy(&out.stdout);
            links.lines().map(str::to_owned).collect()
        }
    };
    assert!(!open.is_empty(), "nothing open in {pid}");
    let mine: Vec<&str> = open
        .iter()
        .filter_map(|to| to.strip_prefix("socket:[")?.strip_suffix(']'))
        .collect();
    // It is in the network of this test.
    ["/proc/self/net/tcp", "/proc/self/net/tcp6"]
        .iter()
        .flat_map(|table| {
            std::fs::read_to_string(table)
                .unwrap_or_default()
                .lines()
                .skip(1)
                .map(|l| l.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
                // In LISTEN, and its own.
                .filter(|l| l.len() > 9 && l[3] == "0A" && mine.contains(&&*l[9]))
                .map(|l| l[1].clone())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Behind a firewall that lets machines out by a proxy only, to a server that asks for
/// the certificates of its agents: installed from a shell that knows the way, the service
/// knows it too, by nothing but its own files, and nothing listens on the machine.
#[test]
fn an_agent_behind_a_firewall_reaches_its_server_by_the_proxy_alone() {
    // As the command finds it from there (the temporary folder of a Mac is a link).
    let data = folder("firewall-data").canonicalize().unwrap();
    certificates(&data);
    let mut server = Command::new(env!("CARGO_BIN_EXE_runix"));
    let mut server = Child(
        server
            .args(["server", "--listen", "127.0.0.1:0"])
            .args(["--tls-cert", "server.pem", "--tls-key", "server.key"])
            .args(["--agent-ca", "ca.pem", "--data", "kept"])
            .current_dir(&data)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env_remove("RUNIX_DATABASE_URL")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    let mut first = String::new();
    output.read_line(&mut first).unwrap();
    std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("https://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let (port, asked) = firewall(address.trim_start_matches("https://"));

    let ways = [
        ("HTTPS_PROXY", format!("http://127.0.0.1:{port}"), "CONNECT"),
        ("ALL_PROXY", format!("socks5h://127.0.0.1:{port}"), "socks"),
    ];
    for (i, (variable, proxy, how)) in ways.into_iter().enumerate() {
        let mut machine = Machine::new(&format!("firewall-{i}"), &format!("https://{BEHIND}"));
        // Not the proxies nor the authorities of who runs the tests.
        let ours = |command: &mut Command| {
            for name in [
                "HTTPS_PROXY",
                "HTTP_PROXY",
                "ALL_PROXY",
                "NO_PROXY",
                "https_proxy",
                "http_proxy",
                "all_proxy",
                "no_proxy",
            ]
            .iter()
            .chain(runix_sandbox::AUTHORITIES)
            {
                command.env_remove(name);
            }
            command.current_dir(&data).env("RUNIX_TLS_CA", "ca.pem");
        };
        // A code: it registers as it is installed, by the proxy already.
        let mut invite = Command::new(env!("CARGO_BIN_EXE_runix"));
        ours(&mut invite);
        let made = invite
            .args(["invite", "create", "--role", "runner", "--server", &address])
            .env("HOME", &machine.home)
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let code = String::from_utf8(made.stdout).unwrap().trim().to_owned();
        let name = format!("inside-{i}");
        let mut install = machine.command(Some(&code), &["agent", "install", "--name", &name]);
        ours(&mut install);
        let out = install
            .env(variable, &proxy)
            .env("RUNIX_TLS_CERT", "agent.pem")
            .env("RUNIX_TLS_KEY", "agent.key")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        // Its names, never what they hold: the address of a proxy may have a password.
        assert!(
            said.contains(&format!(
                "{variable}, RUNIX_TLS_CA, RUNIX_TLS_CERT, RUNIX_TLS_KEY in "
            )) && !said.contains(&proxy),
            "{said}"
        );
        let (_, env) = service(&machine.home, "agent");
        for (kept, value) in [
            (variable, proxy.clone()),
            ("RUNIX_TLS_CA", data.join("ca.pem").display().to_string()),
            (
                "RUNIX_TLS_KEY",
                data.join("agent.key").display().to_string(),
            ),
        ] {
            assert!(
                env.iter().any(|(k, v)| k == kept && *v == value),
                "{kept}={value}: {env:?}"
            );
        }

        let running = Child(machine.service().spawn().unwrap());
        let app = repository(
            &machine.home,
            &format!(
                "jobs:\n  build:\n    runner: {}\n    steps:\n      - run: echo made by {name} > made.txt\n      - artifact: {{ upload: made.txt, name: made }}\n",
                std::env::consts::OS
            ),
        );
        // From outside of the firewall.
        machine.server = address.clone();
        let outside = |args: &[&str], dir: &Path| {
            let mut command = machine.command(Some(TOKEN), args);
            ours(&mut command);
            let out = command
                .env("RUNIX_TLS_CA", data.join("ca.pem"))
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        outside(&["pipeline", "submit", "--wait"], &app);
        #[cfg(target_os = "linux")]
        {
            // The server does, which shows that it would be seen.
            assert_eq!(listening(server.0.id()).len(), 1);
            assert_eq!(listening(running.0.id()), Vec::<String>::new());
        }
        let pipeline = (i + 1).to_string();
        let got = machine.home.join("got");
        std::fs::create_dir_all(&got).unwrap();
        outside(
            &[
                "artifacts",
                "download",
                "--pipeline",
                &pipeline,
                "--job",
                "build",
            ],
            &got,
        );
        let made = std::fs::read_dir(got.join("made")).unwrap().next();
        let made = std::fs::read_to_string(made.unwrap().unwrap().path()).unwrap();
        assert_eq!(made, format!("made by {name}\n"));
        // What happens on the server, over a WebSocket, by the same way.
        let mut events = Command::new(env!("CARGO_BIN_EXE_runix"));
        ours(&mut events);
        let out = events
            .args(["events", "--pipeline", &pipeline])
            .args(["--server", &format!("https://{BEHIND}")])
            .env("HOME", &machine.home)
            .env("RUNIX_TOKEN", TOKEN)
            .env(variable, &proxy)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("passed"), "{out:?}");
        drop(running);
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        assert!(!asked.is_empty());
        assert!(
            asked.iter().all(|a| *a == format!("{how} {BEHIND}:443")),
            "{asked:?}"
        );
        let _ = std::fs::remove_dir_all(&machine.home);
    }

    // A wrong file is said as it is installed, not in the log of its service.
    let machine = Machine::new("firewall-wrong", &format!("https://{BEHIND}"));
    let out = machine
        .command(Some(TOKEN), &["agent", "install"])
        .env("RUNIX_TLS_CA", "nowhere.pem")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !out.status.success() && said.contains("RUNIX_TLS_CA nowhere.pem"),
        "{said}"
    );
    // Without TLS, elsewhere than on this machine: installed, and told what it means.
    let machine = Machine::new("firewall-clear", "http://ci.runix.invalid:7878");
    let said = machine.passes(Some(TOKEN), &["agent", "install"]);
    assert!(
        said.contains("http://ci.runix.invalid:7878: not encrypted"),
        "{said}"
    );
    for name in ["firewall-wrong", "firewall-clear", "firewall-data"] {
        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("runix-install-{name}-{}", std::process::id())),
        );
    }
}

/// A machine that has nothing yet takes `runix` from its server and becomes one of its
/// agents, in one command; what is not what the server announced is not put there.
#[test]
fn a_machine_takes_runix_from_its_server_and_becomes_an_agent() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let data = folder("give-data");
    let (_server, url) = server(&data, None);
    let home = folder("give-home");
    let bin = home.join("bin");
    std::fs::create_dir_all(home.join("tmp")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let tool = |name: &str, text: &str| {
        std::fs::write(bin.join(name), format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // The manager of the services only notes what it is asked; the user is not root.
    let asked = home.join("asked");
    for name in ["systemctl", "launchctl"] {
        tool(name, &format!("echo \"$@\" >> '{}'", asked.display()));
    }
    tool("id", "echo 1000");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let sh = |script: &str, token: Option<&str>, args: &[&str]| {
        let mut command = Command::new("sh");
        command
            .args(["-s", "--"])
            .args(args)
            .env("HOME", &home)
            .env("TMPDIR", home.join("tmp"))
            .env("PATH", &path)
            .env("NO_COLOR", "1")
            .env_remove("RUNIX_TOKEN")
            .env_remove("RUNIX_INSTALL_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(token) = token {
            command.env("RUNIX_TOKEN", token);
        }
        let mut child = command.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        // One that stops early does not read it whole.
        let _ = input.write_all(script.as_bytes());
        drop(input);
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), said)
    };
    let curl = |path: &str| {
        let out = Command::new("curl")
            .args(["-fsS", "--noproxy", "*"])
            .arg(format!("{url}{path}"))
            .output()
            .unwrap();
        (out.status.success(), out.stdout)
    };
    let (ok, script) = curl("/install");
    assert!(ok);
    let script = String::from_utf8(script).unwrap();
    let installed = home.join(".local/bin/runix");
    let alone = |dir: &Path| {
        let names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["runix"], "nothing else is left there");
    };

    // Cut on its way, it does nothing.
    let cut = &script[..script.rfind("\nmain ").unwrap() + 1];
    assert!(sh(cut, Some(TOKEN), &[]).0);
    assert!(!home.join(".local").exists());

    // The command alone: the very program the server runs.
    let (ok, said) = sh(&script, None, &[]);
    assert!(ok, "{said}");
    assert!(said.contains("✓ runix ") && said.contains("is not in the PATH"));
    assert!(said.contains(&format!("agent install --server {url} --start")));
    let same =
        |a: &Path| std::fs::read(a).unwrap() == std::fs::read(env!("CARGO_BIN_EXE_runix")).unwrap();
    assert!(same(&installed));
    alone(&home.join(".local/bin"));
    assert!(!asked.exists());

    // Not the one announced: refused, and what was there stays.
    let own = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let at = script.find(&format!("{own}) sum=")).unwrap() + own.len() + 6;
    let sum = &script[at..at + 64];
    let (ok, said) = sh(&script.replace(sum, &"0".repeat(64)), None, &[]);
    assert!(
        !ok && said.contains("is not the one the server announced"),
        "{said}"
    );
    assert!(same(&installed));
    alone(&home.join(".local/bin"));

    // With `wget` when there is no `curl`; and with a code: an agent, its service, no
    // token kept.
    let (ok, code) = runix(
        &home,
        Some(TOKEN),
        &["invite", "create", "--role", "runner", "--server", &url],
    );
    assert!(
        ok && code.contains(&format!("curl -fsSL {url}/install | RUNIX_TOKEN=… sh")),
        "{code}"
    );
    let code = code
        .split_whitespace()
        .find(|w| w.starts_with("rnxi_"))
        .unwrap()
        .to_owned();
    let without = script.replace("command -v curl", "command -v no-such-curl");
    let (ok, said) = sh(
        &without,
        Some(&code),
        &["--name", "new-one", "--capacity", "3"],
    );
    assert!(ok, "{said}");
    let (ok, list) = runix(&home, Some(TOKEN), &["agent", "list", "--server", &url]);
    assert!(ok && list.contains("new-one"), "{list}");
    assert!(std::fs::read_to_string(&asked).unwrap().contains("runix"));

    // Root on Linux: a service of the system. The program here only notes its arguments.
    if cfg!(target_os = "linux") {
        let fake = home.join("fake");
        let noted = home.join("noted");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$@\" >> '{}'\n", noted.display()),
        )
        .unwrap();
        tool("id", "echo 0");
        tool(
            "curl",
            &format!(
                "while [ \"$1\" != -o ]; do shift; done; cp '{}' \"$2\"",
                fake.display()
            ),
        );
        let out = Command::new("sha256sum").arg(&fake).output().unwrap();
        let fakes = String::from_utf8(out.stdout).unwrap()[..64].to_owned();
        let into = home.join("root bin");
        let script = script.replace(sum, &fakes).replace(
            "main \"$@\"",
            &format!("RUNIX_INSTALL_DIR='{}'\nmain \"$@\"", into.display()),
        );
        for args in [&["--name", "a b"][..], &["--system"][..]] {
            let (ok, said) = sh(&script, Some("t"), args);
            assert!(ok, "{said}");
        }
        alone(&into);
        assert_eq!(
            std::fs::read_to_string(&noted).unwrap(),
            format!(
                "--version\nagent install --server {url} --start --system --name a b\n--version\nagent install --server {url} --start --system\n"
            )
        );
    }

    // A system the server has no program for, until one is put there.
    tool("uname", "[ \"$1\" = -s ] && echo Linux || echo riscv64");
    let (ok, said) = sh(&script, None, &[]);
    assert!(
        !ok && said.contains("no runix for linux-riscv64") && said.contains(&own),
        "{said}"
    );
    assert!(!curl("/install/runix-linux-riscv64").0);
    std::fs::create_dir_all(data.join("programs")).unwrap();
    std::fs::write(data.join("programs/runix-linux-riscv64"), "a program").unwrap();
    std::fs::write(data.join("programs/notes.txt"), "not one").unwrap();
    assert_eq!(curl("/install/runix-linux-riscv64").1, b"a program");
    assert!(!curl("/install/notes.txt").0 && !curl("/install/..%2Fsecrets.key").0);
    let now = String::from_utf8(curl("/install").1).unwrap();
    assert!(now.contains("linux-riscv64) sum=") && !now.contains("notes"));

    // One for the system of the server is given rather than its own.
    let other = data.join(format!("programs/runix-{own}"));
    std::fs::write(&other, "one that runs anywhere").unwrap();
    assert_eq!(
        curl(&format!("/install/runix-{own}")).1,
        b"one that runs anywhere"
    );
    std::fs::remove_file(&other).unwrap();

    // The script of Windows: its programs, where it is asked, and nothing before its end
    // (tests/windows_service.rs runs it on a real one).
    std::fs::write(data.join("programs/runix-windows-x86_64.exe"), "a program").unwrap();
    let (ok, script) = curl("/install.ps1");
    let script = String::from_utf8(script).unwrap();
    let sum = runix_artifacts::sha256_of_bytes(b"a program");
    assert!(ok && script.contains(&format!("'windows-x86_64' = '{sum}'")));
    assert!(script.contains(&format!("$server = '{url}'")) && script.ends_with("\n} @args\n"));
    assert!(script.is_ascii() && !script.contains("@SUMS@") && !script.contains("@HAS@"));
}
