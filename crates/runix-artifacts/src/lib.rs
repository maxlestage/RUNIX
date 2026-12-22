//! The artifact store of RUNIX. A file is kept once, under its SHA-256 (two identical
//! files of two jobs take the room of one), written whole before it appears, and
//! checked twice: when it arrives (its content must have the SHA-256 announced) and
//! every time it is read (a file damaged on disk is refused, never served).
//!
//! With a [`Bucket`] (S3-compatible object storage), every file is also kept there:
//! the local folder is then a cache, refilled from the bucket (and checked) when a file
//! is missing or damaged, so the nodes of a cluster need not share it.
//!
//! An artifact is a name and a list of files, each with its path inside the artifact,
//! its SHA-256 and its size; the bytes are in the store.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod bucket;
pub mod bundle;
pub mod diff;
mod hashes;
mod mirror;
pub mod transfer;
pub use bucket::{Bucket, Usage};
pub use hashes::{Hash, digests};
pub use mirror::Mirror;

/// A file of an artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFile {
    /// Its path inside the artifact, with `/`.
    pub path: String,
    pub sha256: String,
    pub size: u64,
    /// Its other hashes, by their name (`sha512`, `sha3-256`, `blake3`), those the
    /// policy of the server asks for: computed by the server from the bytes it holds.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub hashes: std::collections::BTreeMap<String, String>,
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

/// Files kept by their SHA-256, in a folder, and in a bucket when there is one.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    /// The largest file accepted.
    pub max_size: u64,
    bucket: Option<Bucket>,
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

    /// Checks the SHA-256 and puts the file in place (and in the bucket); its size.
    pub fn finish(self) -> Result<u64, PutError> {
        let store = self.store.clone();
        let sha256 = self.announced.clone();
        let size = self.settle()?;
        store.mirror(&sha256, &store.path(&sha256))?;
        Ok(size)
    }

    /// Checks the SHA-256 and puts the file in the folder; its size.
    fn settle(self) -> Result<u64, PutError> {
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
            bucket: None,
        }
    }

    /// The same store, with a copy of every file in a bucket.
    pub fn with_bucket(mut self, bucket: Bucket) -> Store {
        self.bucket = Some(bucket);
        self
    }

    /// The bucket where the files are also kept, if any.
    pub fn bucket(&self) -> Option<&Bucket> {
        self.bucket.as_ref()
    }

    /// The bucket has a copy of a file just kept in the folder (it is sent, unless the
    /// bucket already has it). When it cannot be sent, the file is removed from the
    /// folder too: it is then missing, and sent again.
    fn mirror(&self, sha256: &str, path: &Path) -> io::Result<()> {
        let Some(bucket) = &self.bucket else {
            return Ok(());
        };
        let size = fs::metadata(path)?.len();
        let sent = match bucket.size(sha256) {
            Ok(Some(s)) if s == size => Ok(()),
            Ok(_) => bucket.put(sha256, path),
            Err(e) => Err(e),
        };
        if let Err(e) = sent {
            let _ = fs::remove_file(path);
            return Err(io::Error::other(format!("bucket {}: {e}", bucket.url())));
        }
        Ok(())
    }

    /// The folder has a file of that SHA-256.
    fn cached(&self, sha256: &str) -> bool {
        valid(sha256) && self.path(sha256).is_file()
    }

    /// Fetches a file from the bucket into the folder, checked on the way.
    fn fetch(&self, sha256: &str) -> io::Result<()> {
        let Some(bucket) = &self.bucket else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        };
        let Some(mut content) = bucket.get(sha256)? else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        };
        let mut incoming = self.receive(sha256).map_err(|e| match e {
            PutError::Io(e) => e,
            e => io::Error::other(e.to_string()),
        })?;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let n = content.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            incoming
                .write(&buffer[..n])
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        incoming.settle().map_err(|e| match e {
            PutError::Mismatch { actual, .. } => io::Error::new(
                io::ErrorKind::InvalidData,
                format!("damaged in the bucket: its content has the SHA-256 {actual}"),
            ),
            PutError::Io(e) => e,
            e => io::Error::other(e.to_string()),
        })?;
        Ok(())
    }

    /// Where a file of that SHA-256 is kept: `blobs/ab/abcdef…`.
    fn path(&self, sha256: &str) -> PathBuf {
        self.root.join("blobs").join(&sha256[..2]).join(sha256)
    }

    /// The store has a file of that SHA-256.
    pub fn has(&self, sha256: &str) -> bool {
        self.cached(sha256)
            || (valid(sha256)
                && self
                    .bucket
                    .as_ref()
                    .is_some_and(|b| matches!(b.size(sha256), Ok(Some(_)))))
    }

    /// Of these SHA-256, the ones the store does not have. The ones it has are marked
    /// as just used: about to be referenced again, they are not collected.
    pub fn missing<'a>(&self, wanted: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut away: Vec<&String> = Vec::new();
        for sha in wanted {
            if self.cached(sha) {
                let _ = File::options()
                    .append(true)
                    .open(self.path(sha))
                    .and_then(|f| f.set_modified(std::time::SystemTime::now()));
            } else if seen.insert(sha) {
                away.push(sha);
            }
        }
        if self.bucket.is_none() || away.is_empty() {
            return away.into_iter().cloned().collect();
        }
        // The bucket is asked of each, several at once: the pieces of a cache are many.
        let each = away.len().div_ceil(16);
        std::thread::scope(|scope| {
            let asked: Vec<_> = away
                .chunks(each)
                .map(|some| {
                    scope.spawn(move || {
                        let missing = some.iter().filter(|sha| !self.has(sha));
                        missing.map(|sha| (*sha).clone()).collect::<Vec<_>>()
                    })
                })
                .collect();
            asked
                .into_iter()
                .zip(away.chunks(each))
                // Not known: sent again.
                .flat_map(|(asked, some)| {
                    asked
                        .join()
                        .unwrap_or_else(|_| some.iter().map(|sha| (*sha).clone()).collect())
                })
                .collect()
        })
    }

    /// Every kept file, in the folder or in the bucket: its SHA-256, its size, and when
    /// it was last received or used.
    pub fn blobs(&self) -> io::Result<Vec<(String, u64, std::time::SystemTime)>> {
        let mut out = self.cached_blobs()?;
        if let Some(bucket) = &self.bucket {
            // Sorted by their SHA-256, as `cached_blobs` gives them.
            let cached = out.len();
            for (sha, size, written) in bucket.list()? {
                match out[..cached].binary_search_by(|(s, _, _)| s.cmp(&sha)) {
                    Ok(known) => out[known].2 = out[known].2.max(written),
                    Err(_) => out.push((sha, size, written)),
                }
            }
            out.sort();
        }
        Ok(out)
    }

    fn cached_blobs(&self) -> io::Result<Vec<(String, u64, std::time::SystemTime)>> {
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

    /// Deletes the files half received that nothing was written to for `grace` (the server
    /// was killed as they came: their agent sent them again); how many, and their bytes.
    pub fn abandoned(&self, grace: std::time::Duration) -> (usize, u64) {
        let (mut files, mut bytes) = (0, 0);
        let Ok(entries) = fs::read_dir(self.root.join("incoming")) else {
            return (0, 0);
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let old = meta
                .modified()
                .is_ok_and(|at| at.elapsed().is_ok_and(|since| since > grace));
            if meta.is_file() && old && fs::remove_file(entry.path()).is_ok() {
                files += 1;
                bytes += meta.len();
            }
        }
        (files, bytes)
    }

    /// Deletes a kept file.
    pub fn remove(&self, sha256: &str) -> io::Result<()> {
        if !valid(sha256) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a SHA-256"));
        }
        let local = fs::remove_file(self.path(sha256));
        match &self.bucket {
            Some(bucket) => {
                bucket.delete(sha256)?;
                match local {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                }
            }
            None => local,
        }
    }

    /// The size of a kept file.
    pub fn size(&self, sha256: &str) -> Option<u64> {
        if !valid(sha256) {
            return None;
        }
        match fs::metadata(self.path(sha256)) {
            Ok(m) => Some(m.len()),
            Err(_) => self.bucket.as_ref()?.size(sha256).ok().flatten(),
        }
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
        let target = self.path(&sha256);
        if self.cached(&sha256) {
            fs::remove_file(file)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(file, &target)?;
        }
        self.mirror(&sha256, &target)?;
        Ok((sha256, size))
    }

    /// The path of a kept file, once its content is checked again: a file damaged on
    /// disk is an error, never served.
    ///
    /// With a bucket, a file missing from the folder, or damaged there, is fetched again
    /// from the bucket (and checked).
    pub fn checked(&self, sha256: &str) -> io::Result<PathBuf> {
        if !valid(sha256) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        }
        if !self.cached(sha256) {
            self.fetch(sha256)?;
        }
        let path = self.path(sha256);
        let mut actual = sha256_of(&path)?;
        if actual != sha256 && self.bucket.is_some() {
            fs::remove_file(&path)?;
            self.fetch(sha256)?;
            actual = sha256_of(&path)?;
        }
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

        // A server killed as a file came: what it received goes once it is old enough.
        let partial = store.root.join("incoming/half");
        fs::write(&partial, b"half").unwrap();
        assert_eq!(store.abandoned(std::time::Duration::from_secs(60)), (0, 0));
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(store.abandoned(std::time::Duration::ZERO), (1, 4));
        assert!(!partial.exists() && store.has(&id));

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
