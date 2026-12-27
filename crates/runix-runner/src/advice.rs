//! What would make the pipelines faster, read from how they really went: a job that takes
//! longer than it did, one that waits for another whose result never mattered, the cells
//! of a matrix that never say anything the others do not, dependencies downloaded at each
//! run, jobs that wait for a machine. Each piece of advice says what it was read from and
//! what it would save; nothing is said without enough runs to tell.

use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

use serde::{Deserialize, Serialize};

use crate::efficiency::human;

/// A job of a run, as it went.
#[derive(Clone, Debug, Default)]
pub struct Ran {
    pub id: String,
    /// The job of the workflow it is a cell of.
    pub job: String,
    /// The jobs it waits for, by their place in the run; read in the last run alone.
    pub needs: Vec<usize>,
    /// Passed, failed (or out of time); none for anything else (left out, cancelled,
    /// reused from the cache, simulated).
    pub passed: Option<bool>,
    /// How long it ran, in milliseconds.
    pub ms: u64,
    /// How long it waited for a machine once it could start.
    pub waited_ms: Option<u64>,
    /// What runs it.
    pub runner: String,
    /// It is there for more than its result: it keeps artifacts, waits for a person, has
    /// secrets, or runs elsewhere.
    pub acts: bool,
    /// It keeps something from one run to the next already.
    pub caches: bool,
    /// What its package managers took to download, by the name `cache:` gives each.
    pub downloads: BTreeMap<&'static str, u64>,
}

/// A run of a workflow.
#[derive(Clone, Debug, Default)]
pub struct Run {
    pub pipeline: u64,
    pub commit: String,
    pub jobs: Vec<Ran>,
}

/// What a piece of advice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum About {
    /// A job takes longer than it did.
    Slower,
    /// A job waits for another for nothing.
    Order,
    /// Cells of a matrix that say nothing more.
    Matrix,
    /// Dependencies downloaded at each run.
    Cache,
    /// Jobs wait for a machine.
    Machines,
}

impl About {
    pub fn name(self) -> &'static str {
        match self {
            About::Slower => "slower",
            About::Order => "order",
            About::Matrix => "matrix",
            About::Cache => "cache",
            About::Machines => "machines",
        }
    }
}

/// A piece of advice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Advice {
    pub about: About,
    /// The project and the workflow it is about.
    pub repository: String,
    pub workflow: String,
    /// The job (or the runner).
    pub of: String,
    /// What was seen, with its figures.
    pub seen: String,
    /// What to do about it.
    pub then: String,
    /// What it would save at each run, in milliseconds: of the time people wait, or of
    /// the machines' (`machine`).
    pub saves_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub machine: bool,
    /// The run it began with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<u64>,
}

/// The runs needed before a job is said to be slower: before, and since.
const BEFORE: usize = 5;
const SINCE: usize = 3;
/// The runs in which a job never failed before nothing is said to need its result.
const NEVER: usize = 20;
/// The runs of a matrix that failed before its cells are told apart.
const FAILED: usize = 5;
/// Less than that is not worth a word, in milliseconds.
const WORTH: u64 = 5_000;
/// A wait worth another machine.
const WAIT: u64 = 30_000;

fn median(of: &[u64]) -> u64 {
    let mut sorted = of.to_vec();
    sorted.sort_unstable();
    sorted.get(sorted.len() / 2).copied().unwrap_or(0)
}

/// The package manager a step that downloads runs, by the name `cache:` gives it.
pub fn tool(command: &str) -> Option<&'static str> {
    if crate::phases::phase(command) != crate::phases::Phase::Download {
        return None;
    }
    let words: Vec<&str> = command
        .split(['\n', ';', '|', '&', ' '])
        .map(|w| w.rsplit('/').next().unwrap_or(w))
        .collect();
    [
        ("cargo", &["cargo"][..]),
        ("pnpm", &["pnpm"]),
        ("yarn", &["yarn"]),
        ("npm", &["npm"]),
        ("python", &["pip", "pip3", "poetry", "pipenv", "uv"]),
        ("maven", &["mvn", "mvnw"]),
        ("gradle", &["gradle", "gradlew"]),
    ]
    .into_iter()
    .find(|(_, programs)| words.iter().any(|w| programs.contains(w)))
    .map(|(name, _)| name)
}

/// How long the jobs of a run take together, each as long as `usual` says and none waiting
/// for a machine; and what is saved of it when one job no longer waits for another (the
/// job, then the other), where anything is.
fn order(jobs: &[Ran], usual: &[u64]) -> (u64, HashMap<(usize, usize), u64>) {
    let none = (0, HashMap::new());
    // The jobs that wait for each, and an order in which each comes after those it needs.
    let mut after: Vec<Vec<usize>> = vec![Vec::new(); jobs.len()];
    let mut waits = vec![0usize; jobs.len()];
    for (i, job) in jobs.iter().enumerate() {
        for &n in job.needs.iter().filter(|&&n| n < jobs.len()) {
            after[n].push(i);
            waits[i] += 1;
        }
    }
    let mut line: Vec<usize> = (0..jobs.len()).filter(|&i| waits[i] == 0).collect();
    let mut at = 0;
    while let Some(&n) = line.get(at) {
        at += 1;
        for &i in &after[n] {
            waits[i] -= 1;
            if waits[i] == 0 {
                line.push(i);
            }
        }
    }
    // A plan has no circle.
    if line.len() < jobs.len() {
        return none;
    }
    let mut place = vec![0; jobs.len()];
    for (at, &i) in line.iter().enumerate() {
        place[i] = at;
    }
    // The longest way to the end of each job, and from its start to the end of all.
    let (mut to, mut from) = (vec![0u64; jobs.len()], vec![0u64; jobs.len()]);
    for &i in &line {
        to[i] += usual[i];
        for &next in &after[i] {
            to[next] = to[next].max(to[i]);
        }
    }
    for &i in line.iter().rev() {
        let rest = after[i].iter().map(|&next| from[next]).max();
        from[i] = usual[i] + rest.unwrap_or(0);
    }
    let whole = to.iter().copied().max().unwrap_or(0);
    let start = (0..jobs.len()).find(|&i| from[i] == whole && to[i] == usual[i]);
    let Some(start) = start else {
        return none;
    };
    // One of the longest ways: what is not on it saves nothing, that way stays.
    let mut way: HashMap<usize, usize> = HashMap::new();
    let mut here = start;
    while let Some(&next) = after[here]
        .iter()
        .find(|&&next| from[next] > 0 && from[next] == from[here] - usual[here])
    {
        way.insert(here, next);
        here = next;
    }
    // Cut the line after a job: a way is all before the cut, all after it, or crosses it
    // once. The longest of those without the link from that job is what is left.
    let mut behind = vec![0u64; line.len() + 1];
    for (at, &i) in line.iter().enumerate().rev() {
        behind[at] = behind[at + 1].max(from[i]);
    }
    let mut before = 0;
    let mut across: BinaryHeap<(u64, usize, usize)> = BinaryHeap::new();
    let mut saved = HashMap::new();
    for (at, &i) in line.iter().enumerate() {
        before = before.max(to[i]);
        across.extend(after[i].iter().map(|&next| (to[i] + from[next], i, next)));
        let Some(&next) = way.get(&i) else { continue };
        while let Some(&(_, n, to)) = across.peek()
            && (place[to] <= at || (n, to) == (i, next))
        {
            across.pop();
        }
        let other = across.peek().map_or(0, |(long, ..)| *long);
        let left = before.max(behind[at + 1]).max(other);
        if left < whole {
            saved.insert((next, i), whole - left);
        }
    }
    (whole, saved)
}

/// What the runs of a workflow of a project say, the oldest first; the advice that saves
/// the most first.
pub fn advise(repository: &str, workflow: &str, runs: &[Run]) -> Vec<Advice> {
    let mut out = Vec::new();
    let mut say = |about, of: &str, seen: String, then: String, saves_ms, pipeline| {
        out.push(Advice {
            about,
            repository: repository.to_owned(),
            workflow: workflow.to_owned(),
            of: of.to_owned(),
            seen,
            then,
            saves_ms,
            machine: about == About::Matrix,
            pipeline,
        });
    };
    let Some(last) = runs.last() else {
        return Vec::new();
    };
    // Where each job is in each run: a workflow may have thousands of them.
    let places: Vec<HashMap<&str, &Ran>> = runs
        .iter()
        .map(|r| r.jobs.iter().rev().map(|j| (j.id.as_str(), j)).collect())
        .collect();
    // The jobs as the last run has them: nothing is said of those it has no more.
    let mut usual: Vec<u64> = Vec::new();
    for job in &last.jobs {
        let went: Vec<(&Run, &Ran)> = runs
            .iter()
            .zip(&places)
            .filter_map(|(r, jobs)| Some((r, *jobs.get(job.id.as_str())?)))
            .collect();
        let passed: Vec<(&Run, u64)> = went
            .iter()
            .filter(|(_, j)| j.passed == Some(true))
            .map(|(r, j)| (*r, j.ms))
            .collect();
        let times: Vec<u64> = passed.iter().map(|(_, ms)| *ms).collect();
        let recent = median(&times[times.len().saturating_sub(10)..]);
        usual.push(recent);

        // Slower: the run after which its times are the furthest above those before.
        let since = (BEFORE..=times.len().saturating_sub(SINCE))
            .filter_map(|at| {
                let (before, after) = times.split_at(at);
                let (was, is) = (median(before), median(after));
                // Apart, and not two times that cross: few of the slow ones are as fast
                // as the usual one before, and the other way round.
                let apart = after.iter().filter(|ms| **ms <= was).count() * 5 <= after.len()
                    && before.iter().filter(|ms| **ms >= is).count() * 5 <= before.len();
                (apart && is >= was + was / 4 && is - was >= WORTH).then_some((at, was, is))
            })
            .max_by_key(|(at, was, is)| {
                // The sharpest cut: the sum of the distances to each side's median.
                let off = |times: &[u64], from: u64| -> u64 {
                    times.iter().map(|ms| ms.abs_diff(from)).sum()
                };
                std::cmp::Reverse(off(&times[..*at], *was) + off(&times[*at..], *is))
            });
        if let Some((at, was, is)) = since {
            let first = passed[at].0;
            say(
                About::Slower,
                &job.id,
                format!(
                    "it takes {} since #{} (commit {}), it took {} before ({} runs before, {} since)",
                    human(is),
                    first.pipeline,
                    &first.commit[..first.commit.len().min(12)],
                    human(was),
                    at,
                    times.len() - at,
                ),
                "look at what that commit changed".into(),
                is - was,
                Some(first.pipeline),
            );
        }

        // Its dependencies, downloaded at each run.
        if !job.caches {
            // With the time of the whole job in the same runs: a part of that one, and not
            // of the runs that downloaded nothing.
            let mut tools: BTreeMap<&str, (Vec<u64>, Vec<u64>)> = BTreeMap::new();
            for (_, j) in went
                .iter()
                .filter(|(_, j)| j.passed == Some(true) && !j.caches)
            {
                for (tool, ms) in &j.downloads {
                    let (times, wholes) = tools.entry(tool).or_default();
                    times.push(*ms);
                    wholes.push(j.ms);
                }
            }
            for (tool, (times, wholes)) in tools {
                let (ms, whole) = (median(&times), median(&wholes));
                if times.len() >= SINCE && ms >= WORTH && ms * 5 >= whole {
                    say(
                        About::Cache,
                        &job.id,
                        format!(
                            "it downloads its dependencies again at each run: {} of its {} ({} runs)",
                            human(ms),
                            human(whole),
                            times.len()
                        ),
                        format!("`cache: {tool}` keeps them from one run to the next"),
                        ms,
                        None,
                    );
                }
            }
        }
    }

    // A job that waits for one that never failed, and takes nothing from it.
    let (whole, saved) = order(&last.jobs, &usual);
    for (i, job) in last.jobs.iter().enumerate().filter(|(_, j)| !j.acts) {
        for &n in &job.needs {
            let Some(needed) = last.jobs.get(n).filter(|j| !j.acts) else {
                continue;
            };
            let saves = saved.get(&(i, n)).copied().unwrap_or(0);
            if saves < WORTH || saves * 10 < whole {
                continue;
            }
            let results: Vec<bool> = places
                .iter()
                .filter_map(|jobs| jobs.get(needed.id.as_str())?.passed)
                .collect();
            if results.len() < NEVER || results.contains(&false) {
                continue;
            }
            say(
                About::Order,
                &job.id,
                format!(
                    "it waits for `{}`, which passed at each of its last {} runs and keeps nothing for it",
                    needed.id,
                    results.len()
                ),
                format!(
                    "without `{}` in its `depends_on`, the pipeline ends in {} rather than {}",
                    needed.job,
                    human(whole - saves),
                    human(whole)
                ),
                saves,
                None,
            );
        }
    }

    // The cells of a matrix without which every failure is still seen.
    let mut groups: BTreeMap<&str, Vec<(usize, &Ran)>> = BTreeMap::new();
    for (i, job) in last.jobs.iter().enumerate() {
        groups.entry(&job.job).or_default().push((i, job));
    }
    for (group, mut cells) in groups {
        if cells.len() < 3 || cells.iter().any(|(_, c)| c.acts) {
            continue;
        }
        // The failures, by the cells that saw each; only the runs in which all ran.
        let seen: Vec<BTreeSet<&str>> = places
            .iter()
            .filter_map(|jobs| {
                cells
                    .iter()
                    .map(|(_, c)| {
                        let ran = jobs.get(c.id.as_str())?;
                        Some((c.id.as_str(), ran.passed?))
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .map(|all| {
                all.into_iter()
                    .filter(|(_, ok)| !ok)
                    .map(|(id, _)| id)
                    .collect()
            })
            .collect();
        let failures: Vec<&BTreeSet<&str>> = seen.iter().filter(|f| !f.is_empty()).collect();
        if seen.len() < NEVER || failures.len() < FAILED {
            continue;
        }
        // The longest first; one of them at least stays.
        cells.sort_by_key(|(i, _)| std::cmp::Reverse(usual[*i]));
        let mut kept: BTreeSet<&str> = cells.iter().map(|(_, c)| c.id.as_str()).collect();
        let mut without = Vec::new();
        for (i, cell) in &cells {
            let others =
                |f: &&BTreeSet<&str>| f.iter().any(|id| *id != cell.id && kept.contains(id));
            if kept.len() > 1 && failures.iter().all(others) {
                kept.remove(cell.id.as_str());
                without.push((cell.id.as_str(), usual[*i]));
            }
        }
        let saves: u64 = without.iter().map(|(_, ms)| ms).sum();
        if without.is_empty() || saves < WORTH {
            continue;
        }
        let names: Vec<String> = without.iter().map(|(id, _)| format!("`{id}`")).collect();
        say(
            About::Matrix,
            group,
            format!(
                "{} never failed alone: each of the {} failures of its last {} runs was seen by another of its {} cells",
                names.join(", "),
                failures.len(),
                seen.len(),
                cells.len()
            ),
            "run it on the default branch only, or every night, rather than at each push".into(),
            saves,
            None,
        );
    }

    // The jobs that wait for a machine.
    let mut waits: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for ran in runs.iter().flat_map(|r| &r.jobs) {
        if let Some(ms) = ran.waited_ms {
            waits.entry(&ran.runner).or_default().push(ms);
        }
    }
    for (runner, times) in waits {
        let ms = median(&times);
        if times.len() >= 10 && ms >= WAIT {
            say(
                About::Machines,
                runner,
                format!(
                    "its jobs wait {} for a machine once they can start (the median of {})",
                    human(ms),
                    times.len()
                ),
                "one more agent for it, or a higher `--capacity`".into(),
                ms,
                None,
            );
        }
    }
    out.sort_by(|a, b| b.saves_ms.cmp(&a.saves_ms).then(a.of.cmp(&b.of)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1000;

    /// The same as leaving out each link in turn, and going through all the jobs again.
    #[test]
    fn what_a_link_costs_is_what_the_run_takes_without_it() {
        let mut seed = 7u64;
        let mut draw = |most: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % most
        };
        let mut saving = 0;
        for _ in 0..2_000 {
            let count = 1 + draw(9) as usize;
            // The jobs, in an order that is not that of what they need.
            let mut names: Vec<usize> = (0..count).collect();
            for i in 0..count {
                names.swap(i, draw(count as u64) as usize);
            }
            let mut jobs = vec![Ran::default(); count];
            for i in 0..count {
                for n in 0..i {
                    if draw(3) == 0 {
                        jobs[names[i]].needs.push(names[n]);
                    }
                }
            }
            let usual: Vec<u64> = (0..count).map(|_| draw(5)).collect();
            let without = |link: Option<(usize, usize)>| {
                let mut ends = vec![0; count];
                for &i in &names {
                    let needs = jobs[i].needs.iter().filter(|&&n| link != Some((i, n)));
                    ends[i] = usual[i] + needs.map(|&n| ends[n]).max().unwrap_or(0);
                }
                ends.into_iter().max().unwrap_or(0)
            };
            let (whole, saved) = order(&jobs, &usual);
            assert_eq!(whole, without(None));
            for (i, job) in jobs.iter().enumerate() {
                for &n in &job.needs {
                    let saves = whole - without(Some((i, n)));
                    assert_eq!(
                        saved.get(&(i, n)).copied().unwrap_or(0),
                        saves,
                        "{i} without {n}: {jobs:?} {usual:?}"
                    );
                    saving += usize::from(saves > 0);
                }
            }
        }
        assert!(saving > 1_000, "{saving}");
    }

    fn ran(id: &str, seconds: u64) -> Ran {
        Ran {
            id: id.into(),
            job: id.split(' ').next().unwrap().into(),
            passed: Some(true),
            ms: seconds * S,
            runner: "linux".into(),
            ..Ran::default()
        }
    }

    fn run(pipeline: u64, jobs: Vec<Ran>) -> Run {
        Run {
            pipeline,
            commit: format!("{pipeline:040}"),
            jobs,
        }
    }

    fn times(of: &[u64]) -> Vec<Run> {
        (1..)
            .zip(of)
            .map(|(n, s)| run(n, vec![ran("test", *s)]))
            .collect()
    }

    #[test]
    fn a_job_slower_since_a_commit_is_found_with_it() {
        let said = advise(
            "acme/app",
            "main",
            &times(&[60, 62, 58, 61, 90, 60, 62, 95, 93, 97, 94]),
        );
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].about, About::Slower);
        assert_eq!(said[0].pipeline, Some(8));
        assert_eq!(said[0].saves_ms, 34 * S);
        assert!(
            said[0].seen.contains("7 runs before, 4 since"),
            "{}",
            said[0].seen
        );
        // One slow run, a time that goes up and down, too few runs, a small change:
        // nothing.
        for steady in [
            &[60, 62, 58, 61, 60, 60, 62, 95][..],
            &[60, 90, 60, 90, 60, 90, 60, 90, 60, 90],
            &[60, 60, 60, 95, 95, 95],
            &[60, 60, 60, 60, 60, 66, 66, 66, 66],
            &[4, 4, 4, 4, 4, 8, 8, 8, 8],
        ] {
            assert!(
                advise("a", "m", &times(steady)).is_empty(),
                "{steady:?}: {:?}",
                advise("a", "m", &times(steady))
            );
        }
        // Faster is not slower.
        assert!(advise("a", "m", &times(&[95, 95, 95, 95, 95, 60, 60, 60, 60])).is_empty());
    }

    #[test]
    fn a_job_that_waits_for_nothing_is_said_with_what_it_costs() {
        let runs = |count: u64, change: fn(u64, &mut Vec<Ran>)| -> Vec<Run> {
            (1..=count)
                .map(|n| {
                    let mut jobs = vec![ran("lint", 60), ran("build", 50), ran("test", 100)];
                    jobs[2].needs = vec![0, 1];
                    change(n, &mut jobs);
                    run(n, jobs)
                })
                .collect()
        };
        // Without lint, test still waits for build: 10 seconds only, of 160: not worth it.
        assert!(advise("a", "m", &runs(20, |_, _| {})).is_empty());
        let slow_lint = |n: u64, jobs: &mut Vec<Ran>| {
            jobs[0].ms = 90 * S;
            let _ = n;
        };
        let said = advise("a", "m", &runs(20, slow_lint));
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!((said[0].about, said[0].of.as_str()), (About::Order, "test"));
        assert_eq!(said[0].saves_ms, 40 * S);
        assert!(said[0].then.contains("without `lint`"), "{}", said[0].then);
        // Too few runs; a lint that failed once; one that keeps an artifact.
        assert!(advise("a", "m", &runs(19, slow_lint)).is_empty());
        assert!(
            advise(
                "a",
                "m",
                &runs(30, |n, jobs| {
                    jobs[0].ms = 90 * S;
                    jobs[0].passed = Some(n != 7);
                })
            )
            .is_empty()
        );
        assert!(
            advise(
                "a",
                "m",
                &runs(30, |_, jobs| {
                    jobs[0].ms = 90 * S;
                    jobs[0].acts = true;
                })
            )
            .is_empty()
        );
    }

    #[test]
    fn the_cells_that_see_nothing_more_are_named_and_one_stays() {
        let runs = |alone: bool| -> Vec<Run> {
            (1..=20)
                .map(|n| {
                    let mut jobs = vec![
                        ran("test (18)", 30),
                        ran("test (20)", 40),
                        ran("test (22)", 50),
                    ];
                    // Five failures, seen by two or by all of them.
                    if n % 4 == 0 {
                        jobs[0].passed = Some(false);
                        jobs[2].passed = Some(false);
                        jobs[1].passed = Some(n % 8 != 0);
                    }
                    if alone && n == 3 {
                        jobs[2].passed = Some(false);
                    }
                    run(n, jobs)
                })
                .collect()
        };
        let said = advise("a", "m", &runs(false));
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].machine);
        assert!(
            said[0].seen.starts_with("`test (22)`, `test (20)` never"),
            "{}",
            said[0].seen
        );
        assert_eq!(said[0].saves_ms, 90 * S);
        // The longest saw one alone: it stays, the two others go.
        let said = advise("a", "m", &runs(true));
        assert!(
            said[0].seen.starts_with("`test (20)`, `test (18)` never"),
            "{}",
            said[0].seen
        );
        assert!(advise("a", "m", &runs(false)[..19]).is_empty());
    }

    #[test]
    fn dependencies_downloaded_each_time_and_waits_are_said() {
        assert_eq!(tool("npm ci"), Some("npm"));
        assert_eq!(
            tool("cd web && pnpm install --frozen-lockfile"),
            Some("pnpm")
        );
        assert_eq!(
            tool("python3 -m pip install -r requirements.txt"),
            Some("python")
        );
        assert_eq!(tool("npm test"), None);
        assert_eq!(tool("git clone https://example.org/npm.git"), None);
        let runs = |caches: bool, waited: u64| -> Vec<Run> {
            (1..=10)
                .map(|n| {
                    let mut job = ran("web", 60);
                    job.downloads = BTreeMap::from([("npm", 20 * S)]);
                    job.caches = caches;
                    job.waited_ms = Some(waited * S);
                    run(n, vec![job])
                })
                .collect()
        };
        let said = advise("a", "m", &runs(false, 45));
        assert_eq!(
            said.iter()
                .map(|a| (a.about, a.saves_ms))
                .collect::<Vec<_>>(),
            [(About::Machines, 45 * S), (About::Cache, 20 * S)]
        );
        assert!(said[1].then.contains("`cache: npm`"));
        assert!(advise("a", "m", &runs(true, 5)).is_empty());
    }

    #[test]
    fn a_download_is_a_part_of_the_runs_that_did_it() {
        // Five quick runs without any, then six that spend nearly all their time on it.
        let runs: Vec<Run> = (1..=11)
            .map(|n| {
                let mut job = ran("web", if n <= 5 { 1 } else { n });
                if n > 5 {
                    job.downloads = BTreeMap::from([("npm", job.ms - 100)]);
                }
                run(n, vec![job])
            })
            .collect();
        let said = advise("a", "m", &runs);
        let cache = said.iter().find(|a| a.about == About::Cache).unwrap();
        assert!(cache.seen.ends_with(": 8s of its 9s (6 runs)"), "{cache:?}");
    }
}
