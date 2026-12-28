//! The copies of a file: the one in the folder of the server, the one in its bucket, and
//! those in the replicas of the bucket ([`Copies`]).
//!
//! A file is received once one place has it: the bucket, or the first replica that takes
//! it while the bucket does not answer. The other places are sent it right after, from a
//! list in memory. Nothing depends on that list: what a place lacks is found again by
//! comparing what every place lists with the files the server uses ([`Copies::level`]),
//! when the server starts, when a place answers again, and from time to time. A server
//! killed while a replica is behind, or another node that takes over, forgets nothing.
//!
//! What is missing is sent only when the server uses it: a file deleted while a replica
//! was down is not brought back by the copy the replica still has.
//!
//! Every copy is checked against the digest of the file as it is read, and one that is
//! damaged never reaches another place. One found damaged or missing is put back from a
//! sound one. When no place has a sound one, the file is lost ([`Copies::lost`]): the
//! store then says it lacks it, so that whoever still has it sends it again.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest as _, Sha256, Sha512};

use crate::bucket::{Bucket, Content, Listed, Usage, failed, silent, unasked};

/// What a file must be, whoever gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// In hexadecimal.
    Sha256(String),
    /// In hexadecimal (the integrity of an npm package).
    Sha512(String),
    /// Nothing was recorded of it: any content is taken for it.
    Unknown,
}

/// A digest under way.
enum Hasher {
    Sha256(Box<Sha256>),
    Sha512(Box<Sha512>),
    None,
}

impl Recorded {
    fn hasher(&self) -> Hasher {
        match self {
            Recorded::Sha256(_) => Hasher::Sha256(Box::default()),
            Recorded::Sha512(_) => Hasher::Sha512(Box::default()),
            Recorded::Unknown => Hasher::None,
        }
    }

    /// Whether `actual`, that of a content, is this one.
    fn is(&self, actual: &str) -> bool {
        match self {
            Recorded::Sha256(d) | Recorded::Sha512(d) => d == actual,
            Recorded::Unknown => true,
        }
    }

    /// Whether these bytes are the file.
    pub fn holds(&self, bytes: &[u8]) -> bool {
        let mut hasher = self.hasher();
        hasher.update(bytes);
        self.is(&hasher.finish())
    }

    fn name(&self) -> &'static str {
        match self {
            Recorded::Sha512(_) => "SHA-512",
            _ => "SHA-256",
        }
    }
}

impl Hasher {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Sha256(h) => h.update(bytes),
            Hasher::Sha512(h) => h.update(bytes),
            Hasher::None => {}
        }
    }

    fn finish(self) -> String {
        match self {
            Hasher::Sha256(h) => crate::hex(&h.finalize()),
            Hasher::Sha512(h) => crate::hex(&h.finalize()),
            Hasher::None => String::new(),
        }
    }
}

/// A file the server keeps, wherever its copies are.
#[derive(Clone, Debug)]
pub struct Object {
    /// Its name in the buckets: `blobs/ab/abcdef…`, `registry/npm/app/app-1.0.0.tgz`.
    pub key: String,
    /// Its place in the folder.
    pub path: PathBuf,
    /// Where it is written as it comes, on the same disk.
    pub incoming: PathBuf,
    pub digest: Recorded,
    /// When it is known.
    pub size: Option<u64>,
}

impl Object {
    /// Whether its key is made from its content: two copies of it are the same file.
    fn addressed(&self) -> bool {
        matches!(&self.digest, Recorded::Sha256(d) if self.key.ends_with(d.as_str()))
    }
}

/// How fast the copies are read, and when to stop.
pub struct Pace<'a> {
    /// The most bytes a second; as fast as they come when none.
    pub rate: Option<u64>,
    pub stop: &'a dyn Fn() -> bool,
}

/// What a copy is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Sound,
    Missing,
    /// What is wrong with it: its content, or that its place, which answers, never gives it.
    Damaged(String),
    /// Its place did not say: why.
    Silent(String),
    /// Its place answered, but did not give it whole this time: why.
    Unread(String),
}

/// What became of a file once each of its copies was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// A copy at least is sound.
    Sound,
    /// No copy is, and every place said so: `damaged` when there is one at least.
    Lost { damaged: bool, why: String },
    /// No copy found is sound, but a place did not answer.
    Unknown(String),
}

/// A file no copy of which is sound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lost {
    pub why: String,
    /// What it had to be: another file may have its name since.
    pub digest: Recorded,
}

/// The copies of a file, read.
#[derive(Clone, Debug)]
pub struct Examined {
    pub verdict: Verdict,
    /// The copies put back, by place, with what they were: `missing`, `damaged`.
    pub repaired: Vec<(String, &'static str)>,
    /// Those that are not sound and were not put back, with why.
    pub unrepaired: Vec<(String, String)>,
}

/// A place a copy of every file goes to: the bucket, or a replica of it.
struct Place {
    /// `bucket`, `replica-1`, `replica-2`…
    name: String,
    bucket: Bucket,
    state: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    /// Why it did not answer the last time it was asked something, if it did not.
    down: Option<String>,
    /// When it last did not answer, while it is down.
    since: Option<Instant>,
    /// A request looks whether it answers again.
    trying: bool,
    /// Why it did not take files it was sent and is still to be sent, by key.
    refused: BTreeMap<String, String>,
    /// The last key of its list it was sent: the next ones come first, so that those it
    /// refuses hold no other back.
    last: String,
    /// The files to send it, by key, and whether it is sent them even if it has one of
    /// that size.
    files: BTreeMap<String, (Object, bool)>,
    /// Those on their way.
    sending: HashSet<String>,
    /// Those removed while they were on their way: removed again once there.
    removed: HashSet<String>,
}

/// What is known of a place, without its keys.
#[derive(Clone, Debug)]
pub struct PlaceView {
    pub name: String,
    pub url: String,
    pub usage: Usage,
    /// How many files it is known to lack.
    pub behind: usize,
    /// Why it did not answer the last time, if it did not.
    pub down: Option<String>,
    /// Why it did not take a file it was sent and still lacks, if there is one.
    pub refused: Option<String>,
}

/// The places that keep a copy of every file beside the folder: none, a bucket, or a
/// bucket and its replicas. Its clones are the same places.
#[derive(Clone, Default)]
pub struct Copies(Arc<Shared>);

#[derive(Default)]
struct Shared {
    places: Vec<Place>,
    /// A place may lack files that are not in its list: what the places hold is to be
    /// compared again.
    uneven: AtomicBool,
    /// The files no copy of which is sound, by key.
    lost: Mutex<BTreeMap<String, Lost>>,
    /// The files being put in place or removed, by key: see [`Copies::turn`].
    turns: Mutex<HashSet<String>>,
    turned: Condvar,
    /// The copies read and checked, and those put back, by place.
    checked: Mutex<BTreeMap<String, u64>>,
    repaired: Mutex<BTreeMap<String, u64>>,
}

/// The name of the folder among the places.
pub const FOLDER: &str = "folder";

/// The most files waiting for a place that are remembered one by one: beyond, they are
/// found by comparing what the places hold.
const REMEMBERED: usize = 100_000;
/// Files on their way to a place at once.
const TOGETHER: usize = 8;
/// How often a list is looked at.
const TICK: Duration = Duration::from_millis(100);
/// The waits before a place that did not answer, or did not take a file, is tried again.
const FIRST: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(30);
/// How long a place that did not answer is left alone: what is asked of it meanwhile is
/// told so at once.
const REST: Duration = Duration::from_secs(1);
/// The waits before a file is asked again of a place that answers but did not give it: a
/// place under load gives it then, one whose disk damaged it never does.
const AGAIN: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The file of a key is this one's to put in place or to remove, until it is dropped.
pub(crate) struct Turn<'a> {
    of: &'a Shared,
    key: String,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        lock(&self.of.turns).remove(&self.key);
        self.of.turned.notify_all();
    }
}

impl std::fmt::Debug for Copies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never their keys.
        f.debug_list()
            .entries(self.0.places.iter().map(|p| (&p.name, p.bucket.url())))
            .finish()
    }
}

impl From<Bucket> for Copies {
    fn from(bucket: Bucket) -> Copies {
        Copies::new(bucket, Vec::new())
    }
}

/// A content that is given to its last byte only if it is the file announced: whoever
/// receives a damaged copy never gets a whole one.
struct Sound<'a> {
    inner: &'a mut dyn Read,
    digest: &'a Recorded,
    hasher: Option<Hasher>,
    left: u64,
    /// Why it stopped, told apart from the errors of whoever receives it.
    wrong: Arc<Mutex<Option<io::Error>>>,
}

impl Sound<'_> {
    fn stop(&self, kind: io::ErrorKind, why: String) -> io::Error {
        *lock(&self.wrong) = Some(io::Error::new(kind, why.clone()));
        io::Error::new(kind, why)
    }

    /// Once its last byte is read.
    fn ends(&mut self) -> io::Result<()> {
        let Some(hasher) = self.hasher.take() else {
            return Ok(());
        };
        let actual = hasher.finish();
        if self.digest.is(&actual) {
            return Ok(());
        }
        Err(self.stop(io::ErrorKind::InvalidData, actual))
    }
}

impl Read for Sound<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            self.ends()?;
            return Ok(0);
        }
        let most = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = match self.inner.read(&mut buf[..most]) {
            Ok(0) if most > 0 => {
                return Err(self.stop(io::ErrorKind::UnexpectedEof, "cut short".into()));
            }
            Ok(n) => n,
            Err(e) => return Err(self.stop(e.kind(), e.to_string())),
        };
        if let Some(hasher) = &mut self.hasher {
            hasher.update(&buf[..n]);
        }
        self.left -= n as u64;
        if self.left == 0 {
            self.ends()?;
        }
        Ok(n)
    }
}

/// Reads a content to its end, at that pace, into `out`; its digest.
fn read_through(
    content: &mut dyn Read,
    digest: &Recorded,
    pace: &Pace,
    out: &mut dyn Write,
) -> Result<String, Through> {
    let mut hasher = digest.hasher();
    let mut buffer = vec![0u8; 64 * 1024];
    let (began, mut read) = (Instant::now(), 0u64);
    loop {
        let n = content.read(&mut buffer).map_err(Through::Read)?;
        if n == 0 {
            return Ok(hasher.finish());
        }
        hasher.update(&buffer[..n]);
        out.write_all(&buffer[..n]).map_err(Through::Write)?;
        read += n as u64;
        loop {
            if (pace.stop)() {
                return Err(Through::Read(io::ErrorKind::Interrupted.into()));
            }
            let due = pace.rate.map_or(Duration::ZERO, |rate| {
                Duration::from_secs_f64(read as f64 / rate.max(1) as f64)
            });
            let early = due.saturating_sub(began.elapsed());
            if early.is_zero() {
                break;
            }
            std::thread::sleep(early.min(Duration::from_millis(500)));
        }
    }
}

/// Whether the disk cannot give back what was written there (`EIO`; a bad checksum, on
/// Windows): the file is damaged, whatever its content was.
fn unreadable(e: &io::Error) -> bool {
    e.raw_os_error() == Some(if cfg!(windows) { 23 } else { 5 })
}

/// Which side of a copy failed.
enum Through {
    Read(io::Error),
    Write(io::Error),
}

/// As fast as it goes, to its end.
const FREELY: Pace = Pace {
    rate: None,
    stop: &|| false,
};

/// Why a copy did not reach a place.
enum NotCopied {
    /// No copy to send was found sound; whether every place was asked.
    NoSource { certain: bool, why: String },
    /// The place did not take it.
    There(io::Error),
}

impl Copies {
    /// A bucket, and its replicas.
    pub fn new(bucket: Bucket, replicas: Vec<Bucket>) -> Copies {
        let named = |i: usize| match i {
            0 => "bucket".to_owned(),
            i => format!("replica-{i}"),
        };
        Copies(Arc::new(Shared {
            places: std::iter::once(bucket)
                .chain(replicas)
                .enumerate()
                .map(|(i, bucket)| Place {
                    name: named(i),
                    bucket,
                    state: Mutex::default(),
                })
                .collect(),
            uneven: AtomicBool::new(true),
            ..Shared::default()
        }))
    }

    /// Forgets what each place was to be sent, as another server may have changed what is
    /// used since it was noted: what each lacks is to be found again.
    pub fn afresh(&self) {
        for place in &self.0.places {
            let mut state = lock(&place.state);
            state.files.clear();
            state.refused.clear();
        }
        self.0.uneven.store(true, Ordering::Relaxed);
    }

    /// How many places keep a copy beside the folder.
    pub fn len(&self) -> usize {
        self.0.places.len()
    }

    /// The folder is the only place.
    pub fn is_empty(&self) -> bool {
        self.0.places.is_empty()
    }

    /// What is known of each place, the bucket first.
    pub fn places(&self) -> Vec<PlaceView> {
        let view = |place: &Place| {
            let state = lock(&place.state);
            PlaceView {
                name: place.name.clone(),
                url: place.bucket.url(),
                usage: place.bucket.usage(),
                behind: state.files.len() + state.sending.len(),
                down: state.down.clone(),
                refused: state.refused.values().next().cloned(),
            }
        };
        self.0.places.iter().map(view).collect()
    }

    /// Whether each place answers now, its bucket is there and its keys may use it: all
    /// asked at once.
    pub fn check(&self) -> Vec<io::Result<()>> {
        std::thread::scope(|scope| {
            let asked: Vec<_> = (0..self.len())
                .map(|at| scope.spawn(move || self.ask_now(at, Bucket::check)))
                .collect();
            asked
                .into_iter()
                .map(|a| {
                    a.join()
                        .unwrap_or_else(|_| Err(io::Error::other("stopped")))
                })
                .collect()
        })
    }

    /// Whether a server may start with these places: each that answers must have its
    /// bucket and accept its keys, and one of them must answer. Those that do not answer
    /// now are given back, with why; they get what they lack once they do.
    pub fn ready(&self) -> Result<Vec<String>, String> {
        let mut away = Vec::new();
        for (place, answer) in self.0.places.iter().zip(self.check()) {
            let option = match place.name.as_str() {
                "bucket" => "--bucket",
                _ => "--bucket-replica",
            };
            match answer {
                Ok(()) => {}
                Err(e) => {
                    let why = format!("{option} {}: {e}", place.bucket.url());
                    if !silent(&e) {
                        return Err(why);
                    }
                    away.push(why);
                }
            }
        }
        match away.first() {
            Some(why) if away.len() == self.len() => Err(why.clone()),
            _ => Ok(away),
        }
    }

    /// Asks a place something, and remembers whether it answered.
    ///
    /// One that did not answer is not waited for by everyone, each as long as the first:
    /// one request at a time looks whether it is back, and the others are told that it is
    /// not.
    fn ask<T>(&self, at: usize, what: impl FnOnce(&Bucket) -> io::Result<T>) -> io::Result<T> {
        let place = &self.0.places[at];
        let looks = {
            let mut state = lock(&place.state);
            match &state.down {
                None => false,
                Some(why) if state.trying || state.since.is_some_and(|s| s.elapsed() < REST) => {
                    return Err(unasked(why));
                }
                Some(_) => {
                    state.trying = true;
                    true
                }
            }
        };
        if looks {
            let back = self.ask_now(at, Bucket::check);
            lock(&place.state).trying = false;
            if let Err(e) = back
                && silent(&e)
            {
                return Err(e);
            }
        }
        self.ask_now(at, what)
    }

    /// [`Copies::ask`], whatever it answered before.
    ///
    /// A store says it failed (HTTP 5xx) of one object its disk damaged as it does of
    /// everything when it cannot work: it is down only if it does not say it is there.
    fn ask_now<T>(&self, at: usize, what: impl FnOnce(&Bucket) -> io::Result<T>) -> io::Result<T> {
        let place = &self.0.places[at];
        let answer = what(&place.bucket);
        self.answered(at, answer.as_ref().err());
        answer
    }

    fn answered(&self, at: usize, failed: Option<&io::Error>) {
        let place = &self.0.places[at];
        let away = failed.is_some_and(|e| {
            silent(e) && !(crate::bucket::failed(e) && place.bucket.check().is_ok())
        });
        let mut state = lock(&place.state);
        match failed {
            Some(e) if away => {
                state.down = Some(e.to_string());
                state.since = Some(Instant::now());
            }
            _ if state.down.take().is_some() => {
                // What it missed meanwhile may not be in its list.
                self.0.uneven.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    fn down(&self, at: usize) -> bool {
        lock(&self.0.places[at].state).down.is_some()
    }

    /// The places in the order they are asked: the bucket, then its replicas; last,
    /// those that did not answer the last time.
    fn order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.len()).collect();
        order.sort_by_key(|at| self.down(*at));
        order
    }

    /// Notes that a place is to be sent a file; with `anew`, even if it has one of that
    /// size. False when its list is full.
    fn owes(&self, at: usize, object: &Object, anew: bool) -> bool {
        let mut state = lock(&self.0.places[at].state);
        if state.files.len() >= REMEMBERED {
            self.0.uneven.store(true, Ordering::Relaxed);
            return false;
        }
        state.removed.remove(&object.key);
        let anew = anew || state.files.get(&object.key).is_some_and(|(_, anew)| *anew);
        state
            .files
            .insert(object.key.clone(), (object.clone(), anew));
        true
    }

    /// Sends a file just received, in the folder, to a place: the bucket, or a replica
    /// while the bucket does not take it. The other places get it later. Unless `anew`,
    /// a place that has one of that size and key is not sent it again.
    pub(crate) fn send(&self, object: &Object, anew: bool) -> io::Result<()> {
        if self.is_empty() {
            self.forget(&object.key);
            return Ok(());
        }
        let size = fs::metadata(&object.path)?.len();
        let mut refused: Vec<(usize, io::Error)> = Vec::new();
        for at in self.order() {
            let taken = self.holds(at, object, size, anew).and_then(|has| {
                if !has {
                    self.ask(at, |b| b.put_object(&object.key, &object.path))?;
                }
                Ok(())
            });
            match taken {
                Ok(()) => {
                    self.forget(&object.key);
                    for other in (0..self.len()).filter(|other| *other != at) {
                        self.owes(other, object, anew);
                    }
                    return Ok(());
                }
                Err(e) => refused.push((at, e)),
            }
        }
        refused.sort_by_key(|(at, _)| *at);
        let said: Vec<String> = refused
            .iter()
            .map(|(at, e)| {
                let place = &self.0.places[*at];
                format!("{} {}: {e}", place.name, place.bucket.url())
            })
            .collect();
        Err(io::Error::other(said.join("; ")))
    }

    /// Whether a place has a copy of that size, which need not be sent; never `anew`. One
    /// it has but cannot tell of is sent again.
    fn holds(&self, at: usize, object: &Object, size: u64, anew: bool) -> io::Result<bool> {
        if anew {
            return Ok(false);
        }
        match self.ask(at, |b| b.object_size(&object.key)) {
            Ok(there) => Ok(there == Some(size)),
            Err(e) if failed(&e) && !self.down(at) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Whether the first place that answers has that object: what a replica has and the
    /// bucket lacks may be a file deleted.
    pub(crate) fn has(&self, key: &str) -> bool {
        self.order()
            .into_iter()
            .find_map(|at| self.ask(at, |b| b.object_size(key)).ok())
            .is_some_and(|size| size.is_some())
    }

    /// The size of an object, in the first place that has it.
    pub(crate) fn size(&self, key: &str) -> Option<u64> {
        self.order()
            .into_iter()
            .find_map(|at| self.ask(at, |b| b.object_size(key)).ok().flatten())
    }

    /// The files kept by their SHA-256 in the bucket and in the replicas that answer,
    /// each once with the last time it was written. An error when the bucket does not
    /// say: what it has is then not known.
    pub(crate) fn blobs(&self) -> io::Result<HashMap<String, (u64, SystemTime)>> {
        let mut out: HashMap<String, (u64, SystemTime)> = HashMap::new();
        for at in 0..self.len() {
            if at > 0 && self.down(at) {
                continue;
            }
            let listed = match self.ask(at, Bucket::list) {
                Ok(listed) => listed,
                Err(e) if at == 0 => return Err(e),
                Err(_) => continue,
            };
            for (sha256, size, written) in listed {
                out.entry(sha256)
                    .and_modify(|(_, last)| *last = (*last).max(written))
                    .or_insert((size, written));
            }
        }
        Ok(out)
    }

    /// The objects whose key starts with `prefix`, in every place that answers, with their
    /// size; and the places that do not, with why. An error when none does.
    pub fn listed(&self, prefix: &str) -> io::Result<(BTreeMap<String, u64>, Vec<String>)> {
        let mut out = BTreeMap::new();
        let mut failed = None;
        let mut away = Vec::new();
        let mut answered = self.is_empty();
        for at in self.order() {
            match self.ask(at, |b| b.objects(prefix)) {
                Ok(listed) => {
                    answered = true;
                    out.extend(listed.into_iter().map(|o| (o.key, o.size)));
                }
                Err(e) => {
                    let place = &self.0.places[at];
                    away.push(format!("{} {}: {e}", place.name, place.bucket.url()));
                    failed.get_or_insert(e);
                }
            }
        }
        match failed {
            Some(e) if !answered => Err(e),
            _ => Ok((out, away)),
        }
    }

    /// Deletes an object from the bucket, then from its replicas. A replica that does
    /// not answer keeps it until it does: the server uses it no more, so nothing brings
    /// it back, and it is deleted there with the next collection (or the next time the
    /// places are compared).
    pub(crate) fn remove(&self, key: &str) -> io::Result<()> {
        for (at, place) in self.0.places.iter().enumerate() {
            let mut state = lock(&place.state);
            state.files.remove(key);
            state.refused.remove(key);
            if state.sending.contains(key) {
                state.removed.insert(key.to_owned());
            }
            drop(state);
            if at > 0 && self.down(at) {
                continue;
            }
            match self.ask(at, |b| b.delete_object(key)) {
                Err(e) if at == 0 => return Err(e),
                // It did not answer: what it holds is compared again once it does.
                _ => {}
            }
        }
        self.forget(key);
        Ok(())
    }

    /// The files no copy of which was sound the last time they were read, by key.
    pub fn lost(&self) -> BTreeMap<String, Lost> {
        lock(&self.0.lost).clone()
    }

    pub fn is_lost(&self, key: &str) -> bool {
        lock(&self.0.lost).contains_key(key)
    }

    /// Waits until nobody puts that file in place nor removes it, then keeps others from
    /// it: who removes a file looks first at whether it has to, and one that came between
    /// the two would go with it.
    pub(crate) fn turn(&self, key: &str) -> Turn<'_> {
        let mut turns = lock(&self.0.turns);
        while turns.contains(key) {
            turns = (self.0.turned.wait(turns)).unwrap_or_else(PoisonError::into_inner);
        }
        turns.insert(key.to_owned());
        Turn {
            of: &self.0,
            key: key.to_owned(),
        }
    }

    /// Notes that no copy of a file is sound; `forget` it when it is used no more.
    pub fn lose(&self, object: &Object, why: &str) {
        let lost = Lost {
            why: why.to_owned(),
            digest: object.digest.clone(),
        };
        lock(&self.0.lost).insert(object.key.clone(), lost);
    }

    /// Whether a file said lost has a sound copy in the folder after all, received since;
    /// it is then lost no more.
    pub fn found(&self, object: &Object) -> bool {
        let sound = matches!(self.here(object, &FREELY), Ok(State::Sound));
        if sound {
            self.forget(&object.key);
        }
        sound
    }

    pub fn forget(&self, key: &str) {
        lock(&self.0.lost).remove(key);
    }

    /// The copies read and checked, then those put back, by place, since the server
    /// started.
    pub fn tallies(&self) -> [BTreeMap<String, u64>; 2] {
        [
            lock(&self.0.checked).clone(),
            lock(&self.0.repaired).clone(),
        ]
    }

    fn put_back(&self, place: &str) {
        let mut repaired = lock(&self.0.repaired);
        *repaired.entry(place.to_owned()).or_default() += 1;
    }

    /// The copy in the folder.
    fn here(&self, object: &Object, pace: &Pace) -> io::Result<State> {
        let mut file = match File::open(&object.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::Missing),
            Err(e) => return Err(e),
        };
        self.reads(FOLDER);
        match read_through(&mut file, &object.digest, pace, &mut io::sink()) {
            Ok(actual) if object.digest.is(&actual) => Ok(State::Sound),
            Ok(actual) => Ok(State::Damaged(format!(
                "its content now has the {} {actual}",
                object.digest.name()
            ))),
            Err(Through::Read(e)) if unreadable(&e) => {
                Ok(State::Damaged(format!("it cannot be read: {e}")))
            }
            Err(Through::Read(e) | Through::Write(e)) => Err(e),
        }
    }

    fn reads(&self, place: &str) {
        *lock(&self.0.checked).entry(place.to_owned()).or_default() += 1;
    }

    /// The copy in a place. One its place does not give though it answers is asked again
    /// after each of these waits, then taken for damaged: a store checks what its disk
    /// holds, and says it failed, or stops in the middle, rather than give another content.
    fn there(
        &self,
        at: usize,
        object: &Object,
        pace: &Pace,
        waits: &[Duration],
    ) -> io::Result<State> {
        let mut state = self.once(at, object, pace)?;
        for wait in waits {
            if !matches!(state, State::Unread(_)) {
                return Ok(state);
            }
            let until = Instant::now() + *wait;
            while Instant::now() < until {
                if (pace.stop)() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                std::thread::sleep(TICK);
            }
            state = self.once(at, object, pace)?;
        }
        Ok(match state {
            State::Unread(why) if self.ask_now(at, Bucket::check).is_ok() => State::Damaged(why),
            State::Unread(why) => State::Silent(why),
            state => state,
        })
    }

    /// The copy in a place, as it gives it this time. One that is down is not asked: a
    /// store is not read file after file through one that lets each wait.
    fn once(&self, at: usize, object: &Object, pace: &Pace) -> io::Result<State> {
        if let Some(why) = &lock(&self.0.places[at].state).down {
            return Ok(State::Silent(why.clone()));
        }
        let content = match self.ask(at, |b| b.content(&object.key)) {
            Ok(Some((_, content))) => content,
            Ok(None) => return Ok(State::Missing),
            Err(e) if failed(&e) && !self.down(at) => return Ok(State::Unread(e.to_string())),
            Err(e) => return Ok(State::Silent(e.to_string())),
        };
        self.reads(&self.0.places[at].name);
        let mut content = content;
        match read_through(&mut *content, &object.digest, pace, &mut io::sink()) {
            Ok(actual) if object.digest.is(&actual) => Ok(State::Sound),
            Ok(actual) => Ok(State::Damaged(actual)),
            Err(Through::Read(e) | Through::Write(e)) if (pace.stop)() => Err(e),
            Err(Through::Read(e) | Through::Write(e)) => Ok(State::Unread(e.to_string())),
        }
    }

    /// Fetches a file into the folder, from the first place that gives a sound copy of
    /// it: checked before it takes its place there. The places asked before, which lack
    /// it, hold it damaged or did not give it, are sent it.
    pub(crate) fn fetch(&self, object: &Object) -> io::Result<()> {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let (mut lacking, mut damaged) = (Vec::new(), None);
        // Those that did not give it though they answer; whether others did not answer.
        let (mut unread, mut silent) = (Vec::new(), false);
        let mut away = None;
        for at in self.order() {
            let place = &self.0.places[at];
            let said =
                |e: &dyn std::fmt::Display| format!("{} {}: {e}", place.name, place.bucket.url());
            let mut content = match self.ask(at, |b| b.content(&object.key)) {
                Ok(Some((_, content))) => content,
                Ok(None) => {
                    lacking.push(at);
                    continue;
                }
                Err(e) => {
                    match failed(&e) && !self.down(at) {
                        true => unread.push(at),
                        false => silent = true,
                    }
                    away.get_or_insert(said(&e));
                    continue;
                }
            };
            fs::create_dir_all(&object.incoming)?;
            let name = object.path.file_name().unwrap_or_default();
            let part = object.incoming.join(format!(
                ".{}.{}-{}.fetch",
                name.to_string_lossy(),
                std::process::id(),
                NUMBER.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = File::create(&part)?;
            self.reads(&place.name);
            let read = read_through(&mut *content, &object.digest, &FREELY, &mut file);
            match read {
                Ok(actual) if object.digest.is(&actual) => {
                    let _turn = self.turn(&object.key);
                    let placed = file.sync_all().and_then(|()| {
                        if let Some(dir) = object.path.parent() {
                            fs::create_dir_all(dir)?;
                        }
                        fs::rename(&part, &object.path)
                    });
                    if let Err(e) = placed {
                        let _ = fs::remove_file(&part);
                        return Err(e);
                    }
                    lock(&self.0.lost).remove(&object.key);
                    for at in lacking.into_iter().chain(unread) {
                        self.owes(at, object, true);
                    }
                    return Ok(());
                }
                Ok(actual) => {
                    lacking.push(at);
                    damaged.get_or_insert(format!(
                        "damaged in the {}: its content has the {} {actual}",
                        place.name,
                        object.digest.name()
                    ));
                }
                Err(Through::Read(e)) => {
                    unread.push(at);
                    away.get_or_insert(said(&e));
                }
                Err(Through::Write(e)) => {
                    let _ = fs::remove_file(&part);
                    return Err(e);
                }
            }
            let _ = fs::remove_file(&part);
        }
        // Those that never give it hold it damaged.
        let never = |at: &usize| {
            let state = self.there(*at, object, &FREELY, &AGAIN);
            matches!(state, Ok(State::Damaged(_) | State::Missing))
        };
        if let Some(why) = &away
            && !silent
            && unread.iter().all(never)
        {
            damaged.get_or_insert(format!("damaged: {why}"));
            away = None;
        }
        Err(match (away, damaged) {
            // It may have a sound one.
            (Some(away), _) => io::Error::other(away),
            (None, Some(damaged)) => io::Error::new(io::ErrorKind::InvalidData, damaged),
            (None, None) => io::Error::new(io::ErrorKind::NotFound, "no such file"),
        })
    }

    /// The path of a file in the folder, once its content is checked: missing there, or
    /// damaged, it is fetched from another place first. `InvalidData` when a copy is
    /// damaged and none is sound, `NotFound` when there is none at all, and another
    /// error when a place that may have it does not answer.
    pub fn checked(&self, object: &Object) -> io::Result<PathBuf> {
        let damaged = match self.here(object, &FREELY)? {
            State::Damaged(why) => Some(why),
            State::Missing => None,
            _ => {
                lock(&self.0.lost).remove(&object.key);
                return Ok(object.path.clone());
            }
        };
        let e = match self.fetch(object) {
            Ok(()) => {
                if damaged.is_some() {
                    self.put_back(FOLDER);
                }
                return Ok(object.path.clone());
            }
            Err(e) => e,
        };
        let e = match (e.kind(), damaged) {
            (io::ErrorKind::NotFound, Some(why)) => {
                io::Error::new(io::ErrorKind::InvalidData, format!("damaged: {why}"))
            }
            _ => e,
        };
        if matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::InvalidData
        ) {
            self.lose(object, &e.to_string());
        }
        Err(e)
    }

    /// Copies a file to a place, unless it has one of that size and is not sent it `anew`.
    fn even(&self, object: &Object, anew: bool, to: usize) -> Result<(), NotCopied> {
        if let Ok(here) = fs::metadata(&object.path)
            && self
                .holds(to, object, here.len(), anew)
                .map_err(NotCopied::There)?
        {
            return Ok(());
        }
        self.copy(object, to)
    }

    /// Copies a file to a place, from the folder or else from another place, checked as
    /// it goes: the place never gets a damaged one.
    fn copy(&self, object: &Object, to: usize) -> Result<(), NotCopied> {
        let (mut certain, mut why) = (true, None);
        let mut damaged = Vec::new();
        let sources =
            std::iter::once(None).chain(self.order().into_iter().filter(|at| *at != to).map(Some));
        for source in sources {
            let opened = match source {
                None => File::open(&object.path)
                    .and_then(|f| Ok(Some((Some(f.metadata()?.len()), Box::new(f) as Box<_>))))
                    .or_else(|e| match e.kind() {
                        io::ErrorKind::NotFound => Ok(None),
                        _ => Err(e),
                    }),
                Some(at) => self.ask(at, |b| b.content(&object.key)),
            };
            let (size, mut content): Content = match opened {
                Ok(Some(content)) => content,
                Ok(None) => continue,
                Err(e) => {
                    certain = false;
                    why.get_or_insert(e.to_string());
                    continue;
                }
            };
            let Some(size) = size.or(object.size) else {
                certain = false;
                why.get_or_insert("of a size its place does not say".to_owned());
                continue;
            };
            let wrong = Arc::default();
            let mut sound = Sound {
                inner: &mut *content,
                digest: &object.digest,
                hasher: Some(object.digest.hasher()),
                left: size,
                wrong: Arc::clone(&wrong),
            };
            // An empty one is known at once.
            let sent = match size {
                0 => sound.ends(),
                _ => Ok(()),
            }
            .and_then(|()| {
                let bucket = &self.0.places[to].bucket;
                bucket.put_content(&object.key, &mut sound, size)
            });
            let Err(e) = sent else {
                self.answered(to, None);
                // Their copy is not sound: this one is.
                for source in damaged {
                    match source {
                        Some(at) => {
                            self.owes(at, object, true);
                        }
                        None => {
                            if self.fetch(object).is_ok() {
                                self.put_back(FOLDER);
                            }
                        }
                    }
                }
                return Ok(());
            };
            let Some(wrong) = lock(&wrong).take() else {
                self.answered(to, Some(&e));
                return Err(NotCopied::There(e));
            };
            if wrong.kind() == io::ErrorKind::InvalidData {
                damaged.push(source);
            } else {
                certain = false;
                why.get_or_insert(wrong.to_string());
            }
        }
        Err(NotCopied::NoSource {
            certain,
            why: why.unwrap_or_else(|| match damaged.is_empty() {
                true => "no copy of it".to_owned(),
                false => "every copy of it is damaged".to_owned(),
            }),
        })
    }

    /// Reads every copy of a file, at that pace, and with `repair` puts back those that
    /// are damaged or missing from a sound one. The folder is a cache when there is a
    /// bucket: a file it lacks is then not missing there. Interrupted when told to stop.
    pub fn examine(&self, object: &Object, repair: bool, pace: &Pace) -> io::Result<Examined> {
        let here = match self.here(object, pace) {
            Err(e) if (pace.stop)() => return Err(e),
            Err(e) => State::Silent(e.to_string()),
            Ok(state) => state,
        };
        let mut states = vec![(None, here)];
        for at in 0..self.len() {
            states.push((Some(at), self.once(at, object, pace)?));
        }
        // With a sound copy, one taken for damaged too soon is only sent again.
        let waits = match states.iter().any(|(_, s)| *s == State::Sound) {
            true => &[Duration::ZERO][..],
            false => &AGAIN,
        };
        for (at, state) in &mut states {
            if let (Some(at), State::Unread(_)) = (at, &state) {
                *state = self.there(*at, object, pace, waits)?;
            }
        }
        let word = |state: &State| match state {
            State::Damaged(_) => "damaged",
            _ => "missing",
        };
        let name = |at: &Option<usize>| match at {
            Some(at) => self.0.places[*at].name.clone(),
            None => FOLDER.to_owned(),
        };
        let mut out = Examined {
            verdict: Verdict::Sound,
            repaired: Vec::new(),
            unrepaired: Vec::new(),
        };
        let some_sound = states.iter().any(|(_, s)| *s == State::Sound);
        for (at, state) in &states {
            match state {
                State::Sound => {}
                State::Missing if at.is_none() && !self.is_empty() => {}
                State::Silent(why) | State::Unread(why) => {
                    out.unrepaired.push((name(at), why.clone()));
                }
                _ if !some_sound || !repair => {
                    out.unrepaired.push((name(at), word(state).to_owned()));
                }
                _ => {
                    let put_back = match at {
                        None => self.fetch(object).map_err(|e| e.to_string()),
                        Some(at) => self.copy(object, *at).map_err(|e| match e {
                            NotCopied::There(e) => e.to_string(),
                            NotCopied::NoSource { why, .. } => why,
                        }),
                    };
                    match put_back {
                        Ok(()) => {
                            self.put_back(&name(at));
                            out.repaired.push((name(at), word(state)));
                        }
                        Err(why) => out
                            .unrepaired
                            .push((name(at), format!("{}, not put back: {why}", word(state)))),
                    }
                }
            }
        }
        if some_sound {
            self.forget(&object.key);
            return Ok(out);
        }
        let said: Vec<String> = out
            .unrepaired
            .iter()
            .map(|(place, why)| format!("{place}: {why}"))
            .collect();
        let said = said.join(", ");
        out.verdict = if states.iter().any(|(_, s)| matches!(s, State::Silent(_))) {
            Verdict::Unknown(said)
        } else {
            self.lose(object, &said);
            let damaged = states.iter().any(|(_, s)| matches!(s, State::Damaged(_)));
            Verdict::Lost { damaged, why: said }
        };
        Ok(out)
    }

    /// Sends a place the files it lacks as they come to its list, until told to stop.
    /// One that does not answer, or takes none of some files, is tried again a second
    /// later, then less and less often, thirty seconds apart at most.
    pub fn serve(&self, to: usize, stop: &dyn Fn() -> bool) {
        let (mut wait, mut next) = (FIRST, Instant::now());
        while !stop() {
            std::thread::sleep(TICK);
            if Instant::now() < next {
                continue;
            }
            // One that answers but refuses what it is sent waits as long.
            let (failed, sent) = if self.down(to) {
                (self.ask_now(to, Bucket::check).is_err(), false)
            } else {
                match self.send_some(to) {
                    None => continue,
                    Some(some) => (!some, some),
                }
            };
            if failed {
                next = Instant::now() + wait;
                wait = (wait * 2).min(LONGEST);
            } else if sent {
                wait = FIRST;
            }
        }
    }

    /// Sends a place the next files of its list, several at once; whether it took one at
    /// least (or none was to be sent after all), none when its list is empty.
    fn send_some(&self, to: usize) -> Option<bool> {
        let place = &self.0.places[to];
        let some: Vec<(Object, bool)> = {
            let mut state = lock(&place.state);
            let after = (Bound::Excluded(state.last.clone()), Bound::Unbounded);
            let next = state.files.range::<String, _>(after).map(|(key, _)| key);
            let mut keys: Vec<String> = next.take(TOGETHER).cloned().collect();
            if keys.is_empty() {
                keys = state.files.keys().take(TOGETHER).cloned().collect();
            }
            state.last = keys.last().cloned().unwrap_or_default();
            let mut some = Vec::new();
            for key in keys {
                some.extend(state.files.remove(&key));
                state.sending.insert(key);
            }
            some
        };
        if some.is_empty() {
            return None;
        }
        let copied: Vec<Result<(), NotCopied>> = std::thread::scope(|scope| {
            let sent: Vec<_> = some
                .iter()
                .map(|(object, anew)| scope.spawn(move || self.even(object, *anew, to)))
                .collect();
            sent.into_iter()
                .map(|s| {
                    s.join().unwrap_or_else(|_| {
                        Err(NotCopied::There(io::Error::other("the copy stopped")))
                    })
                })
                .collect()
        });
        let mut taken = false;
        for ((object, anew), copied) in some.into_iter().zip(copied) {
            let mut state = lock(&place.state);
            state.sending.remove(&object.key);
            let removed = state.removed.remove(&object.key);
            match copied {
                Ok(()) => {
                    taken = true;
                    state.refused.remove(&object.key);
                }
                Err(NotCopied::There(e)) => {
                    // Unless it was removed, or received again, meanwhile.
                    if !removed {
                        state.refused.insert(object.key.clone(), e.to_string());
                        state
                            .files
                            .entry(object.key.clone())
                            .or_insert((object, anew));
                    }
                    continue;
                }
                // Found again when the places are compared, as long as it is used.
                Err(NotCopied::NoSource { certain, why }) => {
                    taken = true;
                    state.refused.remove(&object.key);
                    if certain && !removed {
                        drop(state);
                        self.lose(&object, &why);
                    }
                    continue;
                }
            }
            drop(state);
            if removed {
                let _ = self.ask(to, |b| b.delete_object(&object.key));
            }
        }
        Some(taken)
    }

    /// Whether a place may lack files that nothing says it lacks (asked once: the answer
    /// is then that it does not).
    pub fn uneven(&self) -> bool {
        self.0.uneven.swap(false, Ordering::Relaxed)
    }

    /// Compares what the places that answer hold with the files the server uses, and
    /// notes what each lacks, to be sent it. `never_removed` gives the object of a key
    /// the server never deletes, though nothing says it uses it. What a replica alone
    /// has, that the server uses no more and that is older than `grace`, was deleted
    /// while the replica was down: it is deleted there too.
    ///
    /// `known` keeps, from one call to the next, the copies read because two places
    /// listed them differently, and found sound.
    pub fn level(
        &self,
        used: &BTreeMap<String, Object>,
        never_removed: &dyn Fn(&str) -> Option<Object>,
        grace: Duration,
        known: &mut HashSet<(usize, String, Option<String>)>,
    ) {
        type Held = HashMap<String, Listed>;
        let held: Vec<Option<Held>> = (0..self.len())
            .map(|at| {
                let mut listed = self.ask(at, |b| b.objects("blobs/")).ok()?;
                listed.extend(self.ask(at, |b| b.objects("registry/")).ok()?);
                Some(listed.into_iter().map(|o| (o.key.clone(), o)).collect())
            })
            .collect();
        let answered = || {
            held.iter()
                .enumerate()
                .filter_map(|(at, h)| Some((at, h.as_ref()?)))
        };
        // What the server never removes, found in one place or another.
        let mut found: BTreeMap<String, Object> = BTreeMap::new();
        for (_, held) in answered() {
            for key in held.keys().filter(|key| !used.contains_key(*key)) {
                if let Some(object) = never_removed(key) {
                    found.insert(key.clone(), object);
                }
            }
        }
        let mut full = BTreeSet::new();
        for object in used.values().chain(found.values()) {
            let copies: Vec<(usize, Option<&Listed>)> = answered()
                .map(|(at, held)| (at, held.get(&object.key)))
                .collect();
            // Two copies under one key that is not made from the content: the same?
            let differ = !object.addressed() && {
                let mut tags = copies.iter().filter_map(|(_, c)| Some(&(*c)?.etag));
                let first = tags.next();
                tags.any(|tag| Some(tag) != first || tag.is_none())
            };
            for (at, copy) in copies {
                if full.contains(&at) {
                    continue;
                }
                let lacks = match copy {
                    // The names some stores list are not quite those they were given.
                    None => {
                        object.addressed()
                            || matches!(self.ask(at, |b| b.object_size(&object.key)), Ok(None))
                    }
                    Some(copy) if object.size.is_some_and(|s| s != copy.size) => true,
                    Some(copy) if differ => {
                        let seen = (at, copy.key.clone(), copy.etag.clone());
                        !known.contains(&seen)
                            && match self.there(at, object, &FREELY, &AGAIN) {
                                Ok(State::Sound) => {
                                    known.insert(seen);
                                    false
                                }
                                Ok(State::Damaged(_) | State::Missing) => true,
                                _ => false,
                            }
                    }
                    Some(_) => false,
                };
                if lacks && !self.owes(at, object, true) {
                    full.insert(at);
                }
            }
        }
        self.leftovers(&held, used, never_removed, grace);
    }

    /// Deletes from each replica what the bucket no longer has and the server no longer
    /// uses. The files kept by their SHA-256 go with the collection.
    fn leftovers(
        &self,
        held: &[Option<HashMap<String, Listed>>],
        used: &BTreeMap<String, Object>,
        never_removed: &dyn Fn(&str) -> Option<Object>,
        grace: Duration,
    ) {
        let Some(Some(first)) = held.first() else {
            return;
        };
        let Some(old) = SystemTime::now().checked_sub(grace) else {
            return;
        };
        for (at, held) in held.iter().enumerate().skip(1) {
            for copy in held.iter().flatten().map(|(_, copy)| copy) {
                if copy.key.starts_with("registry/")
                    && copy.written < old
                    && !first.contains_key(&copy.key)
                    && !used.contains_key(&copy.key)
                    && never_removed(&copy.key).is_none()
                    && matches!(self.ask(0, |b| b.object_size(&copy.key)), Ok(None))
                {
                    let _ = self.ask(at, |b| b.delete_object(&copy.key));
                }
            }
        }
    }
}
