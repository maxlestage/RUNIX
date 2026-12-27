//! `runix doctor`, the binary, against a real server and a real database.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const TOKEN: &str = "doctor-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-doctor-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn server() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify: Default::default(),
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, runix_api::router(config)).await
            })
    });
    address
}

/// The doctor, in `dir`, with `token`: whether it passed, and what it said.
fn doctor(dir: &Path, token: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .arg("doctor")
        .args(args)
        .current_dir(dir)
        .env("RUNIX_TOKEN", token)
        .env_remove("RUNIX_DATABASE_URL")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

#[test]
fn the_doctor_says_what_is_wrong_and_what_is_right() {
    let here = temp("project");
    let server = server();

    let (ok, out) = doctor(&here, TOKEN, &["--server", &server]);
    assert!(ok, "{out}");
    for said in [
        "✓ runix ",
        "GB free where the jobs run",
        "✓ git version",
        "✓ its clock agrees with this one",
        "✓ the token is accepted",
        &format!("✓ the same version, {}", env!("CARGO_PKG_VERSION")),
        "✓ artifact store: a file written, read back and checked",
        "✓ secrets: the key opens",
        "0 problems",
    ] {
        assert!(out.contains(said), "{said}:\n{out}");
    }
    // How long the server took, and a warning when that is long: this machine may be busy.
    let (before, after) = out.split_once(&format!(" {server} answers in ")).unwrap();
    let took: u64 = after.split(' ').next().unwrap().parse().unwrap();
    let mark = if took > 500 { "!" } else { "✓" };
    assert!(before.ends_with(mark), "{out}");

    // Another token: refused, and the doctor fails.
    let (ok, out) = doctor(&here, "not-the-token-0123456789", &["--server", &server]);
    assert!(!ok);
    assert!(out.contains("✗ the token is refused"), "{out}");

    // Nobody there.
    let (ok, out) = doctor(&here, TOKEN, &["--server", "http://127.0.0.1:9"]);
    assert!(!ok);
    assert!(out.contains("does not answer"), "{out}");

    // A workflow that does not hold.
    std::fs::create_dir_all(here.join(".runix")).unwrap();
    std::fs::write(
        here.join(".runix/pipeline.yml"),
        "jobs:\n  test:\n    runner: linux\n    depends_on: [build]\n    steps:\n      - run: make\n",
    )
    .unwrap();
    let (ok, out) = doctor(&here, TOKEN, &["--json"]);
    assert!(!ok);
    let checks: serde_json::Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    let project = checks
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["area"] == "project")
        .unwrap();
    assert_eq!(project["level"], "fail");
    assert!(
        project["text"].as_str().unwrap().contains("build"),
        "{project}"
    );

    // A database: new, then migrated by a server.
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped the database: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    std::fs::remove_dir_all(here.join(".runix")).unwrap();
    let known = runix_db::known_migrations().len();
    let (ok, out) = doctor(&here, TOKEN, &["--database", &postgres.url]);
    assert!(ok, "{out}");
    assert!(out.contains("✓ PostgreSQL 18"), "{out}");
    assert!(
        out.contains(&format!(
            "! no migration yet: the server applies the {known} of this version"
        )),
        "{out}"
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(runix_db::Db::connect(&postgres.url))
        .unwrap();
    let (ok, out) = doctor(&here, TOKEN, &["--database", &postgres.url]);
    assert!(ok, "{out}");
    assert!(
        out.contains(&format!("✓ {known} of {known} migrations: up to date")),
        "{out}"
    );
    let (ok, out) = doctor(
        &here,
        TOKEN,
        &["--database", "postgres://runix:wrong@127.0.0.1:9/runix"],
    );
    assert!(!ok);
    assert!(out.contains("✗ cannot connect"), "{out}");
}
