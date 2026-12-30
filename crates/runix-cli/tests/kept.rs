//! What a job keeps, with the binary: why the cache of each job of a pipeline was used or
//! not, the files a script has kept by itself, and a workflow asked for by its name.
#![cfg(unix)]

mod place;

use place::{Place, git, runix};
use serde_json::{Value, json};

#[test]
fn why_the_cache_of_each_job_was_used_or_not() {
    let workflow = "jobs:\n  build:\n    runner: linux\n    cache:\n      inputs: [\"src/**\"]\n    steps:\n      - checkout\n      - run: cat src/app.txt\n  lint:\n    runner: linux\n    steps: [{ run: 'true' }]\n"
        .replace("linux", std::env::consts::OS);
    let place = Place::new(
        "explain",
        &[(".runix/pipeline.yml", &workflow), ("src/app.txt", "one\n")],
        &[],
    );
    let head = || git(&place.app(), &["rev-parse", "HEAD"]);
    let ran = |revision: &str| {
        let id = place.submit(&workflow, revision, json!({ "branch": "main" }));
        assert_eq!(place.ended(id)["outcome"], "Passed");
        id.to_string()
    };
    let explain = |id: &str, more: &[&str]| {
        let asked = [&["cache", "explain", id, "--server", &place.address], more].concat();
        let out = place.cli(&asked);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let first = ran(&head());
    let said = explain(&first, &[]);
    assert!(
        said.starts_with("↻ build · ran: no earlier result of this job on this machine\n"),
        "{said}"
    );
    assert!(said.contains("· 1 other job: no `cache:`"), "{said}");
    let second = ran(&head());
    let said = explain(&second, &[]);
    assert!(
        said.starts_with("✓ build · reused: the result of run #"),
        "{said}"
    );
    std::fs::write(place.app().join("src/app.txt"), "two\n").unwrap();
    git(&place.app(), &["commit", "--quiet", "-am", "two"]);
    let third = ran(&head());
    let said = explain(&third, &[]);
    assert!(
        said.starts_with("↻ build · ran: src/app.txt changed\n"),
        "{said}"
    );
    let report: Value = serde_json::from_str(&explain(&third, &["--json"])).unwrap();
    assert_eq!(report["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(report["jobs"][0]["cause"], "inputs");
    assert_eq!(report["jobs"][0]["reused"], false);
    let out = place.cli(&["cache", "explain", "99", "--server", &place.address]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
}

#[test]
fn a_script_keeps_its_files_and_a_workflow_is_asked_for_by_its_name() {
    let dir = std::env::temp_dir().join(format!("runix-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    let me = env!("CARGO_BIN_EXE_runix");
    let workflow = format!(
        r#"jobs:
  archive:
    runner: {}
    steps:
      - run: |
          mkdir -p build/App && echo app > build/App/bin && echo notes > build/notes.txt
          cd build
          "{me}" artifact upload App notes.txt
          "{me}" artifacts upload --name everything .
      - run: |
          if "{me}" artifacts upload /etc/hosts; then exit 9; fi
          if "{me}" artifacts upload nowhere; then exit 9; fi
          if "{me}" artifacts upload .; then exit 9; fi
          if "{me}" artifacts upload --name a=b build; then exit 9; fi
"#,
        std::env::consts::OS
    );
    std::fs::write(dir.join(".runix/ios.yml"), workflow).unwrap();
    let out = runix(&dir)
        .args(["pipeline", "run", "ios"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}{out:?}");
    for (path, name) in [
        ("build/App", "App"),
        ("build/notes.txt", "notes.txt"),
        ("build", "everything"),
    ] {
        let kept = format!("$ artifact upload {path} as {name}");
        assert!(said.contains(&kept), "{kept}: {said}");
    }
    for why in [
        "/etc/hosts is not in the workspace of the job",
        "nowhere: ",
        "the whole workspace: say its name",
        "`a=b` cannot be the name of an artifact",
    ] {
        assert!(said.contains(why), "{why}: {said}");
    }
    let kept = dir.join(".runix/artifacts/1/archive");
    for file in ["App/bin", "notes.txt/notes.txt", "everything/App/bin"] {
        assert!(kept.join(file).is_file(), "{file}: {said}");
    }
    // Outside a job, there is nothing to keep them for.
    let out = runix(&dir)
        .args(["artifacts", "upload", ".runix/ios.yml"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no job here"));
    // Neither a file nor a workflow of that name: said as it was asked for.
    let out = runix(&dir).args(["validate", "android"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot read android"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_the_script_of_a_failed_job_kept_reaches_the_server() {
    let workflow = "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: |\n          echo why > trace\n          echo \"trace=trace\" >> \"$RUNIX_ARTIFACTS\"\n          exit 3\n"
        .replace("linux", std::env::consts::OS);
    let place = Place::new("trace", &[(".runix/pipeline.yml", &workflow)], &[]);
    let revision = git(&place.app(), &["rev-parse", "HEAD"]);
    let id = place.submit(&workflow, &revision, json!({}));
    let view = place.ended(id);
    assert_eq!(view["outcome"], "Failed", "{view:#}");
    assert_eq!(view["jobs"][0]["artifacts"][0]["name"], "trace", "{view:#}");
    let id = id.to_string();
    let get = ["artifacts", "download", "--pipeline", &id, "--job", "build"];
    let out = place.cli(&[&get[..], &["--server", &place.address]].concat());
    assert!(out.status.success(), "{out:?}");
    let got = std::fs::read_to_string(place.dir.join("trace/trace")).unwrap();
    assert_eq!(got, "why\n");
}
