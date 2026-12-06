//! The level of each line of a log: an error, a warning, information or a detail, read
//! from the line itself.
//!
//! A step says it outright with a workflow command at the start of a line
//! (`::error::…`, `::warning file=a.rs,line=3::…`, `::notice::…`, `::debug::…`), or the
//! tool it runs says it the way tools do: a first word `error:`, `error[E0308]:`,
//! `warning:`, `[warn]`, `fatal:`, `debug:`, or, in capitals, `ERROR`, `WARN`, `INFO`,
//! `DEBUG`, `TRACE`, also after a timestamp (`2026-12-06T10:00:00Z  WARN …`). Any other
//! line is information, whatever its stream: many tools write their progress on stderr.
//! A line that is a JSON object has the level its `level` (or `severity`) field says.

use runix_runner::protocol::Line;

/// How much a line matters, from the least to the most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Level {
    Debug,
    Info,
    Warning,
    Error,
}

impl Level {
    /// `error`, `warning`, `info` or `debug`.
    pub(crate) fn parse(text: &str) -> Result<Level, String> {
        match text {
            "error" => Ok(Level::Error),
            "warning" => Ok(Level::Warning),
            "info" => Ok(Level::Info),
            "debug" => Ok(Level::Debug),
            other => Err(format!(
                "level `{other}`: one of error, warning, info, debug"
            )),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warning => "warning",
            Level::Info => "info",
            Level::Debug => "debug",
        }
    }
}

/// The level of a line of a log.
pub(crate) fn level(line: &Line) -> Level {
    of(&crate::ui::plain(&line.text))
}

fn of(text: &str) -> Level {
    // A structured line: the level its fields say.
    if let Some(fields) = crate::structured::object(text) {
        return crate::structured::level(&fields).unwrap_or(Level::Info);
    }
    let t = text.trim_start();
    // A workflow command: `::error::…`, `::warning file=…::…`.
    if let Some(rest) = t.strip_prefix("::") {
        let command = word(rest);
        let after = &rest[command.len()..];
        if after.starts_with("::") || after.starts_with(' ') {
            match command {
                "error" => return Level::Error,
                "warning" => return Level::Warning,
                "notice" => return Level::Info,
                "debug" => return Level::Debug,
                _ => {}
            }
        }
    }
    if let Some(level) = said(t) {
        return level;
    }
    // After a timestamp: `2026-12-06T10:00:00.123Z  WARN target: …`, `2026-12-06 10:00:00
    // ERROR …`: in capitals only there.
    let mut rest = t;
    let mut dated = false;
    while rest.starts_with(|c: char| c.is_ascii_digit()) {
        let (first, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if !first.contains(['-', ':']) {
            break;
        }
        dated = true;
        rest = after.trim_start();
    }
    if dated {
        let shouted = word(rest.strip_prefix('[').unwrap_or(rest));
        if shouted.len() > 1
            && shouted.chars().all(|c| c.is_ascii_uppercase())
            && let Some(level) = said(rest)
        {
            return level;
        }
    }
    Level::Info
}

/// The level its first word says: `error:`, `error[E0308]:`, `[warn]`, or in capitals
/// alone (`ERROR something`). `Error handling works` says nothing.
fn said(t: &str) -> Option<Level> {
    let bracketed = t.starts_with('[');
    let w = t.strip_prefix('[').unwrap_or(t);
    let first = word(w);
    if first.is_empty() {
        return None;
    }
    let after = &w[first.len()..];
    let shouted = first.len() > 1 && first.chars().all(|c| c.is_ascii_uppercase());
    let marked = after.starts_with(':')
        || after.starts_with('[')
        || (bracketed && after.starts_with(']'))
        || (shouted && (after.is_empty() || after.starts_with(char::is_whitespace)));
    if !marked {
        return None;
    }
    match first.to_ascii_lowercase().as_str() {
        "error" | "fatal" | "err" if first != "err" || bracketed || shouted => Some(Level::Error),
        "warning" | "warn" => Some(Level::Warning),
        "info" | "notice" => Some(Level::Info),
        "debug" | "trace" => Some(Level::Debug),
        _ => None,
    }
}

/// The ASCII letters it starts with.
fn word(text: &str) -> &str {
    let end = text
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_level_of_a_line_is_read_from_it() {
        for (text, level) in [
            // Workflow commands.
            ("::error::the build broke", Level::Error),
            ("::warning file=src/a.rs,line=3::unused", Level::Warning),
            ("::notice::deployed", Level::Info),
            ("::debug::cache key abc", Level::Debug),
            ("::group::Build", Level::Info),
            // The way compilers, Git and loggers say it.
            ("error[E0308]: mismatched types", Level::Error),
            ("error: could not compile `runix`", Level::Error),
            ("fatal: not a git repository", Level::Error),
            ("warning: unused variable: `x`", Level::Warning),
            ("  warning: indented, still a warning", Level::Warning),
            ("[WARN] disk almost full", Level::Warning),
            ("[error] connection refused", Level::Error),
            ("[ERR] connection refused", Level::Error),
            ("ERROR something went wrong", Level::Error),
            ("WARN slow query", Level::Warning),
            ("INFO listening on :8080", Level::Info),
            ("DEBUG pool size 4", Level::Debug),
            ("TRACE entering", Level::Debug),
            ("debug: verbose", Level::Debug),
            (
                "2026-12-06T10:00:00.123Z  WARN runix_api: slow",
                Level::Warning,
            ),
            ("2026-12-06 10:00:00 ERROR boom", Level::Error),
            ("\u{1b}[1;31merror\u{1b}[0m: coloured", Level::Error),
            // Sentences that only start with the word.
            ("Error handling works", Level::Info),
            ("Warning signs are tested", Level::Info),
            ("errors: 0", Level::Info),
            ("err: not a level unless bracketed or shouted", Level::Info),
            ("2026-12-06 10:00:00 Error handling", Level::Info),
            ("test result: ok. 3 passed", Level::Info),
            ("", Level::Info),
            ("E", Level::Info),
            // Structured.
            (r#"{"level":"error","msg":"boom"}"#, Level::Error),
            (r#"{"level":40,"msg":"pino"}"#, Level::Warning),
            (r#"{"msg":"no level"}"#, Level::Info),
        ] {
            assert_eq!(of(&crate::ui::plain(text)), level, "{text:?}");
        }
    }

    #[test]
    fn a_level_is_named_and_parsed_back() {
        for level in [Level::Error, Level::Warning, Level::Info, Level::Debug] {
            assert_eq!(Level::parse(level.name()), Ok(level));
        }
        assert!(Level::parse("loud").unwrap_err().contains("error, warning"));
        assert!(Level::Error > Level::Warning && Level::Info > Level::Debug);
    }
}
