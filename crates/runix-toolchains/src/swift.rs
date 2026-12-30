//! Swift on Linux, from swift.org. Its archives have no published SHA-256, but a signature
//! (OpenPGP) of the project: it is checked with the keys its releases are signed with,
//! kept here (`swift.asc`, those of <https://www.swift.org/keys/>), not with one that the
//! site would give along with the archive.
//!
//! Two archives for every Linux with a glibc: that made for Red Hat 9, the oldest system of
//! those Swift is built for, whose programs run on the newer ones too; and that made for
//! Ubuntu 26.04 where `libxml2` is of the new kind (`libxml2.so.16`), which the first one
//! does not take.

use base64::Engine as _;
use rsa::{BoxedUint, Pkcs1v15Sign, PublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256, Sha512};

use std::path::Path;

use crate::{Holds, Platform, Release, System, get_text, matches, numbers};

/// The public keys of the releases: 5.x and 6.x.
const KEYS: &str = include_str!("swift.asc");

const INDEX: &str = "https://www.swift.org/api/v1/install/releases.json";
const SITE: &str = "https://download.swift.org";

/// Whether this Linux has the new `libxml2` and not the one before; one that has neither,
/// whether it is the new one that its packages give.
pub(crate) fn newer(root: &Path) -> bool {
    let has = |name: &str| {
        let folders = [
            "usr/lib/x86_64-linux-gnu",
            "usr/lib/aarch64-linux-gnu",
            "usr/lib64",
            "usr/lib",
        ];
        (folders.iter()).any(|folder| root.join(folder).join(name).exists())
    };
    if has("libxml2.so.2") {
        return false;
    }
    let system = std::fs::read_to_string(root.join("etc/os-release")).unwrap_or_default();
    let said = |key: &str| {
        let line = system.lines().find_map(|l| l.strip_prefix(key));
        line.map(|v| v.trim_matches('"')).unwrap_or_default()
    };
    has("libxml2.so.16") || said("ID=") == "ubuntu" && numbers(said("VERSION_ID=")) >= vec![26]
}

/// What to say on a system whose Swift is not installed so.
pub(crate) fn elsewhere(os: &str) -> Option<&'static str> {
    match os {
        "macos" => Some(
            "on a Mac, Swift comes with Xcode (or its command line tools): the steps have it without `toolchains:`",
        ),
        "windows" => Some(
            "on Windows, Swift is an installer of the machine: install it there, or give the job to a Linux machine",
        ),
        _ => None,
    }
}

pub(crate) fn address(version: &str, platform: Platform) -> Result<String, String> {
    if platform.system() != System::Linux {
        return Err(format!("no Swift installed by RUNIX for {}", platform.name));
    }
    let system = if platform.is_newer() {
        "ubuntu26.04"
    } else {
        "ubi9"
    };
    let on = format!("{system}{}", if platform.arm() { "-aarch64" } else { "" });
    let folder = on.replace('.', "");
    Ok(format!(
        "{SITE}/swift-{version}-release/{folder}/swift-{version}-RELEASE/swift-{version}-RELEASE-{on}.tar.gz"
    ))
}

pub(crate) fn resolve(wanted: &str, platform: Platform) -> Result<Option<Release>, String> {
    #[derive(Deserialize)]
    struct Listed {
        name: String,
        platforms: Vec<On>,
    }
    #[derive(Deserialize)]
    struct On {
        name: String,
        #[serde(default)]
        archs: Vec<String>,
    }
    if platform.system() != System::Linux {
        return Ok(None);
    }
    let index: Vec<Listed> =
        serde_json::from_str(&get_text(INDEX)?).map_err(|e| format!("{INDEX}: {e}"))?;
    let mut found: Vec<&Listed> = index.iter().filter(|r| matches(&r.name, wanted)).collect();
    if found.is_empty() {
        return Err(format!("Swift has no release {wanted}"));
    }
    let arch = if platform.arm() { "aarch64" } else { "x86_64" };
    // As the index names it.
    let built_on = if platform.is_newer() {
        "Ubuntu 26.04"
    } else {
        "Red Hat Universal Base Image 9"
    };
    found.retain(|r| {
        let mut on = r.platforms.iter();
        on.any(|p| p.name == built_on && p.archs.iter().any(|a| a == arch))
    });
    let Some(release) = found.into_iter().max_by_key(|r| numbers(&r.name)) else {
        if platform.is_newer() {
            return Ok(None);
        }
        return Err(format!(
            "Swift {wanted} was not built for Red Hat 9, whose archive RUNIX installs: 5.9 and later were"
        ));
    };
    let url = address(&release.name, platform)?;
    Ok(Some(Release {
        version: release.name.clone(),
        sum: String::new(),
        signature: Some(get_text(&format!("{url}.sig"))?),
        url,
        holds: Holds::Folder,
        build: None,
    }))
}

/// The sums of a file, that what a signature adds after it is still to be given to.
#[derive(Clone)]
pub(crate) struct Sums {
    pub sha256: Sha256,
    pub sha512: Sha512,
}

/// Checks that the file whose sums are given is the one `signature` signs.
pub(crate) fn check(signature: &str, sums: &Sums) -> Result<(), String> {
    check_with(KEYS, signature, sums)
}

fn check_with(keys: &str, signature: &str, sums: &Sums) -> Result<(), String> {
    let wrong = || "its signature cannot be read".to_owned();
    let bytes = unarmored(signature).ok_or_else(wrong)?;
    let body = packets(&bytes)
        .into_iter()
        .find(|(tag, _)| *tag == 2)
        .ok_or_else(wrong)?
        .1;
    let signed = Signed::read(body).ok_or_else(wrong)?;
    // What is signed: the file, what the signature says of itself, and its length.
    let mut after = signed.said.to_vec();
    after.extend([4, 0xff]);
    after.extend((signed.said.len() as u32).to_be_bytes());
    let (scheme, digest) = match signed.hash {
        8 => {
            let of = sums.sha256.clone().chain_update(&after).finalize();
            (Pkcs1v15Sign::new::<Sha256>(), of.to_vec())
        }
        10 => {
            let of = sums.sha512.clone().chain_update(&after).finalize();
            (Pkcs1v15Sign::new::<Sha512>(), of.to_vec())
        }
        other => return Err(format!("its signature uses the hash {other} of OpenPGP")),
    };
    let known = keys.split_inclusive("-----END PGP PUBLIC KEY BLOCK-----");
    let known: Vec<PublicKey> = known
        .filter_map(unarmored)
        .flat_map(|k| public(&k))
        .collect();
    for key in &known {
        // A number that begins with zeros is written without them.
        let size = rsa::traits::PublicKeyParts::size(key);
        let mut number = vec![0; size.saturating_sub(signed.number.len())];
        number.extend(signed.number);
        if key.verify(scheme.clone(), &digest, &number).is_ok() {
            return Ok(());
        }
    }
    Err(
        "it is not signed by the keys of the releases of Swift that RUNIX knows (5.x and 6.x)"
            .into(),
    )
}

struct Signed<'a> {
    hash: u8,
    /// Its beginning, that is signed with the file.
    said: &'a [u8],
    number: &'a [u8],
}

impl Signed<'_> {
    /// A signature of a file (0), by RSA (1), of the version 4.
    fn read(body: &[u8]) -> Option<Signed<'_>> {
        let [4, 0, 1, hash, high, low, ..] = *body else {
            return None;
        };
        let said = body.get(..6 + usize::from(u16::from_be_bytes([high, low])))?;
        let rest = &body[said.len()..];
        let aside = usize::from(u16::from_be_bytes([*rest.first()?, *rest.get(1)?]));
        // Then the beginning of the digest, on two bytes.
        let (number, _) = number(rest.get(2 + aside + 2..)?)?;
        Some(Signed { hash, said, number })
    }
}

/// The RSA keys (version 4) among these packets.
fn public(bytes: &[u8]) -> Vec<PublicKey> {
    let of = packets(bytes).into_iter().filter(|(tag, _)| *tag == 6);
    of.filter_map(|(_, body)| {
        if body.first() != Some(&4) || body.get(5) != Some(&1) {
            return None;
        }
        let (n, rest) = number(body.get(6..)?)?;
        let (e, _) = number(rest)?;
        PublicKey::new(
            BoxedUint::from_be_slice_vartime(n),
            BoxedUint::from_be_slice_vartime(e),
        )
        .ok()
    })
    .collect()
}

/// A number, after its length in bits; and what follows.
fn number(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let bits = u16::from_be_bytes([*bytes.first()?, *bytes.get(1)?]);
    bytes[2..].split_at_checked(usize::from(bits).div_ceil(8))
}

/// The packets of OpenPGP, by their kind; those that can be read before one that cannot.
fn packets(mut bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    while let Some((tag, body, rest)) = packet(bytes) {
        out.push((tag, body));
        bytes = rest;
    }
    out
}

fn packet(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (first, rest) = bytes.split_first()?;
    let (tag, wide) = match first {
        first if first & 0xc0 == 0xc0 => {
            let wide = match *rest.first()? {
                0..192 => 1,
                192..224 => 2,
                255 => 5,
                _ => return None,
            };
            (first & 0x3f, wide)
        }
        first if first & 0x80 != 0 => {
            let wide = match first & 3 {
                0 => 1,
                1 => 2,
                2 => 4,
                _ => return None,
            };
            ((first >> 2) & 0xf, wide)
        }
        _ => return None,
    };
    let (length, rest) = rest.split_at_checked(wide)?;
    let length = match length {
        // Those of the new format on two bytes and five.
        [a, b] if first & 0x40 != 0 => (usize::from(*a) - 192) * 256 + usize::from(*b) + 192,
        [255, long @ ..] if first & 0x40 != 0 => {
            long.iter().fold(0, |n, b| n << 8 | usize::from(*b))
        }
        plain => plain.iter().fold(0, |n, b| n << 8 | usize::from(*b)),
    };
    let (body, rest) = rest.split_at_checked(length)?;
    Some((tag, body, rest))
}

/// What a text of OpenPGP holds.
fn unarmored(text: &str) -> Option<Vec<u8>> {
    let mut lines = text.lines().map(str::trim);
    lines.find(|l| l.starts_with("-----BEGIN PGP "))?;
    let body: String = lines
        .by_ref()
        .skip_while(|l| !l.is_empty())
        .take_while(|l| !l.starts_with('=') && !l.starts_with("-----END "))
        .collect();
    base64::engine::general_purpose::STANDARD.decode(body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys are those the site of Swift publishes, by their fingerprints.
    #[test]
    fn the_keys_are_those_of_the_releases() {
        let keys = KEYS.split_inclusive("-----END PGP PUBLIC KEY BLOCK-----");
        let bytes: Vec<u8> = keys.filter_map(unarmored).flatten().collect();
        let prints: Vec<String> = (packets(&bytes).iter())
            .filter(|(tag, _)| *tag == 6)
            .map(|(_, body)| {
                let print = sha1::Sha1::new()
                    .chain_update([0x99])
                    .chain_update((body.len() as u16).to_be_bytes())
                    .chain_update(body)
                    .finalize();
                print.iter().map(|b| format!("{b:02X}")).collect()
            })
            .collect();
        assert_eq!(
            prints,
            [
                "A62AE125BBBFBB96A6E042EC925CC1CCED3D1561",
                "52BB7E3DE28A71BE22EC05FFEF80A866B47A981F"
            ]
        );
        assert_eq!(public(&bytes).len(), 2);
    }

    #[test]
    fn the_archive_is_that_of_the_libxml2_of_the_system() {
        let root = std::env::temp_dir().join(format!("runix-libxml2-{}", std::process::id()));
        let lib = root.join("usr/lib/x86_64-linux-gnu");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(root.join("etc")).unwrap();
        let system = |id: &str, version: &str| {
            let text = format!("NAME=\"X\"\nID={id}\nVERSION_ID=\"{version}\"\n");
            std::fs::write(root.join("etc/os-release"), text).unwrap();
        };
        assert!(!newer(&root));
        system("ubuntu", "24.04");
        assert!(!newer(&root));
        system("ubuntu", "26.04");
        assert!(newer(&root), "what its packages would give");
        system("debian", "13");
        assert!(!newer(&root));
        std::fs::write(lib.join("libxml2.so.16"), "").unwrap();
        assert!(newer(&root));
        std::fs::write(lib.join("libxml2.so.2"), "").unwrap();
        assert!(!newer(&root), "both: the one for every system");
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn of(text: &str) -> Sums {
        Sums {
            sha256: Sha256::new_with_prefix(text),
            sha512: Sha512::new_with_prefix(text),
        }
    }

    /// A file signed by GnuPG with a key made for this test.
    #[test]
    fn a_signature_is_that_of_its_file_and_of_its_key() {
        let (key, signature) = (
            include_str!("../tests/key.asc"),
            include_str!("../tests/file.sig"),
        );
        check_with(key, signature, &of("the archive\n")).unwrap();
        let e = check_with(key, signature, &of("another archive\n")).unwrap_err();
        assert!(e.contains("not signed by the keys"), "{e}");
        let e = check(signature, &of("the archive\n")).unwrap_err();
        assert!(e.contains("not signed by the keys"), "{e}");
        for wrong in ["", "-----BEGIN PGP SIGNATURE-----\n\niQ==\n", "<html>"] {
            let e = check(wrong, &of("the archive\n")).unwrap_err();
            assert!(e.contains("cannot be read"), "{e}");
        }
    }
}
