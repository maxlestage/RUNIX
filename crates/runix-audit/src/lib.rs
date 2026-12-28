//! The audit trail of a RUNIX server (spec §23): what it keeps of each action (when, who,
//! from where, the action and its object, through what it came, the project it is about,
//! and the answer), what narrows a search of it, what is kept of the address of the
//! client (all of it, its network, or nothing), and its exports, in CSV (RFC 4180, where
//! no field can start a formula of a spreadsheet) and in JSON Lines.
//!
//! The server fills it and keeps it (PostgreSQL, or its memory); `runix audit` and
//! `GET /api/v1/audit` read it.

use serde::{Deserialize, Serialize};

/// An action on the server, in the audit trail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// When, in seconds since 1970.
    pub at: u64,
    /// Who: `token:` and the name of a named token, or the start of the SHA-256 of a
    /// token the server started with (never the token); `web` or `web:NAME` (a session
    /// of the web interface), `webhook`, `agent:NAME` (what an agent did: a job taken
    /// or ended, an artifact published), or `anonymous`.
    pub actor: String,
    /// From where: the address, masked (`203.0.113.0/24`) or left out (`-`) as the
    /// server is told.
    pub ip: String,
    pub method: String,
    /// The route, as declared (`/api/v1/secrets/{name}`).
    pub route: String,
    /// The path asked for.
    pub path: String,
    /// What the server answered.
    pub status: u16,
    /// What it was: `pipeline.create`, `secret.set`, `token.revoke`…
    #[serde(default)]
    pub action: String,
    /// On what: `pipeline 12`, `secret DEPLOY_KEY`, `token ci-bot`…
    #[serde(default)]
    pub object: Option<String>,
    /// Through what it came: `api` (a token, by a tool of its own), `cli` (the
    /// `runix` command), `web` (the web interface), `webhook` (the Git forge),
    /// `agent` (an agent about its jobs), `cron` (the server itself).
    #[serde(default)]
    pub origin: String,
    /// The project it is about (`acme/app`), when it is about one: that of its
    /// pipeline, or the project made or removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// What narrows the audit trail.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFilter {
    /// From this time on (seconds since 1970).
    #[serde(default)]
    pub since: Option<u64>,
    /// Before this time.
    #[serde(default)]
    pub until: Option<u64>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    /// About this project.
    #[serde(default)]
    pub project: Option<String>,
}

impl AuditFilter {
    /// Whether an entry is one it keeps.
    pub fn keeps(&self, e: &AuditEntry) -> bool {
        self.since.is_none_or(|s| e.at >= s)
            && self.until.is_none_or(|u| e.at < u)
            && self.actor.as_ref().is_none_or(|a| &e.actor == a)
            && self.action.as_ref().is_none_or(|a| &e.action == a)
            && self.project.as_ref().is_none_or(|p| {
                e.project
                    .as_ref()
                    .is_some_and(|q| q.eq_ignore_ascii_case(p))
            })
    }
}

/// What the audit trail keeps of the address of an action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Addresses {
    /// All of it.
    #[default]
    Full,
    /// Its network only: `/24` for IPv4, `/48` for IPv6.
    Masked,
    /// Nothing: `-`.
    None,
}

impl Addresses {
    pub fn parse(text: &str) -> Option<Addresses> {
        Some(match text {
            "full" => Addresses::Full,
            "masked" => Addresses::Masked,
            "none" => Addresses::None,
            _ => return None,
        })
    }

    /// What is kept of `ip`.
    pub fn keep(self, ip: &str) -> String {
        match self {
            Addresses::Full => ip.to_owned(),
            Addresses::None => "-".to_owned(),
            Addresses::Masked => match ip.parse::<std::net::IpAddr>() {
                Ok(std::net::IpAddr::V4(v4)) => {
                    let [a, b, c, _] = v4.octets();
                    format!("{a}.{b}.{c}.0/24")
                }
                Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
                    Some(v4) => Addresses::Masked.keep(&v4.to_string()),
                    None => {
                        let s = v6.segments();
                        let net = std::net::Ipv6Addr::new(s[0], s[1], s[2], 0, 0, 0, 0, 0);
                        format!("{net}/48")
                    }
                },
                Err(_) => ip.to_owned(),
            },
        }
    }
}

/// Seconds since 1970, as `2026-12-02T23:40:00Z`.
pub fn iso8601(at: u64) -> String {
    let (days, secs) = (at / 86_400, at % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// A field of CSV (RFC 4180): quoted when it must be; a formula is never started.
fn csv_field(text: &str) -> String {
    let text = if text.starts_with(['=', '+', '-', '@']) && text != "-" {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

/// The actions, the oldest first, as CSV with a header line.
pub fn csv(entries: &[AuditEntry]) -> String {
    let mut out =
        String::from("at,actor,ip,method,route,path,status,action,object,origin,project\r\n");
    for e in entries {
        let fields = [
            iso8601(e.at),
            csv_field(&e.actor),
            csv_field(&e.ip),
            csv_field(&e.method),
            csv_field(&e.route),
            csv_field(&e.path),
            e.status.to_string(),
            csv_field(&e.action),
            csv_field(e.object.as_deref().unwrap_or("")),
            csv_field(&e.origin),
            csv_field(e.project.as_deref().unwrap_or("")),
        ];
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    out
}

/// The actions, one JSON object a line, in the order given.
pub fn jsonl(entries: &[AuditEntry]) -> String {
    let mut out = String::new();
    for e in entries {
        out.push_str(&serde_json::to_string(e).unwrap_or_default());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at: u64, actor: &str, action: &str, project: Option<&str>) -> AuditEntry {
        AuditEntry {
            at,
            actor: actor.into(),
            ip: "-".into(),
            method: "POST".into(),
            route: "/x".into(),
            path: "/x".into(),
            status: 200,
            action: action.into(),
            object: None,
            origin: "api".into(),
            project: project.map(Into::into),
        }
    }

    #[test]
    fn addresses_are_kept_as_told() {
        assert_eq!(Addresses::Full.keep("203.0.113.7"), "203.0.113.7");
        assert_eq!(Addresses::Masked.keep("203.0.113.7"), "203.0.113.0/24");
        assert_eq!(
            Addresses::Masked.keep("2001:db8:85a3:8d3:1319:8a2e:370:7348"),
            "2001:db8:85a3::/48"
        );
        assert_eq!(
            Addresses::Masked.keep("::ffff:198.51.100.9"),
            "198.51.100.0/24"
        );
        assert_eq!(Addresses::Masked.keep("local"), "local");
        assert_eq!(Addresses::None.keep("203.0.113.7"), "-");
        assert_eq!(Addresses::parse("masked"), Some(Addresses::Masked));
        assert_eq!(Addresses::parse("partial"), None);
    }

    #[test]
    fn a_filter_keeps_what_it_names() {
        let e = entry(100, "token:ci", "secret.set", Some("Acme/App"));
        assert!(AuditFilter::default().keeps(&e));
        let only = |f: AuditFilter| f.keeps(&e);
        assert!(only(AuditFilter {
            since: Some(100),
            ..Default::default()
        }));
        assert!(!only(AuditFilter {
            since: Some(101),
            ..Default::default()
        }));
        assert!(!only(AuditFilter {
            until: Some(100),
            ..Default::default()
        }));
        assert!(only(AuditFilter {
            actor: Some("token:ci".into()),
            ..Default::default()
        }));
        assert!(!only(AuditFilter {
            action: Some("secret.delete".into()),
            ..Default::default()
        }));
        // A project, whatever its case; an action about none is not about it.
        assert!(only(AuditFilter {
            project: Some("acme/app".into()),
            ..Default::default()
        }));
        let none = entry(100, "web", "token.create", None);
        assert!(
            !AuditFilter {
                project: Some("acme/app".into()),
                ..Default::default()
            }
            .keeps(&none)
        );
    }

    #[test]
    fn the_export_is_csv_a_spreadsheet_cannot_run() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_796_341_200), "2026-12-03T23:40:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        let e = AuditEntry {
            at: 86_400,
            actor: "token:ci-bot".into(),
            ip: "-".into(),
            method: "POST".into(),
            route: "/x".into(),
            path: "/x?a=1,2".into(),
            status: 403,
            action: "=cmd()".into(),
            object: Some("say \"hi\"".into()),
            origin: "cli".into(),
            project: Some("acme/app".into()),
        };
        assert_eq!(
            csv(&[e]),
            "at,actor,ip,method,route,path,status,action,object,origin,project\r\n1970-01-02T00:00:00Z,token:ci-bot,-,POST,/x,\"/x?a=1,2\",403,'=cmd(),\"say \"\"hi\"\"\",cli,acme/app\r\n"
        );
    }

    #[test]
    fn the_export_in_json_lines_reads_back() {
        let entries = [
            entry(1, "web", "session.open", None),
            entry(2, "token:ci", "pipeline.create", Some("acme/app")),
        ];
        let text = jsonl(&entries);
        assert_eq!(text.lines().count(), 2);
        let back: Vec<AuditEntry> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(back, entries);
        // An entry of an older server, without origin nor project, still reads.
        let old: AuditEntry = serde_json::from_str(
            r#"{"at":1,"actor":"web","ip":"-","method":"POST","route":"/x","path":"/x","status":200}"#,
        )
        .unwrap();
        assert_eq!(old.origin, "");
        assert_eq!(old.project, None);
    }
}
