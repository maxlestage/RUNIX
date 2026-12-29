//! Releases: a version made from a pipeline that is done, with its notes, the checksums
//! of its assets (the artifacts of the pipeline) and its provenance (commit, pipeline,
//! jobs, the machines and tools that built it, its tests). Draft, then published,
//! then unpublished if need be; never deleted, so that its history stays.
//!
//! A pipeline that failed or waits for an approval makes no release. A hybrid pipeline
//! (with simulated jobs) only makes a simulated release, which is never published: a
//! simulated result is never presented as a real one.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_executor::{Outcome, Status};
use runix_runner::protocol::{
    Asset, Checked, JobProvenance, JobState, Lineage, LineageDeployment, Link, LinkCheck,
    NewRelease, Provenance, Release, ReleaseState, Source, StoredArtifact,
};

use runix_security::vulns::Finding;
use std::collections::HashSet;

use crate::keys::Judged;
use crate::{Pipeline, Refusal, Shared, refuse, view};

/// `1.2.0`, `v1.2.0`, `2.0.0-beta.1`, `1.0.0+build.5`: a semantic version.
pub(crate) fn valid_version(version: &str) -> bool {
    let rest = version.strip_prefix('v').unwrap_or(version);
    let (core, extra) = match rest.find(['-', '+']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let numbers: Vec<&str> = core.split('.').collect();
    numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()))
        && extra
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.'))
        && extra.len() <= 64
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn result(state: &JobState) -> String {
    match state {
        JobState::Done(Status::Passed) => "passed".into(),
        JobState::Done(Status::Simulated) => "simulated".into(),
        JobState::Done(Status::Skipped(why)) => format!("skipped ({why})"),
        JobState::Done(Status::Reused(run)) => format!("reused from #{run}"),
        JobState::Done(other) => format!("{other:?}").to_lowercase(),
        JobState::Queued => "queued".into(),
        JobState::Running => "running".into(),
    }
}

/// A release of a pipeline, or why it cannot have one.
pub(crate) fn make(request: &NewRelease, pipeline: &Pipeline) -> Result<Release, Refusal> {
    if !valid_version(&request.version) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "`{}` is not a version: MAJOR.MINOR.PATCH, e.g. 1.2.0 or v2.0.0-beta.1",
                request.version
            ),
        ));
    }
    if let (Some(of), Some(_)) = (
        pipeline.replay_of,
        pipeline.rebuild.as_ref().and_then(|r| r.job),
    ) {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "pipeline #{} only builds a job of #{of} again, to compare: the release is made from #{of}",
                pipeline.id
            ),
        ));
    }
    let v = view(pipeline);
    let simulated = match v.outcome {
        None => {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("pipeline #{} is not done yet", pipeline.id),
            ));
        }
        Some(Outcome::Failed) => {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("pipeline #{} failed: no release from it", pipeline.id),
            ));
        }
        Some(Outcome::Waiting) => {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("pipeline #{} waits for an approval", pipeline.id),
            ));
        }
        Some(Outcome::Cancelled) => {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "pipeline #{} was cancelled: no release from it",
                    pipeline.id
                ),
            ));
        }
        Some(Outcome::Hybrid) if !request.simulated => {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "pipeline #{} has simulated jobs: only a simulated release can be made from it (simulated: true), and it is never published",
                    pipeline.id
                ),
            ));
        }
        Some(Outcome::Hybrid) => true,
        Some(Outcome::Passed) => request.simulated,
    };
    let mut assets = Vec::new();
    for (index, job) in pipeline.jobs.iter().enumerate() {
        for artifact in &job.artifacts {
            for file in &artifact.files {
                assets.push(Asset {
                    job: index,
                    job_id: pipeline.plan.jobs[index].id.clone(),
                    artifact: artifact.name.clone(),
                    path: file.path.clone(),
                    sha256: file.sha256.clone(),
                    size: file.size,
                    attached: None,
                    executable: file.executable,
                });
            }
        }
    }
    let provenance = Provenance {
        repository: pipeline.source.repository.clone(),
        commit: pipeline.source.revision.clone(),
        branch: pipeline.branch.clone(),
        tag: pipeline.tag.clone(),
        pipeline: pipeline.id,
        pipeline_name: pipeline.plan.name.clone(),
        outcome: v.outcome.unwrap_or(Outcome::Failed),
        jobs: pipeline
            .jobs
            .iter()
            .zip(&pipeline.plan.jobs)
            .map(|(job, planned)| JobProvenance {
                id: planned.id.clone(),
                result: result(&job.state),
                agent: job.agent.clone(),
                tools: job.tools.to_vec(),
                tests: runix_tests::summary(&job.tests),
            })
            .collect(),
    };
    let notes = request.notes.clone().unwrap_or_else(|| {
        let mut notes = format!(
            "{} {}{}\n\nBuilt by pipeline #{} ({}) at commit {}{}.\n",
            pipeline.plan.name,
            request.version,
            if simulated { " (simulated)" } else { "" },
            pipeline.id,
            pipeline.plan.name,
            &provenance.commit[..provenance.commit.len().min(12)],
            provenance
                .branch
                .as_deref()
                .map(|b| format!(" on {b}"))
                .unwrap_or_default()
        );
        for job in &provenance.jobs {
            let t = job.tests;
            let tests = if t.passed + t.failed + t.skipped > 0 {
                format!(", tests {} passed", t.passed)
            } else {
                String::new()
            };
            notes.push_str(&format!("\n- {}: {}{tests}", job.id, job.result));
        }
        if !assets.is_empty() {
            notes.push_str(&format!(
                "\n\n{}, checksums in SHA256SUMS.",
                crate::plural(assets.len(), "file")
            ));
        }
        notes
    });
    Ok(Release {
        version: request.version.clone(),
        state: ReleaseState::Draft,
        simulated,
        notes,
        assets,
        provenance,
        created_at: now(),
        published_at: None,
        signature: None,
        signed_by: None,
        sbom: None,
        attested: pipeline.attested.clone(),
        dependencies: None,
        checked: None,
    })
}

/// `POST /api/v1/releases`.
pub(crate) async fn create(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<NewRelease>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    crate::provenance::compared(&server, request.pipeline).await;
    let made = |inner: &crate::Inner| {
        if inner.releases.iter().any(|r| r.version == request.version) {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "release {} exists already: a version is made once",
                    request.version
                ),
            ));
        }
        let pipeline = inner.pipelines.iter().find(|p| p.id == request.pipeline);
        make(
            &request,
            pipeline.ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such pipeline"))?,
        )
    };
    let first = made(&*server.inner.lock().await);
    let first = match first {
        Ok(r) => r,
        Err(refusal) => return refusal.into_response(),
    };
    // Its files, then its repository, are read away from the lock of the state.
    let (sbom, listed) = {
        let (server, release) = (server.clone(), first.clone());
        tokio::task::spawn_blocking(move || {
            let sbom = find_sbom(&server, &release);
            let listed = sbom.is_some().then(|| {
                sbom_candidates(&release)
                    .filter_map(|a| crate::dependencies::packages(&server.store, &a.sha256).ok())
                    .flatten()
                    .collect()
            });
            (sbom, listed)
        })
        .await
        .unwrap_or_default()
    };
    let read = match first.simulated {
        true => None,
        false => Some(crate::dependencies::read(&server, &first, listed).await),
    };
    let mut inner = server.inner.lock().await;
    let mut release = match made(&inner) {
        // A job that ran again meanwhile: what was read may not be of these files.
        Ok(now) if now.assets != first.assets => {
            return refuse(
                StatusCode::CONFLICT,
                format!("pipeline #{} has just changed: ask again", request.pipeline),
            )
            .into_response();
        }
        Ok(r) => r,
        Err(refusal) => return refusal.into_response(),
    };
    release.sbom = sbom;
    if let Some(read) = read {
        if let Some(file) = read.sbom {
            release.sbom = Some(runix_runner::protocol::Sbom {
                format: "cyclonedx".into(),
                file: file.name(),
                sha256: file.sha256.clone(),
                packages: read.said.packages,
            });
            release.assets.push(file);
        }
        release.dependencies = Some(read.said);
    }
    if let Some(db) = &server.db
        && let Err(e) = db.save_release(&release).await
    {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")).into_response();
    }
    inner.releases.push(release.clone());
    (StatusCode::CREATED, Json(release)).into_response()
}

/// `GET /api/v1/releases/{version}`.
pub(crate) async fn get(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let inner = server.inner.lock().await;
    match inner.releases.iter().find(|r| r.version == version) {
        Some(r) => Json(r.clone()).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no such release").into_response(),
    }
}

/// `GET /api/v1/releases/{version}/SHA256SUMS`.
pub(crate) async fn sums(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let inner = server.inner.lock().await;
    match inner.releases.iter().find(|r| r.version == version) {
        Some(r) => (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            r.sha256sums(),
        )
            .into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no such release").into_response(),
    }
}

/// The files of a release that may be an SBOM.
pub(crate) fn sbom_candidates(
    release: &Release,
) -> impl Iterator<Item = &runix_runner::protocol::Asset> {
    release
        .assets
        .iter()
        .filter(|a| a.path.ends_with(".json") && a.size <= 64 << 20)
}

/// The SBOM a release is shown with: the first JSON file that is a CycloneDX or SPDX
/// document. The policies judge them all.
fn find_sbom(server: &crate::Server, release: &Release) -> Option<runix_runner::protocol::Sbom> {
    sbom_candidates(release).find_map(|a| {
        let path = server.store.checked(&a.sha256).ok()?;
        let text = std::fs::read_to_string(path).ok()?;
        let sbom = runix_security::read_sbom(&text)?;
        Some(runix_runner::protocol::Sbom {
            format: sbom.format.to_owned(),
            file: format!("{}/{}", a.artifact, a.path),
            sha256: a.sha256.clone(),
            packages: sbom.packages.len(),
        })
    })
}

/// The policies of the server, before a release is published: an SBOM, and no known
/// vulnerability at or above the level that blocks (checked against OSV now; when
/// OSV cannot be asked, nothing is published).
async fn policies(server: &crate::Server, version: &str) -> Result<Option<Vec<Finding>>, Refusal> {
    let policy = server.rules();
    let osv = &server.config.policy.osv;
    if !policy.require_sbom
        && policy.block_vulnerabilities.is_none()
        && !policy.block_leaks
        && !policy.require_signed_artifacts
        && policy.licenses.is_empty()
        && policy.min_tests.is_none()
        && policy.min_coverage.is_none()
        && policy.block_findings.is_none()
    {
        return Ok(None);
    }
    let (candidates, list, simulated, pipeline, leaked, unsigned, passed, coverage, findings) = {
        let inner = server.inner.lock().await;
        let Some(r) = inner.releases.iter().find(|r| r.version == version) else {
            // Refused afterwards, for what it is.
            return Ok(None);
        };
        // The credentials found in the artifacts whose files the release holds.
        let mut leaked: Vec<String> = Vec::new();
        // And those whose signature does not hold.
        let mut unsigned: Vec<String> = Vec::new();
        // The tests its pipeline passed, and the lines it covered, all its jobs together.
        let mut passed: u64 = 0;
        let mut coverage: Option<(u64, u64)> = None;
        // What the analyses of its code found.
        let mut findings = None;
        if let Some(p) = inner
            .pipelines
            .iter()
            .find(|p| p.id == r.provenance.pipeline)
        {
            findings = crate::compliance::analysed(p);
            for job in &p.jobs {
                passed += job
                    .tests
                    .iter()
                    .filter(|t| t.outcome == runix_tests::Outcome::Passed)
                    .count() as u64;
                if let Some(c) = &job.coverage {
                    let (covered, lines) = coverage.unwrap_or((0, 0));
                    coverage = Some((covered + c.covered, lines + c.lines));
                }
            }
            let mut seen = std::collections::BTreeSet::new();
            for asset in &r.assets {
                if !seen.insert((asset.job, asset.artifact.clone())) {
                    continue;
                }
                if let Some(a) = p
                    .jobs
                    .get(asset.job)
                    .and_then(|j| j.artifacts.iter().find(|a| a.name == asset.artifact))
                {
                    leaked.extend(a.leaks.iter().map(|l| format!("{}/{l}", a.name)));
                    if policy.require_signed_artifacts
                        && let Some(job) = p.plan.jobs.get(asset.job)
                        && let Some(why) =
                            crate::artifacts::unsigned(server, &p.source, p.id, &job.id, a)
                    {
                        unsigned.push(why);
                    }
                }
            }
        }
        (
            sbom_candidates(r)
                .map(|a| (format!("{}/{}", a.artifact, a.path), a.sha256.clone()))
                .collect::<Vec<_>>(),
            r.dependencies.as_ref().and_then(|d| d.list.clone()),
            r.simulated,
            r.provenance.pipeline,
            leaked,
            unsigned,
            passed,
            coverage,
            findings,
        )
    };
    if simulated {
        return Ok(None);
    }
    if !unsigned.is_empty() {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("policy: release {version}: {}", unsigned.join("; ")),
        ));
    }
    if policy.block_leaks && !leaked.is_empty() {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "policy: release {version} holds credentials in its files: {}",
                leaked.join(", ")
            ),
        ));
    }
    if let Some(least) = policy.min_tests
        && passed < least
    {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "policy: release {version}: pipeline #{pipeline} passed {passed} test{}, and {least} are required (`tests:` steps)",
                if passed == 1 { "" } else { "s" }
            ),
        ));
    }
    if let Some(least) = policy.min_coverage {
        let Some((covered, lines)) = coverage else {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "policy: release {version}: pipeline #{pipeline} has no coverage report (a `coverage:` step), and {least}% of the lines must be covered"
                ),
            ));
        };
        let percent = runix_tests::coverage::Coverage {
            covered,
            lines,
            files: Vec::new(),
        }
        .percent();
        if percent < f64::from(least) {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "policy: release {version}: pipeline #{pipeline} covered {percent:.1}% of its lines ({covered} of {lines}), below the {least}% required"
                ),
            ));
        }
    }
    if let Some(level) = policy.block_findings
        && let Some(why) = crate::compliance::analysis_refused(findings.as_ref(), level)
    {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("policy: release {version}: pipeline #{pipeline} has {why}"),
        ));
    }
    if !policy.require_sbom && policy.block_vulnerabilities.is_none() && policy.licenses.is_empty()
    {
        return Ok(None);
    }
    // All its SBOMs: the flaw of a part of it is not hidden by the SBOM of another. What
    // reads files and asks OSV may take long.
    let osv = osv.clone();
    let store = server.store.clone();
    let version = version.to_owned();
    let judged = tokio::task::spawn_blocking(move || {
        judge(&policy, &store, &osv, &version, pipeline, &candidates, list)
    });
    judged
        .await
        .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

/// The policies about what a release is made of, held to the SBOMs among its files; and
/// what OSV said, when it was asked. `list` is what its commit locks: only a malicious
/// package counts there, the rest may be that of another application of the repository.
fn judge(
    policy: &crate::policies::Rules,
    store: &runix_artifacts::Store,
    osv: &str,
    version: &str,
    pipeline: u64,
    candidates: &[(String, String)],
    list: Option<String>,
) -> Result<Option<Vec<Finding>>, Refusal> {
    let conflict = |why: String| refuse(StatusCode::CONFLICT, why);
    let mut sboms = Vec::new();
    for (file, sha256) in candidates {
        // One that is there and cannot be read may be the SBOM.
        let text = store
            .checked(sha256)
            .map_err(|e| e.to_string())
            .and_then(|path| std::fs::read(path).map_err(|e| e.to_string()))
            .map_err(|e| conflict(format!("the file {file} cannot be read ({e})")))?;
        let Some(sbom) = std::str::from_utf8(&text)
            .ok()
            .and_then(runix_security::read_sbom)
        else {
            continue;
        };
        if sbom.says_nothing() {
            return Err(conflict(format!(
                "policy: release {version}: its SBOM {file} {}",
                crate::compliance::SAYS_NOTHING
            )));
        }
        // The licences of its packages, as it declares them (`runix sbom --licenses`).
        if !policy.licenses.is_empty() {
            let text = String::from_utf8_lossy(&text);
            let refused =
                crate::compliance::licenses_refused(&policy.licenses, &text, &sbom.packages);
            if !refused.is_empty() {
                return Err(conflict(format!(
                    "policy: release {version} has {} package{} whose licence is not allowed: {}",
                    refused.len(),
                    if refused.len() == 1 { "" } else { "s" },
                    crate::compliance::first(&refused, 20)
                )));
            }
        }
        sboms.push(sbom);
    }
    if sboms.is_empty() {
        return Err(conflict(format!(
            "policy: a release needs an SBOM, and none of the artifacts of pipeline #{pipeline} is one (CycloneDX or SPDX, in JSON: `runix sbom`)"
        )));
    }
    let Some(level) = policy.block_vulnerabilities else {
        return Ok(None);
    };
    let (mut packages, _) = crate::compliance::all_packages(sboms.into_iter());
    let named: HashSet<String> = packages.iter().map(|c| c.purl.clone()).collect();
    if let Some(list) = list {
        let locked = crate::dependencies::packages(store, &list)
            .map_err(|e| conflict(format!("the packages of its commit cannot be read ({e})")))?;
        packages.extend(locked.into_iter().filter(|c| !named.contains(&c.purl)));
    }
    let scan = runix_security::vulns::scan(osv, &packages).map_err(|e| {
        refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("policy: the vulnerabilities cannot be checked, so nothing is published ({e})"),
        )
    })?;
    let mut findings = scan.findings;
    findings.retain(|f| f.malicious || named.contains(&f.purl));
    let left = crate::compliance::left(policy, findings.clone());
    let (in_sbom, only_locked): (Vec<_>, Vec<_>) =
        left.into_iter().partition(|f| named.contains(&f.purl));
    if let Some(why) = crate::compliance::refused(&in_sbom, level, 20) {
        return Err(conflict(format!("policy: release {version} has {why}")));
    }
    if let Some(why) = crate::compliance::refused(&only_locked, level, 20) {
        return Err(conflict(format!(
            "policy: the commit of release {version} locks, and its SBOM does not say, {why}"
        )));
    }
    Ok(Some(findings))
}

/// Publishes or unpublishes a release, for a person or a tool allowed to.
pub(crate) async fn change(
    server: &crate::Server,
    version: &str,
    publish: bool,
) -> Result<Release, Refusal> {
    let found = if publish {
        policies(server, version).await?
    } else {
        None
    };
    let mut inner = server.inner.lock().await;
    let Some(place) = inner.releases.iter_mut().find(|r| r.version == version) else {
        return Err(refuse(StatusCode::NOT_FOUND, "no such release"));
    };
    let mut release = place.clone();
    if publish {
        if release.simulated {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("release {version} is simulated: it is never published"),
            ));
        }
        if release.state == ReleaseState::Published {
            return Ok(release);
        }
        if let Some(found) = found {
            release.checked = Some(Checked {
                at: now(),
                findings: crate::recheck::flaws(found.iter(), release.checked.as_ref()),
            });
        }
        // Signed, or not published.
        let key = server
            .signing
            .as_ref()
            .map_err(|e| refuse(StatusCode::SERVICE_UNAVAILABLE, format!("cannot sign: {e}")))?;
        release.state = ReleaseState::Published;
        release.published_at = Some(now());
        release.signature = Some(key.sign(&release.statement()));
        release.signed_by = Some(key.public());
    } else {
        if release.state != ReleaseState::Published {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("release {version} is not published"),
            ));
        }
        release.state = ReleaseState::Unpublished;
    }
    // Not kept, it is not done: asked again, it is done then.
    if let Some(db) = &server.db {
        db.save_release(&release)
            .await
            .map_err(|e| refuse(StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")))?;
    }
    *place = release.clone();
    Ok(release)
}

/// `GET /api/v1/signing-key`.
pub(crate) async fn signing_key(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    match &server.signing {
        Ok(key) => Json(runix_runner::protocol::SigningKeyView {
            algorithm: "ed25519".into(),
            public_key: key.public(),
        })
        .into_response(),
        Err(e) => refuse(StatusCode::SERVICE_UNAVAILABLE, e.clone()).into_response(),
    }
}

/// `POST /api/v1/releases/{version}/publish`.
pub(crate) async fn publish(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    match change(&server, &version, true).await {
        Ok(r) => Json(r).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// `POST /api/v1/releases/{version}/unpublish`.
pub(crate) async fn unpublish(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    match change(&server, &version, false).await {
        Ok(r) => Json(r).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// What the lineage of a release is checked against, taken from the server at once.
struct Held {
    release: Release,
    /// Its pipeline, if the server still has it: its source, its outcome, and each job
    /// with its result and artifacts.
    pipeline: Option<(Source, Option<Outcome>, Vec<HeldJob>)>,
    /// Its deployments, each with the source of its pipeline.
    deployments: Vec<(runix_deploy::Deployment, Option<Source>)>,
    active_in: Vec<String>,
}

struct HeldJob {
    id: String,
    result: String,
    artifacts: Vec<StoredArtifact>,
}

fn held(inner: &crate::Inner, version: &str) -> Option<Held> {
    let release = inner
        .releases
        .iter()
        .find(|r| r.version == version)?
        .clone();
    let pipeline = inner
        .pipelines
        .iter()
        .find(|p| p.id == release.provenance.pipeline)
        .map(|p| {
            let jobs = p
                .jobs
                .iter()
                .zip(&p.plan.jobs)
                .map(|(job, planned)| HeldJob {
                    id: planned.id.clone(),
                    result: result(&job.state),
                    artifacts: job.artifacts.clone(),
                })
                .collect();
            (p.source.clone(), crate::outcome(p), jobs)
        });
    let deployments = inner
        .deployments
        .iter()
        .filter(|d| {
            d.version == version
                && matches!(
                    d.kind,
                    runix_deploy::Kind::Deploy | runix_deploy::Kind::Rollback
                )
        })
        .map(|d| {
            let source = d.pipeline.and_then(|id| {
                inner
                    .pipelines
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.source.clone())
            });
            (d.clone(), source)
        })
        .collect();
    let active_in = inner
        .environments
        .iter()
        .filter(|e| e.active.as_deref() == Some(version))
        .map(|e| e.name.clone())
        .collect();
    Some(Held {
        release,
        pipeline,
        deployments,
        active_in,
    })
}

/// A value as its JSON name: `succeeded`, `rollback`…
fn named<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The lineage of a release: each link, checked. It reads the files of the release
/// (their SHA-256), so it runs away from the lock.
fn trace(server: &crate::Server, held: Held) -> Lineage {
    let Held {
        release,
        pipeline,
        deployments,
        active_in,
    } = held;
    let p = &release.provenance;
    let mut links = Vec::new();
    let link = |kind: &str, name: String, detail: String, check: LinkCheck| Link {
        kind: kind.into(),
        name,
        detail,
        check,
    };
    let file = |sha256: &str| -> Result<std::path::PathBuf, LinkCheck> {
        server.store.checked(sha256).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                LinkCheck::Unchecked("its file is no longer on the server".into())
            }
            _ => LinkCheck::Broken(e.to_string()),
        })
    };

    // The commit, and the pipeline that ran it.
    let mut detail = p.repository.clone();
    for (what, value) in [("branch", &p.branch), ("tag", &p.tag)] {
        if let Some(v) = value {
            detail.push_str(&format!(" · {what} {v}"));
        }
    }
    let gone = || {
        LinkCheck::Broken(format!(
            "pipeline #{} is no longer on the server",
            p.pipeline
        ))
    };
    links.push(link(
        "commit",
        p.commit.clone(),
        detail,
        match &pipeline {
            None => gone(),
            Some((source, _, _)) if source.revision != p.commit => LinkCheck::Broken(format!(
                "pipeline #{} now says commit {}",
                p.pipeline, source.revision
            )),
            Some((source, _, _)) if source.repository != p.repository => {
                LinkCheck::Broken(format!(
                    "pipeline #{} now says repository {}",
                    p.pipeline, source.repository
                ))
            }
            Some(_) => LinkCheck::Holds,
        },
    ));
    links.push(link(
        "pipeline",
        format!("#{}", p.pipeline),
        format!("{} · {}", p.pipeline_name, named(&p.outcome).to_lowercase()),
        match &pipeline {
            None => gone(),
            Some((_, outcome, _)) if *outcome != Some(p.outcome) => LinkCheck::Broken(format!(
                "its outcome is now {}",
                outcome
                    .as_ref()
                    .map_or("unknown".into(), |o| named(o).to_lowercase())
            )),
            Some(_) => LinkCheck::Holds,
        },
    ));

    // Each job, with its machine, its tools and its tests.
    let jobs = pipeline.as_ref().map(|(_, _, jobs)| jobs.as_slice());
    for job in &p.jobs {
        let mut detail = job.result.clone();
        if let Some(agent) = &job.agent {
            detail.push_str(&format!(" · on {agent}"));
        }
        let t = job.tests;
        if t.passed + t.failed + t.skipped > 0 {
            detail.push_str(&format!(
                " · tests {} passed, {} failed, {} skipped",
                t.passed, t.failed, t.skipped
            ));
        }
        if !job.tools.is_empty() {
            let tools: Vec<&str> = job.tools.iter().map(|t| t.name.as_str()).collect();
            detail.push_str(&format!(" · tools {}", tools.join(", ")));
        }
        let check = match jobs.map(|j| j.iter().find(|h| h.id == job.id)) {
            None => gone(),
            Some(None) => LinkCheck::Broken("the pipeline no longer has this job".into()),
            Some(Some(h)) if h.result != job.result => {
                LinkCheck::Broken(format!("its result is now {}", h.result))
            }
            Some(Some(_)) => LinkCheck::Holds,
        };
        links.push(link("job", job.id.clone(), detail, check));
    }

    // Each artifact: its files as the pipeline kept them, intact, and signed by the
    // server.
    let mut seen = std::collections::BTreeSet::new();
    for asset in release.assets.iter().filter(|a| a.attached.is_none()) {
        if !seen.insert((asset.job, asset.artifact.clone())) {
            continue;
        }
        let files: Vec<_> = release
            .assets
            .iter()
            .filter(|a| a.attached.is_none() && a.job == asset.job && a.artifact == asset.artifact)
            .collect();
        let size: u64 = files.iter().map(|f| f.size).sum();
        let detail = format!(
            "{} file{}, {size} bytes",
            files.len(),
            if files.len() == 1 { "" } else { "s" }
        );
        let kept = jobs.map(|j| {
            j.get(asset.job)
                .filter(|h| h.id == asset.job_id)
                .and_then(|h| h.artifacts.iter().find(|a| a.name == asset.artifact))
        });
        let check = (|| {
            let artifact = match kept {
                None => return gone(),
                Some(None) => {
                    return LinkCheck::Broken(format!(
                        "job {} no longer has this artifact",
                        asset.job_id
                    ));
                }
                Some(Some(a)) => a,
            };
            for f in &files {
                if !artifact
                    .files
                    .iter()
                    .any(|k| k.path == f.path && k.sha256 == f.sha256)
                {
                    return LinkCheck::Broken(format!("{} is not the file the job kept", f.path));
                }
            }
            let mut unchecked = None;
            for f in &files {
                match file(&f.sha256) {
                    Ok(_) => {}
                    Err(LinkCheck::Broken(why)) => {
                        return LinkCheck::Broken(format!("{}: {why}", f.path));
                    }
                    Err(other) => unchecked = Some(other),
                }
            }
            if artifact.signature.is_none() {
                return LinkCheck::Unchecked(
                    "not signed by the server (kept before signatures)".into(),
                );
            }
            if let Some(why) = crate::artifacts::unsigned(
                server,
                &Source {
                    repository: p.repository.clone(),
                    revision: p.commit.clone(),
                },
                p.pipeline,
                &asset.job_id,
                artifact,
            ) {
                return LinkCheck::Broken(why);
            }
            unchecked.unwrap_or(LinkCheck::Holds)
        })();
        links.push(link(
            "artifact",
            format!("{}/{}", asset.job_id, asset.artifact),
            detail,
            check,
        ));
    }
    for asset in release.assets.iter().filter(|a| a.attached.is_some()) {
        let by = asset
            .attached
            .as_ref()
            .map(|a| a.by.as_str())
            .unwrap_or_default();
        links.push(link(
            "attached",
            asset.name(),
            format!("{} bytes · attached by {by}", asset.size),
            match file(&asset.sha256) {
                Ok(_) => LinkCheck::Holds,
                Err(check) => check,
            },
        ));
    }

    // Its SBOM.
    links.push(match &release.sbom {
        None => link(
            "sbom",
            String::new(),
            String::new(),
            LinkCheck::Unchecked("no SBOM among its files".into()),
        ),
        Some(sbom) => {
            let check = match file(&sbom.sha256) {
                Err(check) => check,
                Ok(path) => match std::fs::read_to_string(path)
                    .ok()
                    .and_then(|t| runix_security::read_sbom(&t))
                {
                    // More, for a release of before: the packages within others were not
                    // counted then.
                    Some(read) if read.packages.len() >= sbom.packages => LinkCheck::Holds,
                    Some(read) => LinkCheck::Broken(format!(
                        "it now lists {}",
                        crate::plural(read.packages.len(), "package")
                    )),
                    None => LinkCheck::Broken("it can no longer be read".into()),
                },
            };
            link(
                "sbom",
                sbom.file.clone(),
                format!(
                    "{} · {}",
                    sbom.format,
                    crate::plural(sbom.packages, "package")
                ),
                check,
            )
        }
    });

    // Its own signature, over all of the above.
    let check = match &release.signature {
        None if release.state == ReleaseState::Draft => {
            LinkCheck::Unchecked("a draft: signed when it is published".into())
        }
        None => LinkCheck::Broken("published without a signature".into()),
        Some(signature) => {
            match server.trust.judge(
                &release.statement(),
                signature,
                release.signed_by.as_deref(),
            ) {
                Judged::Holds => LinkCheck::Holds,
                Judged::Unknown(key) => {
                    LinkCheck::Broken(format!("this server does not know the key {key}"))
                }
                Judged::Broken(e) => LinkCheck::Broken(format!("it no longer holds ({e})")),
                Judged::Unchecked(e) => {
                    LinkCheck::Unchecked(format!("the keys of the server: {e}"))
                }
            }
        }
    };
    links.push(link(
        "signature",
        release.signed_by.clone().unwrap_or_default(),
        format!("ed25519 · {}", named(&release.state)),
        check,
    ));

    // Where it went: each deployment ran at its commit.
    let deployments: Vec<LineageDeployment> = deployments
        .into_iter()
        .map(|(d, source)| LineageDeployment {
            check: match (d.pipeline, source) {
                (None, _) => LinkCheck::Unchecked("it never started".into()),
                (Some(id), None) => {
                    LinkCheck::Broken(format!("pipeline #{id} is no longer on the server"))
                }
                (Some(id), Some(s)) if s.revision != p.commit => LinkCheck::Broken(format!(
                    "pipeline #{id} ran commit {}, not the commit of the release",
                    s.revision
                )),
                (Some(_), Some(_)) => LinkCheck::Holds,
            },
            id: d.id,
            environment: d.environment,
            kind: named(&d.kind),
            state: named(&d.state),
            pipeline: d.pipeline,
            at: d.finished_at.unwrap_or(d.created_at),
        })
        .collect();
    let holds = links
        .iter()
        .map(|l| &l.check)
        .chain(deployments.iter().map(|d| &d.check))
        .all(|c| !matches!(c, LinkCheck::Broken(_)));
    Lineage {
        version: release.version,
        state: release.state,
        simulated: release.simulated,
        links,
        deployments,
        active_in,
        holds,
    }
}

/// `GET /api/v1/releases/{version}/lineage`.
pub(crate) async fn lineage(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let Some(held) = held(&*server.inner.lock().await, &version) else {
        return refuse(StatusCode::NOT_FOUND, "no such release").into_response();
    };
    let server = server.clone();
    match tokio::task::spawn_blocking(move || trace(&server, held)).await {
        Ok(lineage) => Json(lineage).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `GET /api/v1/releases/{from}/compare/{to}`: what differs from one release to the
/// other.
pub(crate) async fn compare(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((from, to)): Path<(String, String)>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let inner = server.inner.lock().await;
    let find = |version: &str| inner.releases.iter().find(|r| r.version == version);
    let active = |version: &str| -> Vec<String> {
        inner
            .environments
            .iter()
            .filter(|e| e.active.as_deref() == Some(version))
            .map(|e| e.name.clone())
            .collect()
    };
    match (find(&from), find(&to)) {
        (Some(a), Some(b)) => Json(runix_runner::protocol::ReleaseComparison::of(
            a,
            b,
            (active(&from), active(&to)),
        ))
        .into_response(),
        (None, _) => refuse(StatusCode::NOT_FOUND, format!("no release {from}")).into_response(),
        (_, None) => refuse(StatusCode::NOT_FOUND, format!("no release {to}")).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        for good in ["1.2.0", "v1.2.0", "2.0.0-beta.1", "1.0.0+build.5", "0.0.1"] {
            assert!(valid_version(good), "{good}");
        }
        for bad in ["1.2", "v1", "1.2.x", "", "1.2.0-<script>", "latest", "1..2"] {
            assert!(!valid_version(bad), "{bad}");
        }
    }
}
