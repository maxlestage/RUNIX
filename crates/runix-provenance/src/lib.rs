//! Where a file comes from, in the formats other tools read: an in-toto statement
//! (<https://in-toto.io/Statement/v1>) with the SLSA provenance v1 as its predicate,
//! signed in a DSSE envelope with an Ed25519 key, alone or in a Sigstore bundle v0.3.
//!
//! The server makes one when a pipeline passes; `runix verify` checks one, with the public
//! key and the files, without a server or a network; so does cosign. (The SLSA verifier
//! only knows what GitHub and Google Cloud Build sign without a key.)
//!
//! A statement says what the server saw, never more: `origin` tells whether the workflow
//! is that of the commit, what a caller only declared is apart from what was verified, and
//! what the agents report by themselves is named as such.

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Digest;

/// The type of an in-toto statement.
pub const STATEMENT: &str = "https://in-toto.io/Statement/v1";
/// The type of the SLSA provenance.
pub const PREDICATE: &str = "https://slsa.dev/provenance/v1";
/// What a DSSE envelope holds.
pub const PAYLOAD: &str = "application/vnd.in-toto+json";
/// The type of a Sigstore bundle.
pub const BUNDLE: &str = "application/vnd.dev.sigstore.bundle.v0.3+json";
/// How a RUNIX server builds: what `externalParameters` and `internalParameters` mean.
pub const BUILD_TYPE: &str =
    "https://github.com/maxlestage/RUNIX/blob/master/docs/provenance.md#v1";
/// What ends the identity of the builder when it could not verify the workflow.
pub const UNVERIFIED: &str = "/unverified";

/// Where the text of the workflow comes from, as far as the server could see.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// It is that of the commit, and a branch or a tag of the repository leads there.
    Commit,
    /// It is that of the commit, but no branch or tag points to that commit: anybody who
    /// opens a pull request can place such a commit in a repository.
    Unreferenced,
    /// Another text than that of the commit: whoever submitted it wrote it.
    Caller,
    /// The repository could not be read.
    Unresolved,
}

impl Origin {
    pub const ALL: [Origin; 4] = [
        Origin::Commit,
        Origin::Unreferenced,
        Origin::Caller,
        Origin::Unresolved,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Origin::Commit => "commit",
            Origin::Unreferenced => "unreferenced",
            Origin::Caller => "caller",
            Origin::Unresolved => "unresolved",
        }
    }

    pub fn named(name: &str) -> Option<Origin> {
        Origin::ALL.into_iter().find(|o| o.name() == name)
    }

    /// What it means, in a few words.
    pub fn says(self) -> &'static str {
        match self {
            Origin::Commit => "the workflow is that of the commit",
            Origin::Unreferenced => "no branch or tag of the repository points to the commit",
            Origin::Caller => "the workflow is not that of the commit: who submitted it wrote it",
            Origin::Unresolved => "the server could not read the repository",
        }
    }
}

/// A file a statement speaks of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subject {
    pub name: String,
    pub digest: Digests,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digests {
    pub sha256: String,
}

/// An in-toto statement whose predicate is a SLSA provenance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Statement {
    #[serde(rename = "_type")]
    pub kind: String,
    pub subject: Vec<Subject>,
    #[serde(rename = "predicateType")]
    pub predicate_type: String,
    pub predicate: Predicate,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Predicate {
    pub build_definition: BuildDefinition,
    pub run_details: RunDetails,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildDefinition {
    pub build_type: String,
    pub external_parameters: External,
    pub internal_parameters: Internal,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_dependencies: Vec<Dependency>,
}

/// What was asked of the builder, from outside: what a verifier compares.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct External {
    pub source: BuildSource,
    pub workflow: BuildWorkflow,
    pub event: String,
    /// The manual jobs a person approved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved: Vec<String>,
    /// The parameters of the workflow, and their values.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub parameters: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildSource {
    pub repository: String,
    /// `refs/tags/v1.2.0`, `refs/heads/main`: only what the repository, or the signed
    /// message of its forge, confirmed.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildWorkflow {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub origin: Origin,
}

/// What the builder says of its own work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Internal {
    pub jobs: Vec<BuildJob>,
    /// What the caller said and nobody verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<Declared>,
    /// The pipeline this one ran again, with the toolchains it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_of: Option<u64>,
    /// The fields the agents report by themselves: the server cannot check them.
    pub reported_by_agent: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildJob {
    pub id: String,
    pub result: String,
    /// The tools it used, and their versions.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub tools: Map<String, Value>,
    /// Files of another RUNIX entered its workspace (a `federate` step): which of its
    /// files come from there cannot be known.
    #[serde(default, skip_serializing_if = "is_false")]
    pub federated: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declared {
    /// The revision asked for, when the server could not find its commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dependency {
    pub uri: String,
    pub digest: Resolved,
}

/// One of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolved {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunDetails {
    pub builder: Builder,
    pub metadata: Metadata,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Builder {
    pub id: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub version: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    pub invocation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_on: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_on: Option<String>,
}

impl Statement {
    /// The statement of `subject`, by the build `predicate`.
    pub fn new(subject: Vec<Subject>, predicate: Predicate) -> Statement {
        Statement {
            kind: STATEMENT.to_owned(),
            subject,
            predicate_type: PREDICATE.to_owned(),
            predicate,
        }
    }

    pub fn origin(&self) -> Origin {
        self.external().workflow.origin
    }

    pub fn builder(&self) -> &str {
        &self.predicate.run_details.builder.id
    }

    fn external(&self) -> &External {
        &self.predicate.build_definition.external_parameters
    }

    /// The commit the source was at, if the server found it.
    pub fn commit(&self) -> Option<&str> {
        self.predicate
            .build_definition
            .resolved_dependencies
            .iter()
            .find_map(|d| d.digest.git_commit.as_deref())
    }

    pub fn repository(&self) -> &str {
        &self.external().source.repository
    }

    /// The branch or the tag that was verified, whole (`refs/tags/v1.2.0`).
    pub fn reference(&self) -> Option<&str> {
        self.external().source.reference.as_deref()
    }
}

/// A DSSE envelope: a payload and its signatures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope {
    /// In base64.
    pub payload: String,
    pub payload_type: String,
    pub signatures: Vec<Signature>,
}

/// Without a `keyid`: the name of a key is not signed, so it proves nothing, and cosign
/// refuses an envelope that has one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    /// In base64.
    pub sig: String,
}

/// An envelope and the public key, in hexadecimal, its signature checks with: as the
/// server keeps one. Whoever checks it brings their own key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    pub key: String,
    pub envelope: Envelope,
}

impl Signed {
    /// As a DSSE envelope, on one line.
    pub fn line(&self) -> String {
        serde_json::to_string(&self.envelope).unwrap_or_default() + "\n"
    }

    /// As a Sigstore bundle.
    pub fn bundle(&self) -> Result<String, String> {
        let key = hex(&self.key).ok_or("the key that signed it is not known")?;
        Ok(self.envelope.bundle(&key).to_string())
    }

    /// Its statement, as it is: whoever keeps it checked it, or checks it.
    pub fn statement(&self) -> Option<Statement> {
        let payload = BASE64_STANDARD.decode(&self.envelope.payload).ok()?;
        serde_json::from_slice(&payload).ok()
    }
}

/// What is signed of a payload: its type and itself, each with its length (the
/// pre-authentication encoding of DSSE v1).
pub fn encoded(kind: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = format!("DSSEv1 {} {kind} {} ", kind.len(), payload.len()).into_bytes();
    out.extend_from_slice(payload);
    out
}

impl Envelope {
    /// The statement, signed by `sign` (Ed25519, 64 bytes).
    pub fn of(statement: &Statement, sign: impl Fn(&[u8]) -> Vec<u8>) -> Envelope {
        let payload = serde_json::to_vec(statement).unwrap_or_default();
        Envelope {
            signatures: vec![Signature {
                sig: BASE64_STANDARD.encode(sign(&encoded(PAYLOAD, &payload))),
            }],
            payload: BASE64_STANDARD.encode(&payload),
            payload_type: PAYLOAD.to_owned(),
        }
    }

    /// The envelope of a file: itself, on one line or not, or the one a Sigstore bundle
    /// holds.
    pub fn read(text: &str) -> Result<Envelope, String> {
        let value: Value = serde_json::from_str(text.trim())
            .map_err(|e| format!("not a provenance (one JSON document is expected): {e}"))?;
        let envelope = value.get("dsseEnvelope").unwrap_or(&value);
        serde_json::from_value(envelope.clone())
            .map_err(|e| format!("not a provenance (a DSSE envelope or a Sigstore bundle): {e}"))
    }

    /// Its statement, once one of its signatures holds with one of `keys`; and that key.
    pub fn open(&self, keys: &[[u8; 32]]) -> Result<(Statement, [u8; 32]), String> {
        if self.payload_type != PAYLOAD {
            return Err(format!("it holds {}, not a provenance", self.payload_type));
        }
        let payload = BASE64_STANDARD
            .decode(&self.payload)
            .map_err(|e| format!("its payload is not base64: {e}"))?;
        let signed = encoded(&self.payload_type, &payload);
        let key = keys
            .iter()
            .find(|key| {
                let Ok(public) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
                    return false;
                };
                self.signatures.iter().any(|s| {
                    BASE64_STANDARD
                        .decode(&s.sig)
                        .ok()
                        .and_then(|b| <[u8; 64]>::try_from(b).ok())
                        .is_some_and(|b| {
                            let signature = ed25519_dalek::Signature::from_bytes(&b);
                            public.verify_strict(&signed, &signature).is_ok()
                        })
                })
            })
            .ok_or("its signature does not hold: another key, or it was changed")?;
        // Nothing of the payload is read before its signature holds.
        let statement: Statement = serde_json::from_slice(&payload)
            .map_err(|e| format!("its statement is not one of RUNIX: {e}"))?;
        if statement.kind != STATEMENT || statement.predicate_type != PREDICATE {
            return Err(format!(
                "it is a {} ({}), not a SLSA provenance v1",
                statement.kind, statement.predicate_type
            ));
        }
        Ok((statement, *key))
    }

    /// The Sigstore bundle of this envelope, for the key `public`.
    pub fn bundle(&self, public: &[u8; 32]) -> Value {
        serde_json::json!({
            "mediaType": BUNDLE,
            "verificationMaterial": {
                "publicKey": { "hint": BASE64_STANDARD.encode(sha2::Sha256::digest(der(public))) },
            },
            "dsseEnvelope": self,
        })
    }
}

/// What comes before the 32 bytes of an Ed25519 public key in its DER form (RFC 8410).
const DER: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn der(public: &[u8; 32]) -> Vec<u8> {
    [&DER[..], public].concat()
}

/// The public key as a PEM file, as openssl and cosign read it.
pub fn pem(public: &[u8; 32]) -> String {
    format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        BASE64_STANDARD.encode(der(public))
    )
}

/// The public keys of a text: PEM blocks, or 64 hexadecimal digits a line (as `runix
/// release key` prints one).
pub fn keys(text: &str) -> Result<Vec<[u8; 32]>, String> {
    let mut found = Vec::new();
    let mut block: Option<String> = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match (&mut block, line) {
            (_, "-----BEGIN PUBLIC KEY-----") => block = Some(String::new()),
            (Some(inside), "-----END PUBLIC KEY-----") => {
                let bytes = BASE64_STANDARD
                    .decode(inside.as_bytes())
                    .map_err(|e| format!("not a public key: {e}"))?;
                let key = bytes
                    .strip_prefix(&DER[..])
                    .and_then(|k| <[u8; 32]>::try_from(k).ok())
                    .ok_or("not an Ed25519 public key: RUNIX signs with Ed25519")?;
                found.push(key);
                block = None;
            }
            (Some(inside), more) => inside.push_str(more),
            (None, _) if line.starts_with("-----BEGIN") && line.contains("PRIVATE") => {
                return Err("this is a private key: give the public one".into());
            }
            (None, line) => found.push(hex(line).ok_or(
                "not a public key: a PEM block, or its 64 hexadecimal digits, is expected",
            )?),
        }
    }
    if block.is_some() {
        return Err("the public key is cut: no END line".into());
    }
    if found.is_empty() {
        return Err("no public key there".into());
    }
    Ok(found)
}

fn hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// What the one who checks expects of the files.
#[derive(Clone, Debug, Default)]
pub struct Expected {
    /// The repository they were built from.
    pub source: String,
    pub tag: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    /// The identity of the server that built them.
    pub builder: Option<String>,
    /// The origins of the workflow accepted besides `commit`.
    pub origins: Vec<Origin>,
}

/// A file to check: how it is named here, and its SHA-256 in hexadecimal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Given {
    pub name: String,
    pub sha256: String,
}

/// A repository as it is compared: without what changes nothing (`.git`, a slash at the
/// end, the case of the host, who asks).
fn same_place(address: &str) -> String {
    let address = address.trim().trim_end_matches('/');
    let address = address.strip_suffix(".git").unwrap_or(address);
    match address.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
            format!(
                "{}://{}/{path}",
                scheme.to_ascii_lowercase(),
                host.to_ascii_lowercase()
            )
        }
        None => address.to_owned(),
    }
}

/// Checks `files` against a statement whose signature holds. Every reason not to accept
/// them, all at once; or, for each file, the name the statement gives it.
pub fn check(
    statement: &Statement,
    files: &[Given],
    expected: &Expected,
) -> Result<Vec<String>, Vec<String>> {
    let mut wrong = Vec::new();
    let mut names = Vec::new();
    for file in files {
        match statement
            .subject
            .iter()
            .find(|s| s.digest.sha256.eq_ignore_ascii_case(&file.sha256))
        {
            Some(subject) => names.push(subject.name.clone()),
            None => wrong.push(format!(
                "{}: not a file this provenance speaks of (SHA-256 {})",
                file.name, file.sha256
            )),
        }
    }
    if files.is_empty() {
        wrong.push("no file to check".into());
    }
    let external = statement.external();
    if same_place(&external.source.repository) != same_place(&expected.source) {
        wrong.push(format!(
            "built from {}, not from {}",
            external.source.repository, expected.source
        ));
    }
    let reference = external.source.reference.as_deref();
    for (wanted, kind, whole) in [
        (&expected.tag, "tag", "refs/tags/"),
        (&expected.branch, "branch", "refs/heads/"),
    ] {
        if let Some(wanted) = wanted
            && reference.and_then(|r| r.strip_prefix(whole)) != Some(wanted)
        {
            wrong.push(match reference {
                Some(is) => format!("built for {is}, not for the {kind} {wanted}"),
                None => format!("no {kind} was verified for it: {wanted} cannot be told"),
            });
        }
    }
    if let Some(wanted) = &expected.commit {
        let is = statement.commit();
        if wanted.len() < 7 || !is.is_some_and(|c| c.starts_with(&wanted.to_ascii_lowercase())) {
            wrong.push(format!(
                "built at commit {}, not {wanted}",
                is.unwrap_or("(unknown)")
            ));
        }
    }
    if let Some(wanted) = &expected.builder
        && wanted != statement.builder()
    {
        wrong.push(format!("built by {}, not by {wanted}", statement.builder()));
    }
    let origin = external.workflow.origin;
    if origin != Origin::Commit && !expected.origins.contains(&origin) {
        wrong.push(format!(
            "origin `{}`: {} (--allow-origin {} accepts it)",
            origin.name(),
            origin.says(),
            origin.name()
        ));
    }
    if wrong.is_empty() {
        Ok(names)
    } else {
        Err(wrong)
    }
}
