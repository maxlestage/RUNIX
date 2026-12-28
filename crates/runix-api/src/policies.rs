//! The security policies, changed while the server runs: those a release needs to be
//! published (an SBOM, no known vulnerability at or above a level, no leaked credential,
//! signed artifacts, the licences of its packages allowed, enough tests passed and lines
//! covered), the runners that comply, the jobs kept off the network, the jobs of forks only in a container, the pipelines of forks waiting for an approval, the badges public. The
//! server starts with those of its options; a policy changed is kept in PostgreSQL and
//! wins over them at the next start. Every change goes into the audit trail, with what
//! changed.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{Checked, Exception, Flaw, Policies, SetPolicies};
use runix_security::vulns::{self, Severity};
use serde_json::Value;

use crate::{Policy, Shared, refuse};

/// The policies that change while the server runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    pub(crate) require_sbom: bool,
    pub(crate) block_vulnerabilities: Option<Severity>,
    pub(crate) block_findings: Option<runix_tests::sarif::Severity>,
    pub(crate) block_leaks: bool,
    pub(crate) require_signed_artifacts: bool,
    pub(crate) isolate_forks: bool,
    pub(crate) approve_forks: bool,
    pub(crate) public_badges: bool,
    pub(crate) licenses: runix_security::licenses::Policy,
    pub(crate) min_tests: Option<u64>,
    pub(crate) min_coverage: Option<u8>,
    pub(crate) runner_capabilities: Vec<String>,
    pub(crate) min_agent_version: Option<String>,
    pub(crate) offline_jobs: Vec<String>,
    pub(crate) exceptions: Vec<Exception>,
}

impl Rules {
    /// Those the server starts with.
    pub(crate) fn of(policy: &Policy) -> Rules {
        Rules {
            require_sbom: policy.require_sbom,
            block_vulnerabilities: policy.block_vulnerabilities,
            block_findings: policy.block_findings,
            block_leaks: policy.block_leaks,
            require_signed_artifacts: policy.require_signed_artifacts,
            isolate_forks: policy.isolate_forks,
            approve_forks: policy.approve_forks,
            public_badges: policy.public_badges,
            licenses: policy.licenses.clone(),
            min_tests: policy.min_tests,
            min_coverage: policy.min_coverage,
            runner_capabilities: policy.runner_capabilities.clone(),
            min_agent_version: policy.min_agent_version.clone(),
            offline_jobs: policy.offline_jobs.clone(),
            exceptions: Vec::new(),
        }
    }

    pub(crate) fn refusing(&self) -> Refusing {
        Refusing {
            level: self.block_vulnerabilities,
            exceptions: self.exceptions.clone(),
        }
    }

    fn view(&self) -> Policies {
        Policies {
            require_sbom: self.require_sbom,
            block_vulnerabilities: self.block_vulnerabilities.map(|s| s.name().to_owned()),
            block_findings: self.block_findings.map(|s| s.name().to_owned()),
            block_leaks: self.block_leaks,
            require_signed_artifacts: self.require_signed_artifacts,
            isolate_forks: self.isolate_forks,
            approve_forks: self.approve_forks,
            public_badges: self.public_badges,
            allow_licenses: self.licenses.allow.clone(),
            deny_licenses: self.licenses.deny.clone(),
            min_tests: self.min_tests,
            min_coverage: self.min_coverage,
            runner_capabilities: self.runner_capabilities.clone(),
            min_agent_version: self.min_agent_version.clone(),
            offline_jobs: self.offline_jobs.clone(),
            exceptions: self.exceptions.clone(),
        }
    }

    /// The policy `name` set to `value`, as it is kept.
    pub(crate) fn apply(&mut self, name: &str, value: &Value) -> Result<(), String> {
        let flag = || {
            value
                .as_bool()
                .ok_or_else(|| format!("{name}: true or false"))
        };
        match name {
            "require_sbom" => self.require_sbom = flag()?,
            "block_leaks" => self.block_leaks = flag()?,
            "require_signed_artifacts" => self.require_signed_artifacts = flag()?,
            "isolate_forks" => self.isolate_forks = flag()?,
            "approve_forks" => self.approve_forks = flag()?,
            "public_badges" => self.public_badges = flag()?,
            "block_vulnerabilities" => {
                self.block_vulnerabilities = match value {
                    Value::Null => None,
                    Value::String(level) if level == "off" => None,
                    Value::String(level) => Some(
                        Severity::parse(level)
                            .filter(|s| *s > Severity::Unknown)
                            .ok_or_else(|| {
                                format!(
                                    "block_vulnerabilities: `{level}` is not critical, high, medium, low or off"
                                )
                            })?,
                    ),
                    _ => return Err("block_vulnerabilities: a level, or off".into()),
                }
            }
            "block_findings" => {
                self.block_findings = match value.as_str() {
                    None if value.is_null() => None,
                    Some("off") => None,
                    level => Some(
                        level
                            .and_then(runix_tests::sarif::Severity::parse)
                            .ok_or_else(|| {
                                format!("{name}: {value} is not critical, high, medium, low or off")
                            })?,
                    ),
                }
            }
            "allow_licenses" => self.licenses.allow = ids(name, value)?,
            "deny_licenses" => self.licenses.deny = ids(name, value)?,
            // 0, or off: none.
            "min_tests" => {
                self.min_tests = match value {
                    Value::Null => None,
                    Value::String(off) if off == "off" => None,
                    _ => Some(
                        value
                            .as_u64()
                            .ok_or_else(|| format!("{name}: a number of tests, or off"))?,
                    )
                    .filter(|n| *n > 0),
                }
            }
            "runner_capabilities" => {
                let Value::Array(items) = value else {
                    return Err(format!("{name}: a list of capabilities"));
                };
                let mut names: Vec<String> = Vec::new();
                for item in items {
                    let capability = item
                        .as_str()
                        .map(|c| c.trim().to_owned())
                        .filter(|c| {
                            !c.is_empty()
                                && c.chars()
                                    .all(|ch| ch.is_ascii_alphanumeric() || "-_.".contains(ch))
                        })
                        .ok_or_else(|| {
                            format!("{name}: `{item}` is not the name of a capability (docker, git…)")
                        })?;
                    if !names.contains(&capability) {
                        names.push(capability);
                    }
                }
                self.runner_capabilities = names;
            }
            "offline_jobs" => {
                let Value::Array(items) = value else {
                    return Err(format!("{name}: a list of patterns of job ids (test*)"));
                };
                let mut patterns: Vec<String> = Vec::new();
                for item in items {
                    let pattern = item
                        .as_str()
                        .map(|p| p.trim().to_owned())
                        .filter(|p| !p.is_empty())
                        .ok_or_else(|| format!("{name}: `{item}` is not a pattern of job ids"))?;
                    if !patterns.contains(&pattern) {
                        patterns.push(pattern);
                    }
                }
                self.offline_jobs = patterns;
            }
            "min_agent_version" => {
                self.min_agent_version = match value {
                    Value::Null => None,
                    Value::String(off) if off == "off" => None,
                    Value::String(version) if parse_version(version).is_some() => {
                        Some(version.trim().to_owned())
                    }
                    _ => {
                        return Err(format!(
                            "{name}: a version (0.2.0), or off, not {value}"
                        ));
                    }
                }
            }
            "min_coverage" => {
                self.min_coverage = match value {
                    Value::Null => None,
                    Value::String(off) if off == "off" => None,
                    _ => Some(
                        value
                            .as_u64()
                            .and_then(|p| u8::try_from(p).ok())
                            .filter(|p| *p <= 100)
                            .ok_or_else(|| format!("{name}: a percentage, 0 to 100, or off"))?,
                    )
                    .filter(|p| *p > 0),
                }
            }
            "exceptions" => {
                let given: Vec<Exception> = serde_json::from_value(value.clone())
                    .map_err(|_| format!("{name}: a list of {{ id, until, reason }}"))?;
                for (at, e) in given.iter().enumerate() {
                    vulns::Exception::new(&e.id, &e.until)?;
                    if e.reason.trim().is_empty() || e.reason.len() > 500 {
                        return Err(format!(
                            "the exception for {} needs a reason, of 500 characters at most",
                            e.id
                        ));
                    }
                    if given[..at].iter().any(|o| o.id.eq_ignore_ascii_case(&e.id)) {
                        return Err(format!("{} has two exceptions", e.id));
                    }
                }
                self.exceptions = given;
            }
            _ => return Err(format!("no policy named {name}")),
        }
        Ok(())
    }
}

/// What the policy on the known vulnerabilities refuses, as the state holds it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Refusing {
    level: Option<Severity>,
    exceptions: Vec<Exception>,
}

impl Refusing {
    /// A malicious package, that nobody accepted: whatever the level.
    pub(crate) fn malicious<'a>(&self, checked: Option<&'a Checked>) -> Option<&'a Flaw> {
        let mut findings = checked?.findings.iter();
        findings.find(|f| f.malicious && !accepted(&self.exceptions, &f.ids, true))
    }

    pub(crate) fn refuses(&self, flaw: &Flaw) -> bool {
        let severity = Severity::parse(&flaw.severity).unwrap_or(Severity::Unknown);
        self.level
            .is_some_and(|level| vulns::blocks(severity, flaw.malicious, level))
            && !accepted(&self.exceptions, &flaw.ids, flaw.malicious)
    }
}

/// Whether one of `exceptions` accepts, now, a finding of these ids.
pub(crate) fn accepted(exceptions: &[Exception], ids: &[String], malicious: bool) -> bool {
    let now = crate::retention::now();
    exceptions.iter().any(|e| {
        vulns::Exception::new(&e.id, &e.until).is_ok_and(|e| e.accepts(ids, malicious, now))
    })
}

/// Whether `text` matches `pattern`, where `*` stands for any characters (none too).
pub(crate) fn wildcard(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        // No `*`: all of it.
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// `1`, `1.2`, `1.2.3` (a pre-release or build after `-` or `+` is left out): the
/// numbers, as many as three, the missing ones 0.
pub fn parse_version(text: &str) -> Option<[u64; 3]> {
    let core = text.trim().split(['-', '+']).next()?;
    let mut numbers = [0u64; 3];
    for (at, part) in core.split('.').enumerate() {
        *numbers.get_mut(at)? = part.parse().ok()?;
    }
    Some(numbers)
}

/// Why a runner whose machine is `profile` does not comply with the policies of the
/// runners, if it does not: the capabilities it lacks, its agent too old or of an
/// unknown version.
pub(crate) fn compliance(rules: &Rules, profile: &runix_runner_agent::Profile) -> Option<String> {
    let mut why: Vec<String> = rules
        .runner_capabilities
        .iter()
        .filter(|c| !profile.has(c))
        .map(|c| format!("no {c}"))
        .collect();
    if let Some(least) = &rules.min_agent_version {
        let version = profile
            .capabilities
            .iter()
            .find(|c| c.name == runix_runner_agent::AGENT && c.available)
            .map(|c| c.detail.as_str());
        match version.and_then(|v| parse_version(v).map(|n| (v, n))) {
            None => why.push(format!(
                "its agent does not say its version, and {least} is required"
            )),
            Some((v, n)) if Some(n) < parse_version(least) => {
                why.push(format!("agent {v}, older than {least}"))
            }
            Some(_) => {}
        }
    }
    (!why.is_empty()).then(|| why.join(", "))
}

/// A list of SPDX licence ids (`MIT`, `Apache-2.0`, `LicenseRef-…`), each once.
fn ids(name: &str, value: &Value) -> Result<Vec<String>, String> {
    let Value::Array(items) = value else {
        return Err(format!("{name}: a list of SPDX licence ids"));
    };
    let mut ids: Vec<String> = Vec::new();
    for item in items {
        let id = item
            .as_str()
            .ok_or_else(|| format!("{name}: a list of SPDX licence ids"))?
            .trim();
        match runix_security::licenses::parse(id) {
            Ok(runix_security::licenses::Expr::License(id)) => {
                if !ids.iter().any(|i| i.eq_ignore_ascii_case(&id)) {
                    ids.push(id);
                }
            }
            _ => return Err(format!("{name}: `{id}` is not an SPDX licence id")),
        }
    }
    Ok(ids)
}

/// `GET /api/v1/policies`: the security policies, as they are now.
pub(crate) async fn list(State(server): State<Shared>) -> Response {
    Json(server.rules().view()).into_response()
}

/// `PUT /api/v1/policies`: those it names, changed at once and kept.
pub(crate) async fn set(State(server): State<Shared>, Json(set): Json<SetPolicies>) -> Response {
    let named: Vec<(&str, Value)> = [
        ("require_sbom", set.require_sbom.map(Value::from)),
        (
            "block_vulnerabilities",
            set.block_vulnerabilities
                .map(|l| Value::from(l.trim().to_ascii_lowercase())),
        ),
        (
            "block_findings",
            set.block_findings
                .map(|l| Value::from(l.trim().to_ascii_lowercase())),
        ),
        ("block_leaks", set.block_leaks.map(Value::from)),
        (
            "require_signed_artifacts",
            set.require_signed_artifacts.map(Value::from),
        ),
        ("isolate_forks", set.isolate_forks.map(Value::from)),
        ("approve_forks", set.approve_forks.map(Value::from)),
        ("public_badges", set.public_badges.map(Value::from)),
        ("allow_licenses", set.allow_licenses.map(Value::from)),
        ("deny_licenses", set.deny_licenses.map(Value::from)),
        ("min_tests", set.min_tests.map(Value::from)),
        ("min_coverage", set.min_coverage.map(Value::from)),
        (
            "runner_capabilities",
            set.runner_capabilities.map(Value::from),
        ),
        (
            "min_agent_version",
            set.min_agent_version
                .map(|v| Value::from(v.trim().to_owned())),
        ),
        ("offline_jobs", set.offline_jobs.map(Value::from)),
        (
            "exceptions",
            set.exceptions.map(|list| serde_json::json!(list)),
        ),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|v| (name, v)))
    .collect();
    if named.is_empty() {
        return refuse(
            StatusCode::BAD_REQUEST,
            "no policy named: nothing to change",
        )
        .into_response();
    }
    // All of them, or none.
    let mut rules = server.rules();
    for (name, value) in &named {
        if let Err(e) = rules.apply(name, value) {
            return refuse(StatusCode::BAD_REQUEST, e).into_response();
        }
    }
    if let Some(db) = &server.db
        && let Err(e) = db.save_policies(&named).await
    {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    if let Ok(mut now) = server.rules.write() {
        *now = rules.clone();
    }
    // The runners held to them at once.
    {
        let mut inner = server.inner.lock().await;
        inner.comply(&rules);
        inner.offline_jobs = rules.offline_jobs.clone();
        inner.refusing = rules.refusing();
        crate::notify::notify(&server, &inner);
        server.waits.look();
    }
    let changed = named
        .iter()
        .map(|(name, value)| match value {
            Value::String(s) => format!("{name}={s}"),
            Value::Array(ids) if ids.is_empty() => format!("{name}=none"),
            Value::Array(ids) => format!(
                "{name}={}",
                ids.iter()
                    .filter_map(|v| match (v.as_str(), v["id"].as_str()) {
                        (Some(id), _) => Some(id.to_owned()),
                        (_, Some(id)) => Some(format!(
                            "{id} until {} ({})",
                            v["until"].as_str().unwrap_or_default(),
                            v["reason"].as_str().unwrap_or_default()
                        )),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            other => format!("{name}={other}"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut response = Json(rules.view()).into_response();
    response
        .extensions_mut()
        .insert(crate::guard::Object(format!("policies {changed}")));
    response
}

/// What a policy kept in PostgreSQL is: its value.
pub(crate) fn kept(rules: &mut Rules, kept: Vec<(String, Value)>) {
    for (name, value) in kept {
        if let Err(e) = rules.apply(&name, &value) {
            tracing::warn!("policy {name} kept as {value}: {e} (ignored)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_policy_takes_only_a_value_it_can_hold() {
        let mut rules = Rules::of(&Policy::default());
        rules.apply("require_sbom", &json!(true)).unwrap();
        rules
            .apply("block_vulnerabilities", &json!("high"))
            .unwrap();
        assert_eq!(rules.block_vulnerabilities, Some(Severity::High));
        rules.apply("block_vulnerabilities", &json!("off")).unwrap();
        assert_eq!(rules.block_vulnerabilities, None);
        assert!(rules.apply("require_sbom", &json!("yes")).is_err());
        assert!(
            rules
                .apply("block_vulnerabilities", &json!("severe"))
                .is_err()
        );
        assert!(
            rules
                .apply("block_vulnerabilities", &json!("unknown"))
                .is_err()
        );
        assert!(rules.apply("open_bar", &json!(true)).is_err());
        assert!(rules.require_sbom);
        // Licences: SPDX ids, each once; an empty list clears it.
        rules
            .apply("allow_licenses", &json!(["MIT", " Apache-2.0", "mit"]))
            .unwrap();
        assert_eq!(rules.licenses.allow, ["MIT", "Apache-2.0"]);
        for wrong in [
            json!("MIT"),
            json!(["MIT OR Apache-2.0"]),
            json!(["GPL-2.0-only WITH Classpath-exception-2.0"]),
            json!([""]),
            json!([1]),
        ] {
            assert!(rules.apply("deny_licenses", &wrong).is_err(), "{wrong}");
        }
        assert!(rules.licenses.deny.is_empty());
        rules.apply("allow_licenses", &json!([])).unwrap();
        assert!(rules.licenses.is_empty());
        // Thresholds: 0, or off, for none.
        rules.apply("min_tests", &json!(25)).unwrap();
        rules.apply("min_coverage", &json!(80)).unwrap();
        assert_eq!((rules.min_tests, rules.min_coverage), (Some(25), Some(80)));
        for wrong in [json!(101), json!(-1), json!(79.5), json!("eighty")] {
            assert!(rules.apply("min_coverage", &wrong).is_err(), "{wrong}");
        }
        assert!(rules.apply("min_tests", &json!(-3)).is_err());
        rules.apply("min_tests", &json!(0)).unwrap();
        rules.apply("min_coverage", &json!("off")).unwrap();
        rules.apply("block_findings", &json!("high")).unwrap();
        assert_eq!(rules.view().block_findings.as_deref(), Some("high"));
        for wrong in [json!("severe"), json!(3), json!("unknown")] {
            assert!(rules.apply("block_findings", &wrong).is_err(), "{wrong}");
        }
        rules.apply("block_findings", &json!("off")).unwrap();
        assert_eq!(rules.block_findings, None);
        assert_eq!((rules.min_tests, rules.min_coverage), (None, None));
        // The runners: capabilities by name, a version.
        rules
            .apply("runner_capabilities", &json!(["docker", " git", "docker"]))
            .unwrap();
        assert_eq!(rules.runner_capabilities, ["docker", "git"]);
        assert!(rules.apply("runner_capabilities", &json!(["a b"])).is_err());
        assert!(
            rules
                .apply("runner_capabilities", &json!("docker"))
                .is_err()
        );
        rules.apply("min_agent_version", &json!("0.2")).unwrap();
        for wrong in [json!("two"), json!("1.2.3.4"), json!(2), json!("")] {
            assert!(rules.apply("min_agent_version", &wrong).is_err(), "{wrong}");
        }
        assert_eq!(rules.min_agent_version.as_deref(), Some("0.2"));
    }

    #[test]
    fn a_runner_complies_with_the_capabilities_and_the_version_required() {
        use runix_runner_agent::{AGENT, Capability, Machine, Profile};
        let profile = |capabilities: &[(&str, bool, &str)]| Profile {
            tags: Vec::new(),
            most: Default::default(),
            machine: Machine {
                gpus: 0,
                name: "box".into(),
                platform: "linux".into(),
                execution: "real".into(),
                architecture: "x86_64".into(),
                os_version: String::new(),
                cpus: 1,
                memory: 1,
                disk_free: 1,
            },
            capabilities: capabilities
                .iter()
                .map(|(name, available, detail)| Capability {
                    name: (*name).into(),
                    available: *available,
                    detail: (*detail).into(),
                })
                .collect(),
            simulators: Vec::new(),
            pools: Vec::new(),
        };
        let mut rules = Rules::of(&Policy::default());
        let old = profile(&[(AGENT, true, "0.1.9"), ("docker", false, "not installed")]);
        let new = profile(&[(AGENT, true, "0.10.0-rc.1"), ("docker", true, "27.0")]);
        let unknown = profile(&[("docker", true, "27.0")]);
        assert_eq!(compliance(&rules, &old), None);
        rules
            .apply("runner_capabilities", &json!(["docker"]))
            .unwrap();
        rules.apply("min_agent_version", &json!("0.2.0")).unwrap();
        assert_eq!(
            compliance(&rules, &old).as_deref(),
            Some("no docker, agent 0.1.9, older than 0.2.0")
        );
        assert_eq!(compliance(&rules, &new), None);
        assert_eq!(
            compliance(&rules, &unknown).as_deref(),
            Some("its agent does not say its version, and 0.2.0 is required")
        );
        assert_eq!(parse_version("1.2"), Some([1, 2, 0]));
        assert_eq!(parse_version("1.2.3+build"), Some([1, 2, 3]));
        assert_eq!(parse_version("1.x"), None);
    }

    #[test]
    fn a_pattern_of_job_ids() {
        for (pattern, id) in [
            ("test", "test"),
            ("test*", "test"),
            ("test*", "test-unit"),
            ("*-unit", "test-unit"),
            ("*", "lint"),
            ("t*s*t", "tests-it"),
            ("t*s*t", "tst"),
            ("build (*)", "build (linux, 1.80)"),
        ] {
            assert!(wildcard(pattern, id), "{pattern} {id}");
        }
        for (pattern, id) in [
            ("test", "tests"),
            ("test*", "unit-test"),
            ("*-unit", "unit-tests"),
            ("a*a", "a"),
            ("t*s*t", "ts"),
        ] {
            assert!(!wildcard(pattern, id), "{pattern} {id}");
        }
        let mut rules = Rules::of(&Policy::default());
        rules
            .apply("offline_jobs", &json!(["test*", " lint ", "test*"]))
            .unwrap();
        assert_eq!(rules.offline_jobs, ["test*", "lint"]);
        assert!(rules.apply("offline_jobs", &json!([""])).is_err());
        assert!(rules.apply("offline_jobs", &json!("test*")).is_err());
    }
}
