//! HTTPS served by the server itself (`runix server --tls-cert --tls-key`), and mutual
//! TLS for the agents (`--agent-ca`): an agent then presents a certificate signed by
//! that authority on every request of its protocol (registering, its heartbeats, its
//! jobs, its artifacts), or is refused, whatever secret it holds. People and tools are
//! not asked for one: their token is their credential.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{ConnectInfo, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use runix_runner::protocol;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tower::ServiceExt;

/// What the server presents, and whom it asks for a certificate.
#[derive(Clone, Debug)]
pub struct Tls {
    /// Its certificate chain (PEM), the certificate of the server first.
    pub cert: PathBuf,
    /// Its private key (PEM).
    pub key: PathBuf,
    /// The authority (PEM) that signs the certificates of the agents: with it, an agent
    /// is refused without one.
    pub agent_ca: Option<PathBuf>,
}

/// Whether the client of a connection presented a certificate the server verified.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Peer {
    pub verified: bool,
}

/// The SHA-256 (hex) of the certificate the client presented and the server verified,
/// set by the server on each request, never taken from the client: what an agent is
/// bound to.
pub(crate) const CERTIFICATE: &str = "x-runix-client-certificate";

/// The certificate the request came with, verified by the server.
pub(crate) fn certificate(headers: &axum::http::HeaderMap) -> Option<[u8; 32]> {
    let text = headers.get(CERTIFICATE)?.to_str().ok()?;
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Without TLS, no certificate: what a client says of one is dropped.
pub(crate) async fn untrusted(mut request: Request, next: Next) -> Response {
    if request.extensions().get::<Peer>().is_none() {
        request.headers_mut().remove(CERTIFICATE);
    }
    next.run(request).await
}

/// The longest a TLS handshake may take.
const HANDSHAKE: Duration = Duration::from_secs(10);

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn certificates(path: &Path) -> std::io::Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_file_iter(path)
        .and_then(|i| i.collect::<Result<Vec<_>, _>>())
        .map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())))?;
    if certs.is_empty() {
        return Err(std::io::Error::other(format!(
            "{}: no certificate (PEM)",
            path.display()
        )));
    }
    Ok(certs)
}

/// The configuration of rustls for these files, or why it cannot be made.
pub fn server_config(tls: &Tls) -> std::io::Result<rustls::ServerConfig> {
    let certs = certificates(&tls.cert)?;
    let key = PrivateKeyDer::from_pem_file(&tls.key)
        .map_err(|e| std::io::Error::other(format!("{}: {e}", tls.key.display())))?;
    let builder = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(std::io::Error::other)?;
    let builder = match &tls.agent_ca {
        Some(ca) => {
            let mut roots = rustls::RootCertStore::empty();
            for cert in certificates(ca)? {
                roots
                    .add(cert)
                    .map_err(|e| std::io::Error::other(format!("{}: {e}", ca.display())))?;
            }
            // Asked of every client, required of none here: the agents are held to it by
            // the routes of their protocol, people and tools are not.
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                roots.into(),
                provider(),
            )
            .allow_unauthenticated()
            .build()
            .map_err(|e| std::io::Error::other(format!("{}: {e}", ca.display())))?;
            builder.with_client_cert_verifier(verifier)
        }
        None => builder.with_no_client_auth(),
    };
    let mut config = builder
        .with_single_cert(certs, key)
        .map_err(|e| std::io::Error::other(format!("{}: {e}", tls.cert.display())))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// A route of the protocol of the agents.
fn of_agents(path: &str) -> bool {
    [
        protocol::REGISTER,
        protocol::RENEW,
        protocol::LEAVE,
        protocol::HEARTBEAT,
    ]
    .contains(&path)
        || path.starts_with("/api/v1/agents/jobs/")
        || path.starts_with("/api/v1/agents/blobs/")
}

/// With `--agent-ca`: the routes of the agents are refused to a client without a
/// certificate of that authority.
async fn agents_present_a_certificate(request: Request, next: Next) -> Response {
    let verified = request
        .extensions()
        .get::<Peer>()
        .is_some_and(|p| p.verified);
    if !verified && of_agents(request.uri().path()) {
        return (
            StatusCode::FORBIDDEN,
            "an agent presents a certificate signed by the authority of the agents of this server (mutual TLS)",
        )
            .into_response();
    }
    next.run(request).await
}

/// Serves `app` over HTTPS on `listener` until Ctrl-C.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    tls: &Tls,
) -> std::io::Result<()> {
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_config(tls)?));
    let app = if tls.agent_ca.is_some() {
        app.layer(axum::middleware::from_fn(agents_present_a_certificate))
    } else {
        app
    };
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    loop {
        let (tcp, address) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                // Out of files for a moment, or a client gone before it was accepted.
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            _ = &mut stop => {
                crate::waits::stop();
                return Ok(());
            }
        };
        // At once, as over HTTP.
        let _ = tcp.set_nodelay(true);
        let acceptor = acceptor.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE, acceptor.accept(tcp)).await else {
                return;
            };
            // The certificate the client presented, verified: its SHA-256.
            let presented: Option<String> = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|c| c.first())
                .map(|leaf| {
                    use sha2::Digest;
                    sha2::Sha256::digest(leaf.as_ref())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect()
                });
            let peer = Peer {
                verified: presented.is_some(),
            };
            let service =
                hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
                    let mut request = request.map(axum::body::Body::new);
                    request
                        .extensions_mut()
                        .insert(ConnectInfo::<SocketAddr>(address));
                    request.extensions_mut().insert(peer);
                    // Without a proxy that says how it was reached itself: the addresses
                    // given to who asks, and the cookies, are those of HTTPS.
                    request
                        .headers_mut()
                        .entry("x-forwarded-proto")
                        .or_insert(axum::http::HeaderValue::from_static("https"));
                    // Said by the server alone.
                    request.headers_mut().remove(CERTIFICATE);
                    if let Some(value) = presented
                        .as_deref()
                        .and_then(|p| axum::http::HeaderValue::from_str(p).ok())
                    {
                        request.headers_mut().insert(CERTIFICATE, value);
                    }
                    app.clone().oneshot(request)
                });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_routes_of_the_agents_are_those_of_their_protocol() {
        for path in [
            protocol::REGISTER,
            protocol::HEARTBEAT,
            protocol::NEXT,
            protocol::RENEW,
            protocol::LEAVE,
            "/api/v1/agents/jobs/3/0/finish",
            "/api/v1/agents/blobs/missing",
        ] {
            assert!(of_agents(path), "{path}");
        }
        for path in [
            protocol::AGENTS,
            "/api/v1/agents/box/pause",
            "/api/v1/agents/box",
            protocol::PIPELINES,
        ] {
            assert!(!of_agents(path), "{path}");
        }
    }
}
