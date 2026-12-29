//! What a release depends on, from the lockfiles of its commit: read by the server itself
//! in the repository when the release is made, whatever the SBOM of a job says. A
//! malicious package found there blocks the release, even when no SBOM names it. A release
//! without an SBOM is given one made of them, when every lockfile of the commit is read.
//!
//! The repository belongs to whoever writes in it. Its files are read as Git objects,
//! never checked out: only the regular ones (a link named `Cargo.lock` leads nowhere),
//! within a size, a number and a time, away from the lock of the state.

use std::path::Path;
use std::time::{Duration, Instant};

use runix_runner::credentials::GitCredential;
use runix_runner::protocol::{ATTACHED, Asset, Attached, Dependencies, Release};
use runix_security::lockfiles::{Said, of_files};
use runix_security::{Component, Inventory};

use crate::Shared;
use crate::hooks::{fetch_within, hash, scratch};

/// How long the repository has, for all of it.
const TIME: Duration = Duration::from_secs(60);
/// The largest lockfile read, and all of them together.
const LARGEST: usize = 32 << 20;
const TOGETHER: usize = 128 << 20;
/// The most lockfiles read.
const MOST: usize = 500;
/// The most lines said about one release: the rest is counted.
const SHOWN: usize = 50;
/// The SBOM the server writes, among the files of a release that has none.
pub(crate) const SBOM: &str = "sbom.cdx.json";

/// Fetches `commit` alone in `dir`, by its hash; or by `name`, from a repository that only
/// gives what it names. A file larger than `filter` (`1m`) is left there, when the
/// repository can.
pub(crate) fn fetched(
    dir: &Path,
    url: &str,
    commit: &str,
    name: Option<&str>,
    filter: &str,
    credential: Option<&GitCredential>,
    limit: Duration,
) -> Result<(), String> {
    if url.starts_with('-') || name.is_some_and(|n| n.starts_with('-')) || !hash(commit) {
        return Err("invalid repository or commit".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    fetch_within(dir, &["init", "--quiet"], None, limit)?;
    let filter = format!("--filter=blob:limit={filter}");
    let get = |what: &str| {
        let args = ["fetch", "--quiet", "--depth", "1", &filter, "--", url, what];
        fetch_within(dir, &args, credential, limit)
    };
    get(commit).or_else(|e| match name {
        Some(name) => get(name),
        None => Err(e),
    })?;
    let head = fetch_within(dir, &["rev-parse", "FETCH_HEAD^{commit}"], None, limit)?;
    if head.trim() != commit {
        return Err(format!("it moved on from {commit}"));
    }
    Ok(())
}

/// The lockfiles of a commit, read as Git objects.
fn read_at(
    url: &str,
    commit: &str,
    name: Option<&str>,
    credential: Option<&GitCredential>,
) -> Result<Said, String> {
    let until = Instant::now() + TIME;
    let left = || until.saturating_duration_since(Instant::now());
    scratch(|dir| {
        fetched(dir, url, commit, name, "32m", credential, left())?;
        let git = |args: &[&str]| {
            if left().is_zero() {
                return Err(format!("not read within {} s", TIME.as_secs()));
            }
            fetch_within(dir, args, None, left())
        };
        let tree = git(&["ls-tree", "-r", "-z", "--full-tree", commit])?;
        // `100644 blob HASH\tPATH`: neither a link (120000) nor a submodule (160000).
        let mut files: Vec<(String, &str)> = tree
            .split('\0')
            .filter_map(|entry| {
                let (about, path) = entry.split_once('\t')?;
                let mut about = about.split(' ');
                let (mode, _, object) = (about.next()?, about.next()?, about.next()?);
                mode.starts_with("100").then(|| (path.to_owned(), object))
            })
            .collect();
        files.sort();
        let paths: Vec<String> = files.iter().map(|(p, _)| p.clone()).collect();
        let (mut read, mut size) = (0usize, 0usize);
        Ok(of_files(&paths, |path| {
            read += 1;
            if read > MOST {
                return Err(format!("not read: {MOST} are at most"));
            }
            let at = files
                .binary_search_by(|(p, _)| p.as_str().cmp(path))
                .map_err(|_| "it is not there".to_owned())?;
            let object = files[at].1;
            // One the repository kept for itself is too large, too.
            let large = || format!("too large: {} MB are read at most", LARGEST >> 20);
            let bytes: usize = git(&["cat-file", "-s", object])
                .map_err(|e| if left().is_zero() { e } else { large() })?
                .trim()
                .parse()
                .map_err(|_| large())?;
            if bytes > LARGEST {
                return Err(large());
            }
            size += bytes;
            if size > TOGETHER {
                return Err(format!(
                    "not read: {} MB are at most, all together",
                    TOGETHER >> 20
                ));
            }
            git(&["cat-file", "blob", object])
        }))
    })
}

/// A package URL to compare with one another tool wrote: without its qualifiers, encoded
/// or not.
pub(crate) fn bare(purl: &str) -> String {
    purl.split(['?', '#'])
        .next()
        .unwrap_or(purl)
        .replace("%40", "@")
        .replace("%2B", "+")
        .replace("%2b", "+")
        .replace("%2F", "/")
        .replace("%2f", "/")
}

/// The first ones. A file may be named with anything: nothing a terminal would obey.
fn capped(mut list: Vec<String>) -> Vec<String> {
    let more = list.len().saturating_sub(SHOWN);
    for one in &mut list {
        if one.contains(char::is_control) {
            *one = one.replace(char::is_control, "?");
        }
    }
    if more > 0 {
        list.truncate(SHOWN);
        list.push(format!("and {more} more"));
    }
    list
}

/// What was read, and the file made of it.
pub(crate) struct Read {
    pub(crate) said: Dependencies,
    /// The SBOM made for a release that has none.
    pub(crate) sbom: Option<Asset>,
}

/// Reads the lockfiles of the commit of `release`, which is being made; `listed` are the
/// packages of its SBOMs, if it has one. What goes wrong is in the log: the release says
/// only that nothing is known.
pub(crate) async fn read(
    server: &Shared,
    release: &Release,
    listed: Option<Vec<Component>>,
) -> Read {
    let failed = |why: &str| Read {
        said: Dependencies {
            failed: Some(why.to_owned()),
            ..Dependencies::default()
        },
        sbom: None,
    };
    let (url, commit) = (
        release.provenance.repository.clone(),
        release.provenance.commit.clone(),
    );
    if !hash(&commit) || !matches!(commit.len(), 40 | 64) {
        return failed("its commit is not known");
    }
    // A repository that gives no commit by its hash gives what the caller named.
    let named =
        |kind: &str, name: &Option<String>| name.as_deref().map(|n| format!("refs/{kind}/{n}"));
    let name = named("tags", &release.provenance.tag)
        .or_else(|| named("heads", &release.provenance.branch));
    let Ok(Ok(one)) = tokio::time::timeout(TIME, server.reading.acquire()).await else {
        return failed("too many repositories were being read");
    };
    let credential = crate::hooks::credential_for(server, &url);
    let store = server.store.clone();
    let version = release.version.clone();
    let done = tokio::task::spawn_blocking(move || {
        let said = read_at(&url, &commit, name.as_deref(), credential.as_ref())
            .map_err(|e| format!("{url}: {e}"))?;
        keep(&store, &url, &version, said, listed)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    drop(one);
    done.unwrap_or_else(|e| {
        tracing::warn!("release {}: its lockfiles: {e}", release.version);
        failed("the repository could not be read")
    })
}

/// Keeps the list of what was read among the artifacts of the server.
fn keep(
    store: &runix_artifacts::Store,
    url: &str,
    version: &str,
    said: Said,
    listed: Option<Vec<Component>>,
) -> Result<Read, String> {
    let project = url.trim_end_matches('/').trim_end_matches(".git");
    let project = project.rsplit(['/', ':']).next().unwrap_or(project);
    let whole = !said.read.is_empty() && said.unread.is_empty();
    let missing: Option<Vec<String>> = listed.as_ref().map(|listed| {
        let known: std::collections::HashSet<String> =
            listed.iter().map(|c| bare(&c.purl)).collect();
        said.packages
            .iter()
            .filter(|c| !known.contains(&bare(&c.purl)))
            .map(|c| c.purl.clone())
            .collect()
    });
    let mut dependencies = Dependencies {
        packages: said.packages.len(),
        list: None,
        read: capped(said.read.clone()),
        unread: capped(said.unread),
        not_in_sbom: missing.as_ref().map(Vec::len),
        missing: capped(missing.unwrap_or_default()),
        unpinned: said.packages.iter().filter(|c| c.unpinned).count(),
        failed: None,
    };
    if said.read.is_empty() {
        return Ok(Read {
            said: dependencies,
            sbom: None,
        });
    }
    let bom = runix_security::cyclonedx(&Inventory {
        name: project.to_owned(),
        version: version.to_owned(),
        components: said.packages,
        lockfiles: said.read,
        licenses: Default::default(),
    });
    let text = format!("{bom:#}\n");
    let sha256 = runix_artifacts::sha256_of_bytes(text.as_bytes());
    let size = store
        .put(&sha256, text.as_bytes())
        .map_err(|e| format!("its list cannot be kept: {e}"))?;
    dependencies.list = Some(sha256.clone());
    Ok(Read {
        said: dependencies,
        sbom: (listed.is_none() && whole).then(|| Asset {
            job: 0,
            job_id: String::new(),
            artifact: ATTACHED.to_owned(),
            path: SBOM.to_owned(),
            sha256,
            size,
            attached: Some(Attached {
                by: "runix".into(),
                at: crate::retention::now(),
            }),
            executable: None,
        }),
    })
}

/// The packages of a file the server kept, none when it is no SBOM.
pub(crate) fn packages(
    store: &runix_artifacts::Store,
    sha256: &str,
) -> Result<Vec<Component>, String> {
    let path = store.checked(sha256).map_err(|e| e.to_string())?;
    let text = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(std::str::from_utf8(&text)
        .ok()
        .and_then(runix_security::read_sbom)
        .map(|s| s.packages)
        .unwrap_or_default())
}
