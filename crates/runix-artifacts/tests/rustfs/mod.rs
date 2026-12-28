//! An S3-compatible server (RustFS, in Docker) that a test stops and starts again. It is
//! reached at one address all along: Docker publishes it on another port each time it
//! starts, so a relay of the test, on a port of its own, goes to the one of the moment.
//!
//! Shared by the tests of several crates, none of which uses all of it.
#![allow(dead_code)]

use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_artifacts::Bucket;

const RUSTFS: &str = "rustfs/rustfs:1.0.7";

pub struct Rustfs {
    container: String,
    /// The port of the container now; none while it is stopped.
    port: Arc<Mutex<Option<u16>>>,
    relay: u16,
    pub access: String,
    pub secret: String,
}

fn docker(args: &[&str]) -> Result<String, String> {
    let out = Command::new("docker")
        .args(args)
        .output()
        .map_err(|e| format!("docker: {e}"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
        false => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
    }
}

impl Rustfs {
    /// Starts one, with keys of its own; an error when Docker is not there.
    pub fn start(name: &str) -> Result<Rustfs, String> {
        let access = format!("{name}-access");
        let secret = format!("{name}-secret-0123456789");
        let container = docker(&[
            "run",
            "--detach",
            "--publish",
            "127.0.0.1::9000",
            "--env",
            &format!("RUSTFS_ACCESS_KEY={access}"),
            "--env",
            &format!("RUSTFS_SECRET_KEY={secret}"),
            RUSTFS,
        ])?;
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let server = Rustfs {
            container,
            port: Arc::default(),
            relay: listener.local_addr().map_err(|e| e.to_string())?.port(),
            access,
            secret,
        };
        let port = Arc::clone(&server.port);
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let port = Arc::clone(&port);
                std::thread::spawn(move || relay(client, &port));
            }
        });
        server.published()?;
        Ok(server)
    }

    fn published(&self) -> Result<(), String> {
        let port = docker(&["port", &self.container, "9000/tcp"])?;
        let port = port
            .lines()
            .next()
            .and_then(|l| l.rsplit(':').next()?.parse().ok())
            .ok_or("no port")?;
        *self.port.lock().unwrap() = Some(port);
        Ok(())
    }

    /// The URL of the bucket `name`.
    pub fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.relay)
    }

    /// The bucket `name`, which may not be there.
    pub fn handle(&self, name: &str) -> Bucket {
        Bucket::new(&self.url(name), "us-east-1", &self.access, &self.secret).unwrap()
    }

    /// The bucket `name`, created once the server answers.
    pub fn bucket(&self, name: &str) -> Bucket {
        let bucket = self.handle(name);
        eventually("RustFS starts", || bucket.create().is_ok());
        bucket.check().unwrap();
        bucket
    }

    /// Stops it at once, as a machine that goes down; what it holds stays on its disk.
    pub fn stop(&self) {
        *self.port.lock().unwrap() = None;
        docker(&["kill", &self.container]).unwrap();
    }

    /// Starts it again, and waits until it answers.
    pub fn start_again(&self, bucket: &str) {
        docker(&["start", &self.container]).unwrap();
        self.published().unwrap();
        let bucket = self.handle(bucket);
        eventually("RustFS starts again", || bucket.check().is_ok());
    }

    /// Writes another content under a key, as a disk that damaged it would.
    pub fn damage(&self, bucket: &str, key: &str, content: &[u8]) {
        let file = PathBuf::from(format!(
            "{}/runix-damage-{}-{}",
            std::env::temp_dir().display(),
            std::process::id(),
            self.relay
        ));
        std::fs::write(&file, content).unwrap();
        self.handle(bucket).put_object(key, &file).unwrap();
        std::fs::remove_file(file).unwrap();
    }

    /// Changes the last byte its disk holds of an object, as a disk that wears out: it
    /// then says it failed rather than give the object.
    pub fn rot(&self, bucket: &str, key: &str) {
        let script = format!(
            "cd /data/{bucket}/{key} && f=$(find . -name 'part.*' | head -n 1); \
             f=${{f:-xl.meta}}; n=$(wc -c < $f); \
             printf '\\377' | dd of=$f bs=1 seek=$((n - 1)) conv=notrunc 2>&1"
        );
        docker(&["exec", &self.container, "sh", "-c", &script]).unwrap();
    }

    /// Refuses every object under `prefix` from now on: a file is where its disk needs a
    /// folder.
    pub fn refuse(&self, bucket: &str, prefix: &str) {
        let path = format!("/data/{bucket}/{prefix}");
        let script = format!("mkdir -p $(dirname {path}) && touch {path}");
        docker(&["exec", &self.container, "sh", "-c", &script]).unwrap();
    }

    /// Takes them again.
    pub fn accept(&self, bucket: &str, prefix: &str) {
        let path = format!("/data/{bucket}/{prefix}");
        docker(&["exec", &self.container, "rm", &path]).unwrap();
    }

    /// Stops answering, its connections left open: a machine that hangs.
    pub fn hang(&self) {
        // A busy machine may not freeze it in time: Docker gives up, and leaves it running.
        let started = std::time::Instant::now();
        while let Err(e) = docker(&["pause", &self.container]) {
            assert!(
                e.contains("unable to freeze") && started.elapsed().as_secs() < 60,
                "{e}"
            );
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }

    pub fn go_on(&self) {
        docker(&["unpause", &self.container]).unwrap();
    }
}

impl Drop for Rustfs {
    fn drop(&mut self) {
        let _ = docker(&["rm", "--force", "--volumes", &self.container]);
    }
}

fn relay(client: TcpStream, port: &Mutex<Option<u16>>) {
    let Some(port) = *port.lock().unwrap() else {
        return;
    };
    let Ok(server) = TcpStream::connect(("127.0.0.1", port)) else {
        return;
    };
    let one_way = |mut from: TcpStream, mut to: TcpStream| {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Write);
        })
    };
    if let (Ok(c), Ok(s)) = (client.try_clone(), server.try_clone()) {
        let up = one_way(client, server);
        let _ = one_way(s, c).join();
        let _ = up.join();
    }
}

/// The key of a file kept by its SHA-256.
pub fn blob(sha256: &str) -> String {
    format!("blobs/{}/{sha256}", &sha256[..2])
}

/// Waits until `done`, two minutes at most.
pub fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(120), "never: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}
