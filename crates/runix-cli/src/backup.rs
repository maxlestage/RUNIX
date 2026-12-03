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
    let files = files(data, output);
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
            match files(data, output) {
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
