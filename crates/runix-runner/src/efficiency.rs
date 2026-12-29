//! Runner cost and efficiency: from the pipelines of a server, over a period, the
//! machine time the jobs consumed (by runner and by machine), how long they waited for
//! a machine once they could start, and the capacity lost (time spent on jobs that
//! failed, ran out of time or were cancelled; jobs retried). The cost is estimated
//! from rates per minute that whoever asks gives, by runner: RUNIX knows no price.

use std::collections::BTreeMap;

use runix_executor::Status;
use serde::{Deserialize, Serialize};

use crate::protocol::{JobState, PipelineView};

/// The time a runner (or a machine) was used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub name: String,
    pub jobs: usize,
    /// Milliseconds of jobs that ran.
    pub busy_ms: u64,
    /// Of those, on jobs that failed, ran out of time or were cancelled.
    pub lost_ms: u64,
}

/// How long the jobs waited for a machine, once they could start.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    pub jobs: usize,
    pub total_ms: u64,
    pub median_ms: u64,
    pub p90_ms: u64,
    pub max_ms: u64,
    /// The job that waited the longest: `#PIPELINE JOB`.
    pub longest: Option<String>,
    /// Jobs that can start and wait for a machine now.
    pub waiting_now: usize,
}

/// The capacity lost.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lost {
    pub failed_ms: u64,
    pub timed_out_ms: u64,
    pub cancelled_ms: u64,
    /// Jobs that ran more than once (their earlier attempts are not timed).
    pub retried_jobs: usize,
}

/// What a period cost, and where its capacity went.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Efficiency {
    /// The period, in milliseconds since 1970.
    pub since: u64,
    pub until: u64,
    /// Pipelines with a job that ended in the period.
    pub pipelines: usize,
    /// Jobs that ran and ended in the period, on real machines.
    pub jobs: usize,
    pub busy_ms: u64,
    /// The most used first.
    pub by_runner: Vec<Usage>,
    pub by_machine: Vec<Usage>,
    pub queue: Queue,
    pub lost: Lost,
    /// Jobs of simulated machines (RUNIX LAB): not counted as machine time.
    pub simulated: usize,
}

/// The `q` quantile of sorted values (nearest rank).
fn quantile(sorted: &[u64], q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// The report of the pipelines over `[since, until)` (milliseconds since 1970).
pub fn report(pipelines: &[PipelineView], since: u64, until: u64) -> Efficiency {
    let mut out = Efficiency {
        since,
        until,
        ..Efficiency::default()
    };
    let mut runners: BTreeMap<String, Usage> = BTreeMap::new();
    let mut machines: BTreeMap<String, Usage> = BTreeMap::new();
    let mut waits: Vec<(u64, String)> = Vec::new();
    for p in pipelines {
        let mut counted = false;
        for job in &p.jobs {
            // Its wait for a machine, when it started in the period.
            if let (Some(ready), Some(started)) = (job.ready_at, job.started_at)
                && (since..until).contains(&started)
            {
                waits.push((
                    started.saturating_sub(ready),
                    format!("#{} {}", p.id, job.id),
                ));
            }
            if job.state == JobState::Queued
                && job.waiting.is_none()
                && job.ready_at.is_some_and(|r| r < until)
            {
                out.queue.waiting_now += 1;
            }
            let (Some(started), Some(ended)) = (job.started_at, job.ended_at) else {
                continue;
            };
            if !(since..until).contains(&ended) {
                continue;
            }
            let status = match &job.state {
                JobState::Done(status) => status,
                _ => continue,
            };
            if *status == Status::Simulated {
                out.simulated += 1;
                continue;
            }
            counted = true;
            let ran = ended.saturating_sub(started);
            let lost = match status {
                Status::Failed { .. } => {
                    out.lost.failed_ms += ran;
                    ran
                }
                Status::TimedOut { .. } => {
                    out.lost.timed_out_ms += ran;
                    ran
                }
                Status::Cancelled(_) => {
                    out.lost.cancelled_ms += ran;
                    ran
                }
                _ => 0,
            };
            if job.attempts > 1 {
                out.lost.retried_jobs += 1;
            }
            out.jobs += 1;
            out.busy_ms += ran;
            let runner = job.runner.clone().unwrap_or_else(|| "(unknown)".into());
            let machine = job.agent.clone().unwrap_or_else(|| "(unknown)".into());
            for (name, table) in [(runner, &mut runners), (machine, &mut machines)] {
                let usage = table.entry(name.clone()).or_insert_with(|| Usage {
                    name,
                    ..Usage::default()
                });
                usage.jobs += 1;
                usage.busy_ms += ran;
                usage.lost_ms += lost;
            }
        }
        if counted {
            out.pipelines += 1;
        }
    }
    let sorted = |table: BTreeMap<String, Usage>| {
        let mut list: Vec<Usage> = table.into_values().collect();
        list.sort_by(|a, b| b.busy_ms.cmp(&a.busy_ms).then(a.name.cmp(&b.name)));
        list
    };
    out.by_runner = sorted(runners);
    out.by_machine = sorted(machines);
    let mut values: Vec<u64> = waits.iter().map(|(w, _)| *w).collect();
    values.sort_unstable();
    out.queue.jobs = values.len();
    out.queue.total_ms = values.iter().sum();
    out.queue.median_ms = quantile(&values, 0.5);
    out.queue.p90_ms = quantile(&values, 0.9);
    out.queue.max_ms = values.last().copied().unwrap_or(0);
    out.queue.longest = waits
        .iter()
        .filter(|(w, _)| *w > 0)
        .max_by_key(|(w, _)| *w)
        .map(|(_, j)| j.clone());
    out
}

/// The rate of a runner among those given (`linux`, `macos`…): by its whole name
/// (`macos · mac-native`), else by its first word.
pub fn rate(rates: &[(String, f64)], runner: &str) -> Option<f64> {
    let first = runner.split(" · ").next().unwrap_or(runner);
    rates
        .iter()
        .find(|(name, _)| name == runner)
        .or_else(|| rates.iter().find(|(name, _)| name == first))
        .map(|(_, r)| *r)
}

/// A duration, as people read it: `0s`, `850ms`, `42s`, `3m 05s`, `2h 10m`.
pub fn human(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0 if ms == 0 => "0s".into(),
        0 => format!("{ms}ms"),
        1..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{JobView, Source};

    fn job(id: &str, runner: &str, agent: &str, state: JobState, times: [u64; 3]) -> JobView {
        JobView {
            allow_failure: false,
            step_name: None,
            id: id.into(),
            state,
            agent: Some(agent.into()),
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
            runner: Some(runner.into()),
            queued_at: Some(times[0]),
            ready_at: Some(times[0]),
            started_at: Some(times[1]),
            ended_at: Some(times[2]),
            cache: None,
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
                repository: "r".into(),
                revision: "c".into(),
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

    #[test]
    fn machine_time_queues_and_capacity_lost() {
        let failed = JobState::Done(Status::Failed {
            step: 1,
            code: Some(1),
        });
        let mut retried = job(
            "deploy",
            "linux",
            "a",
            JobState::Done(Status::Passed),
            [9_000, 10_000, 15_000],
        );
        retried.attempts = 2;
        let mut waiting = job("later", "linux", "a", JobState::Queued, [20_000, 0, 0]);
        waiting.started_at = None;
        waiting.ended_at = None;
        let pipelines = [
            pipeline(
                1,
                vec![
                    job(
                        "build",
                        "linux",
                        "a",
                        JobState::Done(Status::Passed),
                        [1_000, 2_000, 62_000],
                    ),
                    job(
                        "test",
                        "macos · mac-native",
                        "mac",
                        failed,
                        [1_000, 31_000, 61_000],
                    ),
                    retried,
                    waiting,
                ],
            ),
            // Before the period: not counted.
            pipeline(
                2,
                vec![job(
                    "old",
                    "linux",
                    "a",
                    JobState::Done(Status::Passed),
                    [0, 0, 500],
                )],
            ),
            pipeline(
                3,
                vec![job(
                    "sim",
                    "linux",
                    "lab",
                    JobState::Done(Status::Simulated),
                    [1_000, 1_000, 2_000],
                )],
            ),
        ];
        let r = report(&pipelines, 1_000, 100_000);
        assert_eq!((r.pipelines, r.jobs, r.simulated), (1, 3, 1));
        assert_eq!(r.busy_ms, 60_000 + 30_000 + 5_000);
        assert_eq!(
            r.by_runner,
            [
                Usage {
                    name: "linux".into(),
                    jobs: 2,
                    busy_ms: 65_000,
                    lost_ms: 0
                },
                Usage {
                    name: "macos · mac-native".into(),
                    jobs: 1,
                    busy_ms: 30_000,
                    lost_ms: 30_000
                },
            ]
        );
        assert_eq!(r.by_machine[0].name, "a");
        assert_eq!(
            r.lost,
            Lost {
                failed_ms: 30_000,
                timed_out_ms: 0,
                cancelled_ms: 0,
                retried_jobs: 1
            }
        );
        // Waits: 1s (build), 30s (test), 1s (deploy), 0 (sim).
        assert_eq!(r.queue.jobs, 4);
        assert_eq!(r.queue.total_ms, 32_000);
        assert_eq!(
            (r.queue.median_ms, r.queue.p90_ms, r.queue.max_ms),
            (1_000, 30_000, 30_000)
        );
        assert_eq!(r.queue.longest.as_deref(), Some("#1 test"));
        assert_eq!(r.queue.waiting_now, 1);
    }

    #[test]
    fn rates_and_durations() {
        let rates = vec![
            ("linux".to_owned(), 0.008),
            ("macos · mac-native".to_owned(), 0.0),
        ];
        assert_eq!(rate(&rates, "linux · fast"), Some(0.008));
        assert_eq!(rate(&rates, "macos · mac-native"), Some(0.0));
        assert_eq!(rate(&rates, "windows"), None);
        assert_eq!(human(0), "0s");
        assert_eq!(human(850), "850ms");
        assert_eq!(human(42_000), "42s");
        assert_eq!(human(185_000), "3m 05s");
        assert_eq!(human(7_800_000), "2h 10m");
    }
}
