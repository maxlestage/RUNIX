//! The workflow `runix init` writes: for the kind of project its files say (a
//! `Cargo.toml`, a `package.json`, a `go.mod`, a `pyproject.toml` or `requirements.txt`,
//! a `pom.xml` or a `build.gradle`, a solution or a project of .NET, a `deno.json`, a
//! `Gemfile`, a `composer.json`, a `Package.swift`, a `pubspec.yaml`, a `mix.exs`, a
//! `CMakeLists.txt`, a `rythme.toml`), with the commands of that language, and the version of the language
//! the project pins (`rust-toolchain.toml`, `.nvmrc`, `go.mod`, `.python-version`, the
//! release of a `pom.xml`, `global.json`, `.fvmrc`, `packageManager` for Bun; else `.tool-versions`)
//! as its `toolchains:`. Nothing pinned: the tools of the machine. What that tool downloads
//! is kept (`cache:`).

mod steps;

use std::path::{Path, PathBuf};

/// What a workflow is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Template {
    Rust,
    Node,
    Go,
    Python,
    Java,
    Dotnet,
    Deno,
    Ruby,
    Php,
    Swift,
    /// With Flutter too.
    Dart,
    Elixir,
    /// C and C++, with CMake.
    Cmake,
    Rythme,
    /// Any project: steps to fill in.
    Generic,
}

impl Template {
    pub fn name(self) -> &'static str {
        match self {
            Template::Rust => "rust",
            Template::Node => "node",
            Template::Go => "go",
            Template::Python => "python",
            Template::Java => "java",
            Template::Dotnet => "dotnet",
            Template::Deno => "deno",
            Template::Ruby => "ruby",
            Template::Php => "php",
            Template::Swift => "swift",
            Template::Dart => "dart",
            Template::Elixir => "elixir",
            Template::Cmake => "cmake",
            Template::Rythme => "rythme",
            Template::Generic => "generic",
        }
    }
}

/// The kinds of project the files of `dir` say, the first one first, with the file that
/// says it.
pub fn detect(dir: &Path) -> Vec<(Template, String)> {
    const SIGNS: [(Template, &[&str]); 14] = [
        (Template::Rust, &["Cargo.toml"]),
        (Template::Node, &["package.json"]),
        (Template::Go, &["go.mod"]),
        (
            Template::Python,
            &["pyproject.toml", "requirements.txt", "setup.py", "Pipfile"],
        ),
        (
            Template::Java,
            &[
                "pom.xml",
                "build.gradle",
                "build.gradle.kts",
                // Of a build whose projects are all in folders.
                "settings.gradle",
                "settings.gradle.kts",
            ],
        ),
        // Its files are named after the project.
        (Template::Dotnet, &["global.json"]),
        (Template::Deno, &["deno.json", "deno.jsonc"]),
        (Template::Ruby, &["Gemfile", "gems.rb"]),
        (Template::Php, &["composer.json"]),
        (Template::Swift, &["Package.swift"]),
        (Template::Dart, &["pubspec.yaml"]),
        (Template::Elixir, &["mix.exs"]),
        (Template::Cmake, &["CMakeLists.txt"]),
        (Template::Rythme, &["rythme.toml"]),
    ];
    let mut found: Vec<(Template, String)> = SIGNS
        .iter()
        .filter_map(|(template, files)| {
            let named = (*template == Template::Dotnet)
                .then(|| dotnet_files(dir).into_iter().next())
                .flatten();
            let known = files.iter().find(|f| dir.join(f).is_file());
            named
                .or_else(|| known.map(|f| (*f).to_owned()))
                .map(|f| (*template, f))
        })
        .collect();
    // The `package.json` of an application of Laravel, Rails, Django or Phoenix is that of
    // its pages. Not beside any `Gemfile`: React Native has one for its tools.
    let is = |template: Template| found.iter().any(|(t, _)| *t == template);
    let of_pages = is(Template::Php)
        || is(Template::Elixir)
        || (is(Template::Ruby) && dir.join("config/application.rb").is_file())
        || (is(Template::Python) && dir.join("manage.py").is_file());
    if of_pages {
        found.sort_by_key(|(t, _)| *t == Template::Node);
    }
    found
}

/// The solutions, then the projects of .NET in the folder `dir` itself: what `dotnet`
/// looks for there.
fn dotnet_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let of = |ends: &[&str]| -> Vec<String> {
        let ending = |n: &&String| ends.iter().any(|e| n.ends_with(e));
        names.iter().filter(ending).cloned().collect()
    };
    let mut found = of(&[".slnx", ".sln"]);
    found.extend(of(&[".csproj", ".fsproj", ".vbproj"]));
    found
}

/// The version of .NET its projects are for: the newest `net10.0` they name.
fn framework(dir: &Path) -> Option<String> {
    let says = |name: &str| {
        [".csproj", ".fsproj", ".vbproj"]
            .iter()
            .any(|e| name.ends_with(e))
            || name == "Directory.Build.props"
    };
    let mut newest: Option<(u32, u32)> = None;
    for path in files(dir, says) {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        // `<TargetFramework>net10.0</…>`, `<TargetFrameworks>net8.0;net10.0-windows</…>`
        for value in text.split("<TargetFramework").skip(1) {
            let Some((_, value)) = value.split_once('>') else {
                continue;
            };
            let value = value.split('<').next().unwrap_or_default();
            newest = newest.max(value.split(';').filter_map(|f| net(f.trim())).max());
        }
    }
    newest.map(|(major, minor)| format!("{major}.{minor}"))
}

/// The files of `dir` of these names, in it and in its folders, not far: enough of a
/// repository to know what it is.
fn files(dir: &Path, named: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    const FILES: usize = 4000;
    let (mut folders, mut seen, mut found) = (vec![(dir.to_path_buf(), 0)], 0, Vec::new());
    while let Some((folder, depth)) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            seen += 1;
            if seen > FILES {
                return found;
            }
            let (Ok(kind), Ok(name)) = (entry.file_type(), entry.file_name().into_string()) else {
                continue;
            };
            // What was copied there is of others.
            let others = name.starts_with('.') || ["node_modules", "venv"].contains(&&*name);
            if kind.is_dir() && depth < 3 && !others {
                folders.push((entry.path(), depth + 1));
            } else if kind.is_file() && named(&name) {
                found.push(entry.path());
            }
        }
    }
    found
}

/// An option of a command, when the project has the lockfile it is about.
fn locked(dir: &Path, lockfile: &str, option: &'static str) -> &'static str {
    if dir.join(lockfile).is_file() {
        option
    } else {
        ""
    }
}

/// The branch the others are merged in: that of the forge the project was cloned from,
/// else the one it has.
fn default_branch(dir: &Path) -> String {
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
        (out.status.success() && !text.is_empty()).then_some(text)
    };
    let of_forge = || {
        let head = git(&["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"])?;
        head.strip_prefix("origin/").map(str::to_owned)
    };
    let here = || {
        let all = git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
        let all = all.unwrap_or_default();
        let known = ["main", "master"]
            .into_iter()
            .find(|b| all.lines().any(|l| l == *b));
        match known {
            Some(branch) => Some(branch.to_owned()),
            // The only one, or the first one, before any commit.
            None if all.lines().count() <= 1 => git(&["symbolic-ref", "-q", "--short", "HEAD"]),
            None => None,
        }
    };
    let plain = |b: &String| {
        b.starts_with(|c: char| c.is_ascii_alphabetic())
            && (b.bytes()).all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
    };
    of_forge()
        .or_else(here)
        .filter(plain)
        .unwrap_or_else(|| "main".to_owned())
}

/// `net10.0` or `net10.0-windows`; not `netstandard2.0` nor `net48`.
fn net(framework: &str) -> Option<(u32, u32)> {
    let number = framework.strip_prefix("net")?.split('-').next()?;
    let (major, minor) = number.split_once('.')?;
    let major = major.parse().ok().filter(|m| *m >= 5)?;
    Some((major, minor.parse().ok()?))
}

/// The version `.tool-versions` (asdf, mise) gives a language, by the names it has there.
fn listed(dir: &Path, names: &[&str]) -> Option<String> {
    let text = read(dir, ".tool-versions")?;
    text.lines().find_map(|line| {
        let mut words = line.split('#').next()?.split_whitespace();
        let name = words.next()?;
        let said = version(words.next()?)?;
        // `flutter 3.50.4-stable`
        let said = said.strip_suffix("-stable").unwrap_or(&said).to_owned();
        let number = |v: &str| v.starts_with(|c: char| c.is_ascii_digit());
        (names.contains(&name) && number(&said)).then_some(said)
    })
}

fn read(dir: &Path, file: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(file)).ok()
}

/// A version as a toolchain takes it: `22`, `1.23`, `stable`; nothing else.
fn version(text: &str) -> Option<String> {
    let v = text.trim().trim_matches('"').trim_matches('\'');
    let v = v.strip_prefix('v').unwrap_or(v);
    let ok = !v.is_empty()
        && v.len() <= 32
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    ok.then(|| v.to_owned())
}

/// A whole version of Flutter: a channel, or a range, pins none.
fn release(text: &str) -> Option<String> {
    let said = version(text)?;
    let said = said.strip_suffix("-stable").unwrap_or(&said);
    let whole = said.split('.').count() == 3
        && (said.split('.')).all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    whole.then(|| said.to_owned())
}

/// The language of the jobs of `template` in `dir`, as `toolchains:` names it.
pub fn language(template: Template, dir: &Path) -> &'static str {
    match template {
        Template::Node if manager(dir) == "bun" => "bun",
        // It brings its own Dart.
        Template::Dart if steps::flutter(dir) => "flutter",
        _ => template.name(),
    }
}

/// The version of its language the project pins, if it does.
pub fn pinned(template: Template, dir: &Path) -> Option<String> {
    let names: &[&str] = match language(template, dir) {
        "node" => &["nodejs", "node"],
        "go" => &["golang", "go"],
        "rust" => &["rust"],
        "python" => &["python"],
        "dotnet" => &["dotnet-core", "dotnet"],
        "bun" => &["bun"],
        "deno" => &["deno"],
        "dart" => &["dart"],
        "flutter" => &["flutter"],
        "swift" => &["swift"],
        // Those of Java begin with who built it.
        _ => &[],
    };
    said(template, dir).or_else(|| listed(dir, names))
}

/// The version the own files of a language pin.
fn said(template: Template, dir: &Path) -> Option<String> {
    let first = |f: &&str| read(dir, f).and_then(|t| version(t.lines().next()?));
    match template {
        Template::Rust => {
            if let Some(toml) = read(dir, "rust-toolchain.toml") {
                return toml.lines().find_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    (key.trim() == "channel").then(|| version(value))?
                });
            }
            read(dir, "rust-toolchain").and_then(|t| version(t.lines().next()?))
        }
        Template::Node if manager(dir) == "bun" => {
            // `"packageManager": "bun@1.5.0"`, that may end with a checksum.
            let package = || -> Option<String> {
                let package: serde_json::Value =
                    serde_json::from_str(&read(dir, "package.json")?).ok()?;
                let manager = package["packageManager"].as_str()?.strip_prefix("bun@")?;
                version(manager.split('+').next()?)
            };
            package().or_else(|| first(&".bun-version"))
        }
        Template::Node => {
            if let Some(v) = [".nvmrc", ".node-version"].iter().find_map(first) {
                // `lts/*` is no version; `lts/iron` neither.
                return Some(v);
            }
            // `"engines": { "node": "22" }` or `"22.x"`: a range says no single version.
            let package: serde_json::Value =
                serde_json::from_str(&read(dir, "package.json")?).ok()?;
            let engine = package["engines"]["node"].as_str()?.trim();
            let major = engine.strip_suffix(".x").unwrap_or(engine);
            major
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| version(major))?
        }
        Template::Go => {
            // `go 1.23` or `go 1.23.4`: the line of its releases.
            let line = read(dir, "go.mod")?
                .lines()
                .find_map(|l| l.trim().strip_prefix("go ").map(str::to_owned))?;
            let parts: Vec<&str> = line.trim().split('.').collect();
            version(&parts[..parts.len().min(2)].join("."))
        }
        Template::Python => first(&".python-version"),
        Template::Dotnet => {
            let global = || -> Option<String> {
                let global: serde_json::Value =
                    serde_json::from_str(&read(dir, "global.json")?).ok()?;
                version(global["sdk"]["version"].as_str()?)
            };
            global().or_else(|| framework(dir))
        }
        Template::Dart if steps::flutter(dir) => {
            // `{ "flutter": "3.50.4" }`, of fvm; else the one version of `environment:`.
            let fvm = || -> Option<String> {
                let fvm: serde_json::Value = serde_json::from_str(&read(dir, ".fvmrc")?).ok()?;
                release(fvm["flutter"].as_str()?)
            };
            fvm().or_else(|| {
                let pubspec = read(dir, "pubspec.yaml")?;
                let inside = (pubspec.lines()).skip_while(|l| !l.starts_with("environment:"));
                inside
                    .skip(1)
                    .take_while(|l| l.is_empty() || l.starts_with([' ', '#']))
                    .find_map(|l| release(l.trim().strip_prefix("flutter:")?.split('#').next()?))
            })
        }
        Template::Deno => [".deno-version", ".dvmrc"].iter().find_map(first),
        Template::Java => {
            let pom = read(dir, "pom.xml")?;
            [
                "maven.compiler.release",
                "java.version",
                "maven.compiler.source",
            ]
            .iter()
            .find_map(|tag| {
                let start = pom.find(&format!("<{tag}>"))? + tag.len() + 2;
                let end = pom[start..].find('<')? + start;
                version(&pom[start..end])
            })
        }
        // `rythme = "5.0"`: the oldest one that runs the project, and not the last 5.0:
        // that very one, 5.0.0.
        Template::Rythme => {
            let toml = read(dir, "rythme.toml")?;
            let oldest = toml
                .lines()
                .take_while(|line| !line.trim_start().starts_with('['))
                .find_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    (key.trim() == "rythme").then(|| value.split('#').next())?
                })?;
            let oldest = version(oldest)?;
            let parts: Vec<&str> = oldest.split('.').collect();
            let numbers = |n: &&str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
            (parts.len() <= 3 && parts.iter().all(numbers))
                .then(|| format!("{oldest}{}", ".0".repeat(3 - parts.len())))
        }
        // Swiftly's; a Mac has the one of its Xcode.
        Template::Swift => first(&".swift-version"),
        Template::Ruby
        | Template::Php
        | Template::Dart
        | Template::Elixir
        | Template::Cmake
        | Template::Generic => None,
    }
}

/// The name of the project: its folder, as a name.
pub fn project_name(dir: &Path) -> String {
    let name: String = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches(['-', '.']).to_owned();
    if name.is_empty() {
        "my-project".into()
    } else {
        name
    }
}

/// Whether a program of `dir` in Rythme, its `src` or its `tests`, makes promises
/// (`requires`, `ensures`…, since Rythme 5) that `rythme verify` can look at.
fn promises(dir: &Path) -> bool {
    /// Enough of a project to know, and not the whole of a large one.
    const FILES: usize = 1000;
    let mut folders = vec![dir.join("src"), dir.join("tests")];
    let mut seen = 0;
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > FILES {
                return false;
            }
            // A link is neither: it could lead out of the project, or back to it.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|x| x == "ry") {
                let text = std::fs::read_to_string(path).unwrap_or_default();
                let promised = |line: &str| {
                    let (first, rest) = line.trim().split_once(' ').unwrap_or_default();
                    ["requires", "ensures", "invariant"].contains(&first)
                        && !rest.trim_start().starts_with('=')
                };
                if text.lines().any(promised) {
                    return true;
                }
            }
        }
    }
    false
}

/// `toolchains:` for a job, when a version is pinned.
fn toolchains(language: &str, version: Option<&str>) -> String {
    version.map_or_else(String::new, |v| {
        format!("      toolchains:\n        {language}: \"{v}\"\n")
    })
}

/// The package manager of a project of Node.js: that of its lockfile.
fn manager(dir: &Path) -> &'static str {
    let locks = [
        ("pnpm", "pnpm-lock.yaml"),
        ("yarn", "yarn.lock"),
        ("bun", "bun.lock"),
        ("bun", "bun.lockb"),
    ];
    let found = locks.iter().find(|(_, lock)| dir.join(lock).is_file());
    found.map_or("npm", |(manager, _)| manager)
}

/// The tool whose downloads its jobs keep (`cache:`).
fn cached(template: Template, dir: &Path) -> Option<&'static str> {
    Some(match template {
        Template::Rust => "cargo",
        Template::Node => manager(dir),
        Template::Go => "go",
        Template::Python => "python",
        Template::Java if dir.join("pom.xml").is_file() => "maven",
        Template::Java => "gradle",
        Template::Dotnet => "nuget",
        Template::Deno => "deno",
        Template::Ruby => "bundler",
        Template::Php => "composer",
        Template::Swift => "swift",
        Template::Rythme => "rythme",
        Template::Dart => "dart",
        Template::Elixir => "mix",
        Template::Cmake | Template::Generic => return None,
    })
}

/// A step of a job.
fn run(command: &str) -> String {
    format!("        - run: {command}\n")
}

/// The workflow of `template` for the project in `dir`.
pub fn workflow(template: Template, dir: &Path) -> String {
    let name = project_name(dir);
    let branch = default_branch(dir);
    let pin = pinned(template, dir);
    let pin = pin.as_deref();
    let cache = cached(template, dir);
    let tongue = language(template, dir);
    let exists = |f: &str| dir.join(f).is_file();
    let head = format!(
        "version: 1\nproject: {name}\npipeline:\n  name: main\n  trigger:\n    push:\n      branches: [{branch}]\n    pull_request: true\n  concurrency:\n    group: main\n    limit: 4\n  jobs:\n"
    );
    let job = |id: &str, after: Option<&str>, condition: Option<&str>, steps: &[String]| {
        let mut out = format!("    {id}:\n      runner: linux\n");
        if let Some(after) = after {
            out += &format!("      depends_on: [{after}]\n");
        }
        if let Some(condition) = condition {
            out += &format!("      if: {condition}\n");
        }
        out += &toolchains(tongue, pin);
        // What it downloads is kept from one run to the next.
        if let Some(cache) = cache {
            out += &format!("      cache: {cache}\n");
        }
        out += "      steps:\n        - checkout\n";
        for step in steps {
            out += step;
        }
        out
    };
    let main = format!("branch == \"{branch}\"");
    let main = Some(main.as_str());
    // What is built is what the lockfile says: a job that would change it fails.
    let locked = locked(dir, "Cargo.lock", " --locked");
    let body = match template {
        Template::Rust => [
            job(
                "lint",
                None,
                None,
                &[
                    run("cargo fmt --all --check"),
                    run(&format!(
                        "cargo clippy{locked} --workspace --all-targets -- -D warnings"
                    )),
                ],
            ),
            job("tests", Some("lint"), None, &[run(&format!("cargo test{locked} --workspace"))]),
            job(
                "release",
                Some("tests"),
                main,
                &[
                    run(&format!("cargo build{locked} --release")),
                    "        - artifact:\n            upload: target/release\n            name: release-build\n".into(),
                ],
            ),
        ]
        .concat(),
        Template::Node => {
            let package: serde_json::Value = read(dir, "package.json")
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            let script = |s: &str| {
                // The one `npm init` writes fails, and tests nothing.
                (package["scripts"][s].as_str()).is_some_and(|c| !c.contains("no test specified"))
            };
            let runner = manager(dir);
            let install = match runner {
                "npm" if exists("package-lock.json") => "npm ci".to_owned(),
                "npm" => "npm install".to_owned(),
                other => format!("{other} install --frozen-lockfile"),
            };
            let install = install.as_str();
            // `bun test` is its own test runner, not the script of the project.
            let test = if runner == "bun" { "run test" } else { "test" };
            let mut steps = vec![run(install)];
            if script("lint") {
                steps.push(run(&format!("{runner} run lint")));
            }
            steps.push(if script("test") {
                run(&format!("{runner} {test}"))
            } else {
                steps::no_test()
            });
            let mut out = job("tests", None, None, &steps);
            if script("build") {
                out += &job(
                    "build",
                    Some("tests"),
                    main,
                    &[run(install), run(&format!("{runner} run build"))],
                );
            }
            out
        }
        Template::Go => [
            job(
                "tests",
                None,
                None,
                &[run("go vet ./..."), run("go test ./...")],
            ),
            job("build", Some("tests"), main, &[run("go build ./...")]),
        ]
        .concat(),
        Template::Python => job("tests", None, None, &steps::python(dir)),
        Template::Java => {
            let (test, build) = if exists("pom.xml") {
                let mvn = if exists("mvnw") { "./mvnw" } else { "mvn" };
                (format!("{mvn} -B verify"), format!("{mvn} -B package -DskipTests"))
            } else {
                let gradle = if exists("gradlew") { "./gradlew" } else { "gradle" };
                (format!("{gradle} check"), format!("{gradle} assemble"))
            };
            [
                job("tests", None, None, &[run(&test)]),
                job("build", Some("tests"), main, &[run(&build)]),
            ]
            .concat()
        }
        Template::Dotnet => {
            // Several there: `dotnet` asks which one, the solution of them all.
            let files = dotnet_files(dir);
            let plain = |c: char| c.is_ascii_alphanumeric() || " ._-()".contains(c);
            let which = match files.first() {
                Some(first) if files.len() > 1 && first.chars().all(plain) => {
                    format!(" \"{first}\"")
                }
                _ => String::new(),
            };
            let of = |command: &str| run(&format!("dotnet {command}"));
            [
                job(
                    "tests",
                    None,
                    None,
                    &[
                        of(&format!("build{which}")),
                        of(&format!("test{which} --no-build")),
                    ],
                ),
                job(
                    "release",
                    Some("tests"),
                    main,
                    &[of(&format!("build{which} --configuration Release"))],
                ),
            ]
            .concat()
        }
        Template::Deno => {
            let text = ["deno.json", "deno.jsonc"].iter().find_map(|f| read(dir, f));
            let config: serde_json::Value = text
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            let task = |name: &str| !config["tasks"][name].is_null();
            let install = run(if exists("deno.lock") {
                "deno install --frozen"
            } else {
                "deno install"
            });
            let test = run(if task("test") {
                "deno task test"
            } else {
                "deno test --permit-no-files"
            });
            let lint = [run("deno fmt --check"), run("deno lint")];
            let mut out = job("lint", None, None, &lint);
            out += &job("tests", Some("lint"), None, &[install.clone(), test]);
            if task("build") {
                let build = [install, run("deno task build")];
                out += &job("build", Some("tests"), main, &build);
            }
            out
        }
        Template::Ruby => job("tests", None, None, &steps::ruby(dir)),
        Template::Php => job("tests", None, None, &steps::php(dir)),
        Template::Swift => job("tests", None, None, &steps::swift(dir)),
        Template::Elixir => job("tests", None, None, &steps::elixir(dir)),
        Template::Cmake => job("tests", None, None, &steps::cmake(dir)),
        Template::Dart => {
            let (lint, tests) = steps::dart(dir);
            job("lint", None, None, &lint) + &job("tests", Some("lint"), None, &tests)
        }
        Template::Rythme => {
            let install = || run("rythme install");
            let mut out = job(
                "lint",
                None,
                None,
                &[run("rythme fmt --check"), install(), run("rythme check")],
            );
            let mut tests = vec![install(), run("rythme test")];
            // Fails when a promise is broken; those not proved are checked by the program.
            if promises(dir) {
                tests.push(run("rythme verify"));
            }
            out += &job("tests", Some("lint"), None, &tests);
            // A package that is only used by others has no program.
            if exists("src/main.ry") {
                out += &job(
                    "build",
                    Some("tests"),
                    main,
                    &[install(), run("rythme build")],
                );
            }
            out
        }
        Template::Generic => [
            job(
                "lint",
                None,
                None,
                &[run(&format!("echo \"the checks of {name}\""))],
            ),
            job(
                "tests",
                Some("lint"),
                None,
                &[run(&format!("echo \"the tests of {name}\""))],
            ),
            job(
                "release",
                Some("tests"),
                main,
                &[run(&format!("echo \"the build of {name}\""))],
            ),
        ]
        .concat(),
    };
    head + &body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("runix-starter-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        dir
    }

    #[test]
    fn every_template_is_a_valid_workflow() {
        let dir = project("All Of Them", &[]);
        for template in [
            Template::Rust,
            Template::Node,
            Template::Go,
            Template::Python,
            Template::Java,
            Template::Dotnet,
            Template::Deno,
            Template::Ruby,
            Template::Php,
            Template::Swift,
            Template::Dart,
            Template::Elixir,
            Template::Cmake,
            Template::Rythme,
            Template::Generic,
        ] {
            let text = workflow(template, &dir);
            let parsed = runix_workflow::parse(&text)
                .unwrap_or_else(|e| panic!("{}: {e}\n{text}", template.name()));
            assert_eq!(parsed.project.as_deref(), Some("all-of-them"), "{text}");
            assert!(!text.contains("toolchains"), "{text}");
            let kept = text.matches("      cache: ").count();
            let jobs = parsed.jobs.len();
            let wanted = if cached(template, &dir).is_some() {
                jobs
            } else {
                0
            };
            assert_eq!(kept, wanted, "{text}");
        }
    }

    #[test]
    fn the_kind_of_project_and_its_version_come_from_its_files() {
        let dir = project(
            "go",
            &[(
                "go.mod",
                "module example.com/app\n\ngo 1.23.4\n\ntoolchain go1.23.5\n",
            )],
        );
        assert_eq!(detect(&dir), [(Template::Go, "go.mod".into())]);
        assert_eq!(pinned(Template::Go, &dir).as_deref(), Some("1.23"));
        let text = workflow(Template::Go, &dir);
        assert!(text.contains("toolchains:\n        go: \"1.23\""), "{text}");
        runix_workflow::parse(&text).unwrap();

        let dir = project(
            "node",
            &[
                (
                    "package.json",
                    r#"{"scripts":{"test":"node --test","build":"tsc"},"engines":{"node":">=18"}}"#,
                ),
                ("package-lock.json", "{}"),
            ],
        );
        // A range is no version.
        assert_eq!(pinned(Template::Node, &dir), None);
        std::fs::write(dir.join(".nvmrc"), "v22\n").unwrap();
        assert_eq!(pinned(Template::Node, &dir).as_deref(), Some("22"));
        let text = workflow(Template::Node, &dir);
        assert!(
            text.contains("- run: npm ci\n        - run: npm test\n"),
            "{text}"
        );
        assert!(text.contains("- run: npm run build"), "{text}");
        assert!(!text.contains("run lint"), "{text}");
        assert_eq!(runix_workflow::parse(&text).unwrap().jobs.len(), 2);
        assert!(text.contains("      cache: npm\n"), "{text}");
        std::fs::write(dir.join("bun.lock"), "{}").unwrap();
        let text = workflow(Template::Node, &dir);
        assert!(
            text.contains("- run: bun install --frozen-lockfile\n        - run: bun run test\n"),
            "{text}"
        );
        assert!(text.contains("      cache: bun\n"), "{text}");
        // The version of Node.js is not that of Bun.
        assert!(!text.contains("toolchains"), "{text}");
        let package = r#"{"packageManager":"bun@1.5.0+sha512.ab"}"#;
        std::fs::write(dir.join("package.json"), package).unwrap();
        let text = workflow(Template::Node, &dir);
        assert!(text.contains("        bun: \"1.5.0\"\n"), "{text}");

        let dir = project(
            "both",
            &[
                ("Cargo.toml", "[package]\nname = \"x\"\n"),
                ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.84\"\n"),
                (
                    "pyproject.toml",
                    "[project]\nname = \"x\"\n[project.optional-dependencies]\ntest = [\"pytest\"]\n",
                ),
                (".python-version", "3.13\n"),
            ],
        );
        assert_eq!(
            detect(&dir),
            [
                (Template::Rust, "Cargo.toml".into()),
                (Template::Python, "pyproject.toml".into())
            ]
        );
        assert_eq!(pinned(Template::Rust, &dir).as_deref(), Some("1.84"));
        assert_eq!(pinned(Template::Python, &dir).as_deref(), Some("3.13"));
        let text = workflow(Template::Python, &dir);
        assert!(
            text.contains(".venv/bin/python -m pip install \".[test]\"\n"),
            "{text}"
        );
        // No file of tests yet.
        assert!(!text.contains("-m pytest"), "{text}");
        std::fs::write(dir.join("test_x.py"), "").unwrap();
        let text = workflow(Template::Python, &dir);
        assert!(text.contains(".venv/bin/python -m pytest"), "{text}");

        // The pages of an application of another language.
        let laravel = [("package.json", "{}"), ("composer.json", "{}")];
        let kinds = |dir: &Path| -> Vec<Template> { detect(dir).iter().map(|d| d.0).collect() };
        assert_eq!(
            kinds(&project("laravel", &laravel)),
            [Template::Php, Template::Node]
        );
        let mobile = project("mobile", &[("package.json", "{}"), ("Gemfile", "")]);
        assert_eq!(kinds(&mobile), [Template::Node, Template::Ruby]);
        std::fs::create_dir(mobile.join("config")).unwrap();
        std::fs::write(mobile.join("config/application.rb"), "").unwrap();
        assert_eq!(kinds(&mobile), [Template::Ruby, Template::Node]);

        let dir = project(
            "java",
            &[(
                "pom.xml",
                "<project><properties><maven.compiler.release>21</maven.compiler.release></properties></project>",
            )],
        );
        assert_eq!(pinned(Template::Java, &dir).as_deref(), Some("21"));
        assert!(workflow(Template::Java, &dir).contains("mvn -B verify"));

        let dir = project(
            "rythme",
            &[("rythme.toml", "name = \"x\"\nversion = \"4.0.0\"\n")],
        );
        assert_eq!(detect(&dir), [(Template::Rythme, "rythme.toml".into())]);
        // The version there is that of the project.
        assert_eq!(pinned(Template::Rythme, &dir), None);
        for (said, wanted) in [
            ("rythme = \"5.0\"  # with promises", Some("5.0.0")),
            ("rythme = \"5\"", Some("5.0.0")),
            ("rythme = '4.1.0'", Some("4.1.0")),
            ("rythme = \">=5\"", None),
            ("rythme = \"5.\"", None),
            ("rythme = \"5.0.0.1\"", None),
            // A package of that name.
            ("[dependencies]\nrythme = \"5.0\"", None),
        ] {
            let toml = format!("name = \"x\"\nversion = \"0.1.0\"\n{said}\n");
            let dir = project("rythme-oldest", &[("rythme.toml", &toml)]);
            assert_eq!(pinned(Template::Rythme, &dir).as_deref(), wanted, "{said}");
        }
        let text = workflow(Template::Rythme, &dir);
        assert!(
            text.contains("- run: rythme install\n        - run: rythme test\n"),
            "{text}"
        );
        assert!(!text.contains("rythme build"), "{text}");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.ry"), "print(1)\n").unwrap();
        let text = workflow(Template::Rythme, &dir);
        assert!(text.contains("- run: rythme build\n"), "{text}");
        assert!(!text.contains("rythme verify"), "{text}");
        // A name of that word is no promise.
        let half = |line: &str| {
            let text = format!("fn half(n: Int) -> Int\n  {line}\n  n // 2\nend\n");
            std::fs::create_dir_all(dir.join("src/math")).unwrap();
            std::fs::write(dir.join("src/math/half.ry"), text).unwrap();
            workflow(Template::Rythme, &dir)
        };
        assert!(!half("requires = 3").contains("rythme verify"));
        let text = half("requires n % 2 == 0");
        assert!(
            text.contains("- run: rythme test\n        - run: rythme verify\n"),
            "{text}"
        );

        let dir = project(
            "dotnet",
            &[
                (
                    "App.csproj",
                    "<Project><PropertyGroup><TargetFrameworks>netstandard2.0;net8.0;net10.0-windows</TargetFrameworks></PropertyGroup></Project>",
                ),
                (
                    ".tool-versions",
                    "# of the team\ndotnet-core 9.0.300\nnodejs lts\ndeno 2.9.10 # and more\n",
                ),
            ],
        );
        assert_eq!(detect(&dir), [(Template::Dotnet, "App.csproj".into())]);
        assert_eq!(pinned(Template::Dotnet, &dir).as_deref(), Some("10.0"));
        let text = workflow(Template::Dotnet, &dir);
        assert!(text.contains("- run: dotnet test --no-build\n"), "{text}");
        std::fs::write(dir.join("My App.sln"), "").unwrap();
        let text = workflow(Template::Dotnet, &dir);
        assert!(
            text.contains("- run: dotnet test \"My App.sln\" --no-build\n"),
            "{text}"
        );
        runix_workflow::parse(&text).unwrap();
        let global = r#"{ "sdk": { "version": "10.0.400" } }"#;
        std::fs::write(dir.join("global.json"), global).unwrap();
        assert_eq!(pinned(Template::Dotnet, &dir).as_deref(), Some("10.0.400"));
        // What says the version of several languages is read for each.
        assert_eq!(pinned(Template::Deno, &dir).as_deref(), Some("2.9.10"));
        let write = |file: &str, text: &str| std::fs::write(dir.join(file), text).unwrap();
        write(".tool-versions", "dart 3.14.5\nflutter 3.50.1-stable\n");
        write("pubspec.yaml", "name: demo\nenvironment:\n  sdk: ^3.10.0\n");
        assert_eq!(pinned(Template::Dart, &dir).as_deref(), Some("3.14.5"));
        write(
            "pubspec.yaml",
            "name: demo\ndependencies:\n  flutter:\n    sdk: flutter\n",
        );
        assert_eq!(language(Template::Dart, &dir), "flutter");
        assert_eq!(pinned(Template::Dart, &dir).as_deref(), Some("3.50.1"));
        for (said, pin) in [("3.44.0 # ours", "3.44.0"), ("^3.44.0", "3.50.1")] {
            let of = "dependencies:\n  flutter:\n    sdk: flutter\n";
            let environment = format!("environment:\n  sdk: ^3.10.0\n  flutter: {said}\n");
            write("pubspec.yaml", &format!("name: demo\n{environment}{of}"));
            assert_eq!(pinned(Template::Dart, &dir).as_deref(), Some(pin), "{said}");
        }
        for (said, pin) in [("3.41.2", "3.41.2"), ("stable", "3.50.1")] {
            write(".fvmrc", &format!("{{ \"flutter\": \"{said}\" }}"));
            assert_eq!(pinned(Template::Dart, &dir).as_deref(), Some(pin), "{said}");
        }
        assert_eq!(pinned(Template::Node, &dir), None);
        assert_eq!(pinned(Template::Go, &dir), None);

        // What would break the YAML is no version.
        assert_eq!(version("22\"; rm -rf /"), None);
        assert_eq!(version("lts/*"), None);
        assert!(detect(&project("none", &[])).is_empty());
    }
}
