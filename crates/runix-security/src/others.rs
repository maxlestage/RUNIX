//! The lockfiles of Rythme, CocoaPods, Conan and Helm. As in [`crate::languages`], a
//! version of a format that is not known is an error with its number, and what belongs to
//! the project itself is no third-party package.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::Component;
use crate::formats::{encoded, sorted, text, yaml};

/// `github.com/acme/tool`, whatever the way to it: `git@github.com:acme/tool.git`.
pub(crate) fn place(address: &str) -> String {
    let url = address.split_once("://").map_or(address, |(_, rest)| rest);
    let url = url.split_once('@').map_or(url, |(_, rest)| rest);
    let url = url.trim_end_matches('/');
    url.strip_suffix(".git")
        .unwrap_or(url)
        .replacen(':', "/", 1)
        .trim_start_matches('/')
        .to_owned()
}

/// `rythme.lock`: the packages of a registry, at a version and with the checksum of their
/// archive; those of an index or of Git, at a commit.
pub fn rythme_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock: toml::Table =
        toml::from_str(file).map_err(|e| format!("rythme.lock: {}", e.message()))?;
    if let Some(other) = lock.keys().find(|key| *key != "package") {
        return Err(format!("rythme.lock: `{other}` is not known there"));
    }
    let mut out = Vec::new();
    let packages = lock.get("package").and_then(toml::Value::as_array);
    for package in packages.into_iter().flatten() {
        let said = |key: &str| package.get(key).and_then(toml::Value::as_str);
        let name = said("name").ok_or("rythme.lock: a package without a name")?;
        let missing = |what: &str| format!("rythme.lock: {name} has no {what}");
        let sum = said("checksum").and_then(|sum| sum.strip_prefix("sha256:"));
        let sum = sum.map(|sum| ("SHA-256", sum.to_owned()));
        out.push(if let Some(registry) = said("registry") {
            let version = said("version").ok_or_else(|| missing("version"))?;
            Component {
                ecosystem: "rythme",
                purl: format!(
                    "pkg:generic/{}/{name}@{}",
                    place(registry),
                    encoded(version)
                ),
                name: name.to_owned(),
                version: version.to_owned(),
                unpinned: sum.is_none(),
                hash: sum,
                source: Some(registry.to_owned()),
                depends_on: Vec::new(),
            }
        } else {
            let git = said("git").ok_or_else(|| missing("address"))?;
            let commit = said("commit").ok_or_else(|| missing("commit"))?;
            Component {
                ecosystem: "rythme",
                name: name.to_owned(),
                version: (said("version").or(said("tag")))
                    .unwrap_or(commit)
                    .trim_start_matches('v')
                    .to_owned(),
                purl: format!("pkg:generic/{}@{commit}", place(git)),
                hash: sum,
                source: Some(format!("git+{git}#{commit}")),
                depends_on: Vec::new(),
                unpinned: false,
            }
        });
    }
    Ok(sorted(out))
}

/// `Podfile.lock`, of CocoaPods. The parts of a pod (`SDWebImage/Core`) are one package.
/// Its checksums are those of the descriptions of the pods, not of their code, that most
/// take at a tag: only one at a commit is pinned.
pub fn podfile_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock = yaml("Podfile.lock", file)?.into_iter().next();
    let lock = lock.ok_or("Podfile.lock: it is empty")?;
    // `COCOAPODS: 1.17.0` is there since 2014: without it, a part of another file.
    if text(&lock["COCOAPODS"]).is_none() {
        return Err("Podfile.lock: it is not one of CocoaPods".into());
    }
    // `SDWebImage/Core (5.19.0)`, `Alamofire (~> 5.9)`, `Alamofire`.
    let named = |said: &str| -> (String, Option<String>) {
        let (path, rest) = said.split_once(" (").unwrap_or((said, ""));
        let name = path.split('/').next().unwrap_or(path);
        let version = rest.strip_suffix(')').filter(|v| !v.is_empty());
        (name.to_owned(), version.map(str::to_owned))
    };
    let mut pods: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for pod in lock["PODS"].as_array().into_iter().flatten() {
        let (said, needs) = match pod {
            Value::String(said) => (said.as_str(), None),
            Value::Object(map) => match map.iter().next() {
                Some((said, needs)) => (said.as_str(), needs.as_array()),
                None => continue,
            },
            _ => return Err("Podfile.lock: a pod without a name".into()),
        };
        let (name, version) = named(said);
        let version = version.ok_or_else(|| format!("Podfile.lock: {name} has no version"))?;
        let pod = pods.entry(name).or_insert((version, Vec::new()));
        let needs = needs.into_iter().flatten().filter_map(Value::as_str);
        pod.1.extend(needs.map(|need| named(need).0));
    }
    let of_project = |name: &str| {
        let source = &lock["EXTERNAL SOURCES"][name];
        source[":path"].is_string() || source[":podspec"].is_string()
    };
    // Where its description comes from, when it is not the public repository: another
    // repository of descriptions, or an address of its own.
    let described = |name: &str| -> Option<String> {
        if let Some(at) = lock["EXTERNAL SOURCES"][name][":podspec"].as_str() {
            return Some(at.to_owned());
        }
        let (repository, _) = (lock["SPEC REPOS"].as_object()?.iter())
            .find(|(_, pods)| (pods.as_array().into_iter().flatten()).any(|pod| pod == name))?;
        let public = ["github.com/cocoapods/specs", "cdn.cocoapods.org"];
        let at = place(repository).to_lowercase();
        let of_trunk = repository == "trunk" || public.contains(&at.trim_end_matches('/'));
        (!of_trunk).then(|| repository.clone())
    };
    let purl = |name: &str, version: &str| format!("pkg:cocoapods/{name}@{}", encoded(version));
    let out = (pods.iter())
        .filter(|(name, _)| !lock["EXTERNAL SOURCES"][name.as_str()][":path"].is_string())
        .map(|(name, (version, needs))| {
            let at = &lock["CHECKOUT OPTIONS"][name.as_str()];
            let commit = at[":commit"].as_str();
            Component {
                ecosystem: "cocoapods",
                name: name.clone(),
                version: version.clone(),
                purl: purl(name, version),
                hash: None,
                source: match at[":git"].as_str() {
                    Some(url) => {
                        let at = commit.or(at[":tag"].as_str());
                        let at = at.map(|at| format!("#{at}")).unwrap_or_default();
                        Some(format!("git+{url}{at}"))
                    }
                    None => described(name),
                },
                depends_on: (needs.iter())
                    .filter(|need| *need != name && !of_project(need))
                    .filter_map(|need| Some(purl(need, &pods.get(need)?.0)))
                    .collect(),
                unpinned: commit.is_none(),
            }
        });
    Ok(sorted(out.collect()))
}

/// `conan.lock`, of Conan 2: each recipe at its revision, a checksum of what it says to
/// download and to build.
pub fn conan_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock: Value = serde_json::from_str(file).map_err(|e| format!("conan.lock: {e}"))?;
    let said = text(&lock["version"]).unwrap_or_default();
    if said != "0.5" {
        return Err(format!(
            "conan.lock: version `{said}` is not read (0.5, of Conan 2, is)"
        ));
    }
    let mut out = Vec::new();
    for kind in [
        "requires",
        "build_requires",
        "python_requires",
        "config_requires",
    ] {
        for need in lock[kind].as_array().into_iter().flatten() {
            // `zlib/1.3.1@user/channel#revision%time`; the packages built of it, in a list,
            // when they are locked too.
            let need = need[0].as_str().or(need.as_str());
            let need = need.ok_or("conan.lock: a package without a name")?;
            let (at, revision) = need.split_once('#').unwrap_or((need, ""));
            let revision = revision.split(['%', ':']).next().unwrap_or_default();
            let (at, owner) = at.split_once('@').unwrap_or((at, ""));
            let (name, version) = at
                .split_once('/')
                .ok_or_else(|| format!("conan.lock: `{need}` names no package"))?;
            // As package URLs have it: `?user=…&channel=…`.
            let owner = match owner.split_once('/') {
                Some((user, channel)) => format!("?channel={channel}&user={user}"),
                None if owner.is_empty() => String::new(),
                None => format!("?user={owner}"),
            };
            out.push(Component {
                ecosystem: "conan",
                name: name.to_owned(),
                version: version.to_owned(),
                purl: format!("pkg:conan/{name}@{}{owner}", encoded(version)),
                hash: None,
                source: None,
                depends_on: Vec::new(),
                unpinned: revision.is_empty(),
            });
        }
    }
    Ok(sorted(out))
}

/// `Chart.lock`, of Helm: the version of each chart, and no checksum of any.
pub fn chart_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock = yaml("Chart.lock", file)?.into_iter().next();
    let lock = lock.filter(|lock| lock["digest"].is_string());
    let lock = lock.ok_or("Chart.lock: it is not one of Helm")?;
    let mut out = Vec::new();
    for chart in lock["dependencies"].as_array().into_iter().flatten() {
        let name = chart["name"].as_str();
        let name = name.ok_or("Chart.lock: a chart without a name")?;
        let version =
            text(&chart["version"]).ok_or_else(|| format!("Chart.lock: {name} has no version"))?;
        let from = chart["repository"].as_str().unwrap_or_default();
        // In the project: `charts/`, or a folder beside it.
        if from.is_empty() || from.starts_with("file://") {
            continue;
        }
        // `@stable`, `alias:stable`: a name this machine gives it, known only there.
        let place = match from.split_once("://") {
            Some(_) => format!("{}/", place(from)),
            None => String::new(),
        };
        out.push(Component {
            ecosystem: "helm",
            name: name.to_owned(),
            purl: format!("pkg:generic/{place}{name}@{}", encoded(&version)),
            version,
            hash: None,
            source: Some(from.to_owned()),
            depends_on: Vec::new(),
            unpinned: true,
        });
    }
    Ok(sorted(out))
}
