//! The lockfiles of Bundler, Composer, NuGet, Gradle, Pipenv, pdm, Bun, SwiftPM, Dart and
//! Mix, and `pylock.toml`: those of `tests/locks` are as their own tools wrote
//! them, under another name: what looks for the packages of RUNIX does not take them for
//! its own.

use runix_security::languages::*;
use runix_security::{Component, lockfiles, parse};

fn lock(name: &str) -> String {
    let path = format!("{}/tests/locks/{name}.sample", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap()
}

fn read(name: &str) -> Vec<Component> {
    parse(name, &lock(name), None).unwrap()
}

fn of<'a>(packages: &'a [Component], purl: &str) -> &'a Component {
    packages
        .iter()
        .find(|c| c.purl == purl)
        .unwrap_or_else(|| panic!("no {purl} in {packages:#?}"))
}

#[test]
fn bundler() {
    let gems = read("Gemfile.lock");
    // Those of the project (`PATH`) are its own.
    assert_eq!(gems.len(), 11);
    assert!(gems.iter().all(|g| !g.unpinned && g.name != "loc"));
    let nokogiri = of(&gems, "pkg:gem/nokogiri@1.13.0");
    let needs = ["pkg:gem/mini_portile2@2.7.1", "pkg:gem/racc@1.8.1"];
    assert_eq!(nokogiri.depends_on, needs);
    assert!(
        nokogiri.from_elsewhere().is_none()
            && nokogiri.hash.as_ref().unwrap().1.starts_with("8dbd691d")
    );

    // Without checksums (Bundler 2 by default), of a repository, for several platforms.
    let older = "GIT
  remote: https://github.com/a/b.git
  revision: 0123456789012345678901234567890123456789
  branch: main
  specs:
    b (1.0.0.pre1)
      ffi (>= 1)

GEM
  remote: https://rubygems.org/
  remote: https://gems.example.com/
  specs:
    ffi (1.17.0)
    ffi (1.17.0-x86_64-linux-gnu)

PLATFORMS
  ruby

DEPENDENCIES
  b!

BUNDLED WITH
   2.5.0
";
    let gems = gemfile_lock(older).unwrap();
    assert_eq!(gems.len(), 2);
    let git = of(&gems, "pkg:gem/b@1.0.0.pre1");
    assert!(!git.unpinned && git.from_elsewhere().unwrap().starts_with("git+https://"));
    assert_eq!(git.depends_on, ["pkg:gem/ffi@1.17.0"]);
    let ffi = of(&gems, "pkg:gem/ffi@1.17.0");
    assert!(ffi.unpinned && ffi.from_elsewhere() == Some("https://gems.example.com/"));
    // Each platform has its own file: no single checksum, and all of them must be said.
    let sums = |second: &str| {
        let text = format!(
            "{older}\nCHECKSUMS\n  ffi (1.17.0) sha256=aa\n  ffi (1.17.0-x86_64-linux-gnu){second}\n"
        );
        let gems = gemfile_lock(&text).unwrap();
        let ffi = of(&gems, "pkg:gem/ffi@1.17.0");
        (ffi.unpinned, ffi.hash.is_some())
    };
    assert_eq!(sums(" sha256=bb"), (false, false));
    assert_eq!(sums(""), (true, false));
    assert!(gemfile_lock("").is_err());
    assert!(gemfile_lock(&format!("<<<<<<< HEAD\n{older}")).is_err());
}

#[test]
fn composer() {
    let packages = read("composer.lock");
    assert_eq!(packages.len(), 13);
    assert!(
        packages
            .iter()
            .all(|p| !p.unpinned && p.from_elsewhere().is_none())
    );
    let guzzle = of(&packages, "pkg:composer/guzzlehttp/guzzle@7.4.0");
    let needs = &guzzle.depends_on;
    assert!(needs.contains(&"pkg:composer/symfony/deprecation-contracts@v2.5.4".to_owned()));
    // Those of development too.
    of(&packages, "pkg:composer/phar-io/version@3.2.1");

    let own = r#"{"packages":[
      {"name":"Acme/Lib","version":"dev-main","source":{"type":"git","url":"https://git.example.com/lib.git","reference":"0123456789012345678901234567890123456789"}},
      {"name":"acme/zip","version":"1.0.0","dist":{"type":"zip","url":"https://example.com/zip.zip","shasum":""},"require":{"acme/lib":"*"}},
      {"name":"acme/here","version":"1.0.0","dist":{"type":"path","url":"../here"}}]}"#;
    let packages = composer_lock(own).unwrap();
    assert_eq!(packages.len(), 2);
    // A branch is at no version OSV could be asked about.
    let branch = of(&packages, "pkg:composer/acme/lib");
    assert!(branch.version == "dev-main" && !branch.unpinned);
    assert!(
        branch
            .from_elsewhere()
            .unwrap()
            .starts_with("git+https://git.example.com/")
    );
    let zip = of(&packages, "pkg:composer/acme/zip@1.0.0");
    assert!(zip.unpinned && zip.depends_on == [branch.purl.clone()]);
    assert!(composer_lock("{}").is_err());
}

#[test]
fn nuget() {
    let text = r#"{"version":2,"dependencies":{
      "net8.0":{
        "Serilog.Sinks.File":{"type":"Direct","requested":"[5.0.0, )","resolved":"5.0.0","contentHash":"uwV5","dependencies":{"serilog":"2.10.0"}},
        "Serilog":{"type":"Transitive","resolved":"2.10.0","contentHash":"+QX0"},
        "app.core":{"type":"Project","dependencies":{"Serilog":"[2.10.0, )"}}},
      "net8.0/linux-x64":{"Serilog":{"type":"Transitive","resolved":"2.12.0"}}}}"#;
    let packages = parse("packages.app.lock.json", text, None).unwrap();
    let said: Vec<(&str, bool)> = packages.iter().map(|p| (&*p.purl, p.unpinned)).collect();
    let all = [
        ("pkg:nuget/Serilog@2.10.0", false),
        ("pkg:nuget/Serilog@2.12.0", true),
        ("pkg:nuget/Serilog.Sinks.File@5.0.0", false),
    ];
    assert_eq!(said, all);
    assert_eq!(packages[2].depends_on, ["pkg:nuget/Serilog@2.10.0"]);
    // As `dotnet restore` writes it, for a project that needs another of its solution.
    let packages = read("packages.lock.json");
    assert_eq!(packages.len(), 3);
    assert!(packages.iter().all(|p| !p.unpinned && p.name != "core"));
    of(&packages, "pkg:nuget/Newtonsoft.Json@12.0.1");
    assert!(nuget_lock(r#"{"version":3,"dependencies":{}}"#).is_err());
}

#[test]
fn gradle() {
    let modules = read("gradle.lockfile");
    assert_eq!(modules.len(), 4);
    let log4j = of(
        &modules,
        "pkg:maven/org.apache.logging.log4j/log4j-core@2.14.1",
    );
    assert_eq!(log4j.name, "org.apache.logging.log4j:log4j-core");
    assert_eq!(gradle_lock("# x\nempty=runtimeClasspath\n").unwrap(), []);
    for wrong in ["", "a:b:1.0", "a:b=c"] {
        assert!(gradle_lock(wrong).is_err(), "{wrong}");
    }
}

#[test]
fn python() {
    // The same project, for two tools.
    let (pdm, standard) = (read("pdm.lock"), read("pylock.toml"));
    let purls = |all: &[Component]| all.iter().map(|c| c.purl.clone()).collect::<Vec<_>>();
    assert_eq!(purls(&pdm), purls(&standard));
    assert_eq!(pdm.len(), 12);
    for package in pdm.iter().chain(&standard) {
        assert!(
            !package.unpinned && package.from_elsewhere().is_none(),
            "{package:?}"
        );
    }
    let requests = of(&pdm, "pkg:pypi/requests@2.19.0");
    assert_eq!(requests.depends_on.len(), 4);
    assert!(
        requests
            .depends_on
            .contains(&"pkg:pypi/idna@2.7".to_owned())
    );

    let pipenv = read("Pipfile.lock");
    assert_eq!(pipenv.len(), 10);
    of(&pipenv, "pkg:pypi/urllib3@1.23");
    // Those of development too.
    of(&pipenv, "pkg:pypi/pytest@9.2.0");
    assert!(
        pipenv
            .iter()
            .all(|p| !p.unpinned && p.from_elsewhere().is_none())
    );

    let private =
        lock("Pipfile.lock").replace("https://pypi.org/simple", "https://pip.example.com");
    let private = pipfile_lock(&private).unwrap();
    assert!(private.iter().all(|p| p.from_elsewhere().is_some()));

    // Of a repository: at a commit, and maybe at no version.
    let at = "0123456789012345678901234567890123456789";
    let git = format!(
        r#"{{"_meta":{{"pipfile-spec":6}},"default":{{"A.b":{{"git":"https://example.com/a.git","ref":"{at}"}},"here":{{"path":".","editable":true}}}}}}"#
    );
    let git = pipfile_lock(&git).unwrap();
    let standard = pylock(&format!(
        "lock-version = \"1.0\"\n[[packages]]\nname = \"A.b\"\nvcs = {{ type = \"git\", url = \"https://example.com/a.git\", commit-id = \"{at}\" }}\n[[packages]]\nname = \"here\"\ndirectory = {{ path = \".\" }}\n"
    ));
    for all in [git, standard.unwrap()] {
        assert_eq!(all.len(), 1);
        let git = of(&all, "pkg:pypi/a-b");
        assert!(git.version == at && !git.unpinned);
        assert_eq!(
            git.from_elsewhere().unwrap(),
            format!("git+https://example.com/a.git#{at}")
        );
    }
    for (name, text) in [
        ("pdm.lock", "[metadata]\nlock_version = \"3.1\"\n"),
        ("pdm.lock", ""),
        ("pylock.dev.toml", "lock-version = \"2.0\"\npackages = []\n"),
        ("Pipfile.lock", r#"{"_meta":{"pipfile-spec":7}}"#),
    ] {
        let said = parse(name, text, None).unwrap_err();
        assert!(said.contains("is not read"), "{name}: {said}");
    }
}

#[test]
fn bun() {
    let packages = read("bun.lock");
    // Neither the folder of the project nor its workspace.
    assert_eq!(packages.len(), 15);
    assert!(
        packages
            .iter()
            .all(|p| !p.unpinned && p.name != "loc" && p.name != "pk")
    );
    // Each finds the closest: `chalk` has an `ansi-styles` of its own.
    let chalk = of(&packages, "pkg:npm/chalk@4.1.0");
    let needs = ["pkg:npm/ansi-styles@4.3.0", "pkg:npm/supports-color@7.2.0"];
    assert_eq!(chalk.depends_on, needs);
    let styles = of(&packages, "pkg:npm/ansi-styles@4.3.0");
    assert_eq!(styles.depends_on, ["pkg:npm/color-convert@2.0.1"]);
    // Under another name, and at an address: what they are.
    of(&packages, "pkg:npm/is-number@6.0.0");
    let odd = of(&packages, "pkg:npm/is-odd@3.0.1");
    assert_eq!(odd.depends_on, ["pkg:npm/is-number@6.0.0"]);

    let text = r#"{ "lockfileVersion": 1, "packages": {
      "a": ["a@github:b/a#a80ee0d", { "dependencies": { "@s/c": "1" } }, "b-a-a80ee0d"],
      "a/@s/c": ["@s/c@1.0.0", "https://npm.example.com/", {}, ""],
    } }"#;
    let packages = bun_lock(text).unwrap();
    let git = of(&packages, "pkg:npm/a@0.0.0");
    assert!(!git.unpinned && git.from_elsewhere().is_some());
    assert_eq!(git.depends_on, ["pkg:npm/%40s/c@1.0.0"]);
    let private = of(&packages, "pkg:npm/%40s/c@1.0.0");
    assert!(private.unpinned && private.from_elsewhere().is_some());
    assert!(bun_lock(r#"{ "lockfileVersion": 9 }"#).is_err());
}

#[test]
fn deno() {
    // Written by Deno 2.9, then by Deno 1.46, for the same project.
    for file in ["deno.lock", "deno-3.lock"] {
        let packages = parse("deno.lock", &lock(file), None).unwrap();
        assert!(packages.iter().all(|p| !p.unpinned), "{file}");
        // Without the peers its key names.
        let dom = of(&packages, "pkg:npm/react-dom@18.3.1");
        assert!(dom.hash.is_some(), "{file}: {dom:?}");
        let tested = of(&packages, "pkg:npm/%40testing-library/react@16.1.0");
        for need in ["%40testing-library/dom@10.4.2", "react-dom@18.3.1"] {
            let need = format!("pkg:npm/{need}");
            assert!(tested.depends_on.contains(&need), "{file}: {tested:?}");
        }
        let path = of(&packages, "pkg:generic/jsr.io/%40std/path@1.1.6");
        assert_eq!(
            path.depends_on,
            ["pkg:generic/jsr.io/%40std/internal@1.0.14"]
        );
        assert_eq!(path.ecosystem, "jsr");
        // Its modules are of one package; those of a site of npm, of the package of npm.
        of(&packages, "pkg:generic/deno.land/std@0.224.0");
        assert_eq!(packages.iter().filter(|p| p.ecosystem == "url").count(), 1);
        of(&packages, "pkg:npm/ms@2.1.3");
    }

    let text = r#"{ "version": "5",
      "specifiers": { "npm:a@1": "1.0.0_c@3.0.0", "npm:c@2": "2.0.0" },
      "jsr": { "@s/j@0.1.0": { "integrity": "ab", "dependencies": ["npm:a@1", "npm:c@2"] } },
      "npm": {
        "a@1.0.0_c@3.0.0": { "integrity": "", "dependencies": ["c@3.0.0", "b@npm:c@2.0.0", "gone"] },
        "c@2.0.0": { "integrity": "sha512-AAAA" }, "c@3.0.0": { "integrity": "sha512-AAAA" } },
      "remote": {
        "https://cdn.jsdelivr.net/npm/@s/k@1.2.3/x.js": "0", "https://esm.sh/gh/a/b@1.0.0/x.js": "0",
        "https://example.com/mod.ts": "0", "https://esm.sh/v135/*ms@2.0.0&dev/x.mjs": "0" } }"#;
    let packages = parse("deno.lock", text, None).unwrap();
    let a = of(&packages, "pkg:npm/a@1.0.0");
    assert!(a.unpinned);
    assert_eq!(a.depends_on, ["pkg:npm/c@2.0.0", "pkg:npm/c@3.0.0"]);
    let j = of(&packages, "pkg:generic/jsr.io/%40s/j@0.1.0");
    assert_eq!(j.depends_on, ["pkg:npm/a@1.0.0", "pkg:npm/c@2.0.0"]);
    for purl in [
        "pkg:npm/%40s/k@1.2.3",
        "pkg:generic/esm.sh/gh/a/b@1.0.0",
        "pkg:generic/example.com/mod.ts",
        "pkg:npm/ms@2.0.0",
    ] {
        of(&packages, purl);
    }
    for text in ["{}", r#"{ "version": "2" }"#, r#"{ "version": "6" }"#] {
        assert!(parse("deno.lock", text, None).is_err(), "{text}");
    }
}

#[test]
fn swift() {
    let at = "0123456789012345678901234567890123456789";
    let older = format!(
        r#"{{"object":{{"pins":[
          {{"package":"swift-nio","repositoryURL":"https://github.com/apple/swift-nio.git","state":{{"branch":null,"revision":"{at}","version":"2.40.0"}}}},
          {{"package":"Own","repositoryURL":"git@git.example.com:me/own.git","state":{{"branch":"main","revision":"{at}","version":null}}}}]}},"version":1}}"#
    );
    let today = format!(
        r#"{{"originHash":"x","pins":[
          {{"identity":"swift-nio","kind":"remoteSourceControl","location":"https://github.com/apple/swift-nio.git","state":{{"revision":"{at}","version":"2.40.0"}}}},
          {{"identity":"own","kind":"remoteSourceControl","location":"git@git.example.com:me/own.git","state":{{"branch":"main","revision":"{at}"}}}}],"version":3}}"#
    );
    for text in [older, today] {
        let packages = swift_resolved(&text).unwrap();
        assert_eq!(packages.len(), 2);
        let nio = of(&packages, "pkg:swift/github.com/apple/swift-nio@2.40.0");
        assert!(!nio.unpinned);
        assert_eq!(
            of(&packages, "pkg:swift/git.example.com/me/own").version,
            at
        );
    }
    assert!(swift_resolved(r#"{"version":4,"pins":[]}"#).is_err());
}

#[test]
fn dart() {
    let packages = read("pubspec.lock");
    assert_eq!(packages.len(), 10);
    assert!(
        packages
            .iter()
            .all(|p| !p.unpinned && p.from_elsewhere().is_none())
    );
    let http = of(&packages, "pkg:pub/http@0.13.0");
    assert!(http.hash.as_ref().unwrap().1.starts_with("0a48a4e4"));
    let text = "packages:
  own:
    description: { path: ., ref: main, resolved-ref: \"0123456789012345678901234567890123456789\", url: \"https://example.com/own.git\" }
    source: git
    version: \"1.0.0\"
  here:
    description: { path: here, relative: true }
    source: path
    version: \"1.0.0\"
  flutter:
    description: flutter
    source: sdk
    version: \"0.0.0\"
";
    let packages = pubspec_lock(text).unwrap();
    assert_eq!(packages.len(), 1);
    assert!(!packages[0].unpinned && packages[0].from_elsewhere().is_some());
    assert!(pubspec_lock(&text.replace("sdk", "moon")).is_err());
}

#[test]
fn mix() {
    let packages = read("mix.lock");
    assert_eq!(packages.len(), 10);
    assert!(
        packages
            .iter()
            .all(|p| !p.unpinned && p.from_elsewhere().is_none())
    );
    let plug = of(&packages, "pkg:hex/plug@1.10.0");
    // One that is optional, and not there, is none of its own.
    let needs = [
        "pkg:hex/mime@1.6.0",
        "pkg:hex/plug_crypto@1.2.5",
        "pkg:hex/telemetry@0.4.3",
    ];
    assert_eq!(plug.depends_on, needs);
    let text = r#"%{
  "old": {:hex, :old_name, "1.0.0", "aa", [:mix], [], "hexpm"},
  "own": {:git, "https://example.com/own.git", "0123456789012345678901234567890123456789", [branch: "main"]},
}
"#;
    let packages = mix_lock(text).unwrap();
    let old = of(&packages, "pkg:hex/old_name@1.0.0");
    assert!(!old.unpinned && old.hash.is_none());
    let own = of(&packages, "pkg:hex/own");
    assert!(!own.unpinned && own.from_elsewhere().is_some());
    assert!(mix_lock(&text.replace(":git", ":moon")).is_err());
}

#[test]
fn their_own_names() {
    for (name, kind) in [
        ("pylock.toml", "pylock.toml"),
        ("pylock.dev.toml", "pylock.toml"),
        ("pylockdev.toml", "pylockdev.toml"),
        ("packages.lock.json", "packages.lock.json"),
        ("packages.app.lock.json", "packages.lock.json"),
        ("packages.lock.toml", "packages.lock.toml"),
    ] {
        assert_eq!(lockfiles::kind(name), kind);
    }
}
