//! Hashes of the files of the artifacts beside their SHA-256, as the policy of the
//! server asks (spec §8: more hashes, as the policy says): SHA-512, SHA3-256, BLAKE3.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::str::FromStr;

use sha2::{Digest, Sha256, Sha512};

/// A hash a file can be given beside its SHA-256.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hash {
    Sha512,
    Sha3_256,
    Blake3,
}

impl Hash {
    pub const ALL: [Hash; 3] = [Hash::Sha512, Hash::Sha3_256, Hash::Blake3];

    /// As it is named: in the policy, in `StoredFile::hashes`.
    pub fn name(self) -> &'static str {
        match self {
            Hash::Sha512 => "sha512",
            Hash::Sha3_256 => "sha3-256",
            Hash::Blake3 => "blake3",
        }
    }

    /// As a person reads it.
    pub fn label(self) -> &'static str {
        match self {
            Hash::Sha512 => "SHA-512",
            Hash::Sha3_256 => "SHA3-256",
            Hash::Blake3 => "BLAKE3",
        }
    }

    /// The file of an archive that lists them, as `sha512sum`, `sha3sum -a 256` and
    /// `b3sum` write it.
    pub fn sums(self) -> &'static str {
        match self {
            Hash::Sha512 => "SHA512SUMS",
            Hash::Sha3_256 => "SHA3-256SUMS",
            Hash::Blake3 => "B3SUMS",
        }
    }

    /// The header a download gives it in.
    pub fn header(self) -> &'static str {
        match self {
            Hash::Sha512 => "x-checksum-sha512",
            Hash::Sha3_256 => "x-checksum-sha3-256",
            Hash::Blake3 => "x-checksum-blake3",
        }
    }
}

impl FromStr for Hash {
    type Err = String;

    fn from_str(name: &str) -> Result<Hash, String> {
        Hash::ALL
            .into_iter()
            .find(|h| h.name().eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("{name}: a hash is {}", Hash::ALL.map(Hash::name).join(", ")))
    }
}

enum Hasher {
    Sha512(Box<Sha512>),
    Sha3_256(sha3::Sha3_256),
    Blake3(Box<blake3::Hasher>),
}

impl Hasher {
    fn new(hash: Hash) -> Hasher {
        match hash {
            Hash::Sha512 => Hasher::Sha512(Box::default()),
            Hash::Sha3_256 => Hasher::Sha3_256(sha3::Sha3_256::new()),
            Hash::Blake3 => Hasher::Blake3(Box::default()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Sha512(h) => h.update(bytes),
            Hasher::Sha3_256(h) => h.update(bytes),
            Hasher::Blake3(h) => {
                h.update(bytes);
            }
        }
    }

    fn end(self) -> String {
        match self {
            Hasher::Sha512(h) => crate::hex(&h.finalize()),
            Hasher::Sha3_256(h) => crate::hex(&h.finalize()),
            Hasher::Blake3(h) => h.finalize().to_hex().to_string(),
        }
    }
}

/// The SHA-256 of what `from` reads, its size, and its `hashes`, read once.
pub fn digests(
    from: &mut dyn Read,
    hashes: &[Hash],
) -> io::Result<(String, u64, BTreeMap<String, String>)> {
    let mut sha256 = Sha256::new();
    let mut others: Vec<(Hash, Hasher)> = hashes.iter().map(|&h| (h, Hasher::new(h))).collect();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0;
    loop {
        let n = from.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        sha256.update(&buffer[..n]);
        for (_, h) in &mut others {
            h.update(&buffer[..n]);
        }
        size += n as u64;
    }
    let others = others
        .into_iter()
        .map(|(hash, h)| (hash.name().to_owned(), h.end()))
        .collect();
    Ok((crate::hex(&sha256.finalize()), size, others))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hashes_of_abc_are_those_of_their_standards() {
        let (sha256, size, others) = digests(&mut &b"abc"[..], &Hash::ALL).unwrap();
        assert_eq!(size, 3);
        // FIPS 180-4, FIPS 202 and the BLAKE3 reference.
        assert_eq!(
            sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            others["sha512"],
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            others["sha3-256"],
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
        );
        assert_eq!(
            others["blake3"],
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        let (_, _, none) = digests(&mut &b"abc"[..], &[]).unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn a_hash_is_named() {
        assert_eq!("SHA512".parse::<Hash>(), Ok(Hash::Sha512));
        assert_eq!(" blake3".parse::<Hash>(), Ok(Hash::Blake3));
        assert_eq!(
            "md5".parse::<Hash>().unwrap_err(),
            "md5: a hash is sha512, sha3-256, blake3"
        );
    }
}
