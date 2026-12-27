//! The Python package index of the server, under `/registry/pypi/`:
//!
//! - `twine upload --repository-url SERVER/registry/pypi/legacy/` publishes wheels and
//!   source distributions (the `release` permission);
//! - `pip install --index-url SERVER/registry/pypi/simple/` reads the simple repository
//!   API (PEP 503) and downloads from `/registry/pypi/files/`.
//!
//! Every request needs a token, as the password of HTTP Basic (`__token__` as the user,
//! as on PyPI). A file is never replaced; the files are kept in the folder of the server
//! (`registry/pypi`), what is known of them in the database.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_registry::pypi::{self, Stored};

use crate::Shared;

/// An error: its message both in the body and as the reason of the status line, which
/// is what twine and pip show.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    let message: String = message.into();
    let reason: String = message
        .chars()
        .map(|c| if c.is_ascii_graphic() { c } else { ' ' })
        .take(400)
        .collect();
    let mut response = (status, format!("{message}\n")).into_response();
    if let Ok(reason) = hyper::ext::ReasonPhrase::try_from(reason) {
        response.extensions_mut().insert(reason);
    }
    response
}

fn unauthorized() -> Response {
    let mut response = error(
        StatusCode::UNAUTHORIZED,
        "a token of the server is needed, as the password (user __token__)",
    );
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"RUNIX\""),
    );
    response
}

fn signed_in(server: &Shared, headers: &HeaderMap) -> bool {
    crate::bearer(headers).is_some_and(|t| server.identity(&t).is_some())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where a file is kept, under `data/registry` (and in the bucket).
pub(crate) fn file_path(filename: &str) -> String {
    format!("pypi/{filename}")
}

fn html(page: String) -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], page).into_response()
}

/// `GET /registry/pypi/simple/`: every project.
pub(crate) async fn index(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let inner = server.inner.lock().await;
    let projects: std::collections::BTreeSet<&str> =
        inner.pypi.iter().map(|f| f.project.as_str()).collect();
    html(pypi::index_page(projects.into_iter()))
}

/// `GET /registry/pypi/simple/{project}/`: the files of a project.
pub(crate) async fn project(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(project): Path<String>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let normalized = pypi::normalize(&project);
    if normalized != project {
        return (
            StatusCode::MOVED_PERMANENTLY,
            [(
                header::LOCATION,
                format!("/registry/pypi/simple/{normalized}/"),
            )],
        )
            .into_response();
    }
    let inner = server.inner.lock().await;
    let mut files: Vec<&Stored> = inner.pypi.iter().filter(|f| f.project == project).collect();
    if files.is_empty() {
        return error(StatusCode::NOT_FOUND, format!("no project {project} here"));
    }
    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    html(pypi::project_page(&project, files.into_iter()))
}

/// `GET /registry/pypi/files/{filename}`.
pub(crate) async fn file(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(filename): Path<String>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let known = server
        .inner
        .lock()
        .await
        .pypi
        .iter()
        .find(|f| f.filename == filename)
        .map(|f| f.sha256.clone());
    let Some(sha256) = known else {
        return error(StatusCode::NOT_FOUND, format!("no file {filename} here"));
    };
    match crate::read_registry_file(&server, file_path(&filename), sha256).await {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            Body::from(bytes),
        )
            .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the file {filename} is missing: {e}"),
        ),
    }
}

/// `POST /registry/pypi/legacy/`: a file, as `twine upload` sends it.
pub(crate) async fn upload(
    State(server): State<Shared>,
    headers: HeaderMap,
    form: Result<Multipart, MultipartRejection>,
) -> Response {
    let Some(who) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return unauthorized();
    };
    let mut form = match form {
        Ok(f) => f,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("an upload is a multipart form: {e}"),
            );
        }
    };
    let mut fields = BTreeMap::new();
    let mut content = None;
    loop {
        let field = match form.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return error(
                    e.status(),
                    format!("the form cannot be read: {}", e.body_text()),
                );
            }
        };
        let name = field.name().unwrap_or("").to_owned();
        if name == "content" {
            let filename = field.file_name().unwrap_or("").to_owned();
            match field.bytes().await {
                Ok(bytes) => content = Some((filename, bytes)),
                Err(e) => {
                    return error(
                        e.status(),
                        format!("the file cannot be read: {}", e.body_text()),
                    );
                }
            }
        } else {
            match field.text().await {
                Ok(value) => {
                    fields.insert(name, value);
                }
                Err(e) => {
                    return error(
                        e.status(),
                        format!("the form cannot be read: {}", e.body_text()),
                    );
                }
            }
        }
    }
    let Some((filename, bytes)) = content else {
        return error(StatusCode::BAD_REQUEST, "the form has no file (content)");
    };
    // Its archive is gone through, whatever it unpacks to: aside.
    let (sent, by) = (bytes.clone(), who.name.clone());
    let checked = move || pypi::accept(&fields, &filename, &sent, &by, now());
    let stored = match crate::aside(checked).await {
        Ok(s) => s,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let object = crate::guard::Object(format!("pypi {}", stored.filename));
    let mut response = publish(&server, stored, &bytes).await;
    response.extensions_mut().insert(object);
    response
}

async fn publish(server: &Shared, stored: Stored, bytes: &[u8]) -> Response {
    let _alone = server.publishing.lock().await;
    let known = |inner: &crate::Inner| inner.pypi.iter().any(|f| f.filename == stored.filename);
    // As on PyPI: twine's --skip-existing knows these words.
    if known(&*server.inner.lock().await) {
        return error(
            StatusCode::BAD_REQUEST,
            format!("File already exists: {} is never replaced", stored.filename),
        );
    }
    let kept = file_path(&stored.filename);
    if let Err(e) = crate::keep_registry_file(server, &kept, bytes.to_vec()).await {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the file cannot be kept: {e}"),
        );
    }
    let mut inner = server.inner.lock().await;
    if let Some(db) = &server.db
        && let Err(e) = db.save_pypi_file(&stored).await
    {
        let _ = server.registry_files.remove(&kept);
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    tracing::info!(
        "registry: pypi {} {} ({}) uploaded by {}",
        stored.name,
        stored.version,
        stored.filename,
        stored.by
    );
    inner.pypi.push(stored);
    (StatusCode::OK, "OK\n").into_response()
}
