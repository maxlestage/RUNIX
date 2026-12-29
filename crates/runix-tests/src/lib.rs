//! The test engine of RUNIX.
//!
//! A job declares its test reports (`- tests: target/nextest/ci/junit.xml`); they are
//! read after its steps, whatever wrote them, as long as it speaks JUnit XML (the
//! common language of cargo-nextest, pytest, jest, go-junit-report, xcodebuild through
//! xcbeautify…), or the JSON of `rythme test` and `rythme verify`
//! ([`rythme`]). Every test is then kept with the run: its suite, its name, its result, its
//! duration and, when it failed, why.
//!
//! From that memory, across runs:
//! - **flaky** tests: with the same code (the same commit, nothing uncommitted), they
//!   passed once and failed another time;
//! - **how they evolve**: for each flaky test, the commits it was flaky on, how many of
//!   the runs of those commits it failed, its latest failure and how many runs it passed
//!   since; nothing is hidden, a failure stays a failure;
//! - **slow** tests: the slowest of the last run;
//! - **duration regressions**: a test much slower than it used to be;
//! - **duration estimated**: what the tests of the last run would take on the next,
//!   each at its usual duration (its median over the runs it ran in), and the range;
//! - **tests to run first**: those most likely to reveal a regression, the ones that
//!   failed lately (the most recent weighing most) and the new ones, the fastest first
//!   between equals;
//! - **tests potentially useless**: skipped in every run they appear in (3 at least),
//!   or reported twice in the same run;
//! - **parallelism**: how many shards those tests would split into with a real gain,
//!   at their usual durations, how long each would take, and which tests go in which.

pub mod coverage;
pub mod go;
pub mod measures;
pub mod mutants;
pub mod rythme;
pub mod sarif;
pub mod trx;

/// `path`, as a report wrote it, from the first of the `roots` it is in: the folder of the
/// project on the machine of the job, by each of the names it may have (a temporary folder
/// is a link on a Mac, and has a short name on Windows). None when it is in none of them.
pub fn within(path: &str, roots: &[&str]) -> Option<String> {
    let plain = |path: &str| {
        let path = path.replace('\\', "/");
        let path = path.strip_prefix("//?/").unwrap_or(&path);
        // That of a `file:///C:/…`.
        match path.as_bytes() {
            [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => path[1..].to_owned(),
            _ => path.to_owned(),
        }
    };
    let path = plain(path);
    roots.iter().find_map(|root| {
        let root = plain(root);
        let root = root.trim_end_matches('/');
        let before = path.get(..root.len())?;
        // Windows does not mind the case of its names.
        let same = match root.as_bytes().get(1) {
            Some(b':') => before.eq_ignore_ascii_case(root),
            _ => before == root,
        };
        let inside = path[root.len()..].strip_prefix('/').filter(|_| same)?;
        Some(inside.to_owned())
    })
}

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};

/// The result of one test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Passed,
    Failed,
    Skipped,
}

/// A test, as a report tells it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCase {
    pub suite: String,
    pub name: String,
    pub outcome: Outcome,
    pub duration: Duration,
    /// Why it failed (the message of the report), when it did; or why it was skipped, when
    /// its report says so.
    #[serde(default)]
    pub message: Option<String>,
    /// The file it is in, when its report says so and its suite is not that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// It passed, but only once tried again: why it had failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flaky: Option<String>,
    /// A failure that its tool tried again, and that passed then: it follows, in the report
    /// (see [`settled`]).
    #[serde(skip)]
    pub tried_again: bool,
}

impl TestCase {
    /// `suite::name`, the key a test is followed by from run to run.
    pub fn key(&self) -> String {
        if self.suite.is_empty() {
            self.name.clone()
        } else {
            format!("{}::{}", self.suite, self.name)
        }
    }
}

fn attribute(tag: &BytesStart, name: &str) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name)
        .and_then(|a| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        })
}

fn seconds(text: Option<String>) -> Duration {
    text.and_then(|t| t.trim().replace(',', "").parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or_default()
}

/// Whether a JSON file is a report of tests: that of Rythme, or of `go test -json`.
pub fn is_report(text: &str) -> bool {
    go::is(text) || rythme::is(text)
}

/// The tests of a report: JUnit XML, the TRX of `dotnet test`, the JSON of `go test -json`,
/// of `rythme test` or of `rythme verify`.
pub fn parse(text: &str) -> Result<Vec<TestCase>, String> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    // The name of its root is in its first lines, after what XML has before it.
    let head = || {
        text.lines()
            .take(10)
            .any(|l| l.trim_start().starts_with("<TestRun"))
    };
    if text.starts_with('{') {
        match go::is(text) {
            true => go::parse(text),
            false => rythme::parse(text),
        }
    } else if head() {
        trx::parse(text)
    } else {
        parse_junit(text)
    }
}

/// The failures of a report that its tool tried again, until they passed (gotestsum, the
/// plugin of Gradle): the same test follows, in the same suite.
#[derive(Default)]
struct Tries(HashMap<(usize, String), Vec<usize>>);

impl Tries {
    /// Of the last of `cases`, in the suite `within`.
    fn told(&mut self, within: usize, cases: &mut [TestCase]) {
        let Some((last, before)) = cases.split_last_mut() else {
            return;
        };
        match last.outcome {
            Outcome::Failed => {
                let tries = self.0.entry((within, last.key())).or_default();
                tries.push(before.len());
            }
            // Its key is costly to make, and most reports have no failure.
            Outcome::Passed if !self.0.is_empty() => {
                for index in self.0.remove(&(within, last.key())).unwrap_or_default() {
                    before[index].tried_again = true;
                }
            }
            _ => {}
        }
    }
}

/// The tests of `cases` as their tool settled them, when it says that they pass: a failure
/// that was tried again and passed is told by the test that passed, [`TestCase::flaky`].
pub fn settled(cases: Vec<TestCase>) -> Vec<TestCase> {
    let mut whys: HashMap<String, String> = HashMap::new();
    let mut out = Vec::with_capacity(cases.len());
    for mut case in cases {
        if case.tried_again {
            let why = case.message.take().unwrap_or_default();
            whys.entry(case.key()).or_insert(why);
            continue;
        }
        if case.outcome == Outcome::Passed && !whys.is_empty() {
            case.flaky = whys.remove(&case.key()).or(case.flaky);
        }
        out.push(case);
    }
    out
}

/// The tests of a JUnit XML report.
pub fn parse_junit(xml: &str) -> Result<Vec<TestCase>, String> {
    let mut reader = Reader::from_str(xml);
    // Those it is in, by their name and their file.
    let mut suites: Vec<(String, Option<String>)> = Vec::new();
    // Which suite of the report, not those of the same name.
    let (mut count, mut within) = (0, Vec::new());
    let mut tries = Tries::default();
    let mut again = false;
    let mut cases = Vec::new();
    let mut current: Option<TestCase> = None;
    // What the test is said to be, with the message of the report, and the text that follows.
    let mut said: Option<(Outcome, Option<String>)> = None;
    let mut body = String::new();
    let mut printing = false;
    loop {
        let event = reader.read_event().map_err(|e| {
            format!(
                "not a JUnit report: {e} (at byte {})",
                reader.error_position()
            )
        })?;
        match event {
            // One without a test, `<testsuite/>`, is none of those that follow.
            Event::Start(tag) if tag.name().as_ref() == "testsuite" => {
                let file = ["file", "filepath"].iter().find_map(|k| attribute(&tag, k));
                suites.push((attribute(&tag, "name").unwrap_or_default(), file));
                count += 1;
                within.push(count);
            }
            Event::Start(tag) if tag.name().as_ref() == "testcase" => {
                current = Some(case(&tag, &suites));
            }
            Event::Empty(tag) if tag.name().as_ref() == "testcase" => {
                cases.push(case(&tag, &suites));
                tries.told(within.last().copied().unwrap_or(0), &mut cases);
            }
            // It passed, tried again (Surefire, nextest).
            Event::Start(tag) if flaky_element(&tag) && current.is_some() => {
                said = Some((Outcome::Passed, attribute(&tag, "message")));
                again = true;
                body.clear();
            }
            Event::Empty(tag) if flaky_element(&tag) => {
                if let Some(case) = current.as_mut().filter(|c| c.flaky.is_none()) {
                    let why = reason(case, attribute(&tag, "message"), "");
                    case.flaky = Some(why.unwrap_or_default());
                }
            }
            Event::End(tag)
                if again && ["flakyFailure", "flakyError"].contains(&tag.name().as_ref()) =>
            {
                again = false;
                if let (Some(case), Some((_, message))) = (current.as_mut(), said.take())
                    && case.flaky.is_none()
                {
                    case.flaky = Some(reason(case, message, &body).unwrap_or_default());
                }
            }
            Event::Start(tag) if current.is_some() && result(&tag).is_some() => {
                said = result(&tag).map(|outcome| (outcome, attribute(&tag, "message")));
                body.clear();
            }
            Event::Empty(tag) if result(&tag).is_some() => {
                if let (Some(case), Some(outcome)) = (current.as_mut(), result(&tag)) {
                    is(case, outcome, attribute(&tag, "message"), "");
                }
            }
            Event::End(tag) if matches!(tag.name().as_ref(), "failure" | "error" | "skipped") => {
                if let (Some(case), Some((outcome, message))) = (current.as_mut(), said.take()) {
                    is(case, outcome, message, &body);
                }
            }
            // What it printed says more than CTest does: `Failed`.
            Event::Start(tag) if tag.name().as_ref() == "system-out" => {
                printing = (current.as_ref())
                    .is_some_and(|c| c.outcome == Outcome::Failed && c.message.is_none());
                body.clear();
            }
            Event::End(tag) if tag.name().as_ref() == "system-out" => {
                if let Some(case) = current.as_mut().filter(|_| printing) {
                    let last = body.lines().map(str::trim).rfind(|l| !l.is_empty());
                    case.message = last.map(str::to_owned);
                }
                printing = false;
            }
            Event::Text(text) if printing || said.is_some() => body.push_str(&text.xml10_content()),
            Event::CData(text) if printing || said.is_some() => {
                body.push_str(&text.xml10_content());
            }
            Event::GeneralRef(entity) if printing || said.is_some() => {
                let whole = format!("&{};", entity.xml10_content());
                body.push_str(&quick_xml::escape::unescape(&whole).unwrap_or_default());
            }
            Event::End(tag) if tag.name().as_ref() == "testcase" => {
                cases.extend(current.take());
                tries.told(within.last().copied().unwrap_or(0), &mut cases);
                said = None;
            }
            Event::End(tag) if tag.name().as_ref() == "testsuite" => {
                suites.pop();
                within.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(cases)
}

fn flaky_element(tag: &BytesStart) -> bool {
    ["flakyFailure", "flakyError"].contains(&tag.name().as_ref())
}

/// What an element says its test is.
fn result(tag: &BytesStart) -> Option<Outcome> {
    match tag.name().as_ref() {
        "failure" | "error" => Some(Outcome::Failed),
        "skipped" => Some(Outcome::Skipped),
        _ => None,
    }
}

/// A test said to have failed, or to be skipped: the first failure tells why.
fn is(case: &mut TestCase, outcome: Outcome, message: Option<String>, body: &str) {
    if case.outcome == Outcome::Failed {
        return;
    }
    case.outcome = outcome;
    case.message = reason(case, message, body);
}

/// Why a test failed or was skipped: the message of the report, unless it says nothing
/// (`Failed`, or what the tool cut with `...`); else the first line of the text that does.
fn reason(case: &TestCase, message: Option<String>, body: &str) -> Option<String> {
    let message = (message.map(|m| m.trim().to_owned())).filter(|m| !m.is_empty());
    // The lines `go test` prints around what the test says.
    let of_go = |text: &str| ["=== ", "--- "].iter().any(|start| text.starts_with(start));
    let nothing = |text: &str| {
        let word = text.trim().trim_end_matches(':').to_lowercase();
        ["failed", "failure", "error", "skipped", "true"].contains(&&*word)
    };
    let told = |m: &String| !nothing(m) && !of_go(m) && !m.ends_with("...");
    if message.as_ref().is_some_and(told) {
        return message;
    }
    // A heading: the test itself (`ATest::testBad`, `test_bad(Minitest::Result) [a.rb:5]:`),
    // or what Jest says of a file it cannot read.
    let itself = format!("{}::{}", case.suite, case.name);
    let heading = |line: &str| {
        let after = line.strip_prefix(&*case.name);
        line == itself || line.starts_with("● ") || after.is_some_and(|r| r.starts_with('('))
    };
    let text = [body, message.as_deref().filter(|m| of_go(m)).unwrap_or("")];
    let mut lines = (text.iter().flat_map(|t| t.lines()))
        .map(str::trim)
        .filter(|l| !l.is_empty() && !nothing(l) && !of_go(l) && !heading(l));
    let first = lines.next();
    // `Expected: 1`, then `Actual: 2`.
    let more = lines.next().filter(|l| l.starts_with("Actual:"));
    match (first, more) {
        (Some(first), Some(more)) => Some(format!("{first}\n{more}")),
        (Some(first), None) => Some(first.to_owned()),
        (None, _) => message.filter(|m| !nothing(m)),
    }
}

fn case(tag: &BytesStart, suites: &[(String, Option<String>)]) -> TestCase {
    let class = attribute(tag, "classname").unwrap_or_default();
    // Not run on purpose, for CTest and GoogleTest, that say it here alone.
    let off = ["status", "result"].iter().any(|key| {
        attribute(tag, key).is_some_and(|v| ["disabled", "notrun", "suppressed"].contains(&&*v))
    });
    let suite = if class == "test" && !suites.is_empty() {
        // `node --test` gives this one to all: the names of its suites tell them apart.
        let names: Vec<&str> = suites.iter().map(|s| s.0.as_str()).collect();
        names.join(" > ")
    } else if class.is_empty() {
        suites.last().map(|s| s.0.clone()).unwrap_or_default()
    } else {
        class
    };
    let of_suite = || suites.iter().rev().find_map(|s| s.1.clone());
    let file = attribute(tag, "file").or_else(of_suite);
    let file = file.map(|f| f.replace('\\', "/").trim_start_matches("./").to_owned());
    let file = file.filter(|f| !f.is_empty() && *f != suite);
    // Surefire, of a class whose preparation failed: a test without a name.
    let (suite, name) = match attribute(tag, "name").filter(|name| !name.is_empty()) {
        Some(name) => (suite, name),
        None => (String::new(), suite),
    };
    TestCase {
        flaky: None,
        tried_again: false,
        file,
        suite,
        name,
        outcome: if off {
            Outcome::Skipped
        } else {
            Outcome::Passed
        },
        duration: seconds(attribute(tag, "time")),
        message: None,
    }
}

/// How many tests passed, failed, were skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

pub fn summary(cases: &[TestCase]) -> Summary {
    let mut s = Summary::default();
    for c in cases {
        match c.outcome {
            Outcome::Passed => s.passed += 1,
            Outcome::Failed => s.failed += 1,
            Outcome::Skipped => s.skipped += 1,
        }
    }
    s
}

/// The tests of one past run, with what it ran on.
#[derive(Clone, Debug)]
pub struct Run {
    pub run: u32,
    /// The commit of the code, when it was a clean checkout of it (nothing uncommitted).
    pub commit: Option<String>,
    pub cases: Vec<TestCase>,
}

/// A test that passed and failed on the same code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flaky {
    pub test: String,
    pub commit: String,
    /// The runs where it passed, and where it failed.
    pub passed_in: Vec<u32>,
    pub failed_in: Vec<u32>,
}

/// Flaky tests in `runs`.
pub fn flaky(runs: &[Run]) -> Vec<Flaky> {
    // Only those that failed once: most never did, and there may be very many.
    let failed: HashSet<String> = (runs.iter().filter(|run| run.commit.is_some()))
        .flat_map(|run| &run.cases)
        .filter(|case| case.outcome == Outcome::Failed || case.flaky.is_some())
        .map(TestCase::key)
        .collect();
    if failed.is_empty() {
        return Vec::new();
    }
    let mut seen: BTreeMap<(String, String), (Vec<u32>, Vec<u32>)> = BTreeMap::new();
    for run in runs {
        let Some(commit) = &run.commit else { continue };
        for case in &run.cases {
            let key = case.key();
            if !failed.contains(&key) {
                continue;
            }
            let entry = seen.entry((key, commit.clone())).or_default();
            if case.flaky.is_some() {
                entry.1.push(run.run);
            }
            match case.outcome {
                Outcome::Passed => entry.0.push(run.run),
                Outcome::Failed => entry.1.push(run.run),
                Outcome::Skipped => {}
            }
        }
    }
    seen.into_iter()
        .filter(|(_, (p, f))| !p.is_empty() && !f.is_empty())
        .map(|((test, commit), (mut passed_in, mut failed_in))| {
            passed_in.sort_unstable();
            failed_in.sort_unstable();
            Flaky {
                test,
                commit,
                passed_in,
                failed_in,
            }
        })
        .collect()
}

/// How a flaky test evolved over the runs looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flakiness {
    pub test: String,
    /// The commits it passed and failed on, the latest first.
    pub commits: Vec<String>,
    /// The runs of those commits that ran it (passed or failed), and those it failed.
    pub runs: usize,
    pub failures: usize,
    /// The latest run it failed in, whatever the code.
    pub last_failure: u32,
    /// The runs after that one that ran it: it passed in all of them.
    pub passed_since: usize,
}

/// How each flaky test of `runs` (the latest first) evolved: those that failed the
/// most lately first (the fewest runs passed since), then the most often failed.
pub fn flakiness(runs: &[Run]) -> Vec<Flakiness> {
    // The commits each flaky test passed and failed on.
    let mut flaky_on: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for found in flaky(runs) {
        flaky_on.entry(found.test).or_default().insert(found.commit);
    }
    if flaky_on.is_empty() {
        return Vec::new();
    }
    let mut evolved: BTreeMap<&str, (Flakiness, bool)> = BTreeMap::new();
    for run in runs {
        for case in run.cases.iter().filter(|c| c.outcome != Outcome::Skipped) {
            let Some((test, on)) = flaky_on.get_key_value(&case.key()) else {
                continue;
            };
            let failed = case.outcome == Outcome::Failed || case.flaky.is_some();
            // Whether its latest failure was found: a flaky test failed at least once.
            let (told, found) = evolved.entry(test).or_insert_with(|| {
                let none = Flakiness {
                    test: test.clone(),
                    commits: Vec::new(),
                    runs: 0,
                    failures: 0,
                    last_failure: 0,
                    passed_since: 0,
                };
                (none, false)
            });
            if !*found {
                if failed {
                    told.last_failure = run.run;
                    *found = true;
                } else {
                    told.passed_since += 1;
                }
            }
            if let Some(commit) = &run.commit
                && on.contains(commit)
            {
                told.runs += 1;
                told.failures += usize::from(failed);
                if !told.commits.contains(commit) {
                    told.commits.push(commit.clone());
                }
            }
        }
    }
    let mut out: Vec<Flakiness> = evolved.into_values().map(|(told, _)| told).collect();
    out.sort_by(|a, b| {
        a.passed_since
            .cmp(&b.passed_since)
            .then(b.failures.cmp(&a.failures))
            .then(a.test.cmp(&b.test))
    });
    out
}

/// The slowest tests of a run, at most `count`, the slowest first.
pub fn slowest(cases: &[TestCase], count: usize) -> Vec<&TestCase> {
    let mut sorted: Vec<&TestCase> = cases
        .iter()
        .filter(|c| c.outcome != Outcome::Skipped)
        .collect();
    sorted.sort_by_cached_key(|c| (std::cmp::Reverse(c.duration), c.key()));
    sorted.truncate(count);
    sorted
}

/// A test now much slower than it used to be.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Regression {
    pub test: String,
    /// The median of its earlier durations.
    pub before: Duration,
    pub now: Duration,
}

fn median(mut values: Vec<Duration>) -> Option<Duration> {
    if values.is_empty() {
        return None;
    }
    values.sort();
    Some(values[values.len() / 2])
}

/// The tests of the latest run (the first of `runs`, the latest first) that took at
/// least half as long again as their median before, and 100 ms more at least: a small
/// test that varies by a few milliseconds is not a regression.
pub fn regressions(runs: &[Run]) -> Vec<Regression> {
    let Some((latest, earlier)) = runs.split_first() else {
        return Vec::new();
    };
    // Gone through once, however many tests there are.
    let mut took: HashMap<String, Vec<Duration>> = HashMap::new();
    for case in earlier.iter().flat_map(|r| &r.cases) {
        if case.outcome == Outcome::Passed {
            took.entry(case.key()).or_default().push(case.duration);
        }
    }
    let before: HashMap<String, Duration> = took
        .into_iter()
        .filter_map(|(key, durations)| Some((key, median(durations)?)))
        .collect();
    let mut out = Vec::new();
    for case in latest.cases.iter().filter(|c| c.outcome == Outcome::Passed) {
        let key = case.key();
        if let Some(&before) = before.get(&key)
            && case.duration.as_secs_f64() >= before.as_secs_f64() * 1.5
            && case.duration >= before + Duration::from_millis(100)
        {
            out.push(Regression {
                test: key,
                before,
                now: case.duration,
            });
        }
    }
    out
}

/// The coverage of the latest run that had a coverage report, against the run with one
/// before it: whether it dropped, and in which files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CoverageTrend {
    pub run: u32,
    /// Its share of lines covered, in percent.
    pub percent: f64,
    pub covered: u64,
    pub lines: u64,
    /// The run before it with a coverage report, and its share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<(u32, f64)>,
    /// The points it lost since that run, when it lost some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<f64>,
    /// The files whose share fell: path, before, now (in percent), the largest fall
    /// first, ten at most.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<(String, f64, f64)>,
}

/// Less than this is no change: the rounding of a percentage.
const NO_CHANGE: f64 = 0.005;

/// The trend of the coverage over `runs` (the latest first): the first of them, against
/// the second. None without a run that had a coverage report.
pub fn coverage_trend(runs: &[(u32, coverage::Coverage)]) -> Option<CoverageTrend> {
    let (run, now) = runs.first()?;
    let mut trend = CoverageTrend {
        run: *run,
        percent: now.percent(),
        covered: now.covered,
        lines: now.lines,
        ..CoverageTrend::default()
    };
    let Some((earlier, before)) = runs.get(1) else {
        return Some(trend);
    };
    trend.before = Some((*earlier, before.percent()));
    let fell = before.percent() - now.percent();
    if fell > NO_CHANGE {
        trend.dropped = Some(fell);
    }
    let share = |covered: u64, lines: u64| {
        coverage::Coverage {
            covered,
            lines,
            ..Default::default()
        }
        .percent()
    };
    let mut files: Vec<(String, f64, f64)> = now
        .files
        .iter()
        .filter_map(|(path, covered, lines)| {
            let (_, was_covered, was_lines) = before.files.iter().find(|f| &f.0 == path)?;
            let (was, is) = (share(*was_covered, *was_lines), share(*covered, *lines));
            (was - is > NO_CHANGE).then(|| (path.clone(), was, is))
        })
        .collect();
    files.sort_by(|a, b| (b.1 - b.2).total_cmp(&(a.1 - a.2)).then(a.0.cmp(&b.0)));
    files.truncate(10);
    trend.files = files;
    Some(trend)
}

/// A test at its usual duration, its fastest and slowest, and in how many runs it ran.
type Usual = (TestCase, Duration, Duration, usize);

/// How long each test of the latest run (the first of `runs`) usually takes: its
/// median, its fastest and slowest, over the runs it ran in (not skipped), and in how
/// many runs; the slowest first.
fn usual(runs: &[Run]) -> Vec<Usual> {
    let Some(latest) = runs.first() else {
        return Vec::new();
    };
    let mut seen: HashMap<String, Vec<Duration>> = HashMap::new();
    for case in runs
        .iter()
        .flat_map(|r| &r.cases)
        .filter(|c| c.outcome != Outcome::Skipped)
    {
        seen.entry(case.key()).or_default().push(case.duration);
    }
    let mut out = Vec::new();
    for case in latest
        .cases
        .iter()
        .filter(|c| c.outcome != Outcome::Skipped)
    {
        let key = case.key();
        let Some(durations) = seen.remove(&key) else {
            continue;
        };
        let (fastest, slowest) = (
            durations.iter().copied().min().unwrap_or_default(),
            durations.iter().copied().max().unwrap_or_default(),
        );
        let count = durations.len();
        let mut usual = case.clone();
        usual.duration = median(durations).unwrap_or_default();
        out.push((usual, fastest, slowest, count));
    }
    out.sort_by_cached_key(|(case, ..)| (std::cmp::Reverse(case.duration), case.key()));
    out
}

/// What the tests of the latest run would take on the next one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Estimate {
    pub run: u32,
    /// How many runs it learned from, and the tests it estimates (not skipped).
    pub runs: usize,
    pub tests: usize,
    /// Each test at its usual duration (its median over the runs it ran in), added up.
    pub total: Duration,
    /// Each test at its fastest, and at its slowest.
    pub low: Duration,
    pub high: Duration,
    /// The tests seen in one run only, whose duration is that of their only run.
    pub new: usize,
}

/// The estimate of the duration of the tests of the latest of `runs` (the latest
/// first), or nothing when none of them took any time.
pub fn estimate(runs: &[Run]) -> Option<Estimate> {
    estimated(runs, &usual(runs))
}

fn estimated(runs: &[Run], usual: &[Usual]) -> Option<Estimate> {
    let latest = runs.first()?;
    let total: Duration = usual.iter().map(|u| u.0.duration).sum();
    if total.is_zero() {
        return None;
    }
    Some(Estimate {
        run: latest.run,
        runs: runs.len(),
        tests: usual.len(),
        total,
        low: usual.iter().map(|u| u.1).sum(),
        high: usual.iter().map(|u| u.2).sum(),
        new: usual.iter().filter(|u| u.3 == 1).count(),
    })
}

/// The most tests [`first`] gives.
pub const MAX_FIRST: usize = 20;

/// A test to run before the others: the most likely to reveal a regression.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct First {
    /// `suite::name`, and the name alone, as a test runner takes it to run that test.
    pub test: String,
    pub name: String,
    /// The runs it failed in, the latest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<u32>,
    /// It ran in the latest run only (of several).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new: bool,
    /// Its usual duration.
    pub duration: Duration,
    /// Why it comes first: a failure weighs 1 in the latest run, 1/2 in the one
    /// before, 1/3 in the one before that…; a new test weighs 1/2.
    pub score: f64,
}

/// The tests of the latest of `runs` (the latest first) to run before the others, at
/// most [`MAX_FIRST`]: those that failed lately and the new ones, the most likely to
/// fail first, then the fastest. A test that always passed is not among them.
pub fn first(runs: &[Run]) -> Vec<First> {
    first_of(runs, &usual(runs))
}

fn first_of(runs: &[Run], usual: &[Usual]) -> Vec<First> {
    // The runs each one failed in, the latest first, by their rank and their number.
    let mut failures: BTreeMap<String, Vec<(usize, u32)>> = BTreeMap::new();
    for (rank, run) in runs.iter().enumerate() {
        for case in run.cases.iter().filter(|c| c.outcome == Outcome::Failed) {
            let failed = failures.entry(case.key()).or_default();
            if failed.last().is_none_or(|(last, _)| *last != rank) {
                failed.push((rank, run.run));
            }
        }
    }
    let mut out: Vec<First> = usual
        .iter()
        .filter_map(|(case, _, _, count)| {
            let key = case.key();
            let failed = failures.get(&key).cloned().unwrap_or_default();
            let new = *count == 1 && runs.len() > 1 && failed.is_empty();
            let score = failed
                .iter()
                .map(|(i, _)| 1.0 / (*i as f64 + 1.0))
                .sum::<f64>()
                + if new { 0.5 } else { 0.0 };
            (score > 0.0).then(|| First {
                test: key,
                name: case.name.clone(),
                failed: failed.into_iter().map(|(_, run)| run).collect(),
                new,
                duration: case.duration,
                score,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.duration.cmp(&b.duration))
            .then(a.test.cmp(&b.test))
    });
    out.truncate(MAX_FIRST);
    out
}

/// The runs a test must have been skipped in, all of those it appears in, to be said
/// potentially useless.
pub const SKIPPED_RUNS: usize = 3;

/// Why a test may be useless.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Why {
    /// Skipped in every run it appears in: `runs` of them, since run `since`.
    Skipped { runs: usize, since: u32 },
    /// Reported `times` times in the latest run, under the same suite and name.
    Duplicate { times: usize },
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Skipped { runs, since } => {
                write!(f, "skipped in each of its {runs} runs since #{since}")
            }
            Why::Duplicate { times } => write!(f, "reported {times} times in the same run"),
        }
    }
}

/// A test of the latest run that may be useless.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unneeded {
    pub test: String,
    pub why: Why,
}

/// The tests of the latest of `runs` (the latest first) that may be useless: never
/// run (skipped in every run they appear in, [`SKIPPED_RUNS`] at least), or reported
/// twice or more in the latest run. One whose report says why it is skipped is not: that is
/// known. RUNIX only says so: removing one is a decision.
pub fn unneeded(runs: &[Run]) -> Vec<Unneeded> {
    let Some(latest) = runs.first() else {
        return Vec::new();
    };
    // How many times each is reported, and whether its report says why it is skipped.
    let mut counts: BTreeMap<String, (usize, bool)> = BTreeMap::new();
    for case in &latest.cases {
        let (times, explained) = counts.entry(case.key()).or_default();
        *times += 1;
        *explained |= case.message.is_some();
    }
    // Those skipped: in how many runs, and since which; and those that ran once.
    let mut skipped: HashMap<String, (usize, u32)> = HashMap::new();
    let mut ran: HashSet<String> = HashSet::new();
    for run in runs {
        let mut here: HashSet<String> = HashSet::new();
        for case in &run.cases {
            let key = case.key();
            if !counts.contains_key(&key) {
                continue;
            }
            if case.outcome == Outcome::Skipped {
                here.insert(key);
            } else {
                ran.insert(key);
            }
        }
        for key in here {
            let (times, since) = skipped.entry(key).or_default();
            *times += 1;
            *since = run.run;
        }
    }
    let mut out = Vec::new();
    for (key, (times, explained)) in counts {
        if times > 1 {
            out.push(Unneeded {
                test: key.clone(),
                why: Why::Duplicate { times },
            });
        }
        if let Some(&(runs, since)) = skipped.get(&key)
            && runs >= SKIPPED_RUNS
            && !explained
            && !ran.contains(&key)
        {
            out.push(Unneeded {
                test: key,
                why: Why::Skipped { runs, since },
            });
        }
    }
    out
}

/// The most shards a suggestion of parallelism looks at.
pub const MAX_SHARDS: usize = 8;

/// One more shard is worth it only when it cuts the time of the longest by this share.
const WORTH_A_SHARD: f64 = 0.10;

/// One shard of a split of the tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shard {
    /// The sum of the durations of its tests.
    pub duration: Duration,
    /// Its tests (`suite::name`), the longest first.
    pub tests: Vec<String>,
}

impl Shard {
    /// How many tests it has: `1 test`, `3 tests`.
    pub fn count(&self) -> String {
        match self.tests.len() {
            1 => "1 test".to_owned(),
            n => format!("{n} tests"),
        }
    }

    /// Its first `count` tests, and how many more there are.
    pub fn brief(&self, count: usize) -> String {
        let mut text = self
            .tests
            .iter()
            .take(count)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        if self.tests.len() > count {
            text.push_str(&format!(" and {} more", self.tests.len() - count));
        }
        text
    }
}

/// How the tests of a run would split into shards run side by side.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parallelism {
    pub run: u32,
    /// The tests that ran (not skipped), and their usual durations added up.
    pub tests: usize,
    pub total: Duration,
    /// The longest test: no split goes below it.
    pub longest: Duration,
    /// For 1 to [`MAX_SHARDS`] shards (no more than there are tests), how long the
    /// longest shard would take.
    pub options: Vec<(usize, Duration)>,
    /// The suggested number: the last one that cut that time by a tenth at least.
    pub shards: usize,
    /// The split it suggests, the longest shard first.
    pub split: Vec<Shard>,
}

/// The tests split in `count` shards: each test, the longest first, goes to the
/// shard that has the least to do so far (a split within 4/3 of the best one).
fn split<'a>(cases: &[&'a TestCase], count: usize) -> Vec<(Duration, Vec<&'a TestCase>)> {
    let mut shards = vec![(Duration::ZERO, Vec::new()); count];
    for case in cases {
        let Some(least) = shards.iter_mut().min_by_key(|(duration, _)| *duration) else {
            break;
        };
        least.0 += case.duration;
        least.1.push(*case);
    }
    shards.retain(|(_, tests)| !tests.is_empty());
    shards.sort_by_key(|(duration, _)| std::cmp::Reverse(*duration));
    shards
}

/// The parallelism the tests of the latest of `runs` (the latest first) suggest, each
/// at its usual duration, or nothing when none of them took any time.
pub fn parallelism(runs: &[Run]) -> Option<Parallelism> {
    parallel(runs, &usual(runs))
}

fn parallel(runs: &[Run], usual: &[Usual]) -> Option<Parallelism> {
    let latest = runs.first()?;
    let cases: Vec<&TestCase> = usual.iter().map(|u| &u.0).collect();
    let total: Duration = cases.iter().map(|c| c.duration).sum();
    if total.is_zero() {
        return None;
    }
    let options: Vec<(usize, Duration)> = (1..=MAX_SHARDS.min(cases.len()))
        .map(|n| (n, split(&cases, n)[0].0))
        .collect();
    let mut shards = 1;
    for pair in options.windows(2) {
        let ((_, was), (n, is)) = (pair[0], pair[1]);
        if is.as_secs_f64() > was.as_secs_f64() * (1.0 - WORTH_A_SHARD) {
            break;
        }
        shards = n;
    }
    Some(Parallelism {
        run: latest.run,
        tests: cases.len(),
        total,
        longest: cases[0].duration,
        options,
        shards,
        split: (split(&cases, shards).into_iter())
            .map(|(duration, tests)| Shard {
                duration,
                tests: tests.into_iter().map(TestCase::key).collect(),
            })
            .collect(),
    })
}

/// How many of the last runs of a job say which tests it has, and how long they take.
const TIMED: (usize, usize) = (5, 20);

/// How long the tests of a job usually take, in milliseconds, by the tests of its runs (the
/// latest first): their median, of each that the last runs had. By suite, all its tests
/// together; and by name, alone and after its suite. Then how much each of these failed
/// lately: 1000 in the latest run, 500 in the one before, 333 in the one before that…
pub fn times<'a>(runs: impl Iterator<Item = &'a [TestCase]>) -> [BTreeMap<String, u64>; 3] {
    let mut failed: BTreeMap<String, u64> = BTreeMap::new();
    // By suite, name and file.
    let mut all: HashMap<(&str, &str, &str), Vec<Duration>> = HashMap::new();
    for (at, cases) in runs.filter(|r| !r.is_empty()).take(TIMED.1).enumerate() {
        let fails = cases.iter().filter(|c| c.outcome == Outcome::Failed);
        let names = fails.flat_map(|c| {
            let file = c.file.clone().unwrap_or_default();
            [c.suite.clone(), c.name.clone(), c.key(), file]
        });
        for name in names.filter(|n| !n.is_empty()).collect::<BTreeSet<_>>() {
            *failed.entry(name).or_default() += 1000 / (at as u64 + 1);
        }
        for case in cases.iter().filter(|c| c.outcome != Outcome::Skipped) {
            let file = case.file.as_deref().unwrap_or_default();
            let key = (case.suite.as_str(), case.name.as_str(), file);
            if at < TIMED.0 {
                all.entry(key).or_default().push(case.duration);
            } else if let Some(known) = all.get_mut(&key) {
                known.push(case.duration);
            }
        }
    }
    let (mut suites, mut tests) = (BTreeMap::new(), BTreeMap::new());
    for ((suite, name, file), durations) in all {
        let time = median(durations).unwrap_or_default().as_millis();
        let time = u64::try_from(time).unwrap_or(u64::MAX);
        let add = |to: &mut BTreeMap<String, u64>, name: String| {
            let sum = to.entry(name).or_default();
            *sum = sum.saturating_add(time);
        };
        add(&mut tests, name.to_owned());
        if !file.is_empty() {
            add(&mut suites, file.to_owned());
        }
        if !suite.is_empty() {
            add(&mut suites, suite.to_owned());
            add(&mut tests, format!("{suite}::{name}"));
        }
    }
    [suites, tests, failed]
}

/// What the memory of the tests says, over some runs (the latest first).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// How many runs with tests were looked at.
    pub runs: usize,
    /// The latest of them.
    pub run: Option<u32>,
    /// Its tests.
    pub summary: Summary,
    pub failed: Vec<TestCase>,
    pub slowest: Vec<TestCase>,
    pub flaky: Vec<Flaky>,
    /// How each flaky test evolved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flakiness: Vec<Flakiness>,
    pub regressions: Vec<Regression>,
    /// The coverage of the latest run that had a report of it, and whether it dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<CoverageTrend>,
    /// What the tests of the latest run would take on the next one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<Estimate>,
    /// The tests to run first, the most likely to reveal a regression.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub first: Vec<First>,
    /// The tests of the latest run that may be useless.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unneeded: Vec<Unneeded>,
    /// How the tests of the latest run would split into shards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallelism: Option<Parallelism>,
}

/// The report of `runs`, the latest first.
pub fn analyze(runs: &[Run], slow: usize) -> Report {
    let Some(latest) = runs.first() else {
        return Report::default();
    };
    let usual = usual(runs);
    Report {
        runs: runs.len(),
        run: Some(latest.run),
        summary: summary(&latest.cases),
        failed: latest
            .cases
            .iter()
            .filter(|c| c.outcome == Outcome::Failed)
            .cloned()
            .collect(),
        slowest: slowest(&latest.cases, slow).into_iter().cloned().collect(),
        flaky: flaky(runs),
        flakiness: flakiness(runs),
        coverage: None,
        estimate: estimated(runs, &usual),
        first: first_of(runs, &usual),
        unneeded: unneeded(runs),
        parallelism: parallel(runs, &usual),
        regressions: regressions(runs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As jest (with `JEST_JUNIT_ADD_FILE_ATTRIBUTE`), RSpec, vitest and others write them.
    #[test]
    fn a_path_is_told_from_the_project_by_any_of_its_names() {
        let mac = ["/var/folders/x/T/job", "/private/var/folders/x/T/job/"];
        for path in [
            "/var/folders/x/T/job/src/a.rs",
            "/private/var/folders/x/T/job/src/a.rs",
        ] {
            assert_eq!(within(path, &mac).unwrap(), "src/a.rs");
        }
        let windows = [
            r"C:\Users\RUNNER~1\Temp\job",
            r"\\?\C:\Users\runner\Temp\job",
        ];
        for path in [
            r"C:\Users\runner\Temp\job\src\a.rs",
            r"c:\Users\RUNNER~1\Temp\job\src/a.rs",
            "/C:/Users/runner/Temp/job/src/a.rs",
        ] {
            assert_eq!(within(path, &windows).unwrap(), "src/a.rs", "{path}");
        }
        for path in ["src/a.rs", "/var/folders/x/T/jobs/a.rs", "/var", "/é"] {
            assert_eq!(within(path, &mac), None, "{path}");
        }
    }

    #[test]
    fn the_file_of_a_test_is_kept_when_its_report_says_it() {
        let report = r#"<testsuites>
          <testsuite name="nothing" file="empty.js"/>
          <testcase name="alone"/>
          <testsuite name="cart">
            <testcase classname="cart adds" name="cart adds" time="0.2" file="tests/cart.test.js"/>
            <testcase classname="spec.cart" name="total" time="0.3" file="./spec/cart_spec.rb"><failure/></testcase>
          </testsuite>
          <testsuite name="CartTest" file="/work/tests/CartTest.php">
            <testsuite name="CartTest::adds"><testcase name="one" classname="CartTest" time="0.5"/></testsuite>
          </testsuite>
          <testsuite name="tests/shop.test.js"><testcase classname="tests/shop.test.js" name="sells" file="tests\shop.test.js"/></testsuite>
        </testsuites>"#;
        let cases = parse(report).unwrap();
        let files: Vec<Option<&str>> = cases.iter().map(|c| c.file.as_deref()).collect();
        assert_eq!(
            files,
            [
                None,
                Some("tests/cart.test.js"),
                Some("spec/cart_spec.rb"),
                Some("/work/tests/CartTest.php"),
                None
            ]
        );
        assert_eq!(cases[0].suite, "");
        let [suites, tests, failed] = times([cases.as_slice()].into_iter());
        assert_eq!(suites["tests/cart.test.js"], 200);
        assert_eq!(suites["spec/cart_spec.rb"], 300);
        assert_eq!(tests["CartTest::one"], 500);
        assert_eq!(failed["spec/cart_spec.rb"], 1000);
    }

    /// As cargo-nextest writes it.
    const NEXTEST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="4" failures="1" errors="0" uuid="x" timestamp="2026-12-01T10:00:00Z" time="1.5">
    <testsuite name="app::api" tests="4" disabled="1" errors="0" failures="1">
        <testcase name="routes::health" classname="app::api" timestamp="2026-12-01T10:00:00Z" time="0.012">
        </testcase>
        <testcase name="routes::login" classname="app::api" time="1.250">
            <failure message="assertion `left == right` failed" type="test failure">thread 'routes::login' panicked
  left: 401
 right: 200</failure>
            <system-out>trying login</system-out>
        </testcase>
        <testcase name="routes::ignored" classname="app::api" time="0">
            <skipped/>
        </testcase>
        <testcase name="db::migrate" classname="app::api" time="0.230"/>
    </testsuite>
</testsuites>"#;

    /// As pytest writes it, with an error written as text only.
    const PYTEST: &str = r#"<?xml version="1.0" encoding="utf-8"?><testsuites><testsuite name="pytest" errors="1" failures="0" skipped="0" tests="2" time="0.5"><testcase classname="tests.test_app" name="test_index" time="0.004" /><testcase classname="tests.test_app" name="test_db" time="0.3"><error>ConnectionRefusedError: [Errno 111]
more</error></testcase></testsuite></testsuites>"#;

    /// Why a test failed or was skipped, as the tools really write it (cut): PHPUnit, Jest,
    /// Minitest, gotestsum, Catch2, CTest, GoogleTest, Swift, node, Surefire.
    #[test]
    fn why_a_test_failed_whatever_the_tool() {
        let of = |case: &str| {
            let suites =
                format!("<testsuites><testsuite name=\"S\">{case}</testsuite></testsuites>");
            let cases = parse(&suites).unwrap();
            assert_eq!(cases.len(), 1, "{case}");
            let c = cases.into_iter().next().unwrap();
            (c.outcome, c.key(), c.message.unwrap_or_default())
        };
        use Outcome::{Failed, Skipped};
        for (case, outcome, key, why) in [
            (
                "<testcase name=\"testBad\" class=\"ATest\" classname=\"ATest\"><failure type=\"E\">ATest::testBad&#10;Failed asserting that two strings are identical.&#10;--- Expected&#10;</failure></testcase>",
                Failed,
                "ATest::testBad",
                "Failed asserting that two strings are identical.",
            ),
            (
                "<testcase classname=\"b\" name=\"b.js\"><error>  ● Test suite failed to run\n\n    cannot load &apos;x&apos; &lt;here&gt;\n\n    &gt; 1 | y</error></testcase>",
                Failed,
                "b::b.js",
                "cannot load 'x' <here>",
            ),
            (
                "<testcase name=\"test_bad\" classname=\"ATest\"><failure type=\"A\" message=\"Expected: 1...\">\nFailure:\ntest_bad(Minitest::Result) [test/a_test.rb:5]:\nExpected: 1\n  Actual: 2\n    </failure></testcase>",
                Failed,
                "ATest::test_bad",
                "Expected: 1\nActual: 2",
            ),
            (
                "<testcase classname=\"a\" name=\"TestBad\"><failure message=\"Failed\" type=\"\">=== RUN   TestBad&#xA;    a_test.go:4: got 1, want 2&#xA;--- FAIL: TestBad (0.00s)&#xA;</failure></testcase>",
                Failed,
                "a::TestBad",
                "a_test.go:4: got 1, want 2",
            ),
            (
                "<testcase classname=\"a\" name=\"TestSkip\"><skipped message=\"=== RUN   TestSkip&#xA;    a_test.go:5: later&#xA;--- SKIP: TestSkip (0.00s)&#xA;\"></skipped></testcase>",
                Skipped,
                "a::TestSkip",
                "a_test.go:5: later",
            ),
            (
                "<testcase classname=\"c.global\" name=\"throws\" status=\"run\"><error type=\"TEST_CASE\">\nFAILED:\nboom\nat c.cc:2\n</error></testcase>",
                Failed,
                "c.global::throws",
                "boom",
            ),
            (
                "<testcase name=\"bad\" classname=\"bad\" status=\"fail\"><failure message=\"Failed\"/><properties/><system-out>starting\noops\n</system-out></testcase>",
                Failed,
                "bad::bad",
                "oops",
            ),
            (
                "<testcase name=\"slow\" classname=\"slow\" status=\"fail\"><failure message=\"Timeout\"/><system-out>starting</system-out></testcase>",
                Failed,
                "slow::slow",
                "Timeout",
            ),
            (
                "<testcase name=\"off\" classname=\"off\" status=\"disabled\"><system-out>Disabled</system-out></testcase>",
                Skipped,
                "off::off",
                "",
            ),
            (
                "<testcase name=\"DISABLED_Later\" status=\"notrun\" result=\"suppressed\" classname=\"Math\" />",
                Skipped,
                "Math::DISABLED_Later",
                "",
            ),
            (
                "<testcase name=\"Fails\" classname=\"Math\"><failure message=\"g.cc:2&#x0A;why\" type=\"\"><![CDATA[g.cc:2\nwhy]]></failure><failure message=\"g.cc:9\" type=\"\"><![CDATA[g.cc:9]]></failure></testcase>",
                Failed,
                "Math::Fails",
                "g.cc:2\nwhy",
            ),
            (
                "<testcase name=\"cdata\" classname=\"Math\"><failure><![CDATA[a < b & c]]></failure></testcase>",
                Failed,
                "Math::cdata",
                "a < b & c",
            ),
            (
                "<testcase classname=\"A.Math\" name=\"off()\"><skipped>later</skipped></testcase>",
                Skipped,
                "A.Math::off()",
                "later",
            ),
            (
                "<testcase name=\"later\" classname=\"test\"><skipped type=\"skipped\" message=\"true\"/></testcase>",
                Skipped,
                "S::later",
                "",
            ),
            (
                "<testcase name=\"\" classname=\"BTest\" time=\"0.06\"><error message=\"no db\" type=\"E\"><![CDATA[E: no db]]></error></testcase>",
                Failed,
                "BTest",
                "no db",
            ),
        ] {
            let wanted = (outcome, key.to_owned(), why.to_owned());
            assert_eq!(of(case), wanted, "{case}");
        }
        // The suites of `node --test`, whose tests are all of the class `test`.
        let node = "<testsuites><testcase name=\"alone\" classname=\"test\"/><testsuite name=\"math\"><testcase name=\"ok\" classname=\"test\"/><testsuite name=\"deep\"><testcase name=\"ok\" classname=\"test\"/></testsuite></testsuite></testsuites>";
        let keys: Vec<String> = parse(node).unwrap().iter().map(TestCase::key).collect();
        assert_eq!(keys, ["test::alone", "math::ok", "math > deep::ok"]);
    }

    /// As gotestsum, the plugin of Gradle, Surefire and nextest write it.
    #[test]
    fn a_test_that_passes_when_tried_again_is_unstable_and_not_failed() {
        let told = |xml: &str| {
            let cases = settled(parse(xml).unwrap());
            let told: Vec<(String, Outcome, Option<String>)> = (cases.into_iter())
                .map(|c| (c.name, c.outcome, c.flaky))
                .collect();
            told
        };
        let why = |why: &str| Some(why.to_owned());
        let of_go = "<testsuites><testsuite name=\"p\"><testcase classname=\"p\" name=\"TestWobbly\"><failure message=\"Failed\" type=\"\">=== RUN   TestWobbly&#xA;    a_test.go:5: not ready yet&#xA;--- FAIL: TestWobbly (0.00s)&#xA;</failure></testcase><testcase classname=\"p\" name=\"TestSteady\"/><testcase classname=\"p\" name=\"TestWobbly\"></testcase></testsuite></testsuites>";
        assert_eq!(
            told(of_go),
            [
                ("TestSteady".into(), Outcome::Passed, None),
                (
                    "TestWobbly".into(),
                    Outcome::Passed,
                    why("a_test.go:5: not ready yet")
                ),
            ]
        );
        let of_gradle = "<testsuite name=\"W\"><testcase name=\"wobbly()\" classname=\"W\"><failure message=\"first\"/></testcase><testcase name=\"wobbly()\" classname=\"W\"><failure message=\"second\"/></testcase><testcase name=\"wobbly()\" classname=\"W\"/><testcase name=\"never()\" classname=\"W\"><failure message=\"no\"/></testcase><testcase name=\"never()\" classname=\"W\"><failure message=\"no\"/></testcase></testsuite>";
        let never = ("never()".to_owned(), Outcome::Failed, None);
        assert_eq!(
            told(of_gradle),
            [
                ("wobbly()".into(), Outcome::Passed, why("first")),
                never.clone(),
                never
            ]
        );
        let of_surefire = "<testsuite name=\"W\" flakes=\"1\"><testcase name=\"wobbly\" classname=\"W\"><flakyFailure message=\"not ready\" type=\"E\"><stackTrace>at x</stackTrace></flakyFailure><flakyError message=\"later\"/></testcase><testcase name=\"bad\" classname=\"W\"><failure message=\"no\"/><rerunFailure message=\"no\"/></testcase></testsuite>";
        assert_eq!(
            told(of_surefire),
            [
                ("wobbly".into(), Outcome::Passed, why("not ready")),
                ("bad".into(), Outcome::Failed, None),
            ]
        );
        // The same test of two suites (two browsers, two versions): it failed in one.
        let two = "<testsuites><testsuite name=\"b\"><testcase name=\"t\" classname=\"c\"><failure/></testcase></testsuite><testsuite name=\"b\"><testcase name=\"t\" classname=\"c\"/></testsuite></testsuites>";
        assert_eq!(summary(&settled(parse(two).unwrap())).failed, 1);
        let json = [
            r#"{"Action":"run","Package":"p","Test":"T"}"#,
            r#"{"Action":"output","Package":"p","Test":"T","Output":"    a_test.go:5: not yet\n"}"#,
            r#"{"Action":"fail","Package":"p","Test":"T"}"#,
            r#"{"Action":"fail","Package":"p"}"#,
            r#"{"Action":"run","Package":"p","Test":"T"}"#,
            r#"{"Action":"pass","Package":"p","Test":"T"}"#,
            r#"{"Action":"pass","Package":"p"}"#,
        ];
        let cases = settled(parse(&json.join("\n")).unwrap());
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].flaky.as_deref(), Some("a_test.go:5: not yet"));
        // It is one of the flaky tests, by this run alone.
        let run = Run {
            run: 7,
            commit: Some("c".into()),
            cases,
        };
        let found = flaky(&[run]);
        assert_eq!(
            (&*found[0].passed_in, &*found[0].failed_in),
            (&[7][..], &[7][..])
        );
    }

    #[test]
    fn junit_reports_are_read() {
        let cases = parse_junit(NEXTEST).unwrap();
        assert_eq!(cases.len(), 4);
        assert_eq!(cases[0].key(), "app::api::routes::health");
        assert_eq!(cases[0].duration, Duration::from_millis(12));
        assert_eq!(cases[1].outcome, Outcome::Failed);
        assert_eq!(
            cases[1].message.as_deref(),
            Some("assertion `left == right` failed")
        );
        assert_eq!(cases[2].outcome, Outcome::Skipped);
        assert_eq!(cases[3].outcome, Outcome::Passed);
        assert_eq!(
            summary(&cases),
            Summary {
                passed: 2,
                failed: 1,
                skipped: 1
            }
        );

        let cases = parse_junit(PYTEST).unwrap();
        assert_eq!(cases[1].outcome, Outcome::Failed);
        assert_eq!(
            cases[1].message.as_deref(),
            Some("ConnectionRefusedError: [Errno 111]")
        );
        assert!(parse_junit("<testsuites><testcase").is_err());
    }

    fn case(name: &str, outcome: Outcome, ms: u64) -> TestCase {
        TestCase {
            flaky: None,
            tried_again: false,
            file: None,
            suite: "s".into(),
            name: name.into(),
            outcome,
            duration: Duration::from_millis(ms),
            message: None,
        }
    }

    #[test]
    fn the_tests_split_in_the_shards_worth_having() {
        let ms = Duration::from_millis;
        let run = |cases: Vec<TestCase>| Run {
            run: 7,
            commit: None,
            cases,
        };
        let p = parallelism(&[run(vec![
            case("e", Outcome::Passed, 1000),
            case("a", Outcome::Passed, 4000),
            case("c", Outcome::Failed, 2000),
            case("skipped", Outcome::Skipped, 9000),
            case("b", Outcome::Passed, 3000),
            case("d", Outcome::Passed, 2000),
        ])])
        .unwrap();
        assert_eq!(
            (p.run, p.tests, p.total, p.longest),
            (7, 5, ms(12000), ms(4000))
        );
        assert_eq!(
            p.options,
            vec![
                (1, ms(12000)),
                (2, ms(6000)),
                (3, ms(4000)),
                (4, ms(4000)),
                (5, ms(4000))
            ]
        );
        assert_eq!(p.shards, 3);
        let split: Vec<(Duration, Vec<&str>)> = p
            .split
            .iter()
            .map(|s| (s.duration, s.tests.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(
            split,
            vec![
                (ms(4000), vec!["s::a"]),
                (ms(4000), vec!["s::b", "s::e"]),
                (ms(4000), vec!["s::c", "s::d"]),
            ]
        );
        // One test takes nearly all the time: no split is worth it.
        let p = parallelism(&[run(vec![
            case("long", Outcome::Passed, 10000),
            case("short", Outcome::Passed, 100),
        ])])
        .unwrap();
        assert_eq!(p.shards, 1);
        assert_eq!(p.split.len(), 1);
        assert_eq!(p.split[0].tests, vec!["s::long", "s::short"]);
        assert_eq!(p.split[0].brief(1), "s::long and 1 more");
        assert_eq!(p.split[0].brief(2), "s::long, s::short");
        assert_eq!(p.split[0].count(), "2 tests");
        // Nothing that took any time: nothing to say.
        assert!(parallelism(&[run(vec![case("x", Outcome::Skipped, 5)])]).is_none());
        assert!(analyze(&[], 3).parallelism.is_none());
    }

    #[test]
    fn the_tests_likely_to_reveal_a_regression_come_first() {
        let ms = Duration::from_millis;
        let run = |run, cases| Run {
            run,
            commit: None,
            cases,
        };
        // The latest first.
        let runs = [
            run(
                4,
                vec![
                    case("steady", Outcome::Passed, 10),
                    case("broke_now", Outcome::Failed, 900),
                    case("broke_before", Outcome::Passed, 50),
                    case("broke_long_ago", Outcome::Passed, 20),
                    case("brand_new", Outcome::Passed, 300),
                    case("off", Outcome::Skipped, 0),
                    case("often", Outcome::Passed, 40),
                ],
            ),
            run(
                3,
                vec![
                    case("steady", Outcome::Passed, 10),
                    case("broke_now", Outcome::Passed, 800),
                    case("broke_before", Outcome::Failed, 60),
                    case("broke_long_ago", Outcome::Passed, 20),
                    case("off", Outcome::Failed, 5),
                    case("often", Outcome::Failed, 40),
                ],
            ),
            run(
                2,
                vec![
                    case("steady", Outcome::Passed, 10),
                    case("broke_long_ago", Outcome::Passed, 20),
                    case("often", Outcome::Failed, 40),
                ],
            ),
            run(
                1,
                vec![
                    case("broke_long_ago", Outcome::Failed, 20),
                    case("often", Outcome::Passed, 40),
                ],
            ),
        ];
        let first = first(&runs);
        let order: Vec<(&str, &[u32], bool)> = first
            .iter()
            .map(|f| (f.name.as_str(), f.failed.as_slice(), f.new))
            .collect();
        // `broke_now` (1) and `often` (1/2 + 1/3) before `broke_before` and `brand_new`
        // (1/2 each, the fastest first), then `broke_long_ago` (1/4); `steady` always
        // passed, `off` was skipped in the latest run.
        assert_eq!(
            order,
            vec![
                ("broke_now", &[4][..], false),
                ("often", &[3, 2][..], false),
                ("broke_before", &[3][..], false),
                ("brand_new", &[][..], true),
                ("broke_long_ago", &[1][..], false),
            ]
        );
        assert_eq!(first[0].test, "s::broke_now");
        assert_eq!(first[0].duration, ms(900));
        assert_eq!(first[2].duration, ms(60));
        assert!((first[1].score - (0.5 + 1.0 / 3.0)).abs() < 1e-9);
        assert_eq!(analyze(&runs, 3).first, first);
        // One run: no test is new, only those that failed in it come first.
        let alone = super::first(&runs[..1]);
        assert_eq!(alone.len(), 1);
        assert_eq!(alone[0].name, "broke_now");
        assert!(super::first(&[]).is_empty());
    }

    #[test]
    fn the_tests_that_may_be_useless() {
        let run = |run, cases| Run {
            run,
            commit: None,
            cases,
        };
        let skipped = |name| case(name, Outcome::Skipped, 0);
        // The latest first.
        let runs = [
            run(
                9,
                vec![
                    skipped("never"),
                    skipped("lately"),
                    skipped("young"),
                    case("twice", Outcome::Passed, 5),
                    case("twice", Outcome::Passed, 5),
                    case("ok", Outcome::Passed, 5),
                ],
            ),
            run(
                8,
                vec![
                    skipped("never"),
                    skipped("lately"),
                    skipped("young"),
                    case("ok", Outcome::Passed, 5),
                ],
            ),
            run(7, vec![case("ok", Outcome::Passed, 5)]),
            run(
                6,
                vec![skipped("never"), case("lately", Outcome::Passed, 5)],
            ),
        ];
        let found = unneeded(&runs);
        // `lately` ran in #6, `young` was skipped in two runs only.
        assert_eq!(
            found,
            vec![
                Unneeded {
                    test: "s::never".into(),
                    why: Why::Skipped { runs: 3, since: 6 },
                },
                Unneeded {
                    test: "s::twice".into(),
                    why: Why::Duplicate { times: 2 },
                },
            ]
        );
        assert_eq!(
            found[0].why.to_string(),
            "skipped in each of its 3 runs since #6"
        );
        assert_eq!(found[1].why.to_string(), "reported 2 times in the same run");
        assert_eq!(
            serde_json::to_value(&found[0].why).unwrap(),
            serde_json::json!({"kind": "skipped", "runs": 3, "since": 6})
        );
        assert_eq!(analyze(&runs, 3).unneeded, found);
        assert!(unneeded(&[]).is_empty());
        // Its report says why it is skipped: nothing to find out.
        let mut runs = runs;
        for case in runs[0].cases.iter_mut().filter(|c| c.name == "never") {
            case.message = Some("checked while the program runs".into());
        }
        let left: Vec<String> = unneeded(&runs).into_iter().map(|u| u.test).collect();
        assert_eq!(left, ["s::twice"]);
    }

    #[test]
    fn the_duration_of_the_tests_is_estimated_from_their_usual_one() {
        let ms = Duration::from_millis;
        let run = |run, cases| Run {
            run,
            commit: None,
            cases,
        };
        // The latest first: `a` was once much slower, `c` is new, `d` was skipped.
        let runs = [
            run(
                3,
                vec![
                    case("a", Outcome::Passed, 1000),
                    case("b", Outcome::Failed, 500),
                    case("c", Outcome::Passed, 200),
                    case("d", Outcome::Skipped, 0),
                ],
            ),
            run(
                2,
                vec![
                    case("a", Outcome::Passed, 3000),
                    case("b", Outcome::Passed, 400),
                    case("d", Outcome::Passed, 100),
                ],
            ),
            run(
                1,
                vec![
                    case("a", Outcome::Passed, 1100),
                    case("b", Outcome::Passed, 600),
                ],
            ),
        ];
        let e = estimate(&runs).unwrap();
        assert_eq!(
            e,
            Estimate {
                run: 3,
                runs: 3,
                tests: 3,
                // a at 1.1 s (its median), b at 0.5 s, c at 0.2 s.
                total: ms(1800),
                low: ms(1600),
                high: ms(3800),
                new: 1,
            }
        );
        // The shards are made of the usual durations, not those of the last run.
        let p = parallelism(&runs).unwrap();
        assert_eq!((p.total, p.longest, p.shards), (ms(1800), ms(1100), 2));
        assert_eq!(p.split[0].tests, ["s::a"]);
        assert_eq!(p.split[1].tests, ["s::b", "s::c"]);
        assert_eq!(p.split[1].duration, ms(700));
        let report = analyze(&runs, 3);
        assert_eq!(report.estimate, Some(e));
        assert!(estimate(&[]).is_none());
        assert!(estimate(&[run(4, vec![case("x", Outcome::Skipped, 9)])]).is_none());
    }

    #[test]
    fn a_drop_of_the_coverage_and_the_files_it_fell_in() {
        let report = |files: &[(&str, u64, u64)]| {
            let mut c = coverage::Coverage::default();
            c.merge(coverage::Coverage {
                covered: 0,
                lines: 0,
                files: files
                    .iter()
                    .map(|(p, covered, lines)| ((*p).to_owned(), *covered, *lines))
                    .collect(),
                ..Default::default()
            });
            c
        };
        assert_eq!(coverage_trend(&[]), None);
        let now = report(&[("src/a.rs", 5, 10), ("src/b.rs", 9, 10), ("src/c.rs", 1, 4)]);
        let before = report(&[("src/a.rs", 9, 10), ("src/b.rs", 9, 10), ("src/c.rs", 2, 4)]);
        let only = coverage_trend(&[(7, now.clone())]).unwrap();
        assert_eq!((only.run, only.covered, only.lines), (7, 15, 24));
        assert_eq!((only.before, only.dropped), (None, None));

        let trend = coverage_trend(&[(7, now.clone()), (5, before.clone())]).unwrap();
        assert_eq!(trend.before.map(|b| b.0), Some(5));
        let dropped = trend.dropped.unwrap();
        assert!((dropped - (20.0 / 24.0 * 100.0 - 15.0 / 24.0 * 100.0)).abs() < 1e-9);
        // The largest fall first; b.rs did not fall.
        let files: Vec<&str> = trend.files.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(files, ["src/a.rs", "src/c.rs"]);
        assert_eq!((trend.files[0].1, trend.files[0].2), (90.0, 50.0));

        // Risen, or the same: no drop.
        let up = coverage_trend(&[(8, before.clone()), (7, now)]).unwrap();
        assert_eq!((up.dropped, up.files.len()), (None, 0));
        let same = coverage_trend(&[(9, before.clone()), (8, before)]).unwrap();
        assert_eq!(same.dropped, None);
    }

    #[test]
    fn flaky_tests_are_those_that_changed_on_the_same_code() {
        use Outcome::*;
        let runs = vec![
            Run {
                run: 3,
                commit: Some("abc".into()),
                cases: vec![case("a", Failed, 1), case("b", Passed, 1)],
            },
            Run {
                run: 2,
                commit: Some("abc".into()),
                cases: vec![case("a", Passed, 1), case("b", Passed, 1)],
            },
            // Another commit: a change of result there is not flakiness.
            Run {
                run: 1,
                commit: Some("old".into()),
                cases: vec![case("b", Failed, 1)],
            },
            // Uncommitted changes: not counted.
            Run {
                run: 4,
                commit: None,
                cases: vec![case("b", Failed, 1)],
            },
        ];
        assert_eq!(
            flaky(&runs),
            vec![Flaky {
                test: "s::a".into(),
                commit: "abc".into(),
                passed_in: vec![2],
                failed_in: vec![3]
            }]
        );
    }

    #[test]
    fn how_flaky_tests_evolve_over_the_commits() {
        use Outcome::*;
        let run = |run: u32, commit: Option<&str>, cases: Vec<TestCase>| Run {
            run,
            commit: commit.map(str::to_owned),
            cases,
        };
        // The latest first. `a` was flaky on `old` and on `new`, then passed twice;
        // `b` was flaky on `new` and failed in the latest run; `c` never was flaky.
        let runs = vec![
            run(
                9,
                Some("next"),
                vec![case("a", Passed, 1), case("b", Failed, 1)],
            ),
            run(8, None, vec![case("a", Skipped, 1), case("b", Passed, 1)]),
            run(
                7,
                Some("next"),
                vec![case("a", Passed, 1), case("c", Failed, 1)],
            ),
            run(
                6,
                Some("new"),
                vec![case("a", Failed, 1), case("b", Failed, 1)],
            ),
            run(
                5,
                Some("new"),
                vec![case("a", Passed, 1), case("b", Passed, 1)],
            ),
            run(
                4,
                Some("old"),
                vec![case("a", Failed, 1), case("c", Passed, 1)],
            ),
            run(3, Some("old"), vec![case("a", Failed, 1)]),
            run(2, Some("old"), vec![case("a", Passed, 1)]),
        ];
        assert_eq!(
            flakiness(&runs),
            vec![
                Flakiness {
                    test: "s::b".into(),
                    commits: vec!["new".into()],
                    runs: 2,
                    failures: 1,
                    last_failure: 9,
                    passed_since: 0,
                },
                Flakiness {
                    test: "s::a".into(),
                    commits: vec!["new".into(), "old".into()],
                    runs: 5,
                    failures: 3,
                    last_failure: 6,
                    // #7 and #9; skipped in #8, which does not count.
                    passed_since: 2,
                },
            ]
        );
        assert_eq!(analyze(&runs, 3).flakiness, flakiness(&runs));
        assert!(flakiness(&runs[..2]).is_empty());
    }

    #[test]
    fn slow_tests_and_duration_regressions() {
        use Outcome::*;
        let latest = vec![
            case("fast", Passed, 10),
            case("slow", Passed, 900),
            case("jitter", Passed, 60),
        ];
        let names: Vec<String> = slowest(&latest, 2).iter().map(|c| c.key()).collect();
        assert_eq!(names, ["s::slow", "s::jitter"]);
        let runs = vec![
            Run {
                run: 3,
                commit: None,
                cases: latest.clone(),
            },
            Run {
                run: 2,
                commit: None,
                cases: vec![
                    case("slow", Passed, 300),
                    case("jitter", Passed, 20),
                    case("fast", Passed, 10),
                ],
            },
            Run {
                run: 1,
                commit: None,
                cases: vec![case("slow", Passed, 320), case("jitter", Passed, 25)],
            },
        ];
        // jitter tripled, but by 40 ms only: not a regression.
        assert_eq!(
            regressions(&runs),
            vec![Regression {
                test: "s::slow".into(),
                before: Duration::from_millis(320),
                now: Duration::from_millis(900)
            }]
        );
    }
}
