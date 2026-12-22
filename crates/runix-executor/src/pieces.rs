//! The folders jobs keep, cut in pieces by their content: a change in one place changes
//! the pieces around it and no other, wherever it moves what follows. A piece is kept
//! once on the machine for all the jobs and branches of a repository, compressed when
//! that is worth it, with the sum of what is on the disk: one that is damaged is told
//! before it is used. Made and read by several threads at once.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The smallest and the largest piece; most are around [`USUAL`].
const SMALLEST: usize = 256 << 10;
const USUAL: usize = 1 << 20;
const LARGEST: usize = 4 << 20;

/// As it is, or compressed (deflate): the first byte of a piece on the disk.
const PLAIN: u8 = 0;
const DEFLATE: u8 = 1;
/// That byte, then the SHA-256 of what follows.
const HEAD: usize = 33;

/// A piece no archive lists stays that long: a job may be about to list it.
pub const SPARED: Duration = Duration::from_secs(3600);

/// A piece of an archive, in its order.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Piece {
    /// The SHA-256 of its content.
    pub id: String,
    /// What it takes on the disk.
    pub kept: u64,
}

/// What the pieces take on the disk, each once.
pub fn size(pieces: &[Piece]) -> u64 {
    let mut seen = HashSet::new();
    pieces
        .iter()
        .filter(|p| seen.insert(p.id.as_str()))
        .map(|p| p.kept)
        .sum()
}

/// The pieces kept on this machine for a repository.
#[derive(Clone, Debug)]
pub struct Pieces {
    folder: PathBuf,
}

fn sum(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8))
}

/// `clear` as it is kept: compressed, unless its start shows that it gains nothing (it
/// is compressed already).
fn stored(clear: &[u8]) -> Vec<u8> {
    let deflate = |bytes: &[u8]| {
        let mut out = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        // Writing in memory does not fail.
        let _ = out.write_all(bytes);
        out.finish().unwrap_or_default()
    };
    let start = &clear[..clear.len().min(64 << 10)];
    let pays = |small: usize, whole: usize| small > 0 && small < whole / 20 * 19;
    let small = pays(deflate(start).len(), start.len())
        .then(|| deflate(clear))
        .filter(|small| pays(small.len(), clear.len()));
    let (kind, body) = match &small {
        Some(small) => (DEFLATE, small.as_slice()),
        None => (PLAIN, clear),
    };
    let mut out = Vec::with_capacity(HEAD + body.len());
    out.push(kind);
    out.extend_from_slice(&Sha256::digest(body));
    out.extend_from_slice(body);
    out
}

/// What is after the head of a piece on the disk, once its sum is checked.
fn sound(bytes: &[u8]) -> Result<(u8, &[u8]), String> {
    let (head, body) = bytes.split_at_checked(HEAD).ok_or("cut short")?;
    if Sha256::digest(body).as_slice() != &head[1..] {
        return Err("damaged".into());
    }
    Ok((head[0], body))
}

/// The content of a piece from what is on the disk; never more than the largest one.
fn clear(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let (kind, body) = sound(bytes)?;
    let out = match kind {
        PLAIN => body.to_vec(),
        DEFLATE => {
            let mut out = Vec::with_capacity(USUAL);
            flate2::read::DeflateDecoder::new(body)
                .take(LARGEST as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
            out
        }
        other => return Err(format!("of an unknown kind, {other}")),
    };
    if out.len() > LARGEST {
        return Err("too large".into());
    }
    Ok(out)
}

impl Pieces {
    /// Those of a repository whose cache is in `cache`.
    pub fn of(cache: &Path) -> Pieces {
        Pieces {
            folder: cache.join("pieces"),
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.folder.join(id.get(..2).unwrap_or("_")).join(id)
    }

    /// What is on the disk for a piece, its sum checked.
    pub fn read(&self, id: &str) -> Result<Vec<u8>, String> {
        let bytes = fs::read(self.path(id)).map_err(|e| e.to_string())?;
        sound(&bytes)?;
        Ok(bytes)
    }

    /// Says a piece is used now: not swept for a while. Whether it is there.
    fn used(&self, id: &str) -> Option<u64> {
        // Opened to write: Windows asks for it to change a date.
        let file = File::options().append(true).open(self.path(id)).ok()?;
        let _ = file.set_modified(SystemTime::now());
        file.metadata().ok().map(|m| m.len())
    }

    /// The piece `id`, that is here.
    pub fn kept(&self, id: &str) -> Result<Piece, String> {
        let kept = self.used(id).ok_or_else(|| format!("piece {id}: gone"))?;
        Ok(Piece {
            id: id.to_owned(),
            kept,
        })
    }

    fn write(&self, id: &str, bytes: &[u8]) -> Result<u64, String> {
        let path = self.path(id);
        let folder = path.parent().unwrap_or(&self.folder);
        fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let partial = folder.join(format!(
            ".{id}.{}.{}.part",
            std::process::id(),
            crate::ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::write(&partial, bytes)
            .and_then(|()| fs::rename(&partial, &path))
            .map_err(|e| {
                let _ = fs::remove_file(&partial);
                e.to_string()
            })?;
        Ok(bytes.len() as u64)
    }

    fn put(&self, clear: &[u8]) -> Result<Piece, String> {
        let id = sum(clear);
        let kept = match self.used(&id) {
            Some(kept) => kept,
            None => self.write(&id, &stored(clear))?,
        };
        Ok(Piece { id, kept })
    }

    /// Keeps a piece another machine made, as [`Pieces::read`] gave it there.
    pub fn adopt(&self, bytes: &[u8]) -> Result<Piece, String> {
        let id = sum(&clear(bytes)?);
        let kept = self.write(&id, bytes)?;
        Ok(Piece { id, kept })
    }

    /// The pieces that are here.
    pub fn ids(&self) -> Vec<String> {
        self.files().into_iter().map(|(id, _)| id).collect()
    }

    fn files(&self) -> Vec<(String, PathBuf)> {
        fs::read_dir(&self.folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|folder| fs::read_dir(folder.path()).ok())
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
            .collect()
    }

    /// Of these, the ones that are missing or damaged; a damaged one is removed. The
    /// others are said to be used now.
    pub fn missing<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
        let mut seen = HashSet::new();
        let ids: Vec<&str> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let missing = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..threads().min(ids.len()) {
                scope.spawn(|| {
                    while let Some(id) =
                        ids.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        let here = self.used(id).is_some();
                        if here && self.read(id).is_ok() {
                            continue;
                        }
                        if here {
                            let _ = fs::remove_file(self.path(id));
                        }
                        if let Ok(mut missing) = missing.lock() {
                            missing.push(*id);
                        }
                    }
                });
            }
        });
        missing.into_inner().unwrap_or_default()
    }

    /// Removes the pieces not in `listed`, and what writes cut short left, once nobody
    /// used them for `spared`.
    pub fn sweep(&self, listed: &HashSet<String>, spared: Duration) {
        let before = SystemTime::now()
            .checked_sub(spared)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        for (id, path) in self.files() {
            let old = || {
                fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .is_ok_and(|at| at <= before)
            };
            if !listed.contains(&id) && old() {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// Cuts what `make` writes in pieces, kept here; them in order, and what it returns.
    pub fn cut<T>(
        &self,
        make: impl FnOnce(&mut dyn Write) -> Result<T, String>,
    ) -> Result<(Vec<Piece>, T), String> {
        let (to, from) = sync_channel::<(usize, Vec<u8>)>(2);
        // Held by the threads alone: once they stop, a write fails instead of waiting.
        let from = std::sync::Arc::new(Mutex::new(from));
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads())
                .map(|_| {
                    let from = from.clone();
                    scope.spawn(move || {
                        let mut done = Vec::new();
                        loop {
                            let next = from.lock().map_err(|e| e.to_string())?.recv();
                            let Ok((at, clear)) = next else {
                                return Ok::<_, String>(done);
                            };
                            done.push((at, self.put(&clear)?));
                        }
                    })
                })
                .collect();
            drop(from);
            let mut cutter = Cutter::new(to);
            let made = make(&mut cutter).and_then(|made| {
                cutter.end().map_err(|e| e.to_string())?;
                Ok(made)
            });
            drop(cutter);
            let mut pieces = Vec::new();
            for worker in workers {
                // Why a piece was not kept, rather than why nothing takes the next one.
                pieces.extend(worker.join().map_err(|_| "a thread stopped")??);
            }
            pieces.sort_by_key(|(at, _)| *at);
            Ok((pieces.into_iter().map(|(_, p)| p).collect(), made?))
        })
    }

    /// Gives `take` the content of `pieces`, one after the other.
    pub fn join<T>(
        &self,
        pieces: &[Piece],
        take: impl FnOnce(&mut dyn Read) -> Result<T, String>,
    ) -> Result<T, String> {
        let threads = threads().min(pieces.len()).max(1);
        std::thread::scope(|scope| {
            // Each thread has every nth piece: they come in order without waiting for all.
            let from = (0..threads)
                .map(|first| {
                    let (to, from) = sync_channel(1);
                    scope.spawn(move || {
                        for piece in pieces.iter().skip(first).step_by(threads) {
                            let read = self.read(&piece.id).and_then(|bytes| clear(&bytes));
                            if to
                                .send(read.map_err(|e| format!("piece {}: {e}", piece.id)))
                                .is_err()
                            {
                                return;
                            }
                        }
                    });
                    from
                })
                .collect();
            take(&mut Joined {
                from,
                next: 0,
                left: pieces.len(),
                current: io::Cursor::new(Vec::new()),
            })
        })
    }
}

/// A table of the gear hash: fixed, for every machine to cut at the same places.
fn gear() -> &'static [u64; 256] {
    static GEAR: OnceLock<[u64; 256]> = OnceLock::new();
    GEAR.get_or_init(|| {
        std::array::from_fn(|byte| {
            let digest = Sha256::digest([b"runix-gear".as_slice(), &[byte as u8]].concat());
            u64::from_be_bytes(std::array::from_fn(|i| digest[i]))
        })
    })
}

/// Cuts where the last 64 bytes say so (FastCDC): rarely before the usual size, often
/// after it.
struct Cutter {
    to: SyncSender<(usize, Vec<u8>)>,
    count: usize,
    buffer: Vec<u8>,
    /// How far the buffer was looked at, and the hash there.
    at: usize,
    hash: u64,
}

impl Cutter {
    fn new(to: SyncSender<(usize, Vec<u8>)>) -> Cutter {
        Cutter {
            to,
            count: 0,
            buffer: Vec::with_capacity(LARGEST),
            at: SMALLEST,
            hash: 0,
        }
    }

    /// The end of the first piece of the buffer, if it is there.
    fn found(&mut self) -> Option<usize> {
        // The high bits: they depend on the most bytes. 1 in 4 M, then 1 in 256 k.
        const RARE: u64 = !0 << (64 - 22);
        const OFTEN: u64 = !0 << (64 - 18);
        let gear = gear();
        while self.at < self.buffer.len() {
            self.hash = (self.hash << 1).wrapping_add(gear[usize::from(self.buffer[self.at])]);
            self.at += 1;
            let mask = if self.at < USUAL { RARE } else { OFTEN };
            if self.hash & mask == 0 || self.at >= LARGEST {
                return Some(self.at);
            }
        }
        None
    }

    fn send(&mut self, end: usize) -> io::Result<()> {
        let rest = self.buffer.split_off(end);
        let piece = std::mem::replace(&mut self.buffer, rest);
        self.buffer
            .reserve(LARGEST.saturating_sub(self.buffer.len()));
        (self.at, self.hash) = (SMALLEST, 0);
        self.count += 1;
        self.to
            .send((self.count, piece))
            .map_err(|_| io::Error::other("its pieces are not kept"))
    }

    fn end(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.send(self.buffer.len())
    }
}

impl Write for Cutter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // At most a piece more at a time, whatever is given.
        let taken = &bytes[..bytes.len().min(LARGEST)];
        self.buffer.extend_from_slice(taken);
        while let Some(end) = self.found() {
            self.send(end)?;
        }
        Ok(taken.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Joined {
    from: Vec<Receiver<Result<Vec<u8>, String>>>,
    next: usize,
    left: usize,
    current: io::Cursor<Vec<u8>>,
}

impl Read for Joined {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.current.read(buffer)?;
            if n > 0 || buffer.is_empty() || self.left == 0 {
                return Ok(n);
            }
            let piece = self.from[self.next % self.from.len()]
                .recv()
                .map_err(|_| io::Error::other("a thread stopped"))?
                .map_err(io::Error::other)?;
            self.next += 1;
            self.left -= 1;
            self.current = io::Cursor::new(piece);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(name: &str) -> Pieces {
        let dir = std::env::temp_dir().join(format!("runix-pieces-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Pieces::of(&dir)
    }

    /// Bytes that do not compress, the same each time.
    fn noise(size: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..size)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 32) as u8
            })
            .collect()
    }

    fn cut(pieces: &Pieces, bytes: &[u8]) -> Vec<Piece> {
        // By uneven writes: where they end changes nothing.
        let made = pieces.cut(|to| {
            for part in bytes.chunks(70_001) {
                to.write_all(part).map_err(|e| e.to_string())?;
            }
            Ok(())
        });
        made.unwrap().0
    }

    fn joined(pieces: &Pieces, list: &[Piece]) -> Result<Vec<u8>, String> {
        pieces.join(list, |from| {
            let mut out = Vec::new();
            from.read_to_end(&mut out).map_err(|e| e.to_string())?;
            Ok(out)
        })
    }

    #[test]
    fn what_was_cut_comes_back_whole_whatever_its_size() {
        let store = pieces("sizes");
        for size in [0, 1, SMALLEST, SMALLEST + 1, USUAL, LARGEST + 7, 9 << 20] {
            for bytes in [noise(size, 7), vec![b'a'; size]] {
                let list = cut(&store, &bytes);
                assert!(list.len() <= size.div_ceil(SMALLEST), "{size}");
                assert!(list.len() >= size.div_ceil(LARGEST), "{size}");
                assert_eq!(joined(&store, &list).unwrap(), bytes, "{size}");
            }
        }
        // What repeats is there once, and compressed; what does not compress is as it is.
        let same = cut(&store, &vec![b'a'; 12 << 20]);
        assert!(size(&same) < 100_000, "{}", size(&same));
        let random = noise(3 << 20, 9);
        let kept = size(&cut(&store, &random));
        assert!(
            (random.len() as u64..random.len() as u64 + 1000).contains(&kept),
            "{kept}"
        );
        let _ = fs::remove_dir_all(store.folder.parent().unwrap());
    }

    #[test]
    fn a_change_changes_the_pieces_around_it_only() {
        let store = pieces("change");
        let mut bytes = noise(24 << 20, 3);
        let before = cut(&store, &bytes);
        assert!(before.len() > 10, "{}", before.len());
        // Something put in the middle: all that follows moves.
        let middle = bytes.len() / 2;
        bytes.splice(middle..middle, b"something new".iter().copied());
        let after = cut(&store, &bytes);
        let known: HashSet<&Piece> = before.iter().collect();
        let new = after.iter().filter(|p| !known.contains(p)).count();
        assert!((1..=3).contains(&new), "{new} of {}", after.len());
        assert_eq!(joined(&store, &after).unwrap(), bytes);
        let _ = fs::remove_dir_all(store.folder.parent().unwrap());
    }

    #[test]
    fn a_damaged_piece_is_told_and_one_of_another_machine_is_checked() {
        let store = pieces("damaged");
        let list = cut(&store, &noise(6 << 20, 5));
        let ids = || list.iter().map(|p| p.id.as_str());
        assert!(store.missing(ids()).is_empty());
        let good = store.read(&list[1].id).unwrap();
        let mut bad = good.clone();
        bad[5000] ^= 1;
        fs::write(store.path(&list[1].id), &bad).unwrap();
        assert!(joined(&store, &list).unwrap_err().contains("damaged"));
        assert_eq!(store.missing(ids()), [list[1].id.as_str()]);
        assert!(!store.path(&list[1].id).exists());
        assert!(store.adopt(&bad).is_err());
        assert!(store.adopt(&good[..20]).is_err());
        assert_eq!(store.adopt(&good).unwrap(), list[1]);
        assert!(store.missing(ids()).is_empty());
        // One that grows without end once opened is refused.
        let mut out = flate2::write::DeflateEncoder::new(Vec::new(), Default::default());
        out.write_all(&vec![0; LARGEST + 1]).unwrap();
        let body = out.finish().unwrap();
        let huge = [&[DEFLATE], Sha256::digest(&body).as_slice(), &body].concat();
        assert_eq!(store.adopt(&huge).unwrap_err(), "too large");
        let _ = fs::remove_dir_all(store.folder.parent().unwrap());
    }

    #[test]
    fn a_piece_nobody_lists_goes_once_nobody_used_it_for_a_while() {
        let store = pieces("sweep");
        let list = cut(&store, &noise(5 << 20, 11));
        let listed = HashSet::from([list[0].id.clone()]);
        store.sweep(&listed, SPARED);
        assert_eq!(store.ids().len(), list.len());
        store.sweep(&listed, Duration::ZERO);
        assert_eq!(store.ids(), [list[0].id.clone()]);
        let _ = fs::remove_dir_all(store.folder.parent().unwrap());
    }

    #[test]
    fn what_cannot_be_kept_is_an_error_not_a_wait() {
        let store = pieces("full");
        fs::create_dir_all(store.folder.parent().unwrap()).unwrap();
        // A file where the folder of the pieces goes.
        fs::write(&store.folder, "x").unwrap();
        let made = store.cut(|to| to.write_all(&noise(40 << 20, 1)).map_err(|e| e.to_string()));
        assert!(made.is_err());
        let _ = fs::remove_dir_all(store.folder.parent().unwrap());
    }
}
