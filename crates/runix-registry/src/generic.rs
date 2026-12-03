//! Generic packages: any file, under a package and a version, put and fetched with
//! plain HTTP (`curl --upload-file`, `curl -O`) or `runix package`.
//!
//! `PUT /registry/generic/PACKAGE/VERSION/FILE` keeps a file, never replaced;
//! `GET` of the same path gives it back with its SHA-256. A version holds as many files
//! as wanted, a package as many versions.

use serde::{Deserialize, Serialize};

/// The largest file taken: 1 GiB.
pub const MAX_FILE: u64 = 1024 * 1024 * 1024;

/// A name of a package: ASCII letters, digits, `.`, `_` and `-`, starting with a
/// letter or a digit.
pub fn valid_package(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// A version: digits, letters, `.`, `_`, `-` and `+`, starting with a letter or a
/// digit (`1.4.0`, `2026.12.03`, `nightly-42`).
pub fn valid_version(version: &str) -> bool {
    let b = version.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+'))
}

/// A name of a file: as a version, with `~` too; never `.` nor `..`, never hidden.
pub fn valid_file(file: &str) -> bool {
    let b = file.as_bytes();
    !b.is_empty()
        && b.len() <= 255
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+' | b'~'))
}

/// What is asked under `/registry/generic/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// Every package.
    Packages,
    /// The versions of a package, with their files.
    Package(String),
    /// A file of a version.
    File {
        package: String,
        version: String,
        file: String,
    },
}

/// The route of the rest of a path (after `/registry/generic/`); none if it names
/// nothing valid.
pub fn route(rest: &str) -> Option<Route> {
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    match parts.as_slice() {
        [""] => Some(Route::Packages),
        [package] if valid_package(package) => Some(Route::Package((*package).to_owned())),
        [package, version, file]
            if valid_package(package) && valid_version(version) && valid_file(file) =>
        {
            Some(Route::File {
                package: (*package).to_owned(),
                version: (*version).to_owned(),
                file: (*file).to_owned(),
            })
        }
        _ => None,
    }
}

/// A file of the registry, as a server keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub package: String,
    pub version: String,
    pub file: String,
    /// In hexadecimal.
    pub sha256: String,
    pub size: u64,
    /// The token that put it.
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
}

/// A version of a package, as listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub version: String,
    pub files: Vec<Stored>,
}

/// A package, as listed: its versions, the oldest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub package: String,
    pub versions: Vec<Version>,
}

/// The packages made of `files` (kept the oldest first), by name.
pub fn packages<'a>(files: impl Iterator<Item = &'a Stored>) -> Vec<Package> {
    let mut out: Vec<Package> = Vec::new();
    for f in files {
        let package = match out.iter().position(|p| p.package == f.package) {
            Some(at) => &mut out[at],
            None => {
                out.push(Package {
                    package: f.package.clone(),
                    versions: Vec::new(),
                });
                out.last_mut().expect("just pushed")
            }
        };
        match package.versions.iter_mut().find(|v| v.version == f.version) {
            Some(v) => v.files.push(f.clone()),
            None => package.versions.push(Version {
                version: f.version.clone(),
                files: vec![f.clone()],
            }),
        }
    }
    out.sort_by(|a, b| a.package.cmp(&b.package));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_routes() {
        assert!(valid_package("tools") && valid_package("my.app_2-x"));
        assert!(!valid_package(".x") && !valid_package("a b") && !valid_package(""));
        assert!(valid_version("1.4.0+build.7") && valid_version("nightly-42"));
        assert!(!valid_version("..") && !valid_version("-1"));
        assert!(valid_file("app-linux-x86_64.tar.gz") && valid_file("notes~1.txt"));
        assert!(!valid_file("..") && !valid_file(".hidden") && !valid_file("a/b"));
        assert_eq!(route(""), Some(Route::Packages));
        assert_eq!(route("tools/"), Some(Route::Package("tools".into())));
        assert_eq!(
            route("tools/1.0.0/tool.bin"),
            Some(Route::File {
                package: "tools".into(),
                version: "1.0.0".into(),
                file: "tool.bin".into()
            })
        );
        for bad in [
            "tools/1.0.0",
            "tools/../x",
            "tools/1.0.0/../../etc",
            "a/b/c/d",
            "tools/1.0/.x",
        ] {
            assert_eq!(route(bad), None, "{bad}");
        }
    }

    #[test]
    fn files_are_listed_by_package_and_version() {
        let file = |p: &str, v: &str, f: &str| Stored {
            package: p.into(),
            version: v.into(),
            file: f.into(),
            sha256: "0".repeat(64),
            size: 1,
            by: "ci".into(),
            at: 0,
        };
        let files = [
            file("zeta", "1", "a"),
            file("tools", "1.0.0", "x"),
            file("tools", "1.0.0", "y"),
            file("tools", "1.1.0", "x"),
        ];
        let listed = packages(files.iter());
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].package, "tools");
        assert_eq!(listed[0].versions.len(), 2);
        assert_eq!(listed[0].versions[0].files.len(), 2);
        assert_eq!(listed[1].package, "zeta");
    }
}
