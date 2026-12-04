//! The licences of the packages of this repository, read where Cargo unpacked them
//! (and from crates.io for those it did not unpack here).

use std::path::Path;

use runix_security::licenses::{CratesIo, Policy, licenses, parse, refused};

#[test]
fn the_licences_of_the_crates_of_runix() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let inventory = runix_security::inventory(&root).unwrap();
    let packages = match licenses(&root, &inventory.components, &CratesIo::default()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: crates.io is not reachable here ({e})");
            return;
        }
    };
    assert_eq!(packages.len(), inventory.components.len());
    let of = |name: &str| {
        packages
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    // Built for these tests, so unpacked by Cargo.
    assert_eq!(of("serde").license.as_deref(), Some("MIT OR Apache-2.0"));
    assert_eq!(of("serde").from, "Cargo registry");
    assert_eq!(
        of("unicode-ident").license.as_deref(),
        Some("(MIT OR Apache-2.0) AND Unicode-3.0")
    );
    // A crate of a Git repository, whose licence is a file of its own.
    assert_eq!(of("paquets").license, None);
    assert_eq!(of("paquets").from, "license-file LICENSE");
    // Every expression found is one SPDX reads.
    for p in &packages {
        if let Some(license) = &p.license {
            parse(license).unwrap_or_else(|e| panic!("{}: {license}: {e}", p.purl));
        }
    }
    // Unicode-3.0 refused: unicode-ident has no other way.
    let policy = Policy {
        allow: Vec::new(),
        deny: vec!["Unicode-3.0".into()],
    };
    assert_eq!(
        refused(&policy, of("unicode-ident")).as_deref(),
        Some("(MIT OR Apache-2.0) AND Unicode-3.0: not allowed")
    );
    assert_eq!(refused(&policy, of("serde")), None);
}
