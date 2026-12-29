//! The sandbox, for real, on the system it runs on. On Linux: a command that takes more memory
//! than allowed is killed and said so; it cannot start more processes than allowed; it
//! has no network but a loopback; what it leaves running is stopped at the end. Where
//! this machine allows none of it (no cgroup the tests may create, no namespace), the
//! sandbox says what is not enforced, and the job runs anyway.

#![cfg(unix)]

#[cfg(target_os = "macos")]
use std::io::Write as _;
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
use runix_sandbox::Groups;
use runix_sandbox::{Limits, Sandbox};

fn name(test: &str) -> String {
    format!("runix-test-{test}-{}", std::process::id())
}

fn sh(sandbox: &Sandbox, script: &str) -> std::process::Output {
    let mut command = sandbox.command("sh", &["-c", script]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    sandbox.track(child.id());
    child.wait_with_output().unwrap()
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
    // Held by a control group, or else watched.
    assert!(
        report[0].starts_with("sandbox: memory 64 MB, 1024 processes (cgroup v")
            || report[0].starts_with(
                "sandbox: memory 64 MB, 1024 processes (watched every 100 ms: its process groups)"
            ),
        "{report:?}"
    );
    assert!(
        !report.iter().any(|l| l.contains("not enforced")
            && !l.contains("not enforced: system calls: the agent is not root")),
        "{report:?}"
    );
    // Within the limit: fine.
    let out = sh(&sandbox, "head -c 16000000 /dev/zero | tail -c 1 | wc -c");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(sandbox.out_of_memory(), None);
    // `tail` keeps the last line, which never ends: 300 MB in memory, kept 10 seconds.
    let out = sh(
        &sandbox,
        "head -c 300000000 /dev/zero | tail -c 1 >/dev/null; (head -c 300000000 /dev/zero; sleep 10) | tail > /dev/null",
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(
        sandbox.out_of_memory().as_deref(),
        Some("sandbox: killed for lack of memory (the job may use 64 MB)")
    );
    // Said once.
    assert_eq!(sandbox.out_of_memory(), None);
}

#[cfg(target_os = "linux")]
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
        // As root, where cgroup v2 has its controllers (a host with systemd), a group of
        // its own is what RUNIX_REQUIRE_ISOLATION asks for too.
        let controllers =
            std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
        // SAFETY: geteuid has no precondition.
        let root = unsafe { libc::geteuid() } == 0;
        let why = format!("{:?}", sandbox.report());
        if root && controllers.split_whitespace().any(|c| c == "pids") {
            skip(&why);
        } else {
            eprintln!("skipped: {why}");
        }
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

#[cfg(target_os = "linux")]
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
        skip(&report);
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
fn too_many_processes_without_a_group_are_stopped_and_said() {
    let mut sandbox = Sandbox::new(
        &name("crowd"),
        &Limits {
            cpu: Some(1),
            processes: Some(8),
            ..Limits::default()
        },
    );
    if sandbox.groups().is_some() {
        eprintln!(
            "skipped: a control group holds them here: {:?}",
            sandbox.report()
        );
        return;
    }
    // The system calls are not filtered where the agent is not root: said apart.
    let report: Vec<String> = sandbox
        .report()
        .into_iter()
        .filter(|l| !l.contains("not enforced: system calls: the agent is not root"))
        .collect();
    assert_eq!(
        report,
        [
            "sandbox: 1 CPU, 8 processes (watched every 100 ms: its process groups); what it leaves running is stopped (its process groups)"
        ],
    );
    // Within the limit: fine.
    let out = sh(&sandbox, "sleep 0.3 & sleep 0.3 & wait; echo fine");
    assert_eq!(text(&out.stdout).trim(), "fine", "{out:?}");
    assert_eq!(sandbox.too_many_processes(), None);
    // Twelve at once, for 10 seconds: stopped, the shell with them, before it goes on.
    for round in 1..=5 {
        let started = std::time::Instant::now();
        let out = sh(
            &sandbox,
            "for i in 1 2 3 4 5 6 7 8 9 10 11 12; do sleep 10 & done; wait; echo all",
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(8),
            "round {round}: {out:?}"
        );
        assert_ne!(text(&out.stdout).trim(), "all", "round {round}: {out:?}");
        assert_eq!(
            sandbox.kills(),
            ["sandbox: stopped for too many processes (the job may run 8 at once)"]
        );
    }
    assert_eq!(sandbox.kills(), Vec::<String>::new());
}

#[test]
fn a_workspace_beyond_its_disk_is_stopped_and_said() {
    let workspace = std::env::temp_dir().join(name("disk"));
    let _ = std::fs::remove_dir_all(&workspace);
    std::fs::create_dir_all(workspace.join("deep/er")).unwrap();
    let mut sandbox = Sandbox::new(
        &name("disk"),
        &Limits {
            disk: Some(10 * 1024 * 1024),
            workspace: Some(workspace.clone()),
            ..Limits::default()
        },
    );
    assert!(
        sandbox.report()[0].contains("disk 10 MB in its workspace (measured every 1 s)"),
        "{:?}",
        sandbox.report()
    );
    let w = workspace.display();
    // Within: fine, and measured as written.
    let out = sh(
        &sandbox,
        &format!("head -c 4000000 /dev/zero > {w}/deep/er/small; sleep 1.5; echo within"),
    );
    assert_eq!(text(&out.stdout).trim(), "within", "{out:?}");
    assert_eq!(sandbox.kills(), Vec::<String>::new());
    let taken = runix_sandbox::taken(&workspace);
    assert!((4_000_000..5_000_000).contains(&taken), "{taken}");
    // Beyond, while it runs: stopped.
    let started = std::time::Instant::now();
    let out = sh(
        &sandbox,
        &format!("head -c 50000000 /dev/zero > {w}/big; sleep 20; echo never"),
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "{out:?}"
    );
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(
        sandbox.kills(),
        ["sandbox: stopped for lack of disk (the workspace of the job may take 10 MB)"]
    );
    // Nothing running: nothing more to stop, nothing more said.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(sandbox.kills(), Vec::<String>::new());
    drop(sandbox);
    std::fs::remove_dir_all(&workspace).unwrap();
}

#[test]
fn cpus_without_a_group_are_held_by_pauses() {
    let sandbox = Sandbox::new(
        &name("cpu"),
        &Limits {
            cpu: Some(1),
            ..Limits::default()
        },
    );
    if sandbox.groups().is_some() {
        eprintln!(
            "skipped: a control group holds them here: {:?}",
            sandbox.report()
        );
        return;
    }
    // Three loops that never wait, for 3 seconds: three CPUs where there are, one here.
    // `times` says the time of CPU of what the shell collected.
    let busy = "while :; do :; done";
    let script = format!(
        "({busy}) & a=$!; ({busy}) & b=$!; ({busy}) & c=$!; sleep 3; kill $a $b $c; wait; times"
    );
    let cpu = |sandbox: Option<&Sandbox>| {
        let started = std::time::Instant::now();
        let out = match sandbox {
            Some(sandbox) => sh(sandbox, &script),
            None => Command::new("sh").args(["-c", &script]).output().unwrap(),
        };
        let said = text(&out.stdout);
        let children = said.lines().nth(1).unwrap_or_default();
        let used: f64 = children.split_whitespace().map(minutes_seconds).sum();
        (used / started.elapsed().as_secs_f64(), said)
    };
    let (free, said) = cpu(None);
    eprintln!("free: {said}");
    let (held, said) = cpu(Some(&sandbox));
    eprintln!("held: {said}");
    eprintln!("CPUs used: {free:.2} free, {held:.2} held to 1");
    assert!(held > 0.3, "{held:.2}: {said}");
    assert!(held < 1.4, "held to 1 CPU, it used {held:.2}");
    if free > 2.0 {
        assert!(held < free / 1.8, "{held:.2} held, {free:.2} free");
    }
}

/// `1m2.500s`, as `times` writes it, in seconds.
fn minutes_seconds(text: &str) -> f64 {
    let (minutes, seconds) = text.trim_end_matches('s').split_once('m').unwrap();
    minutes.parse::<f64>().unwrap() * 60.0 + seconds.parse::<f64>().unwrap()
}

#[test]
fn capabilities_in_one_line() {
    let line = runix_sandbox::capabilities();
    assert!(line.starts_with("memory, CPUs and processes: "), "{line}");
    assert!(line.contains("; no network: "), "{line}");
}

#[test]
fn what_a_command_leaves_running_is_stopped() {
    let sandbox = Sandbox::new(&name("left-alone"), &Limits::default());
    let out = sh(&sandbox, "sleep 60 >/dev/null 2>&1 & echo started");
    assert_eq!(text(&out.stdout).trim(), "started", "{out:?}");
    assert_eq!(sandbox.stop_all(), 1, "{:?}", sandbox.report());
    assert_eq!(sandbox.stop_all(), 0);
    if sandbox.groups().is_none() {
        assert!(
            sandbox
                .report()
                .iter()
                .any(|l| l.contains("what it leaves running is stopped (its process groups)")),
            "{:?}",
            sandbox.report()
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn no_network_on_a_mac_but_the_loopback() {
    use std::time::{Duration, Instant};

    let sandbox = Sandbox::new(
        &name("seatbelt"),
        &Limits {
            no_network: true,
            ..Limits::default()
        },
    );
    assert_eq!(
        sandbox.network(),
        Some(runix_sandbox::Isolation::Seatbelt),
        "{:?}",
        sandbox.report()
    );
    assert!(
        sandbox.report()[0].contains("no network (a Seatbelt profile)"),
        "{:?}",
        sandbox.report()
    );
    // The loopback: a server here, reached from inside.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            if let Ok((mut stream, _)) = listener.accept() {
                stream.set_nonblocking(false).unwrap();
                let mut request = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut request);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok");
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    });
    let out = sh(
        &sandbox,
        &format!("curl -sS -m 10 http://127.0.0.1:{port}/"),
    );
    assert_eq!(text(&out.stdout), "ok", "{out:?}");
    assert!(server.join().unwrap());
    // Elsewhere: refused, by address as by name.
    let out = sh(&sandbox, "curl -sS -m 10 -o /dev/null http://1.1.1.1/");
    assert!(!out.status.success(), "{out:?}");
    let out = sh(&sandbox, "curl -sS -m 10 -o /dev/null https://github.com");
    assert!(!out.status.success(), "{out:?}");
    // The same request without the sandbox goes through, where this Mac has a network.
    let plain = Command::new("curl")
        .args(["-sS", "-m", "10", "-o", "/dev/null", "https://github.com"])
        .output()
        .unwrap();
    if !plain.status.success() {
        eprintln!("this Mac has no network: only the refusal was checked");
    }
}

/// A server of plain HTTP on `address`, that answers `body` to every request.
#[cfg(target_os = "linux")]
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

/// What a sandbox with `network: restricted` should cut its network with here.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const FENCE: (runix_sandbox::Isolation, &str) = if cfg!(target_os = "linux") {
    (runix_sandbox::Isolation::Joined, "a namespace of its own")
} else {
    (runix_sandbox::Isolation::Seatbelt, "a Seatbelt profile")
};

/// Runs `script` in `sandbox`, with its environment: its exit code, stdout and stderr.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_fenced(sandbox: &Sandbox, script: &str) -> (Option<i32>, String, String) {
    let mut command = sandbox.command("sh", &["-c", script]);
    command
        .envs(sandbox.env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    sandbox.track(child.id());
    let out = child.wait_with_output().unwrap();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// `network: restricted`: no network but its loopback, where its proxy listens, the only
/// way to the hosts it may reach; the others are refused, and said. (On Linux: a server
/// of this machine on an address of the loopback of the agent, not the job's.)
#[cfg(target_os = "linux")]
#[test]
fn only_the_hosts_it_may_reach_through_its_proxy() {
    let address = "127.0.0.2".to_owned();
    let port = serve(&address, "hello from outside");
    let mut sandbox = Sandbox::new(
        &name("egress"),
        &Limits {
            no_network: true,
            hosts: Some(runix_sandbox::egress::Hosts {
                allow: vec![
                    format!("{address}:{port}"),
                    "github.com".into(),
                    "localhost".into(),
                    "169.254.169.254".into(),
                ],
                deny: vec!["gist.github.com".into()],
                // Inside, the agent lets its jobs reach only this server.
                internal: vec![address.clone()],
            }),
            ..Limits::default()
        },
    );
    let report = sandbox.report().join("\n");
    if sandbox.network() != Some(FENCE.0) {
        assert!(
            report.contains("not enforced: its allow-list: "),
            "{report}"
        );
        skip(&report);
        return;
    }
    assert!(
        report.contains(&format!(
            "network only through its proxy, to {address}:{port}, github.com, localhost, 169.254.169.254 (not gist.github.com); inside, only {address} ({})",
            FENCE.1
        )),
        "{report}"
    );
    // Its interfaces: only its loopback, the same for each of its commands.
    let (_, interfaces, _) = run_fenced(
        &sandbox,
        "tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' '",
    );
    assert_eq!(interfaces.trim(), "lo");
    // The allowed host, through its proxy: plain HTTP, and in a tunnel.
    let url = format!("http://{address}:{port}/");
    let (code, body, err) = run_fenced(&sandbox, &format!("curl -sS --max-time 20 {url}"));
    assert_eq!(
        (code, body.as_str()),
        (Some(0), "hello from outside"),
        "{err}"
    );
    let (code, body, err) = run_fenced(
        &sandbox,
        &format!("curl -sS --max-time 20 --proxytunnel {url}"),
    );
    assert_eq!(
        (code, body.as_str()),
        (Some(0), "hello from outside"),
        "{err}"
    );
    // Not without it: the job has no way there of its own.
    let (code, _, _) = run_fenced(
        &sandbox,
        &format!("curl -sS --max-time 5 --noproxy '*' {url}"),
    );
    assert_ne!(code, Some(0));
    // Another port of it is refused.
    let (code, body, _) = run_fenced(
        &sandbox,
        &format!("curl -s --max-time 20 -w ' %{{http_code}}' http://{address}:81/"),
    );
    assert_eq!(code, Some(0));
    assert!(
        body.ends_with(" 403")
            && body.contains(&format!(
                "the port 81 of {address} is not in the allow-list"
            )),
        "{body}"
    );
    // Another host is refused, in plain HTTP and in a tunnel; a denied one too.
    let (code, body, _) = run_fenced(
        &sandbox,
        "curl -s --max-time 20 -w ' %{http_code}' http://example.com/",
    );
    assert_eq!(code, Some(0));
    assert!(
        body.ends_with(" 403") && body.contains("example.com is not in the allow-list"),
        "{body}"
    );
    let (code, _, err) = run_fenced(&sandbox, "curl -sS --max-time 20 https://example.org/");
    assert_ne!(code, Some(0));
    assert!(err.contains("403"), "{err}");
    let (code, _, err) = run_fenced(&sandbox, "curl -sS --max-time 20 https://gist.github.com/");
    assert_ne!(code, Some(0));
    assert!(err.contains("403"), "{err}");
    // Inside, what the agent does not allow is refused, even when the job allows it: a
    // name that resolves there, the metadata of a cloud.
    let (code, body, _) = run_fenced(
        &sandbox,
        &format!(
            "curl -s --max-time 20 -w ' %{{http_code}}' --noproxy '' http://localhost:{port}/"
        ),
    );
    assert_eq!(code, Some(0));
    // Its first address, by the resolver of the machine: 127.0.0.1 or ::1.
    let local = ["127.0.0.1", "::1"]
        .into_iter()
        .find(|ip| body.contains(&format!("localhost is an address inside ({ip})")));
    assert!(body.ends_with(" 403") && local.is_some(), "{body}");
    let local = local.unwrap();
    let (code, body, _) = run_fenced(
        &sandbox,
        "curl -s --max-time 20 -w ' %{http_code}' http://169.254.169.254/latest/meta-data/",
    );
    assert_eq!(code, Some(0));
    assert!(
        body.ends_with(" 403") && body.contains("169.254.169.254 is an address inside"),
        "{body}"
    );
    // Each refusal said once.
    let said = sandbox.kills();
    assert_eq!(
        said,
        [
            &format!(
                "sandbox: network: {address}:81 refused (its allow-list names other ports of it)"
            ),
            "sandbox: network: example.com refused (not in its allow-list)",
            "sandbox: network: example.org refused (not in its allow-list)",
            "sandbox: network: gist.github.com refused (in its deny-list)",
            &format!("sandbox: network: localhost refused (an address inside, {local})"),
            "sandbox: network: 169.254.169.254 refused (an address inside, 169.254.169.254)",
        ],
        "{said:?}"
    );
    assert!(sandbox.kills().is_empty());
}

/// The same, to a host of the Internet, on Linux and macOS: HTTPS, its name resolved by
/// the proxy (on Linux, the job has no DNS), through the proxy of the agent when it has
/// one; not reached without it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_host_of_the_internet_it_may_reach() {
    let sandbox = Sandbox::new(
        &name("egress-internet"),
        &Limits {
            no_network: true,
            hosts: Some(runix_sandbox::egress::Hosts {
                allow: vec!["github.com".into()],
                ..Default::default()
            }),
            ..Limits::default()
        },
    );
    if sandbox.network() != Some(FENCE.0) {
        skip(&format!("{:?}", sandbox.report()));
        return;
    }
    let (code, out, err) = run_fenced(
        &sandbox,
        "curl -sS --max-time 30 -o /dev/null -w '%{http_code}' https://github.com/maxlestage/RUNIX",
    );
    assert_eq!((code, out.as_str()), (Some(0), "200"), "{err}");
    // Not without its proxy.
    let (code, _, _) = run_fenced(
        &sandbox,
        "curl -sS --max-time 10 --noproxy '*' -o /dev/null https://github.com/maxlestage/RUNIX",
    );
    assert_ne!(code, Some(0), "reached without its proxy");
    // Nor another host.
    let (code, _, err) = run_fenced(&sandbox, "curl -sS --max-time 20 https://example.com/");
    assert_ne!(code, Some(0));
    assert!(err.contains("403"), "{err}");
    if cfg!(target_os = "linux") {
        let (code, _, _) = run_fenced(&sandbox, "getent hosts github.com");
        assert_ne!(code, Some(0), "the job resolved a name");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn system_calls_beyond_the_job_are_refused() {
    let sandbox = Sandbox::new(&name("syscalls"), &Limits::default());
    let report = sandbox.report().join("\n");
    if !report.contains("system calls refused (a seccomp filter") {
        return skip(&report);
    }
    // Each command of the job, and what it starts, is under the filter.
    let out = sh(&sandbox, "grep '^Seccomp:' /proc/self/status");
    assert_eq!(text(&out.stdout).trim(), "Seccomp:\t2", "{out:?}");
    // What a job does still works: processes, pipes, files, an exit code.
    let out = sh(
        &sandbox,
        "echo hello | tr a-z A-Z; ls / > /dev/null; (exit 3); echo $?",
    );
    assert_eq!(text(&out.stdout), "HELLO\n3\n", "{out:?}");
    // What reaches beyond it does not, even as root.
    let dir = std::env::temp_dir().join(name("syscalls-mount"));
    std::fs::create_dir_all(&dir).unwrap();
    for script in [
        "unshare --net true".to_owned(),
        "unshare --mount true".to_owned(),
        format!("mount -t tmpfs none {}", dir.display()),
        "nsenter --target 1 --net true".to_owned(),
    ] {
        let out = sh(&sandbox, &script);
        assert!(!out.status.success(), "{script}: {out:?}");
        let said = text(&out.stderr).to_lowercase();
        assert!(
            said.contains("not permitted") || said.contains("permission denied"),
            "{script}: {said}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
    // Without the sandbox, the same root may.
    let out = Command::new("unshare")
        .args(["--net", "true"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}
