//! The provenance of what a pipeline built: a statement in the formats of in-toto and
//! SLSA (`runix-provenance`), signed by the server when the pipeline passes, that anybody
//! checks later with the public key alone.
//!
//! What it says of the origin was seen by the server itself. A revision submitted is
//! resolved against the repository before the pipeline is made (a branch that moves
//! between two of its jobs does not change what they build); then, while the jobs run,
//! the workflow submitted is compared with that of the commit. What the caller declares
//! and the repository does not confirm (a tag, a branch) is named as declared.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_executor::Status;
use runix_provenance as slsa;
use runix_provenance::Origin;
use runix_runner::credentials::GitCredential;
use runix_runner::protocol::{JobState, Release, Source};
use serde::{Deserialize, Serialize};

use crate::hooks::{WORKFLOW, fetch_within, hash, scratch};
use crate::includes::Reader;
use crate::{Inner, Pipeline, Shared, refuse};

/// How long a repository has to say its branches and tags: the caller waits for it.
const NAMING: Duration = Duration::from_secs(10);
/// How long it has to give a commit, while the jobs run.
const READING: Duration = Duration::from_secs(120);
/// How many repositories are read at once.
pub(crate) const AT_ONCE: usize = 8;

/// Where a pipeline comes from, as far as the server saw by itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Proven {
    /// None while its workflow is compared with that of its commit.
    pub(crate) origin: Option<Origin>,
    /// Its commit, whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    /// The SHA-256 of the text of its workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflow: Option<String>,
    /// The branch or the tag at that commit, once confirmed: `refs/tags/v1.2.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    event: Option<String>,
    /// What the caller said and nothing confirmed.
    #[serde(default)]
    declared: slsa::Declared,
}

impl Proven {
    /// Its commit, whole, when the server saw it.
    pub(crate) fn commit(&self) -> Option<&str> {
        self.commit.as_deref()
    }

    /// Its workflow was read at the commit by the server; `reference` was named by the
    /// repository, or by its forge in a message it signed. A pull request of a fork is on
    /// no branch of the repository.
    pub(crate) fn read(
        commit: &str,
        workflow: &str,
        reference: &str,
        fork: bool,
        event: Option<String>,
    ) -> Proven {
        Proven {
            origin: Some(if fork {
                Origin::Unreferenced
            } else {
                Origin::Commit
            }),
            commit: Some(commit.to_owned()),
            workflow: Some(runix_artifacts::sha256_of_bytes(workflow.as_bytes())),
            reference: (!fork).then(|| reference.to_owned()),
            event,
            declared: slsa::Declared::default(),
        }
    }

    /// Its server stopped before the comparison ended: nothing is known of it.
    pub(crate) fn after_restart(mut self) -> Proven {
        self.origin.get_or_insert(Origin::Unresolved);
        self
    }
}

/// What a caller asks for, before anything of it is confirmed.
pub(crate) struct Asked<'a> {
    pub(crate) branch: Option<&'a str>,
    pub(crate) tag: Option<&'a str>,
    pub(crate) event: Option<&'a str>,
}

/// The branches and the tags of a repository, and its `HEAD`: each with its commit (that
/// of the commit an annotated tag points to).
struct Named(Vec<(String, String)>);

impl Named {
    fn of(source: &Source, credential: Option<&GitCredential>) -> Result<Named, String> {
        if source.repository.starts_with('-') {
            return Err("invalid repository".into());
        }
        let said = fetch_within(
            &std::env::temp_dir(),
            &[
                "ls-remote",
                "--",
                &source.repository,
                "HEAD",
                "refs/heads/*",
                "refs/tags/*",
            ],
            credential,
            NAMING,
        )?;
        let mut named: Vec<(String, String)> = Vec::new();
        for line in said.lines() {
            let Some((commit, name)) = line.split_once('\t') else {
                continue;
            };
            if !hash(commit) {
                continue;
            }
            match name.strip_suffix("^{}") {
                // The commit of the annotated tag of the line before.
                Some(tag) => match named.iter_mut().rev().find(|(n, _)| n == tag) {
                    Some(entry) => commit.clone_into(&mut entry.1),
                    None => named.push((tag.to_owned(), commit.to_owned())),
                },
                None => named.push((name.to_owned(), commit.to_owned())),
            }
        }
        Ok(Named(named))
    }

    fn at(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, commit)| commit.as_str())
    }

    /// The commit `revision` names, as Git reads it, and the branch or the tag it is.
    fn resolve(&self, revision: &str) -> Option<(String, Option<String>)> {
        if whole(revision) {
            return Some((revision.to_ascii_lowercase(), None));
        }
        for name in [
            revision.to_owned(),
            format!("refs/tags/{revision}"),
            format!("refs/heads/{revision}"),
        ] {
            if let Some(commit) = self.at(&name) {
                return Some((commit.to_owned(), (name != "HEAD").then_some(name)));
            }
        }
        if revision.len() < 7 || !hash(revision) {
            return None;
        }
        // Abbreviated: the only commit at a branch or a tag that starts so.
        let short = revision.to_ascii_lowercase();
        let mut found = self
            .0
            .iter()
            .map(|(_, c)| c)
            .filter(|c| c.starts_with(&short));
        let commit = found.next()?;
        found.all(|c| c == commit).then(|| (commit.clone(), None))
    }

    /// Whether a branch or a tag is at `commit`.
    fn lead_to(&self, commit: &str) -> bool {
        self.0.iter().any(|(n, c)| n != "HEAD" && c == commit)
    }
}

/// What the branches and the tags of a repository say of a revision, and of what the
/// caller declared.
struct Found {
    commit: String,
    reference: Option<String>,
    /// What is not confirmed.
    declared: slsa::Declared,
    /// A name to ask for when the repository gives no commit by its hash.
    name: Option<String>,
    referenced: bool,
}

impl Found {
    fn of(named: &Named, revision: &str, asked: &slsa::Declared) -> Option<Found> {
        let (commit, itself) = named.resolve(revision)?;
        let confirmed = |kind: &str, asked: &Option<String>| {
            let name = format!("refs/{kind}/{}", asked.as_deref()?);
            (named.at(&name) == Some(commit.as_str())).then_some(name)
        };
        let tag = confirmed("tags", &asked.tag);
        let branch = confirmed("heads", &asked.branch);
        Some(Found {
            declared: slsa::Declared {
                revision: None,
                tag: asked.tag.clone().filter(|_| tag.is_none()),
                branch: asked.branch.clone().filter(|_| branch.is_none()),
            },
            // A caller who declares a tag nobody knows is not given the name of the
            // branch either: what they asked for is not what was found.
            reference: match (&asked.tag, &asked.branch) {
                (Some(_), _) => tag,
                (None, Some(_)) => branch,
                (None, None) => itself.clone(),
            },
            name: itself.or_else(|| {
                named
                    .0
                    .iter()
                    .find(|(n, c)| n != "HEAD" && *c == commit)
                    .map(|(n, _)| n.clone())
            }),
            referenced: named.lead_to(&commit),
            commit,
        })
    }
}

/// What is left to compare, for a pipeline that was made.
pub(crate) struct Comparing {
    source: Source,
    text: String,
    asked: slsa::Declared,
    /// None: the repository was not asked yet, the commit was given whole.
    found: Option<Found>,
}

/// Resolves the revision of `source` against its repository, and changes it for the
/// commit it is now; what is confirmed of what the caller `asked`, and what is left to
/// compare. A commit given whole does not make the caller wait: the repository is asked
/// while the jobs run. What goes wrong is in the log of the server, never in its answer:
/// a caller is not told what the server could reach.
pub(crate) async fn resolve(
    server: &Shared,
    source: &mut Source,
    asked: Asked<'_>,
    text: &str,
) -> (Proven, Option<Comparing>) {
    let mut proven = Proven {
        origin: Some(Origin::Unresolved),
        commit: None,
        workflow: Some(runix_artifacts::sha256_of_bytes(text.as_bytes())),
        reference: None,
        event: asked.event.map(str::to_owned),
        declared: slsa::Declared {
            revision: Some(source.revision.clone()),
            tag: asked.tag.map(str::to_owned),
            branch: asked.branch.map(str::to_owned),
        },
    };
    let mut comparing = Comparing {
        source: source.clone(),
        text: text.to_owned(),
        asked: proven.declared.clone(),
        found: None,
    };
    if whole(&source.revision) {
        source.revision.make_ascii_lowercase();
        comparing.source.clone_from(source);
        proven.origin = None;
        return (proven, Some(comparing));
    }
    let named = {
        let Ok(Ok(_one)) = tokio::time::timeout(NAMING, server.reading.acquire()).await else {
            tracing::warn!(
                "{}: not resolved, {AT_ONCE} repositories are being read already",
                source.repository
            );
            return (proven, None);
        };
        let credential = crate::hooks::credential_for(server, &source.repository);
        let source = source.clone();
        tokio::task::spawn_blocking(move || Named::of(&source, credential.as_ref()))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r)
    };
    let named = match named {
        Ok(named) => named,
        Err(e) => {
            tracing::warn!("{}: its branches and tags: {e}", source.repository);
            return (proven, None);
        }
    };
    let Some(found) = Found::of(&named, &source.revision, &proven.declared) else {
        tracing::warn!(
            "{}: {} is no branch, no tag and no commit of theirs",
            source.repository,
            source.revision
        );
        return (proven, None);
    };
    proven.origin = None;
    source.revision.clone_from(&found.commit);
    comparing.source.clone_from(source);
    comparing.found = Some(found);
    (proven, Some(comparing))
}

/// Whether `revision` is the hash of a commit, whole.
fn whole(revision: &str) -> bool {
    hash(revision) && matches!(revision.len(), 40 | 64)
}

impl Comparing {
    /// Reads the workflow at the commit: is it the one submitted?
    fn origin(
        &self,
        found: &Found,
        credential: Option<&GitCredential>,
        reader: &Reader,
    ) -> Result<Origin, String> {
        scratch(|dir| {
            let (url, commit) = (&self.source.repository, &self.source.revision);
            // The workflow only is read: not the large files.
            crate::dependencies::fetched(
                dir,
                url,
                commit,
                found.name.as_deref(),
                "1m",
                credential,
                READING,
            )?;
            // A commit without a workflow is not where this one comes from. What is not
            // text is never the same as a text.
            let show = format!("{commit}:{WORKFLOW}");
            let there = fetch_within(dir, &["show", &show], None, READING).ok();
            // With the files it includes, those of other repositories as they are now.
            let there = there.and_then(|text| reader.whole(dir, &text, &self.source).ok());
            Ok(match there {
                Some(text) if text == self.text && !text.contains('\u{fffd}') => {
                    if found.referenced {
                        Origin::Commit
                    } else {
                        Origin::Unreferenced
                    }
                }
                _ => Origin::Caller,
            })
        })
    }

    /// Compares, beside the jobs of pipeline `id`, and signs its provenance if it passed
    /// meanwhile.
    pub(crate) fn go(mut self, server: &Shared, id: u64) {
        let server = Arc::clone(server);
        tokio::spawn(async move {
            let one = server.reading.acquire().await;
            let credential = crate::hooks::credential_for(&server, &self.source.repository);
            let reader = Reader::new(&server, false);
            let found = tokio::task::spawn_blocking(move || -> Result<_, String> {
                let found = match self.found.take() {
                    Some(found) => found,
                    None => {
                        let named = Named::of(&self.source, credential.as_ref())?;
                        Found::of(&named, &self.source.revision, &self.asked)
                            .ok_or("no such commit")?
                    }
                };
                let origin = self
                    .origin(&found, credential.as_ref(), &reader)
                    .map_err(|e| format!("{}: {e}", self.source.repository));
                Ok((found, origin))
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            drop(one);
            let (found, origin) = match found {
                Ok((found, origin)) => (Some(found), origin),
                Err(e) => (None, Err(e)),
            };
            let origin = origin.unwrap_or_else(|e| {
                tracing::warn!("the workflow of pipeline {id} is not compared: {e}");
                Origin::Unresolved
            });
            let mut inner = server.inner.lock().await;
            // Those that replay it wait for the same answer.
            let mut same = vec![id];
            for p in &mut inner.pipelines {
                if p.id != id && !p.replay_of.is_some_and(|of| same.contains(&of)) {
                    continue;
                }
                same.push(p.id);
                let Some(proven) = p.proven.as_mut().filter(|p| p.origin.is_none()) else {
                    continue;
                };
                proven.origin = Some(origin);
                if let Some(found) = &found {
                    proven.commit = Some(found.commit.clone());
                    proven.reference.clone_from(&found.reference);
                    proven.declared.clone_from(&found.declared);
                }
                p.proven_saved = false;
            }
            server.persist_quietly(&mut inner).await;
        });
    }
}

/// Signs the provenance of each pipeline that has just passed; forgets that of one that
/// runs again.
pub(crate) fn attest(server: &crate::Server, inner: &mut Inner) {
    for p in &mut inner.pipelines {
        if !p.done {
            if p.sealed {
                p.sealed = false;
                if p.attested.take().is_some() {
                    p.proven_saved = false;
                }
            }
            continue;
        }
        if p.sealed {
            continue;
        }
        let Some(origin) = p.proven.as_ref().map(|proven| proven.origin) else {
            p.sealed = true;
            continue;
        };
        // Still compared: signed once it is known.
        let Some(origin) = origin else { continue };
        p.sealed = true;
        if crate::outcome(p) != Some(runix_executor::Outcome::Passed) {
            continue;
        }
        let Ok(key) = &server.signing else { continue };
        let Some(statement) = statement(server, p, origin) else {
            continue;
        };
        p.attested = Some(slsa::Signed {
            key: key.public(),
            envelope: slsa::Envelope::of(&statement, |bytes| key.sign_bytes(bytes)),
        });
        p.proven_saved = false;
    }
}

/// Who builds: the name the owner gave, or the address of the server, or else its key.
fn builder(server: &crate::Server) -> String {
    let forge = &server.config.forge;
    if let Some(id) = &forge.builder_id {
        return id.clone();
    }
    if let Some(url) = &forge.public_url {
        return url.trim_end_matches('/').to_owned();
    }
    let key = server
        .signing
        .as_ref()
        .map(|k| k.public())
        .unwrap_or_default();
    format!(
        "urn:runix:server:{}",
        runix_artifacts::sha256_of_bytes(key.as_bytes())
    )
}

/// An address without who asks (`https://user:token@host/…`): a provenance is given away.
fn bare(repository: &str) -> String {
    match repository.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
            format!("{scheme}://{host}{path}")
        }
        None => repository.to_owned(),
    }
}

/// The address of a repository as a dependency names it.
fn git_uri(repository: &str) -> String {
    let bare = bare(repository);
    if bare.contains("://") {
        return format!("git+{bare}");
    }
    // `git@host:path`, as SSH writes it.
    match bare.split_once(':') {
        Some((host, path)) if !host.contains('/') && host.len() > 1 => {
            format!("git+ssh://{host}/{path}")
        }
        _ => format!("git+file://{bare}"),
    }
}

/// The toolchains and the images of the jobs, as their agents say them: each archive
/// where it was and its SHA-256, each image by its digest; once.
fn built_with(p: &crate::Pipeline) -> Vec<slsa::Dependency> {
    let sha256 = |text: &str| {
        let hex = text.strip_prefix("sha256:").unwrap_or(text);
        (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hex.to_ascii_lowercase())
    };
    let toolchains = p.jobs.iter().flat_map(|j| &j.toolchains).filter_map(|t| {
        let url = t.url.as_ref().filter(|u| u.starts_with("https://"))?;
        Some((url.clone(), sha256(t.sha256.as_deref()?)?))
    });
    let images = p.jobs.iter().flat_map(|j| &j.images).filter_map(|i| {
        let digest = sha256(i.digest.as_deref()?)?;
        Some((image_uri(&i.name, &digest), digest))
    });
    let all: std::collections::BTreeSet<(String, String)> = toolchains.chain(images).collect();
    all.into_iter()
        .map(|(uri, sha256)| slsa::Dependency {
            uri,
            digest: slsa::Resolved {
                git_commit: None,
                sha256: Some(sha256),
            },
        })
        .collect()
}

/// The package URL of an image: `pkg:docker/rust@sha256:…?tag=1`, with its registry when
/// it is not that of Docker.
fn image_uri(name: &str, digest: &str) -> String {
    let name = name.split('@').next().unwrap_or(name);
    let (name, tag) = match name.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, Some(tag)),
        _ => (name, None),
    };
    let (registry, path) = match name.split_once('/') {
        Some((host, path)) if host.contains(['.', ':']) || host == "localhost" => {
            (Some(host), path)
        }
        _ => (None, name),
    };
    let more: Vec<String> = registry
        .map(|r| format!("repository_url={r}"))
        .into_iter()
        .chain(tag.map(|t| format!("tag={t}")))
        .collect();
    let more = if more.is_empty() {
        String::new()
    } else {
        format!("?{}", more.join("&"))
    };
    format!("pkg:docker/{path}@sha256:{digest}{more}")
}

/// What the server says of a pipeline that passed; none when it kept no file.
fn statement(server: &crate::Server, p: &Pipeline, origin: Origin) -> Option<slsa::Statement> {
    let proven = p.proven.as_ref()?;
    // The files of the jobs that passed: one kept by a job that failed, though it was
    // allowed to, was not built by a build that passed.
    let mut files: Vec<(&str, String, &str)> = Vec::new();
    for (job, planned) in p.jobs.iter().zip(&p.plan.jobs) {
        if job.state != JobState::Done(Status::Passed) {
            continue;
        }
        for artifact in &job.artifacts {
            // As the server received it, or not at all.
            if let Some(why) =
                crate::artifacts::unsigned(server, &p.source, p.id, &planned.id, artifact)
            {
                tracing::warn!("not in the provenance of pipeline {}: {why}", p.id);
                continue;
            }
            files.extend(artifact.files.iter().map(|f| {
                (
                    planned.id.as_str(),
                    format!("{}/{}", artifact.name, f.path),
                    f.sha256.as_str(),
                )
            }));
        }
    }
    if files.is_empty() {
        return None;
    }
    // `ARTIFACT/PATH`, with its job when two have the same.
    let mut seen = std::collections::HashMap::<String, usize>::new();
    for (_, name, _) in &files {
        *seen.entry(name.clone()).or_default() += 1;
    }
    let subject = files
        .into_iter()
        .map(|(job, name, sha256)| slsa::Subject {
            name: if seen.get(&name) == Some(&1) {
                name
            } else {
                format!("{job}/{name}")
            },
            digest: slsa::Digests {
                sha256: sha256.to_owned(),
            },
        })
        .collect();
    let base = builder(server);
    let id = if origin == Origin::Commit {
        base.clone()
    } else {
        format!("{base}{}", slsa::UNVERIFIED)
    };
    let jobs = p
        .jobs
        .iter()
        .zip(&p.plan.jobs)
        .map(|(job, planned)| {
            let tools = job.tools.iter().map(|t| (&t.name, &t.version));
            let given = job.toolchains.iter().map(|t| (&t.language, &t.version));
            slsa::BuildJob {
                id: planned.id.clone(),
                result: crate::observe::state_name(&job.state).to_owned(),
                tools: tools
                    .chain(given)
                    .map(|(name, version)| (name.to_string(), version.to_string().into()))
                    .collect(),
                federated: planned
                    .actions
                    .iter()
                    .any(|a| matches!(a, runix_workflow::Action::Federate { .. })),
            }
        })
        .collect();
    let at = |t: Option<std::time::SystemTime>| {
        t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| runix_audit::iso8601(d.as_secs()))
    };
    let declared = (proven.declared != slsa::Declared::default()).then(|| proven.declared.clone());
    let version = [("runix".to_owned(), env!("CARGO_PKG_VERSION").into())];
    Some(slsa::Statement::new(
        subject,
        slsa::Predicate {
            build_definition: slsa::BuildDefinition {
                build_type: slsa::BUILD_TYPE.into(),
                external_parameters: slsa::External {
                    source: slsa::BuildSource {
                        repository: bare(&p.source.repository),
                        reference: proven.reference.clone(),
                    },
                    workflow: slsa::BuildWorkflow {
                        path: WORKFLOW.into(),
                        sha256: proven.workflow.clone(),
                        origin,
                    },
                    event: proven.event.clone().unwrap_or_else(|| "manual".into()),
                    approved: p.approve.clone(),
                    parameters: (p.plan.parameters.iter())
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect(),
                },
                internal_parameters: slsa::Internal {
                    jobs,
                    declared,
                    replay_of: p.replay_of,
                    reported_by_agent: [
                        "jobs[].result",
                        "jobs[].tools",
                        "resolvedDependencies[].digest.sha256",
                    ]
                    .map(Into::into)
                    .into(),
                },
                resolved_dependencies: proven
                    .commit
                    .iter()
                    .map(|commit| slsa::Dependency {
                        uri: git_uri(&p.source.repository),
                        digest: slsa::Resolved {
                            git_commit: Some(commit.clone()),
                            sha256: None,
                        },
                    })
                    .chain(built_with(p))
                    .collect(),
            },
            run_details: slsa::RunDetails {
                builder: slsa::Builder {
                    id,
                    version: version.into_iter().collect(),
                },
                metadata: slsa::Metadata {
                    invocation_id: if base.starts_with("urn:") {
                        format!("{base}:pipeline:{}", p.id)
                    } else {
                        format!("{base}/pipelines/{}", p.id)
                    },
                    started_on: at(p.jobs.iter().filter_map(|j| j.started).min()),
                    finished_on: at(p.jobs.iter().filter_map(|j| j.ended).max()),
                },
            },
        },
    ))
}

/// A provenance in the form asked: a DSSE envelope on one line, or (`sigstore`) the
/// Sigstore bundle cosign reads.
fn given(signed: &slsa::Signed, sigstore: bool) -> Response {
    let said = if sigstore {
        signed.bundle()
    } else {
        Ok(signed.line())
    };
    match said {
        Ok(text) => ([(header::CONTENT_TYPE, "application/json")], text).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct Asking {
    #[serde(default)]
    format: Option<String>,
}

/// `GET /api/v1/pipelines/{pipeline}/provenance`.
pub(crate) async fn get(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(asking): Query<Asking>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let sigstore = match asking.format.as_deref() {
        None | Some("dsse") => false,
        Some("sigstore") => true,
        Some(other) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("format {other}: dsse or sigstore"),
            )
            .into_response();
        }
    };
    let inner = server.inner.lock().await;
    let Some(p) = inner.pipelines.iter().find(|p| p.id == id) else {
        return refuse(StatusCode::NOT_FOUND, "no such pipeline").into_response();
    };
    match &p.attested {
        Some(signed) => given(signed, sigstore),
        None => refuse(
            StatusCode::NOT_FOUND,
            format!("pipeline #{id} has no provenance: {}", why_none(&server, p)),
        )
        .into_response(),
    }
}

/// The origin of the workflow a pipeline's signed provenance tells, when it has one.
pub(crate) fn signed(p: &Pipeline) -> Option<Origin> {
    p.attested.as_ref()?;
    p.proven.as_ref()?.origin
}

/// Why a pipeline has no provenance.
fn why_none(server: &crate::Server, p: &Pipeline) -> String {
    match &p.proven {
        None => "it is a debug run or a deployment, or it ran before the server signed any".into(),
        Some(_) if !p.done => "it has not ended".into(),
        Some(proven) if proven.origin.is_none() => {
            "its workflow is still compared with that of its commit: ask again".into()
        }
        Some(_) => match (&server.signing, crate::outcome(p)) {
            (Err(e), _) => format!("the server has no key to sign it: {e}"),
            (_, Some(runix_executor::Outcome::Passed)) => {
                "no job of it that passed kept an artifact".into()
            }
            _ => "it did not pass".into(),
        },
    }
}

/// Waits for the workflow of pipeline `id` to be compared: what is made from the pipeline
/// carries its provenance.
pub(crate) async fn compared(server: &Shared, id: u64) {
    let until = tokio::time::Instant::now() + READING;
    loop {
        {
            let inner = server.inner.lock().await;
            let pending = inner
                .pipelines
                .iter()
                .find(|p| p.id == id && p.done)
                .and_then(|p| p.proven.as_ref())
                .is_some_and(|proven| proven.origin.is_none());
            if !pending {
                return;
            }
        }
        if tokio::time::Instant::now() >= until {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The files of a release its provenance is in, beside those it is made of.
pub(crate) const FILES: [&str; 2] = ["provenance.intoto.jsonl", "provenance.sigstore.json"];

/// One of [`FILES`], for `release`: only when the workflow is that of the commit. Another
/// tool would check the signature and the file, and not see that nobody verified the
/// rest.
pub(crate) fn of_release(release: &Release, file: &str) -> Response {
    let none = |why: String| {
        refuse(
            StatusCode::NOT_FOUND,
            format!(
                "release {} has no provenance to give: {why}",
                release.version
            ),
        )
        .into_response()
    };
    let Some(signed) = &release.attested else {
        return none(format!(
            "pipeline #{} had none when the release was made",
            release.provenance.pipeline
        ));
    };
    match signed.statement().map(|s| s.origin()) {
        Some(Origin::Commit) => given(signed, file == FILES[1]),
        Some(origin) => none(format!(
            "{} (it is with its pipeline, `runix artifacts provenance --pipeline {}`)",
            origin.says(),
            release.provenance.pipeline
        )),
        None => none("it cannot be read".into()),
    }
}

/// `GET /api/v1/signing-key.pem`, without a token: a public key is for everybody.
pub(crate) async fn public_key(State(server): State<Shared>) -> Response {
    let key = server
        .signing
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|key| slsa::keys(&key.public()));
    match key.as_deref() {
        Ok([key, ..]) => (
            [(header::CONTENT_TYPE, "application/x-pem-file")],
            slsa::pem(key),
        )
            .into_response(),
        Ok([]) => refuse(StatusCode::SERVICE_UNAVAILABLE, "no key").into_response(),
        Err(e) => refuse(StatusCode::SERVICE_UNAVAILABLE, e.clone()).into_response(),
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn a_revision_is_resolved_as_git_does() {
        let (one, two, three) = (
            "1".repeat(40),
            "2".repeat(40),
            format!("22{}", "3".repeat(38)),
        );
        let named = Named(vec![
            ("HEAD".into(), one.clone()),
            ("refs/heads/main".into(), one.clone()),
            ("refs/heads/v1".into(), two.clone()),
            ("refs/tags/v1".into(), three.clone()),
        ]);
        let said = |r: &str| named.resolve(r);
        assert_eq!(said("HEAD"), Some((one.clone(), None)));
        assert_eq!(
            said("main"),
            Some((one.clone(), Some("refs/heads/main".into())))
        );
        // A tag before a branch of the same name.
        assert_eq!(
            said("v1"),
            Some((three.clone(), Some("refs/tags/v1".into())))
        );
        assert_eq!(
            said("refs/heads/v1"),
            Some((two.clone(), Some("refs/heads/v1".into())))
        );
        assert_eq!(said(&"a".repeat(40)), Some(("a".repeat(40), None)));
        assert_eq!(said("1111111"), Some((one.clone(), None)));
        assert_eq!(said("2222222"), Some((two.clone(), None)));
        for unknown in ["111", "other", "9999999", ""] {
            assert_eq!(said(unknown), None, "{unknown}");
        }
        assert!(named.lead_to(&two) && !named.lead_to(&"a".repeat(40)));
    }

    #[test]
    fn an_address_is_given_without_who_asks() {
        for (address, expected) in [
            (
                "https://me:token@example.org/a/b.git",
                "git+https://example.org/a/b.git",
            ),
            ("https://example.org/a@b", "git+https://example.org/a@b"),
            (
                "git@example.org:a/b.git",
                "git+ssh://git@example.org/a/b.git",
            ),
            ("/srv/git/app", "git+file:///srv/git/app"),
        ] {
            assert_eq!(git_uri(address), expected);
        }
    }
}
