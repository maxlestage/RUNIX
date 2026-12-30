//! The translations: `.strings` and `.stringsdict` by language, and `.xcstrings`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value as Json;

use crate::disk::{Disk, shown};
use crate::plist::{self, Value};
use crate::{Finding, Severity, finding};

/// What a text waits for (`%@`, `%1$d`), by position: a `%d` given a text ends the
/// application, or shows nothing that makes sense.
pub fn waited(text: &str) -> BTreeMap<usize, char> {
    static SPECIFIER: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"%(?:(\d+)\$)?([-+ #0']*)(\*|\d+)?(?:\.(\*|\d+))?(?:hh|h|ll|l|q|L|z|t|j)?([@dDiuUxXoOfFeEgGcCsSpaA%])|%#@\w+@")
            .ok()
    });
    let mut out = BTreeMap::new();
    let mut next = 1;
    for found in SPECIFIER.iter().flat_map(|r| r.captures_iter(text)) {
        let Some(kind) = found.get(5).and_then(|k| k.as_str().chars().next()) else {
            out.insert(next, '#');
            next += 1;
            continue;
        };
        // `100 % de…` is not one that waits for a number.
        let flags = found.get(2).map_or("", |f| f.as_str());
        if kind == '%' || (flags.contains(' ') && found.get(3).is_none()) {
            continue;
        }
        let kind = match kind {
            'd' | 'D' | 'i' | 'u' | 'U' | 'x' | 'X' | 'o' | 'O' | 'c' | 'C' => 'd',
            'f' | 'F' | 'e' | 'E' | 'g' | 'G' | 'a' | 'A' => 'f',
            other => other,
        };
        let stars = [found.get(3), found.get(4)];
        for _ in stars.iter().flatten().filter(|s| s.as_str() == "*") {
            out.insert(next, 'd');
            next += 1;
        }
        let at = match found.get(1).and_then(|n| n.as_str().parse().ok()) {
            Some(at) => at,
            None => {
                next += 1;
                next - 1
            }
        };
        out.insert(at, kind);
    }
    out
}

/// Why a translation does not go with the text it is of.
fn differs(of: &str, translated: &str) -> Option<String> {
    let (due, found) = (waited(of), waited(translated));
    let name = |kind: char| match kind {
        '#' => "a plural".to_owned(),
        kind => format!("`%{kind}`"),
    };
    (found.iter()).find_map(|(at, kind)| match due.get(at) {
        Some(other) if other == kind || *other == '#' || *kind == '#' => None,
        Some(other) => Some(format!(
            "its value {at} is {}, and it is given {}",
            name(*kind),
            name(*other)
        )),
        None => Some(format!("it waits for {} that nothing gives", name(*kind))),
    })
}

/// The language of a file of translations, and the table they are of.
fn language(file: &Path) -> Option<(String, PathBuf)> {
    let folder = file.parent()?;
    let language = folder.file_name()?.to_str()?.strip_suffix(".lproj")?;
    Some((
        language.to_owned(),
        folder.parent()?.join(file.file_name()?),
    ))
}

/// Looks at the files of translations of a project.
pub fn tables(disk: &mut Disk, files: &[PathBuf], source: Option<&str>, out: &mut Vec<Finding>) {
    let mut tables: BTreeMap<PathBuf, BTreeMap<String, (PathBuf, Value)>> = BTreeMap::new();
    for file in files {
        let ending = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let Some(bytes) = disk.read(file) else {
            continue;
        };
        let name = shown(file);
        let place = language(file).map_or(String::new(), |(l, _)| l);
        let read = if ending == "strings" {
            plist::strings(&bytes)
        } else {
            plist::parse(&bytes)
        };
        let value = match read {
            Ok(value) => value,
            Err((_, why)) if why.contains("binary") => continue,
            Err((line, why)) => {
                out.push(finding(
                    "translation-unreadable",
                    Severity::High,
                    &name,
                    line,
                    &place,
                    format!("it cannot be read, and the build stops: {why}"),
                ));
                continue;
            }
        };
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for entry in value.entries() {
            if let Some(first) = seen.insert(&entry.key, entry.line) {
                out.push(finding(
                    "translation-twice",
                    Severity::Medium,
                    &name,
                    entry.line,
                    &place,
                    format!(
                        "`{}` is already translated at line {first}: one of the two is not used",
                        short(&entry.key)
                    ),
                ));
            }
            if ending == "stringsdict" && entry.value.get("NSStringLocalizedFormatKey").is_none() {
                let wide = entry.value.get("NSStringVariableWidthRuleType").is_some();
                if !wide {
                    out.push(finding(
                        "translation-unreadable",
                        Severity::Medium,
                        &name,
                        entry.line,
                        &place,
                        format!(
                            "`{}` has no NSStringLocalizedFormatKey: its plurals are not used",
                            short(&entry.key)
                        ),
                    ));
                }
            }
        }
        if ending == "strings"
            && let Some((language, table)) = language(file)
        {
            let of = tables.entry(table).or_default();
            of.insert(language, (file.clone(), value));
        }
    }
    for table in tables.values() {
        // The texts written in the views themselves have no language: `Base`.
        let of =
            (["Base"].into_iter().chain(source).chain(["en"])).find(|l| table.contains_key(*l));
        let Some(of) = of else { continue };
        let reference = &table[of].1;
        let texts: HashMap<&str, &str> = (reference.entries().iter())
            .filter_map(|e| Some((e.key.as_str(), e.value.text()?)))
            .collect();
        for (language, (file, value)) in table {
            if language == of {
                continue;
            }
            let name = shown(file);
            let keys: BTreeSet<&str> = value.entries().iter().map(|e| e.key.as_str()).collect();
            let missing: Vec<&str> = (reference.entries().iter())
                .map(|e| e.key.as_str())
                .filter(|k| !keys.contains(k))
                .collect();
            if let Some(first) = missing.first() {
                let more = match missing.len() - 1 {
                    0 => String::new(),
                    n => format!(" and {n} more"),
                };
                out.push(finding(
                    "translation-missing",
                    Severity::Low,
                    &name,
                    1,
                    language,
                    format!("`{}`{more} of `{of}` are not translated", short(first)),
                ));
            }
            for entry in value.entries() {
                let (Some(text), Some(source)) = (entry.value.text(), texts.get(&*entry.key))
                else {
                    continue;
                };
                if let Some(why) = differs(source, text) {
                    out.push(finding(
                        "translation-format",
                        Severity::High,
                        &name,
                        entry.line,
                        language,
                        format!("`{}`: {why}", short(&entry.key)),
                    ));
                }
            }
        }
    }
}

fn short(key: &str) -> String {
    let mut out: String = key.chars().take(60).collect();
    if out.len() < key.len() {
        out.push('…');
    }
    out.replace('\n', " ")
}

/// Looks at a catalog of texts (`.xcstrings`).
pub fn catalog(disk: &mut Disk, file: &Path, out: &mut Vec<Finding>) {
    let Some(text) = disk.text(file) else { return };
    let name = shown(file);
    let whole: Json = match serde_json::from_str(&text) {
        Ok(whole) => whole,
        Err(e) => {
            out.push(finding(
                "translation-unreadable",
                Severity::High,
                &name,
                e.line().max(1),
                "",
                format!("it is not JSON, and the build stops: {e}"),
            ));
            return;
        }
    };
    let source = whole.get("sourceLanguage").and_then(Json::as_str);
    let source = source.unwrap_or("en");
    let strings = whole.get("strings").and_then(Json::as_object);
    let line = |key: &str| {
        let quoted = Json::from(key).to_string();
        (text.match_indices(&quoted))
            .find(|(at, _)| text[at + quoted.len()..].trim_start().starts_with(':'))
            .map_or(1, |(at, _)| 1 + text[..at].matches('\n').count())
    };
    let mut languages = BTreeSet::new();
    let each = strings.into_iter().flatten().filter(|(_, v)| {
        v.get("shouldTranslate") != Some(&Json::Bool(false))
            && v.get("extractionState").and_then(Json::as_str) != Some("stale")
    });
    let each: Vec<(&String, &Json)> = each.collect();
    for (_, value) in &each {
        let of = value.get("localizations").and_then(Json::as_object);
        languages.extend(of.into_iter().flatten().map(|(l, _)| l.clone()));
    }
    languages.remove(source);
    for language in &languages {
        let mut missing = Vec::new();
        for (key, value) in &each {
            let of = |language: &str| {
                let unit = value
                    .get("localizations")?
                    .get(language)?
                    .get("stringUnit")?;
                Some((
                    unit.get("value")?.as_str()?,
                    unit.get("state").and_then(Json::as_str).unwrap_or_default(),
                ))
            };
            if value
                .get("localizations")
                .and_then(|l| l.get(language))
                .is_none()
            {
                missing.push(key.as_str());
                continue;
            }
            // Its plurals and its devices are variations, not one text.
            let Some((translated, state)) = of(language) else {
                continue;
            };
            if state == "new" {
                missing.push(key);
                continue;
            }
            let given = of(source).map_or(key.as_str(), |(v, _)| v);
            if let Some(why) = differs(given, translated) {
                out.push(finding(
                    "translation-format",
                    Severity::High,
                    &name,
                    line(key),
                    language,
                    format!("`{}`: {why}", short(key)),
                ));
            }
        }
        if let Some(first) = missing.first() {
            let more = match missing.len() - 1 {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            out.push(finding(
                "translation-missing",
                Severity::Low,
                &name,
                line(first),
                language,
                format!("`{}`{more} are not translated", short(first)),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_text_waits_for() {
        let of = |text: &str| waited(text).into_iter().collect::<Vec<_>>();
        assert_eq!(of("%@ has %d of %.2f"), [(1, '@'), (2, 'd'), (3, 'f')]);
        assert_eq!(of("%2$lld à %1$@"), [(1, '@'), (2, 'd')]);
        assert_eq!(of("100 % de réduction, 5%% ou 50%"), []);
        assert!(differs("%@ of %d", "%2$d de %1$@").is_none());
        assert!(differs("%@ of %d", "%@").is_none(), "fewer is no harm");
        assert_eq!(
            differs("%@ of %d", "%d de %@").unwrap(),
            "its value 1 is `%d`, and it is given `%@`"
        );
        assert!(differs("All", "%@").unwrap().contains("nothing gives"));
    }
}
