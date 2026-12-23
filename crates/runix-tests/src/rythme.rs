//! The document of `rythme test --format json`, version 1 (`rythme-output.schema.json` in
//! the repository of Rythme): Rythme writes no JUnit report, and says the same there.

use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;

use crate::{Outcome, TestCase};

/// What is read of it; the fields not known are left out, as its schema asks.
#[derive(Deserialize)]
struct Document {
    version: u32,
    command: String,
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

/// Whether `text` is a document of `rythme test`: what tells it from the other JSON files
/// of a folder of reports.
pub fn is(text: &str) -> bool {
    #[derive(Deserialize)]
    struct Head {
        command: String,
        #[serde(rename = "rythme")]
        _rythme: String,
    }
    serde_json::from_str::<Head>(text).is_ok_and(|head| head.command == "test")
}

/// The tests of a document of `rythme test --format json`: the suite of each is its file.
/// A file with errors, whose tests could not run, is a failed test of its name.
pub fn parse(text: &str) -> Result<Vec<TestCase>, String> {
    let wanted = "not a report of `rythme test --format json`";
    let document: Document = serde_json::from_str(text).map_err(|e| format!("{wanted}: {e}"))?;
    if document.command != "test" {
        return Err(format!(
            "{wanted}: the document of `rythme {}`",
            document.command
        ));
    }
    if document.version != 1 {
        return Err(format!(
            "a report of `rythme test` in version {} of its format: this RUNIX reads version 1",
            document.version
        ));
    }
    let mut cases: Vec<TestCase> = Vec::new();
    // The tests of a file run again with each file that uses it: once here, failed if it
    // failed once.
    let mut seen: HashMap<(Option<String>, String, Option<u64>), usize> = HashMap::new();
    for test in document.tests {
        let place = test.range.map(|r| r.start.line);
        let key = (test.file.clone(), test.name.clone(), place);
        let case = TestCase {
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
            suite: String::new(),
            name: file.file.clone(),
            outcome: Outcome::Failed,
            duration: Duration::ZERO,
            message: Some(message),
        });
    }
    Ok(cases)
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
            "not a report of `rythme test --format json`: the document of `rythme check`"
        );
        let e = parse("{\"tests\": 3}").unwrap_err();
        assert!(
            e.starts_with("not a report of `rythme test --format json`: "),
            "{e}"
        );
        assert!(!is("{\"command\": \"test\"}") && !is("[]") && !is(""));
    }
}
