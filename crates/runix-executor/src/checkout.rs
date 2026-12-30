//! `checkout`: the files of the project, copied into the working directory of a job.
//!
//! In a Git repository, the files Git knows (tracked, or new and not ignored), those of
//! its submodules too; anywhere else, every file but `.git`, `target` and `.runix`, except the plugins of the
//! project (`.runix/plugins`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::inside;

/// Folders never copied when the project is not a Git repository.
const SKIPPED: [&str; 3] = [".git", "target", ".runix"];

/// Every file under `dir`, recursively, skipping [`SKIPPED`] folders.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    entries(dir, false)
}

/// As [`walk`], its links too, none of them followed.
pub(crate) fn walk_with_links(dir: &Path) -> Vec<PathBuf> {
    entries(dir, true)
}

fn entries(dir: &Path, links: bool) -> Vec<PathBuf> {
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
                found.extend(self::entries(&path, links));
            }
        } else if kind.is_file() || links && kind.is_symlink() {
            found.push(path);
        }
    }
    found
}

/// A name as Git gives it: any bytes, where the system takes them.
fn named(name: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(name).into()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(name).into_owned().into()
    }
}

/// A path of this machine, its folders apart by `/`: on Windows a `\` is what separates
/// them; anywhere else it is a letter of a name like the others.
pub(crate) fn slashes(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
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
    let mut files = Vec::new();
    for name in output.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = project.join(named(name));
        // A file deleted but not committed yet is not copied, nor the runs.
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if is_run_output(project, &path) {
            continue;
        }
        if !meta.is_dir() {
            files.push(path);
        } else if !name.ends_with(b"/") && path.join(".git").exists() {
            // A submodule, checked out (a repository beside the project ends with `/`).
            files.extend(git_files(&path).unwrap_or_default());
        }
    }
    Some(files)
}

/// The logs and artifacts of the runs, never copied into a job.
fn is_run_output(project: &Path, path: &Path) -> bool {
    [crate::RUNS_DIR, crate::ARTIFACTS_DIR, runix_cache::DIR]
        .iter()
        .any(|dir| path.starts_with(project.join(dir)))
}

/// The files (and the links) of the project that a job sees.
pub fn files(project: &Path) -> Vec<PathBuf> {
    git_files(project).unwrap_or_else(|| {
        let mut files = walk(project);
        files.extend(walk(&project.join(runix_plugin::PROJECT_DIR)));
        files
    })
}

/// Copies the project into `workdir`; the files copied, from there. Through no
/// link: neither one a step made in the workspace, that would have it write elsewhere on
/// the machine, nor one of the project, that is copied as the link it is.
///
/// One that leads out of the project is copied as the file it leads to when the project
/// is the folder of who runs it (`runix pipeline run` in a part of a repository); it
/// stays a link when it was `cloned` by an agent: whoever wrote it is not to have the
/// files of the agent read.
pub fn copy_project(project: &Path, workdir: &Path, cloned: bool) -> std::io::Result<Vec<PathBuf>> {
    let _placing = runix_toolchains::placing();
    let files = files(project);
    let mut copied = Vec::with_capacity(files.len());
    for file in &files {
        let relative = file.strip_prefix(project).map_err(std::io::Error::other)?;
        if file.symlink_metadata()?.file_type().is_symlink() {
            let target = inside::place_of_link(workdir, relative)?;
            if !link(file, &target, project, cloned)? {
                continue;
            }
        } else {
            inside::copy(file, &inside::place(workdir, relative)?)?;
        }
        copied.push(relative.to_path_buf());
    }
    Ok(copied)
}

#[cfg(unix)]
fn link(file: &Path, target: &Path, project: &Path, cloned: bool) -> std::io::Result<bool> {
    if !cloned
        && let (Ok(real), Ok(project)) = (fs::canonicalize(file), fs::canonicalize(project))
        && real.is_file()
        && !real.starts_with(project)
    {
        return inside::copy(&real, target).map(|()| true);
    }
    std::os::unix::fs::symlink(fs::read_link(file)?, target).map(|()| true)
}

/// Where making a link takes a privilege: the file it leads to, when it is one of the
/// project.
#[cfg(not(unix))]
fn link(file: &Path, target: &Path, project: &Path, _: bool) -> std::io::Result<bool> {
    let (Ok(real), Ok(project)) = (fs::canonicalize(file), fs::canonicalize(project)) else {
        return Ok(false);
    };
    if !real.is_file() || !real.starts_with(project) {
        return Ok(false);
    }
    inside::copy(&real, target).map(|()| true)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A name on Linux is any bytes: none is left out of what a job gets.
    #[test]
    fn a_file_whose_name_is_no_text_is_copied_too() {
        let dir = std::env::temp_dir().join(format!("runix-checkout-names-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (project, workdir) = (dir.join("project"), dir.join("work"));
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let odd = named(b"od\xffd\nname");
        fs::write(project.join(&odd), "there").unwrap();
        fs::write(project.join("été"), "there").unwrap();
        for repository in [false, true] {
            if repository {
                let done = Command::new("git")
                    .args(["init", "--quiet"])
                    .current_dir(&project)
                    .status();
                assert!(done.unwrap().success());
            }
            let mut copied = copy_project(&project, &workdir, true).unwrap();
            copied.sort();
            assert_eq!(copied, [odd.clone(), PathBuf::from("été")], "{repository}");
            assert!(workdir.join(&odd).is_file());
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
