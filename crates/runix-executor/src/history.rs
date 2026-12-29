//! The Git history of a project, in the workspace of a job: `git describe`, `git log`,
//! `git diff` and what asks Git for them (the version of a package, the notes of a release)
//! answer there as in the project.
//!
//! It is a repository of the job's own: what a job commits, or breaks, is in no other. It has
//! the branches and the tags of the project, not its configuration nor its hooks, that may
//! hold credentials. On the machine itself it reads the objects where they are, and none is
//! copied; for a job that does not see them there (a container, one kept apart), they come
//! with it.

use std::path::Path;
use std::process::{Command, Stdio};

/// What a hook of Git gives what it runs (`runix pipeline run` in a `pre-push`): it is of
/// the repository of the project.
const OF_ANOTHER: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
];

/// What RUNIX itself writes in a workspace: no change of the project.
const OURS: &str = "/.runix-*\n/.runix/artifacts/\n/.runix/runs/\n";

fn git(within: &Path, args: &[&str]) -> Result<String, String> {
    let mut git = Command::new("git");
    for name in OF_ANOTHER {
        git.env_remove(name);
    }
    let out = git
        .args(args)
        .current_dir(within)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(why.lines().last().unwrap_or("git failed").trim().to_owned())
}

/// An address of a repository without who asks: a password may be in it.
fn anonymous(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) if scheme.starts_with("http") => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("{scheme}://{host}/{path}")
        }
        _ => url.to_owned(),
    }
}

/// Gives `workdir`, where the files of `project` were just copied, its history; the commit
/// it is at, none when the project has none to give: it is no Git repository, or only a
/// folder of one, or without a commit yet. `there` when the job sees the project itself,
/// `cloned` when an agent cloned it for this job.
pub(crate) fn give(
    project: &Path,
    workdir: &Path,
    there: bool,
    cloned: bool,
) -> Result<Option<String>, String> {
    // Checked out twice, or begun by the job itself.
    if workdir.join(".git").symlink_metadata().is_ok() || !project.join(".git").exists() {
        return Ok(None);
    }
    let Ok(commit) = git(project, &["rev-parse", "--verify", "--quiet", "HEAD"]) else {
        return Ok(None);
    };
    let from = std::path::absolute(project).map_err(|e| e.to_string())?;
    let mut clone = vec!["clone", "--quiet", "--mirror", "--template="];
    clone.push(match (there, cloned) {
        (true, _) => "--shared",
        // As files: at once, however large it is, and a job that writes in its own
        // writes in no other.
        (false, true) => "--no-hardlinks",
        // Asked of Git, from the folder of who works there: whole, what it reads elsewhere
        // too, and nothing that no branch nor tag has any more.
        (false, false) => "--no-local",
    });
    let from = from.to_str().ok_or("the path of the project is no text")?;
    clone.extend(["--", from, ".git"]);
    let made = git(workdir, &clone).and_then(|_| ready(project, workdir, &commit));
    if let Err(why) = made {
        // Rather none than half of one.
        let _ = std::fs::remove_dir_all(workdir.join(".git"));
        return Err(why);
    }
    Ok(Some(commit))
}

/// Makes the mirror in `workdir` the repository of its files, at `commit`.
fn ready(project: &Path, workdir: &Path, commit: &str) -> Result<(), String> {
    let of = |args: &[&str]| git(workdir, args);
    of(&["--git-dir", ".git", "config", "core.bare", "false"])?;
    // On its branch, as the project is, or on none.
    match git(project, &["symbolic-ref", "--quiet", "HEAD"]) {
        Ok(branch) => of(&["symbolic-ref", "HEAD", &branch])?,
        Err(_) => of(&["update-ref", "--no-deref", "HEAD", commit])?,
    };
    of(&["config", "--remove-section", "remote.origin"])?;
    if let Ok(url) = git(project, &["config", "--get", "remote.origin.url"]) {
        of(&["config", "remote.origin.url", &anonymous(&url)])?;
        let all = "+refs/heads/*:refs/remotes/origin/*";
        of(&["config", "remote.origin.fetch", all])?;
    }
    // The files may be copied once more, in a container: their size and their date tell
    // whether they changed, not where they are.
    of(&["config", "core.checkStat", "minimal"])?;
    of(&["config", "core.trustctime", "false"])?;
    if crate::on_path("git-lfs") {
        // The files of Git LFS are those of the project, not changed ones.
        of(&["config", "filter.lfs.clean", "git-lfs clean -- %f"])?;
        of(&["config", "filter.lfs.smudge", "git-lfs smudge -- %f"])?;
        of(&["config", "filter.lfs.process", "git-lfs filter-process"])?;
        of(&["config", "filter.lfs.required", "true"])?;
    }
    let info = workdir.join(".git").join("info");
    std::fs::create_dir_all(&info)
        .and_then(|()| std::fs::write(info.join("exclude"), OURS))
        .map_err(|e| e.to_string())?;
    // What is in the workspace, compared with the commit once for all.
    of(&["read-tree", "HEAD"])?;
    let _ = of(&["update-index", "-q", "--refresh"]);
    Ok(())
}
