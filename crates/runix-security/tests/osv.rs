//! Known vulnerabilities, asked of the real OSV database (osv.dev), and of one that
//! answers in several pages.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use runix_security::Component;
use runix_security::vulns::{Scan, Severity, scan};
use serde_json::{Value, json};

/// The real one; none when it is not reachable here. Where RUNIX_TEST_OSV is set (the CI),
/// that is a failure, not a test passed over.
fn real(components: &[Component]) -> Option<Scan> {
    match scan("https://api.osv.dev", components) {
        Ok(scan) => Some(scan),
        Err(e) if std::env::var_os("RUNIX_TEST_OSV").is_some() => panic!("{e}"),
        Err(e) => {
            eprintln!("skipped: OSV is not reachable here ({e})");
            None
        }
    }
}

fn component(ecosystem: &'static str, name: &str, version: &str) -> Component {
    Component {
        ecosystem,
        name: name.into(),
        version: version.into(),
        purl: format!("pkg:{ecosystem}/{name}@{version}"),
        hash: None,
        source: None,
        depends_on: Vec::new(),
        unpinned: false,
    }
}

#[test]
fn known_vulnerabilities_of_real_packages() {
    let components = [
        component("cargo", "time", "0.1.43"),
        component("npm", "lodash", "4.17.20"),
        component("cargo", "serde", "1.0.228"),
    ];
    let Some(Scan {
        findings,
        uncovered,
    }) = real(&components)
    else {
        return;
    };
    assert!(uncovered.is_empty(), "{uncovered:?}");
    // time 0.1.43: one flaw, under its RustSec, GitHub and CVE ids; CVSS 6.2.
    let time: Vec<_> = findings
        .iter()
        .filter(|f| f.purl == "pkg:cargo/time@0.1.43")
        .collect();
    let flaw = time
        .iter()
        .find(|f| f.ids.contains(&"RUSTSEC-2020-0071".to_owned()))
        .expect("RUSTSEC-2020-0071");
    assert_eq!(flaw.ids[0], "RUSTSEC-2020-0071", "{flaw:?}");
    assert!(
        flaw.ids.contains(&"GHSA-wcg3-cvx6-7396".to_owned()),
        "{flaw:?}"
    );
    assert!(flaw.ids.contains(&"CVE-2020-26235".to_owned()), "{flaw:?}");
    assert_eq!(
        time.iter()
            .filter(|f| f.ids.contains(&"GHSA-wcg3-cvx6-7396".to_owned()))
            .count(),
        1,
        "the same flaw counts once: {time:?}"
    );
    assert_eq!((flaw.severity, flaw.score), (Severity::Medium, Some(6.2)));
    assert!(flaw.fixed.contains(&"0.2.23".to_owned()), "{flaw:?}");
    // lodash 4.17.20: among others, the command injection fixed in 4.17.21 (7.2).
    let injection = findings
        .iter()
        .find(|f| f.ids.contains(&"GHSA-35jh-r3h4-6jhm".to_owned()))
        .expect("GHSA-35jh-r3h4-6jhm");
    assert_eq!(injection.purl, "pkg:npm/lodash@4.17.20");
    assert_eq!(
        (injection.severity, injection.score),
        (Severity::High, Some(7.2))
    );
    assert_eq!(injection.fixed, ["4.17.21"]);
    assert!(
        injection.summary.contains("Command Injection"),
        "{injection:?}"
    );
    // serde 1.0.228: nothing known.
    assert!(!findings.iter().any(|f| f.purl.contains("serde")));
    // The most serious first.
    assert!(findings.windows(2).all(|w| w[0].severity >= w[1].severity));
}

/// The versions of chalk and debug that were taken over in September 2025.
#[test]
fn packages_known_to_do_harm() {
    let components = [
        component("npm", "chalk", "5.6.1"),
        component("npm", "debug", "4.4.2"),
        component("npm", "lodash", "4.17.20"),
        component("cocoapods", "AFNetworking", "2.5.1"),
    ];
    let Some(Scan {
        findings,
        uncovered,
    }) = real(&components)
    else {
        return;
    };
    // Before every vulnerability, whatever their severity.
    let mut first: Vec<(&str, &str)> = findings[..2]
        .iter()
        .map(|f| (f.purl.as_str(), f.id()))
        .collect();
    first.sort_unstable();
    assert_eq!(
        first,
        [
            ("pkg:npm/chalk@5.6.1", "MAL-2025-46969"),
            ("pkg:npm/debug@4.4.2", "MAL-2025-46974"),
        ]
    );
    assert!(findings[..2].iter().all(|f| f.blocks(Severity::Critical)));
    assert!(!findings[2..].iter().any(|f| f.malicious));
    // OSV answers nothing about it, as about a package without a flaw.
    assert_eq!(uncovered, ["pkg:cocoapods/AFNetworking@2.5.1"]);
}

/// An OSV that answers `flaws` ids about any package, `page` at a time.
fn stand_in(flaws: usize, page: usize) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = asked.clone();
    let about = move |query: &Value| {
        let from: usize = query["page_token"]
            .as_str()
            .map_or(0, |t| t.parse().unwrap());
        let to = flaws.min(from + page);
        let vulns: Vec<Value> = (from..to)
            .map(|n| json!({ "id": format!("X-{n}") }))
            .collect();
        let mut result = json!({ "vulns": vulns });
        if to < flaws {
            result["next_page_token"] = json!(to.to_string());
        }
        result
    };
    std::thread::spawn(move || {
        // The first of each kind of request fails: it is asked again.
        let mut failed = std::collections::HashSet::new();
        for stream in listener.incoming() {
            let mut stream = BufReader::new(stream.unwrap());
            let mut first = String::new();
            stream.read_line(&mut first).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                stream.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).unwrap();
            let path = first.split(' ').nth(1).unwrap_or_default();
            if failed.insert(path.starts_with("/v1/vulns/")) {
                let _ = write!(
                    stream.get_mut(),
                    "HTTP/1.1 504 Gateway Time-out\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                continue;
            }
            let answer = match path.strip_prefix("/v1/vulns/") {
                Some(id) => json!({ "id": id, "summary": "a flaw" }),
                None => {
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    let queries = body["queries"].as_array().unwrap();
                    let results: Vec<Value> = queries.iter().map(&about).collect();
                    seen.lock().unwrap().push(body);
                    json!({ "results": results })
                }
            }
            .to_string();
            let _ = write!(
                stream.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (base, asked)
}

#[test]
fn an_answer_in_several_pages_is_read_to_its_end() {
    let (base, asked) = stand_in(25, 10);
    let packages = [
        component("npm", "a", "1.0.0"),
        component("generic", "openssl", "1.0.1"),
        component("npm", "b", "1.0.0"),
    ];
    let found = scan(&base, &packages).unwrap();
    for purl in ["pkg:npm/a@1.0.0", "pkg:npm/b@1.0.0"] {
        let of = found.findings.iter().filter(|f| f.purl == purl);
        assert_eq!(of.count(), 25, "{purl}");
    }
    assert_eq!(found.uncovered, ["pkg:generic/openssl@1.0.1"]);
    // Three pages, and it is not asked about what it does not know.
    let asked = asked.lock().unwrap();
    let sizes: Vec<usize> = asked
        .iter()
        .map(|b| b["queries"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [2, 2, 2]);
}

/// A server that never ends its answer is an error, not a clean project.
#[test]
fn an_answer_without_an_end_is_refused() {
    let (base, _) = stand_in(100_000, 1);
    let refused = scan(&base, &[component("npm", "a", "1.0.0")]).unwrap_err();
    assert!(refused.contains("more than 100 pages"), "{refused}");
}
