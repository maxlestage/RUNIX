//! The WebSocket of `runix events`, opened as the other requests of a client are: through
//! the proxy the environment names, held to the authority of `RUNIX_TLS_CA`, with the
//! certificate of `RUNIX_TLS_CERT`.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use tungstenite::client::IntoClientRequest;
use tungstenite::{HandshakeError, WebSocket};
use ureq::http::Uri;
use ureq::{Proxy, ProxyProtocol};

pub(crate) trait Wire: Read + Write + Send {}

impl<S: Read + Write + Send> Wire for S {}

pub(crate) type Socket = WebSocket<Box<dyn Wire>>;

/// Why it did not open.
pub(crate) enum Closed {
    /// The server, or a proxy before it, answered that instead.
    Refused(u16, String),
    /// Nothing answered.
    Unreachable(String),
}

/// The longest to be connected, and to be answered.
const PATIENCE: Duration = Duration::from_secs(30);

/// Opens `path` of `server` (`http://` or `https://`) with this token.
pub(crate) fn open(server: &str, path: &str, token: &str) -> Result<Socket, Closed> {
    let gone = |e: String| Closed::Unreachable(e);
    let uri: Uri = server
        .parse()
        .map_err(|e| gone(format!("not an address: {e}")))?;
    let (secure, usual) = match uri.scheme_str() {
        Some("https") => (true, 443),
        Some("http") => (false, 80),
        _ => return Err(gone("an address in http:// or https://".into())),
    };
    let host = uri.host().unwrap_or_default();
    let port = uri.port_u16().unwrap_or(usual);
    let proxy = Proxy::try_from_env().filter(|p| !p.is_no_proxy(&uri));
    let tcp = match &proxy {
        Some(proxy) => dial(proxy.host(), proxy.port())
            .map_err(|e| gone(format!("the proxy {}:{}: {e}", proxy.host(), proxy.port())))?,
        None => dial(host, port).map_err(|e| gone(e.to_string()))?,
    };
    // The same connection, to wait as long as it takes once it is open.
    let patient = tcp.try_clone().map_err(|e| gone(e.to_string()))?;
    let mut wire: Box<dyn Wire> = Box::new(tcp);
    if let Some(proxy) = &proxy {
        wire = through(proxy, wire, host, port)
            .map_err(|e| gone(format!("the proxy {}:{}: {e}", proxy.host(), proxy.port())))?;
    }
    if secure {
        wire = encrypted(wire, host).map_err(gone)?;
    }
    let scheme = if secure { "wss" } else { "ws" };
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    let mut request = format!("{scheme}://{rest}{path}")
        .into_client_request()
        .map_err(|e| gone(e.to_string()))?;
    let value = format!("Bearer {token}")
        .parse()
        .map_err(|_| gone("the token cannot be in a header".into()))?;
    request.headers_mut().insert("Authorization", value);
    match tungstenite::client(request, wire) {
        Ok((socket, _)) => {
            let _ = patient.set_read_timeout(None);
            let _ = patient.set_write_timeout(None);
            Ok(socket)
        }
        Err(HandshakeError::Failure(tungstenite::Error::Http(answer))) => {
            let body = answer.body().as_deref().unwrap_or_default();
            Err(Closed::Refused(
                answer.status().as_u16(),
                String::from_utf8_lossy(body).into_owned(),
            ))
        }
        Err(HandshakeError::Failure(e)) => Err(gone(e.to_string())),
        Err(HandshakeError::Interrupted(_)) => {
            Err(gone(format!("no answer in {} s", PATIENCE.as_secs())))
        }
    }
}

fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{host}: no address"));
    // An address of IPv6 is written between brackets there.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    for address in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, PATIENCE) {
            Ok(tcp) => {
                tcp.set_nodelay(true)?;
                tcp.set_read_timeout(Some(PATIENCE))?;
                tcp.set_write_timeout(Some(PATIENCE))?;
                return Ok(tcp);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The connection to `host`, made by the proxy.
fn through(
    proxy: &Proxy,
    mut wire: Box<dyn Wire>,
    host: &str,
    port: u16,
) -> Result<Box<dyn Wire>, String> {
    let said = |e: io::Error| e.to_string();
    let credentials = (proxy.username()).map(|user| (user, proxy.password().unwrap_or_default()));
    match proxy.protocol() {
        ProxyProtocol::Http | ProxyProtocol::Https => {
            if proxy.protocol() == ProxyProtocol::Https {
                wire = encrypted(wire, proxy.host())?;
            }
            let mut ask = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
            if let Some((user, password)) = credentials {
                use base64::Engine;
                let both = format!("{user}:{password}");
                let both = base64::engine::general_purpose::STANDARD.encode(both);
                ask.push_str(&format!("Proxy-Authorization: Basic {both}\r\n"));
            }
            ask.push_str("\r\n");
            wire.write_all(ask.as_bytes()).map_err(said)?;
            wire.flush().map_err(said)?;
            // Byte by byte: what follows is of the server.
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                wire.read_exact(&mut byte).map_err(said)?;
                head.push(byte[0]);
                if head.len() > 16 << 10 {
                    return Err("an answer without an end".into());
                }
            }
            let head = String::from_utf8_lossy(&head);
            let first = head.lines().next().unwrap_or_default();
            match first.split_whitespace().nth(1) {
                Some(code) if code.starts_with('2') => Ok(wire),
                _ => Err(format!("it refuses {host}:{port}: {first}")),
            }
        }
        ProxyProtocol::Socks5 | ProxyProtocol::Socks5h => {
            let answer = |wire: &mut Box<dyn Wire>, ask: &[u8], length: usize| {
                wire.write_all(ask)
                    .and_then(|()| wire.flush())
                    .map_err(said)?;
                let mut got = vec![0; length];
                wire.read_exact(&mut got).map_err(said)?;
                Ok::<_, String>(got)
            };
            // What it may ask for: nothing, or a name and a password.
            let kind = if credentials.is_some() { 2 } else { 0 };
            if answer(&mut wire, &[5, 1, kind], 2)? != [5, kind] {
                return Err("it asks for another authentication".into());
            }
            let short = |text: &str| {
                let length = u8::try_from(text.len()).map_err(|_| "too long a name".to_owned())?;
                Ok::<_, String>([&[length], text.as_bytes()].concat())
            };
            if let Some((user, password)) = credentials {
                let ask = [vec![1], short(user)?, short(password)?].concat();
                if answer(&mut wire, &ask, 2)?[1] != 0 {
                    return Err("it refuses these credentials".into());
                }
            }
            // By its name, that the proxy resolves.
            let name = host.trim_start_matches('[').trim_end_matches(']');
            let ask = [vec![5, 1, 0, 3], short(name)?, port.to_be_bytes().to_vec()].concat();
            let got = answer(&mut wire, &ask, 5)?;
            if got[1] != 0 {
                return Err(format!("it does not reach {host}:{port} ({})", got[1]));
            }
            // The address it goes out by: 4 bytes, 16, or a name; then its port.
            let more = match got[3] {
                1 => 3,
                4 => 15,
                _ => usize::from(got[4]),
            };
            answer(&mut wire, &[], more + 2)?;
            Ok(wire)
        }
        ProxyProtocol::Socks4 | ProxyProtocol::Socks4A => {
            // By its name, after an address that says there is one; as this user.
            let ask = [
                &[4, 1],
                &port.to_be_bytes()[..],
                &[0, 0, 0, 1],
                credentials.map_or("", |(user, _)| user).as_bytes(),
                &[0],
                host.as_bytes(),
                &[0],
            ]
            .concat();
            let mut got = [0; 8];
            wire.write_all(&ask).map_err(said)?;
            wire.flush().map_err(said)?;
            wire.read_exact(&mut got).map_err(said)?;
            match got[1] {
                0x5a => Ok(wire),
                code => Err(format!("it does not reach {host}:{port} ({code})")),
            }
        }
        _ => Err("RUNIX does not know this kind of proxy".into()),
    }
}

/// `wire`, encrypted once `host` has shown a certificate of an authority that is trusted.
fn encrypted(wire: Box<dyn Wire>, host: &str) -> Result<Box<dyn Wire>, String> {
    let tls = runix_runner::tls::config()?;
    let mut roots = RootCertStore::empty();
    match tls.root_certs() {
        ureq::tls::RootCerts::Specific(certs) => {
            for cert in certs.iter() {
                let cert = CertificateDer::from(cert.der().to_vec());
                roots.add(cert).map_err(|e| e.to_string())?;
            }
        }
        _ => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots);
    let config = match tls.client_cert() {
        Some(own) => {
            let chain = (own.certs().iter())
                .map(|c| CertificateDer::from(c.der().to_vec()))
                .collect();
            let key = PrivateKeyDer::try_from(own.private_key().der().to_vec())?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|e| e.to_string())?
        }
        None => builder.with_no_client_auth(),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let name = ServerName::try_from(host.to_owned()).map_err(|e| format!("{host}: {e}"))?;
    let connection = ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
    Ok(Box::new(StreamOwned::new(connection, wire)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a proxy answers, and what it was asked.
    struct Played {
        answers: io::Cursor<Vec<u8>>,
        asked: Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl Read for Played {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            self.answers.read(into)
        }
    }

    impl Write for Played {
        fn write(&mut self, some: &[u8]) -> io::Result<usize> {
            self.asked.lock().unwrap().write(some)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What is asked of `proxy`, and what is left to read of the server behind it.
    fn asked(proxy: &str, answers: &[u8]) -> (Vec<u8>, Result<String, String>) {
        let asked = Arc::default();
        let wire = Played {
            answers: io::Cursor::new(answers.to_vec()),
            asked: Arc::clone(&asked),
        };
        let proxy = Proxy::new(proxy).unwrap();
        let through = through(&proxy, Box::new(wire), "ci", 443).map(|mut wire| {
            let mut left = String::new();
            wire.read_to_string(&mut left).unwrap();
            left
        });
        let asked = asked.lock().unwrap().clone();
        (asked, through)
    }

    #[test]
    fn a_proxy_is_asked_in_its_own_words() {
        let (said, left) = asked("http://u:p@proxy", b"HTTP/1.1 200 OK\r\nA: b\r\n\r\nserver");
        let said = String::from_utf8(said).unwrap();
        assert!(said.starts_with("CONNECT ci:443 HTTP/1.1\r\n"), "{said}");
        assert!(
            said.contains("\r\nProxy-Authorization: Basic dTpw\r\n"),
            "{said}"
        );
        assert_eq!(left.unwrap(), "server");
        let (_, refused) = asked("http://proxy", b"HTTP/1.1 403 Forbidden\r\n\r\n");
        assert!(refused.unwrap_err().contains("403 Forbidden"));

        // Its address in 4 bytes, in 16, or by a name.
        for address in [
            &[1, 10, 0, 0, 1][..],
            &[4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
            &[3, 2, b'g', b'w'],
        ] {
            let answers = [&[5, 2, 1, 0, 5, 0, 0], address, &[0, 80], b"server"].concat();
            let (said, left) = asked("socks5h://u:pw@proxy", &answers);
            let wanted = [
                &[5, 1, 2, 1, 1, b'u', 2, b'p', b'w'][..],
                &[5, 1, 0, 3, 2, b'c', b'i', 1, 187],
            ];
            assert_eq!(said, wanted.concat());
            assert_eq!(left.unwrap(), "server");
        }
        let (_, refused) = asked("socks5://proxy", &[5, 0, 5, 4, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(refused.unwrap_err(), "it does not reach ci:443 (4)");

        let answers = [&[0, 0x5a, 0, 0, 0, 0, 0, 0], &b"server"[..]].concat();
        let (said, left) = asked("socks4a://proxy", &answers);
        assert_eq!(
            said,
            [&[4, 1, 1, 187, 0, 0, 0, 1, 0], &b"ci\0"[..]].concat()
        );
        assert_eq!(left.unwrap(), "server");
    }
}
