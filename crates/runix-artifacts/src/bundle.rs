//! Artifacts as one archive, ZIP or TAR.GZ (spec §8: download in bulk): each file at
//! `JOB/ARTIFACT/PATH`, and a `SHA256SUMS` beside them, as `sha256sum --check` reads it,
//! written as a stream (never held whole in memory); and an archive checked against its
//! `SHA256SUMS`, file by file, once downloaded.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use std::collections::BTreeMap;

use crate::Hash;

/// The manifest at the root of an archive.
pub const SUMS: &str = "SHA256SUMS";

/// A file of an archive: where it goes in it, where its content is, and what it is.
pub struct Member {
    pub name: String,
    pub local: PathBuf,
    pub sha256: String,
    pub size: u64,
    /// Its other hashes, by name: listed too when every file has them.
    pub hashes: BTreeMap<String, String>,
}

/// `SHA256SUMS` of `members`.
pub fn sums(members: &[Member]) -> String {
    members
        .iter()
        .map(|m| format!("{}  {}\n", m.sha256, m.name))
        .collect()
}

/// The manifests of an archive: `SHA256SUMS`, then one for each other hash every file
/// has (`SHA512SUMS`, `SHA3-256SUMS`, `B3SUMS`).
fn manifests(members: &[Member]) -> Vec<(&'static str, String)> {
    let mut out = vec![(SUMS, sums(members))];
    for hash in Hash::ALL {
        let listed: Option<String> = members
            .iter()
            .map(|m| {
                m.hashes
                    .get(hash.name())
                    .map(|value| format!("{value}  {}\n", m.name))
            })
            .collect();
        if let Some(text) = listed.filter(|_| !members.is_empty()) {
            out.push((hash.sums(), text));
        }
    }
    out
}

/// `members` as a ZIP (deflated), written to `out` as a stream.
pub fn write_zip<W: Write>(members: &[Member], out: W) -> std::io::Result<()> {
    let mut zip = zip::ZipWriter::new_stream(out);
    for m in members {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644)
            .large_file(m.size >= u64::from(u32::MAX));
        zip.start_file(m.name.as_str(), options)?;
        std::io::copy(&mut std::fs::File::open(&m.local)?, &mut zip)?;
    }
    for (name, text) in manifests(members) {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(text.as_bytes())?;
    }
    zip.finish()?.into_inner().flush()
}

/// `members` as a TAR.GZ, written to `out` as a stream.
pub fn write_tar_gz<W: Write>(members: &[Member], out: W) -> std::io::Result<()> {
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    let add = |tar: &mut tar::Builder<_>, name: &str, size: u64, from: &mut dyn Read| {
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, from)
    };
    for m in members {
        add(
            &mut tar,
            &m.name,
            m.size,
            &mut std::fs::File::open(&m.local)?,
        )?;
    }
    for (name, text) in manifests(members) {
        add(&mut tar, name, text.len() as u64, &mut text.as_bytes())?;
    }
    tar.into_inner()?.finish()?.flush()
}

/// What a checked archive holds, and the hashes it was checked against beside the
/// SHA-256.
#[derive(Debug, PartialEq, Eq)]
pub struct Checked {
    pub files: usize,
    pub bytes: u64,
    pub hashes: Vec<Hash>,
}

/// The files `sums` lists are those found, each with the value it says.
fn compare(
    manifest: &str,
    label: &str,
    sums: Option<&str>,
    found: &[(String, String)],
) -> Result<(), String> {
    let sums = sums.ok_or(format!("no {manifest} in the archive"))?;
    let mut wanted: BTreeMap<&str, &str> = sums
        .lines()
        .filter_map(|l| l.split_once("  "))
        .map(|(value, name)| (name, value))
        .collect();
    for (name, value) in found {
        match wanted.remove(name.as_str()) {
            Some(w) if w == value => {}
            Some(w) => {
                return Err(format!(
                    "{name}: its {label} is {}, not {} as {manifest} says",
                    &value[..value.len().min(12)],
                    &w[..w.len().min(12)]
                ));
            }
            None => return Err(format!("{name} is not in {manifest}")),
        }
    }
    if let Some(name) = wanted.keys().next() {
        return Err(format!("{name}, in {manifest}, is not in the archive"));
    }
    Ok(())
}

/// A file of an archive as read: its name, SHA-256, size and other hashes.
type Found = (String, String, u64, BTreeMap<String, String>);

fn compare_all(manifests: &BTreeMap<String, String>, found: &[Found]) -> Result<Checked, String> {
    let of = |pick: &dyn Fn(&Found) -> String| -> Vec<(String, String)> {
        found.iter().map(|f| (f.0.clone(), pick(f))).collect()
    };
    compare(
        SUMS,
        "SHA-256",
        manifests.get(SUMS).map(String::as_str),
        &of(&|f| f.1.clone()),
    )?;
    let mut hashes = Vec::new();
    for hash in Hash::ALL {
        if let Some(text) = manifests.get(hash.sums()) {
            compare(
                hash.sums(),
                hash.label(),
                Some(text),
                &of(&|f| f.3.get(hash.name()).cloned().unwrap_or_default()),
            )?;
            hashes.push(hash);
        }
    }
    Ok(Checked {
        files: found.len(),
        bytes: found.iter().map(|f| f.2).sum(),
        hashes,
    })
}

fn is_manifest(name: &str) -> bool {
    name == SUMS || Hash::ALL.iter().any(|h| h.sums() == name)
}

/// Checks every file of the archive at `path` (ZIP, or else TAR.GZ) against its
/// `SHA256SUMS`, and against `SHA512SUMS`, `SHA3-256SUMS` and `B3SUMS` when it holds
/// them: none missing, none more, each with the hash they say.
pub fn check(path: &Path) -> Result<Checked, String> {
    let mut head = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let open = || std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()));
    let (mut manifests, mut found) = (BTreeMap::new(), Vec::new());
    let mut take = |name: String, from: &mut dyn Read| -> Result<(), String> {
        if is_manifest(&name) {
            let mut text = String::new();
            from.read_to_string(&mut text)
                .map_err(|e| format!("{name}: {e}"))?;
            manifests.insert(name, text);
        } else {
            let (sha, size, others) =
                crate::digests(from, &Hash::ALL).map_err(|e| format!("{name}: {e}"))?;
            found.push((name, sha, size, others));
        }
        Ok(())
    };
    if head == *b"PK" {
        let mut zip = zip::ZipArchive::new(open()?).map_err(|e| e.to_string())?;
        for i in 0..zip.len() {
            let mut file = zip.by_index(i).map_err(|e| e.to_string())?;
            let name = file.name().map_err(|e| e.to_string())?.into_owned();
            take(name, &mut file)?;
        }
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(open()?));
        for entry in tar.entries().map_err(|e| e.to_string())? {
            let mut entry = entry.map_err(|e| e.to_string())?;
            let name = entry
                .path()
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned();
            take(name, &mut entry)?;
        }
    }
    compare_all(&manifests, &found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("runix-bundle-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn members(d: &Path) -> Vec<Member> {
        [
            ("build/dist/app", "binary\n"),
            ("test/report/junit.xml", "<testsuite/>"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (name, text))| {
            let local = d.join(format!("f{i}"));
            std::fs::write(&local, text).unwrap();
            let (sha256, size, hashes) =
                crate::digests(&mut text.as_bytes(), &[Hash::Sha512, Hash::Blake3]).unwrap();
            Member {
                name: (*name).into(),
                sha256,
                size,
                local,
                hashes,
            }
        })
        .collect()
    }

    #[test]
    fn both_formats_hold_the_files_and_their_sums() {
        let d = dir("formats");
        let mut m = members(&d);
        for (file, zip) in [("a.zip", true), ("a.tar.gz", false)] {
            let out = std::fs::File::create(d.join(file)).unwrap();
            if zip {
                write_zip(&m, out).unwrap();
            } else {
                write_tar_gz(&m, out).unwrap();
            }
            assert_eq!(
                check(&d.join(file)).unwrap(),
                Checked {
                    files: 2,
                    bytes: 19,
                    hashes: vec![Hash::Sha512, Hash::Blake3]
                }
            );
        }
        // A hash one file lacks is not listed: SHA256SUMS still is.
        m[1].hashes.remove("blake3");
        let manifests: Vec<&str> = manifests(&m).into_iter().map(|(n, _)| n).collect();
        assert_eq!(manifests, ["SHA256SUMS", "SHA512SUMS"]);
        assert_eq!(super::manifests(&[]).len(), 1);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_file_changed_missing_or_unlisted_is_said() {
        let found = |name: &str, sha: &str| (name.to_owned(), sha.to_owned());
        let sums = format!("{}  a\n{}  b\n", "1".repeat(64), "2".repeat(64));
        let check = |found: &[(String, String)]| compare(SUMS, "SHA-256", Some(&sums), found);
        assert!(check(&[found("a", &"1".repeat(64)), found("b", &"2".repeat(64))]).is_ok());
        let e = check(&[found("a", &"3".repeat(64)), found("b", &"2".repeat(64))]).unwrap_err();
        assert!(e.starts_with("a: its SHA-256 is 333333333333"), "{e}");
        let e = check(&[found("a", &"1".repeat(64))]).unwrap_err();
        assert_eq!(e, "b, in SHA256SUMS, is not in the archive");
        let e = check(&[
            found("a", &"1".repeat(64)),
            found("b", &"2".repeat(64)),
            found("c", "x"),
        ])
        .unwrap_err();
        assert_eq!(e, "c is not in SHA256SUMS");
        assert_eq!(
            compare(SUMS, "SHA-256", None, &[]).unwrap_err(),
            "no SHA256SUMS in the archive"
        );
        // Another hash, as its own manifest says.
        let mut manifests = BTreeMap::new();
        manifests.insert(SUMS.to_owned(), "aa  f\n".to_owned());
        manifests.insert("B3SUMS".to_owned(), "bb  f\n".to_owned());
        let mut others = BTreeMap::new();
        others.insert("blake3".to_owned(), "cc".to_owned());
        let e = compare_all(&manifests, &[("f".into(), "aa".into(), 1, others)]).unwrap_err();
        assert_eq!(e, "f: its BLAKE3 is cc, not bb as B3SUMS says");
    }
}
