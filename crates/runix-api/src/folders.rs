//! The folders jobs keep from one run to the next (`cache: { directories }`), shared
//! between the machines of the server: an agent sends the archive it kept once a job
//! passed (its file as a blob of the store, deduplicated by its SHA-256), and the next
//! machine of the same system and architecture that runs the job, without that archive,
//! gets it. Kept by repository, system, architecture, job and branch: the three newest,
//! in `folders.json` of the data folder. A job gets those of the branch of its pipeline,
//! else those of its fallback branch (the branch a pull request targets, or the default
//! branch of the repository), never those of another branch. Never written by a pull
//! request from a fork.

use std::path::PathBuf;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{FolderArchive, Task};
use serde::{Deserialize, Serialize};

use crate::{Refusal, Report, Shared, refuse, running_on};

/// The archives kept for a job on a platform and a branch: the newest first, older ones
/// forgotten.
const KEPT: usize = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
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
}

/// The archives the server keeps, and where it writes them down.
#[derive(Debug, Default)]
pub(crate) struct Kept {
    path: Option<PathBuf>,
    entries: Vec<Entry>,
}

impl Kept {
    pub(crate) fn open(path: PathBuf) -> Kept {
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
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
    let Ok(kept) = server.folders.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let found = kept.for_scope(&scope);
    // The very key, of its branch first; else the newest of its branch, else of its
    // fallback.
    let exact = found.iter().find(|e| e.archive.meta.key == wanted.key);
    match exact.or(found.first()) {
        Some(entry) => Json(FolderArchive {
            branch: entry.branch.clone(),
            ..entry.archive.clone()
        })
        .into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no folders kept for this job").into_response(),
    }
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
        at: runix_runner::protocol::now_millis(),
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
    StatusCode::NO_CONTENT.into_response()
}
