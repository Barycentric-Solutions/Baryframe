//! remote.py: opt-in remote control on Windows loopback, for use behind a tunnel such as Cloudflare. Off unless remote_port is set.
//! The server binds 127.0.0.1 only, so it opens nothing to the network by itself. Every API request needs the access token.
//! A remote client can read the open chat, send a prompt, stop a turn, switch chats and manage wake timers. It cannot change
//! settings, keys, VM isolation or evidence: the app refuses those commands.
use crate::profile::Seal;
use serde_json::{json, Value as V};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const TOKEN: &str = "remote.dpapi";
pub const BODY: usize = 256 * 1024;   // Largest request body in bytes.
pub const MISSES: usize = 10;         // Wrong tokens allowed per minute before every request is refused for a while.
pub const PAGE: &str = include_str!("assets/remote_page.html");
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'";

/// secrets.token_urlsafe(n)
fn token_urlsafe(n: usize) -> String {
    let hex = crate::token_hex(n);
    let bytes: Vec<u8> = (0..n).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex")).collect();
    crate::b64(&bytes).trim_end_matches('=').replace('+', "-").replace('/', "_")
}
/// The access token, sealed for this Windows account like the API keys. Made on first use.
pub fn token(data: &Path, seal: &dyn Seal, new: bool) -> std::io::Result<String> {
    let path = data.join(TOKEN);
    if path.exists() && !new {
        if let Some(held) = std::fs::read(&path).ok().and_then(|b| seal.unprotect(&b).ok()).and_then(|b| String::from_utf8(b).ok()) { return Ok(held) }
    }
    let value = token_urlsafe(32);
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, seal.protect(value.as_bytes())?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(value)
}

/// act(name, args) runs one action in the app and returns (HTTP status, JSON body). None when the app did not answer in time.
pub type Act = Arc<dyn Fn(&str, Vec<V>) -> Option<(u16, V)> + Send + Sync>;
struct Shared { token: Mutex<String>, misses: Mutex<Vec<Instant>>, act: Act }
pub struct Server { inner: crate::egress::Server, shared: Arc<Shared> }
impl Server {
    pub fn port(&self) -> u16 { self.inner.port }
    pub fn set_token(&self, secret: String) { *self.shared.token.lock().unwrap() = secret }
    pub fn stop(&mut self) { self.inner.stop() }
}
/// Serve on 127.0.0.1:port.
pub fn start(port: u16, secret: String, act: Act) -> std::io::Result<Server> {
    let shared = Arc::new(Shared { token: Mutex::new(secret), misses: Mutex::new(vec![]), act });
    let s = shared.clone();
    let inner = crate::egress::serve(TcpListener::bind(("127.0.0.1", port))?, Arc::new(move |c| handle(&s, c)))?;
    Ok(Server { inner, shared })
}

type Fields = Vec<(String, String)>;
/// str.strip(): Python also counts the four ASCII separators as spaces.
fn strip(t: &str) -> &str { t.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)) }
fn first<'a>(h: &'a Fields, k: &str) -> Option<&'a str> { h.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()) }
fn all<'a>(h: &'a Fields, k: &str) -> Vec<&'a str> { h.iter().filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str()).collect() }
/// The header lines as Python's http.server reads them (email.parser): a line ends at CR, LF or CRLF, a line that starts
/// with a space or tab continues the header before it, and the first line that is not a header ends the list.
fn fields(block: &str) -> Fields {
    let mut lines: Vec<&str> = vec![];
    let (bytes, mut from, mut i) = (block.as_bytes(), 0, 0);
    while i < bytes.len() {
        let end = match bytes[i] { b'\r' if bytes.get(i + 1) == Some(&b'\n') => i + 2, b'\r' | b'\n' => i + 1, _ => { i += 1; continue } };
        lines.push(&block[from..end]); from = end; i = end;
    }
    if from < bytes.len() { lines.push(&block[from..]) }
    let mut out: Fields = vec![];
    let mut open = false;
    for line in lines {
        if line.starts_with([' ', '\t']) {
            if open { out.last_mut().expect("an open header").1.push_str(line) }
            continue
        }
        let colon = line.find(':').filter(|&c| line[..c].chars().all(|ch| ('\x21'..='\x7e').contains(&ch)));
        let envelope = line.starts_with("From ");
        if colon.is_none() && !envelope { break }
        open = false;
        let Some(c) = colon.filter(|&c| c > 0 && !envelope) else { continue };
        out.push((line[..c].to_string(), line[c + 1..].trim_start_matches([' ', '\t']).to_string()));
        open = true;
    }
    for (_, v) in &mut out { let n = v.trim_end_matches(['\r', '\n']).len(); v.truncate(n) }
    out
}
/// urllib.parse.unquote
fn unquote(t: &str) -> String {
    let (b, mut out, mut i) = (t.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            out.push(u8::from_str_radix(&t[i + 1..i + 3], 16).expect("hex")); i += 3;
        } else { out.push(b[i]); i += 1 }
    }
    String::from_utf8_lossy(&out).into_owned()
}
/// max(0, int(parse_qs(query).get('after', ['0'])[0])). None where int() raises.
fn after(query: &str) -> Option<u64> {
    let found = query.split('&').filter_map(|pair| pair.split_once('=')).filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (unquote(&k.replace('+', " ")), unquote(&v.replace('+', " ")))).find(|(k, _)| k == "after");
    let n = crate::prefs::py_int(found.as_ref().map_or("0", |(_, v)| v.as_str()))?;
    Some(n.max(0) as u64)
}
/// hmac.compare_digest
fn same(a: &[u8], b: &[u8]) -> bool { a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0 }
fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK", 400 => "Bad Request", 401 => "Unauthorized", 403 => "Forbidden", 404 => "Not Found", 409 => "Conflict", 411 => "Length Required",
        413 => "Request Entity Too Large", 414 => "Request-URI Too Long", 429 => "Too Many Requests", 431 => "Request Header Fields Too Large",
        500 => "Internal Server Error", 501 => "Not Implemented", 503 => "Service Unavailable", 505 => "HTTP Version Not Supported", _ => "",
    }
}
/// email.utils.formatdate(usegmt=True)
pub(crate) fn date() -> String {
    let t = crate::unix() as i64;
    let at = crate::stamp(t, ' ', "");
    let day = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][t.div_euclid(86400).rem_euclid(7) as usize];
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][at[5..7].parse::<usize>().map_or(0, |m| (m + 11) % 12)];
    format!("{day}, {} {month} {} {} GMT", &at[8..10], &at[..4], &at[11..])
}

/// One client connection (Handler). HTTP/1.1 with keep-alive; close says whether this reply is the connection's last.
struct Conn<'a> { s: &'a Shared, out: TcpStream, close: bool, bare: bool }
fn handle(s: &Shared, c: TcpStream) {
    let _ = c.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = c.set_write_timeout(Some(Duration::from_secs(30)));
    let Ok(out) = c.try_clone() else { return };
    let mut r = BufReader::new(c);
    let mut conn = Conn { s, out, close: true, bare: false };
    loop {
        conn.close = true; conn.bare = false;
        conn.one(&mut r);
        if conn.close { break }
    }
    let _ = conn.out.shutdown(Shutdown::Write);
}
impl Conn<'_> {
    fn send(&mut self, code: u16, data: &[u8], kind: &str, close: bool) {
        if close { self.close = true }
        let mut all = vec![];
        // An HTTP/0.9 request gets the body alone, as http.server answers it.
        if !self.bare {
            let mut head = format!("HTTP/1.1 {code} {}\r\nServer: FreeHand \r\nDate: {}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
                X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n", reason(code), date(), data.len());
            if self.close { head += "Connection: close\r\n" }
            if kind == "text/html" { head += &format!("Content-Security-Policy: {CSP}\r\n") }
            all = (head + "\r\n").into_bytes();
        }
        all.extend_from_slice(data);
        if self.out.write_all(&all).is_err() { self.close = true }
    }
    fn reply(&mut self, code: u16, body: &V) { self.send(code, crate::dumps(body).as_bytes(), "application/json", false) }
    fn refuse(&mut self, code: u16, text: &str, close: bool) { self.send(code, crate::dumps(&json!({"error": text})).as_bytes(), "application/json", close) }
    /// http.server's own answer to a request it cannot read. The status is Python's; the page is shorter than the standard library's.
    fn error(&mut self, code: u16) {
        self.close = true;
        let page = format!("<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        \
            <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {}.</p>\n    </body>\n</html>\n", reason(code));
        let head = if self.bare { String::new() } else {
            format!("HTTP/1.1 {code} {}\r\nServer: FreeHand \r\nDate: {}\r\nConnection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n", reason(code), date(), page.len())
        };
        let _ = self.out.write_all((head + &page).as_bytes());
    }
    fn allowed(&mut self, h: &Fields) -> bool {
        let given = first(h, "Authorization").unwrap_or("");
        let token = self.s.token.lock().unwrap().clone();
        let ok = given.strip_prefix("Bearer ").is_some_and(|t| same(strip(t).as_bytes(), token.as_bytes()));
        let locked = {
            let mut misses = self.s.misses.lock().unwrap();
            let now = Instant::now();
            misses.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
            let locked = misses.len() >= MISSES;
            if !locked && !ok { misses.push(now) }
            locked
        };
        if locked { self.refuse(429, "Too many wrong tokens. Wait a minute.", false); return false }
        if ok { return true }
        self.refuse(401, "Access token required.", false);
        false
    }
    fn ask(&mut self, name: &str, args: Vec<V>) {
        match (self.s.act)(name, args) { Some((code, body)) => self.reply(code, &body), None => self.refuse(503, "FreeHand did not answer in time.", false) }
    }
    /// handle_one_request: read one request and answer it.
    fn one(&mut self, r: &mut BufReader<TcpStream>) {
        let mut line = vec![];
        if r.by_ref().take(65537).read_until(b'\n', &mut line).is_err() || line.is_empty() { return }
        if line.len() > 65536 { return self.error(414) }
        let text: String = line.iter().map(|&b| b as char).collect();
        let words: Vec<&str> = text.trim_end_matches(['\r', '\n']).split_whitespace().collect();
        if words.is_empty() { return }
        let mut modern = false;
        if words.len() >= 3 {
            let parts: Vec<&str> = words[words.len() - 1].strip_prefix("HTTP/").map(|v| v.split('.').collect()).unwrap_or_default();
            if parts.len() != 2 || parts.iter().any(|p| p.is_empty() || p.len() > 10 || !p.bytes().all(|b| b.is_ascii_digit())) { return self.error(400) }
            let version: (u64, u64) = (parts[0].parse().unwrap_or(u64::MAX), parts[1].parse().unwrap_or(u64::MAX));
            modern = version >= (1, 1);
            if modern { self.close = false }
            if version >= (2, 0) { return self.error(505) }
        }
        if !(2..=3).contains(&words.len()) { return self.error(400) }
        let (command, mut target) = (words[0], words[1].to_string());
        if words.len() == 2 {
            self.bare = true;
            if command != "GET" { return self.error(400) }
        }
        if target.starts_with("//") { target = format!("/{}", target.trim_start_matches('/')) }
        let (mut block, mut count) = (String::new(), 0);
        loop {
            let mut l = vec![];
            if r.by_ref().take(65537).read_until(b'\n', &mut l).is_err() { self.close = true; return }
            count += 1;
            if l.len() > 65536 || count > 100 { return self.error(431) }
            let end = matches!(l.as_slice(), b"\r\n" | b"\n" | b"");
            block.extend(l.iter().map(|&b| b as char));
            if end { break }
        }
        let h = fields(&block);
        match first(&h, "Connection").unwrap_or("").to_lowercase().as_str() { "close" => self.close = true, "keep-alive" => self.close = false, _ => {} }
        if modern && first(&h, "Expect").unwrap_or("").to_lowercase() == "100-continue" && self.out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() { self.close = true; return }
        match command { "GET" => self.get(&target, &h), "POST" => self.post(&target, &h, r), _ => self.error(501) }
    }
    fn get(&mut self, target: &str, h: &Fields) {
        if first(h, "Transfer-Encoding").is_some() { return self.refuse(411, "Content-Length required.", true) }
        let lengths = all(h, "Content-Length");
        if !lengths.is_empty() && (lengths.len() != 1 || strip(lengths[0]) != "0") { return self.refuse(400, "GET requests cannot have a body.", true) }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if path == "/" { return self.send(200, PAGE.as_bytes(), "text/html", false) }
        if !path.starts_with("/api/") { return self.refuse(404, "Not found.", false) }
        if !self.allowed(h) { return }
        if path == "/api/state" { return self.ask("state", vec![]) }
        if path == "/api/events" {
            let Some(n) = after(query) else { return self.refuse(400, "after must be a number.", false) };
            return self.ask("events", vec![json!(n)])
        }
        self.refuse(404, "Not found.", false)
    }
    fn post(&mut self, target: &str, h: &Fields, r: &mut BufReader<TcpStream>) {
        if first(h, "Transfer-Encoding").is_some() { return self.refuse(411, "Content-Length required.", true) }
        let lengths = all(h, "Content-Length");
        if lengths.len() > 1 { return self.refuse(400, "Invalid Content-Length.", true) }
        let n: usize = match lengths.first().map(|v| strip(v)) {
            None => 0,
            Some(cl) if !cl.is_empty() && cl.len() <= 10 && cl.bytes().all(|b| b.is_ascii_digit()) => cl.parse().unwrap_or(usize::MAX),
            Some(_) => return self.refuse(400, "Invalid Content-Length.", true),
        };
        let path = target.split_once('?').map_or(target, |x| x.0);
        // Read small bodies before refusing so Windows does not reset the socket. Close whenever the body was not fully read.
        let raw = if n <= BODY {
            let (mut raw, mut got) = (vec![0u8; n], 0);
            while got < n {
                match r.read(&mut raw[got..]) {
                    Ok(0) => break,
                    Ok(k) => got += k,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => { self.close = true; return }
                }
            }
            if got < n { return self.refuse(400, "Incomplete request body.", true) }
            Some(raw)
        } else { self.close = true; None };
        if !["/api/send", "/api/stop", "/api/open"].contains(&path) { return self.refuse(404, "Not found.", false) }
        if !self.allowed(h) { return }
        let Some(raw) = raw else { return self.refuse(413, "Request too large.", true) };
        let text = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        let data = match serde_json::from_slice::<V>(if raw.is_empty() { b"{}" } else { text }) { Ok(V::Object(m)) => m, _ => return self.refuse(400, "Send one JSON object.", false) };
        let arg = |k: &str| data.get(k).cloned().unwrap_or(V::Null);
        match path {
            "/api/send" => self.ask("send", vec![arg("text")]),
            "/api/stop" => self.ask("stop", vec![]),
            _ => self.ask("open", vec![arg("project"), arg("chat")]),
        }
    }
}

/// Local remote/token console command.
pub fn admin(data: &Path, seal: &dyn Seal, server: Option<&Server>, port: i64, args: &[String]) -> std::io::Result<String> {
    if args.first().is_some_and(|a| a == "token") && (args.len() == 1 || args[1..] == ["new"]) {
        if args.len() > 1 {
            let secret = token(data, seal, true)?;
            if let Some(s) = server { s.set_token(secret.clone()) }
            return Ok(format!("New access token. Anything using the old one is signed out.\n{secret}"))
        }
        return Ok(format!("Access token. Anyone who has it can drive FreeHand through the remote port.\n{}", token(data, seal, false)?))
    }
    if !args.is_empty() { return Ok("Type remote, remote token or remote token new.".into()) }
    if port == 0 { return Ok("Remote control is off. Turn it on with: set remote_port 8765 (or another free port from 1024 to 65535).".into()) }
    if server.is_none() { return Ok(format!("Remote control could not start on port {port}. Another program may be using it. Choose a different remote_port.")) }
    Ok(format!("Remote control is listening on http://127.0.0.1:{port} on this PC only. It needs the access token: type remote token.\n\
        To reach it from elsewhere, point a tunnel at that address, such as: cloudflared tunnel --url http://127.0.0.1:{port}\n\
        A remote client can read the open chat, send prompts, stop a turn, switch chats and manage timers. It cannot change settings."))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Calls = Arc<Mutex<Vec<(String, Vec<V>)>>>;
    fn server(secret: &str) -> (Server, Calls) {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let act: Act = Arc::new(move |name, args| { seen.lock().unwrap().push((name.to_string(), args)); Some((200, json!({"ok": true}))) });
        (start(0, secret.to_string(), act).unwrap(), calls)
    }
    /// Everything the server sends back on one connection, until it closes.
    fn exchange(port: u16, raw: &[u8]) -> Vec<u8> {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(raw).unwrap();
        let mut got = vec![];
        let _ = c.read_to_end(&mut got);
        got
    }
    fn count(hay: &[u8], needle: &[u8]) -> usize { hay.windows(needle.len()).filter(|w| *w == needle).count() }
    /// One reply on a connection that stays open: (status, headers in lower case, body).
    fn response(r: &mut BufReader<TcpStream>) -> (u16, String, Vec<u8>) {
        let (mut head, mut n) = (String::new(), 0);
        loop {
            let mut line = String::new();
            assert!(r.read_line(&mut line).unwrap() > 0, "the connection closed early");
            if line == "\r\n" { break }
            if let Some(v) = line.to_lowercase().strip_prefix("content-length:") { n = v.trim().parse().unwrap() }
            head += &line.to_lowercase();
        }
        let mut body = vec![0u8; n];
        r.read_exact(&mut body).unwrap();
        (head[9..12].parse().unwrap(), head, body)
    }

    /// test_schedule.py::test_remote_framing_closes_unread_bodies
    #[test]
    fn test_remote_framing_closes_unread_bodies() {
        let secret = "synthetic-remote-token-0123456789";
        let (mut srv, calls) = server(secret);
        let port = srv.port();
        let smuggled = format!("POST /api/send HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\nContent-Length: 14\r\n\r\n{{\"text\":\"pwn\"}}");
        let signed = format!("Host: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n");
        let cases = [
            ("chunked POST", "411", format!("POST /api/send HTTP/1.1\r\n{signed}Transfer-Encoding: chunked\r\n\r\n")),
            ("oversized authed POST", "413", format!("POST /api/send HTTP/1.1\r\n{signed}Content-Length: {}\r\n\r\n", BODY + 100)),
            ("oversized unauthed POST", "401", format!("POST /api/send HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n", BODY + 100)),
            ("duplicate Content-Length", "400", format!("POST /api/send HTTP/1.1\r\n{signed}Content-Length: 2\r\nContent-Length: 2\r\n\r\n{{}}")),
            ("negative Content-Length", "400", format!("POST /api/send HTTP/1.1\r\n{signed}Content-Length: -1\r\n\r\n")),
            ("chunked GET", "411", format!("GET /api/state HTTP/1.1\r\n{signed}Transfer-Encoding: chunked\r\n\r\n")),
            ("GET with body", "400", format!("GET /api/state HTTP/1.1\r\n{signed}Content-Length: 5\r\n\r\nhello")),
        ];
        for (label, code, payload) in cases {
            let reply = exchange(port, format!("{payload}{smuggled}").as_bytes());
            assert!(reply.starts_with(format!("HTTP/1.1 {code} ").as_bytes()), "{label}: {}", String::from_utf8_lossy(&reply[..reply.len().min(80)]));
            assert!(reply.to_ascii_lowercase().windows(17).any(|w| w == b"connection: close"), "{label}");
            assert_eq!(count(&reply, b"HTTP/1.1 "), 1, "{label}");
        }
        assert!(calls.lock().unwrap().is_empty());
        // Clean requests still reuse an HTTP/1.1 keep-alive connection.
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut r = BufReader::new(c.try_clone().unwrap());
        c.write_all(format!("GET /api/state HTTP/1.1\r\n{signed}\r\n").as_bytes()).unwrap();
        let one = response(&mut r);
        c.write_all(format!("POST /api/send HTTP/1.1\r\n{signed}Content-Length: 13\r\n\r\n{{\"text\":\"ok\"}}").as_bytes()).unwrap();
        let two = response(&mut r);
        assert_eq!((one.0, two.0), (200, 200));
        assert!(!one.1.contains("connection: close") && !two.1.contains("connection: close"));
        assert_eq!(two.2, b"{\"ok\": true}");
        assert_eq!(*calls.lock().unwrap(), vec![("state".to_string(), vec![]), ("send".to_string(), vec![json!("ok")])]);
        srv.stop();
    }

    /// test_redteam.py::test_remote_rejects_duplicate_transfer_encoding_smuggling
    #[test]
    fn test_remote_rejects_duplicate_transfer_encoding_smuggling() {
        let (mut srv, calls) = server("secret-token-123");
        let smuggle = b"POST /api/stop HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-token-123\r\nTransfer-Encoding: \r\nTransfer-Encoding: chunked\r\n\r\n\
            GET /api/state HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-token-123\r\nConnection: close\r\n\r\n";
        let reply = exchange(srv.port(), smuggle);
        assert!(reply.starts_with(b"HTTP/1.1 411 "), "{}", String::from_utf8_lossy(&reply[..reply.len().min(120)]));
        assert_eq!(count(&reply, b"HTTP/1.1 "), 1);
        assert!(calls.lock().unwrap().is_empty());
        srv.stop();
    }

    /// The token and lockout half of test_schedule.py::test_remote_port, at the server: the page needs no token and holds none,
    /// a wrong or missing token is refused, a new token signs the old one out, and ten misses lock out even the right one.
    #[test]
    fn test_remote_token_and_lockout() {
        let (mut srv, calls) = server("first-synthetic-token");
        let port = srv.port();
        let ask = |method: &str, path: &str, token: &str, body: &str| -> (u16, String) {
            let auth = if token.is_empty() { String::new() } else { format!("Authorization: Bearer {token}\r\n") };
            let length = if method == "POST" { format!("Content-Length: {}\r\n", body.len()) } else { String::new() };
            let reply = exchange(port, format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}{length}Connection: close\r\n\r\n{body}").as_bytes());
            let text = String::from_utf8_lossy(&reply).into_owned();
            (text[9..12].parse().unwrap(), text)
        };
        let (status, page) = ask("GET", "/", "", "");
        assert_eq!(status, 200);
        assert!(page.contains("FreeHand remote") && !page.contains("first-synthetic-token"));
        for header in ["cache-control: no-store", "x-content-type-options: nosniff", "x-frame-options: deny", "referrer-policy: no-referrer", "content-security-policy: default-src 'none'"] {
            assert!(page.to_lowercase().contains(header), "{header}");
        }
        assert_eq!(ask("GET", "/api/state", "", "").0, 401);
        assert_eq!(ask("GET", "/api/state", "wrong", "").0, 401);
        assert_eq!(ask("POST", "/api/send", "", "{\"text\":\"hi\"}").0, 401);
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(ask("GET", "/api/state", "first-synthetic-token", "").0, 200);
        assert_eq!(ask("GET", "/api/other", "first-synthetic-token", "").0, 404);
        assert_eq!(ask("GET", "/other", "", "").0, 404);
        assert_eq!(ask("GET", "/api/events?after=x", "first-synthetic-token", "").0, 400);
        assert_eq!(ask("GET", "/api/events?x=1&after=%37", "first-synthetic-token", "").0, 200);
        assert_eq!(ask("POST", "/api/send", "first-synthetic-token", "[1]").0, 400);
        assert_eq!(ask("POST", "/api/open", "first-synthetic-token", "{\"project\":\"p\"}").0, 200);
        assert_eq!(ask("POST", "/api/stop", "first-synthetic-token", "").0, 200);
        assert_eq!(*calls.lock().unwrap(), vec![("state".to_string(), vec![]), ("events".to_string(), vec![json!(7)]),
            ("open".to_string(), vec![json!("p"), V::Null]), ("stop".to_string(), vec![])]);
        srv.set_token("second-synthetic-token".into());
        assert_eq!(ask("GET", "/api/state", "first-synthetic-token", "").0, 401);
        assert_eq!(ask("GET", "/api/state", "second-synthetic-token", "").0, 200);
        // Four misses so far. Six more reach the limit, and then the right token is refused as well.
        for _ in 0..MISSES - 4 { ask("GET", "/api/state", "guess", ""); }
        let (status, text) = ask("GET", "/api/state", "second-synthetic-token", "");
        assert_eq!(status, 429);
        assert!(text.contains("Too many wrong tokens. Wait a minute."));
        srv.stop();
    }

    /// The token is sealed on disk, kept across calls, and replaced only when a new one is asked for.
    #[test]
    fn test_remote_token_is_sealed_and_kept() {
        struct Flip;
        impl Seal for Flip {
            fn protect(&self, b: &[u8]) -> std::io::Result<Vec<u8>> { Ok(b.iter().map(|x| x ^ 0x5a).collect()) }
            fn unprotect(&self, b: &[u8]) -> std::io::Result<Vec<u8>> { self.protect(b) }
        }
        let dir = std::env::temp_dir().join(format!("bf-remote-{}", crate::token_hex(9)));
        std::fs::create_dir_all(&dir).unwrap();
        let made = token(&dir, &Flip, false).unwrap();
        assert!(made.len() >= 40 && made.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        let on_disk = std::fs::read(dir.join(TOKEN)).unwrap();
        assert!(!on_disk.windows(made.len()).any(|w| w == made.as_bytes()));
        assert!(!dir.join("remote.new").exists());
        assert_eq!(token(&dir, &Flip, false).unwrap(), made);
        let fresh = token(&dir, &Flip, true).unwrap();
        assert_ne!(fresh, made);
        assert_eq!(token(&dir, &Flip, false).unwrap(), fresh);
        let args = |t: &str| t.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert!(admin(&dir, &Flip, None, 0, &[]).unwrap().contains("Remote control is off"));
        assert!(admin(&dir, &Flip, None, 8765, &[]).unwrap().contains("could not start on port 8765"));
        assert_eq!(admin(&dir, &Flip, None, 0, &args("token")).unwrap().lines().last(), Some(fresh.as_str()));
        assert_eq!(admin(&dir, &Flip, None, 0, &args("token old")).unwrap(), "Type remote, remote token or remote token new.");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Header lines are read as Python's http.server reads them, so both ports see the same Transfer-Encoding and Content-Length.
    #[test]
    fn test_header_lines_match_python() {
        let got = |raw: &str| fields(raw).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("|");
        assert_eq!(got("A: b\x0cTransfer-Encoding: chunked\r\n\r\n"), "A=b\x0cTransfer-Encoding: chunked");
        assert_eq!(got("A: b\rTransfer-Encoding: chunked\r\n\r\n"), "A=b|Transfer-Encoding=chunked");
        assert_eq!(got("Transfer-Encoding : chunked\r\nX: y\r\n\r\n"), "");
        assert_eq!(got(" leading\r\nX: y\r\n\r\n"), "X=y");
        assert_eq!(got(": noname\r\n more\r\nX: y\r\n\r\n"), "X=y");
        assert_eq!(got("From me\r\nX: y\r\n\r\n"), "X=y");
        assert_eq!(got("X: y\r\nFrom me\r\nZ: 1\r\n\r\n"), "X=y|Z=1");
        assert_eq!(got("X: y\r\n more\r\n\tand\r\n\r\n"), "X=y\r\n more\r\n\tand");
        assert_eq!(got("X:   spaced  \r\n\r\n"), "X=spaced  ");
        assert_eq!(got("X\u{80}: y\r\nZ: 1\r\n\r\n"), "");
        assert_eq!(got("X: a\r\nnocolon\r\nZ: 1\r\n\r\n"), "X=a");
        assert_eq!(got("X: a\nZ: 1\n\n"), "X=a|Z=1");
        assert_eq!(got("Transfer-Encoding: \r\nTransfer-Encoding: chunked\r\n\r\n"), "Transfer-Encoding=|Transfer-Encoding=chunked");
    }
}
#[cfg(test)]
#[path = "ported/remote_more.rs"]
mod ported_remote_more;
