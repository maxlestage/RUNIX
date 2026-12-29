//! Rythme from the site of its releases: the real one, whatever its latest version is
//! today, then a server of these tests laid out the same, for what the real one does not
//! do on demand (a wrong checksum, a version not published, `latest` that changes). The
//! programs of that server are stand-ins: scripts that say the version they are given.
#![cfg(unix)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use runix_toolchains::{How, Toolchain, ensure, ensure_rythme_from};
use sha2::{Digest, Sha256};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-rythme-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// What the program of a toolchain says when asked its version.
fn says(toolchain: &Toolchain) -> String {
    let out = Command::new(toolchain.bin.join("rythme"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

type Files = HashMap<String, Vec<u8>>;

/// The releases of these tests, on a local server.
#[derive(Clone, Default)]
struct Site {
    files: Arc<Mutex<Files>>,
    /// What was asked for, in order.
    asked: Arc<Mutex<Vec<String>>>,
    /// Once this path is served, these files take the place of the others.
    then: Arc<Mutex<Option<(String, Files)>>>,
    /// How it fails the next requests: an error 504, or an answer cut in its middle.
    failing: Arc<Mutex<std::collections::VecDeque<Failing>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Failing {
    No,
    Gateway,
    Cut,
    /// A little at a time.
    Slow,
    /// The rest is given, when that is asked for.
    Rest,
}

/// The name of the archive for this machine.
fn archive() -> String {
    let os = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    format!("rythme-{os}-{arch}.tar.gz")
}

/// A release of a stand-in that says `version`; `more` tells apart two programs of the
/// same version.
fn release(version: &str, more: &str) -> [(String, Vec<u8>); 2] {
    let script = format!("#!/bin/sh\n# {more}\necho 'rythme {version}'\n");
    let mut header = tar::Header::new_gnu();
    header.set_size(script.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    tar.append_data(&mut header, "rythme", script.as_bytes())
        .unwrap();
    let packed = tar.into_inner().unwrap().finish().unwrap();
    let sum: String = Sha256::digest(&packed)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sums = format!(
        "{}  another-file.zip\n{sum}  {}\n",
        "0".repeat(64),
        archive()
    );
    [
        ("SHA256SUMS".to_owned(), sums.into_bytes()),
        (archive(), packed),
    ]
}

/// `files` with the release put in each of these folders.
fn publish(files: &mut Files, folders: &[&str], release: &[(String, Vec<u8>)]) {
    for folder in folders {
        for (name, bytes) in release {
            files.insert(format!("/releases/{folder}/{name}"), bytes.clone());
        }
    }
}

impl Site {
    fn publish(&self, folders: &[&str], release: &[(String, Vec<u8>)]) {
        publish(&mut self.files.lock().unwrap(), folders, release);
    }

    /// Serves until the test ends; the address of its releases.
    fn serve(&self) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let site = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                site.answer(stream.unwrap());
            }
        });
        format!("http://{address}/releases")
    }

    fn answer(&self, mut stream: std::net::TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
        let mut rest = None;
        while line.trim() != "" {
            line.clear();
            reader.read_line(&mut line).unwrap();
            let asked = line.trim().to_lowercase();
            if let Some(from) = asked.strip_prefix("range: bytes=") {
                rest = from.trim_end_matches('-').parse::<usize>().ok();
            }
        }
        let body = self.files.lock().unwrap().get(&path).cloned();
        let (status, body) = match body {
            Some(body) => ("200 OK", body),
            None => ("404 Not Found", b"<html>Not Found</html>".to_vec()),
        };
        let mut then = self.then.lock().unwrap();
        if let Some((_, files)) = then.take_if(|(when, _)| *when == path) {
            *self.files.lock().unwrap() = files;
        }
        drop(then);
        self.asked.lock().unwrap().push(path);
        let failing = self.failing.lock().unwrap().pop_front();
        let mut body = body;
        let mut part = String::new();
        if failing == Some(Failing::Rest) {
            let from = rest.expect("only the rest of it is asked for");
            part = format!(
                "Content-Range: bytes {from}-{}/{}\r\n",
                body.len() - 1,
                body.len()
            );
            body.drain(..from);
        }
        let (status, sent) = match failing.unwrap_or(Failing::No) {
            Failing::Rest => ("206 Partial Content", &body[..]),
            Failing::No | Failing::Slow => (status, &body[..]),
            Failing::Gateway => ("504 Gateway Time-out", &body[..0]),
            Failing::Cut => (status, &body[..body.len() / 2]),
        };
        let length = if status.starts_with("504") {
            0
        } else {
            body.len()
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{part}Connection: close\r\n\r\n"
        );
        if failing == Some(Failing::Slow) {
            for byte in sent.chunks(1) {
                if stream.write_all(byte).is_err() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            return;
        }
        let _ = stream.write_all(sent);
        // Read to its end: the answer is not cut.
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = reader.read_to_end(&mut Vec::new());
    }

    /// The programs downloaded since the last time.
    fn downloaded(&self) -> Vec<String> {
        let asked = std::mem::take(&mut *self.asked.lock().unwrap());
        let programs = asked.into_iter().filter(|p| p.ends_with(".tar.gz"));
        programs
            .filter_map(|p| p.split('/').nth(2).map(str::to_owned))
            .collect()
    }
}

/// The versions in the cache, and nothing left of a download.
fn kept(home: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(home.join("rythme"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

#[test]
fn the_latest_release_of_its_site_is_installed_once_under_the_version_it_says() {
    let home = temp("real");
    let first = ensure(&home, "rythme", "latest").unwrap();
    assert!(
        matches!(&first.how, How::Installed { url, .. } if url.ends_with(&format!(".r2.dev/releases/latest/{}", archive()))),
        "{first:?}"
    );
    assert_eq!(says(&first), format!("rythme {}", first.version));
    assert!(
        first
            .describe()
            .starts_with(&format!("toolchain rythme latest → {}: ", first.version)),
        "{}",
        first.describe()
    );
    assert_eq!(kept(&home), std::slice::from_ref(&first.version));
    // `latest` again, its whole version, and the first number of it: that program.
    let major = first.version.split('.').next().unwrap();
    for wanted in [
        "latest",
        &first.version,
        &format!("v{}", first.version),
        major,
    ] {
        let again = ensure(&home, "rythme", wanted).unwrap();
        assert_eq!((again.how, &again.bin), (How::Kept, &first.bin), "{wanted}");
    }
    // From its own folder, it is the same version.
    let other = temp("real-whole");
    let whole = ensure(&other, "rythme", &first.version).unwrap();
    assert_eq!(whole.version, first.version);
    assert_eq!(says(&whole), says(&first));

    let e = ensure(&home, "rythme", "0.0.1").unwrap_err();
    assert!(e.contains("rythme 0.0.1: not published: "), "{e}");
    let e = ensure(&home, "rythme", "999").unwrap_err();
    assert!(
        // With its list, and before it had one.
        e.contains("/versions.txt names no such version, and ")
            || e.contains(&format!("its latest version is {}", first.version))
                && e.ends_with("name a whole version, like 999.0.0"),
        "{e}"
    );
    let e = ensure(&home, "rythme", "lts").unwrap_err();
    assert!(e.contains("a whole one (5.2.0), or latest"), "{e}");
    for dir in [home, other] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn a_partial_version_is_the_latest_or_one_kept_since_no_index_names_the_others() {
    let site = Site::default();
    site.publish(&["v4.0.0", "latest"], &release("4.0.0", ""));
    let releases = site.serve();
    let home = temp("partial");
    let get = |wanted: &str| ensure_rythme_from(&releases, &home, wanted);

    let whole = get("4.0.0").unwrap();
    assert_eq!(says(&whole), "rythme 4.0.0");
    assert_eq!(site.downloaded(), ["v4.0.0"]);
    // What is kept is the latest: known by its SHA-256, nothing is downloaded.
    for wanted in ["latest", "stable", "4", "4.0", " v4.0.0 "] {
        let found = get(wanted).unwrap();
        assert_eq!((found.version.as_str(), found.how), ("4.0.0", How::Kept));
    }
    assert!(site.downloaded().is_empty());

    // The latest is now a 5: `4` is the one kept, and the log says why.
    site.publish(&["v5.0.0", "latest"], &release("5.0.0", ""));
    let four = get("4").unwrap();
    assert_eq!(four.version, "4.0.0");
    assert_eq!(
        four.describe(),
        "toolchain rythme 4 → 4.0.0: in the cache of the machine (the newest there that matches: the latest is 5.0.0, and there is no index of the others)"
    );
    assert_eq!(get("5").unwrap().version, "5.0.0");
    assert_eq!(site.downloaded(), ["latest"]);
    assert_eq!(
        get("4.1").unwrap_err(),
        "toolchain rythme 4.1: its latest version is 5.0.0, and Rythme publishes no list of the others: name a whole version, like 4.1.0"
    );
    // One published before its time is the latest, and its own version, but no `5.1`.
    site.publish(&["v5.1.0-beta.1", "latest"], &release("5.1.0-beta.1", ""));
    assert_eq!(get("latest").unwrap().version, "5.1.0-beta.1");
    assert_eq!(get("5.1.0-beta.1").unwrap().how, How::Kept);
    assert!(get("5.1").is_err());

    // Without the network: a whole version, and the newest kept that matches.
    let nowhere = "http://127.0.0.1:1/releases";
    let alone = |wanted: &str| ensure_rythme_from(nowhere, &home, wanted);
    assert_eq!(alone("4.0.0").unwrap().how, How::Kept);
    for (wanted, version) in [("latest", "5.0.0"), ("4", "4.0.0")] {
        let found = alone(wanted).unwrap();
        assert_eq!(found.version, version);
        assert!(
            found
                .describe()
                .contains("(its index could not be read: http://127.0.0.1:1/"),
            "{}",
            found.describe()
        );
    }
    assert!(alone("4.2.0").unwrap_err().contains("127.0.0.1:1"));
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_partial_version_is_the_newest_of_the_list_of_the_site() {
    let site = Site::default();
    for version in ["4.2.9", "4.2.10", "4.10.0", "5.0.0"] {
        site.publish(&[&format!("v{version}")], &release(version, ""));
    }
    site.publish(&["latest"], &release("5.0.0", ""));
    let list = |text: &str| {
        let name = "/releases/versions.txt".to_owned();
        let mut files = site.files.lock().unwrap();
        files.insert(name, text.as_bytes().to_vec());
    };
    list("5.0.0\n4.2.9\nv4.2.10\r\n4.10.0\n\n4.11.0-beta.1\n# a remark\n");
    let releases = site.serve();
    let home = temp("listed");
    let get = |wanted: &str| ensure_rythme_from(&releases, &home, wanted);

    // By their numbers, whatever the order of the list; `latest`, the last one of the
    // list, is not downloaded.
    for (wanted, version) in [("4.2", "4.2.10"), ("4", "4.10.0"), ("5", "5.0.0")] {
        let found = get(wanted).unwrap();
        assert_eq!(found.version, version);
        assert_eq!(says(&found), format!("rythme {version}"));
        assert!(matches!(found.how, How::Installed { .. }), "{found:?}");
        assert_eq!(site.downloaded(), [format!("v{version}")]);
        assert_eq!(get(wanted).unwrap().how, How::Kept);
        assert!(site.downloaded().is_empty());
    }
    assert_eq!(
        get("4.3").unwrap_err(),
        format!(
            "toolchain rythme 4.3: not published: {releases}/versions.txt names no such version, and 5.0.0 is the last one"
        )
    );
    // A list ahead of what it lists: the newest one kept, which the log says.
    list("4.10.0\n4.12.0\n");
    let found = get("4").unwrap();
    assert_eq!(found.version, "4.10.0");
    assert!(
        found.describe().contains("/v4.12.0/SHA256SUMS answers 404"),
        "{}",
        found.describe()
    );
    // A list behind what is published: `latest` tells, downloaded once.
    list("4.2.10\n4.10.0\n5.0.0\n");
    site.publish(&["v5.1.0", "latest"], &release("5.1.0", ""));
    let found = get("5").unwrap();
    assert_eq!(found.version, "5.1.0");
    assert_eq!(says(&found), "rythme 5.1.0");
    assert_eq!(site.downloaded(), ["latest"]);
    for (wanted, version) in [("5", "5.1.0"), ("5.1", "5.1.0"), ("5.0", "5.0.0")] {
        let found = get(wanted).unwrap();
        assert_eq!((found.version.as_str(), &found.how), (version, &How::Kept));
    }
    assert!(site.downloaded().is_empty());
    assert!(
        get("4.3")
            .unwrap_err()
            .ends_with("and 5.1.0 is the last one")
    );
    // A `latest` that is no version of the site, or not there: the list alone.
    site.publish(&["latest"], &release("5.1.0", "another"));
    assert_eq!(get("5").unwrap().version, "5.0.0");
    site.files
        .lock()
        .unwrap()
        .retain(|name, _| !name.contains("/latest/"));
    assert_eq!(get("5").unwrap().version, "5.0.0");
    site.publish(&["latest"], &release("5.1.0", ""));

    // What is no list is as none.
    list("<html>Not Found</html>");
    assert_eq!(get("5").unwrap().version, "5.1.0");
    assert!(get("4.3").unwrap_err().contains("no list of the others"));
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn what_is_not_published_or_not_what_it_should_be_is_not_installed() {
    let site = Site::default();
    let releases = site.serve();
    let home = temp("refused");
    let refused = |wanted: &str| {
        let e = ensure_rythme_from(&releases, &home, wanted).unwrap_err();
        assert!(kept(&home).is_empty(), "{:?}", kept(&home));
        e
    };
    assert_eq!(
        refused("4.0.0"),
        format!(
            "toolchain rythme 4.0.0: not published: {releases}/v4.0.0/SHA256SUMS answers 404; `latest` is the last version published"
        )
    );
    assert!(refused("latest").contains("/latest/SHA256SUMS answers 404"));

    // Another checksum than the one published.
    let mut wrong = release("4.0.0", "");
    wrong[1].1 = release("4.0.0", "changed")[1].1.clone();
    site.publish(&["v4.0.0", "latest"], &wrong);
    for wanted in ["4.0.0", "latest"] {
        let e = refused(wanted);
        assert!(
            e.contains("its SHA-256 is ") && e.ends_with(": not installed"),
            "{e}"
        );
    }
    // Nothing for this machine.
    let none = [(
        "SHA256SUMS".to_owned(),
        b"00  rythme-other.tar.gz\n".to_vec(),
    )];
    site.publish(&["v4.0.0"], &none);
    assert!(refused("4.0.0").contains(&format!("names no {}", archive())));
    // A program of another version than its folder, and one that says none.
    site.publish(&["v4.0.0"], &release("3.9.0", ""));
    assert!(refused("4.0.0").contains("its program says it is Rythme 3.9.0"));
    site.publish(&["latest"], &release("../../x", ""));
    assert!(refused("latest").contains("says `rythme ../../x`, no version of Rythme"));
    // A latest that says 4.0.0 when the folder of 4.0.0 has another program.
    site.publish(&["v4.0.0"], &release("4.0.0", ""));
    site.publish(&["latest"], &release("4.0.0", "another"));
    let e = refused("latest");
    assert!(
        e.contains("says it is Rythme 4.0.0, and ") && e.contains(" is another program"),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_site_that_fails_is_asked_again_unless_what_is_kept_will_do() {
    let site = Site::default();
    site.publish(&["v4.0.0", "latest"], &release("4.0.0", ""));
    let releases = site.serve();
    let home = temp("failing");
    let get = |wanted: &str| ensure_rythme_from(&releases, &home, wanted);
    let failing = |how: &[Failing]| *site.failing.lock().unwrap() = how.iter().copied().collect();
    let asked = || std::mem::take(&mut *site.asked.lock().unwrap()).len();

    // Its sums, then its program: each fails, then each is cut.
    use Failing::{Cut, Gateway, No, Rest};
    failing(&[Gateway, Cut, No, Gateway, Cut, No]);
    assert_eq!(says(&get("4.0.0").unwrap()), "rythme 4.0.0");
    assert_eq!(asked(), 6);
    assert_eq!(kept(&home), ["4.0.0"]);
    // One that is cut goes on from there, where the site allows it.
    let other = temp("failing-rest");
    failing(&[No, Cut, Gateway, Rest]);
    let found = ensure_rythme_from(&releases, &other, "4.0.0").unwrap();
    assert_eq!(says(&found), "rythme 4.0.0");
    assert_eq!(asked(), 4);
    let _ = std::fs::remove_dir_all(other);
    // One is kept: the job does not wait.
    failing(&[Gateway, No]);
    let found = get("4").unwrap();
    assert!(matches!(found.how, How::KeptOffline(_)), "{found:?}");
    assert_eq!(asked(), 1);
    // What it answers for good is asked once.
    failing(&[]);
    assert!(get("4.0.1").unwrap_err().contains("not published"));
    assert_eq!(asked(), 1);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_download_stops_with_its_job() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let site = Site::default();
    site.publish(&["v4.0.0"], &release("4.0.0", ""));
    let releases = site.serve();
    let home = temp("stopped");
    let began = Instant::now();
    // Its sums, then its program, that would take a minute.
    let slow = || *site.failing.lock().unwrap() = [Failing::No, Failing::Slow].into();
    slow();
    let cancelled = Arc::new(AtomicBool::new(false));
    let later = cancelled.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        later.store(true, Ordering::Relaxed);
    });
    let job = runix_toolchains::until(cancelled, None);
    let e = ensure_rythme_from(&releases, &home, "4.0.0").unwrap_err();
    assert!(e.contains("the job is over"), "{e}");
    drop(job);
    slow();
    let soon = Instant::now() + Duration::from_millis(500);
    let job = runix_toolchains::until(Arc::default(), Some(soon));
    ensure_rythme_from(&releases, &home, "4.0.0").unwrap_err();
    drop(job);
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
    assert!(kept(&home).is_empty(), "{:?}", kept(&home));
    // Another job of the machine has it all the same.
    let got = ensure_rythme_from(&releases, &home, "4.0.0").unwrap();
    assert_eq!(says(&got), "rythme 4.0.0");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_latest_that_changes_while_it_is_read_is_read_again() {
    let site = Site::default();
    let four = release("4.0.0", "");
    let five = release("5.0.0", "");
    site.publish(&["v4.0.0", "latest"], &four);
    let mut after = site.files.lock().unwrap().clone();
    publish(&mut after, &["v5.0.0", "latest"], &five);
    // Published between the checksum of 4.0.0 and its program.
    *site.then.lock().unwrap() = Some(("/releases/latest/SHA256SUMS".to_owned(), after));
    let releases = site.serve();
    let home = temp("changes");
    let got = ensure_rythme_from(&releases, &home, "latest").unwrap();
    assert_eq!(
        (got.version.as_str(), says(&got)),
        ("5.0.0", "rythme 5.0.0".to_owned())
    );
    assert_eq!(kept(&home), ["5.0.0"]);

    // 5.0.0 published again as another program: the latest is that one, in its place.
    let again = release("5.0.0", "built again");
    site.publish(&["v5.0.0", "latest"], &again);
    let now = ensure_rythme_from(&releases, &home, "latest").unwrap();
    assert_eq!((&now.version, &now.bin), (&got.version, &got.bin));
    let script = std::fs::read_to_string(now.bin.join("rythme")).unwrap();
    assert!(script.contains("built again"), "{script}");
    let found = ensure_rythme_from(&releases, &home, "latest").unwrap();
    assert_eq!(found.how, How::Kept);
    assert_eq!(kept(&home), ["5.0.0"]);
    let _ = std::fs::remove_dir_all(home);
}
