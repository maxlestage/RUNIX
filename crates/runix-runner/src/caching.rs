//! Cache intelligence: from the pipelines of a server, over a period, how the cache of
//! each job that keeps one did: how often its result was reused (on the same machine,
//! or from another one through the server), the machine time that saved, how often it
//! ran anyway and why (no earlier result, its steps changed, its inputs changed, an
//! expired result), and the input files that invalidate the caches the most. Where a
//! job is rarely reused, the report says what keeps invalidating it.

use std::collections::BTreeMap;

use runix_cache::{Cause, Note};
use serde::{Deserialize, Serialize};

use crate::protocol::PipelineView;

/// A name, and how many times it came up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    pub name: String,
    pub count: usize,
}

/// How the cache of one job did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCache {
    pub repository: String,
    pub pipeline: String,
    pub job: String,
    /// Its runs in the period that consulted the cache.
    pub runs: usize,
    /// Reused: the earlier result was handed over, nothing ran.
    pub hits: usize,
    /// Of those, with a result that came from another machine, through the server.
    pub shared: usize,
    /// Ran: the cache had no valid result.
    pub misses: usize,
    /// The machine time the hits saved.
    pub saved_ms: u64,
    /// The machine time its misses took.
    pub ran_ms: u64,
    /// What invalidated it, most first (`new`, `steps`, `inputs`…).
    pub causes: Vec<Count>,
    /// The input files that invalidated it, most first.
    pub files: Vec<Count>,
    /// Its last decision, as its log said it.
    pub last: String,
}

/// How the caches did over a period.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheReport {
    /// The period, in milliseconds since 1970.
    pub since: u64,
    pub until: u64,
    pub runs: usize,
    pub hits: usize,
    pub shared: usize,
    pub misses: usize,
    pub saved_ms: u64,
    pub ran_ms: u64,
    /// The jobs that missed the most first.
    pub jobs: Vec<JobCache>,
    /// What invalidated the caches, most first.
    pub causes: Vec<Count>,
    /// The input files that invalidated the caches the most (10 at most).
    pub files: Vec<Count>,
    /// What keeps a job from being reused, where it is rarely reused.
    pub notes: Vec<String>,
}

/// The percentage of `part` in `whole`, rounded down.
pub fn percent(part: usize, whole: usize) -> usize {
    (part * 100).checked_div(whole).unwrap_or(0)
}

fn counted(table: BTreeMap<String, usize>, at_most: usize) -> Vec<Count> {
    let mut list: Vec<Count> = table
        .into_iter()
        .map(|(name, count)| Count { name, count })
        .collect();
    list.sort_by(|a, b| b.count.cmp(&a.count).then(a.name.cmp(&b.name)));
    list.truncate(at_most);
    list
}

/// What a note says, as the log of the job said it.
pub fn explain(note: &Note) -> String {
    match (&note.reused, &note.miss) {
        (Some(run), _) if note.shared => {
            format!("reused run #{run}, from another machine through the server")
        }
        (Some(run), _) => format!("reused run #{run}"),
        (None, Some(cause)) => format!("ran: {}", cause.explain()),
        (None, None) => "ran".into(),
    }
}

/// The report of the pipelines over `[since, until)` (milliseconds since 1970).
pub fn report(pipelines: &[PipelineView], since: u64, until: u64) -> CacheReport {
    struct Tally {
        job: JobCache,
        causes: BTreeMap<String, usize>,
        files: BTreeMap<String, usize>,
        last_at: u64,
    }
    let mut jobs: BTreeMap<(String, String, String), Tally> = BTreeMap::new();
    let mut causes: BTreeMap<String, usize> = BTreeMap::new();
    let mut files: BTreeMap<String, usize> = BTreeMap::new();
    for p in pipelines {
        for job in &p.jobs {
            let (Some(note), Some(ended)) = (&job.cache, job.ended_at) else {
                continue;
            };
            if !(since..until).contains(&ended) {
                continue;
            }
            let key = (p.source.repository.clone(), p.name.clone(), job.id.clone());
            let tally = jobs.entry(key.clone()).or_insert_with(|| Tally {
                job: JobCache {
                    repository: key.0,
                    pipeline: key.1,
                    job: key.2,
                    ..JobCache::default()
                },
                causes: BTreeMap::new(),
                files: BTreeMap::new(),
                last_at: 0,
            });
            let t = &mut tally.job;
            t.runs += 1;
            if note.reused.is_some() {
                t.hits += 1;
                t.shared += usize::from(note.shared);
                t.saved_ms += note.saved_ms;
            } else {
                t.misses += 1;
                t.ran_ms += job
                    .started_at
                    .map_or(0, |started| ended.saturating_sub(started));
                if let Some(cause) = &note.miss {
                    *tally.causes.entry(cause.kind().into()).or_default() += 1;
                    *causes.entry(cause.kind().into()).or_default() += 1;
                    if let Cause::Inputs {
                        changed,
                        added,
                        removed,
                        ..
                    } = cause
                    {
                        for file in changed.iter().chain(added).chain(removed) {
                            *tally.files.entry(file.clone()).or_default() += 1;
                            *files.entry(file.clone()).or_default() += 1;
                        }
                    }
                }
            }
            if ended >= tally.last_at {
                tally.last_at = ended;
                t.last = explain(note);
            }
        }
    }
    let mut out = CacheReport {
        since,
        until,
        causes: counted(causes, usize::MAX),
        files: counted(files, 10),
        ..CacheReport::default()
    };
    for (_, tally) in jobs {
        let mut job = tally.job;
        job.causes = counted(tally.causes, usize::MAX);
        job.files = counted(tally.files, 5);
        out.runs += job.runs;
        out.hits += job.hits;
        out.shared += job.shared;
        out.misses += job.misses;
        out.saved_ms += job.saved_ms;
        out.ran_ms += job.ran_ms;
        if let Some(note) = advice(&job) {
            out.notes.push(note);
        }
        out.jobs.push(job);
    }
    out.jobs.sort_by(|a, b| {
        b.misses
            .cmp(&a.misses)
            .then(b.runs.cmp(&a.runs))
            .then(a.job.cmp(&b.job))
    });
    out
}

/// What keeps a job from being reused: for a job of 3 runs or more reused in fewer
/// than half, the cause of most of its misses.
fn advice(job: &JobCache) -> Option<String> {
    if job.runs < 3 || job.hits * 2 >= job.runs {
        return None;
    }
    let top = job.causes.first()?;
    let share = format!("{} of its {} runs", top.count, job.runs);
    let name = &job.job;
    Some(match top.name.as_str() {
        "inputs" => match job.files.first() {
            Some(file) => format!(
                "{name}: its inputs changed in {share}, {} the most ({} times): if the job does not depend on it, leave it out of `cache: {{ inputs: [...] }}`",
                file.name, file.count
            ),
            None => format!("{name}: its inputs changed in {share}"),
        },
        "steps" => format!(
            "{name}: its steps changed in {share}: its commands, image or matrix are not the same from one run to the next"
        ),
        "new" => format!(
            "{name}: no earlier result on the machine in {share}: it runs on machines that never ran it, of another system or architecture than those that did"
        ),
        "expired" => format!(
            "{name}: its result had expired in {share}: it runs less often than the cache keeps results (30 days)"
        ),
        "artifacts gone" => {
            format!("{name}: the artifacts of its earlier result were gone in {share}")
        }
        _ => format!("{name}: the cache could not be read in {share}"),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::protocol::{JobState, JobView, Source};
    use runix_executor::Status;

    fn job(id: &str, note: Option<Note>, times: [u64; 2]) -> JobView {
        JobView {
            allow_failure: false,
            step_name: None,
            id: id.into(),
            state: JobState::Done(match &note {
                Some(Note {
                    reused: Some(run), ..
                }) => Status::Reused(*run),
                _ => Status::Passed,
            }),
            agent: Some("mac-mini".into()),
            attempts: 1,
            waiting: None,
            artifacts: Vec::new(),
            tools: Vec::new(),
            tests: Vec::new(),
            coverage: None,
            findings: None,
            mutants: None,
            outputs: Default::default(),
            measures: None,
            cache: note,
            runner: Some("macos".into()),
            queued_at: Some(times[0]),
            ready_at: Some(times[0]),
            started_at: Some(times[0]),
            ended_at: Some(times[1]),
            usage: None,
            toolchains: Vec::new(),
            images: Vec::new(),
            clean: false,
            rebuilt: None,
        }
    }

    fn pipeline(id: u64, jobs: Vec<JobView>) -> PipelineView {
        PipelineView {
            id,
            name: "ci".into(),
            source: Source {
                repository: "https://git.example.org/app".into(),
                revision: "abc".into(),
            },
            tag: None,
            outcome: None,
            jobs,
            replay_of: None,
            rebuild: None,
            pull_request: None,
            fork: false,
            paused: false,
            held: false,
            left_ms: None,
            parameters: Default::default(),
            after: None,
            priority: Default::default(),
            branch: None,
        }
    }

    fn inputs(run: u32, changed: &[&str]) -> Note {
        Note::miss(Cause::Inputs {
            run,
            changed: changed.iter().map(|s| (*s).into()).collect(),
            added: Vec::new(),
            removed: Vec::new(),
        })
    }

    #[test]
    fn hits_misses_causes_and_what_keeps_a_job_from_being_reused() {
        let mut shared = Note::hit(1, Duration::from_millis(4000));
        shared.shared = true;
        let pipelines = vec![
            pipeline(
                1,
                vec![
                    job("build", Some(Note::miss(Cause::New)), [1000, 5000]),
                    job("test", Some(Note::miss(Cause::New)), [1000, 3000]),
                    job("lint", None, [1000, 2000]),
                ],
            ),
            pipeline(
                2,
                vec![
                    job("build", Some(shared), [6000, 6100]),
                    job(
                        "test",
                        Some(inputs(1, &["Cargo.lock", "src/a.rs"])),
                        [6000, 8000],
                    ),
                ],
            ),
            pipeline(
                3,
                vec![
                    job(
                        "build",
                        Some(Note::hit(1, Duration::from_millis(4000))),
                        [9000, 9050],
                    ),
                    job("test", Some(inputs(2, &["Cargo.lock"])), [9000, 11000]),
                ],
            ),
            // Out of the period.
            pipeline(
                4,
                vec![job(
                    "test",
                    Some(Note::miss(Cause::Steps { run: 3 })),
                    [20_000, 30_000],
                )],
            ),
        ];
        let r = report(&pipelines, 0, 15_000);
        assert_eq!((r.runs, r.hits, r.shared, r.misses), (6, 2, 1, 4), "{r:#?}");
        assert_eq!(r.saved_ms, 8000);
        assert_eq!(r.ran_ms, 4000 + 2000 + 2000 + 2000);
        assert_eq!(
            r.causes,
            [
                Count {
                    name: "inputs".into(),
                    count: 2
                },
                Count {
                    name: "new".into(),
                    count: 2
                },
            ]
        );
        assert_eq!(
            r.files[0],
            Count {
                name: "Cargo.lock".into(),
                count: 2
            }
        );
        assert_eq!(
            r.files[1],
            Count {
                name: "src/a.rs".into(),
                count: 1
            }
        );
        // The job that missed the most first.
        assert_eq!(r.jobs[0].job, "test");
        assert_eq!((r.jobs[0].runs, r.jobs[0].hits), (3, 0));
        assert_eq!(r.jobs[0].last, "ran: Cargo.lock changed");
        assert_eq!(r.jobs[1].job, "build");
        assert_eq!((r.jobs[1].hits, r.jobs[1].shared), (2, 1));
        assert_eq!(r.jobs[1].last, "reused run #1");
        assert_eq!(
            r.notes,
            [
                "test: its inputs changed in 2 of its 3 runs, Cargo.lock the most (2 times): if the job does not depend on it, leave it out of `cache: { inputs: [...] }`"
            ]
        );
        assert_eq!(percent(r.hits, r.runs), 33);
        assert_eq!(percent(0, 0), 0);
    }

    #[test]
    fn a_note_explained() {
        let mut shared = Note::hit(4, Duration::ZERO);
        assert_eq!(explain(&shared), "reused run #4");
        shared.shared = true;
        assert_eq!(
            explain(&shared),
            "reused run #4, from another machine through the server"
        );
        assert_eq!(
            explain(&Note::miss(Cause::Steps { run: 2 })),
            "ran: its steps changed since run #2 (commands, image or matrix)"
        );
    }
}
