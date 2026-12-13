//! The folders jobs keep from one run to the next (`cache: { directories }`), shared
//! between the machines of the server: an agent sends the archive it kept once a job
//! passed (its file as a blob of the store, deduplicated by its SHA-256), and the next
//! machine of the same system and architecture that runs the job, without that archive,
//! gets it. Kept by repository, system, architecture, job and branch: the three newest,
//! in `folders.json` of the data folder. A job gets those of the branch of its pipeline,
//! else those of its fallback branch (the branch a pull request targets, or the default
//! branch of the repository), never those of another branch. Never written by a pull
//! request from a fork. Their files are encrypted by the agents with the key of their
//! repository (derived from the secrets key, given with the jobs): one in clear is
//! refused. An archive no job used for the retention of the server
//! (`--cache-retention`, 30 days) is forgotten, and beyond the quota of a repository
//! (`--cache-quota`), the one unused the longest goes first.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{CacheView, CachesForgotten, FolderArchive, Task};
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
    /// Its file is encrypted with the key of the repository: those kept before were not,
    /// and are forgotten.
    #[serde(default)]
    encrypted: bool,
}

impl Entry {
    fn used(&self) -> u64 {
        self.used.max(self.at)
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
#[derive(Debug, Default)]
pub(crate) struct Kept {
    path: Option<PathBuf>,
    entries: Vec<Entry>,
}

impl Kept {
    pub(crate) fn open(path: PathBuf) -> Kept {
        let entries: Vec<Entry> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // Only encrypted archives are kept: the others are forgotten.
        let entries = entries.into_iter().filter(|e| e.encrypted).collect();
        Kept {
            path: Some(path),
            entries,
        }
    }

    fn save(&self) {
        if let (Some(path), Ok(json)) = (&self.path, serde_json::to_vec_pretty(&self.entries)) {
            let partial = path.with_extension("json.part");
            if std::fs::write(&partial, json).is_ok() {
                let _ = std::fs::rename(&partial, path);
            }
        }
    }

    /// The files of the archives kept: not collected with the artifacts.
    pub(crate) fn files(&self) -> impl Iterator<Item = String> + '_ {
        self.entries.iter().map(|e| e.archive.sha256.clone())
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
                loop {
                    // A file shared by two archives counts once.
                    let sizes: HashMap<&str, u64> = self
                        .entries
                        .iter()
                        .filter(|e| e.repository == repository)
                        .map(|e| (e.archive.sha256.as_str(), e.archive.size))
                        .collect();
                    if sizes.values().sum::<u64>() <= quota {
                        break;
                    }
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
struct Scope {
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
    let me = match running_on(inner, headers, task, None)? {
        Report::Running(me) => me,
        Report::Again => return Err(refuse(StatusCode::CONFLICT, "this job ended")),
    };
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
        match scope(&mut inner, &headers, Task { pipeline, job }) {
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

/// `GET /api/v1/agents/jobs/{pipeline}/{job}/folders/{sha256}`: only the file of an
/// archive that job may restore, on that platform.
pub(crate) async fn file(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job, sha256)): Path<(u64, usize, String)>,
) -> Response {
    let scope = {
        let mut inner = server.inner.lock().await;
        match scope(&mut inner, &headers, Task { pipeline, job }) {
            Ok(s) => s,
            Err(refusal) => return refusal.into_response(),
        }
    };
    let size = {
        let Ok(kept) = server.folders.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        match kept
            .for_scope(&scope)
            .into_iter()
            .find(|e| e.archive.sha256 == sha256)
        {
            Some(e) => e.archive.size,
            None => return refuse(StatusCode::NOT_FOUND, "no such archive").into_response(),
        }
    };
    let store = server.store.clone();
    let checked = tokio::task::spawn_blocking(move || store.checked(&sha256)).await;
    let local = match checked {
        Ok(Ok(local)) => local,
        Ok(Err(e)) => return refuse(StatusCode::NOT_FOUND, e.to_string()).into_response(),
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
        HeaderValue::from_static("application/gzip"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    response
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
    match server.store.size(&archive.sha256) {
        Some(size) => archive.size = size,
        None => {
            return refuse(StatusCode::CONFLICT, "its file was not sent first").into_response();
        }
    }
    // Kept encrypted, with the key of the repository, whatever the agent says.
    let store = server.store.clone();
    let sha = archive.sha256.clone();
    let encrypted = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut head = [0u8; 9];
        store
            .checked(&sha)
            .ok()
            .and_then(|path| std::fs::File::open(path).ok())
            .and_then(|mut f| f.read_exact(&mut head).ok())
            .is_some_and(|()| &head == b"RUNIXENC1")
    })
    .await
    .unwrap_or(false);
    if !encrypted {
        return refuse(
            StatusCode::BAD_REQUEST,
            "the folders are kept encrypted with the key of their repository: this file is not (an agent of an older version?)",
        )
        .into_response();
    }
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
    kept.entries.push(Entry {
        repository: repository.clone(),
        platform: platform.clone(),
        job: job.clone(),
        branch: branch.clone(),
        archive,
        at: now(),
        used: now(),
        encrypted: true,
    });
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
