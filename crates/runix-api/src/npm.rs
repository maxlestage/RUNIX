//! The npm registry of the server, under `/registry/npm/`: `npm publish`, `npm install`,
//! `npm view`, `npm dist-tag`, `npm search`, `npm whoami` and `npm ping` talk to it.
//! Every request needs a token (`//SERVER/registry/npm/:_authToken=TOKEN` in `.npmrc`);
//! publishing and changing dist-tags need the `release` permission.
//!
//! A version is never replaced nor removed; the tarballs are kept in the folder of the
//! server (`registry/npm`), the documents of the packages in the database.

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_registry::npm::{self, Package, Route};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Shared;

/// An error, as npm shows it.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    let message: String = message.into();
    (status, axum::Json(json!({ "error": message }))).into_response()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The address of the registry, as the request reached it.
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
    format!("{scheme}://{host}/registry/npm")
}

/// Where a tarball is kept, under `data/registry` (and in the bucket).
pub(crate) fn tarball_path(name: &str, file: &str) -> String {
    // `+` is in no package name: `@scope/name` is kept as `@scope+name`.
    format!("npm/{}/{file}", name.replace('/', "+"))
}

/// What a tarball must be, from the integrity it was published with (`sha512-` and the
/// digest in base64), if it was with one.
pub(crate) fn recorded(integrity: &str) -> runix_artifacts::Recorded {
    use base64::Engine;
    integrity
        .strip_prefix("sha512-")
        .and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .map_or(runix_artifacts::Recorded::Unknown, |digest| {
            runix_artifacts::Recorded::Sha512(digest.iter().map(|b| format!("{b:02x}")).collect())
        })
}

#[derive(Deserialize, Default)]
pub(crate) struct Params {
    #[serde(default)]
    text: String,
    #[serde(default)]
    size: Option<usize>,
}

/// `/registry/npm/{*rest}`.
pub(crate) async fn any(
    State(server): State<Shared>,
    method: Method,
    headers: HeaderMap,
    Path(rest): Path<String>,
    Query(params): Query<Params>,
    body: Bytes,
) -> Response {
    let Some(who) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return error(
            StatusCode::UNAUTHORIZED,
            "a token of the server is needed: //SERVER/registry/npm/:_authToken=TOKEN in .npmrc",
        );
    };
    let Some(route) = npm::route(&rest) else {
        return error(StatusCode::NOT_FOUND, format!("nothing at {rest}"));
    };
    match (method.as_str(), route) {
        ("GET", Route::Ping) => axum::Json(json!({})).into_response(),
        ("GET", Route::WhoAmI) => axum::Json(json!({ "username": who.name })).into_response(),
        ("GET", Route::Search) => search(&server, &params).await,
        ("GET", Route::Package(name)) => {
            let inner = server.inner.lock().await;
            match inner.npm.iter().find(|p| p.name == name) {
                Some(p) => axum::Json(p.document(&base(&headers))).into_response(),
                None => error(StatusCode::NOT_FOUND, format!("no package {name} here")),
            }
        }
        ("PUT", Route::Package(name)) => publish(&server, &who.name, &name, body).await,
        ("GET", Route::Tarball(name, file)) => {
            // The integrity it was published with: what the file is checked against.
            let known = server.inner.lock().await.npm.iter().find_map(|p| {
                (p.name == name).then_some(())?;
                p.versions.iter().find_map(|(v, manifest)| {
                    (npm::tarball_name(&name, v) == file).then(|| {
                        manifest
                            .pointer("/dist/integrity")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned()
                    })
                })
            });
            let Some(integrity) = known else {
                return error(
                    StatusCode::NOT_FOUND,
                    format!("no tarball {file} of {name}"),
                );
            };
            let files = server.registry_files.clone();
            let kept = tarball_path(&name, &file);
            let read = tokio::task::spawn_blocking(move || {
                files.read_checked(&kept, recorded(&integrity))
            })
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))
            .and_then(|r| r);
            match read {
                Ok(bytes) => (
                    [(header::CONTENT_TYPE, "application/octet-stream")],
                    Body::from(bytes),
                )
                    .into_response(),
                Err(e) => error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("the tarball {file} is missing: {e}"),
                ),
            }
        }
        ("GET", Route::Tags(name)) => {
            let inner = server.inner.lock().await;
            match inner.npm.iter().find(|p| p.name == name) {
                Some(p) => axum::Json(&p.dist_tags).into_response(),
                None => error(StatusCode::NOT_FOUND, format!("no package {name} here")),
            }
        }
        ("PUT", Route::Tag(name, tag)) => {
            let version = serde_json::from_slice::<String>(&body).ok();
            set_tag(&server, &name, &tag, version).await
        }
        ("DELETE", Route::Tag(name, tag)) => set_tag(&server, &name, &tag, None).await,
        ("DELETE", Route::Package(name) | Route::Tarball(name, _)) => error(
            StatusCode::FORBIDDEN,
            format!("{name} is not unpublished: a version is never removed"),
        ),
        (m, _) => error(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("{m} is not done here"),
        ),
    }
}

async fn publish(server: &Shared, by: &str, name: &str, body: axum::body::Bytes) -> Response {
    // Its archive is gone through, whatever it unpacks to: aside.
    let of = name.to_owned();
    let accepted = match crate::aside(move || npm::accept(&of, &body)).await {
        Ok(a) => a,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let _alone = server.publishing.lock().await;
    if server
        .inner
        .lock()
        .await
        .npm
        .iter()
        .any(|p| p.name == accepted.name && p.versions.contains_key(&accepted.version))
    {
        return error(
            StatusCode::CONFLICT,
            format!(
                "cannot publish over the previously published version {}@{}: a version is never replaced",
                accepted.name, accepted.version
            ),
        );
    }
    let kept = tarball_path(&accepted.name, &accepted.file);
    if let Err(e) = crate::keep_registry_file(server, &kept, accepted.tarball.clone()).await {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the tarball cannot be kept: {e}"),
        );
    }
    let mut inner = server.inner.lock().await;
    let at = match inner.npm.iter().position(|p| p.name == accepted.name) {
        Some(at) => at,
        None => {
            inner.npm.push(Package {
                name: accepted.name.clone(),
                ..Package::default()
            });
            inner.npm.len() - 1
        }
    };
    let before = inner.npm[at].clone();
    let package = &mut inner.npm[at];
    package
        .versions
        .insert(accepted.version.clone(), accepted.manifest);
    package.time.insert(accepted.version.clone(), now());
    package.by.insert(accepted.version.clone(), by.to_owned());
    package.dist_tags.extend(accepted.dist_tags);
    // The first version is the latest, whatever tag it came with.
    if !package.dist_tags.contains_key("latest") {
        package
            .dist_tags
            .insert("latest".into(), accepted.version.clone());
    }
    let changed = package.clone();
    if let Some(db) = &server.db
        && let Err(e) = db.save_npm_package(&changed).await
    {
        inner.npm[at] = before;
        let _ = server.registry_files.remove(&kept);
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    tracing::info!(
        "registry: npm {}@{} published by {by}",
        accepted.name,
        accepted.version
    );
    (StatusCode::CREATED, axum::Json(json!({ "ok": true }))).into_response()
}

/// Points `tag` at `version`, or removes it (never `latest`).
async fn set_tag(server: &Shared, name: &str, tag: &str, version: Option<String>) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(package) = inner.npm.iter_mut().find(|p| p.name == name) else {
        return error(StatusCode::NOT_FOUND, format!("no package {name} here"));
    };
    match &version {
        Some(v) if !package.versions.contains_key(v) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("{name} has no version {v}"),
            );
        }
        None if tag == "latest" => {
            return error(StatusCode::BAD_REQUEST, "the latest tag is never removed");
        }
        None if !package.dist_tags.contains_key(tag) => {
            return error(StatusCode::NOT_FOUND, format!("{name} has no tag {tag}"));
        }
        _ => {}
    }
    let before = package.clone();
    match version {
        Some(v) => {
            package.dist_tags.insert(tag.to_owned(), v);
        }
        None => {
            package.dist_tags.remove(tag);
        }
    }
    let changed = package.clone();
    if let Some(db) = &server.db
        && let Err(e) = db.save_npm_package(&changed).await
    {
        if let Some(p) = inner.npm.iter_mut().find(|p| p.name == name) {
            *p = before;
        }
        return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    axum::Json(&changed.dist_tags).into_response()
}

/// `GET /registry/npm/-/v1/search?text=…`: the latest version of each package whose
/// name or description has the text.
async fn search(server: &Shared, params: &Params) -> Response {
    let text = params.text.to_lowercase();
    let inner = server.inner.lock().await;
    let mut objects = Vec::new();
    for p in &inner.npm {
        let Some(version) = p.dist_tags.get("latest") else {
            continue;
        };
        let manifest = p.versions.get(version).cloned().unwrap_or(Value::Null);
        let description = manifest
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !p.name.contains(&text) && !description.to_lowercase().contains(&text) {
            continue;
        }
        let publisher = p.by.get(version).cloned().unwrap_or_default();
        objects.push(json!({
            "package": {
                "name": p.name,
                "version": version,
                "description": description,
                "keywords": manifest.get("keywords").cloned().unwrap_or(json!([])),
                "date": npm::iso(p.time.get(version).copied().unwrap_or(0)),
                "publisher": { "username": publisher },
                "maintainers": [{ "username": publisher }],
                "links": {},
            },
            "score": { "final": 1.0, "detail": { "quality": 1.0, "popularity": 1.0, "maintenance": 1.0 } },
            "searchScore": 1.0,
        }));
    }
    let total = objects.len();
    objects.truncate(params.size.unwrap_or(20).clamp(1, 250));
    axum::Json(json!({ "objects": objects, "total": total, "time": npm::iso(now()) }))
        .into_response()
}
