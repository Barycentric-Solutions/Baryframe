//! egress.py: opt-in web egress for one project VM. Off unless the user sets vm_egress to web.
//! A proxy listens on Windows loopback and the guest reaches it only through its own SSH tunnel. QEMU stays restricted and the
//! guest still has no default route or DNS. The proxy connects only to public addresses on ports 80 and 443.
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const PORTS: [u16; 2] = [80, 443];
pub const GUEST_PORT: u16 = 3128;
pub const ENV: &str = "export http_proxy=http://127.0.0.1:3128 https_proxy=http://127.0.0.1:3128 HTTP_PROXY=http://127.0.0.1:3128 HTTPS_PROXY=http://127.0.0.1:3128 no_proxy=127.0.0.1,localhost NO_PROXY=127.0.0.1,localhost; ";
const DENIED: &[u8] = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const FAILED: &[u8] = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

fn in4(ip: Ipv4Addr, net: [u8; 4], bits: u32) -> bool { let m = if bits == 0 { 0 } else { u32::MAX << (32 - bits) }; u32::from(ip) & m == u32::from(Ipv4Addr::from(net)) & m }
fn in6(ip: Ipv6Addr, net: &str, bits: u32) -> bool {
    let n: Ipv6Addr = net.parse().unwrap();
    let m = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
    u128::from(ip) & m == u128::from(n) & m
}
/// ipaddress: is_global and not is_multicast and not is_reserved.
pub fn public_v4(ip: Ipv4Addr) -> bool {
    let private: &[([u8; 4], u32)] = &[([0, 0, 0, 0], 8), ([10, 0, 0, 0], 8), ([127, 0, 0, 0], 8), ([169, 254, 0, 0], 16), ([172, 16, 0, 0], 12), ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24), ([192, 168, 0, 0], 16), ([198, 18, 0, 0], 15), ([198, 51, 100, 0], 24), ([203, 0, 113, 0], 24), ([240, 0, 0, 0], 4), ([255, 255, 255, 255], 32), ([100, 64, 0, 0], 10)];
    let exempt = in4(ip, [192, 0, 0, 9], 32) || in4(ip, [192, 0, 0, 10], 32);
    if private.iter().any(|(n, b)| in4(ip, *n, *b)) && !exempt { return false }
    !in4(ip, [224, 0, 0, 0], 4) && !in4(ip, [240, 0, 0, 0], 4)
}
pub fn public_v6(ip: Ipv6Addr) -> bool {
    let private: &[(&str, u32)] = &[("::1", 128), ("::", 128), ("::ffff:0:0", 96), ("64:ff9b:1::", 48), ("100::", 64), ("2001::", 23), ("2001:db8::", 32), ("2002::", 16),
        ("3fff::", 20), ("fc00::", 7), ("fe80::", 10)];
    let exempt: &[(&str, u32)] = &[("2001:1::1", 128), ("2001:1::2", 128), ("2001:3::", 32), ("2001:4:112::", 48), ("2001:20::", 28), ("2001:30::", 28)];
    if private.iter().any(|(n, b)| in6(ip, n, *b)) && !exempt.iter().any(|(n, b)| in6(ip, n, *b)) { return false }
    let reserved: &[(&str, u32)] = &[("::", 8), ("100::", 8), ("200::", 7), ("400::", 6), ("800::", 5), ("1000::", 4), ("4000::", 3), ("6000::", 3), ("8000::", 3),
        ("a000::", 3), ("c000::", 3), ("e000::", 4), ("f000::", 5), ("f800::", 6), ("fe00::", 9)];
    !in6(ip, "ff00::", 8) && !reserved.iter().any(|(n, b)| in6(ip, n, *b))
}
/// Public internet addresses for host. The caller connects to these, so a later DNS answer cannot redirect it.
pub fn public(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let refuse = || std::io::Error::other("Destination is not on the public internet.");
    if host.is_empty() || host.contains('%') { return Err(refuse()) }
    let mut found = vec![];
    for a in (host, port).to_socket_addrs()? {
        let ok = match a {
            SocketAddr::V4(v) => public_v4(*v.ip()),
            SocketAddr::V6(v) => {
                if v.scope_id() != 0 { continue }
                let ip = *v.ip();
                if let Some(m) = ip.to_ipv4_mapped() { public_v4(m) }
                else if in6(ip, "2002::", 16) || in6(ip, "2001::", 32) || in6(ip, "64:ff9b::", 96) || in6(ip, "64:ff9b:1::", 48) { false }
                else { public_v6(ip) }
            }
        };
        if ok { found.push(a) }
    }
    if found.is_empty() { Err(refuse()) } else { Ok(found) }
}
/// egress.relay: bytes both ways until one side closes, or until neither has sent anything for five minutes.
pub fn relay(a: TcpStream, b: TcpStream) { relay_until(a, b, Duration::from_secs(300)) }
fn relay_until(a: TcpStream, b: TcpStream, quiet: Duration) {
    // When either side last sent something. A download keeps the connection open however long the client says nothing.
    let last = Arc::new(Mutex::new(Instant::now()));
    let pipe = |mut from: TcpStream, mut to: TcpStream| { let last = last.clone(); thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        loop {
            let left = quiet.saturating_sub(last.lock().unwrap().elapsed());
            if left.is_zero() { break }
            let _ = from.set_read_timeout(Some(left));
            // peek() first: a read that times out may lose what arrives at that moment on Windows, and a peek takes nothing.
            match from.peek(&mut [0]) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => continue,
                Err(_) => break,
            }
            match from.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => if to.write_all(&buf[..n]).is_err() { break } }
            *last.lock().unwrap() = Instant::now();
        }
        let _ = from.shutdown(Shutdown::Both); let _ = to.shutdown(Shutdown::Both);
    }) };
    let (Ok(a2), Ok(b2)) = (a.try_clone(), b.try_clone()) else { return };
    let t = pipe(a, b2);
    let u = pipe(b, a2);
    let _ = t.join(); let _ = u.join();
}
/// urllib.parse.urlsplit for an absolute http URL: (hostname lowercased, port, path?query). None where urlsplit would fail or differ.
pub fn split_http(target: &str) -> Option<(String, Option<u16>, String)> {
    let (scheme, rest) = target.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") { return None }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, tail) = rest.split_at(end);
    let hostport = netloc.rsplit_once('@').map_or(netloc, |x| x.1);
    let (host, port) = if let Some(r) = hostport.strip_prefix('[') { let (h, after) = r.split_once(']')?; (h.to_string(), after.strip_prefix(':')) }
        else { match hostport.rsplit_once(':') { Some((h, p)) => (h.to_string(), Some(p)), None => (hostport.to_string(), None) } };
    let port = match port { Some("") | None => None, Some(p) => { let n: u32 = p.parse().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit()))?; if n > 65535 { return None } Some(n as u16) } };
    if host.is_empty() { return None }
    let tail = tail.split('#').next().unwrap_or("");
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    Some((host.to_lowercase(), port, format!("{}{}", if path.is_empty() { "/" } else { path }, if query.is_empty() { String::new() } else { format!("?{query}") })))
}
fn bad() -> std::io::Error { std::io::Error::other("bad request") }
/// The first request on one guest connection: where to connect and what to send first (empty for CONNECT).
fn request(c: &mut TcpStream) -> std::io::Result<(String, Vec<SocketAddr>, Vec<u8>)> {
    let mut buf: Vec<u8> = vec![];
    let mut chunk = [0u8; 8192];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = c.read(&mut chunk)?;
        if n == 0 || buf.len() > 65536 { return Err(bad()) }
        buf.extend_from_slice(&chunk[..n]);
    }
    let at = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let (head, rest) = (&buf[..at], &buf[at + 4..]);
    let text: String = head.iter().map(|&b| b as char).collect();
    let lines: Vec<&str> = text.split("\r\n").collect();
    if lines.iter().any(|l| l.contains(['\r', '\n', '\0'])) { return Err(bad()) }
    let parts: Vec<&str> = lines[0].split(' ').collect();
    if parts.len() != 3 { return Err(bad()) }
    let (method, target, version) = (parts[0], parts[1], parts[2]);
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) || !["HTTP/1.0", "HTTP/1.1"].contains(&version) { return Err(bad()) }
    if lines[1..].iter().any(|l| match l.split_once(':') { None => true, Some((n, _)) => n.is_empty() || n.chars().any(char::is_whitespace) }) { return Err(bad()) }
    let (host, port, first);
    if method == "CONNECT" {
        if !rest.is_empty() { return Err(bad()) }
        let (h, p) = target.rsplit_once(':').ok_or_else(bad)?;
        if h.is_empty() || p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) { return Err(bad()) }
        host = h.to_string(); port = p.parse::<u32>().map_err(|_| bad())?; first = vec![];
    } else {
        let (h, p, path) = split_http(target).ok_or_else(bad)?;
        let (mut cl, mut keep) = (vec![], vec![]);
        for x in &lines[1..] {
            let (name, val) = x.split_once(':').unwrap();
            let l = name.to_lowercase();
            if l == "transfer-encoding" { return Err(bad()) }
            if l == "content-length" { cl.push(val.trim().to_string()) }
            if l == "host" || l == "connection" || l.starts_with("proxy-") { continue }
            keep.push(x.to_string());
        }
        if cl.len() > 1 || cl.first().is_some_and(|v| v.is_empty() || v.len() > 10 || !v.bytes().all(|b| b.is_ascii_digit())) { return Err(bad()) }
        let n: usize = cl.first().map_or(0, |v| v.parse().unwrap_or(usize::MAX));
        if rest.len() > n { return Err(bad()) }
        let port_n = p.unwrap_or(80);
        let mut hh = if h.contains(':') { format!("[{h}]") } else { h.clone() };
        if port_n != 80 { hh = format!("{hh}:{port_n}") }
        let mut lines = vec![format!("{method} {path} HTTP/1.1"), format!("Host: {hh}")];
        lines.extend(keep); lines.push("Connection: close".into()); lines.push(String::new()); lines.push(String::new());
        let mut f: Vec<u8> = lines.join("\r\n").chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect();
        f.extend_from_slice(rest);
        host = h; port = port_n as u32; first = f;
    }
    if port > 65535 || !PORTS.contains(&(port as u16)) { return Err(bad()) }
    let choices = public(host.trim_matches(['[', ']']), port as u16)?;
    Ok((method.to_string(), choices, first))
}
fn handle(mut c: TcpStream) {
    let _ = c.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = c.set_write_timeout(Some(Duration::from_secs(30)));
    let Ok((method, choices, first)) = request(&mut c) else { let _ = c.write_all(DENIED); return };
    let up = choices.iter().find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(20)).ok());
    let Some(mut up) = up else { let _ = c.write_all(FAILED); return };
    let _ = c.set_read_timeout(None); let _ = c.set_write_timeout(None);
    let ok = if method == "CONNECT" { c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").is_ok() } else { up.write_all(&first).is_ok() };
    if ok { relay(c, up) }
}
/// A loopback server whose accept loop runs on its own thread until stop().
pub struct Server { pub port: u16, done: Arc<AtomicBool>, worker: Option<thread::JoinHandle<()>> }
pub fn serve(listener: TcpListener, handler: Arc<dyn Fn(TcpStream) + Send + Sync>) -> std::io::Result<Server> {
    let port = listener.local_addr()?.port();
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let worker = thread::spawn(move || {
        for c in listener.incoming() {
            if d.load(Ordering::SeqCst) { break }
            let Ok(c) = c else { continue };
            let h = handler.clone();
            thread::spawn(move || h(c));
        }
    });
    Ok(Server { port, done, worker: Some(worker) })
}
impl Server {
    pub fn stop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.port)), Duration::from_secs(2));
        if let Some(w) = self.worker.take() { let _ = w.join(); }
    }
}
impl Drop for Server { fn drop(&mut self) { if self.worker.is_some() { self.stop() } } }
/// Start a proxy on a free Windows loopback port.
pub fn start() -> std::io::Result<Server> { serve(TcpListener::bind("127.0.0.1:0")?, Arc::new(handle)) }

#[cfg(test)]
mod tests {
    use super::*;

    /// test_policy.py::test_egress_proxy_refuses_private_targets
    #[test]
    fn test_egress_proxy_refuses_private_targets() {
        for host in ["127.0.0.1", "localhost", "10.0.2.2", "192.168.1.1", "169.254.169.254", "::1"] {
            assert!(public(host, 443).is_err(), "{host}");
        }
        let mut server = start().unwrap();
        for request in [&b"CONNECT 127.0.0.1:443 HTTP/1.1\r\n\r\n"[..], b"CONNECT example.com:22 HTTP/1.1\r\n\r\n", b"GET http://127.0.0.1/ HTTP/1.1\r\n\r\n"] {
            let mut c = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            c.write_all(request).unwrap();
            let mut got = [0u8; 64];
            let n = c.read(&mut got).unwrap();
            assert!(got[..n].starts_with(b"HTTP/1.1 403"), "{}", String::from_utf8_lossy(request));
        }
        server.stop();
    }

    /// test_regressions.py::test_public_addresses. The Python test feeds these through a patched resolver;
    /// here the same addresses are given as literals, so nothing is looked up.
    #[test]
    fn test_public_addresses() {
        for addr in ["64:ff9b::127.0.0.1", "64:ff9b::169.254.169.254", "64:ff9b::10.0.0.1", "64:ff9b:1::1", "::ffff:127.0.0.1"] {
            assert!(public(addr, 443).is_err(), "{addr}");
        }
        for addr in ["93.184.216.34", "2606:2800:220:1::1"] {
            assert!(public(addr, 443).is_ok_and(|found| found.len() == 1), "{addr}");
        }
    }

    /// Two ends of one loopback connection. A read that never ends fails the test instead of hanging it.
    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        near.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        (near, listener.accept().unwrap().0)
    }
    /// egress.relay's limit is on silence in both directions. A download keeps its connection however long the client only
    /// listens, and the end of it reaches the client.
    #[test]
    fn a_one_way_transfer_outlasts_the_quiet_limit() {
        let ((mut client, a), (mut site, b)) = (pair(), pair());
        let quiet = Duration::from_millis(700);
        let relay = thread::spawn(move || relay_until(a, b, quiet));
        let began = Instant::now();
        let sender = thread::spawn(move || for n in 0..30u8 { site.write_all(&[n]).unwrap(); thread::sleep(Duration::from_millis(60)) });
        let mut got = vec![];
        client.read_to_end(&mut got).unwrap();
        assert_eq!(got, (0..30).collect::<Vec<u8>>());
        assert!(began.elapsed() > quiet * 2, "{:?}", began.elapsed());
        sender.join().unwrap(); relay.join().unwrap();
    }
    #[test]
    fn a_connection_nobody_uses_is_closed() {
        let ((mut client, a), (mut site, b)) = (pair(), pair());
        let quiet = Duration::from_millis(300);
        let began = Instant::now();
        let relay = thread::spawn(move || relay_until(a, b, quiet));
        client.write_all(b"hi").unwrap();
        let mut got = [0; 2];
        site.read_exact(&mut got).unwrap();
        assert_eq!((&got, client.read(&mut [0]).unwrap(), site.read(&mut [0]).unwrap()), (b"hi", 0, 0));
        assert!(began.elapsed() >= quiet, "{:?}", began.elapsed());
        relay.join().unwrap();
    }
}
