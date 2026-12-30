//! The RUNIX server. People and tools submit pipelines; the agents of the machines
//! register, ask for work, and get the jobs their machine can run: the scheduler picks
//! the least loaded compatible machine, so a job for a Mac only ever goes to a Mac, and
//! a job that no machine can run says why instead of waiting silently.
//!
//! An agent that stops answering is counted as lost: its jobs go back to the queue when
//! their `retry:` allows it (`on: [runner_lost]`), and fail with the reason otherwise.
//!
//! The state lives in memory, and, with a database (`runix-db`, PostgreSQL), every
//! change is written through to it: a server that restarts reloads its agents (who keep
//! their credentials), its pipelines, the state of their jobs and their logs. A write
//! that fails is retried at the next request.
//!
//! Every request is handled under one lock, database writes included: simple and safe
//! for now; finer-grained state comes with the scale.

mod access;
mod advice;
mod ahead;
mod alerts;
mod arriving;
mod artifacts;
mod assistant;
pub mod backups;
mod badge;
mod chains;
mod changes;
mod cluster;
mod compliance;
mod control;
mod cron;
mod debug;
mod deliverables;
mod dependencies;
mod deploys;
mod devices;
mod diagnose;
mod events;
mod external;
mod folded;
mod forge;
mod generic;
mod groups;
mod guard;
mod helm;
mod hooks;
mod idempotency;
mod includes;
mod install;
mod invitations;
mod joblog;
mod keeping;
mod keys;
mod lab;
mod levels;
mod maven;
mod measured;
mod missed;
mod notify;
mod npm;
mod nuget;
mod observe;
mod oci;
mod oidc;
mod proposals;
pub use oidc::Oidc;
mod github;
pub use github::GitHubLogin;
mod folders;
mod once;
mod openapi;
mod organisations;
mod packing;
mod pages;
mod policies;
pub use policies::parse_version;
mod projects;
mod provenance;
mod proxies;
mod pypi;
mod ranges;
mod rebuild;
mod received;
mod recheck;
mod registry;
mod releases;
mod replay;
mod retention;
mod room;
mod rubygems;
mod runners;
mod teams;
pub use assistant::{About as AssistantAbout, Assistant, LINES as ASSISTANT_LINES};
mod secrets;
mod simulate;
mod sources;
mod startpage;
mod starts;
mod structured;
mod system;
mod telemetry;
mod tests;
pub mod tls;
mod turns;
mod ui;
mod upkeep;
mod waits;
mod writepage;

pub use cluster::{Node, node};
pub use forge::Forge;
pub use guard::{Addresses, Limits};
pub use proxies::Proxies;
pub use retention::Retention;
pub use room::MAKE_ROOM_AFTER;
pub use system::{SYSTEM_LOG, SystemLog};

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use runix_db::{AgentRow, Db, GroupRow, JobRow, PipelineRow};
use runix_executor::rule::Fate;
use runix_executor::{Outcome, Status, Stream};
use runix_runner::protocol::{
    self, AgentView, Assignment, Finish, Heartbeat, JobState, JobView, Line, PipelineView,
    Register, Registered, Source, Submit, Submitted, Task,
};
use runix_runner_agent::Profile;
use runix_scheduler::{Need, Placement, Slot};
use runix_workflow::{Context, Execution, Plan, RetryReason};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

/// So many of them: `1 line`, `2 lines`.
pub(crate) fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// How the server works.
#[derive(Clone, Debug)]
pub struct Config {
    /// The tokens that let an agent register, and a person or a tool use the API.
    pub tokens: Vec<String>,
    /// An agent is lost after this long without a request.
    pub offline_after: Duration,
    /// The secret shared with the Git forge that signs its webhooks (HMAC-SHA256).
    /// Without it, webhooks are refused.
    pub webhook_secret: Option<String>,
    /// Where the server keeps its files: the artifacts, in `artifacts/`.
    pub data: std::path::PathBuf,
    /// RUNIX LAB: faults may be injected (`runix lab fault …`). Never on a real server.
    pub lab: bool,
    /// How much one client address may ask.
    pub limits: Limits,
    /// How long, and how much, the artifacts are kept.
    pub retention: Retention,
    /// An OpenTelemetry collector (`http://host:4318`) the traces of the pipelines go to,
    /// over OTLP/HTTP; none when absent.
    pub otlp: Option<String>,
    /// What a release needs before it is published.
    pub policy: Policy,
    /// The Git forge the statuses of the pipelines are reported to.
    pub forge: Forge,
    /// Where the notifications go, and when a job is stuck (`--notify`).
    pub notify: runix_notifications::Settings,
    /// Signing in to the web interface with an identity provider (OpenID Connect).
    pub oidc: Option<Oidc>,
    /// Signing in to the web interface with GitHub (OAuth2).
    pub github: Option<GitHubLogin>,
    /// A bucket of an S3-compatible object store where the artifacts and the packages are
    /// also kept, and its replicas: the `data` folder is then their cache, refilled from
    /// one of them.
    pub bucket: Option<runix_artifacts::Copies>,
}

/// The security policies of the releases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    /// A release is published only with an SBOM among its files.
    pub require_sbom: bool,
    /// Nor with a known vulnerability at or above this level (checked against OSV,
    /// from its SBOM, when it is published).
    pub block_vulnerabilities: Option<runix_security::vulns::Severity>,
    /// Nor with a finding at or above this level in the analysis of its code (`sarif:`),
    /// nor without one.
    pub block_findings: Option<runix_tests::sarif::Severity>,
    /// The OSV API.
    pub osv: String,
    /// The proxies in front of the server, believed on the address of who asks.
    pub proxies: Proxies,
    /// How often the releases in service are checked again, under that policy.
    pub recheck_every: Duration,
    /// Nor with a credential of a known service in its files.
    pub block_leaks: bool,
    /// Nor with a package of its SBOM whose licence this refuses (`allow`: only those;
    /// `deny`: none of those).
    pub licenses: runix_security::licenses::Policy,
    /// Nor unless its pipeline reported at least this many passing tests (`tests:`).
    pub min_tests: Option<u64>,
    /// Nor unless the lines its pipeline covered (`coverage:`, all its jobs together)
    /// reach this share, in percent.
    pub min_coverage: Option<u8>,
    /// A real runner is given jobs only when it has these capabilities.
    pub runner_capabilities: Vec<String>,
    /// Nor unless its agent is at least this version.
    pub min_agent_version: Option<String>,
    /// The jobs whose ids match one of these patterns (`*` for any characters) get no
    /// network, whatever their workflow says.
    pub offline_jobs: Vec<String>,
    /// An artifact is served, and a release holding it published, only when the
    /// signature the server made of it when it received it still holds.
    pub require_signed_artifacts: bool,
    /// The jobs of a pull request from a fork run only in a container.
    pub isolate_forks: bool,
    /// The pipeline of a pull request from a fork waits, none of its jobs run, until
    /// someone with the `approve` permission approves it.
    pub approve_forks: bool,
    /// The network of the jobs of a pull request from a fork, whatever their workflow
    /// says (`--fork-network`): none, or only the hosts of `fork_hosts`.
    pub fork_network: Option<runix_workflow::model::Network>,
    /// With `fork_network` restricted: the only hosts the jobs of a fork may reach,
    /// instead of those their workflow names (`--fork-hosts`).
    pub fork_hosts: Vec<String>,
    /// The badges of the branches (`/badge.svg`) are served to everybody, without a
    /// token: for a public repository.
    pub public_badges: bool,
    /// The assistant that explains failed jobs and sums up, and what it may be sent: none, unless
    /// the server is told.
    pub assistant: Option<Assistant>,
    /// The other RUNIX the `federate` steps of the jobs may run pipelines on, and for
    /// which repositories (`--peers`).
    pub peers: Vec<runix_executor::federation::Peer>,
    /// What opens the private repositories, by the prefix of their address
    /// (`--git-credentials`): for the server, and the clones of their jobs.
    pub git_credentials: Vec<runix_runner::credentials::GitCredential>,
    /// The most jobs of an organisation (the owner of the projects of their pipelines)
    /// that run at once (`--quota acme=4`, `--quota '*=8'` for every other one).
    pub quotas: Vec<Quota>,
    /// The hashes the files of the artifacts get beside their SHA-256
    /// (`--artifact-hashes sha512,blake3`): computed by the server from the bytes it
    /// holds, given with each file, its downloads and the archives.
    pub artifact_hashes: Vec<runix_artifacts::Hash>,
    /// How often each agent renews its secret (`--renew-agent-credentials`), between
    /// two jobs; none: it keeps the one of its registration.
    pub renew_agent_credentials: Option<Duration>,
    /// How long a job waits for the CPUs, the memory, the disk or the GPUs it asks for
    /// before a machine is left to empty itself for it ([`MAKE_ROOM_AFTER`]).
    pub make_room_after: Duration,
    /// The backups the server makes of itself (`--backup-dir`), with a database.
    pub backups: Option<backups::Backups>,
}

/// How often the agents renew their secret, unless the server is told otherwise.
pub const RENEW_AGENT_CREDENTIALS: Duration = Duration::from_secs(24 * 3600);

/// The most jobs of an organisation that run at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quota {
    /// Its name, or `*` for every organisation without a quota of its own.
    pub organisation: String,
    pub jobs: usize,
}

impl Quota {
    /// `acme=4`, `*=8`.
    pub fn parse(text: &str) -> Result<Quota, String> {
        let (organisation, jobs) = text
            .split_once('=')
            .ok_or_else(|| format!("`{text}`: ORGANISATION=JOBS, as acme=4 (or *=8)"))?;
        let organisation = organisation.trim().to_ascii_lowercase();
        let jobs: usize = jobs
            .trim()
            .parse()
            .map_err(|_| format!("`{text}`: the jobs at once are a number"))?;
        if jobs == 0 {
            return Err(format!("`{text}`: at least one job at once"));
        }
        let valid = organisation == "*"
            || (!organisation.is_empty()
                && organisation
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')));
        if !valid {
            return Err(format!(
                "`{text}`: an organisation is the owner of projects, as acme"
            ));
        }
        Ok(Quota { organisation, jobs })
    }
}

/// The quota of `organisation`: its own, or that of every organisation.
fn quota_of<'a>(quotas: &'a [Quota], organisation: &str) -> Option<&'a Quota> {
    quotas
        .iter()
        .find(|q| q.organisation == organisation)
        .or_else(|| quotas.iter().find(|q| q.organisation == "*"))
}

/// The real jobs running now, by organisation: a simulated one uses no machine, and no
/// quota.
fn running_by_organisation(pipelines: &[Pipeline]) -> std::collections::HashMap<String, usize> {
    let mut running = std::collections::HashMap::new();
    for p in pipelines.iter().filter(|p| !p.done) {
        let n = p
            .jobs
            .iter()
            .zip(&p.plan.jobs)
            .filter(|(j, planned)| {
                j.state == JobState::Running && planned.execution == Execution::Real
            })
            .count();
        if n > 0 {
            *running
                .entry(runix_auth::organisation_of(&p.source.repository))
                .or_insert(0) += n;
        }
    }
    running
}

/// How the reason a job waits for the quota of its organisation starts.
const QUOTA_WAIT: &str = "the quota of the organisation ";

/// Why a job of `repository` waits for its organisation, if its quota is reached.
fn over_quota(
    quotas: &[Quota],
    running: &std::collections::HashMap<String, usize>,
    repository: &str,
) -> Option<String> {
    let organisation = runix_auth::organisation_of(repository);
    let quota = quota_of(quotas, &organisation)?;
    let now = running.get(&organisation).copied().unwrap_or(0);
    (now >= quota.jobs).then(|| {
        format!(
            "{QUOTA_WAIT}{organisation}: {} job{} at once, {now} running",
            quota.jobs,
            if quota.jobs == 1 { "" } else { "s" }
        )
    })
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            require_sbom: false,
            block_vulnerabilities: None,
            block_findings: None,
            osv: "https://api.osv.dev".into(),
            proxies: Proxies::default(),
            recheck_every: Duration::from_secs(86_400),
            block_leaks: false,
            licenses: runix_security::licenses::Policy::default(),
            min_tests: None,
            min_coverage: None,
            runner_capabilities: Vec::new(),
            min_agent_version: None,
            offline_jobs: Vec::new(),
            require_signed_artifacts: false,
            isolate_forks: false,
            approve_forks: false,
            fork_network: None,
            fork_hosts: Vec::new(),
            public_badges: false,
            assistant: None,
            peers: Vec::new(),
            git_credentials: Vec::new(),
            quotas: Vec::new(),
            artifact_hashes: Vec::new(),
            renew_agent_credentials: Some(RENEW_AGENT_CREDENTIALS),
            make_room_after: MAKE_ROOM_AFTER,
            backups: None,
        }
    }
}

struct Agent {
    id: String,
    name: String,
    /// SHA-256 of its secret.
    secret: [u8; 32],
    /// SHA-256 of the secret it renewed: still accepted until it uses the new one, so
    /// that a renewal whose answer was lost locks it out of nothing.
    previous: Option<[u8; 32]>,
    /// When it last renewed its secret (seconds since 1970).
    renewed_at: Option<u64>,
    /// The SHA-256 of the certificate it registered with (mutual TLS): every request of
    /// it comes with that one, or is refused.
    certificate: Option<[u8; 32]>,
    profile: Profile,
    capacity: usize,
    running: Vec<Task>,
    /// The jobs given to it that its last heartbeats did not list, and how many in a
    /// row: an orphan at [`ORPHAN_AFTER`].
    unseen: std::collections::HashMap<Task, u32>,
    last_seen: Instant,
    /// Whether one of its requests for a job waits.
    asks: Arc<waits::Asks>,
    /// It said it stops: no job is placed on it, nor waits for it, though it is not
    /// counted as lost before the usual delay (it may only restart).
    stopped: bool,
    online: bool,
    /// Written to the database.
    stored: bool,
    /// The organisations it is reserved to: it takes their jobs only. None: shared.
    organisations: Vec<String>,
    /// The projects it is reserved to (`acme/api`), or groups of them (`acme/mobile/*`):
    /// it takes their jobs too.
    projects: Vec<String>,
    /// What its machine registered of what follows from the server (its tags, its pools,
    /// its capacity, its reservations): what is written, never what it takes in the end.
    offered: groups::Offered,
    /// What the server changed of them.
    settings: protocol::AgentSettings,
    /// The runner group it is in.
    group: Option<Arc<GroupRow>>,
    /// Its order of registration.
    seq: u64,
    /// It takes no new job; it finishes those it runs.
    paused: bool,
    /// Why it does not comply with the policies of the server, if it does not: it takes
    /// no new job. Worked out again from its profile whenever they change.
    noncompliant: Option<String>,
    /// What its machine used at its last heartbeat.
    machine: Option<protocol::MachineLoad>,
    /// Until when that measure counts for where the jobs go.
    measured_until: Option<Instant>,
    /// Its own log: what it said (sent with its heartbeats) and what the server noted
    /// about it, the last [`AGENT_LOG`] lines.
    log: std::collections::VecDeque<Line>,
    /// How far its clock was from that of the server at its last two heartbeats, in
    /// milliseconds: ahead when positive ([`Agent::clock`]).
    clock: [i64; 2],
    /// Since when it is online (milliseconds since 1970), while it is.
    online_since: Option<u64>,
    /// The periods it was online that ended, [from, to) in milliseconds since 1970, of
    /// the last [`PRESENCE_DAYS`] days.
    presence: Vec<(u64, u64)>,
}

/// A real machine with less room than that on the disk its jobs work on takes no new one:
/// the checkout alone would fill it.
const DISK_FULL: u64 = 500 << 20;

/// From how many milliseconds between its clock and that of the server an agent is said to
/// have a wrong one.
const CLOCK_WRONG: u64 = 30_000;

/// How many days of the periods an agent was online a server keeps.
const PRESENCE_DAYS: u64 = 400;

/// The lines of the log of an agent a server keeps.
pub(crate) const AGENT_LOG: usize = 500;

/// An agent revoked: refused, and told so.
struct Revoked {
    name: String,
    /// SHA-256 of its secret.
    secret: [u8; 32],
    /// SHA-256 of the secret it renewed last, if it never used the new one.
    previous: Option<[u8; 32]>,
    /// It left by itself (an ephemeral agent, once it ran its job).
    left: bool,
}

/// Why an agent takes no job of a project.
enum Refused {
    /// It is reserved to others. Whoever reads why a job waits may not know them: neither
    /// the machine nor whose it is is named.
    Others,
    Why(String),
}

impl Agent {
    /// Lines of its log, in the order they were written (what the agent said comes with
    /// its next heartbeat, after what the server noted since): the oldest go past
    /// [`AGENT_LOG`].
    fn heard(&mut self, lines: impl IntoIterator<Item = Line>) {
        for line in lines {
            let mut at = self.log.len();
            while at > 0
                && let (Some(before), Some(this)) = (self.log[at - 1].at, line.at)
                && before > this
            {
                at -= 1;
            }
            self.log.insert(at, line);
            if self.log.len() > AGENT_LOG {
                self.log.pop_front();
            }
        }
    }

    /// What the server notes about it, in its log.
    fn note(&mut self, text: impl Into<String>) {
        self.heard([Line::now(Stream::Runix, text)]);
    }

    /// Why it may not take the jobs of `project` (`acme/api`), if it may not: it is
    /// reserved to other organisations or projects, does not comply, or is paused.
    fn refusal(&self, project: &str) -> Option<Refused> {
        // First: nothing else is said of a machine of others.
        if !self.accepts(project) {
            Some(Refused::Others)
        } else if let Some(why) = &self.noncompliant {
            Some(Refused::Why(format!(
                "{}: not compliant ({why})",
                self.name
            )))
        } else if let Some(why) = self.disk_full() {
            Some(Refused::Why(format!("{}: {why}", self.name)))
        } else if let Some(quarantine) = &self.settings.quarantine {
            Some(Refused::Why(format!(
                "{}: {}",
                self.name,
                quarantine.said()
            )))
        } else if self.paused {
            Some(Refused::Why(format!("{}: paused", self.name)))
        } else {
            self.paused_group()
                .map(|group| Refused::Why(format!("{}: its group {group} is paused", self.name)))
        }
    }

    /// It may take the jobs of `project`.
    fn serves(&self, project: &str) -> bool {
        self.refusal(project).is_none()
    }

    /// Some jobs are not for it.
    fn restricted(&self) -> bool {
        self.on_pause()
            || self.noncompliant.is_some()
            || self.reserved()
            || self.disk_full().is_some()
    }

    /// As it was just written, running nothing known yet; as its machine registered it,
    /// until it is [set up](Agent::set_up). Online, seen now, when it was as it was
    /// written (one that does not come back is lost after the usual delay): the period
    /// going on is written `[since, since]`, one that ended never is.
    fn kept(mut row: AgentRow) -> Agent {
        let online_since = match row.presence.last() {
            Some(&(since, to)) if since == to => {
                row.presence.pop();
                Some(since)
            }
            // It was offline, and a server that starts again brings no machine back.
            Some(_) => None,
            // Written by a server that did not say.
            None => Some(epoch_millis(SystemTime::now())),
        };
        // Its name on this server, not that of its host: what the scheduler says of it.
        row.profile.machine.name.clone_from(&row.name);
        Agent {
            offered: groups::Offered::of(
                &row.profile,
                row.capacity,
                &row.organisations,
                &row.projects,
            ),
            settings: row.settings,
            group: None,
            id: row.id,
            name: row.name,
            secret: row.secret,
            previous: row.previous,
            renewed_at: row.renewed_at,
            certificate: row.certificate,
            profile: row.profile,
            capacity: row.capacity,
            running: Vec::new(),
            unseen: Default::default(),
            last_seen: Instant::now(),
            asks: waits::Asks::none_yet(),
            stopped: false,
            online: online_since.is_some(),
            stored: true,
            organisations: row.organisations,
            projects: row.projects,
            seq: row.seq,
            paused: row.paused,
            noncompliant: None,
            machine: None,
            measured_until: None,
            log: std::collections::VecDeque::new(),
            clock: [0; 2],
            online_since,
            presence: row.presence,
        }
    }

    fn row(&self) -> AgentRow {
        let mut profile = self.profile.clone();
        profile.tags.clone_from(&self.offered.tags);
        profile.pools.clone_from(&self.offered.pools);
        AgentRow {
            projects: self.offered.projects.clone(),
            id: self.id.clone(),
            seq: self.seq,
            name: self.name.clone(),
            secret: self.secret,
            previous: self.previous,
            renewed_at: self.renewed_at,
            certificate: self.certificate,
            profile,
            capacity: self.offered.capacity,
            organisations: self.offered.organisations.clone(),
            settings: self.settings.clone(),
            paused: self.paused,
            revoked_at: None,
            left: false,
            presence: self.presence_kept(),
        }
    }

    /// The periods it was online as they are written: the one going on ends as it begins.
    fn presence_kept(&self) -> Vec<(u64, u64)> {
        let mut periods = self.presence.clone();
        periods.extend(self.online_since.map(|since| (since, since)));
        periods
    }

    /// It is heard from again, or runs a job: online from now on.
    fn comes_back(&mut self) {
        self.online = true;
        if self.online_since.is_none() {
            self.online_since = Some(epoch_millis(SystemTime::now()));
            self.stored = false;
        }
    }

    /// How many seconds ago it was last heard from: one offline since before this server
    /// started, since its last period online ended.
    pub(crate) fn last_heard(&self) -> u64 {
        match self.presence.last() {
            Some(&(_, to)) if !self.online => {
                epoch_millis(SystemTime::now()).saturating_sub(to) / 1000
            }
            _ => self.last_seen.elapsed().as_secs(),
        }
    }

    /// How far its clock is from that of the server, in seconds (negative: behind), when
    /// it is too far: at its last two heartbeats, since one may have come late.
    pub(crate) fn clock(&self) -> Option<i64> {
        let [before, last] = self.clock;
        let wrong = |ms: i64| ms.unsigned_abs() > CLOCK_WRONG;
        (wrong(before) && wrong(last) && (before < 0) == (last < 0)).then_some(last / 1000)
    }

    /// The disk its jobs work on has almost no room left: why it takes no new one.
    pub(crate) fn disk_full(&self) -> Option<String> {
        let load = self.machine.as_ref()?;
        (load.disk_total > 0 && load.disk_available < DISK_FULL && !is_simulated(self)).then(|| {
            format!(
                "its disk is nearly full ({} free of {})",
                runix_scheduler::size(load.disk_available),
                runix_scheduler::size(load.disk_total)
            )
        })
    }

    /// The periods it was online, the one going on to `now` included.
    pub(crate) fn online_periods(&self, now: u64) -> Vec<(u64, u64)> {
        let mut periods = self.presence.clone();
        if let Some(since) = self.online_since {
            periods.push((since, now.max(since)));
        }
        periods
    }

    /// It went offline at `at`: the period it was online ends (kept, and written).
    fn gone(&mut self, at: u64) {
        if let Some(since) = self.online_since.take() {
            // Never as short as nothing, which is how the one going on is written.
            self.presence.push((since, at.max(since + 1)));
            let oldest = at.saturating_sub(PRESENCE_DAYS * 86_400_000);
            self.presence.retain(|&(_, to)| to >= oldest);
            self.stored = false;
        }
    }
}

#[derive(Clone, Default)]
struct Job {
    state: JobState,
    agent_id: Option<String>,
    /// The name of the agent.
    agent: Option<String>,
    attempts: u32,
    log: joblog::Log,
    waiting: Option<String>,
    /// The values of the secrets it was given, masked in the lines it sends.
    masks: Vec<String>,
    /// What it kept, on the server.
    artifacts: Vec<runix_artifacts::StoredArtifact>,
    /// The system and the tools of the machine that ran it ([`once`]).
    tools: Arc<Vec<protocol::Tool>>,
    /// The tests of its reports.
    tests: folded::Tests,
    /// Its code coverage, from its reports.
    coverage: Option<folded::Folded<runix_tests::coverage::Coverage>>,
    /// What the analysis of its code found.
    findings: Option<runix_tests::sarif::Findings>,
    /// What its tests let through.
    mutants: Option<runix_tests::mutants::Mutants>,
    /// What it gave to the jobs that depend on it.
    outputs: std::collections::BTreeMap<String, String>,
    /// What it measured.
    measures: Option<runix_tests::measures::Measures>,
    /// What its cache decided, when it keeps one.
    cache: Option<runix_cache::Note>,
    /// What its steps consumed on their machine, when it was measured.
    usage: Option<runix_executor::Usage>,
    /// The toolchains it was given, at the versions installed for it.
    toolchains: Vec<runix_executor::UsedToolchain>,
    /// The images it ran.
    images: Vec<runix_executor::UsedImage>,
    /// Its agent built it from nothing.
    clean: bool,
    /// As it was last written to the database: none when it is not known, and it is written
    /// again if anything touches it.
    saved: Option<once::Digest>,
    /// Lines of the log written to the database.
    saved_lines: usize,
    /// Up to which line of its log the database was asked to pack it (a job that ended is:
    /// see [`packing`]).
    packed_upto: usize,
    /// Since when it waits in the queue (to measure the wait).
    queued_at: Option<std::time::Instant>,
    /// Since when it waits for room: machines that can run it have a place for a job,
    /// and none has free what this one asks for, or all are left to empty themselves.
    no_room_since: Option<std::time::Instant>,
    /// Lines received from the agent of the current attempt.
    received: u64,
    /// Its agent said it runs it (this attempt): it has it, whatever it printed.
    taken: bool,
    /// Handed to an agent whose requests wait (this attempt), which may be gone since:
    /// such an agent says that it has a job before it starts it.
    confirms: bool,
    /// Lines typed in its shell (a job run to be debugged) its agent has not taken yet,
    /// and whether nothing more will be.
    typed: Vec<String>,
    typed_end: bool,
    /// When it was queued, taken by an agent, and done (for its span).
    queued: Option<SystemTime>,
    started: Option<SystemTime>,
    ended: Option<SystemTime>,
}

impl Job {
    /// A job that starts in the queue, now.
    fn queued() -> Self {
        Job {
            queued_at: Some(std::time::Instant::now()),
            queued: Some(SystemTime::now()),
            ..Job::default()
        }
    }

    /// Notes since when it waits for room. Every place taken for a while, the quota of its
    /// organisation reached, or a machine that has room and did not ask yet, changes
    /// nothing of that wait.
    fn waits_for_room(&mut self, placement: &Placement) {
        match placement {
            Placement::NoRoom(_) => {
                self.no_room_since.get_or_insert_with(Instant::now);
            }
            Placement::Nowhere(_) => self.no_room_since = None,
            Placement::On(_) | Placement::Wait(_) => {}
        }
    }

    /// Whether it ended, its lines all written, and some are not packed yet.
    fn to_pack(&self) -> bool {
        matches!(self.state, JobState::Done(_))
            && self.saved_lines == self.log.len()
            && self.packed_upto < self.log.len()
    }

    fn row(&self) -> JobRow {
        JobRow {
            state: self.state.clone(),
            agent_id: self.agent_id.clone(),
            agent: self.agent.clone(),
            attempts: self.attempts,
            // Said again when the server starts, and to whoever reads: it changes each time
            // a machine is taken or freed, for every job that waits for one.
            waiting: None,
            artifacts: self.artifacts.clone(),
            tools: self.tools.to_vec(),
            tests: self.tests.open().to_vec(),
            coverage: self.coverage.as_ref().map(|c| (*c.open()).clone()),
            findings: self.findings.clone(),
            mutants: self.mutants.clone(),
            outputs: self.outputs.clone(),
            measures: self.measures.clone(),
            cache: self.cache.clone(),
            usage: self.usage,
            toolchains: self.toolchains.clone(),
            images: self.images.clone(),
            clean: self.clean,
            received: self.received,
            queued_at: self.queued.map(epoch_millis),
            started_at: self.started.map(epoch_millis),
            ended_at: self.ended.map(epoch_millis),
        }
    }
}

/// A time, in milliseconds since 1970.
fn epoch_millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A length of time in milliseconds.
fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// A time kept in milliseconds since 1970.
fn from_millis(millis: u64) -> SystemTime {
    UNIX_EPOCH + std::time::Duration::from_millis(millis)
}

/// The jobs of a pipeline, which know those that may have changed since they were written
/// to the database: whoever takes one, or all of them, to change it says so, without
/// knowing it. A server keeps the pipelines of years, some of hundreds of jobs, and looks
/// for what to write at every request.
#[derive(Clone)]
struct Jobs {
    list: Vec<Job>,
    touched: Touched,
    known: Known,
}

/// What was read of the jobs of a pipeline: looked for once, until one of them changes. The
/// pipelines of years, which change no more, are not gone through at each request.
#[derive(Clone, Default)]
struct Known {
    /// Whether a log holds a credential (redacted).
    leaked: OnceLock<bool>,
    /// How the pipeline ended.
    outcome: OnceLock<Option<Outcome>>,
    /// How long it took.
    took: OnceLock<Option<std::time::Duration>>,
    /// What the metrics count of it.
    tally: OnceLock<Arc<observe::Tally>>,
}

/// The jobs to look at when the state is written.
#[derive(Clone, Debug, PartialEq)]
enum Touched {
    These(std::collections::BTreeSet<usize>),
    All,
}

impl Touched {
    fn none() -> Touched {
        Touched::These(Default::default())
    }
}

impl Jobs {
    /// As the database has them: those that ended are not looked at until something
    /// changes them, but for a log left to pack.
    fn stored(list: Vec<Job>) -> Jobs {
        let live = |job: &Job| !matches!(job.state, JobState::Done(_)) || job.to_pack();
        let touched = (0..list.len()).filter(|&i| live(&list[i])).collect();
        Jobs {
            list,
            touched: Touched::These(touched),
            known: Known::default(),
        }
    }

    /// Those that may have changed since they were written.
    fn touched(&self) -> Vec<usize> {
        match &self.touched {
            Touched::These(some) => some.iter().copied().collect(),
            Touched::All => (0..self.list.len()).collect(),
        }
    }

    /// Why a job waits, if it does: said again whenever it is asked, it is not written.
    fn waits(&mut self, job: usize, why: Option<String>) {
        self.list[job].waiting = why;
    }

    /// What a placement says of the room a job waits for: not written either.
    fn waits_for_room(&mut self, job: usize, placement: &Placement) {
        self.list[job].waits_for_room(placement);
    }

    fn leaked(&self) -> bool {
        *self
            .known
            .leaked
            .get_or_init(|| self.list.iter().any(|job| job.log.leaked()))
    }
}

impl FromIterator<Job> for Jobs {
    fn from_iter<T: IntoIterator<Item = Job>>(jobs: T) -> Jobs {
        Vec::from_iter(jobs).into()
    }
}

impl From<Vec<Job>> for Jobs {
    fn from(list: Vec<Job>) -> Jobs {
        Jobs {
            list,
            touched: Touched::All,
            known: Known::default(),
        }
    }
}

impl std::ops::Deref for Jobs {
    type Target = [Job];

    fn deref(&self) -> &[Job] {
        &self.list
    }
}

impl std::ops::DerefMut for Jobs {
    fn deref_mut(&mut self) -> &mut [Job] {
        self.touched = Touched::All;
        self.known = Known::default();
        &mut self.list
    }
}

impl std::ops::Index<usize> for Jobs {
    type Output = Job;

    fn index(&self, job: usize) -> &Job {
        &self.list[job]
    }
}

impl std::ops::IndexMut<usize> for Jobs {
    fn index_mut(&mut self, job: usize) -> &mut Job {
        if let Touched::These(some) = &mut self.touched {
            some.insert(job);
        }
        self.known = Known::default();
        &mut self.list[job]
    }
}

impl<'a> IntoIterator for &'a Jobs {
    type Item = &'a Job;
    type IntoIter = std::slice::Iter<'a, Job>;

    fn into_iter(self) -> Self::IntoIter {
        self.list.iter()
    }
}

impl<'a> IntoIterator for &'a mut Jobs {
    type Item = &'a mut Job;
    type IntoIter = std::slice::IterMut<'a, Job>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

#[derive(Clone)]
struct Pipeline {
    id: u64,
    source: Source,
    /// The branch it runs for, if any: secrets scoped to branches depend on it.
    branch: Option<String>,
    /// The Git tag it runs for, if any: its releases carry it.
    tag: Option<String>,
    /// The pipeline it replays, and how, when it is not the whole of it.
    replay_of: Option<u64>,
    rebuild: Option<protocol::Rebuild>,
    /// What it runs ([`once`]).
    plan: Arc<Plan>,
    approve: Vec<String>,
    jobs: Jobs,
    /// Written to the database.
    stored: bool,
    /// Every job is done (kept by `settle`).
    done: bool,
    /// When it was created (or loaded), for its trace.
    created: SystemTime,
    /// Its trace was sent (or there was nothing to send it to).
    traced: bool,
    /// None of its jobs is handed out until it is resumed.
    paused: bool,
    /// It waits for an approval (a pull request from a fork, under `--approve-forks`):
    /// paused until someone with the `approve` permission approves it; resuming it
    /// does not.
    held: bool,
    /// The pull request it tests.
    pull_request: Option<u64>,
    /// The branch that pull request targets: its comment compares it with the last
    /// pipeline there.
    base: Option<String>,
    /// The repository that pull request targets, when it comes from a fork.
    target: Option<String>,
    /// That pull request was closed since: it gets no preview any more.
    over: bool,
    /// What that pull request changes, for its comment.
    changes: Option<crate::changes::Changes>,
    /// That pull request comes from a fork: no secret for its jobs.
    fork: bool,
    /// Where its status is reported, at the Git forge.
    status_url: Option<String>,
    /// Where the comment of its pull request goes.
    comments_url: Option<String>,
    /// The SHA-256 of the text of its workflow; none when no workflow of its
    /// repository made it (a replay, a debug run, a deployment).
    workflow: Option<String>,
    /// Where it comes from, as far as the server saw; none for a debug run, a deployment,
    /// or a pipeline made before the server signed any provenance.
    proven: Option<provenance::Proven>,
    /// Its provenance, signed when it passed.
    attested: Option<runix_provenance::Signed>,
    /// Its end was looked at: its provenance is signed, or it has none.
    sealed: bool,
    /// The two above are in the database as they are.
    proven_saved: bool,
    /// What the forge has not taken yet of its end.
    untold: forge::Untold,
    /// The request that made it, when it had an `Idempotency-Key`.
    asked: Option<Arc<idempotency::Name>>,
}

/// What the comment of a pull request says of it, as the database keeps it.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Proposal {
    base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    over: bool,
    changes: Option<crate::changes::Changes>,
}

/// Where the code of a new pipeline comes from.
#[derive(Clone, Debug, Default)]
pub(crate) struct Origin {
    pub(crate) pull_request: Option<u64>,
    /// The repository that pull request targets, when it comes from a fork.
    pub(crate) target: Option<String>,
    pub(crate) fork: bool,
    /// It waits for an approval before any of its jobs runs (a fork, under
    /// `--approve-forks`).
    pub(crate) held: bool,
    /// Its jobs run only in a container (a fork, under `--isolate-forks`).
    pub(crate) isolated: bool,
    /// The network its jobs get, and the only hosts they may reach (a fork, under
    /// `--fork-network`).
    pub(crate) network: Option<(runix_workflow::model::Network, Vec<String>)>,
    /// Where its status is reported, at the Git forge.
    pub(crate) status_url: Option<String>,
    /// Where the comment of its pull request goes.
    pub(crate) comments_url: Option<String>,
    /// The SHA-256 of the text of its workflow.
    pub(crate) workflow: Option<String>,
    /// What the server saw of it by itself, for the provenance of what it builds.
    pub(crate) proven: Option<provenance::Proven>,
    /// The branch whose kept folders its jobs restore when theirs has none: the branch a
    /// pull request targets, or the default branch of the repository.
    pub(crate) fallback: Option<String>,
    /// What its pull request changes, when Git could tell.
    pub(crate) changes: Option<crate::changes::Changes>,
    /// The request it is made for, when it has an `Idempotency-Key`.
    pub(crate) asked: Option<Arc<idempotency::Name>>,
    /// The values its parameters were given.
    pub(crate) parameters: std::collections::BTreeMap<String, String>,
    /// The pipeline whose end started it.
    pub(crate) upstream: Option<chains::Upstream>,
}

impl Pipeline {
    /// What it runs for, as variables of the steps of its jobs.
    fn variables(&self) -> Vec<(String, String)> {
        let project = runix_auth::project_of(&self.source.repository);
        let mut all = vec![("RUNIX_PROJECT".to_owned(), project)];
        all.extend(self.plan.context.variables());
        if let Some(number) = self.pull_request {
            all.push(("RUNIX_PULL_REQUEST".into(), number.to_string()));
            all.extend(self.base.clone().map(|b| ("RUNIX_TARGET_BRANCH".into(), b)));
        }
        all
    }

    /// One of the jobs of another built again alone: it stands for none of its branch.
    fn alone(&self) -> bool {
        self.rebuild.as_ref().is_some_and(|r| r.job.is_some())
    }

    fn proven_row(&self) -> Option<serde_json::Value> {
        serde_json::to_value(self.proven.as_ref()?).ok()
    }

    fn attested_row(&self) -> Option<serde_json::Value> {
        serde_json::to_value(self.attested.as_ref()?).ok()
    }

    fn proposal_row(&self) -> Option<serde_json::Value> {
        if self.base.is_none() && self.changes.is_none() && self.target.is_none() && !self.over {
            return None;
        }
        serde_json::to_value(Proposal {
            base: self.base.clone(),
            target: self.target.clone(),
            over: self.over,
            changes: self.changes.clone(),
        })
        .ok()
    }

    fn row(&self) -> PipelineRow {
        PipelineRow {
            proposal: self.proposal_row(),
            untold_status: self.untold.status(),
            untold_comment: self.untold.comment(),
            asked: self.asked.as_deref().cloned(),
            id: self.id,
            source: self.source.clone(),
            branch: self.branch.clone(),
            tag: self.tag.clone(),
            replay_of: self.replay_of,
            rebuild: self.rebuild.clone(),
            plan: Plan::clone(&self.plan),
            approve: self.approve.clone(),
            paused: self.paused,
            held: self.held,
            pull_request: self.pull_request,
            fork: self.fork,
            status_url: self.status_url.clone(),
            comments_url: self.comments_url.clone(),
            workflow: self.workflow.clone(),
            proven: self.proven_row(),
            attested: self.attested_row(),
        }
    }
}

/// A lease of Vault under which a dynamic secret was issued for a job, at an attempt:
/// revoked once that attempt is no longer running, by this server or by the next one on
/// its database ([`LEASES`]).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Lease {
    task: Task,
    attempt: u32,
    id: String,
    /// Vault did not answer: when it is asked again.
    #[serde(skip)]
    again: Option<Instant>,
}

/// Where the leases are kept among what the server remembers.
const LEASES: &str = "leases";

#[derive(Default)]
struct Inner {
    agents: Vec<Agent>,
    /// The runner groups, by name.
    groups: Vec<Arc<GroupRow>>,
    /// [`Policy::make_room_after`].
    make_room_after: Duration,
    /// The leases of the dynamic secrets given to the running jobs.
    leases: Vec<Lease>,
    /// The agents revoked.
    revoked: Vec<Revoked>,
    pipelines: Vec<Pipeline>,
    once: once::Kept,
    registered: u64,
    /// The sessions of the web interface.
    sessions: Vec<ui::Session>,
    /// The secrets, sealed.
    secrets: Vec<runix_secrets::Sealed>,
    /// The releases, the oldest first.
    releases: Vec<protocol::Release>,
    /// The environments deployments go to.
    environments: Vec<runix_deploy::Environment>,
    /// The journal of the deployments, the oldest first.
    deployments: Vec<runix_deploy::Deployment>,
    deploys_asked: deploys::Asked,
    /// The incidents of the deployments, the oldest first.
    incidents: Vec<runix_deploy::Incident>,
    /// Environments, deployments or incidents changed since they were written to the
    /// database.
    deploys_changed: bool,
    /// What the database has of them.
    deploys_written: deploys::Written,
    /// The alerts raised, the oldest first (the last [`alerts::KEPT`]).
    alerts: std::collections::VecDeque<protocol::AlertView>,
    /// Those not written to the database yet, by number.
    alerts_changed: std::collections::BTreeSet<u64>,
    /// Previews deployed, destroyed or failed that their pull requests are not told of yet.
    previews: forge::Previews,
    /// The faults of RUNIX LAB in force.
    faults: Vec<protocol::Fault>,
    /// The versions of the crates of the Cargo registry, in the order they were published.
    crates: Vec<runix_registry::cargo::Published>,
    /// The manifests of the container registry, the oldest first.
    images: Vec<runix_registry::oci::Stored>,
    /// The packages of the npm registry.
    npm: Vec<runix_registry::npm::Package>,
    /// The files of the Python package index, the oldest first.
    pypi: Vec<runix_registry::pypi::Stored>,
    /// The files of the generic packages, the oldest first.
    generic: Vec<runix_registry::generic::Stored>,
    /// The files of the Maven repository, by path.
    maven: maven::Files,
    /// The gems of the RubyGems repository, the oldest first.
    gems: Vec<runix_registry::rubygems::Stored>,
    /// The packages of the NuGet feed, the oldest first.
    nuget: Vec<runix_registry::nuget::Stored>,
    /// How long the jobs took when they passed, machine by machine.
    history: runix_scheduler::History,
    /// The shared cache: the last result of each job that keeps a cache, by repository,
    /// job, system and architecture.
    shared: std::collections::HashMap<SharedKey, runix_cache::Entry>,
    /// The quotas of the organisations (those of the policy of the server).
    quotas: Vec<Quota>,
    /// The jobs that get no network, whatever their workflow says: patterns of their ids
    /// (`test*`), as the policies of the server are now.
    offline_jobs: Vec<String>,
    /// The vulnerabilities refused, as the policies say.
    refusing: policies::Refusing,
    /// The keys a release is signed with when it may be deployed.
    trust: keys::Trust,
    /// The last write to the database failed: it is away.
    unwritten: bool,
    /// When this state was last free to be asked ([`pulse`]).
    pulse: Option<Instant>,
    /// An agent came back, or a job was given back: said to the agents that wait at the
    /// next write.
    news: bool,
}

/// An entry of the shared cache: repository, job, system (`linux`), architecture.
type SharedKey = (String, String, String, String);

/// How long an entry of the shared cache is offered: as long as a cache keeps it.
const SHARED_KEPT: Duration = Duration::from_secs(30 * 24 * 3600);
/// The most entries of the shared cache kept; the oldest go first.
const SHARED_MAX: usize = 10_000;

/// The key of a job of a pipeline in the shared cache, on a machine.
fn shared_key(pipeline: &Pipeline, job: usize, profile: &Profile) -> SharedKey {
    (
        pipeline.source.repository.clone(),
        pipeline.plan.jobs[job].id.clone(),
        profile.machine.platform.clone(),
        profile.machine.architecture.clone(),
    )
}

fn seconds_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct Server {
    /// The key of the secrets, or why there is none.
    vault: Result<runix_secrets::Vault, String>,
    /// The external system of secrets some secrets are read from, if any.
    external: Option<external::Vault>,
    /// The key the releases are signed with, or why there is none.
    signing: Result<runix_secrets::SigningKey, String>,
    trust: keys::Trust,
    /// The repositories read for the pipelines submitted, a few at once.
    reading: tokio::sync::Semaphore,
    config: Config,
    inner: Mutex<Inner>,
    db: Option<Db>,
    store: runix_artifacts::Store,
    /// Held while the store is reconciled (`artifacts check`).
    checking: Arc<Mutex<()>>,
    /// What is known of the upkeep of the files kept.
    upkeep: std::sync::Mutex<upkeep::Known>,
    layers: upkeep::Layers,
    /// The sources of the forks given to their jobs.
    sources: sources::Bundles,
    /// The files of the registries (`data/registry`), in the bucket too when there is
    /// one.
    registry_files: runix_artifacts::Mirror,
    /// The charts among the images.
    charts: helm::Known,
    /// Held while a package is published, and while a file that may be replaced is read
    /// or repaired: a bucket that hangs makes the registries wait, never the state of the
    /// server. Taken before `inner`.
    publishing: Mutex<()>,
    /// The schedules of `trigger: cron:`, by repository and branch.
    schedules: std::sync::Mutex<cron::Schedules>,
    /// The folders jobs keep, shared between the machines.
    folders: Arc<std::sync::Mutex<folders::Kept>>,
    /// What is counted as it happens, for `/metrics`.
    metrics: Arc<std::sync::Mutex<observe::Metrics>>,
    /// The limits per address, and the audit trail when there is no database. A node of a
    /// cluster holds the routes it serves itself to the same ones.
    guard: Arc<std::sync::Mutex<guard::Guard>>,
    /// Sends the notifications.
    notifier: runix_notifications::Notifier,
    /// The phones and the computers that are told.
    devices: Arc<devices::Devices>,
    /// What the forges answered of what they were told.
    told: forge::News,
    /// The events already told.
    notified: std::sync::Mutex<notify::Known>,
    /// The latest events told, the oldest first, for the web interface and the API.
    notices: std::sync::Mutex<std::collections::VecDeque<notify::Notice>>,
    /// When each digest channel last got its digest.
    digests: std::sync::Mutex<notify::Digests>,
    /// What the database has of the three above.
    kept_notes: std::sync::Mutex<notify::Kept>,
    /// The named tokens (their SHA-256), with their roles.
    named: std::sync::RwLock<Vec<access::Named>>,
    /// The invitations (the SHA-256 of their codes).
    invitations: std::sync::RwLock<Vec<invitations::Invitation>>,
    /// The teams, whose role and projects their members take.
    teams: std::sync::RwLock<Vec<runix_auth::Team>>,
    /// The projects made (`runix project create`).
    projects: std::sync::RwLock<Vec<runix_auth::Project>>,
    /// The security policies, as they are now.
    rules: std::sync::RwLock<policies::Rules>,
    /// The sign-ins begun at the identity provider.
    oidc: std::sync::Mutex<Vec<oidc::Pending>>,
    /// The sign-ins begun at GitHub.
    github: std::sync::Mutex<Vec<github::Pending>>,
    /// The answers of the requests sent with an `Idempotency-Key`.
    idempotent: Arc<std::sync::Mutex<idempotency::Keys>>,
    /// What it knows of the backups it makes of itself.
    backups: std::sync::Mutex<backups::Known>,
    /// Set once this node no longer leads (see [`cluster`]).
    retired: Arc<std::sync::atomic::AtomicBool>,
    /// The agents that wait for a job.
    waits: Arc<waits::Waits>,
    /// The logs to pack.
    packing: packing::Packing,
}

type Shared = Arc<Server>;

/// Keeps a file of a registry under `data/registry` (and in the bucket), off the
/// threads that answer requests.
pub(crate) async fn keep_registry_file(
    server: &Server,
    relative: &str,
    bytes: Vec<u8>,
) -> std::io::Result<()> {
    let files = server.registry_files.clone();
    let relative = relative.to_owned();
    tokio::task::spawn_blocking(move || files.keep(&relative, &bytes).map(|_| ()))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?
}

/// A file of a registry, checked against the SHA-256 recorded of it: from the folder,
/// or else from the bucket.
pub(crate) async fn read_registry_file(
    server: &Server,
    relative: String,
    sha256: String,
) -> std::io::Result<Vec<u8>> {
    let files = server.registry_files.clone();
    tokio::task::spawn_blocking(move || files.read(&relative, Some(&sha256)))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?
}

/// The files of a server: its artifact store and those of its registries, in its `data`
/// folder, and in its bucket and the replicas of it if it has some. What is known of
/// their copies is known once.
fn files(config: &Config) -> (runix_artifacts::Store, runix_artifacts::Mirror) {
    let copies = config.bucket.clone().unwrap_or_default();
    let registry = config.data.join("registry");
    (
        runix_artifacts::Store::new(config.data.join("artifacts")).with_bucket(copies.clone()),
        runix_artifacts::Mirror::new(registry, "registry", Some(copies)),
    )
}

/// The routes of the API, with the state in memory only.
pub fn router(config: Config) -> Router {
    let (signing, trust) = keys::open(&config.data);
    let inner = Inner {
        quotas: config.policy.quotas.clone(),
        make_room_after: config.policy.make_room_after,
        offline_jobs: config.policy.offline_jobs.clone(),
        refusing: policies::Rules::of(&config.policy).refusing(),
        trust: trust.clone(),
        ..Inner::default()
    };
    let (store, registry_files) = files(&config);
    routes(Server {
        checking: Arc::default(),
        upkeep: std::sync::Mutex::new(upkeep::known(&config.data)),
        layers: Default::default(),
        sources: Default::default(),
        registry_files,
        publishing: Mutex::default(),
        charts: Default::default(),
        vault: runix_secrets::Vault::open(&config.data.join("secrets.key")),
        external: external::Vault::from_env(),
        schedules: Default::default(),
        folders: Arc::new(std::sync::Mutex::new(folders::Kept::open(
            config.data.join("folders.json"),
            store.clone(),
        ))),
        store,
        devices: devices::Devices::new(&signing, config.forge.public_url.as_deref()),
        signing,
        trust,
        reading: tokio::sync::Semaphore::new(provenance::AT_ONCE),
        notifier: runix_notifications::Notifier::new(config.notify.channels.clone()),
        notified: Default::default(),
        notices: Default::default(),
        digests: Default::default(),
        kept_notes: Default::default(),
        told: Default::default(),
        inner: Mutex::new(inner),
        db: None,
        metrics: Default::default(),
        guard: Default::default(),
        named: Default::default(),
        invitations: Default::default(),
        teams: Default::default(),
        projects: Default::default(),
        rules: std::sync::RwLock::new(policies::Rules::of(&config.policy)),
        oidc: Default::default(),
        github: Default::default(),
        idempotent: Default::default(),
        backups: Default::default(),
        retired: Default::default(),
        waits: Default::default(),
        packing: Default::default(),
        config,
    })
}

/// The routes of the API, with the state written through to the database, and reloaded
/// from it first.
pub async fn open(config: Config, db: Db) -> Result<Router, runix_db::Error> {
    open_with(config, db, Default::default(), Default::default()).await
}

/// [`open`], with what is remembered already of the addresses of the clients.
async fn open_with(
    config: Config,
    db: Db,
    guard: Arc<std::sync::Mutex<guard::Guard>>,
    retired: Arc<std::sync::atomic::AtomicBool>,
) -> Result<Router, runix_db::Error> {
    let (signing, trust) = keys::open(&config.data);
    let mut inner = Inner {
        quotas: config.policy.quotas.clone(),
        make_room_after: config.policy.make_room_after,
        trust: trust.clone(),
        ..Inner::default()
    };
    // Before the agents, which are set up with them.
    inner.groups = db.groups().await?.into_iter().map(Arc::new).collect();
    for row in db.agents().await? {
        inner.registered = inner.registered.max(row.seq);
        if row.revoked_at.is_some() {
            inner.revoked.push(Revoked {
                name: row.name,
                secret: row.secret,
                previous: row.previous,
                left: row.left,
            });
            continue;
        }
        let mut agent = Agent::kept(row);
        agent.set_up(&inner.groups);
        agent.note("known from the database by a server that started again");
        inner.agents.push(agent);
    }
    inner.secrets = db.secrets().await?;
    inner.releases = db.releases().await?;
    inner.crates = db.crates().await?;
    inner.images = db.images().await?;
    inner.npm = db.npm_packages().await?;
    inner.pypi = db.pypi_files().await?;
    inner.generic = db.generic_files().await?;
    inner.gems = db.gems().await?;
    inner.nuget = db.nuget_packages().await?;
    for run in db.durations().await? {
        inner.history.record(
            runix_scheduler::JobKey {
                repository: run.repository,
                pipeline: run.pipeline,
                job: run.job,
            },
            &run.machine,
            std::time::Duration::from_millis(run.millis),
        );
    }
    for row in db.outcomes().await? {
        inner.history.record_outcome(
            runix_scheduler::JobKey {
                repository: row.repository,
                pipeline: row.pipeline,
                job: row.job,
            },
            row.passed,
        );
    }
    let kept_since = SystemTime::now()
        .checked_sub(runix_scheduler::CACHE_KEPT)
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let shared_since = seconds_now().saturating_sub(SHARED_KEPT.as_secs());
    for row in db.shared_cache(shared_since).await? {
        if let Ok(entry) = serde_json::from_value(row.entry) {
            inner.shared.insert(
                (row.repository, row.job, row.platform, row.architecture),
                entry,
            );
        }
    }
    for row in db.caches(kept_since).await? {
        inner.history.record_cache(
            runix_scheduler::JobKey {
                repository: row.repository,
                pipeline: row.pipeline,
                job: row.job,
            },
            &row.machine,
            UNIX_EPOCH + std::time::Duration::from_secs(row.kept_at),
        );
    }
    inner.maven = db
        .maven_files()
        .await?
        .into_iter()
        .map(|f| (f.path.clone(), f))
        .collect();
    inner.environments = db.environments().await?;
    inner.deployments = db.deployments().await?;
    inner.deploys_asked = (db.deployments_asked().await?.into_iter())
        .map(|(id, asked)| (id, Arc::new(asked)))
        .collect();
    inner.incidents = db.incidents().await?;
    inner.deploys_written = deploys::Written::all(&inner);
    inner.alerts = db.alerts().await?.into();
    let named = access::loaded(db.tokens().await?);
    let teams = db.teams().await?;
    let projects = db.projects().await?;
    let idempotent = idempotency::loaded(db.idempotent_answers(idempotency::since()).await?);
    let schedules = cron::loaded(db.schedules().await?);
    let mut states = db.states().await?;
    let previews = states.remove(forge::PREVIEWS);
    inner.previews = forge::Previews::kept(
        previews
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
    );
    inner.leases = (states.remove(LEASES))
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    // The policies changed while it ran win over those it starts with.
    let mut rules = policies::Rules::of(&config.policy);
    policies::kept(&mut rules, db.policies().await?);
    inner.offline_jobs = rules.offline_jobs.clone();
    inner.refusing = rules.refusing();
    // The quotas changed while it ran win over those it starts with.
    for (organisation, jobs) in db.quotas().await? {
        organisations::with_quota(
            &mut inner.quotas,
            &organisation,
            jobs.map(|j| usize::try_from(j).unwrap_or(usize::MAX)),
        );
    }
    inner.sessions = ui::kept(&config, db.web_sessions().await?);
    let mut invited = Vec::new();
    for (info, stored) in db.invitations().await? {
        if let Ok(hash) = <[u8; 32]>::try_from(stored.as_slice()) {
            invited.push(invitations::Invitation { info, hash });
        }
    }
    let vault = runix_secrets::Vault::open(&config.data.join("secrets.key"));
    let mut reading = db.read_pipelines().await?;
    while let Some(some) = reading.next().await? {
        let from = inner.pipelines.len();
        for stored in some {
            let id = stored.pipeline.id;
            let mut jobs = Vec::with_capacity(stored.jobs.len());
            for (index, (mut row, log)) in stored.jobs.into_iter().enumerate() {
                let packed = stored.packed.get(index).cloned().flatten();
                let packed_upto = packed.as_ref().map_or(0, |p| p.lines);
                let place = joblog::Place {
                    db: db.clone(),
                    pipeline: id,
                    job: index,
                };
                let log = joblog::Log::stored(packed, log, place);
                // The values to mask in what a running job still sends.
                let masks = if row.state == JobState::Running {
                    let (job, names, approved) = stored
                        .pipeline
                        .plan
                        .jobs
                        .get(index)
                        .map(|j| {
                            (
                                j.id.clone(),
                                j.secrets.clone(),
                                approved(&stored.pipeline.approve, j),
                            )
                        })
                        .unwrap_or_default();
                    secrets::given(
                        vault.as_ref(),
                        &inner.secrets,
                        &secrets::Asking {
                            repository: &stored.pipeline.source.repository,
                            branch: stored.pipeline.branch.as_deref(),
                            environment: deploys::deploying(&inner.deployments, id),
                            pipeline: &stored.pipeline.plan.name,
                            job: &job,
                            approved,
                        },
                        &names,
                    )
                    .map(|(given, _)| runix_secrets::written(given.into_iter().map(|(_, v)| v.0)))
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if row.state == JobState::Running
                    && let Some(agent) = inner
                        .agents
                        .iter_mut()
                        .find(|a| Some(&a.id) == row.agent_id.as_ref())
                {
                    agent.running.push(Task {
                        pipeline: id,
                        job: index,
                    });
                    // Were it lost, its job would never be given back otherwise.
                    agent.comes_back();
                }
                // One that ended is hardly ever touched again ([`Jobs::stored`]), and written if it
                // is: what it was is not looked for.
                let saved = (!matches!(row.state, JobState::Done(_)))
                    .then(|| once::Digest::of(&row))
                    .flatten();
                let tools = inner.once.tools(std::mem::take(&mut row.tools));
                jobs.push(Job {
                    saved,
                    tools,
                    agent_id: row.agent_id,
                    agent: row.agent,
                    attempts: row.attempts,
                    saved_lines: log.len(),
                    packed_upto,
                    log,
                    waiting: row.waiting,
                    masks,
                    artifacts: row.artifacts,
                    tests: row.tests.into(),
                    coverage: row.coverage.map(Into::into),
                    findings: row.findings,
                    mutants: row.mutants,
                    outputs: row.outputs,
                    measures: row.measures,
                    cache: row.cache,
                    usage: row.usage,
                    toolchains: row.toolchains,
                    images: row.images,
                    clean: row.clean,
                    queued_at: (row.state == JobState::Queued).then(std::time::Instant::now),
                    no_room_since: None,
                    received: row.received,
                    taken: false,
                    confirms: false,
                    queued: row.queued_at.map(from_millis),
                    started: row.started_at.map(from_millis),
                    ended: row.ended_at.map(from_millis),
                    state: row.state,
                    // What was typed and not taken is lost with the server.
                    typed: Vec::new(),
                    typed_end: false,
                });
            }
            let proposal: Proposal = stored
                .pipeline
                .proposal
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            inner.pipelines.push(Pipeline {
                id,
                source: stored.pipeline.source,
                branch: stored.pipeline.branch,
                tag: stored.pipeline.tag,
                replay_of: stored.pipeline.replay_of,
                rebuild: stored.pipeline.rebuild,
                plan: inner.once.plan(Arc::new(stored.pipeline.plan)),
                approve: stored.pipeline.approve,
                paused: stored.pipeline.paused,
                held: stored.pipeline.held,
                pull_request: stored.pipeline.pull_request,
                base: proposal.base,
                target: proposal.target,
                over: proposal.over,
                changes: proposal.changes,
                untold: forge::Untold::kept(
                    stored.pipeline.untold_status,
                    stored.pipeline.untold_comment,
                ),
                asked: stored.pipeline.asked.map(Arc::new),
                fork: stored.pipeline.fork,
                status_url: stored.pipeline.status_url,
                comments_url: stored.pipeline.comments_url,
                workflow: stored.pipeline.workflow,
                // One that ended without a provenance has none: nothing is signed afterwards.
                sealed: jobs.iter().all(|j| matches!(j.state, JobState::Done(_)))
                    && (stored.pipeline.attested.is_some() || stored.pipeline.proven.is_none()),
                proven_saved: true,
                proven: stored
                    .pipeline
                    .proven
                    .and_then(|v| serde_json::from_value::<provenance::Proven>(v).ok())
                    .map(provenance::Proven::after_restart),
                attested: stored
                    .pipeline
                    .attested
                    .and_then(|v| serde_json::from_value(v).ok()),
                done: jobs.iter().all(|j| matches!(j.state, JobState::Done(_))),
                created: SystemTime::now(),
                traced: jobs.iter().all(|j| matches!(j.state, JobState::Done(_))),
                jobs: Jobs::stored(jobs),
                stored: true,
            });
        }
        read_reports(&inner.pipelines[from..]);
    }
    // Before what follows: an end decided there is news.
    let notified = notify::seed(&inner, &config.notify);
    // What a job that ended decides for those that need it, were the server killed before
    // it was written: nothing else would.
    for pipeline in inner.pipelines.iter_mut().filter(|p| !p.done) {
        settle(pipeline);
    }
    let (store, registry_files) = files(&config);
    let server = Server {
        checking: Arc::default(),
        upkeep: std::sync::Mutex::new(upkeep::known(&config.data)),
        layers: Default::default(),
        sources: Default::default(),
        registry_files,
        publishing: Mutex::default(),
        charts: Default::default(),
        vault,
        external: external::Vault::from_env(),
        schedules: std::sync::Mutex::new(schedules),
        folders: Arc::new(std::sync::Mutex::new(folders::Kept::open(
            config.data.join("folders.json"),
            store.clone(),
        ))),
        store,
        devices: devices::Devices::new(&signing, config.forge.public_url.as_deref()),
        signing,
        trust,
        reading: tokio::sync::Semaphore::new(provenance::AT_ONCE),
        notifier: runix_notifications::Notifier::new(config.notify.channels.clone()),
        notified: std::sync::Mutex::new(notified),
        notices: Default::default(),
        digests: Default::default(),
        kept_notes: Default::default(),
        told: Default::default(),
        config,
        inner: Mutex::new(inner),
        db: Some(db),
        metrics: Default::default(),
        guard,
        named: std::sync::RwLock::new(named),
        invitations: std::sync::RwLock::new(invited),
        teams: std::sync::RwLock::new(teams),
        projects: std::sync::RwLock::new(projects),
        rules: std::sync::RwLock::new(rules),
        oidc: Default::default(),
        github: Default::default(),
        idempotent: Arc::new(std::sync::Mutex::new(idempotent)),
        backups: Default::default(),
        retired,
        waits: Default::default(),
        packing: Default::default(),
    };
    // Why the jobs wait is not written down: known before anyone is told of one that does.
    server.inner.lock().await.explain();
    notify::resume(&server, states);
    Ok(routes(server))
}

/// Reads, once, what is asked of the logs of the jobs that ended, before anyone waits for
/// it, and folds their reports: on every processor, a server has those of years.
fn read_reports(pipelines: &[Pipeline]) {
    let over: Vec<&Job> = pipelines
        .iter()
        .flat_map(|p| p.jobs.iter())
        .filter(|j| matches!(j.state, JobState::Done(_)))
        .collect();
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    std::thread::scope(|scope| {
        for part in over.chunks(over.len().div_ceil(processors).max(1)) {
            scope.spawn(move || {
                for job in part {
                    if job.log.is_packed() {
                        job.log.read(job.ended.map(epoch_millis));
                    }
                    job.tests.fold();
                    job.coverage.iter().for_each(folded::Folded::fold);
                }
            });
        }
    });
}

/// How often the state is looked at only to see whether it can be ([`Inner::pulse`]).
const PULSE: Duration = Duration::from_millis(500);

/// Takes the pulse of the server, as long as it is there.
fn pulse(server: std::sync::Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        loop {
            let Some(server) = there(&server) else {
                break;
            };
            {
                let mut inner = server.inner.lock().await;
                inner.pulse(true);
                // A machine that went silent is found though nobody asks for anything:
                // its jobs are given back, and those to be told of it are.
                if inner.silent(server.config.offline_after) {
                    inner.sweep(server.config.offline_after);
                    inner.explain();
                    server.persist(&mut inner).await;
                }
            }
            drop(server);
            tokio::time::sleep(PULSE).await;
        }
    });
}

/// The server, as long as it is there and leads.
pub(crate) fn there(server: &std::sync::Weak<Server>) -> Option<Shared> {
    server.upgrade().filter(|s| !s.retired())
}

fn routes(server: Server) -> Router {
    let server = Arc::new(server);
    retention::schedule(Arc::downgrade(&server));
    recheck::schedule(Arc::downgrade(&server));
    upkeep::schedule(&server);
    backups::schedule(Arc::downgrade(&server));
    notify::schedule(Arc::downgrade(&server));
    alerts::schedule(Arc::downgrade(&server));
    cron::schedule(Arc::downgrade(&server));
    missed::schedule(Arc::downgrade(&server));
    forge::follow(Arc::downgrade(&server));
    notify::follow(Arc::downgrade(&server));
    secrets::schedule(Arc::downgrade(&server));
    pulse(Arc::downgrade(&server));
    waits::schedule(Arc::downgrade(&server));
    packing::schedule(Arc::downgrade(&server));
    folded::schedule(Arc::downgrade(&server));
    Router::new()
        .route(protocol::REGISTER, post(register))
        .route(protocol::RENEW, post(renew))
        .route(protocol::LEAVE, post(runners::leave))
        .route(protocol::SCHEDULES, get(cron::list))
        .route(protocol::HEARTBEAT, post(heartbeat))
        .route(protocol::NEXT, post(next))
        // Of agents that proved who they are. A batch of lines is cut near 1 MB, but one
        // line may be larger once written in JSON.
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/lines",
            post(lines).layer(axum::extract::DefaultBodyLimit::max(8 << 20)),
        )
        // The files of its artifacts, one by one: a site or a documentation has thousands.
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/finish",
            post(finish).layer(axum::extract::DefaultBodyLimit::max(protocol::MOST_FINISH)),
        )
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/folders",
            get(folders::find).post(folders::keep),
        )
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/folders/{sha256}",
            get(folders::file),
        )
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/source",
            get(sources::give),
        )
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/artifacts",
            get(received::list),
        )
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/artifacts/together",
            post(received::together),
        )
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/artifacts/{sha256}",
            get(received::file),
        )
        .route(
            "/api/v1/agents/jobs/{pipeline}/{job}/input",
            post(debug::take),
        )
        .route(protocol::AGENTS, get(agents))
        .route(
            "/api/v1/agents/{agent}",
            get(runners::show)
                .put(groups::set_agent)
                .delete(runners::revoke),
        )
        .route(protocol::RUNNER_GROUPS, get(groups::list))
        .route(
            "/api/v1/runner-groups/{name}",
            axum::routing::put(groups::set).delete(groups::remove),
        )
        .route("/api/v1/runner-groups/{name}/pause", post(groups::pause))
        .route("/api/v1/runner-groups/{name}/resume", post(groups::resume))
        .route("/api/v1/agents/{agent}/pause", post(runners::pause))
        .route(
            "/api/v1/agents/{agent}/quarantine",
            post(runners::quarantine),
        )
        .route("/api/v1/agents/{agent}/log", get(runners::log))
        .route("/api/v1/system/log", get(system::log))
        .route("/api/v1/agents/{agent}/resume", post(runners::resume))
        .route(protocol::PIPELINES, post(submit).get(pipelines))
        .route(protocol::ARTIFACTS, get(artifacts))
        .route(protocol::LATEST_ARTIFACT, get(latest_artifact))
        .route(protocol::LATEST_ARTIFACT_FILE, get(latest_artifact_file))
        .route(protocol::SIMULATE, post(simulate::simulate))
        .route(protocol::START, post(starts::start))
        .route("/api/v1/pipelines/{pipeline}", get(pipeline))
        .route("/api/v1/pipelines/{pipeline}/replay", post(replay::replay))
        .route("/api/v1/pipelines/{pipeline}/cancel", post(control::cancel))
        .route("/api/v1/pipelines/{pipeline}/pause", post(control::pause))
        .route("/api/v1/pipelines/{pipeline}/resume", post(control::resume))
        .route(
            "/api/v1/pipelines/{pipeline}/approve",
            post(control::approve_pipeline),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/cancel",
            post(control::cancel_one),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/approve",
            post(control::approve),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/retry",
            post(control::retry),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/compare",
            get(replay::compared),
        )
        .route("/api/v1/pipelines/{pipeline}/jobs/{job}/log", get(log))
        .route("/api/v1/pipelines/{pipeline}/log", get(pipeline_log))
        .route(
            "/api/v1/pipelines/{pipeline}/coverage",
            get(pipeline_coverage),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/history",
            get(job_history),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/diagnosis",
            get(job_diagnosis),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/debug",
            post(debug::start),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/input",
            post(debug::input),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/explain",
            post(assistant::explain),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/summary",
            post(assistant::pipeline),
        )
        .route(
            "/api/v1/releases/{version}/summary",
            post(assistant::release),
        )
        .route(protocol::WRITE, post(assistant::workflow))
        .route(
            "/pipelines/{pipeline}/jobs/{job}/explain",
            post(ui::explain),
        )
        .route("/pipelines/{pipeline}/summary", post(ui::pipeline_summary))
        .route("/releases/{version}/summary", post(ui::release_summary))
        .route(protocol::BLOBS_MISSING, post(artifacts::missing))
        .route(
            protocol::BLOBS_TOGETHER,
            post(artifacts::together).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/api/v1/agents/blobs/{sha256}",
            get(artifacts::begun)
                .put(artifacts::put)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/archive",
            get(artifacts::archive),
        )
        .route(
            "/api/v1/pipelines/{pipeline}/jobs/{job}/artifacts/{name}/{*path}",
            get(artifacts::api_download),
        )
        .route("/health", get(|| async { "ok" }))
        .route("/install", get(install::install))
        .route("/install.ps1", get(install::powershell))
        .route("/install/{program}", get(install::program))
        .route("/badge.svg", get(badge::badge))
        .route(
            protocol::FAULTS,
            get(lab::list).post(lab::inject).delete(lab::clear),
        )
        .route("/api/v1/hooks/git", post(hooks::git))
        .route(protocol::TESTS, get(tests::api))
        .route(protocol::MEASURES, get(measured::list))
        .route(protocol::ENVIRONMENTS, get(deploys::list))
        .route(
            "/api/v1/environments/{name}",
            get(deploys::get).put(deploys::set),
        )
        .route(
            "/api/v1/environments/{name}/deploy",
            post(deploys::deploy_route),
        )
        .route(
            "/api/v1/environments/{name}/{action}",
            post(deploys::action),
        )
        .route(protocol::PREVIEWS, get(deploys::previews_route))
        .route(protocol::INCIDENTS, get(deploys::incidents))
        .route(
            "/api/v1/incidents/{id}/{action}",
            post(deploys::incident_action),
        )
        .route("/api/v1/deployments/{id}", get(deploys::deployment))
        .route(
            "/api/v1/deployments/{id}/{action}",
            post(deploys::deployment_action),
        )
        .route(
            protocol::RELEASES,
            get(recheck::list).post(releases::create),
        )
        .route("/api/v1/releases/{version}", get(releases::get))
        .route(protocol::SIGNING_KEY, get(releases::signing_key))
        .route(protocol::SIGNING_KEY_PEM, get(provenance::public_key))
        .route(protocol::SIGNING_KEYS, get(keys::list))
        .route("/api/v1/signing-keys/{key}", axum::routing::put(keys::set))
        .route(
            "/api/v1/pipelines/{pipeline}/provenance",
            get(provenance::get),
        )
        .route("/api/v1/releases/{version}/SHA256SUMS", get(releases::sums))
        .route("/api/v1/releases/{version}/lineage", get(releases::lineage))
        .route(
            "/api/v1/releases/{version}/compare/{other}",
            get(releases::compare),
        )
        .route(
            "/api/v1/releases/{version}/publish",
            post(releases::publish),
        )
        .route(
            "/api/v1/releases/{version}/unpublish",
            post(releases::unpublish),
        )
        .route(protocol::SECRETS, get(secrets::list))
        .route(protocol::CACHES, get(folders::list).delete(folders::forget))
        .route(
            "/api/v1/secrets/{name}",
            axum::routing::put(secrets::set).delete(secrets::remove),
        )
        // The web interface.
        .route("/", get(ui::home))
        .route("/ui.css", get(ui::css))
        .route("/login", get(ui::login_form).post(ui::login))
        .route("/login/oidc", get(oidc::begin))
        .route("/login/oidc/callback", get(oidc::callback))
        .route("/login/github", get(github::begin))
        .route("/login/github/callback", get(github::callback))
        .route("/logout", post(ui::logout))
        .route("/pipelines/{pipeline}", get(ui::pipeline))
        .route("/pipelines/{pipeline}/replay", post(ui::replay))
        .route(
            "/pipelines/{pipeline}/cancel",
            get(ui::pipeline_cancel_sure).post(ui::pipeline_cancel),
        )
        .route("/pipelines/{pipeline}/pause", post(ui::pipeline_pause))
        .route("/pipelines/{pipeline}/resume", post(ui::pipeline_resume))
        .route("/pipelines/{pipeline}/approve", post(ui::pipeline_approve))
        .route(
            "/pipelines/{pipeline}/jobs/{job}/cancel",
            get(ui::job_cancel_sure).post(ui::job_cancel),
        )
        .route("/tests", get(ui::tests))
        .route("/measures", get(measured::page))
        .route("/start", get(startpage::form).post(startpage::start))
        .route("/write", get(writepage::form).post(writepage::write))
        .route("/analytics", get(ui::analytics))
        .route(protocol::ADVICE, get(advice::list))
        .route("/advice", get(advice::page))
        .route("/organisations", get(organisations::page))
        .route("/organisations/{name}", get(organisations::one))
        .route("/organisations/{name}/quota", post(organisations::quota))
        .route("/organisations/{name}/invite", post(organisations::invite))
        .route(
            "/organisations/{name}/members/{token}/revoke",
            post(organisations::revoke),
        )
        .route("/environments", get(ui::environments))
        .route(
            "/environments/{name}/deploy",
            get(ui::environment_deploy_sure).post(ui::environment_deploy),
        )
        .route(
            "/environments/{name}/{action}",
            get(ui::environment_turn_sure).post(ui::environment_turn),
        )
        .route("/deployments/{id}/{action}", post(ui::deployment_decide))
        .route("/incidents/{id}", get(ui::incident))
        .route("/incidents/{id}/{action}", post(ui::incident_settle))
        .route("/releases", get(ui::releases))
        .route("/releases/{version}", get(ui::release))
        .route("/releases/{version}/SHA256SUMS", get(ui::release_sums))
        .route("/releases/{version}/{action}", post(ui::release_change))
        .route("/pipelines/{pipeline}/jobs/{job}", get(ui::job))
        .route("/agents/{agent}", get(ui::agent))
        .route("/agents/{agent}/pause", post(ui::agent_pause))
        .route("/agents/{agent}/quarantine", post(ui::agent_quarantine))
        .route("/agents/{agent}/resume", post(ui::agent_resume))
        .route("/system", get(ui::system))
        .route("/notifications", get(ui::notifications))
        .route("/notifications/devices", post(devices::set))
        .route("/notifications/devices/forget", post(devices::forget))
        .route("/device.js", get(devices::script))
        .route("/worker.js", get(devices::worker))
        .route("/manifest.webmanifest", get(devices::manifest))
        .route("/icons/{name}", get(devices::icon))
        .route(protocol::NOTIFICATIONS, get(notifications))
        .route(
            "/pipelines/{pipeline}/jobs/{job}/log.txt",
            get(ui::log_text),
        )
        .route("/pipelines/{pipeline}/log.txt", get(ui::pipeline_log_text))
        .route(
            "/pipelines/{pipeline}/jobs/{job}/approve",
            post(ui::approve),
        )
        .route("/pipelines/{pipeline}/jobs/{job}/retry", post(ui::retry))
        .route(
            "/pipelines/{pipeline}/jobs/{job}/artifacts/{name}/{*path}",
            get(ui::download),
        )
        .route("/metrics", get(observe::metrics))
        .route("/api/v1/health", get(observe::health))
        .route(protocol::ALERTS, get(alerts::list))
        .route("/api/v1/alerts/{id}/acknowledge", post(alerts::acknowledge))
        .route("/alerts", get(ui::alerts))
        .route("/alerts/{id}/acknowledge", post(ui::alert_acknowledge))
        .route(protocol::AUDIT, get(guard::trail))
        .route(protocol::WHOAMI, get(access::whoami))
        .route(protocol::TOKENS, get(access::list).post(access::create))
        .route(protocol::TEAMS, get(teams::list))
        .route(protocol::EVENTS, get(events::events))
        .route(protocol::OPENAPI, get(openapi::serve))
        .route(
            protocol::PROJECTS,
            get(projects::list).post(projects::create),
        )
        .route(
            "/api/v1/projects/{*name}",
            axum::routing::delete(projects::remove),
        )
        .route(protocol::ORGANISATIONS, get(organisations::list))
        .route(protocol::POLICIES, get(policies::list).put(policies::set))
        .route(
            "/api/v1/organisations/{name}/quota",
            axum::routing::put(organisations::set_quota),
        )
        .route(
            "/api/v1/organisations/{name}/members",
            get(organisations::members),
        )
        .route(
            "/api/v1/teams/{name}",
            axum::routing::put(teams::set).delete(teams::remove),
        )
        .route(
            protocol::INVITATIONS,
            get(invitations::list).post(invitations::create),
        )
        .route(protocol::ACCEPT, post(invitations::accept))
        .route(
            "/api/v1/invitations/{id}",
            axum::routing::delete(invitations::revoke),
        )
        .route(
            "/api/v1/tokens/{name}",
            axum::routing::delete(access::revoke),
        )
        .route("/registry/cargo/index/config.json", get(registry::config))
        .route("/registry/cargo/index/{*path}", get(registry::index))
        .route("/registry/cargo/api/v1/crates", get(registry::search))
        .route(
            "/registry/cargo/api/v1/crates/new",
            axum::routing::put(registry::publish).layer(axum::extract::DefaultBodyLimit::max(
                runix_registry::cargo::MAX_CRATE + 2 * 1024 * 1024,
            )),
        )
        .route(
            "/registry/cargo/api/v1/crates/{name}/{version}/download",
            get(registry::download),
        )
        .route(
            "/registry/cargo/api/v1/crates/{name}/{version}/yank",
            axum::routing::delete(registry::yank),
        )
        .route(
            "/registry/cargo/api/v1/crates/{name}/{version}/unyank",
            axum::routing::put(registry::unyank),
        )
        .route(
            "/registry/npm/{*rest}",
            get(npm::any).put(npm::any).delete(npm::any).layer(
                axum::extract::DefaultBodyLimit::max(
                    runix_registry::npm::MAX_TARBALL * 4 / 3 + 1024 * 1024,
                ),
            ),
        )
        .route("/registry/releases/", get(deliverables::list))
        .route(
            "/registry/releases/{version}/{*file}",
            get(deliverables::any)
                .head(deliverables::any)
                .put(deliverables::any)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/registry/maven/{*path}",
            get(maven::any)
                .head(maven::any)
                .put(maven::any)
                .delete(maven::any)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/registry/generic/", get(generic::list))
        .route(
            "/registry/generic/{*rest}",
            get(generic::any)
                .head(generic::any)
                .put(generic::any)
                .delete(generic::any)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/registry/rubygems/names", get(rubygems::names))
        .route("/registry/rubygems/versions", get(rubygems::versions))
        .route("/registry/rubygems/info/{name}", get(rubygems::info))
        .route(
            "/registry/rubygems/quick/Marshal.4.8/{file}",
            get(rubygems::quick),
        )
        .route("/registry/rubygems/gems/{file}", get(rubygems::download))
        .route(
            "/registry/rubygems/api/v1/gems",
            axum::routing::post(rubygems::push).layer(axum::extract::DefaultBodyLimit::max(
                runix_registry::rubygems::MAX_FILE as usize,
            )),
        )
        .route("/registry/helm/{*path}", get(helm::any))
        .route("/registry/nuget/index.json", get(nuget::index))
        .route(
            "/registry/nuget/v3-flatcontainer/{id}/index.json",
            get(nuget::versions),
        )
        .route(
            "/registry/nuget/v3-flatcontainer/{id}/{version}/{file}",
            get(nuget::content),
        )
        .route(
            "/registry/nuget/registration/{id}/{file}",
            get(nuget::registration),
        )
        .route("/registry/nuget/query", get(nuget::search))
        .route("/registry/nuget/autocomplete", get(nuget::complete))
        .route(
            "/registry/nuget/package/",
            axum::routing::put(nuget::push).layer(axum::extract::DefaultBodyLimit::max(
                runix_registry::nuget::MAX_FILE + 1024 * 1024,
            )),
        )
        .route(
            "/registry/nuget/package/{id}/{version}",
            axum::routing::delete(nuget::listed).post(nuget::listed),
        )
        .route("/registry/pypi/simple/", get(pypi::index))
        .route("/registry/pypi/simple/{project}/", get(pypi::project))
        .route("/registry/pypi/files/{filename}", get(pypi::file))
        .route(
            "/registry/pypi/legacy/",
            axum::routing::post(pypi::upload).layer(axum::extract::DefaultBodyLimit::max(
                runix_registry::pypi::MAX_FILE + 1024 * 1024,
            )),
        )
        .route(
            "/v2/",
            get(oci::base).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/v2/{*rest}",
            get(oci::any)
                .post(oci::any)
                .put(oci::any)
                .patch(oci::any)
                .delete(oci::any)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(protocol::COLLECT, post(retention::collect_now))
        .route(protocol::ARTIFACTS_CHECK, get(upkeep::check))
        .route(protocol::ARTIFACTS_REPAIR, post(upkeep::repair))
        // Innermost: a key gives an answer again only to who may ask.
        .route_layer(axum::middleware::from_fn_with_state(
            server.clone(),
            idempotency::replay,
        ))
        // Every route is declared above: one declared below would be held to no
        // permission.
        .route_layer(axum::middleware::from_fn_with_state(
            server.clone(),
            access::check,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            server.clone(),
            guard::audit,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            server.clone(),
            observe::measure,
        ))
        .layer(axum::middleware::from_fn_with_state(
            server.clone(),
            lab::disturbed,
        ))
        .layer(axum::middleware::from_fn_with_state(
            server.clone(),
            guard::limit,
        ))
        .layer(axum::middleware::from_fn(ranges::served))
        .layer(axum::middleware::from_fn_with_state(
            server.config.policy.proxies.clone(),
            proxies::seen_through,
        ))
        .layer(axum::middleware::from_fn(tls::untrusted))
        .with_state(server)
}

/// Serves the API on `listener` until Ctrl-C.
pub async fn serve(listener: tokio::net::TcpListener, app: Router) -> std::io::Result<()> {
    // What is sent goes at once: a file or a log comes in several parts, and each answer
    // would wait 40 ms for the network otherwise.
    let listener = axum::serve::ListenerExt::tap_io(listener, |stream| {
        let _ = stream.set_nodelay(true);
    });
    // With the address of each client, for the limits and the audit trail.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
        waits::stop();
    })
    .await
}

/// Listens on `address` and serves the API until Ctrl-C, on a runtime of its own,
/// with the database at `database` if one is given. `ready` receives the address
/// actually bound (useful with port 0).
pub fn run(
    address: &str,
    config: Config,
    database: Option<&str>,
    node: Option<Node>,
    ready: impl FnOnce(std::net::SocketAddr),
) -> std::io::Result<()> {
    run_with(address, config, database, node, None, ready)
}

/// [`run`], over HTTPS when `tls` says so (and mutual TLS for the agents when it names
/// their authority).
pub fn run_with(
    address: &str,
    config: Config,
    database: Option<&str>,
    node: Option<Node>,
    tls: Option<tls::Tls>,
    ready: impl FnOnce(std::net::SocketAddr),
) -> std::io::Result<()> {
    // What is wrong with its files is said before anything starts.
    if let Some(tls) = &tls {
        tls::server_config(tls)?;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let app = match (database, node) {
            (Some(url), Some(node)) => cluster::node(config, url, node)
                .await
                .map_err(|e| std::io::Error::other(format!("database: {e}")))?,
            (None, Some(_)) => {
                return Err(std::io::Error::other(
                    "a node of a cluster needs a database",
                ));
            }
            (Some(url), None) => {
                let db = Db::connect(url)
                    .await
                    .map_err(|e| std::io::Error::other(format!("database: {e}")))?;
                open(config, db)
                    .await
                    .map_err(|e| std::io::Error::other(format!("database: {e}")))?
            }
            (None, None) => router(config),
        };
        let listener = tokio::net::TcpListener::bind(address).await?;
        ready(listener.local_addr()?);
        match &tls {
            Some(tls) => tls::serve(listener, app, tls).await,
            None => serve(listener, app).await,
        }
    })
}

fn hash(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

/// The same bytes, compared in a time that does not depend on where they differ.
fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The token of a request: `Authorization: Bearer TOKEN`; the token alone, as Cargo
/// sends it to a registry; or the password of `Basic` credentials, as Docker sends them
/// to a container registry (whatever the user name).
fn bearer(headers: &HeaderMap) -> Option<std::borrow::Cow<'_, str>> {
    use base64::Engine;
    // `dotnet nuget push` sends its API key, and what it reads the source with beside it.
    if let Some(key) = headers.get("x-nuget-apikey") {
        return key.to_str().ok().map(Into::into);
    }
    let value = headers.get("authorization")?.to_str().ok()?;
    if let Some(token) = value.strip_prefix("Bearer ") {
        return Some(token.into());
    }
    if let Some(encoded) = value.strip_prefix("Basic ") {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .ok()?;
        let text = String::from_utf8(decoded).ok()?;
        let (_, password) = text.split_once(':')?;
        return (!password.is_empty()).then(|| password.to_owned().into());
    }
    (!value.is_empty() && !value.contains(' ')).then_some(value.into())
}

/// A request refused, with its status and why.
pub(crate) struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

fn refuse(code: StatusCode, message: impl Into<String>) -> Refusal {
    Refusal(code, message.into())
}

impl Config {
    /// Whether it is, by its SHA-256, one of the tokens the server starts with.
    fn starts_with(&self, given: &[u8; 32]) -> bool {
        self.tokens
            .iter()
            .any(|t| !t.is_empty() && same(&hash(t), given))
    }
}

impl Server {
    fn token_ok(&self, token: &str) -> bool {
        self.identity(token).is_some()
    }

    /// Who a token is: an owner for the tokens the server started with, the name and
    /// role of a named token that is neither revoked nor expired, or nobody.
    fn identity(&self, token: &str) -> Option<runix_auth::Identity> {
        self.holder(&hash(token))
    }

    /// Who holds the token of that SHA-256, as [`Server::identity`] says.
    fn holder(&self, given: &[u8; 32]) -> Option<runix_auth::Identity> {
        if self.config.starts_with(given) {
            return Some(runix_auth::Identity::server());
        }
        let named = self.named.read().ok()?;
        access::holder(&named, &self.teams.read().ok()?, given)
    }

    /// The role of a named token and the projects it holds for: those of its team, whatever
    /// they are now; none when its team no longer exists.
    pub(crate) fn held(
        &self,
        info: &runix_auth::TokenInfo,
    ) -> Option<(runix_auth::Role, Vec<String>)> {
        access::held(&self.teams.read().ok()?, info)
    }

    /// A person or a tool with a token of the server.
    fn user(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        match bearer(headers) {
            Some(token) if self.token_ok(&token) => Ok(()),
            _ => Err(refuse(
                StatusCode::UNAUTHORIZED,
                "a token of the server is needed",
            )),
        }
    }

    /// Writes what changed to the database. What fails stays to write, and is tried
    /// again at the next request.
    /// Times the jobs, and sends the trace of every pipeline that ended.
    fn trace(&self, inner: &mut Inner) {
        forge::heed(self, inner);
        let now = SystemTime::now();
        let mut ended = Vec::new();
        let mut told = Vec::new();
        for pipeline in inner.pipelines.iter_mut().filter(|p| !p.traced) {
            // Those that began or ended since the last time are among them.
            for index in pipeline.jobs.touched() {
                let job = &mut pipeline.jobs[index];
                match job.state {
                    JobState::Running if job.started.is_none() => job.started = Some(now),
                    JobState::Done(_) if job.ended.is_none() => job.ended = Some(now),
                    _ => {}
                }
            }
            if !pipeline.done {
                continue;
            }
            pipeline.traced = true;
            if pipeline.pull_request.is_some() {
                ended.push(pipeline.id);
            }
            // Told to the forge, below, until it takes it.
            if self.config.forge.token.is_some()
                && (pipeline.status_url.is_some() || pipeline.comments_url.is_some())
            {
                pipeline.untold.ends(
                    pipeline.status_url.is_some(),
                    pipeline.comments_url.is_some(),
                );
                told.push(pipeline.id);
            }
            let Some(endpoint) = &self.config.otlp else {
                continue;
            };
            let url = telemetry::traces_url(endpoint);
            let trace = telemetry::trace(pipeline, now);
            let server = Arc::downgrade(&self.metrics);
            let id = pipeline.id;
            std::thread::spawn(move || {
                let result = telemetry::export(&url, &trace);
                if let Err(e) = &result {
                    tracing::warn!("trace of pipeline #{id} not sent to {url}: {e}");
                }
                if let Some(metrics) = server.upgrade()
                    && let Ok(mut m) = metrics.lock()
                {
                    *m.traces
                        .entry(if result.is_ok() { "sent" } else { "failed" })
                        .or_default() += 1;
                }
            });
        }
        for id in told {
            forge::tell(self, inner, id);
        }
        // A pull request whose pipeline passed: its previews.
        for id in ended {
            deploys::previews_for(inner, id);
        }
        for id in inner.previews.news() {
            forge::tell_preview(self, inner, id);
        }
    }

    /// The security policies, as they are now.
    fn rules(&self) -> policies::Rules {
        self.rules
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| policies::Rules::of(&self.config.policy))
    }

    async fn persist(&self, inner: &mut Inner) {
        inner.news = true;
        self.persist_quietly(inner).await;
    }

    /// [`Server::persist`], after what puts no job in the queue and frees no place: the
    /// agents that wait are not looked at for it, unless something else did since.
    async fn persist_quietly(&self, inner: &mut Inner) {
        self.trace(inner);
        provenance::attest(self, inner);
        if std::mem::take(&mut inner.news) {
            self.waits.look();
        }
        notify::notify(self, inner);
        let Some(db) = &self.db else {
            return self.pack_ended(inner);
        };
        let failed = self.write(db, inner).await;
        // Kept or not: they are told. (By the node that leads now, else.)
        if !self.retired() {
            self.notifier.go();
        }
        // The database is away: what comes next is not kept either, and is not said to be.
        inner.unwritten = failed.as_ref().is_some_and(runix_db::away) || self.retired();
        if let Some(e) = failed {
            tracing::error!("database write failed, retried at the next request: {e}");
        }
    }

    /// Without a database: nothing is to be written, and the logs of the jobs that ended
    /// are kept compressed all the same.
    fn pack_ended(&self, inner: &mut Inner) {
        for pipeline in &mut inner.pipelines {
            if pipeline.jobs.touched == Touched::none() {
                continue;
            }
            for index in pipeline.jobs.touched() {
                let job = &mut pipeline.jobs.list[index];
                job.saved_lines = job.log.len();
                self.packing.ask(job.to_pack().then_some(Task {
                    pipeline: pipeline.id,
                    job: index,
                }));
            }
            pipeline.jobs.touched = Touched::none();
        }
    }

    /// Brings from the database the log of a job, for nobody to wait for that once the
    /// server is locked.
    async fn bring_log(&self, id: u64, job: usize) {
        let away = {
            let mut inner = self.inner.lock().await;
            let p = inner.pipeline(id);
            p.and_then(|p| p.jobs.get(job)?.log.away())
        };
        if let Some(log) = away {
            log.bring().await;
        }
    }

    /// Where the database has the log of a job.
    fn place(&self, pipeline: u64, job: usize) -> Option<joblog::Place> {
        let db = self.db.clone()?;
        Some(joblog::Place { db, pipeline, job })
    }

    /// Whether what memory says of a job is kept: written to the database, when there is
    /// one that answers. An agent told that its report was received forgets it.
    fn kept(&self, inner: &Inner, task: Task) -> bool {
        if self.db.is_none() || !(inner.unwritten || self.retired()) {
            return true;
        }
        inner
            .pipelines
            .iter()
            .find(|p| p.id == task.pipeline)
            .and_then(|p| p.jobs.get(task.job))
            .is_some_and(|j| {
                j.saved_lines == j.log.len()
                    && j.saved.is_some()
                    && j.saved == once::Digest::of(&j.row())
            })
    }

    /// Another node may lead: this state is of the past, nothing of it is written, and
    /// what it still had open ends.
    fn retired(&self) -> bool {
        self.retired.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Writes what changed; what the last write that failed said. The first one the
    /// database does not answer ends it: the others would wait as long, one by one, and
    /// every request with them.
    async fn write(&self, db: &Db, inner: &mut Inner) -> Option<runix_db::Error> {
        let mut failed = None;
        for agent in &mut inner.agents {
            if self.retired() || failed.as_ref().is_some_and(runix_db::away) {
                return failed;
            }
            if !agent.stored {
                match db.save_agent(&agent.row()).await {
                    Ok(()) => agent.stored = true,
                    Err(e) => failed = Some(e),
                }
            }
        }
        // Before the deployments: one that ended is never taken for one that was told.
        if let Some(ids) = inner.previews.unsaved()
            && !failed.as_ref().is_some_and(runix_db::away)
        {
            match db.save_state(forge::PREVIEWS, &ids.clone().into()).await {
                Ok(()) => inner.previews.saved(ids),
                Err(e) => failed = Some(e),
            }
        }
        // Before what they tell of: what the database has of an event is never news again.
        // At once: one on its way is always known as told.
        let notes = notify::unsaved(self);
        if !notes.is_empty() {
            if self.retired() || failed.as_ref().is_some_and(runix_db::away) {
                return failed;
            }
            let states: Vec<_> = notes
                .iter()
                .map(|(name, value, _)| (*name, value))
                .collect();
            match db.save_states(&states).await {
                Ok(()) => {
                    if let Ok(mut kept) = self.kept_notes.lock() {
                        for (_, _, part) in notes {
                            kept.has(part);
                        }
                    }
                    self.notifier.go();
                }
                Err(e) => failed = Some(e),
            }
        }
        if let Some((devices, number)) = self.devices.unsaved()
            && !self.retired()
            && !failed.as_ref().is_some_and(runix_db::away)
        {
            match db.save_state(devices::DEVICES, &devices).await {
                Ok(()) => self.devices.saved(number),
                Err(e) => failed = Some(e),
            }
        }
        // Those the database does not have: a deployment is written with its pipeline.
        let mut missing = std::collections::HashSet::new();
        if inner.deploys_changed {
            missing.extend(inner.pipelines.iter().filter(|p| !p.stored).map(|p| p.id));
        }
        for pipeline in &mut inner.pipelines {
            if self.retired() || failed.as_ref().is_some_and(runix_db::away) {
                return failed;
            }
            // Written as it is: nothing to look for, however many there are.
            if pipeline.stored
                && pipeline.proven_saved
                && !pipeline.untold.unsaved()
                && pipeline.jobs.touched == Touched::none()
            {
                continue;
            }
            let mut whole = true;
            if !pipeline.stored {
                let rows: Vec<JobRow> = pipeline.jobs.iter().map(Job::row).collect();
                let row = pipeline.row();
                let deploys = inner.deploys_changed
                    && (inner.deployments.iter().rev()).any(|d| d.pipeline == Some(pipeline.id));
                missing.remove(&pipeline.id);
                let new = deploys.then(|| {
                    deploys::Unwritten::of(
                        &inner.deploys_written,
                        &inner.environments,
                        &inner.deployments,
                        &inner.incidents,
                        &inner.deploys_asked,
                        &missing,
                    )
                });
                let added = match new {
                    Some(new) => match db.add_deploying(&row, &rows, &new.journal).await {
                        Ok(()) => {
                            new.wrote(&mut inner.deploys_written);
                            Ok(())
                        }
                        Err(e) if runix_db::away(&e) => Err(e),
                        // Something of the journal is refused as it is: not the pipeline.
                        Err(_) => db.add_pipeline(&row, &rows).await,
                    },
                    None => db.add_pipeline(&row, &rows).await,
                };
                match added {
                    Ok(()) => {
                        pipeline.stored = true;
                        pipeline.proven_saved = true;
                        pipeline.untold.saved();
                        for (job, row) in pipeline.jobs.list.iter_mut().zip(rows) {
                            job.saved = once::Digest::of(&row);
                        }
                    }
                    Err(e) => {
                        missing.insert(pipeline.id);
                        failed = Some(e);
                        continue;
                    }
                }
            }
            // The jobs that changed, and their lines: all written, or none.
            let touched = pipeline.jobs.touched();
            let mut digests = std::collections::HashMap::new();
            let rows: Vec<(usize, Option<JobRow>)> = touched
                .iter()
                .filter_map(|&index| {
                    let job = &pipeline.jobs[index];
                    let now = job.row();
                    let digest = once::Digest::of(&now);
                    let row = (digest.is_none() || job.saved != digest).then_some(now);
                    if row.is_some() {
                        digests.insert(index, digest);
                    }
                    (row.is_some() || job.log.len() > job.saved_lines).then_some((index, row))
                })
                .collect();
            let changes: Vec<runix_db::JobChange> = rows
                .into_iter()
                .map(|(index, row)| {
                    let job = &pipeline.jobs[index];
                    runix_db::JobChange {
                        index,
                        id: &pipeline.plan.jobs[index].id,
                        row,
                        first: job.saved_lines,
                        lines: job.log.unwritten(job.saved_lines),
                    }
                })
                .collect();
            if !pipeline.proven_saved {
                match db
                    .save_provenance(
                        pipeline.id,
                        pipeline.proven_row().as_ref(),
                        pipeline.attested_row().as_ref(),
                    )
                    .await
                {
                    Ok(()) => pipeline.proven_saved = true,
                    Err(e) if runix_db::away(&e) => return Some(e),
                    Err(e) => failed = Some(e),
                }
            }
            // Before the end of its jobs: one that ended is never taken for one that was told.
            if pipeline.untold.unsaved() {
                let (status, comment) = (pipeline.untold.status(), pipeline.untold.comment());
                match db.set_untold(pipeline.id, status, comment).await {
                    Ok(()) => pipeline.untold.saved(),
                    Err(e) if runix_db::away(&e) => return Some(e),
                    Err(e) => failed = Some(e),
                }
            }
            let mut written = Vec::new();
            if !changes.is_empty() {
                match db.save_jobs(pipeline.id, &changes).await {
                    Ok(()) => written = changes.iter().map(|c| c.index).collect(),
                    Err(e) if runix_db::away(&e) => {
                        failed = Some(e);
                        break;
                    }
                    // One of them is refused as it is: the others are written without it.
                    Err(_) => {
                        for change in changes {
                            match db
                                .save_jobs(pipeline.id, std::slice::from_ref(&change))
                                .await
                            {
                                Ok(()) => written.push(change.index),
                                Err(e) => (failed, whole) = (Some(e), false),
                            }
                        }
                    }
                }
            }
            for index in written {
                let job = &mut pipeline.jobs.list[index];
                if let Some(&digest) = digests.get(&index) {
                    job.saved = digest;
                }
                job.saved_lines = job.log.len();
            }
            // The log of a job that ended, its lines all written, is kept compressed.
            self.packing.ask(touched.into_iter().filter_map(|job| {
                pipeline.jobs[job].to_pack().then_some(Task {
                    pipeline: pipeline.id,
                    job,
                })
            }));
            // What failed is looked for, and tried again.
            if whole {
                pipeline.jobs.touched = Touched::none();
            }
        }
        if inner.deploys_changed && !failed.as_ref().is_some_and(runix_db::away) {
            let new = deploys::Unwritten::of(
                &inner.deploys_written,
                &inner.environments,
                &inner.deployments,
                &inner.incidents,
                &inner.deploys_asked,
                &missing,
            );
            let mut ok = !new.waits;
            match db.save_journal(&new.journal).await {
                Ok(()) => new.wrote(&mut inner.deploys_written),
                Err(e) if runix_db::away(&e) => (failed, ok) = (Some(e), false),
                Err(_) => {
                    for one in new.apart() {
                        match db.save_journal(&one.journal).await {
                            Ok(()) => one.wrote(&mut inner.deploys_written),
                            Err(e) => (failed, ok) = (Some(e), false),
                        }
                    }
                }
            }
            inner.deploys_changed = !ok;
        }
        if !inner.alerts_changed.is_empty() && !failed.as_ref().is_some_and(runix_db::away) {
            let forgotten = inner
                .alerts
                .back()
                .and_then(|a| a.id)
                .map_or(0, |last| last.saturating_sub(alerts::KEPT));
            for a in &inner.alerts {
                let Some(id) = a.id.filter(|id| inner.alerts_changed.contains(id)) else {
                    continue;
                };
                match db.save_alert(id, a, forgotten).await {
                    Ok(()) => {
                        inner.alerts_changed.remove(&id);
                    }
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
        }
        failed
    }
}

impl Inner {
    /// The agent of that secret (its SHA-256), the one it renewed included.
    fn holding(&self, secret: &[u8; 32]) -> Option<usize> {
        self.agents
            .iter()
            .position(|a| same(&a.secret, secret) || a.previous.is_some_and(|p| same(&p, secret)))
    }

    /// The agent revoked that had that secret.
    fn revoked_with(&self, secret: &[u8; 32]) -> Option<&Revoked> {
        self.revoked
            .iter()
            .find(|r| same(&r.secret, secret) || r.previous.is_some_and(|p| same(&p, secret)))
    }

    /// The agent is heard from now.
    fn heard_from(&mut self, i: usize) {
        // A machine cut off by a fault of the lab: nothing it says is heard.
        if self.unheard(i) {
            return;
        }
        let agent = &mut self.agents[i];
        agent.last_seen = Instant::now();
        self.news |= !agent.online;
        if !agent.online {
            agent.note("back online");
        }
        agent.comes_back();
    }

    /// The id of the agent that sent the request.
    fn agent_id(&mut self, headers: &HeaderMap) -> Result<String, Refusal> {
        let me = self.agent(headers)?;
        Ok(self.agents[me].id.clone())
    }

    /// The agent that sent the request; it is seen now.
    fn agent(&mut self, headers: &HeaderMap) -> Result<usize, Refusal> {
        let secret = bearer(headers).map(|s| hash(&s));
        let found = secret.and_then(|s| self.holding(&s));
        match found {
            // Bound to a certificate: it comes with that one, or not at all (its secret
            // alone, taken, is not enough).
            Some(i)
                if self.agents[i].certificate.is_some()
                    && self.agents[i].certificate != tls::certificate(headers) =>
            {
                Err(refuse(
                    StatusCode::FORBIDDEN,
                    format!(
                        "the agent {} {}: this request comes with another, or none",
                        self.agents[i].name,
                        protocol::BOUND
                    ),
                ))
            }
            Some(i) => {
                // It uses the secret it renewed to: the one before is refused from now on.
                if let Some(s) = secret
                    && self.agents[i].previous.is_some()
                    && same(&self.agents[i].secret, &s)
                {
                    self.agents[i].previous = None;
                    self.agents[i].stored = false;
                }
                self.heard_from(i);
                Ok(i)
            }
            // Revoked: told so, and it stops (it does not register again).
            None => match secret.and_then(|s| self.revoked_with(&s)) {
                Some(r) if r.left => Err(refuse(
                    StatusCode::FORBIDDEN,
                    format!(
                        "the agent {} left once it ran its job (ephemeral): its secret is refused",
                        r.name
                    ),
                )),
                Some(r) => Err(refuse(
                    StatusCode::FORBIDDEN,
                    format!("the agent {} is revoked", r.name),
                )),
                None => Err(refuse(StatusCode::UNAUTHORIZED, "unknown agent")),
            },
        }
    }

    fn pipeline(&mut self, id: u64) -> Option<&mut Pipeline> {
        self.pipelines.iter_mut().find(|p| p.id == id)
    }

    /// Agents that stopped answering are lost: their jobs go back to the queue when
    /// their retry allows it, and fail otherwise.
    /// The time the server itself could not be asked (a database that does not answer, a
    /// machine that slept) is not a silence of its agents, whose heartbeats waited: it is
    /// taken off. `beats`: from now on, its pulse is taken every [`PULSE`].
    fn pulse(&mut self, beats: bool) {
        let now = Instant::now();
        let Some(last) = self.pulse.replace(now) else {
            if !beats {
                self.pulse = None;
            }
            return;
        };
        let late = now.duration_since(last);
        if late > 4 * PULSE {
            for agent in self.agents.iter_mut().filter(|a| a.online) {
                agent.last_seen = (agent.last_seen + late).min(now);
            }
        }
    }

    /// Whether an agent taken to be online was not heard from for that long.
    fn silent(&self, offline_after: Duration) -> bool {
        let now = Instant::now();
        self.agents
            .iter()
            .any(|a| a.online && now.duration_since(a.last_seen) > offline_after)
    }

    fn sweep(&mut self, offline_after: Duration) {
        self.pulse(false);
        let now = Instant::now();
        let mut lost = Vec::new();
        for agent in &mut self.agents {
            if agent.online && now.duration_since(agent.last_seen) > offline_after {
                agent.online = false;
                self.news = true;
                // Online until it was last heard from.
                let silent = u64::try_from(now.duration_since(agent.last_seen).as_millis())
                    .unwrap_or(u64::MAX);
                agent.gone(epoch_millis(SystemTime::now()).saturating_sub(silent));
                let running = agent.running.len();
                agent.note(format!(
                    "offline: not heard from for {} s{}",
                    now.duration_since(agent.last_seen).as_secs(),
                    match running {
                        0 => String::new(),
                        1 => ", its job given back".to_owned(),
                        n => format!(", its {n} jobs given back"),
                    }
                ));
                for task in agent.running.drain(..) {
                    lost.push((task, agent.name.clone()));
                }
            }
        }
        for (task, name) in lost {
            let confirms = self
                .pipeline(task.pipeline)
                .is_some_and(|p| p.jobs[task.job].confirms);
            if confirms
                && self.never_started(
                    task,
                    format!(
                        "agent {name} was gone before it started it: the job goes back to the queue"
                    ),
                )
            {
                continue;
            }
            self.give_back(task, &format!("agent {name} stopped answering"));
        }
        // The reasons jobs wait are said where they are read (explain): not here, at
        // every request of every agent, where they would cost the most.
        deploys::progress(self);
    }

    /// A job its agent lost (`why`): back in the queue when its retry policy allows it
    /// (`runner_lost`), or unavailable.
    fn give_back(&mut self, task: Task, why: &str) {
        let Some(pipeline) = self.pipeline(task.pipeline) else {
            return;
        };
        let planned = &pipeline.plan.jobs[task.job];
        let job = &mut pipeline.jobs[task.job];
        if job.state != JobState::Running {
            return;
        }
        let again = planned.retry.as_ref().is_some_and(|r| {
            (r.on.is_empty() || r.on.contains(&RetryReason::RunnerLost)) && job.attempts <= r.max
        });
        let text = if again {
            job.state = JobState::Queued;
            job.agent = None;
            job.agent_id = None;
            job.queued_at = Some(std::time::Instant::now());
            job.queued = Some(SystemTime::now());
            job.started = None;
            format!("{why}: the job goes back to the queue")
        } else {
            job.state = JobState::Done(Status::Unavailable(why.to_owned()));
            why.to_owned()
        };
        job.log.push(Line {
            stream: Stream::Runix,
            text,
            at: None,
        });
        settle(pipeline);
    }

    /// The jobs given to agent `me` that its heartbeat does not list (`running`): after
    /// [`ORPHAN_AFTER`] heartbeats in a row, orphans, given back; at once when it has just
    /// started again (`restarted`), as nothing of before runs any more.
    fn orphans(&mut self, me: usize, running: &[Task], restarted: bool) {
        let agent = &mut self.agents[me];
        let given = agent.running.clone();
        agent.unseen.retain(|task, _| given.contains(task));
        let mut orphans = Vec::new();
        for task in given {
            if running.contains(&task) {
                agent.unseen.remove(&task);
                continue;
            }
            let count = agent.unseen.entry(task).or_insert(0);
            *count += 1;
            if restarted || *count >= ORPHAN_AFTER {
                agent.unseen.remove(&task);
                agent.running.retain(|t| *t != task);
                orphans.push(task);
            }
        }
        if orphans.is_empty() {
            return;
        }
        self.news = true;
        let agent = &mut self.agents[me];
        let name = agent.name.clone();
        agent.note(format!(
            "{} job(s) it no longer runs (it restarted, or lost them): given back",
            orphans.len()
        ));
        for task in orphans {
            if self.never_started(
                task,
                format!("agent {name} never started it: the job goes back to the queue"),
            ) {
                continue;
            }
            self.give_back(
                task,
                &format!("agent {name} no longer runs it (it restarted, or lost it)"),
            );
        }
    }

    /// The jobs agent `me` was stopped in the middle of, by who looks after its machine:
    /// given back at once, not once it was not heard from for long. `why`: what became of
    /// it (`was stopped`).
    fn given_back(&mut self, me: usize, tasks: &[Task], why: &str) {
        let name = self.agents[me].name.clone();
        for &task in tasks {
            let before = self.agents[me].running.len();
            self.agents[me].running.retain(|t| *t != task);
            if self.agents[me].running.len() == before {
                continue;
            }
            self.news = true;
            self.agents[me].unseen.remove(&task);
            let early = format!("agent {name} {why} before it started it");
            if !self.never_started(task, format!("{early}: the job goes back to the queue")) {
                self.give_back(task, &format!("agent {name} {why}"));
            }
        }
    }

    /// Says, for every job ready to run, why no agent has it yet: every compatible
    /// machine is busy, or no machine can run it, and why, machine by machine.
    fn explain(&mut self) {
        self.explain_from(0);
    }

    /// [`Inner::explain`], for the pipelines from `first` on (a new pipeline is
    /// explained alone). A need is placed once: the jobs alike share its answer.
    fn explain_from(&mut self, first: usize) {
        let sidelined: Vec<bool> = (0..self.agents.len()).map(|i| self.sidelined(i)).collect();
        let running = running_by_organisation(&self.pipelines);
        let held = turns::held(&self.pipelines, &self.agents);
        let taken = room::taken(&self.agents, &self.pipelines);
        let claims = room::claims(self, &sidelined, &taken, &running);
        let slots = |simulated: bool| -> (Vec<Slot>, Vec<&Agent>) {
            self.agents
                .iter()
                .enumerate()
                .filter(|(_, a)| is_simulated(a) == simulated)
                .map(|(i, a)| (a.slot(sidelined[i], taken[i]), a))
                .unzip()
        };
        let (real, simulated) = (slots(false), slots(true));
        // With a machine reserved to some organisations or projects, a need is placed
        // once for each project.
        let reserved = self.agents.iter().any(Agent::restricted);
        type Placed = (bool, Need, String, usize, (Placement, bool));
        let mut placed: Vec<Placed> = Vec::new();
        for pipeline in self.pipelines.iter_mut().skip(first) {
            if pipeline.done {
                continue;
            }
            let organisation = if reserved {
                runix_auth::project_of(&pipeline.source.repository)
            } else {
                String::new()
            };
            let why = match (pipeline.paused, pipeline.held) {
                (true, true) => Some(HELD),
                (true, false) => Some("the pipeline is paused"),
                (false, _) => held.get(&pipeline.id).map(String::as_str),
            };
            if let Some(why) = why {
                for i in 0..pipeline.jobs.len() {
                    if ready(pipeline, i) {
                        pipeline.jobs.waits(i, Some(why.into()));
                        pipeline.jobs.list[i].no_room_since = None;
                    }
                }
                continue;
            }
            let order = pipeline.plan.in_order();
            let mut changed = true;
            while changed {
                changed = false;
                for &i in &order {
                    if !ready(pipeline, i) {
                        continue;
                    }
                    let planned = &pipeline.plan.jobs[i];
                    let simulation = planned.execution == Execution::Simulated;
                    // A real job waits while its organisation runs as many as it may.
                    if !simulation
                        && let Some(why) =
                            over_quota(&self.quotas, &running, &pipeline.source.repository)
                    {
                        pipeline.jobs.waits(i, Some(why));
                        continue;
                    }
                    let need = Need::cloned(planned);
                    let task = Task {
                        pipeline: pipeline.id,
                        job: i,
                    };
                    let before = room::before(&claims, task, pipeline.plan.priority);
                    let machines = if simulation { &simulated } else { &real };
                    let picked = rebuild::chosen(pipeline, i, &need, &machines.0, &machines.1);
                    if let Some((slots, agents, why)) = picked {
                        let (placement, _) =
                            place_for(&need, &slots, &agents, &organisation, before);
                        pipeline.jobs.waits_for_room(i, &placement);
                        let why = match placement {
                            Placement::On(_) => None,
                            Placement::Wait(reason) | Placement::NoRoom(reason) => {
                                Some(format!("{why}; {reason}"))
                            }
                            Placement::Nowhere(reasons) => {
                                Some(format!("{why}; {}", reasons.join("; ")))
                            }
                        };
                        pipeline.jobs.waits(i, why);
                        continue;
                    }
                    let (placement, held) = match placed.iter().find(|(sim, n, o, b, _)| {
                        *sim == simulation && *n == need && *o == organisation && *b == before.len()
                    }) {
                        Some((_, _, _, _, p)) => p.clone(),
                        None => {
                            let (slots, agents) = machines;
                            let p = place_for(&need, slots, agents, &organisation, before);
                            placed.push((
                                simulation,
                                need,
                                organisation.clone(),
                                before.len(),
                                p.clone(),
                            ));
                            p
                        }
                    };
                    pipeline.jobs.waits_for_room(i, &placement);
                    let why = match placement {
                        Placement::On(_) => None,
                        Placement::Wait(reason) | Placement::NoRoom(reason) => Some(reason),
                        // No simulated machine of this kind: the job is marked simulated
                        // without being played, as it always was (not when one is
                        // reserved to other organisations, nor when it is there and only
                        // gets no job for now).
                        Placement::Nowhere(_)
                            if simulation && !held && !held_back(planned, &machines.1) =>
                        {
                            let job = &mut pipeline.jobs[i];
                            job.state = JobState::Done(Status::Simulated);
                            job.log.push(Line::now(Stream::Runix, "[simulated] no simulated machine of this kind is registered: marked simulated without being played"));
                            changed = true;
                            None
                        }
                        Placement::Nowhere(reasons) => Some(reasons.join("; ")),
                    };
                    pipeline.jobs.waits(i, why);
                }
                if changed {
                    settle(pipeline);
                }
            }
        }
    }
}

/// [`runix_scheduler::place`] among the machines that may run the jobs of
/// `organisation` (the slots of `agents`, one each) and are not claimed by a job that goes
/// `before`: those paused, or reserved to other organisations, are left out, and said
/// among the reasons a job cannot be placed; whether one was.
fn place_for(
    need: &Need,
    slots: &[Slot],
    agents: &[&Agent],
    organisation: &str,
    before: &[room::Claim],
) -> (Placement, bool) {
    let known = runix_scheduler::Known::default();
    if agents.iter().all(|a| a.serves(organisation)) {
        return (room::place(need, slots, agents, &known, before), false);
    }
    let (kept, serving, others) = among(slots, agents, organisation);
    match room::place(need, &kept, &serving, &known, before) {
        Placement::Nowhere(reasons) => (
            Placement::Nowhere(with_reserved(reasons, &kept, others)),
            true,
        ),
        p => (p, false),
    }
}

/// The slots of the machines that may run the jobs of `organisation`, their agents, and
/// why the others may not.
fn among<'a, 'b>(
    slots: &[Slot<'a>],
    agents: &[&'b Agent],
    organisation: &str,
) -> (Vec<Slot<'a>>, Vec<&'b Agent>, Vec<String>) {
    let mut kept = Vec::new();
    let mut serving = Vec::new();
    let mut others = Vec::new();
    let mut of_others = 0;
    for (slot, &agent) in slots.iter().zip(agents) {
        match agent.refusal(organisation) {
            None => {
                kept.push(slot.clone());
                serving.push(agent);
            }
            Some(Refused::Why(why)) => others.push(why),
            Some(Refused::Others) => of_others += 1,
        }
    }
    match of_others {
        0 => {}
        1 => others.push("1 machine is reserved to others".into()),
        n => others.push(format!("{n} machines are reserved to others")),
    }
    (kept, serving, others)
}

/// The reasons a job is placed nowhere, with the machines reserved to other organisations.
fn with_reserved(mut reasons: Vec<String>, kept: &[Slot], others: Vec<String>) -> Vec<String> {
    // "No machine is registered" is not so: they are paused, or reserved.
    if kept.is_empty() {
        reasons.clear();
    }
    reasons.extend(others);
    reasons
}

impl Inner {
    /// Whether each real agent complies with the policies `rules` of its runners, as
    /// its profile says; what changed, noted in its log. A simulated machine runs no
    /// real job: it is not held to them.
    pub(crate) fn comply(&mut self, rules: &policies::Rules) {
        for agent in &mut self.agents {
            let now = if is_simulated(agent) {
                None
            } else {
                policies::compliance(rules, &agent.profile)
            };
            if now != agent.noncompliant {
                match &now {
                    Some(why) => agent.note(format!("not compliant: {why}; it is given no job")),
                    None => agent.note("compliant again: it is given jobs"),
                }
                agent.noncompliant = now;
            }
        }
    }
}

/// An agent of a machine that is not there: it only plays simulated jobs.
fn is_simulated(agent: &Agent) -> bool {
    agent.profile.machine.execution == "simulated"
}

/// The system of a machine and its tools, with their versions: what a replay compares.
fn tools_of(profile: &Profile) -> Vec<protocol::Tool> {
    let m = &profile.machine;
    let mut tools = vec![protocol::Tool {
        name: "system".into(),
        version: format!("{} {}", m.os_version, m.architecture),
    }];
    tools.extend(
        profile
            .capabilities
            .iter()
            .filter(|c| c.available)
            .map(|c| protocol::Tool {
                name: c.name.clone(),
                version: c.detail.clone(),
            }),
    );
    tools
}

/// What the jobs of a pipeline that waits for an approval wait for.
pub(crate) const HELD: &str =
    "a pull request from a fork: the pipeline waits for someone who may approve it";

/// A manual job a person approved: on the pipeline, or in advance when submitting it
/// (`all` approves every one). A job that is not manual is approved by nobody.
pub(crate) fn approved(approve: &[String], planned: &runix_workflow::PlannedJob) -> bool {
    planned.manual
        && approve
            .iter()
            .any(|a| a == "all" || *a == planned.job || *a == planned.id)
}

/// Every job of the pipeline whose fate is known without running it.
fn settle(pipeline: &mut Pipeline) {
    // One pass finds them all, and another that there are no more.
    let order = pipeline.plan.in_order();
    let mut changed = true;
    while changed {
        changed = false;
        for &i in &order {
            if pipeline.jobs[i].state != JobState::Queued {
                continue;
            }
            let planned = &pipeline.plan.jobs[i];
            let status = match fate(pipeline, i) {
                Fate::Left(status) => Some(status),
                Fate::Ready if planned.manual && !approved(&pipeline.approve, planned) => {
                    Some(Status::WaitingApproval)
                }
                Fate::Ready | Fate::NotYet => None,
            };
            if let Some(status) = status {
                pipeline.jobs[i].state = JobState::Done(status);
                pipeline.jobs[i].waiting = None;
                changed = true;
            }
        }
    }
    // fast_finish: once every job that must pass is done, the pipeline ends; its jobs
    // allowed to fail that are not done are cancelled (their agents stop them).
    if pipeline.plan.fast_finish
        && pipeline
            .jobs
            .iter()
            .zip(&pipeline.plan.jobs)
            .all(|(job, planned)| planned.allow_failure || matches!(job.state, JobState::Done(_)))
    {
        for job in &mut pipeline.jobs {
            if matches!(job.state, JobState::Done(_)) {
                continue;
            }
            let running = job.state == JobState::Running;
            job.state = JobState::Done(Status::Cancelled(runix_executor::FAST_FINISH.into()));
            job.waiting = None;
            job.log.push(Line::now(
                Stream::Runix,
                if running {
                    format!("{}: its agent stops it", runix_executor::FAST_FINISH)
                } else {
                    runix_executor::FAST_FINISH.to_owned()
                },
            ));
        }
    }
    pipeline.done = pipeline
        .jobs
        .iter()
        .all(|j| matches!(j.state, JobState::Done(_)));
}

/// What becomes of job `i`, from how the jobs it needs ended.
fn fate(pipeline: &Pipeline, i: usize) -> Fate {
    let ended = |n: usize| match &pipeline.jobs[n].state {
        JobState::Done(status) => Some(status),
        JobState::Queued | JobState::Running => None,
    };
    runix_executor::rule::fate(&pipeline.plan, i, ended, |n| {
        Some(&pipeline.jobs[n].outputs)
    })
}

/// The job may be handed to an agent: queued, and everything it needs has passed.
fn ready(pipeline: &Pipeline, i: usize) -> bool {
    pipeline.jobs[i].state == JobState::Queued && fate(pipeline, i) == Fate::Ready
}

fn secret() -> Result<String, Refusal> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("no randomness: {e}"),
        )
    })?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// An agent registers, or registers again. The audit trail says with which token, and
/// which agent it is.
async fn register(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<Register>,
) -> Response {
    let who = guard::holder(&server, &request.token);
    let tried = guard::Tried(hash(&request.token));
    let mut response = registered(&server, &headers, request).await;
    response.extensions_mut().insert(guard::Actor(who));
    response.extensions_mut().insert(tried);
    response
}

async fn registered(server: &Shared, headers: &HeaderMap, request: Register) -> Response {
    // Bound to the certificate it registers with, when it presents one.
    let certificate = tls::certificate(headers);
    // A token, or the code of an invitation: once, for one machine.
    let code = request.token.starts_with(runix_auth::INVITATION_PREFIX);
    let known = if code {
        invitations::machine(server, &request.token)
    } else {
        server
            .identity(&request.token)
            .ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "invalid registration token"))
    };
    let who = match known {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let registrant = access::registrant(&who, code);
    if !who.role.registers() {
        return refuse(
            StatusCode::FORBIDDEN,
            format!(
                "{registrant} ({}) may not register agents: it needs the role `runner`, or the `runners` permission",
                who.role
            ),
        )
        .into_response();
    }
    let reserved = access::organisations(&request.organisations)
        .and_then(|o| Ok((o, access::projects(&request.projects)?)));
    let (organisations, projects) = match reserved {
        Ok(reserved) => reserved,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = access::may_reserve(&who, &registrant, &organisations, &projects) {
        return refusal.into_response();
    }
    // Its tags, as its owner gave them: each once.
    let mut request = request;
    request.profile.tags = match runix_runner_agent::tags(&request.profile.tags) {
        Ok(tags) => tags,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e).into_response(),
    };
    let secret = match secret() {
        Ok(s) => s,
        Err(refusal) => return refusal.into_response(),
    };
    let mut inner = server.inner.lock().await;
    // Another node may lead: the number this one would give may be that of an agent there.
    if server.retired() {
        return away();
    }
    // The secret of the agent it is already: that one is updated, whatever changed on its
    // machine, and stays as it was, paused or not. Revoked, it stays revoked.
    let used = request.secret.as_deref().map(hash);
    if let Some(revoked) = used.as_ref().and_then(|s| inner.revoked_with(s)) {
        return refuse(
            StatusCode::FORBIDDEN,
            format!(
                "the agent {} is revoked: remove agent.json from its working folder to register this machine as a new one",
                revoked.name
            ),
        )
        .into_response();
    }
    let again = used.as_ref().and_then(|s| inner.holding(s));
    // Online from now on, whatever becomes of this server.
    let now = epoch_millis(SystemTime::now());
    let (id, seq, paused, presence, settings) = match again.map(|i| &inner.agents[i]) {
        Some(a) => (
            a.id.clone(),
            a.seq,
            a.paused,
            match a.online_since {
                Some(_) => a.presence_kept(),
                None => [a.presence_kept(), vec![(now, now)]].concat(),
            },
            a.settings.clone(),
        ),
        None => {
            let seq = inner.registered + 1;
            let settings = Default::default();
            (
                format!("agent-{seq}"),
                seq,
                false,
                vec![(now, now)],
                settings,
            )
        }
    };
    request.profile.machine.name.clone_from(&request.name);
    let row = AgentRow {
        id: id.clone(),
        seq,
        name: request.name,
        secret: hash(&secret),
        // Still accepted until it uses the new one: this answer may be lost on its way.
        previous: again.and(used),
        renewed_at: again.map(|_| epoch_millis(SystemTime::now()) / 1000),
        certificate,
        profile: request.profile,
        capacity: request.capacity.max(1),
        organisations,
        projects,
        paused,
        revoked_at: None,
        left: false,
        presence,
        settings,
    };
    // Its code is taken last, once nothing else can refuse it.
    let taken = if code {
        match invitations::take(server, &request.token, &id) {
            Ok(taken) => Some(taken),
            Err(refusal) => return refusal.into_response(),
        }
    } else {
        None
    };
    // Kept before it is told so: a machine that holds no token would be lost with it.
    let kept = match (&server.db, &taken) {
        (None, _) => Ok(()),
        (Some(db), None) => db.save_agent(&row).await,
        (Some(db), Some((invitation, hash))) => db.enrol(&row, invitation, hash).await,
    };
    if let Err(e) = kept {
        if let Some((invitation, _)) = &taken {
            invitations::give_back(server, &invitation.id);
        }
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the database did not keep this registration, nothing changed: {e}"),
        )
        .into_response();
    }
    let name = row.name.clone();
    let m = &row.profile.machine;
    let what = format!(
        "{} {} · {} CPUs · {} at once",
        m.platform, m.architecture, m.cpus, row.capacity
    );
    if let Some(i) = again {
        inner.heard_from(i);
        let inner = &mut *inner;
        let agent = &mut inner.agents[i];
        // Started again: it takes jobs, whatever it said before.
        inner.news |= std::mem::take(&mut agent.stopped);
        agent.name = row.name;
        agent.secret = row.secret;
        agent.previous = row.previous;
        agent.renewed_at = row.renewed_at;
        agent.certificate = row.certificate;
        agent.offered = groups::Offered::of(
            &row.profile,
            row.capacity,
            &row.organisations,
            &row.projects,
        );
        agent.profile = row.profile;
        // What the server changed of it stays.
        agent.set_up(&inner.groups);
        agent.note(format!("registered again, still {id}: {what}"));
        // The machine that asked for a job before may be gone, its connection left open.
        server.waits.end(seq);
    } else {
        inner.registered = seq;
        let mut agent = Agent::kept(row);
        // It has not asked for a job yet: it is about to.
        agent.asks = Default::default();
        agent.note(format!("registered as {id}: {what}"));
        inner.agents.push(agent);
    }
    inner.comply(&server.rules());
    server.persist(&mut inner).await;
    let object = guard::Object(format!("agent {id} {name}"));
    let answer = Json(Registered {
        agent: id,
        secret,
        offline_after: server.config.offline_after.as_secs().max(1),
        renew_every: renew_every(&server.config.policy),
    });
    (axum::Extension(object), answer).into_response()
}

/// How many heartbeats in a row may leave out a job given to an agent before it is an
/// orphan: one may cross the answer that gave it the job.
const ORPHAN_AFTER: u32 = 3;

/// Whether one of these machines, there and able to run the job, only gets none for now.
/// (Those it could go to were looked at before.)
fn held_back(job: &runix_workflow::PlannedJob, agents: &[&Agent]) -> bool {
    let need = Need::cloned(job);
    let able = |a: &&&Agent| a.online && !a.stopped;
    let mut able = agents.iter().filter(able);
    able.any(|a| runix_scheduler::fits(&need, &a.profile).is_ok())
}

/// How many times a job is given again though no agent ever said a word of it.
const UNHEARD_OF: u32 = 3;

/// Every how many seconds the agents renew their secret: 0 for never.
fn renew_every(policy: &Policy) -> u64 {
    policy
        .renew_agent_credentials
        .map_or(0, |d| d.as_secs().max(1))
}

/// An agent renews its secret: a new one, given once; the one it used is still
/// accepted until it uses the new one.
async fn renew(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let fresh = match secret() {
        Ok(s) => s,
        Err(refusal) => return refusal.into_response(),
    };
    let mut inner = server.inner.lock().await;
    let me = match inner.agent(&headers) {
        Ok(me) => me,
        Err(refusal) => return refusal.into_response(),
    };
    let Some(used) = bearer(&headers).map(|s| hash(&s)) else {
        return refuse(StatusCode::UNAUTHORIZED, "unknown agent").into_response();
    };
    let agent = &mut inner.agents[me];
    agent.previous = Some(used);
    agent.secret = hash(&fresh);
    agent.renewed_at = Some(epoch_millis(SystemTime::now()) / 1000);
    agent.stored = false;
    agent.note("secret renewed: the one before is refused once the new one is used");
    server.persist(&mut inner).await;
    Json(protocol::Renewed {
        secret: fresh,
        renew_every: renew_every(&server.config.policy),
    })
    .into_response()
}

async fn heartbeat(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(mut beat): Json<Heartbeat>,
) -> Response {
    // Before it waits for its turn.
    let received = protocol::now_millis();
    let mut inner = server.inner.lock().await;
    match inner.agent(&headers) {
        Ok(me) => {
            if let Some(at) = beat.at {
                let off = i64::try_from(at).unwrap_or(i64::MAX)
                    - i64::try_from(received).unwrap_or(i64::MAX);
                let agent = &mut inner.agents[me];
                let said = agent.clock();
                agent.clock = [agent.clock[1], off];
                match (said, agent.clock()) {
                    (None, Some(clock)) => agent.note(format!(
                        "its clock is {} that of the server: the dates of its log are set right",
                        protocol::clock_said(clock)
                    )),
                    (Some(_), None) => agent.note("its clock is right again"),
                    _ => {}
                }
                // Dated by the clock of the server, among what the server notes.
                if off.unsigned_abs() > CLOCK_WRONG {
                    for line in &mut beat.log {
                        line.at = line.at.map(|at| at.saturating_add_signed(-off));
                    }
                }
            }
            if let Some(load) = beat.machine {
                // The disk it has free now is what a job that asks for disk is held to.
                if load.disk_total > 0 {
                    inner.agents[me].profile.machine.disk_free = load.disk_available;
                }
                inner.agents[me].machine = Some(load);
                inner.agents[me].measured_until =
                    Some(Instant::now() + server.config.offline_after);
            }
            if let Some(tools) = beat.tools
                && inner.agents[me].runs_now(tools)
            {
                let inner = &mut *inner;
                inner.agents[me].set_up(&inner.groups);
                inner.comply(&server.rules());
                inner.news = true;
            }
            // What it said since: dated when received if it did not date it.
            inner.agents[me].heard(beat.log.into_iter().map(|line| Line {
                at: line.at.or_else(|| Some(protocol::now_millis())),
                ..line
            }));
            // It takes no job any more: the request it left waiting is answered, and the
            // jobs that would have gone to it go to the others.
            inner.news |= inner.agents[me].stopped != beat.stopping;
            inner.agents[me].stopped = beat.stopping;
            inner.given_back(me, &beat.given_back, "was stopped");
            if beat.stopping {
                server.waits.end(inner.agents[me].seq);
            }
            for task in &beat.running {
                if inner.agents[me].running.contains(task)
                    && let Some(p) = inner.pipeline(task.pipeline)
                {
                    p.jobs[task.job].taken = true;
                }
            }
            // The jobs given to it that it no longer runs: orphans, given back.
            inner.orphans(me, &beat.running, beat.restarted);
            server.persist_quietly(&mut inner).await;
            // The jobs it runs that were cancelled since: it stops them.
            let cancel: Vec<Task> = inner.agents[me]
                .running
                .iter()
                .copied()
                .filter(|t| {
                    inner
                        .pipelines
                        .iter()
                        .find(|p| p.id == t.pipeline)
                        .and_then(|p| p.jobs.get(t.job))
                        .is_some_and(|j| matches!(j.state, JobState::Done(Status::Cancelled(_))))
                })
                .collect();
            let agent = &inner.agents[me];
            let lost = beat
                .running
                .into_iter()
                .filter(|t| !agent.running.contains(t))
                .collect();
            let ahead = ahead::told(&server, &mut inner, me);
            Json(protocol::Beat {
                cancel,
                lost,
                ahead,
            })
            .into_response()
        }
        Err(refusal) => refusal.into_response(),
    }
}

// The body (`{}`) is read, unused: one left unread may make the server close the
// connection the agent keeps open for its next request.
async fn next(
    State(server): State<Shared>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // An agent of before says nothing there: it is answered at once.
    let asked: protocol::Ask = serde_json::from_slice(&body).unwrap_or_default();
    let wait = waits::longest(asked.wait, server.config.offline_after);
    if !wait.is_zero() {
        waits::schedule(Arc::downgrade(&server));
    }
    let began = tokio::time::Instant::now();
    let mut ask = None;
    let mut response = loop {
        // Without the lock of the server from here on, until it is woken.
        if let Some(response) = hand_out(&server, &headers, &asked, &mut ask, !wait.is_zero()).await
        {
            break response;
        }
        let Some(ask) = ask.as_ref().filter(|_| began.elapsed() < wait) else {
            break StatusCode::NO_CONTENT.into_response();
        };
        ask.wait(began + wait).await;
    };
    // What it waited is not what it took ([`observe::measure`]).
    if !wait.is_zero() {
        let waited = observe::Waited(began.elapsed());
        response.extensions_mut().insert(waited);
    }
    response
}

/// The answer to an agent that asks for a job (`ask`, once it is known who asks): one
/// ready for it, or a refusal; none when there is none for now.
async fn hand_out(
    server: &Shared,
    headers: &HeaderMap,
    asked: &protocol::Ask,
    ask: &mut Option<waits::Ask>,
    waits: bool,
) -> Option<Response> {
    let mut guard = server.inner.lock().await;
    let inner = &mut *guard;
    let me = match ask {
        None => {
            inner.sweep(server.config.offline_after);
            server.persist_quietly(inner).await;
            let me = match inner.agent(headers) {
                Ok(i) => i,
                Err(refusal) => return Some(refusal.into_response()),
            };
            if let Some(has) = &asked.has {
                inner.never_reached(me, has);
            }
            inner.comply(&server.rules());
            // It asks for a job: it does not stop, whatever it said before.
            inner.news |= std::mem::take(&mut inner.agents[me].stopped);
            *ask = Some(server.waits.ask(&inner.agents[me], waits));
            me
        }
        // Known by its request, not heard from again for it: it may be gone.
        Some(ask) => match inner.agents.iter().position(|a| a.seq == ask.agent) {
            Some(me) if !ask.over() && !server.retired() => {
                ask.for_nothing();
                me
            }
            Some(_) => return Some(StatusCode::NO_CONTENT.into_response()),
            // Revoked meanwhile: told so.
            None => {
                return Some(match inner.agent(headers) {
                    Ok(_) => StatusCode::NO_CONTENT.into_response(),
                    Err(refusal) => refusal.into_response(),
                });
            }
        },
    };
    if inner.agents[me].running.len() >= inner.agents[me].capacity
        || inner.sidelined(me)
        || inner.agents[me].paused
        || inner.agents[me].settings.quarantine.is_some()
        || inner.agents[me].noncompliant.is_some()
    {
        return None;
    }
    let faults = inner.faults().to_vec();
    // The agent that asks comes first: between machines equally loaded, it gets the job.
    // A simulated agent only competes with simulated ones, for simulated jobs; a real
    // one with real ones, for real jobs.
    let mine = is_simulated(&inner.agents[me]);
    let mut order: Vec<usize> = vec![me];
    order.extend(
        (0..inner.agents.len()).filter(|&i| i != me && is_simulated(&inner.agents[i]) == mine),
    );
    let sidelined: Vec<bool> = (0..inner.agents.len())
        .map(|i| inner.sidelined(i))
        .collect();
    let running = running_by_organisation(&inner.pipelines);
    let held = turns::held(&inner.pipelines, &inner.agents);
    let taken = room::taken(&inner.agents, &inner.pipelines);
    let claims = room::claims(inner, &sidelined, &taken, &running);
    let slots: Vec<Slot> = order
        .iter()
        .map(|&i| inner.agents[i].slot(sidelined[i], taken[i]))
        .collect();
    let names: Vec<&str> = order
        .iter()
        .map(|&i| inner.agents[i].name.as_str())
        .collect();
    let agents: Vec<&Agent> = order.iter().map(|&i| &inner.agents[i]).collect();
    let reserved = agents.iter().any(|a| a.restricted());
    // A need already placed in this request is placed once, with the same knowledge (for
    // each project, with a machine reserved to some organisations or projects).
    let mut placed: Vec<(Need, runix_scheduler::Known, String, usize, Placement)> = Vec::new();
    // A pipeline whose every job is done, or paused, or whose turn has not come, has
    // nothing to hand out. The
    // pipelines of a higher priority first; between equals, the oldest first.
    let mut by_priority: Vec<usize> = (0..inner.pipelines.len())
        .filter(|&p| {
            let p = &inner.pipelines[p];
            !p.done && !p.paused && !held.contains_key(&p.id)
        })
        .collect();
    by_priority.sort_by_key(|&p| std::cmp::Reverse(inner.pipelines[p].plan.priority));
    for p in by_priority {
        // A machine reserved to some organisations or projects runs their jobs only;
        // the others are placed among the machines that may run them.
        let organisation = if reserved {
            runix_auth::project_of(&inner.pipelines[p].source.repository)
        } else {
            String::new()
        };
        if !agents[0].serves(&organisation) {
            continue;
        }
        let kept = reserved.then(|| {
            let (kept, serving, others) = among(&slots, &agents, &organisation);
            let names: Vec<&str> = serving.iter().map(|a| a.name.as_str()).collect();
            (kept, serving, names, others)
        });
        let (slots, agents, names, others): (&[Slot], &[&Agent], &[&str], &[String]) = match &kept {
            Some((s, a, n, o)) => (s, a, n, o),
            None => (&slots, &agents, &names, &[]),
        };
        let mut usual = measured::usual(&inner.pipelines, p);
        let pipeline = &mut inner.pipelines[p];
        // Its ready jobs, those that failed the most in their last runs first.
        let keys: Vec<(usize, runix_scheduler::JobKey)> = (0..pipeline.jobs.len())
            .filter(|&i| ready(pipeline, i))
            .map(|i| (i, job_key(pipeline, i)))
            .collect();
        let candidates: Vec<(usize, &runix_scheduler::JobKey)> =
            keys.iter().map(|(i, k)| (*i, k)).collect();
        for i in inner.history.predicted_order(&candidates) {
            if !ready(pipeline, i) {
                continue;
            }
            let planned = &pipeline.plan.jobs[i];
            if (planned.execution == Execution::Simulated) != mine {
                continue;
            }
            // Not while its organisation runs as many jobs as it may.
            if !mine
                && let Some(why) = over_quota(&inner.quotas, &running, &pipeline.source.repository)
            {
                pipeline.jobs.waits(i, Some(why));
                continue;
            }
            // A job this machine cannot run is not for it: no placement among all the
            // machines to find that out. And a need already placed in this request is
            // placed once: a thousand jobs alike cost one placement.
            let need = Need::cloned(planned);
            if runix_scheduler::fits(&need, slots[0].profile).is_err() {
                continue;
            }
            // A replay asked for some of them only.
            let picked = rebuild::chosen(pipeline, i, &need, slots, agents);
            let (slots, agents): (&[Slot], &[&Agent]) = match &picked {
                Some((s, a, _)) if a.first().is_some_and(|a| a.seq == agents[0].seq) => (s, a),
                Some(_) => continue,
                None => (slots, agents),
            };
            let of_them: Vec<&str>;
            let names = if picked.is_some() {
                of_them = agents.iter().map(|a| a.name.as_str()).collect();
                &of_them
            } else {
                names
            };
            // Where its cache is, and how long it took on each machine, if it ran before.
            let known = inner.history.known(&job_key(pipeline, i), names);
            let task = Task {
                pipeline: pipeline.id,
                job: i,
            };
            let before = room::before(&claims, task, pipeline.plan.priority);
            let placement = match placed.iter().find(|(n, k, o, b, _)| {
                picked.is_none()
                    && *n == need
                    && *k == known
                    && *o == organisation
                    && *b == before.len()
            }) {
                Some((_, _, _, _, p)) => p.clone(),
                None => {
                    let p = match room::place(&need, slots, agents, &known, before) {
                        Placement::Nowhere(reasons) if !others.is_empty() => {
                            Placement::Nowhere(with_reserved(reasons, slots, others.to_vec()))
                        }
                        p => p,
                    };
                    if picked.is_none() {
                        placed.push((
                            need.clone(),
                            known.clone(),
                            organisation.clone(),
                            before.len(),
                            p.clone(),
                        ));
                    }
                    p
                }
            };
            pipeline.jobs.waits_for_room(i, &placement);
            match placement {
                Placement::On(0) => {
                    // The code of a fork is never given a secret.
                    let given = if pipeline.fork && !planned.secrets.is_empty() {
                        Err(format!(
                            "secrets ({}) are never given to a pull request from a fork",
                            planned.secrets.join(", ")
                        ))
                    } else {
                        Ok(())
                    };
                    let given = given.and_then(|()| {
                        secrets::given(
                            server.vault.as_ref(),
                            &inner.secrets,
                            &secrets::Asking {
                                repository: &pipeline.source.repository,
                                branch: pipeline.branch.as_deref(),
                                environment: deploys::deploying(&inner.deployments, pipeline.id),
                                pipeline: &pipeline.plan.name,
                                job: &planned.id,
                                approved: approved(&pipeline.approve, planned),
                            },
                            &planned.secrets,
                        )
                    });
                    let given = given.and_then(|(given, issued)| match issued.first() {
                        Some((name, _)) if server.external.is_none() => Err(format!(
                            "secret {name} is issued by Vault for each job, and there is no Vault on this server"
                        )),
                        _ => Ok((given, issued)),
                    });
                    let (given, issued) = match given {
                        Ok(given) => given,
                        Err(reason) => {
                            pipeline.jobs[i].state = JobState::Done(Status::Unavailable(reason));
                            pipeline.jobs[i].waiting = None;
                            settle(pipeline);
                            continue;
                        }
                    };
                    // The shared cache: the last result of this job on a machine like
                    // this one, when it keeps a cache and is not past its time.
                    let shared = (planned.cache.is_some() && !mine)
                        .then(|| {
                            inner
                                .shared
                                .get(&shared_key(pipeline, i, &inner.agents[me].profile))
                        })
                        .flatten()
                        .filter(|e| seconds_now().saturating_sub(e.at) <= SHARED_KEPT.as_secs())
                        .cloned();
                    // What was measured decided against another machine: said in its log.
                    let moved = runix_scheduler::moved(&need, slots, &known, names, 0);
                    let agent = &mut inner.agents[me];
                    let variables = pipeline.variables();
                    let given_it = given_to(&pipeline.plan, i, &pipeline.jobs);
                    let source_here = sources::gives(server, pipeline);
                    let job = &mut pipeline.jobs[i];
                    job.state = JobState::Running;
                    job.agent = Some(agent.name.clone());
                    job.agent_id = Some(agent.id.clone());
                    job.attempts += 1;
                    job.received = 0;
                    job.taken = false;
                    job.confirms = waits;
                    job.started = Some(SystemTime::now());
                    if let Ok(mut m) = server.metrics.lock() {
                        m.placements += 1;
                        if let Some(since) = job.queued_at.take() {
                            m.queue_wait.observe(since.elapsed());
                        }
                    }
                    job.waiting = None;
                    // Handed out early for its failures: said in its log.
                    if let Some(record) = keys
                        .iter()
                        .find(|(j, _)| *j == i)
                        .and_then(|(_, key)| inner.history.record_of(key))
                        && record.failed > 0
                    {
                        job.log.push(Line::now(Stream::Runix, format!(
                                "handed out first among the ready jobs: it failed {} of its last {} runs",
                                record.failed, record.runs
                            )));
                    }
                    // Placed by the load of the machines, by its cache, or by what it took
                    // before: said in its log.
                    let timed = known.took.iter().flatten().count();
                    let why = match (known.warm(0), known.took(0)) {
                        _ if moved.is_some() => moved,
                        (true, _) => Some(format!(
                            "placed on {}, which holds its cache: its result may be reused",
                            agent.name
                        )),
                        (false, Some(typical)) => Some(format!(
                            "placed on {}, where it passed in {} (the median of its last runs; timed on {} {})",
                            agent.name,
                            runix_scheduler::readable(typical),
                            timed,
                            if timed == 1 { "machine" } else { "machines" },
                        )),
                        (false, None) => None,
                    };
                    if let Some(text) = why {
                        job.log.push(Line {
                            stream: Stream::Runix,
                            text,
                            at: None,
                        });
                    }
                    // The peers it names that its repository may use; never for a fork.
                    let peers = if pipeline.fork {
                        Vec::new()
                    } else {
                        runix_executor::federation::access(
                            &server.config.policy.peers,
                            &pipeline.source.repository,
                            planned,
                        )
                    };
                    // What opens its repository, for its clone; never for a fork.
                    let git = (!pipeline.fork)
                        .then(|| {
                            runix_runner::credentials::find(
                                &server.config.policy.git_credentials,
                                &pipeline.source.repository,
                            )
                        })
                        .flatten()
                        .cloned();
                    job.masks = runix_secrets::written(
                        given
                            .iter()
                            .map(|(_, v)| v.0.clone())
                            .chain(peers.iter().map(|p| p.token.clone()))
                            .chain(
                                git.iter()
                                    .flat_map(runix_runner::credentials::GitCredential::secrets),
                            ),
                    );
                    job.tools = inner.once.tools(tools_of(&agent.profile));
                    agent.running.push(task);
                    let assignment = Assignment {
                        task,
                        pipeline: pipeline.plan.name.clone(),
                        variables,
                        source: pipeline.source.clone(),
                        job: lab::faulted(&faults, given_it),
                        attempt: job.attempts,
                        secrets: given,
                        peers,
                        git,
                        fork: pipeline.fork,
                        source_here,
                        cache: shared,
                        folders_key: planned
                            .folders
                            .as_ref()
                            .and(server.vault.as_ref().ok())
                            .map(|vault| vault.folders_key(&pipeline.source.repository)),
                        usual: usual.remove(&i).unwrap_or_default(),
                    };
                    let no_room_since = job.no_room_since.take();
                    let started = format!(
                        "job {} of pipeline {} (attempt {})",
                        planned.id, pipeline.id, job.attempts
                    );
                    let agent = agent.name.clone();
                    server.persist(inner).await;
                    // Not written: another node, or this one started again, would hand it
                    // out a second time. Nobody has it: it stays in the queue.
                    if !server.kept(inner, task) {
                        inner.agents[me].running.retain(|t| *t != task);
                        let job = &mut inner.pipelines[p].jobs[i];
                        job.state = JobState::Queued;
                        job.agent = None;
                        job.agent_id = None;
                        job.attempts -= 1;
                        job.started = None;
                        job.queued_at = Some(Instant::now());
                        job.no_room_since = no_room_since;
                        return Some(away());
                    }
                    // The dynamic secrets: issued by Vault for it, without holding the
                    // server meanwhile.
                    let assignment = if issued.is_empty() {
                        assignment
                    } else {
                        drop(guard);
                        match issue(server, assignment, issued).await {
                            Some(assignment) => assignment,
                            None => return Some(StatusCode::NO_CONTENT.into_response()),
                        }
                    };
                    let mut response = Json(assignment).into_response();
                    response.extensions_mut().insert(guard::AgentActions {
                        agent,
                        actions: vec![("job.start", started)],
                    });
                    return Some(response);
                }
                Placement::On(_) => pipeline.jobs.waits(i, None),
                Placement::Wait(reason) | Placement::NoRoom(reason) => {
                    pipeline.jobs.waits(i, Some(reason));
                }
                Placement::Nowhere(reasons) => {
                    pipeline.jobs.waits(i, Some(reasons.join("; ")));
                }
            }
        }
    }
    server.persist_quietly(inner).await;
    None
}

/// The dynamic secrets of a job just handed out, issued by Vault and added to what it
/// is given (and masked in its log); `None` when it cannot be, the job then ending
/// unavailable, or when it stopped meanwhile.
async fn issue(
    server: &Server,
    mut assignment: Assignment,
    issued: Vec<(String, String)>,
) -> Option<Assignment> {
    let external = server.external.clone()?;
    let asked: Vec<String> = issued.iter().map(|(name, _)| name.clone()).collect();
    let (leases, values) = tokio::task::spawn_blocking(move || {
        let mut leases = Vec::new();
        let mut values = Vec::new();
        for (name, reference) in issued {
            match external.issue(&name, &reference) {
                Ok((lease, given)) => {
                    leases.extend(lease);
                    values.extend(given);
                }
                Err(e) => return (leases, Err(format!("secret {name} was not issued: {e}"))),
            }
        }
        (leases, Ok(values))
    })
    .await
    .unwrap_or_else(|e| (Vec::new(), Err(e.to_string())));
    let (task, attempt) = (assignment.task, assignment.attempt);
    let mut guard = server.inner.lock().await;
    let inner = &mut *guard;
    inner.leases.extend(leases.into_iter().map(|id| Lease {
        task,
        attempt,
        id,
        again: None,
    }));
    // Before the job has them: a server that stops now leaves them to the next one.
    keep_leases(server, inner).await;
    let pipeline = inner.pipeline(task.pipeline)?;
    let job = pipeline.jobs.get_mut(task.job)?;
    if job.state != JobState::Running || job.attempts != attempt {
        return None;
    }
    match values {
        Ok(values) => {
            let given = values.iter().map(|(_, v)| v.clone());
            job.masks.extend(runix_secrets::written(given));
            // What it asked for (`DB`) is what it is given (`DB_USERNAME`, `DB_PASSWORD`).
            let names = &mut assignment.job.secrets;
            names.retain(|n| !asked.contains(n));
            names.extend(values.iter().map(|(n, _)| n.clone()));
            assignment.secrets.extend(
                values
                    .into_iter()
                    .map(|(n, v)| (n, runix_secrets::Value(v))),
            );
            Some(assignment)
        }
        Err(reason) => {
            job.state = JobState::Done(Status::Unavailable(reason));
            job.waiting = None;
            let agent = job.agent_id.clone();
            settle(pipeline);
            if let Some(agent) = inner
                .agents
                .iter_mut()
                .find(|a| Some(&a.id) == agent.as_ref())
            {
                agent.running.retain(|t| *t != task);
            }
            server.persist(inner).await;
            None
        }
    }
}

/// The leases of the jobs no longer running (ended, cancelled, given back), to be revoked
/// now.
fn ended_leases(inner: &Inner) -> Vec<String> {
    let running = |l: &Lease| {
        (inner.pipelines.iter())
            .find(|p| p.id == l.task.pipeline)
            .and_then(|p| p.jobs.get(l.task.job))
            .is_some_and(|j| j.state == JobState::Running && j.attempts == l.attempt)
    };
    (inner.leases.iter())
        .filter(|l| l.again.is_none_or(|at| at <= Instant::now()) && !running(l))
        .map(|l| l.id.clone())
        .collect()
}

/// Writes which leases are to be revoked one day.
async fn keep_leases(server: &Server, inner: &Inner) {
    if let Some(db) = &server.db
        && let Err(e) = (db.save_state(LEASES, &serde_json::json!(inner.leases))).await
    {
        tracing::warn!("the leases of the running jobs are not kept: {e}");
    }
}

/// A job of a pipeline, from one run to the next: what the scheduler remembers.
fn job_key(pipeline: &Pipeline, job: usize) -> runix_scheduler::JobKey {
    runix_scheduler::JobKey {
        repository: pipeline.source.repository.clone(),
        pipeline: pipeline.plan.name.clone(),
        job: pipeline.plan.jobs[job].id.clone(),
    }
}

/// What a report of an agent about a job is.
enum Report {
    /// The job runs on it, at this attempt: the report counts.
    Running(usize),
    /// It already reported the end of this attempt: a report sent again, nothing to do.
    Again,
}

/// What a log says when a credential was found in it.
pub(crate) const LEAKED: &str = "a secret leaked";

/// The job is running on the agent that sent the request (at `attempt`, when given).
fn running_on(
    inner: &mut Inner,
    headers: &HeaderMap,
    task: Task,
    attempt: Option<u32>,
) -> Result<Report, Refusal> {
    let me = inner.agent(headers)?;
    let id = inner.agents[me].id.clone();
    let job = inner
        .pipelines
        .iter()
        .find(|p| p.id == task.pipeline)
        .and_then(|p| p.jobs.get(task.job));
    let this_attempt = |j: &Job| attempt.is_none_or(|a| a == j.attempts);
    if inner.agents[me].running.contains(&task) && job.is_some_and(this_attempt) {
        return Ok(Report::Running(me));
    }
    if let Some(job) = job
        && matches!(job.state, JobState::Done(_))
        && job.agent_id.as_ref() == Some(&id)
        && attempt.is_some()
        && this_attempt(job)
    {
        return Ok(Report::Again);
    }
    Err(refuse(
        StatusCode::CONFLICT,
        "this job is not running on this agent",
    ))
}

/// How many lines at once are looked at apart from the state of the server.
const APART: usize = 100;

/// The text of each line as it is kept, and what was redacted of it. A second guard, after
/// the agent's: no secret value is ever kept in a log, nor a credential of a known
/// service, which is said.
fn clean(lines: &[Line], masks: &[String]) -> Vec<(String, Vec<&'static str>)> {
    let masks = runix_secrets::Masks::new(masks.to_vec());
    lines
        .iter()
        .map(|line| runix_security::leaks::redact(&masks.hide(&line.text)))
        .collect()
}

async fn lines(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
    Query(batch): Query<protocol::Batch>,
    Json(lines): Json<Vec<Line>>,
) -> Response {
    let task = Task { pipeline, job };
    // Many of them are looked at before the state is taken: nobody waits for that.
    let mut looked_at = None;
    if lines.len() > APART {
        let mut inner = server.inner.lock().await;
        if let Ok(Report::Running(_)) = running_on(&mut inner, &headers, task, batch.attempt)
            && let Some(p) = inner.pipeline(pipeline)
        {
            let masks = p.jobs[job].masks.clone();
            drop(inner);
            looked_at = Some((clean(&lines, &masks), masks));
        }
    }
    let mut inner = server.inner.lock().await;
    match running_on(&mut inner, &headers, task, batch.attempt) {
        // A machine cut off by a fault of the lab: its lines are lost.
        Ok(Report::Running(me)) if inner.unheard(me) => {
            return StatusCode::NO_CONTENT.into_response();
        }
        Ok(Report::Running(_)) => {}
        Ok(Report::Again) => {
            server.persist(&mut inner).await;
            return received(&server, &inner, task);
        }
        Err(refusal) => return refusal.into_response(),
    }
    if let Some(p) = inner.pipeline(pipeline) {
        let job = &mut p.jobs[job];
        // Numbered lines already received (a batch sent again) are kept once.
        let skip = batch
            .from
            .map_or(0, |from| job.received.saturating_sub(from) as usize);
        job.received = match batch.from {
            Some(from) => job.received.max(from + lines.len() as u64),
            None => job.received + lines.len() as u64,
        };
        // With the values the job has now, whatever it had when they were looked at.
        let cleaned = match looked_at {
            Some((cleaned, masks)) if masks == job.masks => cleaned,
            _ => clean(&lines, &job.masks),
        };
        for (line, (text, hits)) in lines.into_iter().zip(cleaned).skip(skip) {
            // A line its agent did not date (an agent of before) is dated now.
            let at = line.at.or_else(|| Some(protocol::now_millis()));
            job.log.push(Line { text, at, ..line });
            for rule in hits {
                job.log.push(Line::now(
                    Stream::Runix,
                    format!("{LEAKED} ({rule}) in the line above: redacted"),
                ));
            }
        }
    }
    server.persist_quietly(&mut inner).await;
    received(&server, &inner, task)
}

/// The answer to a report received: `204` once it is kept, or else `503`: the agent keeps
/// it, and sends it again (it counts once).
fn received(server: &Server, inner: &Inner, task: Task) -> Response {
    if server.kept(inner, task) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        away()
    }
}

/// What is asked cannot be kept: the database does not answer.
pub(crate) fn away() -> Response {
    let mut response = refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "the database does not answer: nothing can be kept now, to be asked again",
    )
    .into_response();
    response
        .headers_mut()
        .insert("retry-after", axum::http::HeaderValue::from_static("1"));
    response
}

async fn finish(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
    Json(result): Json<Finish>,
) -> Response {
    // To its end, even when the agent stops waiting for the answer: it sends its result
    // again, and is told that it is here already.
    let received = tokio::spawn(receive(server, headers, Task { pipeline, job }, result));
    received.await.unwrap_or_else(|e| {
        refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
    })
}

/// Job `i` of `plan`, with what the jobs it depends on gave it.
fn given_to(plan: &Plan, i: usize, jobs: &Jobs) -> runix_workflow::PlannedJob {
    let mut planned = plan.jobs[i].clone();
    if let Some(times) = plan.times.get(&planned.job) {
        planned.times = times.clone();
    }
    runix_workflow::outputs::give(&mut planned, &plan.jobs, i, |n| {
        jobs.get(n).map(|j| &j.outputs)
    });
    runix_executor::rule::tell(&mut planned, plan, i, |n| match &jobs.get(n)?.state {
        JobState::Done(status) => Some(status),
        JobState::Queued | JobState::Running => None,
    });
    planned
}

/// What a job gives to those that depend on it, out of what its agent says: one that passed
/// without all of it fails, those after it would work without what they are told they have.
fn gave(
    planned: &runix_workflow::PlannedJob,
    job: &mut Job,
    status: Status,
    mut said: std::collections::BTreeMap<String, String>,
) -> (Status, std::collections::BTreeMap<String, String>) {
    const MOST: usize = 64 * 1024;
    said.retain(|name, value| {
        planned.outputs.contains(name) && runix_secrets::mask(value, &job.masks) == *value
    });
    if said.iter().map(|(n, v)| n.len() + v.len()).sum::<usize>() > MOST {
        said.clear();
    }
    let missing: Vec<&str> = (planned.outputs.iter())
        .filter(|name| !said.contains_key(*name))
        .map(String::as_str)
        .collect();
    if missing.is_empty() || !matches!(status, Status::Passed | Status::Reused(_)) {
        return (status, said);
    }
    job.log.push(Line::now(
        Stream::Runix,
        format!(
            "outputs: its agent gave no {} (one of an earlier version gives none): the job fails",
            missing.join(", ")
        ),
    ));
    let failed = Status::Failed {
        step: planned.actions.len(),
        code: None,
    };
    (failed, said)
}

async fn receive(server: Shared, headers: HeaderMap, task: Task, finish: Finish) -> Response {
    let Task { pipeline, job } = task;
    let Finish {
        mut result,
        attempt,
        artifacts,
        cache,
    } = finish;
    // Only for the job of the agent that says so: what follows reads the files it names.
    let masks;
    {
        let mut inner = server.inner.lock().await;
        match running_on(&mut inner, &headers, task, attempt) {
            Ok(Report::Running(_)) => {
                let job = inner.pipeline(pipeline).and_then(|p| p.jobs.get(job));
                masks = job.map(|j| j.masks.clone()).unwrap_or_default();
            }
            // Received already: its answer was lost on the way, or it was not written.
            Ok(Report::Again) => {
                server.persist(&mut inner).await;
                return received(&server, &inner, task);
            }
            Err(refusal) => return refusal.into_response(),
        }
    }
    // Its files, as the server holds them: without the lock, many or large ones take time.
    let looked = match artifacts::look(&server, &artifacts, &masks).await {
        Ok(looked) => looked,
        Err(e) => {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    };
    // As for its log: a second guard, after the agent's.
    let hidden = runix_secrets::Masks::new(masks);
    result.hide(|text| runix_security::leaks::redact(&hidden.hide_said(text)).0);
    let mut inner = server.inner.lock().await;
    let me = match running_on(&mut inner, &headers, task, attempt) {
        // A machine cut off by a fault of the lab: its result is lost.
        Ok(Report::Running(me)) if inner.unheard(me) => {
            return StatusCode::NO_CONTENT.into_response();
        }
        Ok(Report::Running(me)) => me,
        // Received meanwhile: sent twice at once.
        Ok(Report::Again) => {
            server.persist(&mut inner).await;
            return received(&server, &inner, task);
        }
        Err(refusal) => return refusal.into_response(),
    };
    inner.agents[me].running.retain(|t| *t != task);
    // Cancelled while it ran: the agent stopped it; it stays cancelled.
    if let Some(p) = inner.pipeline(pipeline)
        && matches!(p.jobs[job].state, JobState::Done(Status::Cancelled(_)))
    {
        p.jobs[job]
            .log
            .push(Line::now(Stream::Runix, "the agent stopped it"));
        server.persist(&mut inner).await;
        return received(&server, &inner, task);
    }
    // An agent ran the job: only a result of a job that ran is accepted from it. A
    // simulated agent never reports a real success: what it passes is simulated.
    let simulated = is_simulated(&inner.agents[me]);
    let profile = inner.agents[me].profile.clone();
    let agent = inner.agents[me].name.clone();
    // What the audit trail keeps of it: its end, and the artifacts it published.
    let mut actions = Vec::new();
    let mut learnt = Learnt::default();
    if let Some(p) = inner.pipeline(pipeline) {
        let status = match result.status {
            Status::Passed if simulated => Status::Simulated,
            Status::Simulated if simulated => Status::Simulated,
            s @ (Status::Passed | Status::Failed { .. } | Status::TimedOut { .. }) => s,
            // Its cache on the agent: the result of an earlier run, reused there.
            s @ Status::Reused(_) if !simulated => s,
            other => {
                p.jobs[job].log.push(Line::now(
                    Stream::Runix,
                    format!("the agent reported {other:?}, not the result of a job that ran"),
                ));
                Status::Failed {
                    step: 0,
                    code: None,
                }
            }
        };
        // A line break in a name would add a line to the checksums and the signatures,
        // which hold one a file: no file of that job is kept.
        let unfit = artifacts
            .iter()
            .flat_map(|a| std::iter::once(&a.name).chain(a.files.iter().map(|f| &f.path)))
            .find(|name| name.chars().any(char::is_control))
            .cloned();
        let (status, artifacts) = match unfit {
            Some(name) => {
                p.jobs[job].log.push(Line::now(
                    Stream::Runix,
                    format!(
                        "no artifact kept: the name {name:?} holds a control character, which its checksums cannot carry; rename the file"
                    ),
                ));
                let status = match status {
                    Status::Passed | Status::Reused(_) => Status::Failed {
                        step: 0,
                        code: None,
                    },
                    other => other,
                };
                (status, Vec::new())
            }
            None => (status, artifacts),
        };
        let (mut status, outputs) =
            gave(&p.plan.jobs[job], &mut p.jobs[job], status, result.outputs);
        // A job that failed or ran out of time keeps what tells why: only the
        // artifacts its plan keeps after a failure (`when: failure` or `always`),
        // and those its scripts asked for, which its plan does not name.
        let failed =
            !simulated && matches!(status, Status::Failed { .. } | Status::TimedOut { .. });
        let artifacts = if failed {
            let diagnostic: Vec<&str> = p.plan.jobs[job]
                .actions
                .iter()
                .filter_map(|action| match action {
                    runix_workflow::Action::Artifact { name, when, .. }
                        if *when != runix_workflow::When::Success =>
                    {
                        Some(name.as_str())
                    }
                    // The reports of the tests, kept whether the job passes or not.
                    runix_workflow::Action::Tests {
                        artifact: Some(name),
                        ..
                    } => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            let planned = |name: &str| {
                let mut actions = p.plan.jobs[job].actions.iter();
                actions.any(|action| {
                    matches!(action, runix_workflow::Action::Artifact { name: n, .. } if n == name)
                })
            };
            let (kept, refused): (Vec<_>, Vec<_>) = artifacts
                .into_iter()
                .partition(|a| diagnostic.contains(&a.name.as_str()) || !planned(&a.name));
            for artifact in refused {
                p.jobs[job].log.push(Line::now(
                    Stream::Runix,
                    format!(
                        "artifact {} not kept: the job failed, and it is not kept after a failure (when: failure or always)",
                        artifact.name
                    ),
                ));
            }
            for artifact in &kept {
                p.jobs[job].log.push(Line::now(
                    Stream::Runix,
                    format!(
                        "artifact {} kept from the failed job, to tell why",
                        artifact.name
                    ),
                ));
            }
            kept
        } else {
            artifacts
        };
        if status == Status::Passed || failed {
            let sent = artifacts.len();
            let mut kept = artifacts::accept(&server, artifacts, &looked, &mut p.jobs[job].log);
            // It would be green without what it was to give.
            if status == Status::Passed && kept.len() < sent {
                status = Status::Failed {
                    step: 0,
                    code: None,
                };
            }
            let at = retention::now();
            for artifact in &mut kept {
                artifact.kept_at = Some(at);
                artifact.expires_at = retention::expiry(
                    &server.config.retention,
                    &p.plan.jobs[job],
                    &artifact.name,
                    at,
                );
                // Signed by the server, never by what the agent says.
                artifact.signature = match &server.signing {
                    Ok(key) => Some(key.sign(&artifact.statement(
                        &p.source.repository,
                        &p.source.revision,
                        p.id,
                        &p.plan.jobs[job].id,
                    ))),
                    Err(e) => {
                        p.jobs[job].log.push(Line::now(
                            Stream::Runix,
                            format!("artifact {} not signed: {e}", artifact.name),
                        ));
                        None
                    }
                };
            }
            p.jobs[job].artifacts = kept;
        }
        // The tests of a job that really ran, failed or not.
        if !simulated {
            p.jobs[job].tests = result.tests.into();
            p.jobs[job].coverage = result.coverage.map(Into::into);
            p.jobs[job].findings = result.findings;
            p.jobs[job].mutants = result.mutants;
            p.jobs[job].outputs = outputs;
            p.jobs[job].measures = result.measures;
            p.jobs[job].cache = result.cache.clone();
            p.jobs[job].usage = result.usage;
            p.jobs[job].toolchains = result.toolchains.clone();
            p.jobs[job].images = result.images.clone();
            p.jobs[job].clean = result.clean;
        }
        // What a job that passed took, on this machine: where it goes next time.
        let took = (status == Status::Passed)
            .then(|| p.jobs[job].started?.elapsed().ok())
            .flatten();
        // A job that ran on a real machine, passed or not: what predicts the next.
        let outcome = (!simulated).then_some(&status).and_then(|s| match s {
            Status::Passed => Some(true),
            Status::Failed { .. } | Status::TimedOut { .. } => Some(false),
            _ => None,
        });
        // A job that keeps a cache, passed or reused: the agent holds its result.
        let cached = p.plan.jobs[job].cache.is_some()
            && matches!(status, Status::Passed | Status::Reused(_));
        // What its cache recorded, shared with the machines like this one: only from a
        // job that passed here, of this pipeline, never from a fork, and without
        // artifacts (another machine would not have their files).
        let shared = cache.filter(|e| {
            status == Status::Passed
                && !simulated
                && !p.fork
                && p.plan.jobs[job].cache.is_some()
                && e.job == p.plan.jobs[job].id
                && u64::from(e.run) == p.id
                && match &e.artifacts {
                    serde_json::Value::Null => true,
                    serde_json::Value::Array(a) => a.is_empty(),
                    _ => false,
                }
        });
        let shared_key = shared.as_ref().map(|_| shared_key(p, job, &profile));
        if let Some((_, _, platform, architecture)) = &shared_key {
            p.jobs[job].log.push(Line::now(Stream::Runix, format!(
                    "shared cache: its result is shared with the other {platform} {architecture} machines"
                )));
        }
        let what = format!("job {} of pipeline {pipeline}", p.plan.jobs[job].id);
        for a in &p.jobs[job].artifacts {
            actions.push((
                "artifact.publish",
                format!(
                    "artifact {} of {what}: {} file(s), {} bytes",
                    a.name,
                    a.files.len(),
                    a.files.iter().map(|f| f.size).sum::<u64>()
                ),
            ));
        }
        p.jobs[job].state = JobState::Done(status);
        actions.insert(
            0,
            (
                "job.finish",
                format!("{what}: {}", observe::state_name(&p.jobs[job].state)),
            ),
        );
        let key = job_key(p, job);
        let passed = p.jobs[job].state == JobState::Done(Status::Passed);
        settle(p);
        if passed {
            rebuild::queue(&mut inner, pipeline, job);
        }
        rebuild::ended(&mut inner, pipeline);
        if let Some(passed) = outcome {
            inner.history.record_outcome(key.clone(), passed);
            learnt.outcome = Some(runix_db::OutcomeRow {
                repository: key.repository.clone(),
                pipeline: key.pipeline.clone(),
                job: key.job.clone(),
                passed,
            });
        }
        if let (Some(entry), Some(key)) = (shared, shared_key) {
            if let Some(db) = server.db.as_ref().filter(|_| !inner.unwritten) {
                let row = runix_db::SharedCacheRow {
                    repository: key.0.clone(),
                    job: key.1.clone(),
                    platform: key.2.clone(),
                    architecture: key.3.clone(),
                    entry: serde_json::to_value(&entry).unwrap_or_default(),
                    recorded_at: entry.at,
                };
                if let Err(e) = db.save_shared_cache(&row).await {
                    tracing::error!("database: an entry of the shared cache is not kept: {e}");
                }
            }
            inner.shared.insert(key, entry);
            // Within its quota: the oldest go first.
            if inner.shared.len() > SHARED_MAX {
                let mut ages: Vec<(u64, SharedKey)> = inner
                    .shared
                    .iter()
                    .map(|(k, e)| (e.at, k.clone()))
                    .collect();
                ages.sort();
                for (_, k) in ages.into_iter().take(inner.shared.len() - SHARED_MAX) {
                    inner.shared.remove(&k);
                }
            }
        }
        if cached {
            let machine = inner.agents[me].name.clone();
            let now = SystemTime::now();
            inner.history.record_cache(key.clone(), &machine, now);
            learnt.cache = Some(runix_db::CacheRow {
                repository: key.repository.clone(),
                pipeline: key.pipeline.clone(),
                job: key.job.clone(),
                machine,
                kept_at: now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            });
        }
        if let Some(took) = took {
            let machine = inner.agents[me].name.clone();
            inner.history.record(key.clone(), &machine, took);
            learnt.duration = Some(runix_db::DurationRow {
                repository: key.repository,
                pipeline: key.pipeline,
                job: key.job,
                machine,
                millis: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
            });
        }
    }
    // A deployment whose pipeline ended: succeeded, or failed (and rolled back).
    deploys::progress(&mut inner);
    server.persist(&mut inner).await;
    let mut response = received(&server, &inner, task);
    let away = inner.unwritten;
    drop(inner);
    if let Some(db) = server.db.as_ref().filter(|_| !away) {
        learnt.keep(db).await;
    }
    response
        .extensions_mut()
        .insert(guard::AgentActions { agent, actions });
    response
}

/// What a job that ended teaches of the next runs, to be written to the database: nobody
/// waits for it but the agent that ran it.
#[derive(Default)]
struct Learnt {
    outcome: Option<runix_db::OutcomeRow>,
    cache: Option<runix_db::CacheRow>,
    duration: Option<runix_db::DurationRow>,
}

impl Learnt {
    async fn keep(self, db: &Db) {
        if let Some(row) = self.outcome
            && let Err(e) = db.save_outcome(&row).await
        {
            tracing::error!("database: the result of a job is not kept: {e}");
        }
        if let Some(row) = self.cache
            && let Err(e) = db.save_cache(&row).await
        {
            tracing::error!("database: the cache of a job is not kept: {e}");
        }
        if let Some(run) = self.duration
            && let Err(e) = db.save_duration(&run).await
        {
            tracing::error!("database: the duration of a job is not kept: {e}");
        }
    }
}

async fn submit(
    State(server): State<Shared>,
    headers: HeaderMap,
    with_key: Option<axum::Extension<idempotency::Asked>>,
    Json(mut request): Json<Submit>,
) -> Response {
    let who = match access::caller(&server, &headers)
        .and_then(|who| access::within(&who, &request.source.repository).map(|()| who))
    {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    // An approval given in advance is an approval: only who may approve gives one.
    if !request.approve.is_empty() && !who.role.can(runix_auth::Permission::Approve) {
        return refuse(
            StatusCode::FORBIDDEN,
            format!(
                "approving jobs in advance ({}) needs the approve permission, which the role {} does not have",
                request.approve.join(", "),
                who.role.name()
            ),
        )
        .into_response();
    }
    if let Err(refusal) = includes::submitted(&server, &request.source, &mut request.workflow).await
    {
        return refusal.into_response();
    }
    let read = runix_workflow::parse(&request.workflow)
        .map_err(|e| e.problems())
        .and_then(|mut workflow| {
            runix_workflow::parameters::give(&mut workflow, &request.parameters)?;
            Ok(workflow)
        });
    let workflow = match read {
        Ok(w) => w,
        Err(problems) => {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, problems.join("\n")).into_response();
        }
    };
    let context = Context {
        branch: request.branch,
        tag: request.tag,
        event: request.event,
        languages: includes::languages(&server, &request.source, &workflow).await,
    };
    // The commit it is now, for all of its jobs: a branch may move while they run.
    let mut source = request.source;
    let asked = provenance::Asked {
        branch: context.branch.as_deref(),
        tag: context.tag.as_deref(),
        event: context.event.as_deref(),
    };
    let (proven, comparing) =
        provenance::resolve(&server, &mut source, asked, &request.workflow).await;
    let origin = Origin {
        workflow: Some(runix_artifacts::sha256_of_bytes(
            request.workflow.as_bytes(),
        )),
        proven: Some(proven),
        asked: with_key.map(|k| k.0.0),
        ..Origin::default()
    };
    let (id, count) = server
        .create_narrowed(&workflow, source, &context, request.approve, None, origin)
        .await;
    if let Some(comparing) = comparing {
        comparing.go(&server, id);
    }
    let answer = Submitted {
        pipeline: id,
        jobs: count,
    };
    let mut response = Json(answer).into_response();
    response
        .extensions_mut()
        .insert(guard::Object(format!("pipeline {id}")));
    server.changed_workflow(id, &mut response).await;
    response
}

impl Server {
    /// When the workflow of pipeline `id` is not the one of the last pipeline of the
    /// same name and repository: said to the audit trail, with the answer that made it.
    pub(crate) async fn changed_workflow(&self, id: u64, response: &mut Response) {
        let inner = self.inner.lock().await;
        let Some(new) = inner.pipelines.iter().find(|p| p.id == id) else {
            return;
        };
        let Some(digest) = &new.workflow else {
            return;
        };
        let before = inner.pipelines.iter().rev().find(|p| {
            p.id < id
                && p.workflow.is_some()
                && p.source.repository == new.source.repository
                && p.plan.name == new.plan.name
        });
        if let Some(before) = before
            && let Some(old) = &before.workflow
            && old != digest
        {
            response.extensions_mut().insert(guard::Also(vec![(
                "workflow.change",
                format!(
                    "workflow {} of {}: changed since pipeline {} ({} → {}), in pipeline {id}",
                    new.plan.name,
                    new.source.repository,
                    before.id,
                    &old[..12.min(old.len())],
                    &digest[..12.min(digest.len())]
                ),
            )]));
        }
    }

    /// A new pipeline of the workflow, planned for the context, the jobs no change
    /// touches left out (monorepo); its id and its number of jobs.
    async fn create_narrowed(
        &self,
        workflow: &runix_workflow::Workflow,
        source: Source,
        context: &Context,
        approve: Vec<String>,
        narrow: Option<(&runix_monorepo::Graph, &runix_monorepo::Affected)>,
        origin: Origin,
    ) -> (u64, usize) {
        let mut inner = self.inner.lock().await;
        let created =
            inner.add_pipeline_narrowed(workflow, source, context, approve, narrow, origin);
        self.persist(&mut inner).await;
        created
    }
}

impl Inner {
    /// A new pipeline of the workflow, planned for the context; its id and its number
    /// of jobs.
    fn add_pipeline(
        &mut self,
        workflow: &runix_workflow::Workflow,
        source: Source,
        context: &Context,
        approve: Vec<String>,
    ) -> (u64, usize) {
        self.add_pipeline_narrowed(workflow, source, context, approve, None, Origin::default())
    }

    fn add_pipeline_narrowed(
        &mut self,
        workflow: &runix_workflow::Workflow,
        source: Source,
        context: &Context,
        approve: Vec<String>,
        narrow: Option<(&runix_monorepo::Graph, &runix_monorepo::Affected)>,
        origin: Origin,
    ) -> (u64, usize) {
        let mut plan = runix_workflow::plan(workflow, context);
        if let Some((graph, affected)) = narrow {
            runix_monorepo::apply(&mut plan, graph, affected);
        }
        let jobs = plan.jobs.iter().map(|_| Job::queued()).collect();
        let id = self.pipelines.last().map_or(1, |p| p.id + 1);
        let mut pipeline = Pipeline {
            id,
            source,
            branch: context.branch.clone(),
            tag: context.tag.clone(),
            replay_of: None,
            rebuild: None,
            plan: Arc::new(plan),
            approve,
            jobs,
            stored: false,
            done: false,
            created: SystemTime::now(),
            traced: false,
            paused: origin.held,
            held: origin.held,
            pull_request: origin.pull_request,
            base: origin
                .fallback
                .clone()
                .filter(|_| origin.pull_request.is_some()),
            target: origin.target.clone(),
            over: false,
            changes: origin.changes.clone(),
            fork: origin.fork,
            status_url: origin.status_url.clone(),
            comments_url: origin.comments_url.clone(),
            workflow: origin.workflow.clone(),
            proven: origin.proven.clone(),
            attested: None,
            sealed: false,
            proven_saved: false,
            untold: Default::default(),
            asked: origin.asked.clone(),
        };
        let times = tests::times(&self.pipelines, &pipeline);
        if !times.is_empty() {
            Arc::make_mut(&mut pipeline.plan).times = times;
        }
        for planned in &mut Arc::make_mut(&mut pipeline.plan).jobs {
            if let Some(folders) = &mut planned.folders {
                // A fork's code reads the folders its jobs keep, never writes them.
                folders.read_only = origin.fork;
                folders.fallback = origin
                    .fallback
                    .clone()
                    .filter(|f| Some(f) != pipeline.branch.as_ref());
            }
        }
        // A fork's network is that of the policy, whatever its workflow says.
        if let Some((network, hosts)) = &origin.network {
            for planned in &mut Arc::make_mut(&mut pipeline.plan).jobs {
                cap_network(planned, *network, hosts, "for a pull request from a fork");
            }
        }
        // As are those of the jobs the policy keeps off the network.
        for planned in &mut Arc::make_mut(&mut pipeline.plan).jobs {
            if let Some(pattern) = self
                .offline_jobs
                .iter()
                .find(|p| policies::wildcard(p, &planned.id))
            {
                let why = format!("for the jobs `{pattern}`");
                cap_network(planned, runix_workflow::model::Network::None, &[], &why);
            }
        }
        // A fork's code runs only where it is isolated: in a container.
        if origin.isolated {
            for (job, planned) in pipeline.jobs.iter_mut().zip(&pipeline.plan.jobs) {
                if planned.container.is_none() {
                    job.state = JobState::Done(Status::Unavailable(
                        "a pull request from a fork runs only in a container (`container:`), by the policy of this server".into(),
                    ));
                }
            }
        }
        settle(&mut pipeline);
        let count = pipeline.jobs.len();
        self.keep(pipeline);
        self.explain_from(self.pipelines.len() - 1);
        deploys::progress(self);
        (id, count)
    }
}

/// Holds the network of `job` to `network` (`none` or `restricted`, to `hosts` only), and
/// says so in its log: a job may not get more than the policy allows, nor its own hosts.
fn cap_network(
    job: &mut runix_workflow::PlannedJob,
    network: runix_workflow::model::Network,
    hosts: &[String],
    why: &str,
) {
    use runix_workflow::model::{Hosts, Network};
    let resources = job.resources.get_or_insert_with(Default::default);
    let asked = resources.network;
    match network {
        Network::Restricted if asked != Some(Network::None) => {
            resources.network = Some(Network::Restricted);
            let deny = resources.hosts.take().map(|h| h.deny).unwrap_or_default();
            resources.hosts = Some(Hosts {
                allow: hosts.to_vec(),
                deny,
            });
            job.policy.push(format!(
                "network: restricted to {}, {why} (the policy of this server)",
                if hosts.is_empty() {
                    "no host".to_owned()
                } else {
                    hosts.join(", ")
                }
            ));
        }
        Network::Restricted => {}
        _ => {
            resources.network = Some(Network::None);
            resources.hosts = None;
            job.policy
                .push(format!("network: none, {why} (the policy of this server)"));
        }
    }
}

impl Inner {
    /// A new pipeline, after the others.
    fn keep(&mut self, mut pipeline: Pipeline) {
        pipeline.plan = self.once.plan(pipeline.plan);
        self.pipelines.push(pipeline);
    }
}

/// How a pipeline ended; none while it runs.
fn outcome(p: &Pipeline) -> Option<Outcome> {
    *p.jobs.known.outcome.get_or_init(|| ended(p))
}

fn ended(p: &Pipeline) -> Option<Outcome> {
    let done = |job: &Job| matches!(job.state, JobState::Done(_));
    if !p.jobs.iter().all(done) {
        return None;
    }
    let jobs = p.jobs.iter().zip(&p.plan.jobs);
    let ended = jobs.filter_map(|(job, planned)| match &job.state {
        JobState::Done(status) => Some((status, planned.allow_failure)),
        _ => None,
    });
    Some(runix_executor::outcome_among(ended))
}

/// When job `i` could start: queued, and its dependencies done; a manual job waits for a
/// person, not for a machine.
fn ready_at(p: &Pipeline, i: usize) -> Option<SystemTime> {
    let planned = p.plan.jobs.get(i).filter(|planned| !planned.manual)?;
    planned
        .needs
        .iter()
        .map(|n| p.jobs.get(*n).and_then(|j| j.ended))
        .try_fold(p.jobs[i].queued?, |at, ended| Some(at.max(ended?)))
}

/// What takes a while and waits for nothing (an archive to read), done on a thread of its
/// own: those of the server answer the others meanwhile.
async fn aside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

fn view(p: &Pipeline) -> PipelineView {
    viewed(p, false)
}

/// The same; `brief`: without what the reports hold nor the files of the artifacts, that
/// are not even copied.
fn viewed(p: &Pipeline, brief: bool) -> PipelineView {
    PipelineView {
        id: p.id,
        name: p.plan.name.clone(),
        priority: p.plan.priority,
        paused: p.paused,
        held: p.held,
        left_ms: None,
        parameters: (p.plan.parameters.iter())
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        after: chains::started_by(p),
        source: p.source.clone(),
        tag: p.tag.clone(),
        branch: p.branch.clone(),
        outcome: outcome(p),
        jobs: p
            .jobs
            .iter()
            .zip(&p.plan.jobs)
            .enumerate()
            .map(|(i, (job, planned))| JobView {
                allow_failure: planned.allow_failure,
                id: planned.id.clone(),
                runner: Some(planned.target.clone()),
                ready_at: ready_at(p, i).map(epoch_millis),
                queued_at: job.queued.map(epoch_millis),
                started_at: job.started.map(epoch_millis),
                ended_at: job.ended.map(epoch_millis),
                step_name: match &job.state {
                    JobState::Done(Status::Failed { step, .. } | Status::TimedOut { step }) => {
                        planned.step_name(*step).map(str::to_owned)
                    }
                    _ => None,
                },
                state: job.state.clone(),
                agent: job.agent.clone(),
                attempts: job.attempts,
                waiting: job.waiting.clone(),
                artifacts: match brief {
                    true => (job.artifacts.iter())
                        .map(runix_artifacts::StoredArtifact::brief)
                        .collect(),
                    false => job.artifacts.clone(),
                },
                tools: job.tools.to_vec(),
                tests: match brief {
                    true => Vec::new(),
                    // Folded again: a list goes through very many.
                    false => job.tests.glance().to_vec(),
                },
                coverage: (job.coverage.as_ref().filter(|_| !brief)).map(|c| c.glance().counts()),
                findings: job.findings.clone().filter(|_| !brief),
                mutants: job.mutants.clone().filter(|_| !brief),
                outputs: job.outputs.clone(),
                measures: job.measures.clone().filter(|_| !brief),
                cache: job.cache.clone(),
                usage: job.usage,
                toolchains: job.toolchains.clone(),
                images: job.images.clone(),
                clean: job.clean,
                rebuilt: None,
            })
            .collect(),
        replay_of: p.replay_of,
        rebuild: p.rebuild.clone(),
        pull_request: p.pull_request,
        fork: p.fork,
    }
}

/// Which events: `?event=failed`.
#[derive(serde::Deserialize)]
struct EventQuery {
    event: Option<String>,
}

/// The events the server noticed, the newest first: those of the projects of the token.
async fn notifications(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<EventQuery>,
) -> Response {
    let who = match access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    if let Some(event) = asked
        .event
        .as_deref()
        .filter(|e| !runix_notifications::EVENTS.contains(e))
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "`{event}` is not an event: {}",
                runix_notifications::EVENTS.join(", ")
            ),
        )
        .into_response();
    }
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    drop(inner);
    Json(notify::noticed(&server, &who, asked.event.as_deref())).into_response()
}

async fn pipelines(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(listed): Query<pages::Listed>,
) -> Response {
    let who = match access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = listed.check() {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    // A token limited to some projects sees their pipelines only; then the filters.
    let kept: Vec<&Pipeline> = inner
        .pipelines
        .iter()
        .filter(|p| who.covers(&p.source.repository))
        .filter(|p| {
            listed.keeps(
                &p.source.repository,
                p.branch.as_deref(),
                &p.plan.name,
                || pages::state(outcome(p), p.paused),
            ) && listed.recent(|| over_at(p))
        })
        .collect();
    let (page, headers) = listed.page(protocol::PIPELINES, kept);
    // The pipelines of years, a lot at a time: nobody waits for all of them.
    if listed.whole() && page.len() > pages::MOST {
        let ids = page.iter().map(|p| p.id).collect();
        drop(inner);
        let json = [(axum::http::header::CONTENT_TYPE, "application/json")];
        return (
            headers,
            json,
            by_lots(server, ids, move |inner, p| [seen(inner, p, listed.brief)]),
        )
            .into_response();
    }
    // Only those of the page; and nobody waits while they are written out.
    let page: Vec<PipelineView> = (page.into_iter())
        .map(|p| seen(&inner, p, listed.brief))
        .collect();
    drop(inner);
    (headers, Json(page)).into_response()
}

/// A pipeline as the lists of the API show it.
fn seen(inner: &Inner, p: &Pipeline, brief: bool) -> PipelineView {
    PipelineView {
        left_ms: advice::left(inner, p),
        ..viewed(p, brief)
    }
}

/// When the last job of a pipeline ended (milliseconds since 1970); none when one has yet
/// to end, or none ever ran.
fn over_at(p: &Pipeline) -> Option<u64> {
    let ended = p.jobs.iter().filter_map(|j| j.ended).max();
    ended.filter(|_| p.done).map(epoch_millis)
}

/// What `of` says of each of the pipelines `ids`, as one JSON list, [`pages::MOST`]
/// pipelines at a time: each lot is looked at under the lock of the server, as it is by
/// then, and written out without it.
fn by_lots<S, T>(server: Shared, ids: Vec<u64>, of: S) -> axum::body::Body
where
    S: Fn(&Inner, &Pipeline) -> T + Clone + Send + 'static,
    T: IntoIterator<Item: serde::Serialize + Send> + Send,
{
    let lots = futures_util::stream::unfold(
        (server, ids, Some(0), false),
        move |(server, ids, from, mut begun)| {
            let of = of.clone();
            async move {
                // None once the last lot is given.
                let from: usize = from?;
                let to = (from + pages::MOST).min(ids.len());
                let lot: Vec<T> = {
                    let inner = server.inner.lock().await;
                    let all = &inner.pipelines;
                    ids[from..to]
                        .iter()
                        // In the order of their ids, as they were made.
                        .filter_map(|id| all.binary_search_by_key(id, |p| p.id).ok())
                        .map(|at| of(&inner, &all[at]))
                        .collect()
                };
                let mut text = Vec::new();
                if from == 0 {
                    text.push(b'[');
                }
                for view in lot.into_iter().flatten() {
                    if std::mem::replace(&mut begun, true) {
                        text.push(b',');
                    }
                    if let Err(e) = serde_json::to_writer(&mut text, &view) {
                        // Cut there: its client does not take it for the whole list.
                        return Some((Err(std::io::Error::from(e)), (server, ids, None, begun)));
                    }
                }
                let next = (to < ids.len()).then_some(to);
                if next.is_none() {
                    text.push(b']');
                }
                let lot = axum::body::Bytes::from(text);
                Some((Ok(lot), (server, ids, next, begun)))
            }
        },
    );
    axum::body::Body::from_stream(lots)
}

/// `GET /api/v1/artifacts`: the artifacts of the pipelines the token reaches, the
/// newest first, narrowed and cut into pages as the pipelines are.
async fn artifacts(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(listed): Query<pages::Listed>,
) -> Response {
    let who = match access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = listed.check() {
        return refusal.into_response();
    }
    let inner = server.inner.lock().await;
    let mut kept = Vec::new();
    for p in inner.pipelines.iter().rev() {
        if !who.covers(&p.source.repository)
            || p.jobs.iter().all(|j| j.artifacts.is_empty())
            || !listed.keeps(
                &p.source.repository,
                p.branch.as_deref(),
                &p.plan.name,
                || pages::state(outcome(p), p.paused),
            )
        {
            continue;
        }
        for (index, job) in p.jobs.iter().enumerate() {
            let named = |a: &&runix_artifacts::StoredArtifact| listed.keeps_artifact(&a.name);
            kept.extend(job.artifacts.iter().filter(named).map(|a| (p, index, a)));
        }
    }
    let (page, headers) = listed.page(protocol::ARTIFACTS, kept);
    // Those of years, a lot of pipelines at a time: nobody waits for all of them.
    if listed.whole() && page.len() > pages::MOST {
        let mut ids: Vec<u64> = page.iter().map(|(p, ..)| p.id).collect();
        ids.dedup();
        drop(inner);
        let json = [(axum::http::header::CONTENT_TYPE, "application/json")];
        let of = move |_: &Inner, p: &Pipeline| -> Vec<protocol::ArtifactEntry> {
            let jobs = p.jobs.iter().enumerate();
            jobs.flat_map(|(index, job)| job.artifacts.iter().map(move |a| (index, a)))
                .filter(|(_, a)| listed.keeps_artifact(&a.name))
                .map(|(index, a)| entry(p, index, a))
                .collect()
        };
        return (headers, json, by_lots(server, ids, of)).into_response();
    }
    let page: Vec<protocol::ArtifactEntry> = page
        .into_iter()
        .map(|(p, index, artifact)| entry(p, index, artifact))
        .collect();
    drop(inner);
    (headers, Json(page)).into_response()
}

/// An artifact of the job `index` of a pipeline, with where it comes from.
fn entry(
    p: &Pipeline,
    index: usize,
    artifact: &runix_artifacts::StoredArtifact,
) -> protocol::ArtifactEntry {
    protocol::ArtifactEntry {
        pipeline: p.id,
        pipeline_name: p.plan.name.clone(),
        job: index,
        job_id: p.plan.jobs[index].id.clone(),
        repository: p.source.repository.clone(),
        commit: p.source.revision.clone(),
        branch: p.branch.clone(),
        artifact: artifact.clone(),
    }
}

/// What the newest version of an artifact is looked for in.
#[derive(serde::Deserialize)]
struct Newest {
    /// `owner/name`.
    project: Option<String>,
    branch: Option<String>,
    /// The id of the job that kept it.
    job: Option<String>,
}

/// The newest version of the artifact `name` kept by a job that passed, of the
/// pipelines `who` reaches; 404 saying where it was looked for, otherwise.
async fn newest(
    server: &Shared,
    who: &runix_auth::Identity,
    name: &str,
    newest: &Newest,
) -> Result<protocol::ArtifactEntry, Refusal> {
    let inner = server.inner.lock().await;
    for p in inner.pipelines.iter().rev() {
        if p.alone()
            || !who.covers(&p.source.repository)
            || newest.project.as_deref().is_some_and(|project| {
                runix_auth::project_of(&p.source.repository) != project.trim_matches('/')
            })
            || newest
                .branch
                .as_deref()
                .is_some_and(|b| p.branch.as_deref() != Some(b))
        {
            continue;
        }
        for (index, job) in p.jobs.iter().enumerate() {
            let id = &p.plan.jobs[index].id;
            if job.state != JobState::Done(Status::Passed)
                || newest.job.as_ref().is_some_and(|j| j != id)
            {
                continue;
            }
            if let Some(artifact) = job.artifacts.iter().find(|a| a.name == name) {
                return Ok(entry(p, index, artifact));
            }
        }
    }
    let mut place = Vec::new();
    if let Some(project) = &newest.project {
        place.push(format!("project {project}"));
    }
    if let Some(branch) = &newest.branch {
        place.push(format!("branch {branch}"));
    }
    if let Some(job) = &newest.job {
        place.push(format!("job {job}"));
    }
    Err(refuse(
        StatusCode::NOT_FOUND,
        format!(
            "no artifact {name} kept by a job that passed{}",
            if place.is_empty() {
                String::new()
            } else {
                format!(" ({})", place.join(", "))
            }
        ),
    ))
}

/// `GET /api/v1/artifacts/latest/{name}`: the newest version of an artifact.
async fn latest_artifact(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(wanted): Query<Newest>,
) -> Response {
    let who = match access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    match newest(&server, &who, &name, &wanted).await {
        Ok(entry) => Json(entry).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// `GET /api/v1/artifacts/latest/{name}/{*path}`: a file of the newest version of an
/// artifact, at an address that does not change; which pipeline, job and commit it
/// comes from in `X-Runix-Pipeline`, `X-Runix-Job` and `X-Runix-Commit`.
async fn latest_artifact_file(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, path)): Path<(String, String)>,
    Query(wanted): Query<Newest>,
) -> Response {
    let who = match access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let entry = match newest(&server, &who, &name, &wanted).await {
        Ok(entry) => entry,
        Err(refusal) => return refusal.into_response(),
    };
    let mut response =
        artifacts::download(&server, &headers, entry.pipeline, entry.job, &name, &path).await;
    if response.status() == StatusCode::OK {
        let out = response.headers_mut();
        out.insert(
            "x-runix-pipeline",
            axum::http::HeaderValue::from(entry.pipeline),
        );
        for (header, value) in [
            ("x-runix-job", &entry.job_id),
            ("x-runix-commit", &entry.commit),
        ] {
            if let Ok(v) = axum::http::HeaderValue::from_str(value) {
                out.insert(header, v);
            }
        }
    }
    response
}

async fn pipeline(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(how): Query<Brief>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    match inner.pipelines.iter().find(|p| p.id == id) {
        Some(p) => Json(rebuild::view(&inner, p, how.brief)).into_response(),
        None => inner.no_pipeline(id).into_response(),
    }
}

/// `?brief=true`: a pipeline without what the reports of its jobs hold, nor the files of
/// their artifacts.
#[derive(serde::Deserialize, Default)]
struct Brief {
    #[serde(default)]
    brief: bool,
}

/// `?timestamps=true`: each line of a log after when it was written; `?level=warning`:
/// only its lines of that level or worse (`error`, `warning`, `info`, `debug`);
/// `?follow=true` (the API): its lines as they come, until the job ends.
/// `?format=jsonl`: each line as a JSON object ([`protocol::LogEntry`]).
#[derive(serde::Deserialize, Default)]
pub(crate) struct LogText {
    #[serde(default)]
    pub(crate) timestamps: bool,
    #[serde(default)]
    pub(crate) follow: bool,
    #[serde(default)]
    pub(crate) level: Option<String>,
    #[serde(default)]
    pub(crate) format: Option<String>,
}

/// How a log is given: its lines of which level, as text (dated or not) or as JSON.
#[derive(Clone, Copy, Default)]
pub(crate) struct Rendering {
    pub(crate) timestamps: bool,
    pub(crate) least: Option<levels::Level>,
    pub(crate) json: bool,
}

impl LogText {
    /// What it asks; an unknown level or format is refused.
    pub(crate) fn rendering(&self) -> Result<Rendering, String> {
        let least = self
            .level
            .as_deref()
            .filter(|l| !l.is_empty())
            .map(levels::Level::parse)
            .transpose()?;
        let json = match self.format.as_deref().unwrap_or("") {
            "" | "text" => false,
            "jsonl" => true,
            other => return Err(format!("format `{other}`: text or jsonl")),
        };
        Ok(Rendering {
            timestamps: self.timestamps,
            least,
            json,
        })
    }
}

/// How often a followed log looks for new lines.
const FOLLOW_EVERY: Duration = Duration::from_millis(200);

/// The log of a job as it is written: its lines so far, then each new one, until the
/// job is done (or its pipeline is no more, or the one who follows it goes away, or no
/// longer has a valid token that reaches it).
fn follow(
    server: Shared,
    mut holder: access::Holder,
    id: u64,
    job: usize,
    how: Rendering,
) -> Response {
    let (reader, mut writer) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let mut sent = 0;
        while let Some(who) = holder.now(&server) {
            let (text, done) = {
                let inner = server.inner.lock().await;
                let Some(j) = inner
                    .pipelines
                    .iter()
                    .find(|p| p.id == id && who.covers(&p.source.repository))
                    .and_then(|p| p.jobs.get(job))
                else {
                    break;
                };
                let from = sent.min(j.log.len());
                sent = j.log.len();
                let lines = j.log.after(from);
                (
                    log_text(&lines, from, how),
                    matches!(j.state, JobState::Done(_)),
                )
            };
            if !text.is_empty()
                && (writer.write_all(text.as_bytes()).await.is_err()
                    || writer.flush().await.is_err())
            {
                break;
            }
            if done {
                break;
            }
            tokio::time::sleep(FOLLOW_EVERY).await;
        }
        let _ = writer.shutdown().await;
    });
    (
        [
            (axum::http::header::CONTENT_TYPE, log_type(how)),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
            // Not held back by a proxy that buffers (nginx).
            (
                axum::http::header::HeaderName::from_static("x-accel-buffering"),
                "no",
            ),
        ],
        axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(reader)),
    )
        .into_response()
}

/// The job of a route of the API, `/pipelines/{pipeline}/jobs/{job}`: its place in the
/// pipeline, from 0, or its id in the workflow. One that is not there has a place none has:
/// the handler refuses it, once it knows who asks.
pub(crate) struct JobAt(pub(crate) u64, pub(crate) usize);

impl axum::extract::FromRequestParts<Shared> for JobAt {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        server: &Shared,
    ) -> Result<Self, Response> {
        let Path(at): Path<std::collections::HashMap<String, String>> =
            Path::from_request_parts(parts, server)
                .await
                .map_err(IntoResponse::into_response)?;
        let (pipeline, job) = (&at["pipeline"], &at["job"]);
        let Ok(id) = pipeline.parse() else {
            let why = format!("`{pipeline}` is not the number of a pipeline");
            return Err(refuse(StatusCode::BAD_REQUEST, why).into_response());
        };
        if let Ok(place) = job.parse() {
            return Ok(JobAt(id, place));
        }
        let mut inner = server.inner.lock().await;
        let place = (inner.pipeline(id))
            .and_then(|p| p.plan.jobs.iter().position(|planned| planned.id == *job));
        Ok(JobAt(id, place.unwrap_or(usize::MAX)))
    }
}

async fn log(
    State(server): State<Shared>,
    headers: HeaderMap,
    JobAt(id, job): JobAt,
    Query(asked): Query<LogText>,
) -> Response {
    let holder = match access::Holder::of(&server, &headers) {
        Ok(holder) => holder,
        Err(refusal) => return refusal.into_response(),
    };
    let mut inner = server.inner.lock().await;
    let Some(p) = inner.pipeline(id).filter(|p| job < p.jobs.len()) else {
        return refuse(StatusCode::NOT_FOUND, "no such job").into_response();
    };
    let how = match asked.rendering() {
        Ok(how) => how,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, &e).into_response(),
    };
    if asked.follow {
        drop(inner);
        return follow(server.clone(), holder, id, job, how);
    }
    // Nobody waits while it is written out.
    let log = p.jobs[job].log.clone();
    drop(inner);
    let log = match log.whole() {
        Ok(log) => log,
        Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    };
    (
        [(axum::http::header::CONTENT_TYPE, log_type(how))],
        log_text(&log, 0, how),
    )
        .into_response()
}

/// `GET /api/v1/pipelines/{id}/coverage`: the lines its jobs ran, together, and those they
/// did not. No file without a report.
async fn pipeline_coverage(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let reports: Vec<_> = {
        let inner = server.inner.lock().await;
        let Some(p) = inner.pipelines.iter().find(|p| p.id == id) else {
            return inner.no_pipeline(id).into_response();
        };
        p.jobs.iter().filter_map(|j| j.coverage.clone()).collect()
    };
    let all = aside(move || folded::covered(reports.iter())).await;
    Json(all.map(|all| all.told()).unwrap_or_default()).into_response()
}

async fn pipeline_log(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(asked): Query<LogText>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let mut inner = server.inner.lock().await;
    let absent = inner.no_pipeline(id);
    let Some(p) = inner.pipeline(id) else {
        return absent.into_response();
    };
    let how = match asked.rendering() {
        Ok(how) => how,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, &e).into_response(),
    };
    // Nobody waits while it is written out.
    let p = p.clone();
    drop(inner);
    (
        [(axum::http::header::CONTENT_TYPE, log_type(how))],
        pipeline_text(&p, how),
    )
        .into_response()
}

/// The lines of the logs of the jobs of a pipeline, in the order they were written,
/// whatever job wrote them: each with its job and its number in the log of that job.
/// A line kept before lines were dated takes the time of the dated line before it in
/// its job; the jobs keep their order between lines of the same time.
fn merged<'a>(logs: &'a [Cow<'_, [Line]>]) -> Vec<(usize, usize, &'a Line)> {
    let mut lines: Vec<(u64, usize, usize, &Line)> = Vec::new();
    for (job, log) in logs.iter().enumerate() {
        let mut last = 0;
        for (i, line) in log.iter().enumerate() {
            last = line.at.unwrap_or(last);
            lines.push((last, job, i + 1, line));
        }
    }
    lines.sort_by_key(|&(at, job, number, _)| (at, job, number));
    lines
        .into_iter()
        .map(|(_, job, number, line)| (job, number, line))
        .collect()
}

/// The log of a pipeline as text: each line of [`merged`] after its job (`build   out |
/// …`), as [`log_text`] gives the log of a job; as JSON, each entry names its job.
pub(crate) fn pipeline_text(p: &Pipeline, how: Rendering) -> String {
    let logs: Vec<Cow<[Line]>> = p.jobs.iter().map(|j| j.log.lines()).collect();
    let lines = merged(&logs);
    let width = lines
        .iter()
        .map(|(job, _, _)| p.plan.jobs[*job].id.chars().count())
        .max()
        .unwrap_or(0);
    let mut text = String::new();
    for (job, number, line) in lines
        .into_iter()
        .filter(|(_, _, l)| how.least.is_none_or(|least| levels::level(l) >= least))
    {
        let id = &p.plan.jobs[job].id;
        if how.json {
            let mut entry = structured::entry(number, line);
            entry.job = Some(id.clone());
            text.push_str(&serde_json::to_string(&entry).expect("an entry serializes"));
            text.push('\n');
            continue;
        }
        if how.timestamps {
            let at = line.at.map(instant).unwrap_or_default();
            text.push_str(&format!("{at:<24} "));
        }
        let mark = structured::stream_name(line.stream);
        text.push_str(&format!("{id:<width$}  {mark:>5} | {}\n", line.text));
    }
    text
}

async fn job_history(
    State(server): State<Shared>,
    headers: HeaderMap,
    JobAt(id, job): JobAt,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let inner = server.inner.lock().await;
    let Some(p) = inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .filter(|p| job < p.jobs.len())
    else {
        return refuse(StatusCode::NOT_FOUND, "no such job").into_response();
    };
    Json(runs(&inner.pipelines, p, job)).into_response()
}

async fn job_diagnosis(
    State(server): State<Shared>,
    headers: HeaderMap,
    JobAt(id, job): JobAt,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    server.bring_log(id, job).await;
    let inner = server.inner.lock().await;
    let Some((p, j)) = inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .and_then(|p| Some((p, p.jobs.get(job)?)))
    else {
        return refuse(StatusCode::NOT_FOUND, "no such job").into_response();
    };
    let planned = &p.plan.jobs[job];
    match diagnose::diagnose(planned, &j.state, &j.log.lines(), j.usage.as_ref()) {
        Some(diagnosis) => Json(diagnosis).into_response(),
        None => refuse(
            StatusCode::CONFLICT,
            format!(
                "{} did not end badly: there is nothing to diagnose",
                planned.id
            ),
        )
        .into_response(),
    }
}

/// How many runs of a job its history keeps.
pub(crate) const HISTORY: usize = 30;

/// The runs of a job, newest first, its own among them: the job of the same id in the
/// pipelines of the same name of the same repository.
pub(crate) fn runs(pipelines: &[Pipeline], of: &Pipeline, job: usize) -> Vec<protocol::JobRun> {
    let id = &of.plan.jobs[job].id;
    let mut runs: Vec<protocol::JobRun> = pipelines
        .iter()
        .filter(|p| p.source.repository == of.source.repository && p.plan.name == of.plan.name)
        .filter_map(|p| {
            let index = p.plan.jobs.iter().position(|j| &j.id == id)?;
            let run = p.jobs.get(index)?;
            Some(protocol::JobRun {
                pipeline: p.id,
                job: index,
                branch: p.branch.clone(),
                state: run.state.clone(),
                attempts: run.attempts,
                agent: run.agent.clone(),
                started_at: run.started.map(epoch_millis),
                ended_at: run.ended.map(epoch_millis),
            })
        })
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r.pipeline));
    runs.truncate(HISTORY);
    runs
}

/// A log as text: each line after the stream it came from (`  out | …`), and after
/// when it was written with `timestamps` (`2026-12-06T08:40:01.123Z   out | …`; blank
/// for a line kept before lines were dated); with `least`, only the lines of that level
/// or worse; with `json`, a [`protocol::LogEntry`] a line. `log` starts after line
/// `before` of the whole log.
pub(crate) fn log_text(log: &[Line], before: usize, how: Rendering) -> String {
    let mut text = String::new();
    for (number, line) in log
        .iter()
        .enumerate()
        .map(|(i, l)| (before + i + 1, l))
        .filter(|(_, l)| how.least.is_none_or(|least| levels::level(l) >= least))
    {
        if how.json {
            let entry = structured::entry(number, line);
            text.push_str(&serde_json::to_string(&entry).expect("an entry serializes"));
            text.push('\n');
            continue;
        }
        if how.timestamps {
            let at = line.at.map(instant).unwrap_or_default();
            text.push_str(&format!("{at:<24} "));
        }
        let mark = structured::stream_name(line.stream);
        text.push_str(&format!("{mark:>5} | {}\n", line.text));
    }
    text
}

/// The type of a log as [`log_text`] gives it.
pub(crate) fn log_type(how: Rendering) -> &'static str {
    if how.json {
        "application/x-ndjson"
    } else {
        "text/plain; charset=utf-8"
    }
}

/// Milliseconds since 1970, as `2026-12-06T08:40:01.123Z`.
pub fn instant(ms: u64) -> String {
    let seconds = guard::iso8601(ms / 1000);
    format!("{}.{:03}Z", seconds.trim_end_matches('Z'), ms % 1000)
}

async fn agents(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let who = match access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist_quietly(&mut inner).await;
    let taken = room::taken(&inner.agents, &inner.pipelines);
    Json(
        inner
            .agents
            .iter()
            .zip(taken)
            .filter(|(a, _)| a.managed_by(&who))
            .map(|(a, taken)| agent_view(a, taken))
            .collect::<Vec<_>>(),
    )
    .into_response()
}

/// An agent, as the API shows it; `taken`: what the jobs it runs hold of its machine.
pub(crate) fn agent_view(a: &Agent, taken: runix_scheduler::Taken) -> AgentView {
    AgentView {
        cpus: a.profile.machine.cpus,
        memory: a.profile.machine.memory,
        gpus: a.profile.machine.gpus,
        reserved: protocol::Reserved {
            cpus: taken.cpus,
            memory: taken.memory,
            disk: taken.disk,
            gpus: taken.gpus,
        },
        projects: a.projects.clone(),
        id: a.id.clone(),
        name: a.name.clone(),
        execution: a.profile.machine.execution.clone(),
        platform: a.profile.machine.platform.clone(),
        architecture: a.profile.machine.architecture.clone(),
        pools: a.profile.pools.clone(),
        capacity: a.capacity,
        running: a.running.len(),
        online: a.online,
        last_seen: a.last_heard(),
        clock: a.clock(),
        capabilities: a.profile.capabilities.clone(),
        organisations: a.organisations.clone(),
        paused: a.paused,
        quarantine: a.settings.quarantine.clone(),
        noncompliant: a.noncompliant.clone(),
        machine: a.machine.clone(),
        presence: a.online_periods(epoch_millis(SystemTime::now())),
        renewed_at: a.renewed_at,
        certificate: a
            .certificate
            .map(|c| c.iter().map(|b| format!("{b:02x}")).collect()),
        tags: a.profile.tags.clone(),
        group: a.group.as_ref().map(|g| g.name.clone()),
        group_paused: a.paused_group().is_some(),
    }
}
