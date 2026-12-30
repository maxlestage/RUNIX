//! Pipeline simulation: a workflow played on the server as it is now, before it runs.
//! The plan the server would make of it (its jobs, their stages, what its conditions
//! skip), where each job would go among the machines registered (with the scheduler of
//! the server, and without those paused, reserved to others or not compliant), how long it
//! usually takes there and how it went lately (from what the server remembers of its
//! runs), the secrets it would not be given, and how long the whole would take. Nothing is
//! queued, nothing runs, nothing is kept.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{SimulatedJob, Simulation, Submit};
use runix_scheduler::{JobKey, Need, Placement, Slot};
use runix_workflow::{Context, Execution, Skip};

use crate::{
    Agent, Shared, access, among, includes, is_simulated, millis, refuse, room, with_reserved,
};

/// `POST /api/v1/pipelines/simulate`.
pub(crate) async fn simulate(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(mut request): Json<Submit>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    if runix_workflow::include::wanted(&request.workflow) {
        // The server reads the repository for who asks: only one of theirs.
        let asked = &request.source.repository;
        let read = match access::caller(&server, &headers).and_then(|w| access::within(&w, asked)) {
            Ok(_) => includes::submitted(&server, &request.source, &mut request.workflow).await,
            Err(refusal) => Err(refusal),
        };
        if let Err(refusal) = read {
            return refusal.into_response();
        }
    }
    let read = runix_workflow::parse(&request.workflow)
        .map_err(|e| e.problems())
        .and_then(|mut workflow| {
            runix_workflow::parameters::give(&mut workflow, &request.parameters)?;
            Ok(workflow)
        });
    let workflow = match read {
        Ok(w) => w,
        Err(problems) => {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, problems.join("\n")).into_response();
        }
    };
    // Of a repository of who asks only, as above.
    let theirs = access::caller(&server, &headers)
        .and_then(|who| access::within(&who, &request.source.repository))
        .is_ok();
    let context = Context {
        branch: request.branch.clone(),
        tag: request.tag.clone(),
        event: request.event.clone(),
        languages: match theirs {
            true => includes::languages(&server, &request.source, &workflow).await,
            false => None,
        },
    };
    let plan = runix_workflow::plan(&workflow, &context);
    let mut inner = server.inner.lock().await;
    // The machines as they are now: those gone quiet are offline.
    inner.sweep(server.config.offline_after);
    server.persist_quietly(&mut inner).await;
    let sidelined: Vec<bool> = (0..inner.agents.len())
        .map(|i| inner.sidelined(i))
        .collect();
    let inner = &*inner;
    let taken = room::taken(&inner.agents, &inner.pipelines);
    let running = crate::running_by_organisation(&inner.pipelines);
    let claims = room::claims(inner, &sidelined, &taken, &running);
    let claims = room::ahead(&claims, plan.priority);
    // The machines that may run its jobs, and why the others may not.
    let project = runix_auth::project_of(&request.source.repository);
    let slots = |simulated: bool| -> (Vec<Slot>, Vec<&Agent>, Vec<String>) {
        let (slots, agents): (Vec<Slot>, Vec<&Agent>) = inner
            .agents
            .iter()
            .enumerate()
            .filter(|(_, a)| is_simulated(a) == simulated)
            .map(|(i, a)| (a.slot(sidelined[i], taken[i]), a))
            .unzip();
        among(&slots, &agents, &project)
    };
    let (real, simulated) = (slots(false), slots(true));

    let mut problems = Vec::new();
    let mut notes = Vec::new();
    let mut jobs = Vec::new();
    let mut estimates: Vec<Option<u64>> = Vec::new();
    for planned in &plan.jobs {
        let key = JobKey {
            repository: request.source.repository.clone(),
            pipeline: plan.name.clone(),
            job: planned.id.clone(),
        };
        let sim = planned.execution == Execution::Simulated;
        let approved = request
            .approve
            .iter()
            .any(|a| a == "all" || *a == planned.job || *a == planned.id);
        let fate = match &planned.skip {
            Some(Skip::Condition(c)) => format!("skipped: if {c}"),
            Some(Skip::Dependency(other)) => format!("skipped: {other} will not run"),
            Some(Skip::Unaffected(why)) => format!("skipped: not affected: {why}"),
            None if planned.manual && !approved => "waits for an approval".into(),
            None => match (&planned.condition, planned.when) {
                (Some(c), _) => format!("decided then: if {c}"),
                (None, runix_workflow::When::Failure) => "runs only after a failure".into(),
                (None, _) => "runs".into(),
            },
        };
        let runs = planned.skip.is_none();
        let (slots, agents, others) = if sim { &simulated } else { &real };
        let need = Need::cloned(planned);
        let compatible: Vec<usize> = (0..slots.len())
            .filter(|&i| runix_scheduler::fits(&need, slots[i].profile).is_ok())
            .collect();
        let machines: Vec<String> = compatible.iter().map(|&i| agents[i].name.clone()).collect();
        let online = compatible.iter().filter(|&&i| slots[i].online).count();
        let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
        let known = inner.history.known(&key, &names);
        let (placement, on) = match room::place(&need, slots, agents, &known, claims) {
            Placement::On(slot) => (Some(names[slot].to_owned()), Some(names[slot])),
            Placement::Wait(why) | Placement::NoRoom(why) => (Some(format!("waits: {why}")), None),
            Placement::Nowhere(why) if sim && !others.is_empty() => (
                Some(format!(
                    "waits: {}",
                    with_reserved(why, slots, others.clone()).join("; ")
                )),
                None,
            ),
            Placement::Nowhere(why) if sim && crate::held_back(planned, agents) => {
                (Some(format!("waits: {}", why.join("; "))), None)
            }
            Placement::Nowhere(_) if sim => (
                Some(
                    "no simulated machine of this kind: marked simulated without being played"
                        .into(),
                ),
                None,
            ),
            Placement::Nowhere(why) => {
                if runs {
                    problems.push(format!(
                        "{}: no machine of the server can run it ({})",
                        planned.id,
                        with_reserved(why, slots, others.clone()).join("; ")
                    ));
                }
                (None, None)
            }
        };
        if runs && !sim && !machines.is_empty() && online == 0 {
            notes.push(format!(
                "{}: its machines ({}) are offline now",
                planned.id,
                machines.join(", ")
            ));
        }
        // The secrets it asks for, as they would be given to it.
        if runs
            && let Err(why) = crate::secrets::given(
                server.vault.as_ref(),
                &inner.secrets,
                &crate::secrets::Asking {
                    repository: &request.source.repository,
                    branch: request.branch.as_deref(),
                    environment: None,
                    pipeline: &plan.name,
                    job: &planned.id,
                    // A manual job gets it once a person approves it.
                    approved: planned.manual,
                },
                &planned.secrets,
            )
        {
            problems.push(format!("{}: {why}", planned.id));
        }
        // Its usual time where it would go, or else the fastest of its machines.
        let estimate = on
            .and_then(|m| inner.history.typical(&key, m))
            .or_else(|| {
                machines
                    .iter()
                    .filter_map(|m| inner.history.typical(&key, m))
                    .min()
            })
            .map(millis);
        let history = inner.history.record_of(&key).map(|r| {
            format!(
                "failed {} of its last {} run{}",
                r.failed,
                r.runs,
                if r.runs == 1 { "" } else { "s" }
            )
        });
        estimates.push(if runs && !sim { estimate } else { Some(0) });
        jobs.push(SimulatedJob {
            id: planned.id.clone(),
            stage: planned.stage,
            needs: planned
                .needs
                .iter()
                .map(|&n| plan.jobs[n].id.clone())
                .collect(),
            runner: planned.target.clone(),
            simulated: sim,
            fate,
            machines,
            online,
            placement: if runs { placement } else { None },
            estimate_ms: estimate,
            history,
            timeout: planned.timeout,
        });
    }

    // The longest chain of jobs, stage by stage.
    let mut finish = vec![0u64; plan.jobs.len()];
    for stage in &plan.stages {
        for &i in stage {
            let start = plan.jobs[i]
                .needs
                .iter()
                .map(|&n| finish[n])
                .max()
                .unwrap_or(0);
            finish[i] = start + estimates[i].unwrap_or(0);
        }
    }
    let running: Vec<usize> = (0..plan.jobs.len())
        .filter(|&i| plan.jobs[i].skip.is_none() && plan.jobs[i].execution == Execution::Real)
        .collect();
    let unknown = running.iter().filter(|&&i| estimates[i].is_none()).count();
    if unknown > 0 {
        notes.push(format!(
            "{unknown} job{} never passed on this server: {} not counted in the times",
            if unknown == 1 { "" } else { "s" },
            if unknown == 1 {
                "its time is"
            } else {
                "their times are"
            }
        ));
    }
    let machine_ms = running.iter().filter_map(|&i| estimates[i]).sum();
    let duration_ms = (unknown < running.len() || running.is_empty())
        .then(|| finish.iter().copied().max().unwrap_or(0));
    // Stage by stage, as the plan shows them.
    let mut jobs: Vec<Option<SimulatedJob>> = jobs.into_iter().map(Some).collect();
    let jobs = plan
        .stages
        .iter()
        .flatten()
        .filter_map(|&i| jobs.get_mut(i).and_then(Option::take))
        .collect();
    Json(Simulation {
        name: plan.name.clone(),
        stages: plan.stages.len(),
        jobs,
        problems,
        notes,
        duration_ms,
        machine_ms,
        unknown,
    })
    .into_response()
}
