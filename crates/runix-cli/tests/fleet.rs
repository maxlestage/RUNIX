//! What the server sees by itself of its machines, with the real server and a real agent:
//! one killed is found, its job given back and its owner told, though nobody asks the
//! server for anything; one whose Docker stops keeps its other jobs, and takes those in a
//! container again once it is back.
#![cfg(target_os = "linux")]

use std::io::{BufRead, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "cli-fleet-token-0123456789";

/// Stopped when the test ends, whatever its end.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("runix-fleet-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app/.runix")).unwrap();
        Folder(dir)
    }

    fn runix(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
        command
            .env("NO_COLOR", "1")
            .env("HOME", &self.0)
            .env("RUNIX_TOKEN", TOKEN)
            // A webhook of this machine.
            .env("RUNIX_INTERNAL_NETWORKS", "127.0.0.0/8")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        command
    }

    /// A server that takes an agent silent for 3 seconds as lost, and its address.
    fn server(&self, more: &[&str]) -> (Running, String) {
        let mut server = Running(
            self.runix()
                .args([
                    "server",
                    "--listen",
                    "127.0.0.1:0",
                    "--offline-after",
                    "3",
                    "--data",
                    "data",
                ])
                .args(more)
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

    /// The agent `box`; its programs are those of `path` first.
    fn agent(&self, address: &str, path: &Path) -> Running {
        let paths = std::env::var("PATH").unwrap();
        Running(
            self.runix()
                .env("PATH", format!("{}:{paths}", path.display()))
                .args(["agent", "run", "--server", address, "--name", "box"])
                .args(["--capacity", "2", "--work", "work"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    /// Submits `workflow`, committed in the project.
    fn submit(&self, address: &str, workflow: &str) -> u64 {
        let app = self.0.join("app");
        std::fs::write(app.join(".runix/pipeline.yml"), workflow).unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["add", "."],
            &["commit", "--quiet", "--allow-empty", "-m", "pipeline"],
        ] {
            let done = Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app)
                .status()
                .unwrap();
            assert!(done.success());
        }
        let answer = ureq::post(format!("{address}/api/v1/pipelines"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(serde_json::json!({
                "workflow": workflow,
                "source": { "repository": app, "revision": "HEAD" },
            }))
            .unwrap()
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap();
        answer["pipeline"].as_u64().unwrap()
    }
}

fn get(address: &str, path: &str) -> serde_json::Value {
    ureq::get(format!("{address}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap()
}

/// What `look` finds, within `limit`.
fn within<T>(limit: Duration, what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(started.elapsed() < limit, "{what}: not within {limit:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_machine_that_dies_is_found_though_nobody_asks() {
    let dir = Folder::new("dies");
    // The webhook: what it is sent, one request after the other.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hook = listener.local_addr().unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for connection in listener.incoming() {
            let mut connection = connection.unwrap();
            let mut request = Vec::new();
            let mut part = [0u8; 4096];
            loop {
                let read = connection.read(&mut part).unwrap_or(0);
                request.extend_from_slice(&part[..read]);
                let text = String::from_utf8_lossy(&request).into_owned();
                let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, n)| n.trim().parse::<usize>().ok());
                    body.len() >= length.unwrap_or(0)
                });
                if read == 0 || whole {
                    break;
                }
            }
            let _ = connection
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = tell.send(String::from_utf8_lossy(&request).into_owned());
        }
    });
    std::fs::write(
        dir.0.join("notify.yml"),
        format!("channels:\n  - kind: webhook\n    url: http://{hook}/\n    events: [runner]\n"),
    )
    .unwrap();
    let (_server, address) = dir.server(&["--notify", "notify.yml"]);
    let mut agent = dir.agent(&address, &dir.0);
    let id = dir.submit(
        &address,
        "jobs:\n  long:\n    runner: linux\n    steps: [{ run: 'echo begun; sleep 60' }]\n",
    );
    let job = || get(&address, &format!("/api/v1/pipelines/{id}"))["jobs"][0].clone();
    // It runs once its step says so: given to an agent that dies before it starts it, the
    // job goes back to the queue instead.
    within(Duration::from_secs(20), "the job runs", || {
        let log = ureq::get(format!("{address}/api/v1/pipelines/{id}/jobs/0/log"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
        log.lines().any(|l| l.ends_with("| begun")).then_some(())
    });
    // SIGKILL, and nothing is asked of the server from here on.
    agent.0.kill().unwrap();
    let notice = told
        .recv_timeout(Duration::from_secs(15))
        .expect("told that the machine is gone");
    assert!(notice.contains("the runner box is offline"), "{notice}");
    // Its job was given back.
    let job = job();
    assert!(job.to_string().contains("stopped answering"), "{job}");
    // And the list says since when.
    let list = dir
        .runix()
        .args(["agent", "list", "--server", &address])
        .output()
        .unwrap();
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    assert!(list.contains("offline for "), "{list}");
}

#[test]
fn a_docker_that_stops_takes_the_jobs_in_containers_with_it_and_no_other() {
    let dir = Folder::new("docker");
    // A `docker` that answers as long as a file is there.
    let (bin, up) = (dir.0.join("bin"), dir.0.join("up"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(&up, "").unwrap();
    let docker = bin.join("docker");
    std::fs::write(
        &docker,
        format!(
            "#!/bin/sh\n[ -e '{}' ] || exit 1\necho 29.0.0\n",
            up.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (_server, address) = dir.server(&[]);
    let _agent = dir.agent(&address, &bin);
    let known = || -> Option<bool> {
        let agents = get(&address, "/api/v1/agents");
        let found = agents[0]["capabilities"].as_array()?.iter();
        let docker = found.clone().find(|c| c["name"] == "docker")?;
        docker["available"].as_bool()
    };
    let heavy = || get(&address, "/api/v1/agents")[0]["pools"].to_string();
    let limit = Duration::from_secs(20);
    within(limit, "Docker answers", || {
        (known() == Some(true)).then_some(())
    });
    assert!(heavy().contains("linux-heavy"), "{}", heavy());

    // It stops: the server knows, and a job in a container waits and says why.
    std::fs::remove_file(&up).unwrap();
    within(limit, "Docker is gone", || {
        (known() == Some(false)).then_some(())
    });
    assert!(!heavy().contains("linux-heavy"), "{}", heavy());
    let boxed = dir.submit(
        &address,
        "jobs:\n  boxed:\n    runner: linux\n    container: alpine:3\n    steps: [{ run: 'true' }]\n",
    );
    let plain = dir.submit(
        &address,
        "jobs:\n  plain:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
    );
    let job = |id: u64| get(&address, &format!("/api/v1/pipelines/{id}"))["jobs"][0].clone();
    within(limit, "the plain job passes", || {
        job(plain).to_string().contains("Passed").then_some(())
    });
    let why = job(boxed)["waiting"].to_string();
    assert!(why.to_lowercase().contains("docker"), "{why}");
    // Back: the job is given to it.
    std::fs::write(&up, "").unwrap();
    within(limit, "the job in a container is taken", || {
        job(boxed)["attempts"].as_u64().filter(|n| *n > 0)
    });
    let log = ureq::get(format!("{address}/api/v1/agents/box/log"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        log.contains("docker: gone: Docker does not answer here"),
        "{log}"
    );
}

/// Every job starts by cloning its repository: a machine without Git would fail them all,
/// at once, before another could take them.
#[test]
fn a_machine_without_git_is_given_no_job_until_it_has_it() {
    let dir = Folder::new("git");
    // A `git` that is there once a file is.
    let (bin, up) = (dir.0.join("bin"), dir.0.join("up"));
    std::fs::create_dir_all(&bin).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("git");
    let own = bin.join("git");
    std::fs::write(
        &own,
        format!(
            "#!/bin/sh\n[ -e '{}' ] || exit 127\nexec '{}' \"$@\"\n",
            up.display(),
            git.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (_server, address) = dir.server(&[]);
    let _agent = dir.agent(&address, &bin);
    let limit = Duration::from_secs(20);
    within(limit, "the agent is there", || {
        get(&address, "/api/v1/agents")[0]["name"]
            .is_string()
            .then_some(())
    });
    let id = dir.submit(
        &address,
        "jobs:\n  plain:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
    );
    let job = || get(&address, &format!("/api/v1/pipelines/{id}"))["jobs"][0].clone();
    let why = within(limit, "why it waits", || {
        let why = job()["waiting"].to_string();
        why.contains("git").then_some(why)
    });
    assert!(
        why.contains("box: git fails when asked for its version: it cannot clone the repository"),
        "{why}"
    );
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(job()["attempts"].as_u64().unwrap_or(0), 0, "{}", job());
    // Installed: seen soon, and the job is given to it.
    std::fs::write(&up, "").unwrap();
    within(limit, "the job passes", || {
        job().to_string().contains("Passed").then_some(())
    });
}
