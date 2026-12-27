//! A package whose archive unpacks to far more than it weighs: read, or refused, without
//! the memory it asks for.
#![cfg(target_os = "linux")]

use std::io::Read;

use base64::Engine;
use runix_registry::{cargo, npm, pypi};
use serde_json::json;
use tar::EntryType::{self, GNULongName, Regular, XHeader};

/// The most memory this program has held, in MB.
fn most_memory() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"));
    let kb = line.unwrap().trim().trim_end_matches(" kB");
    kb.parse::<u64>().unwrap() / 1024
}

/// A tar.gz of these entries: a name, what kind of entry it is, and what it holds, then
/// that many zeros.
fn targz(entries: &[(&str, EntryType, &[u8], u64)]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut out = tar::Builder::new(gz);
    for (path, kind, content, zeros) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(*kind);
        header.set_path(path).unwrap();
        header.set_size(content.len() as u64 + zeros);
        header.set_mode(0o644);
        header.set_cksum();
        out.append(&header, content.chain(std::io::repeat(0).take(*zeros)))
            .unwrap();
    }
    out.into_inner().unwrap().finish().unwrap()
}

fn npm_publish(tarball: &[u8]) -> Result<(), String> {
    let data = base64::engine::general_purpose::STANDARD.encode(tarball);
    let document = json!({
        "name": "bomb",
        "versions": { "1.0.0": { "name": "bomb", "version": "1.0.0" } },
        "dist-tags": { "latest": "1.0.0" },
        "_attachments": { "bomb-1.0.0.tgz": { "data": data } },
    });
    npm::accept("bomb", document.to_string().as_bytes()).map(|_| ())
}

fn cargo_publish(file: &[u8]) -> Result<(), String> {
    let meta = json!({ "name": "bomb", "vers": "1.0.0", "deps": [], "features": {} }).to_string();
    let mut body = (meta.len() as u32).to_le_bytes().to_vec();
    body.extend(meta.bytes());
    body.extend((file.len() as u32).to_le_bytes());
    body.extend(file);
    let (meta, file) = cargo::split(&body)?;
    cargo::entry(&meta, file).map(|_| ())
}

fn pypi_upload(file: &[u8]) -> Result<(), String> {
    let name = pypi::file_name("bomb-1.0.0.tar.gz").unwrap();
    pypi::inspect(&name, file).map(|_| ())
}

#[test]
fn an_archive_that_unpacks_to_much_takes_no_memory() {
    const BIG: u64 = 100 << 20;
    let manifest: &[u8] = br#"{"name":"bomb","version":"1.0.0"}"#;
    let before = most_memory();
    let held = |what: &str| {
        let held = most_memory() - before;
        assert!(held < 64, "{what}: {held} MB held");
    };

    // Large files: read through, and what is asked for is found.
    let large = targz(&[
        ("package/data", Regular, b"", BIG),
        ("package/package.json", Regular, manifest, 0),
    ]);
    assert!(large.len() < 4 << 20);
    npm_publish(&large).unwrap();
    held("a large file");
    // A manifest of that size is not one.
    let e = npm_publish(&targz(&[("package/package.json", Regular, manifest, BIG)])).unwrap_err();
    assert!(e.contains("package.json"), "{e}");
    held("a large manifest");
    // More than is unpacked at all.
    let too_much = targz(&[
        ("package/data", Regular, b"", 6 * BIG),
        ("package/package.json", Regular, manifest, 0),
    ]);
    let e = npm_publish(&too_much).unwrap_err();
    assert!(e.contains("more than 512 MiB"), "{e}");

    // The name of a file, as long.
    for kind in [GNULongName, XHeader] {
        let of = |path, content| targz(&[("n", kind, b"a", BIG), (path, Regular, content, 0)]);
        npm_publish(&of("package/package.json", manifest)).unwrap_err();
        held("a long name, npm");
        cargo_publish(&of("bomb-1.0.0/Cargo.toml", b"")).unwrap_err();
        held("a long name, cargo");
        pypi_upload(&of("bomb-1.0.0/PKG-INFO", b"Name: bomb\n")).unwrap_err();
        held("a long name, pypi");
    }
}

#[test]
fn a_file_of_a_long_name_is_found() {
    // Beyond the 100 characters of a header, as GNU tar and as PAX write it.
    let long = format!("bomb-1.0.0/src/{}.rs", "a".repeat(150));
    let record = format!(" path={long}\n");
    let pax = format!("{}{record}", record.len() + 3);
    for (kind, name) in [(GNULongName, format!("{long}\0")), (XHeader, pax)] {
        let file = targz(&[
            ("n", kind, name.as_bytes(), 0),
            ("elsewhere", Regular, b"", 0),
            ("bomb-1.0.0/Cargo.toml", Regular, b"", 0),
        ]);
        cargo_publish(&file).unwrap();
        // Its name is the one that counts.
        let file = targz(&[
            (
                "n",
                kind,
                name.replace("bomb-1.0.0/", "bomb-2.0.0/").as_bytes(),
                0,
            ),
            ("bomb-1.0.0/lib.rs", Regular, b"", 0),
            ("bomb-1.0.0/Cargo.toml", Regular, b"", 0),
        ]);
        let e = cargo_publish(&file).unwrap_err();
        assert!(e.contains("bomb-2.0.0/src/"), "{e}");
    }
}
