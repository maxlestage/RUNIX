//! The folders a job keeps (`cache: { directories }`), shared through the server: before
//! the job, the archive of its key the server keeps (or else its newest), of its branch
//! or else of its fallback branch, is fetched when this machine has not that key; once it passed, the archive it kept is sent to
//! the server, unless the server had that key already. Never sent for a pull request
//! from a fork, whose jobs only read them. On the server they are encrypted with the key
//! of their repository the server gives with the job (AES-256-GCM, a chunk at a time):
//! encrypted here before they are sent, opened here once fetched; without that key they
//! are not shared.

use std::path::{Path, PathBuf};

use runix_executor::folders::{self, Meta};
use runix_workflow::Folders;

use crate::Client;
use crate::protocol::{Assignment, FolderArchive, Task};

/// What was learned before the job, for after it.
pub(crate) struct Shared {
    place: PathBuf,
    meta: Meta,
    /// The server keeps the archive of this very key.
    on_server: bool,
    read_only: bool,
    /// The key of the folders of its repository on the server.
    key: Option<runix_secrets::Value>,
}

fn megabytes(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{:.1} kB", bytes as f64 / 1e3)
    } else {
        format!("{:.1} MB", bytes as f64 / 1e6)
    }
}

pub(crate) fn before(
    client: &Client,
    assignment: &Assignment,
    folders: &Folders,
    project: &Path,
    cache: &Path,
    say: &dyn Fn(String),
) -> Shared {
    let job = &assignment.job.id;
    let place = folders::place(cache, job, folders.branch.as_deref());
    let meta = folders::key(folders, job, project);
    let mut shared = Shared {
        place,
        meta,
        on_server: false,
        read_only: folders.read_only,
        key: assignment.folders_key.clone(),
    };
    let Some(key) = shared.key.clone() else {
        say("shared cache: the server gave no key for the folders of this repository: they are not shared".into());
        return shared;
    };
    let found = match client.folders(assignment.task, &shared.meta.key) {
        Ok(Some(found)) => found,
        Ok(None) => return shared,
        Err(e) => {
            say(format!("shared cache: the folders were not asked for: {e}"));
            return shared;
        }
    };
    // Of another branch (the fallback), it is kept again for this one.
    shared.on_server = found.meta.key == shared.meta.key && found.branch == folders.branch;
    let into = folders::place(cache, job, found.branch.as_deref());
    // This machine has it already, or has the very key.
    if folders::archive(&into, &found.meta.key).is_file()
        || folders::archive(&shared.place, &shared.meta.key).is_file()
    {
        return shared;
    }
    let mut from = found.machine.clone().unwrap_or("another machine".into());
    if let Some(branch) = found
        .branch
        .as_deref()
        .filter(|_| found.branch != folders.branch)
    {
        from.push_str(&format!(" for branch {branch}"));
    }
    let fetched = (|| -> Result<(), String> {
        let sealed = folders::partial(&into, &found.meta.key)?;
        let clear = folders::partial(&into, &found.meta.key)?;
        let opened = client
            .folder_file(assignment.task, &found.sha256, &sealed)
            .map_err(|e| e.to_string())
            .and_then(|_| runix_secrets::files::decrypt(&key.0, &sealed, &clear));
        let _ = std::fs::remove_file(&sealed);
        opened
            .and_then(|()| folders::adopt(&into, &found.meta, &clear))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&clear);
            })
    })();
    say(match fetched {
        Ok(()) => format!(
            "shared cache: the server keeps the folders of this job (key {}, kept by {from}, {}): fetched and decrypted",
            found.meta.key,
            megabytes(found.size)
        ),
        Err(e) => format!("shared cache: the folders were not fetched: {e}"),
    });
    shared
}

/// Once the job passed: the archive it kept, sent to the server.
pub(crate) fn after(client: &Client, task: Task, shared: &Shared, say: &dyn Fn(String)) {
    let archive = folders::archive(&shared.place, &shared.meta.key);
    let Some(key) = &shared.key else { return };
    if shared.read_only || shared.on_server || !archive.is_file() {
        return;
    }
    // Encrypted with the key of its repository, then sent.
    let sealed = match folders::partial(&shared.place, &shared.meta.key) {
        Ok(sealed) => sealed,
        Err(e) => return say(format!("shared cache: the folders were not sent: {e}")),
    };
    let sent = (|| -> Result<(u64, Vec<String>), String> {
        runix_secrets::files::encrypt(&key.0, &archive, &sealed)?;
        let archive = &sealed;
        let (sha256, size) = digest(archive)?;
        let missing = client
            .missing(std::slice::from_ref(&sha256))
            .map_err(|e| e.to_string())?;
        if !missing.is_empty() {
            client.upload(&sha256, archive).map_err(|e| e.to_string())?;
        }
        let forgotten = client
            .keep_folders(
                task,
                &FolderArchive {
                    meta: shared.meta.clone(),
                    sha256,
                    size,
                    machine: None,
                    branch: None,
                },
            )
            .map_err(|e| e.to_string())?;
        Ok((size, forgotten))
    })();
    let _ = std::fs::remove_file(&sealed);
    match sent {
        Ok((size, forgotten)) => {
            say(format!(
                "shared cache: the folders of key {} sent to the server ({}, encrypted with the key of the repository), for the other machines",
                shared.meta.key,
                megabytes(size)
            ));
            for gone in forgotten {
                say(format!("shared cache: the server forgot {gone}"));
            }
        }
        Err(e) => say(format!("shared cache: the folders were not sent: {e}")),
    }
}

fn digest(path: &Path) -> Result<(String, u64), String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hash = sha2::Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    Ok((
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect(),
        size,
    ))
}
