//! The NuGet feed of the server, under `/registry/nuget/`:
//!
//! - `dotnet nuget push --source SERVER/registry/nuget/index.json` publishes a package (the
//!   `release` permission), the token as its API key; `dotnet nuget delete` hides a version
//!   from the searches;
//! - `dotnet restore`, `dotnet add package`, `dotnet package search` and `dotnet tool
//!   install` read the feed, the token as the password of the source, with any user.
//!
//! The service index alone is answered to anyone: it only says where the rest is. A
//! version, once pushed, is never replaced; the packages are kept in the folder of the
//! server (`registry/nuget`), what is known of them in the database.

use axum::Json;
use axum::body::Body;
use axum::extract::multipart::MultipartRejection;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_registry::nuget::{self, Asked, Stored};

use crate::Shared;

/// An error: `dotnet` shows the reason of the answer, and its body when it is asked to say
/// more.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, format!("{}\n", message.into())).into_response()
}

fn unauthorized() -> Response {
    let mut response = error(
        StatusCode::UNAUTHORIZED,
        "a token of the server is needed: the API key of dotnet nuget push, the password of the source",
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

/// Where a package is kept, under `data/registry` (and in the bucket).
pub(crate) fn file_path(file: &str) -> String {
    format!("nuget/{file}")
}

/// The address of the feed, as the client reached it.
fn base(headers: &HeaderMap) -> String {
    let at = crate::install::address(headers).unwrap_or_else(|| "http://localhost".into());
    format!("{at}/registry/nuget")
}

fn not_here(what: &str) -> Response {
    error(StatusCode::NOT_FOUND, format!("{what} is not here"))
}

/// `GET /registry/nuget/index.json`: where each part of the feed is.
pub(crate) async fn index(headers: HeaderMap) -> Response {
    Json(nuget::service_index(&base(&headers))).into_response()
}

/// `GET /registry/nuget/v3-flatcontainer/{id}/index.json`: the versions of a package.
pub(crate) async fn versions(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let inner = server.inner.lock().await;
    let of = nuget::of(&inner.nuget, &id);
    if of.is_empty() {
        return not_here(&id);
    }
    Json(nuget::versions(&of)).into_response()
}

/// `GET /registry/nuget/v3-flatcontainer/{id}/{version}/{file}`: the package, or its
/// `.nuspec`.
pub(crate) async fn content(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, version, file)): Path<(String, String, String)>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let found = (server.inner.lock().await.nuget.iter())
        .find(|p| p.is(&id, &version))
        .cloned();
    let Some(package) = found else {
        return not_here(&format!("{id} {version}"));
    };
    if file.eq_ignore_ascii_case(&format!("{}.nuspec", package.id)) {
        return ([(header::CONTENT_TYPE, "application/xml")], package.nuspec).into_response();
    }
    if !file.eq_ignore_ascii_case(&package.file_name()) {
        return not_here(&file);
    }
    let kept = file_path(&package.file_name());
    match crate::read_registry_file(&server, kept, package.sha256.clone()).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CONTENT_LENGTH, package.size.to_string()),
                (
                    header::HeaderName::from_static("x-checksum-sha256"),
                    package.sha256,
                ),
            ],
            Body::from(bytes),
        )
            .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{file} is missing: {e}"),
        ),
    }
}

/// `GET /registry/nuget/registration/{id}/{file}`: what is known of the versions of a
/// package (`index.json`), or of one (`1.0.0.json`).
pub(crate) async fn registration(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, file)): Path<(String, String)>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let base = base(&headers);
    let inner = server.inner.lock().await;
    let of = nuget::of(&inner.nuget, &id);
    let one = file
        .strip_suffix(".json")
        .and_then(|version| of.iter().find(|p| p.is(&id, version)));
    if file == "index.json" && !of.is_empty() {
        Json(nuget::registration(&base, &of, &crate::guard::iso8601)).into_response()
    } else if let Some(one) = one {
        Json(nuget::leaf(&base, one, &crate::guard::iso8601)).into_response()
    } else {
        not_here(&id)
    }
}

/// `GET /registry/nuget/query`: the packages that a question finds.
pub(crate) async fn search(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let inner = server.inner.lock().await;
    Json(nuget::search(&base(&headers), &inner.nuget, &asked)).into_response()
}

/// `GET /registry/nuget/autocomplete`: names, or the versions of one (`?id=`).
pub(crate) async fn complete(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    Json(nuget::complete(&server.inner.lock().await.nuget, &asked)).into_response()
}

/// `PUT /registry/nuget/package/`: a package, as `dotnet nuget push` sends it.
pub(crate) async fn push(
    State(server): State<Shared>,
    headers: HeaderMap,
    form: Result<Multipart, MultipartRejection>,
) -> Response {
    let Some(who) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return unauthorized();
    };
    let mut form = match form {
        Ok(form) => form,
        Err(e) => return error(e.status(), format!("a push is a multipart form: {e}")),
    };
    let bytes = match form.next_field().await {
        Ok(Some(field)) => field.bytes().await,
        Ok(None) => return error(StatusCode::BAD_REQUEST, "no package in the request"),
        Err(e) => Err(e),
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(e) => return error(e.status(), e.body_text()),
    };
    let (sent, by) = (bytes.clone(), who.name.clone());
    let read = move || nuget::inspect(&sent, &by, crate::seconds_now());
    let package = match crate::aside(read).await {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let said = format!("{} {}", package.id, package.version);
    let _alone = server.publishing.lock().await;
    let known =
        (server.inner.lock().await.nuget.iter()).any(|p| p.is(&package.id, &package.version));
    let mut response = if known {
        error(
            StatusCode::CONFLICT,
            format!("{said} is there already: a version is never replaced"),
        )
    } else {
        let kept = file_path(&package.file_name());
        if let Err(e) = crate::keep_registry_file(&server, &kept, bytes.to_vec()).await {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the package cannot be kept: {e}"),
            )
        } else if let Some(db) = &server.db
            && let Err(e) = db.save_nuget(&package).await
        {
            let _ = server.registry_files.remove(&kept);
            error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        } else {
            tracing::info!("registry: NuGet package {said} pushed by {}", package.by);
            server.inner.lock().await.nuget.push(package);
            StatusCode::CREATED.into_response()
        }
    };
    response
        .extensions_mut()
        .insert(crate::guard::Object(format!("nuget {said}")));
    response
}

/// `DELETE /registry/nuget/package/{id}/{version}`: hidden from the searches
/// (`dotnet nuget delete`); `POST`: shown again.
pub(crate) async fn listed(
    State(server): State<Shared>,
    headers: HeaderMap,
    method: Method,
    Path((id, version)): Path<(String, String)>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let shown = method == Method::POST;
    let _alone = server.publishing.lock().await;
    let changed: Option<Stored> = (server.inner.lock().await.nuget.iter())
        .find(|p| p.is(&id, &version))
        .cloned()
        .map(|p| Stored { listed: shown, ..p });
    let Some(package) = changed else {
        return not_here(&format!("{id} {version}"));
    };
    if let Some(db) = &server.db
        && let Err(e) = db.save_nuget(&package).await
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Some(p) = (server.inner.lock().await.nuget.iter_mut()).find(|p| p.is(&id, &version)) {
        p.listed = shown;
    }
    if shown {
        StatusCode::OK.into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    }
}
