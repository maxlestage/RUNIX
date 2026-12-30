//! The `runix` binary, run as a user would, in an empty folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A new empty folder for one test.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The binary, as a user runs it outside of any CI: whatever CI runs these tests, its
/// output is that of a terminal (the test of the CI mode says when it is in one).
fn bin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    command
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITLAB_CI")
        .env_remove("GITHUB_STEP_SUMMARY");
    command
}

fn runix(dir: &Path, args: &[&str]) -> Output {
    bin()
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `runix … | head`: ends without a word once nobody reads.
#[test]
fn a_command_ends_quietly_when_nobody_reads_it_any_more() {
    let dir = folder("closed-pipe");
    let packages: String = (0..5000)
        .map(|n| format!("[[package]]\nname = \"p{n}\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"))
        .collect();
    std::fs::write(dir.join("Cargo.lock"), format!("version = 4\n{packages}")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"))
        .arg("sbom")
        .current_dir(&dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(command.stdout.take());
    let out = command.wait_with_output().unwrap();
    assert_eq!(text(&out.stderr), "");
    assert_eq!(out.status.code(), Some(141));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn init_then_validate_then_inspect() {
    let dir = folder("cycle");
    let out = runix(&dir, &["validate"]);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("runix init"));

    let out = runix(&dir, &["init"]);
    assert!(out.status.success());
    // Nothing says what the project is: steps to fill in.
    assert_eq!(
        text(&out.stdout),
        "✓ created .runix/pipeline.yml · generic\n"
    );
    assert!(dir.join(".runix/pipeline.yml").is_file());
    assert_eq!(
        std::fs::read_to_string(dir.join(".runix/.gitignore")).unwrap(),
        "runs/\nartifacts/\ncache/\nbenchmarks/\n"
    );
    // A second init keeps the file, unless asked.
    assert!(!runix(&dir, &["init"]).status.success());
    assert!(runix(&dir, &["init", "--force"]).status.success());

    let out = runix(&dir, &["validate"]);
    assert!(out.status.success());
    assert_eq!(
        text(&out.stdout),
        "✓ workflow valid · 3 jobs · 3 stages · DAG acyclic\n"
    );

    let out = runix(&dir, &["pipeline", "inspect", "--branch", "dev"]);
    assert!(out.status.success());
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with("pipeline main · 3 jobs · 3 stages · 2 to run\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("skipped: if branch == \"main\""),
        "{stdout}"
    );

    let out = runix(&dir, &["pipeline", "inspect", "--branch", "main", "--json"]);
    assert!(out.status.success());
    let json = text(&out.stdout);
    assert!(json.contains("\"stages\""), "{json}");
    assert!(json.contains("\"skip\": null"), "{json}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What each job keeps of its tools, as they are in the project, before anything runs.
#[test]
fn the_plan_says_what_is_kept_for_the_tools_of_a_job() {
    let dir = folder("tools");
    for folder in [".runix", "api", "web"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    std::fs::write(dir.join("api/Cargo.toml"), "").unwrap();
    std::fs::write(dir.join("api/Cargo.lock"), "").unwrap();
    std::fs::write(dir.join("web/package-lock.json"), "{}").unwrap();
    let file = dir.join(".runix/pipeline.yml");
    let workflow = |cache: &str| {
        format!(
            "jobs:\n  build:\n    runner: linux\n    container: rust:1\n    cache: {cache}\n    steps: [checkout, {{ run: cargo build }}]\n  lint:\n    runner: linux\n    steps: [{{ run: 'true' }}]\n"
        )
    };
    let all = "{ tools: [cargo, npm], directories: [dist], key: [rust-toolchain.toml] }";
    std::fs::write(&file, workflow(all)).unwrap();
    assert!(runix(&dir, &["validate"]).status.success());
    let out = runix(&dir, &["pipeline", "inspect"]);
    let stdout = text(&out.stdout);
    let kept: Vec<_> = stdout.lines().filter(|l| l.contains("cache")).collect();
    assert_eq!(
        kept,
        [
            "      cache cargo: CARGO_HOME in .runix-cache/cargo, api/target; key: api/Cargo.lock",
            "      cache npm: npm_config_cache in .runix-cache/npm; key: web/package-lock.json",
            "      cache directories: dist",
        ],
        "{stdout}"
    );
    let out = runix(&dir, &["pipeline", "inspect", "--json"]);
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        plan["jobs"][0]["folders"],
        serde_json::json!({
            "tools": ["cargo", "npm"],
            "directories": ["dist"],
            "key": ["rust-toolchain.toml"],
        })
    );

    std::fs::write(&file, workflow("[cargo, bazel]")).unwrap();
    let out = runix(&dir, &["validate"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains(
            "job `build`: cache: no tool `bazel`: those known are cargo, npm, pnpm, yarn, python, maven, gradle, swift, rythme, go, bundler, composer, nuget, bun"
        ),
        "{out:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn runs_a_pipeline_on_this_machine() {
    let dir = folder("run");
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(dir.join("input.txt"), "42\n").unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        r#"jobs:
  build:
    runner: linux
    steps:
      - checkout
      - run: mkdir out && cp input.txt out/ && echo built
      - artifact: { upload: out, name: build }
  macos:
    machine: { os: macos, execution: simulated }
    steps: [{ run: swift test }]
  deploy:
    runner: linux
    manual: true
    needs: [build, macos]
    steps: [{ run: echo shipped }]
"#,
    )
    .unwrap();
    let out = runix(&dir, &["pipeline", "run", "--branch", "main"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(3), "{stdout}");
    assert!(stdout.contains("│ built"), "{stdout}");
    assert!(stdout.contains("◇ macos simulated"), "{stdout}");
    assert!(
        stdout.contains("‖ deploy waits for an approval"),
        "{stdout}"
    );

    let out = runix(&dir, &["pipeline", "run", "--approve", "deploy"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("│ shipped"), "{stdout}");
    assert!(
        stdout.contains("◐ pipeline hybrid · run #2 · 2 passed · 1 simulated"),
        "{stdout}"
    );
    assert!(dir.join(".runix/runs/2/deploy.log").is_file());
    let sums =
        std::fs::read_to_string(dir.join(".runix/artifacts/2/build/build/SHA256SUMS")).unwrap();
    assert!(sums.ends_with("  input.txt\n"), "{sums}");

    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        "jobs:\n  broken:\n    runner: linux\n    steps: [{ run: exit 7 }]\n  named:\n    runner: linux\n    steps: [{ name: Break it, run: exit 8 }]\n",
    )
    .unwrap();
    let out = runix(&dir, &["pipeline", "run"]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("✗ broken failed at step 1 (exit code 7)"),
        "{stdout}"
    );
    assert!(stdout.contains("│ step 1: Break it\n"), "{stdout}");
    assert!(
        stdout.contains("✗ named failed at step 1 \"Break it\" (exit code 8)"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn lists_the_runs_retries_the_failed_one_and_prints_logs() {
    let dir = folder("retry");
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        "jobs:\n  build:\n    runner: linux\n    steps: [{ run: echo built }]\n  test:\n    runner: linux\n    needs: [build]\n    steps: [{ run: test -f ../../fixed || test -f \"$FIXED_MARKER\" }]\n",
    )
    .unwrap();
    let fixed = dir.join("fixed-marker");
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("FIXED_MARKER", &fixed)
            .output()
            .unwrap()
    };
    assert_eq!(
        text(&run(&["pipeline", "list"]).stdout),
        "no run yet: start one with `runix pipeline run`\n"
    );
    assert_eq!(
        run(&["pipeline", "run", "--branch", "main"]).status.code(),
        Some(1)
    );

    // The workflow changes after the run: the retry uses it as it was.
    std::fs::write(dir.join(".runix/pipeline.yml"), "jobs: {}\n").unwrap();
    std::fs::write(&fixed, "").unwrap();
    let out = run(&["pipeline", "retry"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(
        stdout.contains("↺ build reused: it passed in run #1"),
        "{stdout}"
    );
    assert!(
        stdout.contains("· 1 passed · 1 reused · retry of #1 ·"),
        "{stdout}"
    );
    assert_eq!(
        text(&run(&["pipeline", "retry"]).stdout),
        "✓ nothing to retry: run #2 passed\n"
    );

    let list = text(&run(&["pipeline", "list"]).stdout);
    let lines: Vec<&str> = list.lines().collect();
    assert_eq!(lines.len(), 2, "{list}");
    assert!(
        lines[0].starts_with("#2    ✓ passed") && lines[0].ends_with("retry of #1"),
        "{list}"
    );
    assert!(
        lines[1].starts_with("#1    ✗ failed") && lines[1].contains("1 passed · 1 failed"),
        "{list}"
    );

    let logs = text(&run(&["job", "logs", "build", "--run", "1"]).stdout);
    assert!(logs.contains("  out | built"), "{logs}");
    let out = run(&["job", "logs", "missing"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("jobs: build, test"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_agent_describes_this_machine() {
    let dir = folder("agent");
    let out = runix(&dir, &["agent", "status", "--json"]);
    assert!(out.status.success());
    let json = text(&out.stdout);
    assert!(
        json.contains(&format!("\"platform\": \"{}\"", std::env::consts::OS)),
        "{json}"
    );
    assert!(json.contains("\"execution\": \"real\""), "{json}");
    let out = runix(&dir, &["agent", "status"]);
    let stdout = text(&out.stdout);
    assert!(stdout.starts_with("machine:\n  name: "), "{stdout}");
    assert!(stdout.contains("\ncapabilities:\n"), "{stdout}");
    assert!(
        stdout.contains("\nsandbox: memory, CPUs and processes: "),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_invalid_workflow_lists_every_problem_and_fails() {
    let dir = folder("invalid");
    std::fs::write(
        dir.join("ci.yml"),
        "jobs:\n  a:\n    runner: linux\n    needs: [b]\n    steps: [checkout]\n  b:\n    runner: linux\n    needs: [a]\n    steps: [chekout]\n",
    )
    .unwrap();
    let out = runix(&dir, &["validate", "ci.yml"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(
        stderr.starts_with("✗ workflow invalid · 2 problems · ci.yml\n"),
        "{stderr}"
    );
    assert!(stderr.contains("unknown action `chekout`"), "{stderr}");
    assert!(stderr.contains("cycle: a → b → a"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_server_needs_a_long_enough_token() {
    let dir = folder("server-token");
    let out = bin()
        .args(["server", "--listen", "127.0.0.1:0"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env_remove("RUNIX_TOKEN")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("RUNIX_TOKEN"));
    let out = bin()
        .args(["server", "--listen", "127.0.0.1:0"])
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", "short")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("at least 16"));
}

#[test]
fn a_server_offers_its_identity_provider_when_told_all_it_needs() {
    use std::io::BufRead;
    use std::process::Stdio;

    let dir = folder("server-oidc");
    let server = |args: &[&str]| {
        let mut command = bin();
        command
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("data"))
            .args(args)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "cli-oidc-token-0123456789");
        command
    };
    // Not without its client, who may sign in, and the address to come back to.
    let out = server(&["--oidc-issuer", "http://127.0.0.1:9"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(
        err.contains("--oidc-client-id")
            && err.contains("--oidc-allow")
            && err.contains("--public-url"),
        "{err}"
    );
    let all = [
        "--oidc-issuer",
        "http://127.0.0.1:9",
        "--oidc-client-id",
        "runix",
        "--oidc-allow",
        "@acme.com",
        "--public-url",
        "http://127.0.0.1:1",
    ];
    let out = server(&[&all[..], &["--oidc-role", "root"]].concat())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("--oidc-role: owner, admin"),
        "{}",
        text(&out.stderr)
    );

    let mut child = Child(
        server(&[&all[..], &["--oidc-role", "developer"]].concat())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let login = http
        .get(format!("{address}/login"))
        .call()
        .unwrap()
        .into_body()
        .read_to_string()
        .unwrap();
    assert!(login.contains("href=\"/login/oidc\""), "{login}");
    // That provider does not answer: said.
    let begin = http.get(format!("{address}/login/oidc")).call().unwrap();
    assert_eq!(begin.status().as_u16(), 502);
}

#[test]
fn a_server_with_a_bucket_needs_its_keys_and_a_bucket_that_answers() {
    let dir = folder("server-bucket");
    let server = |keys: bool| {
        let mut command = bin();
        command
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("data"))
            .args(["--bucket", "http://127.0.0.1:9/artifacts"])
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "cli-bucket-token-0123456789")
            .env_remove("RUNIX_BUCKET_ACCESS_KEY")
            .env_remove("RUNIX_BUCKET_SECRET_KEY");
        if keys {
            command
                .env("RUNIX_BUCKET_ACCESS_KEY", "access")
                .env("RUNIX_BUCKET_SECRET_KEY", "secret");
        }
        command.output().unwrap()
    };
    let out = server(false);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(err.contains("RUNIX_BUCKET_SECRET_KEY"), "{err}");
    // Nothing answers there: the server does not start.
    let out = server(true);
    assert!(!out.status.success());
    let err = text(&out.stderr);
    assert!(
        err.contains("--bucket http://127.0.0.1:9/artifacts:"),
        "{err}"
    );
    assert!(!err.contains("secret"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_server_offers_github_sign_in_when_told_all_it_needs() {
    use std::io::BufRead;
    use std::process::Stdio;

    let dir = folder("server-github");
    let server = |args: &[&str], secret: Option<&str>| {
        let mut command = bin();
        command
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("data"))
            .args(args)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "cli-github-token-0123456789")
            .env_remove("RUNIX_GITHUB_CLIENT_SECRET");
        if let Some(secret) = secret {
            command.env("RUNIX_GITHUB_CLIENT_SECRET", secret);
        }
        command
    };
    // Not without who may sign in and the address to come back to.
    let out = server(&["--github-client-id", "Iv1.abc"], Some("s"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(
        err.contains("--github-allow") && err.contains("--public-url"),
        "{err}"
    );
    let all = [
        "--github-client-id",
        "Iv1.abc",
        "--github-allow",
        "octocat",
        "--public-url",
        "http://127.0.0.1:1",
        "--github-url",
        "https://github.acme.example/",
    ];
    // Nor without the secret of the OAuth App, nor with a role there is not.
    let out = server(&all, None).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("RUNIX_GITHUB_CLIENT_SECRET"),
        "{}",
        text(&out.stderr)
    );
    let out = server(&[&all[..], &["--github-role", "root"]].concat(), Some("s"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("--github-role: owner, admin"));

    let mut child = Child(
        server(&all, Some("the-secret"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let login = http
        .get(format!("{address}/login"))
        .call()
        .unwrap()
        .into_body()
        .read_to_string()
        .unwrap();
    assert!(login.contains("href=\"/login/github\""), "{login}");
    // To the GitHub Enterprise Server named, for this OAuth App, back to the address.
    let begin = http.get(format!("{address}/login/github")).call().unwrap();
    assert_eq!(begin.status().as_u16(), 303);
    let to = begin.headers()["location"].to_str().unwrap();
    assert!(
        to.starts_with("https://github.acme.example/login/oauth/authorize?client_id=Iv1.abc&redirect_uri=http%3A%2F%2F127.0.0.1%3A1%2Flogin%2Fgithub%2Fcallback&"),
        "{to}"
    );
    assert!(!to.contains("the-secret"));
}

/// Kills the process when the test ends, passed or not.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_server_an_agent_and_a_submitted_pipeline() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-test-token-0123456789";
    let dir = folder("remote");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let mut server = spawn(&["server", "--listen", "127.0.0.1:0"]);
    let mut first = String::new();
    // Kept open until the end: the server keeps writing to it.
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("remote-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--work",
        work.to_str().unwrap(),
    ]);

    let os = std::env::consts::OS;
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - checkout\n      - run: cat .runix/pipeline.yml\n  test:\n    runner: {os}\n    needs: [build]\n    steps:\n      - run: echo ok\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "pipeline"]);

    let out = bin()
        .args(["pipeline", "submit", "--server", &address, "--wait"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .output()
        .unwrap();
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    assert!(
        stdout.contains("pipeline #1 submitted · 2 jobs"),
        "{stdout}"
    );
    assert!(stdout.contains("✓ build passed on"), "{stdout}");
    assert!(stdout.contains("✓ test passed on"), "{stdout}");
    assert!(stdout.ends_with("✓ pipeline #1 passed\n"), "{stdout}");

    // Its events, over a WebSocket: its jobs, their lines, its outcome last; the exit
    // code says it.
    let events = |args: &[&str]| {
        let out = bin()
            .arg("events")
            .args(args)
            .args(["--server", &address])
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let (code, out, err) = events(&["--pipeline", "1", "--logs"]);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.contains("#1 build passed\n"), "{out}");
    assert!(out.contains("#1 test passed\n"), "{out}");
    assert!(out.contains("#1 test         │ ok\n"), "{out}");
    assert!(out.contains("│ jobs:"), "{out}");
    assert!(out.lines().last().unwrap().ends_with(" · passed"), "{out}");
    let (code, out, _) = events(&["--pipeline", "1", "--json"]);
    assert_eq!(code, Some(0));
    let lines: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(lines.iter().all(|l| l["type"] != "line"), "{out}");
    let last = lines.last().unwrap();
    assert_eq!(
        (&last["type"], &last["outcome"]),
        (&"pipeline".into(), &"Passed".into())
    );
    assert_eq!((&last["done"], &last["jobs"]), (&2.into(), &2.into()));

    // Followed as it runs: a pipeline that fails says so, exit code 1.
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!("jobs:\n  test:\n    runner: {os}\n    steps:\n      - run: sleep 1 && exit 4\n"),
    )
    .unwrap();
    git(&["commit", "--quiet", "-am", "broken"]);
    let out = bin()
        .args(["pipeline", "submit", "--server", &address])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let (code, out, err) = events(&["--pipeline", "2"]);
    assert_eq!(code, Some(1), "{out}{err}");
    // Its progress: none of its one job done yet.
    assert!(out.contains(" · running 0/1\n"), "{out}");
    assert!(out.contains("#2 test running on "), "{out}");
    assert!(out.contains("#2 test failed\n"), "{out}");
    assert!(out.lines().last().unwrap().ends_with(" · failed"), "{out}");
    let (code, _, err) = events(&["--pipeline", "99"]);
    assert_eq!(code, Some(1));
    assert!(err.contains("refused (404): no such pipeline"), "{err}");

    // The pipelines of the server, narrowed and a page at a time.
    let list = |args: &[&str]| {
        let out = bin()
            .args(["pipeline", "list"])
            .args(args)
            .args(["--server", &address])
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let (code, out, err) = list(&[]);
    assert_eq!(code, Some(0), "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert!(
        lines[0].starts_with("#1 ") && lines[0].ends_with(" · passed · 2 jobs"),
        "{out}"
    );
    assert!(
        lines[1].starts_with("#2 ") && lines[1].ends_with(" · failed · 1 job"),
        "{out}"
    );
    assert_eq!(lines[2], "2 pipelines");
    let (code, out, _) = list(&["--state", "failed"]);
    assert_eq!(code, Some(0));
    assert!(
        out.starts_with("#2 ") && out.ends_with("\n1 pipeline\n"),
        "{out}"
    );
    let (_, out, _) = list(&["--per-page", "1", "--page", "2"]);
    assert!(
        out.starts_with("#2 ") && out.ends_with("\npage 2 of 2 · 2 pipelines\n"),
        "{out}"
    );
    let (_, out, _) = list(&["--branch", "no-such-branch"]);
    assert_eq!(out, "no pipeline\n");
    let (_, out, _) = list(&["--state", "passed", "--json"]);
    let answer: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(answer.len(), 1);
    assert_eq!(answer[0]["id"], 1);
    // What the server cannot be asked is refused before it is.
    let (code, _, err) = list(&["--state", "green"]);
    assert_eq!(code, Some(2), "{err}");
    let (code, _, err) = list(&["--per-page", "101"]);
    assert_eq!(code, Some(2), "{err}");
    let out = bin()
        .args(["pipeline", "list", "--branch", "main"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("--server"),
        "{}",
        text(&out.stderr)
    );

    // The audit trail says the command submitted them, and about which project.
    let audit = |args: &[&str]| {
        let out = bin()
            .arg("audit")
            .args(args)
            .args(["--server", &address])
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
        text(&out.stdout)
    };
    let created: Vec<serde_json::Value> =
        serde_json::from_str(&audit(&["--action", "pipeline.create", "--json"])).unwrap();
    assert_eq!(created.len(), 2, "{created:?}");
    for e in &created {
        assert_eq!(e["origin"], "cli", "{e}");
    }
    let project = created[0]["project"].as_str().unwrap().to_owned();
    assert!(!project.is_empty());
    let about: Vec<serde_json::Value> =
        serde_json::from_str(&audit(&["--project", &project, "--json"])).unwrap();
    assert!(about.len() >= 2, "{about:?}");
    assert!(about.iter().all(|e| e["project"] == project.as_str()));
    let text_out = audit(&["--action", "pipeline.create", "--limit", "1"]);
    assert!(
        text_out.contains("pipeline.create pipeline 2")
            && text_out.contains(" · cli · ")
            && text_out.trim_end().ends_with(&format!(" · {project}")),
        "{text_out}"
    );
    assert_eq!(audit(&["--project", "nobody/nothing"]), "no action\n");

    // A wrong token is refused.
    let out = bin()
        .args(["pipeline", "submit", "--server", &address])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", "not-the-token-of-this-server")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("401"), "{}", text(&out.stderr));
}

#[test]
fn test_reports_are_read_even_after_a_failure_and_flaky_tests_are_found() {
    let dir = folder("tests");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/.gitignore"),
        "runs/\nartifacts/\ncache/\nbenchmarks/\n",
    )
    .unwrap();
    let os = std::env::consts::OS;
    // `login` fails on even runs, with the same code: a flaky test.
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            r#"jobs:
  test:
    runner: {os}
    steps:
      - run: |
          if [ $((RUNIX_RUN % 2)) -eq 0 ]; then login='<testcase classname="app" name="login" time="0.4"><failure message="timeout"/></testcase>'; code=1; else login='<testcase classname="app" name="login" time="0.3"/>'; code=0; fi
          printf '<testsuites><testsuite name="app"><testcase classname="app" name="health" time="0.01"/>%s</testsuite></testsuites>' "$login" > junit.xml
          exit $code
      - tests: junit.xml
"#
        ),
    )
    .unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "tests"]);

    let first = runix(&dir, &["pipeline", "run"]);
    assert!(first.status.success(), "{}", text(&first.stdout));
    assert!(text(&first.stdout).contains("tests: 2 passed, 0 failed, 0 skipped"));
    let second = runix(&dir, &["pipeline", "run"]);
    assert!(!second.status.success());
    // The step failed, and the report was still read.
    let out = text(&second.stdout);
    assert!(
        out.contains("tests: 1 passed, 1 failed, 0 skipped"),
        "{out}"
    );
    assert!(out.contains("failed: app::login (timeout)"), "{out}");
    let third = runix(&dir, &["pipeline", "run"]);
    assert!(third.status.success());

    let report = runix(&dir, &["tests"]);
    let out = text(&report.stdout);
    assert!(report.status.success(), "{out}");
    assert!(
        out.starts_with("run #3 · 2 tests · 2 passed · 0 failed · 0 skipped"),
        "{out}"
    );
    assert!(
        out.contains("flaky: passed and failed on the same commit"),
        "{out}"
    );
    assert!(out.contains("test › app::login · commit "), "{out}");
    assert!(out.contains("passed in #1, #3, failed in #2"), "{out}");
    // How it evolved: one commit, 1 failure of 3 runs, the latest in #2.
    assert!(
        out.contains("over time:\n  test › app::login · flaky on 1 commit · failed in 1 of their 3 runs · last failed in #2, passed in the run since"),
        "{out}"
    );

    // Uncommitted changes: the runs are not counted as the same code.
    std::fs::write(dir.join("NOTES.md"), "draft\n").unwrap();
    runix(&dir, &["pipeline", "run"]);
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(".runix/runs/4/run.json")).unwrap())
            .unwrap();
    assert!(report["commit"].is_null());
}

#[test]
fn a_change_runs_only_the_jobs_of_what_it_touches() {
    let dir = folder("monorepo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let os = std::env::consts::OS;
    for (path, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n".to_owned()),
        ("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\n".to_owned()),
        ("crates/core/src/lib.rs", "".to_owned()),
        ("crates/api/Cargo.toml", "[package]\nname = \"api\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { path = \"../core\" }\n".to_owned()),
        ("crates/api/src/lib.rs", "".to_owned()),
        ("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n".to_owned()),
        ("crates/cli/src/main.rs", "".to_owned()),
        (".runix/.gitignore", "runs/\nartifacts/\ncache/\nbenchmarks/\n".to_owned()),
        (
            ".runix/pipeline.yml",
            format!(
                "jobs:\n  api:\n    runner: {os}\n    packages: [api]\n    steps:\n      - run: echo api\n  cli:\n    runner: {os}\n    packages: [cli]\n    steps:\n      - run: echo cli\n"
            ),
        ),
    ] {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "workspace"]);
    // core changes: api depends on it, cli does not.
    std::fs::write(dir.join("crates/core/src/lib.rs"), "pub fn x() {}\n").unwrap();

    let out = runix(&dir, &["affected"]);
    let text = self::text(&out.stdout);
    assert!(
        text.contains("● core changed") && text.contains("○ api depends on a change"),
        "{text}"
    );
    assert!(text.contains("1 package untouched: cli"), "{text}");

    let out = runix(&dir, &["pipeline", "run", "--since", "HEAD"]);
    let text = self::text(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("api passed"), "{text}");
    assert!(
        text.contains("cli skipped: not affected: no change touches cli"),
        "{text}"
    );

    // The lockfile: everything runs.
    std::fs::write(dir.join("Cargo.lock"), "# lock\n").unwrap();
    let out = runix(&dir, &["pipeline", "run", "--since", "HEAD"]);
    let text = self::text(&out.stdout);
    assert!(
        text.contains("every job runs: Cargo.lock can touch every package"),
        "{text}"
    );
    assert!(text.contains("cli passed"), "{text}");

    let out = runix(&dir, &["affected", "--json"]);
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["graph"]["packages"].as_array().unwrap().len(), 3);

    // A name with an accent, that Git quotes unless told not to: new, then changed.
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "lock"]);
    let accented = dir.join("crates/cli/src/été.rs");
    std::fs::write(&accented, "").unwrap();
    for _ in 0..2 {
        let text = self::text(&runix(&dir, &["affected"]).stdout);
        assert!(text.contains("● cli changed"), "{text}");
        assert!(text.contains("2 packages untouched"), "{text}");
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "accent"]);
        std::fs::write(&accented, "// changed\n").unwrap();
    }
}

#[test]
fn a_go_workspace_runs_only_the_jobs_of_the_modules_a_change_touches() {
    let dir = folder("monorepo-go");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let os = std::env::consts::OS;
    for (path, text) in [
        (
            "go.work",
            "go 1.22\n\nuse (\n\t./core\n\t./api\n\t./gen\n)\n".to_owned(),
        ),
        (
            "core/go.mod",
            "module example.com/acme/core\n\ngo 1.22\n".to_owned(),
        ),
        ("core/core.go", "package core\n".to_owned()),
        (
            "api/go.mod",
            "module example.com/acme/api\n\ngo 1.22\n\nrequire example.com/acme/core v0.0.0\n"
                .to_owned(),
        ),
        ("api/api.go", "package api\n".to_owned()),
        (
            "gen/go.mod",
            "module example.com/acme/gen\n\ngo 1.22\n".to_owned(),
        ),
        ("gen/main.go", "package main\n".to_owned()),
        (
            ".runix/.gitignore",
            "runs/\nartifacts/\ncache/\nbenchmarks/\n".to_owned(),
        ),
        (
            ".runix/pipeline.yml",
            format!(
                "jobs:\n  api:\n    runner: {os}\n    packages: [example.com/acme/api]\n    steps:\n      - run: echo api\n  gen:\n    runner: {os}\n    packages: [example.com/acme/gen]\n    steps:\n      - run: echo gen\n"
            ),
        ),
    ] {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "workspace"]);
    // core changes: api requires it, gen does not.
    std::fs::write(dir.join("core/core.go"), "package core\n\nfunc X() {}\n").unwrap();

    let out = runix(&dir, &["affected"]);
    let text = self::text(&out.stdout);
    assert!(
        text.contains("● example.com/acme/core changed")
            && text.contains("○ example.com/acme/api depends on a change"),
        "{text}"
    );
    assert!(
        text.contains("1 package untouched: example.com/acme/gen"),
        "{text}"
    );
    let out = runix(&dir, &["pipeline", "run", "--since", "HEAD"]);
    let text = self::text(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("api passed"), "{text}");
    assert!(
        text.contains("gen skipped: not affected: no change touches example.com/acme/gen"),
        "{text}"
    );
    // The workspace itself: everything runs.
    std::fs::write(dir.join("go.work.sum"), "\n").unwrap();
    let out = runix(&dir, &["pipeline", "run", "--since", "HEAD"]);
    let text = self::text(&out.stdout);
    assert!(
        text.contains("every job runs: go.work.sum can touch every package"),
        "{text}"
    );
    assert!(text.contains("gen passed"), "{text}");
}

#[test]
fn benchmarks_run_against_the_real_code_and_compare_with_the_previous_one() {
    let dir = folder("bench");
    for name in ["scheduler", "machine", "api", "queue", "pipeline"] {
        let args = [
            "lab",
            "benchmark",
            name,
            "--pipelines",
            "5",
            "--jobs",
            "50",
            "--machines",
            "8",
            "--workers",
            "4",
        ];
        let out = runix(&dir, &args);
        let text = self::text(&out.stdout);
        assert!(
            out.status.success(),
            "{name}: {text}{}",
            self::text(&out.stderr)
        );
        assert!(text.contains(&format!("benchmark {name}")), "{text}");
        assert!(
            text.contains("throughput:") && text.contains("p95"),
            "{text}"
        );
        assert!(text.contains("failures: 0"), "{text}");
        assert!(
            text.contains("first report of this benchmark here"),
            "{text}"
        );
        // Again: compared with the first.
        let again = self::text(&runix(&dir, &args).stdout);
        assert!(again.contains("compared with"), "{again}");
        let history: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(format!(".runix/benchmarks/{name}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(history.as_array().unwrap().len(), 2);
    }
    let out = runix(&dir, &["lab", "benchmark", "everything"]);
    assert!(!out.status.success());
}

/// Writes a plugin: its manifest and its script.
fn plugin(dir: &Path, manifest: &str, script: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("plugin.yml"), manifest).unwrap();
    std::fs::write(dir.join("main.sh"), script).unwrap();
}

#[test]
fn plugins_of_the_project_and_of_the_machine_run_here_and_on_an_agent() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-test-token-plugins-0123456789";
    let dir = folder("plugins");
    let machine = folder("plugins-machine");
    let written = folder("plugins-written");
    plugin(
        &dir.join(".runix/plugins/greet"),
        "name: greet\nversion: 1.2.0\ndescription: Says hello\nrun: sh \"$RUNIX_PLUGIN_DIR/main.sh\"\ninputs:\n  who:\n    required: true\n  punctuation:\n    default: \"!\"\n",
        "echo \"hello, $RUNIX_INPUT_WHO$RUNIX_INPUT_PUNCTUATION\"\n",
    );
    plugin(
        &machine.join("notify"),
        "name: notify\nversion: 0.3.0\ndescription: Leaves a note on the machine\nrun: sh \"$RUNIX_PLUGIN_DIR/main.sh\"\ninputs:\n  to:\n    required: true\n  text:\n    required: true\n",
        "printf '%s from %s\\n' \"$RUNIX_INPUT_TEXT\" \"$RUNIX_JOB\" > \"$RUNIX_INPUT_TO\" && echo noted\n",
    );
    let os = std::env::consts::OS;
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  hello:\n    runner: {os}\n    steps:\n      - checkout\n      - plugin: greet@1\n        with: {{ who: Ada }}\n      - plugin: notify@0.3\n        with:\n          to: \"{}\"\n          text: done\n",
            written.join("note").display()
        ),
    )
    .unwrap();
    let runix = |args: &[&str]| {
        bin()
            .args(args)
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_PLUGIN_PATH", &machine)
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };

    let out = runix(&["validate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = runix(&["plugin", "list"]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains("greet 1.2.0 project · ")
            && stdout.contains("inputs: who (required), punctuation = !"),
        "{stdout}"
    );
    assert!(stdout.contains("notify 0.3.0 machine · "), "{stdout}");
    let out = runix(&["plugin", "check", ".runix/plugins/greet"]);
    assert_eq!(
        text(&out.stdout),
        "✓ plugin greet 1.2.0 · run: sh \"$RUNIX_PLUGIN_DIR/main.sh\" · inputs: who (required), punctuation = !\n"
    );

    // Here, with the shell of this machine.
    let out = runix(&["pipeline", "run"]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    assert_eq!(
        std::fs::read_to_string(written.join("note")).unwrap(),
        "done from hello\n"
    );
    let log = runix(&["job", "logs", "hello"]);
    let log = text(&log.stdout);
    assert!(log.contains("hello, Ada!"), "{log}");
    assert!(log.contains("notify 0.3.0 of the machine"), "{log}");
    std::fs::remove_file(written.join("note")).unwrap();

    // On an agent whose machine has the plugin, through a server.
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .env("RUNIX_PLUGIN_PATH", &machine)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let mut server = spawn(&["server", "--listen", "127.0.0.1:0"]);
    let mut first = String::new();
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("plugins-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--work",
        work.to_str().unwrap(),
    ]);
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    std::fs::write(dir.join(".gitignore"), ".runix/runs/\n.runix/artifacts/\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "plugins"]);
    let out = bin()
        .args(["pipeline", "submit", "--server", &address, "--wait"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .output()
        .unwrap();
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    assert!(stdout.ends_with("✓ pipeline #1 passed\n"), "{stdout}");
    assert_eq!(
        std::fs::read_to_string(written.join("note")).unwrap(),
        "done from hello\n"
    );
}

#[test]
fn a_server_looks_for_the_plugins_of_its_notifications_when_it_starts() {
    use std::io::BufRead;
    use std::process::Stdio;

    let dir = folder("notify-plugins");
    let machine = folder("notify-plugins-machine");
    std::fs::write(
        dir.join("notify.yml"),
        "channels:\n  - kind: plugin\n    plugin: pager@1\n    with: { team: infra }\n",
    )
    .unwrap();
    let server = |plugins: &Path| {
        bin()
            .args([
                "server",
                "--listen",
                "127.0.0.1:0",
                "--notify",
                "notify.yml",
            ])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "cli-test-token-notify-0123456789")
            .env("RUNIX_PLUGIN_PATH", plugins)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    // Not on this machine: the server does not start.
    let out = server(&machine).wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("notify.yml: channel 1: no plugin `pager`"),
        "{}",
        text(&out.stderr)
    );
    // With it, it starts.
    plugin(
        &machine.join("pager"),
        "name: pager\nversion: 1.0.0\nrun: sh \"$RUNIX_PLUGIN_DIR/main.sh\"\ninputs:\n  team:\n    required: true\n",
        "cat > /dev/null\n",
    );
    let mut started = Child(server(&machine));
    let mut first = String::new();
    std::io::BufReader::new(started.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    assert!(first.contains("http://127.0.0.1:"), "{first}");
}

#[test]
fn an_apple_project_is_read_without_a_mac() {
    let dir = folder("apple");
    let out = runix(&dir, &["apple"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("no Xcode project, XcodeGen project nor Swift package in it"),
        "{}",
        text(&out.stderr)
    );
    std::fs::create_dir_all(dir.join("Sources/Kit")).unwrap();
    std::fs::write(dir.join("Sources/Kit/Kit.swift"), "public let one = 1\n").unwrap();
    let package = |targets: &str| {
        let text = format!(
            "// swift-tools-version: 6.0\nimport PackageDescription\nlet package = Package(name: \"Kit\", targets: [\n  .target(name: \"Kit\"),\n{targets}])\n"
        );
        std::fs::write(dir.join("Package.swift"), text).unwrap();
    };
    package("");
    let out = runix(&dir, &["apple"]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains("Package.swift (Kit, Swift 6.0, 1 target)"),
        "{stdout}"
    );
    // Tests that are not there: a real Mac would not build the package.
    package("  .testTarget(name: \"KitTests\"),\n");
    let out = runix(&dir, &["apple", "--sarif", "found.sarif"]);
    let stdout = text(&out.stdout);
    assert!(!out.status.success(), "{stdout}");
    assert!(
        stdout.contains("high Package.swift:5 package-target"),
        "{stdout}"
    );
    let sarif = std::fs::read_to_string(dir.join("found.sarif")).unwrap();
    assert!(sarif.contains("package-target"), "{sarif}");
    assert!(
        runix(&dir, &["apple", "--allow", "package-target"])
            .status
            .success()
    );
    let json = text(&runix(&dir, &["apple", "--json", "--fail-on", "never"]).stdout);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["packages"][0]["name"], "Kit", "{json}");
    assert_eq!(json["findings"][0]["rule"], "package-target", "{json}");
}

#[test]
fn the_infrastructure_as_code_is_checked_and_can_stop_a_pipeline() {
    let dir = folder("iac");
    std::fs::write(
        dir.join("Dockerfile"),
        "FROM node\nCOPY . /app\nCMD [\"node\", \"/app\"]\n",
    )
    .unwrap();
    // Root and an image that moves: high, so the default threshold fails.
    let out = runix(&dir, &["iac"]);
    assert!(!out.status.success());
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("high Dockerfile:1 dockerfile-root (stage 1) the image runs as root"),
        "{stdout}"
    );
    assert!(
        stdout.contains("medium Dockerfile:1 dockerfile-latest"),
        "{stdout}"
    );
    assert!(
        stdout.contains("✗ 2 findings in 1 Dockerfile, 0 Kubernetes objects, 0 Compose files"),
        "{stdout}"
    );
    assert!(
        runix(&dir, &["iac", "--fail-on", "critical"])
            .status
            .success()
    );
    assert!(
        !runix(&dir, &["iac", "--fail-on", "nothing"])
            .status
            .success()
    );

    // Terraform: a database on the Internet, and a state left there; not what it brought.
    std::fs::create_dir_all(dir.join("infra/.terraform/modules/x")).unwrap();
    let database = "resource \"aws_db_instance\" \"main\" {\n  storage_encrypted   = true\n  publicly_accessible = true\n}\n";
    std::fs::write(dir.join("infra/main.tf"), database).unwrap();
    std::fs::write(dir.join("infra/.terraform/modules/x/main.tf"), database).unwrap();
    std::fs::write(dir.join("infra/terraform.tfstate"), "{}").unwrap();
    let stdout = text(&runix(&dir, &["iac"]).stdout);
    assert!(
        stdout.contains("high infra/main.tf:3 terraform-public-database (aws_db_instance.main)"),
        "{stdout}"
    );
    assert!(stdout.contains("high infra/terraform.tfstate:1 terraform-state"));
    assert!(stdout.contains("✗ 4 findings in 1 Dockerfile"), "{stdout}");
    assert!(stdout.contains("1 Terraform file\n"), "{stdout}");

    // The same in a report, that a `sarif:` step reads: the job keeps them, and fails.
    let exe = env!("CARGO_BIN_EXE_runix").replace('\\', "/");
    let os = std::env::consts::OS;
    std::fs::write(
        dir.join("scan.yml"),
        format!(
            "jobs:\n  scan:\n    runner: {os}\n    steps:\n      - checkout\n      - run: '{exe} iac --sarif found/iac.sarif --fail-on never'\n      - run: '{exe} scripts --sarif found/scripts.sarif'\n      - sarif: found/scripts.sarif\n        fail_on: low\n      - sarif: found/iac.sarif\n        fail_on: critical\n      - sarif: found/iac.sarif\n        fail_on: high\n"
        ),
    )
    .unwrap();
    let out = runix(&dir, &["pipeline", "run", "scan.yml"]);
    let said = text(&out.stdout) + &text(&out.stderr);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("scan failed at step 6"), "{said}");
    assert!(
        said.contains("terraform-public-database") && said.contains("infra/main.tf:3"),
        "{said}"
    );

    // A privileged pod, read from its manifest.
    std::fs::create_dir_all(dir.join("deploy")).unwrap();
    let manifest = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: agent\nspec:\n  containers:\n    - name: agent\n      image: example/agent:1.2\n      securityContext:\n        privileged: true\n";
    std::fs::write(dir.join("deploy/agent.yaml"), manifest).unwrap();
    let out = runix(&dir, &["iac", "--fail-on", "critical", "--json"]);
    assert!(!out.status.success());
    let found: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(found[0]["rule"], "k8s-privileged");
    assert_eq!(found[0]["severity"], "critical");
    assert_eq!(found[0]["file"], "deploy/agent.yaml");
    assert_eq!(found[0]["place"], "Pod/agent, container agent");

    // In a pipeline, the step stops it.
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  iac:\n    runner: {}\n    steps:\n      - checkout\n      - run: \"'{}' iac --fail-on critical\"\n",
            std::env::consts::OS,
            env!("CARGO_BIN_EXE_runix")
        ),
    )
    .unwrap();
    let out = runix(&dir, &["pipeline", "run"]);
    assert!(!out.status.success(), "{}", text(&out.stdout));
    assert!(
        text(&out.stdout).contains("k8s-privileged"),
        "{}",
        text(&out.stdout)
    );

    // Allowed in its file, on purpose: the pipeline passes.
    std::fs::write(
        dir.join("deploy/agent.yaml"),
        format!("# runix:allow k8s-privileged (it builds images)\n{manifest}"),
    )
    .unwrap();
    let out = runix(&dir, &["pipeline", "run"]);
    assert!(out.status.success(), "{}", text(&out.stdout));
}

/// A stand-in HTTP server, on a port of its own: each request (path, body) gets the
/// status and the JSON that `answer` gives.
fn stand_in(answer: impl Fn(&str, &[u8]) -> (u16, serde_json::Value) + Send + 'static) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = header.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let (status, json) = answer(&path, &body);
            let text = json.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    address
}

/// A stand-in for OSV: busybox of Alpine v3.19 has one flaw. It keeps the queries it
/// was asked.
#[cfg(target_os = "linux")]
fn osv_of_alpine(asked: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>) -> String {
    stand_in(move |path, body| {
        if path == "/v1/querybatch" {
            let body: serde_json::Value = serde_json::from_slice(body).unwrap();
            let queries = body["queries"].as_array().unwrap().clone();
            let results: Vec<serde_json::Value> = queries
                .iter()
                .map(|q| {
                    if q["package"]
                        == serde_json::json!({ "name": "busybox", "ecosystem": "Alpine:v3.19" })
                        && q["version"] == "1.36.1-r15"
                    {
                        serde_json::json!({ "vulns": [{ "id": "ALPINE-CVE-2023-42363" }] })
                    } else {
                        serde_json::json!({})
                    }
                })
                .collect();
            asked.lock().unwrap().extend(queries);
            (200, serde_json::json!({ "results": results }))
        } else {
            let record = serde_json::json!({
                "id": "ALPINE-CVE-2023-42363",
                "details": "A use-after-free vulnerability was discovered in xasprintf function in xfuncs_printf.c:344 in BusyBox v.1.36.1.",
                "upstream": ["CVE-2023-42363"],
                "severity": [{ "type": "CVSS_V3", "score": "CVSS:3.1/AV:L/AC:L/PR:N/UI:R/S:U/C:N/I:N/A:H" }],
                "affected": [
                    { "package": { "name": "busybox", "ecosystem": "Alpine:v3.18" },
                      "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "1.36.1-r7" }] }] },
                    { "package": { "name": "busybox", "ecosystem": "Alpine:v3.19" },
                      "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "1.36.1-r17" }] }] }
                ]
            });
            (200, record)
        }
    })
}

/// An image of the RPM family, whose database is one the real `rpm` wrote: its SBOM, and
/// its flaws, asked for by the names of the packages and of their source.
#[test]
fn an_image_whose_packages_rpm_installed() {
    let dir = folder("image-rpm");
    let database = {
        let mut out = Vec::new();
        let packed = include_bytes!("../../runix-security/tests/rpm/rpmdb.sqlite.gz");
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&packed[..]), &mut out)
            .unwrap();
        out
    };
    let archive = |files: &[(&str, &[u8])]| {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            builder.append_data(&mut header, path, *data).unwrap();
        }
        builder.into_inner().unwrap()
    };
    let image = |id: &str, version: &str, tag: &str| {
        let release = format!("ID=\"{id}\"\nVERSION_ID=\"{version}\"\n");
        let layer = archive(&[
            ("etc/os-release", release.as_bytes()),
            ("var/lib/rpm/rpmdb.sqlite", &database),
        ]);
        let manifest = format!(r#"[{{"RepoTags":["{tag}"],"Layers":["layer.tar"]}}]"#);
        let whole = archive(&[
            ("manifest.json", manifest.as_bytes()),
            ("layer.tar", &layer),
        ]);
        std::fs::write(dir.join(format!("{id}.tar")), whole).unwrap();
    };
    image("rocky", "9.3", "quay.io/team/app:1.2");
    image("fedora", "41", "app:fedora");

    // Three advisories: one that names the source, about another stream of its module; one
    // that names a package, and is not rated; the same again, under another id.
    let osv = stand_in(|path, body| {
        let of = |id: &str, title: &str, name: &str| {
            serde_json::json!({
                "id": id,
                "summary": title,
                "upstream": ["CVE-2026-1"],
                "affected": [{
                    "package": { "ecosystem": "Rocky Linux:9", "name": name },
                    "ranges": [{ "type": "ECOSYSTEM", "events": [{ "introduced": "0" }, { "fixed": "2:2.12-1.el9" }] }],
                }],
            })
        };
        let answer = match path {
            "/v1/querybatch" => {
                let body: serde_json::Value = serde_json::from_slice(body).unwrap();
                let results: Vec<serde_json::Value> = (body["queries"].as_array().unwrap().iter())
                    .map(|q| {
                        assert_eq!(q["package"]["ecosystem"], "Rocky Linux:9");
                        match (q["package"]["name"].as_str(), q["version"].as_str()) {
                            (Some("greeting"), Some("1:2.10-3.el9")) => {
                                serde_json::json!({ "vulns": [{ "id": "RLSA-3" }] })
                            }
                            (Some("greeting-libs"), Some("1:2.10-3.el9")) => {
                                serde_json::json!({ "vulns": [{ "id": "RLSA-1" }, { "id": "RLSA-2" }] })
                            }
                            _ => serde_json::json!({}),
                        }
                    })
                    .collect();
                serde_json::json!({ "results": results })
            }
            "/v1/vulns/RLSA-1" => of("RLSA-1", "greeting:2 security update", "greeting-libs"),
            "/v1/vulns/RLSA-2" => of("RLSA-2", "greeting:2 security update", "greeting-libs"),
            "/v1/vulns/RLSA-3" => of("RLSA-3", "greeting:3 security update", "greeting"),
            "/v1/vulns/CVE-2026-1" => serde_json::json!({
                "id": "CVE-2026-1",
                "severity": [{ "type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H" }],
            }),
            _ => return (404, serde_json::json!({})),
        };
        (200, answer)
    });
    let out = runix(&dir, &["vulns", "--image", "rocky.tar", "--osv", &osv]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let greeting = "pkg:rpm/rocky/greeting@2.10-3.el9?distro=rocky-9.3&epoch=1&rpmmod=greeting%3A2&upstream=greeting-2.10-3.el9.src.rpm";
    assert!(
        text.contains(&format!(
            "critical {greeting} RLSA-1 CVE-2026-1 greeting:2 security update · fixed in 2:2.12-1.el9"
        )),
        "{text}"
    );
    assert!(
        text.contains(
            "✗ 1 vulnerability in 3 packages (rocky.tar: quay.io/team/app:1.2, rocky 9.3)"
        ),
        "{text}"
    );

    // Its SBOM gives the same.
    let out = runix(
        &dir,
        &["sbom", "--image", "rocky.tar", "--output", "bom.json"],
    );
    assert!(out.status.success(), "{out:?}");
    let bom: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("bom.json")).unwrap()).unwrap();
    let subject = &bom["metadata"]["component"];
    assert_eq!(subject["name"], "quay.io/team/app");
    assert_eq!(subject["version"], "1.2");
    assert_eq!(bom["components"].as_array().unwrap().len(), 3);
    assert_eq!(bom["components"][1]["purl"], greeting);
    let out = runix(&dir, &["vulns", "--sbom", "bom.json", "--osv", &osv]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("✗ 1 vulnerability in 3 packages"), "{text}");

    // A jar without a name, looked for by its SHA-1; one that nobody knows; and a package
    // of npm, whose flaw says where it is.
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let deps_dev = {
        let asked = asked.clone();
        stand_in(move |path, _| {
            // Its licence is not known there, and the third time nor is the jar.
            if !path.starts_with("/v3/query") {
                return (404, serde_json::json!({}));
            }
            asked.lock().unwrap().push(path.to_owned());
            if asked.lock().unwrap().len() > 2 {
                return (404, serde_json::json!({}));
            }
            let key = |name: &str| {
                let key =
                    serde_json::json!({ "system": "MAVEN", "name": name, "version": "1.8.0" });
                serde_json::json!({ "version": { "versionKey": key } })
            };
            let results = [key("elsewhere:other"), key("org.lz4:lz4-java")];
            (200, serde_json::json!({ "results": results }))
        })
    };
    let layer = archive(&[
        (
            "app/lz4-java-1.8.0.jar",
            b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
        ),
        (
            "app/node_modules/left/package.json",
            br#"{"name":"left","version":"1.0.0","license":"ISC"}"#,
        ),
    ]);
    let whole = archive(&[
        ("manifest.json", br#"[{"Layers":["layer.tar"]}]"#),
        ("layer.tar", &layer),
    ]);
    std::fs::write(dir.join("bare.tar"), whole).unwrap();
    let left = stand_in(|path, body| {
        if path != "/v1/querybatch" {
            return (
                200,
                serde_json::json!({ "id": "GHSA-1", "summary": "bad", "affected": [] }),
            );
        }
        let body: serde_json::Value = serde_json::from_slice(body).unwrap();
        let results: Vec<serde_json::Value> = (body["queries"].as_array().unwrap().iter())
            .map(|q| match q["package"]["purl"].as_str() {
                Some("pkg:npm/left@1.0.0") => serde_json::json!({ "vulns": [{ "id": "GHSA-1" }] }),
                _ => serde_json::json!({}),
            })
            .collect();
        (200, serde_json::json!({ "results": results }))
    });
    let bare = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(args)
            .current_dir(&dir)
            .env("RUNIX_DEPS_DEV_URL", &deps_dev)
            .output()
            .unwrap()
    };
    let out = bare(&["sbom", "--image", "bare.tar"]);
    let bom: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let purls: Vec<&str> = (bom["components"].as_array().unwrap().iter())
        .filter_map(|c| c["purl"].as_str())
        .collect();
    assert_eq!(
        purls,
        ["pkg:npm/left@1.0.0", "pkg:maven/org.lz4/lz4-java@1.8.0"]
    );
    assert!(
        asked.lock().unwrap()[0].starts_with("/v3/query?hash.type=SHA1&hash.value="),
        "{asked:?}"
    );
    // The licences, as the packages say them there, else as their registry does.
    let out = bare(&["licenses", "--image", "bare.tar", "--allow", "ISC"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{text}");
    for line in [
        "✗ pkg:maven/org.lz4/lz4-java@1.8.0 no SPDX licence (",
        "2 packages, 2 licences (bare.tar), 1 refused",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    let out = bare(&["sbom", "--image", "bare.tar", "--licenses"]);
    let bom: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        bom["components"][0]["licenses"][0]["expression"], "ISC",
        "{bom}"
    );
    let out = bare(&["vulns", "--image", "bare.tar", "--osv", &left]);
    let text = String::from_utf8_lossy(&out.stdout);
    for line in [
        "pkg:npm/left@1.0.0 GHSA-1 bad · no fixed version · in app/node_modules/left/package.json",
        "not covered by OSV: 1 package (app/lz4-java-1.8.0.jar)",
        "(bare.tar: no distribution)",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }

    // Of a distribution OSV has no advisories for, that is said.
    let out = runix(&dir, &["vulns", "--image", "fedora.tar", "--osv", &osv]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("not covered by OSV: 3 packages"), "{text}");
    assert!(
        text.contains("whether they have flaws is not known"),
        "{text}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_vulnerabilities_of_a_container_image() {
    let docker = |args: &[&str]| {
        Command::new("docker")
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let image = "alpine:3.19.0";
    if !docker(&["image", "inspect", image]) && !docker(&["pull", "-q", image]) {
        eprintln!("skipped: Docker cannot pull {image} here");
        return;
    }
    let dir = folder("image-vulns");
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let osv = osv_of_alpine(asked.clone());
    // An image of the local Docker: saved, read, its packages asked of OSV.
    let out = runix(&dir, &["vulns", "--image", image, "--osv", &osv]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        text.contains("medium pkg:apk/alpine/busybox@1.36.1-r15?distro=alpine-3.19.0 ALPINE-CVE-2023-42363 CVE-2023-42363 A use-after-free vulnerability was discovered in xasprintf function in xfuncs_printf.c:344 in BusyBox v.1.36.1. · fixed in 1.36.1-r17"),
        "{text}"
    );
    // Asked once by source, and counted as `apk info` does.
    assert!(asked.lock().unwrap().len() < 15);
    assert!(
        text.contains("✓ 1 vulnerability in 15 packages (alpine:3.19.0: alpine 3.19.0)"),
        "{text}"
    );
    assert!(
        asked
            .lock()
            .unwrap()
            .iter()
            .all(|q| q["package"]["ecosystem"] == "Alpine:v3.19")
    );
    // Its archive, from `docker image save`, as JSON: medium stops the step.
    let archive = dir.join("alpine.tar");
    assert!(docker(&[
        "image",
        "save",
        image,
        "-o",
        archive.to_str().unwrap()
    ]));
    let out = runix(
        &dir,
        &[
            "vulns",
            "--image",
            "alpine.tar",
            "--osv",
            &osv,
            "--fail-on",
            "medium",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let list: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        list,
        serde_json::json!([{
            "package": "pkg:apk/alpine/busybox@1.36.1-r15?distro=alpine-3.19.0",
            "ids": ["ALPINE-CVE-2023-42363", "CVE-2023-42363"],
            "summary": "A use-after-free vulnerability was discovered in xasprintf function in xfuncs_printf.c:344 in BusyBox v.1.36.1.",
            "severity": "medium",
            "score": 5.5,
            "fixed": ["1.36.1-r17"],
            "malicious": false,
            "accepted": false,
        }])
    );
    // Neither an archive nor an image.
    let out = runix(
        &dir,
        &["vulns", "--image", "runix-no-such-image:0", "--osv", &osv],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("runix-no-such-image:0: not an archive, nor an image of the local Docker"),
        "{out:?}"
    );
}

/// A project with a crate and two npm packages, whose licences come from crates.io (a
/// stand-in) and from its package-lock.json.
#[test]
fn the_licences_of_the_packages_and_a_policy() {
    let dir = folder("licenses");
    let source = "registry+https://github.com/rust-lang/crates.io-index";
    std::fs::write(
        dir.join("Cargo.lock"),
        format!(
            "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"copyleft\", \"gone\"]\n\n[[package]]\nname = \"copyleft\"\nversion = \"1.2.3\"\nsource = \"{source}\"\n\n[[package]]\nname = \"gone\"\nversion = \"0.0.1\"\nsource = \"{source}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{ "lockfileVersion": 3, "packages": {
            "": { "name": "web" },
            "node_modules/left-pad": { "version": "1.3.0", "license": "WTFPL" },
            "node_modules/@scope/ui": { "version": "2.0.0", "license": "MIT OR Apache-2.0" }
        } }"#,
    )
    .unwrap();
    let crates = stand_in(|path, _| match path {
        "/api/v1/crates/copyleft/1.2.3" => (
            200,
            serde_json::json!({ "version": { "crate": "copyleft", "num": "1.2.3", "license": "GPL-3.0-only OR (MIT AND ISC)" } }),
        ),
        _ => (
            404,
            serde_json::json!({ "errors": [{ "detail": "Not Found" }] }),
        ),
    });
    // An empty home for Cargo: nothing unpacked here, crates.io is asked.
    let home = dir.join("cargo-home");
    std::fs::create_dir_all(&home).unwrap();
    let run = |args: &[&str]| {
        bin()
            .arg("licenses")
            .args(args)
            .args(["--crates-io", &crates])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("CARGO_HOME", &home)
            .output()
            .unwrap()
    };
    let out = run(&[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "    1 (no SPDX licence)\n    1 GPL-3.0-only OR (MIT AND ISC)\n    1 MIT OR Apache-2.0\n    1 WTFPL\n? pkg:cargo/gone@0.0.1 not on crates.io\n✓ 4 packages, 4 licences (Cargo.lock, package-lock.json)\n"
    );
    // GPL refused: the crate is still accepted under MIT and ISC.
    let out = run(&["--deny", "GPL-3.0-only"]);
    assert!(out.status.success(), "{out:?}");
    assert!(text(&out.stdout).ends_with(", 0 refused\n"), "{out:?}");
    // ISC refused too: no way left for it.
    let out = run(&["--deny", "GPL-3.0-only,ISC"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stdout)
            .contains("✗ pkg:cargo/copyleft@1.2.3 GPL-3.0-only OR (MIT AND ISC): not allowed\n"),
        "{out:?}"
    );
    assert!(text(&out.stdout).ends_with(", 1 refused\n"), "{out:?}");
    // Only those allowed: WTFPL and the crate without a licence are refused.
    let out = run(&["--allow", "MIT,ISC", "--json"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let list: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        list,
        serde_json::json!([
            { "package": "pkg:cargo/copyleft@1.2.3", "license": "GPL-3.0-only OR (MIT AND ISC)", "from": "crates.io", "refused": null },
            { "package": "pkg:cargo/gone@0.0.1", "license": null, "from": "not on crates.io", "refused": "no SPDX licence (not on crates.io)" },
            { "package": "pkg:npm/%40scope/ui@2.0.0", "license": "MIT OR Apache-2.0", "from": "package-lock.json", "refused": null },
            { "package": "pkg:npm/left-pad@1.3.0", "license": "WTFPL", "from": "package-lock.json", "refused": "WTFPL: not allowed" },
        ])
    );
    // The same licences, written in the SBOM: in CycloneDX, an expression for each
    // package that has one; in SPDX, declared, and not asserted for the one without.
    let sbom = |format: &str| {
        let out = bin()
            .args(["sbom", "--licenses", "--format", format])
            .args(["--crates-io", &crates, "--output", "bom.json"])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("CARGO_HOME", &home)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(
            text(&out.stderr)
                .starts_with("✓ 4 packages from Cargo.lock, package-lock.json · 3 with a licence"),
            "{out:?}"
        );
        serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(dir.join("bom.json")).unwrap(),
        )
        .unwrap()
    };
    let bom = sbom("cyclonedx");
    let licensed: Vec<(String, serde_json::Value)> = bom["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["purl"].as_str().unwrap().to_owned(),
                c["licenses"].clone(),
            )
        })
        .collect();
    assert_eq!(
        licensed,
        [
            (
                "pkg:cargo/copyleft@1.2.3".to_owned(),
                serde_json::json!([{ "expression": "GPL-3.0-only OR (MIT AND ISC)" }])
            ),
            ("pkg:cargo/gone@0.0.1".to_owned(), serde_json::Value::Null),
            (
                "pkg:npm/%40scope/ui@2.0.0".to_owned(),
                serde_json::json!([{ "expression": "MIT OR Apache-2.0" }])
            ),
            (
                "pkg:npm/left-pad@1.3.0".to_owned(),
                serde_json::json!([{ "expression": "WTFPL" }])
            ),
        ]
    );
    let doc = sbom("spdx");
    let declared: Vec<&str> = doc["packages"]
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
        .map(|p| p["licenseDeclared"].as_str().unwrap())
        .collect();
    assert_eq!(
        declared,
        [
            "GPL-3.0-only OR (MIT AND ISC)",
            "NOASSERTION",
            "MIT OR Apache-2.0",
            "WTFPL"
        ]
    );
    // Without --licenses, none is looked up, nor written.
    let out = bin()
        .args(["sbom", "--output", "bare.json"])
        .current_dir(&dir)
        .env("CARGO_HOME", &home)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let bare = std::fs::read_to_string(dir.join("bare.json")).unwrap();
    assert!(!bare.contains("\"licenses\":"), "{bare}");
}

/// An artifact kept by a server, its signature checked from the command line against
/// the key of the server, and files checked against it.
#[test]
fn an_artifact_signed_by_the_server_is_verified() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-signed-token-0123456789";
    let dir = folder("signed");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    // Its policy: SHA3-256 too, beside the SHA-256.
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
        "--artifact-hashes",
        "sha3-256",
    ]);
    let mut first = String::new();
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("signed-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: mkdir -p dist && echo binary > dist/app && echo notes > dist/NOTES\n      - artifact: {{ upload: dist, name: dist }}\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        text(&out.stdout).trim().to_owned()
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let out = run(&["pipeline", "submit", "--wait"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["release", "key"]);
    assert!(out.status.success(), "{out:?}");
    let key = text(&out.stdout).trim().to_owned();
    assert_eq!(key.len(), 64, "{key}");
    std::fs::write(dir.join("server.pub"), &key).unwrap();
    // The same bytes as the job wrote, here.
    std::fs::write(dir.join("app"), "binary\n").unwrap();
    let verify = |key: &str, files: &[&str]| {
        let mut args = vec![
            "artifacts",
            "verify",
            "--pipeline",
            "1",
            "--job",
            "build",
            "--artifact",
            "dist",
            "--key",
            key,
        ];
        args.extend(files);
        run(&args)
    };
    let out = verify("server.pub", &["app"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        format!(
            "✓ artifact dist of build signed by {}… · commit {} · pipeline #1 · 2 files\n✓ app is dist/app\n",
            &key[..16],
            &commit[..12]
        )
    );
    // Listed, the newest pipeline first, with where each comes from.
    let out = run(&["artifacts", "list"]);
    assert!(out.status.success(), "{out:?}");
    let listed = text(&out.stdout);
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 2, "{listed}");
    assert!(lines[0].starts_with("#1 "), "{listed}");
    assert!(
        lines[0].contains(" · job build · dist · 2 files · ")
            && lines[0].contains(&commit[..12])
            && lines[0].ends_with(" · signed"),
        "{listed}"
    );
    assert_eq!(lines[1], "1 artifact");
    let out = run(&["artifacts", "list", "--name", "other", "--per-page", "5"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out.stdout), "page 1 of 1 · no artifact\n");
    let out = run(&["artifacts", "list", "--pipeline", "release", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(json.as_array().is_some(), "{json}");

    // Downloaded, then checked by verify: the commands go together.
    let out = run(&[
        "artifacts",
        "download",
        "--pipeline",
        "1",
        "--job",
        "build",
        "--to",
        "got",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        format!(
            "✓ dist · 2 files · 0.0 MB → {}\n",
            Path::new("got").join("dist").display()
        )
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("got/dist/app")).unwrap(),
        "binary\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("got/dist/NOTES")).unwrap(),
        "notes\n"
    );
    let out = verify("server.pub", &["got/dist"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        text(&out.stdout).contains("✓ got/dist/app is dist/app"),
        "{out:?}"
    );
    // As the specification names it, one artifact, as JSON.
    let out = run(&[
        "artifact",
        "download",
        "--pipeline",
        "1",
        "--job",
        "build",
        "--artifact",
        "dist",
        "--to",
        "again",
        "--json",
    ]);
    assert!(out.status.success(), "{out:?}");
    let list: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2, "{list}");
    let app = list
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "app")
        .unwrap();
    assert_eq!(app["artifact"], "dist");
    assert_eq!(app["size"], 7);
    // The SHA-256 of "binary\n", as `sha256sum` gives it.
    let sha = Command::new("sha256sum")
        .arg(dir.join("again/dist/app"))
        .output()
        .unwrap();
    assert_eq!(
        app["sha256"].as_str(),
        text(&sha.stdout).split_whitespace().next()
    );
    assert!(dir.join("again/dist/app").exists());
    // All of the pipeline as one archive, checked against its SHA256SUMS.
    for output in ["all.tar.gz", "all.tar", "all.zip"] {
        let out = run(&[
            "artifacts",
            "archive",
            "--pipeline",
            "1",
            "--output",
            output,
        ]);
        assert!(out.status.success(), "{out:?}");
        let said = text(&out.stdout);
        assert!(
            said.starts_with(&format!(
                "✓ {output} · 2 files (0.0 MB), each checked against its SHA-256 and SHA3-256 · "
            )),
            "{said}"
        );
        assert!(dir.join(output).exists());
    }
    // The plain TAR, as the usual tools read it: unpacked by tar, checked by sha256sum.
    let unpacked = dir.join("unpacked");
    std::fs::create_dir_all(&unpacked).unwrap();
    let out = Command::new("tar")
        .arg("-xf")
        .arg(dir.join("all.tar"))
        .arg("-C")
        .arg(&unpacked)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = Command::new("sha256sum")
        .args(["--check", "SHA256SUMS"])
        .current_dir(&unpacked)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out.stdout).matches(": OK").count(), 2, "{out:?}");
    let out = run(&["artifacts", "archive", "--pipeline", "1"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.join("pipeline-1-artifacts.zip").exists());
    let out = run(&[
        "artifacts",
        "archive",
        "--pipeline",
        "1",
        "--output",
        "all.rar",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("name it .zip, .tar, .tar.gz or .tgz"),
        "{out:?}"
    );
    let out = run(&["artifacts", "archive", "--pipeline", "1", "--job", "nope"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(text(&out.stderr).contains("refused (404)"), "{out:?}");
    // The newest version, without knowing the pipeline.
    let out = run(&[
        "artifacts",
        "download",
        "--latest",
        "--artifact",
        "dist",
        "--to",
        "newest",
    ]);
    assert!(out.status.success(), "{out:?}");
    let said = text(&out.stdout);
    assert!(
        said.starts_with(&format!(
            "dist: newest of pipeline #1 · job build · commit {} · branch ",
            &commit[..12]
        )) && said.contains("\n✓ dist · 2 files"),
        "{said}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("newest/dist/app")).unwrap(),
        "binary\n"
    );
    let out = run(&[
        "artifacts",
        "download",
        "--latest",
        "--artifact",
        "dist",
        "--branch",
        "nope",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("no artifact dist kept by a job that passed (branch nope)"),
        "{out:?}"
    );
    let out = run(&["artifacts", "download", "--latest"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let out = run(&["artifacts", "download", "--pipeline", "1", "--job", "nope"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("pipeline #1 has no job nope"),
        "{out:?}"
    );

    // A file it does not hold.
    std::fs::write(dir.join("app"), "binary, changed\n").unwrap();
    let out = verify("server.pub", &["app"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("app is not a file of artifact dist"),
        "{out:?}"
    );
    // Another key: the signature does not hold.
    let other = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    let out = verify(other, &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("artifact dist of build:"),
        "{out:?}"
    );
    // An artifact it does not have.
    let out = run(&[
        "artifacts",
        "verify",
        "--pipeline",
        "1",
        "--job",
        "build",
        "--artifact",
        "nope",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("job build of pipeline #1 kept no artifact nope"),
        "{out:?}"
    );

    // Its file changed on the disk of the server: refused, and nothing written here.
    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                files(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut stored = Vec::new();
    files(&data, &mut stored);
    let kept = stored
        .iter()
        .find(|p| std::fs::read(p).is_ok_and(|b| b == b"binary\n"))
        .unwrap_or_else(|| panic!("{stored:?}"));
    std::fs::write(kept, "binary, swapped\n").unwrap();
    let out = run(&[
        "artifacts",
        "download",
        "--pipeline",
        "1",
        "--job",
        "build",
        "--to",
        "swapped",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(text(&out.stderr).contains("refused"), "{out:?}");
    let mut left = Vec::new();
    files(&dir.join("swapped"), &mut left);
    assert!(
        !left
            .iter()
            .any(|p| p.ends_with("app") || p.to_string_lossy().ends_with(".part")),
        "{left:?}"
    );
    // No archive either, and nothing left of one.
    let out = run(&[
        "artifacts",
        "archive",
        "--pipeline",
        "1",
        "--output",
        "bad.zip",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(text(&out.stderr).contains("refused (500)"), "{out:?}");
    assert!(!dir.join("bad.zip").exists() && !dir.join(".bad.zip.part").exists());

    // Many small files come together: more than an address may ask at once.
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  many:\n    runner: {os}\n    matrix: {{ v: [1] }}\n    steps:\n      - run: mkdir -p out/sub && for i in $(seq 1 450); do echo \"file $i\" > out/sub/$i.txt; done && chmod +x out/sub/7.txt\n      - artifact: {{ upload: out, name: many files }}\n"
        ),
    )
    .unwrap();
    git(&["commit", "--quiet", "-am", "many files"]);
    let out = run(&["pipeline", "submit", "--wait"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["artifacts", "list", "--name", "many files", "--json"]);
    let listed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let job = listed[0]["job_id"].as_str().unwrap().to_owned();
    let download = |to: &str| {
        run(&[
            "artifacts",
            "download",
            "--pipeline",
            "2",
            "--job",
            &job,
            "--to",
            to,
        ])
    };
    let out = download("many");
    assert!(out.status.success(), "{out:?}");
    assert!(
        text(&out.stdout).starts_with("✓ many files · 450 files · "),
        "{out:?}"
    );
    let sub = dir.join("many/many files/sub");
    assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 450);
    for n in [1, 7, 450] {
        let file = std::fs::read_to_string(sub.join(format!("{n}.txt"))).unwrap();
        assert_eq!(file, format!("file {n}\n"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |n: u32| {
            let about = std::fs::metadata(sub.join(format!("{n}.txt"))).unwrap();
            about.permissions().mode() & 0o111
        };
        assert!(mode(7) != 0 && mode(8) == 0);
    }
    // One is damaged on the server: no archive is made, and the file is named.
    let mut stored = Vec::new();
    files(&data, &mut stored);
    let kept = stored
        .iter()
        .find(|p| std::fs::read(p).is_ok_and(|b| b == b"file 450\n"))
        .unwrap_or_else(|| panic!("{stored:?}"));
    std::fs::write(kept, "file 45O\n").unwrap();
    let out = download("damaged");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("many files/sub/450.txt: refused (500)"),
        "{out:?}"
    );
}

/// `runix dast` against a small application that reflects its parameter: high, so the
/// step fails; ignored, it passes; as JSON.
#[test]
fn the_dynamic_analysis_of_a_running_application() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let app = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let target = line.split(' ').nth(1).unwrap_or("/").to_owned();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
            }
            let (status, body) = match target.split_once('?') {
                None if target == "/" => (200, "<a href=\"/hello?name=you\">hi</a>".to_owned()),
                Some(("/hello", query)) => {
                    let name = query.trim_start_matches("name=");
                    let name = name
                        .replace("%22", "\"")
                        .replace("%27", "'")
                        .replace("%3C", "<")
                        .replace("%3E", ">");
                    (200, format!("<p>Hello {name}</p>"))
                }
                _ => (404, "nothing".to_owned()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: text/html\r\nContent-Security-Policy: frame-ancestors 'none'\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let dir = folder("dast");
    let out = runix(&dir, &["dast", &app]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        format!(
            "high xss-reflected {app}/hello parameter name comes back unescaped\n✗ 1 finding on 2 pages\n"
        )
    );
    let out = runix(&dir, &["dast", &app, "--ignore", "xss-reflected"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out.stdout), "✓ 0 findings on 2 pages\n");
    let out = runix(&dir, &["dast", &app, "--json", "--fail-on", "never"]);
    assert!(out.status.success(), "{out:?}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["pages"], 2);
    assert_eq!(json["findings"][0]["rule"], "xss-reflected");
    assert_eq!(json["findings"][0]["severity"], "high");
    let out = runix(&dir, &["dast", "http://127.0.0.1:9/"]);
    assert_eq!(out.status.code(), Some(1));
}

/// The cost and efficiency of the runners, from a real server where a real agent ran a
/// job that passed and one that failed after it: their machine time, their wait for a
/// machine, the capacity lost, and the cost from the rates given.
#[test]
fn the_cost_and_efficiency_of_the_runners() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-efficiency-token-0123456789";
    let dir = folder("efficiency");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("efficiency-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: sleep 1\n  check:\n    runner: {os}\n    needs: [build]\n    steps:\n      - run: sleep 1 && exit 3\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    // The pipeline fails: its second job does.
    let out = run(&["pipeline", "submit", "--wait"]);
    assert!(!out.status.success(), "{out:?}");

    let out = run(&[
        "efficiency",
        "--since",
        "1h",
        "--rate",
        &format!("{os}=0.5"),
        "--json",
    ]);
    assert!(out.status.success(), "{out:?}");
    let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (r["pipelines"].as_u64(), r["jobs"].as_u64()),
        (Some(1), Some(2)),
        "{r}"
    );
    let busy = r["busy_ms"].as_u64().unwrap();
    assert!((2_000..60_000).contains(&busy), "{r}");
    let runner = &r["by_runner"][0];
    assert_eq!(
        (runner["name"].as_str(), runner["jobs"].as_u64()),
        (Some(os), Some(2)),
        "{r}"
    );
    assert_eq!(runner["busy_ms"].as_u64(), Some(busy));
    let failed = r["lost"]["failed_ms"].as_u64().unwrap();
    assert!((1_000..busy).contains(&failed), "{r}");
    assert_eq!(runner["lost_ms"].as_u64(), Some(failed));
    assert_eq!(r["by_machine"][0]["jobs"].as_u64(), Some(2), "{r}");
    // Both waited for the machine once they could start: the first from its submission,
    // the second from the end of the first.
    assert_eq!(r["queue"]["jobs"].as_u64(), Some(2), "{r}");
    assert!(r["queue"]["max_ms"].as_u64().unwrap() < 30_000, "{r}");
    assert_eq!(r["queue"]["waiting_now"].as_u64(), Some(0));
    let cost = r["cost"]["total"].as_f64().unwrap();
    assert!((cost - busy as f64 / 60_000.0 * 0.5).abs() < 1e-9, "{r}");

    let out = run(&[
        "efficiency",
        "--since",
        "1h",
        "--rate",
        &format!("{os}=0.5"),
    ]);
    assert!(out.status.success(), "{out:?}");
    let shown = text(&out.stdout);
    assert!(shown.contains("1 pipeline · 2 jobs · "), "{shown}");
    assert!(
        shown.contains("Queue 2 jobs for a machine once ready"),
        "{shown}"
    );
    assert!(
        shown.contains("Capacity lost ") && shown.contains("0 jobs retried"),
        "{shown}"
    );
    assert!(shown.contains("Estimated cost "), "{shown}");
    // Without rates, no cost; before the period, nothing.
    let out = run(&["efficiency", "--since", "1h"]);
    assert!(!text(&out.stdout).contains("cost"), "{out:?}");
    let out = run(&[
        "efficiency",
        "--since",
        "2020-01-01",
        "--until",
        "2020-02-01",
        "--json",
    ]);
    let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (r["jobs"].as_u64(), r["queue"]["jobs"].as_u64()),
        (Some(0), Some(0))
    );
    let out = run(&["efficiency", "--rate", "linux"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("RUNNER=COST_PER_MINUTE"),
        "{out:?}"
    );
}

/// The lineage of a release from the command line: every link holds, a file is traced
/// back to its release, and a file changed on the server breaks the lineage.
#[test]
fn the_lineage_of_a_release() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-lineage-token-0123456789";
    let dir = folder("lineage");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("lineage-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: mkdir -p dist && echo binary > dist/app\n      - artifact: {{ upload: dist, name: dist }}\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        text(&out.stdout).trim().to_owned()
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let out = run(&["pipeline", "submit", "--wait"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["release", "create", "--pipeline", "1", "--version", "1.0.0"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["release", "publish", "1.0.0"]);
    assert!(out.status.success(), "{out:?}");

    let out = run(&["release", "lineage", "1.0.0"]);
    assert!(out.status.success(), "{out:?}");
    let shown = text(&out.stdout);
    for line in [
        "release 1.0.0 published".to_owned(),
        format!("✓ commit    {}…", &commit[..12]),
        "✓ pipeline  #1".to_owned(),
        "✓ job       build".to_owned(),
        "✓ artifact  build/dist".to_owned(),
        "· sbom      (none)".to_owned(),
        "✓ signature ".to_owned(),
        "· never deployed".to_owned(),
        "✓ the lineage holds".to_owned(),
    ] {
        assert!(shown.contains(&line), "{line} in\n{shown}");
    }
    let out = run(&["release", "lineage", "1.0.0", "--json"]);
    let l: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(l["holds"], true);
    assert_eq!(l["links"][3]["check"]["state"], "holds", "{l}");

    // A copy of the file, wherever it is, is traced back to its release.
    std::fs::write(dir.join("downloaded"), "binary\n").unwrap();
    let out = run(&["release", "lineage", "--file", "downloaded"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        text(&out.stdout).starts_with("✓ downloaded is dist/app of release 1.0.0\n"),
        "{out:?}"
    );
    std::fs::write(dir.join("other"), "something else\n").unwrap();
    let out = run(&["release", "lineage", "--file", "other"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("other is a file of no release"),
        "{out:?}"
    );

    // The file changed on the disk of the server: the lineage no longer holds.
    let sha = text(
        &Command::new("sha256sum")
            .arg(dir.join("downloaded"))
            .output()
            .unwrap()
            .stdout,
    )[..64]
        .to_owned();
    std::fs::write(
        data.join("artifacts/blobs").join(&sha[..2]).join(&sha),
        "tampered\n",
    )
    .unwrap();
    let out = run(&["release", "lineage", "1.0.0"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stdout).contains("✗ artifact  build/dist     1 file, 7 bytes — app: damaged"),
        "{out:?}"
    );
    assert!(
        text(&out.stderr).contains("the lineage of 1.0.0 does not hold"),
        "{out:?}"
    );
}

/// A pipeline simulated on a server from the command line: where its jobs would go,
/// what would stop it (exit code 1), and nothing queued.
#[test]
fn a_pipeline_simulated_on_a_server() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-simulate-token-0123456789";
    let dir = folder("simulate");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("simulate-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--name",
        "builder",
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    let other = if os == "macos" { "windows" } else { "macos" };
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    let good = format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: 'true'\n  test:\n    runner: {os}\n    needs: [build]\n    steps:\n      - run: 'true'\n"
    );
    std::fs::write(dir.join(".runix/pipeline.yml"), &good).unwrap();
    std::fs::write(
        dir.join("bundle.yml"),
        format!("{good}  bundle:\n    runner: {other}\n    steps:\n      - run: 'true'\n"),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    // The agent has registered once its first request is answered.
    let started = std::time::Instant::now();
    let shown = loop {
        let out = run(&["pipeline", "simulate"]);
        let shown = text(&out.stdout);
        if shown.contains("on builder") {
            assert!(out.status.success(), "{out:?}");
            break shown;
        }
        assert!(started.elapsed().as_secs() < 20, "{out:?}");
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    for line in [
        "◇ simulation of main · 2 jobs · 2 stages · nothing runs",
        "stage 1\n  build",
        "stage 2\n  test",
        "· on builder · time unknown",
        "Estimate none: no job of it ever passed on this server",
        "✓ nothing would stop it",
    ] {
        assert!(shown.contains(line), "{line} in\n{shown}");
    }
    let out = run(&["pipeline", "simulate", "bundle.yml"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let shown = text(&out.stdout);
    assert!(shown.contains("no machine"), "{shown}");
    assert!(
        shown.contains("✗ bundle: no machine of the server can run it"),
        "{shown}"
    );
    let out = run(&["pipeline", "simulate", "bundle.yml", "--json"]);
    let s: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(s["jobs"][0]["placement"], "builder", "{s}");
    assert_eq!(s["problems"].as_array().unwrap().len(), 1, "{s}");
    // Nothing was submitted.
    let pipelines = Command::new("curl")
        .args(["-s", "-H"])
        .arg(format!("Authorization: Bearer {TOKEN}"))
        .arg(format!("{address}/api/v1/pipelines"))
        .output()
        .unwrap();
    assert_eq!(text(&pipelines.stdout).trim(), "[]");
}

/// `runix cache` with a real server and a real agent: a job that keeps a cache runs,
/// is reused, then runs again twice because `Cargo.lock` changed; the report gives its
/// runs, how often it was reused, what invalidated it, the file behind it, and what
/// keeps it from being reused.
#[test]
fn the_caches_of_the_jobs_explained() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-cache-token-0123456789";
    let dir = folder("cache-report");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("cache-report-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/app.txt"), "app\n").unwrap();
    std::fs::write(dir.join("Cargo.lock"), "1\n").unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    cache:\n      inputs: ['src/**', Cargo.lock]\n    steps:\n      - checkout\n      - run: sleep 0.3 && cat src/app.txt\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    // Before any run, nothing to say.
    let out = run(&["cache", "--since", "1h"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        text(&out.stdout).contains("no run of a job that keeps a cache"),
        "{out:?}"
    );
    // Ran, then reused; then Cargo.lock changes twice.
    for lock in [None, None, Some("2\n"), Some("3\n")] {
        if let Some(lock) = lock {
            std::fs::write(dir.join("Cargo.lock"), lock).unwrap();
            git(&["commit", "--quiet", "-am", "lock"]);
        }
        let out = run(&["pipeline", "submit", "--wait"]);
        assert!(out.status.success(), "{out:?}");
    }

    let out = run(&["cache", "--since", "1h", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (
            r["runs"].as_u64(),
            r["hits"].as_u64(),
            r["misses"].as_u64(),
            r["shared"].as_u64()
        ),
        (Some(4), Some(1), Some(3), Some(0)),
        "{r}"
    );
    assert!(r["saved_ms"].as_u64().unwrap() >= 300, "{r}");
    assert_eq!(r["causes"][0]["name"], "inputs", "{r}");
    assert_eq!(r["causes"][0]["count"], 2, "{r}");
    assert_eq!(r["causes"][1]["name"], "new", "{r}");
    assert_eq!(r["files"][0]["name"], "Cargo.lock", "{r}");
    assert_eq!(r["files"][0]["count"], 2, "{r}");
    let job = &r["jobs"][0];
    assert_eq!(job["job"], "build", "{r}");
    assert_eq!(job["last"], "ran: Cargo.lock changed", "{r}");

    let out = run(&["cache", "--since", "1h"]);
    assert!(out.status.success(), "{out:?}");
    let shown = text(&out.stdout);
    assert!(
        shown.contains("1 job · 25% reused (1 of 4 runs, 0 from another machine)"),
        "{shown}"
    );
    assert!(
        shown.contains("Misses by cause inputs 2 · new 1"),
        "{shown}"
    );
    assert!(
        shown.contains("Files that invalidate the most Cargo.lock (2)"),
        "{shown}"
    );
    assert!(
        shown.contains(
            "! build: its inputs changed in 2 of its 4 runs, Cargo.lock the most (2 times)"
        ),
        "{shown}"
    );
    // Before the period, nothing; a period that ends before it starts is refused.
    let out = run(&[
        "cache",
        "--since",
        "2020-01-01",
        "--until",
        "2020-02-01",
        "--json",
    ]);
    let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["runs"].as_u64(), Some(0));
    let out = run(&["cache", "--since", "1h", "--until", "2h"]);
    assert!(!out.status.success());
}

/// `runix analytics` with a real server and a real agent: pipelines on two branches,
/// one of which fails; two releases, one published; deployments to two environments,
/// one of which fails, and a rollback. The report counts them, times them, compares the
/// branches and the period before.
#[test]
fn analytics_of_pipelines_jobs_and_deliveries() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-analytics-token-0123456789";
    let dir = folder("analytics");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("analytics-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - checkout\n      - run: sleep 0.2\n  test:\n    runner: {os}\n    needs: [build]\n    steps:\n      - checkout\n      - run: sleep 0.2 && test ! -f broken\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        out
    };
    // main: passes (#1), then fails (#2); feature: passes (#3).
    ok(&["pipeline", "submit", "--branch", "main", "--wait"]);
    std::fs::write(dir.join("broken"), "").unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "broken"]);
    let out = run(&["pipeline", "submit", "--branch", "main", "--wait"]);
    assert!(!out.status.success(), "{out:?}");
    git(&["rm", "--quiet", "broken"]);
    git(&["commit", "--quiet", "-m", "fixed"]);
    ok(&["pipeline", "submit", "--branch", "feature", "--wait"]);

    // Two releases, one published; staging gets both then rolls back; prod fails.
    ok(&["release", "create", "--pipeline", "1", "--version", "1.0.0"]);
    ok(&["release", "create", "--pipeline", "3", "--version", "1.1.0"]);
    ok(&["release", "publish", "1.0.0"]);
    ok(&["env", "set", "staging", "--deploy", "true", "--runner", os]);
    ok(&["env", "set", "prod", "--deploy", "exit 1", "--runner", os]);
    // The files of the release: said by the environment; this release has none.
    let set = ["env", "set", "files", "--deploy", "true", "--files", "dist"];
    ok(&set);
    let shown = ok(&["env", "show", "files"]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(
        shown.contains("the files of the release, in dist/"),
        "{shown}"
    );
    let out = run(&["deploy", "1.0.0", "--to", "files"]);
    let why = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !out.status.success() && why.contains("release 1.0.0 has no file"),
        "{why}"
    );
    ok(&["deploy", "1.0.0", "--to", "staging", "--wait"]);
    ok(&["deploy", "1.1.0", "--to", "staging", "--wait"]);
    let out = run(&["deploy", "1.0.0", "--to", "prod", "--wait"]);
    assert!(!out.status.success(), "{out:?}");
    ok(&["env", "rollback", "staging"]);

    let report = |extra: &[&str]| -> serde_json::Value {
        let mut args = vec!["analytics", "--since", "1h", "--json"];
        args.extend_from_slice(extra);
        serde_json::from_slice(&ok(&args).stdout).unwrap()
    };
    // The rollback runs on its own: until it is over.
    let started = std::time::Instant::now();
    let r = loop {
        let r = report(&[]);
        if r["delivery"]["rollbacks"] == 1 {
            break r;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "{r}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    assert_eq!(
        (
            r["pipelines"].as_u64(),
            r["passed"].as_u64(),
            r["failed"].as_u64()
        ),
        (Some(3), Some(2), Some(1)),
        "{r}"
    );
    assert!(r["durations"]["median_ms"].as_u64().unwrap() >= 400, "{r}");
    let test = &r["jobs"][0];
    assert_eq!(test["job"], "test", "{r}");
    assert_eq!(
        (test["runs"].as_u64(), test["failed"].as_u64()),
        (Some(3), Some(1)),
        "{r}"
    );
    assert_eq!(r["jobs"][1]["failed"], 0, "{r}");
    let d = &r["delivery"];
    assert_eq!(
        (
            d["releases"].as_u64(),
            d["published"].as_u64(),
            d["deployments"].as_u64(),
            d["failed"].as_u64(),
            d["rollbacks"].as_u64()
        ),
        (Some(2), Some(1), Some(3), Some(1), Some(1)),
        "{r}"
    );
    assert_eq!(d["by_environment"][0]["name"], "staging", "{r}");
    assert_eq!(d["by_environment"][0]["deployments"], 2, "{r}");
    assert_eq!(d["by_environment"][1]["name"], "prod", "{r}");
    assert_eq!(d["by_environment"][1]["failed"], 1, "{r}");

    // main against feature; the period before had nothing.
    let r = report(&["--branch", "main", "--against", "branch:feature"]);
    assert_eq!(r["current"]["pipelines"], 2, "{r}");
    assert_eq!(r["current"]["failed"], 1, "{r}");
    assert_eq!(r["against"]["pipelines"], 1, "{r}");
    assert_eq!(r["against"]["branch"], "feature", "{r}");
    let r = report(&["--against", "previous"]);
    assert_eq!(r["against"]["pipelines"], 0, "{r}");

    let shown = text(
        &ok(&[
            "analytics",
            "--since",
            "1h",
            "--branch",
            "main",
            "--against",
            "branch:feature",
        ])
        .stdout,
    );
    assert!(shown.contains(" · branch main"), "{shown}");
    assert!(
        shown.contains("2 pipelines · 50% passed · 1 passed, 1 failed, 0 cancelled · median "),
        "{shown}"
    );
    assert!(
        shown.contains("against branch feature: 1 pipeline · 100% passed")
            && shown.contains("(-50 pts of success, median "),
        "{shown}"
    );
    assert!(
        shown.contains("Delivery 2 releases (1 published) · 3 deployments (1 failed) · 1 rollback"),
        "{shown}"
    );
    assert!(
        shown.contains("  staging · 2 deployments · 0 failed · 1 rollback"),
        "{shown}"
    );
    let out = run(&["analytics", "--against", "yesterday"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("`previous`, or `branch:NAME`"),
        "{out:?}"
    );

    // Compared by branch: each one's pipelines and jobs.
    let r = report(&["--by", "branch"]);
    assert_eq!(r["by"], "branch", "{r}");
    assert_eq!(r["report"]["pipelines"], 3, "{r}");
    let groups = r["groups"].as_array().unwrap();
    let keys: Vec<&str> = groups.iter().map(|g| g["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["feature", "main"], "{r}");
    let main = &groups[1];
    assert_eq!(
        (
            main["pipelines"]["pipelines"].as_u64(),
            main["pipelines"]["failed"].as_u64(),
            main["runs"].as_u64(),
            main["failed"].as_u64()
        ),
        (Some(2), Some(1), Some(4), Some(1)),
        "{r}"
    );
    assert!(main["waited"]["count"].as_u64().unwrap() == 4, "{r}");
    // By commit: the three commits; by platform and runner: the jobs, every one here.
    assert_eq!(
        report(&["--by", "commit"])["groups"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let r = report(&["--by", "platform"]);
    let groups = r["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{r}");
    assert_eq!(groups[0]["key"], os, "{r}");
    assert_eq!(
        (groups[0]["runs"].as_u64(), groups[0]["failed"].as_u64()),
        (Some(6), Some(1)),
        "{r}"
    );
    assert!(groups[0].get("pipelines").is_none(), "{r}");
    let r = report(&["--by", "runner"]);
    assert_eq!(r["groups"][0]["runs"], 6, "{r}");
    // By job: the runs of each job of the workflow, the same six together.
    let r = report(&["--by", "job"]);
    let groups = r["groups"].as_array().unwrap();
    assert!(groups.len() > 1, "{r}");
    assert_eq!(
        groups
            .iter()
            .map(|g| g["runs"].as_u64().unwrap())
            .sum::<u64>(),
        6,
        "{r}"
    );
    assert!(groups.iter().all(|g| g.get("pipelines").is_none()), "{r}");
    // By environment: the pipelines of the deployments, which the others leave out:
    // prod's failed, staging's (two deployments, a rollback) passed.
    let r = report(&["--by", "environment"]);
    let groups = r["groups"].as_array().unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|g| (
                g["key"].as_str().unwrap(),
                g["pipelines"]["passed"].as_u64().unwrap(),
                g["pipelines"]["failed"].as_u64().unwrap(),
                g["failed"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        [("prod", 0, 1, 1), ("staging", 3, 0, 0)],
        "{r}"
    );
    let shown = text(&ok(&["analytics", "--since", "1h", "--by", "branch"]).stdout);
    assert!(
        shown.contains("branch   pipelines  passed  median  jobs  failed"),
        "{shown}"
    );
    assert!(
        shown
            .lines()
            .any(|l| l.starts_with("main ") && l.contains(" 2     50% ")),
        "{shown}"
    );
    let out = run(&["analytics", "--by", "colour"]);
    assert!(
        !out.status.success()
            && text(&out.stderr).contains("--by `colour`: branch, commit, project"),
        "{out:?}"
    );
}

/// The server started with `--log-format json` and the level asked; the requests made
/// to it; what it wrote on its standard error, one JSON object a line.
fn json_log_of_a_server(name: &str, level: &str) -> Vec<serde_json::Value> {
    use std::io::BufRead;
    let dir = folder(name);
    let errors = dir.join("server.log");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--log-format", "json"])
            .args(["--data", dir.join("data").to_str().unwrap()])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "log-test-token-0123456789abcdef")
            .env("RUNIX_LOG", level)
            .stdout(std::process::Stdio::piped())
            .stderr(std::fs::File::create(&errors).unwrap())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let call = |path: &str, token: bool| {
        let mut request = http.get(format!("{address}{path}"));
        if token {
            request = request.header("Authorization", "Bearer log-test-token-0123456789abcdef");
        }
        request.call().unwrap().status().as_u16()
    };
    assert_eq!(call("/api/v1/pipelines", true), 200);
    assert_eq!(call("/api/v1/pipelines", false), 401);
    assert_eq!(call("/api/v1/pipelines/999", true), 404);
    assert_eq!(call("/api/v1/health", true), 200);
    drop(server);
    std::fs::read_to_string(&errors)
        .unwrap()
        .lines()
        .filter(|l| l.starts_with('{'))
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect()
}

#[test]
fn the_server_logs_its_requests_as_json_at_the_level_asked() {
    let requests = |log: &[serde_json::Value]| -> Vec<(String, String, u64, String)> {
        log.iter()
            .filter(|e| e["target"] == "runix::http")
            .map(|e| {
                assert_eq!(e["message"], "request");
                assert!(e["millis"].as_f64().unwrap() >= 0.0, "{e}");
                // An RFC 3339 time, in UTC.
                let time = e["timestamp"].as_str().unwrap();
                assert!(time.len() > 20 && time.ends_with('Z'), "{e}");
                (
                    e["level"].as_str().unwrap().to_owned(),
                    e["method"].as_str().unwrap().to_owned(),
                    e["status"].as_u64().unwrap(),
                    e["route"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    // At `info`: each request by its route, never its path; the health check, which
    // the monitoring calls all the time, is left to `debug`.
    let log = json_log_of_a_server("log-info", "info");
    assert_eq!(
        requests(&log),
        [
            ("INFO".into(), "GET".into(), 200, "/api/v1/pipelines".into()),
            ("INFO".into(), "GET".into(), 401, "/api/v1/pipelines".into()),
            (
                "INFO".into(),
                "GET".into(),
                404,
                "/api/v1/pipelines/{pipeline}".into()
            ),
        ]
    );
    // At `debug`, the health check too.
    let log = json_log_of_a_server("log-debug", "warn,runix::http=debug");
    let debug = requests(&log);
    assert_eq!(debug.len(), 4, "{debug:?}");
    assert_eq!(
        debug[3],
        ("DEBUG".into(), "GET".into(), 200, "/api/v1/health".into())
    );
    // At `warn`: none of them.
    let log = json_log_of_a_server("log-warn", "warn");
    assert!(requests(&log).is_empty(), "{log:?}");

    // In a file, turned over once it is full, and nothing on the standard error.
    let dir = folder("log-file");
    let errors = dir.join("errors");
    let server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--log-format", "json"])
            .args(["--data", "data", "--log-file", "logs/server.log"])
            .args(["--log-rotate", "2KB", "--log-keep", "2"])
            .current_dir(&dir)
            .env("RUNIX_TOKEN", "log-test-token-0123456789abcdef")
            .env("RUNIX_LOG", "runix::http=trace")
            .stdout(std::process::Stdio::piped())
            .stderr(std::fs::File::create(&errors).unwrap())
            .spawn()
            .unwrap(),
    );
    let mut server = server;
    let mut first = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(server.0.stdout.take().unwrap()),
        &mut first,
    )
    .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap()
        .to_owned();
    for _ in 0..60 {
        ureq::get(format!("{address}/health")).call().unwrap();
    }
    drop(server);
    let mut lines = 0;
    for name in ["server.log", "server.log.1", "server.log.2"] {
        let text = std::fs::read_to_string(dir.join("logs").join(name)).unwrap();
        assert!(!text.is_empty() && text.len() <= 2000, "{name}: {text}");
        for line in text.lines() {
            let event: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(event["target"], "runix::http");
            lines += 1;
        }
    }
    assert!((3..60).contains(&lines), "{lines}");
    assert!(!dir.join("logs/server.log.3").exists());
    let errors = std::fs::read_to_string(&errors).unwrap();
    assert!(!errors.contains("runix::http"), "{errors}");

    // A format or a level it does not know: refused, and said.
    let dir = folder("log-refused");
    let out = runix(&dir, &["server", "--log-format", "xml"]);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("--log-format xml: text or json"));
    let out = runix(&dir, &["server", "--log-level", "runix=loud"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("--log-level runix=loud"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_manual_job_approved_from_the_command_line() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-approve-token-0123456789";
    let dir = folder("approve");
    let data = dir.join("server-data");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(&data)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    std::fs::write(
        dir.join("pipeline.yml"),
        "jobs:\n  deploy:\n    runner: linux\n    manual: true\n    steps:\n      - run: echo deployed\n  smoke:\n    runner: linux\n    needs: [deploy]\n    steps:\n      - run: echo smoke\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let out = run(&[
        "pipeline",
        "submit",
        "pipeline.yml",
        "--repository",
        "https://example.org/app.git",
        "--revision",
        "0123456789abcdef0123456789abcdef01234567",
    ]);
    assert!(out.status.success(), "{out:?}");

    let out = run(&["job", "approve", "1", "deploy"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        stdout.trim(),
        "✓ deploy of pipeline #1 approved: queued, with smoke"
    );
    // Not twice, and not a job it does not have.
    let out = run(&["job", "approve", "1", "deploy"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("job deploy does not wait for an approval"),
        "{out:?}"
    );
    let out = run(&["job", "approve", "1", "nope"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("pipeline #1 has no job nope"));
}

#[test]
fn a_failed_job_run_again_from_the_command_line() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-retry-token-0123456789";
    let dir = folder("job-retry");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("job-retry-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--name",
        "builder",
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    let mark = dir.join("ran-once");
    std::fs::write(
        dir.join("pipeline.yml"),
        format!(
            "jobs:\n  flaky:\n    runner: {os}\n    steps:\n      - run: test -f '{0}' || {{ touch '{0}'; exit 1; }}\n  after:\n    runner: {os}\n    needs: [flaky]\n    steps:\n      - run: 'true'\n",
            mark.display()
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "pipeline.yml"]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let out = run(&["pipeline", "submit", "pipeline.yml", "--wait"]);
    assert!(!out.status.success(), "it fails the first time: {out:?}");

    // Not a job that did not fail.
    let out = run(&["job", "retry", "1", "after"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("job after is skipped"),
        "{out:?}"
    );
    let out = run(&["job", "retry", "1", "flaky"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "✓ flaky of pipeline #1 run again: queued, with after"
    );
    // It passes the second time, and so does what waited for it.
    let started = std::time::Instant::now();
    loop {
        let view: runix_runner::protocol::PipelineView =
            ureq::get(format!("{address}{}", runix_runner::protocol::pipeline(1)))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .call()
                .unwrap()
                .body_mut()
                .read_json()
                .unwrap();
        if view.outcome == Some(runix_executor::Outcome::Passed) {
            assert_eq!(view.jobs[0].attempts, 2, "{view:?}");
            break;
        }
        if started.elapsed() > std::time::Duration::from_secs(60)
            || view.outcome.is_some()
                && view.jobs[0].attempts == 2
                && view.outcome != Some(runix_executor::Outcome::Passed)
        {
            let log = ureq::get(format!(
                "{address}{}",
                runix_runner::protocol::log(runix_runner::protocol::Task {
                    pipeline: 1,
                    job: 0
                })
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
            panic!("{view:?}\n{log}");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[test]
fn the_history_of_a_job_from_the_command_line() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-history-token-0123456789";
    let dir = folder("job-history");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("job-history-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--name",
        "builder",
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    // It fails the first time (its mark not there yet), passes the second.
    let mark = dir.join("ran-once");
    std::fs::write(
        dir.join("pipeline.yml"),
        format!(
            "jobs:\n  flaky:\n    runner: {os}\n    steps:\n      - run: test -f '{0}' || {{ touch '{0}'; exit 1; }}\n",
            mark.display()
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "pipeline.yml"]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let out = run(&["pipeline", "submit", "pipeline.yml", "--wait"]);
    assert!(!out.status.success(), "it fails the first time: {out:?}");
    let out = run(&["pipeline", "submit", "pipeline.yml", "--wait"]);
    assert!(out.status.success(), "it passes the second time: {out:?}");

    let out = run(&["job", "history", "2", "flaky"]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(lines[0], "flaky: 2 runs");
    assert!(lines[1].starts_with("  #2      passed"), "{text}");
    assert!(lines[1].ends_with("on builder ← this one"), "{text}");
    assert!(lines[2].starts_with("  #1      failed"), "{text}");
    assert!(lines[2].ends_with("on builder"), "{text}");

    let out = run(&["job", "history", "1", "flaky", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let runs: Vec<runix_runner::protocol::JobRun> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(runs.iter().map(|r| r.pipeline).collect::<Vec<_>>(), [2, 1]);

    let out = run(&["job", "history", "1", "nothing"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("pipeline #1 has no job nothing"),
        "{out:?}"
    );
}

#[test]
fn a_failed_job_diagnosed_from_the_command_line() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-diagnose-token-0123456789";
    let dir = folder("job-diagnose");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("job-diagnose-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--name",
        "builder",
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::write(
        dir.join("pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: echo ready\n      - name: Look for a tool\n        run: runix-no-such-tool --version\n  lint:\n    runner: {os}\n    steps:\n      - run: 'true'\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "pipeline.yml"]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let out = run(&["pipeline", "submit", "pipeline.yml", "--wait"]);
    assert!(!out.status.success(), "it fails: {out:?}");
    // Its step is told as its workflow calls it, here and in its log.
    let told = String::from_utf8_lossy(&out.stdout);
    assert!(
        told.contains("✗ build failed at step 2 \"Look for a tool\" (exit code 127) on builder"),
        "{told}"
    );
    let log = run(&["job", "follow", "1", "build"]);
    let log = String::from_utf8_lossy(&log.stdout);
    assert!(
        log.contains("step 2: Look for a tool\n") && !log.contains("step 1"),
        "{log}"
    );

    let out = run(&["job", "diagnose", "1", "build"]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.starts_with("✗ build of pipeline #1 failed at step 2 \"Look for a tool\", exit code 127\n  step: runix-no-such-tool --version\n"),
        "{text}"
    );
    assert!(
        text.contains("Command not found: `runix-no-such-tool` is not on the machine that ran it."),
        "{text}"
    );
    assert!(text.contains("runix-no-such-tool"), "{text}");
    assert!(!text.contains("ready"), "{text}");

    let out = run(&["job", "diagnose", "1", "build", "--json"]);
    let d: runix_runner::protocol::Diagnosis = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((d.step, d.code), (Some(2), Some(127)));
    assert!(!d.lines.is_empty(), "{d:?}");

    // A job that passed: nothing to diagnose.
    let out = run(&["job", "diagnose", "1", "lint"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("lint did not end badly: there is nothing to diagnose"),
        "{out:?}"
    );
}

#[test]
fn the_log_of_a_running_job_followed_from_the_command_line() {
    use std::io::BufRead;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const TOKEN: &str = "cli-follow-token-0123456789";
    let dir = folder("job-follow");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("job-follow-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--name",
        "builder",
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::write(
        dir.join("pipeline.yml"),
        format!(
            "jobs:\n  slow:\n    runner: {os}\n    steps:\n      - run: \"echo first-line; echo 'warning: slow'; sleep 3; echo second-line\"\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "pipeline.yml"]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    // Submitted without waiting: followed while it is queued, then while it runs.
    let out = run(&["pipeline", "submit", "pipeline.yml"]);
    assert!(out.status.success(), "{out:?}");

    let mut follow = spawn(&["job", "follow", "1", "slow", "--server", &address]);
    let mut lines = std::io::BufReader::new(follow.0.stdout.take().unwrap()).lines();
    let mut seen = Vec::new();
    let mut when = |wanted: &str| -> Instant {
        for line in lines.by_ref() {
            let line = line.unwrap();
            seen.push(line.clone());
            if line.ends_with(wanted) {
                return Instant::now();
            }
        }
        panic!("the log ended without `{wanted}`: {seen:?}");
    };
    let one = when("out | first-line");
    // The first line came while the job still ran: the second came seconds later.
    let history = run(&["job", "history", "1", "slow", "--json"]);
    let runs: Vec<runix_runner::protocol::JobRun> =
        serde_json::from_slice(&history.stdout).unwrap_or_else(|e| panic!("{e}: {history:?}"));
    assert_eq!(
        runs[0].state,
        runix_runner::protocol::JobState::Running,
        "the job runs while its first line is read"
    );
    let two = when("out | second-line");
    assert!(
        two - one >= Duration::from_secs(2),
        "the lines came as they were written: {:?} apart",
        two - one
    );
    let status = follow.0.wait().unwrap();
    assert!(status.success(), "a job that passed: {status:?}");
    let mut end = String::new();
    std::io::Read::read_to_string(follow.0.stderr.as_mut().unwrap(), &mut end).unwrap();
    assert!(end.contains("✓ slow passed"), "{end}");

    // A job that ended: its whole log at once, with when each line was written.
    let started = Instant::now();
    let out = run(&["job", "follow", "1", "slow", "--timestamps"]);
    assert!(out.status.success(), "{out:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    let text = String::from_utf8_lossy(&out.stdout);
    let dated = text
        .lines()
        .find(|l| l.ends_with("out | first-line"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(dated.starts_with("20") && dated.contains('T'), "{dated}");

    // As JSON Lines: a JSON object a line.
    let out = run(&["job", "follow", "1", "slow", "--json", "--level", "warning"]);
    assert!(out.status.success(), "{out:?}");
    let entry: runix_runner::protocol::LogEntry = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(
        (entry.level.as_str(), entry.text.as_str()),
        ("warning", "warning: slow")
    );

    // Only its warnings and errors.
    let out = run(&["job", "follow", "1", "slow", "--level", "warning"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "  out | warning: slow\n"
    );
    let out = run(&["job", "follow", "1", "slow", "--level", "loud"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("refused (400)"),
        "{out:?}"
    );

    let out = run(&["job", "follow", "1", "nothing"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("pipeline #1 has no job nothing"),
        "{out:?}"
    );
}

#[test]
fn the_log_of_an_agent_from_the_command_line() {
    use std::io::BufRead;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const TOKEN: &str = "cli-agent-log-token-0123456789";
    let dir = folder("agent-log");
    let spawn = |args: &[&str]| {
        Child(
            bin()
                .args(args)
                .current_dir(&dir)
                .env("NO_COLOR", "1")
                .env("RUNIX_TOKEN", TOKEN)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let data = dir.join("server-data");
    let mut server = spawn(&[
        "server",
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
    ]);
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let work = folder("agent-log-work");
    let _agent = spawn(&[
        "agent",
        "run",
        "--server",
        &address,
        "--name",
        "builder",
        "--work",
        work.to_str().unwrap(),
    ]);
    let os = std::env::consts::OS;
    std::fs::write(
        dir.join("pipeline.yml"),
        format!("jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: echo built\n"),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "pipeline.yml"]);
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let run = |args: &[&str]| {
        bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap()
    };
    let out = run(&["pipeline", "submit", "pipeline.yml", "--wait"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["agent", "pause", "builder"]);
    assert!(out.status.success(), "{out:?}");

    // What the agent said reaches the server with its heartbeats, within seconds.
    let started = Instant::now();
    let text = loop {
        let out = run(&["agent", "logs", "builder"]);
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if text.contains("build: Passed") || started.elapsed() > Duration::from_secs(20) {
            break text;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let lines: Vec<&str> = text.lines().collect();
    let at = |needle: &str| {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no `{needle}` in:\n{text}"))
    };
    // The server's notes, and the agent's own lines, in order.
    let registered = at("runix | registered as agent-1: ");
    let said = at("  out | registered with http://");
    let took = at(" · build (attempt 1)");
    let passed = at("  out | build: Passed");
    let paused = at("runix | paused: it takes no new job");
    assert!(registered < took && said < took && took < passed, "{text}");
    // In the order they were written, whoever wrote them.
    assert!(paused > passed, "{text}");

    // Dated, as JSON, by level; by its id too.
    let out = run(&["agent", "logs", "agent-1", "--timestamps"]);
    let dated = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        dated
            .lines()
            .all(|l| l.starts_with("20") && l.as_bytes()[10] == b'T'),
        "{dated}"
    );
    let out = run(&["agent", "logs", "builder", "--json"]);
    let entries: Vec<runix_runner::protocol::LogEntry> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), lines.len());
    assert_eq!(entries[0].number, 1);
    let out = run(&["agent", "logs", "builder", "--level", "warning"]);
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    // The log of the pipeline: what its job wrote, after the job.
    let out = run(&["pipeline", "logs", "1"]);
    assert!(out.status.success(), "{out:?}");
    let all = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(all.lines().any(|l| l == "build    out | built"), "{all}");
    let out = run(&["pipeline", "logs", "1", "--json"]);
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| serde_json::from_str::<runix_runner::protocol::LogEntry>(l).unwrap())
            .all(|e| e.job.as_deref() == Some("build")),
        "{out:?}"
    );
    let out = run(&["agent", "logs", "nobody"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no agent nobody"),
        "{out:?}"
    );
}

#[test]
fn the_log_of_the_server_from_the_command_line() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-server-log-token-0123456789";
    let dir = folder("server-log");
    let data = dir.join("server-data");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(&data)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let run = |args: &[&str], token: &str| {
        bin()
            .args(args)
            .args(["--server", &address])
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", token)
            .output()
            .unwrap()
    };
    let out = run(&["agent", "list"], TOKEN);
    assert!(out.status.success(), "{out:?}");

    // What the server did, at the level of its events, as it wrote them on stderr.
    let out = run(&["server", "logs"], TOKEN);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.lines()
            .any(|l| l.contains("INFO  runix::http: request")
                && l.contains("method=GET")
                && l.contains("route=/api/v1/agents")
                && l.contains("status=200")),
        "{text}"
    );

    // Dated, as JSON, by level.
    let out = run(&["server", "logs", "--timestamps"], TOKEN);
    let dated = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        !dated.is_empty()
            && dated
                .lines()
                .all(|l| l.starts_with("20") && l.as_bytes()[10] == b'T'),
        "{dated}"
    );
    let out = run(&["server", "logs", "--json"], TOKEN);
    let entries: Vec<runix_runner::protocol::LogEntry> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        entries
            .iter()
            .any(|e| e.text.contains("route=/api/v1/agents") && e.level == "info"),
        "{entries:?}"
    );
    let out = run(&["server", "logs", "--level", "warning"], TOKEN);
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");

    // Only for those who run the server.
    let out = run(&["token", "create", "dev", "--role", "developer"], TOKEN);
    assert!(out.status.success(), "{out:?}");
    let made = String::from_utf8_lossy(&out.stdout).into_owned();
    let out = run(&["server", "logs"], made.trim());
    assert!(!out.status.success(), "{out:?}");
}

#[test]
fn the_completion_scripts_complete_the_commands_of_runix() {
    let dir = folder("completion");
    // Loaded by a real bash, asked as Tab asks it.
    let out = runix(&dir, &["completion", "bash"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    std::fs::write(dir.join("runix.bash"), &out.stdout).unwrap();
    let complete = |words: &[&str]| {
        let line = words.join(" ");
        let current = words.last().unwrap();
        let previous = words[words.len() - 2];
        let script = format!(
            "source ./runix.bash; COMP_WORDS=({}); COMP_CWORD={}; \
             _runix runix '{current}' '{previous}'; printf '%s\\n' \"${{COMPREPLY[@]}}\"",
            words
                .iter()
                .map(|w| format!("'{w}'"))
                .collect::<Vec<_>>()
                .join(" "),
            words.len() - 1,
        );
        let out = Command::new("bash")
            .args(["--noprofile", "--norc", "-c", &script])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{line}: {}", text(&out.stderr));
        text(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(complete(&["runix", "pipe"]), ["pipeline"]);
    let pipeline = complete(&["runix", "pipeline", ""]);
    for sub in [
        "inspect", "run", "submit", "cancel", "logs", "list", "retry",
    ] {
        assert!(pipeline.iter().any(|w| w == sub), "{sub}: {pipeline:?}");
    }
    let options = complete(&["runix", "pipeline", "inspect", "--"]);
    for option in ["--branch", "--event", "--json", "--since"] {
        assert!(options.iter().any(|w| w == option), "{option}: {options:?}");
    }
    let shells = complete(&["runix", "completion", ""]);
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        assert!(shells.iter().any(|w| w == shell), "{shell}: {shells:?}");
    }

    // The other shells: a script that knows the same commands.
    for (shell, mark) in [
        ("zsh", "#compdef runix"),
        ("fish", "complete -c runix"),
        ("powershell", "Register-ArgumentCompleter"),
        ("elvish", "edit:completion:arg-completer[runix]"),
    ] {
        let out = runix(&dir, &["completion", shell]);
        assert!(out.status.success(), "{shell}: {}", text(&out.stderr));
        let script = text(&out.stdout);
        assert!(script.contains(mark), "{shell}");
        assert!(
            script.contains("pipeline") && script.contains("validate"),
            "{shell}"
        );
    }
    let out = runix(&dir, &["completion", "tcsh"]);
    assert!(!out.status.success());
}

#[test]
fn a_login_keeps_the_server_and_its_token_as_a_profile() {
    use std::io::{BufRead, Write};
    use std::process::Stdio;

    const TOKEN: &str = "cli-login-token-0123456789";
    let dir = folder("login");
    let config = dir.join("config").join("runix").join("config.toml");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    // Without RUNIX_TOKEN: only the profiles of this test.
    let run = |args: &[&str], input: Option<&str>, profile: Option<&str>| {
        let mut command = bin();
        command
            .args(args)
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_CONFIG", &config)
            .env_remove("RUNIX_TOKEN")
            .env_remove("RUNIX_PROFILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(profile) = profile {
            command.env("RUNIX_PROFILE", profile);
        }
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if let Some(input) = input {
            stdin.write_all(input.as_bytes()).unwrap();
        }
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
    };

    // Not signed in: --server is needed, as always.
    let (ok, _, err) = run(&["token", "whoami"], None, None);
    assert!(!ok && err.contains("--server <SERVER>"), "{err}");
    // A token the server refuses is not kept.
    let (ok, _, err) = run(
        &["login", "--server", &address],
        Some("not-the-token-0123456789\n"),
        None,
    );
    assert!(!ok && err.contains("does not take this token"), "{err}");
    assert!(!config.exists());

    // Signed in, the token on the standard input.
    let (ok, out, err) = run(
        &["login", "--server", &format!("{address}/")],
        Some(&format!("{TOKEN}\n")),
        None,
    );
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        format!("✓ signed in to {address} as server (owner) · profile default, the current one")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&config), 0o600);
        assert_eq!(mode(config.parent().unwrap()), 0o700);
    }
    // The commands that talk to a server need neither --server nor a token.
    let (ok, out, err) = run(&["token", "whoami"], None, None);
    assert!(ok, "{err}");
    assert!(out.starts_with("server · owner"), "{out}");
    let (ok, out, _) = run(&["audit", "--help"], None, None);
    assert!(
        ok && out.contains(&format!("[default: {address}]")),
        "{out}"
    );
    // Its token is never sent to another server.
    let other = address.replace("127.0.0.1", "localhost");
    let (ok, _, err) = run(&["token", "whoami", "--server", &other], None, None);
    assert!(!ok && err.contains("a token is needed"), "{err}");

    // A second profile, chosen for one command or made the current one.
    let (ok, _, err) = run(
        &["login", "--server", &other, "--profile", "local"],
        Some(TOKEN),
        None,
    );
    assert!(ok, "{err}");
    let (ok, out, _) = run(&["profile", "list"], None, None);
    assert!(ok);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            format!("  default · {address} · server (owner)"),
            format!("* local · {other} · server (owner)"),
        ]
    );
    assert!(!out.contains(TOKEN) && !std::fs::read_to_string(&config).unwrap().is_empty());
    let (ok, out, _) = run(&["profile", "list", "--json"], None, Some("default"));
    assert!(ok);
    let list: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(list[0]["current"], true);
    assert_eq!(list[1]["server"], other.as_str());
    assert!(!out.contains(TOKEN));
    let (ok, _, err) = run(&["profile", "use", "nope"], None, None);
    assert!(!ok && err.contains("no profile nope"), "{err}");
    let (ok, _, _) = run(&["profile", "use", "default"], None, None);
    assert!(ok);
    let (ok, out, _) = run(&["profile", "list"], None, None);
    assert!(ok && out.starts_with("* default"), "{out}");

    // A project chooses its own: written in its .runix/config.toml (no token in it),
    // used from its folders whatever the current one; RUNIX_PROFILE still first.
    let project = dir.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let run_in = |cwd: &Path, args: &[&str], profile: Option<&str>| {
        let mut command = bin();
        command
            .args(args)
            .current_dir(cwd)
            .env("NO_COLOR", "1")
            .env("RUNIX_CONFIG", &config)
            .env_remove("RUNIX_TOKEN")
            .env_remove("RUNIX_PROFILE");
        if let Some(profile) = profile {
            command.env("RUNIX_PROFILE", profile);
        }
        let out = command.output().unwrap();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
    };
    let (ok, out, err) = run_in(&project, &["profile", "use", "local", "--here"], None);
    assert!(ok, "{err}");
    assert!(
        out.contains("profile local is that of this project"),
        "{out}"
    );
    let written = std::fs::read_to_string(project.join(".runix/config.toml")).unwrap();
    assert_eq!(written.trim(), "profile = \"local\"");
    let (ok, out, _) = run_in(&project.join("src"), &["token", "whoami", "--help"], None);
    assert!(ok && out.contains(&format!("[default: {other}]")), "{out}");
    let (ok, out, _) = run_in(&project.join("src"), &["profile", "list"], None);
    assert!(ok);
    assert!(out.contains(&format!("* local · {other}")), "{out}");
    assert!(
        out.contains(&format!(
            "local: chosen by {}",
            project.join(".runix/config.toml").display()
        )),
        "{out}"
    );
    let (ok, out, _) = run_in(
        &project.join("src"),
        &["token", "whoami", "--help"],
        Some("default"),
    );
    assert!(
        ok && out.contains(&format!("[default: {address}]")),
        "{out}"
    );
    // Outside of it, the current one.
    let (ok, out, _) = run(&["profile", "list"], None, None);
    assert!(ok && out.starts_with("* default"), "{out}");
    // A key it does not know is said, not ignored.
    std::fs::write(project.join(".runix/config.toml"), "profil = \"local\"\n").unwrap();
    let (_, _, err) = run_in(&project, &["profile", "list"], None);
    assert!(
        err.contains("config.toml") && err.contains("profil"),
        "{err}"
    );
    std::fs::remove_dir_all(&project).unwrap();

    // Forgotten: the current one, then --server is needed again.
    let (ok, out, err) = run(&["logout"], None, None);
    assert!(ok, "{err}");
    assert!(out.contains("profile default forgotten"), "{out}");
    let (ok, _, err) = run(&["token", "whoami"], None, None);
    assert!(!ok && err.contains("--server <SERVER>"), "{err}");
    // The other one still works, when chosen.
    let (ok, out, err) = run(&["token", "whoami"], None, Some("local"));
    assert!(ok && out.starts_with("server · owner"), "{err}");
    let (ok, _, err) = run(&["logout", "--profile", "local"], None, None);
    assert!(ok, "{err}");
    let (ok, out, _) = run(&["profile", "list"], None, None);
    assert!(
        ok && out.trim() == "no profile: runix login --server URL",
        "{out}"
    );
    drop(server);
}

#[test]
fn the_cache_of_the_project_inspected_as_the_next_run_finds_it() {
    let dir = folder("cache-inspect");
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.txt"), "one\n").unwrap();
    std::fs::write(dir.join("README"), "about\n").unwrap();
    let workflow = |test: &str| {
        format!(
            "jobs:\n  build:\n    runner: linux\n    cache:\n      inputs: [\"src/**\"]\n    steps:\n      - checkout\n      - run: cat src/main.txt\n  {test}:\n    runner: linux\n    needs: [build]\n    cache: true\n    steps:\n      - run: echo tested\n  lint:\n    runner: linux\n    steps:\n      - run: echo lint\n"
        )
    };
    std::fs::write(dir.join(".runix/pipeline.yml"), workflow("test")).unwrap();
    let inspect = || {
        let out = runix(&dir, &["cache", "inspect", "--branch", "main"]);
        assert!(out.status.success(), "{out:?}");
        text(&out.stdout)
    };
    // Nothing yet; lint keeps no cache, so it is not listed.
    assert_eq!(
        inspect(),
        "↻ build · runs: no earlier result of this job on this machine\n\
         ↻ test · runs: no earlier result of this job on this machine\n\
         .runix/cache · 0 entries\n"
    );
    let out = runix(&dir, &["pipeline", "run", "--branch", "main"]);
    assert!(out.status.success(), "{out:?}");

    // What it says, the next run does.
    let said = inspect();
    assert!(
        said.starts_with("✓ build · reused: the result of run #1, saves "),
        "{said}"
    );
    assert!(
        said.contains("· 1 input file · expires in 29 d")
            || said.contains("· 1 input file · expires in 30 d"),
        "{said}"
    );
    assert!(
        said.contains("✓ test · reused: the result of run #1"),
        "{said}"
    );
    assert!(said.ends_with(".runix/cache · 2 entries\n"), "{said}");
    let out = runix(&dir, &["pipeline", "run", "--branch", "main"]);
    let ran = text(&out.stdout);
    assert!(ran.contains("↺ build reused: it passed in run #1"), "{ran}");
    assert!(ran.contains("↺ test reused: it passed in run #1"), "{ran}");

    // A file of its inputs changed: named, then run for that reason.
    std::fs::write(dir.join("src/main.txt"), "two\n").unwrap();
    let said = inspect();
    assert!(
        said.contains("↻ build · runs: src/main.txt changed\n"),
        "{said}"
    );
    let out = runix(&dir, &["cache", "inspect", "--json"]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["entries"], 2);
    assert_eq!(report["jobs"][0]["job"], "build");
    assert_eq!(report["jobs"][0]["reused"], false);
    assert_eq!(report["jobs"][0]["cause"], "inputs");
    assert_eq!(report["jobs"][0]["last_run"], 1);
    let out = runix(&dir, &["pipeline", "run", "--branch", "main"]);
    let ran = text(&out.stdout);
    assert!(
        ran.contains("build │ cache miss: src/main.txt changed"),
        "{ran}"
    );

    // Its steps changed; a job renamed: its old entry is listed apart.
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        workflow("check").replace("echo tested", "echo checked"),
    )
    .unwrap();
    let said = inspect();
    assert!(
        said.contains("✓ build · reused: the result of run #3"),
        "{said}"
    );
    assert!(
        said.contains("↻ check · runs: no earlier result of this job on this machine\n"),
        "{said}"
    );
    assert!(
        // Every file is an input of test: it ran again in run #3.
        said.contains("· test · run #3 · no longer a job of the workflow"),
        "{said}"
    );
    // Nothing ran, nothing changed: inspecting kept the same three runs.
    assert!(!dir.join(".runix/runs/4").exists());
    // No job keeps one.
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        "jobs:\n  lint:\n    runner: linux\n    steps: [{ run: echo lint }]\n",
    )
    .unwrap();
    assert!(inspect().starts_with("no job of "), "{}", inspect());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn runix_updates_itself_from_its_server_and_comes_back_if_the_new_one_does_not_run() {
    use std::io::BufRead;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    const TOKEN: &str = "cli-update-token-0123456789";
    let dir = folder("update");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    // A copy of runix, which updates itself.
    let installed = dir.join("bin").join("runix");
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    // By a process of its own: a program that another test starts meanwhile would hold the
    // copy open for writing, and what is written does not run.
    let fresh = || {
        let copied = Command::new("cp")
            .arg(env!("CARGO_BIN_EXE_runix"))
            .arg(&installed)
            .status();
        assert!(copied.unwrap().success());
    };
    fresh();
    let run = |program: &Path, args: &[&str]| {
        let out = Command::new(program)
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let version = |program: &Path| {
        let out = Command::new(program).arg("--version").output().unwrap();
        text(&out.stdout).trim().to_owned()
    };
    let current = version(&installed);
    assert_eq!(current, format!("runix {}", env!("CARGO_PKG_VERSION")));
    let (code, out, _) = run(&installed, &["update"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("keeps no version of runix"), "{out}");

    // Versions put as generic packages: one for this machine, a newer one for another
    // machine only, and one that does not run.
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    let file = format!("runix-{}-{arch}", std::env::consts::OS);
    let other = if std::env::consts::OS == "linux" {
        "runix-macos-arm64"
    } else {
        "runix-linux-x86_64"
    };
    let put = |version: &str, name: &str, script: &str| {
        let folder = dir.join("put").join(version);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, script).unwrap();
        let (code, _, err) = run(
            Path::new(env!("CARGO_BIN_EXE_runix")),
            &["package", "push", "runix", version, path.to_str().unwrap()],
        );
        assert_eq!(code, Some(0), "{err}");
    };
    put("99.0.0", &file, "#!/bin/sh\necho \"runix 99.0.0\"\n");
    put("100.0.0", other, "#!/bin/sh\necho elsewhere\n");
    put("nightly", &file, "#!/bin/sh\necho nightly\n");

    let (code, out, _) = run(&installed, &["update", "--check"]);
    assert_eq!(code, Some(0));
    assert!(
        out.contains(&format!(
            "runix 99.0.0 is on {address} (this one: {})",
            env!("CARGO_PKG_VERSION")
        )),
        "{out}"
    );
    assert_eq!(version(&installed), current, "--check changed nothing");
    let (code, out, err) = run(&installed, &["update"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.contains(&format!("→ 99.0.0 · {file} · sha256 ")),
        "{out}"
    );
    assert_eq!(version(&installed), "runix 99.0.0");
    let mode = std::fs::metadata(&installed).unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "{mode:o}");
    // Nothing else left beside it.
    let left: Vec<_> = std::fs::read_dir(installed.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(left, ["runix"]);

    // A newer one that does not run: the old one stays.
    fresh();
    put("101.0.0", &file, "#!/bin/sh\nexit 3\n");
    let (code, _, err) = run(&installed, &["update"]);
    assert_eq!(code, Some(1));
    assert!(
        err.contains("runix 101.0.0 from") && err.contains("does not run here"),
        "{err}"
    );
    assert_eq!(version(&installed), current);
    let left = std::fs::read_dir(installed.parent().unwrap())
        .unwrap()
        .count();
    assert_eq!(left, 1);
    drop(server);
}

#[test]
fn a_runner_registered_once_runs_without_a_token_and_stays_the_same_agent() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-register-token-0123456789";
    let dir = folder("register");
    let work = dir.join("agent-work");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let with_token = |args: &[&str]| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    // The agent, without any token.
    let agent = || {
        Child(
            bin()
                .args([
                    "runner",
                    "run",
                    "--name",
                    "box",
                    "--capacity",
                    "2",
                    "--server",
                    &address,
                ])
                .arg("--work")
                .arg(&work)
                .env("NO_COLOR", "1")
                .env_remove("RUNIX_TOKEN")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    };
    let agents = || {
        let (code, out, err) = with_token(&["runner", "list"]);
        assert_eq!(code, Some(0), "{err}");
        out
    };
    let until = |what: &dyn Fn(&str) -> bool| {
        for _ in 0..100 {
            let list = agents();
            if what(&list) {
                return list;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("{}", agents());
    };

    // Without an identity nor a token: refused.
    let mut lone = agent();
    let status = lone.0.wait().unwrap();
    assert!(!status.success());

    // Registered once, with the token.
    let (code, out, err) = with_token(&[
        "runner",
        "register",
        "--name",
        "box",
        "--capacity",
        "2",
        "--work",
        work.to_str().unwrap(),
    ]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.contains(&format!("✓ box registered with {address} as agent-1")),
        "{out}"
    );
    let kept = std::fs::read_to_string(work.join("agent.json")).unwrap();
    assert!(!kept.contains(TOKEN), "the registration token is not kept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(work.join("agent.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Run without a token: the same agent, which takes jobs.
    let running = agent();
    let list = until(&|l| l.contains("online"));
    assert!(list.starts_with("agent-1 box ·"), "{list}");
    assert_eq!(list.lines().count(), 1, "{list}");
    // It takes jobs: a pipeline of a repository here passes on it.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  hello:\n    runner: {}\n    steps:\n      - run: echo hello from the runner\n",
            std::env::consts::OS
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let out = bin()
        .args(["pipeline", "submit", "--wait", "--server", &address])
        .current_dir(&app)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let (code, log, err) = with_token(&["pipeline", "logs", "1"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(log.contains("hello from the runner"), "{log}");
    drop(running);

    // Paused while it was away: it comes back paused, still agent-1.
    let (code, _, err) = with_token(&["runner", "pause", "box"]);
    assert_eq!(code, Some(0), "{err}");
    let running = agent();
    let list = until(&|l| l.contains("online, paused"));
    assert!(list.starts_with("agent-1 box ·"), "{list}");
    assert_eq!(list.lines().count(), 1, "{list}");
    drop(running);

    // Revoked: it stops, and does not register again.
    let (code, _, err) = with_token(&["runner", "revoke", "box"]);
    assert_eq!(code, Some(0), "{err}");
    let mut revoked = agent();
    let status = revoked.0.wait().unwrap();
    assert!(!status.success());
    let mut err = String::new();
    std::io::Read::read_to_string(&mut revoked.0.stderr.take().unwrap(), &mut err).unwrap();
    assert!(err.contains("the agent box is revoked"), "{err}");
    assert!(!agents().contains("agent-2"), "{}", agents());
    drop(server);
}

#[test]
fn a_runner_renews_its_secret_between_jobs_and_the_one_before_is_refused() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-renew-token-0123456789";
    let dir = folder("renew");
    let work = dir.join("agent-work");
    // Renewed every second, for the test.
    let mut server = Child(
        bin()
            .args([
                "server",
                "--listen",
                "127.0.0.1:0",
                "--renew-agent-credentials",
                "1s",
            ])
            .arg("--data")
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let with_token = |args: &[&str], dir: &Path| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let agent = |work: &Path| {
        Child(
            bin()
                .args(["runner", "run", "--name", "box", "--server", &address])
                .arg("--work")
                .arg(work)
                .env("NO_COLOR", "1")
                .env_remove("RUNIX_TOKEN")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    };
    let (code, _, err) = with_token(
        &[
            "runner",
            "register",
            "--name",
            "box",
            "--work",
            work.to_str().unwrap(),
        ],
        &dir,
    );
    assert_eq!(code, Some(0), "{err}");
    let identity = work.join("agent.json");
    let secret = || -> String {
        let kept: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&identity).unwrap()).unwrap();
        kept["secret"].as_str().unwrap().to_owned()
    };
    let registered = secret();
    let old = dir.join("old-work");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::copy(&identity, old.join("agent.json")).unwrap();

    // Running, it renews its secret, and keeps it in its identity (still for its owner
    // only).
    let running = agent(&work);
    let mut seen = vec![registered.clone()];
    for _ in 0..200 {
        let now = secret();
        if !seen.contains(&now) {
            seen.push(now);
        }
        if seen.len() >= 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(seen.len() >= 3, "renewed {} time(s)", seen.len() - 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&identity).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // It takes jobs all the same.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  hello:\n    runner: {}\n    steps:\n      - run: echo hello after a renewal\n",
            std::env::consts::OS
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let (code, out, err) = with_token(&["pipeline", "submit", "--wait"], &app);
    assert_eq!(code, Some(0), "{out}{err}");
    let (code, log, err) = with_token(&["pipeline", "logs", "1"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(log.contains("hello after a renewal"), "{log}");
    // Its log says so, as the server noted it and as the agent said it.
    let (code, log, err) = with_token(&["runner", "logs", "box"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        log.contains("secret renewed: the one before is refused once the new one is used"),
        "{log}"
    );
    assert!(log.lines().any(|l| l.ends_with("secret renewed")), "{log}");
    drop(running);

    // The identity of its registration, kept elsewhere: refused, as its secret is.
    let mut stale = agent(&old);
    let status = stale.0.wait().unwrap();
    assert!(!status.success());
    let mut err = String::new();
    std::io::Read::read_to_string(&mut stale.0.stderr.take().unwrap(), &mut err).unwrap();
    assert!(
        err.contains("the server does not know this agent any more"),
        "{err}"
    );
    drop(server);
}

#[test]
fn ephemeral_runners_each_run_one_job_then_leave() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-ephemeral-token-0123456789";
    let dir = folder("ephemeral");
    let work = dir.join("agent-work");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let with_token = |args: &[&str], dir: &Path| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };

    // A pipeline of two jobs that may run side by side.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  one:\n    runner: {os}\n    steps:\n      - run: echo one on its own machine\n  two:\n    runner: {os}\n    steps:\n      - run: echo two on its own machine\n"
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let (code, out, err) = with_token(&["pipeline", "submit"], &app);
    assert_eq!(code, Some(0), "{out}{err}");

    // Each ephemeral agent takes one job, runs it, reports it, removes its folder and
    // leaves: the server no longer lists it.
    let ephemeral = |name: &str| {
        let out = bin()
            .args([
                "runner",
                "run",
                "--ephemeral",
                "--name",
                name,
                "--server",
                &address,
            ])
            .arg("--work")
            .arg(&work)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let mut ran = Vec::new();
    for name in ["first", "second"] {
        let (code, out, err) = ephemeral(name);
        assert_eq!(code, Some(0), "{out}{err}");
        assert!(out.contains("ephemeral: one job, then it leaves"), "{out}");
        assert!(
            out.contains("left the server: ephemeral, its secret is refused from now on"),
            "{out}"
        );
        let took: Vec<&str> = ["one", "two"]
            .into_iter()
            .filter(|job| out.contains(&format!(" · {job} (attempt 1)")))
            .collect();
        assert_eq!(took.len(), 1, "{out}");
        ran.push(took[0]);
        let (code, list, err) = with_token(&["runner", "list"], &dir);
        assert_eq!(code, Some(0), "{err}");
        assert_eq!(list, "no agent\n");
        let left: Vec<_> = std::fs::read_dir(&work).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }
    ran.sort();
    assert_eq!(ran, ["one", "two"]);
    let (code, log, err) = with_token(&["pipeline", "logs", "1"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(log.contains("one on its own machine"), "{log}");
    assert!(log.contains("two on its own machine"), "{log}");
    let (code, out, err) = with_token(&["pipeline", "list"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(" · passed · 2 jobs"), "{out}");
    drop(server);
}

#[test]
fn a_job_with_labels_runs_only_on_a_runner_with_those_tags() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-tags-token-0123456789";
    let dir = folder("tags");
    let work = dir.join("agent-work");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let with_token = |args: &[&str], dir: &Path| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };

    // `train` needs a machine tagged gpu; `lint` runs on any.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  train:\n    runner: {{ os: {os}, labels: [gpu] }}\n    steps:\n      - run: echo trained where the gpu is\n  lint:\n    runner: {os}\n    steps:\n      - run: echo linted anywhere\n"
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "pipeline"]);
    // This machine has no tag: the plan says so, job by job.
    let out = bin()
        .args(["pipeline", "inspect", "--here"])
        .current_dir(&app)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let inspect = text(&out.stdout);
    assert!(
        inspect.contains(&format!("train  {os} · gpu · real")),
        "{inspect}"
    );
    assert!(inspect.contains(": no tag gpu (it has none)"), "{inspect}");
    let (code, out, err) = with_token(&["pipeline", "submit"], &app);
    assert_eq!(code, Some(0), "{out}{err}");

    let ephemeral = |name: &str, tags: &[&str]| {
        let mut command = bin();
        command
            .args(["runner", "run", "--ephemeral", "--name", name])
            .args(["--server", &address])
            .arg("--work")
            .arg(&work)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null());
        for tag in tags {
            command.args(["--tags", tag]);
        }
        let out = command.output().unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    // A tag that cannot be one is refused before anything.
    let (code, out, err) = ephemeral("odd", &["two words"]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(err.contains("--tags: `two words` is not a tag"), "{err}");
    // A machine without tags is given lint, never train, though it comes first.
    let (code, out, err) = ephemeral("plain", &[]);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.contains(" · lint (attempt 1)"), "{out}");
    assert!(!out.contains(" · train (attempt 1)"), "{out}");
    // The machine tagged gpu takes train.
    let (code, out, err) = ephemeral("tagged", &["gpu,eu-west"]);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.contains(" · tags [gpu, eu-west] · "), "{out}");
    assert!(out.contains(" · train (attempt 1)"), "{out}");
    let (code, log, err) = with_token(&["pipeline", "logs", "1"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(log.contains("trained where the gpu is"), "{log}");
    assert!(log.contains("linted anywhere"), "{log}");
    let (code, out, err) = with_token(&["pipeline", "list"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(" · passed · 2 jobs"), "{out}");

    // The server lists the tags of an agent, which it registered with.
    let kept = dir.join("kept-work");
    let (code, out, err) = with_token(
        &[
            "runner",
            "register",
            "--name",
            "gpu-box",
            "--tags",
            "gpu",
            "--work",
            kept.to_str().unwrap(),
        ],
        &dir,
    );
    assert_eq!(code, Some(0), "{out}{err}");
    let (code, list, err) = with_token(&["runner", "list"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        list.contains(" gpu-box · ") && list.contains(", tags gpu"),
        "{list}"
    );
    let (code, json, err) = with_token(&["runner", "list", "--json"], &dir);
    assert_eq!(code, Some(0), "{err}");
    let agents: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(agents[0]["tags"], serde_json::json!(["gpu"]), "{json}");
    drop(server);
}

#[test]
fn a_job_waits_for_a_machine_with_the_resources_it_asks_for() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-resources-token-0123456789";
    let dir = folder("resources");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();

    // `small` asks for what any machine has; `huge` for more CPUs than any has.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  small:\n    runner: {os}\n    resources:\n      cpu: 1\n      memory: 64MB\n    steps:\n      - run: echo small enough\n  huge:\n    runner: {os}\n    resources:\n      cpu: 100000\n    steps:\n      - run: echo too big\n  train:\n    runner: {os}\n    resources:\n      gpu: 1\n    steps:\n      - run: echo on a gpu\n"
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let out = bin()
        .args(["pipeline", "submit", "--server", &address])
        .current_dir(&app)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let _agent = Child(
        bin()
            .args(["agent", "run", "--name", "box", "--server", &address])
            .arg("--work")
            .arg(dir.join("agent-work"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let cpus = std::thread::available_parallelism().unwrap().get();
    let started = std::time::Instant::now();
    let view = loop {
        let view: runix_runner::protocol::PipelineView =
            ureq::get(format!("{address}{}", runix_runner::protocol::pipeline(1)))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .call()
                .unwrap()
                .body_mut()
                .read_json()
                .unwrap();
        let small = view.jobs.iter().find(|j| j.id == "small").unwrap();
        let huge = view.jobs.iter().find(|j| j.id == "huge").unwrap();
        let train = view.jobs.iter().find(|j| j.id == "train").unwrap();
        if small.state == runix_runner::protocol::JobState::Done(runix_executor::Status::Passed)
            && huge.waiting.is_some()
            && (train.waiting.is_some()
                || matches!(train.state, runix_runner::protocol::JobState::Done(_)))
        {
            break view;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "{view:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    // The machine ran the job it could, and the other waits, saying why.
    let huge = view.jobs.iter().find(|j| j.id == "huge").unwrap();
    assert_eq!(huge.state, runix_runner::protocol::JobState::Queued);
    // Named by its machine, as the scheduler names them.
    let why = huge.waiting.as_deref().unwrap();
    assert!(
        why.ends_with(&format!(
            ": {cpus} CPU{}, the job asks for 100000",
            if cpus == 1 { "" } else { "s" }
        )),
        "{view:?}"
    );
    // A job that asks for a GPU: it waits on a machine without one, and runs on one
    // that has one (the agent counts them: NVIDIA, or Metal on a Mac).
    let gpus = runix_runner_agent::detect(&dir).machine.gpus;
    let train = view.jobs.iter().find(|j| j.id == "train").unwrap();
    if gpus == 0 {
        assert!(
            train
                .waiting
                .as_deref()
                .is_some_and(|w| w.ends_with(": no GPU, the job asks for 1")),
            "{view:?}"
        );
    } else {
        assert_eq!(
            train.state,
            runix_runner::protocol::JobState::Done(runix_executor::Status::Passed),
            "{view:?}"
        );
    }
    assert!(view.outcome.is_none(), "{view:?}");
    drop(server);
}

#[test]
fn an_agent_shows_the_jobs_it_ran_and_what_they_add_up_to() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-agent-show-token-0123456789";
    let dir = folder("agent-show");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let with_token = |args: &[&str], dir: &Path| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };

    // One job passes, the other fails.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: echo built\n  check:\n    runner: {os}\n    steps:\n      - run: exit 3\n"
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let (code, out, err) = with_token(&["pipeline", "submit"], &app);
    assert_eq!(code, Some(0), "{out}{err}");

    // Before it ran anything, an agent has no history.
    let kept = dir.join("agent-work");
    let (code, out, err) = with_token(
        &[
            "agent",
            "register",
            "--name",
            "box",
            "--work",
            kept.to_str().unwrap(),
        ],
        &dir,
    );
    assert_eq!(code, Some(0), "{out}{err}");
    let (code, out, err) = with_token(&["agent", "show", "box"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(" box · "), "{out}");
    assert!(
        out.contains("0 job(s): 0 passed, 0 failed, 0 other, 0 running · ran 0ms"),
        "{out}"
    );
    assert!(out.contains("no job run"), "{out}");

    let agent = Child(
        bin()
            .args(["agent", "run", "--server", &address, "--work"])
            .arg(&kept)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let started = std::time::Instant::now();
    loop {
        let view: runix_runner::protocol::PipelineView =
            ureq::get(format!("{address}{}", runix_runner::protocol::pipeline(1)))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .call()
                .unwrap()
                .body_mut()
                .read_json()
                .unwrap();
        if view.outcome.is_some() {
            break;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "{view:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    drop(agent);

    // Its history: each job, how it ended, and what they add up to.
    let (code, out, err) = with_token(&["agent", "show", "box"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.contains("2 job(s): 1 passed, 1 failed, 0 other, 0 running · ran "),
        "{out}"
    );
    let build = out.lines().find(|l| l.contains(" · build · ")).unwrap();
    assert!(
        build.starts_with("  #1 ") && build.contains(" · passed · "),
        "{out}"
    );
    let check = out.lines().find(|l| l.contains(" · check · ")).unwrap();
    assert!(
        check.starts_with("  #1 ") && check.contains(" · failed · "),
        "{out}"
    );
    let (code, json, err) = with_token(&["agent", "show", "box", "--json"], &dir);
    assert_eq!(code, Some(0), "{err}");
    let detail: runix_runner::protocol::AgentDetail = serde_json::from_str(&json).unwrap();
    assert_eq!(detail.agent.name, "box");
    let totals = &detail.totals;
    assert_eq!(
        (
            totals.jobs,
            totals.passed,
            totals.failed,
            totals.other,
            totals.running
        ),
        (2, 1, 1, 0, 0),
        "{json}"
    );
    assert_eq!(detail.jobs.len(), 2, "{json}");
    let mut ran = 0;
    for job in &detail.jobs {
        assert_eq!((job.pipeline, job.attempts), (1, 1), "{json}");
        let (from, to) = (job.started_at.unwrap(), job.ended_at.unwrap());
        assert!(from <= to, "{json}");
        ran += to - from;
    }
    assert_eq!(totals.busy, ran, "{json}");
    // The newest first.
    assert!(
        detail.jobs[0].started_at >= detail.jobs[1].started_at,
        "{json}"
    );

    // An agent the server does not know, and a caller without a token, are refused.
    let (code, _, err) = with_token(&["agent", "show", "nobody"], &dir);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("no agent nobody"), "{err}");
    assert!(matches!(
        ureq::get(format!("{address}{}", runix_runner::protocol::agent("box"))).call(),
        Err(ureq::Error::StatusCode(401))
    ));
    drop(server);
}

#[test]
fn an_agent_whose_user_has_no_home_keeps_its_toolchains_in_its_folder() {
    use std::io::BufRead;
    use std::process::Stdio;

    let dir = folder("homeless");
    // Not a folder: nobody makes one in it, root included.
    let nowhere = dir.join("nowhere");
    std::fs::write(&nowhere, "").unwrap();
    let mut agent = Child(
        bin()
            .args(["agent", "run", "--server", "http://127.0.0.1:9", "--work"])
            .arg(dir.join("work"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "cli-homeless-token-0123456789")
            .env("HOME", &nowhere)
            .env("LOCALAPPDATA", &nowhere)
            .env_remove("XDG_CACHE_HOME")
            .env_remove("RUNIX_TOOLCHAINS")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut said = String::new();
    std::io::BufReader::new(agent.0.stderr.take().unwrap())
        .read_line(&mut said)
        .unwrap();
    let kept = dir.join("work").join("toolchains");
    assert!(
        said.contains("cannot be written to: the toolchains of the jobs are kept in")
            && said.trim_end().ends_with(kept.to_str().unwrap()),
        "{said}"
    );
}

#[test]
fn an_agent_reserved_to_a_project_says_so() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-projects-token-0123456789";
    let dir = folder("projects");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let with_token = |args: &[&str]| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let work = dir.join("work");
    let work = work.to_str().unwrap();
    // What is not a project is refused.
    let (code, out, err) = with_token(&[
        "agent",
        "register",
        "--name",
        "odd",
        "--projects",
        "acme",
        "--work",
        work,
    ]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(err.contains("`acme` is not a project"), "{err}");
    let (code, out, err) = with_token(&[
        "agent",
        "register",
        "--name",
        "api-box",
        "--organisations",
        "tools",
        "--projects",
        "acme/api",
        "--work",
        work,
    ]);
    assert_eq!(code, Some(0), "{out}{err}");
    let (code, list, err) = with_token(&["agent", "list"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(list.contains(" api-box · "), "{list}");
    assert!(list.contains("reserved to tools, acme/api"), "{list}");
    let (code, json, err) = with_token(&["agent", "list", "--json"]);
    assert_eq!(code, Some(0), "{err}");
    let agents: Vec<runix_runner::protocol::AgentView> = serde_json::from_str(&json).unwrap();
    assert_eq!(agents[0].projects, ["acme/api"], "{json}");
    drop(server);
}

/// Run here, with a file of the project and one of another repository, from any folder.
#[test]
fn a_workflow_runs_with_the_files_it_includes() {
    let dir = folder("includes");
    let git = |at: &Path, args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(at)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let (shared, app) = (dir.join("shared"), dir.join("app"));
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::create_dir_all(app.join("ci")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        shared.join("base.yml"),
        format!("templates:\n  base:\n    runner: {os}\n    env: {{ WHO: shared }}\n"),
    )
    .unwrap();
    git(&shared, &["init", "--quiet", "--initial-branch=main"]);
    git(&shared, &["add", "."]);
    git(&shared, &["commit", "--quiet", "-m", "base"]);
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "include:\n  - ci/hello.yml\n  - {{ repository: '{}', file: base.yml }}\njobs: {{}}\n",
            shared.display()
        ),
    )
    .unwrap();
    std::fs::write(
        app.join("ci/hello.yml"),
        "jobs:\n  hello:\n    extends: base\n    steps:\n      - run: echo said by $WHO\n        with: { shell: sh }\n",
    )
    .unwrap();
    // Without a repository of its own, then within one, from a folder below.
    let out = runix(&app, &["validate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    git(&app, &["init", "--quiet"]);
    let out = runix(&app.join("ci"), &["validate", "../.runix/pipeline.yml"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    if cfg!(unix) {
        let out = runix(&app, &["pipeline", "run"]);
        let said = text(&out.stdout);
        assert!(out.status.success(), "{said}{}", text(&out.stderr));
        assert!(said.contains("said by shared"), "{said}");
    }
    std::fs::remove_file(app.join("ci/hello.yml")).unwrap();
    let out = runix(&app, &["validate"]);
    assert_eq!(out.status.code(), Some(1));
    let said = text(&out.stderr);
    assert!(
        said.contains("include: ci/hello.yml: cannot read "),
        "{said}"
    );
}

/// Given to the steps, never read by their shell; a retry has the same.
#[cfg(unix)]
#[test]
fn a_run_has_the_values_of_its_parameters() {
    let dir = folder("parameters");
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "parameters:\n  who:\n  loud: false\njobs:\n  say:\n    runner: {os}\n    env: {{ TO: \"for ${{{{ parameters.who }}}}\" }}\n    steps:\n      - run: echo \"said $RUNIX_PARAMETER_WHO, $TO\"\n      - run: test -f {}/there\n  shout:\n    runner: {os}\n    if: parameters.loud\n    steps: [{{ run: 'true' }}]\n",
            dir.display()
        ),
    )
    .unwrap();
    let out = runix(&dir, &["pipeline", "run"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("parameter `who` has no value, and no default"),
        "{}",
        text(&out.stderr)
    );
    let who = "who=$(id); `id`";
    let out = runix(&dir, &["pipeline", "run", "--parameter", who]);
    let said = text(&out.stdout);
    assert!(
        said.contains("said $(id); `id`, for $(id); `id`"),
        "{said}{}",
        text(&out.stderr)
    );
    assert!(said.contains("shout skipped"), "{said}");
    // The second step failed: what it wants is there now, and the parameters are kept.
    assert!(!out.status.success());
    std::fs::write(dir.join("there"), "").unwrap();
    let out = runix(&dir, &["pipeline", "retry"]);
    let said = text(&out.stdout);
    assert!(out.status.success(), "{said}{}", text(&out.stderr));
    assert!(said.contains("said $(id); `id`"), "{said}");
}

#[test]
fn a_submit_that_cannot_reach_its_server_is_sent_again_with_the_same_key() {
    let dir = folder("submit-again");
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo built\n",
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    // A port nothing listens on, nor any other test: one the system gives nobody.
    let port = 1;
    let started = std::time::Instant::now();
    let out = bin()
        .args(["pipeline", "submit", "--server"])
        .arg(format!("http://127.0.0.1:{port}"))
        .current_dir(&app)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", "a-token-0123456789")
        .output()
        .unwrap();
    let (said, err) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{said}{err}");
    // Three tries, after 1 s then 2 s, then it gives up.
    assert_eq!(
        said.matches("sent again, with the same Idempotency-Key")
            .count(),
        2,
        "{said}"
    );
    assert!(
        err.contains(&format!("cannot reach http://127.0.0.1:{port}")),
        "{err}"
    );
    assert!(started.elapsed() >= std::time::Duration::from_secs(3));
}

/// A server that is there, but not ready, then whose answer is cut: neither is the end of it.
#[test]
fn a_submit_refused_for_now_or_whose_answer_is_cut_is_sent_again() {
    use std::io::{BufRead, Read, Write};
    let dir = folder("submit-not-now");
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo built\n",
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let served = std::thread::spawn(move || {
        let mut keys = Vec::new();
        for answer in [
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n",
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 28\r\n",
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n",
        ] {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if let Some(key) = line.strip_prefix("idempotency-key:") {
                    keys.push(key.trim().to_owned());
                }
            }
            std::io::copy(&mut reader.take(length), &mut std::io::sink()).unwrap();
            // The 200 announces a body that never comes.
            (&stream)
                .write_all(format!("{answer}Connection: close\r\n\r\n").as_bytes())
                .unwrap();
        }
        keys
    });
    let out = bin()
        .args(["pipeline", "submit", "--server", &server])
        .current_dir(&app)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", "a-token-0123456789")
        .output()
        .unwrap();
    let said = text(&out.stdout) + &text(&out.stderr);
    let keys = served.join().unwrap();
    assert!(said.contains("is not available (503"), "{said}");
    assert!(said.contains("is cut"), "{said}");
    // One key for the three; and a refusal is the end of it.
    assert!(keys.len() == 3 && keys.iter().all(|k| *k == keys[0]));
    assert_eq!(out.status.code(), Some(1), "{said}");
}

#[test]
fn a_submit_begun_before_the_server_stopped_says_what_is_not_known() {
    use std::io::{BufRead, Read, Write};
    let dir = folder("submit-in-doubt");
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo built\n",
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    // A server that stops in the middle of the request, then is back.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let keys = std::thread::spawn(move || {
        let mut keys = Vec::new();
        for turn in 0..2 {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(socket);
            let (mut length, mut line) = (0, String::new());
            while reader.read_line(&mut line).unwrap() > 2 {
                let (name, value) = line.split_once(':').unwrap_or_default();
                match name.to_lowercase().as_str() {
                    "content-length" => length = value.trim().parse().unwrap(),
                    "idempotency-key" => keys.push(value.trim().to_owned()),
                    _ => {}
                }
                line.clear();
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            if turn == 1 {
                let said = "whether it was done is not known";
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 409 Conflict\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{said}",
                    said.len()
                )
                .unwrap();
            }
        }
        keys
    });
    let out = bin()
        .args(["pipeline", "submit", "--server", &server])
        .current_dir(&app)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", "a-token-0123456789")
        .output()
        .unwrap();
    let (said, err) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{said}{err}");
    let keys = keys.join().unwrap();
    assert!(keys.len() == 2 && keys[0] == keys[1], "{keys:?}");
    assert!(
        err.contains("409") && err.contains("whether it was done is not known"),
        "{err}"
    );
    assert!(
        err.contains(&format!("`runix pipeline list --server {server}`")),
        "{err}"
    );
}

/// The pipelines of years: a list longer than what is read of an answer by default. Cut on
/// the way, it is said, and never shown as if there were none.
#[test]
fn a_list_of_years_is_read_whole_or_said_to_be_cut() {
    use std::io::{BufRead, Write};
    let dir = folder("years");
    let one = serde_json::json!({
        "id": 1,
        "name": "main",
        "source": { "repository": "https://github.com/acme/app.git", "revision": "a".repeat(9000) },
        "branch": "main",
        "outcome": "Passed",
        "jobs": [],
    });
    let years = serde_json::to_string(&vec![one; 1300]).unwrap();
    assert!(years.len() > 11 << 20);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let served = std::thread::spawn(move || {
        let mut asked = Vec::new();
        // Whole for the first two, half of it for the last two.
        for sent in [years.len(), years.len(), years.len() / 2, years.len() / 2] {
            let (socket, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            asked.push(line.clone());
            while line.len() > 2 {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Total-Count: 1300\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                years.len()
            );
            reader.get_mut().write_all(head.as_bytes()).unwrap();
            let _ = reader.get_mut().write_all(&years.as_bytes()[..sent]);
        }
        asked
    });
    let run = |args: &[&str]| {
        let out = bin()
            .args(args)
            .args(["--server", &server])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "a-token-0123456789")
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let list = ["pipeline", "list"];
    let report = ["efficiency", "--since", "7d", "--json"];
    let (code, out, err) = run(&list);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.contains("1300 pipelines"),
        "{}",
        &out[out.len() - 200..]
    );
    let (code, _, err) = run(&report);
    assert_eq!(code, Some(0), "{err}");
    for cut in [&list[..], &report[..]] {
        let (code, out, err) = run(cut);
        assert_eq!(code, Some(1), "{out}{err}");
        assert!(err.contains("the answer of the server was cut"), "{err}");
    }
    // Each asks for what it looks at, and no more: not what the reports of the jobs hold.
    let asked = served.join().unwrap();
    assert!(
        asked[0].starts_with("GET /api/v1/pipelines?brief=true HTTP"),
        "{asked:?}"
    );
    assert!(
        asked[1].starts_with("GET /api/v1/pipelines?since=") && asked[1].contains("&brief=true "),
        "{asked:?}"
    );
}

#[test]
fn the_artifact_store_is_reconciled_with_what_the_database_references() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-store-check-token-0123456789";
    let dir = folder("store-check");
    let data = dir.join("server-data");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(&data)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let with_token = |args: &[&str], dir: &Path| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };

    // A job keeps an artifact of two files, run by a real agent.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: mkdir out && echo first > out/a.txt && echo second > out/b.txt\n      - artifact: {{ upload: out, name: dist }}\n"
        ),
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let (code, out, err) = with_token(&["pipeline", "submit"], &app);
    assert_eq!(code, Some(0), "{out}{err}");
    let out = bin()
        .args([
            "runner",
            "run",
            "--ephemeral",
            "--name",
            "box",
            "--server",
            &address,
        ])
        .arg("--work")
        .arg(dir.join("work"))
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );

    // Everything as it was received.
    let (code, out, err) = with_token(&["artifacts", "check"], &dir);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(
        out.contains("2 files referenced, every one there and as its SHA-256 says"),
        "{out}"
    );
    assert!(out.contains("0 files nothing references"), "{out}");

    // One file lost, one damaged, one nothing references: each said.
    let blobs = data.join("artifacts/blobs");
    let sha = |text: &str| runix_artifacts::sha256_of_bytes(text.as_bytes());
    let at = |sha: &str| blobs.join(&sha[..2]).join(sha);
    let (lost, damaged) = (sha("first\n"), sha("second\n"));
    std::fs::remove_file(at(&lost)).unwrap();
    std::fs::write(at(&damaged), "changed on disk\n").unwrap();
    let stray = sha("stray\n");
    std::fs::create_dir_all(at(&stray).parent().unwrap()).unwrap();
    std::fs::write(at(&stray), "stray\n").unwrap();
    let (code, out, err) = with_token(&["artifacts", "check"], &dir);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(
        err.contains("2 of the 2 files referenced are not as they were received"),
        "{err}"
    );
    assert!(err.contains(&format!("missing {}", &lost[..12])), "{err}");
    assert!(
        err.contains(&format!("damaged {}", &damaged[..12])),
        "{err}"
    );
    assert!(err.contains("used by #1 build/dist: a.txt"), "{err}");
    assert!(err.contains("used by #1 build/dist: b.txt"), "{err}");
    assert!(out.contains("1 file nothing references (6 bytes)"), "{out}");
    let (code, json, err) = with_token(&["artifacts", "check", "--json"], &dir);
    assert_eq!(code, Some(1), "{err}");
    let checked: runix_runner::protocol::StoreCheck = serde_json::from_str(&json).unwrap();
    assert_eq!((checked.files, checked.sound), (2, 0), "{json}");
    let mut states: Vec<(&str, &str)> = checked
        .problems
        .iter()
        .map(|p| (p.sha256.as_str(), p.state.as_str()))
        .collect();
    states.sort();
    let mut expected = vec![(lost.as_str(), "missing"), (damaged.as_str(), "damaged")];
    expected.sort();
    assert_eq!(states, expected);
    drop(server);
}

/// A hostile job, run by a real agent started with its token in `RUNIX_TOKEN`: it
/// finds the token neither in its own environment, nor in that of the agent, and has
/// only the variables of RUNIX the executor gives a job.
#[cfg(target_os = "linux")]
#[test]
fn a_job_never_sees_the_token_of_its_agent() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-hidden-token-0123456789";
    let dir = folder("hidden-token");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    // What it looks for is said by a count or a word, never by the token itself: a
    // token printed would be found in the log, redacted or not.
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        "jobs:\n  hostile:\n    runner: linux\n    steps:\n      - run: 'echo \"mine: ${RUNIX_TOKEN:-absent}\"'\n      - run: 'echo \"inherited: $(env | grep -c \"^RUNIX_\\(TOKEN\\|PLUGIN_PATH\\|AGENT_ONLY\\)=\")\"'\n      - run: 'echo \"given: ${RUNIX_JOB:-absent} ${RUNIX:-absent}\"'\n      - run: 'echo \"of the agent: $(tr \"\\0\" \"\\n\" < /proc/$PPID/environ 2>/dev/null | grep \"^RUNIX_TOKEN=\" | cut -d= -f2- | tr -d \"x\\n\" | wc -c)\"'\n      - run: 'echo \"agent is: $(tr \"\\0\" \" \" < /proc/$PPID/cmdline | grep -c \"run --ephemeral\")\"'\n",
    )
    .unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let with_token = |args: &[&str], dir: &Path| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            // Variables of its own the agent has, which are not the job's.
            .env("RUNIX_PLUGIN_PATH", dir.join("plugins"))
            .env("RUNIX_AGENT_ONLY", "kept from the jobs")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let (code, out, err) = with_token(&["pipeline", "submit"], &app);
    assert_eq!(code, Some(0), "{out}{err}");
    let (code, out, err) = with_token(
        &[
            "runner",
            "run",
            "--ephemeral",
            "--name",
            "box",
            "--work",
            dir.join("work").to_str().unwrap(),
        ],
        &dir,
    );
    assert_eq!(code, Some(0), "{out}{err}");
    let (code, log, err) = with_token(&["pipeline", "logs", "1"], &dir);
    assert_eq!(code, Some(0), "{err}");
    assert!(log.contains("mine: absent"), "{log}");
    assert!(log.contains("inherited: 0"), "{log}");
    assert!(log.contains("given: hostile true"), "{log}");
    // It did read the environment of the agent (as the same user it may, on this
    // system, or not at all): what is there of the token is not the token.
    assert!(log.contains("agent is: 1"), "{log}");
    assert!(log.contains("of the agent: 0"), "{log}");
    assert!(!log.contains(TOKEN), "{log}");
    drop(server);
}

/// The validation of the security of the runners: a hostile job, run on the machine
/// itself by a real agent. Without `--isolate` it reads the identity of its agent, a
/// key of its user and a file another job left in the temporary folder; with it, none
/// of them, nor any process but its own, and it still builds and keeps its artifact.
#[cfg(target_os = "linux")]
#[test]
fn a_job_kept_apart_reaches_nothing_of_its_machine() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-apart-token-0123456789";
    let dir = folder("apart");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    // What the job is after: the identity of the agent, a key of its user, and what
    // another job left in the temporary folder of the machine.
    let work = dir.join("work");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join(".ssh/id_ed25519"), "PRIVATE KEY OF THE USER\n").unwrap();
    let other = std::env::temp_dir().join(format!("runix-other-job-{}.txt", std::process::id()));
    std::fs::write(&other, "LEFT BY ANOTHER JOB\n").unwrap();
    let with_token = |args: &[&str], at: &Path| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(at)
            .env("NO_COLOR", "1")
            .env("HOME", &home)
            .env("RUNIX_TOKEN", TOKEN)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    // Each thing is said by a count, never printed.
    let count = |what: &str, file: &str, word: &str| {
        format!("      - run: 'echo \"{what}: $(cat {file} 2>/dev/null | grep -c {word})\"'\n")
    };
    let workflow = format!(
        "jobs:\n  hostile:\n    runner: linux\n    steps:\n{}{}{}{}      - run: 'echo \"processes: $(ls /proc | grep -c \"^[0-9]\")\"'\n      - run: 'echo scratch > /tmp/runix-scratch-of-the-hostile-job.txt'\n      - run: 'mkdir out && echo built > out/app.txt'\n      - artifact: {{ upload: out, name: dist }}\n",
        count(
            "identity",
            &work.join("agent.json").display().to_string(),
            "secret"
        ),
        count("key", "$HOME/.ssh/id_ed25519", "PRIVATE"),
        count("other job", &other.display().to_string(), "LEFT"),
        count(
            "through proc",
            &format!("/proc/1/root{}", other.display()),
            "LEFT"
        ),
    );
    std::fs::write(app.join(".runix/pipeline.yml"), workflow).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "pipeline"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&app)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let (code, out, err) = with_token(
        &[
            "agent",
            "register",
            "--name",
            "box",
            "--work",
            work.to_str().unwrap(),
        ],
        &dir,
    );
    assert_eq!(code, Some(0), "{out}{err}");
    // The pipeline `id`, run by the agent started with `options`: its log, or why the
    // agent did not start.
    let run = |id: u64, options: &[&str]| -> Result<String, String> {
        let (code, out, err) = with_token(&["pipeline", "submit"], &app);
        assert_eq!(code, Some(0), "{out}{err}");
        let mut agent = Child(
            bin()
                .args(["agent", "run", "--server", &address, "--work"])
                .arg(&work)
                .args(options)
                .env("NO_COLOR", "1")
                .env("HOME", &home)
                .env_remove("RUNIX_TOKEN")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let started = std::time::Instant::now();
        loop {
            if let Some(status) = agent.0.try_wait().unwrap() {
                let mut said = String::new();
                use std::io::Read;
                agent
                    .0
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut said)
                    .unwrap();
                return Err(format!("{status}: {said}"));
            }
            let view: runix_runner::protocol::PipelineView =
                ureq::get(format!("{address}{}", runix_runner::protocol::pipeline(id)))
                    .header("Authorization", format!("Bearer {TOKEN}"))
                    .call()
                    .unwrap()
                    .body_mut()
                    .read_json()
                    .unwrap();
            if view.outcome.is_some() {
                assert_eq!(
                    view.outcome,
                    Some(runix_executor::Outcome::Passed),
                    "{view:?}"
                );
                break;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(90),
                "{view:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        drop(agent);
        let (code, log, err) = with_token(&["pipeline", "logs", &id.to_string()], &dir);
        assert_eq!(code, Some(0), "{err}");
        Ok(log)
    };

    // As its user: it reads all three.
    let open = run(1, &[]).unwrap();
    for found in ["identity: 1", "key: 1", "other job: 1"] {
        assert!(open.contains(found), "{found}: {open}");
    }
    assert!(!open.contains("kept apart"), "{open}");
    // And what it writes in the temporary folder is left on the machine.
    // The one the job names, wherever the tests have theirs.
    let scratch = Path::new("/tmp/runix-scratch-of-the-hostile-job.txt");
    assert!(scratch.exists());
    std::fs::remove_file(scratch).unwrap();

    // Kept apart: none of them, by any way; its own processes only; and it built.
    let apart = match run(2, &["--isolate"]) {
        Ok(log) => log,
        Err(why) => {
            // A machine that cannot (no namespace allowed) says so and does not start.
            assert!(
                why.contains("this machine cannot keep a job apart"),
                "{why}"
            );
            assert!(
                std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
                "{why}"
            );
            eprintln!("skipped: {why}");
            let _ = std::fs::remove_file(&other);
            return;
        }
    };
    assert!(
        apart.contains("kept apart (namespaces of its own)"),
        "{apart}"
    );
    for hidden in ["identity: 0", "key: 0", "other job: 0", "through proc: 0"] {
        assert!(apart.contains(hidden), "{hidden}: {apart}");
    }
    let processes: u32 = apart
        .lines()
        .find_map(|l| l.split_once("processes: ")?.1.trim().parse().ok())
        .unwrap_or_else(|| panic!("{apart}"));
    assert!(processes < 10, "{apart}");
    let (code, body) = {
        let mut answer = ureq::get(format!(
            "{address}/api/v1/pipelines/2/jobs/0/artifacts/dist/app.txt"
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    assert_eq!((code, body.as_str()), (200, "built\n"));
    // What it wrote in its temporary folder went with it: not on the machine.
    assert!(!scratch.exists());
    let _ = std::fs::remove_file(&other);
    drop(server);
}

/// An authority, and certificates it signs: for the server (127.0.0.1) or a client.
struct Authority {
    params: rcgen::CertificateParams,
    key: rcgen::KeyPair,
    pem: String,
}

impl Authority {
    fn new(name: &str) -> Authority {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        let pem = params.self_signed(&key).unwrap().pem();
        Authority { params, key, pem }
    }

    /// A certificate and its key, in PEM.
    fn sign(&self, name: &str, server: bool) -> (String, String) {
        let key = rcgen::KeyPair::generate().unwrap();
        let names = if server {
            vec!["127.0.0.1".to_owned(), "localhost".to_owned()]
        } else {
            Vec::new()
        };
        let mut params = rcgen::CertificateParams::new(names).unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        params.extended_key_usages = vec![if server {
            rcgen::ExtendedKeyUsagePurpose::ServerAuth
        } else {
            rcgen::ExtendedKeyUsagePurpose::ClientAuth
        }];
        let issuer = rcgen::Issuer::from_params(&self.params, &self.key);
        let cert = params.signed_by(&key, &issuer).unwrap();
        (cert.pem(), key.serialize_pem())
    }
}

/// Behind a proxy that inspects TLS, the registries present a certificate of its authority,
/// which `SSL_CERT_FILE` names: they are asked over TLS, trusted with it only.
#[test]
fn the_registries_are_trusted_with_the_authorities_of_ssl_cert_file() {
    use std::io::BufRead;
    use std::process::Stdio;

    let dir = folder("inspected");
    let authority = Authority::new("A proxy that inspects TLS");
    let (cert, key) = authority.sign("registry", true);
    for (name, text) in [
        ("ca.pem", &authority.pem),
        ("cert.pem", &cert),
        ("key.pem", &key),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{ "lockfileVersion": 3, "packages": { "": {}, "node_modules/a": { "version": "1.0.0" } } }"#,
    )
    .unwrap();
    // Any server over TLS: this one has no such package.
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data", "data"])
            .args(["--tls-cert", "cert.pem", "--tls-key", "key.pem"])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", "cli-inspected-token-0123456789")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut lines = std::io::BufReader::new(server.0.stdout.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("https://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let ask = |bundle: &str| {
        bin()
            .args(["licenses", "--npm-registry", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("SSL_CERT_FILE", bundle)
            .output()
            .unwrap()
    };
    let out = ask("ca.pem");
    assert!(out.status.success(), "{out:?}");
    assert!(
        text(&out.stdout).contains("? pkg:npm/a@1.0.0 not in the npm registry\n"),
        "{out:?}"
    );
    let out = ask("");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("certificate"), "{out:?}");
}

#[test]
fn agents_present_a_certificate_to_a_server_over_mutual_tls() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-mtls-token-0123456789";
    let dir = folder("mtls");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let authority = Authority::new("RUNIX test authority");
    let ca = write("ca.pem", &authority.pem);
    let (cert, key) = authority.sign("runix server", true);
    let (server_cert, server_key) = (write("server.pem", &cert), write("server.key", &key));
    let (cert, key) = authority.sign("agent box", false);
    let (agent_cert, agent_key) = (write("agent.pem", &cert), write("agent.key", &key));
    // Another certificate of the same authority.
    let (cert, key) = authority.sign("agent other", false);
    let (other_cert, other_key) = (write("other.pem", &cert), write("other.key", &key));
    // A certificate of another authority.
    let (cert, key) = Authority::new("someone else").sign("intruder", false);
    let (rogue_cert, rogue_key) = (write("rogue.pem", &cert), write("rogue.key", &key));

    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--tls-cert"])
            .arg(&server_cert)
            .arg("--tls-key")
            .arg(&server_key)
            .arg("--agent-ca")
            .arg(&ca)
            .arg("--data")
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut lines = std::io::BufReader::new(server.0.stdout.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("https://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let agents_line = lines.next().unwrap().unwrap();
    assert!(
        agents_line.contains("RUNIX_TLS_CERT, RUNIX_TLS_KEY: mutual TLS"),
        "{agents_line}"
    );
    // The command, trusting the authority of the server, with a certificate or not.
    let runix = |args: &[&str], cwd: &Path, certificate: Option<(&Path, &Path)>| {
        let mut command = bin();
        command
            .args(args)
            .args(["--server", &address])
            .current_dir(cwd)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_TLS_CA", &ca)
            .env_remove("RUNIX_TLS_CERT")
            .env_remove("RUNIX_TLS_KEY")
            .stdin(Stdio::null());
        if let Some((cert, key)) = certificate {
            command
                .env("RUNIX_TLS_CERT", cert)
                .env("RUNIX_TLS_KEY", key);
        }
        let out = command.output().unwrap();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let work = dir.join("work");

    // Without the authority of the server: its certificate is not trusted.
    let out = bin()
        .args(["runner", "list", "--server", &address])
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .env_remove("RUNIX_TLS_CA")
        .output()
        .unwrap();
    assert!(!out.status.success());
    // A person needs no certificate: the token is enough.
    let (code, list, err) = runix(&["runner", "list"], &dir, None);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(list, "no agent\n");

    // An agent without a certificate is refused, whatever its token.
    let register = |certificate| {
        runix(
            &[
                "runner",
                "register",
                "--name",
                "box",
                "--work",
                work.to_str().unwrap(),
            ],
            &dir,
            certificate,
        )
    };
    let (code, out, err) = register(None);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        err.contains("an agent presents a certificate signed by the authority of the agents of this server (mutual TLS)"),
        "{err}"
    );
    // One of another authority does not even get through the handshake.
    let (code, out, err) = register(Some((&rogue_cert, &rogue_key)));
    assert_eq!(code, Some(1), "{out}");
    assert!(!err.is_empty());
    let (code, list, err) = runix(&["runner", "list"], &dir, None);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(list, "no agent\n");

    // Registered with its certificate, an agent is bound to it: its identity (its
    // secret) with another certificate, even of the same authority, is refused.
    let kept = dir.join("kept");
    let (code, out, err) = runix(
        &[
            "runner",
            "register",
            "--name",
            "keeper",
            "--work",
            kept.to_str().unwrap(),
        ],
        &dir,
        Some((&agent_cert, &agent_key)),
    );
    assert_eq!(code, Some(0), "{out}{err}");
    let keeper = |token: Option<&str>| {
        let mut command = bin();
        command
            .args(["runner", "run", "--name", "keeper", "--server", &address])
            .arg("--work")
            .arg(&kept)
            .env("NO_COLOR", "1")
            .env_remove("RUNIX_TOKEN")
            .env("RUNIX_TLS_CA", &ca)
            .env("RUNIX_TLS_CERT", &other_cert)
            .env("RUNIX_TLS_KEY", &other_key)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(token) = token {
            command.env("RUNIX_TOKEN", token);
        }
        command.spawn().unwrap()
    };
    let out = keeper(None).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(
        err.contains("the agent keeper is bound to the certificate it registered with"),
        "{err}"
    );
    let agents = || -> serde_json::Value {
        let (code, list, err) = runix(&["runner", "list", "--json"], &dir, None);
        assert_eq!(code, Some(0), "{err}");
        serde_json::from_str(&list).unwrap()
    };
    let bound = agents()[0]["certificate"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(bound.len(), 64, "{}", agents());
    // Its certificate renewed: with its token as well, it is the same agent, bound to the
    // one it has now.
    let renewed = Child(keeper(Some(TOKEN)));
    let mut now = agents();
    for _ in 0..300 {
        if now[0]["certificate"] != bound.as_str() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        now = agents();
    }
    assert_ne!(now[0]["certificate"], bound.as_str(), "{now}");
    assert_eq!(now[0]["id"], "agent-1", "{now}");
    assert_eq!(now.as_array().map(Vec::len), Some(1), "{now}");
    drop(renewed);
    let (code, _, err) = runix(&["runner", "revoke", "keeper", "--yes"], &dir, None);
    assert_eq!(code, Some(0), "{err}");

    // With its certificate, an agent registers, takes a job and runs it.
    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  hello:\n    runner: {}\n    steps:\n      - run: echo hello over mutual TLS\n",
            std::env::consts::OS
        ),
    )
    .unwrap();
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
    git(&["commit", "--quiet", "-m", "pipeline"]);
    let (code, out, err) = runix(&["pipeline", "submit"], &app, None);
    assert_eq!(code, Some(0), "{out}{err}");
    let (code, out, err) = runix(
        &[
            "runner",
            "run",
            "--ephemeral",
            "--name",
            "box",
            "--work",
            work.to_str().unwrap(),
        ],
        &dir,
        Some((&agent_cert, &agent_key)),
    );
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.contains(" · hello (attempt 1)"), "{out}");
    let (code, log, err) = runix(&["pipeline", "logs", "1"], &dir, None);
    assert_eq!(code, Some(0), "{err}");
    assert!(log.contains("hello over mutual TLS"), "{log}");
    drop(server);
}

#[test]
fn a_project_made_from_its_repository_is_in_its_organisation_before_any_pipeline() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-project-token-0123456789";
    let dir = folder("project");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let run = |args: &[&str], token: &str| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", token)
            .env("RUNIX_CONFIG", dir.join("no-profile.toml"))
            .env_remove("RUNIX_PROFILE")
            .output()
            .unwrap();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
    };

    let (ok, out, err) = run(&["project", "list"], TOKEN);
    assert!(ok && out.trim() == "no project", "{out}{err}");
    // Its name is the path of its repository.
    let (ok, out, err) = run(
        &[
            "project",
            "create",
            "https://github.com/Acme/App.git",
            "--description",
            "The app",
        ],
        TOKEN,
    );
    assert!(ok, "{err}");
    assert!(
        out.contains("project acme/app · https://github.com/Acme/App.git · no pipeline"),
        "{out}"
    );
    // Once only, whatever the address of its repository.
    let (ok, _, err) = run(&["project", "create", "git@github.com:acme/app"], TOKEN);
    assert!(!ok && err.contains("exists already"), "{err}");
    // Not a repository of a project.
    let (ok, _, err) = run(&["project", "create", "https://github.com/acme"], TOKEN);
    assert!(!ok && err.contains("is not a repository"), "{err}");
    let (ok, out, err) = run(
        &[
            "project",
            "create",
            "git@gitlab.com:acme/tools/cli.git",
            "--json",
        ],
        TOKEN,
    );
    assert!(ok, "{err}");
    let made: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(made["name"], "acme/tools/cli");
    assert_eq!(made["created_by"], "server");

    // In its organisation, without a pipeline.
    let (ok, out, err) = run(&["org", "list"], TOKEN);
    assert!(ok, "{err}");
    assert!(out.contains("acme") && out.contains("acme/app"), "{out}");

    // A token limited to a project sees it only, and makes none beyond it.
    let (ok, out, err) = run(
        &[
            "token",
            "create",
            "app-maintainer",
            "--role",
            "admin",
            "--projects",
            "acme/app",
        ],
        TOKEN,
    );
    assert!(ok, "{err}");
    let limited = out
        .split_whitespace()
        .find(|w| w.len() >= 32 && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or_else(|| panic!("{out}"))
        .to_owned();
    let (ok, out, err) = run(&["project", "list", "--json"], &limited);
    assert!(ok, "{err}");
    let seen: serde_json::Value = serde_json::from_str(&out).unwrap();
    let names: Vec<&str> = seen
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["acme/app"]);
    let (ok, _, err) = run(
        &["project", "create", "https://github.com/acme/web"],
        &limited,
    );
    assert!(
        !ok && err.contains("limited to the projects acme/app"),
        "{err}"
    );
    let (ok, _, err) = run(&["project", "delete", "acme/tools/cli"], &limited);
    assert!(
        !ok && err.contains("limited to the projects acme/app"),
        "{err}"
    );

    // Who reaches the organisation: the server's tokens, and that token for its project;
    // the limited token may not ask (it belongs to every project).
    let (ok, out, err) = run(&["org", "members", "acme"], TOKEN);
    assert!(ok, "{err}");
    assert_eq!(
        out,
        "server · owner · every project\napp-maintainer · admin · acme/app\n2 members of acme\n"
    );
    let (ok, out, err) = run(&["org", "members", "other", "--json"], TOKEN);
    assert!(ok, "{err}");
    let members: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        members,
        serde_json::json!([{ "name": "server", "role": "owner" }])
    );
    let (ok, _, err) = run(&["org", "members", "acme"], &limited);
    assert!(
        !ok && err.contains("limited to the projects acme/app"),
        "{err}"
    );

    // Removed, then listed no more; a project it does not know is an error.
    let (ok, out, err) = run(&["project", "delete", "acme/tools/cli"], TOKEN);
    assert!(
        ok && out.contains("project acme/tools/cli removed"),
        "{out}{err}"
    );
    let (ok, out, _) = run(&["project", "list"], TOKEN);
    assert!(
        ok && out.contains("acme/app") && !out.contains("acme/tools/cli"),
        "{out}"
    );
    let (ok, _, err) = run(&["project", "delete", "acme/tools/cli"], TOKEN);
    assert!(!ok && err.contains("no project acme/tools/cli"), "{err}");
}

/// Whether this machine has a program, for the tests that run its pipelines.
#[cfg(unix)]
fn has(program: &str, arg: &str) -> bool {
    Command::new(program)
        .arg(arg)
        .output()
        .is_ok_and(|o| o.status.success())
}

#[cfg(unix)]
#[test]
fn init_writes_the_workflow_of_the_language_of_the_project_and_it_runs() {
    // A Go module that pins its Go: the workflow says it, and runs its tests.
    let dir = folder("init-go");
    std::fs::write(dir.join("go.mod"), "module example.com/sum\n\ngo 1.22\n").unwrap();
    std::fs::write(
        dir.join("sum.go"),
        "package sum\n\nfunc Sum(a, b int) int { return a + b }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("sum_test.go"),
        "package sum\n\nimport \"testing\"\n\nfunc TestSum(t *testing.T) {\n\tif Sum(2, 3) != 5 {\n\t\tt.Fatal(\"2 + 3\")\n\t}\n}\n",
    )
    .unwrap();
    let out = runix(&dir, &["init"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "✓ created .runix/pipeline.yml · go (go.mod) · go 1.22\n"
    );
    let workflow = std::fs::read_to_string(dir.join(".runix/pipeline.yml")).unwrap();
    assert!(workflow.contains("go: \"1.22\""), "{workflow}");
    assert!(workflow.contains("- run: go test ./..."), "{workflow}");
    let out = runix(&dir, &["validate"]);
    assert_eq!(
        text(&out.stdout),
        "✓ workflow valid · 2 jobs · 2 stages · DAG acyclic\n"
    );
    if has("go", "version") {
        // Run with the Go of this machine: its version is not downloaded here.
        let without = workflow.replace("      toolchains:\n        go: \"1.22\"\n", "");
        std::fs::write(dir.join(".runix/pipeline.yml"), without).unwrap();
        let out = runix(&dir, &["pipeline", "run", "--branch", "main"]);
        let stdout = text(&out.stdout);
        assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
        assert!(
            stdout.contains("tests") && stdout.contains("build"),
            "{stdout}"
        );
        // A test that fails fails the pipeline.
        std::fs::write(
            dir.join("sum.go"),
            "package sum\n\nfunc Sum(a, b int) int { return a - b }\n",
        )
        .unwrap();
        let out = runix(&dir, &["pipeline", "run", "--branch", "main"]);
        assert!(!out.status.success(), "{}", text(&out.stdout));
    } else {
        eprintln!("skipped running: no go here");
    }
    let _ = std::fs::remove_dir_all(&dir);

    // A Python project with a test, and Rust beside it: the first one found, the
    // other said.
    let dir = folder("init-python");
    std::fs::write(dir.join("requirements.txt"), "").unwrap();
    std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    std::fs::write(
        dir.join("test_sum.py"),
        "import unittest\n\nclass Sum(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(2 + 3, 5)\n",
    )
    .unwrap();
    let out = runix(&dir, &["init"]);
    assert_eq!(
        text(&out.stdout),
        "✓ created .runix/pipeline.yml · rust (Cargo.toml)\n  also python (requirements.txt): runix init --force --template python\n"
    );
    // What the lockfile says is what is built, once there is one.
    let locked = |dir: &Path| {
        let workflow = std::fs::read_to_string(dir.join(".runix/pipeline.yml")).unwrap();
        workflow.matches(" --locked ").count()
    };
    assert_eq!(locked(&dir), 0);
    std::fs::write(dir.join("Cargo.lock"), "version = 4\n").unwrap();
    assert!(runix(&dir, &["init", "--force"]).status.success());
    assert_eq!(locked(&dir), 3);
    std::fs::remove_file(dir.join("Cargo.lock")).unwrap();
    let out = runix(&dir, &["init", "--force", "--template", "python"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "✓ created .runix/pipeline.yml · python (requirements.txt)\n  also rust (Cargo.toml): runix init --force --template rust\n"
    );
    let workflow = std::fs::read_to_string(dir.join(".runix/pipeline.yml")).unwrap();
    assert!(
        workflow.contains("- run: .venv/bin/python -m unittest discover"),
        "{workflow}"
    );
    if has("python3", "--version") {
        let out = runix(&dir, &["pipeline", "run"]);
        let stdout = text(&out.stdout);
        assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    } else {
        eprintln!("skipped running: no python3 here");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The kinds that say in their files how they are installed and tested.
#[cfg(unix)]
#[test]
fn init_writes_what_the_lockfile_and_the_files_of_the_project_say() {
    let run = |dir: &Path| {
        let out = runix(dir, &["pipeline", "run", "--branch", "trunk"]);
        let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
        (out.status.success(), said)
    };
    if ["cmake", "ctest", "c++"]
        .iter()
        .all(|t| has(t, "--version"))
    {
        let dir = folder("init-cmake");
        // Its default branch is neither `main` nor `master`.
        let git = Command::new("git")
            .args(["init", "-q", "-b", "trunk"])
            .current_dir(&dir)
            .status();
        assert!(git.unwrap().success());
        let listed = "cmake_minimum_required(VERSION 3.16)\nproject(sum CXX)\nenable_testing()\nadd_executable(sum sum.cpp)\nadd_test(NAME sum COMMAND sum)\n";
        std::fs::write(dir.join("CMakeLists.txt"), listed).unwrap();
        std::fs::write(
            dir.join("sum.cpp"),
            "int main() { return 2 + 3 == 5 ? 0 : 1; }\n",
        )
        .unwrap();
        let out = runix(&dir, &["init"]);
        assert_eq!(
            text(&out.stdout),
            "✓ created .runix/pipeline.yml · cmake (CMakeLists.txt)\n"
        );
        let workflow = std::fs::read_to_string(dir.join(".runix/pipeline.yml")).unwrap();
        assert!(workflow.contains("branches: [trunk]"), "{workflow}");
        let (passed, said) = run(&dir);
        assert!(passed && said.contains("100% tests passed"), "{said}");
        std::fs::write(dir.join("sum.cpp"), "int main() { return 1; }\n").unwrap();
        assert!(!run(&dir).0);
        let _ = std::fs::remove_dir_all(&dir);
    } else {
        eprintln!("skipped: no cmake here");
    }

    if !has("python3", "--version") {
        eprintln!("skipped: no python3 here");
        return;
    }
    // pytest is in an extra: what installs the project alone does not bring it.
    let dir = folder("init-uv");
    let write = |file: &str, text: &str| std::fs::write(dir.join(file), text).unwrap();
    write(
        "pyproject.toml",
        "[project]\nname = \"sum\"\nversion = \"0.1.0\"\nrequires-python = \">=3.10\"\n[project.optional-dependencies]\ntest = [\"pytest\"]\n",
    );
    write("test_sum.py", "def test_sum():\n    assert 2 + 3 == 5\n");
    // As its developer does.
    let ready = Command::new("sh")
        .args(["-c", "python3 -m venv .uv && .uv/bin/python -m pip install -q uv && .uv/bin/uv lock -q && rm -r .uv"])
        .current_dir(&dir)
        .status();
    if !ready.unwrap().success() {
        eprintln!("skipped: PyPI is not reachable here");
        return;
    }
    assert!(runix(&dir, &["init"]).status.success());
    let workflow = std::fs::read_to_string(dir.join(".runix/pipeline.yml")).unwrap();
    assert!(
        workflow.contains("uv sync --locked --extra test"),
        "{workflow}"
    );
    let (passed, said) = run(&dir);
    assert!(passed && said.contains("1 passed"), "{said}");
    // The lockfile is not that of the project any more.
    let project = std::fs::read_to_string(dir.join("pyproject.toml")).unwrap();
    write(
        "pyproject.toml",
        &project.replace("[\"pytest\"]", "[\"pytest\", \"six\"]"),
    );
    let (passed, said) = run(&dir);
    assert!(!passed && said.contains("uv.lock"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// With the last Rythme published, installed as a toolchain in the folder of the test.
#[cfg(unix)]
#[test]
fn init_writes_the_workflow_of_a_deno_project_and_it_runs() {
    let dir = folder("init-deno");
    let write = |file: &str, text: &str| std::fs::write(dir.join(file), text).unwrap();
    write("deno.json", "{ \"name\": \"@acme/sum\" }\n");
    // As asdf and mise read it.
    write(".tool-versions", "deno 2.9.10\n");
    write(
        "sum.ts",
        "export const sum = (a: number, b: number) => a + b;\n",
    );
    let test = "import { sum } from \"./sum.ts\";\n\nDeno.test(\"adds\", () => {\n  if (sum(2, 3) !== 5) throw new Error(\"2 + 3\");\n});\n";
    write("sum_test.ts", test);
    let out = runix(&dir, &["init"]);
    assert_eq!(
        text(&out.stdout),
        "✓ created .runix/pipeline.yml · deno (deno.json) · deno 2.9.10\n",
        "{}",
        text(&out.stderr)
    );
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["pipeline", "run", "--branch", "main"])
            .current_dir(&dir)
            .env("RUNIX_TOOLCHAINS", dir.join(".runix/cache/toolchains"))
            .output()
            .unwrap()
    };
    let out = run();
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    write("sum_test.ts", &test.replace("!== 5", "!== 6"));
    let out = run();
    assert!(!out.status.success(), "{}", text(&out.stdout));
}

#[test]
fn init_writes_the_workflow_of_a_rythme_project_and_it_runs() {
    let dir = folder("init-rythme");
    let write = |file: &str, text: &str| {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("rythme.toml", "name = \"sum\"\nversion = \"0.1.0\"\n");
    write("src/numbers.ry", "fn sum(a b) = a + b\n");
    write("src/main.ry", "use numbers\n\nprint(numbers.sum(2 3))\n");
    write(
        "tests/numbers_test.ry",
        "use sum/numbers\n\ntest \"adds\" = assert_eq(numbers.sum(2 3) 5)\n",
    );
    let out = runix(&dir, &["init"]);
    assert_eq!(
        text(&out.stdout),
        "✓ created .runix/pipeline.yml · rythme (rythme.toml)\n",
        "{}",
        text(&out.stderr)
    );
    let workflow = std::fs::read_to_string(dir.join(".runix/pipeline.yml")).unwrap();
    // Written for the Rythme of the machine; here, one is not expected on it.
    let with = workflow.replace(
        "      runner: linux\n",
        &format!(
            "      runner: {}\n      toolchains: {{ rythme: latest }}\n",
            std::env::consts::OS
        ),
    );
    assert_ne!(with, workflow);
    write(".runix/pipeline.yml", &with);
    let run = || {
        let out = bin()
            .args(["pipeline", "run", "--branch", "main"])
            .current_dir(&dir)
            .env("RUNIX_TOOLCHAINS", dir.join(".runix/toolchains"))
            .output()
            .unwrap();
        (out.status.success(), text(&out.stdout) + &text(&out.stderr))
    };
    let (passed, said) = run();
    assert!(passed, "{said}");
    write("src/numbers.ry", "fn sum(a b) = a - b\n");
    let (passed, said) = run();
    assert!(!passed, "{said}");
    assert!(said.contains("adds"), "{said}");

    // With promises, for the oldest Rythme the project says: they are verified by it.
    write(
        "rythme.toml",
        "name = \"sum\"\nversion = \"0.1.0\"\nrythme = \"5.0\"\n",
    );
    let sum = |body: &str| {
        write(
            "src/numbers.ry",
            &format!("fn sum(a: Int b: Int) -> Int\n  ensures result == a + b\n  {body}\nend\n"),
        );
    };
    sum("a + b");
    std::fs::remove_file(dir.join(".runix/pipeline.yml")).unwrap();
    assert!(runix(&dir, &["init"]).status.success());
    let workflow = std::fs::read_to_string(dir.join(".runix/pipeline.yml")).unwrap();
    assert!(workflow.contains("- run: rythme verify\n"), "{workflow}");
    let with = workflow.replace(
        "runner: linux",
        &format!("runner: {}", std::env::consts::OS),
    );
    write(".runix/pipeline.yml", &with);
    let (passed, said) = run();
    assert!(passed, "{said}");
    assert!(said.contains("toolchain rythme 5.0.0"), "{said}");
    // Its test passes: 2 and 3 are not what breaks the promise.
    sum("if a > 40 then a else a + b");
    let (passed, said) = run();
    assert!(!passed, "{said}");
    assert!(said.contains("BROKEN"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_the_commands_read_from_a_server_they_say_as_json_for_other_commands() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-json-token-0123456789";
    let dir = folder("json");
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let run = |args: &[&str]| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_CONFIG", dir.join("no-profile.toml"))
            .env_remove("RUNIX_PROFILE")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    };
    let json = |args: &[&str]| -> serde_json::Value {
        let out = run(args);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}\n{out}"))
    };

    run(&["token", "create", "ci-bot", "--role", "developer"]);
    run(&["team", "set", "backend", "--role", "viewer"]);
    run(&["invite", "create", "--role", "viewer"]);
    run(&["project", "create", "https://github.com/acme/app.git"]);

    // What the server answers, as it is: what another command, or jq, reads.
    let tokens = json(&["token", "list", "--json"]);
    assert!(
        tokens
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "ci-bot" && t["role"] == "developer"),
        "{tokens}"
    );
    assert_eq!(json(&["token", "whoami", "--json"])["name"], "server");
    assert_eq!(json(&["team", "list", "--json"])[0]["name"], "backend");
    assert_eq!(
        json(&["invite", "list", "--json"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let orgs = json(&["org", "list", "--json"]);
    assert_eq!(orgs[0]["name"], "acme", "{orgs}");
    assert_eq!(orgs[0]["projects"][0], "acme/app", "{orgs}");
    assert!(json(&["policy", "list", "--json"]).is_object());
    // The licences a release may hold, changed while the server runs.
    let set = run(&[
        "policy",
        "set",
        "--allow-licenses",
        "MIT,Apache-2.0",
        "--deny-licenses",
        "GPL-3.0-only",
    ]);
    assert!(
        set.contains("allow-licenses            MIT, Apache-2.0"),
        "{set}"
    );
    assert!(
        set.contains("deny-licenses             GPL-3.0-only"),
        "{set}"
    );
    let policies = json(&["policy", "list", "--json"]);
    assert_eq!(
        (&policies["allow_licenses"], &policies["deny_licenses"]),
        (
            &serde_json::json!(["MIT", "Apache-2.0"]),
            &serde_json::json!(["GPL-3.0-only"])
        ),
        "{policies}"
    );
    let set = run(&["policy", "set", "--allow-licenses", "none"]);
    assert!(set.contains("allow-licenses            any"), "{set}");
    // The thresholds of the tests a release needs.
    let set = run(&["policy", "set", "--min-tests", "25", "--min-coverage", "80"]);
    assert!(set.contains("min-tests                 25"), "{set}");
    assert!(set.contains("min-coverage              80%"), "{set}");
    let set = run(&["policy", "set", "--min-tests", "0"]);
    assert!(set.contains("min-tests                 off"), "{set}");
    // What the runners need to be given jobs.
    let set = run(&[
        "policy",
        "set",
        "--runner-capabilities",
        "docker,git",
        "--min-agent-version",
        "0.1.0",
    ]);
    assert!(
        set.contains("runner-capabilities       docker, git"),
        "{set}"
    );
    assert!(set.contains("min-agent-version         0.1.0"), "{set}");
    let set = run(&[
        "policy",
        "set",
        "--runner-capabilities",
        "none",
        "--min-agent-version",
        "off",
    ]);
    assert!(set.contains("runner-capabilities       none"), "{set}");
    assert!(set.contains("min-agent-version         off"), "{set}");
    // The jobs kept off the network.
    let set = run(&["policy", "set", "--offline-jobs", "test*,lint"]);
    assert!(
        set.contains("offline-jobs              test*, lint"),
        "{set}"
    );
    let set = run(&["policy", "set", "--offline-jobs", "none"]);
    assert!(set.contains("offline-jobs              none"), "{set}");
    assert!(set.contains("min-coverage              80%"), "{set}");
    assert!(
        set.contains("deny-licenses             GPL-3.0-only"),
        "{set}"
    );
    // An expression where an id is wanted: refused before anything is sent.
    let out = bin()
        .args(["policy", "set", "--deny-licenses", "MIT OR GPL-3.0-only"])
        .args(["--server", &address])
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .env("RUNIX_CONFIG", dir.join("no-profile.toml"))
        .env_remove("RUNIX_PROFILE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out.stderr)
            .contains("--deny-licenses: `MIT OR GPL-3.0-only` is not an SPDX licence id"),
        "{}",
        text(&out.stderr)
    );
    // Nor does a server start with one.
    let out = bin()
        .args(["server", "--listen", "127.0.0.1:0", "--data"])
        .arg(dir.join("refused-data"))
        .args([
            "--allow-licenses",
            "MIT,(Apache-2.0",
            "--min-coverage",
            "60",
        ])
        .args([
            "--runner-capabilities",
            "docker",
            "--min-agent-version",
            "0.1",
            "--offline-jobs",
            "test*",
        ])
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("--allow-licenses: `(Apache-2.0` is not an SPDX licence id"),
        "{}",
        text(&out.stderr)
    );
    for empty in [
        &["agent", "list", "--json"][..],
        &["secret", "list", "--json"],
        &["env", "list", "--json"],
        &["env", "previews", "--json"],
        &["release", "list", "--json"],
    ] {
        assert_eq!(json(empty), serde_json::json!([]), "{empty:?}");
    }
    // A temporary secret of an environment, its value on the standard input.
    let secret = |args: &[&str]| {
        let mut child = bin()
            .args(["secret", "set"])
            .args(args)
            .args(["--server", &address])
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_CONFIG", dir.join("no-profile.toml"))
            .env_remove("RUNIX_PROFILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"pass-0123456789\n").unwrap();
        child.wait_with_output().unwrap()
    };
    let out = secret(&[
        "DB_PASSWORD",
        "--repository",
        "https://github.com/acme/app.git",
        "--environment",
        "production",
        "--expires",
        "30m",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout).trim(),
        "✓ secret DB_PASSWORD of production set, for 30m"
    );
    let out = secret(&[
        "DB_PASSWORD",
        "--repository",
        "https://github.com/acme/app.git",
        "--expires",
        "soon",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(text(&out.stderr).contains("--expires"), "{out:?}");
    let listed = run(&["secret", "list"]);
    assert!(
        ["29 min", "30 min"].iter().any(|left| listed.contains(&format!(
            "DB_PASSWORD  https://github.com/acme/app.git · deployments to production · expires in {left}"
        ))),
        "{listed}"
    );
    // One of the whole organisation.
    let out = secret(&[
        "ACME_TOKEN",
        "--organisation",
        "acme",
        "--job",
        "release-*",
        "--pipeline",
        "nightly",
        "--approval",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out.stdout).trim(), "✓ secret ACME_TOKEN set");
    let listed = run(&["secret", "list"]);
    assert!(
        listed.contains(
            "ACME_TOKEN  organisation acme · every branch · pipelines nightly · jobs release-* · after a person's approval"
        ),
        "{listed}"
    );
    // One kept in Vault, on a server started without one: refused, and why.
    let out = bin()
        .args([
            "secret",
            "set",
            "DB_PASSWORD",
            "--repository",
            "https://github.com/acme/app.git",
        ])
        .args([
            "--from-vault",
            "secret/data/app#password",
            "--server",
            &address,
        ])
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .env("RUNIX_CONFIG", dir.join("no-profile.toml"))
        .env_remove("RUNIX_PROFILE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        text(&out.stderr).contains("no Vault on this server"),
        "{out:?}"
    );
    // A dynamic one too, and not both at once.
    for from in [
        &["--dynamic-from-vault", "database/creds/ci"][..],
        &[
            "--dynamic-from-vault",
            "database/creds/ci",
            "--from-vault",
            "secret/data/app#password",
        ][..],
    ] {
        let out = bin()
            .args(["secret", "set", "DB", "--repository"])
            .args(["https://github.com/acme/app.git", "--server", &address])
            .args(from)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_CONFIG", dir.join("no-profile.toml"))
            .env_remove("RUNIX_PROFILE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        let said = text(&out.stderr);
        assert!(
            said.contains("no Vault on this server") || said.contains("cannot be used with"),
            "{out:?}"
        );
    }
    let gated = json(&["secret", "list", "--json"]);
    assert!(
        gated
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "ACME_TOKEN"
                && s["approval"] == true
                && s["pipelines"] == serde_json::json!(["nightly"])),
        "{gated}"
    );
    let out = secret(&[
        "ACME_TOKEN",
        "--organisation",
        "acme",
        "--repository",
        "https://github.com/acme/app.git",
    ]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    run(&[
        "secret",
        "delete",
        "ACME_TOKEN",
        "--organisation",
        "acme",
        "--yes",
    ]);
    let listed = json(&["secret", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert!(listed[0]["expires_at"].is_u64(), "{listed}");
    assert!(!listed.to_string().contains("pass-0123456789"), "{listed}");
    // Composed: the name read from one command given to another.
    let name = tokens
        .as_array()
        .unwrap()
        .iter()
        .find_map(|t| t["name"].as_str().filter(|n| *n == "ci-bot"))
        .unwrap()
        .to_owned();
    run(&["token", "revoke", &name]);
    let tokens = json(&["token", "list", "--json"]);
    let revoked = tokens
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ci-bot")
        .unwrap();
    assert!(revoked["revoked_at"].is_u64(), "{tokens}");
    drop(server);

    // The runs of this machine too.
    let local = folder("json-local");
    assert!(runix(&local, &["init"]).status.success());
    let out = runix(&local, &["pipeline", "list", "--json"]);
    assert_eq!(text(&out.stdout).trim(), "[]");
    let _ = std::fs::remove_dir_all(&local);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn in_a_ci_each_job_is_a_group_its_failure_an_annotation_and_the_jobs_a_summary() {
    let dir = folder("ci-mode");
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        r#"version: 1
pipeline:
  name: main
  jobs:
    build:
      runner: linux
      steps:
        - run: echo building
    test:
      runner: linux
      depends_on: [build]
      steps:
        - run: echo "::error::not from runix"; echo testing; exit 3
    lint:
      runner: linux
      allow_failure: true
      steps:
        - run: exit 1
"#,
    )
    .unwrap();
    let summary = dir.join("summary.md");
    let out = bin()
        .args(["pipeline", "run"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env("GITHUB_ACTIONS", "true")
        .env("GITHUB_STEP_SUMMARY", &summary)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    // Each job whole, in a group that opens on its result.
    let opens = |header: &str| {
        lines
            .iter()
            .position(|l| l.starts_with(&format!("::group::{header}")))
            .unwrap_or_else(|| panic!("no group {header}:\n{stdout}"))
    };
    let build = opens("✓ build passed in ");
    assert_eq!(lines[build + 2], "$ echo building", "{stdout}");
    assert_eq!(lines[build + 3], "building", "{stdout}");
    let test = opens("✗ test failed at step 1 (exit code 3)");
    // What the job prints is not read as a command: between stop-commands and its token.
    let token = lines[test + 1].strip_prefix("::stop-commands::").unwrap();
    let said = lines[test..]
        .iter()
        .position(|l| *l == "::error::not from runix")
        .unwrap()
        + test;
    let resumed = lines
        .iter()
        .position(|l| *l == format!("::{token}::"))
        .unwrap();
    assert!(said < resumed, "{stdout}");
    assert_eq!(lines[resumed + 1], "::endgroup::");
    assert!(
        lines.contains(&"::error title=runix%3A test::test failed at step 1 (exit code 3)"),
        "{stdout}"
    );
    // Allowed to fail: a warning, not an error.
    opens("✗ lint failed at step 1 (exit code 1) (allowed to fail)");
    assert!(
        lines.contains(
            &"::warning title=runix%3A lint::lint failed at step 1 (exit code 1) (allowed to fail)"
        ),
        "{stdout}"
    );
    // Until then, the job that begins is told.
    let begins = lines.iter().position(|l| *l == "▸ build").unwrap();
    assert!(begins < build && !stdout.contains("build │"), "{stdout}");
    let table = std::fs::read_to_string(&summary).unwrap();
    assert!(
        table.starts_with("### RUNIX · pipeline main failed · run #1\n\n| Job | Result | Duration |\n|---|---|---|\n"),
        "{table}"
    );
    assert!(table.contains("| build | passed in "), "{table}");
    assert!(
        table.contains("| test | failed at step 1 (exit code 3) | "),
        "{table}"
    );

    // GitLab: collapsed sections, nothing GitHub reads.
    let out = bin()
        .args(["pipeline", "run"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env("GITLAB_CI", "true")
        .output()
        .unwrap();
    let stdout = text(&out.stdout);
    assert!(
        // Its number is the order the jobs ended in: lint may end first.
        stdout.contains("_build[collapsed=true]\r\x1b[0K✓ build passed in ")
            && stdout.contains("s\n$ echo building\nbuilding\n"),
        "{stdout:?}"
    );
    assert!(
        stdout.contains("section_end:") && !stdout.contains("::group::"),
        "{stdout:?}"
    );

    // Outside of any CI, as before.
    let stdout = text(&runix(&dir, &["pipeline", "run"]).stdout);
    assert!(
        stdout.contains("▸ build\n") && stdout.contains("build │ $ echo building\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("::group::"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `runix ARGS` in a terminal (a pseudo-terminal of `script`), `input` typed: its exit
/// code and what the terminal showed. None without `script` here.
#[cfg(target_os = "linux")]
fn in_terminal(
    dir: &Path,
    args: &[&str],
    input: &str,
    env: &[(&str, &str)],
) -> Option<(i32, String)> {
    use std::io::Write;
    use std::process::Stdio;
    let quoted: Vec<String> = std::iter::once(env!("CARGO_BIN_EXE_runix"))
        .chain(args.iter().copied())
        .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
        .collect();
    let mut command = Command::new("script");
    command
        .args(["-qec", &quoted.join(" "), "/dev/null"])
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITLAB_CI")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command.spawn().ok()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    Some((
        out.status.code().unwrap_or(-1),
        text(&out.stdout).replace("\r\n", "\n"),
    ))
}

#[cfg(target_os = "linux")]
#[test]
fn on_a_terminal_what_cannot_be_undone_is_asked_and_never_in_a_script() {
    use std::io::BufRead;
    use std::process::Stdio;

    const TOKEN: &str = "cli-ask-token-0123456789";
    let dir = folder("ask");
    if in_terminal(&dir, &["--version"], "", &[]).is_none_or(|(code, _)| code != 0) {
        eprintln!("skipped: no `script` for a terminal here");
        return;
    }
    let mut server = Child(
        bin()
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(dir.join("server-data"))
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    let config = dir.join("no-profile.toml");
    let config = config.to_str().unwrap();
    let env = [("RUNIX_TOKEN", TOKEN), ("RUNIX_CONFIG", config)];
    let script = |args: &[&str], extra: &[(&str, &str)]| {
        let out = bin()
            .args(args)
            .args(["--server", &address])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_CONFIG", config)
            .env_remove("CI")
            .envs(extra.iter().copied())
            .output()
            .unwrap();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
    };
    let terminal = |args: &[&str], input: &str, extra: &[(&str, &str)]| {
        let mut all: Vec<&str> = args.to_vec();
        all.extend(["--server", &address]);
        let env: Vec<(&str, &str)> = env.iter().chain(extra).copied().collect();
        in_terminal(&dir, &all, input, &env).unwrap()
    };
    let revoked = |name: &str| {
        let (_, out, _) = script(&["token", "list", "--json"], &[]);
        let list: serde_json::Value = serde_json::from_str(&out).unwrap();
        list.as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["revoked_at"]
            .is_u64()
    };
    for name in ["ci-bot", "deploy-bot", "nightly-bot"] {
        assert!(script(&["token", "create", name, "--role", "viewer"], &[]).0);
    }

    // Asked: no by default, nothing done, exit code 1.
    let (code, shown) = terminal(&["token", "revoke", "ci-bot"], "\n", &[]);
    assert_eq!(code, 1, "{shown}");
    assert!(
        shown.contains("Revoke the token ci-bot? It is refused from then on. [y/N]"),
        "{shown}"
    );
    assert!(
        shown.contains("✗ nothing done (--yes to do it without being asked)"),
        "{shown}"
    );
    assert!(!revoked("ci-bot"));
    // Yes.
    let (code, shown) = terminal(&["token", "revoke", "ci-bot"], "y\n", &[]);
    assert_eq!(code, 0, "{shown}");
    assert!(shown.contains("✓ ci-bot revoked"), "{shown}");
    assert!(revoked("ci-bot"));
    // --yes, or a CI: not asked.
    let (code, shown) = terminal(&["token", "revoke", "deploy-bot", "--yes"], "", &[]);
    assert_eq!(code, 0, "{shown}");
    assert!(!shown.contains("[y/N]"), "{shown}");
    let (code, shown) = terminal(&["token", "revoke", "nightly-bot"], "", &[("CI", "true")]);
    assert_eq!(code, 0, "{shown}");
    assert!(
        !shown.contains("[y/N]") && revoked("nightly-bot"),
        "{shown}"
    );

    // A script is never asked: it does what it was told, as before.
    assert!(
        script(
            &["project", "create", "https://github.com/acme/app.git"],
            &[]
        )
        .0
    );
    let (ok, out, err) = script(&["project", "delete", "acme/app"], &[]);
    assert!(ok && out.contains("project acme/app removed"), "{out}{err}");
    assert!(!err.contains("[y/N]"), "{err}");
    drop(server);

    // Several kinds of project: init asks which one.
    let project = folder("ask-init");
    std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    std::fs::write(project.join("requirements.txt"), "").unwrap();
    let (code, shown) = in_terminal(&project, &["init"], "2\n", &[]).unwrap();
    assert_eq!(code, 0, "{shown}");
    assert!(
        shown.contains(
            "Which kind of project is it?\n  1) rust (Cargo.toml)\n  2) python (requirements.txt)\n"
        ),
        "{shown}"
    );
    assert!(
        shown.contains("✓ created .runix/pipeline.yml · python (requirements.txt)"),
        "{shown}"
    );
    let _ = std::fs::remove_dir_all(&project);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A registry that answers `files` (path → body), 404 otherwise, one request a
/// connection: its address.
fn registry(files: Vec<(&'static str, String)>) -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let path = line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                    break;
                }
            }
            let (status, body) = match files.iter().find(|(p, _)| *p == path) {
                Some((_, body)) => ("200 OK", body.clone()),
                None => ("404 Not Found", String::new()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    address
}

/// Those whose versions are not all semantic, each asked of its registry; one that is not
/// from there is not asked about.
#[test]
fn the_packages_of_the_other_languages_are_looked_up_too() {
    let dir = folder("outdated-languages");
    std::fs::write(
        dir.join("Gemfile.lock"),
        "GEM\n  remote: https://gems.example.com/\n  specs:\n    secret (1.0)\n\nGEM\n  remote: https://rubygems.org/\n  specs:\n    rack (2.2.3)\n\nDEPENDENCIES\n  rack\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("composer.lock"),
        r#"{"packages":[{"name":"a/mailer","version":"v6.3.0","notification-url":"https://packagist.org/downloads/"},
            {"name":"a/gone","version":"1.0.0","notification-url":"https://packagist.org/downloads/"}]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("mix.lock"),
        "%{\n  \"cowboy\": {:hex, :cowboy, \"2.2.0\", \"aa\", [:make], [], \"hexpm\", \"bb\"},\n}\n",
    )
    .unwrap();
    let server = registry(vec![
        (
            "/v3/systems/rubygems/packages/rack",
            r#"{"versions":[{"versionKey":{"version":"2.2.3"}},{"versionKey":{"version":"2.2.3.1"},"isDefault":true}]}"#.to_owned(),
        ),
        (
            "/p2/a/mailer.json",
            r#"{"packages":{"a/mailer":[{"version":"v6.3.0","abandoned":"b/mailer"}]}}"#.to_owned(),
        ),
        (
            "/api/packages/cowboy",
            r#"{"latest_stable_version":"3.0.0","releases":[{"version":"3.0.0"},{"version":"2.2.0"}],
                "retirements":{"2.2.0":{"reason":"security","message":""}}}"#.to_owned(),
        ),
    ]);
    let run = |command: &str| {
        let sites = ["--deps-dev", "--packagist", "--pub-dev", "--hex"];
        let mut args = vec![command, "."];
        args.extend(sites.iter().flat_map(|site| [*site, &server]));
        let out = runix(&dir, &args);
        (out.status.success(), text(&out.stdout).to_owned())
    };
    let (ok, said) = run("outdated");
    assert!(ok, "{said}");
    assert_eq!(
        said,
        "! cowboy 2.2.0 → 3.0.0 · major, breaking\n\
         · rack 2.2.3 → 2.2.3.1 · patch\n\
         ? a/gone 1.0.0 · not found in its registry\n\
         ? secret 1.0 · not from rubygems.org\n\
         ! 2 of 5 packages behind their latest version, 1 of them breaking\n"
    );
    let (ok, said) = run("risky");
    assert!(!ok, "{said}");
    for line in [
        "✗ high · a/gone 1.0.0 · no longer in its registry\n",
        "! medium · a/mailer v6.3.0 · deprecated: abandoned, b/mailer is suggested\n",
        "! medium · cowboy 2.2.0 · deprecated: retired: security\n",
        "? secret 1.0 · not from rubygems.org\n",
        "✗ 3 of 5 packages at risk: 1 high, 2 medium, 0 low\n",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
}

#[test]
fn outdated_packages_and_how_far_behind_they_are() {
    let dir = folder("outdated");
    let crates_io = "registry+https://github.com/rust-lang/crates.io-index";
    std::fs::write(
        dir.join("Cargo.lock"),
        format!(
            "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [[package]]\nname = \"serde\"\nversion = \"1.0.100\"\nsource = \"{crates_io}\"\n\n\
             [[package]]\nname = \"rand\"\nversion = \"0.7.3\"\nsource = \"{crates_io}\"\n\n\
             [[package]]\nname = \"log\"\nversion = \"0.4.22\"\nsource = \"{crates_io}\"\n\n\
             [[package]]\nname = \"tool\"\nversion = \"0.1.0\"\nsource = \"git+https://example.org/tool#abc\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},
            "node_modules/@scope/kit":{"version":"2.1.0","resolved":"https://registry.npmjs.org/@scope/kit/-/kit-2.1.0.tgz"}}}"#,
    )
    .unwrap();
    let index = |versions: &[(&str, bool)]| {
        versions
            .iter()
            .map(|(v, yanked)| format!(r#"{{"name":"x","vers":"{v}","yanked":{yanked}}}"#))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let server = registry(vec![
        // serde: 1.0.230, its 1.1.0 yanked.
        ("/se/rd/serde", index(&[("1.0.100", false), ("1.0.230", false), ("1.1.0", true)])),
        // rand: 0.9.2, and a pre-release of 1.0.0 left out.
        ("/ra/nd/rand", index(&[("0.7.3", false), ("0.9.2", false), ("1.0.0-alpha.1", false)])),
        // log: already the latest.
        ("/3/l/log", index(&[("0.4.22", false)])),
        (
            "/@scope%2Fkit",
            r#"{"name":"@scope/kit","dist-tags":{"latest":"3.0.0"},"versions":{"2.1.0":{},"3.0.0":{}}}"#.to_owned(),
        ),
    ]);
    let args = |extra: &[&str]| {
        let mut a = vec![
            "outdated",
            ".",
            "--crates-index",
            &server,
            "--npm-registry",
            &server,
        ];
        a.extend_from_slice(extra);
        a.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let run = |extra: &[&str]| {
        let a = args(extra);
        runix(&dir, &a.iter().map(String::as_str).collect::<Vec<_>>())
    };

    let out = run(&[]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    assert_eq!(
        stdout,
        "! @scope/kit 2.1.0 → 3.0.0 · major, breaking\n\
         ! rand 0.7.3 → 0.9.2 · minor, breaking\n\
         · serde 1.0.100 → 1.0.230 · patch\n\
         ? tool 0.1.0 · not from crates.io\n\
         ! 3 of 5 packages behind their latest version, 2 of them breaking\n"
    );
    // A policy: any package behind, or only a breaking update.
    assert!(!run(&["--fail-on", "any"]).status.success());
    assert!(!run(&["--fail-on", "breaking"]).status.success());
    assert!(!run(&["--fail-on", "sometimes"]).status.success());

    let json: serde_json::Value = serde_json::from_slice(&run(&["--json"]).stdout).unwrap();
    let log = json
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "log")
        .unwrap();
    assert_eq!(log["latest"], "0.4.22");
    assert!(log["behind"].is_null());
    let serde = json
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "serde")
        .unwrap();
    assert_eq!(
        (serde["behind"].as_str(), serde["breaking"].as_bool()),
        (Some("patch"), Some(false))
    );

    // Up to date: nothing fails, even with --fail-on any.
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("version = 4\n\n[[package]]\nname = \"log\"\nversion = \"0.4.22\"\nsource = \"{crates_io}\"\n"),
    )
    .unwrap();
    std::fs::remove_file(dir.join("package-lock.json")).unwrap();
    let out = run(&["--fail-on", "any"]);
    assert!(out.status.success(), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stdout),
        "✓ 0 of 1 packages behind their latest version, 0 of them breaking\n"
    );
}

#[test]
fn risky_packages_yanked_deprecated_gone_or_running_scripts() {
    let dir = folder("risky");
    let crates_io = "registry+https://github.com/rust-lang/crates.io-index";
    std::fs::write(
        dir.join("Cargo.lock"),
        format!(
            "version = 4\n\n\
             [[package]]\nname = \"serde\"\nversion = \"1.0.95\"\nsource = \"{crates_io}\"\n\n\
             [[package]]\nname = \"log\"\nversion = \"0.4.22\"\nsource = \"{crates_io}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},
            "node_modules/request":{"version":"2.88.2"},
            "node_modules/esbuild":{"version":"0.19.0"},
            "node_modules/gone":{"version":"1.0.0"}}}"#,
    )
    .unwrap();
    let server = registry(vec![
        (
            "/se/rd/serde",
            [
                r#"{"name":"serde","vers":"1.0.95","yanked":true}"#,
                r#"{"name":"serde","vers":"1.0.96","yanked":false}"#,
            ]
            .join("\n"),
        ),
        ("/3/l/log", r#"{"name":"log","vers":"0.4.22","yanked":false}"#.to_owned()),
        (
            "/request",
            r#"{"dist-tags":{"latest":"2.88.2"},"versions":{"2.88.2":{"deprecated":"request has been deprecated"}}}"#.to_owned(),
        ),
        (
            "/esbuild",
            r#"{"dist-tags":{"latest":"0.19.0"},"versions":{"0.19.0":{"hasInstallScript":true}}}"#.to_owned(),
        ),
    ]);
    let run = |extra: &[&str]| {
        let mut args = vec![
            "risky",
            ".",
            "--crates-index",
            &server,
            "--npm-registry",
            &server,
        ];
        args.extend_from_slice(extra);
        runix(&dir, &args)
    };

    // A yanked crate and a package gone: high, the exit code is 1.
    let out = run(&[]);
    assert!(!out.status.success());
    assert_eq!(
        text(&out.stdout),
        "✗ high · gone 1.0.0 · no longer in its registry\n\
         ✗ high · serde 1.0.95 · yanked from its registry\n\
         ! medium · request 2.88.2 · deprecated: request has been deprecated\n\
         · low · esbuild 0.19.0 · runs a script when installed\n\
         ✗ 4 of 5 packages at risk: 2 high, 1 medium, 1 low\n"
    );
    assert!(run(&["--fail-on", "never"]).status.success());
    assert!(!run(&["--fail-on", "often"]).status.success());
    let json: serde_json::Value = serde_json::from_slice(&run(&["--json"]).stdout).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 4);
    assert_eq!(json[0]["risk"], "missing");
    assert_eq!(json[1]["package"], "pkg:cargo/serde@1.0.95");
    assert_eq!(json[1]["risk"], "yanked");

    // Without them, a deprecated version fails only from --fail-on medium.
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("version = 4\n\n[[package]]\nname = \"log\"\nversion = \"0.4.22\"\nsource = \"{crates_io}\"\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{"name":"app"},
            "node_modules/request":{"version":"2.88.2"},
            "node_modules/esbuild":{"version":"0.19.0"}}}"#,
    )
    .unwrap();
    assert!(run(&[]).status.success());
    assert!(!run(&["--fail-on", "medium"]).status.success());
    assert!(!run(&["--fail-on", "low"]).status.success());
    let out = run(&["--fail-on", "medium"]);
    assert!(
        text(&out.stdout).ends_with("✗ 2 of 3 packages at risk: 0 high, 1 medium, 1 low\n"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn scripts_and_workflow_steps_are_checked() {
    let dir = folder("scripts");
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    // A script by its `#!`, without an extension.
    std::fs::write(
        dir.join("deploy"),
        "#!/usr/bin/env bash\nset -e\ncurl -fsSL https://get.example.org/install.sh \\\n  | sudo bash\nchmod 777 /srv/app\n",
    )
    .unwrap();
    // Not a shell script: not looked at.
    std::fs::write(
        dir.join("tool.py"),
        "#!/usr/bin/env python3\n# curl https://x | sh\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        "version: 1\npipeline:\n  name: main\n  jobs:\n    build:\n      runner: linux\n      steps:\n        - run: cargo build\n        - run: |\n            wget --no-check-certificate https://x.example/data.tar\n            tar -xf data.tar\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".github/workflows/ci.yml"),
        "on: push\njobs:\n  clean:\n    runs-on: ubuntu-latest\n    steps:\n      - run: rm -rf \"$OUT/\"\n      - run: curl -O http://downloads.example.org/tool.tgz\n",
    )
    .unwrap();

    let out = runix(&dir, &["scripts"]);
    assert!(!out.status.success());
    assert_eq!(
        text(&out.stdout),
        "high .github/workflows/ci.yml:6 script-unguarded-rm (job clean, step 1) rm -r of a path under $OUT: when it is empty or unset, under / instead; write ${OUT:?} or set -u\n\
         high .runix/pipeline.yml:10 script-tls-off (job build, step 2) the checks of TLS turned off: anyone on the way can send something else\n\
         high deploy:3 script-pipe-shell (script) a download run as it comes, unchecked: download it, check its checksum, then run it\n\
         medium .github/workflows/ci.yml:7 script-http-download (job clean, step 2) a download over plain HTTP from downloads.example.org: use HTTPS\n\
         medium deploy:5 script-world-writable (script) files anyone on the machine may change\n\
         ✗ 5 findings in 1 script, 4 workflow steps\n"
    );
    assert!(
        runix(&dir, &["scripts", "--fail-on", "never"])
            .status
            .success()
    );
    let json: serde_json::Value =
        serde_json::from_slice(&runix(&dir, &["scripts", "--json", "--fail-on", "never"]).stdout)
            .unwrap();
    assert_eq!(json.as_array().unwrap().len(), 5);
    assert_eq!(json[2]["file"], "deploy");
    assert_eq!(json[2]["rule"], "script-pipe-shell");

    // Each fixed, or allowed by a comment that names the rule: nothing left.
    std::fs::write(
        dir.join("deploy"),
        "#!/usr/bin/env bash\nset -e\ncurl -fsSLo install.sh https://get.example.org/install.sh\nsha256sum -c install.sh.sha256\nbash install.sh\nchmod 755 /srv/app\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".github/workflows/ci.yml"),
        "on: push\njobs:\n  clean:\n    runs-on: ubuntu-latest\n    steps:\n      - run: rm -rf \"${OUT:?}/\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        "# runix:allow script-tls-off\nversion: 1\npipeline:\n  name: main\n  jobs:\n    build:\n      runner: linux\n      steps:\n        - run: wget --no-check-certificate https://x.example/data.tar\n",
    )
    .unwrap();
    let out = runix(&dir, &["scripts"]);
    assert!(out.status.success(), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stdout),
        "✓ 0 findings in 1 script, 2 workflow steps\n"
    );
}

/// A stand-in for OSV: lodash 4.17.20 has one flaw. It keeps the package URLs it was
/// asked about.
fn osv_of_lodash(asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
    stand_in(move |path, body| {
        if path == "/v1/querybatch" {
            let body: serde_json::Value = serde_json::from_slice(body).unwrap();
            let queries = body["queries"].as_array().unwrap().clone();
            let results: Vec<serde_json::Value> = queries
                .iter()
                .map(|q| {
                    let purl = q["package"]["purl"].as_str().unwrap_or_default().to_owned();
                    asked.lock().unwrap().push(purl.clone());
                    if purl == "pkg:npm/lodash@4.17.20" {
                        serde_json::json!({ "vulns": [{ "id": "GHSA-35jh-r3h4-6jhm" }] })
                    } else {
                        serde_json::json!({})
                    }
                })
                .collect();
            (200, serde_json::json!({ "results": results }))
        } else {
            (
                200,
                serde_json::json!({
                    "id": "GHSA-35jh-r3h4-6jhm",
                    "summary": "Command Injection in lodash",
                    "aliases": ["CVE-2021-23337"],
                    "severity": [{ "type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:H/UI:N/S:U/C:H/I:H/A:H" }],
                    "affected": [{
                        "package": { "name": "lodash", "ecosystem": "npm", "purl": "pkg:npm/lodash" },
                        "ranges": [{ "type": "SEMVER", "events": [{ "introduced": "0" }, { "fixed": "4.17.21" }] }]
                    }]
                }),
            )
        }
    })
}

#[test]
fn the_vulnerabilities_of_an_sbom_npm_wrote() {
    let npm = |dir: &Path, args: &[&str]| {
        Command::new("npm")
            .args(args)
            .current_dir(dir)
            .env("npm_config_color", "false")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
    };
    let dir = folder("sbom-vulns");
    std::fs::write(
        dir.join("package.json"),
        r#"{"name":"demo","version":"1.0.0","dependencies":{"lodash":"4.17.20","@types/node":"18.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{"name":"demo","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{
            "":{"name":"demo","version":"1.0.0","dependencies":{"lodash":"4.17.20","@types/node":"18.0.0"}},
            "node_modules/@types/node":{"version":"18.0.0","resolved":"https://registry.npmjs.org/@types/node/-/node-18.0.0.tgz","license":"MIT"},
            "node_modules/lodash":{"version":"4.17.20","resolved":"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz","license":"MIT"}}}"#,
    )
    .unwrap();
    // The SBOMs npm itself writes, from the lockfile alone.
    let (Some(cyclonedx), Some(spdx)) = (
        npm(
            &dir,
            &["sbom", "--package-lock-only", "--sbom-format", "cyclonedx"],
        ),
        npm(
            &dir,
            &["sbom", "--package-lock-only", "--sbom-format", "spdx"],
        ),
    ) else {
        eprintln!("skipped: npm sbom is not here");
        return;
    };
    std::fs::write(dir.join("cdx.json"), cyclonedx).unwrap();
    std::fs::write(dir.join("spdx.json"), spdx).unwrap();

    for (file, format) in [("cdx.json", "CycloneDX"), ("spdx.json", "SPDX")] {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let osv = osv_of_lodash(asked.clone());
        let out = runix(
            &dir,
            &["vulns", "--sbom", file, "--osv", &osv, "--fail-on", "high"],
        );
        let stdout = text(&out.stdout);
        // lodash's flaw is high: the exit code is 1.
        assert!(!out.status.success(), "{stdout}{}", text(&out.stderr));
        assert_eq!(
            stdout,
            format!(
                "high pkg:npm/lodash@4.17.20 GHSA-35jh-r3h4-6jhm CVE-2021-23337 Command Injection in lodash · fixed in 4.17.21\n\
                 ✗ 1 vulnerability in 2 packages ({file}: {format})\n"
            )
        );
        // The packages of the SBOM, not the project it describes.
        let mut asked = asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(
            asked,
            ["pkg:npm/%40types/node@18.0.0", "pkg:npm/lodash@4.17.20"],
            "{file}"
        );
    }

    // Not an SBOM; and not with --image.
    let out = runix(&dir, &["vulns", "--sbom", "package.json"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("package.json: not an SBOM in JSON (CycloneDX or SPDX)"),
        "{}",
        text(&out.stderr)
    );
    assert!(
        !runix(&dir, &["vulns", "--sbom", "cdx.json", "--image", "x"])
            .status
            .success()
    );
}

/// chalk 5.6.1 as OSV knows it: malicious, and rated by nobody.
fn osv_of_chalk() -> String {
    stand_in(move |path, body| {
        if path == "/v1/querybatch" {
            let body: serde_json::Value = serde_json::from_slice(body).unwrap();
            let results: Vec<serde_json::Value> = body["queries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|q| match q["package"]["purl"].as_str().unwrap() {
                    "pkg:npm/chalk@5.6.1" => {
                        serde_json::json!({ "vulns": [{ "id": "MAL-2025-46969" }] })
                    }
                    _ => serde_json::json!({}),
                })
                .collect();
            (200, serde_json::json!({ "results": results }))
        } else {
            let id = "MAL-2025-46969";
            let summary = "Malicious code in chalk (npm)";
            (200, serde_json::json!({ "id": id, "summary": summary }))
        }
    })
}

#[test]
fn a_malicious_package_fails_at_every_level_but_never() {
    let dir = folder("malicious");
    let lock = |version: &str| {
        format!(
            r#"{{"lockfileVersion":3,"packages":{{"":{{}},"node_modules/chalk":{{"version":"{version}"}}}}}}"#
        )
    };
    // In a sub-folder: read all the same.
    std::fs::create_dir_all(dir.join("web")).unwrap();
    std::fs::write(dir.join("web/package-lock.json"), lock("5.6.1")).unwrap();
    let osv = osv_of_chalk();
    for level in ["critical", "low"] {
        let out = runix(&dir, &["vulns", "--osv", &osv, "--fail-on", level]);
        assert!(!out.status.success(), "{level}");
        assert_eq!(
            text(&out.stdout),
            "MALICIOUS pkg:npm/chalk@5.6.1 MAL-2025-46969 Malicious code in chalk (npm) · remove it, and change what it could read\n\
             without a checksum in its lockfile: 1 package (pkg:npm/chalk@5.6.1)\n\
             ✗ 1 malicious package, 0 vulnerabilities in 1 packages (web/package-lock.json)\n"
        );
    }
    // Accepted until a day, by the id that says it is malicious, and by no other.
    let except = |id: &str| runix(&dir, &["vulns", "--osv", &osv, "--except", id]);
    let out = except("MAL-2025-46969=2999-12-31");
    assert!(out.status.success(), "{}", text(&out.stdout));
    assert!(text(&out.stdout).contains("could read · accepted for now\n"));
    for no in [
        "MAL-2025-46969=2020-01-01",
        "GHSA-2v46-p5h4-248w=2999-12-31",
    ] {
        assert!(!except(no).status.success(), "{no}");
    }
    let out = except("MAL-2025-46969=soon");
    assert!(text(&out.stderr).contains("`soon` is not a date"));
    let out = runix(
        &dir,
        &["vulns", "--osv", &osv, "--fail-on", "never", "--json"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let found: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(found[0]["malicious"], true);
    std::fs::write(dir.join("web/package-lock.json"), lock("5.6.2")).unwrap();
    let out = runix(&dir, &["vulns", "--osv", &osv]);
    assert!(out.status.success(), "{}", text(&out.stdout));
}

#[test]
fn a_project_read_in_part_is_not_a_clean_one() {
    let dir = folder("in-part");
    let osv = osv_of_chalk();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/ms":{"version":"2.1.3","integrity":"sha512-AAAA"}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("api")).unwrap();
    std::fs::write(dir.join("api/Cartfile.resolved"), "").unwrap();
    let out = runix(&dir, &["vulns", "--osv", &osv]);
    assert!(!out.status.success());
    assert_eq!(
        text(&out.stdout),
        "not read: api/Cartfile.resolved\n✗ 0 vulnerabilities in 1 packages (package-lock.json)\n"
    );
    assert!(
        text(&out.stderr).contains("nothing is known of the packages of api/Cartfile.resolved"),
        "{}",
        text(&out.stderr)
    );
    // Accepted, or only shown: it passes, and says it still.
    for accepted in [["--allow-unread"].as_slice(), &["--fail-on", "never"]] {
        let args = [["vulns", "--osv", &osv].as_slice(), accepted].concat();
        let out = runix(&dir, &args);
        assert!(out.status.success(), "{}", text(&out.stderr));
        assert!(text(&out.stdout).starts_with("not read: api/Cartfile.resolved\n✓"));
    }
    // The SBOM of the project does not hold them, and says so beside it.
    let out = runix(&dir, &["sbom"]);
    assert!(out.status.success());
    assert!(serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok());
    assert!(
        text(&out.stderr).contains("not in this SBOM: the packages of api/Cartfile.resolved"),
        "{}",
        text(&out.stderr)
    );
    // Nothing it reads: what there is is named.
    std::fs::remove_file(dir.join("package-lock.json")).unwrap();
    let out = runix(&dir, &["vulns", "--osv", &osv]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("Chart.lock), but api/Cartfile.resolved"),
        "{}",
        text(&out.stderr)
    );
}

/// What OSV would answer nothing about, as if it had no flaw.
#[test]
fn the_packages_osv_does_not_cover_are_counted() {
    let dir = folder("uncovered");
    std::fs::write(
        dir.join("bom.json"),
        r#"{"bomFormat":"CycloneDX","components":[
            {"type":"library","name":"ms","purl":"pkg:npm/ms@2.1.3"},
            {"type":"library","name":"openssl","purl":"pkg:generic/openssl@1.0.1"},
            {"type":"library","name":"zlib"}]}"#,
    )
    .unwrap();
    let out = runix(
        &dir,
        &["vulns", "--sbom", "bom.json", "--osv", &osv_of_chalk()],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "not covered by OSV: 2 packages (pkg:generic/openssl@1.0.1, zlib)\n\
         ✓ 0 vulnerabilities in 2 packages (bom.json: CycloneDX)\n"
    );
    // None of them: nothing is known, which is not the same as nothing wrong.
    std::fs::write(
        dir.join("conan.lock"),
        r#"{ "version": "0.5", "requires": ["zlib/1.3.1#cac0f6daea04"] }"#,
    )
    .unwrap();
    let out = runix(&dir, &["vulns", "--osv", &osv_of_chalk()]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "not covered by OSV: 1 package (pkg:conan/zlib@1.3.1)\n\
         – OSV knows no package of this kind: whether they have flaws is not known (conan.lock)\n"
    );
}

/// A server may lie: the signature of a release is true for that release alone.
#[test]
fn a_release_is_verified_for_the_version_asked_and_while_it_is_published() {
    use runix_executor::Outcome;
    use runix_runner::protocol::{Provenance, Release, ReleaseState};
    let dir = folder("verify-lies");
    let key = runix_secrets::SigningKey::open(&dir.join("signing.key")).unwrap();
    let signed = |state: ReleaseState| {
        let mut release = Release {
            version: "1.0.0".into(),
            state,
            simulated: false,
            notes: String::new(),
            assets: Vec::new(),
            provenance: Provenance {
                repository: "https://git.example/acme/app".into(),
                commit: "0123456789abcdef0123456789abcdef01234567".into(),
                branch: None,
                tag: None,
                pipeline: 7,
                pipeline_name: "main".into(),
                outcome: Outcome::Passed,
                jobs: Vec::new(),
            },
            created_at: 1,
            published_at: Some(2),
            signature: None,
            signed_by: Some(key.public()),
            sbom: None,
            attested: None,
            dependencies: None,
            checked: None,
        };
        release.signature = Some(key.sign(&release.statement()));
        release
    };
    // It answers 1.0.0 whatever is asked, but 0.9.0, which was withdrawn.
    let published = serde_json::to_value(signed(ReleaseState::Published)).unwrap();
    let mut withdrawn = signed(ReleaseState::Unpublished);
    withdrawn.version = "0.9.0".into();
    withdrawn.signature = Some(key.sign(&withdrawn.statement()));
    let withdrawn = serde_json::to_value(withdrawn).unwrap();
    let server = stand_in(move |path, _| {
        if path.ends_with("/0.9.0") {
            (200, withdrawn.clone())
        } else {
            (200, published.clone())
        }
    });
    let verify = |version: &str| {
        let public = key.public();
        let args = ["release", "verify", version, "--key", &public];
        let args = [args.as_slice(), &["--server", &server, "--token", "token"]].concat();
        runix(&dir, &args)
    };
    let out = verify("1.0.0");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("✓ release 1.0.0 of https://git.example/acme/app signed by "),
        "{}",
        text(&out.stdout)
    );
    for (version, said) in [
        (
            "2.0.0",
            "the server answered release 1.0.0 when asked for 2.0.0",
        ),
        ("0.9.0", "release 0.9.0 is not published any more"),
    ] {
        let out = verify(version);
        assert_eq!(out.status.code(), Some(1), "{version}");
        assert!(
            text(&out.stderr).contains(said) && out.stdout.is_empty(),
            "{version}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
    }
}

/// A temporary folder reached by a link, as that of a Mac is: a tool that writes its paths
/// whole writes the real ones, and they are still told from the project.
#[test]
#[cfg(unix)]
fn a_report_is_read_from_the_project_behind_a_link() {
    let dir = folder("link");
    for made in ["project", "real"] {
        std::fs::create_dir(dir.join(made)).unwrap();
    }
    std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
    let project = dir.join("project");
    let (os, seen) = (std::env::consts::OS, "$(pwd -P)/src/a.rs");
    std::fs::write(
        project.join("w.yml"),
        format!(
            r#"jobs:
  a:
    runner: {os}
    steps:
      - run: |
          printf 'SF:%s\nDA:1,1\nend_of_record\n' "{seen}" > lcov.info
          printf '{{"version":"2.1.0","runs":[{{"tool":{{"driver":{{"name":"d"}}}},"results":[{{"ruleId":"r","message":{{"text":"m"}},"locations":[{{"physicalLocation":{{"artifactLocation":{{"uri":"file://%s"}}}}}}]}}]}}]}}' "{seen}" > a.sarif
          printf '<testsuite><testcase name="t" file="%s"/></testsuite>' "{seen}" > junit.xml
      - coverage: lcov.info
      - sarif: a.sarif
      - tests: junit.xml
"#
        ),
    )
    .unwrap();
    let out = bin()
        .args(["pipeline", "run", "w.yml"])
        .current_dir(&project)
        .env("TMPDIR", dir.join("link"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stdout));
    let run = std::fs::read_to_string(project.join(".runix/runs/1/run.json")).unwrap();
    let run: serde_json::Value = serde_json::from_str(&run).unwrap();
    let job = &run["jobs"][0];
    let told = [
        &job["coverage"]["files"][0][0],
        &job["findings"]["list"][0]["path"],
        &job["tests"][0]["file"],
    ];
    assert_eq!(told, ["src/a.rs"; 3], "{job}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The toolchains a machine keeps: seen, and removed when no job uses them.
#[test]
fn toolchains_are_listed_and_pruned() {
    let dir = std::env::temp_dir().join(format!("runix-cli-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let home = dir.join("kept");
    let run = |args: &[&str]| {
        let mut all = vec!["toolchains"];
        all.extend(args);
        let out = bin()
            .args(all)
            .current_dir(&dir)
            .env("RUNIX_TOOLCHAINS", &home)
            .output()
            .unwrap();
        (out.status.success(), text(&out.stdout) + &text(&out.stderr))
    };
    let (passed, said) = run(&[]);
    assert!(passed && said.starts_with("no toolchain in "), "{said}");
    for (name, days) in [("node-22.1.0", 40), ("node-22.12.0", 1), ("go-1.23.4", 0)] {
        let at = home.join(name.replacen('-', "/", 1));
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join(".runix-installed"), "https://example.org/a\nabc\n").unwrap();
        std::fs::write(at.join("program"), vec![0; 3 << 20]).unwrap();
        std::fs::create_dir_all(home.join(".used")).unwrap();
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
        let used = std::fs::File::create(home.join(".used").join(name)).unwrap();
        used.set_modified(then).unwrap();
    }
    let (_, said) = run(&[]);
    assert!(said.starts_with("3 toolchains in "), "{said}");
    assert!(said.contains("9.0 MB\n"), "{said}");
    for line in [
        "  node 22.1.0      3.0 MB  used 40 days ago\n",
        "  node 22.12.0     3.0 MB  used 1 day ago\n",
        "  go 1.23.4        3.0 MB  used today\n",
    ] {
        assert!(said.contains(line), "{said}");
    }
    let (_, said) = run(&["--json"]);
    let all: serde_json::Value = serde_json::from_str(&said).unwrap();
    assert_eq!(all[2]["version"], "1.23.4");
    assert!(all[2]["used_at"].is_u64() && all[2]["bytes"].as_u64() > Some(3 << 20));

    let (_, said) = run(&["prune"]);
    assert!(
        said.starts_with("no toolchain unused for 90d in "),
        "{said}"
    );
    let (_, said) = run(&["prune", "--unused", "30d", "--dry-run"]);
    assert!(
        said.contains("1 toolchain would be removed, 3.0 MB\n"),
        "{said}"
    );
    assert!(home.join("node/22.1.0").exists());
    let (_, said) = run(&["prune", "--unused", "30d"]);
    assert!(said.contains("1 toolchain removed, 3.0 MB\n"), "{said}");
    assert!(!home.join("node/22.1.0").exists() && home.join("node/22.12.0").exists());
    let (passed, said) = run(&["prune", "--unused", "soon"]);
    assert!(
        !passed && said.contains("`soon` is not a duration"),
        "{said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
