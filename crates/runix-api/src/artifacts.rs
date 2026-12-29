//! The artifacts on the server: the agents send the files of the artifacts of a job
//! that passed (only the ones the server does not have yet), the server keeps them by
//! their SHA-256 and serves them, checked, to the people and tools allowed to read the
//! pipeline.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use runix_artifacts::{PutError, StoredArtifact};
use runix_executor::Stream;
use runix_runner::protocol::{Line, StoredFile};

use crate::keys::Judged;
use crate::{Shared, refuse};
use runix_artifacts::transfer;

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
    Query(begun): Query<Begun>,
    body: Body,
) -> Response {
    let response = receive(&server, &headers, &sha256, begun.from, body).await;
    count(&server, &response, 1);
    response
}

/// Where a file goes on from.
#[derive(serde::Deserialize)]
pub(crate) struct Begun {
    /// Its bytes that came before the request that sent them was cut.
    #[serde(default)]
    from: u64,
}

/// `GET /api/v1/agents/blobs/{sha256}`: how many of its bytes came before the agent that
/// asks was cut as it sent them.
pub(crate) async fn begun(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(sha256): Path<String>,
) -> Response {
    let agent = match server.inner.lock().await.agent_id(&headers) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    Json(server.store.begun(&sha256, &agent)).into_response()
}

/// Counts the files a request sent, by what became of them.
fn count(server: &crate::Server, response: &Response, files: u64) {
    let result = match response.status() {
        StatusCode::CREATED => "stored",
        StatusCode::INSUFFICIENT_STORAGE => "disk_full",
        StatusCode::UNPROCESSABLE_ENTITY => "mismatch",
        StatusCode::PAYLOAD_TOO_LARGE => "too_large",
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "refused",
        _ => "error",
    };
    if let Ok(mut m) = server.metrics.lock() {
        *m.uploads.entry(result).or_default() += files;
    }
}

/// `POST /api/v1/agents/blobs/together`: small files in one request, each kept only if
/// its content has the SHA-256 it is given.
pub(crate) async fn together(
    State(server): State<Shared>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (response, files) = receive_together(&server, &headers, body).await;
    count(&server, &response, files.max(1));
    response
}

async fn receive_together(
    server: &crate::Server,
    headers: &HeaderMap,
    body: Body,
) -> (Response, u64) {
    let gzip = match may_send(server, headers).await {
        Ok((gzip, _)) => gzip,
        Err(refusal) => return (*refusal, 0),
    };
    // Held in memory whole: they are small, and few enough.
    let most = usize::try_from(transfer::LOT_MOST).unwrap_or(usize::MAX);
    let Ok(body) = axum::body::to_bytes(body, most).await else {
        let why = "not a whole lot of files, or too large a one";
        return (
            refuse(StatusCode::PAYLOAD_TOO_LARGE, why).into_response(),
            0,
        );
    };
    let store = server.store.clone();
    // Each written to the disk for good, then sent to the bucket: not on this thread.
    let kept = tokio::task::spawn_blocking(move || {
        let inflated;
        let bytes = if gzip {
            inflated = match transfer::inflated(&body, transfer::LOT_MOST) {
                Ok(bytes) => bytes,
                Err(e) => return (put_error(e), 0),
            };
            &inflated[..]
        } else {
            &body[..]
        };
        let files = match transfer::unbundle(bytes) {
            Ok(files) => files,
            Err(why) => return (refuse(StatusCode::BAD_REQUEST, why).into_response(), 0),
        };
        let response = match store.put_all(&files) {
            Ok(_) => StatusCode::CREATED.into_response(),
            Err(e) => put_error(e),
        };
        (response, files.len() as u64)
    });
    kept.await.unwrap_or_else(|e| {
        let refusal = refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        (refusal.into_response(), 0)
    })
}

/// Whether an agent may send files now, and sends them as gzip, and which it is; the
/// refusal otherwise.
async fn may_send(
    server: &crate::Server,
    headers: &HeaderMap,
) -> Result<(bool, String), Box<Response>> {
    // The lock is not held while they arrive.
    let mut inner = server.inner.lock().await;
    let agent = match inner.agent_id(headers) {
        Ok(id) => id,
        Err(refusal) => return Err(Box::new(refusal.into_response())),
    };
    if server.config.lab && inner.disk_full() {
        let why = "disk full (RUNIX LAB: fault injected)";
        return Err(Box::new(
            refuse(StatusCode::INSUFFICIENT_STORAGE, why).into_response(),
        ));
    }
    // Sent as it is, or compressed (inflated as it arrives, checked on what it is).
    sent_gzip(headers)
        .map(|gzip| (gzip, agent))
        .map_err(|why| Box::new(refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, why).into_response()))
}

async fn receive(
    server: &crate::Server,
    headers: &HeaderMap,
    sha256: &str,
    from: u64,
    body: Body,
) -> Response {
    let (gzip, agent) = match may_send(server, headers).await {
        Ok(may) => may,
        Err(refusal) => return *refusal,
    };
    if !runix_artifacts::valid(sha256) {
        return refuse(StatusCode::BAD_REQUEST, "not a SHA-256").into_response();
    }
    let (store, id) = (server.store.clone(), sha256.to_owned());
    // What came before is read again, for its SHA-256: not on this thread.
    let begun = tokio::task::spawn_blocking(move || store.go_on(&id, &agent, from)).await;
    let incoming = match begun {
        Ok(Ok(i)) => i,
        Ok(Err(PutError::Io(e))) if e.kind() == std::io::ErrorKind::NotFound && from > 0 => {
            crate::arriving::rest(body).await;
            let why = format!("its first {from} bytes are not here: from the start");
            return refuse(StatusCode::CONFLICT, why).into_response();
        }
        Ok(Err(e)) => return refused(e, body).await,
        Err(e) => {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    };
    enum Into {
        Plain(Box<runix_artifacts::Incoming>),
        Gzip(Box<runix_artifacts::transfer::Inflating>),
    }
    let mut into = if gzip {
        Into::Gzip(Box::new(incoming.gzip()))
    } else {
        Into::Plain(Box::new(incoming))
    };
    let mut body = body;
    while let Some(frame) = body.frame().await {
        let frame = match frame {
            Ok(f) => f,
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        };
        if let Ok(data) = frame.into_data() {
            let written = match &mut into {
                Into::Plain(i) => i.write(&data),
                Into::Gzip(i) => i.write(&data),
            };
            if let Err(e) = written {
                // What came of it goes first: it may be what fills the disk.
                drop(into);
                return refused(e, body).await;
            }
        }
    }
    // Written to the disk for good, then sent whole to the bucket: not on this thread,
    // the server would answer nobody else meanwhile.
    let finished = tokio::task::spawn_blocking(move || match into {
        Into::Plain(i) => (*i).finish(),
        Into::Gzip(i) => (*i).finish().map(|(size, _)| size),
    })
    .await;
    match finished {
        Ok(Ok(_)) => StatusCode::CREATED.into_response(),
        Ok(Err(e)) => put_error(e),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The refusal of a file that still comes ([`crate::arriving::rest`]).
async fn refused(e: PutError, body: Body) -> Response {
    crate::arriving::rest(body).await;
    put_error(e)
}

/// Whether a body comes as gzip (`Content-Encoding`), or as it is; another encoding is
/// refused.
fn sent_gzip(headers: &HeaderMap) -> Result<bool, String> {
    match headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "identity") => Ok(false),
        Some(runix_artifacts::transfer::GZIP) => Ok(true),
        Some(other) => Err(format!("content encoding {other}: gzip, or none")),
    }
}

fn put_error(e: PutError) -> Response {
    let code = match &e {
        PutError::Mismatch { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        PutError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
        // A body that is not the gzip it says.
        PutError::Io(io) if io.kind() == std::io::ErrorKind::InvalidData => StatusCode::BAD_REQUEST,
        PutError::Io(io) => {
            let (code, why) = crate::arriving::unkept(io);
            return refuse(code, why).into_response();
        }
    };
    refuse(code, e.to_string()).into_response()
}

/// What the server sees of the files of the artifacts of a job: read before its result is
/// received, apart from the lock.
#[derive(Default)]
pub(crate) struct Looked {
    /// The hashes the policy asks for besides, by SHA-256.
    hashes: HashMap<String, BTreeMap<String, String>>,
    /// The size of those it holds, by SHA-256.
    sizes: HashMap<String, u64>,
    /// The credentials found in each, by its SHA-256 and its path.
    leaks: HashMap<(String, String), Vec<String>>,
}

/// Looks at the files of `artifacts`, as the server holds them: their sizes, the other
/// hashes the policy asks for, the credentials in them. Reading many of them, or large
/// ones, takes seconds, during which the server answers everyone else.
pub(crate) async fn look(
    server: &crate::Server,
    artifacts: &[StoredArtifact],
    masks: &[String],
) -> Result<Looked, tokio::task::JoinError> {
    /// Read at the same time: the server has other things to do.
    const TOGETHER: usize = 4;
    let files: Vec<(String, String)> = artifacts
        .iter()
        .flat_map(|a| a.files.iter().map(|f| (f.sha256.clone(), f.path.clone())))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if files.is_empty() {
        return Ok(Looked::default());
    }
    // A short one could be there for any other reason.
    let masks = masks.iter().filter(|v| v.len() >= 8).cloned().collect();
    let masks = runix_secrets::Masks::new(masks);
    let wanted = server.config.policy.artifact_hashes.clone();
    let store = server.store.clone();
    tokio::task::spawn_blocking(move || {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let some = || {
            let mut looked = Looked::default();
            while let Some((sha256, path)) =
                files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            {
                if !wanted.is_empty()
                    && !looked.hashes.contains_key(sha256)
                    && let Some(hashes) = hashes(&store, sha256, &wanted)
                {
                    looked.hashes.insert(sha256.clone(), hashes);
                }
                let found = leaks(&store, sha256, path, &masks);
                if !found.is_empty() {
                    looked.leaks.insert((sha256.clone(), path.clone()), found);
                }
                if let Some(size) = store.size(sha256) {
                    looked.sizes.insert(sha256.clone(), size);
                }
            }
            looked
        };
        std::thread::scope(|scope| {
            let looks: Vec<_> = (0..files.len().min(TOGETHER))
                .map(|_| scope.spawn(some))
                .collect();
            let mut all = Looked::default();
            for look in looks {
                let looked = look.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
                all.hashes.extend(looked.hashes);
                all.sizes.extend(looked.sizes);
                all.leaks.extend(looked.leaks);
            }
            all
        })
    })
    .await
}

/// The other hashes of a file, from the bytes the server holds.
fn hashes(
    store: &runix_artifacts::Store,
    sha256: &str,
    wanted: &[runix_artifacts::Hash],
) -> Option<BTreeMap<String, String>> {
    let mut file = std::fs::File::open(store.checked(sha256).ok()?).ok()?;
    let (read, _, hashes) = runix_artifacts::digests(&mut file, wanted).ok()?;
    (read == sha256).then_some(hashes)
}

/// The artifacts an agent reports, kept only when every file is in the store with the
/// size announced; the others are dropped, and the log says so.
pub(crate) fn accept(
    server: &crate::Server,
    artifacts: Vec<StoredArtifact>,
    looked: &Looked,
    log: &mut crate::joblog::Log,
) -> Vec<StoredArtifact> {
    let wanted = &server.config.policy.artifact_hashes;
    artifacts
        .into_iter()
        .filter(|artifact| {
            let missing: Vec<&StoredFile> = artifact
                .files
                .iter()
                .filter(|f| looked.sizes.get(&f.sha256) != Some(&f.size))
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
            // Its other hashes are those the server computed, never what the agent says.
            let hashed = artifact.files.iter().map(|file| StoredFile {
                hashes: looked.hashes.get(&file.sha256).cloned().unwrap_or_default(),
                ..file.clone()
            });
            artifact.files = hashed.collect();
            if !wanted.is_empty() {
                let labels: Vec<&str> = wanted.iter().map(|h| h.label()).collect();
                let without = artifact
                    .files
                    .iter()
                    .filter(|f| f.hashes.len() < wanted.len())
                    .count();
                log.push(Line::now(
                    Stream::Runix,
                    if without == 0 {
                        format!(
                            "artifact {}: its files hashed with {} too, as the policy asks",
                            artifact.name,
                            labels.join(", ")
                        )
                    } else {
                        format!(
                            "artifact {}: {without} of its files could not be hashed with {}",
                            artifact.name,
                            labels.join(", ")
                        )
                    },
                ));
            }
            artifact.leaks = artifact
                .files
                .iter()
                .filter_map(|f| looked.leaks.get(&(f.sha256.clone(), f.path.clone())))
                .flatten()
                .cloned()
                .collect();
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

/// The credentials in a file of an artifact, `path`, when it is a text of 5 MB at most:
/// those of known services, and where the first secret its job was given is.
fn leaks(
    store: &runix_artifacts::Store,
    sha256: &str,
    path: &str,
    masks: &runix_secrets::Masks,
) -> Vec<String> {
    if store.size(sha256).is_none_or(|size| size > 5 << 20) {
        return Vec::new();
    }
    let Some(bytes) = store
        .checked(sha256)
        .ok()
        .and_then(|p| std::fs::read(p).ok())
    else {
        return Vec::new();
    };
    if bytes.contains(&0) {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let given = (masks.finds(&text))
        .then(|| text.lines().position(|line| masks.finds(line)))
        .flatten()
        .map(|n| format!("{path}:{} a secret given to the job", n + 1));
    runix_security::leaks::in_text(path, &text)
        .into_iter()
        .map(|leak| format!("{}:{} {} {}", leak.file, leak.line, leak.rule, leak.excerpt))
        .chain(given)
        .collect()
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
    let statement = artifact.statement(&source.repository, &source.revision, pipeline, job);
    match server.trust.judge(&statement, signature, None) {
        Judged::Holds => None,
        Judged::Unchecked(e) => Some(format!("its signature cannot be checked: {e}")),
        Judged::Broken(e) | Judged::Unknown(e) => Some(format!(
            "the signature of artifact {} of {job} does not hold ({e})",
            artifact.name
        )),
    }
}

/// Whether the client takes gzip (`Accept-Encoding`, its weight not zero).
pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            parts
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(runix_artifacts::transfer::GZIP))
                && parts.all(|p| {
                    p.strip_prefix("q=")
                        .is_none_or(|q| q.parse::<f32>().is_ok_and(|q| q > 0.0))
                })
        })
}

/// A file of an artifact of a job, checked, as a download.
pub(crate) async fn download(
    server: &crate::Server,
    request: &HeaderMap,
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
    serve(server, request, &file).await
}

/// A file of an artifact, checked, as a download.
pub(crate) async fn serve(
    server: &crate::Server,
    request: &HeaderMap,
    file: &StoredFile,
) -> Response {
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
    // Compressed on its way when the client takes it and it shrinks.
    let gzip = accepts_gzip(request) && {
        let sample = local.clone();
        tokio::task::spawn_blocking(move || runix_artifacts::transfer::compressible(&sample))
            .await
            .is_ok_and(|c| c.unwrap_or(false))
    };
    let body = if gzip {
        streamed(move |mut out| {
            let mut packed = runix_artifacts::transfer::gzip(&local)?;
            std::io::copy(&mut packed, &mut out)?;
            std::io::Write::flush(&mut out)
        })
    } else {
        match tokio::fs::File::open(&local).await {
            Ok(f) => Body::from_stream(tokio_util::io::ReaderStream::new(f)),
            Err(e) => {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
            }
        }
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
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if gzip {
        headers.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static(runix_artifacts::transfer::GZIP),
        );
    } else {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(file.size));
    }
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{base}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&file.sha256) {
        headers.insert("x-checksum-sha256", v);
    }
    for hash in runix_artifacts::Hash::ALL {
        if let Some(v) = file
            .hashes
            .get(hash.name())
            .and_then(|v| HeaderValue::from_str(v).ok())
        {
            headers.insert(hash.header(), v);
        }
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
    crate::JobAt(pipeline, job): crate::JobAt,
    Path((_, _, name, path)): Path<(String, String, String, String)>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    download(&server, &headers, pipeline, job, &name, &path).await
}

/// What `GET /api/v1/pipelines/{pipeline}/archive` puts in its archive.
#[derive(serde::Deserialize)]
pub(crate) struct Bundle {
    /// `zip` (by default), `tar` or `tar.gz`.
    format: Option<String>,
    /// Only the artifacts of this job (its id).
    job: Option<String>,
    /// Only the artifacts of this name.
    name: Option<String>,
}

/// A body written by `write` on a thread, sent a chunk at a time; cut short, the
/// download fails rather than ending as if whole.
fn streamed(write: impl FnOnce(Channel) -> std::io::Result<()> + Send + 'static) -> Body {
    let (sender, receiver) = tokio::sync::mpsc::channel(8);
    let out = Channel {
        sender: sender.clone(),
        buffer: Vec::with_capacity(1 << 16),
    };
    tokio::task::spawn_blocking(move || {
        if let Err(e) = write(out) {
            let _ = sender.blocking_send(Err(e));
        }
    });
    Body::from_stream(futures_util::stream::unfold(
        receiver,
        |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) },
    ))
}

/// Bytes written on a thread, sent to the response a chunk at a time.
struct Channel {
    sender: tokio::sync::mpsc::Sender<std::io::Result<axum::body::Bytes>>,
    buffer: Vec<u8>,
}

impl Channel {
    fn send(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let chunk = axum::body::Bytes::from(std::mem::take(&mut self.buffer));
        self.sender
            .blocking_send(Ok(chunk))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the client left"))
    }
}

impl std::io::Write for Channel {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= 1 << 16 {
            self.send()?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.send()
    }
}

/// `GET /api/v1/pipelines/{pipeline}/archive?format=zip|tar|tar.gz&job=JOB&name=NAME`: the
/// artifacts of a pipeline (of a job, of a name) as one archive, each file at
/// `JOB/ARTIFACT/PATH` and a `SHA256SUMS` beside them. Every file is checked against
/// its SHA-256 before the archive starts: a damaged one, and there is no archive.
pub(crate) async fn archive(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(pipeline): Path<u64>,
    axum::extract::Query(bundle): axum::extract::Query<Bundle>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let wanted = bundle.format.as_deref().unwrap_or("zip");
    let Some(format) = runix_artifacts::bundle::Format::named(wanted) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!("format {wanted}: zip, tar or tar.gz"),
        )
        .into_response();
    };
    let listed = {
        let inner = server.inner.lock().await;
        let Some(p) = inner.pipelines.iter().find(|p| p.id == pipeline) else {
            return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
        };
        let mut listed = Vec::new();
        for (index, job) in p.jobs.iter().enumerate() {
            let Some(planned) = p.plan.jobs.get(index) else {
                continue;
            };
            if bundle.job.as_ref().is_some_and(|j| *j != planned.id) {
                continue;
            }
            for artifact in &job.artifacts {
                if bundle.name.as_ref().is_some_and(|n| *n != artifact.name) {
                    continue;
                }
                // Under the policy, only what its signature still covers.
                if server.rules().require_signed_artifacts
                    && let Some(refusal) = unsigned(&server, &p.source, p.id, &planned.id, artifact)
                {
                    return refuse(StatusCode::CONFLICT, format!("policy: {refusal}"))
                        .into_response();
                }
                for file in &artifact.files {
                    listed.push((
                        format!(
                            "{}/{}/{}",
                            runix_executor::slug(&planned.id),
                            artifact.name,
                            file.path
                        ),
                        file.sha256.clone(),
                        file.size,
                        file.hashes.clone(),
                        file.executable == Some(true),
                    ));
                }
            }
        }
        listed
    };
    if listed.is_empty() {
        return refuse(
            StatusCode::NOT_FOUND,
            "no artifact of this pipeline is kept (or none of that job or name)",
        )
        .into_response();
    }
    // Each file checked first: the archive never holds a damaged one.
    let store = server.store.clone();
    let checked = tokio::task::spawn_blocking(move || {
        listed
            .into_iter()
            .map(
                |(name, sha256, size, hashes, executable)| match store.checked(&sha256) {
                    Ok(local) => Ok(runix_artifacts::bundle::Member {
                        name,
                        local,
                        sha256,
                        size,
                        hashes,
                        executable,
                    }),
                    Err(e) => Err(format!("{name}: {e}")),
                },
            )
            .collect::<Result<Vec<runix_artifacts::bundle::Member>, String>>()
    })
    .await;
    let members = match checked {
        Ok(Ok(members)) => members,
        Ok(Err(e)) => {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the archive is not made: {e}"),
            )
            .into_response();
        }
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let body = streamed(move |out| format.write(&members, out));
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.content_type()),
    );
    if let Ok(v) = HeaderValue::from_str(&format!(
        "attachment; filename=\"pipeline-{pipeline}-artifacts.{}\"",
        format.name()
    )) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[cfg(test)]
mod encodings {
    use super::*;

    fn with(name: header::HeaderName, value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(name, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn gzip_is_sent_only_to_whoever_takes_it() {
        for (accept, gzip) in [
            ("gzip", true),
            ("deflate, GZIP;q=0.5", true),
            ("br, gzip;q=1.0", true),
            ("gzip;q=0", false),
            ("gzip;q=0.0", false),
            ("identity", false),
            ("x-gzip-not", false),
        ] {
            assert_eq!(
                accepts_gzip(&with(header::ACCEPT_ENCODING, accept)),
                gzip,
                "{accept}"
            );
        }
        assert!(!accepts_gzip(&HeaderMap::new()));
    }

    #[test]
    fn a_body_comes_as_gzip_or_as_it_is() {
        assert_eq!(sent_gzip(&HeaderMap::new()), Ok(false));
        assert_eq!(
            sent_gzip(&with(header::CONTENT_ENCODING, "identity")),
            Ok(false)
        );
        assert_eq!(
            sent_gzip(&with(header::CONTENT_ENCODING, " Gzip ")),
            Ok(true)
        );
        assert_eq!(
            sent_gzip(&with(header::CONTENT_ENCODING, "br")),
            Err("content encoding br: gzip, or none".into())
        );
        // A body that is not the gzip it says: the client is wrong, not the server.
        let e = PutError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a whole gzip",
        ));
        assert_eq!(put_error(e).status(), StatusCode::BAD_REQUEST);
    }
}
