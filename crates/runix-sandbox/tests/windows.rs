//! The sandbox of Windows, for real: a Job Object of its own for each job. Memory beyond
//! its limit is refused, a process beyond its limit is not created, its CPUs are a hard
//! cap, and what it leaves running is stopped; each refusal is said. Without network, an
//! AppContainer of its own: a server of the machine out of reach, its workspace and its
//! temporary folder written, the folder of the user not even read.
//!
//! The commands of these tests are this test program itself, run again as a child
//! (`child` below, which does something only when `RUNIX_SANDBOX_CHILD` says what):
//! it waits to be told to go, once it is in the Job Object.

#![cfg(windows)]

use std::io::{Read as _, Write as _};
use std::os::windows::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use runix_sandbox::{Limits, Sandbox};

/// No console of their own (no `conhost.exe` beside them, in their Job Object).
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn name(test: &str) -> String {
    format!("runix-test-{test}-{}", std::process::id())
}

/// Runs this program as a child doing `what`, in `sandbox` when there is one: its exit
/// code and its output.
fn run_child(sandbox: Option<&Sandbox>, what: &str) -> (Option<i32>, String) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["child", "--exact", "--nocapture", "--test-threads=1"])
        .env("RUNIX_SANDBOX_CHILD", what)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(sandbox) = sandbox {
        sandbox.track(child.id());
    }
    writeln!(child.stdin.take().unwrap(), "go").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

/// What the sandbox says after a command, once Windows has posted it.
fn said(sandbox: &mut Sandbox, what: &str) -> Vec<String> {
    let started = Instant::now();
    let mut lines = Vec::new();
    while started.elapsed() < Duration::from_secs(5) {
        lines.extend(sandbox.kills());
        if lines.iter().any(|l| l.contains(what)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    lines
}

/// The child: does what `RUNIX_SANDBOX_CHILD` says, once told to go.
#[test]
fn child() {
    // Run again by a sandbox to launch the child in its AppContainer.
    if let Some(code) = runix_sandbox::launched() {
        std::process::exit(code);
    }
    let Ok(what) = std::env::var("RUNIX_SANDBOX_CHILD") else {
        return;
    };
    let mut go = String::new();
    std::io::stdin().read_line(&mut go).unwrap();
    let (verb, value) = what.split_once(':').unwrap_or((&what, ""));
    match verb {
        // Memory, in MB: each block asked for, given or refused.
        "memory" => {
            for mb in value.split(',') {
                let bytes = mb.parse::<usize>().unwrap() << 20;
                let mut block: Vec<u8> = Vec::new();
                match block.try_reserve_exact(bytes) {
                    Ok(()) => {
                        // Written, so that it is really used.
                        block.resize(bytes, 1);
                        println!("RESULT given {mb} MB");
                    }
                    Err(_) => println!("RESULT refused {mb} MB"),
                }
            }
        }
        // Processes: how many of those asked for could start.
        "processes" => {
            let mut started = Vec::new();
            for _ in 0..value.parse::<usize>().unwrap() {
                if let Ok(child) = Command::new("ping")
                    .args(["-n", "30", "127.0.0.1"])
                    .stdout(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                {
                    started.push(child);
                }
            }
            println!("RESULT started {}", started.len());
            for mut child in started {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        // The CPUs: busy threads for a while, then the time of CPU used.
        "cpu" => {
            let threads = value.parse::<usize>().unwrap();
            let until = Instant::now() + Duration::from_secs(2);
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    std::thread::spawn(move || {
                        let mut n = 0u64;
                        while Instant::now() < until {
                            n = std::hint::black_box(n.wrapping_add(1));
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.join().unwrap();
            }
            println!("RESULT cpu {:.2}", cpu_seconds());
        }
        // A process left running when it ends.
        "leave" => {
            let child = Command::new("ping")
                .args(["-n", "60", "127.0.0.1"])
                // Nothing of the test's pipes: it would wait for them to close.
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap();
            println!("RESULT left {}", child.id());
            std::mem::forget(child);
        }
        // The network: a server at this address; then the files it may write, and the
        // folder of the user.
        "reach" => {
            let address = value.parse().unwrap();
            match std::net::TcpStream::connect_timeout(&address, Duration::from_secs(5)) {
                Ok(_) => println!("RESULT reach connected"),
                Err(e) => println!("RESULT reach refused ({e})"),
            }
            // A server of its own, for itself and for another program of the job.
            match std::net::TcpListener::bind("127.0.0.1:0") {
                Ok(own) => {
                    let port = own.local_addr().unwrap().port();
                    std::thread::spawn(move || {
                        for mut stream in own.incoming().flatten() {
                            let _ = stream.read(&mut [0u8; 1024]);
                            let _ = stream.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nown",
                            );
                        }
                    });
                    let own = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                    match std::net::TcpStream::connect_timeout(&own, Duration::from_secs(5)) {
                        Ok(_) => println!("RESULT own connected"),
                        Err(e) => println!("RESULT own refused ({e})"),
                    }
                    let other = Command::new("curl.exe")
                        .args(["-s", "-m", "10", &format!("http://{own}/")])
                        .creation_flags(CREATE_NO_WINDOW)
                        .output();
                    match other {
                        Ok(o) if o.stdout == b"own" => println!("RESULT other connected"),
                        other => println!("RESULT other refused ({other:?})"),
                    }
                }
                Err(e) => println!("RESULT own not bound ({e})"),
            }
            for (place, dir) in [
                ("workspace", std::env::current_dir().unwrap()),
                ("temp", std::env::temp_dir()),
            ] {
                match std::fs::write(dir.join("written.txt"), "runix") {
                    Ok(()) => println!("RESULT wrote {place}"),
                    Err(e) => println!("RESULT wrote nothing in {place} ({e})"),
                }
            }
            let profile = std::env::var_os("USERPROFILE").unwrap();
            match std::fs::read_dir(profile) {
                Ok(_) => println!("RESULT profile read"),
                Err(e) => println!("RESULT profile refused ({e})"),
            }
        }
        // Through its proxy: a host allowed, one that is not; then the first without it.
        "proxied" => {
            let proxy = std::env::var("HTTP_PROXY").unwrap();
            let ask = |url: &str| -> String {
                let address = proxy.strip_prefix("http://").unwrap().parse().unwrap();
                let wait = Duration::from_secs(10);
                let mut stream = match std::net::TcpStream::connect_timeout(&address, wait) {
                    Ok(stream) => stream,
                    Err(e) => return format!("no proxy ({e})"),
                };
                stream.set_read_timeout(Some(wait)).unwrap();
                write!(
                    stream,
                    "GET {url} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                let mut answer = String::new();
                let _ = stream.read_to_string(&mut answer);
                answer.split(' ').nth(1).unwrap_or_default().to_owned()
            };
            println!("RESULT allowed {}", ask(&format!("http://{value}/")));
            println!("RESULT other {}", ask("http://elsewhere.example/"));
            let program = Command::new("curl.exe")
                .args(["-s", "-m", "20", "--noproxy", "", "--proxy", &proxy])
                .arg(format!("http://{value}/"))
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .unwrap();
            println!(
                "RESULT program {}",
                String::from_utf8_lossy(&program.stdout)
            );
            let address = value.parse().unwrap();
            match std::net::TcpStream::connect_timeout(&address, Duration::from_secs(5)) {
                Ok(_) => println!("RESULT without connected"),
                Err(e) => println!("RESULT without refused ({e})"),
            }
        }
        other => panic!("no {other}"),
    }
}

/// The time of CPU this process used so far (user and kernel), in seconds.
fn cpu_seconds() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, exited, kernel, user] = &mut times;
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) };
    assert_ne!(ok, 0);
    let ticks = |t: &FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ticks(kernel) + ticks(user)) as f64 / 10_000_000.0
}

fn result<'a>(text: &'a str, what: &str) -> Vec<&'a str> {
    // The first one follows `test child ... ` on its line.
    text.lines()
        .filter_map(|l| l.split_once("RESULT ").map(|(_, r)| r.trim()))
        .filter(|l| l.starts_with(what))
        .collect()
}

#[test]
fn the_sandbox_of_windows_is_a_job_object_and_an_appcontainer() {
    let sandbox = Sandbox::new(
        &name("report"),
        &Limits {
            memory: Some(64 << 20),
            cpu: Some(1),
            processes: Some(4),
            no_network: true,
            ..Limits::default()
        },
    );
    let report = sandbox.report();
    assert_eq!(
        report,
        ["sandbox: memory 64 MB, 1 CPU, 4 processes (a Job Object); \
             no network (an AppContainer of its own, without any capability)"],
        "{report:?}"
    );
    let capabilities = runix_sandbox::capabilities();
    assert!(
        capabilities
            .starts_with("memory, CPUs and processes: a Job Object; no network: an AppContainer"),
        "{capabilities}"
    );
}

/// Runs the child doing `what` in `workspace`: by `sandbox` (in its AppContainer, through
/// its launcher, this program again) when there is one.
fn run_in(
    sandbox: Option<&mut Sandbox>,
    workspace: &std::path::Path,
    what: &str,
) -> (Option<i32>, String) {
    let exe = std::env::current_exe().unwrap();
    let harness = ["child", "--exact", "--nocapture", "--test-threads=1"];
    let mut command = match &sandbox {
        Some(sandbox) => sandbox.command(exe.to_str().unwrap(), &harness),
        None => {
            let mut c = Command::new(&exe);
            c.args(harness);
            c
        }
    };
    if let Some(sandbox) = &sandbox {
        command.envs(sandbox.env());
    }
    let mut child = command
        .env("RUNIX_SANDBOX_CHILD", what)
        .current_dir(workspace)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(sandbox) = &sandbox {
        sandbox.track(child.id());
    }
    writeln!(child.stdin.take().unwrap(), "go").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

#[test]
fn without_network_a_command_reaches_nothing_and_writes_only_its_own_folders() {
    // A server of this machine, on its loopback.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            drop(stream);
        }
    });
    let what = format!("reach:{address}");
    // Free, the child reaches it, and reads the folder of the user.
    let free = std::env::temp_dir().join(name("free"));
    std::fs::create_dir_all(&free).unwrap();
    let (code, text) = run_in(None, &free, &what);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(result(&text, "reach"), ["reach connected"], "{text}");
    assert_eq!(result(&text, "profile"), ["profile read"], "{text}");
    let _ = std::fs::remove_file(std::env::temp_dir().join("written.txt"));
    // In its AppContainer: nothing, but its workspace and its temporary folder.
    let workspace = std::env::temp_dir().join(name("workspace"));
    std::fs::create_dir_all(&workspace).unwrap();
    let mut sandbox = Sandbox::new(
        &name("network"),
        &Limits {
            no_network: true,
            workspace: Some(workspace.clone()),
            ..Limits::default()
        },
    );
    let report = sandbox.report();
    assert!(
        report[0].ends_with("no network (an AppContainer of its own, without any capability)"),
        "{report:?}"
    );
    let exe = std::env::current_exe().unwrap();
    sandbox.set_launcher(
        exe.clone(),
        ["child", "--exact", "--nocapture", "--test-threads=1"]
            .map(String::from)
            .into(),
    );
    sandbox.allow(&exe).unwrap();
    let temp = sandbox.env();
    let (code, text) = run_in(Some(&mut sandbox), &workspace, &what);
    assert_eq!(code, Some(0), "{text}");
    let reach = result(&text, "reach");
    assert!(
        reach.len() == 1 && reach[0].starts_with("reach refused"),
        "{text}"
    );
    // What it opens on its own loopback, it reaches; the program it starts to do so has
    // `NUL` for its input.
    assert_eq!(result(&text, "own"), ["own connected"], "{text}");
    assert_eq!(result(&text, "other"), ["other connected"], "{text}");
    assert_eq!(
        result(&text, "wrote"),
        ["wrote workspace", "wrote temp"],
        "{text}"
    );
    assert!(
        result(&text, "profile")[0].starts_with("profile refused"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("written.txt")).unwrap(),
        "runix"
    );
    // Its temporary folder is its own, and goes with it.
    assert_eq!(temp[0].0, "TEMP");
    let own = std::path::PathBuf::from(&temp[0].1);
    assert!(own.join("written.txt").is_file(), "{temp:?}");
    drop(sandbox);
    assert!(!own.exists(), "{own:?} left");
    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&free);
}

#[test]
fn with_an_allow_list_a_command_reaches_its_hosts_through_its_proxy_only() {
    // A server of this machine, that the agent lets its jobs reach.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0u8; 1024]);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nfrom-machine",
            );
        }
    });
    let workspace = std::env::temp_dir().join(name("restricted"));
    std::fs::create_dir_all(&workspace).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut sandbox = Sandbox::new(
        &name("egress"),
        &Limits {
            no_network: true,
            hosts: Some(runix_sandbox::egress::Hosts {
                allow: vec!["127.0.0.1".into()],
                deny: Vec::new(),
                internal: vec!["127.0.0.1".into()],
            }),
            workspace: Some(workspace.clone()),
            launcher: Some((
                exe.clone(),
                ["child", "--exact", "--nocapture", "--test-threads=1"]
                    .map(String::from)
                    .into(),
            )),
            ..Limits::default()
        },
    );
    let report = sandbox.report();
    assert!(
        report[0].contains("network only through its proxy, to 127.0.0.1")
            && report[0].ends_with("(an AppContainer of its own)")
            && report.len() == 1,
        "{report:?}"
    );
    sandbox.allow(&exe).unwrap();
    // Nothing of what opened its port is left to the job.
    let env = sandbox.env();
    let temp = std::path::PathBuf::from(&env.iter().find(|(n, _)| n == "TEMP").unwrap().1);
    assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 0, "{temp:?}");
    let (code, text) = run_in(
        Some(&mut sandbox),
        &workspace,
        &format!("proxied:{address}"),
    );
    println!("{text}");
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(result(&text, "allowed"), ["allowed 200"], "{text}");
    assert_eq!(result(&text, "other"), ["other 403"], "{text}");
    assert_eq!(result(&text, "program"), ["program from-machine"], "{text}");
    assert!(
        result(&text, "without")[0].starts_with("without refused"),
        "{text}"
    );
    let said = sandbox.kills();
    assert!(
        said.iter()
            .any(|l| l.contains("elsewhere.example refused (not in its allow-list)")),
        "{said:?}"
    );
    // Its port is closed with it.
    let port = env
        .iter()
        .find(|(n, _)| n == "HTTP_PROXY")
        .unwrap()
        .1
        .clone();
    drop(sandbox);
    let port = port.strip_prefix("http://").unwrap().parse().unwrap();
    assert!(std::net::TcpStream::connect_timeout(&port, Duration::from_secs(2)).is_err());
    let _ = std::fs::remove_dir_all(&workspace);
}

#[test]
fn memory_beyond_the_limit_is_refused_and_said() {
    let mut sandbox = Sandbox::new(
        &name("memory"),
        &Limits {
            memory: Some(64 << 20),
            ..Limits::default()
        },
    );
    let (code, text) = run_child(Some(&sandbox), "memory:256,16");
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        result(&text, ""),
        ["refused 256 MB", "given 16 MB"],
        "{text}"
    );
    let lines = said(&mut sandbox, "memory refused");
    assert!(
        lines.contains(
            &"sandbox: memory refused beyond its limit (the job may use 64 MB)".to_owned()
        ),
        "{lines:?}"
    );
    // Without a sandbox, the same memory is given.
    let (_, free) = run_child(None, "memory:256");
    assert_eq!(result(&free, ""), ["given 256 MB"], "{free}");
}

#[test]
fn a_process_beyond_the_limit_is_not_created_and_said() {
    let mut sandbox = Sandbox::new(
        &name("processes"),
        &Limits {
            processes: Some(4),
            ..Limits::default()
        },
    );
    // The child is one of the four: three more start, the other three are refused.
    let (code, text) = run_child(Some(&sandbox), "processes:6");
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(result(&text, "started"), ["started 3"], "{text}");
    let lines = said(&mut sandbox, "a process refused");
    assert!(
        lines.contains(
            &"sandbox: a process refused beyond its limit (the job may run 4 at once)".to_owned()
        ),
        "{lines:?}"
    );
}

#[test]
fn its_cpus_are_a_hard_cap() {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    if cpus < 2 {
        eprintln!("one CPU here: nothing to hold the job to");
        return;
    }
    let threads = cpus.min(4);
    let seconds = |text: &str| -> f64 {
        result(text, "cpu")[0]
            .strip_prefix("cpu ")
            .unwrap()
            .parse()
            .unwrap()
    };
    // Free, its busy threads use more than one CPU for the 2 seconds (less than all of
    // theirs when other tests run beside them)...
    let (_, free) = run_child(None, &format!("cpu:{threads}"));
    let free = seconds(&free);
    assert!(free > 3.0, "{free} s of CPU free");
    // ...held to one CPU, about 2 seconds of CPU in all.
    let sandbox = Sandbox::new(
        &name("cpu"),
        &Limits {
            cpu: Some(1),
            ..Limits::default()
        },
    );
    let (code, text) = run_child(Some(&sandbox), &format!("cpu:{threads}"));
    assert_eq!(code, Some(0), "{text}");
    let held = seconds(&text);
    assert!(held < 3.0, "{held} s of CPU held to 1 CPU ({free} s free)");
}

#[test]
fn what_it_leaves_running_is_stopped() {
    let sandbox = Sandbox::new(&name("leave"), &Limits::default());
    let (code, text) = run_child(Some(&sandbox), "leave");
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(result(&text, "left").len(), 1, "{text}");
    // The ping it started is still in its Job Object (with the console host it shares
    // with the child, that Windows puts there too), then stopped.
    let left = sandbox.stop_all();
    assert!((1..=2).contains(&left), "{left} left running");
    let started = Instant::now();
    while sandbox.stop_all() > 0 {
        assert!(started.elapsed() < Duration::from_secs(5), "still running");
        std::thread::sleep(Duration::from_millis(50));
    }
}
