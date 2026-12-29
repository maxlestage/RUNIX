//! The licences of the packages of this repository, read where Cargo unpacked them
//! (and from crates.io for those it did not unpack here).

use std::path::Path;

use runix_security::licenses::{Policy, Sites, licenses, parse, refused};

#[test]
fn the_licences_of_the_crates_of_runix() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let inventory = runix_security::inventory(&root).unwrap();
    let packages = match licenses(&root, &inventory.components, &Sites::default()) {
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

/// Of the public registries, of which there is one each: what they say today of versions
/// that do not change.
#[test]
fn the_licences_of_dart_elixir_swift_cocoapods_and_jsr() {
    let nio = "a".repeat(40);
    let locks = [
        (
            "pubspec.lock",
            "packages:\n  http:\n    dependency: \"direct main\"\n    description:\n      name: http\n      sha256: a2\n      url: \"https://pub.dev\"\n    source: hosted\n    version: \"1.2.0\"\n  ours:\n    dependency: \"direct main\"\n    description:\n      name: ours\n      sha256: a2\n      url: \"https://pub.example\"\n    source: hosted\n    version: \"1.0.0\"\n".to_owned(),
        ),
        (
            "deno.lock",
            r#"{ "version": "5", "jsr": { "@std/path@1.1.6": { "integrity": "c6" } } }"#.to_owned(),
        ),
        (
            "Podfile.lock",
            "PODS:\n  - Alamofire (5.12.2)\n  - Secret (1.0.0)\n  - SwiftyJSON (5.0.1)\nSPEC REPOS:\n  trunk:\n    - Alamofire\n  https://git.example/specs.git:\n    - Secret\nCHECKOUT OPTIONS:\n  SwiftyJSON:\n    :git: https://github.com/SwiftyJSON/SwiftyJSON.git\n    :tag: 5.0.1\nCOCOAPODS: 1.17.0\n".to_owned(),
        ),
        (
            "Package.resolved",
            format!(
                r#"{{ "version": 2, "pins": [
                  {{ "identity": "gone", "kind": "remoteSourceControl",
                     "location": "https://github.com/maxlestage/no-such-repository",
                     "state": {{ "revision": "{nio}", "version": "1.0.0" }} }} ] }}"#
            ),
        ),
    ];
    let mut components: Vec<_> = locks
        .iter()
        .flat_map(|(name, text)| runix_security::parse(name, text, None).unwrap())
        .collect();
    let hex = "%{\n  \"jason\": {:hex, :jason, \"1.4.1\", \"af1504e35f629ddcdd6addb3513c3853991f694921b1b9368b0bd32beb9f1b63\", [:mix], [], \"hexpm\", \"fbb01ecdfd565b56261302f7e1fcc27c4fb8f32d56eab74db621fc154604a7a1\"},\n}\n";
    components.extend(runix_security::parse("mix.lock", hex, None).unwrap());
    let nowhere = Path::new("/nonexistent");
    let found = match licenses(nowhere, &components, &Sites::default()) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("skipped: a registry is not reachable here ({e})");
            return;
        }
    };
    let of = |name: &str| {
        let one = found.iter().find(|p| p.name == name).unwrap();
        (one.license.as_deref(), one.from.as_str())
    };
    assert_eq!(
        of("http"),
        (Some("BSD-3-Clause"), "its licence file, on pub.dev")
    );
    assert_eq!(of("jason"), (Some("Apache-2.0"), "hex.pm"));
    assert_eq!(
        of("@std/path"),
        (Some("MIT"), "its licence file, on jsr.io")
    );
    assert_eq!(of("Alamofire"), (Some("MIT"), "trunk.cocoapods.org"));
    assert_eq!(
        of("SwiftyJSON"),
        (Some("MIT"), "its LICENSE, on github.com")
    );
    // A registry of its own is not asked, nor told to the public one.
    assert_eq!(of("ours"), (None, "not from the public registry"));
    assert_eq!(of("Secret"), (None, "not in a repository of github.com"));
    assert_eq!(of("gone"), (None, "no licence file at its root"));
}
