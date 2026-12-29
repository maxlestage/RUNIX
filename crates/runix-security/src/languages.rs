//! The lockfiles of Bundler, Composer, NuGet, Gradle, Pipenv, pdm, Bun, Deno, SwiftPM,
//! Dart and Mix, and the standard one of Python (`pylock.toml`). As in [`crate::formats`], a version
//! of a format that is not known is an error with its number, never a shorter list; and
//! what belongs to the project itself is no third-party package.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::formats::{
    encoded, field, npm, only_hash, purl_python, python_name, python_packages, sorted, split, text,
    unpinned, yaml,
};
use crate::{Component, integrity, purl_npm};

fn json(file: &str, text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("{file}: {e}"))
}

/// A commit, whole.
fn commit(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `Gemfile.lock` (`gems.locked`), of Bundler.
pub fn gemfile_lock(file: &str) -> Result<Vec<Component>, String> {
    #[derive(Default)]
    struct Gem {
        /// Those that are compiled come once for each platform.
        hashes: Vec<Option<String>>,
        source: Option<String>,
        needs: Vec<String>,
    }
    let wrong = |n: usize| format!("Gemfile.lock: line {} is not one of Bundler", n + 1);
    // `nokogiri (1.13.0-x86_64-linux)`: its platform is after its version, which has no `-`.
    let named = |line: &str| -> Option<(String, String, String)> {
        let (name, rest) = line.trim().split_once(" (")?;
        let (at, rest) = rest.split_once(')')?;
        let version = at.split('-').next()?;
        Some((name.to_owned(), version.to_owned(), rest.trim().to_owned()))
    };
    let mut gems: BTreeMap<(String, String), Gem> = BTreeMap::new();
    let mut section = "";
    let mut remotes: Vec<&str> = Vec::new();
    let mut revision = None;
    let mut last = None;
    let mut sections = 0;
    for (n, line) in file.lines().enumerate() {
        let said = line.trim();
        if said.is_empty() {
            continue;
        }
        let depth = line.len() - line.trim_start().len();
        if depth == 0 {
            if matches!(said, "<<<<<<<" | "=======" | ">>>>>>>") || said.starts_with("<<<<<<< ") {
                return Err("Gemfile.lock: a merge is not finished in it".into());
            }
            section = said;
            sections += usize::from(section == "GEM" || section == "DEPENDENCIES");
            remotes.clear();
            revision = None;
            continue;
        }
        match (section, depth) {
            // Of the project: a folder of it.
            ("PATH", _) => {}
            ("GEM" | "GIT" | "PLUGIN SOURCE", 2) => {
                if let Some(remote) = said.strip_prefix("remote: ") {
                    remotes.push(remote);
                } else if let Some(at) = said.strip_prefix("revision: ") {
                    revision = Some(at);
                }
            }
            ("GEM" | "GIT" | "PLUGIN SOURCE", 4) => {
                let (name, version, _) = named(said).ok_or_else(|| wrong(n))?;
                let source = match (section, revision) {
                    ("GIT", Some(at)) => remotes.first().map(|r| format!("git+{r}#{at}")),
                    // Of several, which one is not said: maybe the one that is not public.
                    _ => (remotes.iter())
                        .find(|r| !r.contains("//rubygems.org"))
                        .or(remotes.first())
                        .map(|r| (*r).to_owned()),
                };
                let gem = gems.entry((name.clone(), version.clone())).or_default();
                gem.source = source;
                last = Some((name, version));
            }
            ("GEM" | "GIT" | "PLUGIN SOURCE", 6) => {
                let gem = last.as_ref().and_then(|last| gems.get_mut(last));
                let gem = gem.ok_or_else(|| wrong(n))?;
                gem.needs.extend(said.split(" (").next().map(str::to_owned));
            }
            ("CHECKSUMS", _) => {
                let (name, version, sums) = named(said).ok_or_else(|| wrong(n))?;
                if let Some(gem) = gems.get_mut(&(name, version)) {
                    let sum = (sums.split(',')).find_map(|s| s.trim().strip_prefix("sha256="));
                    gem.hashes.push(sum.map(str::to_owned));
                }
            }
            _ => {}
        }
    }
    if sections == 0 {
        return Err("Gemfile.lock: it holds nothing".into());
    }
    let purl = |name: &str, version: &str| format!("pkg:gem/{name}@{version}");
    let known: BTreeMap<String, String> = (gems.keys())
        .map(|(name, version)| (name.clone(), purl(name, version)))
        .collect();
    let out = gems.into_iter().map(|((name, version), gem)| {
        let git = gem.source.as_deref().is_some_and(|s| s.starts_with("git+"));
        let whole = !gem.hashes.is_empty() && gem.hashes.iter().all(Option::is_some);
        Component {
            ecosystem: "gem",
            purl: purl(&name, &version),
            hash: match &*gem.hashes {
                [Some(sum)] => Some(("SHA-256", sum.clone())),
                _ => None,
            },
            source: gem.source,
            depends_on: (gem.needs.iter())
                .filter_map(|n| known.get(n).cloned())
                .collect(),
            unpinned: !whole && !git,
            name,
            version,
        }
    });
    Ok(sorted(out.collect()))
}

/// Where the packages of Composer come from when it is told nothing else.
pub(crate) const PACKAGIST: &str = "https://repo.packagist.org/";

/// The packages of a `composer.lock`, those of development too.
fn composer_packages(file: &str) -> Result<Vec<Value>, String> {
    let lock = json("composer.lock", file)?;
    let mut all = Vec::new();
    for key in ["packages", "packages-dev"] {
        match &lock[key] {
            Value::Array(packages) => all.extend(packages.iter().cloned()),
            Value::Null if key == "packages-dev" => {}
            _ => return Err(format!("composer.lock: no `{key}`")),
        }
    }
    // A folder of the project.
    all.retain(|p| p["dist"]["type"] != "path");
    Ok(all)
}

fn composer_purl(package: &Value) -> Option<(String, String, String)> {
    let name = package["name"].as_str()?.to_lowercase();
    let version = text(&package["version"])?;
    // A branch is no version: nothing is known of it by its name.
    let branch = version.starts_with("dev-") || version.ends_with("-dev");
    let purl = match branch {
        true => format!("pkg:composer/{name}"),
        false => format!("pkg:composer/{name}@{}", encoded(&version)),
    };
    Some((name, version, purl))
}

/// `composer.lock`, of Composer.
pub fn composer_lock(file: &str) -> Result<Vec<Component>, String> {
    let packages = composer_packages(file)?;
    let mut known: HashMap<String, String> = HashMap::new();
    for package in &packages {
        let (name, _, purl) =
            composer_purl(package).ok_or("composer.lock: a package without a name or a version")?;
        known.insert(name, purl);
    }
    let out = packages.iter().filter_map(|package| {
        let (name, version, purl) = composer_purl(package)?;
        let (dist, git) = (&package["dist"], &package["source"]);
        let sum = dist["shasum"].as_str().filter(|s| !s.is_empty());
        let at = |from: &Value| from["reference"].as_str().is_some_and(commit);
        let public = package["notification-url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://packagist.org/"));
        let source = match (public, git["url"].as_str(), git["reference"].as_str()) {
            (true, ..) => Some(PACKAGIST.to_owned()),
            (_, Some(url), Some(at)) if git["type"] == "git" => Some(format!("git+{url}#{at}")),
            _ => dist["url"].as_str().map(str::to_owned),
        };
        let needs = package["require"].as_object();
        Some(Component {
            ecosystem: "composer",
            hash: sum.map(|s| ("SHA-1", s.to_owned())),
            source,
            depends_on: (needs.into_iter().flatten())
                .filter_map(|(name, _)| known.get(&name.to_lowercase()).cloned())
                .collect(),
            unpinned: sum.is_none() && !at(dist) && !at(git),
            name,
            version,
            purl,
        })
    });
    Ok(sorted(out.collect()))
}

/// The licences a `composer.lock` gives, by package URL: of several, one may be chosen.
pub(crate) fn composer_licenses(file: &str) -> Vec<(String, String)> {
    let packages = composer_packages(file).unwrap_or_default();
    (packages.iter())
        .filter_map(|package| {
            let all: Vec<&str> = (package["license"].as_array()?.iter())
                .filter_map(|l| l.as_str().filter(|l| !l.trim().is_empty()))
                .collect();
            let several = |l: &&str| match all.len() > 1 && l.contains(' ') {
                true => format!("({l})"),
                false => (*l).to_owned(),
            };
            let all: Vec<String> = all.iter().map(several).collect();
            (!all.is_empty()).then_some(())?;
            Some((composer_purl(package)?.2, all.join(" OR ")))
        })
        .collect()
}

/// `packages.lock.json`, of NuGet.
pub fn nuget_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock = json("packages.lock.json", file)?;
    if !matches!(lock["version"].as_u64(), Some(1 | 2)) {
        return Err(format!(
            "packages.lock.json: version `{}` is not read (1 and 2 are)",
            text(&lock["version"]).unwrap_or_default()
        ));
    }
    let frameworks = lock["dependencies"].as_object();
    let frameworks = frameworks.ok_or("packages.lock.json: no `dependencies`")?;
    let purl = |name: &str, version: &str| format!("pkg:nuget/{name}@{}", encoded(version));
    let mut out: BTreeMap<String, Component> = BTreeMap::new();
    for packages in frameworks.values().filter_map(Value::as_object) {
        let known: HashMap<String, String> = (packages.iter())
            .filter_map(|(name, p)| {
                Some((name.to_lowercase(), purl(name, p["resolved"].as_str()?)))
            })
            .collect();
        // One of its projects, for another of them.
        for (name, package) in packages.iter().filter(|(_, p)| p["type"] != "Project") {
            let version = package["resolved"]
                .as_str()
                .ok_or_else(|| format!("packages.lock.json: {name} has no version"))?;
            let needs = package["dependencies"].as_object();
            let needs = (needs.into_iter().flatten())
                .filter_map(|(name, _)| known.get(&name.to_lowercase()).cloned());
            let purl = purl(name, version);
            let one = out.entry(purl.clone()).or_insert_with(|| Component {
                ecosystem: "nuget",
                name: name.clone(),
                version: version.to_owned(),
                purl,
                // Its checksum is that of its content without its signature: not one to
                // compare with that of the file.
                hash: None,
                source: None,
                depends_on: Vec::new(),
                unpinned: package["contentHash"].as_str().is_none_or(str::is_empty),
            });
            one.depends_on.extend(needs);
        }
    }
    Ok(sorted(out.into_values().collect()))
}

/// `gradle.lockfile`, of Gradle: `group:name:version=configurations`.
pub fn gradle_lock(file: &str) -> Result<Vec<Component>, String> {
    let mut out = Vec::new();
    let mut lines = 0;
    for (n, line) in file.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        lines += 1;
        let (module, _) = line
            .split_once('=')
            .ok_or_else(|| format!("gradle.lockfile: line {} is not one of Gradle", n + 1))?;
        if module == "empty" {
            continue;
        }
        let parts: Vec<&str> = module.split(':').collect();
        let [group, name, version] = *parts else {
            return Err(format!("gradle.lockfile: `{module}` names no module"));
        };
        out.push(Component {
            ecosystem: "maven",
            name: format!("{group}:{name}"),
            version: version.to_owned(),
            purl: format!("pkg:maven/{group}/{name}@{}", encoded(version)),
            hash: None,
            source: None,
            depends_on: Vec::new(),
            // Its checksums are elsewhere (`gradle/verification-metadata.xml`), if any.
            unpinned: true,
        });
    }
    if lines == 0 {
        return Err("gradle.lockfile: it holds nothing".into());
    }
    Ok(sorted(out))
}

/// `Pipfile.lock`, of Pipenv.
pub fn pipfile_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock = json("Pipfile.lock", file)?;
    let spec = &lock["_meta"]["pipfile-spec"];
    if spec.as_u64() != Some(6) {
        return Err(format!(
            "Pipfile.lock: pipfile-spec `{}` is not read (6 is)",
            text(spec).unwrap_or_default()
        ));
    }
    // The first of its sources, when it names none.
    let index = |name: Option<&str>| -> Option<String> {
        let mut sources = lock["_meta"]["sources"].as_array()?.iter();
        let source = sources.find(|s| name.is_none_or(|name| s["name"] == *name))?;
        Some(source["url"].as_str()?.to_owned())
    };
    let mut out = Vec::new();
    // `default`, `develop`, and the categories the project makes.
    let groups = (lock.as_object().into_iter().flatten()).filter(|(k, _)| *k != "_meta");
    for (name, package) in groups.filter_map(|(_, g)| g.as_object()).flatten() {
        // A folder of the project.
        if package["path"].is_string() || package["editable"] == true && package["git"].is_null() {
            continue;
        }
        let at = package["ref"].as_str();
        let version = package["version"].as_str();
        let version = version.map(|v| v.trim_start_matches('='));
        let source = match (package["git"].as_str(), at) {
            (Some(url), Some(at)) => Some(format!("git+{url}#{at}")),
            (Some(url), None) => Some(format!("git+{url}")),
            _ => (package["file"].as_str().map(str::to_owned))
                .or_else(|| index(package["index"].as_str())),
        };
        let hashes: Vec<&str> = (package["hashes"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .collect();
        let shown = version.or(at).unwrap_or_default().to_owned();
        out.push(Component {
            ecosystem: "pypi",
            purl: match version {
                Some(version) => purl_python(name, version),
                None => format!("pkg:pypi/{}", python_name(name)),
            },
            name: name.clone(),
            version: shown,
            hash: match *hashes {
                [one] => one
                    .strip_prefix("sha256:")
                    .map(|s| ("SHA-256", s.to_owned())),
                _ => None,
            },
            source,
            depends_on: Vec::new(),
            unpinned: hashes.is_empty() && !at.is_some_and(commit),
        });
    }
    Ok(sorted(out))
}

/// `pdm.lock`, of pdm.
pub fn pdm_lock(file: &str) -> Result<Vec<Component>, String> {
    let (lock, packages) = python_packages("pdm.lock", file)?;
    let metadata = lock.get("metadata").and_then(toml::Value::as_table);
    let version = metadata
        .and_then(|m| field(m, "lock_version"))
        .unwrap_or_default();
    if version.split('.').next() != Some("4") {
        return Err(format!(
            "pdm.lock: lock_version `{version}` is not read (4 is: pdm 2)"
        ));
    }
    let mut known: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut kept = Vec::new();
    for package in &packages {
        let name = field(package, "name").ok_or("pdm.lock: a package without a name")?;
        if package.contains_key("path") {
            continue;
        }
        let version =
            field(package, "version").ok_or_else(|| format!("pdm.lock: {name} has no version"))?;
        let purl = purl_python(name, version);
        let purls = known.entry(python_name(name)).or_default();
        // Once more for its extras.
        if !purls.contains(&purl) {
            purls.push(purl);
        }
        kept.push((package, name, version));
    }
    let mut out: BTreeMap<String, Component> = BTreeMap::new();
    for (package, name, version) in kept {
        let needs = package.get("dependencies").and_then(toml::Value::as_array);
        // `idna<2.8,>=2.5; python_version > "3"`, `flask[async]==3.0`.
        let needs = (needs.into_iter().flatten()).filter_map(|need| {
            let need = need.as_str()?;
            let end = need
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')))
                .unwrap_or(need.len());
            match known.get(&python_name(&need[..end])).map(Vec::as_slice) {
                Some([purl]) => Some(purl.clone()),
                _ => None,
            }
        });
        let files = package.get("files").and_then(toml::Value::as_array);
        let files: Vec<&toml::Value> = files.into_iter().flatten().collect();
        let source = match (field(package, "git"), field(package, "revision")) {
            (Some(url), Some(at)) => Some(format!("git+{url}#{at}")),
            _ => field(package, "url").map(str::to_owned),
        };
        let purl = purl_python(name, version);
        let itself = purl.clone();
        let one = out.entry(purl.clone()).or_insert_with(|| Component {
            ecosystem: "pypi",
            purl,
            name: name.to_owned(),
            version: version.to_owned(),
            hash: only_hash(&files),
            unpinned: unpinned(&files, source.as_deref()),
            source,
            depends_on: Vec::new(),
        });
        one.depends_on.extend(needs.filter(|need| *need != itself));
    }
    Ok(sorted(out.into_values().collect()))
}

/// `pylock.toml`, the lockfile every tool of Python may write (PEP 751).
pub fn pylock(file: &str) -> Result<Vec<Component>, String> {
    let lock: toml::Table =
        toml::from_str(file).map_err(|e| format!("pylock.toml: {}", e.message()))?;
    let version = field(&lock, "lock-version").unwrap_or_default();
    if version.split('.').next() != Some("1") {
        return Err(format!(
            "pylock.toml: lock-version `{version}` is not read (1 is)"
        ));
    }
    let packages = lock.get("packages").and_then(toml::Value::as_array);
    let packages = packages.ok_or("pylock.toml: no `packages`")?;
    let mut known: Vec<(String, Option<&str>, String)> = Vec::new();
    let mut kept = Vec::new();
    for package in packages {
        let package = package.as_table();
        let package = package.ok_or("pylock.toml: a package that is not a table")?;
        let name = field(package, "name").ok_or("pylock.toml: a package without a name")?;
        if package.contains_key("directory") {
            continue;
        }
        let version = field(package, "version");
        // One of a repository or of an address may say none.
        let purl = match version {
            Some(version) => purl_python(name, version),
            None => format!("pkg:pypi/{}", python_name(name)),
        };
        known.push((python_name(name), version, purl.clone()));
        kept.push((package, name, version, purl));
    }
    let mut out = Vec::new();
    for (package, name, version, purl) in kept {
        let table = |key: &str| package.get(key).and_then(toml::Value::as_table);
        let wheels = package.get("wheels").and_then(toml::Value::as_array);
        let files: Vec<&toml::Table> = (table("sdist").into_iter())
            .chain(table("archive"))
            .chain((wheels.into_iter().flatten()).filter_map(toml::Value::as_table))
            .collect();
        let hashes: Vec<Option<&str>> = (files.iter())
            .map(|f| field(f.get("hashes")?.as_table()?, "sha256"))
            .collect();
        let hashed = |f: &&toml::Table| {
            (f.get("hashes").and_then(toml::Value::as_table)).is_some_and(|h| !h.is_empty())
        };
        let vcs = table("vcs");
        let at = vcs.and_then(|v| field(v, "commit-id"));
        let source = match (vcs.and_then(|v| field(v, "url")), at) {
            (Some(url), Some(at)) => Some(format!("git+{url}#{at}")),
            _ => (table("archive").and_then(|a| field(a, "url")))
                .or_else(|| field(package, "index"))
                .map(str::to_owned),
        };
        let needs = package.get("dependencies").and_then(toml::Value::as_array);
        let depends_on = (needs.into_iter().flatten())
            .filter_map(|d| {
                let d = d.as_table()?;
                let (name, exact) = (python_name(field(d, "name")?), field(d, "version"));
                let mut those = (known.iter())
                    .filter(|(n, v, _)| *n == name && (exact.is_none() || exact == *v));
                let (one, None) = (those.next()?, those.next()) else {
                    return None;
                };
                Some(one.2.clone())
            })
            .collect();
        out.push(Component {
            ecosystem: "pypi",
            purl,
            name: name.to_owned(),
            version: version.or(at).unwrap_or_default().to_owned(),
            hash: match *hashes {
                [Some(one)] => Some(("SHA-256", one.to_owned())),
                _ => None,
            },
            source,
            depends_on,
            unpinned: at.is_none() && (files.is_empty() || !files.iter().all(hashed)),
        });
    }
    Ok(sorted(out))
}

/// JSON as Bun writes it: with commas after the last ones, and comments.
fn relaxed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // A comma, until what follows it is known.
    let mut comma = false;
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("//") {
            rest = after.find('\n').map_or("", |i| &after[i..]);
            continue;
        }
        if let Some(after) = rest.strip_prefix("/*") {
            rest = after.find("*/").map_or("", |i| &after[i + 2..]);
            continue;
        }
        let mut end = c.len_utf8();
        if !c.is_whitespace() {
            if comma && !matches!(c, '}' | ']') {
                out.push(',');
            }
            comma = c == ',';
            if c == '"' {
                let mut escaped = false;
                end = rest[1..]
                    .find(|c| {
                        let closes = c == '"' && !escaped;
                        escaped = c == '\\' && !escaped;
                        closes
                    })
                    .map_or(rest.len(), |i| i + 2);
            }
        }
        if !comma || c != ',' {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out
}

/// `bun.lock`, of Bun 1.2 and later.
pub fn bun_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock = json("bun.lock", &relaxed(file))?;
    if !matches!(lock["lockfileVersion"].as_u64(), Some(0..=2)) {
        return Err(format!(
            "bun.lock: lockfileVersion `{}` is not read (0 to 2 are)",
            text(&lock["lockfileVersion"]).unwrap_or_default()
        ));
    }
    let mut known: BTreeMap<&str, String> = BTreeMap::new();
    let mut kept = Vec::new();
    for (path, package) in lock["packages"].as_object().into_iter().flatten() {
        let wrong = || format!("bun.lock: `{path}` names no package");
        // `[name@version, registry, { dependencies… }, integrity]`, without a registry for
        // one of an address or of a repository.
        let (name, at) = package[0].as_str().and_then(split).ok_or_else(wrong)?;
        if ["workspace:", "link:", "root:"]
            .iter()
            .any(|k| at.starts_with(k))
            || at.starts_with("file:") && !(at.ends_with(".tgz") || at.ends_with(".tar.gz"))
        {
            continue;
        }
        let of_registry = at.starts_with(|c: char| c.is_ascii_digit()) && !at.contains(['/', ':']);
        let fields: Vec<&Value> = package.as_array().into_iter().flatten().collect();
        let info = fields.iter().find(|v| v.is_object());
        let source = match of_registry {
            true => fields.get(1).and_then(|v| v.as_str()),
            false => Some(at),
        };
        let source = source.filter(|s| !s.is_empty()).map(str::to_owned);
        // What it has at its address is what the address says, or nobody.
        let version = if of_registry { at } else { "0.0.0" };
        let hash = (fields.iter().skip(1)).find_map(|v| integrity(v.as_str()?));
        let there = source.as_deref().and_then(crate::npm_address);
        let purl = match &there {
            Some((name, version)) => purl_npm(name, version),
            None => purl_npm(name, version),
        };
        known.insert(path, purl);
        kept.push((path, name, version, info.copied(), source, hash, there));
    }
    let mut out = Vec::new();
    for (path, name, version, info, source, hash, there) in kept {
        // The closest one above, as Node looks for it: `a/b/c`, then `a/c`, then `c`.
        let find = |need: &str| -> Option<String> {
            let mut above = path.as_str();
            loop {
                if let Some(purl) = known.get(&*format!("{above}/{need}")) {
                    return Some(purl.clone());
                }
                match above.rfind('/') {
                    Some(i) => above = &above[..i],
                    None => return known.get(need).cloned(),
                }
            }
        };
        let needs = ["dependencies", "optionalDependencies", "peerDependencies"]
            .iter()
            .filter_map(|k| info?[*k].as_object())
            .flatten()
            .filter_map(|(need, _)| find(need));
        // A commit, which Bun cuts short for GitHub.
        let at = source.as_deref().and_then(|s| Some(s.rsplit_once('#')?.1));
        let at = at.is_some_and(|c| c.len() >= 7 && c.bytes().all(|b| b.is_ascii_hexdigit()));
        let unpinned = hash.is_none() && !at;
        let depends_on = needs.collect();
        // An address that says what is there: one package, not two.
        let (name, version) = match there {
            Some(there) if version == "0.0.0" => there,
            _ => (name.to_owned(), version.to_owned()),
        };
        out.extend(npm(name, version, hash, source, depends_on, unpinned));
    }
    Ok(sorted(out))
}

/// The name of an npm package and its version in a key of Deno, that says after `_` those
/// it was given as its peers: `react-dom@18.3.1_react@18.3.1`.
fn deno_named(key: &str) -> Option<(&str, &str)> {
    let (name, version) = split(key)?;
    // The alias of another: `b@npm:a@1.0.0`.
    if let Some(real) = version.strip_prefix("npm:") {
        return deno_named(real);
    }
    Some((name, version.split('_').next()?))
}

/// What a module of the web is part of, by its address: the package it names with its
/// version (`https://deno.land/std@0.224.0/fmt/colors.ts`), or itself.
fn deno_module(url: &str) -> (String, Option<String>, bool) {
    let path = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let parts: Vec<&str> = path.split('/').collect();
    let numbered = |part: &str| {
        let (name, version) = part.split_once('@')?;
        let digits = version.trim_start_matches('v');
        let is = !name.is_empty() && digits.starts_with(|c: char| c.is_ascii_digit());
        // `ms@2.1.3&target=es2022`
        is.then(|| {
            (
                name.to_owned(),
                version.split('&').next().map(str::to_owned),
            )
        })
    };
    let found = (parts.iter().enumerate().skip(1)).find_map(|(i, part)| Some((i, numbered(part)?)));
    let Some((i, (name, version))) = found else {
        return (path.to_owned(), None, false);
    };
    // The sites that serve the packages of npm; what they serve of others says so.
    let of_npm = match parts[0] {
        "esm.sh" => !["gh", "jsr", "pr", "pkg.pr.new"]
            .iter()
            .any(|k| parts[1..i].contains(k)),
        "unpkg.com" | "cdn.skypack.dev" => true,
        "cdn.jsdelivr.net" => parts[1] == "npm",
        _ => false,
    };
    if !of_npm {
        return (parts[..i].join("/") + "/" + &name, version, false);
    }
    // `esm.sh/*ms@2.1.3`: without what it needs.
    let name = name.trim_start_matches('*');
    let scope = parts[i - 1].trim_start_matches('*');
    match i > 1 && scope.starts_with('@') {
        true => (format!("{scope}/{name}"), version, true),
        false => (name.to_owned(), version, true),
    }
}

/// `deno.lock`, of Deno 1.36 and later: the packages of npm and of JSR, and the modules
/// it takes from their addresses.
pub fn deno_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock = json("deno.lock", file)?;
    let said = text(&lock["version"]).unwrap_or_default();
    // Those of version 3 are one level lower.
    let packages = match said.as_str() {
        "3" => &lock["packages"],
        "4" | "5" => &lock,
        _ => {
            return Err(format!(
                "deno.lock: version `{said}` is not read (3 to 5 are)"
            ));
        }
    };
    let of = |kind: &str| packages[kind].as_object().into_iter().flatten();
    let mut known: HashMap<String, Vec<String>> = HashMap::new();
    for (key, _) in of("npm") {
        let (name, version) =
            deno_named(key).ok_or_else(|| format!("deno.lock: `{key}` names no package"))?;
        let all = known.entry(name.to_owned()).or_default();
        all.push(purl_npm(name, version));
    }
    let jsr = |name: &str, version: &str| {
        let name = name.replace('@', "%40");
        format!("pkg:generic/jsr.io/{name}@{}", encoded(version))
    };
    // A need is its name alone when there is one version of it.
    let find = |need: &str| -> Option<String> {
        match deno_named(need) {
            Some((name, version)) => {
                let purl = purl_npm(name, version);
                known.get(name)?.contains(&purl).then_some(purl)
            }
            None => known.get(need)?.first().cloned(),
        }
    };
    let mut out = Vec::new();
    for (key, package) in of("npm") {
        let Some((name, version)) = deno_named(key) else {
            continue;
        };
        let needs = ["dependencies", "optionalDependencies", "optionalPeers"];
        let depends_on = (needs.iter())
            .flat_map(|kind| match &package[*kind] {
                Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
                // Version 3: `"ms": "ms@2.1.3"`.
                Value::Object(map) => map.values().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            })
            .filter_map(find)
            .collect();
        let hash = package["integrity"].as_str().and_then(integrity);
        let unpinned = hash.is_none();
        let source = package["tarball"].as_str().map(str::to_owned);
        let (name, version) = (name.to_owned(), version.to_owned());
        out.extend(npm(name, version, hash, source, depends_on, unpinned));
    }
    let versions: HashMap<&str, &str> = of("jsr").filter_map(|(key, _)| split(key)).collect();
    for (key, package) in of("jsr") {
        let (name, version) =
            split(key).ok_or_else(|| format!("deno.lock: `{key}` names no package"))?;
        let sum = package["integrity"].as_str();
        let depends_on = (package["dependencies"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .filter_map(|need| {
                if let Some(need) = need.strip_prefix("npm:") {
                    // `npm:ms@^2.1.0` is what was asked, `specifiers` say what it got.
                    let got = packages["specifiers"][format!("npm:{need}")].as_str();
                    let name = split(need).map_or(need, |(name, _)| name);
                    return match got.map(|got| got.strip_prefix("npm:").unwrap_or(got)) {
                        Some(got) if deno_named(got).is_some_and(|(n, _)| n == name) => find(got),
                        Some(got) => find(&format!("{name}@{got}")),
                        None => find(name),
                    };
                }
                let need = need.strip_prefix("jsr:")?;
                let name = split(need).map_or(need, |(name, _)| name);
                let asked = packages["specifiers"][format!("jsr:{need}")].as_str();
                let got = asked.and_then(|got| got.rsplit('@').next());
                Some(jsr(name, got.or(versions.get(name).copied())?))
            })
            .collect();
        out.push(Component {
            ecosystem: "jsr",
            name: name.to_owned(),
            version: version.to_owned(),
            purl: jsr(name, version),
            hash: sum.map(|sum| ("SHA-256", sum.to_owned())),
            source: None,
            depends_on,
            unpinned: sum.is_none(),
        });
    }
    // Each module has its SHA-256: one of several says nothing of their package.
    let remote = lock["remote"].as_object().into_iter().flatten();
    for (url, _) in remote {
        let (name, version, of_npm) = deno_module(url);
        let purl = match &version {
            Some(version) if of_npm => purl_npm(&name, version),
            Some(version) => format!("pkg:generic/{name}@{}", encoded(version)),
            None => format!("pkg:generic/{name}"),
        };
        out.push(Component {
            ecosystem: if of_npm { "npm" } else { "url" },
            name,
            version: version.unwrap_or_default(),
            purl,
            hash: None,
            source: None,
            depends_on: Vec::new(),
            unpinned: false,
        });
    }
    Ok(sorted(out))
}

/// `Package.resolved`, of SwiftPM and Xcode.
pub fn swift_resolved(file: &str) -> Result<Vec<Component>, String> {
    let lock = json("Package.resolved", file)?;
    let pins = match lock["version"].as_u64() {
        Some(1) => &lock["object"]["pins"],
        Some(2 | 3) => &lock["pins"],
        _ => {
            return Err(format!(
                "Package.resolved: version `{}` is not read (1 to 3 are)",
                text(&lock["version"]).unwrap_or_default()
            ));
        }
    };
    let pins = pins.as_array().ok_or("Package.resolved: no `pins`")?;
    let mut out = Vec::new();
    for pin in pins {
        let said = ["package", "identity"]
            .iter()
            .find_map(|k| pin[*k].as_str());
        let name = said.ok_or("Package.resolved: a package without a name")?;
        if pin["kind"] == "localSourceControl" {
            continue;
        }
        let address = ["repositoryURL", "location"]
            .iter()
            .find_map(|k| pin[*k].as_str())
            .filter(|url| !url.is_empty());
        let (version, revision) = (
            pin["state"]["version"].as_str(),
            pin["state"]["revision"].as_str(),
        );
        let shown = version
            .or(revision)
            .ok_or_else(|| format!("Package.resolved: {name} is at no version"))?;
        // `github.com/apple/swift-nio`, whatever the way to it: `git@github.com:apple/…`.
        let place = address.map(|url| {
            let url = url.split_once("://").map_or(url, |(_, rest)| rest);
            let url = url.split_once('@').map_or(url, |(_, rest)| rest);
            let url = url.trim_end_matches('/');
            url.strip_suffix(".git")
                .unwrap_or(url)
                .replacen(':', "/", 1)
        });
        let place = place.unwrap_or_else(|| name.to_owned());
        out.push(Component {
            ecosystem: "swift",
            name: name.to_owned(),
            version: shown.to_owned(),
            // One at a commit has no version to be asked about.
            purl: match version {
                Some(version) => format!("pkg:swift/{place}@{}", encoded(version)),
                None => format!("pkg:swift/{place}"),
            },
            hash: None,
            source: match (address, revision) {
                (Some(url), Some(at)) => Some(format!("git+{url}#{at}")),
                _ => None,
            },
            depends_on: Vec::new(),
            unpinned: !revision.is_some_and(commit),
        });
    }
    Ok(sorted(out))
}

/// `pubspec.lock`, of Dart and Flutter.
pub fn pubspec_lock(file: &str) -> Result<Vec<Component>, String> {
    let lock = yaml("pubspec.lock", file)?.into_iter().next();
    let packages = lock.as_ref().and_then(|lock| lock["packages"].as_object());
    let packages = packages.ok_or("pubspec.lock: no `packages`")?;
    let mut out = Vec::new();
    for (name, package) in packages {
        let version = text(&package["version"])
            .ok_or_else(|| format!("pubspec.lock: {name} has no version"))?;
        let told = &package["description"];
        let sum = told["sha256"].as_str().filter(|s| !s.is_empty());
        let at = told["resolved-ref"].as_str();
        let (name, source) = match package["source"].as_str() {
            Some("hosted") => (
                told["name"].as_str().unwrap_or(name),
                told["url"].as_str().map(str::to_owned),
            ),
            Some("git") => (
                name.as_str(),
                (told["url"].as_str()).map(|url| format!("git+{url}#{}", at.unwrap_or_default())),
            ),
            // A folder of the project; a part of Dart or of Flutter.
            Some("path" | "sdk") => continue,
            other => {
                return Err(format!(
                    "pubspec.lock: {name} is from `{}`, which is not known",
                    other.unwrap_or_default()
                ));
            }
        };
        out.push(Component {
            ecosystem: "pub",
            purl: format!("pkg:pub/{name}@{}", encoded(&version)),
            name: name.to_owned(),
            version,
            hash: sum.map(|s| ("SHA-256", s.to_owned())),
            source,
            depends_on: Vec::new(),
            unpinned: sum.is_none() && !at.is_some_and(commit),
        });
    }
    Ok(sorted(out))
}

/// A term of Elixir, as far as a `mix.lock` has some: a list or a tuple is an array, an
/// atom is its name, and `key: value` the array of both.
fn term(rest: &mut &str, nested: usize) -> Option<Value> {
    const MOST_NESTED: usize = 32;
    if nested > MOST_NESTED {
        return None;
    }
    let blank = |rest: &mut &str| *rest = rest.trim_start_matches([' ', '\n', '\r', '\t', ',']);
    blank(rest);
    let word = |rest: &mut &str| -> Option<String> {
        if let Some(text) = rest.strip_prefix('"') {
            let end = text.find('"')?;
            *rest = &text[end + 1..];
            return Some(text[..end].to_owned());
        }
        let end = (rest.find(|c: char| !(c.is_alphanumeric() || "_@?!.".contains(c))))
            .unwrap_or(rest.len());
        let said = (end > 0).then(|| rest[..end].to_owned());
        *rest = &rest[end..];
        said
    };
    let opened = ["%{", "{", "["]
        .iter()
        .find(|open| rest.starts_with(**open));
    if let Some(open) = opened {
        *rest = &rest[open.len()..];
        let close = if *open == "[" { ']' } else { '}' };
        let mut all = Vec::new();
        loop {
            blank(rest);
            if let Some(after) = rest.strip_prefix(close) {
                *rest = after;
                return Some(Value::Array(all));
            }
            all.push(term(rest, nested + 1)?);
        }
    }
    if let Some(after) = rest.strip_prefix(':') {
        *rest = after;
        return word(rest).map(Value::String);
    }
    let key = word(rest)?;
    match rest.strip_prefix(':') {
        Some(after) => {
            *rest = after;
            Some(Value::Array(vec![key.into(), term(rest, nested + 1)?]))
        }
        None => Some(Value::String(key)),
    }
}

/// `mix.lock`, of Elixir.
pub fn mix_lock(file: &str) -> Result<Vec<Component>, String> {
    let mut rest = file;
    let lock = term(&mut rest, 0).filter(|_| rest.trim().is_empty());
    let lock = lock.ok_or("mix.lock: not one of Mix")?;
    let entries: Vec<(&str, &Value)> = (lock.as_array().into_iter().flatten())
        .map(|entry| Some((entry[0].as_str()?, &entry[1])))
        .collect::<Option<_>>()
        .ok_or("mix.lock: an entry without a name")?;
    let mut known: HashMap<&str, String> = HashMap::new();
    for (name, entry) in &entries {
        match (entry[0].as_str(), entry[1].as_str(), entry[2].as_str()) {
            (Some("hex"), Some(package), Some(version)) => {
                known.insert(name, format!("pkg:hex/{package}@{}", encoded(version)));
            }
            // At a commit, and at no version.
            (Some("git"), Some(_), Some(_)) => {
                known.insert(name, format!("pkg:hex/{name}"));
            }
            _ => {
                return Err(format!(
                    "mix.lock: {name} is locked in a way that is not known"
                ));
            }
        }
    }
    let out = entries.iter().map(|(name, entry)| {
        let hex = entry[0] == "hex";
        let of = |i: usize| entry[i].as_str().unwrap_or_default().to_owned();
        let needs = entry[5].as_array().filter(|_| hex);
        // The checksum of the archive, since Hex 0.20.3; before, that of what it holds.
        let sum = Some(of(7)).filter(|sum| hex && !sum.is_empty());
        let unpinned = match hex {
            true => sum.is_none() && of(3).is_empty(),
            false => !commit(&of(2)),
        };
        Component {
            ecosystem: "hex",
            purl: known.get(name).cloned().unwrap_or_default(),
            name: if hex { of(1) } else { (*name).to_owned() },
            version: of(2),
            hash: sum.map(|sum| ("SHA-256", sum)),
            source: match (hex, &*of(6)) {
                (false, _) => Some(format!("git+{}#{}", of(1), of(2))),
                (true, "") => None,
                (true, from) => Some(from.to_owned()),
            },
            depends_on: (needs.into_iter().flatten())
                .filter_map(|need| known.get(need[0].as_str()?).cloned())
                .collect(),
            unpinned,
        }
    });
    Ok(sorted(out.collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_bun_writes_is_read_as_json() {
        let said = relaxed(
            "{ // a \"comment\"\n \"a//b\": [1, 2, ], /* , */ \"c\\\"d,}\": { \"e\": \",]\", }, }",
        );
        let read: Value = serde_json::from_str(&said).unwrap();
        assert_eq!(
            read,
            serde_json::json!({ "a//b": [1, 2], "c\"d,}": { "e": ",]" } })
        );
        for odd in ["", "\"", "\"\\", "/*", "//", "[1,", "é\"é"] {
            let _ = relaxed(odd);
        }
    }

    #[test]
    fn a_term_of_elixir_takes_no_more_of_the_stack_than_it_should() {
        let pairs = "a:".repeat(100_000);
        for odd in [
            &*pairs,
            &*"[".repeat(100_000),
            "%{",
            "%{\"a",
            "{:hex, :a",
            ":",
            "%{\"a\": }",
        ] {
            assert!(mix_lock(odd).is_err());
        }
        assert_eq!(mix_lock("%{\n}\n").unwrap(), []);
    }
}
