//! The SBOM of this very repository, with licences, checked by the official CycloneDX
//! tool (in Docker).

use std::path::PathBuf;
use std::process::Command;

/// The CycloneDX command line, at a fixed version.
const VALIDATOR: &str = "cyclonedx/cyclonedx-cli:0.33.1";

#[test]
fn the_sbom_of_this_repository_is_valid_cyclonedx() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut inventory = runix_security::inventory(&root).unwrap();
    assert_eq!(inventory.lockfiles, ["Cargo.lock"]);
    // Every crate of the lockfile with a source, and serde among them.
    assert!(inventory.components.len() > 100);
    assert!(
        inventory
            .components
            .iter()
            .any(|c| c.purl.starts_with("pkg:cargo/serde@") && c.hash.is_some())
    );
    // With licences of each kind: an expression, one with an exception, and a text that
    // is not an SPDX expression (written by its name).
    let kinds = [
        "MIT OR Apache-2.0",
        "Apache-2.0 WITH LLVM-exception",
        "SEE LICENSE IN LICENSE.md",
    ];
    inventory.licenses = inventory
        .components
        .iter()
        .zip(kinds.iter().cycle())
        .map(|(c, l)| (c.purl.clone(), (*l).to_owned()))
        .collect();
    let dir = std::env::temp_dir().join(format!("runix-sbom-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("bom.json");
    std::fs::write(
        &file,
        serde_json::to_string(&runix_security::cyclonedx(&inventory)).unwrap(),
    )
    .unwrap();
    let docker = Command::new("docker").arg("info").output();
    if !docker.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Docker here for the CycloneDX validator");
        return;
    }
    let out = Command::new("docker")
        .args(["run", "--rm", "--volume"])
        .arg(format!("{}:/x:ro", dir.display()))
        .args([
            VALIDATOR,
            "validate",
            "--input-file",
            "/x/bom.json",
            "--input-format",
            "json",
            "--input-version",
            "v1_6",
            "--fail-on-errors",
        ])
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    if text.contains("pull access denied") || text.contains("Cannot connect") {
        eprintln!("skipped: the CycloneDX validator is not reachable ({text})");
        return;
    }
    assert!(out.status.success(), "{text}");
    assert!(text.contains("BOM validated successfully"), "{text}");
}
