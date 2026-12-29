//! `runix pipeline findings`, `mutants` and `measures`, with the real server and a real
//! agent: what an analysis found, what the tests let through and what a benchmark measured
//! is told as its tool wrote it.
#![cfg(unix)]

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

const TOKEN: &str = "cli-findings-token-0123456789";
const BANDIT: &str = include_str!("../../runix-tests/tests/sarif/bandit.sarif");
const PIT: &str = include_str!("../../runix-tests/tests/mutants/pit.xml");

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

/// A server of its own, and its address.
fn served(home: &Path, data: &Path) -> (Running, String) {
    let mut server = Running(
        runix(home)
            .args(["server", "--listen", "127.0.0.1:0", "--data"])
            .arg(data)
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
        .find(|word| word.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    (server, address)
}

#[test]
fn the_findings_of_a_pipeline_are_told() {
    let dir = std::env::temp_dir().join(format!("runix-cli-findings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir = Folder(dir);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    std::fs::write(app.join("bandit.sarif"), BANDIT).unwrap();
    std::fs::write(app.join("mutations.xml"), PIT).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "name: analysed\njobs:\n  bandit:\n    runner: {os}\n    steps: [checkout, {{ sarif: bandit.sarif }}, {{ mutants: mutations.xml, at_least: 50 }}]\n  plain:\n    runner: {os}\n    steps: [{{ run: 'true' }}]\n"
        ),
    )
    .unwrap();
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
    let (_server, address) = served(&home, &dir.0.join("data"));
    done(
        runix(&home)
            .args(["pipeline", "submit", "--server", &address])
            .current_dir(&app),
    );
    for _ in 0..2 {
        done(
            runix(&home)
                .args(["agent", "run", "--ephemeral", "--server", &address])
                .arg("--work")
                .arg(dir.0.join("agent")),
        );
    }
    let findings = |more: &[&str]| {
        let mut command = runix(&home);
        command
            .args(["pipeline", "findings", "1", "--server", &address])
            .args(more);
        command
    };
    assert_eq!(
        done(&mut findings(&[])),
        "bandit · Bandit · 3 findings: 1 high, 1 medium, 1 low\n  \
         high  src/run me.py:3  subprocess call with shell=True identified, security issue. (B602)\n  \
         medium  src/run me.py:4  Use of possibly insecure function - consider using safer ast.literal_eval. (B307)\n  \
         low  src/run me.py:1  Consider possible security implications associated with the subprocess module. (B404)\n"
    );
    let mutants = |more: &[&str]| {
        let mut command = runix(&home);
        command
            .args(["pipeline", "mutants", "1", "--server", &address])
            .args(more);
        done(&mut command)
    };
    assert_eq!(
        mutants(&[]),
        "bandit · PIT · 4 of 7 mutants noticed by the tests (57.1 %), 3 not, 2 of them in code no test runs\n  \
         acme/Shop.java:9  changed conditional boundary in free\n  \
         acme/Shop.java:13  Replaced integer subtraction with addition in unseen (no test runs it)\n  \
         acme/Shop.java:13  replaced int return with 0 for acme/Shop::unseen in unseen (no test runs it)\n"
    );
    let json: serde_json::Value = serde_json::from_str(&mutants(&["--json"])).unwrap();
    assert_eq!(json[0]["mutants"]["killed"], 4);
    let high = done(&mut findings(&["--severity", "high"]));
    assert!(high.contains("B602") && !high.contains("B307"), "{high}");
    assert!(!high.contains("more"), "{high}");
    let json: serde_json::Value =
        serde_json::from_str(&done(&mut findings(&["--json", "--severity", "medium"]))).unwrap();
    assert_eq!(json[0]["job"], "bandit");
    assert_eq!(json[0]["findings"]["list"].as_array().unwrap().len(), 2);
    assert_eq!(json[0]["findings"]["list"][0]["severity"], "high");
    let wrong = findings(&["--severity", "severe"]).output().unwrap();
    assert!(!wrong.status.success());
    assert!(
        text(&wrong).contains("--severity: critical, high, medium or low"),
        "{}",
        text(&wrong)
    );
}

/// What a benchmark gives is compared with the median of the last runs of the branch, by the
/// agent: its job fails when it is too much worse.
#[test]
fn a_benchmark_that_became_slower_fails_its_job() {
    let dir = std::env::temp_dir().join(format!("runix-cli-measures-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir = Folder(dir);
    let (home, app) = (dir.0.join("home"), dir.0.join("app"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "name: measured\njobs:\n  bench:\n    runner: {os}\n    steps: [checkout, {{ measures: bench.txt, worse_by: 10 }}]\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        done(
            Command::new("git")
                .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
                .args(args)
                .current_dir(&app),
        )
    };
    git(&["init", "-q", "-b", "main"]);
    let (_server, address) = served(&home, &dir.0.join("data"));
    let runs = std::cell::Cell::new(0);
    // As `go test -bench . -benchmem` writes it.
    let run = |sum: f64, allocations: u32| {
        std::fs::write(
            app.join("bench.txt"),
            format!("pkg: shop\nBenchmarkSum-4   131846   {sum} ns/op   0 B/op   {allocations} allocs/op\nPASS\n"),
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one more"]);
        done(
            runix(&home)
                .args(["pipeline", "submit", "--server", &address])
                .current_dir(&app),
        );
        done(
            runix(&home)
                .args(["agent", "run", "--ephemeral", "--server", &address])
                .arg("--work")
                .arg(dir.0.join("agent")),
        );
        runs.set(runs.get() + 1);
        let id = runs.get().to_string();
        done(runix(&home).args(["pipeline", "logs", &id, "--server", &address]))
    };
    let measures = |pipeline: &str, more: &[&str]| {
        done(
            runix(&home)
                .args(["pipeline", "measures", pipeline, "--server", &address])
                .args(more),
        )
    };
    let first = run(300.0, 0);
    assert!(
        first.contains("nothing to compare them with yet"),
        "{first}"
    );
    assert_eq!(
        measures("1", &[]),
        "bench · go test · 3 measures\n  \
         shop.BenchmarkSum  300 ns\n  \
         shop.BenchmarkSum (B/op)  0 B/op\n  \
         shop.BenchmarkSum (allocs/op)  0 allocs/op\n"
    );
    // One slower run is not what it usually gives: the median of the first two is 310.
    let second = run(320.0, 0);
    assert!(!second.contains("the job fails"), "{second}");
    let third = run(342.0, 0);
    assert!(
        third.contains("measures: 1 worse than usual by more than 10 %: the job fails (worse_by)"),
        "{third}"
    );
    assert!(
        measures("3", &[]).contains("\n  shop.BenchmarkSum  342 ns, was 310 ns (+10.3 %)\n"),
        "{}",
        measures("3", &[])
    );
    // An allocation where there was none, and faster.
    let fourth = run(200.0, 1);
    assert!(fourth.contains("measures: 1 worse than usual"), "{fourth}");
    let json: serde_json::Value = serde_json::from_str(&measures("4", &["--json"])).unwrap();
    let list = json[0]["measures"]["list"].as_array().unwrap();
    assert_eq!(
        (&list[0]["value"], &list[0]["before"]),
        (&200.0.into(), &320.0.into())
    );
    // Over the runs of the branch: 310 at first, 271 now, whatever each was compared with.
    let trends = |more: &[&str]| {
        done(
            runix(&home)
                .args(["measures", "--server", &address])
                .args(more),
        )
    };
    let all = trends(&["--branch", "main"]);
    assert!(
        all.starts_with(
            "shop.BenchmarkSum (allocs/op)  0.5000 allocs/op, was 0 allocs/op\n    ▁▁▁█ 4 runs · "
        ),
        "{all}"
    );
    let sum = trends(&["--name", "benchmarksum", "--job", "bench", "--json"]);
    let sum: serde_json::Value = serde_json::from_str(&sum).unwrap();
    let sum = (sum.as_array().unwrap().iter()).find(|t| t["name"] == "shop.BenchmarkSum");
    let sum = sum.unwrap();
    assert_eq!(
        (&sum["first"], &sum["last"]),
        (&310.0.into(), &271.0.into())
    );
    assert_eq!(sum["points"].as_array().unwrap().len(), 4);
    assert_eq!(sum["points"][3]["run"], 4);
    assert_eq!(trends(&["--name", "nothing", "--json"]).trim(), "[]");
    // Another branch has its own.
    git(&["checkout", "-q", "-b", "other"]);
    let other = run(900.0, 1);
    assert!(
        other.contains("nothing to compare them with yet"),
        "{other}"
    );
}
