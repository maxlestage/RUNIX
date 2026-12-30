//! Jobs in Docker containers. Skipped, with a message, where Docker does not run.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_executor::{
    Event, Most, Options, Outcome, Report, Single, Status, Stream, docker, run, run_one,
};
use runix_workflow::{Context, parse, plan};

const IMAGE: &str = "alpine:3";

/// A test the system here does not allow says so and stops; unless
/// `RUNIX_REQUIRE_ISOLATION` is set (in CI, as root), where it must run, and fails.
fn skip(why: &str) {
    assert!(
        std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
        "RUNIX_REQUIRE_ISOLATION: it must run here, but: {why}"
    );
    eprintln!("skipped: {why}");
}

fn docker_runs() -> bool {
    match docker::available() {
        Ok(()) => true,
        Err(e) => {
            skip(&format!("Docker: {e}"));
            false
        }
    }
}

/// [`IMAGE`] is on this machine: a job that has little time spends none of it downloading
/// the image, which takes what the network takes.
fn image_is_here() {
    let pulled = Command::new("docker")
        .args(["pull", "--quiet", IMAGE])
        .output()
        .unwrap();
    assert!(pulled.status.success(), "{pulled:?}");
}

fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-docker-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn go(dir: &PathBuf, workflow: &str) -> (Report, Vec<String>) {
    go_with(workflow, Options::new(dir))
}

fn go_with(workflow: &str, mut options: Options) -> (Report, Vec<String>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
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

/// The containers RUNIX left behind for a job (none, ever). The tests run at the same
/// time: each one only looks at the containers of its own jobs.
fn leftover_containers(job: &str) -> String {
    let out = Command::new("docker")
        .args(["ps", "--all", "--quiet"])
        .args(["--filter", "label=runix"])
        .args(["--filter", &format!("name=-{job}-")])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn runs_the_steps_inside_a_container_and_removes_it() {
    if !docker_runs() {
        return;
    }
    let dir = project("steps");
    std::fs::write(dir.join("hello.txt"), "from the project\n").unwrap();
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  inside:
    runner: linux
    container: {IMAGE}
    steps:
      - checkout
      - run: cat hello.txt && grep -q Alpine /etc/os-release && echo "in alpine at $PWD as $RUNIX_JOB"
      - run: mkdir -p dist && echo built > dist/app && touch only-in-the-container
      - artifact: {{ upload: dist, name: app }}
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    assert!(lines.contains(&"from the project".to_owned()), "{lines:#?}");
    assert!(
        lines.contains(&"in alpine at /workspace as inside".to_owned()),
        "{lines:#?}"
    );
    assert!(!dir.join("only-in-the-container").exists());
    let kept = dir.join(".runix/artifacts/1/inside/app");
    assert_eq!(
        std::fs::read_to_string(kept.join("app")).unwrap(),
        "built\n"
    );
    assert!(
        std::fs::read_to_string(kept.join("SHA256SUMS"))
            .unwrap()
            .ends_with("  app\n")
    );
    assert_eq!(leftover_containers("inside"), "");
}

#[test]
fn a_container_has_the_history_of_the_project_whole() {
    if !docker_runs() {
        return;
    }
    let dir = project("history");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.org"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    std::fs::write(dir.join("hello.txt"), "hello\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "first"]);
    git(&["tag", "v1.2.0"]);
    // Without a Git of its own, the image shows that nothing is left outside of it.
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  inside:
    runner: linux
    container: {IMAGE}
    steps:
      - checkout
      - run: cat .git/packed-refs && ls .git/objects/pack/*.pack
      - run: test ! -e .git/objects/info/alternates && stat -c %U .git/HEAD
      - artifact: {{ upload: ., name: all }}
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    assert!(
        lines.iter().any(|l| l.ends_with(" refs/tags/v1.2.0")),
        "{lines:#?}"
    );
    // The history is no file of the project: not in the artifact of the whole workspace.
    let kept = dir.join(".runix/artifacts/1/inside/all");
    assert!(kept.join("hello.txt").is_file());
    assert!(!kept.join(".git").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_resources_of_a_job_are_enforced_by_docker() {
    if !docker_runs() {
        return;
    }
    let dir = project("limits");
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  boxed:
    runner: linux
    container: {IMAGE}
    resources:
      cpu: 1
      memory: 64MB
      network: none
    steps:
      - run: if wget -q -T 2 -O /dev/null http://example.com; then echo network; else echo no-network; fi
      - run: cat /sys/fs/cgroup/memory.max 2>/dev/null || cat /sys/fs/cgroup/memory/memory.limit_in_bytes
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    assert!(lines.contains(&"no-network".to_owned()), "{lines:#?}");
    assert!(lines.contains(&(64u64 << 20).to_string()), "{lines:#?}");
    assert_eq!(leftover_containers("boxed"), "");
}

#[test]
fn a_container_that_writes_beyond_its_disk_is_stopped() {
    if !docker_runs() {
        return;
    }
    image_is_here();
    let dir = project("disk");
    let started = Instant::now();
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  filler:
    runner: linux
    container: {IMAGE}
    resources:
      disk: 10MB
    steps:
      - run: head -c 4000000 /dev/zero > small && sleep 2 && echo within
      - run: head -c 50000000 /dev/zero > big && sleep 600 && echo never
      - run: echo not-run
"#
        ),
    );
    // Well before its end, however slow the Docker of a machine at work is.
    assert!(started.elapsed() < Duration::from_secs(300), "{lines:#?}");
    assert_eq!(report.outcome, Outcome::Failed, "{lines:#?}");
    assert!(
        lines.contains(
            &"runix: disk 10 MB: what the container writes, measured every 1 s".to_owned()
        ),
        "{lines:#?}"
    );
    assert!(lines.contains(&"within".to_owned()), "{lines:#?}");
    assert!(!lines.contains(&"never".to_owned()), "{lines:#?}");
    assert!(!lines.contains(&"not-run".to_owned()), "{lines:#?}");
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.starts_with("runix: container: stopped for lack of disk"))
            .collect::<Vec<_>>(),
        ["runix: container: stopped for lack of disk (the job may write 10 MB in it)"],
        "{lines:#?}"
    );
    assert_eq!(leftover_containers("filler"), "");
}

#[test]
fn a_failing_or_endless_step_ends_the_job_and_its_container() {
    if !docker_runs() {
        return;
    }
    image_is_here();
    let dir = project("end");
    let started = Instant::now();
    let (report, lines) = go(
        &dir,
        &format!(
            "jobs:\n  fails:\n    runner: linux\n    container: {IMAGE}\n    steps: [{{ run: exit 4 }}]\n  endless:\n    runner: linux\n    container: {IMAGE}\n    timeout: 10s\n    steps: [{{ run: sleep 300 }}]\n"
        ),
    );
    let status = |id: &str| {
        report
            .jobs
            .iter()
            .find(|j| j.id == id)
            .unwrap()
            .status
            .clone()
    };
    assert_eq!(
        status("fails"),
        Status::Failed {
            step: 1,
            code: Some(4)
        },
        "{lines:#?}"
    );
    assert_eq!(
        status("endless"),
        Status::TimedOut { step: 1 },
        "{lines:#?}"
    );
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(leftover_containers("fails"), "");
    assert_eq!(leftover_containers("endless"), "");
}

#[test]
fn an_image_that_does_not_exist_fails_the_job_clearly() {
    if !docker_runs() {
        return;
    }
    let dir = project("missing");
    let (report, lines) = go(
        &dir,
        "jobs:\n  a:\n    runner: linux\n    container: runix-no-such-image-anywhere:0\n    steps: [{ run: 'true' }]\n",
    );
    assert_eq!(
        report.jobs[0].status,
        Status::Failed {
            step: 0,
            code: None
        }
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("cannot pull runix-no-such-image-anywhere:0")),
        "{lines:#?}"
    );
}

/// A server of plain HTTP on `address`, that answers `body` to every request.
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

/// `network: restricted` in a container: its network is cut, and a proxy of its own, on
/// its loopback, reaches the hosts it may reach, and no other.
#[test]
fn a_restricted_container_reaches_only_its_hosts() {
    if !docker_runs() {
        return;
    }
    let port = serve("127.0.0.2", "allowed");
    let dir = project("restricted");
    // Inside, the agent lets its jobs reach only this server.
    let mut options = Options::new(&dir);
    options.internal = vec!["127.0.0.2".into()];
    let (report, lines) = go_with(
        &format!(
            r#"jobs:
  fenced:
    runner: linux
    container: {IMAGE}
    resources:
      network: restricted
      hosts:
        allow: [127.0.0.2, 169.254.169.254]
        deny: [example.org]
    steps:
      - run: echo "got $(wget -q -T 20 -O - http://127.0.0.2:{port}/)"
      - run: |
          if wget -q -T 20 -O /dev/null http://example.com/; then echo reached; else echo refused; fi
          if wget -q -T 5 -Y off -O /dev/null http://127.0.0.2:{port}/; then echo direct; else echo "no way of its own"; fi
          if wget -q -T 20 -O /dev/null http://169.254.169.254/latest/meta-data/; then echo metadata; else echo "no metadata"; fi
"#
        ),
        options,
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    if lines
        .iter()
        .any(|l| l.starts_with("runix: note: network: restricted: no way to its allow-list"))
    {
        skip(&format!(
            "the agent cannot reach the network of a container: {lines:#?}"
        ));
        return;
    }
    for line in [
        "runix: network only through its proxy, to 127.0.0.2, 169.254.169.254 (not example.org); inside, only 127.0.0.2",
        "got allowed",
        "refused",
        "no way of its own",
        "no metadata",
        "runix: sandbox: network: example.com refused (not in its allow-list)",
        "runix: sandbox: network: 169.254.169.254 refused (an address inside, 169.254.169.254)",
    ] {
        assert!(lines.contains(&line.to_owned()), "{line}: {lines:#?}");
    }
    // Two answers of its server, and what the proxy says of what it refuses is not of
    // the network.
    let usage = report.jobs[0].usage.expect("measured");
    assert!(
        (60..4_000).contains(&usage.received.unwrap()) && usage.sent > Some(20),
        "{usage:?}"
    );
    assert_eq!(leftover_containers("fenced"), "");
}

#[test]
fn a_step_in_a_container_stops_at_the_first_command_that_fails() {
    if !docker_runs() {
        return;
    }
    let dir = project("lines");
    // With a variable the docker command reads, and without: two ways to start its shell.
    for more in ["", "    env: { HTTP_PROXY: 'http://127.0.0.1:9' }\n"] {
        let (report, lines) = go(
            &dir,
            &format!(
                "jobs:\n  tests:\n    runner: linux\n    container: {IMAGE}\n{more}    steps:\n      - run: |\n          echo before\n          sh -c 'exit 4'\n          echo after\n"
            ),
        );
        let failed = Status::Failed {
            step: 1,
            code: Some(4),
        };
        assert_eq!(report.jobs[0].status, failed, "{lines:#?}");
        let said = |what: &str| lines.iter().any(|l| l == what);
        assert!(said("before") && !said("after"), "{lines:#?}");
    }
}

#[test]
fn the_variables_of_a_job_reach_its_container() {
    if !docker_runs() {
        return;
    }
    let dir = project("variables");
    let (report, lines) = go(
        &dir,
        &format!(
            "env:\n  GREETING: hello\njobs:\n  vars:\n    runner: linux\n    container: {IMAGE}\n    env:\n      PLACE: 'a container'\n    steps:\n      - run: echo \"$GREETING from $PLACE\"\n      - run: |\n          mkdir bin && printf '#!/bin/sh\\necho \"ours, $PLACE\"\\n' > bin/ours && chmod +x bin/ours\n          echo \"PATH=$PWD/bin:$PATH\" >> \"$RUNIX_ENV\"\n          printf 'PLACE<<END\\nthe same\\ncontainer\\nEND\\n' >> \"$RUNIX_ENV\"\n      - run: ours && test ! -e \"$RUNIX_ENV\"\n      - run: printf 'BUILT<<END\\n%s\\nEND\\n' \"$PLACE\" >> \"$RUNIX_ENV\"\n  after:\n    runner: linux\n    container: {IMAGE}\n    depends_on: vars\n    steps:\n      - run: echo \"given $BUILT\"\n"
        )
        .replace("    env:\n      PLACE: 'a c", "    outputs: [BUILT]\n    env:\n      PLACE: 'a c"),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    assert!(
        lines.contains(&"hello from a container".to_owned()),
        "{lines:#?}"
    );
    // What a step gives to the next ones, its PATH with it.
    assert!(
        lines.contains(&"runix: for the next steps: PATH, PLACE".to_owned())
            && lines.join("\n").contains("ours, the same\ncontainer"),
        "{lines:#?}"
    );
    assert!(
        lines.join("\n").contains("given the same\ncontainer"),
        "{lines:#?}"
    );
    assert_eq!(leftover_containers("vars"), "");
}

/// There is no command `runix` there: the script names its files itself.
#[test]
fn a_script_in_a_container_has_its_files_kept() {
    if !docker_runs() {
        return;
    }
    let dir = project("uploads");
    let (report, lines) = go(
        &dir,
        &format!(
            "jobs:\n  made:\n    runner: linux\n    container: {IMAGE}\n    steps:\n      - run: |\n          mkdir -p out/lib && echo one > out/app && echo two > out/lib/so\n          echo \"app-1.2=out\" >> \"$RUNIX_ARTIFACTS\"\n          echo \"NEXT=yes\" >> \"$RUNIX_ENV\"\n      - run: test \"$NEXT\" = yes && test ! -e \"$RUNIX_ARTIFACTS\"\n"
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    let kept = &report.jobs[0].artifacts[0];
    assert_eq!(kept.name, "app-1.2");
    assert_eq!(
        std::fs::read_to_string(kept.dir.join("lib/so")).unwrap(),
        "two\n"
    );
}

/// What the kernel says to the container of a job of what ran in it.
#[test]
fn what_a_container_consumed_is_measured() {
    if !docker_runs() {
        return;
    }
    let dir = project("consumed");
    let (report, lines) = go(
        &dir,
        &format!(
            "jobs:\n  heavy:\n    runner: linux\n    container: {IMAGE}\n    steps:\n      - run: awk 'BEGIN {{ for (i = 0; i < 5000000; i++) x += i; print \"summed\" }}'\n      - run: awk 'BEGIN {{ s = \"x\"; while (length(s) < 40000000) s = s s; print length(s) }}'\n      - run: head -c 3000000 /dev/zero > big.bin\n      - run: nc -z -w 2 $(ip route | awk '/^default/ {{ print $3 }}') 9 || true\n      - run: exit 3\n"
        ),
    );
    // Of a job that failed too.
    assert_ne!(report.outcome, Outcome::Passed, "{lines:#?}");
    let usage = report.jobs[0].usage.expect("measured");
    assert!(usage.cpu_ms >= 100, "{usage:?}");
    // It asked for a port of its machine, which answered that nobody listens.
    assert!(
        usage.sent > Some(0) && usage.received > Some(0),
        "{usage:?}"
    );
    assert!(
        (40_000_000..2_000_000_000).contains(&usage.memory),
        "{usage:?}"
    );
    assert!(
        (usage.disk).is_some_and(|d| (3_000_000..4_000_000).contains(&d)),
        "{usage:?}"
    );
}

/// The `docker` command runs on the machine, as the agent: a variable of a workflow it
/// reads (`DOCKER_HOST` sends it to another Docker, `LD_PRELOAD` runs a library in it) is
/// for the container alone.
#[test]
fn the_variables_of_a_job_or_a_service_are_not_read_by_the_docker_command() {
    if !docker_runs() {
        return;
    }
    let dir = project("not-ours");
    let (report, lines) = go(
        &dir,
        r#"
jobs:
  build:
    runner: linux
    container: { image: "alpine:3", volumes: { shared: /shared } }
    env:
      DOCKER_HOST: tcp://127.0.0.1:1
      LD_PRELOAD: /not/there.so
      HOME: /not/there
      UID: "1234"
      SEVERAL: "one\n'two' \"three\" $HOME `id`\n"
      EMPTY: ""
    services:
      db:
        image: postgres:18-alpine
        env:
          POSTGRES_PASSWORD: secret
          DOCKER_HOST: tcp://127.0.0.1:2
          SEVERAL: "one\ntwo"
          SPACED: "  # a = b  "
          EMPTY: ""
        volumes: { shared: /shared }
        ready: env > /shared/said
    steps:
      - run: echo "[$DOCKER_HOST] [$LD_PRELOAD] [$HOME] [$UID] [$EMPTY] [$SEVERAL]"
      - run: grep -A1 -E '^(DOCKER_HOST|SEVERAL|SPACED|EMPTY)=' /shared/said | sed 's/$/|/'
      - run: env | grep -c GIVEN || true
"#,
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    let said = lines.join("\n");
    // Those of a job, quotes and lines as they are.
    let job = "[tcp://127.0.0.1:1] [/not/there.so] [/not/there] [1234] [] [one\n'two' \"three\" $HOME `id`\n]";
    assert!(said.contains(job), "{said}");
    for own in [
        "DOCKER_HOST=tcp://127.0.0.1:2|",
        "SEVERAL=one|\ntwo|",
        "SPACED=  # a = b  |",
        "EMPTY=|",
    ] {
        assert!(said.contains(own), "{own}: {said}");
    }
    // Under their own names only.
    assert!(lines.iter().any(|l| l == "0"), "{said}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_container_reaches_neither_another_job_nor_what_root_does() {
    if !docker_runs() {
        return;
    }
    let dir = project("neighbours");
    // At the same time: one listens, with a service that does too, while the other tries
    // every address of the networks near its own, then what the usual root of a
    // container may do.
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  listens:
    runner: linux
    container: {IMAGE}
    services:
      echo:
        image: redis:7-alpine
        ports: [6379]
        ready: redis-cli ping
    steps:
      - run: '(while :; do echo hello | nc -l -p 7979; done) & sleep 1; nc -z -w 1 127.0.0.1 7979 && echo "listening"; nc -z -w 1 echo 6379 && echo "its service answers"; sleep 9'
  looks:
    runner: linux
    container: {IMAGE}
    steps:
      - run: 'sleep 3; me=$(hostname -i | cut -d. -f1-2); for net in $me.0 172.17.0 172.18.0 172.19.0 172.20.0; do for i in $(seq 1 24); do for p in 7979 6379; do (nc -z -w 2 $net.$i $p 2>/dev/null && echo "reached $net.$i:$p") & done; done; done; wait; echo "looked"'
      - run: 'mknod disk b 254 0 2>/dev/null && echo "made a device"; grep CapBnd /proc/self/status'
      - run: 'adduser -D someone && touch f && chown someone f && su someone -c "id -un"'
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    let said = |what: &str| lines.iter().any(|l| l == what);
    for line in ["listening", "its service answers", "looked", "someone"] {
        assert!(said(line), "{line}: {lines:#?}");
    }
    // CHOWN, DAC_OVERRIDE, FOWNER, FSETID, KILL, SETGID, SETUID, SETPCAP,
    // NET_BIND_SERVICE, SYS_CHROOT, SETFCAP.
    assert!(said("CapBnd:\t00000000800405fb"), "{lines:#?}");
    for not in ["reached", "made a device", "runix: note"] {
        assert!(
            !lines.iter().any(|l| l.starts_with(not)),
            "{not}: {lines:#?}"
        );
    }
}

/// A registry that holds one image, `docker save`d here, under `/v2/again/one:1`; for a
/// while after its first request, it only answers 503.
fn registry(image: &str, bad_for: Duration) -> u16 {
    use std::io::{BufRead as _, BufReader, Write as _};
    let dir = project("registry");
    let tar = dir.join("image.tar");
    let done = |command: &mut Command| {
        let out = command.output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    done(
        Command::new("docker")
            .args(["save", "-o"])
            .arg(&tar)
            .arg(image),
    );
    done(Command::new("tar").arg("xf").arg(&tar).arg("-C").arg(&dir));
    let index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    let top = index["manifests"][0]["digest"].as_str().unwrap().to_owned();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut good_at = None;
        for mut stream in listener.incoming().flatten() {
            let mut asked = String::new();
            let mut lines = BufReader::new(stream.try_clone().unwrap());
            let _ = lines.read_line(&mut asked);
            let mut header = String::new();
            while lines.read_line(&mut header).is_ok_and(|n| n > 2) {
                header.clear();
            }
            let mut asked = asked.split(' ');
            let (method, path) = (asked.next().unwrap(), asked.next().unwrap_or_default());
            let good_at = *good_at.get_or_insert_with(|| Instant::now() + bad_for);
            let name = path.rsplit('/').next().unwrap();
            let digest = if name == "1" { top.as_str() } else { name };
            let blob = digest
                .strip_prefix("sha256:")
                .and_then(|hash| std::fs::read(dir.join("blobs/sha256").join(hash)).ok());
            let (code, kind, body) = if Instant::now() < good_at {
                ("503 Service Unavailable", "text/plain".to_owned(), vec![])
            } else if path == "/v2/" {
                ("200 OK", "application/json".to_owned(), b"{}".to_vec())
            } else if let Some(blob) = blob {
                let kind = serde_json::from_slice::<serde_json::Value>(&blob)
                    .ok()
                    .and_then(|m| m["mediaType"].as_str().map(str::to_owned))
                    .unwrap_or("application/octet-stream".to_owned());
                ("200 OK", kind, blob)
            } else {
                ("404 Not Found", "text/plain".to_owned(), vec![])
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nDocker-Content-Digest: {digest}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            if method != "HEAD" {
                let _ = stream.write_all(&body);
            }
        }
    });
    port
}

#[test]
fn a_registry_that_fails_for_now_is_asked_again() {
    if !docker_runs() {
        return;
    }
    let dir = project("again");
    // Here, for sure.
    let (report, lines) = go(
        &dir,
        &format!(
            "jobs:\n  a:\n    runner: linux\n    container: {IMAGE}\n    steps: [{{ run: 'true' }}]\n"
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    let port = registry(IMAGE, Duration::from_millis(1500));
    let image = format!("127.0.0.1:{port}/again/one:1");
    let (report, lines) = go(
        &dir,
        &format!(
            "jobs:\n  again:\n    runner: linux\n    container: {image}\n    steps: [{{ run: 'echo pulled' }}]\n"
        ),
    );
    let _ = Command::new("docker").args(["rmi", &image]).output();
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    for line in [
        "runix: the registry fails for now: asked again in 1 s",
        "pulled",
    ] {
        assert!(lines.contains(&line.to_owned()), "{line}: {lines:#?}");
    }
    assert_eq!(report.jobs[0].attempts, 1);
    assert_eq!(leftover_containers("again"), "");
}

/// What a job runs: `tidy.sh` needs a second to put things in order once asked to end, longer
/// than the shell that waits for it; `deaf.sh` does not hear.
const TIDY: &str =
    "trap 'sleep 1; echo tidied; exit 0' TERM\necho begins\nwhile :; do sleep 0.1; done\n";
const DEAF: &str = "trap '' TERM\necho begins\nwhile :; do sleep 0.1; done\n";

/// As on the machine: what runs in the container is asked to end, then killed.
#[test]
fn a_container_out_of_time_puts_things_in_order_before_it_is_stopped() {
    if !docker_runs() {
        return;
    }
    let dir = project("in-order");
    std::fs::write(dir.join("tidy.sh"), TIDY).unwrap();
    std::fs::write(dir.join("deaf.sh"), DEAF).unwrap();
    // The time to pull it counts in that of the job.
    image_is_here();
    let job = |name: &str, time: u64| {
        format!(
            "  {name}:\n    runner: linux\n    container: {IMAGE}\n    timeout: {time}s\n    steps:\n      - checkout\n      - run: |\n          sh {name}.sh\n          echo never\n"
        )
    };
    let killed = "runix: asked to end, it still ran 10 s later: killed";
    for name in ["tidy", "deaf"] {
        let run = |time: u64| go(&dir, &format!("jobs:\n{}", job(name, time)));
        // Out of time before its script began (a Docker that took it all to start it), it
        // says nothing of how it is stopped: more time.
        let (report, lines) = [20, 60]
            .into_iter()
            .map(run)
            .find(|(_, lines)| lines.iter().any(|l| l == "begins"))
            .unwrap_or_else(|| run(180));
        let said = |line: &str| lines.iter().any(|l| l == line);
        assert_eq!(
            report.jobs[0].status,
            Status::TimedOut { step: 2 },
            "{lines:#?}"
        );
        assert!(said("begins") && !said("never"), "{lines:#?}");
        assert_eq!(said("tidied"), name == "tidy", "{lines:#?}");
        assert_eq!(said(killed), name == "deaf", "{lines:#?}");
        assert_eq!(leftover_containers(name), "");
    }
}

/// A registry that takes the connection and never answers holds a job no longer than its
/// timeout, nor once it is cancelled.
#[test]
fn an_image_that_never_comes_ends_with_the_job() {
    if !docker_runs() {
        return;
    }
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let image = format!("127.0.0.1:{}/never:1", silent.local_addr().unwrap().port());
    let workflow = |more: &str| {
        format!(
            "jobs:\n  a:\n    runner: linux\n    container: {image}\n{more}    steps: [{{ run: 'true' }}]\n"
        )
    };
    let began = Instant::now();
    let (report, lines) = go(&project("never"), &workflow("    timeout: 2s\n"));
    assert_eq!(
        report.jobs[0].status,
        Status::TimedOut { step: 0 },
        "{lines:#?}"
    );
    assert!(
        lines.contains(&format!("runix: cannot pull {image}: out of time: stopped")),
        "{lines:#?}"
    );
    assert!(began.elapsed() < Duration::from_secs(20));

    // Cancelled: said so, and not tried again, whatever its `retry`.
    let dir = project("never-cancelled");
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            cancel.store(true, Ordering::Relaxed);
        })
    };
    let single = Single {
        run: 1,
        pipeline: "never".into(),
        variables: Vec::new(),
        apart: Default::default(),
        project: dir.clone(),
        dir,
        keep: false,
        on_event: Arc::new(|_| {}),
        secrets: Vec::new(),
        cancel,
        cache: None,
        source: None,
        peers: Vec::new(),
        received: Vec::new(),
        usual: Vec::new(),
        input: None,
        internal: Vec::new(),
        private: None,
        cloned: false,
        most: Most::default(),
    };
    let began = Instant::now();
    let planned = plan(
        &parse(&workflow("    retry: { max: 2 }\n")).unwrap(),
        &Context::default(),
    );
    let result = run_one(&planned.jobs[0], &single);
    assert!(
        matches!(result.status, Status::Cancelled(_)),
        "{:?}",
        result.status
    );
    assert_eq!(result.attempts, 1);
    assert!(began.elapsed() < Duration::from_secs(20));
    stop.join().unwrap();
}

/// A job of that workflow, on a machine whose owner chose `runtime` for its containers.
fn go_by(name: &str, runtime: &str, workflow: &str) -> (Status, Vec<String>) {
    let apart = docker::Apart {
        runtime: Some(runtime.into()),
        ..Default::default()
    };
    go_apart(name, apart, workflow)
}

/// The same, on a machine whose owner keeps its containers further apart from it.
fn go_apart(name: &str, apart: docker::Apart, workflow: &str) -> (Status, Vec<String>) {
    let dir = project(name);
    std::fs::write(dir.join("given.txt"), "from the project\n").unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let single = Single {
        run: 1,
        pipeline: name.into(),
        variables: Vec::new(),
        apart,
        project: dir.clone(),
        dir,
        keep: false,
        on_event: Arc::new(move |event| {
            if let Event::Line { text, .. } = event {
                sink.lock().unwrap().push(text.clone());
            }
        }),
        secrets: Vec::new(),
        cancel: Arc::new(AtomicBool::new(false)),
        cache: None,
        source: None,
        peers: Vec::new(),
        received: Vec::new(),
        usual: Vec::new(),
        input: None,
        internal: Vec::new(),
        private: None,
        cloned: false,
        most: Most::default(),
    };
    let planned = plan(&parse(workflow).unwrap(), &Context::default());
    let status = run_one(&planned.jobs[0], &single).status;
    let _ = std::fs::remove_dir_all(&single.project);
    let lines = lines.lock().unwrap().clone();
    (status, lines)
}

/// The containers of a job, and its services, are run by the runtime the owner of the
/// machine chose: never by the usual one in its place.
#[test]
fn the_containers_of_a_job_have_the_runtime_of_the_machine() {
    if !docker_runs() {
        return;
    }
    assert_eq!(docker::runtime("runc"), Ok(()));
    let missing = docker::runtime("nothing-such").unwrap_err();
    assert!(
        missing.contains("no runtime `nothing-such` (it has "),
        "{missing}"
    );
    assert!(missing.contains("runc"), "{missing}");
    assert!(docker::runtime("--privileged").is_err());

    let boxed = format!(
        "jobs:\n  a:\n    runner: linux\n    container: {IMAGE}\n    steps: [checkout, {{ run: cat given.txt }}]\n"
    );
    // That of containerd Docker uses itself, by its whole name.
    let (status, lines) = go_by("runtime", "io.containerd.runc.v2", &boxed);
    assert_eq!(status, Status::Passed, "{lines:#?}");
    let said = lines.join("\n");
    assert!(
        said.contains("started from alpine:3 by io.containerd.runc.v2"),
        "{said}"
    );

    let served = format!(
        "jobs:\n  a:\n    runner: linux\n    services: {{ idle: {{ image: {IMAGE} }} }}\n    steps: [{{ run: echo ran }}]\n"
    );
    for (name, workflow, why) in [
        (
            "runtime-gone",
            &boxed,
            "cannot start a container of alpine:3: ",
        ),
        (
            "runtime-service",
            &served,
            "service idle: cannot start alpine:3: ",
        ),
    ] {
        let workflow = workflow.replace("  a:\n", "  shimless:\n");
        let (status, lines) = go_by(name, "io.containerd.nothing.v1", &workflow);
        // Made, though they did not start.
        assert_eq!(leftover_containers("shimless"), "");
        assert!(
            matches!(status, Status::Failed { .. }),
            "{status:?} {lines:#?}"
        );
        assert!(lines.iter().any(|l| l.contains(why)), "{lines:#?}");
        assert!(!lines.iter().any(|l| l == "ran"), "{lines:#?}");
    }
}

/// The containers of a job, and its services, are held by the profile of AppArmor the owner
/// of the machine chose, or do not start.
#[test]
fn the_containers_of_a_job_are_held_by_the_profile_of_the_machine() {
    if !docker_runs() {
        return;
    }
    for wrong in ["", "-x", "a b", "a,b", "unconfined"] {
        assert!(docker::apparmor(wrong).is_err(), "{wrong}");
    }
    if let Err(why) = docker::apparmor("docker-default") {
        assert!(why.contains("this Docker has no AppArmor"), "{why}");
        eprintln!("skipped: {why}");
        return;
    }
    let by = |profile: &str| docker::Apart {
        apparmor: Some(profile.into()),
        ..Default::default()
    };
    let workflow = format!(
        "jobs:\n  a:\n    runner: linux\n    container: {IMAGE}\n    services: {{ idle: {{ image: '{IMAGE}' }} }}\n    steps: [{{ run: cat /proc/self/attr/current }}]\n"
    );
    let boxed = workflow.replace(
        &format!("    services: {{ idle: {{ image: '{IMAGE}' }} }}\n"),
        "",
    );
    let (status, lines) = go_apart("apparmor", by("docker-default"), &boxed);
    let said = lines.join("\n");
    assert_eq!(status, Status::Passed, "{said}");
    assert!(
        said.contains("under the AppArmor profile docker-default"),
        "{said}"
    );
    assert!(said.contains("docker-default (enforce)"), "{said}");
    // One the kernel does not have: nothing runs, rather than under another.
    for (name, workflow, why) in [
        (
            "apparmor-box",
            &boxed,
            "cannot start a container of alpine:3",
        ),
        (
            "apparmor-service",
            &workflow,
            "service idle: cannot start alpine:3",
        ),
    ] {
        let (status, lines) = go_apart(name, by("runix-nothing-such"), workflow);
        let said = lines.join("\n");
        assert!(matches!(status, Status::Failed { .. }), "{said}");
        assert!(said.contains(why), "{said}");
        assert!(!said.contains("(enforce)"), "{said}");
    }
}

/// Restricted to hosts, a job whose kernel is its own reaches none: said, and never all.
#[test]
fn a_restricted_job_has_no_network_under_gvisor() {
    if !docker_runs() || docker::runtime("runsc").is_err() {
        return;
    }
    let (status, lines) = go_by(
        "gvisor-restricted",
        "runsc",
        &format!(
            "jobs:\n  a:\n    runner: linux\n    container: {IMAGE}\n    resources: {{ network: restricted, hosts: {{ allow: [example.org] }} }}\n    steps: [{{ run: '! nc -z -w 2 1.1.1.1 443 && echo none' }}]\n"
        ),
    );
    assert_eq!(status, Status::Passed, "{lines:#?}");
    let said = lines.join("\n");
    assert!(
        said.contains("no way to its allow-list (not with the runtime runsc): no network"),
        "{said}"
    );
    assert!(lines.iter().any(|l| l == "none"), "{said}");
}

/// The same, with a kernel that is not that of the machine (gVisor), where Docker has it:
/// what a job does in a container holds there.
#[test]
fn a_job_runs_under_gvisor() {
    if !docker_runs() {
        return;
    }
    if let Err(e) = docker::runtime("runsc") {
        eprintln!("skipped: {e}");
        return;
    }
    let (status, lines) = go_by(
        "gvisor",
        "runsc",
        &format!(
            "jobs:\n  a:\n    runner: linux\n    container: {IMAGE}\n    resources: {{ memory: 512MB, cpu: 1, disk: 1GB }}\n    services: {{ db: {{ image: 'redis:8-alpine', ports: [6379], ready: redis-cli ping }} }}\n    steps:\n      - checkout\n      - run: cat given.txt && uname -a && cat /etc/resolv.conf /proc/version && mkdir out && echo made > out/app\n      - run: test -f out/app && dd if=/dev/zero of=big bs=1M count=20 2>/dev/null && printf 'PING\\r\\n' | nc -w 2 db 6379\n      - artifact: {{ upload: out, name: app }}\n"
        ),
    );
    assert_eq!(status, Status::Passed, "{lines:#?}");
    let said = lines.join("\n");
    for wanted in ["from the project", "+PONG", "by runsc"] {
        assert!(said.contains(wanted), "{wanted}: {said}");
    }
    // Not the kernel of this machine; nor the resolver of Docker, which it cannot reach.
    let here = std::fs::read_to_string("/proc/version").unwrap();
    assert!(!said.contains(here.trim()), "{said}");
    assert!(
        said.contains("nameserver ") && !said.contains("127.0.0.11"),
        "{said}"
    );
}

#[test]
fn what_a_container_built_is_downloaded_in_another() {
    if !docker_runs() {
        return;
    }
    let dir = project("downloads");
    // From a container to another, then to the machine itself.
    let (report, lines) = go(
        &dir,
        &format!(
            r##"jobs:
  build:
    runner: linux
    container: {IMAGE}
    steps:
      - run: 'mkdir -p out/bin && printf "#!/bin/sh\necho it runs\n" > out/bin/app && chmod +x out/bin/app && echo one > out/text'
      - artifact: {{ upload: out, name: app }}
  inside:
    runner: linux
    container: {IMAGE}
    depends_on: [build]
    steps:
      - run: 'mkdir -p dist && echo mine > dist/other && echo old > dist/text'
      - artifact: {{ download: app, to: dist }}
      - run: 'dist/bin/app && cat dist/text dist/other && echo more >> dist/text && ls -a'
      - artifact: {{ upload: dist/text, name: text }}
  outside:
    runner: linux
    depends_on: [inside]
    steps:
      - artifact: {{ download: app }}
      - artifact: {{ download: text, to: . }}
      - run: 'app/bin/app && cat text'
"##
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    let count = |what: &str| lines.iter().filter(|l| *l == what).count();
    assert_eq!(count("it runs"), 2, "{lines:#?}");
    assert_eq!(count("one"), 2, "{lines:#?}");
    assert_eq!((count("mine"), count("more"), count("old")), (1, 1, 0));
    // Nothing of what RUNIX copies through is left there.
    assert_eq!(count(".runix-in"), 0, "{lines:#?}");
    assert_eq!(count("runix: 2 files of job build, 27 bytes, in dist/"), 1);
}

/// The parts of a job in containers: the files of the project, and what a step lists there.
#[test]
fn the_parts_of_a_job_in_containers_share_its_tests_out() {
    if !docker_runs() {
        return;
    }
    let dir = project("parts");
    for name in ["one", "two", "three"] {
        std::fs::write(dir.join(format!("{name}.spec")), "").unwrap();
    }
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  test:
    runner: linux
    container: {IMAGE}
    parallel: 2
    steps:
      - checkout
      - split: {{ files: "*.spec", to: lists/files }}
      - run: echo "files:" $(cat lists/files)
      - run: ls *.spec > all
      - split: {{ names: all, to: mine }}
      - run: echo "names:" $(cat mine) && echo more >> mine
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    for of in ["files", "names"] {
        for share in ["one.spec two.spec", "three.spec"] {
            let line = format!("{of}: {share}");
            assert!(lines.contains(&line), "{line}: {lines:#?}");
        }
    }
    assert!(leftover_containers("test").is_empty());
}
