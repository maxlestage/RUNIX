//! Status checks: the state of a pipeline started by a webhook, reported on its commit
//! at the Git forge (GitHub, or Gitea and Forgejo, which take the same request): pending
//! when it is created, then success, failure or error when it ends, with a link to the
//! pipeline. A pull request shows it. Needs a token of the forge (`--forge-token`, or
//! `RUNIX_FORGE_TOKEN`) allowed to set commit statuses.

use std::time::Duration;

use runix_executor::Outcome;

use crate::{Pipeline, view};

/// How to reach the forge, and the pipelines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Forge {
    /// A token of the forge that may set commit statuses.
    pub token: Option<String>,
    /// The address of this server as people reach it, for the link of a status.
    pub public_url: Option<String>,
}

/// Where the statuses of a commit go: the `statuses_url` of a GitHub repository (a
/// template with `{sha}`), or else the API address of a Gitea or Forgejo repository.
pub(crate) fn status_url(
    statuses_url: Option<&str>,
    api_url: Option<&str>,
    sha: &str,
) -> Option<String> {
    if let Some(template) = statuses_url.filter(|t| t.contains("{sha}")) {
        return Some(template.replace("{sha}", sha));
    }
    api_url
        .filter(|u| u.contains("/api/"))
        .map(|u| format!("{}/statuses/{sha}", u.trim_end_matches('/')))
}

/// A status: its state, its description, and its context.
pub(crate) struct Status {
    pub(crate) state: &'static str,
    pub(crate) description: String,
    pub(crate) context: String,
    pub(crate) target: Option<String>,
}

/// The status of a pipeline now.
pub(crate) fn status_of(forge: &Forge, pipeline: &Pipeline) -> Status {
    let (state, description) = match view(pipeline).outcome {
        None => ("pending", "running".to_owned()),
        Some(Outcome::Passed) => ("success", "passed".to_owned()),
        Some(Outcome::Hybrid) => (
            "success",
            "passed, with simulated jobs (nothing to publish from them)".to_owned(),
        ),
        Some(Outcome::Waiting) => ("pending", "waits for an approval".to_owned()),
        Some(Outcome::Failed) => {
            let failed: Vec<&str> = pipeline
                .jobs
                .iter()
                .zip(&pipeline.plan.jobs)
                .filter(|(j, _)| {
                    matches!(
                        &j.state,
                        runix_runner::protocol::JobState::Done(
                            runix_executor::Status::Failed { .. }
                                | runix_executor::Status::TimedOut { .. }
                                | runix_executor::Status::Unavailable(_)
                        )
                    )
                })
                .map(|(_, p)| p.id.as_str())
                .collect();
            ("failure", format!("failed: {}", failed.join(", ")))
        }
        Some(Outcome::Cancelled) => ("error", "cancelled".to_owned()),
    };
    let mut description = format!("RUNIX #{} {description}", pipeline.id);
    // The forges keep 140 characters.
    if description.chars().count() > 140 {
        description = description.chars().take(139).collect::<String>() + "…";
    }
    Status {
        state,
        description,
        context: format!("runix/{}", pipeline.plan.name),
        target: forge
            .public_url
            .as_deref()
            .map(|u| format!("{}/pipelines/{}", u.trim_end_matches('/'), pipeline.id)),
    }
}

/// A status to send, and where.
struct Outgoing {
    url: String,
    token: String,
    status: Status,
}

/// The statuses go out one after the other, in the order they were made: a commit
/// never shows pending after its result.
static QUEUE: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Outgoing>>> =
    std::sync::OnceLock::new();

fn queue() -> &'static std::sync::Mutex<std::sync::mpsc::Sender<Outgoing>> {
    QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Outgoing>();
        std::thread::spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(15)))
                .http_status_as_error(false)
                .build()
                .into();
            for out in rx {
                deliver(&agent, out);
            }
        });
        std::sync::Mutex::new(tx)
    })
}

fn deliver(agent: &ureq::Agent, out: Outgoing) {
    let Outgoing { url, token, status } = out;
    let mut body = serde_json::json!({
        "state": status.state,
        "description": status.description,
        "context": status.context,
    });
    if let Some(target) = status.target {
        body["target_url"] = target.into();
    }
    match agent
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .send_json(&body)
    {
        Ok(r) if r.status().is_success() => {}
        Ok(mut r) => eprintln!(
            "status not reported to {url}: {} {}",
            r.status(),
            r.body_mut().read_to_string().unwrap_or_default()
        ),
        Err(e) => eprintln!("status not reported to {url}: {e}"),
    }
}

/// Sends a status, after those made before it; a failure is only said.
pub(crate) fn send(forge: &Forge, url: &str, status: Status) {
    let Some(token) = forge.token.clone() else {
        return;
    };
    if let Ok(tx) = queue().lock() {
        let _ = tx.send(Outgoing {
            url: url.to_owned(),
            token,
            status,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_the_statuses_go() {
        assert_eq!(
            status_url(
                Some("https://api.github.com/repos/acme/app/statuses/{sha}"),
                Some("https://api.github.com/repos/acme/app"),
                "abc"
            )
            .as_deref(),
            Some("https://api.github.com/repos/acme/app/statuses/abc")
        );
        assert_eq!(
            status_url(
                None,
                Some("https://git.example.org/api/v1/repos/acme/app"),
                "abc"
            )
            .as_deref(),
            Some("https://git.example.org/api/v1/repos/acme/app/statuses/abc")
        );
        assert_eq!(
            status_url(None, Some("https://example.org/acme/app"), "abc"),
            None
        );
    }
}
