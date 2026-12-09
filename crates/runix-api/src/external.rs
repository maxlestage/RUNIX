//! The secrets kept in an external system of secrets: a HashiCorp Vault (or a server of
//! the same API, like OpenBao), named to the server by `VAULT_ADDR` and `VAULT_TOKEN`.
//! A secret set `from` it is read there when it is set, sealed like any other, and
//! read again every few seconds: a value changed (rotated) in Vault reaches the next
//! jobs without anyone touching RUNIX.

use std::time::Duration;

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
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .build()
            .into();
        let mut response = agent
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
}
