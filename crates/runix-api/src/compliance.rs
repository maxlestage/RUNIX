//! The decision of compliance of a pull request's pipeline: the release policies of the
//! server (`--require-sbom`, `--block-vulnerabilities`, `--block-leaks`,
//! `--require-signed-artifacts`, the licences, `--min-tests`, `--min-coverage`,
//! `--block-findings`) applied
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

/// The findings a policy that blocks at `level` refuses, in words; none when it refuses
/// none. A malicious package is said for what it is: no level lets it through.
pub(crate) fn refused(findings: &[Finding], level: Severity, shown: usize) -> Option<String> {
    let (malicious, flaws): (Vec<&Finding>, Vec<&Finding>) = findings
        .iter()
        .filter(|f| f.blocks(level))
        .partition(|f| f.malicious);
    let list = |of: &[&Finding]| {
        let named: Vec<String> = of
            .iter()
            .map(|f| format!("{} {} ({})", f.rating(), f.id(), f.purl))
            .collect();
        first(&named, shown)
    };
    let mut said = Vec::new();
    if !malicious.is_empty() {
        said.push(format!(
            "{}: {}",
            plural(malicious.len(), "malicious package", "malicious packages"),
            list(&malicious)
        ));
    }
    if !flaws.is_empty() {
        said.push(format!(
            "{} at or above {}: {}",
            plural(flaws.len(), "known vulnerability", "known vulnerabilities"),
            level.name(),
            list(&flaws)
        ));
    }
    (!said.is_empty()).then(|| said.join("; "))
}

/// Why a policy that blocks at `level` refuses what the analyses of a pipeline found; or
/// that there was none.
pub(crate) fn analysis_refused(
    findings: Option<&runix_tests::sarif::Findings>,
    level: runix_tests::sarif::Severity,
) -> Option<String> {
    let Some(findings) = findings else {
        return Some("no analysis of its code (a `sarif:` step), and one is required".into());
    };
    let count = findings.at_least(level);
    if count == 0 {
        return None;
    }
    let named: Vec<String> = (findings.list.iter())
        .take_while(|f| f.severity >= level)
        .map(|f| match f.place() {
            Some(place) => format!("{} {} ({place})", f.severity.name(), f.rule),
            None => format!("{} {}", f.severity.name(), f.rule),
        })
        .collect();
    let more = count - named.len().min(5) as u64;
    Some(format!(
        "{} in its code at or above {}: {}{}",
        plural(count as usize, "finding", "findings"),
        level.name(),
        named[..named.len().min(5)].join(", "),
        if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        }
    ))
}

/// What the analyses of all the jobs of a pipeline found; none when none ran.
pub(crate) fn analysed(pipeline: &Pipeline) -> Option<runix_tests::sarif::Findings> {
    let mut all: Option<runix_tests::sarif::Findings> = None;
    for findings in pipeline.jobs.iter().filter_map(|j| j.findings.as_ref()) {
        match &mut all {
            Some(all) => all.merge(findings.clone()),
            None => all = Some(findings.clone()),
        }
    }
    all
}

/// What the tests of a pipeline let through, all its jobs together; none when none of them
/// tried them with mutants.
pub(crate) fn mutants(pipeline: &Pipeline) -> Option<runix_tests::mutants::Mutants> {
    let mut all: Option<runix_tests::mutants::Mutants> = None;
    for mutants in pipeline.jobs.iter().filter_map(|j| j.mutants.as_ref()) {
        match all.as_mut() {
            Some(all) => all.merge(mutants.clone()),
            None => all = Some(mutants.clone()),
        }
    }
    all
}

/// The findings nobody accepted.
pub(crate) fn left(rules: &Rules, mut findings: Vec<Finding>) -> Vec<Finding> {
    findings.retain(|f| !crate::policies::accepted(&rules.exceptions, &f.ids, f.malicious));
    findings
}

/// An SBOM that names nothing satisfies no policy: a tool run where there was nothing to
/// read writes the same.
pub(crate) const SAYS_NOTHING: &str =
    "lists no package, and does not say which lockfiles it was made from (`runix sbom` does)";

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
    findings: Option<runix_tests::sarif::Findings>,
    leaked: Vec<String>,
    unsigned: Vec<String>,
    /// The JSON files of its artifacts (`artifact/path`, SHA-256): its SBOMs are those
    /// that are one.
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
            || self.block_findings.is_some()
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
        findings: analysed(pipeline),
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
        if let Some(level) = rules.block_findings {
            refusals.extend(analysis_refused(self.findings.as_ref(), level));
        }
        // Its SBOMs: the JSON files of its artifacts that are one, all of them.
        let sboms: Vec<(&String, String, runix_security::Sbom)> = self
            .candidates
            .iter()
            .filter_map(|(file, sha256)| {
                let path = self.store.checked(sha256).ok()?;
                let text = std::fs::read_to_string(path).ok()?;
                let sbom = runix_security::read_sbom(&text)?;
                Some((file, text, sbom))
            })
            .collect();
        let mut report: Vec<String> = Vec::new();
        if sboms.is_empty() && rules.needs_sbom() {
            refusals.push(
                "no SBOM among its artifacts (CycloneDX or SPDX, in JSON: `runix sbom`)".into(),
            );
        }
        for (file, text, sbom) in &sboms {
            report.push(format!(
                "SBOM `{file}` ({}, {})",
                format_name(sbom.format),
                plural(sbom.packages.len(), "package", "packages")
            ));
            if rules.needs_sbom() && sbom.says_nothing() {
                refusals.push(format!("its SBOM `{file}` {SAYS_NOTHING}"));
            }
            if !rules.licenses.is_empty() {
                let refused = licenses_refused(&rules.licenses, text, &sbom.packages);
                if !refused.is_empty() {
                    refusals.push(format!(
                        "{} whose licence is not allowed: {}",
                        plural(refused.len(), "package", "packages"),
                        first(&refused, 10)
                    ));
                }
            }
        }
        if let Some(level) = rules.block_vulnerabilities
            && !sboms.is_empty()
        {
            let (packages, unidentified) = all_packages(sboms.into_iter().map(|(_, _, s)| s));
            match runix_security::vulns::scan(&self.osv, &packages) {
                Err(e) => refusals.push(format!("its vulnerabilities cannot be checked ({e})")),
                Ok(scan) => {
                    report.push(vulnerabilities(
                        &scan.findings,
                        scan.uncovered.len() + unidentified,
                    ));
                    let left = left(rules, scan.findings);
                    refusals.extend(refused(&left, level, 10));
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

fn format_name(format: &str) -> &str {
    match format {
        "cyclonedx" => "CycloneDX",
        "spdx" => "SPDX",
        other => other,
    }
}

/// The packages of several SBOMs, each once, and how many of what they list nothing can
/// be asked about.
pub(crate) fn all_packages(
    sboms: impl Iterator<Item = runix_security::Sbom>,
) -> (Vec<Component>, usize) {
    let mut packages = Vec::new();
    let mut unidentified = Vec::new();
    for sbom in sboms {
        packages.extend(sbom.packages);
        unidentified.extend(sbom.unidentified);
    }
    packages.sort();
    packages.dedup_by(|a, b| a.purl == b.purl);
    unidentified.sort();
    unidentified.dedup();
    (packages, unidentified.len())
}

/// The known vulnerabilities, counted by severity, the most serious first, and how many
/// packages OSV was not or could not be asked about.
fn vulnerabilities(findings: &[Finding], uncovered: usize) -> String {
    let uncovered = match uncovered {
        0 => String::new(),
        n => format!(
            "; {} not covered by OSV, whose flaws are not known",
            plural(n, "package", "packages")
        ),
    };
    let (malicious, findings): (Vec<&Finding>, Vec<&Finding>) =
        findings.iter().partition(|f| f.malicious);
    if findings.is_empty() && malicious.is_empty() {
        return format!("no known vulnerability (OSV){uncovered}");
    }
    let mut counts: Vec<String> = Vec::new();
    if !malicious.is_empty() {
        counts.push(plural(
            malicious.len(),
            "malicious package",
            "malicious packages",
        ));
    }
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
        "{} (OSV): {}{uncovered}",
        plural(
            findings.len(),
            "known vulnerability",
            "known vulnerabilities"
        ),
        counts.join(", ")
    )
}
