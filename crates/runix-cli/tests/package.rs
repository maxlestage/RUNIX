//! `runix package push`, `list` and `pull` against `runix server`, both run as a user
//! would: files kept with their SHA-256, listed, fetched and checked; a file never
//! replaced, a version that is not there.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TOKEN: &str = "package-test-token-0123456789";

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

fn blob(path: &Path, size: usize, seed: u8) -> Vec<u8> {
    let bytes: Vec<u8> = (0..size)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

#[test]
fn runix_package_pushes_lists_and_pulls() {
    let dir = folder("package");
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

    let dist = dir.join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    let linux = blob(&dist.join("tool-linux"), 2 * 1024 * 1024 + 3, 1);
    let macos = blob(&dist.join("tool-macos"), 50_000, 2);
    let (ok, said) = runix(
        &dir,
        &[
            "package",
            "push",
            "tools",
            "1.1.0",
            "dist/tool-linux",
            "dist/tool-macos",
            "--server",
            &address,
        ],
    );
    assert!(ok, "{said}");
    let sha = runix_artifacts::sha256_of_bytes(&linux);
    assert!(
        said.contains(&format!(
            "tools 1.1.0 tool-linux · {} bytes · sha256 {sha}",
            linux.len()
        )),
        "{said}"
    );
    assert!(
        said.contains(&runix_artifacts::sha256_of_bytes(&macos)),
        "{said}"
    );
    // Kept by the server under its folder, byte for byte.
    assert_eq!(
        std::fs::read(dir.join("runix-data/registry/generic/tools/1.1.0/tool-linux")).unwrap(),
        linux
    );

    let (ok, said) = runix(
        &dir,
        &[
            "package",
            "push",
            "tools",
            "1.1.0",
            "dist/tool-linux",
            "--server",
            &address,
        ],
    );
    assert!(!ok);
    assert!(said.contains("never replaced"), "{said}");

    let (ok, said) = runix(&dir, &["package", "list", "--server", &address]);
    assert!(ok, "{said}");
    for line in [
        "tools",
        "  1.1.0",
        &format!("    tool-linux  {} bytes  sha256 {sha}", linux.len()),
        "    tool-macos  50000 bytes",
    ] {
        assert!(said.lines().any(|l| l.starts_with(line)), "{line}: {said}");
    }
    let (ok, said) = runix(
        &dir,
        &["package", "list", "tools", "--json", "--server", &address],
    );
    assert!(ok, "{said}");
    let listed: serde_json::Value = serde_json::from_str(&said).unwrap();
    assert_eq!(listed["versions"][0]["files"].as_array().unwrap().len(), 2);

    let (ok, said) = runix(
        &dir,
        &[
            "package",
            "pull",
            "tools",
            "1.1.0",
            "tool-linux",
            "--output",
            "bin-tool",
            "--server",
            &address,
        ],
    );
    assert!(ok, "{said}");
    assert!(said.contains(&format!("sha256 {sha} checked")), "{said}");
    assert_eq!(std::fs::read(dir.join("bin-tool")).unwrap(), linux);
    let (ok, said) = runix(
        &dir,
        &[
            "package",
            "pull",
            "tools",
            "9.9.9",
            "tool-linux",
            "--server",
            &address,
        ],
    );
    assert!(!ok);
    assert!(said.contains("refused (404)"), "{said}");
    assert!(!dir.join("tool-linux").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
