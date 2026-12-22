//! Files kept by their path in a folder (the packages of a registry), and in a bucket
//! and its replicas when there are some: written there before they are said kept, fetched
//! back from one of them when the folder lacks them (another node, a new disk) or holds
//! them damaged ([`Copies`]).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::{Copies, Object, Recorded, sha256_of_bytes};

/// A folder of files, mirrored in a bucket and its replicas under a prefix.
#[derive(Clone, Debug)]
pub struct Mirror {
    root: PathBuf,
    prefix: String,
    copies: Copies,
    /// The files of the folder whose SHA-256 was checked, with the size and time of
    /// change they had then: read again only once one of them changes.
    checked: Arc<Mutex<HashMap<PathBuf, (u64, SystemTime)>>>,
}

impl Mirror {
    /// The files of `root`, kept in `bucket` (if any) as `PREFIX/PATH`.
    pub fn new(root: impl Into<PathBuf>, prefix: &str, bucket: Option<Copies>) -> Mirror {
        Mirror {
            root: root.into(),
            prefix: prefix.trim_matches('/').to_owned(),
            copies: bucket.unwrap_or_default(),
            checked: Arc::default(),
        }
    }

    /// Where a file is in the folder: a relative path of plain names only.
    pub fn path(&self, relative: &str) -> io::Result<PathBuf> {
        let path = Path::new(relative);
        if relative.is_empty()
            || relative.contains('\\')
            || !path.components().all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a path of a file kept: {relative}"),
            ));
        }
        Ok(self.root.join(path))
    }

    fn key(&self, relative: &str) -> String {
        format!("{}/{relative}", self.prefix)
    }

    /// The file at that path, wherever its copies are.
    pub fn object(
        &self,
        relative: &str,
        digest: Recorded,
        size: Option<u64>,
    ) -> io::Result<Object> {
        let path = self.path(relative)?;
        Ok(Object {
            key: self.key(relative),
            incoming: path.parent().unwrap_or(&self.root).to_owned(),
            path,
            digest,
            size,
        })
    }

    /// Keeps a file: whole in the folder (written beside, then moved into place), then
    /// in the bucket. When the bucket cannot take it, it is not kept at all.
    pub fn keep(&self, relative: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        let path = self.path(relative)?;
        self.write(&path, bytes)?;
        self.send(relative, sha256_of_bytes(bytes))?;
        Ok(path)
    }

    /// The bucket has the file just written in the folder, or it is not kept.
    fn send(&self, relative: &str, sha256: String) -> io::Result<()> {
        let object = self.object(relative, Recorded::Sha256(sha256), None)?;
        self.copies.send(&object, true).inspect_err(|_| {
            let _ = fs::remove_file(&object.path);
        })
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut part = path.as_os_str().to_owned();
        part.push(".part");
        fs::write(&part, bytes)?;
        fs::rename(&part, path)
    }

    /// The content of a kept file. With its SHA-256 (`sha256`), it is checked: a copy
    /// in the folder that differs is fetched again from the bucket or a replica of it,
    /// and refused when none is right.
    pub fn read(&self, relative: &str, sha256: Option<&str>) -> io::Result<Vec<u8>> {
        let digest = sha256.map_or(Recorded::Unknown, |s| Recorded::Sha256(s.to_owned()));
        self.read_checked(relative, digest)
    }

    /// The content of a kept file, checked against the digest a registry recorded of it.
    pub fn read_checked(&self, relative: &str, digest: Recorded) -> io::Result<Vec<u8>> {
        let object = self.object(relative, digest, None)?;
        match fs::read(&object.path) {
            Ok(bytes) if object.digest.holds(&bytes) => return Ok(bytes),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        fs::read(self.sound(relative, &object)?)
    }

    /// The path of the file in the folder, once its content there is the one recorded.
    fn sound(&self, relative: &str, object: &Object) -> io::Result<PathBuf> {
        self.copies
            .checked(object)
            .map_err(|e| io::Error::new(e.kind(), format!("{relative}: {e}")))
    }

    /// Keeps a file already written on the same disk (`part`, the file received as it
    /// came, whose SHA-256 is `sha256`): moved into place, then sent to the bucket. When
    /// the bucket cannot take it, it is not kept at all.
    pub fn place(&self, relative: &str, part: &Path, sha256: &str) -> io::Result<PathBuf> {
        let path = self.path(relative)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::rename(part, &path)?;
        self.send(relative, sha256.to_owned())?;
        Ok(path)
    }

    /// The path of a kept file in the folder, to be read as a stream, once its SHA-256
    /// is `sha256`: a copy in the folder is checked the first time and again whenever
    /// its size or time of change differ; when the folder lacks it or holds it damaged,
    /// it is fetched from the bucket or a replica of it first, and kept only if its
    /// SHA-256 is `sha256`. Without a bucket, a damaged copy is refused, never served.
    pub fn fetched(&self, relative: &str, sha256: &str) -> io::Result<PathBuf> {
        let object = self.object(relative, Recorded::Sha256(sha256.to_owned()), None)?;
        let stamp = || {
            let meta = fs::metadata(&object.path)?;
            io::Result::Ok((meta.len(), meta.modified()?))
        };
        if let Ok(stamp) = stamp()
            && lock(&self.checked).get(&object.path) == Some(&stamp)
        {
            return Ok(object.path);
        }
        // Taken before it is read: a change made meanwhile is seen the next time.
        let before = stamp().ok();
        let path = self.sound(relative, &object)?;
        if let Ok(after) = stamp()
            && (before.is_none() || before == Some(after))
        {
            lock(&self.checked).insert(path.clone(), after);
        }
        Ok(path)
    }

    /// The file is kept, in the folder or in the bucket, and not every copy of it was
    /// found damaged.
    pub fn has(&self, relative: &str) -> bool {
        let Ok(path) = self.path(relative) else {
            return false;
        };
        let key = self.key(relative);
        !self.copies.is_lost(&key) && (path.is_file() || self.copies.has(&key))
    }

    /// Removes a kept file, from the folder, the bucket and its replicas.
    pub fn remove(&self, relative: &str) -> io::Result<()> {
        let path = self.path(relative)?;
        lock(&self.checked).remove(&path);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        self.copies.remove(&self.key(relative))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_without_a_bucket_keeps_checks_and_refuses_paths_out() {
        let root = std::env::temp_dir().join(format!("runix-mirror-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let m = Mirror::new(&root, "registry", None);
        let body = b"a crate";
        let sha = sha256_of_bytes(body);
        let path = m.keep("cargo/app/1.0.0.crate", body).unwrap();
        assert_eq!(path, root.join("cargo/app/1.0.0.crate"));
        assert_eq!(m.read("cargo/app/1.0.0.crate", Some(&sha)).unwrap(), body);
        fs::write(&path, b"damaged").unwrap();
        let e = m.read("cargo/app/1.0.0.crate", Some(&sha)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // Unchecked, it is what the folder holds.
        assert_eq!(m.read("cargo/app/1.0.0.crate", None).unwrap(), b"damaged");
        // Served as a stream: checked once, then again when it changes.
        let maven = b"a jar of 1.0";
        let maven_sha = sha256_of_bytes(maven);
        let jar = m.keep("maven/a/b/1.0/b-1.0.jar", maven).unwrap();
        assert_eq!(
            m.fetched("maven/a/b/1.0/b-1.0.jar", &maven_sha).unwrap(),
            jar
        );
        assert_eq!(
            m.fetched("maven/a/b/1.0/b-1.0.jar", &maven_sha).unwrap(),
            jar
        );
        fs::write(&jar, b"a jar of 1.1").unwrap();
        let e = m
            .fetched("maven/a/b/1.0/b-1.0.jar", &maven_sha)
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(
            jar.is_file(),
            "without a bucket, the damaged copy stays to be seen"
        );
        fs::write(&jar, maven).unwrap();
        assert_eq!(
            m.fetched("maven/a/b/1.0/b-1.0.jar", &maven_sha).unwrap(),
            jar
        );
        m.remove("cargo/app/1.0.0.crate").unwrap();
        assert_eq!(
            m.read("cargo/app/1.0.0.crate", None).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        for bad in ["", "../x", "/etc/passwd", "a/../../x", "a\\b", "./a"] {
            assert!(m.keep(bad, b"x").is_err(), "{bad}");
        }
        let _ = fs::remove_dir_all(root);
    }
}
