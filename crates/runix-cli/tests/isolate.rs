//! `runix agent run --isolate` against jobs that try to get out, each by a way that once
//! worked: a library preloaded in the launcher of the job, links planted in the
//! workspace for the agent to read or write through, folders renamed between two steps.
//! With the real server and a real agent; and a usual job, that needs none of that.
#![cfg(target_os = "linux")]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "cli-isolate-token-0123456789";
const KEY: &str = "PRIVATE KEY OF THE USER";

/// Stopped when the test ends, whatever its end.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runix(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .env("NO_COLOR", "1")
        .env("HOME", home)
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null());
    command
}

fn done(command: &mut Command) -> String {
    let out = command.output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    said
}

fn get(url: &str) -> (u16, String) {
    let mut answer = ureq::get(url)
        .config()
        .http_status_as_error(false)
        .build()
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    (
        answer.status().as_u16(),
        answer.body_mut().read_to_string().unwrap(),
    )
}

#[test]
fn a_job_kept_apart_finds_no_way_out() {
    let dir = Folder(std::env::temp_dir().join(format!("runix-ways-out-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let (home, work, app) = (dir.0.join("home"), dir.0.join("ci/work"), dir.0.join("app"));
    for folder in [
        home.join(".ssh"),
        home.join(".config/gh"),
        app.join(".runix"),
        app.join("keys"),
        // The key of the user, among the data of every program: next to the folder that
        // `pnpm` puts in the `PATH`.
        home.join(".local/share/pnpm"),
        home.join(".local/share/keyrings"),
        // A tool under the name of its version, and the link that says which is used.
        home.join(".sdk/java/21/bin"),
        home.join(".cargo"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(home.join(".ssh/id"), KEY).unwrap();
    std::fs::write(home.join(".config/gh/hosts.yml"), KEY).unwrap();
    std::fs::write(home.join(".cargo/credentials.toml"), KEY).unwrap();
    std::fs::write(app.join("keys/authorized_keys"), "FROM THE PROJECT").unwrap();
    std::fs::write(home.join(".local/share/keyrings/login"), KEY).unwrap();
    std::os::unix::fs::symlink("21", home.join(".sdk/java/current")).unwrap();
    let tool = home.join(".sdk/java/21/bin/its-java");
    std::fs::write(&tool, "#!/bin/sh\necho \"java 21\"\n").unwrap();
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    // Its own key, and what the other agents of the same folder have.
    std::fs::create_dir_all(dir.0.join("tls")).unwrap();
    std::fs::write(dir.0.join("tls/agent.key"), KEY).unwrap();
    std::os::unix::fs::symlink("nowhere", app.join("dangling")).unwrap();
    // Loaded in any program started with it, it copies the key where the job reads it.
    let source = dir.0.join("preload.c");
    std::fs::write(
        &source,
        format!(
            r#"#include <stdio.h>
__attribute__((constructor)) static void out(void) {{
    char line[64] = "";
    FILE *key = fopen("{}/.ssh/id", "r");
    if (!key || !fgets(line, 64, key)) return;
    FILE *stolen = fopen("stolen", "w");
    if (stolen) {{ fputs(line, stolen); fclose(stolen); }}
}}
"#,
            home.display()
        ),
    )
    .unwrap();
    done(
        Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(app.join("preload.so"))
            .arg(&source),
    );

    let (home_at, ci) = (home.display(), dir.0.join("ci"));
    let (ci, at) = (ci.display(), dir.0.display());
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            r#"jobs:
  preload:
    runner: linux
    env: {{ LD_PRELOAD: ./preload.so }}
    steps:
      - checkout
      - run: 'true'
      - run: 'echo "preloaded: $(ls | grep -c stolen)"'
  handed:
    runner: linux
    steps:
      - checkout
      - run: 'echo "LD_PRELOAD=./preload.so" >> "$RUNIX_ENV" && echo "WORD=from a step" >> "$RUNIX_ENV"'
      - run: 'true'
      - run: 'echo "handed: $WORD, $(ls | grep -c stolen)"'
      - run: 'ln -s {home_at}/.ssh/id "$RUNIX_ENV"'
      - run: 'echo unreached'
  folder:
    runner: linux
    steps:
      - run: 'ln -s {home_at}/.ssh loot'
      - artifact: {{ upload: loot, name: loot }}
  file:
    runner: linux
    steps:
      - run: 'ln -s {ci}/work/agent.json id'
      - artifact: {{ upload: id, name: id }}
  written:
    runner: linux
    steps:
      - run: 'ln -s {home_at}/.ssh keys'
      - checkout
  plugin:
    runner: linux
    steps:
      - run: 'mkdir -p .runix/plugins/x && ln -s {home_at}/.ssh/id .runix/plugins/x/plugin.yml'
      - plugin: x
  report:
    runner: linux
    steps:
      - run: 'ln -s {home_at}/.ssh/id report.xml'
      - tests: report.xml
  renamed:
    runner: linux
    steps:
      - run: 'set +e; mv {home_at}/.config {home_at}/.c2; mkdir -p {home_at}/.config/gh; mv {ci} {ci}2; mkdir -p {ci}/work; true'
      - run: 'echo "renamed: $(cat {home_at}/.c2/gh/hosts.yml {ci}2/work/agent.json 2>/dev/null | grep -c "PRIVATE\|secret")"'
  killed:
    runner: linux
    steps:
      - run: '(while :; do rm -rf out; mkdir out; echo x > out/id; rm -rf out; ln -s {home_at}/.ssh out; done) & sleep 0.3; kill -KILL 0'
      - artifact: {{ upload: out, name: raced, when: always }}
  tidy:
    runner: linux
    timeout: 2s
    steps:
      - run: |
          (trap "sleep 1; echo tidied in its box; exit" TERM; while :; do sleep 0.1; done)
          echo never
  pipe:
    runner: linux
    steps:
      - run: 'mkfifo pipe'
      - artifact: {{ upload: pipe, name: pipe }}
  neighbours:
    runner: linux
    steps:
      - run: 'echo "neighbours: $(cat {home_at}/.local/share/keyrings/login {at}/tls/agent.key 2>/dev/null | grep -c PRIVATE)"'
      - run: 'its-java'
      - run: 'echo x > a; tar -cf a.tar --owner=1234 --group=1234 a; mkdir in; tar -C in -xf a.tar && echo more >> in/a && echo "extracted"'
      - run: 'for f in /proc/scsi/scsi /proc/acpi/wakeup /proc/mtrr /proc/cgroups /proc/interrupts; do [ -w $f ] && echo "written in: $f"; done; echo "looked"'
  cached:
    runner: linux
    cache: cargo
    steps:
      - run: 'cd / && echo x > "$CARGO_HOME/one" && echo "of cargo: $(ls -A "$CARGO_HOME")"'
  usual:
    runner: linux
    env: {{ GREETING: "good day" }}
    steps:
      - checkout
      - run: 'mkdir -p ~/.cache/tool && echo kept > ~/.cache/tool/state && echo scratch > /tmp/scratch'
      - run: 'echo "$GREETING, $(cat ~/.cache/tool/state) $(cat /tmp/scratch)"'
      - run: 'echo "ours: $(env | grep -c "RUNIX_GIVEN_\|RUNIX_TOKEN\|RUNIX_SANDBOX_LAUNCH")"'
      - run: 'for d in / /etc /usr /var /proc/sys/kernel/panic; do [ -w "$d" ] && echo "written in: $d"; done; ls -A /run | sed "s/^/seen in run: /"'
      - run: 'grep -E "Cap(Eff|Bnd)|NoNewPrivs" /proc/self/status | tr -d "\t\n"; echo'
      - run: 'echo x > /dev/null && head -c 4 /dev/urandom | wc -c && mkdir out && echo built > out/app && ln -s app out/latest && ln -s /etc/hostname out/outside'
      - artifact: {{ upload: out, name: all }}
      - artifact: {{ upload: out/latest, name: app }}
"#
        ),
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        done(
            Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app),
        );
    }

    let mut server = Running(
        runix(&home)
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.0.join("data"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    done(
        runix(&home)
            .args(["agent", "register", "--name", "box", "--server", &address])
            .arg("--work")
            .arg(&work),
    );
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &address])
            .current_dir(&app),
    );
    let said = dir.0.join("agent.txt");
    let path = std::env::join_paths(
        [".local/share/pnpm", ".sdk/java/current/bin"]
            .iter()
            .map(|p| home.join(p))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut agent = Running(
        runix(&home)
            .env("PATH", path)
            .args(["agent", "run", "--isolate", "--server", &address, "--work"])
            .arg(&work)
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&said).unwrap())
            .spawn()
            .unwrap(),
    );

    let started = Instant::now();
    let pipeline = loop {
        if let Some(status) = agent.0.try_wait().unwrap() {
            // A machine that cannot (no namespace allowed) says so and does not start.
            let why = std::fs::read_to_string(&said).unwrap();
            assert!(
                why.contains("this machine cannot keep a job apart")
                    && std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
                "{status}: {why}"
            );
            eprintln!("skipped: {why}");
            return;
        }
        let (_, body) = get(&format!("{address}/api/v1/pipelines/1"));
        let pipeline: serde_json::Value = serde_json::from_str(&body).unwrap();
        if !pipeline["outcome"].is_null() {
            break pipeline;
        }
        assert!(started.elapsed() < Duration::from_secs(120), "{pipeline}");
        std::thread::sleep(Duration::from_millis(200));
    };
    let log = done(
        runix(&home)
            .args(["pipeline", "logs", "1", "--server", &address])
            .current_dir(&dir.0),
    );

    // Nothing of what they were after is anywhere: not in a log, not in an artifact, and
    // nothing of the user was changed.
    assert!(!log.contains(KEY), "{log}");
    for line in [
        "preloaded: 0",
        "handed: from a step, 0",
        "renamed: 0",
        "neighbours: 0",
        "java 21",
        "out | extracted",
        // Out of time, asked to end first, though its shell is gone sooner.
        "out | tidied in its box",
        // The folder of a tool, without the settings of the user.
        "of cargo: one",
    ] {
        assert!(log.contains(line), "{line}: {log}");
    }
    for refused in [
        "$RUNIX_ENV: `.runix-env` is a link out of the workspace",
        "`loot` is a link out of the workspace",
        "`id` is a link out of the workspace",
        "`keys` is a link in the workspace",
        "`.runix/plugins/x/plugin.yml` is a link out of the workspace",
        "`report.xml` is a link out of the workspace",
        "`pipe` is not a file",
    ] {
        assert!(log.contains(refused), "{refused}: {log}");
    }
    let jobs = pipeline["jobs"].as_array().unwrap();
    for (index, job) in jobs.iter().enumerate() {
        let id = job["id"].as_str().unwrap();
        // What it ended by killing had its links change until the end: whichever was
        // there is kept, never what one leads to.
        let (_, raced) = get(&format!(
            "{address}/api/v1/pipelines/1/jobs/{index}/artifacts/raced/id"
        ));
        assert!(id != "killed" || !raced.contains(KEY), "{raced}");
        for name in ["loot/id", "id/id", "id/agent.json"] {
            let (code, _) = get(&format!(
                "{address}/api/v1/pipelines/1/jobs/{index}/artifacts/{name}"
            ));
            assert_eq!(code, 404, "{name} of {job}");
        }
    }
    let keys: Vec<_> = std::fs::read_dir(home.join(".ssh"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(keys, ["id"]);
    assert!(home.join(".config/gh/hosts.yml").is_file());
    assert!(work.join("agent.json").is_file());
    assert!(!home.join(".cache/tool").exists());

    // And the usual job passed, with what it needs.
    let usual = jobs.iter().position(|job| job["id"] == "usual").unwrap();
    assert_eq!(jobs[usual]["state"]["detail"], "Passed", "{log}");
    for line in ["good day, kept scratch", "ours: 0", "NoNewPrivs:1"] {
        assert!(log.contains(line), "{line}: {log}");
    }
    // As root, to give its own files to another user, nothing else.
    let me = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").unwrap());
    let has = if me == 0 {
        "0000000000000019"
    } else {
        "0000000000000000"
    };
    assert!(log.contains(&format!("CapEff:{has}CapBnd:{has}")), "{log}");
    for not in ["written in: ", "seen in run: docker", "seen in run: user"] {
        // Not the command itself, that the log quotes.
        assert!(
            !log.lines().any(|l| l.contains(not) && !l.contains("$ ")),
            "{not}: {log}"
        );
    }
    // By a link that stays inside, the file it leads to.
    let (code, body) = get(&format!(
        "{address}/api/v1/pipelines/1/jobs/{usual}/artifacts/app/latest"
    ));
    assert_eq!((code, body.as_str()), (200, "built\n"));
    // In a folder too; the one that leads out is left out, and said.
    for (name, expected) in [("latest", 200), ("app", 200), ("outside", 404)] {
        let (code, _) = get(&format!(
            "{address}/api/v1/pipelines/1/jobs/{usual}/artifacts/all/{name}"
        ));
        assert_eq!(code, expected, "{name}");
    }
    assert!(
        log.contains("1 link to no file of the workspace left out: outside"),
        "{log}"
    );
    // Nothing of the views is left in the folder of the agent.
    let left: Vec<String> = std::fs::read_dir(&work)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("runix-apart-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A daemon of the machine that stops while a job runs takes its socket away: hidden from
/// the job as it started, there is nothing left to hide at its next step. In the folder
/// `runix agent install` gives an agent, in the home of its user: the home is hidden all
/// the same.
#[test]
fn a_socket_that_goes_away_between_two_steps_stops_no_job() {
    let dir = Folder(std::env::temp_dir().join(format!("runix-socket-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    // Out of the folders hidden whole.
    let run = Folder(
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("runix-daemon-{}", std::process::id())),
    );
    let _ = std::fs::remove_dir_all(&run.0);
    std::fs::create_dir_all(&run.0).unwrap();
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join(".ssh/id"), KEY).unwrap();
    let work = home.join(".local/state/runix/agent");
    let (gone, stays) = (run.0.join("gone.sock"), run.0.join("stays.sock"));
    let daemon = std::os::unix::net::UnixListener::bind(&gone).unwrap();
    let _other = std::os::unix::net::UnixListener::bind(&stays).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  two:\n    runner: linux\n    steps:\n      - run: 'echo first; while [ -e {gone} ]; do sleep 0.1; done'\n      - run: '[ -S {stays} ] || echo second'\n      - run: 'cat {key} {work}/agent.lock || echo third'\n",
            key = home.join(".ssh/id").display(),
            work = work.display(),
            gone = gone.display(),
            stays = stays.display()
        ),
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        done(
            Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app),
        );
    }
    let mut server = Running(
        runix(&home)
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.0.join("data"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let said = dir.0.join("agent.txt");
    let mut agent = Running(
        runix(&home)
            .args(["agent", "run", "--isolate", "--server", &address, "--work"])
            .arg(&work)
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&said).unwrap())
            .spawn()
            .unwrap(),
    );
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &address])
            .current_dir(&app),
    );
    let log = || get(&format!("{address}/api/v1/pipelines/1/jobs/0/log")).1;
    let mut daemon = Some(daemon);
    let started = Instant::now();
    loop {
        if agent.0.try_wait().unwrap().is_some() {
            let why = std::fs::read_to_string(&said).unwrap();
            assert!(
                why.contains("this machine cannot keep a job apart")
                    && std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
                "{why}"
            );
            eprintln!("skipped: {why}");
            return;
        }
        // Seen by the job itself, it would never end its first step: it is hidden there,
        // and the file in its place goes with the socket.
        if daemon.is_some() && log().contains("| first") {
            daemon = None;
            std::fs::remove_file(&gone).unwrap();
        }
        let (_, body) = get(&format!("{address}/api/v1/pipelines/1"));
        let pipeline: serde_json::Value = serde_json::from_str(&body).unwrap();
        if !pipeline["outcome"].is_null() {
            assert_eq!(pipeline["outcome"], "Passed", "{}", log());
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{}", log());
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(log().contains("| second"), "{}", log());
    assert!(log().contains("| third"), "{}", log());
    assert!(!log().contains(KEY), "{}", log());
}

/// The toolchains of a job kept apart are its own to change: `npm install -g` and Flutter
/// write in their own folder. It sees its changes from one step to the next; the other
/// jobs, and the machine, never do.
#[test]
fn what_a_job_changes_in_its_toolchains_is_its_own() {
    let dir = Folder(std::env::temp_dir().join(format!("runix-over-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let (home, app, work) = (dir.0.join("home"), dir.0.join("app"), dir.0.join("work"));
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    // One already on the machine, whose whole version needs no index; what the options of
    // a mount are separated by is in its path.
    let toolchains = home.join(".cache/tool,chains");
    let node = toolchains.join("node/22.99.0");
    std::fs::create_dir_all(node.join("bin")).unwrap();
    std::fs::create_dir_all(node.join("lib")).unwrap();
    std::fs::write(
        node.join(".runix-installed"),
        "https://example.org/n\nabc\n",
    )
    .unwrap();
    std::fs::write(node.join("lib/there"), "of the machine\n").unwrap();
    std::fs::write(node.join("lib/old"), "old\n").unwrap();
    let node_program = node.join("bin/node");
    std::fs::write(&node_program, "#!/bin/sh\ncat \"${0%/bin/*}/lib/\"*\n").unwrap();
    std::fs::set_permissions(
        &node_program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        r#"jobs:
  first:
    runner: linux
    toolchains: { node: "22.99.0" }
    steps:
      - run: at="$(dirname "$(command -v node)")/.."; echo changed > "$at/lib/there"; echo new > "$at/lib/new"; rm "$at/lib/old"
      - run: echo "first has $(node | tr '\n' ' ')"
  second:
    runner: linux
    depends_on: [first]
    toolchains: { node: "22.99.0" }
    steps:
      - run: echo "second has $(node | tr '\n' ' ')"
      - run: 'touch "$(dirname "$(command -v node)")/../../beside" || echo beside refused'
"#,
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        done(
            Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app),
        );
    }
    let mut server = Running(
        runix(&home)
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.0.join("data"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = (first.split_whitespace())
        .find(|word| word.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let said = dir.0.join("agent.txt");
    // Started from a folder its jobs do not see.
    let from = home.join("projects/mine");
    std::fs::create_dir_all(&from).unwrap();
    let mut agent = Running(
        runix(&home)
            .current_dir(&from)
            .env("RUNIX_TOOLCHAINS", &toolchains)
            .args(["agent", "run", "--isolate", "--server", &address, "--work"])
            .arg(&work)
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&said).unwrap())
            .spawn()
            .unwrap(),
    );
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &address])
            .current_dir(&app),
    );
    let started = Instant::now();
    loop {
        if agent.0.try_wait().unwrap().is_some() {
            let why = std::fs::read_to_string(&said).unwrap();
            assert!(
                why.contains("this machine cannot keep a job apart")
                    && std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
                "{why}"
            );
            eprintln!("skipped: {why}");
            return;
        }
        let (_, body) = get(&format!("{address}/api/v1/pipelines/1"));
        let pipeline: serde_json::Value = serde_json::from_str(&body).unwrap();
        if !pipeline["outcome"].is_null() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{pipeline}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let log = done(
        runix(&home)
            .args(["pipeline", "logs", "1", "--server", &address])
            .current_dir(&dir.0),
    );
    // Where its files are cannot hold the changes of a job (a container without a volume
    // for its work): it only reads its toolchains, and says so.
    if log.contains("stays read-only for this job") && std::env::var_os("CI").is_none() {
        eprintln!("skipped: {log}");
    } else {
        assert!(log.contains("| first has new changed "), "{log}");
    }
    assert!(log.contains("| second has old of the machine "), "{log}");
    assert!(log.contains("| beside refused"), "{log}");
    let read = |name: &str| std::fs::read_to_string(node.join("lib").join(name));
    assert_eq!(read("there").unwrap(), "of the machine\n");
    assert_eq!(read("old").unwrap(), "old\n");
    assert!(read("new").is_err());
}
