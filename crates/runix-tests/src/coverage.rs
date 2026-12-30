//! Code coverage, from the reports the usual tools write: LCOV (cargo-llvm-cov, grcov,
//! Istanbul/Jest, c8, gcov via lcov), Cobertura XML (coverage.py, cargo-llvm-cov,
//! Istanbul, coverlet), Clover XML (PHPUnit, Istanbul), the XML of JaCoCo, the profile
//! of `go test -coverprofile`, the JSON of `llvm-cov` (`swift test`, cargo-llvm-cov) and that
//! of `xccov` (Xcode). Lines: how many can run, how many ran.

use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};

/// The lines of each file, by its path: whether each of them ran.
type Seen = BTreeMap<String, BTreeMap<u64, bool>>;

/// Beyond this, in bytes, which lines ran is not kept: only how many did.
const MOST_RAN: usize = 1 << 20;

/// The last line of a file that is believed: a report is what a job wrote.
const LAST_LINE: u64 = 1_000_000;

/// The coverage of a job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// Lines that ran.
    pub covered: u64,
    /// Lines that could run.
    pub lines: u64,
    /// File by file: its path, its covered lines, its lines.
    #[serde(default)]
    pub files: Vec<(String, u64, u64)>,
    /// Which lines of each file ran, so that the reports of several jobs (the parts of one,
    /// `parallel:`) are added up line by line: from the first line on, `3n5c2u` is three
    /// lines without code, five that ran and two that did not. Not kept when it is too long.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ran: BTreeMap<String, String>,
    /// The folder its files are named from, when the report says one (Cobertura).
    #[serde(skip)]
    pub from: Option<String>,
}

/// The lines of a file, written short.
fn short(lines: &BTreeMap<u64, bool>) -> String {
    let mut runs: Vec<(u64, char)> = Vec::new();
    let mut add = |count: u64, kind: char| match runs.last_mut() {
        _ if count == 0 => {}
        Some(last) if last.1 == kind => last.0 += count,
        _ => runs.push((count, kind)),
    };
    let mut next = 1;
    for (line, ran) in lines {
        add(line.saturating_sub(next), 'n');
        add(1, if *ran { 'c' } else { 'u' });
        next = line + 1;
    }
    let run = |(count, kind): &(u64, char)| match count {
        1 => kind.to_string(),
        _ => format!("{count}{kind}"),
    };
    runs.iter().map(run).collect()
}

/// The lines of a file, read back; none that is not one.
fn long(short: &str) -> BTreeMap<u64, bool> {
    let mut lines = BTreeMap::new();
    let (mut next, mut count) = (1u64, None::<u64>);
    for c in short.chars() {
        if let Some(digit) = c.to_digit(10) {
            let so_far = count.unwrap_or(0).saturating_mul(10);
            count = Some(so_far.saturating_add(digit.into()));
            continue;
        }
        let end = next
            .saturating_add(count.take().unwrap_or(1))
            .min(LAST_LINE + 1);
        if c != 'n' {
            lines.extend((next..end).map(|line| (line, c == 'c')));
        }
        next = end;
    }
    lines
}

/// The coverage as it is told: what did not run first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Told {
    /// The share of the lines that ran, in percent.
    pub percent: f64,
    pub covered: u64,
    pub lines: u64,
    /// The files, those with the most lines that did not run first.
    pub files: Vec<File>,
}

/// A file of a [`Told`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub path: String,
    pub covered: u64,
    pub lines: u64,
    /// The lines that did not run, from one to another; empty when only their number is
    /// known.
    #[serde(default)]
    pub missed: Vec<(u64, u64)>,
}

impl File {
    /// `14 of 52 lines not run: 3, 8–12, …`, the first of them.
    pub fn says(&self) -> String {
        const SHOWN: usize = 12;
        let mut which: Vec<String> = (self.missed.iter().take(SHOWN))
            .map(|(from, to)| match from == to {
                true => from.to_string(),
                false => format!("{from}–{to}"),
            })
            .collect();
        if self.missed.len() > SHOWN {
            which.push("…".to_owned());
        }
        let which = match which.is_empty() {
            true => String::new(),
            false => format!(": {}", which.join(", ")),
        };
        let lines = if self.lines == 1 { "line" } else { "lines" };
        let missed = self.lines.saturating_sub(self.covered);
        format!("{missed} of {} {lines} not run{which}", self.lines)
    }
}

/// The lines that did not run. Lines without code between two of them do not part them.
fn ranges(ran: &str) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let mut open = false;
    for (line, ran) in long(ran) {
        match ranges.last_mut() {
            _ if ran => open = false,
            Some(last) if open => last.1 = line,
            _ => {
                ranges.push((line, line));
                open = true;
            }
        }
    }
    ranges
}

fn counted(lines: &BTreeMap<u64, bool>) -> (u64, u64) {
    let covered = lines.values().filter(|ran| **ran).count();
    (covered as u64, lines.len() as u64)
}

impl Coverage {
    fn of(seen: Seen) -> Coverage {
        let mut coverage = Coverage::default();
        for (path, lines) in seen {
            let (covered, all) = counted(&lines);
            coverage.ran.insert(path.clone(), short(&lines));
            coverage.files.push((path, covered, all));
        }
        coverage.sum();
        coverage
    }

    fn sum(&mut self) {
        self.covered = self.files.iter().map(|f| f.1).sum();
        self.lines = self.files.iter().map(|f| f.2).sum();
    }

    /// The share of lines that ran, in percent.
    pub fn percent(&self) -> f64 {
        if self.lines == 0 {
            100.0
        } else {
            self.covered as f64 * 100.0 / self.lines as f64
        }
    }

    /// Whether less than this share of the lines ran; not when there is none.
    pub fn below(&self, percent: u8) -> bool {
        u128::from(self.covered) * 100 < u128::from(self.lines) * u128::from(percent)
    }

    /// Adds another report: of one job, or of another. A line of a file seen twice counts
    /// once, and ran when it did in one of them; when which lines ran is not known, the best
    /// of the two is that of the file.
    pub fn merge(&mut self, mut other: Coverage) {
        let files = std::mem::take(&mut other.files).into_iter();
        let more = files.map(|(path, covered, lines)| {
            let ran = other.ran.remove(&path);
            (path, covered, lines, ran)
        });
        self.add(more);
    }

    /// Adds files, each with which of its lines ran when it is known: all at once, whatever
    /// their number (tens of thousands in a large project).
    fn add(&mut self, more: impl Iterator<Item = (String, u64, u64, Option<String>)>) {
        let mut files: BTreeMap<String, (u64, u64)> =
            self.files.drain(..).map(|(p, c, l)| (p, (c, l))).collect();
        for (path, covered, lines, ran) in more {
            let Some(here) = files.get_mut(&path) else {
                if let Some(ran) = ran {
                    self.ran.insert(path.clone(), ran);
                }
                files.insert(path, (covered, lines));
                continue;
            };
            let both = self.ran.get(&path).zip(ran.as_ref());
            *here = match both.map(|(a, b)| (a == b, long(a), long(b))) {
                Some((true, ..)) => *here,
                Some((false, mut all, more)) => {
                    for (line, ran) in more {
                        *all.entry(line).or_default() |= ran;
                    }
                    self.ran.insert(path, short(&all));
                    counted(&all)
                }
                None => {
                    self.ran.remove(&path);
                    (covered.max(here.0), lines.max(here.1))
                }
            };
        }
        self.files = files.into_iter().map(|(p, (c, l))| (p, c, l)).collect();
        self.sum();
    }

    /// The reports of several jobs, added up; none without a line in one of them.
    pub fn together<'a>(reports: impl Iterator<Item = &'a Coverage>) -> Option<Coverage> {
        reports
            .fold(None, |all: Option<Coverage>, one| {
                let mut all = all.unwrap_or_default();
                all.merge(one.clone());
                Some(all)
            })
            .filter(|all| all.lines > 0)
    }

    /// The paths of the files, from the folder of the project (`roots`: its names, [`crate::within`]) when they are
    /// in it:
    /// each job has its own, and the same file is then the same one for all of them.
    pub fn inside(mut self, roots: &[&str]) -> Coverage {
        let from = self.from.take();
        self.renamed(|path| {
            // `A.php`, of the sources in `/work/src`: when that is in the project too.
            let from = from
                .as_deref()
                .map(|from| from.trim_end_matches(['/', '\\']));
            let whole = from.map(|from| format!("{from}/{path}"));
            let of_source = whole.and_then(|whole| crate::within(&whole, roots));
            let inside = crate::within(path, roots).or(of_source);
            let inside = inside.unwrap_or_else(|| path.replace('\\', "/"));
            Some(inside.trim_start_matches("./").to_owned())
        })
    }

    /// Its files under other names, for those that have one; two that get the same are one.
    pub fn renamed(mut self, name: impl Fn(&str) -> Option<String>) -> Coverage {
        let mut ran = std::mem::take(&mut self.ran);
        let files = std::mem::take(&mut self.files).into_iter();
        let mut all = Coverage::default();
        all.add(files.map(|(path, covered, lines)| {
            let lines_of = ran.remove(&path);
            (name(&path).unwrap_or(path), covered, lines, lines_of)
        }));
        all
    }

    /// What did not run, file by file.
    pub fn told(&self) -> Told {
        let mut files: Vec<File> = (self.files.iter())
            .map(|(path, covered, lines)| File {
                path: path.clone(),
                covered: *covered,
                lines: *lines,
                missed: self.ran.get(path).map_or_else(Vec::new, |ran| ranges(ran)),
            })
            .collect();
        files.sort_by_key(|f| std::cmp::Reverse(f.lines.saturating_sub(f.covered)));
        Told {
            percent: self.percent(),
            covered: self.covered,
            lines: self.lines,
            files,
        }
    }

    /// Without which lines ran when it is too long to be kept.
    pub fn kept(mut self) -> Coverage {
        if self
            .ran
            .iter()
            .map(|(p, r)| p.len() + r.len())
            .sum::<usize>()
            > MOST_RAN
        {
            self.ran.clear();
        }
        self
    }

    /// How many lines ran, file by file, without which: what is shown.
    pub fn counts(&self) -> Coverage {
        Coverage {
            ran: BTreeMap::new(),
            files: self.files.clone(),
            covered: self.covered,
            lines: self.lines,
            from: None,
        }
    }
}

/// An LCOV report: `SF:` a file, `DA:line,hits` its lines (or `LF`/`LH` totals).
pub fn parse_lcov(text: &str) -> Result<Coverage, String> {
    let mut seen = Seen::new();
    // Those whose lines are not told, only how many.
    let mut totals = Vec::new();
    let mut file: Option<(String, BTreeMap<u64, bool>)> = None;
    let (mut found, mut hit) = (None::<u64>, None::<u64>);
    for line in text.lines() {
        let line = line.trim();
        if let Some(path) = line.strip_prefix("SF:") {
            file = Some((path.to_owned(), BTreeMap::new()));
            (found, hit) = (None, None);
        } else if let Some(da) = line.strip_prefix("DA:") {
            let mut parts = da.split(',').map(str::trim);
            let number = parts.next().and_then(|n| n.parse::<u64>().ok());
            let hits = parts.next().and_then(|h| h.parse::<f64>().ok());
            let (Some(number), Some(hits)) = (number, hits) else {
                return Err(format!("LCOV: `{line}` is not a line"));
            };
            if let Some((_, lines)) = &mut file {
                *lines.entry(number.min(LAST_LINE)).or_default() |= hits > 0.0;
            }
        } else if let Some(n) = line.strip_prefix("LF:") {
            found = n.trim().parse().ok();
        } else if let Some(n) = line.strip_prefix("LH:") {
            hit = n.trim().parse().ok();
        } else if line == "end_of_record" {
            let (path, lines) = file.take().ok_or("LCOV: end_of_record without SF:")?;
            if lines.is_empty() {
                let all = found.unwrap_or(0);
                totals.push((path, hit.unwrap_or(0).min(all), all));
            } else {
                let of = seen.entry(path).or_default();
                for (line, ran) in lines {
                    *of.entry(line).or_default() |= ran;
                }
            }
        }
    }
    if seen.is_empty() && totals.is_empty() {
        return Err("LCOV: no file (SF: … end_of_record)".into());
    }
    let mut coverage = Coverage::of(seen);
    coverage.merge(Coverage {
        files: totals,
        ..Coverage::default()
    });
    Ok(coverage)
}

/// The profile of `go test -coverprofile`: `file.go:3.26,4.18 1 1`, a block from a line (and
/// a column) to another, its statements and how many times it ran. A line two blocks share
/// ran when one of them did.
pub fn parse_go(text: &str) -> Result<Coverage, String> {
    let mut seen = Seen::new();
    let lines = text.lines().map(str::trim);
    for line in lines.filter(|l| !l.is_empty() && !l.starts_with("mode:")) {
        let block = || -> Option<(&str, u64, u64, bool)> {
            let (path, block) = line.rsplit_once(':')?;
            let mut parts = block.split_whitespace();
            let (from, to) = parts.next()?.split_once(',')?;
            let number = |place: &str| place.split_once('.')?.0.parse::<u64>().ok();
            parts.next()?.parse::<u64>().ok()?;
            let ran = parts.next()?.parse::<u64>().ok()? > 0;
            Some((path, number(from)?, number(to)?.min(LAST_LINE), ran))
        };
        let (path, from, to, ran) =
            block().ok_or_else(|| format!("Go: `{line}` is not a block of a profile"))?;
        let of = seen.entry(path.to_owned()).or_default();
        for line in from..=to {
            *of.entry(line).or_default() |= ran;
        }
    }
    Ok(Coverage::of(seen))
}

fn attribute(tag: &BytesStart, name: &str) -> Option<String> {
    let found = tag
        .attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name)?;
    let value = found.normalized_value(quick_xml::XmlVersion::Implicit1_0);
    value.ok().map(|v| v.into_owned())
}

/// A report in XML: Cobertura (each `<class filename>` and its `<line number hits>`), Clover
/// (each `<file path>` and its `<line num count>`; both are a `<coverage>`) or JaCoCo (each
/// `<sourcefile>` of a `<package>`, and its `<line nr ci>`, the instructions that ran).
pub fn parse_xml(xml: &str) -> Result<Coverage, String> {
    let mut reader = Reader::from_str(xml);
    let mut seen = Seen::new();
    let mut root: Option<String> = None;
    let mut package = String::new();
    let mut current: Option<String> = None;
    let (mut sources, mut in_source) = (BTreeSet::new(), false);
    // What names the file, whose end is that of its lines.
    let mut by = String::new();
    // In the methods of a class (Cobertura): its lines have those of the methods, and these
    // may add the one that names each.
    let mut methods = false;
    loop {
        let event = reader.read_event().map_err(|e| format!("coverage: {e}"))?;
        let (tag, whole) = match &event {
            Event::Start(tag) => (tag, false),
            Event::Empty(tag) => (tag, true),
            Event::End(tag) => {
                methods &= tag.name().as_ref() != "methods";
                in_source &= tag.name().as_ref() != "source";
                if tag.name().as_ref() == by {
                    current = None;
                }
                continue;
            }
            Event::Text(text) if in_source => {
                let source = text.xml10_content().trim().to_owned();
                sources.extend(Some(source).filter(|s| !s.is_empty()));
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let name = tag.name();
        let name = name.as_ref();
        let jacoco = root.as_deref() == Some("report");
        match name {
            _ if root.is_none() => root = Some(name.to_owned()),
            "package" => package = attribute(tag, "name").unwrap_or_default(),
            // A class of Clover is in its file, and names none.
            "class" if !jacoco => {
                if let Some(file) = attribute(tag, "filename") {
                    current = (!whole).then_some(file);
                    by = name.to_owned();
                }
            }
            "file" if !jacoco => {
                let path = attribute(tag, "path").or_else(|| attribute(tag, "name"));
                current = path.filter(|_| !whole);
                by = name.to_owned();
            }
            "sourcefile" if jacoco => {
                let file = attribute(tag, "name").unwrap_or_default();
                let path = match package.as_str() {
                    "" => file,
                    package => format!("{package}/{file}"),
                };
                current = (!whole).then_some(path);
                by = name.to_owned();
            }
            "methods" => methods = !whole,
            "source" => in_source = !whole,
            "line" if !methods => {
                let Some(file) = &current else { continue };
                // The line that names a method, which its report counts apart.
                if attribute(tag, "type").as_deref() == Some("method") {
                    continue;
                }
                let first = |names: &[&str]| names.iter().find_map(|n| attribute(tag, n));
                let (Some(number), Some(hits)) = (
                    first(&["number", "num", "nr"]),
                    first(&["hits", "count", "ci"]),
                ) else {
                    continue;
                };
                let number: u64 = number.parse().map_err(|_| "coverage: a line number")?;
                let ran = hits.parse::<u64>().is_ok_and(|h| h > 0);
                let of = seen.entry(file.clone()).or_default();
                *of.entry(number.min(LAST_LINE)).or_default() |= ran;
            }
            _ => {}
        }
    }
    match root.as_deref() {
        Some("coverage" | "report") if !seen.is_empty() => Ok(Coverage {
            // Of several, the report does not say which.
            from: sources.pop_first().filter(|_| sources.is_empty()),
            ..Coverage::of(seen)
        }),
        Some("coverage" | "report") => Err("this coverage report has no line of a file".into()),
        _ => Err("no coverage report in this XML: Cobertura, Clover and JaCoCo are read".into()),
    }
}

/// A report in any of the formats, told by its content.
pub fn parse(text: &str) -> Result<Coverage, String> {
    let start = text.trim_start_matches('\u{feff}').trim_start();
    if start.starts_with('<') {
        parse_xml(start)
    } else if start.starts_with("mode:") {
        parse_go(start)
    } else if start.starts_with('{') {
        parse_json(start)
    } else {
        parse_lcov(text)
    }
}

/// The JSON of `llvm-cov export`, or that of `xccov view --archive --json`.
fn parse_json(text: &str) -> Result<Coverage, String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Report {
        Llvm { data: Vec<Export> },
        Xcode(BTreeMap<String, Vec<Line>>),
    }
    #[derive(Deserialize)]
    struct Export {
        files: Vec<Source>,
    }
    #[derive(Deserialize)]
    struct Source {
        filename: String,
        #[serde(default)]
        segments: Vec<Vec<Part>>,
    }
    #[derive(Deserialize)]
    struct Line {
        line: u64,
        #[serde(rename = "isExecutable")]
        runs: bool,
        #[serde(rename = "executionCount", default)]
        count: f64,
    }
    let report = serde_json::from_str(text).map_err(
        |_| "JSON: neither that of `llvm-cov export` nor that of `xccov view --archive --json`",
    )?;
    let mut seen = Seen::new();
    match report {
        Report::Llvm { data } => {
            for source in data.into_iter().flat_map(|d| d.files) {
                // What SwiftPM fetched or wrote itself, and the tests, which always run.
                let swift = source.filename.ends_with(".swift");
                let mut folders = source.filename.split(['/', '\\']);
                if folders.any(|f| f == ".build" || swift && f == "Tests") {
                    continue;
                }
                let of = seen.entry(source.filename).or_default();
                for (line, ran) in segments(&source.segments) {
                    *of.entry(line).or_default() |= ran;
                }
            }
        }
        Report::Xcode(files) => {
            for (path, lines) in files {
                let lines = lines.into_iter().filter(|l| l.runs && l.line > 0);
                let of = seen.entry(path).or_default();
                for one in lines {
                    *of.entry(one.line.min(LAST_LINE)).or_default() |= one.count > 0.0;
                }
            }
        }
    }
    seen.retain(|_, lines| !lines.is_empty());
    if seen.is_empty() {
        return Err("the coverage has no file of the project".into());
    }
    Ok(Coverage::of(seen))
}

/// A field of a segment of `llvm-cov`: a number or a yes.
#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Part {
    Yes(bool),
    Number(f64),
}

/// The lines of a file, from the segments of `llvm-cov`, each `[line, column, count, counted,
/// begins a region, fills a gap]`, up to the next: as it counts them itself.
fn segments(all: &[Vec<Part>]) -> BTreeMap<u64, bool> {
    let number = |s: &[Part], at: usize| match s.get(at) {
        Some(Part::Number(n)) => *n,
        _ => 0.0,
    };
    let yes = |s: &[Part], at: usize| matches!(s.get(at), Some(Part::Yes(true)));
    let line = |s: &[Part]| (number(s, 0) as u64).clamp(1, LAST_LINE);
    let mut lines = BTreeMap::new();
    let mut before: Option<&[Part]> = None;
    let mut rest = all.iter().map(Vec::as_slice).peekable();
    while let Some(first) = rest.peek() {
        let at = line(first);
        // The lines between two segments: those of the one before.
        if let Some(before) = before.filter(|s| yes(s, 3)) {
            lines.extend((line(before) + 1..at).map(|l| (l, number(before, 2) > 0.0)));
        }
        let mut here = Vec::new();
        while let Some(one) = rest.next_if(|s| line(s) == at) {
            here.push(one);
        }
        let begins = |s: &&&[Part]| yes(s, 3) && yes(s, 4) && !yes(s, 5);
        let skipped = here.first().is_some_and(|s| !yes(s, 3) && yes(s, 4));
        let begun = here.iter().filter(begins).count() > 0;
        let wrapped = before.filter(|s| yes(s, 3));
        if !skipped && (wrapped.is_some() || begun) {
            let ran = wrapped.is_some_and(|s| number(s, 2) > 0.0)
                || here.iter().filter(begins).any(|s| number(s, 2) > 0.0);
            lines.insert(at, ran);
        }
        before = here.last().copied();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `swift test --enable-code-coverage` wrote, and the lines `llvm-cov export
    /// --format=lcov` said of the same run.
    #[test]
    fn the_json_of_llvm_cov_and_of_xcode() {
        let json = include_str!("../tests/llvm-cov.json");
        let c = parse(json).unwrap().inside(&["/work"]);
        let lcov = parse(include_str!("../tests/llvm-cov.lcov")).unwrap();
        assert_eq!(c, lcov.inside(&["/work"]), "line by line");
        assert_eq!(c.files.len(), 1, "the tests and what is generated: {c:?}");
        assert!(c.covered > 0 && c.covered < c.lines, "{c:?}");

        let xccov = r#"{"/work/App/A.swift": [
            {"line": 1, "isExecutable": false},
            {"line": 2, "isExecutable": true, "executionCount": 3, "subranges": []},
            {"line": 3, "isExecutable": true, "executionCount": 0}
        ]}"#;
        let c = parse(xccov).unwrap().inside(&["/work"]);
        assert_eq!(c.files, [("App/A.swift".into(), 1, 2)]);
        for wrong in ["{}", "{\"total\": 3}", "{\"data\": []}", "{"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn lcov_reports() {
        // As cargo-llvm-cov writes it (DA lines and totals).
        let lcov = "TN:\nSF:/src/lib.rs\nFN:1,main\nDA:1,1\nDA:2,0\nDA:3,4\nLF:3\nLH:2\nend_of_record\nSF:/src/util.rs\nDA:1,0\nDA:2,0\nend_of_record\n";
        let c = parse(lcov).unwrap();
        assert_eq!((c.covered, c.lines), (2, 5));
        assert_eq!(c.files[0], ("/src/lib.rs".into(), 2, 3));
        assert_eq!(c.files[1], ("/src/util.rs".into(), 0, 2));
        assert!((c.percent() - 40.0).abs() < 1e-9);
        assert!(parse("nothing").is_err());
    }

    /// Work that grows with the square of the files would take minutes here.
    #[test]
    fn the_coverage_of_a_very_large_project() {
        let lcov: String = (0..60_000)
            .map(|i| format!("SF:/work/src/{i}.js\nDA:1,1\nDA:2,0\nend_of_record\n"))
            .collect();
        let started = std::time::Instant::now();
        let mut c = parse(&lcov).unwrap().inside(&["/work"]);
        c.merge(c.clone());
        assert_eq!(
            (c.covered, c.lines, c.files.len()),
            (60_000, 120_000, 60_000)
        );
        assert!(c.ran.contains_key("src/0.js"));
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(60), "{took:?}");
    }

    #[test]
    fn cobertura_reports() {
        // As coverage.py writes it; the same file in two classes counts once, and Istanbul
        // tells the line of a function among its methods only.
        let xml = r#"<?xml version="1.0" ?>
<coverage line-rate="0.75" version="7.6">
  <packages><package name="app"><classes>
    <class name="a" filename="app/a.py"><methods><method name="f"><lines><line number="9" hits="1"/></lines></method></methods><lines>
      <line number="1" hits="1"/><line number="2" hits="0"/>
    </lines></class>
    <class name="a2" filename="app/a.py"><lines>
      <line number="2" hits="3"/><line number="3" hits="0"/>
    </lines></class>
    <class name="b" filename="app/b.py"><lines><line number="1" hits="2"/></lines></class>
  </classes></package></packages>
</coverage>"#;
        let c = parse(xml).unwrap();
        assert_eq!(
            c.files,
            [("app/a.py".into(), 2, 3), ("app/b.py".into(), 1, 1)]
        );
        assert_eq!((c.covered, c.lines), (3, 4));
        assert!(parse("<testsuite/>").is_err());
    }

    /// As `go test -coverprofile` and vitest (Clover) wrote them, and JaCoCo writes it.
    /// What PHPUnit writes for `src/A.php` of a project in `/work`.
    #[test]
    fn the_files_of_a_folder_of_sources() {
        let of = |source: &str| {
            format!(
                "<coverage><sources>{source}</sources><packages><package><classes><class filename=\"A.php\"><lines><line number=\"5\" hits=\"1\"/></lines></class></classes></package></packages></coverage>"
            )
        };
        for (source, path) in [
            ("<source>/work/src</source>", "src/A.php"),
            ("<source>/work/src/</source>", "src/A.php"),
            ("<source>/work</source>", "A.php"),
            // Elsewhere, or which one is not known.
            ("<source>/ci/src</source>", "A.php"),
            ("<source>.</source>", "A.php"),
            ("<source>/work/a</source><source>/work/b</source>", "A.php"),
            ("", "A.php"),
        ] {
            let c = parse(&of(source)).unwrap().inside(&["/work"]);
            assert_eq!(c.files, [(path.to_owned(), 1, 1)], "{source}");
            assert_eq!(c.ran.keys().next().unwrap(), path);
        }
    }

    #[test]
    fn go_clover_and_jacoco_reports() {
        let go = "mode: set\nexample.org/shop/shop.go:3.26,4.18 1 1\nexample.org/shop/shop.go:4.18,6.3 1 0\nexample.org/shop/shop.go:7.2,8.23 2 1\nexample.org/shop/sub/no.go:3.15,5.2 1 0\nexample.org/shop/sub/no.go:3.15,5.2 1 0\n";
        let c = parse(go).unwrap();
        assert_eq!(c.files[0], ("example.org/shop/shop.go".into(), 4, 6));
        assert_eq!(c.files[1], ("example.org/shop/sub/no.go".into(), 0, 3));
        assert!(parse("mode: set\nshop.go:nothing\n").is_err());
        assert_eq!(parse("mode: atomic\n").unwrap().lines, 0);

        let clover = r#"<coverage generated="1" clover="3.2.0"><project name="All files">
    <metrics statements="5" coveredstatements="2"/>
    <file name="cart.js" path="/work/src/cart.js">
      <metrics statements="5" coveredstatements="2"/>
      <line num="2" count="1" type="cond" truecount="1" falsecount="1"/>
      <line num="3" count="0" type="stmt"/>
      <line num="4" count="9" type="method" name="bad"/>
    </file>
    <file name="/work/src/Cart.php"><class name="Cart" namespace="App"><metrics/></class><line num="8" type="stmt" count="3"/></file>
  </project></coverage>"#;
        let c = parse(clover).unwrap().inside(&["/work"]);
        assert_eq!(
            c.files,
            [("src/Cart.php".into(), 1, 1), ("src/cart.js".into(), 1, 2)]
        );

        let jacoco = r#"<?xml version="1.0"?><!DOCTYPE report PUBLIC "-//JACOCO//DTD Report 1.1//EN" "report.dtd"><report name="shop"><sessioninfo id="a" start="1" dump="2"/><package name="acme"><class name="acme/Cart" sourcefilename="Cart.java"><method name="total" desc="()I" line="3"><counter type="LINE" missed="1" covered="2"/></method></class><sourcefile name="Cart.java"><line nr="3" mi="0" ci="3" mb="0" cb="0"/><line nr="4" mi="2" ci="0" mb="0" cb="0"/><counter type="LINE" missed="1" covered="1"/></sourcefile></package></report>"#;
        assert_eq!(
            parse(jacoco).unwrap().files,
            [("acme/Cart.java".into(), 1, 2)]
        );
        // Nothing read is not all of it covered.
        assert!(parse("<coverage/>").is_err());
        assert!(parse(r#"<report name="x"/>"#).is_err());
    }

    /// The parts of a job each run some of the lines: together, they ran them all.
    #[test]
    fn the_jobs_of_a_pipeline_are_added_up_line_by_line() {
        let one = parse("SF:/a/x\nDA:1,1\nDA:2,0\nDA:10,1\nend_of_record\n").unwrap();
        let two = parse("SF:/b/x\nDA:1,0\nDA:2,4\nDA:11,0\nend_of_record\n").unwrap();
        let (one, two) = (one.inside(&["/a/"]), two.inside(&["/c", "/b"]));
        assert_eq!(one.ran["x"], "cu7nc");
        let all = Coverage::together([&one, &two].into_iter()).unwrap();
        assert_eq!((all.covered, all.lines), (3, 4));
        assert_eq!(all.ran["x"], "2c7ncu");
        assert_eq!(all.files, [("x".to_owned(), 3, 4)]);
        let told = all.told();
        assert_eq!(told.files[0].missed, [(11, 11)]);
        assert_eq!(told.files[0].says(), "1 of 4 lines not run: 11");
        assert_eq!(ranges("3cu5n2uc2u"), [(4, 11), (13, 14)]);
        let many = File {
            lines: 30,
            missed: vec![(1, 2); 13],
            ..File::default()
        };
        assert!(many.says().ends_with("1–2, …"), "{}", many.says());
        assert_eq!(Coverage::together(std::iter::empty()), None);
        // Packages of Go without code: not all of it covered.
        let nothing = parse("mode: set\n").unwrap();
        assert_eq!(Coverage::together([&nothing].into_iter()), None);

        // Which lines ran is not known for one of them: the best.
        let best = Coverage::together([&one, &two.counts()].into_iter()).unwrap();
        assert_eq!((best.covered, best.lines), (2, 3));
        assert!(best.ran.is_empty());

        // What a report says of its lines is bounded.
        assert_eq!(long("999999999999999999999c").len() as u64, LAST_LINE);
        assert_eq!(long(&short(&long("3n5c2un"))), long("3n5c2u"));
        let many = Coverage {
            ran: BTreeMap::from([("x".into(), "c".repeat(MOST_RAN))]),
            ..Coverage::default()
        };
        assert!(many.kept().ran.is_empty());
    }

    #[test]
    fn merged_reports() {
        let mut a = parse("SF:x\nDA:1,1\nDA:2,0\nend_of_record\n").unwrap();
        a.merge(parse("SF:y\nDA:1,1\nend_of_record\n").unwrap());
        assert_eq!((a.covered, a.lines), (2, 3));
    }
}
