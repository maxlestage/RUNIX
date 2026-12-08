//! Files kept by their path in a folder (the packages of a registry), and in a bucket
//! when there is one: written there before they are said kept, fetched back from it
//! when the folder lacks them (another node, a new disk) or holds them damaged.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::{Bucket, sha256_of, sha256_of_bytes};

/// A folder of files, mirrored in a bucket under a prefix.
#[derive(Clone, Debug)]
pub struct Mirror {
    root: PathBuf,
    prefix: String,
    bucket: Option<Bucket>,
    /// The files of the folder whose SHA-256 was checked, with the size and time of
    /// change they had then: read again only once one of them changes.
    checked: Arc<Mutex<HashMap<PathBuf, (u64, SystemTime)>>>,
}

impl Mirror {
    /// The files of `root`, kept in `bucket` (if any) as `PREFIX/PATH`.
    pub fn new(root: impl Into<PathBuf>, prefix: &str, bucket: Option<Bucket>) -> Mirror {
        Mirror {
            root: root.into(),
            prefix: prefix.trim_matches('/').to_owned(),
            bucket,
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

    /// Keeps a file: whole in the folder (written beside, then moved into place), then
    /// in the bucket. When the bucket cannot take it, it is not kept at all.
    pub fn keep(&self, relative: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        let path = self.path(relative)?;
        self.write(&path, bytes)?;
        if let Some(bucket) = &self.bucket
            && let Err(e) = bucket.put_object(&self.key(relative), &path)
        {
            let _ = fs::remove_file(&path);
            return Err(io::Error::other(format!("bucket {}: {e}", bucket.url())));
        }
        Ok(path)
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
    /// in the folder that differs is fetched again from the bucket, and a copy from the
    /// bucket that differs is refused.
    pub fn read(&self, relative: &str, sha256: Option<&str>) -> io::Result<Vec<u8>> {
        self.read_checked(relative, &|bytes| {
            sha256.is_none_or(|s| sha256_of_bytes(bytes) == s)
        })
    }

    /// The content of a kept file, checked by `good` (the digest a registry recorded
    /// of it): a copy in the folder it refuses is fetched again from the bucket, and a
    /// copy from the bucket it refuses is refused.
    pub fn read_checked(
        &self,
        relative: &str,
        good: &dyn Fn(&[u8]) -> bool,
    ) -> io::Result<Vec<u8>> {
        let path = self.path(relative)?;
        let wrong = |bytes: &[u8]| !good(bytes);
        match fs::read(&path) {
            Ok(bytes) if !wrong(&bytes) => return Ok(bytes),
            Ok(_) if self.bucket.is_none() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{relative} is damaged: its digest is not the one recorded"),
                ));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound || self.bucket.is_none() => {
                return Err(e);
            }
            _ => {}
        }
        let Some(bucket) = &self.bucket else {
            return Err(io::Error::new(io::ErrorKind::NotFound, relative.to_owned()));
        };
        let Some(mut content) = bucket.get_object(&self.key(relative))? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{relative}: neither here nor in the bucket"),
            ));
        };
        let mut bytes = Vec::new();
        content.read_to_end(&mut bytes)?;
        if wrong(&bytes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{relative} is damaged in the bucket: its digest is not the one recorded"),
            ));
        }
        self.write(&path, &bytes)?;
        Ok(bytes)
    }

    /// Keeps a file already written on the same disk (`part`, the file received as it
    /// came): moved into place, then sent to the bucket. When the bucket cannot take it,
    /// it is not kept at all.
    pub fn place(&self, relative: &str, part: &Path) -> io::Result<PathBuf> {
        let path = self.path(relative)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::rename(part, &path)?;
        if let Some(bucket) = &self.bucket
            && let Err(e) = bucket.put_object(&self.key(relative), &path)
        {
            let _ = fs::remove_file(&path);
            return Err(io::Error::other(format!("bucket {}: {e}", bucket.url())));
        }
        Ok(path)
    }

    /// The path of a kept file in the folder, to be read as a stream, once its SHA-256
    /// is `sha256`: a copy in the folder is checked the first time and again whenever
    /// its size or time of change differ; when the folder lacks it or holds it damaged,
    /// it is fetched from the bucket first, and kept only if its SHA-256 is `sha256`.
    /// Without a bucket, a damaged copy is refused, never served.
    pub fn fetched(&self, relative: &str, sha256: &str) -> io::Result<PathBuf> {
        let path = self.path(relative)?;
        if let Ok(meta) = fs::metadata(&path)
            && meta.is_file()
        {
            let stamp = (meta.len(), meta.modified()?);
            let known = self
                .checked
                .lock()
                .map(|c| c.get(&path) == Some(&stamp))
                .unwrap_or(false);
            if known {
                return Ok(path);
            }
            if sha256_of(&path)? == sha256 {
                self.remember(&path, stamp);
                return Ok(path);
            }
            if self.bucket.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{relative} is damaged: its digest is not the one recorded"),
                ));
            }
            fs::remove_file(&path)?;
        }
        let Some(bucket) = &self.bucket else {
            return Err(io::Error::new(io::ErrorKind::NotFound, relative.to_owned()));
        };
        let Some(mut content) = bucket.get_object(&self.key(relative))? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{relative}: neither here nor in the bucket"),
            ));
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut part = path.as_os_str().to_owned();
        part.push(format!(".{}.fetch", std::process::id()));
        let part = PathBuf::from(part);
        let written = (|| -> io::Result<String> {
            use sha2::Digest;
            let mut file = fs::File::create(&part)?;
            let mut hasher = sha2::Sha256::new();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let n = content.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buffer[..n]);
                io::Write::write_all(&mut file, &buffer[..n])?;
            }
            file.sync_all()?;
            Ok(crate::hex(&hasher.finalize()))
        })();
        match written {
            Ok(actual) if actual == sha256 => {
                fs::rename(&part, &path)?;
                let meta = fs::metadata(&path)?;
                self.remember(&path, (meta.len(), meta.modified()?));
                Ok(path)
            }
            Ok(_) => {
                let _ = fs::remove_file(&part);
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{relative} is damaged in the bucket: its digest is not the one recorded"
                    ),
                ))
            }
            Err(e) => {
                let _ = fs::remove_file(&part);
                Err(e)
            }
        }
    }

    fn remember(&self, path: &Path, stamp: (u64, SystemTime)) {
        if let Ok(mut checked) = self.checked.lock() {
            checked.insert(path.to_owned(), stamp);
        }
    }

    /// The file is kept, in the folder or in the bucket.
    pub fn has(&self, relative: &str) -> bool {
        let Ok(path) = self.path(relative) else {
            return false;
        };
        path.is_file()
            || self
                .bucket
                .as_ref()
                .is_some_and(|b| matches!(b.object_size(&self.key(relative)), Ok(Some(_))))
    }

    /// Removes a kept file, from the folder and the bucket.
    pub fn remove(&self, relative: &str) -> io::Result<()> {
        let path = self.path(relative)?;
        if let Ok(mut checked) = self.checked.lock() {
            checked.remove(&path);
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        match &self.bucket {
            Some(bucket) => bucket.delete_object(&self.key(relative)),
            None => Ok(()),
        }
    }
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
