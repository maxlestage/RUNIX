//! The policies of the releases, with a real agent and a stand-in for OSV: no SBOM, no
//! publication; a critical vulnerability, no publication; OSV out of reach, no
//! publication; a clean SBOM, published and signed with it. An SBOM that says nothing, a
//! malicious package, a flaw in the second SBOM of a release: no publication. Then the licences allowed
//! and refused, changed while it runs: a package under a refused licence, or with none,
//! no publication; all of them allowed, published. And the thresholds of the tests:
//! too few passing tests, too few lines covered or no coverage report, no publication.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, post};
use runix_runner::protocol::{self, NewRelease, PipelineView, Release, Source, Submit, Submitted};
use serde_json::{Value, json};

const TOKEN: &str = "policy-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-policy-{name}-{}", std::process::id()));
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

/// OSV, as it answers: minimist 1.2.0 has a critical flaw; `osv-down` makes it fail.
fn osv() -> String {
    serve(
        axum::Router::new()
            .route(
                "/v1/querybatch",
                post(|Json(body): Json<Value>| async move {
                    let purls: Vec<String> = body["queries"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|q| q["package"]["purl"].as_str().unwrap().to_owned())
                        .collect();
                    if purls.iter().any(|p| p.contains("osv-down")) {
                        return Err(StatusCode::INTERNAL_SERVER_ERROR);
                    }
                    let results: Vec<Value> = purls
                        .iter()
                        .map(|p| {
                            if p == "pkg:npm/minimist@1.2.0" {
                                json!({ "vulns": [{ "id": "GHSA-xvch-5gv4-984h" }] })
                            } else if p == "pkg:npm/taken-over@5.6.1" {
                                json!({ "vulns": [{ "id": "MAL-2025-1" }] })
                            } else if p == "pkg:npm/unrated@1.0.0" {
                                json!({ "vulns": [{ "id": "GHSA-unrated" }] })
                            } else {
                                json!({})
                            }
                        })
                        .collect();
                    Ok(Json(json!({ "results": results })))
                }),
            )
            .route(
                "/v1/vulns/{id}",
                get(|Path(id): Path<String>| async move {
                    if id != "GHSA-xvch-5gv4-984h" {
                        return Json(json!({ "id": id, "summary": "Not rated" }));
                    }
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
            ),
    )
}

fn cyclonedx(purl: &str) -> String {
    json!({
        "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1,
        "components": [{ "type": "library", "name": "x", "version": "1", "purl": purl }]
    })
    .to_string()
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn call(method: &str, url: &str, body: Option<Value>) -> (u16, String) {
    let auth = format!("Bearer {TOKEN}");
    let mut r = match (method, body) {
        ("GET", _) => http().get(url).header("Authorization", &auth).call(),
        ("PUT", Some(body)) => http()
            .put(url)
            .header("Authorization", &auth)
            .send_json(body),
        (_, Some(body)) => http()
            .post(url)
            .header("Authorization", &auth)
            .send_json(body),
        (_, None) => http().post(url).header("Authorization", &auth).send_empty(),
    }
    .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

#[test]
fn a_release_is_published_only_as_the_policies_say() {
    let osv = osv();
    let data = temp("data");
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            require_sbom: true,
            block_vulnerabilities: Some(runix_security::vulns::Severity::Critical),
            osv,
            block_leaks: false,
            require_signed_artifacts: false,
            isolate_forks: false,
            public_badges: false,
            assistant: None,
            peers: Vec::new(),
            git_credentials: Vec::new(),
            ..runix_api::Policy::default()
        },
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let server = serve(runix_api::router(config));

    // A repository with the SBOMs the jobs keep.
    let repo = temp("repo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    std::fs::write(
        repo.join("critical.cdx.json"),
        cyclonedx("pkg:npm/minimist@1.2.0"),
    )
    .unwrap();
    std::fs::write(
        repo.join("down.cdx.json"),
        cyclonedx("pkg:npm/osv-down@1.0.0"),
    )
    .unwrap();
    std::fs::write(
        repo.join("clean.spdx.json"),
        json!({
            "spdxVersion": "SPDX-2.3", "SPDXID": "SPDXRef-DOCUMENT",
            "packages": [{ "SPDXID": "SPDXRef-a", "name": "left-pad", "externalRefs": [{
                "referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl",
                "referenceLocator": "pkg:npm/left-pad@1.3.0" }] }]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        repo.join("malicious.cdx.json"),
        cyclonedx("pkg:npm/taken-over@5.6.1"),
    )
    .unwrap();
    std::fs::write(
        repo.join("unrated.cdx.json"),
        cyclonedx("pkg:npm/unrated@1.0.0"),
    )
    .unwrap();
    // What a tool writes where there is nothing to read; and what `runix sbom` writes for
    // a project without a dependency.
    let empty = json!({ "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1 });
    std::fs::write(repo.join("empty.cdx.json"), empty.to_string()).unwrap();
    let none = runix_security::cyclonedx(&runix_security::Inventory {
        name: "app".into(),
        version: "1.0.0".into(),
        lockfiles: vec!["Cargo.lock".into()],
        components: Vec::new(),
        licenses: Default::default(),
    });
    std::fs::write(repo.join("none.cdx.json"), none.to_string()).unwrap();
    // With their licences, as `runix sbom --licenses` writes them.
    let licensed = |components: Value| {
        json!({ "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1, "components": components })
            .to_string()
    };
    std::fs::write(
        repo.join("refused.cdx.json"),
        licensed(json!([
            { "type": "library", "name": "left-pad", "version": "1.3.0", "purl": "pkg:npm/left-pad@1.3.0",
              "licenses": [{ "expression": "MIT" }] },
            { "type": "library", "name": "gpl-thing", "version": "1.0.0", "purl": "pkg:npm/gpl-thing@1.0.0",
              "licenses": [{ "license": { "id": "GPL-3.0-only" } }] },
            { "type": "library", "name": "bare", "version": "1.0.0", "purl": "pkg:npm/bare@1.0.0" }
        ])),
    )
    .unwrap();
    std::fs::write(
        repo.join("allowed.cdx.json"),
        licensed(json!([
            { "type": "library", "name": "left-pad", "version": "1.3.0", "purl": "pkg:npm/left-pad@1.3.0",
              "licenses": [{ "expression": "MIT" }] },
            { "type": "library", "name": "dual", "version": "2.0.0", "purl": "pkg:npm/dual@2.0.0",
              "licenses": [{ "expression": "GPL-3.0-only OR Apache-2.0" }] }
        ])),
    )
    .unwrap();
    // Three passing tests (a skipped one is not counted), 7 lines of 10 covered.
    std::fs::write(
        repo.join("junit.xml"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites>
  <testsuite name="app" tests="4" failures="0" skipped="1">
    <testcase classname="app" name="adds" time="0.01"/>
    <testcase classname="app" name="subtracts" time="0.01"/>
    <testcase classname="app" name="divides" time="0.02"/>
    <testcase classname="app" name="later" time="0"><skipped/></testcase>
  </testsuite>
</testsuites>
"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("found.sarif"),
        json!({ "version": "2.1.0", "runs": [{ "tool": { "driver": { "name": "Semgrep" } }, "results": [
            { "ruleId": "no-eval", "level": "error", "message": { "text": "eval" },
              "locations": [{ "physicalLocation": { "artifactLocation": { "uri": "src/run.py" }, "region": { "startLine": 4 } } }] },
            { "ruleId": "shell", "message": { "text": "a shell" } },
            { "ruleId": "name", "level": "note", "message": { "text": "a name" } },
        ] }] })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        repo.join("lcov.info"),
        "SF:src/lib.rs\nDA:1,1\nDA:2,1\nDA:3,1\nDA:4,1\nDA:5,1\nDA:6,1\nDA:7,1\nDA:8,0\nDA:9,0\nDA:10,0\nLF:10\nLH:7\nend_of_record\n",
    )
    .unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let os = std::env::consts::OS;
    // A pipeline that keeps `file` (or nothing) as its artifacts, done.
    let run_workflow = |workflow: String| -> u64 {
        let (code, body) = call(
            "POST",
            &format!("{server}{}", protocol::PIPELINES),
            Some(
                serde_json::to_value(Submit {
                    workflow,
                    source: source.clone(),
                    branch: None,
                    tag: None,
                    event: None,
                    approve: Vec::new(),
                    parameters: Default::default(),
                })
                .unwrap(),
            ),
        );
        assert_eq!(code, 200, "{body}");
        let id = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
        let started = Instant::now();
        loop {
            let v: PipelineView = serde_json::from_str(
                &call("GET", &format!("{server}{}", protocol::pipeline(id)), None).1,
            )
            .unwrap();
            if v.outcome.is_some() {
                return id;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let run_steps = |steps: String| -> u64 {
        run_workflow(format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n{steps}"
        ))
    };
    let run = |file: Option<&str>| -> u64 {
        run_steps(match file {
            Some(f) => format!(
                "      - checkout\n      - run: mkdir -p dist sbom && echo app > dist/app && cp {f} sbom/\n      - artifact: {{ upload: dist, name: dist }}\n      - artifact: {{ upload: sbom, name: sbom }}\n"
            ),
            None => "      - run: mkdir -p dist && echo app > dist/app\n      - artifact: { upload: dist, name: dist }\n".to_owned(),
        })
    };
    let release = |version: &str, pipeline: u64| -> Release {
        let (code, body) = call(
            "POST",
            &format!("{server}{}", protocol::RELEASES),
            Some(
                serde_json::to_value(NewRelease {
                    version: version.into(),
                    pipeline,
                    notes: None,
                    simulated: false,
                })
                .unwrap(),
            ),
        );
        assert_eq!(code, 201, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    let publish = |version: &str| {
        call(
            "POST",
            &format!("{server}{}/publish", protocol::release(version)),
            None,
        )
    };

    // No SBOM: not published.
    let r = release("1.0.0", run(None));
    assert_eq!(r.sbom, None);
    let (code, body) = publish("1.0.0");
    assert_eq!(code, 409);
    assert!(body.contains("needs an SBOM"), "{body}");

    // A critical vulnerability in its SBOM: not published, and said.
    let r = release("1.1.0", run(Some("critical.cdx.json")));
    let sbom = r.sbom.clone().expect("the SBOM found among the artifacts");
    assert_eq!(
        (sbom.format.as_str(), sbom.file.as_str(), sbom.packages),
        ("cyclonedx", "sbom/critical.cdx.json", 1)
    );
    let (code, body) = publish("1.1.0");
    assert_eq!(code, 409);
    assert!(
        body.contains("critical GHSA-xvch-5gv4-984h (pkg:npm/minimist@1.2.0)"),
        "{body}"
    );

    // OSV cannot be asked: nothing is published.
    release("1.2.0", run(Some("down.cdx.json")));
    let (code, body) = publish("1.2.0");
    assert_eq!(code, 503);
    assert!(body.contains("cannot be checked"), "{body}");

    // A clean SBOM (SPDX): published, signed with it.
    release("1.3.0", run(Some("clean.spdx.json")));
    let (code, body) = publish("1.3.0");
    assert_eq!(code, 200, "{body}");
    let published: Release = serde_json::from_str(&body).unwrap();
    let sbom = published.sbom.clone().unwrap();
    assert_eq!((sbom.format.as_str(), sbom.packages), ("spdx", 1));
    assert!(
        published
            .statement()
            .contains(&format!("sbom spdx sbom/clean.spdx.json {}", sbom.sha256))
    );
    runix_secrets::verify(
        published.signed_by.as_deref().unwrap(),
        &published.statement(),
        published.signature.as_deref().unwrap(),
    )
    .unwrap();
    // Another SBOM file would not check against the signature.
    let mut forged = published.clone();
    forged.sbom.as_mut().unwrap().sha256 = "0".repeat(64);
    assert!(
        runix_secrets::verify(
            published.signed_by.as_deref().unwrap(),
            &forged.statement(),
            published.signature.as_deref().unwrap()
        )
        .is_err()
    );

    // An SBOM that says nothing: refused, unless it names the lockfiles it was made from.
    release("1.3.1", run(Some("empty.cdx.json")));
    let (code, body) = publish("1.3.1");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("its SBOM sbom/empty.cdx.json lists no package"),
        "{body}"
    );
    release("1.3.2", run(Some("none.cdx.json")));
    let (code, body) = publish("1.3.2");
    assert_eq!(code, 200, "{body}");

    // A flaw in the second SBOM of the release.
    let r = release("1.3.3", run(Some("clean.spdx.json critical.cdx.json")));
    assert_eq!(r.assets.len(), 3);
    let (code, body) = publish("1.3.3");
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("critical GHSA-xvch-5gv4-984h"), "{body}");

    // A malicious package, which nobody rates: refused at `critical`. A flaw nobody rated
    // is not; it is at `low`.
    release("1.3.4", run(Some("malicious.cdx.json")));
    let (code, body) = publish("1.3.4");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains(
            "release 1.3.4 has 1 malicious package: malicious MAL-2025-1 (pkg:npm/taken-over@5.6.1)"
        ),
        "{body}"
    );
    release("1.3.5", run(Some("unrated.cdx.json")));
    let blocking = |level: &str| {
        let (code, body) = call(
            "PUT",
            &format!("{server}{}", protocol::POLICIES),
            Some(json!({ "block_vulnerabilities": level })),
        );
        assert_eq!(code, 200, "{body}");
    };
    blocking("low");
    let (code, body) = publish("1.3.5");
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("unknown GHSA-unrated"), "{body}");
    blocking("critical");
    let (code, body) = publish("1.3.5");
    assert_eq!(code, 200, "{body}");

    // The licences, changed while the server runs: an id it does not know as one is
    // refused, and nothing changes.
    let policies = format!("{server}{}", protocol::POLICIES);
    let (code, body) = call(
        "PUT",
        &policies,
        Some(json!({ "allow_licenses": ["MIT"], "deny_licenses": ["MIT OR GPL-3.0-only"] })),
    );
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("not an SPDX licence id"), "{body}");
    let (code, body) = call(
        "PUT",
        &policies,
        Some(json!({ "allow_licenses": ["MIT", "Apache-2.0"], "deny_licenses": ["GPL-3.0-only"] })),
    );
    assert_eq!(code, 200, "{body}");
    let now: protocol::Policies = serde_json::from_str(&call("GET", &policies, None).1).unwrap();
    assert_eq!(
        (now.allow_licenses, now.deny_licenses),
        (
            vec!["MIT".to_owned(), "Apache-2.0".to_owned()],
            vec!["GPL-3.0-only".to_owned()]
        )
    );

    // A package under a refused licence, another without one: not published, both said.
    release("1.4.0", run(Some("refused.cdx.json")));
    let (code, body) = publish("1.4.0");
    assert_eq!(code, 409, "{body}");
    for said in [
        "release 1.4.0 has 2 packages whose licence is not allowed",
        "pkg:npm/gpl-thing@1.0.0 (GPL-3.0-only: not allowed)",
        "pkg:npm/bare@1.0.0 (no SPDX licence (not in the SBOM))",
    ] {
        assert!(body.contains(said), "{said}: {body}");
    }
    assert!(!body.contains("left-pad"), "{body}");

    // All allowed (one side of an OR is enough): published.
    release("1.5.0", run(Some("allowed.cdx.json")));
    let (code, body) = publish("1.5.0");
    assert_eq!(code, 200, "{body}");

    // The licences no longer checked: the refused one is published.
    let (code, body) = call(
        "PUT",
        &policies,
        Some(json!({ "allow_licenses": [], "deny_licenses": [] })),
    );
    assert_eq!(code, 200, "{body}");
    let (code, body) = publish("1.4.0");
    assert_eq!(code, 200, "{body}");

    // The thresholds of the tests, changed while the server runs.
    let (code, body) = call("PUT", &policies, Some(json!({ "min_coverage": 101 })));
    assert_eq!(code, 400, "{body}");
    let (code, body) = call("PUT", &policies, Some(json!({ "min_tests": 4 })));
    assert_eq!(code, 200, "{body}");
    let tested = run_steps(
        "      - checkout\n      - run: mkdir -p dist sbom && echo app > dist/app && cp clean.spdx.json sbom/\n      - artifact: { upload: dist, name: dist }\n      - artifact: { upload: sbom, name: sbom }\n      - tests: junit.xml\n      - coverage: lcov.info\n      - sarif: found.sarif\n".to_owned(),
    );
    release("2.0.0", tested);
    // Three passing tests, four required.
    let (code, body) = publish("2.0.0");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains(&format!(
            "release 2.0.0: pipeline #{tested} passed 3 tests, and 4 are required"
        )),
        "{body}"
    );
    // Enough tests, but 70% of the lines covered, 80% required.
    let (code, body) = call(
        "PUT",
        &policies,
        Some(json!({ "min_tests": 3, "min_coverage": 80 })),
    );
    assert_eq!(code, 200, "{body}");
    let (code, body) = publish("2.0.0");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("covered 70.0% of its lines (7 of 10), below the 80% required"),
        "{body}"
    );
    // A pipeline without a coverage report, nor tests.
    release("2.1.0", run(Some("clean.spdx.json")));
    let (code, body) = publish("2.1.0");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("passed 0 tests, and 3 are required"),
        "{body}"
    );
    let (code, body) = call("PUT", &policies, Some(json!({ "min_tests": 0 })));
    assert_eq!(code, 200, "{body}");
    let (code, body) = publish("2.1.0");
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("has no coverage report"), "{body}");
    // Two parts of a job that ran half of the lines each: 90% together, not 50%.
    let shared = run_workflow(format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - checkout\n      - run: mkdir -p dist sbom && echo app > dist/app && cp clean.spdx.json sbom/\n      - artifact: {{ upload: dist, name: dist }}\n      - artifact: {{ upload: sbom, name: sbom }}\n  test:\n    runner: {os}\n    parallel: 2\n    steps:\n      - run: |\n          echo \"SF:$PWD/src/lib.rs\" > lcov.info\n          for n in 1 2 3 4 5 6 7 8 9 10; do\n            ran=0\n            if [ \"$RUNIX_SHARD\" = 1 ]; then test $n -gt 5 || ran=1; elif test $n -gt 5 && test $n -lt 10; then ran=1; fi\n            echo \"DA:$n,$ran\" >> lcov.info\n          done\n          echo end_of_record >> lcov.info\n      - coverage: lcov.info\n"
    ));
    release("2.2.0", shared);
    let (code, body) = publish("2.2.0");
    assert_eq!(code, 200, "{body}");
    // 70% required: published.
    let (code, body) = call("PUT", &policies, Some(json!({ "min_coverage": 70 })));
    assert_eq!(code, 200, "{body}");
    let now: protocol::Policies = serde_json::from_str(&body).unwrap();
    assert_eq!((now.min_tests, now.min_coverage), (None, Some(70)));
    // Not with a high finding in the analysis of its code, nor without an analysis.
    let block = |level: &str| {
        let (code, body) = call("PUT", &policies, Some(json!({ "block_findings": level })));
        assert_eq!(code, 200, "{body}");
    };
    block("medium");
    let (code, body) = publish("2.0.0");
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains(&format!(
            "release 2.0.0: pipeline #{tested} has 2 findings in its code at or above medium: high no-eval (src/run.py:4), medium shell"
        )),
        "{body}"
    );
    let (code, body) = call(
        "PUT",
        &policies,
        Some(json!({ "min_coverage": 0, "block_findings": "critical" })),
    );
    assert_eq!(code, 200, "{body}");
    let (code, body) = publish("2.1.0");
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("has no analysis of its code"), "{body}");
    // Nothing critical: published.
    let (code, body) = publish("2.0.0");
    assert_eq!(code, 200, "{body}");
    block("off");
    let (code, body) = publish("2.1.0");
    assert_eq!(code, 200, "{body}");

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
