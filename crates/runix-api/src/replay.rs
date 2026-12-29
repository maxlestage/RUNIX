//! Replays: a past pipeline run again at the same commit with the same plan (the
//! inputs, matrix values and conditions as they were declared), then compared with it,
//! job by job: the same result? the same artifacts, byte for byte (by SHA-256)? and,
//! for context, which tools or system changed on the machine that ran it. The toolchains
//! of its jobs are installed at the versions the original was given, not at what
//! `lts` or `22` means by then. An artifact that differs says where, from the files the
//! server keeps: its first line that differs, the entries of an archive that changed
//! (or only their date), or its first byte that differs. A job that kept no file is not
//! called reproducible: nothing of what it built was compared.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_artifacts::diff::Difference;
use runix_executor::Status;
use runix_runner::protocol::{
    Comparison, JobComparison, JobState, JobView, Rebuild, Replaying, Submitted, Verdict,
};
use runix_workflow::PlannedJob;

use crate::{Job, Pipeline, Shared, refuse, settle, view};

/// How a job ended, its step called as its workflow does.
pub(crate) fn ended(status: &Status, planned: &PlannedJob) -> String {
    match status {
        Status::Failed { step, code } => match code {
            Some(code) => format!("failed at {} (exit code {code})", planned.step(*step)),
            None => format!("failed at {}", planned.step(*step)),
        },
        Status::TimedOut { step } => format!("out of time at {}", planned.step(*step)),
        other => describe(other),
    }
}

pub(crate) fn describe(status: &Status) -> String {
    match status {
        Status::Passed => "passed".into(),
        Status::Failed { step, code } => match code {
            Some(code) => format!("failed at step {step} (exit code {code})"),
            None => format!("failed at step {step}"),
        },
        Status::TimedOut { step } => format!("out of time at step {step}"),
        Status::Simulated => "simulated".into(),
        Status::Skipped(why) => format!("skipped ({why})"),
        Status::Unavailable(why) => format!("unavailable ({why})"),
        Status::WaitingApproval => "waiting for approval".into(),
        Status::Reused(run) => format!("reused from #{run}"),
        Status::Cancelled(why) if why == "cancelled" => why.clone(),
        Status::Cancelled(why) => format!("cancelled ({why})"),
    }
}

/// The files it kept: the SHA-256 of each, and whether it is a program.
fn files(job: &JobView) -> BTreeMap<String, (String, Option<bool>)> {
    job.artifacts
        .iter()
        .flat_map(|a| {
            a.files.iter().map(move |f| {
                let name = format!("{}/{}", a.name, f.path);
                (name, (f.sha256.clone(), f.executable))
            })
        })
        .collect()
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

/// Where the files of these two SHA-256 differ, read from `store` (each up to
/// [`runix_artifacts::diff::LIMIT`]); none when one of them is not there to read.
pub(crate) fn explained(
    store: &runix_artifacts::Store,
    before: &str,
    after: &str,
) -> Option<Difference> {
    let read = |sha: &str| -> Option<Vec<u8>> {
        if store.size(sha)? > runix_artifacts::diff::LIMIT {
            return None;
        }
        std::fs::read(store.checked(sha).ok()?).ok()
    };
    runix_artifacts::diff::difference(&read(before)?, &read(after)?)
}

/// One job of a replay against the same job of the original; `explain` says where two
/// files (by their SHA-256) differ, when it can.
pub(crate) fn compare_job(
    original: &JobView,
    replay: &JobView,
    explain: &dyn Fn(&str, &str) -> Option<Difference>,
) -> JobComparison {
    let machines: Vec<String> = [&original.agent, &replay.agent]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let machines = if machines.len() == 2 {
        machines
    } else {
        Vec::new()
    };
    let (JobState::Done(before), JobState::Done(after)) = (&original.state, &replay.state) else {
        return JobComparison {
            id: replay.id.clone(),
            verdict: Verdict::Pending,
            differences: Vec::new(),
            causes: Vec::new(),
            machines,
        };
    };
    let mut differences = Vec::new();
    // Answered from the cache, it passed as when it ran, but gives no file.
    let reused = |status: &Status| matches!(status, Status::Reused(_));
    let cached = reused(before) || reused(after);
    // The same kind of result (a failure at another step is another result).
    let passed = |status: &Status| matches!(status, Status::Passed | Status::Reused(_));
    let same_result = before == after || passed(before) && passed(after);
    if !same_result {
        differences.push(format!(
            "result: {} → {}",
            describe(before),
            describe(after)
        ));
    }
    let (a, b) = (files(original), files(replay));
    let mut causes: Vec<String> = Vec::new();
    let compared = !a.is_empty() || !b.is_empty();
    let mut same = true;
    if cached && compared {
        differences.push(format!(
            "result: {} → {}: a job answered from the cache gives no file to compare",
            describe(before),
            describe(after)
        ));
    }
    for (path, sha) in a.iter().filter(|_| !cached) {
        let (sha, runs) = sha;
        match b.get(path) {
            Some((other, _)) if other != sha => {
                same = false;
                let why = explain(sha, other);
                differences.push(format!(
                    "artifact {path}: sha256 {} → {}{}",
                    short(sha),
                    short(other),
                    why.as_ref()
                        .map_or(String::new(), |why| format!(" · {}", why.said))
                ));
                for cause in why.into_iter().flat_map(|w| w.causes) {
                    if !causes.contains(&cause) {
                        causes.push(cause);
                    }
                }
            }
            // A program that no longer runs is not the same program.
            Some((_, other)) if runs.is_some() && other.is_some() && runs != other => {
                same = false;
                let say = |runs: &Option<bool>| match runs {
                    Some(true) => "a program",
                    _ => "not a program",
                };
                differences.push(format!(
                    "artifact {path}: the same bytes, {} → {} (its x mode)",
                    say(runs),
                    say(other)
                ));
            }
            None => {
                same = false;
                differences.push(format!("artifact {path}: missing in the replay"));
            }
            _ => {}
        }
    }
    for path in b.keys().filter(|p| !cached && !a.contains_key(*p)) {
        same = false;
        differences.push(format!("artifact {path}: new in the replay"));
    }
    // Tools: context, not a difference of the result.
    let tools = |job: &JobView| -> BTreeMap<String, String> {
        job.tools
            .iter()
            .map(|t| (t.name.clone(), t.version.clone()))
            .collect()
    };
    let (ta, tb) = (tools(original), tools(replay));
    for (name, version) in &ta {
        match tb.get(name) {
            Some(other) if other != version => {
                differences.push(format!("tool {name}: {version} → {other}"));
            }
            None if !tb.is_empty() => differences.push(format!("tool {name}: no longer there")),
            _ => {}
        }
    }
    if !ta.is_empty() {
        for name in tb.keys().filter(|n| !ta.contains_key(*n)) {
            differences.push(format!("tool {name}: new ({})", tb[name]));
        }
    }
    // Its toolchains: the replay installs the versions of the original; another one
    // means it could not.
    for used in &original.toolchains {
        if let Some(other) = replay
            .toolchains
            .iter()
            .find(|t| t.language == used.language)
            .filter(|t| t.version != used.version)
        {
            differences.push(format!(
                "toolchain {}: {} → {}",
                used.language, used.version, other.version
            ));
        }
    }
    // `Ubuntu 24.04 x86_64`: a program built for another architecture has other bytes.
    let architecture = |tools: &BTreeMap<String, String>| {
        let system = tools.get("system")?;
        system.rsplit(' ').next().map(str::to_owned)
    };
    let elsewhere = matches!((architecture(&ta), architecture(&tb)), (Some(x), Some(y)) if x != y);
    let verdict = if !same_result {
        Verdict::Different
    } else if !compared {
        Verdict::NothingToCompare
    } else if cached || !same && elsewhere {
        Verdict::NotComparable
    } else if same {
        Verdict::Identical
    } else {
        Verdict::Different
    };
    JobComparison {
        id: replay.id.clone(),
        verdict,
        differences,
        causes,
        machines,
    }
}

/// A replay against its original, its artifacts that differ read from `store`.
///
/// Two files of many megabytes, archives maybe, take a while to compare: done aside, not
/// while the state is locked; one comparison at a time, for the memory it takes; and no
/// more of them than [`MOST_READ`] at once. Those left are said to differ, not where.
pub(crate) async fn comparison(pair: Pair, server: &crate::Server) -> Comparison {
    let store = server.store.clone();
    crate::aside(move || explained_all(&pair, &store)).await
}

/// The most read from the store to say where the files of a replay differ.
const MOST_READ: u64 = 256 << 20;

fn explained_all(pair: &Pair, store: &runix_artifacts::Store) -> Comparison {
    // Two files differ the same way each time a page is shown: read once.
    type Known = std::collections::HashMap<(String, String), Option<Difference>>;
    static KNOWN: std::sync::Mutex<Option<Known>> = std::sync::Mutex::new(None);
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let left = std::cell::Cell::new(MOST_READ);
    pair.compared(&|a, b| {
        let pair = (a.to_owned(), b.to_owned());
        let known = |f: &mut dyn FnMut(&mut Known) -> Option<Option<Difference>>| {
            let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
            f(known.get_or_insert_default())
        };
        if let Some(found) = known(&mut |k| k.get(&pair).cloned()) {
            return found;
        }
        let size = |sha: &str| store.size(sha).unwrap_or(0);
        if size(a).max(size(b)) <= runix_artifacts::diff::LIMIT {
            left.set(left.get().checked_sub(size(a) + size(b))?);
        }
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let found = explained(store, a, b);
        // A file that could not be read may be there next time.
        if found.is_some() {
            known(&mut |k| {
                if k.len() >= 512 {
                    k.clear();
                }
                k.insert(pair.clone(), found.clone());
                None
            });
        }
        found
    })
}

/// [`comparison`], with another way to say where two files differ, and why.
pub(crate) fn compare(
    original: &Pipeline,
    replay: &Pipeline,
    explain: &dyn Fn(&str, &str) -> Option<Difference>,
) -> Comparison {
    Pair::of(original, replay).compared(explain)
}

/// A replay and its original, taken from the state to be compared outside of its lock.
pub(crate) struct Pair {
    original: crate::PipelineView,
    replay: crate::PipelineView,
    /// Which jobs of the original are to be reproducible.
    reproducible: Vec<bool>,
    /// The first job of the original the replay has.
    first: usize,
}

impl Pair {
    pub(crate) fn of(original: &Pipeline, replay: &Pipeline) -> Pair {
        Pair {
            original: view(original),
            replay: view(replay),
            reproducible: original.plan.jobs.iter().map(|j| j.reproducible).collect(),
            // One job of it alone, or all of them in their order.
            first: replay.rebuild.as_ref().and_then(|r| r.job).unwrap_or(0),
        }
    }

    /// The replay `id` and its original, both known.
    pub(crate) fn find(inner: &crate::Inner, id: u64) -> Option<Pair> {
        let replay = inner.pipelines.iter().find(|p| p.id == id)?;
        let original = replay.replay_of?;
        let original = inner.pipelines.iter().find(|p| p.id == original)?;
        Some(Pair::of(original, replay))
    }

    fn compared(&self, explain: &dyn Fn(&str, &str) -> Option<Difference>) -> Comparison {
        let (a, b) = (&self.original, &self.replay);
        let jobs: Vec<JobComparison> = a
            .jobs
            .iter()
            .zip(&self.reproducible)
            .skip(self.first)
            .zip(&b.jobs)
            .map(|((x, reproducible), y)| {
                let mut job = compare_job(x, y, explain);
                if *reproducible
                    && matches!(job.verdict, Verdict::Identical | Verdict::Different)
                    && !(x.clean && y.clean)
                {
                    job.verdict = Verdict::NotComparable;
                    job.differences.push(
                    "not both built from nothing: an agent does not know `reproducible:`, update it"
                        .into(),
                );
                }
                job
            })
            .collect();
        let any = |verdict: Verdict| jobs.iter().any(|j| j.verdict == verdict);
        let reproducible = if any(Verdict::Pending) {
            None
        } else if any(Verdict::Different) {
            Some(false)
        } else if any(Verdict::NotComparable) {
            None
        } else {
            any(Verdict::Identical).then_some(true)
        };
        Comparison {
            pipeline: b.id,
            original: a.id,
            reproducible,
            jobs,
        }
    }
}

/// The plan of `original` with the toolchains of each job at the very versions it was
/// given (`node: lts` → `node: 22.12.0`): a replay installs those, whatever is newest by
/// then. A job that got none (it did not run, or was reused) keeps what it asked for.
pub(crate) fn pinned(original: &Pipeline) -> runix_workflow::Plan {
    let mut plan = runix_workflow::Plan::clone(&original.plan);
    for (planned, job) in plan.jobs.iter_mut().zip(&original.jobs) {
        for used in &job.toolchains {
            if let Some(version) = planned.toolchains.get_mut(&used.language) {
                // One its commit locks is given again by the lock, as it is asked for.
                if !used.locked {
                    *version = match &used.build {
                        Some(build) => format!("{}+{build}", used.version),
                        None => used.version.clone(),
                    };
                }
            }
        }
    }
    plan
}

/// `original` run again as `asked`: its id is to be given, and it is to be settled.
/// Without its approvals.
pub(crate) fn again(original: &Pipeline, asked: Rebuild) -> Pipeline {
    let mut plan = pinned(original);
    // Built again, not taken from what an earlier run left.
    for job in &mut plan.jobs {
        job.cache = None;
        job.folders = None;
    }
    if let Some(job) = asked.job {
        let given = runix_workflow::outputs::given(&plan.jobs, job, |n| {
            original.jobs.get(n).map(|j| &j.outputs)
        });
        let given: Vec<(String, String)> = given
            .into_iter()
            .map(|(_, name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        let mut alone = plan.jobs.swap_remove(job);
        // Those before it do not run again: what they gave then.
        alone.env.extend(given);
        alone.condition = None;
        alone.when = Default::default();
        alone.needs.clear();
        crate::received::apart(&mut alone, original.id);
        alone.stage = 0;
        plan.jobs = vec![alone];
        plan.stages = vec![vec![0]];
        plan.fast_finish = false;
        plan.concurrency = None;
    }
    let mut source = original.source.clone();
    // The commit a branch was at then, when the server saw it.
    if let Some(commit) = original.proven.as_ref().and_then(|p| p.commit()) {
        source.revision = commit.to_owned();
    }
    Pipeline {
        id: 0,
        source,
        branch: original.branch.clone(),
        tag: original.tag.clone(),
        jobs: plan.jobs.iter().map(|_| Job::queued()).collect(),
        plan: std::sync::Arc::new(plan),
        approve: Vec::new(),
        replay_of: Some(original.id),
        rebuild: (asked != Rebuild::default()).then_some(asked),
        stored: false,
        done: false,
        created: std::time::SystemTime::now(),
        traced: false,
        paused: false,
        held: false,
        pull_request: original.pull_request,
        base: None,
        target: original.target.clone(),
        over: original.over,
        changes: None,
        fork: original.fork,
        status_url: None,
        comments_url: None,
        workflow: None,
        // Of the same workflow, at the same commit.
        proven: original.proven.clone(),
        attested: None,
        sealed: false,
        proven_saved: false,
        untold: Default::default(),
        asked: None,
    }
}

/// A new pipeline replaying `id` as `asked`, for `who`; its id. Its manual jobs keep the
/// approvals they had when `who` may approve; otherwise they wait again: a replay is no way
/// to run what one may not approve.
pub(crate) async fn start(
    server: &crate::Server,
    id: u64,
    asked: &Replaying,
    who: &runix_auth::Identity,
    with_key: Option<crate::idempotency::Asked>,
) -> Result<(u64, usize), crate::Refusal> {
    let approve_forks = server.rules().approve_forks;
    let mut inner = server.inner.lock().await;
    let original = inner
        .pipelines
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such pipeline"))?;
    let wrong = |why: String| Err(refuse(StatusCode::BAD_REQUEST, why));
    if let Some(name) = &asked.on
        && !inner.agents.iter().any(|a| a.name == *name)
    {
        return wrong(format!("no agent is named `{name}`"));
    }
    if asked.on.is_some() && asked.elsewhere {
        return wrong("on one agent, or elsewhere: not both".into());
    }
    let job = match &asked.job {
        None => None,
        Some(name) => {
            let jobs = original.plan.jobs.iter().enumerate();
            let whole = jobs.clone().find(|(_, j)| j.id == *name).map(|(i, _)| i);
            let named: Vec<usize> = jobs
                .filter(|(_, j)| j.job == *name)
                .map(|(i, _)| i)
                .collect();
            match (whole, named.as_slice()) {
                (Some(i), _) | (None, &[i]) => Some(i),
                (None, []) => return wrong(format!("pipeline #{id} has no job `{name}`")),
                (None, _) => {
                    return wrong(format!(
                        "`{name}` is {} jobs of a matrix: name one, as `{}`",
                        named.len(),
                        original.plan.jobs[named[0]].id
                    ));
                }
            }
        }
    };
    let away_from = if asked.elsewhere {
        let jobs = original.jobs.iter().map(|j| j.agent.clone()).enumerate();
        jobs.filter(|(i, _)| job.is_none_or(|j| j == *i))
            .map(|(_, a)| a)
            .collect()
    } else {
        Vec::new()
    };
    let mut pipeline = again(
        original,
        Rebuild {
            job,
            on: asked.on.clone(),
            away_from,
            automatic: false,
        },
    );
    if who.role.can(runix_auth::Permission::Approve) {
        pipeline.approve = original.approve.clone();
    }
    // The code of a fork, run again: it waits for an approval again.
    pipeline.paused = original.fork && approve_forks;
    pipeline.held = pipeline.paused;
    settle(&mut pipeline);
    let new = inner.pipelines.last().map_or(1, |p| p.id + 1);
    pipeline.id = new;
    pipeline.asked = with_key.map(|k| k.0);
    let count = pipeline.jobs.len();
    inner.keep(pipeline);
    inner.explain();
    server.persist(&mut inner).await;
    Ok((new, count))
}

/// `POST /api/v1/pipelines/{id}/replay`, with a [`Replaying`] or nothing.
pub(crate) async fn replay(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    with_key: Option<axum::Extension<crate::idempotency::Asked>>,
    body: axum::body::Bytes,
) -> Response {
    let who = match crate::access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let asked = if body.is_empty() {
        Replaying::default()
    } else {
        // `null` is nothing too: what the `runix` before this word sends.
        match serde_json::from_slice::<Option<Replaying>>(&body) {
            Ok(asked) => asked.unwrap_or_default(),
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        }
    };
    match start(&server, id, &asked, &who, with_key.map(|k| k.0)).await {
        Ok((pipeline, jobs)) => {
            (StatusCode::CREATED, Json(Submitted { pipeline, jobs })).into_response()
        }
        Err(refusal) => refusal.into_response(),
    }
}

/// `GET /api/v1/pipelines/{id}/compare`.
pub(crate) async fn compared(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let pair = {
        let inner = server.inner.lock().await;
        if !inner.pipelines.iter().any(|p| p.id == id) {
            return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
        }
        Pair::find(&inner, id)
    };
    let Some(pair) = pair else {
        return refuse(StatusCode::BAD_REQUEST, "this pipeline is not a replay").into_response();
    };
    Json(comparison(pair, &server).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use runix_runner::protocol::{StoredArtifact, StoredFile, Tool};

    /// Files the server does not hold: no detail.
    fn none(_: &str, _: &str) -> Option<Difference> {
        None
    }

    fn job(state: JobState, files: &[(&str, &str)], tools: &[(&str, &str)]) -> JobView {
        JobView {
            allow_failure: false,
            step_name: None,
            id: "build".into(),
            state,
            agent: None,
            attempts: 1,
            waiting: None,
            artifacts: vec![StoredArtifact {
                name: "dist".into(),
                files: files
                    .iter()
                    .map(|(p, s)| StoredFile {
                        hashes: Default::default(),
                        executable: None,
                        path: p.to_string(),
                        sha256: s.repeat(64 / s.len()),
                        size: 1,
                    })
                    .collect(),
                kept_at: None,
                expires_at: None,
                leaks: Vec::new(),
                signature: None,
            }],
            tools: tools
                .iter()
                .map(|(n, v)| Tool {
                    name: n.to_string(),
                    version: v.to_string(),
                })
                .collect(),
            tests: Vec::new(),
            coverage: None,
            findings: None,
            mutants: None,
            outputs: Default::default(),
            measures: None,
            runner: None,
            queued_at: None,
            ready_at: None,
            started_at: None,
            ended_at: None,
            cache: None,
            toolchains: Vec::new(),
            images: Vec::new(),
            clean: false,
            rebuilt: None,
            usage: None,
        }
    }

    #[test]
    fn same_result_and_same_bytes_is_identical_tool_changes_are_noted() {
        let passed = JobState::Done(Status::Passed);
        let a = job(passed.clone(), &[("app", "a")], &[("cargo", "1.90")]);
        let b = job(passed.clone(), &[("app", "a")], &[("cargo", "1.91")]);
        let c = compare_job(&a, &b, &none);
        assert_eq!(c.verdict, Verdict::Identical);
        assert_eq!(c.differences, ["tool cargo: 1.90 → 1.91"]);
    }

    #[test]
    fn other_bytes_or_another_result_is_different() {
        let passed = JobState::Done(Status::Passed);
        let a = job(passed.clone(), &[("app", "a"), ("old", "c")], &[]);
        let b = job(passed.clone(), &[("app", "b"), ("new", "d")], &[]);
        let c = compare_job(&a, &b, &none);
        assert_eq!(c.verdict, Verdict::Different);
        assert_eq!(
            c.differences,
            [
                "artifact dist/app: sha256 aaaaaaaaaaaa → bbbbbbbbbbbb",
                "artifact dist/old: missing in the replay",
                "artifact dist/new: new in the replay",
            ]
        );
        let failed = JobState::Done(Status::Failed {
            step: 2,
            code: Some(1),
        });
        let c = compare_job(&a, &job(failed, &[("app", "a"), ("old", "c")], &[]), &none);
        assert_eq!(c.verdict, Verdict::Different);
        assert_eq!(
            c.differences,
            ["result: passed → failed at step 2 (exit code 1)"]
        );
        let running = job(JobState::Running, &[], &[]);
        assert_eq!(compare_job(&a, &running, &none).verdict, Verdict::Pending);
    }

    #[test]
    fn a_job_that_kept_no_file_is_not_called_reproducible() {
        let mut ran = job(JobState::Done(Status::Passed), &[("app", "a")], &[]);
        let mut bare = ran.clone();
        bare.artifacts.clear();
        let c = compare_job(&bare, &bare, &none);
        assert_eq!(c.verdict, Verdict::NothingToCompare);
        assert!(c.machines.is_empty() && c.on().is_none());
        // Failed the same way, it kept nothing either; failed otherwise, it differs.
        let failed = |step| {
            let code = Some(1);
            let mut j = bare.clone();
            j.state = JobState::Done(Status::Failed { step, code });
            j
        };
        let c = compare_job(&failed(1), &failed(1), &none);
        assert_eq!(c.verdict, Verdict::NothingToCompare);
        assert_eq!(
            compare_job(&failed(1), &failed(2), &none).verdict,
            Verdict::Different
        );
        // Answered from the cache: as good as passed, and without a file.
        let mut reused = bare.clone();
        reused.state = JobState::Done(Status::Reused(7));
        assert_eq!(
            compare_job(&bare, &reused, &none).verdict,
            Verdict::NothingToCompare
        );
        let c = compare_job(&ran, &reused, &none);
        assert_eq!(c.verdict, Verdict::NotComparable);
        assert_eq!(
            c.differences,
            [
                "result: passed → reused from #7: a job answered from the cache gives no file to compare"
            ]
        );
        // The machines are said once both are known.
        ran.agent = Some("a".into());
        let mut other = ran.clone();
        assert_eq!(
            compare_job(&ran, &other, &none).on().unwrap(),
            "on a, the same machine"
        );
        other.agent = Some("b".into());
        assert_eq!(
            compare_job(&ran, &other, &none).on().unwrap(),
            "on a, then on b"
        );
    }

    #[test]
    fn other_bytes_on_another_architecture_are_not_a_difference() {
        let on = |machine: &str, bytes: &str| {
            let passed = JobState::Done(Status::Passed);
            job(passed, &[("app", bytes)], &[("system", machine)])
        };
        let (intel, arm) = ("Ubuntu 24.04 x86_64", "Ubuntu 24.04 aarch64");
        let verdict = |a, b| compare_job(&a, &b, &none).verdict;
        assert_eq!(
            verdict(on(intel, "a"), on(arm, "b")),
            Verdict::NotComparable
        );
        assert_eq!(verdict(on(intel, "a"), on(arm, "a")), Verdict::Identical);
        assert_eq!(
            verdict(on(intel, "a"), on("Ubuntu 26.04 x86_64", "b")),
            Verdict::Different
        );
    }

    #[test]
    fn another_version_of_a_toolchain_is_said() {
        let passed = JobState::Done(Status::Passed);
        let node = |version: &str| runix_executor::UsedToolchain {
            language: "node".into(),
            wanted: "22".into(),
            version: version.into(),
            ..Default::default()
        };
        let mut a = job(passed.clone(), &[("app", "a")], &[]);
        let mut b = a.clone();
        a.toolchains = vec![node("22.12.0")];
        b.toolchains = vec![node("22.12.0")];
        let same = compare_job(&a, &b, &none);
        assert_eq!(
            (same.verdict, same.differences.len()),
            (Verdict::Identical, 0)
        );
        b.toolchains = vec![node("22.13.1")];
        let c = compare_job(&a, &b, &none);
        assert_eq!(c.verdict, Verdict::Identical);
        assert_eq!(c.differences, ["toolchain node: 22.12.0 → 22.13.1"]);
    }
}
