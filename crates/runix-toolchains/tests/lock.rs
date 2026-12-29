//! What a lock keeps, with the real sites: each language as it is today, then the very
//! same build on a machine that never had it, from its version and its SHA-256 alone.

use std::path::PathBuf;

use runix_toolchains::lock::{Lock, Locked, PLATFORMS};
use runix_toolchains::{How, ensure, ensure_locked, here, locked, precise};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-lock-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The day before yesterday, whose nightly is there for every platform.
fn a_nightly() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let days = now.as_secs() / 86_400 - 2;
    // Of the civil calendar, counted from March.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("nightly-{year}-{month:02}-{day:02}")
}

#[test]
fn what_is_locked_is_what_is_installed_elsewhere() {
    let home = temp("home");
    let nightly = a_nightly();
    let asked = [
        ("node", "22", "node", "--version"),
        ("go", "1.23", "go", "version"),
        ("rust", nightly.as_str(), "rustc", "--version"),
        ("python", "3.13", "python3", "--version"),
        ("java", "21", "java", "--version"),
        ("dotnet", "10", "dotnet", "--version"),
        ("bun", "1", "bun", "--version"),
        ("deno", "2", "deno", "--version"),
        ("dart", "3", "dart", "--version"),
    ];
    let lock = Lock::new(
        asked
            .iter()
            .map(|(language, wanted, ..)| locked(&home, language, wanted).unwrap())
            .collect(),
        Vec::new(),
    );
    // Nothing was installed to know it, and the file says it all.
    assert!(!home.exists());
    let lock = Lock::parse(&lock.text()).unwrap();
    let each = &|(language, wanted, program, arg): (&str, &str, &str, &str)| {
        let one = lock.toolchain(language, wanted).unwrap();
        for platform in PLATFORMS {
            // Temurin builds its Java for a Windows on ARM after the others, or not.
            assert!(
                one.sum(platform).is_some() || (language, platform) == ("java", "windows-arm64"),
                "{one:?}"
            );
        }
        if one.sum(here().unwrap().name).is_none() {
            let e = ensure_locked(&home, one).unwrap_err();
            assert!(e.contains("is not locked for windows-arm64"), "{e}");
            return;
        }
        assert_eq!(one.build.is_some(), language == "python", "{one:?}");
        let got = ensure_locked(&home, one).unwrap();
        assert!(matches!(got.how, How::Installed { .. }), "{got:?}");
        assert_eq!(got.version, one.version);
        assert_eq!(got.build, one.build);
        // .NET publishes the SHA-512 of its archives, the others their SHA-256.
        if language == "dotnet" {
            assert!(one.sha256.is_empty() && got.sha256.is_some(), "{one:?}");
        } else {
            assert!(one.sha256.values().any(|s| Some(s) == got.sha256.as_ref()));
        }
        let out = std::process::Command::new(got.bin.join(program))
            .arg(arg)
            .envs(got.env.clone())
            .env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1")
            .output()
            .unwrap();
        let says = String::from_utf8_lossy(&out.stdout).into_owned();
        let version = if language == "rust" {
            "nightly"
        } else {
            &one.version
        };
        let version = version.split('+').next().unwrap();
        assert!(says.contains(version), "{language}: {says}");
        // The next job finds it.
        let again = ensure_locked(&home, one).unwrap();
        assert_eq!(again.how, How::Kept);
        assert_eq!((again.bin, again.sha256), (got.bin, got.sha256));
        // A job without a lock does not.
        assert!(!home.join(language).exists());
        if language == "rust" {
            let _ = std::fs::remove_dir_all(home.join("locked/rust"));
        }
    };
    // At the same time, as the jobs of a machine do.
    std::thread::scope(|scope| {
        for one in asked {
            scope.spawn(move || each(one));
        }
    });

    // Asked by its precise version, as a replay does on another machine: the same build.
    for language in ["python", "java"] {
        let one = lock
            .toolchains
            .iter()
            .find(|t| t.language == language)
            .unwrap();
        if one.sum(here().unwrap().name).is_none() {
            continue;
        }
        let other = temp("other");
        let got = ensure(
            &other,
            language,
            &precise(&one.version, one.build.as_deref()),
        )
        .unwrap();
        assert_eq!((&got.version, &got.build), (&one.version, &one.build));
        assert!(
            one.sha256.values().any(|s| Some(s) == got.sha256.as_ref()),
            "{got:?}"
        );
        let _ = std::fs::remove_dir_all(&other);
    }

    // Another SHA-256: nothing is installed.
    let node = lock.toolchain("node", "22").unwrap();
    let wrong = Locked {
        sha256: node
            .sha256
            .keys()
            .map(|p| (p.clone(), "0".repeat(64)))
            .collect(),
        ..node.clone()
    };
    let e = ensure_locked(&home, &wrong).unwrap_err();
    assert!(
        e.contains("not the one asked for") && e.ends_with("not installed"),
        "{e}"
    );
    let kept = std::fs::read_dir(home.join("locked/node")).unwrap().count();
    assert_eq!(kept, 1, "what was refused is still there");
    let none = Locked {
        sha256: Default::default(),
        ..node.clone()
    };
    // Nor with another SHA-512.
    let wrong = Locked {
        sha512: (node.sha256.keys())
            .map(|p| (p.clone(), "0".repeat(128)))
            .collect(),
        ..none.clone()
    };
    let e = ensure_locked(&home, &wrong).unwrap_err();
    assert!(e.contains("its SHA-512 is"), "{e}");
    let e = ensure_locked(&home, &none).unwrap_err();
    assert!(e.contains("run `runix lock --update node`"), "{e}");
    let _ = std::fs::remove_dir_all(&home);
}
