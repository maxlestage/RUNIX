//! `toolchains: { rythme: latest }` and `cache: rythme`, with the program its site
//! publishes last: a package downloaded once, then a run that finds the program and the
//! package without a network, and none of the credentials a step wrote.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use runix_executor::{Event, Options, Status, Stream, run};
use runix_workflow::{Context, parse, plan};

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn rythme_and_its_packages_are_downloaded_once() {
    let dir = std::env::temp_dir().join(format!("runix-exec-rythme-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // The cache of the machine, for this test only (the only one of this file).
    unsafe { std::env::set_var("RUNIX_TOOLCHAINS", dir.join("toolchains")) };

    // A package in a repository of its own, that the project locks at its commit.
    let library = dir.join("mathlib");
    write(
        library.join("rythme.toml"),
        "name = \"mathlib\"\nversion = \"1.0.0\"\n",
    );
    write(library.join("src/main.ry"), "print(\"mathlib\")\n");
    write(library.join("src/numbers.ry"), "fn double(x) = x * 2\n");
    git(&library, &["init", "--quiet"]);
    git(&library, &["add", "."]);
    git(&library, &["commit", "--quiet", "-m", "one"]);
    git(&library, &["tag", "v1.0.0"]);
    let commit = git(&library, &["rev-parse", "HEAD"]);
    let address = format!("file://{}", library.display());
    let project = dir.join("project");
    write(
        project.join("rythme.toml"),
        &format!(
            "name = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nmathlib = {{ git = \"{address}\", tag = \"v1.0.0\" }}\n"
        ),
    );
    write(
        project.join("rythme.lock"),
        &format!(
            "[[package]]\nname = \"mathlib\"\ngit = \"{address}\"\ntag = \"v1.0.0\"\ncommit = \"{commit}\"\n"
        ),
    );
    write(
        project.join("src/main.ry"),
        "use mathlib/numbers\n\nprint(\"twice 21 is {numbers.double(21)}\")\n",
    );

    let job = |version: &str, more: &str| {
        let text = format!(
            "jobs:\n  app:\n    runner: {}\n    toolchains: {{ rythme: \"{version}\" }}\n    cache: rythme\n{more}    steps:\n      - checkout\n      - run: rythme install && rythme run\n      - run: cat $RYTHME_HOME/credentials.toml || true\n      - run: rm -f $RYTHME_HOME/credentials.toml && echo a-token > $RYTHME_HOME/credentials.toml\n",
            std::env::consts::OS
        );
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let mut options = Options::new(&project);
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
        let mut report = run(&plan(&parse(&text).unwrap(), &Context::default()), &options).unwrap();
        let log = lines.lock().unwrap().join("\n");
        assert_eq!(report.jobs[0].status, Status::Passed, "{log}");
        assert!(log.contains("twice 21 is 42"), "{log}");
        (report.jobs.remove(0).toolchains.remove(0).version, log)
    };
    let (version, first) = job("latest", "");
    for said in [
        &format!("runix: toolchain rythme latest → {version}: installed from https://"),
        "runix: cache rythme: RYTHME_HOME in .runix-cache/rythme; key: rythme.lock",
        "runix: cache directories: rythme kept (key ",
        "(downloaded)",
    ] {
        assert!(first.contains(said), "{said}\n{first}");
    }

    // The repository of the package is gone, and the network of the job cut: its whole
    // version is asked of nobody.
    std::fs::remove_dir_all(&library).unwrap();
    let (_, second) = job(&version, "    resources: { network: none }\n");
    for said in [
        &format!("runix: toolchain rythme {version}: in the cache of the machine"),
        "runix: cache directories: rythme restored (key ",
        "(already there)",
        " already kept, unchanged",
    ] {
        assert!(second.contains(said), "{said}\n{second}");
    }
    assert!(!second.contains("\na-token"), "{second}");
    let _ = std::fs::remove_dir_all(&dir);
}
