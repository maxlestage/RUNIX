//! A Python package index.
//!
//! - `twine upload` sends `POST …/legacy/`, a form: `:action=file_upload`, the name and
//!   version of the project, the digests of the file, and the file (`content`).
//! - `pip install` reads the simple repository API (PEP 503): a page of links per
//!   project, each to a file with its SHA-256 (`#sha256=…`) and the Python versions it
//!   needs (`data-requires-python`).
//!
//! Wheels (`.whl`) and source distributions (`.tar.gz`) are taken; a file is never
//! replaced, and it must be the project and version it is uploaded as: its metadata
//! (`METADATA` in a wheel, `PKG-INFO` in a source distribution) says so.

use std::collections::BTreeMap;
use std::io::Read;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The largest file taken.
pub const MAX_FILE: usize = 64 * 1024 * 1024;

/// A project name, as PEP 503 compares them: in lowercase, runs of `-`, `_` and `.` as
/// one `-`.
pub fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut separator = false;
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            separator = true;
        } else {
            if separator && !out.is_empty() {
                out.push('-');
            }
            separator = false;
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// A project name (PEP 508): ASCII letters and digits, with `-`, `_` and `.` inside.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

/// A version (PEP 440, loosely): it starts with a digit, then digits, letters, `.`,
/// `!`, `+`, `-` and `_`.
pub fn valid_version(version: &str) -> bool {
    let b = version.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_digit()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'!' | b'+' | b'-' | b'_'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Wheel,
    Sdist,
}

/// What the name of a file says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileName {
    pub name: String,
    pub version: String,
    pub kind: Kind,
}

/// `runix_hello-1.0.0-py3-none-any.whl`, `runix_hello-1.0.0.tar.gz`.
pub fn file_name(file: &str) -> Option<FileName> {
    if file.len() > 255 || file.contains(['/', '\\']) || file.starts_with('.') {
        return None;
    }
    let (name, version, kind) = if let Some(stem) = file.strip_suffix(".whl") {
        let parts: Vec<&str> = stem.split('-').collect();
        if !(parts.len() == 5 || parts.len() == 6) {
            return None;
        }
        (parts[0], parts[1], Kind::Wheel)
    } else {
        let stem = file.strip_suffix(".tar.gz")?;
        let (name, version) = stem.rsplit_once('-')?;
        (name, version, Kind::Sdist)
    };
    (valid_name(name) && valid_version(version)).then(|| FileName {
        name: name.to_owned(),
        version: version.to_owned(),
        kind,
    })
}

/// What a distribution says of itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub name: String,
    pub version: String,
    pub requires_python: Option<String>,
    pub summary: Option<String>,
}

/// The headers of a `METADATA` or `PKG-INFO` file (up to its first empty line).
fn metadata(text: &str) -> Metadata {
    let mut m = Metadata::default();
    for line in text.lines() {
        if line.trim().is_empty() {
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_owned();
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => m.name = value,
            "version" => m.version = value,
            "requires-python" => m.requires_python = Some(value),
            "summary" => m.summary = Some(value),
            _ => {}
        }
    }
    m
}

fn read_limited(reader: impl Read) -> Result<String, String> {
    let mut text = String::new();
    reader
        .take(1024 * 1024)
        .read_to_string(&mut text)
        .map_err(|e| format!("its metadata is not text: {e}"))?;
    Ok(text)
}

/// The metadata inside a distribution.
pub fn inspect(file: &FileName, bytes: &[u8]) -> Result<Metadata, String> {
    match file.kind {
        Kind::Wheel => {
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
                .map_err(|e| format!("the wheel is not a zip archive: {e}"))?;
            let wanted = format!("{}-{}.dist-info/METADATA", file.name, file.version);
            let entry = archive
                .by_name(&wanted)
                .map_err(|_| format!("the wheel has no {wanted}"))?;
            Ok(metadata(&read_limited(entry)?))
        }
        Kind::Sdist => {
            let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
            let top = format!("{}-{}", file.name, file.version);
            let entries = archive
                .entries()
                .map_err(|e| format!("the source distribution is not a gzipped tar: {e}"))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("the source distribution: {e}"))?;
                let path = entry
                    .path()
                    .map_err(|e| format!("a path of the source distribution: {e}"))?
                    .into_owned();
                if path == std::path::Path::new(&top).join("PKG-INFO") {
                    return Ok(metadata(&read_limited(entry)?));
                }
            }
            Err(format!("the source distribution has no {top}/PKG-INFO"))
        }
    }
}

/// A file of the index, as a server keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    /// The project, as its metadata names it.
    pub name: String,
    /// Its normalized name: where pip looks for it.
    pub project: String,
    pub version: String,
    pub filename: String,
    pub kind: Kind,
    /// In hexadecimal.
    pub sha256: String,
    #[serde(default)]
    pub requires_python: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    pub size: u64,
    /// The token that uploaded it.
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A file `twine upload` sent, with the fields of its form, or why it is refused.
pub fn accept(
    fields: &BTreeMap<String, String>,
    filename: &str,
    bytes: &[u8],
    by: &str,
    at: u64,
) -> Result<Stored, String> {
    if fields.get(":action").map(String::as_str) != Some("file_upload") {
        return Err("the form is not a file upload (:action=file_upload)".into());
    }
    let file = file_name(filename).ok_or_else(|| {
        format!("`{filename}` is not the name of a wheel (.whl) or a source distribution (.tar.gz)")
    })?;
    if bytes.len() > MAX_FILE {
        return Err(format!("the file is larger than {MAX_FILE} bytes"));
    }
    let meta = inspect(&file, bytes)?;
    let named = fields.get("name").map(String::as_str).unwrap_or("");
    let versioned = fields.get("version").map(String::as_str).unwrap_or("");
    for (what, value) in [("the form", named), ("its metadata", meta.name.as_str())] {
        if normalize(value) != normalize(&file.name) {
            return Err(format!(
                "{filename} is a file of {}, and {what} says {value}",
                file.name
            ));
        }
    }
    for (what, value) in [
        ("the form", versioned),
        ("its metadata", meta.version.as_str()),
    ] {
        if value != file.version {
            return Err(format!(
                "{filename} is version {}, and {what} says {value}",
                file.version
            ));
        }
    }
    let sha256 = hex_sha256(bytes);
    if let Some(claimed) = fields.get("sha256_digest").filter(|d| !d.is_empty())
        && !claimed.eq_ignore_ascii_case(&sha256)
    {
        return Err(format!(
            "the file is {sha256}, not the {claimed} it was sent with"
        ));
    }
    Ok(Stored {
        project: normalize(&meta.name),
        name: meta.name,
        version: file.version,
        filename: filename.to_owned(),
        kind: file.kind,
        sha256,
        requires_python: meta.requires_python,
        summary: meta.summary,
        size: bytes.len() as u64,
        by: by.to_owned(),
        at,
    })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The page of the index that lists the projects.
pub fn index_page<'a>(projects: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::from(
        "<!DOCTYPE html>\n<html><head><meta name=\"pypi:repository-version\" content=\"1.0\"><title>Simple index</title></head><body>\n",
    );
    for p in projects {
        let p = escape(p);
        out.push_str(&format!("<a href=\"{p}/\">{p}</a><br>\n"));
    }
    out.push_str("</body></html>\n");
    out
}

/// The page of a project: a link to each file, from `/simple/PROJECT/` to `/files/`.
pub fn project_page<'a>(project: &str, files: impl Iterator<Item = &'a Stored>) -> String {
    let project = escape(project);
    let mut out = format!(
        "<!DOCTYPE html>\n<html><head><meta name=\"pypi:repository-version\" content=\"1.0\"><title>Links for {project}</title></head><body>\n<h1>Links for {project}</h1>\n"
    );
    for f in files {
        let requires = f
            .requires_python
            .as_deref()
            .map(|r| format!(" data-requires-python=\"{}\"", escape(r)))
            .unwrap_or_default();
        let name = escape(&f.filename);
        out.push_str(&format!(
            "<a href=\"../../files/{name}#sha256={}\"{requires}>{name}</a><br>\n",
            f.sha256
        ));
    }
    out.push_str("</body></html>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn wheel(name: &str, version: &str, meta: &str) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default();
        z.start_file(format!("{name}/__init__.py"), options)
            .unwrap();
        z.write_all(b"def greet(): return 'hi'\n").unwrap();
        z.start_file(format!("{name}-{version}.dist-info/METADATA"), options)
            .unwrap();
        z.write_all(meta.as_bytes()).unwrap();
        z.finish().unwrap();
        out.into_inner()
    }

    fn sdist(top: &str, meta: &str) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(meta.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, format!("{top}/PKG-INFO"), meta.as_bytes())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn form(name: &str, version: &str, sha: Option<&str>) -> BTreeMap<String, String> {
        let mut f = BTreeMap::new();
        f.insert(":action".into(), "file_upload".into());
        f.insert("name".into(), name.into());
        f.insert("version".into(), version.into());
        if let Some(s) = sha {
            f.insert("sha256_digest".into(), s.into());
        }
        f
    }

    #[test]
    fn names_versions_and_files() {
        assert_eq!(normalize("Runix_Hello.World"), "runix-hello-world");
        assert_eq!(normalize("a--__b"), "a-b");
        assert!(
            valid_name("runix-hello")
                && valid_name("A.b_c")
                && !valid_name("-x")
                && !valid_name("x y")
        );
        assert!(valid_version("1.0.0") && valid_version("2.0rc1") && valid_version("1!2.0+local"));
        assert!(!valid_version("v1") && !valid_version(""));
        assert_eq!(
            file_name("runix_hello-1.0.0-py3-none-any.whl"),
            Some(FileName {
                name: "runix_hello".into(),
                version: "1.0.0".into(),
                kind: Kind::Wheel
            })
        );
        assert_eq!(
            file_name("runix_hello-1.0.0.tar.gz"),
            Some(FileName {
                name: "runix_hello".into(),
                version: "1.0.0".into(),
                kind: Kind::Sdist
            })
        );
        for bad in [
            "x.zip",
            "a/b-1.0.tar.gz",
            "x-1.0-py3.whl",
            ".x-1.0.tar.gz",
            "x-v1.tar.gz",
        ] {
            assert_eq!(file_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_upload_is_its_project_and_version() {
        let meta = "Metadata-Version: 2.1\nName: runix-hello\nVersion: 1.0.0\nRequires-Python: >=3.8\nSummary: Says hello\n\nlong text: Name: other\n";
        let whl = wheel("runix_hello", "1.0.0", meta);
        let sha = hex_sha256(&whl);
        let s = accept(
            &form("runix-hello", "1.0.0", Some(&sha)),
            "runix_hello-1.0.0-py3-none-any.whl",
            &whl,
            "ci",
            7,
        )
        .unwrap();
        assert_eq!(
            (s.project.as_str(), s.name.as_str(), s.kind),
            ("runix-hello", "runix-hello", Kind::Wheel)
        );
        assert_eq!(s.requires_python.as_deref(), Some(">=3.8"));
        assert_eq!(s.summary.as_deref(), Some("Says hello"));
        let page = project_page("runix-hello", [&s].into_iter());
        assert!(page.contains(&format!(
            "<a href=\"../../files/runix_hello-1.0.0-py3-none-any.whl#sha256={sha}\" data-requires-python=\"&gt;=3.8\">"
        )), "{page}");
        assert!(index_page(["runix-hello"].into_iter()).contains("<a href=\"runix-hello/\">"));

        let tgz = sdist("runix_hello-1.0.0", meta);
        let s = accept(
            &form("runix_hello", "1.0.0", None),
            "runix_hello-1.0.0.tar.gz",
            &tgz,
            "ci",
            7,
        )
        .unwrap();
        assert_eq!(s.kind, Kind::Sdist);

        // Refused: a wrong digest, another version inside, another name in the form,
        // a wheel without its metadata, not a form of upload.
        let wrong = accept(
            &form("runix-hello", "1.0.0", Some(&"0".repeat(64))),
            "runix_hello-1.0.0-py3-none-any.whl",
            &whl,
            "ci",
            7,
        );
        assert!(wrong.unwrap_err().contains("it was sent with"));
        let other = wheel(
            "runix_hello",
            "1.0.0",
            "Name: runix-hello\nVersion: 2.0.0\n",
        );
        assert!(
            accept(
                &form("runix-hello", "1.0.0", None),
                "runix_hello-1.0.0-py3-none-any.whl",
                &other,
                "ci",
                7
            )
            .unwrap_err()
            .contains("its metadata says 2.0.0")
        );
        assert!(
            accept(
                &form("other", "1.0.0", None),
                "runix_hello-1.0.0-py3-none-any.whl",
                &whl,
                "ci",
                7
            )
            .unwrap_err()
            .contains("the form says other")
        );
        let bare = wheel("runix_hello", "9.9.9", meta);
        assert!(
            accept(
                &form("runix-hello", "1.0.0", None),
                "runix_hello-1.0.0-py3-none-any.whl",
                &bare,
                "ci",
                7
            )
            .unwrap_err()
            .contains("has no runix_hello-1.0.0.dist-info/METADATA")
        );
        let mut not_upload = form("runix-hello", "1.0.0", None);
        not_upload.insert(":action".into(), "remove".into());
        assert!(
            accept(
                &not_upload,
                "runix_hello-1.0.0-py3-none-any.whl",
                &whl,
                "ci",
                7
            )
            .is_err()
        );
    }
}
