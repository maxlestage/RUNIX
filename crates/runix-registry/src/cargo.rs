//! A Cargo registry: what `cargo publish` sends, what the sparse index serves, and the
//! checks between the two.
//!
//! - `cargo publish` sends `PUT /api/v1/crates/new`: the length of the metadata (4 bytes,
//!   little-endian), the metadata in JSON, the length of the `.crate` file, the file.
//! - The index has one file per crate, at a path made from its name (`1/a`, `2/ab`,
//!   `3/a/abc`, `se/rd/serde`), one line of JSON per version, the oldest first.
//! - A version is never replaced nor removed: it can only be yanked (new projects no
//!   longer pick it) and unyanked.

use std::collections::BTreeMap;
use std::io::Read;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The largest `.crate` file taken: 10 MiB, as crates.io.
pub const MAX_CRATE: usize = 10 * 1024 * 1024;

/// The largest metadata taken.
const MAX_METADATA: usize = 1024 * 1024;

/// A name a crate can have: ASCII letters, digits, `-` and `_`, starting with a letter,
/// 64 at most.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Two names Cargo takes for the same crate have the same canonical form: in lowercase,
/// `_` as `-`.
pub fn canonical(name: &str) -> String {
    name.to_ascii_lowercase().replace('_', "-")
}

/// Where the index keeps a crate: `1/a`, `2/ab`, `3/a/abc`, `se/rd/serde`, in lowercase.
pub fn index_path(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    match name.len() {
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

/// A dependency, as `cargo publish` describes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDependency {
    pub name: String,
    pub version_req: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default = "yes")]
    pub default_features: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    /// The index of the registry it comes from, when it is not this one.
    #[serde(default)]
    pub registry: Option<String>,
    /// The name it is used under, when it is renamed.
    #[serde(default)]
    pub explicit_name_in_toml: Option<String>,
}

fn yes() -> bool {
    true
}

/// A crate, as `cargo publish` describes it (what the registry keeps of it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewCrate {
    pub name: String,
    pub vers: String,
    #[serde(default)]
    pub deps: Vec<NewDependency>,
    #[serde(default)]
    pub features: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub links: Option<String>,
    #[serde(default)]
    pub rust_version: Option<String>,
}

/// A dependency, as the index gives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexDependency {
    /// The name it is used under.
    pub name: String,
    pub req: String,
    pub features: Vec<String>,
    pub optional: bool,
    pub default_features: bool,
    pub target: Option<String>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
    /// The crate itself, when it is renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
}

/// A version of a crate: one line of the index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub name: String,
    pub vers: String,
    pub deps: Vec<IndexDependency>,
    /// The SHA-256 of the `.crate` file.
    pub cksum: String,
    pub features: BTreeMap<String, Vec<String>>,
    /// The features that use `dep:` or `?/` (which older versions of Cargo cannot read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features2: Option<BTreeMap<String, Vec<String>>>,
    pub yanked: bool,
    #[serde(default)]
    pub links: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rust_version: Option<String>,
    pub v: u32,
}

/// A version published to a RUNIX server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub entry: IndexEntry,
    #[serde(default)]
    pub description: Option<String>,
    /// The token that published it.
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
    /// The order of publication, from 1.
    pub seq: u64,
}

/// What `cargo publish` sent: the metadata and the `.crate` file.
pub fn split(body: &[u8]) -> Result<(NewCrate, &[u8]), String> {
    fn length(body: &[u8], at: usize) -> Result<usize, String> {
        let bytes: [u8; 4] = body
            .get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .ok_or("the request ends too soon")?;
        Ok(u32::from_le_bytes(bytes) as usize)
    }
    let json_len = length(body, 0)?;
    if json_len > MAX_METADATA {
        return Err("the metadata is too large".into());
    }
    let json = body
        .get(4..4 + json_len)
        .ok_or("the request ends inside the metadata")?;
    let meta: NewCrate =
        serde_json::from_slice(json).map_err(|e| format!("the metadata is not readable: {e}"))?;
    let at = 4 + json_len;
    let crate_len = length(body, at)?;
    if crate_len > MAX_CRATE {
        return Err(format!(
            "the crate file is {crate_len} bytes: {MAX_CRATE} at most"
        ));
    }
    let file = body
        .get(at + 4..at + 4 + crate_len)
        .ok_or("the request ends inside the crate file")?;
    if body.len() != at + 4 + crate_len {
        return Err("there is more after the crate file".into());
    }
    Ok((meta, file))
}

/// Whether the `.crate` file is what it says: a gzipped tar whose every entry is under
/// `{name}-{version}/`, with its `Cargo.toml`.
fn check_archive(name: &str, version: &str, file: &[u8]) -> Result<(), String> {
    let prefix = format!("{name}-{version}");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut manifest = false;
    let mut unpacked = 0u64;
    let entries = archive
        .entries()
        .map_err(|e| format!("the crate file is not a gzipped tar: {e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("the crate file is not a gzipped tar: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("a path of the crate file: {e}"))?
            .into_owned();
        let mut parts = path.components();
        let top = parts
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned());
        if top.as_deref() != Some(&prefix)
            || path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(format!(
                "the crate file holds {}: everything is under {prefix}/",
                path.display()
            ));
        }
        if parts.as_path() == std::path::Path::new("Cargo.toml") {
            manifest = true;
        }
        // Read through, so that a bomb is caught: 512 MiB unpacked at most.
        let mut sink = [0u8; 8192];
        loop {
            let n = entry.read(&mut sink).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            unpacked += n as u64;
            if unpacked > 512 * 1024 * 1024 {
                return Err("the crate file unpacks to more than 512 MiB".into());
            }
        }
    }
    if !manifest {
        return Err(format!("the crate file has no {prefix}/Cargo.toml"));
    }
    Ok(())
}

/// The line of the index for a crate just published, or why it is refused.
pub fn entry(meta: &NewCrate, file: &[u8]) -> Result<IndexEntry, String> {
    if !valid_name(&meta.name) {
        return Err(format!(
            "`{}` is not a crate name: ASCII letters, digits, `-` and `_`, starting with a letter, 64 at most",
            meta.name
        ));
    }
    semver::Version::parse(&meta.vers)
        .map_err(|e| format!("`{}` is not a semantic version: {e}", meta.vers))?;
    let mut deps = Vec::new();
    for d in &meta.deps {
        semver::VersionReq::parse(&d.version_req).map_err(|e| {
            format!(
                "the dependency {} asks for `{}`: {e}",
                d.name, d.version_req
            )
        })?;
        if !valid_name(&d.name) {
            return Err(format!("`{}` is not a crate name", d.name));
        }
        let kind = d.kind.clone().unwrap_or_else(|| "normal".into());
        if !matches!(kind.as_str(), "normal" | "dev" | "build") {
            return Err(format!("the dependency {} is of the kind `{kind}`", d.name));
        }
        let (name, package) = match &d.explicit_name_in_toml {
            Some(renamed) => (renamed.clone(), Some(d.name.clone())),
            None => (d.name.clone(), None),
        };
        deps.push(IndexDependency {
            name,
            req: d.version_req.clone(),
            features: d.features.clone(),
            optional: d.optional,
            default_features: d.default_features,
            target: d.target.clone(),
            kind,
            registry: d.registry.clone(),
            package,
        });
    }
    check_archive(&meta.name, &meta.vers, file)?;
    let (features2, features): (BTreeMap<_, _>, BTreeMap<_, _>) =
        meta.features.clone().into_iter().partition(|(_, values)| {
            values
                .iter()
                .any(|v: &String| v.starts_with("dep:") || v.contains("?/"))
        });
    let cksum: String = Sha256::digest(file)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(IndexEntry {
        name: meta.name.clone(),
        vers: meta.vers.clone(),
        deps,
        cksum,
        features,
        v: if features2.is_empty() { 1 } else { 2 },
        features2: (!features2.is_empty()).then_some(features2),
        yanked: false,
        links: meta.links.clone(),
        rust_version: meta.rust_version.clone(),
    })
}

/// The index file of a crate: one line per version, the oldest first.
pub fn index_file<'a>(versions: impl Iterator<Item = &'a IndexEntry>) -> String {
    let mut out = String::new();
    for entry in versions {
        out.push_str(&serde_json::to_string(entry).unwrap_or_default());
        out.push('\n');
    }
    out
}

/// The newest version of those given, yanked ones last.
pub fn newest<'a>(versions: impl Iterator<Item = &'a IndexEntry>) -> Option<&'a IndexEntry> {
    versions.max_by(|a, b| {
        let parse = |e: &IndexEntry| semver::Version::parse(&e.vers).ok();
        (!a.yanked, parse(a)).cmp(&(!b.yanked, parse(b)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        for (path, text) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, path, text.as_bytes())
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn body(meta: &serde_json::Value, file: &[u8]) -> Vec<u8> {
        let json = serde_json::to_vec(meta).unwrap();
        let mut out = (json.len() as u32).to_le_bytes().to_vec();
        out.extend(json);
        out.extend((file.len() as u32).to_le_bytes());
        out.extend(file);
        out
    }

    #[test]
    fn the_index_is_laid_out_as_cargo_reads_it() {
        assert_eq!(index_path("a"), "1/a");
        assert_eq!(index_path("ab"), "2/ab");
        assert_eq!(index_path("abc"), "3/a/abc");
        assert_eq!(index_path("Serde"), "se/rd/serde");
        assert_eq!(index_path("hello-runix"), "he/ll/hello-runix");
        assert_eq!(canonical("Hello_World"), "hello-world");
        for good in ["a", "serde_json", "hello-runix", "X11"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "1abc", "-x", "a b", "été", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_publication_becomes_a_line_of_the_index() {
        let file = archive(&[
            (
                "hello-runix-0.1.0/Cargo.toml",
                "[package]\nname = \"hello-runix\"\n",
            ),
            ("hello-runix-0.1.0/src/lib.rs", "pub fn hi() {}\n"),
        ]);
        let meta = serde_json::json!({
            "name": "hello-runix", "vers": "0.1.0",
            "deps": [
                { "name": "serde", "version_req": "^1.0", "features": ["derive"], "optional": true,
                  "default_features": true, "target": null, "kind": "normal",
                  "registry": "https://github.com/rust-lang/crates.io-index" },
                { "name": "log-runix", "version_req": "^0.2", "features": [], "optional": false,
                  "default_features": false, "target": "cfg(unix)", "kind": "dev",
                  "registry": null, "explicit_name_in_toml": "log" }
            ],
            "features": { "default": ["std"], "std": [], "json": ["dep:serde"] },
            "description": "Says hello", "links": null, "rust_version": "1.85"
        });
        let sent = body(&meta, &file);
        let (parsed, got) = split(&sent).unwrap();
        assert_eq!(got, file.as_slice());
        let e = entry(&parsed, got).unwrap();
        assert_eq!(e.cksum.len(), 64);
        assert_eq!(e.v, 2);
        assert_eq!(e.features.keys().collect::<Vec<_>>(), ["default", "std"]);
        assert_eq!(
            e.features2.as_ref().unwrap()["json"],
            vec!["dep:serde".to_owned()]
        );
        assert_eq!(e.deps[0].req, "^1.0");
        assert_eq!(e.deps[0].kind, "normal");
        assert_eq!(
            (e.deps[1].name.as_str(), e.deps[1].package.as_deref()),
            ("log", Some("log-runix"))
        );
        let line = index_file([&e].into_iter());
        let back: IndexEntry = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(back, e);
        assert!(!line.contains("\"registry\":null"), "{line}");
    }

    #[test]
    fn what_is_not_a_crate_is_refused() {
        let good = archive(&[("x-1.0.0/Cargo.toml", "")]);
        let meta = |name: &str, vers: &str| NewCrate {
            name: name.into(),
            vers: vers.into(),
            deps: Vec::new(),
            features: BTreeMap::new(),
            description: None,
            license: None,
            repository: None,
            links: None,
            rust_version: None,
        };
        assert!(entry(&meta("x", "1.0.0"), &good).is_ok());
        assert!(
            entry(&meta("x", "1.0"), &good)
                .unwrap_err()
                .contains("semantic version")
        );
        assert!(
            entry(&meta("1x", "1.0.0"), &good)
                .unwrap_err()
                .contains("crate name")
        );
        // The archive of another crate, of another version, without a manifest, or
        // with a path that climbs out.
        assert!(
            entry(&meta("y", "1.0.0"), &good)
                .unwrap_err()
                .contains("under y-1.0.0/")
        );
        assert!(entry(&meta("x", "2.0.0"), &good).is_err());
        let bare = archive(&[("x-1.0.0/src/lib.rs", "")]);
        assert!(
            entry(&meta("x", "1.0.0"), &bare)
                .unwrap_err()
                .contains("no x-1.0.0/Cargo.toml")
        );
        assert!(entry(&meta("x", "1.0.0"), b"not gzip").is_err());
        let mut bad_req = meta("x", "1.0.0");
        bad_req.deps.push(NewDependency {
            name: "y".into(),
            version_req: "not a requirement".into(),
            features: Vec::new(),
            optional: false,
            default_features: true,
            target: None,
            kind: None,
            registry: None,
            explicit_name_in_toml: None,
        });
        assert!(entry(&bad_req, &good).unwrap_err().contains("asks for"));
        // A body cut short, or with more after it.
        let sent = body(&serde_json::to_value(meta("x", "1.0.0")).unwrap(), &good);
        assert!(split(&sent[..sent.len() - 1]).is_err());
        let mut longer = sent.clone();
        longer.push(0);
        assert!(split(&longer).is_err());
        assert!(split(&[1, 0]).is_err());
    }

    #[test]
    fn the_newest_is_the_highest_version_not_yanked() {
        let e = |vers: &str, yanked: bool| IndexEntry {
            name: "x".into(),
            vers: vers.into(),
            deps: Vec::new(),
            cksum: String::new(),
            features: BTreeMap::new(),
            features2: None,
            yanked,
            links: None,
            rust_version: None,
            v: 1,
        };
        let all = [e("0.9.0", false), e("0.10.0", false), e("1.0.0", true)];
        assert_eq!(newest(all.iter()).unwrap().vers, "0.10.0");
    }
}
