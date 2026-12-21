//! `runix backup` and `runix restore`: the database and the files of a server.

use std::path::Path;
use std::process::ExitCode;

use crate::Paint;

/// The files of a server worth keeping: its artifacts and its keys.
const KEYS: [&str; 2] = ["secrets.key", "signing.key"];

fn database(given: Option<String>, paint: &Paint) -> Option<String> {
    let url = given
        .or_else(|| std::env::var("RUNIX_DATABASE_URL").ok())
        .filter(|u| !u.is_empty());
    if url.is_none() {
        eprintln!(
            "{} a database is needed: --database or RUNIX_DATABASE_URL",
            paint.err("✗")
        );
    }
    url
}

/// Copies the files under `from` into `to`, keeping their paths; how many, and bytes.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<(u64, u64)> {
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
            bytes += std::fs::copy(entry.path(), &target)?;
            files += 1;
        }
    }
    Ok((files, bytes))
}

/// The checksums of a backup, as `sha256sum -c` reads them.
const SUMS: &str = "SHA256SUMS";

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

/// Says what a check found.
fn said(input: &Path, checked: &Result<Checked, Vec<String>>, paint: &Paint) {
    match checked {
        Ok(c) => println!(
            "{} backup {} is sound: {}, {} tables, {} rows, {} artifact files, keys: {}",
            paint.ok("✓"),
            input.display(),
            if c.sums {
                format!("{} files as their SHA-256 say", c.files)
            } else {
                format!("no {SUMS} (made by an older RUNIX): its files are not checked")
            },
            c.tables,
            c.rows,
            c.blobs,
            if c.keys.is_empty() {
                "none".to_owned()
            } else {
                c.keys.join(", ")
            }
        ),
        Err(problems) => {
            eprintln!(
                "{} backup {} is not sound ({} problems):",
                paint.err("✗"),
                input.display(),
                problems.len()
            );
            for problem in problems {
                eprintln!("  - {problem}");
            }
        }
    }
}

/// `runix restore --check`: a backup checked, nothing restored.
pub fn check_only(input: &Path, paint: &Paint) -> ExitCode {
    let checked = check(input);
    said(input, &checked, paint);
    if checked.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime")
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

/// `runix backup`.
pub fn backup(database_url: Option<String>, data: &Path, output: &Path, paint: &Paint) -> ExitCode {
    let Some(url) = database(database_url, paint) else {
        return ExitCode::FAILURE;
    };
    let result = runtime().block_on(async {
        let db = runix_db::Db::connect(&url)
            .await
            .map_err(|e| format!("database: {e}"))?;
        db.backup(&output.join("database")).await
    });
    let manifest = match result {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let files = files(data, output).and_then(|counted| write_sums(output).map(|_| counted));
    match files {
        Ok((files, bytes)) => {
            let rows: u64 = manifest.tables.iter().map(|(_, n)| n).sum();
            println!(
                "{} backup in {}: {} tables, {rows} rows; {files} files, {bytes} bytes",
                paint.ok("✓"),
                output.display(),
                manifest.tables.len()
            );
            println!(
                "{}",
                paint.dim("it holds the keys of the secrets and of the releases: keep it as safe as they are")
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {}: {e}", paint.err("✗"), data.display());
            ExitCode::FAILURE
        }
    }
}

/// `runix restore`.
pub fn restore(database_url: Option<String>, data: &Path, input: &Path, paint: &Paint) -> ExitCode {
    let Some(url) = database(database_url, paint) else {
        return ExitCode::FAILURE;
    };
    // A damaged backup is not restored: nothing is written.
    let checked = check(input);
    said(input, &checked, paint);
    if checked.is_err() {
        return ExitCode::FAILURE;
    }
    // Other keys there would make the restored secrets and signatures unreadable.
    for key in KEYS {
        let (theirs, ours) = (input.join("data").join(key), data.join(key));
        if ours.exists()
            && theirs.exists()
            && std::fs::read(&ours).ok() != std::fs::read(&theirs).ok()
        {
            eprintln!(
                "{} {} already holds another {key}: restore into a new folder",
                paint.err("✗"),
                data.display()
            );
            return ExitCode::FAILURE;
        }
    }
    let result = runtime().block_on(async {
        let db = runix_db::Db::connect(&url)
            .await
            .map_err(|e| format!("database: {e}"))?;
        db.restore(&input.join("database")).await
    });
    let manifest = match result {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    match copy_tree(&input.join("data"), data) {
        Ok((files, bytes)) => {
            let rows: u64 = manifest.tables.iter().map(|(_, n)| n).sum();
            println!(
                "{} restored: {} tables, {rows} rows; {files} files, {bytes} bytes in {}",
                paint.ok("✓"),
                manifest.tables.len(),
                data.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {}: {e}", paint.err("✗"), data.display());
            ExitCode::FAILURE
        }
    }
}

/// `runix server upgrade`: the migrations of this version applied to the database of a
/// server, after a backup of it; never on a database a later RUNIX wrote, nor while a
/// server is connected to it.
pub fn upgrade(
    database_url: Option<String>,
    data: &Path,
    backup: Option<&Path>,
    check: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(url) = database(database_url, paint) else {
        return ExitCode::FAILURE;
    };
    let runtime = runtime();
    let plan = match runtime.block_on(runix_db::upgrade_plan(&url)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{} database: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let known = runix_db::known_migrations().len();
    println!(
        "PostgreSQL {}: {} migrations applied, {known} in RUNIX {}",
        plan.postgres,
        plan.applied.len(),
        env!("CARGO_PKG_VERSION")
    );
    if !plan.unknown.is_empty() {
        eprintln!(
            "{} migrations {:?} come from a later RUNIX: this version is older than the database, run the later one",
            paint.err("✗"),
            plan.unknown
        );
        return ExitCode::FAILURE;
    }
    if plan.pending.is_empty() {
        println!("{} up to date: nothing to do", paint.ok("✓"));
        return ExitCode::SUCCESS;
    }
    println!("to apply:");
    for (version, description) in &plan.pending {
        println!("  {version:04} {description}");
    }
    if check {
        println!("{}", paint.dim("--check: nothing was changed"));
        return ExitCode::SUCCESS;
    }
    if plan.servers > 0 {
        eprintln!(
            "{} {} connections of a RUNIX server are open on the database: stop every server (every node) first, then upgrade",
            paint.err("✗"),
            plan.servers
        );
        return ExitCode::FAILURE;
    }
    if let Some(output) = backup {
        if plan.applied.is_empty() {
            println!("a new database: nothing to back up");
        } else {
            let manifest = runtime.block_on(async {
                let db = runix_db::Db::connect_as_is(&url)
                    .await
                    .map_err(|e| format!("database: {e}"))?;
                db.backup(&output.join("database")).await
            });
            let manifest = match manifest {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("{} backup: {e}: nothing was changed", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            match files(data, output).and_then(|counted| write_sums(output).map(|_| counted)) {
                Ok((files, bytes)) => {
                    let rows: u64 = manifest.tables.iter().map(|(_, n)| n).sum();
                    println!(
                        "{} backup in {}: {} tables, {rows} rows; {files} files, {bytes} bytes",
                        paint.ok("✓"),
                        output.display(),
                        manifest.tables.len()
                    );
                }
                Err(e) => {
                    eprintln!(
                        "{} backup: {}: {e}: nothing was changed",
                        paint.err("✗"),
                        data.display()
                    );
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    match runtime.block_on(runix_db::upgrade(&url, None)) {
        Ok(applied) => {
            println!(
                "{} {} migrations applied: the database is at the schema of RUNIX {}",
                paint.ok("✓"),
                applied.len(),
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} upgrade: {e}", paint.err("✗"));
            if let Some(output) = backup {
                eprintln!(
                    "{}",
                    paint.dim(&format!(
                        "the backup in {} restores the database as it was (runix restore)",
                        output.display()
                    ))
                );
            }
            ExitCode::FAILURE
        }
    }
}
