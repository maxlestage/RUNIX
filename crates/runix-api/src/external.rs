//! The secrets kept in an external system of secrets: a HashiCorp Vault (or a server of
//! the same API, like OpenBao), named to the server by `VAULT_ADDR` and `VAULT_TOKEN`.
//! A secret set `from` it is read there when it is set, sealed like any other, and
//! read again every few seconds: a value changed (rotated) in Vault reaches the next
//! jobs without anyone touching RUNIX.
//!
//! A dynamic secret (`vault-dynamic:PATH`) is not kept at all: Vault issues a new
//! value for each job that asks for it (a user of a database, made for it by the
//! database engine), under a lease the server revokes when the job ends. A lease the
//! server could not revoke (it stopped meanwhile) ends at its time in Vault.

use std::time::Duration;

/// What Vault issued for a dynamic secret: the lease, if any, and the values by name.
pub(crate) type Issued = (Option<String>, Vec<(String, String)>);

/// The Vault the server reads secrets from.
#[derive(Clone)]
pub(crate) struct Vault {
    address: String,
    token: String,
}

impl Vault {
    /// The Vault of `VAULT_ADDR` and `VAULT_TOKEN`, when both are set.
    pub(crate) fn from_env() -> Option<Vault> {
        let address = std::env::var("VAULT_ADDR").ok()?;
        let token = std::env::var("VAULT_TOKEN").ok()?;
        let address = address.trim().trim_end_matches('/').to_owned();
        (!address.is_empty() && !token.trim().is_empty()).then(|| Vault {
            address,
            token: token.trim().to_owned(),
        })
    }

    /// The value at `reference` (`vault:PATH#FIELD`): the field of the secret read at
    /// `/v1/PATH`, from a KV version 2 engine (`secret/data/app`) or version 1.
    pub(crate) fn read(&self, reference: &str) -> Result<String, String> {
        let (path, field) =
            parse(reference).ok_or_else(|| format!("`{reference}` is not vault:PATH#FIELD"))?;
        let mut response = agent()
            .get(format!("{}/v1/{path}", self.address))
            .header("X-Vault-Token", &self.token)
            .call()
            .map_err(|e| format!("vault: {e}"))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(format!("vault: {path}: answered {status}"));
        }
        let body: serde_json::Value = response
            .body_mut()
            .read_json()
            .map_err(|e| format!("vault: {path}: {e}"))?;
        // Version 2 puts the fields in `data.data`, version 1 in `data`.
        let data = &body["data"];
        let fields = if data["data"].is_object() && data["metadata"].is_object() {
            &data["data"]
        } else {
            data
        };
        match &fields[field] {
            serde_json::Value::String(value) => Ok(value.clone()),
            serde_json::Value::Null => Err(format!("vault: {path} has no field {field}")),
            other => Ok(other.to_string()),
        }
    }

    /// The values Vault issues for the dynamic secret `name` (`vault-dynamic:PATH` or
    /// `vault-dynamic:PATH#FIELD`), and the lease they are given under, if any. With a
    /// field, its value is `name`; without, each field of the answer is `NAME_FIELD`
    /// (a user and a password: `DB_USERNAME`, `DB_PASSWORD`).
    pub(crate) fn issue(&self, name: &str, reference: &str) -> Result<Issued, String> {
        let (path, field) = dynamic(reference)
            .ok_or_else(|| format!("`{reference}` is not vault-dynamic:PATH[#FIELD]"))?;
        let mut response = agent()
            .get(format!("{}/v1/{path}", self.address))
            .header("X-Vault-Token", &self.token)
            .call()
            .map_err(|e| format!("vault: {e}"))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(format!("vault: {path}: answered {status}"));
        }
        let body: serde_json::Value = response
            .body_mut()
            .read_json()
            .map_err(|e| format!("vault: {path}: {e}"))?;
        let lease = body["lease_id"]
            .as_str()
            .filter(|l| !l.is_empty())
            .map(str::to_owned);
        let text = |v: &serde_json::Value| match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let values: Vec<(String, String)> = match field {
            Some(field) => match &body["data"][field] {
                serde_json::Value::Null => Vec::new(),
                v => vec![(name.to_owned(), text(v))],
            },
            None => body["data"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| {
                    let k: String = k
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() {
                                c.to_ascii_uppercase()
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    (format!("{name}_{k}"), text(v))
                })
                .collect(),
        };
        if values.is_empty() {
            // Nothing given: what was issued is taken back at once.
            if let Some(lease) = &lease {
                let _ = self.revoke(lease);
            }
            return Err(match field {
                Some(field) => format!("vault: {path} has no field {field}"),
                None => format!("vault: {path} issued no value"),
            });
        }
        Ok((lease, values))
    }

    /// Ends a lease: what was issued under it stops working (its user is dropped).
    pub(crate) fn revoke(&self, lease: &str) -> Result<(), Unrevoked> {
        let response = agent()
            .put(format!("{}/v1/sys/leases/revoke", self.address))
            .header("X-Vault-Token", &self.token)
            .send_json(serde_json::json!({ "lease_id": lease }))
            .map_err(|e| Unrevoked::Away(format!("vault: lease {lease}: {e}")))?;
        let status = response.status().as_u16();
        let said = format!("vault: lease {lease}: revocation answered {status}");
        match status {
            200 | 204 => Ok(()),
            429 | 500.. => Err(Unrevoked::Away(said)),
            _ => Err(Unrevoked::Refused(said)),
        }
    }
}

/// Why a lease is not revoked.
pub(crate) enum Unrevoked {
    /// Vault does not want it: asked again, it would say the same.
    Refused(String),
    /// Vault does not answer now (it is sealed, restarts, is out of reach).
    Away(String),
}

impl Unrevoked {
    pub(crate) fn why(self) -> String {
        match self {
            Unrevoked::Refused(why) | Unrevoked::Away(why) => why,
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// A dynamic secret: issued for each job, never kept.
pub(crate) fn is_dynamic(reference: &str) -> bool {
    reference.starts_with("vault-dynamic:")
}

/// The path and the field, if one is named, of `vault-dynamic:PATH[#FIELD]`.
pub(crate) fn dynamic(reference: &str) -> Option<(&str, Option<&str>)> {
    let rest = reference.strip_prefix("vault-dynamic:")?;
    match rest.split_once('#') {
        Some((path, field)) => {
            parse(&format!("vault:{path}#{field}"))?;
            Some((path, Some(field)))
        }
        None => {
            parse(&format!("vault:{rest}#f"))?;
            Some((rest, None))
        }
    }
}

/// The path and the field of `vault:PATH#FIELD`, when it is one.
pub(crate) fn parse(reference: &str) -> Option<(&str, &str)> {
    let (path, field) = reference.strip_prefix("vault:")?.split_once('#')?;
    let fine = |s: &str, extra: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c) || extra.contains(c))
    };
    (fine(path, "/")
        && !path.starts_with('/')
        && !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        && fine(field, ""))
    .then_some((path, field))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_name_a_path_and_a_field() {
        assert_eq!(
            parse("vault:secret/data/app#password"),
            Some(("secret/data/app", "password"))
        );
        assert_eq!(parse("vault:kv/db#user_name"), Some(("kv/db", "user_name")));
        for bad in [
            "secret/data/app#password",
            "vault:secret/data/app",
            "vault:#password",
            "vault:secret/data/app#",
            "vault:/secret/app#a",
            "vault:secret/../sys/seal#a",
            "vault:secret//app#a",
            "vault:secret/app?list=true#a",
            "vault:secret/app#a b",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn dynamic_references_name_a_path_and_maybe_a_field() {
        assert_eq!(
            dynamic("vault-dynamic:database/creds/ci"),
            Some(("database/creds/ci", None))
        );
        assert_eq!(
            dynamic("vault-dynamic:database/creds/ci#password"),
            Some(("database/creds/ci", Some("password")))
        );
        assert!(is_dynamic("vault-dynamic:database/creds/ci"));
        assert!(!is_dynamic("vault:secret/data/app#password"));
        for bad in [
            "vault:database/creds/ci",
            "vault-dynamic:",
            "vault-dynamic:database/creds/ci#",
            "vault-dynamic:/database/creds/ci",
            "vault-dynamic:database/../sys#a",
            "vault-dynamic:database/creds/ci?x=1",
        ] {
            assert_eq!(dynamic(bad), None, "{bad}");
        }
    }
}
