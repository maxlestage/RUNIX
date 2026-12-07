//! The store with a bucket, on a real S3-compatible server (RustFS, in Docker): two
//! stores in two folders, as two nodes of a cluster, sharing one bucket.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use runix_artifacts::{Bucket, Store, sha256_of_bytes};

const RUSTFS: &str = "rustfs/rustfs:1.0.7";
const KEY: &str = "runix-test-access";
const SECRET: &str = "runix-test-secret-0123456789";

struct Server {
    container: String,
    url: String,
}

impl Server {
    fn start() -> Result<Server, String> {
        let out = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--rm",
                "--publish",
                "127.0.0.1::9000",
                "--env",
                &format!("RUSTFS_ACCESS_KEY={KEY}"),
                "--env",
                &format!("RUSTFS_SECRET_KEY={SECRET}"),
                RUSTFS,
            ])
            .output()
            .map_err(|e| format!("docker: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        let container = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let port = Command::new("docker")
            .args(["port", &container, "9000/tcp"])
            .output()
            .map_err(|e| e.to_string())?;
        let port = String::from_utf8_lossy(&port.stdout)
            .lines()
            .next()
            .and_then(|l| l.rsplit(':').next().map(str::to_owned))
            .ok_or("no port")?;
        Ok(Server {
            container,
            url: format!("http://127.0.0.1:{port}"),
        })
    }

    /// The bucket `name`, created once the server answers.
    fn bucket(&self, name: &str) -> Bucket {
        let bucket =
            Bucket::new(&format!("{}/{name}", self.url), "us-east-1", KEY, SECRET).unwrap();
        let started = Instant::now();
        loop {
            match bucket.create() {
                Ok(()) => break,
                Err(e) if started.elapsed() > Duration::from_secs(60) => {
                    panic!("RustFS did not start: {e}")
                }
                Err(_) => std::thread::sleep(Duration::from_millis(300)),
            }
        }
        bucket.check().unwrap();
        bucket
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.container])
            .output();
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-bucket-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// Where the store keeps a file in its folder.
fn cached(root: &std::path::Path, sha: &str) -> PathBuf {
    root.join("blobs").join(&sha[..2]).join(sha)
}

#[test]
fn two_nodes_share_their_files_through_a_bucket() {
    let server = match Server::start() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skipped: no S3 server in Docker here ({e})");
            return;
        }
    };
    let bucket = server.bucket("runix-artifacts");
    let (a_root, b_root) = (folder("a"), folder("b"));
    let a = Store::new(&a_root).with_bucket(bucket.clone());
    let b = Store::new(&b_root).with_bucket(bucket.clone());

    // Received by node A: kept in its folder and in the bucket.
    let body = b"the release build of node A\n".repeat(5000);
    let id = sha256_of_bytes(&body);
    assert_eq!(b.missing([&id]), vec![id.clone()]);
    a.put(&id, &body).unwrap();
    assert_eq!(bucket.size(&id).unwrap(), Some(body.len() as u64));

    // Node B, with an empty folder, has it all the same, and serves it checked.
    assert!(b.missing([&id]).is_empty());
    assert_eq!(b.size(&id), Some(body.len() as u64));
    assert!(!cached(&b_root, &id).exists());
    assert_eq!(fs::read(b.checked(&id).unwrap()).unwrap(), body);
    assert!(cached(&b_root, &id).exists());

    // A file damaged in a folder is fetched again from the bucket.
    fs::write(cached(&b_root, &id), b"bad!").unwrap();
    assert_eq!(fs::read(b.checked(&id).unwrap()).unwrap(), body);

    // A file adopted by node B (written elsewhere on its disk) reaches the bucket too.
    let other = b"a deliverable built on node B".to_vec();
    let written = b_root.join("deliverable");
    fs::write(&written, &other).unwrap();
    let (other_id, size) = b.adopt(&written).unwrap();
    assert_eq!(size, other.len() as u64);
    assert_eq!(fs::read(a.checked(&other_id).unwrap()).unwrap(), other);

    // Every file is listed once, wherever it is.
    let listed: Vec<String> = a.blobs().unwrap().into_iter().map(|(s, _, _)| s).collect();
    let mut expected = vec![id.clone(), other_id.clone()];
    expected.sort();
    assert_eq!(listed, expected);

    // A copy damaged in the bucket is refused, never served nor kept.
    let bad = b"what the bucket was given".to_vec();
    let bad_id = sha256_of_bytes(b"what was announced");
    let tampered = folder("tampered");
    fs::create_dir_all(&tampered).unwrap();
    fs::write(tampered.join("f"), &bad).unwrap();
    bucket.put(&bad_id, &tampered.join("f")).unwrap();
    let e = b.checked(&bad_id).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
    assert!(!cached(&b_root, &bad_id).exists());

    // Removed by one node: gone from the bucket, so from every node.
    a.remove(&id).unwrap();
    assert_eq!(bucket.size(&id).unwrap(), None);
    fs::remove_file(cached(&b_root, &id)).unwrap();
    assert_eq!(b.missing([&id]), vec![id.clone()]);
    assert_eq!(
        b.checked(&id).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );

    // A bucket that does not exist, or keys it refuses, are said so.
    let none = Bucket::new(
        &format!("{}/no-such-bucket", server.url),
        "us-east-1",
        KEY,
        SECRET,
    )
    .unwrap();
    assert_eq!(
        none.check().unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    let refused = Bucket::new(
        &format!("{}/runix-artifacts", server.url),
        "us-east-1",
        KEY,
        "wrong",
    )
    .unwrap();
    assert!(refused.check().is_err());
    let c = Store::new(folder("c")).with_bucket(refused);
    let e = c.put(&sha256_of_bytes(b"x"), b"x").unwrap_err().to_string();
    assert!(e.contains("403"), "{e}");
    // Not sent, so not kept: it is missing, and sent again.
    assert!(!cached(&folder_path("c"), &sha256_of_bytes(b"x")).exists());

    for dir in [a_root, b_root, tampered, folder_path("c")] {
        let _ = fs::remove_dir_all(dir);
    }
}

fn folder_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("runix-bucket-{name}-{}", std::process::id()))
}

#[test]
fn a_bucket_url_names_its_bucket() {
    let b = Bucket::new(
        "https://s3.example.com/prefix/artifacts/",
        "eu-west-3",
        "the-access-key",
        "the-secret-key",
    )
    .unwrap();
    assert_eq!(b.url(), "https://s3.example.com/prefix/artifacts");
    // Never its keys.
    let shown = format!("{b:?}");
    assert!(
        !shown.contains("the-access-key") && !shown.contains("the-secret-key"),
        "{shown}"
    );
    assert!(Bucket::new("https://s3.example.com", "eu-west-3", "k", "s").is_err());
    assert!(Bucket::new("ftp://s3.example.com/b", "eu-west-3", "k", "s").is_err());
    assert!(Bucket::new("https://s3.example.com/b", "eu-west-3", "", "s").is_err());
}
