//! A Maven repository, laid out as Maven reads and writes one:
//! `GROUP/PATH/ARTIFACT/VERSION/ARTIFACT-VERSION[-CLASSIFIER].EXT`, beside it the
//! checksums of each file (`.sha1`, `.md5`, `.sha256`, `.sha512`), and the
//! `maven-metadata.xml` of each artifact (and of each snapshot version).
//!
//! `mvn deploy` puts the files, their checksums and the metadata; `mvn` resolves the
//! dependencies of a project from them. A file of a release is never replaced (the same
//! bytes again are taken, as a deploy retried); a checksum must be the one of its file;
//! the metadata, which every deploy rewrites, is replaced.

use serde::{Deserialize, Serialize};
use sha2::Digest;

/// The largest file taken: 512 MiB.
pub const MAX_FILE: u64 = 512 * 1024 * 1024;

/// The checksums Maven writes beside a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Algorithm {
    pub const ALL: [Algorithm; 4] = [
        Algorithm::Md5,
        Algorithm::Sha1,
        Algorithm::Sha256,
        Algorithm::Sha512,
    ];

    pub fn extension(self) -> &'static str {
        match self {
            Algorithm::Md5 => "md5",
            Algorithm::Sha1 => "sha1",
            Algorithm::Sha256 => "sha256",
            Algorithm::Sha512 => "sha512",
        }
    }

    /// The checksum of `bytes`, in hexadecimal.
    pub fn of(self, bytes: &[u8]) -> String {
        let digest: Vec<u8> = match self {
            Algorithm::Md5 => md5::Md5::digest(bytes).to_vec(),
            Algorithm::Sha1 => sha1::Sha1::digest(bytes).to_vec(),
            Algorithm::Sha256 => sha2::Sha256::digest(bytes).to_vec(),
            Algorithm::Sha512 => sha2::Sha512::digest(bytes).to_vec(),
        };
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// What a path of the repository is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A file of an artifact: its group (`org.example`), artifact and version.
    File {
        group: String,
        artifact: String,
        version: String,
    },
    /// A `maven-metadata.xml`: replaced at every deploy.
    Metadata,
    /// The checksum of another path.
    Checksum { of: String, algorithm: Algorithm },
}

fn valid_segment(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 200
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+'))
}

/// A version is a snapshot: its files are timestamped, and they may be deployed again.
pub fn snapshot(version: &str) -> bool {
    version.ends_with("-SNAPSHOT")
}

/// What `path` (under the repository) is, or why it is not taken.
pub fn kind(path: &str) -> Result<Kind, String> {
    let segments: Vec<&str> = path.split('/').collect();
    if path.is_empty() || path.len() > 1024 || !segments.iter().all(|s| valid_segment(s)) {
        return Err(format!(
            "`{path}` is not a path of a Maven repository: GROUP/…/ARTIFACT/VERSION/FILE"
        ));
    }
    let file = segments[segments.len() - 1];
    for algorithm in Algorithm::ALL {
        if let Some(of) = path.strip_suffix(&format!(".{}", algorithm.extension())) {
            // The checksum of a file that is taken.
            kind(of)?;
            return Ok(Kind::Checksum {
                of: of.to_owned(),
                algorithm,
            });
        }
    }
    if file == "maven-metadata.xml" {
        // GROUP/ARTIFACT/maven-metadata.xml, or GROUP/ARTIFACT/VERSION/… of a snapshot
        // (or GROUP/maven-metadata.xml, of the plugins of a group).
        return Ok(Kind::Metadata);
    }
    if segments.len() < 4 {
        return Err(format!(
            "`{path}` is not a file of an artifact: GROUP/…/ARTIFACT/VERSION/FILE"
        ));
    }
    let version = segments[segments.len() - 2];
    let artifact = segments[segments.len() - 3];
    let group = segments[..segments.len() - 3].join(".");
    // ARTIFACT-VERSION[-CLASSIFIER].EXT; a snapshot's VERSION may be timestamped.
    let stem = if snapshot(version) {
        format!("{artifact}-{}", version.trim_end_matches("-SNAPSHOT"))
    } else {
        format!("{artifact}-{version}")
    };
    let rest = file.strip_prefix(&stem).unwrap_or("");
    if !(rest.starts_with('.') || rest.starts_with('-')) {
        return Err(format!(
            "`{file}` is not a file of {artifact} {version}: its name starts with {stem}"
        ));
    }
    Ok(Kind::File {
        group,
        artifact: artifact.to_owned(),
        version: version.to_owned(),
    })
}

/// A checksum file, as Maven writes it: the checksum, maybe followed by the name of the
/// file.
pub fn checksum_in(text: &str) -> String {
    text.split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// The four checksums of a file, in hexadecimal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checksums {
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
    pub sha512: String,
}

impl Checksums {
    pub fn get(&self, algorithm: Algorithm) -> &str {
        match algorithm {
            Algorithm::Md5 => &self.md5,
            Algorithm::Sha1 => &self.sha1,
            Algorithm::Sha256 => &self.sha256,
            Algorithm::Sha512 => &self.sha512,
        }
    }
}

/// The four checksums of a file, as it arrives.
#[derive(Default)]
pub struct Hasher {
    md5: md5::Md5,
    sha1: sha1::Sha1,
    sha256: sha2::Sha256,
    sha512: sha2::Sha512,
}

impl Hasher {
    pub fn update(&mut self, bytes: &[u8]) {
        self.md5.update(bytes);
        self.sha1.update(bytes);
        self.sha256.update(bytes);
        self.sha512.update(bytes);
    }

    pub fn finish(self) -> Checksums {
        let hex = |d: &[u8]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        Checksums {
            md5: hex(&self.md5.finalize()),
            sha1: hex(&self.sha1.finalize()),
            sha256: hex(&self.sha256.finalize()),
            sha512: hex(&self.sha512.finalize()),
        }
    }
}

/// A file of the repository, as a server keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub path: String,
    pub size: u64,
    pub checksums: Checksums,
    /// The token that put it last.
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_of_a_repository() {
        assert_eq!(
            kind("org/example/hello/1.0.0/hello-1.0.0.jar"),
            Ok(Kind::File {
                group: "org.example".into(),
                artifact: "hello".into(),
                version: "1.0.0".into()
            })
        );
        assert!(kind("org/example/hello/1.0.0/hello-1.0.0-sources.jar").is_ok());
        assert!(kind("org/example/hello/1.0.0/hello-1.0.0.pom.asc").is_ok());
        assert!(kind("org/example/hello/1.1-SNAPSHOT/hello-1.1-20261203.063000-1.jar").is_ok());
        assert_eq!(
            kind("org/example/hello/maven-metadata.xml"),
            Ok(Kind::Metadata)
        );
        assert_eq!(
            kind("org/example/hello/1.0.0/hello-1.0.0.jar.sha1"),
            Ok(Kind::Checksum {
                of: "org/example/hello/1.0.0/hello-1.0.0.jar".into(),
                algorithm: Algorithm::Sha1
            })
        );
        assert!(matches!(
            kind("org/example/hello/maven-metadata.xml.sha512"),
            Ok(Kind::Checksum {
                algorithm: Algorithm::Sha512,
                ..
            })
        ));
        for bad in [
            "",
            "org/example/hello/1.0.0/other-1.0.0.jar",
            "org/example/hello/1.0.0/hello-1.0.0x.jar",
            "hello/1.0.0/hello-1.0.0.jar",
            "org/../hello/1.0.0/hello-1.0.0.jar",
            "org/example/hello/1.0.0/.hidden",
            "org//hello/1.0.0/hello-1.0.0.jar",
            "org/example/hello/1.0.0/other.jar.sha1",
        ] {
            assert!(kind(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn checksums_as_maven_writes_them() {
        assert_eq!(
            Algorithm::Sha1.of(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            Algorithm::Md5.of(b"abc"),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(Algorithm::Sha256.of(b"abc").len(), 64);
        assert_eq!(Algorithm::Sha512.of(b"abc").len(), 128);
        let mut h = Hasher::default();
        h.update(b"a");
        h.update(b"bc");
        let c = h.finish();
        for a in Algorithm::ALL {
            assert_eq!(c.get(a), Algorithm::of(a, b"abc"));
        }
        assert_eq!(checksum_in("A9993E36  hello.jar\n"), "a9993e36");
        assert!(snapshot("1.1-SNAPSHOT") && !snapshot("1.1"));
    }
}
