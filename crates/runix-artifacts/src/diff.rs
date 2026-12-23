//! Where two versions of a file differ, said in a line: what a replay that did not give
//! the same bytes changed. A text, its first line that differs and how many do; an
//! archive (tar, tar.gz, zip), the entries added, removed or changed, and those whose
//! content is the same but not their date or mode (what breaks reproducible builds most
//! often); anything else, the sizes and the first byte that differs.

use std::collections::BTreeMap;
use std::io::Read;

/// The largest file compared in detail (and the most read from an archive).
pub const LIMIT: u64 = 16 << 20;

/// The longest a line is quoted.
const QUOTED: usize = 60;

/// Where `before` and `after` differ, in a line; none when they do not.
pub fn explain(before: &[u8], after: &[u8]) -> Option<String> {
    if before == after {
        return None;
    }
    if let (Some(a), Some(b)) = (entries(before), entries(after)) {
        return Some(archive(&a, &b));
    }
    match (text(before), text(after)) {
        (Some(a), Some(b)) => Some(lines(a, b)),
        _ => Some(bytes(before, after)),
    }
}

/// Where two files differ, and why when they show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Difference {
    pub said: String,
    /// Each with the usual cure.
    pub causes: Vec<String>,
}

/// [`explain`], with the causes.
pub fn difference(before: &[u8], after: &[u8]) -> Option<Difference> {
    let said = explain(before, after)?;
    let mut causes = Vec::new();
    if let (Some(a), Some(b)) = (entries(before), entries(after)) {
        if a.iter()
            .any(|(name, x)| b.get(name).is_some_and(|y| x.mtime != y.mtime))
        {
            causes.push(
                "the archive keeps the dates of its files: `tar --sort=name --mtime=@$SOURCE_DATE_EPOCH --owner=0 --group=0 --numeric-owner`"
                    .to_owned(),
            );
        } else if a == b {
            causes.push(
                "the archive holds the same files otherwise written: `tar --sort=name`, and `gzip -n`, that keeps no date"
                    .to_owned(),
            );
        }
        for (name, x) in &a {
            if let Some(y) = b.get(name).filter(|y| x.content != y.content) {
                for cause in written(&x.content, &y.content) {
                    if !causes.contains(&cause) {
                        causes.push(cause);
                    }
                }
            }
        }
    } else {
        causes = written(before, after);
    }
    Some(Difference { said, causes })
}

/// The texts a file holds: its runs of printable characters, of eight or more.
fn texts(bytes: &[u8]) -> std::collections::BTreeSet<&str> {
    bytes
        .split(|b| !(b' '..=b'~').contains(b))
        .filter(|run| run.len() >= 8)
        .filter_map(|run| std::str::from_utf8(run).ok())
        .collect()
}

/// What only one of two files says that names where or when it was built.
fn written(a: &[u8], b: &[u8]) -> Vec<String> {
    let (ta, tb) = (texts(a), texts(b));
    let own = |x: &std::collections::BTreeSet<&str>, y: &std::collections::BTreeSet<&str>| {
        x.difference(y).map(|t| (*t).to_owned()).collect::<Vec<_>>()
    };
    let (only_a, only_b) = (own(&ta, &tb), own(&tb, &ta));
    let mut causes = Vec::new();
    let path = |texts: &[String]| texts.iter().find_map(|t| folder(t));
    // In both: a folder that one alone names says nothing of where it was built.
    if let (Some(x), Some(y)) = (path(&only_a), path(&only_b)) {
        causes.push(format!(
            "it names the folder it was built in (`{x}`, `{y}`): Rust `--remap-path-prefix`, Go `-trimpath`, C and C++ `-ffile-prefix-map=$PWD=.`"
        ));
    }
    let date = |texts: &[String]| texts.iter().find_map(|t| dated(t));
    if let (Some(x), Some(y)) = (date(&only_a), date(&only_b))
        && x != y
    {
        causes.push(format!(
            "it says when it was built (`{x}`, `{y}`): take the date of the commit, `$SOURCE_DATE_EPOCH`, or leave it out"
        ));
    }
    causes
}

/// The folder of a user or of a build that a text names.
fn folder(text: &str) -> Option<String> {
    [
        "/tmp/",
        "/var/folders/",
        "/private/",
        "/home/",
        "/Users/",
        "/root/",
        "/workspace/",
    ]
    .iter()
    .filter_map(|start| text.find(start))
    .min()
    .map(|at| {
        let path = text[at..]
            .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ':' | ',' | ';'))
            .next()
            .unwrap_or_default();
        path.chars().take(2 * QUOTED).collect()
    })
}

/// A date a text says: `2026-12-22`, `Dec 22 2026`, or seconds since 1970.
fn dated(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let digits = |at: usize, n: usize| {
        bytes
            .get(at..at + n)
            .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    };
    for at in 0..bytes.len() {
        let cut = at > 0 && bytes[at - 1].is_ascii_digit();
        // With its hour, when it has one.
        if !cut
            && digits(at, 4)
            && matches!(&bytes[at..at + 2], b"19" | b"20")
            && bytes.get(at + 4) == Some(&b'-')
            && digits(at + 5, 2)
            && bytes.get(at + 7) == Some(&b'-')
            && digits(at + 8, 2)
        {
            let hour = matches!(bytes.get(at + 10), Some(b' ' | b'T')) && digits(at + 11, 2);
            let end = if hour {
                (at + 19).min(bytes.len())
            } else {
                at + 10
            };
            return Some(text[at..end].to_owned());
        }
        // Seconds, from 2014 to 2033.
        if !cut
            && digits(at, 10)
            && bytes[at] == b'1'
            && bytes[at + 1] >= b'4'
            && !digits(at + 10, 1)
        {
            return Some(text[at..at + 10].to_owned());
        }
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        if MONTHS.iter().any(|m| text[at..].starts_with(m)) {
            let rest = &text[at..];
            // `Dec 22 2026 10:01:02`, `Dec 22 10:01:02 UTC 2026`.
            let words: Vec<&str> = rest.split(' ').filter(|w| !w.is_empty()).take(5).collect();
            let day = words
                .get(1)
                .is_some_and(|w| w.len() <= 2 && w.parse::<u8>().is_ok());
            let year = words.iter().skip(2).position(|w| {
                w.len() >= 4 && w.starts_with("20") && w[2..4].bytes().all(|b| b.is_ascii_digit())
            });
            if let (true, Some(_)) = (day, year) {
                return Some(words.join(" ").chars().take(QUOTED).collect());
            }
        }
    }
    None
}

/// UTF-8 without control characters but tabs and line breaks.
fn text(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok().filter(|t| {
        !t.chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    })
}

fn quote(line: &str) -> String {
    let line = line.trim_end_matches('\r');
    if line.chars().count() > QUOTED {
        format!("`{}…`", line.chars().take(QUOTED).collect::<String>())
    } else {
        format!("`{line}`")
    }
}

/// The first line that differs, and how many lines differ, line against line.
fn lines(a: &str, b: &str) -> String {
    let (la, lb): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let longest = la.len().max(lb.len());
    let differ: Vec<usize> = (0..longest).filter(|&i| la.get(i) != lb.get(i)).collect();
    let Some(&first) = differ.first() else {
        // The same lines: only how they end.
        return "the same lines, ended otherwise (line breaks)".into();
    };
    let at = |l: &[&str]| l.get(first).map_or("nothing".to_owned(), |s| quote(s));
    format!(
        "line {} of {}: {} → {}{}",
        first + 1,
        longest,
        at(&la),
        at(&lb),
        match differ.len() {
            1 => " (the only line that differs)".to_owned(),
            n => format!(" ({n} lines differ)"),
        }
    )
}

fn bytes(a: &[u8], b: &[u8]) -> String {
    let first = a.iter().zip(b).position(|(x, y)| x != y);
    let common = a.len().min(b.len());
    let differ = a.iter().zip(b).filter(|(x, y)| x != y).count();
    let sizes = if a.len() == b.len() {
        format!("{} bytes", a.len())
    } else {
        format!("{} → {} bytes", a.len(), b.len())
    };
    match first {
        Some(at) => format!("{sizes}, first differs at byte {at} ({differ} of {common} differ)"),
        // One is the beginning of the other.
        None => format!("{sizes}, the same first {common} bytes"),
    }
}

/// What an entry of an archive holds, and what is said of it.
#[derive(PartialEq, Eq)]
struct Entry {
    content: Vec<u8>,
    mtime: Option<u64>,
    mode: Option<u32>,
}

/// The entries of a tar (gzipped or not) or zip archive, if it is one.
fn entries(bytes: &[u8]) -> Option<BTreeMap<String, Entry>> {
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return zip(bytes);
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .take(LIMIT * 4)
            .read_to_end(&mut plain)
            .ok()?;
        return tar(&plain);
    }
    // A tar: `ustar` at 257.
    if bytes.get(257..262) == Some(b"ustar") {
        return tar(bytes);
    }
    None
}

fn tar(bytes: &[u8]) -> Option<BTreeMap<String, Entry>> {
    let mut archive = tar::Archive::new(bytes);
    let mut out = BTreeMap::new();
    for entry in archive.entries().ok()? {
        let mut entry = entry.ok()?;
        let path = entry.path().ok()?.to_string_lossy().into_owned();
        let mtime = entry.header().mtime().ok();
        let mode = entry.header().mode().ok();
        let mut content = Vec::new();
        entry.by_ref().take(LIMIT).read_to_end(&mut content).ok()?;
        out.insert(
            path,
            Entry {
                content,
                mtime,
                mode,
            },
        );
    }
    Some(out)
}

fn zip(bytes: &[u8]) -> Option<BTreeMap<String, Entry>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    let mut out = BTreeMap::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).ok()?;
        let path = file.name().ok()?.into_owned();
        let mtime = file.last_modified().map(|d| {
            // Its fields, as a number that changes when one does.
            u64::from(d.year()) * 10_000_000_000
                + u64::from(d.month()) * 100_000_000
                + u64::from(d.day()) * 1_000_000
                + u64::from(d.hour()) * 10_000
                + u64::from(d.minute()) * 100
                + u64::from(d.second())
        });
        let mode = file.unix_mode();
        let mut content = Vec::new();
        file.by_ref().take(LIMIT).read_to_end(&mut content).ok()?;
        out.insert(
            path,
            Entry {
                content,
                mtime,
                mode,
            },
        );
    }
    Some(out)
}

fn archive(a: &BTreeMap<String, Entry>, b: &BTreeMap<String, Entry>) -> String {
    let mut said = Vec::new();
    let list = |names: Vec<&String>| -> String {
        let shown: Vec<&str> = names.iter().take(3).map(|s| s.as_str()).collect();
        match names.len() {
            n if n > 3 => format!("{} and {} more", shown.join(", "), n - 3),
            _ => shown.join(", "),
        }
    };
    let added: Vec<&String> = b.keys().filter(|k| !a.contains_key(*k)).collect();
    let removed: Vec<&String> = a.keys().filter(|k| !b.contains_key(*k)).collect();
    let both = a.iter().filter_map(|(k, x)| b.get(k).map(|y| (k, x, y)));
    let mut changed = Vec::new();
    let mut detail = None;
    let mut dated = Vec::new();
    let mut moded = Vec::new();
    for (name, x, y) in both {
        if x.content != y.content {
            if detail.is_none()
                && let Some(why) = explain(&x.content, &y.content)
            {
                detail = Some(format!("{name}: {why}"));
            }
            changed.push(name);
        } else if x.mtime != y.mtime {
            dated.push(name);
        } else if x.mode != y.mode {
            moded.push(name);
        }
    }
    if !changed.is_empty() {
        said.push(format!(
            "{} of {} entries changed ({})",
            changed.len(),
            a.len().max(b.len()),
            list(changed)
        ));
    }
    if !added.is_empty() {
        said.push(format!("new: {}", list(added)));
    }
    if !removed.is_empty() {
        said.push(format!("gone: {}", list(removed)));
    }
    if !dated.is_empty() {
        said.push(format!("the same content, another date: {}", list(dated)));
    }
    if !moded.is_empty() {
        said.push(format!("the same content, another mode: {}", list(moded)));
    }
    if said.is_empty() {
        // The same entries, all alike: the way the archive was written differs (its
        // order, its compression).
        said.push("the same entries, written otherwise (order or compression)".into());
    }
    if let Some(detail) = detail {
        said.push(detail);
    }
    format!("archive: {}", said.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_says_its_first_line_that_differs() {
        assert_eq!(explain(b"a\nb\n", b"a\nb\n"), None);
        assert_eq!(
            explain(b"name\nbuilt at 10:01\nok\n", b"name\nbuilt at 10:02\nok\n").unwrap(),
            "line 2 of 3: `built at 10:01` → `built at 10:02` (the only line that differs)"
        );
        assert_eq!(
            explain(b"a\nb\n", b"a\nc\nd\n").unwrap(),
            "line 2 of 3: `b` → `c` (2 lines differ)"
        );
        assert_eq!(
            explain(b"a\nb\n", b"a\r\nb\r\n").unwrap(),
            "the same lines, ended otherwise (line breaks)"
        );
        let long = format!("{}\n", "x".repeat(100));
        assert!(
            explain(long.as_bytes(), b"y\n")
                .unwrap()
                .starts_with(&format!("line 1 of 1: `{}…` → `y`", "x".repeat(60)))
        );
    }

    #[test]
    fn bytes_say_where_they_first_differ() {
        assert_eq!(
            explain(&[0, 1, 2, 3], &[0, 1, 9, 9]).unwrap(),
            "4 bytes, first differs at byte 2 (2 of 4 differ)"
        );
        assert_eq!(
            explain(&[0, 1, 2], &[0, 1, 2, 3]).unwrap(),
            "3 → 4 bytes, the same first 3 bytes"
        );
    }

    fn tarball(files: &[(&str, &[u8], u64)], gzip: bool) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content, mtime) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mtime(*mtime);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, *content).unwrap();
        }
        let plain = builder.into_inner().unwrap();
        if !gzip {
            return plain;
        }
        let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut out, &plain).unwrap();
        out.finish().unwrap()
    }

    #[test]
    fn what_only_one_of_two_files_says_tells_why() {
        let causes = |a: &[u8], b: &[u8]| difference(a, b).unwrap().causes;
        let program = |text: &str| [&[0x7f, b'E', 1, 2, 0][..], text.as_bytes(), &[0, 9]].concat();
        for (a, b, why) in [
            (
                "/home/ana/app/main.c:12",
                "/tmp/runix-1/main.c:12",
                "(`/home/ana/app/main.c`, `/tmp/runix-1/main.c`)",
            ),
            (
                "built Dec 22 2026 10:01:02",
                "built Dec 22 2026 10:01:09",
                "(`Dec 22 2026 10:01:02`, `Dec 22 2026 10:01:09`)",
            ),
            (
                "Tue Dec 22 10:01:02 UTC 2026",
                "Tue Dec 22 10:01:03 UTC 2026",
                "(`Dec 22 10:01:02 UTC 2026`, `Dec 22 10:01:03 UTC 2026`)",
            ),
            (
                "stamp=1766400000;",
                "stamp=1766400007;",
                "(`1766400000`, `1766400007`)",
            ),
            (
                "at 2026-12-22T10:01:02Z",
                "at 2026-12-22T10:01:03Z",
                "(`2026-12-22T10:01:02`, `2026-12-22T10:01:03`)",
            ),
        ] {
            let said = causes(&program(a), &program(b));
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said[0].contains(why), "{said:?}");
        }
        // What does not show why is not guessed: the same date in both, a folder in one.
        assert_eq!(
            causes(
                &program("of 2026-12-22 seed 81731"),
                &program("of 2026-12-22 seed 99182")
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            causes(&program("/tmp/runix-1/x"), &program("nothing of it")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_archive_says_its_entries_that_changed() {
        let before = tarball(
            &[
                ("app/bin", b"\x7fELF one", 1_700_000_000),
                ("app/README", b"read me\n", 1_700_000_000),
                ("app/old", b"x", 1_700_000_000),
            ],
            true,
        );
        let after = tarball(
            &[
                ("app/bin", b"\x7fELF two", 1_700_000_000),
                ("app/README", b"read me\n", 1_700_000_999),
                ("app/new", b"y", 1_700_000_000),
            ],
            true,
        );
        assert_eq!(
            explain(&before, &after).unwrap(),
            "archive: 1 of 3 entries changed (app/bin); new: app/new; gone: app/old; the same content, another date: app/README; app/bin: 8 bytes, first differs at byte 5 (3 of 8 differ)"
        );
        // Only the dates: what a build that stamps its time does.
        let plain = |mtime| tarball(&[("app/bin", b"same", mtime)], false);
        assert_eq!(
            explain(&plain(1), &plain(2)).unwrap(),
            "archive: the same content, another date: app/bin"
        );
    }

    #[test]
    fn a_zip_says_its_entries_that_changed() {
        let zipped = |content: &[u8]| {
            let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            out.start_file("site/index.html", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut out, content).unwrap();
            out.finish().unwrap().into_inner()
        };
        assert_eq!(
            explain(&zipped(b"<p>v1</p>\n"), &zipped(b"<p>v2</p>\n")).unwrap(),
            "archive: 1 of 1 entries changed (site/index.html); site/index.html: line 1 of 1: `<p>v1</p>` → `<p>v2</p>` (the only line that differs)"
        );
    }
}
