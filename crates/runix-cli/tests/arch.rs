//! A job that names an architecture, with the real server and a real agent: one matrix
//! over both, on the machine and in a container. The jobs of this machine run, and say
//! the architecture they were asked for, even when the image was here for the other one;
//! those of the other wait, and say why. In CI, on Linux and on a Mac of each architecture:
//! `RUNIX_REQUIRE_ARCH` says which one it must be, with Docker on Linux.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use runix_executor::Status;
use runix_runner::protocol::{self, JobState, PipelineView};

const TOKEN: &str = "cli-arch-token-0123456789";

/// Of this test alone: the image is pulled for the other architecture, under a tag the
/// other tests do not use.
const IMAGE: &str = "alpine:3.21";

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

/// Waits until `what` gives something.
fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn get(url: &str) -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    agent
        .get(url)
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .ok()
        .filter(|r| r.status() == 200)
        .and_then(|mut r| r.body_mut().read_to_string().ok())
}

#[test]
fn a_job_runs_on_the_architecture_it_names() {
    // What `uname -m` says, what a workflow names, and what Docker does.
    let os = std::env::consts::OS;
    let arm = if os == "macos" { "arm64" } else { "aarch64" };
    let known = [("x86_64", "x86_64", "amd64"), (arm, "arm64", "arm64")];
    let (this, other) = match std::env::consts::ARCH {
        "x86_64" => (known[0], known[1]),
        "aarch64" => (known[1], known[0]),
        arch => return eprintln!("skipped: no image of another architecture for {arch}"),
    };
    let required = std::env::var("RUNIX_REQUIRE_ARCH").ok();
    if let Some(required) = &required {
        assert_eq!(required, this.1, "RUNIX_REQUIRE_ARCH");
    }
    // The image is here, for the other architecture only.
    let docker = |args: &[&str]| {
        Command::new("docker")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())
            .and_then(|out| match out.status.success() {
                true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
                false => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
            })
    };
    let boxed = match os {
        "linux" => docker(&["version", "--format", "{{.Server.Version}}"]),
        _ => Err("its containers run Linux, where this is proven".to_owned()),
    }
    .and_then(|_| {
        let _ = docker(&["image", "rm", "--force", IMAGE]);
        let platform = format!("--platform=linux/{}", other.2);
        // A registry fails, or refuses, now and then: asked again, as a job does.
        let pull = || docker(&["pull", "--quiet", &platform, IMAGE]);
        [5, 15, 45].iter().fold(pull(), |pulled, wait| {
            pulled.or_else(|_| {
                std::thread::sleep(Duration::from_secs(*wait));
                pull()
            })
        })
    });
    if let Err(why) = &boxed {
        assert!(
            required.is_none() || os != "linux",
            "RUNIX_REQUIRE_ARCH: it must run here, but Docker: {why}"
        );
        eprintln!("skipped, in a container: {why}");
    }

    let dir = Folder(std::env::temp_dir().join(format!("runix-arch-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let matrix = "    matrix:\n      arch: [x86_64, arm64]\n";
    let steps = "    steps:\n      - run: echo \"this is $(uname -m)\"\n";
    let mut workflow =
        format!("jobs:\n  machine:\n    runner: '{os}-${{{{ matrix.arch }}}}'\n{matrix}{steps}");
    if boxed.is_ok() {
        workflow.push_str(&format!(
            "  boxed:\n    runner: {{ os: linux, arch: '${{{{ matrix.arch }}}}' }}\n    container: {IMAGE}\n{matrix}{steps}"
        ));
    }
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
    let listen = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    let url = format!("http://{listen}");
    let _server = Running(
        runix(&home)
            .args(["server", "--listen", &listen, "--data"])
            .arg(dir.0.join("data"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    until("the server never answered", || {
        get(&format!("{url}/health"))
    });
    let _agent = Running(
        runix(&home)
            .args(["agent", "run", "--name", "box", "--server", &url, "--work"])
            .arg(dir.0.join("work"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &url])
            .current_dir(&app),
    );
    let kinds = match boxed {
        Ok(_) => &["machine", "boxed"][..],
        Err(_) => &["machine"],
    };
    let view = until("the jobs of this machine never ended", || {
        let view: PipelineView =
            serde_json::from_str(&get(&format!("{url}{}", protocol::pipeline(1)))?).ok()?;
        kinds
            .iter()
            .all(|kind| {
                let id = format!("{kind} ({})", this.1);
                view.jobs
                    .iter()
                    .any(|j| j.id == id && matches!(j.state, JobState::Done(_)))
            })
            .then_some(view)
    });
    let log = done(
        runix(&home)
            .args(["pipeline", "logs", "1", "--server", &url])
            .current_dir(&dir.0),
    );
    for kind in kinds {
        let job = |arch: &str| {
            let id = format!("{kind} ({arch})");
            view.jobs.iter().find(|j| j.id == id).unwrap()
        };
        assert_eq!(job(this.1).state, JobState::Done(Status::Passed), "{log}");
        // The other one is given to nobody, and says why.
        let waits = job(other.1);
        assert_eq!(waits.state, JobState::Queued, "{log}");
        assert_eq!(waits.agent, None, "{log}");
        let why = waits.waiting.clone().unwrap_or_default();
        assert!(
            why.ends_with(&format!(": needs {}, this machine is {}", other.1, this.1)),
            "{why}"
        );
    }
    // Each of the jobs that ran says this architecture, and no other was seen.
    assert_eq!(
        log.matches(&format!("| this is {}", this.0)).count(),
        kinds.len(),
        "{log}"
    );
    assert!(!log.contains(&format!("| this is {}", other.0)), "{log}");
    if kinds.len() == 2 {
        assert!(
            log.contains(&format!(
                "$ docker pull --platform=linux/{} {IMAGE}",
                this.2
            )),
            "{log}"
        );
    }
}
