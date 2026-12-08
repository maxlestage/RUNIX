//! Files encrypted with AES-256-GCM, a chunk at a time so that an archive of any size
//! is never held whole in memory: a header (`RUNIXENC1` and 7 random bytes, the prefix
//! of every nonce), then each chunk of up to 1 MiB with its tag. The nonce of a chunk is
//! the prefix, its number and whether it is the last (the STREAM construction): a chunk
//! moved, removed, or the file cut short, and it no longer opens.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};

const MAGIC: &[u8; 9] = b"RUNIXENC1";
const CHUNK: usize = 1 << 20;
const TAG: usize = 16;
const AAD: &[u8] = b"runix-folders";

fn cipher(key: &str) -> Result<Aes256Gcm, String> {
    let key = key.trim();
    let bytes: Vec<u8> = (0..key.len())
        .step_by(2)
        .map(|i| {
            key.get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        })
        .collect::<Option<_>>()
        .filter(|b: &Vec<u8>| b.len() == 32)
        .ok_or("not a key of 32 bytes in hexadecimal")?;
    let raw: [u8; 32] = bytes.try_into().map_err(|_| "not a key of 32 bytes")?;
    let key: &Key<Aes256Gcm> = (&raw).into();
    Ok(Aes256Gcm::new(key))
}

fn nonce(prefix: &[u8; 7], counter: u32, last: bool) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..7].copy_from_slice(prefix);
    n[7..11].copy_from_slice(&counter.to_be_bytes());
    n[11] = u8::from(last);
    n
}

/// Reads as much of `buffer` as `from` has; how much.
fn fill(from: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut read = 0;
    while read < buffer.len() {
        match from.read(&mut buffer[read..])? {
            0 => break,
            n => read += n,
        }
    }
    Ok(read)
}

/// Encrypts the file `from` into `to` with `key` (64 hexadecimal digits).
pub fn encrypt(key: &str, from: &Path, to: &Path) -> Result<(), String> {
    let cipher = cipher(key)?;
    let mut prefix = [0u8; 7];
    getrandom::fill(&mut prefix).map_err(|e| e.to_string())?;
    let mut input = BufReader::new(File::open(from).map_err(|e| e.to_string())?);
    let mut output = BufWriter::new(File::create(to).map_err(|e| e.to_string())?);
    output
        .write_all(MAGIC)
        .and_then(|()| output.write_all(&prefix))
        .map_err(|e| e.to_string())?;
    let (mut current, mut next) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    let mut length = fill(&mut input, &mut current).map_err(|e| e.to_string())?;
    let mut counter: u32 = 0;
    loop {
        // The last chunk is the one nothing follows.
        let following = if length == CHUNK {
            fill(&mut input, &mut next).map_err(|e| e.to_string())?
        } else {
            0
        };
        let last = following == 0;
        let sealed = cipher
            .encrypt(
                &Nonce::from(nonce(&prefix, counter, last)),
                Payload {
                    msg: &current[..length],
                    aad: AAD,
                },
            )
            .map_err(|_| "encryption failed".to_owned())?;
        output.write_all(&sealed).map_err(|e| e.to_string())?;
        if last {
            break;
        }
        std::mem::swap(&mut current, &mut next);
        length = following;
        counter = counter.checked_add(1).ok_or("too large to encrypt")?;
    }
    output.flush().map_err(|e| e.to_string())
}

/// Decrypts the file `from` (made by [`encrypt`]) into `to`; an error, and nothing
/// left in `to`, if it was made with another key, altered or cut short.
pub fn decrypt(key: &str, from: &Path, to: &Path) -> Result<(), String> {
    let done = decrypt_into(key, from, to);
    if done.is_err() {
        let _ = std::fs::remove_file(to);
    }
    done
}

fn decrypt_into(key: &str, from: &Path, to: &Path) -> Result<(), String> {
    let cipher = cipher(key)?;
    let mut input = BufReader::new(File::open(from).map_err(|e| e.to_string())?);
    let mut header = [0u8; 16];
    if fill(&mut input, &mut header).map_err(|e| e.to_string())? != 16 || &header[..9] != MAGIC {
        return Err("not an encrypted archive of RUNIX".into());
    }
    let prefix: [u8; 7] = header[9..].try_into().expect("7 bytes");
    let mut output = BufWriter::new(File::create(to).map_err(|e| e.to_string())?);
    let (mut current, mut next) = (vec![0u8; CHUNK + TAG], vec![0u8; CHUNK + TAG]);
    let mut length = fill(&mut input, &mut current).map_err(|e| e.to_string())?;
    let mut counter: u32 = 0;
    loop {
        let following = if length == CHUNK + TAG {
            fill(&mut input, &mut next).map_err(|e| e.to_string())?
        } else {
            0
        };
        let last = following == 0;
        let clear = cipher
            .decrypt(
                &Nonce::from(nonce(&prefix, counter, last)),
                Payload {
                    msg: &current[..length],
                    aad: AAD,
                },
            )
            .map_err(|_| "it does not open with the key of its repository: altered, cut short, or of another repository".to_owned())?;
        output.write_all(&clear).map_err(|e| e.to_string())?;
        if last {
            break;
        }
        std::mem::swap(&mut current, &mut next);
        length = following;
        counter = counter.checked_add(1).ok_or("too large")?;
    }
    output.flush().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const OTHER: &str = "ff0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("runix-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn files_of_every_size_come_back_whole() {
        let d = dir("sizes");
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 12_345] {
            let (clear, sealed, back) = (d.join("clear"), d.join("sealed"), d.join("back"));
            std::fs::write(&clear, bytes(size)).unwrap();
            encrypt(KEY, &clear, &sealed).unwrap();
            let on_disk = std::fs::read(&sealed).unwrap();
            let chunks = size.div_ceil(CHUNK).max(1);
            assert_eq!(on_disk.len(), 16 + size + chunks * TAG, "{size}");
            if size > 64 {
                let start = &bytes(size)[..64];
                assert!(!on_disk.windows(64).any(|w| w == start));
            }
            decrypt(KEY, &sealed, &back).unwrap();
            assert_eq!(std::fs::read(&back).unwrap(), bytes(size), "{size}");
        }
        // Two encryptions of the same file differ.
        let clear = d.join("clear");
        encrypt(KEY, &clear, &d.join("a")).unwrap();
        encrypt(KEY, &clear, &d.join("b")).unwrap();
        assert_ne!(
            std::fs::read(d.join("a")).unwrap(),
            std::fs::read(d.join("b")).unwrap()
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn another_key_an_alteration_or_a_cut_never_opens() {
        let d = dir("refused");
        let (clear, sealed, back) = (d.join("clear"), d.join("sealed"), d.join("back"));
        std::fs::write(&clear, bytes(2 * CHUNK + 100)).unwrap();
        encrypt(KEY, &clear, &sealed).unwrap();
        let good = std::fs::read(&sealed).unwrap();
        assert!(decrypt(OTHER, &sealed, &back).is_err());
        assert!(!back.exists());
        // A byte changed.
        let mut altered = good.clone();
        altered[CHUNK + 40] ^= 1;
        std::fs::write(&sealed, &altered).unwrap();
        assert!(decrypt(KEY, &sealed, &back).is_err());
        // The last chunk removed: the one before is not marked last.
        std::fs::write(&sealed, &good[..16 + 2 * (CHUNK + TAG)]).unwrap();
        let e = decrypt(KEY, &sealed, &back).unwrap_err();
        assert!(e.contains("does not open"), "{e}");
        assert!(!back.exists());
        // Not one of ours.
        std::fs::write(&sealed, b"\x1f\x8b plain gzip").unwrap();
        assert_eq!(
            decrypt(KEY, &sealed, &back).unwrap_err(),
            "not an encrypted archive of RUNIX"
        );
        assert!(cipher("abc").is_err());
        let _ = std::fs::remove_dir_all(d);
    }
}
