//! `runix server --bucket URL --bucket-replica URL`, the binary itself on two real
//! S3-compatible servers (RustFS) and a PostgreSQL, in Docker: killed while the replica
//! is behind, started again on another folder; its files checked, repaired and backed up.
#![cfg(unix)]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use runix_artifacts::Bucket;

#[path = "../../runix-artifacts/tests/rustfs/mod.rs"]
mod rustfs;
use rustfs::{Rustfs, eventually};

const TOKEN: &str = "cli-replicas-token-0123456789";
const BUCKET: &str = "artifacts";

/// Killed when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Removed when dropped.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn folder(name: &str) -> Folder {
    let dir = std::env::temp_dir().join(format!("runix-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Folder(dir)
}

fn runix(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .args(args)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null());
    for name in [
        "RUNIX_BUCKET_ACCESS_KEY",
        "RUNIX_BUCKET_SECRET_KEY",
        "RUNIX_BUCKET_REPLICA_1_ACCESS_KEY",
        "RUNIX_BUCKET_REPLICA_1_SECRET_KEY",
    ] {
        command.env_remove(name);
    }
    command
}

fn said(command: &mut Command) -> (bool, String) {
    let out = command.output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

#[test]
fn a_replica_needs_its_own_keys_and_another_bucket() {
    let refused = |more: &[&str], why: &str| {
        let mut command = runix(&["server", "--listen", "127.0.0.1:0"]);
        command
            .args(more)
            .env("RUNIX_BUCKET_ACCESS_KEY", "the-access")
            .env("RUNIX_BUCKET_SECRET_KEY", "the-secret");
        let (ok, text) = said(&mut command);
        assert!(!ok && text.contains(why), "{more:?}: {text}");
        assert!(!text.contains("the-secret"), "{text}");
    };
    let (one, two) = ("http://127.0.0.1:9/one", "http://127.0.0.1:9/two");
    refused(&["--bucket-replica", two], "--bucket");
    let both = ["--bucket", one, "--bucket-replica", two];
    refused(&both, "RUNIX_BUCKET_REPLICA_1_SECRET_KEY");
    let regions = [
        "--bucket-replica-region",
        "a",
        "--bucket-replica-region",
        "b",
    ];
    refused(
        &[&both[..], &regions].concat(),
        "2 regions for 1 replicas: one for all, or one for each",
    );
    let mut same = runix(&["server", "--bucket", one, "--bucket-replica", one]);
    for name in ["", "REPLICA_1_"] {
        same.env(format!("RUNIX_BUCKET_{name}ACCESS_KEY"), "the-access")
            .env(format!("RUNIX_BUCKET_{name}SECRET_KEY"), "the-secret");
    }
    let (ok, text) = said(&mut same);
    assert!(!ok && text.contains("given twice"), "{text}");
}

/// The options of the two places, and their keys.
struct Places {
    first: Rustfs,
    second: Rustfs,
}

impl Places {
    fn of<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        command
            .args(["--bucket", &self.first.url(BUCKET)])
            .args(["--bucket-replica", &self.second.url(BUCKET)])
            .env("RUNIX_BUCKET_ACCESS_KEY", &self.first.access)
            .env("RUNIX_BUCKET_SECRET_KEY", &self.first.secret)
            .env("RUNIX_BUCKET_REPLICA_1_ACCESS_KEY", &self.second.access)
            .env("RUNIX_BUCKET_REPLICA_1_SECRET_KEY", &self.second.secret)
    }

    /// Nothing said holds a key.
    fn silent_on_keys(&self, text: &str) {
        for s3 in [&self.first, &self.second] {
            assert!(!text.contains(&s3.secret) && !text.contains(&s3.access));
        }
    }

    /// A server on the database, with its files in `data`; its address, and what it says
    /// on its standard error once it ends.
    fn server(&self, database: &str, data: &Path) -> (Child, String) {
        let mut command = runix(&["server", "--listen", "127.0.0.1:0", "--database", database]);
        command.arg("--data").arg(data);
        let errors = std::fs::File::create(data.with_extension("log")).unwrap();
        let mut server = Child(
            self.of(&mut command)
                .stdout(Stdio::piped())
                .stderr(errors)
                .spawn()
                .unwrap(),
        );
        let mut first = String::new();
        std::io::BufReader::new(server.0.stdout.take().unwrap())
            .read_line(&mut first)
            .unwrap();
        let address = first
            .split_whitespace()
            .find(|w| w.starts_with("http://"))
            .unwrap_or_else(|| {
                let log = std::fs::read_to_string(data.with_extension("log"));
                panic!("{first}{log:?}")
            })
            .to_owned();
        (server, address)
    }
}

fn publish(server: &str, file: &str, body: &[u8]) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut r = agent
        .put(format!("{server}/registry/generic/tools/1.0.0/{file}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send(body)
        .unwrap();
    assert!(
        r.status().is_success(),
        "{}",
        r.body_mut().read_to_string().unwrap()
    );
}

fn key(file: &str) -> String {
    format!("registry/generic/tools/1.0.0/{file}")
}

fn has(bucket: &Bucket, file: &str) -> bool {
    bucket.object_size(&key(file)).unwrap().is_some()
}

#[test]
fn a_server_killed_while_a_replica_is_behind_forgets_no_file() {
    let (first, second, postgres) = match (
        Rustfs::start("cli-first"),
        Rustfs::start("cli-second"),
        runix_db::scratch::Postgres::start(),
    ) {
        (Ok(a), Ok(b), Ok(p)) => (a, b, p),
        (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => {
            eprintln!("skipped: no S3 server or PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (bucket, replica) = (first.bucket(BUCKET), second.bucket(BUCKET));
    let places = Places { first, second };
    let dir = folder("replicas");
    let data = dir.0.join("data");
    let (mut server, address) = places.server(&postgres.url, &data);
    publish(&address, "a", b"kept in both");
    eventually("the replica has the first", || has(&replica, "a"));
    places.second.stop();
    let large = b"a larger file ".repeat(300_000);
    publish(&address, "b", b"received while the replica is down");
    publish(&address, "c", &large);
    assert!(has(&bucket, "b") && has(&bucket, "c"));
    // Killed, before the replica is back.
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    places.second.start_again(BUCKET);
    assert!(!has(&replica, "b") && !has(&replica, "c"));

    // Another node, with a folder of its own: it has the keys of the first, no file.
    let other = dir.0.join("other");
    std::fs::create_dir_all(&other).unwrap();
    for name in ["secrets.key", "signing.key"] {
        std::fs::copy(data.join(name), other.join(name)).unwrap();
    }
    let (server, address) = places.server(&postgres.url, &other);
    eventually("the replica caught up", || {
        has(&replica, "b") && has(&replica, "c")
    });
    let sent = content(&replica, "c", &dir.0.join("read"));
    assert!(sent == large, "the replica has another content");

    // A copy lost in the bucket, one damaged in the replica: said, then put back.
    let check = |more: &[&str]| {
        let args = [&["artifacts", "check", "--server", &address][..], more].concat();
        said(&mut runix(&args))
    };
    let (ok, text) = check(&[]);
    assert!(ok && text.contains("3 files referenced"), "{text}");
    bucket.delete_object(&key("b")).unwrap();
    places.second.damage(BUCKET, &key("a"), b"kept in b*th");
    let (ok, text) = check(&[]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("2 copies to put back from a sound one"),
        "{text}"
    );
    let (ok, text) = check(&["--repair"]);
    assert!(ok, "{text}");
    assert!(
        text.contains("2 copies put back from a sound one:"),
        "{text}"
    );
    assert!(
        text.contains(&format!("missing in the bucket: {}", key("b"))),
        "{text}"
    );
    assert!(
        text.contains(&format!("damaged in the replica-1: {}", key("a"))),
        "{text}"
    );
    let (ok, text) = check(&[]);
    assert!(ok, "{text}");

    // Backed up from an empty folder, the bucket stopped: the files are those of the
    // replica.
    places.first.stop();
    let backup = dir.0.join("backup");
    let mut command = runix(&["backup", "--database", &postgres.url]);
    command.arg("--data").arg(dir.0.join("nothing"));
    command.arg("--output").arg(&backup);
    let (ok, text) = said(places.of(&mut command));
    assert!(ok && text.contains("3 files"), "{text}");
    // The bucket may have had some the replica has not: said.
    assert!(
        text.contains("it lacks the files only this place has, if any: bucket http"),
        "{text}"
    );
    places.silent_on_keys(&text);
    assert_eq!(
        std::fs::read(backup.join("data").join(key("c"))).unwrap(),
        large
    );
    let (ok, text) = said(runix(&["restore", "--check", "--input"]).arg(&backup));
    assert!(ok, "{text}");

    // What no copy can repair: said, with what uses it.
    places.first.start_again(BUCKET);
    for s3 in [&places.first, &places.second] {
        s3.damage(BUCKET, &key("a"), b"kept in b*th");
    }
    let (ok, text) = check(&["--repair"]);
    assert!(!ok && text.contains("1 of the 3 files"), "{text}");
    assert!(text.contains("used by generic tools@1.0.0/a"), "{text}");

    // A server starts without its replica, and says so; not without both.
    drop(server);
    places.second.stop();
    let (server, _) = places.server(&postgres.url, &other);
    let log = std::fs::read_to_string(other.with_extension("log")).unwrap();
    assert!(
        log.contains("--bucket-replica") && log.contains("it does not answer"),
        "{log}"
    );
    places.silent_on_keys(&log);
    drop(server);
    places.first.stop();
    let mut command = runix(&["server", "--listen", "127.0.0.1:0", "--data"]);
    let (ok, text) = said(places.of(command.arg(dir.0.join("neither"))));
    assert!(!ok && text.contains("--bucket http"), "{text}");
    places.silent_on_keys(&text);
}

/// The content of a file in a bucket, read through a folder that has nothing.
fn content(bucket: &Bucket, file: &str, folder: &Path) -> Vec<u8> {
    let copies = runix_artifacts::Copies::from(bucket.clone());
    let files = runix_artifacts::Mirror::new(folder, "registry", Some(copies));
    let kept = key(file);
    files
        .read(kept.strip_prefix("registry/").unwrap(), None)
        .unwrap()
}
