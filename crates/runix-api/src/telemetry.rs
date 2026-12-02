//! OpenTelemetry traces: each pipeline is a trace, its root span the pipeline from its
//! creation to its end, and each job a child span from the time it was queued to its
//! end (its agent, attempts, result, time in the queue, real or simulated). When a
//! pipeline ends, its trace is sent to an OpenTelemetry collector over OTLP/HTTP, in the
//! JSON encoding of the protocol (`POST {endpoint}/v1/traces`).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use runix_executor::{Outcome, Status};
use runix_runner::protocol::JobState;
use serde_json::{Value, json};

use crate::{Pipeline, view};

/// Where the traces go: the `/v1/traces` URL of a collector.
pub(crate) fn traces_url(endpoint: &str) -> String {
    let endpoint = endpoint.trim_end_matches('/');
    if endpoint.ends_with("/v1/traces") {
        endpoint.to_owned()
    } else {
        format!("{endpoint}/v1/traces")
    }
}

fn nanos(t: SystemTime) -> String {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
        .to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    if getrandom::fill(&mut bytes).is_err() || bytes.iter().all(|b| *b == 0) {
        // Never an all-zero id, which OTLP reads as no id.
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos());
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (seed >> ((i % 16) * 8)) as u8 | 1;
        }
    }
    bytes
}

fn text(key: &str, value: impl Into<String>) -> Value {
    json!({ "key": key, "value": { "stringValue": value.into() } })
}

fn int(key: &str, value: impl Into<i64>) -> Value {
    // OTLP JSON writes 64-bit integers as strings.
    json!({ "key": key, "value": { "intValue": value.into().to_string() } })
}

/// The name a job's result is given in its span.
fn result(state: &JobState) -> (&'static str, bool) {
    match state {
        JobState::Queued => ("queued", false),
        JobState::Running => ("running", false),
        JobState::Done(status) => match status {
            Status::Passed => ("passed", false),
            Status::Failed { .. } => ("failed", true),
            Status::TimedOut { .. } => ("timed_out", true),
            Status::Simulated => ("simulated", false),
            Status::Skipped(_) => ("skipped", false),
            Status::Unavailable(_) => ("unavailable", true),
            Status::WaitingApproval => ("waiting_approval", false),
            Status::Reused(_) => ("reused", false),
            Status::Cancelled(_) => ("cancelled", true),
        },
    }
}

/// OTLP status: 1 ok, 2 error.
fn status(error: bool, message: &str) -> Value {
    if error {
        json!({ "code": 2, "message": message })
    } else {
        json!({ "code": 1 })
    }
}

/// The trace of a pipeline that ended, as an OTLP `ExportTraceServiceRequest`.
pub(crate) fn trace(pipeline: &Pipeline, now: SystemTime) -> Value {
    let trace_id = hex(&random::<16>());
    let root_id = hex(&random::<8>());
    let outcome = view(pipeline).outcome;
    // The pipeline begins with the first of its jobs to be queued.
    let begun = pipeline
        .jobs
        .iter()
        .filter_map(|j| j.queued)
        .chain([pipeline.created])
        .min()
        .unwrap_or(pipeline.created);
    let ended = pipeline
        .jobs
        .iter()
        .filter_map(|j| j.ended)
        .max()
        .unwrap_or(now)
        .max(begun);
    let outcome_name = match outcome {
        Some(Outcome::Passed) => "passed",
        Some(Outcome::Failed) => "failed",
        Some(Outcome::Hybrid) => "hybrid",
        Some(Outcome::Waiting) => "waiting",
        Some(Outcome::Cancelled) => "cancelled",
        None => "running",
    };
    let mut spans = vec![json!({
        "traceId": trace_id,
        "spanId": root_id,
        "name": format!("pipeline {}", pipeline.plan.name),
        "kind": 1,
        "startTimeUnixNano": nanos(begun),
        "endTimeUnixNano": nanos(ended),
        "attributes": [
            int("runix.pipeline.id", pipeline.id as i64),
            text("runix.pipeline.name", &pipeline.plan.name),
            text("runix.source.repository", &pipeline.source.repository),
            text("runix.source.revision", &pipeline.source.revision),
            text("runix.branch", pipeline.branch.clone().unwrap_or_default()),
            text("runix.outcome", outcome_name),
        ],
        "status": status(outcome == Some(Outcome::Failed), "the pipeline failed"),
    })];
    for (job, planned) in pipeline.jobs.iter().zip(&pipeline.plan.jobs) {
        let end = job.ended.unwrap_or(ended);
        let start = job.queued.unwrap_or(begun).min(end);
        let (name, error) = result(&job.state);
        let mut attributes = vec![
            text("runix.job.id", &planned.id),
            text("runix.job.result", name),
            text("runix.execution", planned.execution.to_string()),
            int("runix.job.attempts", i64::from(job.attempts)),
        ];
        if let Some(agent) = &job.agent {
            attributes.push(text("runix.agent", agent));
        }
        if let (Some(queued), Some(started)) = (job.queued, job.started) {
            let wait = started.duration_since(queued).unwrap_or(Duration::ZERO);
            attributes.push(int(
                "runix.queue.wait_ms",
                i64::try_from(wait.as_millis()).unwrap_or(i64::MAX),
            ));
        }
        spans.push(json!({
            "traceId": trace_id,
            "spanId": hex(&random::<8>()),
            "parentSpanId": root_id,
            "name": format!("job {}", planned.id),
            "kind": 1,
            "startTimeUnixNano": nanos(start),
            "endTimeUnixNano": nanos(end),
            "attributes": attributes,
            "status": status(error, name),
        }));
    }
    json!({
        "resourceSpans": [{
            "resource": { "attributes": [
                text("service.name", "runix"),
                text("service.version", env!("CARGO_PKG_VERSION")),
            ]},
            "scopeSpans": [{
                "scope": { "name": "runix", "version": env!("CARGO_PKG_VERSION") },
                "spans": spans,
            }],
        }],
    })
}

/// Sends a trace; `Err` with why it was not taken.
pub(crate) fn export(url: &str, trace: &Value) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .post(url)
        .header("Content-Type", "application/json")
        .send(trace.to_string())
        .map_err(|e| e.to_string())?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "{}: {}",
            response.status(),
            response.body_mut().read_to_string().unwrap_or_default()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_endpoint_of_the_traces() {
        assert_eq!(
            traces_url("http://localhost:4318"),
            "http://localhost:4318/v1/traces"
        );
        assert_eq!(
            traces_url("http://collector:4318/v1/traces/"),
            "http://collector:4318/v1/traces"
        );
    }

    #[test]
    fn ids_are_hex_and_never_zero() {
        let id = hex(&random::<16>());
        assert_eq!(id.len(), 32);
        assert_ne!(id, "0".repeat(32));
        assert_eq!(hex(&[0, 255, 16]), "00ff10");
    }
}
