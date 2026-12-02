//! Code coverage, from the reports the usual tools write: LCOV (cargo-llvm-cov, grcov,
//! Istanbul/Jest, c8, gcov via lcov) and Cobertura XML (coverage.py, cargo-llvm-cov,
//! Istanbul, JaCoCo converted). Lines: how many can run, how many ran.

use std::collections::BTreeMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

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
}

impl Coverage {
    /// The share of lines that ran, in percent.
    pub fn percent(&self) -> f64 {
        if self.lines == 0 {
            100.0
        } else {
            self.covered as f64 * 100.0 / self.lines as f64
        }
    }

    /// Adds another report (several reports of one job, or one file seen twice: the
    /// lines of a file are counted once, the best seen).
    pub fn merge(&mut self, other: Coverage) {
        let mut files: BTreeMap<String, (u64, u64)> =
            self.files.drain(..).map(|(p, c, l)| (p, (c, l))).collect();
        for (path, covered, lines) in other.files {
            let entry = files.entry(path).or_insert((0, 0));
            if covered > entry.0 || lines > entry.1 {
                *entry = (covered.max(entry.0), lines.max(entry.1));
            }
        }
        self.files = files.into_iter().map(|(p, (c, l))| (p, c, l)).collect();
        self.covered = self.files.iter().map(|f| f.1).sum();
        self.lines = self.files.iter().map(|f| f.2).sum();
    }
}

/// An LCOV report: `SF:` a file, `DA:line,hits` its lines (or `LF`/`LH` totals).
pub fn parse_lcov(text: &str) -> Result<Coverage, String> {
    let mut files = Vec::new();
    let (mut file, mut found, mut hit, mut da_lines, mut da_hit) =
        (None::<String>, None::<u64>, None::<u64>, 0u64, 0u64);
    for line in text.lines() {
        let line = line.trim();
        if let Some(path) = line.strip_prefix("SF:") {
            file = Some(path.to_owned());
            (found, hit, da_lines, da_hit) = (None, None, 0, 0);
        } else if let Some(da) = line.strip_prefix("DA:") {
            da_lines += 1;
            let hits: u64 = da
                .split(',')
                .nth(1)
                .and_then(|h| h.trim().parse().ok())
                .ok_or_else(|| format!("LCOV: `{line}` is not a line"))?;
            if hits > 0 {
                da_hit += 1;
            }
        } else if let Some(n) = line.strip_prefix("LF:") {
            found = n.trim().parse().ok();
        } else if let Some(n) = line.strip_prefix("LH:") {
            hit = n.trim().parse().ok();
        } else if line == "end_of_record" {
            let path = file.take().ok_or("LCOV: end_of_record without SF:")?;
            let lines = found.unwrap_or(da_lines);
            let covered = hit.unwrap_or(da_hit).min(lines);
            files.push((path, covered, lines));
        }
    }
    if files.is_empty() {
        return Err("LCOV: no file (SF: … end_of_record)".into());
    }
    let mut coverage = Coverage::default();
    coverage.merge(Coverage {
        covered: 0,
        lines: 0,
        files,
    });
    Ok(coverage)
}

/// A Cobertura report: each `<class filename>` and its `<line hits>`.
pub fn parse_cobertura(xml: &str) -> Result<Coverage, String> {
    let mut reader = Reader::from_str(xml);
    let mut files: BTreeMap<String, BTreeMap<u64, bool>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut root = false;
    loop {
        let event = reader.read_event().map_err(|e| format!("Cobertura: {e}"))?;
        let (element, closing) = match &event {
            Event::Start(e) => (Some(e.clone()), false),
            Event::Empty(e) => (Some(e.clone()), true),
            Event::End(e) => {
                if e.name().as_ref() == "class" {
                    current = None;
                }
                (None, false)
            }
            Event::Eof => break,
            _ => (None, false),
        };
        let Some(e) = element else { continue };
        let attribute = |name: &str| -> Option<String> {
            e.attributes()
                .flatten()
                .find(|a| a.key.as_ref() == name)
                .and_then(|a| {
                    a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .ok()
                        .map(|v| v.into_owned())
                })
        };
        match e.name().as_ref() {
            "coverage" => root = true,
            "class" => {
                current = attribute("filename");
                if closing {
                    current = None;
                }
            }
            "line" => {
                if let (Some(file), Some(number), Some(hits)) =
                    (&current, attribute("number"), attribute("hits"))
                {
                    let number: u64 = number.parse().map_err(|_| "Cobertura: a line number")?;
                    let ran = hits.parse::<u64>().map(|h| h > 0).unwrap_or(false);
                    let seen = files
                        .entry(file.clone())
                        .or_default()
                        .entry(number)
                        .or_insert(false);
                    *seen |= ran;
                }
            }
            _ => {}
        }
    }
    if !root {
        return Err("Cobertura: no <coverage> element".into());
    }
    let files: Vec<(String, u64, u64)> = files
        .into_iter()
        .map(|(path, lines)| {
            let covered = lines.values().filter(|r| **r).count() as u64;
            (path, covered, lines.len() as u64)
        })
        .collect();
    let mut coverage = Coverage::default();
    coverage.merge(Coverage {
        covered: 0,
        lines: 0,
        files,
    });
    Ok(coverage)
}

/// A report in either format, told by its content.
pub fn parse(text: &str) -> Result<Coverage, String> {
    let start = text.trim_start();
    if start.starts_with('<') {
        parse_cobertura(text)
    } else {
        parse_lcov(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn cobertura_reports() {
        // As coverage.py writes it; the same file in two classes counts once.
        let xml = r#"<?xml version="1.0" ?>
<coverage line-rate="0.75" version="7.6">
  <packages><package name="app"><classes>
    <class name="a" filename="app/a.py"><lines>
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

    #[test]
    fn merged_reports() {
        let mut a = parse("SF:x\nDA:1,1\nDA:2,0\nend_of_record\n").unwrap();
        a.merge(parse("SF:y\nDA:1,1\nend_of_record\n").unwrap());
        assert_eq!((a.covered, a.lines), (2, 3));
    }
}
