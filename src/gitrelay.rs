//! gitrelay.py: opt-in, fetch-only Git relay for one repository per project. Off unless the user sets git_remote.
//! The guest reaches a relay on Windows loopback through its own SSH tunnel. The relay adds the Windows Git sign-in and forwards
//! only the two requests that fetch and pull need. The sign-in never enters the VM, pushing is refused.
use crate::provider::{Request, Transport};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const GUEST_PORT: u16 = 3129;
pub const LOCAL: &str = "http://127.0.0.1:3129/repo";
pub const LIMIT: usize = 64 * 1024 * 1024;
const PASS_UP: [&str; 6] = ["Content-Type", "Content-Encoding", "Accept", "Accept-Encoding", "Git-Protocol", "User-Agent"];
const PASS_DOWN: [&str; 3] = ["Content-Type", "Content-Encoding", "Cache-Control"];

fn host_ok(h: &str) -> bool { !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') }
fn path_ok(p: &str) -> bool { p.starts_with('/') && p.len() > 1 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~/-".contains(&b)) }
/// Normalize a repository address, or an error with a message for the user.
pub fn remote(value: &str) -> Result<String, String> {
    let msg = "Enter an https repository address without a sign-in, port or query, such as https://github.com/owner/name.git".to_string();
    let v = value.trim();
    let Some((scheme, rest)) = v.split_once("://") else { return Err(msg) };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, tail) = rest.split_at(end);
    if !scheme.eq_ignore_ascii_case("https") || netloc.contains('@') || tail.contains(['?', '#']) { return Err(msg) }
    let (host, port) = match netloc.rsplit_once(':') { Some((h, p)) => (h, Some(p)), None => (netloc, None) };
    if let Some(p) = port { if !p.is_empty() && p != "443" { return Err(if p.parse::<u32>().is_ok_and(|n| n <= 65535) { msg } else { "Enter a repository address such as https://github.com/owner/name.git".into() }) } }
    if !host_ok(host) || !path_ok(tail) || tail.trim_matches('/').split('/').any(|p| p.is_empty() || p == "." || p == "..") { return Err(msg) }
    Ok(format!("https://{}{}", host.to_lowercase(), tail.trim_end_matches('/')))
}
/// Shell prefix that makes Git in the guest use the relay whenever it is asked for this repository.
pub fn environment(url: &str) -> String {
    format!("export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=url.{LOCAL}.insteadOf GIT_CONFIG_VALUE_0={} GIT_TERMINAL_PROMPT=0; ", crate::guest::shlex_quote(url))
}
/// The address of a remote as the guest's Git shows it, with what environment() put in the place of `url` taken back.
pub fn behind(url: &str, shown: &str) -> String { shown.strip_prefix(LOCAL).map_or_else(|| shown.into(), |rest| format!("{url}{rest}")) }
pub(crate) fn which(name: &str) -> Option<std::path::PathBuf> {
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat", ""] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?).flat_map(|d| exts.iter().map(move |x| d.join(format!("{name}{x}")))).find(|p| p.is_file())
}
fn split(url: &str) -> (String, String) {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    let end = rest.find('/').unwrap_or(rest.len());
    (rest[..end].to_string(), rest[end..].to_string())
}
/// Authorization header from the Windows Git sign-in, or None. Asks Git, which asks its credential manager.
pub fn credential(url: &str) -> Option<String> {
    let git = which("git")?;
    let (host, path) = split(url);
    let mut c = Command::new(git);
    crate::guest::hidden(&mut c).args(["credential", "fill"]).env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut p = c.spawn().ok()?;
    let input = format!("protocol=https\nhost={host}\npath={}\n\n", path.trim_start_matches('/'));
    let mut stdin = p.stdin.take()?;
    std::thread::spawn(move || { let _ = stdin.write_all(input.as_bytes()); });
    let mut out = p.stdout.take()?;
    let reader = std::thread::spawn(move || { let mut b = vec![]; let _ = out.read_to_end(&mut b); b });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = p.try_wait().ok()? { break s }
        if start.elapsed() > Duration::from_secs(25) { let _ = p.kill(); let _ = p.wait(); return None }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = String::from_utf8_lossy(&reader.join().ok()?).into_owned();
    let found: Vec<(&str, &str)> = text.lines().filter_map(|l| l.split_once('=')).collect();
    let get = |k: &str| found.iter().rev().find(|(a, _)| *a == k).map(|(_, v)| v.to_string());
    let password = get("password").filter(|p| !p.is_empty())?;
    if !status.success() { return None }
    Some(format!("Basic {}", crate::b64(format!("{}:{password}", get("username").unwrap_or_else(|| "git".into())).as_bytes())))
}
struct Shared { remote: String, auth: Mutex<Option<String>>, transport: Arc<dyn Transport>, sign_in: fn(&str) -> Option<String> }
struct Req { method: String, path: String, headers: Vec<(String, String)> }
impl Req { fn all(&self, k: &str) -> Vec<String> { self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()).collect() } }
fn bad() -> std::io::Error { std::io::Error::other("bad") }
fn read_head(r: &mut BufReader<TcpStream>) -> std::io::Result<Req> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let parts: Vec<&str> = line.trim_end_matches(['\r', '\n']).split(' ').collect();
    if parts.len() != 3 { return Err(bad()) }
    let mut headers = vec![];
    loop {
        let mut l = Vec::new();
        r.by_ref().take(65537).read_until(b'\n', &mut l)?;
        if l.len() > 65536 || headers.len() > 100 { return Err(bad()) }
        let t = String::from_utf8_lossy(&l).trim_end_matches(['\r', '\n']).to_string();
        if t.is_empty() { break }
        let (k, v) = t.split_once(':').ok_or_else(bad)?;
        headers.push((k.to_string(), v.trim().to_string()));
    }
    Ok(Req { method: parts[0].into(), path: parts[1].into(), headers })
}
fn body<R: BufRead>(req: &Req, r: &mut R, limit: usize) -> std::io::Result<Vec<u8>> {
    let (enc, lengths) = (req.all("Transfer-Encoding"), req.all("Content-Length"));
    if !enc.is_empty() {
        if enc.len() != 1 || enc[0].trim().to_lowercase() != "chunked" || !lengths.is_empty() { return Err(bad()) }
        let (mut data, mut chunks) = (vec![], 0);
        loop {
            let mut line = vec![];
            r.by_ref().take(64).read_until(b'\n', &mut line)?;
            if !line.ends_with(b"\r\n") { return Err(bad()) }
            let raw = line[..line.len() - 2].split(|&b| b == b';').next().unwrap_or(b"");
            if raw.is_empty() || raw.len() > 8 || !raw.iter().all(u8::is_ascii_hexdigit) { return Err(bad()) }
            let size = usize::from_str_radix(std::str::from_utf8(raw).unwrap(), 16).map_err(|_| bad())?;
            let mut crlf = [0u8; 2];
            if size == 0 { r.read_exact(&mut crlf)?; if &crlf != b"\r\n" { return Err(bad()) } return Ok(data) }
            chunks += 1;
            if chunks > 65536 || data.len() + size > limit { return Err(bad()) }
            let at = data.len(); data.resize(at + size, 0);
            r.read_exact(&mut data[at..])?; r.read_exact(&mut crlf)?;
            if &crlf != b"\r\n" { return Err(bad()) }
        }
    }
    if lengths.len() != 1 || lengths[0].trim().is_empty() || lengths[0].trim().len() > 10 || !lengths[0].trim().bytes().all(|b| b.is_ascii_digit()) { return Err(bad()) }
    let n: usize = lengths[0].trim().parse().map_err(|_| bad())?;
    if n > limit { return Err(bad()) }
    let mut data = vec![0u8; n];
    r.read_exact(&mut data)?;
    Ok(data)
}
fn refuse(c: &mut TcpStream, code: u16, text: &str) {
    let reason = match code { 400 => "Bad Request", 403 => "Forbidden", _ => "Bad Gateway" };
    let _ = c.write_all(format!("HTTP/1.1 {code} {reason}\r\nServer: FreeHand\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{text}").as_bytes());
}
fn handle(s: &Shared, c: TcpStream) {
    let _ = c.set_read_timeout(Some(Duration::from_secs(120)));
    let Ok(mut out) = c.try_clone() else { return };
    let mut r = BufReader::new(c);
    let Ok(req) = read_head(&mut r) else { return };
    if req.all("Expect").iter().any(|e| e.eq_ignore_ascii_case("100-continue")) { let _ = out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n"); }
    let (path, query) = req.path.split_once('?').unwrap_or((&req.path, ""));
    let (method, path, query) = (req.method.as_str(), path.to_string(), query.to_string());
    // Fetch and pull only. Pushing uses git-receive-pack, which is never forwarded.
    if !((method, path.as_str(), query.as_str()) == ("GET", "/repo/info/refs", "service=git-upload-pack") || (method, path.as_str(), query.as_str()) == ("POST", "/repo/git-upload-pack", "")) {
        if method == "POST" { let _ = body(&req, &mut r, LIMIT); }
        return refuse(&mut out, 403, "FreeHand allows fetch and pull from this repository only.\n");
    }
    let data = if method == "GET" {
        let lengths = req.all("Content-Length");
        if !req.all("Transfer-Encoding").is_empty() || (!lengths.is_empty() && (lengths.len() != 1 || lengths[0].trim() != "0")) { return refuse(&mut out, 400, "Request rejected.\n") }
        vec![]
    } else { match body(&req, &mut r, LIMIT) { Ok(d) => d, Err(_) => return refuse(&mut out, 400, "Request rejected.\n") } };
    let mut headers: Vec<(String, String)> = vec![];
    for k in PASS_UP {
        let vals = req.all(k);
        if vals.is_empty() { continue }
        if vals.iter().any(|v| v.contains(['\r', '\n', '\0'])) { return refuse(&mut out, 400, "Request rejected.\n") }
        headers.push((k.into(), vals[0].clone()));
    }
    let auth = { let mut a = s.auth.lock().unwrap(); a.get_or_insert_with(|| (s.sign_in)(&s.remote).unwrap_or_default()).clone() };
    if auth.is_empty() { return refuse(&mut out, 502, "No Windows Git sign-in was found for this repository. Run git fetch once in a Windows terminal.\n") }
    headers.push(("Authorization".into(), auth));
    let (host, base) = split(&s.remote);
    let target = format!("{base}{}{}", &path[5..], if query.is_empty() { String::new() } else { format!("?{query}") });
    let hv: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut got = None;
    for attempt in 0..3 {
        let rq = Request { method, https: true, host: &host, port: 443, path: &target, headers: &hv, body: &data, timeout: Duration::from_secs(120) };
        match s.transport.post(&rq, &crate::Stop::default()) {
            Ok(resp) => { got = Some(resp); break }
            Err(e) => if attempt == 2 { return refuse(&mut out, 502, &format!("The repository host could not be reached. {}\n", kind(&e))) },
        }
    }
    let Some(mut resp) = got else { return };
    if resp.status != 200 {
        return refuse(&mut out, if [401, 403, 404].contains(&resp.status) { 403 } else { 502 }, &format!("The repository host answered HTTP {}. Check the address and the Windows Git sign-in.\n", resp.status));
    }
    let mut head = "HTTP/1.1 200 OK\r\nServer: FreeHand\r\n".to_string();
    for k in PASS_DOWN { if let Some(v) = resp.header(k).filter(|v| !v.is_empty()) { head += &format!("{k}: {v}\r\n") } }
    head += "Connection: close\r\n\r\n";
    if out.write_all(head.as_bytes()).is_err() { return }
    let mut buf = vec![0u8; 65536];
    loop { match resp.body.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => if out.write_all(&buf[..n]).is_err() { break } } }
}
fn kind(e: &std::io::Error) -> &'static str { match e.kind() { std::io::ErrorKind::TimedOut => "TimeoutError", std::io::ErrorKind::ConnectionRefused => "ConnectionRefusedError", _ => "OSError" } }
/// Start a relay for one repository on a free Windows loopback port.
pub fn start(url: &str) -> Result<crate::egress::Server, String> {
    let shared = Arc::new(Shared { remote: remote(url)?, auth: Mutex::new(None), transport: crate::provider::default_transport(), sign_in: credential });
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    crate::egress::serve(l, Arc::new(move |c| handle(&shared, c))).map_err(|e| e.to_string())
}
/// One line for the Settings console. Reads the list of branches and nothing else.
pub fn check(url: &str) -> String {
    if url.is_empty() { return "No repository is set for this project. In Settings: set git_remote <https address>".into() }
    let Some(auth) = credential(url) else { return "No Windows Git sign-in was found for this repository. Run git fetch once in a Windows terminal, then try again.".into() };
    let (host, base) = split(url);
    let path = format!("{base}/info/refs?service=git-upload-pack");
    let hv = [("Authorization", auth.as_str()), ("User-Agent", "git/2.0 FreeHand")];
    let rq = Request { method: "GET", https: true, host: &host, port: 443, path: &path, headers: &hv, body: &[], timeout: Duration::from_secs(120) };
    match crate::provider::default_transport().post(&rq, &crate::Stop::default()) {
        Err(e) => format!("The repository host could not be reached. {}", kind(&e)),
        Ok(r) if r.status != 200 => format!("The repository host answered HTTP {}. Check the address and the Windows Git sign-in.", r.status),
        Ok(_) => format!("The Windows Git sign-in can read {url}. Fetch and pull will work in this project's VM. Push is refused."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Response;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Seen = Arc<Mutex<Vec<(String, String, String, Option<String>, Vec<u8>)>>>;
    /// Stands in for the repository host. Answers 302 for a path holding "moved", as the Python test's host does.
    struct Host(Seen);
    impl Transport for Host {
        fn post(&self, r: &Request, _: &crate::Stop) -> std::io::Result<Response> {
            let auth = r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Authorization")).map(|(_, v)| v.to_string());
            assert!(r.https && r.port == 443);
            self.0.lock().unwrap().push((r.method.into(), r.host.into(), r.path.into(), auth, r.body.to_vec()));
            Ok(Response { status: if r.path.contains("moved") { 302 } else { 200 },
                headers: vec![("Content-Type".into(), "application/x-git-upload-pack-result".into()), ("Content-Length".into(), "4".into())],
                body: Box::new(std::io::Cursor::new(b"pack".to_vec())), hook: None })
        }
    }
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    fn synthetic(_: &str) -> Option<String> { ASKED.fetch_add(1, Ordering::SeqCst); Some("Basic c3ludGhldGlj".into()) }
    fn none(_: &str) -> Option<String> { None }
    fn relay(url: &str, seen: &Seen, sign_in: fn(&str) -> Option<String>) -> crate::egress::Server {
        let shared = Arc::new(Shared { remote: remote(url).unwrap(), auth: Mutex::new(None), transport: Arc::new(Host(seen.clone())), sign_in });
        crate::egress::serve(TcpListener::bind("127.0.0.1:0").unwrap(), Arc::new(move |c| handle(&shared, c))).unwrap()
    }
    /// One request on its own connection: the status and everything after the header.
    fn ask(port: u16, request: &[u8]) -> (u16, Vec<u8>) {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(request).unwrap();
        let mut got = vec![];
        let _ = c.read_to_end(&mut got);
        let at = got.windows(4).position(|w| w == b"\r\n\r\n").expect("a complete reply header");
        let status = std::str::from_utf8(&got[9..12]).unwrap().parse().unwrap();
        (status, got[at + 4..].to_vec())
    }
    fn plain(method: &str, path: &str, body: &[u8]) -> Vec<u8> {
        let mut r = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: identity\r\n").into_bytes();
        if method == "POST" { r.extend(format!("Content-Length: {}\r\n", body.len()).bytes()) }
        r.extend(b"\r\n"); r.extend(body); r
    }
    fn reader(data: &[u8], headers: &[(&str, &str)]) -> (Req, std::io::Cursor<Vec<u8>>) {
        (Req { method: "POST".into(), path: String::new(), headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() },
         std::io::Cursor::new(data.to_vec()))
    }

    /// test_policy.py::test_git_relay_is_fetch_only
    #[test]
    fn test_git_relay_is_fetch_only() {
        for bad in ["http://github.com/a/b.git", "https://user:pw@github.com/a/b.git", "https://github.com/a/b.git?x=1", "https://github.com/../b",
                    "git@github.com:a/b.git", "https://github.com:8443/a/b"] {
            assert!(remote(bad).is_err(), "{bad}");
        }
        let mut cfg = serde_json::json!({});
        assert!(!crate::prefs::command(&mut cfg, "set git_remote http://github.com/a/b.git", "one").1);
        assert!(crate::prefs::command(&mut cfg, "set git_remote https://GitHub.com/owner/name.git/", "one").1);
        assert_eq!(crate::prefs::get_s(&cfg, "git_remote", "one"), "https://github.com/owner/name.git");
        assert_eq!(crate::prefs::get_s(&cfg, "git_remote", "two"), "");
        assert!(environment("https://github.com/owner/name.git").contains("GIT_CONFIG_VALUE_0=https://github.com/owner/name.git"));
        let url = "https://github.com/owner/name";
        assert_eq!((behind(url, LOCAL), behind(url, &format!("{LOCAL}.git")), behind(url, "https://github.com/other/name")), (url.to_string(), format!("{url}.git"), "https://github.com/other/name".into()));

        let seen: Seen = Arc::default();
        let mut server = relay("https://github.com/owner/name.git", &seen, synthetic);
        let port = server.port;
        assert_eq!(ask(port, &plain("GET", "/repo/info/refs?service=git-upload-pack", b"")), (200, b"pack".to_vec()));
        assert_eq!(ask(port, &plain("POST", "/repo/git-upload-pack", b"0000")), (200, b"pack".to_vec()));
        let chunked = b"POST /repo/git-upload-pack HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nwant \r\n3\r\nabc\r\n0\r\n\r\n";
        assert_eq!(ask(port, chunked).0, 200);
        for (method, path) in [("GET", "/repo/info/refs?service=git-receive-pack"), ("POST", "/repo/git-receive-pack"),
                               ("GET", "/other/info/refs?service=git-upload-pack"), ("GET", "/repo/info/refs"), ("GET", "/repo/../x")] {
            let (status, text) = ask(port, &plain(method, path, if method == "POST" { b"x" } else { b"" }));
            assert_eq!(status, 403, "{method} {path}");
            assert_eq!(text, b"FreeHand allows fetch and pull from this repository only.\n");
        }
        let auth = Some("Basic c3ludGhldGlj".to_string());
        let rows: Vec<(String, String, String, Option<String>)> = seen.lock().unwrap().iter().map(|(m, h, p, a, _)| (m.clone(), h.clone(), p.clone(), a.clone())).collect();
        assert_eq!(rows, vec![
            ("GET".to_string(), "github.com".to_string(), "/owner/name.git/info/refs?service=git-upload-pack".to_string(), auth.clone()),
            ("POST".to_string(), "github.com".to_string(), "/owner/name.git/git-upload-pack".to_string(), auth.clone()),
            ("POST".to_string(), "github.com".to_string(), "/owner/name.git/git-upload-pack".to_string(), auth.clone())]);
        assert_eq!(seen.lock().unwrap()[2].4, b"want abc");
        assert_eq!(ASKED.load(Ordering::SeqCst), 1, "the Windows sign-in is asked for once per relay");
        server.stop();

        // A redirect is never followed, and without a sign-in nothing is forwarded.
        let mut moved = relay("https://github.com/moved/name.git", &seen, synthetic);
        assert_eq!(ask(moved.port, &plain("GET", "/repo/info/refs?service=git-upload-pack", b"")).0, 502);
        moved.stop();
        let before = seen.lock().unwrap().len();
        let mut unsigned = relay("https://github.com/owner/name.git", &seen, none);
        let (status, text) = ask(unsigned.port, &plain("GET", "/repo/info/refs?service=git-upload-pack", b""));
        assert_eq!(status, 502);
        assert!(String::from_utf8_lossy(&text).contains("No Windows Git sign-in"));
        assert_eq!(seen.lock().unwrap().len(), before);
        unsigned.stop();
    }

    /// test_regressions.py::test_bounded_relay, with the same 1024-byte limit the Python test patches in.
    #[test]
    fn test_bounded_relay() {
        let te = ("Transfer-Encoding", "chunked");
        let cl = ("Content-Length", "1");
        // A malformed first chunk stops the read at its own line: four bytes, not the ten kilobytes behind it.
        let mut flood = b"-1\r\n".to_vec(); flood.extend(vec![b'x'; 10240]);
        let (req, mut r) = reader(&flood, &[te]);
        assert!(body(&req, &mut r, 1024).is_err());
        assert_eq!(r.position(), 4);
        let seen: Seen = Arc::default();
        let mut server = relay("https://github.com/owner/name.git", &seen, none);
        // Over a socket only the malformed chunk line is sent. The relay stops reading there, as Python's does, and Windows
        // resets a connection that is closed with unread data, so a reply sent after the flood above would not arrive.
        for (path, code) in [("receive", 403), ("upload", 400)] {
            let request = format!("POST /repo/git-{path}-pack HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n-1\r\n").into_bytes();
            assert_eq!(ask(server.port, &request).0, code, "{path}");
        }
        server.stop();
        assert!(seen.lock().unwrap().is_empty());
        let mut long = b"400\r\n".to_vec(); long.extend(vec![b'a'; 1024]); long.extend(b"\r\n1\r\nb\r\n0\r\n\r\n");
        let mut wide = vec![b'f'; 70]; wide.extend(b"\r\n");
        for bad in [&b""[..], b"\r\n", b"+1\r\n", b"1\r\n", b"1\r\nax", b"0\r\n", b"401\r\n", &wide, &long] {
            let (req, mut r) = reader(bad, &[te]);
            assert!(body(&req, &mut r, 1024).is_err(), "{:?}", String::from_utf8_lossy(&bad[..bad.len().min(12)]));
        }
        for headers in [&[te, te][..], &[te, cl], &[cl, cl], &[("Content-Length", "-1")], &[("Content-Length", "10")]] {
            let (req, mut r) = reader(b"a", headers);
            assert!(body(&req, &mut r, 1024).is_err(), "{headers:?}");
        }
        let (req, mut r) = reader(b"2;ext=1\r\nab\r\n1\r\nc\r\n0\r\n\r\n", &[te]);
        assert_eq!(body(&req, &mut r, 1024).unwrap(), b"abc");
        let (req, mut r) = reader(b"a", &[cl]);
        assert_eq!(body(&req, &mut r, 1024).unwrap(), b"a");
    }
}
