//! The TLS of a client of RUNIX (an agent, the `runix` command): the authority that
//! signed the certificate of the server when it is not a public one (`RUNIX_TLS_CA`, or
//! else the bundle of the machine, `SSL_CERT_FILE`),
//! and the certificate the agent presents for mutual TLS (`RUNIX_TLS_CERT`, with its key
//! in `RUNIX_TLS_KEY`), each a PEM file.

use ureq::tls::{Certificate, ClientCert, PemItem, PrivateKey, RootCerts, TlsConfig};

/// The authority of the server's certificate.
pub const CA: &str = "RUNIX_TLS_CA";
/// The certificate of the client (an agent).
pub const CERT: &str = "RUNIX_TLS_CERT";
/// Its private key.
pub const KEY: &str = "RUNIX_TLS_KEY";

fn named(variable: &str) -> Option<String> {
    std::env::var(variable).ok().filter(|v| !v.is_empty())
}

fn items(variable: &str, path: &str) -> Result<Vec<PemItem<'static>>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{variable} {path}: {e}"))?;
    ureq::tls::parse_pem(&bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{variable} {path}: {e}"))
}

fn certificates(variable: &str, path: &str) -> Result<Vec<Certificate<'static>>, String> {
    let certs: Vec<Certificate<'static>> = items(variable, path)?
        .into_iter()
        .filter_map(|i| match i {
            PemItem::Certificate(c) => Some(c),
            _ => None,
        })
        .collect();
    if certs.is_empty() {
        return Err(format!("{variable} {path}: no certificate (PEM)"));
    }
    Ok(certs)
}

/// The TLS of a client, as the environment says; the usual one (the public
/// authorities, no certificate of its own) when it says nothing.
pub fn config() -> Result<TlsConfig, String> {
    let mut builder = TlsConfig::builder();
    if let Some(ca) = named(CA) {
        builder = builder.root_certs(RootCerts::new_with_certs(&certificates(CA, &ca)?));
    } else {
        // The bundle of the machine, for whatever it asks.
        let all = runix_trust::authorities();
        if !all.is_empty() {
            builder = builder.root_certs(RootCerts::new_with_certs(&all));
        }
    }
    match (named(CERT), named(KEY)) {
        (Some(cert), Some(key)) => {
            let chain = certificates(CERT, &cert)?;
            let key = items(KEY, &key)?
                .into_iter()
                .find_map(|i| match i {
                    PemItem::PrivateKey(k) => Some(k),
                    _ => None,
                })
                .ok_or_else(|| format!("{KEY} {key}: no private key (PEM)"))?;
            let key: PrivateKey<'static> = key;
            builder = builder.client_cert(Some(ClientCert::new_with_certs(&chain, key)));
        }
        (None, None) => {}
        _ => return Err(format!("{CERT} and {KEY} go together")),
    }
    Ok(builder.build())
}
