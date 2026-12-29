//! What the measures of a job usually are (`measures:`): the median of the last runs of the
//! same job on the branch it is compared with, that a pull request targets or else its own.
//! And how each changed over the runs of a branch: a job that becomes a little slower each time
//! is never much slower than its last runs.

use std::collections::BTreeMap;
use std::fmt::Write;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_tests::measures::{self, Measure, Measures, NOTABLE, Point, Trend, value_text};
use runix_workflow::Action;
use serde::Deserialize;

use crate::{Pipeline, Shared, ui};

/// Where the results of a pipeline go, its commit and the merge request it is of aside: the
/// repository its forge has it in, that of the target for a pull request of a fork.
pub(crate) fn place(p: &Pipeline) -> Option<String> {
    let url = p.status_url.as_ref()?.split('?').next()?;
    Some(url.replace(&p.source.revision, ""))
}

pub(crate) fn same_project(a: &Pipeline, b: &Pipeline) -> bool {
    a.plan.name == b.plan.name
        && (a.source.repository == b.source.repository
            || place(a).is_some_and(|mine| place(b) == Some(mine)))
}

/// For each job of the pipeline at `p` that has a `measures:` step, what its measures
/// usually are.
pub(crate) fn usual(pipelines: &[Pipeline], p: usize) -> BTreeMap<usize, Vec<Measure>> {
    let pipeline = &pipelines[p];
    let measuring = (pipeline.plan.jobs.iter().enumerate())
        .filter(|(_, job)| (job.actions.iter()).any(|a| matches!(a, Action::Measures { .. })));
    let Some(branch) = pipeline.base.as_deref().or(pipeline.branch.as_deref()) else {
        return BTreeMap::new();
    };
    measuring
        .map(|(i, job)| {
            let runs = (pipelines.iter().rev())
                .filter(|p| p.id < pipeline.id && p.pull_request.is_none())
                .filter(|p| p.branch.as_deref() == Some(branch) && same_project(p, pipeline))
                .filter_map(|p| {
                    let at = p.plan.jobs.iter().position(|j| j.id == job.id)?;
                    p.jobs[at].measures.as_ref()
                });
            (i, measures::usual(runs))
        })
        .collect()
}

/// The measures of a pipeline that are not what they usually are, the worst first, with
/// their job and how much worse they are, in percent.
pub(crate) fn changed(pipeline: &Pipeline) -> Vec<(&str, &Measure, f64)> {
    let mut all: Vec<_> = (pipeline.plan.jobs.iter().zip(pipeline.jobs.iter()))
        .filter_map(|(planned, job)| Some((planned.id.as_str(), job.measures.as_ref()?)))
        .flat_map(|(id, m)| m.worst().into_iter().map(move |(m, worse)| (id, m, worse)))
        .filter(|(_, _, worse)| worse.abs() >= NOTABLE)
        .collect();
    all.sort_by(|a, b| b.2.total_cmp(&a.2));
    all
}

/// All the measures of a pipeline: its jobs that have some.
pub(crate) fn of(pipeline: &Pipeline) -> impl Iterator<Item = (&str, &Measures)> {
    (pipeline.plan.jobs.iter().zip(pipeline.jobs.iter()))
        .filter_map(|(planned, job)| Some((planned.id.as_str(), job.measures.as_ref()?)))
}

/// Which measures to look at.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Asked {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    job: Option<String>,
    /// A part of their name.
    #[serde(default)]
    name: Option<String>,
    /// Over how many of the last runs of each job.
    #[serde(default)]
    runs: Option<usize>,
}

/// What a form leaves empty is not asked.
fn set(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// The most trends told at once.
const TRENDS: usize = 1000;

/// How the measures `who` sees changed, the worst change first. A pull request is
/// not a run of its branch.
async fn trends(server: &Shared, who: &runix_auth::Identity, asked: &Asked) -> Vec<Trend> {
    let most = asked.runs.unwrap_or(50).clamp(2, 500);
    let part = set(&asked.name).map(str::to_lowercase);
    let project = set(&asked.project).map(str::to_owned);
    let inner = server.inner.lock().await;
    let mut jobs: BTreeMap<[&str; 4], Vec<(&Pipeline, &Measures)>> = BTreeMap::new();
    for p in inner.pipelines.iter().rev() {
        let repository = p.source.repository.as_str();
        let Some(branch) = p.branch.as_deref().filter(|_| p.pull_request.is_none()) else {
            continue;
        };
        if set(&asked.branch).is_some_and(|b| b != branch)
            || !who.covers(repository)
            || (project.as_ref())
                .is_some_and(|p| !runix_auth::covers(std::slice::from_ref(p), repository))
        {
            continue;
        }
        for (job, measures) in of(p) {
            if set(&asked.job).is_some_and(|j| j != job) {
                continue;
            }
            let runs = (jobs.entry([repository, &p.plan.name, branch, job])).or_default();
            if runs.len() < most {
                runs.push((p, measures));
            }
        }
    }
    let mut all = Vec::new();
    for ([repository, workflow, branch, job], runs) in jobs {
        let project = runix_auth::project_of(repository);
        // Those of the last run: a benchmark that is no more has no trend.
        let Some((_, last)) = runs.first() else {
            continue;
        };
        let wanted: BTreeMap<_, _> = (last.list.iter())
            .filter(|m| (part.as_ref()).is_none_or(|part| m.name.to_lowercase().contains(part)))
            .map(|m| ((&m.name, &m.unit, m.more_is_better), m))
            .collect();
        let mut points: BTreeMap<_, Vec<Point>> = BTreeMap::new();
        for (p, measures) in runs.iter().rev() {
            for m in &measures.list {
                let key = (&m.name, &m.unit, m.more_is_better);
                if wanted.contains_key(&key) {
                    points.entry(key).or_default().push(Point {
                        run: p.id,
                        commit: p.source.revision.clone(),
                        value: m.value,
                    });
                }
            }
        }
        for (key, points) in points {
            let of = [&project, workflow, branch, job];
            all.push(Trend::new(of, wanted[&key], points));
        }
    }
    drop(inner);
    all.sort_by(|a, b| b.drift().total_cmp(&a.drift()));
    all.truncate(TRENDS);
    all
}

/// `GET /api/v1/measures`: how what the jobs measured changed over the runs of each branch.
pub(crate) async fn list(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    Json(trends(&server, &who, &asked).await).into_response()
}

/// `GET /measures`: the same, as a page.
pub(crate) async fn page(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    const SHOWN: usize = 40;
    let mut inner = server.inner.lock().await;
    let Some(who) = ui::session(&server, &mut inner, &headers) else {
        return ui::to_login();
    };
    drop(inner);
    let all = trends(&server, &who, &asked).await;
    let mut body = String::from(
        "<a class=\"back\" href=\"/tests\">← Tests</a><h1>Measures</h1><p class=\"sub\">How what the jobs measured changed over the runs of each branch: the last runs against the first ones.</p><form class=\"filters four\" method=\"get\" action=\"/measures\">",
    );
    for (label, name, value) in [
        ("Project", "project", &asked.project),
        ("Branch", "branch", &asked.branch),
        ("Job", "job", &asked.job),
        ("Name", "name", &asked.name),
    ] {
        let _ = write!(
            body,
            "<label>{label}<input name=\"{name}\" value=\"{}\"></label>",
            ui::esc(set(value).unwrap_or_default())
        );
    }
    body.push_str("<button>Filter</button></form>");
    if all.is_empty() {
        body.push_str("<p class=\"empty\">Nothing measured: add a <code>measures:</code> step to a job that runs a benchmark or a load test.</p>");
    }
    if !all.is_empty() {
        body.push_str("<h2>The worst change first</h2>");
    }
    body.push_str("<ul class=\"list\">");
    for trend in all.iter().take(SHOWN) {
        card(&mut body, trend);
    }
    body.push_str("</ul>");
    if all.len() > SHOWN {
        let _ = write!(
            body,
            "<p class=\"meta\">And {} more: filter them, or ask <code>runix measures</code>.</p>",
            all.len() - SHOWN
        );
    }
    ui::page(StatusCode::OK, "Measures", false, true, &body)
}

/// A measure: what it became, its line over the runs, and its figures.
fn card(body: &mut String, trend: &Trend) {
    let _ = write!(
        body,
        "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span>",
        ui::esc(&trend.name)
    );
    if trend.drift() >= NOTABLE {
        ui::badge(body, ("bad", "worse"));
    } else if trend.drift() <= -NOTABLE {
        ui::badge(body, ("ok", "better"));
    }
    let _ = write!(
        body,
        "</div><p class=\"why\">{}</p><p class=\"meta\">{} · {} · {} · {}</p>",
        ui::esc(&trend.told()),
        ui::esc(&trend.project),
        ui::esc(&trend.workflow),
        ui::esc(&trend.branch),
        ui::esc(&trend.job)
    );
    if trend.points.len() > 1 {
        line(body, trend);
        body.push_str("<details><summary>Figures</summary><div class=\"scroll\"><table class=\"figs\"><thead><tr><th>Pipeline</th><th>Commit</th><th>Measure</th></tr></thead><tbody>");
        for point in trend.points.iter().rev() {
            let _ = write!(
                body,
                "<tr><td><a href=\"/pipelines/{0}\">#{0}</a></td><td>{1}</td><td>{2}</td></tr>",
                point.run,
                ui::esc(short(&point.commit)),
                ui::esc(&value_text(point.value, &trend.unit))
            );
        }
        body.push_str("</tbody></table></div></details>");
    }
    body.push_str("</li>");
}

fn short(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

/// The line of a measure over its runs, drawn by the server in SVG and stretched to the
/// width of the page: each run has its figures in a tooltip and opens its pipeline.
fn line(body: &mut String, trend: &Trend) {
    const WIDE: f64 = 10.0;
    const HIGH: f64 = 100.0;
    let values = trend.points.iter().map(|p| p.value);
    let (low, high) = values.fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(v), h.max(v)));
    // At least a tenth of the value each way: a change of nothing does not look like one.
    let room = ((high - low) * 0.1).max(high.abs().max(low.abs()) * 0.1);
    let room = if room > 0.0 { room } else { 1.0 };
    let bottom = if low >= 0.0 {
        (low - room).max(0.0)
    } else {
        low - room
    };
    let top = high + room;
    let y = |value: f64| HIGH - (value - bottom) / (top - bottom) * HIGH;
    let width = trend.points.len() as f64 * WIDE;
    let what = format!("{} over {} runs", trend.name, trend.points.len());
    let _ = write!(
        body,
        "<figure class=\"chart\"><div class=\"axis\"><span>{}</span></div><svg viewBox=\"0 0 {width} {HIGH}\" preserveAspectRatio=\"none\" role=\"img\" aria-label=\"{}\">",
        ui::esc(&value_text(top, &trend.unit)),
        ui::esc(&what)
    );
    let mut path = String::new();
    for (i, point) in trend.points.iter().enumerate() {
        let x = i as f64 * WIDE;
        let _ = write!(
            body,
            "<a href=\"/pipelines/{0}\"><g><title>#{0} · {1} · {2}</title><rect class=\"hit\" x=\"{x}\" y=\"0\" width=\"{WIDE}\" height=\"{HIGH}\"/></g></a>",
            point.run,
            ui::esc(short(&point.commit)),
            ui::esc(&value_text(point.value, &trend.unit))
        );
        let _ = write!(path, "{:.1},{:.2} ", x + WIDE / 2.0, y(point.value));
    }
    let _ = write!(
        body,
        "<polyline class=\"line\" points=\"{}\"/><line class=\"base\" x1=\"0\" y1=\"{HIGH}\" x2=\"{width}\" y2=\"{HIGH}\"/></svg><div class=\"axis\"><span>{}</span></div><div class=\"axis\"><span>#{}</span><span>#{}</span></div></figure>",
        path.trim_end(),
        ui::esc(&value_text(bottom, &trend.unit)),
        trend.points.first().map_or(0, |p| p.run),
        trend.points.last().map_or(0, |p| p.run)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_measure_is_drawn_over_its_runs_and_its_name_is_never_run() {
        let measure = measures::parse(r#"[{"name":"<script>a","value":1}]"#, &[]).unwrap();
        let points = |values: &[f64]| {
            (values.iter().zip(1..))
                .map(|(value, run)| Point {
                    run,
                    commit: "0123456789".into(),
                    value: *value,
                })
                .collect()
        };
        let of = ["acme/app", "ci", "main", "bench"];
        let drawn = |values: &[f64]| {
            let mut body = String::new();
            card(&mut body, &Trend::new(of, &measure.list[0], points(values)));
            assert!(!body.contains("<script"), "{body}");
            assert!(!body.contains("NaN") && !body.contains("inf"), "{body}");
            body
        };
        let body = drawn(&[100.0, 200.0]);
        // From 80 to 220: a tenth of the greatest value each way.
        assert!(body.contains("points=\"5.0,85.71 15.0,14.29\""), "{body}");
        assert!(body.contains("<a href=\"/pipelines/2\"><g><title>#2 · 01234567 · 200</title>"));
        assert!(body.contains(">worse<"), "{body}");
        assert!(!drawn(&[100.0]).contains("<svg"));
        // Nothing at all, and below nothing.
        drawn(&[0.0, 0.0]);
        drawn(&[-3.0, 5.0]);
    }
}
