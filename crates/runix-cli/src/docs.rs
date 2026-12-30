//! The documentation in `docs/` checked against the code: every `runix` command line of
//! its examples is read by the command line parser, every command is documented, and
//! every workflow of its examples is read by the workflow parser.

use std::path::PathBuf;

use clap::{CommandFactory, Parser};

use crate::Cli;

fn pages() -> Vec<(String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let mut pages: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("docs/")
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(e.path()).unwrap(),
            )
        })
        .collect();
    pages.sort();
    assert!(pages.len() >= 5, "{pages:?}");
    pages
}

/// The code blocks of a page in `language`.
fn blocks(page: &str, language: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in page.lines() {
        match &mut current {
            None if line.trim() == format!("```{language}") => current = Some(String::new()),
            Some(block) if line.trim() == "```" => {
                out.push(std::mem::take(block));
                current = None;
            }
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
            None => {}
        }
    }
    out
}

/// The words of a command line, as a POSIX shell splits them (quotes, no expansion).
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// The `runix …` command lines of the shell examples, with the page they are on.
fn command_lines() -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for (name, page) in pages() {
        for block in blocks(&page, "sh") {
            for line in block.lines() {
                // What a pipe feeds `runix` with, or takes from it, and where its output
                // goes are not part of its command line.
                for part in line.split(" | ") {
                    let part = part.split(" > ").next().unwrap_or(part).trim();
                    let words = words(part);
                    if words.first().is_some_and(|w| w == "runix") {
                        out.push((name.clone(), words));
                    }
                }
            }
        }
    }
    out
}

#[test]
fn shell_words() {
    assert_eq!(
        words(r#"runix env set a --deploy "./deploy.sh x" --check './c'"#),
        [
            "runix",
            "env",
            "set",
            "a",
            "--deploy",
            "./deploy.sh x",
            "--check",
            "./c"
        ]
    );
}

#[test]
fn every_command_line_of_the_docs_is_one_runix_reads() {
    on_a_large_stack(every_command_line_of_the_docs_is_one_runix_reads_here);
}

fn every_command_line_of_the_docs_is_one_runix_reads_here() {
    let lines = command_lines();
    assert!(lines.len() > 50, "{}", lines.len());
    for (page, words) in lines {
        if let Err(e) = Cli::try_parse_from(&words) {
            panic!("docs/{page}: `{}`: {e}", words.join(" "));
        }
    }
}

/// Runs `test` on a thread of a large stack: the whole command line, walked through in
/// a debug build, does not hold in the 2 MiB of a thread of the tests.
pub(crate) fn on_a_large_stack(test: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(test)
        .expect("a thread");
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn every_command_is_documented() {
    on_a_large_stack(every_command_is_documented_here);
}

fn every_command_is_documented_here() {
    fn leaves(command: &clap::Command, path: Vec<String>, out: &mut Vec<Vec<String>>) {
        let subcommands: Vec<&clap::Command> = command
            .get_subcommands()
            // Hidden: runix runs it by itself.
            .filter(|c| c.get_name() != "help" && !c.is_hide_set())
            .collect();
        if subcommands.is_empty() {
            out.push(path);
            return;
        }
        for sub in subcommands {
            let mut path = path.clone();
            path.push(sub.get_name().to_owned());
            leaves(sub, path, out);
        }
    }
    let mut all = Vec::new();
    leaves(&Cli::command(), Vec::new(), &mut all);
    let documented = command_lines();
    let missing: Vec<String> = all
        .iter()
        .filter(|path| {
            !documented
                .iter()
                .any(|(_, words)| words.len() > path.len() && words[1..=path.len()] == path[..])
        })
        .map(|path| format!("runix {}", path.join(" ")))
        .collect();
    assert!(missing.is_empty(), "not in docs/: {missing:?}");
}

#[test]
fn every_workflow_of_the_docs_is_valid() {
    let mut count = 0;
    for (page, text) in pages() {
        for block in blocks(&text, "yaml") {
            // The channels and the alerts of `--notify`, read by their own parser.
            if ["channels:", "stuck_after:", "alerts:"]
                .iter()
                .any(|key| block.starts_with(key))
            {
                if let Err(e) = runix_notifications::settings(&block) {
                    panic!("docs/{page}:\n{block}\n{e}");
                }
                continue;
            }
            // The manifest of a plugin, read by its own parser.
            if block.starts_with("name:") {
                if let Err(e) = runix_plugin::manifest(&block) {
                    panic!("docs/{page}:\n{block}\n{e}");
                }
                continue;
            }
            // The credentials of `--git-credentials`, by their own parser too.
            if block.starts_with("credentials:") {
                // A token, or a private key for the keys of SSH.
                let env = |name: &str| {
                    Some(if name.ends_with("_KEY") {
                        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----".into()
                    } else {
                        "a-token".into()
                    })
                };
                if let Err(e) = runix_runner::credentials::read(&block, env) {
                    panic!("docs/{page}:\n{block}\n{e}");
                }
                continue;
            }
            // The peers of `--peers`, read by their own parser (every token is set).
            if block.starts_with("peers:") {
                if let Err(e) =
                    runix_executor::federation::peers(&block, |_| Some("a-token".into()))
                {
                    panic!("docs/{page}:\n{block}\n{e}");
                }
                continue;
            }
            // A file that is included: read with the one that includes it.
            if block.starts_with("templates:\n") && !block.contains("jobs:") {
                continue;
            }
            count += 1;
            // The templates of another repository are those of the page.
            let mut shared = |file: &runix_workflow::include::Include| {
                let mut of_the_page = blocks(&text, "yaml").into_iter().rev();
                let templates = |b: &String| b.starts_with("templates:\n") && !b.contains("jobs:");
                let found = file
                    .repository
                    .as_ref()
                    .and_then(|_| of_the_page.find(templates));
                Ok(found.unwrap_or_else(|| "jobs: {}\n".into()))
            };
            let read = runix_workflow::include::bundle(&block, &mut shared)
                .and_then(|text| runix_workflow::parse(&text));
            if let Err(e) = read {
                panic!("docs/{page}:\n{block}\n{}", e.problems().join("\n"));
            }
        }
    }
    assert!(count >= 6, "{count}");
}
