//! The pushes made while no server ran. A forge that cannot deliver a webhook does not
//! deliver it later (GitHub), or tries for a while only: a push made while the server was
//! stopped, for its upgrade say, would never be tested.
//!
//! The server keeps where the branches and the tags of a repository were when its webhook
//! last told of a push ([`told`]). When it starts, it asks the repository where they are
//! now (`git ls-remote`), twice, [`GRACE`] apart, so that a webhook on its way comes first:
//! each one that moved, and of which nothing was told, is taken as the push it was. The
//! same delivery, come after all, is known (`hooks::received`). A branch that is no more
//! is taken as its deletion, the same way.
//!
//! A repository whose webhook was removed, or renamed, is no longer told of, and nobody
//! wants its pushes: while the server runs, it looks every [`LOOK`] whether something moved
//! without a word. Then it is forgotten until its webhook tells of a push again.
//!
//! Its pull requests: [`crate::proposals`].

use std::collections::BTreeMap;
use std::sync::Weak;
use std::time::Duration;

use runix_runner::credentials::GitCredential;
use serde::{Deserialize, Serialize};

use crate::{Server, Shared};

/// How long a push has to be told by its webhook.
pub(crate) const GRACE: Duration = Duration::from_secs(15);
/// How often the server looks whether the webhooks still tell of every push.
const LOOK: Duration = Duration::from_secs(3600);
/// When a repository that does not answer as the server starts is asked again.
const AGAIN: [Duration; 3] = [
    Duration::from_secs(60),
    Duration::from_secs(600),
    Duration::from_secs(1800),
];
/// The most pushes of a repository taken at once: more is not people pushing.
pub(crate) const MOST: usize = 20;

/// What the forge says with a push, and Git does not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct About {
    /// Where the status of a commit goes, `{sha}` in the place of the commit.
    pub(crate) status_url: Option<String>,
    pub(crate) default_branch: Option<String>,
}

/// A branch or a tag that moved: where it was, if it was there, and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Moved {
    pub(crate) reference: String,
    pub(crate) before: Option<String>,
    pub(crate) at: At,
}

/// Where a branch or a tag is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct At {
    /// What it names: a commit, or the object of an annotated tag.
    pub(crate) hash: String,
    /// The commit of an annotated tag.
    pub(crate) commit: Option<String>,
}

impl At {
    pub(crate) fn is(&self, hash: &str) -> bool {
        self.hash == hash || self.commit.as_deref() == Some(hash)
    }
}

type Heads = BTreeMap<String, At>;

/// What a repository had and nobody told.
#[derive(Default)]
struct Untold {
    moved: Vec<Moved>,
    /// The branches and the tags that are no more, and where they were.
    gone: Vec<(String, String)>,
}

/// What `git ls-remote` says of the branches and the tags.
fn read(said: &str) -> Heads {
    let mut heads = Heads::new();
    for (hash, reference) in said.lines().filter_map(|line| line.split_once('\t')) {
        if !crate::hooks::hash(hash) {
            continue;
        }
        if let Some(tag) = reference.strip_suffix("^{}") {
            if let Some(at) = heads.get_mut(tag) {
                at.commit = Some(hash.to_owned());
            }
        } else if reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/") {
            let hash = hash.to_owned();
            heads.insert(reference.to_owned(), At { hash, commit: None });
        }
    }
    heads
}

/// Where the branches and the tags of a repository are, asked of it.
async fn heads(server: &Shared, repository: &str) -> Result<Heads, String> {
    let credential: Option<GitCredential> = crate::hooks::credential_for(server, repository);
    let repository = repository.to_owned();
    tokio::task::spawn_blocking(move || {
        if repository.starts_with('-') {
            return Err("invalid repository".to_owned());
        }
        let args = ["ls-remote", "--heads", "--tags", "--", &repository];
        crate::hooks::git_in(&std::env::temp_dir(), &args, credential.as_ref())
            .map(|said| read(&said))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// What moved since: the branches first, then the tags.
fn moved(seen: &BTreeMap<String, String>, now: &Heads) -> Vec<Moved> {
    now.iter()
        .filter(|(reference, at)| !seen.get(*reference).is_some_and(|hash| at.is(hash)))
        .map(|(reference, at)| Moved {
            reference: reference.clone(),
            before: seen.get(reference).cloned(),
            at: at.clone(),
        })
        .collect()
}

/// What is no more, and where it was.
fn gone(seen: &BTreeMap<String, String>, now: &Heads) -> Vec<(String, String)> {
    (seen.iter())
        .filter(|(reference, _)| !now.contains_key(*reference))
        .map(|(reference, hash)| (reference.clone(), hash.clone()))
        .collect()
}

/// The webhook of a repository told of a push, and it was answered: where that branch or
/// tag is now (nowhere: deleted).
pub(crate) async fn told(
    server: &Shared,
    repository: &str,
    reference: &str,
    hash: Option<&str>,
    about: &About,
) {
    let Some(db) = &server.db else {
        return;
    };
    let about = serde_json::to_value(about).unwrap_or_default();
    match db.saw_push(repository, reference, hash, &about).await {
        Ok(true) => {}
        // The first one, or the first for long: where the others are.
        Ok(false) => {
            let (server, repository) = (server.clone(), repository.to_owned());
            tokio::spawn(async move { know(&server, &repository).await });
        }
        Err(e) => tracing::warn!("the push to {reference} of {repository} is not noted: {e}"),
    }
}

/// Where all the branches and the tags of a repository are, kept.
async fn know(server: &Shared, repository: &str) {
    let Some(db) = &server.db else {
        return;
    };
    let kept = match heads(server, repository).await {
        Ok(now) => {
            let now: Vec<(&str, &str)> = (now.iter())
                .map(|(reference, at)| (reference.as_str(), at.hash.as_str()))
                .collect();
            (db.save_heads(repository, &now).await).map_err(|e| e.to_string())
        }
        Err(e) => Err(e),
    };
    if let Err(e) = kept {
        // The next push tries again.
        tracing::warn!("where the branches of {repository} are is not known: {e}");
    }
}

/// Takes the pushes missed once the server starts, then looks whether the webhooks tell of
/// every push, for as long as it runs.
pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    if server.upgrade().is_none_or(|s| s.db.is_none()) {
        return;
    }
    runtime.spawn(async move {
        let mut left: Option<Vec<String>> = None;
        for wait in [Duration::ZERO].into_iter().chain(AGAIN) {
            tokio::time::sleep(wait).await;
            let Some(server) = crate::there(&server) else {
                return;
            };
            let silent = catch_up(&server, left.as_deref()).await;
            if silent.is_empty() {
                break;
            }
            left = Some(silent);
        }
        loop {
            tokio::time::sleep(LOOK).await;
            let Some(server) = crate::there(&server) else {
                return;
            };
            look(&server).await;
        }
    });
}

/// The repositories whose webhook tells of their pushes, or of their pull requests, and
/// what it said of them.
async fn known(server: &Shared) -> Vec<(runix_db::Hooked, About)> {
    let Some(db) = &server.db else {
        return Vec::new();
    };
    match db.hooked().await {
        Ok(all) => (all.into_iter())
            .map(|one| {
                let about = serde_json::from_value(one.about.clone()).unwrap_or_default();
                (one, about)
            })
            .collect(),
        Err(e) => {
            tracing::warn!("the repositories of the webhook: {e}");
            Vec::new()
        }
    }
}

/// What moved in a repository, or went, and nobody told, in [`GRACE`].
async fn untold(server: &Shared, repository: &str) -> Result<Untold, String> {
    let Some(db) = &server.db else {
        return Ok(Untold::default());
    };
    let seen = || async { db.heads(repository).await.map_err(|e| e.to_string()) };
    // In this order: what a webhook tells in between is not taken for something gone.
    let before = seen().await?;
    let now = heads(server, repository).await?;
    if now.is_empty() && !before.is_empty() {
        // Rather than take all its branches for new ones next time.
        return Err("it says it has no branch any more".to_owned());
    }
    let first = (moved(&before, &now), gone(&before, &now));
    if first.0.is_empty() && first.1.is_empty() {
        return Ok(Untold::default());
    }
    tokio::time::sleep(GRACE).await;
    let (before, now) = (seen().await?, heads(server, repository).await?);
    let (mut moved, mut gone) = (moved(&before, &now), gone(&before, &now));
    // Moved again meanwhile: its webhook is on its way, the server being there.
    moved.retain(|m| first.0.contains(m));
    gone.retain(|g| first.1.contains(g));
    Ok(Untold { moved, gone })
}

/// The pushes missed, started; the repositories that did not answer. `only` some of them.
async fn catch_up(server: &Shared, only: Option<&[String]>) -> Vec<String> {
    let mut silent = Vec::new();
    let mut looking = tokio::task::JoinSet::new();
    for (one, about) in known(server).await {
        let repository = one.repository;
        if only.is_some_and(|only| !only.contains(&repository)) {
            continue;
        }
        // A few at once: each is a request to a forge.
        if looking.len() >= 4
            && let Some(Ok(Some(name))) = looking.join_next().await
        {
            silent.push(name);
        }
        let server = server.clone();
        looking.spawn(async move {
            let pushes = async {
                if one.heads {
                    let untold = untold(&server, &repository).await?;
                    take(&server, &repository, &about, untold).await;
                }
                Ok::<_, String>(())
            };
            let proposals = async {
                if one.proposals {
                    crate::proposals::catch_up(&server, &repository, &about).await?;
                }
                Ok::<_, String>(())
            };
            let (pushes, proposals) = tokio::join!(pushes, proposals);
            let mut silent = false;
            for (what, done) in [("pushes", pushes), ("pull requests", proposals)] {
                if let Err(e) = done {
                    tracing::warn!("the {what} {repository} had meanwhile are not known: {e}");
                    silent = true;
                }
            }
            silent.then_some(repository)
        });
    }
    while let Some(done) = looking.join_next().await {
        silent.extend(done.ok().flatten());
    }
    silent
}

/// The pushes a repository had while no server ran, as if its webhook told them now.
async fn take(server: &Shared, repository: &str, about: &About, untold: Untold) {
    let Some(db) = &server.db else {
        return;
    };
    let Untold { moved, gone } = untold;
    let branches = |r: &str| r.starts_with("refs/heads/");
    let ends = gone.iter().filter(|(r, _)| branches(r)).count();
    if ends > MOST {
        tracing::warn!(
            "{repository}: {ends} branches were deleted while no server ran: the first {MOST} are told"
        );
    }
    let mut left = MOST;
    for (reference, was) in gone {
        if branches(&reference) && left > 0 {
            left -= 1;
            crate::hooks::missed_end(server, repository, about, &reference, &was).await;
        }
        if let Err(e) = db.set_head(repository, &reference, None).await {
            tracing::warn!("{reference} of {repository} is not forgotten: {e}");
        }
    }
    if moved.len() > MOST {
        tracing::warn!(
            "{repository}: {} branches and tags moved while no server ran: the first {MOST} are run",
            moved.len()
        );
    }
    for (number, one) in moved.into_iter().enumerate() {
        if number < MOST {
            crate::hooks::missed(server, repository, about, &one).await;
        }
        let kept = db.set_head(repository, &one.reference, Some(&one.at.hash));
        if let Err(e) = kept.await {
            tracing::warn!("{} of {repository} is not noted: {e}", one.reference);
        }
    }
}

/// Whether the webhook of each repository still tells of its pushes: one that does not is
/// forgotten until it does.
async fn look(server: &Shared) {
    for (one, about) in known(server).await {
        let repository = one.repository;
        if one.proposals {
            crate::proposals::look(server, &repository, &about).await;
        }
        if !one.heads {
            continue;
        }
        let Ok(untold) = untold(server, &repository).await else {
            continue;
        };
        let Some(db) = &server.db else {
            return;
        };
        for (reference, _) in &untold.gone {
            if let Err(e) = db.set_head(&repository, reference, None).await {
                tracing::warn!("{reference} of {repository} is not forgotten: {e}");
            }
        }
        if let Some(one) = untold.moved.first() {
            tracing::warn!(
                "{} of {repository} moved and its webhook did not tell: its pushes are not looked for until it does",
                one.reference
            );
            if let Err(e) = db.forget_heads(&repository).await {
                tracing::warn!("{repository}: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_moved_is_told_from_what_did_not() {
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let now = read(&format!(
            "{a}\trefs/heads/main\n{b}\trefs/heads/new\n{c}\trefs/tags/v1\n{a}\trefs/tags/v1^{{}}\n\
             {b}\trefs/pull/1/head\nwarning: something\n{a}\trefs/tags/v2\n"
        ));
        assert_eq!(now.len(), 4);
        let seen = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            (pairs.iter())
                .map(|(r, h)| ((*r).to_owned(), (*h).to_owned()))
                .collect()
        };
        let names = |seen: &BTreeMap<String, String>| -> Vec<(String, bool)> {
            (moved(seen, &now).into_iter())
                .map(|m| (m.reference, m.before.is_some()))
                .collect()
        };
        // An annotated tag is where it was, whether told by its object or its commit.
        for tag in [&a, &c] {
            let seen = seen(&[
                ("refs/heads/main", &a),
                ("refs/heads/new", &b),
                ("refs/tags/v1", tag),
                ("refs/tags/v2", &a),
                ("refs/heads/gone", &a),
            ]);
            assert_eq!(names(&seen), []);
            assert_eq!(
                gone(&seen, &now),
                [("refs/heads/gone".to_owned(), a.clone())]
            );
        }
        assert_eq!(
            names(&seen(&[("refs/heads/main", &c), ("refs/tags/v2", &a)])),
            [
                ("refs/heads/main".to_owned(), true),
                ("refs/heads/new".to_owned(), false),
                ("refs/tags/v1".to_owned(), false),
            ]
        );
    }
}
