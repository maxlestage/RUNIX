//! The security policies, changed while the server runs: those a release needs to be
//! published (an SBOM, no known vulnerability at or above a level, no leaked credential,
//! signed artifacts), the jobs of forks only in a container, the badges public. The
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    pub(crate) require_sbom: bool,
    pub(crate) block_vulnerabilities: Option<Severity>,
    pub(crate) block_leaks: bool,
    pub(crate) require_signed_artifacts: bool,
    pub(crate) isolate_forks: bool,
    pub(crate) public_badges: bool,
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
            _ => return Err(format!("no policy named {name}")),
        }
        Ok(())
    }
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
        *now = rules;
    }
    let changed = named
        .iter()
        .map(|(name, value)| match value {
            Value::String(s) => format!("{name}={s}"),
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
    }
}
