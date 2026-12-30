//! Pipelines started on purpose, at a branch or a tag of a repository, with the workflow
//! it has there and the values of its parameters: by somebody (`manual: true`), or by
//! another system with the secret of the webhooks (`webhook: true`).

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use runix_runner::credentials::GitCredential;
use runix_runner::protocol::{Source, Start, Submitted};
use runix_workflow::{Context, GitEvent};

use crate::hooks::{WORKFLOW, fetch_within, hash, workflow_at};
use crate::includes::Reader;
use crate::{Origin, Shared, access, idempotency, refuse};

/// How long Git may take to name the branches and the tags.
const NAMING: std::time::Duration = std::time::Duration::from_secs(30);

/// `POST /api/v1/pipelines/start`.
pub(crate) async fn start(
    State(server): State<Shared>,
    headers: HeaderMap,
    with_key: Option<Extension<idempotency::Asked>>,
    Json(request): Json<Start>,
) -> Response {
    let allowed =
        access::caller(&server, &headers).and_then(|who| access::within(&who, &request.repository));
    if let Err(refusal) = allowed {
        return refusal.into_response();
    }
    let asked = with_key.map(|k| k.0.0);
    let response = of(&server, request, GitEvent::Manual, asked).await;
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_default();
    let said = || serde_json::from_slice::<serde_json::Value>(&body).ok();
    let number = |said: &serde_json::Value, name: &str| said.get(name)?.as_u64();
    let mut answer = match parts.status {
        StatusCode::CREATED => {
            let Some((said, pipeline)) = said()
                .and_then(|s| Some((number(&s, "pipeline")?, s)))
                .map(|(id, s)| (s, id))
            else {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, "no pipeline").into_response();
            };
            let jobs = number(&said, "jobs").unwrap_or_default() as usize;
            Json(Submitted { pipeline, jobs }).into_response()
        }
        // Its workflow does not want it: for who asked, a refusal.
        StatusCode::OK => {
            let why = said().and_then(|s| s.get("skipped")?.as_str().map(str::to_owned));
            let why = why.unwrap_or_else(|| "it starts nothing".into());
            refuse(StatusCode::UNPROCESSABLE_ENTITY, why).into_response()
        }
        status => (status, body).into_response(),
    };
    answer.extensions_mut().extend(parts.extensions);
    answer
}

/// The pipeline `asked` for, as the webhook of a forge starts one.
pub(crate) async fn of(
    server: &Shared,
    asked: Start,
    event: GitEvent,
    name: Option<Arc<idempotency::Name>>,
) -> Response {
    let origin = Origin {
        asked: name,
        parameters: asked.parameters,
        ..Origin::default()
    };
    let (repository, reference) = (&asked.repository, asked.reference);
    at(server, repository, reference, event, origin).await
}

/// A pipeline of a repository, at a branch or a tag; its default branch otherwise.
pub(crate) async fn at(
    server: &Shared,
    repository: &str,
    reference: Option<String>,
    event: GitEvent,
    origin: Origin,
) -> Response {
    let credential = crate::hooks::credential_for(server, repository);
    let wanted = repository.to_owned();
    let found = tokio::task::spawn_blocking(move || {
        place(&wanted, reference.as_deref(), credential.as_ref())
    })
    .await;
    let (commit, reference) = match found {
        Ok(Ok(found)) => found,
        Ok(Err(why)) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, why).into_response(),
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let context = Context {
        branch: reference.strip_prefix("refs/heads/").map(str::to_owned),
        tag: reference.strip_prefix("refs/tags/").map(str::to_owned),
        event: Some(event.name().into()),
        languages: None,
    };
    crate::hooks::start(
        server,
        Source {
            repository: repository.to_owned(),
            revision: commit,
        },
        reference,
        event,
        context,
        None,
        origin,
    )
    .await
}

/// The workflow a repository has at a branch or a tag, its own files included.
pub(crate) async fn workflow(
    server: &Shared,
    repository: &str,
    reference: Option<&str>,
) -> Result<runix_workflow::Workflow, String> {
    let credential = crate::hooks::credential_for(server, repository);
    let reader = Reader::new(server, false);
    let (repository, reference) = (repository.to_owned(), reference.map(str::to_owned));
    let read = move || {
        let (revision, reference) = place(&repository, reference.as_deref(), credential.as_ref())?;
        let source = Source {
            repository,
            revision,
        };
        let (text, ..) = workflow_at(&source, &reference, credential.as_ref(), &reader)
            .map_err(|e| format!("cannot read {WORKFLOW} at {reference}: {e}"))?;
        let text = text.map_err(|problems| problems.join("\n"))?;
        runix_workflow::parse(&text).map_err(|e| e.problems().join("\n"))
    };
    (tokio::task::spawn_blocking(read).await).unwrap_or_else(|e| Err(e.to_string()))
}

/// The commit of a branch or of a tag, and its whole name: a tag first, as Git reads it;
/// the default branch when none is named.
fn place(
    repository: &str,
    name: Option<&str>,
    credential: Option<&GitCredential>,
) -> Result<(String, String), String> {
    if repository.is_empty() || repository.starts_with('-') {
        return Err("invalid repository".into());
    }
    let list = |wanted: &[&str]| -> Result<String, String> {
        let args = [&["ls-remote", "--symref", "--", repository], wanted].concat();
        let dir = std::env::temp_dir();
        fetch_within(Path::new(&dir), &args, credential, NAMING)
    };
    let at = |said: &str, wanted: &str| -> Option<String> {
        said.lines().find_map(|line| {
            let (commit, name) = line.split_once('\t')?;
            (name == wanted && hash(commit)).then(|| commit.to_owned())
        })
    };
    let Some(name) = name else {
        let said = list(&["HEAD"])?;
        let branch = said.lines().find_map(|line| {
            let (branch, name) = line.strip_prefix("ref: ")?.split_once('\t')?;
            (name == "HEAD").then(|| branch.to_owned())
        });
        return at(&said, "HEAD")
            .zip(branch)
            .ok_or_else(|| format!("{repository} has no default branch: name a branch or a tag"));
    };
    let whole = name.starts_with("refs/heads/") || name.starts_with("refs/tags/");
    let places = if whole {
        vec![name.to_owned()]
    } else {
        vec![format!("refs/tags/{name}"), format!("refs/heads/{name}")]
    };
    // An annotated tag is not the commit: what it points to is.
    let pointed: Vec<String> = places.iter().map(|p| format!("{p}^{{}}")).collect();
    let wanted: Vec<&str> = places.iter().chain(&pointed).map(String::as_str).collect();
    let said = list(&wanted)?;
    (places.iter().zip(&pointed))
        .find_map(|(place, pointed)| {
            let commit = at(&said, pointed).or_else(|| at(&said, place))?;
            Some((commit, place.clone()))
        })
        .ok_or_else(|| format!("no branch and no tag {name} in {repository}"))
}
