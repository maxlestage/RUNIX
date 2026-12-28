//! The charts of the container registry as classic Helm repositories, under
//! `/registry/helm/`: what `helm push app-1.0.0.tgz oci://SERVER/charts` keeps is also in
//! the repository `SERVER/registry/helm/charts`, for `helm repo add` and for the tools that
//! read no other. Nothing is pushed here, nor kept twice.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_registry::helm::{self, Chart};
use runix_registry::oci;

use crate::Shared;

/// What the manifests of the container registry were found to be, by digest: a chart, or
/// something else. What a digest names never changes.
pub(crate) type Known = std::sync::Mutex<BTreeMap<String, Option<Arc<Chart>>>>;

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, format!("{}\n", message.into())).into_response()
}

fn unauthorized() -> Response {
    let mut response = error(
        StatusCode::UNAUTHORIZED,
        "a token of the server is needed: the password of helm repo add, with any user",
    );
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"RUNIX\""),
    );
    response
}

/// The chart of a manifest, if it is one.
async fn read(server: &Shared, digest: &str) -> std::io::Result<Option<Arc<Chart>>> {
    if let Ok(known) = server.charts.lock()
        && let Some(chart) = known.get(digest)
    {
        return Ok(chart.clone());
    }
    let blob = |digest: String| async move {
        let sha256 = crate::oci::hex_of(&digest).to_owned();
        crate::read_registry_file(server, crate::oci::blob_path(&digest), sha256).await
    };
    let chart = match helm::in_manifest(&blob(digest.to_owned()).await?) {
        Some(found) if oci::valid_digest(&found.config) => {
            let config = blob(found.config.clone()).await?;
            helm::chart(found, &config).map(Arc::new)
        }
        _ => None,
    };
    if let Ok(mut known) = server.charts.lock() {
        known.insert(digest.to_owned(), chart.clone());
    }
    Ok(chart)
}

/// The charts right under `folder` (`charts`, for `charts/app`), and when each was pushed:
/// the newest first.
async fn charts(server: &Shared, folder: &str) -> Vec<(Arc<Chart>, u64)> {
    let manifests: Vec<(String, u64)> = {
        let inner = server.inner.lock().await;
        if let Ok(mut known) = server.charts.lock() {
            known.retain(|digest, _| inner.images.iter().any(|i| i.digest == *digest));
        }
        (inner.images.iter())
            // One that no tag names any more was pushed again since.
            .filter(|i| i.media_type == oci::OCI_MANIFEST && !i.tags.is_empty())
            .filter(|i| i.repository.rsplit_once('/').map_or("", |(f, _)| f) == folder)
            .map(|i| (i.digest.clone(), i.at))
            .collect()
    };
    let mut charts = Vec::new();
    for (digest, at) in manifests {
        match read(server, &digest).await {
            Ok(Some(chart)) => charts.push((chart, at)),
            Ok(None) => {}
            // The others are not held by it.
            Err(e) => tracing::warn!("registry: the manifest {digest} cannot be read: {e}"),
        }
    }
    charts.sort_by(|(a, at), (b, bt)| bt.cmp(at).then_with(|| a.name.cmp(&b.name)));
    charts
}

/// `GET /registry/helm/{folder}/index.yaml`, `…/NAME-VERSION.tgz` and its `.prov`.
pub(crate) async fn any(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    if !crate::bearer(&headers).is_some_and(|t| server.identity(&t).is_some()) {
        return unauthorized();
    }
    let (folder, file) = path.rsplit_once('/').unwrap_or(("", &path));
    if !folder.is_empty() && !oci::valid_repository(folder) {
        return error(
            StatusCode::NOT_FOUND,
            format!("{folder} is not a repository"),
        );
    }
    let charts = charts(&server, folder).await;
    if file == "index.yaml" {
        let date = crate::guard::iso8601;
        let last = charts.first().map_or(0, |(_, at)| *at);
        let index = helm::index(charts.iter().map(|(c, at)| (&**c, date(*at))), date(last));
        return (
            [(header::CONTENT_TYPE, "application/yaml")],
            index.to_string(),
        )
            .into_response();
    }
    let archive = file.strip_suffix(".prov").unwrap_or(file);
    let blob = charts
        .iter()
        .find(|(c, _)| c.file_name() == archive)
        .and_then(|(c, _)| {
            if archive == file {
                Some(c.archive.0.clone())
            } else {
                c.provenance.clone()
            }
        });
    let Some(digest) = blob else {
        return error(StatusCode::NOT_FOUND, format!("{path} is not here"));
    };
    let sha256 = crate::oci::hex_of(&digest).to_owned();
    match crate::read_registry_file(&server, crate::oci::blob_path(&digest), sha256).await {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            Body::from(bytes),
        )
            .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{path} is missing: {e}"),
        ),
    }
}
