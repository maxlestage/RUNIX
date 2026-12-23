//! The alerts: what is wrong with the server, its machines and its queue, looked at all
//! along and not only when someone asks.
//!
//! Every `every` (30 seconds, see [`runix_notifications::alerts`]), the rules RUNIX has
//! built in ([`crate::observe::evaluate`]) and those of `notify.yml`, on what `/metrics`
//! gives, are looked at. What is wrong for long enough is raised: kept (the last
//! [`KEPT`], in PostgreSQL when there is one), told to the channels (`alert`), shown
//! with who is on it. It is over once it was gone for as long.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Weak;
use std::time::{Duration, Instant, SystemTime};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_notifications::alerts::{Alerts, Limit};
use runix_runner::protocol::{Acknowledged, Alert, AlertView};

use crate::{Inner, Refusal, Server, Shared, epoch_millis, millis, refuse};

/// How many of the last alerts are kept.
pub(crate) const KEPT: u64 = 500;
/// The rule of the rules: one that looks at what the server does not measure.
const NO_METRIC: &str = "rule-without-metric";
/// Told as events of their own already (`security`, `stuck`).
const TOLD_OTHERWISE: [&str; 3] = [
    "secrets-in-artifacts",
    "secrets-in-logs",
    "jobs-without-machine",
];

/// Whether the channels are told of it.
pub(crate) fn told(alert: &Alert) -> bool {
    alert.severity != "info" && !TOLD_OTHERWISE.contains(&alert.name.as_str())
}

/// What was seen by the looks before.
#[derive(Default)]
struct Watch {
    /// Since when each is wrong: a built-in rule, by name, or a series of a rule.
    first: HashMap<(String, String), Instant>,
    /// Since when a raised one is gone, by its number.
    gone: HashMap<u64, Instant>,
    /// The values of the series of the rules on what rises, the oldest first.
    samples: HashMap<(String, String), VecDeque<(Instant, f64)>>,
    looked: bool,
}

/// Something wrong at this look.
struct Seen {
    alert: Alert,
    /// Since when, once it lasts for long enough to be raised.
    lasts: Option<Duration>,
}

/// A line of `/metrics`: a series, its labels and its value.
fn series(line: &str) -> Option<(&str, BTreeMap<String, String>, f64)> {
    let end = line.find(['{', ' '])?;
    let name = &line[..end];
    let mut labels = BTreeMap::new();
    let mut rest = &line[end..];
    if let Some(inside) = rest.strip_prefix('{') {
        rest = inside;
        while !rest.starts_with('}') {
            let (label, after) = rest.split_once("=\"")?;
            let mut value = String::new();
            let mut chars = after.char_indices();
            let close = loop {
                match chars.next()? {
                    (at, '"') => break at,
                    (_, '\\') => match chars.next()?.1 {
                        'n' => value.push('\n'),
                        c => value.push(c),
                    },
                    (_, c) => value.push(c),
                }
            };
            labels.insert(label.to_owned(), value);
            rest = after[close + 1..].trim_start_matches(',');
        }
        rest = &rest[1..];
    }
    Some((name, labels, rest.trim().parse().ok()?))
}

/// A number as people write it.
fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{n:.0}")
    } else {
        format!("{n:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

impl Watch {
    /// Since when it is wrong, now included.
    fn since(&mut self, rule: &str, series: &str, now: Instant) -> Duration {
        now - *self
            .first
            .entry((rule.to_owned(), series.to_owned()))
            .or_insert(now)
    }

    /// By how much a series rose within a time; a counter that starts again (another
    /// machine, the server started again) rose by what it says since.
    fn rose(
        &mut self,
        rule: &str,
        series: &str,
        value: f64,
        within: Duration,
        now: Instant,
    ) -> f64 {
        let fresh = self.looked;
        let samples = self
            .samples
            .entry((rule.to_owned(), series.to_owned()))
            .or_insert_with(|| {
                // Not there at the look before: it rose from nothing.
                fresh.then_some((now, 0.0)).into_iter().collect()
            });
        samples.push_back((now, value));
        while samples.len() > 1 && now - samples[1].0 >= within {
            samples.pop_front();
        }
        samples
            .iter()
            .zip(samples.iter().skip(1))
            .map(|((_, a), (_, b))| if b >= a { b - a } else { *b })
            .sum()
    }

    /// What is wrong at this look: `found` by the rules built in, and what the rules of
    /// the settings find in `text`.
    fn look(
        &mut self,
        settings: &Alerts,
        found: Vec<Alert>,
        text: &str,
        now: Instant,
    ) -> Vec<Seen> {
        let mut seen = Vec::new();
        let mut wrong: HashSet<(String, String)> = HashSet::new();
        let mut found = found;
        let mut measured: HashSet<&str> = HashSet::new();
        let mut lines = Vec::new();
        for line in text.lines() {
            match line.strip_prefix("# TYPE ") {
                Some(said) => measured.extend(said.split(' ').next()),
                None if line.starts_with('#') => {}
                None => lines.extend(series(line)),
            }
        }
        let mut there: HashSet<(String, String)> = HashSet::new();
        let mut unknown = Vec::new();
        for rule in &settings.rules {
            // `_bucket`, `_sum` and `_count` are the series of a histogram.
            let family = ["_bucket", "_sum", "_count"]
                .iter()
                .find_map(|s| rule.metric.strip_suffix(s));
            if !measured.contains(rule.metric.as_str())
                && !family.is_some_and(|f| measured.contains(f))
            {
                unknown.push(format!("{} ({})", rule.name, rule.metric));
                continue;
            }
            let hold = rule.hold.unwrap_or(match rule.limit {
                // Its time is `within`.
                Limit::Rises(..) => Duration::ZERO,
                _ => settings.hold,
            });
            let mut lasting: Vec<(Duration, String)> = Vec::new();
            let mut all: Vec<String> = Vec::new();
            for (name, labels, value) in &lines {
                if *name != rule.metric
                    || !rule.labels.iter().all(|(k, v)| labels.get(k) == Some(v))
                {
                    continue;
                }
                let of = labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                there.insert((rule.name.clone(), of.clone()));
                let said = match rule.limit {
                    Limit::Above(limit) => (*value > limit)
                        .then(|| format!("{} (above {})", number(*value), number(limit))),
                    Limit::Below(limit) => (*value < limit)
                        .then(|| format!("{} (below {})", number(*value), number(limit))),
                    Limit::Rises(by, within) => {
                        let rose = self.rose(&rule.name, &of, *value, within, now);
                        (rose > by).then(|| {
                            format!(
                                "up by {} in {} (more than {})",
                                number(rose),
                                crate::notify::span(millis(within)),
                                number(by)
                            )
                        })
                    }
                };
                let Some(said) = said else { continue };
                let said = if of.is_empty() {
                    said
                } else {
                    format!("{of}: {said}")
                };
                let lasts = self.since(&rule.name, &of, now);
                wrong.insert((rule.name.clone(), of));
                if lasts >= hold {
                    lasting.push((lasts, said.clone()));
                }
                all.push(said);
            }
            if all.is_empty() {
                continue;
            }
            let lasts = lasting.iter().map(|(d, _)| *d).max();
            let values: Vec<String> = if lasts.is_some() {
                lasting.into_iter().map(|(_, said)| said).collect()
            } else {
                all
            };
            seen.push(Seen {
                alert: Alert {
                    name: rule.name.clone(),
                    severity: rule.severity.clone(),
                    summary: format!(
                        "{}: {}",
                        rule.summary.as_deref().unwrap_or(&rule.metric),
                        crate::compliance::first(&values, 5)
                    ),
                },
                lasts,
            });
        }
        self.samples.retain(|key, _| there.contains(key));
        if !unknown.is_empty() {
            found.push(Alert {
                name: NO_METRIC.into(),
                severity: "warning".into(),
                summary: format!(
                    "rules look at what this server does not measure: {}",
                    crate::compliance::first(&unknown, 5)
                ),
            });
        }
        for alert in found {
            let lasts = self.since(&alert.name, "", now);
            wrong.insert((alert.name.clone(), String::new()));
            seen.push(Seen {
                alert,
                lasts: (lasts >= settings.hold).then_some(lasts),
            });
        }
        self.first.retain(|key, _| wrong.contains(key));
        self.looked = true;
        seen
    }

    /// Raises what lasts, ends what is gone for long enough; whether anything changed.
    fn settle(
        &mut self,
        inner: &mut Inner,
        settings: &Alerts,
        seen: &[Seen],
        now: Instant,
    ) -> bool {
        let at = epoch_millis(SystemTime::now());
        let mut changed = false;
        for s in seen {
            if let Some(open) = inner
                .alerts
                .iter_mut()
                .find(|a| a.until.is_none() && a.alert.name == s.alert.name)
            {
                // The latest words; written when it ends.
                open.alert = s.alert.clone();
                if let Some(id) = open.id {
                    self.gone.remove(&id);
                }
            } else if let Some(lasts) = s.lasts {
                let id = inner.alerts.back().and_then(|a| a.id).unwrap_or(0) + 1;
                tracing::warn!(alert = %s.alert.name, severity = %s.alert.severity, "alert raised: {}", s.alert.summary);
                inner.alerts.push_back(AlertView {
                    alert: s.alert.clone(),
                    id: Some(id),
                    since: Some(at.saturating_sub(millis(lasts))),
                    until: None,
                    acknowledged: None,
                });
                inner.alerts_changed.insert(id);
                changed = true;
            }
        }
        for a in inner.alerts.iter_mut().filter(|a| a.until.is_none()) {
            let Some(id) = a.id else { continue };
            if seen.iter().any(|s| s.alert.name == a.alert.name) {
                continue;
            }
            let hold = settings
                .rules
                .iter()
                .find(|r| r.name == a.alert.name)
                .and_then(|r| r.hold)
                .unwrap_or(settings.hold);
            let gone = now - *self.gone.entry(id).or_insert(now);
            if gone >= hold {
                tracing::info!(alert = %a.alert.name, "alert over");
                a.until = Some(at.saturating_sub(millis(gone)));
                self.gone.remove(&id);
                inner.alerts_changed.insert(id);
                changed = true;
            }
        }
        while inner.alerts.len() as u64 > KEPT {
            inner.alerts.pop_front();
        }
        changed
    }
}

/// What the rules built in find now, but those not wanted here.
async fn found(server: &Server) -> Vec<Alert> {
    let ignore = &server.config.notify.alerts.ignore;
    crate::observe::evaluate(server)
        .await
        .into_iter()
        .filter(|a| !ignore.contains(&a.name))
        .collect()
}

/// Looks all along.
pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(settings) = server.upgrade().map(|s| s.config.notify.alerts.clone()) else {
        return;
    };
    runtime.spawn(async move {
        let mut watch = Watch::default();
        loop {
            tokio::time::sleep(settings.every).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            let found = found(&server).await;
            let text = if settings.rules.is_empty() {
                String::new()
            } else {
                crate::observe::measured(&server).await
            };
            let now = Instant::now();
            let seen = watch.look(&settings, found, &text, now);
            let mut inner = server.inner.lock().await;
            if watch.settle(&mut inner, &settings, &seen, now) {
                server.persist_quietly(&mut inner).await;
            }
        }
    });
}

/// What is wrong now: what the rules built in find at once, with what is known of it,
/// then what the others raised.
pub(crate) async fn now(server: &Server) -> Vec<AlertView> {
    let found = found(server).await;
    let inner = server.inner.lock().await;
    let open: Vec<&AlertView> = inner.alerts.iter().filter(|a| a.until.is_none()).collect();
    let mut out: Vec<AlertView> = found
        .into_iter()
        .map(|alert| {
            let known = open.iter().find(|a| a.alert.name == alert.name);
            AlertView {
                id: known.and_then(|a| a.id),
                since: known.and_then(|a| a.since),
                until: None,
                acknowledged: known.and_then(|a| a.acknowledged.clone()),
                alert,
            }
        })
        .collect();
    let own = |name: &str| {
        name == NO_METRIC
            || server
                .config
                .notify
                .alerts
                .rules
                .iter()
                .any(|r| r.name == name)
    };
    out.extend(open.into_iter().filter(|a| own(&a.alert.name)).cloned());
    // The worst first.
    out.sort_by_key(|a| {
        runix_notifications::alerts::SEVERITIES
            .iter()
            .position(|s| *s == a.alert.severity)
    });
    out
}

#[derive(serde::Deserialize)]
pub(crate) struct Asked {
    #[serde(default)]
    all: bool,
}

/// `GET /api/v1/alerts`: what is wrong now; with `?all=true`, every alert kept.
pub(crate) async fn list(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    if asked.all {
        let inner = server.inner.lock().await;
        let all: Vec<&AlertView> = inner.alerts.iter().rev().collect();
        return Json(all).into_response();
    }
    Json(now(&server).await).into_response()
}

/// `by` is on it.
pub(crate) fn take(
    inner: &mut Inner,
    id: u64,
    note: Option<String>,
    by: &str,
) -> Result<AlertView, Refusal> {
    let alert = inner
        .alerts
        .iter_mut()
        .find(|a| a.id == Some(id))
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such alert"))?;
    if alert.until.is_some() {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("alert #{id} is over already"),
        ));
    }
    if let Some(taken) = &alert.acknowledged {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("alert #{id} is acknowledged already, by {}", taken.by),
        ));
    }
    alert.acknowledged = Some(Acknowledged {
        by: by.to_owned(),
        at: epoch_millis(SystemTime::now()),
        note: note.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()),
    });
    let taken = alert.clone();
    inner.alerts_changed.insert(id);
    Ok(taken)
}

/// `POST /api/v1/alerts/{id}/acknowledge`, with an `IncidentNote` or nothing.
pub(crate) async fn acknowledge(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: axum::body::Bytes,
) -> Response {
    let Some(identity) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return refuse(StatusCode::UNAUTHORIZED, "a token of the server is needed").into_response();
    };
    let note = if body.is_empty() {
        runix_deploy::IncidentNote::default()
    } else {
        match serde_json::from_slice::<Option<runix_deploy::IncidentNote>>(&body) {
            Ok(n) => n.unwrap_or_default(),
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        }
    };
    let mut inner = server.inner.lock().await;
    let result = take(&mut inner, id, note.note, &identity.name);
    server.persist_quietly(&mut inner).await;
    match result {
        Ok(a) => Json(a).into_response(),
        Err(r) => r.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn settings(rules: &str) -> Alerts {
        runix_notifications::settings(&format!("alerts:\n  every: 1s\n  for: 60s\n{rules}"))
            .unwrap()
            .alerts
    }

    fn down() -> Vec<Alert> {
        vec![Alert {
            name: "database-unhealthy".into(),
            severity: "critical".into(),
            summary: "database: no answer in 3 s".into(),
        }]
    }

    #[test]
    fn a_series_is_read_with_its_labels() {
        let (name, labels, value) =
            series(r#"runix_x{route="/a/{b}",said="a \"b\", c\\d"} 1.5"#).unwrap();
        assert_eq!((name, value), ("runix_x", 1.5));
        assert_eq!(labels["route"], "/a/{b}");
        assert_eq!(labels["said"], r#"a "b", c\d"#);
        assert_eq!(
            series("runix_y 3").unwrap(),
            ("runix_y", BTreeMap::new(), 3.0)
        );
        assert!(series("nothing").is_none());
    }

    #[test]
    fn it_is_raised_once_it_lasts_and_over_once_it_is_gone_for_as_long() {
        let settings = settings("");
        let (mut watch, mut inner) = (Watch::default(), Inner::default());
        let start = Instant::now();
        let mut look = |inner: &mut Inner, at: u32, found: Vec<Alert>| {
            let now = start + S * at;
            let seen = watch.look(&settings, found, "", now);
            watch.settle(inner, &settings, &seen, now)
        };
        assert!(!look(&mut inner, 0, down()));
        assert!(!look(&mut inner, 59, down()));
        // Gone for one look: it starts again.
        assert!(!look(&mut inner, 60, Vec::new()));
        assert!(!look(&mut inner, 61, down()));
        assert!(!look(&mut inner, 120, down()));
        assert!(look(&mut inner, 121, down()));
        assert_eq!(inner.alerts.len(), 1);
        assert_eq!(inner.alerts[0].id, Some(1));
        // Raised once; a look without it does not end it.
        assert!(!look(&mut inner, 130, down()));
        assert!(!look(&mut inner, 131, Vec::new()));
        assert!(!look(&mut inner, 140, down()));
        assert!(!look(&mut inner, 150, Vec::new()));
        assert!(inner.alerts[0].until.is_none());
        assert!(look(&mut inner, 210, Vec::new()));
        let a = &inner.alerts[0];
        assert!(a.until.unwrap() >= a.since.unwrap());
        // Wrong again: another alert.
        assert!(!look(&mut inner, 300, down()));
        assert!(look(&mut inner, 360, down()));
        assert_eq!(inner.alerts[1].id, Some(2));
        assert_eq!(inner.alerts_changed.len(), 2);
    }

    #[test]
    fn the_rules_look_at_each_series_on_its_own() {
        let settings = settings(
            "  rules:\n    - { name: full, metric: m, labels: { kind: free }, below: 10, for: 5s, severity: critical, summary: little room }\n    - { name: typo, metric: n, above: 1 }\n",
        );
        let mut watch = Watch::default();
        let start = Instant::now();
        let text = |a: u32, b: u32| {
            format!(
                "# HELP m x\n# TYPE m gauge\nm{{agent=\"a\",kind=\"free\"}} {a}\nm{{agent=\"b\",kind=\"free\"}} {b}\nm{{agent=\"b\",kind=\"total\"}} 1\n"
            )
        };
        let mut look = |at: u32, text: &str| {
            watch
                .look(&settings, Vec::new(), text, start + S * at)
                .into_iter()
                .map(|s| (s.lasts.is_some(), s.alert.summary))
                .collect::<Vec<_>>()
        };
        let typo = "rules look at what this server does not measure: typo (n)";
        assert_eq!(look(0, &text(20, 20)), [(false, typo.to_owned())]);
        // One is low, then the other: neither lasts 5 seconds.
        assert!(!look(1, &text(9, 20))[0].0);
        assert!(!look(4, &text(20, 9))[0].0);
        assert!(!look(7, &text(9, 9))[0].0);
        // The second one does; it alone is named.
        assert_eq!(
            look(9, &text(9, 9))[0],
            (
                true,
                "little room: agent=b, kind=free: 9 (below 10)".to_owned()
            )
        );
        assert_eq!(look(70, &text(20, 20)), [(true, typo.to_owned())]);
    }

    #[test]
    fn what_rises_is_counted_within_its_time() {
        let settings = settings(
            "  rules:\n    - { name: refused, metric: m_total, labels: { status: 401 }, rises: 3, within: 10s }\n",
        );
        let mut watch = Watch::default();
        let start = Instant::now();
        let mut look = |at: u32, value: Option<u32>| {
            let line = value.map_or(String::new(), |v| {
                format!("m_total{{status=\"401\"}} {v}\n")
            });
            watch
                .look(
                    &settings,
                    Vec::new(),
                    &format!("# TYPE m_total counter\n{line}"),
                    start + S * at,
                )
                .pop()
                .map(|s| s.alert.summary)
        };
        // What was there at the first look is not a rise.
        assert_eq!(look(0, Some(100)), None);
        assert_eq!(look(5, Some(103)), None);
        assert_eq!(
            look(9, Some(104)).unwrap(),
            "m_total: status=401: up by 4 in 10 s (more than 3)"
        );
        // Three of them are older than ten seconds.
        assert_eq!(look(16, Some(104)), None);
        // Counted again from nothing: what it says since is what it rose by.
        assert_eq!(look(17, Some(2)), None);
        assert!(look(18, Some(5)).is_some());
        // Gone, then there: it rose from nothing.
        assert_eq!(look(40, None), None);
        assert!(look(41, Some(4)).is_some());
    }
}
