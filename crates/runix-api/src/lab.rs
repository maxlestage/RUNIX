//! RUNIX LAB: faults injected into a running server, each one a command, easy to
//! script and to replay, with real effects: an agent no longer heard (its jobs go back
//! to the queue, or fail), a machine that gets no job, answers that come late, jobs
//! that run out of time or fail, an artifact store that is full. Only on a server
//! started with `--lab`: never on a real one.

use std::time::Duration;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{Fault, FaultKind, FaultRequest};
use runix_workflow::{Action, PlannedJob};

use crate::{Inner, Refusal, Shared, refuse};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Inner {
    /// The faults in force now (the ones that lasted their time are dropped).
    pub(crate) fn faults(&mut self) -> &[Fault] {
        let now = now();
        self.faults.retain(|f| f.until.is_none_or(|u| u > now));
        &self.faults
    }

    fn fault(&mut self, kind: FaultKind, target: Option<&str>) -> Option<Fault> {
        self.faults()
            .iter()
            .find(|f| f.kind == kind && (target.is_none() || f.target.as_deref() == target))
            .cloned()
    }

    /// The agent is cut off: nothing it says is heard.
    pub(crate) fn unheard(&mut self, agent: usize) -> bool {
        let name = self.agents[agent].name.clone();
        self.fault(FaultKind::MachineOffline, Some(&name)).is_some()
    }

    /// The agent gets no new job.
    pub(crate) fn sidelined(&mut self, agent: usize) -> bool {
        let name = self.agents[agent].name.clone();
        self.unheard(agent)
            || self
                .fault(FaultKind::MachineUnhealthy, Some(&name))
                .is_some()
    }

    pub(crate) fn disk_full(&mut self) -> bool {
        self.fault(FaultKind::DiskFull, None).is_some()
    }
}

/// The job as it will run, with the job faults in force.
pub(crate) fn faulted(faults: &[Fault], mut job: PlannedJob) -> PlannedJob {
    let names = [job.job.clone(), job.id.clone()];
    let hit = |f: &&Fault| f.target.as_ref().is_some_and(|t| names.contains(t));
    {
        for f in faults.iter().filter(hit) {
            match f.kind {
                FaultKind::JobTimeout => {
                    job.timeout = Some(1);
                    job.actions.insert(
                        0,
                        Action::Run {
                            name: None,
                            command: "echo 'RUNIX LAB: fault injected: this job runs out of time' && sleep 600".into(),
                            with: Default::default(),
                            when: Default::default(),
                        },
                    );
                }
                FaultKind::JobFail => {
                    let code = f.code.unwrap_or(1);
                    job.actions.insert(
                        0,
                        Action::Run {
                            name: None,
                            command: format!(
                                "echo 'RUNIX LAB: fault injected: this job fails with exit code {code}' >&2; exit {code}"
                            ),
                            with: Default::default(),
                            when: Default::default(),
                        },
                    );
                }
                _ => {}
            }
        }
    }
    job
}

/// Every answer comes late while a latency fault is in force.
pub(crate) async fn latency(
    State(server): State<Shared>,
    request: Request,
    next: Next,
) -> Response {
    let delay = if server.config.lab {
        server
            .inner
            .lock()
            .await
            .fault(FaultKind::NetworkLatency, None)
            .and_then(|f| f.ms)
    } else {
        None
    };
    if let Some(ms) = delay {
        tokio::time::sleep(Duration::from_millis(ms.min(60_000))).await;
    }
    next.run(request).await
}

fn allowed(server: &crate::Server, headers: &HeaderMap) -> Result<(), Refusal> {
    server.user(headers)?;
    if server.config.lab {
        Ok(())
    } else {
        Err(refuse(
            StatusCode::NOT_FOUND,
            "faults are for RUNIX LAB only: this server was not started with --lab",
        ))
    }
}

/// `GET /api/v1/lab/faults`.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = allowed(&server, &headers) {
        return r.into_response();
    }
    Json(server.inner.lock().await.faults().to_vec()).into_response()
}

/// `POST /api/v1/lab/faults`.
pub(crate) async fn inject(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<FaultRequest>,
) -> Response {
    if let Err(r) = allowed(&server, &headers) {
        return r.into_response();
    }
    let needs_target = matches!(
        request.kind,
        FaultKind::MachineOffline
            | FaultKind::MachineUnhealthy
            | FaultKind::JobTimeout
            | FaultKind::JobFail
    );
    if needs_target && request.target.as_deref().is_none_or(str::is_empty) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "this fault needs a target: an agent or a job",
        )
        .into_response();
    }
    let until = match &request.duration {
        Some(d) => match runix_workflow::units::parse_duration(d) {
            Ok(secs) => Some(now() + secs),
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e).into_response(),
        },
        None => None,
    };
    let mut inner = server.inner.lock().await;
    let id = inner.faults.iter().map(|f| f.id).max().unwrap_or(0) + 1;
    let fault = Fault {
        id,
        kind: request.kind,
        target: request.target,
        ms: match request.kind {
            FaultKind::NetworkLatency => Some(request.ms.unwrap_or(500)),
            _ => None,
        },
        code: match request.kind {
            FaultKind::JobFail => Some(request.code.unwrap_or(1)),
            _ => None,
        },
        since: now(),
        until,
    };
    inner.faults.push(fault.clone());
    (StatusCode::CREATED, Json(fault)).into_response()
}

/// `DELETE /api/v1/lab/faults`: every fault cleared.
pub(crate) async fn clear(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = allowed(&server, &headers) {
        return r.into_response();
    }
    server.inner.lock().await.faults.clear();
    server.waits.look();
    StatusCode::NO_CONTENT.into_response()
}
