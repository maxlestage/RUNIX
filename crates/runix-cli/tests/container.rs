//! The image of RUNIX (the `Dockerfile` of the repository), built with Docker from this
//! `runix`: its server run in a container on PostgreSQL, as a user of its own, an agent
//! in another container registering with it, and the server started again on the same
//! volume and database, carrying on with the same keys and agents. Skipped where Docker
//! is not here. (On Linux: the containers share the network of the machine.)

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const TOKEN: &str = "container-test-token-0123456789";

fn docker(args: &[&str]) -> (bool, String) {
    let out = Command::new("docker").args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
            + &String::from_utf8_lossy(&out.stderr),
    )
}

/// Removed when dropped: containers, a volume, an image.
struct Cleanup(Vec<Vec<String>>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for args in self.0.iter().rev() {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let _ = docker(&args);
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent()
}

/// The agents the server lists, once it answers.
fn agents(address: &str) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Ok(mut r) = http()
            .get(format!("{address}/api/v1/agents"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            && r.status() == 200
        {
            return r.body_mut().read_json().unwrap();
        }
        assert!(Instant::now() < deadline, "the server never answered");
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn server(image: &str, name: &str, volume: &str, database: &str, port: u16) {
    let (ok, said) = docker(&[
        "run",
        "--detach",
        "--name",
        name,
        "--network",
        "host",
        "--env",
        &format!("RUNIX_TOKEN={TOKEN}"),
        "--env",
        &format!("RUNIX_DATABASE_URL={database}"),
        "--volume",
        &format!("{volume}:/var/lib/runix"),
        image,
        "server",
        "--listen",
        &format!("127.0.0.1:{port}"),
        "--data",
        "/var/lib/runix",
    ]);
    assert!(ok, "{said}");
}

#[test]
fn the_image_runs_a_server_and_an_agent() {
    if !docker(&["info"]).0 {
        eprintln!("skipped: no Docker here");
        return;
    }
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let id = std::process::id();
    let image = format!("runix-test-image:{id}");
    let volume = format!("runix-test-data-{id}");
    let first = format!("runix-test-server-{id}");
    let second = format!("runix-test-server-again-{id}");
    let agent = format!("runix-test-agent-{id}");
    let mut cleanup = Cleanup(vec![
        vec!["image".into(), "rm".into(), "--force".into(), image.clone()],
        vec![
            "volume".into(),
            "rm".into(),
            "--force".into(),
            volume.clone(),
        ],
    ]);
    for name in [&first, &second, &agent] {
        cleanup.0.push(vec![
            "rm".into(),
            "--force".into(),
            "--volumes".into(),
            name.clone(),
        ]);
    }

    // Built from this runix, alone in its context.
    let context = std::env::temp_dir().join(format!("runix-image-{id}"));
    let _ = std::fs::remove_dir_all(&context);
    std::fs::create_dir_all(&context).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_runix"), context.join("runix")).unwrap();
    let (ok, said) = docker(&[
        "build",
        "--quiet",
        "--build-arg",
        "BINARY=prebuilt",
        "--file",
        root().join("Dockerfile").to_str().unwrap(),
        "--tag",
        &image,
        context.to_str().unwrap(),
    ]);
    let _ = std::fs::remove_dir_all(&context);
    if !ok && (said.contains("429 Too Many Requests") || said.contains("toomanyrequests")) {
        eprintln!("skipped: the registry of the base image refuses for now ({said})");
        return;
    }
    assert!(ok, "{said}");
    let (ok, said) = docker(&["run", "--rm", &image, "--version"]);
    assert!(ok && said.starts_with("runix "), "{said}");

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let address = format!("http://127.0.0.1:{port}");
    server(&image, &first, &volume, &postgres.url, port);
    agents(&address);
    // Not root; its keys in its volume.
    let (ok, said) = docker(&["exec", &first, "id", "-u"]);
    assert!(ok && said == "10001", "{said}");
    let (ok, key) = docker(&["exec", &first, "sha256sum", "/var/lib/runix/secrets.key"]);
    assert!(ok, "{key}");

    // An agent of the image registers with it.
    let (ok, said) = docker(&[
        "run",
        "--detach",
        "--name",
        &agent,
        "--network",
        "host",
        "--env",
        &format!("RUNIX_TOKEN={TOKEN}"),
        &image,
        "agent",
        "run",
        "--server",
        &address,
        "--name",
        "container-agent",
    ]);
    assert!(ok, "{said}");
    let registered = |listed: &serde_json::Value| {
        listed
            .as_array()
            .into_iter()
            .flatten()
            .any(|a| a["name"] == "container-agent")
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let listed = agents(&address);
        if registered(&listed) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the agent never registered: {listed} {}",
            docker(&["logs", &agent]).1
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = docker(&["rm", "--force", "--volumes", &agent]);

    // Started again on the same volume and database: the same keys, the same agents.
    let (ok, said) = docker(&["rm", "--force", &first]);
    assert!(ok, "{said}");
    server(&image, &second, &volume, &postgres.url, port);
    let listed = agents(&address);
    assert!(registered(&listed), "{listed}");
    let (ok, again) = docker(&["exec", &second, "sha256sum", "/var/lib/runix/secrets.key"]);
    assert!(ok && again == key, "{again} / {key}");
    drop(cleanup);
}
