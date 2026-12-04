//! Real toolchains: resolved from the official indexes, downloaded from nodejs.org and
//! go.dev, checked, unpacked, then found again in the cache without downloading.

use std::path::Path;
use std::process::Command;

use runix_toolchains::{How, ensure};

fn version_of(bin: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(bin.join(program))
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", bin.join(program).display()));
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn node_and_go_are_installed_once_then_found_in_the_cache() {
    let home = std::env::temp_dir().join(format!("runix-toolchains-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);

    // Node.js 22: the latest 22.x, from nodejs.org.
    let node = ensure(&home, "node", "22").unwrap();
    assert!(node.version.starts_with("22."), "{node:?}");
    assert!(
        matches!(&node.how, How::Installed { url, .. } if url.starts_with("https://nodejs.org/dist/v22.")),
        "{node:?}"
    );
    assert!(node.describe().contains("sha256"), "{}", node.describe());
    assert_eq!(
        version_of(&node.bin, "node", &["--version"]),
        format!("v{}", node.version)
    );
    // Asked again, as it was or by its whole version: kept, nothing downloaded.
    assert_eq!(ensure(&home, "node", "22").unwrap().how, How::Kept);
    let exact = ensure(&home, "node", &node.version).unwrap();
    assert_eq!((exact.how, exact.bin), (How::Kept, node.bin.clone()));

    // A whole version of Go, from go.dev.
    let go = ensure(&home, "go", "1.23.4").unwrap();
    assert_eq!(go.version, "1.23.4");
    assert!(matches!(go.how, How::Installed { .. }), "{go:?}");
    assert!(
        version_of(&go.bin, "go", &["version"]).starts_with("go version go1.23.4 "),
        "{go:?}"
    );
    assert_eq!(ensure(&home, "go", "1.23.4").unwrap().how, How::Kept);

    // What does not exist is said.
    let e = ensure(&home, "node", "3.1").unwrap_err();
    assert!(e.contains("Node.js has no release 3.1"), "{e}");
    let _ = std::fs::remove_dir_all(&home);
}
