//! `runix backup` and `runix restore`: the database and the files of a server.

use std::path::Path;
use std::process::ExitCode;

use runix_api::backups::{Checked, KEYS, SUMS, check, copy_tree};

use crate::Paint;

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

/// `runix backup`.
pub fn backup(
    database_url: Option<String>,
    data: &Path,
    output: &Path,
    copies: &runix_artifacts::Copies,
    paint: &Paint,
) -> ExitCode {
    let Some(url) = database(database_url, paint) else {
        return ExitCode::FAILURE;
    };
    let made = runtime().block_on(async {
        let db = runix_db::Db::connect(&url)
            .await
            .map_err(|e| format!("database: {e}"))?;
        runix_api::backups::make(&db, data, output, copies).await
    });
    match made {
        Ok(made) => {
            backed_up(output, &made, paint);
            println!(
                "{}",
                paint.dim("it holds the keys of the secrets and of the releases: keep it as safe as they are")
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// Says what a backup holds.
fn backed_up(output: &Path, made: &runix_api::backups::Made, paint: &Paint) {
    println!(
        "{} backup in {}: {} tables, {} rows; {} files, {} bytes",
        paint.ok("✓"),
        output.display(),
        made.tables,
        made.rows,
        made.files,
        made.bytes
    );
    for file in &made.lacking {
        eprintln!("{} it lacks {file}", paint.err("!"));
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
    backup: Option<(&Path, &runix_artifacts::Copies)>,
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
    if let Some((output, copies)) = backup {
        if plan.applied.is_empty() {
            println!("a new database: nothing to back up");
        } else {
            let made = runtime.block_on(async {
                let db = runix_db::Db::connect_as_is(&url)
                    .await
                    .map_err(|e| format!("database: {e}"))?;
                runix_api::backups::make(&db, data, output, copies).await
            });
            match made {
                Ok(made) => backed_up(output, &made, paint),
                Err(e) => {
                    eprintln!("{} backup: {e}: nothing was changed", paint.err("✗"));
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
            if let Some((output, _)) = backup {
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
