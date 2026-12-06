//! Analytics: from what a server keeps, over a period, how the pipelines did (how many
//! passed, failed or were cancelled; how long they took, median and 90th percentile),
//! the same job by job (its failure rate, its durations), and how often the team
//! delivered: releases made and published, deployments, their failures and the
//! rollbacks. A report is for one period, and for one branch or all of them; two
//! reports compare periods or branches.

use std::collections::BTreeMap;

use runix_deploy::{Deployment, DeploymentState, Kind};
use runix_executor::{Outcome, Status};
use serde::{Deserialize, Serialize};

use crate::protocol::{JobState, PipelineView, Release};

/// Durations, in milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Durations {
    pub count: usize,
    pub median_ms: u64,
    pub p90_ms: u64,
    pub max_ms: u64,
}

impl Durations {
    fn of(mut values: Vec<u64>) -> Durations {
        values.sort_unstable();
        Durations {
            count: values.len(),
            median_ms: quantile(&values, 0.5),
            p90_ms: quantile(&values, 0.9),
            max_ms: values.last().copied().unwrap_or(0),
        }
    }
}

/// How one job did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStats {
    /// The pipeline it belongs to, by name.
    pub pipeline: String,
    pub job: String,
    /// Runs that ended: passed, failed or out of time.
    pub runs: usize,
    pub passed: usize,
    /// Failed or out of time.
    pub failed: usize,
    /// Reused from an earlier run or from its cache: not run, not counted in `runs`.
    pub reused: usize,
    /// How long its runs took.
    pub durations: Durations,
}

/// How often the team delivered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    /// Releases made, and published, in the period.
    pub releases: usize,
    pub published: usize,
    /// Deployments (not rollbacks, not previews) that ended in the period.
    pub deployments: usize,
    pub succeeded: usize,
    pub failed: usize,
    /// Rollbacks that ended in the period, by hand or after a failure.
    pub rollbacks: usize,
    /// By environment: deployments, failed, rollbacks.
    pub by_environment: Vec<EnvironmentStats>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentStats {
    pub name: String,
    pub deployments: usize,
    pub failed: usize,
    pub rollbacks: usize,
}

/// How a period went.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Analytics {
    /// The period, in milliseconds since 1970.
    pub since: u64,
    pub until: u64,
    /// Only the pipelines of this branch, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Pipelines that ended in the period.
    pub pipelines: usize,
    /// Passed (hybrid included: real jobs passed, simulated ones simulated).
    pub passed: usize,
    pub failed: usize,
    pub cancelled: usize,
    /// How long they took, from their first job queued to their last job done.
    pub durations: Durations,
    /// The jobs that failed the most first.
    pub jobs: Vec<JobStats>,
    pub delivery: Delivery,
}

impl Analytics {
    /// The share of pipelines that passed among those that passed or failed, in
    /// percent; none without one.
    pub fn success(&self) -> Option<f64> {
        rate(self.passed, self.passed + self.failed)
    }
}

impl JobStats {
    /// Its failure rate, in percent.
    pub fn failure(&self) -> Option<f64> {
        rate(self.failed, self.runs)
    }
}

/// `part` of `whole`, in percent.
pub fn rate(part: usize, whole: usize) -> Option<f64> {
    (whole > 0).then(|| part as f64 * 100.0 / whole as f64)
}

/// The `q` quantile of sorted values (nearest rank).
fn quantile(sorted: &[u64], q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((q * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// The report of `[since, until)` (milliseconds since 1970), for the pipelines of
/// `branch` (all, without one). The releases and deployments are those of the server:
/// they belong to no branch.
pub fn report(
    pipelines: &[PipelineView],
    releases: &[Release],
    deployments: &[Deployment],
    since: u64,
    until: u64,
    branch: Option<&str>,
) -> Analytics {
    let within = |at: u64| (since..until).contains(&at);
    let mut out = Analytics {
        since,
        until,
        branch: branch.map(str::to_owned),
        ..Analytics::default()
    };
    let mut durations = Vec::new();
    let mut jobs: BTreeMap<(String, String), (JobStats, Vec<u64>)> = BTreeMap::new();
    // The pipelines of deployments are counted as deliveries, not here.
    let deploying: std::collections::BTreeSet<u64> =
        deployments.iter().filter_map(|d| d.pipeline).collect();
    for p in pipelines {
        if deploying.contains(&p.id) || branch.is_some_and(|b| p.branch.as_deref() != Some(b)) {
            continue;
        }
        for job in &p.jobs {
            let (JobState::Done(status), Some(ended)) = (&job.state, job.ended_at) else {
                continue;
            };
            if !within(ended) {
                continue;
            }
            let (stats, times) =
                jobs.entry((p.name.clone(), job.id.clone()))
                    .or_insert_with(|| {
                        (
                            JobStats {
                                pipeline: p.name.clone(),
                                job: job.id.clone(),
                                ..JobStats::default()
                            },
                            Vec::new(),
                        )
                    });
            let ran = match status {
                Status::Passed => {
                    stats.passed += 1;
                    true
                }
                Status::Failed { .. } | Status::TimedOut { .. } => {
                    stats.failed += 1;
                    true
                }
                Status::Reused(_) => {
                    stats.reused += 1;
                    false
                }
                _ => false,
            };
            if ran {
                stats.runs += 1;
                if let Some(started) = job.started_at {
                    times.push(ended.saturating_sub(started));
                }
            }
        }
        // A pipeline counts once it is over, in the period it ended.
        let Some(outcome) = p.outcome else {
            continue;
        };
        let ended = p.jobs.iter().filter_map(|j| j.ended_at).max();
        let Some(ended) = ended.filter(|&e| within(e)) else {
            continue;
        };
        match outcome {
            Outcome::Passed | Outcome::Hybrid => out.passed += 1,
            Outcome::Failed => out.failed += 1,
            Outcome::Cancelled => out.cancelled += 1,
            Outcome::Waiting => continue,
        }
        out.pipelines += 1;
        if let Some(start) = p.jobs.iter().filter_map(|j| j.queued_at).min() {
            durations.push(ended.saturating_sub(start));
        }
    }
    out.durations = Durations::of(durations);
    out.jobs = jobs
        .into_values()
        .map(|(mut stats, times)| {
            stats.durations = Durations::of(times);
            stats
        })
        .collect();
    out.jobs.sort_by(|a, b| {
        b.failed
            .cmp(&a.failed)
            .then(b.runs.cmp(&a.runs))
            .then(a.job.cmp(&b.job))
    });

    // Delivery: the times of releases and deployments are in seconds.
    let d = &mut out.delivery;
    for r in releases {
        d.releases += usize::from(within(r.created_at * 1000));
        d.published += usize::from(r.published_at.is_some_and(|at| within(at * 1000)));
    }
    let mut environments: BTreeMap<String, EnvironmentStats> = BTreeMap::new();
    for deployment in deployments {
        let Some(ended) = deployment.finished_at else {
            continue;
        };
        if !within(ended * 1000) {
            continue;
        }
        let failed = deployment.state == DeploymentState::Failed;
        let env = environments
            .entry(deployment.environment.clone())
            .or_insert_with(|| EnvironmentStats {
                name: deployment.environment.clone(),
                ..EnvironmentStats::default()
            });
        match deployment.kind {
            Kind::Deploy => match deployment.state {
                DeploymentState::Succeeded | DeploymentState::Failed => {
                    d.deployments += 1;
                    env.deployments += 1;
                    if failed {
                        d.failed += 1;
                        env.failed += 1;
                    } else {
                        d.succeeded += 1;
                    }
                }
                _ => {}
            },
            Kind::Rollback => {
                if matches!(
                    deployment.state,
                    DeploymentState::Succeeded | DeploymentState::Failed
                ) {
                    d.rollbacks += 1;
                    env.rollbacks += 1;
                }
            }
            Kind::Preview | Kind::Teardown => {}
        }
    }
    d.by_environment = environments
        .into_values()
        .filter(|e| e.deployments + e.rollbacks > 0)
        .collect();
    d.by_environment
        .sort_by(|a, b| b.deployments.cmp(&a.deployments).then(a.name.cmp(&b.name)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{JobView, Source};

    fn job(id: &str, status: Status, times: [u64; 3]) -> JobView {
        JobView {
            allow_failure: false,
            id: id.into(),
            state: JobState::Done(status),
            agent: Some("mac-mini".into()),
            attempts: 1,
            waiting: None,
            artifacts: Vec::new(),
            tools: Vec::new(),
            tests: Vec::new(),
            coverage: None,
            cache: None,
            runner: Some("macos".into()),
            queued_at: Some(times[0]),
            ready_at: Some(times[0]),
            started_at: Some(times[1]),
            ended_at: Some(times[2]),
            usage: None,
        }
    }

    fn pipeline(id: u64, branch: &str, outcome: Outcome, jobs: Vec<JobView>) -> PipelineView {
        PipelineView {
            id,
            name: "ci".into(),
            source: Source {
                repository: "https://git.example.org/app".into(),
                revision: "abc".into(),
            },
            branch: Some(branch.into()),
            outcome: Some(outcome),
            jobs,
            replay_of: None,
            pull_request: None,
            fork: false,
            priority: Default::default(),
        }
    }

    fn deployment(id: u64, env: &str, kind: Kind, state: DeploymentState, at: u64) -> Deployment {
        Deployment {
            id,
            environment: env.into(),
            version: "1.0.0".into(),
            from: None,
            kind,
            strategy: runix_deploy::Strategy::Rolling,
            state,
            pipeline: None,
            rolls_back: None,
            slot: None,
            created_at: at,
            finished_at: Some(at + 1),
            reason: None,
            pull_request: None,
            url: None,
            repository: None,
            comments_url: None,
        }
    }

    fn failed() -> Status {
        Status::Failed {
            step: 1,
            code: Some(1),
        }
    }

    #[test]
    fn pipelines_jobs_and_deliveries_over_a_period() {
        let pipelines = vec![
            pipeline(
                1,
                "main",
                Outcome::Passed,
                vec![
                    job("build", Status::Passed, [1000, 2000, 5000]),
                    job("test", Status::Passed, [1000, 5000, 9000]),
                ],
            ),
            pipeline(
                2,
                "main",
                Outcome::Failed,
                vec![
                    job("build", Status::Reused(1), [10_000, 10_000, 10_100]),
                    job("test", failed(), [10_000, 10_100, 12_000]),
                ],
            ),
            pipeline(
                3,
                "feature",
                Outcome::Failed,
                vec![
                    job("build", Status::Passed, [20_000, 21_000, 23_000]),
                    job(
                        "test",
                        Status::TimedOut { step: 2 },
                        [20_000, 23_000, 30_000],
                    ),
                ],
            ),
            pipeline(
                4,
                "main",
                Outcome::Cancelled,
                vec![job(
                    "build",
                    Status::Cancelled("by a person".into()),
                    [31_000, 31_000, 32_000],
                )],
            ),
            // Out of the period.
            pipeline(
                5,
                "main",
                Outcome::Passed,
                vec![job("build", Status::Passed, [90_000, 91_000, 99_000])],
            ),
        ];
        let deployments = vec![
            deployment(1, "staging", Kind::Deploy, DeploymentState::Succeeded, 1),
            deployment(2, "prod", Kind::Deploy, DeploymentState::Failed, 2),
            deployment(3, "prod", Kind::Rollback, DeploymentState::Succeeded, 3),
            deployment(4, "staging", Kind::Preview, DeploymentState::Succeeded, 4),
            deployment(5, "prod", Kind::Deploy, DeploymentState::Running, 5),
            deployment(6, "prod", Kind::Deploy, DeploymentState::Succeeded, 200),
            // Its pipeline is not one of the team's.
            Deployment {
                pipeline: Some(9),
                ..deployment(7, "prod", Kind::Deploy, DeploymentState::Running, 6)
            },
        ];
        let mut pipelines = pipelines;
        pipelines.push(pipeline(
            9,
            "main",
            Outcome::Failed,
            vec![job("instance-1", failed(), [1000, 1000, 2000])],
        ));
        let r = report(&pipelines, &[], &deployments, 0, 60_000, None);
        assert_eq!(
            (r.pipelines, r.passed, r.failed, r.cancelled),
            (4, 1, 2, 1),
            "{r:#?}"
        );
        assert_eq!(r.success(), Some(100.0 / 3.0));
        // 8s, 2s, 10s, 1s.
        assert_eq!(
            r.durations,
            Durations {
                count: 4,
                median_ms: 2000,
                p90_ms: 10_000,
                max_ms: 10_000
            }
        );
        // The job that failed the most first.
        let test = &r.jobs[0];
        assert_eq!(
            (test.job.as_str(), test.runs, test.passed, test.failed),
            ("test", 3, 1, 2)
        );
        assert_eq!(test.failure(), Some(200.0 / 3.0));
        assert_eq!(test.durations.median_ms, 4000);
        let build = &r.jobs[1];
        assert_eq!((build.runs, build.reused, build.failed), (2, 1, 0));
        let d = &r.delivery;
        assert_eq!(
            (d.deployments, d.succeeded, d.failed, d.rollbacks),
            (2, 1, 1, 1),
            "{d:#?}"
        );
        assert_eq!(d.by_environment[0].name, "prod");
        assert_eq!(
            (
                d.by_environment[0].deployments,
                d.by_environment[0].failed,
                d.by_environment[0].rollbacks
            ),
            (1, 1, 1)
        );

        // One branch.
        let r = report(&pipelines, &[], &[], 0, 60_000, Some("feature"));
        assert_eq!((r.pipelines, r.failed), (1, 1));
        assert_eq!(r.success(), Some(0.0));
        assert_eq!(r.branch.as_deref(), Some("feature"));
        // Nothing in the period.
        let r = report(&pipelines, &[], &[], 200_000, 300_000, None);
        assert_eq!((r.pipelines, r.success()), (0, None));
        assert!(r.jobs.is_empty());
    }
}
