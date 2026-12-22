//! The generic packages of the server, under `/registry/generic/`: any file, under a
//! package and a version, put with `curl --upload-file` (or `runix package push`) and
//! fetched with `curl -O` (or `runix package pull`). Every request needs a token
//! (Bearer, or the password of HTTP Basic); putting a file needs `release`.
//!
//! A file is never replaced: its SHA-256 is computed as it arrives, checked against the
//! one the client gives (`X-Checksum-Sha256`), and sent back with it. The files are kept
//! in the folder of the server (`registry/generic`), what is known of them in the
//! database.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use runix_registry::generic::{self, Route, Stored};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::Shared;

/// An error, as JSON: `{"error": …}`.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    let message: String = message.into();
    (status, axum::Json(json!({ "error": message }))).into_response()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where a file is kept, under `data/registry` (and in the bucket).
pub(crate) fn file_path(package: &str, version: &str, file: &str) -> String {
    format!("generic/{package}/{version}/{file}")
}

/// `GET /registry/generic/`: every package.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    any(
        State(server),
        Method::GET,
        headers,
        Path(String::new()),
        Body::empty(),
    )
    .await
}

/// `/registry/generic/{*rest}`.
pub(crate) async fn any(
    State(server): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(rest): Path<String>,
    body: Body,
) -> Response {
    let Some(who) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        let mut response = error(
            StatusCode::UNAUTHORIZED,
            "a token of the server is needed (Authorization: Bearer TOKEN, or as the password)",
        );
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"RUNIX\""),
        );
        return response;
    };
    let Some(route) = generic::route(&rest) else {
        return error(
            StatusCode::NOT_FOUND,
            format!("nothing at {rest}: PACKAGE/VERSION/FILE, or PACKAGE"),
        );
    };
    match (method.as_str(), route) {
        ("GET", Route::Packages) => {
            let inner = server.inner.lock().await;
            axum::Json(generic::packages(inner.generic.iter())).into_response()
        }
        ("GET", Route::Package(name)) => {
            let inner = server.inner.lock().await;
            match generic::packages(inner.generic.iter().filter(|f| f.package == name)).pop() {
                Some(p) => axum::Json(p).into_response(),
                None => error(StatusCode::NOT_FOUND, format!("no package {name} here")),
            }
        }
        (
            "GET" | "HEAD",
            Route::File {
                package,
                version,
                file,
            },
        ) => download(&server, &package, &version, &file, method == Method::HEAD).await,
        (
            "PUT",
            Route::File {
                package,
                version,
                file,
            },
        ) => {
            let object = crate::guard::Object(format!("generic {package}@{version}/{file}"));
            let mut response =
                upload(&server, &who.name, &headers, package, version, file, body).await;
            response.extensions_mut().insert(object);
            response
        }
        ("PUT", _) => error(
            StatusCode::BAD_REQUEST,
            "a file is put at PACKAGE/VERSION/FILE",
        ),
        ("DELETE", _) => error(
            StatusCode::FORBIDDEN,
            "a file of the registry is never removed",
        ),
        (m, _) => error(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("{m} is not done here"),
        ),
    }
}

fn file_headers(f: &Stored) -> [(header::HeaderName, String); 4] {
    [
        (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
        (header::CONTENT_LENGTH, f.size.to_string()),
        (
            header::HeaderName::from_static("x-checksum-sha256"),
            f.sha256.clone(),
        ),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", f.file),
        ),
    ]
}

async fn download(
    server: &Shared,
    package: &str,
    version: &str,
    file: &str,
    head: bool,
) -> Response {
    let found = server
        .inner
        .lock()
        .await
        .generic
        .iter()
        .find(|f| f.package == package && f.version == version && f.file == file)
        .cloned();
    let Some(found) = found else {
        return error(
            StatusCode::NOT_FOUND,
            format!("no file {file} in {package} {version}"),
        );
    };
    if head {
        return (file_headers(&found), Body::empty()).into_response();
    }
    // From the folder, or else fetched from the bucket and checked first.
    let files = server.registry_files.clone();
    let (kept, sha256) = (file_path(package, version, file), found.sha256.clone());
    let local = tokio::task::spawn_blocking(move || files.fetched(&kept, &sha256))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
        .and_then(|r| r);
    let opened = match local {
        Ok(local) => tokio::fs::File::open(local).await,
        Err(e) => Err(e),
    };
    match opened {
        Ok(f) => (
            file_headers(&found),
            Body::from_stream(tokio_util::io::ReaderStream::new(f)),
        )
            .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the file {file} is missing: {e}"),
        ),
    }
}

fn taken(package: &str, version: &str, file: &str) -> Response {
    error(
        StatusCode::CONFLICT,
        format!("{package} {version} already has {file}: a file is never replaced"),
    )
}

/// Writes the body to `part` as it arrives; its SHA-256 and its size, or why not.
async fn receive(
    part: &std::path::Path,
    mut body: Body,
) -> Result<(String, u64), (StatusCode, String)> {
    let failed = |e: std::io::Error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the file cannot be kept: {e}"),
        )
    };
    if let Some(dir) = part.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(failed)?;
    }
    let mut out = tokio::fs::File::create(part).await.map_err(failed)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    while let Some(frame) = body.frame().await {
        let frame =
            frame.map_err(|e| (StatusCode::BAD_REQUEST, format!("the upload was cut: {e}")))?;
        if let Ok(data) = frame.into_data() {
            size += data.len() as u64;
            if size > generic::MAX_FILE {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("a file is at most {} bytes", generic::MAX_FILE),
                ));
            }
            hasher.update(&data);
            out.write_all(&data).await.map_err(failed)?;
        }
    }
    out.flush().await.map_err(failed)?;
    out.sync_all().await.map_err(failed)?;
    let hex = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((hex, size))
}

async fn upload(
    server: &Shared,
    by: &str,
    headers: &HeaderMap,
    package: String,
    version: String,
    file: String,
    body: Body,
) -> Response {
    let exists = |files: &[Stored]| {
        files
            .iter()
            .any(|f| f.package == package && f.version == version && f.file == file)
    };
    if exists(&server.inner.lock().await.generic) {
        return taken(&package, &version, &file);
    }
    let kept = file_path(&package, &version, &file);
    let path = match server.registry_files.path(&kept) {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let mut nonce = [0u8; 8];
    let _ = getrandom::fill(&mut nonce);
    let part = path.with_file_name(format!(
        ".{file}.{}.part",
        nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let (sha256, size) = match receive(&part, body).await {
        Ok(r) => r,
        Err((status, why)) => {
            let _ = tokio::fs::remove_file(&part).await;
            return error(status, why);
        }
    };
    if let Some(claimed) = headers
        .get("x-checksum-sha256")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        && !claimed.eq_ignore_ascii_case(&sha256)
    {
        let _ = tokio::fs::remove_file(&part).await;
        return error(
            StatusCode::BAD_REQUEST,
            format!("the file is {sha256}, not the {claimed} it was sent with"),
        );
    }
    let _alone = server.publishing.lock().await;
    // Another upload of the same file may have finished meanwhile.
    if exists(&server.inner.lock().await.generic) {
        let _ = tokio::fs::remove_file(&part).await;
        return taken(&package, &version, &file);
    }
    let files = server.registry_files.clone();
    let (relative, received) = (kept.clone(), part.clone());
    let digest = sha256.clone();
    let placed = tokio::task::spawn_blocking(move || files.place(&relative, &received, &digest))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
        .and_then(|r| r);
    if let Err(e) = placed {
        let _ = tokio::fs::remove_file(&part).await;
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the file cannot be kept: {e}"),
        );
    }
    let mut inner = server.inner.lock().await;
    let stored = Stored {
        package,
        version,
        file,
        sha256,
        size,
        by: by.to_owned(),
        at: now(),
    };
    if let Some(db) = &server.db
        && let Err(e) = db.save_generic_file(&stored).await
    {
        let _ = server.registry_files.remove(&kept);
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    tracing::info!(
        "registry: generic {} {} {} ({} bytes) put by {by}",
        stored.package,
        stored.version,
        stored.file,
        stored.size
    );
    inner.generic.push(stored.clone());
    (StatusCode::CREATED, axum::Json(stored)).into_response()
}
