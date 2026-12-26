//! The licences of the packages of a project, and a policy over them. A licence is an
//! SPDX expression (`MIT OR Apache-2.0`, `(MIT OR Apache-2.0) AND Unicode-3.0`,
//! `Apache-2.0 WITH LLVM-exception`; the old `MIT/Apache-2.0` of Cargo is an `OR`),
//! read where the package says it: the `license` of each package in a
//! `package-lock.json`; for a crate, its `Cargo.toml` in the local registry of Cargo
//! (or the checkout of its Git repository), then the API of crates.io. A package is
//! accepted when one of the ways its expression allows uses no refused licence.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::Component;

/// An SPDX licence expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    /// A licence id (`MIT`, `LicenseRef-…`).
    License(String),
    /// A licence with an exception (`Apache-2.0 WITH LLVM-exception`).
    With(String, String),
    And(Vec<Expr>),
    Or(Vec<Expr>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Open,
    Close,
    And,
    Or,
    With,
    Id(String),
}

fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<Token>| {
        if word.is_empty() {
            return;
        }
        out.push(match word.to_ascii_uppercase().as_str() {
            "AND" => Token::And,
            "OR" => Token::Or,
            "WITH" => Token::With,
            _ => Token::Id(word.clone()),
        });
        word.clear();
    };
    for c in text.chars() {
        match c {
            '(' | ')' | '/' => {
                flush(&mut word, &mut out);
                out.push(match c {
                    '(' => Token::Open,
                    ')' => Token::Close,
                    _ => Token::Or,
                });
            }
            c if c.is_whitespace() => flush(&mut word, &mut out),
            c if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | ':') => word.push(c),
            c => return Err(format!("`{c}` in a licence expression")),
        }
    }
    flush(&mut word, &mut out);
    Ok(out)
}

/// The most parentheses one in another: each is a call in the one before, and the licence
/// a package gives itself must not take the stack of what reads it.
const MOST_NESTED: usize = 50;

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    nested: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut all = vec![self.and()?];
        while self.peek() == Some(&Token::Or) {
            self.at += 1;
            all.push(self.and()?);
        }
        Ok(if all.len() == 1 {
            all.remove(0)
        } else {
            Expr::Or(all)
        })
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut all = vec![self.with()?];
        while self.peek() == Some(&Token::And) {
            self.at += 1;
            all.push(self.with()?);
        }
        Ok(if all.len() == 1 {
            all.remove(0)
        } else {
            Expr::And(all)
        })
    }

    fn with(&mut self) -> Result<Expr, String> {
        match self.tokens.get(self.at).cloned() {
            Some(Token::Open) => {
                self.at += 1;
                self.nested += 1;
                if self.nested > MOST_NESTED {
                    return Err(format!("more than {MOST_NESTED} `(` one in another"));
                }
                let inner = self.or()?;
                self.nested -= 1;
                if self.peek() != Some(&Token::Close) {
                    return Err("a `(` without its `)`".into());
                }
                self.at += 1;
                Ok(inner)
            }
            Some(Token::Id(id)) => {
                self.at += 1;
                if self.peek() == Some(&Token::With) {
                    self.at += 1;
                    match self.tokens.get(self.at).cloned() {
                        Some(Token::Id(exception)) => {
                            self.at += 1;
                            Ok(Expr::With(id, exception))
                        }
                        _ => Err(format!("`{id} WITH` without an exception")),
                    }
                } else {
                    Ok(Expr::License(id))
                }
            }
            Some(token) => Err(format!("{token:?} where a licence was expected")),
            None => Err("a licence expected at the end".into()),
        }
    }
}

/// Reads an SPDX licence expression.
pub fn parse(text: &str) -> Result<Expr, String> {
    let mut parser = Parser {
        tokens: tokens(text)?,
        at: 0,
        nested: 0,
    };
    if parser.tokens.is_empty() {
        return Err("an empty licence expression".into());
    }
    let expr = parser.or()?;
    if parser.at != parser.tokens.len() {
        return Err(format!(
            "{:?} after the expression",
            parser.tokens[parser.at]
        ));
    }
    Ok(expr)
}

/// Which licences may be used: none refused (`deny`), and when `allow` is not empty,
/// only those. Ids are compared without regard to case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl Policy {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }

    fn accepts(&self, id: &str) -> bool {
        let same = |list: &[String]| list.iter().any(|l| l.eq_ignore_ascii_case(id));
        !same(&self.deny) && (self.allow.is_empty() || same(&self.allow))
    }

    /// Whether an expression can be honoured with accepted licences only: one of the
    /// sides of an `OR`, every side of an `AND`.
    pub fn allows(&self, expr: &Expr) -> bool {
        match expr {
            Expr::License(id) | Expr::With(id, _) => self.accepts(id),
            Expr::And(all) => all.iter().all(|e| self.allows(e)),
            Expr::Or(all) => all.iter().any(|e| self.allows(e)),
        }
    }
}

/// The licence of a package, and where it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Licensed {
    pub purl: String,
    pub name: String,
    pub version: String,
    /// Its SPDX expression, as the package writes it.
    pub license: Option<String>,
    /// `package-lock.json`, `Cargo registry`, `Git checkout`, `crates.io`; or, without
    /// an expression, why (`license-file LICENSE`, `not found`).
    pub from: String,
}

/// Why a package is refused by a policy, if it is.
pub fn refused(policy: &Policy, licensed: &Licensed) -> Option<String> {
    if policy.is_empty() {
        return None;
    }
    let Some(text) = &licensed.license else {
        // Without an SPDX expression, only a list of allowed licences refuses it.
        return (!policy.allow.is_empty()).then(|| format!("no SPDX licence ({})", licensed.from));
    };
    match parse(text) {
        Ok(expr) if policy.allows(&expr) => None,
        Ok(_) => Some(format!("{text}: not allowed")),
        Err(e) => Some(format!("{text}: not an SPDX expression ({e})")),
    }
}

/// The licences of the packages of a `package-lock.json`, by package URL. A licence is
/// a string, or the old `{ "type": "MIT" }`.
pub fn npm_licenses(text: &str) -> BTreeMap<String, String> {
    let Ok(lock) = serde_json::from_str::<Value>(text) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (path, p) in lock["packages"].as_object().into_iter().flatten() {
        let Some((_, name)) = path.rsplit_once("node_modules/") else {
            continue;
        };
        let (Some(version), Some(license)) = (
            p["version"].as_str(),
            p["license"]
                .as_str()
                .or_else(|| p["license"]["type"].as_str()),
        ) else {
            continue;
        };
        out.insert(crate::purl_npm(name, version), license.to_owned());
    }
    out
}

/// What the `Cargo.toml` of a crate says of its licence: its expression, or its
/// licence file. `workspace` is the manifest of its workspace, for `.workspace = true`.
fn manifest_license(
    manifest: &toml::Table,
    workspace: Option<&toml::Table>,
) -> Result<String, String> {
    let package = manifest.get("package").and_then(|p| p.as_table());
    let inherited = |key: &str| {
        workspace
            .and_then(|w| w.get("workspace"))
            .and_then(|w| w.get("package"))
            .and_then(|p| p.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let field = |key: &str| -> Option<String> {
        match package?.get(key)? {
            toml::Value::String(s) => Some(s.clone()),
            toml::Value::Table(t) if t.get("workspace").and_then(|w| w.as_bool()) == Some(true) => {
                inherited(key)
            }
            _ => None,
        }
    };
    if let Some(license) = field("license") {
        return Ok(license);
    }
    match field("license-file") {
        Some(file) => Err(format!("license-file {file}")),
        None => Err("no licence in its Cargo.toml".into()),
    }
}

fn read_manifest(path: &Path) -> Option<toml::Table> {
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The home of Cargo: `CARGO_HOME`, or `~/.cargo`.
fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
}

/// The licence of a crate of a registry, from the sources Cargo unpacked.
fn registry_license(home: &Path, name: &str, version: &str) -> Option<Result<String, String>> {
    for index in std::fs::read_dir(home.join("registry/src")).ok()?.flatten() {
        let manifest = index.path().join(format!("{name}-{version}/Cargo.toml"));
        if let Some(manifest) = read_manifest(&manifest) {
            return Some(manifest_license(&manifest, None));
        }
    }
    None
}

/// The licence of a crate of a Git repository, from the checkout of that commit.
fn git_license(home: &Path, name: &str, source: &str) -> Option<Result<String, String>> {
    let (url, commit) = source.strip_prefix("git+")?.split_once('#')?;
    let repository = url
        .split('?')
        .next()?
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit('/')
        .next()?;
    let short = commit.get(..7)?;
    for checkout in std::fs::read_dir(home.join("git/checkouts"))
        .ok()?
        .flatten()
    {
        let dir_name = checkout.file_name().to_string_lossy().into_owned();
        // Cargo names the folder after the repository, in lower case.
        if !dir_name
            .rsplit_once('-')
            .is_some_and(|(r, _)| r.eq_ignore_ascii_case(repository))
        {
            continue;
        }
        let root = checkout.path().join(short);
        let workspace = read_manifest(&root.join("Cargo.toml"));
        // The crate's manifest, at most three folders down.
        let mut folders = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = folders.pop() {
            if let Some(manifest) = read_manifest(&dir.join("Cargo.toml"))
                && manifest
                    .get("package")
                    .and_then(|p| p.get("name"))
                    .and_then(|n| n.as_str())
                    == Some(name)
            {
                return Some(manifest_license(&manifest, workspace.as_ref()));
            }
            if depth < 3 {
                for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    let hidden = entry.file_name().to_string_lossy().starts_with('.');
                    if path.is_dir() && !hidden && entry.file_name() != "target" {
                        folders.push((path, depth + 1));
                    }
                }
            }
        }
    }
    None
}

/// Where crates.io is asked, and how long to wait between two requests (its policy
/// for programs: one request a second).
#[derive(Clone, Debug)]
pub struct CratesIo {
    pub url: String,
    pub pace: Duration,
}

impl Default for CratesIo {
    fn default() -> Self {
        CratesIo {
            url: "https://crates.io".into(),
            pace: Duration::from_secs(1),
        }
    }
}

/// The licence of a version of a crate, from crates.io (`None`: it does not know it).
fn crates_io_license(
    agent: &ureq::Agent,
    crates: &CratesIo,
    name: &str,
    version: &str,
) -> Result<Option<String>, String> {
    let url = format!(
        "{}/api/v1/crates/{name}/{version}",
        crates.url.trim_end_matches('/')
    );
    let answer = crate::again::patiently(|| {
        agent
            .get(&url)
            .header(
                "User-Agent",
                "runix-licenses (https://github.com/maxlestage/RUNIX)",
            )
            .call()?
            .body_mut()
            .read_json()
    });
    let body: Value = match answer {
        Ok(body) => body,
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(e) => return Err(format!("crates.io {name} {version}: {e}")),
    };
    Ok(body["version"]["license"].as_str().map(str::to_owned))
}

/// The licences of the packages of a project (its `package-lock.json` is read again
/// for those of npm).
pub fn licenses(
    project: &Path,
    components: &[Component],
    crates: &CratesIo,
) -> Result<Vec<Licensed>, String> {
    let npm = std::fs::read_to_string(project.join("package-lock.json"))
        .map(|t| npm_licenses(&t))
        .unwrap_or_default();
    let home = cargo_home();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(true)
        .build()
        .into();
    let mut asked = false;
    let mut out = Vec::new();
    for c in components {
        let found: Result<(String, String), String> = match c.ecosystem {
            "npm" => npm
                .get(&c.purl)
                .map(|l| (l.clone(), "package-lock.json".to_owned()))
                .ok_or_else(|| "its lockfile does not say it".to_owned()),
            "cargo" => {
                let source = c.source.as_deref().unwrap_or_default();
                let local = home.as_deref().and_then(|home| {
                    if source.starts_with("git+") {
                        git_license(home, &c.name, source).map(|l| (l, "Git checkout"))
                    } else {
                        registry_license(home, &c.name, &c.version).map(|l| (l, "Cargo registry"))
                    }
                });
                match local {
                    Some((Ok(license), from)) => Ok((license, from.to_owned())),
                    Some((Err(why), _)) => Err(why),
                    None if source.contains("crates.io-index")
                        || source.contains("index.crates.io") =>
                    {
                        if asked {
                            std::thread::sleep(crates.pace);
                        }
                        asked = true;
                        crates_io_license(&agent, crates, &c.name, &c.version)?
                            .map(|l| (l, "crates.io".to_owned()))
                            .ok_or_else(|| "not on crates.io".to_owned())
                    }
                    None => Err("not found".into()),
                }
            }
            other => Err(format!("licences of {other} packages are not read")),
        };
        let (license, from) = match found {
            Ok((license, from)) => (Some(license), from),
            Err(why) => (None, why),
        };
        out.push(Licensed {
            purl: c.purl.clone(),
            name: c.name.clone(),
            version: c.version.clone(),
            license,
            from,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> Expr {
        Expr::License(s.into())
    }

    #[test]
    fn a_licence_takes_no_more_of_the_stack_than_a_thread_has() {
        let deep = |n: usize| format!("{}MIT{}", "(".repeat(n), ")".repeat(n));
        assert_eq!(parse(&deep(MOST_NESTED)).unwrap(), id("MIT"));
        for n in [MOST_NESTED + 1, 200_000] {
            assert!(parse(&deep(n)).unwrap_err().contains("one in another"));
        }
        assert!(parse(&vec!["(MIT)"; 200].join(" AND ")).is_ok());
    }

    #[test]
    fn spdx_expressions() {
        assert_eq!(parse("MIT").unwrap(), id("MIT"));
        assert_eq!(
            parse("MIT OR Apache-2.0").unwrap(),
            Expr::Or(vec![id("MIT"), id("Apache-2.0")])
        );
        assert_eq!(
            parse("MIT/Apache-2.0").unwrap(),
            parse("MIT OR Apache-2.0").unwrap()
        );
        // AND binds tighter than OR, WITH tighter than AND.
        assert_eq!(
            parse("Apache-2.0 WITH LLVM-exception or MIT and ISC").unwrap(),
            Expr::Or(vec![
                Expr::With("Apache-2.0".into(), "LLVM-exception".into()),
                Expr::And(vec![id("MIT"), id("ISC")]),
            ])
        );
        assert_eq!(
            parse("(MIT OR Apache-2.0) AND Unicode-3.0").unwrap(),
            Expr::And(vec![
                Expr::Or(vec![id("MIT"), id("Apache-2.0")]),
                id("Unicode-3.0"),
            ])
        );
        assert_eq!(parse("GPL-2.0+").unwrap(), id("GPL-2.0+"));
        assert!(parse("(MIT").unwrap_err().contains("without its `)`"));
        assert!(parse("MIT OR").is_err());
        assert!(parse("MIT, Apache").is_err());
        assert!(parse("").is_err());
    }

    #[test]
    fn a_policy_takes_the_side_of_an_or_it_can() {
        let deny = Policy {
            allow: Vec::new(),
            deny: vec!["GPL-3.0-only".into(), "Unicode-3.0".into()],
        };
        assert!(deny.allows(&parse("MIT OR GPL-3.0-only").unwrap()));
        assert!(!deny.allows(&parse("gpl-3.0-only").unwrap()));
        assert!(!deny.allows(&parse("(MIT OR Apache-2.0) AND Unicode-3.0").unwrap()));
        let allow = Policy {
            allow: vec!["MIT".into(), "Apache-2.0".into()],
            deny: Vec::new(),
        };
        assert!(allow.allows(&parse("Apache-2.0 WITH LLVM-exception").unwrap()));
        assert!(!allow.allows(&parse("MIT AND ISC").unwrap()));
        let package = |license: Option<&str>, from: &str| Licensed {
            purl: "pkg:cargo/x@1.0.0".into(),
            name: "x".into(),
            version: "1.0.0".into(),
            license: license.map(str::to_owned),
            from: from.into(),
        };
        // Without an expression: only a list of allowed licences refuses it.
        let file = package(None, "license-file LICENSE");
        assert_eq!(refused(&deny, &file), None);
        assert_eq!(
            refused(&allow, &file).as_deref(),
            Some("no SPDX licence (license-file LICENSE)")
        );
        assert_eq!(
            refused(&allow, &package(Some("MIT AND ISC"), "crates.io")).as_deref(),
            Some("MIT AND ISC: not allowed")
        );
        assert!(
            refused(&deny, &package(Some("MIT, BSD"), "crates.io"))
                .unwrap()
                .contains("not an SPDX expression")
        );
        assert_eq!(
            refused(&Policy::default(), &package(Some("GPL-3.0-only"), "x")),
            None
        );
    }

    #[test]
    fn the_licences_of_a_package_lock() {
        let lock = r#"{ "lockfileVersion": 3, "packages": {
            "": { "name": "app", "license": "UNLICENSED" },
            "node_modules/@scope/a": { "version": "1.0.0", "license": "MIT" },
            "node_modules/b": { "version": "2.0.0", "license": { "type": "ISC" } },
            "node_modules/c": { "version": "3.0.0" }
        } }"#;
        let licenses = npm_licenses(lock);
        assert_eq!(
            licenses.into_iter().collect::<Vec<_>>(),
            [
                ("pkg:npm/%40scope/a@1.0.0".to_owned(), "MIT".to_owned()),
                ("pkg:npm/b@2.0.0".into(), "ISC".into()),
            ]
        );
    }

    #[test]
    fn the_licence_a_cargo_manifest_gives() {
        let manifest: toml::Table =
            toml::from_str("[package]\nname = \"a\"\nlicense-file.workspace = true\n").unwrap();
        let workspace: toml::Table =
            toml::from_str("[workspace.package]\nlicense-file = \"LICENSE\"\n").unwrap();
        assert_eq!(
            manifest_license(&manifest, Some(&workspace)),
            Err("license-file LICENSE".into())
        );
        let manifest: toml::Table =
            toml::from_str("[package]\nname = \"a\"\nlicense.workspace = true\n").unwrap();
        let workspace: toml::Table =
            toml::from_str("[workspace.package]\nlicense = \"MIT\"\n").unwrap();
        assert_eq!(
            manifest_license(&manifest, Some(&workspace)),
            Ok("MIT".into())
        );
    }
}
