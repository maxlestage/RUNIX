//! An npm registry, as the npm client speaks to one.
//!
//! - `npm publish` sends `PUT /NAME`: a document with the new version (its `package.json`
//!   and `dist`), its dist-tags, and the tarball in `_attachments`, in base64.
//! - `npm install` reads `GET /NAME` (the package document: every version, the
//!   dist-tags, when each was published), then the tarball each version points to.
//! - `npm dist-tag` reads and changes `/-/package/NAME/dist-tags[/TAG]`; `npm whoami`
//!   asks `/-/whoami`, `npm ping` `/-/ping`, `npm search` `/-/v1/search`.
//!
//! A version is never replaced; the tarball must be the package and version it says it
//! is, and match the `integrity` (SHA-512) it was published with.

use std::collections::BTreeMap;
use std::io::Read;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};

/// The largest tarball taken.
pub const MAX_TARBALL: usize = 32 * 1024 * 1024;

fn part(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(['.', '_'])
        && text.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_' | b'~')
        })
}

/// A package name: `name` or `@scope/name`, in lowercase URL-safe characters, 214 at
/// most, not starting with `.` or `_`.
pub fn valid_name(name: &str) -> bool {
    if name.len() > 214 {
        return false;
    }
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, rest)| part(scope) && part(rest)),
        None => part(name),
    }
}

/// The name as one segment of a URL: `@scope%2fname`.
pub fn encode(name: &str) -> String {
    name.replace('/', "%2f")
}

/// The file name of a tarball: `name-1.0.0.tgz` (without the scope).
pub fn tarball_name(name: &str, version: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    format!("{base}-{version}.tgz")
}

/// What a path under the registry asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Ping,
    WhoAmI,
    Search,
    /// `/-/package/NAME/dist-tags`.
    Tags(String),
    /// `/-/package/NAME/dist-tags/TAG`.
    Tag(String, String),
    /// `/NAME`.
    Package(String),
    /// `/NAME/-/FILE`.
    Tarball(String, String),
}

/// The route of a path under the registry (without its prefix), or none. The `/` of a
/// scoped name may come encoded (`%2f`) or not.
pub fn route(rest: &str) -> Option<Route> {
    let rest = rest.replace("%2f", "/").replace("%2F", "/");
    let rest = rest.trim_end_matches('/');
    match rest {
        "-/ping" => return Some(Route::Ping),
        "-/whoami" => return Some(Route::WhoAmI),
        "-/v1/search" => return Some(Route::Search),
        _ => {}
    }
    if let Some(after) = rest.strip_prefix("-/package/") {
        let (name, tail) = after.split_once("/dist-tags")?;
        if !valid_name(name) {
            return None;
        }
        return match tail.strip_prefix('/') {
            None if tail.is_empty() => Some(Route::Tags(name.to_owned())),
            Some(tag) if valid_tag(tag) => Some(Route::Tag(name.to_owned(), tag.to_owned())),
            _ => None,
        };
    }
    if let Some((name, file)) = rest.split_once("/-/") {
        return (valid_name(name) && file.ends_with(".tgz") && !file.contains('/'))
            .then(|| Route::Tarball(name.to_owned(), file.to_owned()));
    }
    valid_name(rest).then(|| Route::Package(rest.to_owned()))
}

/// A dist-tag: not a version, and plain.
pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && semver::Version::parse(tag).is_err()
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

/// A package, as a server keeps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    /// Every version, as its `package.json` and `dist` were published (the tarball URL
    /// is the server's, made when it is read).
    pub versions: BTreeMap<String, Value>,
    #[serde(rename = "dist-tags")]
    pub dist_tags: BTreeMap<String, String>,
    /// When each version was published, in seconds since 1970.
    pub time: BTreeMap<String, u64>,
    /// Who published each version.
    pub by: BTreeMap<String, String>,
}

/// A new version, accepted.
#[derive(Clone, Debug, PartialEq)]
pub struct Accepted {
    pub name: String,
    pub version: String,
    pub manifest: Value,
    pub dist_tags: BTreeMap<String, String>,
    pub file: String,
    pub tarball: Vec<u8>,
}

#[derive(Deserialize)]
struct Attachment {
    data: String,
}

#[derive(Deserialize)]
struct Sent {
    name: String,
    #[serde(default)]
    versions: BTreeMap<String, Value>,
    #[serde(default, rename = "dist-tags")]
    dist_tags: BTreeMap<String, String>,
    #[serde(default, rename = "_attachments")]
    attachments: BTreeMap<String, Attachment>,
}

/// `sha512-` and the SHA-512 in base64, as npm writes an integrity.
pub fn integrity(bytes: &[u8]) -> String {
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha512::digest(bytes))
    )
}

/// The `package.json` inside a tarball, which must be under `package/`.
fn package_json(tarball: &[u8]) -> Result<Value, String> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tarball));
    let entries = archive
        .entries()
        .map_err(|e| format!("the tarball is not a gzipped tar: {e}"))?;
    let mut unpacked = 0u64;
    let mut found = None;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("the tarball is not a gzipped tar: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("a path of the tarball: {e}"))?
            .into_owned();
        if path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(format!("the tarball holds {}", path.display()));
        }
        let mut bytes = Vec::new();
        entry
            .by_ref()
            .take(512 * 1024 * 1024 - unpacked)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        unpacked += bytes.len() as u64;
        if unpacked >= 512 * 1024 * 1024 {
            return Err("the tarball unpacks to more than 512 MiB".into());
        }
        if path == std::path::Path::new("package/package.json") {
            found = Some(
                serde_json::from_slice(&bytes)
                    .map_err(|e| format!("its package.json is not JSON: {e}"))?,
            );
        }
    }
    found.ok_or_else(|| "the tarball has no package/package.json".into())
}

/// The version `npm publish` sent, or why it is refused.
pub fn accept(name_in_url: &str, body: &[u8]) -> Result<Accepted, String> {
    let sent: Sent =
        serde_json::from_slice(body).map_err(|e| format!("the document is not readable: {e}"))?;
    if sent.name != name_in_url {
        return Err(format!(
            "the document is about {}, and was sent to {name_in_url}",
            sent.name
        ));
    }
    if !valid_name(&sent.name) {
        return Err(format!("`{}` is not a package name", sent.name));
    }
    let mut versions = sent.versions.into_iter();
    let (version, mut manifest) = match (versions.next(), versions.next()) {
        (Some(v), None) => v,
        _ => return Err("one version is published at a time".into()),
    };
    semver::Version::parse(&version)
        .map_err(|e| format!("`{version}` is not a semantic version: {e}"))?;
    if manifest.get("name").and_then(Value::as_str) != Some(sent.name.as_str())
        || manifest.get("version").and_then(Value::as_str) != Some(version.as_str())
    {
        return Err(format!(
            "the version {version} does not say it is {}@{version}",
            sent.name
        ));
    }
    let file = tarball_name(&sent.name, &version);
    let mut attachments = sent.attachments.into_iter();
    let data = match (attachments.next(), attachments.next()) {
        // npm names it with its scope (`@scope/name-1.0.0.tgz`); others without.
        (Some((key, a)), None) if key == file || key == format!("{}-{version}.tgz", sent.name) => {
            a.data
        }
        (Some((key, _)), None) => return Err(format!("the tarball is {key}, not {file}")),
        _ => return Err("one tarball is published with its version".into()),
    };
    let tarball = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|e| format!("the tarball is not in base64: {e}"))?;
    if tarball.len() > MAX_TARBALL {
        return Err(format!("the tarball is larger than {MAX_TARBALL} bytes"));
    }
    let computed = integrity(&tarball);
    if let Some(claimed) = manifest.pointer("/dist/integrity").and_then(Value::as_str)
        && claimed.starts_with("sha512-")
        && claimed != computed
    {
        return Err(format!(
            "the tarball is {computed}, not the {claimed} it was published with"
        ));
    }
    let inside = package_json(&tarball)?;
    if inside.get("name").and_then(Value::as_str) != Some(sent.name.as_str())
        || inside.get("version").and_then(Value::as_str) != Some(version.as_str())
    {
        return Err(format!(
            "the tarball is not {}@{version}: its package.json says otherwise",
            sent.name
        ));
    }
    for (tag, target) in &sent.dist_tags {
        if !valid_tag(tag) || target != &version {
            return Err(format!("the dist-tag {tag} cannot point to {target}"));
        }
    }
    if let Some(dist) = manifest.get_mut("dist").and_then(Value::as_object_mut) {
        dist.insert("integrity".into(), Value::String(computed));
        dist.remove("tarball");
    } else if let Some(m) = manifest.as_object_mut() {
        m.insert("dist".into(), json!({ "integrity": computed }));
    }
    Ok(Accepted {
        name: sent.name,
        version,
        manifest,
        dist_tags: sent.dist_tags,
        file,
        tarball,
    })
}

/// Seconds since 1970, as `2026-12-03T02:40:00.000Z`.
pub fn iso(at: u64) -> String {
    let (days, secs) = (at / 86_400, at % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

impl Package {
    /// The document `npm install` and `npm view` read; the tarballs at `base` (the
    /// address of the registry, without its last `/`).
    pub fn document(&self, base: &str) -> Value {
        let mut versions = serde_json::Map::new();
        for (version, manifest) in &self.versions {
            let mut m = manifest.clone();
            let url = format!(
                "{base}/{}/-/{}",
                encode(&self.name),
                tarball_name(&self.name, version)
            );
            if let Some(dist) = m.get_mut("dist").and_then(Value::as_object_mut) {
                dist.insert("tarball".into(), Value::String(url));
            }
            versions.insert(version.clone(), m);
        }
        let mut time = serde_json::Map::new();
        if let (Some(first), Some(last)) = (self.time.values().min(), self.time.values().max()) {
            time.insert("created".into(), Value::String(iso(*first)));
            time.insert("modified".into(), Value::String(iso(*last)));
        }
        for (version, at) in &self.time {
            time.insert(version.clone(), Value::String(iso(*at)));
        }
        let latest = self
            .dist_tags
            .get("latest")
            .and_then(|v| self.versions.get(v));
        json!({
            "_id": self.name,
            "name": self.name,
            "description": latest.and_then(|m| m.get("description")).cloned().unwrap_or(Value::Null),
            "dist-tags": self.dist_tags,
            "versions": versions,
            "time": time,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tarball(files: &[(&str, &str)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        for (path, text) in files {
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

    fn publish(name: &str, version: &str, inside: &str, integrity_of: Option<&[u8]>) -> Vec<u8> {
        let t = tarball(&[
            ("package/package.json", inside),
            ("package/index.js", "module.exports = 1;\n"),
        ]);
        let dist = match integrity_of {
            Some(bytes) => json!({ "integrity": integrity(bytes), "shasum": "0" }),
            None => json!({ "shasum": "0" }),
        };
        serde_json::to_vec(&json!({
            "_id": name, "name": name, "description": "hi",
            "dist-tags": { "latest": version },
            "versions": { version: { "name": name, "version": version, "description": "hi", "dist": dist } },
            "_attachments": { tarball_name(name, version): {
                "content_type": "application/octet-stream",
                "data": base64::engine::general_purpose::STANDARD.encode(&t),
                "length": t.len()
            } }
        }))
        .unwrap()
    }

    #[test]
    fn names_routes_and_tags() {
        for good in ["hello", "@runix/hello", "a.b-c_d", "x~y"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in [
            "",
            "Hello",
            ".x",
            "_x",
            "@runix",
            "@/x",
            "a/b",
            "a b",
            &"x".repeat(215),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert_eq!(encode("@runix/hello"), "@runix%2fhello");
        assert_eq!(tarball_name("@runix/hello", "1.0.0"), "hello-1.0.0.tgz");
        assert_eq!(route("-/ping"), Some(Route::Ping));
        assert_eq!(route("-/whoami"), Some(Route::WhoAmI));
        assert_eq!(route("-/v1/search"), Some(Route::Search));
        assert_eq!(
            route("@runix%2fhello"),
            Some(Route::Package("@runix/hello".into()))
        );
        assert_eq!(
            route("@runix/hello"),
            Some(Route::Package("@runix/hello".into()))
        );
        assert_eq!(
            route("@runix%2fhello/-/hello-1.0.0.tgz"),
            Some(Route::Tarball(
                "@runix/hello".into(),
                "hello-1.0.0.tgz".into()
            ))
        );
        assert_eq!(
            route("-/package/@runix%2fhello/dist-tags"),
            Some(Route::Tags("@runix/hello".into()))
        );
        assert_eq!(
            route("-/package/hello/dist-tags/beta"),
            Some(Route::Tag("hello".into(), "beta".into()))
        );
        assert_eq!(route("-/package/hello/dist-tags/1.0.0"), None);
        assert_eq!(route("Hello"), None);
        assert_eq!(route("hello/-/../x.tgz"), None);
        assert!(valid_tag("latest") && valid_tag("next-2") && !valid_tag("2.0.0"));
        assert_eq!(iso(1_796_341_200), "2026-12-03T23:40:00.000Z");
    }

    #[test]
    fn a_publication_is_checked_against_its_tarball() {
        let good = r#"{"name":"@runix/hello","version":"1.0.0"}"#;
        let body = publish("@runix/hello", "1.0.0", good, None);
        let a = accept("@runix/hello", &body).unwrap();
        assert_eq!(
            (a.version.as_str(), a.file.as_str()),
            ("1.0.0", "hello-1.0.0.tgz")
        );
        assert_eq!(a.dist_tags["latest"], "1.0.0");
        let computed = a.manifest["dist"]["integrity"].as_str().unwrap().to_owned();
        assert_eq!(computed, integrity(&a.tarball));
        assert!(a.manifest["dist"].get("tarball").is_none());

        // Served with the tarball at the server's address.
        let mut p = Package {
            name: a.name.clone(),
            ..Package::default()
        };
        p.versions.insert(a.version.clone(), a.manifest.clone());
        p.dist_tags = a.dist_tags.clone();
        p.time.insert(a.version.clone(), 1_796_341_200);
        let doc = p.document("http://127.0.0.1:7878/registry/npm");
        assert_eq!(
            doc["versions"]["1.0.0"]["dist"]["tarball"],
            "http://127.0.0.1:7878/registry/npm/@runix%2fhello/-/hello-1.0.0.tgz"
        );
        assert_eq!(doc["time"]["1.0.0"], "2026-12-03T23:40:00.000Z");
        assert_eq!(doc["description"], "hi");

        // Refused: another name in the URL, a tarball of another version, an integrity
        // that is not the tarball's, a version that is not semantic.
        assert!(
            accept("hello", &body)
                .unwrap_err()
                .contains("sent to hello")
        );
        let other = publish(
            "@runix/hello",
            "1.0.0",
            r#"{"name":"@runix/hello","version":"2.0.0"}"#,
            None,
        );
        assert!(
            accept("@runix/hello", &other)
                .unwrap_err()
                .contains("package.json says otherwise")
        );
        let lying = publish("@runix/hello", "1.0.0", good, Some(b"something else"));
        assert!(
            accept("@runix/hello", &lying)
                .unwrap_err()
                .contains("it was published with")
        );
        let loose = publish(
            "@runix/hello",
            "1.0",
            r#"{"name":"@runix/hello","version":"1.0"}"#,
            None,
        );
        assert!(
            accept("@runix/hello", &loose)
                .unwrap_err()
                .contains("semantic version")
        );
        assert!(accept("@runix/hello", b"{").is_err());
    }
}
