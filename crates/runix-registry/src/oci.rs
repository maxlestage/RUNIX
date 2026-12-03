//! A container registry, as the OCI Distribution Specification defines it: the paths
//! under `/v2/`, the names of repositories, tags and digests, and what a manifest
//! refers to (the blobs of an image, the manifests of an index).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The manifests taken: Docker's and OCI's, images and indexes (lists).
pub const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
pub const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
pub const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";

/// The largest manifest taken.
pub const MAX_MANIFEST: usize = 4 * 1024 * 1024;

/// One component of a repository name: `[a-z0-9]+((\.|_|__|-+)[a-z0-9]+)*`.
fn component(part: &str) -> bool {
    let bytes = part.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit()
        || !bytes[bytes.len() - 1].is_ascii_lowercase() && !bytes[bytes.len() - 1].is_ascii_digit()
    {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            i += 1;
            continue;
        }
        // A separator: `.`, `_`, `__` or `-`+, between alphanumerics.
        let start = i;
        while i < bytes.len() && matches!(bytes[i], b'.' | b'_' | b'-') {
            i += 1;
        }
        let sep = &part[start..i];
        if !(sep == "." || sep == "_" || sep == "__" || sep.bytes().all(|c| c == b'-')) {
            return false;
        }
    }
    true
}

/// A repository name: lowercase components separated by `/`, 255 characters at most.
pub fn valid_repository(name: &str) -> bool {
    name.len() <= 255 && name.split('/').all(component)
}

/// A tag: `[a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}`.
pub fn valid_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && (bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// A digest this registry computes: `sha256:` and 64 lowercase hexadecimal digits.
pub fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// The digest of some bytes.
pub fn digest(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// A manifest kept by a server, in a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub repository: String,
    pub digest: String,
    pub media_type: String,
    /// Its size, in bytes.
    pub size: u64,
    /// The tags that name it.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The token that pushed it.
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
}

/// What a path under `/v2/` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// `/v2/`: whether the registry is there, and who may use it.
    Base,
    /// `/v2/_catalog`.
    Catalog,
    /// `/v2/NAME/tags/list`.
    Tags(String),
    /// `/v2/NAME/manifests/REFERENCE` (a tag or a digest).
    Manifest(String, String),
    /// `/v2/NAME/blobs/DIGEST`.
    Blob(String, String),
    /// `/v2/NAME/blobs/uploads/`: a new upload.
    Uploads(String),
    /// `/v2/NAME/blobs/uploads/ID`: an upload under way.
    Upload(String, String),
}

impl Route {
    /// The repository it is about, if any.
    pub fn repository(&self) -> Option<&str> {
        match self {
            Route::Base | Route::Catalog => None,
            Route::Tags(n)
            | Route::Manifest(n, _)
            | Route::Blob(n, _)
            | Route::Uploads(n)
            | Route::Upload(n, _) => Some(n),
        }
    }
}

/// The route of a path under `/v2/` (without `/v2/`), or none.
pub fn route(rest: &str) -> Option<Route> {
    if rest.is_empty() {
        return Some(Route::Base);
    }
    if rest == "_catalog" {
        return Some(Route::Catalog);
    }
    let named = |name: &str| valid_repository(name).then(|| name.to_owned());
    if let Some(name) = rest.strip_suffix("/tags/list") {
        return named(name).map(Route::Tags);
    }
    if let Some(name) = rest
        .strip_suffix("/blobs/uploads/")
        .or_else(|| rest.strip_suffix("/blobs/uploads"))
    {
        return named(name).map(Route::Uploads);
    }
    if let Some((name, id)) = rest.rsplit_once("/blobs/uploads/") {
        let id_ok = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit());
        return named(name)
            .filter(|_| id_ok)
            .map(|n| Route::Upload(n, id.to_owned()));
    }
    if let Some((name, digest)) = rest.rsplit_once("/blobs/") {
        return named(name)
            .filter(|_| valid_digest(digest))
            .map(|n| Route::Blob(n, digest.to_owned()));
    }
    if let Some((name, reference)) = rest.rsplit_once("/manifests/") {
        return named(name)
            .filter(|_| valid_tag(reference) || valid_digest(reference))
            .map(|n| Route::Manifest(n, reference.to_owned()));
    }
    None
}

#[derive(Deserialize)]
struct Descriptor {
    digest: String,
    /// Layers kept elsewhere (`urls`) are not asked of the registry.
    #[serde(default)]
    urls: Vec<String>,
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default, rename = "schemaVersion")]
    schema_version: Option<u32>,
    #[serde(default, rename = "mediaType")]
    media_type: Option<String>,
    #[serde(default)]
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Vec<Descriptor>,
    #[serde(default)]
    manifests: Vec<Descriptor>,
    #[serde(default)]
    subject: Option<Descriptor>,
}

/// What a manifest is, and what it refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub media_type: String,
    /// The blobs it needs (the configuration and the layers of an image).
    pub blobs: Vec<String>,
    /// The manifests it needs (those of an index).
    pub manifests: Vec<String>,
}

/// Reads a manifest sent with `content_type`, or says why it is refused.
pub fn manifest(bytes: &[u8], content_type: Option<&str>) -> Result<Manifest, String> {
    let raw: Raw =
        serde_json::from_slice(bytes).map_err(|e| format!("the manifest is not JSON: {e}"))?;
    if raw.schema_version != Some(2) {
        return Err("the manifest is not of schema version 2".into());
    }
    let declared = content_type
        .map(|t| t.split(';').next().unwrap_or(t).trim().to_owned())
        .filter(|t| !t.is_empty() && t != "application/json" && t != "application/octet-stream");
    let media_type = match (&raw.media_type, &declared) {
        (Some(inside), Some(header)) if inside != header => {
            return Err(format!(
                "the manifest says it is {inside}, and was sent as {header}"
            ));
        }
        (Some(t), _) | (None, Some(t)) => t.clone(),
        // An OCI manifest may leave its media type out: an image has a configuration.
        (None, None) if raw.config.is_some() => OCI_MANIFEST.to_owned(),
        (None, None) => OCI_INDEX.to_owned(),
    };
    let checked = |d: &Descriptor| -> Result<Option<String>, String> {
        if !d.urls.is_empty() {
            return Ok(None);
        }
        if valid_digest(&d.digest) {
            Ok(Some(d.digest.clone()))
        } else {
            Err(format!("`{}` is not a sha256 digest", d.digest))
        }
    };
    match media_type.as_str() {
        DOCKER_MANIFEST | OCI_MANIFEST => {
            let config = raw
                .config
                .as_ref()
                .ok_or("an image manifest has a configuration")?;
            let mut blobs = Vec::new();
            for d in std::iter::once(config).chain(&raw.layers) {
                blobs.extend(checked(d)?);
            }
            Ok(Manifest {
                media_type,
                blobs,
                manifests: Vec::new(),
            })
        }
        DOCKER_LIST | OCI_INDEX => {
            let mut manifests = Vec::new();
            for d in &raw.manifests {
                manifests.extend(checked(d)?);
            }
            // The subject of a referrer may come later: it is not asked for.
            let _ = &raw.subject;
            Ok(Manifest {
                media_type,
                blobs: Vec::new(),
                manifests,
            })
        }
        other => Err(format!("manifests of the type {other} are not taken")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn names_tags_and_digests() {
        for good in [
            "hello",
            "team/hello",
            "a/b/c",
            "my-app",
            "my__app",
            "x.y",
            "a--b",
            "0",
        ] {
            assert!(valid_repository(good), "{good}");
        }
        for bad in [
            "", "Hello", "team/", "/x", "a_-b", "-a", "a-", "a...b", "a/../b", "é",
        ] {
            assert!(!valid_repository(bad), "{bad}");
        }
        assert!(valid_tag("1.0") && valid_tag("latest") && valid_tag("_x-y.z"));
        assert!(
            !valid_tag(".x") && !valid_tag("") && !valid_tag(&"a".repeat(129)) && !valid_tag("a/b")
        );
        assert!(valid_digest(D));
        assert!(
            !valid_digest("sha256:ABC")
                && !valid_digest("sha512:00")
                && !valid_digest(&D.to_uppercase())
        );
        assert_eq!(
            digest(b""),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn paths_become_routes() {
        assert_eq!(route(""), Some(Route::Base));
        assert_eq!(route("_catalog"), Some(Route::Catalog));
        assert_eq!(
            route("team/hello/tags/list"),
            Some(Route::Tags("team/hello".into()))
        );
        assert_eq!(
            route("team/hello/manifests/1.0"),
            Some(Route::Manifest("team/hello".into(), "1.0".into()))
        );
        assert_eq!(
            route(&format!("team/hello/manifests/{D}")),
            Some(Route::Manifest("team/hello".into(), D.into()))
        );
        assert_eq!(
            route(&format!("hello/blobs/{D}")),
            Some(Route::Blob("hello".into(), D.into()))
        );
        assert_eq!(
            route("hello/blobs/uploads/"),
            Some(Route::Uploads("hello".into()))
        );
        assert_eq!(
            route("hello/blobs/uploads/0af3"),
            Some(Route::Upload("hello".into(), "0af3".into()))
        );
        // A repository may itself be named `blobs` or `manifests`.
        assert_eq!(
            route("blobs/manifests/latest"),
            Some(Route::Manifest("blobs".into(), "latest".into()))
        );
        for bad in [
            "1",
            "Hello/tags/list",
            "hello/blobs/sha256:00",
            "hello/blobs/uploads/../x",
            "hello/manifests/a b",
            "hello/other",
        ] {
            assert_eq!(route(bad), None, "{bad}");
        }
    }

    #[test]
    fn manifests_say_what_they_need() {
        let image = format!(
            r#"{{"schemaVersion":2,"mediaType":"{DOCKER_MANIFEST}","config":{{"digest":"{D}","size":1}},
               "layers":[{{"digest":"{D}","size":2}},{{"digest":"sha256:x","urls":["https://elsewhere"]}}]}}"#
        );
        let m = manifest(image.as_bytes(), Some(DOCKER_MANIFEST)).unwrap();
        assert_eq!((m.media_type.as_str(), m.blobs.len()), (DOCKER_MANIFEST, 2));
        let index = format!(r#"{{"schemaVersion":2,"manifests":[{{"digest":"{D}"}}]}}"#);
        let m = manifest(index.as_bytes(), Some(OCI_INDEX)).unwrap();
        assert_eq!((m.media_type.as_str(), m.manifests.len()), (OCI_INDEX, 1));
        // Without a media type anywhere: an image if it has a configuration.
        let bare = format!(r#"{{"schemaVersion":2,"config":{{"digest":"{D}"}},"layers":[]}}"#);
        assert_eq!(
            manifest(bare.as_bytes(), None).unwrap().media_type,
            OCI_MANIFEST
        );
        // Refused: not JSON, schema 1, two media types, an unknown type, a bad digest.
        assert!(manifest(b"nope", None).is_err());
        assert!(manifest(br#"{"schemaVersion":1}"#, None).is_err());
        assert!(
            manifest(image.as_bytes(), Some(OCI_MANIFEST))
                .unwrap_err()
                .contains("sent as")
        );
        assert!(manifest(br#"{"schemaVersion":2,"mediaType":"text/plain"}"#, None).is_err());
        let bad = r#"{"schemaVersion":2,"config":{"digest":"md5:00"},"layers":[]}"#;
        assert!(
            manifest(bad.as_bytes(), None)
                .unwrap_err()
                .contains("not a sha256")
        );
    }
}
