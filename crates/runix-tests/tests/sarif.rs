//! The reports the real tools wrote (Ruff, Bandit, Semgrep), of the same file of Python:
//! a shell called twice with what it is given (once accepted in the code) and an `eval`.

use runix_tests::sarif::{Severity, parse};

fn read(tool: &str) -> runix_tests::sarif::Findings {
    let path = format!("{}/tests/sarif/{tool}.sarif", env!("CARGO_MANIFEST_DIR"));
    parse(&std::fs::read_to_string(path).unwrap(), &["/tmp/project"]).unwrap()
}

#[test]
fn the_reports_of_the_tools_are_read() {
    for (tool, name) in [
        ("ruff", "ruff"),
        ("bandit", "Bandit"),
        ("semgrep", "Semgrep OSS"),
    ] {
        let found = read(tool);
        assert!(found.tools.contains(name), "{:?}", found.tools);
        let eval = (found.list.iter())
            .find(|f| f.line == Some(4) && f.message.contains("eval"))
            .unwrap_or_else(|| panic!("{tool}: {found:?}"));
        assert_eq!(eval.path.as_deref(), Some("src/run me.py"), "{tool}");
        assert!(!eval.rule.is_empty());
        assert!(found.at_least(Severity::Medium) > 0, "{tool}: {found:?}");
    }
}
