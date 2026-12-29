//! The dependencies behind their latest version. For each package of the lockfiles,
//! the latest version its registry publishes, asked where its clients ask: the sparse
//! index of crates.io (as Cargo reads it, yanked versions left out) and the npm
//! registry (its `latest` tag, as `npm view` gives it); those of the other languages are
//! asked of deps.dev or of their registry ([`crate::published`]). A pre-release is the latest only
//! for a package already on a pre-release. How far behind a package is: `major`,
//! `minor` or `patch`, the first number of the version that differs, and whether the
//! update is `breaking`, that is out of the range a caret requirement (`^1.2.3`, the
//! default of Cargo and npm) allows: another major, or another minor below 1.0.0.
//!
//! The same answers tell the packages at risk ([`Risk`]): a version yanked from
//! crates.io, a version its npm registry marks deprecated, a package (or a version) its
//! registry no longer has, and an npm package that runs a script when installed.

use std::cmp::Ordering;
use std::time::Duration;

use semver::Version;
use serde_json::Value;

use crate::{Component, published};

/// Where the registries are asked.
#[derive(Clone, Debug)]
pub struct Registries {
    /// The sparse index of crates.io.
    pub crates_index: String,
    /// The npm registry.
    pub npm: String,
    /// deps.dev, for the packages of Python, Go, Ruby, Maven and NuGet.
    pub deps_dev: String,
    /// The registry of Composer.
    pub packagist: String,
    /// That of Dart.
    pub pub_dev: String,
    /// That of Elixir and Erlang.
    pub hex: String,
    /// That of the packages `jsr:` of Deno.
    pub jsr: String,
    /// That of the public pods of CocoaPods.
    pub cocoapods: String,
}

impl Default for Registries {
    fn default() -> Self {
        Registries {
            crates_index: "https://index.crates.io".into(),
            npm: "https://registry.npmjs.org".into(),
            deps_dev: "https://api.deps.dev".into(),
            packagist: crate::languages::PACKAGIST.into(),
            pub_dev: "https://pub.dev".into(),
            hex: "https://hex.pm".into(),
            jsr: "https://jsr.io".into(),
            cocoapods: "https://trunk.cocoapods.org".into(),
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
    /// What makes the version in use a risk.
    pub risks: Vec<Risk>,
}

/// What makes the version of a package in use a risk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    /// Yanked from crates.io or from JSR: its authors withdrew it.
    Yanked,
    /// Its registry no longer has the package, or this version of it.
    Missing,
    /// Marked deprecated in its registry (or abandoned, or retracted), with the message of
    /// its authors.
    Deprecated(String),
    /// Runs a script when installed (`preinstall`, `install`, `postinstall`, or a
    /// native build).
    InstallScript,
}

impl Risk {
    /// `high`, `medium` or `low`.
    pub fn level(&self) -> &'static str {
        match self {
            Risk::Yanked | Risk::Missing => "high",
            Risk::Deprecated(_) => "medium",
            Risk::InstallScript => "low",
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Risk::Yanked => "yanked",
            Risk::Missing => "missing",
            Risk::Deprecated(_) => "deprecated",
            Risk::InstallScript => "install-script",
        }
    }

    /// In a few words.
    pub fn describe(&self) -> String {
        match self {
            Risk::Yanked => "yanked from its registry".into(),
            Risk::Missing => "no longer in its registry".into(),
            Risk::Deprecated(why) => format!("deprecated: {why}"),
            Risk::InstallScript => "runs a script when installed".into(),
        }
    }
}

/// What a registry says of a package: its latest version, and of the version in use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub latest: Option<Version>,
    pub risks: Vec<Risk>,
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

/// What the file of a crate in a sparse index says of the version in use.
pub fn found_in_index(current: &Version, file: &str) -> Found {
    let entries: Vec<Value> = file
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let this = entries.iter().find(|e| {
        e["vers"]
            .as_str()
            .and_then(|v| Version::parse(v).ok())
            .is_some_and(|v| &v == current)
    });
    let risks = match this {
        None => vec![Risk::Missing],
        Some(e) if e["yanked"].as_bool() == Some(true) => vec![Risk::Yanked],
        Some(_) => Vec::new(),
    };
    Found {
        latest: latest_in_index(current, file),
        risks,
    }
}

/// What an npm registry document (abbreviated or full) says of the version in use.
pub fn found_in_npm(current: &Version, doc: &Value) -> Found {
    let versions = doc["versions"].as_object();
    let tagged = doc["dist-tags"]["latest"]
        .as_str()
        .and_then(|v| Version::parse(v).ok());
    // The `latest` tag, unless the package is on a pre-release: then the latest of all
    // its versions.
    let latest = match tagged {
        Some(v) if current.pre.is_empty() => Some(v),
        tagged => latest(
            current,
            versions
                .into_iter()
                .flat_map(|m| m.keys().map(String::as_str)),
        )
        .or(tagged),
    };
    let this = versions.and_then(|m| {
        m.iter().find_map(|(v, meta)| {
            Version::parse(v)
                .ok()
                .filter(|v| v == current)
                .map(|_| meta)
        })
    });
    let mut risks = Vec::new();
    match this {
        None => risks.push(Risk::Missing),
        Some(meta) => {
            if let Some(why) = meta["deprecated"].as_str().filter(|w| !w.is_empty()) {
                risks.push(Risk::Deprecated(why.to_owned()));
            }
            let scripts = &meta["scripts"];
            if meta["hasInstallScript"].as_bool() == Some(true)
                || ["preinstall", "install", "postinstall"]
                    .iter()
                    .any(|k| scripts[*k].is_string())
            {
                risks.push(Risk::InstallScript);
            }
        }
    }
    Found { latest, risks }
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
    let answer = crate::again::patiently(|| {
        agent
            .get(url)
            .header("Accept", accept)
            .header(
                "User-Agent",
                "runix-outdated (https://github.com/maxlestage/RUNIX)",
            )
            .call()?
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
    });
    match answer {
        Ok(body) => Ok(Some(body)),
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(e) => Err(format!("{url}: {e}")),
    }
}

/// What the registry of one package says of it (`Ok(None)`: it does not know it).
fn look_up(
    agent: &ureq::Agent,
    registries: &Registries,
    c: &Component,
    current: &Version,
) -> Result<Option<Found>, String> {
    match c.ecosystem {
        "cargo" => {
            let url = format!(
                "{}/{}",
                registries.crates_index.trim_end_matches('/'),
                index_path(&c.name)
            );
            Ok(get(agent, &url, "text/plain")?.map(|file| found_in_index(current, &file)))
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
            Ok(Some(found_in_npm(current, &doc)))
        }
    }
}

/// The latest version of each package and what makes it a risk (asked eight at a time),
/// in the order given.
pub fn outdated(components: &[Component], registries: &Registries) -> Result<Vec<Package>, String> {
    let agent: ureq::Agent = crate::again::config()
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
            risks: Vec::new(),
        };
        if !matches!(c.ecosystem, "cargo" | "npm") {
            let json = |url: &str| -> Result<Option<Value>, String> {
                let body = get(&agent, url, "application/json")?;
                body.map(|body| serde_json::from_str(&body).map_err(|e| format!("{url}: {e}")))
                    .transpose()
            };
            match published::asked(json, registries, c)? {
                Ok(found) => {
                    let far =
                        (found.latest.as_deref()).and_then(|l| published::behind(&c.version, l));
                    if let Some((level, breaking)) = far {
                        package.behind = Some(level);
                        package.breaking = breaking;
                    }
                    if found.risks.contains(&Risk::Missing) {
                        package.note = Some("not found in its registry".into());
                    }
                    package.latest = found.latest;
                    package.risks = found.risks;
                }
                Err(why) => package.note = Some(why),
            }
            return Ok(package);
        }
        let asked = match c.ecosystem {
            "cargo" => c.source.as_deref().is_some_and(from_crates_io),
            "npm" => from_npm_registry(c.source.as_deref()),
            _ => false,
        };
        if !asked {
            package.note = Some(match c.ecosystem {
                "cargo" => "not from crates.io".into(),
                _ => "not from the npm registry".into(),
            });
            return Ok(package);
        }
        let Ok(current) = Version::parse(&c.version) else {
            package.note = Some(format!("{}: not a semantic version", c.version));
            return Ok(package);
        };
        match look_up(&agent, registries, c, &current)? {
            Some(found) => {
                if let Some(latest) = found.latest {
                    if let Some((level, breaking)) = behind(&current, &latest) {
                        package.behind = Some(level);
                        package.breaking = breaking;
                    }
                    package.latest = Some(latest.to_string());
                }
                package.risks = found.risks;
            }
            None => {
                package.note = Some("not found in its registry".into());
                package.risks = vec![Risk::Missing];
            }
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
    fn a_version_yanked_or_gone_from_the_index_is_a_risk() {
        let file = [
            r#"{"name":"x","vers":"1.0.0","yanked":false}"#,
            r#"{"name":"x","vers":"1.0.1","yanked":true}"#,
            r#"{"name":"x","vers":"1.1.0","yanked":false}"#,
        ]
        .join("\n");
        assert_eq!(
            found_in_index(&v("1.0.1"), &file),
            Found {
                latest: Some(v("1.1.0")),
                risks: vec![Risk::Yanked]
            }
        );
        assert!(found_in_index(&v("1.0.0"), &file).risks.is_empty());
        assert_eq!(found_in_index(&v("0.9.0"), &file).risks, [Risk::Missing]);
    }

    #[test]
    fn a_deprecated_version_and_an_install_script_are_risks() {
        let doc: Value = serde_json::from_str(
            r#"{"dist-tags":{"latest":"3.0.0"},"versions":{
                "1.0.0":{"deprecated":"use 3"},
                "2.0.0":{"hasInstallScript":true},
                "2.1.0":{"scripts":{"postinstall":"node build.js","test":"jest"}},
                "3.0.0":{"deprecated":""}
            }}"#,
        )
        .unwrap();
        let risks = |version: &str| found_in_npm(&v(version), &doc).risks;
        assert_eq!(risks("1.0.0"), [Risk::Deprecated("use 3".into())]);
        assert_eq!(risks("2.0.0"), [Risk::InstallScript]);
        assert_eq!(risks("2.1.0"), [Risk::InstallScript]);
        // An empty message lifts a deprecation, as npm does.
        assert!(risks("3.0.0").is_empty());
        assert_eq!(risks("0.1.0"), [Risk::Missing]);
        assert_eq!(found_in_npm(&v("1.0.0"), &doc).latest, Some(v("3.0.0")));
        assert_eq!(Risk::Yanked.level(), "high");
        assert_eq!(Risk::Deprecated(String::new()).level(), "medium");
        assert_eq!(Risk::InstallScript.level(), "low");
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
