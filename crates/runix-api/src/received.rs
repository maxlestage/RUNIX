//! The artifacts of earlier jobs a job downloads (`artifact: { download: NAME }`), given
//! to the agent that runs it, while it does: those its plan names, and nothing else of
//! the store.

use std::path::PathBuf;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_artifacts::{StoredArtifact, transfer};
use runix_executor::Status;
use runix_runner::protocol::{ForJob, StoredFile, Task};
use runix_workflow::{Action, PlannedJob};

use crate::{Inner, JobState, Pipeline, Refusal, Report, Shared, refuse, running_on};

/// What a job downloads: the pipeline and the place of the job that keeps it, none when
/// it is not known here, and its name.
pub(crate) struct Wanted<'a> {
    of: Option<(&'a Pipeline, usize)>,
    pipeline: u64,
    job: &'a str,
    name: &'a str,
}

impl<'a> Wanted<'a> {
    fn artifact(&self) -> Option<&'a StoredArtifact> {
        let (pipeline, job) = self.of?;
        let artifacts = &pipeline.jobs.get(job)?.artifacts;
        artifacts.iter().find(|a| a.name == self.name)
    }

    /// Why it is not there.
    fn missing(&self) -> String {
        let Some((pipeline, job)) = self.of else {
            return format!(
                "pipeline #{}, whose job {} kept it, is no longer there",
                self.pipeline, self.job
            );
        };
        let (id, name) = (self.job, self.name);
        match pipeline.jobs.get(job).map(|j| &j.state) {
            Some(JobState::Done(Status::Simulated)) => {
                format!("job {id} was simulated: it kept nothing")
            }
            Some(JobState::Done(Status::Passed)) => {
                format!("job {id} kept no artifact `{name}`, or it expired")
            }
            Some(state) => format!(
                "job {id} kept no artifact `{name}`: it {}",
                crate::observe::state_name(state).replace('_', " ")
            ),
            None => format!("no job {id} in pipeline #{}", self.pipeline),
        }
    }
}

/// What `job` of `pipeline` downloads.
pub(crate) fn wanted<'a>(
    pipelines: &'a [Pipeline],
    pipeline: &'a Pipeline,
    job: &'a PlannedJob,
) -> impl Iterator<Item = Wanted<'a>> {
    job.actions.iter().filter_map(move |action| {
        let Action::Download {
            name,
            from,
            pipeline: of,
            ..
        } = action
        else {
            return None;
        };
        let id = of.unwrap_or(pipeline.id);
        let from = from.as_deref().unwrap_or_default();
        let source = if id == pipeline.id {
            Some(pipeline)
        } else {
            let found = pipelines.binary_search_by_key(&id, |p| p.id);
            // Of the same repository: never what another one built.
            found
                .ok()
                .map(|at| &pipelines[at])
                .filter(|p| p.source.repository == pipeline.source.repository)
        };
        Some(Wanted {
            of: source.and_then(|p| {
                let at = p.plan.jobs.iter().position(|j| j.id == from)?;
                Some((p, at))
            }),
            pipeline: id,
            job: from,
            name,
        })
    })
}

/// The artifacts the unfinished pipelines are still to read: kept until then, whatever
/// their time.
pub(crate) fn awaited(pipelines: &[Pipeline]) -> impl Iterator<Item = (u64, usize, String)> {
    pipelines.iter().filter(|p| !p.done).flat_map(move |p| {
        let undone = (p.plan.jobs.iter().zip(p.jobs.iter()))
            .filter(|(_, job)| !matches!(job.state, JobState::Done(_)));
        undone.flat_map(move |(planned, _)| {
            wanted(pipelines, p, planned)
                .filter_map(|w| w.of.map(|(p, job)| (p.id, job, w.name.to_owned())))
        })
    })
}

/// `job`, to run alone in another pipeline than `of`: what it downloads is there.
pub(crate) fn apart(job: &mut PlannedJob, of: u64) {
    for action in &mut job.actions {
        if let Action::Download { pipeline, .. } = action {
            pipeline.get_or_insert(of);
        }
    }
}

/// The pipeline and the job an agent runs, for what it downloads.
fn running<'a>(
    inner: &'a mut Inner,
    headers: &HeaderMap,
    task: Task,
) -> Result<(&'a [Pipeline], &'a Pipeline, &'a PlannedJob), Refusal> {
    match running_on(inner, headers, task, None)? {
        Report::Running(_) => {}
        Report::Again => return Err(refuse(StatusCode::CONFLICT, "this job ended")),
    }
    let none = || refuse(StatusCode::NOT_FOUND, "no such job");
    let pipelines = &inner.pipelines;
    let pipeline = (pipelines.iter())
        .find(|p| p.id == task.pipeline)
        .ok_or_else(none)?;
    let job = pipeline.plan.jobs.get(task.job).ok_or_else(none)?;
    Ok((pipelines, pipeline, job))
}

/// `GET /api/v1/agents/jobs/{pipeline}/{job}/artifacts`.
pub(crate) async fn list(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
) -> Response {
    let signed = server.rules().require_signed_artifacts;
    let mut inner = server.inner.lock().await;
    let (pipelines, pipeline, planned) = match running(&mut inner, &headers, Task { pipeline, job })
    {
        Ok(found) => found,
        Err(refusal) => return refusal.into_response(),
    };
    let mut given: Vec<ForJob> = Vec::new();
    for wanted in wanted(pipelines, pipeline, planned) {
        if (given.iter()).any(|g| g.job == wanted.job && g.name == wanted.name) {
            continue;
        }
        let files = match (wanted.artifact(), wanted.of) {
            (Some(artifact), Some((of, _))) if signed => {
                // Under the policy, only what its signature still covers.
                crate::artifacts::unsigned(&server, &of.source, of.id, wanted.job, artifact)
                    .map_or(Ok(artifact), |why| Err(format!("policy: {why}")))
            }
            (Some(artifact), _) => Ok(artifact),
            (None, _) => Err(wanted.missing()),
        };
        given.push(ForJob {
            job: wanted.job.to_owned(),
            name: wanted.name.to_owned(),
            refused: files.as_ref().err().cloned(),
            files: files.map_or_else(|_| Vec::new(), |a| a.files.to_vec()),
        });
    }
    Json(given).into_response()
}

/// Of these SHA-256, the files of the artifacts that job downloads.
async fn allowed(
    server: &Shared,
    headers: &HeaderMap,
    task: Task,
    asked: &[String],
) -> Result<Vec<StoredFile>, Refusal> {
    let signed = server.rules().require_signed_artifacts;
    let mut inner = server.inner.lock().await;
    let (pipelines, pipeline, planned) = running(&mut inner, headers, task)?;
    let artifacts: Vec<&StoredArtifact> = wanted(pipelines, pipeline, planned)
        .filter_map(|w| {
            let (artifact, (of, _)) = w.artifact().zip(w.of)?;
            let refused = signed
                && crate::artifacts::unsigned(server, &of.source, of.id, w.job, artifact).is_some();
            (!refused).then_some(artifact)
        })
        .collect();
    let asked: std::collections::HashSet<&str> = asked.iter().map(String::as_str).collect();
    let mut found: std::collections::BTreeMap<&str, &StoredFile> = Default::default();
    for file in artifacts.iter().flat_map(|a| a.files.iter()) {
        if asked.contains(file.sha256.as_str()) {
            found.entry(&file.sha256).or_insert(file);
        }
    }
    if found.len() < asked.len() {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "not a file of an artifact this job downloads",
        ));
    }
    Ok(found.into_values().cloned().collect())
}

/// `GET /api/v1/agents/jobs/{pipeline}/{job}/artifacts/{sha256}`.
pub(crate) async fn file(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job, sha256)): Path<(u64, usize, String)>,
) -> Response {
    match allowed(&server, &headers, Task { pipeline, job }, &[sha256]).await {
        Ok(files) => crate::artifacts::serve(&server, &headers, &files[0]).await,
        Err(refusal) => refusal.into_response(),
    }
}

/// `POST /api/v1/agents/jobs/{pipeline}/{job}/artifacts/together`: small files, in one
/// answer.
pub(crate) async fn together(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
    Json(asked): Json<Vec<String>>,
) -> Response {
    let files = match allowed(&server, &headers, Task { pipeline, job }, &asked).await {
        Ok(files) => files,
        Err(refusal) => return refusal.into_response(),
    };
    let size: u64 = files.iter().map(|f| f.size).sum();
    if files.len() > transfer::LOT_FILES || size > transfer::LOT_MOST / 2 {
        let why = "too many files for one answer: ask for them in several";
        return refuse(StatusCode::PAYLOAD_TOO_LARGE, why).into_response();
    }
    let gzip = crate::artifacts::accepts_gzip(&headers);
    let store = server.store.clone();
    let made = tokio::task::spawn_blocking(move || -> std::io::Result<(Vec<u8>, bool)> {
        let there = files
            .iter()
            .map(|f| Ok((f.sha256.as_str(), store.checked(&f.sha256)?)))
            .collect::<std::io::Result<Vec<(&str, PathBuf)>>>()?;
        let named: Vec<(&str, &std::path::Path)> =
            there.iter().map(|(s, p)| (*s, p.as_path())).collect();
        let lot = transfer::bundle(&named)?;
        Ok(match gzip.then(|| transfer::smaller(&lot)).transpose()? {
            Some(Some(packed)) => (packed, true),
            _ => (lot, false),
        })
    });
    let (bytes, packed) = match made.await {
        Ok(Ok(made)) => made,
        Ok(Err(e)) => {
            let status = match e.kind() {
                std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
                std::io::ErrorKind::InvalidData => StatusCode::INTERNAL_SERVER_ERROR,
                // A place that may have it does not answer: later.
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            return refuse(status, e.to_string()).into_response();
        }
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let mut response = bytes.into_response();
    if packed {
        response.headers_mut().insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static(transfer::GZIP),
        );
    }
    response
}
