//! The charts of Helm, as `helm push` keeps them in a container registry (an OCI manifest
//! whose configuration is the `Chart.yaml`, and whose layer is the archive), and the
//! classic repository made from them: the `index.yaml` that `helm repo add` reads.

use serde::Deserialize;
use serde_json::{Map, Value, json};

const CONFIG: &str = "application/vnd.cncf.helm.config.v1+json";
const ARCHIVE: &str = "application/vnd.cncf.helm.chart.content.v1.tar+gzip";
const PROVENANCE: &str = "application/vnd.cncf.helm.chart.provenance.v1.prov";
/// The largest configuration read.
pub const MAX_CONFIG: u64 = 1024 * 1024;

/// A chart of the container registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chart {
    pub name: String,
    pub version: String,
    /// Its `Chart.yaml`.
    metadata: Map<String, Value>,
    /// The digest of its archive (`sha256:…`), and its size.
    pub archive: (String, u64),
    /// The digest of its provenance (`helm package --sign`), when it was pushed with it.
    pub provenance: Option<String>,
}

impl Chart {
    /// `app-1.0.0.tgz`.
    pub fn file_name(&self) -> String {
        format!("{}-{}.tgz", self.name, self.version)
    }
}

#[derive(Deserialize)]
struct Descriptor {
    #[serde(default, rename = "mediaType")]
    media_type: String,
    digest: String,
    #[serde(default)]
    size: u64,
}

/// What a manifest says of a chart: where its `Chart.yaml` is, and its archive.
pub struct Found {
    pub config: String,
    archive: (String, u64),
    provenance: Option<String>,
}

/// Whether a manifest of the container registry is that of a chart.
pub fn in_manifest(manifest: &[u8]) -> Option<Found> {
    #[derive(Deserialize)]
    struct Manifest {
        config: Descriptor,
        #[serde(default)]
        layers: Vec<Descriptor>,
    }
    let manifest: Manifest = serde_json::from_slice(manifest).ok()?;
    let is = (manifest.config).media_type == CONFIG && manifest.config.size <= MAX_CONFIG;
    let layer = |kind: &str| manifest.layers.iter().find(|l| l.media_type == kind);
    let archive = layer(ARCHIVE).filter(|_| is)?;
    Some(Found {
        config: manifest.config.digest.clone(),
        archive: (archive.digest.clone(), archive.size),
        provenance: layer(PROVENANCE).map(|l| l.digest.clone()),
    })
}

/// The chart whose configuration is `config`; none when its name or its version could not
/// be those of a file.
pub fn chart(found: Found, config: &[u8]) -> Option<Chart> {
    let metadata: Map<String, Value> = serde_json::from_slice(config).ok()?;
    let word = |name: &str| {
        let word = metadata.get(name)?.as_str()?;
        let good = |b: u8| b.is_ascii_alphanumeric() || b"-_.+".contains(&b);
        (!word.is_empty() && !word.starts_with('.') && word.bytes().all(good))
            .then(|| word.to_owned())
    };
    Some(Chart {
        name: word("name")?,
        version: word("version")?,
        metadata,
        archive: found.archive,
        provenance: found.provenance,
    })
}

/// The index of a repository: each chart, and when it was pushed. In JSON, which is YAML,
/// and which `helm` reads as such.
pub fn index<'a>(charts: impl Iterator<Item = (&'a Chart, String)>, generated: String) -> Value {
    let mut entries: Map<String, Value> = Map::new();
    for (chart, created) in charts {
        let mut entry = chart.metadata.clone();
        let digest = chart.archive.0.trim_start_matches("sha256:");
        entry.insert("created".into(), created.into());
        entry.insert("digest".into(), digest.into());
        // From the address of the index.
        entry.insert("urls".into(), json!([chart.file_name()]));
        if let Some(of) = entries
            .entry(&chart.name)
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            of.push(entry.into());
        }
    }
    json!({ "apiVersion": "v1", "entries": entries, "generated": generated })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(config: &str, layer: &str) -> Vec<u8> {
        json!({
            "schemaVersion": 2,
            "config": { "mediaType": config, "digest": "sha256:c", "size": 10 },
            "layers": [
                { "mediaType": layer, "digest": "sha256:a", "size": 20 },
                { "mediaType": PROVENANCE, "digest": "sha256:p", "size": 30 },
            ],
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn a_chart_is_told_from_an_image() {
        assert!(in_manifest(b"{}").is_none());
        let image = "application/vnd.oci.image.config.v1+json";
        assert!(in_manifest(&manifest(image, ARCHIVE)).is_none());
        assert!(in_manifest(&manifest(CONFIG, "text/plain")).is_none());
        let found = || in_manifest(&manifest(CONFIG, ARCHIVE)).unwrap();
        assert_eq!(found().config, "sha256:c");
        let read = |config: &str| chart(found(), config.as_bytes());
        let app = read(r#"{"name":"app","version":"1.0.0+b1","appVersion":"2","dependencies":[{"name":"db"}]}"#).unwrap();
        assert_eq!(app.file_name(), "app-1.0.0+b1.tgz");
        assert_eq!(app.provenance.as_deref(), Some("sha256:p"));
        for wrong in [
            r#"{"name":"../app","version":"1.0.0"}"#,
            r#"{"name":"app"}"#,
            r#"{"name":"app","version":"a b"}"#,
            "[]",
        ] {
            assert!(read(wrong).is_none(), "{wrong}");
        }

        let old = read(r#"{"name":"app","version":"0.9.0"}"#).unwrap();
        let index = index(
            [(&app, "now".to_owned()), (&old, "then".to_owned())].into_iter(),
            "now".into(),
        );
        let of = &index["entries"]["app"];
        assert_eq!(of.as_array().unwrap().len(), 2);
        assert_eq!(of[0]["urls"], json!(["app-1.0.0+b1.tgz"]));
        assert_eq!(
            (&of[0]["digest"], &of[0]["appVersion"]),
            (&json!("a"), &json!("2"))
        );
        assert_eq!(of[0]["dependencies"][0]["name"], "db");
        assert_eq!(of[1]["created"], "then");
    }
}
