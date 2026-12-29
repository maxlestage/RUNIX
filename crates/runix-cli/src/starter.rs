//! The workflow `runix init` writes: for the kind of project its files say (a
//! `Cargo.toml`, a `package.json`, a `go.mod`, a `pyproject.toml` or `requirements.txt`,
//! a `pom.xml` or a `build.gradle`, a `rythme.toml`), with the commands of that language,
//! and the version of the language the project pins (`rust-toolchain.toml`, `.nvmrc`,
//! `go.mod`, `.python-version`, the release of a `pom.xml`) as its `toolchains:`. Nothing
//! pinned: the tools of the machine. What that tool downloads is kept (`cache:`).

use std::path::Path;

/// What a workflow is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Template {
    Rust,
    Node,
    Go,
    Python,
    Java,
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
            Template::Rythme => "rythme",
            Template::Generic => "generic",
        }
    }
}

/// The kinds of project the files of `dir` say, the first one first, with the file that
/// says it.
pub fn detect(dir: &Path) -> Vec<(Template, &'static str)> {
    const SIGNS: [(Template, &[&str]); 6] = [
        (Template::Rust, &["Cargo.toml"]),
        (Template::Node, &["package.json"]),
        (Template::Go, &["go.mod"]),
        (
            Template::Python,
            &["pyproject.toml", "requirements.txt", "setup.py"],
        ),
        (
            Template::Java,
            &["pom.xml", "build.gradle", "build.gradle.kts"],
        ),
        (Template::Rythme, &["rythme.toml"]),
    ];
    SIGNS
        .iter()
        .filter_map(|(template, files)| {
            files
                .iter()
                .find(|f| dir.join(f).is_file())
                .map(|f| (*template, *f))
        })
        .collect()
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

/// The version of its language the project pins, if it does.
pub fn pinned(template: Template, dir: &Path) -> Option<String> {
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
        Template::Node => {
            if let Some(v) = [".nvmrc", ".node-version"]
                .iter()
                .find_map(|f| read(dir, f).and_then(|t| version(t.lines().next()?)))
            {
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
        Template::Python => read(dir, ".python-version").and_then(|t| version(t.lines().next()?)),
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
        Template::Generic => None,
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
        Template::Rythme => "rythme",
        Template::Generic => return None,
    })
}

/// A step of a job.
fn run(command: &str) -> String {
    format!("        - run: {command}\n")
}

/// The workflow of `template` for the project in `dir`.
pub fn workflow(template: Template, dir: &Path) -> String {
    let name = project_name(dir);
    let pin = pinned(template, dir);
    let pin = pin.as_deref();
    let cache = cached(template, dir);
    let exists = |f: &str| dir.join(f).is_file();
    let head = format!(
        "version: 1\nproject: {name}\npipeline:\n  name: main\n  trigger:\n    push:\n      branches: [main]\n    pull_request: true\n  concurrency:\n    group: main\n    limit: 4\n  jobs:\n"
    );
    let job = |id: &str,
               after: Option<&str>,
               condition: Option<&str>,
               language: &str,
               steps: &[String]| {
        let mut out = format!("    {id}:\n      runner: linux\n");
        if let Some(after) = after {
            out += &format!("      depends_on: [{after}]\n");
        }
        if let Some(condition) = condition {
            out += &format!("      if: {condition}\n");
        }
        out += &toolchains(language, pin);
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
    let main = Some("branch == \"main\"");
    // What is built is what the lockfile says: a job that would change it fails.
    let locked = if exists("Cargo.lock") {
        " --locked"
    } else {
        ""
    };
    let body = match template {
        Template::Rust => [
            job(
                "lint",
                None,
                None,
                "rust",
                &[
                    run("cargo fmt --all --check"),
                    run(&format!(
                        "cargo clippy{locked} --workspace --all-targets -- -D warnings"
                    )),
                ],
            ),
            job("tests", Some("lint"), None, "rust", &[run(&format!("cargo test{locked} --workspace"))]),
            job(
                "release",
                Some("tests"),
                main,
                "rust",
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
            let script = |s: &str| package["scripts"][s].is_string();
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
                run("echo \"no test script in package.json yet\"")
            });
            let mut out = job("tests", None, None, "node", &steps);
            if script("build") {
                out += &job(
                    "build",
                    Some("tests"),
                    main,
                    "node",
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
                "go",
                &[run("go vet ./..."), run("go test ./...")],
            ),
            job("build", Some("tests"), main, "go", &[run("go build ./...")]),
        ]
        .concat(),
        Template::Python => {
            let mut steps = vec![run("python3 -m venv .venv")];
            let pytest = ["requirements.txt", "requirements-dev.txt", "pyproject.toml"]
                .iter()
                .any(|f| read(dir, f).is_some_and(|t| t.contains("pytest")));
            if exists("requirements.txt") {
                steps.push(run(".venv/bin/python -m pip install -r requirements.txt"));
            }
            if exists("requirements-dev.txt") {
                steps.push(run(".venv/bin/python -m pip install -r requirements-dev.txt"));
            }
            if exists("pyproject.toml") || exists("setup.py") {
                steps.push(run(".venv/bin/python -m pip install ."));
            }
            steps.push(if pytest {
                run(".venv/bin/python -m pytest")
            } else {
                run(".venv/bin/python -m unittest discover")
            });
            job("tests", None, None, "python", &steps)
        }
        Template::Java => {
            let (test, build) = if exists("pom.xml") {
                let mvn = if exists("mvnw") { "./mvnw" } else { "mvn" };
                (format!("{mvn} -B verify"), format!("{mvn} -B package -DskipTests"))
            } else {
                let gradle = if exists("gradlew") { "./gradlew" } else { "gradle" };
                (format!("{gradle} check"), format!("{gradle} assemble"))
            };
            [
                job("tests", None, None, "java", &[run(&test)]),
                job("build", Some("tests"), main, "java", &[run(&build)]),
            ]
            .concat()
        }
        Template::Rythme => {
            let install = || run("rythme install");
            let mut out = job(
                "lint",
                None,
                None,
                "rythme",
                &[run("rythme fmt --check"), install(), run("rythme check")],
            );
            let mut tests = vec![install(), run("rythme test")];
            // Fails when a promise is broken; those not proved are checked by the program.
            if promises(dir) {
                tests.push(run("rythme verify"));
            }
            out += &job("tests", Some("lint"), None, "rythme", &tests);
            // A package that is only used by others has no program.
            if exists("src/main.ry") {
                out += &job(
                    "build",
                    Some("tests"),
                    main,
                    "rythme",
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
                "",
                &[run(&format!("echo \"the checks of {name}\""))],
            ),
            job(
                "tests",
                Some("lint"),
                None,
                "",
                &[run(&format!("echo \"the tests of {name}\""))],
            ),
            job(
                "release",
                Some("tests"),
                main,
                "",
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
            let wanted = if template == Template::Generic {
                0
            } else {
                jobs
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
        assert_eq!(detect(&dir), [(Template::Go, "go.mod")]);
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
                (Template::Rust, "Cargo.toml"),
                (Template::Python, "pyproject.toml")
            ]
        );
        assert_eq!(pinned(Template::Rust, &dir).as_deref(), Some("1.84"));
        assert_eq!(pinned(Template::Python, &dir).as_deref(), Some("3.13"));
        let text = workflow(Template::Python, &dir);
        assert!(
            text.contains(".venv/bin/python -m pip install .\n"),
            "{text}"
        );
        assert!(text.contains(".venv/bin/python -m pytest"), "{text}");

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
        assert_eq!(detect(&dir), [(Template::Rythme, "rythme.toml")]);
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

        // What would break the YAML is no version.
        assert_eq!(version("22\"; rm -rf /"), None);
        assert_eq!(version("lts/*"), None);
        assert!(detect(&project("none", &[])).is_empty());
    }
}
