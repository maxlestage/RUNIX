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

/// What a job installs in its Node.js or its Python is not there for the jobs that follow.
#[test]
fn what_a_job_installs_in_its_toolchain_does_not_reach_the_next() {
    let home = std::env::temp_dir().join(format!("runix-toolchains-own-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let python = ensure(&home, "python", "3.13").unwrap();
    assert!(python.undone.is_empty());
    let program = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    let pip = |args: &[&str]| {
        let out = Command::new(python.bin.join(program))
            .args(["-m", "pip"])
            .args(args)
            .env("PYTHONNOUSERSITE", "1")
            .env_remove("PIP_USER")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Another version of pip itself: other files in the place of those there.
    let before = pip(&["--version"]);
    pip(&["install", "--quiet", "six", "pip==25.0"]);
    let installed = pip(&["list", "--format", "freeze"]);
    assert!(installed.contains("six==") && installed.contains("pip==25.0"));

    // Another job, while this one is at work: nothing changes under it.
    let beside = ensure(&home, "python", &python.version).unwrap();
    assert!(beside.undone.is_empty());
    assert!(pip(&["list", "--format", "freeze"]).contains("six=="));
    drop(beside);
    let version = python.version.clone();
    let mut python = python;
    python.hold = Default::default();

    let next = ensure(&home, "python", &version).unwrap();
    assert_eq!(next.how, How::Kept);
    assert!(!next.undone.is_empty());
    assert!(
        (next.describe()).contains("what a job before had changed in it is undone"),
        "{}",
        next.describe()
    );
    let list = Command::new(next.bin.join(program))
        .args(["-m", "pip", "list", "--format", "freeze"])
        .env("PYTHONNOUSERSITE", "1")
        .output()
        .unwrap();
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    assert!(!list.contains("six==") && list.contains("pip=="), "{list}");
    let again = Command::new(next.bin.join(program))
        .args(["-m", "pip", "--version"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&again.stdout), before);
    drop(next);
    let started = std::time::Instant::now();
    let last = ensure(&home, "python", &version).unwrap();
    assert!(last.undone.is_empty(), "{:?}", last.undone);
    eprintln!("found as installed in {:?}", started.elapsed());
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

#[test]
fn dotnet_bun_and_deno_are_installed_and_build_and_run() {
    let home = std::env::temp_dir().join(format!("runix-toolchains-net-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let work = home.join("work");
    std::fs::create_dir_all(work.join("app")).unwrap();
    let mut env = vec![("HOME".to_owned(), work.display().to_string())];

    // Bun: the latest 1.x of its releases, and `bunx`, itself under another name.
    let bun = ensure(&home, "bun", "1").unwrap();
    assert!(bun.version.starts_with("1."), "{bun:?}");
    assert!(
        matches!(&bun.how, How::Installed { url, .. } if url.starts_with("https://github.com/oven-sh/bun/releases/download/bun-v1.")),
        "{bun:?}"
    );
    std::fs::write(
        work.join("hello.ts"),
        "const n: number = 6 * 7; console.log(`hello ${n}`);\n",
    )
    .unwrap();
    for program in ["bun", "bunx"] {
        let version = run(&bun.bin, program, &["--version"], &env, &work);
        assert_eq!(version.trim(), bun.version, "{program}");
    }
    let hello = |bin: &Path, program: &str, args: &[&str]| run(bin, program, args, &env, &work);
    assert_eq!(hello(&bun.bin, "bun", &["hello.ts"]), "hello 42\n");
    assert_eq!(ensure(&home, "bun", "1").unwrap().how, How::Kept);

    // Deno: a whole version, then one too old to be checked.
    let deno = ensure(&home, "deno", "2.9.10").unwrap();
    assert!(
        hello(&deno.bin, "deno", &["--version"]).starts_with("deno 2.9.10 "),
        "{deno:?}"
    );
    assert_eq!(hello(&deno.bin, "deno", &["run", "hello.ts"]), "hello 42\n");
    let e = ensure(&home, "deno", "2.0.0").unwrap_err();
    assert!(e.contains("nothing to check it against"), "{e}");

    // Dart, that compiles a program too.
    let dart = ensure(&home, "dart", "3.14").unwrap();
    assert!(dart.version.starts_with("3.14."), "{dart:?}");
    std::fs::write(
        work.join("hello.dart"),
        "void main() => print('hello ${6 * 7}');\n",
    )
    .unwrap();
    assert_eq!(
        hello(&dart.bin, "dart", &["run", "hello.dart"]),
        "hello 42\n"
    );
    hello(&dart.bin, "dart", &["compile", "exe", "hello.dart"]);
    let e = ensure(&home, "dart", "3.99").unwrap_err();
    assert!(e.contains("Dart has no release 3.99"), "{e}");

    // The SDK of .NET, with its DOTNET_ROOT; a program is built and run.
    let dotnet = ensure(&home, "dotnet", "10").unwrap();
    assert!(dotnet.version.starts_with("10.0."), "{dotnet:?}");
    assert!(
        matches!(&dotnet.how, How::Installed { url, .. } if url.starts_with("https://builds.dotnet.microsoft.com/dotnet/Sdk/10.0.")),
        "{dotnet:?}"
    );
    assert_eq!(
        dotnet.env,
        [("DOTNET_ROOT".into(), dotnet.bin.display().to_string())]
    );
    for (file, text) in [
        (
            "app.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>\n",
        ),
        ("app.cs", "System.Console.WriteLine(\"hello from .NET\");\n"),
    ] {
        std::fs::write(work.join("app").join(file), text).unwrap();
    }
    env.extend(dotnet.env.clone());
    for (name, value) in [
        ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
        ("DOTNET_NOLOGO", "1"),
        // A machine without the ICU libraries runs it too.
        ("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1"),
    ] {
        env.push((name.into(), value.into()));
    }
    let version = run(&dotnet.bin, "dotnet", &["--version"], &env, &work);
    assert_eq!(version.trim(), dotnet.version);
    let said = run(&dotnet.bin, "dotnet", &["run"], &env, &work.join("app"));
    assert!(said.contains("hello from .NET"), "{said}");
    assert_eq!(ensure(&home, "dotnet", "10.0").unwrap().how, How::Kept);
    let e = ensure(&home, "dotnet", "10.1").unwrap_err();
    assert!(e.contains(".NET has no SDK 10.1"), "{e}");
    let _ = std::fs::remove_dir_all(&home);
}
