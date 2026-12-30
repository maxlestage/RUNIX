//! The files a workflow includes, read by the server: those of its repository at its
//! commit, those of others at the reference it says.
//!
//! Whoever writes a workflow chooses the addresses. Those the server opens are of the host
//! of its repository, or over HTTPS or SSH; the credentials it was given open those of the
//! same owner only, or one who writes in a repository would read the others through it. A
//! pull request from a fork has none, and stays on that host.

use std::path::Path;
use std::time::Duration;

use axum::http::StatusCode;
use runix_runner::credentials::{self, GitCredential};
use runix_runner::protocol::Source;
use runix_runner::same_host;
use runix_workflow::include::{self, Elsewhere};

use crate::hooks::{fetch_within, scratch};
use crate::{Refusal, Shared, refuse};

/// How long Git may take for one of them.
const READING: Duration = Duration::from_secs(120);

/// Who asks, and what opens the repositories.
#[derive(Clone)]
pub(crate) struct Reader {
    credentials: Vec<GitCredential>,
    fork: bool,
}

/// Its text, and the problems in it when it cannot be read whole.
pub(crate) type Whole = Result<String, Vec<String>>;

impl Reader {
    pub(crate) fn new(server: &Shared, fork: bool) -> Reader {
        Reader {
            credentials: server.config.policy.git_credentials.clone(),
            fork,
        }
    }

    /// Whether `address` may be asked for a workflow of `repository`, and with what.
    fn opens(&self, address: &str, repository: &str) -> Result<Option<&GitCredential>, String> {
        let near = same_host(address, repository);
        if !near && self.fork {
            return Err(
                "a pull request from a fork includes files of the host of its repository only"
                    .into(),
            );
        }
        let over_ssh = !address.contains("://") && address.contains('@');
        if !near && !over_ssh && !address.starts_with("https://") && !address.starts_with("ssh://")
        {
            return Err("another host is reached over HTTPS or SSH".into());
        }
        let own =
            near && runix_auth::organisation_of(address) == runix_auth::organisation_of(repository);
        Ok((own && !self.fork)
            .then(|| credentials::find(&self.credentials, address))
            .flatten())
    }

    /// `text`, the workflow of `source`, with the files it includes; its commit is in the
    /// repository of `dir`.
    pub(crate) fn whole(&self, dir: &Path, text: &str, source: &Source) -> Whole {
        let own = source.revision.as_str();
        let mut others = Elsewhere::new(dir.join("runix-include"), |dir, args, address| {
            let credential = match address {
                Some(address) => self.opens(address, &source.repository)?,
                None => None,
            };
            fetch_within(dir, args, credential, READING)
        });
        let mut found = |file: &include::Include| match file.repository {
            Some(_) => others.read(file),
            None => {
                let named = format!("{own}:{}", file.file);
                fetch_within(dir, &["show", &named], None, READING)
                    .map_err(|_| format!("the repository has no such file at {own}"))
            }
        };
        include::bundle(text, &mut found).map_err(|e| e.problems())
    }
}

/// A workflow submitted without the files it includes, with them: read by the server where
/// its source is.
pub(crate) async fn submitted(
    server: &Shared,
    source: &Source,
    text: &mut String,
) -> Result<(), Refusal> {
    if !include::wanted(text) {
        return Ok(());
    }
    let reader = Reader::new(server, false);
    let credential = crate::hooks::credential_for(server, &source.repository);
    let (source, own) = (source.clone(), text.clone());
    let read = tokio::task::spawn_blocking(move || {
        scratch(|dir| {
            let commit = crate::hooks::fetched(dir, &source, credential.as_ref())?;
            let at = Source {
                revision: commit,
                ..source.clone()
            };
            Ok(reader.whole(dir, &own, &at))
        })
    })
    .await;
    let problems = match read {
        Ok(Ok(Ok(whole))) => {
            *text = whole;
            return Ok(());
        }
        Ok(Ok(Err(problems))) => problems.join("\n"),
        Ok(Err(e)) => format!("the files it includes cannot be read: {e}"),
        Err(e) => return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    };
    Err(refuse(StatusCode::UNPROCESSABLE_ENTITY, problems))
}

/// What the project of a workflow that was sent is written in, when it asks: read at its
/// commit. `None` when it does not ask, or when nobody could look.
pub(crate) async fn languages(
    server: &Shared,
    source: &Source,
    workflow: &runix_workflow::Workflow,
) -> Option<Vec<String>> {
    let mut asked = (workflow.jobs.values()).filter_map(|job| job.condition.as_deref());
    if !asked.any(|text| runix_workflow::condition::parse(text).is_ok_and(|c| c.asks_language())) {
        return None;
    }
    let credential = crate::hooks::credential_for(server, &source.repository);
    let source = source.clone();
    tokio::task::spawn_blocking(move || {
        scratch(|dir| {
            let commit = crate::hooks::fetched(dir, &source, credential.as_ref())?;
            crate::hooks::languages(dir, &commit)
        })
    })
    .await
    .ok()?
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_credentials_open_the_repositories_of_the_same_owner_only() {
        let file = "credentials:\n  - url: https://git.example.org/\n    username: ci\n    token_env: GIT_ALL\n";
        let credentials =
            credentials::read(file, |_: &str| Some("a-token-for-all".to_owned())).unwrap();
        let reader = |fork| Reader {
            credentials: credentials.clone(),
            fork,
        };
        let own = "https://git.example.org/acme/app.git";
        let with = |address: &str, fork| reader(fork).opens(address, own).map(|c| c.is_some());
        assert_eq!(with("https://git.example.org/acme/ci.git", false), Ok(true));
        assert_eq!(with("https://git.example.org/ACME/ci", false), Ok(true));
        // Another owner, another host: as anyone may read them.
        assert_eq!(
            with("https://git.example.org/other/ci.git", false),
            Ok(false)
        );
        assert_eq!(with("https://github.com/acme/ci.git", false), Ok(false));
        assert_eq!(with("git@github.com:acme/ci.git", false), Ok(false));
        // What only the machine of the server would reach.
        for address in [
            "http://127.0.0.1:9000/acme/ci",
            "/srv/git/ci.git",
            "../ci",
            "file:///srv/ci",
            "git://internal/ci",
        ] {
            assert!(with(address, false).is_err(), "{address}");
        }
        // From a fork: no credential, and nowhere else.
        assert_eq!(with("https://git.example.org/acme/ci.git", true), Ok(false));
        assert!(with("https://github.com/acme/ci.git", true).is_err());
        // On one machine, for a trial: its own folders.
        assert!(reader(false).opens("/srv/ci", "/srv/app").is_ok());
        assert!(reader(false).opens("file:///srv/ci", "/srv/app").is_err());
    }
}
