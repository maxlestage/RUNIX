//! The CI that runs `runix` (spec §17, CI mode): GitHub Actions (`GITHUB_ACTIONS=true`) or
//! GitLab CI (`GITLAB_CI=true`). There, `runix pipeline run` prints the log of each job
//! whole once it ends, in a group of that CI that opens on its result, so that jobs run
//! side by side do not mix their lines; a job that fails is an annotation (GitHub), and
//! the jobs and their results are the summary of the step (`GITHUB_STEP_SUMMARY`). What a
//! job prints is never read as a command of that CI.

use std::io::Write;

/// The CI that runs this command, if one does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    GitHub,
    GitLab,
}

impl Host {
    pub fn detect() -> Option<Host> {
        let on = |name: &str| std::env::var(name).is_ok_and(|v| v == "true");
        if on("GITHUB_ACTIONS") {
            Some(Host::GitHub)
        } else if on("GITLAB_CI") {
            Some(Host::GitLab)
        } else {
            None
        }
    }
}

/// The data of a workflow command of GitHub Actions: no line breaks, no `%` read as one.
fn data(text: &str) -> String {
    text.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// The value of a property of a workflow command (`title=…`, `file=…`).
fn property(text: &str) -> String {
    data(text).replace(':', "%3A").replace(',', "%2C")
}

/// A name GitLab takes for a section: lowercase letters, digits, `_`, `.` and `-`.
fn section(job: &str, index: usize) -> String {
    let name: String = job
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("runix_{index}_{name}")
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A token no job can guess: what a job prints is not read as a command of GitHub until
/// it is said again.
fn stop_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    hasher.write_u32(std::process::id());
    format!("runix-{:016x}", hasher.finish())
}

/// The log of a job, as that CI shows it: in a group that opens on `header`.
pub fn group(host: Host, index: usize, job: &str, header: &str, lines: &[String]) -> String {
    let mut out = String::new();
    match host {
        Host::GitHub => {
            let token = stop_token();
            out += &format!("::group::{}\n", data(header));
            out += &format!("::stop-commands::{token}\n");
            for line in lines {
                out += line;
                out.push('\n');
            }
            out += &format!("::{token}::\n");
            out += "::endgroup::\n";
        }
        Host::GitLab => {
            let name = section(job, index);
            out += &format!(
                "\x1b[0Ksection_start:{}:{name}[collapsed=true]\r\x1b[0K{header}\n",
                now()
            );
            for line in lines {
                out += line;
                out.push('\n');
            }
            out += &format!("\x1b[0Ksection_end:{}:{name}\r\x1b[0K\n", now());
        }
    }
    out
}

/// An annotation of GitHub: `error` or `warning`, on the run, or on a file and line.
pub fn annotation(
    host: Host,
    level: &str,
    title: &str,
    message: &str,
    file: Option<&str>,
) -> Option<String> {
    (host == Host::GitHub).then(|| {
        let file = file.map_or_else(String::new, |f| format!("file={},", property(f)));
        format!(
            "::{level} {file}title={}::{}",
            property(title),
            data(message)
        )
    })
}

/// A job in the summary of the step.
pub struct Row {
    pub job: String,
    pub result: String,
    pub duration: String,
}

/// The jobs of the run, a table added to the summary of the step (GitHub): nothing when
/// `GITHUB_STEP_SUMMARY` names no file.
pub fn summary(host: Host, title: &str, rows: &[Row]) -> Result<(), String> {
    let Some(path) = (host == Host::GitHub)
        .then(|| std::env::var_os("GITHUB_STEP_SUMMARY"))
        .flatten()
        .filter(|p| !p.is_empty())
    else {
        return Ok(());
    };
    let cell = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let mut text = format!(
        "### {}\n\n| Job | Result | Duration |\n|---|---|---|\n",
        cell(title)
    );
    for row in rows {
        text += &format!(
            "| {} | {} | {} |\n",
            cell(&row.job),
            cell(&row.result),
            cell(&row.duration)
        );
    }
    text.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", std::path::Path::new(&path).display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_job_says_is_never_a_command_of_github() {
        let out = group(
            Host::GitHub,
            0,
            "test",
            "✗ test failed: 100%",
            &["::error::not from runix".into(), "ok".into()],
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "::group::✗ test failed: 100%25");
        let token = lines[1].strip_prefix("::stop-commands::").unwrap();
        assert!(token.starts_with("runix-") && token.len() > 10);
        assert_eq!(lines[2], "::error::not from runix");
        assert_eq!(lines[4], format!("::{token}::"));
        assert_eq!(lines[5], "::endgroup::");
        // Each group its own token.
        assert_ne!(
            out,
            group(Host::GitHub, 0, "test", "✗ test failed: 100%", &[])
        );
    }

    #[test]
    fn an_annotation_and_a_section_are_escaped() {
        assert_eq!(
            annotation(
                Host::GitHub,
                "error",
                "runix: a, b",
                "line 1\nline 2",
                Some("ci/p.yml")
            )
            .unwrap(),
            "::error file=ci/p.yml,title=runix%3A a%2C b::line 1%0Aline 2"
        );
        assert_eq!(annotation(Host::GitLab, "error", "t", "m", None), None);
        let out = group(
            Host::GitLab,
            2,
            "Test (os: linux)",
            "✓ test",
            &["hi".into()],
        );
        assert!(
            out.starts_with("\x1b[0Ksection_start:")
                && out.contains(":runix_2_test__os__linux_[collapsed=true]\r\x1b[0K✓ test\nhi\n"),
            "{out:?}"
        );
        assert!(
            out.contains("section_end:") && out.ends_with(":runix_2_test__os__linux_\r\x1b[0K\n")
        );
    }
}
