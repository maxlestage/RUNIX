//! The server started as most machines start it, with a low limit of open files that it may
//! raise, holds more connections than that limit.

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SOFT: usize = 128;

/// Killed when dropped, and its folder removed.
struct Server(std::process::Child, std::path::PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// Asks the server how it is on `stream`, and keeps the connection.
fn health(stream: &mut TcpStream) -> std::io::Result<bool> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(b"GET /health HTTP/1.1\r\nHost: runix\r\n\r\n")?;
    let mut said = [0; 1024];
    let n = stream.read(&mut said)?;
    Ok(said[..n].starts_with(b"HTTP/1.1 200"))
}

#[test]
fn a_server_holds_more_connections_than_the_limit_it_was_started_with() {
    let dir = std::env::temp_dir().join(format!("runix-open-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    let _server = Server(
        Command::new("sh")
            .args(["-c", &format!("ulimit -S -n {SOFT} && exec \"$@\""), "sh"])
            .arg(env!("CARGO_BIN_EXE_runix"))
            .args(["server", "--listen", &listen, "--data"])
            .arg(dir.join("data"))
            .env("RUNIX_TOKEN", "open-files-test-token-0123456789")
            .env_remove("RUNIX_DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
        dir,
    );
    let started = Instant::now();
    while TcpStream::connect(&listen).is_err() {
        assert!(started.elapsed() < Duration::from_secs(60), "no server");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut open = Vec::new();
    for n in 0..SOFT * 3 / 2 {
        let mut stream = TcpStream::connect(&listen).unwrap();
        let answered = health(&mut stream);
        assert!(matches!(answered, Ok(true)), "connection {n}: {answered:?}");
        open.push(stream);
    }
}
