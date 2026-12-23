//! The assistant of the server, optional: it explains why a job failed.
//!
//! RUNIX never needs it to work. It is a model the person running the server chose, a
//! local one or one of a provider, reached through the chat completions protocol that
//! local model servers speak (`POST {url}/chat/completions`). What it is sent is fenced:
//! the job, its failed step and the last lines of its log, with the values of the
//! secrets of the job masked; the whole log only when the policy of the server says so
//! (`--assistant-full-logs`). It never gets a secret, an artifact or another job.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_executor::Status;
use runix_runner::protocol::{Explanation, JobState};
use serde_json::json;

use crate::{Shared, refuse};

/// What the server may send to its assistant, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assistant {
    /// The base of its chat completions API, e.g. `http://127.0.0.1:11434/v1`.
    pub url: String,
    pub model: String,
    /// Its key, sent as a bearer token, when it needs one.
    pub key: Option<String>,
    /// The last lines of a log it is sent.
    pub lines: usize,
    /// It is sent the whole log of the job, not only its last lines.
    pub full_logs: bool,
}

/// Lines of a log sent by default.
pub const LINES: usize = 60;

/// What the assistant is asked to do.
const INSTRUCTIONS: &str = "You explain why a job of a CI pipeline failed, from what you are given of it: its step that failed and an excerpt of its log. Answer in a few short sentences: the most likely cause, then what to change. Quote the line of the log that shows it. If the excerpt is not enough to tell, say so, and say what to look at. Never invent output that is not in the log.";

/// The question about a failed job: what it ran, where it failed, its log (masked).
pub(crate) fn question(
    pipeline: &str,
    source: &runix_runner::protocol::Source,
    planned: &runix_workflow::PlannedJob,
    status: &Status,
    log: &[String],
    masks: &[String],
    keep: Option<usize>,
) -> (String, usize) {
    let (step, failure) = match status {
        Status::Failed { step, code } => (
            *step,
            match code {
                Some(code) => format!("failed at step {step}, exit code {code}"),
                None => format!("failed at step {step}, stopped"),
            },
        ),
        Status::TimedOut { step } => (*step, format!("ran out of time at step {step}")),
        other => (0, format!("{other:?}")),
    };
    let command = step
        .checked_sub(1)
        .and_then(|i| planned.steps.get(i))
        .map(|c| format!("\nThe step: `{c}`"))
        .unwrap_or_default();
    let start = keep.map_or(0, |n| log.len().saturating_sub(n));
    let sent = &log[start..];
    let mut text = format!(
        "Pipeline: {pipeline}\nRepository: {} @ {}\nJob: {}, on {}\nResult: it {failure}.{command}\n\n",
        source.repository, source.revision, planned.id, planned.target
    );
    text.push_str(&if start == 0 {
        format!("Its log ({} lines):\n", log.len())
    } else {
        format!(
            "The last {} lines of its log (of {}):\n",
            sent.len(),
            log.len()
        )
    });
    for line in sent {
        text.push_str(&mask(line, masks));
        text.push('\n');
    }
    (text, sent.len())
}

/// A line with the values of the secrets hidden.
fn mask(line: &str, masks: &[String]) -> String {
    let mut line = line.to_owned();
    for value in masks.iter().filter(|v| !v.is_empty()) {
        line = line.replace(value.as_str(), "***");
    }
    line
}

/// Asks the model; its answer.
fn ask(assistant: &Assistant, question: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .into();
    let mut request = agent.post(format!(
        "{}/chat/completions",
        assistant.url.trim_end_matches('/')
    ));
    if let Some(key) = &assistant.key {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    let mut response = request
        .send_json(json!({
            "model": assistant.model,
            "messages": [
                {"role": "system", "content": INSTRUCTIONS},
                {"role": "user", "content": question},
            ],
            "stream": false,
        }))
        .map_err(|e| format!("the assistant does not answer: {e}"))?;
    let status = response.status();
    let body: serde_json::Value = response
        .body_mut()
        .read_json()
        .map_err(|e| format!("the assistant answered {status}, not JSON: {e}"))?;
    if !status.is_success() {
        let said = body["error"]["message"]
            .as_str()
            .or_else(|| body["error"].as_str())
            .unwrap_or("no reason given");
        return Err(format!("the assistant refused ({status}): {said}"));
    }
    body["choices"][0]["message"]["content"]
        .as_str()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "the assistant gave no answer".to_owned())
}

/// `POST /api/v1/pipelines/{pipeline}/jobs/{job}/explain`: why a job that failed failed.
pub(crate) async fn explain(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((pipeline, job)): Path<(u64, usize)>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let Some(assistant) = server.config.policy.assistant.clone() else {
        return refuse(
            StatusCode::NOT_FOUND,
            "no assistant is set up on this server (--assistant-url): RUNIX works without one",
        )
        .into_response();
    };
    let asked = {
        let inner = server.inner.lock().await;
        let Some(p) = inner.pipelines.iter().find(|p| p.id == pipeline) else {
            return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
        };
        let (Some(planned), Some(j)) = (p.plan.jobs.get(job), p.jobs.get(job)) else {
            return refuse(StatusCode::NOT_FOUND, "no such job").into_response();
        };
        let status = match &j.state {
            JobState::Done(s @ (Status::Failed { .. } | Status::TimedOut { .. })) => s.clone(),
            _ => {
                return refuse(
                    StatusCode::CONFLICT,
                    format!("{} did not fail: there is nothing to explain", planned.id),
                )
                .into_response();
            }
        };
        let log: Vec<String> = j.log.lines().iter().map(|l| l.text.clone()).collect();
        question(
            &p.plan.name,
            &p.source,
            planned,
            &status,
            &log,
            &j.masks,
            (!assistant.full_logs).then_some(assistant.lines),
        )
    };
    let (text, lines) = asked;
    let model = assistant.model.clone();
    let answer = tokio::task::spawn_blocking(move || ask(&assistant, &text)).await;
    match answer {
        Ok(Ok(explanation)) => Json(Explanation {
            explanation,
            model,
            lines,
        })
        .into_response(),
        Ok(Err(e)) => refuse(StatusCode::BAD_GATEWAY, e).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_masks_secrets_and_keeps_the_last_lines() {
        let plan = runix_workflow::plan(
            &runix_workflow::parse(
                "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n      - run: make test\n",
            )
            .unwrap(),
            &runix_workflow::Context::default(),
        );
        let source = runix_runner::protocol::Source {
            repository: "https://example.org/app.git".into(),
            revision: "abc123".into(),
        };
        let log: Vec<String> = (1..=10).map(|i| format!("line {i} token=s3cr3t")).collect();
        let status = Status::Failed {
            step: 2,
            code: Some(101),
        };
        let (text, sent) = question(
            "main",
            &source,
            &plan.jobs[0],
            &status,
            &log,
            &["s3cr3t".into()],
            Some(3),
        );
        assert_eq!(sent, 3);
        assert!(text.contains("failed at step 2, exit code 101"), "{text}");
        assert!(text.contains("The step: `make test`"), "{text}");
        assert!(
            text.contains("The last 3 lines of its log (of 10)"),
            "{text}"
        );
        assert!(text.contains("line 10 token=***"), "{text}");
        assert!(!text.contains("line 7"), "{text}");
        assert!(!text.contains("s3cr3t"), "{text}");
        // The whole log, when the policy allows it.
        let (text, sent) = question("main", &source, &plan.jobs[0], &status, &log, &[], None);
        assert_eq!(sent, 10);
        assert!(text.contains("Its log (10 lines)") && text.contains("line 1 "));
    }
}
