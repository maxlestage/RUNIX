//! What a job measured: how long its benchmarks take, how much its load test serves, how
//! big what it builds is. Read from the reports of the usual tools (`cargo bench` and
//! Criterion with `--output-format bencher`, `go test -bench`, hyperfine, pytest-benchmark,
//! Google Benchmark, JMH, BenchmarkDotNet, Vitest, k6, Locust, autocannon), or from a list of its own for anything else:
//! `[{ "name": "binary", "value": 1234, "unit": "B" }]`.
//!
//! A measure is compared with what it usually is: the median of the last runs that have it,
//! so that one odd run counts for nothing.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One thing measured.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Measure {
    pub name: String,
    /// `ns` for every duration, whatever its tool wrote it in; else as the tool says it
    /// (`B/op`, `ops/s`), or nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    /// Always finite.
    pub value: f64,
    /// More is better (a throughput); less is, otherwise (a duration, a size).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more_is_better: bool,
    /// What it usually is, on the branch it is compared with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<f64>,
}

// Neither a report nor JSON gives a number that is not equal to itself.
impl Eq for Measure {}

/// The most measures a job keeps: the others are counted.
pub const KEPT: usize = 1000;
/// How many of the last runs say what a measure usually is.
pub const RUNS: usize = 5;
/// The change, in percent, from which a measure is told as worse or better.
pub const NOTABLE: f64 = 5.0;
/// The longest name kept.
const NAME: usize = 200;

/// The measures of a job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measures {
    /// The tools that took them.
    pub tools: BTreeSet<String>,
    /// By name, [`KEPT`] at most.
    pub list: Vec<Measure>,
    /// Those that were too many to be kept.
    #[serde(default, skip_serializing_if = "none_left")]
    pub left_out: u64,
}

fn none_left(n: &u64) -> bool {
    *n == 0
}

impl Measure {
    /// How much worse than before, in percent of what it was; negative when better. None
    /// when nothing says what it was. What was 0 and is not any more is infinitely worse
    /// (or better).
    pub fn worse(&self) -> Option<f64> {
        let before = self.before?;
        let more = self.value - before;
        let share = if more == 0.0 {
            0.0
        } else if before == 0.0 {
            f64::INFINITY.copysign(more)
        } else {
            more * 100.0 / before.abs()
        };
        Some(if self.more_is_better { -share } else { share })
    }

    /// The value, with its unit: `1.24 ms`, `64 B/op`.
    pub fn told(&self) -> String {
        told(self.value, &self.unit)
    }

    /// `330 ns, was 300 ns (+10.0 %)`, or `300 ns, as usual`.
    pub fn compared(&self) -> String {
        let Some(before) = self.before else {
            return self.told();
        };
        if before == self.value {
            return format!("{}, as usual", self.told());
        }
        let change = if before == 0.0 {
            String::new()
        } else {
            format!(" ({:+.1} %)", (self.value - before) * 100.0 / before.abs())
        };
        format!("{}, was {}{change}", self.told(), told(before, &self.unit))
    }

    fn key(&self) -> (&str, &str, bool) {
        (&self.name, &self.unit, self.more_is_better)
    }
}

/// Three digits that matter, or all those before the point.
fn short(value: f64) -> String {
    let size = value.abs();
    let decimals = match size {
        s if s >= 100.0 || s == s.trunc() => 0,
        s if s >= 10.0 => 1,
        s if s >= 1.0 => 2,
        s if s >= 0.001 => 4,
        _ => return format!("{value:.2e}"),
    };
    format!("{value:.decimals$}")
}

fn told(value: f64, unit: &str) -> String {
    match unit {
        "" => short(value),
        "ns" => {
            let (scale, unit) = match value.abs() {
                v if v < 1e3 => (1.0, "ns"),
                v if v < 1e6 => (1e3, "µs"),
                v if v < 1e9 => (1e6, "ms"),
                _ => (1e9, "s"),
            };
            format!("{} {unit}", short(value / scale))
        }
        unit => format!("{} {unit}", short(value)),
    }
}

impl Measures {
    /// Compares them with `before`: what they usually are.
    pub fn against(&mut self, before: &[Measure]) {
        let known: BTreeMap<_, f64> = before.iter().map(|m| (m.key(), m.value)).collect();
        for measure in &mut self.list {
            measure.before = known.get(&measure.key()).copied();
        }
    }

    /// Those with something to be compared with, the worst first.
    pub fn worst(&self) -> Vec<(&Measure, f64)> {
        let mut all: Vec<_> = (self.list.iter())
            .filter_map(|m| Some((m, m.worse()?)))
            .collect();
        all.sort_by(|(a, x), (b, y)| y.total_cmp(x).then_with(|| a.name.cmp(&b.name)));
        all
    }

    /// `12 measures: 2 worse by 5 % or more, 1 better, 1 new`.
    pub fn summary(&self) -> String {
        let all = self.list.len() as u64 + self.left_out;
        let mut text = format!("{all} measure{}", if all == 1 { "" } else { "s" });
        let compared = self.worst();
        if compared.is_empty() {
            return text;
        }
        let worse = compared.iter().filter(|(_, w)| *w >= NOTABLE).count();
        let better = compared.iter().filter(|(_, w)| *w <= -NOTABLE).count();
        let new = self.list.len() - compared.len();
        let mut parts = Vec::new();
        if worse > 0 {
            parts.push(format!("{worse} worse by {NOTABLE} % or more"));
        }
        if better > 0 && worse > 0 {
            parts.push(format!("{better} better"));
        } else if better > 0 {
            parts.push(format!("{better} better by {NOTABLE} % or more"));
        }
        if worse + better == 0 {
            parts.push("none changed by 5 % or more".into());
        }
        if new > 0 {
            parts.push(format!("{new} new"));
        }
        text.push_str(": ");
        text.push_str(&parts.join(", "));
        text
    }

    /// Adds another report. A measure taken again is the last one taken.
    pub fn merge(&mut self, other: Measures) {
        self.tools.extend(other.tools);
        self.left_out += other.left_out;
        let taken: BTreeSet<_> = other.list.iter().map(Measure::key).collect();
        self.list.retain(|m| !taken.contains(&m.key()));
        self.list.extend(other.list);
        self.settle();
    }

    fn settle(&mut self) {
        self.list.sort_by(|a, b| a.key().cmp(&b.key()));
        let left = self.list.len().saturating_sub(KEPT);
        self.list.truncate(KEPT);
        self.left_out += left as u64;
    }
}

/// What the measures usually are: the median of each over the last [`RUNS`] of `runs`, the
/// newest first, that have it.
pub fn usual<'a>(runs: impl IntoIterator<Item = &'a Measures>) -> Vec<Measure> {
    let mut all: BTreeMap<(&str, &str, bool), Vec<f64>> = BTreeMap::new();
    for run in runs.into_iter().take(RUNS) {
        for m in &run.list {
            all.entry(m.key()).or_default().push(m.value);
        }
    }
    medians(all)
}

/// A measure on one run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub run: u64,
    pub commit: String,
    pub value: f64,
}

/// How a measure of a job changed over the runs of a branch: what a comparison with the last
/// runs does not see, a little worse each time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trend {
    pub project: String,
    pub workflow: String,
    pub branch: String,
    pub job: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more_is_better: bool,
    /// The oldest first.
    pub points: Vec<Point>,
    /// What it was at the beginning and what it is now: the medians of the first and of the
    /// last [`RUNS`] runs, or of half of them when they are fewer than twice that.
    pub first: f64,
    pub last: f64,
    /// How much worse it became, in percent; negative when better, left out when it was 0
    /// and is not any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worse: Option<f64>,
}

impl Trend {
    /// The trend of `measure` over `points`, the oldest first: at least one.
    pub fn new(of: [&str; 4], measure: &Measure, points: Vec<Point>) -> Trend {
        let each = (points.len() / 2).clamp(1, RUNS);
        let median = |points: &[Point]| {
            let values = points.iter().map(|p| p.value).collect();
            medians([(("", "", false), values)])[0].value
        };
        let first = median(&points[..each.min(points.len())]);
        let last = median(&points[points.len().saturating_sub(each)..]);
        let [project, workflow, branch, job] = of.map(str::to_owned);
        let compared = Measure {
            value: last,
            before: Some(first),
            ..measure.clone()
        };
        Trend {
            project,
            workflow,
            branch,
            job,
            name: measure.name.clone(),
            unit: measure.unit.clone(),
            more_is_better: measure.more_is_better,
            points,
            first,
            last,
            worse: compared.worse().filter(|w| w.is_finite()),
        }
    }

    fn compared(&self) -> Measure {
        Measure {
            name: self.name.clone(),
            unit: self.unit.clone(),
            value: self.last,
            more_is_better: self.more_is_better,
            before: Some(self.first),
        }
    }

    /// How much worse it became; what was 0 and is not any more, infinitely.
    pub fn drift(&self) -> f64 {
        self.compared().worse().unwrap_or(0.0)
    }

    /// `352 ns, was 289 ns (+21.9 %)`.
    pub fn told(&self) -> String {
        self.compared().compared()
    }
}

/// A value with its unit, as [`Measure::told`] says it.
pub fn value_text(value: f64, unit: &str) -> String {
    told(value, unit)
}

fn medians<N: Into<String>, U: Into<String>>(
    all: impl IntoIterator<Item = ((N, U, bool), Vec<f64>)>,
) -> Vec<Measure> {
    (all.into_iter())
        .map(|((name, unit, more_is_better), mut values)| {
            values.sort_by(f64::total_cmp);
            let (n, half) = (values.len(), values.len() / 2);
            let value = if n % 2 == 1 {
                values[half]
            } else {
                f64::midpoint(values[half - 1], values[half])
            };
            Measure {
                name: name.into(),
                unit: unit.into(),
                value,
                more_is_better,
                before: None,
            }
        })
        .collect()
}

/// What a report holds, as it is read. A benchmark run several times is the median of them.
#[derive(Default)]
struct Read {
    all: BTreeMap<(String, String, bool), Vec<f64>>,
}

impl Read {
    fn add(&mut self, name: &str, unit: &str, value: f64, more_is_better: bool) {
        if !value.is_finite() || name.trim().is_empty() {
            return;
        }
        let (unit, value) = match nanoseconds(unit) {
            Some(scale) => ("ns", value * scale),
            None => (unit, value),
        };
        let name: String = (name.trim().chars())
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(NAME)
            .collect();
        (self.all)
            .entry((name, unit.chars().take(20).collect(), more_is_better))
            .or_default()
            .push(value);
    }

    fn done(self, tool: &str) -> Result<Measures, String> {
        if self.all.is_empty() {
            return Err(format!("no measure in this report of {tool}"));
        }
        let mut measures = Measures {
            tools: [tool.to_owned()].into(),
            list: medians(self.all),
            left_out: 0,
        };
        measures.settle();
        Ok(measures)
    }
}

/// How many nanoseconds in a unit of time.
fn nanoseconds(unit: &str) -> Option<f64> {
    Some(match unit {
        "ns" | "nanosecond" => 1.0,
        "us" | "µs" | "μs" | "microsecond" => 1e3,
        "ms" | "millisecond" => 1e6,
        "s" | "sec" | "second" | "seconds" => 1e9,
        _ => return None,
    })
}

/// The measures of a report. `roots`: where the project is on the machine of the tool, for
/// the paths it writes whole ([`crate::within`]).
pub fn parse(text: &str, roots: &[&str]) -> Result<Measures, String> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if !text.starts_with(['{', '[']) {
        return lines(text);
    }
    let report: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let of = |name: &str| report.get(name).and_then(Value::as_array);
    if let Some(list) = report.as_array() {
        if list.iter().any(|b| b.get("primaryMetric").is_some()) {
            return jmh(list);
        }
        if list.iter().any(|b| b.get("response_times").is_some()) {
            return locust(list);
        }
        return own(list);
    }
    if let Some(list) = of("benchmarks") {
        return if list.iter().any(|b| b.get("stats").is_some()) {
            pytest(list)
        } else {
            google(list)
        };
    }
    if let Some(list) = of("Benchmarks") {
        return dotnet(list);
    }
    if let Some(files) = of("files") {
        return vitest(files);
    }
    if let Some(files) = of("testResults") {
        return vitest_5(files, roots);
    }
    if report.get("latency").is_some() && report.get("requests").is_some() {
        return autocannon(&report);
    }
    if let Some(list) = of("results") {
        return hyperfine(list, report["primary_metric"].as_str());
    }
    if let Some(metrics) = report.get("metrics").and_then(Value::as_object) {
        return k6(metrics);
    }
    Err(UNKNOWN.into())
}

const UNKNOWN: &str = "not a report of cargo bench, Criterion (--output-format bencher), \
     go test -bench, hyperfine, pytest-benchmark, Google Benchmark, JMH, BenchmarkDotNet, \
     Vitest, k6, Locust or autocannon, nor a list of \
     { \"name\", \"value\", \"unit\" }";

/// The lines of `cargo bench` (and of Criterion with `--output-format bencher`) and those of
/// `go test -bench`, among whatever else they say.
fn lines(text: &str) -> Result<Measures, String> {
    let mut read = Read::default();
    let number = |s: &str| s.replace(',', "").parse::<f64>().ok();
    // `test sum ... bench:       1,234 ns/iter (+/- 56)`
    for line in text.lines() {
        let told = (line.trim().strip_prefix("test ")).and_then(|l| l.split_once(" ... bench:"));
        let Some((name, rest)) = told else { continue };
        let mut words = rest.split_whitespace();
        if let (Some(value), Some(unit)) = (words.next().and_then(number), words.next())
            && let Some(unit) = unit.strip_suffix("/iter")
        {
            read.add(name, unit, value, false);
        }
    }
    if !read.all.is_empty() {
        return read.done("cargo bench");
    }
    // `BenchmarkSum-4   131846   289.0 ns/op   0 B/op   0 allocs/op`, after `pkg: shop`.
    let mut package = "";
    let mut found: Vec<(&str, &str, Vec<&str>)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("pkg: ") {
            package = name.trim();
        }
        let mut words = line.split_whitespace();
        let (Some(name), Some(times)) = (words.next(), words.next()) else {
            continue;
        };
        if name.starts_with("Benchmark") && times.parse::<u64>().is_ok() {
            found.push((package, name, words.collect()));
        }
    }
    // The number of processors, when all of them end with the same: it is not in the name.
    let processors = |name: &str| {
        let (_, n) = name.rsplit_once('-')?;
        n.parse::<u16>().is_ok().then(|| format!("-{n}"))
    };
    let same = found.first().and_then(|(_, name, _)| processors(name));
    let same = same.filter(|p| found.iter().all(|(_, name, _)| name.ends_with(p.as_str())));
    for (package, name, words) in &found {
        let name = (same.as_deref()).map_or(*name, |p| name.strip_suffix(p).unwrap_or(name));
        let name = match *package {
            "" => name.to_owned(),
            package => format!("{package}.{name}"),
        };
        for [value, unit] in words.as_chunks::<2>().0 {
            let Some(value) = number(value) else {
                continue;
            };
            match *unit {
                "ns/op" => read.add(&name, "ns", value, false),
                // The same as the time, said the other way round.
                "MB/s" => {}
                unit => read.add(
                    &format!("{name} ({unit})"),
                    unit,
                    value,
                    unit.ends_with("/s"),
                ),
            }
        }
    }
    if read.all.is_empty() {
        return Err(UNKNOWN.into());
    }
    read.done("go test")
}

fn text<'a>(of: &'a Value, name: &str) -> &'a str {
    of.get(name).and_then(Value::as_str).unwrap_or_default()
}

/// Its duration is told in seconds; version 2 measures more than durations.
fn hyperfine(list: &[Value], primary: Option<&str>) -> Result<Measures, String> {
    let mut read = Read::default();
    for run in list {
        let name = text(run, "command");
        if let Some(value) = run["median"].as_f64() {
            read.add(name, "s", value, false);
        } else if let Some(primary) = primary {
            let told = &run["summary"][primary];
            if let Some(value) = told["median"].as_f64() {
                read.add(name, text(told, "unit"), value, false);
            }
        }
    }
    read.done("hyperfine")
}

fn pytest(list: &[Value]) -> Result<Measures, String> {
    let mut read = Read::default();
    for run in list {
        if let Some(value) = run["stats"]["median"].as_f64() {
            read.add(text(run, "fullname"), "s", value, false);
        }
    }
    read.done("pytest-benchmark")
}

fn google(list: &[Value]) -> Result<Measures, String> {
    let mut read = Read::default();
    for run in list {
        if run["error_occurred"].as_bool() == Some(true) {
            return Err(format!(
                "{} failed: {}",
                text(run, "name"),
                text(run, "error_message")
            ));
        }
        // Its own mean and median of the repetitions, beside them.
        if text(run, "run_type") == "aggregate" && text(run, "aggregate_name") != "median" {
            continue;
        }
        let name = match text(run, "run_name") {
            "" => text(run, "name"),
            name => name,
        };
        if let Some(value) = run["real_time"].as_f64() {
            read.add(name, text(run, "time_unit"), value, false);
        }
    }
    read.done("Google Benchmark")
}

fn jmh(list: &[Value]) -> Result<Measures, String> {
    let mut read = Read::default();
    for run in list {
        let params: Vec<String> = (run["params"].as_object().into_iter().flatten())
            .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
            .collect();
        let mut name = text(run, "benchmark").to_owned();
        if !params.is_empty() {
            name.push_str(&format!(" ({})", params.join(", ")));
        }
        let told = &run["primaryMetric"];
        // JMH writes "NaN" when it could not tell.
        let Some(value) = told["score"].as_f64() else {
            continue;
        };
        let unit = text(told, "scoreUnit");
        match unit.split_once('/') {
            Some(("ops", per)) if nanoseconds(per).is_some() => {
                let scale = nanoseconds(per).unwrap_or(1e9);
                read.add(&name, "ops/s", value * 1e9 / scale, true);
            }
            Some((time, "op")) => read.add(&name, time, value, false),
            _ => read.add(&name, unit, value, text(run, "mode") == "thrpt"),
        }
    }
    read.done("JMH")
}

/// Every duration of BenchmarkDotNet is in nanoseconds.
fn dotnet(list: &[Value]) -> Result<Measures, String> {
    let mut read = Read::default();
    for run in list {
        let name = text(run, "FullName");
        // One that failed has none.
        if let Some(value) = run["Statistics"]["Median"].as_f64() {
            read.add(name, "ns", value, false);
        }
        // With `[MemoryDiagnoser]`.
        if let Some(value) = run["Memory"]["BytesAllocatedPerOperation"].as_f64() {
            read.add(&format!("{name} (B/op)"), "B/op", value, false);
        }
    }
    read.done("BenchmarkDotNet")
}

/// `vitest bench --outputJson`, up to Vitest 4. Its durations are in milliseconds.
fn vitest(files: &[Value]) -> Result<Measures, String> {
    let mut read = Read::default();
    let of = |value: &Value, name: &str| value[name].as_array().cloned().unwrap_or_default();
    for group in files.iter().flat_map(|file| of(file, "groups")) {
        // `src/sum.bench.js > sum`
        let within = text(&group, "fullName");
        for run in of(&group, "benchmarks") {
            // Its first versions wrote no median.
            let value = run["median"].as_f64().or(run["mean"].as_f64());
            if let Some(value) = value {
                read.add(
                    &format!("{within} > {}", text(&run, "name")),
                    "ms",
                    value,
                    false,
                );
            }
        }
    }
    read.done("Vitest")
}

/// `vitest bench --reporter=json`, since Vitest 5: the benchmarks of each test.
fn vitest_5(files: &[Value], roots: &[&str]) -> Result<Measures, String> {
    let mut read = Read::default();
    let of = |value: &Value, name: &str| value[name].as_array().cloned().unwrap_or_default();
    for file in files {
        let path = text(file, "name");
        // Outside of the project, its name alone: its folder may be another one next time.
        let last = || path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned();
        let path = crate::within(path, roots).unwrap_or_else(last);
        for test in of(file, "assertionResults") {
            for group in of(&test, "benchmarks") {
                for run in of(&group, "tasks") {
                    if let Some(value) = run["latency"]["p50"].as_f64() {
                        let name =
                            format!("{path} > {} > {}", text(&group, "name"), text(&run, "name"));
                        read.add(&name, "ms", value, false);
                    }
                }
            }
        }
    }
    read.done("Vitest")
}

/// `locust --json`: how many answers took each number of milliseconds, request by request.
fn locust(list: &[Value]) -> Result<Measures, String> {
    let mut read = Read::default();
    for request in list {
        let name = format!("{} {}", text(request, "method"), text(request, "name"));
        let count = |field: &str| request[field].as_f64().unwrap_or_default();
        let mut times: Vec<(f64, f64)> = (request["response_times"].as_object().into_iter())
            .flatten()
            .filter_map(|(time, n)| Some((time.parse().ok()?, n.as_f64()?)))
            .collect();
        times.sort_by(|a, b| a.0.total_cmp(&b.0));
        let all: f64 = times.iter().map(|(_, n)| n).sum();
        for (said, share) in [("median", 0.5), ("p95", 0.95)] {
            let mut before = 0.0;
            let at = times.iter().find(|(_, n)| {
                before += n;
                before >= all * share
            });
            if let Some((time, _)) = at {
                read.add(&format!("{name} {said}"), "ms", *time, false);
            }
        }
        let requests = count("num_requests");
        if requests > 0.0 {
            let failed = count("num_failures") / requests;
            read.add(&format!("{name} failed"), "", failed, false);
        }
        let lasted = count("last_request_timestamp") - count("start_time");
        if lasted > 0.0 {
            read.add(&name, "/s", requests / lasted, true);
        }
    }
    read.done("Locust")
}

/// `autocannon --json`: a load on one address.
fn autocannon(report: &Value) -> Result<Measures, String> {
    let mut read = Read::default();
    // The path alone: a port chosen by the machine is another one next time.
    let url = text(report, "url");
    let path = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = path.find('/').map_or("/", |at| &path[at..]);
    let name = match text(report, "title") {
        "" => path,
        title => title,
    };
    let of = |field: &str| report[field].as_f64().unwrap_or_default();
    if let Some(rate) = report["requests"]["average"].as_f64() {
        read.add(name, "/s", rate, true);
    }
    for (field, said) in [("p50", "median"), ("p97_5", "p97.5")] {
        if let Some(value) = report["latency"][field].as_f64() {
            read.add(&format!("{name} {said}"), "ms", value, false);
        }
    }
    // Those without an answer, and those answered otherwise than by a success.
    let lost = of("errors") + of("timeouts");
    let all = of("2xx") + of("non2xx") + lost;
    if all > 0.0 {
        let failed = (of("non2xx") + lost) / all;
        read.add(&format!("{name} failed"), "", failed, false);
    }
    read.done("autocannon")
}

/// Both of its forms: `--summary-export`, and the data of `handleSummary`. Its durations are
/// in milliseconds; what a request is made of (its connection, its wait…) is left to it.
fn k6(metrics: &serde_json::Map<String, Value>) -> Result<Measures, String> {
    const REQUESTS: [&str; 6] = [
        "blocked",
        "connecting",
        "receiving",
        "sending",
        "tls_handshaking",
        "waiting",
    ];
    let mut read = Read::default();
    for (name, metric) in metrics {
        let part = name.strip_prefix("http_req_").unwrap_or_default();
        if REQUESTS.iter().any(|p| part.starts_with(p))
            || name.contains("{expected_response:true}")
            || ["vus", "vus_max", "data_sent", "data_received"].contains(&name.as_str())
        {
            continue;
        }
        let values = metric.get("values").unwrap_or(metric);
        let of = |stat: &str| values.get(stat).and_then(Value::as_f64);
        if let (Some(median), Some(high)) = (of("med"), of("p(95)")) {
            let time = text(metric, "contains") == "time"
                || [
                    "http_req_",
                    "iteration_",
                    "grpc_",
                    "ws_",
                    "group_",
                    "browser_",
                ]
                .iter()
                .any(|p| name.starts_with(p));
            let unit = if time { "ms" } else { "" };
            read.add(&format!("{name} median"), unit, median, false);
            read.add(&format!("{name} p95"), unit, high, false);
        } else if let Some(rate) = of("rate").filter(|_| of("count").is_some()) {
            read.add(name, "/s", rate, true);
        } else if let Some(share) = of("rate")
            .or(of("value"))
            .filter(|_| of("passes").is_some())
        {
            // A share of failures is better low; a share of checks that passed, high.
            read.add(name, "", share, !name.contains("failed"));
        }
    }
    read.done("k6")
}

/// The list a script writes itself.
fn own(list: &[Value]) -> Result<Measures, String> {
    let mut read = Read::default();
    for (n, one) in list.iter().enumerate() {
        let wrong = |what: &str| format!("measure {}: {what}", n + 1);
        let name = text(one, "name");
        if name.trim().is_empty() {
            return Err(wrong("no `name`"));
        }
        let value = (one["value"].as_f64()).ok_or_else(|| wrong("`value` is not a number"))?;
        let more = match one.get("better").map(Value::as_str) {
            None | Some(Some("lower")) => false,
            Some(Some("higher")) => true,
            _ => return Err(wrong("`better` is `lower` or `higher`")),
        };
        read.add(name, text(one, "unit"), value, more);
    }
    read.done("the job")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Measures, String> {
        super::parse(text, &[])
    }

    fn one(value: f64, more_is_better: bool, before: Option<f64>) -> Measure {
        Measure {
            name: "a".into(),
            unit: "ns".into(),
            value,
            more_is_better,
            before,
        }
    }

    #[test]
    fn worse_is_more_time_or_less_throughput() {
        assert_eq!(one(330.0, false, Some(300.0)).worse(), Some(10.0));
        assert_eq!(one(150.0, true, Some(300.0)).worse(), Some(50.0));
        assert_eq!(one(270.0, false, Some(300.0)).worse(), Some(-10.0));
        assert_eq!(one(330.0, false, None).worse(), None);
        // An allocation where there was none.
        assert_eq!(one(1.0, false, Some(0.0)).worse(), Some(f64::INFINITY));
        assert_eq!(one(0.0, false, Some(0.0)).worse(), Some(0.0));
        assert_eq!(
            one(330.0, false, Some(300.0)).compared(),
            "330 ns, was 300 ns (+10.0 %)"
        );
        assert_eq!(one(1.0, false, Some(0.0)).compared(), "1 ns, was 0 ns");
        assert_eq!(one(0.0, false, Some(0.0)).compared(), "0 ns, as usual");
    }

    #[test]
    fn values_are_told_as_people_read_them() {
        for (value, unit, said) in [
            (45.03, "ns", "45.0 ns"),
            (1_240.0, "ns", "1.24 µs"),
            (11_325_421.0, "ns", "11.3 ms"),
            (2e9, "ns", "2 s"),
            (64.0, "B/op", "64 B/op"),
            (318_704_911.38, "ops/s", "318704911 ops/s"),
            (0.0, "", "0"),
            (0.0123, "", "0.0123"),
        ] {
            assert_eq!(told(value, unit), said);
        }
    }

    #[test]
    fn what_is_usual_is_the_median_of_the_last_runs() {
        let run = |value: f64| Measures {
            list: vec![one(value, false, None)],
            ..Measures::default()
        };
        // One odd run changes nothing; the sixth is too old to count.
        let runs = [
            run(100.0),
            run(900.0),
            run(101.0),
            run(99.0),
            run(102.0),
            run(1.0),
        ];
        assert_eq!(usual(&runs)[0].value, 101.0);
        let mut now = run(111.1);
        now.against(&usual(&runs));
        assert_eq!(now.summary(), "1 measure: 1 worse by 5 % or more");
        now.against(&[]);
        assert_eq!(now.summary(), "1 measure");
    }

    #[test]
    fn a_benchmark_run_again_is_its_median_and_the_processors_are_not_in_its_name() {
        let go = "pkg: a/b\nBenchmarkX/size-10-8 10 5 ns/op\nBenchmarkX/size-10-8 10 7 ns/op\nBenchmarkX/size-10-8 10 90 ns/op\nBenchmarkY-8 10 3.5 rows/s\n";
        let m = parse(go).unwrap();
        assert_eq!(m.list[0].name, "a/b.BenchmarkX/size-10");
        assert_eq!(m.list[0].value, 7.0);
        assert!(m.list[1].more_is_better);
        // On one processor Go writes nothing: these are their names.
        let m = parse("BenchmarkX/size-10 10 5 ns/op\nBenchmarkX/size-20 10 7 ns/op\n").unwrap();
        assert_eq!(m.list[1].name, "BenchmarkX/size-20");
        let m = parse("test a::b ... bench:       1,234.5 ns/iter (+/- 56) = 12 MB/s").unwrap();
        assert_eq!((m.list[0].name.as_str(), m.list[0].value), ("a::b", 1234.5));
    }

    #[test]
    fn a_script_writes_its_own_and_is_told_what_is_wrong() {
        let m = parse(
            r#"[{"name":"binary","value":4096,"unit":"B"},{"name":"start","value":1.5,"unit":"ms"},{"name":"hits","value":0.9,"better":"higher"}]"#,
        )
        .unwrap();
        let told: Vec<_> = m.list.iter().map(Measure::told).collect();
        assert_eq!(told, ["4096 B", "0.9000", "1.50 ms"]);
        assert!(m.list[1].more_is_better);
        for (report, why) in [
            (r#"[{"value":1}]"#, "measure 1: no `name`"),
            (r#"[{"name":"a","value":"1"}]"#, "`value` is not a number"),
            (
                r#"[{"name":"a","value":1,"better":"more"}]"#,
                "`lower` or `higher`",
            ),
            ("[]", "no measure"),
            (r#"{"benchmarks":[]}"#, "no measure"),
            ("{}", "not a report of"),
            ("nothing here", "not a report of"),
            ("{", "not JSON"),
        ] {
            let said = parse(report).unwrap_err();
            assert!(said.contains(why), "{report}: {said}");
        }
    }

    #[test]
    fn a_little_worse_each_time_is_seen_over_the_runs() {
        let points: Vec<Point> = (0..20)
            .map(|n| Point {
                run: n,
                commit: "c".into(),
                value: 100.0 * 1.02_f64.powi(n as i32),
            })
            .collect();
        // Never 10 % worse than its last five runs.
        for n in 5..20 {
            let mut now = one(points[n].value, false, None);
            let before = points[n - 5..n].iter().map(|p| p.value).collect();
            now.before = Some(medians([(("a", "ns", false), before)])[0].value);
            assert!(now.worse().unwrap() < 10.0);
        }
        let of = ["acme/app", "ci", "main", "bench"];
        let trend = Trend::new(of, &one(0.0, false, None), points.clone());
        assert!((trend.worse.unwrap() - 34.6).abs() < 0.1, "{trend:?}");
        assert_eq!(trend.told(), "140 ns, was 104 ns (+34.6 %)");
        let alone = Trend::new(of, &one(0.0, true, None), points[..1].to_vec());
        assert_eq!((alone.drift(), alone.first), (0.0, 100.0));
        // From nothing to something: JSON has no infinity.
        let from_none = [0.0, 0.0, 1.0, 1.0].map(|value| Point {
            value,
            ..points[0].clone()
        });
        let trend = Trend::new(of, &one(0.0, false, None), from_none.to_vec());
        assert_eq!((trend.worse, trend.drift()), (None, f64::INFINITY));
    }

    #[test]
    fn a_measure_taken_again_is_the_last_and_too_many_are_counted() {
        let mut a = parse(r#"[{"name":"a","value":1},{"name":"b","value":2}]"#).unwrap();
        a.merge(parse(r#"[{"name":"a","value":3}]"#).unwrap());
        assert_eq!((a.list.len(), a.list[0].value), (2, 3.0));
        let many: Vec<_> = (0..KEPT + 3)
            .map(|n| serde_json::json!({ "name": n.to_string(), "value": n }))
            .collect();
        let many = parse(&serde_json::json!(many).to_string()).unwrap();
        assert_eq!((many.list.len(), many.left_out), (KEPT, 3));
        assert_eq!(many.summary(), "1003 measures");
    }
}
