//! `runix server --backup-dir`: the binary, on PostgreSQL, backs itself up as it runs;
//! each backup is whole and sound, the oldest go, a restart does not start over, and a
//! failure is an alert until a backup succeeds.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "auto-backup-token-0123456789";

/// Stopped when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-auto-backup-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn runix(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(args)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .env_remove("RUNIX_DATABASE_URL")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

/// A server on the database, backing itself up as `options` say.
fn start(database: &str, data: &Path, options: &[&str]) -> (Child, String) {
    let mut server = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(data)
            .args(options)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_DATABASE_URL", database)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    let mut first = String::new();
    output.read_line(&mut first).unwrap();
    std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    (server, address)
}

/// The backups there, the oldest first.
fn backups(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("runix-"))
        .collect();
    names.sort();
    names
}

/// Waits until `what` gives something.
fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(address: &str, path: &str) -> String {
    http()
        .get(format!("{address}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn a_server_without_a_database_has_nothing_to_back_up() {
    let dir = folder("none");
    let (ok, said) = runix(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        dir.join("data").to_str().unwrap(),
        "--backup-dir",
        dir.join("backups").to_str().unwrap(),
    ]);
    assert!(!ok && said.contains("there is none"), "{said}");
    assert!(!dir.join("backups").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_server_backs_itself_up_and_says_when_it_cannot() {
    let (first, second) = match (
        runix_db::scratch::Postgres::start(),
        runix_db::scratch::Postgres::start(),
    ) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let dir = folder("server");
    let (data, kept) = (dir.join("data"), dir.join("backups"));
    let kept_text = kept.to_str().unwrap().to_owned();
    let often = [
        "--backup-dir",
        &kept_text,
        "--backup-every",
        "1s",
        "--backup-keep",
        "2",
    ];

    // It cannot write there (a file has that name): an alert, with why.
    std::fs::write(&kept, "in the way").unwrap();
    let (server, address) = start(&first.url, &data, &often);
    let alerts = until("no alert", || {
        let alerts = get(&address, "/api/v1/alerts");
        alerts.contains("backup-failed").then_some(alerts)
    });
    assert!(
        alerts.contains("the last backup failed (none yet)"),
        "{alerts}"
    );
    assert!(alerts.contains("critical"), "{alerts}");
    let submitted = http()
        .post(format!("{address}/api/v1/pipelines"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({
            "workflow": "name: kept\njobs:\n  build:\n    runner: linux\n    steps:\n      - run: 'true'\n",
            "source": { "repository": "https://github.com/acme/app.git", "revision": "main" },
        }))
        .unwrap();
    assert_eq!(submitted.status().as_u16(), 200);

    // Out of the way: tried again, and the alert goes.
    std::fs::remove_file(&kept).unwrap();
    let oldest = until("no backup", || backups(&kept).first().cloned());
    until("the alert stays", || {
        (!get(&address, "/api/v1/alerts").contains("backup-failed")).then_some(())
    });
    // One every second, two kept: the first ones go.
    until("the oldest stays", || {
        let now = backups(&kept);
        (now.len() == 2 && !now.contains(&oldest)).then_some(())
    });
    drop(server);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&kept).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "it holds the keys");
    }

    // Killed at any moment, each one that has its name is whole, and restores.
    let names = backups(&kept);
    for name in &names {
        let (ok, said) = runix(&[
            "restore",
            "--check",
            "--input",
            kept.join(name).to_str().unwrap(),
        ]);
        assert!(ok && said.contains("is sound"), "{said}");
    }
    let restored = dir.join("restored");
    let (ok, said) = runix(&[
        "restore",
        "--database",
        &second.url,
        "--data",
        restored.to_str().unwrap(),
        "--input",
        kept.join(names.last().unwrap()).to_str().unwrap(),
    ]);
    assert!(ok, "{said}");
    let (other, address) = start(&second.url, &restored, &[]);
    let pipelines = get(&address, "/api/v1/pipelines");
    assert!(pipelines.contains("\"kept\""), "{pipelines}");
    drop(other);

    // Started again, once a day: the last one is recent, none is made.
    let (_server, address) = start(
        &first.url,
        &data,
        &["--backup-dir", &kept_text, "--backup-every", "24h"],
    );
    get(&address, "/api/v1/health");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(backups(&kept), names);
    drop(_server);

    // The newest dated in the future (made while the clock was ahead) postpones nothing:
    // one is made now, and that one is left alone.
    for name in &names {
        std::fs::remove_dir_all(kept.join(name)).unwrap();
    }
    let ahead = "runix-20990101T000000Z";
    std::fs::create_dir(kept.join(ahead)).unwrap();
    let (_server, _) = start(
        &first.url,
        &data,
        &[
            "--backup-dir",
            &kept_text,
            "--backup-every",
            "24h",
            "--backup-keep",
            "1",
        ],
    );
    let made = until("no backup", || {
        (backups(&kept).len() == 2).then(|| backups(&kept))
    });
    assert_eq!(made[1], ahead);
    // Kept, though the other is dated after it: `--backup-keep 1` counts it alone.
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(backups(&kept), made);
    // Its checksums gone, it is a backup partly deleted, not one of an older RUNIX.
    std::fs::remove_file(kept.join(&made[0]).join("SHA256SUMS")).unwrap();
    let input = kept.join(&made[0]);
    let (ok, said) = runix(&["restore", "--check", "--input", input.to_str().unwrap()]);
    assert!(!ok && said.contains("SHA256SUMS: missing"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}
