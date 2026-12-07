//! Interactive and non-interactive modes (spec §17). On a terminal, what cannot be undone
//! (a token or an agent revoked, a team, a project or a secret removed) is asked first,
//! and `runix init` asks which kind of project when its files say several. Without a
//! terminal (a script, a pipe), in a CI (`CI`, GitHub Actions, GitLab CI), or with
//! `--yes`, nothing is asked: the command does what it was told, as it always did.

use std::io::{BufRead, IsTerminal, Write};

/// Whether someone is there to answer: the input and the errors are a terminal, and no
/// CI runs this command.
pub fn interactive() -> bool {
    let ci = std::env::var("CI").is_ok_and(|v| !v.is_empty() && v != "false" && v != "0");
    std::io::stdin().is_terminal()
        && std::io::stderr().is_terminal()
        && !ci
        && crate::host::Host::detect().is_none()
}

/// A line typed after `question`, on the errors (the output stays for what the command
/// says); none at the end of the input.
fn answer(question: &str) -> Option<String> {
    eprint!("{question} ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_owned()),
    }
}

/// Whether to go on with what cannot be undone: yes when told so (`--yes`) or when
/// nobody is there to answer; else what is typed (`y`, `yes`), no by default.
pub fn confirm(question: &str, yes: bool) -> bool {
    if yes || !interactive() {
        return true;
    }
    answer(&format!("{question} [y/N]"))
        .is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Said when the answer was no: nothing was done, and the exit code is 1.
pub fn declined(paint: &crate::Paint) -> std::process::ExitCode {
    eprintln!(
        "{} nothing done (--yes to do it without being asked)",
        paint.err("✗")
    );
    std::process::ExitCode::FAILURE
}

/// One of `options`, by its number, the first by default; the first without anyone to
/// ask.
pub fn choose(question: &str, options: &[String]) -> usize {
    if options.len() < 2 || !interactive() {
        return 0;
    }
    eprintln!("{question}");
    for (i, option) in options.iter().enumerate() {
        eprintln!("  {}) {option}", i + 1);
    }
    loop {
        let Some(a) = answer(&format!("[1-{}, 1 by default]", options.len())) else {
            return 0;
        };
        if a.is_empty() {
            return 0;
        }
        match a.parse::<usize>() {
            Ok(n) if (1..=options.len()).contains(&n) => return n - 1,
            _ => eprintln!("  a number from 1 to {}", options.len()),
        }
    }
}
