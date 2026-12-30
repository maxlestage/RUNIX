//! The folders a job keeps (`cache: { directories }`), shared through the server: before
//! the job, the archive of its key the server keeps (or else its newest), of its branch
//! or else of its fallback branch, is fetched, only the pieces this machine has not;
//! once it passed, the pieces the server has not of the archive it kept are sent, unless
//! the server had that archive already. Never sent for a pull request from a fork, whose
//! jobs only read them. On the server they are encrypted with the key of their
//! repository the server gives with the job (AES-256-GCM): encrypted here before they
//! are sent, opened here once fetched; without that key they are not shared.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::protocol::{Ahead, Assignment, FolderArchive, SealedPiece, Task};
use crate::{Client, Error};
use runix_executor::folders::{self, Archive, Meta};
use runix_executor::pieces::{Piece, Pieces};
use runix_secrets::pieces::Sealer;

/// Pieces that travel at once.
const TOGETHER: usize = 8;
/// One of them starts a piece that often at most: with the others, half the requests a
/// second the server takes from an address, which the agent has other uses for.
const PACE: Duration = Duration::from_millis(80);
/// The longest list of pieces.
const LIST: u64 = 64 << 20;

/// What was learned before the job, for after it.
pub(crate) struct Shared {
    place: PathBuf,
    meta: Meta,
    /// What the server keeps for the job, and whether it is of this very key and branch.
    on_server: Vec<SealedPiece>,
    same: bool,
    read_only: bool,
    /// With the key of the folders of its repository on the server.
    sealer: Option<Sealer>,
}

fn megabytes(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{:.1} kB", bytes as f64 / 1e3)
    } else {
        format!("{:.1} MB", bytes as f64 / 1e6)
    }
}

/// What `of` tells for each item, in their order, several at once; the first error. With
/// `pace`, for requests to the server: not too many a second, and one more try, later,
/// of what a server that restarts or has too much to do did not answer.
pub(crate) fn each<I: Sync, T: Send>(
    items: &[I],
    pace: bool,
    of: impl Fn(&I) -> Result<T, Error> + Sync,
) -> Result<Vec<T>, Error> {
    let next = AtomicUsize::new(0);
    let done = Mutex::new((Vec::new(), None));
    std::thread::scope(|scope| {
        for _ in 0..TOGETHER.min(items.len()) {
            scope.spawn(|| {
                loop {
                    let began = Instant::now();
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(at) else { return };
                    let mut result = of(item);
                    for wait in [1, 4] {
                        if pace && matches!(result, Err(Error::Unreachable(_))) {
                            std::thread::sleep(Duration::from_secs(wait));
                            result = of(item);
                        }
                    }
                    let Ok(mut done) = done.lock() else { return };
                    match result {
                        Ok(made) => done.0.push((at, made)),
                        Err(e) => {
                            // The others stop there.
                            next.store(items.len(), Ordering::Relaxed);
                            done.1.get_or_insert(e);
                            return;
                        }
                    }
                    drop(done);
                    if pace {
                        std::thread::sleep(PACE.saturating_sub(began.elapsed()));
                    }
                }
            });
        }
    });
    let (mut made, failed) = done
        .into_inner()
        .map_err(|_| Error::Refused(0, "a thread stopped".into()))?;
    if let Some(e) = failed {
        return Err(e);
    }
    made.sort_by_key(|(at, _)| *at);
    Ok(made.into_iter().map(|(_, made)| made).collect())
}

fn refused(why: String) -> Error {
    Error::Refused(0, why)
}

/// The pieces of an archive the server keeps.
fn list(client: &Client, task: Task, archive: &FolderArchive) -> Result<Vec<SealedPiece>, Error> {
    let bytes = client.folder_file(task, &archive.sha256, LIST)?;
    serde_json::from_slice(&bytes).map_err(|e| refused(format!("the list of its pieces: {e}")))
}

/// The archive `of` the server keeps, in `cache`: the pieces that are not there fetched.
/// It, and the bytes that came.
fn fetch(
    client: &Client,
    task: Task,
    sealer: &Sealer,
    cache: &Path,
    meta: &Meta,
    of: &[SealedPiece],
) -> Result<(Archive, u64), Error> {
    let here = Pieces::of(cache);
    let known: HashMap<String, String> = here
        .ids()
        .into_iter()
        .map(|id| (sealer.name(&id), id))
        .collect();
    let damaged: HashSet<&str> = here
        .missing(
            of.iter()
                .filter_map(|p| known.get(&p.name))
                .map(String::as_str),
        )
        .into_iter()
        .collect();
    let mut have: HashMap<&str, Piece> = HashMap::new();
    let mut wanted: Vec<&SealedPiece> = Vec::new();
    let mut seen = HashSet::new();
    for piece in of.iter().filter(|p| seen.insert(p.name.as_str())) {
        match known
            .get(&piece.name)
            .filter(|id| !damaged.contains(id.as_str()))
        {
            Some(id) => {
                let kept = here.kept(id).map_err(refused)?;
                have.insert(&piece.name, kept);
            }
            None => wanted.push(piece),
        }
    }
    let came = each(&wanted, true, |piece| {
        let sealed = client.folder_file(task, &piece.sha256, piece.size)?;
        let made = sealer
            .open(&sealed)
            .and_then(|bytes| here.adopt(&bytes))
            .map_err(refused)?;
        if sealer.name(&made.id) != piece.name {
            return Err(refused(format!(
                "a piece is not the one named {}",
                piece.name
            )));
        }
        Ok((made, sealed.len() as u64))
    })?;
    let size = came.iter().map(|(_, size)| size).sum();
    for (piece, (made, _)) in wanted.iter().zip(came) {
        have.insert(&piece.name, made);
    }
    let pieces = of.iter().filter_map(|p| have.get(p.name.as_str()).cloned());
    Ok((
        Archive {
            meta: meta.clone(),
            pieces: pieces.collect(),
        },
        size,
    ))
}

/// What was fetched for jobs before they were given: where, and the bytes that came. Said
/// in their logs.
static AHEAD: Mutex<Vec<(PathBuf, Task, u64)>> = Mutex::new(Vec::new());

/// Fetches the folders of a job this agent will most likely be given; what to say of it, if
/// anything came.
pub(crate) fn ahead(client: &Client, job: &Ahead, cache: &Path) -> Result<Option<String>, Error> {
    let sealer = Sealer::new(&job.folders_key.0).map_err(refused)?;
    // Which key it will ask for is only known with its files: the newest until then, that
    // has most of its pieces.
    let Some(found) = client.folders(job.task, "")? else {
        return Ok(None);
    };
    let into = folders::place(cache, &job.job, found.branch.as_deref());
    // Only a guess: never at the price of the room of the jobs.
    let free = runix_runner_agent::system::disk(cache.parent().unwrap_or(cache));
    if free.is_some_and(|disk| found.size > disk.available / 4) {
        return Ok(None);
    }
    let _used = runix_executor::room::using(cache);
    let of = list(client, job.task, &found)?;
    let (archive, came) = fetch(client, job.task, &sealer, cache, &found.meta, &of)?;
    if came == 0 {
        return Ok(None);
    }
    folders::adopt(&into, &archive).map_err(refused)?;
    if let Ok(mut ahead) = AHEAD.lock() {
        // Those of jobs that went elsewhere are of no use.
        if ahead.len() >= 100 {
            ahead.remove(0);
        }
        ahead.push((cache.to_owned(), job.task, came));
    }
    Ok(Some(format!(
        "{} · {}: {} of the folders it keeps fetched before it comes",
        job.pipeline,
        job.job,
        megabytes(came)
    )))
}

pub(crate) fn before(
    client: &Client,
    assignment: &Assignment,
    project: &Path,
    cache: &Path,
    say: &dyn Fn(String),
) -> Option<Shared> {
    let (job, task) = (&assignment.job.id, assignment.task);
    let folders = assignment.job.folders.as_ref()?;
    let meta = folders::key(&assignment.job, project)?;
    let mut shared = Shared {
        place: folders::place(cache, job, folders.branch.as_deref()),
        meta,
        on_server: Vec::new(),
        same: false,
        read_only: folders.read_only,
        sealer: assignment
            .folders_key
            .as_ref()
            .and_then(|key| Sealer::new(&key.0).ok()),
    };
    let Some(sealer) = &shared.sealer else {
        say("shared cache: the server gave no key for the folders of this repository: they are not shared".into());
        return Some(shared);
    };
    let found = match client.folders(task, &shared.meta.key) {
        Ok(Some(found)) => found,
        Ok(None) => return Some(shared),
        Err(e) => {
            say(format!("shared cache: the folders were not asked for: {e}"));
            return Some(shared);
        }
    };
    // What was made in another image is of no use here.
    if found.meta.image != shared.meta.image {
        return Some(shared);
    }
    // Of another branch (the fallback), it is kept again for this one.
    let own = found.branch == folders.branch;
    let into = folders::place(cache, job, found.branch.as_deref());
    let mut from = found.machine.clone().unwrap_or("another machine".into());
    if let Some(branch) = found.branch.as_deref().filter(|_| !own) {
        from.push_str(&format!(" for branch {branch}"));
    }
    let fetched = list(client, task, &found).and_then(|of| {
        shared.same = found.meta.key == shared.meta.key && own;
        shared.on_server = of;
        // This machine has the very key, and the server another one.
        if found.meta.key != shared.meta.key
            && folders::archive(&shared.place, &shared.meta.key).is_some()
        {
            return Ok(None);
        }
        let (archive, came) = fetch(client, task, sealer, cache, &found.meta, &shared.on_server)?;
        // This machine has it already.
        if came == 0 && folders::archive(&into, &found.meta.key).as_ref() == Some(&archive) {
            return Ok(None);
        }
        folders::adopt(&into, &archive).map_err(refused)?;
        Ok(Some(came))
    });
    if let Ok(mut ahead) = AHEAD.lock()
        && let Some(at) = ahead.iter().position(|(c, t, _)| c == cache && *t == task)
    {
        let came = ahead.remove(at).2;
        say(format!(
            "shared cache: {} of the folders of this job were fetched while it waited for those before it",
            megabytes(came)
        ));
    }
    match fetched {
        Ok(None) => {}
        Ok(Some(came)) => say(format!(
            "shared cache: the server keeps the folders of this job (key {}, kept by {from}, {}): fetched and decrypted{}",
            found.meta.key,
            megabytes(found.size),
            if came < found.size {
                format!(", {} of it: the rest was here", megabytes(came))
            } else {
                String::new()
            }
        )),
        Err(e) => {
            // The server has them no longer (one of their files was lost): sent again,
            // once made here.
            if matches!(e, Error::Refused(404, _)) {
                shared.same = false;
            }
            say(format!("shared cache: the folders were not fetched: {e}"));
        }
    }
    Some(shared)
}

/// Once the job passed: the archive it kept, sent to the server.
pub(crate) fn after(
    client: &Client,
    task: Task,
    shared: &Shared,
    cache: &Path,
    say: &dyn Fn(String),
) {
    let Some(sealer) = &shared.sealer else { return };
    if shared.read_only {
        return;
    }
    let Some(archive) = folders::archive(&shared.place, &shared.meta.key) else {
        return;
    };
    let names: Vec<String> = archive.pieces.iter().map(|p| sealer.name(&p.id)).collect();
    if shared.same && names.iter().eq(shared.on_server.iter().map(|p| &p.name)) {
        return;
    }
    match send(client, task, shared, sealer, cache, &archive, &names) {
        Ok((size, sent, forgotten)) => {
            say(format!(
                "shared cache: the folders of key {} sent to the server ({}{}, encrypted with the key of the repository), for the other machines",
                shared.meta.key,
                megabytes(size),
                if sent < size {
                    format!(", {} of it: it had the rest", megabytes(sent))
                } else {
                    String::new()
                }
            ));
            for gone in forgotten {
                say(format!("shared cache: the server forgot {gone}"));
            }
        }
        Err(e) => say(format!("shared cache: the folders were not sent: {e}")),
    }
}

/// Sends the pieces of `archive` the server has not, then their list; what they take
/// there, the bytes that went, and what the server forgot for them.
fn send(
    client: &Client,
    task: Task,
    shared: &Shared,
    sealer: &Sealer,
    cache: &Path,
    archive: &Archive,
    names: &[String],
) -> Result<(u64, u64, Vec<String>), Error> {
    let here = Pieces::of(cache);
    let seal = |id: &str| {
        here.read(id)
            .and_then(|bytes| sealer.seal(&bytes))
            .map_err(refused)
    };
    // What the server said it has needs no encryption to be named.
    let known: HashMap<&str, &SealedPiece> = shared
        .on_server
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let all: Vec<(&Piece, &String)> = archive.pieces.iter().zip(names).collect();
    let sealed: Vec<SealedPiece> = each(&all, false, |(piece, name)| {
        if let Some(known) = known.get(name.as_str()) {
            return Ok((*known).clone());
        }
        let bytes = seal(&piece.id)?;
        Ok(SealedPiece {
            name: (*name).clone(),
            sha256: runix_artifacts::sha256_of_bytes(&bytes),
            size: bytes.len() as u64,
        })
    })?;
    let ids: HashMap<&str, &str> = sealed
        .iter()
        .zip(&archive.pieces)
        .map(|(sealed, piece)| (sealed.sha256.as_str(), piece.id.as_str()))
        .collect();
    let size = {
        let mut seen = HashSet::new();
        let each = sealed.iter().filter(|p| seen.insert(p.sha256.as_str()));
        each.map(|p| p.size).sum()
    };
    let list = serde_json::to_vec(&sealed).map_err(|e| refused(e.to_string()))?;
    let sha256 = runix_artifacts::sha256_of_bytes(&list);
    let mut asked: Vec<String> = ids.keys().map(|sha| (*sha).to_owned()).collect();
    asked.push(sha256.clone());
    let mut sent = 0;
    let mut again = true;
    loop {
        let missing = client.missing(&asked)?;
        sent += each(&missing, true, |sha| match ids.get(sha.as_str()) {
            Some(id) => client.upload_bytes(sha, seal(id)?),
            None if *sha == sha256 => client.upload_bytes(sha, list.clone()).map(|_| 0),
            None => Err(refused(format!(
                "the server asked for an unknown file {sha}"
            ))),
        })?
        .iter()
        .sum::<u64>();
        let kept = client.keep_folders(
            task,
            &FolderArchive {
                meta: archive.meta.clone(),
                sha256: sha256.clone(),
                size,
                machine: None,
                branch: None,
            },
        );
        match kept {
            // One it had went meanwhile: asked again, once.
            Err(Error::Refused(409, _)) if again => again = false,
            kept => return Ok((size, sent, kept?)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_at_once_come_in_order_and_an_error_stops_the_others() {
        let items: Vec<usize> = (0..100).collect();
        assert_eq!(each(&items, false, |i| Ok(*i)).unwrap(), items);
        assert!(each(&[], true, |_: &usize| Ok(())).unwrap().is_empty());
        let begun = AtomicUsize::new(0);
        let failed = each(&items, false, |i| {
            begun.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(5));
            if *i == 3 {
                Err(refused("no".into()))
            } else {
                Ok(())
            }
        });
        assert!(matches!(failed, Err(Error::Refused(0, _))));
        assert!(begun.load(Ordering::Relaxed) < 50);
    }

    #[test]
    fn what_a_server_does_not_answer_is_asked_again() {
        let tries = AtomicUsize::new(0);
        let got = each(&[1], true, |i| {
            match tries.fetch_add(1, Ordering::Relaxed) {
                0 => Err(Error::Unreachable("429".into())),
                _ => Ok(*i),
            }
        });
        assert_eq!(got.unwrap(), [1]);
    }
}
