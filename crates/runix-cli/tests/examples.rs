//! The projects of `examples/`: valid on every machine, and run for real, as a person who
//! copied one would, on Linux.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ALL: [&str; 6] = ["rust", "node", "python", "swift", "docker", "monorepo"];

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

fn runix(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
}

fn said(out: &Output) -> String {
    [&out.stdout, &out.stderr]
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .concat()
}

#[test]
fn every_example_is_valid_and_told_of() {
    let read_me = std::fs::read_to_string(examples().join("README.md")).unwrap();
    let mut there: Vec<String> = std::fs::read_dir(examples())
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    there.sort();
    let mut all = ALL.map(str::to_owned);
    all.sort();
    assert_eq!(there, all);
    for name in ALL {
        let out = runix(&examples().join(name), &["validate"]);
        assert!(out.status.success(), "{name}: {}", said(&out));
        let link = format!("({name}/.runix/pipeline.yml)");
        assert!(read_me.contains(&link), "{link}");
    }
}

/// The copy of an example, in a repository of its own.
#[cfg(target_os = "linux")]
fn copied(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-example-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let from = examples().join(name);
    let mut left = vec![PathBuf::new()];
    while let Some(at) = left.pop() {
        std::fs::create_dir_all(dir.join(&at)).unwrap();
        for entry in std::fs::read_dir(from.join(&at)).unwrap() {
            let entry = entry.unwrap();
            let path = at.join(entry.file_name());
            // What a run by hand in the folder itself left there.
            if ["target", "node_modules", ".venv", ".build", "runs", "cache"]
                .map(Into::into)
                .contains(&entry.file_name())
            {
                continue;
            }
            match entry.path().is_dir() {
                true => left.push(path),
                false => {
                    std::fs::copy(entry.path(), dir.join(&path)).unwrap();
                }
            }
        }
    }
    for args in [
        &["init", "--quiet", "--initial-branch", "main"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "First commit"],
    ] {
        git(&dir, args);
    }
    dir
}

#[cfg(target_os = "linux")]
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", said(&out));
}

/// Runs it, and says what it said once all its `jobs` passed.
#[cfg(target_os = "linux")]
fn passes(dir: &Path, jobs: usize) -> String {
    let text = said(&runix(dir, &["pipeline", "run"]));
    assert!(text.contains("✓ pipeline passed"), "{text}");
    assert!(text.contains(&format!(" · {jobs} passed")), "{text}");
    text
}

#[cfg(target_os = "linux")]
#[test]
fn the_example_of_rust_passes() {
    let dir = copied("rust");
    passes(&dir, 4);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn the_examples_of_node_and_python_tell_their_tests_and_their_coverage() {
    for (name, jobs, tests) in [
        ("node", 2, "tests: 2 passed"),
        ("python", 1, "tests: 3 passed"),
    ] {
        let dir = copied(name);
        let text = passes(&dir, jobs);
        assert!(text.contains(tests), "{text}");
        assert!(text.contains("coverage"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Its toolchain is a gigabyte to download: where it is asked for (a job of the CI has
/// nothing else to do).
#[cfg(target_os = "linux")]
#[test]
fn the_example_of_swift_passes() {
    if std::env::var_os("RUNIX_TEST_SWIFT").is_none() {
        eprintln!("RUNIX_TEST_SWIFT is not set: not run");
        return;
    }
    let dir = copied("swift");
    let text = passes(&dir, 1);
    assert!(text.contains("toolchain swift 6"), "{text}");
    assert!(text.contains("tests: 3 passed"), "{text}");
    assert!(text.contains("coverage"), "{text}");
    // Locked, the sum of the archive is said, and it is that one which is installed.
    let out = runix(&dir, &["lock"]);
    assert!(out.status.success(), "{}", said(&out));
    let text = passes(&dir, 1);
    assert!(text.contains("tests: 3 passed"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn the_example_of_docker_passes() {
    let docker = Command::new("docker").arg("info").output();
    if !docker.is_ok_and(|out| out.status.success()) {
        eprintln!("no Docker here: not run");
        return;
    }
    let dir = copied("docker");
    passes(&dir, 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn a_change_to_one_crate_of_the_example_runs_its_job_and_those_after_it() {
    let dir = copied("monorepo");
    git(&dir, &["checkout", "--quiet", "-b", "change"]);
    let lib = dir.join("crates/basket/src/lib.rs");
    let text = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(&lib, format!("{text}\n// Changed.\n")).unwrap();
    git(&dir, &["commit", "--quiet", "--all", "-m", "Change"]);
    let out = runix(&dir, &["affected", "--since", "main"]);
    let names = said(&out);
    assert!(names.contains("basket") && names.contains("api"), "{names}");
    let text = said(&runix(&dir, &["pipeline", "run", "--since", "main"]));
    assert!(text.contains(" · 2 passed"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}
