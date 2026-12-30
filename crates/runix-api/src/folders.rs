//! The folders jobs keep from one run to the next (`cache: { directories }`), shared
//! between the machines of the server: an agent sends the archive it kept once a job
//! passed (its pieces, each a blob of the store, kept once whatever the archives that
//! have it, and their list, another blob), and the next machine of the same system and
//! architecture that runs the job gets the pieces it has not. Kept by repository,
//! system, architecture, job and branch: the three newest, in `folders.json` of the data
//! folder. A job gets those of the branch of its pipeline,
//! else those of its fallback branch (the branch a pull request targets, or the default
//! branch of the repository), never those of another branch. Never written by a pull
//! request from a fork. Their pieces are encrypted by the agents with the key of their
//! repository (derived from the secrets key, given with the jobs): one in clear is
//! refused. An archive no job used for the retention of the server
//! (`--cache-retention`, 30 days) is forgotten, and beyond the quota of a repository
//! (`--cache-quota`), the one unused the longest goes first.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_artifacts::Store;
use runix_runner::protocol::{CacheView, CachesForgotten, FolderArchive, SealedPiece, Task};
use serde::{Deserialize, Serialize};

use crate::{Refusal, Report, Shared, refuse, running_on};

/// Now, in milliseconds since 1970.
pub(crate) fn now() -> u64 {
    runix_runner::protocol::now_millis()
}

pub(crate) fn bytes(size: u64) -> String {
    match size {
        0..1_000 => format!("{size} B"),
        1_000..1_000_000 => format!("{:.1} kB", size as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", size as f64 / 1e6),
        _ => format!("{:.1} GB", size as f64 / 1e9),
    }
}

fn days(time: std::time::Duration) -> String {
    match time.as_secs() {
        s if s >= 86_400 && s % 86_400 == 0 => format!("{} days", s / 86_400),
        s if s >= 3_600 && s % 3_600 == 0 => format!("{} hours", s / 3_600),
        s => format!("{s} s"),
    }
}

/// The archives kept for a job on a platform and a branch: the newest first, older ones
/// forgotten.
const KEPT: usize = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Entry {
    repository: String,
    /// `linux-x86_64`.
    platform: String,
    job: String,
    /// The branch of the pipeline that kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    archive: FolderArchive,
    /// When it was kept, in milliseconds since 1970.
    at: u64,
    /// When a job last asked for it, or kept it.
    #[serde(default)]
    used: u64,
    /// It is a list of pieces: those kept before were one file, and are forgotten.
    #[serde(default)]
    pieced: bool,
    /// Its pieces, read from their list; not known while its bucket does not answer.
    #[serde(skip)]
    pieces: Option<Arc<Vec<SealedPiece>>>,
}

impl Entry {
    fn used(&self) -> u64 {
        self.used.max(self.at)
    }

    /// Its pieces, each once, with their size.
    fn each(&self) -> impl Iterator<Item = (&str, u64)> {
        let mut seen = HashSet::new();
        self.pieces
            .iter()
            .flat_map(|pieces| pieces.iter())
            .filter(move |p| seen.insert(p.sha256.as_str()))
            .map(|p| (p.sha256.as_str(), p.size))
    }
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the folders of {}", self.job)?;
        if let Some(branch) = &self.branch {
            write!(f, " on branch {branch}")?;
        }
        write!(
            f,
            " (key {}, {})",
            self.archive.meta.key,
            bytes(self.archive.size)
        )
    }
}

/// The archives the server keeps, and where it writes them down.
#[derive(Debug)]
pub(crate) struct Kept {
    path: PathBuf,
    store: Store,
    entries: Vec<Entry>,
}

/// The pieces looked at together when an archive is kept.
const TOGETHER: usize = 16;

/// The most bytes of a list of pieces.
const LIST: u64 = 64 << 20;

/// The pieces of the list `sha256` of the store. None when there is no such list any
/// more; an error when that cannot be known now.
fn listed(store: &Store, sha256: &str) -> std::io::Result<Option<Vec<SealedPiece>>> {
    let path = match store.checked(sha256) {
        Ok(path) => path,
        Err(e) => {
            return match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData => Ok(None),
                _ => Err(e),
            };
        }
    };
    if std::fs::metadata(&path)?.len() > LIST {
        return Ok(None);
    }
    let pieces: Option<Vec<SealedPiece>> = serde_json::from_slice(&std::fs::read(path)?).ok();
    Ok(pieces.filter(|pieces| pieces.iter().all(|p| runix_artifacts::valid(&p.sha256))))
}

impl Kept {
    pub(crate) fn open(path: PathBuf, store: Store) -> Kept {
        let entries: Vec<Entry> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // Those of a version before the pieces are forgotten.
        let entries = entries.into_iter().filter(|e| e.pieced).collect();
        let mut kept = Kept {
            path,
            store,
            entries,
        };
        kept.read();
        kept
    }

    /// Reads the lists not read yet; an archive whose list is gone is forgotten.
    fn read(&mut self) {
        let store = &self.store;
        self.entries.retain_mut(|e| {
            if e.pieces.is_none() {
                match listed(store, &e.archive.sha256) {
                    Ok(Some(pieces)) => e.pieces = Some(Arc::new(pieces)),
                    Ok(None) => return false,
                    Err(why) => tracing::warn!("the pieces of {e} are not known: {why}"),
                }
            }
            true
        });
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(&self.entries) {
            let partial = self.path.with_extension("json.part");
            if std::fs::write(&partial, json).is_ok() {
                let _ = std::fs::rename(&partial, &self.path);
            }
        }
    }

    /// The files of the archives kept: not collected with the artifacts. None when those
    /// of one are not known: nothing is to be collected then.
    pub(crate) fn files(&mut self) -> Option<Vec<String>> {
        self.read();
        let mut files = Vec::new();
        for entry in &self.entries {
            files.push(entry.archive.sha256.clone());
            files.extend(entry.pieces.as_ref()?.iter().map(|p| p.sha256.clone()));
        }
        Some(files)
    }

    /// The files of the archives kept, with their size when it is known; the pieces of
    /// one whose list cannot be read now are left out.
    pub(crate) fn each(&mut self) -> Vec<(String, Option<u64>)> {
        self.read();
        let mut files = Vec::new();
        for entry in &self.entries {
            files.push((entry.archive.sha256.clone(), None));
            files.extend(
                entry
                    .each()
                    .map(|(sha256, size)| (sha256.to_owned(), Some(size))),
            );
        }
        files
    }

    /// Forgets the archives that need one of these files, which are lost; said.
    pub(crate) fn without(&mut self, lost: &HashSet<String>) -> Vec<String> {
        let (gone, stay): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|e| {
                lost.contains(&e.archive.sha256)
                    || e.each().any(|(sha256, _)| lost.contains(sha256))
            });
        self.entries = stay;
        if !gone.is_empty() {
            self.save();
        }
        gone.iter().map(Entry::to_string).collect()
    }

    fn of<'a>(
        &'a self,
        repository: &'a str,
        platform: &'a str,
        job: &'a str,
    ) -> impl Iterator<Item = &'a Entry> + 'a {
        self.entries
            .iter()
            .filter(move |e| e.repository == repository && e.platform == platform && e.job == job)
    }

    /// Forgets the archives unused for longer than the retention, then, in each
    /// repository over its quota, those unused the longest; each with why.
    pub(crate) fn evict(&mut self, retention: &crate::Retention, now: u64) -> Vec<(Entry, String)> {
        let mut gone = Vec::new();
        if let Some(keep) = retention.cache_keep {
            let since = now.saturating_sub(u64::try_from(keep.as_millis()).unwrap_or(u64::MAX));
            let (old, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.entries)
                .into_iter()
                .partition(|e| e.used() < since);
            self.entries = kept;
            let why = format!("unused for {}", days(keep));
            gone.extend(old.into_iter().map(|e| (e, why.clone())));
        }
        if let Some(quota) = retention.cache_quota {
            let repositories: BTreeSet<String> =
                self.entries.iter().map(|e| e.repository.clone()).collect();
            for repository in repositories {
                // A piece of several archives counts once: how many have each.
                let mut shared: HashMap<String, usize> = HashMap::new();
                let mut used = 0;
                for entry in self.entries.iter().filter(|e| e.repository == repository) {
                    for (sha256, size) in entry.each() {
                        let count = shared.entry(sha256.to_owned()).or_default();
                        *count += 1;
                        used += if *count == 1 { size } else { 0 };
                    }
                }
                while used > quota {
                    let Some(oldest) = self
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| e.repository == repository)
                        .min_by_key(|(_, e)| e.used())
                        .map(|(i, _)| i)
                    else {
                        break;
                    };
                    let entry = self.entries.remove(oldest);
                    for (sha256, size) in entry.each() {
                        if let Some(count) = shared.get_mut(sha256) {
                            *count -= 1;
                            used -= if *count == 0 { size } else { 0 };
                        }
                    }
                    gone.push((
                        entry,
                        format!(
                            "unused the longest, to keep {repository} under its cache quota of {}",
                            bytes(quota)
                        ),
                    ));
                }
            }
        }
        if !gone.is_empty() {
            self.save();
        }
        gone
    }

    /// Whether it has one that a job of `scope` may restore.
    pub(crate) fn has(&self, scope: &Scope) -> bool {
        !self.for_scope(scope).is_empty()
    }

    /// The archives a job of `scope` may restore: of its branch, then of its fallback;
    /// each the newest first.
    fn for_scope<'a>(&'a self, scope: &'a Scope) -> Vec<&'a Entry> {
        let mut found: Vec<&Entry> = self
            .of(&scope.repository, &scope.platform, &scope.job)
            .filter(|e| {
                e.branch == scope.branch || (scope.fallback.is_some() && e.branch == scope.fallback)
            })
            .collect();
        // Its own branch first, then the newest.
        found.sort_by_key(|e| (e.branch != scope.branch, std::cmp::Reverse(e.at)));
        found
    }
}

/// Where a job runs, as the server knows it.
pub(crate) struct Scope {
    repository: String,
    /// `linux-x86_64`.
    platform: String,
    job: String,
    fork: bool,
    folders: Option<runix_workflow::Folders>,
    /// The name of the machine of the agent.
    machine: String,
    /// The branch of its pipeline.
    branch: Option<String>,
    /// The branch whose archives it gets when its own has none.
    fallback: Option<String>,
}

/// The scope of the job of `task`, when it runs on the agent that asks.
fn scope(inner: &mut crate::Inner, headers: &HeaderMap, task: Task) -> Result<Scope, Refusal> {
    match running_on(inner, headers, task, None)? {
        Report::Running(me) => scope_of(inner, me, task),
        Report::Again => Err(refuse(StatusCode::CONFLICT, "this job ended")),
    }
}

/// The same to read them, also before the job is given to that agent ([`crate::ahead`]).
fn readable(inner: &mut crate::Inner, headers: &HeaderMap, task: Task) -> Result<Scope, Refusal> {
    let me = inner.agent(headers)?;
    if crate::ahead::may_prepare(inner, me, task) {
        return scope_of(inner, me, task);
    }
    scope(inner, headers, task)
}

/// The scope of the job of `task` on agent `me`.
pub(crate) fn scope_of(inner: &crate::Inner, me: usize, task: Task) -> Result<Scope, Refusal> {
    let machine = &inner.agents[me].profile.machine;
    let platform = format!(
        "{}-{}",
        machine.platform,
        runix_workflow::normalize_arch(&machine.architecture)
    );
    let name = machine.name.clone();
    let Some(pipeline) = inner.pipelines.iter().find(|p| p.id == task.pipeline) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such pipeline"));
    };
    let Some(planned) = pipeline.plan.jobs.get(task.job) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such job"));
    };
    let fallback = planned
        .folders
        .as_ref()
        .and_then(|f| f.fallback.clone())
        .filter(|f| Some(f) != pipeline.branch.as_ref());
    Ok(Scope {
        repository: pipeline.source.repository.clone(),
        platform,
        job: planned.id.clone(),
        fork: pipeline.fork,
        folders: planned.folders.clone(),
        machine: name,
        branch: pipeline.branch.clone(),
        fallback,
    })
}

#[derive(Deserialize)]
pub(crate) struct Wanted {
    key: String,
}

/// `GET /api/v1/agents/jobs/{pipeline}/{job}/folders?key=KEY`.
pub(crate) async fn find(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
    Query(wanted): Query<Wanted>,
) -> Response {
    let scope = {
        let mut inner = server.inner.lock().await;
        match readable(&mut inner, &headers, Task { pipeline, job }) {
            Ok(s) => s,
            Err(refusal) => return refusal.into_response(),
        }
    };
    let Ok(mut kept) = server.folders.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let at = now();
    for (entry, why) in kept.evict(&server.config.retention, at) {
        tracing::info!("folders forgotten: {entry}, {why}");
    }
    let found = kept.for_scope(&scope);
    // The very key, of its branch first; else the newest of its branch, else of its
    // fallback.
    let exact = found.iter().find(|e| e.archive.meta.key == wanted.key);
    let Some(archive) = exact.or(found.first()).map(|entry| FolderArchive {
        branch: entry.branch.clone(),
        ..entry.archive.clone()
    }) else {
        return refuse(StatusCode::NOT_FOUND, "no folders kept for this job").into_response();
    };
    // Used now: the last to go beyond the quota.
    if let Some(entry) = kept.entries.iter_mut().find(|e| {
        e.repository == scope.repository
            && e.platform == scope.platform
            && e.job == scope.job
            && e.branch == archive.branch
            && e.archive.meta.key == archive.meta.key
    }) {
        entry.used = at;
    }
    kept.save();
    Json(archive).into_response()
}

/// `GET /api/v1/agents/jobs/{pipeline}/{job}/folders/{sha256}`: only the list, or a
/// piece, of an archive that job may restore, on that platform.
pub(crate) async fn file(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job, sha256)): Path<(u64, usize, String)>,
) -> Response {
    let scope = {
        let mut inner = server.inner.lock().await;
        match readable(&mut inner, &headers, Task { pipeline, job }) {
            Ok(s) => s,
            Err(refusal) => return refusal.into_response(),
        }
    };
    let size = {
        let Ok(kept) = server.folders.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        match kept.for_scope(&scope).into_iter().find_map(|e| {
            if e.archive.sha256 == sha256 {
                return Some(None);
            }
            let mut pieces = e.pieces.iter().flat_map(|pieces| pieces.iter());
            pieces.find(|p| p.sha256 == sha256).map(|p| Some(p.size))
        }) {
            Some(size) => size,
            None => return refuse(StatusCode::NOT_FOUND, "no such archive").into_response(),
        }
    };
    let store = server.store.clone();
    let checked = tokio::task::spawn_blocking(move || store.checked(&sha256)).await;
    let local = match checked {
        Ok(Ok(local)) => local,
        Ok(Err(e)) => {
            let status = match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData => {
                    // No copy can give it: the archives that need it are forgotten, and
                    // the job that asked, which now does the work, sends it again.
                    let _ =
                        tokio::task::spawn_blocking(move || crate::upkeep::mourn(&server)).await;
                    StatusCode::NOT_FOUND
                }
                // A place that may have it does not answer.
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            return refuse(status, e.to_string()).into_response();
        }
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let opened = match tokio::fs::File::open(&local).await {
        Ok(f) => f,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let mut response = Body::from_stream(tokio_util::io::ReaderStream::new(opened)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Some(size) = size {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    }
    response
}

/// The pieces of the list `sha256`, once each is here, of the size it says, and
/// encrypted: whatever the agent says, the store holds none in clear.
fn pieces_sent(
    store: &Store,
    sha256: &str,
    known: &HashSet<String>,
) -> Result<Vec<SealedPiece>, Refusal> {
    use std::io::Read;
    const MAGIC: &[u8] = runix_secrets::pieces::MAGIC;
    let not_sent =
        |what: String| refuse(StatusCode::CONFLICT, format!("{what} was not sent first"));
    if store.size(sha256).is_none() {
        return Err(not_sent("the list of its pieces".into()));
    }
    let pieces = listed(store, sha256)
        .map_err(|e| refuse(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?
        .ok_or_else(|| {
            refuse(
                StatusCode::BAD_REQUEST,
                "the folders are kept in pieces: this file is not the list of them (an agent of an older version?)",
            )
        })?;
    let look = |piece: &SealedPiece| {
        if store.size(&piece.sha256) != Some(piece.size) {
            return Err(not_sent(format!("a piece, {},", piece.sha256)));
        }
        if known.contains(&piece.sha256) {
            return Ok(());
        }
        let mut file = store
            .checked(&piece.sha256)
            .and_then(std::fs::File::open)
            .map_err(|e| match e.kind() {
                // Its copies, which it was not asked for, are all damaged.
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData => {
                    not_sent(format!("a piece, {},", piece.sha256))
                }
                _ => refuse(StatusCode::SERVICE_UNAVAILABLE, e.to_string()),
            })?;
        let mut head = [0; MAGIC.len()];
        if file.read_exact(&mut head).is_ok() && head == MAGIC {
            return Ok(());
        }
        Err(refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "the folders are kept encrypted with the key of their repository: the piece {} is not",
                piece.sha256
            ),
        ))
    };
    let mut seen = HashSet::new();
    let each: Vec<&SealedPiece> = pieces
        .iter()
        .filter(|p| seen.insert(p.sha256.as_str()))
        .collect();
    // Every one looked at, whatever the first says: the agent is asked for all those that
    // are damaged at once.
    let refused = std::thread::scope(|scope| {
        let look = &look;
        let looks: Vec<_> = each
            .chunks(each.len().div_ceil(TOGETHER).max(1))
            .map(|some| {
                scope.spawn(move || {
                    let refused = some.iter().filter_map(|piece| look(piece).err());
                    refused.collect::<Vec<Refusal>>().into_iter().next()
                })
            })
            .collect();
        let stopped = || refuse(StatusCode::INTERNAL_SERVER_ERROR, "the look stopped");
        let refused = looks
            .into_iter()
            .filter_map(|l| l.join().unwrap_or_else(|_| Some(stopped())));
        refused.collect::<Vec<Refusal>>().into_iter().next()
    });
    match refused {
        Some(refusal) => Err(refusal),
        None => Ok(pieces),
    }
}

/// `POST /api/v1/agents/jobs/{pipeline}/{job}/folders`.
pub(crate) async fn keep(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
    Json(mut archive): Json<FolderArchive>,
) -> Response {
    let Scope {
        repository,
        platform,
        job,
        fork,
        folders,
        machine,
        branch,
        ..
    } = {
        let mut inner = server.inner.lock().await;
        match scope(&mut inner, &headers, Task { pipeline, job }) {
            Ok(s) => s,
            Err(refusal) => return refusal.into_response(),
        }
    };
    // The code of a fork could put anything in them, for the next jobs of the project.
    if fork || folders.as_ref().is_some_and(|f| f.read_only) {
        return refuse(
            StatusCode::FORBIDDEN,
            "a pull request from a fork reads the folders of its jobs, never writes them",
        )
        .into_response();
    }
    if folders.is_none() {
        return refuse(StatusCode::BAD_REQUEST, "this job keeps no folders").into_response();
    }
    let key = &archive.meta.key;
    if key.len() != 16 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return refuse(StatusCode::BAD_REQUEST, "not a key of folders").into_response();
    }
    if !runix_artifacts::valid(&archive.sha256) {
        return refuse(StatusCode::BAD_REQUEST, "not a SHA-256").into_response();
    }
    // Those the archives of the repository have were looked at when they were kept.
    let known: HashSet<String> = match server.folders.lock() {
        Ok(kept) => kept
            .entries
            .iter()
            .filter(|e| e.repository == repository)
            .flat_map(|e| e.each().map(|(sha256, _)| sha256.to_owned()))
            .collect(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let store = server.store.clone();
    let sha256 = archive.sha256.clone();
    let looked = tokio::task::spawn_blocking(move || pieces_sent(&store, &sha256, &known)).await;
    let pieces = match looked {
        Ok(Ok(pieces)) => pieces,
        Ok(Err(refusal)) => return refusal.into_response(),
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let mut entry = Entry {
        repository: repository.clone(),
        platform: platform.clone(),
        job: job.clone(),
        branch: branch.clone(),
        archive: archive.clone(),
        at: now(),
        used: now(),
        pieced: true,
        pieces: Some(Arc::new(pieces)),
    };
    archive.size = entry.each().map(|(_, size)| size).sum();
    let retention = server.config.retention;
    if let Some(quota) = retention.cache_quota.filter(|q| archive.size > *q) {
        return refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "{} is more than the cache quota of a repository on this server, {}",
                bytes(archive.size),
                bytes(quota)
            ),
        )
        .into_response();
    }
    archive.machine = Some(machine);
    archive.branch = None;
    let Ok(mut kept) = server.folders.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let same = |e: &Entry| {
        e.repository == repository && e.platform == platform && e.job == job && e.branch == branch
    };
    kept.entries
        .retain(|e| !(same(e) && e.archive.meta.key == archive.meta.key));
    entry.archive = archive;
    kept.entries.push(entry);
    // Only the newest of each job and branch stay.
    let mut of: Vec<u64> = kept
        .entries
        .iter()
        .filter(|e| same(e))
        .map(|e| e.at)
        .collect();
    of.sort_unstable_by(|a, b| b.cmp(a));
    if let Some(&oldest) = of.get(KEPT - 1) {
        kept.entries.retain(|e| !same(e) || e.at >= oldest);
    }
    kept.save();
    let forgotten: Vec<String> = kept
        .evict(&retention, now())
        .into_iter()
        .map(|(entry, why)| format!("{entry}, {why}"))
        .collect();
    if forgotten.is_empty() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        Json(runix_runner::protocol::FoldersKept { forgotten }).into_response()
    }
}

impl Entry {
    fn view(&self) -> CacheView {
        CacheView {
            repository: self.repository.clone(),
            platform: self.platform.clone(),
            job: self.job.clone(),
            branch: self.branch.clone(),
            key: self.archive.meta.key.clone(),
            size: self.archive.size,
            sha256: self.archive.sha256.clone(),
            machine: self.archive.machine.clone(),
            kept_at: self.at,
            used_at: self.used(),
        }
    }
}

/// Which archives a request is about.
#[derive(Deserialize)]
pub(crate) struct Which {
    repository: Option<String>,
    branch: Option<String>,
    job: Option<String>,
}

impl Which {
    fn matches(&self, e: &Entry) -> bool {
        self.repository.as_ref().is_none_or(|r| *r == e.repository)
            && self
                .branch
                .as_ref()
                .is_none_or(|b| Some(b) == e.branch.as_ref())
            && self.job.as_ref().is_none_or(|j| *j == e.job)
    }
}

/// `GET /api/v1/caches`: the archives of folders the server holds, those of the
/// projects of the token only; by repository, branch and job, the most recently used
/// first.
pub(crate) async fn list(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(which): Query<Which>,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(mut kept) = server.folders.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    kept.evict(&server.config.retention, now());
    let mut found: Vec<CacheView> = kept
        .entries
        .iter()
        .filter(|e| who.covers(&e.repository) && which.matches(e))
        .map(Entry::view)
        .collect();
    found.sort_by(|a, b| {
        (
            &a.repository,
            &a.branch,
            &a.job,
            std::cmp::Reverse(a.used_at),
        )
            .cmp(&(
                &b.repository,
                &b.branch,
                &b.job,
                std::cmp::Reverse(b.used_at),
            ))
    });
    Json(found).into_response()
}

/// `DELETE /api/v1/caches?repository=R`: forgets the archives of folders of a
/// repository (of a branch, of a job); the next run of their jobs starts without them.
/// Their files go with the next collection.
pub(crate) async fn forget(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(which): Query<Which>,
) -> Response {
    let Some(repository) = which.repository.as_deref() else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "which repository: ?repository=URL (and &branch=, &job= to narrow it)",
        )
        .into_response();
    };
    if let Err(refusal) = crate::access::caller(&server, &headers)
        .and_then(|who| crate::access::within(&who, repository))
    {
        return refusal.into_response();
    }
    let Ok(mut kept) = server.folders.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let (gone, stay): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut kept.entries)
        .into_iter()
        .partition(|e| which.matches(e));
    kept.entries = stay;
    kept.save();
    for entry in &gone {
        tracing::info!("folders forgotten: {entry}, on request");
    }
    Json(CachesForgotten {
        forgotten: gone.iter().map(Entry::view).collect(),
    })
    .into_response()
}
