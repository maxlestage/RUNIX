//! The packages of a real container image (Alpine 3.19.0, saved by Docker), and their
//! known vulnerabilities, asked of the real OSV database. Skipped where Docker or OSV
//! is not here. And what else than its distribution installed in one.

use std::process::Command;

use runix_security::image::read_archive;
use runix_security::vulns::{Severity, scan};

const IMAGE: &str = "alpine:3.19.0";

/// The image saved by Docker, pulled first when it is not here.
fn saved() -> Option<std::path::PathBuf> {
    let docker = |args: &[&str]| {
        Command::new("docker")
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !docker(&["image", "inspect", IMAGE]) && !docker(&["pull", "-q", IMAGE]) {
        return None;
    }
    let file = std::env::temp_dir().join(format!("runix-alpine-{}.tar", std::process::id()));
    docker(&["image", "save", IMAGE, "-o", file.to_str()?]).then_some(file)
}

#[test]
fn the_packages_of_an_alpine_image_and_their_vulnerabilities() {
    let Some(file) = saved() else {
        eprintln!("skipped: Docker cannot save {IMAGE} here");
        return;
    };
    let image = read_archive(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(image.tags, [IMAGE]);
    let distro = image.distro.unwrap();
    assert_eq!(
        (distro.id.as_str(), distro.version.as_str()),
        ("alpine", "3.19.0")
    );
    let purls: Vec<&str> = image.components.iter().map(|c| c.purl.as_str()).collect();
    // As `apk info` lists them; those of another source say which one.
    assert_eq!(purls.len(), 15, "{purls:?}");
    assert_eq!(
        purls.iter().filter(|p| p.contains("/busybox@")).count(),
        1,
        "{purls:?}"
    );
    assert!(
        purls.contains(&"pkg:apk/alpine/busybox@1.36.1-r15?distro=alpine-3.19.0"),
        "{purls:?}"
    );
    assert!(
        purls
            .iter()
            .any(|p| p.starts_with("pkg:apk/alpine/libssl3@3.1.")
                && p.ends_with("&upstream=openssl")),
        "{purls:?}"
    );
    let licences: Vec<&str> = (image.licences.values())
        .filter_map(|told| told.as_ref().ok())
        .map(|(licence, _)| licence.as_str())
        .collect();
    assert_eq!(licences.len(), 15, "{:?}", image.licences);
    assert!(licences.contains(&"GPL-2.0-only"), "{licences:?}");
    assert!(image.components.iter().all(|c| c.ecosystem == "apk"));

    let findings = match scan("https://api.osv.dev", &image.components) {
        Ok(scan) => scan.findings,
        Err(e) => {
            eprintln!("skipped: OSV is not reachable here ({e})");
            return;
        }
    };
    // The use-after-free of BusyBox, fixed in 1.36.1-r17 on the branch v3.19.
    let flaw = findings
        .iter()
        .find(|f| f.ids.first().is_some_and(|i| i == "ALPINE-CVE-2023-42363"))
        .unwrap_or_else(|| panic!("ALPINE-CVE-2023-42363 in {findings:#?}"));
    assert_eq!(
        flaw.purl,
        "pkg:apk/alpine/busybox@1.36.1-r15?distro=alpine-3.19.0"
    );
    assert_eq!(flaw.ids, ["ALPINE-CVE-2023-42363", "CVE-2023-42363"]);
    assert_eq!((flaw.severity, flaw.score), (Severity::Medium, Some(5.5)));
    assert_eq!(flaw.fixed, ["1.36.1-r17"]);
    assert!(flaw.summary.contains("use-after-free"), "{flaw:?}");
}

fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        builder.append_data(&mut header, path, *data).unwrap();
    }
    builder.into_inner().unwrap()
}

/// An archive of `docker image save` of these layers.
fn archive(name: &str, layers: &[Vec<u8>]) -> std::path::PathBuf {
    let names: Vec<String> = (0..layers.len()).map(|n| format!("{n}.tar")).collect();
    let manifest = serde_json::json!([{ "Layers": names }]).to_string();
    let mut files: Vec<(&str, &[u8])> = vec![("manifest.json", manifest.as_bytes())];
    for (name, layer) in names.iter().zip(layers) {
        files.push((name, layer));
    }
    let file = std::env::temp_dir().join(format!("runix-{name}-{}.tar", std::process::id()));
    std::fs::write(&file, tar(&files)).unwrap();
    file
}

/// What npm and pip installed is told, what a later layer removed or replaced is not, nor
/// what the distribution brought itself.
#[test]
fn the_packages_of_languages_in_an_image() {
    let package = |name: &str, version: &str| {
        serde_json::json!({ "name": name, "version": version, "license": "Apache 2.0" }).to_string()
    };
    let (kept, gone) = (package("kept", "1.0.0"), package("gone", "1.0.0"));
    let (old, new) = (package("moved", "1.0.0"), package("moved", "2.0.0"));
    let python = |name: &str| format!("Name: {name}\nVersion: 1.0\nLicense: Whatever\n");
    let (own, pip) = (python("owned"), python("by-pip"));
    let base = tar(&[
        ("etc/os-release", b"ID=debian\nVERSION_ID=13\n"),
        (
            "var/lib/dpkg/status",
            b"Package: python3-owned\nStatus: install ok installed\nVersion: 1.0-3\n",
        ),
        (
            "var/lib/dpkg/info/python3-owned.list",
            b"/.\n/usr/lib/python3/dist-packages/owned-1.0.dist-info/METADATA\n",
        ),
        (
            "usr/lib/python3/dist-packages/owned-1.0.dist-info/METADATA",
            own.as_bytes(),
        ),
        (
            "usr/share/doc/python3-owned/copyright",
            b"Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\n\nFiles: *\nLicense: GPL-2+\n",
        ),
        ("app/node_modules/kept/package.json", kept.as_bytes()),
        ("app/node_modules/gone/package.json", gone.as_bytes()),
        ("app/node_modules/moved/package.json", old.as_bytes()),
    ]);
    let top = tar(&[
        ("app/node_modules/.wh.gone", b""),
        ("app/node_modules/moved/package.json", new.as_bytes()),
        (
            "usr/local/lib/python3.13/site-packages/by_pip-1.0.dist-info/METADATA",
            pip.as_bytes(),
        ),
    ]);
    let file = archive("languages", &[base, top]);
    let image = read_archive(&file).unwrap();
    let purls: Vec<&str> = image.components.iter().map(|c| c.purl.as_str()).collect();
    assert_eq!(
        purls,
        [
            "pkg:deb/debian/python3-owned@1.0-3?distro=debian-13",
            "pkg:npm/kept@1.0.0",
            "pkg:npm/moved@2.0.0",
            "pkg:pypi/by-pip@1.0",
        ]
    );
    assert_eq!(
        image.places["pkg:npm/kept@1.0.0"],
        ["app/node_modules/kept/package.json"]
    );
    assert!(image.unread.is_empty() && image.nameless.is_empty());
    // And the licence of each, as it says it there.
    let told: Vec<Result<&str, &str>> = (purls.iter())
        .map(|purl| match &image.licences[*purl] {
            Ok((licence, _)) => Ok(licence.as_str()),
            Err(why) => Err(why.as_str()),
        })
        .collect();
    assert_eq!(
        told,
        [
            Ok("GPL-2.0-or-later"),
            Ok("Apache-2.0"),
            Ok("Apache-2.0"),
            Err("only said to be `Whatever`"),
        ]
    );

    // Of a distribution that is not read, the rest is; and that is said.
    let other = tar(&[
        ("etc/os-release", b"ID=arch\nPRETTY_NAME=\"Arch Linux\"\n"),
        ("app/node_modules/kept/package.json", kept.as_bytes()),
    ]);
    std::fs::remove_file(file).unwrap();
    let file = archive("other", &[other]);
    let image = read_archive(&file).unwrap();
    assert_eq!(image.components.len(), 1);
    assert_eq!(image.unread, ["the packages of Arch Linux"]);
    std::fs::remove_file(file).unwrap();
}

/// A program that the real Go built, alone in its image.
#[test]
fn an_image_that_holds_a_program_of_go() {
    let dir = std::env::temp_dir().join(format!("runix-image-go-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("near")).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write(
        "go.mod",
        "module example.org/app\n\ngo 1.20\n\nrequire example.org/near v1.2.3\n\nreplace example.org/near => ./near\n",
    );
    write("near/go.mod", "module example.org/near\n\ngo 1.20\n");
    write("near/near.go", "package near\n\nconst Word = \"near\"\n");
    write(
        "main.go",
        "package main\n\nimport \"example.org/near\"\n\nfunc main() { println(near.Word) }\n",
    );
    let built = Command::new("go")
        .args(["build", "-ldflags=-s -w", "-o", "app", "."])
        .current_dir(&dir)
        .envs([
            ("GOOS", "linux"),
            ("GOARCH", "arm64"),
            ("CGO_ENABLED", "0"),
            ("GOFLAGS", "-mod=mod"),
            ("GOPROXY", "off"),
            ("GOTOOLCHAIN", "local"),
        ])
        .output();
    if !built.as_ref().is_ok_and(|out| out.status.success()) {
        eprintln!("skipped: Go does not build here ({built:?})");
        return;
    }
    let program = std::fs::read(dir.join("app")).unwrap();
    let file = archive("go", &[tar(&[("app", &program)])]);
    let image = read_archive(&file).unwrap();
    assert_eq!(image.distro, None);
    let version = Command::new("go")
        .args(["env", "GOVERSION"])
        .env("GOTOOLCHAIN", "local")
        .output()
        .unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    // The module beside it has no version of its own: nothing is asked about it.
    let purls: Vec<&str> = image.components.iter().map(|c| c.purl.as_str()).collect();
    assert_eq!(purls.len(), 1, "{purls:?}");
    let version = version.trim().trim_start_matches("go");
    assert!(
        version.starts_with(purls[0].strip_prefix("pkg:golang/stdlib@").unwrap()),
        "{purls:?}"
    );
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir_all(dir).unwrap();

    // Nothing at all in it.
    let file = archive("empty", &[tar(&[("hello.txt", b"hi")])]);
    assert!(
        read_archive(&file)
            .unwrap_err()
            .contains("nothing in the image")
    );
    std::fs::remove_file(file).unwrap();
}
