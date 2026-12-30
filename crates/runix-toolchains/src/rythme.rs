//! Rythme (`.ry`): one program per system, on the site of its releases, in a folder for
//! each version (`v4.0.0`) and one for the last one published (`latest`), each with its
//! `SHA256SUMS`; and `versions.txt`, the list of these versions, one on each line. `latest`
//! does not say which one it is, and a site may have no list:
//!
//! - the version of `latest` is the one its program says, once its SHA-256 is checked and
//!   before it is kept. That program is kept under this version only if the folder of the
//!   version publishes the same one, or is not there: `4.0.0` is the same program on every
//!   machine, whichever way it came;
//! - a partial version (`4`, `4.0`) is the newest one of the list that matches, or `latest`
//!   when the list does not name it yet. Without a list, it is `latest` when it matches,
//!   else the newest one kept that does, else an error;
//! - `latest` is known by its SHA-256: it is downloaded only when no version kept has it.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::again::{Fault, Haste, patiently};
use crate::{
    Holds, How, INDEX, MARK, Platform, Release, agent, here, install, installed, kept, matches,
    numbers, whole,
};

/// Where Rythme publishes its releases, as its own `install.sh` reads them.
pub(crate) const RELEASES: &str = "https://pub-557c67d3ac8344c8a14acaf22f106562.r2.dev/releases";

/// The list of the versions published.
const VERSIONS: &str = "versions.txt";

/// The folder of the last version published.
const LATEST: &str = "latest";

/// How many times `latest` is read again when it changes while it is downloaded.
const TRIES: usize = 3;

/// `4.0.0`, or `4.1.0-beta.1`: a version that names one release.
fn exact(version: &str) -> bool {
    match version.split_once('-') {
        None => whole(version),
        Some((numbers, pre)) => {
            whole(numbers)
                && !pre.is_empty()
                && pre
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        }
    }
}

/// `4` or `4.0`.
fn partial(version: &str) -> bool {
    version
        .split('.')
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The version of Rythme `wanted` names in `dir`, installed there from `releases` when it
/// is not, and how it came there.
pub(crate) fn ensure(releases: &str, dir: &Path, wanted: &str) -> Result<(String, How), String> {
    if exact(wanted) {
        if installed(dir, wanted) {
            return Ok((wanted.to_owned(), How::Kept));
        }
        return named(releases, dir, wanted);
    }
    if !matches!(wanted, "latest" | "stable") && !partial(wanted) {
        return Err("not a version of Rythme: a whole one (5.2.0), or latest".to_owned());
    }
    let newest = || kept(dir, wanted).into_iter().rfind(|v| whole(v));
    let haste = Haste::when(newest().is_some());
    if partial(wanted) {
        let mut listed = match listed(releases) {
            Ok(listed) => listed,
            Err(e) => return newest().map(|v| (v, How::KeptOffline(e.clone()))).ok_or(e),
        };
        // Without a list, what `latest` is and what is kept.
        if let Some(last) = listed.last().cloned() {
            let ahead = unlisted(releases, dir, &listed);
            listed.retain(|v| matches(v, wanted));
            if let Some((version, how)) = &ahead
                && matches(version, wanted)
                && listed.last().is_none_or(|v| numbers(v) < numbers(version))
            {
                return Ok((version.clone(), how.clone()));
            }
            let version = listed.pop().ok_or_else(|| {
                let last = ahead.map_or(last, |(version, _)| version);
                format!("not published: {releases}/{VERSIONS} names no such version, and {last} is the last one")
            })?;
            if installed(dir, &version) {
                return Ok((version, How::Kept));
            }
            return named(releases, dir, &version)
                .or_else(|e| newest().map(|v| (v, How::KeptOffline(e.clone()))).ok_or(e));
        }
    }
    let last = published(releases, LATEST, here()?)
        .and_then(|r| r.ok_or_else(|| format!("{releases}/latest/SHA256SUMS answers 404")));
    drop(haste);
    let release = match last {
        Ok(release) => release,
        Err(e) => return newest().map(|v| (v, How::KeptOffline(e.clone()))).ok_or(e),
    };
    let (version, how) = latest(releases, dir, release)?;
    let asked = matches!(wanted, "latest" | "stable");
    // A version published before its time (`4.1.0-beta.1`) is no `4`.
    if asked || (!version.contains('-') && matches(&version, wanted)) {
        return Ok((version, how));
    }
    match newest() {
        Some(found) => Ok((found, How::KeptUnlisted(version))),
        None => {
            let mut example = wanted.to_owned();
            while example.split('.').count() < 3 {
                example.push_str(".0");
            }
            Err(format!(
                "its latest version is {version}, and Rythme publishes no list of the others: name a whole version, like {example}"
            ))
        }
    }
}

/// The versions of the list of `releases`, but those published before their time
/// (`4.1.0-beta.1`), the newest last; none without a list.
fn listed(releases: &str) -> Result<Vec<String>, String> {
    let url = format!("{releases}/{VERSIONS}");
    let list = text(&url)?.unwrap_or_default();
    let mut versions: Vec<String> = list
        .lines()
        .map(|line| line.trim().trim_start_matches('v'))
        .filter(|version| whole(version))
        .map(str::to_owned)
        .collect();
    versions.sort_by_key(|v| numbers(v));
    Ok(versions)
}

/// What `latest` is when the list `listed` does not name it: it may be written after the
/// releases, or by hand. Its program is downloaded to know, once, and only when it is not
/// the one of the last version listed. None as well when `latest` cannot be read: the list
/// will do.
fn unlisted(releases: &str, dir: &Path, listed: &[String]) -> Option<(String, How)> {
    let release = {
        let _haste = Haste::when(true);
        let release = published(releases, LATEST, here().ok()?).ok()??;
        if with_sum(dir, &release.sum).is_none() {
            let last = published(releases, &format!("v{}", listed.last()?), here().ok()?);
            if last.is_ok_and(|last| last.is_some_and(|last| last.sum == release.sum)) {
                return None;
            }
        }
        release
    };
    latest(releases, dir, release)
        .ok()
        .filter(|(version, _)| whole(version) && !listed.contains(version))
}

/// The whole version `version`, downloaded from its folder.
fn named(releases: &str, dir: &Path, version: &str) -> Result<(String, How), String> {
    let release = published(releases, &format!("v{version}"), here()?)?.ok_or_else(|| {
        format!(
            "not published: {releases}/v{version}/SHA256SUMS answers 404; `latest` is the last version published"
        )
    })?;
    fetch(dir, release)
}

/// The last version published: kept already when a version kept is this very program.
fn latest(releases: &str, dir: &Path, mut release: Release) -> Result<(String, How), String> {
    for _ in 1..TRIES {
        if let Some(version) = with_sum(dir, &release.sum) {
            return Ok((version, How::Kept));
        }
        let sha256 = release.sum.clone();
        let error = match fetch(dir, release) {
            Ok(got) => return Ok(got),
            Err(e) => e,
        };
        // Another version may have been published between its sum and its program: the new
        // one is then read whole. The same sum again: the error stands.
        match published(releases, LATEST, here()?) {
            Ok(Some(now)) if now.sum != sha256 => release = now,
            _ => return Err(error),
        }
    }
    fetch(dir, release)
}

/// The version kept whose archive had this SHA-256.
fn with_sum(dir: &Path, sha256: &str) -> Option<String> {
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|v| exact(v) && installed(dir, v))
        .filter(|v| {
            std::fs::read_to_string(dir.join(v).join(MARK))
                .is_ok_and(|mark| mark.lines().nth(1) == Some(sha256))
        })
        .collect();
    found.pop()
}

/// Downloads `release`, checks it and keeps it under its version.
fn fetch(dir: &Path, release: Release) -> Result<(String, How), String> {
    let started = Instant::now();
    let (version, sha256, bytes) = install(dir, &release, None)?;
    Ok((
        version,
        How::Installed {
            url: release.url,
            sha256,
            bytes,
            took: started.elapsed(),
        },
    ))
}

/// The text at `url`; none when nothing is there.
fn text(url: &str) -> Result<Option<String>, String> {
    patiently(|| match agent(INDEX).get(url).call() {
        Ok(mut answer) => {
            let text = answer.body_mut().read_to_string();
            text.map(Some).map_err(|e| Fault::cut(url, &e))
        }
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(e) => Err(Fault::asked(url, &e)),
    })
}

/// The file of Rythme for a platform.
fn file(platform: Platform) -> String {
    let (os, arch) = platform.names("rythme");
    format!("rythme-{os}-{arch}.{}", platform.packed())
}

/// What the folder `tag` of `releases` publishes for a platform; none when there is no
/// such folder.
pub(crate) fn published(
    releases: &str,
    tag: &str,
    platform: Platform,
) -> Result<Option<Release>, String> {
    let Some(sums) = text(&format!("{releases}/{tag}/SHA256SUMS"))? else {
        return Ok(None);
    };
    in_sums(&sums, releases, tag, platform)
        .map(Some)
        .ok_or_else(|| format!("{releases}/{tag}/SHA256SUMS names no {}", file(platform)))
}

/// The same for a lock, that holds the platforms there are.
pub(crate) fn offered(
    releases: &str,
    tag: &str,
    platform: Platform,
) -> Result<Option<Release>, String> {
    let sums = text(&format!("{releases}/{tag}/SHA256SUMS"))?.unwrap_or_default();
    Ok(in_sums(&sums, releases, tag, platform))
}

/// The program of a platform in the `SHA256SUMS` of a folder.
fn in_sums(sums: &str, releases: &str, tag: &str, platform: Platform) -> Option<Release> {
    let file = file(platform);
    let sha256 = sums.lines().find_map(|l| {
        let (sum, name) = l.split_once(char::is_whitespace)?;
        // `*` before a name: `sha256sum` read it as binary.
        (name.trim().trim_start_matches('*') == file).then(|| sum.to_ascii_lowercase())
    })?;
    Some(Release {
        version: tag.trim_start_matches('v').to_owned(),
        url: format!("{releases}/{tag}/{file}"),
        sum: sha256,
        holds: Holds::Program,
        build: None,
        signature: None,
    })
}

/// The version to keep a program of Rythme under: the one it says, which must be the one
/// asked for; for `latest`, the folder of that version must not publish another program.
pub(crate) fn version_of(bin: &Path, release: &Release) -> Result<String, String> {
    let says = ask(&bin.join(program()))?;
    let version = says
        .strip_prefix("rythme ")
        .filter(|v| exact(v))
        .ok_or_else(|| {
            format!(
                "{}: its program says `{says}`, no version of Rythme: not installed",
                release.url
            )
        })?;
    if release.version != LATEST {
        if version != release.version {
            return Err(format!(
                "{}: its program says it is Rythme {version}: not installed",
                release.url
            ));
        }
        return Ok(version.to_owned());
    }
    let releases = release
        .url
        .rsplitn(3, '/')
        .nth(2)
        .ok_or_else(|| format!("{}: not the address of a release", release.url))?;
    if let Some(same) = published(releases, &format!("v{version}"), here()?)?
        && same.sum != release.sum
    {
        return Err(format!(
            "{} says it is Rythme {version}, and {} is another program (SHA-256 {} and {}): not installed",
            release.url, same.url, release.sum, same.sum
        ));
    }
    Ok(version.to_owned())
}

/// What `program --version` says. It is given nothing of the environment of the agent,
/// where its token may be.
fn ask(program: &Path) -> Result<String, String> {
    let mut tries = 0;
    // Windows finds its own libraries by it.
    let system = std::env::var_os("SystemRoot").filter(|_| cfg!(windows));
    let out = loop {
        let ran = Command::new(program)
            .arg("--version")
            .env_clear()
            .envs(system.iter().map(|root| ("SystemRoot", root)))
            .stdin(Stdio::null())
            .output();
        match ran {
            // A program started at this very moment by another job holds the file, still
            // open to write, until it runs.
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            ran => break ran.map_err(|e| format!("its program does not run here: {e}"))?,
        }
    };
    if !out.status.success() {
        return Err(format!(
            "its program does not run here: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let says = String::from_utf8_lossy(&out.stdout);
    Ok(says.lines().next().unwrap_or_default().trim().to_owned())
}

/// The program of Rythme, as this system names it.
fn program() -> String {
    format!("rythme{}", std::env::consts::EXE_SUFFIX)
}

/// A version kept, published again since as another program: the new one takes its place
/// at once, without a moment when a running job would not find it. On Windows, where a
/// program that runs cannot be replaced, the old one is put aside first.
pub(crate) fn again(partial: &Path, target: &Path) -> Result<(), String> {
    for file in [format!("bin/{}", program()), MARK.to_owned()] {
        let (new, old) = (partial.join(&file), target.join(&file));
        if cfg!(windows) && file != MARK {
            let aside = old.with_extension(format!("before-{}", std::process::id()));
            let _ = std::fs::rename(&old, &aside);
            // Still running: it stays there.
            let _ = std::fs::remove_file(&aside);
        }
        std::fs::rename(new, &old).map_err(|e| format!("{}: {e}", old.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_that_name_one_release_and_those_that_do_not() {
        assert!(exact("4.0.0") && exact("4.1.0-beta.1"));
        for no in ["4", "4.0", "latest", "4.0.0-", "4.0.0-a/b", "../4.0.0", ""] {
            assert!(!exact(no), "{no}");
        }
        assert!(partial("4") && partial("4.0") && !partial("4.") && !partial("lts"));
    }
}
