//! The most the owner of a machine gives a job (`runix agent run --job-memory`…), with
//! the real server and a real agent: a job that limits nothing is held to it all the
//! same, one that asks for more waits for another machine and says why.
#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "cli-most-token-0123456789";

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

/// A home, and a project in git with `workflow`.
fn project(name: &str, workflow: &str) -> (Folder, PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("runix-most-{name}-{}", std::process::id()));
    let dir = Folder(dir);
    let _ = std::fs::remove_dir_all(&dir.0);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(app.join(".runix/pipeline.yml"), workflow).unwrap();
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

/// A server, and its address.
fn server(home: &Path, data: &Path) -> (Running, String) {
    let mut server = Running(
        runix(home)
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(data)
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
        .find(|word| word.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    (server, address)
}

/// The jobs of a pipeline, once those named are done.
fn jobs_done(address: &str, pipeline: u32, ids: &[&str]) -> Vec<serde_json::Value> {
    let started = Instant::now();
    loop {
        let body = ureq::get(format!("{address}/api/v1/pipelines/{pipeline}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
        let pipeline: serde_json::Value = serde_json::from_str(&body).unwrap();
        let jobs = pipeline["jobs"].as_array().unwrap().clone();
        let over = |id: &&str| {
            jobs.iter()
                .any(|job| job["id"] == **id && job["state"]["state"] == "done")
        };
        if ids.iter().all(over) {
            return jobs;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{pipeline}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn a_job_gets_no_more_than_the_owner_of_the_machine_gives() {
    let (dir, home, app) = project(
        "run",
        r#"jobs:
  greedy:
    runner: linux
    steps:
      - run: 'head -c 300000000 /dev/zero | tail > /dev/null'
      - run: echo "it had them"
  sober:
    runner: linux
    steps:
      - run: 'head -c 3000 /dev/zero | tail | wc -c'
  bigger:
    runner: linux
    resources: { memory: 512MB }
    steps:
      - run: echo here
"#,
    );
    let (_server, address) = server(&home, &dir.0.join("data"));
    // A size that is not one is refused before anything starts.
    let refused = runix(&home)
        .args(["agent", "run", "--job-memory", "much", "--server", &address])
        .arg("--work")
        .arg(dir.0.join("work"))
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(why.contains("--job-memory: `much` is not a size"), "{why}");

    let _agent = Running(
        runix(&home)
            .args(["agent", "run", "--name", "box", "--job-memory", "128MB"])
            .args(["--server", &address, "--work"])
            .arg(dir.0.join("work"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &address])
            .current_dir(&app),
    );
    let jobs = jobs_done(&address, 1, &["greedy", "sober"]);
    let log = done(
        runix(&home)
            .args(["pipeline", "logs", "1", "--server", &address])
            .current_dir(&dir.0),
    );
    let job = |id: &str| jobs.iter().find(|job| job["id"] == id).unwrap();
    assert_eq!(job("sober")["state"]["detail"], "Passed", "{log}");
    assert_ne!(job("greedy")["state"]["detail"], "Passed", "{log}");
    assert!(!log.contains("out | it had them"), "{log}");
    assert!(log.contains("lack of memory"), "{log}");
    // Never given to that machine, and why.
    let waits = job("bigger").to_string();
    assert!(
        waits.contains(": a job gets 128 MB of memory at most there, this one asks for 512 MB"),
        "{waits}"
    );
}

/// The limits given when a machine is registered hold the jobs of `runix agent run`, run
/// as its registration says: without a token, nor these limits. With a token, what it is
/// told then is all there is.
#[test]
fn the_limits_of_a_registration_hold_the_agent_run_after_it() {
    let (dir, home, app) = project(
        "register",
        "jobs:\n  greedy:\n    runner: linux\n    steps:\n      - run: 'head -c 300000000 /dev/zero | tail > /dev/null'\n      - run: echo \"it had them\"\n",
    );
    let (_server, address) = server(&home, &dir.0.join("data"));
    let work = dir.0.join("work");
    let registered = done(
        runix(&home)
            .args(["agent", "register", "--server", &address, "--work"])
            .arg(&work)
            .args(["--job-memory", "128MB", "--job-cpus", "1"]),
    );
    assert!(
        registered.contains("a job gets 1 CPU, 128MB of memory at most"),
        "{registered}"
    );
    let hint = registered
        .lines()
        .find_map(|l| l.trim().strip_suffix(" needs no token now"))
        .unwrap_or_else(|| panic!("{registered}"));
    let words: Vec<&str> = hint.split(' ').collect();
    assert_eq!(words[0], "runix", "{hint}");

    let submit = || {
        done(
            runix(&home)
                .args(["pipeline", "submit", "--server", &address])
                .current_dir(&app),
        )
    };
    // `more` beside the command printed, with the token or not; what the agent said.
    let run = |pipeline: u32, more: &[&str], token: bool| {
        let mut agent = runix(&home);
        if !token {
            agent.env_remove("RUNIX_TOKEN");
        }
        let said = dir.0.join(format!("agent-{pipeline}.log"));
        let agent = Running(
            agent
                .args(&words[1..])
                .args(more)
                .stdout(std::fs::File::create(&said).unwrap())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        submit();
        let jobs = jobs_done(&address, pipeline, &["greedy"]);
        drop(agent);
        let log = done(
            runix(&home)
                .args(["pipeline", "logs", &pipeline.to_string()])
                .args(["--server", &address])
                .current_dir(&dir.0),
        );
        let passed = jobs[0]["state"]["detail"] == "Passed";
        (passed, log, std::fs::read_to_string(said).unwrap())
    };

    let (passed, log, said) = run(1, &[], false);
    assert!(!passed && log.contains("lack of memory"), "{log}");
    assert!(
        said.contains("a job gets 1 CPU, 128MB of memory at most, as this machine was registered"),
        "{said}"
    );
    assert!(said.contains("resumed as agent-1"), "{said}");
    assert!(!said.contains("this machine changed"), "{said}");

    // One given now is taken for its own, the other stays.
    let (passed, log, said) = run(2, &["--job-memory", "1GB"], false);
    assert!(passed && log.contains("it had them"), "{log}");
    assert!(
        said.contains("a job gets 1 CPU, 1GB of memory at most"),
        "{said}"
    );

    // Registered by a version that did not keep them, then run once more with them, with
    // the token: kept from then on.
    let identity = work.join("agent.json");
    let mut old: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&identity).unwrap()).unwrap();
    assert!(old.as_object_mut().unwrap().remove("most").is_some());
    std::fs::write(&identity, old.to_string()).unwrap();
    let limits = ["--job-memory", "128MB", "--job-cpus", "1"];
    for (pipeline, more, token) in [(3, &limits[..], true), (4, &[], false)] {
        let (passed, log, said) = run(pipeline, more, token);
        assert!(!passed && log.contains("lack of memory"), "{log}");
        assert!(said.contains("resumed as agent-1"), "{said}");
    }

    // With the token, and without these options: its owner lifted them, for good.
    for (pipeline, token) in [(5, true), (6, false)] {
        let (passed, log, said) = run(pipeline, &[], token);
        assert!(passed && log.contains("it had them"), "{log}");
        assert!(!said.contains("a job gets"), "{said}");
    }
}

/// A job cut from the network cannot have services: said when the workflow is checked,
/// here, by a run, and by the server.
#[test]
fn services_and_a_network_cut_are_refused_when_the_workflow_is_checked() {
    let (dir, home, app) = project(
        "cut",
        "jobs:\n  cut:\n    runner: linux\n    resources: { network: none }\n    services: { cache: { image: 'redis:7-alpine' } }\n    steps: [{ run: echo ran }]\n",
    );
    let (_server, address) = server(&home, &dir.0.join("data"));
    let why = "job `cut`: services: a job with `network: none` cannot reach them";
    for args in [
        &["validate"][..],
        &["pipeline", "run"],
        &["pipeline", "submit", "--server", &address],
    ] {
        let out = runix(&home).args(args).current_dir(&app).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}");
        assert!(said.contains(why), "{args:?}: {said}");
    }
    // Asked of the server by another client than this one.
    let mut answer = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent()
        .post(format!("{address}/api/v1/pipelines"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({
            "workflow": std::fs::read_to_string(app.join(".runix/pipeline.yml")).unwrap(),
            "source": { "repository": app.display().to_string(), "revision": "HEAD" },
        }))
        .unwrap();
    let said = answer.body_mut().read_to_string().unwrap();
    assert!(answer.status().is_client_error(), "{said}");
    assert!(said.contains(why), "{said}");
}
