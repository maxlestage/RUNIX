//! The registry of the releases, under `/registry/releases/`: the deliverables of every
//! published release (the files of its pipeline's artifacts, and those attached to its
//! draft), at addresses that do not move: `/registry/releases/VERSION/ARTIFACT/PATH`,
//! `/registry/releases/latest/…` for the newest, and beside them `SHA256SUMS` and the
//! provenance (`provenance.intoto.jsonl`, `provenance.sigstore.json`); a draft
//! by its version, to be checked before it is published; an unpublished release, never.
//! A release carries the Git tag its pipeline ran for.
//!
//! `PUT /registry/releases/VERSION/FILE` attaches a file to a draft (the `release`
//! permission): kept with the artifacts, listed in its checksums, signed with it when it
//! is published. A published release is never changed.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use runix_runner::protocol::{ATTACHED, Asset, Attached, Release, ReleaseState};
use serde::Serialize;
use tokio::io::AsyncWriteExt;

use crate::{Refusal, Shared, refuse};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Who asks: a token, or a session of the web interface.
async fn who(server: &Shared, headers: &HeaderMap) -> Result<runix_auth::Identity, Refusal> {
    crate::access::who(server, headers, "/registry/releases/")
        .await
        .ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "a token of the server is needed"))
}

/// A file of a release, as listed.
#[derive(Serialize)]
struct File {
    name: String,
    sha256: String,
    size: u64,
    /// Where to fetch it, from the server.
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    attached: Option<Attached>,
}

/// A published release, as listed.
#[derive(Serialize)]
struct Listed {
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    repository: String,
    commit: String,
    published_at: Option<u64>,
    signature: Option<String>,
    signed_by: Option<String>,
    files: Vec<File>,
}

fn listed(r: &Release) -> Listed {
    Listed {
        version: r.version.clone(),
        tag: r.provenance.tag.clone(),
        repository: r.provenance.repository.clone(),
        commit: r.provenance.commit.clone(),
        published_at: r.published_at,
        signature: r.signature.clone(),
        signed_by: r.signed_by.clone(),
        files: r
            .assets
            .iter()
            .map(|a| File {
                name: a.name(),
                sha256: a.sha256.clone(),
                size: a.size,
                url: format!("/registry/releases/{}/{}", r.version, a.name()),
                attached: a.attached.clone(),
            })
            .collect(),
    }
}

/// The published releases, the newest first.
fn published(releases: &[Release]) -> Vec<&Release> {
    let mut out: Vec<&Release> = releases
        .iter()
        .filter(|r| r.state == ReleaseState::Published)
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.published_at));
    out
}

/// `GET /registry/releases/`: every published release, the newest first.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = who(&server, &headers).await {
        return r.into_response();
    }
    let inner = server.inner.lock().await;
    let out: Vec<Listed> = published(&inner.releases).into_iter().map(listed).collect();
    axum::Json(out).into_response()
}

/// `/registry/releases/{version}/{*file}`.
pub(crate) async fn any(
    State(server): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path((version, file)): Path<(String, String)>,
    body: Body,
) -> Response {
    let who = match who(&server, &headers).await {
        Ok(w) => w,
        Err(r) => return r.into_response(),
    };
    match method {
        Method::GET | Method::HEAD => {
            download(&server, &version, &file, method == Method::HEAD).await
        }
        Method::PUT => {
            let object = crate::guard::Object(format!("release {version} {ATTACHED}/{file}"));
            let mut response =
                match attach(&server, &who.name, &headers, &version, &file, body).await {
                    Ok(r) => r,
                    Err(r) => r.into_response(),
                };
            response.extensions_mut().insert(object);
            response
        }
        m => refuse(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("{m} is not done here: a release is changed by its draft only"),
        )
        .into_response(),
    }
}

async fn download(server: &Shared, version: &str, file: &str, head: bool) -> Response {
    let (release, asset) = {
        let inner = server.inner.lock().await;
        // `latest`: the newest published. A draft is served by its version (to check
        // it before publishing); an unpublished release, never.
        let release = if version == "latest" {
            published(&inner.releases).first().copied()
        } else {
            inner
                .releases
                .iter()
                .find(|r| r.version == version && r.state != ReleaseState::Unpublished)
        };
        let Some(release) = release else {
            return refuse(
                StatusCode::NOT_FOUND,
                format!("no release {version} is served: neither a draft nor published"),
            )
            .into_response();
        };
        let asset = release.assets.iter().find(|a| a.name() == file).cloned();
        (release.clone(), asset)
    };
    if file == "SHA256SUMS" {
        return (
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_owned()),
                (
                    header::HeaderName::from_static("x-runix-release"),
                    release.version.clone(),
                ),
            ],
            release.sha256sums(),
        )
            .into_response();
    }
    if crate::provenance::FILES.contains(&file) {
        return crate::provenance::of_release(&release, file);
    }
    let Some(asset) = asset else {
        return refuse(
            StatusCode::NOT_FOUND,
            format!("release {} has no file {file}", release.version),
        )
        .into_response();
    };
    let store = server.store.clone();
    let sha256 = asset.sha256.clone();
    let local = match tokio::task::spawn_blocking(move || store.checked(&sha256)).await {
        Ok(Ok(local)) => local,
        Ok(Err(e)) => {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the file {file} cannot be served: {e}"),
            )
            .into_response();
        }
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let base = file.rsplit('/').next().unwrap_or(file).replace('"', "");
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
        (header::CONTENT_LENGTH, asset.size.to_string()),
        (
            header::HeaderName::from_static("x-checksum-sha256"),
            asset.sha256.clone(),
        ),
        (
            header::HeaderName::from_static("x-runix-release"),
            release.version.clone(),
        ),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{base}\""),
        ),
    ];
    if head {
        return (headers, Body::empty()).into_response();
    }
    match tokio::fs::File::open(&local).await {
        Ok(f) => (
            headers,
            Body::from_stream(tokio_util::io::ReaderStream::new(f)),
        )
            .into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Is the draft `version` there, and may `file` be attached to it?
fn attachable(releases: &[Release], version: &str, file: &str) -> Result<(), Refusal> {
    let Some(release) = releases.iter().find(|r| r.version == version) else {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            format!("no release {version}"),
        ));
    };
    if release.state != ReleaseState::Draft {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("release {version} is not a draft: a release once published never changes"),
        ));
    }
    let name = format!("{ATTACHED}/{file}");
    if release.assets.iter().any(|a| a.name() == name) {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("release {version} already has {name}: a file is never replaced"),
        ));
    }
    Ok(())
}

async fn attach(
    server: &Shared,
    by: &str,
    headers: &HeaderMap,
    version: &str,
    file: &str,
    mut body: Body,
) -> Result<Response, Refusal> {
    if !runix_registry::generic::valid_file(file) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!("`{file}` is not a name of a file: letters, digits, `.`, `_`, `-`, `+`, `~`"),
        ));
    }
    // Whether it is a program: what a deployment that is given it may run.
    let executable = match headers.get("x-executable").map(|v| v.as_bytes()) {
        None | Some(b"") => None,
        Some(b"true") => Some(true),
        Some(b"false") => Some(false),
        Some(other) => {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                format!(
                    "X-Executable is `true` or `false`, not `{}`",
                    String::from_utf8_lossy(other)
                ),
            ));
        }
    };
    attachable(&server.inner.lock().await.releases, version, file)?;
    // Written beside the store (the same disk), then moved into it.
    let failed = |e: std::io::Error| {
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the file cannot be kept: {e}"),
        )
    };
    let dir = server.config.data.join("artifacts").join("incoming");
    tokio::fs::create_dir_all(&dir).await.map_err(failed)?;
    let mut nonce = [0u8; 8];
    let _ = getrandom::fill(&mut nonce);
    let part = dir.join(format!(
        "attached.{}",
        nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let received = async {
        let mut out = tokio::fs::File::create(&part).await.map_err(failed)?;
        let mut size = 0u64;
        while let Some(frame) = body.frame().await {
            let frame = frame
                .map_err(|e| refuse(StatusCode::BAD_REQUEST, format!("the upload was cut: {e}")))?;
            if let Ok(data) = frame.into_data() {
                size += data.len() as u64;
                if size > server.store.max_size {
                    return Err(refuse(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        format!("a file is at most {} bytes", server.store.max_size),
                    ));
                }
                out.write_all(&data).await.map_err(failed)?;
            }
        }
        out.flush().await.map_err(failed)?;
        out.sync_all().await.map_err(failed)
    };
    if let Err(r) = received.await {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(r);
    }
    let store = server.store.clone();
    let kept = part.clone();
    let (sha256, size) = match tokio::task::spawn_blocking(move || store.adopt(&kept)).await {
        Ok(Ok(k)) => k,
        Ok(Err(e)) => {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
        }
    };
    if let Some(claimed) = headers
        .get("x-checksum-sha256")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        && !claimed.eq_ignore_ascii_case(&sha256)
    {
        // The store keeps no file nothing references: the next collection removes it.
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!("the file is {sha256}, not the {claimed} it was sent with"),
        ));
    }
    let mut inner = server.inner.lock().await;
    // The draft may have changed meanwhile.
    attachable(&inner.releases, version, file)?;
    let Some(release) = inner.releases.iter_mut().find(|r| r.version == version) else {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            format!("no release {version}"),
        ));
    };
    let before = release.clone();
    release.assets.push(Asset {
        job: 0,
        job_id: String::new(),
        artifact: ATTACHED.to_owned(),
        path: file.to_owned(),
        sha256,
        size,
        attached: Some(Attached {
            by: by.to_owned(),
            at: now(),
        }),
        executable,
    });
    let changed = release.clone();
    if let Some(db) = &server.db
        && let Err(e) = db.save_release(&changed).await
    {
        if let Some(r) = inner.releases.iter_mut().find(|r| r.version == version) {
            *r = before;
        }
        return Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("database: {e}"),
        ));
    }
    tracing::info!("release {version}: {ATTACHED}/{file} ({size} bytes) attached by {by}");
    Ok((StatusCode::CREATED, axum::Json(changed)).into_response())
}
