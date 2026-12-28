//! The upkeep of the files the server keeps, wherever their copies are (its folder, its
//! bucket, the replicas of the bucket: [`runix_artifacts::Copies`]):
//!
//! - each place is sent what it lacks as it comes; what every place holds is compared
//!   with what the server uses when it starts, when a place answers again and at every
//!   collection ([`tend`]);
//! - `runix artifacts check` reads every copy of every file, and with `--repair` puts
//!   back those damaged or missing from a sound one ([`check`], [`repair`]);
//! - the same is done all along, slowly, so that a damaged copy is found while a sound
//!   one is left ([`patrol`]).
//!
//! A file no copy of which is sound is lost: an alert says so as long as something uses
//! it. The archives of folders that need it are forgotten instead, and its copies
//! deleted: the next job sends what the server no longer has.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use runix_artifacts::{Examined, Object, Pace, Recorded, Verdict};
use runix_registry::{maven, npm, oci};
use runix_runner::protocol::{self, StoreCopy};
use serde::{Deserialize, Serialize};

use crate::{Server, Shared, refuse, retention};

/// How often the threads of the upkeep look at whether there is something to do.
const TICK: Duration = Duration::from_millis(500);
/// How many files are looked at before what the server uses is asked again.
const TOGETHER: usize = 200;
/// A file counts for that many bytes at least, in the rate of the background check: a
/// store of many small files is not read faster than its places can answer.
const LEAST: u64 = 64 << 10;

/// A file the server uses.
pub(crate) struct Used {
    pub object: Object,
    /// What uses it, in words.
    pub by: Vec<String>,
    /// Only the folders the jobs keep need it: they can do without.
    cache: bool,
    /// Another content may take its place (the metadata of a Maven repository).
    replaced: bool,
}

/// What is known of the upkeep, kept over a restart (`store-check.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Known {
    /// When the last background check began and ended, in seconds since 1970.
    #[serde(default)]
    pub began: u64,
    #[serde(default)]
    pub ended: u64,
    /// The last file it looked at; none when it is not under way.
    #[serde(default)]
    pub at: Option<String>,
    /// How many files it looked at.
    #[serde(default)]
    pub files: u64,
    /// The files used that no copy can give back.
    #[serde(default)]
    pub lost: BTreeMap<String, LostFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LostFile {
    pub why: String,
    pub by: Vec<String>,
}

fn file(server: &Server) -> PathBuf {
    server.config.data.join("store-check.json")
}

/// What was written down of the upkeep before the server started.
pub(crate) fn known(data: &std::path::Path) -> Known {
    std::fs::read(data.join("store-check.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Changes what is known, and writes it down.
fn note(server: &Server, change: impl FnOnce(&mut Known)) {
    let Ok(mut known) = server.upkeep.lock() else {
        return;
    };
    change(&mut known);
    if let Ok(json) = serde_json::to_vec_pretty(&*known) {
        let path = file(server);
        let partial = path.with_extension("json.part");
        if std::fs::write(&partial, json).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
    }
}

/// The blobs a manifest of the container registry needs, by the digest of the manifest:
/// a manifest never changes.
pub(crate) type Layers = Arc<std::sync::Mutex<HashMap<String, Arc<Vec<String>>>>>;

fn layers(server: &Server, image: &oci::Stored) -> Arc<Vec<String>> {
    let Ok(mut known) = server.layers.lock() else {
        return Arc::default();
    };
    if let Some(blobs) = known.get(&image.digest) {
        return blobs.clone();
    }
    let sha256 = crate::oci::hex_of(&image.digest);
    let read = server
        .registry_files
        .read(&crate::oci::blob_path(&image.digest), Some(sha256));
    let manifest = read
        .ok()
        .and_then(|bytes| oci::manifest(&bytes, Some(&image.media_type)).ok());
    // Not readable now: asked again the next time.
    let Some(manifest) = manifest else {
        return Arc::default();
    };
    let blobs = Arc::new(manifest.blobs);
    known.insert(image.digest.clone(), blobs.clone());
    blobs
}

/// Every file the server uses, by the key of its copies. Not on a thread that answers
/// requests: it may read some.
pub(crate) fn used(server: &Server) -> BTreeMap<String, Used> {
    let mut out: BTreeMap<String, Used> = BTreeMap::new();
    let mut add = |object: Object, by: String, cache: bool| {
        out.entry(object.key.clone())
            .and_modify(|known| {
                known.object.size = known.object.size.or(object.size);
                known.cache &= cache;
                known.by.push(by.clone());
            })
            .or_insert_with(|| Used {
                object,
                by: vec![by],
                cache,
                replaced: false,
            });
    };
    let store = &server.store;
    let sha256 = |s: &str| Recorded::Sha256(s.to_owned());
    let mut packages: Vec<(String, Recorded, Option<u64>, String)> = Vec::new();
    let (images, metadata, artifacts) = {
        let inner = server.inner.blocking_lock();
        // Their files, of all the pipelines kept, are gone through once nobody waits.
        let artifacts: Vec<(String, runix_artifacts::Files)> = inner
            .pipelines
            .iter()
            .flat_map(|p| {
                p.jobs
                    .iter()
                    .zip(&p.plan.jobs)
                    .map(move |(j, l)| (p.id, j, l))
            })
            .flat_map(|(id, job, planned)| {
                let by = move |name: &str| format!("#{id} {}/{name}", planned.id);
                job.artifacts
                    .iter()
                    .map(move |a| (by(&a.name), a.files.clone()))
            })
            .collect();
        for release in &inner.releases {
            for asset in release.assets.iter().filter(|a| valid(&a.sha256)) {
                let by = format!(
                    "release {}: {}/{}",
                    release.version, asset.artifact, asset.path
                );
                add(store.object(&asset.sha256, Some(asset.size)), by, false);
            }
            if let Some(list) = release.dependencies.as_ref().and_then(|d| d.list.as_ref()) {
                let by = format!("release {}: the packages of its commit", release.version);
                add(store.object(list, None), by, false);
            }
        }
        for c in &inner.crates {
            let (name, version) = (&c.entry.name, c.entry.vers.to_string());
            packages.push((
                crate::registry::file(name, &version),
                sha256(&c.entry.cksum),
                None,
                format!("cargo {name}@{version}"),
            ));
        }
        for package in &inner.npm {
            for (version, manifest) in &package.versions {
                let integrity = manifest
                    .pointer("/dist/integrity")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let name = &package.name;
                packages.push((
                    crate::npm::tarball_path(name, &npm::tarball_name(name, version)),
                    crate::npm::recorded(integrity),
                    None,
                    format!("npm {name}@{version}"),
                ));
            }
        }
        for f in &inner.pypi {
            packages.push((
                crate::pypi::file_path(&f.filename),
                sha256(&f.sha256),
                Some(f.size),
                format!("pypi {}", f.filename),
            ));
        }
        for f in &inner.generic {
            packages.push((
                crate::generic::file_path(&f.package, &f.version, &f.file),
                sha256(&f.sha256),
                Some(f.size),
                format!("generic {}@{}/{}", f.package, f.version, f.file),
            ));
        }
        for g in &inner.gems {
            packages.push((
                crate::rubygems::file_path(&g.file_name()),
                sha256(&g.sha256),
                Some(g.size),
                format!("gem {}", g.full_name()),
            ));
        }
        for p in &inner.nuget {
            packages.push((
                crate::nuget::file_path(&p.file_name()),
                sha256(&p.sha256),
                Some(p.size),
                format!("nuget {} {}", p.id, p.version),
            ));
        }
        let mut metadata = HashSet::new();
        for f in inner.maven.values() {
            let kept = crate::maven::file_path(&f.path);
            if matches!(maven::kind(&f.path), Ok(maven::Kind::Metadata)) {
                metadata.insert(kept.clone());
            }
            packages.push((
                kept,
                sha256(&f.checksums.sha256),
                Some(f.size),
                format!("maven {}", f.path),
            ));
        }
        (inner.images.clone(), metadata, artifacts)
    };
    for (by, files) in artifacts {
        for file in files.iter().filter(|f| valid(&f.sha256)) {
            let by = format!("{by}: {}", file.path);
            add(store.object(&file.sha256, Some(file.size)), by, false);
        }
    }
    for image in &images {
        let by = format!("container image {}@{}", image.repository, image.digest);
        let manifest = std::iter::once((&image.digest, Some(image.size)));
        let layers = layers(server, image);
        for (digest, size) in manifest.chain(layers.iter().map(|l| (l, None))) {
            packages.push((
                crate::oci::blob_path(digest),
                sha256(crate::oci::hex_of(digest)),
                size,
                by.clone(),
            ));
        }
    }
    let mut replaced = Vec::new();
    for (path, digest, size, by) in packages {
        // A path of a registry is one of a file: it was kept under it.
        if let Ok(object) = server.registry_files.object(&path, digest, size) {
            if metadata.contains(&path) {
                replaced.push(object.key.clone());
            }
            add(object, by, false);
        }
    }
    if let Ok(mut kept) = server.folders.lock() {
        for (sha256, size) in kept.each() {
            let by = "a folder kept by the jobs".to_owned();
            add(store.object(&sha256, size), by, true);
        }
    }
    for key in replaced {
        if let Some(used) = out.get_mut(&key) {
            used.replaced = true;
        }
    }
    out
}

fn valid(sha256: &str) -> bool {
    runix_artifacts::valid(sha256)
}

/// The blob of the container registry under that key: none is ever removed, and one just
/// pushed is in no manifest yet.
fn layer(server: &Server, key: &str) -> Option<Object> {
    let path = key.strip_prefix("registry/")?;
    let sha256 = path.strip_prefix("oci/blobs/sha256/")?;
    let digest = valid(sha256).then(|| Recorded::Sha256(sha256.to_owned()))?;
    server.registry_files.object(path, digest, None).ok()
}

/// Reads every copy of a file; one whose content may be replaced is repaired while
/// nobody replaces it. None when it is no longer what it was.
fn examine(
    server: &Server,
    used: &Used,
    repair: bool,
    pace: &Pace,
) -> std::io::Result<Option<Examined>> {
    let copies = server.store.copies();
    let examined = copies.examine(&used.object, repair && !used.replaced, pace)?;
    let silent = matches!(examined.verdict, Verdict::Unknown(_))
        || examined.unrepaired.iter().any(|(_, why)| !unsound(why));
    // Nobody waits for a place that does not answer: another time.
    if !used.replaced || examined.unrepaired.is_empty() || silent {
        return Ok(Some(examined));
    }
    let _unchanged = server.publishing.blocking_lock();
    let now = server
        .inner
        .blocking_lock()
        .maven
        .values()
        .find(|f| used.object.key == format!("registry/{}", crate::maven::file_path(&f.path)))
        .map(|f| Recorded::Sha256(f.checksums.sha256.clone()));
    if now.as_ref() != Some(&used.object.digest) {
        return Ok(None);
    }
    copies.examine(&used.object, repair, pace).map(Some)
}

/// Whether that is said of a copy that is not sound, rather than of a place that did not
/// answer.
fn unsound(why: &str) -> bool {
    why.starts_with("damaged") || why.starts_with("missing")
}

/// What becomes of the files no copy can give back: the archives of folders that need
/// one are forgotten (said back), and its damaged copies deleted, as those of a file
/// nothing uses: what an agent is then told the server lacks, it sends. Those something
/// else uses stay said lost.
pub(crate) fn mourn(server: &Server) -> Vec<String> {
    let copies = server.store.copies();
    let lost = copies.lost();
    if lost.is_empty() {
        if server.upkeep.lock().is_ok_and(|k| !k.lost.is_empty()) {
            note(server, |known| known.lost.clear());
        }
        return Vec::new();
    }
    let used = used(server);
    let mut gone = HashSet::new();
    let mut said = BTreeMap::new();
    for (key, lost) in lost {
        match used.get(&key) {
            Some(u) if u.object.digest != lost.digest => copies.forget(&key),
            Some(u) if !u.cache => {
                let by = u.by.clone();
                said.insert(key, LostFile { why: lost.why, by });
            }
            _ => match key.strip_prefix("blobs/").and_then(|k| k.get(3..)) {
                // An agent sent it again while it was still being looked for.
                Some(sha256) if copies.found(&server.store.object(sha256, None)) => {}
                Some(sha256) => {
                    gone.insert(sha256.to_owned());
                }
                None => copies.forget(&key),
            },
        }
    }
    let forgotten = match server.folders.lock() {
        Ok(mut kept) if !gone.is_empty() => kept.without(&gone),
        _ => Vec::new(),
    };
    for entry in &forgotten {
        tracing::warn!("folders forgotten: {entry}, one of their files is lost");
    }
    for sha256 in gone {
        // Unless an agent sent it again meanwhile.
        server.store.remove_lost(&sha256);
    }
    let new: Vec<(String, LostFile)> = {
        let known = server.upkeep.lock();
        let before = known.as_ref().map(|k| &k.lost).ok();
        said.iter()
            .filter(|(key, _)| before.is_none_or(|b| !b.contains_key(*key)))
            .map(|(key, lost)| (key.clone(), lost.clone()))
            .collect()
    };
    for (key, lost) in new {
        tracing::error!(
            "no sound copy of {key} is left ({}), used by {}",
            lost.why,
            lost.by.join(", ")
        );
    }
    note(server, |known| known.lost = said);
    forgotten
}

/// The files used that no copy can give back, as they are known now.
pub(crate) fn lost(server: &Server) -> BTreeMap<String, LostFile> {
    let now = server.store.copies().lost();
    let mut lost = match server.upkeep.lock() {
        Ok(known) => known.lost.clone(),
        Err(_) => return BTreeMap::new(),
    };
    lost.retain(|key, _| now.contains_key(key));
    lost
}

/// How many [`lost`] says, without a copy of what is known of each.
pub(crate) fn how_many_lost(server: &Server) -> usize {
    let copies = server.store.copies();
    server.upkeep.lock().map_or(0, |known| {
        known.lost.keys().filter(|key| copies.is_lost(key)).count()
    })
}

/// Why something is wrong with the files kept, for the alerts.
pub(crate) fn alert(server: &Server) -> Option<String> {
    let lost = lost(server);
    let (key, first) = lost.iter().next()?;
    let users = first.by.first().map_or("", String::as_str);
    Some(format!(
        "no sound copy is left of {} file{} the server uses: {key} ({}), used by {users}{} \
         (`runix artifacts check` says them all)",
        lost.len(),
        if lost.len() == 1 { "" } else { "s" },
        first.why,
        if lost.len() == 1 { "" } else { "…" },
    ))
}

/// Starts the upkeep, on threads of its own: a place that does not answer holds nobody
/// else, nor the end of the server.
pub(crate) fn schedule(server: &Shared) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let copies = server.store.copies();
    // Another node may have led since the last time this one did.
    copies.afresh();
    for at in 0..copies.len() {
        let (copies, server) = (copies.clone(), Arc::downgrade(server));
        std::thread::spawn(move || copies.serve(at, &|| crate::there(&server).is_none()));
    }
    let weak = Arc::downgrade(server);
    std::thread::spawn(move || tend(&weak));
    if let Some(every) = server.config.retention.store_check {
        let rate = server.config.retention.store_check_rate;
        let weak = Arc::downgrade(server);
        std::thread::spawn(move || patrol(&weak, every, rate));
    }
}

/// Compares what the places hold with what the server uses, and looks after the files
/// lost, as long as the server is there.
fn tend(weak: &Weak<Server>) {
    let mut read = HashSet::new();
    let mut last: Option<Instant> = None;
    let mut before: BTreeSet<String> = BTreeSet::new();
    if let Some(server) = crate::there(weak) {
        let known = server.upkeep.lock().map(|k| k.lost.clone());
        if let Ok(known) = known
            && !known.is_empty()
        {
            let used = used(&server);
            for (key, lost) in known {
                if let Some(u) = used.get(&key) {
                    server.store.copies().lose(&u.object, &lost.why);
                }
            }
        }
    }
    while let Some(server) = crate::there(weak) {
        let copies = server.store.copies().clone();
        let due = last.is_none_or(|l| l.elapsed() >= server.config.retention.every);
        let uneven = copies.uneven();
        if due {
            last = Some(Instant::now());
            again(&server, weak);
        }
        let now: BTreeSet<String> = copies.lost().into_keys().collect();
        if due || now != before {
            mourn(&server);
            before = copies.lost().into_keys().collect();
        }
        if (due || uneven) && !copies.is_empty() {
            let objects = used(&server)
                .into_iter()
                .map(|(key, used)| (key, used.object))
                .collect();
            let grace = server.config.retention.grace;
            copies.level(&objects, &|key| layer(&server, key), grace, &mut read);
        }
        drop(server);
        std::thread::sleep(TICK);
    }
}

/// Looks again at the files lost: one put back by hand, or a place that has it again,
/// ends that.
fn again(server: &Server, weak: &Weak<Server>) {
    let lost = server.store.copies().lost();
    if lost.is_empty() {
        return;
    }
    let pace = Pace {
        rate: Some(server.config.retention.store_check_rate),
        stop: &|| crate::there(weak).is_none(),
    };
    let used = used(server);
    for key in lost.keys() {
        if let Some(used) = used.get(key) {
            let _ = examine(server, used, true, &pace);
        }
    }
}

/// Waits, as long as the server is there; false when it is not any more.
fn wait(weak: &Weak<Server>, until: Instant) -> bool {
    loop {
        if crate::there(weak).is_none() {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(TICK));
    }
}

/// Reads every copy of every file, one after the other, at most `rate` bytes a second,
/// and puts back those damaged or missing; again once `every` passed since it began. A
/// server started again goes on from where it was.
fn patrol(weak: &Weak<Server>, every: Duration, rate: u64) {
    let stop = || crate::there(weak).is_none();
    let pace = Pace {
        rate: Some(rate),
        stop: &stop,
    };
    let mut silent = HashSet::new();
    loop {
        let Some(server) = crate::there(weak) else {
            return;
        };
        let Ok(known) = server.upkeep.lock().map(|k| k.clone()) else {
            return;
        };
        let now = retention::now();
        let from = match known.at {
            Some(at) => at,
            None if now >= known.began.saturating_add(every.as_secs()) || known.began > now => {
                note(&server, |known| {
                    known.began = now;
                    known.at = Some(String::new());
                    known.files = 0;
                });
                String::new()
            }
            None => {
                drop(server);
                if !wait(weak, Instant::now() + TICK) {
                    return;
                }
                continue;
            }
        };
        let some: Vec<Used> = used(&server)
            .into_iter()
            .filter(|(key, _)| *key > from)
            .take(TOGETHER)
            .map(|(_, used)| used)
            .collect();
        if some.is_empty() {
            note(&server, |known| {
                known.at = None;
                known.ended = retention::now();
            });
            continue;
        }
        drop(server);
        for used in some {
            let began = Instant::now();
            let examined = {
                let Some(server) = crate::there(weak) else {
                    return;
                };
                examine(&server, &used, true, &pace)
            };
            if stop() {
                return;
            }
            if let Ok(Some(examined)) = &examined {
                said(&used, examined, &mut silent);
            }
            let Some(server) = crate::there(weak) else {
                return;
            };
            let change = |known: &mut Known| {
                known.at = Some(used.object.key.clone());
                known.files += 1;
            };
            // Written down from time to time: some files read twice do no harm.
            match server.upkeep.lock() {
                Ok(mut known) if known.files % 100 != 0 => change(&mut known),
                Ok(known) => {
                    drop(known);
                    note(&server, change);
                }
                Err(_) => return,
            }
            drop(server);
            let least = Duration::from_secs_f64(LEAST as f64 / rate.max(1) as f64);
            if !wait(weak, began + least.min(Duration::from_secs(60))) {
                return;
            }
        }
    }
}

/// What the background check did, in the log of the server. A place that does not answer
/// is said once until it does, not for each file it may hold.
fn said(used: &Used, examined: &Examined, silent: &mut HashSet<String>) {
    silent.retain(|known| examined.unrepaired.iter().any(|(place, _)| place == known));
    for (place, was) in &examined.repaired {
        tracing::warn!(
            "{}: its copy in the {place} was {was}, put back from a sound one",
            used.object.key
        );
    }
    for (place, why) in &examined.unrepaired {
        if !unsound(why) && !silent.insert(place.clone()) {
            continue;
        }
        tracing::warn!("{}: its copy in the {place}: {why}", used.object.key);
    }
}

/// `GET /api/v1/artifacts/check`: every copy of every file the server uses read again
/// and checked against its digest: those missing or damaged, what uses the files that
/// have no sound copy, and how many files nothing uses. One at a time: it reads the
/// whole store, and goes on when who asked for it is gone.
pub(crate) async fn check(State(server): State<Shared>) -> Response {
    look(server, false).await
}

/// `POST /api/v1/artifacts/repair`: the same, and each copy missing or damaged is put
/// back from a sound one; the archives of folders no copy can give back are forgotten.
pub(crate) async fn repair(State(server): State<Shared>) -> Response {
    look(server, true).await
}

async fn look(server: Shared, repair: bool) -> Response {
    let Ok(alone) = server.checking.clone().try_lock_owned() else {
        return refuse(
            StatusCode::CONFLICT,
            "the store is being checked already (it goes on when who asked for it is gone): again once that ends",
        )
        .into_response();
    };
    let answer = tokio::task::spawn_blocking(move || {
        let _alone = alone;
        all(&server, repair)
    })
    .await;
    match answer {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn all(server: &Server, repair: bool) -> protocol::StoreCheck {
    let used = used(server);
    let mut answer = protocol::StoreCheck {
        files: used.len(),
        ..Default::default()
    };
    let pace = Pace {
        rate: None,
        stop: &|| server.retired(),
    };
    // Whether each place answers now, rather than the last time.
    server.store.copies().check();
    let mut silent = BTreeSet::new();
    for u in used.values() {
        let sha256 = match &u.object.digest {
            Recorded::Sha256(d) => d.clone(),
            _ => u.object.key.clone(),
        };
        let mut problem = |state: &str, detail: String| {
            answer.problems.push(protocol::StoreProblem {
                sha256: sha256.clone(),
                state: state.to_owned(),
                detail,
                used_by: u.by.clone(),
            });
        };
        let examined = match examine(server, u, repair, &pace) {
            Ok(Some(examined)) => examined,
            Ok(None) => {
                answer.sound += 1;
                continue;
            }
            Err(e) => {
                problem("unknown", e.to_string());
                continue;
            }
        };
        match examined.verdict {
            Verdict::Sound => answer.sound += 1,
            // Its archives are forgotten below, and said so.
            Verdict::Lost { .. } if repair && u.cache => continue,
            Verdict::Lost { damaged, why } => {
                problem(if damaged { "damaged" } else { "missing" }, why);
                continue;
            }
            Verdict::Unknown(why) => {
                problem("unknown", why);
                continue;
            }
        }
        let copy = |place: String, state: &str, repaired: bool| StoreCopy {
            key: u.object.key.clone(),
            place,
            state: state.to_owned(),
            repaired,
        };
        for (place, was) in examined.repaired {
            answer.copies.push(copy(place, was, true));
        }
        for (place, why) in examined.unrepaired {
            // Said once, not for each file it may hold.
            if unsound(&why) {
                answer.copies.push(copy(place, &why, false));
            } else if silent.insert(place.clone()) {
                answer.silent.push(format!("{place}: {why}"));
            }
        }
    }
    if repair {
        answer.forgotten = mourn(server);
    }
    for (sha256, size, _) in server.store.blobs().unwrap_or_default() {
        if !used.contains_key(&server.store.object(&sha256, None).key) {
            answer.unreferenced += 1;
            answer.unreferenced_bytes += size;
        }
    }
    answer
}
