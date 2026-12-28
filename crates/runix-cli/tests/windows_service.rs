//! A Windows machine becomes an agent of its server in one command, for real: the script
//! of the server puts `runix` on it, the agent is a service of Windows under an account of
//! its own, runs the jobs, comes back when it is killed, and stops, starts and leaves when
//! it is asked. Then the server, as a service too.
//!
//! It makes services on the machine it runs on: as administrator, where RUNIX has none.
#![cfg(windows)]

use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, AgentView, JobState, PipelineView, Source, Submit, Submitted, Task,
};

const TOKEN: &str = "windows-service-token-0123456789";

/// What `command` said, and whether it passed.
fn said(command: &mut Command) -> (bool, String) {
    let out = command
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    println!("{command:?}\n{said}");
    (out.status.success(), said)
}

fn passes(command: &mut Command) -> String {
    let (ok, said) = said(command);
    assert!(ok, "{command:?}: {said}");
    said
}

fn powershell(script: &str) -> Command {
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        script,
    ]);
    // With its own modules, whatever started the test.
    command.env_remove("RUNIX_TOKEN").env_remove("PSModulePath");
    command
}

/// The same, as started from a PowerShell 7: it is told of the modules of that one.
fn from_powershell_7(script: &str) -> Command {
    let folder = std::env::var("ProgramFiles").unwrap() + "\\PowerShell\\7\\Modules";
    let system = std::env::var("SystemRoot").unwrap();
    let own = format!("{system}\\System32\\WindowsPowerShell\\v1.0\\Modules");
    let mut command = powershell(script);
    command.env("PSModulePath", format!("{folder};{own}"));
    command
}

fn until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(started.elapsed() < Duration::from_secs(90), "never: {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(server: &str, path: &str) -> String {
    http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

/// The agent of this machine, once it is online, or no more.
fn agent(server: &str, online: bool) -> AgentView {
    until("the agent", || {
        let listed: Vec<AgentView> = serde_json::from_str(&get(server, protocol::AGENTS)).unwrap();
        assert!(listed.len() < 2, "{listed:?}");
        listed.into_iter().find(|a| a.online == online)
    })
}

/// What GitHub Actions says of what it tests: the account of the service clones that very
/// commit, over the network, as it would any.
fn said_by_ci(name: &str) -> String {
    std::env::var(format!("GITHUB_{name}"))
        .unwrap_or_else(|_| panic!("GITHUB_{name}: this test is for a job of GitHub Actions"))
}

/// Runs a workflow and gives the log of each of its jobs, with whether it passed.
fn runs(server: &str, workflow: &str) -> Vec<(bool, String)> {
    let mut answer = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.to_owned(),
            source: Source {
                repository: format!(
                    "{}/{}.git",
                    said_by_ci("SERVER_URL"),
                    said_by_ci("REPOSITORY")
                ),
                revision: said_by_ci("SHA"),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    let said = answer.body_mut().read_to_string().unwrap();
    let submitted: Submitted = serde_json::from_str(&said).unwrap_or_else(|_| panic!("{said}"));
    let pipeline = submitted.pipeline;
    let view = until("the jobs", || {
        let view: PipelineView =
            serde_json::from_str(&get(server, &protocol::pipeline(pipeline))).unwrap();
        view.jobs
            .iter()
            .all(|j| matches!(j.state, JobState::Done(_)))
            .then_some(view)
    });
    view.jobs
        .iter()
        .enumerate()
        .map(|(job, j)| {
            let log = get(server, &protocol::log(Task { pipeline, job }));
            println!("{}: {:?}\n{log}", j.id, j.state);
            let passed = j.state == JobState::Done(runix_executor::Status::Passed);
            (passed, log)
        })
        .collect()
}

/// Who may open a file, as Windows says it.
fn access(path: &Path) -> String {
    passes(Command::new("icacls").arg(path))
}

#[test]
fn a_windows_machine_is_an_agent_in_one_command_then_a_server() {
    let own = PathBuf::from(std::env::var("ProgramData").unwrap()).join("RUNIX");
    assert!(
        !own.exists(),
        "{} is there: this test is for a machine without RUNIX",
        own.display()
    );
    let folder = std::env::temp_dir().join(format!("runix-service-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let bin = folder.join("bin");
    let installed = bin.join("runix.exe");

    // Its server.
    let mut serving = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["server", "--listen", "127.0.0.1:0", "--data"])
        .arg(folder.join("data"))
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .env_remove("RUNIX_DATABASE_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut output = std::io::BufReader::new(serving.stdout.take().unwrap());
    let mut first = String::new();
    output.read_line(&mut first).unwrap();
    std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
    let server = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();

    // The command alone, for whoever has no token: the very program of the server.
    let script = format!("irm {server}/install.ps1 | iex");
    let text = passes(from_powershell_7(&script).env("RUNIX_INSTALL_DIR", &bin));
    assert!(text.contains("is not in the PATH"), "{text}");
    assert!(
        text.contains(&format!("agent install --server {server} --start")),
        "{text}"
    );
    let same = || {
        std::fs::read(&installed).unwrap() == std::fs::read(env!("CARGO_BIN_EXE_runix")).unwrap()
    };
    assert!(same());
    assert!(!own.exists());
    let runix = |args: &[&str]| {
        let mut command = Command::new(&installed);
        command.args(args).env_remove("RUNIX_TOKEN");
        command
    };

    // Not the one announced: refused, and what was there stays.
    let (ok, text) = said(
        powershell(&format!(
            "$text = irm {server}/install.ps1; iex ($text -replace \"'[0-9a-f]{{64}}'\", \"'0'\")"
        ))
        .env("RUNIX_INSTALL_DIR", &bin),
    );
    assert!(
        !ok && text.contains("is not the one the server"),
        "{ok}: {text}"
    );
    assert!(same());

    // With the code of an invitation, and options: an agent, online, no token kept.
    let code = passes(
        runix(&["invite", "create", "--role", "runner", "--server", &server])
            .env("RUNIX_TOKEN", TOKEN),
    );
    assert!(
        code.contains(&format!("irm {server}/install.ps1 | iex")),
        "{code}"
    );
    let code = code
        .split_whitespace()
        .find(|w| w.starts_with("rnxi_"))
        .unwrap()
        .to_owned();
    let with = format!(
        "& ([scriptblock]::Create((irm {server}/install.ps1))) --name win-one --capacity 2 --tags fast,near"
    );
    let text = passes(
        powershell(&with)
            .env("RUNIX_INSTALL_DIR", &bin)
            .env("RUNIX_TOKEN", &code),
    );
    assert!(text.contains("no token is kept"), "{text}");
    let first = agent(&server, true);
    assert_eq!((first.name.as_str(), first.capacity), ("win-one", 2));
    assert_eq!(first.platform, "windows");
    assert_eq!(first.tags, ["fast", "near"]);

    // What it keeps is its own and the administrators'.
    let definition = own.join("agent").join("service.json");
    let kept = std::fs::read_to_string(&definition).unwrap();
    assert!(!kept.contains("RUNIX_TOKEN") && !kept.contains(&code));
    for path in [
        &own,
        &own.join("agent"),
        &own.join("agent/work"),
        &definition,
    ] {
        let access = access(path);
        for everyone in ["Users:", "Everyone:", "Authenticated Users:"] {
            assert!(!access.contains(everyone), "{access}");
        }
    }

    // Its jobs run under its account, in PowerShell and in `cmd`; one without network is
    // kept from it there too.
    let host = server.strip_prefix("http://").unwrap();
    let logs = runs(
        &server,
        &format!(
            r#"jobs:
  who:
    runner: windows
    steps:
      - run: |
          whoami
          Set-Content -Path made.txt -Value made-in-workspace
          Get-Content made.txt
      - run: curl.exe -s -m 10 http://{host}/health
  batch:
    runner: windows
    shell: cmd
    steps:
      - run: echo job %RUNIX_JOB%
  offline:
    runner: windows
    resources:
      network: none
    steps:
      - run: |
          Set-Content -Path made.txt -Value made-offline
          Get-Content made.txt
      - run: curl.exe -s -m 10 http://{host}/health
"#
        ),
    );
    let (who, batch, offline) = (&logs[0], &logs[1], &logs[2]);
    assert!(
        who.0 && who.1.contains("nt service\\runix-agent"),
        "{}",
        who.1
    );
    assert!(who.1.contains("made-in-workspace"), "{}", who.1);
    assert!(batch.0 && batch.1.contains("job batch"), "{}", batch.1);
    assert!(
        !offline.0 && offline.1.contains("made-offline"),
        "{}",
        offline.1
    );

    // Killed, it is started again, the same agent.
    let ours = |which: &str| {
        format!(
            "Get-CimInstance Win32_Process -Filter \"Name='runix.exe'\" | Where-Object {{ $_.CommandLine -like '*{which}*' }}"
        )
    };
    let kill = format!(
        "{} | ForEach-Object {{ Stop-Process -Force -Id $_.ProcessId; 'killed' }}",
        ours("agent*run*--name*win-one")
    );
    assert!(passes(&mut powershell(&kill)).contains("killed"));
    let log = own.join("agent").join("log").join("agent.log");
    until("started again", || {
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("started again in 5 s")
            .then_some(())
    });
    let again = runs(
        &server,
        "jobs:\n  again:\n    runner: windows\n    steps:\n      - run: Write-Output still-here\n",
    );
    assert!(again[0].0, "{}", again[0].1);
    assert_eq!(agent(&server, true).id, first.id);

    // Put there again while it runs, as after an upgrade of the server.
    passes(from_powershell_7(&script).env("RUNIX_INSTALL_DIR", &bin));
    assert!(same());

    // Stopped, all of it, then started.
    passes(&mut runix(&["agent", "stop"]));
    let text = passes(&mut powershell(&format!(
        "@({}).Count",
        ours("agent*run*--name*win-one")
    )));
    assert_eq!(text.trim(), "0");
    passes(&mut runix(&["agent", "stop"]));
    assert_eq!(agent(&server, false).id, first.id);
    passes(&mut runix(&["agent", "start"]));
    assert_eq!(agent(&server, true).id, first.id);

    // Installed again without a token, with another name: the same agent, started again.
    let text = passes(&mut runix(&[
        "agent", "install", "--server", &server, "--start",
    ]));
    assert!(text.contains("registered with"), "{text}");
    assert_eq!(agent(&server, true).id, first.id);

    // It leaves; its folder stays, with its identity.
    let text = passes(&mut runix(&["agent", "uninstall"]));
    assert!(text.contains("the agent is uninstalled"), "{text}");
    let (there, _) = said(Command::new("sc.exe").args(["query", "runix-agent"]));
    assert!(!there);
    assert!(!definition.exists());
    assert!(own.join("agent/work").join(runix_runner::IDENTITY).exists());
    let (ok, text) = said(&mut runix(&["agent", "start"]));
    assert!(!ok && text.contains("no agent is installed here"), "{text}");

    // The server, as a service: it answers, and leaves its folder.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    passes(
        runix(&["server", "install", "--listen", &listen, "--start"])
            .env("RUNIX_TOKEN", TOKEN)
            .env_remove("RUNIX_DATABASE_URL"),
    );
    let address = format!("http://{listen}");
    until("the server", || {
        http().get(format!("{address}/health")).call().ok()
    });
    let text = passes(&mut runix(&["server", "status"]));
    assert!(
        text.contains("running") && text.contains(&address),
        "{text}"
    );
    passes(&mut runix(&["server", "uninstall"]));
    assert!(http().get(format!("{address}/health")).call().is_err());
    assert!(own.join("server").join("work").exists());

    let _ = serving.kill();
    let _ = serving.wait();
    let _ = std::fs::remove_dir_all(&own);
    let _ = std::fs::remove_dir_all(&folder);
}
