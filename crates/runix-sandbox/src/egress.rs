//! The way out of a job whose network is `restricted`: its network stays cut, and a
//! proxy of its own, that listens inside it (on its loopback), is the only way to the
//! hosts its allow-list names, and to no other.
//!
//! The proxy speaks HTTP: `CONNECT host:port` (HTTPS, and whatever goes through a
//! tunnel) and the requests of plain HTTP (`GET http://host/…`). It resolves the names
//! itself, outside: the job has no DNS of its own, a name it may not reach is not even
//! resolved. Its commands are given it in `HTTPS_PROXY`, `HTTP_PROXY` and `ALL_PROXY`
//! (and their lowercase twins), and `NO_PROXY` for its own loopback. A program that
//! ignores them reaches nothing.
//!
//! An entry of a list is a host (`github.com`, an address), or `*.` and a domain for the
//! hosts under it (`*.crates.io`: `static.crates.io`, not `crates.io`). A host in the
//! deny-list is refused even when the allow-list names it. With a port (`github.com:443`,
//! `*.example.org:443`, `[fd00::5]:5432`), an entry names the host at that port only.
//! Each host refused is said, once.
//!
//! Nor does it reach the inside: an address of a private network, of the loopback of the
//! agent, link-local (the metadata of a cloud, `169.254.169.254`), and the like, even when
//! an allowed name resolves to it, unless the agent lets its jobs reach that network
//! (`internal`, from `RUNIX_INTERNAL_NETWORKS` on the agent, never from the workflow). It
//! connects to the very addresses it checked: a name that resolves anew elsewhere does
//! not get round it.
//!
//! When the agent itself goes through a proxy (`HTTPS_PROXY`, `HTTP_PROXY` in its
//! environment, `NO_PROXY` heeded), what is allowed goes through it too.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The hosts a job may reach, and those it may not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hosts {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// The addresses and networks inside (`10.1.2.0/24`) the agent lets its jobs reach;
    /// the others inside are refused.
    pub internal: Vec<String>,
}

/// Why a host is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The allow-list does not name it.
    NotAllowed,
    /// The allow-list names it, at other ports than this one.
    Port(u16),
    /// The deny-list names it.
    Denied,
    /// It is inside (this address), and the agent does not let its jobs reach it.
    Internal(std::net::IpAddr),
}

/// Whether `ip` is inside: unspecified, loopback, private, shared (CGNAT), link-local
/// (cloud metadata), multicast, reserved, a unique local address of IPv6, or an address of
/// IPv4 inside written in IPv6.
pub fn inside(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_unspecified()
                || a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_broadcast()
                || a.is_multicast()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return inside(IpAddr::V4(v4));
            }
            let s = a.segments();
            // NAT64: an address of IPv4 in its last 32 bits.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0; 4] {
                let [.., hi, lo] = s;
                return inside(IpAddr::V4(std::net::Ipv4Addr::from(
                    (u32::from(hi) << 16) | u32::from(lo),
                )));
            }
            a.is_unspecified()
                || a.is_loopback()
                || a.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

fn normal(host: &str) -> String {
    host.trim()
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

/// What an entry of a list names: a host, and its port when it says one.
fn entry(text: &str) -> (String, Option<u16>) {
    let text = text.trim();
    // An address of IPv6 is written in brackets when it has a port.
    let split = match text.rsplit_once(':') {
        Some((host, port)) if host.ends_with(']') || !host.contains(':') => {
            port.parse().ok().map(|port| (host, port))
        }
        _ => None,
    };
    match split {
        Some((host, port)) => (normal(host), Some(port)),
        None => (normal(text), None),
    }
}

/// Whether `pattern` names `host` (both normal).
fn names(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(domain) => host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
        None => host == pattern,
    }
}

impl Hosts {
    /// Whether the job may reach `host` at `port`, and if not, why.
    pub fn check(&self, host: &str, port: u16) -> Result<(), Refusal> {
        let host = normal(host);
        // The ports of the entries of a list that name it.
        let ports = |list: &[String]| -> Vec<Option<u16>> {
            (list.iter().map(|p| entry(p)))
                .filter(|(pattern, _)| names(pattern, &host))
                .map(|(_, port)| port)
                .collect()
        };
        let named = |ports: &[Option<u16>]| ports.iter().any(|p| p.is_none_or(|p| p == port));
        let allowed = ports(&self.allow);
        if named(&ports(&self.deny)) {
            Err(Refusal::Denied)
        } else if named(&allowed) {
            Ok(())
        } else if allowed.is_empty() {
            Err(Refusal::NotAllowed)
        } else {
            Err(Refusal::Port(port))
        }
    }

    /// Whether the job may reach the address `ip`: outside, or inside a network the agent
    /// lets its jobs reach.
    pub fn reaches(&self, ip: std::net::IpAddr) -> bool {
        !inside(ip)
            || self
                .internal
                .iter()
                .any(|entry| match entry.trim().split_once('/') {
                    Some((network, bits)) => in_network(ip, network, bits),
                    None => normal(entry).parse::<std::net::IpAddr>() == Ok(ip),
                })
    }

    /// What it allows, for the log: `github.com, *.crates.io (not gist.github.com)`.
    pub fn describe(&self) -> String {
        let mut text = if self.allow.is_empty() {
            "no host".to_owned()
        } else {
            self.allow.join(", ")
        };
        if !self.deny.is_empty() {
            text.push_str(&format!(" (not {})", self.deny.join(", ")));
        }
        if !self.internal.is_empty() {
            text.push_str(&format!("; inside, only {}", self.internal.join(", ")));
        }
        text
    }
}

/// The proxy of a job: it serves until dropped.
#[derive(Debug)]
pub struct Proxy {
    port: u16,
    hosts: Hosts,
    refused: Arc<Mutex<Vec<(String, Refusal)>>>,
    /// Refusals already said.
    said: usize,
    carried: Arc<Carried>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// What went through a proxy, in bytes.
#[derive(Debug, Default)]
struct Carried {
    received: AtomicU64,
    sent: AtomicU64,
}

/// How long the proxy waits for a request, or for a host to answer its connection.
const WAIT: Duration = Duration::from_secs(30);

/// The largest head of a request it reads.
const HEAD: usize = 64 * 1024;

impl Proxy {
    /// Serves on `listener` (on the loopback of the job), for `hosts`.
    pub fn serve(listener: TcpListener, hosts: Hosts) -> io::Result<Proxy> {
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let refused = Arc::new(Mutex::new(Vec::new()));
        let carried = Arc::new(Carried::default());
        let upstream = Arc::new(Upstream::from_env());
        let thread = {
            let (stop, refused, hosts) = (stop.clone(), refused.clone(), hosts.clone());
            let carried = carried.clone();
            std::thread::Builder::new()
                .name("runix-egress".into())
                .spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((client, _)) => {
                                // What it relays goes at once, both ways.
                                let _ = client.set_nodelay(true);
                                let (refused, hosts, upstream) =
                                    (refused.clone(), hosts.clone(), upstream.clone());
                                let carried = carried.clone();
                                let _ = std::thread::Builder::new()
                                    .name("runix-egress-client".into())
                                    .spawn(move || {
                                        let _ = serve_one(
                                            client, &hosts, &upstream, &refused, &carried,
                                        );
                                    });
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            Err(_) => std::thread::sleep(Duration::from_millis(20)),
                        }
                    }
                })?
        };
        Ok(Proxy {
            port,
            hosts,
            refused,
            said: 0,
            carried,
            stop,
            thread: Some(thread),
        })
    }

    /// Its port, on the loopback of the job.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The bytes the job received through it until now, and those it sent.
    pub fn carried(&self) -> (u64, u64) {
        (
            self.carried.received.load(Ordering::Relaxed),
            self.carried.sent.load(Ordering::Relaxed),
        )
    }

    /// What it lets through, for the log.
    pub fn hosts(&self) -> &Hosts {
        &self.hosts
    }

    /// The environment of the commands of the job: the proxy, but for their loopback.
    pub fn env(&self) -> Vec<(String, String)> {
        let address = format!("http://127.0.0.1:{}", self.port);
        let local = "localhost,127.0.0.1,::1".to_owned();
        let mut env = Vec::new();
        for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            env.push((name.to_owned(), address.clone()));
            env.push((name.to_ascii_lowercase(), address.clone()));
        }
        env.push(("NO_PROXY".to_owned(), local.clone()));
        env.push(("no_proxy".to_owned(), local));
        env
    }

    /// The hosts refused since the last call, each once, for the log.
    pub fn refused(&mut self) -> Vec<String> {
        let Ok(refused) = self.refused.lock() else {
            return Vec::new();
        };
        let lines = refused[self.said..]
            .iter()
            .map(|(host, why)| match why {
                Refusal::NotAllowed => {
                    format!("sandbox: network: {host} refused (not in its allow-list)")
                }
                Refusal::Port(port) => format!(
                    "sandbox: network: {host}:{port} refused (its allow-list names other ports of it)"
                ),
                Refusal::Denied => format!("sandbox: network: {host} refused (in its deny-list)"),
                Refusal::Internal(ip) => {
                    format!("sandbox: network: {host} refused (an address inside, {ip})")
                }
            })
            .collect();
        self.said = refused.len();
        lines
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The proxy the agent itself goes through, if any.
#[derive(Debug, Default)]
struct Upstream {
    https: Option<Via>,
    http: Option<Via>,
    no_proxy: Vec<String>,
}

#[derive(Clone, Debug)]
struct Via {
    address: String,
    /// `Proxy-Authorization`, from its user and password.
    authorization: Option<String>,
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name)
        .or_else(|_| std::env::var(name.to_ascii_lowercase()))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

impl Upstream {
    fn from_env() -> Upstream {
        let via = |name: &str| env_var(name).and_then(|url| Via::parse(&url));
        Upstream {
            https: via("HTTPS_PROXY").or_else(|| via("ALL_PROXY")),
            http: via("HTTP_PROXY").or_else(|| via("ALL_PROXY")),
            no_proxy: env_var("NO_PROXY")
                .unwrap_or_default()
                .split(',')
                .map(normal)
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }

    fn bypassed(&self, host: &str) -> bool {
        let host = normal(host);
        let address = host.parse::<std::net::IpAddr>().ok();
        self.no_proxy.iter().any(|entry| {
            if let (Some(address), Some((network, bits))) = (address, entry.split_once('/')) {
                return in_network(address, network, bits);
            }
            let domain = entry.trim_start_matches("*.").trim_start_matches('.');
            entry == "*"
                || host == domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|rest| rest.ends_with('.'))
        })
    }
}

/// Whether `address` is in the network `network/bits` (`10.0.0.0/8`, `fd00::/8`).
fn in_network(address: std::net::IpAddr, network: &str, bits: &str) -> bool {
    use std::net::IpAddr;
    let (Ok(network), Ok(bits)) = (network.parse::<IpAddr>(), bits.parse::<u32>()) else {
        return false;
    };
    let masked = |a: u128, width: u32| {
        let bits = bits.min(width);
        if bits == 0 { 0 } else { a >> (width - bits) }
    };
    match (address, network) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            masked(u32::from(a).into(), 32) == masked(u32::from(n).into(), 32)
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => masked(a.into(), 128) == masked(n.into(), 128),
        _ => false,
    }
}

impl Upstream {
    fn for_tunnel(&self, host: &str) -> Option<&Via> {
        self.https.as_ref().filter(|_| !self.bypassed(host))
    }

    fn for_http(&self, host: &str) -> Option<&Via> {
        self.http.as_ref().filter(|_| !self.bypassed(host))
    }
}

impl Via {
    /// `http://[user:password@]host:port[/]`: the only kind of proxy it goes through.
    fn parse(url: &str) -> Option<Via> {
        let rest = url
            .trim()
            .strip_prefix("http://")
            .or_else(|| (!url.contains("://")).then_some(url.trim()))?;
        let rest = rest.trim_end_matches('/');
        let (user, address) = match rest.rsplit_once('@') {
            Some((user, address)) => (Some(user), address),
            None => (None, rest),
        };
        let address = if address
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
        {
            address.to_owned()
        } else {
            format!("{address}:80")
        };
        Some(Via {
            address,
            authorization: user.map(|u| format!("Basic {}", base64(u.as_bytes()))),
        })
    }
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A host and its port, from `host:port` or `[v6]:port` (`default` without one).
fn authority(text: &str, default: u16) -> Option<(String, u16)> {
    if let Some(rest) = text.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default,
            None => return None,
        };
        return Some((host.to_owned(), port));
    }
    match text.rsplit_once(':') {
        Some((host, port)) => Some((host.to_owned(), port.parse().ok()?)),
        None => Some((text.to_owned(), default)),
    }
    .filter(|(host, _)| !host.is_empty())
}

/// The request a client sent: what it asks for, its head, and what followed it.
struct Request {
    method: String,
    target: String,
    version: String,
    /// The lines of its head after the first.
    headers: Vec<String>,
    /// Bytes read after the head (the start of a body, of a tunnel).
    rest: Vec<u8>,
}

fn read_head(stream: &mut TcpStream) -> io::Result<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > HEAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "head too long"));
        }
        let n = match stream.read(&mut chunk) {
            Ok(n) => n,
            // The machine was suspended meanwhile: nothing is lost.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut words = first.split(' ');
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "no request"));
    };
    let version = words.next().unwrap_or("HTTP/1.1");
    Ok(Request {
        method: method.to_owned(),
        target: target.to_owned(),
        version: version.to_owned(),
        headers: lines.map(str::to_owned).collect(),
        rest: buf[end + 4..].to_vec(),
    })
}

fn answer(stream: &mut TcpStream, status: &str, text: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )?;
    stream.flush()
}

fn connect(address: &str, port: u16) -> io::Result<TcpStream> {
    let addresses: Vec<SocketAddr> = (address, port).to_socket_addrs()?.collect();
    connect_any(&addresses)
}

/// A connection to the first of `addresses` that answers.
fn connect_any(addresses: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for a in addresses {
        match TcpStream::connect_timeout(a, WAIT) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn connect_to(via: &str) -> io::Result<TcpStream> {
    let (host, port) = authority(via, 80)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no proxy address"))?;
    connect(&host, port)
}

/// A tunnel to `host:port` (at `addresses`, checked), through the agent's proxy when it
/// has one.
fn tunnel(
    host: &str,
    port: u16,
    addresses: &[SocketAddr],
    upstream: &Upstream,
) -> io::Result<TcpStream> {
    let Some(via) = upstream.for_tunnel(host) else {
        return connect_any(addresses);
    };
    let mut stream = connect_to(&via.address)?;
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut head = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(auth) = &via.authorization {
        head.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.set_read_timeout(Some(WAIT))?;
    let answer = read_head(&mut stream)?;
    stream.set_read_timeout(None)?;
    if answer.target != "200" {
        return Err(io::Error::other(format!(
            "the agent's proxy answered {} {}",
            answer.target, answer.version
        )));
    }
    if !answer.rest.is_empty() {
        return Err(io::Error::other("the agent's proxy spoke too early"));
    }
    Ok(stream)
}

/// Copies both ways until both sides are done, `carried` counting as it goes.
fn splice(job: TcpStream, host: TcpStream, carried: &Arc<Carried>) {
    let (Ok(job_read), Ok(host_write)) = (job.try_clone(), host.try_clone()) else {
        return;
    };
    let counted = carried.clone();
    let forward = std::thread::spawn(move || copy(job_read, host_write, &counted.sent));
    copy(host, job, &carried.received);
    let _ = forward.join();
}

/// Copies `from` to `to` until its end, which `to` is told of.
fn copy(mut from: TcpStream, mut to: TcpStream, count: &AtomicU64) {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buffer[..n]).is_err() {
                    break;
                }
                count.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

/// Refuses `host` to the client, and keeps it to be said (once).
fn refuse(
    client: &mut TcpStream,
    refused: &Mutex<Vec<(String, Refusal)>>,
    host: &str,
    why: Refusal,
) -> io::Result<()> {
    let host = normal(host);
    // One line a host, and one for each port refused of a host otherwise allowed.
    let same = |a: Refusal, b: Refusal| match (a, b) {
        (Refusal::Port(a), Refusal::Port(b)) => a == b,
        (Refusal::Port(_), _) | (_, Refusal::Port(_)) => false,
        _ => true,
    };
    if let Ok(mut r) = refused.lock()
        && !r.iter().any(|(h, w)| *h == host && same(*w, why))
    {
        r.push((host.clone(), why));
    }
    let text = match why {
        Refusal::NotAllowed => {
            format!("RUNIX: {host} is not in the allow-list of this job (network: restricted)\n")
        }
        Refusal::Port(port) => format!(
            "RUNIX: the port {port} of {host} is not in the allow-list of this job, which names others of it (network: restricted)\n"
        ),
        Refusal::Denied => {
            format!("RUNIX: {host} is in the deny-list of this job (network: restricted)\n")
        }
        Refusal::Internal(ip) => format!(
            "RUNIX: {host} is an address inside ({ip}): a job reaches only the networks inside its agent allows (RUNIX_INTERNAL_NETWORKS)\n"
        ),
    };
    answer(client, "403 Forbidden", &text)
}

fn serve_one(
    mut client: TcpStream,
    hosts: &Hosts,
    upstream: &Upstream,
    refused: &Mutex<Vec<(String, Refusal)>>,
    carried: &Arc<Carried>,
) -> io::Result<()> {
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(WAIT))?;
    let request = read_head(&mut client)?;
    client.set_read_timeout(None)?;
    let connect_method = request.method.eq_ignore_ascii_case("CONNECT");
    let target = if connect_method {
        authority(&request.target, 443)
    } else {
        let lower = request.target.to_ascii_lowercase();
        match lower.strip_prefix("http://") {
            Some(_) => {
                let after = &request.target["http://".len()..];
                let end = after.find(['/', '?']).unwrap_or(after.len());
                authority(&after[..end], 80)
            }
            None => {
                return answer(
                    &mut client,
                    "400 Bad Request",
                    "RUNIX: this proxy takes CONNECT, or a request of plain HTTP with its full address\n",
                );
            }
        }
    };
    let Some((host, port)) = target else {
        return answer(
            &mut client,
            "400 Bad Request",
            "RUNIX: no host in the request\n",
        );
    };
    if let Err(why) = hosts.check(&host, port) {
        return refuse(&mut client, refused, &host, why);
    }
    let direct = if connect_method {
        upstream.for_tunnel(&host).is_none()
    } else {
        upstream.for_http(&host).is_none()
    };
    // Its addresses, those inside refused: it connects to those it checked. Through the
    // agent's proxy, which resolves it again, a name that resolves here only inside is
    // refused, and one that does not resolve here goes on.
    let addresses = match (host.as_str(), port).to_socket_addrs() {
        Ok(found) => {
            let found: Vec<SocketAddr> = found.collect();
            let open: Vec<SocketAddr> = found
                .iter()
                .copied()
                .filter(|a| hosts.reaches(a.ip()))
                .collect();
            if open.is_empty()
                && let Some(first) = found.first()
            {
                return refuse(&mut client, refused, &host, Refusal::Internal(first.ip()));
            }
            open
        }
        Err(e) if direct => {
            return answer(
                &mut client,
                "502 Bad Gateway",
                &format!("RUNIX: cannot resolve {host}: {e}\n"),
            );
        }
        Err(_) => Vec::new(),
    };
    if connect_method {
        let mut server = match tunnel(&host, port, &addresses, upstream) {
            Ok(s) => s,
            Err(e) => {
                return answer(
                    &mut client,
                    "502 Bad Gateway",
                    &format!("RUNIX: cannot reach {host}:{port}: {e}\n"),
                );
            }
        };
        client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
        server.write_all(&request.rest)?;
        (carried.sent).fetch_add(request.rest.len() as u64, Ordering::Relaxed);
        splice(client, server, carried);
        return Ok(());
    }
    // Plain HTTP: to the host, or to the agent's proxy, as it came.
    let via = upstream.for_http(&host);
    let server = match via {
        Some(via) => connect_to(&via.address),
        None => connect_any(&addresses),
    };
    let mut server = match server {
        Ok(s) => s,
        Err(e) => {
            return answer(
                &mut client,
                "502 Bad Gateway",
                &format!("RUNIX: cannot reach {host}:{port}: {e}\n"),
            );
        }
    };
    let line_target = match via {
        Some(_) => request.target.clone(),
        None => {
            let after = &request.target["http://".len()..];
            match after.find(['/', '?']) {
                Some(i) if after[i..].starts_with('/') => after[i..].to_owned(),
                Some(i) => format!("/{}", &after[i..]),
                None => "/".to_owned(),
            }
        }
    };
    let mut head = format!("{} {line_target} {}\r\n", request.method, request.version);
    for header in &request.headers {
        let name = header.split(':').next().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
        {
            continue;
        }
        head.push_str(header);
        head.push_str("\r\n");
    }
    if let Some(auth) = via.and_then(|v| v.authorization.as_ref()) {
        head.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    head.push_str("\r\n");
    server.write_all(head.as_bytes())?;
    server.write_all(&request.rest)?;
    let sent = head.len() + request.rest.len();
    carried.sent.fetch_add(sent as u64, Ordering::Relaxed);
    splice(client, server, carried);
    Ok(())
}

/// A listener on the loopback of the network namespace of process `pid` (a container),
/// made from a thread of this process that goes there and back.
#[cfg(target_os = "linux")]
pub fn listen_in_namespace_of(pid: u32) -> Result<TcpListener, String> {
    let path = format!("/proc/{pid}/ns/net");
    std::thread::spawn(move || {
        let target = std::fs::File::open(&path).map_err(|e| format!("{path}: {e}"))?;
        linux::inside(&target, || {
            TcpListener::bind("127.0.0.1:0").map_err(|e| format!("cannot listen there: {e}"))
        })
    })
    .join()
    .unwrap_or_else(|_| Err("the thread that went there panicked".into()))
}

/// A new network namespace for a job, with its loopback up and a listener on it, made
/// from a thread of this process: the namespace, to join its commands to, and the
/// listener.
#[cfg(target_os = "linux")]
pub(crate) fn new_namespace() -> Result<(std::fs::File, TcpListener), String> {
    std::thread::spawn(linux::new_namespace)
        .join()
        .unwrap_or_else(|_| Err("the thread that made it panicked".into()))
}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use std::fs::File;
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;

    const NS: &str = "/proc/thread-self/ns/net";

    fn setns(file: &File) -> Result<(), String> {
        // SAFETY: setns only changes the namespace of this thread, to a valid file.
        if unsafe { libc::setns(file.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
            return Err(format!(
                "cannot enter its network namespace: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// Runs `f` with this thread in the namespace `target`, then back home.
    pub(super) fn inside<T>(
        target: &File,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let home = File::open(NS).map_err(|e| format!("{NS}: {e}"))?;
        setns(target)?;
        let result = f();
        setns(&home)?;
        result
    }

    /// Brings the loopback of this thread's namespace up. Only system calls: a process that
    /// has just been forked may do it too.
    pub(crate) fn loopback_up() -> std::io::Result<()> {
        // SAFETY: a socket only to ask the kernel; `request` is a valid ifreq naming
        // `lo`, and the socket is closed on every path.
        unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut request: libc::ifreq = std::mem::zeroed();
            for (to, from) in request.ifr_name.iter_mut().zip(b"lo") {
                *to = *from as libc::c_char;
            }
            let mut done = libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut request);
            if done >= 0 {
                request.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
                done = libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &request);
            }
            let error = std::io::Error::last_os_error();
            libc::close(fd);
            if done < 0 { Err(error) } else { Ok(()) }
        }
    }

    pub(super) fn new_namespace() -> Result<(File, TcpListener), String> {
        let home = File::open(NS).map_err(|e| format!("{NS}: {e}"))?;
        // SAFETY: unshare of the network namespace changes this thread only.
        if unsafe { libc::unshare(libc::CLONE_NEWNET) } != 0 {
            return Err(format!(
                "this agent may make no network namespace of its own ({})",
                std::io::Error::last_os_error()
            ));
        }
        let made = (|| {
            loopback_up().map_err(|e| format!("cannot bring the loopback up: {e}"))?;
            let namespace = File::open(NS).map_err(|e| format!("{NS}: {e}"))?;
            let listener = TcpListener::bind("127.0.0.1:0")
                .map_err(|e| format!("cannot listen on its loopback: {e}"))?;
            Ok((namespace, listener))
        })();
        setns(&home)?;
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(allow: &[&str], deny: &[&str]) -> Hosts {
        Hosts {
            allow: allow.iter().map(|s| (*s).to_owned()).collect(),
            deny: deny.iter().map(|s| (*s).to_owned()).collect(),
            internal: Vec::new(),
        }
    }

    #[test]
    fn the_inside_is_refused_but_what_the_agent_allows() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        for inner in [
            "127.0.0.1",
            "10.1.2.3",
            "172.20.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "fd00:ec2::254",
            "fe80::1",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
        ] {
            assert!(inside(ip(inner)), "{inner}");
        }
        for outer in [
            "140.82.112.3",
            "1.1.1.1",
            "2606:4700::1111",
            "64:ff9b::101:101",
        ] {
            assert!(!inside(ip(outer)), "{outer}");
        }
        let mut h = hosts(&["*.corp.example"], &[]);
        assert!(!h.reaches(ip("10.1.2.3")));
        assert!(h.reaches(ip("140.82.112.3")));
        h.internal = vec!["10.1.2.0/24".into(), "fd00::5".into()];
        assert!(h.reaches(ip("10.1.2.3")));
        assert!(!h.reaches(ip("10.1.3.3")));
        assert!(h.reaches(ip("fd00::5")));
        assert!(!h.reaches(ip("169.254.169.254")));
        assert_eq!(
            h.describe(),
            "*.corp.example; inside, only 10.1.2.0/24, fd00::5"
        );
    }

    #[test]
    fn a_host_is_allowed_by_name_or_by_domain_and_denied_first() {
        let h = hosts(
            &["github.com", "*.crates.io", "10.0.0.7"],
            &["gist.github.com"],
        );
        assert_eq!(h.check("github.com", 443), Ok(()));
        assert_eq!(h.check("GitHub.com.", 443), Ok(()));
        assert_eq!(h.check("static.crates.io", 443), Ok(()));
        assert_eq!(h.check("a.b.crates.io", 443), Ok(()));
        assert_eq!(h.check("10.0.0.7", 443), Ok(()));
        assert_eq!(h.check("crates.io", 443), Err(Refusal::NotAllowed));
        assert_eq!(h.check("evilcrates.io", 443), Err(Refusal::NotAllowed));
        assert_eq!(h.check("api.github.com", 443), Err(Refusal::NotAllowed));
        assert_eq!(
            h.check("github.com.evil.example", 443),
            Err(Refusal::NotAllowed)
        );

        let h = hosts(&["*.github.com"], &["gist.github.com"]);
        assert_eq!(h.check("api.github.com", 443), Ok(()));
        assert_eq!(h.check("gist.github.com", 443), Err(Refusal::Denied));
        assert_eq!(h.describe(), "*.github.com (not gist.github.com)");
        assert_eq!(
            hosts(&[], &[]).check("github.com", 443),
            Err(Refusal::NotAllowed)
        );
    }

    #[test]
    fn an_entry_may_name_one_port_only() {
        let h = hosts(
            &[
                "github.com:443",
                "*.example.org:8443",
                "api.example.org",
                "[2001:db8::7]:5432",
                "2001:db8::8",
                "192.0.2.7:22",
            ],
            &["old.example.org:8443", "api.example.org:25"],
        );
        assert_eq!(h.check("GitHub.com", 443), Ok(()));
        assert_eq!(h.check("github.com", 22), Err(Refusal::Port(22)));
        assert_eq!(h.check("a.example.org", 8443), Ok(()));
        assert_eq!(h.check("a.example.org", 443), Err(Refusal::Port(443)));
        assert_eq!(h.check("old.example.org", 8443), Err(Refusal::Denied));
        // Any port but the one denied.
        assert_eq!(h.check("api.example.org", 80), Ok(()));
        assert_eq!(h.check("api.example.org", 25), Err(Refusal::Denied));
        assert_eq!(h.check("2001:db8::7", 5432), Ok(()));
        assert_eq!(h.check("2001:db8::7", 80), Err(Refusal::Port(80)));
        assert_eq!(h.check("2001:db8::8", 80), Ok(()));
        assert_eq!(h.check("192.0.2.7", 22), Ok(()));
        assert_eq!(h.check("192.0.2.7", 23), Err(Refusal::Port(23)));
        assert_eq!(h.check("example.com", 443), Err(Refusal::NotAllowed));
    }

    #[test]
    fn an_authority_with_or_without_its_port() {
        assert_eq!(
            authority("github.com:443", 80),
            Some(("github.com".into(), 443))
        );
        assert_eq!(authority("github.com", 80), Some(("github.com".into(), 80)));
        assert_eq!(authority("[::1]:8080", 80), Some(("::1".into(), 8080)));
        assert_eq!(authority("[::1]", 80), Some(("::1".into(), 80)));
        assert_eq!(authority(":80", 80), None);
        assert_eq!(authority("a:b", 80), None);
    }

    #[test]
    fn the_agents_own_proxy_and_what_it_leaves_out() {
        let via = Via::parse("http://user:secret@proxy.local:3128/").unwrap();
        assert_eq!(via.address, "proxy.local:3128");
        assert_eq!(via.authorization.as_deref(), Some("Basic dXNlcjpzZWNyZXQ="));
        assert_eq!(Via::parse("proxy.local").unwrap().address, "proxy.local:80");
        assert!(Via::parse("socks5://proxy.local:1080").is_none());
        let upstream = Upstream {
            https: Some(via),
            http: None,
            no_proxy: vec![
                "internal.example".into(),
                ".corp".into(),
                "127.0.0.0/8".into(),
                "fd00::/8".into(),
            ],
        };
        assert!(upstream.for_tunnel("127.0.0.2").is_none());
        assert!(upstream.for_tunnel("128.0.0.1").is_some());
        assert!(upstream.for_tunnel("fd12::1").is_none());
        assert!(upstream.for_tunnel("fe80::1").is_some());
        assert!(upstream.for_tunnel("github.com").is_some());
        assert!(upstream.for_tunnel("internal.example").is_none());
        assert!(upstream.for_tunnel("git.internal.example").is_none());
        assert!(upstream.for_tunnel("build.corp").is_none());
        assert!(upstream.for_http("github.com").is_none());
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"a"), "YQ==");
    }
}
