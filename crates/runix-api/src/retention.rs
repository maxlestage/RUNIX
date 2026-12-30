//! Retention of the artifacts: each one expires (its `expire_in:`, or the retention of
//! the server), the store keeps under its quota by expiring the oldest first, and the
//! files no artifact references any more are deleted. The files of a release are kept
//! as long as the release. A file received or asked about in the last `grace` is never
//! deleted: an agent may be about to report the artifact that holds it.
//!
//! The audit trail has a retention of its own: the actions older than it are removed
//! at each collection; and what is kept of the address of each action (all of it, a
//! network, or nothing) is set by the server. The pipelines and their logs too
//! ([`crate::keeping`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Weak;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use runix_artifacts::{Files, StoredArtifact};
use runix_executor::Stream;
use runix_runner::protocol::{Collection, Line};
use runix_workflow::Action;

use crate::{Server, Shared};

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
    /// How long the pipelines are kept once they ended; forever when `None`.
    pub pipelines: Option<Duration>,
    /// How long the logs of the jobs are kept once their pipeline ended; as long as it when
    /// `None`.
    pub logs: Option<Duration>,
    /// What the audit trail keeps of the address of each action.
    pub audit_addresses: crate::guard::Addresses,
    /// How long an archive of folders (`cache: { directories }`) is kept once no job
    /// used it; forever when `None`.
    pub cache_keep: Option<Duration>,
    /// The most bytes the archives of folders of a repository may take; beyond, the one
    /// unused the longest goes first.
    pub cache_quota: Option<u64>,
    /// How often every copy of the files kept is read again and checked, slowly, while
    /// the server runs; never when `None`.
    pub store_check: Option<Duration>,
    /// The most bytes a second that check reads.
    pub store_check_rate: u64,
}

impl Default for Retention {
    fn default() -> Self {
        Retention {
            keep: Some(Duration::from_secs(30 * 86_400)),
            quota: None,
            every: Duration::from_secs(600),
            grace: Duration::from_secs(3600),
            audit: None,
            pipelines: None,
            logs: None,
            audit_addresses: crate::guard::Addresses::Full,
            cache_keep: Some(Duration::from_secs(30 * 86_400)),
            cache_quota: None,
            store_check: None,
            store_check_rate: 10_000_000,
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

/// The artifacts of the releases, kept with them, and those a job is still to download:
/// pipeline, job, name.
fn held(inner: &crate::Inner) -> HashSet<(u64, usize, String)> {
    let assets = inner.releases.iter().flat_map(|r| {
        let own = r.assets.iter().filter(|a| a.attached.is_none());
        own.map(|a| (r.provenance.pipeline, a.job, a.artifact.clone()))
    });
    assets
        .chain(crate::received::awaited(&inner.pipelines))
        .collect()
}

/// The files of the releases, by their SHA-256.
fn released(inner: &crate::Inner) -> HashSet<String> {
    let files = inner.releases.iter().flat_map(|r| {
        let list = r.dependencies.iter().filter_map(|d| d.list.clone());
        r.assets.iter().map(|a| a.sha256.clone()).chain(list)
    });
    files.collect()
}

/// An artifact, as the quota looks at it.
struct Kept {
    pipeline: u64,
    job: usize,
    name: String,
    /// When it was received (seconds since 1970).
    at: u64,
    files: Files,
    /// By a release: the quota does not take it.
    held: bool,
}

/// Those to drop for the store to be under `quota`, the oldest first. A file is kept once,
/// however many artifacts have it, and goes with the last of them; those of the releases
/// do not count.
fn over(kept: &[Kept], released: &HashSet<String>, quota: u64) -> Vec<usize> {
    let mut files: HashMap<&str, (u64, usize)> = HashMap::new();
    for f in kept.iter().flat_map(|a| &a.files) {
        let file = files.entry(&f.sha256).or_insert((f.size, 0));
        *file = (f.size, file.1 + 1);
    }
    files.retain(|sha256, _| !released.contains(*sha256));
    let mut used: u64 = files.values().map(|(size, _)| size).sum();
    let mut oldest: Vec<usize> = (0..kept.len()).filter(|&i| !kept[i].held).collect();
    oldest.sort_by_key(|&i| kept[i].at);
    let mut dropped = Vec::new();
    for i in oldest {
        if used <= quota {
            break;
        }
        for f in &kept[i].files {
            if let Some((size, times)) = files.get_mut(f.sha256.as_str()) {
                *times -= 1;
                if *times == 0 {
                    used -= *size;
                }
            }
        }
        dropped.push(i);
    }
    dropped
}

/// How many artifacts go at once: what they change is written to the database under the
/// lock of the server, which the others wait for.
const AT_ONCE: usize = 16;

/// An artifact that has to go, found again by what it was when that was decided.
struct Leaving {
    pipeline: u64,
    job: usize,
    name: String,
    kept_at: u64,
    why: &'static str,
}

/// Lets those artifacts go, a few at a time: whoever waits for the server passes between.
/// Stops when the database is away: the others go at the next collection.
async fn drop_all(server: &Server, leaving: &[Leaving]) -> BTreeSet<String> {
    let mut expired = BTreeSet::new();
    for some in leaving.chunks(AT_ONCE) {
        let mut guard = server.inner.lock().await;
        let inner = &mut *guard;
        // A release may have taken one of them meanwhile.
        let held = held(inner);
        for one in some {
            let found = inner
                .pipelines
                .binary_search_by_key(&one.pipeline, |p| p.id);
            let Some(pipeline) = found.ok().map(|p| &mut inner.pipelines[p]) else {
                continue;
            };
            // Read first: jobs taken to be changed are looked at to be written.
            let artifacts = pipeline.jobs.get(one.job).map(|j| &j.artifacts);
            let same = |a: &StoredArtifact| a.name == one.name && a.kept_at == Some(one.kept_at);
            let Some(index) = artifacts.and_then(|all| all.iter().position(same)) else {
                continue;
            };
            if held.contains(&(one.pipeline, one.job, one.name.clone())) {
                continue;
            }
            let job = &mut pipeline.jobs[one.job];
            job.artifacts.remove(index);
            job.log.push(Line::now(
                Stream::Runix,
                format!("artifact {} {}: its files are deleted", one.name, one.why),
            ));
            expired.insert(format!(
                "#{} {}/{}",
                pipeline.id, pipeline.plan.jobs[one.job].id, one.name
            ));
        }
        server.persist_quietly(inner).await;
        if inner.unwritten {
            break;
        }
    }
    expired
}

/// One collection: what expired, then the files nothing references. The files of years of
/// artifacts are gone through without the lock of the server: nobody waits for it.
pub(crate) async fn collect(server: &Server) -> Collection {
    let retention = server.config.retention;
    let at = now();
    let mut leaving = Vec::new();
    let quota = {
        let mut guard = server.inner.lock().await;
        let inner = &mut *guard;
        let held = held(inner);
        let of_release = |id: u64, job: usize, name: &str| {
            !held.is_empty() && held.contains(&(id, job, name.to_owned()))
        };
        let mut kept = Vec::new();
        for pipeline in &mut inner.pipelines {
            for job in 0..pipeline.jobs.len() {
                for index in 0..pipeline.jobs[job].artifacts.len() {
                    // An artifact kept before retention existed starts now. Read first:
                    // jobs taken to be changed are looked at to be written.
                    if pipeline.jobs[job].artifacts[index].kept_at.is_none() {
                        let planned = &pipeline.plan.jobs[job];
                        let artifact = &mut pipeline.jobs[job].artifacts[index];
                        artifact.kept_at = Some(at);
                        artifact.expires_at = expiry(&retention, planned, &artifact.name, at);
                    }
                    let artifact = &pipeline.jobs[job].artifacts[index];
                    let due = artifact.expires_at.is_some_and(|e| e <= at);
                    if !due && retention.quota.is_none() {
                        continue;
                    }
                    let kept_at = artifact.kept_at.unwrap_or(at);
                    let held = of_release(pipeline.id, job, &artifact.name);
                    if due && !held {
                        leaving.push(Leaving {
                            pipeline: pipeline.id,
                            job,
                            name: artifact.name.clone(),
                            kept_at,
                            why: "expired",
                        });
                    } else if retention.quota.is_some() {
                        kept.push(Kept {
                            pipeline: pipeline.id,
                            job,
                            name: artifact.name.clone(),
                            at: kept_at,
                            files: artifact.files.clone(),
                            held,
                        });
                    }
                }
            }
        }
        retention.quota.map(|quota| (quota, kept, released(inner)))
    };
    // Over the quota: the oldest first.
    if let Some((quota, mut kept, released)) = quota {
        let over = tokio::task::spawn_blocking(move || {
            let dropped = over(&kept, &released, quota);
            let named = dropped.into_iter().map(|i| Leaving {
                pipeline: kept[i].pipeline,
                job: kept[i].job,
                name: std::mem::take(&mut kept[i].name),
                kept_at: kept[i].at,
                why: "expired to keep the store under its quota",
            });
            named.collect::<Vec<_>>()
        });
        leaving.extend(over.await.unwrap_or_default());
    }
    let expired = drop_all(server, &leaving).await;
    let gone = crate::keeping::collect(server).await;
    let (written, mut live, lists) = {
        let mut guard = server.inner.lock().await;
        let inner = &mut *guard;
        server.persist_quietly(inner).await;
        let artifacts = inner.pipelines.iter().flat_map(|p| p.jobs.iter());
        let lists: Vec<Files> = artifacts
            .flat_map(|j| j.artifacts.iter().map(|a| a.files.clone()))
            .collect();
        // Not written: the database still says these files are used.
        (!inner.unwritten, released(inner), lists)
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
        for f in lists.iter().flatten() {
            if !live.contains(&f.sha256) {
                live.insert(f.sha256.clone());
            }
        }
        drop(lists);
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
            if !live.contains(&sha) && modified <= recent && store.remove_unused(&sha, recent) {
                files += 1;
                bytes += size;
            }
        }
        (files, bytes)
    })
    .await
    .unwrap_or((0, 0));
    Collection {
        expired: expired.into_iter().collect(),
        deleted_files,
        freed_bytes,
        audit_removed: crate::guard::expire(server, retention.audit).await,
        pipelines_removed: gone.pipelines,
        logs_removed: gone.logs,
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
            if done.pipelines_removed > 0 || done.logs_removed > 0 {
                tracing::info!(
                    "{} old pipelines and {} old logs removed",
                    done.pipelines_removed,
                    done.logs_removed
                );
            }
        }
    });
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

    fn kept(at: u64, held: bool, files: &[(&str, u64)]) -> Kept {
        let file = |(sha256, size): &(&str, u64)| runix_artifacts::StoredFile {
            path: "file".into(),
            sha256: (*sha256).to_owned(),
            size: *size,
            hashes: Default::default(),
            executable: None,
        };
        Kept {
            pipeline: 1,
            job: 0,
            name: String::new(),
            at,
            files: files.iter().map(file).collect(),
            held,
        }
    }

    #[test]
    fn the_quota_takes_the_oldest_and_counts_a_file_once() {
        let none = HashSet::new();
        // `b` goes with the last artifact that has it.
        let all = [
            kept(30, false, &[("c", 10), ("b", 100)]),
            kept(10, false, &[("a", 10), ("b", 100)]),
            kept(20, false, &[("b", 100)]),
            kept(5, true, &[("d", 40)]),
        ];
        assert!(over(&all, &none, 160).is_empty());
        assert_eq!(over(&all, &none, 150), [1]);
        assert_eq!(over(&all, &none, 149), [1, 2, 0]);
        // What a release holds stays, even over the quota; its files do not count.
        assert_eq!(over(&all, &none, 0), [1, 2, 0]);
        let released = HashSet::from(["b".to_owned(), "d".to_owned()]);
        assert!(over(&all, &released, 20).is_empty());
        assert_eq!(over(&all, &released, 19), [1]);
        // Kept in the same second: in the order they are, and never the one held.
        let same = [
            kept(7, true, &[("a", 10)]),
            kept(7, false, &[("b", 10)]),
            kept(7, false, &[("c", 10)]),
        ];
        assert_eq!(over(&same, &none, 20), [1]);
    }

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
