//! The container registry of the server, under `/v2/`, as the OCI Distribution
//! Specification defines it: `docker push` and `docker pull` (and any OCI client) talk to
//! it. Blobs are uploaded in one piece or in chunks, checked against their digest, and
//! kept once, named by it; manifests (images and indexes, Docker's and OCI's) are kept
//! per repository with their tags.
//!
//! Every request needs a token: `docker login SERVER -u NAME -p TOKEN` (the user name is
//! not looked at); pulling needs the `read` permission, pushing and deleting `release`.

use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use runix_registry::oci::{self, Route, Stored};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::Shared;

const API_VERSION: (&str, &str) = ("docker-distribution-api-version", "registry/2.0");

/// An error, as the OCI clients read it.
pub(crate) fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let message: String = message.into();
    (
        status,
        [("content-type", "application/json"), API_VERSION],
        json!({ "errors": [{ "code": code, "message": message }] }).to_string(),
    )
        .into_response()
}

/// Asks for credentials: Docker then sends its login (`Basic`).
fn unauthorized() -> Response {
    let mut r = error(
        StatusCode::UNAUTHORIZED,
        "UNAUTHORIZED",
        "a token of the server is needed: docker login with it as the password",
    );
    r.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        header::HeaderValue::from_static("Basic realm=\"RUNIX\""),
    );
    r
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn root(server: &Shared) -> PathBuf {
    server.config.data.join("registry").join("oci")
}

/// Where a blob (or a manifest) is kept, under `data/registry` (and in the bucket).
pub(crate) fn blob_path(digest: &str) -> String {
    format!("oci/blobs/sha256/{}", hex_of(digest))
}

pub(crate) fn hex_of(digest: &str) -> &str {
    digest.strip_prefix("sha256:").unwrap_or(digest)
}

/// The registry keeps that blob, here or in the bucket.
async fn has_blob(server: &Shared, digest: &str) -> bool {
    let files = server.registry_files.clone();
    let kept = blob_path(digest);
    tokio::task::spawn_blocking(move || files.has(&kept))
        .await
        .unwrap_or(false)
}

fn upload_path(server: &Shared, id: &str) -> PathBuf {
    root(server).join("uploads").join(id)
}

#[derive(Deserialize, Default)]
pub(crate) struct Params {
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    mount: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    n: Option<usize>,
    #[serde(default)]
    last: Option<String>,
}

/// `/v2/`.
pub(crate) async fn base(
    State(server): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Query(params): Query<Params>,
    body: Body,
) -> Response {
    handle(server, method, headers, String::new(), params, body).await
}

/// `/v2/{*rest}`.
pub(crate) async fn any(
    State(server): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(rest): Path<String>,
    Query(params): Query<Params>,
    body: Body,
) -> Response {
    handle(server, method, headers, rest, params, body).await
}

async fn handle(
    server: Shared,
    method: Method,
    headers: HeaderMap,
    rest: String,
    params: Params,
    body: Body,
) -> Response {
    let Some(who) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return unauthorized();
    };
    let Some(route) = oci::route(&rest) else {
        return error(
            StatusCode::NOT_FOUND,
            "NAME_UNKNOWN",
            format!("/v2/{rest} is not a path of the registry"),
        );
    };
    let head = method == Method::HEAD;
    match (method.as_str(), route) {
        ("GET" | "HEAD", Route::Base) => {
            ([("content-type", "application/json"), API_VERSION], "{}").into_response()
        }
        ("GET", Route::Catalog) => catalog(&server).await,
        ("GET", Route::Tags(name)) => tags(&server, &name, &params).await,
        ("GET" | "HEAD", Route::Manifest(name, reference)) => {
            get_manifest(&server, &name, &reference, head).await
        }
        ("PUT", Route::Manifest(name, reference)) => {
            put_manifest(&server, &who.name, &name, &reference, &headers, body).await
        }
        ("DELETE", Route::Manifest(name, reference)) => {
            delete_manifest(&server, &name, &reference).await
        }
        ("GET" | "HEAD", Route::Blob(_, digest)) => get_blob(&server, &digest, head).await,
        ("POST", Route::Uploads(name)) => start_upload(&server, &name, &params, body).await,
        ("PATCH", Route::Upload(name, id)) => patch_upload(&server, &name, &id, body).await,
        ("PUT", Route::Upload(name, id)) => {
            finish_upload(&server, &name, &id, params.digest.as_deref(), body).await
        }
        ("GET", Route::Upload(name, id)) => upload_status(&server, &name, &id).await,
        ("DELETE", Route::Upload(_, id)) => {
            match tokio::fs::remove_file(upload_path(&server, &id)).await {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(_) => error(
                    StatusCode::NOT_FOUND,
                    "BLOB_UPLOAD_UNKNOWN",
                    format!("no upload {id}"),
                ),
            }
        }
        (m, _) => error(
            StatusCode::METHOD_NOT_ALLOWED,
            "UNSUPPORTED",
            format!("{m} is not done here: blobs are removed with the manifests that use them"),
        ),
    }
}

async fn catalog(server: &Shared) -> Response {
    let inner = server.inner.lock().await;
    let mut names: Vec<&str> = inner.images.iter().map(|i| i.repository.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    axum::Json(json!({ "repositories": names })).into_response()
}

async fn tags(server: &Shared, name: &str, params: &Params) -> Response {
    let inner = server.inner.lock().await;
    let images: Vec<&Stored> = inner
        .images
        .iter()
        .filter(|i| i.repository == name)
        .collect();
    if images.is_empty() {
        return error(
            StatusCode::NOT_FOUND,
            "NAME_UNKNOWN",
            format!("no repository {name}"),
        );
    }
    let mut tags: Vec<&str> = images
        .iter()
        .flat_map(|i| i.tags.iter().map(String::as_str))
        .collect();
    tags.sort_unstable();
    if let Some(last) = &params.last {
        tags.retain(|t| *t > last.as_str());
    }
    if let Some(n) = params.n {
        tags.truncate(n);
    }
    axum::Json(json!({ "name": name, "tags": tags })).into_response()
}

fn digest_header(digest: &str) -> (&'static str, String) {
    ("docker-content-digest", digest.to_owned())
}

async fn get_manifest(server: &Shared, name: &str, reference: &str, head: bool) -> Response {
    let found = server
        .inner
        .lock()
        .await
        .images
        .iter()
        .find(|i| {
            i.repository == name && (i.digest == reference || i.tags.iter().any(|t| t == reference))
        })
        .cloned();
    let Some(image) = found else {
        return error(
            StatusCode::NOT_FOUND,
            "MANIFEST_UNKNOWN",
            format!("no manifest {name}:{reference}"),
        );
    };
    let bytes = match crate::read_registry_file(
        server,
        blob_path(&image.digest),
        hex_of(&image.digest).to_owned(),
    )
    .await
    {
        Ok(b) => b,
        Err(e) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "UNKNOWN",
                format!("the manifest {} is missing: {e}", image.digest),
            );
        }
    };
    let headers = [
        (header::CONTENT_TYPE.as_str(), image.media_type.clone()),
        (header::CONTENT_LENGTH.as_str(), bytes.len().to_string()),
        digest_header(&image.digest),
        (API_VERSION.0, API_VERSION.1.to_owned()),
    ];
    let mut response = if head {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from(bytes))
    };
    for (k, v) in headers {
        if let (Ok(k), Ok(v)) = (
            header::HeaderName::from_bytes(k.as_bytes()),
            header::HeaderValue::from_str(&v),
        ) {
            response.headers_mut().insert(k, v);
        }
    }
    response
}

/// Reads a manifest of at most [`oci::MAX_MANIFEST`] bytes.
async fn read_limited(body: Body) -> Result<Vec<u8>, String> {
    match http_body_util::Limited::new(body, oci::MAX_MANIFEST)
        .collect()
        .await
    {
        Ok(collected) => Ok(collected.to_bytes().to_vec()),
        Err(e) => Err(format!(
            "the manifest cannot be read ({} bytes at most): {e}",
            oci::MAX_MANIFEST
        )),
    }
}

async fn put_manifest(
    server: &Shared,
    by: &str,
    name: &str,
    reference: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let bytes = match read_limited(body).await {
        Ok(b) => b,
        Err(e) => return error(StatusCode::PAYLOAD_TOO_LARGE, "SIZE_INVALID", e),
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let manifest = match oci::manifest(&bytes, content_type) {
        Ok(m) => m,
        Err(e) => return error(StatusCode::BAD_REQUEST, "MANIFEST_INVALID", e),
    };
    let digest = oci::digest(&bytes);
    if oci::valid_digest(reference) && reference != digest {
        return error(
            StatusCode::BAD_REQUEST,
            "DIGEST_INVALID",
            format!("the manifest is {digest}, not {reference}"),
        );
    }
    for blob in &manifest.blobs {
        if !has_blob(server, blob).await {
            return error(
                StatusCode::BAD_REQUEST,
                "MANIFEST_BLOB_UNKNOWN",
                format!("the manifest needs the blob {blob}, which was never pushed"),
            );
        }
    }
    if !has_blob(server, &digest).await
        && let Err(e) = crate::keep_registry_file(server, &blob_path(&digest), bytes.to_vec()).await
    {
        return error(
            crate::arriving::status(&e),
            "UNKNOWN",
            format!("the manifest cannot be kept: {e}"),
        );
    }
    let tag = oci::valid_tag(reference).then(|| reference.to_owned());
    let mut inner = server.inner.lock().await;
    // What changes: the manifests the tag leaves, and the one pushed.
    let mut changed: Vec<Stored> = (inner.images.iter())
        .filter(|i| i.repository == name && i.digest != digest)
        .filter(|i| tag.as_ref().is_some_and(|tag| i.tags.contains(tag)))
        .cloned()
        .collect();
    for other in &mut changed {
        other.tags.retain(|t| Some(t) != tag.as_ref());
    }
    let mut image = (inner.images.iter())
        .find(|i| i.repository == name && i.digest == digest)
        .cloned()
        .unwrap_or_else(|| Stored {
            repository: name.to_owned(),
            digest: digest.clone(),
            media_type: manifest.media_type,
            size: bytes.len() as u64,
            tags: Vec::new(),
            by: by.to_owned(),
            at: now(),
        });
    if let Some(tag) = tag
        && !image.tags.contains(&tag)
    {
        image.tags.push(tag);
    }
    changed.push(image);
    // Kept, then seen: refused, nothing changed.
    if let Some(db) = &server.db
        && let Err(e) = db.save_images(&changed).await
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e.to_string());
    }
    for image in changed {
        let place = (inner.images.iter_mut())
            .find(|i| i.repository == image.repository && i.digest == image.digest);
        match place {
            Some(place) => *place = image,
            None => inner.images.push(image),
        }
    }
    drop(inner);
    tracing::info!("registry: {name}:{reference} pushed by {by} ({digest})");
    (
        StatusCode::CREATED,
        [
            (
                header::LOCATION.as_str(),
                format!("/v2/{name}/manifests/{digest}"),
            ),
            digest_header(&digest),
            (API_VERSION.0, API_VERSION.1.to_owned()),
        ],
    )
        .into_response()
}

async fn delete_manifest(server: &Shared, name: &str, reference: &str) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(at) = inner.images.iter().position(|i| {
        i.repository == name && (i.digest == reference || i.tags.iter().any(|t| t == reference))
    }) else {
        return error(
            StatusCode::NOT_FOUND,
            "MANIFEST_UNKNOWN",
            format!("no manifest {name}:{reference}"),
        );
    };
    // A tag: only the tag goes. Kept, then seen, as above.
    let mut image = inner.images[at].clone();
    let whole = oci::valid_digest(reference);
    image.tags.retain(|t| t != reference);
    if let Some(db) = &server.db {
        let kept = if whole {
            db.delete_image(&image.repository, &image.digest).await
        } else {
            db.save_images(std::slice::from_ref(&image)).await
        };
        if let Err(e) = kept {
            return error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e.to_string());
        }
    }
    if whole {
        inner.images.remove(at);
    } else {
        inner.images[at] = image;
    }
    StatusCode::ACCEPTED.into_response()
}

async fn get_blob(server: &Shared, digest: &str, head: bool) -> Response {
    // From the folder, or else fetched from the bucket and checked first.
    let files = server.registry_files.clone();
    let (kept, sha256) = (blob_path(digest), hex_of(digest).to_owned());
    let local = tokio::task::spawn_blocking(move || files.fetched(&kept, &sha256))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
        .and_then(|r| r);
    let opened = match local {
        Ok(path) => tokio::fs::File::open(path).await,
        Err(e) => Err(e),
    };
    let file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e.to_string());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return error(
                StatusCode::NOT_FOUND,
                "BLOB_UNKNOWN",
                format!("no blob {digest}"),
            );
        }
        // A place that may have it does not answer: whether there is one is not known, and
        // a client told there is none would not ask again.
        Err(e) => {
            let mut response = error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                format!("the blob {digest} cannot be read now: {e}"),
            );
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("5"));
            return response;
        }
    };
    let size = match file.metadata().await {
        Ok(m) => m.len(),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e.to_string()),
    };
    let body = if head {
        Body::empty()
    } else {
        Body::from_stream(tokio_util::io::ReaderStream::new(file))
    };
    let mut response = Response::new(body);
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CONTENT_LENGTH, size.into());
    if let Ok(v) = header::HeaderValue::from_str(digest) {
        h.insert("docker-content-digest", v);
    }
    response
}

/// A new name for an upload: 32 hexadecimal digits.
fn upload_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Appends a body to an upload; its size afterwards. Cut, the upload may go on; when the
/// disk is full, what came of it is removed.
async fn append(path: &std::path::Path, mut body: Body) -> Result<u64, (StatusCode, String)> {
    let written = async {
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .await
            .map_err(|e| crate::arriving::unkept(&e))?;
        while let Some(frame) = body.frame().await {
            let frame =
                frame.map_err(|e| (StatusCode::BAD_REQUEST, format!("the upload was cut: {e}")))?;
            if let Ok(data) = frame.into_data() {
                let written = file.write_all(&data).await;
                written.map_err(|e| crate::arriving::unkept(&e))?;
            }
        }
        let size = async {
            file.flush().await?;
            Ok(file.metadata().await?.len())
        };
        size.await.map_err(|e| crate::arriving::unkept(&e))
    }
    .await;
    if let Err((status, _)) = &written
        && *status != StatusCode::BAD_REQUEST
    {
        let _ = tokio::fs::remove_file(path).await;
        crate::arriving::rest(body).await;
    }
    written
}

/// What the protocol of the registries calls it.
fn upload_code(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "BLOB_UPLOAD_INVALID",
        _ => "UNKNOWN",
    }
}

/// The digest of a file, read through.
async fn digest_of(path: &std::path::Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buffer).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(format!("sha256:{hex}"))
}

fn range(size: u64) -> String {
    format!("0-{}", size.saturating_sub(1))
}

fn uploading(name: &str, id: &str, size: u64) -> Response {
    (
        StatusCode::ACCEPTED,
        [
            (
                header::LOCATION.as_str(),
                format!("/v2/{name}/blobs/uploads/{id}"),
            ),
            (header::RANGE.as_str(), range(size)),
            ("docker-upload-uuid", id.to_owned()),
            (header::CONTENT_LENGTH.as_str(), "0".to_owned()),
            (API_VERSION.0, API_VERSION.1.to_owned()),
        ],
    )
        .into_response()
}

fn blob_created(name: &str, digest: &str) -> Response {
    (
        StatusCode::CREATED,
        [
            (
                header::LOCATION.as_str(),
                format!("/v2/{name}/blobs/{digest}"),
            ),
            digest_header(digest),
            (header::CONTENT_LENGTH.as_str(), "0".to_owned()),
            (API_VERSION.0, API_VERSION.1.to_owned()),
        ],
    )
        .into_response()
}

async fn start_upload(server: &Shared, name: &str, params: &Params, body: Body) -> Response {
    // Mounted from another repository: the blob is kept once, so it is there already.
    if let (Some(digest), Some(_)) = (&params.mount, &params.from)
        && oci::valid_digest(digest)
        && has_blob(server, digest).await
    {
        return blob_created(name, digest);
    }
    let id = match upload_id() {
        Ok(id) => id,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    };
    let path = upload_path(server, &id);
    let created = async {
        tokio::fs::create_dir_all(root(server).join("uploads")).await?;
        tokio::fs::write(&path, b"").await
    };
    if let Err(e) = created.await {
        let e: std::io::Error = e;
        let (status, why) = crate::arriving::unkept(&e);
        return error(status, "UNKNOWN", why);
    }
    match &params.digest {
        // In one piece: the blob is in this request.
        Some(digest) => finish_upload(server, name, &id, Some(digest), body).await,
        None => uploading(name, &id, 0),
    }
}

async fn patch_upload(server: &Shared, name: &str, id: &str, body: Body) -> Response {
    let path = upload_path(server, id);
    if !path.exists() {
        return error(
            StatusCode::NOT_FOUND,
            "BLOB_UPLOAD_UNKNOWN",
            format!("no upload {id}"),
        );
    }
    match append(&path, body).await {
        Ok(size) => uploading(name, id, size),
        Err((status, why)) => error(status, upload_code(status), why),
    }
}

async fn upload_status(server: &Shared, name: &str, id: &str) -> Response {
    match tokio::fs::metadata(upload_path(server, id)).await {
        Ok(m) => {
            let mut r = uploading(name, id, m.len());
            *r.status_mut() = StatusCode::NO_CONTENT;
            r
        }
        Err(_) => error(
            StatusCode::NOT_FOUND,
            "BLOB_UPLOAD_UNKNOWN",
            format!("no upload {id}"),
        ),
    }
}

async fn finish_upload(
    server: &Shared,
    name: &str,
    id: &str,
    digest: Option<&str>,
    body: Body,
) -> Response {
    let path = upload_path(server, id);
    if !path.exists() {
        return error(
            StatusCode::NOT_FOUND,
            "BLOB_UPLOAD_UNKNOWN",
            format!("no upload {id}"),
        );
    }
    let Some(digest) = digest.filter(|d| oci::valid_digest(d)) else {
        return error(
            StatusCode::BAD_REQUEST,
            "DIGEST_INVALID",
            "the upload ends with ?digest=sha256:…",
        );
    };
    if let Err((status, why)) = append(&path, body).await {
        let _ = tokio::fs::remove_file(&path).await;
        return error(status, upload_code(status), why);
    }
    let actual = match digest_of(&path).await {
        Ok(d) => d,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e),
    };
    if actual != digest {
        let _ = tokio::fs::remove_file(&path).await;
        return error(
            StatusCode::BAD_REQUEST,
            "DIGEST_INVALID",
            format!("the blob uploaded is {actual}, not {digest}"),
        );
    }
    let files = server.registry_files.clone();
    let (kept, received) = (blob_path(digest), path.clone());
    let sha256 = hex_of(digest).to_owned();
    let placed = tokio::task::spawn_blocking(move || files.place(&kept, &received, &sha256))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
        .and_then(|r| r);
    if let Err(e) = placed {
        let _ = tokio::fs::remove_file(&path).await;
        return error(StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN", e.to_string());
    }
    blob_created(name, digest)
}
