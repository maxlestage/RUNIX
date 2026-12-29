//! The lockfiles of Rythme, CocoaPods, Conan and Helm: those of `tests/locks` are as their
//! own tools wrote them.

use runix_security::{Component, parse};

fn read(name: &str) -> Vec<Component> {
    let path = format!("{}/tests/locks/{name}.sample", env!("CARGO_MANIFEST_DIR"));
    parse(name, &std::fs::read_to_string(path).unwrap(), None).unwrap()
}

fn of<'a>(packages: &'a [Component], purl: &str) -> &'a Component {
    let found = packages.iter().find(|p| p.purl == purl);
    found.unwrap_or_else(|| panic!("no {purl} in {packages:#?}"))
}

fn purls(packages: &[Component]) -> Vec<&str> {
    packages.iter().map(|p| &*p.purl).collect()
}

#[test]
fn rythme() {
    let sum = "ab".repeat(32);
    let text = format!(
        r#"# written by `rythme install`

[[package]]
name = "sums"
git = "https://github.com/acme/sums.git"
tag = "v1.2.0"
commit = "a8dcd226edfcd7e308f20d7dda4bb9bd49dc89ac"

[[package]]
name = "maths"
version = "2.0.1"
index = "https://github.com/acme/index"
git = "https://github.com/acme/maths"
asked = "b8dcd22"
commit = "b8dcd226edfcd7e308f20d7dda4bb9bd49dc89ac"
checksum = "sha256:{sum}"

[[package]]
name = "words"
version = "0.3.0"
registry = "https://packages.example.org"
checksum = "sha256:{sum}"
"#
    );
    let packages = parse("rythme.lock", &text, None).unwrap();
    assert!(packages.iter().all(|p| !p.unpinned));
    let words = of(&packages, "pkg:generic/packages.example.org/words@0.3.0");
    assert_eq!(words.hash, Some(("SHA-256", sum)));
    let sums = of(
        &packages,
        "pkg:generic/github.com/acme/sums@a8dcd226edfcd7e308f20d7dda4bb9bd49dc89ac",
    );
    assert_eq!((&*sums.version, &sums.hash), ("1.2.0", &None));
    let maths = packages.iter().find(|p| p.name == "maths").unwrap();
    assert_eq!(maths.version, "2.0.1");

    // One without a dependency; what is not whole, or not known.
    assert!(
        parse("rythme.lock", "# nothing\n", None)
            .unwrap()
            .is_empty()
    );
    for text in [
        "[[package]]\nname = \"a\"\n",
        "[[package]]\nname = \"a\"\ngit = \"https://b.org/a\"\ntag = \"v1\"\n",
        "version = 2\n",
    ] {
        assert!(parse("rythme.lock", text, None).is_err(), "{text}");
    }
}

#[test]
fn cocoapods() {
    // CocoaPods 1.17: not the pod of the project; two parts of a pod, once.
    let packages = read("Podfile.lock");
    assert_eq!(
        purls(&packages),
        [
            "pkg:cocoapods/Alamofire@5.12.2",
            "pkg:cocoapods/SDWebImage@5.19.0",
            "pkg:cocoapods/SwiftyJSON@5.0.1"
        ]
    );
    // At a tag, that may move.
    let json = of(&packages, "pkg:cocoapods/SwiftyJSON@5.0.1");
    let from = "git+https://github.com/SwiftyJSON/SwiftyJSON.git#5.0.1";
    assert!(json.unpinned && json.source.as_deref() == Some(from));

    let text = "PODS:\n  - A (1.0):\n    - B/Core (~> 2)\n    - Mine\n  - B/Core (2.1.0)\n  - Mine (0.1)\nEXTERNAL SOURCES:\n  Mine:\n    :path: \"../Mine\"\nCHECKOUT OPTIONS:\n  B:\n    :git: https://e.org/b.git\n    :commit: 0a1b\nCOCOAPODS: 1.16.2\n";
    let packages = parse("Podfile.lock", text, None).unwrap();
    let a = of(&packages, "pkg:cocoapods/A@1.0");
    assert_eq!(a.depends_on, ["pkg:cocoapods/B@2.1.0"]);
    let b = of(&packages, "pkg:cocoapods/B@2.1.0");
    assert!(!b.unpinned && packages.len() == 2, "{packages:?}");
    assert!(parse("Podfile.lock", "PODS:\n  - A (1.0)\n", None).is_err());
}

#[test]
fn conan() {
    let packages = read("conan.lock");
    let all = ["pkg:conan/cmake@3.31.9", "pkg:conan/zlib@1.3.1"];
    assert_eq!(purls(&packages), all);
    assert!(packages.iter().all(|p| !p.unpinned));

    let text = r#"{ "version": "0.5", "requires": ["a/1.0@acme/stable#0a%1.0", "b/2.0"],
      "python_requires": [["c/3.0#0b%1.0", { "da39": ["0c"] }]] }"#;
    let packages = parse("conan.lock", text, None).unwrap();
    of(&packages, "pkg:conan/a@1.0?channel=stable&user=acme");
    of(&packages, "pkg:conan/c@3.0");
    assert!(of(&packages, "pkg:conan/b@2.0").unpinned);
    // That of Conan 1.
    let old = r#"{ "version": "0.4", "graph_lock": {} }"#;
    let said = parse("conan.lock", old, None).unwrap_err();
    assert!(said.contains("version `0.4` is not read"), "{said}");
}

#[test]
fn helm() {
    let packages = read("Chart.lock");
    let all = [
        "pkg:generic/kubernetes.github.io/ingress-nginx/ingress-nginx@4.15.1",
        "pkg:generic/ghcr.io/stefanprodan/charts/podinfo@6.7.1",
    ];
    assert_eq!(purls(&packages), all);
    assert!(packages.iter().all(|p| p.unpinned));

    let text = "dependencies:\n- name: a\n  repository: file://../a\n  version: 0.1.0\n- name: b\n  repository: '@stable'\n  version: 1.2.3+4\ndigest: sha256:00\n";
    let packages = parse("Chart.lock", text, None).unwrap();
    assert_eq!(purls(&packages), ["pkg:generic/b@1.2.3%2B4"]);
    assert!(parse("Chart.lock", "dependencies: []\n", None).is_err());
}
