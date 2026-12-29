//! The licences the packages of a distribution say they have, in the words of each: Alpine
//! and today's Fedora write SPDX expressions, the older Red Hat `GPLv2+ and MIT`, Debian a
//! file that gives those of each part of the sources. What has no id of SPDX is told as it
//! is, under a `LicenseRef-` of its own: nothing is guessed.

use crate::licenses::{Expr, parse, today};
use crate::texts;

/// The ids of SPDX, those of its exceptions too.
const IDS: &str = include_str!("spdx.txt");

/// How SPDX names a licence it does not list.
pub(crate) const REFERENCE: &str = "LicenseRef-";

/// An id as SPDX writes it, whatever its case.
pub(crate) fn id(text: &str) -> Option<&'static str> {
    IDS.lines().find(|id| id.eq_ignore_ascii_case(text))
}

/// The words a distribution has for its licences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Words {
    Apk,
    Rpm,
    Debian,
}

impl Words {
    fn reference(self) -> &'static str {
        match self {
            Words::Apk => "LicenseRef-APK-",
            Words::Rpm => "LicenseRef-RPM-",
            Words::Debian => "LicenseRef-Debian-",
        }
    }

    /// The id of SPDX that a name is for sure.
    fn named(self, name: &str) -> Option<&'static str> {
        if let Some(id) = id(name) {
            return Some(id);
        }
        let lower = name.to_ascii_lowercase();
        let known = match (self, &*lower) {
            (Words::Rpm, "asl 1.1") => "Apache-1.1",
            (Words::Rpm, "asl 2.0") => "Apache-2.0",
            (Words::Rpm, "boost") => "BSL-1.0",
            (Words::Rpm, "cc0") => "CC0-1.0",
            (Words::Rpm, "gpl+") => "GPL-1.0-or-later",
            (Words::Rpm, "mplv1.1") => "MPL-1.1",
            (Words::Rpm, "mplv2.0") => "MPL-2.0",
            (Words::Debian, "expat") => "MIT",
            (Words::Debian, "apache-2") => "Apache-2.0",
            (Words::Debian, "cc0") => "CC0-1.0",
            _ => {
                // `GPLv2+` of Red Hat, `GPL-2+` of Debian. Its `LGPLv2` is 2.0 or 2.1.
                let (later, lower) = match lower.strip_suffix('+') {
                    Some(rest) => ("-or-later", rest),
                    None => ("-only", &*lower),
                };
                if let Some(version) = lower.strip_prefix("gfdl-niv-")
                    && self == Words::Debian
                {
                    return id(&format!("GFDL-{version}-no-invariants{later}"));
                }
                let mark = if self == Words::Rpm { 'v' } else { '-' };
                let (family, version) = lower.split_once(mark)?;
                let gnu = matches!(family, "gpl" | "lgpl" | "agpl")
                    || (family == "gfdl" && self == Words::Debian);
                if !gnu || (self == Words::Rpm && family == "lgpl" && version == "2") {
                    return None;
                }
                let dot = if version.contains('.') { "" } else { ".0" };
                return id(&format!("{family}-{version}{dot}{later}"));
            }
        };
        Some(known)
    }

    /// A name, as a licence of an expression.
    fn licence(self, name: &str) -> String {
        if name.starts_with(REFERENCE) {
            return name.to_owned();
        }
        // `GPL-2 with Linux-syscall-note exception`
        let alone = name.strip_suffix(" exception").and_then(id);
        if let Some(id) = alone.or_else(|| self.named(name)) {
            return today(id);
        }
        // `MIT BSD-2-Clause`, of older packages of Alpine.
        let each: Option<Vec<&str>> = name.split(' ').map(id).collect();
        if let Some(each) = each {
            return format!("({})", each.join(" AND "));
        }
        reference(self.reference(), name)
    }

    /// What a package says, as an expression of SPDX; none when it cannot be read as one.
    pub(crate) fn expression(self, said: &str) -> Option<String> {
        let mut out = String::new();
        let mut name: Vec<&str> = Vec::new();
        // Read from its end, a comma of Debian binds less than what is around it.
        let said = match self {
            Words::Debian => commas(said),
            _ => said.to_owned(),
        };
        let spaced = said.replace('(', " ( ").replace(')', " ) ");
        let words: Vec<&str> = spaced.split_whitespace().collect();
        for (at, word) in words.iter().enumerate() {
            let operator = match word.to_ascii_lowercase().as_str() {
                "and" | "&" => " AND ",
                "or" | "|" => " OR ",
                "with" if words.get(at + 1).is_some_and(|next| id(next).is_some()) => " WITH ",
                "(" => "(",
                ")" => ")",
                _ => {
                    name.push(word);
                    continue;
                }
            };
            if !name.is_empty() {
                out.push_str(&self.licence(&name.join(" ")));
                name.clear();
            }
            out.push_str(operator);
        }
        if !name.is_empty() {
            out.push_str(&self.licence(&name.join(" ")));
        }
        Some(written(&parse(&out).ok()?))
    }
}

/// A name without an id of SPDX, as it takes them.
fn reference(start: &str, name: &str) -> String {
    let mut out = start.to_owned();
    for c in name.replace('+', " or later").chars() {
        match c {
            c if c.is_ascii_alphanumeric() || c == '.' => out.push(c),
            _ if out.ends_with('-') => {}
            _ => out.push('-'),
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// An expression as an SPDX document has it, where every id is one of SPDX or described in
/// it: `Ruby OR BSDL` is `Ruby OR LicenseRef-BSDL` there.
pub(crate) fn declared(said: &str) -> Option<String> {
    fn listed(expr: Expr) -> Expr {
        let one = |name: String| {
            let known = name.starts_with(REFERENCE)
                || id(&name).is_some()
                || id(name.trim_end_matches('+')).is_some();
            if known {
                name
            } else {
                reference(REFERENCE, &name)
            }
        };
        match expr {
            Expr::License(id) => Expr::License(one(id)),
            // An exception cannot be described: the licence is told with it.
            Expr::With(licence, exception) if id(&exception).is_none() => {
                Expr::License(reference(REFERENCE, &format!("{licence} with {exception}")))
            }
            Expr::With(licence, exception) => Expr::With(one(licence), exception),
            Expr::And(all) => Expr::And(all.into_iter().map(listed).collect()),
            Expr::Or(all) => Expr::Or(all.into_iter().map(listed).collect()),
        }
    }
    Some(written(&listed(parse(said).ok()?)))
}

/// `GPL-2+ or Expat, and ISC` is `(GPL-2+ or Expat) and (ISC)`.
fn commas(said: &str) -> String {
    let mut parts = said.split(',').map(str::trim).filter(|p| !p.is_empty());
    let Some(first) = parts.next() else {
        return String::new();
    };
    let mut out = first.to_owned();
    for part in parts {
        let lower = part.to_ascii_lowercase();
        let (operator, rest) = if lower.starts_with("and ") {
            ("and", &part[4..])
        } else if lower.starts_with("or ") {
            ("or", &part[3..])
        } else {
            ("and", part)
        };
        out = format!("({out}) {operator} ({rest})");
    }
    out
}

/// An expression as it is written, each of its licences told once.
fn written(expr: &Expr) -> String {
    fn several(all: &[Expr], and: bool, out: &mut Vec<String>) {
        for one in all {
            match one {
                Expr::And(inside) if and => several(inside, and, out),
                Expr::Or(inside) if !and => several(inside, and, out),
                _ => {
                    let one = match one {
                        Expr::And(_) | Expr::Or(_) => match written(one) {
                            // It was of one licence, said twice.
                            alone if !alone.contains(' ') => alone,
                            several => format!("({several})"),
                        },
                        _ => written(one),
                    };
                    if !out.contains(&one) {
                        out.push(one);
                    }
                }
            }
        }
    }
    let (all, and) = match expr {
        Expr::License(id) => return id.clone(),
        Expr::With(id, exception) => return format!("{id} WITH {exception}"),
        Expr::And(all) => (all, true),
        Expr::Or(all) => (all, false),
    };
    let mut out = Vec::new();
    several(all, and, &mut out);
    out.join(if and { " AND " } else { " OR " })
}

/// The licence of a package of Debian, by its `copyright`: those of all the parts of its
/// sources when the file is one that programs read, else the one its text is.
pub(crate) fn debian(copyright: &str) -> Result<String, String> {
    let copyright = copyright.replace("\r\n", "\n");
    let format = |line: &str| line.starts_with("Format") && line.contains("copyright-format");
    if !copyright.lines().take(5).any(format) {
        return texts::licence(&copyright)
            .ok_or_else(|| "its copyright file is written for people only".to_owned());
    }
    let mut parts = Vec::new();
    for paragraph in copyright.split("\n\n") {
        let field = |key: &str| {
            let of = |line: &str| {
                let (start, value) = line.split_once(':')?;
                (start.eq_ignore_ascii_case(key)).then(|| value.trim().to_owned())
            };
            paragraph.lines().find_map(of)
        };
        // One alone gives the text of a licence named by the others.
        if field("Files").is_none() && field("Format").is_none() {
            continue;
        }
        if let Some(said) = field("License").filter(|said| !said.is_empty()) {
            let read = Words::Debian.expression(&said);
            parts.push(read.ok_or_else(|| format!("its copyright file says `{said}`"))?);
        }
    }
    if parts.is_empty() {
        return Err("its copyright file names no licence".to_owned());
    }
    let whole = format!("({})", parts.join(") AND ("));
    Ok(written(&parse(&whole)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_each_distribution_writes() {
        for (words, said, is) in [
            (Words::Apk, "MIT AND bsd-2-clause", "MIT AND BSD-2-Clause"),
            (Words::Apk, "MIT BSD-2-Clause", "MIT AND BSD-2-Clause"),
            (Words::Apk, "custom:thing", "LicenseRef-APK-custom-thing"),
            (
                Words::Apk,
                "GPL-2.0-or-later WITH Bison-exception-2.2",
                "GPL-2.0-or-later WITH Bison-exception-2.2",
            ),
            (
                Words::Rpm,
                "GPLv2+ and (MIT or ASL 2.0) and GPLv2+ and Public Domain",
                "GPL-2.0-or-later AND (MIT OR Apache-2.0) AND LicenseRef-RPM-Public-Domain",
            ),
            // 2.0 or 2.1, and which text of BSD: not said.
            (
                Words::Rpm,
                "LGPLv2+ or BSD",
                "LicenseRef-RPM-LGPLv2-or-later OR LicenseRef-RPM-BSD",
            ),
            (
                Words::Rpm,
                "GPLv3+ with exceptions",
                "LicenseRef-RPM-GPLv3-or-later-with-exceptions",
            ),
            (
                Words::Rpm,
                "AGPLv3 and LGPLv3+",
                "AGPL-3.0-only AND LGPL-3.0-or-later",
            ),
            (
                Words::Debian,
                "GPL-2+ or Expat, and LGPL-2.1",
                "(GPL-2.0-or-later OR MIT) AND LGPL-2.1-only",
            ),
            (
                Words::Debian,
                "GPL-2 with Linux-syscall-note exception and LGPL-2.1+",
                "GPL-2.0-only WITH Linux-syscall-note AND LGPL-2.1-or-later",
            ),
            (
                Words::Debian,
                "GFDL-NIV-1.3+ and GPL-3+ with Bison exception",
                "GFDL-1.3-no-invariants-or-later AND LicenseRef-Debian-GPL-3-or-later-with-Bison-exception",
            ),
        ] {
            assert_eq!(words.expression(said).as_deref(), Some(is), "{said}");
        }
        for wrong in ["", "MIT and", "(MIT", ") or ("] {
            assert_eq!(Words::Rpm.expression(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn what_an_spdx_document_may_say() {
        for (said, is) in [
            ("MIT/Apache-2.0+", Some("MIT OR Apache-2.0+")),
            (
                "Ruby OR (BSDL AND MIT)",
                Some("Ruby OR (LicenseRef-BSDL AND MIT)"),
            ),
            ("MIT WITH luck", Some("LicenseRef-MIT-with-luck")),
            ("SEE LICENSE IN x", None),
        ] {
            assert_eq!(declared(said).as_deref(), is, "{said}");
        }
    }

    #[test]
    fn the_copyright_file_of_debian() {
        let read = "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\nUpstream-Name: a\n\nFiles: *\nCopyright: 2020 Somebody\nLicense: Expat\n\nFiles: b/*\nCopyright: 2020 Somebody\nLicense: BSD-3-clause or Expat\n text\n\nFiles: debian/*\nLicense: Expat\n\nLicense: Expat\n Permission is hereby granted\n";
        assert_eq!(debian(read).as_deref(), Ok("MIT AND (BSD-3-Clause OR MIT)"));
        assert!(debian("This package was debianized by Somebody.").is_err());
        assert!(debian(&read.replace("License: ", "Licence: ")).is_err());
    }
}
