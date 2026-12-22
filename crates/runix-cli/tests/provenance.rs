//! The provenance of what a pipeline built, with the real server, a real agent and real
//! repositories: what `runix verify` accepts once the server is stopped, and what it
//! refuses; what the server says of a tag nobody confirmed, of a workflow that is not that
//! of the commit, of a commit on no branch and of a repository it cannot read; what a
//! release keeps when a job runs again, and what stays over a restart. cosign judges it
//! too where it is installed (`RUNIX_REQUIRE_VERIFIERS=1`: it must be).
#![cfg(unix)]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use runix_provenance::{Envelope, Origin, Statement, keys};

const TOKEN: &str = "cli-provenance-token-0123456789";

/// `build` keeps the `version` of its commit; `lint` fails, is allowed to, and keeps a file
/// all the same.
const WORKFLOW: &str = "jobs:
  build:
    runner: linux
    steps:
      - checkout
      - run: mkdir dist && cp version dist/app && echo lib > dist/lib
      - artifact: { name: dist, upload: dist }
  lint:
    runner: linux
    needs: [build]
    allow_failure: true
    steps:
      - run: mkdir report && echo not built > report/lint
      - run: exit 1
      - artifact: { name: report, upload: report, when: always }
";

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Place {
    dir: PathBuf,
    address: String,
    server: Option<Running>,
    agent: Option<Running>,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.agent.take();
        self.server.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn runix(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .env("NO_COLOR", "1")
        .env("HOME", dir)
        .env("RUNIX_TOKEN", TOKEN)
        .env_remove("RUNIX_DATABASE_URL")
        .env_remove("RUNIX_SIGNING_KEY")
        .current_dir(dir)
        .stdin(Stdio::null());
    command
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

impl Place {
    /// A repository with [`WORKFLOW`] on `main`, a server and an agent.
    fn new(name: &str, more: &[&str]) -> Place {
        let dir = std::env::temp_dir().join(format!("runix-prov-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app/.runix")).unwrap();
        std::fs::write(dir.join("app/.runix/pipeline.yml"), WORKFLOW).unwrap();
        std::fs::write(dir.join("app/version"), "one\n").unwrap();
        git(
            &dir.join("app"),
            &["init", "--quiet", "--initial-branch=main"],
        );
        git(&dir.join("app"), &["add", "."]);
        git(&dir.join("app"), &["commit", "--quiet", "-m", "pipeline"]);
        let mut place = Place {
            dir,
            address: String::new(),
            server: None,
            agent: None,
        };
        place.start(more);
        let agent = runix(&place.dir)
            .args(["agent", "run", "--server", &place.address, "--name", "box"])
            .args(["--work", "work"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        place.agent = Some(Running(agent));
        place
    }

    fn start(&mut self, more: &[&str]) {
        let listen = match self.address.strip_prefix("http://") {
            Some(same) => same.to_owned(),
            None => "127.0.0.1:0".to_owned(),
        };
        let mut server = runix(&self.dir)
            .args(["server", "--listen", &listen, "--data", "data"])
            .args(more)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut first = String::new();
        std::io::BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut first)
            .unwrap();
        self.address = first
            .split_whitespace()
            .find(|word| word.starts_with("http://"))
            .unwrap_or_else(|| panic!("{first}"))
            .to_owned();
        self.server = Some(Running(server));
    }

    fn app(&self) -> PathBuf {
        self.dir.join("app")
    }

    fn source(&self) -> String {
        self.app().to_string_lossy().into_owned()
    }

    fn post(&self, path: &str, body: &serde_json::Value) -> (u16, serde_json::Value) {
        let mut answer = http()
            .post(format!("{}{path}", self.address))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(body)
            .unwrap();
        let text = answer.body_mut().read_to_string().unwrap();
        (
            answer.status().as_u16(),
            serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
        )
    }

    fn get(&self, path: &str) -> (u16, String) {
        let mut answer = http()
            .get(format!("{}{path}", self.address))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap(),
        )
    }

    /// Submits `workflow` at `revision`, with what else `more` says.
    fn submit(&self, workflow: &str, revision: &str, more: serde_json::Value) -> u64 {
        let mut body = serde_json::json!({
            "workflow": workflow,
            "source": { "repository": self.source(), "revision": revision },
        });
        for (name, value) in more.as_object().unwrap() {
            body[name] = value.clone();
        }
        let (code, said) = self.post("/api/v1/pipelines", &body);
        assert_eq!(code, 200, "{said}");
        said["pipeline"].as_u64().unwrap()
    }

    fn pipeline(&self, id: u64) -> serde_json::Value {
        serde_json::from_str(&self.get(&format!("/api/v1/pipelines/{id}")).1).unwrap()
    }

    /// Waits for the end of pipeline `id`, its provenance signed or not.
    fn ended(&self, id: u64) -> serde_json::Value {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            let view = self.pipeline(id);
            if !view["outcome"].is_null() {
                return view;
            }
            assert!(Instant::now() < until, "{view:#}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The provenance of pipeline `id`, or why there is none.
    fn provenance(&self, id: u64) -> Result<Statement, String> {
        self.ended(id);
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let (code, text) = self.get(&format!("/api/v1/pipelines/{id}/provenance"));
            if code == 200 {
                let (statement, _) = Envelope::read(&text).unwrap().open(&[self.key()]).unwrap();
                return Ok(statement);
            }
            assert_eq!(code, 404, "{text}");
            if !text.contains("ask again") {
                return Err(text);
            }
            assert!(Instant::now() < until, "{text}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The public key, as anybody gets it: without a token.
    fn key(&self) -> [u8; 32] {
        let mut answer = http()
            .get(format!("{}/api/v1/signing-key.pem", self.address))
            .call()
            .unwrap();
        keys(&answer.body_mut().read_to_string().unwrap()).unwrap()[0]
    }

    fn cli(&self, args: &[&str]) -> Output {
        runix(&self.dir).args(args).output().unwrap()
    }

    /// A release of pipeline `id`, published.
    fn release(&self, version: &str, id: u64) {
        for args in [
            &[
                "release",
                "create",
                "--version",
                version,
                "--pipeline",
                &id.to_string(),
            ][..],
            &["release", "publish", version],
        ] {
            let out = self.cli(&[args, &["--server", &self.address]].concat());
            assert!(out.status.success(), "{out:?}");
        }
    }

    /// `runix verify` of `file`, from this repository, with what else `more` asks.
    fn verify(&self, file: &str, more: &[&str]) -> (Option<i32>, String) {
        let source = self.source();
        let mut args = vec!["verify", file, "--source"];
        args.push(&source);
        for (option, value) in [
            ("--provenance", "app.sigstore.json"),
            ("--key", "runix.pem"),
        ] {
            if !more.contains(&option) {
                args.extend([option, value]);
            }
        }
        args.extend(more);
        let out = self.cli(&args);
        (
            out.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

#[test]
fn a_release_is_checked_with_the_server_stopped() {
    let mut place = Place::new("release", &["--builder-id", "https://acme.example/builder"]);
    let commit = git(&place.app(), &["rev-parse", "HEAD"]);
    git(&place.app(), &["tag", "-a", "v1.2.0", "-m", "1.2.0"]);
    // Asked at the tag; `main` moves on at once, and no job is of another commit.
    let id = place.submit(
        WORKFLOW,
        "v1.2.0",
        serde_json::json!({ "tag": "v1.2.0", "event": "push" }),
    );
    place.write("app/version", "two\n");
    git(&place.app(), &["commit", "--quiet", "-a", "-m", "more"]);
    let view = place.ended(id);
    assert_eq!(view["outcome"], "Passed", "{view:#}");
    assert_eq!(view["source"]["revision"], commit.as_str());
    let statement = place.provenance(id).unwrap();
    assert_eq!(statement.origin(), Origin::Commit);
    assert_eq!(statement.commit(), Some(commit.as_str()));
    assert_eq!(statement.reference(), Some("refs/tags/v1.2.0"));
    // Not the file of the job that failed.
    let names: Vec<_> = statement.subject.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["dist/app", "dist/lib"]);
    let internal = &statement.predicate.build_definition.internal_parameters;
    assert_eq!(internal.declared, None);
    assert_eq!(internal.jobs[1].result, "failed");
    assert!(internal.jobs[0].tools.contains_key("git"), "{internal:?}");

    // What a client gets: the files, their provenance beside them, and the key.
    place.release("1.2.0", id);
    let file = |name: &str| {
        let (code, text) = place.get(&format!("/registry/releases/1.2.0/{name}"));
        assert_eq!(code, 200, "{text}");
        text
    };
    assert_eq!(file("dist/app"), "one\n");
    place.write("app-1.2.0", file("dist/app"));
    place.write("lint", file("report/lint"));
    place.write("app.sigstore.json", file("provenance.sigstore.json"));
    place.write("app.intoto.jsonl", file("provenance.intoto.jsonl"));
    let pem = place.cli(&["release", "key", "--pem", "--server", &place.address]);
    place.write("runix.pem", pem.stdout);
    let hex = place.cli(&["release", "key", "--server", &place.address]);
    place.write("runix.hex", hex.stdout);
    // The same from the pipeline, by the command line.
    let number = id.to_string();
    let mut args = vec!["artifacts", "provenance", "--pipeline", &number];
    args.extend(["--output", "again.json", "--server", &place.address]);
    assert!(place.cli(&args).status.success());
    assert_eq!(
        std::fs::read_to_string(place.dir.join("again.json")).unwrap(),
        file("provenance.sigstore.json")
    );
    let other = Place::new("other", &[]);
    place.write("other.pem", runix_provenance::pem(&other.key()));
    drop(other);
    // Whatever is asked from here on, no server answers.
    place.agent.take();
    place.server.take();

    for more in [
        &[][..],
        &["--tag", "v1.2.0", "--commit", &commit[..12]],
        &["--builder", "https://acme.example/builder"],
        &["--provenance", "app.intoto.jsonl", "--key", "runix.hex"],
    ] {
        let (code, said) = place.verify("app-1.2.0", more);
        assert_eq!(code, Some(0), "{more:?}: {said}");
        assert!(said.contains("app-1.2.0 is dist/app"), "{said}");
    }
    for (more, why) in [
        (&["--tag", "v1.3.0"][..], "not for the tag v1.3.0"),
        (&["--branch", "main"], "not for the branch main"),
        (&["--commit", "0123456789"], "not 0123456789"),
        (
            &["--builder", "https://evil.example"],
            "built by https://acme.example/builder",
        ),
        (&["--key", "other.pem"], "does not hold"),
    ] {
        let (code, said) = place.verify("app-1.2.0", more);
        assert_eq!(code, Some(5), "{more:?}: {said}");
        assert!(said.contains(why), "{more:?}: {said}");
    }
    // Another repository.
    let out = place.cli(&[
        "verify",
        "app-1.2.0",
        "--source",
        "https://github.com/evil/app",
        "--provenance",
        "app.sigstore.json",
        "--key",
        "runix.pem",
    ]);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    // The file of the job that failed; a changed file; a folder with one of them.
    assert_eq!(place.verify("lint", &[]).0, Some(5));
    std::fs::create_dir(place.dir.join("both")).unwrap();
    std::fs::copy(place.dir.join("app-1.2.0"), place.dir.join("both/app")).unwrap();
    assert_eq!(place.verify("both", &[]).0, Some(0));
    place.write("both/evil", "evil");
    let (code, said) = place.verify("both", &["--json"]);
    assert_eq!(code, Some(5));
    let said: serde_json::Value = serde_json::from_str(&said).unwrap();
    assert_eq!(said["verified"], false);
    assert!(said["refused"][0].as_str().unwrap().contains("both/evil"));
    // What cannot be read is not what is refused.
    assert_eq!(place.verify("missing", &[]).0, Some(1));
    assert_eq!(place.verify("app-1.2.0", &["--key", "missing"]).0, Some(1));

    // And cosign, which knows nothing of RUNIX.
    let cosign = std::env::var("RUNIX_COSIGN").unwrap_or_else(|_| "cosign".into());
    if Command::new(&cosign).arg("version").output().is_err() {
        assert!(
            std::env::var("RUNIX_REQUIRE_VERIFIERS").is_err(),
            "no cosign"
        );
        eprintln!("skipped: cosign is not on this machine");
        return;
    }
    for (file, right) in [("app-1.2.0", true), ("lint", false), ("both/evil", false)] {
        let out = Command::new(&cosign)
            .args(["verify-blob-attestation", "--key", "runix.pem"])
            .args(["--bundle", "app.sigstore.json", "--type", "slsaprovenance1"])
            .args(["--insecure-ignore-tlog=true", file])
            .current_dir(&place.dir)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), right, "{file}: {out:?}");
    }
}

#[test]
fn what_nobody_verified_is_never_said_to_be() {
    let place = Place::new("claims", &[]);
    let app = place.app();
    let commit = git(&app, &["rev-parse", "HEAD"]);
    place.write("runix.pem", runix_provenance::pem(&place.key()));

    // The right workflow and commit, and a tag that is not in the repository.
    let id = place.submit(WORKFLOW, &commit, serde_json::json!({ "tag": "v9.9.9" }));
    let statement = place.provenance(id).unwrap();
    assert_eq!(statement.origin(), Origin::Commit);
    assert_eq!(statement.reference(), None);
    let declared = statement.predicate.build_definition.internal_parameters;
    assert_eq!(declared.declared.unwrap().tag.as_deref(), Some("v9.9.9"));
    let key = runix_artifacts::sha256_of_bytes(
        place
            .key()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .as_bytes(),
    );
    assert_eq!(
        statement.predicate.run_details.builder.id,
        format!("urn:runix:server:{key}")
    );
    // Neither with its branch in place of the tag that was asked for.
    let id = place.submit(
        WORKFLOW,
        "main",
        serde_json::json!({ "tag": "v9.9.9", "branch": "main" }),
    );
    assert_eq!(place.provenance(id).unwrap().reference(), None);
    // The branch alone is confirmed.
    let id = place.submit(WORKFLOW, "main", serde_json::json!({ "branch": "main" }));
    let statement = place.provenance(id).unwrap();
    assert_eq!(statement.reference(), Some("refs/heads/main"));

    // Another workflow than that of the commit: said, not beside its release, refused
    // unless it is asked for.
    let mine = WORKFLOW.replace("echo lib", "echo evil");
    let id = place.submit(&mine, "main", serde_json::json!({ "branch": "main" }));
    let statement = place.provenance(id).unwrap();
    assert_eq!(statement.origin(), Origin::Caller);
    assert!(statement.builder().ends_with("/unverified"));
    place.release("0.1.0", id);
    for file in ["provenance.sigstore.json", "provenance.intoto.jsonl"] {
        let (code, said) = place.get(&format!("/registry/releases/0.1.0/{file}"));
        assert_eq!(code, 404, "{said}");
        assert!(
            said.contains("the workflow is not that of the commit"),
            "{said}"
        );
    }
    let bundle = place.get(&format!(
        "/api/v1/pipelines/{id}/provenance?format=sigstore"
    ));
    place.write("app.sigstore.json", bundle.1);
    place.write("lib", place.get("/registry/releases/0.1.0/dist/lib").1);
    let (code, said) = place.verify("lib", &[]);
    assert_eq!(code, Some(5), "{said}");
    assert!(said.contains("--allow-origin caller"), "{said}");
    let (code, said) = place.verify("lib", &["--allow-origin", "caller"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(
        place.verify("lib", &["--allow-origin", "anything"]).0,
        Some(1)
    );

    // A commit in the repository, on none of its branches: as a pull request puts one.
    git(&app, &["checkout", "--quiet", "--detach"]);
    git(
        &app,
        &["commit", "--quiet", "--allow-empty", "-m", "proposed"],
    );
    let proposed = git(&app, &["rev-parse", "HEAD"]);
    git(&app, &["update-ref", "refs/pull/1/head", &proposed]);
    git(&app, &["checkout", "--quiet", "main"]);
    let id = place.submit(WORKFLOW, &proposed, serde_json::json!({ "branch": "main" }));
    let statement = place.provenance(id).unwrap();
    assert_eq!(statement.origin(), Origin::Unreferenced);
    assert_eq!(statement.reference(), None);

    // Run again as it was: said to be a replay, of the same origin.
    let (code, said) = place.post(
        &format!("/api/v1/pipelines/{id}/replay"),
        &serde_json::json!({}),
    );
    assert_eq!(code, 201, "{said}");
    let again = place
        .provenance(said["pipeline"].as_u64().unwrap())
        .unwrap();
    assert_eq!(again.origin(), Origin::Unreferenced);
    assert_eq!(
        again
            .predicate
            .build_definition
            .internal_parameters
            .replay_of,
        Some(id)
    );

    // Neither a pipeline that failed nor one that kept nothing has any.
    let id = place.submit(
        "jobs:\n  a:\n    runner: linux\n    steps: [{ run: 'exit 1' }]\n",
        "main",
        serde_json::json!({}),
    );
    assert!(place.provenance(id).unwrap_err().contains("did not pass"));
    let id = place.submit(
        "jobs:\n  a:\n    runner: linux\n    steps: [{ run: 'true' }]\n",
        "main",
        serde_json::json!({}),
    );
    assert!(
        place
            .provenance(id)
            .unwrap_err()
            .contains("kept an artifact")
    );
    // A name that would add a line to what is signed: the job fails and says why.
    let id = place.submit(
        "jobs:\n  a:\n    runner: linux\n    steps:\n      - run: \"mkdir out && touch \\\"$(printf 'out/a\\\\nb')\\\"\"\n      - artifact: { name: out, upload: out }\n",
        "main",
        serde_json::json!({}),
    );
    let view = place.ended(id);
    assert_eq!(view["outcome"], "Failed", "{view:#}");
    let log = place.get(&format!("/api/v1/pipelines/{id}/jobs/0/log")).1;
    assert!(log.contains("control character"), "{log}");
}

#[test]
fn a_repository_that_never_answers_holds_nobody() {
    let place = Place::new("silent", &[]);
    // No machine here takes its jobs: the only one would wait for the repository too.
    let elsewhere = WORKFLOW.replace("runner: linux", "runner: elsewhere");
    // It takes the connection, and says nothing.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/app.git", silent.local_addr().unwrap());
    std::thread::scope(|scope| {
        let submitted = scope.spawn(|| {
            let started = Instant::now();
            let body = serde_json::json!({
                "workflow": elsewhere,
                "source": { "repository": url, "revision": "main" },
            });
            (place.post("/api/v1/pipelines", &body), started.elapsed())
        });
        std::thread::sleep(Duration::from_secs(1));
        assert!(!submitted.is_finished());
        // A commit given whole is not waited for either.
        let started = Instant::now();
        let body = serde_json::json!({
            "workflow": elsewhere,
            "source": { "repository": url, "revision": "0123456789".repeat(4) },
        });
        let (code, said) = place.post("/api/v1/pipelines", &body);
        assert_eq!(code, 200, "{said}");
        assert!(started.elapsed() < Duration::from_secs(1));
        // The others go on meanwhile.
        let started = Instant::now();
        let id = place.submit(WORKFLOW, "main", serde_json::json!({}));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(place.provenance(id).unwrap().origin(), Origin::Commit);
        let ((code, said), took) = submitted.join().unwrap();
        assert_eq!(code, 200, "{said}");
        assert!(took < Duration::from_secs(20), "{took:?}");
        // It is there all the same, and nothing is claimed of it nor of the network.
        let view = place.pipeline(said["pipeline"].as_u64().unwrap());
        assert_eq!(view["source"]["revision"], "main", "{view:#}");
    });
}

#[test]
fn a_release_keeps_its_provenance_when_a_job_runs_again_and_after_a_restart() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let database = ["--database", postgres.url.as_str()];
    let mut place = Place::new("again", &database);
    let id = place.submit(WORKFLOW, "main", serde_json::json!({ "branch": "main" }));
    place.provenance(id).unwrap();
    let of_pipeline = |place: &Place| place.get(&format!("/api/v1/pipelines/{id}/provenance")).1;
    let of_release = |place: &Place| {
        let (code, text) = place.get("/registry/releases/1.0.0/provenance.intoto.jsonl");
        assert_eq!(code, 200, "{text}");
        text
    };
    let first = of_pipeline(&place);
    place.release("1.0.0", id);
    assert_eq!(of_release(&place), first);
    // Not in the list, where it would weigh.
    assert!(!place.get("/api/v1/releases").1.contains("\"attested\""));
    assert!(
        place
            .get("/api/v1/releases/1.0.0")
            .1
            .contains("\"attested\"")
    );

    // The job that failed runs again: the pipeline has another one, not its release.
    std::thread::sleep(Duration::from_millis(1100));
    let (code, said) = place.post(
        &format!("/api/v1/pipelines/{id}/jobs/1/retry"),
        &serde_json::json!({}),
    );
    assert!(code < 300, "{code}: {said}");
    place.provenance(id).unwrap();
    let second = of_pipeline(&place);
    assert_ne!(second, first);
    assert_eq!(of_release(&place), first);

    // The server starts again: both as they were, byte for byte.
    place.server.take();
    place.start(&database);
    assert_eq!(of_pipeline(&place), second);
    assert_eq!(of_release(&place), first);
}

/// Asks for `version` on `prod`, by a deployment (approved at once unless `waits`) or a
/// rollback, and gives its id.
fn deploy(place: &Place, version: &str, waits: bool) -> u64 {
    let (code, said) = place.post(
        "/api/v1/environments/prod/deploy",
        &serde_json::json!({ "version": version }),
    );
    assert_eq!(code, 201, "{said}");
    let id = said["deployment"]["id"].as_u64().unwrap();
    if !waits {
        approve(place, id);
    }
    id
}

fn approve(place: &Place, id: u64) {
    let (code, said) = place.post(
        &format!("/api/v1/deployments/{id}/approve"),
        &serde_json::json!({}),
    );
    assert_eq!(code, 200, "{said}");
}

/// The state of deployment `id` once it is over, and its reason.
fn over(place: &Place, id: u64) -> (String, String) {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let text = place.get(&format!("/api/v1/deployments/{id}")).1;
        let d: serde_json::Value = serde_json::from_str(&text).unwrap();
        let state = d["deployment"]["state"].as_str().unwrap().to_owned();
        if state != "running" && state != "waiting_approval" {
            let why = d["deployment"]["reason"].as_str().unwrap_or_default();
            return (state, why.to_owned());
        }
        assert!(Instant::now() < until, "{text}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Changes the releases in the database, as somebody who can write there would.
fn change(url: &str, change: impl Fn(&mut runix_runner::protocol::Release)) {
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = runix_db::Db::connect(url).await.unwrap();
        for mut release in db.releases().await.unwrap() {
            change(&mut release);
            db.save_release(&release).await.unwrap();
        }
    });
}

#[test]
fn only_a_release_signed_with_a_key_of_the_server_is_deployed() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let database = ["--database", postgres.url.as_str()];
    let mut place = Place::new("keys", &database);
    let id = place.submit(WORKFLOW, "main", serde_json::json!({ "branch": "main" }));
    place.provenance(id).unwrap();
    for version in ["1.0.0", "1.1.0"] {
        place.release(version, id);
    }
    let mut put = http()
        .put(format!("{}/api/v1/environments/prod", place.address))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({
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
    let incidents = |place: &Place| place.get("/api/v1/incidents").1;
    assert_eq!(incidents(&place).trim(), "[]");
    let verify = |place: &Place, version: &str| {
        let out = place.cli(&["release", "verify", version, "--server", &place.address]);
        (out.status.success(), format!("{out:?}"))
    };

    // The commit of a release changed while its deployment waits for an approval.
    let waiting = deploy(&place, "1.1.0", true);
    place.server.take();
    let commit = git(&place.app(), &["rev-parse", "HEAD"]);
    let evil = "0".repeat(40);
    let set = |to: &str| {
        change(&postgres.url, |r| {
            if r.version == "1.1.0" {
                r.provenance.commit = to.to_owned();
            }
        })
    };
    set(&evil);
    place.start(&database);
    approve(&place, waiting);
    let (state, why) = over(&place, waiting);
    assert_eq!(state, "failed");
    assert!(why.contains("does not hold"), "{why}");
    assert!(why.contains("nothing was deployed"), "{why}");
    assert!(
        incidents(&place).contains("refused"),
        "{}",
        incidents(&place)
    );
    place.server.take();
    set(&commit);

    // Another key: what the former one signed holds, and is deployed.
    let key = place.dir.join("data/signing.key");
    std::fs::remove_file(&key).unwrap();
    place.start(&database);
    let all = |place: &Place, more: &[&str]| {
        let out = place.cli(&[&["release", "key"], more, &["--server", &place.address]].concat());
        (
            out.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    let (ok, keys) = all(&place, &["--all"]);
    assert!(ok, "{keys}");
    let former = keys.lines().find(|l| l.ends_with(" former")).unwrap();
    let former = former.split(' ').next().unwrap().to_owned();
    let current = keys.lines().find(|l| l.ends_with(" current")).unwrap();
    let current = current.split(' ').next().unwrap().to_owned();
    let (ok, said) = verify(&place, "1.0.0");
    assert!(ok, "{said}");
    let id = deploy(&place, "1.0.0", false);
    assert_eq!(over(&place, id).0, "succeeded");
    // 1.1.0 again, so that there is a version to go back to.
    let id = deploy(&place, "1.1.0", false);
    assert_eq!(over(&place, id).0, "succeeded");

    // It was stolen: nothing it signed holds. The one in use cannot be distrusted.
    let (ok, said) = all(&place, &["--distrust", &current]);
    assert!(
        !ok && said.contains("the server signs with this key"),
        "{said}"
    );
    let (ok, said) = all(&place, &["--distrust", &former]);
    assert!(
        ok && said.contains(&format!("{former} distrusted")),
        "{said}"
    );
    let (ok, said) = verify(&place, "1.0.0");
    assert!(!ok && said.contains("distrusted"), "{said}");
    let id = deploy(&place, "1.0.0", false);
    let (state, why) = over(&place, id);
    assert_eq!(state, "failed");
    assert!(why.contains("distrusted"), "{why}");
    assert!(place.get("/api/v1/audit").1.contains("signing-key.set"));

    // A server that never knew it: refused, but going back is let through, and said.
    place.server.take();
    std::fs::remove_file(place.dir.join("data/signing-keys.pub")).unwrap();
    place.start(&database);
    let id = deploy(&place, "1.0.0", false);
    let (state, why) = over(&place, id);
    assert_eq!(state, "failed");
    assert!(why.contains(&format!("--trust-former {former}")), "{why}");
    let (code, said) = place.post("/api/v1/environments/prod/rollback", &serde_json::json!({}));
    assert!(code < 300, "{said}");
    let (state, why) = over(&place, said["deployment"]["id"].as_u64().unwrap());
    assert_eq!(state, "succeeded");
    assert!(why.contains("a key this server does not know"), "{why}");
    // Told of it, as the message says.
    assert!(all(&place, &["--trust-former", &former]).0);
    assert!(verify(&place, "1.0.0").0);
    let id = deploy(&place, "1.1.0", false);
    assert_eq!(over(&place, id), ("succeeded".into(), String::new()));
}
