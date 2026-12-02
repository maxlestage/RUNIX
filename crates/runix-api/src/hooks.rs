//! Git webhooks: a push to the repository starts the pipeline it describes.
//!
//! `POST /api/v1/hooks/git` takes the webhooks of GitHub, and of Gitea and Forgejo,
//! which send the same `X-Hub-Signature-256` (HMAC-SHA256 of the body with the shared
//! secret) and the same push payload. A request without a valid signature is refused.
//!
//! For a push, the server reads `.runix/pipeline.yml` at the pushed commit, checks its
//! `trigger:` (branches, tags, changed paths) and, when the push starts it, creates the
//! pipeline; the agents then run it at that commit. A push that does not start it is
//! answered with the reason. In a monorepo, a job with `packages:` only runs when the
//! files of the push touch one of them, or what they depend on (when in doubt, it runs).
//!
//! For a pull request opened or updated, the pipeline runs at its head commit, from the
//! repository it comes from, when `pull_request:` accepts its target branch. A pull
//! request from a fork is code from outside: no secret is given to its jobs, and under
//! `runix server --isolate-forks` they run only in a container. A pull request closed
//! (merged or not) has its preview environments destroyed.

use std::path::Path;
use std::process::Command;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, KeyInit, Mac};
use runix_runner::protocol::Source;
use runix_workflow::{Context, GitEvent};
use serde::Deserialize;
use sha2::Sha256;

use crate::{Origin, Shared, refuse};

/// Where a repository keeps its workflow.
pub const WORKFLOW: &str = ".runix/pipeline.yml";

#[derive(Deserialize)]
struct Push {
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    before: String,
    after: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    created: bool,
    #[serde(default)]
    forced: bool,
    repository: Repository,
    #[serde(default)]
    commits: Vec<Commit>,
}

#[derive(Deserialize)]
struct Repository {
    clone_url: String,
    /// GitHub: where the statuses of a commit go (`…/statuses/{sha}`).
    #[serde(default)]
    statuses_url: Option<String>,
    /// The API address of the repository (Gitea, Forgejo: `…/api/v1/repos/…`).
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
struct Commit {
    #[serde(default)]
    added: Vec<String>,
    #[serde(default)]
    modified: Vec<String>,
    #[serde(default)]
    removed: Vec<String>,
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The body was signed with the secret.
pub(crate) fn signed(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(signature) = header
        .and_then(|h| h.strip_prefix("sha256="))
        .and_then(unhex)
    else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    // Compared in constant time.
    mac.verify_slice(&signature).is_ok()
}

fn answer(code: StatusCode, value: serde_json::Value) -> Response {
    (code, Json(value)).into_response()
}

pub(crate) async fn git(State(server): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(secret) = server.config.webhook_secret.as_deref() else {
        return refuse(
            StatusCode::NOT_FOUND,
            "webhooks are not enabled on this server",
        )
        .into_response();
    };
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok());
    if !signed(secret, &body, signature) {
        return refuse(StatusCode::UNAUTHORIZED, "invalid signature").into_response();
    }
    let event = headers
        .get("x-github-event")
        .or_else(|| headers.get("x-gitea-event"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match event {
        "ping" => answer(StatusCode::OK, serde_json::json!({ "pong": true })),
        "push" => push(&server, &body).await,
        "pull_request" => pull_request(&server, &body).await,
        other => answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": format!("`{other}` events are not handled yet") }),
        ),
    }
}

async fn push(server: &Shared, body: &[u8]) -> Response {
    let push: Push = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(e) => {
            return refuse(StatusCode::BAD_REQUEST, format!("not a push payload: {e}"))
                .into_response();
        }
    };
    if push.deleted {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": "the branch or tag was deleted" }),
        );
    }
    // What changed is known for an ordinary push to a branch; for a new branch, a forced
    // push or a tag, it is not, and every job runs.
    let mut changed: Option<Vec<String>> = None;
    let (event, context) = if let Some(branch) = push.reference.strip_prefix("refs/heads/") {
        let mut paths: Vec<String> = Vec::new();
        for commit in &push.commits {
            for path in commit
                .added
                .iter()
                .chain(&commit.modified)
                .chain(&commit.removed)
            {
                if !paths.contains(path) {
                    paths.push(path.clone());
                }
            }
        }
        let new_or_rewritten = push.created
            || push.forced
            || push.before.is_empty()
            || push.before.bytes().all(|b| b == b'0');
        if !new_or_rewritten && !push.commits.is_empty() {
            changed = Some(paths.clone());
        }
        (
            GitEvent::Push {
                branch: branch.to_owned(),
                paths,
            },
            Context {
                branch: Some(branch.to_owned()),
                tag: None,
                event: Some("push".into()),
            },
        )
    } else if let Some(tag) = push.reference.strip_prefix("refs/tags/") {
        (
            GitEvent::Tag {
                tag: tag.to_owned(),
            },
            Context {
                branch: None,
                tag: Some(tag.to_owned()),
                event: Some("tag".into()),
            },
        )
    } else {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": format!("unknown reference {}", push.reference) }),
        );
    };
    let origin = Origin {
        status_url: crate::forge::status_url(
            push.repository.statuses_url.as_deref(),
            push.repository.url.as_deref(),
            &push.after,
        ),
        ..Origin::default()
    };
    let source = Source {
        repository: push.repository.clone_url,
        revision: push.after,
    };
    start(
        server,
        source,
        push.reference,
        event,
        context,
        changed,
        origin,
    )
    .await
}

/// A pull request, as GitHub, Gitea and Forgejo send it.
#[derive(Deserialize)]
struct PullRequestEvent {
    action: String,
    pull_request: PullRequest,
    /// The repository it targets: where its statuses go.
    repository: Option<Repository>,
}

#[derive(Deserialize)]
struct PullRequest {
    number: u64,
    head: Side,
    base: Side,
    /// GitHub: where its comments go.
    #[serde(default)]
    comments_url: Option<String>,
}

#[derive(Deserialize)]
struct Side {
    #[serde(rename = "ref")]
    reference: String,
    sha: String,
    /// Absent when the fork it came from was deleted.
    #[serde(default)]
    repo: Option<SideRepository>,
}

#[derive(Deserialize)]
struct SideRepository {
    clone_url: String,
    full_name: String,
}

/// A pull request opened or updated: its pipeline runs at its head commit, from the
/// repository it comes from. From a fork, no secret is given to its jobs, and under
/// `--isolate-forks` they run only in a container.
async fn pull_request(server: &Shared, body: &[u8]) -> Response {
    let event: PullRequestEvent = match serde_json::from_slice(body) {
        Ok(e) => e,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("not a pull request payload: {e}"),
            )
            .into_response();
        }
    };
    if event.action == "closed" {
        let pr = event.pull_request;
        let Some(head) = pr.head.repo else {
            return answer(
                StatusCode::OK,
                serde_json::json!({ "ignored": "the repository of the pull request is gone" }),
            );
        };
        let mut inner = server.inner.lock().await;
        let teardowns = crate::deploys::close(&mut inner, pr.number, &head.clone_url);
        server.persist(&mut inner).await;
        return answer(
            StatusCode::OK,
            serde_json::json!({ "closed": pr.number, "teardowns": teardowns }),
        );
    }
    if !matches!(
        event.action.as_str(),
        "opened" | "reopened" | "synchronize" | "synchronized" | "ready_for_review"
    ) {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": format!("pull request {}", event.action) }),
        );
    }
    let pr = event.pull_request;
    let Some(head) = pr.head.repo else {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": "the repository of the pull request is gone" }),
        );
    };
    let fork = pr
        .base
        .repo
        .as_ref()
        .is_none_or(|base| base.full_name != head.full_name);
    let origin = Origin {
        pull_request: Some(pr.number),
        fork,
        isolated: fork && server.config.policy.isolate_forks,
        status_url: event.repository.as_ref().and_then(|r| {
            crate::forge::status_url(r.statuses_url.as_deref(), r.url.as_deref(), &pr.head.sha)
        }),
        comments_url: pr.comments_url.clone().or_else(|| {
            event
                .repository
                .as_ref()
                .and_then(|r| r.url.as_deref())
                .filter(|u| u.contains("/api/"))
                .map(|u| format!("{}/issues/{}/comments", u.trim_end_matches('/'), pr.number))
        }),
    };
    let context = Context {
        branch: Some(pr.head.reference.clone()),
        tag: None,
        event: Some("pull_request".into()),
    };
    let git_event = GitEvent::PullRequest {
        target: pr.base.reference,
        paths: Vec::new(),
    };
    let source = Source {
        repository: head.clone_url,
        revision: pr.head.sha,
    };
    start(
        server,
        source,
        format!("refs/heads/{}", pr.head.reference),
        git_event,
        context,
        None,
        origin,
    )
    .await
}

/// Reads the workflow at the commit and, when its trigger accepts the event, creates
/// the pipeline.
async fn start(
    server: &Shared,
    source: Source,
    reference: String,
    event: GitEvent,
    context: Context,
    changed: Option<Vec<String>>,
    origin: Origin,
) -> Response {
    // Git runs outside the async runtime, and outside the lock of the state.
    let fetched = {
        let source = source.clone();
        let reference = reference.clone();
        tokio::task::spawn_blocking(move || workflow_at(&source, &reference)).await
    };
    let (text, graph) = match fetched {
        Ok(Ok(found)) => found,
        Ok(Err(e)) => {
            return refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("cannot read {WORKFLOW} at {}: {e}", source.revision),
            )
            .into_response();
        }
        Err(e) => {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    };
    let workflow = match runix_workflow::parse(&text) {
        Ok(w) => w,
        Err(e) => {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, e.problems().join("\n"))
                .into_response();
        }
    };
    if let Err(reason) = runix_workflow::starts(workflow.trigger.as_ref(), &event) {
        return answer(StatusCode::OK, serde_json::json!({ "skipped": reason }));
    }
    // Monorepo: only the jobs whose packages the change touches (conservatively).
    let affected = match &graph {
        Ok(graph) => graph.affected(changed.as_deref()),
        Err(e) => runix_monorepo::Affected::everything(e.clone()),
    };
    let graph = graph.unwrap_or_default();
    let (id, jobs) = server
        .create_narrowed(
            &workflow,
            source,
            &context,
            Vec::new(),
            Some((&graph, &affected)),
            origin.clone(),
        )
        .await;
    // Pending, from now.
    if let Some(url) = &origin.status_url {
        let inner = server.inner.lock().await;
        if let Some(p) = inner.pipelines.iter().find(|p| p.id == id) {
            crate::forge::send(
                &server.config.forge,
                url,
                crate::forge::status_of(&server.config.forge, p),
            );
        }
    }
    answer(
        StatusCode::CREATED,
        serde_json::json!({
            "pipeline": id, "jobs": jobs, "affected": affected,
            "pull_request": origin.pull_request, "fork": origin.fork,
        }),
    )
}

/// The workflow file of the repository at the commit: fetched into a temporary
/// repository, read, then removed.
fn workflow_at(
    source: &Source,
    reference: &str,
) -> Result<(String, Result<runix_monorepo::Graph, String>), String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("runix-hook-{name}"));
    let result = read_at(&dir, source, reference);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        // Only the usual transports: never `ext::`, which runs commands.
        .args(["-c", "protocol.ext.allow=never"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

fn read_at(
    dir: &Path,
    source: &Source,
    reference: &str,
) -> Result<(String, Result<runix_monorepo::Graph, String>), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    run_git(dir, &["init", "--quiet"])?;
    let url = source.repository.as_str();
    if url.starts_with('-') {
        return Err("invalid repository".into());
    }
    let commit = source.revision.as_str();
    if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the commit is not a hash".into());
    }
    // By its hash; servers that only give named references get the reference, which
    // must then still be at that commit.
    if run_git(
        dir,
        &["fetch", "--quiet", "--depth", "1", "--", url, commit],
    )
    .is_err()
    {
        run_git(
            dir,
            &["fetch", "--quiet", "--depth", "1", "--", url, reference],
        )?;
        let head = run_git(dir, &["rev-parse", "FETCH_HEAD"])?;
        if head.trim() != commit {
            return Err(format!("{reference} has moved on from {commit}"));
        }
    }
    let workflow = run_git(dir, &["show", &format!("{commit}:{WORKFLOW}")])?;
    // The files of the commit, for the packages of the monorepo and their dependencies.
    let graph = run_git(dir, &["checkout", "--quiet", "--detach", commit])
        .and_then(|_| runix_monorepo::detect(dir));
    Ok((workflow, graph))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_is_checked() {
        let secret = "a-shared-secret";
        let body = br#"{"zen":"Keep it logically awesome."}"#;
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        let good: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(signed(secret, body, Some(&format!("sha256={good}"))));
        assert!(!signed(
            "another-secret",
            body,
            Some(&format!("sha256={good}"))
        ));
        assert!(!signed(secret, b"{}", Some(&format!("sha256={good}"))));
        assert!(!signed(secret, body, Some(&good)));
        assert!(!signed(secret, body, None));
        assert!(!signed(secret, body, Some("sha256=zz")));
    }
}
