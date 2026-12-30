//! The variables a step gives to those after it: each step is a process of its own, whose
//! `export` ends with it. It writes them in the file `$RUNIX_ENV` names, `NAME=VALUE` a
//! line, or for a value of several lines:
//!
//! ```text
//! NOTES<<END
//! the first line
//! the second one
//! END
//! ```
//!
//! In the same way, it has its files kept as artifacts by writing `NAME=PATH` a line in the
//! file `$RUNIX_ARTIFACTS` names, which is what `runix artifacts upload` does.
//!
//! Each file is in the workspace, where a step may write wherever it runs. It is read,
//! then removed, once the step ended: it is there only for who writes it, and no step
//! finds it in what it packs.

use std::io::{self, Read as _};
use std::path::Path;

use crate::inside;

/// Its name, in the workspace.
pub(crate) const FILE: &str = ".runix-env";

/// That of the artifacts.
pub(crate) const UPLOADS: &str = ".runix-artifacts";

/// The most a step gives, in bytes: a command is given no more than about twice that in
/// one variable.
pub(crate) const MOST: usize = 64 * 1024;

/// What the step that ended wrote in that file (`name`) of the workspace `workdir`, which
/// is then removed; nothing when it wrote none.
pub(crate) fn take(workdir: &Path, name: &str, held: bool) -> Result<Vec<u8>, String> {
    let path = workdir.join(name);
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("`{name}`: {e}")),
        Ok(_) => {}
    }
    let mut bytes = Vec::new();
    let read = inside::open(workdir, Path::new(name), held).and_then(|file| {
        file.take(MOST as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("`{name}`: {e}"))
    });
    let removed = std::fs::remove_file(&path).map_err(|e| format!("`{name}`: {e}"));
    read.and(removed).map(|()| bytes)
}

/// The text of `bytes`: UTF-8, or what `>>` of Windows PowerShell writes (UTF-16, told by
/// its first two bytes).
fn text(bytes: &[u8]) -> Result<String, String> {
    let wide = |of: fn([u8; 2]) -> u16| {
        let units = bytes[2..].as_chunks().0.iter().map(|b| of(*b));
        char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .ok()
    };
    match bytes {
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes),
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
    .ok_or_else(|| "it is not text in UTF-8".to_owned())
}

/// The variables in `bytes`, in their order. The names of the `secrets` of the job stay
/// theirs: the value under one of them is hidden in the log, what replaced it would not be.
pub(crate) fn read(bytes: &[u8], secrets: &[String]) -> Result<Vec<(String, String)>, String> {
    if bytes.len() > MOST {
        return Err(format!("it holds more than {} KB", MOST / 1024));
    }
    let text = text(bytes)?;
    if text.contains('\0') {
        return Err("no variable holds a NUL".into());
    }
    let mut variables = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((at, line)) = lines.next() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let at = at + 1;
        let (name, value) = match line.split_once("<<") {
            Some((name, end)) if !name.contains('=') => {
                let end = end.trim();
                if end.is_empty() {
                    return Err(format!("line {at}: `<<` names no last line"));
                }
                let mut value: Vec<&str> = Vec::new();
                loop {
                    match lines.next() {
                        Some((_, line)) if line == end => break,
                        Some((_, line)) => value.push(line),
                        None => {
                            return Err(format!("line {at}: `{name}` has no last line `{end}`"));
                        }
                    }
                }
                (name, value.join("\n"))
            }
            _ => match line.split_once('=') {
                Some((name, value)) => (name, value.to_owned()),
                // Not said itself: it may be a part of something to hide.
                None => return Err(format!("line {at} is not NAME=VALUE")),
            },
        };
        let mut chars = name.chars();
        if !matches!(chars.next(), Some('A'..='Z' | 'a'..='z' | '_'))
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(format!(
                "line {at}: a name is made of letters, digits and `_`, not starting with a digit"
            ));
        }
        if name.to_ascii_uppercase().starts_with("RUNIX") {
            return Err(format!(
                "line {at}: `{name}`: the names starting with RUNIX are those RUNIX gives"
            ));
        }
        if secrets.iter().any(|s| s == name) {
            return Err(format!("line {at}: `{name}` is a secret of the job"));
        }
        variables.push((name.to_owned(), value));
    }
    Ok(variables)
}

/// The artifacts `bytes` ask for, in their order: the name of each, and the file or the
/// folder it is made of.
pub(crate) fn uploads(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    if bytes.len() > MOST {
        return Err(format!("it holds more than {} KB", MOST / 1024));
    }
    let mut artifacts: Vec<(String, String)> = Vec::new();
    for (at, line) in text(bytes)?.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, path) = line
            .split_once('=')
            .map(|(name, path)| (name.trim(), path.trim()))
            .filter(|(name, path)| !crate::slug(name).is_empty() && !path.is_empty())
            .ok_or_else(|| format!("line {} is not NAME=PATH", at + 1))?;
        artifacts.push((name.to_owned(), path.to_owned()));
    }
    Ok(artifacts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> Result<Vec<(String, String)>, String> {
        read(text.as_bytes(), &["TOKEN".into()])
    }

    #[test]
    fn the_artifacts_asked_for_are_read_a_line_each() {
        let of = |text: &str| uploads(text.as_bytes());
        assert_eq!(
            of("app=out\n\n# not this\nthe report = a=b.html\r\n").unwrap(),
            pairs(&[("app", "out"), ("the report", "a=b.html")])
        );
        assert!(of("").unwrap().is_empty());
        for wrong in ["out", "=out", "app=", "app= ", "--=out"] {
            assert!(of(wrong).unwrap_err().contains("line 1"), "{wrong}");
        }
        assert!(of(&"a=b\n".repeat(20_000)).unwrap_err().contains("64 KB"));
    }

    fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |&(k, v): &(&str, &str)| (k.to_owned(), v.to_owned());
        of.iter().map(owned).collect()
    }

    #[test]
    fn variables_are_read_as_they_are_written() {
        assert_eq!(
            of(
                "VERSION=1.2.3\n\n# a note\nEMPTY=\nquoted=\"a = b\" <<c \r\nNOTES<<END\none\n\n  END\nTWO=2\nEND\nLAST=x"
            ),
            Ok(pairs(&[
                ("VERSION", "1.2.3"),
                ("EMPTY", ""),
                ("quoted", "\"a = b\" <<c "),
                ("NOTES", "one\n\n  END\nTWO=2"),
                ("LAST", "x"),
            ]))
        );
        assert_eq!(of(""), Ok(Vec::new()));
        assert_eq!(of("A<<E\nE\n"), Ok(pairs(&[("A", "")])));
    }

    #[test]
    fn what_powershell_writes_is_read_too() {
        let mut wide = vec![0xff, 0xfe];
        wide.extend("NAME=été\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(read(&wide, &[]), Ok(pairs(&[("NAME", "été")])));
        assert_eq!(read(b"\xef\xbb\xbfA=1\r\n", &[]), Ok(pairs(&[("A", "1")])));
        assert!(read(b"A=\xff\n", &[]).unwrap_err().contains("UTF-8"));
    }

    #[test]
    fn what_is_not_a_variable_is_refused_with_its_line() {
        for (text, why) in [
            ("A=1\nhello\n", "line 2 is not NAME=VALUE"),
            ("1A=1", "line 1: a name is made of"),
            ("A-B=1", "line 1: a name is made of"),
            (" A=1", "line 1: a name is made of"),
            ("=1", "line 1: a name is made of"),
            ("Runix_job=1", "the names starting with RUNIX"),
            ("TOKEN=1", "`TOKEN` is a secret of the job"),
            ("A<<END\none\n", "`A` has no last line `END`"),
            ("A<<\n", "`<<` names no last line"),
            ("A=\0", "NUL"),
        ] {
            let e = of(text).unwrap_err();
            assert!(e.contains(why), "{text:?}: {e}");
        }
        assert!(
            of(&format!("A={}", "x".repeat(MOST)))
                .unwrap_err()
                .contains("64 KB")
        );
    }

    #[cfg(unix)]
    #[test]
    fn it_is_read_once_and_never_through_a_link_out_of_the_workspace() {
        let dir = std::env::temp_dir().join(format!("runix-handed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        assert_eq!(take(&workspace, FILE, true), Ok(Vec::new()));
        std::fs::write(workspace.join(FILE), "A=1\n").unwrap();
        assert_eq!(take(&workspace, FILE, true), Ok(b"A=1\n".to_vec()));
        assert_eq!(take(&workspace, FILE, true), Ok(Vec::new()));

        std::fs::write(dir.join("other"), "KEY=of the machine\n").unwrap();
        std::os::unix::fs::symlink(dir.join("other"), workspace.join(FILE)).unwrap();
        assert!(take(&workspace, FILE, true).is_err());
        // The link is removed, not what it led to.
        assert_eq!(take(&workspace, FILE, true), Ok(Vec::new()));
        assert!(dir.join("other").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
