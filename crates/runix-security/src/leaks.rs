//! Secrets that leak: credentials of known services, recognised by their format, in the
//! files of a project, in its Git history, and in the logs of the jobs. What is found is
//! never shown whole: only its first characters, its length and the rule that found it.
//! A line that holds a known false positive is ignored with `runix:allow` on it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;

/// A rule: its name, and the pattern of what it finds.
const RULES: [(&str, &str); 11] = [
    (
        "aws-access-key-id",
        r"\b(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}\b",
    ),
    ("github-token", r"\bgh[pousr]_[0-9A-Za-z]{36}\b"),
    (
        "github-fine-grained-token",
        r"\bgithub_pat_[0-9A-Za-z_]{82}\b",
    ),
    ("gitlab-token", r"\bglpat-[0-9A-Za-z_\-]{20}\b"),
    ("slack-token", r"\bxox[abprs]-[0-9A-Za-z\-]{10,}"),
    ("stripe-live-key", r"\b[rs]k_live_[0-9A-Za-z]{24,}\b"),
    ("google-api-key", r"\bAIza[0-9A-Za-z_\-]{35}\b"),
    ("npm-token", r"\bnpm_[0-9A-Za-z]{36}\b"),
    ("pypi-token", r"\bpypi-AgEIcHlwaS5vcmc[0-9A-Za-z_\-]{50,}"),
    (
        "openssh-or-pem-private-key",
        r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED |PGP )?PRIVATE KEY(?: BLOCK)?-----",
    ),
    (
        "sendgrid-api-key",
        r"\bSG\.[0-9A-Za-z_\-]{22}\.[0-9A-Za-z_\-]{43}\b",
    ),
];

static COMPILED: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    RULES
        .iter()
        .map(|(name, pattern)| (*name, Regex::new(pattern).expect("a valid rule")))
        .collect()
});

/// The marker that ignores a line.
pub const ALLOW: &str = "runix:allow";

/// A secret found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leak {
    pub rule: &'static str,
    /// The file, relative to the project; or the job, for a log.
    pub file: String,
    /// From 1.
    pub line: usize,
    /// The commit that added it, when found in the history.
    pub commit: Option<String>,
    /// Its first characters and its length: never the secret.
    pub excerpt: String,
}

fn excerpt(secret: &str) -> String {
    let head: String = secret.chars().take(4).collect();
    format!("{head}… ({} characters)", secret.chars().count())
}

/// The secrets of one line: rule and excerpt.
pub fn in_line(text: &str) -> Vec<(&'static str, String)> {
    if text.contains(ALLOW) {
        return Vec::new();
    }
    COMPILED
        .iter()
        .flat_map(|(rule, re)| {
            re.find_iter(text)
                .map(move |m| (*rule, excerpt(m.as_str())))
        })
        .collect()
}

/// The line with every secret replaced by `[redacted: RULE]`, and the rules that hit.
pub fn redact(text: &str) -> (String, Vec<&'static str>) {
    if text.contains(ALLOW) {
        return (text.to_owned(), Vec::new());
    }
    let mut out = text.to_owned();
    let mut hits = Vec::new();
    for (rule, re) in COMPILED.iter() {
        if re.is_match(&out) {
            hits.push(*rule);
            out = re
                .replace_all(&out, format!("[redacted: {rule}]"))
                .into_owned();
        }
    }
    (out, hits)
}

/// The secrets of a text, line by line.
pub fn in_text(file: &str, text: &str) -> Vec<Leak> {
    text.lines()
        .enumerate()
        .flat_map(|(n, line)| {
            in_line(line).into_iter().map(move |(rule, excerpt)| Leak {
                rule,
                file: file.to_owned(),
                line: n + 1,
                commit: None,
                excerpt,
            })
        })
        .collect()
}

/// The files of a project: those Git knows or would add, in a repository; all of them
/// otherwise.
pub(crate) fn files(root: &Path) -> Vec<PathBuf> {
    let listed = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success());
    if let Some(out) = listed {
        return out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(String::from_utf8_lossy(p).into_owned()))
            .collect();
    }
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() != ".git" {
                    walk(root, &path, out);
                }
            } else if let Ok(relative) = path.strip_prefix(root) {
                out.push(relative.to_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// The secrets in the files of a project (text files up to 5 MB).
pub fn in_tree(root: &Path) -> Vec<Leak> {
    let mut leaks = Vec::new();
    for relative in files(root) {
        let path = root.join(&relative);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 5 << 20 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        leaks.extend(in_text(&relative.display().to_string(), &text));
    }
    leaks
}

/// The secrets ever added in the history of a Git repository, on every branch, with
/// the commit that added each one (even when a later commit removed it).
pub fn in_history(root: &Path) -> Result<Vec<Leak>, String> {
    let out = Command::new("git")
        .args([
            "log",
            "--all",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--format=commit %H",
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut leaks = Vec::new();
    let (mut commit, mut file, mut line) = (String::new(), String::new(), 0usize);
    for row in text.lines() {
        if let Some(c) = row.strip_prefix("commit ") {
            commit = c.to_owned();
        } else if let Some(f) = row.strip_prefix("+++ b/") {
            file = f.to_owned();
        } else if row.starts_with("+++ ") {
            file.clear();
        } else if let Some(hunk) = row.strip_prefix("@@ ") {
            // `@@ -a,b +c,d @@`: the next added line is line c.
            line = hunk
                .split_whitespace()
                .find_map(|p| p.strip_prefix('+'))
                .and_then(|p| p.split(',').next()?.parse().ok())
                .unwrap_or(1);
        } else if let Some(added) = row.strip_prefix('+') {
            for (rule, excerpt) in in_line(added) {
                leaks.push(Leak {
                    rule,
                    file: file.clone(),
                    line,
                    commit: Some(commit.clone()),
                    excerpt,
                });
            }
            line += 1;
        } else if row.starts_with(' ') {
            line += 1;
        }
    }
    // A secret added once and kept: once, at the commit that added it (the oldest).
    leaks.reverse();
    let mut seen = std::collections::BTreeSet::new();
    leaks.retain(|l| seen.insert((l.rule, l.file.clone(), l.excerpt.clone())));
    leaks.reverse();
    Ok(leaks)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Built from parts: no complete credential sits in this file.
    fn aws() -> String {
        format!("AKIA{}", "IOSFODNN7EXAMPLE")
    }

    #[test]
    fn known_formats_are_found_and_never_shown_whole() {
        let line = format!("export AWS_ACCESS_KEY_ID={}", aws());
        let found = in_line(&line);
        assert_eq!(
            found,
            [("aws-access-key-id", "AKIA… (20 characters)".to_owned())]
        );
        let github = format!("token: ghp_{}", "a".repeat(36));
        assert_eq!(in_line(&github)[0].0, "github-token");
        let key = format!("-----BEGIN {}PRIVATE KEY-----", "OPENSSH ");
        assert_eq!(in_line(&key)[0].0, "openssh-or-pem-private-key");
        assert!(in_line("nothing here, AKIA is a word").is_empty());
        assert!(in_line(&format!("{} # runix:allow", aws())).is_empty());
        let (clean, hits) = redact(&line);
        assert_eq!(
            clean,
            "export AWS_ACCESS_KEY_ID=[redacted: aws-access-key-id]"
        );
        assert_eq!(hits, ["aws-access-key-id"]);
    }

    #[test]
    fn the_tree_and_the_history_of_a_repository() {
        let dir = std::env::temp_dir().join(format!("runix-leaks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--quiet"]);
        std::fs::write(dir.join("app.env"), format!("NAME=app\nKEY={}\n", aws())).unwrap();
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "oops"]);
        let added = git(&["rev-parse", "HEAD"]);
        // Removed from the files: still in the history.
        std::fs::write(dir.join("app.env"), "NAME=app\n").unwrap();
        git(&["commit", "--quiet", "-am", "remove the key"]);
        assert!(in_tree(&dir).is_empty());
        let history = in_history(&dir).unwrap();
        assert_eq!(history.len(), 1, "{history:?}");
        assert_eq!(
            (
                history[0].file.as_str(),
                history[0].line,
                history[0].commit.as_deref()
            ),
            ("app.env", 2, Some(added.as_str()))
        );
        // An untracked file is a file of the project too.
        std::fs::write(dir.join("notes.txt"), format!("x\ny\n{}\n", aws())).unwrap();
        let tree = in_tree(&dir);
        assert_eq!(tree.len(), 1);
        assert_eq!((tree[0].file.as_str(), tree[0].line), ("notes.txt", 3));
    }
}
