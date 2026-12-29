//! The reports the real tools wrote (cargo-mutants, StrykerJS, PIT) of the same code in
//! three languages: a product the tests check, a limit they miss by one, and a function they
//! never call.

use runix_tests::mutants::{Mutants, parse};

fn read(file: &str) -> Mutants {
    let path = format!("{}/tests/mutants/{file}", env!("CARGO_MANIFEST_DIR"));
    parse(&std::fs::read_to_string(path).unwrap(), &["/tmp/project"]).unwrap()
}

#[test]
fn the_reports_of_the_tools_are_read() {
    for (file, tool, killed, survived, unseen, limit) in [
        (
            "cargo-mutants.json",
            "cargo-mutants",
            8,
            6,
            0,
            ("src/lib.rs:6", "replace > with >= in free"),
        ),
        (
            "stryker.json",
            "StrykerJS",
            6,
            3,
            0,
            (
                "src/shop.js:5",
                "EqualityOperator: total > 100 → total >= 100",
            ),
        ),
        (
            "pit.xml",
            "PIT",
            4,
            3,
            2,
            ("acme/Shop.java:9", "changed conditional boundary in free"),
        ),
    ] {
        let m = read(file);
        assert!(m.tools.contains(tool), "{:?}", m.tools);
        assert_eq!(
            (m.killed, m.survived, m.unseen),
            (killed, survived, unseen),
            "{file}"
        );
        assert_eq!(m.list.len() as u64, survived);
        assert!(
            (m.list.iter()).any(|s| (s.place().as_str(), s.change.as_str()) == limit),
            "{file}: {:#?}",
            m.list
        );
    }
}
