//! A company signs its machines with an authority of its own: with the bundle that
//! `SSL_CERT_FILE` names, the server trusts them (a webhook, a mail server), and a command
//! trusts the server; without it, nobody.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TOKEN: &str = "cli-trust-token-0123456789";

/// A program, stopped at the end of the test.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `ca.pem`, and the certificate of this machine it signed (`cert.pem`, `key.pem`).
fn certificates(dir: &Path) {
    let authority = rcgen::KeyPair::generate().unwrap();
    let mut root = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    root.distinguished_name
        .push(rcgen::DnType::CommonName, "The authority of a company");
    let key = rcgen::KeyPair::generate().unwrap();
    let names = vec!["127.0.0.1".to_owned(), "localhost".to_owned()];
    let signed = rcgen::CertificateParams::new(names)
        .unwrap()
        .signed_by(&key, &rcgen::Issuer::from_params(&root, &authority))
        .unwrap();
    for (name, text) in [
        ("ca.pem", root.self_signed(&authority).unwrap().pem()),
        ("cert.pem", signed.pem()),
        ("key.pem", key.serialize_pem()),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
}

/// What was said to a machine of the company.
type Heard = Arc<Mutex<Vec<String>>>;

/// A machine of the company, over TLS: a mail server, or one that takes webhooks. Its port.
fn machine(dir: &Path, mail: bool, heard: &Heard) -> u16 {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_file(dir.join("cert.pem")).unwrap()],
            PrivateKeyDer::from_pem_file(dir.join("key.pem")).unwrap(),
        )
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Arc::clone(heard);
    std::thread::spawn(move || {
        for wire in listener.incoming().flatten() {
            let tls = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut wire = BufReader::new(rustls::StreamOwned::new(tls, wire));
            // Who does not trust it hangs up.
            let _ = if mail {
                take_mail(&mut wire, &heard)
            } else {
                take_webhook(&mut wire, &heard)
            };
        }
    });
    port
}

fn take_webhook<T: Read + Write>(wire: &mut BufReader<T>, heard: &Heard) -> std::io::Result<()> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        wire.read_line(&mut line)?;
        let line = line.trim_end().to_lowercase();
        if let Some(n) = line.strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
        if line.is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    wire.read_exact(&mut body)?;
    let said = String::from_utf8(body).unwrap();
    heard.lock().unwrap().push(format!("webhook {said}"));
    wire.get_mut()
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
    wire.get_mut().flush()
}

fn take_mail<T: Read + Write>(wire: &mut BufReader<T>, heard: &Heard) -> std::io::Result<()> {
    let mut answer = "220 mail\r\n";
    loop {
        wire.get_mut().write_all(answer.as_bytes())?;
        wire.get_mut().flush()?;
        let mut line = String::new();
        if wire.read_line(&mut line)? == 0 {
            return Ok(());
        }
        answer = "250 ok\r\n";
        if line.trim_end() == "DATA" {
            wire.get_mut().write_all(b"354 go on\r\n")?;
            wire.get_mut().flush()?;
            let mut letter = String::new();
            while !letter.ends_with("\r\n.\r\n") {
                wire.read_line(&mut letter)?;
            }
            heard.lock().unwrap().push(format!("mail {letter}"));
        }
    }
}

#[test]
fn the_machines_of_a_company_are_trusted_with_its_own_authority() {
    let dir = std::env::temp_dir().join(format!("runix-trusted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app/.runix")).unwrap();
    certificates(&dir);
    let heard = Heard::default();
    let (web, mail) = (machine(&dir, false, &heard), machine(&dir, true, &heard));
    std::fs::write(
        dir.join("notify.yml"),
        format!(
            "channels:\n  - kind: webhook\n    url: https://localhost:{web}/hook\n    events: [cancelled]\n  - kind: email\n    url: smtps://localhost:{mail}\n    from: ci@example.org\n    to: [team@example.org]\n    events: [cancelled]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("app/.runix/pipeline.yml"),
        "pipeline:\n  name: app\n  jobs:\n    a:\n      runner: linux\n      steps:\n        - run: echo a\n",
    )
    .unwrap();
    let app = dir.join("app");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);

    // The authority of the company, then a file that is not there: the public ones.
    for (bundle, trusted) in [("ca.pem", true), ("nowhere.pem", false)] {
        let runix = |args: &[&str], bundle: &str| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
            command
                .args(args)
                .current_dir(&app)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .env("SSL_CERT_FILE", dir.join(bundle))
                .env_remove("RUNIX_TLS_CA")
                .env_remove("RUNIX_DATABASE_URL")
                .env("NO_PROXY", "localhost,127.0.0.1");
            command
        };
        let data = dir.join(format!("data-{trusted}"));
        let mut server = Running(
            runix(&["server", "--listen", "127.0.0.1:0"], bundle)
                .args(["--tls-cert", "../cert.pem", "--tls-key", "../key.pem"])
                .args(["--notify", "../notify.yml", "--data"])
                .arg(&data)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut said = BufReader::new(server.0.stdout.take().unwrap());
        let mut first = String::new();
        said.read_line(&mut first).unwrap();
        std::thread::spawn(move || std::io::copy(&mut said, &mut std::io::sink()));
        let address = first
            .split_whitespace()
            .find(|w| w.starts_with("https://"))
            .unwrap_or_else(|| panic!("{first}"))
            .to_owned();
        let errors = Heard::default();
        let (from, into) = (server.0.stderr.take().unwrap(), Arc::clone(&errors));
        std::thread::spawn(move || {
            for line in BufReader::new(from).lines().map_while(Result::ok) {
                into.lock().unwrap().push(line);
            }
        });

        // A command trusts the server the same way, or with RUNIX_TLS_CA only.
        let mut submit = runix(&["pipeline", "submit", "--server", &address], bundle);
        if !trusted {
            let refused = submit.output().unwrap();
            let why = String::from_utf8_lossy(&refused.stderr).into_owned();
            assert!(!refused.status.success(), "{refused:?}");
            assert!(why.contains("certificate"), "{why}");
            submit.env("RUNIX_TLS_CA", "../ca.pem");
        }
        let out = submit.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let mut cancel = runix(&["pipeline", "cancel", "1", "--server", &address], bundle);
        let out = cancel.env("RUNIX_TLS_CA", "../ca.pem").output().unwrap();
        assert!(out.status.success(), "{out:?}");

        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let heard = heard.lock().unwrap().clone();
            let errors = errors.lock().unwrap().join("\n");
            if trusted && heard.len() == 2 {
                assert!(
                    heard.iter().any(|h| h.starts_with("webhook {")),
                    "{heard:?}"
                );
                assert!(heard.iter().any(|h| h.starts_with("mail ")), "{heard:?}");
                assert!(!errors.contains("SSL_CERT_FILE"), "{errors}");
                break;
            }
            if !trusted
                && errors.contains("nowhere.pem")
                && errors.matches("certificate: ").count() >= 2
            {
                assert_eq!(heard.len(), 2, "{heard:?}");
                break;
            }
            assert!(Instant::now() < deadline, "{heard:?}\n{errors}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
