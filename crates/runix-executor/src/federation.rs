//! Pipeline federation: a step of a job runs a pipeline on another RUNIX, its peer,
//! and takes its result.
//!
//! The peers are declared where the job runs from (`runix server --peers peers.yml`,
//! `runix pipeline run --peers peers.yml`), with the permissions given on both sides:
//!
//! ```yaml
//! peers:
//!   - name: eu
//!     url: https://ci-eu.example.org
//!     token_env: RUNIX_PEER_EU_TOKEN        # a token of the peer: its role there
//!     repositories: ["https://git.example.org/acme/*"]   # whose jobs may use it
//! ```
//!
//! A job is given the access to a peer only when it names it in a `federate` step and
//! its repository is one the peer is declared for; the peer decides, by the role of the
//! token, what it lets it do. The step submits the workflow file of the project to the
//! peer, at the same repository and commit, waits for the pipeline, tells its jobs as
//! they end, and passes when it passes. The artifacts it names are then brought into the
//! workspace of the job, each in a folder of its name, every file checked against its
//! SHA-256.

use crate::inside;
use std::fmt;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A peer declared to the server: where it is, its token, and the repositories whose
/// jobs may use it.
#[derive(Clone, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    pub url: String,
    pub token: String,
    /// Patterns of repositories (`*` for any part).
    pub repositories: Vec<String>,
}

impl fmt::Debug for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Peer")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("repositories", &self.repositories)
            .finish_non_exhaustive()
    }
}

impl Peer {
    /// Whether a job of this repository may use the peer.
    pub fn allows(&self, repository: &str) -> bool {
        self.repositories.iter().any(|pattern| {
            globset::Glob::new(pattern).is_ok_and(|g| g.compile_matcher().is_match(repository))
        })
    }
}

/// What a job is given of a peer: where it is, and its token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAccess {
    pub name: String,
    pub url: String,
    pub token: String,
}

impl fmt::Debug for PeerAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerAccess")
            .field("name", &self.name)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    url: String,
    token_env: String,
    #[serde(default)]
    repositories: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    peers: Vec<Entry>,
}

/// The variables a file of peers reads their tokens from.
pub fn variables(text: &str) -> Result<Vec<String>, String> {
    let file: File = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    Ok(file.peers.into_iter().map(|p| p.token_env).collect())
}

/// The peers of a file, their tokens read with `env`, checked.
pub fn peers(text: &str, env: impl Fn(&str) -> Option<String>) -> Result<Vec<Peer>, String> {
    let file: File = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    let mut out: Vec<Peer> = Vec::new();
    for (n, entry) in file.peers.into_iter().enumerate() {
        let at = format!("peer {}", n + 1);
        let name = &entry.name;
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(format!(
                "{at}: `{name}` is not a name of a peer (lowercase letters, digits and `-`)"
            ));
        }
        if out.iter().any(|p| p.name == *name) {
            return Err(format!("{at}: `{name}` is declared twice"));
        }
        if !entry.url.starts_with("http://") && !entry.url.starts_with("https://") {
            return Err(format!("{at} ({name}): url must be http:// or https://"));
        }
        if entry.repositories.is_empty() {
            return Err(format!(
                "{at} ({name}): repositories: the repositories whose jobs may use it are needed (`*` for all)"
            ));
        }
        for pattern in &entry.repositories {
            globset::Glob::new(pattern)
                .map_err(|e| format!("{at} ({name}): repository `{pattern}`: {e}"))?;
        }
        let token = env(&entry.token_env)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("{at} ({name}): {} is not set", entry.token_env))?;
        out.push(Peer {
            name: entry.name,
            url: entry.url.trim_end_matches('/').to_owned(),
            token,
            repositories: entry.repositories,
        });
    }
    Ok(out)
}

/// The peers a job names in its `federate` steps that its repository may use.
pub fn access(
    peers: &[Peer],
    repository: &str,
    job: &runix_workflow::PlannedJob,
) -> Vec<PeerAccess> {
    let mut given: Vec<PeerAccess> = Vec::new();
    for action in &job.actions {
        let runix_workflow::Action::Federate { peer, .. } = action else {
            continue;
        };
        if given.iter().any(|g| g.name == *peer) {
            continue;
        }
        if let Some(p) = peers
            .iter()
            .find(|p| p.name == *peer && p.allows(repository))
        {
            given.push(PeerAccess {
                name: p.name.clone(),
                url: p.url.clone(),
                token: p.token.clone(),
            });
        }
    }
    given
}

/// How a federated pipeline ended.
pub(crate) enum Ended {
    Passed,
    Failed(String),
    TimedOut,
    Cancelled,
}

/// What the step asks of the peer.
pub(crate) struct Request<'a> {
    pub peer: &'a PeerAccess,
    pub workflow: String,
    pub repository: &'a str,
    pub revision: &'a str,
    pub branch: Option<&'a str>,
    pub event: Option<&'a str>,
    /// The artifacts of its pipeline to bring back.
    pub artifacts: &'a [String],
    /// The workspace of the job, where they come.
    pub workdir: &'a Path,
}

/// How a job of the peer ended, in words: `passed`, `failed`…
fn status_word(detail: &Value) -> String {
    match detail {
        Value::String(s) => s.to_lowercase(),
        Value::Object(o) => o
            .keys()
            .next()
            .map(|k| match k.as_str() {
                "TimedOut" => "timed out".to_owned(),
                "WaitingApproval" => "waiting for an approval".to_owned(),
                other => other.to_lowercase(),
            })
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Submits the pipeline to the peer, and waits for it, telling its jobs as they end.
pub(crate) fn run(
    request: &Request,
    say: &dyn Fn(&str),
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
) -> Ended {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    let peer = request.peer;
    let auth = format!("Bearer {}", peer.token);
    let submitted = agent
        .post(format!("{}/api/v1/pipelines", peer.url))
        .header("Authorization", &auth)
        .send_json(json!({
            "workflow": request.workflow,
            "source": { "repository": request.repository, "revision": request.revision },
            "branch": request.branch,
            "tag": null,
            "event": request.event,
            "approve": [],
        }));
    let mut response = match submitted {
        Ok(r) => r,
        Err(e) => return Ended::Failed(format!("{} does not answer: {e}", peer.name)),
    };
    let status = response.status();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    if !status.is_success() {
        return Ended::Failed(format!(
            "{} refused the pipeline ({status}): {}",
            peer.name,
            text.trim()
        ));
    }
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let Some(id) = body["pipeline"].as_u64() else {
        return Ended::Failed(format!("{} gave no pipeline: {body}", peer.name));
    };
    say(&format!(
        "pipeline #{id} of {} ({}/pipelines/{id}) · {} jobs",
        peer.name,
        peer.url,
        body["jobs"].as_u64().unwrap_or(0)
    ));
    let mut told: Vec<String> = Vec::new();
    loop {
        if cancelled() {
            let _ = agent
                .post(format!("{}/api/v1/pipelines/{id}/cancel", peer.url))
                .header("Authorization", &auth)
                .send_empty();
            return Ended::Cancelled;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            let _ = agent
                .post(format!("{}/api/v1/pipelines/{id}/cancel", peer.url))
                .header("Authorization", &auth)
                .send_empty();
            return Ended::TimedOut;
        }
        let view: Option<Value> = agent
            .get(format!("{}/api/v1/pipelines/{id}", peer.url))
            .header("Authorization", &auth)
            .call()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|mut r| r.body_mut().read_json().ok());
        if let Some(view) = view {
            for job in view["jobs"].as_array().into_iter().flatten() {
                let name = job["id"].as_str().unwrap_or_default().to_owned();
                if job["state"]["state"] == "done" && !told.contains(&name) {
                    let on = job["agent"]
                        .as_str()
                        .map(|a| format!(" on {a}"))
                        .unwrap_or_default();
                    say(&format!(
                        "{} #{id}: {name} {}{on}",
                        peer.name,
                        status_word(&job["state"]["detail"])
                    ));
                    told.push(name);
                }
            }
            match view["outcome"].as_str() {
                Some("Passed") => {
                    return match fetch(&agent, request, id, &view, say) {
                        Ok(()) => Ended::Passed,
                        Err(why) => Ended::Failed(why),
                    };
                }
                Some(other @ ("Failed" | "Cancelled" | "Waiting" | "Hybrid")) => {
                    return Ended::Failed(format!(
                        "pipeline #{id} of {} {}",
                        peer.name,
                        match other {
                            "Failed" => "failed",
                            "Cancelled" => "was cancelled",
                            "Waiting" => "waits for an approval",
                            _ => "is only simulated in part",
                        }
                    ));
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// `text` in a path of a URL: what is not a letter, a digit or `-._~` percent-encoded.
fn segment(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Brings the artifacts the step names from pipeline `id` of the peer into the workspace:
/// each in a folder of its name, every file checked against its SHA-256.
fn fetch(
    agent: &ureq::Agent,
    request: &Request,
    id: u64,
    view: &Value,
    say: &dyn Fn(&str),
) -> Result<(), String> {
    let peer = request.peer;
    let auth = format!("Bearer {}", peer.token);
    for name in request.artifacts {
        // Each with its job: its name, and where it is in the pipeline.
        let held: Vec<((&str, usize), &Value)> = view["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .flat_map(|(index, job)| {
                let job_id = job["id"].as_str().unwrap_or_default();
                job["artifacts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|a| a["name"].as_str() == Some(name.as_str()))
                    .map(move |a| ((job_id, index), a))
            })
            .collect();
        let ((job, index), artifact) = match held.as_slice() {
            [one] => *one,
            [] => {
                return Err(format!(
                    "pipeline #{id} of {} kept no artifact `{name}`",
                    peer.name
                ));
            }
            several => {
                let jobs: Vec<&str> = several.iter().map(|((j, _), _)| *j).collect();
                return Err(format!(
                    "pipeline #{id} of {}: several jobs kept an artifact `{name}` ({})",
                    peer.name,
                    jobs.join(", ")
                ));
            }
        };
        // Through no link a step made there: it is written as the user of the agent.
        let folder =
            inside::folder(request.workdir, Path::new(name)).map_err(|e| format!("{name}: {e}"))?;
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir(&folder).map_err(|e| format!("{name}: {e}"))?;
        let mut bytes = 0u64;
        let files = artifact["files"].as_array().cloned().unwrap_or_default();
        for file in &files {
            let path = file["path"].as_str().unwrap_or_default();
            let relative = Path::new(path);
            if path.is_empty()
                || relative.is_absolute()
                || relative
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return Err(format!(
                    "{}: `{path}` of `{name}` is not a path inside it",
                    peer.name
                ));
            }
            let expected = file["sha256"].as_str().unwrap_or_default();
            let url = format!(
                "{}/api/v1/pipelines/{id}/jobs/{index}/artifacts/{}/{}",
                peer.url,
                segment(name),
                path.split('/').map(segment).collect::<Vec<_>>().join("/")
            );
            let mut response = agent
                .get(&url)
                .header("Authorization", &auth)
                .call()
                .map_err(|e| format!("{} does not answer: {e}", peer.name))?;
            if !response.status().is_success() {
                return Err(format!(
                    "{}: {path} of `{name}`: {}",
                    peer.name,
                    response.status()
                ));
            }
            let target =
                inside::place(&folder, relative).map_err(|e| format!("{name}/{path}: {e}"))?;
            let mut out =
                std::fs::File::create_new(&target).map_err(|e| format!("{name}/{path}: {e}"))?;
            let mut reader = response.body_mut().as_reader();
            let mut hasher = Sha256::new();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = reader
                    .read(&mut buffer)
                    .map_err(|e| format!("{name}/{path}: {e}"))?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
                out.write_all(&buffer[..read])
                    .map_err(|e| format!("{name}/{path}: {e}"))?;
                bytes += read as u64;
            }
            let got: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if got != expected {
                drop(out);
                let _ = std::fs::remove_file(&target);
                return Err(format!(
                    "{}: {path} of `{name}` is not what it kept (SHA-256 {got}, not {expected})",
                    peer.name
                ));
            }
        }
        say(&format!(
            "artifact {name} of {} (job {job}): {} file{}, {bytes} bytes, in {name}/",
            peer.name,
            files.len(),
            if files.len() == 1 { "" } else { "s" }
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "peers:\n  - name: eu\n    url: https://ci-eu.example.org/\n    token_env: EU_TOKEN\n    repositories: [\"https://git.example.org/acme/*\"]\n";

    #[test]
    fn peers_are_read_with_their_tokens_and_checked() {
        let env = |name: &str| (name == "EU_TOKEN").then(|| "eu-token-0123456789".to_owned());
        let peers = peers(FILE, env).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].url, "https://ci-eu.example.org");
        assert_eq!(peers[0].token, "eu-token-0123456789");
        assert!(peers[0].allows("https://git.example.org/acme/app.git"));
        assert!(!peers[0].allows("https://git.example.org/other/app.git"));
        assert!(!format!("{:?}", peers[0]).contains("eu-token"));

        assert_eq!(variables(FILE).unwrap(), ["EU_TOKEN"]);
        let e = super::peers(FILE, |_| None).unwrap_err();
        assert!(e.contains("peer 1 (eu): EU_TOKEN is not set"), "{e}");
        let e = super::peers(&FILE.replace("name: eu", "name: EU"), env).unwrap_err();
        assert!(e.contains("is not a name of a peer"), "{e}");
        let e = super::peers(&FILE.replace("https://ci-eu", "ftp://ci-eu"), env).unwrap_err();
        assert!(e.contains("url must be http"), "{e}");
        let e = super::peers(
            &FILE.replace(
                "    repositories: [\"https://git.example.org/acme/*\"]\n",
                "",
            ),
            env,
        )
        .unwrap_err();
        assert!(e.contains("repositories: the repositories"), "{e}");
        let twice = format!("{FILE}{}", FILE.replace("peers:\n", ""));
        assert!(
            super::peers(&twice, env)
                .unwrap_err()
                .contains("declared twice")
        );
    }

    #[test]
    fn a_job_is_given_only_the_peers_it_names_and_may_use() {
        let env = |_: &str| Some("eu-token-0123456789".to_owned());
        let mut all = peers(FILE, env).unwrap();
        all.push(Peer {
            name: "us".into(),
            url: "https://ci-us.example.org".into(),
            token: "us-token".into(),
            repositories: vec!["*".into()],
        });
        let plan = runix_workflow::plan(
            &runix_workflow::parse(
                "jobs:\n  a:\n    runner: linux\n    steps:\n      - federate: { peer: eu }\n      - federate: { peer: eu, workflow: ci/b.yml }\n      - federate: { peer: asia }\n",
            )
            .unwrap(),
            &runix_workflow::Context::default(),
        );
        let given = access(&all, "https://git.example.org/acme/app.git", &plan.jobs[0]);
        assert_eq!(given.len(), 1);
        assert_eq!(given[0].name, "eu");
        assert!(access(&all, "https://elsewhere.org/app.git", &plan.jobs[0]).is_empty());
    }
}
