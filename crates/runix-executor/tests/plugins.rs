//! Plugins of the project, run on this machine with the shell and in a container.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use runix_executor::{Event, Options, Outcome, Report, Status, Stream, docker, run};
use runix_workflow::{Context, parse, plan};

/// A project with the plugin `greet` 1.2.0 in `.runix/plugins`.
fn project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-plugins-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let plugin = dir.join(".runix/plugins/greet");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(dir.join("hello.txt"), "from the project\n").unwrap();
    std::fs::write(
        plugin.join("plugin.yml"),
        r#"name: greet
version: 1.2.0
description: Says hello
run: sh "$RUNIX_PLUGIN_DIR/greet.sh"
inputs:
  who:
    description: Whom to greet
    required: true
  punctuation:
    default: "!"
  times:
    default: 1
  exit:
    default: 0
"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("greet.sh"),
        r#"i=0
while [ "$i" -lt "$RUNIX_INPUT_TIMES" ]; do
  echo "hello, $RUNIX_INPUT_WHO$RUNIX_INPUT_PUNCTUATION"
  i=$((i + 1))
done
echo "in the job $RUNIX_JOB, with $(cat hello.txt)"
exit "$RUNIX_INPUT_EXIT"
"#,
    )
    .unwrap();
    dir
}

/// Runs `workflow` in `dir`; the report and every line, those of RUNIX marked.
fn go(dir: &Path, workflow: &str) -> (Report, Vec<String>) {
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

#[test]
fn a_plugin_of_the_project_runs_with_its_inputs() {
    let dir = project("runs");
    let (report, lines) = go(
        &dir,
        r#"jobs:
  hello:
    runner: linux
    steps:
      - checkout
      - plugin: greet@1.2
        with:
          who: Ada
          times: 2
"#,
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:?}");
    assert_eq!(
        lines.iter().filter(|l| *l == "hello, Ada!").count(),
        2,
        "{lines:?}"
    );
    assert!(
        lines.contains(&"in the job hello, with from the project".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"runix: $ plugin greet@1.2".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("runix: greet 1.2.0 of the project (")),
        "{lines:?}"
    );
}

#[test]
fn a_plugin_that_fails_fails_its_step() {
    let dir = project("fails");
    let (report, lines) = go(
        &dir,
        "jobs:\n  hello:\n    runner: linux\n    steps:\n      - checkout\n      - plugin: greet\n        with: { who: Ada, exit: 3 }\n      - run: echo never\n",
    );
    assert_eq!(report.outcome, Outcome::Failed);
    assert_eq!(
        report.jobs[0].status,
        Status::Failed {
            step: 2,
            code: Some(3)
        }
    );
    assert!(!lines.contains(&"never".to_owned()), "{lines:?}");
}

#[test]
fn a_wrong_step_fails_before_the_plugin_runs() {
    let dir = project("wrong");
    for (step, why) in [
        (
            "plugin: greet\n        with: { times: 2 }",
            "needs the input `who` (Whom to greet)",
        ),
        (
            "plugin: greet\n        with: { who: Ada, colour: red }",
            "has no input `colour` (its inputs: who, punctuation, times, exit)",
        ),
        (
            "plugin: greet@2",
            "no version of the plugin `greet` matches `^2`: there is 1.2.0",
        ),
        ("plugin: deploy", "no plugin `deploy`"),
    ] {
        let (report, lines) = go(
            &dir,
            &format!(
                "jobs:\n  hello:\n    runner: linux\n    steps:\n      - checkout\n      - {step}\n"
            ),
        );
        assert_eq!(
            report.jobs[0].status,
            Status::Failed {
                step: 2,
                code: None
            },
            "{step}"
        );
        assert!(lines.iter().any(|l| l.contains(why)), "{why}: {lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("hello,")), "{lines:?}");
    }
}

#[test]
fn a_plugin_of_the_project_runs_in_the_container_of_its_job() {
    if let Err(e) = docker::available() {
        eprintln!("Docker test skipped: {e}");
        return;
    }
    let dir = project("container");
    let (report, lines) = go(
        &dir,
        r#"jobs:
  inside:
    runner: linux
    container: alpine:3
    steps:
      - checkout
      - plugin: greet
        with: { who: Grace, punctuation: "?" }
      - run: test "$PWD" = /workspace && grep -q Alpine /etc/os-release && echo in alpine
"#,
    );
    assert_eq!(report.outcome, Outcome::Passed, "{lines:?}");
    assert!(lines.contains(&"hello, Grace?".to_owned()), "{lines:?}");
    assert!(lines.contains(&"in alpine".to_owned()), "{lines:?}");
}
