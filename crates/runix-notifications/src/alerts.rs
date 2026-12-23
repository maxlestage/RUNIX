//! The alerts of a server, as its `notify.yml` sets them:
//!
//! ```yaml
//! alerts:
//!   every: 30s            # how often the server looks (the default)
//!   for: 1m               # there for that long before it is told, gone for as long
//!                         # before it is over (the default)
//!   ignore: [lab-faults]  # rules RUNIX has built in, not wanted here
//!   rules:                # rules of one's own, on what the server measures
//!     - name: queue-slow
//!       metric: runix_queue_oldest_wait_seconds
//!       above: 600
//!       for: 5m
//!       severity: critical
//!       summary: the jobs wait too long
//!     - name: hooks-refused
//!       metric: runix_webhook_deliveries_total
//!       labels: { status: "401" }
//!       rises: 10         # by more than 10
//!       within: 10m
//! ```
//!
//! A rule looks at every series of its metric that has its labels, each on its own.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

/// The severities, the worst first.
pub const SEVERITIES: [&str; 3] = ["critical", "warning", "info"];

/// When and on what the server raises an alert.
#[derive(Clone, Debug, PartialEq)]
pub struct Alerts {
    /// How often it looks.
    pub every: Duration,
    /// How long an alert is there before it is raised, and gone before it is over, when
    /// its rule does not say.
    pub hold: Duration,
    /// The built-in rules not wanted, by name.
    pub ignore: Vec<String>,
    pub rules: Vec<Rule>,
}

impl Default for Alerts {
    fn default() -> Self {
        Alerts {
            every: Duration::from_secs(30),
            hold: Duration::from_secs(60),
            ignore: Vec::new(),
            rules: Vec::new(),
        }
    }
}

/// A rule on a metric of the server.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub name: String,
    /// As `/metrics` names it.
    pub metric: String,
    /// The labels a series must have.
    pub labels: BTreeMap<String, String>,
    pub limit: Limit,
    pub hold: Option<Duration>,
    pub severity: String,
    /// What to say of it, before the values.
    pub summary: Option<String>,
}

/// What is wrong.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limit {
    Above(f64),
    Below(f64),
    /// It went up by more than that, within a time.
    Rises(f64, Duration),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Written {
    #[serde(default)]
    every: Option<String>,
    #[serde(default, rename = "for")]
    hold: Option<String>,
    #[serde(default)]
    ignore: Vec<String>,
    #[serde(default)]
    rules: Vec<WrittenRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenRule {
    name: String,
    metric: String,
    #[serde(default)]
    labels: BTreeMap<String, crate::Input>,
    #[serde(default)]
    above: Option<f64>,
    #[serde(default)]
    below: Option<f64>,
    #[serde(default)]
    rises: Option<f64>,
    #[serde(default)]
    within: Option<String>,
    #[serde(default, rename = "for")]
    hold: Option<String>,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    summary: Option<String>,
}

/// The rules RUNIX has built in; those of the services are `SERVICE-unhealthy`.
pub const BUILT_IN: [&str; 11] = [
    "files-lost",
    "backup-failed",
    "backup-late",
    "no-agent-online",
    "jobs-without-machine",
    "secrets-in-artifacts",
    "secrets-in-logs",
    "agent-disk-full",
    "agent-clock-wrong",
    "failure-rate",
    "lab-faults",
];

/// Whether RUNIX has a built-in rule of that name.
fn built_in(name: &str) -> bool {
    BUILT_IN.contains(&name) || name.ends_with("-unhealthy")
}

impl Written {
    pub(crate) fn checked(self) -> Result<Alerts, String> {
        let default = Alerts::default();
        let time = |given: &Option<String>, what: &str| -> Result<Option<Duration>, String> {
            given
                .as_deref()
                .map(crate::duration)
                .transpose()
                .map_err(|e| format!("{what}: {e}"))
        };
        let every = time(&self.every, "every")?.unwrap_or(default.every);
        if every < Duration::from_secs(1) {
            return Err("every: a second at least".into());
        }
        if let Some(name) = self.ignore.iter().find(|n| !built_in(n)) {
            return Err(format!(
                "ignore: `{name}` is not a rule RUNIX has built in ({}, SERVICE-unhealthy)",
                BUILT_IN.join(", ")
            ));
        }
        let mut rules: Vec<Rule> = Vec::new();
        for rule in self.rules {
            let name = rule.name;
            let at = |e: String| format!("rule `{name}`: {e}");
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return Err(at("a name is letters, digits, `-`, `_` and `.`".into()));
            }
            if built_in(&name) || rules.iter().any(|r| r.name == name) {
                return Err(at("there is one of that name already".into()));
            }
            let limit = match (rule.above, rule.below, rule.rises, &rule.within) {
                (Some(n), None, None, None) => Limit::Above(n),
                (None, Some(n), None, None) => Limit::Below(n),
                (None, None, Some(by), Some(within)) => {
                    let within = crate::duration(within).map_err(|e| at(format!("within: {e}")))?;
                    if within < every {
                        return Err(at(
                            "within: the server looks less often than that (`every`)".into(),
                        ));
                    }
                    Limit::Rises(by, within)
                }
                (None, None, Some(_), None) | (_, _, None, Some(_)) => {
                    return Err(at("`rises` and `within` go together".into()));
                }
                _ => return Err(at("one of `above`, `below` and `rises`".into())),
            };
            let severity = rule.severity.unwrap_or_else(|| "warning".into());
            if !SEVERITIES.contains(&severity.as_str()) {
                return Err(at(format!(
                    "severity `{severity}` is not one of {}",
                    SEVERITIES.join(", ")
                )));
            }
            rules.push(Rule {
                hold: time(&rule.hold, "for").map_err(at)?,
                metric: rule.metric,
                labels: rule
                    .labels
                    .into_iter()
                    .map(|(k, v)| (k, v.to_string()))
                    .collect(),
                limit,
                severity,
                summary: rule.summary,
                name,
            });
        }
        Ok(Alerts {
            every,
            hold: time(&self.hold, "for")?.unwrap_or(default.hold),
            ignore: self.ignore,
            rules,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(alerts: &str) -> Result<Alerts, String> {
        crate::settings(&format!("alerts:\n{alerts}")).map(|s| s.alerts)
    }

    #[test]
    fn rules_are_read_and_checked() {
        assert_eq!(crate::settings("{}").unwrap().alerts, Alerts::default());
        let a = read(
            "  every: 10s\n  for: 2m\n  ignore: [lab-faults, artifacts-unhealthy]\n  rules:\n    - name: queue-slow\n      metric: runix_queue_oldest_wait_seconds\n      above: 600\n      for: 5m\n      severity: critical\n    - name: hooks-refused\n      metric: runix_webhook_deliveries_total\n      labels: { status: 401 }\n      rises: 10\n      within: 10m\n",
        )
        .unwrap();
        assert_eq!(a.every, Duration::from_secs(10));
        assert_eq!(a.hold, Duration::from_secs(120));
        assert_eq!(a.rules[0].limit, Limit::Above(600.0));
        assert_eq!(a.rules[0].hold, Some(Duration::from_secs(300)));
        assert_eq!(
            a.rules[1].limit,
            Limit::Rises(10.0, Duration::from_secs(600))
        );
        assert_eq!(a.rules[1].labels["status"], "401");
        assert_eq!(a.rules[1].severity, "warning");
        for (written, said) in [
            ("  every: 0s\n", "every: a second at least"),
            ("  ignore: [nothing]\n", "`nothing` is not a rule"),
            (
                "  rules: [{ name: a b, metric: m, above: 1 }]\n",
                "a name is letters",
            ),
            (
                "  rules: [{ name: failure-rate, metric: m, above: 1 }]\n",
                "already",
            ),
            (
                "  rules: [{ name: a, metric: m, above: 1 }, { name: a, metric: m, below: 1 }]\n",
                "already",
            ),
            ("  rules: [{ name: a, metric: m }]\n", "one of `above`"),
            (
                "  rules: [{ name: a, metric: m, above: 1, below: 2 }]\n",
                "one of `above`",
            ),
            (
                "  rules: [{ name: a, metric: m, rises: 1 }]\n",
                "go together",
            ),
            (
                "  rules: [{ name: a, metric: m, above: 1, within: 1m }]\n",
                "go together",
            ),
            (
                "  rules: [{ name: a, metric: m, rises: 1, within: 5s }]\n",
                "less often",
            ),
            (
                "  rules: [{ name: a, metric: m, above: 1, severity: high }]\n",
                "`high`",
            ),
            (
                "  rules: [{ name: a, metric: m, above: 1, for: soon }]\n",
                "for: ",
            ),
            ("  rules: [{ name: a, metric: m, over: 1 }]\n", "over"),
        ] {
            let e = read(written).unwrap_err();
            assert!(e.contains(said), "{written}: {e}");
        }
    }
}
