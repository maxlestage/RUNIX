//! A real server, a real agent and a real repository, for the tests that need them.
#![allow(dead_code)]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use runix_provenance::{Envelope, Statement, keys};

pub const TOKEN: &str = "cli-provenance-token-0123456789";

pub struct Running(pub Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Place {
    pub dir: PathBuf,
    pub address: String,
    pub server: Option<Running>,
    pub agent: Option<Running>,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.agent.take();
        self.server.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn runix(dir: &Path) -> Command {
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

pub fn git(dir: &Path, args: &[&str]) -> String {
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
    /// A repository with these files on `main`, a server and an agent.
    pub fn new(name: &str, files: &[(&str, &str)], more: &[&str]) -> Place {
        let dir = std::env::temp_dir().join(format!("runix-place-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, text) in files {
            let path = dir.join("app").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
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

    pub fn start(&mut self, more: &[&str]) {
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

    pub fn app(&self) -> PathBuf {
        self.dir.join("app")
    }

    pub fn source(&self) -> String {
        self.app().to_string_lossy().into_owned()
    }

    pub fn post(&self, path: &str, body: &serde_json::Value) -> (u16, serde_json::Value) {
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

    pub fn get(&self, path: &str) -> (u16, String) {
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
    pub fn submit(&self, workflow: &str, revision: &str, more: serde_json::Value) -> u64 {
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

    pub fn pipeline(&self, id: u64) -> serde_json::Value {
        serde_json::from_str(&self.get(&format!("/api/v1/pipelines/{id}")).1).unwrap()
    }

    /// Waits for the end of pipeline `id`, its provenance signed or not.
    pub fn ended(&self, id: u64) -> serde_json::Value {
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
    pub fn provenance(&self, id: u64) -> Result<Statement, String> {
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
    pub fn key(&self) -> [u8; 32] {
        let mut answer = http()
            .get(format!("{}/api/v1/signing-key.pem", self.address))
            .call()
            .unwrap();
        keys(&answer.body_mut().read_to_string().unwrap()).unwrap()[0]
    }

    pub fn cli(&self, args: &[&str]) -> Output {
        runix(&self.dir).args(args).output().unwrap()
    }

    /// A release of pipeline `id`, published.
    pub fn release(&self, version: &str, id: u64) {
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
    pub fn verify(&self, file: &str, more: &[&str]) -> (Option<i32>, String) {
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

    pub fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        std::fs::write(self.dir.join(name), text).unwrap();
    }
}

pub fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

/// Asks for `version` on `prod`, by a deployment (approved at once unless `waits`) or a
/// rollback, and gives its id.
pub fn deploy(place: &Place, version: &str, waits: bool) -> u64 {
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

pub fn approve(place: &Place, id: u64) {
    let (code, said) = place.post(
        &format!("/api/v1/deployments/{id}/approve"),
        &serde_json::json!({}),
    );
    assert_eq!(code, 200, "{said}");
}

/// The state of deployment `id` once it is over, and its reason.
pub fn over(place: &Place, id: u64) -> (String, String) {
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
