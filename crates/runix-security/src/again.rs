//! A registry or an advisory database that fails now and answers a moment later fails no
//! check: it is asked again.

use std::io::ErrorKind::{ConnectionRefused, InvalidData};
use std::time::Duration;

use ureq::Error;
use ureq::config::ConfigBuilder;
use ureq::tls::{PemItem, RootCerts, TlsConfig, parse_pem};
use ureq::typestate::AgentScope;

/// What asks a site and trusts, when `SSL_CERT_FILE` names a bundle, its authorities, as
/// curl does and as the downloads of the tools do: behind a proxy that inspects TLS, the
/// authority of the proxy is there.
pub(crate) fn config() -> ConfigBuilder<AgentScope> {
    let config = ureq::Agent::config_builder();
    let bundle = std::env::var_os("SSL_CERT_FILE")
        .filter(|path| !path.is_empty())
        .and_then(|path| std::fs::read(path).ok())
        .unwrap_or_default();
    let authorities: Vec<_> = parse_pem(&bundle)
        .filter_map(|item| match item {
            Ok(PemItem::Certificate(authority)) => Some(authority),
            _ => None,
        })
        .collect();
    if authorities.is_empty() {
        return config;
    }
    let roots = RootCerts::new_with_certs(&authorities);
    config.tls_config(TlsConfig::builder().root_certs(roots).build())
}

/// The seconds waited before each new try.
const WAITS: [u64; 3] = [1, 2, 5];

/// What `ask` gets, asked again while the site fails or cuts its answer. One that cannot
/// be reached at all, or that is not trusted, is not: a machine without network is told so
/// at once.
pub(crate) fn patiently<T>(
    mut ask: impl FnMut() -> Result<T, ureq::Error>,
) -> Result<T, ureq::Error> {
    for wait in WAITS {
        match ask() {
            // Nobody is there, or somebody else.
            Err(Error::Io(e)) if matches!(e.kind(), ConnectionRefused | InvalidData) => {
                return Err(Error::Io(e));
            }
            Err(
                Error::StatusCode(408 | 425 | 429 | 500..=599) | Error::Io(_) | Error::Protocol(_),
            ) => std::thread::sleep(Duration::from_secs(wait)),
            done => return done,
        }
    }
    ask()
}
