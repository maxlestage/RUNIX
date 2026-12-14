//! The dependencies behind their latest version. For each package of the lockfiles,
//! the latest version its registry publishes, asked where its clients ask: the sparse
//! index of crates.io (as Cargo reads it, yanked versions left out) and the npm
//! registry (its `latest` tag, as `npm view` gives it). A pre-release is the latest only
//! for a package already on a pre-release. How far behind a package is: `major`,
//! `minor` or `patch`, the first number of the version that differs, and whether the
//! update is `breaking`, that is out of the range a caret requirement (`^1.2.3`, the
//! default of Cargo and npm) allows: another major, or another minor below 1.0.0.

use std::cmp::Ordering;
use std::time::Duration;

use semver::Version;
use serde_json::Value;

use crate::Component;

/// Where the registries are asked.
#[derive(Clone, Debug)]
pub struct Registries {
    /// The sparse index of crates.io.
    pub crates_index: String,
    /// The npm registry.
    pub npm: String,
}

impl Default for Registries {
    fn default() -> Self {
        Registries {
            crates_index: "https://index.crates.io".into(),
            npm: "https://registry.npmjs.org".into(),
        }
    }
}

/// How far behind its latest version a package is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Behind {
    Patch,
    Minor,
    Major,
}

impl Behind {
    pub fn as_str(self) -> &'static str {
        match self {
            Behind::Patch => "patch",
            Behind::Minor => "minor",
            Behind::Major => "major",
        }
    }
}

/// A package and its latest version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub purl: String,
    pub ecosystem: &'static str,
    pub name: String,
    pub version: String,
    /// The latest version its registry publishes, when it was found.
    pub latest: Option<String>,
    /// How far behind it is, when it is.
    pub behind: Option<Behind>,
    /// Whether the latest version is out of the range of a caret requirement.
    pub breaking: bool,
    /// Why the latest version was not looked up or not found.
    pub note: Option<String>,
}

/// Where a crate is in a sparse index: `1/a`, `2/ab`, `3/a/abc`, `se/rd/serde`.
pub fn index_path(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    match name.len() {
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

/// The latest of `versions` for a package at `current`: no pre-release, unless the
/// package is on one.
pub fn latest<'a>(
    current: &Version,
    versions: impl IntoIterator<Item = &'a str>,
) -> Option<Version> {
    versions
        .into_iter()
        .filter_map(|v| Version::parse(v).ok())
        .filter(|v| v.pre.is_empty() || !current.pre.is_empty())
        .max_by(|a, b| a.cmp_precedence(b).then_with(|| a.cmp(b)))
}

/// The latest version of a crate, from the lines of its file in a sparse index.
pub fn latest_in_index(current: &Version, file: &str) -> Option<Version> {
    let entries: Vec<Value> = file
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    latest(
        current,
        entries
            .iter()
            .filter(|e| e["yanked"].as_bool() != Some(true))
            .filter_map(|e| e["vers"].as_str()),
    )
}

/// How far behind `latest` the version `current` is (`None`: it is not), and whether
/// the update breaks a caret requirement.
pub fn behind(current: &Version, latest: &Version) -> Option<(Behind, bool)> {
    if latest.cmp_precedence(current) != Ordering::Greater {
        return None;
    }
    let level = if latest.major != current.major {
        Behind::Major
    } else if latest.minor != current.minor {
        Behind::Minor
    } else {
        Behind::Patch
    };
    let breaking = if current.major > 0 {
        latest.major != current.major
    } else if current.minor > 0 {
        latest.major != 0 || latest.minor != current.minor
    } else {
        // `^0.0.3` allows 0.0.3 only.
        true
    };
    Some((level, breaking))
}

fn from_crates_io(source: &str) -> bool {
    source.contains("github.com/rust-lang/crates.io-index") || source.contains("index.crates.io")
}

fn from_npm_registry(source: Option<&str>) -> bool {
    // No `resolved`: an older lockfile, from the registry. A Git or local package says so.
    source.is_none_or(|s| s.starts_with("http://") || s.starts_with("https://"))
}

fn get(agent: &ureq::Agent, url: &str, accept: &str) -> Result<Option<String>, String> {
    match agent
        .get(url)
        .header("Accept", accept)
        .header(
            "User-Agent",
            "runix-outdated (https://github.com/maxlestage/RUNIX)",
        )
        .call()
    {
        Ok(mut response) => response
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map(Some)
            .map_err(|e| format!("{url}: {e}")),
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(e) => Err(format!("{url}: {e}")),
    }
}

/// The latest version of one package (`Ok(None)`: its registry does not know it).
fn look_up(
    agent: &ureq::Agent,
    registries: &Registries,
    c: &Component,
    current: &Version,
) -> Result<Option<Version>, String> {
    match c.ecosystem {
        "cargo" => {
            let url = format!(
                "{}/{}",
                registries.crates_index.trim_end_matches('/'),
                index_path(&c.name)
            );
            Ok(get(agent, &url, "text/plain")?.and_then(|file| latest_in_index(current, &file)))
        }
        _ => {
            // A scoped name keeps its `@`; its `/` is encoded.
            let url = format!(
                "{}/{}",
                registries.npm.trim_end_matches('/'),
                c.name.replace('/', "%2F")
            );
            let Some(body) = get(agent, &url, "application/vnd.npm.install-v1+json")? else {
                return Ok(None);
            };
            let doc: Value = serde_json::from_str(&body).map_err(|e| format!("{url}: {e}"))?;
            let tagged = doc["dist-tags"]["latest"]
                .as_str()
                .and_then(|v| Version::parse(v).ok());
            // The `latest` tag, unless the package is on a pre-release: then the latest
            // of all its versions.
            Ok(match tagged {
                Some(v) if current.pre.is_empty() => Some(v),
                tagged => latest(
                    current,
                    doc["versions"]
                        .as_object()
                        .into_iter()
                        .flat_map(|m| m.keys().map(String::as_str)),
                )
                .or(tagged),
            })
        }
    }
}

/// The latest version of each package (asked eight at a time), in the order given.
pub fn outdated(components: &[Component], registries: &Registries) -> Result<Vec<Package>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(true)
        .build()
        .into();
    let one = |c: &Component| -> Result<Package, String> {
        let mut package = Package {
            purl: c.purl.clone(),
            ecosystem: c.ecosystem,
            name: c.name.clone(),
            version: c.version.clone(),
            latest: None,
            behind: None,
            breaking: false,
            note: None,
        };
        let asked = match c.ecosystem {
            "cargo" => c.source.as_deref().is_some_and(from_crates_io),
            "npm" => from_npm_registry(c.source.as_deref()),
            _ => false,
        };
        if !asked {
            package.note = Some(match c.ecosystem {
                "cargo" => "not from crates.io".into(),
                "npm" => "not from the npm registry".into(),
                other => format!("{other} packages are not looked up"),
            });
            return Ok(package);
        }
        let Ok(current) = Version::parse(&c.version) else {
            package.note = Some(format!("{}: not a semantic version", c.version));
            return Ok(package);
        };
        match look_up(&agent, registries, c, &current)? {
            Some(latest) => {
                if let Some((level, breaking)) = behind(&current, &latest) {
                    package.behind = Some(level);
                    package.breaking = breaking;
                }
                package.latest = Some(latest.to_string());
            }
            None => package.note = Some("not found in its registry".into()),
        }
        Ok(package)
    };
    let chunk = components.len().div_ceil(8).max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = components
            .chunks(chunk)
            .map(|part| scope.spawn(move || part.iter().map(one).collect::<Result<Vec<_>, _>>()))
            .collect();
        let mut out = Vec::with_capacity(components.len());
        for worker in workers {
            out.extend(
                worker
                    .join()
                    .map_err(|_| "a lookup panicked".to_owned())??,
            );
        }
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn where_a_crate_is_in_a_sparse_index() {
        assert_eq!(index_path("a"), "1/a");
        assert_eq!(index_path("cc"), "2/cc");
        assert_eq!(index_path("syn"), "3/s/syn");
        assert_eq!(index_path("Serde"), "se/rd/serde");
        assert_eq!(index_path("serde_json"), "se/rd/serde_json");
    }

    #[test]
    fn the_latest_version_leaves_out_yanked_ones_and_pre_releases() {
        let file = [
            r#"{"name":"x","vers":"1.0.0","yanked":false}"#,
            r#"{"name":"x","vers":"1.4.0","yanked":false}"#,
            r#"{"name":"x","vers":"1.10.0","yanked":true}"#,
            r#"{"name":"x","vers":"2.0.0-rc.1","yanked":false}"#,
            r#"{"name":"x","vers":"1.4.1+build.7","yanked":false}"#,
        ]
        .join("\n");
        // 1.10.0 is yanked: 1.4.1, compared as numbers (not 1.10 < 1.4 as text).
        assert_eq!(
            latest_in_index(&v("1.0.0"), &file),
            Some(v("1.4.1+build.7"))
        );
        // A package on a pre-release may move to a newer one.
        assert_eq!(
            latest_in_index(&v("2.0.0-beta.2"), &file),
            Some(v("2.0.0-rc.1"))
        );
        assert_eq!(latest_in_index(&v("1.0.0"), ""), None);
    }

    #[test]
    fn how_far_behind_and_whether_it_breaks() {
        let b = |current: &str, latest: &str| behind(&v(current), &v(latest));
        assert_eq!(b("1.2.3", "1.2.3"), None);
        assert_eq!(b("1.2.3", "1.2.0"), None);
        assert_eq!(b("1.2.3", "1.2.4"), Some((Behind::Patch, false)));
        assert_eq!(b("1.2.3", "1.9.0"), Some((Behind::Minor, false)));
        assert_eq!(b("1.2.3", "2.0.0"), Some((Behind::Major, true)));
        // Below 1.0.0, another minor is breaking, as a caret requirement says.
        assert_eq!(b("0.4.1", "0.4.7"), Some((Behind::Patch, false)));
        assert_eq!(b("0.4.1", "0.5.0"), Some((Behind::Minor, true)));
        assert_eq!(b("0.0.3", "0.0.4"), Some((Behind::Patch, true)));
        assert_eq!(b("2.0.0-rc.1", "2.0.0"), Some((Behind::Patch, false)));
    }
}
