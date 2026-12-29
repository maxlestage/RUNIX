//! The packages of languages that an image holds, installed by other means than its
//! distribution: those that npm, pip, gem, Composer or NuGet unpacked, the modules a binary
//! of Go or of Rust was built from, and what a jar has inside. Read from the files these
//! leave, one by one, as the layers go by.

use std::collections::HashSet;
use std::io::{Cursor, Read};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::formats::{encoded, purl_python};
use crate::named::{self, Metadata};
use crate::sources::Found;
use crate::{Component, again, languages, purl_cargo, purl_npm};

/// A file that says which packages are there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Npm,
    /// The `package.json` of an application, that is in no `node_modules`.
    NpmApplication,
    Python,
    Gem,
    Composer,
    Nuget,
    Jar,
    /// Any program: one of Go, or of Rust built with `cargo auditable`, says what it is
    /// made of.
    Program,
}

/// What is in one of these files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Held {
    pub packages: Vec<Component>,
    /// The jars that do not say which one they are.
    pub nameless: Vec<Nameless>,
    /// The licences of the packages that say theirs here, by package URL.
    pub licences: Vec<(String, Found)>,
}

/// A jar without a name, that a registry may know by its content.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Nameless {
    /// `app.jar!BOOT-INF/lib/kafka-clients-3.7.0.jar`
    pub path: String,
    pub sha1: [u8; 20],
}

/// Which of these a file is, by its path; the programs are told by their content.
pub(crate) fn kind(path: &str) -> Option<Kind> {
    let mut parts = path.rsplit('/');
    let file = parts.next()?;
    let folder = parts.next().unwrap_or_default();
    let above = parts.next().unwrap_or_default();
    let scoped = || above.starts_with('@') && parts.clone().next() == Some("node_modules");
    match file {
        // The package itself, and not a folder of it that has one too.
        "package.json" if above == "node_modules" || scoped() => Some(Kind::Npm),
        "package.json" if !path.split('/').any(|part| part == "node_modules") => {
            Some(Kind::NpmApplication)
        }
        "METADATA" if folder.ends_with(".dist-info") => Some(Kind::Python),
        "PKG-INFO" if folder.ends_with(".egg-info") => Some(Kind::Python),
        "installed.json" if folder == "composer" => Some(Kind::Composer),
        _ if file.ends_with(".egg-info") => Some(Kind::Python),
        _ if file.ends_with(".gemspec") => {
            let there =
                folder == "specifications" || (folder == "default" && above == "specifications");
            there.then_some(Kind::Gem)
        }
        _ if file.ends_with(".deps.json") => Some(Kind::Nuget),
        _ if archive(file) => Some(Kind::Jar),
        _ => None,
    }
}

fn archive(file: &str) -> bool {
    [".jar", ".war", ".ear"].iter().any(|e| file.ends_with(e))
}

/// The packages a file says are there; none when it is not what its name tells.
pub(crate) fn read(kind: Kind, path: &str, data: &[u8]) -> Held {
    let text = || String::from_utf8_lossy(data);
    let packages = match kind {
        Kind::Npm => npm(data, false),
        Kind::NpmApplication => npm(data, true),
        Kind::Python => python(&text()),
        Kind::Gem => gem(&text()),
        Kind::Composer => composer(data),
        Kind::Nuget => nuget(data),
        Kind::Program => program(data),
        Kind::Jar => {
            let mut held = Held::default();
            jar(path, data, 0, &mut held);
            return held;
        }
    };
    let licence = match kind {
        Kind::Npm | Kind::NpmApplication => {
            let package = serde_json::from_slice(data).unwrap_or_default();
            named::npm(&package).map(|licence| Ok((licence, "its package.json".to_owned())))
        }
        Kind::Python => Some(
            Metadata::installed(&text())
                .2
                .licence()
                .map(|licence| (licence, "its metadata".to_owned())),
        ),
        Kind::Gem => gem_licence(&text()).map(|licence| Ok((licence, "its gemspec".to_owned()))),
        _ => None,
    };
    let licences = match (licence, &*packages) {
        (Some(licence), [package]) => vec![(package.purl.clone(), licence)],
        _ if kind == Kind::Composer => (languages::composer_licenses(&text()).into_iter())
            .map(|(purl, licence)| (purl, Ok((licence, "installed.json".to_owned()))))
            .collect(),
        _ => Vec::new(),
    };
    Held {
        packages,
        nameless: Vec::new(),
        licences,
    }
}

fn component(ecosystem: &'static str, name: &str, version: &str, purl: String) -> Component {
    Component {
        ecosystem,
        name: name.to_owned(),
        version: version.to_owned(),
        purl,
        hash: None,
        source: None,
        depends_on: Vec::new(),
        unpinned: false,
    }
}

fn npm(data: &[u8], application: bool) -> Vec<Component> {
    let Ok(package) = serde_json::from_slice::<Value>(data) else {
        return Vec::new();
    };
    // Never published: the package of the registry that has its name is another.
    if application && package["private"] == true {
        return Vec::new();
    }
    match (package["name"].as_str(), package["version"].as_str()) {
        (Some(name), Some(version)) if !name.is_empty() && !version.is_empty() => {
            vec![component("npm", name, version, purl_npm(name, version))]
        }
        _ => Vec::new(),
    }
}

fn python(text: &str) -> Vec<Component> {
    let (name, version, _) = Metadata::installed(text);
    if name.is_empty() || version.is_empty() {
        return Vec::new();
    }
    let purl = purl_python(&name, &version);
    vec![component("pypi", &name, &version, purl)]
}

/// `s.name = "rack".freeze`, `s.version = "2.2.8"`: as RubyGems writes them.
fn gem(text: &str) -> Vec<Component> {
    let said = |key: &str| {
        text.lines().find_map(|line| {
            let (left, right) = line.trim().split_once('=')?;
            left.trim().ends_with(key).then_some(())?;
            let mut quoted = right.split(['"', '\'']);
            quoted.nth(1).filter(|value| !value.is_empty())
        })
    };
    match (said(".name"), said(".version")) {
        (Some(name), Some(version)) => {
            let purl = format!("pkg:gem/{name}@{version}");
            vec![component("gem", name, version, purl)]
        }
        _ => Vec::new(),
    }
}

/// `s.licenses = ["MIT".freeze, "Ruby".freeze]`: of several, nothing says that
/// one may be chosen.
fn gem_licence(text: &str) -> Option<String> {
    let said = text.lines().find_map(|line| {
        let (left, right) = line.trim().split_once('=')?;
        left.trim().ends_with(".licenses").then_some(right)
    })?;
    let quoted: Vec<&str> = said.split('"').skip(1).step_by(2).collect();
    (!quoted.is_empty()).then(|| quoted.join(" AND "))
}

fn composer(data: &[u8]) -> Vec<Component> {
    let Ok(installed) = serde_json::from_slice::<Value>(data) else {
        return Vec::new();
    };
    // A list, up to Composer 1.
    let list = installed["packages"].as_array().or(installed.as_array());
    (list.into_iter().flatten())
        .filter_map(languages::composer_purl)
        .map(|(name, version, purl)| component("composer", &name, &version, purl))
        .collect()
}

/// What a program of .NET says it was built with: `"Newtonsoft.Json/13.0.1": { "type":
/// "package" }`, the runtime too.
fn nuget(data: &[u8]) -> Vec<Component> {
    let Ok(built) = serde_json::from_slice::<Value>(data) else {
        return Vec::new();
    };
    (built["libraries"].as_object().into_iter().flatten())
        .filter(|(_, library)| library["type"] == "package")
        .filter_map(|(id, _)| id.split_once('/'))
        .map(|(name, version)| {
            let purl = format!("pkg:nuget/{name}@{}", encoded(version));
            component("nuget", name, version, purl)
        })
        .collect()
}

/// The most of what a jar holds that is unpacked, and how many jars deep.
const MOST: u64 = 512 * 1024 * 1024;
const DEPTH: usize = 4;

/// The packages of Maven a jar has inside: itself, what was shaded into it, and the jars
/// it carries.
fn jar(path: &str, data: &[u8], depth: usize, held: &mut Held) {
    let Ok(mut archive_of) = zip::ZipArchive::new(Cursor::new(data)) else {
        return;
    };
    let file = path.rsplit(['/', '!']).next().unwrap_or(path);
    let mut itself = false;
    // An application that carries others has no name to be known by.
    let mut carries = false;
    for index in 0..archive_of.len() {
        let Ok(entry) = archive_of.by_index(index) else {
            continue;
        };
        let Ok(name) = entry.name().map(|name| name.into_owned()) else {
            continue;
        };
        let properties = name.starts_with("META-INF/maven/") && name.ends_with("/pom.properties");
        let inside = archive(&name) && depth < DEPTH;
        if !properties && !inside {
            continue;
        }
        let mut content = Vec::new();
        if entry.take(MOST).read_to_end(&mut content).is_err() {
            continue;
        }
        if inside {
            carries = true;
            jar(&format!("{path}!{name}"), &content, depth + 1, held);
            continue;
        }
        let content = String::from_utf8_lossy(&content).into_owned();
        let said = |key: &str| {
            content.lines().find_map(|line| {
                let (k, value) = line.split_once('=')?;
                (k.trim() == key)
                    .then(|| value.trim())
                    .filter(|v| !v.is_empty())
            })
        };
        if let (Some(group), Some(artifact), Some(version)) =
            (said("groupId"), said("artifactId"), said("version"))
        {
            itself |= file.starts_with(artifact);
            held.packages.push(maven(group, artifact, version));
        }
    }
    if !itself && !carries {
        held.nameless.push(Nameless {
            path: path.to_owned(),
            sha1: Sha1::digest(data).into(),
        });
    }
}

/// The packages that jars without a name are, by their SHA-1 and nothing else: what
/// deps.dev (`base`) knows of Maven Central. Those it does not know are given back.
pub fn known(base: &str, jars: &[Nameless]) -> Result<Known, String> {
    let agent: ureq::Agent = runix_trust::config()
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .build()
        .into();
    let base = base.trim_end_matches('/');
    let one = |jar: &Nameless| -> Result<Option<Component>, String> {
        let hash = STANDARD.encode(jar.sha1);
        let answer: Result<Value, ureq::Error> = again::patiently(|| {
            agent
                .get(format!("{base}/v3/query"))
                .query("hash.type", "SHA1")
                .query("hash.value", &hash)
                .call()?
                .body_mut()
                .read_json()
        });
        let answer = match answer {
            Ok(answer) => answer,
            Err(ureq::Error::StatusCode(404)) => return Ok(None),
            Err(e) => return Err(format!("{base}: {e}")),
        };
        // Published again by others under names of their own: the one of its file.
        let file = jar.path.rsplit(['/', '!']).next().unwrap_or(&jar.path);
        let list = |key: &str| answer[key].as_array().cloned().unwrap_or_default();
        let names: Vec<(String, String)> = (list("results").iter())
            .map(|result| &result["version"]["versionKey"])
            .filter(|key| key["system"] == "MAVEN")
            .filter_map(|key| {
                Some((
                    key["name"].as_str()?.into(),
                    key["version"].as_str()?.into(),
                ))
            })
            .collect();
        let best = (names.iter())
            .find(|(name, _)| {
                name.split_once(':')
                    .is_some_and(|(_, artifact)| file.starts_with(artifact))
            })
            .or(names.first());
        Ok(best.and_then(|(name, version)| {
            let (group, artifact) = name.split_once(':')?;
            Some(maven(group, artifact, version))
        }))
    };
    let each = jars.len().div_ceil(8).max(1);
    let answers: Vec<Result<Option<Component>, String>> = std::thread::scope(|scope| {
        let readers: Vec<_> = (jars.chunks(each))
            .map(|jars| scope.spawn(|| jars.iter().map(one).collect::<Vec<_>>()))
            .collect();
        (readers.into_iter())
            .flat_map(|reader| {
                reader
                    .join()
                    .unwrap_or_else(|_| vec![Err("an answer could not be read".into())])
            })
            .collect()
    });
    let mut out = Known::default();
    for (jar, answer) in jars.iter().zip(answers) {
        match answer? {
            Some(package) => out.packages.push((jar.path.clone(), package)),
            None => out.unknown.push(jar.clone()),
        }
    }
    Ok(out)
}

/// What a registry says of jars without a name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Known {
    /// Each with where its jar is.
    pub packages: Vec<(String, Component)>,
    pub unknown: Vec<Nameless>,
}

/// A package of Maven.
pub(crate) fn maven(group: &str, artifact: &str, version: &str) -> Component {
    let purl = format!("pkg:maven/{group}/{artifact}@{}", encoded(version));
    component("maven", &format!("{group}:{artifact}"), version, purl)
}

/// The modules a program was built from: of Go, or of Rust when `cargo auditable` built it.
fn program(data: &[u8]) -> Vec<Component> {
    let mut out = go(data).unwrap_or_default();
    out.extend(rust(data).unwrap_or_default());
    out
}

fn number<const N: usize>(data: &[u8], at: usize) -> Option<usize> {
    let bytes = data.get(at..at.checked_add(N)?)?;
    let value = bytes
        .iter()
        .rev()
        .fold(0u64, |n, b| (n << 8) | u64::from(*b));
    usize::try_from(value).ok()
}

/// What every Go program has before what `go version -m` reads.
const GO: &[u8] = b"\xff Go buildinf:";

fn go(data: &[u8]) -> Option<Vec<Component>> {
    let (version, modules) = memchr::memmem::find_iter(data, GO)
        .filter_map(|at| go_said(data, at))
        // A program that reads those of others has the same words, and nothing after.
        .find(|(version, _)| version.starts_with("go1"))?;
    let mut out = Vec::new();
    let version = version.trim_start_matches("go");
    let version = version.split([' ', '-', '+']).next().unwrap_or(version);
    if !version.is_empty() {
        let purl = format!("pkg:golang/stdlib@{version}");
        out.push(component("golang", "stdlib", version, purl));
    }
    let mut last: Option<(String, String)> = None;
    let mut keep = |module: Option<(String, String)>| {
        // Built where it was written, or in place of another: it has no version.
        if let Some((name, version)) = module.filter(|(_, v)| v.starts_with('v')) {
            let purl = format!("pkg:golang/{name}@{}", encoded(&version));
            out.push(component("golang", &name, &version, purl));
        }
    };
    for line in modules.lines() {
        let mut fields = line.split('\t');
        let word = fields.next().unwrap_or_default();
        let mut module = || {
            let name = fields.next()?.to_owned();
            Some((name, fields.next().unwrap_or_default().to_owned()))
        };
        match word {
            "mod" | "dep" => {
                keep(last.take());
                last = module();
            }
            // In place of the one before.
            "=>" => last = module(),
            _ => {}
        }
    }
    keep(last.take());
    Some(out)
}

/// The version of Go and the modules, written after that place.
fn go_said(data: &[u8], at: usize) -> Option<(String, String)> {
    let flags = *data.get(at + 15)?;
    let (version, modules) = if flags & 2 != 0 {
        let (version, next) = go_text(data, at + 32)?;
        (version, go_text(data, next)?.0)
    } else {
        // Before Go 1.18: where each of the two is, in the memory of the program.
        if data.get(at + 14) != Some(&8) || flags & 1 != 0 {
            return None;
        }
        let text = |pointer: usize| -> Option<&[u8]> {
            let header = in_file(data, number::<8>(data, pointer)?)?;
            let from = in_file(data, number::<8>(data, header)?)?;
            data.get(from..from.checked_add(number::<8>(data, header + 8)?)?)
        };
        (text(at + 16)?, text(at + 24)?)
    };
    // Between two marks of sixteen bytes.
    let modules = match modules.len() {
        n if n >= 33 && modules[n - 17] == b'\n' => &modules[16..n - 16],
        _ => &[],
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Some((text(version), text(modules)))
}

/// A text after its length, seven bits by byte; and what follows it.
fn go_text(data: &[u8], mut at: usize) -> Option<(&[u8], usize)> {
    let (mut length, mut shift) = (0usize, 0);
    loop {
        let byte = *data.get(at)?;
        at += 1;
        length |= usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 35 {
            return None;
        }
    }
    let end = at.checked_add(length)?;
    Some((data.get(at..end)?, end))
}

/// Whether it is a program (or a library) of Linux, of 64 bits, little-endian.
fn elf64(data: &[u8]) -> bool {
    data.starts_with(b"\x7fELF\x02\x01")
}

/// Where, in the file, is what the program has at an address.
fn in_file(data: &[u8], address: usize) -> Option<usize> {
    if !elf64(data) {
        return None;
    }
    let (table, size) = (number::<8>(data, 0x20)?, number::<2>(data, 0x36)?);
    (0..number::<2>(data, 0x38)?).find_map(|n| {
        let segment = table.checked_add(n.checked_mul(size)?)?;
        // One that is loaded.
        (number::<4>(data, segment)? == 1).then_some(())?;
        let (offset, start) = (
            number::<8>(data, segment + 8)?,
            number::<8>(data, segment + 16)?,
        );
        let held = number::<8>(data, segment + 32)?;
        let inside = address.checked_sub(start).filter(|at| *at < held)?;
        offset.checked_add(inside)
    })
}

/// What a section of a program holds.
fn section<'a>(data: &'a [u8], wanted: &str) -> Option<&'a [u8]> {
    if !elf64(data) {
        return None;
    }
    let (table, size) = (number::<8>(data, 0x28)?, number::<2>(data, 0x3a)?);
    let header = |n: usize| table.checked_add(n.checked_mul(size)?);
    let content = |n: usize| {
        let at = header(n)?;
        let from = number::<8>(data, at + 24)?;
        data.get(from..from.checked_add(number::<8>(data, at + 32)?)?)
    };
    let names = content(number::<2>(data, 0x3e)?)?;
    (0..number::<2>(data, 0x3c)?).find_map(|n| {
        let name = names.get(number::<4>(data, header(n)?)?..)?;
        let name = name.split(|b| *b == 0).next()?;
        (name == wanted.as_bytes()).then(|| content(n))?
    })
}

/// The crates that `cargo auditable` wrote in the program.
fn rust(data: &[u8]) -> Option<Vec<Component>> {
    let packed = section(data, ".dep-v0")?;
    let mut text = Vec::new();
    flate2::read::ZlibDecoder::new(packed)
        .take(16 * 1024 * 1024)
        .read_to_end(&mut text)
        .ok()?;
    let said: Value = serde_json::from_slice(&text).ok()?;
    let mut out = Vec::new();
    for package in said["packages"].as_array()? {
        // Its own crates, and what only built it, are not looked for.
        if package["source"] == "local" || package["kind"] == "build" {
            continue;
        }
        if let (Some(name), Some(version)) = (package["name"].as_str(), package["version"].as_str())
        {
            let mut found = component("cargo", name, version, purl_cargo(name, version));
            // As a Cargo.lock says it.
            if package["source"] == "crates.io" {
                found.source = Some("registry+https://github.com/rust-lang/crates.io-index".into());
            }
            out.push(found);
        }
    }
    Some(out)
}

/// The files the packages of the distribution brought, that say nothing more than it: a
/// flaw of theirs is told by its advisories, with what it repaired itself.
pub(crate) fn of_dpkg(list: &str) -> impl Iterator<Item = String> {
    list.lines()
        .map(|line| line.trim_start_matches('/').to_owned())
}

/// Those of an apk database: a folder (`F:`), then its files (`R:`).
pub(crate) fn of_apk(database: &str) -> HashSet<String> {
    let (mut out, mut folder) = (HashSet::new(), "");
    for line in database.lines() {
        if let Some(name) = line.strip_prefix("F:") {
            folder = name;
        } else if let Some(name) = line.strip_prefix("R:") {
            out.insert(match folder {
                "" => name.to_owned(),
                folder => format!("{folder}/{name}"),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn purls(kind: Kind, path: &str, data: &[u8]) -> Vec<String> {
        let held = read(kind, path, data);
        held.packages.into_iter().map(|c| c.purl).collect()
    }

    #[test]
    fn which_files_say_what_is_there() {
        for (path, is) in [
            ("app/node_modules/a/package.json", Some(Kind::Npm)),
            ("app/node_modules/@b/c/package.json", Some(Kind::Npm)),
            (
                "app/node_modules/.pnpm/a@1/node_modules/a/package.json",
                Some(Kind::Npm),
            ),
            // What a package has in it to test itself.
            ("app/node_modules/a/test/package.json", None),
            ("app/node_modules/a/b/c/package.json", None),
            ("app/package.json", Some(Kind::NpmApplication)),
            (
                "usr/lib/python3/site-packages/a-1.dist-info/METADATA",
                Some(Kind::Python),
            ),
            ("usr/lib/python3/a-1.egg-info", Some(Kind::Python)),
            ("usr/share/METADATA", None),
            (
                "gems/3.3.0/specifications/rack-2.2.8.gemspec",
                Some(Kind::Gem),
            ),
            (
                "gems/3.3.0/specifications/default/csv-3.gemspec",
                Some(Kind::Gem),
            ),
            ("gems/3.3.0/gems/rack-2.2.8/rack.gemspec", None),
            ("app/vendor/composer/installed.json", Some(Kind::Composer)),
            ("app/Web.deps.json", Some(Kind::Nuget)),
            ("app/app.war", Some(Kind::Jar)),
            ("usr/bin/app", None),
        ] {
            assert_eq!(kind(path), is, "{path}");
        }
    }

    #[test]
    fn what_each_package_manager_leaves() {
        let npm = br#"{"name":"@b/c","version":"1.2.3","private":true}"#;
        assert_eq!(purls(Kind::Npm, "", npm), ["pkg:npm/%40b/c@1.2.3"]);
        // Never published: another may have its name.
        assert_eq!(purls(Kind::NpmApplication, "", npm), [""; 0]);
        let python = b"Metadata-Version: 2.1\nName: Jaraco.Classes\nVersion: 3.3.1\n\nName: no\n";
        assert_eq!(
            purls(Kind::Python, "", python),
            ["pkg:pypi/jaraco-classes@3.3.1"]
        );
        let gem = b"Gem::Specification.new do |s|\n  s.name = \"rack\".freeze\n  s.version = \"2.2.8\"\n\n  s.required_ruby_version = Gem::Requirement.new(\">= 2.3.0\".freeze)\nend\n";
        assert_eq!(purls(Kind::Gem, "", gem), ["pkg:gem/rack@2.2.8"]);
        // Of several licences, all are taken.
        assert_eq!(
            gem_licence("  s.licenses = [\"MIT\".freeze, \"Ruby\".freeze]\n").as_deref(),
            Some("MIT AND Ruby")
        );
        let package = r#"{"name":"Monolog/monolog","version":"2.9.1"}"#;
        for composer in [
            format!(r#"{{"packages":[{package}]}}"#),
            format!("[{package}]"),
        ] {
            assert_eq!(
                purls(Kind::Composer, "", composer.as_bytes()),
                ["pkg:composer/monolog/monolog@2.9.1"]
            );
        }
        let nuget = br#"{"libraries":{"App/1.0.0":{"type":"project"},"Newtonsoft.Json/13.0.1":{"type":"package"}}}"#;
        assert_eq!(
            purls(Kind::Nuget, "", nuget),
            ["pkg:nuget/Newtonsoft.Json@13.0.1"]
        );
        for kind in [Kind::Npm, Kind::Composer, Kind::Nuget, Kind::Jar, Kind::Gem] {
            assert_eq!(read(kind, "x", b"nothing of the kind"), Held::default());
        }
    }

    fn zipped(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            out.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            out.write_all(data).unwrap();
        }
        out.finish().unwrap().into_inner()
    }

    #[test]
    fn a_jar_and_those_it_carries() {
        let properties = |artifact: &str| {
            format!("#Created by Maven\ngroupId=org.example\nartifactId={artifact}\nversion=1.0\n")
        };
        let (core, shaded) = (properties("core"), properties("shaded"));
        let core = zipped(&[
            (
                "META-INF/maven/org.example/core/pom.properties",
                core.as_bytes(),
            ),
            (
                "META-INF/maven/org.example/shaded/pom.properties",
                shaded.as_bytes(),
            ),
        ]);
        // It says what was put in it, not which one it is.
        let bare = zipped(&[(
            "META-INF/maven/org.example/shaded/pom.properties",
            shaded.as_bytes(),
        )]);
        let app = zipped(&[
            ("BOOT-INF/lib/core-1.0.jar", &core),
            ("BOOT-INF/lib/bare-2.0.jar", &bare),
            ("BOOT-INF/classes/A.class", b"\xca\xfe"),
        ]);
        let held = read(Kind::Jar, "app/app.jar", &app);
        let mut found: Vec<&str> = held.packages.iter().map(|c| c.purl.as_str()).collect();
        found.sort();
        found.dedup();
        assert_eq!(
            found,
            [
                "pkg:maven/org.example/core@1.0",
                "pkg:maven/org.example/shaded@1.0"
            ]
        );
        let bare_sha1: [u8; 20] = Sha1::digest(&bare).into();
        assert_eq!(
            held.nameless,
            [Nameless {
                path: "app/app.jar!BOOT-INF/lib/bare-2.0.jar".into(),
                sha1: bare_sha1,
            }]
        );
    }

    /// The bytes of a number, little-endian.
    fn le(value: usize) -> [u8; 8] {
        (value as u64).to_le_bytes()
    }

    /// A program with one segment, loaded at 0x400000, and one section: only what is read.
    fn elf(section: &str, content: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 0x200];
        out[..6].copy_from_slice(b"\x7fELF\x02\x01");
        out.extend(content);
        let names = out.len();
        out.extend(b"\0");
        out.extend(section.as_bytes());
        out.extend(b"\0");
        let table = out.len();
        for (name, at, length) in [
            (0u32, 0, 0),
            (1, 0x200, content.len()),
            (0, names, section.len() + 2),
        ] {
            let mut header = [0u8; 64];
            header[..4].copy_from_slice(&name.to_le_bytes());
            header[24..32].copy_from_slice(&le(at));
            header[32..40].copy_from_slice(&le(length));
            out.extend(header);
        }
        out[0x28..0x30].copy_from_slice(&le(table));
        out[0x3a..0x40].copy_from_slice(&[64, 0, 3, 0, 2, 0]);
        // Its segment.
        out[0x20..0x28].copy_from_slice(&le(0x40));
        out[0x36..0x3a].copy_from_slice(&[56, 0, 1, 0]);
        out[0x40] = 1;
        out[0x50..0x58].copy_from_slice(&le(0x40_0000));
        out[0x60..0x68].copy_from_slice(&le(table));
        out
    }

    const MODULES: &str = "path\texample.org/app\nmod\texample.org/app\t(devel)\t\ndep\tgolang.org/x/text\tv0.3.7\th1:a=\ndep\trsc.io/quote\tv1.5.2\n=>\trsc.io/fork\tv1.5.1\th1:b=\ndep\texample.org/near\tv1.0.0\n=>\t../near\t\t\nbuild\tCGO_ENABLED=0\n";

    fn marked() -> Vec<u8> {
        [&[b'<'; 16][..], MODULES.as_bytes(), &[b'>'; 16]].concat()
    }

    #[test]
    fn the_modules_of_a_program_of_go() {
        let expected = [
            "pkg:golang/stdlib@1.22.5",
            "pkg:golang/golang.org/x/text@v0.3.7",
            "pkg:golang/rsc.io/fork@v1.5.1",
        ];
        let varint = |mut n: usize| {
            let mut out = Vec::new();
            while n >= 0x80 {
                out.push(n as u8 | 0x80);
                n >>= 7;
            }
            out.push(n as u8);
            out
        };
        // The words alone, as in a program that reads those of others, then the real ones.
        let mut content = [GO, b" is what is looked for".as_slice()].concat();
        content.extend(GO);
        content.extend([8, 2]);
        content.extend([0; 16]);
        let version = "go1.22.5 X:boringcrypto";
        content.extend(varint(version.len()));
        content.extend(version.as_bytes());
        content.extend(varint(marked().len()));
        content.extend(marked());
        let program = elf(".go.buildinfo", &content);
        assert_eq!(purls(Kind::Program, "app", &program), expected);
        for cut in 0..program.len() {
            let _ = read(Kind::Program, "app", &program[..cut]);
        }

        // Before Go 1.18: by the addresses of two texts.
        let at = |place: usize| le(0x40_0000 + 0x200 + place);
        let mut content = [GO, &[8, 0]].concat();
        content.extend(at(32));
        content.extend(at(48));
        content.extend(at(64));
        content.extend(le(8));
        content.extend(at(72));
        content.extend(le(marked().len()));
        content.extend(b"go1.17.3");
        content.extend(marked());
        let found = purls(Kind::Program, "app", &elf(".go.buildinfo", &content));
        assert_eq!(found[0], "pkg:golang/stdlib@1.17.3");
        assert_eq!(found[1..], expected[1..]);
    }

    #[test]
    fn the_crates_of_a_program_built_with_cargo_auditable() {
        let said = br#"{"packages":[{"name":"app","version":"0.1.0","source":"local","root":true},{"name":"itoa","version":"1.0.19","source":"crates.io"},{"name":"semver","version":"1.0.28","source":"crates.io","kind":"build"}]}"#;
        let mut packed =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        packed.write_all(said).unwrap();
        let program = elf(".dep-v0", &packed.finish().unwrap());
        assert_eq!(
            purls(Kind::Program, "app", &program),
            ["pkg:cargo/itoa@1.0.19"]
        );
        assert_eq!(purls(Kind::Program, "app", &elf(".text", b"code")), [""; 0]);
    }
}
