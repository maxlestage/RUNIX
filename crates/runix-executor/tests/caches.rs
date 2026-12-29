//! `cache: cargo`, `npm`, `python`, `maven`, `gradle`, `swift`…: each with the real tool,
//! run twice. The first run downloads; the second one, with its network cut, from a new
//! checkout and with a home that has nothing, finds all it needs. On the machine, and in
//! containers. A tool that is not here, or whose registry has too much to do, is skipped,
//! and said.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use runix_executor::{Event, Options, Outcome, Stream, docker, run};
use runix_workflow::{Context, parse, plan};

const OS: &str = std::env::consts::OS;

/// A project in a folder of its own, removed when the test ends.
struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Project {
    fn new(name: &str) -> Project {
        let dir = std::env::temp_dir().join(format!("runix-caches-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("project")).unwrap();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        Project(dir)
    }

    fn write(&self, name: &str, text: &str) -> &Project {
        let path = self.0.join("project").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self
    }

    /// Runs `workflow` in it, and gives its log; whether it passed.
    fn run(&self, workflow: &str) -> (bool, String) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let mut options = Options::new(self.0.join("project"));
        options.on_event = Arc::new(move |event| {
            if let Event::Line { stream, text, .. } = event {
                let mark = if *stream == Stream::Runix {
                    "runix: "
                } else {
                    ""
                };
                sink.lock().unwrap().push(format!("{mark}{text}"));
            }
        });
        let plan = plan(&parse(workflow).unwrap(), &Context::default());
        let report = run(&plan, &options).unwrap();
        let lines = lines.lock().unwrap().join("\n");
        (report.outcome == Outcome::Passed, lines)
    }

    /// A home with nothing in it, for the tools that keep their downloads there.
    fn home(&self) -> String {
        self.0.join("home").display().to_string()
    }
}

/// Whether `program` is here; said when it is not.
fn here(program: &str) -> bool {
    let found = Command::new(program).arg("--version").output();
    let found = found.is_ok_and(|o| o.status.success());
    if !found {
        eprintln!("skipped: no {program} on this machine");
    }
    found
}

/// A job that keeps `cache`, run with these `env` lines and steps; its network cut when
/// it is `alone`.
fn job(cache: &str, more: &str, env: &[(&str, &str)], script: &str, alone: bool) -> String {
    let mut text = format!("jobs:\n  build:\n    runner: {OS}\n    cache: {cache}\n{more}");
    if alone {
        text.push_str("    resources: { network: none }\n");
    }
    if !env.is_empty() {
        text.push_str("    env:\n");
        for (name, value) in env {
            text.push_str(&format!("      {name}: '{value}'\n"));
        }
    }
    text.push_str("    steps:\n      - checkout\n      - run: |\n          set -e\n");
    for line in script.lines() {
        text.push_str(&format!("          {line}\n"));
    }
    text
}

/// The two runs of a job: the log of the first, then of the second, whose network is
/// cut. None when that is not possible here.
fn twice(
    project: &Project,
    cache: &str,
    more: &str,
    env: &[(&str, &str)],
    script: &str,
) -> Option<(String, String)> {
    let first = downloads(project, cache, more, env, script)?;
    let (passed, second) = project.run(&job(cache, more, env, script, true));
    if second.contains("not enforced: no network") {
        eprintln!("skipped: the network is not cut on this machine");
        return None;
    }
    assert!(passed, "{first}\n---- then, alone\n{second}");
    assert!(second.contains(" restored (key "), "{second}");
    Some((first, second))
}

/// The first run of a job, that downloads and keeps: its log. None when its registry
/// does not answer.
fn downloads(
    project: &Project,
    cache: &str,
    more: &str,
    env: &[(&str, &str)],
    script: &str,
) -> Option<String> {
    let mut first = project.run(&job(cache, more, env, script, false));
    // The public registries refuse who asks too much, for a while.
    let busy = |log: &str| log.contains("429") || log.contains("Too Many Requests");
    for wait in [10, 30] {
        if first.0 || !busy(&first.1) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(wait));
        first = project.run(&job(cache, more, env, script, false));
    }
    // Maven Central says now and then that it does not have a file it has.
    for _ in 0..2 {
        if first.0 || !first.1.contains("Could not find ") {
            break;
        }
        first = project.run(&job(cache, more, env, script, false));
    }
    if !first.0 && busy(&first.1) {
        eprintln!("skipped: the registry has too much to do:\n{}", first.1);
        return None;
    }
    assert!(first.0, "{}", first.1);
    assert!(
        first.1.contains("runix: cache directories: "),
        "{}",
        first.1
    );
    assert!(first.1.contains(" kept (key "), "{}", first.1);
    Some(first.1)
}

const PACKAGE: &str = r#"{ "name": "app", "version": "1.0.0", "private": true, "license": "MIT", "dependencies": { "is-odd": "3.0.1" } }"#;

const PACKAGE_LOCK: &str = r#"{
  "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
  "packages": {
    "": { "name": "app", "version": "1.0.0", "license": "MIT", "dependencies": { "is-odd": "3.0.1" } },
    "node_modules/is-number": {
      "version": "6.0.0",
      "resolved": "https://registry.npmjs.org/is-number/-/is-number-6.0.0.tgz",
      "integrity": "sha512-Wu1VHeILBK8KAWJUAiSZQX94GmOE45Rg6/538fKwiloUu21KncEkYGPqob2oSZ5mUT73vLGrHQjKw3KMPwfDzg==",
      "engines": { "node": ">=0.10.0" }
    },
    "node_modules/is-odd": {
      "version": "3.0.1",
      "resolved": "https://registry.npmjs.org/is-odd/-/is-odd-3.0.1.tgz",
      "integrity": "sha512-CQpnWPrDwmP1+SMHXZhtLtJv90yiyVfluGsX5iNCVkrhQtU3TQHsUWPG9wkdk9Lgd5yNpAg9jQEo90CBaXgWMA==",
      "dependencies": { "is-number": "^6.0.0" },
      "engines": { "node": ">=4" }
    }
  }
}
"#;

const CARGO_TOML: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\nlicense = \"MIT\"\ndescription = \"x\"\n\n[dependencies]\nitoa = \"1\"\n";

const CARGO_LOCK: &str = r#"version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "itoa",
]

[[package]]
name = "itoa"
version = "1.0.19"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "3bd1574e617a9a6c1f8f8181bd7e841e1f20e4277607ef28945765188d6284d4"
"#;

const MAIN: &str = "fn main() { println!(\"{} apples\", itoa::Buffer::new().format(3)); }\n";

/// Where rustup is, for a job that has another home.
fn rustup() -> String {
    std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
        let home = std::env::home_dir().unwrap();
        home.join(".rustup").display().to_string()
    })
}

#[test]
fn cargo_downloads_and_builds_once() {
    if !here("cargo") {
        return;
    }
    let project = Project::new("cargo");
    // In a folder of the repository, with settings of its own.
    project
        .write("app/Cargo.toml", CARGO_TOML)
        .write("app/Cargo.lock", CARGO_LOCK)
        .write("app/src/main.rs", MAIN)
        .write(
            "app/.cargo/config.toml",
            "[alias]\nserve = \"run --locked\"\n",
        )
        .write(".gitignore", "target\n");
    let (home, rustup) = (project.home(), rustup());
    // Its words are read here without their colours, whatever the machine asks for.
    let env = [
        ("HOME", home.as_str()),
        ("RUSTUP_HOME", rustup.as_str()),
        ("CARGO_TERM_COLOR", "never"),
    ];
    let script = "cd app\ncargo serve\ncargo package --list --allow-dirty\ncd ..\ngit init --quiet .\ngit status --porcelain --ignored\necho \"cargo home $CARGO_HOME\"\n";
    let Some((first, second)) = twice(&project, "cargo", "", &env, script) else {
        return;
    };
    for said in [
        "Compiling itoa v1.0.19",
        "3 apples",
        "runix: cache cargo: CARGO_HOME in .runix-cache/cargo, app/target; key: app/Cargo.lock",
        "runix: cache directories: cargo kept (key ",
        "/.runix-cache/cargo",
    ] {
        assert!(first.contains(said), "{said}\n{first}");
    }
    assert!(second.contains("3 apples"), "{second}");
    assert!(second.contains("Finished"), "{second}");
    for never in ["Downloading", "Downloaded", "Compiling", "Updating"] {
        assert!(!second.contains(never), "{never}\n{second}");
    }
    // Neither Git nor `cargo package` sees what was downloaded.
    let seen = |log: &str| {
        log.lines()
            .filter(|l| !l.starts_with("runix: ") && !l.starts_with("cargo home "))
            .any(|l| l.contains(".runix-cache") && !l.starts_with("!! "))
    };
    assert!(first.contains("src/main.rs"), "{first}");
    assert!(!seen(&first) && !seen(&second), "{first}\n{second}");

    // The program changes, not its lockfile: only it is built, and it is kept again.
    project.write("app/src/main.rs", &MAIN.replace("apples", "pears"));
    let (passed, third) = project.run(&job("cargo", "", &env, script, true));
    assert!(passed && third.contains("3 pears"), "{third}");
    assert!(third.contains("Compiling app"), "{third}");
    assert!(!third.contains("Compiling itoa"), "{third}");
    assert!(third.contains(" kept (key "), "{third}");
}

/// A folder the workflow names itself: kept when it is in the workspace, else said.
#[test]
fn the_variables_of_the_workflow_stay_as_they_are() {
    let project = Project::new("own");
    project
        .write("Cargo.toml", CARGO_TOML)
        .write("Cargo.lock", CARGO_LOCK);
    let script = "echo \"at $CARGO_HOME, $CARGO_TARGET_DIR\"\nmkdir -p mine/registry out && echo here >> mine/registry/one\ncat mine/registry/one\n";
    let env = [("CARGO_HOME", "mine"), ("CARGO_TARGET_DIR", "out")];
    let (passed, log) = project.run(&job("cargo", "", &env, script, false));
    assert!(passed, "{log}");
    assert!(log.contains("at mine, out\n"), "{log}");
    assert!(
        log.contains("runix: cache cargo: CARGO_HOME in mine, out; key: Cargo.lock"),
        "{log}"
    );
    let (passed, log) = project.run(&job("cargo", "", &env, script, false));
    assert!(passed && log.contains("here\nhere"), "{log}");

    let elsewhere = project.home();
    let env = [("CARGO_HOME", elsewhere.as_str())];
    let (passed, log) = project.run(&job("cargo", "", &env, "echo \"at $CARGO_HOME\"\n", false));
    assert!(
        passed && log.contains(&format!("at {elsewhere}\n")),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "runix: cache cargo: CARGO_HOME is `{elsewhere}`, not a folder of the workspace: not kept"
        )),
        "{log}"
    );
    // Options are added to those of the workflow; a folder among them stays.
    let project = Project::new("options");
    project.write("pom.xml", "<project/>");
    let script = "echo \"options $MAVEN_OPTS\"\n";
    let (_, log) = project.run(&job(
        "maven",
        "",
        &[("MAVEN_OPTS", "-Xmx300m")],
        script,
        false,
    ));
    assert!(
        log.contains("options -Xmx300m -Dmaven.repo.local=/"),
        "{log}"
    );
    assert!(log.contains("/.runix-cache/maven/repository"), "{log}");
    let env = [("MAVEN_OPTS", "-Dmaven.repo.local=repo -Xmx300m")];
    let (_, log) = project.run(&job("maven", "", &env, script, false));
    assert!(
        log.contains("options -Dmaven.repo.local=repo -Xmx300m\n"),
        "{log}"
    );
    assert!(log.contains("cache maven: MAVEN_OPTS in repo, "), "{log}");
}

#[test]
fn npm_downloads_once() {
    if !here("npm") {
        return;
    }
    let project = Project::new("npm");
    project
        .write("web/package.json", PACKAGE)
        .write("web/package-lock.json", PACKAGE_LOCK)
        .write("web/.npmrc", "fund=false\n");
    let home = project.home();
    // The cache of the project is not hidden by one the registry answers for.
    let script = "cd web\nls \"$npm_config_cache\"\nnpm ci\nnode -e 'console.log(\"odd\", require(\"is-odd\")(3))'\n";
    let env = [("HOME", home.as_str())];
    let Some((first, second)) = twice(&project, "npm", "", &env, script) else {
        return;
    };
    assert!(
        first.contains(
            "runix: cache npm: npm_config_cache in .runix-cache/npm; key: web/package-lock.json"
        ),
        "{first}"
    );
    assert!(
        second.contains("_cacache") && second.contains("odd true"),
        "{second}"
    );
    // Its lockfile says all there is in it: kept once.
    assert!(second.contains(" already kept, unchanged"), "{second}");
}

/// The first job of a key may need nothing yet of its lockfile, or only some of it: what a
/// later one downloads is kept too, though its key is the same.
#[test]
fn what_is_downloaded_later_under_the_same_key_is_kept_too() {
    if !here("npm") {
        return;
    }
    let project = Project::new("later");
    project
        .write("package.json", PACKAGE)
        .write("package-lock.json", PACKAGE_LOCK);
    let home = project.home();
    let env = [("HOME", home.as_str())];
    let (passed, before) = project.run(&job("npm", "", &env, "node --version\n", false));
    assert!(passed && before.contains("npm kept (key "), "{before}");
    let script = "npm ci\nnode -e 'console.log(\"odd\", require(\"is-odd\")(3))'\n";
    // `twice` asks that the first one be kept, and that the second one needs no network.
    let Some((first, second)) = twice(&project, "npm", "", &env, script) else {
        return;
    };
    assert!(first.contains(" restored (key "), "{first}");
    assert!(second.contains("odd true"), "{second}");
    assert!(second.contains(" already kept, unchanged"), "{second}");
}

/// Two modules, the second one calling the first.
fn modules(project: &Project, method: &str) {
    let pom = |body: &str| {
        format!(
            "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion>{body}</project>\n"
        )
    };
    let parent = "<parent><groupId>t</groupId><artifactId>p</artifactId><version>1-SNAPSHOT</version></parent>";
    project
        .write("pom.xml", &pom("<groupId>t</groupId><artifactId>p</artifactId><version>1-SNAPSHOT</version><packaging>pom</packaging><modules><module>a</module><module>b</module></modules><properties><maven.compiler.source>17</maven.compiler.source><maven.compiler.target>17</maven.compiler.target></properties>"))
        .write("a/pom.xml", &pom(&format!("{parent}<artifactId>a</artifactId>")))
        .write("b/pom.xml", &pom(&format!("{parent}<artifactId>b</artifactId><dependencies><dependency><groupId>t</groupId><artifactId>a</artifactId><version>1-SNAPSHOT</version></dependency></dependencies>")))
        .write(
            "a/src/main/java/A.java",
            &format!("public class A {{ public static int {method}() {{ return 1; }} }}\n"),
        )
        .write(
            "b/src/main/java/B.java",
            "public class B { int one = A.one(); }\n",
        );
}

/// A module that `mvn install` put in the local repository is not there for the next
/// commit: it would be built against what that one no longer has, and pass.
#[test]
fn what_maven_installed_is_not_kept_for_another_commit() {
    if !here("mvn") {
        return;
    }
    let project = Project::new("modules");
    modules(&project, "one");
    let Some(first) = downloads(&project, "maven", "", &[], "mvn -B -q install\n") else {
        return;
    };
    let left = "; left out, made by the job itself: .runix-cache/maven/repository/t/a, .runix-cache/maven/repository/t/b, .runix-cache/maven/repository/t/p";
    assert!(first.contains(left), "{first}");

    modules(&project, "other");
    let (passed, second) = project.run(&job("maven", "", &[], "mvn -B -pl b compile\n", false));
    assert!(second.contains(" restored (key "), "{second}");
    assert!(!passed && second.contains("t:a:jar:1-SNAPSHOT"), "{second}");
}

/// Yarn 1 copies the packages of the project in its cache under a new name at each run:
/// none is kept, or it would grow for ever.
#[test]
fn what_yarn_copies_of_the_project_is_not_kept() {
    if !here("yarn") {
        return;
    }
    let project = Project::new("copies");
    project
        .write("package.json", r#"{ "name": "app", "version": "1.0.0", "private": true, "license": "MIT", "dependencies": { "core": "file:./core" } }"#)
        .write("yarn.lock", "# yarn lockfile v1\n\n\n\"core@file:./core\":\n  version \"1.0.0\"\n")
        .write("core/package.json", r#"{ "name": "core", "version": "1.0.0" }"#)
        .write("core/index.js", "module.exports = 'one';\n");
    let home = project.home();
    let env = [("HOME", home.as_str())];
    let script = "yarn install --frozen-lockfile\nnode -p 'require(\"core\")'\n";
    let (passed, first) = project.run(&job("yarn", "", &env, script, false));
    assert!(passed && first.contains("\none"), "{first}");
    assert!(
        first.contains("; left out, made by the job itself: .runix-cache/yarn/classic/v"),
        "{first}"
    );
    project.write("core/index.js", "module.exports = 'two';\n");
    let (passed, second) = project.run(&job("yarn", "", &env, script, false));
    assert!(passed && second.contains("\ntwo"), "{second}");
    assert!(second.contains(" already kept, unchanged"), "{second}");
}

/// An artifact of the whole workspace has not what its tools downloaded, unless it is
/// what is asked for.
#[test]
fn the_downloads_are_not_in_an_artifact_of_the_workspace() {
    let project = Project::new("artifact");
    let mut workflow = job(
        "npm",
        "",
        &[],
        "echo one > \"$npm_config_cache/one\"\necho two > two\n",
        false,
    );
    workflow.push_str("      - artifact: { upload: ., name: all }\n");
    workflow.push_str("      - artifact: { upload: .runix-cache/npm, name: npm }\n");
    let (passed, log) = project.run(&workflow);
    assert!(passed, "{log}");
    let kept = project.0.join("project/.runix/artifacts/1/build");
    assert!(kept.join("all/two").exists(), "{log}");
    assert!(!kept.join("all/.runix-cache").exists(), "{log}");
    assert!(kept.join("npm/one").exists(), "{log}");
}

/// A project that builds elsewhere than where its output is looked for: said.
#[test]
fn an_output_that_is_not_where_it_is_looked_for_is_said() {
    let project = Project::new("elsewhere");
    project
        .write("Cargo.toml", CARGO_TOML)
        .write("Cargo.lock", CARGO_LOCK)
        .write(".cargo/config.toml", "[build]\ntarget-dir = \"out\"\n");
    let (passed, log) = project.run(&job("cargo", "", &[], "mkdir out\n", false));
    assert!(passed, "{log}");
    assert!(
        log.contains("cargo kept (key ") && log.contains("); not there: target"),
        "{log}"
    );
}

#[test]
fn pnpm_and_yarn_download_once() {
    let script = |install: &str| {
        format!("cd web\n{install}\nnode -e 'console.log(\"odd\", require(\"is-odd\")(3))'\n")
    };
    if here("pnpm") {
        let project = Project::new("pnpm");
        project.write("web/package.json", PACKAGE).write(
            "web/pnpm-lock.yaml",
            "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .:\n    dependencies:\n      is-odd:\n        specifier: 3.0.1\n        version: 3.0.1\n\npackages:\n\n  is-number@6.0.0:\n    resolution: {integrity: sha512-Wu1VHeILBK8KAWJUAiSZQX94GmOE45Rg6/538fKwiloUu21KncEkYGPqob2oSZ5mUT73vLGrHQjKw3KMPwfDzg==}\n    engines: {node: '>=0.10.0'}\n\n  is-odd@3.0.1:\n    resolution: {integrity: sha512-CQpnWPrDwmP1+SMHXZhtLtJv90yiyVfluGsX5iNCVkrhQtU3TQHsUWPG9wkdk9Lgd5yNpAg9jQEo90CBaXgWMA==}\n    engines: {node: '>=4'}\n\nsnapshots:\n\n  is-number@6.0.0: {}\n\n  is-odd@3.0.1:\n    dependencies:\n      is-number: 6.0.0\n",
        );
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script = script("pnpm install --frozen-lockfile");
        if let Some((_, second)) = twice(&project, "pnpm", "", &env, &script) {
            assert!(second.contains("odd true"), "{second}");
        }
    }
    const YARN_LOCK: &str = "# yarn lockfile v1\n\n\nis-number@^6.0.0:\n  version \"6.0.0\"\n  resolved \"https://registry.yarnpkg.com/is-number/-/is-number-6.0.0.tgz#e6d15ad31fc262887cccf217ae5f9316f81b1995\"\n  integrity sha512-Wu1VHeILBK8KAWJUAiSZQX94GmOE45Rg6/538fKwiloUu21KncEkYGPqob2oSZ5mUT73vLGrHQjKw3KMPwfDzg==\n\nis-odd@3.0.1:\n  version \"3.0.1\"\n  resolved \"https://registry.yarnpkg.com/is-odd/-/is-odd-3.0.1.tgz#65101baf3727d728b66fa62f50cda7f2d3989601\"\n  integrity sha512-CQpnWPrDwmP1+SMHXZhtLtJv90yiyVfluGsX5iNCVkrhQtU3TQHsUWPG9wkdk9Lgd5yNpAg9jQEo90CBaXgWMA==\n  dependencies:\n    is-number \"^6.0.0\"\n";
    if here("yarn") {
        let project = Project::new("yarn");
        project
            .write("web/package.json", PACKAGE)
            .write("web/yarn.lock", YARN_LOCK);
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script = script("yarn install --frozen-lockfile");
        if let Some((first, second)) = twice(&project, "yarn", "", &env, &script) {
            assert!(
                first.contains("cache yarn: YARN_CACHE_FOLDER in "),
                "{first}"
            );
            assert!(second.contains("odd true"), "{second}");
        }
    }
    // Yarn 4, itself downloaded by Corepack.
    if here("corepack") {
        let project = Project::new("berry");
        let package = PACKAGE.replace(
            "\"private\": true",
            "\"private\": true, \"packageManager\": \"yarn@4.12.0\"",
        );
        project
            .write("web/package.json", &package)
            .write("web/.yarnrc.yml", "nodeLinker: node-modules\n")
            .write("web/yarn.lock", "# This file is generated by running \"yarn install\" inside your project.\n# Manual changes might be lost - proceed with caution!\n\n__metadata:\n  version: 8\n  cacheKey: 10c0\n\n\"app@workspace:.\":\n  version: 0.0.0-use.local\n  resolution: \"app@workspace:.\"\n  dependencies:\n    is-odd: \"npm:3.0.1\"\n  languageName: unknown\n  linkType: soft\n\n\"is-number@npm:^6.0.0\":\n  version: 6.0.0\n  resolution: \"is-number@npm:6.0.0\"\n  checksum: 10c0/5da4c68401529675c575878d2760d66f18eaef4b014858577f6003daf66488d7fe4eae684b1e8574e3fa1bb447c6c6c56b8491d2b4b3239da2d32e5f6f218008\n  languageName: node\n  linkType: hard\n\n\"is-odd@npm:3.0.1\":\n  version: 3.0.1\n  resolution: \"is-odd@npm:3.0.1\"\n  dependencies:\n    is-number: \"npm:^6.0.0\"\n  checksum: 10c0/89ee2e353c5a3f3bd400c79db1c307a5b3506198ee8169d521e533a9b1d8a08fc95f21a919c084e98845b4286d7ffe309778da03744dfe66c3c1763ab1a030c6\n  languageName: node\n  linkType: hard\n");
        let home = project.home();
        let env = [
            ("HOME", home.as_str()),
            ("COREPACK_ENABLE_DOWNLOAD_PROMPT", "0"),
        ];
        let script = script("corepack yarn install --immutable");
        if let Some((first, second)) = twice(&project, "yarn", "", &env, &script) {
            assert!(
                first.contains("cache yarn: YARN_GLOBAL_FOLDER in "),
                "{first}"
            );
            assert!(second.contains("odd true"), "{second}");
        }
        // Yarn 3 has its cache in the project.
        let project = Project::new("yarn3");
        let package = PACKAGE.replace(
            "\"private\": true",
            "\"private\": true, \"packageManager\": \"yarn@3.8.7\"",
        );
        project
            .write("web/package.json", &package)
            .write("web/.yarnrc.yml", "nodeLinker: node-modules\n")
            .write("web/yarn.lock", "# This file is generated by running \"yarn install\" inside your project.\n# Manual changes might be lost - proceed with caution!\n\n__metadata:\n  version: 6\n  cacheKey: 8\n\n\"app@workspace:.\":\n  version: 0.0.0-use.local\n  resolution: \"app@workspace:.\"\n  dependencies:\n    is-odd: 3.0.1\n  languageName: unknown\n  linkType: soft\n\n\"is-number@npm:^6.0.0\":\n  version: 6.0.0\n  resolution: \"is-number@npm:6.0.0\"\n  checksum: f73bfced022128b5684bf77e0266a74e5222522bbc40f81cc1e949170c774a3c14b59a208be025d2d97a9c6b79c7c45fe351ab1c2c780872464fdedde0ae067a\n  languageName: node\n  linkType: hard\n\n\"is-odd@npm:3.0.1\":\n  version: 3.0.1\n  resolution: \"is-odd@npm:3.0.1\"\n  dependencies:\n    is-number: ^6.0.0\n  checksum: 4e2b20764dd2296bafe44823d127f281c7039b37d2feaf5caffc1bf162502ef2920bcd4ad171490f371d3f15f52232c763a8ffc0b3633d4c83385fe20f3493af\n  languageName: node\n  linkType: hard\n");
        let home = project.home();
        let env = [
            ("HOME", home.as_str()),
            ("COREPACK_ENABLE_DOWNLOAD_PROMPT", "0"),
        ];
        let script = "cd web\ncorepack yarn install --immutable\nnode -e 'console.log(\"odd\", require(\"is-odd\")(3))'\n";
        if let Some((first, second)) = twice(&project, "yarn", "", &env, script) {
            let fetched = "had to be fetched";
            assert!(first.contains(fetched), "{first}");
            assert!(!second.contains(fetched), "{second}");
            assert!(second.contains("odd true"), "{second}");
        }
    }
}

#[test]
fn pip_uv_and_poetry_download_once() {
    const PYPROJECT: &str = "[project]\nname = \"app\"\nversion = \"0.1.0\"\nrequires-python = \">=3.11\"\ndependencies = [\"six==1.17.0\"]\n\n[tool.poetry]\npackage-mode = false\n";
    if here("python3") {
        let project = Project::new("pip");
        project.write("api/requirements.txt", "six==1.17.0\n");
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script = "cd api\npython3 -m venv venv\nvenv/bin/pip install -r requirements.txt\nvenv/bin/python -c 'import six; print(\"six\", six.__version__)'\n";
        if let Some((first, second)) = twice(&project, "python", "", &env, script) {
            assert!(first.contains("Downloading six-1.17.0"), "{first}");
            assert!(second.contains("Using cached six-1.17.0"), "{second}");
            assert!(second.contains("six 1.17.0"), "{second}");
        }
    }
    if here("uv") {
        let project = Project::new("uv");
        project.write("api/pyproject.toml", PYPROJECT).write("api/uv.lock", "version = 1\nrevision = 3\nrequires-python = \">=3.11\"\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\nsource = { virtual = \".\" }\ndependencies = [\n    { name = \"six\" },\n]\n\n[package.metadata]\nrequires-dist = [{ name = \"six\", specifier = \"==1.17.0\" }]\n\n[[package]]\nname = \"six\"\nversion = \"1.17.0\"\nsource = { registry = \"https://pypi.org/simple\" }\nwheels = [\n    { url = \"https://files.pythonhosted.org/packages/b7/ce/149a00dd41f10bc29e5921b496af8b574d8413afcd5e30dfa0ed46c2cc5e/six-1.17.0-py2.py3-none-any.whl\", hash = \"sha256:4721f391ed90541fddacab5acf947aa0d3dc7d27b2e1e8eda2be8970586c3274\", size = 11050, upload-time = \"2024-12-04T17:35:26.475Z\" },\n]\n");
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script =
            "cd api\nuv run --locked python -c 'import six; print(\"six\", six.__version__)'\n";
        if let Some((_, second)) = twice(&project, "python", "", &env, script) {
            assert!(second.contains("six 1.17.0"), "{second}");
        }
    }
    if here("poetry") {
        let project = Project::new("poetry");
        project.write("api/pyproject.toml", PYPROJECT).write("api/poetry.lock", "[[package]]\nname = \"six\"\nversion = \"1.17.0\"\ndescription = \"Python 2 and 3 compatibility utilities\"\noptional = false\npython-versions = \"!=3.0.*,!=3.1.*,!=3.2.*,>=2.7\"\ngroups = [\"main\"]\nfiles = [\n    {file = \"six-1.17.0-py2.py3-none-any.whl\", hash = \"sha256:4721f391ed90541fddacab5acf947aa0d3dc7d27b2e1e8eda2be8970586c3274\"},\n    {file = \"six-1.17.0.tar.gz\", hash = \"sha256:ff70335d468e7eb6ec65b95b99d3a2836546063f63acc5171de367e834932a81\"},\n]\n\n[metadata]\nlock-version = \"2.1\"\npython-versions = \">=3.11\"\ncontent-hash = \"25431c519bead7219de2d8ce91a7815d2ff50e778a840fb7b6cdce54e03b0490\"\n");
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script = "cd api\npoetry install --no-interaction\npoetry run python -c 'import six; print(\"six\", six.__version__)'\n";
        if let Some((_, second)) = twice(&project, "python", "", &env, script) {
            // Installed again, from what was downloaded: its environments are not kept.
            assert!(second.contains("Installing six"), "{second}");
            assert!(second.contains("six 1.17.0"), "{second}");
        }
    }
}

/// The projects are those the tools locked.
#[test]
fn pdm_and_pipenv_download_once() {
    const PDM: &str = "[project]\nname = \"app\"\nversion = \"0.1.0\"\nrequires-python = \">=3.11\"\ndependencies = [\"six==1.17.0\"]\n";
    const PDM_LOCK: &str = r#"# This file is @generated by PDM.
# It is not intended for manual editing.

[metadata]
groups = ["default"]
strategy = ["inherit_metadata"]
lock_version = "4.6.0"
content_hash = "sha256:66e0c65cf221928e1f892130d17953323d14d993d0ec1a80d60a5aa88bfe9c03"

[[metadata.targets]]
requires_python = ">=3.11"

[[package]]
name = "six"
version = "1.17.0"
requires_python = "!=3.0.*,!=3.1.*,!=3.2.*,>=2.7"
summary = "Python 2 and 3 compatibility utilities"
groups = ["default"]
files = [
    {file = "six-1.17.0-py2.py3-none-any.whl", hash = "sha256:4721f391ed90541fddacab5acf947aa0d3dc7d27b2e1e8eda2be8970586c3274"},
    {file = "six-1.17.0.tar.gz", hash = "sha256:ff70335d468e7eb6ec65b95b99d3a2836546063f63acc5171de367e834932a81"},
]
"#;
    const PIPFILE: &str = "[[source]]\nurl = \"https://pypi.org/simple\"\nverify_ssl = true\nname = \"pypi\"\n\n[packages]\nsix = \"==1.17.0\"\n";
    const PIPFILE_LOCK: &str = r#"{
    "_meta": {
        "hash": {
            "sha256": "84c2e21771457e7e60048cd7d81874d5f8210db4c93d03494250d6e942ed338c"
        },
        "pipfile-spec": 6,
        "requires": {},
        "sources": [
            {
                "name": "pypi",
                "url": "https://pypi.org/simple",
                "verify_ssl": true
            }
        ]
    },
    "default": {
        "six": {
            "hashes": [
                "sha256:4721f391ed90541fddacab5acf947aa0d3dc7d27b2e1e8eda2be8970586c3274",
                "sha256:ff70335d468e7eb6ec65b95b99d3a2836546063f63acc5171de367e834932a81"
            ],
            "index": "pypi",
            "markers": "python_version >= '2.7' and python_version != '3.0' and python_version != '3.1' and python_version != '3.2'",
            "version": "==1.17.0"
        }
    },
    "develop": {}
}
"#;
    for (tool, files, install) in [
        (
            "pdm",
            [("api/pyproject.toml", PDM), ("api/pdm.lock", PDM_LOCK)],
            "pdm config check_update false\npdm install --frozen-lockfile --no-self",
        ),
        (
            "pipenv",
            [("api/Pipfile", PIPFILE), ("api/Pipfile.lock", PIPFILE_LOCK)],
            "pipenv sync",
        ),
    ] {
        if !here(tool) {
            continue;
        }
        let project = Project::new(tool);
        for (file, text) in files {
            project.write(file, text);
        }
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script = format!(
            "cd api\n{install}\n{tool} run python -c 'import six; print(\"six\", six.__version__)'\n"
        );
        if let Some((_, second)) = twice(&project, "python", "", &env, &script) {
            assert!(second.contains("six 1.17.0"), "{second}");
        }
    }
}

const JAVA: &str =
    "public class App { public static void main(String[] a) { System.out.println(\"hello\"); } }\n";

#[test]
fn maven_and_gradle_download_once() {
    if here("mvn") {
        let project = Project::new("maven");
        project.write("svc/src/main/java/App.java", JAVA).write("svc/pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><groupId>t</groupId><artifactId>app</artifactId><version>1</version><properties><maven.compiler.source>17</maven.compiler.source><maven.compiler.target>17</maven.compiler.target></properties></project>\n");
        let script = "cd svc\nmvn -B compile\njava -cp target/classes App\n";
        if let Some((first, second)) = twice(&project, "maven", "", &[], script) {
            assert!(first.contains("Downloaded from central"), "{first}");
            assert!(!second.contains("Download"), "{second}");
            assert!(second.contains("BUILD SUCCESS"), "{second}");
            assert!(second.contains("\nhello"), "{second}");
        }
    }
    if here("gradle") {
        let project = Project::new("gradle");
        project
            .write("svc/src/main/java/App.java", JAVA)
            .write("svc/settings.gradle", "rootProject.name = 'app'\n")
            .write("svc/build.gradle", "plugins { id 'java' }\nrepositories { mavenCentral() }\ndependencies { implementation 'commons-codec:commons-codec:1.17.1' }\n");
        // It speaks to itself through a loopback, which a job whose network is cut has
        // not on every machine: what it downloads is read in its log, and `--offline` has
        // it fail rather than download.
        let script = |offline: &str| {
            format!(
                "echo \"in $(pwd)\"\ncd svc\ngradle --console=plain --info {offline} build\nls build/libs\n"
            )
        };
        if let Some(first) = downloads(&project, "gradle", "", &[], &script("")) {
            assert!(first.contains("Downloading https://"), "{first}");
            let again = job("gradle", "", &[], &script("--offline"), false);
            let (passed, second) = project.run(&again);
            assert!(passed, "{second}");
            assert!(second.contains(" restored (key "), "{second}");
            assert!(!second.contains("Downloading http"), "{second}");
            assert!(second.contains("BUILD SUCCESSFUL"), "{second}");
            assert!(second.contains("app.jar"), "{second}");
            // Nothing it left running writes in a workspace that is removed.
            let place = second.lines().find_map(|l| l.strip_prefix("in ")).unwrap();
            let listed = Command::new("ps").args(["-A", "-o", "args="]).output();
            let listed = String::from_utf8_lossy(&listed.unwrap().stdout).into_owned();
            let daemon = |l: &&str| l.contains("GradleDaemon") && l.contains(place);
            assert_eq!(listed.lines().find(daemon), None);
            assert!(!Path::new(place).exists(), "{place}");
        }
    }
}

#[test]
fn swift_downloads_once_wherever_its_workspace_is() {
    if !here("swift") || !here("git") {
        return;
    }
    let project = Project::new("swift");
    project
        .write("app/Package.swift", "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(name: \"App\", dependencies: [.package(url: \"https://github.com/apple/swift-log.git\", exact: \"1.6.1\")], targets: [.executableTarget(name: \"App\", dependencies: [.product(name: \"Logging\", package: \"swift-log\")])])\n")
        .write("app/Sources/App/main.swift", "import Logging\nlet level = Logger.Level.info\nprint(\"level \\(level)\")\n");
    let home = project.home();
    let env = [("HOME", home.as_str())];
    let script =
        "echo \"at $(pwd)\"\ncd app\nswift run\nrm -rf \"$HOME/.cache\" \"$HOME/Library/Caches\"\n";
    let Some((first, second)) = twice(&project, "swift", "", &env, script) else {
        return;
    };
    assert!(
        first.contains("runix: cache swift: app/.build; key: no lockfile in the project"),
        "{first}"
    );
    assert!(second.contains("level info"), "{second}");
    // What was built is still there.
    assert!(first.contains("Logging"), "{first}");
    assert!(!second.contains("Compiling Logging"), "{second}");

    // Its place taken by another: what it built is not put back, what it downloaded is.
    let at = second.lines().find_map(|l| l.strip_prefix("at ")).unwrap();
    std::fs::create_dir(at).unwrap();
    let (passed, third) = project.run(&job("swift", "", &env, script, true));
    let _ = std::fs::remove_dir(at);
    assert!(passed, "{third}");
    assert!(!third.contains(&format!("at {at}\n")), "{third}");
    assert!(
        third.contains(&format!(
            "; made in {at}: only what was downloaded is put back in app/.build)"
        )),
        "{third}"
    );
    assert!(third.contains("level info"), "{third}");
}

fn docker_runs() -> bool {
    match docker::available() {
        Ok(()) => true,
        Err(e) => {
            assert!(
                std::env::var_os("RUNIX_REQUIRE_ISOLATION").is_none(),
                "RUNIX_REQUIRE_ISOLATION: it must run here, but: Docker: {e}"
            );
            eprintln!("skipped: Docker: {e}");
            false
        }
    }
}

/// The authorities this machine trusts, when a variable names them: a network that has
/// its own is the one of its containers too.
fn authorities(project: &Project, variable: &str) -> Vec<(String, String)> {
    let Some(file) = std::env::var_os(variable) else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(Path::new(&file)) else {
        return Vec::new();
    };
    project.write("authorities.pem", &text);
    vec![(variable.to_owned(), "/workspace/authorities.pem".to_owned())]
}

fn borrowed(env: &[(String, String)]) -> Vec<(&str, &str)> {
    env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

#[test]
fn npm_and_cargo_download_once_in_containers() {
    if !docker_runs() {
        return;
    }
    // As the user of an image that is not root.
    let project = Project::new("boxed-npm");
    project
        .write("web/package.json", PACKAGE)
        .write("web/package-lock.json", PACKAGE_LOCK);
    let mut env = authorities(&project, "NODE_EXTRA_CA_CERTS");
    env.push(("NPM_CONFIG_UPDATE_NOTIFIER".into(), "false".into()));
    let script = "cd web\nnpm ci\nnode -e 'console.log(\"odd\", require(\"is-odd\")(3))'\n";
    let image = "    container: node:22-alpine\n";
    if let Some((_, second)) = twice(&project, "npm", image, &borrowed(&env), script) {
        assert!(second.contains("odd true"), "{second}");
        assert!(second.contains("--network none"), "{second}");
    }

    let project = Project::new("boxed-cargo");
    project
        .write("app/Cargo.toml", CARGO_TOML)
        .write("app/Cargo.lock", CARGO_LOCK)
        .write("app/src/main.rs", MAIN);
    let env = authorities(&project, "CARGO_HTTP_CAINFO");
    let env = borrowed(&env);
    let script = "cd app\ncargo run --locked\necho \"installs in $CARGO_INSTALL_ROOT\"\n";
    let image = "    container: rust:1-alpine\n";
    let Some((first, second)) = twice(&project, "cargo", image, &env, script) else {
        return;
    };
    assert!(first.contains("Compiling itoa v1.0.19"), "{first}");
    // What it installs is still found, in the `PATH` of the image.
    assert!(first.contains("installs in /usr/local/cargo\n"), "{first}");
    assert!(second.contains("3 apples"), "{second}");
    assert!(
        second.contains("files of the project as when they were kept: their dates too"),
        "{second}"
    );
    for never in ["Downloading", "Compiling", "Updating"] {
        assert!(!second.contains(never), "{never}\n{second}");
    }
    // A step that changes the program before it is built: what it built is not taken for
    // that of the program as it is in the project.
    let changed = "cd app\nsed -i s/apples/plums/ src/main.rs\ncargo run --locked\n";
    let (passed, log) = project.run(&job("cargo", image, &env, changed, true));
    assert!(passed && log.contains("3 plums"), "{log}");
    let (passed, log) = project.run(&job("cargo", image, &env, script, true));
    assert!(passed && log.contains("3 apples"), "{log}");
}

/// Go has two folders: the modules it downloaded, and what it built of them.
#[test]
fn go_downloads_and_builds_once() {
    if !Command::new("go")
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipped: no go on this machine");
        return;
    }
    let project = Project::new("go");
    project
        .write(
            "api/go.mod",
            "module example.org/app\n\ngo 1.21\n\nrequire rsc.io/quote/v4 v4.0.1\n",
        )
        .write("api/main.go", "package main\n\nimport (\n\t\"fmt\"\n\n\t\"rsc.io/quote/v4\"\n)\n\nfunc main() { fmt.Println(quote.Go()) }\n");
    let home = project.home();
    let env = [("HOME", home.as_str()), ("GOFLAGS", "-mod=mod")];
    let script = "cd api\ngo build -x -o app . 2> said || { cat said; exit 1; }\necho \"compiled $(grep -c '/compile ' said || true)\"\ngrep -c 'get https' said || true\n./app\n";
    let Some((first, second)) = twice(&project, "go", "", &env, script) else {
        return;
    };
    assert!(
        first.contains("runix: cache go: GOMODCACHE in .runix-cache/go/mod, GOCACHE in .runix-cache/go/build; key: api/go.mod"),
        "{first}"
    );
    let wise = "Don't communicate by sharing memory";
    assert!(first.contains(wise) && second.contains(wise), "{second}");
    assert!(!first.contains("compiled 0"), "{first}");
    assert!(second.contains("compiled 0"), "{second}");
}

const GEMFILE_LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    rack (3.1.12)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  rack (= 3.1.12)\n";

const COMPOSER_LOCK: &str = r#"{
    "content-hash": "none",
    "packages": [{
        "name": "psr/log",
        "version": "3.0.2",
        "dist": {
            "type": "zip",
            "url": "https://codeload.github.com/php-fig/log/legacy.zip/f16e1d5863e37f8d8c2a01719f5b34baa2b714d3",
            "reference": "f16e1d5863e37f8d8c2a01719f5b34baa2b714d3"
        },
        "require": { "php": ">=8.0.0" },
        "type": "library",
        "autoload": { "psr-4": { "Psr\\Log\\": "src" } }
    }],
    "packages-dev": [],
    "aliases": [],
    "minimum-stability": "stable",
    "stability-flags": {},
    "prefer-stable": false,
    "prefer-lowest": false,
    "platform": {},
    "platform-dev": {}
}
"#;

const DENO_LOCK: &str = r#"{
  "version": "5",
  "specifiers": {
    "jsr:@std/assert@1.0.10": "1.0.10",
    "jsr:@std/internal@^1.0.5": "1.0.14",
    "npm:is-odd@3.0.1": "3.0.1"
  },
  "jsr": {
    "@std/assert@1.0.10": {
      "integrity": "59b5cbac5bd55459a19045d95cc7c2ff787b4f8527c0dd195078ff6f9481fbb3",
      "dependencies": [
        "jsr:@std/internal"
      ]
    },
    "@std/internal@1.0.14": {
      "integrity": "291516b3d4c35024d6ffbc0a9df5bf4c64116e05b50012cf846710152d2ffdf7"
    }
  },
  "npm": {
    "is-number@6.0.0": {
      "integrity": "sha512-Wu1VHeILBK8KAWJUAiSZQX94GmOE45Rg6/538fKwiloUu21KncEkYGPqob2oSZ5mUT73vLGrHQjKw3KMPwfDzg=="
    },
    "is-odd@3.0.1": {
      "integrity": "sha512-CQpnWPrDwmP1+SMHXZhtLtJv90yiyVfluGsX5iNCVkrhQtU3TQHsUWPG9wkdk9Lgd5yNpAg9jQEo90CBaXgWMA==",
      "dependencies": [
        "is-number"
      ]
    }
  },
  "workspace": {
    "dependencies": [
      "jsr:@std/assert@1.0.10",
      "npm:is-odd@3.0.1"
    ]
  }
}
"#;

#[test]
fn bundler_composer_and_bun_download_once() {
    if here("bundle") {
        let project = Project::new("bundler");
        project
            .write(
                "api/Gemfile",
                "source 'https://rubygems.org'\ngem 'rack', '3.1.12'\n",
            )
            .write("api/Gemfile.lock", GEMFILE_LOCK);
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script = "cd api\nbundle install\nbundle exec ruby -e 'require \"rack\"; puts \"rack #{Rack.release}\"'\n";
        if let Some((first, second)) = twice(&project, "bundler", "", &env, script) {
            assert!(first.contains("Installing rack 3.1.12"), "{first}");
            assert!(second.contains("rack 3.1.12"), "{second}");
            assert!(!second.contains("Installing rack"), "{second}");
        }
    }
    if here("bun") {
        let project = Project::new("bun");
        project
            .write("web/package.json", PACKAGE)
            .write("web/bun.lock", "{\n  \"lockfileVersion\": 1,\n  \"workspaces\": {\n    \"\": {\n      \"name\": \"app\",\n      \"dependencies\": {\n        \"is-odd\": \"3.0.1\",\n      },\n    },\n  },\n  \"packages\": {\n    \"is-number\": [\"is-number@6.0.0\", \"\", {}, \"sha512-Wu1VHeILBK8KAWJUAiSZQX94GmOE45Rg6/538fKwiloUu21KncEkYGPqob2oSZ5mUT73vLGrHQjKw3KMPwfDzg==\"],\n\n    \"is-odd\": [\"is-odd@3.0.1\", \"\", { \"dependencies\": { \"is-number\": \"^6.0.0\" } }, \"sha512-CQpnWPrDwmP1+SMHXZhtLtJv90yiyVfluGsX5iNCVkrhQtU3TQHsUWPG9wkdk9Lgd5yNpAg9jQEo90CBaXgWMA==\"],\n  }\n}\n");
        let home = project.home();
        let env = [("HOME", home.as_str())];
        let script = "cd web\nbun install --frozen-lockfile\nbun -e 'console.log(\"odd\", require(\"is-odd\")(3))'\n";
        if let Some((_, second)) = twice(&project, "bun", "", &env, script) {
            assert!(second.contains("odd true"), "{second}");
        }
    }
    if here("composer") {
        let project = Project::new("composer");
        project
            .write(
                "api/composer.json",
                r#"{ "name": "t/app", "require": { "psr/log": "3.0.2" } }"#,
            )
            .write("api/composer.lock", COMPOSER_LOCK);
        let home = project.home();
        let env = [("HOME", home.as_str()), ("COMPOSER_ALLOW_SUPERUSER", "1")];
        let script = "cd api\ncomposer install --no-interaction --prefer-dist --no-progress\nls vendor/psr/log/src/LoggerInterface.php\n";
        if let Some((_, second)) = twice(&project, "composer", "", &env, script) {
            assert!(second.contains("LoggerInterface.php"), "{second}");
        }
    }
}

/// With the Deno RUNIX installs, as `deno` is seldom on a machine.
#[test]
fn deno_downloads_once() {
    let project = Project::new("deno");
    project
        .write(
            "web/deno.json",
            r#"{ "imports": { "@std/assert": "jsr:@std/assert@1.0.10", "is-odd": "npm:is-odd@3.0.1" } }"#,
        )
        .write("web/deno.lock", DENO_LOCK)
        .write(
            "web/odd_test.ts",
            "import { assertEquals } from \"@std/assert\";\nimport isOdd from \"is-odd\";\nDeno.test(\"odd\", () => assertEquals(isOdd(3), true));\n",
        );
    let deno = runix_toolchains::ensure(&project.0.join("tools"), "deno", "2.9.10").unwrap();
    let deno = deno.bin.join("deno");
    let home = project.home();
    let env = [("HOME", home.as_str()), ("NO_COLOR", "1")];
    let deno = deno.display();
    let script = format!(
        "cd web\nls \"$DENO_DIR\"\n{deno} install --frozen\n{deno} test --frozen --cached-only\n"
    );
    if let Some((first, second)) = twice(&project, "deno", "", &env, &script) {
        assert!(
            first.contains("runix: cache deno: DENO_DIR in .runix-cache/deno; key: web/deno.lock"),
            "{first}"
        );
        assert!(second.contains("ok | 1 passed"), "{second}");
        // What it computed of the project is not kept.
        assert!(
            second.contains("npm\n") && !second.contains("gen\n"),
            "{second}"
        );
    }
}

/// With the Dart RUNIX installs.
#[test]
fn dart_downloads_once() {
    let project = Project::new("dart");
    project
        .write(
            "app/pubspec.yaml",
            "name: app\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  path: 1.9.1\n",
        )
        .write(
            "app/bin/app.dart",
            "import 'package:path/path.dart' as p;\nvoid main() => print(p.join('a', 'b'));\n",
        );
    let home = project.home();
    let env = [("HOME", home.as_str())];
    let dart = runix_toolchains::ensure(&project.0.join("tools"), "dart", "3.14.5").unwrap();
    let dart = dart.bin.join("dart");
    let dart = dart.display();
    let script = format!(
        "cd app\nls \"$PUB_CACHE\"\n{dart} pub get || {dart} pub get --offline\n{dart} run bin/app.dart\n"
    );
    if let Some((first, second)) = twice(&project, "dart", "", &env, &script) {
        assert!(
            first.contains(
                "runix: cache dart: PUB_CACHE in .runix-cache/dart; key: app/pubspec.yaml"
            ),
            "{first}"
        );
        assert!(!first.contains("hosted-hashes\n"), "{first}");
        assert!(
            second.contains("hosted-hashes\n") && second.contains("a/b"),
            "{second}"
        );
    }
}

#[test]
fn mix_downloads_once() {
    if !here("mix") {
        return;
    }
    let project = Project::new("mix");
    project
        .write(
            "app/mix.exs",
            "defmodule App.MixProject do\n  use Mix.Project\n  def project, do: [app: :app, version: \"0.1.0\", deps: [{:jason, \"1.4.1\"}, {:decimal, \"2.1.1\"}]]\nend\n",
        )
        .write(
            "app/mix.lock",
            "%{\n  \"decimal\": {:hex, :decimal, \"2.1.1\", \"5611dca5d4b2c3dd497dec8f68751f1f1a54755e8ed2a966c2633cf885973ad6\", [:mix], [], \"hexpm\", \"53cfe5f497ed0e7771ae1a475575603d77425099ba5faef9394932b35020ffcc\"},\n  \"jason\": {:hex, :jason, \"1.4.1\", \"af1504e35f629ddcdd6addb3513c3853991f694921b1b9368b0bd32beb9f1b63\", [:mix], [{:decimal, \"~> 1.0 or ~> 2.0\", [hex: :decimal, repo: \"hexpm\", optional: true]}], \"hexpm\", \"fbb01ecdfd565b56261302f7e1fcc27c4fb8f32d56eab74db621fc154604a7a1\"},\n}\n",
        );
    let home = project.home();
    let env = [("HOME", home.as_str())];
    // Mix, unlike the others, does not ask again after a connection that was cut.
    let script = "cd app\nmix local.hex --force --if-missing || { sleep 5; mix local.hex --force --if-missing; }\nmix local.rebar --force --if-missing\nmix deps.get\nmix run -e 'IO.puts(Jason.encode!([1, 2]))'\n";
    if let Some((first, second)) = twice(&project, "mix", "", &env, script) {
        assert!(
            first.contains("runix: cache mix: HEX_HOME in .runix-cache/mix; key: app/mix.lock"),
            "{first}"
        );
        assert!(
            second.contains("[1,2]") && !second.contains("creating"),
            "{second}"
        );
    }
}

/// In the image of Microsoft, as `dotnet` is seldom on a machine.
#[test]
fn nuget_downloads_once_in_a_container() {
    if !docker_runs() {
        return;
    }
    let project = Project::new("boxed-nuget");
    project
        .write("api/app.csproj", "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <PropertyGroup>\n    <OutputType>Exe</OutputType>\n    <TargetFramework>net10.0</TargetFramework>\n  </PropertyGroup>\n  <ItemGroup>\n    <PackageReference Include=\"Newtonsoft.Json\" Version=\"13.0.4\" />\n  </ItemGroup>\n</Project>\n")
        .write("api/app.cs", "System.Console.WriteLine(Newtonsoft.Json.JsonConvert.SerializeObject(new[] { 1, 2 }));\n");
    let mut env = authorities(&project, "SSL_CERT_FILE");
    env.push(("DOTNET_CLI_TELEMETRY_OPTOUT".into(), "1".into()));
    env.push(("DOTNET_NOLOGO".into(), "1".into()));
    let script = "cd api\nls \"$NUGET_PACKAGES\"\ndotnet run\n";
    let image = "    container: mcr.microsoft.com/dotnet/sdk:10.0\n";
    let Some((first, second)) = twice(&project, "nuget", image, &borrowed(&env), script) else {
        return;
    };
    assert!(
        first.contains(
            "runix: cache nuget: NUGET_PACKAGES in .runix-cache/nuget; key: api/app.csproj"
        ),
        "{first}"
    );
    assert!(!first.contains("newtonsoft.json\n"), "{first}");
    assert!(second.contains("newtonsoft.json\n"), "{second}");
    assert!(second.contains("[1,2]"), "{second}");
}
