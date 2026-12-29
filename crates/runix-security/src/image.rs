//! The packages installed in a container image, read from its layers: the archive that
//! `docker image save` writes (an OCI layout, or the older Docker one), its layers laid
//! one over the other as a container sees them (with their whiteouts), then the
//! package database of its distribution: Alpine (`apk`), Debian or Ubuntu (`dpkg`,
//! and the `status.d` of distroless images), whose packages are named after their source
//! package, the one the advisories of these distributions are about; Wolfi (`apk` too)
//! and those of RPM (Red Hat, Rocky, Alma, SUSE, Azure Linux…), whose advisories name the
//! packages themselves, their source, or both. And what other means installed there:
//! `node_modules`, the packages of Python, the modules of a program of Go ([`crate::holds`]).

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde_json::Value;

use crate::holds::{self, Held, Nameless};
use crate::sources::Found;
use crate::worded::{self, Words};
use crate::{Component, Inventory, rpm};

/// The distribution of an image, from its `os-release`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Distro {
    /// `alpine`, `debian`, `ubuntu`…
    pub id: String,
    /// `3.22.2`, `13`, `24.04`…
    pub version: String,
    /// `Alpine Linux v3.22`, `Debian GNU/Linux 13 (trixie)`…
    pub name: String,
}

/// What an image is made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// None in an image that holds a program and nothing else.
    pub distro: Option<Distro>,
    /// The packages of its distribution, and those of languages, each once at each version.
    pub components: Vec<Component>,
    /// Where the packages of languages are, by their package URL.
    pub places: BTreeMap<String, Vec<String>>,
    /// The licences its packages say they have, by package URL, and where they do; or why
    /// what they say is none.
    pub licences: BTreeMap<String, Result<(String, String), String>>,
    /// The jars that do not say which one they are.
    pub nameless: Vec<Nameless>,
    /// What there is in it that is not read.
    pub unread: Vec<String>,
    pub layers: usize,
    /// Its names (`alpine:3`), when the archive gives them.
    pub tags: Vec<String>,
}

impl Image {
    /// Looks for the jars without a name in deps.dev, by their content.
    pub fn name_jars(&mut self, deps_dev: &str) -> Result<(), String> {
        if self.nameless.is_empty() {
            return Ok(());
        }
        let known = holds::known(deps_dev, &self.nameless)?;
        self.nameless = known.unknown;
        for (path, package) in known.packages {
            // Where it is in the image: the jar that carries it.
            let path = path.split('!').next().unwrap_or(&path).to_owned();
            let at = self.places.entry(package.purl.clone()).or_default();
            if !at.contains(&path) {
                at.push(path);
            }
            if !self.components.iter().any(|c| c.purl == package.purl) {
                self.components.push(package);
            }
        }
        Ok(())
    }

    /// Its packages as those of a project: `image` is what it was asked by, a name or an
    /// archive, that stands for its name when it has none.
    pub fn inventory(self, image: &str) -> Inventory {
        let file = Path::new(image).file_name().map(|n| n.to_string_lossy());
        let whole = match self.tags.into_iter().next() {
            Some(tag) => tag,
            None => file.map_or_else(|| image.to_owned(), |name| name.into_owned()),
        };
        // `quay.io:443/team/app:1.2`: what follows the last colon, unless it is a port.
        let (name, version) = match whole.rsplit_once(':') {
            Some((name, tag)) if !tag.contains('/') => (name.to_owned(), tag.to_owned()),
            _ => (whole.clone(), "latest".to_owned()),
        };
        Inventory {
            name,
            version,
            components: self.components,
            lockfiles: vec![match self.distro {
                Some(distro) => format!("{} {} ({image})", distro.id, distro.version),
                None => image.to_owned(),
            }],
            licenses: BTreeMap::new(),
        }
    }
}

/// A file of a layer that matters here.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Content {
    Data(Vec<u8>),
    /// A symbolic link, to this target (as written).
    Symlink(String),
    /// A hard link, to this path of the image.
    Hardlink(String),
    /// The packages of languages it says are there.
    Holds(Held),
}

/// What a layer changes among the files that matter.
#[derive(Clone, Debug, Default)]
struct Layer {
    files: BTreeMap<String, Content>,
    /// Paths it deletes (`.wh.NAME`), or puts something else at.
    removed: Vec<String>,
    /// Folders whose content below it hides (`.wh..wh..opq`).
    opaque: Vec<String>,
}

fn wanted(path: &str) -> bool {
    let rpm = || {
        let name = rpm::FOLDERS.iter().find_map(|f| path.strip_prefix(f))?;
        let name = name.strip_suffix("-wal").unwrap_or(name);
        Some(rpm::NAMES.contains(&name))
    };
    matches!(
        path,
        "var/lib/dpkg/status" | "etc/os-release" | "usr/lib/os-release" | RPM_MANIFEST
    ) || APK.contains(&path)
        || rpm().unwrap_or(false)
        || path
            .strip_prefix("var/lib/dpkg/status.d/")
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
        || path
            .strip_prefix(DPKG_LISTS)
            .is_some_and(|rest| rest.ends_with(".list"))
        // The file, or the folder when it is a link to that of another package.
        || path.strip_prefix(DOCUMENTS).is_some_and(|rest| {
            rest.strip_suffix("/copyright").unwrap_or(rest).find('/').is_none()
        })
}

/// What each package of dpkg says of itself: its licence.
const DOCUMENTS: &str = "usr/share/doc/";

/// The files each package of dpkg brought.
const DPKG_LISTS: &str = "var/lib/dpkg/info/";

/// The programs that are looked into: a smaller one is not of Go, and what is larger than
/// that is no program.
const PROGRAMS: std::ops::Range<u64> = 64 * 1024..1024 * 1024 * 1024;

/// What a file says of the packages of languages: by its name, or as a program.
fn holds(path: &str, entry: &mut impl Read, size: u64) -> std::io::Result<Option<Held>> {
    let mut data = Vec::new();
    let kind = match holds::kind(path) {
        Some(kind) => kind,
        None => {
            entry.by_ref().take(4).read_to_end(&mut data)?;
            if data != *b"\x7fELF" || !PROGRAMS.contains(&size) {
                return Ok(None);
            }
            holds::Kind::Program
        }
    };
    entry.read_to_end(&mut data)?;
    let held = holds::read(kind, path, &data);
    Ok((held != Held::default()).then_some(held))
}

/// Where apk keeps its database: the newer place first.
const APK: [&str; 2] = ["usr/lib/apk/db/installed", "lib/apk/db/installed"];
/// What the images of Azure Linux without a package manager have in place of a database.
const RPM_MANIFEST: &str = "var/lib/rpmmanifest/container-manifest-2";

/// A path of an archive, without `./` nor `/` in front nor at the end.
fn clean(path: &str) -> String {
    let mut path = path.trim_end_matches('/');
    loop {
        if let Some(rest) = path.strip_prefix("./") {
            path = rest;
        } else if let Some(rest) = path.strip_prefix('/') {
            path = rest;
        } else {
            break;
        }
    }
    path.to_owned()
}

/// The files that matter of one layer (a tar, compressed with gzip, zstd or not).
fn layer(reader: impl Read) -> Result<Layer, String> {
    let mut reader = BufReader::new(reader);
    let head = reader.fill_buf().map_err(|e| e.to_string())?;
    let magic = head.get(..4).unwrap_or(head).to_vec();
    if magic.starts_with(&[0x1f, 0x8b]) {
        return read_layer(flate2::read::GzDecoder::new(reader));
    }
    if magic == [0x28, 0xb5, 0x2f, 0xfd] {
        let plain = ruzstd::decoding::StreamingDecoder::new(reader).map_err(|e| e.to_string())?;
        return read_layer(plain);
    }
    read_layer(reader)
}

fn read_layer(reader: impl Read) -> Result<Layer, String> {
    let mut archive = tar::Archive::new(reader);
    let mut out = Layer::default();
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = clean(&entry.path().map_err(|e| e.to_string())?.to_string_lossy());
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_owned()),
            None => (String::new(), path.clone()),
        };
        if name == ".wh..wh..opq" {
            out.opaque.push(dir);
            continue;
        }
        if let Some(gone) = name.strip_prefix(".wh.") {
            out.removed.push(format!("{dir}{gone}"));
            continue;
        }
        let kind = entry.header().entry_type();
        if !wanted(&path) {
            if !kind.is_dir() {
                let size = entry.size();
                let held = match kind.is_file() {
                    true => holds(&path, &mut entry, size).map_err(|e| e.to_string())?,
                    false => None,
                };
                match held {
                    Some(held) => drop(out.files.insert(path, Content::Holds(held))),
                    None => out.removed.push(path),
                }
            }
            continue;
        }
        let content = if kind.is_symlink() {
            let target = entry.link_name().map_err(|e| e.to_string())?;
            Content::Symlink(
                target
                    .map(|t| t.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        } else if kind.is_hard_link() {
            let target = entry.link_name().map_err(|e| e.to_string())?;
            Content::Hardlink(clean(
                &target
                    .map(|t| t.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ))
        } else if kind.is_file() {
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(|e| e.to_string())?;
            Content::Data(data)
        } else {
            continue;
        };
        out.files.insert(path, content);
    }
    Ok(out)
}

/// The files that matter of the image: its layers, from the first to the last, each
/// over the one before.
fn merge(layers: &[Layer]) -> BTreeMap<String, Content> {
    let mut files: BTreeMap<String, Content> = BTreeMap::new();
    for layer in layers {
        for dir in &layer.opaque {
            files.retain(|path, _| !path.starts_with(dir.as_str()));
        }
        for gone in &layer.removed {
            files.remove(gone);
            let below = format!("{gone}/");
            let inside: Vec<String> = (files.range(below.clone()..))
                .map(|(path, _)| path.clone())
                .take_while(|path| path.starts_with(&below))
                .collect();
            for path in inside {
                files.remove(&path);
            }
        }
        for (path, content) in &layer.files {
            files.insert(path.clone(), content.clone());
        }
    }
    files
}

/// A path with its `.` and `..` resolved, without `/` in front.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// The content of a file of the image, through its links.
fn read(files: &BTreeMap<String, Content>, path: &str) -> Option<Vec<u8>> {
    let mut path = path.to_owned();
    for _ in 0..8 {
        match files.get(&path)? {
            Content::Data(data) => return Some(data.clone()),
            Content::Holds(_) => return None,
            Content::Hardlink(target) => path = target.clone(),
            Content::Symlink(target) => {
                let joined = if target.starts_with('/') {
                    target.clone()
                } else {
                    let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                    format!("{dir}/{target}")
                };
                path = normalize(&joined);
            }
        }
    }
    None
}

/// The distribution an `os-release` describes.
pub fn os_release(text: &str) -> Option<Distro> {
    let mut fields: BTreeMap<&str, String> = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.trim().split_once('=') {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            fields.insert(key.trim(), value.to_owned());
        }
    }
    let id = fields.get("ID")?.clone();
    Some(Distro {
        version: fields.get("VERSION_ID").cloned().unwrap_or_default(),
        name: fields
            .get("PRETTY_NAME")
            .or_else(|| fields.get("NAME"))
            .cloned()
            .unwrap_or_else(|| id.clone()),
        id,
    })
}

/// The packages of an apk database (`lib/apk/db/installed`), each with its source: its
/// origin (`o:`), or itself without one.
fn apk_packages(text: &str) -> Vec<rpm::Package> {
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let field = |key: &str| block.lines().find_map(|line| line.strip_prefix(key));
        let (Some(name), Some(version)) = (field("P:"), field("V:")) else {
            continue;
        };
        out.push(rpm::Package {
            name: name.to_owned(),
            version: version.to_owned(),
            source: (field("o:").unwrap_or(name).to_owned(), version.to_owned()),
            licence: field("L:").unwrap_or_default().to_owned(),
            ..rpm::Package::default()
        });
    }
    out
}

/// The packages installed of a dpkg status file, each with its source: its `Source:` (with
/// its own version when it gives one), or itself without one.
fn dpkg_packages(text: &str) -> Vec<rpm::Package> {
    let mut out = Vec::new();
    for stanza in text.split("\n\n") {
        let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
        for line in stanza.lines() {
            if line.starts_with(' ') || line.starts_with('\t') {
                continue;
            }
            if let Some((key, value)) = line.split_once(':') {
                fields.insert(key.trim(), value.trim());
            }
        }
        // Without `Status:` (the `status.d` of distroless images), it is installed.
        if fields
            .get("Status")
            .is_some_and(|s| !s.ends_with(" installed") || s.contains("not-installed"))
        {
            continue;
        }
        let (Some(name), Some(version)) = (fields.get("Package"), fields.get("Version")) else {
            continue;
        };
        let source = fields.get("Source").unwrap_or(name);
        let (source, of) = match source.split_once(' ') {
            Some((source, own)) => (source, own.trim().trim_matches(['(', ')']).trim()),
            None => (*source, *version),
        };
        out.push(rpm::Package {
            name: (*name).to_owned(),
            version: (*version).to_owned(),
            source: (source.to_owned(), of.to_owned()),
            ..rpm::Package::default()
        });
    }
    out
}

/// A part of a package URL, with what it may not hold as such encoded.
pub(crate) fn encode(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '~') {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for byte in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// The package URL of a package that says which source it was made of:
/// `pkg:rpm/rocky/openssl-libs@3.0.7-24.el9?distro=rocky-9.3&epoch=1&upstream=openssl-3.0.7-24.el9.src.rpm`.
fn purl_with_source(kind: &str, distro: &Distro, package: &rpm::Package) -> String {
    // An epoch is in the version of Debian, and beside that of RPM.
    let (epoch, version) = match package.version.split_once(':') {
        Some((epoch, version)) if kind == "rpm" => (Some(epoch), version),
        _ => (None, package.version.as_str()),
    };
    let mut out = format!(
        "pkg:{kind}/{}/{}@{}?distro={}",
        encode(&distro.id.to_lowercase()),
        encode(&package.name),
        encode(version),
        encode(&distro.id)
    );
    if !distro.version.is_empty() {
        out.push_str(&format!("-{}", encode(&distro.version)));
    }
    if let Some(epoch) = epoch {
        out.push_str(&format!("&epoch={epoch}"));
    }
    if let Some(module) = &package.module {
        out.push_str(&format!("&rpmmod={}", encode(module)));
    }
    let (name, version) = &package.source;
    let source = match kind {
        "rpm" => {
            let version = version.split_once(':').map_or(version.as_str(), |v| v.1);
            format!("{name}-{version}.src.rpm")
        }
        _ if *name == package.name && *version == package.version => return out,
        "deb" if *version != package.version => format!("{name}@{version}"),
        _ => name.clone(),
    };
    out + "&upstream=" + &encode(&source)
}

/// The packages RPM installed, wherever and however it keeps them.
fn rpm_packages(files: &BTreeMap<String, Content>) -> Result<Vec<rpm::Package>, String> {
    if let Some(text) = read(files, RPM_MANIFEST) {
        return Ok(rpm::manifest(&String::from_utf8_lossy(&text)));
    }
    for folder in rpm::FOLDERS {
        for name in rpm::NAMES {
            let path = format!("{folder}{name}");
            if let Some(database) = read(files, &path) {
                let wal = read(files, &format!("{path}-wal"));
                return rpm::packages(&database, wal.as_deref());
            }
        }
    }
    Err("no RPM database in the image (usr/lib/sysimage/rpm, var/lib/rpm)".into())
}

/// The distributions whose packages RPM installs, by the start of their id.
const OF_RPM: [&str; 16] = [
    "rhel",
    "centos",
    "rocky",
    "almalinux",
    "fedora",
    "ol",
    "amzn",
    "opensuse",
    "sles",
    "sle_",
    "sl-micro",
    "azurelinux",
    "mariner",
    "openeuler",
    "mageia",
    "photon",
];
/// Those of apk whose advisories name the packages and not only their sources.
const OF_APK: [&str; 3] = ["wolfi", "chainguard", "minimos"];

/// The packages of the distribution, and the files these brought.
#[derive(Default)]
struct Installed {
    components: Vec<Component>,
    files: HashSet<String>,
    licences: BTreeMap<String, Found>,
}

fn text(data: Vec<u8>) -> String {
    String::from_utf8_lossy(&data).into_owned()
}

/// What the package manager of a distribution installed; nothing for one that is not read.
fn installed(
    distro: &Distro,
    files: &BTreeMap<String, Content>,
) -> Result<Option<Installed>, String> {
    let id = distro.id.to_lowercase();
    let apk = || {
        (APK.iter().find_map(|path| read(files, path)))
            .map(text)
            .ok_or("no apk database in the image (lib/apk/db/installed)")
    };
    let (kind, packages, brought): (&'static str, Vec<rpm::Package>, HashSet<String>) =
        if OF_RPM.iter().any(|start| id.starts_with(start)) {
            let packages = rpm_packages(files)?;
            let brought = packages.iter().flat_map(|p| p.files.clone()).collect();
            ("rpm", packages, brought)
        } else if id == "alpine" || OF_APK.contains(&id.as_str()) {
            let database = apk()?;
            ("apk", apk_packages(&database), holds::of_apk(&database))
        } else if ["debian", "ubuntu"].contains(&id.as_str()) {
            let (status, brought) = dpkg(files)?;
            ("deb", dpkg_packages(&status), brought)
        } else {
            return Ok(None);
        };
    let mut licences = BTreeMap::new();
    let mut components: Vec<Component> = Vec::new();
    for package in packages {
        let purl = purl_with_source(kind, distro, &package);
        // The same for two architectures.
        if licences.contains_key(&purl) {
            continue;
        }
        let from = |licence| (licence, format!("its package, of {}", distro.name));
        let licence = match kind {
            "deb" => match copyright(files, &package.name) {
                Some(text) => worded::debian(&text).map(from),
                None => Err("no copyright file in the image".to_owned()),
            },
            _ if package.licence.is_empty() => Err("its package names no licence".to_owned()),
            _ => {
                let words = match kind {
                    "apk" => Words::Apk,
                    _ => Words::Rpm,
                };
                (words.expression(&package.licence).map(from))
                    .ok_or_else(|| format!("its package says `{}`", package.licence))
            }
        };
        licences.insert(purl.clone(), licence);
        components.push(Component {
            ecosystem: kind,
            purl,
            name: package.name,
            version: package.version,
            hash: None,
            source: None,
            depends_on: Vec::new(),
            unpinned: false,
        });
    }
    components.sort_by(|a, b| a.purl.cmp(&b.purl));
    Ok(Some(Installed {
        components,
        files: brought,
        licences,
    }))
}

/// What dpkg says is installed, and the files it brought.
fn dpkg(files: &BTreeMap<String, Content>) -> Result<(String, HashSet<String>), String> {
    let mut status = read(files, "var/lib/dpkg/status")
        .map(text)
        .unwrap_or_default();
    let mut brought = HashSet::new();
    for path in files.keys() {
        let content = || read(files, path).map(text).unwrap_or_default();
        if path.starts_with(DPKG_LISTS) {
            brought.extend(holds::of_dpkg(&content()));
        } else if path.starts_with("var/lib/dpkg/status.d/") {
            // `5f3b…  usr/bin/x`, of the distroless images.
            if path.ends_with(".md5sums") {
                let sums = content();
                let files = sums.lines().filter_map(|line| line.split_once("  "));
                brought.extend(files.map(|(_, file)| file.to_owned()));
            } else {
                status.push_str("\n\n");
                status.push_str(&content());
            }
        }
    }
    if status.trim().is_empty() {
        return Err("no dpkg database in the image (var/lib/dpkg/status)".into());
    }
    Ok((status, brought))
}

/// The `copyright` of a package of Debian, in its folder or in the one this is a link to.
fn copyright(files: &BTreeMap<String, Content>, package: &str) -> Option<String> {
    let folder = format!("{DOCUMENTS}{package}");
    let path = match files.get(&folder) {
        Some(Content::Symlink(target)) if target.starts_with('/') => normalize(target),
        Some(Content::Symlink(target)) => normalize(&format!("{DOCUMENTS}{target}")),
        _ => folder,
    };
    read(files, &format!("{path}/copyright")).map(text)
}

/// What an image is made of, from the files of its layers, laid in order.
fn inventory(layers: &[Layer], tags: Vec<String>) -> Result<Image, String> {
    let files = merge(layers);
    let release = (read(&files, "etc/os-release"))
        .or_else(|| read(&files, "usr/lib/os-release"))
        .map(text);
    let mut distro = match &release {
        Some(release) => Some(os_release(release).ok_or("an os-release without ID in the image")?),
        None => None,
    };
    // `24.03 (LTS-SP1)`: the version alone does not say which.
    if let Some(distro) = &mut distro
        && distro.id == "openEuler"
        && let Some((_, kind)) = distro.name.split_once('(')
    {
        distro.version = format!("{}-{}", distro.version, kind.trim_end_matches(')'));
    }
    let mut unread = Vec::new();
    let found = match &distro {
        Some(distro) => installed(distro, &files)?.unwrap_or_else(|| {
            unread.push(format!("the packages of {}", distro.name));
            Installed::default()
        }),
        None => Installed::default(),
    };
    let (mut components, mut licences) = (found.components, found.licences);
    let mut languages: BTreeMap<String, Component> = BTreeMap::new();
    let mut places: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut nameless = Vec::new();
    for (path, content) in &files {
        let Content::Holds(held) = content else {
            continue;
        };
        // Installed by the distribution, and told with its packages.
        if found.files.contains(path) {
            continue;
        }
        nameless.extend(held.nameless.iter().cloned());
        for (purl, licence) in &held.licences {
            // Another copy of it may say more.
            match licences.get(purl) {
                Some(Ok(_)) => {}
                _ => drop(licences.insert(purl.clone(), licence.clone())),
            }
        }
        for package in &held.packages {
            let at = places.entry(package.purl.clone()).or_default();
            if !at.contains(path) {
                at.push(path.clone());
            }
            languages
                .entry(package.purl.clone())
                .or_insert_with(|| package.clone());
        }
    }
    components.extend(languages.into_values());
    if components.is_empty() && nameless.is_empty() && unread.is_empty() {
        return Err(
            "nothing in the image says what it holds: no distribution, no package of a language, no program of Go"
                .into(),
        );
    }
    Ok(Image {
        distro,
        components,
        licences,
        places,
        nameless,
        unread,
        layers: layers.len(),
        tags,
    })
}

/// An entry of the outer archive: a layer read, or a link to another entry.
enum Entry {
    Layer(Layer),
    Link(String),
}

/// What the image of an archive written by `docker image save` (or `podman save`) is
/// made of: the first image of its `manifest.json`.
pub fn read_archive(archive: &Path) -> Result<Image, String> {
    let open = || {
        std::fs::File::open(archive)
            .map(|f| tar::Archive::new(BufReader::new(f)))
            .map_err(|e| format!("{}: {e}", archive.display()))
    };
    let broken = |e: std::io::Error| format!("{}: {e}", archive.display());
    // Its manifest first: where its layers are, in order.
    let mut manifest: Option<Value> = None;
    for entry in open()?.entries().map_err(broken)? {
        let mut entry = entry.map_err(broken)?;
        if clean(&entry.path().map_err(broken)?.to_string_lossy()) == "manifest.json" {
            let mut text = String::new();
            entry.read_to_string(&mut text).map_err(broken)?;
            manifest = Some(
                serde_json::from_str(&text)
                    .map_err(|e| format!("{}: manifest.json: {e}", archive.display()))?,
            );
            break;
        }
    }
    let manifest = manifest.ok_or_else(|| {
        format!(
            "{}: not an image archive (no manifest.json): one of `docker image save`",
            archive.display()
        )
    })?;
    let first = &manifest[0];
    let names: Vec<String> = first["Layers"]
        .as_array()
        .ok_or_else(|| format!("{}: manifest.json without layers", archive.display()))?
        .iter()
        .filter_map(|l| l.as_str().map(clean))
        .collect();
    let tags = first["RepoTags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().map(str::to_owned))
        .collect();
    // Then each layer (the same one is read once, wherever it is used).
    let mut read: BTreeMap<String, Entry> = BTreeMap::new();
    for entry in open()?.entries().map_err(broken)? {
        let entry = entry.map_err(broken)?;
        let path = clean(&entry.path().map_err(broken)?.to_string_lossy());
        if !names.contains(&path) || read.contains_key(&path) {
            continue;
        }
        if entry.header().entry_type().is_symlink() {
            let target = entry
                .link_name()
                .map_err(broken)?
                .map(|t| t.to_string_lossy().into_owned())
                .unwrap_or_default();
            let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let link = Entry::Link(normalize(&format!("{dir}/{target}")));
            read.insert(path, link);
            continue;
        }
        let layer = layer(entry).map_err(|e| format!("{}: {path}: {e}", archive.display()))?;
        read.insert(path, Entry::Layer(layer));
    }
    let mut layers = Vec::new();
    for name in &names {
        let mut at = name.clone();
        let layer = loop {
            match read.get(&at) {
                Some(Entry::Layer(layer)) => break layer.clone(),
                Some(Entry::Link(target)) if *target != at => at = target.clone(),
                _ => {
                    return Err(format!(
                        "{}: the layer {name} is not in the archive",
                        archive.display()
                    ));
                }
            }
        };
        layers.push(layer);
    }
    inventory(&layers, tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_databases() {
        let apk = "C:Q1abc=\nP:busybox\nV:1.37.0-r18\no:busybox\n\nP:ssl_client\nV:1.37.0-r18\no:busybox\n\nP:libcrypto3\nV:3.5.1-r0\no:openssl\n\nP:alpine-baselayout\nV:3.7.0-r0\n";
        let purls = |distro: &Distro, kind, packages: Vec<rpm::Package>| -> Vec<String> {
            (packages.iter())
                .map(|package| purl_with_source(kind, distro, package))
                .collect()
        };
        let alpine = os_release("ID=alpine\nVERSION_ID=3.22.2\n").unwrap();
        assert_eq!(
            purls(&alpine, "apk", apk_packages(apk)),
            [
                "pkg:apk/alpine/busybox@1.37.0-r18?distro=alpine-3.22.2",
                "pkg:apk/alpine/ssl_client@1.37.0-r18?distro=alpine-3.22.2&upstream=busybox",
                "pkg:apk/alpine/libcrypto3@3.5.1-r0?distro=alpine-3.22.2&upstream=openssl",
                "pkg:apk/alpine/alpine-baselayout@3.7.0-r0?distro=alpine-3.22.2",
            ]
        );
        let dpkg = "Package: libssl3t64\nStatus: install ok installed\nSource: openssl\nVersion: 3.5.1-1\nDescription: Secure Sockets Layer\n toolkit\n\nPackage: libc6\nStatus: install ok installed\nSource: glibc (2.41-12)\nVersion: 2.41-12+b1\n\nPackage: old\nStatus: deinstall ok config-files\nVersion: 1.0\n\nPackage: bash\nStatus: install ok installed\nVersion: 1:5.2.37-2\n";
        let distro = os_release(
            "PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nNAME=\"Debian GNU/Linux\"\nVERSION_ID=\"13\"\nID=debian\n",
        )
        .unwrap();
        assert_eq!(
            (
                distro.id.as_str(),
                distro.version.as_str(),
                distro.name.as_str()
            ),
            ("debian", "13", "Debian GNU/Linux 13 (trixie)")
        );
        assert_eq!(
            purls(&distro, "deb", dpkg_packages(dpkg)),
            [
                "pkg:deb/debian/libssl3t64@3.5.1-1?distro=debian-13&upstream=openssl",
                "pkg:deb/debian/libc6@2.41-12%2Bb1?distro=debian-13&upstream=glibc%402.41-12",
                "pkg:deb/debian/bash@1%3A5.2.37-2?distro=debian-13",
            ]
        );
    }

    /// A tar of these files: (path, content), or (path, `-> target`) for a symlink.
    fn tar(files: &[(&str, &str)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            if let Some(target) = content.strip_prefix("-> ") {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_mode(0o777);
                builder.append_link(&mut header, path, target).unwrap();
            } else {
                header.set_size(content.len() as u64);
                header.set_mode(0o644);
                builder
                    .append_data(&mut header, path, content.as_bytes())
                    .unwrap();
            }
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn a_layer_compressed_with_zstd() {
        let plain = tar(&[("etc/os-release", "ID=wolfi\n"), ("usr/bin/bash", "binary")]);
        let level = ruzstd::encoding::CompressionLevel::Fastest;
        let packed = ruzstd::encoding::compress_to_vec(&plain[..], level);
        assert!(packed.len() < plain.len());
        let read = layer(&packed[..]).unwrap();
        assert_eq!(read.files, layer(&plain[..]).unwrap().files);
        assert_eq!(read.files.len(), 1);
    }

    #[test]
    fn the_layers_of_an_archive_laid_one_over_the_other() {
        use std::io::Write;
        let base = tar(&[
            ("etc/os-release", "-> ../usr/lib/os-release"),
            (
                "usr/lib/os-release",
                "ID=debian\nVERSION_ID=\"12\"\nPRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\n",
            ),
            (
                "var/lib/dpkg/status",
                "Package: bash\nStatus: install ok installed\nVersion: 5.2.15-2\n\nPackage: curl\nStatus: install ok installed\nVersion: 7.88.1-10\n",
            ),
            (
                "var/lib/dpkg/status.d/tzdata",
                "Package: tzdata\nVersion: 2024a-0\n",
            ),
            ("var/lib/dpkg/status.d/gone", "Package: gone\nVersion: 1\n"),
            ("usr/bin/bash", "binary"),
        ]);
        // The second layer, compressed: curl removed then upgraded, a file deleted.
        let top = {
            let plain = tar(&[
                (
                    "var/lib/dpkg/status",
                    "Package: bash\nStatus: install ok installed\nVersion: 5.2.15-2\n\nPackage: curl\nStatus: install ok installed\nVersion: 7.88.1-10+deb12u5\n",
                ),
                ("var/lib/dpkg/status.d/.wh.gone", ""),
            ]);
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gz.write_all(&plain).unwrap();
            gz.finish().unwrap()
        };
        let manifest = r#"[{"Config":"blobs/sha256/c","RepoTags":["app:1"],"Layers":["blobs/sha256/a","blobs/sha256/b","blobs/sha256/a2"]}]"#;
        // The OCI layout of `docker image save`, the manifest after the layers, and a
        // layer used twice.
        let mut builder = tar::Builder::new(Vec::new());
        let mut add = |path: &str, data: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            builder.append_data(&mut header, path, data).unwrap();
        };
        add("blobs/sha256/a", &base);
        add("blobs/sha256/b", &top);
        add("manifest.json", manifest.as_bytes());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, "blobs/sha256/a2", "a")
            .unwrap();
        let bytes = builder.into_inner().unwrap();
        let dir = std::env::temp_dir().join(format!("runix-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app.tar");
        std::fs::write(&file, bytes).unwrap();

        // Read with the base layer on top again: the old curl is back.
        let image = read_archive(&file).unwrap();
        assert_eq!(image.layers, 3);
        assert_eq!(image.tags, ["app:1"]);
        assert_eq!(image.distro.unwrap().name, "Debian GNU/Linux 12 (bookworm)");
        let packages: Vec<&str> = image.components.iter().map(|c| c.purl.as_str()).collect();
        assert_eq!(
            packages,
            [
                "pkg:deb/debian/bash@5.2.15-2?distro=debian-12",
                "pkg:deb/debian/curl@7.88.1-10?distro=debian-12",
                "pkg:deb/debian/gone@1?distro=debian-12",
                "pkg:deb/debian/tzdata@2024a-0?distro=debian-12",
            ]
        );

        // Only the two first layers: the whiteout and the new status hold.
        let manifest = r#"[{"Layers":["blobs/sha256/a","blobs/sha256/b"]}]"#;
        let mut builder = tar::Builder::new(Vec::new());
        for (path, data) in [
            ("manifest.json", manifest.as_bytes()),
            ("blobs/sha256/a", &base),
            ("blobs/sha256/b", &top),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            builder.append_data(&mut header, path, data).unwrap();
        }
        std::fs::write(&file, builder.into_inner().unwrap()).unwrap();
        let image = read_archive(&file).unwrap();
        let packages: Vec<(&str, &str)> = image
            .components
            .iter()
            .map(|c| (c.name.as_str(), c.version.as_str()))
            .collect();
        assert_eq!(
            packages,
            [
                ("bash", "5.2.15-2"),
                ("curl", "7.88.1-10+deb12u5"),
                ("tzdata", "2024a-0"),
            ]
        );
        assert!(image.tags.is_empty());

        // Not an image.
        std::fs::write(&file, tar(&[("hello.txt", "hi")])).unwrap();
        assert!(
            read_archive(&file)
                .unwrap_err()
                .contains("no manifest.json")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
