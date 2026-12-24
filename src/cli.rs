//! cli.py: a short-lived model-only bridge for the optional Linux CLIs (Claude Code, Codex, OpenCode, AWS CLI).
//! The gate on the desktop, the request the guest runner reads, the run itself and what is kept of its output.
use crate::{alternate::Alternate, catalog, err, features, guest::{self, Machine}, ledger::Shared, provider::{self, Request, Transport}, Fail, Result, Stop, V};
use serde_json::{json, Map};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::Stdio;
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const GUEST_PORT: u16 = 18080;
pub const MAX_BODY: usize = 12 * 1024 * 1024;
pub const MAX_PROMPT_BYTES: usize = 32_000;
pub const MAX_REQUESTS: usize = 20;
const MAX_HEADERS: usize = 128;
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// cli.PROVIDERS: without the alternate feature only Claude Code (Anthropic) is offered.
pub fn providers() -> Vec<(&'static str, &'static str)> {
    if features::present("alternate") {
        vec![("Claude Code", "Anthropic"), ("Codex", "OpenAI"), ("OpenCode", "Zen"), ("AWS CLI", "Bedrock")]
    } else {
        vec![("Claude Code", "Anthropic")]
    }
}

/// cli.ROUTES: upstream HTTPS (host, path) for non-Bedrock CLIs.
pub fn route_for(tool: &str) -> Option<(&'static str, &'static str)> {
    match tool {
        "Claude Code" => Some(("api.anthropic.com", "/v1/messages")),
        "Codex" => Some(("api.openai.com", "/v1/responses")),
        "OpenCode" => Some(("opencode.ai", "/inference/openai/v1/chat/completions")),
        _ => None,
    }
}

/// cli.PATHS: exact path the guest is allowed to POST after /<token>.
pub fn expected_path(tool: &str, model: &str) -> String {
    match tool {
        "Claude Code" => "/v1/messages".into(),
        "Codex" => "/v1/responses".into(),
        "OpenCode" => "/v1/chat/completions".into(),
        _ => format!("/model/{model}/converse"),
    }
}

/// Constant-time byte slice comparison (secrets.compare_digest).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b) { diff |= x ^ y; }
    diff == 0
}

/// urllib.parse.unquote for URL paths (e.g. Bedrock model IDs containing %3A for ':').
pub fn unquote_path(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let hex = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// str(uuid.UUID(text)): "urn:uuid:", braces and hyphens are optional, and the lower-case form with hyphens comes back.
fn uuid_of(text: &str) -> Result<String> {
    let hex = text.replace("urn:", "").replace("uuid:", "");
    let hex = hex.trim_matches(['{', '}']).replace('-', "").to_lowercase();
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return err("badly formed hexadecimal UUID string") }
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

fn uuid_v4() -> String {
    let hex = crate::token_hex(16);
    let mut b = [0u8; 16];
    for (i, slot) in b.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap_or(0);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Build the JSON payload piped to source/cli_runner.py inside the VM.
/// Never includes host API keys, AWS profile names, AWS credentials, or region.
pub fn build_guest_request(token: &str, tool: &str, model: &str, prompt: &str, previous_sid: Option<&str>, cache_ttl: &str) -> Result<(V, Option<String>)> {
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(Fail::Error("CLI prompt exceeds 32 KB.".into()));
    }
    let mut req = Map::new();
    req.insert("token".into(), json!(token));
    req.insert("tool".into(), json!(tool));
    req.insert("model".into(), json!(model));
    req.insert("prompt".into(), json!(prompt));
    let mut sid_out = None;
    if tool == "Claude Code" {
        // The chat's session for this model if it has one, as uuid.UUID reads it; else a new one.
        let (sid, resume) = match previous_sid.filter(|p| !p.is_empty()) {
            Some(prev) => (uuid_of(prev)?, true),
            None => (uuid_v4(), false),
        };
        req.insert("sid".into(), json!(sid));
        req.insert("resume".into(), json!(resume));
        req.insert("cache_ttl".into(), json!(cache_ttl));
        sid_out = Some(sid);
    }
    Ok((V::Object(req), sid_out))
}

/// Strip ANSI CSI escapes (re.sub(r'\x1b\[[0-9;?]*[A-Za-z]', '', output)).
fn strip_ansi(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == 0x1b && i + 1 < b.len() && b[i + 1] == b'[' {
            let mut j = i + 2;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b';' || b[j] == b'?') { j += 1; }
            if j < b.len() && b[j].is_ascii_alphabetic() {
                i = j + 1;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// cli.run_cli output scrubbing: redacts token and API key, strips NUL & ANSI escapes, appends host failure, caps at last 32,000 chars.
pub fn sanitize_output(raw: &[u8], token: &str, key: &str, failure: Option<&str>) -> String {
    let mut output = String::from_utf8_lossy(raw).into_owned();
    if !token.is_empty() { output = output.replace(token, "[session]"); }
    output = output.replace('\0', "");
    if !key.is_empty() { output = output.replace(key, "[key]"); }
    output = strip_ansi(&output);
    if let Some(f) = failure {
        if !f.is_empty() {
            output.push_str("\nProvider error: ");
            output.push_str(f);
        }
    }
    let chars: Vec<char> = output.chars().collect();
    if chars.len() > MAX_PROMPT_BYTES {
        chars[chars.len() - MAX_PROMPT_BYTES..].iter().collect()
    } else {
        output
    }
}

/// The SSH client options that give the guest its one way out: its port 18080 reaches the gate on this PC and nothing else.
pub fn tunnel(server_port: u16) -> [String; 4] {
    ["-o".into(), "ExitOnForwardFailure=yes".into(), "-R".into(), format!("127.0.0.1:{GUEST_PORT}:127.0.0.1:{server_port}")]
}
/// The guest command: source/cli_runner.py as one argument, ended by the guest itself after 295 seconds.
pub fn guest_command(runner_script: &str) -> String { format!("timeout -k 3 295 python3 -I -c {}", guest::shlex_quote(runner_script)) }

/// What Gate keeps of a failure: a BackendError's own words, and only the class name of anything else. A route
/// returns its error already in that form, so `raised` names the class and drops the detail.
fn raised(class: &str) -> Fail { Fail::Error(class.into()) }

/// cli.forward for HTTP providers (Claude Code, Codex, OpenCode): injects host credentials, rejects 3xx redirects, streams response.
pub fn forward_http(
    tool: &str,
    key: &str,
    data: &V,
    transport: &dyn Transport,
    stop: &Stop,
    send: &mut dyn FnMut(u16, &str, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let Some((host, path)) = route_for(tool) else { return Err(raised("KeyError")) };
    forward_to(tool, key, data, transport, stop, send, (true, host, 443, path))
}

/// forward_http's request and reply, to a given place: the provider's own in the shipped app, a loopback fixture in
/// the test-only build. The headers and the redirect refusal are the same either way.
fn forward_to(
    tool: &str,
    key: &str,
    data: &V,
    transport: &dyn Transport,
    stop: &Stop,
    send: &mut dyn FnMut(u16, &str, &mut dyn Read) -> Result<()>,
    (https, host, port, path): (bool, &str, u16, &str),
) -> Result<()> {
    let body = crate::dumps_ascii(data).into_bytes();
    let auth = format!("Bearer {key}");
    let mut hdrs: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    if tool == "Claude Code" {
        hdrs.push(("x-api-key", key));
        hdrs.push(("anthropic-version", "2023-06-01"));
    } else if !key.is_empty() {
        hdrs.push(("Authorization", &auth));
    }
    let req = Request {
        method: "POST",
        https,
        host,
        port,
        path,
        headers: &hdrs,
        body: &body,
        timeout: Duration::from_secs(120),
    };
    let mut resp = transport.post(&req, stop).map_err(|e| raised(&catalog::py_name(&e)))?;
    // ValueError('Redirect rejected')
    if (300..400).contains(&resp.status) { return Err(raised("ValueError")) }
    let mime = resp.header("Content-Type").unwrap_or_default().split(';').next().unwrap_or("").to_string();
    send(resp.status, &mime, &mut resp.body)
}

/// cli.forward for the AWS CLI: only Converse text inference, through the AWS profile on this PC. Never an arbitrary
/// AWS request, and the guest sees neither the profile nor the region.
pub fn forward_bedrock(model: &str, data: &V, profile: &str, region: &str, send: &mut dyn FnMut(u16, &str, &mut dyn Read) -> Result<()>) -> Result<()> {
    let Some(text) = data["messages"][0]["content"][0]["text"].as_str() else { return Err(raised("TypeError")) };
    let mut client = Alternate::new("Bedrock", "", Stop::new(), None, false).map_err(Fail::Error)?;
    client.profile = profile.into();
    client.region = region.into();
    let (answer, usage) = client.converse_text(model, text)?;
    let count = |k: &str| usage[k].as_i64().unwrap_or(0);
    let total: i64 = usage.as_object().map_or(0, |u| u.values().map(|v| v.as_i64().unwrap_or(0)).sum());
    let body = json!({"output": {"message": {"role": "assistant", "content": [{"text": answer}]}}, "stopReason": "end_turn",
                      "usage": {"inputTokens": count("input_tokens"), "outputTokens": count("output_tokens"), "totalTokens": total}, "metrics": {"latencyMs": 0}});
    send(200, "application/json", &mut io::Cursor::new(crate::dumps_ascii(&body).into_bytes()))
}

/// functools.partial(cli.forward, profile=..., region=...): the route the window uses. Each request goes to its
/// tool's one provider with the key kept on this PC.
#[cfg(not(fh_fixture_route))]
pub fn forward(profile: &str, region: &str) -> RouteFn {
    let (profile, region) = (profile.to_string(), region.to_string());
    let transport = provider::default_transport();
    Arc::new(move |tool, model, key, data, send| {
        if tool == "AWS CLI" { return forward_bedrock(model, &data, &profile, &region, send) }
        forward_http(tool, key, &data, &*transport, &Stop::new(), send)
    })
}

/// The loopback port of a test-only build (`--cfg fh_fixture_route`): BF_FIXTURE_ROUTE, a port on 127.0.0.1. The
/// shipped build has no such setting.
#[cfg(fh_fixture_route)]
pub fn fixture_port() -> Option<u16> { std::env::var("BF_FIXTURE_ROUTE").ok()?.trim().parse().ok().filter(|p| *p != 0) }

/// The test-only build's route: every request the gate passes goes to the loopback fixture over plain HTTP, at the
/// path the tool's provider would be asked (a Bedrock request at its Converse path), with the same headers. It never
/// reaches a provider or AWS, and without BF_FIXTURE_ROUTE it fails as an unreachable provider would.
#[cfg(fh_fixture_route)]
pub fn forward(_profile: &str, _region: &str) -> RouteFn {
    Arc::new(move |tool, model, key, data, send| {
        let Some(port) = fixture_port() else { return Err(raised("ConnectionRefusedError")) };
        let path = match route_for(tool) {
            Some((_, path)) => path.to_string(),
            None if data["messages"][0]["content"][0]["text"].as_str().is_none() => return Err(raised("TypeError")),
            None => format!("/model/{model}/converse"),
        };
        forward_to(tool, key, &data, &provider::PlainHttp, &Stop::new(), send, (false, "127.0.0.1", port, &path))
    })
}

/// Callback that handles a validated model request from the Gate and streams the upstream reply.
pub type RouteFn = Arc<dyn Fn(&str, &str, &str, V, &mut dyn FnMut(u16, &str, &mut dyn Read) -> Result<()>) -> Result<()> + Send + Sync>;

struct State {
    token: String,
    tool: String,
    model: String,
    key: String,
    route: RouteFn,
    left: Mutex<usize>,
    failure: Mutex<Option<String>>,
    stop: AtomicBool,
}

/// Loopback-only HTTP gate matching cli.bridge() / cli.Gate.
pub struct Bridge {
    port: u16,
    state: Arc<State>,
    worker: Option<JoinHandle<()>>,
}

impl Bridge {
    pub fn start(tool: &str, model: &str, key: &str, route: RouteFn) -> Result<Bridge> {
        if !providers().iter().any(|(t, _)| *t == tool) || !catalog::model_ok(model) {
            return Err(Fail::Error("Unsupported tool or model ID".into()));
        }
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| Fail::Error(e.to_string()))?;
        let port = listener.local_addr().map_err(|e| Fail::Error(e.to_string()))?.port();
        let state = Arc::new(State {
            token: crate::token_hex(24),
            tool: tool.into(),
            model: model.into(),
            key: key.into(),
            route,
            left: Mutex::new(MAX_REQUESTS),
            failure: Mutex::new(None),
            stop: AtomicBool::new(false),
        });
        let st = Arc::clone(&state);
        let worker = thread::spawn(move || {
            for conn in listener.incoming() {
                if st.stop.load(Ordering::SeqCst) { break }
                let Ok(stream) = conn else { continue };
                if st.stop.load(Ordering::SeqCst) { break }
                let st2 = Arc::clone(&st);
                thread::spawn(move || { let _ = handle_conn(stream, &st2); });
            }
        });
        Ok(Bridge { port, state, worker: Some(worker) })
    }
    pub fn port(&self) -> u16 { self.port }
    pub fn token(&self) -> &str { &self.state.token }
    pub fn failure(&self) -> Option<String> { self.state.failure.lock().unwrap().clone() }
    pub fn left(&self) -> usize { *self.state.left.lock().unwrap() }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(w) = self.worker.take() { let _ = w.join(); }
    }
}

/// The SSH client of one run and the thread that reads what it prints.
struct Running { child: std::process::Child, output: mpsc::Receiver<Vec<u8>> }
/// subprocess.Popen(args, stdin=PIPE, stdout=PIPE, stderr=STDOUT) and the start of communicate(payload): the request
/// goes in on stdin, which is then closed, and both output streams come back as one.
fn begin(mut cmd: std::process::Command, payload: Vec<u8>) -> Result<Running> {
    let (reader, writer) = io::pipe()?;
    cmd.stdin(Stdio::piped()).stdout(writer.try_clone()?).stderr(writer);
    let mut child = cmd.spawn()?;
    // The command still holds the pipe's writing end. Until it is gone the output never ends.
    drop(cmd);
    let mut stdin = child.stdin.take().expect("piped");
    thread::spawn(move || { let _ = stdin.write_all(&payload); });
    let (tx, output) = mpsc::channel();
    thread::spawn(move || { let mut r = reader; let mut b = vec![]; let _ = r.read_to_end(&mut b); let _ = tx.send(b); });
    Ok(Running { child, output })
}
/// The rest of run_cli's loop: every 0.3 s Stop and the limit are looked at, until the output has ended and the
/// client has exited. A run that is stopped or overdue is killed.
fn attend(mut run: Running, stop: &Stop, limit: Duration) -> Result<(Vec<u8>, i32)> {
    let end = Instant::now() + limit;
    let mut buf: Option<Vec<u8>> = None;
    let outcome = loop {
        if stop.is_set() { break Err(Fail::Stopped) }
        if Instant::now() > end { break Err(Fail::Timeout("CLI deadline exceeded".into())) }
        if buf.is_none() {
            match run.output.recv_timeout(Duration::from_millis(300)) {
                Ok(b) => buf = Some(b),
                Err(mpsc::RecvTimeoutError::Disconnected) => buf = Some(vec![]),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
        if let Some(status) = guest::wait_for(&mut run.child, Duration::from_millis(300)) { break Ok(guest::code(status)) }
    };
    match outcome {
        Ok(rc) => Ok((buf.unwrap_or_default(), rc)),
        Err(e) => { let _ = run.child.kill(); let _ = run.child.wait(); Err(e) }
    }
}

// Run each continuation in a private native fork. Only a completed run advances
// the native pointer; the app-level chat session ID stays stable.
fn claude_attempt(request: &mut V, native_parent: Option<&str>) -> Result<String> {
    if let Some(parent) = native_parent {
        request["fork_from"] = json!(uuid_of(parent)?);
        request["sid"] = json!(uuid_v4());
    }
    Ok(request["sid"].as_str().expect("Claude request has an ID").to_owned())
}

/// cli.run_cli: one prompt to one CLI inside the project's VM, started with the tool image. The CLI's only way out
/// is the gate, for one model. Returns the last 32,000 characters it printed and its exit code. A Claude Code run
/// that ends well is noted in the chat, so the next one for that model continues the same session.
pub fn run_cli(machine: &mut Machine, tool: &str, model: &str, prompt: &str, key: &str, stop: &Stop, route: RouteFn, chat: Option<&Shared>, cache_ttl: &str) -> Result<(String, i32)> {
    if prompt.len() > MAX_PROMPT_BYTES { return err("CLI prompt exceeds 32 KB.") }
    machine.start_with(true, None)?;
    let root = machine.paths.runtime.parent().unwrap_or(std::path::Path::new(".")).to_path_buf();
    // read_text(encoding='utf8'): whatever ends a line on disk, the guest gets \n.
    let script = if tool == "Claude Code" {
        include_str!("assets/project_cli_runner.py").to_owned()
    } else {
        String::from_utf8(std::fs::read(root.join("source").join("cli_runner.py"))?).map_err(|e| Fail::Error(e.to_string()))?
    }.replace("\r\n", "\n").replace('\r', "\n");
    let bridge = Bridge::start(tool, model, key, route)?;
    let (previous, native_parent) = if tool == "Claude Code" {
        chat.map(|c| {
            let ledger = c.lock().unwrap();
            let stable = ledger.cli_threads.get(model).cloned();
            let latest = ledger.events.iter().rev().find(|e| e["kind"] == "cli_thread" && e["model"] == model);
            let native = latest.and_then(|e| e["native_sid"].as_str()).map(str::to_owned).or_else(|| stable.clone());
            (stable, native)
        }).unwrap_or_default()
    } else { (None, None) };
    let (mut request, sid) = build_guest_request(bridge.token(), tool, model, prompt, previous.as_deref(), cache_ttl)?;
    let native = if sid.is_some() { Some(claude_attempt(&mut request, native_parent.as_deref())?) } else { None };
    (machine.status)(&format!("Running {tool} in the VM"));
    let client = machine.vm.as_ref().expect("started").ssh_with(&tunnel(bridge.port()), &guest_command(&script));
    let running = begin(client, crate::dumps_ascii(&request).into_bytes())?;
    let (buf, rc) = match attend(running, stop, Duration::from_secs(305)) {
        Ok(done) => done,
        // What a run that was cut short left behind in the guest is unknown, so the VM goes down with it.
        Err(e) => { machine.close()?; return Err(e) }
    };
    let output = sanitize_output(&buf, bridge.token(), key, bridge.failure().as_deref());
    if stop.is_set() { machine.close()?; return Err(Fail::Stopped) }
    if let (Some(sid), Some(native), Some(chat)) = (sid, native, chat) {
        if rc == 0 {
            chat.lock().unwrap().add("cli_thread", json!(sid),
                json!({"model": model, "prompt": prompt, "answer": output, "native_sid": native}))?
        }
    }
    Ok((output, rc))
}

/// http.server.BaseHTTPRequestHandler.responses of Python 3.12: a status code's phrase and its explanation.
/// From checks\python-truth\cli_status.py.
const RESPONSES: [(u16, &str, &str); 62] = [
    (100, "Continue", "Request received, please continue"), (101, "Switching Protocols", "Switching to new protocol; obey Upgrade header"),
    (102, "Processing", ""), (103, "Early Hints", ""), (200, "OK", "Request fulfilled, document follows"),
    (201, "Created", "Document created, URL follows"), (202, "Accepted", "Request accepted, processing continues off-line"),
    (203, "Non-Authoritative Information", "Request fulfilled from cache"), (204, "No Content", "Request fulfilled, nothing follows"),
    (205, "Reset Content", "Clear input form for further input"), (206, "Partial Content", "Partial content follows"), (207, "Multi-Status", ""),
    (208, "Already Reported", ""), (226, "IM Used", ""), (300, "Multiple Choices", "Object has several resources -- see URI list"),
    (301, "Moved Permanently", "Object moved permanently -- see URI list"), (302, "Found", "Object moved temporarily -- see URI list"),
    (303, "See Other", "Object moved -- see Method and URL list"), (304, "Not Modified", "Document has not changed since given time"),
    (305, "Use Proxy", "You must use proxy specified in Location to access this resource"),
    (307, "Temporary Redirect", "Object moved temporarily -- see URI list"), (308, "Permanent Redirect", "Object moved permanently -- see URI list"),
    (400, "Bad Request", "Bad request syntax or unsupported method"), (401, "Unauthorized", "No permission -- see authorization schemes"),
    (402, "Payment Required", "No payment -- see charging schemes"), (403, "Forbidden", "Request forbidden -- authorization will not help"),
    (404, "Not Found", "Nothing matches the given URI"), (405, "Method Not Allowed", "Specified method is invalid for this resource"),
    (406, "Not Acceptable", "URI not available in preferred format"),
    (407, "Proxy Authentication Required", "You must authenticate with this proxy before proceeding"),
    (408, "Request Timeout", "Request timed out; try again later"), (409, "Conflict", "Request conflict"),
    (410, "Gone", "URI no longer exists and has been permanently removed"), (411, "Length Required", "Client must specify Content-Length"),
    (412, "Precondition Failed", "Precondition in headers is false"), (413, "Request Entity Too Large", "Entity is too large"),
    (414, "Request-URI Too Long", "URI is too long"), (415, "Unsupported Media Type", "Entity body in unsupported format"),
    (416, "Requested Range Not Satisfiable", "Cannot satisfy request range"), (417, "Expectation Failed", "Expect condition could not be satisfied"),
    (418, "I'm a Teapot", "Server refuses to brew coffee because it is a teapot."),
    (421, "Misdirected Request", "Server is not able to produce a response"), (422, "Unprocessable Entity", ""), (423, "Locked", ""),
    (424, "Failed Dependency", ""), (425, "Too Early", ""), (426, "Upgrade Required", ""),
    (428, "Precondition Required", "The origin server requires the request to be conditional"),
    (429, "Too Many Requests", "The user has sent too many requests in a given amount of time (\"rate limiting\")"),
    (431, "Request Header Fields Too Large", "The server is unwilling to process the request because its header fields are too large"),
    (451, "Unavailable For Legal Reasons", "The server is denying access to the resource as a consequence of a legal demand"),
    (500, "Internal Server Error", "Server got itself in trouble"), (501, "Not Implemented", "Server does not support this operation"),
    (502, "Bad Gateway", "Invalid responses from another server/proxy"),
    (503, "Service Unavailable", "The server cannot process the request due to a high load"),
    (504, "Gateway Timeout", "The gateway server did not receive a timely response"), (505, "HTTP Version Not Supported", "Cannot fulfill request"),
    (506, "Variant Also Negotiates", ""), (507, "Insufficient Storage", ""), (508, "Loop Detected", ""), (510, "Not Extended", ""),
    (511, "Network Authentication Required", "The client needs to authenticate to gain network access"),
];
/// What Python's server names itself is its own standard library; this one says what it is.
const SERVER: &str = "Baryframe";
/// send_response: the status line as an HTTP/1.0 server writes it, then Server and Date. An unknown code has no phrase.
fn status_head(code: u16, message: Option<&str>) -> String {
    let phrase = message.unwrap_or_else(|| RESPONSES.iter().find(|r| r.0 == code).map_or("", |r| r.1));
    format!("HTTP/1.0 {code} {phrase}\r\nServer: {SERVER}\r\nDate: {}\r\n", crate::remote::date())
}
/// send_error: http.server's own page for a refusal, with the message in place of the phrase when one is given.
fn write_error(w: &mut TcpStream, code: u16, msg: Option<&str>) {
    let known = RESPONSES.iter().find(|r| r.0 == code);
    let message = msg.unwrap_or_else(|| known.map_or("???", |r| r.1));
    let escape = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let page = format!("<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        \
        <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {}.</p>\n        <p>Error code explanation: {code} - {}.</p>\n    </body>\n</html>\n",
        escape(message), escape(known.map_or("???", |r| r.2)));
    let head = format!("{}Connection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n", status_head(code, Some(message)), page.len());
    let _ = w.write_all((head + &page).as_bytes());
    let _ = w.flush();
    let _ = w.shutdown(Shutdown::Write);
}

fn drain_and_refuse(r: &mut BufReader<TcpStream>, headers: &[(String, String)], code: u16) {
    let lengths: Vec<&str> = headers.iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.as_str())
        .collect();
    if lengths.len() == 1 {
        let cl = lengths[0];
        if cl.len() <= 10 && cl.is_ascii() && cl.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = cl.parse::<usize>() {
                let _ = r.get_mut().set_read_timeout(Some(Duration::from_millis(200)));
                let mut left = n.min(1 << 20);
                let mut buf = [0u8; 8192];
                while left > 0 {
                    let want = left.min(buf.len());
                    match r.read(&mut buf[..want]) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => left -= k,
                    }
                }
            }
        }
    }
    write_error(r.get_mut(), code, None);
}

fn read_request_head(r: &mut BufReader<TcpStream>) -> io::Result<Option<(String, String, Vec<(String, String)>)>> {
    let mut line = String::new();
    let n = r.read_line(&mut line)?;
    if n == 0 { return Ok(None) }
    if line.len() > MAX_HEAD_BYTES { return Err(io::Error::new(io::ErrorKind::InvalidData, "request line too long")) }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.split(' ');
    let (Some(method), Some(target), Some(_ver), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed request line"));
    };
    let mut headers = Vec::new();
    let mut total = line.len();
    loop {
        let mut hline = String::new();
        let k = r.read_line(&mut hline)?;
        if k == 0 { return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof in headers")) }
        total += k;
        if total > MAX_HEAD_BYTES || headers.len() >= MAX_HEADERS {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "headers too large"));
        }
        let t = hline.trim_end_matches(['\r', '\n']);
        if t.is_empty() { break }
        if t.starts_with([' ', '\t']) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "obsolete line folding"));
        }
        let Some((name, val)) = t.split_once(':') else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed header"));
        };
        if name.is_empty() || name.bytes().any(|b| b <= 32 || b >= 127) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid header name"));
        }
        headers.push((name.to_string(), val.trim().to_string()));
    }
    Ok(Some((method.to_string(), target.to_string(), headers)))
}

/// data[field]=max(1,min(32768,int(data[field]))): a number is cut to a whole one, text is read as int() reads it, and
/// true counts as 1. Anything else is the TypeError or ValueError that refuses the request.
fn clamp_int_field(obj: &mut Map<String, V>, field: &str) -> std::result::Result<(), ()> {
    let Some(val) = obj.get(field) else { return Ok(()) };
    let n: i64 = match val {
        V::String(s) => crate::prefs::py_int(crate::py_strip(s)).ok_or(())?,
        other => crate::py_int(other).map_err(|_| ())?,
    };
    obj.insert(field.into(), json!(n.clamp(1, 32768)));
    Ok(())
}

fn handle_conn(stream: TcpStream, s: &State) -> io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(25)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(25)));
    let mut r = BufReader::new(stream);
    let (method, target, headers) = match read_request_head(&mut r) {
        Ok(Some(head)) => head,
        Ok(None) => return Ok(()),
        Err(_) => { write_error(r.get_mut(), 400, None); return Ok(()) }
    };
    if method != "POST" {
        write_error(r.get_mut(), 501, Some(&format!("Unsupported method ({})", crate::py_repr(&method))));
        return Ok(());
    }
    // Reject any Transfer-Encoding header (including empty or duplicate) and require exactly one Content-Length.
    let has_te = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"));
    let cl_all: Vec<&str> = headers.iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.as_str())
        .collect();
    if has_te || cl_all.len() != 1 {
        drain_and_refuse(&mut r, &headers, 411);
        return Ok(());
    }
    let cl = cl_all[0].trim();
    if cl.is_empty() || cl.len() > 10 || !cl.is_ascii() || !cl.bytes().all(|b| b.is_ascii_digit()) {
        drain_and_refuse(&mut r, &headers, 400);
        return Ok(());
    }
    // Constant-time token check on the first path segment.
    let stripped = target.trim_start_matches('/');
    let (prefix, rest) = match stripped.split_once('/') {
        Some((p, tail)) => (p, tail),
        None => (stripped, ""),
    };
    if !ct_eq(prefix.as_bytes(), s.token.as_bytes()) {
        drain_and_refuse(&mut r, &headers, 403);
        return Ok(());
    }
    let path_no_q = rest.split_once('?').map_or(rest, |(p, _)| p);
    let path = unquote_path(&format!("/{path_no_q}"));
    if path != expected_path(&s.tool, &s.model) {
        drain_and_refuse(&mut r, &headers, 404);
        return Ok(());
    }
    let Ok(n) = cl.parse::<usize>() else {
        drain_and_refuse(&mut r, &headers, 400);
        return Ok(());
    };
    if n == 0 || n > MAX_BODY {
        drain_and_refuse(&mut r, &headers, 413);
        return Ok(());
    }
    let mut body = vec![0u8; n];
    if r.read_exact(&mut body).is_err() {
        write_error(r.get_mut(), 400, None);
        return Ok(());
    }
    let mut data: V = match serde_json::from_slice(&body) {
        Ok(v @ V::Object(_)) => v,
        _ => { write_error(r.get_mut(), 400, None); return Ok(()) }
    };
    if s.tool == "AWS CLI" {
        let ok = data.get("messages")
            .and_then(V::as_array)
            .and_then(|m| m.first())
            .and_then(|m| m.get("content"))
            .and_then(V::as_array)
            .and_then(|c| c.first())
            .and_then(|c| c.get("text"))
            .and_then(V::as_str)
            .is_some();
        if !ok {
            write_error(r.get_mut(), 400, None);
            return Ok(());
        }
    } else {
        let obj = data.as_object_mut().unwrap();
        if obj.get("model").and_then(V::as_str) != Some(s.model.as_str()) {
            write_error(r.get_mut(), 403, None);
            return Ok(());
        }
        if obj.get("mcp_servers").is_some_and(crate::truthy)
            || obj.get("container").is_some_and(crate::truthy)
            || obj.get("previous_response_id").is_some_and(crate::truthy)
        {
            write_error(r.get_mut(), 400, None);
            return Ok(());
        }
        if let Some(tools) = obj.get("tools") {
            // tools=data.get('tools') or []: an empty or false value of any kind is no tools at all.
            if crate::truthy(tools) {
                let Some(arr) = tools.as_array() else {
                    write_error(r.get_mut(), 400, None);
                    return Ok(());
                };
                for x in arr {
                    let Some(m) = x.as_object() else { write_error(r.get_mut(), 400, None); return Ok(()) };
                    let kind = match m.get("type") {
                        None => "custom",
                        Some(V::String(t)) => t.as_str(),
                        Some(_) => { write_error(r.get_mut(), 400, None); return Ok(()) }
                    };
                    if !matches!(kind, "function" | "custom" | "namespace") {
                        write_error(r.get_mut(), 400, None);
                        return Ok(());
                    }
                }
            }
        }
        if s.tool == "Codex" {
            obj.insert("store".into(), json!(false));
        }
        for field in ["max_tokens", "max_output_tokens", "max_completion_tokens"] {
            if clamp_int_field(obj, field).is_err() {
                write_error(r.get_mut(), 400, None);
                return Ok(());
            }
        }
    }
    {
        let mut left = s.left.lock().unwrap();
        if *left == 0 {
            write_error(r.get_mut(), 429, None);
            return Ok(());
        }
        *left -= 1;
    }
    let mut started = false;
    let out = r.get_mut();
    let res = (s.route)(&s.tool, &s.model, &s.key, data, &mut |status, mime, stream| {
        // Only a JSON answer or an event stream goes back to the guest. Anything else is a ValueError here.
        if mime != "application/json" && mime != "text/event-stream" { return Err(raised("ValueError")) }
        started = true;
        let lost = |e: io::Error| raised(&catalog::py_name(&e));
        let head = format!("{}Content-Type: {mime}\r\nConnection: close\r\n\r\n", status_head(status, None));
        out.write_all(head.as_bytes()).map_err(lost)?;
        let mut buf = [0u8; 16384];
        loop {
            let n = stream.read(&mut buf).map_err(lost)?;
            if n == 0 { break }
            out.write_all(&buf[..n]).map_err(lost)?;
        }
        out.flush().map_err(lost)?;
        Ok(())
    });
    if let Err(ex) = res {
        *s.failure.lock().unwrap() = Some(if ex == Fail::Stopped { "Stopped".into() } else { ex.msg() });
        if !started {
            write_error(out, 502, Some("Model request failed"));
        }
    } else {
        let _ = out.shutdown(Shutdown::Both);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Response;
    use std::io::Cursor;

    fn send_raw(port: u16, raw: &[u8]) -> Vec<u8> {
        let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        sock.write_all(raw).unwrap();
        let _ = sock.shutdown(Shutdown::Write);
        let mut resp = Vec::new();
        let _ = sock.read_to_end(&mut resp);
        resp
    }

    fn status_line(resp: &[u8]) -> String {
        let end = resp.windows(2).position(|w| w == b"\r\n").unwrap_or(resp.len());
        String::from_utf8_lossy(&resp[..end]).into_owned()
    }

    fn ok_route(log: Arc<Mutex<Vec<V>>>) -> RouteFn {
        Arc::new(move |_tool, _model, _key, data, send| {
            log.lock().unwrap().push(data);
            let mut body = Cursor::new(b"{}".as_slice());
            send(200, "application/json", &mut body)
        })
    }

    #[test]
    fn test_cli_gate_rejects_duplicate_transfer_encoding() {
        // Exact mirror of test_redteam.py::test_cli_gate_rejects_duplicate_transfer_encoding.
        let forwarded = Arc::new(Mutex::new(Vec::<V>::new()));
        let srv = Bridge::start("Claude Code", "claude-haiku-5-5", "sk-test", ok_route(Arc::clone(&forwarded))).unwrap();
        let body = json!({"model": "claude-haiku-5-5"}).to_string();
        let req = format!(
            "POST /{}/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: \r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\n\r\n{body}",
            srv.token(), body.len()
        );
        let resp = send_raw(srv.port(), req.as_bytes());
        let first = status_line(&resp);
        assert!(first.contains(" 411 "), "expected 411, got {first:?}");
        assert!(forwarded.lock().unwrap().is_empty());

        // Also reject single Transfer-Encoding, lowercase smuggling, missing Content-Length, and duplicate Content-Length.
        for bad in [
            format!("POST /{}/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\ntransfer-encoding: chunked\r\nContent-Length: {}\r\n\r\n{body}", srv.token(), body.len()),
            format!("POST /{}/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n{body}", srv.token()),
            format!("POST /{}/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nContent-Length: {}\r\n\r\n{body}", srv.token(), body.len(), body.len()),
        ] {
            let r = status_line(&send_raw(srv.port(), bad.as_bytes()));
            assert!(r.contains(" 411 "), "expected 411 for {bad:?}, got {r:?}");
        }
        assert!(forwarded.lock().unwrap().is_empty());
    }

    /// test_policy.py::test_proxy_rejects: a wrong token, path or model is refused, and nothing is sent on.
    #[test]
    fn test_cli_gate_token_path_model_framing_and_budget() {
        // Unsupported tool or invalid model ID rejected before binding.
        let dummy = ok_route(Arc::new(Mutex::new(vec![])));
        assert!(Bridge::start("UnknownCLI", "claude-haiku-5-5", "k", Arc::clone(&dummy)).is_err());
        assert!(Bridge::start("Claude Code", "../bad model", "k", Arc::clone(&dummy)).is_err());

        let forwarded = Arc::new(Mutex::new(Vec::<V>::new()));
        let srv = Bridge::start("Codex", "gpt-5.4", "sk-openai-secret", ok_route(Arc::clone(&forwarded))).unwrap();
        let good_body = json!({
            "model": "gpt-5.4",
            "store": true,
            "max_output_tokens": 999999,
            "tools": [{"type": "function", "name": "f"}, {"name": "implicit_custom"}]
        }).to_string();

        // Wrong token -> 403.
        let req_bad_tok = format!("POST /wrongtoken/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{good_body}", good_body.len());
        assert!(status_line(&send_raw(srv.port(), req_bad_tok.as_bytes())).contains(" 403 "));

        // Wrong path -> 404.
        let req_bad_path = format!("POST /{}/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{good_body}", srv.token(), good_body.len());
        assert!(status_line(&send_raw(srv.port(), req_bad_path.as_bytes())).contains(" 404 "));

        // Non-numeric Content-Length -> 400; zero Content-Length -> 413; >12MiB -> 413.
        let req_bad_cl = format!("POST /{}/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: -5\r\n\r\n", srv.token());
        assert!(status_line(&send_raw(srv.port(), req_bad_cl.as_bytes())).contains(" 400 "));
        let req_zero = format!("POST /{}/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n", srv.token());
        assert!(status_line(&send_raw(srv.port(), req_zero.as_bytes())).contains(" 413 "));
        let req_huge = format!("POST /{}/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n", srv.token(), MAX_BODY + 1);
        assert!(status_line(&send_raw(srv.port(), req_huge.as_bytes())).contains(" 413 "));

        // Wrong model inside body -> 403.
        let wrong_model = json!({"model": "gpt-4o"}).to_string();
        let req_wm = format!("POST /{}/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{wrong_model}", srv.token(), wrong_model.len());
        assert!(status_line(&send_raw(srv.port(), req_wm.as_bytes())).contains(" 403 "));

        // Forbidden fields and disallowed tool types -> 400.
        for bad_json in [
            json!({"model": "gpt-5.4", "mcp_servers": [{"url": "http://x"}]}),
            json!({"model": "gpt-5.4", "container": "c1"}),
            json!({"model": "gpt-5.4", "previous_response_id": "resp_1"}),
            json!({"model": "gpt-5.4", "tools": [{"type": "web_search"}]}),
        ] {
            let b = bad_json.to_string();
            let req = format!("POST /{}/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{b}", srv.token(), b.len());
            assert!(status_line(&send_raw(srv.port(), req.as_bytes())).contains(" 400 "), "accepted {b}");
        }
        assert!(forwarded.lock().unwrap().is_empty());

        // Valid request passes, forces store=false and clamps max_output_tokens=32768.
        let req_ok = format!("POST /{}/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{good_body}", srv.token(), good_body.len());
        assert!(status_line(&send_raw(srv.port(), req_ok.as_bytes())).contains(" 200 "));
        {
            let got = forwarded.lock().unwrap();
            assert_eq!(got.len(), 1);
            assert_eq!(got[0]["store"], json!(false));
            assert_eq!(got[0]["max_output_tokens"], json!(32768));
        }

        // Exhaust remaining 19 requests; 21st returns 429.
        for _ in 1..MAX_REQUESTS {
            assert!(status_line(&send_raw(srv.port(), req_ok.as_bytes())).contains(" 200 "));
        }
        assert!(status_line(&send_raw(srv.port(), req_ok.as_bytes())).contains(" 429 "));
        assert_eq!(srv.left(), 0);
    }

    #[test]
    fn test_cli_fixture_routes_and_session_requests() {
        // Offline counterpart of cli_test.py: verifies all 4 CLI routes, SSE/JSON streaming, percent-encoded Bedrock paths, and Claude Code session payload.
        let responder: RouteFn = Arc::new(|tool, model, _key, data, send| {
            if tool == "AWS CLI" {
                let msg = json!({
                    "output": {"message": {"role": "assistant", "content": [{"text": "VM_OK"}]}},
                    "stopReason": "end_turn",
                    "usage": {"inputTokens": 10, "outputTokens": 2, "totalTokens": 12},
                    "metrics": {"latencyMs": 1}
                }).to_string();
                let mut cur = Cursor::new(msg.into_bytes());
                return send(200, "application/json", &mut cur);
            }
            if data["stream"] == json!(true) {
                let sse = format!("event: content_block_delta\ndata: {}\n\n", json!({"model": model, "delta": "VM_OK"}));
                let mut cur = Cursor::new(sse.into_bytes());
                return send(200, "text/event-stream", &mut cur);
            }
            let msg = json!({"model": model, "text": "VM_OK"}).to_string();
            let mut cur = Cursor::new(msg.into_bytes());
            send(200, "application/json", &mut cur)
        });

        let cases = [
            ("AWS CLI", "us.amazon.nova-2-lite-v1:0", "/model/us.amazon.nova-2-lite-v1%3A0/converse", json!({"messages": [{"role": "user", "content": [{"text": "Reply VM_OK"}]}]})),
            ("Claude Code", "claude-sonnet-5-5", "/v1/messages", json!({"model": "claude-sonnet-5-5", "stream": true})),
            ("Codex", "gpt-5.4", "/v1/responses", json!({"model": "gpt-5.4", "stream": false})),
            ("OpenCode", "deepseek-v4-pro", "/v1/chat/completions", json!({"model": "deepseek-v4-pro", "stream": true})),
        ];
        for (tool, model, url_path, payload) in cases {
            let srv = Bridge::start(tool, model, "fake_key", Arc::clone(&responder)).unwrap();
            let body = payload.to_string();
            let req = format!("POST /{}{url_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}", srv.token(), body.len());
            let resp = send_raw(srv.port(), req.as_bytes());
            let text = String::from_utf8_lossy(&resp);
            assert!(status_line(&resp).contains(" 200 "), "{tool}: {text}");
            assert!(text.contains("VM_OK"), "{tool}: {text}");
        }

        // Disallowed MIME type from upstream rejected with 502.
        let bad_mime: RouteFn = Arc::new(|_, _, _, _, send| {
            let mut cur = Cursor::new(b"<html>bad</html>".as_slice());
            send(200, "text/html", &mut cur)
        });
        let srv_mime = Bridge::start("Claude Code", "claude-sonnet-5-5", "fake_key", bad_mime).unwrap();
        let body = json!({"model": "claude-sonnet-5-5"}).to_string();
        let req = format!("POST /{}/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}", srv_mime.token(), body.len());
        assert!(status_line(&send_raw(srv_mime.port(), req.as_bytes())).contains(" 502 "));

        // Claude Code guest request continuity: fresh UUID on first turn, resume=true on second turn, cache_ttl passed, >32KB refused.
        let (req1, sid1) = build_guest_request("tok1", "Claude Code", "claude-sonnet-5-5", "First-token-WQ11", None, "1h").unwrap();
        let sid = sid1.unwrap();
        assert_eq!(uuid_of(&sid).unwrap(), sid);
        assert_eq!(req1["resume"], json!(false));
        assert_eq!(req1["cache_ttl"], json!("1h"));
        let (req2, sid2) = build_guest_request("tok2", "Claude Code", "claude-sonnet-5-5", "Second-token-XY33", Some(&sid), "off").unwrap();
        assert_eq!(sid2.as_deref(), Some(sid.as_str()));
        assert_eq!(req2["resume"], json!(true));
        assert_eq!(req2["cache_ttl"], json!("off"));
        assert!(build_guest_request("tok", "Claude Code", "claude-sonnet-5-5", &"x".repeat(MAX_PROMPT_BYTES + 1), None, "1h").is_err());
    }

    #[test]
    fn claude_stop_attempts_fork_from_the_last_committed_native_session() {
        let stable = uuid_v4();
        let committed = uuid_v4();
        let create = || build_guest_request("t", "Claude Code", "m", "next", Some(&stable), "1h").unwrap();
        let (mut cancelled, chat_id) = create();
        let discarded_id = claude_attempt(&mut cancelled, Some(&committed)).unwrap();
        let (mut next, next_chat_id) = create();
        let next_id = claude_attempt(&mut next, Some(&committed)).unwrap();
        assert_eq!(chat_id, next_chat_id);
        assert_eq!(next["fork_from"], json!(committed));
        assert_eq!(cancelled["fork_from"], next["fork_from"]);
        assert_eq!(next["sid"], json!(next_id));
        assert_ne!(discarded_id, next_id);
        assert_ne!(next_id, committed);
        let (mut first, first_id) = build_guest_request("t", "Claude Code", "m", "first", None, "1h").unwrap();
        assert_eq!(Some(claude_attempt(&mut first, None).unwrap()), first_id);
        assert!(first.get("fork_from").is_none());
    }

    #[test]
    fn test_profile_and_keys_stay_on_desktop() {
        // Verifies host-side secret isolation: user's AWS profile and API keys never enter guest payload or leak in gate responses / sanitized output.
        let secret_key = "sk-ant-SECRET-DESKTOP-KEY-9999";
        let secret_profile = "SECRET_PROFILE_XYZ";

        // 1. Guest request JSON contains only ephemeral token, tool, model, prompt (no keys, no AWS profile/region).
        for tool in ["AWS CLI", "Claude Code", "Codex", "OpenCode"] {
            let (req, _) = build_guest_request("ephemeral-tok", tool, "claude-sonnet-5-5", "hello", None, "1h").unwrap();
            let dumped = req.to_string();
            assert!(!dumped.contains(secret_key));
            assert!(!dumped.contains(secret_profile));
            assert!(req.get("key").is_none() && req.get("profile").is_none() && req.get("region").is_none());
        }

        // 2. When a host route fails with an error mentioning the local profile/key, the HTTP response sent to the guest is generic 502 and never leaks the profile or key.
        let failing_route: RouteFn = Arc::new(move |_, _, _, _, _| {
            Err(Fail::Error(format!("ProfileNotFound: {secret_profile} using {secret_key}")))
        });
        let srv = Bridge::start("AWS CLI", "us.amazon.nova-2-lite-v1:0", secret_key, failing_route).unwrap();
        let body = json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}]}).to_string();
        let req = format!("POST /{}/model/us.amazon.nova-2-lite-v1%3A0/converse HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}", srv.token(), body.len());
        let resp = send_raw(srv.port(), req.as_bytes());
        let resp_str = String::from_utf8_lossy(&resp);
        assert!(status_line(&resp).contains(" 502 "), "{resp_str}");
        assert!(resp_str.contains("Model request failed"), "{resp_str}");
        assert!(!resp_str.contains(secret_profile), "leaked profile to guest: {resp_str}");
        assert!(!resp_str.contains(secret_key), "leaked key to guest: {resp_str}");

        // 3. sanitize_output redacts token and API key, removes NUL & ANSI CSI escapes.
        let raw = format!("\x1b[31merr\x1b[0m tok={} key={}\0ok", srv.token(), secret_key);
        let clean = sanitize_output(raw.as_bytes(), srv.token(), secret_key, Some("upstream failed"));
        assert!(!clean.contains(srv.token()));
        assert!(!clean.contains(secret_key));
        assert!(!clean.contains('\0'));
        assert!(!clean.contains("\x1b["));
        assert!(clean.contains("tok=[session]"));
        assert!(clean.contains("key=[key]"));
        assert!(clean.contains("Provider error: upstream failed"));

        // 4. forward_http adds credentials strictly on host outbound request and refuses 3xx redirects.
        struct FakeTransport { status: u16, seen: Mutex<Vec<(String, String, Vec<(String, String)>)>> }
        impl Transport for FakeTransport {
            fn post(&self, r: &Request, _stop: &Stop) -> io::Result<Response> {
                self.seen.lock().unwrap().push((
                    r.host.into(),
                    r.path.into(),
                    r.headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                ));
                Ok(Response {
                    status: self.status,
                    headers: vec![("Content-Type".into(), "application/json; charset=utf-8".into())],
                    body: Box::new(Cursor::new(b"{\"ok\":true}".to_vec())),
                    hook: None,
                })
            }
        }
        let ok_t = FakeTransport { status: 200, seen: Mutex::new(vec![]) };
        let mut got_mime = String::new();
        forward_http("Claude Code", secret_key, &json!({"model": "claude-sonnet-5-5"}), &ok_t, &Stop::new(), &mut |st, mime, r| {
            assert_eq!(st, 200);
            got_mime = mime.into();
            let mut b = vec![]; r.read_to_end(&mut b).unwrap();
            assert_eq!(b, b"{\"ok\":true}");
            Ok(())
        }).unwrap();
        assert_eq!(got_mime, "application/json");
        let seen = ok_t.seen.lock().unwrap();
        assert_eq!(seen[0].0, "api.anthropic.com");
        assert_eq!(seen[0].1, "/v1/messages");
        assert!(seen[0].2.iter().any(|(k, v)| k == "x-api-key" && v == secret_key));

        let redir_t = FakeTransport { status: 302, seen: Mutex::new(vec![]) };
        // ValueError('Redirect rejected'): the gate keeps the class name of anything that is not a BackendError.
        let r_err = forward_http("Codex", secret_key, &json!({"model": "gpt-5.4"}), &redir_t, &Stop::new(), &mut |_, _, _| Ok(())).unwrap_err().msg();
        assert_eq!(r_err, "ValueError");
    }

    fn answer(send: &mut dyn FnMut(u16, &str, &mut dyn Read) -> Result<()>, status: u16, mime: &str, body: &[u8]) -> Result<()> {
        send(status, mime, &mut Cursor::new(body.to_vec()))
    }
    fn post(token: &str, path: &str, body: &str, headers: Option<&[(&str, &str)]>) -> Vec<u8> {
        let mut head = format!("POST /{token}{path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        match headers { Some(h) => for (k, v) in h { head += &format!("{k}: {v}\r\n") }, None => head += &format!("Content-Length: {}\r\n", body.len()) }
        (head + "\r\n" + body).into_bytes()
    }
    /// A reply with what changes from run to run taken out: the session token, the Date, and the server's name.
    fn masked(reply: &[u8], token: &str) -> String {
        let text = String::from_utf8_lossy(reply).replace(token, "<token>");
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let head: Vec<String> = head.split("\r\n").map(|l| if l.starts_with("Date: ") { "Date: <date>".into() } else if l.starts_with("Server: ") { "Server: <server>".into() } else { l.to_string() }).collect();
        format!("{}\r\n\r\n{body}", head.join("\r\n"))
    }
    /// http.server's page for a refusal, and the reply that carries it.
    fn page(code: u16, message: &str, explain: &str) -> String {
        let body = format!("<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        \
            <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {message}.</p>\n        <p>Error code explanation: {code} - {explain}.</p>\n    </body>\n</html>\n");
        format!("HTTP/1.0 {code} {message}\r\nServer: <server>\r\nDate: <date>\r\nConnection: close\r\nContent-Type: text/html;charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}", body.len())
    }
    fn fine(status: &str, mime: &str, body: &str) -> String { format!("HTTP/1.0 {status}\r\nServer: <server>\r\nDate: <date>\r\nContent-Type: {mime}\r\nConnection: close\r\n\r\n{body}") }

    /// What the installed app's gate answers to the same requests, as checks\python-truth\cli_gate.py recorded it from
    /// cli.py itself: the status line of an HTTP/1.0 server, http.server's own page for each refusal, what the route is
    /// handed once limits and tool lists are settled, and how a failure is named for the owner. The Server header names
    /// this program where Python's names its standard library; nothing else differs.
    #[test]
    fn test_the_gate_answers_as_pythons_does() {
        // The pages, with the Content-Length Python sent for each: a check that the page here is the page there.
        let pages = [(403, "Forbidden", "Request forbidden -- authorization will not help", 349), (404, "Not Found", "Nothing matches the given URI", 330),
            (400, "Bad Request", "Bad request syntax or unsupported method", 343), (413, "Request Entity Too Large", "Entity is too large", 335),
            (411, "Length Required", "Client must specify Content-Length", 341), (501, "Unsupported method ('GET')", "Server does not support this operation", 356),
            (502, "Model request failed", "Invalid responses from another server/proxy", 355),
            (429, "Too Many Requests", "The user has sent too many requests in a given amount of time (\"rate limiting\")", 388)];
        let refusal = |code: u16| { let p = pages.iter().find(|p| p.0 == code).unwrap(); let text = page(p.0, p.1, p.2); assert!(text.contains(&format!("Content-Length: {}\r\n", p.3)), "{code}"); text };
        let seen = Arc::new(Mutex::new(Vec::<V>::new()));
        let log = seen.clone();
        let route: RouteFn = Arc::new(move |_, _, _, data, send| {
            log.lock().unwrap().push(data.clone());
            match data["mode"].as_str() {
                Some("html") => answer(send, 200, "text/html", b"<html>"),
                Some("value") => Err(raised("ValueError")),
                Some("backend") => Err(Fail::Error("Bedrock failure: ValidationException \u{b7} said".into())),
                Some("timeout") => Err(raised("TimeoutError")),
                Some("status") => answer(send, 401, "application/json", b"{\"error\":\"no\"}"),
                Some("odd") => answer(send, 299, "application/json", b"{}"),
                Some("sse") => answer(send, 200, "text/event-stream", b"data: 1\n\n"),
                Some("late") => { answer(send, 200, "application/json", b"{\"part\":")?; Err(raised("ConnectionResetError")) }
                _ => answer(send, 200, "application/json", b"{\"ok\": true}"),
            }
        });
        let s = Bridge::start("Codex", "gpt-5.4", "sk-key", route.clone()).unwrap();
        let (t, p) = (s.token().to_string(), s.port());
        let ask = |raw: Vec<u8>| masked(&send_raw(p, &raw), &t);
        let good = r#"{"model": "gpt-5.4"}"#;
        let with = |more: &str| format!(r#"{{"model": "gpt-5.4", {more}}}"#);
        let big = (MAX_BODY + 1).to_string();
        assert_eq!(ask(post("nope", "/v1/responses", good, None)), refusal(403));
        assert_eq!(ask(post(&t, "/v1/messages", good, None)), refusal(404));
        assert_eq!(seen.lock().unwrap().len(), 0);
        // The path is unquoted and its query dropped before it is compared.
        assert_eq!(ask(post(&t, "/v1/%72esponses?x=1", good, None)), fine("200 OK", "application/json", "{\"ok\": true}"));
        for (headers, code) in [(vec![("Content-Length", "-5")], 400), (vec![("Content-Length", "0")], 413), (vec![("Content-Length", big.as_str())], 413),
                                (vec![("Content-Length", "00000000002")], 400), (vec![], 411), (vec![("Content-Length", "2"), ("Content-Length", "2")], 411),
                                (vec![("Transfer-Encoding", "chunked"), ("Content-Length", "2")], 411)] {
            let body = if code == 411 { "{}" } else { "" };
            assert_eq!(ask(post(&t, "/v1/responses", body, Some(&headers[..]))), refusal(code), "{headers:?}");
        }
        assert_eq!(ask(format!("GET /{t}/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").into_bytes()), refusal(501));
        for (body, code) in [("{not json".to_string(), 400), ("[1, 2]".to_string(), 400), (r#"{"model": "gpt-4o"}"#.to_string(), 403),
                             (with(r#""mcp_servers": [{"url": "http://x"}]"#), 400), (with(r#""container": "c""#), 400), (with(r#""previous_response_id": "r""#), 400),
                             (with(r#""tools": [{"type": "web_search"}]"#), 400), (with(r#""tools": [{"type": 5}]"#), 400), (with(r#""tools": "abc""#), 400),
                             (with(r#""tools": 5"#), 400), (with(r#""tools": ["x"]"#), 400), (with(r#""max_tokens": null"#), 400), (with(r#""max_tokens": "many""#), 400)] {
            assert_eq!(ask(post(&t, "/v1/responses", &body, None)), refusal(code), "{body}");
        }
        // None of those reached the route or was counted against the run's twenty requests.
        assert_eq!((seen.lock().unwrap().len(), s.left()), (1, 19));
        // What is let through, and what the route is handed: store is switched off for Codex, the three limits are whole
        // numbers from 1 to 32768, and an empty tools value of any kind stands as it is.
        for (more, handed) in [
            ("", r#"{"model": "gpt-5.4", "store": false}"#.to_string()),
            (r#""tools": 0"#, with(r#""tools": 0, "store": false"#)), (r#""tools": false"#, with(r#""tools": false, "store": false"#)),
            (r#""tools": """#, with(r#""tools": "", "store": false"#)), (r#""tools": {}"#, with(r#""tools": {}, "store": false"#)),
            (r#""tools": [{"type": "function"}, {"name": "n"}, {"type": "namespace"}, {"type": "custom"}]"#, with(r#""tools": [{"type": "function"}, {"name": "n"}, {"type": "namespace"}, {"type": "custom"}], "store": false"#)),
            (r#""store": true, "max_tokens": 999999, "max_output_tokens": 0, "max_completion_tokens": -4"#, with(r#""store": false, "max_tokens": 32768, "max_output_tokens": 1, "max_completion_tokens": 1"#)),
            (r#""max_tokens": " 12 ", "max_output_tokens": 7.9, "max_completion_tokens": true"#, with(r#""max_tokens": 12, "max_output_tokens": 7, "max_completion_tokens": 1, "store": false"#)),
            (r#""mcp_servers": [], "container": "", "previous_response_id": null"#, with(r#""mcp_servers": [], "container": "", "previous_response_id": null, "store": false"#)),
        ] {
            let body = if more.is_empty() { good.to_string() } else { with(more) };
            assert_eq!(ask(post(&t, "/v1/responses", &body, None)), fine("200 OK", "application/json", "{\"ok\": true}"), "{more}");
            assert_eq!(crate::dumps(seen.lock().unwrap().last().unwrap()), handed);
        }
        assert_eq!(s.left(), 10);
        // What a route does with a request, and what is kept for the owner. A reply of another kind and a redirect are
        // ValueErrors; a BackendError is kept in its own words; a status the provider chose goes back as it came.
        let failed = refusal(502);
        for (mode, reply, failure) in [
            ("html", failed.clone(), Some("ValueError")), ("value", failed.clone(), Some("ValueError")),
            ("backend", failed.clone(), Some("Bedrock failure: ValidationException \u{b7} said")), ("timeout", failed.clone(), Some("TimeoutError")),
            ("status", fine("401 Unauthorized", "application/json", "{\"error\":\"no\"}"), None), ("odd", fine("299 ", "application/json", "{}"), None),
            ("sse", fine("200 OK", "text/event-stream", "data: 1\n\n"), None), ("late", fine("200 OK", "application/json", "{\"part\":"), Some("ConnectionResetError")),
        ] {
            let one = Bridge::start("Codex", "gpt-5.4", "sk-key", route.clone()).unwrap();
            let got = masked(&send_raw(one.port(), &post(one.token(), "/v1/responses", &with(&format!(r#""mode": "{mode}""#)), None)), one.token());
            assert_eq!(got, reply, "{mode}");
            assert_eq!(one.failure().as_deref(), failure, "{mode}");
            assert_eq!(one.left(), 19, "{mode}");
        }
        while s.left() > 0 { ask(post(&t, "/v1/responses", good, None)); }
        assert_eq!(ask(post(&t, "/v1/responses", good, None)), refusal(429));
        // The AWS CLI: only a Converse request for the one model, whose first message begins with text.
        let aws = Bridge::start("AWS CLI", "us.amazon.nova-2-lite-v1:0", "", route.clone()).unwrap();
        let ask = |path: &str, body: &str| masked(&send_raw(aws.port(), &post(aws.token(), path, body, None)), aws.token());
        let quoted = "/model/us.amazon.nova-2-lite-v1%3A0/converse";
        let before = seen.lock().unwrap().len();
        assert_eq!(ask(quoted, r#"{"messages": [{"role": "user", "content": [{"text": "hi"}]}]}"#), fine("200 OK", "application/json", "{\"ok\": true}"));
        for body in [r#"{"messages": [{"role": "user", "content": [{"text": 5}]}]}"#, r#"{"model": "x"}"#, "[1]"] { assert_eq!(ask(quoted, body), refusal(400), "{body}"); }
        assert_eq!(ask("/model/us.amazon.nova-2-lite-v1:0/converse", r#"{"messages": [{"content": [{"text": "hi"}]}]}"#), fine("200 OK", "application/json", "{\"ok\": true}"));
        assert_eq!(seen.lock().unwrap().len(), before + 2);
        for (tool, model) in [("Nope", "gpt-5.4"), ("Codex", "../bad model"), ("Codex", "")] {
            assert_eq!(Bridge::start(tool, model, "", route.clone()).err().map(|e| e.msg()).as_deref(), Some("Unsupported tool or model ID"), "{tool} {model}");
        }
        assert_eq!(providers(), [("Claude Code", "Anthropic"), ("Codex", "OpenAI"), ("OpenCode", "Zen"), ("AWS CLI", "Bedrock")]);
    }

    /// cli_test.py's respond(): a fixed answer in each provider's own form, streamed when the client asks for a stream.
    fn respond(tool: &str, model: &str, data: &V, send: &mut dyn FnMut(u16, &str, &mut dyn Read) -> Result<()>) -> Result<()> {
        println!("Received {tool} {model}");
        let usage = json!({"input_tokens": 100, "output_tokens": 8});
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let with = |base: &V, more: V| { let mut v = base.clone(); for (k, x) in more.as_object().unwrap() { v[k.as_str()] = x.clone() } v };
        let (msg, events) = match tool {
            "AWS CLI" => return answer(send, 200, "application/json", crate::dumps(&json!({"output": {"message": {"role": "assistant", "content": [{"text": "VM_OK"}]}},
                "stopReason": "end_turn", "usage": {"inputTokens": 10, "outputTokens": 2, "totalTokens": 12}, "metrics": {"latencyMs": 1}})).as_bytes()),
            "Claude Code" => {
                let msg = json!({"id": "msg_mock", "type": "message", "role": "assistant", "model": model, "content": [], "stop_reason": null, "stop_sequence": null, "usage": usage});
                let events = vec![json!({"type": "message_start", "message": msg}), json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                    json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "VM_OK"}}), json!({"type": "content_block_stop", "index": 0}),
                    json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": usage}), json!({"type": "message_stop"})];
                (with(&msg, json!({"content": [{"type": "text", "text": "VM_OK"}], "stop_reason": "end_turn"})), events)
            }
            "Codex" => {
                let item = json!({"type": "message", "id": "msg_01", "role": "assistant", "content": [{"type": "output_text", "text": "VM_OK", "annotations": []}], "status": "completed"});
                let msg = json!({"id": "resp_01", "object": "response", "model": model, "created_at": now, "status": "completed", "output": [item],
                    "usage": {"input_tokens": 100, "output_tokens": 8, "total_tokens": 108}});
                let events = vec![json!({"type": "response.created", "response": with(&msg, json!({"status": "in_progress", "output": []}))}),
                    json!({"type": "response.output_item.added", "output_index": 0, "item": with(&item, json!({"content": []}))}),
                    json!({"type": "response.output_text.delta", "item_id": "msg_01", "output_index": 0, "content_index": 0, "delta": "VM_OK"}),
                    json!({"type": "response.output_item.done", "output_index": 0, "item": item}), json!({"type": "response.completed", "response": msg})];
                (msg, events)
            }
            _ => {
                let base = json!({"id": "chatcmpl-12345", "created": now, "model": model, "object": "chat.completion.chunk"});
                let events = vec![with(&base, json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": "VM_OK"}, "finish_reason": null}]})),
                    with(&base, json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}))];
                (with(&base, json!({"object": "chat.completion", "choices": [{"index": 0, "message": {"role": "assistant", "content": "VM_OK"}, "finish_reason": "stop"}]})), events)
            }
        };
        if !data.get("stream").is_some_and(crate::truthy) { return answer(send, 200, "application/json", crate::dumps(&msg).as_bytes()) }
        let mut buf = String::new();
        for e in &events {
            if let Some(kind) = e.get("type").and_then(V::as_str) { buf += &format!("event: {kind}\n") }
            buf += &format!("data: {}\n\n", crate::dumps(e));
        }
        if tool == "OpenCode" { buf += "data: [DONE]\n\n" }
        answer(send, 200, "text/event-stream", buf.as_bytes())
    }

    /// cli_test.py: the real Linux clients in the real VM, each given one prompt and answered by respond() on this
    /// computer. Nothing leaves it: the route is local and the key is a made-up word. Each client must exit 0 having
    /// printed VM_OK. Claude Code is run again after the VM is closed and the chat reopened: the session is the same
    /// one, the chat itself gains no message, the client sends the first prompt once more along with the second, and
    /// the hourly cache marker is there. With the cache at five minutes and then off, the hourly marker is gone, and
    /// with it off no cache marker is sent at all.
    ///
    /// It boots a VM with the tool image, so it runs only when asked for by name. BF_CLI_VM_ROOT names a folder that
    /// holds runtime\ (with cli.sqfs) and source\cli.sha256 and source\cli_runner.py.
    #[test]
    #[ignore = "boots the VM with the tool image; set BF_CLI_VM_ROOT"]
    fn test_real_linux_clients_against_local_fixtures() {
        use crate::ledger::{quiet, Session};
        let root = std::path::PathBuf::from(std::env::var("BF_CLI_VM_ROOT").expect("BF_CLI_VM_ROOT"));
        let folder = std::env::temp_dir().join(format!("bf-cli-vm-{}", crate::token_hex(6)));
        std::fs::create_dir_all(&folder).unwrap();
        let mut m = Machine::new(folder.clone(), Box::new(|t| println!("{t}")), guest::Paths::installed(&root));
        let models = [("Claude Code", "claude-sonnet-5-5"), ("Codex", "gpt-5.4"), ("OpenCode", "deepseek-v4-pro"), ("AWS CLI", "us.amazon.nova-2-lite-v1:0")];
        let plain: RouteFn = Arc::new(|tool, model, _, data, send| respond(tool, model, &data, send));
        let mut bad: Vec<String> = vec![];
        for tool in ["AWS CLI", "Claude Code", "Codex", "OpenCode"] {
            let model = models.iter().find(|x| x.0 == tool).unwrap().1;
            // threading.Timer(90 if tool=='Claude Code' else 45, stop.set), cancelled when the client's turn is over.
            let stop = Stop::new();
            let (cancel, cancelled) = mpsc::channel::<()>();
            let timer = { let stop = stop.clone(); let limit = Duration::from_secs(if tool == "Claude Code" { 90 } else { 45 });
                thread::spawn(move || if cancelled.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) { stop.set() }) };
            let began = Instant::now();
            let outcome = (|| -> std::result::Result<(String, i32), String> {
                if tool != "Claude Code" { return run_cli(&mut m, tool, model, "Reply VM_OK", "fake_key", &stop, plain.clone(), None, "1h").map_err(|e| e.msg()) }
                let path = folder.join("cli.jsonl");
                let open = || -> Shared { Arc::new(Mutex::new(Session::open(&path, quiet()).unwrap())) };
                let seen = Arc::new(Mutex::new(Vec::<V>::new()));
                let route: RouteFn = { let seen = seen.clone(); Arc::new(move |tool, model, _, data, send| { seen.lock().unwrap().push(data.clone()); respond(tool, model, &data, send) }) };
                let need = |ok: bool, what: String| if ok { Ok(()) } else { Err(what) };
                let chat = open();
                let (out, rc) = run_cli(&mut m, tool, model, "First-token-WQ11. Reply VM_OK", "fake_key", &stop, route.clone(), Some(&chat), "1h").map_err(|e| e.msg())?;
                need(rc == 0 && out.contains("VM_OK"), format!("first {rc} {out:?}"))?;
                let sid = chat.lock().unwrap().cli_threads.get(model).cloned().ok_or("no session noted")?;
                m.close().map_err(|e| e.msg())?;
                drop(chat);
                let chat = open();
                let (out, rc) = run_cli(&mut m, tool, model, "Second-token-XY33. Reply VM_OK", "fake_key", &stop, route.clone(), Some(&chat), "1h").map_err(|e| e.msg())?;
                need(rc == 0 && out.contains("VM_OK"), format!("second {rc} {out:?}"))?;
                need(chat.lock().unwrap().cli_threads.get(model) == Some(&sid) && chat.lock().unwrap().messages.is_empty(), "the session changed or the chat gained a message".into())?;
                let last = seen.lock().unwrap().last().cloned().ok_or("no request seen")?;
                let body = crate::dumps(&last["messages"]);
                need(body.matches("First-token-WQ11").count() == 1 && body.contains("Second-token-XY33"), body.chars().take(300).collect())?;
                need(crate::dumps(&last).contains("\"ttl\": \"1h\""), "No hourly cache marker".into())?;
                let mut last_out = (out, rc);
                for mode in ["5m", "off"] {
                    let (out, rc) = run_cli(&mut m, tool, model, "Reply VM_OK", "fake_key", &stop, route.clone(), Some(&chat), mode).map_err(|e| e.msg())?;
                    need(rc == 0 && out.contains("VM_OK") && chat.lock().unwrap().cli_threads.get(model) == Some(&sid), format!("{mode} {rc} {out:?}"))?;
                    let payload = crate::dumps(seen.lock().unwrap().last().unwrap());
                    need(!payload.contains("\"ttl\": \"1h\""), format!("{mode}: hourly marker"))?;
                    need(payload.contains("\"cache_control\"") == (mode != "off"), format!("{mode}: cache_control"))?;
                    last_out = (out, rc);
                }
                println!("PASS Claude Code native session across VM restart and all cache settings");
                Ok(last_out)
            })();
            drop(cancel);
            timer.join().unwrap();
            match outcome {
                Ok((out, rc)) => {
                    let tail: String = out.chars().rev().take(650).collect::<Vec<_>>().into_iter().rev().collect();
                    println!("{tool} {rc} {tail:?} in {:.1}s", began.elapsed().as_secs_f64());
                    if rc != 0 || !out.contains("VM_OK") { bad.push(tool.into()) }
                }
                Err(e) => { println!("{tool}: {}", e.chars().take(350).collect::<String>()); bad.push(tool.into()) }
            }
        }
        let closed = m.close();
        let _ = std::fs::remove_dir_all(&folder);
        assert!(bad.is_empty(), "{bad:?}");
        closed.unwrap();
    }

    /// run_cli's client process, with a stand-in for the SSH client: the request goes in on stdin and stdin is then
    /// closed, what the client prints on either stream comes back as one, and its exit code with it. Stop ends the run
    /// within one look, and so does the limit, each with Python's own error. A stopped client is killed.
    #[test]
    fn test_a_run_hands_over_the_request_and_ends_on_stop_or_at_its_limit() {
        use std::process::Command;
        // Echoes what it is sent, says a word on its error stream, and exits 3.
        let echo = || if cfg!(windows) { let mut c = Command::new("cmd"); c.args(["/c", "findstr . & echo err 1>&2 & exit 3"]); c }
                      else { let mut c = Command::new("sh"); c.args(["-c", "cat; echo err >&2; exit 3"]); c };
        let idle = || if cfg!(windows) { let mut c = Command::new("ping"); c.args(["-n", "30", "127.0.0.1"]); c } else { let mut c = Command::new("sleep"); c.arg("30"); c };
        let (buf, rc) = attend(begin(echo(), b"{\"token\": \"t\", \"prompt\": \"caf\\u00e9\"}\n".to_vec()).unwrap(), &Stop::new(), Duration::from_secs(20)).unwrap();
        let text = String::from_utf8_lossy(&buf).replace("\r\n", "\n");
        assert_eq!(rc, 3);
        assert!(text.contains("{\"token\": \"t\", \"prompt\": \"caf\\u00e9\"}\n") && text.contains("err"), "{text:?}");
        // Stop, set while the client is still running.
        let stop = Stop::new();
        let setter = { let stop = stop.clone(); thread::spawn(move || { thread::sleep(Duration::from_millis(500)); stop.set() }) };
        let began = Instant::now();
        assert_eq!(attend(begin(idle(), vec![]).unwrap(), &stop, Duration::from_secs(20)).unwrap_err(), Fail::Stopped);
        assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
        setter.join().unwrap();
        // The limit: 305 seconds in the app, half a second here.
        let began = Instant::now();
        assert_eq!(attend(begin(idle(), vec![]).unwrap(), &Stop::new(), Duration::from_millis(500)).unwrap_err(), Fail::Timeout("CLI deadline exceeded".into()));
        assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
        // A client that cannot be started is an error at once, and no run.
        assert!(begin(Command::new("bf-no-such-client"), vec![]).is_err());
        // The request the guest runner reads, as json.dumps writes it, and the session a chat keeps for a model: read
        // as uuid.UUID reads it, so a saved form with braces or capitals continues the same session.
        let (req, sid) = build_guest_request("tok", "Claude Code", "claude-sonnet-5-5", "caf\u{e9}", Some("{12345678-1234-5678-9ABC-DEF012345678}"), "5m").unwrap();
        assert_eq!(sid.as_deref(), Some("12345678-1234-5678-9abc-def012345678"));
        assert_eq!(crate::dumps_ascii(&req), "{\"token\": \"tok\", \"tool\": \"Claude Code\", \"model\": \"claude-sonnet-5-5\", \"prompt\": \"caf\\u00e9\", \"sid\": \"12345678-1234-5678-9abc-def012345678\", \"resume\": true, \"cache_ttl\": \"5m\"}");
        assert_eq!(build_guest_request("tok", "Claude Code", "m", "p", Some("not-a-session"), "1h").unwrap_err().msg(), "badly formed hexadecimal UUID string");
        assert_eq!(build_guest_request("tok", "Claude Code", "m", "p", Some(""), "1h").unwrap().0["resume"], json!(false));
        assert_eq!(crate::dumps_ascii(&build_guest_request("tok", "Codex", "gpt-5.4", "p", Some("ignored"), "1h").unwrap().0), r#"{"token": "tok", "tool": "Codex", "model": "gpt-5.4", "prompt": "p"}"#);
        assert_eq!(tunnel(4321), ["-o", "ExitOnForwardFailure=yes", "-R", "127.0.0.1:18080:127.0.0.1:4321"]);
        assert_eq!(guest_command("print('hi')\n"), "timeout -k 3 295 python3 -I -c 'print('\"'\"'hi'\"'\"')\n'");
    }
}
