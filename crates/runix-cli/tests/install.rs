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
    assert!(ok, "{said}");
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
            .env("PATH", &path)
            .env_remove("XDG_CONFIG_HOME")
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
