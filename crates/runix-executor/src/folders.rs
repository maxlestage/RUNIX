//! The folders a job keeps from one run to the next on its machine (`cache: {
//! directories: [target], key: [Cargo.lock] }`, as Travis CI's `cache: directories:`):
//! restored into its workspace before its steps, kept once it passed, as one compressed
//! archive under a key made of the job, the system and architecture of the machine, the
//! folders and the content of its key files. Without an archive of that key, the newest
//! one of the job is restored, and its log says which key files changed since.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use runix_workflow::Folders;
use sha2::{Digest, Sha256};

use crate::inside;

/// The archives kept for a job, the newest first; older ones are removed.
const KEPT: usize = 3;

/// What an archive holds, beside it (`KEY.json` next to `KEY.tar.gz`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Meta {
    pub key: String,
    /// Each key file, with the SHA-256 of its content (`absent` when it is not there).
    pub files: BTreeMap<String, String>,
    pub directories: Vec<String>,
}

/// Where the archives of the folders of `job` are kept, under the cache of the machine:
/// apart for each branch, when the job runs for one.
pub fn place(cache: &Path, job: &str, branch: Option<&str>) -> PathBuf {
    let folder = cache.join("directories").join(crate::slug(job));
    match branch {
        // Two branches never share a folder, whatever their names (`a/b`, `a-b`).
        Some(branch) => folder.join("branches").join(format!(
            "{}.{}",
            crate::slug(branch),
            &hex(&Sha256::digest(branch.as_bytes()))[..8]
        )),
        None => folder,
    }
}

/// The archive of `key` in `place`.
pub fn archive(place: &Path, key: &str) -> PathBuf {
    place.join(format!("{key}.tar.gz"))
}

/// A file in `place` to receive an archive in, before [`adopt`].
pub fn partial(place: &Path, key: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(place).map_err(|e| e.to_string())?;
    Ok(place.join(format!(
        ".{key}.{}.{}.part",
        std::process::id(),
        crate::ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )))
}

/// Makes `file` (from [`partial`]) the archive of `meta` in `place`, the newest one the
/// job will find.
pub fn adopt(place: &Path, meta: &Meta, file: &Path) -> Result<(), String> {
    fs::rename(file, archive(place, &meta.key)).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec_pretty(meta).map_err(|e| e.to_string())?;
    fs::write(place.join(format!("{}.json", meta.key)), json).map_err(|e| e.to_string())
}

/// The key of the folders of `job` in `project`, and what makes it.
pub fn key(folders: &Folders, job: &str, project: &Path) -> Meta {
    let files = digests(project, &folders.key);
    Meta {
        key: key_of(job, folders, &files),
        files,
        directories: folders.directories.clone(),
    }
}

/// What was restored for a job, to know what to keep once it passed.
pub(crate) struct Restored {
    folder: PathBuf,
    key: String,
    files: BTreeMap<String, String>,
    /// An archive of this very key was restored: nothing new to keep.
    exact: bool,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn megabytes(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{:.1} kB", bytes as f64 / 1e3)
    } else {
        format!("{:.1} MB", bytes as f64 / 1e6)
    }
}

/// The SHA-256 of each key file of the project.
fn digests(project: &Path, key: &[String]) -> BTreeMap<String, String> {
    key.iter()
        .map(|file| {
            let digest = fs::read(project.join(file.trim()))
                .map(|bytes| hex(&Sha256::digest(&bytes)))
                .unwrap_or_else(|_| "absent".into());
            (file.trim().to_owned(), digest)
        })
        .collect()
}

fn key_of(job: &str, folders: &Folders, files: &BTreeMap<String, String>) -> String {
    let mut hash = Sha256::new();
    for part in [job, std::env::consts::OS, std::env::consts::ARCH] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    for dir in &folders.directories {
        hash.update(dir.trim().as_bytes());
        hash.update([1]);
    }
    for (file, digest) in files {
        hash.update(file.as_bytes());
        hash.update([2]);
        hash.update(digest.as_bytes());
        hash.update([3]);
    }
    hex(&hash.finalize())[..16].to_owned()
}

fn names(folders: &Folders) -> String {
    folders
        .directories
        .iter()
        .map(|d| d.trim())
        .collect::<Vec<_>>()
        .join(", ")
}

fn unpack(archive: &Path, workdir: &Path) -> Result<u64, String> {
    let size = fs::metadata(archive).map_err(|e| e.to_string())?.len();
    let file = File::open(archive).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    tar.set_preserve_mtime(true);
    // Its entries stay in the workspace: `..` and absolute paths are refused by `unpack`.
    tar.unpack(workdir).map_err(|e| e.to_string())?;
    Ok(size)
}

/// The archives of the job with what they hold, the newest first.
fn archives(folder: &Path) -> Vec<(PathBuf, Meta)> {
    let mut found: Vec<(std::time::SystemTime, PathBuf, Meta)> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let path = e.path();
                    if path.extension()? != "json" {
                        return None;
                    }
                    let meta: Meta = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
                    let archive = folder.join(format!("{}.tar.gz", meta.key));
                    let modified = fs::metadata(&archive).ok()?.modified().ok()?;
                    Some((modified, archive, meta))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().map(|(_, p, m)| (p, m)).collect()
}

/// Restores the folders of `job` into `workdir`, from `cache`; what was restored, and a
/// line for its log. The archive of its key is looked for in its branch, then in its
/// fallback branch; without one, the newest of its branch, else of its fallback.
pub(crate) fn restore(
    folders: &Folders,
    job: &str,
    cache: &Path,
    project: &Path,
    workdir: &Path,
) -> (Restored, String) {
    let folder = place(cache, job, folders.branch.as_deref());
    let fallback = folders
        .fallback
        .as_deref()
        .filter(|f| Some(*f) != folders.branch.as_deref())
        .map(|f| (f, place(cache, job, Some(f))));
    let Meta { key, files, .. } = self::key(folders, job, project);
    let mut restored = Restored {
        folder,
        key: key.clone(),
        files,
        exact: false,
    };
    // Said when what is restored comes from the fallback branch.
    let of = |branch: Option<&str>| branch.map_or(String::new(), |b| format!(" of branch {b}"));
    let exact = std::iter::once((None, restored.folder.clone()))
        .chain(fallback.iter().map(|(b, f)| (Some(*b), f.clone())))
        .map(|(branch, folder)| (branch, archive(&folder, &key)))
        .find(|(_, archive)| archive.is_file());
    if let Some((branch, exact)) = exact {
        return match unpack(&exact, workdir) {
            Ok(size) => {
                // From its own branch: nothing new to keep.
                restored.exact = branch.is_none();
                let line = format!(
                    "cache directories: {} restored (key {key}{}, {})",
                    names(folders),
                    of(branch),
                    megabytes(size)
                );
                (restored, line)
            }
            Err(e) => (
                restored,
                format!("cache directories: not restored (key {key}): {e}"),
            ),
        };
    }
    let newest = archives(&restored.folder)
        .into_iter()
        .next()
        .map(|found| (None, found))
        .or_else(|| {
            let (branch, folder) = fallback.as_ref()?;
            Some((Some(*branch), archives(folder).into_iter().next()?))
        });
    let Some((branch, (archive, meta))) = newest else {
        let line = format!("cache directories: none kept yet for this job (key {key})");
        return (restored, line);
    };
    // Why this key is another one: its key files, or its folders, changed.
    let mut changed: Vec<String> = restored
        .files
        .iter()
        .filter(|(file, digest)| meta.files.get(*file) != Some(*digest))
        .map(|(file, _)| file.clone())
        .chain(
            meta.files
                .keys()
                .filter(|f| !restored.files.contains_key(*f))
                .cloned(),
        )
        .collect();
    if meta.directories != folders.directories {
        changed.push("the folders kept".into());
    }
    let why = if changed.is_empty() {
        "the machine or the job changed".into()
    } else {
        format!("changed since: {}", changed.join(", "))
    };
    let line = match unpack(&archive, workdir) {
        Ok(size) => format!(
            "cache directories: no archive of key {key}; {} restored from the newest{}, of key {} ({why}; {})",
            names(folders),
            of(branch),
            meta.key,
            megabytes(size)
        ),
        Err(e) => format!("cache directories: not restored (key {}): {e}", meta.key),
    };
    (restored, line)
}

fn pack(
    folders: &Folders,
    workdir: &Path,
    held: bool,
    target: &Path,
) -> Result<Vec<String>, String> {
    let file = File::create(target).map_err(|e| e.to_string())?;
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        file,
        flate2::Compression::fast(),
    ));
    tar.follow_symlinks(false);
    let mut missing = Vec::new();
    for dir in &folders.directories {
        let dir = dir.trim().trim_end_matches('/');
        // The archive would hold what a link leads to, and the next run its files.
        let path = inside::read(workdir, Path::new(dir), held)?;
        if path.is_dir() {
            add(&mut tar, workdir, &path, Path::new(dir), held)
                .map_err(|e| format!("{dir}: {e}"))?;
        } else {
            missing.push(dir.to_owned());
        }
    }
    tar.into_inner()
        .and_then(|gz| gz.finish())
        .map_err(|e| e.to_string())?;
    Ok(missing)
}

/// Adds the folder `path` to the archive as `name`, with all it holds: its links as
/// links, its files opened inside the workspace only.
fn add<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    workdir: &Path,
    path: &Path,
    name: &Path,
    held: bool,
) -> Result<(), String> {
    tar.append_dir(name, path).map_err(|e| e.to_string())?;
    let mut entries: Vec<_> = fs::read_dir(path)
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let (path, name) = (entry.path(), name.join(entry.file_name()));
        let said = |e: std::io::Error| format!("{}: {e}", name.display());
        let kind = entry.file_type().map_err(said)?;
        if kind.is_dir() {
            add(tar, workdir, &path, &name, held)?;
        } else if kind.is_symlink() {
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&entry.metadata().map_err(said)?);
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            let to = fs::read_link(&path).map_err(said)?;
            tar.append_link(&mut header, &name, to).map_err(said)?;
        } else if kind.is_file() {
            let mut file = inside::open(workdir, &name, held)?;
            tar.append_file(&name, &mut file).map_err(said)?;
        }
    }
    Ok(())
}

/// Keeps the folders of a job that passed; a line for its log.
pub(crate) fn keep(restored: &Restored, folders: &Folders, workdir: &Path, held: bool) -> String {
    let key = &restored.key;
    if folders.read_only {
        return "cache directories: not kept: a pull request from a fork reads them, never writes them".into();
    }
    if restored.exact {
        return format!("cache directories: key {key} already kept, unchanged");
    }
    if let Err(e) = fs::create_dir_all(&restored.folder) {
        return format!("cache directories: not kept: {e}");
    }
    let partial = restored.folder.join(format!(
        ".{key}.{}.{}.part",
        std::process::id(),
        crate::ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let archive = restored.folder.join(format!("{key}.tar.gz"));
    let meta = Meta {
        key: key.clone(),
        files: restored.files.clone(),
        directories: folders.directories.clone(),
    };
    let done = pack(folders, workdir, held, &partial).and_then(|missing| {
        fs::rename(&partial, &archive).map_err(|e| e.to_string())?;
        let json = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
        fs::write(restored.folder.join(format!("{key}.json")), json).map_err(|e| e.to_string())?;
        Ok(missing)
    });
    let line = match done {
        Ok(missing) => {
            let size = fs::metadata(&archive).map_or(0, |m| m.len());
            let mut line = format!(
                "cache directories: {} kept (key {key}, {})",
                names(folders),
                megabytes(size)
            );
            if !missing.is_empty() {
                line.push_str(&format!("; not there: {}", missing.join(", ")));
            }
            line
        }
        Err(e) => {
            let _ = fs::remove_file(&partial);
            format!("cache directories: not kept: {e}")
        }
    };
    // Only the newest archives stay.
    for (old, meta) in archives(&restored.folder).into_iter().skip(KEPT) {
        let _ = fs::remove_file(&old);
        let _ = fs::remove_file(restored.folder.join(format!("{}.json", meta.key)));
    }
    line
}
