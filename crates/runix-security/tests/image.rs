//! The packages of a real container image (Alpine 3.19.0, saved by Docker), and their
//! known vulnerabilities, asked of the real OSV database. Skipped where Docker or OSV
//! is not here.

use std::process::Command;

use runix_security::image::read_archive;
use runix_security::vulns::{Severity, scan};

const IMAGE: &str = "alpine:3.19.0";

/// The image saved by Docker, pulled first when it is not here.
fn saved() -> Option<std::path::PathBuf> {
    let docker = |args: &[&str]| {
        Command::new("docker")
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !docker(&["image", "inspect", IMAGE]) && !docker(&["pull", "-q", IMAGE]) {
        return None;
    }
    let file = std::env::temp_dir().join(format!("runix-alpine-{}.tar", std::process::id()));
    docker(&["image", "save", IMAGE, "-o", file.to_str()?]).then_some(file)
}

#[test]
fn the_packages_of_an_alpine_image_and_their_vulnerabilities() {
    let Some(file) = saved() else {
        eprintln!("skipped: Docker cannot save {IMAGE} here");
        return;
    };
    let image = read_archive(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(image.tags, [IMAGE]);
    assert_eq!(
        (image.distro.id.as_str(), image.distro.version.as_str()),
        ("alpine", "3.19.0")
    );
    let purls: Vec<&str> = image.components.iter().map(|c| c.purl.as_str()).collect();
    // busybox once, though ssl_client and busybox-binsh come from it too.
    assert_eq!(
        purls.iter().filter(|p| p.contains("/busybox@")).count(),
        1,
        "{purls:?}"
    );
    assert!(
        purls.contains(&"pkg:apk/alpine/busybox@1.36.1-r15?distro=alpine-3.19.0"),
        "{purls:?}"
    );
    assert!(
        purls
            .iter()
            .any(|p| p.starts_with("pkg:apk/alpine/openssl@3.1.")),
        "{purls:?}"
    );
    assert!(image.components.iter().all(|c| c.ecosystem == "apk"));

    let findings = match scan("https://api.osv.dev", &image.components) {
        Ok(scan) => scan.findings,
        Err(e) => {
            eprintln!("skipped: OSV is not reachable here ({e})");
            return;
        }
    };
    // The use-after-free of BusyBox, fixed in 1.36.1-r17 on the branch v3.19.
    let flaw = findings
        .iter()
        .find(|f| f.ids.first().is_some_and(|i| i == "ALPINE-CVE-2023-42363"))
        .unwrap_or_else(|| panic!("ALPINE-CVE-2023-42363 in {findings:#?}"));
    assert_eq!(
        flaw.purl,
        "pkg:apk/alpine/busybox@1.36.1-r15?distro=alpine-3.19.0"
    );
    assert_eq!(flaw.ids, ["ALPINE-CVE-2023-42363", "CVE-2023-42363"]);
    assert_eq!((flaw.severity, flaw.score), (Severity::Medium, Some(5.5)));
    assert_eq!(flaw.fixed, ["1.36.1-r17"]);
    assert!(flaw.summary.contains("use-after-free"), "{flaw:?}");
}
