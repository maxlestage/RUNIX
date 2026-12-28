//! A bucket that takes connections and never answers: it is waited for once, not by
//! everyone.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use runix_artifacts::{Bucket, Copies, Store};

/// What stands in for a bucket: silent until it is told to answer, then empty. It counts
/// the connections.
fn bucket() -> (Bucket, Arc<AtomicBool>, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/files", listener.local_addr().unwrap());
    let (answers, asked) = (Arc::new(AtomicBool::new(false)), Arc::default());
    let (told, counted) = (Arc::clone(&answers), Arc::clone(&asked));
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for mut stream in listener.incoming().flatten() {
            AtomicUsize::fetch_add(&counted, 1, Ordering::SeqCst);
            if !told.load(Ordering::SeqCst) {
                held.push(stream);
                continue;
            }
            let mut request = [0; 4096];
            let read = stream.read(&mut request).unwrap_or_default();
            let line = String::from_utf8_lossy(&request[..read]).into_owned();
            // The bucket is there, none of its objects is.
            let object = line.split(['?', ' ']).nth(1).unwrap_or_default().len() > "/files/".len();
            let status = if object { "404 Not Found" } else { "200 OK" };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    });
    let bucket = Bucket::new(&url, "us-east-1", "key", "secret").unwrap();
    (bucket, answers, asked)
}

#[test]
fn a_bucket_that_does_not_answer_is_waited_for_once() {
    const AT_ONCE: usize = 8;
    let root = std::env::temp_dir().join(format!("runix-silent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (bucket, answers, asked) = bucket();
    let store = Store::new(&root).with_bucket(Copies::new(bucket, Vec::new()));
    // How long each of several reads of files the folder lacks takes, together, and the
    // connections they made.
    let read = |what: &str| -> (Vec<Duration>, usize) {
        let before = asked.load(Ordering::SeqCst);
        let took = std::thread::scope(|scope| {
            let reads: Vec<_> = (0..AT_ONCE)
                .map(|i| {
                    let sha256 = runix_artifacts::sha256_of_bytes(format!("{what}{i}").as_bytes());
                    let store = &store;
                    scope.spawn(move || {
                        let started = Instant::now();
                        let e = store.checked(&sha256).unwrap_err();
                        assert_ne!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
                        started.elapsed()
                    })
                })
                .collect();
            reads.into_iter().map(|r| r.join().unwrap()).collect()
        });
        (took, asked.load(Ordering::SeqCst) - before)
    };
    let at_once = |took: &[Duration]| {
        let quick = |t: &&Duration| **t < Duration::from_secs(2);
        took.iter().filter(quick).count()
    };
    // Found silent.
    assert!(store.copies().check()[0].is_err());
    // Not asked again just after: nobody waits.
    let (took, connections) = read("just after");
    assert_eq!((at_once(&took), connections), (AT_ONCE, 0), "{took:?}");
    // Then one looks whether it is back, for all.
    std::thread::sleep(Duration::from_millis(1_100));
    let (took, connections) = read("later");
    assert_eq!((at_once(&took), connections), (AT_ONCE - 1, 1), "{took:?}");
    // Back: asked again, by itself.
    answers.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1_100));
    let sha256 = runix_artifacts::sha256_of_bytes(b"back");
    let e = store.checked(&sha256).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
    assert_eq!(store.missing([&sha256]), [sha256]);
    let _ = std::fs::remove_dir_all(&root);
}
