//! `checkout`: the files of the project, copied into the working directory of a job.
//!
//! In a Git repository, the files Git knows (tracked, or new and not ignored); anywhere
//! else, every file but `.git`, `target` and `.runix`, except the plugins of the
//! project (`.runix/plugins`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Folders never copied when the project is not a Git repository.
const SKIPPED: [&str; 3] = [".git", "target", ".runix"];

/// Every file under `dir`, recursively, skipping [`SKIPPED`] folders.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if !SKIPPED.iter().any(|s| entry.file_name() == *s) {
                found.extend(walk(&path));
            }
        } else if kind.is_file() {
            found.push(path);
        }
    }
    found
}

/// The files Git knows in `project`, if it is a Git repository.
fn git_files(project: &Path) -> Option<Vec<PathBuf>> {
    let output = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(project)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        output
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| project.join(String::from_utf8_lossy(p).as_ref()))
            // A file deleted but not committed yet is not copied, nor the runs.
            .filter(|p| p.is_file() && !is_run_output(project, p))
            .collect(),
    )
}

/// The logs and artifacts of the runs, never copied into a job.
fn is_run_output(project: &Path, path: &Path) -> bool {
    [crate::RUNS_DIR, crate::ARTIFACTS_DIR, runix_cache::DIR]
        .iter()
        .any(|dir| path.starts_with(project.join(dir)))
}

/// The files of the project that a job sees.
pub fn files(project: &Path) -> Vec<PathBuf> {
    git_files(project).unwrap_or_else(|| {
        let mut files = walk(project);
        files.extend(walk(&project.join(runix_plugin::PROJECT_DIR)));
        files
    })
}

/// Copies the project into `workdir`; returns the number of files copied.
pub fn copy_project(project: &Path, workdir: &Path) -> std::io::Result<usize> {
    let files = files(project);
    for file in &files {
        let inside = file.strip_prefix(project).map_err(std::io::Error::other)?;
        let target = workdir.join(inside);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(file, &target)?;
    }
    Ok(files.len())
}
