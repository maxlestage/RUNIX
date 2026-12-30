//! The build settings of a configuration: those of the project and of its target, those of
//! their `.xcconfig` files, what each inherits, and the variables they are written with.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::disk::{Disk, plain, shown};
use crate::plist::{Value, What};

/// A setting as it is written, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct Written {
    pub value: String,
    pub file: String,
    pub line: usize,
}

type Layer = BTreeMap<String, Written>;

/// The settings of a configuration of a target, the ones that win last.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    layers: Vec<Layer>,
    /// What Xcode itself gives.
    given: BTreeMap<String, String>,
    /// An `.xcconfig` that is not there (one that CocoaPods or Flutter makes): what is
    /// not set may be set in it.
    pub partial: bool,
}

/// What `$(SRCROOT)` becomes: the folder of the project, wherever it is.
pub const SOURCE: &str = "//SRCROOT";

/// How long a setting may become with its variables: beyond, it is one that names itself.
const LONGEST: usize = 100_000;

/// The settings being read, each within the one before, and how many more may be.
struct Trail {
    open: Vec<String>,
    left: u32,
}

impl Trail {
    fn new() -> Trail {
        Trail {
            open: Vec::new(),
            left: 5_000,
        }
    }
}

impl Settings {
    pub fn give(&mut self, key: &str, value: impl Into<String>) {
        self.given.insert(key.to_owned(), value.into());
    }

    /// Those of `buildSettings`, over the ones before.
    pub fn written(&mut self, settings: Option<&Value>, file: &str) {
        let mut layer = Layer::new();
        for entry in settings.map(Value::entries).unwrap_or_default() {
            let value = match &entry.value.what {
                What::Text(text) => text.clone(),
                What::Array(items) => {
                    let items: Vec<&str> = items.iter().filter_map(Value::text).collect();
                    items.join(" ")
                }
                _ => continue,
            };
            let written = Written {
                value,
                file: file.to_owned(),
                line: entry.line,
            };
            layer.insert(entry.key.clone(), written);
        }
        self.layers.push(layer);
    }

    /// Those of an `.xcconfig`, over the ones before, with the files it includes.
    pub fn file(&mut self, disk: &mut Disk, path: &Path) {
        let mut layer = Layer::new();
        let mut open = HashSet::new();
        self.partial |= !read_file(disk, path, &mut layer, &mut open);
        self.layers.push(layer);
    }

    /// Where a setting that wins is written: with no condition, or else with one.
    pub fn whence(&self, key: &str) -> Option<&Written> {
        let conditional = |name: &str| {
            name.strip_prefix(key)
                .is_some_and(|rest| rest.starts_with('['))
        };
        (self.layers.iter().rev())
            .find_map(|l| l.get(key))
            .or_else(|| {
                (self.layers.iter().rev())
                    .find_map(|l| l.iter().find(|(name, _)| conditional(name)).map(|(_, w)| w))
            })
    }

    /// The value of a setting with its variables, `None` when it is not set. What names a
    /// variable that nothing sets is left as it is written: see [`known`].
    pub fn get(&self, key: &str) -> Option<String> {
        self.at(key, self.layers.len(), &mut Trail::new())
    }

    /// The value for an SDK: `KEY[sdk=iphoneos*]` before `KEY`.
    pub fn on(&self, key: &str, sdk: &str) -> Option<String> {
        for (depth, layer) in self.layers.iter().enumerate().rev() {
            for (name, written) in layer {
                let Some(rest) = name.strip_prefix(key) else {
                    continue;
                };
                let conditions = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']'));
                let held = conditions.is_some_and(|c| {
                    (c.replace("][", ",").split(',')).all(|c| match c.trim().split_once('=') {
                        Some(("sdk", pattern)) => match pattern.strip_suffix('*') {
                            Some(start) => sdk.starts_with(start),
                            None => sdk == pattern,
                        },
                        _ => false,
                    })
                });
                if held {
                    return Some(self.with(&written.value, key, depth, &mut Trail::new()));
                }
            }
            if layer.contains_key(key) {
                break;
            }
        }
        self.get(key)
    }

    /// The files a setting names, from `folder`, the one of the project; `None` when it is
    /// not set, or when a part of it is not known.
    pub fn path(&self, key: &str, folder: &Path) -> Option<PathBuf> {
        let value = self.get(key).filter(|v| known(v))?;
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        match value.strip_prefix(SOURCE) {
            Some(rest) => plain(&folder.join(rest.trim_start_matches('/'))),
            None => plain(&folder.join(value)),
        }
    }

    /// Whether a setting is on; what is not set is `usual`.
    pub fn yes(&self, key: &str, usual: bool) -> bool {
        self.get(key)
            .map_or(usual, |v| matches!(v.as_str(), "YES" | "true" | "1"))
    }

    /// A text with the settings it names.
    pub fn expand(&self, text: &str) -> String {
        self.with(text, "", self.layers.len(), &mut Trail::new())
    }

    fn at(&self, key: &str, below: usize, trail: &mut Trail) -> Option<String> {
        for depth in (0..below).rev() {
            if let Some(written) = self.layers[depth].get(key) {
                return Some(self.with(&written.value, key, depth, trail));
            }
        }
        self.given.get(key).cloned()
    }

    /// `text`, the value of `key` in the layer `depth`, with its variables.
    fn with(&self, text: &str, key: &str, depth: usize, trail: &mut Trail) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let close = match rest.as_bytes().get(1) {
                Some(b'(') => ')',
                Some(b'{') => '}',
                _ => {
                    out.push('$');
                    rest = &rest[1..];
                    continue;
                }
            };
            let Some(end) = closing(&rest[2..], &rest[1..2], close) else {
                break;
            };
            let whole = &rest[..2 + end + 1];
            let inside = &rest[2..2 + end];
            rest = &rest[2 + end + 1..];
            // `$(A_$(B))`.
            let inside = if inside.contains('$') {
                self.with(inside, key, depth, trail)
            } else {
                inside.to_owned()
            };
            let mut parts = inside.split(':');
            let name = parts.next().unwrap_or_default();
            let inherits = name == "inherited" || name == key;
            let mark = format!("{name}@{}", if inherits { depth } else { usize::MAX });
            let value = if trail.open.contains(&mark) || trail.open.len() > 50 || trail.left == 0 {
                None
            } else {
                trail.left -= 1;
                trail.open.push(mark);
                let value = if inherits {
                    Some(self.at(key, depth, trail).unwrap_or_default())
                } else {
                    self.at(name, self.layers.len(), trail)
                };
                trail.open.pop();
                value
            };
            match modified(value, parts) {
                Some(value) if out.len() + value.len() < LONGEST => out.push_str(&value),
                _ => out.push_str(whole),
            }
        }
        out.push_str(rest);
        out
    }
}

/// Where the parenthesis that is open closes.
fn closing(text: &str, open: &str, close: char) -> Option<usize> {
    let open = open.chars().next()?;
    let mut depth = 0;
    for (at, c) in text.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            if depth == 0 {
                return Some(at);
            }
            depth -= 1;
        }
    }
    None
}

/// `$(NAME:rfc1034identifier)` and the like.
fn modified<'a>(value: Option<String>, how: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut value = value;
    for modifier in how {
        if let Some(usual) = modifier.strip_prefix("default=") {
            if value.as_ref().is_none_or(String::is_empty) {
                value = Some(usual.to_owned());
            }
            continue;
        }
        let of = value.take()?;
        value = Some(match modifier {
            "lower" => of.to_lowercase(),
            "upper" => of.to_uppercase(),
            "rfc1034identifier" => {
                let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
                (of.chars())
                    .map(|c| if plain(c) { c } else { '-' })
                    .collect()
            }
            "c99extidentifier" | "identifier" => (of.chars())
                .map(|c| if c.is_alphanumeric() { c } else { '_' })
                .collect(),
            _ => return None,
        });
    }
    value
}

/// A value whose every variable was found.
pub fn known(value: &str) -> bool {
    !value.contains("$(") && !value.contains("${")
}

/// Reads an `.xcconfig` into a layer; `false` when it, or one it includes, is not there.
fn read_file(disk: &mut Disk, path: &Path, layer: &mut Layer, open: &mut HashSet<PathBuf>) -> bool {
    if open.len() > 100 || !open.insert(path.to_owned()) {
        return true;
    }
    let Some(text) = disk.text(path) else {
        return false;
    };
    let mut whole = true;
    let file = shown(path);
    for (n, line) in text.lines().enumerate() {
        let line = line.split("//").next().unwrap_or_default().trim();
        let included = line
            .strip_prefix("#include")
            .map(|rest| rest.trim_start_matches('?').trim().trim_matches('"'));
        if let Some(name) = included {
            let to = path.parent().unwrap_or(Path::new("")).join(name);
            whole &= plain(&to).is_some_and(|to| read_file(disk, &to, layer, open));
            continue;
        }
        // `KEY[sdk=iphoneos*] = value`: the first `=` outside of the brackets.
        let mut inside = false;
        let equal = line.char_indices().find(|(_, c)| {
            match c {
                '[' => inside = true,
                ']' => inside = false,
                _ => {}
            }
            *c == '=' && !inside
        });
        let Some((at, _)) = equal else { continue };
        let written = Written {
            value: line[at + 1..].trim().trim_end_matches(';').to_owned(),
            file: file.clone(),
            line: n + 1,
        };
        layer.insert(line[..at].trim().to_owned(), written);
    }
    whole
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(settings: &mut Settings, text: &str) {
        let value = crate::plist::parse(text.as_bytes()).unwrap();
        settings.written(Some(&value), "p");
    }

    #[test]
    fn a_setting_inherits_and_names_others() {
        let mut s = Settings::default();
        s.give("TARGET_NAME", "My App");
        layer(
            &mut s,
            "{FLAGS = \"-a\"; BASE = \"com.example\"; ID = \"$(BASE).none\"; SDKROOT = iphoneos;}",
        );
        layer(
            &mut s,
            "{FLAGS = (\"$(inherited)\", \"-b\"); ID = \"$(BASE).$(PRODUCT_NAME:rfc1034identifier:lower)\"; PRODUCT_NAME = \"$(TARGET_NAME)\"; LOOP = \"$(LOOP2)\"; LOOP2 = \"${LOOP}\"; NAMED = \"$(X_$(SDKROOT))\"; X_iphoneos = yes; OF = \"$(NOT_SET)/a\"; USUAL = \"$(NOT_SET:default=1)\"; \"SIGN[sdk=iphoneos*]\" = dist; SIGN = dev;}",
        );
        let get = |key: &str| s.get(key).unwrap();
        assert_eq!(get("FLAGS"), "-a -b");
        assert_eq!(get("ID"), "com.example.my-app");
        assert_eq!(get("NAMED"), "yes");
        assert_eq!(
            (get("OF").as_str(), get("USUAL").as_str()),
            ("$(NOT_SET)/a", "1")
        );
        assert!(!known(&get("LOOP")) && !known(&get("OF")) && known(&get("ID")));
        assert_eq!(s.on("SIGN", "iphoneos").unwrap(), "dist");
        assert_eq!(s.on("SIGN", "iphonesimulator").unwrap(), "dev");
        assert_eq!(s.get("NOT_SET"), None);
        assert_eq!(s.whence("ID").unwrap().line, 1);
    }

    #[test]
    fn settings_that_grow_without_end_are_left_as_written() {
        let mut s = Settings::default();
        let mut text = String::from("{A0 = \"0123456789\";");
        for i in 1..40 {
            let before = i - 1;
            text += &format!("A{i} = \"$(A{before})$(A{before})\";");
        }
        layer(&mut s, &(text + "}"));
        let _ = s.get("A39");
        assert_eq!(s.get("A3").unwrap().len(), 80);
    }

    #[test]
    fn a_file_of_settings_includes_others() {
        let dir = std::env::temp_dir().join(format!("runix-xcconfig-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("c")).unwrap();
        std::fs::write(
            dir.join("a.xcconfig"),
            "#include \"c/b.xcconfig\"\n// no\nID = com.$(TEAM) // why\nS[sdk=iphoneos*] = x=y;\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("c/b.xcconfig"),
            "TEAM = acme\nID = none\n#include? \"../made.xcconfig\"\n#include \"../a.xcconfig\"\n",
        )
        .unwrap();
        let mut s = Settings::default();
        s.file(&mut Disk::of(&dir), Path::new("a.xcconfig"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(s.get("ID").unwrap(), "com.acme");
        assert_eq!(s.on("S", "iphoneos").unwrap(), "x=y");
        assert!(s.partial, "one it includes is not there");
        let whence = s.whence("TEAM").unwrap();
        assert_eq!((whence.file.as_str(), whence.line), ("c/b.xcconfig", 1));
    }
}
