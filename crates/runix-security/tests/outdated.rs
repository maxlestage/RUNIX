//! The latest versions of packages as their official clients give them: `cargo info`
//! (from the sparse index of crates.io) and `npm view` (from the npm registry), and the
//! risks they tell: a yanked crate, a deprecated version, a package gone, install scripts.

use std::path::PathBuf;
use std::process::Command;

use runix_security::outdated::{Behind, Registries, Risk, outdated};

fn project() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-outdated-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let crate_ = |name: &str, version: &str, source: &str| {
        format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{source}\"\n\n"
        )
    };
    let crates_io = "registry+https://github.com/rust-lang/crates.io-index";
    std::fs::write(
        dir.join("Cargo.lock"),
        format!(
            "version = 4\n\n[[package]]\nname = \"demo\"\nversion = \"0.1.0\"\ndependencies = [\"serde\", \"rand\", \"semver\", \"paquets\"]\n\n{}{}{}{}",
            crate_("serde", "1.0.100", crates_io),
            crate_("rand", "0.7.3", crates_io),
            crate_("semver", "1.0.0", crates_io),
            crate_("paquets", "0.1.0", "git+https://github.com/maxlestage/paquets#0123456789abcdef"),
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("package-lock.json"),
        r#"{"name":"demo","lockfileVersion":3,"packages":{
            "":{"name":"demo","dependencies":{"left-pad":"^1.0.0","@types/node":"^18.0.0"}},
            "node_modules/left-pad":{"version":"1.0.0","resolved":"https://registry.npmjs.org/left-pad/-/left-pad-1.0.0.tgz"},
            "node_modules/@types/node":{"version":"18.0.0","resolved":"https://registry.npmjs.org/@types/node/-/node-18.0.0.tgz"}
        }}"#,
    )
    .unwrap();
    dir
}

/// What an official client says, run outside any project (`None`: it is not here).
fn client(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(std::env::temp_dir())
        // Plain text, whatever the CI asks of Cargo and npm.
        .env("CARGO_TERM_COLOR", "never")
        .env("NO_COLOR", "1")
        .env("npm_config_color", "false")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn the_latest_versions_are_those_the_official_clients_give() {
    let dir = project();
    let inventory = runix_security::inventory(&dir).unwrap();
    let packages = match outdated(&inventory.components, &Registries::default()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: the registries are not reachable here ({e})");
            return;
        }
    };
    let of = |name: &str| {
        packages
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };

    // A crate of a Git repository is not looked up.
    assert_eq!(of("paquets").latest, None);
    assert_eq!(of("paquets").note.as_deref(), Some("not from crates.io"));

    // As far behind as the versions say: serde 1.0.100 a patch, rand 0.7.3 a breaking
    // minor (below 1.0.0), @types/node 18.0.0 a breaking major, left-pad 1.0.0 a minor.
    assert_eq!(
        (of("serde").behind, of("serde").breaking),
        (Some(Behind::Patch), false)
    );
    assert_eq!(
        (of("rand").behind, of("rand").breaking),
        (Some(Behind::Minor), true)
    );
    assert_eq!(
        (of("@types/node").behind, of("@types/node").breaking),
        (Some(Behind::Major), true)
    );
    assert_eq!(
        (of("left-pad").behind, of("left-pad").breaking),
        (Some(Behind::Minor), false)
    );

    // The latest of each, as `cargo info` reads the index.
    for name in ["serde", "rand", "semver"] {
        let Some(info) = client("cargo", &["info", name]) else {
            panic!("cargo info {name}");
        };
        let version = info
            .lines()
            .find_map(|l| l.strip_prefix("version: "))
            .and_then(|v| v.split_whitespace().next())
            .unwrap_or_else(|| panic!("{info}"));
        assert_eq!(of(name).latest.as_deref(), Some(version), "{name}");
    }
    // And as `npm view` gives the `latest` tag.
    match client("npm", &["view", "left-pad", "version"]) {
        Some(left_pad) => {
            assert_eq!(of("left-pad").latest.as_deref(), Some(left_pad.trim()));
            let node = client("npm", &["view", "@types/node", "version"]).unwrap();
            assert_eq!(of("@types/node").latest.as_deref(), Some(node.trim()));
        }
        None => eprintln!("npm is not here: the npm registry is not compared"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_risks_are_those_the_official_clients_tell() {
    let dir = std::env::temp_dir().join(format!("runix-risky-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let crates_io = "registry+https://github.com/rust-lang/crates.io-index";
    std::fs::write(
        dir.join("Cargo.lock"),
        format!(
            "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.95\"\nsource = \"{crates_io}\"\n\n\
             [[package]]\nname = \"rand\"\nversion = \"0.7.3\"\nsource = \"{crates_io}\"\n"
        ),
    )
    .unwrap();
    let missing = "runix-no-such-package-0d1e";
    std::fs::write(
        dir.join("package-lock.json"),
        format!(
            r#"{{"lockfileVersion":3,"packages":{{"":{{"name":"demo"}},
            "node_modules/request":{{"version":"2.88.2","resolved":"https://registry.npmjs.org/request/-/request-2.88.2.tgz"}},
            "node_modules/esbuild":{{"version":"0.19.0","resolved":"https://registry.npmjs.org/esbuild/-/esbuild-0.19.0.tgz"}},
            "node_modules/{missing}":{{"version":"1.0.0","resolved":"https://registry.npmjs.org/{missing}/-/{missing}-1.0.0.tgz"}}}}}}"#
        ),
    )
    .unwrap();
    let inventory = runix_security::inventory(&dir).unwrap();
    let packages = match outdated(&inventory.components, &Registries::default()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: the registries are not reachable here ({e})");
            return;
        }
    };
    let risks = |name: &str| {
        packages
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name}"))
            .risks
            .clone()
    };

    // serde 1.0.95 was yanked: `cargo info` no longer finds it; rand 0.7.3 it finds.
    assert_eq!(risks("serde"), [Risk::Yanked]);
    assert!(client("cargo", &["info", "serde@1.0.95"]).is_none());
    assert!(risks("rand").is_empty());
    assert!(client("cargo", &["info", "rand@0.7.3"]).is_some());

    let Some(deprecated) = client("npm", &["view", "request@2.88.2", "deprecated"]) else {
        eprintln!("npm is not here: the npm registry is not compared");
        return;
    };
    // request 2.88.2 deprecated, with the message `npm view` gives.
    assert_eq!(
        risks("request"),
        [Risk::Deprecated(deprecated.trim().to_owned())]
    );
    // esbuild 0.19.0 runs a script when installed, as its `scripts` say.
    assert_eq!(risks("esbuild"), [Risk::InstallScript]);
    let scripts = client("npm", &["view", "esbuild@0.19.0", "scripts", "--json"]).unwrap();
    assert!(scripts.contains("\"postinstall\""), "{scripts}");
    // A package the registry does not have: npm does not find it either.
    assert_eq!(risks(missing), [Risk::Missing]);
    assert!(client("npm", &["view", missing, "version"]).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
