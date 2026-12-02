//! Known vulnerabilities, asked of the real OSV database (osv.dev).

use runix_security::Component;
use runix_security::vulns::{Severity, scan};

fn component(ecosystem: &'static str, name: &str, version: &str) -> Component {
    Component {
        ecosystem,
        name: name.into(),
        version: version.into(),
        purl: format!("pkg:{ecosystem}/{name}@{version}"),
        hash: None,
        source: None,
        depends_on: Vec::new(),
    }
}

#[test]
fn known_vulnerabilities_of_real_packages() {
    let components = [
        component("cargo", "time", "0.1.43"),
        component("npm", "lodash", "4.17.20"),
        component("cargo", "serde", "1.0.228"),
    ];
    let findings = match scan("https://api.osv.dev", &components) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("skipped: OSV is not reachable here ({e})");
            return;
        }
    };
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
