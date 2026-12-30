//! A machine gets the `runix` command from its server, without building it: `GET /install`
//! is a script for `sh`, `GET /install.ps1` one for the PowerShell of Windows, `GET
//! /install/runix-OS-ARCH` the program. The server has its own,
//! for the system and the processor it runs on; those of the others are put in the folder
//! `programs` of its data, under the same names, and one of its own system there is given
//! rather than its own. Those `RUNIX_PROGRAMS` names a folder of come before its own too:
//! the image of RUNIX has there one that runs on every Linux.
//!
//! Without a token: a machine that joins has none yet, and nothing of what the server holds
//! is in there.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use axum::body::Body;
use axum::extract::{Path as At, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::{Shared, refuse};

/// `runix-linux-x86_64`, and the file it is.
type Programs = BTreeMap<String, PathBuf>;

/// The name of the program of a system and a processor.
fn named(os: &str, arch: &str) -> String {
    let end = if os == "windows" { ".exe" } else { "" };
    format!("runix-{os}-{arch}{end}")
}

/// `linux-x86_64` of `runix-linux-x86_64`, when it is such a name.
fn system(name: &str) -> Option<&str> {
    let of = name.strip_prefix("runix-")?;
    let of = of.strip_suffix(".exe").unwrap_or(of);
    let (os, arch) = of.split_once('-')?;
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    (plain(os) && plain(arch)).then_some(of)
}

/// The program that runs now: on Linux, whatever became of its file since (replaced by a
/// newer one, the server not started again yet).
fn own() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        return Some("/proc/self/exe".into());
    }
    std::env::current_exe().ok()
}

fn programs(folder: &Path) -> Programs {
    let with_it = std::env::var_os("RUNIX_PROGRAMS").filter(|f| !f.is_empty());
    let mut out = Programs::new();
    // The folder of its data has the last word.
    let folders = with_it.iter().map(Path::new).chain([folder]);
    for file in folders.flat_map(std::fs::read_dir).flatten().flatten() {
        let Ok(name) = file.file_name().into_string() else {
            continue;
        };
        if system(&name).is_some() && file.path().is_file() {
            out.insert(name, file.path());
        }
    }
    if let Some(own) = own() {
        // One put in the folder for this very system is there on purpose: built to run on
        // older machines than the server's.
        out.entry(named(std::env::consts::OS, std::env::consts::ARCH))
            .or_insert(own);
    }
    out
}

/// The SHA-256 of a program, read again only when its file changes.
fn sha256(path: &Path) -> std::io::Result<String> {
    type Known = HashMap<PathBuf, (u64, Option<SystemTime>, String)>;
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);
    let meta = std::fs::metadata(path)?;
    let (size, changed) = (meta.len(), meta.modified().ok());
    let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, c, sha)) = known().get(path)
        && (*s, *c) == (size, changed)
    {
        return Ok(sha.clone());
    }
    let sha = runix_artifacts::sha256_of(path)?;
    known().insert(path.to_owned(), (size, changed, sha.clone()));
    Ok(sha)
}

/// The address of the server, as whoever asks reached it: `https://ci.example.org`. None
/// when it is not one (it goes in a script).
pub(crate) fn address(headers: &HeaderMap) -> Option<String> {
    let get = |name: &str| {
        let value = headers.get(name)?.to_str().ok()?.split(',').next()?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    let scheme = get("x-forwarded-proto").unwrap_or_else(|| "http".into());
    let host = get("x-forwarded-host").or_else(|| get("host"))?;
    let plain = host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b));
    (plain && matches!(scheme.as_str(), "http" | "https")).then(|| format!("{scheme}://{host}"))
}

/// What reads the script.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shell {
    Sh,
    PowerShell,
}

fn script(shell: Shell, server: &str, sums: &BTreeMap<String, String>) -> String {
    let line = |(of, sha): (&String, &String)| match shell {
        Shell::Sh => format!("        {of}) sum={sha} ;;"),
        Shell::PowerShell => format!("        '{of}' = '{sha}'"),
    };
    let lines: Vec<String> = sums.iter().map(line).collect();
    let has: Vec<&str> = sums.keys().map(String::as_str).collect();
    let text = match shell {
        Shell::Sh => include_str!("install.sh"),
        Shell::PowerShell => include_str!("install.ps1"),
    };
    text.replace("@SERVER@", server)
        .replace("@SUMS@", &lines.join("\n"))
        .replace("@HAS@", &has.join(", "))
}

/// `GET /install`.
pub(crate) async fn install(server: State<Shared>, headers: HeaderMap) -> Response {
    given(Shell::Sh, server, headers).await
}

/// `GET /install.ps1`.
pub(crate) async fn powershell(server: State<Shared>, headers: HeaderMap) -> Response {
    given(Shell::PowerShell, server, headers).await
}

async fn given(shell: Shell, State(server): State<Shared>, headers: HeaderMap) -> Response {
    let Some(address) = address(&headers) else {
        return refuse(StatusCode::BAD_REQUEST, "the address asked for is not one").into_response();
    };
    let folder = server.config.data.join("programs");
    let sums = tokio::task::spawn_blocking(move || {
        programs(&folder)
            .iter()
            .filter_map(|(name, path)| Some((system(name)?.to_owned(), sha256(path).ok()?)))
            .collect::<BTreeMap<_, _>>()
    })
    .await
    .unwrap_or_default();
    (
        [
            (
                header::CONTENT_TYPE,
                match shell {
                    Shell::Sh => "text/x-shellscript; charset=utf-8",
                    // PowerShell gives as bytes what is not `text/plain`, or the like.
                    Shell::PowerShell => "text/plain; charset=utf-8",
                },
            ),
            // Of the address it was asked at, and of the programs there are now.
            (header::CACHE_CONTROL, "no-store"),
        ],
        script(shell, &address, &sums),
    )
        .into_response()
}

/// `GET /install/{program}`.
pub(crate) async fn program(State(server): State<Shared>, At(name): At<String>) -> Response {
    let folder = server.config.data.join("programs");
    let asked = name.clone();
    let found = tokio::task::spawn_blocking(move || {
        let path = programs(&folder).remove(&asked)?;
        // The file open first: what is sent is what was read, or it is refused there.
        let file = std::fs::File::open(&path).ok()?;
        let size = file.metadata().ok()?.len();
        Some((file, size, sha256(&path).ok()?))
    })
    .await
    .ok()
    .flatten();
    let Some((file, size, sha)) = found else {
        return refuse(
            StatusCode::NOT_FOUND,
            format!("this server has no program `{name}`"),
        )
        .into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::HeaderName::from_static("x-checksum-sha256"), sha),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(
            tokio::fs::File::from_std(file),
        )),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_known_by_its_name_and_an_address_that_is_none_is_refused() {
        assert_eq!(system("runix-macos-aarch64"), Some("macos-aarch64"));
        assert_eq!(system("runix-windows-x86_64.exe"), Some("windows-x86_64"));
        // Those a version of RUNIX is published as are those given here.
        let release = include_str!("../../../.github/workflows/release.yml");
        let files: Vec<&str> = release
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- file: "))
            .collect();
        assert_eq!(files.len(), 4);
        assert!(files.iter().all(|file| system(file).is_some()), "{files:?}");
        for bad in [
            "runix",
            "runix-linux",
            "runix-linux-x86_64;id",
            "runix-linux-$(id)",
            "other-linux-x86_64",
        ] {
            assert_eq!(system(bad), None, "{bad}");
        }
        let at = |pairs: &[(&'static str, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(*name, value.parse().unwrap());
            }
            address(&headers)
        };
        assert_eq!(
            at(&[("host", "127.0.0.1:7878")]).unwrap(),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            at(&[
                ("host", "10.0.0.2"),
                ("x-forwarded-host", "ci.example.org"),
                ("x-forwarded-proto", "https"),
            ])
            .unwrap(),
            "https://ci.example.org"
        );
        assert_eq!(at(&[("host", "a';id;'")]), None);
        assert_eq!(at(&[("host", "a"), ("x-forwarded-proto", "x';id;'")]), None);
        assert_eq!(at(&[]), None);
    }
}
