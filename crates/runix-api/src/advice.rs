//! What would make the pipelines faster, read from those the server keeps (see
//! [`runix_runner::advice`]); and how long a pipeline that runs still has to go.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::SystemTime;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_executor::Status;
use runix_runner::advice::{About, Advice, Ran, Run, advise, tool};
use runix_runner::efficiency::human;
use runix_runner::protocol::JobState;
use runix_workflow::{Action, Execution};

use crate::{Inner, Pipeline, Shared, millis, ui};

/// How many of the last runs of a workflow are read.
const RUNS: usize = 100;

/// `?project=acme/app&branch=main`.
#[derive(Default, serde::Deserialize)]
pub(crate) struct Asked {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    branch: Option<String>,
}

/// How a pipeline went.
fn run(p: &Pipeline, simulated: &dyn Fn(&str) -> bool) -> Run {
    let view = crate::view(p);
    let jobs = p.jobs.iter().zip(&p.plan.jobs).zip(&view.jobs);
    Run {
        pipeline: p.id,
        commit: p.source.revision.clone(),
        jobs: jobs
            .map(|((job, planned), seen)| {
                let reused = job.cache.as_ref().is_some_and(|c| c.reused.is_some());
                let real = planned.execution == Execution::Real
                    && !job.agent.as_deref().is_some_and(simulated);
                let ended = job.ended.map(crate::epoch_millis);
                let caches = planned.cache.is_some() || planned.folders.is_some();
                let mut downloads = BTreeMap::new();
                if !caches && real {
                    for step in runix_runner::phases::steps(&job.log, ended) {
                        if let Some(tool) = tool(&step.command) {
                            *downloads.entry(tool).or_default() += step.ms;
                        }
                    }
                }
                Ran {
                    id: planned.id.clone(),
                    job: planned.job.clone(),
                    needs: planned.needs.clone(),
                    passed: match &job.state {
                        JobState::Done(Status::Passed) if real && !reused => Some(true),
                        JobState::Done(Status::Failed { .. } | Status::TimedOut { .. }) if real => {
                            Some(false)
                        }
                        _ => None,
                    },
                    ms: job
                        .started
                        .zip(job.ended)
                        .and_then(|(from, to)| to.duration_since(from).ok())
                        .map_or(0, millis),
                    waited_ms: (real && !reused)
                        .then(|| Some(seen.started_at?.saturating_sub(seen.ready_at?)))
                        .flatten(),
                    runner: planned.target.clone(),
                    acts: planned.manual
                        || !planned.secrets.is_empty()
                        || planned.actions.iter().any(|a| {
                            matches!(
                                a,
                                Action::Artifact { .. }
                                    | Action::Plugin { .. }
                                    | Action::Federate { .. }
                                    | Action::Tests {
                                        artifact: Some(_),
                                        ..
                                    }
                            )
                        }),
                    caches,
                    downloads,
                }
            })
            .collect(),
    }
}

/// The advice on the pipelines `who` sees, what saves the most first.
fn given(inner: &Inner, who: &runix_auth::Identity, asked: &Asked) -> Vec<Advice> {
    let mut workflows: BTreeMap<(&str, &str), Vec<&Pipeline>> = BTreeMap::new();
    for p in inner.pipelines.iter().rev() {
        let repository = p.source.repository.as_str();
        if !p.done
            || p.alone()
            || !who.covers(repository)
            || asked.project.as_ref().is_some_and(|project| {
                !runix_auth::covers(std::slice::from_ref(project), repository)
            })
            || asked
                .branch
                .as_ref()
                .is_some_and(|b| p.branch.as_ref() != Some(b))
        {
            continue;
        }
        let runs = workflows.entry((repository, &p.plan.name)).or_default();
        if runs.len() < RUNS {
            runs.push(p);
        }
    }
    let simulated = |name: &str| {
        inner
            .agents
            .iter()
            .any(|a| a.name == name && crate::is_simulated(a))
    };
    let mut all: Vec<Advice> = workflows
        .into_iter()
        .flat_map(|((repository, name), mut pipelines)| {
            pipelines.reverse();
            let runs: Vec<Run> = pipelines.iter().map(|p| run(p, &simulated)).collect();
            advise(&runix_auth::project_of(repository), name, &runs)
        })
        .collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.saves_ms));
    all
}

/// `GET /api/v1/advice`: what would make the pipelines faster.
pub(crate) async fn list(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let inner = server.inner.lock().await;
    Json(given(&inner, &who, &asked)).into_response()
}

/// `GET /advice`: the same, as a page.
pub(crate) async fn page(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = ui::session(&server, &mut inner, &headers) else {
        return ui::to_login();
    };
    let all = given(&inner, &who, &asked);
    drop(inner);
    let mut body = String::from(
        "<a class=\"back\" href=\"/analytics\">← Analytics</a><h1>Advice</h1><p class=\"sub\">What would make the pipelines faster, read from how the last ones of each workflow went.</p>",
    );
    if all.is_empty() {
        body.push_str("<p class=\"empty\">Nothing to say: either all is well, or there are too few runs yet to tell.</p>");
    } else {
        body.push_str("<h2>What saves the most first</h2><ul class=\"list\">");
        for a in &all {
            let _ = write!(
                body,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
                ui::esc(&a.of)
            );
            let class = if a.about == About::Slower {
                "bad"
            } else {
                "wait"
            };
            ui::badge(&mut body, (class, a.about.name()));
            let _ = write!(
                body,
                "</div><p class=\"why\">{}</p><p>{}</p><p class=\"meta\">{} · {} · saves {}{}",
                ui::esc(&a.seen),
                ui::esc(&a.then),
                ui::esc(&a.repository),
                ui::esc(&a.workflow),
                human(a.saves_ms),
                if a.machine { " of machine time" } else { "" },
            );
            if let Some(pipeline) = a.pipeline {
                let _ = write!(
                    body,
                    " · <a href=\"/pipelines/{pipeline}\">since #{pipeline}</a>"
                );
            }
            body.push_str("</p></li>");
        }
        body.push_str("</ul>");
    }
    ui::page(StatusCode::OK, "Advice", false, true, &body)
}

/// How long the pipeline still has to go, in milliseconds, if its jobs take what they
/// usually do and none waits for a machine; none when one of them passed too few times to
/// tell, or when nothing is left.
pub(crate) fn left(inner: &Inner, p: &Pipeline) -> Option<u64> {
    if p.done || p.paused {
        return None;
    }
    let now = SystemTime::now();
    let mut finish = vec![0u64; p.jobs.len()];
    for &i in p.plan.stages.iter().flatten() {
        let (job, planned) = (&p.jobs[i], &p.plan.jobs[i]);
        if matches!(job.state, JobState::Done(_)) {
            continue;
        }
        if planned.execution != Execution::Real {
            return None;
        }
        let usual = millis(inner.history.usual(&crate::job_key(p, i))?);
        finish[i] = if job.state == JobState::Running {
            let ran = job.started.and_then(|s| now.duration_since(s).ok());
            usual.saturating_sub(ran.map_or(0, millis))
        } else {
            let start = planned.needs.iter().map(|&n| finish[n]).max();
            start.unwrap_or(0) + usual
        };
    }
    finish.into_iter().max().filter(|ms| *ms > 0)
}
