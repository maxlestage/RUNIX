//! `reproducible: true`, with the binary: one server, two real agents that differ in all a
//! user may differ in (home, temporary folder, time zone, language, umask). Each job is
//! built twice, once on each; the same source gives the same files, or the page says why
//! not.
#![cfg(unix)]

mod place;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use place::{Place, Running, TOKEN, git};
use serde_json::{Value, json};

/// Each job, its commands, and the cause given when its two builds differ.
const JOBS: [(&str, &str, Option<&str>); 11] = [
    // `__DATE__` is the date of the commit: gcc reads SOURCE_DATE_EPOCH.
    (
        "c-mapped",
        "gcc -g -ffile-prefix-map=$PWD=. $PWD/main.c -o out",
        None,
    ),
    (
        "c-paths",
        "gcc -g $PWD/main.c -o out",
        Some("it names the folder it was built in"),
    ),
    (
        "rust-mapped",
        "rustc -g --remap-path-prefix=$PWD=. $PWD/main.rs -o out",
        None,
    ),
    (
        "rust-paths",
        "rustc -g $PWD/main.rs -o out",
        Some("`--remap-path-prefix`"),
    ),
    (
        "go-trimmed",
        "cd go && go build -trimpath -o ../out .",
        None,
    ),
    (
        "go-paths",
        "cd go && go build -o ../out .",
        Some("Go `-trimpath`"),
    ),
    // The files of the commit have its date and the modes of Git.
    (
        "tar-sources",
        "tar -c main.c sub run.sh | gzip -n > out",
        None,
    ),
    (
        "tar-made",
        "mkdir made; sleep 1.1; date -u -d @$SOURCE_DATE_EPOCH > made/when; umask > made/umask; tar --sort=name --mtime=@$SOURCE_DATE_EPOCH --owner=0 --group=0 --numeric-owner -c made > out",
        None,
    ),
    (
        "tar-dates",
        "mkdir made; echo x > made/x; tar -c made > out",
        Some("the archive keeps the dates of its files"),
    ),
    (
        "stamped",
        "date '+built %Y-%m-%d %H:%M:%S.%N' > out",
        Some("it says when it was built"),
    ),
    (
        "sorted",
        "printf 'b\\nA\\na\\nB\\n' | sort > out; date -d @0 >> out; chmod +x out",
        None,
    ),
];

fn workflow() -> String {
    let mut text = String::from("jobs:\n");
    for (name, run, _) in JOBS {
        text.push_str(&format!(
            "  {name}:\n    runner: linux\n    reproducible: true\n    cache: {{ inputs: [main.c], tools: [cargo] }}\n    steps:\n      - checkout\n      - run: {}\n      - artifact: {{ upload: out, name: {name} }}\n",
            json!(run)
        ));
    }
    text
}

/// Another agent, of another user as far as programs can tell.
fn other(place: &Place) -> Running {
    let home = place.dir.join("someone else");
    let temp = place.dir.join("other-tmp");
    for dir in [&home, &temp] {
        std::fs::create_dir_all(dir).unwrap();
    }
    Running(
        Command::new("sh")
            .args(["-c", "umask 077; exec \"$0\" \"$@\""])
            .arg(env!("CARGO_BIN_EXE_runix"))
            .args(["agent", "run", "--server", &place.address])
            .args(["--name", "other", "--work", "work-other"])
            .env("HOME", &home)
            .env("TMPDIR", &temp)
            .env("TZ", "Asia/Tokyo")
            .env("LANG", "fr_FR.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .env("RUNIX_TOKEN", TOKEN)
            .env("NO_COLOR", "1")
            .current_dir(&place.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

fn count(place: &Place) -> usize {
    let list: Value = serde_json::from_str(&place.get("/api/v1/pipelines").1).unwrap();
    list.as_array().unwrap().len()
}

/// The view of pipeline `id` once each of its jobs was built again.
fn twice(place: &Place, id: u64) -> Value {
    place.ended(id);
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        let view = place.pipeline(id);
        let done = view["jobs"].as_array().unwrap().iter().all(|j| {
            j["rebuilt"]["verdict"]
                .as_str()
                .is_some_and(|v| v != "pending")
        });
        if done {
            return view;
        }
        assert!(Instant::now() < until, "{view:#}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn comparison(place: &Place, id: u64) -> Value {
    serde_json::from_str(&place.get(&format!("/api/v1/pipelines/{id}/compare")).1).unwrap()
}

#[test]
fn a_job_built_on_two_machines_gives_the_same_files_or_says_why_not() {
    let yaml = workflow();
    let place = Place::new(
        "rebuild",
        &[
            (".runix/pipeline.yml", &yaml),
            (
                "main.c",
                "#include <stdio.h>\nint main(void) { puts(__DATE__ \" \" __TIME__); return 0; }\n",
            ),
            ("main.rs", "fn main() { println!(\"hello\"); }\n"),
            (
                "go/main.go",
                "package main\n\nfunc main() { println(\"hello\") }\n",
            ),
            ("go/go.mod", "module example.org/hello\n\ngo 1.21\n"),
            ("sub/one.txt", "one\n"),
            ("sub/deep/two.txt", "two\n"),
            ("run.sh", "#!/bin/sh\necho run\n"),
        ],
        &[],
    );
    let app = place.app();
    git(&app, &["update-index", "--chmod=+x", "run.sh"]);
    git(&app, &["commit", "--quiet", "-m", "a program"]);
    let commit = git(&app, &["rev-parse", "HEAD"]);
    let _other = other(&place);
    let until = Instant::now() + Duration::from_secs(30);
    while !place.get("/api/v1/agents").1.contains("\"other\"") {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(50));
    }

    let id = place.submit(&yaml, &commit, json!({ "branch": "main" }));
    // A job that failed is not built again: said at once, not waited for.
    let view = place.ended(id);
    assert_eq!(view["outcome"], "Passed", "{view:#}");
    let view = twice(&place, id);
    for (i, (name, _, cause)) in JOBS.iter().enumerate() {
        let job = &view["jobs"][i];
        let again = &job["rebuilt"];
        assert_eq!(job["id"], *name);
        assert_eq!(job["clean"], true, "{job:#}");
        let (first, second) = (&job["agent"], &again["agent"]);
        assert!(first != second, "{name}: {first} twice");
        let log = place.get(&format!("/api/v1/pipelines/{id}/jobs/{i}/log")).1;
        assert!(log.contains("reproducible: built from nothing"), "{log}");
        assert!(!log.contains("cache:"), "{log}");
        let c = comparison(&place, again["pipeline"].as_u64().unwrap());
        assert_eq!(c["jobs"].as_array().unwrap().len(), 1, "{c:#}");
        assert_eq!(c["jobs"][0]["id"], *name);
        let expected = if cause.is_none() {
            "identical"
        } else {
            "different"
        };
        assert_eq!(again["verdict"], expected, "{name}: {c:#}\n{log}");
        assert!(
            log.contains(&format!("#{}: {expected}", again["pipeline"])),
            "{log}"
        );
        let causes = c["jobs"][0]["causes"].to_string();
        match cause {
            None => assert_eq!(causes, "null", "{name}"),
            Some(cause) => assert!(causes.contains(cause), "{name}: {c:#}"),
        }
    }
    // One other build for each, and no more.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(count(&place), 1 + JOBS.len());

    // None of them makes a release, and the badge is that of the pipeline.
    let one = view["jobs"][0]["rebuilt"]["pipeline"].as_u64().unwrap();
    let (code, said) = place.post(
        "/api/v1/releases",
        &json!({ "version": "1.0.0", "pipeline": one }),
    );
    assert_eq!(code, 409, "{said}");
    assert!(
        said.to_string().contains("the release is made from #1"),
        "{said}"
    );

    // Nor are they the newest of the branch.
    let (code, said) = place.get("/api/v1/artifacts/latest/c-mapped?branch=main");
    assert_eq!(code, 200, "{said}");
    let newest: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(newest["pipeline"], 1, "{newest}");

    // By hand: the job, the agent, the exit codes.
    let replay = |args: &[&str]| {
        let out = place.cli(
            &[
                &[
                    "pipeline",
                    "replay",
                    "1",
                    "--server",
                    &place.address,
                    "--wait",
                ],
                args,
            ]
            .concat(),
        );
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), said)
    };
    let (code, said) = replay(&["--job", "c-mapped", "--on", "other"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains("= c-mapped") && said.contains("on other"),
        "{said}"
    );
    let (code, said) = replay(&["--job", "stamped", "--elsewhere"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("why: it says when it was built"), "{said}");
    let (code, said) = replay(&["--job", "nothing"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("has no job `nothing`"), "{said}");
    let (code, said) = replay(&["--on", "nobody"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("no agent is named `nobody`"), "{said}");
    // Those by hand are not built again either.
    assert_eq!(count(&place), 1 + JOBS.len() + 2);

    // A program stays one in the archive of its artifact.
    let (code, _) = place.get("/api/v1/pipelines/1");
    assert_eq!(code, 200);
    let listed = place.pipeline(1);
    assert_eq!(
        listed["jobs"][0]["artifacts"][0]["files"][0]["executable"],
        true
    );
    let last = &listed["jobs"][JOBS.len() - 2]["artifacts"][0]["files"][0];
    assert_eq!(last["executable"], false, "{last}");
    let out = place.cli(&[
        "artifacts",
        "download",
        "--pipeline",
        "1",
        "--job",
        "c-mapped",
        "--to",
        "got",
        "--server",
        &place.address,
    ]);
    assert!(out.status.success(), "{out:?}");
    let runs = |file: &str| Command::new(place.dir.join(file)).output();
    assert!(runs("got/c-mapped/out").is_ok_and(|o| o.status.success()));
    let out = place.cli(&[
        "artifacts",
        "archive",
        "--pipeline",
        "1",
        "--output",
        "all.tar",
        "--server",
        &place.address,
    ]);
    assert!(out.status.success(), "{out:?}");
    let out = Command::new("tar")
        .args(["-xf", "all.tar"])
        .current_dir(&place.dir)
        .status();
    assert!(out.unwrap().success());
    assert!(runs("c-mapped/c-mapped/out").is_ok_and(|o| o.status.success()));
}

#[test]
fn a_program_that_no_longer_runs_is_another_file_and_one_agent_builds_both() {
    // The second time it runs, the file is no program: a file of the machine says so.
    let mark = std::env::temp_dir().join(format!("runix-rebuild-mark-{}", std::process::id()));
    let _ = std::fs::remove_file(&mark);
    let yaml = format!(
        "jobs:\n  bit:\n    runner: linux\n    reproducible: true\n    steps:\n      - run: |\n          echo same > out\n          if [ -e {0} ]; then chmod -x out; else chmod +x out; touch {0}; fi\n      - artifact: {{ upload: out, name: bit }}\n  none:\n    runner: linux\n    reproducible: true\n    steps:\n      - run: echo no file\n",
        mark.display()
    );
    let place = Place::new("rebuild-bit", &[(".runix/pipeline.yml", &yaml)], &[]);
    let commit = git(&place.app(), &["rev-parse", "HEAD"]);
    let id = place.submit(&yaml, &commit, json!({}));
    place.ended(id);
    let until = Instant::now() + Duration::from_secs(60);
    while place.pipeline(id)["jobs"][0]["rebuilt"]["verdict"] != "different" {
        assert!(Instant::now() < until, "{:#}", place.pipeline(id));
        std::thread::sleep(Duration::from_millis(100));
    }
    let c = comparison(&place, 2);
    let said = c.to_string();
    assert!(said.contains("a program → not a program"), "{c:#}");
    // The same machine, as there is no other: said.
    assert_eq!(c["jobs"][0]["machines"], json!(["box", "box"]));
    let log = place.get(&format!("/api/v1/pipelines/{id}/jobs/0/log")).1;
    assert!(
        log.contains("(on box, the same machine) by pipeline #2: different"),
        "{log}"
    );
    let log = place.get(&format!("/api/v1/pipelines/{id}/jobs/1/log")).1;
    assert!(
        log.contains("not built again: it kept no file to compare"),
        "{log}"
    );
    assert_eq!(count(&place), 2);
    let _ = std::fs::remove_file(&mark);
}

#[test]
fn in_a_container_the_files_of_the_commit_are_dated_too_and_the_folder_is_the_same() {
    if !Command::new("docker")
        .arg("info")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipped: no Docker here");
        return;
    }
    let yaml = "jobs:\n  build:\n    runner: linux\n    container: alpine:3\n    reproducible: true\n    steps:\n      - checkout\n      - run: tar -c sub run.sh > out && stat -c '%n %a %Y' sub run.sh sub/one.txt >> out && echo $PWD $TZ $RUNIX_COMMIT >> out && chmod +x out\n      - artifact: { upload: out, name: out }\n";
    let place = Place::new(
        "rebuild-box",
        &[
            (".runix/pipeline.yml", yaml),
            ("sub/one.txt", "one\n"),
            ("run.sh", "#!/bin/sh\necho run\n"),
        ],
        &[],
    );
    let app = place.app();
    git(&app, &["update-index", "--chmod=+x", "run.sh"]);
    git(&app, &["commit", "--quiet", "-m", "a program"]);
    let commit = git(&app, &["rev-parse", "HEAD"]);
    let date = git(&app, &["log", "-1", "--format=%ct"]);
    let _other = other(&place);
    let until = Instant::now() + Duration::from_secs(30);
    while !place.get("/api/v1/agents").1.contains("\"other\"") {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(50));
    }
    let id = place.submit(yaml, &commit, json!({}));
    let view = twice(&place, id);
    let c = comparison(&place, 2);
    assert_eq!(view["jobs"][0]["rebuilt"]["verdict"], "identical", "{c:#}");
    let file = &view["jobs"][0]["artifacts"][0]["files"][0];
    assert_eq!(file["executable"], true, "{file}");
    let text = place.get("/api/v1/pipelines/1/jobs/0/artifacts/out/out").1;
    for line in [
        format!("sub 755 {date}"),
        format!("run.sh 755 {date}"),
        format!("sub/one.txt 644 {date}"),
        format!("/workspace UTC {commit}"),
    ] {
        assert!(
            text.contains(&line),
            "{line}: {}",
            &text[text.len() - 300..]
        );
    }
}
