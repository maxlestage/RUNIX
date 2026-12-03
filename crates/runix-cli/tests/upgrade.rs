//! `runix server upgrade`, the binary, against a real PostgreSQL: a database at the
//! schema of an older RUNIX, what an upgrade would do (`--check`), the refusal while a
//! server is connected, the upgrade after a backup (the data kept), nothing more to do
//! after it, and the refusal of a database a later RUNIX wrote.

use std::path::{Path, PathBuf};
use std::process::Command;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-upgrade-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `runix server upgrade ARGS`: whether it passed, and what it said.
fn upgrade(url: &str, data: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["server", "upgrade", "--data"])
        .arg(data)
        .args(args)
        .env("RUNIX_DATABASE_URL", url)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

fn applied(url: &str) -> Vec<i64> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(runix_db::inspect(url))
        .unwrap()
        .1
}

#[test]
fn a_database_is_upgraded_after_its_backup() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let url = postgres.url.clone();
    let root = temp("db");
    let data = root.join("data");
    std::fs::create_dir_all(data.join("registry/generic/tool/1.0.0")).unwrap();
    std::fs::write(
        data.join("registry/generic/tool/1.0.0/tool.tar.gz"),
        b"tool",
    )
    .unwrap();
    std::fs::write(data.join("secrets.key"), [7u8; 32]).unwrap();

    // The schema of an older RUNIX (up to migration 20), with an agent in it.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let older = runtime.block_on(runix_db::upgrade(&url, Some(20))).unwrap();
    assert_eq!(older, (1..=20).collect::<Vec<i64>>());
    postgres
        .psql(
            "INSERT INTO agents (id, seq, name, secret_sha256, profile, capacity) \
             VALUES ('agent-1', 1, 'mac-mini', decode(repeat('ab', 32), 'hex'), '{}', 2)",
        )
        .unwrap();
    let known = runix_db::known_migrations();
    let pending: Vec<i64> = known.iter().copied().filter(|v| *v > 20).collect();
    assert!(!pending.is_empty());

    // What it would do: nothing changed.
    let (code, said) = upgrade(&url, &data, &["--check"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("20 migrations applied"), "{said}");
    for version in &pending {
        assert!(said.contains(&format!("  {version:04} ")), "{said}");
    }
    assert!(said.contains("--check: nothing was changed"), "{said}");
    assert_eq!(applied(&url).len(), 20);

    // A backup, or the word that none is wanted.
    let (code, said) = upgrade(&url, &data, &[]);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("--backup"), "{said}");

    // Never while a server is connected (an older one, still running).
    let mut server = postgres
        .psql_command("SELECT pg_sleep(60)", runix_db::APPLICATION)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while postgres
        .psql(&format!(
            "SELECT count(*) FROM pg_stat_activity WHERE application_name = '{}'",
            runix_db::APPLICATION
        ))
        .unwrap()
        == "0"
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the server never connected"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let backup = root.join("backup");
    let (code, said) = upgrade(&url, &data, &["--backup", backup.to_str().unwrap()]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("stop every server"), "{said}");
    assert!(!backup.exists());
    assert_eq!(applied(&url).len(), 20);
    let _ = server.kill();
    let _ = server.wait();
    postgres
        .psql(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = '{}'",
            runix_db::APPLICATION
        ))
        .unwrap();

    // Backed up, then upgraded: the data kept.
    let (code, said) = upgrade(&url, &data, &["--backup", backup.to_str().unwrap()]);
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains(&format!(
            "{} migrations applied: the database is at the schema",
            pending.len()
        )),
        "{said}"
    );
    assert_eq!(applied(&url), known);
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(backup.join("database/manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["migrations"],
        serde_json::json!((1..=20).collect::<Vec<i64>>())
    );
    let agents = std::fs::read_to_string(backup.join("database/agents.jsonl")).unwrap();
    assert!(agents.contains("mac-mini"), "{agents}");
    assert_eq!(
        std::fs::read(backup.join("data/registry/generic/tool/1.0.0/tool.tar.gz")).unwrap(),
        b"tool"
    );
    assert!(backup.join("data/secrets.key").exists());
    assert_eq!(
        postgres.psql("SELECT name FROM agents").unwrap(),
        "mac-mini"
    );

    // Nothing more to do.
    let (code, said) = upgrade(&url, &data, &["--no-backup"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("up to date: nothing to do"), "{said}");

    // A real server says who it is to PostgreSQL: an upgrade sees it. (The agent of
    // the test, with no real profile, is not one a server would load.)
    postgres.psql("DELETE FROM agents").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["server", "--listen", &format!("127.0.0.1:{port}"), "--data"])
        .arg(root.join("server-data"))
        .env("RUNIX_DATABASE_URL", &url)
        .env("RUNIX_TOKEN", "upgrade-test-token-0123456789")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let up = std::net::TcpStream::connect(("127.0.0.1", port)).is_ok_and(|mut s| {
            use std::io::{Read, Write};
            let _ = s.write_all(b"GET /health HTTP/1.0\r\n\r\n");
            let mut answer = String::new();
            let _ = s.read_to_string(&mut answer);
            answer.starts_with("HTTP/1.0 200") || answer.starts_with("HTTP/1.1 200")
        });
        if up {
            break;
        }
        if let Some(status) = server.try_wait().unwrap() {
            let mut said = String::new();
            use std::io::Read;
            let _ = server.stderr.take().unwrap().read_to_string(&mut said);
            panic!("the server stopped ({status}): {said}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the server never answered"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let plan = runtime.block_on(runix_db::upgrade_plan(&url)).unwrap();
    assert!(plan.servers > 0, "{plan:?}");
    let _ = server.kill();
    let _ = server.wait();

    // A database a later RUNIX wrote: this one never runs on it.
    postgres
        .psql(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (99990101, 'from a later RUNIX', true, '\\x00', 0)",
        )
        .unwrap();
    for args in [&["--check"][..], &["--no-backup"][..]] {
        let (code, said) = upgrade(&url, &data, args);
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("come from a later RUNIX"), "{said}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
