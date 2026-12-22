//! The backups of a server: its database (every table) and its files (the artifacts,
//! the registries, the keys), in a folder with the SHA-256 of each file.
//!
//! `runix backup` makes one, `runix restore --check` checks one. A server started with
//! `--backup-dir` makes one of itself every `--backup-every`: written aside, checked,
//! then given its name (`runix-20261222T030000Z`), so that a folder of that name is
//! always a whole, sound backup; the oldest beyond `--backup-keep` are deleted once a
//! new one is there, never otherwise. When one is due is read from the names: a server
//! started again does not start over. A failure is said in the log of the server and is
//! an alert until a backup succeeds. In a cluster, the leader makes them.

use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::Server;

/// The files of a server worth keeping: its artifacts and its keys.
pub const KEYS: [&str; 2] = ["secrets.key", "signing.key"];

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

/// Checks a backup without restoring anything: each file against its `SHA256SUMS`
/// (none missing, none damaged, none added), each table against the rows its manifest
/// announces, each artifact file against the SHA-256 it is named after. Every problem
/// found, when there is one.
pub fn check(input: &Path) -> Result<Checked, Vec<String>> {
    let mut problems = Vec::new();
    let mut files = 0;
    let mut sums = true;
    match std::fs::read_to_string(input.join(SUMS)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && input.join("database").is_dir() => {
            sums = false;
        }
        Err(e) => problems.push(format!("{SUMS}: {e}")),
        Ok(text) => {
            let mut listed = Vec::new();
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let Some((sha256, path)) = line.split_once("  ") else {
                    problems.push(format!("{SUMS}: `{line}` is not a line of checksums"));
                    continue;
                };
                listed.push(path.to_owned());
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
            for path in present.iter().filter(|p| *p != SUMS && !listed.contains(p)) {
                problems.push(format!("{path}: not in {SUMS}, added after the backup"));
            }
        }
    }
    // The tables and the rows the manifest announces.
    let (mut tables, mut rows) = (0, 0u64);
    let manifest = input.join("database/manifest.json");
    let announced: Vec<(String, u64)> = match std::fs::read_to_string(&manifest)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|e| e.to_string()))
    {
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
        match std::fs::read_to_string(input.join(&path)) {
            Err(e) => problems.push(format!("{path}: {e}")),
            Ok(text) => {
                let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
                if let Some(n) = lines
                    .iter()
                    .position(|l| serde_json::from_str::<serde_json::Value>(l).is_err())
                {
                    problems.push(format!("{path}: line {} is not a row", n + 1));
                } else if lines.len() as u64 != *count {
                    problems.push(format!("{path}: {} rows, {count} announced", lines.len()));
                } else {
                    tables += 1;
                    rows += count;
                }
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

/// What a backup holds, once made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Made {
    pub tables: usize,
    pub rows: u64,
    pub files: u64,
    pub bytes: u64,
}

/// Makes a backup of the database and of the files in `data` into `output` (new, or
/// empty). The server may keep running.
pub async fn make(db: &runix_db::Db, data: &Path, output: &Path) -> Result<Made, String> {
    // The database first: a file it references is there already, and one received since
    // is only one more.
    let manifest = db.backup(&output.join("database")).await?;
    let (from, to) = (data.to_owned(), output.to_owned());
    let (files, bytes) = tokio::task::spawn_blocking(move || {
        let counted = files(&from, &to)?;
        write_sums(&to)?;
        Ok(counted)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e: std::io::Error| format!("{}: {e}", data.display()))?;
    Ok(Made {
        tables: manifest.tables.len(),
        rows: manifest.tables.iter().map(|(_, n)| n).sum(),
        files,
        bytes,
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

/// Deletes the oldest backups beyond the `keep` newest; those deleted.
fn prune(dir: &Path, keep: usize) -> std::io::Result<Vec<PathBuf>> {
    let mut all = kept(dir)?;
    all.truncate(all.len().saturating_sub(keep.max(1)));
    let mut gone = Vec::new();
    for (_, path) in all {
        std::fs::remove_dir_all(&path)?;
        gone.push(path);
    }
    Ok(gone)
}

/// Deletes what a server killed during a backup left, a day after it began (another
/// node may be writing a newer one).
fn sweep(dir: &Path, now: u64) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let left = entry.file_name();
        let left = left.to_string_lossy();
        if left
            .strip_prefix(PARTIAL)
            .and_then(made_at)
            .is_some_and(|at| at + 86_400 < now)
        {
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
fn ready(dir: &Path, data: &Path, now: u64) -> Result<(), String> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        owner_only(dir)?;
    }
    sweep(dir, now);
    let needed = weight(&data.join("artifacts/blobs")) + weight(&data.join("registry"));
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
    backups: &Backups,
    now: u64,
) -> Result<String, String> {
    let (dir, from) = (backups.dir.clone(), data.to_owned());
    tokio::task::spawn_blocking(move || ready(&dir, &from, now))
        .await
        .map_err(|e| e.to_string())??;
    let name = name(now);
    let partial = backups.dir.join(format!("{PARTIAL}{name}"));
    // Made here: never the folder of another node backing up at the same second.
    std::fs::create_dir(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
    let made = async {
        owner_only(&partial)?;
        let made = make(db, data, &partial).await?;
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
    let (dir, keep) = (backups.dir.clone(), backups.keep);
    let gone = tokio::task::spawn_blocking(move || prune(&dir, keep))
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
        // The first one: when the last one there says, or now.
        let mut due = kept(&backups.dir)
            .ok()
            .and_then(|all| all.last().map(|(at, _)| at + every))
            .unwrap_or(0);
        loop {
            let wait = Duration::from_secs(due.saturating_sub(now())).min(LOOK);
            tokio::time::sleep(wait).await;
            let Some(server) = server.upgrade() else {
                break;
            };
            let at = now();
            if at < due {
                continue;
            }
            let Some(db) = &server.db else { break };
            let failed = match once(db, &server.config.data, &backups, at).await {
                Ok(_) => {
                    due = at + every;
                    None
                }
                Err(e) => {
                    due = at + every.min(AGAIN.as_secs());
                    tracing::error!("backup failed: {e}");
                    let last = kept(&backups.dir)
                        .ok()
                        .and_then(|all| all.last().map(|(at, _)| name(*at)))
                        .map_or_else(|| "none yet".to_owned(), |n| format!("the last is {n}"));
                    Some(format!("the last backup failed ({last}): {e}"))
                }
            };
            if let Ok(mut said) = server.backup_failed.lock() {
                *said = failed;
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
        assert_eq!(prune(&dir, 2).unwrap(), [dir.join(name(day))]);
        assert_eq!(kept(&dir).unwrap().len(), 2);
        // The newest always stays.
        assert_eq!(prune(&dir, 0).unwrap(), [dir.join(name(2 * day))]);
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
}
