//! The releases in service, checked again: a package that was sound when a release was
//! published may be declared malicious the day after. Under a policy on the known
//! vulnerabilities, the server that leads asks OSV once a day about the packages of the
//! releases that run in an environment and of those published lately, each package once
//! for all of them. What is new is told (`security`), and a release that holds a
//! malicious package is not deployed any more.
//!
//! When OSV does not answer, what it said last stays, with its date.

use std::collections::{BTreeMap, HashSet};
use std::sync::Weak;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{Checked, Flaw, Release, ReleaseState};
use runix_security::Component;
use runix_security::vulns::Finding;
use serde::Deserialize;

use crate::retention::now;
use crate::{Server, Shared, refuse};

/// How long after it was published a release that runs nowhere is still checked.
const LATELY: u64 = 90 * 86_400;

/// What a release is made of: its SBOMs, and the list the server read in its commit.
#[derive(Clone)]
pub(crate) struct Made {
    version: String,
    sboms: Vec<String>,
    list: Option<String>,
}

impl Made {
    pub(crate) fn of(release: &Release) -> Made {
        Made {
            version: release.version.clone(),
            sboms: crate::releases::sbom_candidates(release)
                .map(|a| a.sha256.clone())
                .collect(),
            list: release.dependencies.as_ref().and_then(|d| d.list.clone()),
        }
    }

    /// The packages of its SBOMs, then those of its commit that none of them names.
    /// A file that cannot be read is an error: its packages would pass for sound.
    fn packages(
        &self,
        store: &runix_artifacts::Store,
    ) -> Result<(Vec<Component>, Vec<Component>), String> {
        let mut seen = HashSet::new();
        let mut of = |files: &[String]| -> Result<Vec<Component>, String> {
            let mut all = Vec::new();
            for sha256 in files {
                let packages = crate::dependencies::packages(store, sha256)
                    .map_err(|e| format!("release {}: a file of it: {e}", self.version))?;
                all.extend(packages.into_iter().filter(|c| seen.insert(c.purl.clone())));
            }
            Ok(all)
        };
        let named = of(&self.sboms)?;
        Ok((named, of(self.list.as_slice())?))
    }
}

/// The findings of a release, each since when: what a former check already said keeps its
/// date.
pub(crate) fn flaws<'a>(
    findings: impl Iterator<Item = &'a Finding>,
    before: Option<&Checked>,
) -> Vec<Flaw> {
    let now = now();
    findings
        .filter(|f| f.malicious || !f.informational)
        .map(|f| {
            // The id that names it first.
            let mut ids = f.ids.clone();
            if let Some(at) = ids.iter().position(|i| i == f.id()) {
                ids[..=at].rotate_right(1);
            }
            let since = before
                .iter()
                .flat_map(|c| &c.findings)
                .find(|b| {
                    // A flaw that turns out to be a malicious package is news.
                    b.package == f.purl
                        && b.malicious == f.malicious
                        && b.ids.iter().any(|i| ids.contains(i))
                })
                .map_or(now, |b| b.since);
            Flaw {
                package: f.purl.clone(),
                ids,
                severity: f.severity.name().to_owned(),
                malicious: f.malicious,
                fixed: f.fixed.clone(),
                since,
            }
        })
        .collect()
}

/// The releases to check now: those in service whose last check is older than `every`.
fn due(inner: &crate::Inner, every: Duration) -> Vec<Made> {
    let now = now();
    inner
        .releases
        .iter()
        .filter(|r| {
            let runs = inner
                .environments
                .iter()
                .any(|e| e.active.as_deref() == Some(r.version.as_str()));
            let lately = r.state == ReleaseState::Published
                && r.published_at.is_some_and(|at| now < at + LATELY);
            !r.simulated
                && (runs || lately)
                && r.checked
                    .as_ref()
                    .is_none_or(|c| c.at + every.as_secs() <= now)
        })
        .map(Made::of)
        .collect()
}

/// One check of all those that are due: how many were.
async fn check(server: &Server) -> Result<usize, String> {
    if server.rules().block_vulnerabilities.is_none() {
        return Ok(0);
    }
    let due = due(
        &*server.inner.lock().await,
        server.config.policy.recheck_every,
    );
    if due.is_empty() {
        return Ok(0);
    }
    let (store, osv) = (server.store.clone(), server.config.policy.osv.clone());
    let (known, found) = tokio::task::spawn_blocking(move || {
        let mut all: BTreeMap<String, Component> = BTreeMap::new();
        let mut known: Vec<(String, HashSet<String>, HashSet<String>)> = Vec::new();
        for made in due {
            let (named, locked) = match made.packages(&store) {
                Ok(both) => both,
                Err(e) => {
                    tracing::warn!("not checked again: {e}");
                    continue;
                }
            };
            let of = |list: &[Component]| list.iter().map(|c| c.purl.clone()).collect();
            known.push((made.version, of(&named), of(&locked)));
            all.extend(named.into_iter().chain(locked).map(|c| (c.purl.clone(), c)));
        }
        let all: Vec<Component> = all.into_values().collect();
        let scan = runix_security::vulns::scan(&osv, &all)?;
        Ok::<_, String>((known, scan.findings))
    })
    .await
    .map_err(|e| e.to_string())??;
    let count = known.len();
    let mut inner = server.inner.lock().await;
    for (version, named, locked) in known {
        let Some(release) = inner.releases.iter_mut().find(|r| r.version == version) else {
            continue;
        };
        // From the lockfiles alone, only what is malicious counts: the rest may be that of
        // another application of the repository.
        let its = found
            .iter()
            .filter(|f| named.contains(&f.purl) || f.malicious && locked.contains(&f.purl));
        let checked = Checked {
            at: now(),
            findings: flaws(its, release.checked.as_ref()),
        };
        release.checked = Some(checked);
        let release = release.clone();
        if let Some(db) = &server.db
            && let Err(e) = db.save_release(&release).await
        {
            tracing::warn!("release {version}: its check is not kept: {e}");
        }
    }
    crate::notify::notify(server, &inner);
    Ok(count)
}

/// Checks them, as long as the server is there and leads.
pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(every) = server.upgrade().map(|s| s.config.policy.recheck_every) else {
        return;
    };
    // Often enough that a release published between two checks does not wait two days.
    let look = (every / 24).clamp(Duration::from_millis(200), Duration::from_secs(3600));
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(look).await;
            let Some(server) = crate::there(&server) else {
                break;
            };
            match check(&server).await {
                Ok(0) => {}
                Ok(n) => tracing::info!("{n} releases checked against OSV"),
                Err(e) => tracing::warn!("the releases are not checked again: {e}"),
            }
        }
    });
}

#[derive(Deserialize)]
pub(crate) struct Asked {
    /// A package URL, with its version or without.
    package: Option<String>,
}

/// `GET /api/v1/releases`, or with `?package=PURL` those that hold a package: named by an
/// SBOM among their files, or locked by their commit.
pub(crate) async fn list(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    if let Err(refusal) = server.user(&headers) {
        return refusal.into_response();
    }
    let releases: Vec<Release> = {
        let inner = server.inner.lock().await;
        let all = inner.releases.iter().rev().map(|r| Release {
            attested: None,
            ..r.clone()
        });
        all.collect()
    };
    let Some(package) = asked.package else {
        return Json(releases).into_response();
    };
    let wanted = crate::dependencies::bare(package.trim());
    if !wanted.starts_with("pkg:") || !wanted.contains('/') {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!("`{package}` is not a package URL: pkg:npm/chalk@5.6.1, or pkg:npm/chalk for every version"),
        )
        .into_response();
    }
    let store = server.store.clone();
    let holding = tokio::task::spawn_blocking(move || {
        let versioned = wanted.rfind('@').is_some_and(|at| {
            // That of a scope (`pkg:npm/@types/node`) starts a name.
            wanted[..at].ends_with(|c: char| c != '/')
        });
        let is = |c: &Component| {
            let purl = crate::dependencies::bare(&c.purl);
            purl == wanted
                || !versioned
                    && purl
                        .strip_prefix(&wanted)
                        .is_some_and(|rest| rest.starts_with('@'))
        };
        let mut holding = Vec::new();
        for r in releases {
            let (named, locked) = Made::of(&r).packages(&store)?;
            if named.iter().chain(&locked).any(is) {
                holding.push(r);
            }
        }
        Ok::<_, String>(holding)
    });
    match holding.await {
        Ok(Ok(list)) => Json(list).into_response(),
        Ok(Err(e)) => refuse(StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
