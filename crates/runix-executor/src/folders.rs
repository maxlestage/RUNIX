//! The folders a job keeps from one run to the next on its machine (`cache: {
//! directories: [target], key: [Cargo.lock] }`, as Travis CI's `cache: directories:`):
//! restored into its workspace before its steps, kept once it passed, under a key made of
//! the job, the system and architecture of the machine, the folders and the content of
//! its key files. Without an archive of that key, the newest one of the job is restored,
//! and its log says which key files changed since. An archive is a list of [`pieces`],
//! each kept once whatever the archives that have it: what changed is all that is added.
//! A key that names files is kept once; without one, the folders are kept again whenever
//! they changed. The tools a job names (`cache: cargo`) add theirs ([`crate::tools`]).
//!
//! The workspace of a job in a container is in the container, whose Docker may be on
//! another machine: the folders go in and come out as an archive that is read as it
//! comes, never written on this machine. An archive is put back only in the image it was
//! made in: what a tool built for one is not for another.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use runix_workflow::PlannedJob;
use sha2::{Digest, Sha256};

use crate::pieces::{self, Piece, Pieces};
use crate::sources::{self, Checked, Sources};
use crate::tools::{self, Kit};
use crate::{Output, docker, inside};

/// The archives kept for a job, the newest first; older ones are removed.
const KEPT: usize = 3;

/// What an archive is of.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Meta {
    pub key: String,
    /// Each key file, with the SHA-256 of its content (`absent` when it is not there).
    pub files: BTreeMap<String, String>,
    pub directories: Vec<String>,
    /// The image of the container it was made in, when the job has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The workspace it was made in, when what it holds names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// How many files its tools had downloaded: what a job downloads beyond them is kept
    /// too, under the same key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<usize>,
}

/// Where the folders are put back and read: the workspace of a job.
#[derive(Clone, Copy)]
pub(crate) enum Workspace<'a> {
    Machine {
        workdir: &'a Path,
        /// The job is held to it: no link is followed out of it.
        held: bool,
    },
    /// The container, the deadline of the job, and its output.
    Container(&'a docker::Container, Option<Instant>, &'a Output),
}

impl Workspace<'_> {
    fn path(&self) -> String {
        match self {
            Workspace::Machine { workdir, .. } => workdir.display().to_string(),
            Workspace::Container(..) => docker::WORKSPACE.to_owned(),
        }
    }

    /// The files in `folder` (a path of the workspace), no link followed; none when it is
    /// not there.
    fn files(&self, folder: &str) -> Result<Vec<PathBuf>, String> {
        let folder = plain(Path::new(folder));
        let mut files = Vec::new();
        match self {
            Workspace::Machine { workdir, held } => {
                // Refused when a step made it a link that leads out of the workspace.
                inside::read(workdir, &folder, *held)?;
                let mut folders = vec![folder];
                while let Some(folder) = folders.pop() {
                    let path = workdir.join(&folder);
                    if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                        continue;
                    }
                    let said = |e: std::io::Error| format!("{}: {e}", folder.display());
                    for entry in fs::read_dir(&path).map_err(said)? {
                        let entry = entry.map_err(said)?;
                        let kind = entry.file_type().map_err(said)?;
                        if kind.is_dir() {
                            folders.push(folder.join(entry.file_name()));
                        } else if kind.is_file() {
                            files.push(folder.join(entry.file_name()));
                        }
                    }
                }
            }
            Workspace::Container(container, ..) => {
                let Some(name) = folder.to_str() else {
                    return Ok(files);
                };
                let quoted = name.replace('\'', "'\\''");
                let there = format!("if [ -d '{quoted}' ]; then echo yes; fi");
                if container.ask(&there)?.is_empty() {
                    return Ok(files);
                }
                // Its entries begin with its own name.
                let above = folder.parent().unwrap_or(Path::new(""));
                container.get(name, |from| {
                    let mut tar = tar::Archive::new(from);
                    for entry in tar.entries().map_err(|e| e.to_string())? {
                        let entry = entry.map_err(|e| e.to_string())?;
                        if entry.header().entry_type().is_file() {
                            files.push(above.join(entry.path().map_err(|e| e.to_string())?));
                        }
                    }
                    Ok(())
                })?;
            }
        }
        Ok(files)
    }

    /// Of the downloads of the tools of a job, how many files there are, and the folders
    /// of what it made itself ([`tools::made`]).
    fn downloads(&self, kit: &Kit) -> Result<(usize, BTreeSet<PathBuf>), String> {
        let (mut files, mut made) = (Vec::new(), BTreeSet::new());
        for folder in &kit.downloads {
            let found = self.files(folder)?;
            made.extend(found.iter().filter_map(|f| tools::made(f)));
            files.extend(found);
        }
        files.retain(|f| !f.ancestors().any(|a| made.contains(a)));
        // One in another is left out with it.
        let all = made.clone();
        made.retain(|m| !m.ancestors().skip(1).any(|a| all.contains(a)));
        Ok((files.len(), made))
    }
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

/// The key of the folders of `job` in `project`, and what makes it. None when it keeps no
/// folder.
pub fn key(job: &PlannedJob, project: &Path) -> Option<Meta> {
    Some(meta(&tools::kit(job, project)?, job, project))
}

fn meta(kit: &Kit, job: &PlannedJob, project: &Path) -> Meta {
    let files = digests(project, &kit.key);
    Meta {
        key: key_of(job, &kit.directories, &files),
        files,
        directories: kit.directories.clone(),
        image: job.container.clone(),
        at: None,
        downloads: None,
    }
}

/// What was restored for a job, to know what to keep once it passed.
pub(crate) struct Restored {
    cache: PathBuf,
    folder: PathBuf,
    kit: Kit,
    meta: Meta,
    read_only: bool,
    /// What was restored, when it was of this very key and of its own branch.
    exact: Option<Vec<Piece>>,
    /// How many files its tools had then ([`Meta::downloads`]).
    had: Option<usize>,
    /// The files of the project what was restored was made from.
    sources: Sources,
    /// Those of this run.
    checked: Checked,
}

impl Restored {
    /// What the job keeps, and the variables of its tools.
    pub(crate) fn kit(&self) -> &Kit {
        &self.kit
    }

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

fn key_of(job: &PlannedJob, directories: &[String], files: &BTreeMap<String, String>) -> String {
    let mut hash = Sha256::new();
    for part in [
        job.id.as_str(),
        std::env::consts::OS,
        std::env::consts::ARCH,
    ] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    if let Some(image) = &job.container {
        hash.update(image.as_bytes());
        hash.update([4]);
    }
    for dir in directories {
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

/// Said when what a tool built elsewhere is not put back.
struct Moved<'a> {
    kit: &'a Kit,
    /// Where it was made; none: not known.
    from: Option<&'a str>,
    to: String,
}

/// What becomes of an entry of an archive in a workspace that moved.
enum Fate {
    Taken,
    Left,
    /// A text that names the old workspace.
    Rewritten,
}

impl Moved<'_> {
    fn fate(&self, path: &Path) -> Fate {
        let inside =
            |(folder, movable)| Some((path.strip_prefix::<&String>(folder).ok()?, movable));
        let folders: Vec<(&String, &[&str])> =
            self.kit.movable.iter().map(|(f, m)| (f, *m)).collect();
        let Some((path, movable)) = folders.into_iter().find_map(inside) else {
            return Fate::Taken;
        };
        let Some(first) = path.components().next() else {
            return Fate::Taken;
        };
        if self.from.is_none() || !movable.iter().any(|m| first.as_os_str() == *m) {
            return Fate::Left;
        }
        // A clone names the repository it borrows its objects from by its whole path.
        let names = [".git/config", ".git/objects/info/alternates"];
        if path == Path::new("workspace-state.json") || names.iter().any(|n| path.ends_with(n)) {
            Fate::Rewritten
        } else {
            Fate::Taken
        }
    }
}

/// Puts the folders of an archive in `workspace`; what its pieces take. None of them is
/// touched when one of its pieces is missing or damaged. And the files they were made
/// from.
fn unpack(
    pieces: &Pieces,
    archive: &Archive,
    kit: &Kit,
    workspace: Workspace,
) -> Result<(u64, Sources), String> {
    let bad = pieces.missing(archive.pieces.iter().map(|p| p.id.as_str()));
    if !bad.is_empty() {
        return Err(format!(
            "{} of its {} pieces are missing or damaged",
            bad.len(),
            archive.pieces.len()
        ));
    }
    let sources = pieces.join(&archive.pieces, |from| match workspace {
        Workspace::Machine { workdir, .. } => {
            let moved = moved(kit, &archive.meta, workspace);
            to_machine(from, workdir, moved.as_ref())
        }
        Workspace::Container(container, deadline, output) => {
            to_container(from, container, deadline, output)
        }
    })?;
    Ok((pieces::size(&archive.pieces), sources))
}

/// What is not to be put back as it is, when the workspace is not where it was made.
fn moved<'a>(kit: &'a Kit, meta: &'a Meta, workspace: Workspace) -> Option<Moved<'a>> {
    let to = workspace.path();
    (kit.stays() && meta.at.as_ref() != Some(&to)).then_some(Moved {
        kit,
        from: meta.at.as_deref(),
        to,
    })
}

/// The files of the project at the start of an archive: their length, then JSON.
fn head(from: &mut dyn Read) -> Result<Sources, String> {
    let mut length = [0; 8];
    from.read_exact(&mut length).map_err(|e| e.to_string())?;
    let mut json = Vec::new();
    from.take(u64::from_le_bytes(length))
        .read_to_end(&mut json)
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&json).map_err(|e| e.to_string())
}

fn to_machine(
    from: &mut dyn Read,
    workdir: &Path,
    moved: Option<&Moved>,
) -> Result<Sources, String> {
    let _placing = runix_toolchains::placing();
    let sources = head(from)?;
    let mut tar = tar::Archive::new(from);
    tar.set_preserve_mtime(true);
    // Its entries stay in the workspace: `..` and absolute paths are refused by `unpack`
    // and `unpack_in`.
    let Some(moved) = moved else {
        tar.unpack(workdir).map_err(|e| e.to_string())?;
        return Ok(sources);
    };
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        match moved.fate(&path) {
            Fate::Left => continue,
            Fate::Rewritten if entry.header().entry_type().is_file() => {
                let mut text = String::new();
                entry
                    .read_to_string(&mut text)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let text = text.replace(moved.from.unwrap_or_default(), &moved.to);
                inside::place(workdir, &path)
                    .and_then(|to| fs::write(to, text))
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            _ => {
                entry.unpack_in(workdir).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(sources)
}

/// The same in the workspace of a container. The files of the project come last in what
/// was read out of one: it was read once, and they are among its other files.
fn to_container(
    from: &mut dyn Read,
    container: &docker::Container,
    deadline: Option<Instant>,
    output: &Output,
) -> Result<Sources, String> {
    let mut sources = head(from)?;
    container.put(
        |to| {
            let mut tar = tar::Archive::new(from);
            let mut into = tar::Builder::new(to);
            for entry in tar.entries().map_err(|e| e.to_string())? {
                let mut entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path().map_err(|e| e.to_string())?.into_owned();
                let mut header = entry.header().clone();
                let link = entry.link_name().map_err(|e| e.to_string())?;
                match link.map(std::borrow::Cow::into_owned) {
                    Some(link) => into.append_link(&mut header, &path, link),
                    None => into.append_data(&mut header, &path, &mut entry),
                }
                .map_err(|e| e.to_string())?;
            }
            into.finish().map_err(|e| e.to_string())?;
            let mut rest = Vec::new();
            tar.into_inner()
                .read_to_end(&mut rest)
                .map_err(|e| e.to_string())?;
            // After the zeros that end the archive.
            if let Some(at) = rest.iter().position(|b| *b != 0) {
                sources = serde_json::from_slice(&rest[at..]).map_err(|e| e.to_string())?;
            }
            Ok(())
        },
        deadline,
        output,
    )?;
    Ok(sources)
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

/// Restores the folders `job` keeps into its `workspace`, from `cache`; what was
/// restored, and a line for its log. The archive of its key is looked for in its branch,
/// then in its fallback branch; without one, the newest of its branch, else of its
/// fallback, made in the same image.
pub(crate) fn restore(
    kit: Kit,
    job: &PlannedJob,
    cache: &Path,
    project: &Path,
    workspace: Workspace,
) -> (Restored, String) {
    let (branch, fallback, read_only) = job.folders.as_ref().map_or((None, None, true), |f| {
        (f.branch.as_deref(), f.fallback.as_deref(), f.read_only)
    });
    let folder = place(cache, &job.id, branch);
    let fallback = fallback
        .filter(|f| Some(*f) != branch)
        .map(|f| (f, place(cache, &job.id, Some(f))));
    let meta = self::meta(&kit, job, project);
    let key = meta.key.clone();
    let names = kit.names.clone();
    let mut restored = Restored {
        cache: cache.to_path_buf(),
        folder,
        kit,
        meta,
        read_only,
        exact: None,
        had: None,
        sources: Sources::new(),
        checked: Checked::default(),
    };
    let pieces = Pieces::of(cache);
    // Said when what is restored comes from the fallback branch.
    let of = |branch: Option<&str>| branch.map_or(String::new(), |b| format!(" of branch {b}"));
    // Said when a tool finds only some of what it built.
    let left = |archive: &Archive, kit: &Kit| {
        let moved = moved(kit, &archive.meta, workspace);
        moved.map_or(String::new(), |m| {
            format!(
                "; made in {}: only what was downloaded is put back in {}",
                m.from.unwrap_or("another place"),
                m.kit
                    .movable
                    .iter()
                    .map(|(f, _)| f.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    };
    let exact = std::iter::once((None, restored.folder.clone()))
        .chain(fallback.iter().map(|(b, f)| (Some(*b), f.clone())))
        .find_map(|(branch, folder)| Some((branch, archive(&folder, &key)?)));
    if let Some((branch, exact)) = exact {
        return match unpack(&pieces, &exact, &restored.kit, workspace) {
            Ok((size, sources)) => {
                let line = format!(
                    "cache directories: {names} restored (key {key}{}, {}{})",
                    of(branch),
                    megabytes(size),
                    left(&exact, &restored.kit)
                );
                restored.sources = sources;
                restored.exact = branch.is_none().then_some(exact.pieces);
                restored.had = exact.meta.downloads;
                (restored, line)
            }
            Err(e) => (
                restored,
                format!("cache directories: not restored (key {key}): {e}"),
            ),
        };
    }
    let newest = |folder: &Path| {
        let mut kept = archives(folder).into_iter();
        kept.find(|(_, a)| a.meta.image == job.container)
    };
    let newest = newest(&restored.folder)
        .map(|found| (None, found))
        .or_else(|| {
            let (branch, folder) = fallback.as_ref()?;
            Some((Some(*branch), newest(folder)?))
        });
    let Some((branch, (_, archive))) = newest else {
        let line = if archives(&restored.folder).is_empty() {
            format!("cache directories: none kept yet for this job (key {key})")
        } else {
            format!(
                "cache directories: none kept yet for this job {} (key {key})",
                match &job.container {
                    Some(image) => format!("in {image}"),
                    None => "out of a container".to_owned(),
                }
            )
        };
        return (restored, line);
    };
    let meta = &archive.meta;
    let files = &restored.meta.files;
    // Why this key is another one: its key files, or its folders, changed.
    let mut changed: Vec<String> = files
        .iter()
        .filter(|(file, digest)| meta.files.get(*file) != Some(*digest))
        .map(|(file, _)| file.clone())
        .chain(
            meta.files
                .keys()
                .filter(|f| !files.contains_key(*f))
                .cloned(),
        )
        .collect();
    if meta.directories != restored.meta.directories {
        changed.push("the folders kept".into());
    }
    let why = if changed.is_empty() {
        "the machine or the job changed".into()
    } else {
        format!("changed since: {}", tools::some(&changed))
    };
    let line = match unpack(&pieces, &archive, &restored.kit, workspace) {
        Ok((size, sources)) => {
            restored.sources = sources;
            format!(
                "cache directories: no archive of key {key}; {names} restored from the newest{}, of key {} ({why}; {}{})",
                of(branch),
                meta.key,
                megabytes(size),
                left(&archive, &restored.kit)
            )
        }
        Err(e) => format!("cache directories: not restored (key {}): {e}", meta.key),
    };
    (restored, line)
}

/// Writes `sources` as [`head`] reads them.
fn write_head(sources: &Sources, target: &mut dyn Write) -> Result<(), String> {
    let json = serde_json::to_vec(sources).map_err(|e| e.to_string())?;
    target
        .write_all(&(json.len() as u64).to_le_bytes())
        .and_then(|()| target.write_all(&json))
        .map_err(|e| e.to_string())
}

/// Writes in `target` the files of the project the folders were made from (their
/// length, then JSON), then the folders (tar); the folders that are not there.
fn pack(
    directories: &[String],
    made: &BTreeSet<PathBuf>,
    sources: &Sources,
    workdir: &Path,
    held: bool,
    target: &mut dyn Write,
) -> Result<Vec<String>, String> {
    write_head(sources, target)?;
    let mut tar = tar::Builder::new(target);
    tar.follow_symlinks(false);
    let mut missing = Vec::new();
    for dir in directories {
        let dir = dir.trim().trim_end_matches('/');
        // The archive would hold what a link leads to, and the next run its files.
        let path = inside::read(workdir, Path::new(dir), held)?;
        if path.is_dir() {
            add(&mut tar, workdir, &path, Path::new(dir), made, held)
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
    made: &BTreeSet<PathBuf>,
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
        let inside = plain(&name);
        if tools::is_setting(&inside) || made.contains(&inside) {
            continue;
        }
        let said = |e: std::io::Error| format!("{}: {e}", name.display());
        let kind = entry.file_type().map_err(said)?;
        if kind.is_dir() {
            add(tar, workdir, &path, &name, made, held)?;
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

/// A reader that sums what is read.
struct Summed<R> {
    from: R,
    hash: Sha256,
}

impl<R: Read> Read for Summed<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.from.read(buffer)?;
        self.hash.update(&buffer[..read]);
        Ok(read)
    }
}

/// [`pack`], out of a container: its whole workspace is read once, for the folders and
/// for the files of the project no step changed since the checkout (`checked`), which are
/// written last.
fn pack_out(
    directories: &[String],
    made: &BTreeSet<PathBuf>,
    checked: &Checked,
    container: &docker::Container,
    target: &mut dyn Write,
) -> Result<Vec<String>, String> {
    write_head(&Sources::new(), target)?;
    let directories: Vec<PathBuf> = directories.iter().map(|d| plain(Path::new(d))).collect();
    let kept = |path: &Path| {
        directories.iter().any(|d| path.starts_with(d))
            && !tools::is_setting(path)
            && !path.ancestors().any(|a| made.contains(a))
    };
    let mut into = tar::Builder::new(target);
    let mut there: HashSet<PathBuf> = HashSet::new();
    let mut sources = Sources::new();
    // Files that are also in a folder that is not kept, which came first.
    let mut elsewhere: Vec<PathBuf> = Vec::new();
    container.get(".", |from| {
        let mut tar = tar::Archive::new(from);
        for entry in tar.entries().map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = plain(&entry.path().map_err(|e| e.to_string())?);
            let said = |e: std::io::Error| format!("{}: {e}", path.display());
            let kind = entry.header().entry_type();
            let mut header = clean(entry.header())?;
            if kind.is_dir() && kept(&path) {
                into.append_data(&mut header, &path, std::io::empty())
                    .map_err(said)?;
                there.insert(path);
            } else if kind.is_file() {
                let mut entry = Summed {
                    from: entry,
                    hash: Sha256::new(),
                };
                let at = header.mtime().unwrap_or(0);
                if kept(&path) {
                    into.append_data(&mut header, &path, &mut entry)
                        .map_err(said)?;
                } else if checked.has(&path) {
                    std::io::copy(&mut entry, &mut std::io::sink()).map_err(said)?;
                } else {
                    continue;
                }
                sources.extend(checked.same(&path, at, &hex(&entry.hash.finalize())));
            } else if (kind.is_symlink() || kind.is_hard_link()) && kept(&path) {
                if directories.contains(&path) {
                    return Err(format!("`{}` is a link", path.display()));
                }
                let to = entry.link_name().map_err(said)?.unwrap_or_default();
                if kind.is_symlink() {
                    into.append_link(&mut header, &path, &to).map_err(said)?;
                } else if kept(&plain(&to)) {
                    into.append_link(&mut header, &path, plain(&to))
                        .map_err(said)?;
                } else {
                    elsewhere.push(path);
                }
            }
        }
        Ok(())
    })?;
    for path in elsewhere {
        let Some(name) = path.to_str() else { continue };
        container.get(name, |from| {
            let mut tar = tar::Archive::new(from);
            for entry in tar.entries().map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let mut header = clean(entry.header())?;
                into.append_data(&mut header, &path, entry)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            Ok(())
        })?;
    }
    let target = into.into_inner().map_err(|e| e.to_string())?;
    serde_json::to_writer(target, &sources).map_err(|e| e.to_string())?;
    let missing = directories.iter().filter(|d| !there.contains(*d));
    Ok(missing.map(|d| d.display().to_string()).collect())
}

/// `./target/debug/` → `target/debug`.
fn plain(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect()
}

/// The header of a file as [`add`] makes it: neither its owner nor, for a folder or a
/// symbolic link, its date.
fn clean(from: &tar::Header) -> Result<tar::Header, String> {
    let kind = from.entry_type();
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(from.mode().map_err(|e| e.to_string())? & 0o7777);
    header.set_uid(0);
    header.set_gid(0);
    // A hard link is the file itself: its date would be given to it.
    let date = if kind.is_file() || kind.is_hard_link() {
        from.mtime().map_err(|e| e.to_string())?
    } else {
        0
    };
    header.set_mtime(date);
    header.set_size(if kind.is_file() {
        from.entry_size().map_err(|e| e.to_string())?
    } else {
        0
    });
    Ok(header)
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
pub(crate) fn keep(restored: &Restored, workspace: Workspace) -> String {
    let (kit, key) = (&restored.kit, &restored.meta.key);
    if restored.read_only {
        return "cache directories: not kept: a pull request from a fork reads them, never writes them".into();
    }
    let unchanged = || format!("cache directories: key {key} already kept, unchanged");
    if let Workspace::Container(container, ..) = workspace {
        container.quiet();
    }
    let (downloads, made) = match workspace.downloads(kit) {
        Ok(found) => found,
        Err(e) => return format!("cache directories: not kept: {e}"),
    };
    // The files of the key say all there is in them, once a job downloaded it all: the
    // first one may have needed only some of it, or nothing yet.
    let grew = !kit.downloads.is_empty() && restored.had.is_none_or(|had| downloads > had);
    if restored.exact.is_some() && kit.pinned && !kit.key.is_empty() && !grew {
        return unchanged();
    }
    let here = Pieces::of(&restored.cache);
    let before: HashSet<String> = here.ids().into_iter().collect();
    let done = here
        .cut(|to| match workspace {
            Workspace::Machine { workdir, held } => {
                let sources = restored.checked.unchanged(workdir);
                pack(&kit.directories, &made, &sources, workdir, held, to)
            }
            Workspace::Container(container, ..) => {
                container.quiet();
                pack_out(&kit.directories, &made, &restored.checked, container, to)
            }
        })
        .and_then(|(pieces, missing)| {
            if restored.exact.as_ref() == Some(&pieces) {
                return Ok(None);
            }
            // An archive of nothing would be found by the next runs, and called a cache;
            // that of a tool is looked at again when it downloads more.
            if missing.len() == kit.directories.len()
                && missing.iter().all(|m| kit.named.contains(m))
            {
                let missing = missing.join(", ");
                return Err(format!("nothing is there of what it names ({missing})"));
            }
            let archive = Archive {
                meta: Meta {
                    at: kit.stays().then(|| workspace.path()),
                    downloads: (!kit.downloads.is_empty()).then_some(downloads),
                    ..restored.meta.clone()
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
                kit.names,
                megabytes(size),
                if new < size {
                    format!(", {} of it new", megabytes(new))
                } else {
                    String::new()
                }
            );
            // A download a tool did not make is nothing to say; that it built nothing where
            // it was looked for is: its project may have it build elsewhere.
            let missing: Vec<String> = missing
                .into_iter()
                .filter(|m| kit.named.contains(m) || kit.outputs.contains(m))
                .collect();
            if !missing.is_empty() {
                line.push_str(&format!("; not there: {}", missing.join(", ")));
            }
            if !made.is_empty() {
                let made: Vec<String> = made.iter().map(|m| m.display().to_string()).collect();
                line.push_str(&format!(
                    "; left out, made by the job itself: {}",
                    tools::some(&made)
                ));
            }
            line
        }
        Err(e) => format!("cache directories: not kept: {e}"),
    };
    prune(&restored.cache, &restored.folder);
    line
}
