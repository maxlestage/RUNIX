//! The files a workflow includes, read here: those of its repository as they are in the
//! folder, those of others with the Git of the user, and what it opens.

use std::path::{Path, PathBuf};
use std::process::Command;

use runix_workflow::Error;
use runix_workflow::include::{self, Elsewhere};

/// The text of the workflow of `file` with those of the files it includes.
pub fn whole(file: &Path, source: &str) -> Result<String, Error> {
    if !include::wanted(source) {
        return Ok(source.to_owned());
    }
    let root = root(file);
    let dir = std::env::temp_dir().join(format!("runix-include-{}", std::process::id()));
    let mut others = Elsewhere::new(dir.clone(), |dir: &Path, args: &[&str], _| git(dir, args));
    let whole = include::bundle(source, &mut |asked| match asked.repository {
        Some(_) => others.read(asked),
        None => {
            let path = root.join(&asked.file);
            std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
    whole
}

/// The root of the repository of a file; without Git, the folder that has its `.runix`, or
/// this one.
fn root(file: &Path) -> PathBuf {
    let folder = match file.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    if let Ok(top) = git(folder, &["rev-parse", "--show-toplevel"]) {
        return PathBuf::from(top.trim_end_matches(['\n', '\r']));
    }
    match folder.file_name() {
        Some(name) if name == ".runix" => folder.join(".."),
        _ => PathBuf::from("."),
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    let said = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    if out.status.success() {
        Ok(said(&out.stdout))
    } else {
        Err(said(&out.stderr).trim().to_owned())
    }
}
