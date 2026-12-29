//! The lockfiles of pnpm, yarn, uv, Poetry and Go: every third-party package, at the
//! version it is locked at. A version of a format that is not known here is an error with
//! its number, never a shorter list: a package passed over would count as one without a
//! known flaw. What belongs to the project itself (its workspace, a folder of it) is no
//! third-party package.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use crate::{Component, integrity, npm_address, purl_npm};

/// The documents of a YAML file. A lockfile of a large project is beyond the limits set
/// for a configuration; what it takes stays bounded by its size, as it has no alias.
pub(crate) fn yaml(file: &str, text: &str) -> Result<Vec<Value>, String> {
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_events: 50_000_000,
            max_nodes: 20_000_000,
            max_total_scalar_bytes: 256 * 1024 * 1024,
            max_aliases: 0,
            max_anchors: 0,
        },
    };
    serde_saphyr::from_multiple_with_options(text, options).map_err(|e| {
        let said = e.to_string();
        format!("{file}: {}", said.lines().next().unwrap_or_default())
    })
}

/// `name@rest`: a name has an `@` only to start its scope.
pub(crate) fn split(key: &str) -> Option<(&str, &str)> {
    let at = key.get(1..)?.find('@')? + 1;
    Some((&key[..at], &key[at + 1..]))
}

/// A version of a registry, and not an address or a path.
fn is_version(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit()) && !text.contains(['/', ':'])
}

/// The text of a scalar: a version such as `22.10` is written as a number.
pub(crate) fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn sorted(mut packages: Vec<Component>) -> Vec<Component> {
    for package in &mut packages {
        package.depends_on.sort();
        package.depends_on.dedup();
    }
    packages.sort();
    packages.dedup_by(|a, b| a.purl == b.purl);
    packages
}

/// An npm package, and the one its address says when that is another: what is downloaded
/// is what is at the address.
pub(crate) fn npm(
    name: String,
    version: String,
    hash: Option<(&'static str, String)>,
    source: Option<String>,
    depends_on: Vec<String>,
    unpinned: bool,
) -> Vec<Component> {
    let other = source
        .as_deref()
        .and_then(npm_address)
        .filter(|(n, v)| *n != name || *v != version)
        .map(|(name, version)| Component {
            ecosystem: "npm",
            purl: purl_npm(&name, &version),
            name,
            version,
            hash: hash.clone(),
            source: source.clone(),
            depends_on: Vec::new(),
            unpinned,
        });
    let package = Component {
        ecosystem: "npm",
        purl: purl_npm(&name, &version),
        name,
        version,
        hash,
        source,
        depends_on,
        unpinned,
    };
    other.into_iter().chain([package]).collect()
}

/// `pnpm-lock.yaml`, of pnpm 8 and later (`lockfileVersion` 6 and 9).
pub fn pnpm_lock(file: &str) -> Result<Vec<Component>, String> {
    let mut out = Vec::new();
    // pnpm keeps in a document of their own the packages it runs itself with.
    let locks = yaml("pnpm-lock.yaml", file)?;
    if locks.is_empty() {
        return Err("pnpm-lock.yaml: it is empty".into());
    }
    for lock in locks {
        let version = text(&lock["lockfileVersion"]).unwrap_or_default();
        if !matches!(version.split('.').next(), Some("6" | "9")) {
            return Err(format!(
                "pnpm-lock.yaml: lockfileVersion `{version}` is not read (6 and 9 are: pnpm 8 and later)"
            ));
        }
        let Some(packages) = lock["packages"].as_object() else {
            // A project without a dependency has none.
            continue;
        };
        // `/name@1.0.0(peer@2.0.0)` in the version 6, `name@1.0.0` in the version 9.
        let bare = |key: &str| -> String {
            let key = key.strip_prefix('/').unwrap_or(key);
            key.split('(').next().unwrap_or(key).to_owned()
        };
        // Its name, its version, its checksum and its address; none for a folder of the
        // project.
        type Known = (
            String,
            String,
            Option<(&'static str, String)>,
            Option<String>,
        );
        let mut known: BTreeMap<String, Known> = BTreeMap::new();
        for (key, package) in packages {
            let resolution = &package["resolution"];
            if resolution["type"] == "directory" || resolution["directory"].is_string() {
                continue;
            }
            let key = bare(key);
            // In the version 6, one without a registry is known by its address alone.
            let (name, version) = match (split(&key), text(&package["name"])) {
                (_, Some(name)) => (name, text(&package["version"])),
                (Some((name, at)), None) if is_version(at) => {
                    (name.to_owned(), Some(at.to_owned()))
                }
                (Some((name, _)), None) => (name.to_owned(), text(&package["version"])),
                (None, None) => {
                    return Err(format!("pnpm-lock.yaml: `{key}` names no package"));
                }
            };
            let source = ["tarball", "repo"].iter().find_map(|k| {
                resolution[*k]
                    .as_str()
                    .map(|address| match resolution["commit"].as_str() {
                        Some(commit) => format!("git+{address}#{commit}"),
                        None => address.to_owned(),
                    })
            });
            // One of an address says its version or, before pnpm knew it, none.
            let version = version.unwrap_or_else(|| "0.0.0".to_owned());
            let hash = resolution["integrity"].as_str().and_then(integrity);
            known.insert(key, (name, version, hash, source));
        }
        let purl = |name: &str, at: &str| -> Option<String> {
            // `1.0.0(peer@2.0.0)`, or the package itself when it has another name there.
            let at = bare(at);
            known
                .get(&format!("{name}@{at}"))
                .or_else(|| known.get(&at))
                .map(|(name, version, ..)| purl_npm(name, version))
        };
        // What each depends on is beside, by set of peers, since the version 9.
        let mut depends: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for section in ["packages", "snapshots"] {
            for (key, package) in lock[section].as_object().into_iter().flatten() {
                let on = ["dependencies", "optionalDependencies"]
                    .iter()
                    .filter_map(|k| package[*k].as_object())
                    .flatten()
                    .filter_map(|(name, at)| purl(name, &text(at)?));
                depends.entry(bare(key)).or_default().extend(on);
            }
        }
        for (key, (name, version, hash, source)) in known {
            let depends_on = depends.remove(&key).unwrap_or_default();
            // One of a Git repository is the commit it names.
            let git = source.as_deref().is_some_and(|s| s.starts_with("git+"));
            let unpinned = hash.is_none() && !git;
            out.extend(npm(name, version, hash, source, depends_on, unpinned));
        }
    }
    Ok(sorted(out))
}

/// `yarn.lock`: of yarn 1, or of the yarns since the second.
pub fn yarn_lock(file: &str) -> Result<Vec<Component>, String> {
    if file.lines().any(|l| l.starts_with("__metadata:")) {
        yarn_berry(file)
    } else if file.lines().any(|l| l.trim() == "# yarn lockfile v1") {
        yarn_classic(file)
    } else if file.trim().is_empty() {
        // Made by hand before the first `yarn install`: nothing is locked.
        Err("yarn.lock: it is empty".into())
    } else {
        Err("yarn.lock: it says no version of its format".into())
    }
}

/// An entry of a `yarn.lock` of yarn 1.
#[derive(Default)]
struct Entry {
    patterns: Vec<String>,
    fields: BTreeMap<String, String>,
    depends_on: Vec<(String, String)>,
}

/// The words of a line, a quoted one being one.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&first) = chars.peek() {
        if first.is_whitespace() || first == ',' || first == ':' {
            chars.next();
            continue;
        }
        let mut word = String::new();
        if first == '"' {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => word.extend(chars.next()),
                    c => word.push(c),
                }
            }
        } else {
            // A colon ends a key, and is part of an address.
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || c == ',' {
                    break;
                }
                word.push(c);
                chars.next();
            }
            if chars.peek().is_none() && word.ends_with(':') {
                word.pop();
            }
        }
        words.push(word);
    }
    words
}

fn yarn_classic(file: &str) -> Result<Vec<Component>, String> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut nested = false;
    for (n, line) in file.lines().enumerate() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let depth = line.len() - line.trim_start().len();
        let mut words = words(line).into_iter();
        let wrong = || format!("yarn.lock: line {} is not one of yarn 1", n + 1);
        if depth == 0 {
            entries.push(Entry {
                patterns: words.collect(),
                ..Entry::default()
            });
            continue;
        }
        let entry = entries.last_mut().ok_or_else(wrong)?;
        let key = words.next().ok_or_else(wrong)?;
        match (depth, words.next()) {
            (2, None) => nested = matches!(&*key, "dependencies" | "optionalDependencies"),
            (2, Some(value)) => {
                entry.fields.insert(key, value);
            }
            (_, Some(range)) if nested => entry.depends_on.push((key, range)),
            (4, _) => {}
            _ => return Err(wrong()),
        }
    }
    let mut known: BTreeMap<&str, String> = BTreeMap::new();
    let mut packages = Vec::new();
    for entry in &entries {
        let Some((name, range)) = entry.patterns.first().and_then(|p| split(p)) else {
            return Err("yarn.lock: an entry without a package".into());
        };
        // A folder of the project, or a link to one, was fetched from nowhere.
        let resolved = entry.fields.get("resolved");
        if resolved.is_none() && ["file:", "link:"].iter().any(|k| range.starts_with(k)) {
            continue;
        }
        let version = entry
            .fields
            .get("version")
            .ok_or_else(|| format!("yarn.lock: {name} has no version"))?;
        // `fast@npm:is-number@6.0.0`; an address says itself what is there.
        let real = range.strip_prefix("npm:").and_then(split).map(|(n, _)| n);
        let there = resolved
            .filter(|_| range.contains("://") && !range.starts_with("npm:"))
            .and_then(|address| npm_address(address));
        let name = match (real, there) {
            (Some(real), _) => real.to_owned(),
            (None, Some((there, _))) => there,
            (None, None) => name.to_owned(),
        };
        for pattern in &entry.patterns {
            known.insert(pattern, purl_npm(&name, version));
        }
        packages.push((entry, name, version, resolved));
    }
    let mut out = Vec::new();
    for (entry, name, version, resolved) in packages {
        let hash = entry.fields.get("integrity").and_then(|i| integrity(i));
        // Before it wrote the integrity, the SHA-1 was after the address.
        let hash = hash.or_else(|| {
            let sha1 = resolved?.rsplit_once('#')?.1;
            let whole = sha1.len() == 40 && sha1.bytes().all(|b| b.is_ascii_hexdigit());
            (whole && resolved?.contains(".tgz")).then(|| ("SHA-1", sha1.to_owned()))
        });
        let unpinned = hash.is_none() && !resolved.is_some_and(|r| at_commit(r));
        let depends_on = entry
            .depends_on
            .iter()
            .filter_map(|(name, range)| known.get(&*format!("{name}@{range}")).cloned())
            .collect();
        out.extend(npm(
            name,
            version.clone(),
            hash,
            resolved.cloned(),
            depends_on,
            unpinned,
        ));
    }
    Ok(sorted(out))
}

/// The versions of the format that say the same things: of yarn 2 to yarn 4.
const BERRY: std::ops::RangeInclusive<u64> = 4..=10;

fn yarn_berry(file: &str) -> Result<Vec<Component>, String> {
    let lock = yaml("yarn.lock", file)?.into_iter().next();
    let lock = lock.as_ref().and_then(Value::as_object);
    let lock = lock.ok_or("yarn.lock: it holds nothing")?;
    let version = text(&lock["__metadata"]["version"]).unwrap_or_default();
    if !version.parse().is_ok_and(|v: u64| BERRY.contains(&v)) {
        return Err(format!(
            "yarn.lock: version `{version}` of its format is not read ({} to {} are)",
            BERRY.start(),
            BERRY.end()
        ));
    }
    let mut known: BTreeMap<&str, String> = BTreeMap::new();
    let mut packages = Vec::new();
    for (patterns, entry) in lock.iter().filter(|(k, _)| *k != "__metadata") {
        let resolution = entry["resolution"].as_str().unwrap_or_default();
        let version = text(&entry["version"]);
        let (Some((name, at)), Some(mut version)) = (split(resolution), version) else {
            return Err(format!("yarn.lock: `{patterns}` is not resolved"));
        };
        // A workspace, a folder of the project, a link to one.
        if entry["linkType"] == "soft"
            || ["workspace:", "link:", "portal:"]
                .iter()
                .any(|k| at.starts_with(k))
            || (at.starts_with("file:") && !is_archive(at))
        {
            continue;
        }
        let mut name = name.to_owned();
        let mut source = None;
        if let Some(registry) = at.strip_prefix("npm:") {
            // `1.0.0::__archiveUrl=https%3A%2F%2F…`, from another registry.
            let (exact, bound) = registry.split_once("::").unwrap_or((registry, ""));
            exact.clone_into(&mut version);
            source = bound
                .split('&')
                .find_map(|b| b.strip_prefix("__archiveUrl="))
                .map(percent);
        } else if !at.starts_with("patch:") {
            // An address says itself what is there, whatever name it is given.
            if let Some((there, exact)) = npm_address(at) {
                (name, version) = (there, exact);
            }
            source = Some(at.to_owned());
        }
        for pattern in patterns.split(", ") {
            known.insert(pattern, purl_npm(&name, &version));
        }
        packages.push((entry, name, version, source));
    }
    let mut out = Vec::new();
    for (entry, name, version, source) in packages {
        let depends_on = entry["dependencies"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, range)| {
                let range = text(range)?;
                known
                    .get(&*format!("{name}@{range}"))
                    .or_else(|| known.get(&*format!("{name}@npm:{range}")))
                    .cloned()
            })
            .collect();
        // Its checksum is that of the archive yarn makes of the package, not of the
        // package: not one to compare with the registry.
        let unpinned = entry["checksum"].is_null() && !source.as_deref().is_some_and(at_commit);
        out.extend(npm(name, version, None, source, depends_on, unpinned));
    }
    Ok(sorted(out))
}

/// Whether an address ends with a commit, which says itself what is there.
pub(crate) fn at_commit(address: &str) -> bool {
    let end = address.rsplit(['#', '=']).next().unwrap_or_default();
    end.len() == 40 && address.contains('#') && end.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_archive(address: &str) -> bool {
    let address = address.split(['#', ':']).nth(1).unwrap_or(address);
    [".tgz", ".tar.gz"].iter().any(|end| address.ends_with(end))
}

fn percent(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let code = after
            .get(..2)
            .filter(|_| first == b'%')
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match code {
            Some(code) => {
                bytes.push(code);
                rest = &after[2..];
            }
            None => {
                bytes.push(first);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The name of a Python package as PyPI compares it: `Foo.Bar_baz` is `foo-bar-baz`.
pub(crate) fn python_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if !matches!(c, '-' | '_' | '.') {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out
}

pub(crate) fn purl_python(name: &str, version: &str) -> String {
    format!("pkg:pypi/{}@{}", python_name(name), encoded(version))
}

/// A version in a package URL: only the `+` of a local version needs it.
pub(crate) fn encoded(version: &str) -> String {
    version.replace('+', "%2B")
}

/// The packages of a Python lockfile: its `[[package]]` tables.
pub(crate) fn python_packages(
    file: &str,
    text: &str,
) -> Result<(toml::Table, Vec<toml::Table>), String> {
    let lock: toml::Table = toml::from_str(text).map_err(|e| format!("{file}: {}", e.message()))?;
    let packages = match lock.get("package") {
        None => Vec::new(),
        Some(packages) => packages
            .as_array()
            .and_then(|list| list.iter().map(|p| p.as_table().cloned()).collect())
            .ok_or_else(|| format!("{file}: `package` is not a list of packages"))?,
    };
    Ok((lock, packages))
}

pub(crate) fn field<'a>(table: &'a toml::Table, key: &str) -> Option<&'a str> {
    table.get(key)?.as_str()
}

/// Whether nothing says what the files of a Python package are: one without a checksum,
/// or none listed, and no commit.
pub(crate) fn unpinned(files: &[&toml::Value], source: Option<&str>) -> bool {
    let whole = files
        .iter()
        .all(|f| f.get("hash").is_some_and(toml::Value::is_str));
    (files.is_empty() || !whole) && !source.is_some_and(|s| s.starts_with("git+"))
}

/// The SHA-256 of a package that is a single file: each file of a package has its own.
pub(crate) fn only_hash(files: &[&toml::Value]) -> Option<(&'static str, String)> {
    let [file] = files else { return None };
    let hash = field(file.as_table()?, "hash")?;
    Some(("SHA-256", hash.strip_prefix("sha256:")?.to_owned()))
}

/// `uv.lock` (version 1, whatever its revision).
pub fn uv_lock(text: &str) -> Result<Vec<Component>, String> {
    let (lock, packages) = python_packages("uv.lock", text)?;
    let version = lock.get("version").and_then(toml::Value::as_integer);
    if version != Some(1) {
        return Err(format!(
            "uv.lock: version `{}` is not read (1 is)",
            version.map(|v| v.to_string()).unwrap_or_default()
        ));
    }
    let mut known: Vec<(String, String)> = Vec::new();
    let mut kept = Vec::new();
    for package in &packages {
        let name = field(package, "name").ok_or("uv.lock: a package without a name")?;
        let source = package.get("source").and_then(toml::Value::as_table);
        let of = |key: &str| source.and_then(|s| field(s, key));
        // The project, its workspace, its folders.
        if ["virtual", "editable", "directory"]
            .iter()
            .any(|k| of(k).is_some())
        {
            continue;
        }
        let version =
            field(package, "version").ok_or_else(|| format!("uv.lock: {name} has no version"))?;
        known.push((name.to_owned(), version.to_owned()));
        let from = of("registry").map(str::to_owned).or_else(|| {
            of("git")
                .map(|git| format!("git+{git}"))
                .or_else(|| of("url").or_else(|| of("path")).map(str::to_owned))
        });
        kept.push((package, name, version, from));
    }
    let mut out = Vec::new();
    for (package, name, version, source) in kept {
        let depends_on = package
            .get("dependencies")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let d = d.as_table()?;
                let (name, exact) = (field(d, "name")?, field(d, "version"));
                known
                    .iter()
                    .find(|(n, v)| n == name && exact.is_none_or(|e| e == v))
                    .map(|(n, v)| purl_python(n, v))
            })
            .collect();
        let wheels = package.get("wheels").and_then(toml::Value::as_array);
        let files: Vec<&toml::Value> = package
            .get("sdist")
            .into_iter()
            .chain(wheels.into_iter().flatten())
            .collect();
        out.push(Component {
            ecosystem: "pypi",
            purl: purl_python(name, version),
            name: name.to_owned(),
            version: version.to_owned(),
            hash: only_hash(&files),
            unpinned: unpinned(&files, source.as_deref()),
            source,
            depends_on,
        });
    }
    Ok(sorted(out))
}

/// `poetry.lock` (of Poetry 1 and 2).
pub fn poetry_lock(text: &str) -> Result<Vec<Component>, String> {
    let (lock, packages) = python_packages("poetry.lock", text)?;
    let metadata = lock.get("metadata").and_then(toml::Value::as_table);
    let version = metadata
        .and_then(|m| field(m, "lock-version"))
        .unwrap_or_default();
    if !matches!(version.split('.').next(), Some("1" | "2")) {
        return Err(format!(
            "poetry.lock: lock-version `{version}` is not read (1 and 2 are)"
        ));
    }
    let mut known: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut kept = Vec::new();
    for package in &packages {
        let name = field(package, "name").ok_or("poetry.lock: a package without a name")?;
        let version = field(package, "version")
            .ok_or_else(|| format!("poetry.lock: {name} has no version"))?;
        let source = package.get("source").and_then(toml::Value::as_table);
        let of = |key: &str| source.and_then(|s| field(s, key));
        if of("type") == Some("directory") {
            continue;
        }
        let from = of("url").map(|url| match of("resolved_reference") {
            Some(commit) => format!("git+{url}#{commit}"),
            None => url.to_owned(),
        });
        let purls = known.entry(python_name(name)).or_default();
        purls.push(purl_python(name, version));
        kept.push((package, name, version, from));
    }
    let mut out = Vec::new();
    for (package, name, version, source) in kept {
        let depends_on = package
            .get("dependencies")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(toml::Table::keys)
            // Which one, when several versions are locked, only its markers say.
            .filter_map(
                |name| match known.get(&python_name(name)).map(Vec::as_slice) {
                    Some([purl]) => Some(purl.clone()),
                    _ => None,
                },
            )
            .collect();
        let files = package.get("files").and_then(toml::Value::as_array);
        let files: Vec<&toml::Value> = files.into_iter().flatten().collect();
        out.push(Component {
            ecosystem: "pypi",
            purl: purl_python(name, version),
            name: name.to_owned(),
            version: version.to_owned(),
            hash: only_hash(&files),
            unpinned: unpinned(&files, source.as_deref()),
            source,
            depends_on,
        });
    }
    Ok(sorted(out))
}

/// Whether a `go.mod` names every module the build uses: since Go 1.17. Before, it names
/// only those the project asks for itself, so it is whole when it asks for none.
pub fn go_mod_is_whole(text: &str) -> bool {
    if !text.lines().any(|l| l.trim().starts_with("require")) {
        return true;
    }
    let go = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("go "))
        .unwrap_or_default();
    let mut numbers = go
        .split("//")
        .next()
        .unwrap_or_default()
        .trim()
        .split(['.', 'r', 'b'])
        .map(|n| n.parse::<u64>().unwrap_or(0));
    let (major, minor) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
    (major, minor) >= (1, 17)
}

/// `go.mod`: the modules the build may use, after what it replaces, and `go.sum`, beside
/// it, that says which are pinned. Its checksums are those of a list of files, of which no
/// other tool makes one: they are not given as those of the modules.
pub fn go_mod(text: &str, sum: Option<&str>) -> Result<Vec<Component>, String> {
    // `module version h1:…`, or `module version/go.mod h1:…` for one only considered.
    let pinned: BTreeSet<(&str, &str)> = sum
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let (module, version) = (words.next()?, words.next()?);
            Some((module, version.strip_suffix("/go.mod").unwrap_or(version)))
        })
        .collect();
    let mut block: Option<String> = None;
    let mut required: Vec<(String, String)> = Vec::new();
    // What is replaced (at a version, or all of them), and by what: a folder has no version.
    // The last word on a module is the one.
    let mut replaced: HashMap<(String, Option<String>), (String, Option<String>)> = HashMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split("//").next().unwrap_or_default();
        let mut words: Vec<&str> = line
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '`']))
            .collect();
        match &block {
            Some(_) if words == [")"] => {
                block = None;
                continue;
            }
            None if words.last() == Some(&"(") => {
                block = words.first().map(|w| (*w).to_owned());
                continue;
            }
            _ if words.is_empty() => continue,
            _ => {}
        }
        let verb = match &block {
            Some(verb) => verb.clone(),
            None => words.remove(0).to_owned(),
        };
        let wrong = || format!("go.mod: line {} is not read", n + 1);
        match &*verb {
            "require" => match words[..] {
                [module, version] => required.push((module.to_owned(), version.to_owned())),
                _ => return Err(wrong()),
            },
            "replace" => {
                let at = words.iter().position(|w| *w == "=>").ok_or_else(wrong)?;
                let owned = |w: Option<&&str>| w.map(|w| (*w).to_owned());
                let module = owned(words.first().filter(|_| at > 0)).ok_or_else(wrong)?;
                let by = owned(words.get(at + 1)).ok_or_else(wrong)?;
                replaced.insert(
                    (module, owned(words[1..at].first())),
                    (by, owned(words.get(at + 2))),
                );
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (module, version) in required {
        // That of the very version, before that of them all.
        let at_all = (module.clone(), None);
        let at_this = (module, Some(version));
        let by = replaced.get(&at_this).or_else(|| replaced.get(&at_all));
        let (name, version) = match by {
            // A folder of the project, or beside it.
            Some((_, None)) => continue,
            Some((name, Some(version))) => (name.clone(), version.clone()),
            None => (at_all.0, at_this.1.unwrap_or_default()),
        };
        out.push(Component {
            ecosystem: "golang",
            purl: format!("pkg:golang/{name}@{}", encoded(&version)),
            unpinned: !pinned.contains(&(&*name, &*version)),
            name,
            version,
            hash: None,
            source: None,
            depends_on: Vec::new(),
        });
    }
    Ok(sorted(out))
}
