//! What a published archive (tar.gz) holds, gone through without unpacking it: a few
//! kilobytes can unpack to gigabytes, in a file or in what describes one (its name).

use std::io::{self, Read};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};

/// The most an archive unpacks to.
const MOST: u64 = 512 * 1024 * 1024;
/// The most that is said of a file before it (its long name, its attributes).
const MOST_SAID: u64 = 1024 * 1024;

/// Counts what is unpacked, and stops beyond [`MOST`].
struct Counted<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(into)?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other("it unpacks to more than 512 MiB"))?;
        Ok(n)
    }
}

/// Gives `take` each entry of the tar.gz `archive`, with its path, until it breaks or all
/// is read. `what` is the archive, in what is said of it when it is wrong.
pub(crate) fn each(
    archive: &[u8],
    what: &str,
    mut take: impl FnMut(&Path, &mut dyn Read) -> Result<ControlFlow<()>, String>,
) -> Result<(), String> {
    let wrong = |e: io::Error| format!("{what} is not a gzipped tar: {e}");
    let mut archive = tar::Archive::new(Counted {
        inner: flate2::read::GzDecoder::new(archive),
        left: MOST,
    });
    // What describes a file (GNU, PAX) comes as an entry before it. Read here, so that it
    // is never larger than a description is.
    let mut named: Option<PathBuf> = None;
    let mut described = false;
    for entry in archive.entries().map_err(wrong)?.raw(true) {
        let mut entry = entry.map_err(wrong)?;
        let kind = entry.header().entry_type();
        if kind.is_gnu_longname() || kind.is_gnu_longlink() || kind.is_pax_local_extensions() {
            if entry.size() > MOST_SAID {
                return Err(format!(
                    "{what} describes a file in {} bytes: {MOST_SAID} at most",
                    entry.size()
                ));
            }
            let mut said = Vec::new();
            entry.read_to_end(&mut said).map_err(wrong)?;
            described = true;
            if kind.is_gnu_longname() {
                let name = said.strip_suffix(b"\0").unwrap_or(&said);
                named = Some(path_of(name));
            } else if kind.is_pax_local_extensions() {
                for attribute in tar::PaxExtensions::new(&said) {
                    let attribute = attribute.map_err(wrong)?;
                    match attribute.key_bytes() {
                        // The name GNU gives is the one that counts, as when unpacked.
                        b"path" if named.is_none() => {
                            named = Some(path_of(attribute.value_bytes()));
                        }
                        // Its header says it: only a file of 8 GiB needs this.
                        b"size" => {
                            return Err(format!("{what} says the size of a file twice"));
                        }
                        _ => {}
                    }
                }
            }
            continue;
        }
        let path = match named.take() {
            Some(path) => path,
            None => entry
                .path()
                .map_err(|e| format!("a path of {what}: {e}"))?
                .into_owned(),
        };
        described = false;
        if take(&path, &mut entry)?.is_break() {
            return Ok(());
        }
    }
    if described {
        return Err(format!(
            "{what} is not a gzipped tar: it ends before a file it describes"
        ));
    }
    Ok(())
}

fn path_of(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// Whether a path stays where it is unpacked.
pub(crate) fn inside(path: &Path) -> bool {
    path.components().all(|c| matches!(c, Component::Normal(_)))
}
