//! The artifacts on the server: the agents send the files of the artifacts of a job
//! that passed (only the ones the server does not have yet), the server keeps them by
//! their SHA-256 and serves them, checked, to the people and tools allowed to read the
//! pipeline.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use runix_artifacts::{PutError, StoredArtifact};
use runix_executor::Stream;
use runix_runner::protocol::{Line, StoredFile};

use crate::{Shared, refuse};

/// `POST /api/v1/agents/blobs/missing`: of the SHA-256 given, those not kept yet.
pub(crate) async fn missing(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(wanted): Json<Vec<String>>,
) -> Response {
    if let Err(refusal) = server.inner.lock().await.agent(&headers) {
        return refusal.into_response();
    }
    if let Some(bad) = wanted.iter().find(|s| !runix_artifacts::valid(s)) {
        return refuse(StatusCode::BAD_REQUEST, format!("not a SHA-256: {bad}")).into_response();
    }
    // With a bucket, asking it is a request on the network: not on this thread.
    let store = server.store.clone();
    match tokio::task::spawn_blocking(move || store.missing(&wanted)).await {
        Ok(missing) => Json(missing).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `PUT /api/v1/agents/blobs/{sha256}`: a file, received as it comes, kept only if its
/// content has that SHA-256.
pub(crate) async fn put(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(sha256): Path<String>,
    body: Body,
) -> Response {
    let response = receive(&server, &headers, &sha256, body).await;
    let result = match response.status() {
        StatusCode::CREATED => "stored",
        StatusCode::INSUFFICIENT_STORAGE => "disk_full",
        StatusCode::UNPROCESSABLE_ENTITY => "mismatch",
        StatusCode::PAYLOAD_TOO_LARGE => "too_large",
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "refused",
        _ => "error",
    };
    if let Ok(mut m) = server.metrics.lock() {
        *m.uploads.entry(result).or_default() += 1;
    }
    response
}

async fn receive(
    server: &crate::Server,
    headers: &HeaderMap,
    sha256: &str,
    body: Body,
) -> Response {
    // The lock is not held while the file arrives.
    if let Err(refusal) = server.inner.lock().await.agent(headers) {
        return refusal.into_response();
    }
    if !runix_artifacts::valid(sha256) {
        return refuse(StatusCode::BAD_REQUEST, "not a SHA-256").into_response();
    }
    if server.config.lab && server.inner.lock().await.disk_full() {
        return refuse(
            StatusCode::INSUFFICIENT_STORAGE,
            "disk full (RUNIX LAB: fault injected)",
        )
        .into_response();
    }
    let mut incoming = match server.store.receive(sha256) {
        Ok(i) => i,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let mut body = body;
    while let Some(frame) = body.frame().await {
        let frame = match frame {
            Ok(f) => f,
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        };
        if let Ok(data) = frame.into_data()
            && let Err(e) = incoming.write(&data)
        {
            return put_error(e);
        }
    }
    match incoming.finish() {
        Ok(_) => StatusCode::CREATED.into_response(),
        Err(e) => put_error(e),
    }
}

fn put_error(e: PutError) -> Response {
    let code = match e {
        PutError::Mismatch { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        PutError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
        PutError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    refuse(code, e.to_string()).into_response()
}

/// The artifacts an agent reports, kept only when every file is in the store with the
/// size announced; the others are dropped, and the log says so.
pub(crate) fn accept(
    server: &crate::Server,
    artifacts: Vec<StoredArtifact>,
    log: &mut Vec<Line>,
) -> Vec<StoredArtifact> {
    artifacts
        .into_iter()
        .filter(|artifact| {
            let missing: Vec<&StoredFile> = artifact
                .files
                .iter()
                .filter(|f| server.store.size(&f.sha256) != Some(f.size))
                .collect();
            if missing.is_empty() {
                true
            } else {
                log.push(Line::now(
                    Stream::Runix,
                    format!(
                        "artifact {} dropped: {} files were not received ({})",
                        artifact.name,
                        missing.len(),
                        missing[0].path
                    ),
                ));
                false
            }
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|mut artifact| {
            artifact.leaks = leaks(server, &artifact);
            if !artifact.leaks.is_empty() {
                log.push(Line::now(
                    Stream::Runix,
                    format!(
                        "{} in artifact {}: {}",
                        crate::LEAKED,
                        artifact.name,
                        artifact.leaks.join(", ")
                    ),
                ));
            }
            artifact
        })
        .collect()
}

/// The credentials of known services in the text files of an artifact (up to 5 MB each).
fn leaks(server: &crate::Server, artifact: &StoredArtifact) -> Vec<String> {
    let mut out = Vec::new();
    for file in artifact.files.iter().filter(|f| f.size <= 5 << 20) {
        let Ok(path) = server.store.checked(&file.sha256) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for leak in runix_security::leaks::in_text(&file.path, &text) {
            out.push(format!(
                "{}:{} {} {}",
                leak.file, leak.line, leak.rule, leak.excerpt
            ));
        }
    }
    out
}

/// Why the signature the server made of an artifact when it received it does not hold
/// (none, a key changed, or the artifact changed since), if it does not.
pub(crate) fn unsigned(
    server: &crate::Server,
    source: &runix_runner::protocol::Source,
    pipeline: u64,
    job: &str,
    artifact: &StoredArtifact,
) -> Option<String> {
    let Some(signature) = &artifact.signature else {
        return Some(format!("artifact {} of {job} is not signed", artifact.name));
    };
    let key = match &server.signing {
        Ok(key) => key.public(),
        Err(e) => return Some(format!("its signature cannot be checked: {e}")),
    };
    let statement = artifact.statement(&source.repository, &source.revision, pipeline, job);
    runix_secrets::verify(&key, &statement, signature)
        .err()
        .map(|e| {
            format!(
                "the signature of artifact {} of {job} does not hold ({e})",
                artifact.name
            )
        })
}

/// A file of an artifact of a job, checked, as a download.
pub(crate) async fn download(
    server: &crate::Server,
    pipeline: u64,
    job: usize,
    name: &str,
    path: &str,
) -> Response {
    let found = {
        let inner = server.inner.lock().await;
        inner
            .pipelines
            .iter()
            .find(|p| p.id == pipeline)
            .and_then(|p| {
                let artifact = p.jobs.get(job)?.artifacts.iter().find(|a| a.name == name)?;
                let file = artifact.files.iter().find(|f| f.path == path)?.clone();
                // Under the policy, only what its signature still covers is served.
                let refusal = if server.rules().require_signed_artifacts {
                    unsigned(server, &p.source, p.id, &p.plan.jobs.get(job)?.id, artifact)
                } else {
                    None
                };
                Some((file, refusal))
            })
    };
    // Only a file recorded for that job and that artifact: nothing else of the store.
    let Some((file, refusal)) = found else {
        return refuse(StatusCode::NOT_FOUND, "no such artifact file").into_response();
    };
    if let Some(refusal) = refusal {
        return refuse(StatusCode::CONFLICT, format!("policy: {refusal}")).into_response();
    }
    let store = server.store.clone();
    let sha256 = file.sha256.clone();
    let checked = tokio::task::spawn_blocking(move || store.checked(&sha256)).await;
    let local = match checked {
        Ok(Ok(local)) => local,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the stored file is damaged and is not served: {e}"),
            )
            .into_response();
        }
        Ok(Err(e)) => return refuse(StatusCode::NOT_FOUND, e.to_string()).into_response(),
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let opened = match tokio::fs::File::open(&local).await {
        Ok(f) => f,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let base: String = file
        .path
        .rsplit('/')
        .next()
        .unwrap_or("file")
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut response = Body::from_stream(tokio_util::io::ReaderStream::new(opened)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(file.size));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{base}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&file.sha256) {
        headers.insert("x-checksum-sha256", v);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// `GET /api/v1/pipelines/{p}/jobs/{j}/artifacts/{name}/{*path}`, with a token.
pub(crate) async fn api_download(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job, name, path)): Path<(u64, usize, String, String)>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    download(&server, pipeline, job, &name, &path).await
}
