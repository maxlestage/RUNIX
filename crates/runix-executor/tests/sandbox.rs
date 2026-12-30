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

/// A test the system here does not allow says so and stops; unless
/// `RUNIX_REQUIRE_ISOLATION` is set (in CI, as root), where it must run, and fails.
fn skip(why: &str) {
    assert!(
        std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
        "RUNIX_REQUIRE_ISOLATION: it must run here, but: {why}"
    );
    eprintln!("skipped: {why}");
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
    // All held, but the system calls where the agent is not root (they are not filtered
    // there, and the log says so).
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("runix: sandbox: not enforced")
                && !l.starts_with(
                    "runix: sandbox: not enforced: system calls: the agent is not root"
                )),
        "{lines:#?}"
    );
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
          LC_ALL=C bash -c 'exec 3<>/dev/tcp/127.0.0.1/1' 2>&1 | grep -o 'Connection refused' || true
      - run: sleep 60 > /dev/null 2>&1 &
"#,
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    if said(&lines, "runix: sandbox: not enforced: no network") {
        skip(&format!(
            "the network is not cut on this machine: {lines:#?}"
        ));
    } else {
        assert!(lines.contains(&"interfaces lo ".to_owned()), "{lines:#?}");
        // Up: nobody listens there, where a loopback that is down reaches nothing.
        assert!(
            lines.contains(&"Connection refused".to_owned()),
            "{lines:#?}"
        );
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

/// `network: restricted` with its `hosts`: each step reaches the hosts allowed through
/// the proxy of the job, and no other; what is refused is said in its log.
/// (A site that answers 504 for a moment is asked again: it was reached.)
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_restricted_job_reaches_only_its_hosts() {
    let dir = project("restricted");
    let runner = std::env::consts::OS;
    let page = "https://github.com/maxlestage/RUNIX";
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  fenced:
    runner: {runner}
    resources:
      network: restricted
      hosts:
        allow: [github.com]
    steps:
      - run: curl -sS --max-time 30 --retry 4 -o /dev/null -w 'github.com %{{http_code}}\n' {page}
      - run: |
          curl -s --max-time 20 -o /dev/null -w 'example.com %{{http_code}}\n' http://example.com/
          if curl -s --max-time 10 --noproxy '*' -o /dev/null {page}; then echo direct; else echo "no way of its own"; fi
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    if said(&lines, "runix: sandbox: not enforced: its allow-list") {
        skip(&format!(
            "no way to its allow-list on this machine: {lines:#?}"
        ));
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
                "network only through its proxy, to github.com ({how})"
            ))),
        "{lines:#?}"
    );
    for line in [
        "github.com 200",
        "example.com 403",
        "no way of its own",
        "runix: sandbox: network: example.com refused (not in its allow-list)",
    ] {
        assert!(lines.contains(&line.to_owned()), "{line}: {lines:#?}");
    }
    // The page came by its proxy, which counts it.
    let usage = report.jobs[0].usage.expect("measured");
    assert!(
        usage.received > Some(20_000) && usage.sent > Some(500),
        "{usage:?}"
    );
}
