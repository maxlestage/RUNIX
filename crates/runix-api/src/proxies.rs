//! The proxies in front of the server (`--trusted-proxies`): what they say of who asks is
//! believed. Without them, whoever reaches the server through one has its address: one of
//! them that guesses tokens locks all the others out, and the audit trail tells nobody
//! apart.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::Response;

/// The addresses, and the networks, of the proxies whose `X-Forwarded-For` is believed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proxies(Vec<(IpAddr, u32)>);

impl Proxies {
    /// `127.0.0.1, 10.0.0.0/8, fd00::/8`.
    pub fn parse(text: &str) -> Result<Proxies, String> {
        let mut out = Vec::new();
        for entry in text.split([',', ' ']).filter(|e| !e.is_empty()) {
            let (address, bits) = match entry.split_once('/') {
                Some((address, bits)) => (address, Some(bits)),
                None => (entry, None),
            };
            let not = || format!("`{entry}` is not an address, nor a network (10.0.0.0/8)");
            let address: IpAddr = address.parse().map_err(|_| not())?;
            let width = if address.is_ipv4() { 32 } else { 128 };
            let bits = match bits {
                Some(bits) => bits.parse().ok().filter(|b| *b <= width),
                None => Some(width),
            };
            out.push((address, bits.ok_or_else(not)?));
        }
        Ok(Proxies(out))
    }

    fn has(&self, address: IpAddr) -> bool {
        let number = |a: IpAddr| match a {
            IpAddr::V4(a) => (u128::from(u32::from(a)) << 96, true),
            IpAddr::V6(a) => (u128::from(a), false),
        };
        let (asked, four) = number(address);
        self.0.iter().any(|(network, bits)| {
            let (network, of_four) = number(*network);
            let hidden = 128 - bits;
            four == of_four && (hidden == 128 || asked >> hidden == network >> hidden)
        })
    }

    /// Who asks, behind the proxies: the last address they name that is none of theirs.
    /// What is before it was written by who asks, and may say anything.
    fn client(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let mut client = peer.to_canonical();
        let said: Vec<&str> = (headers.get_all("x-forwarded-for").iter())
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .collect();
        for hop in said.iter().rev() {
            if !self.has(client) {
                break;
            }
            let Some(before) = address(hop.trim()) else {
                break;
            };
            client = before;
        }
        client
    }
}

/// `203.0.113.7`, `203.0.113.7:4711`, `2001:db8::1` or `[2001:db8::1]:4711`.
fn address(text: &str) -> Option<IpAddr> {
    let alone = || {
        text.trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .ok()
    };
    let with_port = || text.parse::<SocketAddr>().ok().map(|a| a.ip());
    alone().or_else(with_port).map(|a: IpAddr| a.to_canonical())
}

/// Before all that looks at the address of who asks: a request a trusted proxy hands over
/// comes from its client.
pub(crate) async fn seen_through(
    State(proxies): State<Proxies>,
    mut request: Request,
    next: Next,
) -> Response {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>();
    if let Some(peer) = peer.map(|c| c.0)
        && !proxies.0.is_empty()
    {
        let client = proxies.client(peer.ip(), request.headers());
        let client = SocketAddr::new(client, peer.port());
        request.extensions_mut().insert(ConnectInfo(client));
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(proxies: &str, peer: &str, said: &[&str]) -> String {
        let mut headers = HeaderMap::new();
        for value in said {
            headers.append("x-forwarded-for", value.parse().unwrap());
        }
        let proxies = Proxies::parse(proxies).unwrap();
        proxies.client(peer.parse().unwrap(), &headers).to_string()
    }

    #[test]
    fn who_asks_is_the_last_address_that_is_no_proxy() {
        for (proxies, peer, said, is) in [
            // Nobody is believed, unless told.
            ("", "10.0.0.1", &["1.2.3.4"][..], "10.0.0.1"),
            ("10.0.0.1", "9.9.9.9", &["1.2.3.4"], "9.9.9.9"),
            ("10.0.0.1", "10.0.0.1", &["1.2.3.4"], "1.2.3.4"),
            ("10.0.0.1", "10.0.0.1", &[], "10.0.0.1"),
            // Written by who asks, before what the proxy adds.
            ("10.0.0.1", "10.0.0.1", &["6.6.6.6, 1.2.3.4"], "1.2.3.4"),
            ("10.0.0.1", "10.0.0.1", &["6.6.6.6", "1.2.3.4"], "1.2.3.4"),
            // Two proxies, one after the other.
            (
                "10.0.0.0/8 127.0.0.1",
                "127.0.0.1",
                &["6.6.6.6, 1.2.3.4, 10.9.8.7"],
                "1.2.3.4",
            ),
            ("10.0.0.0/8", "10.0.0.1", &["10.0.0.7"], "10.0.0.7"),
            ("10.0.0.1", "10.0.0.1", &["unknown"], "10.0.0.1"),
            ("10.0.0.1", "10.0.0.1", &["1.2.3.4:4711"], "1.2.3.4"),
            ("10.0.0.1", "::ffff:10.0.0.1", &["1.2.3.4"], "1.2.3.4"),
            ("fd00::/8", "fd12::1", &["[2001:db8::1]:47"], "2001:db8::1"),
            ("0.0.0.0/0", "10.0.0.1", &["1.2.3.4"], "1.2.3.4"),
            ("0.0.0.0/0", "fd12::1", &["1.2.3.4"], "fd12::1"),
        ] {
            assert_eq!(client(proxies, peer, said), is, "{proxies} {peer} {said:?}");
        }
        for wrong in ["nginx", "10.0.0.0/33", "10.0.0.0/", "10.0.0.0/-1"] {
            assert!(Proxies::parse(wrong).is_err(), "{wrong}");
        }
    }
}
