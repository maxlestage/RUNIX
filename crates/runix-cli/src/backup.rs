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
    // The files: the artifacts, and the keys without which the secrets and the
    // signatures are lost.
    let files = (|| -> std::io::Result<(u64, u64)> {
        let (mut files, mut bytes) = copy_tree(
            &data.join("artifacts/blobs"),
            &output.join("data/artifacts/blobs"),
        )?;
        let (crates, crate_bytes) =
            copy_tree(&data.join("registry"), &output.join("data/registry"))?;
        files += crates;
        bytes += crate_bytes;
        for key in KEYS {
            let from = data.join(key);
            if from.exists() {
                std::fs::create_dir_all(output.join("data"))?;
                bytes += std::fs::copy(&from, output.join("data").join(key))?;
                files += 1;
            }
        }
        Ok((files, bytes))
    })();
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
