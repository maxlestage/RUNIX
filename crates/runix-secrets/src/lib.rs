//! The secrets of RUNIX.
//!
//! - **Encrypted at rest** with AES-256-GCM: a random nonce for every encryption, and
//!   the repository and the name as associated data, so that a ciphertext moved to
//!   another secret no longer opens. The key is the server's (`RUNIX_SECRETS_KEY`, or a
//!   key file created once in its data folder).
//! - **Scoped** to a repository, and optionally to some of its branches (globs).
//! - **Given only to the jobs that ask** for them by name (`secrets: [DEPLOY_TOKEN]`).
//! - **Masked** in the logs: every line a job writes has their values replaced.
//!
//! The same key derives the key of the folders a repository keeps on the server
//! ([`Vault::folders_key`]), which [`pieces`] encrypts them with.

pub mod pieces;

use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use serde::{Deserialize, Serialize};

/// What replaces a secret in a log.
pub const MASK: &str = "***";

/// A secret as it is kept: never its value in clear.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    /// The repository whose pipelines get it; empty for a secret of an organisation.
    pub repository: String,
    /// A secret of an organisation: given to the pipelines of all its repositories,
    /// after a secret of the same name of the repository itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organisation: Option<String>,
    pub name: String,
    /// The branches it is given to (globs); every branch and tag when empty.
    pub branches: Vec<String>,
    /// The jobs it is given to (globs on their id); every job that names it when
    /// empty. Kept from the others, even when they name it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<String>,
    /// The pipelines it is given to (globs on their name, `main` when the workflow
    /// names none); every pipeline of its repository when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipelines: Vec<String>,
    /// The environment it belongs to: given only to the deployments to it, never to
    /// another pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// A temporary secret: given to no job from then on (seconds since 1970), and
    /// removed by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Given only to a manual job a person approved (one with the `approve`
    /// permission): never to a job that runs without a person's look at it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approval: bool,
    /// Kept in an external system of secrets (`vault:PATH#FIELD`, a HashiCorp Vault):
    /// the value is read there, and read again by the server when it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<String>,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
    /// When it was last set, in seconds since 1970.
    pub updated_at: u64,
}

impl std::fmt::Debug for Sealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealed")
            .field("repository", &self.repository)
            .field("organisation", &self.organisation)
            .field("name", &self.name)
            .field("branches", &self.branches)
            .field("jobs", &self.jobs)
            .field("pipelines", &self.pipelines)
            .field("environment", &self.environment)
            .field("expires_at", &self.expires_at)
            .field("approval", &self.approval)
            .field("external", &self.external)
            .finish_non_exhaustive()
    }
}

/// A value that never shows in `Debug` output.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Value(pub String);

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(MASK)
    }
}

/// A name a secret can have: `DEPLOY_TOKEN`, as an environment variable.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('A'..='Z' | '_'))
        && chars.all(|c| matches!(c, 'A'..='Z' | '0'..='9' | '_'))
        && name.len() <= 128
        && !name.starts_with("RUNIX")
}

/// The key that seals and opens the secrets.
pub struct Vault {
    cipher: Aes256Gcm,
    /// The key itself, to derive others from.
    key: [u8; 32],
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Vault {
    /// From 32 bytes written in hexadecimal (64 digits).
    pub fn from_hex(text: &str) -> Result<Vault, String> {
        let bytes = unhex(text).filter(|b| b.len() == 32).ok_or(
            "the secrets key must be 32 bytes in hexadecimal (64 digits): openssl rand -hex 32",
        )?;
        let raw: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| "the secrets key must be 32 bytes".to_owned())?;
        let key: &Key<Aes256Gcm> = (&raw).into();
        Ok(Vault {
            cipher: Aes256Gcm::new(key),
            key: raw,
        })
    }

    /// The key in `RUNIX_SECRETS_KEY` if set, else the one in `file`, created once
    /// (readable by its owner only).
    pub fn open(file: &Path) -> Result<Vault, String> {
        if let Ok(text) = std::env::var("RUNIX_SECRETS_KEY")
            && !text.is_empty()
        {
            return Vault::from_hex(&text);
        }
        match std::fs::read_to_string(file) {
            Ok(text) => return Vault::from_hex(&text),
            // One that is there is never replaced: what it sealed would be lost.
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", file.display()));
            }
            Err(_) => {}
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let text: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        write_private(file, &text).map_err(|e| format!("{}: {e}", file.display()))?;
        Vault::from_hex(&text)
    }

    /// The key the folders of `repository` are encrypted with on the server (HMAC-SHA256
    /// of the repository under the key of the server), in hexadecimal: another for each
    /// repository, never written down, given to the agents with the jobs that keep them.
    pub fn folders_key(&self, repository: &str) -> Value {
        use hmac::{KeyInit as _, Mac};
        let mut mac =
            hmac::Hmac::<sha2::Sha256>::new_from_slice(&self.key).expect("any key length");
        mac.update(b"runix-folders\n");
        mac.update(repository.as_bytes());
        Value(
            mac.finalize()
                .into_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }

    /// What the ciphertext is bound to: its repository, its name, its environment and
    /// when it expires (a secret moved to another environment, or given more time
    /// behind the server's back, no longer opens).
    fn aad(sealed: &Sealed) -> Vec<u8> {
        let Sealed {
            repository,
            organisation,
            name,
            jobs,
            pipelines,
            environment,
            expires_at,
            approval,
            external,
            ..
        } = sealed;
        let mut aad = format!("runix-secret\n{repository}\n{name}");
        if !jobs.is_empty() {
            aad.push_str(&format!("\njobs {}", jobs.join("\n")));
        }
        if !pipelines.is_empty() {
            aad.push_str(&format!("\npipelines {}", pipelines.join("\n")));
        }
        if let Some(organisation) = organisation {
            aad.push_str(&format!("\norganisation {organisation}"));
        }
        if let Some(environment) = environment {
            aad.push_str(&format!("\nenvironment {environment}"));
        }
        if let Some(at) = expires_at {
            aad.push_str(&format!("\nexpires {at}"));
        }
        if *approval {
            aad.push_str("\napproval");
        }
        if let Some(external) = external {
            aad.push_str(&format!("\nexternal {external}"));
        }
        aad.into_bytes()
    }

    /// Seals a value.
    pub fn seal(
        &self,
        repository: &str,
        name: &str,
        branches: Vec<String>,
        value: &str,
    ) -> Result<Sealed, String> {
        self.seal_for(repository, name, branches, None, value)
    }

    /// Seals a value, for the deployments to `environment` only when there is one.
    pub fn seal_for(
        &self,
        repository: &str,
        name: &str,
        branches: Vec<String>,
        environment: Option<&str>,
        value: &str,
    ) -> Result<Sealed, String> {
        self.seal_until(repository, name, branches, environment, None, value)
    }

    /// Seals a value that is given to no job from `expires_at` on, when there is one.
    pub fn seal_until(
        &self,
        repository: &str,
        name: &str,
        branches: Vec<String>,
        environment: Option<&str>,
        expires_at: Option<u64>,
        value: &str,
    ) -> Result<Sealed, String> {
        self.seal_scoped(
            Scope {
                repository: repository.to_owned(),
                organisation: None,
                branches,
                jobs: Vec::new(),
                pipelines: Vec::new(),
                environment: environment.map(str::to_owned),
                expires_at,
                approval: false,
                external: None,
            },
            name,
            value,
        )
    }

    /// Seals a value for `scope`.
    pub fn seal_scoped(&self, scope: Scope, name: &str, value: &str) -> Result<Sealed, String> {
        let Scope {
            repository,
            organisation,
            branches,
            jobs,
            pipelines,
            environment,
            expires_at,
            approval,
            external,
        } = scope;
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let mut sealed = Sealed {
            repository,
            organisation,
            name: name.to_owned(),
            branches,
            jobs,
            pipelines,
            environment,
            expires_at,
            approval,
            external,
            nonce: nonce.to_vec(),
            ciphertext: Vec::new(),
            updated_at: now(),
        };
        let aad = Vault::aad(&sealed);
        sealed.ciphertext = self
            .cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: value.as_bytes(),
                    aad: &aad,
                },
            )
            .map_err(|_| "encryption failed".to_owned())?;
        Ok(sealed)
    }

    /// Opens a sealed secret; an error if it was altered, moved or sealed with another key.
    pub fn open_secret(&self, sealed: &Sealed) -> Result<Value, String> {
        let nonce: [u8; 12] = sealed
            .nonce
            .as_slice()
            .try_into()
            .map_err(|_| "invalid nonce".to_owned())?;
        let aad = Vault::aad(sealed);
        let clear = self
            .cipher
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &sealed.ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| format!("secret {} cannot be opened with this key", sealed.name))?;
        String::from_utf8(clear)
            .map(Value)
            .map_err(|_| "not text".to_owned())
    }
}

#[cfg(unix)]
fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    f.write_all(text.as_bytes())
}

#[cfg(not(unix))]
fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
    std::fs::write(file, text)
}

/// The secret is given to a pipeline of `repository` for `branch` (or a tag), which
/// deploys to `environment` when it is a deployment. A secret of an environment goes to
/// the deployments to it only, whatever their branch.
pub fn in_scope(
    sealed: &Sealed,
    repository: &str,
    branch: Option<&str>,
    environment: Option<&str>,
) -> bool {
    match &sealed.organisation {
        Some(organisation) => {
            if !runix_auth::organisation_of(repository).eq_ignore_ascii_case(organisation) {
                return false;
            }
        }
        None => {
            if sealed.repository != repository {
                return false;
            }
        }
    }
    if let Some(own) = &sealed.environment {
        return environment == Some(own.as_str());
    }
    if sealed.branches.is_empty() {
        return true;
    }
    let Some(branch) = branch else { return false };
    sealed.branches.iter().any(|pattern| {
        globset::GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .is_ok_and(|g| g.compile_matcher().is_match(branch))
    })
}

/// Where a secret is given: a repository or every repository of an organisation, some
/// of their branches or the deployments to an environment, until a time or not.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub repository: String,
    pub organisation: Option<String>,
    pub branches: Vec<String>,
    pub jobs: Vec<String>,
    pub pipelines: Vec<String>,
    pub environment: Option<String>,
    pub expires_at: Option<u64>,
    pub approval: bool,
    pub external: Option<String>,
}

impl Sealed {
    /// Where it is given: to seal a new value of it there (a rotation).
    pub fn scope(&self) -> Scope {
        Scope {
            repository: self.repository.clone(),
            organisation: self.organisation.clone(),
            branches: self.branches.clone(),
            jobs: self.jobs.clone(),
            pipelines: self.pipelines.clone(),
            environment: self.environment.clone(),
            expires_at: self.expires_at,
            approval: self.approval,
            external: self.external.clone(),
        }
    }
}

/// The secret may go to the job `job` (its id): it names no jobs, or one of them
/// matches.
pub fn for_job(sealed: &Sealed, job: &str) -> bool {
    sealed.jobs.is_empty()
        || sealed.jobs.iter().any(|pattern| {
            globset::Glob::new(pattern).is_ok_and(|g| g.compile_matcher().is_match(job))
        })
}

/// The secret may go to the pipeline named `pipeline`: it names no pipelines, or one
/// of them matches.
pub fn for_pipeline(sealed: &Sealed, pipeline: &str) -> bool {
    sealed.pipelines.is_empty()
        || sealed.pipelines.iter().any(|pattern| {
            globset::Glob::new(pattern).is_ok_and(|g| g.compile_matcher().is_match(pipeline))
        })
}

/// A pattern a secret can name its jobs (or its pipelines) with: a glob on their id.
pub fn valid_job_pattern(pattern: &str) -> bool {
    !pattern.trim().is_empty() && globset::Glob::new(pattern).is_ok()
}

/// The secret is temporary, and its time is up at `now` (seconds since 1970).
pub fn expired(sealed: &Sealed, now: u64) -> bool {
    sealed.expires_at.is_some_and(|at| at <= now)
}

/// The values, and what programs write them as: in Base64 (alone, or after a user name as
/// in `Authorization: Basic …`), in an address (`%2F`), in a JSON string (`\"`), quoted by
/// a shell that says what it runs (`'\''`). To be given to [`mask`]; a value written any
/// other way is not known to be one.
pub fn written(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut all = Vec::new();
    for value in values {
        let mut found = in_base64(&value);
        for line in value.lines().map(str::trim) {
            found.push(in_an_address(line));
            found.push(in_json(line));
            found.push(line.replace('\'', r"'\''"));
        }
        // A form shorter than 8 characters could be anything.
        found.retain(|form| form.len() >= 8 && *form != value);
        all.push(value);
        all.append(&mut found);
    }
    all.sort_unstable();
    all.dedup();
    all
}

/// What is there of the value in the Base64 of any text that holds it: three characters
/// make four digits, so it is one of three, by what is before. The digits it shares with
/// what is around are left out. Those of the value alone may be on several lines.
fn in_base64(value: &str) -> Vec<String> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    let mut found = Vec::new();
    for before in 0..3 {
        let bytes = [&vec![0; before], value.as_bytes()].concat();
        let digits = STANDARD_NO_PAD.encode(&bytes);
        let own = &digits[(before * 8).div_ceil(6)..bytes.len() * 8 / 6];
        found.push(own.to_owned());
        if before == 0 {
            for width in [64, 76] {
                if own.len() > width {
                    let lines = own.as_bytes().chunks(width);
                    found.extend(lines.map(|l| String::from_utf8_lossy(l).into_owned()));
                }
            }
        }
    }
    let in_addresses: Vec<String> = (found.iter())
        .filter(|digits| digits.contains(['+', '/']))
        .map(|digits| digits.replace('+', "-").replace('/', "_"))
        .collect();
    found.extend(in_addresses);
    found
}

fn in_an_address(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte.into());
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn in_json(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('"', r#"\""#)
        .replace('\t', r"\t")
}

/// Values to be replaced by [`MASK`] in many texts, looked for all at once: a long log
/// costs the same whatever they are and however many.
pub struct Masks {
    values: Vec<String>,
    /// None: there is nothing to look for.
    found: Option<aho_corasick::AhoCorasick>,
}

impl Masks {
    /// Each line of a value is looked for by itself. One shorter than 4 characters is not
    /// (it would hide ordinary words, and protect nothing).
    pub fn new(values: Vec<String>) -> Self {
        let lines: Vec<&str> = (values.iter())
            .flat_map(|v| v.lines())
            .map(str::trim)
            .filter(|v| v.chars().count() >= 4)
            .collect();
        let found = (!lines.is_empty()).then(|| {
            // It refuses only what is beyond the memory of the machine: billions of bytes.
            aho_corasick::AhoCorasick::new(lines).expect("the values can be looked for")
        });
        Self { values, found }
    }

    pub fn values(&self) -> &[String] {
        &self.values
    }

    /// The text without the values; two that overlap are masked whole, as one.
    pub fn hide(&self, text: &str) -> String {
        let mut all: Vec<(usize, usize)> = (self.found.iter())
            .flat_map(|found| found.find_overlapping_iter(text))
            .map(|m| (m.start(), m.end()))
            .collect();
        all.sort_unstable();
        let mut out = String::with_capacity(text.len());
        let mut kept = 0;
        let mut all = all.into_iter().peekable();
        while let Some((start, mut end)) = all.next() {
            while let Some((_, further)) = all.next_if(|(start, _)| *start < end) {
                end = end.max(further);
            }
            out.push_str(&text[kept..start]);
            out.push_str(MASK);
            kept = end;
        }
        out.push_str(&text[kept..]);
        out
    }

    pub fn finds(&self, text: &str) -> bool {
        self.found.as_ref().is_some_and(|f| f.is_match(text))
    }

    /// A text cut at some length, less the beginning of a value at its end: cut there, it
    /// would not be found, nor masked.
    pub fn whole<'a>(&self, text: &'a str) -> &'a str {
        let begun = |value: &str| {
            value
                .char_indices()
                .map(|(at, _)| &value[..at])
                .skip(1)
                .filter(|begins| text.ends_with(begins))
                .map(str::len)
                .last()
        };
        let lines = self.values.iter().flat_map(|v| v.lines()).map(str::trim);
        let secret = lines.filter_map(begun).max().unwrap_or(0);
        &text[..text.len() - secret]
    }

    /// A text a report says, which may have been cut (after hundreds of characters).
    pub fn hide_said(&self, text: &str) -> String {
        match text.strip_suffix('…') {
            Some(cut) => self.hide(self.whole(cut)) + "…",
            None if text.chars().count() >= CUT => self.hide(self.whole(text)),
            None => self.hide(text),
        }
    }
}

/// From how many characters on a text could have been cut.
const CUT: usize = 200;

/// The text with every value replaced by [`MASK`] ([`Masks`], for one text).
pub fn mask(text: &str, values: &[String]) -> String {
    Masks::new(values.to_vec()).hide(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_repository_has_its_own_key_of_folders() {
        let vault = Vault::from_hex(&"ab".repeat(32)).unwrap();
        let a = vault.folders_key("https://github.com/acme/app.git");
        let b = vault.folders_key("https://github.com/acme/tool.git");
        assert_eq!(a.0.len(), 64);
        assert!(a.0.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a.0, b.0);
        assert_eq!(a.0, vault.folders_key("https://github.com/acme/app.git").0);
        // Another server, another key.
        let other = Vault::from_hex(&"cd".repeat(32)).unwrap();
        assert_ne!(a.0, other.folders_key("https://github.com/acme/app.git").0);
    }

    fn vault() -> Vault {
        Vault::from_hex(&"2a".repeat(32)).unwrap()
    }

    #[test]
    fn sealed_values_open_only_where_they_were_sealed() {
        let v = vault();
        let sealed = v
            .seal(
                "https://example.org/app.git",
                "DEPLOY_TOKEN",
                vec![],
                "s3cr3t-value",
            )
            .unwrap();
        assert!(!String::from_utf8_lossy(&sealed.ciphertext).contains("s3cr3t"));
        assert_eq!(
            v.open_secret(&sealed).unwrap(),
            Value("s3cr3t-value".into())
        );
        // Two seals of the same value differ (random nonce).
        let again = v
            .seal(
                "https://example.org/app.git",
                "DEPLOY_TOKEN",
                vec![],
                "s3cr3t-value",
            )
            .unwrap();
        assert_ne!(sealed.ciphertext, again.ciphertext);
        // Moved to another secret or repository, altered, or another key: refused.
        let moved = Sealed {
            name: "OTHER".into(),
            ..sealed.clone()
        };
        assert!(v.open_secret(&moved).is_err());
        let elsewhere = Sealed {
            repository: "https://evil.example/x.git".into(),
            ..sealed.clone()
        };
        assert!(v.open_secret(&elsewhere).is_err());
        let mut altered = sealed.clone();
        altered.ciphertext[0] ^= 1;
        assert!(v.open_secret(&altered).is_err());
        assert!(
            Vault::from_hex(&"07".repeat(32))
                .unwrap()
                .open_secret(&sealed)
                .is_err()
        );
        // Never in debug output.
        assert!(!format!("{sealed:?} {:?}", Value("s3cr3t-value".into())).contains("s3cr3t"));
    }

    #[test]
    fn keys_and_names() {
        assert!(Vault::from_hex("short").is_err());
        assert!(Vault::from_hex(&"zz".repeat(32)).is_err());
        assert!(valid_name("DEPLOY_TOKEN") && valid_name("_X1"));
        for bad in ["deploy", "1TOKEN", "A-B", "", "RUNIX_TOKEN", "A B"] {
            assert!(!valid_name(bad), "{bad}");
        }
        let dir = std::env::temp_dir().join(format!("runix-secrets-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("secrets.key");
        // SAFETY of the test: the variable is not set by this process.
        if std::env::var("RUNIX_SECRETS_KEY").is_err() {
            let first = Vault::open(&file).unwrap();
            let sealed = first.seal("r", "N", vec![], "value").unwrap();
            let second = Vault::open(&file).unwrap();
            assert_eq!(second.open_secret(&sealed).unwrap().0, "value");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&file).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scope_follows_the_repository_and_the_branches() {
        let v = vault();
        let all = v.seal("repo", "A", vec![], "x").unwrap();
        assert!(in_scope(&all, "repo", Some("feature/x"), None));
        assert!(in_scope(&all, "repo", None, None));
        assert!(in_scope(&all, "repo", None, Some("production")));
        assert!(!in_scope(&all, "other", Some("main"), None));
        let main = v
            .seal("repo", "A", vec!["main".into(), "release/*".into()], "x")
            .unwrap();
        assert!(in_scope(&main, "repo", Some("main"), None));
        assert!(in_scope(&main, "repo", Some("release/2.0"), None));
        assert!(!in_scope(&main, "repo", Some("feature/x"), None));
        assert!(!in_scope(&main, "repo", None, None));
    }

    #[test]
    fn a_secret_of_an_organisation_goes_to_all_its_repositories() {
        let v = vault();
        let acme = v
            .seal_scoped(
                Scope {
                    organisation: Some("acme".into()),
                    ..Scope::default()
                },
                "A",
                "x",
            )
            .unwrap();
        for repository in [
            "https://github.com/acme/app.git",
            "git@github.com:ACME/site.git",
            "https://gitlab.com/acme/group/tool",
        ] {
            assert!(
                in_scope(&acme, repository, Some("main"), None),
                "{repository}"
            );
        }
        assert!(!in_scope(
            &acme,
            "https://github.com/other/app.git",
            None,
            None
        ));
        assert!(!in_scope(
            &acme,
            "https://github.com/acme-two/app.git",
            None,
            None
        ));
        assert_eq!(v.open_secret(&acme).unwrap().0, "x");
        // Moved to another organisation, or to a repository: it no longer opens.
        let moved = Sealed {
            organisation: Some("other".into()),
            ..acme.clone()
        };
        assert!(v.open_secret(&moved).is_err());
        let narrowed = Sealed {
            organisation: None,
            ..acme
        };
        assert!(v.open_secret(&narrowed).is_err());
    }

    #[test]
    fn a_secret_kept_for_some_jobs() {
        let v = vault();
        let deploy = v
            .seal_scoped(
                Scope {
                    repository: "repo".into(),
                    jobs: vec!["deploy".into(), "release-*".into()],
                    ..Scope::default()
                },
                "A",
                "x",
            )
            .unwrap();
        assert!(for_job(&deploy, "deploy"));
        assert!(for_job(&deploy, "release-linux"));
        assert!(!for_job(&deploy, "build"));
        assert!(!for_job(&deploy, "deploy-preview"));
        assert!(for_job(&v.seal("repo", "A", vec![], "x").unwrap(), "build"));
        assert!(
            valid_job_pattern("test (*)") && !valid_job_pattern(" ") && !valid_job_pattern("a[b")
        );
        // Given to more jobs behind the server's back: it no longer opens.
        let wider = Sealed {
            jobs: Vec::new(),
            ..deploy.clone()
        };
        assert!(v.open_secret(&wider).is_err());
        assert_eq!(v.open_secret(&deploy).unwrap().0, "x");
    }

    #[test]
    fn a_secret_kept_for_some_pipelines() {
        let v = vault();
        let nightly = v
            .seal_scoped(
                Scope {
                    repository: "repo".into(),
                    pipelines: vec!["nightly".into(), "release-*".into()],
                    ..Scope::default()
                },
                "A",
                "x",
            )
            .unwrap();
        assert!(for_pipeline(&nightly, "nightly"));
        assert!(for_pipeline(&nightly, "release-mac"));
        assert!(!for_pipeline(&nightly, "main"));
        assert!(for_pipeline(
            &v.seal("repo", "A", vec![], "x").unwrap(),
            "main"
        ));
        // Given to more pipelines behind the server's back: it no longer opens.
        let wider = Sealed {
            pipelines: Vec::new(),
            ..nightly.clone()
        };
        assert!(v.open_secret(&wider).is_err());
        assert_eq!(v.open_secret(&nightly).unwrap().0, "x");
    }

    #[test]
    fn a_temporary_secret_expires_and_keeps_its_time() {
        let v = vault();
        let brief = v
            .seal_until("repo", "A", vec![], None, Some(1_000), "x")
            .unwrap();
        assert!(!expired(&brief, 999));
        assert!(expired(&brief, 1_000));
        assert!(!expired(
            &v.seal("repo", "A", vec![], "x").unwrap(),
            u64::MAX
        ));
        assert_eq!(v.open_secret(&brief).unwrap().0, "x");
        // Given more time, or none, behind the server's back: it no longer opens.
        for expires_at in [Some(2_000), None] {
            let longer = Sealed {
                expires_at,
                ..brief.clone()
            };
            assert!(v.open_secret(&longer).is_err());
        }
    }

    #[test]
    fn a_secret_of_an_environment_goes_to_its_deployments_only() {
        let v = vault();
        let production = v
            .seal_for("repo", "A", vec![], Some("production"), "x")
            .unwrap();
        assert!(in_scope(&production, "repo", None, Some("production")));
        assert!(!in_scope(&production, "repo", None, Some("staging")));
        assert!(!in_scope(&production, "repo", Some("main"), None));
        assert!(!in_scope(&production, "other", None, Some("production")));
        assert_eq!(v.open_secret(&production).unwrap().0, "x");
        // Moved to another environment, or out of it: it no longer opens.
        let moved = Sealed {
            environment: Some("staging".into()),
            ..production.clone()
        };
        assert!(v.open_secret(&moved).is_err());
        let out = Sealed {
            environment: None,
            ..production
        };
        assert!(v.open_secret(&out).is_err());
    }

    #[test]
    fn a_secret_kept_for_approved_jobs_cannot_lose_it_behind_the_servers_back() {
        let v = vault();
        let approved = v
            .seal_scoped(
                Scope {
                    repository: "repo".into(),
                    approval: true,
                    ..Scope::default()
                },
                "A",
                "x",
            )
            .unwrap();
        assert!(approved.approval);
        assert_eq!(v.open_secret(&approved).unwrap().0, "x");
        // Freed of the approval it needs, it no longer opens.
        let freed = Sealed {
            approval: false,
            ..approved
        };
        assert!(v.open_secret(&freed).is_err());
    }

    #[test]
    fn a_secret_of_an_external_system_keeps_its_place_and_its_scope() {
        let v = vault();
        let kept = v
            .seal_scoped(
                Scope {
                    repository: "repo".into(),
                    jobs: vec!["deploy".into()],
                    external: Some("vault:secret/data/app#password".into()),
                    ..Scope::default()
                },
                "A",
                "first",
            )
            .unwrap();
        // A new value read there, sealed where the old one was.
        let rotated = v.seal_scoped(kept.scope(), "A", "second").unwrap();
        assert_eq!(rotated.jobs, kept.jobs);
        assert_eq!(rotated.external, kept.external);
        assert_eq!(v.open_secret(&rotated).unwrap().0, "second");
        // Pointed elsewhere behind the server's back: it no longer opens.
        let moved = Sealed {
            external: Some("vault:secret/data/other#password".into()),
            ..kept
        };
        assert!(v.open_secret(&moved).is_err());
    }

    #[test]
    fn values_are_masked() {
        let values = vec![
            "s3cr3t-token".to_owned(),
            "abc".to_owned(),
            "line one\nline two".to_owned(),
        ];
        assert_eq!(
            mask("token=s3cr3t-token; again s3cr3t-token", &values),
            "token=***; again ***"
        );
        // Too short to mask.
        assert_eq!(mask("abc", &values), "abc");
        assert_eq!(mask("got line two", &values), "got ***");
        assert_eq!(mask("nothing here", &[]), "nothing here");
        // One cut in its middle, in a text that is.
        let secret = Masks::new(vec!["s3cr3t-token".into()]);
        let long = "x".repeat(CUT - 5) + "s3cr3";
        assert_eq!(secret.hide_said(&long), "x".repeat(CUT - 5));
        assert_eq!(secret.hide_said("with s3cr3…"), "with …");
        assert_eq!(secret.hide_said("two s"), "two s");
        assert!(secret.finds("a s3cr3t-token") && !secret.finds("s3cr3"));
        // Two that overlap, two that follow each other, one within another.
        let values = ["abcdef".to_owned(), "defghi".into(), "bcde".into()];
        assert_eq!(mask("+abcdefghi+", &values), "+***+");
        assert_eq!(mask("abcdefabcdef", &values), "******");
        assert_eq!(mask("\u{e9}bcde\u{e9}", &values), "\u{e9}***\u{e9}");
    }

    #[test]
    fn a_value_is_masked_as_programs_write_it() {
        use base64::Engine;
        use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
        let value = "p/q+r\"s\\t'u?v>w~x";
        let masks = written([value.to_owned()]);
        let hidden = |text: &str, left: &str| assert_eq!(mask(text, &masks), left, "{text}");
        hidden(&format!("it is {value}."), "it is ***.");
        hidden(&format!("{{\"a\":{:?}}}", value), "{\"a\":\"***\"}");
        hidden(
            "https://u:p%2Fq%2Br%22s%5Ct%27u%3Fv%3Ew~x@example.org",
            "https://u:***@example.org",
        );
        hidden(r#"+ login 'p/q+r"s\t'\''u?v>w~x'"#, "+ login '***'");
        // At any place in a longer text, but for a digit or two at its ends.
        for user in ["", "a:", "ab:", "abc:", "a longer name:"] {
            let text = format!("{user}{value}\n");
            for said in [STANDARD.encode(&text), URL_SAFE_NO_PAD.encode(&text)] {
                let left = mask(&said, &masks);
                let around = user.len() * 8 / 6 + 1 + 4 + MASK.len();
                assert!(left.contains(MASK) && left.len() <= around, "{said} {left}");
            }
        }
        // A key, as `base64` writes it, on lines of 76 digits; and of 64.
        let key: String = (0..40).map(|n| format!("line {n} of a key\n")).collect();
        let masks = written([key.clone()]);
        let digits = STANDARD.encode(&key);
        for width in [64, 76] {
            for line in digits.as_bytes().chunks(width) {
                let line = String::from_utf8_lossy(line);
                let left = mask(&line, &masks);
                assert!(left.len() <= MASK.len() + 4, "{line} {left}");
            }
        }
        // What is short is not looked for in other forms: it would be anywhere.
        assert_eq!(written(["abcd".to_owned()]), ["abcd"]);
        assert_eq!(mask("YWJjZA==", &written(["abcd".to_owned()])), "YWJjZA==");
    }
}

/// The key a server signs its releases with (Ed25519). Its seed is kept in a file of its
/// own (created on the first start, readable by its owner only), or comes from
/// `RUNIX_SIGNING_KEY`; the nodes of a cluster share it with their `--data` folder.
pub struct SigningKey(ed25519_dalek::SigningKey);

fn bytes_of<const N: usize>(text: &str) -> Result<[u8; N], String> {
    let text = text.trim();
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{N} bytes in hexadecimal are expected"));
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl SigningKey {
    /// The key of `file`, made on the first start only: a file that is there and cannot be
    /// read is an error. Another key in its place would sign releases that nobody who
    /// keeps the former public key could check.
    pub fn open(file: &Path) -> Result<SigningKey, String> {
        let seed: [u8; 32] = match std::env::var("RUNIX_SIGNING_KEY") {
            Ok(text) if !text.is_empty() => bytes_of(&text)?,
            _ => match std::fs::read_to_string(file) {
                Ok(text) => bytes_of(&text).map_err(|e| format!("{}: {e}", file.display()))?,
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("{}: {e}", file.display()));
                }
                Err(_) => {
                    let mut seed = [0u8; 32];
                    getrandom::fill(&mut seed).map_err(|e| e.to_string())?;
                    if let Some(parent) = file.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    write_private(file, &hex(&seed))
                        .map_err(|e| format!("{}: {e}", file.display()))?;
                    seed
                }
            },
        };
        Ok(SigningKey(ed25519_dalek::SigningKey::from_bytes(&seed)))
    }

    /// The public key, in hexadecimal: what a signature is checked with.
    pub fn public(&self) -> String {
        hex(&self.0.verifying_key().to_bytes())
    }

    /// Another secret, made from this key for this one purpose: the same as long as the
    /// key is, and it says nothing of it.
    pub fn derived(&self, purpose: &str) -> [u8; 32] {
        use hmac::{Hmac, KeyInit, Mac};
        let mut mac =
            Hmac::<sha2::Sha256>::new_from_slice(&self.0.to_bytes()).expect("a key of any length");
        mac.update(b"runix derived key: ");
        mac.update(purpose.as_bytes());
        mac.finalize().into_bytes().into()
    }

    /// The signature of a text, in hexadecimal.
    pub fn sign(&self, text: &str) -> String {
        hex(&self.sign_bytes(text.as_bytes()))
    }

    /// The signature of `bytes`, as it is (64 bytes).
    pub fn sign_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        use ed25519_dalek::Signer;
        self.0.sign(bytes).to_bytes().to_vec()
    }
}

/// Whether `text` is a public key, in hexadecimal.
pub fn public_key(text: &str) -> Result<(), String> {
    ed25519_dalek::VerifyingKey::from_bytes(&bytes_of::<32>(text)?)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Checks the signature (hexadecimal) of a text with a public key (hexadecimal).
pub fn verify(public: &str, text: &str, signature: &str) -> Result<(), String> {
    let key = ed25519_dalek::VerifyingKey::from_bytes(&bytes_of::<32>(public)?)
        .map_err(|e| format!("not a public key: {e}"))?;
    let signature = ed25519_dalek::Signature::from_bytes(&bytes_of::<64>(signature)?);
    key.verify_strict(text.as_bytes(), &signature)
        .map_err(|_| "the signature does not match: another key, or the text changed".to_owned())
}

#[cfg(test)]
mod signing {
    use super::*;

    #[test]
    fn a_signature_checks_only_with_its_key_and_its_text() {
        let dir = std::env::temp_dir().join(format!("runix-signing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = SigningKey::open(&dir.join("signing.key")).unwrap();
        // The same key when the file is read again.
        let again = SigningKey::open(&dir.join("signing.key")).unwrap();
        assert_eq!(key.public(), again.public());
        assert_eq!(key.derived("push"), again.derived("push"));
        assert_ne!(key.derived("push"), key.derived("other"));
        let signature = key.sign("release 1.0.0");
        assert_eq!(signature.len(), 128);
        assert!(verify(&key.public(), "release 1.0.0", &signature).is_ok());
        assert!(verify(&key.public(), "release 1.0.1", &signature).is_err());
        let other = SigningKey::open(&dir.join("other.key")).unwrap();
        assert!(verify(&other.public(), "release 1.0.0", &signature).is_err());
        assert!(verify("zz", "release 1.0.0", &signature).is_err());

        // One that is there and cannot be read (here, a folder), or says nothing, is an
        // error, and stays as it is.
        std::fs::create_dir(dir.join("folder.key")).unwrap();
        let refused = SigningKey::open(&dir.join("folder.key")).err().unwrap();
        assert!(refused.contains("folder.key: "), "{refused}");
        assert!(dir.join("folder.key").is_dir());
        std::fs::write(dir.join("empty.key"), "").unwrap();
        assert!(SigningKey::open(&dir.join("empty.key")).is_err());
        assert_eq!(std::fs::read(dir.join("empty.key")).unwrap(), b"");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
