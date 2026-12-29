//! What a pull request changes: its commits and its files since it left the branch it
//! targets, read with Git from both repositories (the one it comes from may be a fork).
//! They decide its `paths:` and the packages of a monorepo it touches, and its comment
//! sums them up.

use std::fmt::Write;
use std::path::Path;

use runix_runner::credentials::GitCredential;

/// The commits and files of a pull request, against the branch it targets.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Changes {
    /// The branch it targets.
    pub(crate) target: String,
    /// Its commits that the branch does not have.
    pub(crate) commits: u64,
    pub(crate) files: Vec<Changed>,
}

/// A file it changes.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Changed {
    pub(crate) path: String,
    pub(crate) how: How,
    /// The lines added and removed; none for a binary file.
    pub(crate) lines: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum How {
    Added,
    Modified,
    Deleted,
}

impl Changes {
    /// The paths it touches, for `paths:` and the packages of a monorepo.
    pub(crate) fn paths(&self) -> Vec<String> {
        self.files.iter().map(|f| f.path.clone()).collect()
    }

    /// The lines added and removed, all files together.
    fn lines(&self) -> (u64, u64) {
        self.files
            .iter()
            .filter_map(|f| f.lines)
            .fold((0, 0), |(a, r), (fa, fr)| (a + fa, r + fr))
    }

    /// Its part of the comment of the pull request: the numbers, then the first files.
    pub(crate) fn summary(&self, out: &mut String) {
        let (added, removed) = self.lines();
        let plural = |n: u64, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
        let _ = writeln!(
            out,
            "\n**Changes** against `{}`: {}, {}, +{added} −{removed}\n",
            self.target,
            plural(self.commits, "commit"),
            plural(self.files.len() as u64, "file"),
        );
        const SHOWN: usize = 10;
        for file in self.files.iter().take(SHOWN) {
            let how = match file.how {
                How::Added => "added, ",
                How::Deleted => "deleted, ",
                How::Modified => "",
            };
            let lines = file
                .lines
                .map_or("binary".to_owned(), |(a, r)| format!("+{a} −{r}"));
            let _ = writeln!(out, "- `{}` ({how}{lines})", file.path.replace('`', "'"));
        }
        if self.files.len() > SHOWN {
            let _ = writeln!(out, "- … and {} more", self.files.len() - SHOWN);
        }
    }
}

/// Where a pull request comes from and goes to.
pub(crate) struct Sides<'a> {
    /// The repository it targets, and its branch.
    pub(crate) target_url: &'a str,
    pub(crate) target: &'a str,
    pub(crate) target_credential: Option<&'a GitCredential>,
    /// The repository it comes from, its branch and its head commit.
    pub(crate) head_url: &'a str,
    pub(crate) head_reference: &'a str,
    pub(crate) head: &'a str,
    pub(crate) head_credential: Option<&'a GitCredential>,
    pub(crate) number: u64,
}

/// How deep each side is fetched first: enough for most pull requests; the whole
/// history is fetched only when the commit they share is deeper.
const DEPTH: &str = "100";

/// Read with Git in `dir` (an empty folder): both sides fetched, the commit they share
/// found, and what the head changes since it.
pub(crate) fn read(dir: &Path, sides: &Sides) -> Result<Changes, String> {
    let named = |s: &str| !s.is_empty() && !s.starts_with('-');
    if !named(sides.target_url)
        || !named(sides.target)
        || !named(sides.head_url)
        || !named(sides.head_reference)
        || !crate::hooks::hash(sides.head)
    {
        return Err("invalid repository, branch or commit".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let git = |args: &[&str], credential: Option<&GitCredential>| {
        crate::hooks::git_in(dir, args, credential)
    };
    git(&["init", "--quiet"], None)?;
    let target_reference = format!("refs/heads/{}", sides.target);
    let fetch_target = |extra: &str| {
        git(
            &[
                "fetch",
                "--quiet",
                extra,
                "--",
                sides.target_url,
                &format!("+{target_reference}:refs/runix/target"),
            ],
            sides.target_credential,
        )
    };
    fetch_target(&format!("--depth={DEPTH}"))?;
    // By its hash; servers that only give named references get the branch, which must
    // then still be at that commit.
    let head_reference = format!("refs/heads/{}", sides.head_reference);
    let fetch_head = |extra: &str| {
        let by_hash = git(
            &[
                "fetch",
                "--quiet",
                extra,
                "--",
                sides.head_url,
                &format!("+{}:refs/runix/head", sides.head),
            ],
            sides.head_credential,
        );
        if by_hash.is_ok() {
            return by_hash;
        }
        git(
            &[
                "fetch",
                "--quiet",
                extra,
                "--",
                sides.head_url,
                &format!("+{head_reference}:refs/runix/head"),
            ],
            sides.head_credential,
        )
    };
    // A fork that cannot be read: its commit is in the repository it targets too.
    let fetch_head = |extra: &str| {
        fetch_head(extra).or_else(|why| {
            let mut names = vec![sides.head.to_owned()];
            names.extend(crate::sources::heads(sides.number));
            (names.iter())
                .find_map(|name| {
                    let what = format!("+{name}:refs/runix/head");
                    let args = ["fetch", "--quiet", extra, "--", sides.target_url, &what];
                    git(&args, sides.target_credential).ok()
                })
                .ok_or(why)
        })
    };
    fetch_head(&format!("--depth={DEPTH}"))?;
    let head = git(&["rev-parse", "refs/runix/head"], None)?;
    if head.trim() != sides.head {
        return Err(format!(
            "{} moved on since {}",
            sides.head_reference, sides.head
        ));
    }
    let shared = || {
        git(
            &["merge-base", "refs/runix/target", "refs/runix/head"],
            None,
        )
        .map(|s| s.trim().to_owned())
    };
    let base = match shared() {
        Ok(base) => base,
        Err(_) => {
            // Deeper than both fetches: the whole histories (an error only says one of
            // them was whole already).
            let _ = fetch_target("--unshallow");
            let _ = fetch_head("--unshallow");
            shared().map_err(|_| {
                format!(
                    "{} and {} share no commit",
                    sides.head_reference, sides.target
                )
            })?
        }
    };
    let range = format!("{base}..refs/runix/head");
    let commits = git(&["rev-list", "--count", &range], None)?
        .trim()
        .parse::<u64>()
        .map_err(|e| e.to_string())?;
    let statuses = git(
        &[
            "diff",
            "--name-status",
            "--no-renames",
            "-z",
            &base,
            "refs/runix/head",
        ],
        None,
    )?;
    let numbers = git(
        &[
            "diff",
            "--numstat",
            "--no-renames",
            "-z",
            &base,
            "refs/runix/head",
        ],
        None,
    )?;
    Ok(Changes {
        target: sides.target.to_owned(),
        commits,
        files: parse(&statuses, &numbers),
    })
}

/// The files of `git diff --name-status -z` with the lines of `git diff --numstat -z`.
fn parse(statuses: &str, numbers: &str) -> Vec<Changed> {
    let mut lines = std::collections::HashMap::new();
    for entry in numbers.split('\0').filter(|e| !e.is_empty()) {
        let mut parts = entry.splitn(3, '\t');
        let (Some(a), Some(r), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        lines.insert(path.to_owned(), a.parse().ok().zip(r.parse().ok()));
    }
    let mut out = Vec::new();
    let mut fields = statuses.split('\0').filter(|e| !e.is_empty());
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let how = match status.chars().next() {
            Some('A') => How::Added,
            Some('D') => How::Deleted,
            _ => How::Modified,
        };
        out.push(Changed {
            path: path.to_owned(),
            how,
            lines: lines.get(path).copied().flatten(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_numbers_are_read_together() {
        let files = parse(
            "M\0src/lib.rs\0A\0docs/new file.md\0D\0old.txt\0M\0logo.png\0",
            concat!(
                "10\t2\tsrc/lib.rs\0",
                "3\t0\tdocs/new file.md\0",
                "0\t4\told.txt\0",
                "-\t-\tlogo.png\0",
            ),
        );
        assert_eq!(
            files,
            vec![
                Changed {
                    path: "src/lib.rs".into(),
                    how: How::Modified,
                    lines: Some((10, 2)),
                },
                Changed {
                    path: "docs/new file.md".into(),
                    how: How::Added,
                    lines: Some((3, 0)),
                },
                Changed {
                    path: "old.txt".into(),
                    how: How::Deleted,
                    lines: Some((0, 4)),
                },
                Changed {
                    path: "logo.png".into(),
                    how: How::Modified,
                    lines: None,
                },
            ]
        );
        let changes = Changes {
            target: "main".into(),
            commits: 1,
            files,
        };
        let mut out = String::new();
        changes.summary(&mut out);
        assert_eq!(
            out,
            "\n**Changes** against `main`: 1 commit, 4 files, +13 −6\n\n\
             - `src/lib.rs` (+10 −2)\n\
             - `docs/new file.md` (added, +3 −0)\n\
             - `old.txt` (deleted, +0 −4)\n\
             - `logo.png` (binary)\n"
        );
        assert_eq!(changes.paths().len(), 4);
    }
}
