//! What holds a job in a container, and what the owner of a machine gives a job, where
//! they meet what images and Docker are: volumes, no `sh`, a user that is not root,
//! fewer CPUs than given. With the real Docker; skipped, with a message, where it does
//! not run.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_executor::{
    Event, JobResult, Most, Options, Single, Status, Stream, docker, run, run_one,
};
use runix_workflow::model::{Network, Resources};
use runix_workflow::{Context, Plan, parse, plan};

const IMAGE: &str = "alpine:3";

fn docker_runs() -> bool {
    match docker::available() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skipped: Docker: {e}");
            false
        }
    }
}

/// The folder of a test, removed when it ends.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("runix-boxes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An image made for a test, removed when it ends.
struct Image(String);

impl Image {
    fn build(name: &str, dockerfile: &str) -> Image {
        let context = Folder::new(&format!("image-{name}"));
        std::fs::write(context.0.join("Dockerfile"), dockerfile).unwrap();
        let image = Image(format!("runix-test-{name}:{}", std::process::id()));
        let out = Command::new("docker")
            .args(["build", "--quiet", "--tag", &image.0])
            .arg(&context.0)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        image
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["image", "rm", "--force", &self.0])
            .output();
    }
}

type Lines = Arc<Mutex<Vec<String>>>;
type OnEvent = Arc<dyn Fn(&Event) + Send + Sync>;

/// Where the lines of a run go, what RUNIX says marked; `seen` is told each one.
fn sink(seen: impl Fn(&str) + Send + Sync + 'static) -> (Lines, OnEvent) {
    let lines = Lines::default();
    let to = lines.clone();
    let on_event = move |event: &Event| {
        if let Event::Line { stream, text, .. } = event {
            let mark = if *stream == Stream::Runix {
                "runix: "
            } else {
                ""
            };
            seen(text);
            to.lock().unwrap().push(format!("{mark}{text}"));
        }
    };
    (lines, Arc::new(on_event))
}

fn planned(workflow: &str) -> Plan {
    plan(&parse(workflow).unwrap(), &Context::default())
}

/// The only job of `plan`, as a local run runs it.
fn alone(dir: &Path, plan: &Plan) -> (JobResult, Vec<String>) {
    let (lines, on_event) = sink(|_| {});
    let mut options = Options::new(dir);
    options.on_event = on_event;
    let report = run(plan, &options).unwrap();
    let lines = lines.lock().unwrap().clone();
    (report.jobs[0].clone(), lines)
}

/// The only job of `workflow`, as an agent whose owner gives `most` runs it.
fn given(dir: &Path, workflow: &str, most: Most) -> (JobResult, Vec<String>) {
    let (lines, on_event) = sink(|_| {});
    let single = Single {
        run: 1,
        pipeline: "boxes".into(),
        variables: Vec::new(),
        apart: Default::default(),
        project: dir.to_path_buf(),
        dir: dir.to_path_buf(),
        keep: false,
        on_event,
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
        most,
    };
    let result = run_one(&planned(workflow).jobs[0], &single);
    let lines = lines.lock().unwrap().clone();
    (result, lines)
}

fn said(lines: &[String], what: &str) -> bool {
    lines.iter().any(|l| l == what)
}

fn begins(lines: &[String], what: &str) -> bool {
    lines.iter().any(|l| l.starts_with(what))
}

#[test]
fn what_a_job_writes_in_the_volumes_of_its_image_is_counted() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("volumes");
    // What the image itself puts in its volume is not what the job writes.
    let image = Image::build(
        "volume",
        &format!(
            "FROM {IMAGE}\nRUN mkdir /data && head -c 25000000 /dev/urandom > /data/own\nVOLUME /data\n"
        ),
    );
    let (result, lines) = alone(
        &dir.0,
        &planned(&format!(
            r#"jobs:
  volumes:
    runner: linux
    container: {}
    resources: {{ disk: 20MB }}
    steps:
      - run: head -c 2000000 /dev/zero > /data/small && sleep 3 && echo within
      - run: head -c 50000000 /dev/zero > /data/big && sleep 8 && echo beyond
"#,
            image.0
        )),
    );
    assert!(said(&lines, "within"), "{lines:#?}");
    // An agent that is not root does not read them, and says so.
    if said(
        &lines,
        "runix: note: what it writes in the volumes of its image is not counted, this agent cannot read them: /data",
    ) {
        assert_eq!(result.status, Status::Passed, "{lines:#?}");
        return;
    }
    assert!(
        said(
            &lines,
            "runix: disk 20 MB: what the container writes (its volumes included), measured every 1 s"
        ),
        "{lines:#?}"
    );
    assert!(!said(&lines, "beyond"), "{lines:#?}");
    assert!(
        said(
            &lines,
            "runix: container: stopped for lack of disk (the job may write 20 MB in it)"
        ),
        "{lines:#?}"
    );
    assert!(
        matches!(result.status, Status::Failed { step: 2, .. }),
        "{lines:#?}"
    );
}

/// The step that takes `sh` away, or puts there one that does nothing, is not beyond the
/// limit for long: its container is killed, the log says only that, and what the job made
/// is still copied out of it.
#[test]
fn a_container_whose_shell_is_gone_is_killed_beyond_its_disk() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("shell");
    for shell in [
        "rm /bin/sh",
        "rm /bin/sh && printf '#!/bin/true\\n' > /bin/sh && chmod +x /bin/sh",
    ] {
        let started = Instant::now();
        let (result, lines) = alone(
            &dir.0,
            &planned(&format!(
                r#"jobs:
  shell-less:
    runner: linux
    container: {IMAGE}
    resources: {{ disk: 10MB }}
    steps:
      - run: |
          echo made > made; {shell}
          head -c 40000000 /dev/zero > big; sleep 60; echo beyond
      - run: echo after
        when: always
      - artifact: {{ upload: made, name: made, when: always }}
"#
            )),
        );
        assert!(started.elapsed() < Duration::from_secs(40), "{lines:#?}");
        assert!(
            matches!(result.status, Status::Failed { step: 1, .. }),
            "{lines:#?}"
        );
        assert!(
            said(
                &lines,
                "runix: container: killed for lack of disk (the job may write 10 MB in it)"
            ),
            "{lines:#?}"
        );
        for not in ["beyond", "after", "runix: container: stopped"] {
            assert!(!begins(&lines, not), "{not}: {lines:#?}");
        }
        assert!(
            said(
                &lines,
                "runix: cannot start: the container of the job was killed for lack of disk"
            ),
            "{lines:#?}"
        );
        assert_eq!(result.artifacts.len(), 1, "{lines:#?}");
    }
}

/// What an image, or a step, puts in place of `sh` and `chown` may never end: the
/// container beyond its disk is killed all the same, and a job ends when its time is over.
#[test]
fn a_command_of_a_container_that_never_ends_holds_no_job() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("never");
    const NEVER: &str = r"printf '#!/bin/ash\nwhile :; do sleep 1; done\n'";
    let started = Instant::now();
    let (result, lines) = alone(
        &dir.0,
        &planned(&format!(
            r#"jobs:
  shell:
    runner: linux
    container: {IMAGE}
    timeout: 60s
    resources: {{ disk: 10MB }}
    steps:
      - run: |
          rm /bin/sh; {NEVER} > /bin/sh; chmod +x /bin/sh
          head -c 40000000 /dev/zero > big; sleep 100; echo beyond
"#
        )),
    );
    assert!(started.elapsed() < Duration::from_secs(50), "{lines:#?}");
    assert!(
        matches!(result.status, Status::Failed { step: 1, .. }),
        "{lines:#?}"
    );
    assert!(
        said(
            &lines,
            "runix: container: killed for lack of disk (the job may write 10 MB in it)"
        ),
        "{lines:#?}"
    );

    // Given nothing by its `chown`, nor its user by its `id`: its time is over first.
    for (name, command) in [("chown", "/bin/chown"), ("id", "/usr/bin/id")] {
        let image = Image::build(
            name,
            &format!(
                "FROM {IMAGE}\nRUN adduser -D dev && rm {command} && {NEVER} > {command} && chmod +x {command}\nUSER dev\n"
            ),
        );
        let started = Instant::now();
        let (result, lines) = alone(
            &dir.0,
            &planned(&format!(
                "jobs:\n  {name}:\n    runner: linux\n    container: {}\n    timeout: 5s\n    steps: [checkout, {{ run: echo ran }}]\n",
                image.0
            )),
        );
        assert!(started.elapsed() < Duration::from_secs(40), "{lines:#?}");
        assert!(
            matches!(result.status, Status::TimedOut { .. }),
            "{lines:#?}"
        );
        assert!(!said(&lines, "ran"), "{lines:#?}");
    }
}

/// A step that runs after the failure still has its container, to clean or to say why,
/// though it is still beyond its disk.
#[test]
fn a_step_after_the_failure_still_has_its_container() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("after");
    let (result, lines) = alone(
        &dir.0,
        &planned(&format!(
            r#"jobs:
  after:
    runner: linux
    container: {IMAGE}
    resources: {{ disk: 10MB }}
    steps:
      - run: head -c 40000000 /dev/zero > big; sleep 60; echo beyond
      - run: rm big && sleep 3 && echo cleaned
        when: failure
"#
        )),
    );
    assert!(
        matches!(result.status, Status::Failed { step: 1, .. }),
        "{lines:#?}"
    );
    assert!(said(&lines, "cleaned"), "{lines:#?}");
    assert!(!said(&lines, "beyond"), "{lines:#?}");
}

#[test]
fn what_a_container_says_is_not_kept_on_the_machine() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("logs");
    let name = Arc::new(Mutex::new(String::new()));
    let kept = Arc::new(Mutex::new(String::new()));
    let (lines, on_event) = {
        let kept = kept.clone();
        sink(move |line| {
            // `container NAME started from IMAGE`.
            let words: Vec<&str> = line.split(' ').collect();
            if let ["container", container, "started", ..] = words[..] {
                *name.lock().unwrap() = container.to_owned();
            }
            if line == "wrote" {
                let out = Command::new("docker")
                    .args(["inspect", "--format"])
                    .arg("{{.HostConfig.LogConfig.Type}} [{{.LogPath}}]")
                    .arg(&*name.lock().unwrap())
                    .output()
                    .unwrap();
                *kept.lock().unwrap() = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            }
        })
    };
    let mut options = Options::new(&dir.0);
    options.on_event = on_event;
    let report = run(
        &planned(&format!(
            "jobs:\n  talks:\n    runner: linux\n    container: {IMAGE}\n    steps:\n      - run: head -c 3000000 /dev/zero | tr '\\0' 'x' > /proc/1/fd/1; echo wrote; sleep 2; echo heard\n"
        )),
        &options,
    )
    .unwrap();
    let lines = lines.lock().unwrap().clone();
    assert_eq!(report.jobs[0].status, Status::Passed, "{lines:#?}");
    assert!(said(&lines, "heard"), "{lines:#?}");
    assert_eq!(*kept.lock().unwrap(), "none []");
}

#[test]
fn the_user_of_an_image_writes_in_the_workspace() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("user");
    std::fs::create_dir(dir.0.join("src")).unwrap();
    std::fs::write(dir.0.join("src/main"), "one\n").unwrap();
    std::os::unix::fs::symlink("/etc/passwd", dir.0.join("src/link")).unwrap();
    let image = Image::build(
        "user",
        &format!("FROM {IMAGE}\nRUN adduser -D -u 1234 dev\nUSER dev\n"),
    );
    let (result, lines) = alone(
        &dir.0,
        &planned(&format!(
            r#"jobs:
  user:
    runner: linux
    container: {}
    steps:
      - run: touch before && echo "as $(id -un)"
      - checkout
      - run: echo two >> src/main && mkdir -p out/deep && cp src/main out/deep/app && echo built
      - checkout
      - run: echo three >> src/main && echo "again"; stat -c '%U' /etc/passwd
      - artifact: {{ upload: out, name: out }}
"#,
            image.0
        )),
    );
    assert_eq!(result.status, Status::Passed, "{lines:#?}");
    for line in ["as dev", "built", "again"] {
        assert!(said(&lines, line), "{line}: {lines:#?}");
    }
    // What a link of the project leads to is not given with it.
    assert_eq!(lines.iter().filter(|l| *l == "root").count(), 1);
    assert!(!begins(&lines, "runix: note"), "{lines:#?}");
    assert_eq!(
        std::fs::read_to_string(result.artifacts[0].dir.join("deep/app")).unwrap(),
        "one\ntwo\n"
    );
}

/// The folders a job in a container keeps: as they were in the next one, given to the
/// user of its image, with their dates, links and rights; never from one image to
/// another, and never written by the pull request of a fork.
#[test]
fn a_job_in_a_container_keeps_its_folders() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("kept");
    std::fs::create_dir(dir.0.join("src")).unwrap();
    std::fs::write(dir.0.join("src/main"), "one\n").unwrap();
    std::fs::write(dir.0.join("src/other"), "other\n").unwrap();
    let image = Image::build(
        "kept",
        &format!("FROM {IMAGE}\nRUN adduser -D -u 1234 dev\nUSER dev\n"),
    );
    let workflow = |image: &str| {
        planned(&format!(
            r#"jobs:
  kept:
    runner: linux
    container: {image}
    cache: {{ directories: [deps, out/bin, never] }}
    steps:
      - run: |
          if [ -d deps ]; then
            echo "found $(stat -c '%a %u %Y' deps/tool) $(cat deps/long/*) $(readlink deps/link)"
            [ deps/tool -ef deps/same ] && echo "one file, two names"
            [ -d aaa ] || echo "shared: $(cat deps/shared)"
            echo mine >> deps/tool && echo "written to"
          else
            mkdir -p deps/long aaa out/bin
            echo tool > deps/tool && chmod 750 deps/tool && touch -d '2020-01-02 03:04:05' deps/tool
            ln deps/tool deps/same
            echo elsewhere > aaa/file && ln aaa/file deps/shared
            ln -s /etc/passwd deps/link
            echo long > deps/long/$(printf '%0180d' 1)
            mkfifo deps/pipe
          fi
      - checkout
      - run: |
          echo "dated $(stat -c %Y src/main) $(stat -c %Y src/other)"
          echo changed >> src/other
          (while :; do echo line >> out/bin/log; done) > /dev/null 2>&1 &
"#
        ))
    };
    let dated = |lines: &[String]| {
        let line = lines.iter().find_map(|l| l.strip_prefix("dated "));
        let (main, other) = line.unwrap().split_once(' ').unwrap();
        (main.parse::<u64>().unwrap(), other.parse::<u64>().unwrap())
    };
    let (result, first) = alone(&dir.0, &workflow(&image.0));
    assert_eq!(result.status, Status::Passed, "{first:#?}");
    assert!(
        first.iter().any(|l| l
            .starts_with("runix: cache directories: deps, out/bin, never kept (key ")
            && l.ends_with("; not there: never")),
        "{first:#?}"
    );

    // The dates of the project are of a second at most: the next checkout is of another.
    std::thread::sleep(Duration::from_millis(1100));
    let (result, second) = alone(&dir.0, &workflow(&image.0));
    assert_eq!(result.status, Status::Passed, "{second:#?}");
    for line in [
        "found 750 1234 1577934245 long /etc/passwd",
        "one file, two names",
        "shared: elsewhere",
        "written to",
        "runix: cache directories: 1 of 2 files of the project as when they were kept: their dates too",
    ] {
        assert!(said(&second, line), "{line}: {second:#?}");
    }
    // A file a step changed before the folders were kept is new.
    let (one, two) = (dated(&first), dated(&second));
    assert!(one.0 == two.0 && one.1 < two.1, "{one:?} {two:?}");

    // Another image: what was made in the first one is not for it.
    let (result, other) = alone(&dir.0, &workflow(IMAGE));
    assert_eq!(result.status, Status::Passed, "{other:#?}");
    assert!(
        begins(
            &other,
            &format!("runix: cache directories: none kept yet for this job in {IMAGE} (key ")
        ),
        "{other:#?}"
    );
    assert!(!begins(&other, "found "), "{other:#?}");

    // The pull request of a fork reads them, and never writes them.
    let mut fork = workflow(&image.0);
    fork.jobs[0].folders.as_mut().unwrap().read_only = true;
    let (result, read) = alone(&dir.0, &fork);
    assert_eq!(result.status, Status::Passed, "{read:#?}");
    assert!(begins(&read, "found 750 1234 "), "{read:#?}");
    assert!(
        said(
            &read,
            "runix: cache directories: not kept: a pull request from a fork reads them, never writes them"
        ),
        "{read:#?}"
    );
}

/// What a step wrote among the settings of a tool (`cargo login`) is not kept, even when
/// the workflow keeps all of the folder of its tools.
#[test]
fn the_credentials_of_a_tool_are_not_kept() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("credentials");
    for container in [format!("    container: {IMAGE}\n"), String::new()] {
        let plan = planned(&format!(
            "jobs:\n  login{}:\n    runner: linux\n{container}    cache: {{ tools: [cargo], directories: [.runix-cache] }}\n    steps:\n      - run: ls .runix-cache/cargo; rm -f $CARGO_HOME/credentials.toml; echo token > $CARGO_HOME/credentials.toml; echo crate > $CARGO_HOME/crate\n",
            container.len()
        ));
        let (result, first) = alone(&dir.0, &plan);
        assert_eq!(result.status, Status::Passed, "{first:#?}");
        let (result, second) = alone(&dir.0, &plan);
        assert_eq!(result.status, Status::Passed, "{second:#?}");
        assert!(said(&second, "crate"), "{second:#?}");
        assert_eq!(
            said(&second, "credentials.toml"),
            said(&first, "credentials.toml"),
            "{second:#?}"
        );
    }
}

/// A folder that a step made a link is not what the link leads to.
#[test]
fn a_link_in_a_container_is_not_kept_as_a_folder() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("link");
    let (result, lines) = alone(
        &dir.0,
        &planned(&format!(
            "jobs:\n  link:\n    runner: linux\n    container: {IMAGE}\n    cache: {{ directories: [deps] }}\n    steps:\n      - run: ln -s /etc deps\n"
        )),
    );
    assert_eq!(result.status, Status::Passed, "{lines:#?}");
    assert!(
        said(
            &lines,
            "runix: cache directories: not kept: `deps` is a link"
        ),
        "{lines:#?}"
    );
}

#[test]
fn more_cpus_than_docker_has_are_all_it_has() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("cpus");
    let out = Command::new("docker")
        .args(["info", "--format", "{{.NCPU}}"])
        .output()
        .unwrap();
    let there = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let most = Most {
        cpus: Some(5000),
        ..Most::default()
    };
    let services = "    services:\n      cache:\n        image: redis:7-alpine\n        ports: [6379]\n        ready: redis-cli ping\n";
    let steps = "    steps:\n      - run: echo ran\n";
    let container = format!("    container: {IMAGE}\n");
    for (container, services) in [(container.as_str(), services), ("", services)] {
        let (result, lines) = given(
            &dir.0,
            &format!("jobs:\n  many:\n    runner: linux\n{container}{services}{steps}"),
            most,
        );
        assert_eq!(result.status, Status::Passed, "{lines:#?}");
        assert!(said(&lines, "ran"), "{lines:#?}");
        if !container.is_empty() {
            assert!(
                lines
                    .iter()
                    .any(|l| l.ends_with(&format!("started from {IMAGE} · --cpus {there}"))),
                "{lines:#?}"
            );
        }
    }
    // What the job asks for itself is not lowered in silence.
    let (result, lines) = given(
        &dir.0,
        &format!(
            "jobs:\n  asks:\n    runner: linux\n{container}    resources: {{ cpu: 4000 }}\n{steps}"
        ),
        most,
    );
    assert_eq!(
        result.status,
        Status::Failed {
            step: 0,
            code: None
        },
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l
            .starts_with(&format!("runix: cannot start a container of {IMAGE}: "))
            && l.contains(&format!("only {there} CPUs available"))),
        "{lines:#?}"
    );
}

/// The options of the owner of a machine hold the memory of a job that sets no
/// `resources`, not its processes to fewer than without them.
#[test]
fn a_job_without_resources_keeps_its_processes_whatever_its_owner_gives() {
    let dir = Folder::new("processes");
    let steps = "    steps:\n      - run: i=0; while [ $i -lt 1200 ]; do sleep 20 & i=$((i+1)); done; echo \"started $i\"\n";
    let most = Most {
        memory: Some(4 << 30),
        ..Most::default()
    };
    let (result, lines) = given(
        &dir.0,
        &format!("jobs:\n  many:\n    runner: linux\n{steps}"),
        most,
    );
    assert_eq!(result.status, Status::Passed, "{lines:#?}");
    assert!(said(&lines, "started 1200"), "{lines:#?}");
    assert!(
        begins(&lines, "runix: sandbox: memory 4 GB, 16384 processes"),
        "{lines:#?}"
    );
    // One that asks for something is held to 1024, as said.
    let (_, lines) = given(
        &dir.0,
        "jobs:\n  asks:\n    runner: linux\n    resources: { memory: 1GB }\n    steps: [{ run: 'true' }]\n",
        most,
    );
    assert!(
        begins(&lines, "runix: sandbox: memory 1 GB, 1024 processes"),
        "{lines:#?}"
    );
}

/// The network a policy of the server cuts, on a job whose workflow asks for services:
/// what cannot be is said, not tried.
#[test]
fn a_job_a_policy_cuts_from_the_network_says_its_services_are_out_of_reach() {
    if !docker_runs() {
        return;
    }
    let dir = Folder::new("policy");
    let mut plan = planned(&format!(
        "jobs:\n  cut:\n    runner: linux\n    container: {IMAGE}\n    services: {{ cache: {{ image: redis:7-alpine }} }}\n    steps: [{{ run: echo ran }}]\n"
    ));
    plan.jobs[0].resources = Some(Resources {
        network: Some(Network::None),
        ..Resources::default()
    });
    let (result, lines) = alone(&dir.0, &plan);
    assert_eq!(
        result.status,
        Status::Failed {
            step: 0,
            code: None
        }
    );
    assert_eq!(
        lines,
        ["runix: a job with `network: none` cannot reach its services"]
    );
    // On the machine itself, a step may do without them.
    plan.jobs[0].container = None;
    let (_, lines) = alone(&dir.0, &plan);
    assert!(
        said(
            &lines,
            "runix: note: a job with `network: none` cannot reach its services"
        ),
        "{lines:#?}"
    );
    assert!(said(&lines, "ran"), "{lines:#?}");
}
