//! The security engine of RUNIX. For now: the software bill of materials (SBOM) of a
//! project, read from its lockfiles (`Cargo.lock`, `package-lock.json`): every
//! third-party package, at its exact version, with its package URL, its checksum and
//! what it depends on, written as CycloneDX 1.6 or SPDX 2.3, in JSON; and the known
//! vulnerabilities of those packages, from OSV ([`vulns`]), and of the packages installed
//! in a container image ([`image`]); and their licences ([`licenses`]); and how far behind their latest version they are
//! ([`outdated`]); and the dynamic analysis of a running
//! application ([`dast`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

mod again;
mod charts;
pub mod dast;
mod distributions;
pub mod formats;
pub mod holds;
pub mod iac;
pub mod image;
pub mod languages;
pub mod leaks;
pub mod licenses;
pub mod lockfiles;
mod named;
pub mod others;
pub mod outdated;
mod published;
mod registries;
mod rpm;
pub mod scripts;
mod sources;
pub mod terraform;
mod texts;
pub mod vulns;
mod worded;

use worded::REFERENCE;

use base64::Engine;
use serde_json::{Value, json};

/// A package the project depends on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Component {
    /// `cargo` or `npm`; `apk` or `deb` for the packages of an image.
    pub ecosystem: &'static str,
    pub name: String,
    pub version: String,
    /// Its package URL (`pkg:cargo/serde@1.0.0`), which also identifies it in the SBOM.
    pub purl: String,
    /// `(algorithm, hexadecimal)`: `SHA-256` for crates, `SHA-512` (or `SHA-1`) for npm.
    pub hash: Option<(&'static str, String)>,
    /// Where it was fetched from.
    pub source: Option<String>,
    /// The package URLs of what it depends on.
    pub depends_on: Vec<String>,
    /// Its lockfile says neither a checksum nor a commit: what is downloaded under this
    /// name and this version may change without it being seen.
    pub unpinned: bool,
}

impl Component {
    /// Where it comes from, when it is not the registry its name and version are those of:
    /// a Git repository, a mirror… What is known of the package may not hold for it: it may
    /// be patched, or worse.
    pub fn from_elsewhere(&self) -> Option<&str> {
        let source = self.source.as_deref()?;
        let official = match self.ecosystem {
            "cargo" => {
                source.ends_with("//github.com/rust-lang/crates.io-index")
                    || source.ends_with("//index.crates.io/")
            }
            "pypi" => {
                source.starts_with("https://pypi.org/")
                    || source.starts_with("https://files.pythonhosted.org/")
            }
            "npm" => [
                "https://registry.npmjs.org/",
                "https://registry.yarnpkg.com/",
            ]
            .iter()
            .any(|registry| source.starts_with(registry)),
            // Of Composer, the address of its public registry stands for it.
            "composer" => source.starts_with(languages::PACKAGIST),
            "gem" => source.starts_with("https://rubygems.org"),
            "pub" => ["https://pub.dev", "https://pub.dartlang.org"].contains(&source),
            "hex" => source == "hexpm",
            _ => return None,
        };
        (!official).then_some(source)
    }
}

/// What a project is made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inventory {
    /// The project itself: its name and version.
    pub name: String,
    pub version: String,
    pub components: Vec<Component>,
    /// The lockfiles read.
    pub lockfiles: Vec<String>,
    /// The licences of its packages (SPDX expressions, as the packages write them), by
    /// package URL, when they were looked up ([`licenses::licenses`]): written in its
    /// SBOM.
    pub licenses: BTreeMap<String, String>,
}

fn purl_cargo(name: &str, version: &str) -> String {
    format!("pkg:cargo/{name}@{version}")
}

fn purl_npm(name: &str, version: &str) -> String {
    // The `@` of a scope is encoded; the `/` between scope and name stays.
    format!("pkg:npm/{}@{version}", name.replacen('@', "%40", 1))
}

/// A package of a `Cargo.lock`: name, version, source, checksum, dependencies.
type Locked = (String, String, Option<String>, Option<String>, Vec<String>);

/// The packages of a `Cargo.lock`: those with a source (the project's own crates have
/// none) are third-party packages.
pub fn cargo_lock(text: &str) -> Result<Vec<Component>, String> {
    let lock: toml::Table = toml::from_str(text).map_err(|e| format!("Cargo.lock: {e}"))?;
    let packages = lock
        .get("package")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    let entries: Vec<Locked> = packages
        .iter()
        .filter_map(|p| {
            let p = p.as_table()?;
            let text = |k: &str| p.get(k).and_then(|v| v.as_str()).map(str::to_owned);
            let deps = p
                .get("dependencies")
                .and_then(|d| d.as_array())
                .map(|d| {
                    d.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Some((
                text("name")?,
                text("version")?,
                text("source"),
                text("checksum"),
                deps,
            ))
        })
        .collect();
    // A dependency is written `name`, or `name version` when several versions are locked.
    let resolve = |dep: &str| -> Option<String> {
        let mut words = dep.split_whitespace();
        let name = words.next()?;
        let version = words.next();
        let found: Vec<_> = entries
            .iter()
            .filter(|(n, v, ..)| n == name && version.is_none_or(|x| x == v))
            .collect();
        (found.len() == 1).then(|| purl_cargo(&found[0].0, &found[0].1))
    };
    let mut out = Vec::new();
    for (name, version, source, checksum, deps) in &entries {
        let Some(source) = source else { continue };
        out.push(Component {
            ecosystem: "cargo",
            purl: purl_cargo(name, version),
            name: name.clone(),
            version: version.clone(),
            hash: checksum.clone().map(|c| ("SHA-256", c)),
            source: Some(source.clone()),
            depends_on: deps.iter().filter_map(|d| resolve(d)).collect(),
            unpinned: checksum.is_none() && !source.starts_with("git+"),
        });
    }
    out.sort();
    Ok(out)
}

/// What is installed for a folder is in this one, in it.
const INSTALLED: &str = "/node_modules/";
/// The longest path of a system (Windows, where they are asked for).
const LONGEST_PATH: usize = 32_767;

/// The packages of an npm `package-lock.json` (lockfile version 2 or 3).
pub fn npm_lock(text: &str) -> Result<Vec<Component>, String> {
    let lock: Value = serde_json::from_str(text).map_err(|e| format!("package-lock.json: {e}"))?;
    let Some(packages) = lock["packages"].as_object() else {
        return Err(
            "package-lock.json: no `packages` (lockfile version 2 or later is read)".into(),
        );
    };
    if let Some(path) = packages.keys().find(|p| p.len() > LONGEST_PATH) {
        return Err(format!(
            "package-lock.json: a path of {} characters: no system holds one beyond {LONGEST_PATH}",
            path.len()
        ));
    }
    // Its own name, when it is installed under another (`"fast": "npm:lodash@4"`).
    let name_of = |path: &str, p: &Value| -> Option<String> {
        let (_, folder) = path.rsplit_once("node_modules/")?;
        Some(p["name"].as_str().unwrap_or(folder).to_owned())
    };
    let known: BTreeMap<&str, String> = packages
        .iter()
        .filter_map(|(path, p)| {
            let purl = purl_npm(&name_of(path, p)?, p["version"].as_str()?);
            Some((path.as_str(), purl))
        })
        .collect();
    // What each `node_modules` holds, by the folder it is in.
    let mut held: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
    for (path, purl) in &known {
        let at = match path.rfind(INSTALLED) {
            Some(i) => Some((&path[..i], &path[i + INSTALLED.len()..])),
            None => path.strip_prefix(&INSTALLED[1..]).map(|name| ("", name)),
        };
        if let Some((folder, name)) = at {
            held.entry(folder).or_default().insert(name, purl);
        }
    }
    // Node's resolution: the closest node_modules up the tree. Those above a package are
    // looked for once, not for each of its dependencies.
    let above = |path: &str| -> Vec<&HashMap<&str, &str>> {
        let mut found = Vec::new();
        let mut folder = path;
        loop {
            found.extend(held.get(folder));
            match folder.rfind(INSTALLED) {
                Some(i) => folder = &folder[..i],
                None if !folder.is_empty() => folder = "",
                None => return found,
            }
        }
    };
    let mut out = Vec::new();
    for (path, p) in packages {
        // The project itself, and linked workspace packages, are not third-party.
        if path.is_empty() || p["link"].as_bool() == Some(true) {
            continue;
        }
        let (Some(name), Some(version)) = (name_of(path, p), p["version"].as_str()) else {
            continue;
        };
        let hash = p["integrity"].as_str().and_then(integrity);
        let above = above(path);
        let mut depends_on: Vec<String> =
            ["dependencies", "optionalDependencies", "peerDependencies"]
                .iter()
                .filter_map(|k| p[*k].as_object())
                .flat_map(|deps| deps.keys())
                .filter_map(|dep| above.iter().find_map(|held| held.get(dep.as_str())))
                .map(|purl| (*purl).to_owned())
                .collect();
        depends_on.sort();
        depends_on.dedup();
        let address = p["resolved"].as_str();
        let unpinned = hash.is_none() && !address.is_some_and(formats::at_commit);
        out.extend(formats::npm(
            name,
            version.to_owned(),
            hash,
            address.map(str::to_owned),
            depends_on,
            unpinned,
        ));
    }
    out.sort();
    out.dedup_by(|a, b| a.purl == b.purl);
    Ok(out)
}

/// The algorithm and the digest, in hexadecimal, of an integrity as npm writes it
/// (`sha512-` and base64).
fn integrity(text: &str) -> Option<(&'static str, String)> {
    let (algorithm, digest) = text.split_whitespace().next()?.split_once('-')?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(digest)
        .ok()?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    match algorithm {
        "sha512" => Some(("SHA-512", hex)),
        "sha384" => Some(("SHA-384", hex)),
        "sha256" => Some(("SHA-256", hex)),
        "sha1" => Some(("SHA-1", hex)),
        _ => None,
    }
}

/// The package and the version an address of an npm registry is that of
/// (`https://registry.npmjs.org/@types/node/-/node-22.10.0.tgz`).
fn npm_address(address: &str) -> Option<(String, String)> {
    let address = address.split(['?', '#']).next()?;
    let (package, file) = address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))?
        .split_once("/-/")?;
    let package = package
        .replace("%40", "@")
        .replace("%2f", "/")
        .replace("%2F", "/");
    let mut parts = package.rsplit('/');
    let base = parts.next()?;
    let name = match parts.next() {
        Some(scope) if scope.starts_with('@') => format!("{scope}/{base}"),
        _ => base.to_owned(),
    };
    // Some registries put the scope in the name of the file too.
    let file = file.rsplit('/').next()?.strip_suffix(".tgz")?;
    let version = file.strip_prefix(base)?.strip_prefix('-')?;
    (!base.is_empty() && version.starts_with(|c: char| c.is_ascii_digit()))
        .then(|| (name, version.to_owned()))
}

/// The packages of a lockfile, from its name and its text; `sum` is the `go.sum` beside a
/// `go.mod`.
pub fn parse(name: &str, text: &str, sum: Option<&str>) -> Result<Vec<Component>, String> {
    match lockfiles::kind(name) {
        "Cargo.lock" => cargo_lock(text),
        "pnpm-lock.yaml" => formats::pnpm_lock(text),
        "yarn.lock" => formats::yarn_lock(text),
        "uv.lock" => formats::uv_lock(text),
        "poetry.lock" => formats::poetry_lock(text),
        "go.mod" => formats::go_mod(text, sum),
        "package-lock.json" | "npm-shrinkwrap.json" => npm_lock(text),
        "bun.lock" => languages::bun_lock(text),
        "deno.lock" => languages::deno_lock(text),
        "pdm.lock" => languages::pdm_lock(text),
        "pylock.toml" => languages::pylock(text),
        "Pipfile.lock" => languages::pipfile_lock(text),
        "Gemfile.lock" | "gems.locked" => languages::gemfile_lock(text),
        "composer.lock" => languages::composer_lock(text),
        "packages.lock.json" => languages::nuget_lock(text),
        "gradle.lockfile" | "buildscript-gradle.lockfile" | "settings-gradle.lockfile" => {
            languages::gradle_lock(text)
        }
        "Package.resolved" => languages::swift_resolved(text),
        "pubspec.lock" => languages::pubspec_lock(text),
        "mix.lock" => languages::mix_lock(text),
        "rythme.lock" => others::rythme_lock(text),
        "Podfile.lock" => others::podfile_lock(text),
        "conan.lock" => others::conan_lock(text),
        "Chart.lock" => others::chart_lock(text),
        _ => Err(format!("{name}: not a lockfile that is read")),
    }
}

/// The packages of a lockfile of a project; its path is said with what is wrong in it.
pub fn read(project: &Path, lockfile: &str) -> Result<Vec<Component>, String> {
    let text =
        std::fs::read_to_string(project.join(lockfile)).map_err(|e| format!("{lockfile}: {e}"))?;
    let name = lockfile.rsplit('/').next().unwrap_or(lockfile);
    let folder = lockfile.strip_suffix(name).unwrap_or_default();
    let sum = (name == "go.mod")
        .then(|| std::fs::read_to_string(project.join(folder).join("go.sum")).ok())
        .flatten();
    let packages = parse(name, &text, sum.as_deref());
    packages.map_err(|e| format!("{folder}{e}"))
}

/// The packages of all the lockfiles of a project that are read, those of its sub-folders
/// included, each once; and its lockfiles, read or not.
pub fn everything(project: &Path) -> Result<(Vec<Component>, lockfiles::Lockfiles), String> {
    let found = lockfiles::find(project)?;
    let mut components = Vec::new();
    for lockfile in &found.read {
        components.extend(read(project, lockfile)?);
    }
    components.sort();
    components.dedup_by(|a, b| a.purl == b.purl);
    Ok((components, found))
}

/// What the lockfiles at the root of a project say.
pub fn inventory(project: &Path) -> Result<Inventory, String> {
    let mut components = Vec::new();
    let mut lockfiles = Vec::new();
    let mut name = project
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "project".into());
    let mut version = "0.0.0".to_owned();
    if let Ok(text) = std::fs::read_to_string(project.join("Cargo.lock")) {
        components.extend(cargo_lock(&text)?);
        lockfiles.push("Cargo.lock".to_owned());
        if let Ok(manifest) = std::fs::read_to_string(project.join("Cargo.toml"))
            && let Ok(manifest) = toml::from_str::<toml::Table>(&manifest)
            && let Some(package) = manifest.get("package").and_then(|p| p.as_table())
        {
            if let Some(n) = package.get("name").and_then(|v| v.as_str()) {
                name = n.to_owned();
            }
            if let Some(v) = package.get("version").and_then(|v| v.as_str()) {
                version = v.to_owned();
            }
        }
    }
    // The others at the root; npm reads its shrinkwrap first, when there is one.
    let mut others: Vec<String> = std::fs::read_dir(project)
        .map_err(|e| format!("{}: {e}", project.display()))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name != "Cargo.lock" && lockfiles::READ.contains(&lockfiles::kind(name)))
        .filter(|name| project.join(name).is_file())
        .collect();
    others.sort_by_key(|name| {
        let place = |kind: &&str| *kind == lockfiles::kind(name);
        (lockfiles::READ.iter().position(place), name.clone())
    });
    if others.iter().any(|name| name == "npm-shrinkwrap.json") {
        others.retain(|name| name != "package-lock.json");
    }
    for lockfile in others {
        if lockfiles::whole(&project.join(&lockfile)) {
            components.extend(read(project, &lockfile)?);
            lockfiles.push(lockfile);
        }
    }
    if lockfiles.is_empty() {
        return Err(format!(
            "{}: no lockfile ({}) to read",
            project.display(),
            lockfiles::READ.join(", ")
        ));
    }
    components.sort();
    // The same package, from the lockfiles of two tools.
    components.dedup_by(|a, b| a.purl == b.purl);
    Ok(Inventory {
        name,
        version,
        components,
        lockfiles,
        licenses: BTreeMap::new(),
    })
}

/// Seconds since 1970 as an ISO 8601 date and time, in UTC.
fn iso8601(at: u64) -> String {
    let (days, secs) = (at / 86_400, at % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A random UUID (version 4).
fn uuid() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

const TOOL: &str = "runix";
/// The property of an SBOM that names a lockfile it was made from, and in SPDX the start
/// of the comment that does.
const LOCKFILE: &str = "runix:lockfile";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The inventory as a CycloneDX 1.6 BOM, in JSON.
pub fn cyclonedx(inventory: &Inventory) -> Value {
    let root = format!("pkg:generic/{}@{}", inventory.name, inventory.version);
    let components: Vec<Value> = inventory
        .components
        .iter()
        .map(|c| {
            let mut component = json!({
                "type": "library",
                "bom-ref": c.purl,
                "name": c.name,
                "version": c.version,
                "purl": c.purl,
            });
            if let Some((alg, content)) = &c.hash {
                component["hashes"] = json!([{ "alg": alg, "content": content }]);
            }
            if let Some(source) = &c.source
                && source.starts_with("http")
            {
                component["externalReferences"] =
                    json!([{ "type": "distribution", "url": source }]);
            }
            // An SPDX expression as such; anything else, by its name.
            if let Some(license) = inventory.licenses.get(&c.purl) {
                component["licenses"] = if licenses::parse(license).is_ok() {
                    json!([{ "expression": license }])
                } else {
                    json!([{ "license": { "name": license } }])
                };
            }
            component
        })
        .collect();
    let mut dependencies = vec![json!({
        "ref": root,
        "dependsOn": inventory.components.iter().map(|c| c.purl.clone()).collect::<Vec<_>>(),
    })];
    dependencies.extend(
        inventory
            .components
            .iter()
            .map(|c| json!({ "ref": c.purl, "dependsOn": c.depends_on })),
    );
    json!({
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "serialNumber": format!("urn:uuid:{}", uuid()),
        "version": 1,
        "metadata": {
            "timestamp": iso8601(now()),
            "tools": { "components": [{ "type": "application", "name": TOOL, "version": VERSION }] },
            // What it was made from: without a package, that says it was read all the same.
            "properties": inventory
                .lockfiles
                .iter()
                .map(|l| json!({ "name": LOCKFILE, "value": l }))
                .collect::<Vec<_>>(),
            "component": {
                "type": "application",
                "bom-ref": root,
                "name": inventory.name,
                "version": inventory.version,
            },
        },
        "components": components,
        "dependencies": dependencies,
    })
}

/// An SPDX identifier made of what SPDX allows (letters, digits, `.` and `-`).
fn spdx_id(n: usize, c: &Component) -> String {
    let clean: String = format!("{}-{}", c.name, c.version)
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    format!("SPDXRef-Package-{n}-{clean}")
}

/// The inventory as an SPDX 2.3 document, in JSON.
pub fn spdx(inventory: &Inventory) -> Value {
    let ids: BTreeMap<&str, String> = inventory
        .components
        .iter()
        .enumerate()
        .map(|(n, c)| (c.purl.as_str(), spdx_id(n + 1, c)))
        .collect();
    // What has no id of SPDX is to be described in the document that names it.
    let mut own: BTreeSet<String> = BTreeSet::new();
    let mut packages = vec![json!({
        "SPDXID": "SPDXRef-Package-0-root",
        "name": inventory.name,
        "versionInfo": inventory.version,
        "downloadLocation": "NOASSERTION",
        "filesAnalyzed": false,
    })];
    let mut relationships = vec![json!({
        "spdxElementId": "SPDXRef-DOCUMENT",
        "relationshipType": "DESCRIBES",
        "relatedSpdxElement": "SPDXRef-Package-0-root",
    })];
    for c in &inventory.components {
        let mut package = json!({
            "SPDXID": ids[c.purl.as_str()],
            "name": c.name,
            "versionInfo": c.version,
            "downloadLocation": c.source.as_deref().filter(|s| s.starts_with("http")).unwrap_or("NOASSERTION"),
            "filesAnalyzed": false,
            "externalRefs": [{
                "referenceCategory": "PACKAGE-MANAGER",
                "referenceType": "purl",
                "referenceLocator": c.purl,
            }],
        });
        if let Some((alg, value)) = &c.hash {
            package["checksums"] =
                json!([{ "algorithm": alg.replace('-', ""), "checksumValue": value }]);
        }
        // Declared when looked up: an SPDX expression, or no assertion.
        if !inventory.licenses.is_empty() {
            let said = inventory.licenses.get(&c.purl);
            let declared = said.and_then(|l| worded::declared(l));
            let declared = declared.unwrap_or_else(|| "NOASSERTION".to_owned());
            let named = declared.split([' ', '(', ')']);
            own.extend(
                named
                    .filter(|id| id.starts_with(REFERENCE))
                    .map(str::to_owned),
            );
            package["licenseDeclared"] = json!(declared);
        }
        packages.push(package);
        relationships.push(json!({
            "spdxElementId": "SPDXRef-Package-0-root",
            "relationshipType": "DEPENDS_ON",
            "relatedSpdxElement": ids[c.purl.as_str()],
        }));
        for dep in &c.depends_on {
            if let Some(id) = ids.get(dep.as_str()) {
                relationships.push(json!({
                    "spdxElementId": ids[c.purl.as_str()],
                    "relationshipType": "DEPENDS_ON",
                    "relatedSpdxElement": id,
                }));
            }
        }
    }
    let mut document = json!({
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": format!("{}-{}", inventory.name, inventory.version),
        "documentNamespace": format!("https://runix.dev/spdx/{}-{}-{}", inventory.name, inventory.version, uuid()),
        "creationInfo": {
            "created": iso8601(now()),
            "creators": [format!("Tool: {TOOL}-{VERSION}")],
            "comment": inventory
                .lockfiles
                .iter()
                .map(|l| format!("{LOCKFILE} {l}"))
                .collect::<Vec<_>>()
                .join("\n"),
        },
        "packages": packages,
        "relationships": relationships,
    });
    if !own.is_empty() {
        let own = own.iter().map(|id| {
            json!({
                "licenseId": id,
                "name": id.trim_start_matches(REFERENCE),
                "extractedText": "Named so by the packages under it, whose files give its text.",
            })
        });
        document["hasExtractedLicensingInfos"] = own.collect();
    }
    document
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARGO: &str = r#"
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = ["serde", "itoa 1.0.15"]

[[package]]
name = "serde"
version = "1.0.228"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "9a8e94ea7f378bd32cbbd37198a4a91436180c5bb472411e48b5ec2e2124ae9e"
dependencies = ["itoa 1.0.15"]

[[package]]
name = "itoa"
version = "1.0.15"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "4a5f13b858c8d314ee3e8f639011f7ccefe71f97f96e50151fb991f267928e2c"

[[package]]
name = "itoa"
version = "0.4.8"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;

    #[test]
    fn a_cargo_lock() {
        let c = cargo_lock(CARGO).unwrap();
        let purls: Vec<&str> = c.iter().map(|c| c.purl.as_str()).collect();
        assert_eq!(
            purls,
            [
                "pkg:cargo/itoa@0.4.8",
                "pkg:cargo/itoa@1.0.15",
                "pkg:cargo/serde@1.0.228"
            ]
        );
        let serde = &c[2];
        assert_eq!(serde.depends_on, ["pkg:cargo/itoa@1.0.15"]);
        assert_eq!(serde.hash.as_ref().unwrap().0, "SHA-256");
        assert_eq!(c[0].hash, None);
    }

    #[test]
    fn a_package_lock() {
        let lock = r#"{
          "name": "web", "version": "1.0.0", "lockfileVersion": 3,
          "packages": {
            "": { "name": "web", "version": "1.0.0", "dependencies": { "@types/node": "^22" } },
            "node_modules/@types/node": {
              "version": "22.10.0",
              "resolved": "https://registry.npmjs.org/@types/node/-/node-22.10.0.tgz",
              "integrity": "sha512-AAAA",
              "dependencies": { "undici-types": "~6" }
            },
            "node_modules/undici-types": { "version": "6.20.0", "integrity": "sha1-qqqq" },
            "node_modules/@types/node/node_modules/undici-types": { "version": "6.19.0" },
            "packages/lib": { "version": "0.1.0" },
            "node_modules/lib": { "resolved": "packages/lib", "link": true }
          }
        }"#;
        let c = npm_lock(lock).unwrap();
        let purls: Vec<&str> = c.iter().map(|c| c.purl.as_str()).collect();
        assert_eq!(
            purls,
            [
                "pkg:npm/%40types/node@22.10.0",
                "pkg:npm/undici-types@6.19.0",
                "pkg:npm/undici-types@6.20.0",
            ]
        );
        // The closest copy, as Node resolves it.
        assert_eq!(c[0].depends_on, ["pkg:npm/undici-types@6.19.0"]);
        assert_eq!(c[0].hash, Some(("SHA-512", "000000".into())));
        assert_eq!(c[2].hash, Some(("SHA-1", "aaaaaa".into())));
    }

    #[test]
    fn a_package_installed_under_another_name_is_what_it_is() {
        // As npm writes `npm install fast@npm:lodash@4.17.20`; then an entry that says one
        // package and downloads another.
        let lock = r#"{
          "lockfileVersion": 3,
          "packages": {
            "": { "dependencies": { "fast": "npm:lodash@4.17.20", "safe": "1.0.0" } },
            "node_modules/fast": {
              "name": "lodash", "version": "4.17.20",
              "resolved": "https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz"
            },
            "node_modules/safe": {
              "version": "1.0.0", "dependencies": { "fast": "*" },
              "resolved": "https://registry.npmjs.org/@evil/pack/-/pack-6.6.6-rc.1.tgz"
            },
            "node_modules/mirror": {
              "version": "2.0.0",
              "resolved": "https://npm.example.org/api/npm/all/mirror/-/mirror-2.0.0.tgz"
            },
            "node_modules/git": {
              "version": "3.0.0",
              "resolved": "git+ssh://git@github.com/acme/git.git#0123456"
            }
          }
        }"#;
        let found = npm_lock(lock).unwrap();
        let purls: Vec<&str> = found.iter().map(|c| c.purl.as_str()).collect();
        assert_eq!(
            purls,
            [
                "pkg:npm/%40evil/pack@6.6.6-rc.1",
                "pkg:npm/git@3.0.0",
                "pkg:npm/lodash@4.17.20",
                "pkg:npm/mirror@2.0.0",
                "pkg:npm/safe@1.0.0",
            ]
        );
        assert_eq!(found[4].depends_on, ["pkg:npm/lodash@4.17.20"]);
    }

    #[test]
    fn what_comes_from_elsewhere_than_its_registry() {
        let from = |ecosystem, source: &str| {
            let component = Component {
                ecosystem,
                name: "a".into(),
                version: "1.0.0".into(),
                purl: String::new(),
                hash: None,
                source: Some(source.into()),
                depends_on: Vec::new(),
                unpinned: false,
            };
            component.from_elsewhere().is_some()
        };
        assert!(!from(
            "cargo",
            "registry+https://github.com/rust-lang/crates.io-index"
        ));
        assert!(!from("cargo", "sparse+https://index.crates.io/"));
        assert!(from("cargo", "git+https://github.com/acme/a#0123456"));
        assert!(from("cargo", "sparse+https://crates.acme.example/index/"));
        assert!(!from("npm", "https://registry.npmjs.org/a/-/a-1.0.0.tgz"));
        assert!(from("npm", "git+ssh://git@github.com/acme/a.git#0123456"));
    }

    #[test]
    fn dates_and_ids() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        let id = uuid();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
    }

    #[test]
    fn the_documents_name_every_component() {
        let inventory = Inventory {
            name: "app".into(),
            version: "0.1.0".into(),
            components: cargo_lock(CARGO).unwrap(),
            lockfiles: vec!["Cargo.lock".into()],
            licenses: BTreeMap::new(),
        };
        let bom = cyclonedx(&inventory);
        assert_eq!(bom["specVersion"], "1.6");
        assert_eq!(bom["components"].as_array().unwrap().len(), 3);
        assert_eq!(bom["dependencies"].as_array().unwrap().len(), 4);
        let doc = spdx(&inventory);
        assert_eq!(doc["packages"].as_array().unwrap().len(), 4);
        // DESCRIBES, three DEPENDS_ON from the root, one from serde.
        assert_eq!(doc["relationships"].as_array().unwrap().len(), 5);
    }
}

/// The licences an SBOM declares, by package URL: the expression (or the id, or the
/// name) of each CycloneDX component, the `licenseDeclared` of each SPDX package.
pub fn sbom_licenses(text: &str) -> BTreeMap<String, String> {
    let Ok(document) = serde_json::from_str::<Value>(text) else {
        return BTreeMap::new();
    };
    let mut found = BTreeMap::new();
    if document["bomFormat"] == "CycloneDX" {
        for c in document["components"].as_array().into_iter().flatten() {
            let Some(purl) = c["purl"].as_str() else {
                continue;
            };
            let named: Vec<String> = c["licenses"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| {
                    l["expression"]
                        .as_str()
                        .or_else(|| l["license"]["id"].as_str())
                        .or_else(|| l["license"]["name"].as_str())
                        .map(str::to_owned)
                })
                .collect();
            // Several licences listed apart all apply.
            let license = match named.len() {
                0 => continue,
                1 => named[0].clone(),
                _ => named
                    .iter()
                    .map(|l| format!("({l})"))
                    .collect::<Vec<_>>()
                    .join(" AND "),
            };
            found.insert(purl.to_owned(), license);
        }
    } else {
        for p in document["packages"].as_array().into_iter().flatten() {
            let Some(license) = p["licenseDeclared"]
                .as_str()
                .filter(|l| !matches!(*l, "NOASSERTION" | "NONE" | ""))
            else {
                continue;
            };
            let purl = p["externalRefs"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["referenceType"] == "purl")
                .and_then(|r| r["referenceLocator"].as_str());
            if let Some(purl) = purl {
                found.insert(purl.to_owned(), license.to_owned());
            }
        }
    }
    found
}

/// The ecosystem of a package URL type.
fn ecosystem(kind: &str) -> &'static str {
    match kind {
        "cargo" => "cargo",
        "npm" => "npm",
        "pypi" => "pypi",
        "maven" => "maven",
        "golang" => "golang",
        "gem" => "gem",
        "nuget" => "nuget",
        "swift" => "swift",
        _ => "generic",
    }
}

/// A component from its package URL (`pkg:type/name@version`).
fn from_purl(purl: &str) -> Option<Component> {
    let rest = purl.strip_prefix("pkg:")?;
    let rest = rest.split(['?', '#']).next()?;
    let (kind, rest) = rest.split_once('/')?;
    let (name, version) = rest.rsplit_once('@')?;
    Some(Component {
        ecosystem: ecosystem(kind),
        name: name.replace("%40", "@"),
        version: version.to_owned(),
        purl: purl.to_owned(),
        hash: None,
        source: None,
        depends_on: Vec::new(),
        unpinned: false,
    })
}

/// What an SBOM says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sbom {
    /// `cyclonedx` or `spdx`.
    pub format: &'static str,
    /// The packages it lists, but the subject it describes.
    pub packages: Vec<Component>,
    /// Those it lists without a package URL that says their version: nothing can be asked
    /// about them.
    pub unidentified: Vec<String>,
    /// It names the lockfiles it was made from.
    pub from_lockfiles: bool,
}

impl Sbom {
    /// It lists nothing, and does not say it read anything: a tool run where there was
    /// nothing to read writes the same.
    pub fn says_nothing(&self) -> bool {
        self.packages.is_empty() && self.unidentified.is_empty() && !self.from_lockfiles
    }
}

/// The package URL of a package of a distribution, with the source it was made of, that
/// Trivy writes beside it: the advisories of many distributions name no other.
fn source_beside(purl: &str, listed: &Value) -> Option<String> {
    let kind = purl.strip_prefix("pkg:")?.split('/').next()?;
    if !["apk", "deb", "rpm"].contains(&kind) || purl.contains("upstream=") {
        return None;
    }
    let said = |key: &str| {
        (listed["properties"].as_array()?.iter())
            .find(|p| p["name"].as_str() == Some(&format!("aquasecurity:trivy:Src{key}")))?["value"]
            .as_str()
    };
    let (name, version) = match said("Name") {
        Some(name) => {
            let release = said("Release").map(|r| format!("-{r}")).unwrap_or_default();
            let epoch = said("Epoch").map(|e| format!("{e}:")).unwrap_or_default();
            (name, format!("{epoch}{}{release}", said("Version")?))
        }
        // In SPDX: `built package from: openssl 1:3.0.7-24.el9`.
        None => {
            let from = listed["sourceInfo"].as_str()?;
            let (name, version) = from.strip_prefix("built package from: ")?.split_once(' ')?;
            (name, version.to_owned())
        }
    };
    let source = match kind {
        // The epoch is that of the package.
        "rpm" => {
            let version = version.split_once(':').map_or(version.as_str(), |v| v.1);
            format!("{name}-{version}.src.rpm")
        }
        "deb" => format!("{name}@{version}"),
        _ => name.to_owned(),
    };
    let (purl, rest) = match purl.split_once('#') {
        Some((purl, rest)) => (purl, format!("#{rest}")),
        None => (purl, String::new()),
    };
    let mark = if purl.contains('?') { '&' } else { '?' };
    Some(format!(
        "{purl}{mark}upstream={}{rest}",
        image::encode(&source)
    ))
}

/// An SBOM in JSON; `None` when the text is neither a CycloneDX nor an SPDX document.
pub fn read_sbom(text: &str) -> Option<Sbom> {
    let document: Value = serde_json::from_str(text).ok()?;
    let mut unidentified: Vec<String> = Vec::new();
    let mut identified = |purl: Option<&str>, listed: &Value| {
        let found = purl.and_then(|purl| {
            let source = source_beside(purl, listed);
            from_purl(source.as_deref().unwrap_or(purl))
        });
        let found = found.filter(|c| !c.version.is_empty());
        if found.is_none() {
            let name = purl.or_else(|| listed["name"].as_str()).unwrap_or("?");
            unidentified.push(name.to_owned());
        }
        found
    };
    let mut components: Vec<Component> = if document["bomFormat"] == "CycloneDX" {
        // A component may hold others.
        let mut listed: Vec<&Value> = Vec::new();
        let mut left: Vec<&Value> = vec![&document["components"]];
        while let Some(of) = left.pop() {
            for c in of.as_array().into_iter().flatten() {
                listed.push(c);
                left.push(&c["components"]);
            }
        }
        listed
            .into_iter()
            // A file or a system is not a package, unless it says which one.
            .filter(|c| {
                c["purl"].is_string()
                    || matches!(
                        c["type"].as_str(),
                        Some("library" | "framework" | "application")
                    )
            })
            .filter_map(|c| identified(c["purl"].as_str(), c))
            .collect()
    } else if document["spdxVersion"]
        .as_str()
        .is_some_and(|v| v.starts_with("SPDX-"))
    {
        // What the document describes is the subject (the project, the image), not one
        // of its packages: `documentDescribes`, or a DESCRIBES of the document.
        let mut described: Vec<&str> = document["documentDescribes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        described.extend(
            document["relationships"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| {
                    r["relationshipType"] == "DESCRIBES" && r["spdxElementId"] == "SPDXRef-DOCUMENT"
                })
                .filter_map(|r| r["relatedSpdxElement"].as_str()),
        );
        document["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| {
                !p["SPDXID"]
                    .as_str()
                    .is_some_and(|id| described.contains(&id))
            })
            .flat_map(|p| {
                let purls: Vec<&str> = p["externalRefs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["referenceType"] == "purl")
                    .filter_map(|r| r["referenceLocator"].as_str())
                    .collect();
                if purls.is_empty() {
                    identified(None, p).into_iter().collect::<Vec<_>>()
                } else {
                    purls
                        .into_iter()
                        .filter_map(|purl| identified(Some(purl), p))
                        .collect()
                }
            })
            .collect()
    } else {
        return None;
    };
    components.sort();
    components.dedup_by(|a, b| a.purl == b.purl);
    unidentified.sort();
    unidentified.dedup();
    let cyclonedx = document["bomFormat"] == "CycloneDX";
    Some(Sbom {
        format: if cyclonedx { "cyclonedx" } else { "spdx" },
        packages: components,
        unidentified,
        from_lockfiles: if cyclonedx {
            document["metadata"]["properties"]
                .as_array()
                .is_some_and(|all| all.iter().any(|p| p["name"] == LOCKFILE))
        } else {
            document["creationInfo"]["comment"]
                .as_str()
                .is_some_and(|c| c.starts_with(LOCKFILE))
        },
    })
}

#[cfg(test)]
mod reading {
    use super::*;

    #[test]
    fn the_subject_of_an_spdx_document_is_not_one_of_its_packages() {
        let purl = |p: &str| json!([{ "referenceType": "purl", "referenceLocator": p }]);
        let document = json!({
            "spdxVersion": "SPDX-2.3",
            "documentDescribes": ["SPDXRef-root"],
            "packages": [
                { "SPDXID": "SPDXRef-root", "externalRefs": purl("pkg:npm/app@1.0.0") },
                { "SPDXID": "SPDXRef-image", "externalRefs": purl("pkg:oci/app@sha256%3Aab") },
                { "SPDXID": "SPDXRef-a", "externalRefs": purl("pkg:pypi/requests@2.31.0") },
                { "SPDXID": "SPDXRef-b", "externalRefs": purl("pkg:maven/org.example/lib@1.2") },
            ],
            "relationships": [
                { "spdxElementId": "SPDXRef-DOCUMENT", "relationshipType": "DESCRIBES", "relatedSpdxElement": "SPDXRef-image" },
                { "spdxElementId": "SPDXRef-root", "relationshipType": "DEPENDS_ON", "relatedSpdxElement": "SPDXRef-a" },
            ],
        });
        let Sbom {
            format, packages, ..
        } = read_sbom(&document.to_string()).unwrap();
        assert_eq!(format, "spdx");
        let purls: Vec<&str> = packages.iter().map(|c| c.purl.as_str()).collect();
        assert_eq!(
            purls,
            ["pkg:maven/org.example/lib@1.2", "pkg:pypi/requests@2.31.0"]
        );
    }

    #[test]
    fn an_sbom_written_is_read_back() {
        let inventory = Inventory {
            name: "app".into(),
            version: "1.0.0".into(),
            components: npm_lock(
                r#"{"packages": {"": {}, "node_modules/@scope/a": {"version": "1.0.0"}, "node_modules/b": {"version": "2.0.0"}}}"#,
            )
            .unwrap(),
            lockfiles: Vec::new(),
            licenses: [
                ("pkg:npm/%40scope/a@1.0.0".to_owned(), "MIT OR Apache-2.0".to_owned()),
                ("pkg:npm/b@2.0.0".to_owned(), "SEE LICENSE IN LICENSE.md".to_owned()),
            ]
            .into(),
        };
        for (document, format) in [
            (cyclonedx(&inventory), "cyclonedx"),
            (spdx(&inventory), "spdx"),
        ] {
            let sbom = read_sbom(&document.to_string()).unwrap();
            assert_eq!(sbom.format, format);
            assert!(!sbom.from_lockfiles && sbom.unidentified.is_empty());
            let components = sbom.packages;
            let names: Vec<(&str, &str)> = components
                .iter()
                .map(|c| (c.name.as_str(), c.version.as_str()))
                .collect();
            assert_eq!(names, [("@scope/a", "1.0.0"), ("b", "2.0.0")]);
            assert_eq!(components[0].purl, "pkg:npm/%40scope/a@1.0.0");
            // The licences too: an SPDX expression as such; what is not one, kept by
            // its name in CycloneDX, and not asserted in SPDX.
            let licenses = sbom_licenses(&document.to_string());
            assert_eq!(
                licenses.get("pkg:npm/%40scope/a@1.0.0").map(String::as_str),
                Some("MIT OR Apache-2.0")
            );
            assert_eq!(
                licenses.get("pkg:npm/b@2.0.0").map(String::as_str),
                (format == "cyclonedx").then_some("SEE LICENSE IN LICENSE.md")
            );
        }
        // Without licences looked up, none is declared.
        let bare = Inventory {
            licenses: BTreeMap::new(),
            ..inventory
        };
        assert!(sbom_licenses(&cyclonedx(&bare).to_string()).is_empty());
        assert!(spdx(&bare)["packages"][1].get("licenseDeclared").is_none());
        // Without a package, one made from a lockfile says so; another says nothing.
        for lockfiles in [vec!["Cargo.lock".to_owned()], Vec::new()] {
            let empty = Inventory {
                components: Vec::new(),
                lockfiles,
                ..bare.clone()
            };
            for document in [cyclonedx(&empty), spdx(&empty)] {
                let sbom = read_sbom(&document.to_string()).unwrap();
                assert!(sbom.packages.is_empty() && sbom.unidentified.is_empty());
                assert_eq!(sbom.says_nothing(), empty.lockfiles.is_empty());
            }
        }
        // What it lists without saying what it is exactly is told apart, never dropped.
        let vague = json!({ "bomFormat": "CycloneDX", "components": [
            { "type": "library", "name": "left", "components": [
                { "type": "library", "name": "in", "purl": "pkg:npm/in@1.0.0" }] },
            { "type": "library", "name": "right", "purl": "pkg:npm/right" },
            { "type": "file", "name": "LICENSE" },
        ]});
        let sbom = read_sbom(&vague.to_string()).unwrap();
        assert_eq!(sbom.unidentified, ["left", "pkg:npm/right"]);
        assert_eq!(sbom.packages[0].purl, "pkg:npm/in@1.0.0");
        assert!(!sbom.says_nothing());
        assert!(read_sbom("{\"name\": \"not an sbom\"}").is_none());
        assert!(read_sbom("not json").is_none());
    }
}
