//! The public keys this server trusts: its own, and those it had before, so that what
//! they signed still holds once the key is changed. A key that was stolen is distrusted:
//! nothing it signed holds any more. They are kept in `signing-keys.pub`, beside
//! `signing.key` and in the backups: a line for each, `HEX` or `HEX distrusted`. The file
//! is read each time a signature is checked: the servers that share the folder agree.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path as Named, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol::{KeyState, KnownKey, TrustKey};

use crate::{Shared, refuse};

/// Where they are kept, in the folder of the server.
pub(crate) const FILE: &str = "signing-keys.pub";

/// What a signature is worth here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Judged {
    Holds,
    /// It is right, with this key that the server does not know.
    Unknown(String),
    Broken(String),
    /// The keys could not be read.
    Unchecked(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    public: String,
    trusted: bool,
}

#[derive(Clone)]
pub(crate) struct Trust {
    file: PathBuf,
    /// The one the server signs with, or why it has none.
    current: Result<String, String>,
    changing: Arc<std::sync::Mutex<()>>,
}

impl Default for Trust {
    fn default() -> Trust {
        Trust {
            file: PathBuf::new(),
            current: Err("this server has no key".into()),
            changing: Arc::default(),
        }
    }
}

/// The key `data` keeps, and those it trusts, its own among them. A server does not sign
/// with a key it was told not to trust.
pub(crate) fn open(data: &Path) -> (Result<runix_secrets::SigningKey, String>, Trust) {
    let mut signing = runix_secrets::SigningKey::open(&data.join("signing.key"));
    let mut trust = Trust {
        file: data.join(FILE),
        current: match &signing {
            Ok(key) => Ok(key.public()),
            Err(e) => Err(e.clone()),
        },
        changing: Arc::default(),
    };
    if let Ok(current) = trust.current.clone() {
        match trust.read() {
            Ok(keys) => match keys.iter().find(|k| k.public == current) {
                Some(k) if !k.trusted => {
                    let why = format!(
                        "the signing key {}… was distrusted on this server: put another one in its place",
                        &current[..16]
                    );
                    tracing::error!("{why}");
                    trust.current = Err(why.clone());
                    signing = Err(why);
                }
                Some(_) => {}
                // Kept from now on, for the day another one takes its place.
                None => {
                    if let Err(e) = trust.set(&current, true) {
                        tracing::warn!("the public key of the server is not kept: {e}");
                    }
                }
            },
            Err(e) => tracing::warn!("the keys this server trusts: {e}"),
        }
    }
    (signing, trust)
}

impl Trust {
    fn read(&self) -> Result<Vec<Key>, String> {
        let text = match std::fs::read_to_string(&self.file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", self.file.display())),
        };
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|line| {
                let mut words = line.split_whitespace();
                let public = words.next().unwrap_or_default().to_lowercase();
                let trusted = match words.next() {
                    None => Some(true),
                    Some("distrusted") => Some(false),
                    Some(_) => None,
                };
                // A line half read could be a key distrusted.
                match (runix_secrets::public_key(&public), trusted) {
                    (Ok(()), Some(trusted)) => Ok(Key { public, trusted }),
                    _ => Err(format!("{}: `{line}` is not a key", self.file.display())),
                }
            })
            .collect()
    }

    /// `public` trusted from now on, or not any more.
    fn set(&self, public: &str, trusted: bool) -> Result<(), String> {
        let _alone = self.changing.lock().unwrap_or_else(|e| e.into_inner());
        let mut keys = self.read()?;
        match keys.iter_mut().find(|k| k.public == public) {
            Some(key) => key.trusted = trusted,
            None => keys.push(Key {
                public: public.to_owned(),
                trusted,
            }),
        }
        let text: String = keys
            .iter()
            .map(|k| {
                format!(
                    "{}{}\n",
                    k.public,
                    if k.trusted { "" } else { " distrusted" }
                )
            })
            .collect();
        // Whole, or not at all.
        let aside = self
            .file
            .with_extension(format!("pub.{}", std::process::id()));
        let written = std::fs::write(&aside, text).and_then(|()| {
            std::fs::File::open(&aside)?.sync_all()?;
            std::fs::rename(&aside, &self.file)
        });
        written.map_err(|e| {
            let _ = std::fs::remove_file(&aside);
            format!("{}: {e}", self.file.display())
        })
    }

    fn known(&self) -> Result<Vec<KnownKey>, String> {
        let mut keys = self.read()?;
        if let Ok(current) = &self.current
            && !keys.iter().any(|k| k.public == *current)
        {
            keys.push(Key {
                public: current.clone(),
                trusted: true,
            });
        }
        Ok(keys
            .into_iter()
            .map(|k| KnownKey {
                state: match k.trusted {
                    false => KeyState::Distrusted,
                    true if self.current.as_ref() == Ok(&k.public) => KeyState::Current,
                    true => KeyState::Former,
                },
                public_key: k.public,
            })
            .collect())
    }

    /// Whether `signature` of `statement` is of a key this server trusts. `signed_by` is
    /// what the signed thing says of its key: a word, which proves nothing.
    pub(crate) fn judge(
        &self,
        statement: &str,
        signature: &str,
        signed_by: Option<&str>,
    ) -> Judged {
        let keys = match self.known() {
            Ok(keys) => keys,
            Err(e) => return Judged::Unchecked(e),
        };
        let of = |key: &str| runix_secrets::verify(key, statement, signature);
        if let Some(key) = keys.iter().find(|k| of(&k.public_key).is_ok()) {
            return match key.state {
                KeyState::Distrusted => Judged::Broken(format!(
                    "signed with the key {}…, which was distrusted on this server",
                    &key.public_key[..16]
                )),
                _ => Judged::Holds,
            };
        }
        match (signed_by, &self.current) {
            (Some(by), _) if of(by).is_ok() => Judged::Unknown(by.to_owned()),
            (_, Err(e)) => Judged::Unchecked(e.clone()),
            _ => Judged::Broken(
                "the signature does not match: another key, or the text changed".into(),
            ),
        }
    }
}

/// `GET /api/v1/signing-keys`: the keys, the current one, the former ones, and those that
/// are not trusted any more.
pub(crate) async fn list(State(server): State<Shared>) -> Response {
    match server.trust.known() {
        Ok(keys) => Json(keys).into_response(),
        Err(e) => refuse(StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    }
}

/// `PUT /api/v1/signing-keys/{key}`: a key of before trusted, or a stolen one no longer.
pub(crate) async fn set(
    State(server): State<Shared>,
    Named(key): Named<String>,
    Json(wanted): Json<TrustKey>,
) -> Response {
    let key = key.trim().to_lowercase();
    if let Err(e) = runix_secrets::public_key(&key) {
        return refuse(StatusCode::BAD_REQUEST, format!("not a public key: {e}")).into_response();
    }
    if !wanted.trusted && server.trust.current.as_ref() == Ok(&key) {
        return refuse(
            StatusCode::CONFLICT,
            "the server signs with this key: put another one in the place of signing.key (or RUNIX_SIGNING_KEY), start the server again, then distrust this one",
        )
        .into_response();
    }
    if let Err(e) = server.trust.set(&key, wanted.trusted) {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, e).into_response();
    }
    let what = if wanted.trusted {
        "trusted"
    } else {
        "distrusted"
    };
    let mut response = list(State(server)).await;
    response
        .extensions_mut()
        .insert(crate::guard::Object(format!("signing key {key} {what}")));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_former_key_signed_holds_until_it_is_distrusted() {
        let dir = std::env::temp_dir().join(format!("runix-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (first, _) = open(&dir);
        let first = first.unwrap();
        let signature = first.sign("release 1");
        // Another key in its place, and the server starts again.
        std::fs::rename(dir.join("signing.key"), dir.join("stolen")).unwrap();
        let (second, trust) = open(&dir);
        let second = second.unwrap();
        assert_ne!(first.public(), second.public());
        let judge = |text: &str, by: Option<&str>| trust.judge(text, &signature, by);
        assert_eq!(judge("release 1", None), Judged::Holds);
        assert!(matches!(
            judge("release 2", Some(&first.public())),
            Judged::Broken(_)
        ));
        let states: Vec<_> = trust.known().unwrap().iter().map(|k| k.state).collect();
        assert_eq!(states, [KeyState::Former, KeyState::Current]);

        trust.set(&first.public(), false).unwrap();
        assert!(
            matches!(judge("release 1", None), Judged::Broken(why) if why.contains("distrusted"))
        );
        // Put back, it signs nothing.
        std::fs::rename(dir.join("signing.key"), dir.join("second")).unwrap();
        std::fs::rename(dir.join("stolen"), dir.join("signing.key")).unwrap();
        let (again, back) = open(&dir);
        assert!(again.err().unwrap().contains("distrusted"));
        assert_eq!(
            back.judge("release 3", &second.sign("release 3"), None),
            Judged::Holds
        );

        // A key nobody told the server of is named, whatever the thing says of it.
        std::fs::remove_file(dir.join(FILE)).unwrap();
        std::fs::rename(dir.join("second"), dir.join("signing.key")).unwrap();
        let (_, alone) = open(&dir);
        assert_eq!(
            alone.judge("release 1", &signature, Some(&first.public())),
            Judged::Unknown(first.public())
        );
        assert!(matches!(
            alone.judge("release 1", &signature, Some(&second.public())),
            Judged::Broken(_)
        ));
        alone.set(&first.public(), true).unwrap();
        assert_eq!(alone.judge("release 1", &signature, None), Judged::Holds);

        // A line that cannot be read could be a key distrusted: nothing is said to hold.
        std::fs::write(dir.join(FILE), format!("{} distr\n", first.public())).unwrap();
        assert!(matches!(
            alone.judge("release 1", &signature, None),
            Judged::Unchecked(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
