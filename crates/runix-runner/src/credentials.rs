//! Private repositories: the credentials Git uses to fetch them over HTTPS.
//!
//! They are declared to the server (`runix server --git-credentials git.yml`), their
//! tokens read from its environment:
//!
//! ```yaml
//! credentials:
//!   - url: https://git.example.org/acme/   # the repositories it opens, by prefix
//!     username: x-access-token
//!     token_env: RUNIX_GIT_ACME_TOKEN
//! ```
//!
//! The server reads the workflow of such a repository with it, and gives it to the
//! jobs of its pipelines (never to those of a fork) for their clone. Git gets it as an
//! HTTP header for that prefix only, through its environment (`GIT_CONFIG_*`): never on
//! a command line, never written in the repository it clones.

use std::fmt;

use base64::Engine;
use serde::{Deserialize, Serialize};

/// What opens the repositories under a prefix.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCredential {
    /// The start of the addresses of the repositories (`https://…`).
    pub url: String,
    pub username: String,
    pub token: String,
}

impl fmt::Debug for GitCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitCredential")
            .field("url", &self.url)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl GitCredential {
    /// The variables that give Git the header, for this prefix only.
    pub fn environment(&self) -> Vec<(String, String)> {
        let basic = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", self.username, self.token));
        vec![
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            (
                "GIT_CONFIG_KEY_0".into(),
                format!("http.{}.extraHeader", self.url),
            ),
            (
                "GIT_CONFIG_VALUE_0".into(),
                format!("Authorization: Basic {basic}"),
            ),
        ]
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    url: String,
    username: String,
    token_env: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    credentials: Vec<Entry>,
}

/// The credentials of a file, their tokens read with `env`, checked.
pub fn read(
    text: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Vec<GitCredential>, String> {
    let file: File = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    let mut out: Vec<GitCredential> = Vec::new();
    for (n, entry) in file.credentials.into_iter().enumerate() {
        let at = format!("credential {} ({})", n + 1, entry.url);
        let Some(rest) = entry
            .url
            .strip_prefix("https://")
            .or_else(|| entry.url.strip_prefix("http://"))
        else {
            return Err(format!(
                "{at}: the url is that of repositories over HTTPS (https://…)"
            ));
        };
        if rest.split('/').next().is_none_or(str::is_empty) {
            return Err(format!("{at}: the url names no host"));
        }
        if entry.url.contains('@') || entry.url.contains(char::is_whitespace) {
            return Err(format!(
                "{at}: the url holds no user nor space; give `username`"
            ));
        }
        if entry.username.is_empty() || entry.username.contains(':') {
            return Err(format!("{at}: a username, without `:`, is needed"));
        }
        if out.iter().any(|c| c.url == entry.url) {
            return Err(format!("{at}: declared twice"));
        }
        let token = env(&entry.token_env)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("{at}: {} is not set", entry.token_env))?;
        out.push(GitCredential {
            url: entry.url,
            username: entry.username,
            token,
        });
    }
    Ok(out)
}

/// The variables a file of credentials reads their tokens from.
pub fn variables(text: &str) -> Result<Vec<String>, String> {
    let file: File = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    Ok(file.credentials.into_iter().map(|c| c.token_env).collect())
}

/// The credential for a repository: the one whose prefix is the longest that starts its
/// address.
pub fn find<'a>(credentials: &'a [GitCredential], repository: &str) -> Option<&'a GitCredential> {
    credentials
        .iter()
        .filter(|c| repository.starts_with(&c.url))
        .max_by_key(|c| c.url.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "credentials:\n  - url: https://git.example.org/\n    username: ci\n    token_env: GIT_ALL\n  - url: https://git.example.org/acme/\n    username: x-access-token\n    token_env: GIT_ACME\n";

    fn env(name: &str) -> Option<String> {
        match name {
            "GIT_ALL" => Some("token-for-all".into()),
            "GIT_ACME" => Some("token-for-acme".into()),
            _ => None,
        }
    }

    #[test]
    fn credentials_are_read_checked_and_found_by_prefix() {
        let found = read(FILE, env).unwrap();
        assert_eq!(found.len(), 2);
        assert!(!format!("{found:?}").contains("token-for"));
        assert_eq!(
            find(&found, "https://git.example.org/acme/app.git")
                .unwrap()
                .token,
            "token-for-acme"
        );
        assert_eq!(
            find(&found, "https://git.example.org/other/app.git")
                .unwrap()
                .token,
            "token-for-all"
        );
        assert!(find(&found, "https://elsewhere.example.org/acme/app.git").is_none());
        assert_eq!(variables(FILE).unwrap(), ["GIT_ALL", "GIT_ACME"]);

        let header = found[1].environment();
        assert_eq!(
            header[1].1,
            "http.https://git.example.org/acme/.extraHeader"
        );
        // ci:token-for-acme as Git sends it.
        assert_eq!(
            header[2].1,
            "Authorization: Basic eC1hY2Nlc3MtdG9rZW46dG9rZW4tZm9yLWFjbWU="
        );

        for (bad, why) in [
            (FILE.replace("GIT_ACME", "GIT_NONE"), "GIT_NONE is not set"),
            (
                FILE.replace("https://git.example.org/acme/", "ssh://git@x/"),
                "over HTTPS",
            ),
            (
                FILE.replace("https://git.example.org/acme/", "https://u@x/"),
                "holds no user",
            ),
            (
                FILE.replace("username: ci", "username: \"a:b\""),
                "without `:`",
            ),
            (
                FILE.replace("https://git.example.org/acme/", "https://git.example.org/"),
                "declared twice",
            ),
        ] {
            let e = read(&bad, env).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        }
    }
}
