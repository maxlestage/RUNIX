//! The source of a pull request from a fork of a private repository, given to its jobs by
//! the server.
//!
//! Its jobs run code from outside: they are never given what opens the repository. The
//! server fetches the commit itself, and its agent gets it as a bundle of Git (a file `git
//! clone` reads as a repository). When the server cannot read the fork, which is somebody
//! else's, the commit comes from the repository the pull request targets, where the forge
//! keeps it too: then with the branch it targets, and no other.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use runix_runner::credentials::GitCredential;
use runix_runner::protocol::{Source, Task};

use crate::hooks::{self, credential_for};
use crate::{Pipeline, Shared, refuse, running_on};

/// The bundles held at once: the jobs of a pipeline start together.
const HELD: usize = 8;

/// Git, for the whole history of a repository.
const LONGEST: Duration = Duration::from_secs(900);

/// What the forges call the head of a pull (or merge) request in the repository it targets.
pub(crate) fn heads(number: u64) -> [String; 2] {
    [
        format!("refs/pull/{number}/head"),
        format!("refs/merge-requests/{number}/head"),
    ]
}

/// Whether the server may give its jobs the source of a pipeline they may not clone.
pub(crate) fn gives(server: &Shared, pipeline: &Pipeline) -> bool {
    let opens = |url: &String| credential_for(server, url).is_some();
    pipeline.fork
        && (opens(&pipeline.source.repository) || pipeline.target.as_ref().is_some_and(opens))
}

/// A folder of its own with the bundle in it, removed once nobody reads it.
struct Bundle(PathBuf);

impl Bundle {
    fn file(&self) -> PathBuf {
        self.0.join("bundle")
    }
}

impl Drop for Bundle {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Slot = Arc<tokio::sync::Mutex<Option<Arc<Bundle>>>>;

/// The bundles made last, by the source they hold.
#[derive(Default)]
pub(crate) struct Bundles(std::sync::Mutex<VecDeque<(Source, Slot)>>);

impl Bundles {
    /// The place of the bundle of a source: whoever holds it makes it, the others wait.
    fn slot(&self, source: &Source) -> Slot {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, slot)) = held.iter().find(|(s, _)| s == source) {
            return slot.clone();
        }
        let slot = Slot::default();
        held.push_back((source.clone(), slot.clone()));
        if held.len() > HELD {
            held.pop_front();
        }
        slot
    }
}

/// What a bundle is made of.
struct Wanted {
    source: Source,
    credential: Option<GitCredential>,
    /// The repository the pull request targets, what opens it, and the branch it targets.
    target: Option<(String, Option<GitCredential>, Option<String>)>,
    number: Option<u64>,
}

impl Wanted {
    /// Fetched into `dir`, then written to `file`.
    fn bundle(&self, dir: &Path, file: &Path) -> Result<(), String> {
        let head = self.source.revision.as_str();
        if !hooks::hash(head) {
            return Err("the commit is not a hash".into());
        }
        hooks::git_in(dir, &["init", "--quiet", "--bare"], None)?;
        self.fork(dir, head)
            .or_else(|why| self.targeted(dir, head).ok_or(why))?;
        let file = file.to_string_lossy();
        hooks::git_in(dir, &["bundle", "create", "--quiet", &file, "--all"], None).map(|_| ())
    }

    /// The fork, as a clone has it.
    fn fork(&self, dir: &Path, head: &str) -> Result<(), String> {
        let ours = self.credential.as_ref();
        let all = "+refs/heads/*:refs/heads/*";
        fetch(dir, &self.source.repository, &["--tags"], &[all], ours)?;
        if there(dir, head) {
            return Ok(());
        }
        // No branch has it any more.
        let alone = format!("+{head}:refs/heads/runix-source");
        fetch(dir, &self.source.repository, &[], &[&alone], ours)
    }

    /// The commit, in the repository the pull request targets.
    fn targeted(&self, dir: &Path, head: &str) -> Option<()> {
        let (url, credential, base) = self.target.as_ref()?;
        let number = self.number?;
        let base = base
            .as_ref()
            .map(|b| format!("+refs/heads/{b}:refs/heads/{b}"));
        let mut names = vec![head.to_owned()];
        names.extend(heads(number));
        names.iter().find_map(|name| {
            let mut what = vec![format!("+{name}:refs/heads/pull/{number}")];
            what.extend(base.clone());
            let what: Vec<&str> = what.iter().map(String::as_str).collect();
            fetch(dir, url, &[], &what, credential.as_ref()).ok()?;
            there(dir, head).then_some(())
        })
    }
}

fn fetch(
    dir: &Path,
    url: &str,
    more: &[&str],
    what: &[&str],
    credential: Option<&GitCredential>,
) -> Result<(), String> {
    if url.starts_with('-') {
        return Err("invalid repository".into());
    }
    let mut args = vec!["fetch", "--quiet"];
    args.extend(more);
    args.extend(["--", url]);
    args.extend(what);
    hooks::fetch_within(dir, &args, credential, LONGEST).map(|_| ())
}

fn there(dir: &Path, commit: &str) -> bool {
    let commit = format!("{commit}^{{commit}}");
    hooks::git_in(dir, &["cat-file", "-e", &commit], None).is_ok()
}

async fn made(server: Shared, wanted: Wanted) -> Result<Arc<Bundle>, String> {
    let slot = server.sources.slot(&wanted.source);
    let mut slot = slot.lock().await;
    if let Some(bundle) = &*slot {
        return Ok(bundle.clone());
    }
    let bundle = tokio::task::spawn_blocking(move || {
        let bundle = Bundle(hooks::folder("bundle")?);
        hooks::scratch(|dir| wanted.bundle(dir, &bundle.file()))?;
        Ok::<_, String>(Arc::new(bundle))
    })
    .await
    .map_err(|e| e.to_string())??;
    *slot = Some(bundle.clone());
    Ok(bundle)
}

/// `GET /api/v1/agents/jobs/{pipeline}/{job}/source`: the repository of the job, as a bundle
/// of Git, when the server gives it.
pub(crate) async fn give(
    State(server): State<Shared>,
    headers: HeaderMap,
    axum::extract::Path((pipeline, job)): axum::extract::Path<(u64, usize)>,
) -> Response {
    let wanted = {
        let mut inner = server.inner.lock().await;
        if let Err(refusal) = running_on(&mut inner, &headers, Task { pipeline, job }, None) {
            return refusal.into_response();
        }
        let found = inner.pipelines.iter().find(|p| p.id == pipeline);
        let Some(p) = found.filter(|p| gives(&server, p)) else {
            return refuse(
                StatusCode::NOT_FOUND,
                "the server gives the source of a pull request from a fork of a repository it has a credential for, and no other",
            )
            .into_response();
        };
        Wanted {
            source: p.source.clone(),
            credential: credential_for(&server, &p.source.repository),
            target: (p.target.clone())
                .map(|url| (url.clone(), credential_for(&server, &url), p.base.clone())),
            number: p.pull_request,
        }
    };
    // Whoever asked may be gone (a proxy that waits no longer): asked again, it is there.
    let bundle = match tokio::spawn(made(server, wanted)).await {
        Ok(Ok(bundle)) => bundle,
        Ok(Err(why)) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, why).into_response(),
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let opened = async {
        let file = tokio::fs::File::open(bundle.file()).await?;
        let size = file.metadata().await?.len();
        std::io::Result::Ok((file, size))
    };
    let (file, size) = match opened.await {
        Ok(opened) => opened,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // Kept until it is read.
    let read = tokio_util::io::ReaderStream::new(file).map(move |bytes| {
        let _kept = &bundle;
        bytes
    });
    let mut response = Body::from_stream(read).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    response
}
