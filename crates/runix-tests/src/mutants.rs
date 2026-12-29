//! What the tests of a job let through: the mutants of its code (`>` made `>=`, a function
//! made to answer 0) that no test noticed. Read from the reports of the tools that make
//! them: cargo-mutants (`mutants.out/outcomes.json`), Stryker and those that write its
//! format (JavaScript, .NET, Scala), and PIT (`mutations.xml`).
//!
//! A mutant that makes the tests time out was noticed. One no test runs was not. One that
//! does not compile, or that the code says to ignore, is not a question put to the tests: it
//! is counted apart.

use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A mutant no test noticed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Survivor {
    /// The file, from the root of the project as its tool sees it.
    pub path: String,
    pub line: u64,
    /// What was changed: `replace > with >= in free`.
    pub change: String,
    /// No test even runs this code.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unseen: bool,
}

impl Survivor {
    pub fn place(&self) -> String {
        format!("{}:{}", self.path, self.line)
    }
}

/// The most survivors a job keeps: the others are counted.
pub const KEPT: usize = 500;
/// The longest change kept.
const TEXT: usize = 200;

/// The mutants of a job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mutants {
    /// The tools that made them.
    pub tools: BTreeSet<String>,
    /// Those a test noticed.
    pub killed: u64,
    /// Those none did.
    pub survived: u64,
    /// Of these, how many in code no test runs.
    #[serde(default)]
    pub unseen: u64,
    /// Those that say nothing of the tests: they do not compile, or are ignored.
    #[serde(default)]
    pub apart: u64,
    /// The survivors, by file and line, [`KEPT`] at most.
    #[serde(default)]
    pub list: Vec<Survivor>,
}

impl Mutants {
    /// The share of the mutants a test noticed, in percent; none when there was no mutant.
    pub fn percent(&self) -> Option<f64> {
        let all = self.killed + self.survived;
        (all > 0).then_some(self.killed as f64 * 100.0 / all as f64)
    }

    /// Whether fewer than `percent` of them were noticed. Never when there was none.
    pub fn below(&self, percent: u8) -> bool {
        let all = u128::from(self.killed) + u128::from(self.survived);
        u128::from(self.killed) * 100 < all * u128::from(percent)
    }

    /// `8 of 14 mutants noticed by the tests (57.1 %), 6 not`.
    pub fn summary(&self) -> String {
        let apart = match self.apart {
            0 => String::new(),
            n => format!(" ({n} not tried)"),
        };
        let Some(percent) = self.percent() else {
            return format!("no mutant{apart}");
        };
        // Never 100 % while one is left.
        let percent = if self.survived > 0 {
            (percent * 10.0).floor() / 10.0
        } else {
            100.0
        };
        let all = self.killed + self.survived;
        let s = if all == 1 { "" } else { "s" };
        let unseen = match self.unseen {
            0 => String::new(),
            n if n == self.survived => ", in code no test runs".into(),
            n => format!(", {n} of them in code no test runs"),
        };
        let left = match self.survived {
            0 => String::new(),
            n => format!(", {n} not{unseen}"),
        };
        format!(
            "{} of {all} mutant{s} noticed by the tests ({percent:.1} %){left}{apart}",
            self.killed
        )
    }

    /// Adds another report: of another part of the code.
    pub fn merge(&mut self, other: Mutants) {
        self.tools.extend(other.tools);
        self.killed += other.killed;
        self.survived += other.survived;
        self.unseen += other.unseen;
        self.apart += other.apart;
        self.list.extend(other.list);
        self.settle();
    }

    fn settle(&mut self) {
        self.list.sort();
        self.list.truncate(KEPT);
    }

    /// The survivors `before` did not have, whatever the lines they are at now; none when
    /// not all of those before are known.
    pub fn new_since<'a>(&'a self, before: &Mutants) -> Option<Vec<&'a Survivor>> {
        if before.survived > before.list.len() as u64 {
            return None;
        }
        let mut known: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for s in &before.list {
            *known.entry((&s.path, &s.change)).or_default() += 1;
        }
        let new = self.list.iter().filter(|s| {
            match known.get_mut(&(s.path.as_str(), s.change.as_str())) {
                Some(left) if *left > 0 => {
                    *left -= 1;
                    false
                }
                _ => true,
            }
        });
        Some(new.collect())
    }

    fn noticed(&mut self) {
        self.killed += 1;
    }

    fn missed(&mut self, survivor: Survivor) {
        self.survived += 1;
        self.unseen += u64::from(survivor.unseen);
        self.list.push(survivor);
    }
}

/// One line, not too long.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(TEXT) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// A report of one of the tools, told by what it holds. `roots`: where the project was, for
/// a tool that writes its paths whole.
pub fn parse(text: &str, roots: &[&str]) -> Result<Mutants, String> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let mut all = if text.starts_with('<') {
        pit(text)?
    } else {
        let report: Value = serde_json::from_str(text)
            .map_err(|e| format!("neither the JSON nor the XML of a mutation tool: {e}"))?;
        if report["outcomes"].is_array() {
            cargo(&report)?
        } else if report["files"].is_object() && report["schemaVersion"].is_string() {
            stryker(&report)?
        } else {
            return Err("not a report of cargo-mutants, of Stryker or of PIT".into());
        }
    };
    for survivor in &mut all.list {
        let path = survivor.path.replace('\\', "/");
        let inside = roots.iter().find_map(|root| {
            let root = root.replace('\\', "/");
            let rest = path.strip_prefix(root.trim_end_matches('/'))?;
            rest.strip_prefix('/').map(str::to_owned)
        });
        survivor.path = short(&inside.unwrap_or(path));
    }
    all.settle();
    Ok(all)
}

/// `outcomes.json` of cargo-mutants.
fn cargo(report: &Value) -> Result<Mutants, String> {
    let mut all = Mutants::default();
    all.tools.insert("cargo-mutants".into());
    for outcome in report["outcomes"].as_array().into_iter().flatten() {
        let said = outcome["summary"].as_str().unwrap_or_default();
        let mutant = &outcome["scenario"]["Mutant"];
        if !mutant.is_object() {
            if said != "Success" {
                return Err(
                    "cargo-mutants: the tests failed before any mutant: nothing was tried".into(),
                );
            }
            continue;
        }
        match said {
            "CaughtMutant" | "Timeout" => all.noticed(),
            "MissedMutant" => {
                let path = mutant["file"].as_str().ok_or("a mutant without its file")?;
                let line = mutant["span"]["start"]["line"].as_u64().unwrap_or(0);
                // `src/lib.rs:6:11: replace > with >= in free`: its place is told apart.
                let name = mutant["name"].as_str().unwrap_or_default();
                let change = (name.strip_prefix(path))
                    .and_then(|rest| rest.split_once(": "))
                    .map_or(name, |(_, change)| change);
                all.missed(Survivor {
                    path: path.to_owned(),
                    line,
                    change: short(change),
                    unseen: false,
                });
            }
            _ => all.apart += 1,
        }
    }
    Ok(all)
}

/// The text of a source between two places, both counted from 1, the end left out; when it
/// is on one line.
fn piece(source: &str, location: &Value) -> Option<String> {
    let at = |end: &str, what: &str| location[end][what].as_u64();
    let (line, end) = (at("start", "line")?, at("end", "line")?);
    let (from, to) = (at("start", "column")?, at("end", "column")?);
    if line != end || from == 0 || to <= from {
        return None;
    }
    let text = source
        .lines()
        .nth(usize::try_from(line).ok()?.checked_sub(1)?)?;
    // Columns are those of JavaScript: units of UTF-16.
    let units: Vec<u16> = text.encode_utf16().collect();
    let (from, to) = (usize::try_from(from).ok()?, usize::try_from(to).ok()?);
    String::from_utf16(units.get(from - 1..to - 1)?).ok()
}

/// The format of Stryker (mutation-testing-report-schema).
fn stryker(report: &Value) -> Result<Mutants, String> {
    let mut all = Mutants::default();
    let tool = report["framework"]["name"].as_str().unwrap_or("Stryker");
    all.tools.insert(short(tool));
    for (path, file) in report["files"].as_object().into_iter().flatten() {
        let source = file["source"].as_str().unwrap_or_default();
        for mutant in file["mutants"].as_array().into_iter().flatten() {
            let status = mutant["status"].as_str().unwrap_or_default();
            match status {
                "Killed" | "Timeout" => all.noticed(),
                "Survived" | "NoCoverage" => {
                    let name = mutant["mutatorName"].as_str().unwrap_or("a change");
                    let said = mutant["replacement"].as_str();
                    let change = match (said, piece(source, &mutant["location"])) {
                        (Some(new), Some(old)) => format!("{name}: {old} → {new}"),
                        (Some(new), None) => format!("{name}: {new}"),
                        (None, _) => match mutant["description"].as_str() {
                            Some(description) => format!("{name}: {description}"),
                            None => name.to_owned(),
                        },
                    };
                    all.missed(Survivor {
                        path: path.clone(),
                        line: mutant["location"]["start"]["line"].as_u64().unwrap_or(0),
                        change: short(&change),
                        unseen: status == "NoCoverage",
                    });
                }
                "CompileError" | "RuntimeError" | "Ignored" => all.apart += 1,
                "Pending" => return Err("a report of mutants still being tried".into()),
                other => return Err(format!("a mutant whose status is `{other}`")),
            }
        }
    }
    Ok(all)
}

/// `mutations.xml` of PIT.
fn pit(text: &str) -> Result<Mutants, String> {
    let mut reader = Reader::from_str(text);
    let wrong = |e: &dyn std::fmt::Display| format!("PIT: {e}");
    let mut all = Mutants::default();
    all.tools.insert("PIT".into());
    let (mut known, mut inside) = (false, String::new());
    // Its status, whether it was detected, and the texts of its elements.
    let mut mutant: Option<(String, bool, BTreeMap<String, String>)> = None;
    loop {
        match reader.read_event().map_err(|e| wrong(&e))? {
            Event::Start(e) => {
                let name = e.local_name().as_ref().to_owned();
                known |= name == "mutations";
                if name == "mutation" {
                    let mut attributes = BTreeMap::new();
                    for a in e.attributes() {
                        let a = a.map_err(|e| wrong(&e))?;
                        attributes.insert(a.key.as_ref().to_owned(), a.value.to_string());
                    }
                    let status = attributes.remove("status").unwrap_or_default();
                    let detected = attributes.get("detected").is_some_and(|d| d == "true");
                    mutant = Some((status, detected, BTreeMap::new()));
                }
                inside = name;
            }
            Event::Text(t) => {
                if let Some((_, _, texts)) = &mut mutant {
                    texts.entry(inside.clone()).or_default().push_str(&t);
                }
            }
            Event::GeneralRef(r) => {
                if let Some((_, _, texts)) = &mut mutant {
                    let c = match r.resolve_char_ref().map_err(|e| wrong(&e))? {
                        Some(c) => c.to_string(),
                        None => match &*r {
                            "lt" => "<".into(),
                            "gt" => ">".into(),
                            "amp" => "&".into(),
                            "quot" => "\"".into(),
                            "apos" => "'".into(),
                            _ => String::new(),
                        },
                    };
                    texts.entry(inside.clone()).or_default().push_str(&c);
                }
            }
            Event::End(e) => {
                inside.clear();
                if e.local_name().as_ref() != "mutation" {
                    continue;
                }
                let Some((status, detected, mut texts)) = mutant.take() else {
                    continue;
                };
                if status == "NOT_STARTED" || status == "STARTED" {
                    all.apart += 1;
                } else if detected {
                    all.noticed();
                } else {
                    let mut take = |name: &str| texts.remove(name).unwrap_or_default();
                    let (class, file) = (take("mutatedClass"), take("sourceFile"));
                    let path = match class.rsplit_once('.') {
                        Some((package, _)) => format!("{}/{file}", package.replace('.', "/")),
                        None => file,
                    };
                    let (method, said) = (take("mutatedMethod"), take("description"));
                    all.missed(Survivor {
                        path,
                        line: take("lineNumber").trim().parse().unwrap_or(0),
                        change: short(&format!("{said} in {method}")),
                        unseen: status == "NO_COVERAGE",
                    });
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !known {
        return Err("not a report of cargo-mutants, of Stryker or of PIT".into());
    }
    if mutant.is_some() {
        return Err("PIT: the report is cut".into());
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn survivor(line: u64, change: &str) -> Survivor {
        Survivor {
            path: "src/lib.rs".into(),
            line,
            change: change.into(),
            unseen: false,
        }
    }

    #[test]
    fn the_share_is_never_rounded_up_to_all() {
        let mut m = Mutants {
            killed: 9999,
            survived: 1,
            ..Mutants::default()
        };
        assert_eq!(
            m.summary(),
            "9999 of 10000 mutants noticed by the tests (99.9 %), 1 not"
        );
        assert!(m.below(100) && !m.below(99));
        (m.survived, m.apart) = (0, 2);
        assert_eq!(
            m.summary(),
            "9999 of 9999 mutants noticed by the tests (100.0 %) (2 not tried)"
        );
        assert!(!m.below(100));
        // Nothing to notice is not a failure: a change of the documentation has no mutant.
        let none = Mutants::default();
        assert_eq!(
            (none.summary().as_str(), none.below(100)),
            ("no mutant", false)
        );
    }

    #[test]
    fn a_new_survivor_is_told_from_one_whose_line_moved() {
        let of = |list: Vec<Survivor>| Mutants {
            survived: list.len() as u64,
            list,
            ..Mutants::default()
        };
        let before = of(vec![survivor(6, "replace > with >=")]);
        let now = of(vec![
            survivor(9, "replace > with >="),
            survivor(20, "replace > with >="),
        ]);
        let new = now.new_since(&before).unwrap();
        assert_eq!(new, [&now.list[1]]);
        let unknown = Mutants {
            survived: 2,
            ..before
        };
        assert_eq!(now.new_since(&unknown), None);
    }

    #[test]
    fn what_is_no_report_is_refused() {
        for (text, why) in [
            ("{}", "not a report"),
            ("<html></html>", "not a report"),
            ("score: 80", "neither the JSON"),
            (
                r#"{"outcomes":[{"scenario":"Baseline","summary":"Failure"}]}"#,
                "failed before any mutant",
            ),
            (
                r#"{"schemaVersion":"1","files":{"a":{"mutants":[{"status":"Pending"}]}}}"#,
                "still being tried",
            ),
            ("<mutations><mutation status='KILLED'>", "cut"),
        ] {
            let said = parse(text, &[]).unwrap_err();
            assert!(said.contains(why), "{text}: {said}");
        }
    }

    #[test]
    fn a_path_is_told_from_the_root_and_a_change_on_one_line() {
        let report = serde_json::json!({
            "schemaVersion": "2.0", "thresholds": {"high": 80, "low": 60},
            "files": {"/work/app/src/é.js": {"language": "javascript",
                "source": "let é = 'é' + a;\n", "mutants": [
                {"id": "1", "mutatorName": "Arithmetic", "replacement": "'é' -\n  a", "status": "NoCoverage",
                 "location": {"start": {"line": 1, "column": 9}, "end": {"line": 1, "column": 16}}},
                {"id": "2", "mutatorName": "Block", "status": "Ignored",
                 "location": {"start": {"line": 1, "column": 1}, "end": {"line": 1, "column": 2}}}
            ]}}
        });
        let m = parse(&report.to_string(), &["/work/app/"]).unwrap();
        assert_eq!((m.unseen, m.apart), (1, 1));
        assert_eq!(m.list[0].place(), "src/é.js:1");
        assert_eq!(m.list[0].change, "Arithmetic: 'é' + a → 'é' - a");
        assert_eq!(
            m.summary(),
            "0 of 1 mutant noticed by the tests (0.0 %), 1 not, in code no test runs (1 not tried)"
        );
    }
}
