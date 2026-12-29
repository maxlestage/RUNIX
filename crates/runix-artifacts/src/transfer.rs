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
    Ok(gzip_of(File::open(path)?))
}

/// The gzip of what is left to read of a file.
pub fn gzip_of(file: File) -> flate2::read::GzEncoder<File> {
    flate2::read::GzEncoder::new(file, flate2::Compression::default())
}

/// The largest file sent with others, in one request.
pub const SMALL_FILE: u64 = 64 << 10;

/// The most bytes, and files, of a lot of them: a proxy that comes as it is (nginx: 1 MB)
/// lets it through.
pub const LOT: u64 = 900 << 10;
pub const LOT_FILES: usize = 1000;

/// The most a server takes at once, inflated.
pub const LOT_MOST: u64 = 16 << 20;

/// Small files in one piece: for each, its SHA-256, its size, then its bytes. A request
/// for each of thousands takes longer than the files themselves.
pub fn bundle(files: &[(&str, &Path)]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for (sha256, path) in files {
        let bytes = std::fs::read(path)?;
        writeln!(out, "{sha256} {}", bytes.len())?;
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

/// The files [`bundle`] put together: the SHA-256 each was given, not checked, and its
/// bytes. An error for what is not a whole one.
pub fn unbundle(mut bytes: &[u8]) -> Result<Vec<(&str, &[u8])>, String> {
    let mut files = Vec::new();
    while !bytes.is_empty() {
        let number = files.len() + 1;
        let bad = || format!("file {number} of the lot: not `SHA-256 SIZE`, then its bytes");
        let end = bytes.iter().position(|b| *b == b'\n').ok_or_else(bad)?;
        let line = std::str::from_utf8(&bytes[..end]).map_err(|_| bad())?;
        let (sha256, size) = line.split_once(' ').ok_or_else(bad)?;
        let size: usize = size.parse().map_err(|_| bad())?;
        if !crate::valid(sha256) {
            return Err(bad());
        }
        let rest = &bytes[end + 1..];
        let Some((file, rest)) = rest.split_at_checked(size) else {
            return Err(format!(
                "file {number} of the lot: {size} bytes announced, {} there",
                rest.len()
            ));
        };
        files.push((sha256, file));
        bytes = rest;
    }
    Ok(files)
}

/// The whole of a gzip, `most` bytes at most: an error above.
pub fn inflated(gzip: &[u8], most: u64) -> Result<Vec<u8>, PutError> {
    let mut bytes = Vec::new();
    flate2::read::MultiGzDecoder::new(gzip)
        .take(most + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| PutError::Io(not_gzip(e)))?;
    if bytes.len() as u64 > most {
        return Err(PutError::TooLarge(most));
    }
    Ok(bytes)
}

/// Bytes compressed, when that makes them a tenth smaller at least.
pub fn smaller(bytes: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(bytes)?;
    let packed = gzip.finish()?;
    Ok((packed.len() * 10 <= bytes.len() * 9).then_some(packed))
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
        self.decoder.get_mut().incoming.spoiled();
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

    #[test]
    fn small_files_go_together_and_come_out_as_they_were() {
        let dir = dir("lot");
        let contents: [&[u8]; 4] = [b"one\n", b"", b"line\nab 12\n", &noise(3000)];
        let files: Vec<(String, std::path::PathBuf)> = contents
            .iter()
            .enumerate()
            .map(|(i, bytes)| {
                let path = dir.join(i.to_string());
                std::fs::write(&path, bytes).unwrap();
                (crate::sha256_of_bytes(bytes), path)
            })
            .collect();
        let named: Vec<(&str, &Path)> = files
            .iter()
            .map(|(s, p)| (s.as_str(), p.as_path()))
            .collect();
        let lot = bundle(&named).unwrap();
        let out = unbundle(&lot).unwrap();
        for (i, (sha256, bytes)) in out.iter().enumerate() {
            assert_eq!((*sha256, *bytes), (files[i].0.as_str(), contents[i]));
        }
        assert_eq!(out.len(), 4);
        assert!(unbundle(&[]).unwrap().is_empty());
        // Kept side by side, each checked.
        let store = Store::new(dir.join("store"));
        assert_eq!(store.put_all(&out).unwrap(), 3015);
        assert!(files.iter().all(|(sha256, _)| store.has(sha256)));
        let mut wrong = out.clone();
        wrong[1].1 = b"not it";
        let refused = store.put_all(&wrong).unwrap_err();
        assert!(matches!(refused, PutError::Mismatch { .. }), "{refused}");

        // Cut anywhere, or something else: refused, never read past its end.
        for end in [1, 30, 70, 72, lot.len() - 1] {
            assert!(unbundle(&lot[..end]).is_err(), "cut at {end}");
        }
        assert!(unbundle(b"../../etc/passwd 3\nabc").is_err());
        let huge = format!("{} {}\nabc", files[0].0, u64::MAX);
        assert!(unbundle(huge.as_bytes()).is_err());

        // Compressed when that pays, and never inflated without end.
        let text = "the same line\n".repeat(1000);
        let packed = smaller(text.as_bytes()).unwrap().unwrap();
        assert_eq!(inflated(&packed, 14_000).unwrap(), text.as_bytes());
        assert!(matches!(
            inflated(&packed, 13_999),
            Err(PutError::TooLarge(13_999))
        ));
        assert!(inflated(&packed[..20], 14_000).is_err());
        assert!(smaller(&noise(3000)).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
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
