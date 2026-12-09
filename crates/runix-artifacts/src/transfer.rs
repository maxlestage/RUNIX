//! The files of the artifacts compressed on their way (spec §8: compression): sent by
//! an agent and served by the server as gzip when that makes them smaller, always
//! checked against the SHA-256 of what they are once inflated.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use crate::{Incoming, PutError};

/// The name of the encoding, as `Content-Encoding` and `Accept-Encoding` say it.
pub const GZIP: &str = "gzip";

/// What is read of a file to tell whether it is worth compressing.
const SAMPLE: usize = 64 << 10;

/// Under this size a file goes as it is: its compression would save next to nothing.
const SMALL: u64 = 1 << 10;

/// Whether `path` is worth sending compressed: at least 1 KiB, and the gzip of its first
/// 64 KiB a tenth smaller at least (what is compressed already, an image, a zip, a
/// tarball, goes as it is).
pub fn compressible(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() < SMALL {
        return Ok(false);
    }
    let mut sample = Vec::with_capacity(SAMPLE);
    Read::by_ref(&mut file)
        .take(SAMPLE as u64)
        .read_to_end(&mut sample)?;
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&sample)?;
    let packed = gzip.finish()?;
    Ok(packed.len() * 10 <= sample.len() * 9)
}

/// The gzip of `path`, made as it is read.
pub fn gzip(path: &Path) -> io::Result<flate2::read::GzEncoder<File>> {
    Ok(flate2::read::GzEncoder::new(
        File::open(path)?,
        flate2::Compression::default(),
    ))
}

/// Where the inflated bytes go: the file being received.
struct Into_ {
    incoming: Incoming,
    /// Why the file refused them, when it did.
    refused: Option<PutError>,
}

impl Write for Into_ {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.incoming.write(bytes) {
            Ok(()) => Ok(bytes.len()),
            Err(e) => {
                self.refused = Some(e);
                Err(io::Error::other("refused"))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A file received compressed: inflated as it arrives into the store, its size limited
/// and its SHA-256 checked on what it inflates to.
pub struct Inflating {
    decoder: flate2::write::GzDecoder<Into_>,
    /// The compressed bytes received.
    received: u64,
}

impl Incoming {
    /// The same file, received as gzip.
    pub fn gzip(self) -> Inflating {
        Inflating {
            decoder: flate2::write::GzDecoder::new(Into_ {
                incoming: self,
                refused: None,
            }),
            received: 0,
        }
    }
}

impl Inflating {
    fn refused(&mut self, e: io::Error) -> PutError {
        self.decoder
            .get_mut()
            .refused
            .take()
            .unwrap_or_else(|| PutError::Io(not_gzip(e)))
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<(), PutError> {
        self.received += bytes.len() as u64;
        self.decoder.write_all(bytes).map_err(|e| self.refused(e))
    }

    /// The gzip ended whole: checks the SHA-256 and puts the file in place; its size
    /// once inflated, and the bytes that came.
    pub fn finish(mut self) -> Result<(u64, u64), PutError> {
        if let Err(e) = self.decoder.try_finish() {
            return Err(self.refused(e));
        }
        let received = self.received;
        let into = self
            .decoder
            .finish()
            .map_err(|e| PutError::Io(not_gzip(e)))?;
        Ok((into.incoming.finish()?, received))
    }
}

fn not_gzip(e: io::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a whole gzip: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("runix-transfer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Bytes that do not compress (xorshift).
    fn noise(size: usize) -> Vec<u8> {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        (0..size)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    #[test]
    fn only_what_shrinks_is_compressed() {
        let d = dir("which");
        let text = "a line of a log, as a build writes it\n".repeat(2000);
        std::fs::write(d.join("log"), &text).unwrap();
        std::fs::write(d.join("noise"), noise(100_000)).unwrap();
        std::fs::write(d.join("small"), "tiny\n".repeat(100)).unwrap();
        assert!(compressible(&d.join("log")).unwrap());
        assert!(!compressible(&d.join("noise")).unwrap());
        assert!(!compressible(&d.join("small")).unwrap());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_gzip_received_is_kept_as_what_it_inflates_to() {
        let d = dir("inflate");
        let text = "a line of a log, as a build writes it\n".repeat(2000);
        std::fs::write(d.join("log"), &text).unwrap();
        let mut packed = Vec::new();
        gzip(&d.join("log"))
            .unwrap()
            .read_to_end(&mut packed)
            .unwrap();
        assert!(packed.len() * 20 < text.len(), "{}", packed.len());
        let store = Store::new(d.join("store"));
        let sha = crate::sha256_of_bytes(text.as_bytes());
        // In pieces, as a body arrives.
        let mut incoming = store.receive(&sha).unwrap().gzip();
        for piece in packed.chunks(100) {
            incoming.write(piece).unwrap();
        }
        let (size, received) = incoming.finish().unwrap();
        assert_eq!((size, received), (text.len() as u64, packed.len() as u64));
        assert_eq!(
            std::fs::read_to_string(store.checked(&sha).unwrap()).unwrap(),
            text
        );

        // Announced as another content: refused, on what it inflates to.
        let other = crate::sha256_of_bytes(b"other");
        let mut incoming = store.receive(&other).unwrap().gzip();
        incoming.write(&packed).unwrap();
        assert!(matches!(incoming.finish(), Err(PutError::Mismatch { .. })));
        // Cut short, or not a gzip.
        let mut incoming = store.receive(&other).unwrap().gzip();
        incoming.write(&packed[..packed.len() / 2]).unwrap();
        let e = incoming.finish().unwrap_err();
        assert!(
            matches!(&e, PutError::Io(io) if io.kind() == io::ErrorKind::InvalidData),
            "{e}"
        );
        let mut incoming = store.receive(&other).unwrap().gzip();
        let e = incoming.write(b"plain text, not a gzip").unwrap_err();
        assert!(e.to_string().contains("not a whole gzip"), "{e}");
        // What it inflates to is limited as the store says: a small gzip of a large
        // file does not get past it.
        let mut store = store;
        store.max_size = 10_000;
        let mut incoming = store.receive(&sha).unwrap().gzip();
        let e = incoming.write(&packed).unwrap_err();
        assert!(matches!(e, PutError::TooLarge(10_000)), "{e}");
        let _ = std::fs::remove_dir_all(d);
    }
}
