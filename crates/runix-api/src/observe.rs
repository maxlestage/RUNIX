//! Observability of the platform itself: Prometheus metrics, health checks of every
//! service, and alerts.
//!
//! - `GET /metrics` (with a token): the Prometheus text format. HTTP requests by route,
//!   method and status, with a histogram of their durations; agents, jobs and
//!   pipelines by state; scheduler placements and the time jobs waited in the queue
//!   (a histogram); artifact uploads; deployments; faults of the lab.
//! - `GET /api/v1/health`: every service checked for real: the database (a query),
//!   the artifact store (a file written and read back), the secrets vault, the agents.
//! - `GET /api/v1/alerts`: what needs attention now, from built-in rules.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_executor::{Outcome, Status};
use runix_runner::protocol::{Alert, Check, Health, JobState};

use crate::{Shared, view};

/// The upper bounds of the buckets of the histograms, in seconds.
const BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// A Prometheus histogram.
#[derive(Clone, Debug, Default)]
pub(crate) struct Histogram {
    /// Observations at most each bound (cumulative when written).
    counts: [u64; BUCKETS.len()],
    sum: f64,
    count: u64,
}

impl Histogram {
    pub(crate) fn observe(&mut self, value: Duration) {
        let v = value.as_secs_f64();
        for (i, bound) in BUCKETS.iter().enumerate() {
            if v <= *bound {
                self.counts[i] += 1;
            }
        }
        self.sum += v;
        self.count += 1;
    }

    fn write(&self, out: &mut String, name: &str, labels: &str) {
        let sep = if labels.is_empty() { "" } else { "," };
        for (i, bound) in BUCKETS.iter().enumerate() {
            let _ = writeln!(
                out,
                "{name}_bucket{{{labels}{sep}le=\"{bound}\"}} {}",
                self.counts[i]
            );
        }
        let _ = writeln!(
            out,
            "{name}_bucket{{{labels}{sep}le=\"+Inf\"}} {}",
            self.count
        );
        let braces = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{labels}}}")
        };
        let _ = writeln!(out, "{name}_sum{braces} {}", self.sum);
        let _ = writeln!(out, "{name}_count{braces} {}", self.count);
    }
}

/// What is counted as it happens.
#[derive(Default)]
pub(crate) struct Metrics {
    requests: BTreeMap<(String, String, u16), u64>,
    durations: BTreeMap<String, Histogram>,
    pub(crate) placements: u64,
    pub(crate) queue_wait: Histogram,
    pub(crate) uploads: BTreeMap<&'static str, u64>,
    pub(crate) traces: BTreeMap<&'static str, u64>,
}

/// A label value, escaped as the format wants.
fn label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Counts every request of a route: its method, its status, its duration.
pub(crate) async fn measure(
    State(server): State<Shared>,
    request: Request,
    next: Next,
) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".into());
    let method = request.method().to_string();
    let started = Instant::now();
    let response = next.run(request).await;
    let elapsed = started.elapsed();
    if let Ok(mut m) = server.metrics.lock() {
        *m.requests
            .entry((route.clone(), method, response.status().as_u16()))
            .or_default() += 1;
        m.durations.entry(route).or_default().observe(elapsed);
    }
    response
}

fn metric(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

fn state_name(state: &JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Done(status) => match status {
            Status::Passed => "passed",
            Status::Failed { .. } => "failed",
            Status::TimedOut { .. } => "timed_out",
            Status::Simulated => "simulated",
            Status::Skipped(_) => "skipped",
            Status::Unavailable(_) => "unavailable",
            Status::WaitingApproval => "waiting_approval",
            Status::Reused(_) => "reused",
            Status::Cancelled(_) => "cancelled",
        },
    }
}

/// `GET /metrics`.
pub(crate) async fn metrics(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let mut out = String::new();
    metric(
        &mut out,
        "runix_build_info",
        "gauge",
        "The version of the RUNIX server.",
    );
    let _ = writeln!(
        out,
        "runix_build_info{{version=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION")
    );
    {
        let mut inner = server.inner.lock().await;
        inner.sweep(server.config.offline_after);
        let mut agents: BTreeMap<(&str, &str), u64> = BTreeMap::new();
        for a in &inner.agents {
            let execution = if a.profile.machine.execution == "simulated" {
                "simulated"
            } else {
                "real"
            };
            *agents
                .entry((if a.online { "online" } else { "offline" }, execution))
                .or_default() += 1;
        }
        metric(
            &mut out,
            "runix_agents",
            "gauge",
            "Agents, by state and execution.",
        );
        for ((state, execution), n) in &agents {
            let _ = writeln!(
                out,
                "runix_agents{{state=\"{state}\",execution=\"{execution}\"}} {n}"
            );
        }
        metric(
            &mut out,
            "runix_agent_running_jobs",
            "gauge",
            "Jobs running on each agent.",
        );
        metric(
            &mut out,
            "runix_agent_capacity",
            "gauge",
            "Jobs each agent may run at once.",
        );
        for a in &inner.agents {
            let name = label(&a.name);
            let _ = writeln!(
                out,
                "runix_agent_running_jobs{{agent=\"{name}\"}} {}",
                a.running.len()
            );
            let _ = writeln!(
                out,
                "runix_agent_capacity{{agent=\"{name}\"}} {}",
                a.capacity
            );
        }
        let mut jobs: BTreeMap<&str, u64> = BTreeMap::new();
        let mut outcomes: BTreeMap<&str, u64> = BTreeMap::new();
        for p in &inner.pipelines {
            for j in &p.jobs {
                *jobs.entry(state_name(&j.state)).or_default() += 1;
            }
            let outcome = match view(p).outcome {
                None => "running",
                Some(Outcome::Passed) => "passed",
                Some(Outcome::Failed) => "failed",
                Some(Outcome::Hybrid) => "hybrid",
                Some(Outcome::Waiting) => "waiting",
                Some(Outcome::Cancelled) => "cancelled",
            };
            *outcomes.entry(outcome).or_default() += 1;
        }
        metric(
            &mut out,
            "runix_jobs",
            "gauge",
            "Jobs of the pipelines kept, by state.",
        );
        for (state, n) in &jobs {
            let _ = writeln!(out, "runix_jobs{{state=\"{state}\"}} {n}");
        }
        metric(
            &mut out,
            "runix_pipelines",
            "gauge",
            "Pipelines kept, by outcome.",
        );
        for (outcome, n) in &outcomes {
            let _ = writeln!(out, "runix_pipelines{{outcome=\"{outcome}\"}} {n}");
        }
        let mut deployments: BTreeMap<String, u64> = BTreeMap::new();
        for d in &inner.deployments {
            *deployments
                .entry(format!("{:?}", d.state).to_lowercase())
                .or_default() += 1;
        }
        metric(
            &mut out,
            "runix_deployments",
            "gauge",
            "Deployments of the journal, by state.",
        );
        for (state, n) in &deployments {
            let _ = writeln!(out, "runix_deployments{{state=\"{state}\"}} {n}");
        }
        metric(
            &mut out,
            "runix_lab_faults",
            "gauge",
            "Faults of the lab in force.",
        );
        let _ = writeln!(out, "runix_lab_faults {}", inner.faults().len());
    }
    if let Ok(m) = server.metrics.lock() {
        metric(
            &mut out,
            "runix_scheduler_placements_total",
            "counter",
            "Jobs handed to an agent.",
        );
        let _ = writeln!(out, "runix_scheduler_placements_total {}", m.placements);
        metric(
            &mut out,
            "runix_queue_wait_seconds",
            "histogram",
            "How long a job waited in the queue before an agent took it.",
        );
        m.queue_wait.write(&mut out, "runix_queue_wait_seconds", "");
        metric(
            &mut out,
            "runix_artifact_uploads_total",
            "counter",
            "Files sent to the artifact store, by result.",
        );
        for (result, n) in &m.uploads {
            let _ = writeln!(
                out,
                "runix_artifact_uploads_total{{result=\"{result}\"}} {n}"
            );
        }
        metric(
            &mut out,
            "runix_traces_total",
            "counter",
            "Traces of pipelines sent to the OpenTelemetry collector, by result.",
        );
        for (result, n) in &m.traces {
            let _ = writeln!(out, "runix_traces_total{{result=\"{result}\"}} {n}");
        }
        metric(
            &mut out,
            "runix_http_requests_total",
            "counter",
            "HTTP requests, by route, method and status.",
        );
        for ((route, method, status), n) in &m.requests {
            let _ = writeln!(
                out,
                "runix_http_requests_total{{route=\"{}\",method=\"{method}\",status=\"{status}\"}} {n}",
                label(route)
            );
        }
        metric(
            &mut out,
            "runix_http_request_duration_seconds",
            "histogram",
            "Durations of the HTTP requests, by route.",
        );
        for (route, h) in &m.durations {
            h.write(
                &mut out,
                "runix_http_request_duration_seconds",
                &format!("route=\"{}\"", label(route)),
            );
        }
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        out,
    )
        .into_response()
}

async fn checks(server: &crate::Server) -> Vec<Check> {
    let mut checks = vec![Check {
        service: "api".into(),
        ok: true,
        detail: format!("RUNIX {}", env!("CARGO_PKG_VERSION")),
    }];
    checks.push(match &server.db {
        None => Check {
            service: "database".into(),
            ok: true,
            detail: "none: the state is in memory".into(),
        },
        Some(db) => match tokio::time::timeout(Duration::from_secs(3), db.ping()).await {
            Ok(Ok(t)) => Check {
                service: "database".into(),
                ok: true,
                detail: format!("PostgreSQL answered in {:.1} ms", t.as_secs_f64() * 1000.0),
            },
            Ok(Err(e)) => Check {
                service: "database".into(),
                ok: false,
                detail: e.to_string(),
            },
            Err(_) => Check {
                service: "database".into(),
                ok: false,
                detail: "no answer in 3 s".into(),
            },
        },
    });
    // The artifact store: a small file written, then read back and checked.
    let store = server.store.clone();
    let written = tokio::task::spawn_blocking(move || {
        let probe = format!("runix health {}", std::process::id());
        let sha = runix_artifacts::sha256_of_bytes(probe.as_bytes());
        store
            .put(&sha, probe.as_bytes())
            .map_err(|e| e.to_string())?;
        store.checked(&sha).map(|_| ()).map_err(|e| e.to_string())
    })
    .await;
    checks.push(match written {
        Ok(Ok(())) => Check {
            service: "artifact store".into(),
            ok: true,
            detail: "a file written, read back and checked".into(),
        },
        Ok(Err(e)) => Check {
            service: "artifact store".into(),
            ok: false,
            detail: e,
        },
        Err(e) => Check {
            service: "artifact store".into(),
            ok: false,
            detail: e.to_string(),
        },
    });
    checks.push(match &server.vault {
        Ok(_) => Check {
            service: "secrets".into(),
            ok: true,
            detail: "the key opens".into(),
        },
        Err(e) => Check {
            service: "secrets".into(),
            ok: false,
            detail: e.clone(),
        },
    });
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    let online = inner.agents.iter().filter(|a| a.online).count();
    checks.push(Check {
        service: "agents".into(),
        ok: true,
        detail: format!("{online} online of {}", inner.agents.len()),
    });
    checks
}

/// `GET /api/v1/health`.
pub(crate) async fn health(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let checks = checks(&server).await;
    let ok = checks.iter().all(|c| c.ok);
    let code = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(Health {
            status: if ok { "ok" } else { "degraded" }.into(),
            checks,
        }),
    )
        .into_response()
}

/// `GET /api/v1/alerts`: the built-in rules, evaluated now.
pub(crate) async fn alerts(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let mut alerts = Vec::new();
    for check in checks(&server).await.into_iter().filter(|c| !c.ok) {
        alerts.push(Alert {
            name: format!("{}-unhealthy", check.service.replace(' ', "-")),
            severity: "critical".into(),
            summary: format!("{}: {}", check.service, check.detail),
        });
    }
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    let queued = inner
        .pipelines
        .iter()
        .flat_map(|p| p.jobs.iter().zip(&p.plan.jobs))
        .filter(|(j, planned)| {
            j.state == JobState::Queued && planned.execution == runix_workflow::Execution::Real
        })
        .count();
    let online_real = inner
        .agents
        .iter()
        .filter(|a| a.online && a.profile.machine.execution != "simulated")
        .count();
    if queued > 0 && online_real == 0 {
        alerts.push(Alert {
            name: "no-agent-online".into(),
            severity: "critical".into(),
            summary: format!("{queued} jobs wait and no agent is online"),
        });
    }
    let stuck: Vec<String> = inner
        .pipelines
        .iter()
        .flat_map(|p| {
            p.jobs
                .iter()
                .zip(&p.plan.jobs)
                .map(move |(j, planned)| (p.id, j, planned))
        })
        .filter(|(_, j, _)| {
            j.state == JobState::Queued && j.waiting.as_deref().is_some_and(|w| !w.contains("busy"))
        })
        .map(|(id, _, planned)| format!("#{id} {}", planned.id))
        .collect();
    if !stuck.is_empty() && online_real > 0 {
        alerts.push(Alert {
            name: "jobs-without-machine".into(),
            severity: "warning".into(),
            summary: format!(
                "{} jobs no online machine can run: {}",
                stuck.len(),
                stuck.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
            ),
        });
    }
    let finished: Vec<Outcome> = inner
        .pipelines
        .iter()
        .rev()
        .filter_map(|p| view(p).outcome)
        .take(20)
        .collect();
    // Jobs whose log held a credential (redacted when it arrived).
    let leaked: Vec<String> = inner
        .pipelines
        .iter()
        .flat_map(|p| {
            p.jobs
                .iter()
                .zip(&p.plan.jobs)
                .filter(|(j, _)| {
                    j.log.iter().any(|l| {
                        l.stream == runix_executor::Stream::Runix
                            && l.text.starts_with(crate::LEAKED)
                    })
                })
                .map(move |(_, planned)| format!("#{} {}", p.id, planned.id))
        })
        .collect();
    let in_artifacts: Vec<String> = inner
        .pipelines
        .iter()
        .flat_map(|p| {
            p.jobs.iter().flat_map(move |j| {
                j.artifacts
                    .iter()
                    .filter(|a| !a.leaks.is_empty())
                    .map(move |a| format!("#{} {}", p.id, a.name))
            })
        })
        .collect();
    if !in_artifacts.is_empty() {
        alerts.push(Alert {
            name: "secrets-in-artifacts".into(),
            severity: "warning".into(),
            summary: format!(
                "{} artifacts hold a credential (to revoke): {}",
                in_artifacts.len(),
                in_artifacts
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    if !leaked.is_empty() {
        alerts.push(Alert {
            name: "secrets-in-logs".into(),
            severity: "warning".into(),
            summary: format!(
                "{} jobs printed a credential (redacted, but to revoke): {}",
                leaked.len(),
                leaked
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    let failed = finished.iter().filter(|o| **o == Outcome::Failed).count();
    if finished.len() >= 4 && failed * 2 > finished.len() {
        alerts.push(Alert {
            name: "failure-rate".into(),
            severity: "warning".into(),
            summary: format!("{failed} of the last {} pipelines failed", finished.len()),
        });
    }
    let faults = inner.faults().len();
    if faults > 0 {
        alerts.push(Alert {
            name: "lab-faults".into(),
            severity: "info".into(),
            summary: format!("{faults} faults of the lab in force"),
        });
    }
    Json(alerts).into_response()
}
