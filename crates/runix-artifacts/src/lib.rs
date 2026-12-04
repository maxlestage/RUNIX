//! The artifact store of RUNIX. A file is kept once, under its SHA-256 (two identical
//! files of two jobs take the room of one), written whole before it appears, and
//! checked twice: when it arrives (its content must have the SHA-256 announced) and
//! every time it is read (a file damaged on disk is refused, never served).
//!
//! An artifact is a name and a list of files, each with its path inside the artifact,
//! its SHA-256 and its size; the bytes are in the store.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A file of an artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFile {
    /// Its path inside the artifact, with `/`.
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

/// An artifact kept by the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredArtifact {
    pub name: String,
    pub files: Vec<StoredFile>,
    /// When the server received it (seconds since 1970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_at: Option<u64>,
    /// When it expires (seconds since 1970): its files are then deleted, unless a
    /// release holds them. Never, when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Credentials of known services found in its files when it was received:
    /// `PATH:LINE RULE EXCERPT`, never the credential itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leaks: Vec<String>,
    /// The signature of the server (Ed25519, in hexadecimal) over its
    /// [`statement`](StoredArtifact::statement), made when it received it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl StoredArtifact {
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// What the server signs of an artifact: where it comes from (repository, commit,
    /// pipeline, job), its name, when it was received, and each of its files with its
    /// SHA-256 and size.
    pub fn statement(&self, repository: &str, commit: &str, pipeline: u64, job: &str) -> String {
        let mut text = format!(
            "runix artifact\nrepository {repository}\ncommit {commit}\npipeline {pipeline}\njob {job}\nartifact {}\nkept {}\n\n",
            self.name,
            self.kept_at.unwrap_or(0)
        );
        for f in &self.files {
            text.push_str(&format!("{}  {} {}\n", f.sha256, f.size, f.path));
        }
        text
    }
}

/// A SHA-256 written as RUNIX writes it: 64 lowercase hexadecimal digits.
pub fn valid(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of bytes.
pub fn sha256_of_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The SHA-256 of a file.
pub fn sha256_of(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Why a file was not taken.
#[derive(Debug)]
pub enum PutError {
    /// The content does not have the SHA-256 announced.
    Mismatch {
        announced: String,
        actual: String,
    },
    /// Larger than the store accepts.
    TooLarge(u64),
    Io(io::Error),
}

impl std::fmt::Display for PutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PutError::Mismatch { announced, actual } => {
                write!(f, "announced SHA-256 {announced}, received {actual}")
            }
            PutError::TooLarge(limit) => write!(f, "larger than {limit} bytes"),
            PutError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for PutError {
    fn from(e: io::Error) -> PutError {
        PutError::Io(e)
    }
}

/// Files kept by their SHA-256, in a folder.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    /// The largest file accepted.
    pub max_size: u64,
}

/// A file being received: hashed as it is written, kept only if its SHA-256 is right.
pub struct Incoming {
    store: Store,
    announced: String,
    partial: PathBuf,
    file: File,
    hasher: Sha256,
    size: u64,
}

impl Incoming {
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), PutError> {
        self.size += bytes.len() as u64;
        if self.size > self.store.max_size {
            let _ = fs::remove_file(&self.partial);
            return Err(PutError::TooLarge(self.store.max_size));
        }
        self.hasher.update(bytes);
        self.file.write_all(bytes)?;
        Ok(())
    }

    /// Checks the SHA-256 and puts the file in place; its size.
    pub fn finish(self) -> Result<u64, PutError> {
        let Incoming {
            store,
            announced,
            partial,
            mut file,
            hasher,
            size,
        } = self;
        let actual = hex(&hasher.finalize());
        if actual != announced {
            let _ = fs::remove_file(&partial);
            return Err(PutError::Mismatch { announced, actual });
        }
        file.flush()?;
        file.sync_all()?;
        drop(file);
        let target = store.path(&announced);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&partial, &target)?;
        Ok(size)
    }
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store {
            root: root.into(),
            max_size: 4 << 30,
        }
    }

    /// Where a file of that SHA-256 is kept: `blobs/ab/abcdef…`.
    fn path(&self, sha256: &str) -> PathBuf {
        self.root.join("blobs").join(&sha256[..2]).join(sha256)
    }

    /// The store has a file of that SHA-256.
    pub fn has(&self, sha256: &str) -> bool {
        valid(sha256) && self.path(sha256).is_file()
    }

    /// Of these SHA-256, the ones the store does not have. The ones it has are marked
    /// as just used: about to be referenced again, they are not collected.
    pub fn missing<'a>(&self, wanted: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for sha in wanted {
            if self.has(sha) {
                let _ = File::options()
                    .append(true)
                    .open(self.path(sha))
                    .and_then(|f| f.set_modified(std::time::SystemTime::now()));
            } else if !out.contains(sha) {
                out.push(sha.clone());
            }
        }
        out
    }

    /// Every kept file: its SHA-256, its size, and when it was last received or used.
    pub fn blobs(&self) -> io::Result<Vec<(String, u64, std::time::SystemTime)>> {
        let mut out = Vec::new();
        let root = self.root.join("blobs");
        let Ok(prefixes) = fs::read_dir(&root) else {
            return Ok(out);
        };
        for prefix in prefixes.flatten() {
            for entry in fs::read_dir(prefix.path())?.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if valid(&name) {
                    let meta = entry.metadata()?;
                    out.push((name, meta.len(), meta.modified()?));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Deletes a kept file.
    pub fn remove(&self, sha256: &str) -> io::Result<()> {
        if !valid(sha256) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a SHA-256"));
        }
        fs::remove_file(self.path(sha256))
    }

    /// The size of a kept file.
    pub fn size(&self, sha256: &str) -> Option<u64> {
        valid(sha256)
            .then(|| fs::metadata(self.path(sha256)).ok().map(|m| m.len()))
            .flatten()
    }

    /// Starts receiving a file announced with this SHA-256.
    pub fn receive(&self, sha256: &str) -> Result<Incoming, PutError> {
        if !valid(sha256) {
            return Err(PutError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a SHA-256",
            )));
        }
        let tmp = self.root.join("incoming");
        fs::create_dir_all(&tmp)?;
        let mut nonce = [0u8; 8];
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        nonce.copy_from_slice(&Sha256::digest(format!("{seed}{sha256}{:p}", &tmp))[..8]);
        let partial = tmp.join(format!("{sha256}.{}", hex(&nonce)));
        Ok(Incoming {
            store: self.clone(),
            announced: sha256.to_owned(),
            file: File::create(&partial)?,
            partial,
            hasher: Sha256::new(),
            size: 0,
        })
    }

    /// Keeps bytes already in memory.
    pub fn put(&self, sha256: &str, bytes: &[u8]) -> Result<u64, PutError> {
        let mut incoming = self.receive(sha256)?;
        incoming.write(bytes)?;
        incoming.finish()
    }

    /// Keeps a file already written elsewhere (on the same disk), whatever its
    /// SHA-256: it is moved into the store, or removed if the store already has it. Its
    /// SHA-256 and its size.
    pub fn adopt(&self, file: &Path) -> Result<(String, u64), PutError> {
        let size = fs::metadata(file)?.len();
        if size > self.max_size {
            let _ = fs::remove_file(file);
            return Err(PutError::TooLarge(self.max_size));
        }
        let sha256 = sha256_of(file)?;
        if self.has(&sha256) {
            fs::remove_file(file)?;
        } else {
            let target = self.path(&sha256);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(file, &target)?;
        }
        Ok((sha256, size))
    }

    /// The path of a kept file, once its content is checked again: a file damaged on
    /// disk is an error, never served.
    pub fn checked(&self, sha256: &str) -> io::Result<PathBuf> {
        if !self.has(sha256) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        }
        let path = self.path(sha256);
        let actual = sha256_of(&path)?;
        if actual != sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("damaged: its content now has the SHA-256 {actual}"),
            ));
        }
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> Store {
        let dir =
            std::env::temp_dir().join(format!("runix-artifacts-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::new(dir)
    }

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    #[test]
    fn files_are_kept_once_and_checked() {
        let store = store("keep");
        let body = b"release build\n";
        let id = sha(body);
        assert_eq!(store.missing([&id]), vec![id.clone()]);
        assert_eq!(store.put(&id, body).unwrap(), body.len() as u64);
        // The same content again: still one file.
        assert_eq!(store.put(&id, body).unwrap(), body.len() as u64);
        assert!(store.missing([&id]).is_empty());
        assert_eq!(store.size(&id), Some(body.len() as u64));
        assert_eq!(fs::read(store.checked(&id).unwrap()).unwrap(), body);
        let _ = fs::remove_dir_all(&store.root);
    }

    #[test]
    fn a_wrong_hash_a_damaged_file_and_a_file_too_large_are_refused() {
        let mut store = store("refuse");
        let announced = sha(b"what was announced");
        assert!(matches!(
            store.put(&announced, b"something else"),
            Err(PutError::Mismatch { .. })
        ));
        assert!(!store.has(&announced));
        // Nothing half-written is left behind.
        assert_eq!(
            fs::read_dir(store.root.join("incoming")).unwrap().count(),
            0
        );

        let id = sha(b"good");
        store.put(&id, b"good").unwrap();
        fs::write(store.path(&id), b"bad!").unwrap();
        let e = store.checked(&id).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);

        store.max_size = 3;
        assert!(matches!(
            store.put(&sha(b"four"), b"four"),
            Err(PutError::TooLarge(3))
        ));
        assert!(store.receive("../../etc/passwd").is_err());
        assert!(!store.has("ZZ"));
        let _ = fs::remove_dir_all(&store.root);
    }
}
