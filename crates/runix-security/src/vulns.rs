//! Known vulnerabilities of the packages of a project, from OSV (osv.dev), the open
//! database that gathers the RustSec, GitHub, npm and other advisories, and those of
//! Alpine, Debian and Ubuntu for the packages of a container image. One finding per
//! vulnerability and package (the same flaw under several ids counts once), with its
//! severity (from its CVSS v3 vector, or the severity its database gives) and the
//! versions that fix it. A package published to do harm is not one with a flaw, whose
//! severity would be weighed: it is told apart, and always refused.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use serde_json::{Value, json};

use crate::Component;
use crate::again::patiently;
use crate::distributions::Distributed;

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
            "high" | "important" => Severity::High,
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

/// The score of a CVSS v4.0 vector. Many advisories have no other.
fn cvss4(vector: &str) -> Option<f64> {
    let vector: cvss::v4::Vector = vector.trim().parse().ok()?;
    Some(vector.score().value())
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
    /// The package was made to do harm, by who wrote it or who took it over (a `MAL-` id,
    /// the malicious packages of the OpenSSF).
    pub malicious: bool,
    /// Not a flaw: its database tells that nobody maintains it any more, or a notice.
    pub informational: bool,
}

impl Finding {
    /// Whether it is refused at `level`: a malicious package at any; a flaw nobody rated
    /// at the lowest, which asks for none; what is no flaw at none.
    pub fn blocks(&self, level: Severity) -> bool {
        self.malicious || !self.informational && blocks(self.severity, false, level)
    }

    /// The id to name it by: that of the malicious package first.
    pub fn id(&self) -> &str {
        self.ids
            .iter()
            .find(|i| self.malicious && i.starts_with(MALICIOUS))
            .or(self.ids.first())
            .map_or("", String::as_str)
    }

    /// `critical`, or `malicious`.
    pub fn rating(&self) -> &'static str {
        if self.malicious {
            "malicious"
        } else {
            self.severity.name()
        }
    }
}

/// Whether a flaw, or a malicious package, is refused at `level` ([`Finding::blocks`]).
pub fn blocks(severity: Severity, malicious: bool, level: Severity) -> bool {
    malicious || severity >= level || severity == Severity::Unknown && level <= Severity::Low
}

/// The start of the ids of the malicious packages.
const MALICIOUS: &str = "MAL-";

/// A finding accepted until a day, included (UTC).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exception {
    /// An id of the vulnerability.
    pub id: String,
    /// The days since 1970 of its last day.
    pub until: i64,
}

impl Exception {
    /// From an id and a date (`2027-01-31`).
    pub fn new(id: &str, until: &str) -> Result<Exception, String> {
        let id = id.trim();
        let known = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':');
        if id.is_empty() || id.len() > 100 || !id.chars().all(known) {
            return Err(format!("`{id}` is not the id of a vulnerability"));
        }
        let until = day(until.trim())
            .ok_or_else(|| format!("`{until}` is not a date: YEAR-MONTH-DAY, 2027-01-31"))?;
        Ok(Exception {
            id: id.to_owned(),
            until,
        })
    }

    /// Whether it still holds `now` (seconds since 1970).
    pub fn holds(&self, now: u64) -> bool {
        i64::try_from(now / 86_400).is_ok_and(|today| today <= self.until)
    }

    /// Whether it accepts a finding, by any of its ids; a malicious package only by the
    /// id that says it is one: accepting a flaw of a package is not accepting that.
    pub fn accepts(&self, ids: &[String], malicious: bool, now: u64) -> bool {
        self.holds(now)
            && ids
                .iter()
                .filter(|i| !malicious || i.starts_with(MALICIOUS))
                .any(|i| i.eq_ignore_ascii_case(&self.id))
    }
}

/// The days since 1970 of `YEAR-MONTH-DAY`.
fn day(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let mut next = |digits: usize| {
        let part = parts.next().filter(|p| p.len() == digits)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse::<i64>().ok())?
    };
    let (year, month, day) = (next(4)?, next(2)?, next(2)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if parts.next().is_some() || !(1..=last).contains(&day) {
        return None;
    }
    // The days of the civil calendar, the year starting in March.
    let year = if month <= 2 { year - 1 } else { year };
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    Some(year * 365 + year / 4 - year / 100 + year / 400 + of_year - 719_468)
}

/// Whether a record tells of no flaw: a crate nobody maintains, a notice. An unsound one
/// (`informational` too) is a fault of its memory.
fn informational(record: &Value) -> bool {
    record["affected"].as_array().is_some_and(|affected| {
        !affected.is_empty()
            && affected.iter().all(|a| {
                matches!(
                    a["database_specific"]["informational"].as_str(),
                    Some("unmaintained" | "notice")
                )
            })
    })
}

/// The severity of an OSV record: its CVSS vectors (v3 and v4, the worst of them), or what
/// its database says.
fn severity(record: &Value) -> (Severity, Option<f64>) {
    let score = record["severity"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| match (s["type"].as_str()?, s["score"].as_str()?) {
            (kind, vector) if kind.starts_with("CVSS_V3") => cvss3(vector),
            ("CVSS_V4", vector) => cvss4(vector),
            _ => None,
        })
        .fold(None, |best: Option<f64>, s| {
            Some(best.map_or(s, |b| b.max(s)))
        });
    if let Some(score) = score {
        return (Severity::of_score(score), Some(score));
    }
    let named = record["database_specific"]["severity"]
        .as_str()
        .or_else(|| {
            // The priority Ubuntu gives (`low`, `medium`, `high`, `critical`).
            record["severity"]
                .as_array()?
                .iter()
                .find(|s| s["type"] == "Ubuntu")?["score"]
                .as_str()
        })
        .or_else(|| {
            record["affected"]
                .as_array()?
                .iter()
                .find_map(|a| a["ecosystem_specific"]["severity"].as_str())
        })
        .or_else(|| {
            // `Important: openssl security update`, of Alma.
            Some(record["summary"].as_str()?.split_once(": ")?.0)
        })
        .and_then(Severity::parse)
        .unwrap_or(Severity::Unknown);
    (named, None)
}

/// The part of a package URL between `@` and `?`, or after `/`, decoded.
pub(crate) fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = text
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The OSV ecosystem, name and version of a package of a distribution, from its
/// package URL (`pkg:apk/alpine/busybox@1.37.0-r18?distro=alpine-3.22.2` is `busybox`
/// at `1.37.0-r18` in `Alpine:v3.22`): OSV knows these by ecosystem, not by URL.
pub fn distro_package(purl: &str) -> Option<(String, String, String)> {
    Distributed::of(purl).map(|package| package.named())
}

/// What is asked about at once: a package, or all those of one source in a distribution,
/// whose advisories are about the whole of it.
struct Subject {
    purl: String,
    distributed: Option<Distributed>,
}

impl Subject {
    fn of(purl: &str) -> Subject {
        Subject {
            purl: purl.to_owned(),
            distributed: Distributed::of(purl),
        }
    }

    fn all(purls: &[&str]) -> Vec<Subject> {
        let mut out: Vec<Subject> = Vec::new();
        let mut by_source: HashMap<String, usize> = HashMap::new();
        for purl in purls {
            let subject = Subject::of(purl);
            let Some(package) = &subject.distributed else {
                out.push(subject);
                continue;
            };
            match by_source.entry(package.source.clone()) {
                Entry::Vacant(free) => {
                    free.insert(out.len());
                    out.push(subject);
                }
                Entry::Occupied(at) => {
                    let known = &mut out[*at.get()];
                    // Told by the package with the shortest name.
                    if (subject.purl.len(), &subject.purl) < (known.purl.len(), &known.purl) {
                        known.purl = subject.purl;
                    }
                    if let (Some(known), Some(other)) =
                        (&mut known.distributed, subject.distributed)
                    {
                        known.with(other);
                    }
                }
            }
        }
        out
    }

    fn questions(&self) -> Vec<Value> {
        match &self.distributed {
            Some(package) => package.questions(),
            None => vec![json!({ "package": { "purl": self.purl } })],
        }
    }

    /// The versions that fix a record, for this package; nothing when the record is not
    /// about it after all.
    fn fixed(&self, record: &Value) -> Option<Vec<String>> {
        if let Some(package) = &self.distributed {
            return package.fixed(record);
        }
        let base = self.purl.split('@').next().unwrap_or(&self.purl);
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
        Some(out)
    }
}

/// What OSV knows of some packages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scan {
    /// The malicious packages first, then the most serious vulnerabilities.
    pub findings: Vec<Finding>,
    /// The packages OSV has no answer about, whatever they are (their kind is none it
    /// knows, their version is not said): not without a flaw, not looked at.
    pub uncovered: Vec<String>,
}

/// Whether OSV knows the kind of this package. Asked about another, it answers as about
/// one without a flaw.
fn covered(purl: &str) -> bool {
    let Some((kind, rest)) = purl.strip_prefix("pkg:").and_then(|p| p.split_once('/')) else {
        return false;
    };
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let versioned = path
        .rsplit_once('@')
        .is_some_and(|(n, v)| !n.is_empty() && !v.is_empty());
    versioned
        && match kind {
            "cargo" | "npm" | "pypi" | "maven" | "golang" | "gem" | "nuget" | "composer"
            | "pub" | "hex" | "hackage" | "cran" | "swift" | "bitnami" => true,
            // By the release of their distribution, or those it knows by their address.
            "apk" | "deb" => distro_package(purl).is_some(),
            "rpm" => distro_package(purl).is_some() || path.starts_with("redhat/"),
            _ => false,
        }
}

/// A server that always says there is more is not followed for ever.
const PAGES: usize = 100;

/// The ids of the vulnerabilities each question is answered with, asked together (1000 at
/// most).
fn ask(agent: &ureq::Agent, base: &str, asked: &[Value]) -> Result<Vec<Vec<String>>, String> {
    let mut ids: Vec<Vec<String>> = vec![Vec::new(); asked.len()];
    // Which question, and where its answer goes on.
    let mut left: Vec<(usize, Value)> = asked.iter().cloned().enumerate().collect();
    for _ in 0..PAGES {
        let queries: Vec<&Value> = left.iter().map(|(_, q)| q).collect();
        let answer: Value = patiently(|| {
            agent
                .post(format!("{base}/v1/querybatch"))
                .send_json(json!({ "queries": queries }))?
                .body_mut()
                .read_json()
        })
        .map_err(|e| format!("OSV: {e}"))?;
        let results = answer["results"].as_array().cloned().unwrap_or_default();
        if results.len() != left.len() {
            return Err(format!(
                "OSV: {} answers for {} packages",
                results.len(),
                left.len()
            ));
        }
        let mut more = Vec::new();
        for ((i, mut query), result) in left.into_iter().zip(results) {
            ids[i].extend(
                result["vulns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["id"].as_str().map(str::to_owned)),
            );
            // Its answer is cut: the rest is asked for.
            if let Some(token) = result["next_page_token"].as_str().filter(|t| !t.is_empty()) {
                query["page_token"] = json!(token);
                more.push((i, query));
            }
        }
        if more.is_empty() {
            return Ok(ids);
        }
        left = more;
    }
    Err(format!("OSV: an answer of more than {PAGES} pages"))
}

/// The records of these ids, a few at a time; nothing for one it does not have.
fn read(
    agent: &ureq::Agent,
    base: &str,
    ids: &BTreeSet<&str>,
) -> Result<Vec<(String, Option<Value>)>, String> {
    let one = |id: &str| -> Result<(String, Option<Value>), String> {
        let answer = patiently(|| {
            agent
                .get(format!("{base}/v1/vulns/{id}"))
                .call()?
                .body_mut()
                .read_json()
        });
        match answer {
            Ok(record) => Ok((id.to_owned(), Some(record))),
            Err(ureq::Error::StatusCode(404)) => Ok((id.to_owned(), None)),
            Err(e) => Err(format!("OSV {id}: {e}")),
        }
    };
    let ids: Vec<&str> = ids.iter().copied().collect();
    let each = ids.len().div_ceil(READERS).max(1);
    std::thread::scope(|scope| {
        let readers: Vec<_> = (ids.chunks(each))
            .map(|ids| scope.spawn(|| ids.iter().map(|id| one(id)).collect::<Vec<_>>()))
            .collect();
        (readers.into_iter())
            .flat_map(|reader| match reader.join() {
                Ok(records) => records,
                Err(_) => vec![Err("OSV: its answer could not be read".into())],
            })
            .collect()
    })
}

/// How many records are asked for at once.
const READERS: usize = 8;

/// The CVE that a record is about.
fn cves(record: &Value) -> impl Iterator<Item = &str> {
    (record["upstream"].as_array().into_iter())
        .chain(record["aliases"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| id.starts_with("CVE-"))
}

/// Asks OSV about the components: `base` is its API (`https://api.osv.dev`).
pub fn scan(base: &str, components: &[Component]) -> Result<Scan, String> {
    let agent: ureq::Agent = crate::again::config()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let base = base.trim_end_matches('/');
    let (components, others): (Vec<&Component>, Vec<&Component>) =
        components.iter().partition(|c| covered(&c.purl));
    let purls: Vec<&str> = components.iter().map(|c| c.purl.as_str()).collect();
    let subjects = Subject::all(&purls);
    // Which vulnerabilities, package by package.
    let mut questions: Vec<(usize, Value)> = Vec::new();
    for (i, subject) in subjects.iter().enumerate() {
        questions.extend(subject.questions().into_iter().map(|q| (i, q)));
    }
    let mut ids_of: Vec<Vec<String>> = vec![Vec::new(); subjects.len()];
    for chunk in questions.chunks(1000) {
        let asked: Vec<Value> = chunk.iter().map(|(_, q)| q.clone()).collect();
        for ((i, _), ids) in chunk.iter().zip(ask(&agent, base, &asked)?) {
            for id in ids {
                if !ids_of[*i].contains(&id) {
                    ids_of[*i].push(id);
                }
            }
        }
    }
    // Each record once.
    let wanted: BTreeSet<&str> = ids_of.iter().flatten().map(String::as_str).collect();
    let mut records: BTreeMap<String, Value> = BTreeMap::new();
    for (id, record) in read(&agent, base, &wanted)? {
        let record = record.ok_or_else(|| format!("OSV {id}: it has no such record"))?;
        records.insert(id, record);
    }
    // What was asked about with another release of the same distribution.
    for (subject, ids) in subjects.iter().zip(&mut ids_of) {
        ids.retain(|id| subject.fixed(&records[id]).is_some());
    }
    // An advisory of a distribution may not say how serious it is: the CVE it is about does.
    let unrated: BTreeSet<&str> = (ids_of.iter().flatten())
        .map(|id| &records[id])
        .filter(|record| severity(record).0 == Severity::Unknown && !informational(record))
        .flat_map(cves)
        .filter(|cve| !records.contains_key(*cve))
        .collect();
    let rated: BTreeMap<String, (Severity, Option<f64>)> = (read(&agent, base, &unrated)?)
        .into_iter()
        .filter_map(|(id, record)| Some((id, severity(&record?))))
        .collect();
    let severity_of = |record: &Value| {
        let said = severity(record);
        if said.0 != Severity::Unknown {
            return said;
        }
        cves(record)
            .filter_map(|cve| rated.get(cve).copied())
            .fold(said, |(level, score), (l, s)| {
                (level.max(l), if s > score { s } else { score })
            })
    };
    let mut findings = Vec::new();
    for (subject, ids) in subjects.iter().zip(&ids_of) {
        // The same flaw under several ids (RUSTSEC and GHSA, with one CVE) is one.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for id in ids {
            if seen.contains(id) {
                continue;
            }
            let record = &records[id];
            let mut all: Vec<String> = vec![id.clone()];
            // Its aliases, and the CVE a record of a distribution is about.
            for alias in record["aliases"]
                .as_array()
                .into_iter()
                .chain(record["upstream"].as_array())
                .flatten()
            {
                if let Some(a) = alias.as_str() {
                    all.push(a.to_owned());
                }
            }
            // Aliases among the other ids found for this package; or, of a distribution,
            // what it says of the same CVE in several records.
            let about: BTreeSet<&str> = cves(record).collect();
            let same = |other: &str| {
                subject.distributed.is_some()
                    && !about.is_empty()
                    && cves(&records[other]).collect::<BTreeSet<_>>() == about
            };
            let group: Vec<&String> = ids
                .iter()
                .filter(|other| {
                    all.contains(other)
                        || same(other)
                        || records[*other]["aliases"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|a| a.as_str() == Some(id.as_str()))
                })
                .collect();
            let (mut level, mut score) = severity_of(record);
            let mut fixes = subject.fixed(record).unwrap_or_default();
            let mut no_flaw = informational(record);
            for other in &group {
                seen.insert((*other).clone());
                let (l, s) = severity_of(&records[*other]);
                if l > level {
                    level = l;
                }
                if s > score {
                    score = s;
                }
                fixes.extend(subject.fixed(&records[*other]).unwrap_or_default());
                no_flaw &= informational(&records[*other]);
                if !all.contains(other) && !same(other) {
                    all.push((*other).clone());
                }
            }
            fixes.sort();
            fixes.dedup();
            // The package's own database first (RUSTSEC for crates, the distribution's for
            // its packages), then GHSA, CVE.
            // One it was made to do harm with, before all.
            all.sort_by_key(|i| match i.split('-').next() {
                Some("MAL") => -1,
                _ if subject.distributed.is_some() && i == id => 0,
                Some("RUSTSEC" | "ALPINE" | "DEBIAN" | "UBUNTU") => 0,
                Some("GHSA") => 1,
                Some("CVE") => 2,
                _ => 3,
            });
            all.dedup();
            let all_malicious = all.iter().any(|i| i.starts_with(MALICIOUS));
            findings.push(Finding {
                purl: subject.purl.clone(),
                ids: all,
                summary: record["summary"]
                    .as_str()
                    .or_else(|| record["details"].as_str().and_then(|d| d.lines().next()))
                    .unwrap_or_default()
                    .to_owned(),
                severity: level,
                score,
                fixed: fixes,
                malicious: all_malicious,
                informational: no_flaw && level == Severity::Unknown,
            });
        }
    }
    findings.sort_by(|a, b| {
        (b.malicious, b.severity)
            .cmp(&(a.malicious, a.severity))
            .then(a.purl.cmp(&b.purl))
    });
    Ok(Scan {
        findings,
        uncovered: others.into_iter().map(|c| c.purl.clone()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exception_has_an_end() {
        for (date, days) in [
            ("1970-01-01", 0),
            ("2000-02-29", 11_016),
            ("2026-12-22", 20_809),
            ("2027-03-01", 20_878),
        ] {
            assert_eq!(day(date), Some(days), "{date}");
        }
        for wrong in [
            "2026-02-29",
            "2026-13-01",
            "26-01-01",
            "2026-1-1",
            "2026-01-01-",
            "",
        ] {
            assert_eq!(day(wrong), None, "{wrong}");
        }
        assert!(Exception::new("GHSA x", "2027-01-31").is_err());
        let one = Exception::new("ghsa-1", "1970-01-02").unwrap();
        let ids = ["CVE-1".to_owned(), "GHSA-1".to_owned()];
        // The whole of its last day, and no more.
        assert!(one.accepts(&ids, false, 2 * 86_400 - 1));
        assert!(!one.accepts(&ids, false, 2 * 86_400));
        assert!(!one.accepts(&ids[..1], false, 0));
        // A malicious package has to be named as such.
        let ids = ["GHSA-1".to_owned(), "MAL-1".to_owned()];
        assert!(!one.accepts(&ids, true, 0));
        assert!(
            Exception::new("MAL-1", "1970-01-02")
                .unwrap()
                .accepts(&ids, true, 0)
        );
    }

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
        for (vector, score) in [
            (
                "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:N/SI:N/SA:N",
                9.3,
            ),
            (
                "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:H/SI:H/SA:H",
                10.0,
            ),
            (
                "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:N/VI:N/VA:N/SC:N/SI:N/SA:N",
                0.0,
            ),
        ] {
            assert_eq!(cvss4(vector), Some(score), "{vector}");
        }
        assert_eq!(cvss4("CVSS:4.0/AV:N"), None);
        assert_eq!(cvss4("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"), None);
        // RUSTSEC-2025-0149, that has no other; then the worst of two.
        let v4 = "CVSS:4.0/AV:L/AC:L/AT:P/PR:L/UI:N/VC:H/VI:H/VA:H/SC:N/SI:N/SA:N";
        let only = serde_json::json!({ "severity": [{ "type": "CVSS_V4", "score": v4 }] });
        assert_eq!(severity(&only), (Severity::High, Some(7.3)));
        let both = serde_json::json!({ "severity": [
            { "type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N" },
            { "type": "CVSS_V4", "score": v4 },
        ] });
        assert_eq!(severity(&both), (Severity::High, Some(7.3)));
        assert_eq!(Severity::of_score(9.8), Severity::Critical);
        assert_eq!(Severity::of_score(7.2), Severity::High);
        assert_eq!(Severity::parse("MODERATE"), Some(Severity::Medium));
    }

    #[test]
    fn what_blocks_at_a_level() {
        let finding = |severity, malicious, informational| Finding {
            purl: "pkg:npm/a@1.0.0".into(),
            ids: vec!["GHSA-1".into(), "MAL-1".into()],
            summary: String::new(),
            severity,
            score: None,
            fixed: Vec::new(),
            malicious,
            informational,
        };
        let levels = [
            Severity::Low,
            Severity::Medium,
            Severity::High,
            Severity::Critical,
        ];
        let at = |f: &Finding| levels.map(|l| f.blocks(l));
        let malicious = finding(Severity::Unknown, true, false);
        assert_eq!(at(&malicious), [true; 4]);
        assert_eq!((malicious.rating(), malicious.id()), ("malicious", "MAL-1"));
        // Not rated: any known vulnerability is what the lowest level asks about.
        let unrated = finding(Severity::Unknown, false, false);
        assert_eq!(at(&unrated), [true, false, false, false]);
        assert_eq!((unrated.rating(), unrated.id()), ("unknown", "GHSA-1"));
        assert_eq!(
            at(&finding(Severity::High, false, false)),
            [true, true, true, false]
        );
        assert_eq!(at(&finding(Severity::Unknown, false, true)), [false; 4]);
    }

    #[test]
    fn a_crate_nobody_maintains_has_no_flaw_and_an_unsound_one_does() {
        let of = |kinds: &[Option<&str>]| {
            let affected: Vec<Value> = kinds
                .iter()
                .map(|k| json!({ "database_specific": { "informational": k } }))
                .collect();
            informational(&json!({ "affected": affected }))
        };
        assert!(of(&[Some("unmaintained")]) && of(&[Some("notice"), Some("unmaintained")]));
        assert!(!of(&[Some("unsound")]) && !of(&[None]) && !of(&[]));
        assert!(!of(&[Some("unmaintained"), None]));
    }

    #[test]
    fn the_kinds_of_packages_osv_knows() {
        for purl in [
            "pkg:cargo/time@0.1.43",
            "pkg:npm/%40babel/traverse@7.0.0",
            "pkg:golang/golang.org/x/net@v0.1.0",
            "pkg:apk/alpine/busybox@1.37.0-r18?distro=alpine-3.22.2",
            "pkg:apk/wolfi/openssl@3.0.7-r0",
            "pkg:rpm/redhat/openssl@1.1.1k-6.el8_5",
        ] {
            assert!(covered(purl), "{purl}");
        }
        for purl in [
            "pkg:generic/openssl@1.0.1",
            "pkg:conan/openssl@1.0.1",
            "pkg:cocoapods/AFNetworking@2.5.1",
            "pkg:rpm/fedora/openssl@3.0.7",
            // Its release is not said, or its version.
            "pkg:deb/debian/openssl@1.1.1k-1",
            "pkg:npm/lodash",
            "pkg:npm/%40babel/traverse",
            "pkg:npm/lodash@",
            "lodash",
        ] {
            assert!(!covered(purl), "{purl}");
        }
    }

    #[test]
    fn the_packages_of_a_distribution_by_their_osv_ecosystem() {
        let cases = [
            (
                "pkg:apk/alpine/busybox@1.37.0-r18?distro=alpine-3.22.2",
                ("Alpine:v3.22", "busybox", "1.37.0-r18"),
            ),
            (
                "pkg:deb/debian/libstdc%2B%2B@1%3A2.0%2Bb1?distro=debian-13",
                ("Debian:13", "libstdc++", "1:2.0+b1"),
            ),
            (
                "pkg:deb/ubuntu/openssl@3.0.13-0ubuntu3.1?distro=ubuntu-24.04",
                ("Ubuntu:24.04:LTS", "openssl", "3.0.13-0ubuntu3.1"),
            ),
            (
                "pkg:deb/ubuntu/openssl@3.3.1-2ubuntu2?distro=ubuntu-24.10",
                ("Ubuntu:24.10", "openssl", "3.3.1-2ubuntu2"),
            ),
        ];
        for (purl, (ecosystem, name, version)) in cases {
            assert_eq!(
                distro_package(purl),
                Some((ecosystem.into(), name.into(), version.into())),
                "{purl}"
            );
        }
        assert_eq!(distro_package("pkg:cargo/serde@1.0.0"), None);
        // The fixed version of the branch of the image, not of another one.
        let record = json!({ "affected": [
            { "package": { "name": "busybox", "ecosystem": "Alpine:v3.21" },
              "ranges": [{ "events": [{ "introduced": "0" }, { "fixed": "1.37.0-r14" }] }] },
            { "package": { "name": "busybox", "ecosystem": "Alpine:v3.22" },
              "ranges": [{ "events": [{ "introduced": "0" }, { "fixed": "1.37.0-r20" }] }] },
        ]});
        assert_eq!(
            Subject::of("pkg:apk/alpine/busybox@1.37.0-r18?distro=alpine-3.22.2").fixed(&record),
            Some(vec!["1.37.0-r20".to_owned()])
        );
    }
}
