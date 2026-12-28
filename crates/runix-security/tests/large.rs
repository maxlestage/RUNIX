//! Files made to cost: what is read of a project is as long as the file, not as its
//! square. Each of these took minutes, or never ended.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// What `of` gives, in a time that a slow machine leaves plenty of.
fn soon<T>(what: &str, of: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let given = of();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(20), "{what}: {took:?}");
    given
}

fn each(n: usize, of: impl Fn(usize) -> String) -> String {
    (0..n).map(of).collect()
}

#[test]
fn a_lockfile_of_npm_with_a_deep_package_that_needs_many() {
    let deep = vec!["node_modules/a"; 2000].join("/");
    let needs: Vec<String> = (0..50_000).map(|i| format!("\"b{i}\":\"1\"")).collect();
    let text = format!(
        "{{\"lockfileVersion\":3,\"packages\":{{\"\":{{}},\"node_modules/b7\":{{\"version\":\"2.0.0\"}},\"{deep}\":{{\"version\":\"1.0.0\",\"dependencies\":{{{}}}}}}}}}",
        needs.join(",")
    );
    let found = soon("package-lock.json", || runix_security::npm_lock(&text)).unwrap();
    assert_eq!(found[0].depends_on, ["pkg:npm/b7@2.0.0"]);

    // No system holds such a path.
    let endless = text.replace(&deep, &vec!["node_modules/a"; 5000].join("/"));
    let e = runix_security::npm_lock(&endless).unwrap_err();
    assert!(e.contains("a path of 74999 characters"), "{e}");
}

#[test]
fn a_go_mod_that_replaces_each_module() {
    let n = 40_000;
    let text = format!(
        "module m\nrequire (\n{})\nreplace (\n{})\n",
        each(n, |i| format!("e.com/a{i} v1.0.0\n")),
        each(n, |i| format!("e.com/a{i} => e.com/b{i} v2.0.0\n")),
    );
    let found = soon("go.mod", || runix_security::formats::go_mod(&text, None)).unwrap();
    assert_eq!(found.len(), n);
    assert!(found.iter().all(|c| c.version == "v2.0.0"));
}

#[test]
fn a_dockerfile_of_many_stages() {
    let text = each(60_000, |i| match i {
        0 => "FROM a:1 AS s0\n".to_owned(),
        _ => format!("FROM s{} AS s{i}\n", i - 1),
    });
    let found = soon("Dockerfile", || {
        runix_security::iac::dockerfile_findings("Dockerfile", &text)
    });
    // Each is from the one before, not from an image without a version.
    let rules: Vec<&str> = found.iter().map(|f| f.rule).collect();
    assert_eq!(rules, ["dockerfile-root"]);
}

#[test]
fn a_workflow_of_many_steps() {
    let mut text = "jobs:\n".to_owned();
    for job in 0..4 {
        let _ = writeln!(text, "  j{job}:\n    steps:");
        for step in 0..8_000 {
            // Half of them are not found where they are written.
            let echo = if step % 2 == 0 { "echo" } else { "\\x65cho" };
            let _ = writeln!(text, "      - run: \"{echo} {job} {step}\"");
        }
    }
    let found = soon("workflow", || runix_security::scripts::steps(&text));
    assert_eq!(found.len(), 32_000);
    let (job, step, _, script) = &found[31_998];
    assert_eq!((&**job, *step, &**script), ("j3", 7_999, "echo 3 7998"));
}
