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
    (whole > 0).then_some(part as f64 * 100.0 / whole as f64)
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
            let Some(run) = run_of(job, &within) else {
                continue;
            };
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
            match run {
                Run::Ran { failed, took, .. } => {
                    stats.runs += 1;
                    if failed {
                        stats.failed += 1;
                    } else {
                        stats.passed += 1;
                    }
                    times.extend(took);
                }
                Run::Reused => stats.reused += 1,
                Run::Other => {}
            }
        }
        let Some((outcome, took)) = over(p, &within) else {
            continue;
        };
        match outcome {
            Outcome::Passed | Outcome::Hybrid => out.passed += 1,
            Outcome::Failed => out.failed += 1,
            _ => out.cancelled += 1,
        }
        out.pipelines += 1;
        durations.extend(took);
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

/// How a job that ended in the period ended.
enum Run {
    /// It ran: passed, or failed (out of time included); how long it ran, and how long
    /// it waited for a machine once it could start.
    Ran {
        failed: bool,
        took: Option<u64>,
        waited: Option<u64>,
    },
    /// Its result reused from an earlier run or from its cache.
    Reused,
    /// Skipped, cancelled, simulated…
    Other,
}

/// A job that ended in the period, and how; none otherwise.
fn run_of(job: &crate::protocol::JobView, within: &impl Fn(u64) -> bool) -> Option<Run> {
    let (JobState::Done(status), Some(ended)) = (&job.state, job.ended_at) else {
        return None;
    };
    if !within(ended) {
        return None;
    }
    let failed = match status {
        Status::Passed => false,
        Status::Failed { .. } | Status::TimedOut { .. } => true,
        Status::Reused(_) => return Some(Run::Reused),
        _ => return Some(Run::Other),
    };
    Some(Run::Ran {
        failed,
        took: job.started_at.map(|s| ended.saturating_sub(s)),
        waited: job
            .started_at
            .zip(job.ready_at.or(job.queued_at))
            .map(|(started, ready)| started.saturating_sub(ready)),
    })
}

/// A pipeline over in the period (in the period it ended): its outcome, and how long it
/// took from its first job queued to its last job done; none otherwise.
fn over(p: &PipelineView, within: &impl Fn(u64) -> bool) -> Option<(Outcome, Option<u64>)> {
    let outcome = p.outcome.filter(|o| *o != Outcome::Waiting)?;
    let ended = p
        .jobs
        .iter()
        .filter_map(|j| j.ended_at)
        .max()
        .filter(|&e| within(e))?;
    let took = p
        .jobs
        .iter()
        .filter_map(|j| j.queued_at)
        .min()
        .map(|start| ended.saturating_sub(start));
    Some((outcome, took))
}

/// What the groups of a comparison gather.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Branch,
    Commit,
    Project,
    Organisation,
    /// The machine that ran each job, by its agent's name.
    Runner,
    /// The system each job ran on: `linux`, `macos`, `windows`…
    Platform,
    /// The job of the workflow, by its name: `build`, `test`…
    Job,
    /// The environment deployed to: the pipelines of its deployments (and rollbacks),
    /// which the other groups leave out.
    Environment,
}

impl By {
    pub fn parse(text: &str) -> Result<By, String> {
        Ok(match text {
            "branch" => By::Branch,
            "commit" => By::Commit,
            "project" => By::Project,
            "organisation" => By::Organisation,
            "runner" => By::Runner,
            "platform" => By::Platform,
            "job" => By::Job,
            "environment" => By::Environment,
            other => {
                return Err(format!(
                    "`{other}`: branch, commit, project, organisation, runner, platform, job or environment"
                ));
            }
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            By::Branch => "branch",
            By::Commit => "commit",
            By::Project => "project",
            By::Organisation => "organisation",
            By::Runner => "runner",
            By::Platform => "platform",
            By::Job => "job",
            By::Environment => "environment",
        }
    }

    /// Its groups are of jobs, which a pipeline does not belong to as a whole.
    pub fn of_jobs(self) -> bool {
        matches!(self, By::Runner | By::Platform | By::Job)
    }
}

/// The pipelines of a group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pipelines {
    pub pipelines: usize,
    pub passed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub durations: Durations,
}

impl Pipelines {
    pub fn success(&self) -> Option<f64> {
        rate(self.passed, self.passed + self.failed)
    }
}

/// How a group did over the period: a branch, a commit, a project, an organisation, a
/// runner or a platform.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub key: String,
    /// Its pipelines over in the period; none for a group of jobs (runner, platform).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipelines: Option<Pipelines>,
    /// Its jobs that ran and ended in the period: passed, or failed (out of time
    /// included); those reused apart.
    pub runs: usize,
    pub failed: usize,
    pub reused: usize,
    /// How long they ran.
    pub durations: Durations,
    /// How long they waited for a machine once they could start.
    pub waited: Durations,
}

impl Group {
    /// The failure rate of its jobs, in percent.
    pub fn failure(&self) -> Option<f64> {
        rate(self.failed, self.runs)
    }
}

/// The pipelines and jobs of `[since, until)` (of `branch`, when given) compared by
/// `by`; the pipelines of deployments left out, as in [`report`], except by environment,
/// which compares them alone. `project` names the
/// project of a repository (`acme/app`), its organisation its first part.
pub fn compare(
    pipelines: &[PipelineView],
    deployments: &[Deployment],
    since: u64,
    until: u64,
    branch: Option<&str>,
    by: By,
    project: impl Fn(&str) -> String,
) -> Vec<Group> {
    let within = |at: u64| (since..until).contains(&at);
    // The pipelines of deployments, and the environment each deployed to.
    let deploying: BTreeMap<u64, &str> = deployments
        .iter()
        .filter_map(|d| Some((d.pipeline?, d.environment.as_str())))
        .collect();
    #[derive(Default)]
    struct Tally {
        pipelines: Pipelines,
        took: Vec<u64>,
        group: Group,
        ran: Vec<u64>,
        waited: Vec<u64>,
    }
    let mut groups: BTreeMap<String, Tally> = BTreeMap::new();
    for p in pipelines {
        let environment = deploying.get(&p.id).copied();
        if (by == By::Environment) != environment.is_some()
            || branch.is_some_and(|b| p.branch.as_deref() != Some(b))
        {
            continue;
        }
        let whole = match by {
            By::Branch => Some(p.branch.clone().unwrap_or_else(|| "(none)".into())),
            By::Commit => Some(p.source.revision.chars().take(12).collect()),
            By::Project => Some(project(&p.source.repository)),
            By::Organisation => Some(
                project(&p.source.repository)
                    .split('/')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            ),
            By::Environment => environment.map(str::to_owned),
            By::Runner | By::Platform | By::Job => None,
        };
        if let Some(key) = &whole
            && let Some((outcome, took)) = over(p, &within)
        {
            let t = groups.entry(key.clone()).or_default();
            match outcome {
                Outcome::Passed | Outcome::Hybrid => t.pipelines.passed += 1,
                Outcome::Failed => t.pipelines.failed += 1,
                _ => t.pipelines.cancelled += 1,
            }
            t.pipelines.pipelines += 1;
            t.took.extend(took);
        }
        for job in &p.jobs {
            let Some(run) = run_of(job, &within) else {
                continue;
            };
            let key = match by {
                By::Runner => match &job.agent {
                    Some(agent) => agent.clone(),
                    None => continue,
                },
                By::Platform => job
                    .runner
                    .as_deref()
                    .and_then(|r| r.split_whitespace().next())
                    .unwrap_or("(none)")
                    .to_owned(),
                By::Job => job.id.clone(),
                _ => whole.clone().unwrap_or_default(),
            };
            let t = groups.entry(key).or_default();
            match run {
                Run::Ran {
                    failed,
                    took,
                    waited,
                } => {
                    t.group.runs += 1;
                    t.group.failed += usize::from(failed);
                    t.ran.extend(took);
                    t.waited.extend(waited);
                }
                Run::Reused => t.group.reused += 1,
                Run::Other => {}
            }
        }
    }
    groups
        .into_iter()
        .map(|(key, t)| Group {
            key,
            pipelines: (!by.of_jobs()).then(|| Pipelines {
                durations: Durations::of(t.took),
                ..t.pipelines
            }),
            durations: Durations::of(t.ran),
            waited: Durations::of(t.waited),
            ..t.group
        })
        .collect()
}

/// How long periods (from, to), in milliseconds, that do not overlap, cover of the
/// window [from, to): the time an agent was online in a period, the time a job ran in a day.
pub fn overlap(spans: &[(u64, u64)], from: u64, to: u64) -> u64 {
    spans
        .iter()
        .map(|&(start, end)| end.min(to).saturating_sub(start.max(from)))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_periods_cover_of_a_window() {
        let spans = [(0, 10), (20, 30), (40, 100)];
        assert_eq!(overlap(&spans, 0, 100), 80);
        assert_eq!(overlap(&spans, 5, 25), 10);
        assert_eq!(overlap(&spans, 30, 40), 0);
        assert_eq!(overlap(&spans, 90, 200), 10);
        assert_eq!(overlap(&[], 0, 100), 0);
    }
    use crate::protocol::{JobView, Source};

    fn job(id: &str, status: Status, times: [u64; 3]) -> JobView {
        JobView {
            allow_failure: false,
            step_name: None,
            id: id.into(),
            state: JobState::Done(status),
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
            cache: None,
            runner: Some("macos".into()),
            queued_at: Some(times[0]),
            ready_at: Some(times[0]),
            started_at: Some(times[1]),
            ended_at: Some(times[2]),
            usage: None,
            toolchains: Vec::new(),
            images: Vec::new(),
            clean: false,
            rebuilt: None,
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
            tag: None,
            outcome: Some(outcome),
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
            e2e: None,
        }
    }

    fn failed() -> Status {
        Status::Failed {
            step: 1,
            code: Some(1),
        }
    }

    #[test]
    fn pipelines_and_jobs_compared_by_branch_runner_and_platform() {
        let mut linux = job("lint", failed(), [3000, 4000, 4500]);
        linux.agent = Some("box".into());
        linux.runner = Some("linux · docker".into());
        let mut other = pipeline(
            3,
            "feature",
            Outcome::Passed,
            vec![job("build", Status::Passed, [20_000, 26_000, 27_000])],
        );
        other.source.repository = "https://git.example.org/acme/web.git".into();
        other.source.revision = "0123456789abcdef".into();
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
                    linux,
                ],
            ),
            other,
            // Out of the period.
            pipeline(
                4,
                "main",
                Outcome::Failed,
                vec![job("build", failed(), [90_000, 91_000, 99_000])],
            ),
        ];
        let project = |repository: &str| {
            repository
                .trim_start_matches("https://git.example.org/")
                .trim_end_matches(".git")
                .to_owned()
        };
        let of = |by| compare(&pipelines, &[], 0, 50_000, None, by, project);

        let branches = of(By::Branch);
        assert_eq!(
            branches.iter().map(|g| g.key.as_str()).collect::<Vec<_>>(),
            ["feature", "main"]
        );
        let main = &branches[1];
        let p = main.pipelines.as_ref().unwrap();
        assert_eq!((p.pipelines, p.passed, p.failed), (2, 1, 1));
        assert_eq!(p.success(), Some(50.0));
        // From the first job queued to the last done: 8 s and 9 s.
        assert_eq!((p.durations.median_ms, p.durations.max_ms), (8000, 9000));
        // Its jobs: 4 ran (the reused one apart), 2 failed; they waited 1, 4, 0.1 and
        // 1 s for a machine.
        assert_eq!((main.runs, main.failed, main.reused), (4, 2, 1));
        assert_eq!(main.failure(), Some(50.0));
        assert_eq!((main.waited.median_ms, main.waited.max_ms), (1000, 4000));

        let commits = of(By::Commit);
        assert_eq!(commits[0].key, "0123456789ab");
        let projects = of(By::Project);
        assert_eq!(
            projects.iter().map(|g| g.key.as_str()).collect::<Vec<_>>(),
            ["acme/web", "app"]
        );
        assert_eq!(of(By::Organisation)[0].key, "acme");

        // By runner and platform: jobs, no pipeline.
        let runners = of(By::Runner);
        assert_eq!(
            runners
                .iter()
                .map(|g| (g.key.as_str(), g.runs, g.failed, g.pipelines.is_some()))
                .collect::<Vec<_>>(),
            [("box", 1, 1, false), ("mac-mini", 4, 1, false)]
        );
        let platforms = of(By::Platform);
        assert_eq!(
            platforms
                .iter()
                .map(|g| (g.key.as_str(), g.runs))
                .collect::<Vec<_>>(),
            [("linux", 1), ("macos", 4)]
        );
        assert_eq!(platforms[1].durations.max_ms, 4000);

        // One branch only.
        let main_only = compare(
            &pipelines,
            &[],
            0,
            50_000,
            Some("main"),
            By::Runner,
            project,
        );
        assert_eq!(main_only[1].runs, 3);

        // By job: the runs of each job of the workflow, whatever its pipeline.
        let jobs = of(By::Job);
        assert_eq!(
            jobs.iter()
                .map(|g| (
                    g.key.as_str(),
                    g.runs,
                    g.failed,
                    g.reused,
                    g.pipelines.is_some()
                ))
                .collect::<Vec<_>>(),
            [
                ("build", 2, 0, 1, false),
                ("lint", 1, 1, 0, false),
                ("test", 2, 1, 0, false),
            ]
        );

        // By environment: the pipelines of the deployments alone, which the others leave
        // out.
        let deploy = |id, environment: &str, pipeline| Deployment {
            id,
            environment: environment.into(),
            version: "1.0.0".into(),
            from: None,
            kind: Kind::Deploy,
            strategy: runix_deploy::Strategy::Rolling,
            state: DeploymentState::Succeeded,
            pipeline: Some(pipeline),
            rolls_back: None,
            slot: None,
            created_at: 0,
            finished_at: Some(10),
            reason: None,
            pull_request: None,
            url: None,
            repository: None,
            comments_url: None,
            e2e: None,
        };
        let deployments = [deploy(1, "staging", 1), deploy(2, "prod", 2)];
        let environments = compare(
            &pipelines,
            &deployments,
            0,
            50_000,
            None,
            By::Environment,
            project,
        );
        assert_eq!(
            environments
                .iter()
                .map(|g| {
                    let p = g.pipelines.as_ref().unwrap();
                    (g.key.as_str(), p.passed, p.failed, g.runs, g.failed)
                })
                .collect::<Vec<_>>(),
            [("prod", 0, 1, 2, 2), ("staging", 1, 0, 2, 0)]
        );
        let branches = compare(
            &pipelines,
            &deployments,
            0,
            50_000,
            None,
            By::Branch,
            project,
        );
        assert_eq!(
            branches.iter().map(|g| g.key.as_str()).collect::<Vec<_>>(),
            ["feature"]
        );
        assert_eq!(By::parse("platform"), Ok(By::Platform));
        assert!(By::parse("colour").unwrap_err().contains("branch, commit"));
        for by in [
            By::Branch,
            By::Commit,
            By::Project,
            By::Organisation,
            By::Runner,
            By::Platform,
            By::Job,
            By::Environment,
        ] {
            assert_eq!(By::parse(by.name()), Ok(by));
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
