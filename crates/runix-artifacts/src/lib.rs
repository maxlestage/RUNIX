//! The artifact store of RUNIX. A file is kept once, under its SHA-256 (two identical
//! files of two jobs take the room of one), written whole before it appears, and
//! checked twice: when it arrives (its content must have the SHA-256 announced) and
//! every time it is read (a file damaged on disk is refused, never served).
//!
//! With a [`Bucket`] (S3-compatible object storage), every file is also kept there, and
//! in its replicas when it has some ([`Copies`]): the local folder is then a cache,
//! refilled from one of them (and checked) when a file is missing or damaged, so the
//! nodes of a cluster need not share it.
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
mod copies;
pub mod diff;
mod files;
mod hashes;
mod mirror;
pub mod transfer;
pub use bucket::{Bucket, Usage};
pub use copies::{Copies, Examined, FOLDER, Lost, Object, Pace, PlaceView, Recorded, Verdict};
pub use files::Files;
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
    /// Whether it is a program that runs (its `x` mode), as its agent says; not known on
    /// Windows, nor for a file kept by an earlier version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<bool>,
}

/// An artifact kept by the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredArtifact {
    pub name: String,
    pub files: Files,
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

    /// The same, without its files: there may be tens of thousands.
    pub fn brief(&self) -> StoredArtifact {
        StoredArtifact {
            name: self.name.clone(),
            files: Files::default(),
            kept_at: self.kept_at,
            expires_at: self.expires_at,
            leaks: self.leaks.clone(),
            signature: self.signature.clone(),
        }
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

/// Bytes in hexadecimal, as a SHA-256 is written.
pub fn hex(bytes: &[u8]) -> String {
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

/// Files kept by their SHA-256, in a folder, and in a bucket and its replicas when there
/// are some.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    /// The largest file accepted.
    pub max_size: u64,
    copies: Copies,
}

/// A file being received: hashed as it is written, kept only if its SHA-256 is right.
pub struct Incoming {
    store: Store,
    announced: String,
    /// Closed before its name goes: Windows removes no open file.
    file: File,
    partial: Partial,
    hasher: Sha256,
    size: u64,
}

/// A file half received, removed when it is dropped: its sender went away, or the disk is
/// full, and it would keep it so. Nothing is left to remove once it has its final name.
struct Partial {
    path: PathBuf,
    /// Where what came waits for the rest, when its sender may go on from there and was
    /// only cut ([`Store::go_on`]).
    waits: Option<PathBuf>,
}

impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(waits) = &self.waits
            && fs::metadata(&self.path).is_ok_and(|m| m.len() >= WORTH)
            && fs::rename(&self.path, waits).is_ok()
        {
            return;
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// What came of a file cut on its way is kept from this size: below, it is sent whole again.
const WORTH: u64 = 256 << 10;

impl Incoming {
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), PutError> {
        self.size += bytes.len() as u64;
        if self.size > self.store.max_size {
            self.spoiled();
            return Err(PutError::TooLarge(self.store.max_size));
        }
        self.hasher.update(bytes);
        if let Err(e) = self.file.write_all(bytes) {
            self.spoiled();
            return Err(e.into());
        }
        Ok(())
    }

    /// Nothing of it is to be gone on from.
    pub(crate) fn spoiled(&mut self) {
        self.partial.waits = None;
    }

    /// Checks the SHA-256 and puts the file in place (and in the bucket); its size.
    pub fn finish(self) -> Result<u64, PutError> {
        let store = self.store.clone();
        let sha256 = self.announced.clone();
        let _turn = store.copies.turn(&Bucket::key(&sha256));
        let size = self.settle()?;
        store.mirror(&sha256)?;
        Ok(size)
    }

    /// Checks the SHA-256 and puts the file in the folder; its size.
    fn settle(self) -> Result<u64, PutError> {
        let Incoming {
            store,
            announced,
            mut partial,
            mut file,
            hasher,
            size,
        } = self;
        // Whole, it is right or it is not.
        partial.waits = None;
        let actual = hex(&hasher.finalize());
        if actual != announced {
            return Err(PutError::Mismatch { announced, actual });
        }
        file.flush()?;
        file.sync_all()?;
        drop(file);
        let target = store.path(&announced);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&partial.path, &target)?;
        Ok(size)
    }
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store {
            root: root.into(),
            max_size: 4 << 30,
            copies: Copies::default(),
        }
    }

    /// The same store, with a copy of every file in a bucket, and in its replicas.
    pub fn with_bucket(mut self, bucket: impl Into<Copies>) -> Store {
        self.copies = bucket.into();
        self
    }

    /// The places where the files are also kept, if any.
    pub fn copies(&self) -> &Copies {
        &self.copies
    }

    /// The file of that SHA-256 (a valid one), wherever its copies are.
    pub fn object(&self, sha256: &str, size: Option<u64>) -> Object {
        Object {
            key: Bucket::key(sha256),
            path: self.path(sha256),
            incoming: self.root.join("incoming"),
            digest: Recorded::Sha256(sha256.to_owned()),
            size,
        }
    }

    /// The bucket (or a replica, while it does not answer) has a copy of a file just kept
    /// in the folder: it is sent, unless the bucket already has it. When it cannot be
    /// sent, the file is removed from the folder too: it is then missing, and sent again.
    fn mirror(&self, sha256: &str) -> io::Result<()> {
        let object = self.object(sha256, None);
        // No copy was sound: none of those the places say they have is trusted.
        let anew = self.copies.is_lost(&object.key);
        self.copies.send(&object, anew).inspect_err(|_| {
            let _ = fs::remove_file(&object.path);
        })
    }

    /// The folder has a file of that SHA-256.
    fn cached(&self, sha256: &str) -> bool {
        valid(sha256) && self.path(sha256).is_file()
    }

    /// Where a file of that SHA-256 is kept: `blobs/ab/abcdef…`.
    fn path(&self, sha256: &str) -> PathBuf {
        self.root.join("blobs").join(&sha256[..2]).join(sha256)
    }

    /// The store has a file of that SHA-256, sound or not.
    pub fn has(&self, sha256: &str) -> bool {
        valid(sha256) && (self.cached(sha256) || self.copies.has(&Bucket::key(sha256)))
    }

    /// No copy of that file was sound the last time it was read.
    fn is_lost(&self, sha256: &str) -> bool {
        self.copies.is_lost(&Bucket::key(sha256))
    }

    /// Of these SHA-256, the ones the store does not have, or has no sound copy of. The ones it has are marked
    /// as just used: about to be referenced again, they are not collected.
    pub fn missing<'a>(&self, wanted: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut away: Vec<&String> = Vec::new();
        for sha in wanted {
            // In this order: one that is removed for being lost is not cached any more by
            // the time it is lost no more.
            if !self.is_lost(sha) && self.cached(sha) {
                let _ = File::options()
                    .append(true)
                    .open(self.path(sha))
                    .and_then(|f| f.set_modified(std::time::SystemTime::now()));
            } else if seen.insert(sha) {
                away.push(sha);
            }
        }
        if self.copies.is_empty() || away.is_empty() {
            return away.into_iter().cloned().collect();
        }
        // The bucket is asked of each, several at once: the pieces of a cache are many.
        let each = away.len().div_ceil(16);
        std::thread::scope(|scope| {
            let asked: Vec<_> = away
                .chunks(each)
                .map(|some| {
                    scope.spawn(move || {
                        let missing = some
                            .iter()
                            .filter(|sha| self.is_lost(sha) || !self.has(sha));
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

    /// Every kept file, in the folder, in the bucket or in a replica of it that answers:
    /// its SHA-256, its size, and when it was last received or used.
    pub fn blobs(&self) -> io::Result<Vec<(String, u64, std::time::SystemTime)>> {
        let mut out = self.cached_blobs()?;
        let mut away = self.copies.blobs()?;
        for (sha256, _, used) in &mut out {
            if let Some((_, written)) = away.remove(sha256) {
                *used = (*used).max(written);
            }
        }
        out.extend(
            away.into_iter()
                .map(|(sha, (size, written))| (sha, size, written)),
        );
        out.sort();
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
        let _turn = self.copies.turn(&Bucket::key(sha256));
        self.delete(sha256)
    }

    /// Deletes a file if it is still lost: not one that was sent again since. Whether it
    /// did; it is then lost no more.
    pub fn remove_lost(&self, sha256: &str) -> bool {
        let key = Bucket::key(sha256);
        let _turn = self.copies.turn(&key);
        let removed = self.is_lost(sha256) && self.delete(sha256).is_ok();
        if removed {
            self.copies.forget(&key);
        }
        removed
    }

    /// Deletes a file if it is still as old as `before`: not one that was sent again, or
    /// said to be needed ([`Store::missing`]), since it was listed. Whether it did.
    pub fn remove_unused(&self, sha256: &str, before: std::time::SystemTime) -> bool {
        if !valid(sha256) {
            return false;
        }
        let _turn = self.copies.turn(&Bucket::key(sha256));
        let since = fs::metadata(self.path(sha256)).and_then(|m| m.modified());
        since.map_or(true, |used| used <= before) && self.delete(sha256).is_ok()
    }

    fn delete(&self, sha256: &str) -> io::Result<()> {
        let local = fs::remove_file(self.path(sha256));
        self.copies.remove(&Bucket::key(sha256))?;
        match local {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !self.copies.is_empty() => Ok(()),
            local => local,
        }
    }

    /// The size of a kept file; none when no copy of it is sound.
    pub fn size(&self, sha256: &str) -> Option<u64> {
        if !valid(sha256) || self.is_lost(sha256) {
            return None;
        }
        match fs::metadata(self.path(sha256)) {
            Ok(m) => Some(m.len()),
            Err(_) => self.copies.size(&Bucket::key(sha256)),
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
        let partial = Partial {
            path: tmp.join(format!("{sha256}.{}", hex(&nonce))),
            waits: None,
        };
        Ok(Incoming {
            store: self.clone(),
            announced: sha256.to_owned(),
            file: File::create(&partial.path)?,
            partial,
            hasher: Sha256::new(),
            size: 0,
        })
    }

    /// Where what `sender` sent of a file waits for the rest.
    fn waiting(&self, sha256: &str, sender: &str) -> PathBuf {
        let sender = &hex(&Sha256::digest(sender))[..16];
        self.root
            .join("incoming")
            .join(format!("{sha256}.cut-{sender}"))
    }

    /// How many bytes of a file `sender` was cut in the middle of are kept: where it may go
    /// on from.
    pub fn begun(&self, sha256: &str, sender: &str) -> u64 {
        if !valid(sha256) {
            return 0;
        }
        fs::metadata(self.waiting(sha256, sender)).map_or(0, |m| m.len())
    }

    /// Receives a file `sender` may be cut in the middle of, from its byte `from` on: what
    /// came before ([`Store::begun`]) is taken up again, and none of it is left when there
    /// is less than that.
    pub fn go_on(&self, sha256: &str, sender: &str, from: u64) -> Result<Incoming, PutError> {
        let mut incoming = self.receive(sha256)?;
        let waits = self.waiting(sha256, sender);
        if from == 0 {
            let _ = fs::remove_file(&waits);
        } else {
            // Taken: two requests never write to the same one.
            fs::rename(&waits, &incoming.partial.path)?;
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&incoming.partial.path)?;
            if file.metadata()?.len() < from {
                return Err(io::Error::new(io::ErrorKind::NotFound, "less of it came").into());
            }
            file.set_len(from)?;
            let mut buffer = vec![0; 256 << 10];
            loop {
                let read = io::Read::read(&mut file, &mut buffer)?;
                if read == 0 {
                    break;
                }
                incoming.hasher.update(&buffer[..read]);
            }
            incoming.file = file;
            incoming.size = from;
        }
        incoming.partial.waits = Some(waits);
        Ok(incoming)
    }

    /// Keeps bytes already in memory.
    pub fn put(&self, sha256: &str, bytes: &[u8]) -> Result<u64, PutError> {
        let mut incoming = self.receive(sha256)?;
        incoming.write(bytes)?;
        incoming.finish()
    }

    /// Keeps small files already in memory, several at a time: each waits for the disk, and
    /// for the bucket. Their size in all; the first error otherwise, some kept and not
    /// others.
    pub fn put_all(&self, files: &[(&str, &[u8])]) -> Result<u64, PutError> {
        const AT_ONCE: usize = 8;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let keep = || -> Result<u64, PutError> {
            let mut size = 0;
            while let Some((sha256, bytes)) =
                files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            {
                size += self.put(sha256, bytes)?;
            }
            Ok(size)
        };
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..files.len().min(AT_ONCE))
                .map(|_| scope.spawn(keep))
                .collect();
            // Each waited for, whatever another one says.
            let ends: Vec<_> = workers.into_iter().map(|w| w.join()).collect();
            ends.into_iter()
                .map(|end| {
                    end.unwrap_or_else(|_| Err(PutError::Io(io::Error::other("a file not kept"))))
                })
                .sum()
        })
    }

    /// Keeps a file already written elsewhere (on the same disk), whatever its
    /// SHA-256: it is moved into the store, in the place of the one the store has already,
    /// if any. Its SHA-256 and its size.
    pub fn adopt(&self, file: &Path) -> Result<(String, u64), PutError> {
        let size = fs::metadata(file)?.len();
        if size > self.max_size {
            let _ = fs::remove_file(file);
            return Err(PutError::TooLarge(self.max_size));
        }
        let sha256 = sha256_of(file)?;
        let target = self.path(&sha256);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let _turn = self.copies.turn(&Bucket::key(&sha256));
        fs::rename(file, &target)?;
        self.mirror(&sha256)?;
        Ok((sha256, size))
    }

    /// The path of a kept file, once its content is checked again: a file damaged on
    /// disk is an error, never served.
    ///
    /// With a bucket, a file missing from the folder, or damaged there, is fetched again
    /// from the bucket, or from a replica of it (and checked). `InvalidData` when a copy
    /// is damaged and none is sound, `NotFound` when there is no copy, and another error
    /// when a place that may have it does not answer.
    pub fn checked(&self, sha256: &str) -> io::Result<PathBuf> {
        if !valid(sha256) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        }
        self.copies.checked(&self.object(sha256, None))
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

    /// One that is sent again as it is about to be removed, for being lost or unused, is
    /// not removed.
    #[test]
    fn a_file_that_comes_back_is_not_removed() {
        let store = store("back");
        let body = b"sent again";
        let id = sha(body);
        let key = Bucket::key(&id);
        let moment = std::time::Duration::from_millis(100);
        let damage = || {
            store.put(&id, body).unwrap();
            fs::write(store.path(&id), b"damaged!!!").unwrap();
            store.checked(&id).unwrap_err();
        };
        // It comes, as this does by hand, while its removal waits.
        damage();
        std::thread::scope(|scope| {
            let turn = store.copies.turn(&key);
            let removal = scope.spawn(|| store.remove_lost(&id));
            std::thread::sleep(moment);
            fs::write(store.path(&id), body).unwrap();
            store.copies.forget(&key);
            drop(turn);
            assert!(!removal.join().unwrap(), "removed as it came");
        });
        assert_eq!(fs::read(store.checked(&id).unwrap()).unwrap(), body);
        // While it is removed, it does not come: it is there after.
        damage();
        std::thread::scope(|scope| {
            let turn = store.copies.turn(&key);
            let put = scope.spawn(|| store.put(&id, body).unwrap());
            std::thread::sleep(moment);
            assert_eq!(fs::read(store.path(&id)).unwrap(), b"damaged!!!");
            store.delete(&id).unwrap();
            drop(turn);
            put.join().unwrap();
        });
        assert_eq!(fs::read(store.checked(&id).unwrap()).unwrap(), body);
        // Lost and not sent again: removed.
        damage();
        assert!(store.remove_lost(&id) && !store.has(&id) && !store.is_lost(&id));
        // At any moment of its removal, it is missing.
        for _ in 0..200 {
            damage();
            std::thread::scope(|scope| {
                let removal = scope.spawn(|| store.remove_lost(&id));
                while !removal.is_finished() {
                    assert_eq!(store.missing([&id]), std::slice::from_ref(&id));
                }
            });
        }
        store.put(&id, body).unwrap();
        // Listed as old, then used.
        let listed = std::time::SystemTime::now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(store.missing([&id]).is_empty());
        assert!(!store.remove_unused(&id, listed) && store.has(&id));
        assert!(store.remove_unused(&id, std::time::SystemTime::now()) && !store.has(&id));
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

        // One its sender was cut in the middle of goes on from there, for this sender only,
        // once at a time; what is wrong in the end leaves nothing.
        let whole: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
        let id = sha(&whole);
        let mut cut = store.go_on(&id, "one", 0).unwrap();
        cut.write(&whole[..600_000]).unwrap();
        assert_eq!(store.begun(&id, "one"), 0);
        drop(cut);
        assert_eq!(store.begun(&id, "one"), 600_000);
        assert_eq!(store.begun(&id, "two"), 0);
        assert!(store.go_on(&id, "two", 600_000).is_err());
        let mut rest = store.go_on(&id, "one", 500_000).unwrap();
        assert!(store.go_on(&id, "one", 500_000).is_err());
        rest.write(&whole[500_000..]).unwrap();
        assert_eq!(rest.finish().unwrap(), 1_000_000);
        assert!(store.checked(&id).is_ok() && store.begun(&id, "one") == 0);
        for wrong in [600_000, 100] {
            let other = sha(b"other");
            let mut cut = store.go_on(&other, "one", 0).unwrap();
            cut.write(&whole[..wrong]).unwrap();
            drop(cut);
            // Too little to be worth it.
            assert_eq!(
                store.begun(&other, "one"),
                if wrong == 100 { 0 } else { 600_000 }
            );
            let Ok(rest) = store.go_on(&other, "one", wrong as u64) else {
                continue;
            };
            assert!(matches!(rest.finish(), Err(PutError::Mismatch { .. })));
        }
        assert_eq!(
            fs::read_dir(store.root.join("incoming")).unwrap().count(),
            0
        );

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
