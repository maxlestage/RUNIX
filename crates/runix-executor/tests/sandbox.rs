//! Jobs on the machine itself, held by the sandbox: a job that asks for 64 MB and takes
//! more is killed, and its log says why (a control group on Linux, a watcher of its
//! processes on macOS); a job without network sees only a loopback
//! (Linux); what a job leaves running is stopped with it (Linux and macOS). Where this
//! machine allows none of it, the log of the job says what is not enforced, and the job
//! runs.
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runix_executor::{Event, Options, Outcome, Report, Stream, run};
use runix_workflow::{Context, parse, plan};

fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-sandboxed-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn go(dir: &PathBuf, workflow: &str) -> (Report, Vec<String>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut options = Options::new(dir);
    options.on_event = Arc::new(move |event| {
        if let Event::Line { stream, text, .. } = event {
            let mark = if *stream == Stream::Runix {
                "runix: "
            } else {
                ""
            };
            sink.lock().unwrap().push(format!("{mark}{text}"));
        }
    });
    let report = run(
        &plan(&parse(workflow).unwrap(), &Context::default()),
        &options,
    )
    .unwrap();
    let lines = lines.lock().unwrap().clone();
    (report, lines)
}

fn said(lines: &[String], start: &str) -> bool {
    lines.iter().any(|l| l.starts_with(start))
}

#[test]
fn a_job_on_the_machine_is_held_to_its_resources() {
    let dir = project("memory");
    let os = std::env::consts::OS;
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  greedy:
    runner: {os}
    resources:
      memory: 64MB
      disk: 1GB
    steps:
      - run: echo within && head -c 16000000 /dev/zero | tail -c 1 | wc -c
      - run: (head -c 300000000 /dev/zero; sleep 10) | tail > /dev/null
"#
        ),
    );
    assert!(
        lines.iter().any(|l| l.starts_with("runix: sandbox: ")
            && l.contains("; disk 1 GB in its workspace (measured every 1 s)")),
        "{lines:#?}"
    );
    assert!(!said(&lines, "runix: sandbox: not enforced"), "{lines:#?}");
    // Held by a control group, or else watched.
    assert!(
        said(
            &lines,
            "runix: sandbox: memory 64 MB, 1024 processes (cgroup v"
        ) || said(
            &lines,
            "runix: sandbox: memory 64 MB, 1024 processes (watched every 100 ms"
        ),
        "{lines:#?}"
    );
    assert_eq!(report.outcome, Outcome::Failed, "{lines:#?}");
    assert!(lines.contains(&"within".to_owned()), "{lines:#?}");
    assert!(
        lines.contains(
            &"runix: sandbox: killed for lack of memory (the job may use 64 MB)".to_owned()
        ),
        "{lines:#?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_job_without_network_and_what_it_leaves_running() {
    let dir = project("network");
    let (report, lines) = go(
        &dir,
        r#"jobs:
  offline:
    runner: linux
    resources:
      network: none
    steps:
      - run: |
          echo "interfaces $(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\n' ' ')"
      - run: sleep 60 > /dev/null 2>&1 &
"#,
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    if said(&lines, "runix: sandbox: not enforced: no network") {
        eprintln!("skipped: the network is not cut on this machine: {lines:#?}");
    } else {
        assert!(lines.contains(&"interfaces lo ".to_owned()), "{lines:#?}");
    }
    assert!(
        lines.contains(&"runix: sandbox: 1 process left running, stopped".to_owned()),
        "{lines:#?}"
    );
}

#[test]
fn what_a_job_leaves_running_is_stopped_with_it() {
    let dir = project("left");
    let os = std::env::consts::OS;
    let (report, lines) = go(
        &dir,
        &format!(
            "jobs:\n  daemon:\n    runner: {os}\n    resources:\n      cpu: 1\n    steps:\n      - run: sleep 60 > /dev/null 2>&1 &\n      - run: echo done\n"
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    assert!(lines.contains(&"done".to_owned()), "{lines:#?}");
    assert!(
        lines.contains(&"runix: sandbox: 1 process left running, stopped".to_owned()),
        "{lines:#?}"
    );
}

#[test]
fn a_job_that_writes_beyond_its_disk_is_stopped() {
    let dir = project("disk");
    let os = std::env::consts::OS;
    let started = std::time::Instant::now();
    let (report, lines) = go(
        &dir,
        &format!(
            "jobs:\n  writer:\n    runner: {os}\n    resources:\n      disk: 10MB\n    steps:\n      - run: head -c 4000000 /dev/zero > small && echo within\n      - run: head -c 50000000 /dev/zero > big && sleep 20 && echo never\n"
        ),
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "{lines:#?}"
    );
    assert_eq!(report.outcome, Outcome::Failed, "{lines:#?}");
    assert!(lines.contains(&"within".to_owned()), "{lines:#?}");
    assert!(!lines.contains(&"never".to_owned()), "{lines:#?}");
    assert!(
        lines.contains(
            &"runix: sandbox: stopped for lack of disk (the workspace of the job may take 10 MB)"
                .to_owned()
        ),
        "{lines:#?}"
    );
}

/// An address of this machine the job has no way to of its own: on Linux, one of the
/// loopback of the agent (the job has its own); on macOS, one of its network (Seatbelt
/// leaves the job only the loopback).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn outside_address() -> Option<String> {
    if cfg!(target_os = "linux") {
        return Some("127.0.0.2".into());
    }
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}

/// A server of plain HTTP on `address`, that answers `body` to every request.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn serve(address: &str, body: &'static str) -> u16 {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind((address, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

/// `network: restricted` with its `hosts`: each step reaches the hosts allowed through
/// the proxy of the job, and no other; what is refused is said in its log.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_restricted_job_reaches_only_its_hosts() {
    let Some(address) = outside_address() else {
        eprintln!("skipped: no address of this machine outside its loopback");
        return;
    };
    let port = serve(&address, "allowed");
    let dir = project("restricted");
    let runner = std::env::consts::OS;
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  fenced:
    runner: {runner}
    resources:
      network: restricted
      hosts:
        allow: ["{address}"]
    steps:
      - run: echo "got $(curl -sS --max-time 20 http://{address}:{port}/)"
      - run: |
          curl -s --max-time 20 -o /dev/null -w 'example.com %{{http_code}}\n' http://example.com/
          if curl -s --max-time 5 --noproxy '*' http://{address}:{port}/; then echo direct; else echo "no way of its own"; fi
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    if said(&lines, "runix: sandbox: not enforced: its allow-list") {
        eprintln!("skipped: no way to its allow-list on this machine: {lines:#?}");
        return;
    }
    let how = if cfg!(target_os = "linux") {
        "a namespace of its own"
    } else {
        "a Seatbelt profile"
    };
    assert!(
        lines.iter().any(|l| l.starts_with("runix: sandbox: ")
            && l.contains(&format!(
                "network only through its proxy, to {address} ({how})"
            ))),
        "{lines:#?}"
    );
    for line in [
        "got allowed",
        "example.com 403",
        "no way of its own",
        "runix: sandbox: network: example.com refused (not in its allow-list)",
    ] {
        assert!(lines.contains(&line.to_owned()), "{line}: {lines:#?}");
    }
}
