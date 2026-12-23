//! The backups of a server: its database (every table) and its files (the artifacts,
//! the registries, the keys), in a folder with the SHA-256 of each file.
//!
//! `runix backup` makes one, `runix restore --check` checks one. A server started with
//! `--backup-dir` makes one of itself every `--backup-every`: written aside, checked,
//! then given its name (`runix-20261222T030000Z`), so that a folder of that name is
//! always a whole, sound backup; the oldest beyond `--backup-keep` are deleted once a
//! new one is there, never otherwise, each under another name first
//! (`.deleting-runix-…`), so that one half deleted is not taken for a backup either.
//! When one is due is read from the names: a server started again does not start over. A
//! name dated after now (made while the clock was ahead) says nothing of when, and is
//! neither counted nor deleted. A failure is said in the log of the server and is an
//! alert until a backup succeeds; so is a last backup too old, whatever the reason. In a
//! cluster, the leader makes them.

use std::collections::HashSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use runix_artifacts::{Copies, Mirror, Recorded, Store};

use crate::Server;

/// The files of a server worth keeping: its artifacts and its keys.
pub const KEYS: [&str; 3] = ["secrets.key", "signing.key", crate::keys::FILE];

/// Copies the files under `from` into `to`, keeping their paths; how many, and bytes.
pub fn copy_tree(from: &Path, to: &Path) -> std::io::Result<(u64, u64)> {
    let (mut files, mut bytes) = (0, 0);
    if !from.exists() {
        return Ok((0, 0));
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            let (f, b) = copy_tree(&entry.path(), &target)?;
            files += f;
            bytes += b;
        } else {
            std::fs::create_dir_all(to)?;
            match std::fs::copy(entry.path(), &target) {
                Ok(copied) => {
                    bytes += copied;
                    files += 1;
                }
                // Expired and collected since the folder was read, by the server that
                // keeps running.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !entry.path().exists() => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok((files, bytes))
}

/// The checksums of a backup, as `sha256sum -c` reads them.
pub const SUMS: &str = "SHA256SUMS";

/// The files under `dir`, by their path from `base` (with `/`), sorted.
fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(&path, base, out)?;
        } else if let Ok(relative) = path.strip_prefix(base) {
            let relative = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push(relative);
        }
    }
    out.sort();
    Ok(())
}

/// Writes the SHA-256 of every file of a backup into its `SHA256SUMS`; how many.
fn write_sums(output: &Path) -> std::io::Result<usize> {
    let mut paths = Vec::new();
    walk(output, output, &mut paths)?;
    paths.retain(|p| p != SUMS);
    let mut text = String::new();
    for path in &paths {
        let sha256 = runix_artifacts::sha256_of(&output.join(path))?;
        text.push_str(&format!("{sha256}  {path}\n"));
    }
    std::fs::write(output.join(SUMS), text)?;
    Ok(paths.len())
}

/// What a sound backup holds.
pub struct Checked {
    /// It has a `SHA256SUMS`: a backup made by an older RUNIX has none.
    pub sums: bool,
    pub files: usize,
    pub tables: usize,
    pub rows: u64,
    /// Artifact files, each checked against the SHA-256 it is named after.
    pub blobs: usize,
    /// The keys it holds.
    pub keys: Vec<&'static str>,
}

/// What a backup says of itself, in `database/manifest.json`.
fn manifest(input: &Path) -> Result<serde_json::Value, String> {
    let text =
        std::fs::read_to_string(input.join("database/manifest.json")).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// Whether a folder has the name a server gives the backups it makes of itself.
fn automatic(input: &Path) -> bool {
    // By its whole path: given as `.`, it has a name too.
    std::fs::canonicalize(input)
        .ok()
        .and_then(|path| made_at(&path.file_name()?.to_string_lossy()))
        .is_some()
}

/// The rows of the dump of a table, each checked to be one, read a line at a time (a
/// table may be larger than the memory).
fn table_rows(path: &Path) -> Result<u64, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut rows = 0;
    for line in std::io::BufReader::new(file).lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        rows += 1;
        if serde_json::from_str::<serde::de::IgnoredAny>(&line).is_err() {
            return Err(format!("line {rows} is not a row"));
        }
    }
    Ok(rows)
}

/// Checks a backup without restoring anything: each file against its `SHA256SUMS`
/// (none missing, none damaged, none added), each table against the rows its manifest
/// announces, each artifact file against the SHA-256 it is named after. Every problem
/// found, when there is one. A server checks its own as it runs: no file is read whole
/// in memory.
pub fn check(input: &Path) -> Result<Checked, Vec<String>> {
    let mut problems = Vec::new();
    let mut files = 0;
    let mut sums = true;
    let manifest = manifest(input);
    match std::fs::read_to_string(input.join(SUMS)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && input.join("database").is_dir() => {
            // An older RUNIX wrote none; it is missing from a backup that says it had
            // them, or that a server made of itself (it always wrote them).
            if manifest.as_ref().is_ok_and(|m| m["sums"] == true) || automatic(input) {
                problems.push(format!(
                    "{SUMS}: missing, though this backup was made with it: it is not whole (partly deleted?)"
                ));
            }
            sums = false;
        }
        Err(e) => problems.push(format!("{SUMS}: {e}")),
        Ok(text) => {
            let mut listed = HashSet::new();
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let Some((sha256, path)) = line.split_once("  ") else {
                    problems.push(format!("{SUMS}: `{line}` is not a line of checksums"));
                    continue;
                };
                listed.insert(path);
                match runix_artifacts::sha256_of(&input.join(path)) {
                    Ok(found) if found == sha256 => files += 1,
                    Ok(found) => problems.push(format!(
                        "{path}: damaged (SHA-256 {found}, {sha256} in {SUMS})"
                    )),
                    Err(e) => problems.push(format!("{path}: {e}")),
                }
            }
            let mut present = Vec::new();
            if let Err(e) = walk(input, input, &mut present) {
                problems.push(format!("{}: {e}", input.display()));
            }
            for path in present
                .iter()
                .filter(|p| *p != SUMS && !listed.contains(p.as_str()))
            {
                problems.push(format!("{path}: not in {SUMS}, added after the backup"));
            }
        }
    }
    // The tables and the rows the manifest announces.
    let (mut tables, mut rows) = (0, 0u64);
    let announced: Vec<(String, u64)> = match manifest {
        Err(e) => {
            problems.push(format!("database/manifest.json: {e}"));
            Vec::new()
        }
        Ok(m) if m["format"] != 1 => {
            problems.push(format!(
                "database/manifest.json: unknown format {}",
                m["format"]
            ));
            Vec::new()
        }
        Ok(m) => serde_json::from_value(m["tables"].clone()).unwrap_or_else(|e| {
            problems.push(format!("database/manifest.json: tables: {e}"));
            Vec::new()
        }),
    };
    for (table, count) in &announced {
        let path = format!("database/{table}.jsonl");
        match table_rows(&input.join(&path)) {
            Err(e) => problems.push(format!("{path}: {e}")),
            Ok(found) if found != *count => {
                problems.push(format!("{path}: {found} rows, {count} announced"));
            }
            Ok(_) => {
                tables += 1;
                rows += count;
            }
        }
    }
    // Each artifact file is named after its SHA-256.
    let mut blobs = 0;
    let mut stored = Vec::new();
    let root = input.join("data/artifacts/blobs");
    if root.exists()
        && let Err(e) = walk(&root, &root, &mut stored)
    {
        problems.push(format!("data/artifacts/blobs: {e}"));
    }
    for path in stored {
        let name = path.rsplit('/').next().unwrap_or_default();
        match runix_artifacts::sha256_of(&root.join(&path)) {
            Ok(found) if found == name => blobs += 1,
            Ok(found) => problems.push(format!(
                "data/artifacts/blobs/{path}: holds {found}, not what it is named after"
            )),
            Err(e) => problems.push(format!("data/artifacts/blobs/{path}: {e}")),
        }
    }
    let keys = KEYS
        .into_iter()
        .filter(|k| input.join("data").join(k).exists())
        .collect();
    if problems.is_empty() {
        Ok(Checked {
            sums,
            files,
            tables,
            rows,
            blobs,
            keys,
        })
    } else {
        Err(problems)
    }
}

/// Copies the files of a server worth keeping into a backup: the artifacts, the files
/// of the registries, and the keys without which the secrets and the signatures are
/// lost. How many, and bytes.
fn files(data: &Path, output: &Path) -> std::io::Result<(u64, u64)> {
    let (mut files, mut bytes) = copy_tree(
        &data.join("artifacts/blobs"),
        &output.join("data/artifacts/blobs"),
    )?;
    let (registry, registry_bytes) =
        copy_tree(&data.join("registry"), &output.join("data/registry"))?;
    files += registry;
    bytes += registry_bytes;
    for key in KEYS {
        let from = data.join(key);
        if from.exists() {
            std::fs::create_dir_all(output.join("data"))?;
            bytes += std::fs::copy(&from, output.join("data").join(key))?;
            files += 1;
        }
    }
    Ok((files, bytes))
}

/// Where a file of the buckets goes, in the folder of a server.
fn in_folder(data: &Path, key: &str) -> Option<PathBuf> {
    let plain = !key
        .split('/')
        .any(|part| part.is_empty() || part.starts_with('.'));
    match key.split_once('/') {
        Some(("blobs", _)) if plain => Some(data.join("artifacts").join(key)),
        Some(("registry", _)) if plain => Some(data.join(key)),
        _ => None,
    }
}

/// Adds to a backup what the folder of the server lacks or has damaged, from the bucket
/// or a replica of it: the folder is only their cache. How many files, their bytes, and
/// what could not be had.
fn complete(output: &Path, copies: &Copies) -> std::io::Result<(u64, u64, Vec<String>)> {
    let (mut files, mut bytes, mut lacking) = (0, 0, Vec::new());
    if copies.is_empty() {
        return Ok((files, bytes, lacking));
    }
    let data = output.join("data");
    let store = Store::new(data.join("artifacts")).with_bucket(copies.clone());
    let registry = Mirror::new(data.join("registry"), "registry", Some(copies.clone()));
    let listed = copies
        .listed("blobs/")
        .and_then(|blobs| Ok((blobs, copies.listed("registry/")?)));
    let (blobs, packages) = match listed {
        Ok(((blobs, silent), (packages, _))) => {
            // It may have files the others do not have yet.
            for place in silent {
                lacking.push(format!("the files only this place has, if any: {place}"));
            }
            (blobs, packages)
        }
        Err(e) => {
            lacking.push(format!(
                "the files the folder lacks, if any: no bucket answers ({e})"
            ));
            return Ok((files, bytes, lacking));
        }
    };
    for (key, size) in blobs.into_iter().chain(packages) {
        let Some(path) = in_folder(&data, &key) else {
            continue;
        };
        let name = key.rsplit('/').next().unwrap_or_default();
        let named = runix_artifacts::valid(name).then(|| Recorded::Sha256(name.to_owned()));
        let there = path.exists();
        let fetched = match (key.strip_prefix("registry/"), named) {
            // What a package must be is in the database: checked when it is served.
            (Some(_), None) if there => continue,
            (Some(relative), digest) => registry
                .object(relative, digest.unwrap_or(Recorded::Unknown), None)
                .and_then(|object| copies.checked(&object)),
            (None, Some(_)) => store.checked(name),
            (None, None) => continue,
        };
        match fetched {
            Ok(_) if !there => {
                files += 1;
                bytes += size;
            }
            Ok(_) => {}
            // Deleted since it was listed.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !there => {}
            Err(e) => {
                // Never a damaged file in a backup.
                let _ = std::fs::remove_file(&path);
                lacking.push(format!("{key}: {e}"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(data.join("artifacts/incoming"));
    Ok((files, bytes, lacking))
}

/// What a backup holds, once made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub tables: usize,
    pub rows: u64,
    pub files: u64,
    pub bytes: u64,
    /// The files the buckets list that no copy could give, and why.
    pub lacking: Vec<String>,
}

/// Makes a backup of the database and of the files in `data` into `output` (new, or
/// empty), with those `data` lacks that the bucket or a replica of it has. The server may
/// keep running.
pub async fn make(
    db: &runix_db::Db,
    data: &Path,
    output: &Path,
    copies: &Copies,
) -> Result<Made, String> {
    // The database first: a file it references is there already, and one received since
    // is only one more.
    let manifest = db.backup(&output.join("database")).await?;
    let (from, to, copies) = (data.to_owned(), output.to_owned(), copies.clone());
    let (files, bytes, lacking) = tokio::task::spawn_blocking(move || {
        let (here, size) = files(&from, &to)?;
        let (more, their_size, lacking) = complete(&to, &copies)?;
        write_sums(&to)?;
        Ok((here + more, size + their_size, lacking))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e: std::io::Error| format!("{}: {e}", data.display()))?;
    Ok(Made {
        tables: manifest.tables.len(),
        rows: manifest.tables.iter().map(|(_, n)| n).sum(),
        files,
        bytes,
        lacking,
    })
}

/// The backups a server makes of itself (`--backup-dir`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backups {
    /// The folder they go in, one folder each.
    pub dir: PathBuf,
    /// How often (`--backup-every`).
    pub every: Duration,
    /// How many are kept, the newest (`--backup-keep`): one at least.
    pub keep: usize,
}

/// How long after a failure a backup is tried again, when `every` is longer.
const AGAIN: Duration = Duration::from_secs(15 * 60);
/// The longest wait between two looks at the time.
const LOOK: Duration = Duration::from_secs(30);
/// Bytes that must stay free on the disk of the backups once one is made.
const ROOM: u64 = 100_000_000;
const NAME: &str = "runix-";
const PARTIAL: &str = ".partial-";
const DELETING: &str = ".deleting-";

/// Days since 1970 of a date of the Gregorian calendar.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let of_era = y.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// The name of a backup made at `at` (seconds since 1970): `runix-20261222T030000Z`.
fn name(at: u64) -> String {
    let (day, second) = ((at / 86_400) as i64, at % 86_400);
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z.rem_euclid(146_097);
    let year = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let m = (5 * of_year + 2) / 153;
    let date = of_year - (153 * m + 2) / 5 + 1;
    let month = if m < 10 { m + 3 } else { m - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    format!(
        "{NAME}{year:04}{month:02}{date:02}T{:02}{:02}{:02}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

/// When the backup of that name was made, if it is the name of one.
fn made_at(folder: &str) -> Option<u64> {
    let stamp = folder.strip_prefix(NAME)?;
    let number = |from: usize, to: usize| stamp.get(from..to)?.parse::<i64>().ok();
    let at = days(number(0, 4)?, number(4, 6)?, number(6, 8)?) * 86_400
        + number(9, 11)? * 3600
        + number(11, 13)? * 60
        + number(13, 15)?;
    let at = u64::try_from(at).ok()?;
    // Written again, the same name: nothing else is taken for a backup.
    (name(at) == folder).then_some(at)
}

/// The backups in a folder, the oldest first; what has another name is not one.
fn kept(dir: &Path) -> std::io::Result<Vec<(u64, PathBuf)>> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Some(at) = made_at(&entry.file_name().to_string_lossy())
        {
            out.push((at, entry.path()));
        }
    }
    out.sort();
    Ok(out)
}

/// The backups made by now, the oldest first: without those dated later, made while the
/// clock was ahead.
fn made_by(dir: &Path, now: u64) -> std::io::Result<Vec<(u64, PathBuf)>> {
    let mut all = kept(dir)?;
    all.retain(|(at, _)| *at <= now);
    Ok(all)
}

/// Deletes the oldest backups beyond the `keep` newest of those made by now; those
/// deleted.
fn prune(dir: &Path, keep: usize, now: u64) -> std::io::Result<Vec<PathBuf>> {
    let mut all = made_by(dir, now)?;
    all.truncate(all.len().saturating_sub(keep.max(1)));
    let mut gone = Vec::new();
    for (at, path) in all {
        // Under another name first: stopped on the way, what is left is no backup.
        let deleting = dir.join(format!("{DELETING}{}", name(at)));
        if deleting.exists() {
            std::fs::remove_dir_all(&deleting)?;
        }
        std::fs::rename(&path, &deleting)?;
        std::fs::remove_dir_all(&deleting)?;
        gone.push(path);
    }
    Ok(gone)
}

/// Deletes what a server killed during a backup left, a day after it began (another
/// node may be writing a newer one), and what one killed during a deletion left.
fn sweep(dir: &Path, now: u64) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let left = entry.file_name();
        let left = left.to_string_lossy();
        let half_written = left
            .strip_prefix(PARTIAL)
            .and_then(made_at)
            .is_some_and(|at| at + 86_400 < now);
        let half_deleted = left.strip_prefix(DELETING).and_then(made_at).is_some();
        if half_written || half_deleted {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The bytes of the files under a folder.
fn weight(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => weight(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Readies the folder of the backups, readable by its owner only when it is made here
/// (they hold the keys), and refuses to fill its disk.
fn ready(dir: &Path, data: &Path, copies: &Copies, now: u64) -> Result<(), String> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        owner_only(dir)?;
    }
    sweep(dir, now);
    let away: u64 = ["blobs/", "registry/"]
        .into_iter()
        .filter_map(|prefix| copies.listed(prefix).ok())
        .flat_map(|(listed, _)| listed)
        .filter(|(key, _)| in_folder(data, key).is_some_and(|path| !path.exists()))
        .map(|(_, size)| size)
        .sum();
    let needed = weight(&data.join("artifacts/blobs")) + weight(&data.join("registry")) + away;
    let free = runix_runner::protocol::MachineLoad::measure(dir).disk_available;
    // 0: not measured.
    if free > 0 && free < needed.saturating_add(ROOM) {
        return Err(format!(
            "{}: {free} bytes free, the files of the server take {needed}",
            dir.display()
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn owner_only(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("{}: {e}", dir.display()))
}

#[cfg(not(unix))]
fn owner_only(_dir: &Path) -> Result<(), String> {
    Ok(())
}

/// One backup, now: written aside, checked, named, then the oldest deleted.
async fn once(
    db: &runix_db::Db,
    data: &Path,
    copies: &Copies,
    backups: &Backups,
    now: u64,
) -> Result<String, String> {
    let (dir, from, places) = (backups.dir.clone(), data.to_owned(), copies.clone());
    tokio::task::spawn_blocking(move || ready(&dir, &from, &places, now))
        .await
        .map_err(|e| e.to_string())??;
    let name = name(now);
    let partial = backups.dir.join(format!("{PARTIAL}{name}"));
    // Made here: never the folder of another node backing up at the same second.
    std::fs::create_dir(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
    let made = async {
        owner_only(&partial)?;
        let made = make(db, data, &partial, copies).await?;
        let path = partial.clone();
        tokio::task::spawn_blocking(move || check(&path))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|problems| format!("not sound: {}", problems.join("; ")))?;
        std::fs::rename(&partial, backups.dir.join(&name))
            .map_err(|e| format!("{}: {e}", partial.display()))?;
        Ok::<_, String>(made)
    }
    .await;
    let made = match made {
        Ok(made) => made,
        Err(e) => {
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(partial)).await;
            return Err(e);
        }
    };
    for file in &made.lacking {
        tracing::warn!("backup {name} lacks {file}");
    }
    let (dir, keep) = (backups.dir.clone(), backups.keep);
    let gone = tokio::task::spawn_blocking(move || prune(&dir, keep, now))
        .await
        .map_err(|e| e.to_string());
    match gone {
        Ok(Ok(gone)) => tracing::info!(
            "backup {name}: {} tables, {} rows, {} files, {} bytes, checked; {} older deleted",
            made.tables,
            made.rows,
            made.files,
            made.bytes,
            gone.len()
        ),
        Ok(Err(e)) => tracing::warn!("backup {name} made, an older one is not deleted: {e}"),
        Err(e) => tracing::warn!("backup {name} made, the older ones are not deleted: {e}"),
    }
    Ok(name)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What a server knows of the backups it makes of itself.
#[derive(Default)]
pub(crate) struct Known {
    /// Why the last one failed, if it did.
    failed: Option<String>,
    /// When the newest there was made (seconds since 1970).
    newest: Option<u64>,
    /// Since when it makes them.
    since: Option<u64>,
}

impl Known {
    /// What is wrong with them, `every` how often one is due: the name of the alert, and
    /// why.
    pub(crate) fn alert(&self, every: Duration, now: u64) -> Option<(&'static str, String)> {
        if let Some(why) = &self.failed {
            return Some(("backup-failed", why.clone()));
        }
        let every = every.as_secs();
        let last = self.newest.or(self.since)?;
        // The time to make one, and to try again.
        let margin = every.min(3600) + 2 * AGAIN.as_secs();
        (now.saturating_sub(last) > every + margin).then(|| {
            let last = match self.newest {
                Some(at) => format!("the last backup is {}", name(at)),
                None => format!("no backup {} s after the server started", now - last),
            };
            (
                "backup-late",
                format!("{last}: one is due every {every} s, and none was made"),
            )
        })
    }
}

/// When the newest backup there was made, as `read` finds it, kept in `known`. The folder
/// may be on a disk that stopped answering: it is read apart from the threads that answer
/// requests, and `known` is not held meanwhile (the alerts and the overview read it).
async fn look(
    known: &std::sync::Mutex<Known>,
    read: impl FnOnce() -> Option<u64> + Send + 'static,
) -> Option<u64> {
    let newest = tokio::task::spawn_blocking(read).await.ok().flatten();
    if let Ok(mut known) = known.lock() {
        known.newest = newest;
    }
    newest
}

/// What is wrong now with the backups a server makes of itself, if something is.
pub(crate) fn alert(server: &Server) -> Option<(&'static str, String)> {
    let every = server.config.policy.backups.as_ref()?.every;
    server.backups.lock().ok()?.alert(every, now())
}

/// Backs the server up every `--backup-every`, as long as it is there.
pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(backups) = server.upgrade().and_then(|s| {
        s.db.as_ref()?;
        s.config.policy.backups.clone()
    }) else {
        return;
    };
    let every = backups.every.as_secs().max(1);
    runtime.spawn(async move {
        let newest = || {
            let dir = backups.dir.clone();
            move || {
                made_by(&dir, now())
                    .ok()
                    .and_then(|all| all.last().map(|(at, _)| *at))
            }
        };
        let mut due = {
            let Some(server) = crate::there(&server) else {
                return;
            };
            // Before the folder is read: were it never to answer, that is late too.
            if let Ok(mut known) = server.backups.lock() {
                known.since = Some(now());
            }
            // The first one: when the last one there says, or now.
            look(&server.backups, newest())
                .await
                .map_or(0, |at| at + every)
        };
        loop {
            let wait = Duration::from_secs(due.saturating_sub(now())).min(LOOK);
            tokio::time::sleep(wait).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            let at = now();
            // Worked out while the clock was ahead: never more than a period from now.
            due = due.min(at + every);
            if at < due {
                look(&server.backups, newest()).await;
                continue;
            }
            let Some(db) = &server.db else { break };
            let failed =
                match once(db, &server.config.data, server.store.copies(), &backups, at).await {
                    Ok(_) => {
                        due = at + every;
                        look(&server.backups, newest()).await;
                        None
                    }
                    Err(e) => {
                        due = at + every.min(AGAIN.as_secs());
                        tracing::error!("backup failed: {e}");
                        let last = look(&server.backups, newest()).await.map_or_else(
                            || "none yet".to_owned(),
                            |at| format!("the last is {}", name(at)),
                        );
                        Some(format!("the last backup failed ({last}): {e}"))
                    }
                };
            if let Ok(mut known) = server.backups.lock() {
                known.failed = failed;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_is_named_after_its_time_and_read_back() {
        assert_eq!(name(0), "runix-19700101T000000Z");
        assert_eq!(name(951_782_400), "runix-20000229T000000Z");
        assert_eq!(name(1_796_341_200), "runix-20261203T234000Z");
        for at in [0, 951_782_399, 951_782_400, 1_796_341_200, 4_102_444_799] {
            assert_eq!(made_at(&name(at)), Some(at));
        }
        for other in [
            "runix-",
            "runix-2026-12-02",
            "runix-20261332T000000Z",
            "runix-20261203T234000Z.old",
            "runix-20261203 234000Z",
            "notes",
        ] {
            assert_eq!(made_at(other), None, "{other}");
        }
    }

    #[test]
    fn only_the_oldest_backups_are_deleted_never_another_folder() {
        let dir = std::env::temp_dir().join(format!("runix-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let day = 86_400;
        for at in [day, 2 * day, 3 * day] {
            std::fs::create_dir_all(dir.join(name(at)).join("database")).unwrap();
        }
        // By hand, or being written: not its own to delete.
        for other in ["runix-before-upgrade", ".partial-runix-19700105T000000Z"] {
            std::fs::create_dir_all(dir.join(other)).unwrap();
        }
        let now = 4 * day;
        assert_eq!(prune(&dir, 2, now).unwrap(), [dir.join(name(day))]);
        assert_eq!(kept(&dir).unwrap().len(), 2);
        // The newest always stays.
        assert_eq!(prune(&dir, 0, now).unwrap(), [dir.join(name(2 * day))]);
        assert_eq!(kept(&dir).unwrap(), [(3 * day, dir.join(name(3 * day)))]);
        // One left half written goes a day later.
        sweep(&dir, 5 * day);
        assert!(dir.join(".partial-runix-19700105T000000Z").exists());
        sweep(&dir, 6 * day);
        assert!(!dir.join(".partial-runix-19700105T000000Z").exists());
        assert!(dir.join("runix-before-upgrade").exists());
        assert!(kept(&dir.join("missing")).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("runix-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_backup_dated_in_the_future_neither_counts_nor_goes() {
        let dir = folder("future-backup");
        let day = 86_400;
        for at in [day, 2 * day, 90 * day] {
            std::fs::create_dir_all(dir.join(name(at))).unwrap();
        }
        // The newest made by now is that of the second day: the next is due after it.
        assert_eq!(made_by(&dir, 3 * day).unwrap().last().unwrap().0, 2 * day);
        // One kept: that one, not the one of the clock that was ahead.
        assert_eq!(prune(&dir, 1, 3 * day).unwrap(), [dir.join(name(day))]);
        let left: Vec<u64> = kept(&dir).unwrap().into_iter().map(|(at, _)| at).collect();
        assert_eq!(left, [2 * day, 90 * day]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_backup_half_deleted_is_not_one_any_more_and_goes_with_the_next() {
        let dir = folder("half-deleted");
        let left = dir.join(format!("{DELETING}{}", name(86_400)));
        std::fs::create_dir_all(left.join("database")).unwrap();
        std::fs::create_dir_all(dir.join(".deleting-notes")).unwrap();
        assert!(kept(&dir).unwrap().is_empty());
        sweep(&dir, 86_400);
        assert!(!left.exists());
        assert!(dir.join(".deleting-notes").exists(), "not its own");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A backup in `dir`, of one table of two rows, whose manifest says `sums` or not.
    fn write_backup(dir: &Path, sums: Option<bool>) {
        std::fs::create_dir_all(dir.join("database")).unwrap();
        let mut manifest = serde_json::json!({
            "format": 1, "migrations": [1], "tables": [["things", 2]],
        });
        if let Some(sums) = sums {
            manifest["sums"] = sums.into();
        }
        std::fs::write(dir.join("database/manifest.json"), manifest.to_string()).unwrap();
        std::fs::write(
            dir.join("database/things.jsonl"),
            "{\"id\":1}\n{\"id\":2}\n",
        )
        .unwrap();
    }

    #[test]
    fn a_backup_without_its_checksums_is_of_an_older_runix_only_when_nothing_says_otherwise() {
        let dir = folder("no-sums");
        let missing = |input: &Path| {
            let problems = check(input).err().unwrap();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(
                problems[0].starts_with("SHA256SUMS: missing"),
                "{problems:?}"
            );
        };
        // Made by hand by an older RUNIX: sound, its files not checked.
        let older = dir.join("before-upgrade");
        write_backup(&older, None);
        let checked = check(&older).unwrap_or_else(|p| panic!("{p:?}"));
        assert_eq!((checked.sums, checked.tables, checked.rows), (false, 1, 2));
        // Its manifest says it had them.
        let partly = dir.join("partly-deleted");
        write_backup(&partly, Some(true));
        missing(&partly);
        // Made by a server of itself: it always had them, whatever its manifest says.
        let automatic = dir.join(name(86_400));
        write_backup(&automatic, None);
        missing(&automatic);
        // Whole, it is sound.
        write_sums(&partly).unwrap();
        assert!(check(&partly).is_ok_and(|c| c.sums && c.files == 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rows_of_a_table_are_counted_and_the_first_that_is_not_one_is_named() {
        let dir = folder("rows");
        write_backup(&dir, None);
        let things = dir.join("database/things.jsonl");
        std::fs::write(&things, "{\"id\":1}\n\n").unwrap();
        assert_eq!(
            check(&dir).err().unwrap(),
            ["database/things.jsonl: 1 rows, 2 announced"]
        );
        std::fs::write(&things, "{\"id\":1}\n{\"id\":\n{\n").unwrap();
        assert_eq!(
            check(&dir).err().unwrap(),
            ["database/things.jsonl: line 2 is not a row"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_alerts_are_read_while_the_folder_of_the_backups_is() {
        let known = std::sync::Arc::new(std::sync::Mutex::new(Known::default()));
        let read = {
            let known = known.clone();
            // An alert asked for while the folder does not answer.
            move || known.try_lock().is_ok().then_some(86_400)
        };
        assert_eq!(look(&known, read).await, Some(86_400));
        assert_eq!(known.lock().unwrap().newest, Some(86_400));
    }

    #[test]
    #[cfg(unix)]
    fn a_table_larger_than_the_memory_is_read_a_line_at_a_time() {
        let dir = folder("large-table");
        write_backup(&dir, None);
        let things = dir.join("database/things.jsonl");
        std::fs::write(&things, "{\"id\":1}\nnot a row\n").unwrap();
        // 4 TB of nothing after them: read whole, it would not fit.
        std::fs::File::options()
            .write(true)
            .open(&things)
            .unwrap()
            .set_len(4 << 40)
            .unwrap();
        assert_eq!(
            check(&dir).err().unwrap(),
            ["database/things.jsonl: line 2 is not a row"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_last_backup_too_old_is_an_alert() {
        let day = Duration::from_secs(86_400);
        let started = 1_796_341_200;
        let mut known = Known {
            since: Some(started),
            ..Known::default()
        };
        assert_eq!(Known::default().alert(day, started), None);
        // Awaited since the server started; then since the newest there.
        assert_eq!(known.alert(day, started + 86_400), None);
        let (alert, why) = known.alert(day, started + 2 * 86_400).unwrap();
        assert_eq!(alert, "backup-late");
        assert!(why.starts_with("no backup 172800 s after"), "{why}");
        known.newest = Some(started + 86_400);
        assert_eq!(known.alert(day, started + 2 * 86_400), None);
        let (alert, why) = known.alert(day, started + 3 * 86_400).unwrap();
        assert_eq!(alert, "backup-late");
        assert!(why.contains("runix-20261204T234000Z"), "{why}");
        // A failure says more.
        known.failed = Some("the last backup failed".into());
        assert_eq!(
            known.alert(day, started + 3 * 86_400).unwrap().0,
            "backup-failed"
        );
    }
}
