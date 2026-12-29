//! What an analysis of the code found, from the report nearly every tool of static analysis
//! can write: SARIF 2.1.0 (Semgrep, CodeQL, gosec, Bandit, ESLint, Clippy through
//! `clippy-sarif`, Trivy, Gitleaks…).
//!
//! A tool says how serious a result is by its level (`error`, `warning`, `note`), and for a
//! flaw of security by a score (`security-severity`, 0 to 10, as GitHub reads it): the
//! score goes first. What the tool says was accepted (`suppressions`) is counted apart.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How serious a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

impl Severity {
    /// The most serious first.
    pub const ALL: [Severity; 4] = [
        Severity::Critical,
        Severity::High,
        Severity::Medium,
        Severity::Low,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::High => "high",
            Severity::Medium => "medium",
            Severity::Low => "low",
        }
    }

    pub fn parse(text: &str) -> Option<Severity> {
        (Severity::ALL.into_iter()).find(|s| s.name().eq_ignore_ascii_case(text.trim()))
    }
}

/// A place of the code a tool warns about.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    pub tool: String,
    /// Its rule: `python.lang.security.audit.exec`, `G204`, `clippy::unwrap_used`.
    pub rule: String,
    pub message: String,
    /// The file, from the root of the project; none when the tool names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

impl Finding {
    /// `src/run.py:12`, or nothing.
    pub fn place(&self) -> Option<String> {
        let path = self.path.as_deref()?;
        Some(match self.line {
            Some(line) => format!("{path}:{line}"),
            None => path.to_owned(),
        })
    }

    /// What makes it the same finding in another version of the code, whose lines moved.
    fn same(&self) -> (&str, &str, &str, &str) {
        (
            &self.tool,
            &self.rule,
            self.path.as_deref().unwrap_or_default(),
            &self.message,
        )
    }
}

/// The most findings a job keeps, the most serious: the others are counted.
pub const KEPT: usize = 500;
/// The longest text kept of a report.
const TEXT: usize = 500;

/// What the reports of a job found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Findings {
    /// The tools that looked.
    pub tools: BTreeSet<String>,
    /// How many of each severity.
    #[serde(default)]
    pub counts: BTreeMap<Severity, u64>,
    /// How many the code or the tool says are accepted; not among the others.
    #[serde(default, skip_serializing_if = "none")]
    pub accepted: u64,
    /// The most serious first, [`KEPT`] at most.
    #[serde(default)]
    pub list: Vec<Finding>,
}

fn none(count: &u64) -> bool {
    *count == 0
}

impl Findings {
    pub fn total(&self) -> u64 {
        self.counts.values().sum()
    }

    /// How many are this serious or more.
    pub fn at_least(&self, severity: Severity) -> u64 {
        self.counts.range(severity..).map(|(_, n)| n).sum()
    }

    /// `3 findings: 1 high, 2 medium`; `no finding`.
    pub fn summary(&self) -> String {
        let accepted = match self.accepted {
            0 => String::new(),
            n => format!(" ({n} accepted)"),
        };
        let total = self.total();
        if total == 0 {
            return format!("no finding{accepted}");
        }
        let counts: Vec<String> = (self.counts.iter().rev())
            .filter(|(_, n)| **n > 0)
            .map(|(severity, n)| format!("{n} {}", severity.name()))
            .collect();
        let s = if total == 1 { "" } else { "s" };
        format!("{total} finding{s}: {}{accepted}", counts.join(", "))
    }

    /// Adds another report. A finding both have (one tool run twice) counts once.
    pub fn merge(&mut self, other: Findings) {
        let mut both: BTreeMap<Severity, u64> = BTreeMap::new();
        let mine: BTreeSet<Finding> = self.list.drain(..).collect();
        for finding in &other.list {
            if mine.contains(finding) {
                *both.entry(finding.severity).or_default() += 1;
            }
        }
        for (severity, n) in other.counts {
            let twice = both.get(&severity).copied().unwrap_or(0);
            *self.counts.entry(severity).or_default() += n.saturating_sub(twice);
        }
        self.tools.extend(other.tools);
        self.accepted += other.accepted;
        self.list = mine.into_iter().chain(other.list).collect();
        self.ordered();
    }

    fn ordered(&mut self) {
        (self.list).sort_by(|a, b| {
            (b.severity.cmp(&a.severity))
                .then_with(|| (&a.path, a.line).cmp(&(&b.path, b.line)))
                .then_with(|| a.cmp(b))
        });
        self.list.dedup();
        self.list.truncate(KEPT);
    }

    /// Those that are not in `before`, an earlier analysis: the same rule, file and message
    /// at another line is the same finding. None can be told when that one, or this one, has
    /// more than it keeps.
    pub fn new_since<'a>(&'a self, before: &Findings) -> Option<Vec<&'a Finding>> {
        if self.total() > self.list.len() as u64 || before.total() > before.list.len() as u64 {
            return None;
        }
        let mut left: BTreeMap<_, u64> = BTreeMap::new();
        for finding in &before.list {
            *left.entry(finding.same()).or_default() += 1;
        }
        let new = self.list.iter().filter(|f| match left.get_mut(&f.same()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        });
        Some(new.collect())
    }
}

fn text(of: &Value) -> Option<String> {
    let whole = of.as_str()?.trim();
    // One line, without what a terminal or a log would act on.
    let mut out = String::new();
    for word in whole.split(|c: char| c.is_whitespace() || c.is_control()) {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() > TEXT {
            return Some(out.chars().take(TEXT).collect::<String>() + "…");
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The rule a result is of, among those of the tool and of its extensions.
fn rule_of<'a>(run: &'a Value, result: &Value) -> Option<&'a Value> {
    let named = &result["rule"];
    let component = match named["toolComponent"]["index"].as_u64() {
        Some(i) => &run["tool"]["extensions"][usize::try_from(i).ok()?],
        None => &run["tool"]["driver"],
    };
    let index = result["ruleIndex"]
        .as_i64()
        .or_else(|| named["index"].as_i64())
        .and_then(|i| usize::try_from(i).ok());
    if let Some(rule) = index.and_then(|i| component["rules"].get(i)) {
        return Some(rule);
    }
    let id = result["ruleId"].as_str().or_else(|| named["id"].as_str())?;
    let extensions = run["tool"]["extensions"].as_array();
    std::iter::once(&run["tool"]["driver"])
        .chain(extensions.into_iter().flatten())
        .filter_map(|c| c["rules"].as_array())
        .flatten()
        .find(|r| r["id"].as_str() == Some(id))
}

/// How serious a result is; none for what is not a warning (`level: none`).
fn severity_of(result: &Value, rule: Option<&Value>) -> Option<Severity> {
    let score = |of: &Value| {
        let given = &of["properties"]["security-severity"];
        (given.as_f64()).or_else(|| given.as_str()?.trim().parse::<f64>().ok())
    };
    if let Some(score) = score(result).or_else(|| rule.and_then(score)) {
        return Some(match score {
            s if s >= 9.0 => Severity::Critical,
            s if s >= 7.0 => Severity::High,
            s if s >= 4.0 => Severity::Medium,
            _ => Severity::Low,
        });
    }
    let level = result["level"]
        .as_str()
        .or_else(|| rule?["defaultConfiguration"]["level"].as_str());
    match level.unwrap_or("warning") {
        "error" => Some(Severity::High),
        "note" => Some(Severity::Low),
        "none" => None,
        _ => Some(Severity::Medium),
    }
}

/// The message of a result: its text, or that of its rule with its arguments.
fn message_of(result: &Value, rule: Option<&Value>) -> Option<String> {
    let message = &result["message"];
    let template = match message["text"].as_str() {
        Some(text) => text,
        None => {
            let id = message["id"].as_str()?;
            rule?["messageStrings"][id]["text"].as_str()?
        }
    };
    let mut said = template.to_owned();
    for (i, argument) in (message["arguments"].as_array().into_iter().flatten()).enumerate() {
        said = said.replace(&format!("{{{i}}}"), argument.as_str().unwrap_or_default());
    }
    text(&Value::from(said))
}

/// The file of a location, from the root of the project when it is in it (`roots`: where
/// that is on the machine).
fn path_of(uri: &str, roots: &[&str]) -> Option<String> {
    let mut bytes = Vec::with_capacity(uri.len());
    let mut rest = uri.strip_prefix("file://").unwrap_or(uri).as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let coded = (first == b'%')
            .then(|| std::str::from_utf8(after.get(..2)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match coded {
            Some(byte) => {
                bytes.push(byte);
                rest = &after[2..];
            }
            None => {
                bytes.push(first);
                rest = after;
            }
        }
    }
    let path = String::from_utf8_lossy(&bytes).into_owned();
    let inside = roots.iter().find_map(|root| {
        let after = path.strip_prefix(root.trim_end_matches('/'))?;
        after.strip_prefix('/')
    });
    let path = inside.unwrap_or(&path);
    text(&Value::from(path.trim_start_matches("./")))
}

/// Reads a SARIF report. `roots`: where the project is on the machine of the tool, for the
/// paths it writes whole.
pub fn parse(report: &str, roots: &[&str]) -> Result<Findings, String> {
    let report: Value = serde_json::from_str(report.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("SARIF: {e}"))?;
    let version = report["version"].as_str().unwrap_or_default();
    if !version.starts_with("2.") {
        return Err(format!(
            "SARIF: not a report of version 2 (`version`: `{}`)",
            text(&report["version"]).unwrap_or_default()
        ));
    }
    let runs = report["runs"].as_array().ok_or("SARIF: no `runs`")?;
    let mut found = Findings::default();
    let mut all: BTreeSet<Finding> = BTreeSet::new();
    for run in runs {
        // A tool that did not finish found nothing it can be trusted on.
        for invocation in run["invocations"].as_array().into_iter().flatten() {
            if invocation["executionSuccessful"] == Value::Bool(false) {
                let why = (invocation["toolExecutionNotifications"].as_array())
                    .and_then(|n| n.iter().find_map(|n| text(&n["message"]["text"])))
                    .or_else(|| text(&invocation["exitCodeDescription"]));
                return Err(format!(
                    "SARIF: {} says it failed{}",
                    text(&run["tool"]["driver"]["name"]).unwrap_or_else(|| "the tool".into()),
                    why.map(|w| format!(": {w}")).unwrap_or_default()
                ));
            }
        }
        let tool = text(&run["tool"]["driver"]["name"]).ok_or("SARIF: a run without its tool")?;
        found.tools.insert(tool.clone());
        for result in run["results"].as_array().into_iter().flatten() {
            // `pass`, `notApplicable`, `informational`: not a warning. And what an earlier
            // report had, and this one no longer.
            if !matches!(
                result["kind"].as_str(),
                None | Some("fail" | "open" | "review")
            ) || result["baselineState"].as_str() == Some("absent")
            {
                continue;
            }
            let rule = rule_of(run, result);
            let Some(severity) = severity_of(result, rule) else {
                continue;
            };
            let accepted = (result["suppressions"].as_array().into_iter().flatten())
                .any(|s| !matches!(s["status"].as_str(), Some("rejected" | "underReview")));
            if accepted {
                found.accepted += 1;
                continue;
            }
            let id = text(&result["ruleId"])
                .or_else(|| text(&result["rule"]["id"]))
                .or_else(|| text(&rule?["id"]));
            let place = &result["locations"][0]["physicalLocation"];
            all.insert(Finding {
                severity,
                tool: tool.clone(),
                message: message_of(result, rule)
                    .or_else(|| text(&rule?["shortDescription"]["text"]))
                    .unwrap_or_else(|| "(no message)".into()),
                rule: id.unwrap_or_else(|| "(no rule)".into()),
                path: (place["artifactLocation"]["uri"].as_str())
                    .or_else(|| {
                        let index = place["artifactLocation"]["index"].as_u64()?;
                        let file = &run["artifacts"][usize::try_from(index).ok()?];
                        file["location"]["uri"].as_str()
                    })
                    .and_then(|uri| path_of(uri, roots)),
                line: place["region"]["startLine"].as_u64(),
            });
        }
    }
    for finding in &all {
        *found.counts.entry(finding.severity).or_default() += 1;
    }
    found.list = all.into_iter().collect();
    found.ordered();
    Ok(found)
}

/// The address of a file of the project in a report, as [`path_of`] reads it.
fn uri(path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        return path.to_owned();
    }
    let mut uri = String::with_capacity(path.len());
    for byte in path.replace('\\', "/").bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                uri.push(byte.into());
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

/// The report, in SARIF 2.1.0, of what `tool` found: as [`parse`] reads it, and the other
/// tools that take this format (the code scanning of GitHub, editors).
pub fn write(tool: &str, version: &str, findings: &[Finding]) -> Value {
    let rules: BTreeSet<&str> = findings.iter().map(|f| f.rule.as_str()).collect();
    let result = |f: &Finding| {
        let (level, score) = match f.severity {
            Severity::Critical => ("error", "9.5"),
            Severity::High => ("error", "8.0"),
            Severity::Medium => ("warning", "5.5"),
            Severity::Low => ("note", "2.0"),
        };
        let mut result = json!({
            "ruleId": f.rule,
            "ruleIndex": rules.iter().position(|r| *r == f.rule),
            "level": level,
            "message": { "text": f.message },
            "properties": { "security-severity": score },
        });
        if let Some(path) = &f.path {
            let mut place = json!({ "artifactLocation": { "uri": uri(path) } });
            if let Some(line) = f.line {
                place["region"] = json!({ "startLine": line.max(1) });
            }
            result["locations"] = json!([{ "physicalLocation": place }]);
        }
        result
    };
    // GitHub takes the score of a rule, not that of a result: that of its worst.
    let rule = |id: &&str| {
        let of = findings.iter().filter(|f| f.rule == *id);
        let score = match of.map(|f| f.severity).max() {
            Some(Severity::Critical) => "9.5",
            Some(Severity::High) => "8.0",
            Some(Severity::Medium) => "5.5",
            _ => "2.0",
        };
        json!({ "id": id, "properties": { "security-severity": score, "tags": ["security"] } })
    };
    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": { "driver": {
                "name": tool,
                "version": version,
                "informationUri": "https://github.com/maxlestage/RUNIX",
                "rules": rules.iter().map(rule).collect::<Vec<_>>(),
            } },
            "invocations": [{ "executionSuccessful": true }],
            "results": findings.iter().map(result).collect::<Vec<_>>(),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_again() {
        let one = |severity, rule: &str, path: Option<&str>, line| Finding {
            severity,
            tool: "runix iac".into(),
            rule: rule.into(),
            message: "a \"thing\" {0} that is wrong".into(),
            path: path.map(str::to_owned),
            line,
        };
        let all = [
            one(Severity::Critical, "a", Some("infra/main.tf"), Some(3)),
            one(Severity::High, "b", Some("été/a b%20#1.tf"), Some(1)),
            one(Severity::Medium, "a", Some("infra/main.tf"), None),
            one(Severity::Low, "c", None, None),
        ];
        let report = write("runix iac", "1", &all).to_string();
        let read = parse(&report, &["/work/été"]).unwrap();
        assert_eq!(read.list, all);
        assert_eq!(
            read.summary(),
            "4 findings: 1 critical, 1 high, 1 medium, 1 low"
        );
        let none = parse(&write("runix iac", "1", &[]).to_string(), &[]).unwrap();
        assert_eq!((none.total(), none.tools.len()), (0, 1));
    }

    fn report(results: Value) -> String {
        json!({
            "version": "2.1.0",
            "runs": [{
                "tool": {
                    "driver": { "name": "Semgrep", "rules": [
                        { "id": "exec", "properties": { "security-severity": "9.1" } },
                        { "id": "style", "defaultConfiguration": { "level": "note" },
                          "messageStrings": { "default": { "text": "rename {0}" } } },
                    ] },
                    "extensions": [{ "name": "pack", "rules": [
                        { "id": "sql", "properties": { "security-severity": 7.5 } },
                    ] }],
                },
                "artifacts": [{ "location": { "uri": "src/by%20index.py" } }],
                "results": results,
            }],
        })
        .to_string()
    }

    fn at(uri: &str, line: u64) -> Value {
        json!([{ "physicalLocation": { "artifactLocation": { "uri": uri }, "region": { "startLine": line } } }])
    }

    #[test]
    fn a_report_is_read_by_its_severities() {
        let found = parse(
            &report(json!([
                { "ruleId": "exec", "message": { "text": "exec of\n an  input" }, "locations": at("file:///workspace/src/run.py", 12) },
                { "rule": { "id": "sql", "index": 0, "toolComponent": { "index": 0 } }, "message": { "text": "SQL" },
                  "locations": [{ "physicalLocation": { "artifactLocation": { "index": 0 } } }] },
                { "ruleId": "style", "ruleIndex": 1, "message": { "id": "default", "arguments": ["x"] }, "locations": at("./a.py", 1) },
                { "ruleId": "other", "message": { "text": "?" } },
                { "ruleId": "worse", "level": "error", "message": { "text": "!" } },
                // Not a warning, accepted, gone, and twice the same.
                { "ruleId": "fine", "kind": "pass", "message": { "text": "ok" } },
                { "ruleId": "told", "level": "none", "message": { "text": "ok" } },
                { "ruleId": "exec", "suppressions": [{ "kind": "inSource" }], "message": { "text": "accepted" } },
                { "ruleId": "exec", "baselineState": "absent", "message": { "text": "gone" } },
                { "ruleId": "worse", "level": "error", "message": { "text": "!" } },
            ])),
            &["/workspace"],
        )
        .unwrap();
        assert_eq!(
            found.summary(),
            "5 findings: 1 critical, 2 high, 1 medium, 1 low (1 accepted)"
        );
        assert_eq!(found.at_least(Severity::High), 3);
        assert_eq!(found.at_least(Severity::Low), 5);
        let first = &found.list[0];
        assert_eq!(first.message, "exec of an input");
        assert_eq!(first.place().as_deref(), Some("src/run.py:12"));
        assert!(found.list.iter().any(|f| f.rule == "sql"
            && f.severity == Severity::High
            && f.place().as_deref() == Some("src/by index.py")));
        assert!(found.list.iter().any(|f| f.message == "rename x"));

        // Kept and read again as it was.
        let json = serde_json::to_string(&found).unwrap();
        assert_eq!(serde_json::from_str::<Findings>(&json).unwrap(), found);
    }

    #[test]
    fn what_is_not_a_report_or_did_not_finish_is_refused() {
        for (text, why) in [
            ("not json", "SARIF: "),
            ("{}", "not a report of version 2"),
            (
                r#"{"version":"1.0.0","runs":[]}"#,
                "not a report of version 2",
            ),
            (r#"{"version":"2.1.0"}"#, "no `runs`"),
            (
                r#"{"version":"2.1.0","runs":[{}]}"#,
                "a run without its tool",
            ),
            (
                r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"T"}},"invocations":[{"executionSuccessful":false,"exitCodeDescription":"no rules"}]}]}"#,
                "T says it failed: no rules",
            ),
        ] {
            let e = parse(text, &[]).unwrap_err();
            assert!(e.contains(why), "{text}: {e}");
        }
        // Nothing found is a report too.
        let found = parse(&report(json!([])), &[]).unwrap();
        assert_eq!(found.summary(), "no finding");
        assert_eq!(found.tools, BTreeSet::from(["Semgrep".to_owned()]));
    }

    #[test]
    fn reports_add_up_and_compare() {
        let one = |line| json!({ "ruleId": "exec", "message": { "text": "exec" }, "locations": at("a.py", line) });
        let before = parse(&report(json!([one(3)])), &[]).unwrap();
        // The same, moved; and one more like it.
        let now = parse(&report(json!([one(5), one(9)])), &[]).unwrap();
        assert_eq!(now.new_since(&before).unwrap().len(), 1);
        assert_eq!(before.new_since(&now).unwrap().len(), 0);

        let mut all = now.clone();
        all.merge(parse(&report(json!([one(5), one(20)])), &[]).unwrap());
        assert_eq!(all.summary(), "3 findings: 3 critical");

        // More than are kept are counted, and not compared.
        let many: Vec<Value> = (0..KEPT as u64 + 20).map(one).collect();
        let many = parse(&report(json!(many)), &[]).unwrap();
        assert_eq!((many.total(), many.list.len()), (KEPT as u64 + 20, KEPT));
        assert_eq!(many.new_since(&before), None);
    }
}
