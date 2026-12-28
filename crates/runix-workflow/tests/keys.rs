//! What takes keys is never read from a list, whose values would silently go to the keys in
//! their order.

/// What is wrong with a workflow.
fn wrong(source: &str) -> Option<String> {
    (runix_workflow::parse(source).err()).map(|e| e.to_string())
}

fn job(own: &str, step: &str) -> String {
    format!("jobs:\n  a:\n    runner: linux\n    {own}\n    steps: [{step}]\n")
}

fn trigger(on: &str) -> String {
    format!("pipeline:\n  trigger: {on}\n  jobs:\n    a: {{ runner: linux, steps: [checkout] }}\n")
}

#[test]
fn a_list_is_never_read_as_the_keys_it_stands_for() {
    let runner = |r: &str| format!("jobs:\n  a: {{ runner: {r}, steps: [checkout] }}\n");
    for (list, keys, told) in [
        (
            job("", "{ artifact: [dist, app] }"),
            job("", "{ artifact: { upload: dist, name: app } }"),
            "artifact: { upload:",
        ),
        (
            job("", "{ federate: [eu, ci.yml] }"),
            job("", "{ federate: { peer: eu, workflow: ci.yml } }"),
            "federate: { peer:",
        ),
        (
            trigger("{ pipeline: [[\"https://example.org/a.git\", build]] }"),
            trigger("{ pipeline: [{ repository: \"https://example.org/a.git\", name: build }] }"),
            "pipeline: takes",
        ),
        (
            trigger("{ push: [[main]] }"),
            trigger("{ push: { branches: [main] } }"),
            "a trigger takes",
        ),
        (
            runner("[macos, arm64]"),
            runner("{ os: macos, arch: arm64 }"),
            "runner: takes",
        ),
        (
            job("container: [\"rust:1\"]", "checkout"),
            job("container: { image: \"rust:1\" }", "checkout"),
            "container: takes",
        ),
    ] {
        assert_eq!(wrong(&keys), None, "{keys}");
        let said = wrong(&list).unwrap_or_else(|| panic!("accepted: {list}"));
        assert!(said.contains(told), "{list}: {said}");
    }
}
