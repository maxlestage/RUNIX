//! Retention of the artifacts: each one expires (its `expire_in:`, or the retention of
//! the server), the store keeps under its quota by expiring the oldest first, and the
//! files no artifact references any more are deleted. The files of a release are kept
//! as long as the release. A file received or asked about in the last `grace` is never
//! deleted: an agent may be about to report the artifact that holds it.
//!
//! The audit trail has a retention of its own: the actions older than it are removed
//! at each collection; and what is kept of the address of each action (all of it, a
//! network, or nothing) is set by the server.

use std::collections::{BTreeSet, HashSet};
use std::sync::Weak;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_executor::Stream;
use runix_runner::protocol::{self, Collection, Line};
use runix_workflow::Action;

use crate::{Server, Shared, refuse};

/// How long the server keeps the artifacts, and how much.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    /// How long an artifact is kept when its step does not say (`expire_in:`); forever
    /// when `None`.
    pub keep: Option<Duration>,
    /// The most bytes the artifacts may take; the oldest expire first beyond.
    pub quota: Option<u64>,
    /// How often the server collects.
    pub every: Duration,
    /// A file received or asked about this recently is never deleted.
    pub grace: Duration,
    /// How long the actions of the audit trail are kept; forever when `None`.
    pub audit: Option<Duration>,
    /// What the audit trail keeps of the address of each action.
    pub audit_addresses: crate::guard::Addresses,
    /// How long an archive of folders (`cache: { directories }`) is kept once no job
    /// used it; forever when `None`.
    pub cache_keep: Option<Duration>,
    /// The most bytes the archives of folders of a repository may take; beyond, the one
    /// unused the longest goes first.
    pub cache_quota: Option<u64>,
}

impl Default for Retention {
    fn default() -> Self {
        Retention {
            keep: Some(Duration::from_secs(30 * 86_400)),
            quota: None,
            every: Duration::from_secs(600),
            grace: Duration::from_secs(3600),
            audit: None,
            audit_addresses: crate::guard::Addresses::Full,
            cache_keep: Some(Duration::from_secs(30 * 86_400)),
            cache_quota: None,
        }
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// When an artifact of that job, kept now, expires.
pub(crate) fn expiry(
    retention: &Retention,
    job: &runix_workflow::PlannedJob,
    name: &str,
    kept_at: u64,
) -> Option<u64> {
    let declared = job.actions.iter().find_map(|action| match action {
        Action::Artifact {
            name: n, expire_in, ..
        } if n == name => *expire_in,
        _ => None,
    });
    declared
        .or(retention.keep.map(|k| k.as_secs()))
        .map(|seconds| kept_at.saturating_add(seconds))
}

/// One collection: what expired, then the files nothing references.
pub(crate) async fn collect(server: &Server) -> Collection {
    let retention = server.config.retention;
    let at = now();
    let mut expired = Vec::new();
    let written;
    let mut live: HashSet<String> = {
        let mut guard = server.inner.lock().await;
        let inner = &mut *guard;
        // The artifacts of the releases, and their files, are kept with them.
        let held: HashSet<(u64, usize, String)> = inner
            .releases
            .iter()
            .flat_map(|r| {
                r.assets
                    .iter()
                    .filter(|a| a.attached.is_none())
                    .map(|a| (r.provenance.pipeline, a.job, a.artifact.clone()))
            })
            .collect();
        let released: HashSet<String> = inner
            .releases
            .iter()
            .flat_map(|r| r.assets.iter().map(|a| a.sha256.clone()))
            .collect();
        let mut expire = |pipeline: &mut crate::Pipeline, job: usize, index: usize, why: &str| {
            let artifact = pipeline.jobs[job].artifacts.remove(index);
            pipeline.jobs[job].log.push(Line::now(
                Stream::Runix,
                format!("artifact {} {why}: its files are deleted", artifact.name),
            ));
            expired.push(format!(
                "#{} {}/{}",
                pipeline.id, pipeline.plan.jobs[job].id, artifact.name
            ));
        };
        // Expired by date. An artifact kept before retention existed starts now.
        for pipeline in &mut inner.pipelines {
            for job in 0..pipeline.jobs.len() {
                let mut index = 0;
                while index < pipeline.jobs[job].artifacts.len() {
                    let planned = &pipeline.plan.jobs[job];
                    let artifact = &mut pipeline.jobs[job].artifacts[index];
                    if artifact.kept_at.is_none() {
                        artifact.kept_at = Some(at);
                        artifact.expires_at = expiry(&retention, planned, &artifact.name, at);
                    }
                    let due = artifact.expires_at.is_some_and(|e| e <= at);
                    if due && !held.contains(&(pipeline.id, job, artifact.name.clone())) {
                        expire(pipeline, job, index, "expired");
                    } else {
                        index += 1;
                    }
                }
            }
        }
        // Over the quota: the oldest first.
        if let Some(quota) = retention.quota {
            loop {
                let mut sizes: std::collections::HashMap<&str, u64> = Default::default();
                let mut oldest: Option<(u64, u64, usize, usize)> = None;
                for (p, pipeline) in inner.pipelines.iter().enumerate() {
                    for (j, job) in pipeline.jobs.iter().enumerate() {
                        for a in &job.artifacts {
                            for f in &a.files {
                                sizes.insert(&f.sha256, f.size);
                            }
                            let kept = a.kept_at.unwrap_or(at);
                            if !held.contains(&(pipeline.id, j, a.name.clone()))
                                && oldest.is_none_or(|(k, ..)| kept < k)
                            {
                                oldest = Some((kept, p as u64, j, 0));
                            }
                        }
                    }
                }
                let used: u64 = sizes
                    .iter()
                    .filter(|(sha, _)| !released.contains(**sha))
                    .map(|(_, size)| size)
                    .sum();
                let Some((kept, p, j, _)) = oldest else { break };
                if used <= quota {
                    break;
                }
                let pipeline = &mut inner.pipelines[p as usize];
                let index = pipeline.jobs[j]
                    .artifacts
                    .iter()
                    .position(|a| a.kept_at.unwrap_or(at) == kept)
                    .expect("found above");
                expire(
                    pipeline,
                    j,
                    index,
                    "expired to keep the store under its quota",
                );
            }
        }
        server.persist(inner).await;
        // Not written: the database still says these files are used.
        written = !inner.unwritten;
        inner
            .pipelines
            .iter()
            .flat_map(|p| p.jobs.iter())
            .flat_map(|j| j.artifacts.iter())
            .flat_map(|a| a.files.iter().map(|f| f.sha256.clone()))
            .chain(released)
            .collect()
    };
    // The folders the jobs keep. Their lists may be in the bucket: not on this thread.
    let folders = server.folders.clone();
    let kept = tokio::task::spawn_blocking(move || {
        let mut kept = folders.lock().ok()?;
        for (entry, why) in kept.evict(&retention, crate::folders::now()) {
            tracing::info!("folders forgotten: {entry}, {why}");
        }
        kept.files()
    })
    .await
    .unwrap_or_default();
    // Not known: nothing is deleted this time.
    let collects = kept.is_some() && written;
    live.extend(kept.unwrap_or_default());
    // The files nothing references any more.
    let store = server.store.clone();
    let retired = server.retired.clone();
    let grace = retention.grace;
    let (deleted_files, freed_bytes) = tokio::task::spawn_blocking(move || {
        let (mut files, mut bytes) = store.abandoned(grace);
        let recent = SystemTime::now() - grace;
        let all = if collects {
            store.blobs()
        } else {
            Ok(Vec::new())
        };
        for (sha, size, modified) in all.unwrap_or_default() {
            // Another node leads: it may use what this one does not know.
            if retired.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            if !live.contains(&sha) && modified <= recent && store.remove(&sha).is_ok() {
                files += 1;
                bytes += size;
            }
        }
        (files, bytes)
    })
    .await
    .unwrap_or((0, 0));
    let expired: BTreeSet<String> = expired.into_iter().collect();
    Collection {
        expired: expired.into_iter().collect(),
        deleted_files,
        freed_bytes,
        audit_removed: crate::guard::expire(server, retention.audit).await,
    }
}

/// Collects every `every`, as long as the server is there.
pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(every) = server.upgrade().map(|s| s.config.retention.every) else {
        return;
    };
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            let done = collect(&server).await;
            if !done.expired.is_empty() || done.deleted_files > 0 {
                tracing::info!(
                    "artifacts: {} expired, {} files deleted ({} bytes)",
                    done.expired.len(),
                    done.deleted_files,
                    done.freed_bytes
                );
            }
        }
    });
}

/// `GET /api/v1/artifacts/check`: the store reconciled with the database: each file
/// referenced read again and checked against its SHA-256, what uses those missing or
/// damaged, and how many files nothing references. One at a time: it reads the whole
/// store, and goes on when who asked for it is gone.
pub(crate) async fn check(State(server): State<Shared>) -> Response {
    let Ok(alone) = server.checking.clone().try_lock_owned() else {
        return refuse(
            StatusCode::CONFLICT,
            "the store is being checked already (it goes on when who asked for it is gone): again once that ends",
        )
        .into_response();
    };
    // What uses each file, from the state as it is.
    let mut used: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    {
        let inner = server.inner.lock().await;
        for pipeline in &inner.pipelines {
            for (job, planned) in pipeline.jobs.iter().zip(&pipeline.plan.jobs) {
                for artifact in &job.artifacts {
                    for file in &artifact.files {
                        used.entry(file.sha256.clone()).or_default().push(format!(
                            "#{} {}/{}: {}",
                            pipeline.id, planned.id, artifact.name, file.path
                        ));
                    }
                }
            }
        }
        for release in &inner.releases {
            for asset in &release.assets {
                used.entry(asset.sha256.clone()).or_default().push(format!(
                    "release {}: {}/{}",
                    release.version, asset.artifact, asset.path
                ));
            }
        }
    }
    if let Ok(mut kept) = server.folders.lock() {
        for sha in kept.files().unwrap_or_default() {
            used.entry(sha)
                .or_default()
                .push("a folder kept by the jobs".to_owned());
        }
    }
    let store = server.store.clone();
    let answer = tokio::task::spawn_blocking(move || {
        let _alone = alone;
        let mut answer = protocol::StoreCheck {
            files: used.len(),
            ..Default::default()
        };
        for (sha, users) in &used {
            match store.checked(sha) {
                Ok(_) => answer.sound += 1,
                Err(e) => answer.problems.push(protocol::StoreProblem {
                    sha256: sha.clone(),
                    state: if e.kind() == std::io::ErrorKind::InvalidData {
                        "damaged"
                    } else {
                        "missing"
                    }
                    .to_owned(),
                    detail: e.to_string(),
                    used_by: users.clone(),
                }),
            }
        }
        for (sha, size, _) in store.blobs().unwrap_or_default() {
            if !used.contains_key(&sha) {
                answer.unreferenced += 1;
                answer.unreferenced_bytes += size;
            }
        }
        answer
    })
    .await
    .unwrap_or_default();
    Json(answer).into_response()
}

/// `POST /api/v1/artifacts/collect`: a collection, now.
pub(crate) async fn collect_now(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    Json(collect(&server).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_artifact_expires_as_its_step_says_or_with_the_retention() {
        let workflow = runix_workflow::parse(
            "jobs:\n  build:\n    runner: linux\n    steps:\n      - artifact: { upload: out, name: short, expire_in: 2d }\n      - artifact: { upload: out, name: usual }\n",
        )
        .unwrap();
        let plan = runix_workflow::plan(&workflow, &Default::default());
        let job = &plan.jobs[0];
        let retention = Retention::default();
        assert_eq!(
            expiry(&retention, job, "short", 100),
            Some(100 + 2 * 86_400)
        );
        assert_eq!(
            expiry(&retention, job, "usual", 100),
            Some(100 + 30 * 86_400)
        );
        let forever = Retention {
            keep: None,
            ..retention
        };
        assert_eq!(expiry(&forever, job, "usual", 100), None);
        assert_eq!(expiry(&forever, job, "short", 100), Some(100 + 2 * 86_400));
    }
}
