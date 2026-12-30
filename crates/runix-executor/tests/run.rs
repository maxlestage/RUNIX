//! Real pipelines, run on this machine with the shell.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_executor::{Event, Options, Outcome, Report, Status, Stream, run};
use runix_workflow::{Context, parse, plan};

/// A new project folder for one test.
fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-exec-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `workflow` in `dir`; returns the report and every line the jobs wrote.
fn go(
    dir: &Path,
    workflow: &str,
    configure: impl FnOnce(&mut Options),
) -> (Report, Vec<(String, String)>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut options = Options::new(dir);
    options.on_event = Arc::new(move |event| {
        if let Event::Line { job, stream, text } = event
            && *stream != Stream::Runix
        {
            sink.lock().unwrap().push((job.clone(), text.clone()));
        }
    });
    configure(&mut options);
    let workflow = parse(workflow).unwrap();
    let report = run(&plan(&workflow, &Context::default()), &options).unwrap();
    let lines = lines.lock().unwrap().clone();
    (report, lines)
}

fn status<'a>(report: &'a Report, id: &str) -> &'a Status {
    &report.jobs.iter().find(|j| j.id == id).unwrap().status
}

#[test]
fn runs_the_steps_in_an_isolated_copy_of_the_project() {
    let dir = project("checkout");
    std::fs::write(dir.join("hello.txt"), "hello from the project\n").unwrap();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("target/big.bin"), "never copied").unwrap();
    let (report, lines) = go(
        &dir,
        r#"jobs:
  read:
    runner: linux
    steps:
      - checkout
      - run: cat hello.txt && test ! -e target/big.bin && echo "job $RUNIX_JOB, run $RUNIX_RUN, CI=$CI"
      - run: touch written-here.txt
"#,
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(report.run, 1);
    assert!(
        lines.contains(&("read".into(), "hello from the project".into())),
        "{lines:?}"
    );
    assert!(
        lines.contains(&("read".into(), "job read, run 1, CI=true".into())),
        "{lines:?}"
    );
    // The working directory is gone, and the project untouched.
    assert!(!dir.join("written-here.txt").exists());
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/read.log")).unwrap();
    assert!(log.contains("  out | hello from the project"), "{log}");
    assert!(log.contains("runix | $ checkout"), "{log}");
    // The next run gets the next number, and what its workflow says of `CI` wins.
    let (again, lines) = go(
        &dir,
        "env: { CI: 'false' }\njobs:\n  a:\n    runner: linux\n    steps:\n      - run: echo \"CI=$CI\"\n",
        |_| {},
    );
    assert_eq!(again.run, 2);
    assert_eq!(lines, [("a".to_owned(), "CI=false".to_owned())]);
}

/// Git run in `dir`, that must do it.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.org"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn a_job_has_the_history_of_the_project_and_changes_none_of_it() {
    let dir = project("history");
    git(&dir, &["init", "--quiet"]);
    std::fs::write(dir.join("one.txt"), "one\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "first"]);
    git(&dir, &["tag", "v1.2.0"]);
    std::fs::write(dir.join("two.txt"), "two\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "second"]);
    git(&dir, &["branch", "other"]);
    let with_a_password = "https://ada:hidden@git.example.org/acme/app.git";
    git(&dir, &["remote", "add", "origin", with_a_password]);
    let head = git(&dir, &["rev-parse", "HEAD"]);
    let workflow = r#"jobs:
  read:
    runner: linux
    steps:
      - checkout
      - run: |
          echo "at $(git rev-parse HEAD) on $(git branch --show-current)"
          echo "version $(git describe --tags)"
          echo "$(git log --oneline | wc -l) commits, $(git diff --name-only v1.2.0)"
          echo "status [$(git status --porcelain)]"
          echo "from $(git remote get-url origin)"
          grep -r hidden .git && echo "a password"
          git rev-parse --verify --quiet other
      - run: |
          git config user.name Bo && git config user.email bo@example.org
          echo three > three.txt && git add . && git commit --quiet -m third
          git tag v9 && git branch -D other && git describe --tags
      - checkout
      - run: git describe --tags
"#;
    let (report, lines) = go(&dir, workflow, |_| {});
    assert_eq!(report.outcome, Outcome::Passed, "{lines:?}");
    let said: Vec<_> = lines.iter().map(|(_, line)| line.trim()).collect();
    let short = &head[..7];
    for line in [
        format!("at {head} on main"),
        format!("version v1.2.0-1-g{short}"),
        "2 commits, two.txt".into(),
        "status []".into(),
        "from https://git.example.org/acme/app.git".into(),
        head.clone(),
        "v9".into(),
    ] {
        assert!(said.contains(&line.as_str()), "{line}: {said:?}");
    }
    assert!(!said.contains(&"a password"), "{said:?}");
    assert_eq!(said.last(), Some(&"v9"), "{said:?}");
    // What the job committed, tagged and removed was its own.
    assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&dir, &["tag"]), "v1.2.0");
    assert_eq!(git(&dir, &["rev-parse", "other"]), head);
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/read.log")).unwrap();
    assert!(
        log.contains("runix | 2 files copied, with their Git history"),
        "{log}"
    );
    // What is not committed yet is there as such.
    std::fs::write(dir.join("one.txt"), "changed\n").unwrap();
    git(&dir, &["checkout", "--quiet", "--detach"]);
    let (_, lines) = go(
        &dir,
        "jobs:\n  a:\n    runner: linux\n    steps: [checkout, { run: 'git status --porcelain && git describe --tags --dirty' }]\n",
        |_| {},
    );
    let said: Vec<_> = lines.iter().map(|(_, line)| line.as_str()).collect();
    assert_eq!(said, [" M one.txt", &format!("v1.2.0-1-g{short}-dirty")]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_command_that_fails_in_a_step_of_several_lines_is_never_hidden() {
    let dir = project("lines");
    let (report, lines) = go(
        &dir,
        r#"jobs:
  tests:
    runner: linux
    steps:
      - run: |
          echo before
          sh -c 'exit 4'
          echo after
  pipe:
    runner: linux
    shell: bash
    steps:
      - run: |
          (echo tested; exit 5) | cat
          echo after
  expected:
    runner: linux
    steps:
      - run: |
          false || echo "it may"
          if false; then echo never; fi
          set +e
          false
          echo "went on"
"#,
        |_| {},
    );
    let failed = |code| Status::Failed {
        step: 1,
        code: Some(code),
    };
    assert_eq!(*status(&report, "tests"), failed(4), "{lines:?}");
    assert_eq!(*status(&report, "pipe"), failed(5), "{lines:?}");
    assert_eq!(*status(&report, "expected"), Status::Passed, "{lines:?}");
    let said: Vec<_> = lines.iter().map(|(_, line)| line.as_str()).collect();
    for line in ["before", "tested", "it may", "went on"] {
        assert!(said.contains(&line), "{line}: {said:?}");
    }
    assert!(!said.contains(&"after"), "{said:?}");
}

#[test]
fn a_failure_stops_its_job_and_what_depends_on_it_but_not_the_others() {
    let dir = project("failure");
    let (report, lines) = go(
        &dir,
        r#"jobs:
  build:
    runner: linux
    steps:
      - run: echo compiling
      - run: echo broken >&2; exit 3
      - run: echo never
  deploy:
    runner: linux
    needs: [build]
    steps:
      - run: echo deploying
  docs:
    runner: linux
    steps:
      - run: echo docs
"#,
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Failed);
    assert_eq!(
        *status(&report, "build"),
        Status::Failed {
            step: 2,
            code: Some(3)
        }
    );
    assert_eq!(
        *status(&report, "deploy"),
        Status::Skipped("build did not pass".into())
    );
    assert_eq!(*status(&report, "docs"), Status::Passed);
    assert!(lines.contains(&("build".into(), "broken".into())));
    assert!(!lines.iter().any(|(_, t)| t == "never" || t == "deploying"));
}

#[test]
fn independent_jobs_run_at_the_same_time() {
    let dir = project("parallel");
    let started = Instant::now();
    let (report, _) = go(
        &dir,
        r#"jobs:
  a: { runner: linux, steps: [{ run: sleep 1 }] }
  b: { runner: linux, steps: [{ run: sleep 1 }] }
  c: { runner: linux, steps: [{ run: sleep 1 }] }
"#,
        |o| o.parallel = 3,
    );
    assert_eq!(report.outcome, Outcome::Passed);
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
}

/// What ended a step without an exit code is named.
#[test]
fn a_signal_and_a_folder_gone_are_said() {
    let dir = project("signal");
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = said.clone();
    let (report, _) = go(
        &dir,
        r#"jobs:
  signal:
    runner: linux
    steps:
      - run: kill -SEGV $$
  gone:
    runner: linux
    steps:
      - run: rm -rf -- "$PWD"
      - run: echo never
"#,
        |options| {
            options.on_event = Arc::new(move |event| {
                if let Event::Line { job, text, .. } = event {
                    sink.lock().unwrap().push(format!("{job}: {text}"));
                }
            });
        },
    );
    assert_eq!(
        status(&report, "signal"),
        &Status::Failed {
            step: 1,
            code: None
        }
    );
    assert!(matches!(
        status(&report, "gone"),
        Status::Failed { step: 2, .. }
    ));
    let said = said.lock().unwrap().join("\n");
    assert!(
        said.contains("signal: stopped by signal 11 (SIGSEGV)"),
        "{said}"
    );
    assert!(
        said.contains("gone: cannot start: ")
            && said.contains(" is not there any more: a step before removed it"),
        "{said}"
    );
}

#[test]
fn a_job_out_of_time_is_stopped() {
    let dir = project("timeout");
    let started = Instant::now();
    let (report, _) = go(
        &dir,
        "jobs:\n  slow:\n    runner: linux\n    timeout: 1s\n    steps:\n      - run: sleep 30\n",
        |_| {},
    );
    assert_eq!(*status(&report, "slow"), Status::TimedOut { step: 1 });
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_failed_job_runs_again_when_its_policy_allows_it() {
    let dir = project("retry");
    let counter = dir.join("attempts");
    let workflow = format!(
        r#"jobs:
  flaky:
    runner: linux
    retry:
      max: 2
      on: [failure]
    steps:
      - run: echo x >> {path}; test $(wc -l < {path}) -ge 2
"#,
        path = counter.display()
    );
    let (report, _) = go(&dir, &workflow, |_| {});
    let flaky = &report.jobs[0];
    assert_eq!(flaky.status, Status::Passed);
    assert_eq!(flaky.attempts, 2);
}

#[test]
fn simulated_and_unavailable_jobs_are_never_run() {
    let dir = project("simulated");
    let marker = dir.join("ran");
    let other = if cfg!(target_os = "macos") {
        "linux"
    } else {
        "macos"
    };
    let workflow = format!(
        r#"jobs:
  real:
    runner: linux
    steps:
      - run: 'true'
  mac:
    machine:
      os: macos
      execution: simulated
    steps:
      - run: touch {marker}
  elsewhere:
    machine:
      os: {other}
    steps:
      - run: touch {marker}
"#,
        marker = marker.display()
    );
    let (report, _) = go(&dir, &workflow, |o| o.os = "linux".into());
    assert_eq!(*status(&report, "mac"), Status::Simulated);
    assert!(matches!(status(&report, "elsewhere"), Status::Unavailable(_)) || other == "linux");
    assert!(!marker.exists(), "a simulated or unavailable job ran");
    // Without the unavailable job, the pipeline is hybrid, never simply passed.
    let (hybrid, _) = go(
        &dir,
        &format!(
            "jobs:\n  mac:\n    machine: {{ os: macos, execution: simulated }}\n    steps: [{{ run: touch {} }}]\n  real:\n    runner: linux\n    steps: [{{ run: 'true' }}]\n",
            marker.display()
        ),
        |o| o.os = "linux".into(),
    );
    assert_eq!(hybrid.outcome, Outcome::Hybrid);
    assert!(!marker.exists());
}

#[test]
fn a_manual_job_waits_for_its_approval() {
    let dir = project("manual");
    let workflow = "jobs:\n  tests:\n    runner: linux\n    steps: [{ run: 'true' }]\n  deploy:\n    runner: linux\n    manual: true\n    needs: [tests]\n    steps: [{ run: echo deployed }]\n";
    let (waiting, lines) = go(&dir, workflow, |_| {});
    assert_eq!(waiting.outcome, Outcome::Waiting);
    assert_eq!(*status(&waiting, "deploy"), Status::WaitingApproval);
    assert!(!lines.iter().any(|(_, t)| t == "deployed"));
    let (approved, lines) = go(&dir, workflow, |o| o.approve = vec!["deploy".into()]);
    assert_eq!(approved.outcome, Outcome::Passed);
    assert!(lines.contains(&("deploy".into(), "deployed".into())));
}

#[test]
fn artifacts_are_kept_with_their_sha256() {
    let dir = project("artifacts");
    let (report, _) = go(
        &dir,
        r#"jobs:
  release:
    runner: linux
    steps:
      - run: mkdir -p out/bin && printf hello > out/bin/app && printf notes > out/README
      - artifact:
          upload: out
          name: release-build
"#,
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Passed);
    let artifact = &report.jobs[0].artifacts[0];
    assert_eq!(artifact.files.len(), 2);
    let kept = dir.join(".runix/artifacts/1/release/release-build");
    assert_eq!(
        std::fs::read_to_string(kept.join("bin/app")).unwrap(),
        "hello"
    );
    let sums = std::fs::read_to_string(kept.join("SHA256SUMS")).unwrap();
    // sha256("hello")
    assert!(
        sums.contains("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824  bin/app"),
        "{sums}"
    );
}

/// Kept under another name, two of them could be one.
#[cfg(target_os = "linux")]
#[test]
fn a_file_whose_name_is_no_text_is_not_kept_under_another() {
    let dir = project("artifact-names");
    for (made, why) in [
        (r"od\377d", "is no text (UTF-8)"),
        (r"new\nline", "holds a control character"),
    ] {
        let said = Arc::new(Mutex::new(String::new()));
        let sink = said.clone();
        let workflow = format!(
            "jobs:\n  a:\n    runner: linux\n    steps:\n      - run: mkdir out && touch \"$(printf 'out/{made}')\"\n      - artifact: {{ upload: out, name: out }}\n"
        );
        let (report, _) = go(&dir, &workflow, |options| {
            options.on_event = Arc::new(move |event| {
                if let Event::Line { text, .. } = event {
                    sink.lock().unwrap().push_str(text);
                }
            });
        });
        assert!(matches!(
            status(&report, "a"),
            Status::Failed { step: 2, .. }
        ));
        let said = said.lock().unwrap().clone();
        assert!(
            said.contains(why) && said.contains("rename the file"),
            "{said}"
        );
    }
}

/// A `\` is a letter of a name here: two files are never one, nor one a folder.
#[cfg(target_os = "linux")]
#[test]
fn an_artifact_keeps_a_backslash_in_a_name() {
    let dir = project("artifact-backslash");
    let (report, _) = go(
        &dir,
        r#"jobs:
  a:
    runner: linux
    steps:
      - run: mkdir -p out/a && echo one > 'out/a\b' && echo two > out/a/b
      - artifact: { upload: out, name: out }
  b:
    needs: a
    runner: linux
    steps:
      - artifact: { download: out }
      - run: test one = "$(cat 'out/a\b')" && test two = "$(cat out/a/b)"
"#,
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Passed);
    let files = &report.jobs[0].artifacts[0].files;
    let mut names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["a/b", r"a\b"]);
}

#[test]
fn an_artifact_outside_the_working_directory_is_refused() {
    let dir = project("escape");
    let (report, _) = go(
        &dir,
        "jobs:\n  a:\n    runner: linux\n    steps:\n      - artifact: { upload: ../../etc, name: stolen }\n",
        |_| {},
    );
    assert_eq!(
        *status(&report, "a"),
        Status::Failed {
            step: 1,
            code: None
        }
    );
    assert!(!dir.join(".runix/artifacts/1/a/stolen").exists());
}

#[test]
fn matrix_values_reach_the_commands() {
    let dir = project("matrix");
    let (report, lines) = go(
        &dir,
        "jobs:\n  t:\n    matrix: { rust: [stable, beta] }\n    runner: linux\n    steps:\n      - run: echo \"${{ matrix.rust }} $RUNIX_MATRIX_RUST\"\n",
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Passed);
    assert!(
        lines.contains(&("t (stable)".into(), "stable stable".into())),
        "{lines:?}"
    );
    assert!(
        lines.contains(&("t (beta)".into(), "beta beta".into())),
        "{lines:?}"
    );
}

#[test]
fn every_run_is_recorded_and_a_retry_reuses_what_passed() {
    let dir = project("retry-run");
    let fixed = dir.join("fixed");
    let workflow = format!(
        "jobs:\n  build:\n    runner: linux\n    steps: [{{ run: echo built }}]\n  test:\n    runner: linux\n    needs: [build]\n    steps: [{{ run: test -f {} }}]\n  deploy:\n    runner: linux\n    needs: [test]\n    steps: [{{ run: echo deployed }}]\n",
        fixed.display()
    );
    let (first, _) = go(&dir, &workflow, |o| {
        o.source = Some("kept as it was".into());
        o.context = Context {
            branch: Some("main".into()),
            ..Context::default()
        };
    });
    assert_eq!(first.outcome, Outcome::Failed);
    // The record and the workflow of the run are kept.
    let loaded = runix_executor::load(&dir, first.run).unwrap();
    assert_eq!(loaded, first);
    assert_eq!(loaded.branch.as_deref(), Some("main"));
    assert_eq!(
        std::fs::read_to_string(first.dir.join(runix_executor::WORKFLOW_FILE)).unwrap(),
        "kept as it was"
    );

    std::fs::write(&fixed, "").unwrap();
    let (retry, lines) = go(&dir, &workflow, |o| o.retry = Some(first.clone()));
    assert_eq!(retry.outcome, Outcome::Passed);
    assert_eq!(retry.retry_of, Some(1));
    assert_eq!(*status(&retry, "build"), Status::Reused(1));
    assert_eq!(*status(&retry, "test"), Status::Passed);
    assert_eq!(*status(&retry, "deploy"), Status::Passed);
    // The job that had passed did not run again.
    assert!(!lines.iter().any(|(job, _)| job == "build"), "{lines:?}");

    // A retry of the retry still points to the run where the job really passed.
    let (again, _) = go(&dir, &workflow, |o| o.retry = Some(retry.clone()));
    assert_eq!(*status(&again, "build"), Status::Reused(1));
    assert_eq!(*status(&again, "test"), Status::Reused(2));
    let history = runix_executor::history(&dir);
    assert_eq!(history.iter().map(|r| r.run).collect::<Vec<_>>(), [3, 2, 1]);
}

/// What a machine is, as its agent would describe it.
fn profile(platform: &str, arch: &str, caps: &[&'static str]) -> runix_runner_agent::Profile {
    use runix_runner_agent::{Capability, Machine, Profile};
    Profile {
        tags: Vec::new(),
        most: Default::default(),
        machine: Machine {
            gpus: 0,
            name: "box".into(),
            platform: platform.into(),
            execution: "real".into(),
            architecture: arch.into(),
            os_version: platform.into(),
            cpus: 2,
            memory: 4 << 30,
            disk_free: 10 << 30,
        },
        capabilities: caps
            .iter()
            .map(|&name| Capability {
                name: name.to_owned(),
                available: true,
                detail: "test".into(),
            })
            .collect(),
        simulators: Vec::new(),
        pools: runix_runner_agent::pools(platform, |n| caps.contains(&n)),
    }
}

#[test]
fn the_scheduler_keeps_jobs_off_a_machine_that_cannot_run_them() {
    let dir = project("scheduler");
    let marker = dir.join("ran");
    let workflow = format!(
        r#"jobs:
  plain:
    runner: linux
    steps: [{{ run: echo plain }}]
  heavy:
    machine: {{ os: linux, pool: linux-heavy }}
    steps: [{{ run: touch {m} }}]
  arm:
    runner: {{ os: linux, arch: arm64 }}
    steps: [{{ run: touch {m} }}]
  boxed:
    runner: linux
    container: alpine:3
    steps: [{{ run: touch {m} }}]
"#,
        m = marker.display()
    );
    let (report, _) = go(&dir, &workflow, |o| {
        o.machine = Some(profile("linux", "x86_64", &["git"]));
    });
    assert_eq!(*status(&report, "plain"), Status::Passed);
    assert_eq!(
        *status(&report, "heavy"),
        Status::Unavailable(
            "box: not in pool linux-heavy (it needs a Linux machine with Docker)".into()
        )
    );
    assert_eq!(
        *status(&report, "arm"),
        Status::Unavailable("box: needs arm64, this machine is x86_64".into())
    );
    assert_eq!(
        *status(&report, "boxed"),
        Status::Unavailable("box: no Docker to run the container".into())
    );
    assert!(
        !marker.exists(),
        "a job ran on a machine that cannot run it"
    );
    assert_eq!(report.outcome, Outcome::Failed);
}

/// The lines RUNIX wrote in the log of a job of a run.
fn notes(report: &Report, job: &str) -> String {
    let log = report
        .jobs
        .iter()
        .find(|j| j.id == job)
        .unwrap()
        .log
        .clone()
        .unwrap();
    std::fs::read_to_string(log).unwrap()
}

#[test]
fn the_cache_reuses_a_result_and_says_why() {
    let dir = project("cache");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "one\n").unwrap();
    std::fs::write(dir.join("README.md"), "docs\n").unwrap();
    let os = std::env::consts::OS;
    let workflow = |command: &str| {
        format!(
            "jobs:\n  build:\n    runner: {os}\n    cache:\n      inputs: ['src/**']\n    steps:\n      - checkout\n      - run: {command}\n      - artifact: {{ upload: out.txt, name: out }}\n  plain:\n    runner: {os}\n    steps:\n      - run: echo always\n"
        )
    };
    let build = workflow("cat src/a.txt > out.txt && echo built");

    let (first, lines) = go(&dir, &build, |_| {});
    assert_eq!(status(&first, "build"), &Status::Passed);
    assert!(lines.contains(&("build".into(), "built".into())));
    let log = notes(&first, "build");
    assert!(
        log.contains("cache miss: no earlier result of this job on this machine"),
        "{log}"
    );
    assert!(log.contains("cache: result recorded"), "{log}");

    // Nothing it reads changed (README.md is not an input): reused, with its artifact.
    std::fs::write(dir.join("README.md"), "more docs\n").unwrap();
    let (second, lines) = go(&dir, &build, |_| {});
    assert_eq!(status(&second, "build"), &Status::Reused(first.run));
    assert_eq!(second.outcome, Outcome::Passed);
    assert!(!lines.contains(&("build".into(), "built".into())));
    let log = notes(&second, "build");
    assert!(
        log.contains(&format!(
            "cache hit: same steps, inputs unchanged since run #{}",
            first.run
        )),
        "{log}"
    );
    let artifact = &second
        .jobs
        .iter()
        .find(|j| j.id == "build")
        .unwrap()
        .artifacts[0];
    assert_eq!(
        std::fs::read_to_string(artifact.dir.join("out.txt")).unwrap(),
        "one\n"
    );
    // A job without `cache:` always runs.
    assert_eq!(status(&second, "plain"), &Status::Passed);

    // A step called otherwise does the same: reused.
    let named = build.replace("- run: cat", "- name: Build it\n        run: cat");
    assert_ne!(named, build);
    let (renamed, _) = go(&dir, &named, |_| {});
    assert_eq!(status(&renamed, "build"), &Status::Reused(first.run));

    // An input changed: it runs, and says which.
    std::fs::write(dir.join("src/a.txt"), "two\n").unwrap();
    let (third, _) = go(&dir, &build, |_| {});
    assert_eq!(status(&third, "build"), &Status::Passed);
    assert!(notes(&third, "build").contains("cache miss: src/a.txt changed"));

    // Its steps changed.
    let (fourth, _) = go(
        &dir,
        &workflow("cat src/a.txt > out.txt && echo rebuilt"),
        |_| {},
    );
    assert_eq!(status(&fourth, "build"), &Status::Passed);
    assert!(notes(&fourth, "build").contains("its steps changed since run"));

    // A failed run is not recorded: the next run does not reuse it.
    std::fs::write(dir.join("src/b.txt"), "new\n").unwrap();
    let failing = workflow("exit 1");
    let (fifth, _) = go(&dir, &failing, |_| {});
    assert!(matches!(status(&fifth, "build"), Status::Failed { .. }));
    let (sixth, _) = go(&dir, &failing, |_| {});
    assert!(matches!(status(&sixth, "build"), Status::Failed { .. }));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_invalid_cache_pattern_is_refused_when_the_workflow_is_read() {
    let error = parse("jobs:\n  a:\n    runner: linux\n    cache:\n      inputs: ['src/[']\n    steps:\n      - run: 'true'\n")
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("job `a`: cache: pattern `src/[`"),
        "{error}"
    );
}

#[test]
fn a_job_gets_only_the_secrets_it_names_masked_in_its_log() {
    let dir = project("secrets");
    let os = std::env::consts::OS;
    let workflow = format!(
        "jobs:\n  deploy:\n    runner: {os}\n    secrets: [DEPLOY_TOKEN]\n    steps:\n      - run: 'echo \"token=$DEPLOY_TOKEN\" && test \"$DEPLOY_TOKEN\" = \"tk-123456\" && test -z \"$OTHER_SECRET\"'\n      - run: printf \"ci:%s\" \"$DEPLOY_TOKEN\" | base64\n  other:\n    runner: {os}\n    secrets: [MISSING_ONE]\n    steps:\n      - run: echo never\n"
    );
    let (report, lines) = go(&dir, &workflow, |o| {
        o.secrets = vec![
            (
                "DEPLOY_TOKEN".into(),
                runix_secrets::Value("tk-123456".into()),
            ),
            (
                "OTHER_SECRET".into(),
                runix_secrets::Value("not-for-deploy".into()),
            ),
        ];
    });
    assert_eq!(status(&report, "deploy"), &Status::Passed);
    assert!(
        lines.contains(&("deploy".into(), "token=***".into())),
        "{lines:?}"
    );
    // As `curl --verbose` says the user and the password it sends.
    assert!(
        lines.contains(&("deploy".into(), "Y2k6***".into())),
        "{lines:?}"
    );
    assert!(!notes(&report, "deploy").contains("tk-123456"));
    assert_eq!(
        status(&report, "other"),
        &Status::Unavailable("secret MISSING_ONE is not available to this run".into())
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn jobs_allowed_to_fail_neither_fail_the_pipeline_nor_stop_what_follows() {
    let dir = project("allowed");
    let workflow = r#"jobs:
  test:
    runner: linux
    matrix:
      channel: [stable, nightly]
      include:
        - { channel: beta }
      allow_failures:
        - { channel: nightly }
    steps:
      - run: test "${{ matrix.channel }}" != nightly && echo "tested on ${{ matrix.channel }}"
  lint:
    runner: linux
    allow_failure: true
    steps:
      - run: exit 3
  report:
    runner: linux
    needs: [test, lint]
    steps:
      - run: echo reported
"#;
    let (report, lines) = go(&dir, workflow, |_| {});
    assert_eq!(report.outcome, Outcome::Passed, "{:#?}", report.jobs);
    assert_eq!(*status(&report, "test (stable)"), Status::Passed);
    assert_eq!(*status(&report, "test (beta)"), Status::Passed);
    assert!(matches!(
        status(&report, "test (nightly)"),
        Status::Failed { .. }
    ));
    assert_eq!(
        *status(&report, "lint"),
        Status::Failed {
            step: 1,
            code: Some(3)
        }
    );
    assert_eq!(*status(&report, "report"), Status::Passed);
    assert!(lines.contains(&("report".to_owned(), "reported".to_owned())));
    // A required job that fails still fails the pipeline.
    let (report, _) = go(
        &dir,
        &workflow.replace(
            "allow_failures:\n        - { channel: nightly }",
            "exclude:\n        - { channel: stable }",
        ),
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Failed);
    assert!(matches!(
        status(&report, "report"),
        Status::Skipped(why) if why == "test (nightly) did not pass"
    ));
}

#[test]
fn fast_finish_ends_the_pipeline_once_the_jobs_that_must_pass_are_done() {
    let dir = project("fast-finish");
    let workflow = r#"pipeline:
  fast_finish: true
  jobs:
    quick:
      runner: linux
      steps:
        - run: echo done quickly
    slow:
      runner: linux
      allow_failure: true
      steps:
        - run: sleep 30
        - run: echo never
    after:
      runner: linux
      allow_failure: true
      needs: [slow]
      steps:
        - run: echo never
"#;
    let started = Instant::now();
    let (report, lines) = go(&dir, workflow, |_| {});
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:#?}",
        report.jobs
    );
    assert_eq!(report.outcome, Outcome::Passed, "{:#?}", report.jobs);
    assert_eq!(*status(&report, "quick"), Status::Passed);
    for id in ["slow", "after"] {
        assert_eq!(
            *status(&report, id),
            Status::Cancelled(runix_executor::FAST_FINISH.to_owned()),
            "{id}"
        );
    }
    assert!(!lines.iter().any(|(_, text)| text == "never"), "{lines:?}");
    // Without it, the pipeline waits for every job.
    let started = Instant::now();
    let (report, _) = go(
        &dir,
        &workflow
            .replace("fast_finish: true", "fast_finish: false")
            .replace("sleep 30", "sleep 1"),
        |_| {},
    );
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(*status(&report, "after"), Status::Passed);
}

#[test]
fn the_variables_of_the_workflow_and_of_a_job_reach_its_steps() {
    let dir = project("variables");
    let os = std::env::consts::OS;
    let workflow = format!(
        r#"env:
  GREETING: hello
  LEVEL: info
  RETRIES: 3
jobs:
  test:
    runner: {os}
    matrix:
      channel: [stable, beta]
    env:
      LEVEL: debug
      CHANNEL: 'on ${{{{ matrix.channel }}}}'
    steps:
      - run: echo "$GREETING $LEVEL $RETRIES $CHANNEL"
  plain:
    runner: {os}
    steps:
      - run: echo "$GREETING $LEVEL ${{CHANNEL:-none}}"
"#
    );
    let (report, lines) = go(&dir, &workflow, |_| {});
    assert_eq!(report.outcome, Outcome::Passed, "{:#?}", report.jobs);
    for (job, line) in [
        ("test (stable)", "hello debug 3 on stable"),
        ("test (beta)", "hello debug 3 on beta"),
        ("plain", "hello info none"),
    ] {
        assert!(
            lines.contains(&(job.into(), line.into())),
            "{job}: {lines:?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wrong_variables_are_refused_when_the_workflow_is_read() {
    let error = parse(
        "env:\n  9LIVES: x\njobs:\n  a:\n    runner: linux\n    secrets: [TOKEN]\n    env:\n      RUNIX_JOB: x\n      PATH: /bin\n      TOKEN: x\n      ok_name: fine\n    steps:\n      - run: 'true'\n",
    )
    .unwrap_err()
    .to_string();
    for said in [
        "job `a`: variable `9LIVES`: a name of letters, digits and `_`, not starting with a digit",
        "job `a`: variable `RUNIX_JOB`: the names starting with RUNIX are those RUNIX gives",
        "job `a`: variable `PATH`: RUNIX sets it",
        "job `a`: `TOKEN` is both a variable and a secret",
    ] {
        assert!(error.contains(said), "{said}\n{error}");
    }
    assert!(!error.contains("ok_name"), "{error}");
    let error = parse(
        "env:\n  A: x\npipeline:\n  env:\n    B: y\n  jobs:\n    a:\n      runner: linux\n      steps:\n        - run: 'true'\n",
    )
    .unwrap_err()
    .to_string();
    assert!(
        error
            .contains("variables are declared twice: under `pipeline:` and at the top of the file"),
        "{error}"
    );
}

#[test]
fn a_cached_result_is_not_reused_once_a_variable_changed() {
    let dir = project("cache-variables");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "one\n").unwrap();
    let os = std::env::consts::OS;
    let workflow = |level: &str| {
        format!(
            "env:\n  LEVEL: {level}\njobs:\n  build:\n    runner: {os}\n    cache:\n      inputs: ['src/**']\n    steps:\n      - run: echo \"built at $LEVEL\"\n"
        )
    };
    let (first, _) = go(&dir, &workflow("info"), |_| {});
    assert_eq!(status(&first, "build"), &Status::Passed);
    let (second, _) = go(&dir, &workflow("info"), |_| {});
    assert_eq!(status(&second, "build"), &Status::Reused(first.run));
    // The same steps, another value: it runs again.
    let (third, lines) = go(&dir, &workflow("debug"), |_| {});
    assert_eq!(status(&third, "build"), &Status::Passed);
    assert!(lines.contains(&("build".into(), "built at debug".into())));
    assert!(
        notes(&third, "build").contains("its steps changed since run"),
        "{}",
        notes(&third, "build")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn what_the_steps_of_a_job_consume_is_measured() {
    let dir = project("usage");
    let os = std::env::consts::OS;
    let python = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    let hold = if python {
        "python3 -c 'b = bytearray(100_000_000); print(len(b))'"
    } else {
        "echo no python3"
    };
    let workflow = format!(
        "jobs:\n  heavy:\n    runner: {os}\n    steps:\n      - run: awk 'BEGIN {{ for (i = 0; i < 20000000; i++) x += i; print \"summed\" }}'\n      - run: \"{hold}\"\n      - run: head -c 3000000 /dev/zero > big.bin\n  skipped:\n    runner: {os}\n    if: branch == \"nowhere\"\n    steps:\n      - run: 'true'\n"
    );
    let (report, lines) = go(&dir, &workflow, |_| {});
    assert_eq!(report.outcome, Outcome::Passed, "{lines:?}");
    let heavy = report.jobs.iter().find(|j| j.id == "heavy").unwrap();
    let usage = heavy.usage.expect("measured");
    // Its loop took CPU time, its workspace holds what it wrote.
    assert!(usage.cpu_ms >= 20, "{usage:?}");
    assert_eq!(usage.disk, Some(3_000_000), "{usage:?}");
    assert!(usage.memory > 0, "{usage:?}");
    if python {
        // The 100 MB it held, not more than a few MB over.
        assert!(
            (100_000_000..160_000_000).contains(&usage.memory),
            "{usage:?}"
        );
    }
    // A job that did not run consumed nothing.
    let skipped = report.jobs.iter().find(|j| j.id == "skipped").unwrap();
    assert_eq!(skipped.usage, None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn steps_after_a_failure_run_as_their_when_says() {
    let dir = project("when");
    let (report, lines) = go(
        &dir,
        r#"jobs:
  passes:
    runner: linux
    steps:
      - run: echo "built, $RUNIX_JOB_STATUS"
      - run: echo never here
        when: failure
      - run: echo "cleaned, $RUNIX_JOB_STATUS"
        when: always
  fails:
    runner: linux
    steps:
      - run: echo "before, $RUNIX_JOB_STATUS"
      - run: exit 3
      - run: echo never after
      - run: echo "the logs, $RUNIX_JOB_STATUS"
        when: failure
      - run: exit 9
        when: always
      - run: echo "cleaned, $RUNIX_JOB_STATUS"
        when: always
  late:
    runner: linux
    timeout: 1s
    steps:
      - run: sleep 30
      - run: echo too late
        when: always
"#,
        |_| {},
    );
    let said = |job: &str| -> Vec<String> {
        lines
            .iter()
            .filter(|(j, _)| j == job)
            .map(|(_, t)| t.clone())
            .collect()
    };
    // Every step before it passed: `failure` is skipped, `always` runs.
    assert_eq!(*status(&report, "passes"), Status::Passed);
    assert_eq!(said("passes"), ["built, success", "cleaned, success"]);
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/passes.log")).unwrap();
    assert!(
        log.contains("step 2 skipped (when: failure): no step failed"),
        "{log}"
    );
    // After a failure: the steps `failure` and `always` run, the others not; the job
    // fails at its first failure, whatever fails after it.
    assert_eq!(
        *status(&report, "fails"),
        Status::Failed {
            step: 2,
            code: Some(3)
        }
    );
    assert_eq!(
        said("fails"),
        ["before, success", "the logs, failure", "cleaned, failure"]
    );
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/fails.log")).unwrap();
    for line in [
        "step 4 runs after the failure (when: failure)",
        "step 5 runs after the failure (when: always)",
        "step 6 runs after the failure (when: always)",
    ] {
        assert!(log.contains(line), "{line}\n{log}");
    }
    assert!(!log.contains("never after"), "{log}");
    // Out of time: nothing more runs.
    assert_eq!(*status(&report, "late"), Status::TimedOut { step: 1 });
    assert!(said("late").is_empty());
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/late.log")).unwrap();
    assert!(
        log.contains("step 2 not run (when: always): the job is out of time"),
        "{log}"
    );
}

#[test]
fn an_unknown_when_is_refused_when_the_workflow_is_read() {
    let error = parse("jobs:\n  a:\n    runner: linux\n    steps:\n      - run: 'true'\n        when: on_failure\n")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("step 1: when: `on_failure` is not success, failure, always"),
        "{error}"
    );
}

/// A job that made none of the folders it names keeps nothing: an archive of nothing
/// would be the cache of the next runs, for good with the same key.
#[test]
fn folders_that_are_not_there_are_not_a_cache() {
    let dir = project("folders-none");
    std::fs::write(dir.join("deps.lock"), "v1\n").unwrap();
    let run = |n: u32, script: &str| {
        let workflow = format!(
            "jobs:\n  build:\n    runner: linux\n    cache:\n      directories: [deps]\n      key: [deps.lock]\n    steps:\n      - checkout\n      - run: {script}\n"
        );
        let (report, _) = go(&dir, &workflow, |_| {});
        assert_eq!(*status(&report, "build"), Status::Passed);
        std::fs::read_to_string(dir.join(format!(".runix/runs/{n}/build.log"))).unwrap()
    };
    let first = run(1, "echo nothing");
    let said = "cache directories: not kept: nothing is there of what it names (deps)";
    assert!(first.contains(said), "{first}");
    let second = run(2, "mkdir deps && touch deps/one");
    assert!(second.contains("none kept yet for this job"), "{second}");
    assert!(second.contains("directories: deps kept (key "), "{second}");
    let third = run(3, "test -f deps/one");
    assert!(
        third.contains("directories: deps restored (key "),
        "{third}"
    );
}

#[test]
fn the_folders_of_a_job_are_kept_from_one_run_to_the_next() {
    let dir = project("folders");
    std::fs::write(dir.join("deps.lock"), "v1\n").unwrap();
    let workflow = r#"jobs:
  build:
    runner: linux
    cache:
      directories: [deps, out/bin]
      key: [deps.lock]
    steps:
      - checkout
      - run: if [ -f deps/fetched ]; then echo "deps from the cache, $(cat deps/fetched)"; else mkdir -p deps && cp deps.lock deps/fetched && echo "deps fetched"; fi
      - run: mkdir -p out/bin && echo built > out/bin/app && echo "at $(pwd)"
  broken:
    runner: linux
    cache:
      directories: [deps]
    steps:
      - run: if [ -d deps ]; then echo "deps restored"; fi; mkdir -p deps && touch deps/half && exit 1
"#;
    let log = |run: u32, job: &str| {
        std::fs::read_to_string(dir.join(format!(".runix/runs/{run}/{job}.log"))).unwrap()
    };
    let said = |lines: &[(String, String)], job: &str| -> Vec<String> {
        lines
            .iter()
            .filter(|(j, _)| j == job)
            .map(|(_, t)| t.clone())
            .collect()
    };
    // The first time: nothing to restore; kept once it passed, not when it failed.
    let (report, lines) = go(&dir, workflow, |_| {});
    assert_eq!(*status(&report, "build"), Status::Passed);
    let first = said(&lines, "build");
    assert_eq!(first[0], "deps fetched");
    // Always in the same place on this machine: what a tool built may name it.
    let at = first[1].clone();
    assert!(at.contains("-build-1"), "{at}");
    let first = log(1, "build");
    assert!(
        first.contains("cache directories: none kept yet for this job (key "),
        "{first}"
    );
    assert!(
        first.contains("cache directories: deps, out/bin kept (key "),
        "{first}"
    );
    let key = first
        .split("kept (key ")
        .nth(1)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(key.len(), 16, "{first}");
    assert!(
        !log(1, "broken").contains("kept (key"),
        "{}",
        log(1, "broken")
    );

    // The next run: the same key, restored; its steps still run (no result reused).
    let (report, lines) = go(&dir, workflow, |_| {});
    assert_eq!(*status(&report, "build"), Status::Passed);
    assert_eq!(
        said(&lines, "build"),
        ["deps from the cache, v1", at.as_str()]
    );
    let second = log(2, "build");
    assert!(
        second.contains(&format!(
            "cache directories: deps, out/bin restored (key {key}, "
        )),
        "{second}"
    );
    assert!(
        second.contains(&format!(
            "cache directories: key {key} already kept, unchanged"
        )),
        "{second}"
    );
    assert!(said(&lines, "broken").is_empty(), "{lines:?}");
    assert!(
        log(2, "broken").contains("cache directories: none kept yet for this job"),
        "{}",
        log(2, "broken")
    );

    // A key file changes: the newest archive is restored, and the log says why; the new
    // key is kept.
    std::fs::write(dir.join("deps.lock"), "v2\n").unwrap();
    let (report, lines) = go(&dir, workflow, |_| {});
    assert_eq!(*status(&report, "build"), Status::Passed);
    assert_eq!(
        said(&lines, "build"),
        ["deps from the cache, v1", at.as_str()]
    );
    let third = log(3, "build");
    assert!(
        third.contains(&format!(
            "deps, out/bin restored from the newest, of key {key} (changed since: deps.lock; "
        )),
        "{third}"
    );
    assert!(
        third.contains("cache directories: deps, out/bin kept (key "),
        "{third}"
    );
    assert!(!third.contains(&format!("kept (key {key}")), "{third}");
}

#[test]
fn folders_outside_the_workspace_are_refused_when_the_workflow_is_read() {
    let error = parse(
        "jobs:\n  a:\n    runner: linux\n    cache:\n      directories: [../up, /etc, ~/.cargo, target]\n      key: [../Cargo.lock]\n    steps:\n      - run: 'true'\n  b:\n    runner: linux\n    cache:\n      key: [Cargo.lock]\n    steps:\n      - run: 'true'\n  c:\n    runner: linux\n    container: rust:1\n    cache:\n      directories: [target]\n    steps:\n      - run: 'true'\n",
    )
    .unwrap_err()
    .to_string();
    for said in [
        "cache: directories: `../up` is not a folder of the workspace",
        "cache: directories: `/etc` is not a folder of the workspace",
        "cache: directories: `~/.cargo` is not a folder of the workspace",
        "cache: key: `../Cargo.lock` is not a file of the project",
        "job `b`: cache: key: names the content of `directories`, which are missing",
    ] {
        assert!(error.contains(said), "{said}\n{error}");
    }
    // In a container too, they are kept.
    assert!(!error.contains("job `c`"), "{error}");
    assert!(!error.contains("`target`"), "{error}");
}

/// A job that fails keeps only the artifacts that tell why: those `when: failure` or
/// `always`; one that passes, those `success` and `always`.
#[test]
fn a_failed_job_keeps_its_diagnostic_artifacts() {
    let dir = project("diagnostics");
    let (report, _) = go(
        &dir,
        r#"jobs:
  fails:
    runner: linux
    steps:
      - run: mkdir -p out logs && echo app > out/app && echo started > logs/run.log
      - artifact: { upload: out, name: app }
      - artifact: { upload: logs, name: early, when: always }
      - run: echo "it broke" >> logs/run.log && exit 4
      - artifact: { upload: out, name: never }
      - artifact: { upload: logs, name: diagnostics, when: failure }
      - artifact: { upload: missing, name: lost, when: failure }
      - run: echo still here
        when: always
  passes:
    runner: linux
    steps:
      - run: mkdir -p out && echo app > out/app
      - artifact: { upload: out, name: app }
      - artifact: { upload: out, name: diagnostics, when: failure }
      - artifact: { upload: out, name: both, when: always }
"#,
        |_| {},
    );
    let job = |id: &str| report.jobs.iter().find(|j| j.id == id).unwrap();
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/fails.log")).unwrap_or_default();
    // It fails at its own step, not at the artifact that could not be kept after it.
    assert_eq!(
        job("fails").status,
        Status::Failed {
            step: 4,
            code: Some(4)
        },
        "{log}"
    );
    let names: Vec<&str> = job("fails")
        .artifacts
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(names, ["early", "diagnostics"]);
    let diagnostics = &job("fails").artifacts[1];
    assert_eq!(
        std::fs::read_to_string(diagnostics.dir.join("run.log")).unwrap(),
        "started\nit broke\n"
    );
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/fails.log")).unwrap();
    for line in [
        "step 6 runs after the failure (when: failure)",
        "step 7 runs after the failure (when: failure)",
        "artifact failed:",
    ] {
        assert!(log.contains(line), "{line}\n{log}");
    }
    assert!(!log.contains("upload out as never"), "{log}");
    assert_eq!(job("passes").status, Status::Passed);
    let names: Vec<&str> = job("passes")
        .artifacts
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(names, ["app", "both"]);
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/passes.log")).unwrap();
    assert!(
        log.contains("step 3 skipped (when: failure): no step failed"),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The reports a `tests:` step reads, kept as an artifact when it says so: whether the
/// job passes or fails.
#[test]
fn the_test_reports_are_kept_as_an_artifact() {
    let dir = project("reports");
    let junit =
        r#"<testsuite name=\"unit\"><testcase classname=\"a\" name=\"works\"/></testsuite>"#;
    let (report, _) = go(
        &dir,
        &format!(
            r#"jobs:
  passes:
    runner: linux
    steps:
      - run: mkdir -p reports && echo "{junit}" > reports/unit.xml
      - tests: reports
        artifact: test-reports
  fails:
    runner: linux
    steps:
      - run: mkdir -p reports && echo "{junit}" > reports/unit.xml && exit 1
      - tests: reports/unit.xml
        artifact: test-reports
  plain:
    runner: linux
    steps:
      - run: mkdir -p reports && echo "{junit}" > reports/unit.xml
      - tests: reports
"#
        ),
        |_| {},
    );
    let job = |id: &str| report.jobs.iter().find(|j| j.id == id).unwrap();
    for id in ["passes", "fails"] {
        let kept = &job(id).artifacts;
        assert_eq!(kept.len(), 1, "{id}");
        assert_eq!(kept[0].name, "test-reports");
        assert_eq!(kept[0].files.len(), 1);
        let file = kept[0].dir.join(&kept[0].files[0].0);
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains(r#"name="works""#),
            "{id}"
        );
        assert_eq!(job(id).tests.len(), 1, "{id}");
    }
    assert_eq!(job("passes").status, Status::Passed);
    assert_eq!(job("passes").artifacts[0].files[0].0, "unit.xml");
    // Two jobs keep an artifact of the same name at the same time: each in its own
    // folder, never one in place of the other.
    assert_ne!(
        job("passes").artifacts[0].dir,
        job("fails").artifacts[0].dir
    );
    assert!(matches!(
        job("fails").status,
        Status::Failed { step: 1, .. }
    ));
    assert!(job("plain").artifacts.is_empty());
    let log = std::fs::read_to_string(dir.join(".runix/runs/1/fails.log")).unwrap();
    assert!(
        log.contains("tests: 1 report file kept as artifact test-reports"),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The report of `rythme test --format json` (that of Rythme 4.0.0, kept with the crate
/// that reads it), alone and in a folder that holds others, one of `rythme verify`, and JSON
/// files that are none.
#[test]
fn the_report_of_rythme_is_read_as_the_others() {
    let dir = project("rythme-report");
    let text = include_str!("../../runix-tests/tests/rythme-4.0.0.json");
    std::fs::create_dir_all(dir.join("reports")).unwrap();
    std::fs::write(dir.join("rythme.json"), text).unwrap();
    std::fs::write(dir.join("reports/rythme.json"), text).unwrap();
    let verified = include_str!("../../runix-tests/tests/rythme-5.2.0-verify.json");
    std::fs::write(dir.join("reports/verify.json"), verified).unwrap();
    std::fs::write(dir.join("reports/summary.json"), "{\"total\": 5}").unwrap();
    std::fs::write(dir.join("reports/bytes.json"), [0xff, 0xfe]).unwrap();
    std::fs::write(
        dir.join("reports/unit.xml"),
        r#"<testsuite name="unit"><testcase classname="a" name="works"/></testsuite>"#,
    )
    .unwrap();
    let (report, _) = go(
        &dir,
        r#"jobs:
  file:
    runner: linux
    steps:
      - checkout
      - run: exit 1
      - tests: rythme.json
  folder:
    runner: linux
    steps:
      - checkout
      - tests: reports
  other:
    runner: linux
    steps:
      - checkout
      - tests: reports/summary.json
"#,
        |_| {},
    );
    let job = |id: &str| report.jobs.iter().find(|j| j.id == id).unwrap();
    let log =
        |id: &str| std::fs::read_to_string(dir.join(format!(".runix/runs/1/{id}.log"))).unwrap();
    assert_eq!(job("file").tests.len(), 5);
    let file = log("file");
    for said in [
        "tests: 1 passed, 4 failed, 0 skipped",
        "failed: tests/numbers_test.ry::six (assertion failed: the values are different; got: 6, expected: 7 [E015 tests/numbers_test.ry:3:14])",
    ] {
        assert!(file.contains(said), "{file}");
    }
    // Read, and no command said that a test failed: the job does.
    let failed = Status::Failed {
        step: 2,
        code: None,
    };
    assert_eq!(job("folder").status, failed, "{}", log("folder"));
    assert_eq!(job("folder").tests.len(), 6 + 14);
    let folder = log("folder");
    for said in [
        "tests: 9 passed, 7 failed, 4 skipped",
        "failed: src/numbers.ry::ensures result > 0 (false with less(0) [src/numbers.ry:8:11])",
    ] {
        assert!(folder.contains(said), "{folder}");
    }
    // Named itself, a file that is no report is an error.
    let other = log("other");
    assert!(
        other.contains(
            "summary.json: not a report of `rythme test` or `rythme verify` (`--format json`): "
        ),
        "{other}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_links_of_a_repository_are_used_as_they_are() {
    // A part of a repository, with links: to a folder of its own, to nothing, to a file
    // of the rest of the repository.
    let root = project("links");
    let dir = root.join("app");
    std::fs::create_dir_all(dir.join("assets/v2")).unwrap();
    std::fs::create_dir_all(dir.join("packaging")).unwrap();
    std::fs::write(root.join("common.mk"), "shared\n").unwrap();
    std::fs::write(dir.join("LICENSE"), "free\n").unwrap();
    std::fs::write(dir.join("assets/v2/style"), "blue\n").unwrap();
    for (to, name) in [
        ("../common.mk", "common.mk"),
        ("v2", "assets/latest"),
        ("nowhere", "dangling"),
        ("../LICENSE", "packaging/LICENSE"),
    ] {
        std::os::unix::fs::symlink(to, dir.join(name)).unwrap();
    }
    for args in [&["init", "--quiet"][..], &["add", "."]] {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .status();
        assert!(done.unwrap().success());
    }
    let workflow = r#"jobs:
  build:
    runner: linux
    cache:
      directories: [assets/latest]
    steps:
      - checkout
      - run: cat common.mk assets/latest/style packaging/LICENSE
      - artifact: { upload: packaging, name: package }
  reused:
    runner: linux
    cache: true
    steps:
      - checkout
"#;
    for run in 1..=2 {
        let (report, lines) = go(&dir, workflow, |_| {});
        assert_eq!(report.outcome, Outcome::Passed, "run {run}: {lines:?}");
        let said: Vec<_> = lines.iter().map(|(_, text)| text.as_str()).collect();
        assert_eq!(said, ["shared", "blue", "free"]);
        let build = report.jobs.iter().find(|j| j.id == "build").unwrap();
        let files: Vec<_> = build.artifacts[0].files.iter().map(|f| &f.0).collect();
        assert_eq!(files, ["LICENSE"]);
        let reused = notes(&report, "reused");
        assert_eq!(
            reused.contains("cache hit"),
            run == 2,
            "run {run}: {reused}"
        );
    }
}

/// `sarif:` reads what an analysis found, after a failure too; `fail_on` fails the job on
/// what is that serious, and a report that cannot be read always does.
#[test]
fn the_findings_of_an_analysis_are_read_and_may_fail_the_job() {
    let dir = project("sarif");
    let report = |level: &str| {
        format!(
            r#"{{"version":"2.1.0","runs":[{{"tool":{{"driver":{{"name":"Lint"}}}},"results":[{{"ruleId":"r","level":"{level}","message":{{"text":"holds hush-hush"}},"locations":[{{"physicalLocation":{{"artifactLocation":{{"uri":"a.sh"}},"region":{{"startLine":2}}}}}}]}}]}}]}}"#
        )
    };
    std::fs::write(dir.join("high.sarif"), report("error")).unwrap();
    std::fs::write(dir.join("low.sarif"), report("note")).unwrap();
    std::fs::write(dir.join("bad.sarif"), "{}").unwrap();
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = said.clone();
    let (report, _) = go(
        &dir,
        r#"jobs:
  told: { runner: linux, secrets: [WORD], steps: [checkout, { sarif: high.sarif }, { sarif: low.sarif, fail_on: medium }] }
  refused: { runner: linux, steps: [checkout, { sarif: high.sarif, fail_on: high }, { run: echo not this }] }
  failed: { runner: linux, steps: [checkout, { run: exit 3 }, { sarif: low.sarif, fail_on: low }] }
  unread: { runner: linux, steps: [checkout, { sarif: bad.sarif }] }
  absent: { runner: linux, steps: [checkout, { sarif: none.sarif }] }
"#,
        |options| {
            options.secrets = vec![(
                "WORD".to_owned(),
                runix_secrets::Value("hush-hush".to_owned()),
            )];
            options.on_event = Arc::new(move |event| {
                if let Event::Line { job, text, .. } = event {
                    sink.lock().unwrap().push(format!("{job}: {text}"));
                }
            });
        },
    );
    let said = said.lock().unwrap().join("\n");
    assert_eq!(status(&report, "told"), &Status::Passed, "{said}");
    for (job, step, code) in [
        ("refused", 2, None),
        ("failed", 2, Some(3)),
        ("unread", 2, None),
        ("absent", 2, None),
    ] {
        assert_eq!(
            status(&report, job),
            &Status::Failed { step, code },
            "{said}"
        );
    }
    let found = |id: &str| {
        let job = report.jobs.iter().find(|j| j.id == id).unwrap();
        job.findings.clone()
    };
    let told = found("told").unwrap();
    assert_eq!(told.summary(), "2 findings: 1 high, 1 low");
    assert_eq!(told.list[0].place().as_deref(), Some("a.sh:2"));
    // The value of a secret is no more in it than in the log.
    let log = said.lines().filter(|l| l.starts_with("told: "));
    assert!(!format!("{told:?}{:?}", log.collect::<Vec<_>>()).contains("hush"));
    assert_eq!(told.list[0].message, "holds ***");
    assert_eq!(found("failed").unwrap().total(), 1);
    assert_eq!(found("unread"), None);
    for line in [
        "told: sarif: 1 finding: 1 high",
        "told: high: a.sh:2: holds *** (Lint, r)",
        "refused: sarif: 1 at or above high: the job fails (fail_on)",
        "unread: sarif: SARIF: not a report of version 2",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    assert!(!said.contains("refused: not this"), "{said}");
}

/// `mutants:` reads what the tests let through, after a failure too; `at_least` fails the job
/// when too few are noticed, and a report that cannot be read always does.
#[test]
fn the_mutants_no_test_noticed_are_read_and_may_fail_the_job() {
    let dir = project("mutants");
    let mutant = |summary: &str| {
        format!(
            r#"{{"summary":"{summary}","scenario":{{"Mutant":{{"file":"src/a.rs","name":"src/a.rs:4:2: replace hush-hush with 0","span":{{"start":{{"line":4}}}}}}}}}}"#
        )
    };
    let half = format!(
        r#"{{"outcomes":[{},{}]}}"#,
        mutant("CaughtMutant"),
        mutant("MissedMutant")
    );
    std::fs::write(dir.join("half.json"), half).unwrap();
    std::fs::write(dir.join("none.json"), r#"{"outcomes":[]}"#).unwrap();
    std::fs::write(dir.join("bad.json"), "{}").unwrap();
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = said.clone();
    let (report, _) = go(
        &dir,
        r#"jobs:
  told: { runner: linux, secrets: [WORD], steps: [checkout, { mutants: half.json, at_least: 50 }, { mutants: half.json }] }
  refused: { runner: linux, steps: [checkout, { mutants: half.json, at_least: 51 }, { run: echo not this }] }
  failed: { runner: linux, steps: [checkout, { run: exit 3 }, { mutants: half.json, at_least: 100 }] }
  none: { runner: linux, steps: [checkout, { mutants: none.json, at_least: 100 }] }
  unread: { runner: linux, steps: [checkout, { mutants: bad.json }] }
  absent: { runner: linux, steps: [checkout, { mutants: absent.json }] }
"#,
        |options| {
            options.secrets = vec![(
                "WORD".to_owned(),
                runix_secrets::Value("hush-hush".to_owned()),
            )];
            options.on_event = Arc::new(move |event| {
                if let Event::Line { job, text, .. } = event {
                    sink.lock().unwrap().push(format!("{job}: {text}"));
                }
            });
        },
    );
    let said = said.lock().unwrap().join("\n");
    assert_eq!(status(&report, "told"), &Status::Passed, "{said}");
    assert_eq!(status(&report, "none"), &Status::Passed, "{said}");
    for (job, step, code) in [
        ("refused", 2, None),
        ("failed", 2, Some(3)),
        ("unread", 2, None),
        ("absent", 2, None),
    ] {
        assert_eq!(
            status(&report, job),
            &Status::Failed { step, code },
            "{said}"
        );
    }
    let of = |id: &str| {
        let job = report.jobs.iter().find(|j| j.id == id).unwrap();
        job.mutants.clone()
    };
    let told = of("told").unwrap();
    assert_eq!((told.killed, told.survived), (2, 2));
    assert_eq!(told.list[0].place(), "src/a.rs:4");
    assert_eq!(told.list[0].change, "replace *** with 0");
    assert_eq!(of("failed").unwrap().survived, 1);
    assert_eq!(of("unread"), None);
    for line in [
        "told: mutants: 1 of 2 mutants noticed by the tests (50.0 %), 1 not",
        "told: not noticed: src/a.rs:4: replace *** with 0",
        "refused: mutants: fewer than 51 % noticed: the job fails (at_least)",
        "none: mutants: no mutant",
        "unread: mutants: not a report of cargo-mutants, of Stryker or of PIT",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    assert!(!said.contains("refused: not this"), "{said}");
}

/// `coverage:` reads the lines that ran, and fails the job when they are fewer than its
/// `at_least`: exactly that many are enough.
#[test]
fn a_job_that_covers_too_few_lines_fails() {
    let dir = project("coverage-least");
    let half = "SF:src/a.rs\nDA:1,1\nDA:2,0\nend_of_record\n";
    std::fs::write(dir.join("half.info"), half).unwrap();
    std::fs::write(dir.join("empty.out"), "mode: set\n").unwrap();
    let (report, _) = go(
        &dir,
        r#"jobs:
  enough: { runner: linux, steps: [checkout, { coverage: half.info, at_least: 50 }] }
  few: { runner: linux, steps: [checkout, { coverage: half.info, at_least: 51 }, { run: exit 9 }] }
  nothing: { runner: linux, steps: [checkout, { coverage: empty.out, at_least: 100 }] }
"#,
        |_| {},
    );
    assert_eq!(status(&report, "enough"), &Status::Passed);
    assert_eq!(status(&report, "nothing"), &Status::Passed);
    let few = Status::Failed {
        step: 2,
        code: None,
    };
    assert_eq!(status(&report, "few"), &few);
    let job = report.jobs.iter().find(|j| j.id == "few").unwrap();
    assert_eq!(job.coverage.as_ref().unwrap().covered, 1);
}

/// Whatever a tool names them by, the files are those of the project: JaCoCo by their
/// package, `go test` by their module; unless two of them may be it.
#[test]
fn the_files_of_a_coverage_are_those_of_the_project() {
    let dir = project("coverage-places");
    let write = |path: &str, text: &str| {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("core/src/main/java/acme/Cart.java", "class Cart {}\n");
    write("a/src/main/java/acme/Same.java", "");
    write("b/src/main/java/acme/Same.java", "");
    write("node_modules/x/acme/Cart.java", "");
    write("go.mod", "module example.org/shop // the shop\n");
    write("cart.go", "package shop\n");
    write("tools/go.mod", "module example.org/shop/tools\n");
    write("tools/cart.go", "package tools\n");
    write(
        "jacoco.xml",
        "<report name=\"a\"><package name=\"acme\"><sourcefile name=\"Cart.java\"><line nr=\"1\" mi=\"0\" ci=\"3\"/></sourcefile><sourcefile name=\"Same.java\"><line nr=\"1\" mi=\"0\" ci=\"3\"/></sourcefile></package></report>",
    );
    write(
        "cover.out",
        "mode: set\nexample.org/shop/cart.go:1.1,1.9 1 1\nexample.org/shop/tools/cart.go:1.1,1.9 1 0\n",
    );
    let (report, _) = go(
        &dir,
        r#"jobs:
  all: { runner: linux, steps: [checkout, { coverage: jacoco.xml }, { coverage: cover.out }] }
"#,
        |_| {},
    );
    let coverage = report.jobs[0].coverage.as_ref().unwrap();
    let mut files: Vec<&str> = coverage.files.iter().map(|f| f.0.as_str()).collect();
    files.sort();
    assert_eq!(
        files,
        [
            "acme/Same.java",
            "cart.go",
            "core/src/main/java/acme/Cart.java",
            "tools/cart.go"
        ]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// `measures:` reads what a job measured, after a failure too. A local run has nothing to
/// compare it with: `worse_by` then fails nothing.
#[test]
fn what_a_job_measured_is_read() {
    let dir = project("measures");
    std::fs::write(
        dir.join("own.json"),
        r#"[{"name":"start of hush-hush","value":1.5,"unit":"ms"},{"name":"binary","value":4096,"unit":"B"}]"#,
    )
    .unwrap();
    std::fs::write(dir.join("bad.json"), "{}").unwrap();
    let said = Arc::new(Mutex::new(Vec::new()));
    let sink = said.clone();
    let (report, _) = go(
        &dir,
        r#"jobs:
  told: { runner: linux, secrets: [WORD], steps: [checkout, { measures: own.json, worse_by: 10 }] }
  bench: { runner: linux, steps: [{ run: "echo 'test sum ... bench:   1,200 ns/iter (+/- 3)' > b.txt" }, { measures: b.txt }] }
  failed: { runner: linux, steps: [checkout, { run: exit 3 }, { measures: own.json }] }
  unread: { runner: linux, steps: [checkout, { measures: bad.json }] }
"#,
        |options| {
            options.secrets = vec![(
                "WORD".to_owned(),
                runix_secrets::Value("hush-hush".to_owned()),
            )];
            options.on_event = Arc::new(move |event| {
                if let Event::Line { job, text, .. } = event {
                    sink.lock().unwrap().push(format!("{job}: {text}"));
                }
            });
        },
    );
    let said = said.lock().unwrap().join("\n");
    assert_eq!(status(&report, "told"), &Status::Passed, "{said}");
    assert_eq!(status(&report, "bench"), &Status::Passed, "{said}");
    for (job, code) in [("failed", Some(3)), ("unread", None)] {
        assert_eq!(
            status(&report, job),
            &Status::Failed { step: 2, code },
            "{said}"
        );
    }
    let of = |id: &str| {
        let job = report.jobs.iter().find(|j| j.id == id).unwrap();
        job.measures.clone()
    };
    let told = of("told").unwrap();
    assert_eq!(told.list[1].name, "start of ***");
    assert_eq!(told.list[1].value, 1_500_000.0);
    assert_eq!(of("failed").unwrap().list.len(), 2);
    assert_eq!(of("unread"), None);
    for line in [
        "told: measures: 2 measures",
        "told: binary: 4096 B",
        "told: start of ***: 1.50 ms",
        "told: measures: nothing to compare them with yet (worse_by)",
        "bench: sum: 1.20 µs",
        "unread: measures: not a report of cargo bench",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
}

/// A script knows better than its workflow what it made: it has it kept, even when it fails.
#[cfg(unix)]
#[test]
fn a_step_has_its_own_files_kept_as_artifacts() {
    let dir = project("uploads");
    let os = std::env::consts::OS;
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  build:
    runner: {os}
    steps:
      - run: |
          mkdir out && echo 1 > out/app
          echo "app-1.2=out" >> "$RUNIX_ARTIFACTS"
          echo "notes=out/app" >> "$RUNIX_ARTIFACTS"
      - run: test ! -e "$RUNIX_ARTIFACTS" && echo 2 > out/app
      - artifact: {{ upload: out, name: app-1.2 }}
  broken:
    runner: {os}
    steps:
      - run: |
          echo why > trace
          echo "trace=trace" >> "$RUNIX_ARTIFACTS"
          exit 3
  outside:
    runner: {os}
    steps:
      - run: echo "all=../.." >> "$RUNIX_ARTIFACTS"
      - run: echo unreached
  missing:
    runner: {os}
    steps:
      - run: echo "gone=nowhere" >> "$RUNIX_ARTIFACTS"
"#
        ),
        |_| {},
    );
    let job = |id: &str| report.jobs.iter().find(|j| j.id == id).unwrap();
    let kept = |id: &str| -> Vec<(String, String)> {
        let of = job(id).artifacts.iter();
        of.map(|a| {
            let file = a.dir.join(&a.files[0].0);
            (a.name.clone(), std::fs::read_to_string(file).unwrap())
        })
        .collect()
    };
    let pair = |n: &str, c: &str| (n.to_owned(), c.to_owned());
    // The last one of a name is the one kept.
    assert_eq!(
        kept("build"),
        [pair("notes", "1\n"), pair("app-1.2", "2\n")],
        "{lines:?}"
    );
    assert_eq!(job("build").status, Status::Passed);
    assert_eq!(
        job("broken").status,
        Status::Failed {
            step: 1,
            code: Some(3)
        }
    );
    assert_eq!(kept("broken"), [pair("trace", "why\n")]);
    for id in ["outside", "missing"] {
        assert_eq!(
            job(id).status,
            Status::Failed {
                step: 1,
                code: None
            },
            "{id}: {lines:?}"
        );
        assert!(job(id).artifacts.is_empty());
    }
}

/// Each step is a process of its own: what it writes in `$RUNIX_ENV` is given to those
/// after it, of the same job, whether it passed or not.
#[test]
fn a_step_gives_variables_to_those_after_it() {
    let dir = project("handed");
    let os = std::env::consts::OS;
    let (report, lines) = go(
        &dir,
        &format!(
            r#"jobs:
  build:
    runner: {os}
    env: {{ LEVEL: low }}
    steps:
      - run: |
          mkdir bin
          printf '#!/bin/sh\necho "ours $VERSION $LEVEL"\n' > bin/ours
          chmod +x bin/ours
          echo "VERSION=1.2.3" >> "$RUNIX_ENV"
          echo "PATH=$PWD/bin:$PATH" >> "$RUNIX_ENV"
          export LOST=1
      - run: ours && echo "lost [$LOST]" && test ! -e "$RUNIX_ENV"
      - run: |
          echo "LEVEL=high" >> "$RUNIX_ENV"
          exit 3
      - run: ours
        when: always
  other:
    runner: {os}
    depends_on: [build]
    allow_failure: true
    steps:
      - run: echo unreached
  wrong:
    runner: {os}
    steps:
      - run: echo "a password" >> "$RUNIX_ENV"
      - run: echo unreached
"#
        ),
        |_| {},
    );
    let of = |job: &str| -> Vec<&str> {
        let of = lines.iter().filter(|(j, _)| j == job);
        of.map(|(_, l)| l.as_str()).collect()
    };
    assert_eq!(
        of("build"),
        ["ours 1.2.3 low", "lost []", "ours 1.2.3 high"],
        "{lines:#?}"
    );
    assert_eq!(
        status(&report, "build"),
        &Status::Failed {
            step: 3,
            code: Some(3)
        }
    );
    let log = notes(&report, "build");
    assert!(log.contains("for the next steps: VERSION, PATH"), "{log}");
    assert!(log.contains("for the next steps: LEVEL"), "{log}");
    // What cannot be read fails the step that wrote it, and is not said again.
    assert_eq!(
        status(&report, "wrong"),
        &Status::Failed {
            step: 1,
            code: None
        }
    );
    let log = notes(&report, "wrong");
    assert!(
        log.contains("$RUNIX_ENV: line 1 is not NAME=VALUE"),
        "{log}"
    );
    assert!(!lines.iter().any(|(_, l)| l == "unreached"), "{lines:#?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// `build` keeps a program and a text in `out`; what the other jobs do.
fn chain(build: &str, rest: &str) -> String {
    format!(
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: {build}\n      - artifact: {{ upload: out, name: app }}\n{rest}"
    )
}

const BUILD: &str = "mkdir -p out/bin && printf '#!/bin/sh\\necho it runs\\n' > out/bin/app && chmod +x out/bin/app && echo one > out/text";

#[cfg(unix)]
#[test]
fn a_job_works_on_what_an_earlier_one_built() {
    let dir = project("downloads");
    let workflow = chain(
        BUILD,
        "  test:\n    runner: linux\n    depends_on: [build]\n    steps:\n      - artifact: { download: app }\n      - run: app/bin/app && cat app/text\n  deploy:\n    runner: linux\n    depends_on: [test]\n    steps:\n      - run: mkdir -p bin && echo old > text && echo mine > bin/other\n      - artifact: { download: app, from: build, to: . }\n      - run: bin/app && cat text bin/other\n",
    );
    let (report, lines) = go(&dir, &workflow, |_| {});
    let of = |id: &str| -> Vec<&str> {
        let mine = lines.iter().filter(|(job, _)| job == id);
        mine.map(|(_, line)| line.as_str()).collect()
    };
    assert_eq!(report.outcome, Outcome::Passed, "{lines:?}");
    assert_eq!(of("test"), ["it runs", "one"]);
    // Among what is there: only the files of the same name are replaced.
    assert_eq!(of("deploy"), ["it runs", "one", "mine"]);
    let log = notes(&report, "test");
    assert!(log.contains("$ artifact download app into app"), "{log}");
    assert!(
        log.contains("2 files of job build, 27 bytes, in app/"),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn what_is_downloaded_is_what_was_kept_or_the_job_fails() {
    let dir = project("downloads-refused");
    let elsewhere = project("downloads-elsewhere");
    let kept = dir.join(".runix/artifacts/1/build/app/text");
    let after = |steps: &str| {
        format!(
            "  meddle:\n    runner: linux\n    depends_on: [build]\n    steps:\n      - run: 'true'\n{steps}      - run: echo went on\n"
        )
    };
    // The files of an earlier job, changed since.
    let changed = chain(
        BUILD,
        &after(&format!(
            "      - run: echo two > {}\n      - artifact: {{ download: app }}\n",
            kept.display()
        )),
    );
    let (report, lines) = go(&dir, &changed, |_| {});
    assert!(matches!(
        status(&report, "meddle"),
        Status::Failed { step: 3, .. }
    ));
    let log = notes(&report, "meddle");
    assert!(
        log.contains("artifact failed: text is not what job build kept (SHA-256 "),
        "{log}"
    );
    assert!(!lines.iter().any(|(_, l)| l == "went on"), "{lines:?}");

    // Through a link to a folder out of the workspace: nothing is written there.
    let link = chain(
        BUILD,
        &after(&format!(
            "      - run: ln -s {} app\n      - artifact: {{ download: app }}\n",
            elsewhere.display()
        )),
    );
    let (report, _) = go(&dir, &link, |_| {});
    let log = notes(&report, "meddle");
    assert!(log.contains("is a link in the workspace"), "{log}");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);

    // A job allowed to fail, that failed before it kept anything.
    let none = chain("exit 3", &after("      - artifact: { download: app }\n")).replacen(
        "    steps:",
        "    allow_failure: true\n    steps:",
        1,
    );
    let (report, _) = go(&dir, &none, |_| {});
    let log = notes(&report, "meddle");
    assert!(
        log.contains("artifact failed: job build kept no artifact `app`"),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(elsewhere);
}

#[cfg(unix)]
#[test]
fn a_retry_and_the_cache_know_what_a_job_downloads() {
    let dir = project("downloads-again");
    let (fixed, text) = (dir.join("fixed"), dir.join("text"));
    std::fs::write(&text, "one\n").unwrap();
    let workflow = chain(
        &format!("mkdir out && cp {} out/text", text.display()),
        &format!(
            "  test:\n    runner: linux\n    depends_on: [build]\n    cache: {{ inputs: ['src/**'] }}\n    steps:\n      - artifact: {{ download: app }}\n      - run: test -f {} && cat app/text\n",
            fixed.display()
        ),
    );
    let (first, _) = go(&dir, &workflow, |_| {});
    assert_eq!(first.outcome, Outcome::Failed);
    std::fs::write(&fixed, "").unwrap();
    // The job that passed does not run again: what it kept is still given.
    let (retry, lines) = go(&dir, &workflow, |o| o.retry = Some(first.clone()));
    assert_eq!(*status(&retry, "build"), Status::Reused(1));
    assert_eq!(*status(&retry, "test"), Status::Passed);
    assert_eq!(lines, [("test".into(), "one".into())]);
    // Nor again after that.
    std::fs::remove_file(&fixed).unwrap();
    let mut failed = retry.clone();
    failed.jobs[1].status = Status::Failed {
        step: 2,
        code: Some(1),
    };
    std::fs::write(&fixed, "").unwrap();
    let (again, _) = go(&dir, &workflow, |o| o.retry = Some(failed));
    assert_eq!(*status(&again, "build"), Status::Reused(1));
    // The same files: its result is reused.
    assert_eq!(*status(&again, "test"), Status::Reused(2));

    // Built again, the same: reused. Built again, another: it runs, and says why.
    let (same, _) = go(&dir, &workflow, |_| {});
    assert_eq!(*status(&same, "test"), Status::Reused(2));
    std::fs::write(&text, "two\n").unwrap();
    let (other, lines) = go(&dir, &workflow, |_| {});
    assert_eq!(*status(&other, "test"), Status::Passed);
    assert_eq!(lines, [("test".into(), "two".into())]);
    let log = notes(&other, "test");
    assert!(
        log.contains("cache miss: artifact app of build: text changed"),
        "{log}"
    );
    // Without running: it cannot be known.
    let plan = plan(&parse(&workflow).unwrap(), &Context::default());
    let said = runix_executor::cache_verdict(&plan.jobs[1], &dir).unwrap();
    assert_eq!(
        said.unwrap_err(),
        "it works on the artifact app of job build: known once that job ran"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// What a job gives to those after it (`outputs:`): out of what its steps wrote, the last
/// one too, all of it or it fails, never a secret; the same when its result is reused.
#[test]
fn a_job_gives_variables_to_the_jobs_after_it() {
    let dir = project("outputs");
    std::fs::write(dir.join("number"), "1\n").unwrap();
    let os = std::env::consts::OS;
    let workflow = format!(
        r#"env: {{ VERSION: none }}
jobs:
  version:
    runner: {os}
    cache: {{ inputs: [number] }}
    outputs: [VERSION, NOTES]
    steps:
      - checkout
      - run: |
          echo "VERSION=1.$(cat number)" >> "$RUNIX_ENV"
          echo "MINE=1" >> "$RUNIX_ENV"
      - run: printf 'NOTES<<END\nit is "new"\n$HOME\nEND\n' >> "$RUNIX_ENV"
  build:
    runner: {os}
    depends_on: version
    cache: {{ inputs: [none] }}
    steps:
      - run: echo "$VERSION [$MINE]"
  ship:
    runner: {os}
    depends_on: build
    steps:
      - run: echo "$VERSION $NOTES"
  apart:
    runner: {os}
    steps:
      - run: echo "$VERSION"
"#
    );
    let of = |lines: &[(String, String)], job: &str| -> Vec<String> {
        let of = lines.iter().filter(|(j, _)| j == job);
        of.map(|(_, l)| l.clone()).collect()
    };
    let (first, lines) = go(&dir, &workflow, |_| {});
    assert_eq!(first.outcome, Outcome::Passed, "{lines:#?}");
    assert_eq!(of(&lines, "build"), ["1.1 []"]);
    assert_eq!(of(&lines, "ship"), ["1.1 it is \"new\"", "$HOME"]);
    assert_eq!(of(&lines, "apart"), ["none"]);
    let log = notes(&first, "version");
    assert!(
        log.contains("for the jobs after this one: VERSION, NOTES"),
        "{log}"
    );
    let log = notes(&first, "ship");
    assert!(log.contains("given: VERSION, from version"), "{log}");

    // Reused, it gives what it gave; what is given is a part of what the next one reads.
    let (second, lines) = go(&dir, &workflow, |_| {});
    assert_eq!(status(&second, "version"), &Status::Reused(first.run));
    assert_eq!(status(&second, "build"), &Status::Reused(first.run));
    assert_eq!(of(&lines, "ship"), ["1.1 it is \"new\"", "$HOME"]);
    std::fs::write(dir.join("number"), "2\n").unwrap();
    let (_, lines) = go(&dir, &workflow, |_| {});
    assert_eq!(of(&lines, "build"), ["1.2 []"]);
    assert_eq!(of(&lines, "ship"), ["1.2 it is \"new\"", "$HOME"]);

    // Nothing is given that is not there, nor a secret.
    let with_token = |o: &mut Options| {
        o.secrets = vec![("TOKEN".into(), runix_secrets::Value("hunter2secret".into()))];
    };
    for (line, why) in [
        ("true", "outputs: no step wrote KEY in $RUNIX_ENV"),
        (
            "echo \"KEY=a-$TOKEN\" >> \"$RUNIX_ENV\"",
            "`KEY` holds a secret, and the job gives it to others",
        ),
        (
            "echo \"KEY=$(head -c 65530 /dev/zero | tr '\\0' x)\" >> \"$RUNIX_ENV\" && echo \"MORE=xxxx\" >> \"$RUNIX_ENV\"",
            "it holds more than 64 KB",
        ),
    ] {
        let line = serde_json::to_string(line).unwrap();
        let text = format!(
            "jobs:\n  a:\n    runner: {os}\n    outputs: [KEY]\n    secrets: [TOKEN]\n    steps: [run: {line}]\n  b:\n    runner: {os}\n    depends_on: a\n    steps: [run: echo went on]\n"
        );
        let (report, lines) = go(&dir, &text, with_token);
        assert_eq!(
            status(&report, "a"),
            &Status::Failed {
                step: 1,
                code: None
            }
        );
        let log = notes(&report, "a");
        assert!(log.contains(why), "{log}");
        assert!(!log.contains("hunter2secret"), "{log}");
        assert!(of(&lines, "b").is_empty(), "{lines:#?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// `if: outputs.NAME`: whether a job runs is what a job before it found out.
#[test]
fn a_job_runs_or_not_as_an_earlier_one_says() {
    let dir = project("decided");
    let os = std::env::consts::OS;
    let run = |found: &str| {
        let text = format!(
            r#"jobs:
  look:
    runner: {os}
    outputs: [CHANGED]
    steps: [run: 'echo "CHANGED={found}" >> "$RUNIX_ENV"']
  build:
    runner: {os}
    depends_on: look
    if: outputs.CHANGED == "yes"
    steps: [run: echo built]
  ship:
    runner: {os}
    depends_on: build
    steps: [run: echo shipped]
  nothing:
    runner: {os}
    depends_on: look
    if: "!(outputs.CHANGED == 'yes')"
    steps: [run: echo nothing to do]
  dev:
    runner: {os}
    depends_on: look
    if: outputs.CHANGED && branch == "dev"
    steps: [run: echo unreached]
"#
        );
        let (report, lines) = go(&dir, &text, |_| {});
        assert_eq!(report.outcome, Outcome::Passed, "{lines:#?}");
        let left = Status::Skipped("if outputs.CHANGED && branch == \"dev\"".into());
        assert_eq!(status(&report, "dev"), &left);
        let mut lines: Vec<String> = lines.into_iter().map(|(_, l)| l).collect();
        lines.sort();
        (report, lines)
    };
    let (_, lines) = run("yes");
    assert_eq!(lines, ["built", "shipped"]);
    let (report, lines) = run("no");
    assert_eq!(lines, ["nothing to do"]);
    let left = |why: &str| Status::Skipped(why.into());
    assert_eq!(
        status(&report, "build"),
        &left("if outputs.CHANGED == \"yes\"")
    );
    assert_eq!(status(&report, "ship"), &left("build did not run"));
    let _ = std::fs::remove_dir_all(dir);
}

/// What a simulated job would give is not known: no job is left out for it.
#[test]
fn a_condition_on_what_a_simulated_job_gives_leaves_nothing_out() {
    let dir = project("undecided");
    let text = r#"jobs:
  look:
    machine: { os: macos, execution: simulated }
    outputs: [CHANGED]
    steps: [run: echo unreached]
  build:
    runner: linux
    depends_on: look
    if: outputs.CHANGED == "yes"
    steps: [run: echo unreached]
"#;
    let (report, lines) = go(&dir, text, |o| o.os = "linux".into());
    assert_eq!(*status(&report, "look"), Status::Simulated);
    assert_eq!(*status(&report, "build"), Status::Simulated, "{lines:#?}");
    assert_eq!(report.outcome, Outcome::Hybrid);
    let _ = std::fs::remove_dir_all(dir);
}

/// `when:` of a job: after a failure, or however those before it ended; run again with
/// them, never in place of them.
#[test]
fn a_job_cleans_up_after_the_others_however_they_ended() {
    let dir = project("after");
    let os = std::env::consts::OS;
    let text = format!(
        r#"jobs:
  build:
    runner: {os}
    outputs: [PLACE]
    steps:
      - run: echo "PLACE=here" >> "$RUNIX_ENV"
      - run: test -e {fixed}
  test:
    runner: {os}
    depends_on: build
    steps: [run: echo tested]
  explain:
    runner: {os}
    depends_on: test
    when: failure
    steps: [run: 'echo "explained: $RUNIX_BEFORE_STATUS"']
  clean:
    runner: {os}
    depends_on: test
    when: always
    steps: [run: 'echo "cleaned: $RUNIX_BEFORE_STATUS"']
  last:
    runner: {os}
    depends_on: clean
    steps: [run: echo last]
"#,
        fixed = dir.join("fixed").display()
    );
    let (first, lines) = go(&dir, &text, |_| {});
    let said = |lines: Vec<(_, String)>| {
        let mut lines: Vec<String> = lines.into_iter().map(|(_, l)| l).collect();
        lines.sort();
        lines
    };
    assert_eq!(first.outcome, Outcome::Failed);
    assert_eq!(
        said(lines),
        ["cleaned: failure", "explained: failure", "last"]
    );
    let left = Status::Skipped("build did not pass".into());
    assert_eq!(status(&first, "test"), &left);

    std::fs::write(dir.join("fixed"), "").unwrap();
    let (second, lines) = go(&dir, &text, |o| o.retry = Some(first.clone()));
    assert_eq!(second.outcome, Outcome::Passed, "{lines:#?}");
    assert_eq!(said(lines), ["cleaned: success", "last", "tested"]);
    let left = Status::Skipped("no job before it failed".into());
    assert_eq!(status(&second, "explain"), &left);

    // Nothing ran again before them: they stand.
    let (third, lines) = go(&dir, &text, |o| o.retry = Some(second.clone()));
    assert_eq!(said(lines), [""; 0]);
    assert!(matches!(status(&third, "clean"), Status::Reused(_)));
    let _ = std::fs::remove_dir_all(dir);
}

/// What a job that failed kept to say why, given to the one that runs after the failure.
#[test]
fn what_a_failed_job_kept_reaches_the_job_after_the_failure() {
    let dir = project("after-files");
    let os = std::env::consts::OS;
    let run = |name: &str| {
        let text = format!(
            r#"jobs:
  test:
    runner: {os}
    steps:
      - run: echo why > why.txt && echo app > app
      - artifact: {{ upload: app, name: app }}
      - run: exit 3
      - artifact: {{ upload: why.txt, name: why, when: failure }}
  explain:
    runner: {os}
    depends_on: test
    when: failure
    steps:
      - artifact: {{ download: {name}, to: got }}
      - run: ls got && cat got/*
"#
        );
        let (report, lines) = go(&dir, &text, |_| {});
        assert_eq!(report.outcome, Outcome::Failed);
        (report, lines)
    };
    let (report, lines) = run("why");
    assert_eq!(status(&report, "explain"), &Status::Passed, "{lines:#?}");
    assert!(lines.iter().any(|(_, l)| l == "why.txt"), "{lines:#?}");
    // It keeps none of the others.
    let (report, _) = run("app");
    assert!(
        matches!(status(&report, "explain"), Status::Failed { step: 1, .. }),
        "{:?}",
        status(&report, "explain")
    );
    let log = std::fs::read_to_string(report.jobs[1].log.as_ref().unwrap()).unwrap();
    assert!(log.contains("kept no artifact `app`"), "{log}");
    let _ = std::fs::remove_dir_all(dir);
}

/// `parallel:` and `split:`: the parts of a job share its tests out by how long they took,
/// and as they did when a part runs again.
#[test]
fn the_parts_of_a_job_share_its_tests_out() {
    let dir = project("shared");
    let os = std::env::consts::OS;
    std::fs::create_dir_all(dir.join("t/deep")).unwrap();
    // Each says how long it takes.
    for (name, seconds) in [("a", 9), ("b", 3), ("c", 3), ("deep/d", 2), ("e", 1)] {
        std::fs::write(dir.join(format!("t/{name}.sh")), format!("{seconds}\n")).unwrap();
    }
    std::fs::write(dir.join("t/notes.txt"), "not a test\n").unwrap();
    let text = format!(
        r#"jobs:
  test:
    runner: {os}
    parallel: 2
    steps:
      - checkout
      - split: {{ files: "t/**/*.sh", to: lists/mine.txt }}
      - run: |
          {{
            echo '<testsuite name="all">'
            while read -r file; do
              # Its name says nothing of its file, that is told whole.
              echo "<testcase classname=\"works $file\" name=\"works\" time=\"$(cat "$file")\" file=\"$PWD/$file\"/>"
            done < lists/mine.txt
            echo '</testsuite>'
          }} > junit.xml
      - tests: junit.xml
      - run: echo "part $RUNIX_SHARD of $RUNIX_SHARDS:" $(cat lists/mine.txt)
      - run: test ! -e {broken} || test "$RUNIX_SHARD" = 1
"#,
        broken = dir.join("broken").display()
    );
    let shares = |lines: &[(_, String)]| {
        let mut shares: Vec<String> = (lines.iter())
            .filter(|(_, l)| l.starts_with("part "))
            .map(|(_, l)| l.clone())
            .collect();
        shares.sort();
        shares
    };
    let log = |report: &Report, part: usize| {
        std::fs::read_to_string(report.jobs[part - 1].log.as_ref().unwrap()).unwrap()
    };
    // Nothing known: as many each, whatever they take.
    let (first, lines) = go(&dir, &text, |_| {});
    assert_eq!(first.outcome, Outcome::Passed, "{lines:#?}");
    assert_eq!(first.jobs[0].id, "test (1/2)");
    assert_eq!(
        shares(&lines),
        [
            "part 1 of 2: t/a.sh t/c.sh t/e.sh",
            "part 2 of 2: t/b.sh t/deep/d.sh"
        ]
    );
    let said = log(&first, 1);
    assert!(said.contains("split t/**/*.sh to lists/mine.txt"), "{said}");
    assert!(said.contains("split: 3 files for part 1 of 2, as many as the others"));

    // Then by how long they take, the new one as long as the median.
    std::fs::write(dir.join("broken"), "").unwrap();
    std::fs::write(dir.join("t/new.sh"), "50\n").unwrap();
    let (second, lines) = go(&dir, &text, |_| {});
    assert_eq!(second.outcome, Outcome::Failed);
    let known = [
        "part 1 of 2: t/a.sh t/deep/d.sh",
        "part 2 of 2: t/new.sh t/b.sh t/c.sh t/e.sh",
    ];
    assert_eq!(shares(&lines), known);
    let said = log(&second, 1);
    assert!(
        said.contains("split: 2 files for part 1 of 2, 11.0 s of 21.0 s as they usually take"),
        "{said}"
    );

    // The part that failed runs again, with what it had; and once more.
    let (third, lines) = go(&dir, &text, |o| o.retry = Some(second.clone()));
    assert_eq!(shares(&lines), known[1..]);
    assert!(matches!(status(&third, "test (1/2)"), Status::Reused(_)));
    std::fs::remove_file(dir.join("broken")).unwrap();
    let (fourth, lines) = go(&dir, &text, |o| o.retry = Some(third.clone()));
    assert_eq!(shares(&lines), known[1..]);
    assert_eq!(fourth.outcome, Outcome::Passed);

    // A new run knows how long the new one takes.
    let (_, lines) = go(&dir, &text, |_| {});
    assert_eq!(
        shares(&lines),
        [
            "part 1 of 2: t/new.sh",
            "part 2 of 2: t/a.sh t/b.sh t/c.sh t/deep/d.sh t/e.sh"
        ]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// What a job runs: `tidy.sh` needs a second to put things in order once asked to end, longer
/// than the shell that waits for it; `deaf.sh` does not hear.
const TIDY: &str =
    "trap 'sleep 1; echo tidied; exit 0' TERM\necho begins\nwhile :; do sleep 0.1; done\n";
const DEAF: &str = "trap '' TERM\necho begins\nwhile :; do sleep 0.1; done\n";

/// Out of time (or cancelled: the same), the programs of a job have a while to end by
/// themselves: Terraform gives back the lock of its state. Not for ever.
#[cfg(unix)]
#[test]
fn a_job_out_of_time_puts_things_in_order_before_it_is_stopped() {
    let dir = project("in-order");
    std::fs::write(dir.join("tidy.sh"), TIDY).unwrap();
    std::fs::write(dir.join("deaf.sh"), DEAF).unwrap();
    let os = std::env::consts::OS;
    let job = |name: &str| {
        format!(
            "  {name}:\n    runner: {os}\n    timeout: 5s\n    steps:\n      - checkout\n      - run: |\n          sh {name}.sh\n          echo never\n"
        )
    };
    let text = format!("jobs:\n{}{}", job("tidy"), job("deaf"));
    let began = Instant::now();
    let (report, _) = go(&dir, &text, |_| {});
    assert!(began.elapsed() < Duration::from_secs(30));
    let log =
        |index: usize| std::fs::read_to_string(report.jobs[index].log.as_ref().unwrap()).unwrap();
    let killed = "asked to end, it still ran 10 s later: killed";
    for index in [0, 1] {
        let said = log(index);
        assert_eq!(
            report.jobs[index].status,
            Status::TimedOut { step: 2 },
            "{said}"
        );
        assert!(
            said.contains("begins") && !said.contains("out | never"),
            "{said}"
        );
        assert_eq!(said.contains("tidied"), index == 0, "{said}");
        assert_eq!(said.contains(killed), index == 1, "{said}");
    }
    assert!(
        report.jobs[0].duration < Duration::from_secs(12),
        "{:?}",
        report.jobs[0]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The tool that tried a test again and says in the end that it passes is believed; a
/// failure that its command hides is not.
#[test]
fn a_test_tried_again_until_it_passes_fails_no_job() {
    let dir = project("tried-again");
    let bad = "<testcase classname='s' name='t'><failure message='not ready'/></testcase>";
    let good = "<testcase classname='s' name='t'/>";
    std::fs::write(
        dir.join("again.xml"),
        format!("<testsuite name='s'>{bad}{good}</testsuite>"),
    )
    .unwrap();
    std::fs::write(
        dir.join("hidden.xml"),
        format!("<testsuite name='s'>{bad}</testsuite>"),
    )
    .unwrap();
    let os = std::env::consts::OS;
    let text = format!(
        "jobs:\n  again:\n    runner: {os}\n    steps: [checkout, {{ tests: again.xml }}]\n  hidden:\n    runner: {os}\n    steps: [checkout, {{ run: 'false || true' }}, {{ tests: hidden.xml }}]\n"
    );
    let (report, _) = go(&dir, &text, |_| {});
    let log =
        |index: usize| std::fs::read_to_string(report.jobs[index].log.as_ref().unwrap()).unwrap();
    assert_eq!(report.jobs[0].status, Status::Passed, "{}", log(0));
    for said in [
        "unstable: s::t failed, and passed when tried again (not ready)",
        "tests: 1 passed, 0 failed, 0 skipped",
    ] {
        assert!(log(0).contains(said), "{}", log(0));
    }
    let failed = Status::Failed {
        step: 3,
        code: None,
    };
    assert_eq!(report.jobs[1].status, failed, "{}", log(1));
    let said = "tests: the job fails: not all of its tests pass";
    assert!(log(1).contains(said), "{}", log(1));
    let _ = std::fs::remove_dir_all(dir);
}

/// Those that failed lately come first, also in a job of one part.
#[test]
fn the_tests_that_failed_lately_come_first() {
    let dir = project("failed-first");
    let os = std::env::consts::OS;
    let run = |failing: &str| {
        let text = format!(
            r#"jobs:
  test:
    runner: {os}
    steps:
      - run: printf 'a\nb\nc\nd\n' > all
      - split: {{ names: all, to: mine }}
      - run: |
          {{
            echo '<testsuite name="all">'
            while read -r test; do
              echo "<testcase classname=\"s\" name=\"$test\" time=\"1\">"
              if [ "$test" = "{failing}" ]; then echo '<failure message="no"/>'; fi
              echo '</testcase>'
            done < mine
            echo '</testsuite>'
          }} > junit.xml
      - run: echo "order:" $(cat mine)
      - tests: junit.xml
"#
        );
        let (report, lines) = go(&dir, &text, |_| {});
        let line = lines.into_iter().find(|(_, l)| l.starts_with("order: "));
        let log = std::fs::read_to_string(report.jobs[0].log.as_ref().unwrap()).unwrap();
        (line.unwrap().1, log)
    };
    assert_eq!(run("c").0, "order: a b c d");
    let (order, log) = run("d");
    assert_eq!(order, "order: c a b d");
    assert!(
        log.contains("split: 4 lines, 4.0 s as they usually take; first, c: failed lately, or new"),
        "{log}"
    );
    assert_eq!(run("").0, "order: d c a b");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn what_cannot_be_shared_out_fails_the_job() {
    let dir = project("not-shared");
    let os = std::env::consts::OS;
    let run = |steps: &str| {
        let text = format!("jobs:\n  t:\n    runner: {os}\n    parallel: 3\n    steps: {steps}\n");
        let (report, _) = go(&dir, &text, |_| {});
        assert_eq!(report.outcome, Outcome::Failed);
        std::fs::read_to_string(report.jobs[2].log.as_ref().unwrap()).unwrap()
    };
    for (steps, why) in [
        (
            "[{ split: { files: '*', to: mine } }]",
            "split: no file of the project is here: `checkout` goes before it",
        ),
        (
            "[checkout, { split: { files: ['*.spec', './*.test'], to: mine } }]",
            "split: no file of the project matches *.spec, ./*.test",
        ),
        (
            "[{ run: 'printf \"a\\n\\nb\\na\\n\" > all' }, { split: { names: all, to: mine } }]",
            "split: 2 items for 3 parts: some would have nothing to do",
        ),
        (
            "[{ run: 'echo > all' }, { split: { names: all, to: mine } }]",
            "split: `all` lists nothing",
        ),
    ] {
        let log = run(steps);
        assert!(log.contains(why), "{log}");
    }
    // Names, in the order of the list.
    let text = format!(
        "jobs:\n  t:\n    runner: {os}\n    parallel: 2\n    steps:\n      - run: printf 'z\\ny\\nx\\nw\\n' > all\n      - split: {{ names: all, to: mine }}\n      - run: echo $(cat mine)\n"
    );
    let (_, lines) = go(&dir, &text, |_| {});
    let mut said: Vec<String> = lines.into_iter().map(|(_, l)| l).collect();
    said.sort();
    assert_eq!(said, ["y w", "z x"]);
    let _ = std::fs::remove_dir_all(dir);
}
