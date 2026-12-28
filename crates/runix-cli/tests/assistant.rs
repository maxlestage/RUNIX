//! `runix pipeline summary` and `runix pipeline write`, with the real server and an
//! assistant that is a small server of the chat completions protocol.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TOKEN: &str = "cli-assistant-token-0123456789";
const WORKFLOW: &str =
    "jobs:\n  test:\n    runner: linux\n    steps: [checkout, { run: cargo test }]\n";

/// Stopped when the test ends, whatever its end.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runix(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .env("NO_COLOR", "1")
        .env("HOME", home)
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null());
    command
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn done(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A model that writes a workflow when it is asked for one, and sums up the rest, after
/// `RUNIX_TEST_MODEL_TAKES` seconds; what it was asked.
fn model() -> (String, Arc<Mutex<Vec<String>>>) {
    let takes = std::env::var("RUNIX_TEST_MODEL_TAKES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let told = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = BufReader::new(stream.unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                let line = line.trim().to_lowercase();
                if let Some(value) = line.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line.is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let answer = if body.contains("You write workflows") {
                format!("```yaml\n{WORKFLOW}```")
            } else {
                "The test job failed.".to_owned()
            };
            told.lock().unwrap().push(body);
            std::thread::sleep(Duration::from_secs(takes));
            let answer = serde_json::json!({
                "choices": [{"message": {"role": "assistant", "content": answer}}]
            })
            .to_string();
            write!(
                stream.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            )
            .unwrap();
        }
    });
    (format!("http://{address}/v1"), asked)
}

#[test]
fn the_assistant_sums_up_a_pipeline_and_writes_a_workflow() {
    let dir = std::env::temp_dir().join(format!("runix-cli-assistant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir = Folder(dir);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let file = app.join(".runix/pipeline.yml");
    let os = std::env::consts::OS;
    let mine = format!("jobs:\n  test:\n    runner: {os}\n    steps: [{{ run: 'exit 3' }}]\n");
    std::fs::write(&file, &mine).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        done(
            Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app),
        );
    }
    let (url, asked) = model();
    let mut server = Running(
        runix(&home)
            .args(["server", "--listen", "127.0.0.1:0", "--assistant-url", &url])
            .args(["--assistant-model", "small"])
            .args(["--assistant-about", "pipelines,workflows", "--data"])
            .arg(dir.0.join("data"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let on = |args: &[&str]| {
        let mut command = runix(&home);
        command
            .args(args)
            .args(["--server", &address])
            .current_dir(&app);
        command
    };
    done(&mut on(&["pipeline", "submit"]));
    done(
        on(&["agent", "run", "--ephemeral"])
            .arg("--work")
            .arg(dir.0.join("agent")),
    );

    let said = done(&mut on(&["pipeline", "summary", "1"]));
    assert!(said.contains("pipeline #1, as small sums it up"), "{said}");
    assert!(said.contains("The test job failed."), "{said}");
    assert!(!said.contains("It was sent:"), "{said}");
    let said = done(&mut on(&["pipeline", "summary", "1", "--sent"]));
    assert!(
        said.contains("The job test: failed at step 1, exit code 3"),
        "{said}"
    );

    // The workflow alone on the standard output; the file given is left as it is.
    let wish = ["pipeline", "write", "run the tests"];
    let written = done(on(&wish).arg("--from").arg(&file));
    assert_eq!(written, WORKFLOW);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
    assert!(asked.lock().unwrap().last().unwrap().contains("exit 3"));

    // What the policy leaves out is refused, and nothing more is asked.
    let before = asked.lock().unwrap().len();
    let refused = on(&["job", "explain", "1", "test"]).output().unwrap();
    assert!(!refused.status.success());
    assert!(
        text(&refused).contains("--assistant-about failures"),
        "{}",
        text(&refused)
    );
    assert_eq!(asked.lock().unwrap().len(), before);
    let wrong = runix(&home)
        .args(["server", "--assistant-url", &url, "--assistant-model", "m"])
        .args(["--assistant-about", "everything"])
        .output()
        .unwrap();
    assert!(!wrong.status.success());
    assert!(
        text(&wrong).contains("failures, pipelines, releases, workflows"),
        "{}",
        text(&wrong)
    );
}
