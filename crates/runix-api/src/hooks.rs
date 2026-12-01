//! Git webhooks: a push to the repository starts the pipeline it describes.
//!
//! `POST /api/v1/hooks/git` takes the webhooks of GitHub, and of Gitea and Forgejo,
//! which send the same `X-Hub-Signature-256` (HMAC-SHA256 of the body with the shared
//! secret) and the same push payload. A request without a valid signature is refused.
//!
//! For a push, the server reads `.runix/pipeline.yml` at the pushed commit, checks its
//! `trigger:` (branches, tags, changed paths) and, when the push starts it, creates the
//! pipeline; the agents then run it at that commit. A push that does not start it is
//! answered with the reason.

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

use crate::{Shared, refuse};

/// Where a repository keeps its workflow.
pub const WORKFLOW: &str = ".runix/pipeline.yml";

#[derive(Deserialize)]
struct Push {
    #[serde(rename = "ref")]
    reference: String,
    after: String,
    #[serde(default)]
    deleted: bool,
    repository: Repository,
    #[serde(default)]
    commits: Vec<Commit>,
}

#[derive(Deserialize)]
struct Repository {
    clone_url: String,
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
    let source = Source {
        repository: push.repository.clone_url,
        revision: push.after,
    };
    // Git runs outside the async runtime, and outside the lock of the state.
    let fetched = {
        let source = source.clone();
        let reference = push.reference.clone();
        tokio::task::spawn_blocking(move || workflow_at(&source, &reference)).await
    };
    let text = match fetched {
        Ok(Ok(text)) => text,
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
    let (id, jobs) = server.create(&workflow, source, &context, Vec::new()).await;
    answer(
        StatusCode::CREATED,
        serde_json::json!({ "pipeline": id, "jobs": jobs }),
    )
}

/// The workflow file of the repository at the commit: fetched into a temporary
/// repository, read, then removed.
fn workflow_at(source: &Source, reference: &str) -> Result<String, String> {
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

fn read_at(dir: &Path, source: &Source, reference: &str) -> Result<String, String> {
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
    run_git(dir, &["show", &format!("{commit}:{WORKFLOW}")])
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
