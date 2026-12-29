//! The registry of the releases through a real server, a real agent and real clients:
//! a pipeline run for a Git tag, its release carrying the tag; a file attached to the
//! draft with `curl --upload-file`; the release published and signed with it; its
//! deliverables fetched with `curl` (by version and as `latest`) and checked by
//! `sha256sum -c` against its `SHA256SUMS`; the refusals; an unpublished release never
//! served again.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{
    self, AuditEntry, NewRelease, PipelineView, Release, ReleaseState, Source, Submit, Submitted,
};
use serde_json::{Value, json};

const TOKEN: &str = "deliverables-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-deliv-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(data: PathBuf) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::NONE,
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, runix_api::router(config)).await
            })
    });
    format!("http://{address}")
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn done(server: &str, id: u64) -> PipelineView {
    let started = Instant::now();
    loop {
        let v: PipelineView = http()
            .get(format!("{server}{}", protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if v.outcome.is_some() {
            return v;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn post(server: &str, path: &str, body: Value) -> (u16, String) {
    let mut r = http()
        .post(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(body)
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

/// curl, failing on an HTTP error: whether it succeeded, what it printed.
fn curl(args: &[&str]) -> (bool, String) {
    let out = Command::new("curl")
        .args(["--silent", "--show-error", "--fail-with-body"])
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

fn here(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn the_deliverables_of_a_tagged_release_are_attached_signed_and_served() {
    if !here("curl") || !here("sha256sum") {
        eprintln!("skipped: no curl or sha256sum here");
        return;
    }
    let root = temp("root");
    let server = start(root.join("data"));
    let auth = format!("Authorization: Bearer {TOKEN}");
    let viewer = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(json!({ "name": "dashboard", "role": "viewer" }))
        .unwrap()
        .body_mut()
        .read_json::<Value>()
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // A repository tagged v2.0.0, and the pipeline of that tag, built by a real agent.
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "app"]);
    git(&repo, &["tag", "v2.0.0"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&repo, &["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;
    let workflow = format!(
        "pipeline:\n  name: app\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: mkdir -p out && printf 'binary 2.0\\n' > out/app\n        - artifact: {{ upload: out, name: dist }}\n"
    );
    let work = root.join("work");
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
    let pipeline = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: source.clone(),
            branch: None,
            tag: Some("v2.0.0".into()),
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;
    let built = done(&server, pipeline);
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    assert_eq!(built.jobs[0].artifacts.len(), 1, "{built:?}");

    let (code, body) = post(
        &server,
        protocol::RELEASES,
        json!(NewRelease {
            version: "2.0.0".into(),
            pipeline,
            notes: None,
            simulated: false,
        }),
    );
    assert_eq!(code, 201, "{body}");
    let draft: Release = serde_json::from_str(&body).unwrap();
    assert_eq!(draft.provenance.tag.as_deref(), Some("v2.0.0"));

    // A file attached to the draft, with its checksum.
    let notes = root.join("NOTES.txt");
    std::fs::write(&notes, "Release notes of 2.0.0\n").unwrap();
    let notes_sha = runix_artifacts::sha256_of(&notes).unwrap();
    let url = |rest: &str| format!("{server}/registry/releases/{rest}");
    let (ok, said) = curl(&[
        "-H",
        &auth,
        "-H",
        &format!("X-Checksum-Sha256: {notes_sha}"),
        "-H",
        "X-Executable: true",
        "--upload-file",
        notes.to_str().unwrap(),
        &url("2.0.0/NOTES.txt"),
    ]);
    assert!(ok, "{said}");
    let attached: Release = serde_json::from_str(&said).unwrap();
    assert_eq!(attached.assets.len(), 2);
    assert_eq!(attached.assets[1].name(), "attached/NOTES.txt");
    assert_eq!(attached.assets[1].sha256, notes_sha);
    assert_eq!(attached.assets[1].executable, Some(true));

    // Refused: twice, a wrong checksum, a viewer, a name that is not one, no token, a
    // release that is not there.
    let put = |token: &str, extra: &[&str], to: &str| {
        let header = format!("Authorization: Bearer {token}");
        let mut args = vec!["-H", header.as_str()];
        args.extend_from_slice(extra);
        let target = url(to);
        args.extend(["--upload-file", notes.to_str().unwrap(), target.as_str()]);
        curl(&args)
    };
    let (ok, said) = put(TOKEN, &["-H", "X-Executable: 1"], "2.0.0/OTHER.txt");
    assert!(!ok);
    assert!(said.contains("`true` or `false`, not `1`"), "{said}");
    let (ok, said) = put(TOKEN, &[], "2.0.0/NOTES.txt");
    assert!(!ok);
    assert!(said.contains("never replaced"), "{said}");
    let (ok, said) = put(
        TOKEN,
        &["-H", &format!("X-Checksum-Sha256: {}", "0".repeat(64))],
        "2.0.0/OTHER.txt",
    );
    assert!(!ok);
    assert!(said.contains("it was sent with"), "{said}");
    let (ok, said) = put(&viewer, &[], "2.0.0/VIEWER.txt");
    assert!(!ok);
    assert!(said.contains("needs the `release` permission"), "{said}");
    let (ok, said) = put(TOKEN, &[], "2.0.0/.hidden");
    assert!(!ok);
    assert!(said.contains("not a name of a file"), "{said}");
    let (ok, said) = curl(&[
        "--upload-file",
        notes.to_str().unwrap(),
        &url("2.0.0/X.txt"),
    ]);
    assert!(!ok);
    assert!(said.contains("token of the server is needed"), "{said}");
    let (ok, said) = put(TOKEN, &[], "9.9.9/NOTES.txt");
    assert!(!ok);
    assert!(said.contains("no release 9.9.9"), "{said}");

    // The draft is served by its version, to be checked; nothing is `latest` yet.
    let (ok, said) = curl(&["-H", &auth, &url("2.0.0/attached/NOTES.txt")]);
    assert!(ok, "{said}");
    assert_eq!(said, "Release notes of 2.0.0\n");
    let (ok, said) = curl(&["-H", &auth, &url("latest/dist/app")]);
    assert!(!ok, "{said}");

    // Published: signed with the tag and both files.
    let (code, body) = post(
        &server,
        &format!("{}/publish", protocol::release("2.0.0")),
        json!({}),
    );
    assert_eq!(code, 200, "{body}");
    let published: Release = serde_json::from_str(&body).unwrap();
    assert_eq!(published.state, ReleaseState::Published);
    let statement = published.statement();
    assert!(statement.contains("\ntag v2.0.0\n"), "{statement}");
    assert!(
        statement.contains(&format!("{notes_sha}  attached/NOTES.txt\n")),
        "{statement}"
    );
    runix_secrets::verify(
        published.signed_by.as_deref().unwrap(),
        &statement,
        published.signature.as_deref().unwrap(),
    )
    .unwrap();
    let (ok, said) = put(TOKEN, &[], "2.0.0/LATE.txt");
    assert!(!ok);
    assert!(said.contains("never changes"), "{said}");

    // Fetched as `latest` by the viewer (as the password of Basic), and checked by
    // sha256sum against the checksums of the release.
    let fetched = root.join("fetched");
    std::fs::create_dir_all(fetched.join("dist")).unwrap();
    std::fs::create_dir_all(fetched.join("attached")).unwrap();
    let basic = format!("__token__:{viewer}");
    for (file, to) in [
        ("dist/app", "dist/app"),
        ("attached/NOTES.txt", "attached/NOTES.txt"),
        ("SHA256SUMS", "SHA256SUMS"),
    ] {
        let (ok, said) = curl(&[
            "-u",
            &basic,
            "-o",
            fetched.join(to).to_str().unwrap(),
            &url(&format!("latest/{file}")),
        ]);
        assert!(ok, "{file}: {said}");
    }
    assert_eq!(
        std::fs::read_to_string(fetched.join("dist/app")).unwrap(),
        "binary 2.0\n"
    );
    let check = Command::new("sha256sum")
        .args(["-c", "SHA256SUMS"])
        .current_dir(&fetched)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&check.stdout);
    assert!(check.status.success(), "{said}");
    assert!(
        said.contains("dist/app: OK") && said.contains("attached/NOTES.txt: OK"),
        "{said}"
    );
    let (ok, said) = curl(&["-u", &basic, "-I", &url("2.0.0/dist/app")]);
    assert!(ok, "{said}");
    assert!(
        said.to_lowercase().contains(&format!(
            "x-checksum-sha256: {}",
            built.jobs[0].artifacts[0].files[0].sha256
        )),
        "{said}"
    );

    // Listed: the tag, the files and where they are.
    let listed: Value = http()
        .get(url(""))
        .header("Authorization", format!("Bearer {viewer}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(listed[0]["version"], "2.0.0");
    assert_eq!(listed[0]["tag"], "v2.0.0");
    assert_eq!(listed[0]["commit"], source.revision.as_str());
    assert_eq!(listed[0]["files"][1]["name"], "attached/NOTES.txt");
    assert_eq!(
        listed[0]["files"][1]["url"],
        "/registry/releases/2.0.0/attached/NOTES.txt"
    );
    assert_eq!(listed[0]["files"][1]["attached"]["by"], "server");

    // Unpublished: never served again.
    let (code, body) = post(
        &server,
        &format!("{}/unpublish", protocol::release("2.0.0")),
        json!({}),
    );
    assert_eq!(code, 200, "{body}");
    for path in ["2.0.0/dist/app", "latest/dist/app"] {
        let (ok, said) = curl(&["-H", &auth, &url(path)]);
        assert!(!ok, "{path}: {said}");
    }

    // The audit trail says who attached what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=100", protocol::AUDIT))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |actor: &str, object: &str, status: u16| {
        trail.iter().any(|e| {
            e.action == "release.attach"
                && e.actor.starts_with(actor)
                && e.object.as_deref() == Some(object)
                && e.status == status
        })
    };
    assert!(
        seen("token:", "release 2.0.0 attached/NOTES.txt", 201),
        "{trail:#?}"
    );
    assert!(
        seen("token:", "release 2.0.0 attached/NOTES.txt", 409),
        "{trail:#?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
