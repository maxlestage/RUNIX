//! `runix licenses` for the packages of npm, Python and Go: read where their tools
//! installed them, else asked of registries, which are stand-ins here.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const MIT: &str = "MIT License\n\nCopyright (c) 2026 Somebody\n\nPermission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the \"Software\"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:\n\nThe above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.\n\nTHE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.\n";

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-licences-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A site that has some files, and keeps what it was asked.
#[derive(Clone, Default)]
struct Site {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Site {
    fn has(&self, path: &str, file: impl Into<Vec<u8>>) {
        let mut files = self.files.lock().unwrap();
        files.insert(path.to_owned(), file.into());
    }

    fn serve(&self) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let site = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let site = site.clone();
                std::thread::spawn(move || site.answer(stream));
            }
        });
        address
    }

    fn answer(&self, mut stream: std::net::TcpStream) {
        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
        let Some(Ok(first)) = lines.next() else {
            return;
        };
        while lines
            .next()
            .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
        {}
        let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
        let file = self.files.lock().unwrap().get(&path).cloned();
        self.asked.lock().unwrap().push(path);
        let (status, body) = file.map_or((404, b"{}".to_vec()), |file| (200, file));
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(&body);
    }

    fn asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut *self.asked.lock().unwrap());
        asked.sort();
        asked
    }
}

/// The command in a project, with nothing of this machine: its home is the project.
fn licences(project: &Path, site: &str, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runix"));
    for key in ["GOMODCACHE", "GOPATH", "GOENV", "GOPRIVATE", "GONOPROXY"] {
        command.env_remove(key);
    }
    command
        .arg("licenses")
        .args(args)
        .args(["--npm-registry", site, "--pypi", site, "--deps-dev", site])
        .current_dir(project)
        .env_remove("VIRTUAL_ENV")
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", project)
        .env("NO_COLOR", "1")
        .env("GOPRIVATE", "corp.example.com,*.lan")
        .output()
        .unwrap()
}

/// The licence of each package and where it was read, or why it has none.
fn read(out: &Output) -> Vec<(String, Option<String>, String)> {
    let list: Vec<Value> =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let text = |v: &Value| v.as_str().map(str::to_owned);
    list.iter()
        .map(|p| {
            let package = text(&p["package"]).unwrap();
            (package, text(&p["license"]), text(&p["from"]).unwrap())
        })
        .collect()
}

fn is(package: &str, licence: &str, from: &str) -> (String, Option<String>, String) {
    let licence = Some(licence.to_owned()).filter(|l| !l.is_empty());
    (package.to_owned(), licence, from.to_owned())
}

#[test]
fn the_licences_of_npm_packages_whose_lockfile_does_not_say_them() {
    let dir = folder("npm");
    let site = Site::default();
    let url = site.serve();
    // As pnpm writes it: no licence in it.
    write(
        dir.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      a:\n        specifier: 1.0.0\n        version: 1.0.0\npackages:\n  '@scope/b@2.0.0':\n    resolution: {integrity: sha512-AAAA}\n  a@1.0.0:\n    resolution: {integrity: sha512-AAAA}\n  c@3.0.0:\n    resolution: {integrity: sha512-AAAA}\n  d@4.0.0:\n    resolution: {integrity: sha512-AAAA}\n  mine@1.0.0:\n    resolution: {tarball: https://npm.corp.example.com/mine-1.0.0.tgz}\nsnapshots:\n  '@scope/b@2.0.0': {}\n  a@1.0.0: {}\n  c@3.0.0: {}\n  d@4.0.0: {}\n  mine@1.0.0: {}\n",
    );
    // One installed, and one at another version than that of the lockfile.
    write(
        dir.join("node_modules/.pnpm/a@1.0.0_peer@1.0.0/node_modules/a/package.json"),
        r#"{"name":"a","version":"1.0.0","license":"ISC"}"#,
    );
    write(
        dir.join("node_modules/c/package.json"),
        r#"{"name":"c","version":"2.9.0","license":"GPL-3.0-only"}"#,
    );
    site.has("/@scope%2Fb/2.0.0", r#"{"license":"MIT OR Apache-2.0"}"#);
    site.has("/c/3.0.0", r#"{"licenses":[{"type":"MIT"}]}"#);
    let out = licences(&dir, &url, &["--json"]);
    assert_eq!(
        read(&out),
        [
            is(
                "pkg:npm/%40scope/b@2.0.0",
                "MIT OR Apache-2.0",
                "npm registry"
            ),
            is("pkg:npm/a@1.0.0", "ISC", "node_modules"),
            is("pkg:npm/c@3.0.0", "MIT", "npm registry"),
            is("pkg:npm/d@4.0.0", "", "not in the npm registry"),
            is("pkg:npm/mine@1.0.0", "", "not from the npm registry"),
        ],
        "{out:?}"
    );
    // Neither what is here, nor what is of another registry.
    assert_eq!(site.asked(), ["/@scope%2Fb/2.0.0", "/c/3.0.0", "/d/4.0.0"]);
    // A list of licences now refuses only those that have none; which may be given.
    let allow = ["--allow", "MIT,ISC"];
    let out = licences(&dir, &url, &allow);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.ends_with(", 2 refused\n"), "{text}");
    let given = [
        &allow[..],
        &[
            "--known",
            "pkg:npm/d@4.0.0=MIT",
            "--known",
            "pkg:npm/mine=ISC",
        ],
    ]
    .concat();
    let out = licences(&dir, &url, &given);
    assert!(out.status.success(), "{out:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The sources of a package, as PyPI has them.
fn sources(folder: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(gzip);
    for (name, text) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        archive
            .append_data(&mut header, format!("{folder}/{name}"), text.as_bytes())
            .unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

#[test]
fn the_licences_of_python_packages() {
    let dir = folder("python");
    let site = Site::default();
    let url = site.serve();
    let mut lock = "version = 1\nrequires-python = \">=3.12\"\n".to_owned();
    for name in ["both", "gone", "here", "named", "text", "vague"] {
        lock += &format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"1.0\"\nsource = {{ registry = \"https://pypi.org/simple\" }}\n"
        );
    }
    lock += "\n[[package]]\nname = \"mine\"\nversion = \"1.0\"\nsource = { registry = \"https://pypi.corp.example.com/simple\" }\n";
    write(dir.join("uv.lock"), &lock);
    // Installed: it names a group of licences, and its file is one of them.
    let info = dir.join(".venv/lib/python3.12/site-packages/Here-1.0.dist-info");
    write(
        info.join("METADATA"),
        "Metadata-Version: 2.4\nName: Here\nVersion: 1.0\nClassifier: License :: OSI Approved\n\nHere.\n",
    );
    write(info.join("licenses/LICENSE.txt"), MIT);
    let package = |name: &str, info: Value| {
        let urls = json!([
            { "packagetype": "bdist_wheel", "filename": "x.whl", "url": "http://127.0.0.1:1/" },
            { "packagetype": "sdist", "filename": format!("{name}-1.0.tar.gz"), "size": 9, "url": format!("{url}/files/{name}") },
        ]);
        site.has(
            &format!("/pypi/{name}/1.0/json"),
            json!({ "info": info, "urls": urls }).to_string(),
        );
    };
    let bsd = "License :: OSI Approved :: BSD License";
    package(
        "named",
        json!({ "license_expression": "Apache-2.0 OR BSD-2-Clause" }),
    );
    package("text", json!({ "license": "", "classifiers": [bsd] }));
    site.has(
        "/files/text",
        sources(
            "text-1.0",
            &[
                ("setup.py", ""),
                ("LICENSE", MIT),
                ("vendored/LICENSE", "not its own"),
            ],
        ),
    );
    package("vague", json!({ "license": "BSD", "classifiers": [bsd] }));
    site.has(
        "/files/vague",
        sources("vague-1.0", &[("LICENSE", &format!("{MIT}\nNor may it be sold to anybody who would then go and sell it again to somebody else."))]),
    );
    package(
        "both",
        json!({ "classifiers": [bsd, "License :: OSI Approved :: MIT License"] }),
    );
    site.has("/files/both", sources("both-1.0", &[("README", "")]));
    let out = licences(&dir, &url, &["--json"]);
    assert_eq!(
        read(&out),
        [
            is(
                "pkg:pypi/both@1.0",
                "",
                "only said to be `BSD License, MIT License`; no licence file"
            ),
            is("pkg:pypi/gone@1.0", "", "not on PyPI"),
            is("pkg:pypi/here@1.0", "MIT", "its licence file, installed"),
            is("pkg:pypi/mine@1.0", "", "not from PyPI"),
            is("pkg:pypi/named@1.0", "Apache-2.0 OR BSD-2-Clause", "PyPI"),
            is(
                "pkg:pypi/text@1.0",
                "MIT",
                "the licence file of its sources, on PyPI"
            ),
            is(
                "pkg:pypi/vague@1.0",
                "",
                "only said to be `BSD License`; LICENSE is no licence known here"
            ),
        ],
        "{out:?}"
    );
    let asked = site.asked().join(" ");
    assert!(
        !asked.contains("mine") && !asked.contains("here"),
        "{asked}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_licences_of_go_modules_and_a_private_one_is_not_told() {
    let dir = folder("go");
    let site = Site::default();
    let url = site.serve();
    write(
        dir.join("go.mod"),
        "module example.com/app\n\ngo 1.23\n\nrequire (\n\tcode.lan/team/tool v1.0.0\n\tcorp.example.com/secret v1.0.0\n\tgithub.com/Some/One v1.2.0\n\tgithub.com/some/two v2.0.0+incompatible\n\tgithub.com/some/three v0.1.0\n)\n",
    );
    let modules = dir.join("go/pkg/mod");
    write(modules.join("github.com/!some/!one@v1.2.0/LICENSE"), MIT);
    write(
        modules.join("corp.example.com/secret@v1.0.0/LICENSE"),
        "Ours.\n",
    );
    // Here, but its text says no more than that it is one: what deps.dev reads in it.
    write(
        modules.join("github.com/some/three@v0.1.0/COPYING"),
        "See the web.\n",
    );
    let module = |name: &str| format!("/v3/systems/go/packages/github.com%2Fsome%2F{name}");
    let two = module("two") + "/versions/v2.0.0%2Bincompatible";
    let three = module("three") + "/versions/v0.1.0";
    site.has(&two, r#"{"licenses":["MIT","Apache-2.0"]}"#);
    site.has(&three, r#"{"licenses":["non-standard"]}"#);
    let out = licences(&dir, &url, &["--json"]);
    let private = "a private module, not asked of deps.dev";
    assert_eq!(
        read(&out),
        [
            is("pkg:golang/code.lan/team/tool@v1.0.0", "", private),
            is(
                "pkg:golang/corp.example.com/secret@v1.0.0",
                "",
                "LICENSE is no licence known here"
            ),
            is(
                "pkg:golang/github.com/Some/One@v1.2.0",
                "MIT",
                "its licence file, in the module cache"
            ),
            is(
                "pkg:golang/github.com/some/three@v0.1.0",
                "",
                "COPYING is no licence known here"
            ),
            is(
                "pkg:golang/github.com/some/two@v2.0.0%2Bincompatible",
                "MIT AND Apache-2.0",
                "deps.dev"
            ),
        ],
        "{out:?}"
    );
    assert_eq!(site.asked(), [three, two]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_licence_given_is_an_expression_and_is_of_a_package() {
    let dir = folder("given");
    for (given, why) in [
        ("packaging=MIT", "PACKAGE=LICENCE"),
        ("pkg:pypi/packaging", "PACKAGE=LICENCE"),
        ("pkg:pypi/packaging=MIT or", "a licence expected at the end"),
    ] {
        let out = licences(&dir, "http://127.0.0.1:1", &["--known", given]);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(said.contains(why), "{said}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
