//! The scripts of a project: its shell scripts (`*.sh`, `*.bash`, or a `#!` of a shell)
//! and the `run:` steps of its workflows (`.runix/`, and `.github/workflows/` as GitHub
//! Actions writes them), checked for what lets a network or
//! an empty variable decide what runs: a download piped to an interpreter, the checks of
//! TLS turned off, a download over plain HTTP, files anyone may change, and `rm -r` of a
//! path made from a variable that may be empty (`rm -rf "$DIR/"` removes `/` when `DIR`
//! is empty; `${DIR:?}`, or `set -u`, stops the script instead).
//!
//! A script ignores a rule with a comment that names it: `# runix:allow script-pipe-shell`.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::iac::{Finding, allowed};
use crate::vulns::Severity;

/// What was looked at.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub findings: Vec<Finding>,
    pub scripts: usize,
    pub steps: usize,
}

/// The commands of a script: (line, text), its continuations (`\` at the end of a line)
/// joined and its comments left out.
pub fn commands(text: &str) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut pending: Option<(usize, String)> = None;
    for (i, line) in text.lines().enumerate() {
        let code = without_comment(line);
        let (code, continued) = match code.strip_suffix('\\') {
            Some(rest) => (rest.to_owned(), true),
            None => (code, false),
        };
        let entry = pending.get_or_insert_with(|| (i + 1, String::new()));
        if !entry.1.is_empty() {
            entry.1.push(' ');
        }
        entry.1.push_str(code.trim());
        if !continued
            && let Some((line, text)) = pending.take()
            && !text.is_empty()
        {
            out.push((line, text));
        }
    }
    if let Some((line, text)) = pending.filter(|(_, t)| !t.is_empty()) {
        out.push((line, text));
    }
    out
}

/// A line without its comment: a `#` that starts a word, outside quotes.
fn without_comment(line: &str) -> String {
    let (mut single, mut double) = (false, false);
    let mut previous = ' ';
    for (i, c) in line.char_indices() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single && previous != '\\' => double = !double,
            '#' if !single && !double && previous.is_whitespace() => {
                return line[..i].trim_end().to_owned();
            }
            _ => {}
        }
        previous = c;
    }
    line.trim_end().to_owned()
}

struct Rules {
    piped: Regex,
    substituted: Regex,
    curl_insecure: Regex,
    tls_off: Regex,
    plain_http: Regex,
    world_writable: Regex,
    removal: Regex,
    nounset: Regex,
}

impl Rules {
    fn new() -> Rules {
        let interpreter =
            r"(sudo\s+(-\S+\s+)*)?(\w+=\S*\s+)*((ba|z|da|k)?sh|python[0-9.]*|perl|ruby|node)\b";
        Rules {
            piped: Regex::new(&format!(r"\b(curl|wget)\b[^|;&]*\|\s*{interpreter}")).unwrap(),
            substituted: Regex::new(
                r#"(^|[\s;&|(])((ba|z|da|k)?sh|source|\.|eval)\s+(-c\s+)?["']?(<\(|\$\()\s*(curl|wget)\b"#,
            )
            .unwrap(),
            curl_insecure: Regex::new(r"\bcurl\b[^|;&]*\s(--insecure\b|-[a-zA-Z]*k[a-zA-Z]*\b)")
                .unwrap(),
            tls_off: Regex::new(
                r"--no-check-certificate\b|http\.sslVerify(=|\s+)false\b|\bGIT_SSL_NO_VERIFY=\S|\bNODE_TLS_REJECT_UNAUTHORIZED=0\b|\bstrict-ssl(=|\s+)false\b|--trusted-host\b",
            )
            .unwrap(),
            plain_http: Regex::new(r"\b(curl|wget)\b[^|;&]*\bhttp://([^/\s:'\x22]+)").unwrap(),
            world_writable: Regex::new(r"\bchmod\s+(-\w+\s+)*(0?777|[ugoa]*o[ugoa]*\+[rx]*w|a\+[rx]*w)\b")
                .unwrap(),
            removal: Regex::new(
                r#"\brm\s+(-\S+\s+)*-[a-zA-Z]*[rR][a-zA-Z]*\s+(-\S+\s+)*["']?\$(\{(\w+)\}|(\w+))["']?/"#,
            )
            .unwrap(),
            nounset: Regex::new(r"\bset\s+(-[a-zA-Z]*u[a-zA-Z]*\b|-o\s+nounset\b)").unwrap(),
        }
    }
}

fn local(host: &str) -> bool {
    host == "localhost"
        || host.starts_with("127.")
        || host == "0.0.0.0"
        || host.starts_with('[')
        || host.ends_with(".localhost")
}

/// What is wrong in a script, its lines counted from `first` (the line of a `run:` in
/// its workflow), `place` saying where it is.
pub fn script_findings(file: &str, text: &str, first: usize, place: &str) -> Vec<Finding> {
    static RULES: LazyLock<Rules> = LazyLock::new(Rules::new);
    let rules = &*RULES;
    let allow = allowed(text);
    let nounset = commands(text)
        .iter()
        .any(|(_, c)| rules.nounset.is_match(c));
    let mut out = Vec::new();
    let mut say = |rule: &'static str, severity, line: usize, message: String| {
        if !allow.iter().any(|a| a == rule) {
            out.push(Finding {
                rule,
                severity,
                file: file.to_owned(),
                line: first + line - 1,
                place: place.to_owned(),
                message,
            });
        }
    };
    for (line, command) in commands(text) {
        if rules.piped.is_match(&command) || rules.substituted.is_match(&command) {
            say(
                "script-pipe-shell",
                Severity::High,
                line,
                "a download run as it comes, unchecked: download it, check its checksum, then run it".into(),
            );
        }
        if rules.curl_insecure.is_match(&command) || rules.tls_off.is_match(&command) {
            say(
                "script-tls-off",
                Severity::High,
                line,
                "the checks of TLS turned off: anyone on the way can send something else".into(),
            );
        }
        for found in rules.plain_http.captures_iter(&command) {
            if !local(&found[2]) {
                say(
                    "script-http-download",
                    Severity::Medium,
                    line,
                    format!("a download over plain HTTP from {}: use HTTPS", &found[2]),
                );
            }
        }
        if rules.world_writable.is_match(&command) {
            say(
                "script-world-writable",
                Severity::Medium,
                line,
                "files anyone on the machine may change".into(),
            );
        }
        if !nounset && let Some(found) = rules.removal.captures(&command) {
            let name = found.get(4).or(found.get(5)).map_or("", |m| m.as_str());
            say(
                "script-unguarded-rm",
                Severity::High,
                line,
                format!(
                    "rm -r of a path under ${name}: when it is empty or unset, under / instead; write ${{{name}:?}} or set -u"
                ),
            );
        }
    }
    out
}

/// A file that is a shell script: by its name, or by its `#!`.
fn is_script(name: &str, text: &str) -> bool {
    if name.ends_with(".sh") || name.ends_with(".bash") {
        return true;
    }
    let Some(first) = text.lines().next() else {
        return false;
    };
    let Some(shebang) = first.strip_prefix("#!") else {
        return false;
    };
    let mut words = shebang.split_whitespace();
    let program = words.next().unwrap_or_default();
    let program = if program.ends_with("/env") {
        words.find(|w| !w.starts_with('-')).unwrap_or_default()
    } else {
        program
    };
    matches!(
        program.rsplit('/').next().unwrap_or_default(),
        "sh" | "bash" | "dash" | "zsh" | "ksh"
    )
}

/// How many `run:` of a job a step is looked for among, when those before it were not
/// found where they are written (in a string with escapes, say).
const FARTHEST: usize = 1000;
/// And how many are looked at for all the steps of a file: beyond, a step is only looked for
/// in the next one.
const LOOKED: usize = 500_000;

/// The `run:` steps of a workflow: (job, step, line of the `run:`, script).
pub fn steps(text: &str) -> Vec<(String, usize, usize, String)> {
    let Ok(workflow) = serde_saphyr::from_str::<Value>(text) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    // Where each name is first given, in something: that of a job, among them.
    let mut names: HashMap<&str, usize> = HashMap::new();
    for (n, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if t.len() < line.len() {
            let named = [t.strip_suffix(':'), t.split_once(": ").map(|(k, _)| k)];
            for name in named.into_iter().flatten() {
                names.entry(name).or_insert(n);
            }
        }
    }
    // The lines with a `run:` not taken yet.
    let mut runs: BTreeSet<usize> = (0..lines.len())
        .filter(|&l| lines[l].contains("run:"))
        .collect();
    let mut left = LOOKED;
    let mut out = Vec::new();
    // At the top, or in `pipeline:`.
    let Some(jobs) = workflow["jobs"]
        .as_object()
        .or_else(|| workflow["pipeline"]["jobs"].as_object())
    else {
        return out;
    };
    for (job, definition) in jobs {
        let Some(list) = definition["steps"].as_array() else {
            continue;
        };
        // Its steps are after its name (the jobs are read in the order of their names).
        let start = names.get(job.as_str()).copied().unwrap_or_default();
        for (i, step) in list.iter().enumerate() {
            let Some(script) = step["run"].as_str() else {
                continue;
            };
            // The `run:` that holds it: the first of its job not taken yet whose line,
            // or the next, has the first line of the script.
            let head = script.lines().next().unwrap_or_default().trim();
            let at = runs
                .range(start..)
                .take(FARTHEST.min(left).max(1))
                .copied()
                .find(|&l| {
                    left = left.saturating_sub(1);
                    lines[l].contains(head) || lines.get(l + 1).is_some_and(|n| n.contains(head))
                })
                .unwrap_or(start);
            runs.remove(&at);
            // A block (`run: |`) starts on the line after.
            let first = if lines.get(at).is_some_and(|l| l.contains(head)) {
                at + 1
            } else {
                at + 2
            };
            out.push((job.clone(), i + 1, first, script.to_owned()));
        }
    }
    out
}

/// The shell scripts of a project and the `run:` steps of its workflows, and what is
/// wrong in them, the most serious first.
pub fn scan(root: &Path) -> Scan {
    let mut out = Scan::default();
    for relative in crate::leaks::files(root) {
        let name = relative
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Ok(text) = std::fs::read_to_string(root.join(&relative)) else {
            continue;
        };
        let file = relative.display().to_string();
        let workflow = (relative.starts_with(".runix")
            || relative.starts_with(".github/workflows"))
            && (name.ends_with(".yml") || name.ends_with(".yaml"));
        if workflow {
            // The rules the workflow allows hold for its steps.
            let allow = allow_comment(&text);
            for (job, step, first, script) in steps(&text) {
                out.steps += 1;
                let script = format!("{script}\n{allow}");
                out.findings.extend(script_findings(
                    &file,
                    &script,
                    first,
                    &format!("job {job}, step {step}"),
                ));
            }
        } else if is_script(&name, &text) {
            out.scripts += 1;
            out.findings
                .extend(script_findings(&file, &text, 1, "script"));
        }
    }
    out.findings.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.file.cmp(&b.file))
            .then(a.line.cmp(&b.line))
    });
    out
}

/// The `runix:allow` of a file, as one comment.
fn allow_comment(text: &str) -> String {
    let rules = allowed(text);
    if rules.is_empty() {
        String::new()
    } else {
        format!("# runix:allow {}", rules.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(found: &[Finding]) -> Vec<(&str, usize)> {
        found.iter().map(|f| (f.rule, f.line)).collect()
    }

    #[test]
    fn commands_join_their_continuations_and_drop_comments() {
        let text = "echo a # a comment\ncurl -fsSL \\\n  https://x.example/i.sh \\\n  | sh\necho '# not a comment' \"#\" x#y\n";
        assert_eq!(
            commands(text),
            [
                (1, "echo a".to_owned()),
                (2, "curl -fsSL https://x.example/i.sh | sh".to_owned()),
                (5, "echo '# not a comment' \"#\" x#y".to_owned()),
            ]
        );
    }

    #[test]
    fn what_lets_the_network_or_an_empty_variable_decide() {
        let script = r#"#!/bin/sh
curl -fsSL https://get.example.org/install.sh | sudo bash
wget -qO- https://x.example/a.py | python3 -
sh -c "$(curl -fsSL https://x.example/i.sh)"
bash <(curl -s https://x.example/i.sh)
curl -fsSLk https://x.example/file -o file
git -c http.sslVerify=false clone https://x.example/r.git
pip install --trusted-host pypi.example.org thing
curl -O http://downloads.example.org/tool.tar.gz
curl -O http://127.0.0.1:8080/local.tar.gz
chmod -R 777 /srv/app
chmod 755 /srv/app
rm -rf "$BUILD/"
rm -rf "${OUT:?}/"
rm -rf ${CACHE}/*
rm -f "$LOG/run.log"
curl -fsSLo install.sh https://get.example.org/install.sh
"#;
        let found = script_findings("install.sh", script, 1, "script");
        assert_eq!(
            rules(&found),
            [
                ("script-pipe-shell", 2),
                ("script-pipe-shell", 3),
                ("script-pipe-shell", 4),
                ("script-pipe-shell", 5),
                ("script-tls-off", 6),
                ("script-tls-off", 7),
                ("script-tls-off", 8),
                ("script-http-download", 9),
                ("script-world-writable", 11),
                ("script-unguarded-rm", 13),
                ("script-unguarded-rm", 15),
            ]
        );
        assert!(
            found[9].message.contains("${BUILD:?}"),
            "{}",
            found[9].message
        );
        assert!(found[7].message.contains("downloads.example.org"));
        // `set -u` stops at an unset variable: no finding of that kind then.
        let found = script_findings("a.sh", "set -eu\nrm -rf \"$BUILD/\"\n", 1, "script");
        assert!(found.is_empty(), "{found:?}");
        // A rule allowed by a comment.
        let found = script_findings(
            "a.sh",
            "# runix:allow script-pipe-shell\ncurl -fsSL https://x.example | sh\n",
            1,
            "script",
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_script_by_its_name_or_its_shebang() {
        assert!(is_script("build.sh", ""));
        assert!(is_script("ci", "#!/usr/bin/env bash\nset -e\n"));
        assert!(is_script("ci", "#!/bin/sh -e\n"));
        assert!(!is_script("tool", "#!/usr/bin/env python3\n"));
        assert!(!is_script("notes", "plain text\n"));
    }

    #[test]
    fn the_steps_of_a_workflow_with_their_lines() {
        // The jobs in another order than their names: each step at its own line.
        let workflow = "jobs:\n  zbuild:\n    steps:\n      - run: cargo build\n      - tests: junit.xml\n      - run: |\n          echo start\n          curl -fsSL https://x.example/i.sh | sh\n  other:\n    steps:\n      - run: cargo build\n";
        let found = steps(workflow);
        assert_eq!(
            found
                .iter()
                .map(|(j, s, l, _)| (j.as_str(), *s, *l))
                .collect::<Vec<_>>(),
            [("other", 1, 11), ("zbuild", 1, 4), ("zbuild", 3, 7)]
        );
        // In `pipeline:`, the same.
        let nested = format!("pipeline:\n{}", workflow.replace("\n", "\n  ").trim_end());
        assert_eq!(
            steps(&nested)
                .iter()
                .map(|(j, s, l, _)| (j.as_str(), *s, *l))
                .collect::<Vec<_>>(),
            [("other", 1, 12), ("zbuild", 1, 5), ("zbuild", 3, 8)]
        );
        let (_, _, first, script) = &found[2];
        let findings = script_findings(".runix/pipeline.yml", script, *first, "job zbuild, step 3");
        assert_eq!(rules(&findings), [("script-pipe-shell", 8)]);
    }
}
