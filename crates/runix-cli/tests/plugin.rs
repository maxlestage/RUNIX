//! `runix plugin push`, `available` and `add` against `runix server`: a plugin of one
//! project put on a server, taken by another at the version it asks for, and run there.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TOKEN: &str = "plugin-test-token-0123456789";

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Stopped when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn runix(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("RUNIX_TOKEN", TOKEN)
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// The plugin `greet` of the project `dir`, at `version`, that says `word`.
fn greet(dir: &Path, version: &str, word: &str) {
    let plugin = dir.join(".runix/plugins/greet");
    std::fs::create_dir_all(plugin.join("lib")).unwrap();
    let manifest = format!(
        "name: greet\nversion: {version}\nrun: sh \"$RUNIX_PLUGIN_DIR/greet.sh\"\ninputs:\n  who:\n    required: true\n"
    );
    std::fs::write(plugin.join("plugin.yml"), manifest).unwrap();
    let script = "echo \"$(cat \"$RUNIX_PLUGIN_DIR/lib/word\") $RUNIX_INPUT_WHO\"\n";
    std::fs::write(plugin.join("greet.sh"), script).unwrap();
    std::fs::write(plugin.join("lib/word"), word).unwrap();
}

#[test]
fn a_plugin_goes_from_a_project_to_another_through_a_server() {
    let dir = folder("plugin");
    let mut server = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["server", "--listen", "127.0.0.1:0"])
            .current_dir(&dir)
            .env("NO_COLOR", "1")
            .env("RUNIX_TOKEN", TOKEN)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    // Kept open until the end: the server keeps writing to it.
    let mut output = std::io::BufReader::new(server.0.stdout.take().unwrap());
    output.read_line(&mut first).unwrap();
    let address = first
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();

    let (from, to) = (dir.join("from"), dir.join("to"));
    std::fs::create_dir_all(to.join(".runix")).unwrap();
    let push = [
        "plugin",
        "push",
        ".runix/plugins/greet",
        "--server",
        &address,
    ];
    let add = |wanted: &str, more: &[&str]| {
        let args = [&["plugin", "add", wanted, "--server", &address], more].concat();
        runix(&to, &args)
    };

    let (ok, said) = add("greet", &[]);
    assert!(!ok && said.contains("has no plugin `greet`"), "{said}");
    // Nothing is left of what did not work.
    assert!(!to.join(".runix/plugins").exists());

    for (version, word) in [("1.2.0", "Hello"), ("1.3.0", "Hi"), ("2.0.0", "Good day")] {
        greet(&from, version, word);
        let (ok, said) = runix(&from, &push);
        assert!(
            ok && said.contains(&format!("plugin greet {version}")),
            "{said}"
        );
    }
    let (ok, said) = runix(&from, &push);
    assert!(!ok && said.contains("never replaced"), "{said}");
    let (ok, said) = runix(&to, &["plugin", "available", "--server", &address]);
    assert!(ok && said.contains("greet  2.0.0, 1.3.0, 1.2.0"), "{said}");

    // The newest of those that are taken.
    let (ok, said) = add("greet@1.2", &[]);
    assert!(ok && said.contains("plugin greet 1.3.0 in"), "{said}");
    let (ok, said) = add("greet@1.2", &[]);
    assert!(ok && said.contains("1.3.0 is already in"), "{said}");
    std::fs::write(
        to.join(".runix/pipeline.yml"),
        format!(
            "jobs:\n  hello:\n    runner: {}\n    steps:\n      - checkout\n      - plugin: greet@1.3\n        with:\n          who: Ada\n",
            std::env::consts::OS
        ),
    )
    .unwrap();
    let (ok, said) = runix(&to, &["pipeline", "run"]);
    assert!(ok && said.contains("Hi Ada"), "{said}");

    // What the project changed is not lost without a word.
    std::fs::write(to.join(".runix/plugins/greet/lib/word"), "Ours").unwrap();
    let (ok, said) = add("greet", &[]);
    assert!(!ok && said.contains("--force replaces it"), "{said}");
    let word = || std::fs::read_to_string(to.join(".runix/plugins/greet/lib/word")).unwrap();
    assert_eq!(word(), "Ours");
    let (ok, said) = add("greet", &["--force"]);
    assert!(ok && said.contains("plugin greet 2.0.0 in"), "{said}");
    assert_eq!(word(), "Good day");
    let (ok, said) = add("greet@3", &[]);
    assert!(!ok && said.contains("2.0.0, 1.3.0, 1.2.0"), "{said}");

    // A package that says it is a plugin of another version.
    let kept = dir.join("runix-data/registry/generic/plugin-greet/2.0.0/greet.tar.gz");
    let (ok, said) = runix(
        &dir,
        &[
            "package",
            "push",
            "plugin-greet",
            "4.0.0",
            kept.to_str().unwrap(),
            "--server",
            &address,
        ],
    );
    assert!(ok, "{said}");
    let (ok, said) = add("greet", &["--force"]);
    assert!(!ok && said.contains("it says it is 2.0.0"), "{said}");
    assert_eq!(word(), "Good day");
    let left = std::fs::read_dir(to.join(".runix/plugins"))
        .unwrap()
        .count();
    assert_eq!(left, 1, "only the plugin");
    let _ = std::fs::remove_dir_all(&dir);
}
