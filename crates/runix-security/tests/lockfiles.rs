//! The lockfiles of a whole project: read in its sub-folders too, and named when they are
//! not read. An alias npm itself wrote is the package it is.

use std::path::{Path, PathBuf};
use std::process::Command;

use runix_security::everything;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir =
            std::env::temp_dir().join(format!("runix-lockfiles-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn purls(project: &Path) -> Vec<String> {
    let (packages, _) = everything(project).unwrap();
    packages.into_iter().map(|c| c.purl).collect()
}

const LODASH: &str =
    r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/lodash":{"version":"4.17.20"}}}"#;

#[test]
fn a_whole_project_is_read_and_what_is_not_is_named() {
    let project = Folder::new("whole");
    let crate_ = "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.228\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    project.write("Cargo.lock", crate_);
    project.write("fuzz/Cargo.lock", crate_);
    project.write("web/package-lock.json", LODASH);
    project.write(
        "web/admin/npm-shrinkwrap.json",
        &LODASH.replace("4.17.20", "4.17.19"),
    );
    for unread in [
        "docs/bun.lockb",
        "api/stack.yaml.lock",
        "ios/Cartfile.resolved",
    ] {
        project.write(unread, "");
    }
    // Before Go 1.17, it names a part of the modules only.
    project.write("go.mod", "module a\n\ngo 1.16\n\nrequire b.org/c v1.0.0\n");
    // Only a list that pins versions is as good as a lockfile.
    project.write("tools/requirements-dev.txt", "requests==2.31.0\n");
    project.write("tools/requirements.txt", "requests\n");
    // What the tools installed or built.
    project.write("web/node_modules/a/bun.lock", "");
    project.write("vendor/b/Cargo.lock", "not read");
    project.write("target/CACHEDIR.TAG", "");
    project.write("target/package/c/Cargo.lock", "not read");
    let (_, found) = everything(&project.0).unwrap();
    assert_eq!(
        found.read,
        [
            "Cargo.lock",
            "fuzz/Cargo.lock",
            "web/admin/npm-shrinkwrap.json",
            "web/package-lock.json"
        ]
    );
    assert_eq!(
        found.unread,
        [
            "api/stack.yaml.lock",
            "docs/bun.lockb",
            "go.mod",
            "ios/Cartfile.resolved",
            "tools/requirements-dev.txt"
        ]
    );
    // Each package once.
    assert_eq!(
        purls(&project.0),
        [
            "pkg:cargo/serde@1.0.228",
            "pkg:npm/lodash@4.17.19",
            "pkg:npm/lodash@4.17.20"
        ]
    );

    // One that cannot be read is an error that says which.
    project.write("web/package-lock.json", "{");
    let refused = everything(&project.0).unwrap_err();
    assert!(refused.starts_with("web/package-lock.json: "), "{refused}");
}

/// A link leads out of the project, or to what is read where it is.
#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    let elsewhere = Folder::new("elsewhere");
    elsewhere.write("bun.lockb", "");
    let project = Folder::new("links");
    project.write("package-lock.json", LODASH);
    project.write("web/README.md", "");
    std::os::unix::fs::symlink(&elsewhere.0, project.0.join("out")).unwrap();
    std::os::unix::fs::symlink("..", project.0.join("web/loop")).unwrap();
    std::os::unix::fs::symlink(
        "../package-lock.json",
        project.0.join("web/package-lock.json"),
    )
    .unwrap();
    let found = runix_security::lockfiles::find(&project.0).unwrap();
    assert_eq!(found.read, ["package-lock.json"]);
    assert!(found.unread.is_empty(), "{found:?}");
}

/// `npm install fast@npm:is-number@6.0.0`, as npm writes it.
#[test]
fn an_alias_written_by_npm_is_the_package_it_is() {
    let project = Folder::new("alias");
    project.write(
        "package.json",
        r#"{"name":"demo","version":"1.0.0","dependencies":{"fast":"npm:is-number@6.0.0"}}"#,
    );
    let ran = Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" })
        .args([
            "install",
            "--package-lock-only",
            "--ignore-scripts",
            "--no-audit",
        ])
        .current_dir(&project.0)
        .output();
    match ran {
        Ok(out) if out.status.success() => {}
        other => {
            eprintln!("skipped: npm cannot write a lockfile here ({other:?})");
            return;
        }
    }
    assert_eq!(purls(&project.0), ["pkg:npm/is-number@6.0.0"]);
}
