//! A NuGet feed, as `dotnet` speaks to one (the protocol V3): a service index names the
//! resources; `dotnet nuget push` sends a `.nupkg`; `dotnet restore` reads the versions of
//! a package and downloads the one it chose (the flat container); `dotnet add package`,
//! `dotnet list package` and `dotnet package search` read what is known of them (the
//! registrations, the search).
//!
//! What is known of a package comes from the `.nuspec` inside it. A version, once pushed,
//! is never replaced; one that is deleted is hidden from the searches, and stays for those
//! who asked for it by its version, as on nuget.org.

use std::cmp::Ordering;
use std::io::Read;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;

/// The largest package taken: 256 MiB.
pub const MAX_FILE: usize = 256 * 1024 * 1024;
/// The largest `.nuspec` read.
const MAX_NUSPEC: u64 = 4 * 1024 * 1024;

/// What a package needs, for a framework (`net8.0`), or for any.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    #[serde(default)]
    pub framework: Option<String>,
    /// The packages, and the versions of each (`1.0.0`, `[1.0,2.0)`).
    pub dependencies: Vec<(String, String)>,
}

/// What is known of a pushed package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    /// As its author writes it; compared whatever its case.
    pub id: String,
    /// Normalized: `1.0.0`, `2.0.0-beta.1`.
    pub version: String,
    pub authors: String,
    pub description: String,
    pub tags: String,
    pub project_url: String,
    /// Its SPDX expression.
    pub license: String,
    /// `DotnetTool`, `Template`…; a dependency when there is none.
    pub types: Vec<String>,
    pub groups: Vec<Group>,
    /// Its `.nuspec`, as it is in the package.
    pub nuspec: String,
    pub sha256: String,
    /// In base64, as NuGet writes it.
    pub sha512: String,
    pub size: u64,
    /// Whether the searches show it.
    pub listed: bool,
    /// The token that pushed it.
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
}

impl Stored {
    /// `hello.world`, as the addresses have it.
    pub fn lower_id(&self) -> String {
        self.id.to_lowercase()
    }

    pub fn lower_version(&self) -> String {
        self.version.to_lowercase()
    }

    /// The name of its file: `hello.world.1.0.0.nupkg`.
    pub fn file_name(&self) -> String {
        format!("{}.{}.nupkg", self.lower_id(), self.lower_version())
    }

    pub fn is(&self, id: &str, version: &str) -> bool {
        self.id.eq_ignore_ascii_case(id)
            && normalized(version).is_some_and(|v| v.eq_ignore_ascii_case(&self.version))
    }

    fn prerelease(&self) -> bool {
        self.version.contains('-')
    }
}

/// A name of a package, as NuGet takes one: letters, digits and `_`, in words that `.` or
/// `-` part.
pub fn valid_id(id: &str) -> bool {
    id.len() <= 100
        && id.split(['.', '-']).all(|word| {
            !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// A version as NuGet compares them: `1.0` is `1.0.0`, `1.0.0.0` too, `01.2.3` is `1.2.3`,
/// and what follows `+` says nothing. `None` when it is not one.
pub fn normalized(version: &str) -> Option<String> {
    let version = version.trim();
    if version.len() > 64 {
        return None;
    }
    let version = version.split_once('+').map_or(version, |(v, _)| v);
    let (numbers, pre) = match version.split_once('-') {
        Some((n, p)) => (n, Some(p)),
        None => (version, None),
    };
    let mut parts = numbers
        .split('.')
        .map(|n| {
            (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .then(|| n.parse::<u32>().ok())
                .flatten()
        })
        .collect::<Option<Vec<u32>>>()?;
    if parts.len() > 4 {
        return None;
    }
    parts.resize(parts.len().max(3), 0);
    if parts.len() == 4 && parts[3] == 0 {
        parts.pop();
    }
    let numbers: Vec<String> = parts.iter().map(u32::to_string).collect();
    let mut out = numbers.join(".");
    if let Some(pre) = pre {
        let good = pre.split('.').all(|word| {
            !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        if !good {
            return None;
        }
        out.push('-');
        out.push_str(pre);
    }
    Some(out)
}

/// The order of two normalized versions, that of SemVer with a fourth number.
pub fn compare(one: &str, other: &str) -> Ordering {
    let cut = |v: &str| -> (Vec<u64>, Option<String>) {
        let (n, p) = v.split_once('-').map_or((v, None), |(n, p)| (n, Some(p)));
        let mut n: Vec<u64> = n.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        n.resize(4, 0);
        (n, p.map(str::to_lowercase))
    };
    let ((a, pre_a), (b, pre_b)) = (cut(one), cut(other));
    a.cmp(&b).then_with(|| match (pre_a, pre_b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let (mut a, mut b) = (a.split('.'), b.split('.'));
            loop {
                let order = match (a.next(), b.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, _) => Ordering::Less,
                    (_, None) => Ordering::Greater,
                    (Some(x), Some(y)) => match (x.parse::<u64>(), y.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), Err(_)) => Ordering::Less,
                        (Err(_), Ok(_)) => Ordering::Greater,
                        (Err(_), Err(_)) => x.cmp(y),
                    },
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    })
}

/// The `.nuspec` of a package, read: what `Stored` says of it.
#[derive(Default)]
struct Spec {
    id: String,
    version: String,
    authors: String,
    description: String,
    tags: String,
    project_url: String,
    license: String,
    types: Vec<String>,
    groups: Vec<Group>,
}

fn read_spec(text: &str) -> Result<Spec, String> {
    use quick_xml::events::{BytesStart, Event};
    let wrong = |e: &dyn std::fmt::Display| format!("its .nuspec cannot be read: {e}");
    let mut reader = quick_xml::Reader::from_str(text);
    let mut spec = Spec::default();
    let mut path: Vec<String> = Vec::new();
    let mut words = String::new();
    let attribute = |tag: &BytesStart, name: &str| -> Option<String> {
        let found = tag
            .attributes()
            .flatten()
            .find(|a| a.key.local_name().as_ref() == name)?;
        found
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .ok()
            .map(|v| v.into_owned())
    };
    loop {
        let event = reader.read_event().map_err(|e| wrong(&e))?;
        let opened = matches!(event, Event::Start(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                let name = tag.local_name().as_ref().to_owned();
                let within: Vec<&str> = path.iter().map(String::as_str).collect();
                match (within.as_slice(), name.as_str()) {
                    (["package", "metadata", "dependencies"], "group") => spec.groups.push(Group {
                        framework: attribute(&tag, "targetFramework"),
                        dependencies: Vec::new(),
                    }),
                    (["package", "metadata", "dependencies", rest @ ..], "dependency") => {
                        if rest.is_empty() && spec.groups.is_empty() {
                            spec.groups.push(Group::default());
                        }
                        let id = attribute(&tag, "id").unwrap_or_default();
                        if !valid_id(&id) {
                            return Err(format!("`{id}` is not a name of a package"));
                        }
                        let versions = attribute(&tag, "version").unwrap_or_default();
                        if let Some(group) = spec.groups.last_mut() {
                            group.dependencies.push((id, versions));
                        }
                    }
                    (["package", "metadata", "packageTypes"], "packageType") => {
                        spec.types.extend(attribute(&tag, "name"));
                    }
                    _ => {}
                }
                if opened {
                    path.push(name);
                    words.clear();
                }
            }
            Event::Text(text) => words.push_str(&text.xml10_content()),
            Event::CData(text) => words.push_str(&text.xml10_content()),
            Event::GeneralRef(entity) => {
                let said = format!("&{};", entity.xml10_content());
                let said = quick_xml::escape::unescape(&said).map_err(|e| wrong(&e))?;
                words.push_str(&said);
            }
            Event::End(_) => {
                let value = std::mem::take(&mut words).trim().to_owned();
                if let ["package", "metadata", name] = path
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    match *name {
                        "id" => spec.id = value,
                        "version" => spec.version = value,
                        "authors" => spec.authors = value,
                        "description" => spec.description = value,
                        "tags" => spec.tags = value,
                        "projectUrl" => spec.project_url = value,
                        "license" => spec.license = value,
                        _ => {}
                    }
                }
                path.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(spec)
}

/// The package in `bytes` (a zip archive that holds its `.nuspec`), checked; `by` pushes
/// it at `at`.
pub fn inspect(bytes: &[u8], by: &str, at: u64) -> Result<Stored, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("a package is a zip archive: {e}"))?;
    let names: Vec<String> = archive
        .file_names()
        .flatten()
        .filter(|n| !n.contains(['/', '\\']) && n.to_lowercase().ends_with(".nuspec"))
        .map(|n| n.into_owned())
        .collect();
    let [name] = names.as_slice() else {
        return Err("a package holds one .nuspec, at its root: it is not a NuGet package".into());
    };
    let mut nuspec = String::new();
    archive
        .by_name(name)
        .map_err(|e| format!("its .nuspec cannot be read: {e}"))?
        .take(MAX_NUSPEC)
        .read_to_string(&mut nuspec)
        .map_err(|e| format!("its .nuspec cannot be read: {e}"))?;
    let spec = read_spec(nuspec.trim_start_matches('\u{feff}'))?;
    if !valid_id(&spec.id) {
        return Err(format!("`{}` is not a name of a package", spec.id));
    }
    let version = normalized(&spec.version)
        .ok_or_else(|| format!("`{}` is not a version of a package", spec.version))?;
    Ok(Stored {
        id: spec.id,
        version,
        authors: spec.authors,
        description: spec.description,
        tags: spec.tags,
        project_url: spec.project_url,
        license: spec.license,
        types: spec.types,
        groups: spec.groups,
        nuspec,
        sha256: sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        sha512: base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(bytes)),
        size: bytes.len() as u64,
        listed: true,
        by: by.to_owned(),
        at,
    })
}

/// The service index of the feed whose address is `base`.
pub fn service_index(base: &str) -> Value {
    let resources: Vec<Value> = [
        ("v3-flatcontainer/", "PackageBaseAddress/3.0.0"),
        ("registration/", "RegistrationsBaseUrl"),
        ("registration/", "RegistrationsBaseUrl/3.0.0-beta"),
        ("registration/", "RegistrationsBaseUrl/3.4.0"),
        ("registration/", "RegistrationsBaseUrl/3.6.0"),
        ("query", "SearchQueryService"),
        ("query", "SearchQueryService/3.0.0-beta"),
        ("query", "SearchQueryService/3.5.0"),
        ("autocomplete", "SearchAutocompleteService"),
        ("autocomplete", "SearchAutocompleteService/3.0.0-beta"),
        ("autocomplete", "SearchAutocompleteService/3.5.0"),
        ("package/", "PackagePublish/2.0.0"),
    ]
    .iter()
    .map(|(at, kind)| json!({ "@id": format!("{base}/{at}"), "@type": kind }))
    .collect();
    json!({ "version": "3.0.0", "resources": resources })
}

/// Those of `id`, the lowest version first.
pub fn of<'a>(packages: &'a [Stored], id: &str) -> Vec<&'a Stored> {
    let mut of: Vec<&Stored> = packages
        .iter()
        .filter(|p| p.id.eq_ignore_ascii_case(id))
        .collect();
    of.sort_by(|a, b| compare(&a.version, &b.version));
    of
}

/// The versions of a package, hidden or not: what `dotnet restore` chooses among.
pub fn versions(of: &[&Stored]) -> Value {
    let versions: Vec<String> = of.iter().map(|p| p.lower_version()).collect();
    json!({ "versions": versions })
}

fn leaf_address(base: &str, p: &Stored) -> String {
    let (id, version) = (p.lower_id(), p.lower_version());
    format!("{base}/registration/{id}/{version}.json")
}

fn content_address(base: &str, p: &Stored) -> String {
    let (id, version) = (p.lower_id(), p.lower_version());
    format!("{base}/v3-flatcontainer/{id}/{version}/{}", p.file_name())
}

/// All that is known of a version. `date` writes seconds since 1970 as ISO 8601.
fn entry(base: &str, p: &Stored, date: &dyn Fn(u64) -> String) -> Value {
    let groups: Vec<Value> = p
        .groups
        .iter()
        .map(|g| {
            let needs: Vec<Value> = g
                .dependencies
                .iter()
                .map(|(id, range)| {
                    json!({
                        "id": id,
                        "range": range,
                        "registration": format!("{base}/registration/{}/index.json", id.to_lowercase()),
                    })
                })
                .collect();
            let mut group = json!({ "dependencies": needs });
            if let Some(framework) = &g.framework {
                group["targetFramework"] = framework.as_str().into();
            }
            group
        })
        .collect();
    json!({
        "@id": leaf_address(base, p),
        "id": p.id,
        "version": p.version,
        "authors": p.authors,
        "description": p.description,
        "tags": tags(p),
        "projectUrl": p.project_url,
        "licenseExpression": p.license,
        "listed": p.listed,
        "published": date(p.at),
        "packageContent": content_address(base, p),
        "dependencyGroups": groups,
    })
}

fn tags(p: &Stored) -> Vec<&str> {
    p.tags
        .split([' ', ',', ';'])
        .filter(|t| !t.is_empty())
        .collect()
}

/// A version in the registrations of its package.
pub fn leaf(base: &str, p: &Stored, date: &dyn Fn(u64) -> String) -> Value {
    json!({
        "@id": leaf_address(base, p),
        "catalogEntry": entry(base, p, date),
        "listed": p.listed,
        "packageContent": content_address(base, p),
        "registration": format!("{base}/registration/{}/index.json", p.lower_id()),
    })
}

/// The registrations of a package: its versions in one page, the lowest first.
pub fn registration(base: &str, of: &[&Stored], date: &dyn Fn(u64) -> String) -> Value {
    let (Some(first), Some(last)) = (of.first(), of.last()) else {
        return json!({ "count": 0, "items": [] });
    };
    let at = format!("{base}/registration/{}/index.json", first.lower_id());
    let items: Vec<Value> = of.iter().map(|p| leaf(base, p, date)).collect();
    json!({
        "@id": at,
        "count": 1,
        "items": [{
            "@id": format!("{at}#page/{}/{}", first.lower_version(), last.lower_version()),
            "parent": at,
            "count": items.len(),
            "lower": first.version,
            "upper": last.version,
            "items": items,
        }],
    })
}

/// What is looked for in the feed.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Asked {
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub skip: Option<usize>,
    #[serde(default)]
    pub take: Option<usize>,
    #[serde(default)]
    pub prerelease: bool,
    /// The versions of this package ([`complete`]).
    #[serde(default)]
    pub id: Option<String>,
    /// Of this type only (`DotnetTool`).
    #[serde(default, rename = "packageType")]
    pub kind: Option<String>,
}

/// The packages that have every word of the question in their name, their description or
/// their tags, by name: for each, the versions shown.
fn found<'a>(packages: &'a [Stored], asked: &Asked) -> Vec<Vec<&'a Stored>> {
    let mut ids: Vec<String> = packages.iter().map(Stored::lower_id).collect();
    ids.sort();
    ids.dedup();
    let question = asked.q.to_lowercase();
    let words: Vec<&str> = question
        .split_whitespace()
        // `packageid:hello`, as nuget.org takes it.
        .map(|w| w.split_once(':').map_or(w, |(_, w)| w))
        .collect();
    ids.iter()
        .map(|id| {
            let mut shown = of(packages, id);
            shown.retain(|p| p.listed && (asked.prerelease || !p.prerelease()));
            shown
        })
        .filter(|shown| {
            shown.last().is_some_and(|p| {
                let kind = asked.kind.as_deref().filter(|k| !k.is_empty());
                let text = format!("{} {} {}", p.id, p.description, p.tags).to_lowercase();
                kind.is_none_or(|k| {
                    p.types.iter().any(|t| t.eq_ignore_ascii_case(k))
                        || (p.types.is_empty() && k.eq_ignore_ascii_case("dependency"))
                }) && words.iter().all(|w| text.contains(w))
            })
        })
        .collect()
}

/// A page of what was found.
fn page<T>(found: Vec<T>, asked: &Asked) -> impl Iterator<Item = T> {
    found
        .into_iter()
        .skip(asked.skip.unwrap_or(0))
        .take(asked.take.unwrap_or(20).min(1000))
}

/// The answer to a search.
pub fn search(base: &str, packages: &[Stored], asked: &Asked) -> Value {
    let found = found(packages, asked);
    let total = found.len();
    let data: Vec<Value> = page(found, asked)
        .filter_map(|shown| {
            let last = shown.last()?;
            let versions: Vec<Value> = shown
                .iter()
                .map(|p| json!({ "@id": leaf_address(base, p), "version": p.version, "downloads": 0 }))
                .collect();
            let types: Vec<Value> = if last.types.is_empty() {
                vec![json!({ "name": "Dependency" })]
            } else {
                last.types.iter().map(|t| json!({ "name": t })).collect()
            };
            Some(json!({
                "id": last.id,
                "version": last.version,
                "description": last.description,
                "authors": [last.authors],
                "tags": tags(last),
                "projectUrl": last.project_url,
                "registration": format!("{base}/registration/{}/index.json", last.lower_id()),
                "packageTypes": types,
                "versions": versions,
            }))
        })
        .collect();
    json!({ "totalHits": total, "data": data })
}

/// The names that a question completes, or the versions of a package.
pub fn complete(packages: &[Stored], asked: &Asked) -> Value {
    if let Some(id) = asked.id.as_deref().filter(|id| !id.is_empty()) {
        let versions: Vec<&str> = of(packages, id)
            .into_iter()
            .filter(|p| p.listed && (asked.prerelease || !p.prerelease()))
            .map(|p| p.version.as_str())
            .collect();
        return json!({ "data": versions });
    }
    let found = found(packages, asked);
    let total = found.len();
    let data: Vec<&str> = page(found, asked)
        .filter_map(|shown| Some(shown.last()?.id.as_str()))
        .collect();
    json!({ "totalHits": total, "data": data })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn package(files: &[(&str, &str)]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut out);
        for (name, text) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        out.into_inner()
    }

    fn nuspec(id: &str, version: &str) -> String {
        format!(
            "\u{feff}<?xml version=\"1.0\"?>\n<package xmlns=\"http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd\"><metadata>\n<id>{id}</id><version>{version}</version><authors>Ann &amp; Bob</authors><license type=\"expression\">MIT</license><description>Says &lt;hello&gt;</description><tags>greet hello</tags><packageTypes><packageType name=\"DotnetTool\" /></packageTypes><dependencies><group targetFramework=\"net8.0\"><dependency id=\"Acme.Lib\" version=\"[1.0,2.0)\" /></group><group targetFramework=\"net10.0\" /></dependencies></metadata></package>"
        )
    }

    fn stored(id: &str, version: &str) -> Stored {
        inspect(&package(&[("x.nuspec", &nuspec(id, version))]), "me", 7).unwrap()
    }

    #[test]
    fn a_package_says_what_its_nuspec_does() {
        let p = stored("Acme.Hello", "1.02");
        assert_eq!((p.id.as_str(), p.version.as_str()), ("Acme.Hello", "1.2.0"));
        assert_eq!(p.file_name(), "acme.hello.1.2.0.nupkg");
        assert_eq!(
            (p.authors.as_str(), p.description.as_str()),
            ("Ann & Bob", "Says <hello>")
        );
        assert_eq!(
            (p.license.as_str(), p.types.as_slice()),
            ("MIT", ["DotnetTool".to_owned()].as_slice())
        );
        assert_eq!(p.groups.len(), 2);
        assert_eq!(p.groups[0].framework.as_deref(), Some("net8.0"));
        assert_eq!(
            p.groups[0].dependencies,
            [("Acme.Lib".into(), "[1.0,2.0)".into())]
        );
        assert!(p.groups[1].dependencies.is_empty());
        assert!(p.is("ACME.hello", "1.2") && !p.is("acme.hello", "1.2.1"));

        // Without groups.
        let old = "<package><metadata><id>a</id><version>1.0.0.0</version><dependencies><dependency id=\"b\" version=\"1\"/><dependency id=\"c\"/></dependencies></metadata></package>";
        let p = inspect(&package(&[("a.nuspec", old)]), "me", 7).unwrap();
        assert_eq!(p.groups.len(), 1);
        assert_eq!(p.groups[0].dependencies.len(), 2);
    }

    #[test]
    fn what_is_not_a_package_is_refused() {
        let why = |bytes: &[u8]| inspect(bytes, "me", 7).unwrap_err();
        assert!(why(b"hello").contains("a zip archive"));
        assert!(why(&package(&[("lib/a.nuspec", "x")])).contains("one .nuspec, at its root"));
        assert!(why(&package(&[("a.nuspec", "x"), ("b.nuspec", "x")])).contains("one .nuspec"));
        let named = |id: &str, version: &str| why(&package(&[("a.nuspec", &nuspec(id, version))]));
        assert!(named("../up", "1.0.0").contains("is not a name"));
        assert!(named("", "1.0.0").contains("is not a name"));
        assert!(named("a", "1.0.0-..").contains("is not a version"));
        assert!(named("a", "one").contains("is not a version"));
        assert!(
            why(&package(&[("a.nuspec", "<package><metadata></package>")]))
                .contains("cannot be read")
        );
    }

    #[test]
    fn versions_are_those_of_nuget() {
        for (written, is) in [
            ("1", Some("1.0.0")),
            ("1.0", Some("1.0.0")),
            ("01.02.03", Some("1.2.3")),
            ("1.2.3.0", Some("1.2.3")),
            ("1.2.3.4", Some("1.2.3.4")),
            ("1.0.0-Beta.1+sha", Some("1.0.0-Beta.1")),
            ("1.2.3.4.5", None),
            ("1..2", None),
            ("1.0-", None),
            ("", None),
        ] {
            assert_eq!(normalized(written).as_deref(), is, "{written}");
        }
        let mut versions = [
            "1.10.0",
            "1.0.0",
            "1.0.0-rc.2",
            "1.0.0-rc.10",
            "1.0.0-alpha",
            "1.0.0.1",
            "1.9.0",
        ];
        versions.sort_by(|a, b| compare(a, b));
        assert_eq!(
            versions,
            [
                "1.0.0-alpha",
                "1.0.0-rc.2",
                "1.0.0-rc.10",
                "1.0.0",
                "1.0.0.1",
                "1.9.0",
                "1.10.0"
            ]
        );
    }

    #[test]
    fn searches_show_what_is_listed() {
        let mut packages = vec![
            stored("Acme.Hello", "1.0.0"),
            stored("Acme.Hello", "2.0.0"),
            stored("Acme.Hello", "3.0.0-beta"),
            stored("Other", "1.0.0"),
        ];
        let ask = |packages: &[Stored], q: &str, prerelease: bool| {
            let asked = Asked {
                q: q.into(),
                prerelease,
                ..Asked::default()
            };
            search("http://x", packages, &asked)
        };
        let said = ask(&packages, "HELLO acme", false);
        assert_eq!(
            (&said["totalHits"], &said["data"][0]["version"]),
            (&json!(1), &json!("2.0.0"))
        );
        assert_eq!(
            ask(&packages, "acme", true)["data"][0]["version"],
            "3.0.0-beta"
        );
        assert_eq!(ask(&packages, "", false)["totalHits"], 2);
        packages[1].listed = false;
        assert_eq!(ask(&packages, "acme", false)["data"][0]["version"], "1.0.0");
        let of = of(&packages, "acme.HELLO");
        assert_eq!(versions(&of)["versions"].as_array().unwrap().len(), 3);
        let known = registration("http://x", &of, &|at| at.to_string());
        assert_eq!(
            known["items"][0]["items"][1]["catalogEntry"]["listed"],
            false
        );
        assert_eq!(
            (&known["items"][0]["lower"], &known["items"][0]["upper"]),
            (&json!("1.0.0"), &json!("3.0.0-beta"))
        );
        let asked = Asked {
            q: "ac".into(),
            take: Some(1),
            ..Asked::default()
        };
        assert_eq!(complete(&packages, &asked)["data"], json!(["Acme.Hello"]));
        let asked = Asked {
            id: Some("acme.hello".into()),
            ..Asked::default()
        };
        assert_eq!(complete(&packages, &asked)["data"], json!(["1.0.0"]));
    }
}
