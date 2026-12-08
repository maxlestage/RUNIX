//! Artifacts as one archive, ZIP or TAR.GZ (spec §8: download in bulk): each file at
//! `JOB/ARTIFACT/PATH`, and a `SHA256SUMS` beside them, as `sha256sum --check` reads it,
//! written as a stream (never held whole in memory); and an archive checked against its
//! `SHA256SUMS`, file by file, once downloaded.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The manifest at the root of an archive.
pub const SUMS: &str = "SHA256SUMS";

/// A file of an archive: where it goes in it, where its content is, and what it is.
pub struct Member {
    pub name: String,
    pub local: PathBuf,
    pub sha256: String,
    pub size: u64,
}

/// `SHA256SUMS` of `members`.
pub fn sums(members: &[Member]) -> String {
    members
        .iter()
        .map(|m| format!("{}  {}\n", m.sha256, m.name))
        .collect()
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
    zip.start_file(SUMS, zip::write::SimpleFileOptions::default())?;
    zip.write_all(sums(members).as_bytes())?;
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
    let text = sums(members);
    add(&mut tar, SUMS, text.len() as u64, &mut text.as_bytes())?;
    tar.into_inner()?.finish()?.flush()
}

/// What a checked archive holds.
#[derive(Debug, PartialEq, Eq)]
pub struct Checked {
    pub files: usize,
    pub bytes: u64,
}

fn digest(from: &mut dyn Read) -> std::io::Result<(String, u64)> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0;
    loop {
        match from.read(&mut buffer)? {
            0 => break,
            n => {
                hash.update(&buffer[..n]);
                size += n as u64;
            }
        }
    }
    Ok((crate::hex(&hash.finalize()), size))
}

fn compare(sums: Option<String>, found: Vec<(String, String, u64)>) -> Result<Checked, String> {
    let sums = sums.ok_or(format!("no {SUMS} in the archive"))?;
    let mut wanted: std::collections::BTreeMap<String, String> = sums
        .lines()
        .filter_map(|l| l.split_once("  "))
        .map(|(sha, name)| (name.to_owned(), sha.to_owned()))
        .collect();
    let mut bytes = 0;
    for (name, sha, size) in &found {
        match wanted.remove(name) {
            Some(w) if w == *sha => bytes += size,
            Some(w) => {
                return Err(format!(
                    "{name}: its SHA-256 is {}, not {} as {SUMS} says",
                    &sha[..12],
                    &w[..w.len().min(12)]
                ));
            }
            None => return Err(format!("{name} is not in {SUMS}")),
        }
    }
    if let Some(name) = wanted.keys().next() {
        return Err(format!("{name}, in {SUMS}, is not in the archive"));
    }
    Ok(Checked {
        files: found.len(),
        bytes,
    })
}

/// Checks every file of the archive at `path` (ZIP, or else TAR.GZ) against its
/// `SHA256SUMS`: none missing, none more, each of the SHA-256 it says.
pub fn check(path: &Path) -> Result<Checked, String> {
    let mut head = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let open = || std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()));
    let (mut sums, mut found) = (None, Vec::new());
    if head == *b"PK" {
        let mut zip = zip::ZipArchive::new(open()?).map_err(|e| e.to_string())?;
        for i in 0..zip.len() {
            let mut file = zip.by_index(i).map_err(|e| e.to_string())?;
            let name = file.name().map_err(|e| e.to_string())?.into_owned();
            if name == SUMS {
                let mut text = String::new();
                file.read_to_string(&mut text).map_err(|e| e.to_string())?;
                sums = Some(text);
            } else {
                let (sha, size) = digest(&mut file).map_err(|e| format!("{name}: {e}"))?;
                found.push((name, sha, size));
            }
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
            if name == SUMS {
                let mut text = String::new();
                entry.read_to_string(&mut text).map_err(|e| e.to_string())?;
                sums = Some(text);
            } else {
                let (sha, size) = digest(&mut entry).map_err(|e| format!("{name}: {e}"))?;
                found.push((name, sha, size));
            }
        }
    }
    compare(sums, found)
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
            Member {
                name: (*name).into(),
                sha256: crate::sha256_of(&local).unwrap(),
                size: text.len() as u64,
                local,
            }
        })
        .collect()
    }

    #[test]
    fn both_formats_hold_the_files_and_their_sums() {
        let d = dir("formats");
        let m = members(&d);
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
                    bytes: 19
                }
            );
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_file_changed_missing_or_unlisted_is_said() {
        let found = |name: &str, sha: &str| (name.to_owned(), sha.to_owned(), 1);
        let sums = Some(format!("{}  a\n{}  b\n", "1".repeat(64), "2".repeat(64)));
        assert!(
            compare(
                sums.clone(),
                vec![found("a", &"1".repeat(64)), found("b", &"2".repeat(64))]
            )
            .is_ok()
        );
        let e = compare(
            sums.clone(),
            vec![found("a", &"3".repeat(64)), found("b", &"2".repeat(64))],
        )
        .unwrap_err();
        assert!(e.starts_with("a: its SHA-256 is 333333333333"), "{e}");
        let e = compare(sums.clone(), vec![found("a", &"1".repeat(64))]).unwrap_err();
        assert_eq!(e, "b, in SHA256SUMS, is not in the archive");
        let e = compare(
            sums,
            vec![
                found("a", &"1".repeat(64)),
                found("b", &"2".repeat(64)),
                found("c", "x"),
            ],
        )
        .unwrap_err();
        assert_eq!(e, "c is not in SHA256SUMS");
        assert_eq!(
            compare(None, Vec::new()).unwrap_err(),
            "no SHA256SUMS in the archive"
        );
    }
}
