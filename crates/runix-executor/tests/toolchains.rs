//! A job that declares its toolchains: installed for real on the machine the first time
//! (from nodejs.org and go.dev, checked), found in its cache the next, first in the PATH
//! of its steps.
#![cfg(unix)]

use std::sync::{Arc, Mutex};

use runix_executor::{Event, Options, Status, Stream, run};
use runix_workflow::{Context, parse, plan};

#[test]
fn the_toolchains_of_a_job_are_installed_once_and_first_in_its_path() {
    let home = std::env::temp_dir().join(format!("runix-exec-toolchains-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    // The cache of the machine, for this test only (no other test here reads it).
    unsafe { std::env::set_var("RUNIX_TOOLCHAINS", &home) };
    let dir = std::env::temp_dir().join(format!("runix-exec-tc-project-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let workflow = parse(
        r#"jobs:
  tools:
    runner: linux
    toolchains:
      node: "22"
      go: "1.23.4"
    steps:
      - run: node --version && go version && command -v node
"#,
    )
    .unwrap();
    // Two are there already: no job has used the first one for 100 days.
    let of = |name: &str, days: u64| {
        let at = home.join(name);
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join(".runix-installed"), "https://example.org/a\nabc\n").unwrap();
        std::fs::create_dir_all(home.join(".used")).unwrap();
        let used = std::fs::File::create(home.join(".used").join(name.replace('/', "-")));
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
        used.unwrap().set_modified(then).unwrap();
        at
    };
    let (old, recent) = (of("java/17.0.1", 100), of("java/21.0.1", 80));
    let mut runs = Vec::new();
    for _ in 0..2 {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let mut options = Options::new(&dir);
        options.on_event = Arc::new(move |event| {
            if let Event::Line { stream, text, .. } = event {
                sink.lock().unwrap().push((*stream, text.clone()));
            }
        });
        let report = run(&plan(&workflow, &Context::default()), &options).unwrap();
        assert_eq!(report.jobs[0].status, Status::Passed, "{lines:?}");
        runs.push(lines.lock().unwrap().clone());
    }
    let says = |run: &[(Stream, String)], what: &str| run.iter().any(|(_, t)| t.contains(what));
    // The first time: downloaded and checked.
    assert!(says(&runs[0], "toolchain node 22 → 22."), "{:?}", runs[0]);
    assert!(
        says(&runs[0], "installed from https://nodejs.org/dist/v22."),
        "{:?}",
        runs[0]
    );
    assert!(
        says(
            &runs[0],
            "toolchain go 1.23.4: installed from https://go.dev/dl/go1.23.4."
        ),
        "{:?}",
        runs[0]
    );
    assert!(
        says(
            &runs[0],
            "toolchains no job has used for 90 days, removed: java 17.0.1 ("
        ),
        "{:?}",
        runs[0]
    );
    assert!(!old.exists() && recent.exists());
    assert!(!says(&runs[1], "removed"), "{:?}", runs[1]);
    // The second: from the cache of the machine.
    assert!(
        says(&runs[1], "toolchain go 1.23.4: in the cache of the machine"),
        "{:?}",
        runs[1]
    );
    assert!(
        says(&runs[1], "toolchain node 22 → 22.")
            && says(&runs[1], ": in the cache of the machine"),
        "{:?}",
        runs[1]
    );
    // Its steps use them, before anything of the machine.
    for run in &runs {
        let out: Vec<&str> = run
            .iter()
            .filter(|(s, _)| *s == Stream::Stdout)
            .map(|(_, t)| t.as_str())
            .collect();
        assert!(out[0].starts_with("v22."), "{out:?}");
        assert!(out[1].starts_with("go version go1.23.4 "), "{out:?}");
        assert!(out[2].starts_with(home.to_str().unwrap()), "{out:?}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_workflow_and_the_installer_know_the_same_languages() {
    let installed: Vec<&str> = runix_toolchains::LANGUAGES
        .iter()
        .map(|(l, _)| *l)
        .collect();
    assert_eq!(installed, runix_workflow::model::TOOLCHAINS);
}
