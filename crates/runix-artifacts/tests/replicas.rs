//! The store with a bucket and a replica of it, on two real S3-compatible servers
//! (RustFS, in Docker), one stopped then the other, and copies damaged in each place.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use runix_artifacts::{
    Bucket, Copies, FOLDER, Mirror, Object, Pace, Store, Verdict, sha256_of_bytes,
};

mod rustfs;
use rustfs::{Rustfs, blob, eventually};

const BUCKET: &str = "runix-artifacts";

/// Two servers, each with its bucket; none without Docker.
fn two(name: &str) -> Option<[Rustfs; 2]> {
    let start = |which: &str| Rustfs::start(&format!("{name}-{which}"));
    match (start("first"), start("second")) {
        (Ok(a), Ok(b)) => Some([a, b]),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipped: no S3 server in Docker here ({e})");
            None
        }
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir =
            std::env::temp_dir().join(format!("runix-replicas-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Folder(dir)
    }

    fn cached(&self, sha: &str) -> PathBuf {
        self.0.join("blobs").join(&sha[..2]).join(sha)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What a server does: a thread for each place, until dropped.
struct Serving(Arc<AtomicBool>);

impl Serving {
    fn of(copies: &Copies) -> Serving {
        let stop = Arc::new(AtomicBool::new(false));
        for at in 0..copies.len() {
            let (copies, stop) = (copies.clone(), Arc::clone(&stop));
            std::thread::spawn(move || copies.serve(at, &|| stop.load(Ordering::Relaxed)));
        }
        Serving(stop)
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn used(objects: impl IntoIterator<Item = Object>) -> BTreeMap<String, Object> {
    objects.into_iter().map(|o| (o.key.clone(), o)).collect()
}

fn level(copies: &Copies, objects: impl IntoIterator<Item = Object>) {
    copies.level(
        &used(objects),
        &|_| None,
        Duration::from_secs(3600),
        &mut HashSet::new(),
    );
}

const FREELY: Pace = Pace {
    rate: None,
    stop: &|| false,
};

fn has(bucket: &Bucket, sha: &str) -> bool {
    bucket.size(sha).unwrap().is_some()
}

#[test]
fn a_replica_gets_what_it_missed_and_stands_in_for_the_bucket() {
    let Some([first, second]) = two("catch-up") else {
        return;
    };
    let (bucket, replica) = (first.bucket(BUCKET), second.bucket(BUCKET));
    let folder = Folder::new("catch-up");
    let copies = Copies::new(bucket.clone(), vec![replica.clone()]);
    let store = Store::new(&folder.0).with_bucket(copies.clone());
    let serving = Serving::of(&copies);
    let keep = |store: &Store, body: &[u8]| {
        let sha = sha256_of_bytes(body);
        store.put(&sha, body).unwrap();
        sha
    };

    // Received: in the bucket at once, in the replica soon after.
    let both = keep(&store, b"kept in both");
    assert!(has(&bucket, &both));
    eventually("the replica has it", || has(&replica, &both));

    // The replica is stopped: files are received all the same.
    second.stop();
    let late = keep(&store, b"received while the replica is down");
    let large = keep(&store, &b"a larger one ".repeat(500_000));
    eventually("it is seen down", || copies.places()[1].down.is_some());
    assert!(copies.places()[1].behind >= 1);
    assert!(copies.places()[0].down.is_none());
    // One deleted meanwhile, that the replica has.
    store.remove(&both).unwrap();

    // The server stops before the replica is back: what it noted is gone with it.
    drop(serving);
    let copies = Copies::new(bucket.clone(), vec![replica.clone()]);
    let store = Store::new(&folder.0).with_bucket(copies.clone());
    let _serving = Serving::of(&copies);
    assert_eq!(copies.places()[1].behind, 0);
    second.start_again(BUCKET);
    level(&copies, [&late, &large].map(|s| store.object(s, None)));
    eventually("the replica caught up", || {
        has(&replica, &late) && has(&replica, &large) && copies.places()[1].behind == 0
    });
    // The one deleted is not brought back, and is listed, to be deleted there too.
    assert!(!has(&bucket, &both) && has(&replica, &both));
    let listed: Vec<String> = store.blobs().unwrap().into_iter().map(|b| b.0).collect();
    assert!(listed.contains(&both), "{listed:?}");
    store.remove(&both).unwrap();
    assert!(!has(&replica, &both));

    // The bucket is stopped: read from the replica, received by it.
    first.stop();
    fs::remove_file(folder.cached(&late)).unwrap();
    assert_eq!(
        fs::read(store.checked(&late).unwrap()).unwrap(),
        b"received while the replica is down"
    );
    let without = keep(&store, b"received while the bucket is down");
    assert!(has(&replica, &without));
    assert!(copies.places()[0].down.is_some());
    // A file no place that answers has: not known to be lost.
    let nowhere = sha256_of_bytes(b"nowhere");
    let e = store.checked(&nowhere).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Other, "{e}");
    assert!(copies.lost().is_empty());
    // Both stopped: refused, and not kept.
    second.stop();
    let refused = sha256_of_bytes(b"refused");
    let e = store.put(&refused, b"refused").unwrap_err().to_string();
    assert!(
        e.contains("bucket http") && e.contains("replica-1 http"),
        "{e}"
    );
    assert!(!e.contains("secret") && !e.contains("access"), "{e}");
    assert!(!folder.cached(&refused).exists());

    first.start_again(BUCKET);
    second.start_again(BUCKET);
    eventually("the bucket caught up", || has(&bucket, &without));
}

#[test]
fn a_copy_damaged_or_missing_in_any_place_is_put_back_from_a_sound_one() {
    let Some([first, second]) = two("repair") else {
        return;
    };
    let (bucket, replica) = (first.bucket(BUCKET), second.bucket(BUCKET));
    let folder = Folder::new("repair");
    let copies = Copies::new(bucket.clone(), vec![replica.clone()]);
    let store = Store::new(&folder.0).with_bucket(copies.clone());
    let _serving = Serving::of(&copies);
    let body = b"what every place holds";
    let bad = b"what a bad disk holds!";
    assert_eq!(body.len(), bad.len());
    let sha = sha256_of_bytes(body);
    let object = store.object(&sha, None);
    store.put(&sha, body).unwrap();
    eventually("the replica has it", || has(&replica, &sha));

    let examine = |repair| copies.examine(&object, repair, &FREELY).unwrap();
    let sound = || {
        let e = examine(false);
        e.verdict == Verdict::Sound && e.unrepaired.is_empty()
    };
    let said = |place: &str, was: &'static str| vec![(place.to_owned(), was)];
    assert!(sound());

    // Damaged in each place in turn: said, then put back.
    fs::write(folder.cached(&sha), bad).unwrap();
    assert_eq!(
        examine(false).unrepaired,
        [("folder".into(), "damaged".into())]
    );
    assert_eq!(examine(true).repaired, said(FOLDER, "damaged"));
    assert!(sound());
    first.damage(BUCKET, &blob(&sha), bad);
    assert!(!sound());
    assert_eq!(examine(true).repaired, said("bucket", "damaged"));
    assert!(sound());
    second.damage(BUCKET, &blob(&sha), bad);
    assert_eq!(examine(true).repaired, said("replica-1", "damaged"));
    assert!(sound());
    // Missing.
    bucket.delete(&sha).unwrap();
    assert_eq!(examine(true).repaired, said("bucket", "missing"));
    replica.delete(&sha).unwrap();
    assert_eq!(examine(true).repaired, said("replica-1", "missing"));
    assert!(sound());

    // Read, without being asked to repair anything: the folder lacks it, the bucket has
    // it damaged, the replica gives it, and the bucket is sent it.
    fs::remove_file(folder.cached(&sha)).unwrap();
    first.damage(BUCKET, &blob(&sha), bad);
    assert_eq!(fs::read(store.checked(&sha).unwrap()).unwrap(), body);
    eventually("the bucket is repaired", sound);
    // Only the last one is sound.
    first.damage(BUCKET, &blob(&sha), bad);
    fs::write(folder.cached(&sha), bad).unwrap();
    assert_eq!(fs::read(store.checked(&sha).unwrap()).unwrap(), body);
    eventually("both are repaired", sound);

    // Nowhere sound: lost, so asked for again, and taken again.
    fs::write(folder.cached(&sha), bad).unwrap();
    first.damage(BUCKET, &blob(&sha), bad);
    second.damage(BUCKET, &blob(&sha), bad);
    let examined = examine(true);
    assert!(
        matches!(examined.verdict, Verdict::Lost { damaged: true, .. }),
        "{examined:?}"
    );
    let e = store.checked(&sha).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
    assert!(copies.is_lost(&object.key));
    assert!(store.size(&sha).is_none());
    assert_eq!(store.missing([&sha]), std::slice::from_ref(&sha));
    store.put(&sha, body).unwrap();
    assert!(copies.lost().is_empty() && store.has(&sha));
    eventually("every copy is sound again", sound);
}

#[test]
fn the_files_of_the_registries_have_their_copies_too() {
    let Some([first, second]) = two("registry") else {
        return;
    };
    let (bucket, replica) = (first.bucket(BUCKET), second.bucket(BUCKET));
    let folder = Folder::new("registry");
    let copies = Copies::new(bucket.clone(), vec![replica.clone()]);
    let files = Mirror::new(&folder.0, "registry", Some(copies.clone()));
    let _serving = Serving::of(&copies);
    // A name an address writes otherwise.
    let name = "npm/@acme+app/app 1.0+b.tgz";
    let key = format!("registry/{name}");
    let (old, new) = (b"content one", b"content two");
    let object = |body: &[u8]| {
        let digest = runix_artifacts::Recorded::Sha256(sha256_of_bytes(body));
        files.object(name, digest, None).unwrap()
    };
    files.keep(name, old).unwrap();
    let there = || replica.object_size(&key).unwrap().is_some();
    eventually("the replica has it", there);

    // Written again under the same name, of the same size, while the replica is down,
    // and the server that noted it is gone: seen all the same.
    second.stop();
    files.keep(name, new).unwrap();
    let copies = Copies::new(bucket.clone(), vec![replica.clone()]);
    let files = Mirror::new(&folder.0, "registry", Some(copies.clone()));
    let _serving = Serving::of(&copies);
    second.start_again(BUCKET);
    level(&copies, [object(new)]);
    let sound = || {
        let examined = copies.examine(&object(new), false, &FREELY).unwrap();
        examined.unrepaired.is_empty()
    };
    eventually("the replica has the new one", sound);
    // It has it before the one that sent it knows: that sending ends first.
    let nothing_to_send = || copies.places().iter().all(|p| p.behind == 0);
    eventually("the sending ends", nothing_to_send);
    // Compared again: nothing to send.
    level(&copies, [object(new)]);
    assert!(nothing_to_send());

    // Deleted while the replica is down: deleted there once it is back.
    second.stop();
    let _ = files.remove(name);
    second.start_again(BUCKET);
    assert!(there());
    std::thread::sleep(Duration::from_secs(1));
    copies.level(&used([]), &|_| None, Duration::ZERO, &mut HashSet::new());
    eventually("it goes there too", || {
        copies.level(&used([]), &|_| None, Duration::ZERO, &mut HashSet::new());
        !there()
    });

    // One the server never deletes is copied, whoever uses it.
    let layer = sha256_of_bytes(b"a layer");
    let layer_key = format!("registry/oci/blobs/sha256/{layer}");
    second.damage(BUCKET, &layer_key, b"a layer");
    let digest = runix_artifacts::Recorded::Sha256(layer.clone());
    let object = files
        .object(&format!("oci/blobs/sha256/{layer}"), digest, None)
        .unwrap();
    let never_removed = |key: &str| (key == object.key).then(|| object.clone());
    copies.level(
        &used([]),
        &never_removed,
        Duration::ZERO,
        &mut HashSet::new(),
    );
    eventually("the bucket has the layer", || {
        bucket.object_size(&layer_key).unwrap().is_some()
    });
}

#[test]
fn an_object_a_store_can_no_longer_read_is_damaged_and_the_store_not_down() {
    let Some([first, second]) = two("rot") else {
        return;
    };
    let (bucket, replica) = (first.bucket(BUCKET), second.bucket(BUCKET));
    let folder = Folder::new("rot");
    let copies = Copies::new(bucket.clone(), vec![replica.clone()]);
    let store = Store::new(&folder.0).with_bucket(copies.clone());
    let _serving = Serving::of(&copies);
    // One a store keeps beside what it knows of it, one in a file of its own.
    for body in [b"a small one".to_vec(), b"a larger one ".repeat(100_000)] {
        let sha = sha256_of_bytes(&body);
        let object = store.object(&sha, None);
        store.put(&sha, &body).unwrap();
        eventually("the replica has it", || has(&replica, &sha));
        let examine = |repair| copies.examine(&object, repair, &FREELY).unwrap();
        let sound = || examine(false).unrepaired.is_empty();
        assert!(sound());
        // A store may give it from its memory for a moment.
        let rot = |places: &[(&Rustfs, &str)]| {
            for (place, _) in places {
                place.rot(BUCKET, &blob(&sha));
            }
            let said: Vec<(String, String)> = places
                .iter()
                .map(|(_, name)| ((*name).to_owned(), "damaged".to_owned()))
                .collect();
            eventually("it is seen", || examine(false).unrepaired == said);
        };

        // Found, then put back.
        rot(&[(&first, "bucket")]);
        assert!(copies.places().iter().all(|p| p.down.is_none()));
        assert_eq!(examine(true).repaired, [("bucket".to_owned(), "damaged")]);
        assert!(sound());

        // Read: the replica gives it, and the bucket is sent it.
        rot(&[(&first, "bucket")]);
        fs::remove_file(folder.cached(&sha)).unwrap();
        assert_eq!(fs::read(store.checked(&sha).unwrap()).unwrap(), body);
        eventually("the bucket is repaired", sound);

        // No place can read it: lost, rather than looked for for ever, and taken again.
        rot(&[(&first, "bucket"), (&second, "replica-1")]);
        fs::remove_file(folder.cached(&sha)).unwrap();
        let e = store.checked(&sha).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
        assert_eq!(store.missing([&sha]), std::slice::from_ref(&sha));
        store.put(&sha, &body).unwrap();
        eventually("every copy is sound again", sound);
    }
}

/// A file the disk of the folder can no longer read is damaged there too.
#[cfg(target_os = "linux")]
#[test]
fn a_file_the_disk_of_the_folder_cannot_read_comes_from_the_bucket() {
    let Some([first, _second]) = two("unreadable") else {
        return;
    };
    let folder = Folder::new("unreadable");
    let copies = Copies::from(first.bucket(BUCKET));
    let store = Store::new(folder.0.join("store")).with_bucket(copies.clone());
    let registry = Mirror::new(folder.0.join("registry"), "registry", Some(copies));
    let body = b"kept on a disk";
    let sha = sha256_of_bytes(body);
    store.put(&sha, body).unwrap();
    let package = registry.keep("generic/a/1.0.0/a", body).unwrap();
    // Reading its first byte is an error of the disk (EIO).
    let broken = |path: &std::path::Path| {
        fs::remove_file(path).unwrap();
        std::os::unix::fs::symlink("/proc/self/mem", path).unwrap();
        assert_eq!(fs::read(path).unwrap_err().raw_os_error(), Some(5));
    };
    broken(&store.checked(&sha).unwrap());
    assert_eq!(fs::read(store.checked(&sha).unwrap()).unwrap(), body);
    broken(&package);
    assert_eq!(
        registry.read("generic/a/1.0.0/a", Some(&sha)).unwrap(),
        body
    );
    broken(&package);
    let fetched = registry.fetched("generic/a/1.0.0/a", &sha).unwrap();
    assert_eq!(fs::read(fetched).unwrap(), body);
}

#[test]
fn files_a_replica_refuses_hold_no_other_back() {
    let Some([first, second]) = two("refused") else {
        return;
    };
    let (_bucket, replica) = (first.bucket(BUCKET), second.bucket(BUCKET));
    let folder = Folder::new("refused");
    let copies = Copies::new(first.handle(BUCKET), vec![replica.clone()]);
    let files = Mirror::new(&folder.0, "registry", Some(copies.clone()));
    // More than are sent at once, and the first of the list.
    let refused: Vec<String> = (0..12).map(|i| format!("generic/a{i:02}")).collect();
    for package in &refused {
        second.refuse(BUCKET, &format!("registry/{package}"));
        files
            .keep(&format!("{package}/1.0.0/f"), b"refused")
            .unwrap();
    }
    for i in 0..20 {
        files
            .keep(&format!("generic/b/1.0.0/{i}"), b"taken")
            .unwrap();
    }
    let _serving = Serving::of(&copies);
    eventually("the others are sent", || copies.places()[1].behind == 12);
    let there = |name: &str| {
        let key = format!("registry/{name}");
        matches!(replica.object_size(&key), Ok(Some(_)))
    };
    assert!((0..20).all(|i| there(&format!("generic/b/1.0.0/{i}"))));
    // Said, though the place answers.
    let place = &copies.places()[1];
    assert!(place.down.is_none(), "{place:?}");
    eventually("it is said refused", || {
        copies.places()[1].refused.is_some()
    });
    for package in &refused {
        second.accept(BUCKET, &format!("registry/{package}"));
    }
    eventually("the replica has them all", || {
        let place = &copies.places()[1];
        place.behind == 0 && place.refused.is_none()
    });
    assert!(refused.iter().all(|p| there(&format!("{p}/1.0.0/f"))));
}
