//! Whom RUNIX trusts when it asks a site over TLS: the public authorities, or those of the
//! bundle `SSL_CERT_FILE` names, and those only, as curl and OpenSSL do. An organisation
//! whose forge, registry, bucket or mail server has a certificate of its own authority
//! puts it there, and so does a machine behind a proxy that reads the traffic.

use ureq::config::ConfigBuilder;
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig, parse_pem};
use ureq::typestate::AgentScope;

/// The variable that names the bundle.
pub const BUNDLE: &str = "SSL_CERT_FILE";

/// The authorities of the bundle; none when no bundle is named.
fn read(path: Option<std::ffi::OsString>) -> Result<Vec<Certificate<'static>>, String> {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return Ok(Vec::new());
    };
    let path = std::path::Path::new(&path);
    let said = |why: String| format!("{BUNDLE} {}: {why}", path.display());
    let bytes = std::fs::read(path).map_err(|e| said(e.to_string()))?;
    let all: Vec<_> = parse_pem(&bytes)
        .filter_map(|item| match item {
            Ok(PemItem::Certificate(authority)) => Some(authority),
            _ => None,
        })
        .collect();
    if all.is_empty() {
        return Err(said("no certificate (PEM)".into()));
    }
    Ok(all)
}

/// The authorities `SSL_CERT_FILE` names; empty: the public ones. A bundle that cannot be
/// read is as if it was not named, for OpenSSL too: [`wrong`] says it.
pub fn authorities() -> Vec<Certificate<'static>> {
    read(std::env::var_os(BUNDLE)).unwrap_or_default()
}

/// What is wrong with the bundle that is named, to be told once.
pub fn wrong() -> Option<String> {
    let why = read(std::env::var_os(BUNDLE)).err()?;
    Some(format!("{why}: the public authorities are trusted instead"))
}

/// What asks a site, and trusts whom it has to.
pub fn config() -> ConfigBuilder<AgentScope> {
    let config = ureq::Agent::config_builder();
    let authorities = authorities();
    if authorities.is_empty() {
        return config;
    }
    let roots = RootCerts::new_with_certs(&authorities);
    config.tls_config(TlsConfig::builder().root_certs(roots).build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_that_holds_nothing_is_said() {
        assert!(read(None).unwrap().is_empty());
        assert!(read(Some("".into())).unwrap().is_empty());
        let why = read(Some("nowhere.pem".into())).unwrap_err();
        assert!(why.starts_with("SSL_CERT_FILE nowhere.pem: "), "{why}");
        let file = std::env::temp_dir().join(format!("runix-trust-{}.pem", std::process::id()));
        std::fs::write(&file, "nothing of the kind\n").unwrap();
        let why = read(Some(file.clone().into())).unwrap_err();
        assert!(why.ends_with(": no certificate (PEM)"), "{why}");
        let one = "-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n";
        std::fs::write(&file, format!("# Ours\n{one}# Theirs\n{one}")).unwrap();
        assert_eq!(read(Some(file.clone().into())).unwrap().len(), 2);
        std::fs::remove_file(file).unwrap();
    }
}
