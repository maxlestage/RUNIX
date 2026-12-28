//! The Cargo registry of the server, under `/registry/cargo`: the sparse index Cargo
//! reads (`sparse+https://SERVER/registry/cargo/index/`), and the web API it publishes,
//! downloads, yanks and searches with. Every request needs a token (Cargo sends it in
//! `Authorization`, as the index asks with `auth-required`); publishing and yanking need
//! the `release` permission.
//!
//! A version is never replaced nor deleted, only yanked; the `.crate` files are kept in
//! the folder of the server (`registry/cargo`), their index lines in the database.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_registry::cargo::{self, Published};
use serde::Deserialize;
use serde_json::json;

use crate::Shared;

/// An error, as Cargo shows it.
pub(crate) fn error(status: StatusCode, detail: impl Into<String>) -> Response {
    let detail: String = detail.into();
    (status, Json(json!({ "errors": [{ "detail": detail }] }))).into_response()
}

/// Who asks, if the token is valid.
fn who(server: &Shared, headers: &HeaderMap) -> Option<runix_auth::Identity> {
    crate::bearer(headers).and_then(|t| server.identity(&t))
}

/// The answer Cargo understands when nobody valid asks.
fn unauthorized() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        "a token of the server is needed (CARGO_REGISTRIES_<NAME>_TOKEN, or cargo login)",
    )
}

/// The address the server is reached at, as the request says.
fn base(headers: &HeaderMap) -> String {
    let get = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let scheme = get("x-forwarded-proto").unwrap_or_else(|| "http".into());
    let host = get("x-forwarded-host")
        .or_else(|| get("host"))
        .unwrap_or_else(|| "localhost".into());
    format!("{scheme}://{host}")
}

/// Where the file of a crate is kept, under `data/registry` (and in the bucket).
pub(crate) fn file(name: &str, version: &str) -> String {
    format!("cargo/{}/{version}.crate", name.to_ascii_lowercase())
}

/// `GET /registry/cargo/index/config.json`.
pub(crate) async fn config(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if who(&server, &headers).is_none() {
        return unauthorized();
    }
    let base = base(&headers);
    Json(json!({
        "dl": format!("{base}/registry/cargo/api/v1/crates"),
        "api": format!("{base}/registry/cargo"),
        "auth-required": true,
    }))
    .into_response()
}

/// `GET /registry/cargo/index/{*path}`: the index file of a crate.
pub(crate) async fn index(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    if who(&server, &headers).is_none() {
        return unauthorized();
    }
    let name = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    if !cargo::valid_name(&name) || cargo::index_path(&name) != path.to_ascii_lowercase() {
        return error(StatusCode::NOT_FOUND, format!("no index file at {path}"));
    }
    let inner = server.inner.lock().await;
    let versions: Vec<&cargo::IndexEntry> = inner
        .crates
        .iter()
        .filter(|p| p.entry.name.to_ascii_lowercase() == name)
        .map(|p| &p.entry)
        .collect();
    if versions.is_empty() {
        return error(StatusCode::NOT_FOUND, format!("no crate {name} here"));
    }
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        cargo::index_file(versions.into_iter()),
    )
        .into_response()
}

/// The same version, whatever its build metadata says (`1.0.0+a` is `1.0.0+b`).
fn same_version(a: &str, b: &str) -> bool {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(mut a), Ok(mut b)) => {
            a.build = semver::BuildMetadata::EMPTY;
            b.build = semver::BuildMetadata::EMPTY;
            a == b
        }
        _ => a == b,
    }
}

/// `PUT /registry/cargo/api/v1/crates/new`: `cargo publish`.
pub(crate) async fn publish(
    State(server): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(who) = who(&server, &headers) else {
        return unauthorized();
    };
    let (meta, crate_file) = match cargo::split(&body) {
        Ok(x) => x,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    // Its archive is gone through, whatever it unpacks to: aside.
    let (checked, sent) = (meta.clone(), body.slice_ref(crate_file));
    let entry = match crate::aside(move || cargo::entry(&checked, &sent)).await {
        Ok(e) => e,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let published = {
        let _alone = server.publishing.lock().await;
        let inner = server.inner.lock().await;
        let canonical = cargo::canonical(&entry.name);
        if let Some(other) = inner
            .crates
            .iter()
            .find(|p| cargo::canonical(&p.entry.name) == canonical && p.entry.name != entry.name)
        {
            return error(
                StatusCode::CONFLICT,
                format!(
                    "there is a crate named {} here already: {} would be taken for it",
                    other.entry.name, entry.name
                ),
            );
        }
        if let Some(old) = inner
            .crates
            .iter()
            .find(|p| p.entry.name == entry.name && same_version(&p.entry.vers, &entry.vers))
        {
            return error(
                StatusCode::CONFLICT,
                format!(
                    "crate {}@{} is published already: a version is never replaced (yank it, and publish another)",
                    entry.name, old.entry.vers
                ),
            );
        }
        drop(inner);
        let kept = file(&entry.name, &entry.vers);
        let files = server.registry_files.clone();
        let (name, bytes) = (kept.clone(), crate_file.to_vec());
        let written = tokio::task::spawn_blocking(move || files.keep(&name, &bytes))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))
            .and_then(|r| r);
        if let Err(e) = written {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the crate file cannot be kept: {e}"),
            );
        }
        let mut inner = server.inner.lock().await;
        let published = Published {
            seq: inner.crates.iter().map(|p| p.seq).max().unwrap_or(0) + 1,
            entry,
            description: meta.description.clone(),
            by: who.name,
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        if let Some(db) = &server.db
            && let Err(e) = db.save_crate(&published).await
        {
            let _ = server.registry_files.remove(&kept);
            return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        inner.crates.push(published.clone());
        published
    };
    tracing::info!(
        "registry: {}@{} published by {}",
        published.entry.name,
        published.entry.vers,
        published.by
    );
    Json(json!({
        "warnings": { "invalid_categories": [], "invalid_badges": [], "other": [] }
    }))
    .into_response()
}

async fn mark(
    server: Shared,
    headers: HeaderMap,
    name: String,
    version: String,
    yanked: bool,
) -> Response {
    if who(&server, &headers).is_none() {
        return unauthorized();
    }
    let mut inner = server.inner.lock().await;
    let Some(p) = inner
        .crates
        .iter_mut()
        .find(|p| p.entry.name == name && p.entry.vers == version)
    else {
        return error(
            StatusCode::NOT_FOUND,
            format!("no crate {name}@{version} here"),
        );
    };
    let was = p.entry.yanked;
    p.entry.yanked = yanked;
    let changed = p.clone();
    if let Some(db) = &server.db
        && let Err(e) = db.save_crate(&changed).await
    {
        if let Some(p) = inner
            .crates
            .iter_mut()
            .find(|p| p.entry.name == name && p.entry.vers == version)
        {
            p.entry.yanked = was;
        }
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(json!({ "ok": true })).into_response()
}

/// `DELETE /registry/cargo/api/v1/crates/{name}/{version}/yank`.
pub(crate) async fn yank(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, version)): Path<(String, String)>,
) -> Response {
    mark(server, headers, name, version, true).await
}

/// `PUT /registry/cargo/api/v1/crates/{name}/{version}/unyank`.
pub(crate) async fn unyank(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, version)): Path<(String, String)>,
) -> Response {
    mark(server, headers, name, version, false).await
}

/// `GET /registry/cargo/api/v1/crates/{name}/{version}/download`: the `.crate` file.
pub(crate) async fn download(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, version)): Path<(String, String)>,
) -> Response {
    if who(&server, &headers).is_none() {
        return unauthorized();
    }
    let found = server
        .inner
        .lock()
        .await
        .crates
        .iter()
        .find(|p| p.entry.name.eq_ignore_ascii_case(&name) && p.entry.vers == version)
        .map(|p| (p.entry.name.clone(), p.entry.cksum.clone()));
    let Some((name, cksum)) = found else {
        return error(
            StatusCode::NOT_FOUND,
            format!("no crate {name}@{version} here"),
        );
    };
    // Checked against the checksum of the index: from the folder, or else the bucket.
    let files = server.registry_files.clone();
    let kept = file(&name, &version);
    let read = tokio::task::spawn_blocking(move || files.read(&kept, Some(&cksum)))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
        .and_then(|r| r);
    match read {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/gzip")], bytes).into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the file of {name}@{version} is missing: {e}"),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct Search {
    #[serde(default)]
    q: String,
    #[serde(default)]
    per_page: Option<usize>,
}

/// `GET /registry/cargo/api/v1/crates?q=…`: `cargo search`.
pub(crate) async fn search(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<Search>,
) -> Response {
    if who(&server, &headers).is_none() {
        return unauthorized();
    }
    let q = query.q.to_ascii_lowercase();
    let inner = server.inner.lock().await;
    let mut names: Vec<&str> = inner.crates.iter().map(|p| p.entry.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let mut found = Vec::new();
    for name in names {
        let versions = || inner.crates.iter().filter(move |p| p.entry.name == name);
        let Some(newest) = cargo::newest(versions().map(|p| &p.entry)) else {
            continue;
        };
        let description = versions()
            .find(|p| p.entry.vers == newest.vers)
            .and_then(|p| p.description.clone());
        let matches = name.to_ascii_lowercase().contains(&q)
            || description
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains(&q));
        if matches {
            found.push(json!({
                "name": name,
                "max_version": newest.vers,
                "description": description,
            }));
        }
    }
    let total = found.len();
    found.truncate(query.per_page.unwrap_or(10).clamp(1, 100));
    Json(json!({ "crates": found, "meta": { "total": total } })).into_response()
}
