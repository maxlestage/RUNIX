//! `parallel: 4`: a job in parts that run side by side, each on its machine, as a matrix of
//! an axis `shard` (`1/4`, `2/4`…). And what its `split:` step gives each: its share of the
//! tests, each part as long as the others by how long they usually take. The parts are told
//! the same durations, and find the same shares: no test is left out, nor run twice. Those
//! that failed lately, and the new ones, come first in it.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::model::{Cache, Job, Matrix, Scalar, Step};

/// The most parts of a job.
pub const MOST: u32 = 64;
/// The most durations of each kind told to the parts of a job: the longest ones. The others
/// are shared out evenly, as many to each part.
pub const MOST_TIMES: usize = 2_000;
/// The axis its parts are told apart by.
pub const AXIS: &str = "shard";

/// Lays out the parts of a job that is `parallel:`, or says why it cannot be.
pub(crate) fn lay_out(job: &mut Job) -> Result<(), String> {
    let Some(parts) = job.parallel else {
        return Ok(());
    };
    if !(2..=MOST).contains(&parts) {
        return Err(format!(
            "parallel: a job has from 2 to {MOST} parts, not {parts}"
        ));
    }
    let matrix = job.matrix.get_or_insert_with(Matrix::default);
    if matrix.axes.contains_key(AXIS) {
        return Err(format!(
            "parallel: its matrix has an axis `{AXIS}`, the name of the parts"
        ));
    }
    if !matrix.include.is_empty() {
        return Err(
            "parallel: its matrix includes combinations, which would have no parts: give it axes and `exclude`"
                .to_owned(),
        );
    }
    let all = (1..=parts).map(|part| Scalar::Text(format!("{part}/{parts}")));
    matrix.axes.insert(AXIS.to_owned(), all.collect());
    Ok(())
}

/// The part a job of the plan is, and how many there are.
pub(crate) fn part(job: &Job, values: &IndexMap<String, String>) -> Option<(u32, u32)> {
    job.parallel?;
    let (part, parts) = values.get(AXIS)?.split_once('/')?;
    Some((part.parse().ok()?, parts.parse().ok()?))
}

/// What is wrong with the `split:` steps of a job.
pub(crate) fn check(job: &Job) -> Vec<String> {
    let mut problems = Vec::new();
    let mut splits = false;
    for (n, step) in job.steps.iter().enumerate() {
        let Step::Split(s) = step else { continue };
        splits = true;
        let mut say = |what: String| problems.push(format!("step {}: split: {what}", n + 1));
        match (s.split.files.is_empty(), &s.split.names) {
            (true, None) => {
                say("say what to share: `files:`, patterns of files of the project (\"tests/**/*.spec.ts\"), or `names:`, a file that lists them".to_owned());
            }
            (false, Some(_)) => say("`files:` or `names:`, not both".to_owned()),
            _ => {}
        }
        for pattern in &s.split.files {
            if !pattern.contains("${{")
                && let Err(e) = globset::Glob::new(pattern)
            {
                say(format!("files: `{pattern}`: {}", e.kind()));
            }
        }
        for (key, path) in [("names", s.split.names.as_ref()), ("to", Some(&s.split.to))] {
            if let Some(path) = path
                && (path.trim().is_empty()
                    || path.starts_with('/')
                    || path.split('/').any(|p| p == ".."))
            {
                say(format!(
                    "`{key}` is a path inside the working directory, not `{path}`"
                ));
            }
        }
    }
    let reused = match &job.cache {
        Some(Cache::On(on)) => *on,
        Some(Cache::Spec(spec)) => {
            spec.inputs.is_some() || spec.directories.is_empty() && spec.tools.is_empty()
        }
        _ => false,
    };
    if splits && reused {
        problems.push(
            "cache: the result of a part is not that of another run, whose tests are shared otherwise: keep folders or tools only (`cache: cargo`)"
                .to_owned(),
        );
    }
    problems
}

/// How long the tests of a job usually take, in milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Times {
    /// Those of each suite (a file, a class, a binary), together.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub suites: BTreeMap<String, u64>,
    /// Each by its name, and by its suite and its name (`suite::name`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tests: BTreeMap<String, u64>,
    /// How much those that failed lately did, by any of these names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failed: BTreeMap<String, u64>,
    /// Some are not told: one that is not here is not a new one for that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

/// What a test nobody has seen yet weighs, beside one that failed (1000 in the last run).
const NEW: u64 = 500;

impl Times {
    pub fn is_empty(&self) -> bool {
        self.suites.is_empty() && self.tests.is_empty() && self.failed.is_empty()
    }

    /// The longest ones, no more than [`MOST_TIMES`] of each kind.
    pub fn longest(mut self) -> Times {
        for times in [&mut self.suites, &mut self.tests, &mut self.failed] {
            if times.len() > MOST_TIMES {
                self.cut = true;
                let mut all: Vec<(String, u64)> = std::mem::take(times).into_iter().collect();
                all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                all.truncate(MOST_TIMES);
                times.extend(all);
            }
        }
        self
    }

    /// How long `item` takes: the name of a test, of a suite, or a file whose tests a
    /// report names after it, by its path (`tests/cart.spec.ts`), a part of it
    /// (`cart.spec.ts`), or as a module (`tests.test_cart.TestTotal`, `com.acme.CartTest`).
    pub fn of(&self, item: &str) -> Option<u64> {
        let named = self.tests.get(item).copied();
        named.or_else(|| about(&self.suites, item))
    }

    /// How likely `item` is to fail, beside the others: 0 for one that always passed.
    fn risk(&self, item: &str) -> u64 {
        let failed = about(&self.failed, item).filter(|weight| *weight > 0);
        failed.unwrap_or_else(|| match self.of(item) {
            None if !self.cut && !(self.suites.is_empty() && self.tests.is_empty()) => NEW,
            _ => 0,
        })
    }
}

/// What is known of `item`, by its name or as a file ([`Times::of`]).
fn about(known: &BTreeMap<String, u64>, item: &str) -> Option<u64> {
    if let Some(value) = known.get(item) {
        return Some(*value);
    }
    let path = item.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    let ends = |text: &'_ str| {
        let after = text.match_indices('/').map(|(at, _)| at + 1);
        std::iter::once(0).chain(after).collect::<Vec<_>>()
    };
    for at in ends(path) {
        if let Some(time) = known.get(&path[at..]) {
            return Some(*time);
        }
    }
    let name = path.rfind('/').map_or(0, |at| at + 1);
    let stem = path[name..].rfind('.').filter(|at| *at > 0);
    let stem = stem.map_or(path, |at| &path[..name + at]);
    for at in ends(stem) {
        let module = stem[at..].replace('/', ".");
        let within = format!("{module}.");
        let inside = (known.range(within.clone()..))
            .take_while(|(suite, _)| suite.starts_with(&within))
            .map(|(_, time)| *time);
        let own = known.get(&module).copied();
        let all: Vec<u64> = own.into_iter().chain(inside).collect();
        if !all.is_empty() {
            return Some(all.iter().fold(0, |sum, time| sum.saturating_add(*time)));
        }
    }
    None
}

/// The share of a part.
#[derive(Clone, Debug, PartialEq)]
pub struct Share {
    /// Those that failed lately and the new ones, the most likely to fail first, then the
    /// others in the order of the list.
    pub items: Vec<String>,
    /// How many are first for that.
    pub first: usize,
    /// How long they usually take, in milliseconds: those nobody has seen yet, as long as
    /// the median of the others.
    pub time: u64,
    /// How long all of them take, and how many of them were seen.
    pub all: u64,
    pub known: usize,
}

/// The share of part `part` (from 1) of `items`, in `parts`: each item, the longest first,
/// goes to the part that has the least to do so far. An item listed twice counts once.
pub fn share(items: &[String], times: &Times, part: u32, parts: u32) -> Result<Share, String> {
    let mut list: Vec<&String> = items.iter().collect();
    list.sort_unstable();
    list.dedup();
    let count = |n: usize| format!("{n} item{}", if n == 1 { "" } else { "s" });
    if list.len() < parts as usize {
        return Err(format!(
            "{} for {parts} parts: some would have nothing to do (`parallel:` is too high)",
            count(list.len())
        ));
    }
    let seen: Vec<Option<u64>> = list.iter().map(|item| times.of(item)).collect();
    let mut known: Vec<u64> = seen.iter().flatten().copied().collect();
    known.sort_unstable();
    // All alike when none is known; one that takes no time still takes a place.
    let median = known.get(known.len() / 2).copied().unwrap_or(1).max(1);
    let mut all: Vec<(u64, &String)> = (seen.iter().zip(&list))
        .map(|(time, item)| (time.unwrap_or(median), *item))
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let mut loads = vec![(0u64, 0usize); parts as usize];
    let mut mine: Vec<&String> = Vec::new();
    for (time, item) in &all {
        let least = (0..loads.len()).min_by_key(|&n| (loads[n], n)).unwrap_or(0);
        loads[least].0 = loads[least].0.saturating_add(*time);
        loads[least].1 += 1;
        if least + 1 == part as usize {
            mine.push(item);
        }
    }
    let load = loads.get((part as usize).wrapping_sub(1));
    let &(time, _) = load.ok_or_else(|| format!("no part {part} of {parts}"))?;
    let mine: std::collections::HashSet<&String> = mine.into_iter().collect();
    let mut left = mine.clone();
    let kept = items.iter().filter(|item| left.remove(item));
    let mut kept: Vec<(u64, String)> = kept.map(|i| (times.risk(i), i.clone())).collect();
    kept.sort_by_key(|(risk, _)| std::cmp::Reverse(*risk));
    Ok(Share {
        first: kept.iter().filter(|(risk, _)| *risk > 0).count(),
        items: kept.into_iter().map(|(_, item)| item).collect(),
        time,
        all: loads.iter().fold(0, |all, l| all.saturating_add(l.0)),
        known: known.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Context, parse, plan};

    fn times(suites: &[(&str, u64)], tests: &[(&str, u64)]) -> Times {
        let of = |all: &[(&str, u64)]| all.iter().map(|(n, t)| ((*n).to_owned(), *t)).collect();
        Times {
            suites: of(suites),
            tests: of(tests),
            ..Times::default()
        }
    }

    #[test]
    fn a_file_is_known_by_the_names_reports_give_it() {
        let times = times(
            &[
                ("tests/cart.spec.ts", 5),
                ("login.spec.ts", 7),
                ("tests.test_shop.TestCart", 10),
                ("tests.test_shop.TestTotal", 20),
                ("tests.test_shopping", 1000),
                ("com.acme.PayTest", 40),
            ],
            &[("shop::pays", 3)],
        );
        for (item, time) in [
            ("tests/cart.spec.ts", Some(5)),
            ("./tests/cart.spec.ts", Some(5)),
            ("web/tests/cart.spec.ts", Some(5)),
            ("web/login.spec.ts", Some(7)),
            ("tests/test_shop.py", Some(30)),
            ("app/tests/test_shop.py", Some(30)),
            (r"tests\test_shop.py", Some(30)),
            ("src/test/java/com/acme/PayTest.java", Some(40)),
            ("com.acme.PayTest", Some(40)),
            ("shop::pays", Some(3)),
            ("tests/test_sho.py", None),
            ("other.spec.ts", None),
            ("", None),
        ] {
            assert_eq!(times.of(item), time, "{item}");
        }
    }

    /// Whatever the list, the durations and the parts: each item in one part, and no part
    /// without any.
    #[test]
    fn every_item_is_in_one_part_and_no_part_is_empty() {
        let mut seed = 7u64;
        let mut next = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % below
        };
        for _ in 0..2000 {
            let count = next(40) + 1;
            let items: Vec<String> = (0..count).map(|_| format!("t{}", next(60))).collect();
            let mut times = Times::default();
            for item in &items {
                if next(3) > 0 {
                    let time = [0, next(10), next(100_000), u64::MAX / 2][next(4) as usize];
                    times.tests.insert(item.clone(), time);
                }
            }
            let parts = u32::try_from(next(12) + 2).unwrap();
            let mut unique = items.clone();
            unique.sort();
            unique.dedup();
            let shares: Result<Vec<Share>, String> = (1..=parts)
                .map(|p| share(&items, &times, p, parts))
                .collect();
            let Ok(shares) = shares else {
                assert!(unique.len() < parts as usize);
                continue;
            };
            assert!(shares.iter().all(|s| !s.items.is_empty()), "{shares:?}");
            let mut all: Vec<String> = shares.into_iter().flat_map(|s| s.items).collect();
            all.sort();
            assert_eq!(all, unique);
        }
    }

    /// Of a great many, the longest are told: the others are no new ones, and each part has
    /// as many of them.
    #[test]
    fn the_longest_of_a_great_many_are_enough() {
        let items: Vec<String> = (0..10_000).map(|n| format!("t{n}")).collect();
        let time = |n: usize| if n < 100 { 60_000 } else { 1 + (n % 50) as u64 };
        let tests = (items.iter().enumerate()).map(|(n, i)| (i.clone(), time(n)));
        let all = Times {
            tests: tests.collect(),
            ..Times::default()
        };
        let told = all.clone().longest();
        assert_eq!((told.tests.len(), told.cut), (MOST_TIMES, true));
        let shares: Vec<Share> = (1..=4)
            .map(|part| share(&items, &told, part, 4).unwrap())
            .collect();
        assert!(shares.iter().all(|s| s.first == 0));
        let took = |s: &Share| s.items.iter().filter_map(|i| all.of(i)).sum::<u64>();
        let took: Vec<u64> = shares.iter().map(took).collect();
        let (least, most) = (took.iter().min().unwrap(), took.iter().max().unwrap());
        assert!(most - least < most / 50, "{took:?}");
        assert!(!Times::default().longest().cut);
    }

    #[test]
    fn the_parts_take_as_long_as_each_other() {
        let items = ["a", "b", "c", "d", "e", "new"].map(str::to_owned);
        let times = times(
            &[],
            &[("a", 600), ("b", 300), ("c", 200), ("d", 100), ("e", 100)],
        );
        let of = |part| share(&items, &times, part, 2).unwrap();
        let (one, two) = (of(1), of(2));
        assert_eq!(
            (one.items.as_slice(), one.time),
            (&["a".to_owned(), "d".into(), "e".into()][..], 800)
        );
        assert_eq!((two.items.len(), two.time), (3, 700));
        assert_eq!((one.all, one.known), (1500, 5));
        // Those that failed lately first, by a test of theirs, then the new one.
        let mut failed = times.clone();
        failed.failed = [("b".to_owned(), 500), ("d".to_owned(), 1000)].into();
        let ordered = |part| share(&items, &failed, part, 2).unwrap();
        assert_eq!(
            (ordered(1).items, ordered(1).first),
            (vec!["d".to_owned(), "a".into(), "e".into()], 1)
        );
        assert_eq!(
            (ordered(2).items, ordered(2).first),
            (vec!["b".to_owned(), "new".into(), "c".into()], 2)
        );
        assert_eq!(
            share(&items, &failed, 1, 1).unwrap().items,
            ["d", "b", "new", "a", "c", "e"]
        );
        // Nothing known: as many each.
        let none = |part| share(&items, &Times::default(), part, 2).unwrap();
        assert_eq!((none(1).items.len(), none(2).items.len()), (3, 3));
        let e = share(&items[..1], &times, 1, 2).unwrap_err();
        assert!(e.starts_with("1 item for 2 parts"), "{e}");
    }

    #[test]
    fn a_job_is_laid_out_in_parts() {
        let text = "jobs:\n  t:\n    runner: linux\n    parallel: 2\n    matrix: { os: [a, b] }\n    steps:\n      - checkout\n      - split: { files: 'tests/${{ matrix.os }}/*.ts', to: mine.txt }\n      - run: x --shard=${{ matrix.shard }}\n  after: { runner: linux, depends_on: t, steps: [run: x] }\n";
        let plan = plan(&parse(text).unwrap(), &Context::default());
        let ids: Vec<&str> = plan.jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "t (a, 1/2)",
                "t (a, 2/2)",
                "t (b, 1/2)",
                "t (b, 2/2)",
                "after"
            ]
        );
        assert_eq!(plan.jobs[4].needs, [0, 1, 2, 3]);
        let second = &plan.jobs[1];
        assert_eq!(second.shard, Some((2, 2)));
        assert_eq!(second.env["RUNIX_SHARD"], "2");
        assert_eq!(second.env["RUNIX_SHARDS"], "2");
        assert_eq!(second.steps[2], "x --shard=2/2");
        assert_eq!(second.steps[1], "split tests/a/*.ts to mine.txt");
        assert_eq!(
            second.actions[1],
            Action::Split {
                files: vec!["tests/a/*.ts".into()],
                names: None,
                to: "mine.txt".into()
            }
        );
        assert_eq!(plan.jobs[4].shard, None);
        assert!(!plan.jobs[4].env.contains_key("RUNIX_SHARD"));
    }

    #[test]
    fn parts_that_make_no_sense_are_refused() {
        for (job, why) in [
            ("parallel: 1", "a job has from 2 to 64 parts, not 1"),
            ("parallel: 65", "a job has from 2 to 64 parts, not 65"),
            (
                "parallel: 2, matrix: { shard: [a] }",
                "its matrix has an axis `shard`",
            ),
            (
                "parallel: 2, matrix: { include: [{ a: b }] }",
                "its matrix includes combinations",
            ),
        ] {
            let text = format!("jobs:\n  t: {{ runner: linux, {job}, steps: [run: x] }}\n");
            let e = parse(&text).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        for (more, step, why) in [
            ("parallel: 2, ", "{ to: b }", "say what to share"),
            ("parallel: 2, ", "{ files: a, names: c, to: b }", "not both"),
            ("parallel: 2, ", "{ files: 'a[', to: b }", "files: `a[`"),
            (
                "parallel: 2, ",
                "{ files: a, to: ../b }",
                "`to` is a path inside",
            ),
            (
                "parallel: 2, ",
                "{ names: /etc/passwd, to: b }",
                "`names` is a path inside",
            ),
            (
                "parallel: 2, cache: true, ",
                "{ files: a, to: b }",
                "cache: the result of a part",
            ),
        ] {
            let text =
                format!("jobs:\n  t: {{ runner: linux, {more}steps: [{{ split: {step} }}] }}\n");
            let e = parse(&text).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        let kept = "jobs:\n  t: { runner: linux, parallel: 2, cache: cargo, steps: [{ split: { files: [a, b], to: c } }] }\n";
        parse(kept).unwrap();
    }
}
