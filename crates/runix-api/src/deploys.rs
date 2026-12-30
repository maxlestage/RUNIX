//! Deployments: a release deployed to an environment through a real pipeline cut by
//! the strategy of the environment, run by the agents. Conditions (after which
//! environments, within which hours), approvals, locks, a journal, a
//! way back (by hand, or by itself when a deployment fails), and what changes from the
//! version before.
//!
//! Incidents: a deployment that fails opens one on its environment (or adds to the one
//! open there); the rollback that follows, and a deployment that succeeds after it,
//! are added to its timeline; someone acknowledges it, then resolves it.
//!
//! Previews: an environment with `preview:` gives every pull request whose pipeline
//! passes its own environment, deployed at its head commit; the pull request is told
//! its address, and the preview is destroyed when it is closed or when it expires. A
//! pull request from a fork is code from outside: it is never deployed. Its end-to-end
//! tests run against it once deployed; the pull request is told what they said, and a
//! preview whose tests fail stays there.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_deploy::{
    DeployRequest, Deployment, DeploymentState, DeploymentView, E2e, Environment, EnvironmentView,
    Incident, IncidentEvent, IncidentNote, IncidentState, Kind, PreviewView,
};
use runix_executor::{Outcome, Status};
use runix_runner::protocol::{JobState, Release, ReleaseState, Source};
use runix_workflow::Context;

use crate::keys::Judged;
use crate::{Inner, Refusal, Shared, refuse};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Starts a deployment: its pipeline, at the commit of its release (a preview: at the
/// commit of its pull request).
fn start(inner: &mut Inner, index: usize) -> Result<(), String> {
    let d = inner.deployments[index].clone();
    let env = inner
        .environments
        .iter()
        .find(|e| e.name == d.environment)
        .cloned()
        .ok_or("the environment is gone")?;
    let mut said = None;
    let (text, source, context) = if matches!(d.kind, Kind::Preview | Kind::Teardown) {
        if env.preview.is_none() {
            return Err(format!("{} no longer makes previews", env.name));
        }
        let number = d.pull_request.ok_or("a preview without its pull request")?;
        let repository = d
            .repository
            .clone()
            .ok_or("a preview without its repository")?;
        (
            runix_deploy::preview_workflow(&env, number, &d.version, d.kind == Kind::Teardown),
            Source {
                repository,
                revision: d.version.clone(),
            },
            Context {
                branch: None,
                tag: None,
                event: Some("preview".into()),
                languages: None,
            },
        )
    } else {
        let release = inner
            .releases
            .iter()
            .find(|r| r.version == d.version)
            .cloned()
            .ok_or("the release is gone")?;
        said = checked(inner, &env, &d, &release)?;
        if env.files.is_some() {
            crate::received::files_of(&release)
                .map_err(|why| format!("{why}: nothing was deployed"))?;
        }
        let harm = harmless(inner, &env, &d, &release)?;
        said = said
            .into_iter()
            .chain(harm)
            .reduce(|a, b| format!("{a}; {b}"));
        (
            runix_deploy::workflow(&env, &d.version, d.kind),
            Source {
                repository: release.provenance.repository.clone(),
                revision: release.provenance.commit.clone(),
            },
            Context {
                branch: None,
                tag: Some(d.version.clone()),
                event: Some("deploy".into()),
                languages: None,
            },
        )
    };
    let workflow = runix_workflow::parse(&text).map_err(|e| e.to_string())?;
    let (pipeline, _) = inner.add_pipeline(&workflow, source, &context, Vec::new());
    if !matches!(d.kind, Kind::Preview | Kind::Teardown)
        && let Some(folder) = &env.files
        && let Some(p) = inner.pipelines.last_mut().filter(|p| p.id == pipeline)
    {
        crate::received::give(p, &d.version, folder);
    }
    let d = &mut inner.deployments[index];
    d.pipeline = Some(pipeline);
    d.state = DeploymentState::Running;
    // It replaces what runs now, which may have changed while it waited for an approval.
    if d.kind == Kind::Deploy {
        d.from = env.active.clone();
    }
    // A teardown says already why.
    if said.is_some() {
        d.reason = said;
    }
    if env.strategy == runix_deploy::Strategy::BlueGreen
        && d.kind != Kind::Preview
        && d.kind != Kind::Teardown
    {
        d.slot = Some(env.idle_slot().to_owned());
    }
    inner.deploys_changed = true;
    Ok(())
}

/// Whether `release` may still go to `env`, looked at when its deployment starts: hours can
/// have gone by since it was asked, waiting for an approval. Its signature protects its
/// commit, which is what the deployment runs. A broken one is refused, and opens an
/// incident: somebody changed the release. Going back to a version whose key this server
/// does not know is let through, and said: production may wait for it.
fn checked(
    inner: &mut Inner,
    env: &Environment,
    d: &Deployment,
    release: &runix_runner::protocol::Release,
) -> Result<Option<String>, String> {
    let version = &release.version;
    let back = d.kind == Kind::Rollback;
    if release.state != ReleaseState::Published && env.published_only && !back {
        return Err(format!(
            "{} only takes published releases, and {version} is not any more",
            env.name
        ));
    }
    let unsure = match &release.signature {
        // It was asked for on an environment that takes them.
        None if release.state == ReleaseState::Draft => return Ok(None),
        None => format!("release {version} was published without a signature"),
        Some(signature) => {
            match inner.trust.judge(
                &release.statement(),
                signature,
                release.signed_by.as_deref(),
            ) {
                Judged::Holds => return Ok(None),
                Judged::Unknown(key) => format!(
                    "release {version} is signed with a key this server does not know \
                     (if it was its own: runix release key --trust-former {key})"
                ),
                Judged::Unchecked(e) => {
                    format!("the signature of release {version} cannot be checked: {e}")
                }
                Judged::Broken(e) => {
                    let why = format!("the signature of release {version} does not hold ({e})");
                    incident(
                        inner,
                        &env.name,
                        format!(
                            "{} #{} refused: {why}",
                            if back { "rollback" } else { "deployment" },
                            d.id
                        ),
                        Some((d.id, version, d.from.clone())),
                    );
                    return Err(format!("{why}: nothing was deployed"));
                }
            }
        }
    };
    if !back {
        return Err(format!("{unsure}: nothing was deployed"));
    }
    incident(
        inner,
        &env.name,
        format!("rollback #{}: {unsure}", d.id),
        None,
    );
    Ok(Some(unsure))
}

/// Whether nothing of a release is known to be malicious, as OSV was last asked. One that
/// is, is not deployed; going back to it is let through, and said: production may wait for
/// it, and what runs now may be worse.
fn harmless(
    inner: &mut Inner,
    env: &Environment,
    d: &Deployment,
    release: &runix_runner::protocol::Release,
) -> Result<Option<String>, String> {
    let Some(flaw) = inner.refusing.malicious(release.checked.as_ref()) else {
        return Ok(None);
    };
    let why = format!(
        "release {} holds a malicious package: {} ({})",
        release.version,
        flaw.package,
        flaw.ids.first().map_or("", String::as_str)
    );
    if d.kind != Kind::Rollback {
        return Err(format!("{why}: nothing was deployed"));
    }
    let what = format!("rollback #{}: {why}", d.id);
    let opens = Some((d.id, d.version.as_str(), d.from.clone()));
    incident(inner, &env.name, what, opens);
    Ok(Some(why))
}

/// The environment a pipeline deploys to, when it is the pipeline of a deployment or a
/// rollback: its secrets go to it. A preview, from a pull request, is not given them.
pub(crate) fn deploying(deployments: &[Deployment], pipeline: u64) -> Option<&str> {
    deployments
        .iter()
        .find(|d| d.pipeline == Some(pipeline) && matches!(d.kind, Kind::Deploy | Kind::Rollback))
        .map(|d| d.environment.as_str())
}

/// A new deployment in the journal; its index.
fn record(
    inner: &mut Inner,
    env: &Environment,
    version: &str,
    kind: Kind,
    rolls_back: Option<u64>,
) -> usize {
    let id = inner.deployments.last().map_or(1, |d| d.id + 1);
    inner.deployments.push(Deployment {
        id,
        environment: env.name.clone(),
        version: version.to_owned(),
        from: env.active.clone(),
        kind,
        strategy: env.strategy,
        state: DeploymentState::WaitingApproval,
        pipeline: None,
        rolls_back,
        slot: None,
        created_at: now(),
        finished_at: None,
        reason: None,
        pull_request: None,
        url: None,
        repository: None,
        comments_url: None,
        e2e: None,
    });
    inner.deploys_changed = true;
    inner.deployments.len() - 1
}

/// What the incident is told of a rollback: `how` it came, or that it could not start.
fn asked(d: &Deployment, how: &str) -> String {
    let what = format!("rollback #{} to {} {how}", d.id, d.version);
    match (&d.state, &d.reason) {
        (DeploymentState::Failed, Some(why)) => format!("{what}, and refused: {why}"),
        _ => what,
    }
}

/// What the database has of the environments, their deployments and their incidents.
#[derive(Default)]
pub(crate) struct Written {
    pub(crate) environments: Prints<String>,
    pub(crate) deployments: Prints<u64>,
    pub(crate) incidents: Prints<u64>,
}

impl Written {
    /// Everything there is, as it is: just read from the database.
    pub(crate) fn all(inner: &Inner) -> Written {
        let mut written = Written::default();
        for e in &inner.environments {
            written.environments.wrote(&e.name, print(e));
        }
        for d in &inner.deployments {
            written.deployments.wrote(&d.id, print(d));
        }
        for i in &inner.incidents {
            written.incidents.wrote(&i.id, print(i));
        }
        written
    }
}

/// What the database does not have yet of them.
pub(crate) struct Unwritten<'a> {
    pub(crate) journal: runix_db::Journal<'a>,
    /// Their prints, in the same order.
    environments: Vec<[u8; 32]>,
    deployments: Vec<[u8; 32]>,
    incidents: Vec<[u8; 32]>,
    /// A deployment waits for its pipeline to be written: it goes with it.
    pub(crate) waits: bool,
}

impl<'a> Unwritten<'a> {
    /// Only those that are not as they were written: the journal of years is long, and
    /// every request waits for this. Without the deployments whose pipeline is one of
    /// `missing`, which the database does not have.
    pub(crate) fn of(
        written: &Written,
        environments: &'a [Environment],
        deployments: &'a [Deployment],
        incidents: &'a [Incident],
        asked: &'a Asked,
        missing: &std::collections::HashSet<u64>,
    ) -> Unwritten<'a> {
        let mut new = Unwritten {
            journal: runix_db::Journal::default(),
            environments: Vec::new(),
            deployments: Vec::new(),
            incidents: Vec::new(),
            waits: false,
        };
        for env in environments {
            if let Some(print) = written.environments.other(&env.name, env) {
                new.journal.environments.push(env);
                new.environments.push(print);
            }
        }
        for d in deployments {
            let Some(print) = written.deployments.other(&d.id, d) else {
                continue;
            };
            if d.pipeline.is_some_and(|p| missing.contains(&p)) {
                new.waits = true;
                continue;
            }
            let asked = asked.get(&d.id).map(|name| &**name);
            new.journal.deployments.push((d, asked));
            new.deployments.push(print);
        }
        for i in incidents {
            if let Some(print) = written.incidents.other(&i.id, i) {
                new.journal.incidents.push(i);
                new.incidents.push(print);
            }
        }
        new
    }

    /// The database has them all.
    pub(crate) fn wrote(self, written: &mut Written) {
        let Unwritten { journal, .. } = &self;
        for (env, print) in journal.environments.iter().zip(&self.environments) {
            written.environments.wrote(&env.name, *print);
        }
        for ((d, _), print) in journal.deployments.iter().zip(&self.deployments) {
            written.deployments.wrote(&d.id, *print);
        }
        for (i, print) in journal.incidents.iter().zip(&self.incidents) {
            written.incidents.wrote(&i.id, *print);
        }
    }

    /// Each of them alone: one the database refuses as it is keeps no other from being
    /// written.
    pub(crate) fn apart(self) -> Vec<Unwritten<'a>> {
        let one = |journal, environments, deployments, incidents| Unwritten {
            journal,
            environments,
            deployments,
            incidents,
            waits: false,
        };
        let empty = runix_db::Journal::default;
        let mut all = Vec::new();
        for (env, print) in self.journal.environments.into_iter().zip(self.environments) {
            let mut journal = empty();
            journal.environments.push(env);
            all.push(one(journal, vec![print], Vec::new(), Vec::new()));
        }
        for (d, print) in self.journal.deployments.into_iter().zip(self.deployments) {
            let mut journal = empty();
            journal.deployments.push(d);
            all.push(one(journal, Vec::new(), vec![print], Vec::new()));
        }
        for (i, print) in self.journal.incidents.into_iter().zip(self.incidents) {
            let mut journal = empty();
            journal.incidents.push(i);
            all.push(one(journal, Vec::new(), Vec::new(), vec![print]));
        }
        all
    }
}

/// The deployments asked for with an `Idempotency-Key`: whose request it was and its key,
/// by their number.
pub(crate) type Asked = std::collections::BTreeMap<u64, std::sync::Arc<crate::idempotency::Name>>;

/// The answer to the request that made a deployment, were it lost with the server that
/// made it: as the deployment is now.
pub(crate) fn made(inner: &Inner, name: &crate::idempotency::Name) -> Option<Vec<u8>> {
    let mut newest = inner.deploys_asked.iter().rev();
    let (id, _) = newest.find(|(_, asked)| ***asked == *name)?;
    let d = inner.deployments.iter().find(|d| d.id == *id)?;
    serde_json::to_vec(&deployment_view(inner, d)).ok()
}

/// Rows of the database, by key, each as the SHA-256 of what was written: told from what
/// is there now, whoever changed it.
#[derive(Default)]
pub(crate) struct Prints<K>(std::collections::HashMap<K, [u8; 32]>);

impl<K: Clone + Eq + std::hash::Hash> Prints<K> {
    /// Its print now, unless it is the one written.
    pub(crate) fn other<T: serde::Serialize>(&self, key: &K, row: &T) -> Option<[u8; 32]> {
        let now = print(row);
        (self.0.get(key) != Some(&now)).then_some(now)
    }

    pub(crate) fn wrote(&mut self, key: &K, print: [u8; 32]) {
        self.0.insert(key.clone(), print);
    }
}

fn print<T: serde::Serialize>(row: &T) -> [u8; 32] {
    let text = serde_json::to_vec(row).unwrap_or_default();
    <sha2::Sha256 as sha2::Digest>::digest(text).into()
}

/// Starts it, or says why it could not.
fn start_or_fail(inner: &mut Inner, index: usize) {
    if let Err(reason) = start(inner, index) {
        let d = &mut inner.deployments[index];
        d.state = DeploymentState::Failed;
        d.reason = Some(reason);
        d.finished_at = Some(now());
        if d.pull_request.is_some() {
            let id = d.id;
            inner.previews.owe(id);
        }
    }
}

/// Adds to the timeline of the incident open on `env`; when there is none and
/// `opens` gives the deployment that failed, or went back to a malicious package (its id,
/// version and the version before), opens one. Whether there is one now.
fn incident(
    inner: &mut Inner,
    env: &str,
    what: String,
    opens: Option<(u64, &str, Option<String>)>,
) -> bool {
    let event = IncidentEvent {
        at: now(),
        what,
        by: None,
    };
    if let Some(open) = inner
        .incidents
        .iter_mut()
        .rev()
        .find(|i| i.environment == env && i.is_open())
    {
        open.timeline.push(event);
        inner.deploys_changed = true;
        return true;
    }
    let Some((deployment, version, from)) = opens else {
        return false;
    };
    inner.deploys_changed = true;
    let id = inner.incidents.last().map_or(1, |i| i.id + 1);
    inner.incidents.push(Incident {
        id,
        environment: env.to_owned(),
        deployment,
        version: version.to_owned(),
        from,
        state: IncidentState::Open,
        opened_at: event.at,
        resolved_at: None,
        timeline: vec![event],
    });
    true
}

/// What the end-to-end tests of a preview said: nothing when they did not run (the
/// preview was not deployed, or has none).
fn e2e(p: &crate::Pipeline) -> Option<E2e> {
    let at = 1 + p.plan.jobs.first()?.actions.iter().position(|a| {
        matches!(a, runix_workflow::Action::Run { with, .. }
            if with.get("phase").map(String::as_str) == Some(runix_deploy::E2E_PHASE))
    })?;
    let job = p.jobs.first()?;
    let (passed, code) = match &job.state {
        JobState::Done(Status::Passed) => (true, None),
        JobState::Done(Status::Failed { step, code }) if *step >= at => (false, *code),
        JobState::Done(Status::TimedOut { step }) if *step >= at => (false, None),
        _ => return None,
    };
    Some(E2e {
        passed,
        code,
        tests: job.tests.len() as u64,
        failed: (job.tests.failed().iter())
            .map(runix_tests::TestCase::key)
            .collect(),
    })
}

/// Whether a deployment may have changed what its environment serves, as far as it went:
/// one of its instances began to be deployed, or in blue/green the traffic to be switched.
/// Not when its verification refused it.
fn touched(inner: &Inner, d: &Deployment) -> bool {
    let Some(id) = d.pipeline else {
        return false;
    };
    let Some(p) = inner.pipelines.iter().find(|p| p.id == id) else {
        return true;
    };
    let serves = |job: &str| match d.strategy {
        runix_deploy::Strategy::BlueGreen => job == "switch",
        _ => job != "verify",
    };
    (p.plan.jobs.iter().zip(&p.jobs))
        .any(|(planned, job)| serves(&planned.id) && job.started.is_some())
}

/// The deployment that runs on an environment, when there is one: another beside it would
/// cross it.
fn running(inner: &Inner, name: &str) -> Result<(), Refusal> {
    let one = inner.deployments.iter().find(|d| {
        d.environment == name && d.pull_request.is_none() && d.state == DeploymentState::Running
    });
    let Some(d) = one else {
        return Ok(());
    };
    let which = d.pipeline.map(|p| format!(" (#{}, pipeline #{p})", d.id));
    Err(refuse(
        StatusCode::CONFLICT,
        format!(
            "a deployment to {name} is already running{}",
            which.unwrap_or_default()
        ),
    ))
}

/// A deployment that failed: its id, its version and the version before it.
type Failed = (u64, String, Option<String>);

/// The deployments whose pipeline ended: the environment moves to the new version,
/// or the deployment fails, and rolls back by itself when the environment says so.
pub(crate) fn progress(inner: &mut Inner) {
    let mut rollbacks = Vec::new();
    // What the incidents of the environments are told: the environment, what
    // happened, and the deployment that failed when it opens one.
    let mut incidents: Vec<(String, String, Option<Failed>)> = Vec::new();
    for index in 0..inner.deployments.len() {
        let d = &inner.deployments[index];
        if d.state != DeploymentState::Running {
            continue;
        }
        let Some(p) = d
            .pipeline
            .and_then(|id| inner.pipelines.iter().find(|p| p.id == id))
        else {
            continue;
        };
        let Some(outcome) = crate::outcome(p) else {
            continue;
        };
        let e2e = (d.kind == Kind::Preview).then(|| e2e(p)).flatten();
        // Failing end-to-end tests do not undo the preview they tested: it is there.
        let outcome = if e2e.as_ref().is_some_and(|e| !e.passed) {
            Outcome::Passed
        } else {
            outcome
        };
        let failure = p
            .jobs
            .iter()
            .zip(&p.plan.jobs)
            .find_map(|(job, planned)| match &job.state {
                JobState::Done(Status::Failed { step, code }) => Some(format!(
                    "{} failed at {}{}",
                    planned.id,
                    planned.step(*step),
                    code.map(|c| format!(" (exit code {c})"))
                        .unwrap_or_default()
                )),
                JobState::Done(Status::TimedOut { .. }) => {
                    Some(format!("{} ran out of time", planned.id))
                }
                JobState::Done(Status::Unavailable(why)) => Some(format!("{}: {why}", planned.id)),
                _ => None,
            });
        // Refused by its verification: nothing was deployed, nothing to come back from.
        let refused = failure
            .as_deref()
            .is_some_and(|f| f.starts_with("verify ") || f.starts_with("verify:"));
        let failure = failure.map(|f| {
            if refused {
                format!("{f}: nothing was deployed")
            } else {
                f
            }
        });
        // Its other colour still serves: nothing to come back from either.
        let intact = !refused && d.kind == Kind::Deploy && !touched(inner, d);
        let failure = match (&d.from, intact) {
            (Some(from), true) => failure.map(|f| format!("{f}: {from} still serves")),
            _ => failure,
        };
        let (version, env_name, kind, id, slot) = (
            d.version.clone(),
            d.environment.clone(),
            d.kind,
            d.id,
            d.slot.clone(),
        );
        let d = &mut inner.deployments[index];
        d.finished_at = Some(now());
        d.e2e = e2e;
        inner.deploys_changed = true;
        let preview = matches!(kind, Kind::Preview | Kind::Teardown);
        if preview {
            inner.previews.owe(id);
        }
        let env_index = inner
            .environments
            .iter()
            .position(|e| e.name == env_name)
            .filter(|_| !preview);
        let what = match kind {
            Kind::Rollback => "rollback",
            _ => "deployment",
        };
        let of = if kind == Kind::Rollback { "to" } else { "of" };
        if !preview && outcome == Outcome::Passed {
            incidents.push((
                env_name.clone(),
                format!("{what} #{id} {of} {version} succeeded: {env_name} runs {version}"),
                None,
            ));
        }
        if outcome == Outcome::Passed {
            d.state = DeploymentState::Succeeded;
            if let Some(e) = env_index {
                let env = &mut inner.environments[e];
                env.active = Some(version);
                if slot.is_some() {
                    env.slot = slot;
                }
            }
        } else {
            d.state = DeploymentState::Failed;
            let reason = failure.unwrap_or_else(|| format!("its pipeline ended {outcome:?}"));
            d.reason = Some(reason.clone());
            if !preview && !refused {
                incidents.push((
                    env_name.clone(),
                    format!("{what} #{id} {of} {version} failed: {reason}"),
                    (kind == Kind::Deploy).then(|| (id, version.clone(), d.from.clone())),
                ));
            }
            if let Some(e) = env_index
                && kind == Kind::Deploy
                && !refused
                && !intact
                && inner.environments[e].auto_rollback
                && let Some(previous) = inner.deployments[index].from.clone()
            {
                rollbacks.push((e, previous, id));
            }
        }
    }
    for (env, what, opens) in incidents {
        let opens = opens
            .as_ref()
            .map(|(id, version, from)| (*id, version.as_str(), from.clone()));
        incident(inner, &env, what, opens);
    }
    for (e, previous, id) in rollbacks {
        let env = inner.environments[e].clone();
        let index = record(inner, &env, &previous, Kind::Rollback, Some(id));
        start_or_fail(inner, index);
        let what = asked(&inner.deployments[index], "started by itself");
        incident(inner, &env.name, what, None);
    }
    expire(inner);
}

/// The record that says where the preview of each pull request is: the latest one
/// that was not cancelled, of each environment, pull request and repository. A
/// preview destroyed is not there any more.
fn current(inner: &Inner) -> Vec<usize> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for (index, d) in inner.deployments.iter().enumerate().rev() {
        let Some(number) = d.pull_request else {
            continue;
        };
        if d.state == DeploymentState::Cancelled {
            continue;
        }
        if !seen.insert((d.environment.clone(), number, d.repository.clone())) {
            continue;
        }
        if d.kind == Kind::Teardown && d.state == DeploymentState::Succeeded {
            continue;
        }
        // Nothing was deployed: its pipeline never started.
        if d.kind == Kind::Preview && d.pipeline.is_none() && d.state == DeploymentState::Failed {
            continue;
        }
        out.push(index);
    }
    out.reverse();
    out
}

fn expires_at(inner: &Inner, d: &Deployment) -> Option<u64> {
    if d.kind != Kind::Preview || d.state != DeploymentState::Succeeded {
        return None;
    }
    let env = inner
        .environments
        .iter()
        .find(|e| e.name == d.environment)?;
    Some(d.finished_at? + env.preview.as_ref()?.expires?)
}

/// Destroys the preview a record says is there.
fn teardown(inner: &mut Inner, index: usize, why: &str) {
    let d = inner.deployments[index].clone();
    let Some(env) = inner
        .environments
        .iter()
        .find(|e| e.name == d.environment)
        .cloned()
    else {
        return;
    };
    let new = record(inner, &env, &d.version, Kind::Teardown, None);
    let t = &mut inner.deployments[new];
    t.from = Some(d.version.clone());
    t.pull_request = d.pull_request;
    t.url = d.url.clone();
    t.repository = d.repository.clone();
    t.comments_url = d.comments_url.clone();
    t.reason = Some(why.to_owned());
    // Destroying is never held back: not by an approval, nor by a lock.
    start_or_fail(inner, new);
}

/// The previews whose time is up are destroyed.
fn expire(inner: &mut Inner) {
    let now = now();
    for index in current(inner) {
        if expires_at(inner, &inner.deployments[index]).is_some_and(|at| at <= now) {
            teardown(inner, index, "it expired");
        }
    }
}

/// The pipeline of a pull request ended: when it passed, and the pull request is not
/// from a fork, every environment that makes previews deploys one at its commit.
pub(crate) fn previews_for(inner: &mut Inner, id: u64) {
    let Some(p) = inner.pipelines.iter().find(|p| p.id == id) else {
        return;
    };
    let Some(number) = p.pull_request else {
        return;
    };
    // One of its jobs built again alone is not the pull request.
    if p.fork || p.over || p.alone() || crate::outcome(p) != Some(Outcome::Passed) {
        return;
    }
    // Nor is a commit it is no longer at, when its pipeline ends after that of the next.
    let same = |q: &&crate::Pipeline| {
        q.pull_request == Some(number) && q.source.repository == p.source.repository && !q.alone()
    };
    let last = inner.pipelines.iter().filter(same).max_by_key(|q| q.id);
    if last.is_some_and(|q| q.source.revision != p.source.revision) {
        return;
    }
    let (repository, commit, comments_url) = (
        p.source.repository.clone(),
        p.source.revision.clone(),
        p.comments_url.clone(),
    );
    let templates: Vec<Environment> = inner
        .environments
        .iter()
        .filter(|e| e.preview.is_some())
        .cloned()
        .collect();
    for env in templates {
        let already = inner.deployments.iter().any(|d| {
            d.environment == env.name
                && d.kind == Kind::Preview
                && d.pull_request == Some(number)
                && d.repository.as_ref() == Some(&repository)
                && d.version == commit
                && matches!(
                    d.state,
                    DeploymentState::WaitingApproval
                        | DeploymentState::Running
                        | DeploymentState::Succeeded
                )
        });
        if already {
            continue;
        }
        let before = current(inner)
            .into_iter()
            .map(|i| &inner.deployments[i])
            .find(|d| {
                d.environment == env.name
                    && d.pull_request == Some(number)
                    && d.repository.as_ref() == Some(&repository)
            })
            .map(|d| d.version.clone());
        // One of a commit before that nobody approved yet would come back over it.
        for d in inner.deployments.iter_mut().filter(|d| {
            d.environment == env.name
                && d.kind == Kind::Preview
                && d.pull_request == Some(number)
                && d.repository.as_ref() == Some(&repository)
                && d.state == DeploymentState::WaitingApproval
        }) {
            d.state = DeploymentState::Cancelled;
            d.reason = Some("a later commit has its own".into());
            d.finished_at = Some(now());
        }
        let index = record(inner, &env, &commit, Kind::Preview, None);
        let d = &mut inner.deployments[index];
        d.from = before;
        d.pull_request = Some(number);
        d.url = env.preview.as_ref().map(|p| p.url_for(number));
        d.repository = Some(repository.clone());
        d.comments_url = comments_url.clone();
        if env.locked {
            d.state = DeploymentState::Cancelled;
            d.reason = Some(format!("{} is locked: no preview", env.name));
            d.finished_at = Some(now());
            let id = d.id;
            inner.previews.owe(id);
        } else if !env.approval {
            start_or_fail(inner, index);
        }
    }
}

/// A pull request closed: its previews are destroyed, and those that wait for an
/// approval are cancelled. Its pipelines that still run, or run again, will make none. The
/// teardowns started, and those pipelines.
pub(crate) fn close(inner: &mut Inner, number: u64, repository: &str) -> (Vec<u64>, Vec<u64>) {
    let mut still = Vec::new();
    for p in inner.pipelines.iter_mut().filter(|p| !p.over) {
        if p.pull_request == Some(number) && p.source.repository == repository {
            p.over = true;
            still.push(p.id);
        }
    }
    let ours = |d: &Deployment| {
        d.pull_request == Some(number) && d.repository.as_deref() == Some(repository)
    };
    for d in inner.deployments.iter_mut() {
        if ours(d) && d.state == DeploymentState::WaitingApproval {
            d.state = DeploymentState::Cancelled;
            d.reason = Some("the pull request was closed".into());
            d.finished_at = Some(now());
            inner.deploys_changed = true;
        }
    }
    let mut started = Vec::new();
    for index in current(inner) {
        let d = &inner.deployments[index];
        if !ours(d) || (d.kind == Kind::Teardown && d.state != DeploymentState::Failed) {
            continue;
        }
        teardown(inner, index, "the pull request was closed");
        if let Some(d) = inner.deployments.last() {
            started.push(d.id);
        }
    }
    (started, still)
}

/// The previews there are now.
pub(crate) fn previews(inner: &Inner) -> Vec<PreviewView> {
    current(inner)
        .into_iter()
        .map(|i| &inner.deployments[i])
        .map(|d| PreviewView {
            environment: d.environment.clone(),
            pull_request: d.pull_request.unwrap_or_default(),
            url: d.url.clone().unwrap_or_default(),
            commit: d.version.clone(),
            deployment: d.id,
            kind: d.kind,
            state: d.state,
            expires_at: expires_at(inner, d),
            e2e: d.e2e.clone(),
        })
        .collect()
}

/// `GET /api/v1/previews`.
pub(crate) async fn previews_route(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let inner = server.inner.lock().await;
    Json(previews(&inner)).into_response()
}

/// What a pull request is told of its preview: deployed (and where), destroyed, or why
/// not.
pub(crate) fn preview_comment(forge: &crate::Forge, d: &Deployment) -> String {
    let number = d.pull_request.unwrap_or_default();
    let short: String = d.version.chars().take(12).collect();
    let mut out = crate::forge::marker(&format!("preview:{}", d.environment));
    out.push_str(&format!(
        "\n### RUNIX · preview `{}-pr-{number}`\n\n",
        d.environment
    ));
    let pipeline = d.pipeline.map(|p| match &forge.public_url {
        Some(base) => format!(
            " · [pipeline #{p}]({}/pipelines/{p})",
            base.trim_end_matches('/')
        ),
        None => format!(" · pipeline #{p}"),
    });
    let pipeline = pipeline.unwrap_or_default();
    let url = d.url.as_deref().unwrap_or("");
    let reason = d.reason.as_deref().unwrap_or("");
    out.push_str(&match (d.kind, d.state) {
        (Kind::Preview, DeploymentState::Succeeded) => {
            format!(
                "**Deployed**: {url} at `{short}`{pipeline}{}",
                d.e2e.as_ref().map(e2e_line).unwrap_or_default()
            )
        }
        (Kind::Preview, DeploymentState::Cancelled) => format!("**Not deployed**: {reason}"),
        (Kind::Preview, _) => format!("**Not deployed** at `{short}`: {reason}{pipeline}"),
        (_, DeploymentState::Succeeded) => format!("**Destroyed**: {reason}{pipeline}"),
        _ => format!("**Not destroyed**: {reason}{pipeline}"),
    });
    out.push('\n');
    out
}

/// What the pull request is told of the end-to-end tests of its preview.
fn e2e_line(e: &E2e) -> String {
    let mut about = match e.tests {
        0 => Vec::new(),
        n => vec![crate::plural(n as usize, "test")],
    };
    about.extend(e.code.map(|c| format!("exit code {c}")));
    let about = if about.is_empty() {
        String::new()
    } else {
        format!(" ({})", about.join(", "))
    };
    let mut out = format!(
        "\n\n**End-to-end tests {}**{about}",
        if e.passed { "passed" } else { "failed" }
    );
    if e.passed {
        return out;
    }
    if !e.failed.is_empty() {
        out.push_str(&format!(": {} of {} failed", e.failed.len(), e.tests));
        for name in e.failed.iter().take(10) {
            out.push_str(&format!("\n- `{name}`"));
        }
        if e.failed.len() > 10 {
            out.push_str(&format!("\n- and {} more", e.failed.len() - 10));
        }
    }
    out
}

/// What changes between two releases: their files, by SHA-256.
fn changes(from: Option<&Release>, to: Option<&Release>) -> Vec<String> {
    let files = |r: Option<&Release>| -> BTreeMap<String, String> {
        r.map(|r| {
            r.assets
                .iter()
                .map(|a| (format!("{}/{}", a.artifact, a.path), a.sha256.clone()))
                .collect()
        })
        .unwrap_or_default()
    };
    let (a, b) = (files(from), files(to));
    let mut out = Vec::new();
    for (path, sha) in &b {
        match a.get(path) {
            Some(old) if old != sha => {
                out.push(format!("{path}: sha256 {} → {}", &old[..12], &sha[..12]))
            }
            None => out.push(format!("{path}: new")),
            _ => {}
        }
    }
    for path in a.keys().filter(|p| !b.contains_key(*p)) {
        out.push(format!("{path}: removed"));
    }
    out
}

fn env_view(inner: &Inner, env: &Environment) -> EnvironmentView {
    EnvironmentView {
        environment: env.clone(),
        journal: inner
            .deployments
            .iter()
            .rev()
            .filter(|d| d.environment == env.name)
            .cloned()
            .collect(),
    }
}

pub(crate) fn deployment_view(inner: &Inner, d: &Deployment) -> DeploymentView {
    let release = |v: &Option<String>| {
        v.as_ref()
            .and_then(|v| inner.releases.iter().find(|r| &r.version == v))
    };
    DeploymentView {
        deployment: d.clone(),
        changes: changes(release(&d.from), release(&Some(d.version.clone()))),
    }
}

/// `GET /api/v1/environments`.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    Json(server.inner.lock().await.environments.clone()).into_response()
}

/// `PUT /api/v1/environments/{name}`: creates it, or changes how it deploys (its
/// active version and colour stay).
pub(crate) async fn set(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(mut env): Json<Environment>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    env.name = name;
    let problems = env.problems();
    if !problems.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, problems.join("\n")).into_response();
    }
    let mut inner = server.inner.lock().await;
    let code = match inner.environments.iter_mut().find(|e| e.name == env.name) {
        Some(existing) => {
            env.active = existing.active.clone();
            env.slot = existing.slot.clone();
            *existing = env.clone();
            StatusCode::OK
        }
        None => {
            env.active = None;
            env.slot = None;
            inner.environments.push(env.clone());
            StatusCode::CREATED
        }
    };
    inner.deploys_changed = true;
    server.persist(&mut inner).await;
    (code, Json(env)).into_response()
}

/// `GET /api/v1/environments/{name}`: with its journal.
pub(crate) async fn get(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let inner = server.inner.lock().await;
    match inner.environments.iter().find(|e| e.name == name) {
        Some(env) => Json(env_view(&inner, env)).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no such environment").into_response(),
    }
}

/// Whether a deployment of `version` to `env` may start now: it was deployed to each
/// environment `after:` names, and that succeeded; and now is within `window:`.
fn conditions(inner: &Inner, env: &Environment, version: &str) -> Result<(), Refusal> {
    for before in &env.after {
        let done = inner.deployments.iter().any(|d| {
            d.environment == *before
                && d.version == version
                && d.kind == Kind::Deploy
                && d.state == DeploymentState::Succeeded
        });
        if !done {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "{} takes a version only after {before}, and {version} was not deployed there with success",
                    env.name
                ),
            ));
        }
    }
    if let Some(text) = &env.window
        && let Ok(window) = runix_deploy::Window::parse(text)
        && !window.contains(now())
    {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!(
                "{} is deployed only within {text} (UTC), and it is not now",
                env.name
            ),
        ));
    }
    Ok(())
}

/// The versions `env` takes now, the newest first; or why it takes none.
pub(crate) fn offers(inner: &Inner, env: &Environment) -> Result<Vec<String>, String> {
    if env.locked {
        return Err("it is locked".to_owned());
    }
    if let Err(Refusal(_, why)) = running(inner, &env.name) {
        return Err(why);
    }
    let mut why = "no release to deploy there yet".to_owned();
    let mut taken = Vec::new();
    for release in inner.releases.iter().rev() {
        if release.simulated || (env.published_only && release.state != ReleaseState::Published) {
            continue;
        }
        match conditions(inner, env, &release.version) {
            Ok(()) => taken.push(release.version.clone()),
            // That of the newest.
            Err(Refusal(_, no)) if taken.is_empty() => why = no,
            Err(_) => {}
        }
    }
    if taken.is_empty() {
        Err(why)
    } else {
        Ok(taken)
    }
}

/// Asks for a deployment of `version` to `name`: refused, waiting for an approval, or
/// started.
pub(crate) fn deploy(inner: &mut Inner, name: &str, version: &str) -> Result<Deployment, Refusal> {
    let env = inner
        .environments
        .iter()
        .find(|e| e.name == name)
        .cloned()
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such environment"))?;
    if env.locked {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("{name} is locked: no deployment"),
        ));
    }
    let release = inner
        .releases
        .iter()
        .find(|r| r.version == version)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, format!("no release {version}")))?;
    if release.simulated {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("release {version} is simulated: it is never deployed"),
        ));
    }
    if env.published_only && release.state != ReleaseState::Published {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("{name} only takes published releases, and {version} is not"),
        ));
    }
    running(inner, name)?;
    if env.files.is_some()
        && let Err(why) = crate::received::files_of(release)
    {
        return Err(refuse(StatusCode::CONFLICT, why));
    }
    conditions(inner, &env, version)?;
    let index = record(inner, &env, version, Kind::Deploy, None);
    if !env.approval {
        start_or_fail(inner, index);
    }
    Ok(inner.deployments[index].clone())
}

/// `POST /api/v1/environments/{name}/deploy`.
pub(crate) async fn deploy_route(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    with_key: Option<axum::Extension<crate::idempotency::Asked>>,
    Json(request): Json<DeployRequest>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let mut inner = server.inner.lock().await;
    let result = deploy(&mut inner, &name, &request.version);
    if let (Ok(d), Some(asked)) = (&result, with_key) {
        inner.deploys_asked.insert(d.id, asked.0.0);
    }
    server.persist(&mut inner).await;
    match result {
        Ok(d) => (StatusCode::CREATED, Json(deployment_view(&inner, &d))).into_response(),
        Err(r) => r.into_response(),
    }
}

/// What a rollback goes back to: the version before the active one, the latest that
/// succeeded there. After a deployment that failed in its middle, the active one, which it
/// began to replace; after a rollback that failed, the same one again.
pub(crate) fn before(inner: &Inner, name: &str) -> Result<(Environment, String), Refusal> {
    let env = inner
        .environments
        .iter()
        .find(|e| e.name == name)
        .cloned()
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such environment"))?;
    running(inner, name)?;
    let last = inner.deployments.iter().rev().find(|d| {
        d.environment == name
            && d.pull_request.is_none()
            && matches!(
                d.state,
                DeploymentState::Succeeded | DeploymentState::Failed
            )
    });
    let before = || {
        let succeeded = inner.deployments.iter().rev().filter(|d| {
            d.environment == name
                && d.pull_request.is_none()
                && d.state == DeploymentState::Succeeded
        });
        let mut versions = succeeded.map(|d| d.version.clone());
        versions.find(|v| Some(v) != env.active.as_ref())
    };
    let previous = match last.filter(|d| d.state == DeploymentState::Failed) {
        Some(d) if d.kind == Kind::Rollback => Some(d.version.clone()),
        Some(d) if touched(inner, d) => env.active.clone(),
        _ => before(),
    }
    .ok_or_else(|| refuse(StatusCode::CONFLICT, format!("no version before on {name}")))?;
    Ok((env, previous))
}

/// Back to the version [`before`].
pub(crate) fn rollback(inner: &mut Inner, name: &str) -> Result<Deployment, Refusal> {
    let (env, previous) = before(inner, name)?;
    let index = record(inner, &env, &previous, Kind::Rollback, None);
    start_or_fail(inner, index);
    let what = asked(&inner.deployments[index], "asked by hand");
    incident(inner, name, what, None);
    Ok(inner.deployments[index].clone())
}

/// No deployment there until it is unlocked; or unlocks it.
pub(crate) fn lock(inner: &mut Inner, name: &str, locked: bool) -> Result<Environment, Refusal> {
    let env = (inner.environments.iter_mut())
        .find(|e| e.name == name)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such environment"))?;
    env.locked = locked;
    let env = env.clone();
    inner.deploys_changed = true;
    Ok(env)
}

/// `POST /api/v1/environments/{name}/{action}`: rollback, lock, unlock.
pub(crate) async fn action(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((name, action)): Path<(String, String)>,
    with_key: Option<axum::Extension<crate::idempotency::Asked>>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let mut inner = server.inner.lock().await;
    let result = match action.as_str() {
        "rollback" => {
            let result = rollback(&mut inner, &name);
            if let (Ok(d), Some(asked)) = (&result, with_key) {
                inner.deploys_asked.insert(d.id, asked.0.0);
            }
            result.map(|d| Json(deployment_view(&inner, &d)).into_response())
        }
        "lock" | "unlock" => {
            lock(&mut inner, &name, action == "lock").map(|env| Json(env).into_response())
        }
        _ => Err(refuse(StatusCode::NOT_FOUND, "no such action")),
    };
    server.persist(&mut inner).await;
    result.unwrap_or_else(|r| r.into_response())
}

/// Approves or cancels a deployment that waits for an approval.
pub(crate) fn decide(inner: &mut Inner, id: u64, approve: bool) -> Result<Deployment, Refusal> {
    let index = inner
        .deployments
        .iter()
        .position(|d| d.id == id)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such deployment"))?;
    if inner.deployments[index].state != DeploymentState::WaitingApproval {
        return Err(refuse(
            StatusCode::CONFLICT,
            "this deployment does not wait for an approval",
        ));
    }
    if approve {
        let env = inner.deployments[index].environment.clone();
        if inner.environments.iter().any(|e| e.name == env && e.locked) {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("{env} is locked: no deployment"),
            ));
        }
        if inner.deployments[index].pull_request.is_none() {
            running(inner, &env)?;
        }
        let d = &inner.deployments[index];
        if d.kind == Kind::Deploy
            && let Some(environment) = inner.environments.iter().find(|e| e.name == env)
        {
            conditions(inner, environment, &d.version)?;
        }
        start_or_fail(inner, index);
    } else {
        let d = &mut inner.deployments[index];
        d.state = DeploymentState::Cancelled;
        d.reason = Some("cancelled before it started".into());
        d.finished_at = Some(now());
        inner.deploys_changed = true;
    }
    Ok(inner.deployments[index].clone())
}

/// `GET /api/v1/deployments/{id}`.
pub(crate) async fn deployment(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let inner = server.inner.lock().await;
    match inner.deployments.iter().find(|d| d.id == id) {
        Some(d) => Json(deployment_view(&inner, d)).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "no such deployment").into_response(),
    }
}

/// `POST /api/v1/deployments/{id}/{approve|cancel}`.
pub(crate) async fn deployment_action(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, action)): Path<(u64, String)>,
) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let approve = match action.as_str() {
        "approve" => true,
        "cancel" => false,
        _ => return refuse(StatusCode::NOT_FOUND, "no such action").into_response(),
    };
    let mut inner = server.inner.lock().await;
    let result = decide(&mut inner, id, approve);
    server.persist(&mut inner).await;
    match result {
        Ok(d) => Json(deployment_view(&inner, &d)).into_response(),
        Err(r) => r.into_response(),
    }
}

/// `GET /api/v1/incidents`: the latest first.
pub(crate) async fn incidents(State(server): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = server.user(&headers) {
        return r.into_response();
    }
    let inner = server.inner.lock().await;
    let list: Vec<&Incident> = inner.incidents.iter().rev().collect();
    Json(list).into_response()
}

/// Acknowledges (someone is on it) or resolves an incident, by `by`.
pub(crate) fn settle(
    inner: &mut Inner,
    id: u64,
    resolve: bool,
    note: Option<String>,
    by: &str,
) -> Result<Incident, Refusal> {
    let incident = inner
        .incidents
        .iter_mut()
        .find(|i| i.id == id)
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such incident"))?;
    let at = now();
    let what = match (resolve, incident.state) {
        (_, IncidentState::Resolved) => {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("incident #{id} is resolved already"),
            ));
        }
        (false, IncidentState::Acknowledged) => {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!("incident #{id} is acknowledged already"),
            ));
        }
        (false, IncidentState::Open) => {
            incident.state = IncidentState::Acknowledged;
            "acknowledged".to_owned()
        }
        (true, _) => {
            incident.state = IncidentState::Resolved;
            incident.resolved_at = Some(at);
            "resolved".to_owned()
        }
    };
    let what = match note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(note) => format!("{what}: {note}"),
        None => what,
    };
    incident.timeline.push(IncidentEvent {
        at,
        what,
        by: Some(by.to_owned()),
    });
    let settled = incident.clone();
    inner.deploys_changed = true;
    Ok(settled)
}

/// `POST /api/v1/incidents/{id}/{acknowledge|resolve}`, with an `IncidentNote` or nothing.
pub(crate) async fn incident_action(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path((id, action)): Path<(u64, String)>,
    body: axum::body::Bytes,
) -> Response {
    let Some(identity) = crate::bearer(&headers).and_then(|t| server.identity(&t)) else {
        return refuse(StatusCode::UNAUTHORIZED, "a token of the server is needed").into_response();
    };
    let resolve = match action.as_str() {
        "acknowledge" => false,
        "resolve" => true,
        _ => return refuse(StatusCode::NOT_FOUND, "no such action").into_response(),
    };
    let note = if body.is_empty() {
        IncidentNote::default()
    } else {
        match serde_json::from_slice::<Option<IncidentNote>>(&body) {
            Ok(n) => n.unwrap_or_default(),
            Err(e) => return refuse(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        }
    };
    let mut inner = server.inner.lock().await;
    let result = settle(&mut inner, id, resolve, note.note, &identity.name);
    server.persist(&mut inner).await;
    match result {
        Ok(i) => Json(i).into_response(),
        Err(r) => r.into_response(),
    }
}
