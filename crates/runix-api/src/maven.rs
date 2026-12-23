//! The Maven repository of the server, under `/registry/maven/`: `mvn deploy` puts the
//! files of an artifact, their checksums and its `maven-metadata.xml`; `mvn` resolves
//! dependencies from it. The token is the password of HTTP Basic (the `<server>` of
//! `settings.xml`); deploying needs the `release` permission.
//!
//! A file of an artifact is never replaced (the same bytes again are taken, as a deploy
//! retried); a checksum put is checked against its file, and every checksum is served
//! from the file itself; the metadata is replaced at every deploy. The files are kept in
//! the folder of the server (`registry/maven`), what is known of them in the database.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use runix_registry::maven::{self, Hasher, Kind, Stored};
use tokio::io::AsyncWriteExt;

use crate::Shared;

/// An error, as text: Maven shows the status, and the body with `-e`.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, format!("{}\n", message.into())).into_response()
}

fn unauthorized() -> Response {
    let mut response = error(
        StatusCode::UNAUTHORIZED,
        "a token of the server is needed, as the password of the <server> in settings.xml",
    );
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"RUNIX\""),
    );
    response
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where a file is kept, under `data/registry` (and in the bucket).
pub(crate) fn file_path(path: &str) -> String {
    format!("maven/{path}")
}

/// `/registry/maven/{*path}`.
pub(crate) async fn any(
    State(server): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(path): Path<String>,
    body: Body,
) -> Response {
    let Some(who) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return unauthorized();
    };
    let kind = match maven::kind(&path) {
        Ok(k) => k,
        Err(e) if method == Method::PUT => return error(StatusCode::BAD_REQUEST, e),
        Err(e) => return error(StatusCode::NOT_FOUND, e),
    };
    match method {
        Method::GET | Method::HEAD => fetch(&server, &path, &kind, method == Method::HEAD).await,
        Method::PUT => match kind {
            Kind::Checksum { of, algorithm } => {
                let text = match http_body_util::Limited::new(body, 4096).collect().await {
                    Ok(b) => String::from_utf8_lossy(&b.to_bytes()).into_owned(),
                    Err(e) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            format!("a checksum is a line of text: {e}"),
                        );
                    }
                };
                let inner = server.inner.lock().await;
                let Some(file) = inner.maven.get(&of) else {
                    return error(
                        StatusCode::CONFLICT,
                        format!("{of} is not here: its checksum comes after it"),
                    );
                };
                let given = maven::checksum_in(&text);
                let known = file.checksums.get(algorithm);
                if given != known {
                    return error(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "the {} of {of} is {known}, not {given}",
                            algorithm.extension()
                        ),
                    );
                }
                // Served from the file itself: nothing more to keep.
                (StatusCode::CREATED, "").into_response()
            }
            Kind::Metadata | Kind::File { .. } => put(&server, &who.name, &path, &kind, body).await,
        },
        Method::DELETE => error(
            StatusCode::FORBIDDEN,
            format!("{path} is not removed: a file of a release never is"),
        ),
        m => error(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("{m} is not done here"),
        ),
    }
}

async fn fetch(server: &Shared, path: &str, kind: &Kind, head: bool) -> Response {
    let found = |inner: &crate::Inner, p: &str| inner.maven.get(p).cloned();
    // Its metadata may be replaced: not while it is read.
    let _unchanged = match kind {
        Kind::Metadata if !head => Some(server.publishing.lock().await),
        _ => None,
    };
    let inner = server.inner.lock().await;
    if let Kind::Checksum { of, algorithm } = kind {
        return match found(&inner, of) {
            Some(f) => (
                [(header::CONTENT_TYPE, "text/plain")],
                f.checksums.get(*algorithm).to_owned(),
            )
                .into_response(),
            None => error(StatusCode::NOT_FOUND, format!("{of} is not here")),
        };
    }
    let Some(file) = found(&inner, path) else {
        return error(StatusCode::NOT_FOUND, format!("{path} is not here"));
    };
    drop(inner);
    let content_type = if path.ends_with(".pom") || path.ends_with(".xml") {
        "text/xml"
    } else {
        "application/octet-stream"
    };
    let headers = [
        (header::CONTENT_TYPE, content_type.to_owned()),
        (header::CONTENT_LENGTH, file.size.to_string()),
        (
            header::HeaderName::from_static("x-checksum-sha1"),
            file.checksums.sha1.clone(),
        ),
        (
            header::HeaderName::from_static("x-checksum-sha256"),
            file.checksums.sha256.clone(),
        ),
    ];
    if head {
        return (headers, Body::empty()).into_response();
    }
    // From the folder, or else fetched from the bucket and checked first.
    let files = server.registry_files.clone();
    let (kept, sha256) = (file_path(path), file.checksums.sha256.clone());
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
            headers,
            Body::from_stream(tokio_util::io::ReaderStream::new(f)),
        )
            .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{path} is missing: {e}"),
        ),
    }
}

/// Writes the body to `part` as it arrives; its checksums and size, or why not.
async fn receive(
    part: &std::path::Path,
    mut body: Body,
) -> Result<(maven::Checksums, u64), (StatusCode, String)> {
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
    let mut hasher = Hasher::default();
    let mut size = 0u64;
    while let Some(frame) = body.frame().await {
        let frame =
            frame.map_err(|e| (StatusCode::BAD_REQUEST, format!("the upload was cut: {e}")))?;
        if let Ok(data) = frame.into_data() {
            size += data.len() as u64;
            if size > maven::MAX_FILE {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("a file is at most {} bytes", maven::MAX_FILE),
                ));
            }
            hasher.update(&data);
            out.write_all(&data).await.map_err(failed)?;
        }
    }
    out.flush().await.map_err(failed)?;
    out.sync_all().await.map_err(failed)?;
    Ok((hasher.finish(), size))
}

async fn put(server: &Shared, by: &str, path: &str, kind: &Kind, body: Body) -> Response {
    let kept = file_path(path);
    let target = match server.registry_files.path(&kept) {
        Ok(t) => t,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let mut nonce = [0u8; 8];
    let _ = getrandom::fill(&mut nonce);
    let part = target.with_file_name(format!(
        ".{}.{}.part",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let (checksums, size) = match receive(&part, body).await {
        Ok(r) => r,
        Err((status, why)) => {
            let _ = tokio::fs::remove_file(&part).await;
            return error(status, why);
        }
    };
    let _alone = server.publishing.lock().await;
    let known = server.inner.lock().await.maven.get(path).cloned();
    if let (Kind::File { .. }, Some(known)) = (kind, known) {
        let _ = tokio::fs::remove_file(&part).await;
        // A deploy retried sends the same bytes: taken, nothing changes.
        return if known.checksums.sha256 == checksums.sha256 {
            (StatusCode::OK, "").into_response()
        } else {
            error(
                StatusCode::CONFLICT,
                format!("{path} is already deployed: a file of a release is never replaced"),
            )
        };
    }
    let files = server.registry_files.clone();
    let (relative, received) = (kept.clone(), part.clone());
    let sha256 = checksums.sha256.clone();
    let placed = tokio::task::spawn_blocking(move || files.place(&relative, &received, &sha256))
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
        path: path.to_owned(),
        size,
        checksums,
        by: by.to_owned(),
        at: now(),
    };
    if let Some(db) = &server.db
        && let Err(e) = db.save_maven_file(&stored).await
    {
        if matches!(kind, Kind::File { .. }) {
            let _ = server.registry_files.remove(&kept);
        }
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Kind::File {
        group,
        artifact,
        version,
    } = kind
    {
        tracing::info!("registry: maven {group}:{artifact}:{version} {path} deployed by {by}");
    }
    inner.maven.insert(path.to_owned(), stored);
    (StatusCode::CREATED, "").into_response()
}

/// The files of the repository, by path.
pub(crate) type Files = BTreeMap<String, Stored>;
