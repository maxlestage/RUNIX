//! Git webhooks: a push to the repository starts the pipeline it describes.
//!
//! `POST /api/v1/hooks/git` takes the webhooks of GitHub, and of Gitea and Forgejo,
//! which send the same `X-Hub-Signature-256` (HMAC-SHA256 of the body with the shared
//! secret) and the same push payload. It takes those of GitLab too, which send the
//! secret itself (`X-Gitlab-Token`) and their own payloads: pushes, tags and merge
//! requests; and those of Bitbucket Cloud, signed the same way (`X-Hub-Signature`),
//! whose pushes say no files: what changed is then read with Git. A request without a
//! valid signature, or token, is refused.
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
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, KeyInit, Mac};
use runix_executor::{End, again};
use runix_runner::credentials::GitCredential;
use runix_runner::protocol::Source;
use runix_workflow::{Context, GitEvent};
use serde::Deserialize;
use sha2::Sha256;

use crate::includes::{Reader, Whole};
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
    /// The commit the branch is at now.
    #[serde(default)]
    head_commit: Option<Commit>,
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
    /// Its default branch: the folders its other branches start from.
    #[serde(default)]
    default_branch: Option<String>,
}

#[derive(Default, Deserialize)]
struct Commit {
    #[serde(default)]
    id: String,
    #[serde(default)]
    message: String,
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

/// The token GitLab sent is the secret: compared in constant time, through their MACs.
pub(crate) fn same(secret: &str, token: Option<&str>) -> bool {
    let Some(token) = token else {
        return false;
    };
    let mac = |text: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(b"runix-gitlab-token").expect("any key fits");
        mac.update(text.as_bytes());
        mac
    };
    mac(secret)
        .verify_slice(&mac(token).finalize().into_bytes())
        .is_ok()
}

fn answer(code: StatusCode, value: serde_json::Value) -> Response {
    (code, Json(value)).into_response()
}

/// `POST /api/v1/hooks/git`: a delivery of a forge, counted by forge and answer for the
/// metrics and the health of the server.
pub(crate) async fn git(State(server): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let forge = if headers.contains_key("x-gitlab-event") {
        "gitlab"
    } else if headers.contains_key("x-event-key") {
        "bitbucket"
    } else if headers.contains_key("x-runix-event") {
        "system"
    } else if headers.contains_key("x-gitea-event") {
        "gitea"
    } else {
        "github"
    };
    let response = deliver(&server, headers, body).await;
    if let Ok(mut m) = server.metrics.lock() {
        m.webhook(forge, response.status().as_u16());
    }
    response
}

/// What a forge delivers, known by what it says of it: sent again (it had no answer in
/// time, or someone asked it to), it starts nothing a second time. A pipeline keeps the
/// delivery it comes from, written with it.
struct Delivery {
    forge: &'static str,
    id: String,
    /// It may have been received before.
    again: bool,
}

impl Delivery {
    /// The names they are kept under. No token has such a name.
    const FORGES: [&str; 3] = ["(github)", "(gitlab)", "(bitbucket)"];
    /// Another system, that asks for a pipeline.
    const SYSTEM: &str = "(system)";

    fn of(headers: &HeaderMap, body: &[u8]) -> Option<Delivery> {
        let get = |name: &str| {
            let value = headers.get(name)?.to_str().ok()?;
            (1..=255).contains(&value.len()).then(|| value.to_owned())
        };
        let (forge, id, again) = if headers.contains_key("x-gitlab-event") {
            let id = get("webhook-id").or_else(|| get("idempotency-key"))?;
            (Self::FORGES[1], id, true)
        } else if headers.contains_key("x-event-key") {
            // It does not say that the name of a delivery stays: it counts how often it
            // sends one, the same each time.
            let again = get("x-attempt-number").is_some_and(|n| n != "1");
            (
                Self::FORGES[2],
                runix_artifacts::sha256_of_bytes(body),
                again,
            )
        } else if headers.contains_key("x-runix-event") {
            (Self::SYSTEM, get("x-runix-delivery")?, true)
        } else {
            let id = get("x-github-delivery").or_else(|| get("x-gitea-delivery"))?;
            (Self::FORGES[0], id, true)
        };
        Some(Delivery { forge, id, again })
    }

    /// A push, or a pull request, nothing told of.
    fn missed(place: &str, hash: &str) -> Delivery {
        Delivery {
            forge: "(missed)",
            id: format!("{place} {hash}"),
            again: true,
        }
    }

    /// The end of a branch, that was at `hash`.
    fn end(hash: &str) -> String {
        format!("gone {hash}")
    }

    /// What names, in a pipeline, that delivery and the branch or the tag it tells of.
    fn name(&self, reference: &str) -> crate::idempotency::Name {
        (self.forge.to_owned(), format!("{} {reference}", self.id))
    }
}

/// The pipeline this delivery started for that branch or tag, when it was received before;
/// or, for a push, the end of a branch or a pull request (`it`: its place and its commit), the one the server
/// started when it saw that nothing had told of it ([`crate::missed`]).
async fn received(
    server: &Shared,
    delivery: Option<&Delivery>,
    reference: &str,
    it: Option<(&str, &str)>,
) -> Option<Response> {
    let sent = delivery.filter(|d| d.again).map(|d| d.name(reference));
    let seen = it.map(|(place, hash)| Delivery::missed(place, hash).name(reference));
    let (id, jobs, same) = (server.inner.lock().await.pipelines.iter().rev())
        .find(|p| {
            // A pull request closed since, then opened again, is another matter.
            (p.asked.as_deref())
                .is_some_and(|a| sent.as_ref() == Some(a) || (seen.as_ref() == Some(a) && !p.over))
        })
        .map(|p| (p.id, p.jobs.len(), p.asked.as_deref() == sent.as_ref()))?;
    // So is a branch that went elsewhere since, then back there: restored, then deleted
    // again. The server knows where it was last told to be.
    if let (false, Some((place, hash)), Some(db)) = (same, it, &server.db)
        && (reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/"))
        && let Ok(heads) = db.heads(place).await
    {
        let there = (!hash.starts_with(&Delivery::end(""))).then_some(hash);
        if heads.get(reference).map(String::as_str) != there {
            return None;
        }
    }
    tracing::info!("a delivery for {reference} received again: pipeline {id} is that of it");
    let mut response = answer(
        StatusCode::OK,
        serde_json::json!({ "pipeline": id, "jobs": jobs, "received": "before" }),
    );
    response.headers_mut().insert(
        crate::idempotency::REPLAYED,
        axum::http::HeaderValue::from_static("true"),
    );
    Some(response)
}

/// A delivery, and its turn: sent again while it is still answered, it waits for it.
async fn turn(
    server: &Shared,
    headers: &HeaderMap,
    body: &[u8],
) -> (Option<Delivery>, Option<crate::idempotency::Held>) {
    let Some(delivery) = Delivery::of(headers, body) else {
        return (None, None);
    };
    let held = crate::idempotency::turn(server, &delivery.name("")).await;
    (Some(delivery), held)
}

async fn deliver(server: &Shared, headers: HeaderMap, body: Bytes) -> Response {
    let server = server.clone();
    let Some(secret) = server.config.webhook_secret.as_deref() else {
        return refuse(
            StatusCode::NOT_FOUND,
            "webhooks are not enabled on this server",
        )
        .into_response();
    };
    if let Some(event) = headers.get("x-gitlab-event") {
        let token = headers.get("x-gitlab-token").and_then(|v| v.to_str().ok());
        if !same(secret, token) {
            return refuse(StatusCode::UNAUTHORIZED, "invalid token").into_response();
        }
        let (delivery, _held) = turn(&server, &headers, &body).await;
        let delivery = delivery.as_ref();
        return match event.to_str().unwrap_or("") {
            "Push Hook" | "Tag Push Hook" => gitlab_push(&server, &body, delivery).await,
            "Merge Request Hook" => gitlab_merge_request(&server, &body, delivery).await,
            "Release Hook" => gitlab_release(&server, &body, delivery).await,
            other => answer(
                StatusCode::OK,
                serde_json::json!({ "ignored": format!("`{other}` events are not handled yet") }),
            ),
        };
    }
    if let Some(event) = headers.get("x-event-key") {
        let signature = headers.get("x-hub-signature").and_then(|v| v.to_str().ok());
        if !signed(secret, &body, signature) {
            return refuse(StatusCode::UNAUTHORIZED, "invalid signature").into_response();
        }
        let (delivery, _held) = turn(&server, &headers, &body).await;
        let delivery = delivery.as_ref();
        return match event.to_str().unwrap_or("") {
            "diagnostics:ping" => answer(StatusCode::OK, serde_json::json!({ "pong": true })),
            "repo:push" => bitbucket_push(&server, &body, delivery).await,
            "pullrequest:created"
            | "pullrequest:updated"
            | "pullrequest:fulfilled"
            | "pullrequest:rejected" => {
                let closed = !event.as_bytes().ends_with(b"created")
                    && !event.as_bytes().ends_with(b"updated");
                bitbucket_pull_request(&server, &body, closed, delivery).await
            }
            other => answer(
                StatusCode::OK,
                serde_json::json!({ "ignored": format!("`{other}` events are not handled yet") }),
            ),
        };
    }
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok());
    if !signed(secret, &body, signature) {
        return refuse(StatusCode::UNAUTHORIZED, "invalid signature").into_response();
    }
    let event = headers
        .get("x-runix-event")
        .or_else(|| headers.get("x-github-event"))
        .or_else(|| headers.get("x-gitea-event"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (delivery, _held) = turn(&server, &headers, &body).await;
    let delivery = delivery.as_ref();
    match event {
        "ping" => answer(StatusCode::OK, serde_json::json!({ "pong": true })),
        "push" => push(&server, &body, delivery).await,
        "pull_request" => pull_request(&server, &body, delivery).await,
        "release" => release(&server, &body, delivery).await,
        "start" if headers.contains_key("x-runix-event") => system(&server, &body, delivery).await,
        other => answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": format!("`{other}` events are not handled yet") }),
        ),
    }
}

/// A push, whichever forge told it.
struct Pushed {
    reference: String,
    before: String,
    after: String,
    deleted: bool,
    /// A new branch, or a forced push: what changed is not known.
    rewritten: bool,
    clone_url: String,
    commits: Vec<Commit>,
    /// All its commits are in `commits` (GitLab sends the first 20).
    complete: bool,
    /// Its commits say no files (Bitbucket): what changed is read with Git.
    diff: bool,
    status_url: Option<String>,
    /// The message of the commit it is at, when the forge says it.
    message: Option<String>,
    /// The default branch of the repository, when the forge says it.
    default_branch: Option<String>,
}

/// The message of the commit `after`, among those of a push (the last one otherwise).
fn message_of(commits: &[Commit], after: &str) -> Option<String> {
    commits
        .iter()
        .find(|c| c.id == after)
        .or(commits.last())
        .map(|c| c.message.clone())
}

async fn push(server: &Shared, body: &[u8], delivery: Option<&Delivery>) -> Response {
    let push: Push = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(e) => {
            return refuse(StatusCode::BAD_REQUEST, format!("not a push payload: {e}"))
                .into_response();
        }
    };
    let status_url = crate::forge::status_url(
        push.repository.statuses_url.as_deref(),
        push.repository.url.as_deref(),
        &push.after,
    );
    let message = push
        .head_commit
        .as_ref()
        .map(|c| c.message.clone())
        .or_else(|| message_of(&push.commits, &push.after));
    pushed(
        server,
        delivery,
        Pushed {
            reference: push.reference,
            before: push.before,
            after: push.after,
            deleted: push.deleted,
            rewritten: push.created || push.forced,
            clone_url: push.repository.clone_url,
            default_branch: push.repository.default_branch,
            commits: push.commits,
            complete: true,
            diff: false,
            status_url,
            message,
        },
    )
    .await
}

fn zeros(sha: &str) -> bool {
    sha.is_empty() || sha.bytes().all(|b| b == b'0')
}

/// A push the webhook told; where its branch or its tag is now is kept with it.
async fn pushed(server: &Shared, delivery: Option<&Delivery>, push: Pushed) -> Response {
    let (repository, reference) = (push.clone_url.clone(), push.reference.clone());
    let hash = (!push.deleted).then(|| push.after.clone());
    let about = crate::missed::About {
        status_url: (push.status_url.as_ref()).map(|url| url.replace(&push.after, "{sha}")),
        default_branch: push.default_branch.clone(),
    };
    let response = begin(server, delivery, push).await;
    // One that has to be sent again is not told yet.
    if !repository.is_empty() && !response.status().is_server_error() {
        crate::missed::told(server, &repository, &reference, hash.as_deref(), &about).await;
    }
    response
}

/// A push nothing told of: taken as its webhook would have been, unless a pipeline of the
/// webhook is there (the server was killed before it noted it).
pub(crate) async fn missed(
    server: &Shared,
    repository: &str,
    about: &crate::missed::About,
    moved: &crate::missed::Moved,
) {
    let (branch, tag) = (
        moved.reference.strip_prefix("refs/heads/"),
        moved.reference.strip_prefix("refs/tags/"),
    );
    let there = (server.inner.lock().await.pipelines.iter()).any(|p| {
        (p.asked.as_ref()).is_some_and(|a| Delivery::FORGES.contains(&a.0.as_str()))
            && p.source.repository == repository
            && moved.at.is(&p.source.revision)
            && p.branch.as_deref() == branch
            && p.tag.as_deref() == tag
    });
    if there {
        return;
    }
    let hash = &moved.at.hash;
    let credential = credential_for(server, repository);
    let source = (repository.to_owned(), hash.clone());
    // A new branch has nothing before it: what it changes is what the default one has not.
    let new = (moved.before.is_none() && branch.is_some())
        .then_some(about.default_branch.as_ref())
        .flatten();
    let base = match (new, &server.db) {
        (Some(name), Some(db)) => (db.heads(repository).await.ok())
            .and_then(|mut heads| heads.remove(&format!("refs/heads/{name}"))),
        _ => None,
    };
    // What the forge would have said: the files, and what `[skip ci]` is looked for in.
    let (message, modified) = tokio::task::spawn_blocking(move || {
        let (repository, hash, credential) = (&source.0, &source.1, credential.as_ref());
        let paths = base
            .and_then(|base| changed_between(repository, &base, hash, credential).ok())
            .unwrap_or_default();
        (message_at(repository, hash, credential).ok(), paths)
    })
    .await
    .unwrap_or_default();
    let response = begin(
        server,
        Some(&Delivery::missed(repository, hash)),
        Pushed {
            reference: moved.reference.clone(),
            before: moved.before.clone().unwrap_or_default(),
            after: hash.clone(),
            deleted: false,
            rewritten: false,
            clone_url: repository.to_owned(),
            commits: vec![Commit {
                modified,
                ..Commit::default()
            }],
            complete: false,
            diff: moved.before.is_some(),
            status_url: (about.status_url.as_ref()).map(|url| url.replace("{sha}", hash)),
            message,
            default_branch: about.default_branch.clone(),
        },
    )
    .await;
    let (pipeline, said) = crate::cron::made(response).await;
    tracing::info!(
        "{} of {repository} was pushed while no server ran: {}",
        moved.reference,
        match (&pipeline, &said) {
            (Some(id), _) => format!("pipeline {id}"),
            (None, why) => format!("no pipeline: {}", why.as_deref().unwrap_or_default()),
        }
    );
    crate::cron::record(
        server,
        "missed push",
        repository,
        &moved.reference,
        pipeline,
    )
    .await;
}

/// The end of a branch nothing told of, that was at `was`: taken as its webhook would have
/// been.
pub(crate) async fn missed_end(
    server: &Shared,
    repository: &str,
    about: &crate::missed::About,
    reference: &str,
    was: &str,
) {
    let delivery = Delivery::missed(repository, &Delivery::end(was));
    let push = Pushed {
        reference: reference.to_owned(),
        before: was.to_owned(),
        after: String::new(),
        deleted: true,
        rewritten: false,
        clone_url: repository.to_owned(),
        commits: Vec::new(),
        complete: false,
        diff: false,
        status_url: None,
        message: None,
        default_branch: about.default_branch.clone(),
    };
    let response = begin(server, Some(&delivery), push).await;
    let (pipeline, said) = crate::cron::made(response).await;
    tracing::info!(
        "{reference} of {repository} was deleted while no server ran: {}",
        match (&pipeline, &said) {
            (Some(id), _) => format!("pipeline {id}"),
            (None, why) => format!("no pipeline: {}", why.as_deref().unwrap_or_default()),
        }
    );
    crate::cron::record(server, "missed deletion", repository, reference, pipeline).await;
}

/// The message of a commit of a repository.
fn message_at(
    repository: &str,
    hash: &str,
    credential: Option<&GitCredential>,
) -> Result<String, String> {
    scratch(|dir| {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        run_git(dir, &["init", "--quiet"])?;
        let args = ["fetch", "--quiet", "--depth", "1", "--", repository, hash];
        fetch(dir, &args, credential)?;
        run_git(dir, &["log", "-1", "--format=%B", "FETCH_HEAD"])
    })
}

/// The pipeline a push starts, or why it starts none.
async fn begin(server: &Shared, delivery: Option<&Delivery>, push: Pushed) -> Response {
    let queued = (push.reference.strip_prefix("refs/heads/"))
        .and_then(runix_workflow::trigger::queued_for)
        .map(str::to_owned);
    if push.deleted {
        // A merge queue makes and removes its own at each turn.
        return match push.reference.strip_prefix("refs/heads/") {
            Some(branch) if queued.is_none() => ended(server, delivery, &push, branch).await,
            _ => answer(
                StatusCode::OK,
                serde_json::json!({ "ignored": if queued.is_some() {
                    "the branch of a merge queue was deleted"
                } else {
                    "the tag was deleted"
                } }),
            ),
        };
    }
    // `[skip ci]` and its kin in the message of the commit pushed: no pipeline, and why. A
    // merge queue would wait for its check in vain.
    if let Some(why) = push
        .message
        .as_deref()
        .filter(|_| queued.is_none())
        .and_then(runix_workflow::trigger::skipped_by)
    {
        tracing::info!(
            "no pipeline for {} at {}: {why}",
            push.reference,
            push.after
        );
        return answer(
            StatusCode::OK,
            serde_json::json!({
                "skipped": why,
                "reference": push.reference,
                "commit": push.after,
            }),
        );
    }
    let pushed = Some((push.clone_url.as_str(), push.after.as_str()));
    if let Some(response) = received(server, delivery, &push.reference, pushed).await {
        return response;
    }
    // What changed is known for an ordinary push to a branch; for a new branch, a forced
    // push or a tag, it is not, and every job runs.
    let mut changed: Option<Vec<String>> = None;
    let branch = push.reference.strip_prefix("refs/heads/");
    let (event, context) = if let (Some(branch), Some(target)) = (branch, &queued) {
        (
            GitEvent::MergeGroup {
                branch: branch.to_owned(),
                target: target.clone(),
            },
            Context {
                branch: Some(branch.to_owned()),
                tag: None,
                event: Some("merge_group".into()),
                languages: None,
            },
        )
    } else if let Some(branch) = branch {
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
        let new_or_rewritten = push.rewritten || zeros(&push.before);
        if push.diff {
            // Read with Git, from the commit before to the one after; unknown when that
            // fails, or for a new or rewritten branch.
            if !new_or_rewritten {
                let (repository, before, after) = (
                    push.clone_url.clone(),
                    push.before.clone(),
                    push.after.clone(),
                );
                let credential = credential_for(server, &repository);
                if let Ok(Ok(found)) = tokio::task::spawn_blocking(move || {
                    changed_between(&repository, &before, &after, credential.as_ref())
                })
                .await
                {
                    paths = found;
                    changed = Some(paths.clone());
                }
            }
        } else if !new_or_rewritten && push.complete && !push.commits.is_empty() {
            changed = Some(paths.clone());
        }
        (
            GitEvent::Push {
                branch: branch.to_owned(),
                paths,
                created: zeros(&push.before),
            },
            Context {
                branch: Some(branch.to_owned()),
                tag: None,
                event: Some("push".into()),
                languages: None,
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
                languages: None,
            },
        )
    } else {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": format!("unknown reference {}", push.reference) }),
        );
    };
    let origin = Origin {
        asked: delivery.map(|d| Arc::new(d.name(&push.reference))),
        status_url: push.status_url,
        fallback: queued.or(push.default_branch),
        ..Origin::default()
    };
    let source = Source {
        repository: push.clone_url,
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

/// The pipeline the end of a branch starts (`branch_deleted:`): the branch is no more, so
/// the workflow, and the commit it runs at, are those of the default branch.
async fn ended(
    server: &Shared,
    delivery: Option<&Delivery>,
    push: &Pushed,
    branch: &str,
) -> Response {
    let end = Delivery::end(&push.before);
    let it = (!zeros(&push.before)).then_some((push.clone_url.as_str(), end.as_str()));
    if let Some(response) = received(server, delivery, &push.reference, it).await {
        return response;
    }
    let origin = Origin {
        asked: delivery.map(|d| Arc::new(d.name(&push.reference))),
        ..Origin::default()
    };
    let event = GitEvent::BranchDeleted {
        branch: branch.to_owned(),
    };
    crate::starts::at(server, &push.clone_url, None, event, origin).await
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
pub(crate) struct PullRequest {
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
async fn pull_request(server: &Shared, body: &[u8], delivery: Option<&Delivery>) -> Response {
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
    let action = match event.action.as_str() {
        "closed" => Proposal::Closed,
        "opened" | "reopened" | "synchronize" | "synchronized" | "ready_for_review" => {
            Proposal::Changed
        }
        other => Proposal::Ignored(format!("pull request {other}")),
    };
    let pr = event.pull_request;
    if pr.head.repo.is_none() {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": "the repository of the pull request is gone" }),
        );
    }
    let (repository, api, status) = match &event.repository {
        Some(r) => (
            r.clone_url.as_str(),
            r.url.as_deref().filter(|u| u.contains("/api/")),
            crate::forge::status_url(r.statuses_url.as_deref(), r.url.as_deref(), "{sha}"),
        ),
        None => ("", None, None),
    };
    let mut pr = pr.proposed(repository, api, status.as_deref());
    pr.action = action;
    proposed(server, delivery, pr).await
}

impl PullRequest {
    /// As every forge tells one: to `repository`, whose API is at `api` and which takes the
    /// status of a commit at `status`. It comes from nowhere when its repository is gone.
    pub(crate) fn proposed(
        self,
        repository: &str,
        api: Option<&str>,
        status: Option<&str>,
    ) -> Proposed {
        let (head, base) = (self.head.repo, self.base.repo);
        let fork = match (&head, &base) {
            (Some(head), Some(base)) => base.full_name != head.full_name,
            _ => true,
        };
        let clone_url = head.map(|h| h.clone_url).unwrap_or_default();
        Proposed {
            action: Proposal::Changed,
            number: self.number,
            status_url: status.map(|url| url.replace("{sha}", &self.head.sha)),
            comments_url: self.comments_url.or_else(|| {
                let api = api?.trim_end_matches('/');
                Some(format!("{api}/issues/{}/comments", self.number))
            }),
            head_reference: self.head.reference,
            head_sha: self.head.sha,
            target_url: base
                .map(|r| r.clone_url)
                .or_else(|| Some(repository.to_owned()).filter(|r| !r.is_empty()))
                .unwrap_or_else(|| clone_url.clone()),
            clone_url,
            target: self.base.reference,
            fork,
        }
    }
}

/// What happened to a pull (or merge) request.
pub(crate) enum Proposal {
    /// Opened, reopened, or new commits: its pipeline runs.
    Changed,
    /// Closed, merged or not: its preview environments go.
    Closed,
    Ignored(String),
}

/// A pull request, or a merge request, whichever forge told it.
pub(crate) struct Proposed {
    action: Proposal,
    pub(crate) number: u64,
    head_reference: String,
    pub(crate) head_sha: String,
    /// The repository it comes from.
    pub(crate) clone_url: String,
    /// The repository it targets (the same, unless it comes from a fork).
    target_url: String,
    /// The branch it targets.
    target: String,
    pub(crate) fork: bool,
    status_url: Option<String>,
    pub(crate) comments_url: Option<String>,
}

/// The previews of a closed pull request go: the teardowns started.
pub(crate) async fn close(server: &Shared, number: u64, repository: &str) -> Vec<u64> {
    let mut inner = server.inner.lock().await;
    let (teardowns, still) = crate::deploys::close(&mut inner, number, repository);
    server.persist(&mut inner).await;
    if let Some(db) = &server.db {
        for p in inner.pipelines.iter().filter(|p| still.contains(&p.id)) {
            if let Err(e) = db.set_pull_request(p.id, p.proposal_row().as_ref()).await {
                tracing::warn!(
                    "pipeline {}: its pull request is closed, not noted: {e}",
                    p.id
                );
            }
        }
    }
    teardowns
}

/// A pull request the webhook told; where it is now is kept.
async fn proposed(server: &Shared, delivery: Option<&Delivery>, pr: Proposed) -> Response {
    let open = match pr.action {
        Proposal::Ignored(_) => return propose(server, delivery, pr).await,
        Proposal::Changed => true,
        Proposal::Closed => false,
    };
    let about = crate::missed::About {
        status_url: (pr.status_url.as_ref()).map(|url| url.replace(&pr.head_sha, "{sha}")),
        default_branch: None,
    };
    let (repository, number) = (pr.target_url.clone(), pr.number);
    let (source, hash) = (pr.clone_url.clone(), pr.head_sha.clone());
    let response = propose(server, delivery, pr).await;
    // One that has to be sent again is not told yet.
    if !repository.is_empty() && !response.status().is_server_error() {
        let at = open.then_some((source.as_str(), hash.as_str()));
        crate::proposals::told(server, &repository, &about, number, at).await;
    }
    response
}

/// A pull request nothing told of: taken as its webhook would have been, unless a pipeline
/// of the webhook is there (the server was killed before it noted it).
pub(crate) async fn missed_proposal(server: &Shared, pr: Proposed) {
    let there = (server.inner.lock().await.pipelines.iter()).any(|p| {
        (p.asked.as_ref()).is_some_and(|a| Delivery::FORGES.contains(&a.0.as_str()))
            && p.pull_request == Some(pr.number)
            && p.source.repository == pr.clone_url
            && p.source.revision.starts_with(&pr.head_sha)
            && !p.over
    });
    if there {
        return;
    }
    let (name, repository) = (format!("pull request {}", pr.number), pr.target_url.clone());
    let delivery = Delivery::missed(&pr.place(), &pr.head_sha);
    let (pipeline, said) = crate::cron::made(propose(server, Some(&delivery), pr).await).await;
    tracing::info!(
        "{name} of {repository} changed while no server ran: {}",
        match (&pipeline, &said) {
            (Some(id), _) => format!("pipeline {id}"),
            (None, why) => format!("no pipeline: {}", why.as_deref().unwrap_or_default()),
        }
    );
    crate::cron::record(server, "missed pull request", &repository, &name, pipeline).await;
}

impl Proposed {
    /// What names it among those of every repository.
    fn place(&self) -> String {
        format!("{} {}", self.target_url, self.number)
    }
}

async fn propose(server: &Shared, delivery: Option<&Delivery>, pr: Proposed) -> Response {
    match pr.action {
        Proposal::Ignored(why) => {
            return answer(StatusCode::OK, serde_json::json!({ "ignored": why }));
        }
        Proposal::Closed => {
            let teardowns = close(server, pr.number, &pr.clone_url).await;
            return answer(
                StatusCode::OK,
                serde_json::json!({ "closed": pr.number, "teardowns": teardowns }),
            );
        }
        Proposal::Changed => {}
    }
    let place = pr.place();
    let it = Some((place.as_str(), pr.head_sha.as_str()));
    if let Some(response) = received(server, delivery, &pr.head_reference, it).await {
        return response;
    }
    // What it changes since it left the branch it targets; unknown when Git cannot
    // tell, and then every path and every package counts as touched.
    let changes = {
        let head_credential = credential_for(server, &pr.clone_url);
        let target_credential = credential_for(server, &pr.target_url);
        let number = pr.number;
        let (target_url, target, head_url, head_reference, head) = (
            pr.target_url.clone(),
            pr.target.clone(),
            pr.clone_url.clone(),
            pr.head_reference.clone(),
            pr.head_sha.clone(),
        );
        let read = tokio::task::spawn_blocking(move || {
            scratch(|dir| {
                crate::changes::read(
                    dir,
                    &crate::changes::Sides {
                        target_url: &target_url,
                        target: &target,
                        target_credential: target_credential.as_ref(),
                        head_url: &head_url,
                        head_reference: &head_reference,
                        head: &head,
                        head_credential: head_credential.as_ref(),
                        number,
                    },
                )
            })
        })
        .await;
        match read {
            Ok(Ok(changes)) => Some(changes),
            Ok(Err(e)) => {
                tracing::warn!(
                    "the changes of pull request {} are not known: {e}",
                    pr.number
                );
                None
            }
            Err(e) => {
                tracing::warn!("the changes of pull request {}: {e}", pr.number);
                None
            }
        }
    };
    let paths = changes.as_ref().map(crate::changes::Changes::paths);
    let origin = Origin {
        asked: delivery.map(|d| Arc::new(d.name(&pr.head_reference))),
        pull_request: Some(pr.number),
        target: Some(pr.target_url.clone())
            .filter(|url| pr.fork && !url.is_empty() && *url != pr.clone_url),
        fallback: Some(pr.target.clone()),
        fork: pr.fork,
        isolated: pr.fork && server.rules().isolate_forks,
        held: pr.fork && server.rules().approve_forks,
        network: server
            .config
            .policy
            .fork_network
            .filter(|_| pr.fork)
            .map(|network| (network, server.config.policy.fork_hosts.clone())),
        // GitLab looks for the branches of the project that have the commit, and refuses the
        // status when none does: that of a fork is on none.
        status_url: pr
            .status_url
            .map(|url| match pr.fork && crate::forge::gitlab(&url) {
                true => format!("{url}?ref=refs/merge-requests/{}/head", pr.number),
                false => url,
            }),
        comments_url: pr.comments_url,
        workflow: None,
        changes,
        // Read at the commit, by `start`.
        proven: None,
        parameters: Default::default(),
        upstream: None,
    };
    let context = Context {
        branch: Some(pr.head_reference.clone()),
        tag: None,
        event: Some("pull_request".into()),
        languages: None,
    };
    let git_event = GitEvent::PullRequest {
        target: pr.target,
        paths: paths.clone(),
    };
    let source = Source {
        repository: pr.clone_url,
        revision: pr.head_sha,
    };
    start(
        server,
        source,
        format!("refs/heads/{}", pr.head_reference),
        git_event,
        context,
        paths,
        origin,
    )
    .await
}

/// A repository of Bitbucket, as its webhooks describe it.
#[derive(Deserialize)]
struct BitbucketRepository {
    full_name: String,
    links: BitbucketLinks,
}

#[derive(Deserialize)]
struct BitbucketLinks {
    html: BitbucketLink,
    /// Its API address (`https://api.bitbucket.org/2.0/repositories/acme/app`).
    #[serde(rename = "self")]
    api: Option<BitbucketLink>,
}

#[derive(Deserialize)]
struct BitbucketLink {
    href: String,
}

impl BitbucketRepository {
    /// What Git clones: the address of the repository.
    fn clone_url(&self) -> String {
        self.links.html.href.clone()
    }

    fn api(&self) -> Option<&str> {
        self.links
            .api
            .as_ref()
            .map(|l| l.href.trim_end_matches('/'))
            .filter(|u| u.contains("/2.0/repositories/"))
    }
}

#[derive(Deserialize)]
struct BitbucketPushEvent {
    push: BitbucketPush,
    repository: BitbucketRepository,
}

#[derive(Deserialize)]
struct BitbucketPush {
    #[serde(default)]
    changes: Vec<BitbucketChange>,
}

#[derive(Deserialize)]
struct BitbucketChange {
    /// Absent when the branch or tag was deleted.
    new: Option<BitbucketReference>,
    /// Absent when it was created.
    old: Option<BitbucketReference>,
    #[serde(default)]
    forced: bool,
}

#[derive(Deserialize)]
struct BitbucketReference {
    #[serde(rename = "type")]
    kind: String,
    name: String,
    target: BitbucketTarget,
}

impl BitbucketReference {
    fn whole(&self) -> String {
        match self.kind.as_str() {
            "tag" => format!("refs/tags/{}", self.name),
            _ => format!("refs/heads/{}", self.name),
        }
    }
}

#[derive(Deserialize)]
struct BitbucketTarget {
    hash: String,
    #[serde(default)]
    message: Option<String>,
}

/// A push, as Bitbucket tells it: one change per branch or tag, each started on its
/// own; what changed is read with Git.
async fn bitbucket_push(server: &Shared, body: &[u8], delivery: Option<&Delivery>) -> Response {
    let event: BitbucketPushEvent = match serde_json::from_slice(body) {
        Ok(e) => e,
        Err(e) => {
            return refuse(StatusCode::BAD_REQUEST, format!("not a push payload: {e}"))
                .into_response();
        }
    };
    let mut answers = Vec::new();
    let mut created = false;
    let mut failed = None;
    for change in event.push.changes {
        let pushed_one = match change.new {
            None => Pushed {
                reference: (change.old.as_ref()).map_or(String::new(), BitbucketReference::whole),
                before: (change.old.as_ref())
                    .map(|o| o.target.hash.clone())
                    .unwrap_or_default(),
                after: String::new(),
                deleted: true,
                rewritten: false,
                clone_url: event.repository.clone_url(),
                commits: Vec::new(),
                complete: false,
                diff: false,
                status_url: None,
                message: None,
                default_branch: None,
            },
            Some(new) => Pushed {
                reference: new.whole(),
                before: change.old.map(|o| o.target.hash).unwrap_or_default(),
                status_url: event
                    .repository
                    .api()
                    .map(|api| format!("{api}/commit/{}/statuses/build", new.target.hash)),
                message: new.target.message,
                default_branch: None,
                after: new.target.hash,
                deleted: false,
                rewritten: change.forced,
                clone_url: event.repository.clone_url(),
                commits: Vec::new(),
                complete: false,
                diff: true,
            },
        };
        let response = pushed(server, delivery, pushed_one).await;
        created |= response.status() == StatusCode::CREATED;
        // It is sent again then: what this one started is not started twice.
        if response.status().is_server_error() {
            failed = Some(response.status());
        }
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap_or_default();
        answers.push(serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null));
    }
    let code = failed.unwrap_or(if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    });
    // One change (the usual push): its answer as it is.
    if answers.len() == 1 {
        return answer(code, answers.remove(0));
    }
    answer(code, serde_json::json!({ "changes": answers }))
}

#[derive(Deserialize)]
struct BitbucketPullRequestEvent {
    pullrequest: BitbucketPullRequest,
    /// The repository it targets: where its statuses and its comment go.
    repository: BitbucketRepository,
}

#[derive(Deserialize)]
pub(crate) struct BitbucketPullRequest {
    id: u64,
    source: BitbucketSide,
    destination: BitbucketSide,
}

#[derive(Deserialize)]
struct BitbucketSide {
    branch: BitbucketBranch,
    #[serde(default)]
    commit: Option<BitbucketTarget>,
    /// Absent when the fork it came from was deleted.
    #[serde(default)]
    repository: Option<BitbucketRepository>,
}

#[derive(Deserialize)]
struct BitbucketBranch {
    name: String,
}

/// A pull request, as Bitbucket tells it (its commit abbreviated): created or updated,
/// its pipeline runs; merged (`fulfilled`) or declined (`rejected`), its previews go.
async fn bitbucket_pull_request(
    server: &Shared,
    body: &[u8],
    closed: bool,
    delivery: Option<&Delivery>,
) -> Response {
    let event: BitbucketPullRequestEvent = match serde_json::from_slice(body) {
        Ok(e) => e,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("not a pull request payload: {e}"),
            )
            .into_response();
        }
    };
    let pr = event.pullrequest;
    if pr.source.repository.is_none() || pr.source.commit.is_none() {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": "the repository of the pull request is gone" }),
        );
    }
    let mut pr = pr.proposed(&event.repository.clone_url(), event.repository.api());
    if closed {
        pr.action = Proposal::Closed;
    }
    proposed(server, delivery, pr).await
}

impl BitbucketPullRequest {
    /// As every forge tells one: to `repository`, whose API is at `api`. It comes from
    /// nowhere when its repository is gone.
    pub(crate) fn proposed(self, repository: &str, api: Option<&str>) -> Proposed {
        let (head, base) = (self.source.repository, self.destination.repository);
        let sha = self.source.commit.map(|c| c.hash).unwrap_or_default();
        let fork = match (&head, &base) {
            (Some(head), Some(base)) => base.full_name != head.full_name,
            _ => true,
        };
        Proposed {
            action: Proposal::Changed,
            number: self.id,
            status_url: api.map(|api| format!("{api}/commit/{sha}/statuses/build")),
            comments_url: api.map(|api| format!("{api}/pullrequests/{}/comments", self.id)),
            head_reference: self.source.branch.name,
            clone_url: (head.filter(|_| !sha.is_empty()))
                .map(|h| h.clone_url())
                .unwrap_or_default(),
            head_sha: sha,
            target_url: repository.to_owned(),
            target: self.destination.branch.name,
            fork,
        }
    }
}

/// A project of GitLab, as its webhooks describe it.
#[derive(Deserialize)]
struct GitLabProject {
    id: u64,
    git_http_url: String,
    web_url: String,
    path_with_namespace: String,
    #[serde(default)]
    default_branch: Option<String>,
}

impl GitLabProject {
    /// The API of the project (`https://gitlab.example.org/api/v4/projects/42`): the
    /// address of the instance is its web address without the path of the project.
    fn api(&self) -> Option<String> {
        let base = self
            .web_url
            .trim_end_matches('/')
            .strip_suffix(&self.path_with_namespace)?
            .trim_end_matches('/');
        Some(format!("{base}/api/v4/projects/{}", self.id))
    }
}

#[derive(Deserialize)]
struct GitLabPush {
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    before: String,
    after: String,
    project: GitLabProject,
    #[serde(default)]
    commits: Vec<Commit>,
    #[serde(default)]
    total_commits_count: usize,
}

/// A push or a tag, as GitLab tells it: a deleted branch or tag comes with a commit
/// of zeros; it says up to 20 of its commits.
async fn gitlab_push(server: &Shared, body: &[u8], delivery: Option<&Delivery>) -> Response {
    let push: GitLabPush = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(e) => {
            return refuse(StatusCode::BAD_REQUEST, format!("not a push payload: {e}"))
                .into_response();
        }
    };
    let status_url = push
        .project
        .api()
        .map(|api| format!("{api}/statuses/{}", push.after));
    let complete = push.commits.len() >= push.total_commits_count;
    let message = message_of(&push.commits, &push.after);
    pushed(
        server,
        delivery,
        Pushed {
            deleted: zeros(&push.after),
            rewritten: false,
            reference: push.reference,
            before: push.before,
            after: push.after,
            clone_url: push.project.git_http_url,
            default_branch: push.project.default_branch,
            commits: push.commits,
            complete,
            diff: false,
            status_url,
            message,
        },
    )
    .await
}

/// Another system asks for a pipeline, with the secret of the webhooks.
async fn system(server: &Shared, body: &[u8], delivery: Option<&Delivery>) -> Response {
    let asked: runix_runner::protocol::Start = match serde_json::from_slice(body) {
        Ok(asked) => asked,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("not a pipeline to start ({{ repository, ref, parameters }}): {e}"),
            )
            .into_response();
        }
    };
    if let Some(response) = received(server, delivery, "", None).await {
        return response;
    }
    let name = delivery.map(|d| Arc::new(d.name("")));
    crate::starts::of(server, asked, GitEvent::Webhook, name).await
}

/// A release of the forge, as GitHub, Gitea and Forgejo tell it.
#[derive(Deserialize)]
struct ReleaseEvent {
    action: String,
    release: ForgeRelease,
    repository: Repository,
}

#[derive(Deserialize)]
struct ForgeRelease {
    tag_name: String,
}

/// A release published at the forge: the pipeline runs at the commit of its tag. A draft,
/// or a release changed or removed, starts nothing.
async fn release(server: &Shared, body: &[u8], delivery: Option<&Delivery>) -> Response {
    let event: ReleaseEvent = match serde_json::from_slice(body) {
        Ok(e) => e,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("not a release payload: {e}"),
            )
            .into_response();
        }
    };
    if event.action != "published" {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": format!("release {}", event.action) }),
        );
    }
    let repository = event.repository;
    let status = crate::forge::status_url(
        repository.statuses_url.as_deref(),
        repository.url.as_deref(),
        "{sha}",
    );
    released(
        server,
        delivery,
        Released {
            clone_url: repository.clone_url,
            tag: event.release.tag_name,
            commit: None,
            status,
        },
    )
    .await
}

#[derive(Deserialize)]
struct GitLabReleaseEvent {
    #[serde(default)]
    action: String,
    tag: String,
    commit: GitLabCommit,
    project: GitLabProject,
}

async fn gitlab_release(server: &Shared, body: &[u8], delivery: Option<&Delivery>) -> Response {
    let event: GitLabReleaseEvent = match serde_json::from_slice(body) {
        Ok(e) => e,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("not a release payload: {e}"),
            )
            .into_response();
        }
    };
    if event.action != "create" {
        return answer(
            StatusCode::OK,
            serde_json::json!({ "ignored": format!("release {}", event.action) }),
        );
    }
    let status = (event.project.api()).map(|api| format!("{api}/statuses/{{sha}}"));
    released(
        server,
        delivery,
        Released {
            clone_url: event.project.git_http_url,
            tag: event.tag,
            commit: Some(event.commit.id),
            status,
        },
    )
    .await
}

/// A release, as every forge tells one.
struct Released {
    clone_url: String,
    tag: String,
    /// The commit of its tag, when the forge says it; asked of the repository otherwise.
    commit: Option<String>,
    /// Where the status of a commit goes (`{sha}`).
    status: Option<String>,
}

async fn released(server: &Shared, delivery: Option<&Delivery>, release: Released) -> Response {
    let reference = format!("refs/tags/{}", release.tag);
    if let Some(response) = received(server, delivery, &reference, None).await {
        return response;
    }
    let commit = match release.commit {
        Some(commit) => commit,
        None => {
            let credential = credential_for(server, &release.clone_url);
            let (repository, asked) = (release.clone_url.clone(), reference.clone());
            let found = tokio::task::spawn_blocking(move || {
                commit_of(&repository, &asked, credential.as_ref())
            })
            .await;
            match found {
                Ok(Ok(commit)) => commit,
                Ok(Err(why)) => {
                    return refuse(StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
                }
                Err(e) => {
                    return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                        .into_response();
                }
            }
        }
    };
    let origin = Origin {
        asked: delivery.map(|d| Arc::new(d.name(&reference))),
        status_url: release.status.map(|url| url.replace("{sha}", &commit)),
        ..Origin::default()
    };
    start(
        server,
        Source {
            repository: release.clone_url,
            revision: commit,
        },
        reference,
        GitEvent::Release {
            tag: release.tag.clone(),
        },
        Context {
            branch: None,
            tag: Some(release.tag),
            event: Some("release".into()),
            languages: None,
        },
        None,
        origin,
    )
    .await
}

#[derive(Deserialize)]
struct GitLabMergeRequestEvent {
    /// The project it targets: where its statuses and its comment go.
    project: GitLabProject,
    object_attributes: GitLabMergeRequest,
}

#[derive(Deserialize)]
struct GitLabMergeRequest {
    iid: u64,
    source_branch: String,
    target_branch: String,
    source_project_id: u64,
    target_project_id: u64,
    #[serde(default)]
    action: Option<String>,
    /// Present when an update brought new commits.
    #[serde(default)]
    oldrev: Option<String>,
    last_commit: GitLabCommit,
    source: GitLabSource,
}

#[derive(Deserialize)]
struct GitLabCommit {
    id: String,
}

#[derive(Deserialize)]
struct GitLabSource {
    git_http_url: String,
}

/// A merge request, as GitLab tells it: opened, reopened, or updated with new commits,
/// its pipeline runs; closed or merged, its previews go; anything else is ignored.
async fn gitlab_merge_request(
    server: &Shared,
    body: &[u8],
    delivery: Option<&Delivery>,
) -> Response {
    let event: GitLabMergeRequestEvent = match serde_json::from_slice(body) {
        Ok(e) => e,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("not a merge request payload: {e}"),
            )
            .into_response();
        }
    };
    let mr = event.object_attributes;
    let action = match mr.action.as_deref().unwrap_or("") {
        "open" | "reopen" => Proposal::Changed,
        "update" if mr.oldrev.is_some() => Proposal::Changed,
        "close" | "merge" => Proposal::Closed,
        other => Proposal::Ignored(format!("merge request {other}")),
    };
    let api = event.project.api();
    let status = api.as_ref().map(|api| format!("{api}/statuses/{{sha}}"));
    let it = GitLabProposal {
        iid: mr.iid,
        source_branch: mr.source_branch,
        target_branch: mr.target_branch,
        source_project_id: Some(mr.source_project_id),
        target_project_id: mr.target_project_id,
        sha: Some(mr.last_commit.id),
    };
    let mut pr = it.proposed(
        &event.project.git_http_url,
        mr.source.git_http_url,
        api.as_deref().unwrap_or_default(),
        status.as_deref(),
    );
    pr.comments_url = pr.comments_url.filter(|_| api.is_some());
    pr.action = action;
    proposed(server, delivery, pr).await
}

/// A merge request, as the API of GitLab lists it.
#[derive(Deserialize)]
pub(crate) struct GitLabProposal {
    iid: u64,
    source_branch: String,
    target_branch: String,
    /// Absent when the fork it came from was deleted.
    pub(crate) source_project_id: Option<u64>,
    target_project_id: u64,
    /// Its commit; absent when its branch is gone.
    sha: Option<String>,
}

impl GitLabProposal {
    pub(crate) fn fork(&self) -> bool {
        self.source_project_id != Some(self.target_project_id)
    }

    /// As every forge tells one: from `source` to `repository`, whose API is at `api`.
    pub(crate) fn proposed(
        self,
        repository: &str,
        source: String,
        api: &str,
        status: Option<&str>,
    ) -> Proposed {
        let fork = self.fork();
        let sha = self.sha.unwrap_or_default();
        Proposed {
            action: Proposal::Changed,
            number: self.iid,
            status_url: status.map(|url| url.replace("{sha}", &sha)),
            comments_url: Some(format!("{api}/merge_requests/{}/notes", self.iid)),
            head_reference: self.source_branch,
            clone_url: if sha.is_empty() {
                String::new()
            } else {
                source
            },
            head_sha: sha,
            target_url: repository.to_owned(),
            target: self.target_branch,
            fork,
        }
    }
}

/// Reads the workflow at the commit and, when its trigger accepts the event, creates
/// the pipeline.
pub(crate) async fn start(
    server: &Shared,
    mut source: Source,
    reference: String,
    event: GitEvent,
    mut context: Context,
    changed: Option<Vec<String>>,
    mut origin: Origin,
) -> Response {
    // Git runs outside the async runtime, and outside the lock of the state.
    let fetched = {
        let source = source.clone();
        let reference = reference.clone();
        let credential = credential_for(server, &source.repository);
        let reader = Reader::new(server, origin.fork);
        // A fork the server cannot read: its commit is in the repository its pull request
        // targets too.
        let target = (origin.target.clone().zip(origin.pull_request))
            .map(|(url, number)| (credential_for(server, &url), url, number));
        tokio::task::spawn_blocking(move || {
            let read = workflow_at(&source, &reference, credential.as_ref(), &reader);
            let (Err(why), Some((credential, url, number))) = (&read, target) else {
                return read;
            };
            let there = Source {
                repository: url,
                revision: source.revision.clone(),
            };
            (crate::sources::heads(number).iter())
                .find_map(|head| workflow_at(&there, head, credential.as_ref(), &reader).ok())
                .ok_or_else(|| why.clone())
        })
        .await
    };
    let (text, graph, languages, commit) = match fetched {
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
    // An abbreviated commit (Bitbucket's pull requests) becomes the whole one.
    if commit != source.revision {
        origin.status_url = origin
            .status_url
            .map(|u| u.replace(&format!("/{}/", source.revision), &format!("/{commit}/")));
        source.revision = commit;
    }
    let read = text.and_then(|text| {
        let workflow = runix_workflow::parse(&text).map_err(|e| e.problems())?;
        Ok((text, workflow))
    });
    let (text, mut workflow) = match read {
        Ok(read) => read,
        Err(problems) => {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, problems.join("\n")).into_response();
        }
    };
    // What it schedules (`cron:`), from the workflow a push or a schedule brings to the
    // branch: kept, or forgotten.
    if let GitEvent::Push { branch, .. }
    | GitEvent::Cron { branch }
    | GitEvent::Pipeline { branch } = &event
    {
        crate::cron::remember(
            server,
            &source.repository,
            branch,
            &source.revision,
            &workflow,
        )
        .await;
    }
    let trigger = workflow.trigger.as_ref();
    let started = runix_workflow::starts(trigger, &event)
        .and_then(|()| runix_workflow::trigger::speaks(trigger, &event, Some(&languages)));
    context.languages = Some(languages);
    if let Err(reason) = started {
        return answer(StatusCode::OK, serde_json::json!({ "skipped": reason }));
    }
    if let Err(problems) = runix_workflow::parameters::give(&mut workflow, &origin.parameters) {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, problems.join("\n")).into_response();
    }
    if let GitEvent::Push { .. } = &event {
        let name = runix_workflow::trigger::name_for(workflow.trigger.as_ref(), &event);
        context.event = Some(name.into());
    }
    let deleted = match &event {
        GitEvent::BranchDeleted { branch } => Some(("RUNIX_DELETED_BRANCH", branch.clone())),
        _ => None,
    };
    let upstream = (origin.upstream.iter()).flat_map(|u| u.variables());
    for (name, value) in upstream.chain(deleted) {
        for job in workflow.jobs.values_mut() {
            job.env.insert(
                name.into(),
                runix_workflow::model::Scalar::Text(value.clone()),
            );
        }
    }
    // Monorepo: only the jobs whose packages the change touches (conservatively).
    let affected = match &graph {
        Ok(graph) => graph.affected(changed.as_deref()),
        Err(e) => runix_monorepo::Affected::everything(e.clone()),
    };
    let graph = graph.unwrap_or_default();
    origin.workflow = Some(runix_artifacts::sha256_of_bytes(text.as_bytes()));
    // Read at the commit by the server itself, for a branch or a tag the forge signed for
    // (or that the repository named, for a schedule).
    origin.proven = Some(crate::provenance::Proven::read(
        &source.revision,
        &text,
        &reference,
        origin.fork,
        context.event.clone(),
    ));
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
    let mut response = answer(
        StatusCode::CREATED,
        serde_json::json!({
            "pipeline": id, "jobs": jobs, "affected": affected,
            "pull_request": origin.pull_request, "fork": origin.fork,
        }),
    );
    response
        .extensions_mut()
        .insert(crate::guard::Object(format!("pipeline {id}")));
    server.changed_workflow(id, &mut response).await;
    response
}

/// What a commit holds: its workflow, its packages, what it is written in, and its whole
/// hash.
pub(crate) type Found = (
    Whole,
    Result<runix_monorepo::Graph, String>,
    Vec<String>,
    String,
);

/// What the project is written in at a commit that was fetched into `dir`.
pub(crate) fn languages(dir: &Path, commit: &str) -> Result<Vec<String>, String> {
    let names = run_git(dir, &["ls-tree", "--name-only", "-z", commit])?;
    let names: Vec<String> = names.split('\0').map(str::to_owned).collect();
    let found = runix_workflow::languages::of_names(&names).into_iter();
    Ok(found.map(|(language, _)| language.to_owned()).collect())
}

/// A temporary repository for `work`, removed after it.
pub(crate) fn scratch<T>(work: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
    let dir = folder("hook")?;
    let result = work(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// A new temporary folder, which only the user of the server reads: a private repository
/// may be fetched there.
pub(crate) fn folder(what: &str) -> Result<std::path::PathBuf, String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("runix-{what}-{name}"));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut new = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
    new.create(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// The workflow file of the repository at the commit: fetched into a temporary
/// repository, read, then removed.
pub(crate) fn workflow_at(
    source: &Source,
    reference: &str,
    credential: Option<&GitCredential>,
    reader: &Reader,
) -> Result<Found, String> {
    scratch(|dir| read_at(dir, source, reference, credential, reader))
}

/// What opens a private repository, when the server was given it.
pub(crate) fn credential_for(server: &Shared, repository: &str) -> Option<GitCredential> {
    runix_runner::credentials::find(&server.config.policy.git_credentials, repository).cloned()
}

/// The commit a branch of a repository is at, asked of the repository itself.
pub(crate) fn head_of(
    repository: &str,
    branch: &str,
    credential: Option<&GitCredential>,
) -> Result<String, String> {
    commit_of(repository, &format!("refs/heads/{branch}"), credential)
}

/// The commit `refs/heads/BRANCH` or `refs/tags/TAG` is at, that an annotated tag points
/// to, asked of the repository itself.
fn commit_of(
    repository: &str,
    reference: &str,
    credential: Option<&GitCredential>,
) -> Result<String, String> {
    if repository.starts_with('-') {
        return Err("invalid repository".into());
    }
    let pointed = format!("{reference}^{{}}");
    let said = fetch(
        &std::env::temp_dir(),
        &["ls-remote", "--", repository, reference, &pointed],
        credential,
    )?;
    let at = |wanted: &str| {
        said.lines().find_map(|line| {
            let (commit, name) = line.split_once('\t')?;
            (name == wanted && hash(commit)).then(|| commit.to_owned())
        })
    };
    at(&pointed).or_else(|| at(reference)).ok_or_else(|| {
        let name = (reference.strip_prefix("refs/heads/")).map(|b| format!("branch {b}"));
        let name = name.unwrap_or_else(|| reference.replacen("refs/tags/", "tag ", 1));
        format!("no {name} in {repository}")
    })
}

pub(crate) fn hash(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// The files that differ between two commits of a repository: both fetched alone,
/// their trees compared.
fn changed_between(
    repository: &str,
    before: &str,
    after: &str,
    credential: Option<&GitCredential>,
) -> Result<Vec<String>, String> {
    if repository.starts_with('-') || !hash(before) || !hash(after) {
        return Err("invalid repository or commits".into());
    }
    scratch(|dir| {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        run_git(dir, &["init", "--quiet"])?;
        fetch(
            dir,
            &[
                "fetch", "--quiet", "--depth", "1", "--", repository, before, after,
            ],
            credential,
        )?;
        // `-z`: as they are, never quoted (`"caf\303\251/a.js"`).
        let names = run_git(
            dir,
            &["diff", "--name-only", "-z", "--no-renames", before, after],
        )?;
        let names = names.split('\0').filter(|name| !name.is_empty());
        Ok(names.map(str::to_owned).collect())
    })
}

/// Git in a folder, with the credential of a private repository when given.
pub(crate) fn git_in(
    dir: &Path,
    args: &[&str],
    credential: Option<&GitCredential>,
) -> Result<String, String> {
    fetch(dir, args, credential)
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    fetch(dir, args, None)
}

/// Git, with the credential of a private repository in its environment (never on its
/// command line).
fn fetch(dir: &Path, args: &[&str], credential: Option<&GitCredential>) -> Result<String, String> {
    // Long enough for a large repository; a forge that never answers does not hold the
    // server for ever.
    fetch_within(dir, args, credential, Duration::from_secs(300))
}

/// [`fetch`], stopped after `limit`; a forge that fails for now is asked again meanwhile.
pub(crate) fn fetch_within(
    dir: &Path,
    args: &[&str],
    credential: Option<&GitCredential>,
    limit: Duration,
) -> Result<String, String> {
    // Over SSH, its key and the hosts it trusts, for as long as Git runs.
    let prepared = credential.map(GitCredential::prepare).transpose()?;
    let until = std::time::Instant::now() + limit;
    let mut tries = 0;
    loop {
        let (end, said, errors) = asked(dir, args, prepared.as_ref(), until);
        match end {
            // Its first part would pass for all of it.
            _ if said.len() as u64 >= MOST => return Err("Git says too much".into()),
            End::Exited(0) => return Ok(String::from_utf8_lossy(&said).into_owned()),
            End::TimedOut => return Err(format!("Git did not end within {} s", limit.as_secs())),
            End::Error(e) => return Err(format!("git: {e}")),
            _ => {}
        }
        match again::wait(&errors, tries) {
            // Not when its time would be over: what it said is worth more.
            Some(wait) if std::time::Instant::now() + wait < until => std::thread::sleep(wait),
            _ => return Err(errors),
        }
        tries += 1;
    }
}

/// The refs of a very large repository, or one of its files: never without an end.
const MOST: u64 = 64 << 20;

/// Git, once: how it ended, what it said and its errors.
fn asked(
    dir: &Path,
    args: &[&str],
    prepared: Option<&runix_runner::credentials::Prepared>,
    until: std::time::Instant,
) -> (End, Vec<u8>, String) {
    let mut git = Command::new("git");
    git.arg("-C")
        .arg(dir)
        // Only the usual transports: never `ext::`, which runs commands.
        .args(["-c", "protocol.ext.allow=never"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        // A file left in the repository, too large, is not fetched when it is asked for.
        .env("GIT_NO_LAZY_FETCH", "1")
        // Its errors are read: in English.
        .env("LC_ALL", "C")
        .envs(
            prepared
                .iter()
                .flat_map(|p| p.environment().iter().map(|(k, v)| (k, v))),
        );
    runix_executor::run_read(git, until, MOST)
}

/// The source fetched into a new repository of `dir`, by its commit, its branch or its tag;
/// its commit.
pub(crate) fn fetched(
    dir: &Path,
    source: &Source,
    credential: Option<&GitCredential>,
) -> Result<String, String> {
    let (url, revision) = (source.repository.as_str(), source.revision.as_str());
    if url.starts_with('-') || revision.starts_with('-') {
        return Err("invalid repository or revision".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    run_git(dir, &["init", "--quiet"])?;
    let fetching = ["fetch", "--quiet", "--depth", "1", "--", url, revision];
    // Someone waits for the answer.
    fetch_within(dir, &fetching, credential, Duration::from_secs(60))?;
    Ok(run_git(dir, &["rev-parse", "FETCH_HEAD^{commit}"])?
        .trim()
        .to_owned())
}

fn read_at(
    dir: &Path,
    source: &Source,
    reference: &str,
    credential: Option<&GitCredential>,
    reader: &Reader,
) -> Result<Found, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    run_git(dir, &["init", "--quiet"])?;
    let url = source.repository.as_str();
    if url.starts_with('-') {
        return Err("invalid repository".into());
    }
    let commit = source.revision.as_str();
    if !hash(commit) {
        return Err("the commit is not a hash".into());
    }
    // By its hash; servers that only give named references get the reference, which
    // must then still be at that commit.
    if fetch(
        dir,
        &["fetch", "--quiet", "--depth", "1", "--", url, commit],
        credential,
    )
    .is_err()
    {
        fetch(
            dir,
            &["fetch", "--quiet", "--depth", "1", "--", url, reference],
            credential,
        )?;
        let head = run_git(dir, &["rev-parse", "FETCH_HEAD"])?;
        // An abbreviated hash (at least 7 digits) names the commit it starts.
        if commit.len() < 7 || !head.trim().starts_with(commit) {
            return Err(format!("{reference} has moved on from {commit}"));
        }
    }
    let commit = run_git(dir, &["rev-parse", "FETCH_HEAD"])?
        .trim()
        .to_owned();
    let commit = commit.as_str();
    let workflow = run_git(dir, &["show", &format!("{commit}:{WORKFLOW}")])?;
    let at = Source {
        repository: url.to_owned(),
        revision: commit.to_owned(),
    };
    let workflow = reader.whole(dir, &workflow, &at);
    let languages = languages(dir, commit)?;
    // The files of the commit, for the packages of the monorepo and their dependencies.
    let graph = run_git(dir, &["checkout", "--quiet", "--detach", commit])
        .and_then(|_| runix_monorepo::detect(dir));
    Ok((workflow, graph, languages, commit.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_of_the_files_changed_are_those_of_the_repository() {
        let dir = std::env::temp_dir().join(format!("runix-hooks-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("café")).unwrap();
        let git = |args: &[&str]| {
            let who = ["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"];
            run_git(&dir, &[&who, args].concat()).unwrap()
        };
        git(&["init", "--quiet"]);
        let commit = |text: &str| {
            std::fs::write(dir.join("café/a b.js"), text).unwrap();
            git(&["add", "."]);
            git(&["commit", "--quiet", "-m", text]);
            git(&["rev-parse", "HEAD"]).trim().to_owned()
        };
        let (before, after) = (commit("one"), commit("two"));
        let names = changed_between(&dir.display().to_string(), &before, &after, None);
        assert_eq!(names.unwrap(), ["café/a b.js"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    #[test]
    fn the_token_of_gitlab_is_the_secret() {
        assert!(same("a-shared-secret", Some("a-shared-secret")));
        assert!(!same("a-shared-secret", Some("a-shared-secreT")));
        assert!(!same("a-shared-secret", Some("")));
        assert!(!same("a-shared-secret", None));
    }

    #[test]
    fn the_api_of_a_project_of_gitlab() {
        let project = |web_url: &str| GitLabProject {
            id: 42,
            git_http_url: String::new(),
            web_url: web_url.into(),
            path_with_namespace: "acme/tools/app".into(),
            default_branch: None,
        };
        assert_eq!(
            project("https://gitlab.example.org/acme/tools/app")
                .api()
                .as_deref(),
            Some("https://gitlab.example.org/api/v4/projects/42")
        );
        // Under a path of its own.
        assert_eq!(
            project("https://example.org/gitlab/acme/tools/app/")
                .api()
                .as_deref(),
            Some("https://example.org/gitlab/api/v4/projects/42")
        );
        assert_eq!(project("https://example.org/other").api(), None);
    }
}
