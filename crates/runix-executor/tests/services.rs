//! The services of a job: real containers (PostgreSQL), ready before its steps, reached
//! from the machine and from a container, and removed after them. Skipped, with a
//! message, where Docker does not run.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use runix_executor::{Event, Options, Outcome, Report, Status, Stream, docker, run};
use runix_workflow::{Context, parse, plan};

fn docker_runs() -> bool {
    match docker::available() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("Docker tests skipped: {e}");
            false
        }
    }
}

fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-services-{name}-{}", std::process::id()));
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

const POSTGRES: &str = "postgres:18-alpine";

/// What RUNIX left behind (nothing, ever): the containers of the services of a job,
/// and their networks.
fn leftovers(job: &str) -> String {
    let mut out = String::new();
    for kind in ["ps", "network"] {
        let mut command = Command::new("docker");
        if kind == "ps" {
            command.args(["ps", "--all"]);
        } else {
            command.args(["network", "ls"]);
        }
        let list = command
            .args(["--quiet", "--filter", "label=runix=service"])
            .args(["--filter", &format!("name=-{job}-")])
            .output()
            .unwrap();
        out.push_str(String::from_utf8_lossy(&list.stdout).trim());
    }
    out
}

#[test]
fn a_database_is_ready_for_the_steps_then_removed() {
    if !docker_runs() {
        return;
    }
    let dir = project("postgres");
    let started = Instant::now();
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  on-machine:
    runner: linux
    services:
      db:
        image: {POSTGRES}
        env: {{ POSTGRES_PASSWORD: runix-test }}
        ports: [5432]
        ready: pg_isready -U postgres -h 127.0.0.1
    steps:
      - run: echo "db at $RUNIX_SERVICE_DB_HOST:$RUNIX_SERVICE_DB_PORT ($RUNIX_SERVICE_DB_PORT_5432)"
      - run: bash -c 'exec 3<>/dev/tcp/$RUNIX_SERVICE_DB_HOST/$RUNIX_SERVICE_DB_PORT' && echo reached
  in-container:
    runner: linux
    container: {POSTGRES}
    services:
      db:
        image: {POSTGRES}
        env: {{ POSTGRES_PASSWORD: runix-test, POSTGRES_DB: shop }}
        ports: [5432]
        ready: pg_isready -U postgres -d shop -h 127.0.0.1
    steps:
      - run: PGPASSWORD=runix-test psql -h "$RUNIX_SERVICE_DB_HOST" -p "$RUNIX_SERVICE_DB_PORT" -U postgres -d shop -tAc "create table t (n int); insert into t values (40), (2); select 'sum ' || sum(n) from t"
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
    assert!(
        lines.iter().any(|l| l
            .starts_with("runix: service db started from postgres:18-alpine · 5432 → 127.0.0.1:")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("runix: service db ready after ")),
        "{lines:#?}"
    );
    let at = lines
        .iter()
        .find_map(|l| l.strip_prefix("db at 127.0.0.1:"))
        .expect("the address of the service");
    let (port, same) = at.split_once(' ').unwrap();
    assert!(port.parse::<u16>().unwrap() > 0);
    assert_eq!(same, format!("({port})"));
    assert!(lines.contains(&"reached".to_owned()), "{lines:#?}");
    // From a container: by its name, on its own port, a real query.
    assert!(
        lines.contains(
            &"runix: service db started from postgres:18-alpine · 5432 → db:5432".to_owned()
        ),
        "{lines:#?}"
    );
    assert!(lines.contains(&"sum 42".to_owned()), "{lines:#?}");
    // The values given to a service are never written.
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("runix: service") && l.contains("runix-test")),
        "{lines:#?}"
    );
    assert_eq!(leftovers("on-machine"), "");
    assert_eq!(leftovers("in-container"), "");
    eprintln!("two jobs with a database in {:?}", started.elapsed());
}

#[test]
fn a_service_never_ready_fails_the_job_before_its_steps() {
    if !docker_runs() {
        return;
    }
    let dir = project("never");
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  never-ready:
    runner: linux
    services:
      db:
        image: {POSTGRES}
        env: {{ POSTGRES_PASSWORD: runix-test }}
        ready: test -f /never
        timeout: 3s
    steps:
      - run: echo should-not-run
  gone:
    runner: linux
    services:
      broken:
        image: {POSTGRES}
        ready: test -f /never
        timeout: 60s
    steps:
      - run: echo should-not-run
"#
        ),
    );
    assert_eq!(report.outcome, Outcome::Failed, "{lines:#?}");
    for job in &report.jobs {
        assert_eq!(
            job.status,
            Status::Failed {
                step: 0,
                code: None
            },
            "{lines:#?}"
        );
    }
    assert!(!lines.contains(&"should-not-run".to_owned()), "{lines:#?}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("runix: service db not ready after ")),
        "{lines:#?}"
    );
    // PostgreSQL without a password stops at once, and says why.
    assert!(
        lines.contains(&"runix: service broken stopped before it was ready".to_owned()),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("POSTGRES_PASSWORD")),
        "{lines:#?}"
    );
    assert_eq!(leftovers("never-ready"), "");
    assert_eq!(leftovers("gone"), "");
}

/// A volume is the same in the job and in its services: what one writes the other reads,
/// both ways; read only where it is said, new at each run, and removed with the job.
#[test]
fn a_job_shares_volumes_with_its_services() {
    if !docker_runs() {
        return;
    }
    let dir = project("volumes");
    let workflow = format!(
        r#"jobs:
  sharing:
    runner: linux
    container:
      image: {POSTGRES}
      volumes: {{ base: {{ path: /base, read_only: true }}, drop: /drop }}
    services:
      db:
        image: {POSTGRES}
        env: {{ POSTGRES_PASSWORD: runix-test }}
        ports: [5432]
        ready: pg_isready -U postgres -h 127.0.0.1
        volumes: {{ base: /var/lib/postgresql, drop: {{ path: /in, read_only: true }} }}
    steps:
      - run: echo "there $(ls /drop | wc -l)"
      - run: echo "version $(find /base -name PG_VERSION -path '*docker/PG_VERSION' -exec cat {{}} +)"
      - run: touch /base/mine 2>&1 || echo refused
      - run: echo hello > /drop/word
      - run: PGPASSWORD=runix-test psql -h db -U postgres -tAc "select 'read ' || pg_read_file('/in/word')"
"#
    );
    for _ in 0..2 {
        let (report, lines) = go(&dir, &workflow);
        assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
        for line in ["there 0", "version 18", "refused", "read hello"] {
            assert!(lines.contains(&line.to_owned()), "{line}: {lines:#?}");
        }
    }
    let left = Command::new("docker")
        .args(["volume", "ls", "--quiet", "--filter", "name=-sharing-"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&left.stdout), "");
    assert_eq!(leftovers("sharing"), "");
}

/// Docker takes the connections of a port before anything listens on it, and PostgreSQL
/// makes its database first: without `ready`, the steps wait for the port itself, of an
/// image that has a `cat` to look at it or none.
#[test]
fn a_service_is_ready_once_it_listens() {
    if !docker_runs() {
        return;
    }
    let dir = project("listens");
    let bare = format!("runix-test-bare:{}", std::process::id());
    std::fs::write(
        dir.join("Dockerfile"),
        format!(
            r#"FROM {POSTGRES} AS alpine
FROM scratch
COPY --from=alpine /bin/busybox /busybox
COPY --from=alpine /lib/ld-musl-* /lib/
ENTRYPOINT ["/busybox", "sh", "-c", "/busybox sleep 3; exec /busybox nc -lk -p 8080 -e /busybox echo hello"]
"#
        ),
    )
    .unwrap();
    let docker = |args: &[&str]| {
        let mut command = std::process::Command::new("docker");
        let out = command.args(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    docker(&["pull", "--quiet", POSTGRES]);
    docker(&["build", "--quiet", "--tag", &bare, "."]);
    let services = format!(
        r#"    services:
      db: {{ image: {POSTGRES}, env: {{ POSTGRES_PASSWORD: runix-test, a.name-with.dots: "1" }}, ports: [5432] }}
      bare: {{ image: "{bare}", ports: [8080] }}
"#
    );
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  machine:
    runner: linux
{services}    steps:
      - run: bash -c 'exec 3<>/dev/tcp/$RUNIX_SERVICE_BARE_HOST/$RUNIX_SERVICE_BARE_PORT; read word <&3; echo "machine $word"'
  container:
    runner: linux
    container: {POSTGRES}
{services}    steps:
      - run: PGPASSWORD=runix-test psql -h db -U postgres -tAc "select 'sum ' || 42"
      - run: echo "container $(nc bare 8080)"
  shut:
    runner: linux
    container: {POSTGRES}
    services:
      db: {{ image: {POSTGRES}, env: {{ POSTGRES_PASSWORD: runix-test }}, ports: [5433], timeout: 3s }}
    steps:
      - run: echo should-not-run
"#
        ),
    );
    docker(&["image", "rm", "--force", &bare]);
    let said = |line: &str| lines.iter().any(|l| l == line);
    for line in ["machine hello", "sum 42", "container hello"] {
        assert!(said(line), "{line}: {lines:#?}");
    }
    assert!(!said("should-not-run"), "{lines:#?}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("runix: service db not ready after ")
                && l.ends_with("s: nothing listens on its port 5433")),
        "{lines:#?}"
    );
    let passed = report.jobs.iter().filter(|j| j.status == Status::Passed);
    assert_eq!(passed.count(), 2, "{lines:#?}");
    for job in ["machine", "container", "shut"] {
        assert_eq!(leftovers(job), "");
    }
}
