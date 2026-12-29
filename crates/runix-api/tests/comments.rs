//! The comment of a pull request's pipeline: written when it ends, replaced when the
//! pull request is updated, with the jobs, their durations, the failed tests, the
//! artifacts, the comparison with the branch it targets and the scans; and the decision
//! of compliance, the release policies of the server applied to it, with a stand-in OSV.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, patch};
use hmac::{Hmac, KeyInit, Mac};
use runix_runner::protocol::{self, PipelineView};
use serde_json::{Value, json};
use sha2::Sha256;

const TOKEN: &str = "comments-test-token-0123456789";
const HOOK: &str = "comments-webhook-secret-1";

type Comments = Arc<Mutex<Vec<(u64, String)>>>;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-comments-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn serve(app: axum::Router) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, app).await
            })
    });
    address
}

/// The pipelines of the server, as it tells them: why nothing comes.
fn pipelines(server: &str) -> String {
    ureq::get(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

/// The forge: the comments of pull request 1, and statuses accepted. And OSV, as it
/// answers: minimist 1.2.0 has a critical flaw.
fn forge() -> (String, Comments) {
    let comments: Comments = Arc::default();
    let app =
        axum::Router::new()
            .route(
                "/repos/acme/app/statuses/{sha}",
                axum::routing::post(|| async { axum::http::StatusCode::CREATED }),
            )
            .route(
                "/v1/querybatch",
                axum::routing::post(|Json(body): Json<Value>| async move {
                    let results: Vec<Value> = body["queries"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|q| {
                            if q["package"]["purl"] == "pkg:npm/minimist@1.2.0" {
                                json!({ "vulns": [{ "id": "GHSA-xvch-5gv4-984h" }] })
                            } else {
                                json!({})
                            }
                        })
                        .collect();
                    Json(json!({ "results": results }))
                }),
            )
            .route(
                "/v1/vulns/{id}",
                get(|UrlPath(id): UrlPath<String>| async move {
                    Json(json!({
                        "id": id,
                        "summary": "Prototype Pollution in minimist",
                        "aliases": ["CVE-2021-44906"],
                        "severity": [{ "type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H" }],
                        "affected": [{
                            "package": { "ecosystem": "npm", "name": "minimist", "purl": "pkg:npm/minimist" },
                            "ranges": [{ "type": "SEMVER", "events": [{ "introduced": "1.0.0" }, { "fixed": "1.2.6" }] }]
                        }]
                    }))
                }),
            )
            .route(
                "/repos/acme/app/issues/1/comments",
                get(|State(c): State<Comments>| async move {
                    let list: Vec<Value> = c
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(id, body)| json!({ "id": id, "body": body }))
                        .collect();
                    Json(Value::Array(list))
                })
                .post(
                    |State(c): State<Comments>, Json(body): Json<Value>| async move {
                        let mut c = c.lock().unwrap();
                        let id = 100 + c.len() as u64;
                        c.push((id, body["body"].as_str().unwrap().to_owned()));
                        (axum::http::StatusCode::CREATED, Json(json!({ "id": id })))
                    },
                ),
            )
            .route(
                "/repos/acme/app/issues/comments/{id}",
                patch(
                    |State(c): State<Comments>,
                     UrlPath(id): UrlPath<u64>,
                     Json(body): Json<Value>| async move {
                        let mut c = c.lock().unwrap();
                        let found = c.iter_mut().find(|(i, _)| *i == id).unwrap();
                        found.1 = body["body"].as_str().unwrap().to_owned();
                        Json(json!({ "id": id }))
                    },
                ),
            )
            .with_state(comments.clone());
    (serve(app), comments)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn pull_request(server: &str, forge: &str, repo: &Path, action: &str, sha: &str) -> u64 {
    let body = serde_json::to_vec(&json!({
        "action": action,
        "number": 1,
        "pull_request": {
            "number": 1,
            "comments_url": format!("{forge}/repos/acme/app/issues/1/comments"),
            "head": { "ref": "feature", "sha": sha, "repo": {
                "clone_url": repo.display().to_string(), "full_name": "acme/app" } },
            "base": { "ref": "main", "sha": "0", "repo": {
                "clone_url": repo.display().to_string(), "full_name": "acme/app" } },
        },
        "repository": { "clone_url": repo.display().to_string(), "full_name": "acme/app",
            "statuses_url": format!("{forge}/repos/acme/app/statuses/{{sha}}") },
    }))
    .unwrap();
    hook(server, "pull_request", &body)
}

/// A push to `main`, as GitHub sends it.
fn push(server: &str, forge: &str, repo: &Path, sha: &str) -> u64 {
    let body = serde_json::to_vec(&json!({
        "ref": "refs/heads/main",
        "before": "0000000000000000000000000000000000000000",
        "after": sha,
        "created": true,
        "repository": { "clone_url": repo.display().to_string(), "full_name": "acme/app",
            "statuses_url": format!("{forge}/repos/acme/app/statuses/{{sha}}") },
    }))
    .unwrap();
    hook(server, "push", &body)
}

fn hook(server: &str, event: &str, body: &[u8]) -> u64 {
    let mut mac = Hmac::<Sha256>::new_from_slice(HOOK.as_bytes()).unwrap();
    mac.update(body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut r = ureq::post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", event)
        .header("X-Hub-Signature-256", format!("sha256={signature}"))
        .header("Content-Type", "application/json")
        .send(body)
        .unwrap();
    r.body_mut().read_json::<Value>().unwrap()["pipeline"]
        .as_u64()
        .unwrap()
}

const REPORT: &str = r#"<testsuite name="app"><testcase classname="app" name="login" time="0.1"/><testcase classname="app" name="logout" time="0.2"><failure message="expected 200, got 500"/></testcase></testsuite>"#;
/// The line the other job misses, alone.
const THE_LAST_LINE: &str = "SF:src/lib.rs\nDA:1,0\nDA:2,0\nDA:3,1\nend_of_record\n";
const GREEN: &str = r#"<testsuite name="app"><testcase classname="app" name="login" time="0.1"/><testcase classname="app" name="logout" time="0.2"/></testsuite>"#;

#[test]
fn a_pull_request_keeps_one_comment_with_its_last_result() {
    let (forge, comments) = forge();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(HOOK.into()),
        data: temp(&format!("data-{}", {
            // A folder for each server: the tests run beside each other.
            static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        })),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge {
            token: Some("forge-token-for-comments".into()),
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
        },
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let server = serve(runix_api::router(config));
    let repo = temp("repo");
    let os = std::env::consts::OS;
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    push:\n      branches: [main]\n    pull_request: true\n  jobs:\n    test:\n      runner: {os}\n      steps:\n        - checkout\n        - artifact:\n            upload: report.xml\n            name: report\n            when: always\n        - run: test -f ok || {{ cp more.sarif found.sarif; cp more.json outcomes.json; cp slow.txt bench.txt; }}; test -f ok\n        - tests: report.xml\n        - coverage: lcov.info\n        - sarif: found.sarif\n        - mutants: outcomes.json\n        - measures: bench.txt\n"
        ),
    )
    .unwrap();
    std::fs::write(repo.join("report.xml"), GREEN).unwrap();
    std::fs::write(repo.join("ok"), "").unwrap();
    // As cargo-llvm-cov writes it.
    std::fs::write(
        repo.join("lcov.info"),
        "SF:src/lib.rs\nDA:1,1\nDA:2,1\nDA:3,0\nLF:3\nLH:2\nend_of_record\nSF:src/main.rs\nDA:1,3\nDA:2,1\nend_of_record\n",
    )
    .unwrap();
    // As `cargo bench` writes it: half as slow again without `ok`.
    for (file, time) in [("bench.txt", "1,000"), ("slow.txt", "1,500")] {
        let line = format!("test sum `x` ... bench:       {time} ns/iter (+/- 12)\n");
        std::fs::write(repo.join(file), line).unwrap();
    }
    // As cargo-mutants writes it: one mutant not noticed on `main`; without `ok`, the same,
    // moved, and another.
    let missed = |line: u32, change: &str| {
        json!({ "summary": "MissedMutant", "scenario": { "Mutant": { "file": "src/lib.rs",
            "name": format!("src/lib.rs:{line}:5: {change}"), "span": { "start": { "line": line } } } } })
    };
    let caught =
        json!({ "summary": "CaughtMutant", "scenario": { "Mutant": { "file": "src/lib.rs" } } });
    std::fs::write(
        repo.join("outcomes.json"),
        json!({ "outcomes": [caught, missed(3, "replace > with >=")] }).to_string(),
    )
    .unwrap();
    std::fs::write(
        repo.join("more.json"),
        json!({ "outcomes": [caught, missed(8, "replace > with >="), missed(9, "replace f with `0` @someone")] })
            .to_string(),
    )
    .unwrap();
    // One finding on `main`; without `ok`, the same, moved, and another, whose words are those
    // of whoever wrote the code.
    let finding = |line: u32, rule: &str, message: &str| {
        json!({ "ruleId": rule, "level": "error", "message": { "text": message },
            "locations": [{ "physicalLocation": { "artifactLocation": { "uri": "src/run.py" }, "region": { "startLine": line } } }] })
    };
    let sarif = |results: Value| {
        json!({ "version": "2.1.0", "runs": [{ "tool": { "driver": { "name": "Semgrep" } }, "results": results }] })
            .to_string()
    };
    std::fs::write(
        repo.join("found.sarif"),
        sarif(json!([finding(3, "shell", "a shell")])),
    )
    .unwrap();
    std::fs::write(
        repo.join("more.sarif"),
        sarif(json!([
            finding(7, "shell", "a shell"),
            finding(9, "no-eval", "eval of `x` @someone")
        ])),
    )
    .unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "green"]);
    let main = git(&repo, &["rev-parse", "HEAD"]);
    // The pull request breaks a test.
    git(&repo, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::write(repo.join("report.xml"), REPORT).unwrap();
    std::fs::remove_file(repo.join("ok")).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "--quiet", "-m", "red"]);
    let red = git(&repo, &["rev-parse", "HEAD"]);

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let wait_for = |what: &str| {
        let started = Instant::now();
        loop {
            {
                let c = comments.lock().unwrap();
                if c.len() == 1 && c[0].1.contains(what) {
                    return c[0].1.clone();
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{what}: {:?}\n{}",
                comments.lock().unwrap(),
                pipelines(&server)
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let view = |id: u64| -> PipelineView {
        ureq::get(format!("{server}{}", protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };

    // Opened before `main` has a pipeline: nothing to compare with.
    let first = pull_request(&server, &forge, &repo, "opened", &red);
    let body = wait_for("failed");
    assert!(body.starts_with("<!-- runix:app -->"), "{body}");
    assert!(
        body.contains(&format!(
            "[pipeline #{first}](https://ci.example.org/pipelines/{first})"
        )),
        "{body}"
    );
    let row = body
        .lines()
        .find(|l| l.starts_with("| test |"))
        .unwrap_or_else(|| panic!("{body}"));
    assert!(
        row.starts_with("| test | failed at step 3 (exit code 1) | ")
            && row.ends_with(" | 1 passed, 1 failed | 80.0 % (4/5 lines) |")
            && !row.contains("| – |"),
        "{row}"
    );
    assert!(
        body.contains("| Job | Result | Duration | Tests | Coverage |"),
        "{body}"
    );
    assert!(
        body.contains("- `app::logout` (test) — expected 200, got 500"),
        "{body}"
    );
    assert!(
        body.contains(&format!(
            "**Artifacts**: `report` (test, 1 file, {} B).",
            REPORT.len()
        )),
        "{body}"
    );
    assert!(
        body.contains(
            "**Changes** against `main`: 1 commit, 2 files, +1 −1\n\n- `ok` (deleted, +0 −0)\n- `report.xml` (+1 −1)\n"
        ),
        "{body}"
    );
    assert!(
        body.contains("**Compared with `main`**: no pipeline of it ended yet."),
        "{body}"
    );
    assert!(body.contains("**Scans**: no credential found"), "{body}");
    assert!(
        body.contains(
            "**Analysis of the code** (Semgrep): 2 findings: 2 high:\n\n- high · `src/run.py:7` · `a shell` (`shell`)\n- high · `src/run.py:9` · `eval of 'x' @someone` (`no-eval`)\n"
        ),
        "{body}"
    );

    assert!(
        body.contains(
            "**Mutants**: 1 of 3 mutants noticed by the tests (33.3 %), 2 not:\n\n- `src/lib.rs:8` · `replace > with >=`\n- `src/lib.rs:9` · `replace f with '0' @someone`\n"
        ),
        "{body}"
    );

    assert!(
        body.contains("**Measures**: 1 measure, nothing to compare them with yet.\n"),
        "{body}"
    );

    // `main` passes.
    let base = push(&server, &forge, &repo, &main);
    let started = Instant::now();
    while view(base).outcome.is_none() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{:?}",
            view(base).outcome
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(view(base).branch.as_deref(), Some("main"));

    // Updated, still red: compared with `main`.
    std::fs::write(repo.join("notes"), "still red").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "notes"]);
    let still = git(&repo, &["rev-parse", "HEAD"]);
    let second = pull_request(&server, &forge, &repo, "synchronize", &still);
    let body = wait_for(&format!("pipeline #{second}"));
    assert!(
        body.contains(&format!(
            "**Compared with `main`** ([pipeline #{base}](https://ci.example.org/pipelines/{base})):"
        )),
        "{body}"
    );
    assert!(
        body.contains(
            "**Changes** against `main`: 2 commits, 3 files, +2 −1\n\n- `notes` (added, +1 −0)\n"
        ),
        "{body}"
    );
    assert!(
        body.contains("- failing here, passed there: test"),
        "{body}"
    );
    assert!(
        body.contains("- tests failing here only: `app::logout`"),
        "{body}"
    );
    assert!(body.contains("- duration: "), "{body}");
    assert!(
        body.contains(
            "2 findings: 2 high; 1 that `main` does not have:\n\n- high · `src/run.py:9` · "
        ),
        "{body}"
    );
    assert!(
        body.contains("2 not; 1 not noticed that `main` does not have:\n\n- `src/lib.rs:9` · "),
        "{body}"
    );
    assert!(
        body.contains(
            "**Measures**: 1 measure; 1 worse and 0 better, by 5 % or more, than what `main` usually gives:\n\n- worse · `sum 'x'` (test): 1.50 µs, was 1 µs (+50.0 %)\n"
        ),
        "{body}"
    );
    assert!(
        body.contains("- coverage of test: 80.0 % against 80.0 %"),
        "{body}"
    );

    // Updated, green: the same results as `main`, the same comment replaced.
    std::fs::write(repo.join("report.xml"), GREEN).unwrap();
    std::fs::write(repo.join("ok"), "").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "green"]);
    let green = git(&repo, &["rev-parse", "HEAD"]);
    let third = pull_request(&server, &forge, &repo, "synchronize", &green);
    let body = wait_for(&format!("pipeline #{third}"));
    assert!(body.contains("· passed"), "{body}");
    let row = body.lines().find(|l| l.starts_with("| test |")).unwrap();
    assert!(
        row.starts_with("| test | passed | ")
            && row.ends_with(" | 2 passed | 80.0 % (4/5 lines) |"),
        "{row}"
    );
    assert!(!body.contains("Failed tests"), "{body}");
    assert!(body.contains("- jobs: the same results"), "{body}");
    assert!(
        body.contains(
            "**Changes** against `main`: 3 commits, 1 file, +1 −0\n\n- `notes` (added, +1 −0)\n"
        ),
        "{body}"
    );
    assert!(!body.contains("tests failing here only"), "{body}");
    assert!(
        body.contains("1 finding: 1 high; none that `main` does not have.\n"),
        "{body}"
    );
    assert!(
        body.contains(
            "1 measure; none changed by 5 % or more against what `main` usually gives.\n"
        ),
        "{body}"
    );
    assert_eq!(comments.lock().unwrap().len(), 1);
    let v = view(third);
    assert_eq!(v.pull_request, Some(1));
    let coverage = v.jobs[0].coverage.as_ref().expect("its coverage");
    assert_eq!(
        (coverage.covered, coverage.lines, coverage.files.len()),
        (4, 5, 2)
    );
    assert!(!body.contains("the jobs together"), "{body}");

    // A second job covers what the first does not: together, all of it.
    std::fs::write(repo.join("last.info"), THE_LAST_LINE).unwrap();
    let workflow = repo.join(".runix/pipeline.yml");
    let more = format!(
        "    more:\n      runner: {os}\n      steps:\n        - checkout\n        - coverage: last.info\n"
    );
    let text = std::fs::read_to_string(&workflow).unwrap() + &more;
    std::fs::write(&workflow, text).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "more"]);
    let more = git(&repo, &["rev-parse", "HEAD"]);
    let fourth = pull_request(&server, &forge, &repo, "synchronize", &more);
    let body = wait_for(&format!("pipeline #{fourth}"));
    assert!(
        body.contains("\n**Coverage**, the jobs together: 100.0 % (5/5 lines)\n"),
        "{body}"
    );
    let told = |id: u64| -> runix_tests::coverage::Told {
        ureq::get(format!("{server}{}", protocol::coverage(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };
    assert_eq!((told(fourth).covered, told(fourth).lines), (5, 5));
    let alone = told(third);
    assert_eq!((alone.percent, alone.files.len()), (80.0, 2));
    assert_eq!(alone.files[0].path, "src/lib.rs");
    assert_eq!(alone.files[0].missed, [(3, 3)]);

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// A CycloneDX SBOM of npm packages, each with its licence.
fn sbom(packages: &[(&str, &str, &str)]) -> String {
    let components: Vec<Value> = packages
        .iter()
        .map(|(name, version, license)| {
            json!({ "type": "library", "name": name, "version": version,
                "purl": format!("pkg:npm/{name}@{version}"),
                "licenses": [{ "license": { "id": license } }] })
        })
        .collect();
    json!({ "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1, "components": components })
        .to_string()
}

#[test]
fn the_comment_says_whether_a_release_of_the_pipeline_would_be_published() {
    let (forge, comments) = forge();
    let mut policy = runix_api::Policy {
        require_sbom: true,
        block_vulnerabilities: Some(runix_security::vulns::Severity::Critical),
        min_tests: Some(3),
        osv: forge.clone(),
        ..runix_api::Policy::default()
    };
    policy.licenses.deny = vec!["GPL-3.0-only".into()];
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: Some(HOOK.into()),
        data: temp("policy-data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy,
        forge: runix_api::Forge {
            token: Some("forge-token-for-comments".into()),
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
        },
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let server = serve(runix_api::router(config));
    let repo = temp("policy-repo");
    let os = std::env::consts::OS;
    std::fs::create_dir_all(repo.join(".runix")).unwrap();
    std::fs::write(
        repo.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - checkout\n        - tests: report.xml\n        - artifact:\n            upload: sbom.json\n            name: sbom\n"
        ),
    )
    .unwrap();
    // Two tests pass; a package has a critical flaw, another a refused licence.
    std::fs::write(repo.join("report.xml"), GREEN).unwrap();
    std::fs::write(
        repo.join("sbom.json"),
        sbom(&[
            ("minimist", "1.2.0", "MIT"),
            ("readline-gpl", "2.0.0", "GPL-3.0-only"),
        ]),
    )
    .unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "first"]);
    git(&repo, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::write(repo.join("notes"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "notes"]);
    let refused = git(&repo, &["rev-parse", "HEAD"]);

    let work = temp("policy-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-b".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let wait_for = |what: &str| {
        let started = Instant::now();
        loop {
            {
                let c = comments.lock().unwrap();
                if c.len() == 1 && c[0].1.contains(what) {
                    return c[0].1.clone();
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{what}: {:?}\n{}",
                comments.lock().unwrap(),
                pipelines(&server)
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let first = pull_request(&server, &forge, &repo, "opened", &refused);
    let body = wait_for(&format!("pipeline #{first}"));
    assert!(body.contains("· passed"), "{body}");
    assert!(
        body.contains(
            "**Compliance**: a release of this pipeline would be refused (the release policies of the server):\n\n\
             - 2 tests passed, 3 required (`tests:` steps)\n\
             - 1 package whose licence is not allowed: pkg:npm/readline-gpl@2.0.0 ("
        ),
        "{body}"
    );
    assert!(
        body.contains(
            "- 1 known vulnerability at or above critical: critical GHSA-xvch-5gv4-984h (pkg:npm/minimist@1.2.0)\n"
        ),
        "{body}"
    );
    assert!(
        body.contains(
            "**Security**: SBOM `sbom/sbom.json` (CycloneDX, 2 packages); 1 known vulnerability (OSV): 1 critical."
        ),
        "{body}"
    );

    // The flaw fixed, the licence replaced, a third test: it would be published.
    std::fs::write(
        repo.join("report.xml"),
        r#"<testsuite name="app"><testcase classname="app" name="a"/><testcase classname="app" name="b"/><testcase classname="app" name="c"/></testsuite>"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("sbom.json"),
        sbom(&[
            ("minimist", "1.2.6", "MIT"),
            ("readline", "2.0.0", "MIT"),
            // Without a version, nothing can be asked about it: said, not passed over.
            ("vague", "", "MIT"),
        ]),
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "fixed"]);
    let fixed = git(&repo, &["rev-parse", "HEAD"]);
    let second = pull_request(&server, &forge, &repo, "synchronize", &fixed);
    let body = wait_for(&format!("pipeline #{second}"));
    assert!(
        body.contains(
            "**Compliance**: a release of this pipeline would be published (the release policies of the server).\n"
        ),
        "{body}"
    );
    assert!(
        body.contains(
            "**Security**: SBOM `sbom/sbom.json` (CycloneDX, 2 packages); no known vulnerability (OSV); 1 package not covered by OSV, whose flaws are not known."
        ),
        "{body}"
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
