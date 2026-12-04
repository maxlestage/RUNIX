//! The sandbox, for real, on the Linux it runs on: a command that takes more memory
//! than allowed is killed and said so; it cannot start more processes than allowed; it
//! has no network but a loopback; what it leaves running is stopped at the end. Where
//! this machine allows none of it (no cgroup the tests may create, no namespace), the
//! sandbox says what is not enforced, and the job runs anyway.

#![cfg(target_os = "linux")]

use std::process::{Command, Stdio};

use runix_sandbox::{Groups, Limits, Sandbox};

fn name(test: &str) -> String {
    format!("runix-test-{test}-{}", std::process::id())
}

fn sh(sandbox: &Sandbox, script: &str) -> std::process::Output {
    let mut command = Command::new("sh");
    command.args(["-c", script]).stdin(Stdio::null());
    sandbox.apply(&mut command);
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn memory_beyond_the_limit_is_killed_and_said() {
    let mut sandbox = Sandbox::new(
        &name("memory"),
        &Limits {
            memory: Some(64 * 1024 * 1024),
            ..Limits::default()
        },
    );
    let report = sandbox.report();
    if sandbox.groups().is_none() {
        assert!(
            report[0].starts_with("sandbox: not enforced: memory 64 MB, 1024 processes: "),
            "{report:?}"
        );
        eprintln!("skipped: {}", report[0]);
        return;
    }
    assert!(
        report[0].starts_with("sandbox: memory 64 MB, 1024 processes (cgroup v"),
        "{report:?}"
    );
    // Within the limit: fine.
    let out = sh(&sandbox, "head -c 16000000 /dev/zero | tail -c 1 | wc -c");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(sandbox.out_of_memory(), None);
    // `tail` keeps the last line, which never ends: 300 MB in memory.
    let out = sh(
        &sandbox,
        "head -c 300000000 /dev/zero | tail -c 1 >/dev/null; head -c 300000000 /dev/zero | tail > /dev/null",
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(
        sandbox.out_of_memory().as_deref(),
        Some("sandbox: killed for lack of memory (the job may use 64 MB)")
    );
    // Said once.
    assert_eq!(sandbox.out_of_memory(), None);
}

#[test]
fn processes_cpus_and_what_is_left_behind() {
    let sandbox = Sandbox::new(
        &name("processes"),
        &Limits {
            cpu: Some(2),
            processes: Some(8),
            ..Limits::default()
        },
    );
    let Some(groups) = sandbox.groups().cloned() else {
        eprintln!("skipped: {:?}", sandbox.report());
        return;
    };
    assert!(
        sandbox.report()[0].starts_with("sandbox: 2 CPUs, 8 processes (cgroup v"),
        "{:?}",
        sandbox.report()
    );
    // The command is in the group, and the limits are those asked.
    let out = sh(&sandbox, "cat /proc/self/cgroup");
    assert!(text(&out.stdout).contains(&name("processes")), "{out:?}");
    match &groups {
        Groups::V2(dir) => {
            assert_eq!(
                std::fs::read_to_string(dir.join("pids.max"))
                    .unwrap()
                    .trim(),
                "8"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("cpu.max")).unwrap().trim(),
                "200000 100000"
            );
        }
        Groups::V1(dirs) => {
            let pids = dirs.iter().find(|d| d.join("pids.max").is_file()).unwrap();
            assert_eq!(
                std::fs::read_to_string(pids.join("pids.max"))
                    .unwrap()
                    .trim(),
                "8"
            );
            let cpu = dirs
                .iter()
                .find(|d| d.join("cpu.cfs_quota_us").is_file())
                .unwrap();
            assert_eq!(
                std::fs::read_to_string(cpu.join("cpu.cfs_quota_us"))
                    .unwrap()
                    .trim(),
                "200000"
            );
        }
    }
    // No more than 8 processes at once.
    let out = sh(
        &sandbox,
        "for i in 1 2 3 4 5 6 7 8 9 10 11 12; do sleep 2 & done 2>&1; wait",
    );
    let said = text(&out.stdout) + &text(&out.stderr);
    assert!(
        said.contains("fork")
            || said.contains("Resource temporarily unavailable")
            || !out.status.success(),
        "{out:?}"
    );
    drop(sandbox);
    // Left running in the background: stopped at the end (a sandbox of its own: the
    // processes stopped above may linger as zombies where nothing reaps them).
    let sandbox = Sandbox::new(&name("left"), &Limits::default());
    let groups = sandbox.groups().cloned().unwrap();
    let out = sh(&sandbox, "sleep 60 >/dev/null 2>&1 & echo started");
    assert_eq!(text(&out.stdout).trim(), "started", "{out:?}");
    assert_eq!(sandbox.stop_all(), 1);
    assert_eq!(sandbox.stop_all(), 0);
    drop(sandbox);
    // The group is gone with it.
    match groups {
        Groups::V2(dir) => assert!(!dir.exists()),
        Groups::V1(dirs) => assert!(dirs.iter().all(|d| !d.exists())),
    }
}

#[test]
fn no_network_but_a_loopback() {
    let sandbox = Sandbox::new(
        &name("network"),
        &Limits {
            no_network: true,
            ..Limits::default()
        },
    );
    let report = sandbox.report().join("\n");
    if sandbox.network().is_none() {
        assert!(report.contains("not enforced: no network: "), "{report}");
        eprintln!("skipped: {report}");
        return;
    }
    assert!(report.contains("no network (a "), "{report}");
    // The interfaces it sees: only `lo`.
    let out = sh(
        &sandbox,
        "tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' '",
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out.stdout).trim(), "lo");
    // Outside, more than that.
    let out = Command::new("sh")
        .args(["-c", "tail -n +3 /proc/net/dev | wc -l"])
        .output()
        .unwrap();
    assert!(
        text(&out.stdout).trim().parse::<u32>().unwrap() > 1,
        "{out:?}"
    );
}

#[test]
fn capabilities_in_one_line() {
    let line = runix_sandbox::capabilities();
    assert!(line.starts_with("memory, CPUs and processes: "), "{line}");
    assert!(line.contains("; no network: "), "{line}");
}
