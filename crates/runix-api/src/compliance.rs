//! The decision of compliance of a pull request's pipeline: the release policies of the
//! server (`--require-sbom`, `--block-vulnerabilities`, `--block-leaks`,
//! `--require-signed-artifacts`, the licences, `--min-tests`, `--min-coverage`) applied
//! to everything it kept, as if a release were made of it, and the security report that
//! goes with them: its SBOM and the known vulnerabilities of its packages.

use std::fmt::Write;

use runix_security::Component;
use runix_security::vulns::{Finding, Severity};

use crate::Pipeline;
use crate::policies::Rules;

/// The licences of an SBOM's packages that the policy refuses, each with why.
pub(crate) fn licenses_refused(
    policy: &runix_security::licenses::Policy,
    sbom: &str,
    packages: &[Component],
) -> Vec<String> {
    let declared = runix_security::sbom_licenses(sbom);
    packages
        .iter()
        .filter_map(|c| {
            let licensed = runix_security::licenses::Licensed {
                purl: c.purl.clone(),
                name: c.name.clone(),
                version: c.version.clone(),
                license: declared.get(&c.purl).cloned(),
                from: "not in the SBOM".into(),
            };
            runix_security::licenses::refused(policy, &licensed)
                .map(|why| format!("{} ({why})", c.purl))
        })
        .collect()
}

/// The findings at or above the level that blocks.
pub(crate) fn blocking(findings: &[Finding], level: Severity) -> Vec<String> {
    findings
        .iter()
        .filter(|f| f.severity >= level)
        .map(|f| format!("{} {} ({})", f.severity.name(), f.ids[0], f.purl))
        .collect()
}

/// The first `shown` of a list, and how many more.
pub(crate) fn first(list: &[String], shown: usize) -> String {
    let more = list.len().saturating_sub(shown);
    format!(
        "{}{}",
        list[..list.len().min(shown)].join(", "),
        if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        }
    )
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What the decision needs of a pipeline, taken while the state is held; what reads
/// files and asks OSV runs after, outside of it.
pub(crate) struct Check {
    rules: Rules,
    osv: String,
    store: runix_artifacts::Store,
    passed: u64,
    coverage: Option<(u64, u64)>,
    leaked: Vec<String>,
    unsigned: Vec<String>,
    /// The JSON files of its artifacts (`artifact/path`, SHA-256): its SBOM is the
    /// first that is one.
    candidates: Vec<(String, String)>,
}

impl Rules {
    /// Some release policy is set.
    fn any_release_policy(&self) -> bool {
        self.require_sbom
            || self.block_vulnerabilities.is_some()
            || self.block_leaks
            || self.require_signed_artifacts
            || !self.licenses.is_empty()
            || self.min_tests.is_some()
            || self.min_coverage.is_some()
    }

    fn needs_sbom(&self) -> bool {
        self.require_sbom || self.block_vulnerabilities.is_some() || !self.licenses.is_empty()
    }
}

/// What to check of a pipeline; none when the server has no release policy.
pub(crate) fn gather(server: &crate::Server, pipeline: &Pipeline) -> Option<Check> {
    let rules = server.rules();
    if !rules.any_release_policy() {
        return None;
    }
    let mut passed = 0;
    let mut coverage: Option<(u64, u64)> = None;
    let mut leaked = Vec::new();
    let mut unsigned = Vec::new();
    let mut candidates = Vec::new();
    for (job, planned) in pipeline.jobs.iter().zip(&pipeline.plan.jobs) {
        passed += job
            .tests
            .iter()
            .filter(|t| t.outcome == runix_tests::Outcome::Passed)
            .count() as u64;
        if let Some(c) = &job.coverage {
            let (covered, lines) = coverage.unwrap_or((0, 0));
            coverage = Some((covered + c.covered, lines + c.lines));
        }
        for artifact in &job.artifacts {
            leaked.extend(
                artifact
                    .leaks
                    .iter()
                    .map(|l| format!("{}/{l}", artifact.name)),
            );
            if rules.require_signed_artifacts
                && let Some(why) = crate::artifacts::unsigned(
                    server,
                    &pipeline.source,
                    pipeline.id,
                    &planned.id,
                    artifact,
                )
            {
                unsigned.push(why);
            }
            candidates.extend(
                artifact
                    .files
                    .iter()
                    .filter(|f| f.path.ends_with(".json") && f.size <= 64 << 20)
                    .map(|f| (format!("{}/{}", artifact.name, f.path), f.sha256.clone())),
            );
        }
    }
    Some(Check {
        osv: server.config.policy.osv.clone(),
        store: server.store.clone(),
        rules,
        passed,
        coverage,
        leaked,
        unsigned,
        candidates,
    })
}

impl Check {
    /// The part of the comment: the decision, why, and the security report. It may ask
    /// OSV, so it runs where waiting is fine.
    pub(crate) fn run(self) -> String {
        let rules = &self.rules;
        let mut refusals: Vec<String> = self.unsigned.clone();
        if rules.block_leaks && !self.leaked.is_empty() {
            refusals.push(format!(
                "credentials in its files: {}",
                first(&self.leaked, 10)
            ));
        }
        if let Some(least) = rules.min_tests
            && self.passed < least
        {
            refusals.push(format!(
                "{} passed, {least} required (`tests:` steps)",
                plural(self.passed as usize, "test", "tests")
            ));
        }
        if let Some(least) = rules.min_coverage {
            match self.coverage {
                None => refusals.push(format!(
                    "no coverage report (a `coverage:` step), {least} % of the lines required"
                )),
                Some((covered, lines)) => {
                    let percent = runix_tests::coverage::Coverage {
                        covered,
                        lines,
                        files: Vec::new(),
                    }
                    .percent();
                    if percent < f64::from(least) {
                        refusals.push(format!(
                            "{percent:.1} % of its lines covered ({covered} of {lines}), {least} % required"
                        ));
                    }
                }
            }
        }
        // Its SBOM: the first JSON file of its artifacts that is one.
        let sbom = self.candidates.iter().find_map(|(file, sha256)| {
            let path = self.store.checked(sha256).ok()?;
            let text = std::fs::read_to_string(path).ok()?;
            let (format, packages) = runix_security::read_sbom(&text)?;
            Some((file.clone(), format, text, packages))
        });
        let mut report: Vec<String> = Vec::new();
        match &sbom {
            None if rules.needs_sbom() => refusals.push(
                "no SBOM among its artifacts (CycloneDX or SPDX, in JSON: `runix sbom`)".into(),
            ),
            None => {}
            Some((file, format, text, packages)) => {
                let format = match *format {
                    "cyclonedx" => "CycloneDX",
                    "spdx" => "SPDX",
                    other => other,
                };
                report.push(format!(
                    "SBOM `{file}` ({format}, {})",
                    plural(packages.len(), "package", "packages")
                ));
                if !rules.licenses.is_empty() {
                    let refused = licenses_refused(&rules.licenses, text, packages);
                    if !refused.is_empty() {
                        refusals.push(format!(
                            "{} whose licence is not allowed: {}",
                            plural(refused.len(), "package", "packages"),
                            first(&refused, 10)
                        ));
                    }
                }
                if let Some(level) = rules.block_vulnerabilities {
                    match runix_security::vulns::scan(&self.osv, packages) {
                        Err(e) => {
                            refusals.push(format!("its vulnerabilities cannot be checked ({e})"))
                        }
                        Ok(findings) => {
                            report.push(vulnerabilities(&findings));
                            let blocking = blocking(&findings, level);
                            if !blocking.is_empty() {
                                refusals.push(format!(
                                    "{} at or above {}: {}",
                                    plural(
                                        blocking.len(),
                                        "known vulnerability",
                                        "known vulnerabilities"
                                    ),
                                    level.name(),
                                    first(&blocking, 10)
                                ));
                            }
                        }
                    }
                }
            }
        }
        let mut out = String::new();
        if refusals.is_empty() {
            out.push_str(
                "\n**Compliance**: a release of this pipeline would be published (the release policies of the server).\n",
            );
        } else {
            out.push_str(
                "\n**Compliance**: a release of this pipeline would be refused (the release policies of the server):\n\n",
            );
            for why in &refusals {
                let _ = writeln!(out, "- {why}");
            }
        }
        if !report.is_empty() {
            let _ = writeln!(out, "\n**Security**: {}.", report.join("; "));
        }
        out
    }
}

/// The known vulnerabilities, counted by severity, the most serious first.
fn vulnerabilities(findings: &[Finding]) -> String {
    if findings.is_empty() {
        return "no known vulnerability (OSV)".into();
    }
    let mut counts: Vec<String> = Vec::new();
    for level in [
        Severity::Critical,
        Severity::High,
        Severity::Medium,
        Severity::Low,
        Severity::Unknown,
    ] {
        let n = findings.iter().filter(|f| f.severity == level).count();
        if n > 0 {
            counts.push(format!("{n} {}", level.name()));
        }
    }
    format!(
        "{} (OSV): {}",
        plural(
            findings.len(),
            "known vulnerability",
            "known vulnerabilities"
        ),
        counts.join(", ")
    )
}
