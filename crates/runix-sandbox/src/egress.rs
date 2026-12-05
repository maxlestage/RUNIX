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
//! deny-list is refused even when the allow-list names it. Each host refused is said, once.
//!
//! When the agent itself goes through a proxy (`HTTPS_PROXY`, `HTTP_PROXY` in its
//! environment, `NO_PROXY` heeded), what is allowed goes through it too.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The hosts a job may reach, and those it may not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hosts {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

/// Why a host is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The allow-list does not name it.
    NotAllowed,
    /// The deny-list names it.
    Denied,
}

fn normal(host: &str) -> String {
    host.trim()
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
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
    /// Whether the job may reach `host`, and if not, why.
    pub fn check(&self, host: &str) -> Result<(), Refusal> {
        let host = normal(host);
        if self.deny.iter().any(|p| names(&normal(p), &host)) {
            Err(Refusal::Denied)
        } else if self.allow.iter().any(|p| names(&normal(p), &host)) {
            Ok(())
        } else {
            Err(Refusal::NotAllowed)
        }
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
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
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
        let upstream = Arc::new(Upstream::from_env());
        let thread = {
            let (stop, refused, hosts) = (stop.clone(), refused.clone(), hosts.clone());
            std::thread::Builder::new()
                .name("runix-egress".into())
                .spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((client, _)) => {
                                let (refused, hosts, upstream) =
                                    (refused.clone(), hosts.clone(), upstream.clone());
                                let _ = std::thread::Builder::new()
                                    .name("runix-egress-client".into())
                                    .spawn(move || {
                                        let _ = serve_one(client, &hosts, &upstream, &refused);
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
            stop,
            thread: Some(thread),
        })
    }

    /// Its port, on the loopback of the job.
    pub fn port(&self) -> u16 {
        self.port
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
                Refusal::Denied => format!("sandbox: network: {host} refused (in its deny-list)"),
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
        let n = stream.read(&mut chunk)?;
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
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for a in addresses {
        match TcpStream::connect_timeout(&a, WAIT) {
            Ok(s) => return Ok(s),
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

/// A tunnel to `host:port`, through the agent's proxy when it has one.
fn tunnel(host: &str, port: u16, upstream: &Upstream) -> io::Result<TcpStream> {
    let Some(via) = upstream.for_tunnel(host) else {
        return connect(host, port);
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

/// Copies both ways until both sides are done.
fn splice(a: TcpStream, b: TcpStream) {
    let (Ok(mut a_read), Ok(mut b_write)) = (a.try_clone(), b.try_clone()) else {
        return;
    };
    let forward = std::thread::spawn(move || {
        let _ = io::copy(&mut a_read, &mut b_write);
        let _ = b_write.shutdown(Shutdown::Write);
    });
    let (mut b_read, mut a_write) = (b, a);
    let _ = io::copy(&mut b_read, &mut a_write);
    let _ = a_write.shutdown(Shutdown::Write);
    let _ = forward.join();
}

fn serve_one(
    mut client: TcpStream,
    hosts: &Hosts,
    upstream: &Upstream,
    refused: &Mutex<Vec<(String, Refusal)>>,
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
    if let Err(why) = hosts.check(&host) {
        let host = normal(&host);
        if let Ok(mut r) = refused.lock()
            && !r.iter().any(|(h, _)| *h == host)
        {
            r.push((host.clone(), why));
        }
        let text = match why {
            Refusal::NotAllowed => format!(
                "RUNIX: {host} is not in the allow-list of this job (network: restricted)\n"
            ),
            Refusal::Denied => {
                format!("RUNIX: {host} is in the deny-list of this job (network: restricted)\n")
            }
        };
        return answer(&mut client, "403 Forbidden", &text);
    }
    if connect_method {
        let mut server = match tunnel(&host, port, upstream) {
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
        splice(client, server);
        return Ok(());
    }
    // Plain HTTP: to the host, or to the agent's proxy, as it came.
    let via = upstream.for_http(&host);
    let server = match via {
        Some(via) => connect_to(&via.address),
        None => connect(&host, port),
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
    splice(client, server);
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
mod linux {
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

    /// Brings the loopback of this thread's namespace up.
    fn loopback_up() -> Result<(), String> {
        let error = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        // SAFETY: a socket only to ask the kernel; `request` is a valid ifreq naming
        // `lo`, and the socket is closed on every path.
        unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
            if fd < 0 {
                return Err(error("no socket"));
            }
            let mut request: libc::ifreq = std::mem::zeroed();
            for (to, from) in request.ifr_name.iter_mut().zip(b"lo") {
                *to = *from as libc::c_char;
            }
            let result = if libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut request) < 0 {
                Err(error("cannot read the loopback"))
            } else {
                request.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
                if libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &request) < 0 {
                    Err(error("cannot bring the loopback up"))
                } else {
                    Ok(())
                }
            };
            libc::close(fd);
            result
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
            loopback_up()?;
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
        }
    }

    #[test]
    fn a_host_is_allowed_by_name_or_by_domain_and_denied_first() {
        let h = hosts(
            &["github.com", "*.crates.io", "10.0.0.7"],
            &["gist.github.com"],
        );
        assert_eq!(h.check("github.com"), Ok(()));
        assert_eq!(h.check("GitHub.com."), Ok(()));
        assert_eq!(h.check("static.crates.io"), Ok(()));
        assert_eq!(h.check("a.b.crates.io"), Ok(()));
        assert_eq!(h.check("10.0.0.7"), Ok(()));
        assert_eq!(h.check("crates.io"), Err(Refusal::NotAllowed));
        assert_eq!(h.check("evilcrates.io"), Err(Refusal::NotAllowed));
        assert_eq!(h.check("api.github.com"), Err(Refusal::NotAllowed));
        assert_eq!(h.check("github.com.evil.example"), Err(Refusal::NotAllowed));

        let h = hosts(&["*.github.com"], &["gist.github.com"]);
        assert_eq!(h.check("api.github.com"), Ok(()));
        assert_eq!(h.check("gist.github.com"), Err(Refusal::Denied));
        assert_eq!(h.describe(), "*.github.com (not gist.github.com)");
        assert_eq!(
            hosts(&[], &[]).check("github.com"),
            Err(Refusal::NotAllowed)
        );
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
