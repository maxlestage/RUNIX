//! RUNIX LAB: faults injected into a running server, each one a command, easy to
//! script and to replay, with real effects: an agent no longer heard (its jobs go back
//! to the queue, or fail), a machine that gets no job or loses those it has, answers that
//! come late, never, or as errors, jobs that run out of time or of memory, or fail, a
//! storage, a cache, a registry or a database out of reach. Only on a server
//! started with `--lab`: never on a real one.

use std::time::Duration;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{FAULT_STEP, Fault, FaultKind, FaultRequest};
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
        use FaultKind::*;
        if self.faults().is_empty() {
            return false;
        }
        let name = self.agents[agent].name.clone();
        self.fault(SchedulerStopped, None).is_some()
            || [MachineOffline, MachineUnhealthy, MachineQuarantine]
                .into_iter()
                .any(|kind| self.fault(kind, Some(&name)).is_some())
    }

    pub(crate) fn disk_full(&mut self) -> bool {
        self.fault(FaultKind::DiskFull, None).is_some()
    }
}

/// The job as it will run, with the job faults in force: a first step that does what the
/// fault says, for real.
pub(crate) fn faulted(faults: &[Fault], mut job: PlannedJob) -> PlannedJob {
    let names = [job.job.clone(), job.id.clone()];
    let hit = |f: &&Fault| f.target.as_ref().is_some_and(|t| names.contains(t));
    for f in faults.iter().filter(hit) {
        let (said, then) = match f.kind {
            FaultKind::JobTimeout => {
                job.timeout = Some(1);
                ("this job runs out of time".to_owned(), "sleep 600".into())
            }
            FaultKind::JobFail => {
                let code = f.code.unwrap_or(1);
                (
                    format!("this job fails with exit code {code}"),
                    format!("exit {code}"),
                )
            }
            FaultKind::JobOutOfMemory => (
                "this job takes all the memory, and is killed: exit code 137".into(),
                "kill -9 $$".into(),
            ),
            FaultKind::JobPermissionDenied => (
                "this job runs what it may not: exit code 126".into(),
                // The `sh` of a Mac says 1 for it as long as it stops at an error.
                r#"set +e; f=$(mktemp); "$f"; code=$?; rm -f "$f"; exit $code"#.into(),
            ),
            FaultKind::JobDiskFull => (
                "the disk of this job is full: exit code 1".into(),
                "cat /dev/zero > /dev/full; exit 1".into(),
            ),
            FaultKind::JobOffline => {
                // Nothing listens there: what the steps download is refused at once.
                for name in ["http_proxy", "https_proxy", "all_proxy"] {
                    for name in [name.to_owned(), name.to_uppercase()] {
                        job.env.insert(name, "http://127.0.0.1:9".into());
                    }
                }
                for name in ["no_proxy", "NO_PROXY"] {
                    job.env.insert(name.into(), String::new());
                }
                job.policy
                    .push("RUNIX LAB: fault injected: this job downloads nothing".into());
                continue;
            }
            _ => continue,
        };
        job.actions.insert(
            0,
            Action::Run {
                name: None,
                command: format!("{FAULT_STEP}{said}'; {then}"),
                with: Default::default(),
                when: Default::default(),
            },
        );
    }
    job
}

/// Yes, `percent` times in a hundred.
fn drawn(percent: Option<u8>) -> bool {
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    u32::from_le_bytes(bytes) % 100 < u32::from(percent.unwrap_or(100))
}

/// What a request asks of the server that a fault may take away.
fn asked(path: &str) -> Option<(FaultKind, &'static str)> {
    if path.starts_with("/registry/") || path.starts_with("/v2/") {
        Some((FaultKind::RegistryUnavailable, "the package registry"))
    } else if path.contains("/folders") || path == runix_runner::protocol::CACHES {
        Some((FaultKind::CacheUnavailable, "the cache"))
    } else if path.contains("/artifacts") || path.contains("/blobs/") || path.ends_with("/archive")
    {
        Some((FaultKind::StorageUnavailable, "the storage of artifacts"))
    } else {
        None
    }
}

/// An answer that never comes whole: whoever waits for it only sees the connection cut.
fn cut() -> Response {
    let (sender, came) = tokio::io::duplex(1);
    drop(sender);
    let mut answer = Response::new(axum::body::Body::from_stream(
        tokio_util::io::ReaderStream::new(came),
    ));
    // Announced, and never sent.
    answer
        .headers_mut()
        .insert(axum::http::header::CONTENT_LENGTH, 1.into());
    answer
}

/// The faults every request goes through: late, cut, refused.
pub(crate) async fn disturbed(
    State(server): State<Shared>,
    request: Request,
    next: Next,
) -> Response {
    // What clears the faults is above them.
    if !server.config.lab || request.uri().path() == runix_runner::protocol::FAULTS {
        return next.run(request).await;
    }
    let faults = {
        let mut inner = server.inner.lock().await;
        let faults = inner.faults().to_vec();
        // A machine cut off: its agent sees its connections cut, and says nothing.
        if faults.iter().any(|f| f.kind == FaultKind::MachineOffline)
            && request.uri().path().starts_with("/api/v1/agents/")
            && let Ok(id) = inner.agent_id(request.headers())
            && let Some(me) = inner.agents.iter().position(|a| a.id == id)
            && inner.unheard(me)
        {
            return cut();
        }
        faults
    };
    if faults.is_empty() {
        return next.run(request).await;
    }
    let fault = |kind: FaultKind| faults.iter().find(|f| f.kind == kind);
    if let Some(ms) = fault(FaultKind::NetworkLatency).and_then(|f| f.ms) {
        tokio::time::sleep(Duration::from_millis(ms.min(60_000))).await;
    }
    if let Some(loss) = fault(FaultKind::NetworkLoss)
        && drawn(loss.percent)
    {
        if drawn(Some(50)) {
            let answer = next.run(request).await;
            // A request may have waited for a job until long after it ended.
            let mut inner = server.inner.lock().await;
            if inner.fault(FaultKind::NetworkLoss, None).is_none() {
                return answer;
            }
        }
        return cut();
    }
    let why = match asked(request.uri().path()) {
        _ if fault(FaultKind::ApiFailure).is_some_and(|f| drawn(f.percent)) => "the API",
        Some((kind, what)) if fault(kind).is_some() => what,
        _ => return next.run(request).await,
    };
    // Whoever sends a file reads no answer before its end.
    crate::arriving::rest(request.into_body()).await;
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("{why} is not available (RUNIX LAB: fault injected)"),
    )
    .into_response()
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
    let of_a_machine = request.kind.of_a_machine();
    if (of_a_machine || request.kind.of_a_job())
        && request.target.as_deref().is_none_or(str::is_empty)
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            "this fault needs a target: an agent or a job",
        )
        .into_response();
    }
    if request.percent.is_some_and(|p| !(1..=100).contains(&p)) {
        return refuse(StatusCode::BAD_REQUEST, "a share is from 1 to 100").into_response();
    }
    let until = match &request.duration {
        Some(d) => match runix_workflow::units::parse_duration(d) {
            Ok(secs) => Some(now() + secs),
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e).into_response(),
        },
        None => None,
    };
    if request.kind == FaultKind::DatabaseUnavailable {
        let Some(db) = &server.db else {
            return refuse(
                StatusCode::CONFLICT,
                "this server has no database to lose: its state is in memory",
            )
            .into_response();
        };
        db.lose(until.map_or(u64::MAX, |s| s * 1000));
    }
    let mut inner = server.inner.lock().await;
    let target = request.target.as_deref();
    let me = inner
        .agents
        .iter()
        .rposition(|a| Some(a.name.as_str()) == target);
    if of_a_machine && me.is_none() {
        return refuse(
            StatusCode::NOT_FOUND,
            format!("no agent {}", target.unwrap_or_default()),
        )
        .into_response();
    }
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
        percent: match request.kind {
            FaultKind::NetworkLoss => Some(request.percent.unwrap_or(20)),
            FaultKind::ApiFailure => Some(request.percent.unwrap_or(100)),
            _ => None,
        },
        since: now(),
        until,
    };
    inner.faults.push(fault.clone());
    if let Some(me) = me.filter(|_| fault.kind == FaultKind::MachineQuarantine) {
        let its = inner.agents[me].running.clone();
        inner.given_back(me, &its, "is in quarantine (RUNIX LAB: fault injected)");
        server.persist(&mut inner).await;
    }
    drop(inner);
    if let Some(until) = until {
        // The machines that wait for a job are looked at again once it is over.
        let server = server.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(until.saturating_sub(now()) + 1)).await;
            server.waits.look();
        });
    }
    (StatusCode::CREATED, Json(fault)).into_response()
}

/// `DELETE /api/v1/lab/faults`: every fault cleared.
pub(crate) async fn clear(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = allowed(&server, &headers) {
        return r.into_response();
    }
    // First: what waits for the database holds what comes next.
    if let Some(db) = &server.db {
        db.lose(0);
    }
    server.inner.lock().await.faults.clear();
    server.waits.look();
    StatusCode::NO_CONTENT.into_response()
}
