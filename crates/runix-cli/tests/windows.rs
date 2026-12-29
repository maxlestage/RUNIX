//! The sandbox of a job on Windows, through the binary as a user runs it: a job without
//! network (`network: none`) runs its steps in an AppContainer of its own, each started by
//! `runix` itself run again; a server of the machine is out of its reach, while the same
//! step in a job with network reaches it, and it writes its workspace and its temporary
//! folder, in PowerShell as in `cmd`; PowerShell starts in its workspace, the root of a
//! drive of its own.
#![cfg(windows)]

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::Command;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    dir
}

#[test]
fn a_job_without_network_runs_in_an_appcontainer_of_its_own() {
    // A server of this machine, on its loopback.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nfrom-machine",
            );
        }
    });
    let dir = folder("appcontainer");
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            r#"jobs:
  online:
    runner: windows
    steps:
      - run: curl.exe -s -m 10 http://{address}/
  offline:
    runner: windows
    resources:
      network: none
    steps:
      - run: |
          $ErrorActionPreference = 'Continue'
          Write-Output "probe workspace $env:RUNIX_WORKSPACE location $(Get-Location) process $([Environment]::CurrentDirectory) temp $env:TEMP"
          foreach ($dir in @('C:\', 'C:\Users', $env:USERPROFILE, [Environment]::CurrentDirectory)) {{
            try {{ Write-Output "probe list $dir $(([IO.Directory]::GetFileSystemEntries($dir)).Count)" }} catch {{ Write-Output "probe list $dir refused" }}
          }}
          exit 0
      - run: |
          Set-Content -Path made.txt -Value made-in-workspace
          Get-Content made.txt
          Set-Content -Path (Join-Path $env:TEMP made.txt) -Value made-in-temp
          Get-Content (Join-Path $env:TEMP made.txt)
          "HANDED=given-to-the-next-step" >> $env:RUNIX_ENV
          Write-Output "probe handed $env:RUNIX_ENV"
      - run: |
          Write-Output "probe $env:HANDED"
          curl.exe -s -m 10 http://{address}/
          exit $LASTEXITCODE
  offline-cmd:
    runner: windows
    shell: cmd
    resources:
      network: none
    steps:
      - run: echo cmd-in-its-appcontainer
      - run: curl.exe -s -m 10 http://{address}/
"#
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["pipeline", "run"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_STEP_SUMMARY")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    println!("{stdout}{stderr}");
    assert_ne!(out.status.code(), Some(0), "{stdout}{stderr}");
    // Each job without network says how it is cut.
    assert_eq!(
        stdout
            .matches("no network (an AppContainer of its own, without any capability)")
            .count(),
        2,
        "{stdout}"
    );
    // The job with network reaches the server; the others do not, but write their
    // workspace and temporary folder, and fail on the step that tried.
    assert_eq!(stdout.matches("from-machine").count(), 1, "{stdout}");
    assert!(stdout.contains("✓ online"), "{stdout}");
    for written in [
        "made-in-workspace",
        "made-in-temp",
        "cmd-in-its-appcontainer",
        "probe given-to-the-next-step",
    ] {
        assert!(stdout.contains(written), "{written}: {stdout}");
    }
    assert!(stdout.contains("✗ offline failed at step 3"), "{stdout}");
    // PowerShell starts in its workspace, the root of a drive of its own, and cannot even
    // list what is above it.
    let probe = |what: &str| stdout.lines().any(|l| l.contains(&format!("probe {what}")));
    let profile = std::env::var("USERPROFILE").unwrap();
    for dir in ["C:\\", "C:\\Users", &profile] {
        assert!(probe(&format!("list {dir} refused")), "{dir}: {stdout}");
    }
    let workspace = stdout
        .lines()
        .find_map(|l| l.split_once("│ probe workspace ").map(|(_, w)| w))
        .unwrap_or_default();
    let root = workspace.split(' ').next().unwrap_or_default();
    assert!(
        root.len() == 3 && root.ends_with(":\\") && workspace.contains(&format!("location {root}")),
        "{stdout}"
    );
    assert!(
        stdout.contains("✗ offline-cmd failed at step 2"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_toolchains_of_a_job_are_installed_and_read_even_without_network() {
    let dir = folder("toolchains");
    let home = dir.join("home");
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        r#"jobs:
  tools:
    runner: windows
    toolchains: { node: "22", python: "3.13" }
    steps:
      - run: |
          node -p "'node for ' + process.arch"
          python3 -c "print('python', 6 * 7)"
          pip --version
          (Get-Command node).Source
  apart:
    needs: tools
    runner: windows
    toolchains: { node: "22", python: "3.13" }
    resources:
      network: none
    steps:
      - run: |
          node -p "'apart, node ' + process.version"
          python3 -c "print('apart, python', 6 * 7)"
          $bin = Split-Path (Get-Command node).Source
          try { [IO.File]::WriteAllText("$bin\left.txt", 'x'); "written $(6 * 7)" }
          catch { "not to write $(6 * 7)" }
"#,
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["pipeline", "run"])
        .current_dir(&dir)
        .env("RUNIX_TOOLCHAINS", &home)
        .env("NO_COLOR", "1")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_STEP_SUMMARY")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    println!("{stdout}{stderr}");
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "x64",
    };
    for said in [
        "installed from https://nodejs.org/dist/v22.",
        "in the cache of the machine",
        &format!("node for {arch}"),
        "python 42",
        "(python 3.13)",
        &format!("{}\\node\\22.", home.display()),
        "apart, node v22.",
        "apart, python 42",
        "not to write 42",
    ] {
        assert!(stdout.contains(said), "{said}: {stdout}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_job_with_an_allow_list_reaches_its_hosts_and_no_other() {
    let dir = folder("restricted");
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        r#"jobs:
  some:
    runner: windows
    resources:
      network: restricted
      hosts: { allow: [nodejs.org] }
    steps:
      - run: |
          $ErrorActionPreference = 'Continue'
          $answer = curl.exe -sS -m 60 --ssl-revoke-best-effort -o NUL -w '%{http_code}' https://nodejs.org/dist/index.json
          "the host allowed answers $answer"
          curl.exe -s -m 60 -o NUL https://example.com/
          "the other ends with $LASTEXITCODE"
          curl.exe -s -m 10 --noproxy '*' -o NUL https://nodejs.org/
          "without its proxy, it ends with $LASTEXITCODE"
          exit 0
"#,
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["pipeline", "run"])
        .current_dir(&dir)
        .env("NO_COLOR", "1")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_STEP_SUMMARY")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    println!("{stdout}{stderr}");
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    for said in [
        "network only through its proxy, to nodejs.org (an AppContainer of its own)",
        "the host allowed answers 200",
        "example.com refused (not in its allow-list)",
    ] {
        assert!(stdout.contains(said), "{said}: {stdout}");
    }
    for refused in ["the other ends with ", "without its proxy, it ends with "] {
        assert!(
            stdout
                .lines()
                .filter_map(|l| l.split_once(refused))
                .any(|(_, code)| code.trim().parse::<i32>().is_ok_and(|c| c != 0)),
            "{refused}: {stdout}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
