//! The pieces of the folders jobs keep, encrypted for the server with the key of their
//! repository (AES-256-GCM): what is the same is encrypted the same, for the server to
//! hold it once, by a nonce made of the content under a key of its own. The server learns
//! that two pieces of one repository are the same, and nothing of what they hold; two
//! repositories never have the same.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// How an encrypted piece begins, before its nonce.
pub const MAGIC: &[u8; 9] = b"RUNIXPCE1";
const NONCE: usize = 12;

/// Encrypts and names the pieces of a repository.
pub struct Sealer {
    cipher: Aes256Gcm,
    names: [u8; 32],
    nonces: [u8; 32],
}

fn mac(key: &[u8], of: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any length is a key");
    mac.update(of);
    mac.finalize().into_bytes().into()
}

impl Sealer {
    /// With the key of the repository, 64 hexadecimal digits.
    pub fn new(key: &str) -> Result<Sealer, String> {
        let key = key.trim();
        let root = (0..key.len())
            .step_by(2)
            .map(|i| {
                key.get(i..i + 2)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .collect::<Option<Vec<u8>>>()
            .filter(|b| b.len() == 32)
            .ok_or("not a key of 32 bytes in hexadecimal")?;
        let of = |what: &str| mac(&root, format!("runix-pieces {what}").as_bytes());
        let raw = of("content");
        let content: &Key<Aes256Gcm> = (&raw).into();
        Ok(Sealer {
            cipher: Aes256Gcm::new(content),
            names: of("names"),
            nonces: of("nonces"),
        })
    }

    /// The name the server knows a piece by, from the SHA-256 of its content: who has not
    /// the key cannot tell whether a content they know is there.
    pub fn name(&self, id: &str) -> String {
        mac(&self.names, id.as_bytes())[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn seal(&self, clear: &[u8]) -> Result<Vec<u8>, String> {
        let nonce: [u8; NONCE] = std::array::from_fn({
            let made = mac(&self.nonces, clear);
            move |i| made[i]
        });
        let sealed = self
            .cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: clear,
                    aad: MAGIC,
                },
            )
            .map_err(|_| "encryption failed")?;
        Ok([MAGIC.as_slice(), &nonce, &sealed].concat())
    }

    /// What [`Sealer::seal`] was given; an error if it was altered, cut short, or
    /// encrypted with another key.
    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
        let rest = sealed
            .strip_prefix(MAGIC)
            .ok_or("not an encrypted piece of RUNIX")?;
        let (nonce, body) = rest
            .split_first_chunk::<NONCE>()
            .ok_or("an encrypted piece cut short")?;
        self.cipher
            .decrypt(
                &Nonce::from(*nonce),
                Payload {
                    msg: body,
                    aad: MAGIC,
                },
            )
            .map_err(|_| "it does not open with the key of its repository: altered, cut short, or of another repository".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const OTHER: &str = "ff0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    #[test]
    fn a_piece_opens_with_its_key_only_and_whole() {
        let (ours, theirs) = (Sealer::new(KEY).unwrap(), Sealer::new(OTHER).unwrap());
        for clear in [&b""[..], b"x", &[7; 100_000]] {
            let sealed = ours.seal(clear).unwrap();
            assert!(sealed.starts_with(MAGIC));
            assert_eq!(ours.open(&sealed).unwrap(), clear);
            assert!(theirs.open(&sealed).is_err());
            for at in [9, 21, sealed.len() - 1] {
                let mut altered = sealed.clone();
                altered[at] ^= 1;
                assert!(ours.open(&altered).is_err(), "{at}");
            }
            assert!(ours.open(&sealed[..sealed.len() - 1]).is_err());
        }
        assert!(ours.open(b"\x1f\x8b").is_err());
        assert!(Sealer::new("00").is_err());
        assert!(Sealer::new(&"é".repeat(32)).is_err());
    }

    #[test]
    fn the_same_is_the_same_in_a_repository_and_never_in_two() {
        let (ours, theirs) = (Sealer::new(KEY).unwrap(), Sealer::new(OTHER).unwrap());
        assert_eq!(ours.seal(b"abc").unwrap(), ours.seal(b"abc").unwrap());
        assert_ne!(
            ours.seal(b"abc").unwrap()[9..21],
            ours.seal(b"abd").unwrap()[9..21]
        );
        assert_ne!(ours.seal(b"abc").unwrap(), theirs.seal(b"abc").unwrap());
        assert_eq!(ours.name("aa").len(), 32);
        assert_ne!(ours.name("aa"), ours.name("ab"));
        assert_ne!(ours.name("aa"), theirs.name("aa"));
    }
}
