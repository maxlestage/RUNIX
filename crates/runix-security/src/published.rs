//! What the registries of the languages whose versions are not all semantic publish of a
//! package: its latest version, and what its authors say of the one in use. Python, Go,
//! Ruby, Maven and NuGet are asked of deps.dev; PHP, Dart, Elixir, JSR and CocoaPods of
//! their registry.

use std::cmp::Ordering;

use serde_json::Value;

use crate::Component;
use crate::outdated::{Behind, Registries, Risk};
use crate::sources::{is_private_module, part};

/// What is published of a package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Published {
    pub latest: Option<String>,
    pub risks: Vec<Risk>,
}

/// The numbers of a version, and whether it comes before the one of these numbers:
/// `v2.2.3.1`, `1!2.0`, `5.0.0.RELEASE`, `3.0.0rc1`.
fn numbers(version: &str) -> Option<(Vec<u64>, bool)> {
    let text = version.trim();
    let text = text.split_once('!').map_or(text, |(_, rest)| rest);
    let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
    let text = text.split('+').next()?;
    let end = (text.find(|c: char| !c.is_ascii_digit() && c != '.')).unwrap_or(text.len());
    let (digits, word) = text.split_at(end);
    let mut found = Vec::new();
    for number in digits.split('.').filter(|n| !n.is_empty()) {
        found.push(number.parse().ok()?);
    }
    let word = word
        .trim_start_matches(['-', '.', '_'])
        .to_ascii_lowercase();
    let word: &str = &word[..(word.find(|c: char| !c.is_ascii_alphabetic())).unwrap_or(word.len())];
    let before = matches!(
        word,
        "a" | "alpha"
            | "b"
            | "beta"
            | "c"
            | "cr"
            | "rc"
            | "pre"
            | "preview"
            | "dev"
            | "m"
            | "milestone"
            | "snapshot"
            | "canary"
            | "nightly"
            | "next"
    );
    (!found.is_empty()).then_some((found, before))
}

/// Which of two versions comes first; none when one of them is no version.
fn compared(a: &str, b: &str) -> Option<Ordering> {
    let ((a, a_before), (b, b_before)) = (numbers(a)?, numbers(b)?);
    let at = |all: &[u64], i: usize| all.get(i).copied().unwrap_or(0);
    let numbers = (0..a.len().max(b.len())).map(|i| at(&a, i).cmp(&at(&b, i)));
    Some(
        numbers
            .fold(Ordering::Equal, Ordering::then)
            .then(b_before.cmp(&a_before)),
    )
}

/// How far behind `latest` a version is, and whether going there is out of the range of a
/// caret requirement; none when it is not behind.
pub(crate) fn behind(current: &str, latest: &str) -> Option<(Behind, bool)> {
    if compared(current, latest)? != Ordering::Less {
        return None;
    }
    let first = |version: &str| {
        let (all, _) = numbers(version)?;
        let at = |i: usize| all.get(i).copied().unwrap_or(0);
        Some((at(0), at(1)))
    };
    let (now, then) = (first(current)?, first(latest)?);
    Some(match (now, then) {
        _ if now.0 != then.0 => (Behind::Major, true),
        _ if now.1 != then.1 => (Behind::Minor, now.0 == 0),
        // `^0.0.3` allows 0.0.3 only.
        _ => (Behind::Patch, now == (0, 0)),
    })
}

fn same(a: &str, b: &str) -> bool {
    let bare = |v: &str| v.trim_start_matches(['v', 'V']).to_ascii_lowercase();
    bare(a) == bare(b)
}

/// The latest of some versions, one that comes before another left out.
fn latest<'a>(versions: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    versions
        .filter(|v| numbers(v).is_some_and(|(_, before)| !before))
        .reduce(|a, b| match compared(a, b) {
            Some(Ordering::Less) => b,
            _ => a,
        })
}

fn of_deps_dev(package: &Value, version: &str) -> Published {
    let all = || package["versions"].as_array().into_iter().flatten();
    let at = |v: &Value| v["versionKey"]["version"].as_str().map(str::to_owned);
    let this = all().find(|v| at(v).is_some_and(|v| same(&v, version)));
    // That of Maven may be one that comes before another (`3.0.0-beta2`).
    let said = all().find(|v| v["isDefault"] == true).and_then(at);
    // Or one of a date, older than all the others (`20040616`).
    let dated = |v: &str| numbers(v).is_some_and(|(all, _)| all[0] >= 10_000_000);
    let said = said
        .filter(|v| numbers(v).is_some_and(|(_, before)| !before) && dated(v) == dated(version));
    let kept: Vec<String> = (all().filter(|v| v["isDeprecated"] != true))
        .filter_map(at)
        .filter(|v| dated(v) == dated(version))
        .collect();
    // One that is not there may be too recent for deps.dev: nothing is said of it.
    let risks = this.filter(|v| v["isDeprecated"] == true).map(|v| {
        let why = v["deprecatedReason"].as_str().unwrap_or_default().trim();
        Risk::Deprecated(
            if why.is_empty() {
                "by its authors"
            } else {
                why
            }
            .to_owned(),
        )
    });
    Published {
        latest: said.or_else(|| latest(kept.iter().map(String::as_str)).map(str::to_owned)),
        risks: risks.into_iter().collect(),
    }
}

fn of_packagist(name: &str, answer: &Value, version: &str) -> Published {
    let all = answer["packages"][name].as_array();
    let all = || {
        all.into_iter()
            .flatten()
            .filter_map(|v| v["version"].as_str())
    };
    let mut risks = Vec::new();
    if !all().any(|v| same(v, version)) {
        risks.push(Risk::Missing);
    }
    // Said once, with the first of them, and `true` or the package to take instead.
    match &answer["packages"][name][0]["abandoned"] {
        Value::Bool(true) => risks.push(Risk::Deprecated("abandoned".to_owned())),
        Value::String(other) => {
            risks.push(Risk::Deprecated(format!("abandoned, {other} is suggested")));
        }
        _ => {}
    }
    Published {
        latest: latest(all()).map(str::to_owned),
        risks,
    }
}

fn of_pub(package: &Value, version: &str) -> Published {
    let mut all = package["versions"].as_array().into_iter().flatten();
    let mut risks = Vec::new();
    match all.find(|v| v["version"] == *version) {
        None => risks.push(Risk::Missing),
        Some(v) if v["retracted"] == true => {
            risks.push(Risk::Deprecated("retracted by its authors".to_owned()));
        }
        Some(_) => {}
    }
    if package["isDiscontinued"] == true {
        let other = package["replacedBy"].as_str().filter(|o| !o.is_empty());
        let other = other.map_or(String::new(), |o| format!(", {o} is suggested"));
        risks.push(Risk::Deprecated(format!("discontinued{other}")));
    }
    Published {
        latest: package["latest"]["version"].as_str().map(str::to_owned),
        risks,
    }
}

fn of_hex(package: &Value, version: &str) -> Published {
    let mut all = package["releases"].as_array().into_iter().flatten();
    let mut risks = Vec::new();
    if !all.any(|v| v["version"] == *version) {
        risks.push(Risk::Missing);
    }
    let retired = &package["retirements"][version];
    if retired.is_object() {
        let words = ["reason", "message"].map(|k| retired[k].as_str().unwrap_or_default());
        let words: Vec<&str> = words.into_iter().filter(|w| !w.is_empty()).collect();
        risks.push(Risk::Deprecated(format!("retired: {}", words.join(", "))));
    }
    let stable = package["latest_stable_version"].as_str();
    Published {
        latest: stable.map(str::to_owned),
        risks,
    }
}

fn of_jsr(package: &Value, version: &str) -> Published {
    let risks = match &package["versions"][version] {
        Value::Null => vec![Risk::Missing],
        v if v["yanked"] == true => vec![Risk::Yanked],
        _ => Vec::new(),
    };
    Published {
        latest: package["latest"].as_str().map(str::to_owned),
        risks,
    }
}

/// A pod: all its versions, and the description of the one in use, that says whether it is
/// deprecated.
fn of_pod(pod: &Value, described: Option<&Value>, version: &str) -> Published {
    let all =
        || (pod["versions"].as_array().into_iter().flatten()).filter_map(|v| v["name"].as_str());
    let mut risks = Vec::new();
    if !all().any(|v| v == version) {
        risks.push(Risk::Missing);
    }
    if let Some(described) = described {
        if let Some(other) = described["deprecated_in_favor_of"].as_str() {
            risks.push(Risk::Deprecated(format!("{other} is suggested")));
        } else if described["deprecated"] == true {
            risks.push(Risk::Deprecated("by its authors".to_owned()));
        }
    }
    Published {
        latest: latest(all()).map(str::to_owned),
        risks,
    }
}

/// Asks what is published of a package, with `get`; or why nothing is known of it.
pub(crate) fn asked(
    get: impl Fn(&str) -> Result<Option<Value>, String>,
    registries: &Registries,
    c: &Component,
) -> Result<Result<Published, String>, String> {
    let from = match c.ecosystem {
        "pypi" => "PyPI",
        "gem" => "rubygems.org",
        "composer" => "Packagist",
        "pub" => "pub.dev",
        "hex" => "hex.pm",
        "golang" | "maven" | "nuget" => "deps.dev",
        "jsr" => "jsr.io",
        "cocoapods" => "trunk.cocoapods.org",
        other => return Ok(Err(format!("{other} packages are not looked up"))),
    };
    // Its very name may be a secret, or that of another package there.
    if c.from_elsewhere().is_some() || c.ecosystem == "cocoapods" && c.source.is_some() {
        return Ok(Err(format!("not from {from}")));
    }
    if c.ecosystem == "golang" && is_private_module(&c.name) {
        return Ok(Err("a private module, not asked of deps.dev".to_owned()));
    }
    if !c.purl.contains('@') {
        return Ok(Err("at a commit, and at no version".to_owned()));
    }
    let at = |site: &str, path: String| format!("{}/{path}", site.trim_end_matches('/'));
    let name = part(&c.name);
    let systems = |system: &str| {
        at(
            &registries.deps_dev,
            format!("v3/systems/{system}/packages/{name}"),
        )
    };
    let url = match c.ecosystem {
        "pypi" => systems("pypi"),
        "gem" => systems("rubygems"),
        "golang" => systems("go"),
        "composer" => at(&registries.packagist, format!("p2/{}.json", c.name)),
        "pub" => at(&registries.pub_dev, format!("api/packages/{name}")),
        "hex" => at(&registries.hex, format!("api/packages/{name}")),
        // `@std/path`, its own `/` kept.
        "jsr" => at(&registries.jsr, format!("{}/meta.json", c.name)),
        "cocoapods" => at(&registries.cocoapods, format!("api/v1/pods/{name}")),
        system => systems(system),
    };
    let own = matches!(
        c.ecosystem,
        "composer" | "pub" | "hex" | "jsr" | "cocoapods"
    );
    let Some(answer) = get(&url)? else {
        return Ok(match own {
            true => Ok(Published {
                latest: None,
                risks: vec![Risk::Missing],
            }),
            false => Err("not on deps.dev".to_owned()),
        });
    };
    Ok(Ok(match c.ecosystem {
        "composer" => of_packagist(&c.name, &answer, &c.version),
        "pub" => of_pub(&answer, &c.version),
        "hex" => of_hex(&answer, &c.version),
        "jsr" => of_jsr(&answer, &c.version),
        "cocoapods" => {
            let described = get(&format!("{url}/specs/{}", part(&c.version)))?;
            of_pod(&answer, described.as_ref(), &c.version)
        }
        _ => of_deps_dev(&answer, &c.version),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_that_are_not_semantic() {
        for (a, b) in [
            ("1.0", "1.0.1"),
            ("2.2.3", "2.2.3.1"),
            ("v1.9.0", "1.10.0"),
            ("3.0.0rc1", "3.0.0"),
            ("1.0.0-beta.2", "1.0.0"),
            ("5.0.0.M1", "5.0.0.RELEASE"),
            ("2025.12.1", "2026.1"),
        ] {
            assert_eq!(compared(a, b), Some(Ordering::Less), "{a} {b}");
            assert_eq!(compared(b, a), Some(Ordering::Greater), "{b} {a}");
        }
        for (a, b) in [
            ("2.0", "2.0.0"),
            ("33.0.0-jre", "33.0.0-android"),
            ("v1.2.3", "1.2.3"),
            ("1.0.0+incompatible", "1.0.0"),
        ] {
            assert_eq!(compared(a, b), Some(Ordering::Equal), "{a} {b}");
        }
        assert_eq!(compared("main", "1.0"), None);
        assert_eq!(compared("99999999999999999999.1", "1.0"), None);
        assert_eq!(behind("1.2", "2.0"), Some((Behind::Major, true)));
        assert_eq!(behind("1.2", "1.3"), Some((Behind::Minor, false)));
        assert_eq!(behind("0.2.1", "0.3"), Some((Behind::Minor, true)));
        assert_eq!(behind("2.2.3", "2.2.3.1"), Some((Behind::Patch, false)));
        assert_eq!(behind("0.0.3", "0.0.4"), Some((Behind::Patch, true)));
        assert_eq!(behind("2.0", "1.9"), None);
    }

    #[test]
    fn what_jsr_and_cocoapods_say() {
        let path = json!({ "latest": "1.1.6", "versions": {
            "1.1.6": {}, "0.224.0": { "yanked": true } } });
        assert_eq!(of_jsr(&path, "0.224.0").risks, [Risk::Yanked]);
        assert_eq!(of_jsr(&path, "9.0.0").risks, [Risk::Missing]);
        let found = of_jsr(&path, "1.1.6");
        assert_eq!(
            (found.latest.as_deref(), &*found.risks),
            (Some("1.1.6"), &[][..])
        );

        let pod = json!({ "versions": [
            { "name": "4.0.1" }, { "name": "1.0RC1" }, { "name": "3.2.1" }, { "name": "5.0-beta" } ] });
        let found = of_pod(
            &pod,
            Some(&json!({ "deprecated_in_favor_of": "Alamofire" })),
            "3.2.1",
        );
        assert_eq!(found.latest.as_deref(), Some("4.0.1"));
        assert_eq!(
            found.risks,
            [Risk::Deprecated("Alamofire is suggested".into())]
        );
        assert_eq!(of_pod(&pod, None, "3.0.0").risks, [Risk::Missing]);
        let described = json!({ "deprecated": true });
        assert_eq!(
            of_pod(&pod, Some(&described), "4.0.1").risks,
            [Risk::Deprecated("by its authors".into())]
        );
    }

    #[test]
    fn what_the_registries_say() {
        let why = |p: &Published| p.risks.iter().map(Risk::describe).collect::<Vec<_>>();
        let packagist = json!({ "packages": { "a/b": [
            { "version": "3.0.0-RC1", "abandoned": "c/d" }, { "version": "v2.10.0" }, { "version": "v2.9.0" }
        ] } });
        let found = of_packagist("a/b", &packagist, "2.9.0");
        assert_eq!(found.latest.as_deref(), Some("v2.10.0"));
        assert_eq!(why(&found), ["deprecated: abandoned, c/d is suggested"]);
        let found = of_packagist("a/b", &packagist, "2.8.0");
        assert_eq!(found.risks[0], Risk::Missing);

        let dart = json!({ "latest": { "version": "1.1.0" }, "isDiscontinued": true,
            "versions": [{ "version": "1.0.0", "retracted": true }, { "version": "1.1.0" }] });
        let found = of_pub(&dart, "1.0.0");
        let both = [
            "deprecated: retracted by its authors",
            "deprecated: discontinued",
        ];
        assert_eq!(why(&found), both);

        let hex = json!({ "latest_stable_version": "2.9.0", "releases": [{ "version": "2.2.0" }],
            "retirements": { "2.2.0": { "reason": "invalid", "message": "Broken" } } });
        let found = of_hex(&hex, "2.2.0");
        assert_eq!(why(&found), ["deprecated: retired: invalid, Broken"]);

        let deps_dev = json!({ "versions": [
            { "versionKey": { "version": "1.0" }, "isDeprecated": true, "deprecatedReason": "Unlisted" },
            { "versionKey": { "version": "2.0" }, "isDefault": true }] });
        let found = of_deps_dev(&deps_dev, "1.0");
        assert_eq!(found.latest.as_deref(), Some("2.0"));
        assert_eq!(why(&found), ["deprecated: Unlisted"]);
        let maven = json!({ "versions": [
            { "versionKey": { "version": "2.9.1" } }, { "versionKey": { "version": "2.25.3" } },
            { "versionKey": { "version": "2.26.0" }, "isDeprecated": true },
            { "versionKey": { "version": "3.0.0-beta2" }, "isDefault": true }] });
        let found = of_deps_dev(&maven, "2.14.1");
        assert_eq!(found.latest.as_deref(), Some("2.25.3"));
        let old = json!({ "versions": [
            { "versionKey": { "version": "3.2.2" } },
            { "versionKey": { "version": "20040616" }, "isDefault": true }] });
        assert_eq!(of_deps_dev(&old, "3.2.1").latest.as_deref(), Some("3.2.2"));
        // Too recent for deps.dev, maybe.
        assert_eq!(why(&of_deps_dev(&deps_dev, "2.1")), Vec::<String>::new());
    }
}
