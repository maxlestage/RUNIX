//! What a RUNIX server and the agents of the machines say to each other, over HTTP and
//! JSON. The agent always speaks first: it registers with a registration token, then
//! asks for work, streams the lines of its jobs and reports their results. A machine
//! behind a firewall therefore needs no open port.
//!
//! Every agent request after the registration carries `Authorization: Bearer <secret>`,
//! the secret the server gave the agent when it registered (the server keeps only its
//! SHA-256). The requests of people and tools (submit a pipeline, read it) carry a
//! token of the server.

use std::collections::BTreeMap;

pub use runix_artifacts::{StoredArtifact, StoredFile};
use runix_executor::{JobResult, Outcome, Status, Stream};
use runix_runner_agent::Profile;
use runix_workflow::PlannedJob;
use serde::{Deserialize, Serialize};

/// `POST`: an agent registers. Body [`Register`], answer [`Registered`].
pub const REGISTER: &str = "/api/v1/agents/register";
/// `POST`: an agent renews its secret (with the one it has). Answer [`Renewed`]; the
/// secret it used is still accepted until it uses the new one.
pub const RENEW: &str = "/api/v1/agents/renew";
/// `POST`: an agent leaves by itself (an ephemeral agent, once it ran its job): its
/// secret is refused from then on. Answer `204`; `409` while it runs a job.
pub const LEAVE: &str = "/api/v1/agents/leave";
/// `POST`: an agent is alive. Body [`Heartbeat`], answer `204`.
pub const HEARTBEAT: &str = "/api/v1/agents/heartbeat";
/// `POST`: an agent asks for a job. Body [`Ask`], answer [`Assignment`], or `204` when
/// there is none, after as long as it accepts to wait for one.
pub const NEXT: &str = "/api/v1/agents/jobs/next";
/// `POST` / `GET`: the pipelines. Body [`Submit`], answer [`Submitted`]; or the list.
pub const PIPELINES: &str = "/api/v1/pipelines";
/// `POST`: a pipeline simulated before it runs, on the server as it is now. Body
/// [`Submit`], answer [`Simulation`]; nothing is queued, nothing runs.
pub const SIMULATE: &str = "/api/v1/pipelines/simulate";
/// `POST` [`Start`]: starts the workflow of a repository, whose `trigger:` says
/// `manual: true`, with the event `manual`; answer [`Submitted`].
pub const START: &str = "/api/v1/pipelines/start";

/// A pipeline simulated before it runs: its plan, where each job would go among the
/// machines of the server, how long it usually takes there, what would stop it, and
/// how long the whole would take.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Simulation {
    pub name: String,
    pub stages: usize,
    pub jobs: Vec<SimulatedJob>,
    /// What would stop it: a job no machine can run, a secret the server would not give.
    pub problems: Vec<String>,
    /// What is worth knowing: machines offline, jobs never run here before…
    pub notes: Vec<String>,
    /// From the start to the end, if every job took its usual time and found a machine
    /// at once: the longest chain of jobs. None when no job that runs is known.
    pub duration_ms: Option<u64>,
    /// The machine time of the jobs whose time is known.
    pub machine_ms: u64,
    /// Jobs that run whose time is not known (never passed on this server).
    pub unknown: usize,
}

/// A job of a [`Simulation`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatedJob {
    pub id: String,
    pub stage: usize,
    pub needs: Vec<String>,
    /// Where it runs: `linux`, `macos · mac-native`…
    pub runner: String,
    /// Marked `execution: simulated`.
    pub simulated: bool,
    /// `runs`, `skipped: …`, `waits for an approval`.
    pub fate: String,
    /// The machines of the server that can run it, online or not.
    pub machines: Vec<String>,
    /// Of those, online now.
    pub online: usize,
    /// Where it would go now: `mac-mini`, or why it would wait.
    pub placement: Option<String>,
    /// How long it usually takes there (the median of its last runs that passed).
    pub estimate_ms: Option<u64>,
    /// Its last runs: `failed 2 of its last 5 runs`.
    pub history: Option<String>,
    /// The longest it may run, in seconds.
    pub timeout: Option<u64>,
}

/// `GET`: what the server remembers of the tests (`?branch=&runner=&platform=&runs=`),
/// a `runix_tests::Report`.
pub const TESTS: &str = "/api/v1/tests";
/// `GET`: how what the jobs measured changed over the runs of each branch
/// (`?project=&branch=&job=&name=&runs=`), a list of [`runix_tests::measures::Trend`], the
/// worst change first.
pub const MEASURES: &str = "/api/v1/measures";
/// `GET`: the agents and their state, a list of [`AgentView`].
pub const AGENTS: &str = "/api/v1/agents";

/// `POST`: of a list of SHA-256, the files the server does not have yet (a list).
pub const BLOBS_MISSING: &str = "/api/v1/agents/blobs/missing";

/// `POST`: small files in one request, as `runix_artifacts::transfer::bundle` puts them
/// together, each kept only if its content has the SHA-256 it is given.
pub const BLOBS_TOGETHER: &str = "/api/v1/agents/blobs/together";

/// `PUT`: a file of an artifact, its bytes as the body. The server keeps it only if its
/// content has that SHA-256.
pub fn blob(sha256: &str) -> String {
    format!("/api/v1/agents/blobs/{sha256}")
}

/// A part of a URL path, with everything but unreserved characters percent-encoded.
pub fn encode(segment: &str) -> String {
    let mut out = String::new();
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `PUT` (a [`SetSecret`]), `DELETE` (`?repository=`): a secret of the server.
pub fn secret(name: &str) -> String {
    format!("{SECRETS}/{}", encode(name))
}

/// `GET`: the secrets, without their values (a list of [`SecretView`]).
pub const SECRETS: &str = "/api/v1/secrets";

/// A secret to set, or to replace (rotation).
#[derive(Clone, Serialize, Deserialize)]
pub struct SetSecret {
    /// The repository whose pipelines get it, as their source says; empty for a secret
    /// of an organisation.
    #[serde(default)]
    pub repository: String,
    /// A secret of an organisation instead: given to the pipelines of all its
    /// repositories, after a secret of the same name of the repository itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organisation: Option<String>,
    /// The branches it is given to (globs); every branch when empty.
    #[serde(default)]
    pub branches: Vec<String>,
    /// The jobs it is given to (globs on their id); every job that names it when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<String>,
    /// The pipelines it is given to (globs on their name); every pipeline when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipelines: Vec<String>,
    /// The environment it belongs to: given only to the deployments to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// A temporary secret: given to no job this many seconds from now on, then removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    /// Given only to a manual job a person approved (one with the `approve`
    /// permission, on the pipeline or when submitting it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approval: bool,
    /// Kept in an external system of secrets instead (`vault:PATH#FIELD`: the path of
    /// the Vault API after `/v1/`, and the field): the server reads the value there,
    /// and again when it changes. No value then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default)]
    pub value: runix_secrets::Value,
}

/// A secret as it is listed: never its value.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SecretView {
    pub name: String,
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organisation: Option<String>,
    pub branches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipelines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// When a temporary secret is given no more (seconds since 1970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Given only to a manual job a person approved.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approval: bool,
    /// Where it is kept outside RUNIX (`vault:PATH#FIELD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// When its value last changed (set, or read again from where it is kept).
    pub updated_at: u64,
}

/// `GET`: a file of an artifact of a job, as bytes.
pub fn artifact_file(task: Task, name: &str, path: &str) -> String {
    let path: Vec<String> = path.split('/').map(encode).collect();
    format!(
        "{PIPELINES}/{}/jobs/{}/artifacts/{}/{}",
        task.pipeline,
        task.job,
        encode(name),
        path.join("/")
    )
}

/// The folders a job keeps from one run to the next (`cache: { directories }`), as
/// the server shares them between the machines of a system and an architecture: what
/// its archive is of, and the file that lists its pieces (a blob, by its SHA-256:
/// [`SealedPiece`]s, in JSON). Each piece is a blob of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderArchive {
    #[serde(flatten)]
    pub meta: runix_executor::folders::Meta,
    pub sha256: String,
    /// What its pieces take, each once.
    pub size: u64,
    /// The machine that kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The branch of the pipeline that kept it, set by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// A piece of an archive of folders, encrypted with the key of its repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedPiece {
    /// What the agents of the repository know it by (`runix_secrets::pieces`).
    pub name: String,
    /// The blob it is.
    pub sha256: String,
    pub size: u64,
}

/// The folders jobs keep (`cache: { directories }`) that the server holds: `GET` lists
/// them (`?repository=R&branch=B&job=J` narrows the list), `DELETE ?repository=R`
/// forgets those of a repository (`&branch=B&job=J` narrows it) and answers
/// [`CachesForgotten`]; as `travis cache --delete`.
pub const CACHES: &str = "/api/v1/caches";

/// An archive of folders the server holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheView {
    pub repository: String,
    /// `linux-x86_64`.
    pub platform: String,
    pub job: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub key: String,
    pub size: u64,
    pub sha256: String,
    /// The machine that kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// When it was kept, and when a job last asked for it: in milliseconds since 1970.
    pub kept_at: u64,
    pub used_at: u64,
}

/// What `DELETE` [`CACHES`] forgot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachesForgotten {
    pub forgotten: Vec<CacheView>,
}

/// What the server answers when it keeps an archive of folders: those it forgot to stay
/// under the cache quota of the repository (`runix server --cache-quota`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldersKept {
    #[serde(default)]
    pub forgotten: Vec<String>,
}

/// `GET ?key=KEY`: of the folders of the job of `task` the server keeps for machines of
/// the system and architecture of this agent, the archive of that key, or else the
/// newest ([`FolderArchive`]; 404: none): of the branch of its pipeline, else of its
/// fallback branch (the one a pull request targets, or the default branch). `POST` a [`FolderArchive`] this agent kept for
/// it, its file sent first (refused for a pull request from a fork).
pub fn folders(task: Task) -> String {
    format!("/api/v1/agents/jobs/{}/{}/folders", task.pipeline, task.job)
}

/// `GET`: the repository of the job of `task`, as a bundle of Git, when the server gives it
/// ([`Assignment::source_here`]).
pub fn source(task: Task) -> String {
    format!("/api/v1/agents/jobs/{}/{}/source", task.pipeline, task.job)
}

/// `GET`: the file of an archive [`folders`] gave.
pub fn folder_file(task: Task, sha256: &str) -> String {
    format!("{}/{sha256}", folders(task))
}

/// `GET`: the artifacts of earlier jobs the job of `task` downloads ([`ForJob`], one for
/// each of its steps that does). Then their files: `GET` `/SHA256` for one, `POST` a list
/// of SHA-256 to `/together` for several small ones in one answer.
pub fn received(task: Task) -> String {
    format!(
        "/api/v1/agents/jobs/{}/{}/artifacts",
        task.pipeline, task.job
    )
}

/// An artifact of an earlier job, for the one that downloads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForJob {
    /// The job that kept it.
    pub job: String,
    pub name: String,
    #[serde(default)]
    pub files: Vec<StoredFile>,
    /// Why it is not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// `POST`: lines of the log of a job the agent runs. Body: a list of [`Line`].
pub fn lines(task: Task) -> String {
    format!("/api/v1/agents/jobs/{}/{}/lines", task.pipeline, task.job)
}

/// [`lines`], numbered: of attempt `attempt`, the first line being line `from` (from 0)
/// of what the agent sent for it. A batch sent again is kept once.
pub fn lines_from(task: Task, attempt: u32, from: u64) -> String {
    format!("{}?attempt={attempt}&from={from}", lines(task))
}

/// Where a batch of lines comes in the log of an attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub from: Option<u64>,
}

/// The most a server reads of a [`Finish`], in bytes: half a million tests, or files.
pub const MOST_FINISH: usize = 128 << 20;

/// `POST`: the result of a job the agent ran. Body [`Finish`].
pub fn finish(task: Task) -> String {
    format!("/api/v1/agents/jobs/{}/{}/finish", task.pipeline, task.job)
}

/// `GET`: a pipeline, as a [`PipelineView`].
pub fn pipeline(id: u64) -> String {
    format!("{PIPELINES}/{id}")
}

/// `GET`: the same, without what the reports of its jobs hold (`tests`, `coverage`,
/// `findings`, `mutants`, `measures`) nor the `files` of their artifacts, which can be tens
/// of megabytes: for who asks again and again, or only where the jobs are. A server that
/// does not know it gives the whole.
pub fn brief(id: u64) -> String {
    format!("{}?brief=true", pipeline(id))
}

/// `POST`: the job run again, alone, to be debugged: its checkouts, then a shell. Body
/// [`DebugRequest`]; answer [`Submitted`] (the new pipeline, its job 0).
pub fn debug(task: Task) -> String {
    format!("{PIPELINES}/{}/jobs/{}/debug", task.pipeline, task.job)
}

/// How long the shell of a job run to be debugged may stay open (`30m` when not said;
/// [`DEBUG_MAX`] at most).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DebugRequest {
    #[serde(default)]
    pub time: Option<String>,
}

/// The longest a shell of a job run to be debugged stays open: 2 hours.
pub const DEBUG_MAX: u64 = 2 * 3600;

/// `POST`: lines typed in the shell of a job run to be debugged. Body [`Typed`].
pub fn input(task: Task) -> String {
    format!("{PIPELINES}/{}/jobs/{}/input", task.pipeline, task.job)
}

/// `POST` (by its agent): what was typed in the shell of a job since it last asked;
/// answer [`Typed`].
pub fn agent_input(task: Task, attempt: u32) -> String {
    format!(
        "/api/v1/agents/jobs/{}/{}/input?attempt={attempt}",
        task.pipeline, task.job
    )
}

/// Lines typed in the shell of a job; `end`: nothing more will be (its shell reads the
/// end of its input).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Typed {
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub end: bool,
}

/// `GET`: the log of a job of a pipeline, as text (`?timestamps=true`: each line after
/// when it was written; `?level=warning`: its lines of that level or worse;
/// `?format=jsonl`: a [`LogEntry`] a line; `?follow=true`: its lines as they come,
/// until the job ends).
pub fn log(task: Task) -> String {
    format!("{PIPELINES}/{}/jobs/{}/log", task.pipeline, task.job)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Register {
    /// A registration token of the server.
    pub token: String,
    pub name: String,
    /// Jobs the agent runs at the same time.
    pub capacity: usize,
    /// What the machine is, detected on the machine.
    pub profile: Profile,
    /// The organisations it is reserved to (the owners of the projects, `acme` for
    /// `acme/api`): it takes their jobs only. None: it is shared, and takes every job.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub organisations: Vec<String>,
    /// The projects it is reserved to (`acme/api`, the path of their repository), or
    /// groups of them (`acme/mobile/*`, every project under it): it takes their jobs
    /// too, and those of no other project unless its organisation is among
    /// `organisations`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// The secret of the agent it is already, when it registers again: that agent is
    /// updated (its id, paused or not, its history stay). None: a new agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// What the server says (403) of an agent whose requests come with another certificate
/// than its own: with its token, it registers again, for the one it has now.
pub const BOUND: &str = "is bound to the certificate it registered with";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registered {
    pub agent: String,
    /// The credential of this agent, shown once.
    pub secret: String,
    /// The agent is considered lost after this many seconds without a heartbeat.
    pub offline_after: u64,
    /// Every how many seconds it renews its secret ([`RENEW`]), between two jobs; 0
    /// (or a server that does not say): never.
    #[serde(default)]
    pub renew_every: u64,
}

/// A new secret for an agent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Renewed {
    /// Given once: the one it used is refused once it used this one.
    pub secret: String,
    /// Every how many seconds it renews it; 0: never.
    #[serde(default)]
    pub renew_every: u64,
}

/// What an agent that asks for a job says ([`NEXT`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    /// How many seconds it accepts to wait for one, answered at once when a job becomes
    /// ready for it. Such an agent says in a heartbeat that it has the job before it
    /// starts it: one never said is given to another. 0, or an agent of before, which
    /// says nothing: it does not wait. A server of before answers at once too.
    #[serde(default)]
    pub wait: u64,
    /// The jobs it has, those that ended whose result the server does not have yet
    /// included. Another given to it, of which it never said a word, was lost on the way
    /// (the server was killed as it answered): given again at once. None when it does not
    /// know, or from an agent of before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has: Option<Vec<Task>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Heartbeat {
    /// The jobs it is running.
    pub running: Vec<Task>,
    /// What its machine uses now, as it measured it; none for a machine of RUNIX LAB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineLoad>,
    /// What the agent said since its last heartbeat (its own log: registered, the jobs
    /// it took and how they ended, the server it could not reach…).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<Line>,
    /// It stops: it is given no other job, and none is kept for it to come back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopping: bool,
    /// It has just started again: it runs nothing of what it ran before, but what
    /// `running` says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restarted: bool,
    /// The jobs it was stopped in the middle of: another machine may take them now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub given_back: Vec<Task>,
    /// What time its clock says (milliseconds since 1970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// What its machine can run, when that changed since the server was told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Tools>,
}

/// What the machine of an agent can run, as the agent found it again while it runs. Never
/// its tags, its limits, its platform or whom it is reserved to: those are registered.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tools {
    pub capabilities: Vec<runix_runner_agent::Capability>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub simulators: Vec<String>,
}

/// How long ago something was last heard from, in words: `42 s`, `5 min`, `3 h`, `2 days`.
pub fn ago(seconds: u64) -> String {
    match seconds {
        0..120 => format!("{seconds} s"),
        120..7_200 => format!("{} min", seconds / 60),
        7_200..172_800 => format!("{} h", seconds / 3_600),
        _ => format!("{} days", seconds / 86_400),
    }
}

/// A clock wrong by that many seconds, in words: `412 s behind`.
pub fn clock_said(seconds: i64) -> String {
    format!(
        "{} s {}",
        seconds.unsigned_abs(),
        if seconds < 0 { "behind" } else { "ahead of" }
    )
}

/// What the machine of an agent uses now, measured on the machine by the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MachineLoad {
    /// Bytes of memory.
    pub memory_total: u64,
    /// Bytes of memory new work can still have.
    pub memory_available: u64,
    /// Load averages over 1, 5 and 15 minutes; none before the agent knows them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<[f64; 3]>,
    /// The disk the agent works on: its size, and what can still be written.
    pub disk_total: u64,
    pub disk_available: u64,
}

impl MachineLoad {
    /// This machine now, the agent working in `work`.
    pub fn measure(work: &std::path::Path) -> MachineLoad {
        let host = runix_runner_agent::system::host();
        let disk = runix_runner_agent::system::disk(work);
        MachineLoad {
            memory_total: host.memory_total,
            memory_available: host.memory_available,
            load: host.load,
            disk_total: disk.as_ref().map_or(0, |d| d.total),
            disk_available: disk.map_or(0, |d| d.available),
        }
    }
}

/// The answer to a heartbeat.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beat {
    /// Of the jobs it runs, those to stop: they were cancelled.
    #[serde(default)]
    pub cancel: Vec<Task>,
    /// Those the server no longer expects of it (given to another agent while it did not
    /// answer, or forgotten): their results would be refused.
    #[serde(default)]
    pub lost: Vec<Task>,
    /// A job it will most likely be given once those before it pass: it may fetch the
    /// folders that job keeps meanwhile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<Ahead>,
}

/// A job foreseen for an agent, whose folders ([`folders`]) it may read already.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ahead {
    pub task: Task,
    /// The names of its pipeline and of the job.
    pub pipeline: String,
    pub job: String,
    pub repository: String,
    /// The key the folders of its repository are encrypted with
    /// ([`Assignment::folders_key`]).
    pub folders_key: runix_secrets::Value,
}

/// A job of a pipeline: the pipeline, and the index of the job in its plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Task {
    pub pipeline: u64,
    pub job: usize,
}

/// Where the source of a pipeline comes from: a Git repository, at a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// A URL or a path that `git clone` understands.
    pub repository: String,
    /// A commit, a branch or a tag.
    pub revision: String,
}

/// A job handed to an agent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assignment {
    pub task: Task,
    /// The name of the pipeline.
    pub pipeline: String,
    /// What it runs for, as variables of its steps (`RUNIX_BRANCH`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<(String, String)>,
    pub source: Source,
    pub job: PlannedJob,
    /// Which attempt this is: more than 1 when the agent that ran it before was lost.
    pub attempt: u32,
    /// The secrets the job asked for (never shown in debug output).
    #[serde(default)]
    pub secrets: Vec<(String, runix_secrets::Value)>,
    /// The peers its `federate` steps may use: their addresses and tokens.
    #[serde(default)]
    pub peers: Vec<runix_executor::federation::PeerAccess>,
    /// What opens its repository, when it is private: for its clone only.
    #[serde(default)]
    pub git: Option<crate::credentials::GitCredential>,
    /// Of a pull request from a fork: its submodules come from the host of its
    /// repository alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fork: bool,
    /// The server gives its source ([`source`]) when the agent cannot clone it: a pull
    /// request from a fork of a private repository.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_here: bool,
    /// The shared cache: the last result of this job recorded on a machine of this
    /// system and architecture, which it reuses when its steps and inputs are the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<runix_cache::Entry>,
    /// The key the folders of its repository are encrypted with on the server, when the
    /// job keeps folders (`cache: { directories }`): they are sent encrypted, and opened
    /// once fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders_key: Option<runix_secrets::Value>,
    /// What the measures of the job usually are, on the branch it is compared with, when it
    /// has a `measures:` step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usual: Vec<runix_tests::measures::Measure>,
}

/// A line of a log as structured data: what `GET` [`log`]`?format=jsonl` gives, one a
/// line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Its number in the whole log, from 1.
    pub number: usize,
    pub stream: Stream,
    /// When it was written, in milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// `error`, `warning`, `info` or `debug`.
    pub level: String,
    pub text: String,
    /// A line that is a JSON object (the log of a program that writes structured logs):
    /// its message, and its fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Map<String, serde_json::Value>>,
    /// In the log of a pipeline: the job it is of (its `number` is its own in the log of
    /// that job).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub stream: Stream,
    pub text: String,
    /// When it was written, in milliseconds since 1970: by the machine that ran the job
    /// for its own lines, by the server for those it adds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

impl Line {
    /// A line written now.
    pub fn now(stream: Stream, text: impl Into<String>) -> Line {
        Line {
            stream,
            text: text.into(),
            at: Some(now_millis()),
        }
    }
}

/// Milliseconds since 1970, now.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Finish {
    pub result: JobResult,
    /// The attempt it reports: sent again, a result already received is accepted once.
    #[serde(default)]
    pub attempt: Option<u32>,
    /// The artifacts it kept, whose files the agent sent first.
    #[serde(default)]
    pub artifacts: Vec<StoredArtifact>,
    /// The entry its cache recorded when it passed: shared with the other machines of
    /// this system and architecture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<runix_cache::Entry>,
}

/// A pipeline to run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Submit {
    /// The workflow file, as text.
    pub workflow: String,
    pub source: Source,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    /// Jobs approved in advance (`manual: true`), by name or id; `all` approves them all.
    #[serde(default)]
    pub approve: Vec<String>,
    /// The values of its `parameters:`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "given")]
    pub parameters: BTreeMap<String, String>,
}

/// `POST /api/v1/pipelines/start`: the workflow a repository has, as it is there.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    /// As `git clone` takes it.
    pub repository: String,
    /// The branch or the tag it runs at (`main`, `v1.0.0`, or whole:
    /// `refs/tags/v1.0.0`); its default branch when none is named.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "given")]
    pub parameters: BTreeMap<String, String>,
}

/// The values of parameters: `true` and `3` are written as well as `"true"` and `"3"`.
fn given<'de, D: serde::Deserializer<'de>>(from: D) -> Result<BTreeMap<String, String>, D::Error> {
    let values = BTreeMap::<String, runix_workflow::model::Scalar>::deserialize(from)?;
    Ok((values.into_iter())
        .map(|(name, value)| (name, value.to_string()))
        .collect())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Submitted {
    pub pipeline: u64,
    pub jobs: usize,
}

/// Where a job of a pipeline is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
pub enum JobState {
    /// Waiting for its dependencies, or for a machine that can run it.
    #[default]
    Queued,
    Running,
    Done(Status),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobView {
    pub id: String,
    pub state: JobState,
    /// What its workflow calls the step it stopped at, when it names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_name: Option<String>,
    /// The agent that runs it, or ran it.
    pub agent: Option<String>,
    pub attempts: u32,
    /// Why it is still queued, when no agent can take it.
    pub waiting: Option<String>,
    /// The artifacts it kept, on the server.
    #[serde(default)]
    pub artifacts: Vec<StoredArtifact>,
    /// The system and the tools of the machine that ran it, with their versions.
    #[serde(default)]
    pub tools: Vec<Tool>,
    /// The tests of its reports.
    #[serde(default)]
    pub tests: Vec<runix_tests::TestCase>,
    /// Its code coverage, from its reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<runix_tests::coverage::Coverage>,
    /// What the analysis of its code found, from its reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<runix_tests::sarif::Findings>,
    /// What its tests let through, from the reports of its `mutants:` steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutants: Option<runix_tests::mutants::Mutants>,
    /// What it gave to the jobs that depend on it (`outputs:`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String>,
    /// What it measured, from the reports of its `measures:` steps, beside what each measure
    /// usually is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measures: Option<runix_tests::measures::Measures>,
    /// What its cache decided, when it keeps one: reused (from this machine or
    /// another), or what invalidated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<runix_cache::Note>,
    /// What its steps consumed on their machine (CPU time, peak memory, workspace),
    /// when it was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<runix_executor::Usage>,
    /// The toolchains it was given, at the versions installed for it (`node` `lts` →
    /// `22.12.0`): those a replay installs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toolchains: Vec<runix_executor::UsedToolchain>,
    /// The images its container and its services were started from, with their digests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<runix_executor::UsedImage>,
    /// A `reproducible:` job, built from nothing as its agent says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clean: bool,
    /// Its second build, for a `reproducible:` job (in the view of its pipeline alone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuilt: Option<Rebuilt>,
    /// Its failure does not fail the pipeline, nor stop the jobs that depend on it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
    /// Where it runs: `linux`, `macos · mac-native`…
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// When it was queued, taken by a machine, and done (milliseconds since 1970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<u64>,
    /// When it could start: queued, and the jobs it needs done (not for a manual job).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
}

impl JobView {
    /// The step it stopped at, as it is told: `step 2 "Install the tools"`.
    pub fn step(&self, step: usize) -> String {
        runix_workflow::step_told(step, self.step_name.as_deref())
    }
}

/// `GET` (a list of [`Release`]) or `POST` (a [`NewRelease`]): the releases.
pub const RELEASES: &str = "/api/v1/releases";

/// `GET`: a release. With `/publish` or `/unpublish` (`POST`), its state changes; with
/// `/SHA256SUMS` (`GET`), its checksums, as `sha256sum -c` reads them; with `/lineage`
/// (`GET`), its [`Lineage`].
pub fn release(version: &str) -> String {
    format!("{RELEASES}/{}", encode(version))
}

/// A release to create from a pipeline that is done.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewRelease {
    /// `1.2.0`, `v2.0.0-beta.1`…
    pub version: String,
    pub pipeline: u64,
    /// The notes; written from the pipeline when absent.
    #[serde(default)]
    pub notes: Option<String>,
    /// From a hybrid pipeline (with simulated jobs): a simulated release, never
    /// published. Required for such a pipeline.
    #[serde(default)]
    pub simulated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseState {
    Draft,
    Published,
    Unpublished,
}

/// A file of a release: from an artifact of a job of its pipeline, or attached to its
/// draft (then under [`ATTACHED`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub job: usize,
    pub job_id: String,
    pub artifact: String,
    pub path: String,
    pub sha256: String,
    pub size: u64,
    /// Attached to the draft, not made by a job: by whom, when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached: Option<Attached>,
    /// Whether it is a program that runs, as its agent said when it kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<bool>,
}

/// Where the files attached to a release are: `attached/FILE`.
pub const ATTACHED: &str = "attached";

/// Who attached a file to a release, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attached {
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
}

impl Asset {
    /// Its name among the files of its release: `ARTIFACT/PATH`.
    pub fn name(&self) -> String {
        format!("{}/{}", self.artifact, self.path)
    }
}

/// Where a job of a release comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobProvenance {
    pub id: String,
    pub result: String,
    pub agent: Option<String>,
    pub tools: Vec<Tool>,
    pub tests: runix_tests::Summary,
}

/// Where a release comes from: its commit, its pipeline, its jobs, the machines and
/// tools that built it, its tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub repository: String,
    pub commit: String,
    pub branch: Option<String>,
    /// The Git tag its pipeline ran for, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub pipeline: u64,
    pub pipeline_name: String,
    pub outcome: Outcome,
    pub jobs: Vec<JobProvenance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub state: ReleaseState,
    /// Made from simulated results: never published.
    pub simulated: bool,
    pub notes: String,
    pub assets: Vec<Asset>,
    pub provenance: Provenance,
    pub created_at: u64,
    pub published_at: Option<u64>,
    /// The Ed25519 signature of its [`Release::statement`] by the server, in
    /// hexadecimal, made when it was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The public key that signature checks with, in hexadecimal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
    /// Its software bill of materials: a file of its pipeline's artifacts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sbom: Option<Sbom>,
    /// The provenance its pipeline had when it was made, signed: a job that runs again
    /// later does not change it. Left out of the lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attested: Option<runix_provenance::Signed>,
    /// What the server read itself in the lockfiles of its commit, when it was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<Dependencies>,
    /// Its packages checked against OSV: when it was published, then once a day while it
    /// is in service, under a policy on the known vulnerabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<Checked>,
}

/// The dependencies of a commit, from its lockfiles as the server read them in the
/// repository: whatever the SBOM of a job says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependencies {
    /// The third-party packages they lock.
    pub packages: usize,
    /// The list of them, an SBOM the server wrote: its SHA-256 among its files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<String>,
    /// The lockfiles read.
    #[serde(default)]
    pub read: Vec<String>,
    /// Those that are not: nothing is known of their packages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<String>,
    /// How many of the packages are in no SBOM of the release, when it has one, and the
    /// first of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_in_sbom: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    /// The packages whose lockfile has no checksum.
    #[serde(default)]
    pub unpinned: usize,
    /// Why nothing of it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

/// What OSV said of the packages of a release.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    /// The last time it answered, in seconds since 1970.
    pub at: u64,
    pub findings: Vec<Flaw>,
}

/// A known vulnerability of a package of a release, or a malicious package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flaw {
    /// The package, as its package URL.
    pub package: String,
    /// The first one names it.
    pub ids: Vec<String>,
    /// `critical`, `high`, `medium`, `low`, `unknown`.
    pub severity: String,
    #[serde(default)]
    pub malicious: bool,
    /// The versions that fix it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed: Vec<String>,
    /// When it was first found in this release.
    pub since: u64,
}

/// The SBOM of a release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sbom {
    /// `cyclonedx` or `spdx`.
    pub format: String,
    /// `ARTIFACT/PATH`, among the files of the release.
    pub file: String,
    pub sha256: String,
    /// The packages it lists.
    pub packages: usize,
}

/// Release lineage: where a release comes from, link by link (its commit, its
/// pipeline, each job and its tests, each artifact and its signature, its SBOM, its
/// own signature) and where it went (its deployments), each link checked against what
/// the server holds now. `GET` [`release`]`(version)/lineage`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lineage {
    pub version: String,
    pub state: ReleaseState,
    pub simulated: bool,
    pub links: Vec<Link>,
    pub deployments: Vec<LineageDeployment>,
    /// The environments where it runs now.
    pub active_in: Vec<String>,
    /// No link is broken.
    pub holds: bool,
}

/// A link of a lineage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// `commit`, `pipeline`, `job`, `artifact`, `attached`, `sbom`, `signature`.
    pub kind: String,
    /// What it is: `build`, `dist`, the commit…
    pub name: String,
    /// What is known of it: its result, its tests, its files…
    pub detail: String,
    pub check: LinkCheck,
}

/// What checking a link found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "why", rename_all = "snake_case")]
pub enum LinkCheck {
    Holds,
    /// It no longer matches: why.
    Broken(String),
    /// It cannot be checked: why (not signed, not published…).
    Unchecked(String),
}

/// A deployment of a release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageDeployment {
    pub id: u64,
    pub environment: String,
    /// `deploy`, `rollback`, `preview`.
    pub kind: String,
    /// `succeeded`, `failed`, `running`…
    pub state: String,
    pub pipeline: Option<u64>,
    /// Seconds since 1970.
    pub at: u64,
    pub check: LinkCheck,
}

impl Release {
    /// What the server signs: the version, where it comes from, when it was published,
    /// and the checksum of every file.
    pub fn statement(&self) -> String {
        format!(
            "runix release\nversion {}\nrepository {}\ncommit {}\n{}pipeline {}\npublished {}\n\n{}",
            self.version,
            self.provenance.repository,
            self.provenance.commit,
            // Only when there is one: what was signed without a tag still checks.
            self.provenance
                .tag
                .as_ref()
                .map(|t| format!("tag {t}\n"))
                .unwrap_or_default(),
            self.provenance.pipeline,
            self.published_at.unwrap_or(0),
            self.sha256sums()
        ) + &self
            .sbom
            .as_ref()
            .map(|s| format!("\nsbom {} {} {}\n", s.format, s.file, s.sha256))
            .unwrap_or_default()
    }

    /// The checksums of its assets, one line each, as `sha256sum` writes them.
    pub fn sha256sums(&self) -> String {
        self.assets
            .iter()
            .map(|a| format!("{}  {}\n", a.sha256, a.name()))
            .collect()
    }
}

/// `GET`: two releases compared, the first one before the second ([`ReleaseComparison`]).
pub fn release_comparison(from: &str, to: &str) -> String {
    format!("{}/compare/{}", release(from), encode(to))
}

/// What differs between two lists keyed by name: the name, how, before, after.
type Differences<T> = Vec<(String, Change, Option<T>, Option<T>)>;

/// One side of a [`ReleaseComparison`]: a release and where it comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Side {
    pub version: String,
    pub state: ReleaseState,
    pub repository: String,
    pub commit: String,
    pub branch: Option<String>,
    pub pipeline: u64,
    pub outcome: Outcome,
    /// Its tests, every job together.
    pub tests: runix_tests::Summary,
    /// The packages of its SBOM, if it has one.
    pub packages: Option<usize>,
    /// The environments where it runs now.
    pub environments: Vec<String>,
}

/// How a file, a job or a tool differs from one release to the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Change {
    Added,
    Removed,
    Changed,
}

/// A file of the releases that is not the same in both (`ARTIFACT/PATH`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub name: String,
    pub change: Change,
    /// Its SHA-256 and size before, and after.
    pub before: Option<(String, u64)>,
    pub after: Option<(String, u64)>,
}

/// A job of the pipelines that is not the same in both: its result or its tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobChange {
    pub id: String,
    pub change: Change,
    pub before: Option<(String, runix_tests::Summary)>,
    pub after: Option<(String, runix_tests::Summary)>,
}

/// A tool that built them (a compiler, an SDK…) whose version is not the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolChange {
    pub name: String,
    pub change: Change,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Two releases compared: what differs from the first to the second, by name (what
/// is the same is only counted).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseComparison {
    pub from: Side,
    pub to: Side,
    pub files: Vec<FileChange>,
    /// The files the same in both, by SHA-256.
    pub same_files: usize,
    pub jobs: Vec<JobChange>,
    pub tools: Vec<ToolChange>,
}

impl ReleaseComparison {
    /// The two compared. `active` are the environments each runs in now.
    pub fn of(from: &Release, to: &Release, active: (Vec<String>, Vec<String>)) -> Self {
        fn side(r: &Release, environments: Vec<String>) -> Side {
            let mut tests = runix_tests::Summary::default();
            for j in &r.provenance.jobs {
                tests.passed += j.tests.passed;
                tests.failed += j.tests.failed;
                tests.skipped += j.tests.skipped;
            }
            Side {
                version: r.version.clone(),
                state: r.state,
                repository: r.provenance.repository.clone(),
                commit: r.provenance.commit.clone(),
                branch: r.provenance.branch.clone(),
                pipeline: r.provenance.pipeline,
                outcome: r.provenance.outcome,
                tests,
                packages: r.sbom.as_ref().map(|s| s.packages),
                environments,
            }
        }
        /// What differs between two lists keyed by name, in the order of the second,
        /// then those only in the first.
        fn differ<T: PartialEq + Clone>(
            before: &[(String, T)],
            after: &[(String, T)],
        ) -> (Differences<T>, usize) {
            let mut out = Vec::new();
            let mut same = 0;
            for (name, now) in after {
                match before.iter().find(|(n, _)| n == name) {
                    Some((_, then)) if then == now => same += 1,
                    Some((_, then)) => out.push((
                        name.clone(),
                        Change::Changed,
                        Some(then.clone()),
                        Some(now.clone()),
                    )),
                    None => out.push((name.clone(), Change::Added, None, Some(now.clone()))),
                }
            }
            for (name, then) in before {
                if !after.iter().any(|(n, _)| n == name) {
                    out.push((name.clone(), Change::Removed, Some(then.clone()), None));
                }
            }
            (out, same)
        }
        let files = |r: &Release| -> Vec<(String, (String, u64))> {
            r.assets
                .iter()
                .map(|a| (a.name(), (a.sha256.clone(), a.size)))
                .collect()
        };
        let jobs = |r: &Release| -> Vec<(String, (String, runix_tests::Summary))> {
            r.provenance
                .jobs
                .iter()
                .map(|j| (j.id.clone(), (j.result.clone(), j.tests)))
                .collect()
        };
        let tools = |r: &Release| -> Vec<(String, String)> {
            let mut seen: Vec<(String, String)> = Vec::new();
            for t in r.provenance.jobs.iter().flat_map(|j| &j.tools) {
                if !seen.iter().any(|(n, _)| *n == t.name) {
                    seen.push((t.name.clone(), t.version.clone()));
                }
            }
            seen
        };
        let (changed_files, same_files) = differ(&files(from), &files(to));
        let (changed_jobs, _) = differ(&jobs(from), &jobs(to));
        let (changed_tools, _) = differ(&tools(from), &tools(to));
        ReleaseComparison {
            from: side(from, active.0),
            to: side(to, active.1),
            files: changed_files
                .into_iter()
                .map(|(name, change, before, after)| FileChange {
                    name,
                    change,
                    before,
                    after,
                })
                .collect(),
            same_files,
            jobs: changed_jobs
                .into_iter()
                .map(|(id, change, before, after)| JobChange {
                    id,
                    change,
                    before,
                    after,
                })
                .collect(),
            tools: changed_tools
                .into_iter()
                .map(|(name, change, before, after)| ToolChange {
                    name,
                    change,
                    before,
                    after,
                })
                .collect(),
        }
    }
}

/// `GET`: the public key the server signs its releases with ([`SigningKeyView`]).
pub const SIGNING_KEY: &str = "/api/v1/signing-key";

/// `GET`, without a token: the same key as a PEM file, for cosign, openssl and
/// `runix verify`.
pub const SIGNING_KEY_PEM: &str = "/api/v1/signing-key.pem";

/// `GET`: the public keys the server knows (a list of [`KnownKey`]).
pub const SIGNING_KEYS: &str = "/api/v1/signing-keys";

/// `PUT` ([`TrustKey`]): a public key, in hexadecimal, trusted or not any more.
pub fn signing_key(key: &str) -> String {
    format!("{SIGNING_KEYS}/{key}")
}

/// `GET`: the provenance of what a pipeline that passed built, signed: a DSSE envelope,
/// or with `?format=sigstore` a Sigstore bundle.
pub fn provenance(pipeline: u64) -> String {
    format!("{PIPELINES}/{pipeline}/provenance")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningKeyView {
    /// `ed25519`.
    pub algorithm: String,
    /// In hexadecimal.
    pub public_key: String,
}

/// What the server makes of a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyState {
    /// It signs with it.
    Current,
    /// It signed with it, or was told to trust it: what it signed holds.
    Former,
    /// Nothing it signed holds.
    Distrusted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownKey {
    /// In hexadecimal.
    pub public_key: String,
    pub state: KeyState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustKey {
    pub trusted: bool,
}

/// `GET`: the environments (a list of `runix_deploy::Environment`).
pub const ENVIRONMENTS: &str = "/api/v1/environments";
/// The preview environments of the pull requests.
pub const PREVIEWS: &str = "/api/v1/previews";

/// `PUT` (an environment), `GET` (with its journal): an environment. With `/deploy`
/// (`POST`, a `DeployRequest`), `/rollback`, `/lock`, `/unlock`.
pub fn environment(name: &str) -> String {
    format!("{ENVIRONMENTS}/{}", encode(name))
}

/// `GET`: the incidents of the deployments (`runix_deploy::Incident`), the latest first.
pub const INCIDENTS: &str = "/api/v1/incidents";

/// An incident; with `/acknowledge` or `/resolve` (`POST`, a `runix_deploy::IncidentNote`).
pub fn incident(id: u64) -> String {
    format!("{INCIDENTS}/{id}")
}

/// `GET`: a deployment and what it changes. With `/approve` or `/cancel` (`POST`).
pub fn deployment(id: u64) -> String {
    format!("/api/v1/deployments/{id}")
}

/// `GET` (the faults in force), `POST` (a [`FaultRequest`]), `DELETE` (clear them):
/// the faults of RUNIX LAB, on a server started with `--lab` only.
pub const FAULTS: &str = "/api/v1/lab/faults";

/// `GET`: the files kept checked against what the database references (a
/// [`StoreCheck`]): each file the pipelines, the releases, the registries and the kept
/// folders use, every copy of it read again and checked against its digest.
pub const ARTIFACTS_CHECK: &str = "/api/v1/artifacts/check";

/// `POST`: the same, and each copy missing or damaged put back from a sound one.
pub const ARTIFACTS_REPAIR: &str = "/api/v1/artifacts/repair";

/// The files kept reconciled with what the database references.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreCheck {
    /// The files referenced (each once).
    pub files: usize,
    /// Those of which a copy at least is as its digest says.
    pub sound: usize,
    /// Those of which no copy is, with what uses them.
    pub problems: Vec<StoreProblem>,
    /// The copies missing or damaged of the files that have a sound one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<StoreCopy>,
    /// The places that did not answer, and why: `replica-1: …`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub silent: Vec<String>,
    /// The archives of folders forgotten, as no copy of one of their files is sound:
    /// the next jobs make them again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forgotten: Vec<String>,
    /// The files nothing references: the next collection deletes them, once their grace
    /// period is over.
    pub unreferenced: usize,
    pub unreferenced_bytes: u64,
}

/// A copy that is not as it was received, of a file that has a sound one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreCopy {
    /// The name of the file in the buckets: `blobs/ab/abcdef…`.
    pub key: String,
    /// `folder`, `bucket`, `replica-1`…
    pub place: String,
    /// `missing` or `damaged`; with why, when it could not be put back.
    pub state: String,
    /// It was put back from a sound one.
    pub repaired: bool,
}

/// A file referenced that the store cannot give as it was received.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreProblem {
    pub sha256: String,
    /// `missing` or `damaged`, or `unknown` when a place that may have it does not
    /// answer.
    pub state: String,
    pub detail: String,
    /// What uses it: `#12 build/dist: bin/app`, `release 1.0.0: app.tar.gz`.
    pub used_by: Vec<String>,
}

/// `POST`: collect the artifacts now: expire what is due, delete the files nothing
/// references (a [`Collection`]).
pub const COLLECT: &str = "/api/v1/artifacts/collect";

/// `GET`: why a job did not pass, as RUNIX reads it from what it knows of the job (no
/// assistant needed). Answer [`Diagnosis`]; 409 for a job that did not end badly.
pub fn job_diagnosis(id: u64, job: usize) -> String {
    format!("{PIPELINES}/{id}/jobs/{job}/diagnosis")
}

/// Why a job did not pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnosis {
    /// In a sentence: `failed at step 2, exit code 127`.
    pub summary: String,
    /// The step it stopped at, from 1 (0: before its first step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
    /// That step, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    /// What it most likely means, and what to change.
    #[serde(default)]
    pub hints: Vec<String>,
    /// The lines of its log that show it, numbered as in the whole log (from 1).
    #[serde(default)]
    pub lines: Vec<NumberedLine>,
}

/// A line of a log, with its number in the whole log (from 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberedLine {
    pub number: usize,
    pub text: String,
}

/// Why a job failed, as the assistant of the server explains it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explanation {
    pub explanation: String,
    /// The model that answered.
    pub model: String,
    /// The lines of the log it was sent.
    pub lines: usize,
}

/// A pipeline, a pull request or a release, as the assistant of the server sums it up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub summary: String,
    /// The model that answered.
    pub model: String,
    /// The facts it was sent, whole.
    pub sent: String,
}

/// `POST` a [`Wish`]: a workflow the assistant of the server writes. Answer [`Written`].
pub const WRITE: &str = "/api/v1/assistant/workflow";

/// What a workflow should do, in a few words.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wish {
    pub wish: String,
    /// The workflow to change; a new one otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
}

/// A workflow the assistant wrote: RUNIX reads it, and started nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    pub workflow: String,
    /// The model that wrote it.
    pub model: String,
    /// How many it wrote before one without a problem.
    pub tries: usize,
}

/// What a collection of the artifacts did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    /// The artifacts that expired: `#PIPELINE JOB/NAME`.
    pub expired: Vec<String>,
    pub deleted_files: usize,
    pub freed_bytes: u64,
    /// The actions of the audit trail older than its retention, removed.
    #[serde(default)]
    pub audit_removed: u64,
    /// The pipelines older than their retention, removed.
    #[serde(default)]
    pub pipelines_removed: u64,
    /// The jobs whose log was older than the retention of the logs, removed.
    #[serde(default)]
    pub logs_removed: u64,
}

/// `GET`: the audit trail, the newest first; `?limit=N&since=S&until=U&actor=A&action=X`
/// (times in seconds since 1970) narrows it, and `&format=csv` or `jsonl` exports it,
/// the oldest first.
pub const AUDIT: &str = "/api/v1/audit";
/// The named tokens: listed, made, revoked (`/{name}`).
pub const TOKENS: &str = "/api/v1/tokens";
/// Who a token is: its name, role and permissions.
pub const WHOAMI: &str = "/api/v1/whoami";
/// `GET`: the events the server noticed (the last 200), the newest first, whether or
/// not channels are told of them; `?event=failed` keeps those of one kind.
pub const NOTIFICATIONS: &str = "/api/v1/notifications";

/// An event the server noticed: what is told to the channels of `--notify`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeView {
    /// When, in milliseconds since 1970.
    pub at: u64,
    /// `failed`, `passed`, `cancelled`, `approval`, `deployment`, `security`, `stuck`,
    /// `slow`, `runner` or `quota`.
    pub event: String,
    pub title: String,
    pub text: String,
    /// Where to look on the server: `/pipelines/12`, `/environments`, `/agents/box`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}
/// The organisations: the owners of the projects of the pipelines.
pub const ORGANISATIONS: &str = "/api/v1/organisations";

/// The security policies of the server: read by any token, changed by a role with the
/// `policies` permission.
pub const POLICIES: &str = "/api/v1/policies";

/// The security policies of a server, as they are now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policies {
    /// A release is published only with an SBOM among its files.
    pub require_sbom: bool,
    /// Nor with a known vulnerability at or above this level (`low`, `medium`, `high`,
    /// `critical`); none: not checked.
    pub block_vulnerabilities: Option<String>,
    /// Nor with a finding this serious, or more, in the analysis of its code (`sarif:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_findings: Option<String>,
    /// Nor with a credential of a known service in its files.
    pub block_leaks: bool,
    /// An artifact is served, and a release published, only signed by the server.
    pub require_signed_artifacts: bool,
    /// The jobs of a pull request from a fork run only in a container.
    pub isolate_forks: bool,
    /// The pipeline of a pull request from a fork waits for an approval.
    #[serde(default)]
    pub approve_forks: bool,
    /// The badges of the branches are served to everybody.
    pub public_badges: bool,
    /// A release is published only when each package of its SBOM has a licence among
    /// these (SPDX ids; an `OR` needs one of its sides): empty, any licence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_licenses: Vec<String>,
    /// Nor with a package under one of these licences.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_licenses: Vec<String>,
    /// Nor unless its pipeline reported at least this many passing tests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_tests: Option<u64>,
    /// Nor unless its pipeline covered this share of its lines, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_coverage: Option<u8>,
    /// A runner is given jobs only when it has these capabilities (`docker`, `git`…).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runner_capabilities: Vec<String>,
    /// Nor unless its agent is at least this version (`0.2.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_agent_version: Option<String>,
    /// The jobs whose ids match one of these patterns (`test*`) get no network, whatever
    /// their workflow says.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline_jobs: Vec<String>,
    /// The vulnerabilities accepted until a day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exceptions: Vec<Exception>,
}

/// A known vulnerability accepted until a day, included (UTC): the policy on them lets it
/// through until then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exception {
    /// `GHSA-…`, `CVE-…`, `RUSTSEC-…`; for a malicious package, its `MAL-…`.
    pub id: String,
    /// `2027-01-31`.
    pub until: String,
    pub reason: String,
}

/// A change of the security policies: only those it names change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetPolicies {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_sbom: Option<bool>,
    /// A level, or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_vulnerabilities: Option<String>,
    /// A level, or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_findings: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_leaks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_signed_artifacts: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolate_forks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approve_forks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_badges: Option<bool>,
    /// The licences allowed; an empty list: any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_licenses: Option<Vec<String>>,
    /// The licences refused; an empty list: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_licenses: Option<Vec<String>>,
    /// The passing tests a release needs; 0: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_tests: Option<u64>,
    /// The coverage a release needs, in percent; 0: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_coverage: Option<u8>,
    /// The capabilities a runner needs to be given jobs; an empty list: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_capabilities: Option<Vec<String>>,
    /// The oldest version of the agent given jobs, or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_agent_version: Option<String>,
    /// The patterns of the jobs kept off the network; an empty list: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_jobs: Option<Vec<String>>,
    /// The vulnerabilities accepted: all of them, those that stay included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exceptions: Option<Vec<Exception>>,
}

/// The quota of an organisation, set while the server runs (`PUT
/// /api/v1/organisations/{name}/quota`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetQuota {
    /// The most of its jobs that run at once; none for no quota of its own.
    pub jobs: Option<usize>,
}

/// The quota an organisation has once set: its own, or that of every organisation (`*`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaView {
    pub organisation: String,
    pub jobs: Option<usize>,
}

/// An organisation, as the server sees it: the owner of the projects of its pipelines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganisationView {
    pub name: String,
    /// Its projects, made or with pipelines, by name.
    pub projects: Vec<String>,
    pub pipelines: usize,
    /// Its real jobs running now: a simulated one takes no place in its quota.
    pub running: usize,
    /// Its jobs ready but waiting for its quota.
    pub held: usize,
    /// The most of its jobs that run at once, if it has a quota.
    #[serde(default)]
    pub quota: Option<usize>,
    /// The machines reserved to it, or to projects of it.
    #[serde(default)]
    pub agents: Vec<String>,
}

/// The API described as an OpenAPI 3.1 document (JSON); anyone may read it.
pub const OPENAPI: &str = "/api/v1/openapi.json";

/// The events of a server as they happen, over a WebSocket (`ws://`, `wss://`): each a
/// text message, an [`Event`] as JSON. `?pipeline=ID` narrows them to one pipeline;
/// `?logs=true` adds the lines of the logs of the jobs.
pub const EVENTS: &str = "/api/v1/events";

/// What changed on a server, as [`EVENTS`] sends it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A pipeline made, or one whose outcome changed.
    Pipeline {
        pipeline: u64,
        name: String,
        repository: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Once every job is done.
        outcome: Option<Outcome>,
        paused: bool,
        /// Its progress: how many of its jobs are done, of how many.
        #[serde(default)]
        done: usize,
        #[serde(default)]
        jobs: usize,
    },
    /// A job whose state changed (queued, running, done), its agent, or why it waits.
    Job {
        pipeline: u64,
        job: String,
        #[serde(flatten)]
        state: JobState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        attempts: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waiting: Option<String>,
    },
    /// A line of the log of a job (with `?logs=true`), its secrets masked.
    Line {
        pipeline: u64,
        job: String,
        /// Its number in the log of the job, from 1.
        number: usize,
        stream: Stream,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
    },
    /// An agent registered, or whose presence, pause or load changed.
    Runner {
        agent: String,
        name: String,
        online: bool,
        paused: bool,
        running: usize,
        capacity: usize,
        /// What its machine used at its last heartbeat (memory, load, disk).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<MachineLoad>,
    },
    /// An event the server noticed, as the channels of `--notify` are told of it (a
    /// pipeline failed or passed, an approval waits, a deployment, a runner gone…).
    Notification {
        #[serde(flatten)]
        notice: NoticeView,
    },
}

/// The projects: listed, made, removed (`/{owner}/{name}`).
pub const PROJECTS: &str = "/api/v1/projects";
/// The teams: listed, made or changed and removed (`/{name}`).
pub const TEAMS: &str = "/api/v1/teams";
/// The invitations: listed, made, revoked (`/{id}`).
pub const INVITATIONS: &str = "/api/v1/invitations";
/// An invitation taken: its code for a named token, without any token.
pub const ACCEPT: &str = "/api/v1/invitations/accept";

/// An action on the server, in the audit trail, and what narrows the trail (the crate
/// `runix-audit`).
pub use runix_audit::{AuditEntry, AuditFilter};

/// The schedules of `trigger: cron:` the server keeps, by repository and branch.
pub const SCHEDULES: &str = "/api/v1/schedules";

/// The schedules of a branch, as [`SCHEDULES`] lists them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleView {
    pub repository: String,
    pub branch: String,
    /// Its cron expressions, as the workflow says them.
    pub cron: Vec<String>,
    /// The pipelines whose end starts one (`trigger: pipeline:`), as the workflow says them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<runix_workflow::model::After>,
    /// The commit whose workflow they come from (the last push received).
    pub commit: String,
    /// The next minute one of them comes due (`2026-12-09T03:00:00Z`).
    #[serde(default)]
    pub next: Option<String>,
    /// The last minute one came due.
    #[serde(default)]
    pub last: Option<String>,
    /// The pipeline it started then.
    #[serde(default)]
    pub pipeline: Option<u64>,
    /// Or why it started none.
    #[serde(default)]
    pub skipped: Option<String>,
}

/// The nodes of a cluster on one database (any node answers).
pub const NODES: &str = "/api/v1/nodes";

/// A node of a cluster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeView {
    pub name: String,
    /// Where it answers.
    pub address: String,
    /// `leader` (it serves) or `standby` (it waits to take over).
    pub role: String,
    /// Seconds since it last said it was there.
    pub seen: u64,
    /// Seconds since it started.
    pub up: u64,
    /// Heard from in the last 5 seconds.
    pub online: bool,
}

/// The health of the server: every service checked.
pub const HEALTH: &str = "/api/v1/health";
/// What needs attention now ([`AlertView`]); with `?all=true`, what did before too, the
/// latest first.
pub const ALERTS: &str = "/api/v1/alerts";
/// The metrics, in the Prometheus text format.
pub const METRICS: &str = "/metrics";

/// A service, checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub service: String,
    pub ok: bool,
    pub detail: String,
}

/// The health of the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    /// `ok` when every check passed, `degraded` otherwise.
    pub status: String,
    pub checks: Vec<Check>,
}

/// Something that needs attention.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alert {
    pub name: String,
    /// `critical`, `warning` or `info`.
    pub severity: String,
    pub summary: String,
}

/// An alert, and what is known of it: the server looks all along at what is wrong, and
/// raises it once it lasts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertView {
    #[serde(flatten)]
    pub alert: Alert,
    /// Its number; none for what was only just seen, and is not raised yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// When it was first seen, in milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// When it was over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// Who is on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged: Option<Acknowledged>,
}

/// Someone said they are on an alert.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acknowledged {
    pub by: String,
    /// In milliseconds since 1970.
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `POST`: someone is on the alert (a `runix_deploy::IncidentNote`, or nothing).
pub fn acknowledge_alert(id: u64) -> String {
    format!("{ALERTS}/{id}/acknowledge")
}

/// What a fault does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FaultKind {
    /// An agent is no longer heard: its requests are lost, it gets no job, and it is
    /// counted lost after the usual delay (its jobs go back to the queue, or fail).
    MachineOffline,
    /// An agent is heard but gets no new job.
    MachineUnhealthy,
    /// Every answer of the server comes `ms` milliseconds late.
    NetworkLatency,
    /// The jobs of that name run out of time.
    JobTimeout,
    /// The jobs of that name fail, with exit code `code`.
    JobFail,
    /// The artifact store refuses every file.
    DiskFull,
    /// An agent is taken out: its jobs are taken from it, and it gets none.
    MachineQuarantine,
    /// `percent` of the requests are cut: half of them before the server hears of them,
    /// half once it did what they ask, their answer lost.
    NetworkLoss,
    /// The jobs of that name are killed, as the kernel does of what takes all the memory.
    JobOutOfMemory,
    /// The jobs of that name run what they may not.
    JobPermissionDenied,
    /// The jobs of that name find their disk full.
    JobDiskFull,
    /// The jobs of that name download nothing: their proxy is nobody.
    JobOffline,
    /// The artifacts are neither taken nor given.
    StorageUnavailable,
    /// The folders jobs keep are neither taken nor given.
    CacheUnavailable,
    /// The package registry answers nothing.
    RegistryUnavailable,
    /// The database is not reached.
    DatabaseUnavailable,
    /// `percent` of the answers are an error of the server.
    ApiFailure,
    /// No job is given to any machine.
    SchedulerStopped,
}

impl FaultKind {
    /// Whether it is about one machine, that it names.
    pub fn of_a_machine(self) -> bool {
        use FaultKind::*;
        matches!(self, MachineOffline | MachineUnhealthy | MachineQuarantine)
    }

    /// Whether it is about the jobs of a name.
    pub fn of_a_job(self) -> bool {
        use FaultKind::*;
        matches!(
            self,
            JobTimeout | JobFail | JobOutOfMemory | JobPermissionDenied | JobDiskFull | JobOffline
        )
    }
}

/// What the step that a fault puts first in a job begins with: a simulated machine, which
/// runs nothing, knows it by that.
pub const FAULT_STEP: &str = "echo 'RUNIX LAB: fault injected: ";

/// A fault to inject.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FaultRequest {
    pub kind: FaultKind,
    /// The agent (by name) of a machine fault, or the job (by name or id) of a job fault.
    #[serde(default)]
    pub target: Option<String>,
    /// The latency, in milliseconds.
    #[serde(default)]
    pub ms: Option<u64>,
    /// The exit code of a failing job.
    #[serde(default)]
    pub code: Option<i32>,
    /// The share of the requests it touches, from 1 to 100.
    #[serde(default)]
    pub percent: Option<u8>,
    /// How long it lasts (`30s`, `5m`); until cleared when absent.
    #[serde(default)]
    pub duration: Option<String>,
}

/// A fault in force.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    pub id: u64,
    pub kind: FaultKind,
    pub target: Option<String>,
    pub ms: Option<u64>,
    pub code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// Since when, and until when (seconds since 1970).
    pub since: u64,
    pub until: Option<u64>,
}

/// A tool of the machine that ran a job (or its system), and its version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub version: String,
}

/// `POST`: replays a pipeline: the same commit, the same plan (declared inputs,
/// matrix, conditions as they were), a new run. Answer [`Submitted`].
pub fn replay(id: u64) -> String {
    format!("{PIPELINES}/{id}/replay")
}

/// `GET`: how a replay compares with the pipeline it replays, a [`Comparison`].
pub fn compare(id: u64) -> String {
    format!("{PIPELINES}/{id}/compare")
}

/// `GET`: the lines the jobs of a pipeline ran, together, file by file.
pub fn coverage(id: u64) -> String {
    format!("{PIPELINES}/{id}/coverage")
}

/// Whether a job of a replay did the same as in the original.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The same result and the same artifacts, byte for byte.
    Identical,
    /// Not the same: see the differences.
    Different,
    /// The same result, but neither kept a file: that says nothing of what they built.
    NothingToCompare,
    /// Their files are not of the same build: another architecture, or a job answered from
    /// the cache instead of run.
    NotComparable,
    /// Not done yet, in one of the two.
    Pending,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobComparison {
    pub id: String,
    pub verdict: Verdict,
    /// What differs: the result, the artifacts (by SHA-256), the tools and system.
    pub differences: Vec<String>,
    /// Why its files differ, and the usual cure, when they show it: the folder they were
    /// built in, a date.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causes: Vec<String>,
    /// The machine of the original, then that of the replay, when both are known. The same
    /// machine giving the same bytes twice says less than another one doing so.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<String>,
}

impl JobComparison {
    /// `on builder, the same machine`; `on a, then on b`; nothing when it is not known.
    pub fn on(&self) -> Option<String> {
        match self.machines.as_slice() {
            [a, b] if a == b => Some(format!("on {a}, the same machine")),
            [a, b] => Some(format!("on {a}, then on {b}")),
            _ => None,
        }
    }
}

/// What a replay is asked: nothing, for the whole pipeline wherever it goes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replaying {
    /// This job alone, by its id or its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// On this agent, by its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<String>,
    /// Each job on another agent than the first time, when one can run it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub elsewhere: bool,
}

/// What a replay in part, or on machines chosen for it, is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rebuild {
    /// The job it runs again, by its index in the original; all of them otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<usize>,
    /// The only agent its jobs go to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<String>,
    /// The agent each of its jobs goes to last: the one of the first time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub away_from: Vec<Option<String>>,
    /// Queued by the server, for a `reproducible:` job that passed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automatic: bool,
}

/// The second build of a `reproducible:` job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rebuilt {
    pub pipeline: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comparison {
    pub pipeline: u64,
    pub original: u64,
    /// Whether the files it kept are the same: false as soon as one job differs, true
    /// when at least one was compared and none differs. Null while a job is pending, and
    /// when nothing could be compared.
    pub reproducible: Option<bool>,
    pub jobs: Vec<JobComparison>,
}

impl Comparison {
    /// Every job is done in both.
    pub fn done(&self) -> bool {
        self.jobs.iter().all(|j| j.verdict != Verdict::Pending)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PipelineView {
    pub id: u64,
    pub name: String,
    pub source: Source,
    /// The branch it runs for, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The Git tag it runs for, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Once every job is done.
    pub outcome: Option<Outcome>,
    pub jobs: Vec<JobView>,
    /// The pipeline it replays.
    #[serde(default)]
    pub replay_of: Option<u64>,
    /// How a replay was asked for, when it is not of the whole pipeline wherever it goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild: Option<Rebuild>,
    /// The pull request it tests.
    #[serde(default)]
    pub pull_request: Option<u64>,
    /// That pull request comes from a fork: no secret is given to its jobs.
    #[serde(default)]
    pub fork: bool,
    /// Its jobs are handed out before those of pipelines of a lower priority.
    #[serde(default)]
    pub priority: runix_workflow::Priority,
    /// Paused: none of its jobs is handed out until it is resumed.
    #[serde(default)]
    pub paused: bool,
    /// It waits for an approval (a pull request from a fork, under
    /// `--approve-forks`): paused until someone with `approve` approves it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// How long it still has to go, in milliseconds, if its jobs take what they usually
    /// do and find a machine at once; none when there is too little to tell from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_ms: Option<u64>,
    /// Its parameters, and their values.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    /// The pipeline whose end started it (`trigger: pipeline:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
}

impl PipelineView {
    /// What it runs for, in words: `main`, `tag v1.2.0`, `pull request 4 (feature)`.
    pub fn runs_for(&self) -> Option<String> {
        runs_for(
            self.pull_request,
            self.tag.as_deref(),
            self.branch.as_deref(),
        )
    }
}

/// What a pipeline runs for, in words.
pub fn runs_for(
    pull_request: Option<u64>,
    tag: Option<&str>,
    branch: Option<&str>,
) -> Option<String> {
    match (pull_request, tag, branch) {
        (Some(number), _, Some(branch)) => Some(format!("pull request {number} ({branch})")),
        (Some(number), _, None) => Some(format!("pull request {number}")),
        (None, Some(tag), _) => Some(format!("tag {tag}")),
        (None, None, branch) => branch.map(str::to_owned),
    }
}

/// `GET`: what would make the pipelines faster ([`crate::advice::Advice`]), what saves the
/// most first; `?project=`, `branch=`.
pub const ADVICE: &str = "/api/v1/advice";

/// `GET`: the artifacts of every pipeline the token reaches, newest first, answer
/// `Vec<ArtifactEntry>`; `?project=`, `branch=`, `name=` (of the pipeline), `artifact=`,
/// `page=`, `per_page=`.
pub const ARTIFACTS: &str = "/api/v1/artifacts";

/// `GET`: the newest version of an artifact, kept by a job that passed, of the
/// pipelines the token reaches (`?project=`, `branch=`, `job=` its id), answer
/// [`ArtifactEntry`]; with `/{*path}`, a file of it, streamed as any file of an artifact.
pub const LATEST_ARTIFACT: &str = "/api/v1/artifacts/latest/{name}";
pub const LATEST_ARTIFACT_FILE: &str = "/api/v1/artifacts/latest/{name}/{*path}";

/// The newest version of the artifact `name` (see [`LATEST_ARTIFACT`]).
pub fn latest_artifact(name: &str) -> String {
    format!("{ARTIFACTS}/latest/{}", encode(name))
}

/// A file of the newest version of the artifact `name`.
pub fn latest_artifact_file(name: &str, path: &str) -> String {
    let path: Vec<String> = path.split('/').map(encode).collect();
    format!("{}/{}", latest_artifact(name), path.join("/"))
}

/// An artifact a job kept, with where it comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactEntry {
    pub pipeline: u64,
    /// The name of the pipeline.
    pub pipeline_name: String,
    /// Where the job is in its pipeline.
    pub job: usize,
    /// The id of the job.
    pub job_id: String,
    pub repository: String,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub artifact: StoredArtifact,
}

/// `GET`: the history of a job of a pipeline, newest first, answer `Vec<JobRun>`.
pub fn job_history(id: u64, job: usize) -> String {
    format!("{PIPELINES}/{id}/jobs/{job}/history")
}

/// One run of a job, in its history: the job of the same id in a pipeline of the same
/// name of the same repository.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobRun {
    pub pipeline: u64,
    /// Where the job is in that pipeline.
    pub job: usize,
    /// The branch that pipeline ran for, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub state: JobState,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
}

/// What the jobs running on a machine hold of it: what their `resources` ask for, or the
/// most its owner gives a job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserved {
    pub cpus: u64,
    /// Bytes.
    pub memory: u64,
    /// Bytes.
    pub disk: u64,
    pub gpus: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentView {
    pub id: String,
    pub name: String,
    /// `real`, or `simulated` for a machine of RUNIX LAB that is not there.
    #[serde(default)]
    pub execution: String,
    pub platform: String,
    pub architecture: String,
    pub pools: Vec<String>,
    pub capacity: usize,
    pub running: usize,
    /// What its machine has, as it registered: its CPUs, its memory in bytes (0 when it
    /// did not say), its GPUs.
    #[serde(default)]
    pub cpus: usize,
    #[serde(default)]
    pub memory: u64,
    #[serde(default)]
    pub gpus: u32,
    /// What the jobs it runs hold of that: a job that asks for more than the rest waits.
    #[serde(default)]
    pub reserved: Reserved,
    pub online: bool,
    /// Seconds since its last request.
    pub last_seen: u64,
    /// How many seconds its clock is ahead of that of the server, or behind it when
    /// negative: only when it is wrong by more than 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<i64>,
    /// What its machine can run, or why not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<runix_runner_agent::Capability>,
    /// The organisations it is reserved to; none when it is shared.
    #[serde(default)]
    pub organisations: Vec<String>,
    /// The projects it is reserved to (`acme/api`); with no organisation either, shared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// It takes no new job (`runix agent pause`); it finishes those it runs.
    #[serde(default)]
    pub paused: bool,
    /// It is in quarantine (`runix agent quarantine`): its jobs were taken from it, and it
    /// gets no other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine: Option<Quarantine>,
    /// Why it is not compliant with the policies of the server, when it is not: it is
    /// given no job until it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noncompliant: Option<String>,
    /// What its machine used at its last heartbeat; none before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineLoad>,
    /// The periods it was online, [from, to) in milliseconds since 1970, of the last 400
    /// days: the one going on ends now.
    #[serde(default)]
    pub presence: Vec<(u64, u64)>,
    /// When it last renewed its secret (seconds since 1970); none if it never did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewed_at: Option<u64>,
    /// The SHA-256 (hex) of the certificate it registered with over mutual TLS, to which
    /// it is bound; none without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<String>,
    /// The tags its owner gave it (`runix agent run --tags gpu`, or `runix agent set`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The runner group it is in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// That group is paused: it takes no new job either.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub group_paused: bool,
}

/// What the server changed of an agent, kept apart from what its machine registered:
/// what is none is as the machine says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organisations: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<String>>,
    /// The runner group it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The most jobs it is given at once: never above what its machine offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<usize>,
    /// It is in quarantine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine: Option<Quarantine>,
}

/// A machine set aside at once: its jobs were taken from it, and it gets no other until
/// it is resumed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quarantine {
    /// Why, as told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Who put it there.
    pub by: String,
    /// Since when (milliseconds since 1970).
    pub since: u64,
}

impl Quarantine {
    /// `in quarantine: it looks compromised`.
    pub fn said(&self) -> String {
        match &self.reason {
            Some(why) => format!("in quarantine: {why}"),
            None => "in quarantine".into(),
        }
    }
}

/// `POST` of `/api/v1/agents/{agent}/quarantine`; the body may be left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetQuarantine {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `PUT` of an agent (`/api/v1/agents/{agent}`): only the fields it names change; `null`
/// gives back what the machine registered (and takes it out of its group).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAgent {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "named"
    )]
    pub tags: Option<Option<Vec<String>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "named"
    )]
    pub organisations: Option<Option<Vec<String>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "named"
    )]
    pub projects: Option<Option<Vec<String>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "named"
    )]
    pub group: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "named"
    )]
    pub capacity: Option<Option<usize>>,
}

/// A field that is there, `null` or not: absent, it is none.
fn named<'de, D, T>(field: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(field).map(Some)
}

/// The runner groups: machines reserved, paused and asked for (as a pool) together. Not
/// under `/api/v1/agents/`, where the agents themselves are.
pub const RUNNER_GROUPS: &str = "/api/v1/runner-groups";

/// `PUT` of a runner group (`/api/v1/runner-groups/{name}`): to whom its machines are
/// reserved; nobody named, it reserves nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetRunnerGroup {
    #[serde(default)]
    pub organisations: Vec<String>,
    #[serde(default)]
    pub projects: Vec<String>,
}

/// A runner group, as the API shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerGroup {
    pub name: String,
    pub organisations: Vec<String>,
    pub projects: Vec<String>,
    /// Its machines take no new job; they finish those they run.
    pub paused: bool,
    /// Its machines, by name: those the token may see. What follows counts these.
    pub agents: Vec<String>,
    pub online: usize,
    pub running: usize,
    pub capacity: usize,
}

/// `GET`: an agent, the jobs it ran (the newest first) and what they add up to, an
/// [`AgentDetail`]. The agent is named by its id (`agent-3`) or its name.
pub fn agent(agent: &str) -> String {
    format!("{AGENTS}/{agent}")
}

/// An agent, with its history: the jobs it ran, and what they add up to.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentDetail {
    #[serde(flatten)]
    pub agent: AgentView,
    /// What the jobs it ran add up to.
    pub totals: AgentTotals,
    /// The jobs it ran, the newest first: those whose last attempt it ran, of the
    /// pipelines the caller sees; the latest [`AGENT_HISTORY`] of them.
    pub jobs: Vec<AgentJob>,
}

/// How many of the jobs an agent ran an [`AgentDetail`] lists.
pub const AGENT_HISTORY: usize = 100;

/// What the jobs an agent ran add up to: all of them, not only those listed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTotals {
    /// The jobs it ran, or runs.
    pub jobs: usize,
    pub passed: usize,
    /// Failed, or ran out of time.
    pub failed: usize,
    /// Cancelled, or ended otherwise (skipped, unavailable).
    pub other: usize,
    /// Those it runs now.
    pub running: usize,
    /// The time its jobs ran, added up, in milliseconds (those it runs, until now).
    pub busy: u64,
}

/// A job an agent ran.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentJob {
    pub pipeline: u64,
    /// The name of the pipeline.
    pub pipeline_name: String,
    pub repository: String,
    /// Where the job is in its pipeline.
    pub job: usize,
    /// The id of the job.
    pub job_id: String,
    pub state: JobState,
    pub attempts: u32,
    /// Milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
}
