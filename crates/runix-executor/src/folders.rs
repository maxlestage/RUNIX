//! The folders a job keeps from one run to the next on its machine (`cache: {
//! directories: [target], key: [Cargo.lock] }`, as Travis CI's `cache: directories:`):
//! restored into its workspace before its steps, kept once it passed, under a key made of
//! the job, the system and architecture of the machine, the folders and the content of
//! its key files. Without an archive of that key, the newest one of the job is restored,
//! and its log says which key files changed since. An archive is a list of [`pieces`],
//! each kept once whatever the archives that have it: what changed is all that is added.
//! A key that names files is kept once; without one, the folders are kept again whenever
//! they changed.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use runix_workflow::Folders;
use sha2::{Digest, Sha256};

use crate::inside;
use crate::pieces::{self, Piece, Pieces};
use crate::sources::{self, Checked, Sources};

/// The archives kept for a job, the newest first; older ones are removed.
const KEPT: usize = 3;

/// What an archive is of.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Meta {
    pub key: String,
    /// Each key file, with the SHA-256 of its content (`absent` when it is not there).
    pub files: BTreeMap<String, String>,
    pub directories: Vec<String>,
}

/// An archive as it is written down (`KEY.json`): what it is of, and its pieces.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Archive {
    #[serde(flatten)]
    pub meta: Meta,
    pub pieces: Vec<Piece>,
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
pub fn archive(place: &Path, key: &str) -> Option<Archive> {
    serde_json::from_slice(&fs::read(place.join(format!("{key}.json"))).ok()?).ok()
}

/// Makes `archive`, whose pieces are here, the newest one in `place`.
pub fn adopt(place: &Path, archive: &Archive) -> Result<(), String> {
    let json = serde_json::to_vec(archive).map_err(|e| e.to_string())?;
    let partial = place.join(format!(
        ".{}.{}.{}.part",
        archive.meta.key,
        std::process::id(),
        crate::ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(place)
        .and_then(|()| fs::write(&partial, json))
        .and_then(|()| fs::rename(&partial, place.join(format!("{}.json", archive.meta.key))))
        .map_err(|e| {
            let _ = fs::remove_file(&partial);
            e.to_string()
        })
}

/// Forgets the archives of `place` beyond the newest, then the pieces of `cache` that no
/// archive has any more.
fn prune(cache: &Path, place: &Path) {
    for (path, _) in archives(place).into_iter().skip(KEPT) {
        let _ = fs::remove_file(path);
    }
    let mut listed = HashSet::new();
    let mut folders = vec![cache.join("directories")];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(path);
            } else if path.to_string_lossy().ends_with(".tar.gz") {
                // The archives of a version before the pieces.
                let _ = fs::remove_file(path);
            } else if path.extension().is_some_and(|e| e == "json") {
                match fs::read(&path).map(|b| serde_json::from_slice::<Archive>(&b)) {
                    Ok(Ok(archive)) => listed.extend(archive.pieces.into_iter().map(|p| p.id)),
                    // Of a version before the pieces.
                    Ok(Err(_)) => drop(fs::remove_file(path)),
                    // Whose pieces are not known: none goes this time.
                    Err(_) => return,
                }
            }
        }
    }
    Pieces::of(cache).sweep(&listed, pieces::SPARED);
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
    cache: PathBuf,
    folder: PathBuf,
    key: String,
    files: BTreeMap<String, String>,
    /// What was restored, when it was of this very key and of its own branch.
    exact: Option<Vec<Piece>>,
    /// The files of the project what was restored was made from.
    sources: Sources,
    /// Those of this run.
    checked: Checked,
}

impl Restored {
    /// Once `files` of the project are in the workspace: those the folders were made
    /// from get their date of then ([`sources`]). A line for the log, if there are any.
    pub(crate) fn checked_out(
        &mut self,
        files: &[PathBuf],
        workdir: &Path,
        held: bool,
    ) -> Option<String> {
        let (checked, knew) = sources::settle(files, workdir, held, &self.sources);
        self.checked = checked;
        (knew > 0).then(|| {
            format!(
                "cache directories: {knew} of {} files of the project as when they were kept: their dates too",
                files.len()
            )
        })
    }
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

/// Puts the folders of an archive in `workdir`; what its pieces take. None of them is
/// touched when one of its pieces is missing or damaged. And the files they were made
/// from.
fn unpack(pieces: &Pieces, archive: &Archive, workdir: &Path) -> Result<(u64, Sources), String> {
    let bad = pieces.missing(archive.pieces.iter().map(|p| p.id.as_str()));
    if !bad.is_empty() {
        return Err(format!(
            "{} of its {} pieces are missing or damaged",
            bad.len(),
            archive.pieces.len()
        ));
    }
    let sources = pieces.join(&archive.pieces, |from| {
        let mut length = [0; 8];
        from.read_exact(&mut length).map_err(|e| e.to_string())?;
        let mut json = Vec::new();
        from.take(u64::from_le_bytes(length))
            .read_to_end(&mut json)
            .map_err(|e| e.to_string())?;
        let sources = serde_json::from_slice(&json).map_err(|e| e.to_string())?;
        let mut tar = tar::Archive::new(from);
        tar.set_preserve_mtime(true);
        // Its entries stay in the workspace: `..` and absolute paths are refused by
        // `unpack`.
        tar.unpack(workdir).map_err(|e| e.to_string())?;
        Ok(sources)
    })?;
    Ok((pieces::size(&archive.pieces), sources))
}

/// The archives of the job with what they hold, the newest first.
fn archives(folder: &Path) -> Vec<(PathBuf, Archive)> {
    let mut found: Vec<(std::time::SystemTime, PathBuf, Archive)> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension()? != "json" {
                return None;
            }
            let archive = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            Some((e.metadata().ok()?.modified().ok()?, path, archive))
        })
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().map(|(_, p, a)| (p, a)).collect()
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
        cache: cache.to_path_buf(),
        folder,
        key: key.clone(),
        files,
        exact: None,
        sources: Sources::new(),
        checked: Checked::default(),
    };
    let pieces = Pieces::of(cache);
    // Said when what is restored comes from the fallback branch.
    let of = |branch: Option<&str>| branch.map_or(String::new(), |b| format!(" of branch {b}"));
    let exact = std::iter::once((None, restored.folder.clone()))
        .chain(fallback.iter().map(|(b, f)| (Some(*b), f.clone())))
        .find_map(|(branch, folder)| Some((branch, archive(&folder, &key)?)));
    if let Some((branch, exact)) = exact {
        return match unpack(&pieces, &exact, workdir) {
            Ok((size, sources)) => {
                restored.sources = sources;
                restored.exact = branch.is_none().then_some(exact.pieces);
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
    let Some((branch, (_, archive))) = newest else {
        let line = format!("cache directories: none kept yet for this job (key {key})");
        return (restored, line);
    };
    let meta = &archive.meta;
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
    let line = match unpack(&pieces, &archive, workdir) {
        Ok((size, sources)) => {
            restored.sources = sources;
            format!(
                "cache directories: no archive of key {key}; {} restored from the newest{}, of key {} ({why}; {})",
                names(folders),
                of(branch),
                meta.key,
                megabytes(size)
            )
        }
        Err(e) => format!("cache directories: not restored (key {}): {e}", meta.key),
    };
    (restored, line)
}

/// Writes in `target` the files of the project the folders were made from (their
/// length, then JSON), then the folders (tar); the folders that are not there.
fn pack(
    folders: &Folders,
    sources: &Sources,
    workdir: &Path,
    held: bool,
    target: &mut dyn Write,
) -> Result<Vec<String>, String> {
    let json = serde_json::to_vec(sources).map_err(|e| e.to_string())?;
    target
        .write_all(&(json.len() as u64).to_le_bytes())
        .and_then(|()| target.write_all(&json))
        .map_err(|e| e.to_string())?;
    let mut tar = tar::Builder::new(target);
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
    tar.finish().map_err(|e| e.to_string())?;
    Ok(missing)
}

/// Adds the folder `path` to the archive as `name`, with all it holds: its links as
/// links, its files opened inside the workspace only. The same folders make the same
/// archive on every machine: neither who has them nor the date of a folder is in it.
fn add(
    tar: &mut tar::Builder<&mut dyn Write>,
    workdir: &Path,
    path: &Path,
    name: &Path,
    held: bool,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    let mut header = header(&metadata, tar::EntryType::Directory);
    header.set_mtime(0);
    tar.append_data(&mut header, name, std::io::empty())
        .map_err(|e| e.to_string())?;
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
            let metadata = entry.metadata().map_err(said)?;
            let mut header = self::header(&metadata, tar::EntryType::Symlink);
            header.set_mtime(0);
            let to = fs::read_link(&path).map_err(said)?;
            tar.append_link(&mut header, &name, to).map_err(said)?;
        } else if kind.is_file() {
            let file = inside::open(workdir, &name, held)?;
            let metadata = file.metadata().map_err(said)?;
            let mut header = self::header(&metadata, tar::EntryType::Regular);
            header.set_size(metadata.len());
            // As long as it says, even if something still writes in it.
            let content = file.chain(std::io::repeat(0)).take(metadata.len());
            tar.append_data(&mut header, &name, content).map_err(said)?;
        }
    }
    Ok(())
}

fn header(metadata: &fs::Metadata, kind: tar::EntryType) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_metadata(metadata);
    header.set_entry_type(kind);
    header.set_size(0);
    header.set_uid(0);
    header.set_gid(0);
    header
}

/// Keeps the folders of a job that passed; a line for its log.
pub(crate) fn keep(restored: &Restored, folders: &Folders, workdir: &Path, held: bool) -> String {
    let key = &restored.key;
    if folders.read_only {
        return "cache directories: not kept: a pull request from a fork reads them, never writes them".into();
    }
    let unchanged = || format!("cache directories: key {key} already kept, unchanged");
    // The files of the key say all there is in them.
    if restored.exact.is_some() && !folders.key.is_empty() {
        return unchanged();
    }
    let here = Pieces::of(&restored.cache);
    let sources = restored.checked.unchanged(workdir);
    let before: HashSet<String> = here.ids().into_iter().collect();
    let done = here
        .cut(|to| pack(folders, &sources, workdir, held, to))
        .and_then(|(pieces, missing)| {
            if restored.exact.as_ref() == Some(&pieces) {
                return Ok(None);
            }
            let archive = Archive {
                meta: Meta {
                    key: key.clone(),
                    files: restored.files.clone(),
                    directories: folders.directories.clone(),
                },
                pieces,
            };
            adopt(&restored.folder, &archive)?;
            Ok(Some((archive.pieces, missing)))
        });
    let line = match done {
        Ok(None) => return unchanged(),
        Ok(Some((pieces, missing))) => {
            let new: Vec<Piece> = pieces
                .iter()
                .filter(|p| !before.contains(&p.id))
                .cloned()
                .collect();
            let (size, new) = (pieces::size(&pieces), pieces::size(&new));
            let mut line = format!(
                "cache directories: {} kept (key {key}, {}{})",
                names(folders),
                megabytes(size),
                if new < size {
                    format!(", {} of it new", megabytes(new))
                } else {
                    String::new()
                }
            );
            if !missing.is_empty() {
                line.push_str(&format!("; not there: {}", missing.join(", ")));
            }
            line
        }
        Err(e) => format!("cache directories: not kept: {e}"),
    };
    prune(&restored.cache, &restored.folder);
    line
}
