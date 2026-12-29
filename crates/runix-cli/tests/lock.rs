//! `runix lock`, with the binary, real downloads, and a real registry (that of a RUNIX
//! server) whose tag moves: what a commit locks is what its jobs get.
#![cfg(unix)]

mod place;

use std::path::Path;
use std::process::Command;

use place::{Place, TOKEN, git, runix};

fn said(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = runix(dir).args(args).output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

const LOCK: &str = ".runix/lock.toml";

#[test]
fn a_project_gets_the_toolchains_it_locks_and_no_other() {
    let dir = std::env::temp_dir().join(format!("runix-cli-lock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    let workflow = |go: &str| {
        std::fs::write(
            dir.join(".runix/pipeline.yml"),
            format!(
                "jobs:\n  build:\n    runner: linux\n    toolchains: {{ go: \"{go}\" }}\n    cache: {{ inputs: [src.txt] }}\n    steps:\n      - run: go version\n"
            ),
        )
        .unwrap();
    };
    workflow("1.23");
    std::fs::write(dir.join("src.txt"), "one").unwrap();
    let (ok, text) = said(&dir, &["lock", "--check"]);
    assert!(
        !ok && text.contains("there is no .runix/lock.toml"),
        "{text}"
    );
    let (ok, text) = said(&dir, &["lock"]);
    assert!(ok && text.contains("go 1.23 → 1.23."), "{text}");
    assert!(
        text.contains("linux-arm64, linux-x86_64, macos-arm64, macos-x86_64"),
        "{text}"
    );
    let first = std::fs::read_to_string(dir.join(LOCK)).unwrap();
    let (ok, text) = said(&dir, &["lock", "--check"]);
    assert!(ok, "{text}");
    let (ok, text) = said(&dir, &["lock"]);
    assert!(ok && text.contains("up to date"), "{text}");

    // An earlier version locked: the one its jobs get, that `runix lock` leaves as it is.
    workflow("1.23.4");
    assert!(said(&dir, &["lock"]).0);
    let old = std::fs::read_to_string(dir.join(LOCK))
        .unwrap()
        .replace("wanted = \"1.23.4\"", "wanted = \"1.23\"");
    workflow("1.23");
    std::fs::write(dir.join(LOCK), &old).unwrap();
    let (ok, text) = said(&dir, &["lock"]);
    assert!(ok && text.contains("up to date"), "{text}");
    let (ok, text) = said(&dir, &["pipeline", "run"]);
    assert!(ok && text.contains("go version go1.23.4 "), "{text}");
    assert!(text.contains(" · locked"), "{text}");
    // Nothing changed: its result is used again.
    let (ok, text) = said(&dir, &["pipeline", "run"]);
    assert!(ok && text.contains("reused"), "{text}");
    // Another compiler: it is not.
    let (ok, text) = said(&dir, &["lock", "--update", "go"]);
    assert!(ok && text.contains("(was 1.23.4)"), "{text}");
    assert_eq!(std::fs::read_to_string(dir.join(LOCK)).unwrap(), first);
    let (ok, text) = said(&dir, &["pipeline", "run"]);
    assert!(
        ok && !text.contains("reused") && text.contains("go version go1.23."),
        "{text}"
    );
    assert!(!text.contains("go1.23.4 "), "{text}");

    // What it does not hold does not start.
    workflow("1.24");
    let (ok, text) = said(&dir, &["pipeline", "run"]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("toolchain go 1.24 is not in .runix/lock.toml: run `runix lock`"),
        "{text}"
    );
    assert!(!text.contains("go version go"), "{text}");
    let (ok, text) = said(&dir, &["lock", "--check"]);
    assert!(
        !ok && text.contains("toolchain go 1.23 is in .runix/lock.toml, and no job"),
        "{text}"
    );
    let (ok, text) = said(&dir, &["lock", "--update", "node"]);
    assert!(!ok && text.contains("no job asks for `node`"), "{text}");
    workflow("1.23");
    // Nor an archive that is not the one locked.
    let digit = |c: &str| if c == "0" { "1" } else { "0" };
    let wrong: String = first
        .lines()
        .map(|l| match l.split_once(" = \"") {
            Some((name, sum)) if name.starts_with("linux") || name.starts_with("macos") => {
                format!("{name} = \"{}{}\n", digit(&sum[..1]), &sum[1..])
            }
            _ => format!("{l}\n"),
        })
        .collect();
    std::fs::write(dir.join(LOCK), wrong).unwrap();
    let (ok, text) = said(&dir, &["pipeline", "run"]);
    assert!(!ok && text.contains("not the one asked for"), "{text}");
    // Nor a lock that is not a file of the repository, nor one of something else.
    std::fs::write(dir.join("elsewhere"), &first).unwrap();
    std::fs::remove_file(dir.join(LOCK)).unwrap();
    std::os::unix::fs::symlink("../elsewhere", dir.join(LOCK)).unwrap();
    let (ok, text) = said(&dir, &["pipeline", "run"]);
    assert!(
        !ok && text.contains("not a file `runix lock` wrote"),
        "{text}"
    );
    std::fs::remove_file(dir.join(LOCK)).unwrap();
    std::fs::write(
        dir.join(LOCK),
        first.replace(
            "[toolchain.sha256]",
            "url = \"https://example.org/go\"\n[toolchain.sha256]",
        ),
    )
    .unwrap();
    let (ok, text) = said(&dir, &["pipeline", "run"]);
    assert!(!ok && text.contains(".runix/lock.toml, line "), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn docker(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("docker")
        .env("HOME", dir)
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// Removed when dropped.
struct Images<'a>(&'a Path, Vec<String>);

impl Drop for Images<'_> {
    fn drop(&mut self) {
        for image in &self.1 {
            docker(self.0, &["image", "rm", "--force", image]);
        }
    }
}

#[test]
fn an_image_whose_tag_moves_stays_the_one_the_commit_locks() {
    if !Command::new("docker")
        .arg("info")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipped: no Docker here");
        return;
    }
    let place = Place::new("lock", &[(".runix/pipeline.yml", "jobs: {}\n")], &[]);
    let registry = place.address.strip_prefix("http://").unwrap();
    let image = format!("{registry}/lock/tools:1");
    let app = place.app();
    let mut made = Images(&place.dir, vec![image.clone()]);
    // Its docker commands, and the agent's, are signed in to the registry.
    let (ok, text) = docker(
        &place.dir,
        &[
            "login",
            "--username",
            "runix",
            "--password",
            TOKEN,
            registry,
        ],
    );
    assert!(ok, "{text}");
    let publish = |says: &str| {
        let context = place.dir.join(format!("image-{says}"));
        std::fs::create_dir_all(&context).unwrap();
        std::fs::write(
            context.join("Dockerfile"),
            format!("FROM alpine:3\nRUN echo {says} > /which\n"),
        )
        .unwrap();
        let (ok, text) = docker(
            &place.dir,
            &[
                "build",
                "--quiet",
                "--tag",
                &image,
                context.to_str().unwrap(),
            ],
        );
        assert!(ok, "{text}");
        let (ok, text) = docker(&place.dir, &["push", "--quiet", &image]);
        assert!(ok, "{text}");
        // As a machine that never had it.
        docker(&place.dir, &["image", "rm", "--force", &image]);
    };
    publish("first");
    let workflow = format!(
        "jobs:\n  build:\n    runner: linux\n    container: {image}\n    steps:\n      - run: echo \"it is the $(cat /which)\" | tee it.txt\n      - artifact: {{ upload: it.txt, name: it }}\n"
    );
    std::fs::write(app.join(".runix/pipeline.yml"), &workflow).unwrap();
    // `runix` of the user, with the same sign-in.
    let lock = |args: &[&str]| {
        let out = runix(&app)
            .env("HOME", &place.dir)
            .arg("lock")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        std::fs::read_to_string(app.join(LOCK)).unwrap()
    };
    let locked = lock(&[]);
    let digest = locked
        .lines()
        .find_map(|l| l.strip_prefix("digest = \""))
        .unwrap()
        .trim_end_matches('"')
        .to_owned();
    git(&app, &["add", "."]);
    git(&app, &["commit", "--quiet", "-m", "locked"]);
    let with = git(&app, &["rev-parse", "HEAD"]);
    git(&app, &["rm", "--quiet", LOCK]);
    git(&app, &["commit", "--quiet", "-m", "not locked"]);
    let without = git(&app, &["rev-parse", "HEAD"]);
    publish("second");

    let run = |revision: &str| {
        let id = place.submit(&workflow, revision, serde_json::json!({}));
        let view = place.ended(id);
        let log = place.get(&format!("/api/v1/pipelines/{id}/jobs/0/log")).1;
        assert_eq!(view["outcome"], "Passed", "{view:#}\n{log}");
        (id, view["jobs"][0]["images"].clone(), log)
    };
    let (id, images, log) = run(&with);
    assert!(log.contains("it is the first"), "{log}");
    assert_eq!(
        images,
        serde_json::json!([{ "name": image, "digest": digest, "locked": true }])
    );
    // Without a lock: the tag as it is that day, whose digest is kept.
    let (_, images, log) = run(&without);
    assert!(log.contains("it is the second"), "{log}");
    let now = images[0]["digest"].as_str().unwrap();
    assert!(now.starts_with("sha256:") && now != digest, "{images}");
    assert_eq!(images[0]["locked"], serde_json::Value::Null);

    // The provenance names it, and the page of the job.
    let statement = place.provenance(id).unwrap();
    let hex = digest.strip_prefix("sha256:").unwrap();
    let resolved = &statement.predicate.build_definition.resolved_dependencies;
    let one = resolved
        .iter()
        .find(|d| d.digest.sha256.as_deref() == Some(hex))
        .unwrap_or_else(|| panic!("{resolved:?}"));
    assert_eq!(
        one.uri,
        format!("pkg:docker/lock/tools@sha256:{hex}?repository_url={registry}&tag=1")
    );
    assert_eq!(statement.commit(), Some(with.as_str()));

    // `--update` takes the one of the day.
    std::fs::write(app.join(LOCK), &locked).unwrap();
    assert_eq!(lock(&[]), locked);
    assert_eq!(lock(&["--update", &image]), locked.replace(&digest, now));

    // The tag moves again, while the machine still has what it was: an agent asks.
    publish("third");
    let by_digest = |digest: &str| format!("{registry}/lock/tools@{digest}");
    made.1.extend([by_digest(&digest), by_digest(now)]);
    for args in [
        vec!["pull", "--quiet", &by_digest(now)],
        vec!["tag", &by_digest(now), &image],
    ] {
        let (ok, text) = docker(&place.dir, &args);
        assert!(ok, "{text}");
    }
    let (_, images, log) = run(&without);
    assert!(log.contains("it is the third"), "{log}");
    assert!(
        log.contains(": its tag moved, this is the new one"),
        "{log}"
    );
    let third = images[0]["digest"].as_str().unwrap();
    assert!(third != digest && third != now, "{images}");
    made.1.push(by_digest(third));
    // Nothing new: nothing said, the locked one never asked.
    for revision in [&without, &with] {
        let (_, _, log) = run(revision);
        assert!(
            !log.contains("moved") && !log.contains("docker pull"),
            "{log}"
        );
    }
}
