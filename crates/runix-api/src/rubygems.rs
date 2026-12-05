//! The RubyGems repository of the server, under `/registry/rubygems/`:
//!
//! - `gem push --host SERVER/registry/rubygems` publishes a gem (the `release`
//!   permission), the token as its API key (`GEM_HOST_API_KEY`);
//! - `gem install --source SERVER/registry/rubygems/` reads the compact index
//!   (`versions`, `info/NAME`, `names`), the marshalled specification of the version it
//!   chose (`quick/Marshal.4.8/`), and downloads the gem (`gems/`); the token is the
//!   password of the source's URL (`http://token:TOKEN@…`).
//!
//! A version, once pushed, is never replaced; the gems are kept in the folder of the
//! server (`registry/rubygems`), what is known of them in the database.

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_registry::rubygems::{self, Stored};

use crate::Shared;

/// An error, as text: `gem` shows the body.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, format!("{}\n", message.into())).into_response()
}

fn unauthorized() -> Response {
    let mut response = error(
        StatusCode::UNAUTHORIZED,
        "a token of the server is needed: the API key of gem push, the password of the source",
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

fn file_path(server: &Shared, file: &str) -> std::path::PathBuf {
    server
        .config
        .data
        .join("registry")
        .join("rubygems")
        .join(file)
}

fn text(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

/// The versions of `name`, as pushed.
fn of<'a>(gems: &'a [Stored], name: &str) -> Vec<&'a Stored> {
    gems.iter().filter(|g| g.name == name).collect()
}

/// `GET /registry/rubygems/names`.
pub(crate) async fn names(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let inner = server.inner.lock().await;
    let names: std::collections::BTreeSet<&str> =
        inner.gems.iter().map(|g| g.name.as_str()).collect();
    text(rubygems::names(names))
}

/// `GET /registry/rubygems/versions`: every gem, its versions and the MD5 of its `info`.
pub(crate) async fn versions(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let inner = server.inner.lock().await;
    let names: std::collections::BTreeSet<&str> =
        inner.gems.iter().map(|g| g.name.as_str()).collect();
    let since = inner.gems.first().map_or(0, |g| g.at);
    let mut out = format!("created_at: {}\n---\n", crate::guard::iso8601(since));
    for name in names {
        out.push_str(&rubygems::versions_line(&of(&inner.gems, name)));
    }
    text(out)
}

/// `GET /registry/rubygems/info/{name}`: the versions of a gem, their dependencies.
pub(crate) async fn info(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let inner = server.inner.lock().await;
    let gems = of(&inner.gems, &name);
    if gems.is_empty() {
        return error(StatusCode::NOT_FOUND, format!("no gem is named {name}"));
    }
    text(rubygems::info(&gems))
}

/// `GET /registry/rubygems/quick/Marshal.4.8/{file}`: `NAME-VERSION.gemspec.rz`.
pub(crate) async fn quick(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let inner = server.inner.lock().await;
    let found = file
        .strip_suffix(".gemspec.rz")
        .and_then(|full| inner.gems.iter().find(|g| g.full_name() == full));
    match found {
        Some(g) => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            rubygems::quick_spec(g),
        )
            .into_response(),
        None => error(StatusCode::NOT_FOUND, format!("{file} is not here")),
    }
}

/// `GET /registry/rubygems/gems/{file}`: a gem.
pub(crate) async fn download(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    if !signed_in(&server, &headers) {
        return unauthorized();
    }
    let Some(gem) = server
        .inner
        .lock()
        .await
        .gems
        .iter()
        .find(|g| g.file_name() == file)
        .cloned()
    else {
        return error(StatusCode::NOT_FOUND, format!("{file} is not here"));
    };
    match tokio::fs::File::open(file_path(&server, &file)).await {
        Ok(f) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CONTENT_LENGTH, gem.size.to_string()),
                (
                    header::HeaderName::from_static("x-checksum-sha256"),
                    gem.sha256,
                ),
            ],
            Body::from_stream(tokio_util::io::ReaderStream::new(f)),
        )
            .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{file} is missing: {e}"),
        ),
    }
}

/// `POST /registry/rubygems/api/v1/gems`: a gem, as `gem push` sends it.
pub(crate) async fn push(
    State(server): State<Shared>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let Some(who) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return unauthorized();
    };
    let gem = match rubygems::inspect(&bytes, &who.name, now()) {
        Ok(g) => g,
        Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, e),
    };
    let file = gem.file_name();
    let object = crate::guard::Object(format!("gem {}", gem.full_name()));
    let mut inner = server.inner.lock().await;
    let mut response = if inner.gems.iter().any(|g| g.file_name() == file) {
        // As rubygems.org says it.
        error(
            StatusCode::CONFLICT,
            format!(
                "Repushing of gem versions is not allowed: {} is never replaced.",
                gem.full_name()
            ),
        )
    } else {
        let path = file_path(&server, &file);
        let written = async {
            if let Some(dir) = path.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            let part = path.with_extension("part");
            tokio::fs::write(&part, &bytes).await?;
            tokio::fs::rename(&part, &path).await
        };
        if let Err(e) = written.await {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the gem cannot be kept: {e}"),
            )
        } else if let Some(db) = &server.db
            && let Err(e) = db.save_gem(&gem).await
        {
            let _ = tokio::fs::remove_file(&path).await;
            error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        } else {
            tracing::info!("registry: gem {} pushed by {}", gem.full_name(), gem.by);
            let message = format!(
                "Successfully registered gem: {} ({})\n",
                gem.name, gem.version
            );
            inner.gems.push(gem);
            (StatusCode::OK, message).into_response()
        }
    };
    response.extensions_mut().insert(object);
    response
}
