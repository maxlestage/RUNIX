//! The security policies, changed while the server runs: those a release needs to be
//! published (an SBOM, no known vulnerability at or above a level, no leaked credential,
//! signed artifacts, the licences of its packages allowed, enough tests passed and lines
//! covered), the jobs of forks only in a container, the badges public. The
//! server starts with those of its options; a policy changed is kept in PostgreSQL and
//! wins over them at the next start. Every change goes into the audit trail, with what
//! changed.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{Policies, SetPolicies};
use runix_security::vulns::Severity;
use serde_json::Value;

use crate::{Policy, Shared, refuse};

/// The policies that change while the server runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    pub(crate) require_sbom: bool,
    pub(crate) block_vulnerabilities: Option<Severity>,
    pub(crate) block_leaks: bool,
    pub(crate) require_signed_artifacts: bool,
    pub(crate) isolate_forks: bool,
    pub(crate) public_badges: bool,
    pub(crate) licenses: runix_security::licenses::Policy,
    pub(crate) min_tests: Option<u64>,
    pub(crate) min_coverage: Option<u8>,
}

impl Rules {
    /// Those the server starts with.
    pub(crate) fn of(policy: &Policy) -> Rules {
        Rules {
            require_sbom: policy.require_sbom,
            block_vulnerabilities: policy.block_vulnerabilities,
            block_leaks: policy.block_leaks,
            require_signed_artifacts: policy.require_signed_artifacts,
            isolate_forks: policy.isolate_forks,
            public_badges: policy.public_badges,
            licenses: policy.licenses.clone(),
            min_tests: policy.min_tests,
            min_coverage: policy.min_coverage,
        }
    }

    fn view(&self) -> Policies {
        Policies {
            require_sbom: self.require_sbom,
            block_vulnerabilities: self.block_vulnerabilities.map(|s| s.name().to_owned()),
            block_leaks: self.block_leaks,
            require_signed_artifacts: self.require_signed_artifacts,
            isolate_forks: self.isolate_forks,
            public_badges: self.public_badges,
            allow_licenses: self.licenses.allow.clone(),
            deny_licenses: self.licenses.deny.clone(),
            min_tests: self.min_tests,
            min_coverage: self.min_coverage,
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
            _ => return Err(format!("no policy named {name}")),
        }
        Ok(())
    }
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
        ("block_leaks", set.block_leaks.map(Value::from)),
        (
            "require_signed_artifacts",
            set.require_signed_artifacts.map(Value::from),
        ),
        ("isolate_forks", set.isolate_forks.map(Value::from)),
        ("public_badges", set.public_badges.map(Value::from)),
        ("allow_licenses", set.allow_licenses.map(Value::from)),
        ("deny_licenses", set.deny_licenses.map(Value::from)),
        ("min_tests", set.min_tests.map(Value::from)),
        ("min_coverage", set.min_coverage.map(Value::from)),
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
    if let Some(db) = &server.db {
        for (name, value) in &named {
            if let Err(e) = db.save_policy(name, value).await {
                return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
            }
        }
    }
    if let Ok(mut now) = server.rules.write() {
        *now = rules.clone();
    }
    let changed = named
        .iter()
        .map(|(name, value)| match value {
            Value::String(s) => format!("{name}={s}"),
            Value::Array(ids) if ids.is_empty() => format!("{name}=none"),
            Value::Array(ids) => format!(
                "{name}={}",
                ids.iter()
                    .filter_map(Value::as_str)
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
        assert_eq!((rules.min_tests, rules.min_coverage), (None, None));
    }
}
