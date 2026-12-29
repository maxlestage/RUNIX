//! Where the licences of the packages that are not crates are found: first in what their
//! tools installed on this machine (`node_modules`, the virtual environment, the module
//! cache of Go), then in their registry. A package that is not from its public registry, or
//! that Go is told is private, is never asked of it: its very name may be a secret, and the
//! registry may have another package of that name.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::Component;
use crate::formats::python_name;
use crate::licenses::Sites;
use crate::named::{self, Metadata};

/// A licence and where it was read; or why there is none.
pub(crate) type Found = Result<(String, String), String>;

/// The most of a licence file that is read.
const MOST_TEXT: u64 = 1024 * 1024;

/// The most of the sources of a Python package that are downloaded for their licence, and
/// what they may hold once unpacked.
pub(crate) const MOST_SOURCES: u64 = 32 * 1024 * 1024;
const MOST_UNPACKED: u64 = 512 * 1024 * 1024;

/// What the tools of the project installed on this machine.
pub(crate) struct Installed {
    project: PathBuf,
    /// The folders of the store of pnpm (`node_modules/.pnpm/a@1.0.0`).
    pnpm: Vec<PathBuf>,
    /// What the virtual environments hold, by the name and the version of each package.
    python: HashMap<(String, String), (PathBuf, Metadata)>,
    go: Option<PathBuf>,
}

fn folders(at: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(at)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

fn text_of(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MOST_TEXT)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The licence files of a folder, by their names.
fn licence_files(at: &Path) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = std::fs::read_dir(at)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            named::file(&name).then_some(())?;
            Some((name, text_of(&entry.path())?))
        })
        .collect();
    files.sort();
    files
}

impl Installed {
    pub(crate) fn of(project: &Path) -> Installed {
        let mut environments: Vec<PathBuf> = [".venv", "venv"]
            .iter()
            .map(|name| project.join(name))
            .collect();
        environments.extend(std::env::var_os("VIRTUAL_ENV").map(PathBuf::from));
        let mut python = HashMap::new();
        for environment in environments {
            // `Lib/site-packages` on Windows.
            let mut sites = vec![environment.join("Lib/site-packages")];
            sites.extend(
                folders(&environment.join("lib"))
                    .iter()
                    .map(|python| python.join("site-packages")),
            );
            for package in sites.iter().flat_map(|site| folders(site)) {
                if package.extension().is_none_or(|e| e != "dist-info") {
                    continue;
                }
                if let Some(text) = text_of(&package.join("METADATA")) {
                    let (name, version, metadata) = Metadata::installed(&text);
                    python.insert((python_name(&name), version), (package, metadata));
                }
            }
        }
        Installed {
            project: project.to_owned(),
            pnpm: folders(&project.join("node_modules/.pnpm")),
            python,
            go: go_cache(),
        }
    }

    /// The licence of a package as it is installed here; none when it is not.
    pub(crate) fn licence(&self, c: &Component) -> Option<Found> {
        match c.ecosystem {
            "npm" => self
                .npm(c)
                .map(|licence| Ok((licence, "node_modules".to_owned()))),
            "pypi" => {
                let (folder, metadata) = self
                    .python
                    .get(&(python_name(&c.name), c.version.clone()))?;
                Some(metadata.licence().map_or_else(
                    |said| {
                        // Beside the metadata, or in the folder of today for them.
                        let mut files = licence_files(folder);
                        files.extend(licence_files(&folder.join("licenses")));
                        named::of_files(&files)
                            .map(|id| (id, "its licence file, installed".to_owned()))
                            .map_err(|why| format!("{said}; {why}"))
                    },
                    |id| Ok((id, "virtual environment".to_owned())),
                ))
            }
            "golang" => {
                let folder = self.go.as_ref()?.join(format!(
                    "{}@{}",
                    in_cache(&c.name),
                    in_cache(&c.version)
                ));
                folder.is_dir().then(|| {
                    named::of_files(&licence_files(&folder))
                        .map(|id| (id, "its licence file, in the module cache".to_owned()))
                })
            }
            _ => None,
        }
    }

    fn npm(&self, c: &Component) -> Option<String> {
        let start = format!("{}@{}", c.name.replace('/', "+"), c.version);
        let stored = self
            .pnpm
            .iter()
            .filter(|folder| {
                // With the versions of its peers after its own: `a@1.0.0_b@2.0.0`.
                folder
                    .file_name()
                    .and_then(|name| name.to_str()?.strip_prefix(&start))
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['_', '(']))
            })
            .map(|folder| folder.join("node_modules"));
        std::iter::once(self.project.join("node_modules"))
            .chain(stored)
            .find_map(|modules| {
                let text = text_of(&modules.join(&c.name).join("package.json"))?;
                let package: Value = serde_json::from_str(&text).ok()?;
                (package["name"] == *c.name && package["version"] == *c.version)
                    .then(|| named::npm(&package))?
            })
    }
}

/// A setting of Go: of the environment, or of its file (`go env -w`).
fn go_env(key: &str) -> Option<String> {
    if let Some(value) = std::env::var(key).ok().filter(|v| !v.is_empty()) {
        return Some(value);
    }
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let settings = std::env::var_os("GOENV")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("XDG_CONFIG_HOME")?).join("go/env")))
        .or_else(|| {
            Some(home()?.join(if cfg!(target_os = "macos") {
                "Library/Application Support/go/env"
            } else {
                ".config/go/env"
            }))
        })?;
    text_of(&settings)?
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Where Go keeps the modules it downloaded.
fn go_cache() -> Option<PathBuf> {
    go_env("GOMODCACHE").map(PathBuf::from).or_else(|| {
        let path = match go_env("GOPATH") {
            Some(paths) => std::env::split_paths(&paths).next()?,
            None => {
                PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?)
                    .join("go")
            }
        };
        Some(path.join("pkg/mod"))
    })
}

/// A module or a version as its cache writes it: `!a` for `A`, for the disks that take one
/// for the other.
fn in_cache(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('!');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// Whether a module is one of `patterns` (`GOPRIVATE`): `corp.example.com,*.lan/team`, each
/// a pattern of the start of its path.
fn is_private(module: &str, patterns: &str) -> bool {
    let parts: Vec<&str> = module.split('/').collect();
    patterns
        .split(',')
        .map(|pattern| pattern.trim().trim_end_matches('/'))
        .filter(|pattern| !pattern.is_empty())
        .any(|pattern| {
            let pattern: Vec<&str> = pattern.split('/').collect();
            pattern.len() <= parts.len()
                && pattern
                    .iter()
                    .zip(&parts)
                    .all(|(pattern, part)| fits(pattern.as_bytes(), part.as_bytes()))
        })
}

/// Whether a module is not to be asked of others: Go is told so, or it is of no site.
pub(crate) fn is_private_module(module: &str) -> bool {
    ["GOPRIVATE", "GONOPROXY"]
        .iter()
        .filter_map(|key| go_env(key))
        .any(|patterns| is_private(module, &patterns))
        || !module.split('/').next().is_some_and(|s| s.contains('.'))
}

/// `*` for any characters, `?` for one. One of a range (`[a-z]`), which nobody writes, is
/// taken as any: a module is then private rather than told.
fn fits(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern.split_first(), text.split_first()) {
        (None, None) => true,
        (Some((b'*', rest)), _) => {
            fits(rest, text) || text.split_first().is_some_and(|(_, t)| fits(pattern, t))
        }
        (Some((b'[', _)), _) => true,
        (Some((b'?', rest)), Some((_, t))) => fits(rest, t),
        (Some((p, rest)), Some((c, t))) => p == c && fits(rest, t),
        _ => false,
    }
}

/// A part of the path of an address.
pub(crate) fn part(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'@' => {
                char::from(b).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// Whether the registry at `url` is the one a package comes from: the public one, or one
/// chosen for this very host.
fn of_registry(c: &Component, url: &str) -> bool {
    let host = |url: &str| {
        url::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
    };
    match c.from_elsewhere() {
        None => true,
        Some(source) => host(source).is_some_and(|from| Some(from) == host(url)),
    }
}

pub(crate) fn get(agent: &ureq::Agent, url: &str) -> Result<Option<Value>, String> {
    let answer = crate::again::patiently(|| {
        agent
            .get(url)
            .header("User-Agent", crate::licenses::AGENT)
            .call()?
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_json()
    });
    match answer {
        Ok(body) => Ok(Some(body)),
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(e) => Err(format!("{url}: {e}")),
    }
}

/// A file, whole; `None` when it is not there.
pub(crate) fn get_bytes(
    agent: &ureq::Agent,
    url: &str,
    most: u64,
) -> Result<Option<Vec<u8>>, String> {
    let answer = crate::again::patiently(|| {
        agent
            .get(url)
            .header("User-Agent", crate::licenses::AGENT)
            .call()?
            .body_mut()
            .with_config()
            .limit(most)
            .read_to_vec()
    });
    match answer {
        Ok(body) => Ok(Some(body)),
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(e) => Err(format!("{url}: {e}")),
    }
}

/// The licence of a package as its registry says it.
pub(crate) fn asked(agent: &ureq::Agent, sites: &Sites, c: &Component) -> Result<Found, String> {
    let at = |url: &str| url.trim_end_matches('/').to_owned();
    Ok(match c.ecosystem {
        "npm" if !of_registry(c, &sites.npm) => Err("not from the npm registry".to_owned()),
        "npm" => {
            let url = format!("{}/{}/{}", at(&sites.npm), part(&c.name), part(&c.version));
            match get(agent, &url)? {
                None => Err("not in the npm registry".to_owned()),
                Some(package) => named::npm(&package)
                    .map(|licence| (licence, "npm registry".to_owned()))
                    .ok_or_else(|| "it names no licence".to_owned()),
            }
        }
        "pypi" if !of_registry(c, &sites.pypi) => Err("not from PyPI".to_owned()),
        "pypi" => {
            let (name, version) = (part(&c.name), part(&c.version));
            let url = format!("{}/pypi/{name}/{version}/json", at(&sites.pypi));
            match get(agent, &url)? {
                None => Err("not on PyPI".to_owned()),
                Some(package) => match Metadata::of_pypi(&package["info"]).licence() {
                    Ok(id) => Ok((id, "PyPI".to_owned())),
                    Err(said) => in_sources(agent, &package)?
                        .map(|id| (id, "the licence file of its sources, on PyPI".to_owned()))
                        .map_err(|why| format!("{said}; {why}")),
                },
            }
        }
        "golang" => {
            if is_private_module(&c.name) {
                return Ok(Err("a private module, not asked of deps.dev".to_owned()));
            }
            on_deps_dev(agent, sites, "go", c)?
        }
        "gem" if c.from_elsewhere().is_some() => Err("not from rubygems.org".to_owned()),
        "gem" => on_deps_dev(agent, sites, "rubygems", c)?,
        // Their lockfiles do not say which repository they come from.
        "maven" => on_deps_dev(agent, sites, "maven", c)?,
        "nuget" => on_deps_dev(agent, sites, "nuget", c)?,
        other => crate::registries::asked(agent, c)?
            .unwrap_or_else(|| Err(format!("licences of {other} packages are not read"))),
    })
}

/// What deps.dev says of a package of one of its systems.
fn on_deps_dev(
    agent: &ureq::Agent,
    sites: &Sites,
    system: &str,
    c: &Component,
) -> Result<Found, String> {
    let url = format!(
        "{}/v3/systems/{system}/packages/{}/versions/{}",
        sites.deps_dev.trim_end_matches('/'),
        part(&c.name),
        part(&c.version)
    );
    Ok(match get(agent, &url)? {
        None => Err("not on deps.dev".to_owned()),
        Some(package) => of_deps_dev(&package),
    })
}

/// The licences deps.dev found in the files of a module, or that a package names, which all
/// apply: nothing says that one may be chosen.
fn of_deps_dev(module: &Value) -> Found {
    let ids: Vec<&str> = module["licenses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if ids.is_empty() {
        return Err("deps.dev finds no licence in it".to_owned());
    }
    if ids.contains(&"non-standard") {
        return Err("deps.dev finds a licence that is no standard one".to_owned());
    }
    let all: Vec<String> = ids
        .iter()
        .map(|id| match *id {
            id if ids.len() > 1 && id.contains(' ') => format!("({id})"),
            id => id.to_owned(),
        })
        .collect();
    Ok((all.join(" AND "), "deps.dev".to_owned()))
}

/// The licence in the sources of a package of PyPI, from the files at their root.
fn in_sources(agent: &ureq::Agent, package: &Value) -> Result<Result<String, String>, String> {
    let sources = package["urls"].as_array().into_iter().flatten().find(|f| {
        f["packagetype"] == "sdist"
            && f["filename"]
                .as_str()
                .is_some_and(|name| name.ends_with(".tar.gz"))
    });
    let Some(url) = sources.and_then(|f| f["url"].as_str()) else {
        return Ok(Err("it publishes no sources".to_owned()));
    };
    if sources.is_some_and(|f| f["size"].as_u64().is_some_and(|size| size > MOST_SOURCES)) {
        return Ok(Err("its sources are too large to look in".to_owned()));
    }
    let Some(bytes) = get_bytes(agent, url, MOST_SOURCES)? else {
        return Err(format!("{url}: not there"));
    };
    Ok(match archived(&bytes, 1) {
        Ok(files) => named::of_files(&files),
        Err(e) => Err(format!("its sources cannot be read: {e}")),
    })
}

/// The licence files of an archive, under so many `folders` (`flask-3.0.0/LICENSE.rst` is
/// under one).
pub(crate) fn archived(bytes: &[u8], folders: usize) -> std::io::Result<Vec<(String, String)>> {
    let unpacked = flate2::read::GzDecoder::new(bytes).take(MOST_UNPACKED);
    let mut files = Vec::new();
    for entry in tar::Archive::new(unpacked).entries()? {
        let entry = entry?;
        let path = entry.path()?.into_owned();
        let mut parts = path.iter().filter(|part| *part != ".").skip(folders);
        let (Some(name), None) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = name.to_string_lossy().into_owned();
        if !named::file(&name) || !entry.header().entry_type().is_file() {
            continue;
        }
        let mut text = Vec::new();
        entry.take(MOST_TEXT).read_to_end(&mut text)?;
        files.push((name, String::from_utf8_lossy(&text).into_owned()));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_module_is_told_by_the_patterns_of_go() {
        let patterns = "corp.example.com,*.lan/team, git.?.org";
        for yes in [
            "corp.example.com/any/thing",
            "corp.example.com",
            "code.lan/team/tool",
            "git.a.org/x",
        ] {
            assert!(is_private(yes, patterns), "{yes}");
        }
        for no in [
            "example.com/corp.example.com",
            "code.lan/other",
            "code.lan",
            "git.ab.org/x",
        ] {
            assert!(!is_private(no, patterns), "{no}");
        }
        assert!(!is_private("github.com/a/b", ""));
        assert!(is_private("github.com/a/b", "github.com/[a-z]"));
    }

    #[test]
    fn what_deps_dev_finds_all_applies() {
        let of = |text: &str| of_deps_dev(&serde_json::from_str(text).unwrap()).map(|(id, _)| id);
        assert_eq!(of(r#"{"licenses":["MIT"]}"#).unwrap(), "MIT");
        assert_eq!(
            of(r#"{"licenses":["MIT OR ISC","Apache-2.0"]}"#).unwrap(),
            "(MIT OR ISC) AND Apache-2.0"
        );
        assert!(of(r#"{"licenses":["MIT","non-standard"]}"#).is_err());
        assert!(of("{}").is_err());
    }

    #[test]
    fn names_in_the_cache_of_go_and_in_an_address() {
        assert_eq!(
            in_cache("github.com/BurntSushi/toml"),
            "github.com/!burnt!sushi/toml"
        );
        assert_eq!(part("@types/node"), "@types%2Fnode");
        assert_eq!(part("v1.0.0+incompatible"), "v1.0.0%2Bincompatible");
    }
}
