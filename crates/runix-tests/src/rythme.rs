//! The documents of `rythme test --format json` and `rythme verify --format json`,
//! version 1 (`rythme-output.schema.json` in the repository of Rythme): Rythme writes no
//! JUnit report, and says the same there. `rythme verify`, since Rythme 5, says which
//! promises of the functions (`requires`, `ensures`…) are true without running the
//! program.

use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;

use crate::{Outcome, TestCase};

/// The document of `rythme test`: what is read of it; the fields not known are left out,
/// as its schema asks.
#[derive(Deserialize)]
struct Document {
    #[serde(default)]
    files: Vec<File>,
    #[serde(default)]
    tests: Vec<Test>,
    #[serde(default)]
    diagnostics: Vec<Diagnostic>,
}

#[derive(Deserialize)]
struct File {
    file: String,
    broken: bool,
}

#[derive(Deserialize)]
struct Test {
    name: String,
    file: Option<String>,
    range: Option<Range>,
    passed: bool,
    seconds: f64,
    failure: Option<Diagnostic>,
}

#[derive(Deserialize)]
struct Diagnostic {
    code: Option<String>,
    severity: String,
    message: String,
    file: Option<String>,
    range: Option<Range>,
    #[serde(default)]
    notes: Vec<String>,
}

#[derive(Clone, Copy, Deserialize)]
struct Range {
    start: Position,
}

#[derive(Clone, Copy, Deserialize)]
struct Position {
    line: u64,
    column: u64,
}

impl Diagnostic {
    /// One line: the message, the values its first note gives (`got: 2, expected: 3`),
    /// then its code and its place.
    fn line(&self) -> String {
        let mut text = self.message.clone();
        if let Some(note) = self.notes.first() {
            // Its lines are aligned after their colon; one may point at the difference of
            // those above it (`^ …`), which says nothing on a single line.
            let values: Vec<String> = note
                .lines()
                .filter(|line| !line.trim_start().starts_with('^'))
                .map(|line| match line.split_once(": ") {
                    Some((name, value)) => format!("{}: {}", name.trim(), value.trim()),
                    None => line.trim().to_owned(),
                })
                .collect();
            text.push_str(&format!("; {}", values.join(", ")));
        }
        let place = self.file.as_ref().map(|file| match self.range {
            Some(Range { start }) => format!("{file}:{}:{}", start.line, start.column),
            None => file.clone(),
        });
        let about: Vec<String> = self.code.iter().cloned().chain(place).collect();
        if !about.is_empty() {
            text.push_str(&format!(" [{}]", about.join(" ")));
        }
        text
    }
}

/// The document of `rythme verify`: what is read of it.
#[derive(Deserialize)]
struct Verified {
    promises: Vec<Promise>,
}

/// A promise, at a place where it must be true.
#[derive(Deserialize)]
struct Promise {
    /// `requires`, `ensures`, `invariant` or `where`, that someone wrote; `division` or
    /// `index`, that the code asks for.
    kind: String,
    text: String,
    at: At,
    status: String,
    /// Checked: why it is not proved, and how many cases were tried, all of them true.
    why: Option<String>,
    cases: Option<u64>,
    /// Broken: a call for which it is false; empty when it always is.
    values: Option<String>,
}

#[derive(Deserialize)]
struct At {
    path: String,
    line: u64,
    column: u64,
}

/// What tells the document of a command from another.
#[derive(Deserialize)]
struct Head {
    command: String,
    version: u32,
    #[serde(rename = "rythme")]
    _rythme: String,
}

/// Whether `text` is a document of `rythme test` or of `rythme verify`: what tells it from
/// the other JSON files of a folder of reports.
pub fn is(text: &str) -> bool {
    serde_json::from_str::<Head>(text)
        .is_ok_and(|head| matches!(head.command.as_str(), "test" | "verify"))
}

/// The tests of a document of `rythme test` or `rythme verify`, with `--format json`.
pub fn parse(text: &str) -> Result<Vec<TestCase>, String> {
    let wanted = "not a report of `rythme test` or `rythme verify` (`--format json`)";
    let not = |e: serde_json::Error| format!("{wanted}: {e}");
    let Head {
        command, version, ..
    } = serde_json::from_str(text).map_err(not)?;
    if !matches!(command.as_str(), "test" | "verify") {
        return Err(format!("{wanted}: the document of `rythme {command}`"));
    }
    if version != 1 {
        return Err(format!(
            "a report of `rythme {command}` in version {version} of its format: this RUNIX reads version 1"
        ));
    }
    if command == "verify" {
        serde_json::from_str(text).map(promises).map_err(not)
    } else {
        serde_json::from_str(text).map(tests).map_err(not)
    }
}

/// The promises of a program, as tests: the suite of each is its file, its name what was
/// written. Proved, or true for every case tried, it passed; broken, it failed. Neither
/// proved nor tried, it is skipped, and says why: it is only looked at while the program
/// runs. The divisions and the indexes, that nobody wrote as promises, are there only
/// when one is broken.
fn promises(document: Verified) -> Vec<TestCase> {
    let mut times: HashMap<(String, String), usize> = HashMap::new();
    let mut cases = Vec::new();
    for promise in document.promises {
        let written = !matches!(promise.kind.as_str(), "division" | "index");
        let place = &promise.at;
        let place = format!("[{}:{}:{}]", place.path, place.line, place.column);
        let (outcome, message) = match (promise.status.as_str(), promise.cases) {
            ("BROKEN", _) => {
                let when = match promise.values.as_deref() {
                    None | Some("") => "false each time".to_owned(),
                    Some(values) => format!("false with {values}"),
                };
                (Outcome::Failed, Some(format!("{when} {place}")))
            }
            _ if !written => continue,
            ("PROVED", _) | (_, Some(1..)) => (Outcome::Passed, None),
            _ => {
                let why = promise.why.as_deref().unwrap_or("not proved");
                let said = format!("checked while the program runs: {why} {place}");
                (Outcome::Skipped, Some(said))
            }
        };
        // The same one, at several places of a file: told apart by their order, which
        // lines added above do not change.
        let mut name = format!("{} {}", promise.kind, promise.text);
        let nth = times
            .entry((promise.at.path.clone(), name.clone()))
            .or_default();
        *nth += 1;
        if *nth > 1 {
            name.push_str(&format!(" ({nth})"));
        }
        cases.push(TestCase {
            flaky: None,
            tried_again: false,
            file: None,
            suite: promise.at.path,
            name,
            outcome,
            duration: Duration::ZERO,
            message,
        });
    }
    cases
}

/// The tests of a program: the suite of each is its file. A file with errors, whose tests
/// could not run, is a failed test of its name.
fn tests(document: Document) -> Vec<TestCase> {
    let mut cases: Vec<TestCase> = Vec::new();
    // The tests of a file run again with each file that uses it: once here, failed if it
    // failed once.
    let mut seen: HashMap<(Option<String>, String, Option<u64>), usize> = HashMap::new();
    for test in document.tests {
        let place = test.range.map(|r| r.start.line);
        let key = (test.file.clone(), test.name.clone(), place);
        let case = TestCase {
            flaky: None,
            tried_again: false,
            file: None,
            suite: test.file.unwrap_or_default(),
            name: test.name,
            outcome: if test.passed {
                Outcome::Passed
            } else {
                Outcome::Failed
            },
            duration: Duration::try_from_secs_f64(test.seconds).unwrap_or_default(),
            message: test.failure.map(|failure| failure.line()),
        };
        match seen.get(&key) {
            Some(&at) => {
                if cases[at].outcome == Outcome::Passed && case.outcome == Outcome::Failed {
                    cases[at] = case;
                }
            }
            None => {
                seen.insert(key, cases.len());
                cases.push(case);
            }
        }
    }
    let errors = || {
        document
            .diagnostics
            .iter()
            .filter(|d| d.severity == "error")
    };
    let tested = |d: &&Diagnostic| {
        document
            .files
            .iter()
            .any(|f| d.file.as_ref() == Some(&f.file))
    };
    // Those of the files used, which are not said to be of one file or of another.
    let elsewhere: Vec<&Diagnostic> = errors().filter(|d| !tested(d)).collect();
    for file in document.files.iter().filter(|f| f.broken) {
        let own = errors().find(|d| d.file.as_ref() == Some(&file.file));
        let message = match (own, &elsewhere[..]) {
            (Some(error), _) => error.line(),
            (None, [error]) => error.line(),
            _ => "it has errors, or a file it uses has: its tests could not run".to_owned(),
        };
        cases.push(TestCase {
            flaky: None,
            tried_again: false,
            file: None,
            suite: String::new(),
            name: file.file.clone(),
            outcome: Outcome::Failed,
            duration: Duration::ZERO,
            message: Some(message),
        });
    }
    cases
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Rythme 4.0.0 says of a project with a test in `src/numbers.ry`, which
    /// `tests/numbers_test.ry` uses, and a file it cannot read.
    const REPORT: &str = include_str!("../tests/rythme-4.0.0.json");

    #[test]
    fn a_report_of_rythme_test_is_read() {
        assert!(is(REPORT));
        let cases = parse(REPORT).unwrap();
        let read: Vec<(String, Outcome, &str)> = cases
            .iter()
            .map(|c| (c.key(), c.outcome, c.message.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            read,
            [
                // Run twice, in its file and in the one that uses it: one test.
                ("src/numbers.ry::double".into(), Outcome::Passed, ""),
                (
                    "tests/numbers_test.ry::six".into(),
                    Outcome::Failed,
                    "assertion failed: the values are different; got: 6, expected: 7 [E015 tests/numbers_test.ry:3:14]"
                ),
                (
                    "tests/numbers_test.ry::even".into(),
                    Outcome::Failed,
                    "the property is false for 5; found on try 2 of 100, then simplified from 10 in 1 step(s) [E015 tests/numbers_test.ry:4:15]"
                ),
                (
                    "tests/numbers_test.ry::stops".into(),
                    Outcome::Failed,
                    "index 7 is out of range: the list has 2 element(s) [E007 tests/numbers_test.ry:5:22]"
                ),
                (
                    "tests/broken_test.ry".into(),
                    Outcome::Failed,
                    "expected an expression, found the end of the code [E001 tests/broken_test.ry:2:1]"
                ),
            ]
        );
    }

    /// What Rythme 5.2.0 says of the promises of a project of three files.
    const VERIFIED: &str = include_str!("../tests/rythme-5.2.0-verify.json");

    #[test]
    fn a_report_of_rythme_verify_is_read() {
        assert!(is(VERIFIED));
        let cases = parse(VERIFIED).unwrap();
        let read: Vec<(String, Outcome, &str)> = cases
            .iter()
            .map(|c| (c.key(), c.outcome, c.message.as_deref().unwrap_or("")))
            .collect();
        let passed = |key: &str| (key.to_owned(), Outcome::Passed, "");
        let other = |key: &str, outcome, why| (key.to_owned(), outcome, why);
        use Outcome::{Failed, Skipped};
        assert_eq!(
            read,
            [
                passed("src/main.ry::requires n >= 0"),
                other(
                    "src/numbers.ry::requires n >= 0",
                    Skipped,
                    "checked while the program runs: nothing uses it in this file [src/numbers.ry:2:12]"
                ),
                passed("src/numbers.ry::ensures result * 2 <= n"),
                other(
                    "src/numbers.ry::ensures result > 0",
                    Failed,
                    "false with less(0) [src/numbers.ry:8:11]"
                ),
                // The same one, of another function.
                other(
                    "src/numbers.ry::requires n >= 0 (2)",
                    Skipped,
                    "checked while the program runs: nothing uses it in this file [src/numbers.ry:15:12]"
                ),
                passed("src/numbers.ry::invariant total <= n"),
                other(
                    "src/numbers.ry::where value >= 0",
                    Skipped,
                    "checked while the program runs: nothing uses it in this file [src/numbers.ry:24:34]"
                ),
                other(
                    "src/numbers.ry::ensures result == (len(x) > 3)",
                    Skipped,
                    "checked while the program runs: the type of `x` is not written: `x: Int`? [src/numbers.ry:26:11]"
                ),
                passed("src/numbers.ry::ensures result > 0 (2)"),
                // Not proved: true for the 16 cases tried.
                passed("src/numbers.ry::ensures result >= 1"),
                // Of the divisions and the indexes, those that are false.
                other(
                    "src/numbers.ry::index the index or the key exists",
                    Failed,
                    "false each time [src/numbers.ry:46:3]"
                ),
                other(
                    "src/numbers.ry::division the divisor is not 0",
                    Failed,
                    "false each time [src/numbers.ry:46:11]"
                ),
                passed("tests/n_test.ry::requires n >= 0"),
                passed("tests/n_test.ry::requires n > 0"),
            ]
        );
        assert_eq!(
            parse(&VERIFIED.replacen("\"version\":1", "\"version\":2", 1)).unwrap_err(),
            "a report of `rythme verify` in version 2 of its format: this RUNIX reads version 1"
        );
    }

    #[test]
    fn the_values_of_a_failure_are_on_one_line() {
        let error = Diagnostic {
            code: None,
            severity: "error".into(),
            message: "the values are different".into(),
            file: Some("a.ry".into()),
            range: None,
            notes: vec![
                "got:      \"Hello\"\nexpected: \"Good\"\n           ^ first difference: character 1"
                    .into(),
                "another".into(),
            ],
        };
        assert_eq!(
            error.line(),
            "the values are different; got: \"Hello\", expected: \"Good\" [a.ry]"
        );
    }

    #[test]
    fn what_is_not_such_a_report_is_said() {
        let other = |from: &str, to: &str| parse(&REPORT.replacen(from, to, 1)).unwrap_err();
        assert_eq!(
            other("\"version\":1", "\"version\":2"),
            "a report of `rythme test` in version 2 of its format: this RUNIX reads version 1"
        );
        assert_eq!(
            other("\"command\":\"test\"", "\"command\":\"check\""),
            "not a report of `rythme test` or `rythme verify` (`--format json`): the document of `rythme check`"
        );
        let e = parse("{\"tests\": 3}").unwrap_err();
        assert!(
            e.starts_with("not a report of `rythme test` or `rythme verify` (`--format json`): "),
            "{e}"
        );
        assert!(!is("{\"command\": \"test\"}") && !is("[]") && !is(""));
    }
}
