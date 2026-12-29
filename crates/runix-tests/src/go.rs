//! What `go test -json` writes: an event a line, of a test (`TestTotal`, `TestTable/one`),
//! of a package or of its build.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::Deserialize;

use crate::{Outcome, TestCase};

/// The longest message kept.
const MESSAGE: usize = 500;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Event {
    action: String,
    #[serde(default)]
    package: String,
    #[serde(default)]
    test: String,
    #[serde(default)]
    elapsed: f64,
    #[serde(default)]
    output: String,
    /// The package that is built, `example.org/shop [example.org/shop.test]`.
    #[serde(default)]
    import_path: String,
    #[serde(default)]
    failed_build: String,
}

/// Whether it is that: its first line is one of its events.
pub fn is(text: &str) -> bool {
    let first = text.trim_start().lines().next().unwrap_or_default();
    serde_json::from_str::<Event>(first)
        .is_ok_and(|e| !e.package.is_empty() || !e.import_path.is_empty())
}

/// What a line says of a failure; nothing for those that say where the tests are.
fn told(line: &str) -> Option<String> {
    let line = line.trim();
    let of_go = [
        "=== ",
        "--- ",
        "# ",
        "FAIL",
        "PASS",
        "ok  \t",
        "exit status",
    ];
    let kept = !line.is_empty() && !of_go.iter().any(|start| line.starts_with(start));
    kept.then(|| line.chars().take(MESSAGE).collect())
}

/// The tests. One that has parts (`t.Run`) is told by them, unless it failed by itself; one
/// that did not end failed, and so did a package that failed without a test that did (it
/// does not compile, `TestMain`…).
pub fn parse(text: &str) -> Result<Vec<TestCase>, String> {
    let mut cases: Vec<TestCase> = Vec::new();
    // By package and test: what it said first. Those of no test are of their package.
    let mut said: HashMap<(String, String), String> = HashMap::new();
    // Those that started, in their order, and did not end yet.
    let mut open: Vec<(String, String)> = Vec::new();
    let mut failed: HashSet<String> = HashSet::new();
    let mut events = 0;
    let mut add = |suite: String, name: String, outcome, elapsed: f64, message| {
        cases.push(TestCase {
            flaky: None,
            tried_again: false,
            suite,
            name,
            outcome,
            duration: Duration::try_from_secs_f64(elapsed).unwrap_or_default(),
            message,
            file: None,
        });
    };
    // What a test writes itself may be between the events.
    for event in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Event>(l).ok())
    {
        events += 1;
        let key = (event.package, event.test);
        match event.action.as_str() {
            "run" => {
                said.remove(&key);
                open.push(key);
            }
            "output" => {
                if let Some(line) = told(&event.output) {
                    said.entry(key).or_insert(line);
                }
            }
            "build-output" => {
                if let Some(line) = told(&event.output) {
                    said.entry((event.import_path, String::new()))
                        .or_insert(line);
                }
            }
            "pass" | "fail" | "skip" if !key.1.is_empty() => {
                open.retain(|k| *k != key);
                let outcome = match event.action.as_str() {
                    "pass" => Outcome::Passed,
                    "skip" => Outcome::Skipped,
                    _ => {
                        failed.insert(key.0.clone());
                        Outcome::Failed
                    }
                };
                let message = said.remove(&key).filter(|_| outcome != Outcome::Passed);
                add(key.0, key.1, outcome, event.elapsed, message);
            }
            "fail" => {
                let of_package = said.remove(&key);
                let (ended, running) = open.drain(..).partition(|k| k.0 != key.0);
                open = ended;
                let running: Vec<(String, String)> = running;
                let none = running.is_empty() && !failed.contains(&key.0);
                for (package, test) in running {
                    let why = said.remove(&(package.clone(), test.clone()));
                    let why = why.or_else(|| of_package.clone());
                    let why = why.unwrap_or_else(|| "it did not end".to_owned());
                    add(package, test, Outcome::Failed, 0.0, Some(why));
                }
                if none {
                    let built = said.remove(&(event.failed_build.clone(), String::new()));
                    let name = match event.failed_build.is_empty() {
                        true => "the package",
                        false => "the build",
                    };
                    let why = built.or(of_package);
                    add(key.0, name.to_owned(), Outcome::Failed, event.elapsed, why);
                }
            }
            _ => {}
        }
    }
    // Cut short: the job was, or `go test` itself.
    for key in open {
        let why = said.remove(&key);
        let why = why.unwrap_or_else(|| "it did not end".to_owned());
        add(key.0, key.1, Outcome::Failed, 0.0, Some(why));
    }
    if events == 0 {
        return Err("not a report of `go test -json`".into());
    }
    let mut tries = crate::Tries::default();
    for index in 0..cases.len() {
        tries.told(0, &mut cases[..=index]);
    }
    // Those above a part, and above one that failed.
    let mut above: HashMap<(String, String), bool> = HashMap::new();
    for case in &cases {
        let mut name = case.name.as_str();
        while let Some((parent, _)) = name.rsplit_once('/') {
            let key = (case.suite.clone(), parent.to_owned());
            *above.entry(key).or_default() |= case.outcome == Outcome::Failed;
            name = parent;
        }
    }
    cases.retain(
        |case| match above.get(&(case.suite.clone(), case.name.clone())) {
            None => true,
            Some(a_part_failed) => case.outcome == Outcome::Failed && !a_part_failed,
        },
    );
    Ok(cases)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told_of(text: &str) -> Vec<(String, Outcome, Option<String>)> {
        let cases = parse(text).unwrap().into_iter();
        cases.map(|c| (c.key(), c.outcome, c.message)).collect()
    }

    /// As Go 1.24 wrote it: a table, a skipped test, a panic, a package that does not compile.
    #[test]
    fn what_go_test_writes_is_read() {
        let report = include_str!("../tests/go-test.json");
        assert!(is(report));
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(
            told_of(report),
            [
                (
                    "example.org/shop/broken::the build".to_owned(),
                    Outcome::Failed,
                    some(
                        "broken/b.go:3:23: cannot use \"a\" (untyped string constant) as int value in return statement"
                    )
                ),
                (
                    "example.org/shop/panics::TestBoom".to_owned(),
                    Outcome::Failed,
                    some("panic: assignment to entry in nil map [recovered]")
                ),
                (
                    "example.org/shop::TestTable/one".to_owned(),
                    Outcome::Passed,
                    None
                ),
                (
                    "example.org/shop::TestTable/two".to_owned(),
                    Outcome::Failed,
                    some("more_test.go:13: got 1, want 2")
                ),
                (
                    "example.org/shop::TestLater".to_owned(),
                    Outcome::Skipped,
                    some("more_test.go:19: not today")
                ),
                (
                    "example.org/shop::TestTotal".to_owned(),
                    Outcome::Passed,
                    None
                ),
            ]
        );
        let cases = parse(report).unwrap();
        assert_eq!(cases[2].duration, Duration::from_millis(20));
    }

    #[test]
    fn a_test_that_did_not_end_failed_and_so_did_what_is_above_it_alone() {
        let line = |action: &str, test: &str| {
            format!("{{\"Action\":\"{action}\",\"Package\":\"a\",\"Test\":\"{test}\"}}\n")
        };
        // The parent failed by itself; the last one was cut short.
        let text = line("run", "A")
            + &line("run", "A/x")
            + "said by a test\n"
            + &line("pass", "A/x")
            + &line("fail", "A")
            + &line("run", "B");
        let names: Vec<_> = told_of(&text).into_iter().map(|t| (t.0, t.1)).collect();
        assert_eq!(
            names,
            [
                ("a::A/x".to_owned(), Outcome::Passed),
                ("a::A".to_owned(), Outcome::Failed),
                ("a::B".to_owned(), Outcome::Failed),
            ]
        );
        let ended = line("run", "B") + "{\"Action\":\"fail\",\"Package\":\"a\",\"Elapsed\":1}\n";
        assert_eq!(told_of(&ended)[0].2.as_deref(), Some("it did not end"));
        assert_eq!(told_of(&ended).len(), 1);
        assert!(parse("{}").is_err() && !is("{}") && !is(""));
    }
}
