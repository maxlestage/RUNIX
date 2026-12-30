//! The database of a RUNIX server: PostgreSQL, through SQLx. It keeps the agents that
//! registered (only the SHA-256 of their secret), the pipelines with their plan, the
//! state of every job and the lines of their logs, so that a server that restarts
//! carries on where it was: the agents keep their credentials, the jobs their state.
//!
//! The schema is in `migrations/`, applied when the server connects.

use runix_runner::protocol::{
    AgentSettings, AuditEntry, JobState, Line, Release, Source, StoredArtifact, Tool,
};
use runix_runner_agent::Profile;
pub use runix_secrets::Sealed;
use runix_workflow::Plan;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::types::Json;
use sqlx::{Executor, Row};

pub use sqlx::Error;

/// An agent, as it is kept.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRow {
    pub id: String,
    /// Its order of registration.
    pub seq: u64,
    pub name: String,
    /// SHA-256 of its secret.
    pub secret: [u8; 32],
    /// SHA-256 of the secret it renewed, still accepted until it uses the new one.
    pub previous: Option<[u8; 32]>,
    /// When it last renewed its secret (seconds since the epoch).
    pub renewed_at: Option<u64>,
    /// SHA-256 of the certificate it registered with (mutual TLS), to which it is bound.
    pub certificate: Option<[u8; 32]>,
    pub profile: Profile,
    pub capacity: usize,
    /// The organisations it is reserved to; none when it is shared.
    pub organisations: Vec<String>,
    /// The projects it is reserved to (`acme/api`), as it is to its organisations.
    pub projects: Vec<String>,
    /// It takes no new job.
    pub paused: bool,
    /// When it was revoked (seconds since the epoch): it is refused.
    pub revoked_at: Option<u64>,
    /// It left by itself (an ephemeral agent, once it ran its job) rather than being
    /// revoked.
    pub left: bool,
    /// The periods it was online that ended, [from, to) in milliseconds since 1970.
    pub presence: Vec<(u64, u64)>,
    /// What the server changed of it, apart from what its machine registered (the rest of
    /// this row).
    pub settings: AgentSettings,
}

/// A runner group, as it is kept: its machines are those whose settings name it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupRow {
    pub name: String,
    /// The organisations its machines are reserved to; none when it reserves nothing.
    pub organisations: Vec<String>,
    /// The projects they are reserved to, as they are to its organisations.
    pub projects: Vec<String>,
    /// Its machines take no new job.
    pub paused: bool,
}

/// A request sent with an `Idempotency-Key`, and its answer once it has one, as it is
/// kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdempotentAnswer {
    /// Who sent it: the name of its token.
    pub caller: String,
    pub key: String,
    /// SHA-256 of the request: its method, its path and its body.
    pub request: [u8; 32],
    /// None while the request is begun and not answered; its type and body are empty.
    pub status: Option<u16>,
    pub content_type: String,
    pub body: Vec<u8>,
    /// What it was on, as the audit trail says it (`pipeline 12`).
    pub object: Option<String>,
    /// Seconds since 1970.
    pub created_at: u64,
}

/// A pipeline, as it is kept.
#[derive(Clone, Debug, PartialEq)]
pub struct PipelineRow {
    pub id: u64,
    pub source: Source,
    /// The branch it runs for, if any.
    pub branch: Option<String>,
    /// The Git tag it runs for, if any.
    pub tag: Option<String>,
    /// The pipeline it replays.
    pub replay_of: Option<u64>,
    /// How it was asked for, for a replay in part or on machines chosen for it.
    pub rebuild: Option<runix_runner::protocol::Rebuild>,
    pub plan: Plan,
    pub approve: Vec<String>,
    /// None of its jobs is handed out.
    pub paused: bool,
    /// It waits for an approval (a pull request from a fork): paused until then.
    pub held: bool,
    /// The pull request it tests.
    pub pull_request: Option<u64>,
    /// That pull request comes from a fork.
    pub fork: bool,
    /// Where its status is reported, at the Git forge.
    pub status_url: Option<String>,
    /// Where the comment of its pull request goes.
    pub comments_url: Option<String>,
    /// The SHA-256 of the text of its workflow; none for a replay, a debug run or a
    /// deployment, which no workflow of the repository made.
    pub workflow: Option<String>,
    /// Where it comes from, as far as the server saw, and its provenance once signed:
    /// JSON the server reads.
    pub proven: Option<serde_json::Value>,
    pub attested: Option<serde_json::Value>,
    /// What the comment of its pull request says of it: the branch it targets and what it
    /// changes, JSON the server reads.
    pub proposal: Option<serde_json::Value>,
    /// The forge has not taken yet the status of its end, nor its comment.
    pub untold_status: bool,
    pub untold_comment: bool,
    /// Whose request made it, and the `Idempotency-Key` it had, if any.
    pub asked: Option<(String, String)>,
}

/// Environments, deployments and incidents to write together, all of them or none.
#[derive(Default)]
pub struct Journal<'a> {
    pub environments: Vec<&'a runix_deploy::Environment>,
    /// Each with whose request made it and the `Idempotency-Key` it had, if any.
    pub deployments: Vec<(&'a runix_deploy::Deployment, Option<&'a (String, String)>)>,
    pub incidents: Vec<&'a runix_deploy::Incident>,
}

impl Journal<'_> {
    async fn write(&self, connection: &mut sqlx::PgConnection) -> Result<(), Error> {
        for env in &self.environments {
            sqlx::query(
                "INSERT INTO environments (name, body) VALUES ($1, $2)
                 ON CONFLICT (name) DO UPDATE SET body = $2, updated_at = now()",
            )
            .bind(&env.name)
            .bind(Json(env))
            .execute(&mut *connection)
            .await?;
        }
        for (d, asked) in &self.deployments {
            sqlx::query(
                "INSERT INTO deployments (id, body, asked_by, asked_key) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (id) DO UPDATE SET body = $2, updated_at = now()",
            )
            .bind(int(d.id))
            .bind(Json(d))
            .bind(asked.map(|(by, _)| by))
            .bind(asked.map(|(_, key)| key))
            .execute(&mut *connection)
            .await?;
        }
        for i in &self.incidents {
            sqlx::query(
                "INSERT INTO incidents (id, body) VALUES ($1, $2)
                 ON CONFLICT (id) DO UPDATE SET body = $2, updated_at = now()",
            )
            .bind(int(i.id))
            .bind(Json(i))
            .execute(&mut *connection)
            .await?;
        }
        Ok(())
    }
}

/// A job of a pipeline, as it is kept.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct JobRow {
    pub state: JobState,
    pub agent_id: Option<String>,
    pub agent: Option<String>,
    pub attempts: u32,
    pub waiting: Option<String>,
    pub artifacts: Vec<StoredArtifact>,
    pub tools: Vec<Tool>,
    pub tests: Vec<runix_tests::TestCase>,
    /// Its code coverage, from its reports.
    pub coverage: Option<runix_tests::coverage::Coverage>,
    /// What the analysis of its code found.
    pub findings: Option<runix_tests::sarif::Findings>,
    /// What its tests let through.
    pub mutants: Option<runix_tests::mutants::Mutants>,
    /// What it gave to the jobs that depend on it.
    pub outputs: std::collections::BTreeMap<String, String>,
    /// What it measured.
    pub measures: Option<runix_tests::measures::Measures>,
    /// What its cache decided, when it keeps one.
    pub cache: Option<runix_cache::Note>,
    /// What its steps consumed on their machine, when it was measured.
    pub usage: Option<runix_executor::Usage>,
    /// The toolchains it was given, at the versions installed for it.
    pub toolchains: Vec<runix_executor::UsedToolchain>,
    /// The images it ran.
    pub images: Vec<runix_executor::UsedImage>,
    /// Built from nothing, for a `reproducible:` job.
    pub clean: bool,
    /// Lines of its log received from the agent of its current attempt (to take a batch
    /// sent again only once).
    pub received: u64,
    /// When it was queued, taken by a machine, and done (milliseconds since 1970).
    pub queued_at: Option<u64>,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
}

/// How many jobs are written by one request to the database: the server waits for the
/// answer of each, and every request with it.
const AT_ONCE: usize = 1000;

/// How many pipelines are read from the database at once.
const TOGETHER: usize = 200;

/// How many times [`TOGETHER`] of them are read at the same time, at most: making them out
/// is most of the work, and a machine has several processors.
const AHEAD: usize = 4;

/// The pipelines being read ([`Db::read_pipelines`]).
pub struct Reading {
    db: Db,
    /// Those not asked for yet, from one to another.
    left: std::collections::VecDeque<(i64, i64)>,
    /// Those asked for, in their order.
    coming: std::collections::VecDeque<tokio::task::JoinHandle<Result<Vec<Stored>, Error>>>,
    ahead: usize,
    /// With the logs, even those of which all that is asked was said.
    logs: bool,
}

impl Reading {
    /// The next ones, in the order they were submitted; none after the last.
    pub async fn next(&mut self) -> Result<Option<Vec<Stored>>, Error> {
        while self.coming.len() < self.ahead
            && let Some((from, to)) = self.left.pop_front()
        {
            let (db, logs) = (self.db.clone(), self.logs);
            self.coming.push_back(tokio::spawn(async move {
                db.pipelines_between(from, to, logs).await
            }));
        }
        match self.coming.pop_front() {
            None => Ok(None),
            Some(some) => match some.await {
                Ok(some) => some.map(Some),
                Err(e) => Err(Error::Io(std::io::Error::other(e))),
            },
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        for asked in &self.coming {
            asked.abort();
        }
    }
}

/// Rows, by pipeline.
type Rows = std::collections::HashMap<i64, Vec<sqlx::postgres::PgRow>>;

/// What pipelines are made of beside themselves.
struct Parts {
    jobs: Rows,
    lines: Rows,
    chunks: Rows,
    logs: Rows,
}

/// A pipeline with its jobs and their logs.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub pipeline: PipelineRow,
    /// Each with the lines of its log that are not packed: those after them.
    pub jobs: Vec<(JobRow, Vec<Line>)>,
    /// For each job, the first lines of its log, kept compressed.
    pub packed: Vec<Option<Packed>>,
}

impl Stored {
    /// The whole log of job `index`.
    pub fn log(&self, index: usize) -> Result<Vec<Line>, Error> {
        let mut log = match self.packed.get(index) {
            Some(Some(packed)) => packed.open()?,
            _ => Vec::new(),
        };
        if let Some((_, lines)) = self.jobs.get(index) {
            log.extend_from_slice(lines);
        }
        Ok(log)
    }
}

/// The part of the log of a job kept compressed: its first `lines` lines, `raw` bytes
/// as JSON lines, `data` once compressed.
#[derive(Clone, PartialEq, Eq)]
pub struct Packed {
    pub lines: usize,
    pub raw: u64,
    /// None when it was left in the database ([`Db::read_pipelines`], [`Db::log`]).
    pub data: Option<std::sync::Arc<[u8]>>,
    /// What it takes compressed.
    pub stored: u64,
    /// What was found in these lines ([`Db::say_log`]).
    pub said: Option<serde_json::Value>,
}

impl Packed {
    /// Lines, packed.
    pub fn of(lines: &[Line]) -> Result<Packed, Error> {
        Packed::by(lines, flate2::Compression::default())
    }

    /// Lines, packed at once, for those that come while a job runs.
    fn quickly(lines: &[Line]) -> Result<Packed, Error> {
        Packed::by(lines, flate2::Compression::fast())
    }

    fn by(lines: &[Line], how: flate2::Compression) -> Result<Packed, Error> {
        let (raw, data) = compress(lines, how)?;
        Ok(Packed::new(lines.len(), raw, data))
    }

    fn new(lines: usize, raw: u64, data: Vec<u8>) -> Packed {
        Packed {
            lines,
            raw,
            stored: data.len() as u64,
            data: Some(data.into()),
            said: None,
        }
    }

    /// Its lines.
    pub fn open(&self) -> Result<Vec<Line>, Error> {
        match &self.data {
            Some(data) => decompress(data),
            None => Err(Error::Decode("a log left in the database".into())),
        }
    }
}

impl std::fmt::Debug for Packed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} lines, {} bytes in {}",
            self.lines, self.raw, self.stored
        )
    }
}

/// Lines as JSON lines, compressed with gzip.
fn compress(lines: &[Line], how: flate2::Compression) -> Result<(u64, Vec<u8>), Error> {
    use std::io::Write;
    let mut raw = Vec::new();
    for line in lines {
        serde_json::to_writer(&mut raw, line)
            .map_err(|e| Error::Decode(format!("a compressed log: {e}").into()))?;
        raw.push(b'\n');
    }
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), how);
    gz.write_all(&raw)
        .and_then(|()| gz.finish())
        .map(|data| (raw.len() as u64, data))
        .map_err(|e| Error::Decode(format!("a compressed log: {e}").into()))
}

/// The lines [`compress`] packed, or several of them end to end.
fn decompress(data: &[u8]) -> Result<Vec<Line>, Error> {
    use std::io::BufRead;
    let mut lines = Vec::new();
    for line in std::io::BufReader::new(flate2::read::MultiGzDecoder::new(data)).lines() {
        let line = line.map_err(|e| Error::Decode(format!("a compressed log: {e}").into()))?;
        lines.push(
            serde_json::from_str(&line)
                .map_err(|e| Error::Decode(format!("a compressed log: {e}").into()))?,
        );
    }
    Ok(lines)
}

/// How long a job took on a machine, when it passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationRow {
    pub repository: String,
    pub pipeline: String,
    pub job: String,
    pub machine: String,
    pub millis: u64,
}

/// A result of a job that ran: passed, or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutcomeRow {
    pub repository: String,
    pub pipeline: String,
    pub job: String,
    pub passed: bool,
}

/// The results of a job kept in the database (the scheduler reads as many).
pub const OUTCOMES_KEPT: i64 = 10;

/// A machine holds the cache of a job, since `kept_at` (seconds since 1970).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheRow {
    pub repository: String,
    pub pipeline: String,
    pub job: String,
    pub machine: String,
    pub kept_at: u64,
}

/// An entry of the shared cache: the last result of a job, for a system and an
/// architecture, as `runix_cache` records it (`entry`), since `recorded_at` (seconds
/// since 1970).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedCacheRow {
    pub repository: String,
    pub job: String,
    pub platform: String,
    pub architecture: String,
    pub entry: serde_json::Value,
    pub recorded_at: u64,
}

/// The runs of a job on a machine kept in the database (the scheduler reads as many).
pub const DURATIONS_KEPT: i64 = 5;

/// A node of a cluster, as it last said.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeRow {
    pub name: String,
    /// Where it answers.
    pub address: String,
    /// `leader` or `standby`.
    pub role: String,
    /// Since it last said so.
    pub seen: std::time::Duration,
    /// Since it started.
    pub up: std::time::Duration,
}

/// The key of the advisory lock the leader of a cluster holds.
const LEADER: i64 = 0x0052_554e_4958;

/// Being the leader of the nodes on a database: the advisory lock, held by a
/// connection of its own. When the node dies, its connection closes and PostgreSQL
/// releases the lock: another node takes it.
pub struct Leadership {
    connection: sqlx::PgConnection,
}

impl Leadership {
    /// The leadership, if no other node holds it now.
    pub async fn take(url: &str) -> Result<Option<Leadership>, Error> {
        use sqlx::Connection;
        let mut connection = sqlx::PgConnection::connect(url).await?;
        let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(LEADER)
            .fetch_one(&mut connection)
            .await?;
        Ok(got.then_some(Leadership { connection }))
    }

    /// Still held: the connection that holds the lock answers.
    pub async fn held(&mut self) -> bool {
        sqlx::query("SELECT 1")
            .execute(&mut self.connection)
            .await
            .is_ok()
    }
}

/// A connection pool to the database.
#[derive(Clone, Debug)]
pub struct Db {
    pool: PgPool,
    /// Until when it is not reached, by a fault of the lab: in milliseconds since 1970.
    lost: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// Whether a fault of the lab hides the database now.
fn is_lost(until: &std::sync::atomic::AtomicU64) -> bool {
    let until = until.load(std::sync::atomic::Ordering::Relaxed);
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
    };
    until > 0 && u128::from(until) > now()
}

fn int(n: impl TryInto<i64>) -> i64 {
    n.try_into().unwrap_or(i64::MAX)
}

fn int32(n: impl TryInto<i32>) -> i32 {
    n.try_into().unwrap_or(i32::MAX)
}

fn decode<T: serde::de::DeserializeOwned>(
    what: &str,
    value: serde_json::Value,
) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|e| Error::Decode(format!("{what}: {e}").into()))
}

/// What changed in a job since it was last written: its row, the lines of its log from
/// `first` on.
pub struct JobChange<'a> {
    pub index: usize,
    pub id: &'a str,
    pub row: Option<JobRow>,
    pub first: usize,
    pub lines: &'a [Line],
}

/// The database cannot write now (no connection, it broke, it stops or starts, its disk is
/// full), whatever is written: later, it may. Not an answer about what was written.
pub fn away(error: &Error) -> bool {
    match error {
        Error::Io(_)
        | Error::Tls(_)
        | Error::Protocol(_)
        | Error::PoolTimedOut
        | Error::PoolClosed
        | Error::WorkerCrashed => true,
        // The classes of its codes: connection, transaction undone, resources, operator
        // intervention, system; and a server that only reads.
        Error::Database(e) => e.code().is_some_and(|code| {
            code == "25006"
                || ["08", "40", "53", "57", "58"]
                    .iter()
                    .any(|class| code.starts_with(class))
        }),
        _ => false,
    }
}

/// A session of the web interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebSession {
    /// The SHA-256 of its cookie.
    pub secret: Vec<u8>,
    pub who: runix_auth::Identity,
    /// The SHA-256 of the token it was opened with, or of the settings of the identity
    /// provider.
    pub opened_with: Vec<u8>,
    pub provider: bool,
    /// How long it still lasts.
    pub left: std::time::Duration,
}

/// A repository whose Git webhook tells what happens in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Hooked {
    pub repository: String,
    /// What the webhook said of it.
    pub about: serde_json::Value,
    /// Where all its branches and its tags were is known.
    pub heads: bool,
    /// All its open pull requests are known.
    pub proposals: bool,
}

impl Db {
    /// Connects, and brings the schema up to date.
    pub async fn connect(url: &str) -> Result<Db, Error> {
        let options: PgConnectOptions = url.parse()?;
        let lost = std::sync::Arc::<std::sync::atomic::AtomicU64>::default();
        let (held, new) = (lost.clone(), lost.clone());
        let pool = PgPoolOptions::new()
            .max_connections(8)
            // Lost by a fault of the lab: as when nothing listens there any more.
            .before_acquire(move |_, _| {
                let there = !is_lost(&held);
                Box::pin(async move { Ok(there) })
            })
            .after_connect(move |_, _| {
                let lost = is_lost(&new);
                Box::pin(async move {
                    if lost {
                        return Err(Error::Io(std::io::ErrorKind::ConnectionRefused.into()));
                    }
                    Ok(())
                })
            })
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect_with(options.application_name(APPLICATION))
            .await?;
        match sqlx::migrate!("./migrations").run(&pool).await {
            Err(sqlx::migrate::MigrateError::VersionMissing(n)) => Err(Error::Configuration(
                format!(
                    "a later RUNIX wrote this database (its migration {n} is unknown to this \
                     version): start that version, or restore the backup made before the upgrade"
                )
                .into(),
            )),
            done => {
                done?;
                Ok(Db { pool, lost })
            }
        }
    }

    /// A fault of the lab: the database is not reached until then (milliseconds since 1970;
    /// 0: it is there).
    pub fn lose(&self, until: u64) {
        self.lost.store(until, std::sync::atomic::Ordering::Relaxed);
    }

    /// Connects, leaving the schema as it is (to back it up before an upgrade).
    pub async fn connect_as_is(url: &str) -> Result<Db, Error> {
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect(url)
            .await?;
        Ok(Db {
            pool,
            lost: Default::default(),
        })
    }

    pub async fn save_agent(&self, agent: &AgentRow) -> Result<(), Error> {
        upsert_agent(&self.pool, agent).await
    }

    /// An agent registered with the code of an invitation: it is kept and the invitation
    /// is taken, both or neither.
    pub async fn enrol(
        &self,
        agent: &AgentRow,
        invitation: &runix_auth::InvitationInfo,
        hash: &[u8],
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        upsert_agent(&mut *tx, agent).await?;
        upsert_invitation(&mut *tx, invitation, hash).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every agent, in the order they registered.
    pub async fn agents(&self) -> Result<Vec<AgentRow>, Error> {
        let rows = sqlx::query(
            "SELECT id, seq, name, secret_sha256, profile, capacity, organisations, paused,
                    revoked_at, presence, previous_sha256, renewed_at, left_by_itself,
                    certificate_sha256, projects, settings
             FROM agents ORDER BY seq",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let secret: Vec<u8> = row.try_get("secret_sha256")?;
                let previous: Option<Vec<u8>> = row.try_get("previous_sha256")?;
                let certificate: Option<Vec<u8>> = row.try_get("certificate_sha256")?;
                Ok(AgentRow {
                    id: row.try_get("id")?,
                    seq: u64::try_from(row.try_get::<i64, _>("seq")?).unwrap_or(0),
                    name: row.try_get("name")?,
                    secret: secret
                        .try_into()
                        .map_err(|_| Error::Decode("secret_sha256: not 32 bytes".into()))?,
                    previous: previous
                        .map(|p| p.try_into())
                        .transpose()
                        .map_err(|_| Error::Decode("previous_sha256: not 32 bytes".into()))?,
                    renewed_at: row
                        .try_get::<Option<i64>, _>("renewed_at")?
                        .and_then(|t| u64::try_from(t).ok()),
                    certificate: certificate
                        .map(|c| c.try_into())
                        .transpose()
                        .map_err(|_| Error::Decode("certificate_sha256: not 32 bytes".into()))?,
                    profile: decode("profile", row.try_get("profile")?)?,
                    capacity: usize::try_from(row.try_get::<i32, _>("capacity")?).unwrap_or(1),
                    organisations: decode("organisations", row.try_get("organisations")?)?,
                    projects: decode("projects", row.try_get("projects")?)?,
                    paused: row.try_get("paused")?,
                    revoked_at: row
                        .try_get::<Option<i64>, _>("revoked_at")?
                        .and_then(|t| u64::try_from(t).ok()),
                    left: row.try_get("left_by_itself")?,
                    presence: decode("presence", row.try_get("presence")?)?,
                    settings: decode("settings", row.try_get("settings")?)?,
                })
            })
            .collect()
    }

    /// A new pipeline and its jobs, in one transaction.
    pub async fn add_pipeline(&self, pipeline: &PipelineRow, jobs: &[JobRow]) -> Result<(), Error> {
        self.add_deploying(pipeline, jobs, &Journal::default())
            .await
    }

    /// A new pipeline that deploys, its jobs, and what the journal says of it, in one
    /// transaction: a server killed meanwhile leaves neither a deployment that runs and
    /// that the journal does not know, nor one there whose pipeline is not.
    pub async fn add_deploying(
        &self,
        pipeline: &PipelineRow,
        jobs: &[JobRow],
        journal: &Journal<'_>,
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO pipelines (id, name, repository, revision, plan, approve, branch, replay_of, paused, pull_request, fork, status_url, comments_url, tag, workflow, held, proven, attested, rebuild, proposal, untold_status, untold_comment, asked_by, asked_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24)",
        )
        .bind(int(pipeline.id))
        .bind(&pipeline.plan.name)
        .bind(&pipeline.source.repository)
        .bind(&pipeline.source.revision)
        .bind(Json(&pipeline.plan))
        .bind(Json(&pipeline.approve))
        .bind(&pipeline.branch)
        .bind(pipeline.replay_of.map(int))
        .bind(pipeline.paused)
        .bind(pipeline.pull_request.map(int))
        .bind(pipeline.fork)
        .bind(&pipeline.status_url)
        .bind(&pipeline.comments_url)
        .bind(&pipeline.tag)
        .bind(&pipeline.workflow)
        .bind(pipeline.held)
        .bind(pipeline.proven.as_ref().map(Json))
        .bind(pipeline.attested.as_ref().map(Json))
        .bind(pipeline.rebuild.as_ref().map(Json))
        .bind(pipeline.proposal.as_ref().map(Json))
        .bind(pipeline.untold_status)
        .bind(pipeline.untold_comment)
        .bind(pipeline.asked.as_ref().map(|(by, _)| by))
        .bind(pipeline.asked.as_ref().map(|(_, key)| key))
        .execute(&mut *tx)
        .await?;
        let jobs: Vec<(usize, &str, &JobRow)> = jobs
            .iter()
            .enumerate()
            .map(|(index, job)| {
                let id = pipeline.plan.jobs.get(index).map_or("", |j| j.id.as_str());
                (index, id, job)
            })
            .collect();
        for some in jobs.chunks(AT_ONCE) {
            upsert_jobs(&mut *tx, pipeline.id, some).await?;
        }
        journal.write(&mut tx).await?;
        tx.commit().await
    }

    /// The new state of job `index` of a pipeline already added; `id` is its id in the plan.
    pub async fn save_job(
        &self,
        pipeline: u64,
        index: usize,
        id: &str,
        job: &JobRow,
    ) -> Result<(), Error> {
        upsert_jobs(&self.pool, pipeline, &[(index, id, job)]).await
    }

    /// What changed in the jobs of a pipeline, all of it or nothing: a server killed
    /// meanwhile leaves neither a job that ended without its last lines, nor one that
    /// waits for ever for a job that failed.
    pub async fn save_jobs(&self, pipeline: u64, changes: &[JobChange<'_>]) -> Result<(), Error> {
        // One thing to write, as most often: it is all of it or nothing by itself.
        match changes {
            [] => return Ok(()),
            [change] if change.lines.is_empty() => {
                let Some(row) = &change.row else {
                    return Ok(());
                };
                let job = (change.index, change.id, row);
                return upsert_jobs(&self.pool, pipeline, &[job]).await;
            }
            [change] if change.row.is_none() => {
                let lines = (change.index, change.first, change.lines);
                return insert_lines(&self.pool, pipeline, &[lines]).await;
            }
            _ => {}
        }
        let mut tx = self.pool.begin().await?;
        for some in changes.chunks(AT_ONCE) {
            let jobs: Vec<(usize, &str, &JobRow)> = some
                .iter()
                .filter_map(|c| Some((c.index, c.id, c.row.as_ref()?)))
                .collect();
            upsert_jobs(&mut *tx, pipeline, &jobs).await?;
            let lines: Vec<(usize, usize, &[Line])> =
                some.iter().map(|c| (c.index, c.first, c.lines)).collect();
            insert_lines(&mut *tx, pipeline, &lines).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Lines of the log of a job, numbered from `first`.
    pub async fn add_lines(
        &self,
        pipeline: u64,
        index: usize,
        first: usize,
        lines: &[Line],
    ) -> Result<(), Error> {
        insert_lines(&self.pool, pipeline, &[(index, first, lines)]).await
    }

    /// Keeps the log of job `index` compressed, in one piece: its lines written since join
    /// those already packed, then go. `None` when it had none to pack.
    pub async fn pack_lines(&self, pipeline: u64, index: usize) -> Result<Option<Packed>, Error> {
        let mut tx = self.pool.begin().await?;
        let before = sqlx::query(
            "SELECT lines, raw, data FROM job_logs WHERE pipeline = $1 AND index = $2 FOR UPDATE",
        )
        .bind(int(pipeline))
        .bind(int32(index))
        .fetch_optional(&mut *tx)
        .await?;
        let before = before.as_ref().map(packed_of).transpose()?;
        let known = before.as_ref().map_or(0, |p| p.lines);
        // Written by a server of before.
        let rows = sqlx::query(
            "SELECT line, stream, text, at FROM job_lines
             WHERE pipeline = $1 AND index = $2 AND line >= $3 ORDER BY line",
        )
        .bind(int(pipeline))
        .bind(int32(index))
        .bind(int32(known))
        .fetch_all(&mut *tx)
        .await?;
        let chunks = sqlx::query(
            "SELECT first, lines, raw, data FROM job_chunks
             WHERE pipeline = $1 AND index = $2 AND first + lines > $3 ORDER BY first",
        )
        .bind(int(pipeline))
        .bind(int32(index))
        .bind(int32(known))
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() && chunks.is_empty() {
            return Ok(None);
        }
        let chunks = chunks.iter().map(chunk_of).collect::<Result<Vec<_>, _>>()?;
        let packed = match rows
            .is_empty()
            .then(|| end_to_end(before.as_ref(), &chunks))
        {
            Some(Some(packed)) => packed,
            _ => {
                let mut log = before.map_or_else(|| Ok(Vec::new()), |p| p.open())?;
                for row in rows {
                    // In order, without a gap: a line missing ends what can be packed.
                    if usize::try_from(row.try_get::<i32, _>("line")?).ok() != Some(log.len()) {
                        break;
                    }
                    log.push(line_of(&row)?);
                }
                for (first, chunk) in chunks {
                    if first > log.len() {
                        break;
                    }
                    let known = log.len() - first;
                    if known < chunk.lines {
                        log.extend(chunk.open()?.into_iter().skip(known));
                    }
                }
                if log.len() == known {
                    return Ok(None);
                }
                Packed::of(&log)?
            }
        };
        sqlx::query(
            "INSERT INTO job_logs (pipeline, index, lines, raw, data) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (pipeline, index) DO UPDATE SET lines = $3, raw = $4, data = $5, said = NULL",
        )
        .bind(int(pipeline))
        .bind(int32(index))
        .bind(int32(packed.lines))
        .bind(int(packed.raw))
        .bind(packed.data.as_deref().unwrap_or_default())
        .execute(&mut *tx)
        .await?;
        for sql in [
            "DELETE FROM job_lines WHERE pipeline = $1 AND index = $2 AND line < $3",
            "DELETE FROM job_chunks WHERE pipeline = $1 AND index = $2 AND first + lines <= $3",
        ] {
            sqlx::query(sql)
                .bind(int(pipeline))
                .bind(int32(index))
                .bind(int32(packed.lines))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(Some(packed))
    }

    /// The log of job `index`, as [`Db::pack_lines`] keeps it.
    pub async fn log(&self, pipeline: u64, index: usize) -> Result<Option<Packed>, Error> {
        sqlx::query("SELECT lines, raw, data FROM job_logs WHERE pipeline = $1 AND index = $2")
            .bind(int(pipeline))
            .bind(int32(index))
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(packed_of)
            .transpose()
    }

    /// The logs of these jobs of a pipeline are not kept any longer: `line` is there instead,
    /// and what is still known of each.
    pub async fn forget_logs(
        &self,
        pipeline: u64,
        line: &Packed,
        jobs: &[(usize, serde_json::Value)],
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        for (index, said) in jobs {
            for sql in [
                "DELETE FROM job_lines WHERE pipeline = $1 AND index = $2",
                "DELETE FROM job_chunks WHERE pipeline = $1 AND index = $2",
            ] {
                sqlx::query(sql)
                    .bind(int(pipeline))
                    .bind(int32(*index))
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query(
                "INSERT INTO job_logs (pipeline, index, lines, raw, data, said)
                 VALUES ($1, $2, $3, $4, $5, jsonb_build_object('lines', $3::int, 'said', $6::jsonb))
                 ON CONFLICT (pipeline, index) DO UPDATE
                 SET lines = $3, raw = $4, data = $5, said = EXCLUDED.said",
            )
            .bind(int(pipeline))
            .bind(int32(*index))
            .bind(int32(line.lines))
            .bind(int(line.raw))
            .bind(line.data.as_deref().unwrap_or_default())
            .bind(said)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Removes these pipelines, their jobs and their logs. None that another one, not among
    /// them, replays.
    pub async fn delete_pipelines(&self, ids: &[u64]) -> Result<(), Error> {
        let ids: Vec<i64> = ids.iter().map(|&id| int(id)).collect();
        sqlx::query("DELETE FROM pipelines WHERE id = ANY($1)")
            .bind(ids)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Notes what was found in the log of job `index`, packed up to `lines`: it is not read
    /// again to know that.
    pub async fn say_log(
        &self,
        pipeline: u64,
        index: usize,
        lines: usize,
        said: &serde_json::Value,
    ) -> Result<(), Error> {
        sqlx::query(
            "UPDATE job_logs SET said = jsonb_build_object('lines', lines, 'said', $4::jsonb)
             WHERE pipeline = $1 AND index = $2 AND lines = $3",
        )
        .bind(int(pipeline))
        .bind(int32(index))
        .bind(int32(lines))
        .bind(said)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Sets a secret, sealed; replaces it if it exists (rotation).
    pub async fn save_secret(&self, sealed: &Sealed) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO secrets (repository, name, environment, branches, nonce, ciphertext, updated_at, expires_at, organisation, jobs, approval, pipelines, external)
             VALUES ($1, $2, $7, $3, $4, $5, $6, $8, $9, $10, $11, $12, $13)
             ON CONFLICT (repository, organisation, name, environment) DO UPDATE SET
               branches = $3, nonce = $4, ciphertext = $5, updated_at = $6, expires_at = $8, jobs = $10,
               approval = $11, pipelines = $12, external = $13",
        )
        .bind(&sealed.repository)
        .bind(&sealed.name)
        .bind(Json(&sealed.branches))
        .bind(&sealed.nonce)
        .bind(&sealed.ciphertext)
        .bind(int(sealed.updated_at))
        .bind(sealed.environment.as_deref().unwrap_or_default())
        .bind(sealed.expires_at.map(int))
        .bind(sealed.organisation.as_deref().unwrap_or_default())
        .bind(Json(&sealed.jobs))
        .bind(sealed.approval)
        .bind(Json(&sealed.pipelines))
        .bind(sealed.external.as_deref().unwrap_or_default())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Removes a secret (revocation), of an environment or not; whether it existed.
    pub async fn delete_secret(
        &self,
        repository: &str,
        name: &str,
        environment: Option<&str>,
    ) -> Result<bool, Error> {
        self.delete_secret_of(repository, None, name, environment)
            .await
    }

    /// Removes a secret of a repository or of an organisation; whether it existed.
    pub async fn delete_secret_of(
        &self,
        repository: &str,
        organisation: Option<&str>,
        name: &str,
        environment: Option<&str>,
    ) -> Result<bool, Error> {
        let done = sqlx::query(
            "DELETE FROM secrets
             WHERE repository = $1 AND name = $2 AND environment = $3 AND organisation = $4",
        )
        .bind(repository)
        .bind(name)
        .bind(environment.unwrap_or_default())
        .bind(organisation.unwrap_or_default())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// An action, in the audit trail.
    pub async fn audit(&self, entry: &AuditEntry) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO audit (at, actor, ip, method, route, path, status, action, object,
                                origin, project)
             VALUES (to_timestamp($1), $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(entry.at as f64)
        .bind(&entry.actor)
        .bind(&entry.ip)
        .bind(&entry.method)
        .bind(&entry.route)
        .bind(&entry.path)
        .bind(i32::from(entry.status))
        .bind(&entry.action)
        .bind(&entry.object)
        .bind(&entry.origin)
        .bind(&entry.project)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The last `limit` actions of the audit trail the filter keeps, the newest first.
    pub async fn audit_trail(
        &self,
        limit: usize,
        filter: &runix_runner::protocol::AuditFilter,
    ) -> Result<Vec<AuditEntry>, Error> {
        sqlx::query(
            "SELECT EXTRACT(EPOCH FROM at)::float8 AS at, actor, ip, method, route, path, status,
                    action, object, origin, project
             FROM audit
             WHERE ($2::float8 IS NULL OR at >= to_timestamp($2))
               AND ($3::float8 IS NULL OR at < to_timestamp($3))
               AND ($4::text IS NULL OR actor = $4)
               AND ($5::text IS NULL OR action = $5)
               AND ($6::text IS NULL OR lower(project) = lower($6))
             ORDER BY id DESC LIMIT $1",
        )
        .bind(int(limit))
        .bind(filter.since.map(|s| s as f64))
        .bind(filter.until.map(|u| u as f64))
        .bind(&filter.actor)
        .bind(&filter.action)
        .bind(&filter.project)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|row| {
            Ok(AuditEntry {
                at: row.try_get::<f64, _>("at")?.max(0.0) as u64,
                actor: row.try_get("actor")?,
                ip: row.try_get("ip")?,
                method: row.try_get("method")?,
                route: row.try_get("route")?,
                path: row.try_get("path")?,
                status: u16::try_from(row.try_get::<i32, _>("status")?).unwrap_or(0),
                action: row.try_get("action")?,
                object: row.try_get("object")?,
                origin: row.try_get("origin")?,
                project: row.try_get("project")?,
            })
        })
        .collect()
    }

    /// Removes the actions of the audit trail older than `before` (seconds since 1970);
    /// how many.
    pub async fn expire_audit(&self, before: u64) -> Result<u64, Error> {
        Ok(sqlx::query("DELETE FROM audit WHERE at < to_timestamp($1)")
            .bind(before as f64)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    /// A pipeline paused, or resumed.
    /// The manual jobs of a pipeline approved (`all`, or their names), as they are now.
    pub async fn set_approve(&self, pipeline: u64, approve: &[String]) -> Result<(), Error> {
        sqlx::query("UPDATE pipelines SET approve = $2 WHERE id = $1")
            .bind(int(pipeline))
            .bind(Json(approve))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// What the server saw of where a pipeline comes from, and its signed provenance.
    pub async fn save_provenance(
        &self,
        pipeline: u64,
        proven: Option<&serde_json::Value>,
        attested: Option<&serde_json::Value>,
    ) -> Result<(), Error> {
        sqlx::query("UPDATE pipelines SET proven = $2, attested = $3 WHERE id = $1")
            .bind(int(pipeline))
            .bind(proven.map(Json))
            .bind(attested.map(Json))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// What the server remembers under `name`, in place of what it did.
    pub async fn save_state(&self, name: &str, value: &serde_json::Value) -> Result<(), Error> {
        self.save_states(&[(name, value)]).await
    }

    /// Several of them, all or none.
    pub async fn save_states(&self, states: &[(&str, &serde_json::Value)]) -> Result<(), Error> {
        let (names, values): (Vec<&str>, Vec<Json<&serde_json::Value>>) = states
            .iter()
            .map(|(name, value)| (*name, Json(*value)))
            .unzip();
        sqlx::query(
            "INSERT INTO server_state (name, value) SELECT * FROM unnest($1::text[], $2::jsonb[])
             ON CONFLICT (name) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
        )
        .bind(names)
        .bind(values)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// What the server remembers, by name.
    pub async fn states(
        &self,
    ) -> Result<std::collections::HashMap<String, serde_json::Value>, Error> {
        sqlx::query("SELECT name, value FROM server_state")
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|row| Ok((row.try_get("name")?, row.try_get("value")?)))
            .collect()
    }

    /// What is known of the pull request a pipeline tests ([`PipelineRow::proposal`]).
    pub async fn set_pull_request(
        &self,
        pipeline: u64,
        proposal: Option<&serde_json::Value>,
    ) -> Result<(), Error> {
        sqlx::query("UPDATE pipelines SET proposal = $2 WHERE id = $1")
            .bind(int(pipeline))
            .bind(proposal.map(Json))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// What the forge has not taken yet of the end of a pipeline: its status, its comment.
    pub async fn set_untold(
        &self,
        pipeline: u64,
        status: bool,
        comment: bool,
    ) -> Result<(), Error> {
        sqlx::query("UPDATE pipelines SET untold_status = $2, untold_comment = $3 WHERE id = $1")
            .bind(int(pipeline))
            .bind(status)
            .bind(comment)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_paused(&self, pipeline: u64, paused: bool) -> Result<(), Error> {
        sqlx::query("UPDATE pipelines SET paused = $2 WHERE id = $1")
            .bind(int(pipeline))
            .bind(paused)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A pipeline that waited for an approval, approved: it runs.
    pub async fn set_held(&self, pipeline: u64, held: bool, paused: bool) -> Result<(), Error> {
        sqlx::query("UPDATE pipelines SET held = $2, paused = $3 WHERE id = $1")
            .bind(int(pipeline))
            .bind(held)
            .bind(paused)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// A node of the cluster is there, in this role.
    pub async fn node_seen(&self, name: &str, address: &str, role: &str) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO nodes (name, address, role) VALUES ($1, $2, $3)
             ON CONFLICT (name) DO UPDATE SET address = $2, role = $3, seen_at = now()",
        )
        .bind(name)
        .bind(address)
        .bind(role)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The nodes of the cluster, by name.
    pub async fn nodes(&self) -> Result<Vec<NodeRow>, Error> {
        sqlx::query(
            "SELECT name, address, role,
                    EXTRACT(EPOCH FROM now() - seen_at)::float8 AS seen,
                    EXTRACT(EPOCH FROM now() - started_at)::float8 AS up
             FROM nodes ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|row| {
            Ok(NodeRow {
                name: row.try_get("name")?,
                address: row.try_get("address")?,
                role: row.try_get("role")?,
                seen: std::time::Duration::from_secs_f64(row.try_get::<f64, _>("seen")?.max(0.0)),
                up: std::time::Duration::from_secs_f64(row.try_get::<f64, _>("up")?.max(0.0)),
            })
        })
        .collect()
    }

    /// Whether the database answers, and how fast.
    pub async fn ping(&self) -> Result<std::time::Duration, Error> {
        let started = std::time::Instant::now();
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(started.elapsed())
    }

    /// Creates or updates a release.
    pub async fn save_release(&self, release: &Release) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO releases (version, body) VALUES ($1, $2)
             ON CONFLICT (version) DO UPDATE SET body = $2, updated_at = now()",
        )
        .bind(&release.version)
        .bind(Json(release))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every release, the oldest first.
    pub async fn releases(&self) -> Result<Vec<Release>, Error> {
        let rows = sqlx::query(
            "SELECT body FROM releases ORDER BY (body->>'created_at')::bigint, version",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| decode("release", row.try_get("body")?))
            .collect()
    }

    /// Creates or updates a version of a crate of the registry.
    pub async fn save_crate(
        &self,
        published: &runix_registry::cargo::Published,
    ) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO crates (name, version, body) VALUES ($1, $2, $3)
             ON CONFLICT (name, version) DO UPDATE SET body = $3, updated_at = now()",
        )
        .bind(&published.entry.name)
        .bind(&published.entry.vers)
        .bind(Json(published))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every version of every crate of the registry, in the order they were published.
    pub async fn crates(&self) -> Result<Vec<runix_registry::cargo::Published>, Error> {
        let rows = sqlx::query("SELECT body FROM crates ORDER BY (body->>'seq')::bigint")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("crate", row.try_get("body")?))
            .collect()
    }

    /// Creates or updates manifests of the container registry: all of them, or none (a tag
    /// that moves leaves one for another).
    pub async fn save_images(&self, images: &[runix_registry::oci::Stored]) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        for image in images {
            sqlx::query(
                "INSERT INTO images (repository, digest, body) VALUES ($1, $2, $3)
                 ON CONFLICT (repository, digest) DO UPDATE SET body = $3, updated_at = now()",
            )
            .bind(&image.repository)
            .bind(&image.digest)
            .bind(Json(image))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Removes a manifest of the container registry.
    pub async fn delete_image(&self, repository: &str, digest: &str) -> Result<(), Error> {
        sqlx::query("DELETE FROM images WHERE repository = $1 AND digest = $2")
            .bind(repository)
            .bind(digest)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Every manifest of the container registry, the oldest first.
    pub async fn images(&self) -> Result<Vec<runix_registry::oci::Stored>, Error> {
        let rows = sqlx::query(
            "SELECT body FROM images ORDER BY (body->>'at')::bigint, repository, digest",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| decode("image", row.try_get("body")?))
            .collect()
    }

    /// Creates or updates a package of the npm registry.
    pub async fn save_npm_package(
        &self,
        package: &runix_registry::npm::Package,
    ) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO npm_packages (name, body) VALUES ($1, $2)
             ON CONFLICT (name) DO UPDATE SET body = $2, updated_at = now()",
        )
        .bind(&package.name)
        .bind(Json(package))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every package of the npm registry.
    pub async fn npm_packages(&self) -> Result<Vec<runix_registry::npm::Package>, Error> {
        let rows = sqlx::query("SELECT body FROM npm_packages ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("npm package", row.try_get("body")?))
            .collect()
    }

    /// Keeps a file of the Python package index.
    pub async fn save_pypi_file(&self, file: &runix_registry::pypi::Stored) -> Result<(), Error> {
        sqlx::query("INSERT INTO pypi_files (filename, project, body) VALUES ($1, $2, $3)")
            .bind(&file.filename)
            .bind(&file.project)
            .bind(Json(file))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Every file of the Python package index, the oldest first.
    pub async fn pypi_files(&self) -> Result<Vec<runix_registry::pypi::Stored>, Error> {
        let rows =
            sqlx::query("SELECT body FROM pypi_files ORDER BY (body->>'at')::bigint, filename")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|row| decode("Python file", row.try_get("body")?))
            .collect()
    }

    /// Keeps a file of a generic package.
    pub async fn save_generic_file(
        &self,
        file: &runix_registry::generic::Stored,
    ) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO generic_files (package, version, file, body) VALUES ($1, $2, $3, $4)",
        )
        .bind(&file.package)
        .bind(&file.version)
        .bind(&file.file)
        .bind(Json(file))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every file of the generic packages, the oldest first.
    pub async fn generic_files(&self) -> Result<Vec<runix_registry::generic::Stored>, Error> {
        let rows = sqlx::query(
            "SELECT body FROM generic_files ORDER BY (body->>'at')::bigint, package, version, file",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| decode("generic file", row.try_get("body")?))
            .collect()
    }

    /// Keeps a pushed NuGet package, or whether it is shown.
    pub async fn save_nuget(&self, package: &runix_registry::nuget::Stored) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO nuget (file, name, body) VALUES ($1, $2, $3)
             ON CONFLICT (file) DO UPDATE SET body = excluded.body",
        )
        .bind(package.file_name())
        .bind(package.lower_id())
        .bind(Json(package))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The pushed NuGet packages, the oldest first.
    pub async fn nuget_packages(&self) -> Result<Vec<runix_registry::nuget::Stored>, Error> {
        let rows = sqlx::query("SELECT body FROM nuget ORDER BY (body->>'at')::bigint, file")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("NuGet package", row.try_get("body")?))
            .collect()
    }

    /// Keeps a pushed gem.
    pub async fn save_gem(&self, gem: &runix_registry::rubygems::Stored) -> Result<(), Error> {
        sqlx::query("INSERT INTO rubygems (file, name, body) VALUES ($1, $2, $3)")
            .bind(gem.file_name())
            .bind(&gem.name)
            .bind(Json(gem))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The pushed gems, the oldest first.
    pub async fn gems(&self) -> Result<Vec<runix_registry::rubygems::Stored>, Error> {
        let rows = sqlx::query("SELECT body FROM rubygems ORDER BY (body->>'at')::bigint, file")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("gem", row.try_get("body")?))
            .collect()
    }

    /// A job passed on a machine: how long it took. Only the last
    /// [`DURATIONS_KEPT`] runs of the job on the machine stay.
    pub async fn save_duration(&self, run: &DurationRow) -> Result<(), Error> {
        // The one written is not among those looked at: one less of them stays.
        sqlx::query(
            "WITH old AS (
               DELETE FROM job_durations WHERE id IN (
                 SELECT id FROM job_durations
                 WHERE repository = $1 AND pipeline = $2 AND job = $3 AND machine = $4
                 ORDER BY id DESC OFFSET $6))
             INSERT INTO job_durations (repository, pipeline, job, machine, millis)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&run.repository)
        .bind(&run.pipeline)
        .bind(&run.job)
        .bind(&run.machine)
        .bind(i64::try_from(run.millis).unwrap_or(i64::MAX))
        .bind(DURATIONS_KEPT - 1)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A job ended: passed or not. Only its last [`OUTCOMES_KEPT`] results stay.
    pub async fn save_outcome(&self, row: &OutcomeRow) -> Result<(), Error> {
        sqlx::query(
            "WITH old AS (
               DELETE FROM job_outcomes WHERE id IN (
                 SELECT id FROM job_outcomes
                 WHERE repository = $1 AND pipeline = $2 AND job = $3
                 ORDER BY id DESC OFFSET $5))
             INSERT INTO job_outcomes (repository, pipeline, job, passed)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(&row.repository)
        .bind(&row.pipeline)
        .bind(&row.job)
        .bind(row.passed)
        .bind(OUTCOMES_KEPT - 1)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The results kept, the oldest first.
    pub async fn outcomes(&self) -> Result<Vec<OutcomeRow>, Error> {
        let rows =
            sqlx::query("SELECT repository, pipeline, job, passed FROM job_outcomes ORDER BY id")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|row| {
                Ok(OutcomeRow {
                    repository: row.try_get("repository")?,
                    pipeline: row.try_get("pipeline")?,
                    job: row.try_get("job")?,
                    passed: row.try_get("passed")?,
                })
            })
            .collect()
    }

    /// A machine keeps the cache of a job (again).
    pub async fn save_cache(&self, row: &CacheRow) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO job_caches (repository, pipeline, job, machine, kept_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (repository, pipeline, job, machine) DO UPDATE SET kept_at = $5",
        )
        .bind(&row.repository)
        .bind(&row.pipeline)
        .bind(&row.job)
        .bind(&row.machine)
        .bind(i64::try_from(row.kept_at).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The machines that hold the cache of a job, kept since `since` (seconds since
    /// 1970); the older ones are forgotten.
    pub async fn caches(&self, since: u64) -> Result<Vec<CacheRow>, Error> {
        let since = i64::try_from(since).unwrap_or(i64::MAX);
        sqlx::query("DELETE FROM job_caches WHERE kept_at < $1")
            .bind(since)
            .execute(&self.pool)
            .await?;
        let rows = sqlx::query(
            "SELECT repository, pipeline, job, machine, kept_at FROM job_caches
             ORDER BY repository, pipeline, job, machine",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(CacheRow {
                    repository: row.try_get("repository")?,
                    pipeline: row.try_get("pipeline")?,
                    job: row.try_get("job")?,
                    machine: row.try_get("machine")?,
                    kept_at: u64::try_from(row.try_get::<i64, _>("kept_at")?).unwrap_or(0),
                })
            })
            .collect()
    }

    /// An entry of the shared cache, replacing the one of its job, system and
    /// architecture.
    pub async fn save_shared_cache(&self, row: &SharedCacheRow) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO shared_cache (repository, job, platform, architecture, entry, recorded_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (repository, job, platform, architecture)
             DO UPDATE SET entry = $5, recorded_at = $6",
        )
        .bind(&row.repository)
        .bind(&row.job)
        .bind(&row.platform)
        .bind(&row.architecture)
        .bind(&row.entry)
        .bind(i64::try_from(row.recorded_at).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The entries of the shared cache recorded since `since` (seconds since 1970); the
    /// older ones are removed.
    pub async fn shared_cache(&self, since: u64) -> Result<Vec<SharedCacheRow>, Error> {
        let since = i64::try_from(since).unwrap_or(i64::MAX);
        sqlx::query("DELETE FROM shared_cache WHERE recorded_at < $1")
            .bind(since)
            .execute(&self.pool)
            .await?;
        let rows = sqlx::query(
            "SELECT repository, job, platform, architecture, entry, recorded_at FROM shared_cache
             ORDER BY recorded_at",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(SharedCacheRow {
                    repository: row.try_get("repository")?,
                    job: row.try_get("job")?,
                    platform: row.try_get("platform")?,
                    architecture: row.try_get("architecture")?,
                    entry: row.try_get("entry")?,
                    recorded_at: u64::try_from(row.try_get::<i64, _>("recorded_at")?).unwrap_or(0),
                })
            })
            .collect()
    }

    /// The durations kept, the oldest first.
    pub async fn durations(&self) -> Result<Vec<DurationRow>, Error> {
        let rows = sqlx::query(
            "SELECT repository, pipeline, job, machine, millis FROM job_durations ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(DurationRow {
                    repository: row.try_get("repository")?,
                    pipeline: row.try_get("pipeline")?,
                    job: row.try_get("job")?,
                    machine: row.try_get("machine")?,
                    millis: u64::try_from(row.try_get::<i64, _>("millis")?).unwrap_or(0),
                })
            })
            .collect()
    }

    pub async fn save_maven_file(&self, file: &runix_registry::maven::Stored) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO maven_files (path, body) VALUES ($1, $2)
             ON CONFLICT (path) DO UPDATE SET body = $2, updated_at = now()",
        )
        .bind(&file.path)
        .bind(Json(file))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every file of the Maven repository.
    pub async fn maven_files(&self) -> Result<Vec<runix_registry::maven::Stored>, Error> {
        let rows = sqlx::query("SELECT body FROM maven_files ORDER BY path")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("Maven file", row.try_get("body")?))
            .collect()
    }

    /// What the deployments changed, all of it or nothing.
    pub async fn save_journal(&self, journal: &Journal<'_>) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        journal.write(&mut tx).await?;
        tx.commit().await
    }

    /// Creates or updates an environment.
    pub async fn save_environment(&self, env: &runix_deploy::Environment) -> Result<(), Error> {
        self.save_journal(&Journal {
            environments: vec![env],
            ..Journal::default()
        })
        .await
    }

    pub async fn environments(&self) -> Result<Vec<runix_deploy::Environment>, Error> {
        let rows = sqlx::query("SELECT body FROM environments ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("environment", row.try_get("body")?))
            .collect()
    }

    /// Creates or updates a deployment of the journal.
    pub async fn save_deployment(&self, d: &runix_deploy::Deployment) -> Result<(), Error> {
        self.save_journal(&Journal {
            deployments: vec![(d, None)],
            ..Journal::default()
        })
        .await
    }

    /// Of the deployments asked for with an `Idempotency-Key`, whose request it was and its
    /// key, by their number.
    pub async fn deployments_asked(&self) -> Result<Vec<(u64, (String, String))>, Error> {
        let rows = sqlx::query(
            "SELECT id, asked_by, asked_key FROM deployments
             WHERE asked_by IS NOT NULL AND asked_key IS NOT NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let id = u64::try_from(row.try_get::<i64, _>("id")?).unwrap_or_default();
                Ok((id, (row.try_get("asked_by")?, row.try_get("asked_key")?)))
            })
            .collect()
    }

    /// The journal, the oldest first.
    pub async fn deployments(&self) -> Result<Vec<runix_deploy::Deployment>, Error> {
        let rows = sqlx::query("SELECT body FROM deployments ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("deployment", row.try_get("body")?))
            .collect()
    }

    /// Creates or updates an incident of the deployments.
    pub async fn save_incident(&self, i: &runix_deploy::Incident) -> Result<(), Error> {
        self.save_journal(&Journal {
            incidents: vec![i],
            ..Journal::default()
        })
        .await
    }

    /// The incidents, the oldest first.
    pub async fn incidents(&self) -> Result<Vec<runix_deploy::Incident>, Error> {
        let rows = sqlx::query("SELECT body FROM incidents ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("incident", row.try_get("body")?))
            .collect()
    }

    /// Creates or updates an alert; those numbered up to `forgotten` are deleted.
    pub async fn save_alert(
        &self,
        id: u64,
        a: &runix_runner::protocol::AlertView,
        forgotten: u64,
    ) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO alerts (id, body) VALUES ($1, $2)
             ON CONFLICT (id) DO UPDATE SET body = $2, updated_at = now()",
        )
        .bind(int(id))
        .bind(Json(a))
        .execute(&self.pool)
        .await?;
        sqlx::query("DELETE FROM alerts WHERE id <= $1")
            .bind(int(forgotten))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The alerts raised, the oldest first.
    pub async fn alerts(&self) -> Result<Vec<runix_runner::protocol::AlertView>, Error> {
        let rows = sqlx::query("SELECT body FROM alerts ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("alert", row.try_get("body")?))
            .collect()
    }

    /// Creates or updates a named token, by the SHA-256 of its value.
    pub async fn save_token(&self, info: &runix_auth::TokenInfo, hash: &[u8]) -> Result<(), Error> {
        upsert_token(&self.pool, info, hash).await
    }

    /// A named token given for the code of an invitation: it is kept and the invitation is
    /// taken, both or neither.
    pub async fn redeem(
        &self,
        token: (&runix_auth::TokenInfo, &[u8]),
        invitation: (&runix_auth::InvitationInfo, &[u8]),
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        upsert_token(&mut *tx, token.0, token.1).await?;
        upsert_invitation(&mut *tx, invitation.0, invitation.1).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The named tokens and the SHA-256 of their values, by name.
    pub async fn tokens(&self) -> Result<Vec<(runix_auth::TokenInfo, Vec<u8>)>, Error> {
        let rows = sqlx::query("SELECT hash, body FROM tokens ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((decode("token", row.try_get("body")?)?, row.try_get("hash")?)))
            .collect()
    }

    /// Creates or updates an invitation, by the SHA-256 of its code.
    pub async fn save_invitation(
        &self,
        info: &runix_auth::InvitationInfo,
        hash: &[u8],
    ) -> Result<(), Error> {
        upsert_invitation(&self.pool, info, hash).await
    }

    /// The invitations and the SHA-256 of their codes, the oldest first.
    pub async fn invitations(&self) -> Result<Vec<(runix_auth::InvitationInfo, Vec<u8>)>, Error> {
        let rows = sqlx::query(
            "SELECT hash, body FROM invitations ORDER BY (body->>'created_at')::BIGINT, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    decode("invitation", row.try_get("body")?)?,
                    row.try_get("hash")?,
                ))
            })
            .collect()
    }

    /// Sets security policies, by their names: all of them, or none.
    pub async fn save_policies(&self, policies: &[(&str, serde_json::Value)]) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        for (name, value) in policies {
            sqlx::query(
                "INSERT INTO policies (name, value) VALUES ($1, $2)
                 ON CONFLICT (name) DO UPDATE SET value = $2, updated_at = now()",
            )
            .bind(name)
            .bind(Json(value))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The security policies changed while the server ran, by name.
    pub async fn policies(&self) -> Result<Vec<(String, serde_json::Value)>, Error> {
        let rows = sqlx::query("SELECT name, value FROM policies ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("name")?, row.try_get("value")?)))
            .collect()
    }

    /// Sets the quota of an organisation (`*` for every other one): the most of its jobs
    /// that run at once, or none.
    pub async fn save_quota(&self, organisation: &str, jobs: Option<u32>) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO quotas (organisation, jobs) VALUES ($1, $2)
             ON CONFLICT (organisation) DO UPDATE SET jobs = $2, updated_at = now()",
        )
        .bind(organisation)
        .bind(jobs.map(|j| i32::try_from(j).unwrap_or(i32::MAX)))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Keeps a request sent with an `Idempotency-Key`, begun or answered, in the place of
    /// what was kept of that key.
    pub async fn save_idempotent_answer(&self, answer: &IdempotentAnswer) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO idempotent_answers
                 (caller, key, request_sha256, status, content_type, body, object, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (caller, key) DO UPDATE SET
                 request_sha256 = excluded.request_sha256, status = excluded.status,
                 content_type = excluded.content_type, body = excluded.body,
                 object = excluded.object, created_at = excluded.created_at",
        )
        .bind(&answer.caller)
        .bind(&answer.key)
        .bind(answer.request.as_slice())
        .bind(answer.status.map(i32::from))
        .bind(&answer.content_type)
        .bind(answer.body.as_slice())
        .bind(&answer.object)
        .bind(int(answer.created_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forgets these keys of a caller.
    pub async fn forget_idempotent_keys(&self, caller: &str, keys: &[String]) -> Result<(), Error> {
        sqlx::query("DELETE FROM idempotent_answers WHERE caller = $1 AND key = ANY($2)")
            .bind(caller)
            .bind(keys)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Forgets the keys kept before `before` (seconds since 1970).
    pub async fn expire_idempotent_answers(&self, before: u64) -> Result<(), Error> {
        sqlx::query("DELETE FROM idempotent_answers WHERE created_at < $1")
            .bind(int(before))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// What is kept since `since` (seconds since 1970), the oldest first.
    pub async fn idempotent_answers(&self, since: u64) -> Result<Vec<IdempotentAnswer>, Error> {
        let rows = sqlx::query(
            "SELECT caller, key, request_sha256, status, content_type, body, object, created_at
             FROM idempotent_answers WHERE created_at >= $1 ORDER BY created_at",
        )
        .bind(int(since))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let request: Vec<u8> = row.try_get("request_sha256")?;
                Ok(IdempotentAnswer {
                    caller: row.try_get("caller")?,
                    key: row.try_get("key")?,
                    request: request
                        .try_into()
                        .map_err(|_| Error::Decode("request_sha256: not 32 bytes".into()))?,
                    status: row
                        .try_get::<Option<i32>, _>("status")?
                        .map(|s| u16::try_from(s).unwrap_or(200)),
                    content_type: row.try_get("content_type")?,
                    body: row.try_get("body")?,
                    object: row.try_get("object")?,
                    created_at: u64::try_from(row.try_get::<i64, _>("created_at")?).unwrap_or(0),
                })
            })
            .collect()
    }

    /// The quotas changed while the server ran, by organisation: none for no quota.
    pub async fn quotas(&self) -> Result<Vec<(String, Option<u32>)>, Error> {
        let rows = sqlx::query("SELECT organisation, jobs FROM quotas ORDER BY organisation")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let jobs: Option<i32> = row.try_get("jobs")?;
                Ok((
                    row.try_get("organisation")?,
                    jobs.and_then(|j| u32::try_from(j).ok()),
                ))
            })
            .collect()
    }

    /// Creates or changes a team.
    pub async fn save_team(&self, team: &runix_auth::Team) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO teams (name, body) VALUES ($1, $2)
             ON CONFLICT (name) DO UPDATE SET body = $2, updated_at = now()",
        )
        .bind(&team.name)
        .bind(Json(team))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Removes a team.
    pub async fn delete_team(&self, name: &str) -> Result<(), Error> {
        sqlx::query("DELETE FROM teams WHERE name = $1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The teams, by name.
    pub async fn teams(&self) -> Result<Vec<runix_auth::Team>, Error> {
        let rows = sqlx::query("SELECT body FROM teams ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("team", row.try_get("body")?))
            .collect()
    }

    /// Creates or changes a runner group.
    pub async fn save_group(&self, group: &GroupRow) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO runner_groups (name, organisations, projects, paused)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (name) DO UPDATE SET organisations = $2, projects = $3, paused = $4,
                 updated_at = now()",
        )
        .bind(&group.name)
        .bind(Json(&group.organisations))
        .bind(Json(&group.projects))
        .bind(group.paused)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Removes a runner group.
    pub async fn delete_group(&self, name: &str) -> Result<(), Error> {
        sqlx::query("DELETE FROM runner_groups WHERE name = $1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The runner groups, by name.
    pub async fn groups(&self) -> Result<Vec<GroupRow>, Error> {
        let rows = sqlx::query(
            "SELECT name, organisations, projects, paused FROM runner_groups ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(GroupRow {
                    name: row.try_get("name")?,
                    organisations: decode("organisations", row.try_get("organisations")?)?,
                    projects: decode("projects", row.try_get("projects")?)?,
                    paused: row.try_get("paused")?,
                })
            })
            .collect()
    }

    /// Keeps a project made.
    pub async fn save_project(&self, project: &runix_auth::Project) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO projects (name, body) VALUES ($1, $2)
             ON CONFLICT (name) DO UPDATE SET body = $2",
        )
        .bind(&project.name)
        .bind(Json(project))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Removes a project.
    pub async fn delete_project(&self, name: &str) -> Result<(), Error> {
        sqlx::query("DELETE FROM projects WHERE name = $1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The projects made, by name.
    pub async fn projects(&self) -> Result<Vec<runix_auth::Project>, Error> {
        let rows = sqlx::query("SELECT body FROM projects ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| decode("project", row.try_get("body")?))
            .collect()
    }

    /// Keeps the schedules of a branch (its body: what the server knows of them).
    pub async fn save_schedule(
        &self,
        repository: &str,
        branch: &str,
        body: &serde_json::Value,
    ) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO schedules (repository, branch, body) VALUES ($1, $2, $3)
             ON CONFLICT (repository, branch) DO UPDATE SET body = $3",
        )
        .bind(repository)
        .bind(branch)
        .bind(Json(body))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forgets the schedules of a branch.
    pub async fn delete_schedule(&self, repository: &str, branch: &str) -> Result<(), Error> {
        sqlx::query("DELETE FROM schedules WHERE repository = $1 AND branch = $2")
            .bind(repository)
            .bind(branch)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The schedules of every branch, by repository and branch.
    pub async fn schedules(&self) -> Result<Vec<serde_json::Value>, Error> {
        let rows = sqlx::query("SELECT body FROM schedules ORDER BY repository, branch")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let Json(body): Json<serde_json::Value> = row.try_get("body")?;
                Ok(body)
            })
            .collect()
    }

    /// The webhook told of a push to a branch or a tag, at `hash` now (none: deleted).
    /// Whether where the others of its repository are is known.
    pub async fn saw_push(
        &self,
        repository: &str,
        reference: &str,
        hash: Option<&str>,
        about: &serde_json::Value,
    ) -> Result<bool, Error> {
        let known = sqlx::query_scalar(
            "INSERT INTO hooked (repository, about) VALUES ($1, $2)
             ON CONFLICT (repository) DO UPDATE SET about = $2 RETURNING known",
        )
        .bind(repository)
        .bind(Json(about))
        .fetch_one(&self.pool)
        .await?;
        self.set_head(repository, reference, hash).await?;
        Ok(known)
    }

    /// Where a branch or a tag of a repository is, or nowhere.
    pub async fn set_head(
        &self,
        repository: &str,
        reference: &str,
        hash: Option<&str>,
    ) -> Result<(), Error> {
        match hash {
            Some(hash) => sqlx::query(
                "INSERT INTO heads (repository, reference, hash) VALUES ($1, $2, $3)
                 ON CONFLICT (repository, reference) DO UPDATE SET hash = $3",
            )
            .bind(repository)
            .bind(reference)
            .bind(hash),
            None => sqlx::query("DELETE FROM heads WHERE repository = $1 AND reference = $2")
                .bind(repository)
                .bind(reference),
        }
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Where every branch and tag of a repository is, in the place of what was known.
    pub async fn save_heads(&self, repository: &str, heads: &[(&str, &str)]) -> Result<(), Error> {
        let (references, hashes): (Vec<&str>, Vec<&str>) = heads.iter().copied().unzip();
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM heads WHERE repository = $1")
            .bind(repository)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO heads (repository, reference, hash)
             SELECT $1, * FROM unnest($2::TEXT[], $3::TEXT[])",
        )
        .bind(repository)
        .bind(references)
        .bind(hashes)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE hooked SET known = TRUE WHERE repository = $1")
            .bind(repository)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The Git webhook told of a pull request of a repository: the repository it comes from
    /// and its commit, or closed. Whether the other open ones are known.
    pub async fn saw_proposal(
        &self,
        repository: &str,
        about: &serde_json::Value,
        number: u64,
        at: Option<(&str, &str)>,
    ) -> Result<bool, Error> {
        // What a push says of the repository is more than this.
        let known = sqlx::query_scalar(
            "INSERT INTO hooked (repository, about) VALUES ($1, $2)
             ON CONFLICT (repository) DO UPDATE SET repository = $1 RETURNING proposals_known",
        )
        .bind(repository)
        .bind(Json(about))
        .fetch_one(&self.pool)
        .await?;
        self.set_proposal(repository, number, at).await?;
        Ok(known)
    }

    /// Where an open pull request of a repository comes from and its commit, or closed.
    pub async fn set_proposal(
        &self,
        repository: &str,
        number: u64,
        at: Option<(&str, &str)>,
    ) -> Result<(), Error> {
        match at {
            Some((source, hash)) => sqlx::query(
                "INSERT INTO proposals (repository, number, source, hash) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (repository, number) DO UPDATE SET source = $3, hash = $4",
            )
            .bind(repository)
            .bind(number.cast_signed())
            .bind(source)
            .bind(hash),
            None => sqlx::query("DELETE FROM proposals WHERE repository = $1 AND number = $2")
                .bind(repository)
                .bind(number.cast_signed()),
        }
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every open pull request of a repository, in the place of those known: its number,
    /// the repository it comes from, its commit.
    pub async fn save_proposals(
        &self,
        repository: &str,
        open: &[(u64, &str, &str)],
    ) -> Result<(), Error> {
        let numbers: Vec<i64> = open.iter().map(|p| p.0.cast_signed()).collect();
        let sources: Vec<&str> = open.iter().map(|p| p.1).collect();
        let hashes: Vec<&str> = open.iter().map(|p| p.2).collect();
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM proposals WHERE repository = $1")
            .bind(repository)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO proposals (repository, number, source, hash)
             SELECT $1, * FROM unnest($2::BIGINT[], $3::TEXT[], $4::TEXT[])
             ON CONFLICT DO NOTHING",
        )
        .bind(repository)
        .bind(numbers)
        .bind(sources)
        .bind(hashes)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE hooked SET proposals_known = TRUE WHERE repository = $1")
            .bind(repository)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The open pull requests of a repository are no longer known.
    pub async fn forget_proposals(&self, repository: &str) -> Result<(), Error> {
        sqlx::query("UPDATE hooked SET proposals_known = FALSE WHERE repository = $1")
            .bind(repository)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The open pull requests known of a repository, by number: the repository each comes
    /// from, and its commit.
    pub async fn proposals(
        &self,
        repository: &str,
    ) -> Result<std::collections::BTreeMap<u64, (String, String)>, Error> {
        let rows = sqlx::query("SELECT number, source, hash FROM proposals WHERE repository = $1")
            .bind(repository)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let number: i64 = row.try_get("number")?;
                let at = (row.try_get("source")?, row.try_get("hash")?);
                Ok((number.cast_unsigned(), at))
            })
            .collect()
    }

    /// Where the branches and the tags of a repository are is no longer known.
    pub async fn forget_heads(&self, repository: &str) -> Result<(), Error> {
        sqlx::query("UPDATE hooked SET known = FALSE WHERE repository = $1")
            .bind(repository)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The repositories whose webhook tells of their pushes, or of their pull requests,
    /// where they were known.
    pub async fn hooked(&self) -> Result<Vec<Hooked>, Error> {
        let rows = sqlx::query(
            "SELECT repository, about, known, proposals_known FROM hooked
             WHERE known OR proposals_known ORDER BY repository",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(Hooked {
                    repository: row.try_get("repository")?,
                    about: row.try_get("about")?,
                    heads: row.try_get("known")?,
                    proposals: row.try_get("proposals_known")?,
                })
            })
            .collect()
    }

    /// Where the branches and the tags of a repository were, by their references.
    pub async fn heads(
        &self,
        repository: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, Error> {
        let rows = sqlx::query("SELECT reference, hash FROM heads WHERE repository = $1")
            .bind(repository)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("reference")?, row.try_get("hash")?)))
            .collect()
    }

    /// Keeps a session of the web interface; those whose time is up go.
    pub async fn save_web_session(&self, session: &WebSession) -> Result<(), Error> {
        sqlx::query("DELETE FROM web_sessions WHERE until <= now()")
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "INSERT INTO web_sessions (secret, who, opened_with, provider, until)
             VALUES ($1, $2, $3, $4, now() + $5 * interval '1 second')",
        )
        .bind(session.secret.as_slice())
        .bind(Json(&session.who))
        .bind(session.opened_with.as_slice())
        .bind(session.provider)
        .bind(session.left.as_secs_f64())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The sessions of the web interface that are open.
    pub async fn web_sessions(&self) -> Result<Vec<WebSession>, Error> {
        let rows = sqlx::query(
            "SELECT secret, who, opened_with, provider,
                    EXTRACT(EPOCH FROM until - now())::FLOAT8 AS remaining
             FROM web_sessions WHERE until > now()",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let Json(who) = row.try_get("who")?;
                let left: f64 = row.try_get("remaining")?;
                Ok(WebSession {
                    secret: row.try_get("secret")?,
                    who,
                    opened_with: row.try_get("opened_with")?,
                    provider: row.try_get("provider")?,
                    left: std::time::Duration::try_from_secs_f64(left).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// A session of the web interface ends.
    pub async fn end_web_session(&self, secret: &[u8]) -> Result<(), Error> {
        sqlx::query("DELETE FROM web_sessions WHERE secret = $1")
            .bind(secret)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The sessions of the web interface a token opened end, by its name.
    pub async fn end_web_sessions_of(&self, name: &str) -> Result<(), Error> {
        sqlx::query("DELETE FROM web_sessions WHERE who->>'name' = $1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Every secret, sealed.
    pub async fn secrets(&self) -> Result<Vec<Sealed>, Error> {
        let rows = sqlx::query(
            "SELECT repository, organisation, name, environment, branches, jobs, nonce, ciphertext, updated_at, expires_at, approval, pipelines, external
             FROM secrets ORDER BY organisation, repository, name, environment",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(Sealed {
                    repository: row.try_get("repository")?,
                    organisation: Some(row.try_get::<String, _>("organisation")?)
                        .filter(|o| !o.is_empty()),
                    name: row.try_get("name")?,
                    branches: decode("branches", row.try_get("branches")?)?,
                    jobs: decode("jobs", row.try_get("jobs")?)?,
                    pipelines: decode("pipelines", row.try_get("pipelines")?)?,
                    environment: Some(row.try_get::<String, _>("environment")?)
                        .filter(|e| !e.is_empty()),
                    expires_at: row
                        .try_get::<Option<i64>, _>("expires_at")?
                        .map(|at| u64::try_from(at).unwrap_or(0)),
                    approval: row.try_get("approval")?,
                    external: Some(row.try_get::<String, _>("external")?).filter(|e| !e.is_empty()),
                    nonce: row.try_get("nonce")?,
                    ciphertext: row.try_get("ciphertext")?,
                    updated_at: u64::try_from(row.try_get::<i64, _>("updated_at")?).unwrap_or(0),
                })
            })
            .collect()
    }

    /// What the pipelines `from` to `to` are made of.
    async fn parts(&self, from: i64, to: i64, logs: bool) -> Result<Parts, Error> {
        let ask = async |sql: &'static str| -> Result<Rows, Error> {
            let mut rows = Rows::new();
            for row in sqlx::query(sql)
                .bind(from)
                .bind(to)
                .fetch_all(&self.pool)
                .await?
            {
                rows.entry(row.try_get("pipeline")?).or_default().push(row);
            }
            Ok(rows)
        };
        Ok(Parts {
            jobs: ask(
                "SELECT pipeline, index, state, agent_id, agent_name, attempts, waiting, artifacts, tools, tests, received, coverage, findings, mutants, measures, outputs,
                        cache, usage, toolchains, images, clean, queued_at, started_at, ended_at
                 FROM jobs WHERE pipeline BETWEEN $1 AND $2 ORDER BY pipeline, index",
            )
            .await?,
            lines: ask(
                "SELECT pipeline, index, line, stream, text, at FROM job_lines
                 WHERE pipeline BETWEEN $1 AND $2 ORDER BY pipeline, index, line",
            )
            .await?,
            chunks: ask(
                "SELECT pipeline, index, first, lines, raw, data FROM job_chunks
                 WHERE pipeline BETWEEN $1 AND $2 ORDER BY pipeline, index, first",
            )
            .await?,
            // What was said of fewer lines (a server of before packed the others), or before
            // others came, does not say it all.
            logs: ask(match logs {
                true => "SELECT pipeline, index, lines, raw, data, NULL::jsonb AS said, 0 AS size
                         FROM job_logs WHERE pipeline BETWEEN $1 AND $2",
                false => "SELECT pipeline, index, lines, raw, length(data) AS size,
                                 CASE WHEN whole THEN said->'said' END AS said,
                                 CASE WHEN whole THEN NULL ELSE data END AS data
                          FROM (SELECT *, said IS NOT NULL AND (said->>'lines')::int = lines
                                  AND NOT EXISTS (SELECT FROM job_chunks c
                                    WHERE c.pipeline = l.pipeline AND c.index = l.index)
                                  AND NOT EXISTS (SELECT FROM job_lines n
                                    WHERE n.pipeline = l.pipeline AND n.index = l.index) AS whole
                                FROM job_logs l WHERE pipeline BETWEEN $1 AND $2) kept",
            })
            .await?,
        })
    }

    /// Every pipeline, with its jobs and their logs, in the order they were submitted.
    pub async fn pipelines(&self) -> Result<Vec<Stored>, Error> {
        let mut all = Vec::new();
        let mut reading = self.read(true).await?;
        while let Some(some) = reading.next().await? {
            all.extend(some);
        }
        Ok(all)
    }

    /// [`Db::pipelines`], some at a time: those of years take several times more memory as
    /// they are read than once they are kept. A log of which all that is asked is known
    /// ([`Db::say_log`]) is left there.
    pub async fn read_pipelines(&self) -> Result<Reading, Error> {
        self.read(false).await
    }

    async fn read(&self, logs: bool) -> Result<Reading, Error> {
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM pipelines ORDER BY id")
            .fetch_all(&self.pool)
            .await?;
        Ok(Reading {
            db: self.clone(),
            left: ids
                .chunks(TOGETHER)
                .map(|some| (some[0], some[some.len() - 1]))
                .collect(),
            coming: std::collections::VecDeque::new(),
            ahead: std::thread::available_parallelism().map_or(1, |n| n.get().min(AHEAD)),
            logs,
        })
    }

    /// The pipelines `from` to `to`.
    async fn pipelines_between(
        &self,
        from: i64,
        to: i64,
        logs: bool,
    ) -> Result<Vec<Stored>, Error> {
        let pipelines = sqlx::query(
            "SELECT id, repository, revision, plan, approve, branch, replay_of, paused, held, pull_request, fork, status_url, comments_url, tag, workflow, proven, attested, rebuild, proposal, untold_status, untold_comment, asked_by, asked_key FROM pipelines WHERE id BETWEEN $1 AND $2 ORDER BY id",
        )
        .bind(from)
        .bind(to)
        .fetch_all(&self.pool)
        .await?;
        let mut stored = Vec::with_capacity(pipelines.len());
        // What each needs is asked for many at once: a question for each, one after the
        // other, took the server of years most of its start.
        let mut parts = self.parts(from, to, logs).await?;
        for row in &pipelines {
            let id: i64 = row.try_get("id")?;
            let pipeline = PipelineRow {
                id: u64::try_from(id).unwrap_or(0),
                source: Source {
                    repository: row.try_get("repository")?,
                    revision: row.try_get("revision")?,
                },
                plan: decode("plan", row.try_get("plan")?)?,
                approve: decode("approve", row.try_get("approve")?)?,
                branch: row.try_get("branch")?,
                tag: row.try_get("tag")?,
                replay_of: row
                    .try_get::<Option<i64>, _>("replay_of")?
                    .and_then(|n| u64::try_from(n).ok()),
                paused: row.try_get("paused")?,
                held: row.try_get("held")?,
                pull_request: row
                    .try_get::<Option<i64>, _>("pull_request")?
                    .and_then(|n| u64::try_from(n).ok()),
                fork: row.try_get("fork")?,
                status_url: row.try_get("status_url")?,
                comments_url: row.try_get("comments_url")?,
                workflow: row.try_get("workflow")?,
                proven: row.try_get("proven")?,
                attested: row.try_get("attested")?,
                proposal: row.try_get("proposal")?,
                untold_status: row.try_get("untold_status")?,
                untold_comment: row.try_get("untold_comment")?,
                asked: row
                    .try_get::<Option<String>, _>("asked_by")?
                    .zip(row.try_get("asked_key")?),
                rebuild: row
                    .try_get::<Option<serde_json::Value>, _>("rebuild")?
                    .map(|v| decode("rebuild", v))
                    .transpose()?,
            };
            let of = |rows: &mut Rows| rows.remove(&id).unwrap_or_default();
            let (jobs, lines, chunks, logs) = (
                of(&mut parts.jobs),
                of(&mut parts.lines),
                of(&mut parts.chunks),
                of(&mut parts.logs),
            );
            let mut out: Vec<(JobRow, Vec<Line>)> = Vec::with_capacity(jobs.len());
            for job in jobs {
                out.push((
                    JobRow {
                        state: decode("state", job.try_get("state")?)?,
                        agent_id: job.try_get("agent_id")?,
                        agent: job.try_get("agent_name")?,
                        attempts: u32::try_from(job.try_get::<i32, _>("attempts")?).unwrap_or(0),
                        waiting: job.try_get("waiting")?,
                        artifacts: decode("artifacts", job.try_get("artifacts")?)?,
                        tools: decode("tools", job.try_get("tools")?)?,
                        tests: decode("tests", job.try_get("tests")?)?,
                        coverage: job
                            .try_get::<Option<serde_json::Value>, _>("coverage")?
                            .map(|v| decode("coverage", v))
                            .transpose()?,
                        findings: job
                            .try_get::<Option<serde_json::Value>, _>("findings")?
                            .map(|v| decode("findings", v))
                            .transpose()?,
                        mutants: job
                            .try_get::<Option<serde_json::Value>, _>("mutants")?
                            .map(|v| decode("mutants", v))
                            .transpose()?,
                        outputs: job
                            .try_get::<Option<serde_json::Value>, _>("outputs")?
                            .map(|v| decode("outputs", v))
                            .transpose()?
                            .unwrap_or_default(),
                        measures: job
                            .try_get::<Option<serde_json::Value>, _>("measures")?
                            .map(|v| decode("measures", v))
                            .transpose()?,
                        cache: job
                            .try_get::<Option<serde_json::Value>, _>("cache")?
                            .map(|v| decode("cache", v))
                            .transpose()?,
                        usage: job
                            .try_get::<Option<serde_json::Value>, _>("usage")?
                            .map(|v| decode("usage", v))
                            .transpose()?,
                        toolchains: job
                            .try_get::<Option<serde_json::Value>, _>("toolchains")?
                            .map(|v| decode("toolchains", v))
                            .transpose()?
                            .unwrap_or_default(),
                        images: job
                            .try_get::<Option<serde_json::Value>, _>("images")?
                            .map(|v| decode("images", v))
                            .transpose()?
                            .unwrap_or_default(),
                        clean: job.try_get("clean")?,
                        received: u64::try_from(job.try_get::<i64, _>("received")?).unwrap_or(0),
                        queued_at: millis(job.try_get("queued_at")?),
                        started_at: millis(job.try_get("started_at")?),
                        ended_at: millis(job.try_get("ended_at")?),
                    },
                    Vec::new(),
                ));
            }
            // What is packed, as it is, and the lines kept after it: one by one by a server of
            // before, then as they came.
            let mut packed: Vec<Option<Packed>> = vec![None; out.len()];
            for log in logs {
                let index = usize::try_from(log.try_get::<i32, _>("index")?).unwrap_or(0);
                if let Some(packed) = packed.get_mut(index) {
                    *packed = Some(match log.try_get::<Option<serde_json::Value>, _>("said")? {
                        None => packed_of(&log)?,
                        said => Packed {
                            lines: usize::try_from(log.try_get::<i32, _>("lines")?).unwrap_or(0),
                            raw: u64::try_from(log.try_get::<i64, _>("raw")?).unwrap_or(0),
                            stored: u64::try_from(log.try_get::<i32, _>("size")?).unwrap_or(0),
                            data: None,
                            said,
                        },
                    });
                }
            }
            for line in lines {
                let index = usize::try_from(line.try_get::<i32, _>("index")?).unwrap_or(0);
                let number = usize::try_from(line.try_get::<i32, _>("line")?).unwrap_or(0);
                if let Some((_, log)) = out.get_mut(index)
                    && number >= packed[index].as_ref().map_or(0, |p| p.lines)
                {
                    log.push(line_of(&line)?);
                }
            }
            for row in chunks {
                let index = usize::try_from(row.try_get::<i32, _>("index")?).unwrap_or(0);
                if let Some((_, log)) = out.get_mut(index) {
                    let before = packed[index].as_ref().map_or(0, |p| p.lines);
                    let (first, chunk) = chunk_of(&row)?;
                    // What it says again is there already.
                    let known = (before + log.len()).saturating_sub(first);
                    if known < chunk.lines {
                        log.extend(chunk.open()?.into_iter().skip(known));
                    }
                }
            }
            stored.push(Stored {
                pipeline,
                jobs: out,
                packed,
            });
        }
        Ok(stored)
    }
}

/// Lines written at once, and the number of the first, from their row in job_chunks.
fn chunk_of(row: &sqlx::postgres::PgRow) -> Result<(usize, Packed), Error> {
    let first = usize::try_from(row.try_get::<i32, _>("first")?).unwrap_or(0);
    Ok((first, packed_of(row)?))
}

/// What lines take once compressed is close to the least from there on: joining those
/// written at once needs no compressing again.
const LARGE: u64 = 16 << 10;

/// What is packed, then the lines written since, as they are; `None` when they are many
/// small pieces, which take less together, or do not follow each other.
fn end_to_end(before: Option<&Packed>, chunks: &[(usize, Packed)]) -> Option<Packed> {
    let pieces: Vec<&Packed> = before
        .into_iter()
        .chain(chunks.iter().map(|(_, c)| c))
        .collect();
    let raw: u64 = pieces.iter().map(|p| p.raw).sum();
    if raw < LARGE * pieces.len() as u64 {
        return None;
    }
    let mut lines = before.map_or(0, |p| p.lines);
    for (first, chunk) in chunks {
        if *first != lines {
            return None;
        }
        lines += chunk.lines;
    }
    let data: Option<Vec<&[u8]>> = pieces.iter().map(|p| p.data.as_deref()).collect();
    Some(Packed::new(lines, raw, data?.concat()))
}

/// Packed lines, from their row.
fn packed_of(row: &sqlx::postgres::PgRow) -> Result<Packed, Error> {
    let lines = usize::try_from(row.try_get::<i32, _>("lines")?).unwrap_or(0);
    let raw = u64::try_from(row.try_get::<i64, _>("raw")?).unwrap_or(0);
    Ok(Packed::new(lines, raw, row.try_get("data")?))
}

/// A line of a log, from its row in job_lines.
fn line_of(row: &sqlx::postgres::PgRow) -> Result<Line, Error> {
    let stream: String = row.try_get("stream")?;
    Ok(Line {
        stream: decode("stream", serde_json::Value::String(stream))?,
        text: row.try_get("text")?,
        at: millis(row.try_get("at")?),
    })
}

/// Milliseconds since 1970, as kept.
fn millis(value: Option<i64>) -> Option<u64> {
    value.and_then(|v| u64::try_from(v).ok())
}

/// Lines of the logs of jobs, each job once: its index, the number of the first of its
/// lines, and the lines; those there already stay.
async fn insert_lines<'e, E: Executor<'e, Database = sqlx::Postgres>>(
    executor: E,
    pipeline: u64,
    of: &[(usize, usize, &[Line])],
) -> Result<(), Error> {
    let mut chunks = Vec::new();
    for &(index, first, lines) in of.iter().filter(|(_, _, lines)| !lines.is_empty()) {
        // A binary file printed has NULs, which no text of the database or of a page shows.
        let chunk = if lines.iter().any(|l| l.text.contains('\0')) {
            let mut lines = lines.to_vec();
            for line in &mut lines {
                line.text = line.text.replace('\0', "\u{fffd}");
            }
            Packed::quickly(&lines)?
        } else {
            Packed::quickly(lines)?
        };
        chunks.push((index, first, chunk));
    }
    if chunks.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO job_chunks (pipeline, index, first, lines, raw, data)
         SELECT $1, * FROM unnest($2::integer[], $3::integer[], $4::integer[], $5::bigint[], $6::bytea[])
         ON CONFLICT (pipeline, index, first) DO UPDATE
         SET lines = excluded.lines, raw = excluded.raw, data = excluded.data
         WHERE job_chunks.lines < excluded.lines",
    )
    .bind(int(pipeline))
    .bind(chunks.iter().map(|c| int32(c.0)).collect::<Vec<_>>())
    .bind(chunks.iter().map(|c| int32(c.1)).collect::<Vec<_>>())
    .bind(chunks.iter().map(|c| int32(c.2.lines)).collect::<Vec<_>>())
    .bind(chunks.iter().map(|c| int(c.2.raw)).collect::<Vec<_>>())
    .bind(chunks.iter().map(|c| c.2.data.as_deref().unwrap_or_default()).collect::<Vec<_>>())
    .execute(executor)
    .await?;
    Ok(())
}

async fn upsert_agent(on: impl sqlx::PgExecutor<'_>, agent: &AgentRow) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO agents
                 (id, seq, name, secret_sha256, profile, capacity, organisations, paused,
                  revoked_at, presence, previous_sha256, renewed_at, left_by_itself,
                  certificate_sha256, projects, settings)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
             ON CONFLICT (id) DO UPDATE SET name = $3, secret_sha256 = $4, profile = $5,
                 capacity = $6, organisations = $7, paused = $8, revoked_at = $9,
                 presence = $10, previous_sha256 = $11, renewed_at = $12,
                 left_by_itself = $13, certificate_sha256 = $14, projects = $15,
                 settings = $16",
    )
    .bind(&agent.id)
    .bind(int(agent.seq))
    .bind(&agent.name)
    .bind(agent.secret.as_slice())
    .bind(Json(&agent.profile))
    .bind(int32(agent.capacity))
    .bind(Json(&agent.organisations))
    .bind(agent.paused)
    .bind(agent.revoked_at.map(int))
    .bind(Json(&agent.presence))
    .bind(agent.previous.as_ref().map(|p| p.as_slice()))
    .bind(agent.renewed_at.map(int))
    .bind(agent.left)
    .bind(agent.certificate.as_ref().map(|c| c.as_slice()))
    .bind(Json(&agent.projects))
    .bind(Json(&agent.settings))
    .execute(on)
    .await?;
    Ok(())
}

async fn upsert_token(
    on: impl sqlx::PgExecutor<'_>,
    info: &runix_auth::TokenInfo,
    hash: &[u8],
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO tokens (name, hash, body) VALUES ($1, $2, $3)
             ON CONFLICT (name) DO UPDATE SET body = $3, updated_at = now()",
    )
    .bind(&info.name)
    .bind(hash)
    .bind(Json(info))
    .execute(on)
    .await?;
    Ok(())
}

async fn upsert_invitation(
    on: impl sqlx::PgExecutor<'_>,
    info: &runix_auth::InvitationInfo,
    hash: &[u8],
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO invitations (id, hash, body) VALUES ($1, $2, $3)
             ON CONFLICT (id) DO UPDATE SET body = $3, updated_at = now()",
    )
    .bind(&info.id)
    .bind(hash)
    .bind(Json(info))
    .execute(on)
    .await?;
    Ok(())
}

/// The state of jobs of a pipeline, each once: its index, its id in the plan, and its row.
/// One request, whatever their number.
async fn upsert_jobs<'e, E: Executor<'e, Database = sqlx::Postgres>>(
    executor: E,
    pipeline: u64,
    jobs: &[(usize, &str, &JobRow)],
) -> Result<(), Error> {
    if jobs.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO jobs (pipeline, index, job_id, state, agent_id, agent_name, attempts, waiting, artifacts, tools, tests, received, coverage, queued_at, started_at, ended_at, cache, usage, toolchains, images, clean, findings, mutants, measures, outputs)
         SELECT $1, * FROM unnest(
           $2::integer[], $3::text[], $4::jsonb[], $5::text[], $6::text[], $7::integer[], $8::text[],
           $9::jsonb[], $10::jsonb[], $11::jsonb[], $12::bigint[], $13::jsonb[], $14::bigint[],
           $15::bigint[], $16::bigint[], $17::jsonb[], $18::jsonb[], $19::jsonb[], $20::jsonb[],
           $21::boolean[], $22::jsonb[], $23::jsonb[], $24::jsonb[], $25::jsonb[])
         ON CONFLICT (pipeline, index) DO UPDATE SET
           state = excluded.state, agent_id = excluded.agent_id, agent_name = excluded.agent_name,
           attempts = excluded.attempts, waiting = excluded.waiting, artifacts = excluded.artifacts,
           tools = excluded.tools, tests = excluded.tests, received = excluded.received,
           coverage = excluded.coverage, queued_at = excluded.queued_at,
           started_at = excluded.started_at, ended_at = excluded.ended_at, cache = excluded.cache,
           usage = excluded.usage, toolchains = excluded.toolchains, images = excluded.images,
           clean = excluded.clean, findings = excluded.findings, mutants = excluded.mutants,
           measures = excluded.measures, outputs = excluded.outputs, updated_at = now()",
    )
    .bind(int(pipeline))
    .bind(jobs.iter().map(|(index, _, _)| int32(*index)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, id, _)| *id).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| Json(&j.state)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.agent_id.as_deref()).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.agent.as_deref()).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| int32(j.attempts)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.waiting.as_deref()).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| Json(&j.artifacts)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| Json(&j.tools)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| Json(&j.tests)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| int(j.received)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.coverage.as_ref().map(Json)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.queued_at.map(int)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.started_at.map(int)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.ended_at.map(int)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.cache.as_ref().map(Json)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.usage.as_ref().map(Json)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| (!j.toolchains.is_empty()).then_some(Json(&j.toolchains))).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| (!j.images.is_empty()).then_some(Json(&j.images))).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.clean).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.findings.as_ref().map(Json)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.mutants.as_ref().map(Json)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| j.measures.as_ref().map(Json)).collect::<Vec<_>>())
    .bind(jobs.iter().map(|(_, _, j)| (!j.outputs.is_empty()).then_some(Json(&j.outputs))).collect::<Vec<_>>())
    .execute(executor)
    .await?;
    Ok(())
}

/// A throwaway PostgreSQL in Docker, for tests and local trials: started on a free
/// local port, removed when dropped.
pub mod backup;

/// The name the connections of a RUNIX server give PostgreSQL: an upgrade sees them.
pub const APPLICATION: &str = "runix-server";

/// What upgrading a database to this version of RUNIX would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upgrade {
    /// The version of PostgreSQL.
    pub postgres: String,
    /// The migrations applied to it.
    pub applied: Vec<i64>,
    /// The migrations of this version not applied yet: version and description.
    pub pending: Vec<(i64, String)>,
    /// Migrations applied by a later version of RUNIX: this one cannot run on it.
    pub unknown: Vec<i64>,
    /// The connections of RUNIX servers to the database now.
    pub servers: i64,
}

/// What upgrading the database at `url` would do, read without changing anything.
pub async fn upgrade_plan(url: &str) -> Result<Upgrade, Error> {
    use sqlx::Connection;
    let (postgres, applied) = inspect(url).await?;
    let migrator = sqlx::migrate!("./migrations");
    let pending = migrator
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .map(|m| (m.version, m.description.to_string()))
        .collect();
    let unknown = applied
        .iter()
        .copied()
        .filter(|v| !migrator.version_exists(*v))
        .collect();
    let mut connection = sqlx::PgConnection::connect(url).await?;
    let servers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE application_name = $1 AND datname = current_database()",
    )
    .bind(APPLICATION)
    .fetch_one(&mut connection)
    .await?;
    Ok(Upgrade {
        postgres,
        applied,
        pending,
        unknown,
        servers,
    })
}

/// Applies the migrations of this version to the database at `url`, up to `until` (all
/// of them without it); those it applied.
pub async fn upgrade(url: &str, until: Option<i64>) -> Result<Vec<i64>, Error> {
    use sqlx::Connection;
    let (_, before) = inspect(url).await?;
    let migrator = sqlx::migrate!("./migrations");
    let mut connection = sqlx::PgConnection::connect(url).await?;
    match until {
        Some(target) => migrator.run_to(target, &mut connection).await?,
        None => migrator.run(&mut connection).await?,
    }
    let (_, after) = inspect(url).await?;
    Ok(after.into_iter().filter(|v| !before.contains(v)).collect())
}

/// The migrations this version of RUNIX knows, by version.
pub fn known_migrations() -> Vec<i64> {
    sqlx::migrate!("./migrations")
        .iter()
        .map(|m| m.version)
        .collect()
}

/// What a database is, read without changing anything: its PostgreSQL version, and the
/// migrations of RUNIX applied to it.
pub async fn inspect(url: &str) -> Result<(String, Vec<i64>), Error> {
    use sqlx::Connection;
    let mut connection = sqlx::PgConnection::connect(url).await?;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&mut connection)
        .await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables WHERE table_name = '_sqlx_migrations')",
    )
    .fetch_one(&mut connection)
    .await?;
    let applied = if exists {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success ORDER BY version")
            .fetch_all(&mut connection)
            .await?
    } else {
        Vec::new()
    };
    Ok((version, applied))
}

pub mod scratch {
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// An address of this machine nothing listens on, for a program a test starts. One the
    /// system chooses (port 0) and that is let go may be given at once to another test, or
    /// to a connection: these are below those it chooses, and each is given once.
    pub fn address() -> SocketAddr {
        static GIVEN: AtomicU32 = AtomicU32::new(0);
        const FIRST: u32 = 20_000;
        const PORTS: u32 = 12_000;
        // Tests of several programs run at once: each begins at its own place.
        let place = std::process::id().wrapping_mul(64);
        for _ in 0..PORTS {
            let port = FIRST + place.wrapping_add(GIVEN.fetch_add(1, Ordering::Relaxed)) % PORTS;
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port as u16));
            if TcpListener::bind(address).is_ok() {
                return address;
            }
        }
        panic!("every port from {FIRST} on is taken");
    }

    pub struct Postgres {
        container: String,
        /// `postgres://…` to connect to it.
        pub url: String,
    }

    /// The image used, the latest major version of PostgreSQL.
    pub const IMAGE: &str = "postgres:18-alpine";

    impl Postgres {
        /// Runs `sql` with `psql` in the container; what it printed (unaligned, tuples
        /// only), or why not.
        pub fn psql(&self, sql: &str) -> Result<String, String> {
            let out = self
                .psql_command(sql, "psql")
                .output()
                .map_err(|e| e.to_string())?;
            if out.status.success() {
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
            }
        }

        /// `psql` running `sql` in the container, connected as `application`.
        pub fn psql_command(&self, sql: &str, application: &str) -> Command {
            let mut command = Command::new("docker");
            command.args([
                "exec",
                "--env",
                &format!("PGAPPNAME={application}"),
                &self.container,
                "psql",
                "--username=runix",
                "--no-align",
                "--tuples-only",
                "--set=ON_ERROR_STOP=1",
                "--command",
                sql,
            ]);
            command
        }

        /// `Err` with the reason when Docker is not there or the database does not start.
        pub fn start() -> Result<Postgres, String> {
            let out = Command::new("docker")
                .args([
                    "run",
                    "--detach",
                    "--rm",
                    "--label",
                    "runix=scratch-db",
                    // In memory: faster, and no volume left if the test is killed.
                    "--tmpfs",
                    "/var/lib/postgresql:size=2g",
                    "--env",
                    "POSTGRES_PASSWORD=runix",
                    "--env",
                    "POSTGRES_USER=runix",
                    "--publish",
                    "127.0.0.1::5432",
                    IMAGE,
                ])
                .output()
                .map_err(|e| format!("docker: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            let container = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let mut db = Postgres {
                container,
                url: String::new(),
            };
            let out = Command::new("docker")
                .args(["port", &db.container, "5432/tcp"])
                .output()
                .map_err(|e| format!("docker: {e}"))?;
            let port = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .and_then(|l| l.rsplit(':').next().map(str::to_owned))
                .ok_or("no port published")?;
            // Ready when it accepts connections over TCP (not during its first start).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                let ready = Command::new("docker")
                    .args([
                        "exec",
                        &db.container,
                        "pg_isready",
                        "--host=127.0.0.1",
                        "--username=runix",
                    ])
                    .output()
                    .is_ok_and(|o| o.status.success());
                if ready {
                    break;
                }
                if std::time::Instant::now() > deadline {
                    return Err("PostgreSQL did not start in 60 s".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            db.url = format!("postgres://runix:runix@127.0.0.1:{port}/runix");
            Ok(db)
        }
    }

    /// A table nobody reads or writes, until this is dropped.
    pub struct Held<'a> {
        database: &'a Postgres,
        session: std::process::Child,
        application: String,
    }

    impl Postgres {
        /// Locks a table: whatever reads or writes it from now on waits, until what this
        /// gives is dropped.
        pub fn hold(&self, table: &str) -> Result<Held<'_>, String> {
            let application = format!("runix-hold-{table}");
            let session = self
                .psql_command(
                    &format!(
                        "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(600)"
                    ),
                    &application,
                )
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| e.to_string())?;
            let held = Held {
                database: self,
                session,
                application,
            };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            // Asleep: it has its lock.
            while self.psql(&format!(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE application_name = '{}' AND wait_event = 'PgSleep'",
                held.application
            ))? != "1"
            {
                if std::time::Instant::now() > deadline {
                    return Err(format!("the table {table} was not locked in 60 s"));
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Ok(held)
        }
    }

    impl Drop for Held<'_> {
        fn drop(&mut self) {
            let _ = self.database.psql(&format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                 WHERE application_name = '{}'",
                self.application
            ));
            let _ = self.session.kill();
            let _ = self.session.wait();
        }
    }

    impl Drop for Postgres {
        fn drop(&mut self) {
            let _ = Command::new("docker")
                .args(["rm", "--force", "--volumes", &self.container])
                .output();
        }
    }
}
