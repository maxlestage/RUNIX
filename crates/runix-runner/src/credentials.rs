//! Private repositories: the credentials Git uses to fetch them, over HTTPS or SSH.
//!
//! They are declared to the server (`runix server --git-credentials git.yml`), their
//! tokens and keys read from its environment:
//!
//! ```yaml
//! credentials:
//!   - url: https://git.example.org/acme/   # the repositories it opens, by prefix
//!     username: x-access-token
//!     token_env: RUNIX_GIT_ACME_TOKEN
//!   - url: git@git.example.org:acme/       # or ssh://git@git.example.org/acme/
//!     ssh_key_env: RUNIX_GIT_ACME_KEY      # a private key (a deploy key)
//!     known_hosts_env: RUNIX_GIT_HOSTS     # the keys of the hosts, as known_hosts
//! ```
//!
//! The server reads the workflow of such a repository with it, and gives it to the
//! jobs of its pipelines (never to those of a fork) for their clone. Over HTTPS, Git
//! gets it as an HTTP header for that prefix only, through its environment
//! (`GIT_CONFIG_*`); over SSH, the key and the hosts it trusts are written in a folder
//! of their own, readable by the user alone, for as long as Git runs, and `ssh` is told
//! to use them only (`GIT_SSH_COMMAND`): a host whose key is not among them is refused.
//! Never on a command line, never written in the repository it clones.

use std::fmt;
use std::path::PathBuf;

use base64::Engine;
use serde::{Deserialize, Serialize};

/// What opens the repositories under a prefix.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCredential {
    /// The start of the addresses of the repositories (`https://…`, `git@host:…`,
    /// `ssh://…`).
    pub url: String,
    /// Over HTTPS: who, and the token.
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub token: String,
    /// Over SSH: the private key, and the keys of the hosts it may be given to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts: Option<String>,
}

impl fmt::Debug for GitCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitCredential")
            .field("url", &self.url)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// A credential ready for Git: its variables and, over SSH, the folder of its key and
/// of the hosts it trusts, removed when this is dropped.
pub struct Prepared {
    environment: Vec<(String, String)>,
    dir: Option<PathBuf>,
    /// What tells the next agent to remove the folder, if this one is killed meanwhile:
    /// dropped after it.
    _marker: Option<runix_executor::leftovers::Marker>,
}

impl Prepared {
    pub fn environment(&self) -> &[(String, String)] {
        &self.environment
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A file only its owner reads.
fn private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    std::io::Write::write_all(&mut file, text.as_bytes())?;
    if !text.ends_with('\n') {
        std::io::Write::write_all(&mut file, b"\n")?;
    }
    Ok(())
}

/// What makes `ssh` ask a silent server whether it is there, and leave after two minutes.
pub(crate) const ALIVE: &str = "-o ServerAliveInterval=30 -o ServerAliveCountMax=4";

/// Quoted for the shell that runs `GIT_SSH_COMMAND`.
fn quoted(path: &std::path::Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// The addresses of repositories over SSH: `ssh://…`, or `user@host:path` as scp
/// writes them.
pub fn over_ssh(url: &str) -> bool {
    url.starts_with("ssh://")
        || (!url.contains("://")
            && url
                .split_once(':')
                .is_some_and(|(host, _)| host.contains('@') && !host.contains('/')))
}

impl GitCredential {
    /// What Git needs to use it: the header over HTTPS; over SSH, the key and the hosts
    /// written in a folder of their own (under the temporary folder).
    pub fn prepare(&self) -> Result<Prepared, String> {
        let (Some(key), Some(hosts)) = (&self.ssh_key, &self.known_hosts) else {
            return Ok(Prepared {
                environment: self.environment(),
                dir: None,
                _marker: None,
            });
        };
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default();
        let name = format!(
            "runix-ssh-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(&name);
        // Before the key is there: a job that comes later could read it.
        let marker = runix_executor::leftovers::Left {
            temporary: vec![name],
            ..Default::default()
        }
        .mark();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        // Removed as soon as it is dropped, even when writing in it fails.
        let mut prepared = Prepared {
            environment: Vec::new(),
            dir: Some(dir.clone()),
            _marker: marker,
        };
        let (key_file, hosts_file) = (dir.join("key"), dir.join("known_hosts"));
        private(&key_file, key).map_err(|e| format!("the SSH key: {e}"))?;
        private(&hosts_file, hosts).map_err(|e| format!("the known hosts: {e}"))?;
        prepared.environment = vec![(
            "GIT_SSH_COMMAND".into(),
            format!(
                "ssh -i {} -o IdentitiesOnly=yes -o BatchMode=yes -o UserKnownHostsFile={} -o GlobalKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes {ALIVE}",
                quoted(&key_file),
                quoted(&hosts_file)
            ),
        )];
        Ok(prepared)
    }

    /// What a job's log never shows of it: the token, the lines of the key.
    pub fn secrets(&self) -> Vec<String> {
        let mut out: Vec<String> = Some(self.token.clone())
            .filter(|t| !t.is_empty())
            .into_iter()
            .collect();
        if let Some(key) = &self.ssh_key {
            out.extend(
                key.lines()
                    .map(str::trim)
                    .filter(|l| l.len() >= 16 && !l.starts_with("-----"))
                    .map(str::to_owned),
            );
        }
        out
    }

    /// The variables that give Git the header, for this prefix only (none over SSH).
    pub fn environment(&self) -> Vec<(String, String)> {
        if self.ssh_key.is_some() {
            return Vec::new();
        }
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
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    token_env: Option<String>,
    #[serde(default)]
    ssh_key_env: Option<String>,
    #[serde(default)]
    known_hosts_env: Option<String>,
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
        if out.iter().any(|c| c.url == entry.url) {
            return Err(format!("{at}: declared twice"));
        }
        if over_ssh(&entry.url) {
            if entry.username.is_some() || entry.token_env.is_some() {
                return Err(format!(
                    "{at}: over SSH, a key opens it: `ssh_key_env` and `known_hosts_env`, not `username` nor `token_env`"
                ));
            }
            if entry.url.contains(char::is_whitespace) {
                return Err(format!("{at}: the url holds no space"));
            }
            let read = |name: &Option<String>, what: &str| {
                let name = name
                    .as_deref()
                    .ok_or_else(|| format!("{at}: over SSH, `{what}` is needed"))?;
                env(name)
                    .filter(|v| !v.trim().is_empty())
                    // On one line, its line breaks written `\n` (as an environment file
                    // of a service keeps it).
                    .map(|v| {
                        if v.contains('\n') {
                            v
                        } else {
                            v.replace("\\n", "\n")
                        }
                    })
                    .ok_or_else(|| format!("{at}: {name} is not set"))
            };
            let key = read(&entry.ssh_key_env, "ssh_key_env")?;
            if !key.contains("PRIVATE KEY-----") {
                return Err(format!(
                    "{at}: {} holds no private key (-----BEGIN … PRIVATE KEY-----)",
                    entry.ssh_key_env.unwrap_or_default()
                ));
            }
            let hosts = read(&entry.known_hosts_env, "known_hosts_env")?;
            out.push(GitCredential {
                url: entry.url,
                username: String::new(),
                token: String::new(),
                ssh_key: Some(key),
                known_hosts: Some(hosts),
            });
            continue;
        }
        if entry.ssh_key_env.is_some() || entry.known_hosts_env.is_some() {
            return Err(format!(
                "{at}: a key is for repositories over SSH (git@host:… or ssh://…)"
            ));
        }
        let (Some(username), Some(token_env)) = (entry.username, entry.token_env) else {
            return Err(format!(
                "{at}: over HTTPS, `username` and `token_env` are needed"
            ));
        };
        let Some(rest) = entry
            .url
            .strip_prefix("https://")
            .or_else(|| entry.url.strip_prefix("http://"))
        else {
            return Err(format!(
                "{at}: the url is that of repositories over HTTPS (https://…) or SSH (git@host:…, ssh://…)"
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
        if username.is_empty() || username.contains(':') {
            return Err(format!("{at}: a username, without `:`, is needed"));
        }
        let token = env(&token_env)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("{at}: {token_env} is not set"))?;
        out.push(GitCredential {
            url: entry.url,
            username,
            token,
            ssh_key: None,
            known_hosts: None,
        });
    }
    Ok(out)
}

/// The variables a file of credentials reads their tokens from.
pub fn variables(text: &str) -> Result<Vec<String>, String> {
    let file: File = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    Ok(file
        .credentials
        .into_iter()
        .flat_map(|c| [c.token_env, c.ssh_key_env, c.known_hosts_env])
        .flatten()
        .collect())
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
                FILE.replace("https://git.example.org/acme/", "ftp://x/"),
                "over HTTPS",
            ),
            (
                FILE.replace("https://git.example.org/acme/", "ssh://git@x/"),
                "over SSH, a key opens it",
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

    #[test]
    fn keys_open_repositories_over_ssh() {
        const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ\n-----END OPENSSH PRIVATE KEY-----";
        let env = |name: &str| match name {
            "KEY" => Some(KEY.to_owned()),
            "HOSTS" => Some("git.example.org ssh-ed25519 AAAAC3Nza".to_owned()),
            "NOT_A_KEY" => Some("hello".to_owned()),
            _ => None,
        };
        let file = "credentials:\n  - url: git@git.example.org:acme/\n    ssh_key_env: KEY\n    known_hosts_env: HOSTS\n  - url: ssh://git@git.example.org/team/\n    ssh_key_env: KEY\n    known_hosts_env: HOSTS\n";
        let found = read(file, env).unwrap();
        assert!(!format!("{found:?}").contains("b3BlbnNzaC1"));
        // The same key on one line, as a service's environment file keeps it.
        let flat = |name: &str| env(name).map(|v| v.replace('\n', "\\n"));
        assert_eq!(read(file, flat).unwrap(), found);
        assert!(find(&found, "git@git.example.org:acme/app.git").is_some());
        assert!(find(&found, "ssh://git@git.example.org/team/app.git").is_some());
        assert!(find(&found, "git@git.example.org:other/app.git").is_none());
        assert_eq!(variables(file).unwrap(), ["KEY", "HOSTS", "KEY", "HOSTS"]);
        assert_eq!(
            found[0].secrets(),
            ["b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ"]
        );
        assert!(found[0].environment().is_empty());

        // Ready for Git: a folder of its own, readable by its owner alone, gone after.
        let prepared = found[0].prepare().unwrap();
        let command = &prepared.environment()[0];
        assert_eq!(command.0, "GIT_SSH_COMMAND");
        assert!(
            command.1.contains("-o StrictHostKeyChecking=yes"),
            "{}",
            command.1
        );
        let key = command.1.split('\'').nth(1).unwrap().to_owned();
        assert_eq!(std::fs::read_to_string(&key).unwrap(), format!("{KEY}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&key).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        drop(prepared);
        assert!(!std::path::Path::new(&key).exists());

        for (bad, why) in [
            (
                file.replace("known_hosts_env: HOSTS\n  - url: ssh", "\n  - url: ssh"),
                "`known_hosts_env` is needed",
            ),
            (
                file.replace(
                    "ssh_key_env: KEY\n    known_hosts_env: HOSTS\n  - url: ssh",
                    "ssh_key_env: NOT_A_KEY\n    known_hosts_env: HOSTS\n  - url: ssh",
                ),
                "holds no private key",
            ),
            (
                file.replace(
                    "ssh_key_env: KEY\n    known_hosts_env: HOSTS\n  - url: ssh",
                    "ssh_key_env: GONE\n    known_hosts_env: HOSTS\n  - url: ssh",
                ),
                "GONE is not set",
            ),
            (
                file.replace("git@git.example.org:acme/", "https://git.example.org/acme/"),
                "a key is for repositories over SSH",
            ),
        ] {
            let e = read(&bad, env).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        }
        assert!(over_ssh("git@github.com:acme/app.git"));
        assert!(!over_ssh("https://github.com/acme/app.git"));
        assert!(!over_ssh("/srv/git/app.git"));
    }
}
