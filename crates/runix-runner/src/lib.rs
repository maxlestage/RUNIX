//! The runner of a machine: it registers with a RUNIX server, asks for the jobs this
//! machine can run, runs them for real with the executor (a fresh clone of the source,
//! an isolated working directory, a container when the job asks for one), streams
//! their lines and reports their results.
//!
//! The server decides which machine gets a job, from the profile the agent detected:
//! a job for a Mac is only ever handed to a Mac.

pub mod advice;
pub mod analytics;
mod awake;
pub mod caching;
pub mod credentials;
pub mod efficiency;
mod folders;
mod looking;
pub mod phases;
pub mod protocol;
mod received;
mod source;
pub use source::same_host;
pub mod tls;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use looking::Looking;
use protocol::{Ask, Assignment, Finish, Heartbeat, Line, Register, Registered, Task};
use protocol::{MOST_FINISH, StoredArtifact, StoredFile};
use runix_executor::{Artifact, End, Event, JobResult, Single, Status, Stream};
use runix_runner_agent::Profile;
use serde::{Deserialize, Serialize};

/// How the agent connects and works.
#[derive(Clone, Debug)]
pub struct Config {
    /// `http://host:port` of the server; for the nodes of a cluster, every one of them,
    /// separated by commas: the agent goes to the one that answers.
    pub server: String,
    /// A registration token of the server.
    pub token: String,
    pub name: String,
    /// Jobs it runs at the same time.
    pub capacity: usize,
    /// Where the sources and logs of the jobs go while they run.
    pub work: PathBuf,
    /// How long it waits at least between two requests for a job when there is nothing to
    /// do: each of them waits on the server until there is one ([`WAIT`]), unless that is a
    /// server of before, which answers at once.
    pub poll: Duration,
    /// Keep the sources and working directories after the jobs.
    pub keep: bool,
    /// The organisations it is reserved to: it takes their jobs only. None: shared.
    pub organisations: Vec<String>,
    /// The projects it is reserved to (`acme/api`): it takes their jobs too.
    pub projects: Vec<String>,
}

/// A connection to the server, as one agent.
#[derive(Clone)]
pub struct Client {
    http: ureq::Agent,
    /// For what may take long: the files, and the results whose files the server reads
    /// again before it answers. Without a limit for the whole, only for each step.
    transfers: ureq::Agent,
    /// The longest a transfer goes without a byte passing.
    stalled: Duration,
    base: String,
    /// Every node it may talk to; `base` is one of them.
    servers: Vec<String>,
    secret: Option<String>,
    /// Why it cannot talk to the server at all (its TLS files), said by every request.
    broken: Option<String>,
    /// The end of the job it works for, past which it asks for nothing.
    end: Option<JobEnd>,
}

/// What ends a job: set once it is cancelled, and when its time is over.
#[derive(Clone)]
struct JobEnd {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl JobEnd {
    /// How it ended, if it did.
    fn reached(&self) -> Option<End> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Some(End::Cancelled);
        }
        self.deadline
            .is_some_and(|d| Instant::now() >= d)
            .then_some(End::TimedOut)
    }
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

/// What a refusal says ([`told`]).
pub fn refusal(answer: &mut ureq::http::Response<ureq::Body>) -> String {
    let code = answer.status().as_u16();
    let text = answer.body_mut().read_to_string().unwrap_or_default();
    told(code, text)
}

/// `text`, the body of an answer of this status, for a person: a page is not of the server,
/// which answers a command in words, but of a proxy before it, and only its title says
/// something.
pub fn told(code: u16, text: String) -> String {
    let start = text.trim_start().get(..5).unwrap_or_default();
    if !start.eq_ignore_ascii_case("<html") && !start.eq_ignore_ascii_case("<!doc") {
        return text;
    }
    let lower = text.to_ascii_lowercase();
    let title = lower.find("<title>").map(|at| at + 7).and_then(|from| {
        let to = lower[from..].find("</title>")? + from;
        Some(text.get(from..to)?.split_whitespace().collect::<Vec<_>>())
    });
    let title = title.map_or_else(|| "a page".to_owned(), |words| words.join(" "));
    let more = match code {
        TOO_LARGE => ": it takes smaller requests only, its settings have to allow larger ones",
        _ => "",
    };
    format!("{title} (said by a proxy before the server{more})")
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unknown => f.write_str("the server does not know this agent"),
            // Not an answer of the server: why this machine cannot ask.
            Error::Refused(0, message) => f.write_str(message),
            Error::Refused(code, message) => write!(f, "refused ({code}): {message}"),
            Error::Unreachable(e) => write!(f, "server unreachable: {e}"),
        }
    }
}

/// The longest a request takes, its answer included; and to reach a server.
const LIMIT: Duration = Duration::from_secs(30);

/// How long an agent accepts that the server keeps its request for a job until there is
/// one: its answer still comes well within [`LIMIT`], and before a proxy in between cuts a
/// request that says nothing (30 seconds, for the hastiest of the usual ones).
pub const WAIT: Duration = Duration::from_secs(20);

/// A request for a job that took this long waited on the server, which knows how to.
const WAITED: Duration = Duration::from_secs(1);

/// How long the requests for a job wait less than [`WAIT`], once a proxy cut some.
const LESS: Duration = Duration::from_secs(60 * 60);

/// The longest a transfer goes without a byte passing.
const STALLED: Duration = Duration::from_secs(60);

/// The bytes a second the server goes through, at the least, before it answers for a
/// file: it hashes it, it copies it to its bucket or gets it from there.
const HANDLED: u64 = 5_000_000;

impl Client {
    pub fn new(server: &str) -> Client {
        Client::limited(server, LIMIT, STALLED)
    }

    fn limited(server: &str, limit: Duration, stalled: Duration) -> Client {
        let (tls, broken) = match tls::config() {
            Ok(tls) => (tls, None),
            Err(e) => (ureq::tls::TlsConfig::default(), Some(e)),
        };
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(limit))
            .http_status_as_error(false)
            .tls_config(tls.clone())
            .build()
            .into();
        let transfers = ureq::Agent::config_builder()
            .timeout_resolve(Some(limit))
            .timeout_connect(Some(limit))
            .timeout_per_write(Some(stalled))
            .timeout_recv_response(Some(stalled))
            .timeout_recv_body(Some(stalled))
            .http_status_as_error(false)
            .tls_config(tls)
            .build()
            .into();
        let servers: Vec<String> = server
            .split(',')
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        Client {
            http,
            transfers,
            stalled,
            base: servers.first().cloned().unwrap_or_default(),
            servers,
            end: None,
            secret: None,
            broken,
        }
    }

    /// The longest the server is waited for when it has `bytes` of files to go through
    /// before it answers: by their size, as a server whose machine died says nothing
    /// either, and another node may take what this one was given.
    fn patience(&self, bytes: u64) -> Duration {
        self.stalled + Duration::from_secs(bytes / HANDLED)
    }

    /// The same, for a job: it asks for nothing once that is cancelled or out of time.
    fn until(&self, cancelled: &Arc<AtomicBool>, deadline: Option<Instant>) -> Client {
        Client {
            end: Some(JobEnd {
                cancelled: cancelled.clone(),
                deadline,
            }),
            ..self.clone()
        }
    }

    /// Whether the job it works for goes on.
    fn goes_on(&self) -> Result<(), Error> {
        match self.end.as_ref().and_then(JobEnd::reached) {
            Some(End::Cancelled) => Err(Error::Refused(0, "the job is cancelled".into())),
            Some(_) => Err(Error::Refused(0, "the job is out of time".into())),
            None => Ok(()),
        }
    }

    /// Whether it can talk to a server at all: not when its TLS files are wrong.
    fn ready(&self) -> Result<(), Error> {
        self.goes_on()?;
        match &self.broken {
            Some(why) => Err(Error::Refused(0, why.clone())),
            None => Ok(()),
        }
    }

    /// The server it talks to now.
    pub fn server(&self) -> &str {
        &self.base
    }

    /// Goes to the next node of the cluster, if it was given several; whether it did.
    pub fn next_server(&mut self) -> bool {
        if self.servers.len() < 2 {
            return false;
        }
        let at = self
            .servers
            .iter()
            .position(|s| *s == self.base)
            .unwrap_or(0);
        self.base = self.servers[(at + 1) % self.servers.len()].clone();
        true
    }

    /// A connection as an agent that registered before, with its secret.
    pub fn resume(server: &str, secret: &str) -> Client {
        Client {
            secret: Some(secret.to_owned()),
            ..Client::new(server)
        }
    }

    /// A new secret for this agent, asked with the one it has, which it then uses. The
    /// one before is still accepted until the new one is used.
    pub fn renew(&mut self) -> Result<protocol::Renewed, Error> {
        let renewed: protocol::Renewed = self
            .post(protocol::RENEW, &serde_json::json!({}))?
            .ok_or_else(|| Error::Refused(204, "no answer".into()))?;
        Ok(renewed)
    }

    /// This agent leaves the server, which refuses its secret from then on.
    pub fn leave(&self) -> Result<(), Error> {
        self.post::<_, serde_json::Value>(protocol::LEAVE, &serde_json::json!({}))
            .map(|_| ())
    }

    /// From now on, this secret.
    pub fn use_secret(&mut self, secret: &str) {
        self.secret = Some(secret.to_owned());
    }

    pub fn register(&mut self, request: &Register) -> Result<Registered, Error> {
        let registered: Registered = self
            .post(protocol::REGISTER, request)?
            .ok_or_else(|| Error::Refused(204, "no answer".into()))?;
        self.secret = Some(registered.secret.clone());
        Ok(registered)
    }

    /// Says the agent is alive, with the jobs it runs and what its machine uses; the
    /// server answers with those of the jobs to stop.
    pub fn heartbeat(
        &self,
        running: Vec<Task>,
        machine: Option<protocol::MachineLoad>,
    ) -> Result<protocol::Beat, Error> {
        self.heartbeat_with(running, machine, Vec::new())
    }

    /// A heartbeat that also gives the lines of its own log written since the last.
    pub fn heartbeat_with(
        &self,
        running: Vec<Task>,
        machine: Option<protocol::MachineLoad>,
        log: Vec<Line>,
    ) -> Result<protocol::Beat, Error> {
        self.beat(&Heartbeat {
            running,
            machine,
            log,
            ..Heartbeat::default()
        })
    }

    fn beat(&self, beat: &Heartbeat) -> Result<protocol::Beat, Error> {
        self.post::<_, protocol::Beat>(protocol::HEARTBEAT, beat)
            .map(Option::unwrap_or_default)
    }

    /// The last word of an agent that stops, its jobs done: the others need not wait for
    /// the server to see that it says nothing any more.
    pub fn stopping(&self) -> Result<(), Error> {
        self.beat(&Heartbeat {
            stopping: true,
            ..Heartbeat::default()
        })
        .map(|_| ())
    }

    /// The next job for this machine, if there is one.
    pub fn next(&self) -> Result<Option<Assignment>, Error> {
        self.next_within(Duration::ZERO)
    }

    /// The next job for this machine, waited for on the server up to `wait` (in whole
    /// seconds, [`WAIT`] at most).
    pub fn next_within(&self, wait: Duration) -> Result<Option<Assignment>, Error> {
        self.next_having(wait, None)
    }

    /// The same, of an agent that says the jobs it has: one the server gave it that is not
    /// among them never reached it ([`Ask::has`]).
    pub fn next_having(
        &self,
        wait: Duration,
        has: Option<Vec<Task>>,
    ) -> Result<Option<Assignment>, Error> {
        let wait = wait.min(WAIT).as_secs();
        self.post(protocol::NEXT, &Ask { wait, has })
    }

    pub fn lines(&self, task: Task, lines: &[Line]) -> Result<(), Error> {
        self.post::<_, serde_json::Value>(&protocol::lines(task), &lines)
            .map(|_| ())
    }

    /// Lines of attempt `attempt`, the first being line `from` of what was sent for it:
    /// sent again (the answer lost, the server restarted), they are kept once.
    pub fn lines_from(
        &self,
        task: Task,
        attempt: u32,
        from: u64,
        lines: &[Line],
    ) -> Result<(), Error> {
        self.post::<_, serde_json::Value>(&protocol::lines_from(task, attempt, from), &lines)
            .map(|_| ())
    }

    /// What was typed in the shell of a job run to be debugged since the last time.
    pub fn typed(&self, task: Task, attempt: u32) -> Result<protocol::Typed, Error> {
        self.post::<_, protocol::Typed>(
            &protocol::agent_input(task, attempt),
            &serde_json::json!({}),
        )
        .map(Option::unwrap_or_default)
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
        self.post::<_, serde_json::Value>(
            &protocol::finish(task),
            &Finish {
                result,
                attempt: None,
                artifacts,
                cache: None,
            },
        )
        .map(|_| ())
    }

    /// The result of attempt `attempt` of a job: sent again, it is received once.
    pub fn report(
        &self,
        task: Task,
        attempt: u32,
        result: JobResult,
        artifacts: Vec<protocol::StoredArtifact>,
    ) -> Result<(), Error> {
        self.report_cached(task, attempt, result, artifacts, None)
    }

    /// [`Client::report`], with the entry its cache recorded, for the shared cache.
    pub fn report_cached(
        &self,
        task: Task,
        attempt: u32,
        result: JobResult,
        artifacts: Vec<protocol::StoredArtifact>,
        cache: Option<runix_cache::Entry>,
    ) -> Result<(), Error> {
        let finish = Finish {
            // Its artifacts are named once, as the server keeps them.
            result: JobResult {
                artifacts: Vec::new(),
                ..result
            },
            attempt: Some(attempt),
            artifacts,
            cache,
        };
        // Not even sent: a server that stops reading may not be heard saying so.
        let mut written = Written(0);
        if serde_json::to_writer(&mut written, &finish).is_err() || written.0 > MOST_FINISH {
            let why = format!("{} MB of reports and of names of files", written.0 >> 20);
            return Err(Error::Refused(TOO_LARGE, why));
        }
        // The server may read the files of its artifacts again before it answers.
        let files: u64 = (finish.artifacts.iter())
            .flat_map(|a| a.files.iter().map(|f| f.size))
            .sum();
        let request = self
            .transfers
            .post(format!("{}{}", self.base, protocol::finish(task)))
            .config()
            .timeout_recv_response(Some(self.patience(files)))
            .build();
        self.post_with::<_, serde_json::Value>(request, &finish)
            .map(|_| ())
    }

    /// Of these SHA-256, the files the server does not have yet.
    pub fn missing(&self, sha256: &[String]) -> Result<Vec<String>, Error> {
        let mut missing = Vec::new();
        for some in sha256.chunks(ASKED) {
            missing.extend(
                self.post::<_, Vec<String>>(protocol::BLOBS_MISSING, &some)?
                    .unwrap_or_default(),
            );
        }
        Ok(missing)
    }

    /// Sends a file of an artifact, under its SHA-256: compressed (gzip) when that makes
    /// it smaller. The bytes that went. It takes the time it takes, as long as bytes go.
    ///
    /// A large one that is cut goes on from what came of it, for as long as more of it does
    /// each time.
    pub fn upload(&self, sha256: &str, path: &Path) -> Result<u64, Error> {
        let unreadable = |e: std::io::Error| Error::Refused(0, format!("{}: {e}", path.display()));
        if std::fs::metadata(path).map_err(unreadable)?.len() < GONE_ON {
            return paced(|| self.file(sha256, path, 0));
        }
        let mut from = self.begun(sha256)?;
        let mut stuck = 0;
        loop {
            let cut = match paced(|| self.file(sha256, path, from)) {
                Err(e @ Error::Unreachable(_)) if stuck < 3 => e,
                // Not what came before, or not this file: whole, once.
                Err(Error::Refused(409 | 422, _)) if from > 0 => {
                    from = 0;
                    stuck = 3;
                    continue;
                }
                done => return done,
            };
            stuck += 1;
            // The server has to see that it was cut, or to be there again.
            std::thread::sleep(Duration::from_secs(stuck));
            match self.begun(sha256) {
                Ok(came) if came > from => (from, stuck) = (came, 0),
                Ok(came) => from = came,
                Err(Error::Unreachable(_)) if stuck < 3 => {}
                Err(Error::Unreachable(_)) => return Err(cut),
                Err(e) => return Err(e),
            }
        }
    }

    /// How many bytes of a file came before this agent was cut as it sent them; none for a
    /// server older than this.
    fn begun(&self, sha256: &str) -> Result<u64, Error> {
        self.ready()?;
        let mut request = self
            .http
            .get(format!("{}{}", self.base, protocol::blob(sha256)));
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let mut answer = request
            .call()
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        match answer.status().as_u16() {
            200 => answer
                .body_mut()
                .read_json()
                .map_err(|e| Error::Unreachable(e.to_string())),
            401 => Err(Error::Unknown),
            code @ (429 | 502..=504) => {
                Err(Error::Unreachable(format!("{} answers {code}", self.base)))
            }
            _ => Ok(0),
        }
    }

    /// Sends a file, from this byte of it on.
    fn file(&self, sha256: &str, path: &Path, from: u64) -> Result<Result<u64, Duration>, Error> {
        let unreadable = |e: std::io::Error| Error::Refused(0, format!("{}: {e}", path.display()));
        let gzip = runix_artifacts::transfer::compressible(path).map_err(unreadable)?;
        let mut file = std::fs::File::open(path).map_err(unreadable)?;
        let size = file.metadata().map_err(unreadable)?.len();
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(from)).map_err(unreadable)?;
        let body: Box<dyn std::io::Read + Send> = if gzip {
            Box::new(runix_artifacts::transfer::gzip_of(file))
        } else {
            Box::new(file)
        };
        self.blob(sha256, from, body, size, gzip)
    }

    /// Sends a blob held in memory, as it is.
    pub fn upload_bytes(&self, sha256: &str, bytes: Vec<u8>) -> Result<u64, Error> {
        let size = bytes.len() as u64;
        let bytes: Arc<[u8]> = bytes.into();
        paced(|| {
            let body = std::io::Cursor::new(bytes.clone());
            self.blob(sha256, 0, Box::new(body), size, false)
        })
    }

    /// Sends small files in one request, each under its SHA-256; the bytes that went.
    /// Refused (404, 405) by a server older than this: they go one by one.
    pub fn upload_together(&self, files: &[(&str, &Path)]) -> Result<u64, Error> {
        let unreadable = |e: std::io::Error| Error::Refused(0, format!("a small file: {e}"));
        let lot = runix_artifacts::transfer::bundle(files).map_err(unreadable)?;
        let size = lot.len() as u64;
        let packed = runix_artifacts::transfer::smaller(&lot).map_err(unreadable)?;
        let gzip = packed.is_some();
        let bytes: Arc<[u8]> = packed.unwrap_or(lot).into();
        let url = format!("{}{}", self.base, protocol::BLOBS_TOGETHER);
        paced(|| {
            let body = std::io::Cursor::new(bytes.clone());
            self.transfer(self.transfers.post(&url), Box::new(body), size, gzip)
        })
    }

    /// Sends the blob of `size` bytes `body` reads, from its byte `from` on, compressed when
    /// `gzip`; how long to wait first when the server has had too many requests.
    fn blob(
        &self,
        sha256: &str,
        from: u64,
        body: Box<dyn std::io::Read + Send>,
        size: u64,
        gzip: bool,
    ) -> Result<Result<u64, Duration>, Error> {
        let mut url = format!("{}{}", self.base, protocol::blob(sha256));
        if from > 0 {
            url.push_str(&format!("?from={from}"));
        }
        self.transfer(self.transfers.put(url), body, size, gzip)
    }

    /// Sends, by `request`, the files of `size` bytes `body` reads.
    fn transfer(
        &self,
        request: ureq::RequestBuilder<ureq::typestate::WithBody>,
        body: Box<dyn std::io::Read + Send>,
        size: u64,
        gzip: bool,
    ) -> Result<Result<u64, Duration>, Error> {
        let sent = Arc::new(std::sync::atomic::AtomicU64::new(0));
        self.ready()?;
        // Once the server has the whole file, it puts it in its bucket, then answers.
        let mut request = request
            .config()
            .timeout_recv_response(Some(self.patience(size)))
            .build()
            .header("Content-Type", "application/octet-stream");
        if gzip {
            request = request.header("Content-Encoding", runix_artifacts::transfer::GZIP);
        }
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let mut response = request
            .send(ureq::SendBody::from_owned_reader(Counted {
                inner: body,
                sent: sent.clone(),
            }))
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        match response.status().as_u16() {
            200..=299 => Ok(Ok(sent.load(Ordering::Relaxed))),
            401 => Err(Error::Unknown),
            429 => {
                let after = response.headers().get("Retry-After");
                let seconds = after.and_then(|v| v.to_str().ok()?.parse().ok());
                Ok(Err(Duration::from_secs(seconds.unwrap_or(1))))
            }
            code @ 502..=504 => Err(Error::Unreachable(format!("{} answers {code}", self.base))),
            code => Err(Error::Refused(code, refusal(&mut response))),
        }
    }

    /// Of the folders the server keeps for the job of `task`, the archive of `key`, or
    /// else its newest; none when it keeps none.
    pub fn folders(&self, task: Task, key: &str) -> Result<Option<protocol::FolderArchive>, Error> {
        self.ready()?;
        let mut request = self
            .http
            .get(format!("{}{}", self.base, protocol::folders(task)))
            .query("key", key);
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let mut response = request
            .call()
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        match response.status().as_u16() {
            200 => response
                .body_mut()
                .read_json()
                .map(Some)
                .map_err(|e| Error::Unreachable(e.to_string())),
            404 => Ok(None),
            401 => Err(Error::Unknown),
            code => Err(Error::Refused(code, refusal(&mut response))),
        }
    }

    /// The file of an archive [`Client::folders`] gave, or one of its pieces, of `size`
    /// bytes at most, checked against its SHA-256.
    pub fn folder_file(&self, task: Task, sha256: &str, size: u64) -> Result<Vec<u8>, Error> {
        use std::io::Read;
        // The first byte comes once the server has got the whole file from its bucket and
        // checked it. One limit for each read: the client has no other for the body than
        // its whole time.
        let patience = self.patience(size);
        self.ready()?;
        let mut request = self
            .transfers
            .get(format!(
                "{}{}",
                self.base,
                protocol::folder_file(task, sha256)
            ))
            .config()
            .timeout_recv_response(Some(patience))
            .timeout_recv_body(None)
            .timeout_per_read(Some(patience))
            .build();
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let mut response = request
            .call()
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        match response.status().as_u16() {
            200 => {}
            // Too many requests, a server that restarts: later.
            code @ (429 | 502..=504) => {
                return Err(Error::Unreachable(format!("{} answers {code}", self.base)));
            }
            code => {
                return Err(Error::Refused(code, refusal(&mut response)));
            }
        }
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(size.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        if bytes.len() as u64 > size {
            return Err(Error::Refused(0, format!("more than its {size} bytes")));
        }
        let got = runix_artifacts::sha256_of_bytes(&bytes);
        if got != sha256 {
            return Err(Error::Refused(
                0,
                format!("what was received has the SHA-256 {got}, not {sha256}"),
            ));
        }
        Ok(bytes)
    }

    /// Tells the server of the archive of folders this agent kept for the job of
    /// `task`, its file sent first; the archives the server forgot for it.
    pub fn keep_folders(
        &self,
        task: Task,
        archive: &protocol::FolderArchive,
    ) -> Result<Vec<String>, Error> {
        self.post::<_, protocol::FoldersKept>(&protocol::folders(task), archive)
            .map(|kept| kept.unwrap_or_default().forgotten)
    }

    fn post<B: serde::Serialize, T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<Option<T>, Error> {
        self.post_with(self.http.post(format!("{}{path}", self.base)), body)
    }

    fn post_with<B: serde::Serialize, T: serde::de::DeserializeOwned>(
        &self,
        mut request: ureq::RequestBuilder<ureq::typestate::WithBody>,
        body: &B,
    ) -> Result<Option<T>, Error> {
        self.ready()?;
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
            // A proxy in front of a server that restarts, or too many requests: later.
            429 | 502..=504 => Err(Error::Unreachable(format!(
                "{} answers {status}",
                self.base
            ))),
            _ => Err(Error::Refused(status, refusal(&mut response))),
        }
    }
}

/// A file of this size, cut on its way to the server, goes on from what came of it.
const GONE_ON: u64 = 1 << 20;

/// How many files the server is asked about in one request.
const ASKED: usize = 10_000;

/// Sends one file, again when the server has had too many requests, once it said to wait:
/// thousands of small ones are no reason to begin again from the first. Not for ever.
fn paced(mut send: impl FnMut() -> Result<Result<u64, Duration>, Error>) -> Result<u64, Error> {
    let mut waited = Duration::ZERO;
    loop {
        match send()? {
            Ok(sent) => return Ok(sent),
            Err(_) if waited > Duration::from_secs(120) => {
                return Err(Error::Unreachable(
                    "the server has too many requests (429)".into(),
                ));
            }
            Err(wait) => {
                let wait = wait.clamp(Duration::from_millis(200), REGISTER_WAIT);
                std::thread::sleep(wait);
                waited += wait;
            }
        }
    }
}

/// Rung by the threads of an agent as they end: its loop turns at once.
#[derive(Default)]
struct Bell {
    rung: Mutex<bool>,
    heard: Condvar,
}

impl Bell {
    fn ring(&self) {
        if let Ok(mut rung) = self.rung.lock() {
            *rung = true;
        }
        self.heard.notify_all();
    }

    /// Waits until it rings, or up to `limit`; less when `stop` is set, which rings
    /// nothing.
    fn wait(&self, limit: Duration, stop: Option<&AtomicBool>) {
        let until = Instant::now() + limit;
        let Ok(mut rung) = self.rung.lock() else {
            return std::thread::sleep(limit.min(Duration::from_millis(5)));
        };
        while !*rung && !stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            rung = match self.heard.wait_timeout(rung, left.min(STOPS)) {
                Ok((rung, _)) => rung,
                Err(_) => return,
            };
        }
        *rung = false;
    }
}

/// How often an agent that waits looks whether it is asked to stop.
const STOPS: Duration = Duration::from_millis(200);

/// Something done on a thread of its own, which rings once it is over.
struct Aside<T> {
    handle: JoinHandle<T>,
    over: Arc<AtomicBool>,
    since: Instant,
}

/// Dropped as the thread ends, a panic included.
struct Ringer(Arc<Bell>, Arc<AtomicBool>);

impl Drop for Ringer {
    fn drop(&mut self) {
        self.1.store(true, Ordering::Release);
        self.0.ring();
    }
}

impl<T: Send + 'static> Aside<T> {
    fn start(bell: &Arc<Bell>, what: impl FnOnce() -> T + Send + 'static) -> Aside<T> {
        let over = Arc::new(AtomicBool::new(false));
        let ringer = Ringer(bell.clone(), over.clone());
        Aside {
            handle: std::thread::spawn(move || {
                let _ringer = ringer;
                what()
            }),
            over,
            since: Instant::now(),
        }
    }

    fn is_over(&self) -> bool {
        self.over.load(Ordering::Acquire)
    }

    /// What it gave, once it is over; an error when it panicked.
    fn join(self) -> std::thread::Result<T> {
        self.handle.join()
    }
}

/// A request for a job, on its way or waiting on the server.
type Asking = Aside<Result<Option<Assignment>, Error>>;

/// The folders of a job foreseen, on their way ([`folders::ahead`]).
struct Preparing {
    task: Task,
    given_up: Arc<AtomicBool>,
    run: Aside<Result<Option<String>, Error>>,
}

/// A job running on this machine.
struct Running {
    run: Aside<JobResult>,
    attempt: u32,
    /// The lines it printed that the server has not received yet.
    lines: Arc<Mutex<Vec<Line>>>,
    /// Lines the server received.
    sent: u64,
    /// Its folder: the source, the logs and what the job kept.
    dir: PathBuf,
    /// Set when the server says it was cancelled.
    cancel: Arc<AtomicBool>,
    /// Where its cache records its result, when it keeps one.
    share: Option<Share>,
    /// Run to be debugged: where what is typed in its shell goes, until it ends.
    typed: Option<std::sync::mpsc::Sender<String>>,
}

/// Where the cache of a job records its result on this machine: what the agent shares
/// with the server once the job passed.
struct Share {
    cache: PathBuf,
    key: String,
    run: u32,
    /// The run whose result the server gave this machine for this job.
    seeded: Option<u32>,
}

impl Share {
    fn of(assignment: &Assignment, dir: &Path) -> Option<Share> {
        assignment.job.cache.as_ref()?;
        Some(Share {
            cache: cache_dir(dir, &assignment.source.repository),
            key: runix_cache::Cache::key(
                &assignment.job.id,
                std::env::consts::OS,
                &runix_workflow::normalize_arch(std::env::consts::ARCH),
            ),
            run: u32::try_from(assignment.task.pipeline).unwrap_or(u32::MAX),
            seeded: None,
        })
    }

    /// The entry the server shares, put in the cache of this machine unless it holds
    /// a newer one: the executor decides from it, and says why.
    fn seed(&mut self, entry: &runix_cache::Entry) -> Option<String> {
        let cache = runix_cache::Cache::in_dir(self.cache.clone());
        if cache
            .get(&self.key)
            .is_some_and(|local| local.at >= entry.at)
        {
            return None;
        }
        cache.store(&self.key, entry).ok()?;
        self.seeded = Some(entry.run);
        Some(format!(
            "shared cache: the server has the result of run #{} of this job, on a machine like this one",
            entry.run
        ))
    }

    /// The entry recorded by this run, if it passed and kept no artifact (another
    /// machine would not have its files).
    fn recorded(&self) -> Option<runix_cache::Entry> {
        let entry = runix_cache::Cache::in_dir(self.cache.clone()).get(&self.key)?;
        let kept = match &entry.artifacts {
            serde_json::Value::Null => false,
            serde_json::Value::Array(a) => !a.is_empty(),
            _ => true,
        };
        (entry.run == self.run && !kept).then_some(entry)
    }
}

/// A job that ended, until the server has its result: kept through a server that
/// does not answer, and sent again (it is received once).
struct Ended {
    task: Task,
    attempt: u32,
    result: JobResult,
    lines: Arc<Mutex<Vec<Line>>>,
    sent: u64,
    /// Its artifacts as the server keeps them, once their files were sent.
    stored: Option<Vec<StoredArtifact>>,
    dir: PathBuf,
    share: Option<Share>,
    /// How many times its delivery failed, and when it did last.
    tries: u32,
    failed: Option<Instant>,
}

/// The folder, in the working folder of an agent, where the results the server does
/// not have yet are kept: delivered at its next start if it stops before.
pub const QUEUE: &str = "queue";

/// A result kept on disk until the server has it.
#[derive(Serialize, Deserialize)]
struct Queued {
    task: Task,
    attempt: u32,
    result: JobResult,
    /// The lines the server does not have yet, and how many it has.
    lines: Vec<Line>,
    sent: u64,
    stored: Option<Vec<StoredArtifact>>,
    dir: PathBuf,
}

impl Ended {
    fn file(queue: &Path, task: Task, attempt: u32) -> PathBuf {
        queue.join(format!("{}-{}-{attempt}.json", task.pipeline, task.job))
    }

    /// Kept in `queue`, written whole then put in its place.
    fn keep(&self, queue: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(queue)?;
        let queued = Queued {
            task: self.task,
            attempt: self.attempt,
            result: self.result.clone(),
            lines: self.lines.lock().map(|l| l.clone()).unwrap_or_default(),
            sent: self.sent,
            stored: self.stored.clone(),
            dir: self.dir.clone(),
        };
        let path = Ended::file(queue, self.task, self.attempt);
        let partial = path.with_extension("json.partial");
        std::fs::write(&partial, serde_json::to_vec(&queued)?)?;
        std::fs::rename(partial, path)
    }

    /// The results kept in `queue`, oldest pipeline and job first.
    fn kept(queue: &Path) -> Vec<Ended> {
        let Ok(entries) = std::fs::read_dir(queue) else {
            return Vec::new();
        };
        let mut kept: Vec<Ended> = entries
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| serde_json::from_slice::<Queued>(&std::fs::read(e.path()).ok()?).ok())
            .map(|q| Ended {
                task: q.task,
                attempt: q.attempt,
                result: q.result,
                lines: Arc::new(Mutex::new(q.lines)),
                sent: q.sent,
                stored: q.stored,
                dir: q.dir,
                share: None,
                tries: 0,
                failed: None,
            })
            .collect();
        kept.sort_by_key(|e| (e.task.pipeline, e.task.job, e.attempt));
        kept
    }

    /// Without what its reports hold, for a server that takes less: what to say of it; none
    /// when they hold nothing.
    fn without_reports(&mut self, why: &str) -> Option<String> {
        let r = &mut self.result;
        let mut left = Vec::new();
        if !r.tests.is_empty() {
            left.push("tests".to_owned());
            r.tests = Vec::new();
        }
        for (name, there) in [
            ("coverage", r.coverage.take().is_some()),
            ("findings", r.findings.take().is_some()),
            ("mutants", r.mutants.take().is_some()),
            ("measures", r.measures.take().is_some()),
        ] {
            left.extend(there.then(|| name.to_owned()));
        }
        (!left.is_empty()).then(|| {
            format!(
                "reports not kept ({}): larger than the server takes: {why}",
                left.join(", ")
            )
        })
    }

    /// Without its artifacts, as a last resort: it fails for it, had it passed.
    fn without_artifacts(&mut self, why: &str) -> Option<String> {
        let files: usize = (self.stored.iter().flatten()).map(|a| a.files.len()).sum();
        if files == 0 {
            return None;
        }
        self.stored = Some(Vec::new());
        let mut note = format!(
            "artifacts not kept: the names of their {files} file(s) are larger than the server takes: {why}"
        );
        self.fails_for_it(&mut note);
        Some(note)
    }

    /// A job that passed would be green without what it was to give.
    fn fails_for_it(&mut self, note: &mut String) {
        if self.result.status == Status::Passed {
            note.push_str(" (the job fails for it)");
            self.result.status = Status::Failed {
                step: 0,
                code: None,
            };
        }
    }

    /// What it is called in the log of the agent.
    fn name(&self) -> String {
        format!(
            "the result of {} (pipeline #{}, attempt {})",
            self.result.id, self.task.pipeline, self.attempt
        )
    }

    /// Whether to deliver it now: never tried, or the server answered since it failed
    /// (`heard`), and it waited longer each time.
    fn due(&self, heard: Option<Instant>, poll: Duration) -> bool {
        self.failed.is_none_or(|failed| {
            heard.is_some_and(|at| at > failed)
                && failed.elapsed() >= poll * 2u32.saturating_pow(self.tries).min(30)
        })
    }
}

/// How many results an agent delivers at the same time: a small one does not wait for the
/// gigabytes of another.
const DELIVERIES: usize = 4;

/// How many times the delivery of a result is tried while the server answers everything
/// else: beyond, its files are not going to pass, or its result is not.
const TRIES: u32 = 10;

/// A result on its way to the server, on a thread of its own: however long its files
/// take, the agent says it is alive and works on.
struct Delivery {
    task: Task,
    /// The folder of its job, in use until it is delivered.
    dir: PathBuf,
    /// The lines the server had before, and whether it had its artifacts.
    before: (u64, bool),
    /// The result, what happened to it, and what to say of it.
    sending: Aside<(Ended, Result<(), Error>, Vec<String>)>,
}

impl Delivery {
    fn start(client: Client, mut job: Ended, bell: &Arc<Bell>) -> Delivery {
        Delivery {
            task: job.task,
            dir: job.dir.clone(),
            before: (job.sent, job.stored.is_some()),
            sending: Aside::start(bell, move || {
                let said = std::cell::RefCell::new(Vec::new());
                let done = deliver(&client, &mut job, &|text| {
                    said.borrow_mut().push(text.to_owned());
                });
                (job, done, said.into_inner())
            }),
        }
    }
}

/// How long the next job waits to be asked for the result just sent: most take a moment,
/// and it is then asked for with that one done.
const FIRST: Duration = Duration::from_millis(500);

/// Delivers a result to the server: the files of its artifacts first, then its last
/// lines, then the result itself.
fn deliver(client: &Client, job: &mut Ended, say: &dyn Fn(&str)) -> Result<(), Error> {
    if job.stored.is_none() {
        let mut stored = Vec::new();
        // Those of a job that failed too: what it keeps to tell why.
        if matches!(
            job.result.status,
            Status::Passed | Status::Failed { .. } | Status::TimedOut { .. }
        ) && !job.result.artifacts.is_empty()
        {
            let last = job.tries + 1 >= TRIES;
            let note = match upload(client, &job.result.artifacts) {
                Ok((artifacts, sent)) => {
                    let files: usize = artifacts.iter().map(|a| a.files.len()).sum();
                    stored = artifacts;
                    format!(
                        "{} sent to the server ({files} file{}; {})",
                        if stored.len() == 1 {
                            "1 artifact".to_owned()
                        } else {
                            format!("{} artifacts", stored.len())
                        },
                        if files == 1 { "" } else { "s" },
                        went(&sent)
                    )
                }
                Err(Error::Unknown) => return Err(Error::Unknown),
                // Sent again when the server answers (500: it could not keep them, its
                // bucket did not answer).
                Err(e @ (Error::Unreachable(_) | Error::Refused(500, _))) if !last => {
                    return Err(e);
                }
                Err(e) => {
                    let tried = match last {
                        true => format!(", tried {TRIES} times"),
                        false => String::new(),
                    };
                    let mut note = format!("artifacts not sent{tried}: {e}");
                    job.fails_for_it(&mut note);
                    note
                }
            };
            if let Ok(mut lines) = job.lines.lock() {
                lines.push(Line::now(Stream::Runix, note));
            }
        }
        job.stored = Some(stored);
    }
    given_back(
        flush(
            client,
            job.task,
            job.attempt,
            &job.lines,
            &mut job.sent,
            Duration::MAX,
            say,
        ),
        say,
    )?;
    let recorded = (job.result.status == Status::Passed)
        .then(|| job.share.as_ref().and_then(Share::recorded))
        .flatten();
    let report = |job: &Ended| {
        client.report_cached(
            job.task,
            job.attempt,
            job.result.clone(),
            job.stored.clone().unwrap_or_default(),
            recorded.clone(),
        )
    };
    let mut done = report(job);
    // Larger than the server takes, or than a proxy before it does: dropped, it would be run
    // again, for the same end. It goes without its reports, then without its artifacts.
    for slim in [Ended::without_reports, Ended::without_artifacts] {
        let Err(Error::Refused(TOO_LARGE, why)) = &done else {
            break;
        };
        let Some(note) = slim(job, why) else {
            continue;
        };
        if let Ok(mut lines) = job.lines.lock() {
            lines.push(Line::now(Stream::Runix, note));
        }
        let (task, attempt) = (job.task, job.attempt);
        let sent = flush(
            client,
            task,
            attempt,
            &job.lines,
            &mut job.sent,
            Duration::MAX,
            say,
        );
        given_back(sent, say)?;
        done = report(job);
    }
    given_back(done, say)
}

/// What a server, or a proxy before it, answers to what is larger than it reads.
const TOO_LARGE: u16 = 413;

/// The size of what is written, that goes nowhere.
struct Written(usize);

impl std::io::Write for Written {
    fn write(&mut self, some: &[u8]) -> std::io::Result<usize> {
        self.0 += some.len();
        Ok(some.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What is read of a body, counted as it goes.
struct Counted {
    inner: Box<dyn std::io::Read + Send>,
    sent: Arc<std::sync::atomic::AtomicU64>,
}

impl std::io::Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buffer)?;
        self.sent.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// The files of artifacts that went to the server: how many, their size, and the bytes
/// that went (less when compressed).
#[derive(Default)]
struct Sent {
    files: usize,
    size: u64,
    wire: u64,
}

/// Whether a file is a program that runs, where files say it.
fn runs(about: &std::fs::Metadata) -> Option<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(about.permissions().mode() & 0o100 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = about;
        None
    }
}

/// Sends the files of the artifacts the server does not have yet; the artifacts as
/// the server keeps them, and what went.
fn upload(client: &Client, artifacts: &[Artifact]) -> Result<(Vec<StoredArtifact>, Sent), Error> {
    let mut stored = Vec::new();
    let mut paths: HashMap<String, PathBuf> = HashMap::new();
    for artifact in artifacts {
        let mut files = Vec::new();
        for (path, sha256) in &artifact.files {
            let full = artifact.dir.join(path);
            let about = std::fs::metadata(&full)
                .map_err(|e| Error::Refused(0, format!("{}: {e}", full.display())))?;
            let size = about.len();
            paths.insert(sha256.clone(), full);
            files.push(StoredFile {
                hashes: Default::default(),
                executable: runs(&about),
                path: path.clone(),
                sha256: sha256.clone(),
                size,
            });
        }
        stored.push(StoredArtifact {
            name: artifact.name.clone(),
            files: files.into(),
            kept_at: None,
            expires_at: None,
            leaks: Vec::new(),
            signature: None,
        });
    }
    let all: Vec<String> = paths.keys().cloned().collect();
    let mut missing = client.missing(&all)?;
    let mut sent = Sent::default();
    let mut one_by_one = false;
    while !missing.is_empty() {
        let asked = Instant::now();
        let mut files = Vec::with_capacity(missing.len());
        for sha256 in &missing {
            let path = paths.get(sha256).ok_or_else(|| {
                Error::Refused(0, format!("the server asked for an unknown file {sha256}"))
            })?;
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            files.push((sha256.as_str(), path.as_path(), size));
        }
        for lot in lots(files) {
            // One of thousands, cut on its way (a server that has too many requests may
            // close before it reads the file): the same one again, a moment later.
            let again = |some: bool, send: &dyn Fn() -> Result<u64, Error>| {
                let mut tries = 0;
                loop {
                    match send() {
                        Err(Error::Unreachable(_)) if some && tries < 5 => {
                            tries += 1;
                            std::thread::sleep(Duration::from_secs(1));
                        }
                        went => return went,
                    }
                }
            };
            if lot.len() > 1 && !one_by_one {
                let named: Vec<(&str, &Path)> = lot.iter().map(|(s, p, _)| (*s, *p)).collect();
                match again(sent.files > 0, &|| client.upload_together(&named)) {
                    Ok(wire) => {
                        sent.wire += wire;
                        sent.files += lot.len();
                        sent.size += lot.iter().map(|(_, _, size)| size).sum::<u64>();
                        continue;
                    }
                    // One by one: a server older than this, or one of them is refused, and
                    // is named.
                    Err(Error::Refused(..)) => one_by_one = true,
                    Err(e) => return Err(e),
                }
            }
            for (sha256, path, size) in lot {
                sent.wire += again(sent.files > 0, &|| client.upload(sha256, path))?;
                sent.files += 1;
                sent.size += size;
            }
        }
        // The server forgets, after an hour, a file no result has named yet: when they
        // took long, whether it still has the first ones.
        missing = if asked.elapsed() < Duration::from_secs(600) {
            Vec::new()
        } else {
            client.missing(&all)?
        };
    }
    Ok((stored, sent))
}

/// A size, as a person reads it.
fn size(bytes: u64) -> String {
    match bytes {
        b if b < 1 << 10 => format!("{b} B"),
        b if b < 1 << 20 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1 << 20) as f64),
    }
}

/// Files to send (SHA-256, path, size), those that go in one request together: the small
/// ones, as many as it takes; each of the others alone.
fn lots<'a>(files: Vec<(&'a str, &'a Path, u64)>) -> Vec<Vec<(&'a str, &'a Path, u64)>> {
    use runix_artifacts::transfer::{LOT, LOT_FILES, SMALL_FILE};
    let (small, large): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.2 <= SMALL_FILE);
    let mut lots: Vec<Vec<_>> = Vec::new();
    let mut size = 0;
    for file in small {
        // Its SHA-256 and its size go too.
        let takes = file.2 + 80;
        match lots.last_mut() {
            Some(lot) if lot.len() < LOT_FILES && size + takes <= LOT => {
                lot.push(file);
                size += takes;
            }
            _ => {
                lots.push(vec![file]);
                size = takes;
            }
        }
    }
    lots.extend(large.into_iter().map(|file| vec![file]));
    lots
}

/// What went of them: nothing new, as it was, or compressed.
fn went(sent: &Sent) -> String {
    match sent {
        Sent { files: 0, .. } => "the server had them all".into(),
        Sent {
            size: whole, wire, ..
        } if wire < whole => format!("{} new, {} sent compressed", new(sent), size(*wire)),
        _ => format!("{} new", new(sent)),
    }
}

fn new(sent: &Sent) -> String {
    format!(
        "{} file{} of {}",
        sent.files,
        if sent.files == 1 { "" } else { "s" },
        size(sent.size)
    )
}

/// The longest an agent waits before it tries again to reach a server that does not
/// answer.
pub const REGISTER_WAIT: Duration = Duration::from_secs(30);

/// The lines of its own log an agent keeps for the server while it cannot give them.
const OUTBOX: usize = 500;

/// Registers (waiting for its server while it does not answer), then works until `stop`
/// is set; the jobs that are running then are
/// finished and reported before it returns. `say` receives what the agent does.
pub fn serve(
    config: &Config,
    profile: &Profile,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
) -> Result<(), Error> {
    serve_with(
        config,
        profile,
        stop,
        say,
        real(None, profile.most, Default::default()),
    )
}

/// How an agent plays a job handed to it: its assignment, its folder, whether to keep
/// the folder, and where to put the lines it writes. The real agent runs it with the
/// executor; a simulated agent plays it.
/// The flag it gets is set when the job is cancelled: it stops, and ends cancelled.
/// A job run to be debugged gets what is typed in its shell.
pub type Play = Arc<
    dyn Fn(
            &Assignment,
            &Path,
            bool,
            Arc<Mutex<Vec<Line>>>,
            Arc<AtomicBool>,
            Option<Arc<runix_executor::Input>>,
            &Client,
        ) -> JobResult
        + Send
        + Sync,
>;

/// [`serve`], with another way to play the jobs.
pub fn serve_with(
    config: &Config,
    profile: &Profile,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
    play: Play,
) -> Result<(), Error> {
    serve_as(config, profile, None, stop, say, play)
}

/// The identity of an agent registered with a server, kept by its machine (readable by
/// its owner only): its restarts are the same agent (its state, paused or not, its
/// history), and need no registration token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    /// The server it registered with.
    pub server: String,
    pub agent: String,
    /// Its credential.
    pub secret: String,
    pub offline_after: u64,
    /// What it registered as (its name, capacity, organisations and machine, without the
    /// token), as SHA-256: when that changes, it registers again.
    pub registered_as: String,
    /// Every how many seconds it renews its secret; 0: never.
    #[serde(default)]
    pub renew_every: u64,
    /// When it got its secret (seconds since 1970): renewed once `renew_every` went by.
    #[serde(default)]
    pub since: u64,
    /// The most its owner gives a job, as it registered: what `runix agent run` holds its
    /// jobs to when it is resumed without a token, nor these limits.
    #[serde(default, skip_serializing_if = "runix_executor::Most::is_all")]
    pub most: runix_executor::Most,
    /// The name and the jobs at the same time it registered with: those of
    /// `runix agent run` resumed without a token that does not say them. None: registered
    /// by a version that did not keep them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<usize>,
}

/// The file of the identity of an agent, in its working folder.
pub const IDENTITY: &str = "agent.json";

/// The file, beside its identity, that an agent holds locked as long as it runs.
pub const LOCK: &str = "agent.lock";

/// The identity of an agent, held by one program at a time: two agents with one secret
/// would take each other's jobs, and refuse each other's renewals. Let go when dropped,
/// or when its program ends, however it ends.
pub struct Claim {
    _file: Option<std::fs::File>,
}

/// Holds the identity kept in the folder `work`; refused while another agent does.
pub fn claim(work: &Path) -> Result<Claim, Error> {
    let path = work.join(LOCK);
    let file = std::fs::create_dir_all(work)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
        })
        .map_err(|e| Error::Refused(0, format!("{}: {e}", path.display())))?;
    match file.try_lock() {
        Ok(()) => Ok(Claim { _file: Some(file) }),
        Err(std::fs::TryLockError::WouldBlock) => Err(Error::Refused(
            0,
            format!(
                "another agent runs in {}: stop it first (runix agent stop, when it is the service of this machine), or give this one a folder of its own with --work",
                work.display()
            ),
        )),
        // A file system that cannot lock: as it was before there was a lock.
        Err(std::fs::TryLockError::Error(_)) => Ok(Claim { _file: None }),
    }
}

/// [`claim`], for the identity kept in `path`.
fn claim_of(path: &Path) -> Result<Claim, Error> {
    claim(path.parent().unwrap_or(Path::new(".")))
}

impl Identity {
    /// The identity in a file, if it holds one.
    pub fn load(path: &Path) -> Option<Identity> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// Kept in a file only its owner reads, written whole then put in its place.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let partial = path.with_extension("json.partial");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&partial)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        drop(file);
        std::fs::rename(&partial, path)
    }

    /// What a registration says of the agent, as SHA-256: its machine without what
    /// changes from one minute to the next (the free disk).
    pub fn fingerprint(register: &Register) -> String {
        let mut profile = register.profile.clone();
        profile.machine.disk_free = 0;
        let mut what = serde_json::json!({
            "name": register.name,
            "capacity": register.capacity,
            "organisations": register.organisations,
            "profile": profile,
        });
        // Only when there are some: the agents registered before stay the same.
        if !register.projects.is_empty() {
            what["projects"] = serde_json::json!(register.projects);
        }
        runix_cache::sha256(what.to_string().as_bytes())
    }

    /// The identity in a file, when it is of one of `servers` (separated by commas): its
    /// secret goes to no other.
    pub fn of(path: &Path, servers: &str) -> Option<Identity> {
        Identity::load(path).filter(|kept| {
            servers
                .split(',')
                .any(|s| s.trim().trim_end_matches('/') == kept.server.trim_end_matches('/'))
        })
    }
}

/// Registers this machine with the server of `config` and keeps its identity in
/// `path`: `runix agent register`. Registered with it already, it is the same agent, as
/// it is now.
pub fn register_kept(config: &Config, profile: &Profile, path: &Path) -> Result<Identity, Error> {
    let _claim = claim_of(path)?;
    let mut register = registration(config, profile);
    register.secret = Identity::of(path, &config.server).map(|kept| kept.secret);
    let mut client = Client::new(&config.server);
    // The nodes on standby do not register: the next one, once each.
    let mut others = client.servers.len().saturating_sub(1);
    let registered = loop {
        match register_as(&mut client, &register, Some(path)) {
            Err(Error::Unreachable(_)) if others > 0 => {
                client.next_server();
                others -= 1;
            }
            other => break other?,
        }
    };
    let identity = Identity {
        server: client.server().to_owned(),
        agent: registered.agent,
        secret: registered.secret,
        offline_after: registered.offline_after,
        registered_as: Identity::fingerprint(&register),
        renew_every: registered.renew_every,
        since: protocol::now_millis() / 1000,
        most: profile.most,
        name: Some(register.name),
        capacity: Some(register.capacity),
    };
    identity
        .save(path)
        .map_err(|e| Error::Refused(0, format!("{}: {e}", path.display())))?;
    Ok(identity)
}

fn registration(config: &Config, profile: &Profile) -> Register {
    Register {
        token: config.token.clone(),
        name: config.name.clone(),
        capacity: config.capacity.max(1),
        profile: profile.clone(),
        organisations: config.organisations.clone(),
        projects: config.projects.clone(),
        secret: None,
    }
}

/// Registers; for the machine of an agent revoked, the refusal says which file (`identity`)
/// makes it that agent.
fn register_as(
    client: &mut Client,
    register: &Register,
    identity: Option<&Path>,
) -> Result<Registered, Error> {
    client.register(register).map_err(|e| match (e, identity) {
        (Error::Refused(403, why), Some(path)) if why.contains(IDENTITY) => {
            Error::Refused(403, format!("{why} ({})", path.display()))
        }
        (e, _) => e,
    })
}

/// [`serve`], as the agent of the identity kept in `identity`: see [`serve_as`].
pub fn serve_kept(
    config: &Config,
    profile: &Profile,
    identity: &Path,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
) -> Result<(), Error> {
    serve_as(
        config,
        profile,
        Some(identity),
        stop,
        say,
        real(None, profile.most, Default::default()),
    )
}

/// An ephemeral agent: registered with the token of `config`, it takes one job, runs
/// it, reports it, then leaves the server, which refuses its secret from then on. No
/// identity is kept. Stopped before it took a job, it leaves too.
pub fn serve_once(
    config: &Config,
    profile: &Profile,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
) -> Result<(), Error> {
    serve_once_with(
        config,
        profile,
        stop,
        say,
        real(None, profile.most, Default::default()),
    )
}

/// [`serve_once`], each job run by `play`.
pub fn serve_once_with(
    config: &Config,
    profile: &Profile,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
    play: Play,
) -> Result<(), Error> {
    let config = Config {
        capacity: 1,
        ..config.clone()
    };
    serve_agent(&config, profile, None, stop, say, play, true)
}

/// [`serve_with`], as the agent of an identity kept in `identity` when there is one
/// (registered with `runix agent register`, or by an earlier run): resumed without
/// registering, unless what it is changed or the server no longer knows it, and then
/// registered again with the token of `config`, if it has one: still the same agent, when
/// the server knows it. Its new identity is kept.
pub fn serve_as(
    config: &Config,
    profile: &Profile,
    identity: Option<&Path>,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
    play: Play,
) -> Result<(), Error> {
    serve_agent(config, profile, identity, stop, say, play, false)
}

/// The loop of an agent; `once`: an ephemeral one, which leaves after one job.
fn serve_agent(
    config: &Config,
    profile: &Profile,
    identity: Option<&Path>,
    stop: &AtomicBool,
    say: &dyn Fn(&str),
    play: Play,
    once: bool,
) -> Result<(), Error> {
    // What it says also goes to the server, with its heartbeats: its own log there.
    let outbox: Mutex<Vec<Line>> = Mutex::new(Vec::new());
    let told = say;
    let say = |text: &str| {
        told(text);
        if let Ok(mut lines) = outbox.lock() {
            if lines.len() >= OUTBOX {
                lines.remove(0);
            }
            lines.push(Line::now(Stream::Stdout, text));
        }
    };
    let say: &dyn Fn(&str) = &say;
    let _claim = identity.map(claim_of).transpose()?;
    let mut client = Client::new(&config.server);
    let mut register = registration(config, profile);
    let fingerprint = Identity::fingerprint(&register);
    // Its identity is kept again whenever it registers or renews its secret: whether
    // it is.
    let keep = |client: &Client, registered: &Registered| -> bool {
        let Some(path) = identity else { return true };
        // Without a token, what it registered with stays.
        let before = Identity::load(path).filter(|_| config.token.is_empty());
        let (most, name, capacity) = match before {
            Some(kept) => (kept.most, kept.name, kept.capacity),
            None => (
                profile.most,
                Some(config.name.clone()),
                Some(config.capacity.max(1)),
            ),
        };
        let kept = Identity {
            server: client.server().to_owned(),
            agent: registered.agent.clone(),
            secret: registered.secret.clone(),
            offline_after: registered.offline_after,
            registered_as: fingerprint.clone(),
            renew_every: registered.renew_every,
            since: protocol::now_millis() / 1000,
            most,
            name,
            capacity,
        };
        match kept.save(path) {
            Ok(()) => true,
            Err(e) => {
                say(&format!(
                    "its identity is not kept in {}: {e}",
                    path.display()
                ));
                false
            }
        }
    };
    // When its secret is to be renewed next: none, never.
    let mut renew_at: Option<Instant> = None;
    let known = identity.and_then(|path| Identity::of(path, &config.server));
    // Registering again, it is the agent it was: paused or not, its history.
    register.secret = known.as_ref().map(|kept| kept.secret.clone());
    let resumed = match known {
        Some(mut kept) if kept.registered_as == fingerprint || config.token.is_empty() => {
            if kept.registered_as == fingerprint {
                // Registered with these by a version that did not keep them.
                let now = Identity {
                    most: profile.most,
                    name: Some(config.name.clone()),
                    capacity: Some(config.capacity.max(1)),
                    ..kept.clone()
                };
                if kept != now {
                    kept = now;
                    if let Some(Err(e)) = identity.map(|path| kept.save(path)) {
                        say(&format!("what it registered with is not kept: {e}"));
                    }
                }
            } else {
                // Of its folder, or it would be another agent; and not beside this one.
                say(&format!(
                    "this machine changed since it registered: its server is told of its tools; for the rest (its system, its memory, its name…), runix agent register --work {}, once this agent is stopped",
                    config.work.display()
                ));
            }
            client = Client::new(&config.server);
            client.base = kept.server.clone();
            client.secret = Some(kept.secret.clone());
            say(&format!("resumed as {} with {}", kept.agent, kept.server));
            // Its secret was renewed or given that long ago: renewed when due; kept by
            // an agent that did not renew it yet, right away.
            if kept.since == 0 {
                renew_at = Some(Instant::now());
            } else if kept.renew_every > 0 {
                let age = (protocol::now_millis() / 1000).saturating_sub(kept.since);
                renew_at = Some(
                    Instant::now() + Duration::from_secs(kept.renew_every.saturating_sub(age)),
                );
            }
            Some(Registered {
                agent: kept.agent,
                secret: kept.secret,
                offline_after: kept.offline_after,
                renew_every: kept.renew_every,
            })
        }
        _ => None,
    };
    if resumed.is_none() && config.token.is_empty() {
        return Err(Error::Refused(
            401,
            "no registration token and no identity of this agent: runix agent register first, or give RUNIX_TOKEN".into(),
        ));
    }
    // With several nodes, the one that answers (the others stand by). Its only server
    // not answering yet (started after it, or coming back): again, less and less often.
    let mut tries = 0usize;
    let mut wait = Duration::from_secs(1);
    let registered = loop {
        if let Some(r) = &resumed {
            break r.clone();
        }
        match register_as(&mut client, &register, identity) {
            Ok(r) => {
                keep(&client, &r);
                break r;
            }
            Err(e @ Error::Unreachable(_)) if !stop.load(Ordering::Relaxed) => {
                if client.next_server() {
                    say(&format!("{e}: trying {}", client.server()));
                    tries += 1;
                    if tries.is_multiple_of(config.server.split(',').count()) {
                        std::thread::sleep(config.poll.max(Duration::from_millis(200)));
                    }
                } else {
                    say(&format!("{e}: trying again in {} s", wait.as_secs()));
                    let until = std::time::Instant::now() + wait;
                    while std::time::Instant::now() < until && !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    wait = (wait * 2).min(REGISTER_WAIT);
                }
            }
            Err(e) => return Err(e),
        }
    };
    if resumed.is_none() {
        say(&format!(
            "registered with {} as {}",
            client.server(),
            registered.agent
        ));
        renew_at = renewal(registered.renew_every);
    }
    // An ephemeral agent does not live long enough to renew its secret.
    if once {
        renew_at = None;
    }
    let mut registered = registered;
    // Until its server knows that what it ran before runs no more.
    let mut restarted = resumed.is_some();
    // The jobs it took.
    let mut taken = 0usize;
    // A heartbeat well within the time after which the server counts the agent as lost.
    let beat = Duration::from_secs(registered.offline_after.max(3) / 3);
    // The first right away, so that the server knows what the machine uses.
    let mut last_beat: Option<Instant> = None;
    let mut room = Room::default();
    let mut running: HashMap<Task, Running> = HashMap::new();
    // Its results not delivered yet are kept on disk, by an agent that keeps its
    // identity: delivered when it starts again, if it stops before.
    let queue = identity.map(|_| config.work.join(QUEUE));
    let mut ended: Vec<Ended> = queue.as_deref().map(Ended::kept).unwrap_or_default();
    if !ended.is_empty() {
        say(&format!(
            "{} result(s) kept while the server did not have them: delivering them",
            ended.len()
        ));
    }
    let mut failures = 0u32;
    // The results on their way.
    let mut delivering: Vec<Delivery> = Vec::new();
    let mut awake = awake::Awake::here();
    let bell: Arc<Bell> = Arc::default();
    // The request for the next job, one at a time, beside all this: it may wait on the
    // server. Those left behind (their node no longer answers, their agent registered
    // again) are listened to all the same: a job one of them gives is this agent's.
    let mut asking: Option<Asking> = None;
    let mut left: Vec<Asking> = Vec::new();
    // The jobs the server gave, not started before a heartbeat said that this agent has
    // them: the server gives one it never heard of again to another agent.
    let mut given: Vec<Assignment> = Vec::new();
    // Not asked before; how long the request accepts to wait, and until when less than it
    // could; how long the last one waited when it was cut, and why, until a heartbeat says
    // whether the server is there; and how many were cut in a row.
    let mut ask_at = Instant::now();
    let mut wait = WAIT;
    let mut less_until: Option<Instant> = None;
    let mut cut: Option<(Duration, String)> = None;
    let mut cuts = 0u32;
    // The folders of a job that is still to come, fetched meanwhile; those it did.
    let mut preparing: Option<Preparing> = None;
    let mut prepared: Vec<Task> = Vec::new();
    let mut leaving = false;
    // Told to end now: the jobs it was in the middle of, until the server knows.
    let _runs = runix_executor::Runs::new();
    let mut halting = false;
    let mut handed: Vec<Task> = Vec::new();
    // An ephemeral one runs one job, with what it found when it started.
    let mut looking = (!once)
        .then(|| Looking::at(profile, Duration::from_secs(registered.offline_after)))
        .flatten();

    loop {
        let stopping = stop.load(Ordering::Relaxed) || halted();
        if halted() && !std::mem::replace(&mut halting, true) {
            if !running.is_empty() {
                say(&format!(
                    "told to stop: its {} job(s) are asked to end, and go back to the server",
                    running.len()
                ));
            }
            for job in running.values() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
        // Not started: it will not be.
        if halting {
            handed.extend(given.drain(..).map(|g| g.task));
        }
        // The server is told at once: the request that waits there is answered.
        if stopping && !leaving {
            leaving = true;
            last_beat = None;
        }
        let step = (|| -> Result<bool, Error> {
            // What the jobs printed, and the jobs that ended.
            let mut done = Vec::new();
            // A server that does not answer: the jobs that ended are still taken as
            // ended (and kept), then it is said.
            let mut away: Option<Error> = None;
            for (&task, job) in running.iter_mut() {
                if away.is_none() {
                    let talked = (|| -> Result<(), Error> {
                        let sent = flush(
                            &client,
                            task,
                            job.attempt,
                            &job.lines,
                            &mut job.sent,
                            FLUSH,
                            say,
                        );
                        if let Err(Error::Refused(409, _)) = &sent
                            && !job.cancel.swap(true, Ordering::Relaxed)
                        {
                            say(&unexpected(task));
                        }
                        given_back(sent, &|_| {})?;
                        // What was typed in its shell, handed to it; the end, its end of
                        // input.
                        if let Some(to) = &job.typed
                            && !job.run.is_over()
                        {
                            let typed = match client.typed(task, job.attempt) {
                                Err(Error::Refused(..)) => protocol::Typed::default(),
                                other => other?,
                            };
                            for line in typed.lines {
                                let _ = to.send(line);
                            }
                            if typed.end {
                                job.typed = None;
                            }
                        }
                        Ok(())
                    })();
                    match talked {
                        Err(e @ Error::Unreachable(_)) => away = Some(e),
                        other => other?,
                    }
                }
                if job.run.is_over() {
                    done.push(task);
                }
            }
            for task in done {
                let mut job = running.remove(&task).expect("listed above");
                let result = job.run.join().unwrap_or_else(|_| JobResult {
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
                    coverage: None,
                    findings: None,
                    mutants: None,
                    outputs: Default::default(),
                    measures: None,
                    cache: None,
                    usage: None,
                    toolchains: Vec::new(),
                    images: Vec::new(),
                    clean: false,
                });
                // Stopped in the middle: what it is worth is for another machine to say.
                if halting && result.status != Status::Passed {
                    // What it said last; whoever stops this agent does not wait for it.
                    let _ = flush(
                        &client,
                        task,
                        job.attempt,
                        &job.lines,
                        &mut job.sent,
                        FLUSH,
                        say,
                    );
                    say(&format!("{}: stopped, given back", result.id));
                    handed.push(task);
                    if !config.keep {
                        let _ = std::fs::remove_dir_all(&job.dir);
                    }
                    continue;
                }
                say(&format!("{}: {:?}", result.id, result.status));
                let mut result = result;
                // Reused from the result the server gave: the shared cache.
                if let (Some(note), Some(share)) = (&mut result.cache, &job.share)
                    && note.reused.is_some()
                    && note.reused == share.seeded
                {
                    note.shared = true;
                }
                let job = Ended {
                    task,
                    attempt: job.attempt,
                    result,
                    lines: job.lines,
                    sent: job.sent,
                    stored: None,
                    dir: job.dir,
                    share: job.share,
                    tries: 0,
                    failed: None,
                };
                if let Some(queue) = &queue
                    && let Err(e) = job.keep(queue)
                {
                    say(&format!(
                        "its result is not kept in {}: {e}",
                        queue.display()
                    ));
                }
                ended.push(job);
            }
            if let Some(e) = away {
                return Err(e);
            }
            // Their results, the oldest first, on threads of their own: the agent goes on
            // saying it is alive meanwhile, and the server never gives its jobs back for
            // a file that takes long.
            let mut at = 0;
            while at < ended.len() && delivering.len() < DELIVERIES {
                if ended[at].due(last_beat, config.poll) {
                    let job = ended.remove(at);
                    delivering.push(Delivery::start(client.clone(), job, &bell));
                } else {
                    at += 1;
                }
            }
            // The folders of those delivered: removed once the next job is asked for.
            let mut over: Vec<PathBuf> = Vec::new();
            let mut at = 0;
            while at < delivering.len() {
                if !delivering[at].sending.is_over() {
                    at += 1;
                    continue;
                }
                let delivery = delivering.remove(at);
                let before = delivery.before;
                let Ok((mut job, done, told)) = delivery.sending.join() else {
                    say(&format!(
                        "a result of pipeline #{} was not delivered: its thread panicked",
                        delivery.task.pipeline
                    ));
                    continue;
                };
                let advanced = job.sent > before.0 || job.stored.is_some() != before.1;
                for text in told {
                    say(&text);
                }
                // Its place is free: the next job is asked for now.
                ask_at = Instant::now();
                match done {
                    Ok(()) => {}
                    // Never taken as it is: the server gives the job back. (403: this
                    // agent is refused, not its result; the next heartbeat says so.)
                    Err(Error::Refused(code @ 400..=499, why)) if code != 403 => {
                        say(&format!(
                            "{} is refused by the server ({code}: {why}): dropped",
                            job.name()
                        ));
                    }
                    Err(e) => {
                        // Cut again and again, but further each time: it gets there.
                        if advanced {
                            job.tries = 0;
                        }
                        job.tries += 1;
                        job.failed = Some(Instant::now());
                        // Whether the server answers at all, or still knows this agent,
                        // is for the next heartbeat to say: now.
                        last_beat = None;
                        if job.tries < TRIES {
                            say(&format!("{} is not delivered yet: {e}", job.name()));
                            ended.push(job);
                            continue;
                        }
                        // The others go on without it.
                        let given_up =
                            format!("{} is not delivered, tried {TRIES} times ({e})", job.name());
                        if let Some(queue) = &queue
                            && job.keep(queue).is_ok()
                        {
                            say(&format!(
                                "{given_up}: kept in {}, delivered at the next start",
                                queue.display()
                            ));
                            continue;
                        }
                        say(&format!("{given_up}: dropped"));
                    }
                }
                if let Some(queue) = &queue {
                    let _ = std::fs::remove_file(Ended::file(queue, job.task, job.attempt));
                }
                if !config.keep {
                    over.push(job.dir);
                }
            }
            let news = looking.as_mut().and_then(|l| {
                l.look(running.is_empty(), &bell, say);
                l.news()
            });
            // What the server answered. A server of before says at once that there is no job:
            // it is not asked again before a while.
            for old in std::mem::take(&mut left) {
                if !old.is_over() {
                    left.push(old);
                } else if let Ok(Ok(Some(assignment))) = old.join() {
                    given.push(assignment);
                }
            }
            if let Some(asked) = asking.take_if(|asked| asked.is_over()) {
                let since = asked.since;
                let waited = since.elapsed();
                let answer = asked.join();
                if matches!(answer, Ok(Ok(_))) && waited >= WAITED {
                    cuts = 0;
                }
                match answer {
                    Ok(Ok(Some(assignment))) => {
                        ask_at = Instant::now();
                        given.push(assignment);
                    }
                    Ok(Ok(None)) if waited >= WAITED => ask_at = Instant::now(),
                    Ok(Ok(None)) => ask_at = since + rhythm(config.poll, &running),
                    // It waited, and was cut: whether the server is there is for a
                    // heartbeat to say, now.
                    Ok(Err(Error::Unreachable(why))) if waited >= WAITED => {
                        cut = Some((waited, why));
                        last_beat = None;
                    }
                    Ok(Err(e)) => return Err(e),
                    Err(_) => ask_at = Instant::now() + config.poll,
                }
            }
            // Docker stopped since it asked: the server is told, and not that it has the job,
            // that goes to another machine.
            if looking.as_ref().is_some_and(Looking::no_docker) {
                given.retain(|g| {
                    let starts = g.job.container.is_none();
                    if !starts {
                        say(&format!(
                            "{} · {} not started here: Docker does not answer any more",
                            g.pipeline, g.job.id
                        ));
                        last_beat = None;
                    }
                    starts
                });
            }
            if !given.is_empty() || !handed.is_empty() {
                last_beat = None;
            }
            // While jobs run, often enough to stop a cancelled one quickly; and to end the
            // request of an agent that stops, were it to reach the server after the word that
            // it does.
            let every = if running.is_empty() && !(stopping && asking.is_some()) {
                beat
            } else {
                beat.min(Duration::from_secs(1))
            };
            // What it said reaches the server within a second or so.
            let said = outbox.lock().is_ok_and(|l| !l.is_empty());
            if last_beat.is_none_or(|t| {
                t.elapsed() >= every || (said && t.elapsed() >= Duration::from_secs(1))
            }) {
                let machine = protocol::MachineLoad::measure(&config.work);
                room.look(&machine, &config.work, say);
                let log = outbox
                    .lock()
                    .map(|mut l| std::mem::take(&mut *l))
                    .unwrap_or_default();
                // The jobs it runs, and those that ended whose result the server does
                // not have yet: none of them is an orphan.
                let beat = client.beat(&Heartbeat {
                    running: running
                        .keys()
                        .copied()
                        .chain(ended.iter().map(|e| e.task))
                        .chain(delivering.iter().map(|d| d.task))
                        .chain(given.iter().map(|g| g.task))
                        .collect(),
                    machine: Some(machine),
                    log: log.clone(),
                    // Said as soon as it is known: it takes no other job.
                    stopping,
                    restarted,
                    given_back: handed.clone(),
                    at: Some(protocol::now_millis()),
                    tools: news.clone(),
                });
                // The server is away: that is what cut the request, not a proxy.
                if beat.is_err() {
                    cut = None;
                }
                // Not received: given again with the next one.
                if beat.is_err()
                    && let Ok(mut lines) = outbox.lock()
                {
                    let newer = std::mem::replace(&mut *lines, log);
                    lines.extend(newer);
                    let over = lines.len().saturating_sub(OUTBOX);
                    lines.drain(..over);
                }
                let protocol::Beat {
                    cancel,
                    lost,
                    ahead,
                } = beat?;
                if let Some(job) = ahead
                    && preparing.is_none()
                    && !stopping
                    && given.is_empty()
                    && !prepared.contains(&job.task)
                {
                    if prepared.len() >= 100 {
                        prepared.remove(0);
                    }
                    prepared.push(job.task);
                    let given_up = Arc::new(AtomicBool::new(false));
                    let client = client.until(&given_up, None);
                    let cache = cache_dir(&config.work.join("ahead"), &job.repository);
                    preparing = Some(Preparing {
                        task: job.task,
                        given_up,
                        run: Aside::start(&bell, move || folders::ahead(&client, &job, &cache)),
                    });
                }
                restarted = false;
                handed.clear();
                if let Some(looking) = &mut looking {
                    looking.told(news);
                }
                // Given to another agent since: nothing to stop, it did not start.
                given.retain(|g| !lost.contains(&g.task));
                for task in lost {
                    if let Some(job) = running.get(&task)
                        && !job.cancel.swap(true, Ordering::Relaxed)
                    {
                        say(&unexpected(task));
                    }
                }
                for task in cancel {
                    if let Some(job) = running.get(&task)
                        && !job.cancel.swap(true, Ordering::Relaxed)
                    {
                        say(&format!(
                            "pipeline #{} job {}: cancelled, stopping it",
                            task.pipeline, task.job
                        ));
                    }
                }
                last_beat = Some(Instant::now());
                // The server answers, and the request that waited was cut. Once, it may have
                // started again; again, a proxy in between lets none wait that long: the next
                // ones wait less, for a while.
                if let Some((waited, why)) = cut.take() {
                    cuts += 1;
                    if cuts > 1 {
                        cuts = 0;
                        wait = Duration::from_secs(waited.as_secs() / 2);
                        less_until = Some(Instant::now() + LESS);
                        say(&format!(
                            "the requests for a job are cut after {} s, by a proxy in front of the server or by the server ({why}): they wait {} s at most for the next hour",
                            waited.as_secs(),
                            wait.as_secs()
                        ));
                    }
                }
            }
            // Its secret renewed when due, between two jobs: those running use the one
            // they started with. Kept before it is used: a renewal not kept is not used,
            // and the secret before stays accepted.
            if !stopping
                && running.is_empty()
                && ended.is_empty()
                && delivering.is_empty()
                && renew_at.is_some_and(|at| Instant::now() >= at)
            {
                match client.renew() {
                    Ok(renewed) => {
                        let next = Registered {
                            secret: renewed.secret,
                            renew_every: renewed.renew_every,
                            ..registered.clone()
                        };
                        if keep(&client, &next) {
                            client.use_secret(&next.secret);
                            registered = next;
                            say("secret renewed");
                        }
                        renew_at = renewal(renewed.renew_every);
                    }
                    Err(e @ (Error::Unreachable(_) | Error::Unknown)) => return Err(e),
                    Err(e) => {
                        say(&format!("secret not renewed: {e}"));
                        renew_at = renewal(registered.renew_every);
                    }
                }
            }
            // It came: it fetches itself what is not here yet.
            if let Some(now) = &preparing
                && (stopping || given.iter().any(|g| g.task == now.task))
            {
                now.given_up.store(true, Ordering::Relaxed);
            }
            if let Some(over) = preparing.take_if(|p| p.run.is_over()) {
                match over.run.join() {
                    Ok(Ok(Some(text))) => say(&text),
                    // Later, if it is still to come.
                    Ok(Err(Error::Unreachable(_))) => prepared.retain(|t| *t != over.task),
                    // Or it went to another machine: nothing to say of it.
                    _ => {}
                }
            }
            let took = !given.is_empty();
            for assignment in std::mem::take(&mut given) {
                taken += 1;
                say(&format!(
                    "{} · {} (attempt {})",
                    assignment.pipeline, assignment.job.id, assignment.attempt
                ));
                let lines = Arc::new(Mutex::new(Vec::new()));
                let task = assignment.task;
                let attempt = assignment.attempt;
                let mut dir = config.work.join(format!(
                    "p{}-{}-{}",
                    task.pipeline,
                    task.job,
                    runix_executor::slug(&assignment.job.id)
                ));
                // An attempt before this one is not delivered yet, or still runs here (the
                // server gave it back while this agent did not answer): its files are
                // there.
                if ended
                    .iter()
                    .map(|e| &e.dir)
                    .chain(running.values().map(|r| &r.dir))
                    .chain(delivering.iter().map(|d| &d.dir))
                    .any(|taken| *taken == dir)
                {
                    dir.as_mut_os_string().push(format!("-{attempt}"));
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let (typed, input) = if assignment.job.debug {
                    let (to, from) = std::sync::mpsc::channel();
                    (Some(to), Some(Arc::new(Mutex::new(from))))
                } else {
                    (None, None)
                };
                let mut share = Share::of(&assignment, &dir);
                if let (Some(share), Some(entry)) = (&mut share, &assignment.cache)
                    && let Some(text) = share.seed(entry)
                    && let Ok(mut lines) = lines.lock()
                {
                    lines.push(Line::now(Stream::Runix, text));
                }
                // Stopped first: never two attempts of one job at once.
                let before = running.remove(&task);
                if let Some(before) = &before {
                    before.cancel.store(true, Ordering::Relaxed);
                    say(&format!(
                        "pipeline #{} job {}: its attempt {} still runs here, stopped first",
                        task.pipeline, task.job, before.attempt
                    ));
                }
                let run = {
                    let lines = lines.clone();
                    let dir = dir.clone();
                    let keep = config.keep;
                    let play = play.clone();
                    let cancel = cancel.clone();
                    let client = client.clone();
                    Aside::start(&bell, move || {
                        if let Some(before) = before {
                            let _ = before.run.join();
                            if !keep {
                                let _ = runix_executor::remove(&before.dir);
                            }
                        }
                        play(&assignment, &dir, keep, lines, cancel, input, &client)
                    })
                };
                running.insert(
                    task,
                    Running {
                        run,
                        attempt,
                        lines,
                        sent: 0,
                        dir,
                        cancel,
                        share,
                        typed,
                    },
                );
            }
            // The next one, when there is a place for it, and nothing just sent that is
            // about to free one.
            if !stopping
                && !(once && taken > 0)
                && asking.is_none()
                && running.len() < config.capacity.max(1)
                && Instant::now() >= ask_at
                && !delivering.iter().any(|d| d.sending.since.elapsed() < FIRST)
            {
                if less_until.take_if(|t| Instant::now() >= *t).is_some() {
                    wait = WAIT;
                }
                // Each job the server gave is started by now. A request left behind may
                // still give one: then it is not known.
                let has = left.is_empty().then(|| {
                    running
                        .keys()
                        .copied()
                        .chain(ended.iter().map(|e| e.task))
                        .chain(delivering.iter().map(|d| d.task))
                        .collect()
                });
                let client = client.clone();
                asking = Some(Aside::start(&bell, move || client.next_having(wait, has)));
            }
            if !over.is_empty() {
                runix_executor::give_back_memory();
            }
            for dir in over {
                let _ = runix_executor::remove(&dir);
            }
            Ok(took)
        })();
        if let Some(why) = awake.hold(!running.is_empty() || !delivering.is_empty()) {
            say(&why);
        }
        match step {
            Ok(took) => {
                failures = 0;
                let over = stopping || (once && taken > 0);
                if over
                    && handed.is_empty()
                    && running.is_empty()
                    && ended.is_empty()
                    && delivering.is_empty()
                    && asking.is_none()
                {
                    if once {
                        // Its job reported (or none taken): it leaves, for good.
                        client.leave()?;
                        say(&format!(
                            "{} left the server: ephemeral, its secret is refused from now on",
                            registered.agent
                        ));
                    } else {
                        // Not heard, it is only counted as lost a little later.
                        let _ = client.stopping();
                    }
                    return Ok(());
                }
                // A job prints faster than its lines were sent: they go on being sent.
                let behind = |job: &Running| {
                    !job.cancel.load(Ordering::Relaxed)
                        && job.lines.lock().is_ok_and(|l| l.len() >= BATCH)
                };
                if !took && !running.values().any(behind) {
                    // Less when something ends, or it is asked to stop; and until it may
                    // ask for a job again.
                    let mut limit = rhythm(config.poll, &running).min(Duration::from_secs(1));
                    if asking.is_none() && running.len() < config.capacity.max(1) {
                        limit = delivering
                            .iter()
                            .map(|d| FIRST.saturating_sub(d.sending.since.elapsed()))
                            .filter(|left| !left.is_zero())
                            .chain([limit, ask_at.saturating_duration_since(Instant::now())])
                            .min()
                            .unwrap_or(limit)
                            .max(Duration::from_millis(1));
                    }
                    bell.wait(limit, (!stopping).then_some(stop));
                }
            }
            Err(e)
                if matches!(e, Error::Unknown)
                    || (!config.token.is_empty() && another_certificate(&e)) =>
            {
                // The server forgot this agent: register again. The jobs it was running
                // were given back to the queue by the server; they are reported anyway.
                // Or its certificate was renewed since it registered: the same agent, with
                // the one it has now.
                if config.token.is_empty() {
                    return Err(Error::Refused(
                        401,
                        "the server does not know this agent any more, and it has no registration token: runix agent register again".into(),
                    ));
                }
                let secret = client.secret.take();
                if matches!(e, Error::Unknown) {
                    say("the server does not know this agent any more: registering again");
                    register.secret = None;
                } else {
                    say(
                        "its certificate is another than when it registered: registering again with it",
                    );
                    register.secret = secret;
                }
                if let Some(looking) = &looking {
                    looking.update(&mut register);
                }
                left.extend(asking.take());
                // Its jobs go on while the server does not answer.
                let mut wait = config.poll.max(Duration::from_millis(200));
                registered = loop {
                    match register_as(&mut client, &register, identity) {
                        Ok(registered) => break registered,
                        Err(e @ Error::Unreachable(_)) => {
                            if stop.load(Ordering::Relaxed) && running.is_empty() {
                                return Err(e);
                            }
                            if client.next_server() {
                                say(&format!("{e}: trying {}", client.server()));
                            } else {
                                say(&format!("{e} (retrying)"));
                            }
                            std::thread::sleep(wait);
                            wait = (wait * 2).min(REGISTER_WAIT);
                        }
                        Err(e) => return Err(e),
                    }
                };
                keep(&client, &registered);
                renew_at = renewal(registered.renew_every);
            }
            Err(e @ Error::Unreachable(_)) => {
                failures += 1;
                // Whether it answers again is for a heartbeat to say, before anything is
                // asked; and nothing cut the request that waited but its end.
                last_beat = None;
                cut = None;
                // The jobs keep running; their lines and results wait for the server, or
                // go to another node of the cluster.
                if client.next_server() {
                    left.extend(asking.take());
                    say(&format!("{e}: trying {}", client.server()));
                } else {
                    say(&format!("{e} (retrying)"));
                }
                if stopping && running.is_empty() && delivering.is_empty() {
                    if !ended.is_empty() {
                        match &queue {
                            Some(queue) => {
                                // As they are now: their lines, their artifacts sent.
                                for job in &ended {
                                    let _ = job.keep(queue);
                                }
                                say(&format!(
                                    "stopped: {} result(s) not delivered to the server, kept in {}: delivered at the next start",
                                    ended.len(),
                                    queue.display()
                                ));
                            }
                            None => say(&format!(
                                "stopped: {} result(s) not delivered to the server",
                                ended.len()
                            )),
                        }
                    }
                    return Err(e);
                }
                std::thread::sleep(config.poll * failures.min(10));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The server refuses this agent for its certificate, not the one it registered with.
fn another_certificate(e: &Error) -> bool {
    matches!(e, Error::Refused(403, why) if why.contains(protocol::BOUND))
}

/// How long an agent lets go by between two turns, or two requests for a job, when
/// nothing calls for one: less while jobs run, whose lines are awaited.
fn rhythm(poll: Duration, running: &HashMap<Task, Running>) -> Duration {
    if running.is_empty() {
        poll
    } else {
        poll.min(Duration::from_millis(200))
    }
}

/// When a secret got now is to be renewed: never for 0.
fn renewal(every: u64) -> Option<Instant> {
    (every > 0).then(|| Instant::now() + Duration::from_secs(every))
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

/// What an agent says when it stops a job the server does not expect of it any more.
fn unexpected(task: Task) -> String {
    format!(
        "pipeline #{} job {}: the server gave it to another agent, or forgot it: stopping it here",
        task.pipeline, task.job
    )
}

/// Adds a line a command printed to those to send, `held` of them at full speed.
fn print(lines: &Mutex<Vec<Line>>, line: Line, held: usize) {
    let many = match lines.lock() {
        Ok(mut lines) => {
            lines.push(line);
            lines.len() > held
        }
        Err(_) => return,
    };
    if many {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The most lines sent in one request.
const BATCH: usize = 10_000;

/// How long the lines of one job are sent for before the agent sees to the rest: its other
/// jobs, those to stop, the next one.
const FLUSH: Duration = Duration::from_millis(500);

/// The lines of a job the server has not received yet above which it is slowed: one that
/// prints without end would fill the memory of the machine with them.
const HELD: usize = 500_000;

/// The most bytes of them, as they are written: more would be refused whole, by the server
/// or by a proxy before it (1 MB, for nginx as it comes).
const BATCH_BYTES: usize = 512 << 10;

/// How many of these lines to send at once: one at least.
fn batch(lines: &[Line]) -> usize {
    let mut bytes = 0;
    let fits = lines.iter().take(BATCH).take_while(|line| {
        // In JSON, with its date and its stream.
        bytes += 80 + written(&line.text);
        bytes <= BATCH_BYTES
    });
    fits.count().max(1).min(lines.len())
}

/// The bytes of a text once written in JSON, without writing it.
fn written(text: &str) -> usize {
    let escaped = |byte: u8| match byte {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 1,
        ..0x20 => 5,
        _ => 0,
    };
    text.len() + 2 + text.bytes().map(escaped).sum::<usize>()
}

/// Sends the lines printed since the last time. They are dropped only once the server
/// has them: a batch sent again is numbered, and kept once. Those of a job that prints
/// without end are left for the next time after `limit`: the agent has more to do.
fn flush(
    client: &Client,
    task: Task,
    attempt: u32,
    lines: &Mutex<Vec<Line>>,
    sent: &mut u64,
    limit: Duration,
    say: &dyn Fn(&str),
) -> Result<(), Error> {
    let began = Instant::now();
    loop {
        // Taken whole: what the job prints meanwhile waits for nothing, and those left
        // are not moved after each batch.
        let mut printed = std::mem::take(&mut *lines.lock().expect("lines"));
        if printed.is_empty() {
            return Ok(());
        }
        let mut done = 0;
        let mut failed = None;
        while done < printed.len() {
            let left = &printed[done..];
            let batch = &left[..batch(left)];
            match client.lines_from(task, attempt, *sent, batch) {
                // Refused as they are, they always would be: the job goes on without them.
                // (403: this agent is refused; the next heartbeat says so.)
                Err(Error::Refused(code, why)) if !matches!(code, 403 | 409) => {
                    say(&format!(
                        "{} line(s) of pipeline #{} job {} are refused by the server ({code}: {why}): dropped",
                        batch.len(),
                        task.pipeline,
                        task.job
                    ));
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
                Ok(()) => {}
            }
            done += batch.len();
            *sent += batch.len() as u64;
            if began.elapsed() >= limit {
                break;
            }
        }
        if done < printed.len() {
            // Back where they were, before those printed since.
            let mut left = printed.split_off(done);
            let mut since = lines.lock().expect("lines");
            left.append(&mut since);
            *since = left;
        }
        if let Some(e) = failed {
            return Err(e);
        }
        if began.elapsed() >= limit {
            return Ok(());
        }
    }
}

/// How a real agent plays a job: with the executor. With `isolate`, a job that runs on
/// the machine itself is kept apart from it ([`private`], with what the agent has besides
/// to hide), or does not run. It gets no more of the machine than `most`.
///
/// Its containers are kept `apart` from the machine as its owner chose.
pub fn real(
    isolate: Option<Isolate>,
    most: runix_executor::Most,
    apart: runix_executor::docker::Apart,
) -> Play {
    Arc::new(move |assignment, dir, keep, lines, cancel, input, client| {
        execute(
            assignment,
            dir,
            keep,
            isolate.as_ref(),
            most,
            &apart,
            lines,
            cancel,
            input,
            client,
        )
    })
}

/// How an agent keeps its jobs apart from its machine.
#[derive(Clone, Debug, Default)]
pub struct Isolate {
    /// What it hides from them besides what every agent does.
    pub more: Vec<PathBuf>,
    /// On macOS, its jobs use the simulators all the same.
    pub simulators: bool,
}

/// What a job kept apart sees of the machine of its agent: all of it, read-only, but
/// for what is there of the agent, of its user and of the others who work there.
///
/// Hidden, and empty for it: the folder of the agent (its identity, the results it has
/// not delivered, the sources and the logs of its other jobs), the home of its user
/// (its keys, its tokens, the configuration of the tools the agent runs), where RUNIX
/// keeps its own (its configuration, the token of its service, the data of a server),
/// the temporary folders, and `/run`: the sockets of Docker, of systemd, of the agents
/// of keys, each of them a way out. Shown there, read-only: the tools of its `PATH` and
/// the toolchains RUNIX installed.
///
/// Hidden too: what the agent itself has besides ([`Isolate::more`]: the folder it shares with
/// others, its keys), the data of the daemons that are the machine for who may speak to
/// them (Docker, LXD, Incus), and every socket something listens on.
///
/// An error when the home of the user is not known: there is no telling what to hide.
pub fn private(work: &Path, isolate: &Isolate) -> Result<runix_executor::View, String> {
    let homes = runix_executor::homes()?;
    let temp = std::env::temp_dir();
    std::fs::create_dir_all(&temp).map_err(|e| format!("{}: {e}", temp.display()))?;
    let mut hide = vec![work.to_path_buf(), temp.clone()];
    hide.extend_from_slice(&isolate.more);
    hide.extend(homes.iter().cloned());
    for path in [
        "/tmp",
        "/var/tmp",
        "/run",
        "/var/run",
        "/etc/runix",
        "/var/lib/runix",
        "/var/lib/docker",
        "/var/lib/containerd",
        "/var/lib/lxd",
        "/var/lib/incus",
        "/var/lib/libvirt",
        "/var/snap/lxd",
        "/var/snap/docker",
    ] {
        // On macOS, `/var/run` holds what names are resolved with; its sockets are closed.
        if !(cfg!(target_os = "macos") && path.ends_with("/run")) {
            hide.push(path.into());
        }
    }
    let folder = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    hide.extend(folder("XDG_RUNTIME_DIR"));
    hide.extend(folder("XDG_CONFIG_HOME"));
    hide.extend(folder("RUNIX_CONFIG"));
    hide.extend(folder("SSH_AUTH_SOCK"));
    // Where a server the user installed keeps its data.
    hide.extend(folder("XDG_DATA_HOME").map(|data| data.join("runix")));
    hide.extend(homes.iter().map(|home| home.join(".local/share/runix")));
    // Reading only does not keep from speaking to a socket.
    let sockets = std::fs::read_to_string("/proc/net/unix").unwrap_or_default();
    hide.extend(listening(&sockets));

    // Where RUNIX installs the toolchains: made now, so that those it installs for this
    // job are seen by it. And the plugins of the machine.
    let toolchains = runix_executor::toolchains();
    // (A user without a home has nowhere to install any: a job that asks for one says so.)
    let _ = std::fs::create_dir_all(&toolchains);
    let mut read = vec![toolchains];
    read.extend(runix_executor::plugins());
    // Where names are resolved: in `/run`, on a machine with systemd-resolved.
    read.push("/etc/resolv.conf".into());
    // The authorities a proxy of the machine asks to trust.
    for name in runix_executor::AUTHORITIES {
        read.extend(folder(name));
    }
    let real: Vec<PathBuf> = homes
        .iter()
        .filter_map(|h| std::fs::canonicalize(h).ok())
        .collect();
    let tools = std::env::var_os("PATH").unwrap_or_default();
    for bin in std::env::split_paths(&tools).filter(|p| p.is_absolute()) {
        // By the name the `PATH` has for it, and by what it is.
        let Ok(tool) = std::fs::canonicalize(&bin) else {
            continue;
        };
        if let Some(whole) = real.iter().find_map(|home| whole(home, &tool)) {
            read.push(whole);
        }
        read.push(bin);
    }
    read.extend(folder("RUSTUP_HOME"));
    read.extend(folder("JAVA_HOME"));
    read.extend(homes.iter().map(|h| h.join(".rustup")));
    Ok(runix_executor::View {
        hide,
        read,
        write: Vec::new(),
        home: homes.into_iter().next(),
        simulators: isolate.simulators,
        // With the working folders: what a killed agent leaves is found there.
        scratch: Some(temp),
    })
}

/// The sockets something listens on, by their path, of `/proc/net/unix`.
fn listening(sockets: &str) -> impl Iterator<Item = PathBuf> + '_ {
    sockets.lines().skip(1).filter_map(|line| {
        // Num RefCount Protocol Flags Type St Inode Path: `__SO_ACCEPTCON` in its flags.
        let mut fields = line.split_whitespace();
        let flags = u32::from_str_radix(fields.nth(3)?, 16).ok()?;
        let path = line.find('/').map(|at| &line[at..])?;
        // One without a path starts with `@`.
        (flags & 0x1_0000 != 0 && fields.nth(3)?.starts_with('/')).then(|| path.into())
    })
}

/// The whole tool a `bin` folder of the home belongs to, whose libraries are beside it
/// (`~/.nvm/versions/node/v22.12.0` for its `bin`); none for `~/.cargo/bin`, whose
/// neighbours hold a token, nor for a `bin` among the data of every program.
fn whole(home: &Path, tool: &Path) -> Option<PathBuf> {
    let inside = tool.strip_prefix(home).ok()?;
    let parent = inside.parent()?;
    let shared = [
        ".local",
        ".local/share",
        ".local/lib",
        ".local/state",
        ".config",
        ".cache",
    ];
    (inside.file_name()? == "bin"
        && parent.components().count() > 1
        && !shared.iter().any(|s| parent == Path::new(s)))
    .then(|| home.join(parent))
}

/// Brings the source of a job into a folder that does not exist yet, as an agent does before
/// it runs the job, for one that only reads it.
pub fn fetch(
    assignment: &Assignment,
    into: &Path,
    within: Duration,
    cancel: &Arc<AtomicBool>,
    client: &Client,
) -> Result<(), String> {
    let deadline = Some(Instant::now() + within);
    if let Some(folder) = into.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    let from_server = |path: &Path| {
        let client = client.until(cancel, deadline);
        (client.source(assignment.task, path)).map_err(|e| e.to_string())
    };
    let attempt = format!(
        "read-{}{}",
        std::process::id(),
        runix_executor::leftovers::tag()
    );
    source::clone(
        assignment,
        &attempt,
        into,
        deadline,
        cancel,
        &|_, _| {},
        &from_server,
    )
    .map_err(|(end, why)| match end {
        End::TimedOut => format!("its source takes more than {} s to come", within.as_secs()),
        End::Cancelled => "cancelled".into(),
        _ => why,
    })
}

/// Runs a job handed by the server: a fresh clone of the source at the revision, then
/// the executor.
#[allow(clippy::too_many_arguments)]
fn execute(
    assignment: &Assignment,
    dir: &Path,
    keep: bool,
    isolate: Option<&Isolate>,
    most: runix_executor::Most,
    apart: &runix_executor::docker::Apart,
    lines: Arc<Mutex<Vec<Line>>>,
    cancel: Arc<AtomicBool>,
    input: Option<Arc<runix_executor::Input>>,
    client: &Client,
) -> JobResult {
    let say = |stream: Stream, text: String| {
        if let Ok(mut lines) = lines.lock() {
            lines.push(Line::now(stream, text));
        }
    };
    let task = assignment.task;
    let _ = runix_executor::remove(dir);
    let source = dir.join("source");
    let logs = dir.join("logs");
    say(
        Stream::Runix,
        format!(
            "$ git clone {} @ {}",
            assignment.source.repository, assignment.source.revision
        ),
    );
    let lost = |why: String| {
        say(Stream::Runix, why);
        JobResult {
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
            coverage: None,
            findings: None,
            mutants: None,
            outputs: Default::default(),
            measures: None,
            cache: None,
            usage: None,
            toolchains: Vec::new(),
            images: Vec::new(),
            clean: false,
        }
    };
    // Git and what it starts are found by the next agent if this one is killed (they
    // would write on in the folder where the job given again is cloned), and the folder of
    // the job. Not once the job ended: its result is still to be delivered from there.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let attempt = format!(
        "work-{}-{unique}{}",
        std::process::id(),
        runix_executor::leftovers::tag()
    );
    let _marker = runix_executor::leftovers::Left {
        attempt: Some(attempt.clone()),
        work: (!keep).then(|| std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())),
        ..Default::default()
    }
    .mark();
    let made = std::fs::create_dir_all(&logs)
        .and_then(|()| std::fs::write(dir.join(runix_executor::leftovers::OWN), &attempt));
    let started = Instant::now();
    let deadline = runix_executor::longest(assignment.job.timeout, true).map(|t| started + t);
    let cloned = match made {
        Err(e) => Err((End::Error(String::new()), e.to_string())),
        Ok(()) => {
            let from_server = |path: &Path| {
                let client = client.until(&cancel, deadline);
                client.source(task, path).map_err(|e| e.to_string())
            };
            source::clone(
                assignment,
                &attempt,
                &source,
                deadline,
                &cancel,
                &say,
                &from_server,
            )
        }
    };
    if let Err((end, why)) = cloned {
        let status = match end {
            End::Cancelled => Status::Cancelled("cancelled while its source was cloned".into()),
            End::TimedOut => Status::TimedOut { step: 0 },
            _ => return lost(format!("cannot get the source: {why}")),
        };
        return JobResult {
            status,
            duration: started.elapsed(),
            ..lost(format!("cannot get the source: {why}"))
        };
    }
    let on_event: Arc<dyn Fn(&Event) + Send + Sync> = {
        let lines = lines.clone();
        Arc::new(move |event: &Event| {
            if let Event::Line { stream, text, .. } = event {
                print(&lines, Line::now(*stream, text.clone()), HELD);
            }
        })
    };
    let cache = cache_dir(dir, &assignment.source.repository);
    let _used = runix_executor::room::using(&cache);
    // Kept apart, or not run: an agent that promised it does not run a job otherwise.
    let view = match isolate.map(|isolate| private(dir.parent().unwrap_or(dir), isolate)) {
        None => None,
        Some(Ok(view)) => Some(view),
        Some(Err(e)) => return lost(format!("its agent keeps its jobs apart (--isolate): {e}")),
    };
    // What it receives ends with it.
    let coming = client.until(&cancel, deadline);
    let received = received::before(&coming, assignment, &dir.join("received"), &|text| {
        say(Stream::Runix, text)
    });
    let leaving = client.until(&cancel, None);
    let single = Single {
        run: u32::try_from(task.pipeline).unwrap_or(u32::MAX),
        pipeline: assignment.pipeline.clone(),
        variables: assignment.variables.clone(),
        project: source,
        dir: logs,
        keep,
        on_event,
        secrets: assignment.secrets.clone(),
        cancel,
        cache: Some(cache.clone()),
        source: Some((
            assignment.source.repository.clone(),
            assignment.source.revision.clone(),
        )),
        peers: assignment.peers.clone(),
        received,
        usual: assignment.usual.clone(),
        input,
        // What the agent lets its jobs reach inside, from its environment.
        internal: runix_executor::internal_networks(),
        private: view,
        cloned: true,
        most,
        apart: apart.clone(),
    };
    // The folders it keeps: from the server, when this machine has not their key.
    let shared = folders::before(&coming, assignment, &single.project, &cache, &|text| {
        say(Stream::Runix, text)
    });
    if let Some(end) = coming.end.as_ref().and_then(JobEnd::reached) {
        return JobResult {
            status: match end {
                End::Cancelled => Status::Cancelled(
                    "cancelled while its artifacts and its folders were received".into(),
                ),
                _ => Status::TimedOut { step: 0 },
            },
            duration: started.elapsed(),
            ..lost("not begun: its artifacts and its folders were still coming".into())
        };
    }
    // The folder is removed by the agent, once the artifacts are sent; the cache stays.
    let result = runix_executor::run_one(&assignment.job, &single);
    if let Some(shared) = shared
        && result.status == Status::Passed
    {
        folders::after(&leaving, task, &shared, &cache, &|text| {
            say(Stream::Runix, text);
        });
    }
    result
}

/// Set when this program is told to end: see [`halted_by`].
static HALT: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

/// The agents of this program stop once `halt` is set: they take no job any more, ask those
/// they run to end, and give them back to the server. (The `stop` of [`serve`] lets those
/// that run go to their end.)
pub fn halted_by(halt: Arc<AtomicBool>) {
    let _ = HALT.set(halt);
}

fn halted() -> bool {
    HALT.get().is_some_and(|h| h.load(Ordering::Relaxed))
}

/// The room on the disk of an agent, looked after as it runs: once a day, and when little
/// is left ([`runix_executor::room`]).
#[derive(Default)]
struct Room {
    last: Option<Instant>,
    making: Option<std::thread::JoinHandle<Vec<String>>>,
    /// Little is left, and it was said.
    told: bool,
}

/// Below it (or a tenth of a small disk), an agent makes room: before the server gives it no
/// job any more.
const LITTLE: u64 = 2 << 30;

impl Room {
    /// Whether what is left on the disk is little.
    fn little(machine: &protocol::MachineLoad) -> bool {
        machine.disk_total > 0 && machine.disk_available < LITTLE.min(machine.disk_total / 10)
    }

    /// Begins to make room when it is time, and says what the last time removed.
    fn look(&mut self, machine: &protocol::MachineLoad, work: &Path, say: &dyn Fn(&str)) {
        if let Some(made) = self.making.take_if(|m| m.is_finished()) {
            for line in made.join().unwrap_or_default() {
                say(&line);
            }
        }
        let little = Self::little(machine);
        self.told &= little;
        let every = Duration::from_secs(if little { 600 } else { 86_400 });
        if self.making.is_some() || self.last.is_some_and(|at| at.elapsed() < every) {
            return;
        }
        self.last = Some(Instant::now());
        if little && !std::mem::replace(&mut self.told, true) {
            say(&format!(
                "little room is left on its disk ({} MB): what no job has used for a day is removed",
                machine.disk_available >> 20
            ));
        }
        let caches = work.join("cache");
        self.making = std::thread::Builder::new()
            .name("runix-room".into())
            .spawn(move || runix_executor::room::make(&caches, little))
            .ok();
    }
}

/// Where the agent keeps the cache of a repository, from one job to the next: next to
/// the folders of its jobs, one per repository.
pub fn cache_dir(job_dir: &Path, repository: &str) -> PathBuf {
    job_dir
        .parent()
        .unwrap_or(job_dir)
        .join("cache")
        .join(&runix_cache::sha256(repository.as_bytes())[..16])
}

#[cfg(test)]
mod lines_tests {
    use super::*;

    #[test]
    fn room_is_made_before_an_agent_gets_no_job_any_more() {
        let left = |available: u64, total: u64| {
            Room::little(&protocol::MachineLoad {
                disk_total: total,
                disk_available: available,
                ..Default::default()
            })
        };
        assert!(left(1 << 30, 100 << 30) && !left(3 << 30, 100 << 30));
        assert!(left(900 << 20, 10 << 30) && !left(1200 << 20, 10 << 30));
        // Not known.
        assert!(!left(0, 0));
    }

    #[test]
    fn a_command_that_prints_without_end_is_slowed_once_many_lines_wait() {
        let lines = Mutex::default();
        let line = || Line::now(Stream::Stdout, "y");
        let began = Instant::now();
        for _ in 0..150 {
            print(&lines, line(), 100);
        }
        assert!(began.elapsed() >= Duration::from_millis(50));
        assert_eq!(lines.lock().unwrap().len(), 150, "none is lost");
    }

    #[test]
    fn a_text_is_as_long_as_it_is_written_in_json() {
        let every: String = (0..=0x2ff).filter_map(char::from_u32).collect();
        for text in ["", "a line", "\"C:\\\\app\"\t\u{1b}[1m", "é…🚀", &every] {
            let json = serde_json::to_string(text).unwrap();
            assert_eq!(written(text), json.len(), "{json}");
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;

    #[test]
    fn a_tool_is_shown_with_its_libraries_and_nothing_beside() {
        let home = Path::new("/home/ci");
        let shown = |tool: &str| whole(home, &home.join(tool));
        let node = ".nvm/versions/node/v22.12.0";
        assert_eq!(shown(&format!("{node}/bin")), Some(home.join(node)));
        for tool in [
            ".cargo/bin",
            ".local/bin",
            // pnpm has its folder itself in the `PATH`: its neighbours are keyrings.
            ".local/share/pnpm",
            ".local/share/bin",
        ] {
            assert_eq!(shown(tool), None, "{tool}");
        }
        assert_eq!(whole(home, Path::new("/usr/local/go/bin")), None);
    }

    #[test]
    fn the_sockets_something_listens_on_are_found() {
        let sockets = "Num       RefCount Protocol Flags    Type St Inode Path
ffff8880: 00000002 00000000 00010000 0001 01 23456 /var/snap/lxd/common/lxd/unix.socket
ffff8881: 00000003 00000000 00000000 0001 03 23457 /run/connected
ffff8882: 00000002 00000000 00010000 0001 01 23458 @abstract/one
ffff8883: 00000002 00000000 00010000 0001 01 23459 /srv/with a space.sock
ffff8884: 00000003 00000000 00000000 0001 03 23460
";
        let found: Vec<PathBuf> = listening(sockets).collect();
        assert_eq!(
            found,
            [
                Path::new("/var/snap/lxd/common/lxd/unix.socket"),
                Path::new("/srv/with a space.sock"),
            ]
        );
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn an_identity_is_kept_for_its_owner_and_knows_what_it_registered_as() {
        let dir = std::env::temp_dir().join(format!("runix-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let profile = runix_runner_agent::detect(&dir);
        let config = Config {
            server: "http://127.0.0.1:1".into(),
            token: "t".into(),
            name: "box".into(),
            capacity: 2,
            work: dir.clone(),
            poll: Duration::from_secs(1),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let register = registration(&config, &profile);
        let same = Identity::fingerprint(&register);
        // The free disk changes all the time: not what it registered as.
        let mut moved = register.clone();
        moved.profile.machine.disk_free += 4096;
        assert_eq!(Identity::fingerprint(&moved), same);
        let mut more = register.clone();
        more.capacity = 3;
        assert_ne!(Identity::fingerprint(&more), same);

        let identity = Identity {
            server: config.server.clone(),
            agent: "agent-1".into(),
            secret: "s".into(),
            offline_after: 30,
            registered_as: same,
            renew_every: 86_400,
            since: 1_700_000_000,
            most: runix_executor::Most {
                memory: Some(1 << 30),
                ..Default::default()
            },
            name: Some("a".into()),
            capacity: Some(4),
        };
        let path = dir.join(IDENTITY);
        identity.save(&path).unwrap();
        assert_eq!(Identity::load(&path), Some(identity));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod transfer_tests {
    use super::*;
    use std::io::{Read, Write};

    /// A server that takes a file slowly: `bytes` a time, every 100 ms, then says it has
    /// it. A client that goes stops it. How much it has already is not told: it is older.
    fn slow(bytes: usize) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buffer = vec![0; bytes];
                let mut end = Vec::new();
                while let Ok(n) = stream.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    if buffer.starts_with(b"GET ") {
                        let _ = stream.write_all(
                            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        break;
                    }
                    end.extend_from_slice(&buffer[..n]);
                    // The last chunk, empty.
                    if end.ends_with(b"\r\n0\r\n\r\n") {
                        let _ =
                            stream.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n");
                        break;
                    }
                    end.drain(..end.len().saturating_sub(16));
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        address
    }

    /// A file larger than what the system holds of it on its way, that does not compress.
    fn file(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("runix-{name}-{}", std::process::id()));
        let mut seed = 1u32;
        let bytes: Vec<u8> = (0..32 << 20)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_file_takes_longer_than_any_other_request_may() {
        let path = file("transfer");
        let limit = Duration::from_millis(500);
        let client = Client::limited(&slow(1 << 20), limit, limit);
        let began = Instant::now();
        let sent = client.upload(&"ab".repeat(32), &path).unwrap();
        assert_eq!(sent, 32 << 20);
        assert!(began.elapsed() > limit * 2, "{:?}", began.elapsed());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_file_that_does_not_go_on_is_given_up() {
        let path = file("stalled");
        // Taken by nobody: accepted by the system alone.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let limit = Duration::from_millis(500);
        let client = Client::limited(&address, limit, limit);
        let began = Instant::now();
        assert!(matches!(
            client.upload(&"ab".repeat(32), &path),
            Err(Error::Unreachable(_))
        ));
        assert!(began.elapsed() < Duration::from_secs(20));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn what_a_job_receives_ends_with_it() {
        const SIZE: u64 = 1 << 20;
        // A server that gives a kilobyte every 20 ms: 20 s for the file.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {SIZE}\r\n\r\n");
                while stream.write_all(&[7; 1024]).is_ok() {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        });
        let path = std::env::temp_dir().join(format!("runix-ends-{}", std::process::id()));
        let task = Task {
            pipeline: 1,
            job: 0,
        };
        let client = Client::limited(&address, LIMIT, STALLED);
        let sha256 = runix_artifacts::sha256_of_bytes(&vec![7; SIZE as usize]);
        let asked = |client: &Client| {
            let got = client.received_file(task, &sha256, SIZE, &path);
            got.unwrap_err().to_string()
        };
        let began = Instant::now();
        let cancelled = Arc::new(AtomicBool::new(false));
        let later = cancelled.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            later.store(true, Ordering::Relaxed);
        });
        let job = client.until(&cancelled, None);
        assert!(asked(&job).contains("the job is cancelled"));
        assert!(asked(&job).contains("the job is cancelled"), "asks no more");
        let job = client.until(
            &Arc::default(),
            Some(Instant::now() + Duration::from_millis(300)),
        );
        assert!(asked(&job).contains("the job is out of time"));
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "{:?}",
            began.elapsed()
        );
        let _ = std::fs::remove_file(&path);
    }

    /// A server that reads what it is sent, then answers `answer` after `wait`.
    fn late(wait: Duration, answer: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    // Small requests: whole well before the answer.
                    let mut answering = stream.try_clone().unwrap();
                    std::thread::spawn(move || {
                        std::thread::sleep(wait);
                        let _ = answering.write_all(answer.as_bytes());
                        let _ = answering.shutdown(std::net::Shutdown::Write);
                    });
                    let mut buffer = [0; 4096];
                    while stream.read(&mut buffer).is_ok_and(|n| n > 0) {}
                });
            }
        });
        address
    }

    const TASK: Task = Task {
        pipeline: 1,
        job: 0,
    };

    /// The machine of the server died once it had the request: a small one does not wait
    /// for the time a large file takes, another node is there to take it.
    #[test]
    fn a_server_that_says_nothing_is_waited_for_by_the_size_of_what_it_got() {
        assert!(Client::new("http://a").patience(1 << 10) <= Duration::from_secs(60));
        // A gigabyte on its way to a bucket, at 100 Mbit/s.
        assert!(Client::new("http://a").patience(1 << 30) > Duration::from_secs(200));

        let limit = Duration::from_millis(500);
        let never = late(Duration::from_secs(600), "");
        let client = Client::limited(&never, limit, limit);
        let path = std::env::temp_dir().join(format!("runix-small-{}", std::process::id()));
        std::fs::write(&path, "small").unwrap();
        let began = Instant::now();
        assert!(matches!(
            client.upload(&"ab".repeat(32), &path),
            Err(Error::Unreachable(_))
        ));
        let result = JobResult {
            id: "build".into(),
            status: Status::Passed,
            attempts: 1,
            duration: Duration::ZERO,
            log: None,
            artifacts: Vec::new(),
            tests: Vec::new(),
            coverage: None,
            findings: None,
            mutants: None,
            outputs: Default::default(),
            measures: None,
            cache: None,
            usage: None,
            toolchains: Vec::new(),
            images: Vec::new(),
            clean: false,
        };
        assert!(matches!(
            client.report(TASK, 1, result, Vec::new()),
            Err(Error::Unreachable(_))
        ));
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "{:?}",
            began.elapsed()
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The server gets a large archive from its bucket and reads it whole before its
    /// first byte: longer than a transfer may otherwise stall.
    #[test]
    fn the_archive_of_folders_the_server_has_to_fetch_first_is_waited_for() {
        let limit = Duration::from_millis(500);
        let server = late(
            limit * 3,
            "HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\narchive",
        );
        let client = Client::limited(&server, limit, limit);
        let sha256 = runix_artifacts::sha256_of_bytes(b"archive");
        assert_eq!(
            client.folder_file(TASK, &sha256, 10 * HANDLED).unwrap(),
            b"archive"
        );
        // A small one is not.
        assert!(matches!(
            client.folder_file(TASK, &sha256, 7),
            Err(Error::Unreachable(_))
        ));
    }
}
