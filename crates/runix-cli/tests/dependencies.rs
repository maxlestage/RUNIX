//! What a release depends on, read by the server itself in the lockfiles of its commit,
//! with the real server, a real agent and real repositories; a stand-in answers for OSV.
//! An old SBOM does not hide a malicious package; a release without an SBOM is given one,
//! unless a lockfile is not read; a hostile repository (links, a huge lockfile, thousands
//! of them) costs nothing but what is not read. Then a package declared malicious once
//! published: told, not deployed any more, said when it is gone back to, the same after a
//! restart from PostgreSQL. And the exceptions: until a day, by who may, in the audit.
#![cfg(unix)]

mod place;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use place::{Place, TOKEN, deploy, git, http, over};
use serde_json::{Value, json};

/// Keeps the `version` of its commit, and the SBOM it holds, if any.
const PLAIN: &str = "jobs:
  build:
    runner: linux
    steps:
      - checkout
      - run: mkdir dist && cp version dist/app && (cp bom.cdx.json dist/ || true)
      - artifact: { name: dist, upload: dist }
";

/// What the stand-in for OSV knows: the id of each package URL. `down` when it does not
/// answer.
type Known = Arc<Mutex<Option<Vec<(String, String)>>>>;

fn osv(known: Known) -> String {
    async fn batch(
        State(known): State<Known>,
        Json(body): Json<Value>,
    ) -> Result<Json<Value>, StatusCode> {
        let known = known
            .lock()
            .unwrap()
            .clone()
            .ok_or(StatusCode::BAD_GATEWAY)?;
        let queries = body["queries"].as_array().unwrap();
        let of = |q: &Value| {
            let purl = q["package"]["purl"].as_str().unwrap();
            let ids: Vec<Value> = known
                .iter()
                .filter(|(p, _)| p == purl)
                .map(|(_, id)| json!({ "id": id }))
                .collect();
            match ids.is_empty() {
                true => json!({}),
                false => json!({ "vulns": ids }),
            }
        };
        Ok(Json(
            json!({ "results": queries.iter().map(of).collect::<Vec<_>>() }),
        ))
    }
    async fn one(Path(id): Path<String>) -> Json<Value> {
        // Critical, but for the malicious packages, which have no severity.
        let score = "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H";
        Json(match id.starts_with("MAL-") {
            true => json!({ "id": id, "summary": "Malicious code" }),
            false => json!({ "id": id, "summary": "A flaw",
                "severity": [{ "type": "CVSS_V3", "score": score }] }),
        })
    }
    let app = axum::Router::new()
        .route("/v1/querybatch", post(batch))
        .route("/v1/vulns/{id}", get(one))
        .with_state(known);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await
        })
    });
    address
}

fn says(known: &Known, all: &[(&str, &str)]) {
    let all = all.iter().map(|(p, id)| (p.to_string(), id.to_string()));
    *known.lock().unwrap() = Some(all.collect());
}

/// A `package-lock.json` of these packages.
fn lock(packages: &[(&str, &str)]) -> String {
    let mut all = serde_json::Map::new();
    all.insert(String::new(), json!({}));
    for (name, version) in packages {
        let one = json!({ "version": version, "integrity": "sha512-AAAA" });
        all.insert(format!("node_modules/{name}"), one);
    }
    json!({ "lockfileVersion": 3, "packages": all }).to_string()
}

fn sbom(packages: &[(&str, &str)]) -> String {
    let components: Vec<Value> = packages
        .iter()
        .map(|(name, version)| {
            let purl = format!("pkg:npm/{name}@{version}");
            json!({ "type": "library", "name": name, "version": version, "purl": purl })
        })
        .collect();
    json!({ "bomFormat": "CycloneDX", "specVersion": "1.6", "components": components }).to_string()
}

/// Commits what is in the repository, builds it, and gives the pipeline.
fn built(place: &Place) -> u64 {
    git(&place.app(), &["add", "--all"]);
    git(
        &place.app(),
        &["commit", "--quiet", "--allow-empty", "-m", "next"],
    );
    let id = place.submit(PLAIN, "main", json!({ "branch": "main" }));
    assert_eq!(place.ended(id)["outcome"], "Passed");
    id
}

fn write(place: &Place, name: &str, text: &str) {
    let path = place.app().join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn create(place: &Place, version: &str, pipeline: u64) -> Value {
    let (code, said) = place.post(
        "/api/v1/releases",
        &json!({ "version": version, "pipeline": pipeline }),
    );
    assert_eq!(code, 201, "{said}");
    said
}

fn publish(place: &Place, version: &str) -> (u16, String) {
    let (code, said) = place.post(&format!("/api/v1/releases/{version}/publish"), &json!({}));
    (code, said.as_str().map_or(said.to_string(), str::to_owned))
}

fn release(place: &Place, version: &str) -> Value {
    serde_json::from_str(&place.get(&format!("/api/v1/releases/{version}")).1).unwrap()
}

/// `runix ARGS --server …`: whether it went well, and all it said.
fn cli(place: &Place, args: &[&str]) -> (bool, String) {
    let out = place.cli(&[args, &["--server", &place.address]].concat());
    let said = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8(said).unwrap())
}

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !is() {
        assert!(Instant::now() < end, "not within 30 s: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_release_says_what_its_commit_locks_whatever_its_sbom_says() {
    let known = Known::default();
    says(
        &known,
        &[
            ("pkg:npm/chalk@5.6.1", "MAL-2025-46969"),
            ("pkg:npm/minimist@1.2.0", "GHSA-xvch-5gv4-984h"),
        ],
    );
    let osv = osv(known.clone());
    let place = Place::new(
        "locked",
        &[(".runix/pipeline.yml", PLAIN), ("version", "one\n")],
        &[
            "--require-sbom",
            "--block-vulnerabilities",
            "critical",
            "--osv",
            &osv,
        ],
    );

    // No SBOM: the server writes one from what it read, and it does for `--require-sbom`.
    write(
        &place,
        "package-lock.json",
        &lock(&[("ms", "2.1.3"), ("@types/node", "22.0.0")]),
    );
    write(
        &place,
        "node_modules/x/package-lock.json",
        &lock(&[("chalk", "5.6.1")]),
    );
    let r = create(&place, "1.0.0", built(&place));
    let d = &r["dependencies"];
    assert_eq!(
        (&d["packages"], &d["read"]),
        (&json!(2), &json!(["package-lock.json"]))
    );
    assert_eq!(r["sbom"]["file"], "attached/sbom.cdx.json");
    assert_eq!(r["sbom"]["packages"], 2);
    let (code, said) = publish(&place, "1.0.0");
    assert_eq!(code, 200, "{said}");
    let (code, file) = place.get("/registry/releases/1.0.0/attached/sbom.cdx.json");
    assert_eq!(code, 200, "{file}");
    let file: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(file["metadata"]["component"]["name"], "app");
    assert_eq!(file["metadata"]["component"]["version"], "1.0.0");
    assert_eq!(release(&place, "1.0.0")["checked"]["findings"], json!([]));
    let (ok, said) = cli(&place, &["release", "show", "1.0.0"]);
    assert!(ok, "{said}");
    assert!(
        said.contains("dependencies: 2 packages in package-lock.json\n"),
        "{said}"
    );
    assert!(
        said.contains("checked against OSV less than an hour ago: nothing known\n"),
        "{said}"
    );
    let (ok, said) = cli(&place, &["release", "verify", "1.0.0"]);
    assert!(ok, "{said}");

    // An SBOM made before the package was added does not hide it.
    write(
        &place,
        "package-lock.json",
        &lock(&[("ms", "2.1.3"), ("chalk", "5.6.1")]),
    );
    write(&place, "bom.cdx.json", &sbom(&[("ms", "2.1.3")]));
    let r = create(&place, "1.1.0", built(&place));
    assert_eq!(r["sbom"]["file"], "dist/bom.cdx.json");
    assert_eq!(r["dependencies"]["not_in_sbom"], 1);
    assert_eq!(r["dependencies"]["missing"], json!(["pkg:npm/chalk@5.6.1"]));
    let (code, said) = publish(&place, "1.1.0");
    assert_eq!(code, 409, "{said}");
    assert!(
        said.contains("the commit of release 1.1.0 locks, and its SBOM does not say"),
        "{said}"
    );
    assert!(said.contains("MAL-2025-46969"), "{said}");
    let (ok, said) = cli(&place, &["release", "show", "1.1.0"]);
    assert!(
        ok && said.contains("not in its SBOM: 1 package (pkg:npm/chalk@5.6.1)"),
        "{said}"
    );

    // A flaw, there, may be that of another application of the repository; in the SBOM,
    // it is that of the release.
    write(
        &place,
        "package-lock.json",
        &lock(&[("ms", "2.1.3"), ("minimist", "1.2.0")]),
    );
    create(&place, "1.2.0", built(&place));
    let (code, said) = publish(&place, "1.2.0");
    assert_eq!(code, 200, "{said}");
    write(&place, "bom.cdx.json", &sbom(&[("minimist", "1.2.0")]));
    create(&place, "1.3.0", built(&place));
    let (code, said) = publish(&place, "1.3.0");
    assert_eq!(code, 409, "{said}");
    assert!(said.contains("critical GHSA-xvch-5gv4-984h"), "{said}");

    // Which releases hold it: of any version, or of one.
    let holding = |purl: &str| {
        let (ok, said) = cli(&place, &["release", "list", "--package", purl, "--json"]);
        assert!(ok, "{said}");
        let list: Vec<Value> = serde_json::from_str(&said).unwrap();
        list.iter()
            .map(|r| r["version"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(holding("pkg:npm/minimist"), ["1.3.0", "1.2.0"]);
    assert_eq!(holding("pkg:npm/chalk@5.6.1"), ["1.1.0"]);
    assert_eq!(holding("pkg:npm/chalk@5.6.2"), [""; 0]);
    // A name is not the start of another; a scope is no version.
    assert_eq!(holding("pkg:npm/mini"), [""; 0]);
    assert_eq!(holding("pkg:npm/@types/node"), ["1.0.0"]);
    assert_eq!(holding("pkg:npm/%40types/node@22.0.0"), ["1.0.0"]);
    let (ok, said) = cli(&place, &["release", "list", "--package", "chalk"]);
    assert!(!ok && said.contains("is not a package URL"), "{said}");

    // An exception: the policy lets it through, until its day.
    let (ok, said) = cli(
        &place,
        &[
            "policy",
            "except",
            "GHSA-xvch-5gv4-984h",
            "--until",
            "2020-01-31",
            "--reason",
            "x",
        ],
    );
    assert!(!ok && said.contains("is over"), "{said}");
    let except = [
        "policy",
        "except",
        "CVE-0000-1",
        "--until",
        "2999-01-31",
        "--reason",
        "not reached",
    ];
    let (ok, said) = cli(&place, &except);
    assert!(
        ok && said.contains("except                    CVE-0000-1 until 2999-01-31 (not reached)"),
        "{said}"
    );
    assert_eq!(publish(&place, "1.3.0").0, 409);
    let mut except = except;
    except[2] = "ghsa-XVCH-5gv4-984h";
    let (ok, said) = cli(&place, &except);
    assert!(ok, "{said}");
    let (code, said) = publish(&place, "1.3.0");
    assert_eq!(code, 200, "{said}");
    // It is known all the same.
    let findings = &release(&place, "1.3.0")["checked"]["findings"];
    assert_eq!(findings[0]["ids"][0], "GHSA-xvch-5gv4-984h");
    let (ok, said) = cli(&place, &["audit"]);
    assert!(ok && said.contains("2999-01-31"), "{said}");
    let (ok, said) = cli(&place, &["policy", "except", "CVE-0000-1", "--remove"]);
    assert!(ok && !said.contains("CVE-0000-1"), "{said}");
    let (ok, said) = cli(&place, &["policy", "except", "CVE-0000-1", "--remove"]);
    assert!(!ok && said.contains("has no exception"), "{said}");
    // Not by anybody.
    let (ok, said) = cli(&place, &["token", "create", "dev", "--role", "developer"]);
    assert!(ok, "{said}");
    let dev = said
        .split_whitespace()
        .find(|w| w.len() >= 32 && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .unwrap()
        .to_owned();
    let (ok, said) = cli(&place, &[&except[..], &["--token", &dev]].concat());
    assert!(!ok && said.contains("refused (403)"), "{said}");
}

#[test]
fn a_hostile_repository_only_costs_what_is_not_read() {
    let known = Known::default();
    says(&known, &[]);
    let osv = osv(known);
    let place = Place::new(
        "hostile",
        &[(".runix/pipeline.yml", PLAIN), ("version", "one\n")],
        &[
            "--require-sbom",
            "--block-vulnerabilities",
            "critical",
            "--osv",
            &osv,
        ],
    );
    let unread = |r: &Value| -> Vec<String> {
        serde_json::from_value(r["dependencies"]["unread"].clone()).unwrap_or_default()
    };

    // Links named as lockfiles lead nowhere: neither followed, nor shown.
    let secret = place.dir.join("secret");
    std::fs::write(&secret, lock(&[("the-secret", "1.0.0")])).unwrap();
    std::os::unix::fs::symlink(&secret, place.app().join("package-lock.json")).unwrap();
    std::os::unix::fs::symlink("/etc", place.app().join("etc")).unwrap();
    let r = create(&place, "1.0.0", built(&place));
    assert_eq!(r["dependencies"]["packages"], 0);
    assert_eq!(r["dependencies"]["read"], json!([]));
    assert!(!r.to_string().contains("the-secret"));
    let (code, said) = publish(&place, "1.0.0");
    assert_eq!(code, 409, "{said}");
    assert!(said.contains("needs an SBOM"), "{said}");
    std::fs::remove_file(place.app().join("package-lock.json")).unwrap();

    // One that is not read is named, and no SBOM is made that would hide it.
    write(&place, "web/package-lock.json", &lock(&[("ms", "2.1.3")]));
    write(&place, "api/package-lock.json", "{ not json");
    let huge = std::fs::File::create(place.app().join("yarn.lock")).unwrap();
    huge.set_len(200 << 20).unwrap();
    write(&place, "a line\nbreak/Cartfile.resolved", "GEM\n");
    let started = Instant::now();
    let r = create(&place, "1.1.0", built(&place));
    assert_eq!(r["dependencies"]["read"], json!(["web/package-lock.json"]));
    let all = unread(&r);
    assert_eq!(all.len(), 3, "{all:?}");
    assert_eq!(all[0], "a line?break/Cartfile.resolved");
    assert!(all[1].starts_with("api/package-lock.json ("), "{all:?}");
    assert_eq!(all[2], "yarn.lock (too large: 32 MB are read at most)");
    assert!(r["sbom"].is_null(), "{r}");
    assert!(started.elapsed() < Duration::from_secs(60));
    std::fs::remove_file(place.app().join("yarn.lock")).unwrap();
    std::fs::remove_dir_all(place.app().join("a line\nbreak")).unwrap();
    std::fs::remove_dir_all(place.app().join("api")).unwrap();

    // Ten thousand of them: the first ones, and how many are left.
    for n in 0..10_000 {
        write(
            &place,
            &format!("many/{n:05}/package-lock.json"),
            &lock(&[("ms", "2.1.3")]),
        );
    }
    let id = built(&place);
    let started = Instant::now();
    let r = create(&place, "1.2.0", id);
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    let (d, all) = (&r["dependencies"], unread(&r));
    assert_eq!(d["packages"], 1, "{d}");
    assert_eq!(d["read"].as_array().unwrap().len(), 51);
    assert_eq!(
        all[0],
        "many/00500/package-lock.json (not read: 500 are at most)"
    );
    assert_eq!(all.last().unwrap(), "and 9451 more");
    assert!(r["sbom"].is_null());

    // A repository that is gone: said, without where it was looked for.
    std::fs::remove_dir_all(place.app().join("many")).unwrap();
    let id = built(&place);
    std::fs::rename(place.app(), place.dir.join("gone")).unwrap();
    let r = create(&place, "1.3.0", id);
    assert_eq!(
        r["dependencies"]["failed"],
        "the repository could not be read"
    );
}

#[test]
fn a_package_declared_malicious_later_is_told_and_not_deployed() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let known = Known::default();
    says(&known, &[]);
    let osv = osv(known.clone());
    let options = [
        "--database",
        postgres.url.as_str(),
        "--block-vulnerabilities",
        "critical",
        "--osv",
        &osv,
        "--recheck-every",
        "1s",
    ];
    let mut place = Place::new(
        "later",
        &[(".runix/pipeline.yml", PLAIN), ("version", "one\n")],
        &options,
    );
    for (version, chalk) in [("1.0.0", "5.6.1"), ("1.1.0", "5.6.2")] {
        write(&place, "package-lock.json", &lock(&[("chalk", chalk)]));
        place.release(version, built(&place));
    }
    let mut put = http()
        .put(format!("{}/api/v1/environments/prod", place.address))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(json!({
            "name": "prod", "strategy": "rolling", "instances": 1, "runner": "linux",
            "deploy": "cat version", "approval": true, "published_only": true,
        }))
        .unwrap();
    let said = put.body_mut().read_to_string().unwrap();
    assert!(put.status().is_success(), "{said}");
    for version in ["1.0.0", "1.1.0"] {
        let id = deploy(&place, version, false);
        assert_eq!(over(&place, id).0, "succeeded", "{version}");
    }
    // Neither the first check nor the next ones find anything.
    let checked = |place: &Place| release(place, "1.0.0")["checked"].clone();
    let first = checked(&place)["at"].as_u64().unwrap();
    until("checked again", || {
        checked(&place)["at"].as_u64().unwrap() > first
    });
    let told = |place: &Place| -> Vec<Value> {
        serde_json::from_str(&place.get("/api/v1/notifications?event=security").1).unwrap()
    };
    assert_eq!(told(&place), Vec::<Value>::new());

    // Declared malicious: told once, with the version that holds it.
    says(&known, &[("pkg:npm/chalk@5.6.1", "MAL-2025-46969")]);
    until("told", || !told(&place).is_empty());
    let since = checked(&place)["findings"][0]["since"].clone();
    let at = checked(&place)["at"].as_u64().unwrap();
    until("checked again", || {
        checked(&place)["at"].as_u64().unwrap() > at
    });
    let all = told(&place);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0]["title"], "release 1.0.0: a malicious package");
    assert_eq!(
        all[0]["text"],
        "malicious MAL-2025-46969 (pkg:npm/chalk@5.6.1)"
    );
    assert_eq!(checked(&place)["findings"][0]["since"], since);
    let (ok, said) = cli(&place, &["release", "show", "1.0.0"]);
    assert!(
        ok && said.contains("MALICIOUS pkg:npm/chalk@5.6.1 MAL-2025-46969\n"),
        "{said}"
    );
    let (ok, said) = cli(&place, &["release", "list", "--package", "pkg:npm/chalk"]);
    assert!(
        ok && said.contains("runs on prod") && said.contains("2 releases with"),
        "{said}"
    );

    // OSV does not answer any more: what it said stays, with its date.
    *known.lock().unwrap() = None;
    std::thread::sleep(Duration::from_millis(1500));
    let kept = checked(&place);
    assert_eq!(kept["findings"][0]["ids"][0], "MAL-2025-46969");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(checked(&place), kept);

    // Not deployed any more, and the same after a restart.
    let refused = |place: &Place| {
        let id = deploy(place, "1.0.0", false);
        let (state, why) = over(place, id);
        assert_eq!(state, "failed", "{why}");
        assert!(
            why.contains("holds a malicious package: pkg:npm/chalk@5.6.1 (MAL-2025-46969)"),
            "{why}"
        );
        assert!(why.contains("nothing was deployed"), "{why}");
    };
    refused(&place);
    place.server.take();
    place.start(&options);
    refused(&place);
    // What was known before the restart is still there, with its date, and not told again,
    // though checked again since.
    let at = checked(&place)["at"].as_u64().unwrap();
    says(&known, &[("pkg:npm/chalk@5.6.1", "MAL-2025-46969")]);
    until("checked again", || {
        checked(&place)["at"].as_u64().unwrap() > at
    });
    assert_eq!(told(&place), all);

    // Gone back to: let through, and said.
    let (code, said) = place.post("/api/v1/environments/prod/rollback", &json!({}));
    assert_eq!(code, 200, "{said}");
    let last = said["deployment"]["id"].as_u64().unwrap();
    let (state, why) = over(&place, last);
    assert_eq!(state, "succeeded", "{why}");
    assert!(why.contains("holds a malicious package"), "{why}");
    let incidents = place.get("/api/v1/incidents").1;
    assert!(
        incidents.contains("holds a malicious package"),
        "{incidents}"
    );

    // Accepted, by its own id: deployed again.
    let id = deploy(&place, "1.1.0", false);
    assert_eq!(over(&place, id).0, "succeeded");
    let (ok, said) = cli(
        &place,
        &[
            "policy",
            "except",
            "MAL-2025-46969",
            "--until",
            "2999-01-31",
            "--reason",
            "a false alarm",
        ],
    );
    assert!(ok, "{said}");
    let id = deploy(&place, "1.0.0", false);
    assert_eq!(over(&place, id).0, "succeeded");
}
