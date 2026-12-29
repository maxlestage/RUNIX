//! The shell of the steps of a job: `sh`, or the one it names (`shell:`); on Windows,
//! PowerShell when it names none. Each runs for real on the machine of the test.

use std::sync::{Arc, Mutex};

use runix_executor::{Event, JobResult, Options, Status, Stream, run};
use runix_workflow::{Context, parse, plan};

/// Runs the one job of `workflow`: how it ended and the lines of its log.
fn job(name: &str, workflow: &str) -> (Status, Vec<(Stream, String)>) {
    let (result, lines) = result(name, workflow);
    (result.status, lines)
}

/// The same, with all that is said of the job.
fn result(name: &str, workflow: &str) -> (JobResult, Vec<(Stream, String)>) {
    let dir = std::env::temp_dir().join(format!("runix-shells-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut options = Options::new(&dir);
    options.on_event = Arc::new(move |event| {
        if let Event::Line { stream, text, .. } = event {
            sink.lock().unwrap().push((*stream, text.clone()));
        }
    });
    let report = run(
        &plan(&parse(workflow).unwrap(), &Context::default()),
        &options,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let lines = lines.lock().unwrap().clone();
    (report.jobs[0].clone(), lines)
}

fn printed(lines: &[(Stream, String)]) -> Vec<&str> {
    lines
        .iter()
        .filter(|(s, _)| *s == Stream::Stdout)
        .map(|(_, t)| t.trim())
        .collect()
}

fn says(lines: &[(Stream, String)], what: &str) -> bool {
    lines
        .iter()
        .any(|(s, t)| *s == Stream::Runix && t.contains(what))
}

#[cfg(unix)]
#[test]
fn sh_by_default_and_bash_when_the_job_names_it() {
    let step = r#"if [ -n "$BASH_VERSION" ]; then echo bash; else echo "not bash"; fi"#;
    let (status, lines) = job(
        "sh",
        &format!("jobs:\n  a:\n    runner: linux\n    steps:\n      - run: '{step}'\n"),
    );
    assert_eq!(status, Status::Passed, "{lines:?}");
    assert!(!says(&lines, "shell:"), "{lines:?}");
    // `sh` is not bash on every machine (dash on Debian): it is not asked for bash.
    let sh_is_bash = std::fs::read_link("/bin/sh").is_ok_and(|p| p.ends_with("bash"));
    if !sh_is_bash && !cfg!(target_os = "macos") {
        assert_eq!(printed(&lines), ["not bash"], "{lines:?}");
    }

    let (status, lines) = job(
        "bash",
        &format!(
            "jobs:\n  a:\n    runner: linux\n    shell: bash\n    steps:\n      - run: '{step}'\n      - run: |\n          words=(one two three)\n          echo \"${{#words[@]}} words, ${{words[1]}}\"\n      - run: '[[ 1 == 2 ]]'\n"
        ),
    );
    assert!(says(&lines, "shell: bash"), "{lines:?}");
    assert_eq!(printed(&lines), ["bash", "3 words, two"], "{lines:?}");
    assert_eq!(
        status,
        Status::Failed {
            step: 3,
            code: Some(1)
        },
        "{lines:?}"
    );
}

/// PowerShell by default: a script of several lines, its variables and the
/// environment; a program that fails fails the step with its exit code, as an error
/// thrown does.
#[cfg(windows)]
#[test]
fn powershell_by_default_on_windows() {
    let (status, lines) = job(
        "pwsh",
        r#"jobs:
  a:
    runner: windows
    steps:
      - run: |
          $name = "RUNIX"
          Write-Output "hello $name"
          Write-Output "job $env:RUNIX_JOB"
          if ($IsWindows -or $env:OS -eq "Windows_NT") { Write-Output "on Windows" }
      - run: cmd /c exit 3
      - run: Write-Output "never"
"#,
    );
    let expected = if runix_executor::Shell::here() == runix_executor::Shell::Pwsh {
        "shell: pwsh"
    } else {
        "shell: powershell"
    };
    assert!(says(&lines, expected), "{lines:?}");
    assert_eq!(
        printed(&lines),
        ["hello RUNIX", "job a", "on Windows"],
        "{lines:?}"
    );
    assert_eq!(
        status,
        Status::Failed {
            step: 2,
            code: Some(3)
        },
        "{lines:?}"
    );

    let (status, lines) = job(
        "throw",
        "jobs:\n  a:\n    runner: windows\n    steps:\n      - run: |\n          throw \"broken\"\n          Write-Output \"after\"\n",
    );
    assert!(
        matches!(status, Status::Failed { step: 1, .. }),
        "{lines:?}"
    );
    assert!(!printed(&lines).contains(&"after"), "{lines:?}");
}

/// `>>` of Windows PowerShell writes UTF-16, that of PowerShell 7 and of cmd bytes.
#[cfg(windows)]
#[test]
fn a_step_gives_variables_to_the_next_ones_on_windows() {
    let (status, lines) = job(
        "handed",
        r#"jobs:
  a:
    runner: windows
    steps:
      - run: |
          "PLACE=there" >> $env:RUNIX_ENV
          "PATH=$env:RUNIX_WORKSPACE\bin;$env:PATH" >> $env:RUNIX_ENV
          New-Item -ItemType Directory bin | Out-Null
          Set-Content bin\of-ours.cmd "@echo of ours, %PLACE%"
      - run: of-ours
"#,
    );
    assert_eq!(status, Status::Passed, "{lines:?}");
    assert!(says(&lines, "for the next steps: PLACE, PATH"), "{lines:?}");
    assert_eq!(printed(&lines), ["of ours, there"], "{lines:?}");

    let (status, lines) = job(
        "handed-cmd",
        r#"jobs:
  a:
    runner: windows
    shell: cmd
    steps:
      - run: '>>"%RUNIX_ENV%" echo PLACE=there'
      - run: echo to %PLACE%
"#,
    );
    assert_eq!(status, Status::Passed, "{lines:?}");
    assert_eq!(printed(&lines), ["to there"], "{lines:?}");
}

/// Windows PowerShell has its own modules, though PowerShell 7 started this test (as it
/// does in the CI): `Get-FileHash` is of one of them.
#[cfg(windows)]
#[test]
fn windows_powershell_has_its_modules() {
    let (status, lines) = job(
        "modules",
        r#"jobs:
  a:
    runner: windows
    shell: powershell
    steps:
      - run: |
          Set-Content -NoNewline -Path made.txt -Value abc
          (Get-FileHash made.txt).Hash.Substring(0, 8)
          (Get-Acl made.txt).GetType().Name
"#,
    );
    assert_eq!(status, Status::Passed, "{lines:?}");
    assert_eq!(printed(&lines), ["BA7816BF", "FileSecurity"], "{lines:?}");
}

/// `cmd` when the job names it: a batch of several lines, its exit code.
#[cfg(windows)]
#[test]
fn cmd_when_the_job_names_it() {
    let (status, lines) = job(
        "cmd",
        r#"jobs:
  a:
    runner: windows
    shell: cmd
    steps:
      - run: |
          set GREETING=hello from cmd
          echo %GREETING%
      - run: exit /b 4
"#,
    );
    assert!(says(&lines, "shell: cmd"), "{lines:?}");
    assert_eq!(printed(&lines), ["hello from cmd"], "{lines:?}");
    assert_eq!(
        status,
        Status::Failed {
            step: 2,
            code: Some(4)
        },
        "{lines:?}"
    );
}

/// Out of time, a step is stopped with what it started: a program still running would
/// keep its output open, and the job would not end.
#[cfg(windows)]
#[test]
fn out_of_time_the_whole_tree_of_a_step_is_stopped() {
    let started = std::time::Instant::now();
    let (status, lines) = job(
        "timeout",
        "jobs:\n  a:\n    runner: windows\n    timeout: 3s\n    steps:\n      - run: ping -n 120 127.0.0.1\n",
    );
    assert_eq!(status, Status::TimedOut { step: 1 }, "{lines:?}");
    assert!(
        started.elapsed().as_secs() < 60,
        "{:?}: {lines:?}",
        started.elapsed()
    );
}

/// On Windows, a job with resources gets a Job Object of its own: its log says what
/// holds, and what it leaves running is stopped with it.
#[cfg(windows)]
#[test]
fn a_windows_job_is_held_in_a_job_object_and_what_it_leaves_is_stopped() {
    let (status, lines) = job(
        "jobobject",
        r#"jobs:
  a:
    runner: windows
    resources:
      memory: 1GB
      cpu: 1
    steps:
      - run: |
          Start-Process -FilePath ping -ArgumentList '-n', '60', '127.0.0.1' -WindowStyle Hidden
          Write-Output "started"
"#,
    );
    assert_eq!(status, Status::Passed, "{lines:?}");
    assert!(
        says(
            &lines,
            "sandbox: memory 1 GB, 1 CPU, 1024 processes (a Job Object)"
        ),
        "{lines:?}"
    );
    assert!(says(&lines, "left running, stopped"), "{lines:?}");
}

/// What a Job Object says of all that ran in it, the programs its steps started included:
/// that of the sandbox of the job, or that of each step when it has none.
#[cfg(windows)]
#[test]
fn what_the_steps_of_a_job_consume_is_measured_on_windows() {
    consumes("consumed", "");
    consumes("consumed-held", "    resources: { memory: 2GB }\n");
}

#[cfg(windows)]
fn consumes(name: &str, resources: &str) {
    let (result, lines) = result(
        name,
        &r#"jobs:
  heavy:
    runner: windows
    steps:
      - run: |
          $watch = [Diagnostics.Stopwatch]::StartNew()
          while ($watch.ElapsedMilliseconds -lt 1500) { $x = [Math]::Sqrt($watch.ElapsedTicks) }
          $held = [byte[]]::new(200MB)
          for ($i = 0; $i -lt $held.Length; $i += 4096) { $held[$i] = 1 }
          Write-Output "held $($held.Length)"
      - run: '[IO.File]::WriteAllBytes("$PWD\big.bin", [byte[]]::new(3000000))'
"#
        .replace("    steps:\n", &format!("{resources}    steps:\n")),
    );
    assert_eq!(result.status, Status::Passed, "{lines:?}");
    let usage = result.usage.unwrap_or_else(|| panic!("{name}: {lines:?}"));
    assert!((1000..600_000).contains(&usage.cpu_ms), "{usage:?}");
    assert!(
        (200_000_000..2_000_000_000).contains(&usage.memory),
        "{usage:?}"
    );
    assert_eq!(usage.disk, Some(3_000_000), "{usage:?}");
}
