//! The second build of a `reproducible:` job: once it passed, the server queues it again,
//! alone, at the same commit and with the same toolchains, on another machine when one can
//! run it; the files of the two are then compared, as those of a replay ([`crate::replay`]).
//! Never for the code of a fork, that would double its cost at will, and never for a
//! rebuild, a replay or a debug run: one build asks for one other, no more.
//!
//! Two builds by two machines of one owner, told by one server, are not two parties that
//! do not know each other: they show that the source gives these files, not that nobody
//! holds both machines.

use runix_runner::protocol::{Line, Rebuild, Rebuilt};
use runix_scheduler::{Need, Slot};
use runix_workflow::{Execution, Priority};

use crate::{Agent, Inner, Pipeline, Stream};

/// The machines a job of a replay may go to among `slots` (those of `agents`), when it was
/// asked for one of them or for another than the first time; none when any will do. With
/// why the others are left out.
pub(crate) fn chosen<'a, 'b>(
    pipeline: &Pipeline,
    job: usize,
    need: &Need,
    slots: &[Slot<'a>],
    agents: &[&'b Agent],
) -> Option<(Vec<Slot<'a>>, Vec<&'b Agent>, String)> {
    let asked = pipeline.rebuild.as_ref()?;
    let only = |keep: &dyn Fn(&Agent) -> bool| {
        slots
            .iter()
            .zip(agents)
            .filter(|(_, a)| keep(a))
            .map(|(s, a)| (s.clone(), *a))
            .unzip()
    };
    if let Some(name) = &asked.on {
        let (slots, agents) = only(&|a| a.name == *name);
        return Some((slots, agents, format!("asked to run on {name} only")));
    }
    let first = asked.away_from.get(job)?.as_ref()?;
    let project = runix_auth::project_of(&pipeline.source.repository);
    let another = slots.iter().zip(agents).any(|(s, a)| {
        a.name != *first
            && s.online
            && a.serves(&project)
            && runix_scheduler::fits(need, s.profile).is_ok()
    });
    if !another {
        return None;
    }
    let (slots, agents) = only(&|a| a.name != *first);
    Some((
        slots,
        agents,
        format!("it ran on {first} the first time: on another machine now"),
    ))
}

/// Queues the second build of `job`, that has just passed, when it asks for one.
pub(crate) fn queue(inner: &mut Inner, id: u64, job: usize) {
    let Some(p) = inner.pipeline(id) else {
        return;
    };
    let planned = &p.plan.jobs[job];
    if !planned.reproducible
        || planned.debug
        || planned.execution == Execution::Simulated
        || p.fork
        || p.replay_of.is_some()
    {
        return;
    }
    let ran = &p.jobs[job];
    let why_not = if !ran.clean {
        Some("reproducible: not built again: its agent does not know this word, update it")
    } else if ran.artifacts.is_empty() {
        Some("reproducible: not built again: it kept no file to compare")
    } else {
        None
    };
    if let Some(why) = why_not {
        p.jobs[job].log.push(Line::now(Stream::Runix, why));
        return;
    }
    let asked = Rebuild {
        job: Some(job),
        on: None,
        away_from: vec![ran.agent.clone()],
        automatic: true,
    };
    let mut again = crate::replay::again(p, asked);
    // After what people wait for.
    std::sync::Arc::make_mut(&mut again.plan).priority = Priority::Low;
    crate::settle(&mut again);
    let new = inner.pipelines.last().map_or(1, |p| p.id + 1);
    again.id = new;
    if let Some(p) = inner.pipeline(id) {
        p.jobs[job].log.push(Line::now(
            Stream::Runix,
            format!("reproducible: built again by pipeline #{new}, and compared"),
        ));
    }
    inner.keep(again);
    inner.explain();
}

/// Says in the log of the job that `id` built again what the comparison gave, once.
pub(crate) fn ended(inner: &mut Inner, id: u64) {
    let Some(p) = inner.pipelines.iter().find(|p| p.id == id && p.done) else {
        return;
    };
    let (Some(of), Some(job)) = (
        p.replay_of,
        p.rebuild
            .as_ref()
            .filter(|r| r.automatic)
            .and_then(|r| r.job),
    ) else {
        return;
    };
    let Some(original) = inner.pipelines.iter().find(|p| p.id == of) else {
        return;
    };
    let compared = crate::replay::compare(original, p, &|_, _| None);
    let Some(compared) = compared.jobs.first() else {
        return;
    };
    let line = format!(
        "reproducible: built again{} by pipeline #{id}: {}",
        compared.on().map_or(String::new(), |on| format!(" ({on})")),
        word(compared.verdict).1
    );
    if let Some(p) = inner.pipeline(of) {
        p.jobs[job].log.push(Line::now(Stream::Runix, line));
    }
}

/// The last second build of each job of `original`, in the order of its jobs.
pub(crate) fn of(inner: &Inner, original: &Pipeline) -> Vec<Option<Rebuilt>> {
    let mut found = vec![None; original.jobs.len()];
    if !original.plan.jobs.iter().any(|j| j.reproducible) {
        return found;
    }
    for p in &inner.pipelines {
        let Some(rebuild) = p.rebuild.as_ref().filter(|r| r.automatic) else {
            continue;
        };
        if p.replay_of != Some(original.id) {
            continue;
        }
        if let Some(place) = rebuild.job.and_then(|j| found.get_mut(j)) {
            // What differs is read on the page of the rebuild, from the files.
            let compared = crate::replay::compare(original, p, &|_, _| None);
            *place = compared.jobs.first().map(|c| Rebuilt {
                pipeline: p.id,
                agent: p.jobs.first().and_then(|j| j.agent.clone()),
                verdict: c.verdict,
            });
        }
    }
    found
}

/// The view of `pipeline`, with the second builds of its jobs, and how long it still has
/// to go.
pub(crate) fn view(
    inner: &Inner,
    pipeline: &Pipeline,
    brief: bool,
) -> runix_runner::protocol::PipelineView {
    let mut view = crate::viewed(pipeline, brief);
    for (job, rebuilt) in view.jobs.iter_mut().zip(of(inner, pipeline)) {
        job.rebuilt = rebuilt;
    }
    view.left_ms = crate::advice::left(inner, pipeline);
    view
}

/// The words of a verdict, for a page.
pub(crate) fn word(verdict: runix_runner::protocol::Verdict) -> (&'static str, &'static str) {
    use runix_runner::protocol::Verdict;
    match verdict {
        Verdict::Identical => ("ok", "identical"),
        Verdict::Different => ("bad", "different"),
        Verdict::NothingToCompare => ("off", "no file to compare"),
        Verdict::NotComparable => ("off", "not comparable"),
        Verdict::Pending => ("off", "pending"),
    }
}
