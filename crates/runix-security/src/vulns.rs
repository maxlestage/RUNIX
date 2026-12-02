//! Known vulnerabilities of the packages of a project, from OSV (osv.dev), the open
//! database that gathers the RustSec, GitHub, npm and other advisories. One finding per
//! vulnerability and package (the same flaw under several ids counts once), with its
//! severity (from its CVSS v3 vector, or the severity its database gives) and the
//! versions that fix it.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::{Value, json};

use crate::Component;

/// How serious a vulnerability is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Unknown,
    Low,
    Medium,
    High,
    Critical,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Unknown => "unknown",
            Severity::Low => "low",
            Severity::Medium => "medium",
            Severity::High => "high",
            Severity::Critical => "critical",
        }
    }

    pub fn parse(text: &str) -> Option<Severity> {
        Some(match text.to_ascii_lowercase().as_str() {
            "unknown" => Severity::Unknown,
            "low" => Severity::Low,
            "medium" | "moderate" => Severity::Medium,
            "high" => Severity::High,
            "critical" => Severity::Critical,
            _ => return None,
        })
    }

    /// The rating of a CVSS score.
    pub fn of_score(score: f64) -> Severity {
        match score {
            s if s >= 9.0 => Severity::Critical,
            s if s >= 7.0 => Severity::High,
            s if s >= 4.0 => Severity::Medium,
            s if s > 0.0 => Severity::Low,
            _ => Severity::Unknown,
        }
    }
}

/// The base score of a CVSS v3.0 or v3.1 vector, as the specification computes it.
pub fn cvss3(vector: &str) -> Option<f64> {
    let mut parts = vector.split('/');
    if !parts.next()?.starts_with("CVSS:3") {
        return None;
    }
    let metrics: BTreeMap<&str, &str> = parts.filter_map(|p| p.split_once(':')).collect();
    let get = |k: &str| metrics.get(k).copied();
    let changed = get("S")? == "C";
    let av = match get("AV")? {
        "N" => 0.85,
        "A" => 0.62,
        "L" => 0.55,
        "P" => 0.2,
        _ => return None,
    };
    let ac = match get("AC")? {
        "L" => 0.77,
        "H" => 0.44,
        _ => return None,
    };
    let pr = match (get("PR")?, changed) {
        ("N", _) => 0.85,
        ("L", false) => 0.62,
        ("L", true) => 0.68,
        ("H", false) => 0.27,
        ("H", true) => 0.5,
        _ => return None,
    };
    let ui = match get("UI")? {
        "N" => 0.85,
        "R" => 0.62,
        _ => return None,
    };
    let cia = |k: &str| -> Option<f64> {
        Some(match get(k)? {
            "H" => 0.56,
            "L" => 0.22,
            "N" => 0.0,
            _ => return None,
        })
    };
    let iss = 1.0 - (1.0 - cia("C")?) * (1.0 - cia("I")?) * (1.0 - cia("A")?);
    let impact = if changed {
        7.52 * (iss - 0.029) - 3.25 * (iss - 0.02).powi(15)
    } else {
        6.42 * iss
    };
    if impact <= 0.0 {
        return Some(0.0);
    }
    let exploitability = 8.22 * av * ac * pr * ui;
    let raw = if changed {
        (1.08 * (impact + exploitability)).min(10.0)
    } else {
        (impact + exploitability).min(10.0)
    };
    // Rounded up to one decimal, as CVSS 3.1 defines it (without floating-point drift).
    let int = (raw * 100_000.0).round() as i64;
    Some(if int % 10_000 == 0 {
        int as f64 / 100_000.0
    } else {
        ((int / 10_000) + 1) as f64 / 10.0
    })
}

/// A vulnerability of a package.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    /// The package, as its package URL.
    pub purl: String,
    /// The ids of the vulnerability (`RUSTSEC-…`, `GHSA-…`, `CVE-…`), the first one the
    /// main one.
    pub ids: Vec<String>,
    pub summary: String,
    pub severity: Severity,
    /// Its CVSS v3 base score, when it has a vector.
    pub score: Option<f64>,
    /// The versions that fix it, for this package.
    pub fixed: Vec<String>,
}

/// The severity of an OSV record: its CVSS v3 vector, or what its database says.
fn severity(record: &Value) -> (Severity, Option<f64>) {
    let score = record["severity"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["type"].as_str().is_some_and(|t| t.starts_with("CVSS_V3")))
        .filter_map(|s| cvss3(s["score"].as_str()?))
        .fold(None, |best: Option<f64>, s| {
            Some(best.map_or(s, |b| b.max(s)))
        });
    if let Some(score) = score {
        return (Severity::of_score(score), Some(score));
    }
    let named = record["database_specific"]["severity"]
        .as_str()
        .or_else(|| {
            record["affected"]
                .as_array()?
                .iter()
                .find_map(|a| a["ecosystem_specific"]["severity"].as_str())
        })
        .and_then(Severity::parse)
        .unwrap_or(Severity::Unknown);
    (named, None)
}

/// The versions that fix a record, for the package of that package URL (without
/// version).
fn fixed(record: &Value, base: &str) -> Vec<String> {
    let mut out: Vec<String> = record["affected"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["package"]["purl"].as_str() == Some(base))
        .flat_map(|a| a["ranges"].as_array().cloned().unwrap_or_default())
        .flat_map(|r| r["events"].as_array().cloned().unwrap_or_default())
        .filter_map(|e| e["fixed"].as_str().map(str::to_owned))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Asks OSV about the components: `base` is its API (`https://api.osv.dev`).
pub fn scan(base: &str, components: &[Component]) -> Result<Vec<Finding>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let base = base.trim_end_matches('/');
    // Which vulnerabilities, package by package (at most 1000 a request).
    let mut ids_of: Vec<Vec<String>> = Vec::new();
    for chunk in components.chunks(1000) {
        let queries: Vec<Value> = chunk
            .iter()
            .map(|c| json!({ "package": { "purl": c.purl } }))
            .collect();
        let answer: Value = agent
            .post(format!("{base}/v1/querybatch"))
            .send_json(json!({ "queries": queries }))
            .map_err(|e| format!("OSV: {e}"))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("OSV: {e}"))?;
        let results = answer["results"].as_array().cloned().unwrap_or_default();
        if results.len() != chunk.len() {
            return Err(format!(
                "OSV: {} answers for {} packages",
                results.len(),
                chunk.len()
            ));
        }
        for result in results {
            ids_of.push(
                result["vulns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["id"].as_str().map(str::to_owned))
                    .collect(),
            );
        }
    }
    // Each record once.
    let mut records: BTreeMap<String, Value> = BTreeMap::new();
    for id in ids_of.iter().flatten() {
        if records.contains_key(id) {
            continue;
        }
        let record: Value = agent
            .get(format!("{base}/v1/vulns/{id}"))
            .call()
            .map_err(|e| format!("OSV {id}: {e}"))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("OSV {id}: {e}"))?;
        records.insert(id.clone(), record);
    }
    let mut findings = Vec::new();
    for (component, ids) in components.iter().zip(&ids_of) {
        let base_purl = component.purl.split('@').next().unwrap_or(&component.purl);
        // The same flaw under several ids (RUSTSEC and GHSA, with one CVE) is one.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for id in ids {
            if seen.contains(id) {
                continue;
            }
            let record = &records[id];
            let mut all: Vec<String> = vec![id.clone()];
            for alias in record["aliases"].as_array().into_iter().flatten() {
                if let Some(a) = alias.as_str() {
                    all.push(a.to_owned());
                }
            }
            // Aliases among the other ids found for this package.
            let group: Vec<&String> = ids
                .iter()
                .filter(|other| {
                    all.contains(other)
                        || records[*other]["aliases"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|a| a.as_str() == Some(id.as_str()))
                })
                .collect();
            let (mut level, mut score) = severity(record);
            let mut fixes = fixed(record, base_purl);
            for other in &group {
                seen.insert((*other).clone());
                let (l, s) = severity(&records[*other]);
                if l > level {
                    level = l;
                }
                if s > score {
                    score = s;
                }
                fixes.extend(fixed(&records[*other], base_purl));
                if !all.contains(other) {
                    all.push((*other).clone());
                }
            }
            fixes.sort();
            fixes.dedup();
            // The package's own database first (RUSTSEC for crates), then GHSA, CVE.
            all.sort_by_key(|i| match i.split('-').next() {
                Some("RUSTSEC") => 0,
                Some("GHSA") => 1,
                Some("CVE") => 2,
                _ => 3,
            });
            all.dedup();
            findings.push(Finding {
                purl: component.purl.clone(),
                ids: all,
                summary: record["summary"]
                    .as_str()
                    .or_else(|| record["details"].as_str().and_then(|d| d.lines().next()))
                    .unwrap_or_default()
                    .to_owned(),
                severity: level,
                score,
                fixed: fixes,
            });
        }
    }
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.purl.cmp(&b.purl)));
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cvss_scores_as_the_specification_computes_them() {
        let cases = [
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", 9.8),
            ("CVSS:3.1/AV:L/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H", 6.2),
            ("CVSS:3.1/AV:N/AC:L/PR:H/UI:N/S:U/C:H/I:H/A:H", 7.2),
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N", 6.1),
            ("CVSS:3.0/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H", 10.0),
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N", 0.0),
        ];
        for (vector, score) in cases {
            assert_eq!(cvss3(vector), Some(score), "{vector}");
        }
        assert_eq!(cvss3("CVSS:4.0/AV:N"), None);
        assert_eq!(Severity::of_score(9.8), Severity::Critical);
        assert_eq!(Severity::of_score(7.2), Severity::High);
        assert_eq!(Severity::parse("MODERATE"), Some(Severity::Medium));
    }
}
