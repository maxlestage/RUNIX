//! A provenance as RUNIX signs it, checked by RUNIX and by the tools of others: openssl
//! for the key, cosign for the whole. A tool that is not on the
//! machine is said and skipped, except where `RUNIX_REQUIRE_VERIFIERS=1` (the CI).

use ed25519_dalek::{Signer, SigningKey};
use runix_provenance::*;
use sha2::Digest;
use std::path::PathBuf;
use std::process::Command;

const SOURCE: &str = "https://github.com/acme/app";
const BUILDER: &str = "https://ci.example.org/runix";

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir =
            std::env::temp_dir().join(format!("runix-provenance-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn sha256(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn statement(files: &[(&str, &[u8])], origin: Origin) -> Statement {
    let subject = files
        .iter()
        .map(|(name, bytes)| Subject {
            name: (*name).to_owned(),
            digest: Digests {
                sha256: sha256(bytes),
            },
        })
        .collect();
    let tools = serde_json::json!({ "cargo": "1.95.0", "git": "2.51.0" });
    Statement::new(
        subject,
        Predicate {
            build_definition: BuildDefinition {
                build_type: BUILD_TYPE.into(),
                external_parameters: External {
                    source: BuildSource {
                        repository: SOURCE.into(),
                        reference: Some("refs/tags/v1.2.0".into()),
                    },
                    workflow: BuildWorkflow {
                        path: ".runix/pipeline.yml".into(),
                        sha256: Some(sha256(b"workflow")),
                        origin,
                    },
                    event: "push".into(),
                    approved: vec!["deploy".into()],
                    parameters: [("target".into(), "production".into())].into(),
                },
                internal_parameters: Internal {
                    jobs: vec![BuildJob {
                        id: "build".into(),
                        result: "passed".into(),
                        tools: tools.as_object().unwrap().clone(),
                        federated: true,
                    }],
                    declared: Some(Declared {
                        branch: Some("main".into()),
                        ..Declared::default()
                    }),
                    replay_of: None,
                    reported_by_agent: vec!["jobs[].tools".into()],
                },
                resolved_dependencies: vec![Dependency {
                    uri: format!("git+{SOURCE}"),
                    digest: Resolved {
                        git_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
                        ..Default::default()
                    },
                }],
            },
            run_details: RunDetails {
                builder: Builder {
                    id: BUILDER.into(),
                    version: serde_json::json!({ "runix": "0.1.0" })
                        .as_object()
                        .unwrap()
                        .clone(),
                },
                metadata: Metadata {
                    invocation_id: format!("{BUILDER}/pipelines/12"),
                    started_on: Some("2026-12-22T10:00:00Z".into()),
                    finished_on: Some("2026-12-22T10:01:00Z".into()),
                },
            },
        },
    )
}

fn sealed(statement: &Statement, key: &SigningKey) -> Envelope {
    Envelope::of(statement, |bytes| key.sign(bytes).to_bytes().to_vec())
}

fn expected() -> Expected {
    Expected {
        source: SOURCE.into(),
        ..Expected::default()
    }
}

fn given(bytes: &[u8]) -> Given {
    Given {
        name: "app".into(),
        sha256: sha256(bytes),
    }
}

/// The published vector of DSSE v1.
#[test]
fn what_is_signed_is_as_dsse_says() {
    assert_eq!(
        encoded("http://example.com/HelloWorld", b"hello world"),
        b"DSSEv1 29 http://example.com/HelloWorld 11 hello world"
    );
}

#[test]
fn a_provenance_holds_with_its_key_and_its_files_only() {
    let made = statement(
        &[("dist/app", b"app"), ("dist/lib", b"lib")],
        Origin::Commit,
    );
    let (mine, other) = (key(1), key(2));
    let public = mine.verifying_key().to_bytes();
    let envelope = sealed(&made, &mine);

    // Alone or in a bundle, written and read again.
    for text in [
        serde_json::to_string(&envelope).unwrap() + "\n",
        envelope.bundle(&public).to_string(),
    ] {
        let read = Envelope::read(&text).unwrap();
        let (opened, by) = read
            .open(&[other.verifying_key().to_bytes(), public])
            .unwrap();
        assert_eq!((&opened, by), (&made, public));
        assert_eq!(
            check(&opened, &[given(b"lib"), given(b"app")], &expected()),
            Ok(vec!["dist/lib".into(), "dist/app".into()])
        );
    }
    // Another key, a changed payload, a changed type, another kind of statement.
    let refused = envelope
        .open(&[other.verifying_key().to_bytes()])
        .unwrap_err();
    assert!(refused.contains("does not hold"), "{refused}");
    let mut forged = made.clone();
    forged.subject[0].digest.sha256 = sha256(b"evil");
    let mut changed = envelope.clone();
    changed.payload = sealed(&forged, &other).payload;
    assert!(changed.open(&[public]).is_err());
    let mut typed = envelope.clone();
    typed.payload_type = "text/plain".into();
    assert!(typed.open(&[public]).is_err());
    let mut foreign = made.clone();
    foreign.predicate_type = "https://slsa.dev/provenance/v0.2".into();
    let refused = sealed(&foreign, &mine).open(&[public]).unwrap_err();
    assert!(refused.contains("not a SLSA provenance v1"), "{refused}");
    assert!(Envelope::read("hello").is_err());
    assert!(Envelope::read("{}").is_err());
}

#[test]
fn what_is_expected_is_compared_and_every_reason_said() {
    let made = statement(&[("dist/app", b"app")], Origin::Commit);
    let app = [given(b"app")];
    let ok = |e: Expected| assert_eq!(check(&made, &app, &e).map(|n| n.len()), Ok(1), "{e:?}");
    let no = |e: Expected, why: &str| {
        let said = check(&made, &app, &e).unwrap_err().join("\n");
        assert!(said.contains(why), "{said}");
    };
    // The same repository, however it is written.
    for source in [
        "https://github.com/acme/app.git",
        "https://GitHub.com/acme/app/",
        "https://me@github.com/acme/app",
    ] {
        ok(Expected {
            source: source.into(),
            ..expected()
        });
    }
    for source in [
        "https://github.com/acme/App",
        "https://github.com/evil/app",
        "http://github.com/acme/app",
        "",
    ] {
        no(
            Expected {
                source: source.into(),
                ..expected()
            },
            "not from",
        );
    }
    ok(Expected {
        tag: Some("v1.2.0".into()),
        commit: Some("0123456".into()),
        builder: Some(BUILDER.into()),
        ..expected()
    });
    no(
        Expected {
            tag: Some("v1.2.1".into()),
            ..expected()
        },
        "built for refs/tags/v1.2.0, not for the tag v1.2.1",
    );
    // The name of a tag is not that of a branch, nor what the caller declared.
    no(
        Expected {
            branch: Some("v1.2.0".into()),
            ..expected()
        },
        "not for the branch",
    );
    no(
        Expected {
            branch: Some("main".into()),
            ..expected()
        },
        "not for the branch",
    );
    no(
        Expected {
            commit: Some("0".into()),
            ..expected()
        },
        "not 0",
    );
    no(
        Expected {
            builder: Some("https://other.example.org".into()),
            ..expected()
        },
        "built by https://ci.example.org/runix",
    );
    // Another file; none at all; several reasons, all said.
    let said = check(
        &made,
        &[given(b"evil")],
        &Expected {
            tag: Some("v9".into()),
            ..expected()
        },
    )
    .unwrap_err();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(check(&made, &[], &expected()).is_err());

    // A workflow nobody verified is refused unless it is asked for by its name.
    for origin in [Origin::Unreferenced, Origin::Caller, Origin::Unresolved] {
        let made = statement(&[("dist/app", b"app")], origin);
        let said = check(&made, &app, &expected()).unwrap_err().join("\n");
        assert!(said.contains(origin.name()), "{said}");
        let allowed = |origins: Vec<Origin>| Expected {
            origins,
            ..expected()
        };
        assert!(check(&made, &app, &allowed(vec![origin])).is_ok());
        assert_eq!(Origin::named(origin.name()), Some(origin));
        let others = Origin::ALL.into_iter().filter(|o| *o != origin).collect();
        assert!(check(&made, &app, &allowed(others)).is_err());
    }
}

#[test]
fn a_public_key_is_read_in_pem_or_in_hexadecimal() {
    let (one, two) = (
        key(1).verifying_key().to_bytes(),
        key(2).verifying_key().to_bytes(),
    );
    let hex: String = one.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(keys(&pem(&one)), Ok(vec![one]));
    assert_eq!(keys(&hex), Ok(vec![one]));
    assert_eq!(
        keys(&format!("{}{}", pem(&two), pem(&one))),
        Ok(vec![two, one])
    );
    for wrong in [
        "",
        "hello",
        "-----BEGIN PUBLIC KEY-----\nMCow",
        "-----BEGIN PUBLIC KEY-----\nMCow\n-----END PUBLIC KEY-----\n",
        "-----BEGIN PRIVATE KEY-----\nMC4\n-----END PRIVATE KEY-----\n",
    ] {
        assert!(keys(wrong).is_err(), "{wrong}");
    }
}

/// The program `name`: that of `variable`, or the one on the PATH.
fn tool(name: &str, variable: &str) -> Option<String> {
    let program = std::env::var(variable).unwrap_or_else(|_| name.to_owned());
    if Command::new(&program).arg("version").output().is_ok() {
        return Some(program);
    }
    assert!(
        std::env::var("RUNIX_REQUIRE_VERIFIERS").is_err(),
        "{name} is not on this machine"
    );
    eprintln!("skipped: {name} is not on this machine");
    None
}

fn run(program: &str, args: &[&str], dir: &Folder) -> (bool, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(&dir.0)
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

/// The files a client gets, for `origin`: the binary, another one, the key and the
/// provenance in both forms.
fn handed(dir: &Folder, seal: &SigningKey) {
    let made = statement(
        &[("dist/app", b"app"), ("dist/lib", b"lib")],
        Origin::Commit,
    );
    let envelope = sealed(&made, seal);
    let public = key(1).verifying_key().to_bytes();
    let write = |name: &str, bytes: &[u8]| std::fs::write(dir.0.join(name), bytes).unwrap();
    write("app", b"app");
    write("lib", b"lib");
    write("evil", b"evil");
    write("runix.pem", pem(&public).as_bytes());
    write(
        "app.sigstore.json",
        envelope.bundle(&public).to_string().as_bytes(),
    );
    write(
        "app.intoto.jsonl",
        (serde_json::to_string(&envelope).unwrap() + "\n").as_bytes(),
    );
    let mut edited: serde_json::Value =
        serde_json::from_str(&envelope.bundle(&public).to_string()).unwrap();
    let mut forged = made;
    forged.subject[0].digest.sha256 = sha256(b"evil");
    edited["dsseEnvelope"]["payload"] = sealed(&forged, seal).payload.into();
    write("edited.sigstore.json", edited.to_string().as_bytes());
}

#[test]
fn openssl_reads_the_key() {
    let Some(openssl) = tool("openssl", "RUNIX_OPENSSL") else {
        return;
    };
    let dir = Folder::new("openssl");
    handed(&dir, &key(1));
    let (ok, said) = run(
        &openssl,
        &["pkey", "-pubin", "-in", "runix.pem", "-noout", "-text"],
        &dir,
    );
    assert!(ok && said.contains("ED25519"), "{said}");
}

#[test]
fn cosign_accepts_it_and_refuses_what_was_changed() {
    let Some(cosign) = tool("cosign", "RUNIX_COSIGN") else {
        return;
    };
    let dir = Folder::new("cosign");
    let verify = |file: &str, bundle: &str| {
        run(
            &cosign,
            &[
                "verify-blob-attestation",
                "--key",
                "runix.pem",
                "--bundle",
                bundle,
                "--type",
                "slsaprovenance1",
                "--insecure-ignore-tlog=true",
                file,
            ],
            &dir,
        )
    };
    handed(&dir, &key(1));
    for file in ["app", "lib"] {
        let (ok, said) = verify(file, "app.sigstore.json");
        assert!(ok && said.contains("Verified OK"), "{file}: {said}");
    }
    assert!(!verify("evil", "app.sigstore.json").0);
    assert!(!verify("evil", "edited.sigstore.json").0);
    assert!(!verify("app", "edited.sigstore.json").0);
    // Signed by another key than the one the client holds.
    handed(&dir, &key(2));
    assert!(!verify("app", "app.sigstore.json").0);
}
