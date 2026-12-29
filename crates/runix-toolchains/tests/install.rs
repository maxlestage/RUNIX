//! Real toolchains: resolved from the official indexes, downloaded from their official
//! sites, checked, unpacked, then found again in the cache without downloading.

use std::path::Path;
use std::process::Command;

use runix_toolchains::{How, ensure};

fn version_of(bin: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(bin.join(program))
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", bin.join(program).display()));
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn node_and_go_are_installed_once_then_found_in_the_cache() {
    let home = std::env::temp_dir().join(format!("runix-toolchains-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);

    // Node.js 22: the latest 22.x, from nodejs.org.
    let node = ensure(&home, "node", "22").unwrap();
    assert!(node.version.starts_with("22."), "{node:?}");
    assert!(
        matches!(&node.how, How::Installed { url, .. } if url.starts_with("https://nodejs.org/dist/v22.")),
        "{node:?}"
    );
    assert!(node.describe().contains("sha256"), "{}", node.describe());
    assert_eq!(
        version_of(&node.bin, "node", &["--version"]),
        format!("v{}", node.version)
    );
    // Asked again, as it was or by its whole version: kept, nothing downloaded.
    assert_eq!(ensure(&home, "node", "22").unwrap().how, How::Kept);
    let exact = ensure(&home, "node", &node.version).unwrap();
    assert_eq!((exact.how, exact.bin), (How::Kept, node.bin.clone()));

    // A whole version of Go, from go.dev.
    let go = ensure(&home, "go", "1.23.4").unwrap();
    assert_eq!(go.version, "1.23.4");
    assert!(matches!(go.how, How::Installed { .. }), "{go:?}");
    assert!(
        version_of(&go.bin, "go", &["version"]).starts_with("go version go1.23.4 "),
        "{go:?}"
    );
    assert_eq!(ensure(&home, "go", "1.23.4").unwrap().how, How::Kept);

    // What does not exist is said.
    let e = ensure(&home, "node", "3.1").unwrap_err();
    assert!(e.contains("Node.js has no release 3.1"), "{e}");
    let _ = std::fs::remove_dir_all(&home);
}

/// Runs `program` from `bin` with `args`; its standard output (a JVM may say on its
/// error output that it read `JAVA_TOOL_OPTIONS`).
fn run(bin: &Path, program: &str, args: &[&str], env: &[(String, String)], dir: &Path) -> String {
    let out = Command::new(bin.join(program))
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", bin.join(program).display()));
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n")
}

#[test]
fn rust_python_and_java_are_installed_and_build_and_run() {
    let home = std::env::temp_dir().join(format!("runix-toolchains-more-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();

    // Rust 1.84: the latest 1.84.x, its installer run into the cache; it compiles.
    let rust = ensure(&home, "rust", "1.84").unwrap();
    assert!(rust.version.starts_with("1.84."), "{rust:?}");
    assert!(
        matches!(&rust.how, How::Installed { url, .. } if url.starts_with("https://static.rust-lang.org/dist/")),
        "{rust:?}"
    );
    std::fs::write(
        work.join("hello.rs"),
        "fn main() { println!(\"hello from rust\"); }\n",
    )
    .unwrap();
    assert!(
        run(&rust.bin, "rustc", &["--version"], &[], &work)
            .starts_with(&format!("rustc {}", rust.version))
    );
    assert!(run(&rust.bin, "cargo", &["--version"], &[], &work).starts_with("cargo 1.84."));
    let hello = format!("hello{}", std::env::consts::EXE_SUFFIX);
    run(&rust.bin, "rustc", &["hello.rs", "-o", &hello], &[], &work);
    assert_eq!(run(&work, &hello, &[], &[], &work), "hello from rust\n");
    assert_eq!(ensure(&home, "rust", &rust.version).unwrap().how, How::Kept);

    // CPython 3.13: the latest 3.13.x of python-build-standalone.
    let python = ensure(&home, "python", "3.13").unwrap();
    assert!(python.version.starts_with("3.13."), "{python:?}");
    assert_eq!(
        run(
            &python.bin,
            "python3",
            &["-c", "import sys, ssl; print(sys.version.split()[0])"],
            &[],
            &work
        )
        .trim(),
        python.version
    );
    assert_eq!(ensure(&home, "python", "3.13").unwrap().how, How::Kept);
    // Its `pip`: on Windows, in a folder of its own, where it puts what it installs.
    let pip = match &python.scripts {
        Some(scripts) => run(scripts, "pip.cmd", &["--version"], &[], &work),
        None => run(&python.bin, "pip3", &["--version"], &[], &work),
    };
    assert!(pip.contains("(python 3.13)"), "{pip}");
    assert_eq!(python.scripts.is_some(), cfg!(windows));

    // Java 21 of Eclipse Temurin, with its JAVA_HOME; a source file runs.
    let java = ensure(&home, "java", "21").unwrap();
    assert!(java.version.starts_with("21."), "{java:?}");
    let (name, java_home) = &java.env[0];
    assert_eq!(name, "JAVA_HOME");
    assert_eq!(java.bin, Path::new(java_home).join("bin"));
    std::fs::write(
        work.join("Hello.java"),
        "class Hello { public static void main(String[] a) { System.out.println(\"hello from java \" + Runtime.version().feature()); } }\n",
    )
    .unwrap();
    assert_eq!(
        run(&java.bin, "java", &["Hello.java"], &java.env, &work),
        "hello from java 21\n"
    );
    assert_eq!(ensure(&home, "java", "21").unwrap().how, How::Kept);

    // The last Rythme, from the site of its releases.
    let rythme = ensure(&home, "rythme", "latest").unwrap();
    assert_eq!(
        run(&rythme.bin, "rythme", &["--version"], &[], &work).trim(),
        format!("rythme {}", rythme.version)
    );

    let e = ensure(&home, "java", "21.0.x").unwrap_err();
    assert!(
        e.contains("a feature version (21), a whole one (21.0.5+11), lts or latest"),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(&home);
}
