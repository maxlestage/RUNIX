//! A RUNIX server from a Rust program.
//!
//! ```no_run
//! use std::time::Duration;
//!
//! # fn main() -> Result<(), runix_sdk::Error> {
//! let runix = runix_sdk::Client::new("https://ci.example.org", "a token of the server");
//! let pipeline = runix.submit(
//!     &runix_sdk::Pipeline::of("https://git.example.org/acme/app.git", "4f2a9c1d…")
//!         .workflow("jobs:\n  build:\n    runner: linux\n    steps: [checkout, { run: make }]\n")
//!         .branch("main"),
//! )?;
//! let done = runix.wait(pipeline, Duration::from_secs(3600))?;
//! if done.outcome != Some(runix_sdk::Outcome::Passed) {
//!     print!("{}", runix.pipeline_log(pipeline)?);
//! }
//! runix.download(pipeline, "build", "app", "out")?;
//! # Ok(())
//! # }
//! ```
//!
//! The types are those the server itself uses ([`protocol`]); what has no method of its own
//! here is reached with [`Client::get`] and [`Client::send`], by the routes of `docs/api.md`.
//!
//! A server that does not answer, or says to come back later (429, 502 to 504), is asked
//! again for [`Client::patience`]. What changes something is sent with an
//! `Idempotency-Key`, the same at each try: done once, whatever the network does.
//!
//! The certificate authority of the server, when it is not a public one, and the
//! certificate of the client are read from `RUNIX_TLS_CA`, `RUNIX_TLS_CERT` and
//! `RUNIX_TLS_KEY`, as the `runix` command does.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

pub use runix_deploy::{DeploymentState, DeploymentView};
pub use runix_executor::{Outcome, Status};
pub use runix_runner::advice::Advice;
pub use runix_runner::protocol;
pub use runix_runner::protocol::{JobState, JobView, PipelineView};

/// Why something was not done.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The server refused: the status, and why in its own words.
    Refused { status: u16, said: String },
    /// It did not answer, for as long as the client is patient.
    Unreachable(String),
    /// It answered something this version does not read.
    Unreadable(String),
    /// What was waited for had not come in time.
    TimedOut,
    /// There is no such job, or artifact.
    NotFound(String),
    /// A file is not the one the server announced, or its place is not one to write to.
    Damaged(String),
    /// A file could not be written.
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Refused { status, said } if said.is_empty() => write!(f, "refused ({status})"),
            Error::Refused { status, said } => write!(f, "refused ({status}): {said}"),
            Error::Unreachable(why) => write!(f, "the server does not answer: {why}"),
            Error::Unreadable(why) => write!(f, "an answer that is not read: {why}"),
            Error::TimedOut => f.write_str("not in time"),
            Error::NotFound(what) => write!(f, "there is no {what}"),
            Error::Damaged(what) => f.write_str(what),
            Error::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

/// What changes something is sent with one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Post,
    Put,
    Delete,
}

/// A pipeline to submit.
#[derive(Clone, Debug)]
pub struct Pipeline(protocol::Submit);

impl Pipeline {
    /// Of the repository at this address, at this commit.
    pub fn of(repository: impl Into<String>, commit: impl Into<String>) -> Pipeline {
        Pipeline(protocol::Submit {
            workflow: String::new(),
            source: protocol::Source {
                repository: repository.into(),
                revision: commit.into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
    }

    /// The text of its workflow file.
    pub fn workflow(mut self, text: impl Into<String>) -> Self {
        self.0.workflow = text.into();
        self
    }

    pub fn branch(mut self, branch: impl Into<String>) -> Self {
        self.0.branch = Some(branch.into());
        self
    }

    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.0.tag = Some(tag.into());
        self
    }

    /// What it is for (`push`, `pull_request`…), as the conditions of its jobs read it.
    pub fn event(mut self, event: impl Into<String>) -> Self {
        self.0.event = Some(event.into());
        self
    }

    /// A manual job approved in advance, by its name or id; `all` for each of them.
    pub fn approve(mut self, job: impl Into<String>) -> Self {
        self.0.approve.push(job.into());
        self
    }
}

/// A server, and who asks it.
#[derive(Clone)]
pub struct Client {
    server: String,
    authorization: String,
    agent: ureq::Agent,
    patience: Duration,
}

impl fmt::Debug for Client {
    /// Without its token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

/// The answer as it comes: a file may be large.
type Answer = ureq::http::Response<ureq::Body>;

impl Client {
    /// The server at this address, with one of its tokens.
    pub fn new(server: &str, token: &str) -> Client {
        Client {
            server: server.trim_end_matches('/').to_owned(),
            authorization: format!("Bearer {token}"),
            agent: ureq::Agent::config_builder()
                .user_agent(concat!("runix-sdk/", env!("CARGO_PKG_VERSION")))
                .tls_config(runix_runner::tls::config().unwrap_or_default())
                .timeout_connect(Some(Duration::from_secs(10)))
                .timeout_recv_response(Some(Duration::from_secs(60)))
                .http_status_as_error(false)
                .build()
                .into(),
            patience: Duration::from_secs(60),
        }
    }

    /// How long a server that does not answer is asked again: a minute, unless this says
    /// otherwise.
    pub fn patience(mut self, patience: Duration) -> Client {
        self.patience = patience;
        self
    }

    /// Asks until there is an answer that counts.
    fn ask(&self, send: impl Fn() -> Result<Answer, ureq::Error>) -> Result<Answer, Error> {
        let first = Instant::now();
        let mut apart = Duration::from_millis(250);
        loop {
            let (error, after) = match send() {
                Ok(answer) if answer.status().is_success() => return Ok(answer),
                Ok(mut answer) => {
                    let status = answer.status().as_u16();
                    let after = answer
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok()?.parse().ok())
                        .map(Duration::from_secs);
                    let said = answer.body_mut().read_to_string().unwrap_or_default();
                    let error = Error::Refused { status, said };
                    if !matches!(status, 429 | 502..=504) {
                        return Err(error);
                    }
                    (error, after)
                }
                Err(e) => (Error::Unreachable(e.to_string()), None),
            };
            let wait = after.unwrap_or(apart).max(apart);
            if first.elapsed() + wait > self.patience {
                return Err(error);
            }
            std::thread::sleep(wait);
            apart = (apart * 2).min(Duration::from_secs(5));
        }
    }

    fn fetch(&self, path: &str) -> Result<Answer, Error> {
        self.ask(|| {
            self.agent
                .get(format!("{}{path}", self.server))
                .header("Authorization", &self.authorization)
                .call()
        })
    }

    /// `GET` of a route of the API, its JSON read.
    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        read(self.fetch(path)?)
    }

    /// `GET` of a route that answers text (a log, the metrics).
    pub fn text(&self, path: &str) -> Result<String, Error> {
        let mut answer = self.fetch(path)?;
        answer
            .body_mut()
            .with_config()
            .limit(1 << 30)
            .read_to_string()
            .map_err(|e| Error::Unreachable(e.to_string()))
    }

    /// What changes something: its body as JSON (`&()` for none), its answer read
    /// (`serde_json::Value` when it does not matter). Done once, however many times it is
    /// sent.
    ///
    /// The routes whose answer is a secret (a new token, an invitation) take no key: those
    /// are sent once, and tried again by whoever calls.
    pub fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, Error> {
        let body = serde_json::to_vec(body).map_err(|e| Error::Unreadable(e.to_string()))?;
        let url = format!("{}{path}", self.server);
        let key = (!secret_answered(method, path)).then(key);
        let send = || {
            let request = match method {
                Method::Post => self.agent.post(&url),
                Method::Put => self.agent.put(&url),
                Method::Delete => {
                    let mut request = self
                        .agent
                        .delete(&url)
                        .header("Authorization", &self.authorization);
                    if let Some(key) = &key {
                        request = request.header("Idempotency-Key", key);
                    }
                    return request.call();
                }
            };
            let mut request = request
                .header("Authorization", &self.authorization)
                .header("Content-Type", "application/json");
            if let Some(key) = &key {
                request = request.header("Idempotency-Key", key);
            }
            request.send(&body[..])
        };
        if key.is_some() {
            return read(self.ask(send)?);
        }
        let mut answer = send().map_err(|e| Error::Unreachable(e.to_string()))?;
        if answer.status().is_success() {
            return read(answer);
        }
        Err(Error::Refused {
            status: answer.status().as_u16(),
            said: answer.body_mut().read_to_string().unwrap_or_default(),
        })
    }

    /// Who the token is, and what it may do.
    pub fn whoami(&self) -> Result<serde_json::Value, Error> {
        self.get(protocol::WHOAMI)
    }

    /// Submits a pipeline: its number.
    pub fn submit(&self, pipeline: &Pipeline) -> Result<u64, Error> {
        let made: protocol::Submitted =
            self.send(Method::Post, protocol::PIPELINES, &pipeline.0)?;
        Ok(made.pipeline)
    }

    /// What a pipeline would do now: where each job would go, for how long, and what would
    /// stop it. Nothing runs.
    pub fn simulate(&self, pipeline: &Pipeline) -> Result<protocol::Simulation, Error> {
        self.send(Method::Post, protocol::SIMULATE, &pipeline.0)
    }

    pub fn pipeline(&self, id: u64) -> Result<PipelineView, Error> {
        self.get(&protocol::pipeline(id))
    }

    /// The pipelines the token reaches, the oldest first.
    pub fn pipelines(&self) -> Result<Vec<PipelineView>, Error> {
        self.get(protocol::PIPELINES)
    }

    /// The pipeline once it ended: `outcome` says how. One whose jobs only wait for an
    /// approval ended too ([`Outcome::Waiting`]).
    pub fn wait(&self, id: u64, at_most: Duration) -> Result<PipelineView, Error> {
        self.watch(id, at_most, |_| {})
    }

    /// The same, each view of the pipeline shown to `seen` on the way; what the reports of
    /// its jobs hold (`tests`, `coverage`…) and the files of their artifacts are in the last
    /// one only.
    pub fn watch(
        &self,
        id: u64,
        at_most: Duration,
        mut seen: impl FnMut(&PipelineView),
    ) -> Result<PipelineView, Error> {
        let until = Instant::now() + at_most;
        let mut apart = Duration::from_millis(100);
        loop {
            let view: PipelineView = self.get(&protocol::brief(id))?;
            // Ended: with what its reports hold.
            let view = match view.outcome {
                Some(_) => self.pipeline(id)?,
                None => view,
            };
            seen(&view);
            if view.outcome.is_some() {
                return Ok(view);
            }
            if Instant::now() + apart > until {
                return Err(Error::TimedOut);
            }
            std::thread::sleep(apart);
            apart = (apart * 3 / 2).min(Duration::from_secs(2));
        }
    }

    fn turn(&self, id: u64, word: &str) -> Result<(), Error> {
        let path = format!("{}/{word}", protocol::pipeline(id));
        self.send::<serde_json::Value>(Method::Post, &path, &())
            .map(|_| ())
    }

    pub fn cancel(&self, id: u64) -> Result<(), Error> {
        self.turn(id, "cancel")
    }

    /// None of its jobs is handed out until it is resumed.
    pub fn pause(&self, id: u64) -> Result<(), Error> {
        self.turn(id, "pause")
    }

    pub fn resume(&self, id: u64) -> Result<(), Error> {
        self.turn(id, "resume")
    }

    /// Runs it again at the same commit, with the same plan: the number of the new one.
    pub fn replay(&self, id: u64) -> Result<u64, Error> {
        let asked = protocol::Replaying::default();
        let made: protocol::Submitted = self.send(Method::Post, &protocol::replay(id), &asked)?;
        Ok(made.pipeline)
    }

    /// Where a job is in its pipeline, by its id.
    fn task(&self, id: u64, job: &str) -> Result<(protocol::Task, JobView), Error> {
        let view = self.pipeline(id)?;
        let (index, job) = view
            .jobs
            .into_iter()
            .enumerate()
            .find(|(_, j)| j.id == job)
            .ok_or_else(|| Error::NotFound(format!("job {job} in pipeline #{id}")))?;
        let task = protocol::Task {
            pipeline: id,
            job: index,
        };
        Ok((task, job))
    }

    fn turn_job(&self, id: u64, job: &str, word: &str) -> Result<(), Error> {
        let (task, _) = self.task(id, job)?;
        let path = format!("{}/jobs/{}/{word}", protocol::pipeline(id), task.job);
        self.send::<serde_json::Value>(Method::Post, &path, &())
            .map(|_| ())
    }

    /// Approves a manual job that waits.
    pub fn approve(&self, id: u64, job: &str) -> Result<(), Error> {
        self.turn_job(id, job, "approve")
    }

    /// Runs again a job that ended without passing.
    pub fn retry(&self, id: u64, job: &str) -> Result<(), Error> {
        self.turn_job(id, job, "retry")
    }

    pub fn cancel_job(&self, id: u64, job: &str) -> Result<(), Error> {
        self.turn_job(id, job, "cancel")
    }

    /// The log of a job, its secrets masked.
    pub fn log(&self, id: u64, job: &str) -> Result<String, Error> {
        self.text(&protocol::log(self.task(id, job)?.0))
    }

    /// The logs of every job of a pipeline, together.
    pub fn pipeline_log(&self, id: u64) -> Result<String, Error> {
        self.text(&format!("{}/log", protocol::pipeline(id)))
    }

    /// The files of an artifact a job kept, put in `folder` (made if it is not there): each
    /// is checked against the SHA-256 the pipeline announces before it takes its name.
    /// Where they are.
    pub fn download(
        &self,
        id: u64,
        job: &str,
        artifact: &str,
        folder: impl AsRef<Path>,
    ) -> Result<Vec<PathBuf>, Error> {
        let (task, view) = self.task(id, job)?;
        let kept = view
            .artifacts
            .iter()
            .find(|a| a.name == artifact)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "artifact {artifact} of job {job} in pipeline #{id}"
                ))
            })?;
        // Every place is looked at before anything is written.
        let places: Vec<PathBuf> = kept
            .files
            .iter()
            .map(|file| within(folder.as_ref(), &file.path))
            .collect::<Result<_, _>>()?;
        // Many small files come in one archive; what it could not give comes by itself.
        let mut here = HashSet::new();
        if runix_artifacts::bundle::worth(&kept.files) {
            let prefix = format!("{}/{artifact}/", runix_executor::slug(job));
            let named: HashMap<String, usize> = kept
                .files
                .iter()
                .enumerate()
                .map(|(at, file)| (format!("{prefix}{}", file.path), at))
                .collect();
            let path = format!(
                "{}/archive?format=tar.gz&job={}&name={}",
                protocol::pipeline(id),
                protocol::encode(job),
                protocol::encode(artifact)
            );
            if let Ok(mut answer) = self.fetch(&path) {
                let from = answer.body_mut().as_reader();
                let _ = runix_artifacts::bundle::each(from, |name, from| {
                    if let Some(at) = named.get(name) {
                        put(from, &places[*at], &kept.files[*at]).map_err(std::io::Error::other)?;
                        here.insert(*at);
                    }
                    Ok(())
                });
            }
        }
        for (at, (file, place)) in kept.files.iter().zip(&places).enumerate() {
            if !here.contains(&at) {
                let mut answer =
                    self.fetch(&protocol::artifact_file(task, artifact, &file.path))?;
                put(answer.body_mut().as_reader(), place, file)?;
            }
        }
        Ok(places)
    }

    /// Deploys a release to an environment. It may wait for an approval first
    /// ([`DeploymentState::WaitingApproval`]).
    pub fn deploy(&self, environment: &str, version: &str) -> Result<DeploymentView, Error> {
        self.send(
            Method::Post,
            &format!("{}/deploy", protocol::environment(environment)),
            &serde_json::json!({ "version": version }),
        )
    }

    pub fn deployment(&self, id: u64) -> Result<DeploymentView, Error> {
        self.get(&protocol::deployment(id))
    }

    /// The deployment once it runs no more: its `state` says how it ended, or that it
    /// waits for an approval.
    pub fn wait_deployment(&self, id: u64, at_most: Duration) -> Result<DeploymentView, Error> {
        let until = Instant::now() + at_most;
        loop {
            let view = self.deployment(id)?;
            if view.deployment.state != DeploymentState::Running {
                return Ok(view);
            }
            if Instant::now() > until {
                return Err(Error::TimedOut);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// What would make the pipelines faster, what saves the most first.
    pub fn advice(&self) -> Result<Vec<Advice>, Error> {
        self.get(protocol::ADVICE)
    }

    /// What is wrong with the server or its machines now.
    pub fn alerts(&self) -> Result<Vec<protocol::AlertView>, Error> {
        self.get("/api/v1/alerts")
    }

    pub fn releases(&self) -> Result<Vec<protocol::Release>, Error> {
        self.get(protocol::RELEASES)
    }
}

/// The requests whose answer, or body, holds a secret: the server refuses a key there.
fn secret_answered(method: Method, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    match method {
        Method::Post => [protocol::TOKENS, protocol::INVITATIONS, protocol::ACCEPT].contains(&path),
        Method::Put => path.starts_with("/api/v1/secrets/"),
        Method::Delete => false,
    }
}

/// A key no other request has.
fn key() -> String {
    let random = || std::hash::RandomState::new().build_hasher().finish();
    let mut seed = Sha256::new();
    for _ in 0..4 {
        seed.update(random().to_le_bytes());
    }
    seed.update(std::process::id().to_le_bytes());
    seed.update(protocol::now_millis().to_le_bytes());
    let hash = seed.finalize();
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn read<T: DeserializeOwned>(mut answer: Answer) -> Result<T, Error> {
    let mut text = answer
        .body_mut()
        .with_config()
        .limit(1 << 30)
        .read_to_string()
        .map_err(|e| Error::Unreachable(e.to_string()))?;
    // Done, with nothing to say.
    if text.is_empty() {
        text = "null".into();
    }
    serde_json::from_str(&text).map_err(|e| Error::Unreadable(e.to_string()))
}

/// The place of a file of an artifact in `folder`, never out of it.
fn within(folder: &Path, path: &str) -> Result<PathBuf, Error> {
    let inside = Path::new(path);
    let plain = inside
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
        && !path.is_empty()
        && !path.contains('\\');
    if !plain {
        return Err(Error::Damaged(format!(
            "`{path}` is not a place in the folder of an artifact"
        )));
    }
    Ok(folder.join(inside))
}

/// Puts what comes in its place, once it is what was announced.
fn put(from: impl Read, place: &Path, file: &runix_artifacts::StoredFile) -> Result<(), Error> {
    if let Some(parent) = place.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let part = place.with_file_name(format!(
        ".{}.part",
        place.file_name().unwrap_or_default().to_string_lossy()
    ));
    if let Err(e) = write(from, &part, file) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    #[cfg(unix)]
    if file.executable == Some(true) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&part, place)?;
    Ok(())
}

/// Writes what comes, and holds it to what was announced.
fn write(mut from: impl Read, to: &Path, file: &runix_artifacts::StoredFile) -> Result<(), Error> {
    let mut out = std::fs::File::create(to)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let n = from
            .read(&mut buffer)
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        out.write_all(&buffer[..n])?;
    }
    out.sync_all()?;
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != file.sha256 {
        return Err(Error::Damaged(format!(
            "{} is not the file announced: SHA-256 {got}, not {}",
            file.path, file.sha256
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_goes_nowhere_but_in_its_folder() {
        let folder = Path::new("out");
        assert_eq!(within(folder, "bin/app").unwrap(), Path::new("out/bin/app"));
        for bad in ["", "../app", "a/../../app", "/etc/app", "a\\..\\app", "."] {
            assert!(within(folder, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_token_is_never_shown_and_no_two_keys_are_the_same() {
        let client = Client::new("https://ci.example.org/", "very-secret");
        let shown = format!("{client:?}");
        assert!(shown.contains("https://ci.example.org") && !shown.contains("very-secret"));
        let keys: std::collections::BTreeSet<String> = (0..1000).map(|_| key()).collect();
        assert_eq!(keys.len(), 1000);
        assert!(secret_answered(Method::Post, "/api/v1/tokens"));
        assert!(!secret_answered(Method::Delete, "/api/v1/tokens/ci"));
    }
}
