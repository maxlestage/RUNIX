//! A job that signs on a real Mac: with a certificate its secrets give, in a keychain made
//! for it, of which nothing is left. The certificate is made here, for the test.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use runix_executor::{Event, Options, Outcome, Report, Single, Status, View, homes, run, run_one};
use runix_workflow::{Context, parse, plan};

/// With all that a shell, or `security`, could read its own way.
const PASSWORD: &str = r#"p"w \d 'x' $HOME"#;
const UUID: &str = "52554e49-0000-4000-8000-5349474e494e";

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-signs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ran(command: &mut Command) -> Vec<u8> {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// The OpenSSL of macOS, whose files macOS reads.
fn openssl(at: &Path, args: &[&str]) -> Vec<u8> {
    ran(Command::new("/usr/bin/openssl").args(args).current_dir(at))
}

/// The keychains of this user that the tools of Apple search.
fn searched() -> String {
    let listed = ran(Command::new("security").args(["list-keychains", "-d", "user"]));
    String::from_utf8(listed).unwrap()
}

fn go(workflow: &str, secrets: &[(&str, String)]) -> (Report, String) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut options = Options::new(folder("project"));
    for (name, value) in secrets {
        let value = runix_secrets::Value(value.clone());
        options.secrets.push(((*name).to_owned(), value));
    }
    options.on_event = Arc::new(move |event| {
        if let Event::Line { text, .. } = event {
            sink.lock().unwrap().push(text.to_string());
        }
    });
    let report = run(
        &plan(&parse(workflow).unwrap(), &Context::default()),
        &options,
    )
    .unwrap();
    let said = lines.lock().unwrap().join("\n");
    (report, said)
}

/// The same job, handed to an agent that keeps its jobs apart from its machine.
fn apart(workflow: &str, secrets: &[(&str, String)]) -> (Status, String) {
    let project = folder("apart");
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let single = Single {
        run: 1,
        pipeline: "1".into(),
        variables: Vec::new(),
        dir: project.join("logs"),
        project,
        keep: false,
        on_event: Arc::new(move |event| {
            if let Event::Line { text, .. } = event {
                sink.lock().unwrap().push(text.to_string());
            }
        }),
        secrets: (secrets.iter())
            .map(|(name, value)| ((*name).to_owned(), runix_secrets::Value(value.clone())))
            .collect(),
        cancel: Arc::default(),
        cache: None,
        source: None,
        peers: Vec::new(),
        received: Vec::new(),
        usual: Vec::new(),
        input: None,
        internal: Vec::new(),
        private: Some(View {
            hide: homes().unwrap(),
            home: homes().unwrap().into_iter().next(),
            ..View::default()
        }),
        cloned: true,
        most: runix_executor::Most::default(),
        apart: runix_executor::docker::Apart::default(),
    };
    std::fs::create_dir_all(&single.dir).unwrap();
    let plan = plan(&parse(workflow).unwrap(), &Context::default());
    let result = run_one(&plan.jobs[0], &single);
    let said = lines.lock().unwrap().join("\n");
    (result.status, said)
}

#[test]
fn a_job_signs_with_the_certificate_of_its_secrets_and_leaves_nothing() {
    let at = folder("made");
    std::fs::write(
        at.join("signer.cnf"),
        "[req]\ndistinguished_name = name\nx509_extensions = signs\nprompt = no\n[name]\nCN = RUNIX Test Signer\n[signs]\nbasicConstraints = critical,CA:false\nkeyUsage = critical,digitalSignature\nextendedKeyUsage = critical,codeSigning\n",
    )
    .unwrap();
    openssl(
        &at,
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "2",
            "-config",
            "signer.cnf",
            "-keyout",
            "key.pem",
            "-out",
            "cert.pem",
        ],
    );
    let password = format!("pass:{PASSWORD}");
    openssl(
        &at,
        &[
            "pkcs12",
            "-export",
            "-inkey",
            "key.pem",
            "-in",
            "cert.pem",
            "-out",
            "signer.p12",
            "-name",
            "signer",
            "-passout",
            &password,
        ],
    );
    // A provisioning profile is a property list, signed.
    std::fs::write(
        at.join("profile.plist"),
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>Name</key><string>Tests &amp; more</string><key>Platform</key><array><string>iOS</string></array><key>UUID</key><string>{UUID}</string></dict></plist>\n"),
    )
    .unwrap();
    openssl(
        &at,
        &[
            "smime",
            "-sign",
            "-binary",
            "-nodetach",
            "-in",
            "profile.plist",
            "-signer",
            "cert.pem",
            "-inkey",
            "key.pem",
            "-outform",
            "der",
            "-out",
            "profile.der",
        ],
    );
    let base64 = |name: &str| {
        let text = ran(Command::new("base64").arg("-i").arg(at.join(name)));
        String::from_utf8(text).unwrap()
    };
    let mut secrets = [
        ("APPLE_CERTIFICATE", base64("signer.p12")),
        ("APPLE_PASSWORD", PASSWORD.to_owned()),
        ("APPLE_PROFILE", base64("profile.der")),
    ];
    let workflow = "jobs:
  release:
    runner: macos
    signing: { certificate: APPLE_CERTIFICATE, password: APPLE_PASSWORD, profiles: [APPLE_PROFILE] }
    steps:
      - run: test -z \"$APPLE_CERTIFICATE$APPLE_PASSWORD$APPLE_PROFILE\" && echo not given
      - run: security list-keychains -d user && security find-identity
      - run: |
          echo 'int main(void) { return 0; }' | cc -x c - -o tool
          codesign --force --sign \"$RUNIX_SIGNING_IDENTITY\" tool
          codesign --display --verbose=2 tool 2>&1
          codesign --verify --verbose tool && ./tool && echo signed
      - run: ls \"$RUNIX_SIGNING_KEYCHAIN\"
      - run: ls \"HOME_OF_USER/Library/MobileDevice/Provisioning Profiles\" \"HOME_OF_USER/Library/Developer/Xcode/UserData/Provisioning Profiles\"
";
    // Kept apart, a job has another `HOME`.
    let home = homes().unwrap().remove(0);
    let workflow = &workflow.replace("HOME_OF_USER", home.to_str().unwrap());
    let before = searched();
    // One of an agent that was killed: no process has this number.
    let left = std::env::temp_dir().join("runix-signing-99999999-0");
    std::fs::create_dir_all(&left).unwrap();

    let (report, said) = go(workflow, &secrets);
    assert_eq!(report.outcome, Outcome::Passed, "{said}");
    for line in [
        "signing: RUNIX Test Signer",
        "signing: 1 keychain(s) left by an agent that was killed removed",
        &format!("signing: provisioning profile Tests & more ({UUID})"),
        "signing: in a keychain of this job alone, removed with it",
        "not given",
        "Authority=RUNIX Test Signer",
        "signed",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    assert_eq!(
        said.matches(&format!("{UUID}.mobileprovision")).count(),
        2,
        "{said}"
    );
    // The first searched, those of the user after it, as they were.
    assert!(said.contains("job.keychain-db\"\n"), "{said}");
    for keychain in before.lines() {
        assert!(said.contains(keychain.trim()), "{keychain}: {said}");
    }
    assert!(!said.contains(PASSWORD), "{said}");
    let nothing_left = || {
        assert_eq!(searched(), before);
        assert!(!left.exists());
        let mine = format!("runix-signing-{}-", std::process::id());
        for entry in std::fs::read_dir(std::env::temp_dir()).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(&mine), "{name}");
        }
        let home = std::env::home_dir().unwrap();
        for folder in ["MobileDevice", "Developer/Xcode/UserData"] {
            let folder = home.join("Library").join(folder);
            let profile = folder.join(format!("Provisioning Profiles/{UUID}.mobileprovision"));
            assert!(!profile.exists(), "{}", profile.display());
        }
    };
    nothing_left();

    // The same on an agent that keeps its jobs apart: it signs, and does not see the
    // other keychains.
    let (status, said) = apart(workflow, &secrets);
    assert_eq!(status, Status::Passed, "{said}");
    assert!(said.contains("kept apart (a Seatbelt profile)"), "{said}");
    assert!(said.contains("Authority=RUNIX Test Signer"), "{said}");
    nothing_left();

    // Another password: no step runs, and the log says why.
    secrets[1].1 = "wrong".into();
    let (report, said) = go(workflow, &secrets);
    assert_eq!(report.outcome, Outcome::Failed, "{said}");
    assert!(
        said.contains("signing: the secret APPLE_CERTIFICATE has no certificate to sign code with, and its key: its password is wrong"),
        "{said}"
    );
    assert!(!said.contains("not given"), "{said}");
    nothing_left();
    let _ = std::fs::remove_dir_all(&at);
}
