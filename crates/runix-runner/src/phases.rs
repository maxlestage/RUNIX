//! Where the time of a job goes: each of its steps timed from its log (a step starts
//! with its `$ command` line, dated by the machine, and ends where the next one starts,
//! or with the job), and told apart by what it does: downloading (a clone, a pull,
//! dependencies fetched or installed), building (compiling, packaging), testing, or
//! something else.

use runix_executor::Stream;
use serde::{Deserialize, Serialize};

use crate::protocol::Line;

/// What a step spends its time on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Download,
    Build,
    Test,
    Other,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Download => "download",
            Phase::Build => "build",
            Phase::Test => "test",
            Phase::Other => "other",
        }
    }
}

/// A step of a job, and how long it took.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTime {
    pub command: String,
    pub phase: Phase,
    pub ms: u64,
}

/// The steps of a log, timed: each from its `$ command` line to the next one, the last
/// one to `ended` (when the job ended, in milliseconds since 1970) or to the last dated
/// line. A step whose start is not dated is left out.
pub fn steps(log: &[Line], ended: Option<u64>) -> Vec<StepTime> {
    let starts: Vec<(usize, &str, u64)> = log
        .iter()
        .enumerate()
        .filter(|(_, l)| l.stream == Stream::Runix)
        .filter_map(|(i, l)| Some((i, l.text.strip_prefix("$ ")?, l.at?)))
        .collect();
    let last = log.iter().filter_map(|l| l.at).max();
    starts
        .iter()
        .enumerate()
        .map(|(n, &(_, command, start))| {
            let end = match starts.get(n + 1) {
                Some(&(_, _, next)) => next,
                None => ended.or(last).unwrap_or(start),
            };
            StepTime {
                command: command.to_owned(),
                phase: phase(command),
                ms: end.saturating_sub(start),
            }
        })
        .collect()
}

/// What a step does, by its first command that says it: `git clone` and `npm ci`
/// download, `cargo build` and `make` build, `cargo test` and `pytest` test.
pub fn phase(command: &str) -> Phase {
    command
        .split(['\n', ';', '|', '&'])
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .find_map(of_command)
        .unwrap_or(Phase::Other)
}

/// The phase of one command, if it says one.
fn of_command(command: &str) -> Option<Phase> {
    // Its words, without the variables set before it (`RUSTFLAGS=… cargo build`) nor
    // the wrappers that run it (`sudo`, `time`, `env`).
    let words: Vec<&str> = command
        .split_whitespace()
        .skip_while(|w| w.contains('=') || ["sudo", "time", "env", "exec"].contains(w))
        .collect();
    let first = *words.first()?;
    let program = first.rsplit('/').next().unwrap_or(first);
    // The first word that is not an option, after the program.
    let sub = words[1..]
        .iter()
        .copied()
        .find(|w| !w.starts_with('-'))
        .unwrap_or("");
    let script = |run: &str| {
        // `npm run build`, `yarn test`, `pnpm run test:unit`.
        let name = if run == "run" {
            words[1..]
                .iter()
                .copied()
                .filter(|w| !w.starts_with('-'))
                .nth(1)
                .unwrap_or("")
        } else {
            run
        };
        if name.starts_with("test") {
            Some(Phase::Test)
        } else if name.starts_with("build") || name == "compile" {
            Some(Phase::Build)
        } else {
            None
        }
    };
    match program {
        "checkout" | "wget" | "curl" => Some(Phase::Download),
        "git" if ["clone", "fetch", "pull", "submodule", "lfs"].contains(&sub) => {
            Some(Phase::Download)
        }
        "docker" | "podman" if sub == "pull" => Some(Phase::Download),
        "docker" | "podman" if sub == "build" => Some(Phase::Build),
        "cargo" => match sub {
            "fetch" | "install" | "vendor" => Some(Phase::Download),
            "build" | "check" | "clippy" | "doc" | "rustc" => Some(Phase::Build),
            "test" | "nextest" | "bench" | "miri" => Some(Phase::Test),
            _ => None,
        },
        "npm" | "yarn" | "pnpm" | "bun" => match sub {
            "ci" | "install" | "i" | "add" => Some(Phase::Download),
            "" if program == "yarn" => Some(Phase::Download),
            other => script(other),
        },
        "pip" | "pip3" | "poetry" | "pipenv" | "uv" | "conda"
            if ["install", "download", "sync", "lock"].contains(&sub) =>
        {
            Some(Phase::Download)
        }
        "bundle" if sub == "install" => Some(Phase::Download),
        "bundle" if sub == "exec" => words.get(2).and_then(|w| of_command(w)),
        "apt-get" | "apt" | "brew" | "apk" | "dnf" | "yum" if sub == "install" => {
            Some(Phase::Download)
        }
        "go" => match sub {
            "mod" | "get" => Some(Phase::Download),
            "build" | "install" | "vet" => Some(Phase::Build),
            "test" => Some(Phase::Test),
            _ => None,
        },
        "mvn" | "mvnw" | "gradle" | "gradlew" => {
            let goals: Vec<&str> = words[1..]
                .iter()
                .copied()
                .filter(|w| !w.starts_with('-'))
                .collect();
            if goals.iter().any(|g| g.starts_with("dependency:")) {
                Some(Phase::Download)
            } else if goals
                .iter()
                .any(|g| ["test", "verify", "check", "integrationTest"].contains(g))
            {
                Some(Phase::Test)
            } else if goals
                .iter()
                .any(|g| ["compile", "package", "install", "build", "assemble", "jar"].contains(g))
            {
                Some(Phase::Build)
            } else {
                None
            }
        }
        "make" | "ninja" => match sub {
            "test" | "check" | "tests" => Some(Phase::Test),
            _ => Some(Phase::Build),
        },
        "cmake" if words.contains(&"--build") => Some(Phase::Build),
        "cmake" => Some(Phase::Build),
        "ctest" | "pytest" | "jest" | "vitest" | "mocha" | "rspec" | "phpunit" | "tox" | "nox"
        | "tests" => Some(Phase::Test),
        "python" | "python3" if words.windows(2).any(|w| w == ["-m", "pytest"]) => {
            Some(Phase::Test)
        }
        "python" | "python3" if words.windows(2).any(|w| w == ["-m", "pip"]) => {
            Some(Phase::Download)
        }
        "tsc" | "javac" | "rustc" | "gcc" | "g++" | "cc" | "clang" | "clang++" | "webpack"
        | "vite" | "esbuild" | "xcodebuild" => Some(Phase::Build),
        "swift" | "dotnet" => match sub {
            "build" | "publish" => Some(Phase::Build),
            "test" => Some(Phase::Test),
            "restore" | "package" => Some(Phase::Download),
            _ => None,
        },
        // Its commands, by their English names or their French ones.
        "rythme" => match sub {
            "install" | "installer" | "add" | "ajouter" | "update" | "mettre-a-jour" => {
                Some(Phase::Download)
            }
            "build" | "construire" | "check" | "verifier" | "vérifier" => Some(Phase::Build),
            "test" | "tester" | "verify" | "prouver" => Some(Phase::Test),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_of_the_phase_of_its_first_command_that_says_one() {
        for (command, expected) in [
            ("checkout", Phase::Download),
            (
                "git clone https://example.org/app.git @ 0123",
                Phase::Download,
            ),
            ("docker pull rust:1", Phase::Download),
            ("cargo fetch --locked", Phase::Download),
            ("npm ci", Phase::Download),
            ("yarn", Phase::Download),
            ("pip install -r requirements.txt", Phase::Download),
            ("python -m pip install .", Phase::Download),
            ("sudo apt-get install -y libssl-dev", Phase::Download),
            ("go mod download", Phase::Download),
            ("mvn -B dependency:go-offline", Phase::Download),
            ("cargo build --release", Phase::Build),
            (
                "RUSTFLAGS=-Dwarnings cargo clippy --all-targets",
                Phase::Build,
            ),
            ("make", Phase::Build),
            ("make -j4 all", Phase::Build),
            ("npm run build", Phase::Build),
            ("./gradlew assemble", Phase::Build),
            ("docker build -t app .", Phase::Build),
            ("go build ./...", Phase::Build),
            ("cargo test --workspace", Phase::Test),
            ("cargo nextest run", Phase::Test),
            ("npm test", Phase::Test),
            ("pnpm run test:unit", Phase::Test),
            ("python3 -m pytest -q", Phase::Test),
            ("pytest", Phase::Test),
            ("go test ./...", Phase::Test),
            ("rythme install", Phase::Download),
            ("rythme check", Phase::Build),
            ("rythme build -o dist/app", Phase::Build),
            ("rythme test --format json > tests.json", Phase::Test),
            ("rythme tester", Phase::Test),
            ("rythme verify", Phase::Test),
            ("rythme src/main.ry", Phase::Other),
            ("mvn -B verify", Phase::Test),
            ("make check", Phase::Test),
            ("bundle exec rspec", Phase::Test),
            ("tests target/junit.xml", Phase::Test),
            // The first command that says one.
            ("cd app && cargo build && cargo test", Phase::Build),
            ("echo start; cargo test", Phase::Test),
            ("echo hello", Phase::Other),
            ("./deploy.sh", Phase::Other),
            ("git status", Phase::Other),
            ("", Phase::Other),
        ] {
            assert_eq!(phase(command), expected, "{command:?}");
        }
    }

    #[test]
    fn the_steps_of_a_log_are_timed_from_one_to_the_next() {
        let line = |stream, text: &str, at| Line {
            stream,
            text: text.into(),
            at,
        };
        let log = [
            line(Stream::Runix, "$ git clone repo @ abc", Some(1_000)),
            line(Stream::Runix, "Cloning…", Some(1_100)),
            line(Stream::Runix, "$ cargo build", Some(4_000)),
            line(
                Stream::Stdout,
                "$ not a step: the program's own output",
                Some(5_000),
            ),
            line(Stream::Stderr, "Compiling app", Some(9_000)),
            line(Stream::Runix, "$ cargo test", Some(10_000)),
            line(Stream::Stdout, "test result: ok", Some(12_500)),
        ];
        let timed = |ended| {
            steps(&log, ended)
                .into_iter()
                .map(|s| (s.command, s.phase, s.ms))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            timed(Some(13_000)),
            [
                ("git clone repo @ abc".into(), Phase::Download, 3_000),
                ("cargo build".into(), Phase::Build, 6_000),
                ("cargo test".into(), Phase::Test, 3_000),
            ]
        );
        // Not ended: to its last line.
        assert_eq!(timed(None)[2].2, 2_500);
        // A start that is not dated: left out.
        let undated = [line(Stream::Runix, "$ make", None)];
        assert!(steps(&undated, Some(1)).is_empty());
    }
}
