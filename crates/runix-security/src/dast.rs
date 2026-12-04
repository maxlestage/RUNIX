//! Dynamic analysis (DAST) of a running application, in a controlled environment: a
//! preview, a staging, a container of the pipeline. Only the origin given is visited
//! (same scheme, host and port), with `GET` requests only, up to a number of pages:
//! its links are followed, each answer is checked (security headers, cookies, CORS,
//! versions disclosed, directory listings, error traces), a few files that must never
//! be served are asked for (`/.git/config`, `/.env`), and each parameter of the
//! addresses found is given a marker, to see whether it comes back unescaped
//! (reflected XSS) or breaks the application (an error trace).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use url::Url;

use crate::vulns::Severity;

/// A weakness found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub rule: &'static str,
    pub severity: Severity,
    /// The first address where it was seen.
    pub url: String,
    /// What was seen.
    pub detail: String,
    /// On how many other pages it was seen too.
    pub also: usize,
}

/// What a scan saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The pages visited, with their status.
    pub pages: Vec<(String, u16)>,
    /// The most serious first.
    pub findings: Vec<Finding>,
}

/// How far a scan goes.
#[derive(Clone, Debug)]
pub struct Options {
    pub max_pages: usize,
    pub timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            max_pages: 50,
            timeout: Duration::from_secs(10),
        }
    }
}

/// The origin RUNIX says it comes from, to see what CORS answers a stranger.
pub const PROBE_ORIGIN: &str = "https://dast.runix.invalid";

/// What is put in each parameter: quotes and a tag, that an application must escape.
const MARKER: &str = "runix7dast\"'<x>";

static LINKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:href|src|action)\s*=\s*["']([^"'#\s]+)"#).expect("a valid pattern")
});

/// Traces an application should never show: (what, its pattern).
const TRACES: [(&str, &str); 8] = [
    ("a Python traceback", "Traceback (most recent call last)"),
    ("a Rust panic", "panicked at "),
    ("a Java stack trace", "\tat java."),
    ("a Java exception", "Exception in thread "),
    ("a PHP fatal error", "Fatal error: "),
    ("an SQL error", "SQLSTATE["),
    ("an SQL error", "You have an error in your SQL syntax"),
    ("a .NET exception", "Server Error in '/' Application"),
];

/// An answer: its status, headers (names in lower case) and body.
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn html(&self) -> bool {
        self.header("content-type")
            .is_some_and(|t| t.to_ascii_lowercase().contains("text/html"))
    }
}

fn fetch(agent: &ureq::Agent, url: &Url) -> Result<Answer, String> {
    let mut response = agent
        .get(url.as_str())
        .header("Origin", PROBE_ORIGIN)
        .header("User-Agent", "runix-dast")
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(n, v)| {
            (
                n.as_str().to_ascii_lowercase(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(5 << 20)
        .read_to_vec()
        .unwrap_or_default();
    Ok(Answer {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// What the headers of an answer give away or lack: (rule, severity, detail).
fn header_findings(
    https: bool,
    status: u16,
    html: bool,
    headers: &[(String, String)],
) -> Vec<(&'static str, Severity, String)> {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    let mut out = Vec::new();
    let ok = (200..300).contains(&status);
    let csp = get("content-security-policy");
    if ok && html {
        if csp.is_none() {
            out.push((
                "csp-missing",
                Severity::Medium,
                "no Content-Security-Policy".to_owned(),
            ));
        }
        let framed = get("x-frame-options").is_some()
            || csp.is_some_and(|c| c.to_ascii_lowercase().contains("frame-ancestors"));
        if !framed {
            out.push((
                "frame-protection-missing",
                Severity::Medium,
                "neither X-Frame-Options nor frame-ancestors: the page can be framed (clickjacking)"
                    .to_owned(),
            ));
        }
    }
    if ok && !get("x-content-type-options").is_some_and(|v| v.eq_ignore_ascii_case("nosniff")) {
        out.push((
            "nosniff-missing",
            Severity::Low,
            "no X-Content-Type-Options: nosniff".to_owned(),
        ));
    }
    if https && get("strict-transport-security").is_none() {
        out.push((
            "hsts-missing",
            Severity::Medium,
            "no Strict-Transport-Security".to_owned(),
        ));
    }
    for name in ["server", "x-powered-by", "x-aspnet-version"] {
        if let Some(value) = get(name)
            && value.chars().any(|c| c.is_ascii_digit())
        {
            out.push((
                "version-disclosed",
                Severity::Low,
                format!("{name}: {value}"),
            ));
        }
    }
    for (_, cookie) in headers.iter().filter(|(n, _)| n == "set-cookie") {
        let name = cookie.split('=').next().unwrap_or_default().trim();
        let attributes: Vec<String> = cookie
            .split(';')
            .skip(1)
            .map(|a| a.trim().to_ascii_lowercase())
            .collect();
        let has = |a: &str| {
            attributes
                .iter()
                .any(|x| x == a || x.starts_with(&format!("{a}=")))
        };
        if !has("httponly") {
            out.push((
                "cookie-without-httponly",
                Severity::Medium,
                format!("cookie {name}: scripts can read it"),
            ));
        }
        if https && !has("secure") {
            out.push((
                "cookie-without-secure",
                Severity::Medium,
                format!("cookie {name}: sent over plain HTTP too"),
            ));
        }
        if !has("samesite") {
            out.push((
                "cookie-without-samesite",
                Severity::Low,
                format!("cookie {name}: no SameSite"),
            ));
        }
    }
    let credentials = get("access-control-allow-credentials").is_some_and(|v| v.trim() == "true");
    match get("access-control-allow-origin").map(str::trim) {
        Some(PROBE_ORIGIN) => out.push((
            "cors-origin-reflected",
            if credentials {
                Severity::High
            } else {
                Severity::Medium
            },
            format!(
                "any origin is allowed (it answered {PROBE_ORIGIN}){}",
                if credentials {
                    ", with credentials"
                } else {
                    ""
                }
            ),
        )),
        Some("*") if credentials => out.push((
            "cors-wildcard-with-credentials",
            Severity::High,
            "Access-Control-Allow-Origin: * with Access-Control-Allow-Credentials: true".to_owned(),
        )),
        _ => {}
    }
    out
}

/// What the body of an answer shows that it should not.
fn body_findings(answer: &Answer) -> Vec<(&'static str, Severity, String)> {
    let mut out = Vec::new();
    let lower = answer.body.to_ascii_lowercase();
    if answer.html()
        && (lower.contains("<title>index of /") || lower.contains("<title>directory listing for"))
    {
        out.push((
            "directory-listing",
            Severity::Medium,
            "the files of a folder are listed".to_owned(),
        ));
    }
    if let Some((what, _)) = TRACES.iter().find(|(_, p)| answer.body.contains(p)) {
        out.push((
            "error-disclosed",
            Severity::Medium,
            format!("{what} is shown (status {})", answer.status),
        ));
    }
    out
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Scans the application at `target`.
pub fn scan(target: &str, options: &Options) -> Result<Report, String> {
    let base = Url::parse(target).map_err(|e| format!("{target}: {e}"))?;
    if !matches!(base.scheme(), "http" | "https") {
        return Err(format!("{target}: an http or https address is scanned"));
    }
    let https = base.scheme() == "https";
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(options.timeout))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    // (rule, detail) → the finding, counted once.
    let mut found: BTreeMap<(&'static str, String), Finding> = BTreeMap::new();
    let mut note = |rule: &'static str, severity: Severity, url: &Url, detail: String| {
        found
            .entry((rule, detail.clone()))
            .and_modify(|f| f.also += 1)
            .or_insert(Finding {
                rule,
                severity,
                url: url.to_string(),
                detail,
                also: 0,
            });
    };
    let mut report = Report::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<Url> = VecDeque::from([base.clone()]);
    let mut with_parameters: Vec<Url> = Vec::new();
    while let Some(url) = queue.pop_front() {
        if report.pages.len() >= options.max_pages {
            break;
        }
        if !seen.insert(url.to_string()) {
            continue;
        }
        let answer = match fetch(&agent, &url) {
            Ok(a) => a,
            // The first page must answer; the others may not.
            Err(e) if report.pages.is_empty() => return Err(e),
            Err(_) => continue,
        };
        report.pages.push((url.to_string(), answer.status));
        for (rule, severity, detail) in
            header_findings(https, answer.status, answer.html(), &answer.headers)
        {
            note(rule, severity, &url, detail);
        }
        for (rule, severity, detail) in body_findings(&answer) {
            note(rule, severity, &url, detail);
        }
        if url.query().is_some() {
            with_parameters.push(url.clone());
        }
        // Its links, and where it redirects, on the same origin only.
        let mut next: Vec<String> = Vec::new();
        if let Some(location) = answer.header("location") {
            next.push(location.to_owned());
        }
        if answer.html() {
            next.extend(LINKS.captures_iter(&answer.body).map(|c| c[1].to_owned()));
        }
        for link in next {
            if let Ok(mut link) = url.join(&link.replace("&amp;", "&")) {
                link.set_fragment(None);
                if same_origin(&base, &link) && !seen.contains(link.as_str()) {
                    queue.push_back(link);
                }
            }
        }
    }
    // Files that must never be served.
    for (path, rule, expected) in [
        ("/.git/config", "git-exposed", "[core]"),
        ("/.env", "env-exposed", "="),
    ] {
        let Ok(url) = base.join(path) else { continue };
        let Ok(answer) = fetch(&agent, &url) else {
            continue;
        };
        let shown = answer.status == 200
            && !answer.html()
            && answer.body.contains(expected)
            && (rule != "env-exposed"
                || answer.body.lines().any(|l| {
                    l.split_once('=').is_some_and(|(k, _)| {
                        !k.is_empty()
                            && k.chars()
                                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                    })
                }));
        if shown {
            note(
                rule,
                Severity::High,
                &url,
                format!("{path} is served: what it holds is readable by anyone"),
            );
        }
    }
    // Each parameter, with the marker.
    let mut probed: BTreeSet<(String, String)> = BTreeSet::new();
    for url in with_parameters {
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        for (i, (name, _)) in pairs.iter().enumerate() {
            let mut path = url.clone();
            path.set_query(None);
            if !probed.insert((path.to_string(), name.clone())) {
                continue;
            }
            let mut probe = path.clone();
            {
                let mut query = probe.query_pairs_mut();
                for (j, (k, v)) in pairs.iter().enumerate() {
                    query.append_pair(k, if i == j { MARKER } else { v });
                }
            }
            let Ok(answer) = fetch(&agent, &probe) else {
                continue;
            };
            if answer.html() && answer.body.contains(MARKER) {
                note(
                    "xss-reflected",
                    Severity::High,
                    &path,
                    format!("parameter {name} comes back unescaped"),
                );
            }
            for (rule, severity, detail) in body_findings(&answer) {
                if rule == "error-disclosed" {
                    note(
                        rule,
                        severity,
                        &path,
                        format!("{detail}, with quotes in parameter {name}"),
                    );
                }
            }
        }
    }
    report.findings = found.into_values().collect();
    report
        .findings
        .sort_by(|a, b| b.severity.cmp(&a.severity).then(a.rule.cmp(b.rule)));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn over_https_a_page_needs_hsts_and_secure_cookies() {
        let rules = |list: &[(&str, &str)]| -> Vec<&'static str> {
            header_findings(true, 200, true, &headers(list))
                .into_iter()
                .map(|f| f.0)
                .collect()
        };
        assert_eq!(
            rules(&[
                (
                    "content-security-policy",
                    "default-src 'self'; frame-ancestors 'none'"
                ),
                ("x-content-type-options", "nosniff"),
                ("set-cookie", "id=1; HttpOnly; SameSite=Lax"),
            ]),
            ["hsts-missing", "cookie-without-secure"]
        );
        assert!(
            rules(&[
                ("content-security-policy", "frame-ancestors 'self'"),
                ("x-content-type-options", "nosniff"),
                ("strict-transport-security", "max-age=63072000"),
                ("set-cookie", "id=1; Secure; HttpOnly; SameSite=Strict"),
                ("server", "nginx"),
            ])
            .is_empty()
        );
        assert_eq!(
            rules(&[
                ("x-frame-options", "DENY"),
                ("x-content-type-options", "nosniff"),
                ("strict-transport-security", "max-age=1"),
                ("access-control-allow-origin", "*"),
                ("access-control-allow-credentials", "true"),
            ]),
            ["csp-missing", "cors-wildcard-with-credentials"]
        );
    }
}
