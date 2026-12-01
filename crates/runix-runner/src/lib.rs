//! The runner of a machine: it registers with a RUNIX server, asks for the jobs this
//! machine can run, runs them for real with the executor (a fresh clone of the source,
//! an isolated working directory, a container when the job asks for one), streams
//! their lines and reports their results.
//!
//! The server decides which machine gets a job, from the profile the agent detected:
//! a job for a Mac is only ever handed to a Mac.

pub mod protocol;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use protocol::{Assignment, Finish, Heartbeat, Line, Register, Registered, Task};
use protocol::{StoredArtifact, StoredFile};
use runix_executor::{Artifact, Event, JobResult, Single, Status, Stream};
use runix_runner_agent::Profile;

/// How the agent connects and works.
#[derive(Clone, Debug)]
pub struct Config {
    /// `http://host:port` of the server.
    pub server: String,
    /// A registration token of the server.
    pub token: String,
    pub name: String,
    /// Jobs it runs at the same time.
    pub capacity: usize,
    /// Where the sources and logs of the jobs go while they run.
    pub work: PathBuf,
    /// How long it waits between two requests when there is nothing to do.
    pub poll: Duration,
    /// Keep the sources and working directories after the jobs.
    pub keep: bool,
}

/// A connection to the server, as one agent.
pub struct Client {
    http: ureq::Agent,
    base: String,
    secret: Option<String>,
}

/// Why a request failed.
#[derive(Debug)]
pub enum Error {
    /// The server does not know this agent any more (it restarted): register again.
    Unknown,
    /// The server refused, with this status and message.
    Refused(u16, String),
    /// The server could not be reached.
    Unreachable(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unknown => f.write_str("the server does not know this agent"),
            Error::Refused(code, message) => write!(f, "refused ({code}): {message}"),
            Error::Unreachable(e) => write!(f, "server unreachable: {e}"),
        }
    }
}

impl Client {
    pub fn new(server: &str) -> Client {
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        Client {
            http,
            base: server.trim_end_matches('/').to_owned(),
            secret: None,
        }
    }

    /// A connection as an agent that registered before, with its secret.
    pub fn resume(server: &str, secret: &str) -> Client {
        Client {
            secret: Some(secret.to_owned()),
            ..Client::new(server)
        }
    }

    pub fn register(&mut self, request: &Register) -> Result<Registered, Error> {
        let registered: Registered = self
            .post(protocol::REGISTER, request)?
            .ok_or_else(|| Error::Refused(204, "no answer".into()))?;
        self.secret = Some(registered.secret.clone());
        Ok(registered)
    }

    pub fn heartbeat(&self, running: Vec<Task>) -> Result<(), Error> {
        self.post::<_, serde_json::Value>(protocol::HEARTBEAT, &Heartbeat { running })
            .map(|_| ())
    }

    /// The next job for this machine, if there is one.
    pub fn next(&self) -> Result<Option<Assignment>, Error> {
        self.post(protocol::NEXT, &serde_json::json!({}))
    }

    pub fn lines(&self, task: Task, lines: &[Line]) -> Result<(), Error> {
        self.post::<_, serde_json::Value>(&protocol::lines(task), &lines)
            .map(|_| ())
    }

    pub fn finish(&self, task: Task, result: JobResult) -> Result<(), Error> {
        self.finish_with(task, result, Vec::new())
    }

    /// The result of a job, with the artifacts whose files were sent.
    pub fn finish_with(
        &self,
        task: Task,
        result: JobResult,
        artifacts: Vec<protocol::StoredArtifact>,
    ) -> Result<(), Error> {
        self.post::<_, serde_json::Value>(&protocol::finish(task), &Finish { result, artifacts })
            .map(|_| ())
    }

    /// Of these SHA-256, the files the server does not have yet.
    pub fn missing(&self, sha256: &[String]) -> Result<Vec<String>, Error> {
        self.post(protocol::BLOBS_MISSING, &sha256)
            .map(Option::unwrap_or_default)
    }

    /// Sends a file, under its SHA-256.
    pub fn upload(&self, sha256: &str, path: &Path) -> Result<(), Error> {
        let file = std::fs::File::open(path)
            .map_err(|e| Error::Refused(0, format!("{}: {e}", path.display())))?;
        let mut request = self
            .http
            .put(format!("{}{}", self.base, protocol::blob(sha256)))
            .header("Content-Type", "application/octet-stream");
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let mut response = request
            .send(file)
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        match response.status().as_u16() {
            200..=299 => Ok(()),
            401 => Err(Error::Unknown),
            code => Err(Error::Refused(
                code,
                response.body_mut().read_to_string().unwrap_or_default(),
            )),
        }
    }

    fn post<B: serde::Serialize, T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<Option<T>, Error> {
        let mut request = self.http.post(format!("{}{path}", self.base));
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let mut response = request
            .send_json(body)
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        let status = response.status().as_u16();
        match status {
            204 => Ok(None),
            200..=299 => response
                .body_mut()
                .read_json()
                .map(Some)
                .map_err(|e| Error::Unreachable(e.to_string())),
            401 if self.secret.is_some() => Err(Error::Unknown),
            _ => Err(Error::Refused(
                status,
                response.body_mut().read_to_string().unwrap_or_default(),
            )),
        }
    }
}

/// A job running on this machine.
struct Running {
    handle: JoinHandle<JobResult>,
    lines: Arc<Mutex<Vec<Line>>>,
    /// Its folder: the source, the logs and what the job kept.
    dir: PathBuf,
}

/// Sends the files of the artifacts the server does not have yet; the artifacts as
/// the server keeps them.
fn upload(client: &Client, artifacts: &[Artifact]) -> Result<Vec<StoredArtifact>, String> {
    let mut stored = Vec::new();
    let mut paths: HashMap<String, PathBuf> = HashMap::new();
    for artifact in artifacts {
        let mut files = Vec::new();
        for (path, sha256) in &artifact.files {
            let full = artifact.dir.join(path);
            let size = std::fs::metadata(&full)
                .map_err(|e| format!("{}: {e}", full.display()))?
                .len();
            paths.insert(sha256.clone(), full);
            files.push(StoredFile {
                path: path.clone(),
                sha256: sha256.clone(),
                size,
            });
        }
        stored.push(StoredArtifact {
            name: artifact.name.clone(),
            files,
        });
    }
    let all: Vec<String> = paths.keys().cloned().collect();
    let missing = client.missing(&all).map_err(|e| e.to_string())?;
    for sha256 in &missing {
        let path = paths
            .get(sha256)
            .ok_or_else(|| format!("the server asked for an unknown file {sha256}"))?;
        client.upload(sha256, path).map_err(|e| e.to_string())?;
    }
    Ok(stored)
}

/// Registers, then works until `stop` is set; the jobs that are running then are
/// finished and reported before it returns. `say` receives what the agent does.
pub fn serve(
    config: &Config,
    profile: &Profile,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
) -> Result<(), Error> {
    serve_with(config, profile, stop, say, Arc::new(execute))
}

/// How an agent plays a job handed to it: its assignment, its folder, whether to keep
/// the folder, and where to put the lines it writes. The real agent runs it with the
/// executor; a simulated agent plays it.
pub type Play =
    Arc<dyn Fn(&Assignment, &Path, bool, Arc<Mutex<Vec<Line>>>) -> JobResult + Send + Sync>;

/// [`serve`], with another way to play the jobs.
pub fn serve_with(
    config: &Config,
    profile: &Profile,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
    play: Play,
) -> Result<(), Error> {
    let mut client = Client::new(&config.server);
    let register = Register {
        token: config.token.clone(),
        name: config.name.clone(),
        capacity: config.capacity.max(1),
        profile: profile.clone(),
    };
    let registered = client.register(&register)?;
    say(&format!(
        "registered with {} as {}",
        config.server, registered.agent
    ));
    // A heartbeat well within the time after which the server counts the agent as lost.
    let beat = Duration::from_secs(registered.offline_after.max(3) / 3);
    let mut last_beat = Instant::now();
    let mut running: HashMap<Task, Running> = HashMap::new();
    let mut failures = 0u32;

    loop {
        let stopping = stop.load(Ordering::Relaxed);
        let step = (|| -> Result<bool, Error> {
            // What the jobs printed, and the jobs that ended.
            let mut ended = Vec::new();
            for (&task, job) in &running {
                given_back(flush(&client, task, &job.lines), say)?;
                if job.handle.is_finished() {
                    ended.push(task);
                }
            }
            for task in ended {
                let job = running.remove(&task).expect("listed above");
                let result = job.handle.join().unwrap_or_else(|_| JobResult {
                    id: String::new(),
                    status: Status::Failed {
                        step: 0,
                        code: None,
                    },
                    attempts: 0,
                    duration: Duration::ZERO,
                    log: None,
                    artifacts: Vec::new(),
                    tests: Vec::new(),
                });
                // The files of its artifacts go to the server first.
                let mut stored = Vec::new();
                if result.status == Status::Passed && !result.artifacts.is_empty() {
                    let note = match upload(&client, &result.artifacts) {
                        Ok(artifacts) => {
                            let files: usize = artifacts.iter().map(|a| a.files.len()).sum();
                            stored = artifacts;
                            format!(
                                "{} sent to the server ({files} file{})",
                                if stored.len() == 1 {
                                    "1 artifact".to_owned()
                                } else {
                                    format!("{} artifacts", stored.len())
                                },
                                if files == 1 { "" } else { "s" }
                            )
                        }
                        Err(e) => format!("artifacts not sent: {e}"),
                    };
                    if let Ok(mut lines) = job.lines.lock() {
                        lines.push(Line {
                            stream: Stream::Runix,
                            text: note,
                        });
                    }
                }
                given_back(flush(&client, task, &job.lines), say)?;
                say(&format!("{}: {:?}", result.id, result.status));
                given_back(client.finish_with(task, result, stored), say)?;
                if !config.keep {
                    let _ = std::fs::remove_dir_all(&job.dir);
                }
            }
            if last_beat.elapsed() >= beat {
                client.heartbeat(running.keys().copied().collect())?;
                last_beat = Instant::now();
            }
            let mut took = false;
            while !stopping && running.len() < config.capacity.max(1) {
                let Some(assignment) = client.next()? else {
                    break;
                };
                last_beat = Instant::now();
                took = true;
                say(&format!(
                    "{} · {} (attempt {})",
                    assignment.pipeline, assignment.job.id, assignment.attempt
                ));
                let lines = Arc::new(Mutex::new(Vec::new()));
                let task = assignment.task;
                let dir = config.work.join(format!(
                    "p{}-{}-{}",
                    task.pipeline,
                    task.job,
                    runix_executor::slug(&assignment.job.id)
                ));
                let handle = {
                    let lines = lines.clone();
                    let dir = dir.clone();
                    let keep = config.keep;
                    let play = play.clone();
                    std::thread::spawn(move || play(&assignment, &dir, keep, lines))
                };
                running.insert(task, Running { handle, lines, dir });
            }
            Ok(took)
        })();
        match step {
            Ok(took) => {
                failures = 0;
                if stopping && running.is_empty() {
                    return Ok(());
                }
                if !took {
                    std::thread::sleep(if running.is_empty() {
                        config.poll
                    } else {
                        config.poll.min(Duration::from_millis(200))
                    });
                }
            }
            Err(Error::Unknown) => {
                // The server forgot this agent: register again. The jobs it was running
                // were given back to the queue by the server; they are reported anyway.
                say("the server does not know this agent any more: registering again");
                client.secret = None;
                client.register(&register)?;
            }
            Err(e @ Error::Unreachable(_)) => {
                failures += 1;
                say(&format!("{e} (retrying)"));
                if stopping && running.is_empty() {
                    return Err(e);
                }
                std::thread::sleep(config.poll * failures.min(10));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The server no longer expects this job (it gave it to another agent while this one
/// did not answer): said, not fatal.
fn given_back(result: Result<(), Error>, say: &dyn Fn(&str)) -> Result<(), Error> {
    match result {
        Err(Error::Refused(409, _)) => {
            say("the server gave this job to another agent: its report is dropped");
            Ok(())
        }
        other => other,
    }
}

/// Sends the lines printed since the last time.
fn flush(client: &Client, task: Task, lines: &Mutex<Vec<Line>>) -> Result<(), Error> {
    let batch = std::mem::take(&mut *lines.lock().expect("lines"));
    if batch.is_empty() {
        return Ok(());
    }
    client.lines(task, &batch)
}

/// Runs a job handed by the server: a fresh clone of the source at the revision, then
/// the executor.
fn execute(
    assignment: &Assignment,
    dir: &Path,
    keep: bool,
    lines: Arc<Mutex<Vec<Line>>>,
) -> JobResult {
    let say = |stream: Stream, text: String| {
        if let Ok(mut lines) = lines.lock() {
            lines.push(Line { stream, text });
        }
    };
    let task = assignment.task;
    let _ = std::fs::remove_dir_all(dir);
    let source = dir.join("source");
    let logs = dir.join("logs");
    say(
        Stream::Runix,
        format!(
            "$ git clone {} @ {}",
            assignment.source.repository, assignment.source.revision
        ),
    );
    if let Err(e) = std::fs::create_dir_all(&logs)
        .map_err(|e| e.to_string())
        .and_then(|()| clone(&assignment.source, &source))
    {
        say(Stream::Runix, format!("cannot get the source: {e}"));
        return JobResult {
            id: assignment.job.id.clone(),
            status: Status::Failed {
                step: 0,
                code: None,
            },
            attempts: 1,
            duration: Duration::ZERO,
            log: None,
            artifacts: Vec::new(),
            tests: Vec::new(),
        };
    }
    let on_event: Arc<dyn Fn(&Event) + Send + Sync> = {
        let lines = lines.clone();
        Arc::new(move |event: &Event| {
            if let Event::Line { stream, text, .. } = event
                && let Ok(mut lines) = lines.lock()
            {
                lines.push(Line {
                    stream: *stream,
                    text: text.clone(),
                });
            }
        })
    };
    let single = Single {
        run: u32::try_from(task.pipeline).unwrap_or(u32::MAX),
        pipeline: assignment.pipeline.clone(),
        project: source,
        dir: logs,
        keep,
        on_event,
        secrets: assignment.secrets.clone(),
    };
    // The folder is removed by the agent, once the artifacts are sent.
    runix_executor::run_one(&assignment.job, &single)
}

/// `git clone` of the repository, then the revision checked out.
fn clone(source: &protocol::Source, into: &Path) -> Result<(), String> {
    let git = |args: &[&str], cwd: Option<&Path>| -> Result<(), String> {
        let mut cmd = Command::new("git");
        cmd.args(args);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let out = cmd.output().map_err(|e| format!("git: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    };
    let target = into.to_string_lossy();
    git(
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            &source.repository,
            &target,
        ],
        None,
    )?;
    git(
        &["checkout", "--quiet", "--detach", &source.revision],
        Some(into),
    )
}
