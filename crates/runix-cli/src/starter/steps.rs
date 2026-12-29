//! The commands of the languages whose projects say in many ways how they are installed and
//! tested: Python by its package manager, Ruby, PHP, Swift, Dart, Elixir, C and C++.

use std::path::Path;

use toml::{Table, Value};

use super::{files, locked, read, run};

/// What a job does when nothing says how the project is tested: it says so, and passes.
pub(super) fn no_test() -> String {
    run("echo \"no test found here, write the command that runs them\"")
}

/// A name as a command and YAML take it as it is.
fn plain(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && (name.bytes()).all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Where a project of Python says that it needs pytest.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pytest {
    /// With what is installed anyway.
    There,
    /// `[project.optional-dependencies]`
    Extra(String),
    /// `[dependency-groups]`
    Group(String),
    /// It is used, and no list names it.
    Unlisted,
}

/// Whether a list of requirements (`pytest>=8`, `Pytest-Cov[toml]`) names pytest, or one of
/// its plugins, that need it.
fn names_pytest(list: &Value) -> bool {
    let of = |text: &str| {
        let end = text.find(|c: char| !c.is_ascii_alphanumeric() && !"-_.".contains(c));
        let name = text[..end.unwrap_or(text.len())].to_ascii_lowercase();
        name == "pytest" || name.starts_with("pytest-")
    };
    match list {
        Value::Array(all) => all.iter().filter_map(Value::as_str).any(of),
        Value::Table(all) => all.keys().any(|name| of(name)),
        _ => false,
    }
}

fn at<'a>(table: &'a Table, path: &[&str]) -> Option<&'a Value> {
    let (last, before) = path.split_last()?;
    let mut table = table;
    for key in before {
        table = table.get(*key)?.as_table()?;
    }
    table.get(*last)
}

fn pytest(dir: &Path, project: &Table) -> Option<Pytest> {
    let in_table = |path: &[&str]| at(project, path).is_some_and(names_pytest);
    let of_poetry = at(project, &["tool", "poetry", "group"])
        .and_then(Value::as_table)
        .is_some_and(|groups| {
            (groups.values()).any(|g| g.get("dependencies").is_some_and(names_pytest))
        });
    let requirements = ["requirements.txt", "requirements-dev.txt"]
        .iter()
        .any(|f| {
            read(dir, f).is_some_and(|text| {
                let lines = text.lines().map(|l| Value::String(l.trim().to_owned()));
                names_pytest(&Value::Array(lines.collect()))
            })
        });
    let pipfile = read(dir, "Pipfile").and_then(|t| t.parse::<Table>().ok());
    let of_pipenv = pipfile.is_some_and(|p| {
        ["packages", "dev-packages"]
            .iter()
            .any(|k| p.get(*k).is_some_and(names_pytest))
    });
    if requirements
        || of_poetry
        || of_pipenv
        || in_table(&["project", "dependencies"])
        || in_table(&["tool", "poetry", "dependencies"])
        || in_table(&["tool", "poetry", "dev-dependencies"])
        || in_table(&["tool", "uv", "dev-dependencies"])
    {
        return Some(Pytest::There);
    }
    let named = |path: &[&str]| -> Option<String> {
        let lists = at(project, path)?.as_table()?;
        let found = lists
            .iter()
            .find(|(name, list)| plain(name) && names_pytest(list));
        found.map(|(name, _)| name.clone())
    };
    if let Some(group) = named(&["dependency-groups"]) {
        return Some(Pytest::Group(group));
    }
    if let Some(extra) = named(&["project", "optional-dependencies"]) {
        return Some(Pytest::Extra(extra));
    }
    let used = at(project, &["tool", "pytest"]).is_some()
        || ["pytest.ini", "conftest.py", "tests/conftest.py"]
            .iter()
            .any(|f| dir.join(f).is_file());
    used.then_some(Pytest::Unlisted)
}

/// The steps of a project of Python: with the package manager of its lockfile, installed
/// beside it, else pip in a virtual environment.
pub(super) fn python(dir: &Path) -> Vec<String> {
    let exists = |f: &str| dir.join(f).is_file();
    let project: Table = read(dir, "pyproject.toml")
        .and_then(|t| t.parse().ok())
        .unwrap_or_default();
    let tool = |name: &str| at(&project, &["tool", name]).is_some();
    let pytest = pytest(dir, &project);
    let tested = !files(dir, |name| {
        let test = name.starts_with("test") || name.ends_with("_test.py");
        test && name.ends_with(".py")
    })
    .is_empty();
    // What runs the tests, after `python -m`.
    let test = if pytest.is_some() {
        "pytest"
    } else {
        "unittest discover"
    };
    let last = |command: String| if tested { run(&command) } else { no_test() };
    let manager = if exists("uv.lock") {
        "uv"
    } else if exists("poetry.lock") {
        "poetry"
    } else if exists("pdm.lock") {
        "pdm"
    } else if exists("Pipfile") || exists("Pipfile.lock") {
        "pipenv"
    } else if tool("poetry") {
        "poetry"
    } else {
        "pip"
    };
    if manager == "pip" {
        return pip(
            dir,
            &project,
            pytest.as_ref(),
            last(format!(".venv/bin/python -m {test}")),
        );
    }
    let tool = format!(".tools/bin/{manager}");
    let mut steps = vec![
        run("python3 -m venv .tools"),
        run(&format!(".tools/bin/python -m pip install {manager}")),
    ];
    let named = match &pytest {
        // Installed with the rest: the groups of Poetry, `dev` for the others.
        Some(Pytest::Group(group)) if manager != "poetry" && group != "dev" => match manager {
            "uv" => format!(" --group {group}"),
            _ => format!(" -G {group}"),
        },
        Some(Pytest::Extra(extra)) => match manager {
            "uv" => format!(" --extra {extra}"),
            "pdm" => format!(" -G {extra}"),
            _ => format!(" --extras {extra}"),
        },
        _ => String::new(),
    };
    // Each fails when the lockfile is not that of the project any more.
    let install = match manager {
        "uv" => format!("sync --locked{named}"),
        "poetry" => format!("install --no-interaction{named}"),
        "pdm" => format!("install --check{named}"),
        _ if exists("Pipfile.lock") => "install --dev --deploy".to_owned(),
        _ => "install --dev".to_owned(),
    };
    steps.push(run(&format!("{tool} {install}")));
    // Not what it installs again by itself, without the extra.
    let of = if manager == "uv" {
        "run --no-sync"
    } else {
        "run"
    };
    if pytest == Some(Pytest::Unlisted) {
        let add = match manager {
            "uv" => format!("{tool} pip install pytest"),
            _ => format!("{tool} run python -m pip install pytest"),
        };
        steps.push(run(&add));
    }
    steps.push(last(format!("{tool} {of} python -m {test}")));
    steps
}

fn pip(dir: &Path, project: &Table, pytest: Option<&Pytest>, test: String) -> Vec<String> {
    let exists = |f: &str| dir.join(f).is_file();
    let install = |what: &str| run(&format!(".venv/bin/python -m pip install {what}"));
    let mut steps = vec![run("python3 -m venv .venv")];
    for requirements in ["requirements.txt", "requirements-dev.txt"] {
        if exists(requirements) {
            steps.push(install(&format!("-r {requirements}")));
        }
    }
    // One that only holds the settings of its tools is no package.
    let package = exists("setup.py")
        || project.contains_key("project")
        || project.contains_key("build-system");
    match pytest {
        Some(Pytest::Extra(extra)) => steps.push(install(&format!("\".[{extra}]\""))),
        _ if package => steps.push(install(".")),
        _ => {}
    }
    match pytest {
        // Since pip 25.1.
        Some(Pytest::Group(group)) => {
            steps.push(install("--upgrade pip"));
            steps.push(install(&format!("--group {group}")));
        }
        Some(Pytest::Unlisted) => steps.push(install("pytest")),
        _ => {}
    }
    steps.push(test);
    steps
}

/// A project of Ruby: its gems as the lockfile says them, RuboCop when it uses it, and its
/// tests.
pub(super) fn ruby(dir: &Path) -> Vec<String> {
    let texts: Vec<String> = ["Gemfile", "Gemfile.lock", "gems.rb", "gems.locked"]
        .iter()
        .filter_map(|f| read(dir, f))
        .collect();
    // `gem "rspec-rails"`, or `    rspec (3.13.0)`: not the words of a comment.
    let uses = |gem: &str| {
        let named = |line: &str| {
            let line = line.trim_start();
            let said = line.strip_prefix("gem").unwrap_or(line);
            let said = said.trim_start_matches([' ', '(', '"', '\'']);
            !line.starts_with('#')
                && (said.strip_prefix(gem))
                    .is_some_and(|rest| rest.starts_with(['"', '\'', ' ', '-']))
        };
        texts.iter().any(|text| text.lines().any(named))
    };
    let exists = |f: &str| dir.join(f).exists();
    let install = if exists("Gemfile.lock") || exists("gems.locked") {
        "BUNDLE_FROZEN=true bundle install"
    } else {
        "bundle install"
    };
    let mut steps = vec![run(install)];
    if uses("rubocop") {
        steps.push(run("bundle exec rubocop"));
    }
    let rakefile = ["Rakefile", "rakefile", "Rakefile.rb"]
        .iter()
        .find_map(|f| read(dir, f));
    steps.push(if exists(".rspec") || uses("rspec") {
        run("bundle exec rspec")
    } else if exists("db/schema.rb") || exists("db/structure.sql") {
        run("bin/rails db:test:prepare test")
    } else if exists("bin/rails") {
        run("bin/rails test")
    } else if rakefile.is_some_and(|text| text.contains("TestTask")) {
        run("bundle exec rake test")
    } else {
        no_test()
    });
    steps
}

/// A project of PHP: what Composer installs, its `lint` and `test` scripts, else PHPUnit or
/// Pest when it needs them.
pub(super) fn php(dir: &Path) -> Vec<String> {
    let composer: serde_json::Value = read(dir, "composer.json")
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let script = |name: &str| !composer["scripts"][name].is_null();
    let needs = |package: &str| {
        ["require", "require-dev"]
            .iter()
            .any(|list| !composer[*list][package].is_null())
    };
    let exists = |f: &str| dir.join(f).is_file();
    let mut steps = vec![run("composer install --no-interaction --prefer-dist")];
    // Laravel answers nothing without its key.
    if exists("artisan") && exists(".env.example") {
        steps.push(run("cp .env.example .env"));
        steps.push(run("php artisan key:generate"));
    }
    if script("lint") {
        steps.push(run("composer run-script lint"));
    }
    steps.push(if script("test") {
        run("composer run-script test")
    } else if needs("pestphp/pest") {
        run("vendor/bin/pest")
    } else if needs("phpunit/phpunit") {
        run("vendor/bin/phpunit")
    } else {
        no_test()
    });
    steps
}

/// A package of Swift.
pub(super) fn swift(dir: &Path) -> Vec<String> {
    let resolved = locked(dir, "Package.resolved", " --force-resolved-versions");
    let mut steps = vec![run(&format!("swift build{resolved}"))];
    steps.push(if dir.join("Tests").is_dir() {
        run(&format!("swift test{resolved}"))
    } else {
        no_test()
    });
    steps
}

/// Whether a project of Dart needs Flutter.
pub(super) fn flutter(dir: &Path) -> bool {
    let pubspec = read(dir, "pubspec.yaml").unwrap_or_default();
    (pubspec.lines()).any(|line| line.trim().replace(' ', "") == "sdk:flutter")
}

/// A package of Dart, or an application of Flutter: the steps of its checks, then those of
/// its tests.
pub(super) fn dart(dir: &Path) -> (Vec<String>, Vec<String>) {
    let tool = if flutter(dir) { "flutter" } else { "dart" };
    let frozen = locked(dir, "pubspec.lock", " --enforce-lockfile");
    let install = run(&format!("{tool} pub get{frozen}"));
    let test = if dir.join("test").is_dir() {
        run(&format!("{tool} test"))
    } else {
        no_test()
    };
    let lint = vec![
        install.clone(),
        run("dart format --output=none --set-exit-if-changed ."),
        run(&format!("{tool} analyze")),
    ];
    (lint, vec![install, test])
}

/// A project of Elixir.
pub(super) fn elixir(dir: &Path) -> Vec<String> {
    let mut steps = vec![
        run("mix local.hex --force --if-missing"),
        run("mix local.rebar --force --if-missing"),
        // Ignored by the older ones, that change it.
        run(&format!(
            "mix deps.get{}",
            locked(dir, "mix.lock", " --check-locked")
        )),
    ];
    if dir.join(".formatter.exs").is_file() {
        steps.push(run("mix format --check-formatted"));
    }
    steps.push(if dir.join("test").is_dir() {
        run("mix test")
    } else {
        no_test()
    });
    steps
}

/// A project of C or C++ that CMake builds.
pub(super) fn cmake(dir: &Path) -> Vec<String> {
    let text = read(dir, "CMakeLists.txt")
        .unwrap_or_default()
        .to_lowercase();
    let tested = text.contains("enable_testing") || text.contains("include(ctest)");
    vec![
        run("cmake -S . -B build -DCMAKE_BUILD_TYPE=Release"),
        run("cmake --build build --parallel"),
        if tested {
            run("ctest --test-dir build --output-on-failure")
        } else {
            no_test()
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commands written for a project of these files, a folder when it ends with `/`.
    fn commands(
        name: &str,
        files: &[(&str, &str)],
        steps: impl Fn(&Path) -> Vec<String>,
    ) -> String {
        let dir = std::env::temp_dir()
            .join(format!("runix-steps-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            let path = dir.join(file);
            if file.ends_with('/') {
                std::fs::create_dir_all(path).unwrap();
                continue;
            }
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let all = steps(&dir).concat().replace("        - run: ", "");
        let _ = std::fs::remove_dir_all(&dir);
        all
    }

    const TEST: (&str, &str) = ("tests/test_a.py", "");

    #[test]
    fn python_with_the_package_manager_of_its_lockfile() {
        let project = "[project]\nname = \"a\"\n";
        let extra = format!("{project}[project.optional-dependencies]\ntest = [\"pytest>=8\"]\n");
        let group = format!("{project}[dependency-groups]\nchecks = [\"ruff\", \"Pytest\"]\n");
        let of = |files: &[(&str, &str)]| {
            let files: Vec<_> = files.iter().copied().chain([TEST]).collect();
            commands("python", &files, python)
        };
        let begins = |manager: &str| {
            format!("python3 -m venv .tools\n.tools/bin/python -m pip install {manager}\n")
        };
        assert_eq!(
            of(&[("pyproject.toml", &extra), ("uv.lock", "")]),
            begins("uv")
                + ".tools/bin/uv sync --locked --extra test\n.tools/bin/uv run --no-sync python -m pytest\n"
        );
        assert_eq!(
            of(&[("pyproject.toml", &group), ("pdm.lock", "")]),
            begins("pdm")
                + ".tools/bin/pdm install --check -G checks\n.tools/bin/pdm run python -m pytest\n"
        );
        let poetry = "[tool.poetry.group.dev.dependencies]\npytest = \"*\"\n";
        let wanted = begins("poetry")
            + ".tools/bin/poetry install --no-interaction\n.tools/bin/poetry run python -m pytest\n";
        assert_eq!(
            of(&[("pyproject.toml", poetry), ("poetry.lock", "")]),
            wanted
        );
        // Its groups are those of Poetry only, with a lockfile or not.
        assert_eq!(of(&[("pyproject.toml", poetry)]), wanted);
        let pipfile = "[dev-packages]\npytest = \"*\"\n";
        assert_eq!(
            of(&[("Pipfile", pipfile), ("Pipfile.lock", "{}")]),
            begins("pipenv")
                + ".tools/bin/pipenv install --dev --deploy\n.tools/bin/pipenv run python -m pytest\n"
        );

        // With pip: what brings pytest is installed, and a file of settings is no package.
        let pip = |what: &str| format!(".venv/bin/python -m pip install {what}\n");
        let begins = "python3 -m venv .venv\n".to_owned();
        let pytest = ".venv/bin/python -m pytest\n";
        assert_eq!(
            of(&[("pyproject.toml", &extra)]),
            begins.clone() + &pip("\".[test]\"") + pytest
        );
        assert_eq!(
            of(&[("pyproject.toml", &group)]),
            begins.clone() + &pip(".") + &pip("--upgrade pip") + &pip("--group checks") + pytest
        );
        let settings = "[tool.ruff]\nline-length = 100\n";
        assert_eq!(
            of(&[
                ("pyproject.toml", settings),
                ("requirements.txt", "flask # pytest\n"),
            ]),
            begins.clone()
                + &pip("-r requirements.txt")
                + ".venv/bin/python -m unittest discover\n"
        );
        assert_eq!(
            of(&[("pytest.ini", ""), ("setup.py", "")]),
            begins + &pip(".") + &pip("pytest") + pytest
        );
        // A name that would be a command is none.
        let odd = format!("{project}[dependency-groups]\n\"a; b\" = [\"pytest\"]\n");
        assert!(!of(&[("pyproject.toml", &odd)]).contains(';'));
        let none = commands("python", &[("pyproject.toml", &extra)], python);
        assert!(
            none.ends_with(&no_test().replace("        - run: ", "")),
            "{none}"
        );
    }

    #[test]
    fn ruby_and_php() {
        let of = |files: &[(&str, &str)]| commands("ruby", files, ruby);
        assert_eq!(
            of(&[
                ("Gemfile", "gem \"rspec-rails\"\n# gem \"rubocop\"\n"),
                ("Gemfile.lock", ""),
                ("bin/rails", ""),
            ]),
            "BUNDLE_FROZEN=true bundle install\nbundle exec rspec\n"
        );
        let rails = [
            ("Gemfile", "gem 'rubocop-rails', require: false\n"),
            ("bin/rails", ""),
        ];
        let wanted = "bundle install\nbundle exec rubocop\nbin/rails test\n";
        assert_eq!(of(&rails), wanted);
        assert_eq!(
            of(&[rails[0], rails[1], ("db/schema.rb", "")]),
            wanted.replace("test\n", "db:test:prepare test\n")
        );
        let rake = ("Rakefile", "Rake::TestTask.new\n");
        assert!(of(&[("Gemfile", ""), rake]).ends_with("bundle exec rake test\n"));

        let of = |files: &[(&str, &str)]| commands("php", files, php);
        let install = "composer install --no-interaction --prefer-dist\n";
        let phpunit = r#"{ "require-dev": { "phpunit/phpunit": "^11" } }"#;
        assert_eq!(
            of(&[("composer.json", phpunit)]),
            format!("{install}vendor/bin/phpunit\n")
        );
        let laravel = r#"{ "scripts": { "test": ["@php artisan test"] } }"#;
        assert_eq!(
            of(&[
                ("composer.json", laravel),
                ("artisan", ""),
                (".env.example", "")
            ]),
            format!(
                "{install}cp .env.example .env\nphp artisan key:generate\ncomposer run-script test\n"
            )
        );
    }

    #[test]
    fn swift_dart_elixir_and_cmake() {
        let package = [("Package.resolved", "{}"), ("Tests/", "")];
        assert_eq!(
            commands("swift", &package, swift),
            "swift build --force-resolved-versions\nswift test --force-resolved-versions\n"
        );
        let pubspec = "name: a\ndependencies:\n  flutter:\n    sdk: flutter\n";
        let app = [
            ("pubspec.yaml", pubspec),
            ("pubspec.lock", ""),
            ("test/", ""),
        ];
        assert_eq!(
            commands("flutter", &app, |dir| dart(dir).1),
            "flutter pub get --enforce-lockfile\nflutter test\n"
        );
        let package = [("pubspec.yaml", "name: a\n"), ("test/", "")];
        assert_eq!(
            commands("dart", &package, |dir| dart(dir).0),
            "dart pub get\ndart format --output=none --set-exit-if-changed .\ndart analyze\n"
        );
        let app = [(".formatter.exs", ""), ("test/", "")];
        assert!(
            commands("elixir", &app, elixir)
                .ends_with("mix deps.get\nmix format --check-formatted\nmix test\n")
        );
        let project = [("CMakeLists.txt", "Include(CTest)\n")];
        assert!(commands("cmake", &project, cmake).ends_with("--output-on-failure\n"));
    }
}
