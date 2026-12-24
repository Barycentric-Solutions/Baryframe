//! model.py (the Anthropic Messages client and its stream), the routing half of providers.py, and what they use of catalog.py.
//! Provider JSON stays here: the session sees text and shell-call blocks, a usage object and a stop reason.
use crate::{catalog, features::present, prefs, prompt::*, store, turn::Client, *};
use std::{collections::{BTreeMap, HashMap, HashSet}, io::{self, BufRead, BufReader, Read, Write}, net::{Shutdown, TcpStream, ToSocketAddrs},
          sync::{Arc, OnceLock}, time::Duration};

pub const MODELS: [(&str, &str); 4] = [("Sonnet 5.5", "claude-sonnet-5-5"), ("Haiku 5.5", "claude-haiku-5-5"), ("Opus 5.5", "claude-opus-5-5"), ("Mythos 5.2", "claude-mythos-5-2")];
pub const RATES: [[f64; 4]; 4] = [[2.0, 10.0, 2.5, 0.1], [0.1, 0.5, 0.125, 0.01], [4.0, 20.0, 5.0, 0.2], [8.0, 40.0, 10.0, 0.2]];
pub const SONNET: &str = "claude-sonnet-5-5";
/// Resolved by the signed-in Claude Max client's model catalog. Do not add this
/// choice to the metered Anthropic catalog or infer an API price for it.
pub const OPUS56:&str="claude-opus-5-6";
/// claude_cli.SignedClaude.call: any Claude model ID the sign-in may offer. No other provider's model runs on this route.
pub fn claude_subscription_model(mid:&str)->bool {
    known_model(mid) || mid.len()<=200 && mid.strip_prefix("claude-").is_some_and(|rest|!rest.is_empty()
        && rest.bytes().all(|c|c.is_ascii_lowercase() || c.is_ascii_digit() || c==b'.' || c==b'-'))
}
/// A handoff's budget. Where a model always thinks, its thinking comes out of this.
pub const SUMMARY: u64 = 8192;
pub const DEFAULT: [(&str, &str); 4] = [("OpenAI", "gpt-5.4"), ("Gemini", "gemini-2.5-pro"), ("Zen", "deepseek-v4-pro"), ("Bedrock", "us.amazon.nova-2-lite-v1:0")];
const LEVELS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
pub fn label_of(mid: &str) -> Option<&'static str> { MODELS.iter().find(|m| m.1 == mid).map(|m| m.0) }
fn known_model(mid: &str) -> bool { MODELS.iter().any(|m| m.1 == mid) }
fn default_of(p: &str) -> Option<&'static str> { DEFAULT.iter().find(|d| d.0 == p).map(|d| d.1) }

/// catalog.NAMES. Without the alternate module only Anthropic is offered, as in the Python app.
pub fn names() -> Vec<(&'static str, &'static str)> {
    if present("alternate") {
        vec![("Anthropic", "Anthropic"), ("OpenAI", "OpenAI"), ("Gemini", "Google Gemini"), ("Zen", "OpenCode"), ("Custom", "Compatible API"), ("Bedrock", "AWS Bedrock")]
    } else { vec![("Anthropic", "Anthropic")] }
}
pub fn name_of(p: &str) -> Option<&'static str> { names().into_iter().find(|n| n.0 == p).map(|n| n.1) }

// ---- model.py: the text rules ----
const SEP: [char; 5] = ['.', '/', ':', '_', '-'];
fn lower(t: &str) -> Vec<char> { t.chars().flat_map(char::to_lowercase).collect() }
/// Regex `$` without MULTILINE: the end, or just before a newline that ends the text.
fn at_end(s: &[char], j: usize) -> bool { j == s.len() || (j + 1 == s.len() && s[j] == '\n') }
fn lit(s: &[char], i: usize, w: &str) -> Option<usize> {
    let mut j = i;
    for c in w.chars() { if j >= s.len() || s[j] != c { return None } j += 1 }
    Some(j)
}
/// model.SMALL.search(model): a name that marks a small model.
pub fn small(model: &str) -> bool {
    let s = lower(model);
    let end = |j: usize| at_end(&s, j) || (j < s.len() && SEP.contains(&s[j]));
    for i in 0..=s.len() {
        if i > 0 && !SEP.contains(&s[i - 1]) { continue }
        for w in ["haiku", "mini", "nano", "micro", "lite", "tiny", "small", "flash", "instant", "muse-ember"] {
            if lit(&s, i, w).is_some_and(|j| end(j)) { return true }
        }
        if i + 1 < s.len() && ('1'..='9').contains(&s[i]) && s[i + 1] == 'b' && end(i + 2) { return true }
        if i + 2 < s.len() && s[i] == '1' && ('0'..='4').contains(&s[i + 1]) && s[i + 2] == 'b' && end(i + 3) { return true }
    }
    false
}
fn haiku55(model: &str) -> bool {
    let s = lower(model);
    for i in 0..s.len() {
        let Some(j) = lit(&s, i, "haiku") else { continue };
        if j + 4 <= s.len() && "-.".contains(s[j]) && s[j + 1] == '5' && "-.".contains(s[j + 2]) && s[j + 3] == '5'
            && (at_end(&s, j + 4) || (j + 4 < s.len() && SEP.contains(&s[j + 4]))) { return true }
    }
    let t: String = s.iter().collect();
    let t = t.strip_suffix('\n').unwrap_or(&t);
    t.ends_with("haiku-latest") || t == "haiku"
}
pub fn threshold(model: &str, window: Option<u64>) -> u64 {
    let limit = if haiku55(model) { 100000 } else { 300000 };
    match window { Some(w) if w > 0 => limit.min(w - 16000u64.min(w / 4)), _ => limit }
}
fn word(c: char) -> bool { c.is_alphanumeric() || c == '_' }
/// model.OVERFLOW.search(text): how providers word a refusal of a prompt longer than the model reads.
pub fn overflow_text(msg: &str) -> bool {
    let s = lower(msg);
    let any = |i: usize, ws: &[&str]| ws.iter().any(|w| lit(&s, i, w).is_some());
    (0..s.len()).any(|i| {
        any(i, &["context length", "context window", "context limit", "context size", "maximum context"])
            || ["input", "prompt", "request"].iter().any(|w| any(i, &[&format!("{w} is too long"), &format!("{w} too long")]))
            || any(i, &["too many input tokens", "too many prompt tokens", "too many tokens"])
            || exceed(&s, i)
    })
}
fn exceed(s: &[char], i: usize) -> bool {
    let Some(mut j) = lit(s, i, "exceed") else { return false };
    while j < s.len() && word(s[j]) { j += 1 }
    if j >= s.len() || s[j] != ' ' { return false }
    j += 1;
    let mut after_article = vec![j];
    after_article.extend(["the ", "this ", "your "].iter().filter_map(|w| lit(s, j, w)));
    for p in after_article {
        let mut after_model = vec![p];
        if let Some(k) = lit(s, p, "model") {
            for n in 0..=2 {
                if !(0..n).all(|t| k + t < s.len() && !word(s[k + t])) { continue }
                let q = k + n;
                if q + 1 < s.len() && s[q] == 's' && s[q + 1] == ' ' { after_model.push(q + 2) }
                if q < s.len() && s[q] == ' ' { after_model.push(q + 1) }
            }
        }
        for p2 in after_model {
            let mut after_max = vec![p2];
            after_max.extend(["maximum ", "max "].iter().filter_map(|w| lit(s, p2, w)));
            if after_max.iter().any(|&p3| ["context", "input length", "input tokens"].iter().any(|w| lit(s, p3, w).is_some())) { return true }
        }
    }
    false
}

/// Seconds to wait before a retry. Callers decline a wait above 60 seconds.
pub fn retry_delay(value: Option<&str>, attempt: u32) -> u64 {
    let v = value.unwrap_or("").trim();
    if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
        let d = v.trim_start_matches('0');
        let d = if d.is_empty() { "0" } else { d };
        return if d.len() <= 2 { d.parse().unwrap_or(0) } else { 61 };
    }
    if !v.is_empty() {
        if let Some(when) = http_date(v) { return (when - unix()).ceil().max(0.0) as u64 }
    }
    2u64.pow(attempt)
}
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}
/// email.utils.parsedate_to_datetime(text).timestamp() when the date carries a zone; None where Python's is naive or invalid.
pub fn http_date(text: &str) -> Option<f64> {
    const MONTHS: [&str; 24] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec", "january", "february", "march",
        "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    const ZONES: [(&str, i64); 14] = [("UT", 0), ("UTC", 0), ("GMT", 0), ("Z", 0), ("AST", -400), ("ADT", -300), ("EST", -500), ("EDT", -400),
        ("CST", -600), ("CDT", -500), ("MST", -700), ("MDT", -600), ("PST", -800), ("PDT", -700)];
    let mut data: Vec<String> = text.split_whitespace().map(String::from).collect();
    if data.is_empty() { return None }
    if data[0].ends_with(',') || DAYS.contains(&data[0].to_lowercase().as_str()) { data.remove(0); } else if let Some(i) = data[0].rfind(',') { data[0] = data[0][i + 1..].to_string() }
    if data.len() == 3 {
        let stuff: Vec<String> = data[0].split('-').map(String::from).collect();
        if stuff.len() == 3 { data = stuff.into_iter().chain(data[1..].iter().cloned()).collect() }
    }
    if data.len() == 4 {
        let s = data[3].clone();
        let i = s.find('+').or_else(|| s.find('-'));
        match i { Some(i) if i > 0 => { data.truncate(3); data.push(s[..i].into()); data.push(s[i..].into()) } _ => data.push(String::new()) }
    }
    if data.len() < 5 { return None }
    let (mut dd, mut mm, mut yy, mut tm, mut tz) = (data[0].clone(), data[1].to_lowercase(), data[2].clone(), data[3].clone(), data[4].clone());
    if dd.is_empty() || mm.is_empty() || yy.is_empty() { return None }
    if !MONTHS.contains(&mm.as_str()) {
        let swapped = dd.to_lowercase();
        dd = mm; mm = swapped;
        if !MONTHS.contains(&mm.as_str()) { return None }
    }
    let mut month = MONTHS.iter().position(|m| *m == mm).unwrap() as i64 + 1;
    if month > 12 { month -= 12 }
    if dd.ends_with(',') { dd.pop(); }
    if yy.find(':').is_some_and(|i| i > 0) { std::mem::swap(&mut yy, &mut tm) }
    if yy.ends_with(',') { yy.pop(); if yy.is_empty() { return None } }
    if !yy.chars().next().is_some_and(|c| c.is_ascii_digit()) { std::mem::swap(&mut yy, &mut tz) }
    if tm.ends_with(',') { tm.pop(); }
    let mut t: Vec<String> = tm.split(':').map(String::from).collect();
    if t.len() == 1 && t[0].contains('.') { t = t[0].split('.').map(String::from).collect() }
    let (h, mi, sec) = match t.len() { 2 => (t[0].clone(), t[1].clone(), "0".to_string()), 3 => (t[0].clone(), t[1].clone(), t[2].clone()), _ => return None };
    let int = prefs::py_int;
    let (mut year, day, h, mi, sec) = (int(&yy)?, int(&dd)?, int(&h)?, int(&mi)?, int(&sec)?);
    if year < 100 { year += if year > 68 { 1900 } else { 2000 } }
    let tz = tz.to_uppercase();
    let mut offset = match ZONES.iter().find(|z| z.0 == tz) { Some(z) => Some(z.1), None => int(&tz) };
    if offset == Some(0) && tz.starts_with('-') { offset = None }
    let offset = offset?;
    let seconds = if offset == 0 { 0 } else { offset.signum() * ((offset.abs() / 100) * 3600 + (offset.abs() % 100) * 60) };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let mdays = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][(month - 1) as usize];
    if !(1..=9999).contains(&year) || !(1..=mdays).contains(&day) || !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..60).contains(&sec) || seconds.abs() >= 86400 { return None }
    Some((days_from_civil(year, month, day) * 86400 + h * 3600 + mi * 60 + sec - seconds) as f64)
}
/// The system prompt, plus the user's own instructions from Settings.
pub fn brief(extra: &str, client_note: &str) -> String {
    format!("{SYSTEM}{client_note}{}", if extra.is_empty() { String::new() } else { format!("\n\nInstructions from the user:\n{extra}") })
}

// ---- HTTP at the boundary ----
pub struct Request<'a> { pub method: &'a str, pub https: bool, pub host: &'a str, pub port: u16, pub path: &'a str, pub headers: &'a [(&'a str, &'a str)], pub body: &'a [u8], pub timeout: Duration }
pub struct Response { pub status: u16, pub headers: Vec<(String, String)>, pub body: Box<dyn BufRead + Send>, pub hook: Option<Hook> }
impl Response {
    /// HTTPResponse.getheader: case-insensitive, repeated fields joined.
    pub fn header(&self, name: &str) -> Option<String> {
        let v: Vec<&str> = self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect();
        if v.is_empty() { None } else { Some(v.join(", ")) }
    }
}
/// One request (POST, or GET for a model list). Setting the Stop aborts it the way Claude.cancel shuts the socket down.
pub trait Transport: Send + Sync { fn post(&self, r: &Request, stop: &Stop) -> io::Result<Response>; }
pub fn default_transport() -> Arc<dyn Transport> {
    #[cfg(windows)]
    { Arc::new(crate::windows::WinHttp) }
    #[cfg(not(windows))]
    { Arc::new(PlainHttp) }
}
/// http:// over a TcpStream. Used for loopback endpoints and the tests; HTTPS needs the Windows transport.
pub struct PlainHttp;
impl Transport for PlainHttp {
    fn post(&self, r: &Request, stop: &Stop) -> io::Result<Response> {
        if r.https { return Err(io::Error::new(io::ErrorKind::Unsupported, "HTTPS requires the Windows build.")) }
        let addr = (r.host, r.port).to_socket_addrs()?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Name not resolved"))?;
        let sock = TcpStream::connect_timeout(&addr, r.timeout)?;
        sock.set_read_timeout(Some(r.timeout))?;
        sock.set_write_timeout(Some(r.timeout))?;
        let other = sock.try_clone()?;
        let hook = stop.hook(Box::new(move || { let _ = other.shutdown(Shutdown::Both); }));
        let host = if r.port == 80 { r.host.to_string() } else { format!("{}:{}", r.host, r.port) };
        let length = if r.method == "GET" && r.body.is_empty() { String::new() } else { format!("Content-Length: {}\r\n", r.body.len()) };
        let mut head = format!("{} {} HTTP/1.1\r\nHost: {host}\r\nAccept-Encoding: identity\r\n{length}Connection: close\r\n", r.method, r.path);
        for (k, v) in r.headers { head += &format!("{k}: {v}\r\n") }
        head += "\r\n";
        (&sock).write_all(head.as_bytes())?;
        (&sock).write_all(r.body)?;
        let mut rd = BufReader::new(sock);
        let (status, headers) = read_head(&mut rd)?;
        let body = body_reader(rd, &headers);
        Ok(Response { status, headers, body, hook: Some(hook) })
    }
}
pub fn read_head(rd: &mut dyn BufRead) -> io::Result<(u16, Vec<(String, String)>)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "Bad HTTP response.");
    let mut line = String::new();
    rd.read_line(&mut line)?;
    let status = line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(bad)?;
    let mut headers = vec![];
    loop {
        line.clear();
        if rd.read_line(&mut line)? == 0 { return Err(bad()) }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() { break }
        if let Some((k, v)) = l.split_once(':') { headers.push((k.trim().to_string(), v.trim().to_string())) }
    }
    Ok((status, headers))
}
pub fn body_reader<R: BufRead + Send + 'static>(rd: R, headers: &[(String, String)]) -> Box<dyn BufRead + Send> {
    let get = |n: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.to_ascii_lowercase());
    if get("transfer-encoding").is_some_and(|v| v.contains("chunked")) { return Box::new(BufReader::new(Chunked { inner: rd, left: 0, done: false })) }
    match get("content-length").and_then(|v| v.trim().parse::<u64>().ok()) { Some(n) => Box::new(rd.take(n)), None => Box::new(rd) }
}
struct Chunked<R> { inner: R, left: u64, done: bool }
impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() { return Ok(0) }
        if self.left == 0 {
            let mut line = String::new();
            if self.inner.read_line(&mut line)? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()) }
            let size = line.trim().split(';').next().unwrap_or("").trim();
            self.left = u64::from_str_radix(size, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Bad chunk size."))?;
            if self.left == 0 { self.done = true; return Ok(0) }
        }
        let want = buf.len().min(self.left as usize);
        let got = self.inner.read(&mut buf[..want])?;
        if got == 0 { return Err(io::ErrorKind::UnexpectedEof.into()) }
        self.left -= got as u64;
        if self.left == 0 { let mut crlf = String::new(); self.inner.read_line(&mut crlf)?; }
        Ok(got)
    }
}
/// str(exc) as Python's socket layer words the common cases.
pub fn io_text(e: &io::Error) -> String {
    match e.kind() { io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => "timed out".into(), _ => e.to_string() }
}
fn io_fail(e: io::Error, stop: &Stop) -> Fail { if stop.is_set() { Fail::Stopped } else { Fail::Error(io_text(&e)) } }
/// item[key], failing the way a Python KeyError reads.
fn need<'a>(v: &'a V, key: &str) -> Result<&'a V> { v.get(key).ok_or_else(|| Fail::Error(format!("'{key}'"))) }
fn merge(usage: &mut serde_json::Map<String, V>, v: &V) -> Result<()> {
    match v { V::Object(m) => { for (k, x) in m { usage.insert(k.clone(), x.clone()); } Ok(()) } _ => err("Provider usage was not an object.") }
}

/// model.stream: one Messages API event stream to (blocks, usage, stop reason).
pub fn stream(body: &mut dyn BufRead, emit: &mut dyn FnMut(&str), stop: &Stop, route: &str) -> Result<(Vec<V>, V, String)> {
    let mut parts: BTreeMap<i64, V> = BTreeMap::new();
    let mut args: HashMap<i64, String> = HashMap::new();
    let mut usage = serde_json::Map::new();
    let mut reason: Option<String> = None;
    let mut ignored: HashSet<i64> = HashSet::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if body.read_until(b'\n', &mut line).map_err(|e| io_fail(e, stop))? == 0 { break }
        if stop.is_set() { return Err(Fail::Stopped) }
        if !line.starts_with(b"data:") { continue }
        let item: V = serde_json::from_slice(&line[5..]).map_err(|e| Fail::Error(e.to_string()))?;
        let kind = need(&item, "type")?;
        let i = item.get("index").and_then(V::as_i64).unwrap_or(0);
        match kind.as_str() {
            Some("message_start") => {
                let message = need(&item, "message")?;
                if !organic::assistant(route, message) { return err("Expected an assistant reply.") }
                merge(&mut usage, need(message, "usage")?)?;
                organic::extras(route, message, &["id", "type", "role", "model", "content", "usage", "stop_reason", "stop_sequence", "container", "context_management"]);
            }
            Some("content_block_start") => {
                let block = need(&item, "content_block")?;
                if !organic::assistant(route, block) { ignored.insert(i); continue }
                if need(block, "type")? == "text" {
                    if let Some(t) = block.get("text").and_then(V::as_str).filter(|t| !t.is_empty()) { emit(t) }
                }
                parts.insert(i, block.clone());
            }
            Some("content_block_delta") => {
                let d = need(&item, "delta")?;
                if ignored.contains(&i) || !organic::assistant(route, d) { continue }
                let dt = need(d, "type")?;
                let part_type = |parts: &BTreeMap<i64, V>| parts.get(&i).map(|p| p.get("type").cloned().unwrap_or(V::Null)).ok_or_else(|| Fail::Error(i.to_string()));
                if dt == "text_delta" && part_type(&parts)? == "text" {
                    let add = need(d, "text")?.as_str().unwrap_or_default().to_string();
                    let p = parts.get_mut(&i).unwrap();
                    let whole = format!("{}{add}", need(p, "text")?.as_str().unwrap_or_default());
                    p["text"] = V::from(whole);
                    emit(&add);
                } else if dt == "input_json_delta" && part_type(&parts)? == "tool_use" {
                    args.entry(i).or_default().push_str(need(d, "partial_json")?.as_str().unwrap_or_default());
                } else if dt == "citations_delta" && part_type(&parts)? == "text" {
                    let p = parts.get_mut(&i).unwrap().as_object_mut().unwrap();
                    let list = p.entry("citations").or_insert_with(|| V::Array(vec![]));
                    if let Some(a) = list.as_array_mut() { a.push(d.get("citation").cloned().unwrap_or(V::Null)) }
                } else if dt != "thinking_delta" && dt != "signature_delta" {
                    organic::drop(route, &pystr(dt), d, false);
                }
            }
            Some("message_delta") => {
                if let Some(u) = item.get("usage") { merge(&mut usage, u)? }
                let delta = need(&item, "delta")?;
                if let Some(r) = delta.get("stop_reason") { reason = r.as_str().map(String::from) }
                // The provider edited the context on its own side. The ledger stays as FreeHand wrote it.
                if let Some(cm) = item.get("context_management").filter(|c| truthy(c)) {
                    if cm.get("applied_edits").is_some_and(truthy) { organic::drop(route, "context_management", cm, false) }
                }
                organic::extras(route, delta, &["stop_reason", "stop_sequence", "stop_details"]);
            }
            Some("error") => {
                let e = need(&item, "error")?;
                return Err(Fail::Error(cut(&e.get("message").map(pystr).unwrap_or_else(|| "Provider error".into()), 300)));
            }
            Some("message_stop") => {
                if reason.as_deref() == Some("model_context_window_exceeded") { reason = Some("overflow".into()) }
                let r = reason.clone().unwrap_or_default();
                let calls: Vec<V> = parts.values().filter(|p| p["type"] == "tool_use").cloned().collect();
                let cut_off = (r == "max_tokens" || r == "overflow") && !calls.is_empty();
                if cut_off {
                    // A call cut off by a limit is dropped whole, and the session is told that one was.
                    organic::drop(route, "call cut by output limit", &V::Array(calls), false);
                    parts.retain(|_, p| p["type"] != "tool_use");
                    if r == "max_tokens" { reason = Some("cut_call".into()) }
                }
                let usage = V::Object(usage);
                // Only the model's text and shell calls go on. One malformed call voids the reply's calls, and the session asks again.
                let mut unreadable = false;
                if !cut_off {
                    for (j, p) in parts.iter_mut() {
                        let Some(a) = args.get(j).filter(|a| !a.is_empty()) else { continue };
                        if p["type"] != "tool_use" { continue }
                        match serde_json::from_str::<V>(a) { Ok(v) => p["input"] = v, Err(_) => { unreadable = true; break } }
                    }
                }
                if unreadable {
                    organic::drop(route, "unexpected tool call", &V::from("arguments were not JSON"), false);
                    let text: Vec<V> = parts.into_values().filter(|p| p["type"] != "tool_use").collect();
                    return Ok((organic::blocks(route, &text, None).unwrap_or_else(|kept| kept), usage, "malformed".into()));
                }
                let ordered: Vec<V> = parts.into_values().collect();
                return Ok(match organic::blocks(route, &ordered, None) {
                    Ok(b) => (b, usage, reason.unwrap_or_default()),
                    Err(kept) => (kept, usage, "malformed".into()),
                });
            }
            Some("ping") | Some("content_block_stop") => {}
            _ => organic::drop(route, &pystr(kind), &item, false),
        }
    }
    // A socket shut by Stop ends the stream; Python reports that as an error, which the session then calls Stopped.
    if stop.is_set() { return Err(Fail::Stopped) }
    err("The stream ended early. No partial command ran.")
}

/// model.Claude: the Anthropic Messages API, or OpenCode's copy of it.
pub struct Claude {
    pub https: bool, pub host: String, pub port: u16, pub path: String, pub console: bool,
    key: String, stop: Stop, pub transport: Arc<dyn Transport>,
    /// Set by the app from Settings. Empty effort sends nothing, so the model uses its own level.
    pub system: String, pub effort: String, pub reply_max: u64, pub cache_mode: String, pub summary_max: u64,
}
impl Claude {
    pub fn new(key: &str, stop: Stop, console: bool) -> Self {
        let (host, path) = if console { ("opencode.ai", "/inference/anthropic/v1/messages") } else { ("api.anthropic.com", "/v1/messages") };
        Claude { https: true, host: host.into(), port: 443, path: path.into(), console, key: key.into(), stop, transport: default_transport(),
                 system: SYSTEM.into(), effort: String::new(), reply_max: 0, cache_mode: "auto".into(), summary_max: SUMMARY }
    }
    pub fn route(&self) -> &'static str { if self.console { "Zen" } else { "Anthropic" } }
    /// Points the client somewhere else, as the tests do with a loopback server.
    pub fn endpoint(&mut self, https: bool, host: &str, port: u16) { self.https = https; self.host = host.into(); self.port = port }
    pub fn body(&self, model: &str, messages: &[V], summary: bool) -> V {
        let mut d = json!({"model": model, "messages": messages, "max_tokens": if summary { self.summary_max } else { 16384 }, "stream": true});
        if !summary {
            d["system"] = V::from(self.system.as_str());
            d["tools"] = json!([serde_json::from_str::<V>(crate::site::tool(&self.system)).expect("tool schema")]);
            if self.cache_mode != "off" {
                d["cache_control"] = if self.cache_mode == "1h" || self.cache_mode == "24h" { json!({"type": "ephemeral", "ttl": "1h"}) } else { json!({"type": "ephemeral"}) };
            }
            // Thinking counts toward max_tokens, so the two highest levels get more room by default.
            d["max_tokens"] = V::from(if self.reply_max > 0 { self.reply_max } else if self.effort == "xhigh" || self.effort == "max" { 64000 } else { 16384 });
            if !self.effort.is_empty() { d["output_config"] = json!({"effort": self.effort}) }
        }
        d
    }
    pub fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>, V, String)> {
        let body = dumps(&self.body(model, messages, summary));
        for attempt in 0..4u32 {
            if self.stop.is_set() { return Err(Fail::Stopped) }
            let headers = [("Content-Type", "application/json"), ("x-api-key", self.key.as_str()), ("anthropic-version", "2023-06-01")];
            let req = Request { method: "POST", https: self.https, host: &self.host, port: self.port, path: &self.path, headers: &headers, body: body.as_bytes(), timeout: Duration::from_secs(120) };
            let mut r = self.transport.post(&req, &self.stop).map_err(|e| io_fail(e, &self.stop))?;
            if r.status == 200 { return stream(&mut *r.body, emit, &self.stop, self.route()) }
            if [429, 500, 502, 503, 504, 529].contains(&r.status) && attempt < 3 {
                let seconds = retry_delay(r.header("retry-after").as_deref(), attempt);
                if seconds <= 60 {
                    drop(r);
                    if self.stop.wait(Duration::from_secs(seconds)) { return Err(Fail::Stopped) }
                    continue;
                }
            }
            let mut buf = vec![];
            let _ = (&mut r.body).take(8192).read_to_end(&mut buf);
            let msg = serde_json::from_slice::<V>(&buf).ok().and_then(|v| v.get("error").and_then(|e| e.get("message")).cloned())
                .map(|m| pystr(&m)).unwrap_or_else(|| "Check model access and account settings.".into());
            let said = format!("Anthropic {} · {}", r.status, cut(&msg.replace(self.key.as_str(), "[key]"), 350));
            // A prompt longer than the model reads is something the session can recover from by handing off.
            return Err(if (r.status == 400 || r.status == 413) && overflow_text(&msg) { Fail::Overflow(said) } else { Fail::Error(said) });
        }
        unreachable!("every attempt returns or continues")
    }
}

// ---- catalog.py: the bundled Bedrock facts ----
struct Facts { runtime: HashMap<String, V>, mantle: HashMap<String, V>, prices: HashMap<String, [f64; 4]> }
fn model_id(t: &str) -> bool {
    let mut c = t.chars();
    c.next().is_some_and(|f| f.is_ascii_alphanumeric()) && t.chars().count() <= 200 && c.all(|x| x.is_ascii_alphanumeric() || "._:/-".contains(x))
}
fn geo(t: &str) -> bool {
    let (a, b) = t.split_once('-').map_or((t, None), |(a, b)| (a, Some(b)));
    let low = |s: &str, lo: usize, hi: usize| (lo..=hi).contains(&s.len()) && s.bytes().all(|x| x.is_ascii_lowercase());
    low(a, 2, 6) && b.map_or(true, |b| low(b, 2, 4))
}
fn int_field(row: &V, k: &str) -> Option<u64> { row.get(k).and_then(V::as_u64).filter(|n| (1..=100_000_000).contains(n)) }
fn facts_table() -> &'static Facts {
    static F: OnceLock<Facts> = OnceLock::new();
    F.get_or_init(|| {
        let mut f = Facts { runtime: HashMap::new(), mantle: HashMap::new(), prices: HashMap::new() };
        let all: V = serde_json::from_str(include_str!("assets/model_facts.json")).unwrap_or(V::Null);
        for row in arr(&all["models"]) {
            if !row.is_object() { continue }
            let mut item = serde_json::Map::new();
            for k in ["window", "output", "reply"] { if let Some(n) = int_field(row, k) { item.insert(k.into(), V::from(n)); } }
            if item.get("window").and_then(V::as_u64).unwrap_or(0) >= 1024 { item.insert("context".into(), item["window"].clone()); }
            if let Some(n) = row["name"].as_str().filter(|n| n.chars().all(|c| !c.is_control()) && n.chars().count() <= 100) { item.insert("name".into(), V::from(n)); }
            if let Some(e) = row["efforts"].as_array() { item.insert("efforts".into(), json!(LEVELS.iter().filter(|l| e.iter().any(|x| x == **l)).collect::<Vec<_>>())); }
            let id = |side: &str| row[side].as_str().filter(|t| model_id(t)).map(String::from);
            if let Some(m) = id("mantle") { f.mantle.insert(m, V::Object(item.clone())); }
            let Some(rt) = id("runtime") else { continue };
            let mut it = item.clone();
            if let Some(c) = row["converse"].as_str().filter(|c| *c == "output" || *c == "field") { it.insert("converse".into(), V::from(c)); }
            if row["cache"] == true { it.insert("cache".into(), V::Bool(true)); }
            f.runtime.insert(rt.clone(), V::Object(it));
            let Some(paid) = row["rates"].as_object() else { continue };
            for (g, price) in paid {
                let num = |k: &str| -> Option<f64> { match price.get(k)? { V::Number(n) => n.as_f64(), V::String(t) => t.trim().parse().ok(), V::Bool(b) => Some(*b as u8 as f64), _ => None } };
                let (Some(a), Some(b), Some(c), Some(d)) = (num("input"), num("output"), num("cache_write"), num("cache_read")) else { continue };
                let rate = [a, b, c, d];
                if geo(g) && rate.iter().all(|r| (0.0..=10000.0).contains(r)) { f.prices.insert(format!("{g}.{rt}"), rate); }
            }
        }
        f
    })
}
fn host_of(base: &str) -> String {
    let rest = base.split_once("://").map_or("", |x| x.1);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let auth = auth.rsplit_once('@').map_or(auth, |x| x.1);
    let host = if let Some(v6) = auth.strip_prefix('[') { v6.split(']').next().unwrap_or("") } else { auth.split(':').next().unwrap_or("") };
    host.to_lowercase()
}
fn fullmatch_host(host: &str, head: &[&str], tail: &str) -> bool {
    head.iter().any(|h| host.strip_prefix(h).and_then(|r| r.strip_suffix(tail)).is_some_and(|mid| !mid.is_empty() && mid.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')))
}
pub fn is_gemini(provider: &str, base: &str) -> bool { provider == "Gemini" || host_of(base) == "generativelanguage.googleapis.com" }
pub fn is_mantle(base: &str) -> bool { fullmatch_host(&host_of(base), &["bedrock-mantle."], ".api.aws") }
/// What AWS publishes about a Bedrock model. Any other destination gets nothing.
pub fn facts(provider: &str, mid: &str, base: &str) -> V {
    let f = facts_table();
    let host = host_of(base);
    let table = if provider == "Bedrock" { Some((&f.runtime, true)) } else if host.is_empty() { None }
        else if fullmatch_host(&host, &["bedrock-runtime.", "bedrock-runtime-fips."], ".amazonaws.com") { Some((&f.runtime, true)) }
        else if fullmatch_host(&host, &["bedrock-mantle."], ".api.aws") { Some((&f.mantle, false)) } else { None };
    let Some((table, runtime)) = table else { return json!({}) };
    let mut found = table.get(mid);
    if found.is_none() && runtime {
        if let Some((g, rest)) = mid.split_once('.') { if geo(g) { found = table.get(rest) } }
    }
    found.cloned().unwrap_or(json!({}))
}
/// Published prices by exact Bedrock profile ID, per million tokens: input, output, cache write, cache read.
pub fn bedrock_rate(model: &str) -> Option<[f64; 4]> { facts_table().prices.get(model).copied() }
/// The whole published price table, for catalog.rates and its offline checks.
pub fn published_rates() -> Vec<(String, [f64; 4])> {
    let mut rates: Vec<(String, [f64; 4])> = facts_table().prices.iter().map(|(k, v)| (k.clone(), *v)).collect();
    rates.sort_by(|a, b| a.0.cmp(&b.0));
    rates
}

// ---- providers.py: routing ----
fn num(v: &V, k: &str) -> Option<u64> { v.get(k).and_then(V::as_u64).filter(|n| *n > 0) }
/// providers.bedrock_auth
pub fn bedrock_auth(cfg: &V) -> &'static str { if cfg["bedrock_auth"] == "api_key" { "api_key" } else { "profile" } }
/// providers.saved_entry: a saved connection's cleaned entry, when this build has saved connections.
pub fn saved_entry(cfg: &V, name: &str) -> Option<V> {
    if !(present("provider_store") && store::is_saved(name)) { return None }
    store::get_connection(cfg, &store::conn_name(name).ok()?)
}
/// The address a compatible or saved connection sends to. The built-in providers have none to choose.
pub fn base_of(cfg: &V, name: &str) -> String {
    if name == "Custom" { return cfg["CustomBase"].as_str().unwrap_or("").into() }
    saved_entry(cfg, name).map(|e| s(&e["base_url"]).to_string()).unwrap_or_default()
}
/// A model as its provider's list reported it, over what the bundled table knows of it. The provider's word wins.
pub fn informed(name: &str, mid: &str, reported: V, base: &str) -> V {
    let known = facts(name, mid, base);
    let mut out = if known.as_object().is_some_and(|k| !k.is_empty()) {
        let mut k = known.as_object().unwrap().clone();
        if ["context", "window", "input"].iter().any(|x| reported.get(x).is_some()) { k.shift_remove("context"); k.shift_remove("window"); }
        if let Some(r) = reported.as_object() { for (a, b) in r { k.insert(a.clone(), b.clone()); } }
        k.insert("card".into(), V::Bool(true));
        V::Object(k)
    } else if reported.is_object() { reported } else { json!({}) };
    if is_gemini(name, base) { out["gemini"] = V::Bool(true) }
    if is_mantle(base) { out["mantle"] = V::Bool(true) }
    out
}
pub fn metadata(cfg: &V, name: &str, mid: &str) -> V { informed(name, mid, cfg["catalog"][name][mid].clone(), &base_of(cfg, name)) }
/// The same working limit in the loop, the meter and the model picker. seen is what a running Codex thread reported.
pub fn context_limit(cfg: &V, name: &str, mid: &str, item: Option<&V>, seen: Option<&(String, u64)>) -> u64 {
    if name == "Codex" {
        let size = match seen { Some((m, w)) if m == mid => (*w as f64 * 0.85) as u64, _ => window(cfg, name, mid) };
        return threshold(mid, Some(size));
    }
    let info = item.cloned().unwrap_or_else(|| metadata(cfg, name, mid));
    let size = num(&info, "context");
    let limit = threshold(mid, size);
    let Some(size) = size else { return limit };
    // A combined window must also fit the reply FreeHand will ask for. A separate input cap may already leave that space.
    let reserve = reply_cap(cfg, name, mid, &info);
    let total = num(&info, "window").unwrap_or(size);
    limit.min(total - reserve.min(total / 2))
}
/// Reply tokens FreeHand asks an API for, thinking included. 0 where the client keeps its own budget.
pub fn reply_cap(cfg: &V, name: &str, mid: &str, info: &V) -> u64 {
    if name == "Codex" { return 0 }
    let mut cap = prefs::get_n(cfg, "max_output", "").max(0) as u64;
    if name == "Claude Code" { return cap }
    let top = num(info, "output");
    if cap == 0 {
        if top.is_some() || name == "Anthropic" || (name == "Zen" && route(cfg, name, mid).as_deref() == Some("messages")) {
            cap = if ["xhigh", "max"].contains(&effective_effort(cfg, name, info).as_str()) { 64000 } else { 16384 };
        } else { cap = num(info, "reply").unwrap_or(8192) }
        if let Some(total) = num(info, "window").or(num(info, "context")) { cap = cap.min(1024u64.max(total / 4)) }
    }
    cap.min(top.unwrap_or(cap))
}
pub fn efforts(name: &str, item: &V) -> Vec<&'static str> {
    if name == "Bedrock" && !item.get("converse").is_some_and(truthy) { return vec!["default"] }
    if let Some(listed) = item.get("efforts") {
        let has = |e: &str| match listed { V::Array(a) => a.iter().any(|x| x == e), V::String(t) => t.contains(e), _ => false };
        return std::iter::once("default").chain(prefs::EFFORTS[1..].iter().copied().filter(|e| has(e))).collect();
    }
    if item.get("reasoning") == Some(&V::Bool(false)) { return vec!["default"] }
    if ["Anthropic", "Claude Code", "Codex"].contains(&name) || item["api"] == "messages" { return vec!["default", "low", "medium", "high", "xhigh", "max"] }
    if (truthy(&item["mantle"]) || truthy(&item["gemini"])) && item["api"] != "messages" { return vec!["default", "none", "low", "medium", "high"] }
    prefs::EFFORTS.to_vec()
}
pub fn effective_effort(cfg: &V, name: &str, item: &V) -> String {
    let requested = prefs::get_s(cfg, "effort", "");
    if efforts(name, item).contains(&requested.as_str()) { requested } else { "default".into() }
}
/// providers.instructions: the system prompt with the owner's own instructions behind it. /prompt shows it, and a turn sends it.
pub fn instructions(cfg: &V, name: &str) -> String {
    brief(&prefs::get_s(cfg, "instructions", ""), if name == "Claude Code" { crate::claude_native::CLIENT_NOTE } else { "" })
}
pub fn label_for(name: &str, mid: &str) -> String {
    match name {
        "Claude Code" if mid==OPUS56 => "Opus 5.6 (Claude Code)".into(),
        "Claude Code" => format!("{} (Claude Code)", label_of(mid).unwrap_or(mid)),
        "Codex" => format!("{mid} (ChatGPT)"),
        "Anthropic" if label_of(mid).is_some() => label_of(mid).unwrap().into(),
        _ if name.starts_with("Saved:") => format!("{mid} · {}", &name[6..]),
        _ => format!("{mid} · {}", name_of(name).unwrap_or(name)),
    }
}
fn ids(v: &V) -> Vec<String> {
    match v { V::Object(o) => o.keys().cloned().collect(), V::Array(a) => a.iter().map(pystr).collect(), _ => vec![] }
}
/// The model picker: label -> (provider, model), in the order shown.
pub fn options(cfg: &V, all_models: bool) -> Vec<(String, (String, String))> {
    options_impl(cfg, all_models, present("provider_store") && present("alternate"))
}
fn options_impl(cfg: &V, all_models: bool, saved_modules: bool) -> Vec<(String, (String, String))> {
    let mut choices: Vec<(String, (String, String))> = vec![];
    let mut put = |label: String, target: (String, String)| match choices.iter_mut().find(|c| c.0 == label) { Some(c) => c.1 = target, None => choices.push((label, target)) };
    // Subscription models first: every Claude model through the Windows Claude Code sign-in, no API key.
    if present("claude_cli") {
        for (_, mid) in MODELS { put(label_for("Claude Code", mid), ("Claude Code".into(), mid.into())) }
        put(label_for("Claude Code",OPUS56),("Claude Code".into(),OPUS56.into()));
        for mid in ids(&cfg["catalog"]["Claude Code"]) { if claude_subscription_model(&mid) { put(label_for("Claude Code",&mid),("Claude Code".into(),mid)) } }
    }
    // Then the models of the ChatGPT plan that Codex is signed in with. The list is filled by /codex.
    if present("codex_cli") {
        if let Some(codex) = cfg["catalog"]["Codex"].as_object() { for mid in codex.keys() { put(label_for("Codex", mid), ("Codex".into(), mid.clone())) } }
    }
    for (name, _) in names() {
        let mut list = ids(&cfg["catalog"][name]);
        if list.is_empty() {
            list = if name == "Anthropic" { MODELS.iter().map(|m| m.1.to_string()).collect() } else { vec![cfg.get(name).map(pystr).or(default_of(name).map(String::from)).unwrap_or_default()] };
        }
        for mid in list {
            if mid.is_empty() || mid == "None" || (truthy(&metadata(cfg, name, &mid)["other"]) && !all_models) { continue }
            put(label_for(name, &mid), (name.to_string(), mid));
        }
    }
    if saved_modules {
        for (cname, entry) in store::list_connections(cfg) {
            let Ok(pid) = store::provider_id(&cname) else { continue };
            let mut list = ids(&cfg["catalog"][&pid]);
            if list.is_empty() && truthy(&entry["model"]) { list = vec![pystr(&entry["model"])] }
            for mid in list {
                if mid.is_empty() || (truthy(&metadata(cfg, &pid, &mid)["other"]) && !all_models) { continue }
                put(label_for(&pid, &mid), (pid.clone(), mid));
            }
        }
    }
    choices
}
pub fn resolve(cfg: &V, label: &str) -> Option<(String, String)> {
    // Migrate settings from builds with a single model per provider.
    for (p, default) in DEFAULT {
        if name_of(p) == Some(label) { return Some((p.into(), cfg.get(p).map(pystr).unwrap_or_else(|| default.into()))) }
    }
    options(cfg, true).into_iter().find(|c| c.0 == label).map(|c| c.1)
}
pub fn route(cfg: &V, name: &str, mid: &str) -> Option<String> {
    if present("provider_store") && store::is_saved(name) {
        let entry = saved_entry(cfg, name).unwrap_or_else(|| json!({}));
        let api = metadata(cfg, name, mid)["api"].clone();
        return Some(py_or(&[&entry["format"], &api, &json!("chat-completions")]).as_str().unwrap_or("chat-completions").to_string());
    }
    if name != "Zen" { return None }
    Some(match metadata(cfg, name, mid)["api"].as_str().filter(|a| !a.is_empty()) {
        Some(a) => a.into(),
        None if mid.starts_with("claude-") => "messages".into(),
        None if ["gpt-", "o1-", "o3-", "o4-"].iter().any(|p| mid.starts_with(p)) => "responses".into(),
        None => "chat-completions".into(),
    })
}
/// Whether the model needs a key the user has not saved. `has_key` says whether the provider's key file exists.
pub fn needs_key(cfg: &V, name: &str, mid: &str, has_key: &dyn Fn(&str) -> bool) -> bool {
    if name == "Bedrock" { return bedrock_auth(cfg) == "api_key" && !has_key("Bedrock") }
    if ["Claude Code", "Codex", "Custom"].contains(&name) { return false }
    if present("provider_store") && store::is_saved(name) { return false }
    if name == "Zen" && truthy(&metadata(cfg, name, mid)["free"]) { return false }
    !has_key(name)
}
/// providers.binding: a changed destination requires the user to opt in again for this project.
pub fn binding(cfg: &V, name: &str, _mid: &str) -> Vec<String> {
    if name == "Custom" { return vec![pystr(cfg.get("CustomBase").unwrap_or(&json!("")))] }
    if present("provider_store") && store::is_saved(name) {
        let e = saved_entry(cfg, name).unwrap_or_else(|| json!({}));
        return vec![s(&e["base_url"]).to_string(), s(&e["format"]).to_string()];
    }
    if name == "Bedrock" {
        let region = cfg.get("region").map(pystr).unwrap_or_default();
        return if bedrock_auth(cfg) == "api_key" { vec!["api_key".into(), region] } else { vec![cfg.get("profile").map(pystr).unwrap_or_else(|| "default".into()), region] };
    }
    vec![]
}

/// Reads a provider's saved key for the address it will be used with: profile::credential in the app, a table in the tests.
pub type Keys = Arc<dyn Fn(&str, &str) -> String + Send + Sync>;
/// The client a backend drives: model.Claude, alternate.Alternate, or a signed-in native CLI.
pub enum Active { Claude(Claude), Alt(crate::alternate::Alternate), Native(Box<dyn Native>) }
/// claude_cli.SignedClaude and codex_cli.SignedCodex as the backend sees them.
pub trait Native: Send {
    fn status_sink(&mut self, _sink: crate::ledger::Emit) {}
    fn accept_held(&mut self,_held:crate::codex_native::Held){}
    fn take_held(&mut self)->Option<crate::codex_native::Held>{None}
    fn accept_claude(&mut self,_held:crate::claude_native::Held){}
    fn take_claude(&mut self)->Option<crate::claude_native::Held>{None}
    fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>, V, String)>;
    fn set_system(&mut self, system: String);
    fn system(&self) -> String;
    fn effort(&mut self, effort: String);
    fn bind(&mut self, _path: Option<&std::path::Path>) {}
    /// (model, context window) a running thread reported, for Codex.
    fn seen(&self) -> Option<(String, u64)> { None }
    fn durable_cursor(&self) -> bool { false }
    fn restore_cursor(&mut self, _value: V) {}
    fn checkpoint(&self) -> Option<V> { None }
    fn take_partial_usage(&mut self)->Option<V>{None}
    fn reply_max(&mut self, _cap: u64) {}
    fn cancel(&mut self) {}
    /// native.Signed.handoff is there: the chat's own conversation can write the handoff from the context it holds.
    fn handoff_ok(&self) -> bool { false }
    /// Ends the native conversation and forgets its checkpoint, as native.Signed.handoff does when it is done.
    fn close(&mut self) {}
    /// native.Signed.label
    fn label(&self) -> &'static str { "" }
}
/// native.HANDOFF: added to FreeHand's handoff instruction when the native conversation writes it.
pub const NATIVE_HANDOFF: &str = " Reply with the handoff as plain text. Do not call the tool.";
impl Active {
    /// Points the client somewhere else, as the tests do with a loopback server.
    pub fn endpoint(&mut self, https: bool, host: &str, port: u16) {
        match self { Active::Claude(c) => c.endpoint(https, host, port), Active::Alt(a) => a.net.pin = Some((https, host.into(), port)), Active::Native(_) => {} }
    }
    pub fn set_system(&mut self, system: String) {
        match self { Active::Claude(c) => c.system = system, Active::Alt(a) => a.system = system, Active::Native(n) => n.set_system(system) }
    }
    pub fn system(&self) -> String { match self { Active::Claude(c) => c.system.clone(), Active::Alt(a) => a.system.clone(), Active::Native(n) => n.system() } }
    pub fn transport(&self) -> Arc<dyn Transport> {
        match self { Active::Claude(c) => c.transport.clone(), Active::Alt(a) => a.net.transport.clone(), Active::Native(_) => default_transport() }
    }
    pub fn set_transport(&mut self, t: Arc<dyn Transport>) {
        match self { Active::Claude(c) => c.transport = t, Active::Alt(a) => a.net.transport = t, Active::Native(_) => {} }
    }
    pub fn summary_max(&self) -> Option<u64> { match self { Active::Claude(c) => Some(c.summary_max), Active::Alt(a) => a.summary_max, Active::Native(_) => None } }
    pub fn set_summary_max(&mut self, v: u64) { match self { Active::Claude(c) => c.summary_max = v, Active::Alt(a) => a.summary_max = Some(v), Active::Native(_) => {} } }
    pub fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>, V, String)> {
        match self { Active::Claude(c) => c.call(model, messages, emit, summary), Active::Alt(a) => a.call(model, messages, emit, summary), Active::Native(n) => n.call(model, messages, emit, summary) }
    }
}
/// The native CLI clients, once their modules are in this build. Returns None to say a module is missing.
pub type NativeMaker = fn(name: &str, stop: Stop, cfg: &V) -> Option<std::result::Result<Box<dyn Native>, String>>;
pub static NATIVE: OnceLock<NativeMaker> = OnceLock::new();
// NATIVE is set once per process. A test that needs a client of its own puts its maker here, for its own thread.
#[cfg(test)]
thread_local! { pub static OWN_NATIVE: std::cell::Cell<Option<NativeMaker>> = const { std::cell::Cell::new(None) }; }
fn native(name: &str, stop: Stop, cfg: &V) -> Option<std::result::Result<Box<dyn Native>, String>> {
    #[cfg(test)]
    if let Some(make) = OWN_NATIVE.with(|m| m.get()) { return make(name, stop, cfg) }
    NATIVE.get().and_then(|make| make(name, stop, cfg))
}

/// providers.backend: the client a chat's turns run through.
pub struct Backend {
    pub name: String, pub mid: String, cfg: V, stop: Stop, keys: Keys,
    pub active: Active, pub details: V, pub public: V,
    /// Set by roomy() for a handoff that Sonnet writes over its own connection.
    wide: u64, was: Option<u64>,
    /// Where a borrowed Sonnet helper connects; the tests point it at a loopback server.
    pub helper_endpoint: Option<(bool, String, u16)>,
}
impl Backend {
    pub fn new(name: &str, stop: Stop, cfg: &V, mid: Option<&str>, keys: Keys) -> std::result::Result<Self, String> {
        let mid = mid.filter(|m| !m.is_empty()).map(String::from)
            .or_else(|| cfg.get(name).map(pystr)).or_else(|| default_of(name).map(String::from)).unwrap_or_default();
        if !matches!(name, "Codex" | "Claude Code") && !store::is_saved(name)
            && name_of(name).is_none() { return Err("This provider is not enabled in this build.".into()) }
        let saved = saved_entry(cfg, name);
        let protocol = route(cfg, name, &mid);
        let base = match &saved { Some(e) => s(&e["base_url"]).to_string(), None => cfg.get("CustomBase").map(pystr).unwrap_or_default() };
        let key = if !matches!(name,"Codex"|"Claude Code") && (name != "Bedrock" || bedrock_auth(cfg) == "api_key") { keys(name, &base) } else { String::new() };
        if name=="Bedrock" && bedrock_auth(cfg)=="api_key" && key.is_empty() {
            return Err("Add a Bedrock API key in Models & keys.".into())
        }
        let alt = |p: &str, base: Option<String>, public: bool| crate::alternate::Alternate::new(p, &key, stop.clone(), base.as_deref(), public);
        let mut active = if present("provider_store") && store::is_saved(name) {
            if saved.is_none() { return Err("Saved connection not found. Open Models & keys.".into()) }
            if !present("alternate") { return Err("Saved connections require alternate provider support.".into()) }
            let mut a = alt("Zen", Some(catalog::base_url(&base)?), false)?;
            a.route = store::conn_name(name)?;
            a.api = match protocol.as_deref() { Some("responses") => "openai", Some("messages") => "messages", _ => "zen" }.into();
            Active::Alt(a)
        } else if name == "Claude Code" || name == "Codex" {
            match native(name, stop.clone(), cfg) {
                Some(n) => Active::Native(n?),
                None => return Err(format!("{name} is not available in this build.")),
            }
        } else if name == "Anthropic" || protocol.as_deref() == Some("messages") {
            if key.is_empty() { return Err(format!("Connect {} in Models & keys.", name_of(name).unwrap_or(name))) }
            Active::Claude(Claude::new(&key, stop.clone(), name == "Zen"))
        } else if !present("alternate") {
            return Err(format!("'{name}'"));
        } else if name == "Custom" {
            Active::Alt(alt("Zen", Some(catalog::base_url(&base)?), false)?)
        } else {
            let public = name == "Zen" && truthy(&metadata(cfg, name, &mid)["free"]);
            let mut a = alt(name, None, public)?;
            if protocol.as_deref() == Some("responses") { a.api = "openai".into() }
            Active::Alt(a)
        };
        if let (Active::Alt(a), "Bedrock") = (&mut active, name) {
            a.auth = bedrock_auth(cfg).into();
            a.profile = cfg.get("profile").map(pystr).unwrap_or_else(|| "default".into());
            a.region = cfg.get("region").map(pystr).unwrap_or_default();
        }
        let details = metadata(cfg, name, &mid);
        let mut effort = effective_effort(cfg, name, &details);
        let level = if effort == "default" { String::new() } else { effort.clone() };
        let cache_mode = prefs::get_s(cfg, "api_cache", "");
        match &mut active {
            Active::Claude(c) => { c.effort = level; c.cache_mode = cache_mode }
            Active::Alt(a) => {
                a.advertised_efforts = details.get("efforts").cloned().unwrap_or_else(|| json!([]));
                a.effort = level;
                a.effort_via = details["converse"].as_str().unwrap_or("").to_string();
                a.cache = truthy(&details["cache"]);
                a.cache_mode = cache_mode;
                let tier = prefs::get_s(cfg, "service_tier", "");
                let listed = match &details["tiers"] { V::Array(t) => t.iter().any(|x| x == tier.as_str()), V::String(t) => t.contains(&tier), V::Object(o) => o.contains_key(&tier), _ => false };
                if (tier == "flex" || tier == "priority") && (listed || (name == "OpenAI" && details.get("tiers").is_none())) { a.service_tier = tier }
            }
            Active::Native(n) => n.effort(level),
        }
        active.set_system(instructions(cfg, name));
        // This is what FreeHand actually requests. Native defaults aren't known.
        let cap = reply_cap(cfg, name, &mid, &details);
        if name != "Codex" && name != "Claude Code" {
            let native = matches!(active, Active::Claude(_));
            // A handoff gets twice the usual room where the model is known to have it: a thinking model spends part of it before it writes.
            let usual = if native { SUMMARY } else { crate::alternate::MAX_OUT };
            let mut room = num(&details, "output").or(num(&details, "reply")).map_or(usual, |top| (2 * usual).min(top));
            if let Some(total) = num(&details, "window").or(num(&details, "context")) { room = room.min(1024u64.max(total / 4)) }
            active.set_summary_max(room);
            if let Active::Alt(a) = &active { if effort != "default" { effort = a.effort_level() } }
        }
        if cap > 0 {
            match &mut active { Active::Claude(c) => c.reply_max = cap, Active::Alt(a) => a.max_out = Some(cap), Active::Native(n) => n.reply_max(cap) }
        }
        let public = json!({"effort": effort, "max_output": if cap > 0 { V::from(cap) } else { V::from("client") }});
        Ok(Backend { name: name.into(), mid, cfg: cfg.clone(), stop, keys, active, details, public, wide: 0, was: None, helper_endpoint: None })
    }
    /// A Sonnet handoff for a chat on another provider travels over its own Anthropic or OpenCode connection.
    pub fn borrows(&self, model: &str) -> bool { !["Anthropic", "Claude Code", "Codex"].contains(&self.name.as_str()) && model == SONNET && self.mid != SONNET }
    /// A backend around a native client a test made, where Backend::new would take one from NATIVE (set once per process).
    #[cfg(test)]
    pub fn around(name: &str, mid: &str, cfg: &V, stop: Stop, native: Box<dyn Native>) -> Self {
        Backend { name: name.into(), mid: mid.into(), cfg: cfg.clone(), stop, keys: Arc::new(|_, _| String::new()),
            active: Active::Native(native), details: json!({}), public: json!({"effort": "", "max_output": "client"}),
            wide: 0, was: None, helper_endpoint: None }
    }
}
impl Client for Backend {
    fn stop(&self) -> Stop { self.stop.clone() }
    fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>, V, String)> {
        if summary && self.borrows(model) {
            let console = self.cfg["writer"] == "Zen";
            let provider = if console { "Zen" } else { "Anthropic" };
            let key = (self.keys)(provider, "");
            if key.is_empty() { return err(format!("Add a {} key for Sonnet compaction. Session preserved.", name_of(provider).unwrap_or(provider))) }
            let mut helper = Claude::new(&key, self.stop.clone(), console);
            helper.transport = self.active.transport();
            if let Some((https, host, port)) = &self.helper_endpoint { helper.endpoint(*https, host, *port) }
            if self.wide > 0 { helper.summary_max = self.wide }
            return helper.call(model, messages, emit, true);
        }
        self.active.call(model, messages, emit, summary)
    }
    fn limit(&self) -> u64 {
        let seen = match &self.active { Active::Native(n) => n.seen(), _ => None };
        context_limit(&self.cfg, &self.name, &self.mid, None, seen.as_ref())
    }
    /// The model that writes the handoff for a chat on model, as handoff_writer in Settings says.
    fn writer(&self, model: &str) -> String {
        let mode = prefs::get_s(&self.cfg, "handoff_writer", "");
        if mode == "self" || self.name == "Codex" || !small(model) { return model.into() }
        if mode == "sonnet" || self.name == "Anthropic" || self.name == "Claude Code" { SONNET.into() } else { model.into() }
    }
    fn max_output(&self) -> Option<u64> { self.public["max_output"].as_u64() }
    fn roomy(&mut self, writer: &str) -> Option<u64> {
        let target = if writer.is_empty() { self.mid.clone() } else { writer.to_string() };
        if self.borrows(&target) { self.wide = 2 * SUMMARY; return Some(self.wide) }
        let was = self.active.summary_max()?;
        if was == 0 { return None }
        let info = if target == self.mid { self.details.clone() } else { metadata(&self.cfg, &self.name, &target) };
        let top = num(&info, "output").or(if self.name == "Anthropic" && known_model(&target) { Some(2 * SUMMARY) } else { None });
        let mut room = top.map_or(was, |top| was.max((was * 2).min(top)));
        if let Some(total) = num(&info, "window").or(num(&info, "context")) { room = room.min(1024u64.max(total / 4)) }
        self.was = Some(was);
        self.active.set_summary_max(room);
        Some(room)
    }
    fn unroomy(&mut self) {
        self.wide = 0;
        if let Some(was) = self.was.take() { self.active.set_summary_max(was) }
    }
    fn strip_detail(&self) -> bool { prefs::get_s(&self.cfg, "strip_log", "") == "detail" }
    fn durable_cursor(&self) -> bool { matches!(&self.active, Active::Native(n) if n.durable_cursor()) }
    fn restore_cursor(&mut self, value: V) {
        if let Active::Native(n) = &mut self.active { n.restore_cursor(value); }
    }
    fn take_partial_usage(&mut self)->Option<V>{
        if let Active::Native(n)=&mut self.active { n.take_partial_usage() } else { None }
    }
    fn checkpoint(&self) -> Option<V> {
        if let Active::Native(n) = &self.active { n.checkpoint() } else { None }
    }
    fn can_handoff(&self) -> bool { matches!(&self.active, Active::Native(n) if n.handoff_ok()) }
    /// native.Signed.handoff: the conversation is given the instruction after everything it holds, and ends either way.
    fn handoff(&mut self, model: &str, messages: &[V], instruction: &str) -> Result<(Vec<V>, V, String)> {
        let Active::Native(n) = &mut self.active else { return err("This route has no native conversation to write the handoff.") };
        let mut all = messages.to_vec();
        all.push(crate::user(&format!("{instruction}{NATIVE_HANDOFF}")));
        let step = n.call(model, &all, &mut |_| {}, false);
        n.close();
        let step = step?;
        if step.2 != "end_turn" { return err(format!("{} did not finish the handoff. Previous context preserved.", n.label())) }
        Ok(step)
    }
    fn bind(&mut self, path: Option<&std::path::Path>) {
        match &mut self.active { Active::Alt(a) => a.bind(path), Active::Native(n) => n.bind(path), Active::Claude(_) => {} }
    }
}
/// providers.window: the context size compaction works from. Codex leaves room so FreeHand hands off before Codex compacts.
pub fn window(cfg: &V, name: &str, mid: &str) -> u64 {
    let size = num(&metadata(cfg, name, mid), "context");
    if name == "Codex" { return (size.unwrap_or(CODEX_WINDOW) as f64 * 0.85) as u64 }
    size.unwrap_or(0)
}
pub const CODEX_WINDOW: u64 = 258400;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Seal;
    use std::io::{self, Cursor};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// providers.context_limit for Codex: 85% of what its own model's thread reported, else of the catalog's size, else of
    /// CODEX_WINDOW, less threshold's margin. A listed item does not change it (the model picker asks the same way).
    #[test]
    fn codex_limit_follows_the_size_its_thread_reported() {
        let cfg = json!({"catalog":{"Codex":{"gpt-a":{"context":200000}}}});
        assert_eq!(context_limit(&cfg, "Codex", "gpt-b", None, None), 203640);
        assert_eq!(context_limit(&cfg, "Codex", "gpt-a", None, None), 154000);
        assert_eq!(context_limit(&cfg, "Codex", "gpt-a", Some(&json!({"context":50000,"window":60000})), None), 154000);
        assert_eq!(context_limit(&cfg, "Codex", "gpt-a", None, Some(&("gpt-a".to_string(), 100000))), 69000);
        assert_eq!(context_limit(&cfg, "Codex", "gpt-a", None, Some(&("gpt-b".to_string(), 100000))), 154000);
        assert_eq!(context_limit(&cfg, "Codex", "gpt-b", None, Some(&("gpt-b".to_string(), 1_000_000))), 300000);
    }

    struct Mask;
    impl Seal for Mask {
        fn protect(&self, data: &[u8]) -> io::Result<Vec<u8>> { Ok(data.iter().rev().copied().collect()) }
        fn unprotect(&self, data: &[u8]) -> io::Result<Vec<u8>> { Ok(data.iter().rev().copied().collect()) }
    }
    #[derive(Clone)]
    struct Call { path: String, headers: Vec<(String, String)>, body: Vec<u8> }
    struct Fake { calls: Arc<Mutex<Vec<Call>>>, route: Box<dyn Fn(&Request) -> (u16, Vec<u8>) + Send + Sync> }
    impl Fake {
        fn new(route: impl Fn(&Request) -> (u16, Vec<u8>) + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Fake { calls: Arc::new(Mutex::new(vec![])), route: Box::new(route) })
        }
        fn calls(&self) -> Vec<Call> { self.calls.lock().unwrap().clone() }
    }
    impl Transport for Fake {
        fn post(&self, r: &Request, _: &Stop) -> io::Result<Response> {
            self.calls.lock().unwrap().push(Call { path: r.path.into(),
                headers: r.headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body: r.body.to_vec() });
            let (status, body) = (self.route)(r);
            Ok(Response { status, headers: vec![("Content-Type".into(), "application/json".into())], body: Box::new(Cursor::new(body)), hook: None })
        }
    }
    fn reply(v: V) -> Vec<u8> { serde_json::to_vec(&v).unwrap() }
    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("baryframe-provider-{name}-{}", crate::token_hex(9)));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
    fn messages() -> Vec<V> { vec![json!({"role": "user", "content": [{"type": "text", "text": "test"}]})] }

    #[test]
    fn test_paste_save_refresh() {
        let data = temp("paste");
        let base = "http://127.0.0.1:8123/v1";
        let fake = Fake::new(|r| {
            if r.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("Authorization") && *v == "Bearer fake-good") {
                (200, reply(json!({"data": [
                    {"id": "alpha", "capabilities": {"reasoning": {"supported": false}}},
                    {"id": "beta", "context_length": 24000, "max_output_tokens": 4096,
                     "supported_reasoning_efforts": ["high", "max"], "supported_parameters": ["tools", "temperature"]},
                    {"id": "embedding-x"}]})))
            } else { (401, reply(json!({"error": "rejected"}))) }
        });
        let net = crate::catalog::Net { transport: fake.clone(), pin: None };
        let found = crate::catalog::discover(&net, &crate::catalog::Params { name: "Custom".into(), key: "fake-good".into(), base: base.into(), ..Default::default() }).unwrap();
        let calls = fake.calls();
        assert_eq!((calls[0].path.as_str(), calls[0].headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.as_str())),
                   ("/v1/models", Some("Bearer fake-good")));
        assert_eq!(found.len(), 3);
        assert_eq!(efforts("Custom", &found["beta"]), vec!["default", "high", "max"]);
        assert_eq!((found["beta"]["context"].as_u64(), found["beta"]["output"].as_u64()), (Some(24000), Some(4096)));

        let mut cfg = json!({"CustomBase": base, "catalog": {"Custom": found}, "prefs": {"effort": "high"}});
        let labels: Vec<String> = options(&cfg, false).into_iter().filter(|(_, (p, _))| p == "Custom").map(|(l, _)| l).collect();
        assert_eq!(labels, ["alpha · Compatible API", "beta · Compatible API"]);
        profile::set_credential(&data, &Mask, "Custom", "fake-good", base).unwrap();
        let keyfile = profile::keyfile(&data, "Custom").unwrap();
        assert!(!String::from_utf8_lossy(&std::fs::read(&keyfile).unwrap()).contains("fake-good"));
        assert_eq!(profile::credential(&data, &Mask, "Custom", base).unwrap(), "fake-good");
        assert_eq!(profile::credential(&data, &Mask, "Custom", &format!("{base}/other")).unwrap(), "");

        let bad = Fake::new(|_| (401, reply(json!({"error": "rejected"}))));
        let err = crate::catalog::discover(&crate::catalog::Net { transport: bad, pin: None },
            &crate::catalog::Params { name: "Custom".into(), key: "fake-bad".into(), base: base.into(), ..Default::default() }).unwrap_err();
        assert!(err.contains("rejected"), "{err}");
        assert_eq!(profile::credential(&data, &Mask, "Custom", base).unwrap(), "fake-good");

        cfg["prefs"] = json!({"effort": "max", "max_output": 2048});
        let key = "fake-good".to_string();
        let keys: Keys = Arc::new(move |_, _| key.clone());
        let mut backend = Backend::new("Custom", Stop::new(), &cfg, Some("beta"), keys).unwrap();
        let fake = Fake::new(|_| (200, reply(json!({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}}))));
        backend.active.set_transport(fake.clone());
        let (parts, _, reason) = backend.active.call("beta", &messages(), &mut |_| {}, false).unwrap();
        assert_eq!(parts, vec![json!({"type": "text", "text": "ok"})]);
        assert_eq!(reason, "end_turn");
        let sent: V = serde_json::from_slice(&fake.calls()[0].body).unwrap();
        assert_eq!(sent["reasoning_effort"], "max");
        assert_eq!(sent["max_tokens"], 2048);
        assert_eq!(sent["model"], "beta");
        let alpha = Backend::new("Custom", Stop::new(), &cfg, Some("alpha"), Arc::new(|_, _| "fake-good".into())).unwrap();
        assert_eq!(alpha.public["effort"], "default");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn test_bedrock_api_key_route_and_profile_preserved() {
        let data = temp("bedrock");
        let good = "ABSK-synthetic-bedrock-secret-999";
        let fake = Fake::new(move |r| {
            if !r.headers.iter().any(|(k, v)| *k == "Authorization" && v == &format!("Bearer {good}")) {
                return (403, reply(json!({"message": "forbidden"})))
            }
            if r.path == "/foundation-models" {
                return (200, reply(json!({"inferenceProfileSummaries": []})))
            }
            if r.path.contains("nextToken=p2") {
                return (200, reply(json!({"inferenceProfileSummaries": [
                    {"inferenceProfileId": "us.amazon.titan-embed-text-v2:0", "status": "ACTIVE"},
                    {"inferenceProfileId": "us.anthropic.claude-sonnet-5-5-v1:0", "status": "INACTIVE"}]})))
            }
            (200, reply(json!({"inferenceProfileSummaries": [{"inferenceProfileId": "us.amazon.nova-2-lite-v1:0", "status": "ACTIVE"}], "nextToken": "p2"})))
        });
        let net = crate::catalog::Net { transport: fake.clone(), pin: None };
        let found = crate::catalog::discover(&net, &crate::catalog::Params { name: "Bedrock".into(), key: good.into(), region: "us-east-1".into(), auth: "api_key".into(), ..Default::default() }).unwrap();
        assert_eq!(found.keys().cloned().collect::<Vec<_>>(), ["us.amazon.nova-2-lite-v1:0", "us.amazon.titan-embed-text-v2:0"]);
        assert_eq!(found["us.amazon.nova-2-lite-v1:0"]["other"], json!(false));
        assert_eq!(found["us.amazon.titan-embed-text-v2:0"]["other"], json!(true));
        let bad_key = "ABSK-wrong-secret-xyz";
        let bad = Fake::new(|_| (403, reply(json!({"message": "forbidden"}))));
        let err = crate::catalog::discover(&crate::catalog::Net { transport: bad, pin: None },
            &crate::catalog::Params { name: "Bedrock".into(), key: bad_key.into(), region: "us-east-1".into(), auth: "api_key".into(), ..Default::default() }).unwrap_err();
        assert!(!err.contains(bad_key), "{err}");

        profile::set_credential(&data, &Mask, "Bedrock", good, "us-east-1").unwrap();
        let keyfile = profile::keyfile(&data, "Bedrock").unwrap();
        assert!(!String::from_utf8_lossy(&std::fs::read(&keyfile).unwrap()).contains(good));
        let cfg = json!({"bedrock_auth": "api_key", "region": "us-east-1"});
        let has = |n: &str| profile::keyfile(&data, n).is_ok_and(|p| p.exists());
        assert!(!needs_key(&cfg, "Bedrock", "us.amazon.nova-2-lite-v1:0", &has));
        assert_eq!(binding(&cfg, "Bedrock", "us.amazon.nova-2-lite-v1:0"), ["api_key", "us-east-1"]);
        let key = good.to_string();
        let keys: Keys = Arc::new(move |_, _| key.clone());
        let mut backend = Backend::new("Bedrock", Stop::new(), &cfg, Some("us.amazon.nova-2-lite-v1:0"), keys).unwrap();
        let answer = json!({"stopReason": "end_turn", "output": {"message": {"role": "assistant", "content": [
            {"text": "bedrock ok"}, {"citationsContent": {"citations": []}}]}},
            "usage": {"inputTokens": 12, "outputTokens": 5, "cacheReadInputTokens": 3, "cacheWriteInputTokens": 2}});
        let fake = Fake::new(move |_| (200, reply(answer.clone())));
        backend.active.set_transport(fake);
        let (result, notices) = crate::organic::capture("test", true, || backend.active.call("us.amazon.nova-2-lite-v1:0", &messages(), &mut |_| {}, false));
        let (parts, usage, reason) = result.unwrap();
        assert_eq!(parts, vec![json!({"type": "text", "text": "bedrock ok"})]);
        assert_eq!(usage, json!({"input_tokens": 12, "output_tokens": 5, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 2}));
        assert_eq!(reason, "end_turn");
        assert_eq!(notices.iter().map(|n| n["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["citationsContent"]);

        let mut bad_alt = crate::alternate::Alternate::new("Bedrock", bad_key, Stop::new(), None, false).unwrap();
        bad_alt.auth = "api_key".into(); bad_alt.region = "us-east-1".into();
        bad_alt.net.transport = Fake::new(|_| (401, reply(json!({"message": "denied"}))));
        let err = bad_alt.call("us.amazon.nova-2-lite-v1:0", &messages(), &mut |_| {}, false).unwrap_err();
        assert!(!err.to_string().contains(bad_key), "{err}");
        let prof = json!({"profile": "work", "region": "us-west-2"});
        assert_eq!(bedrock_auth(&prof), "profile");
        assert!(!needs_key(&prof, "Bedrock", "us.amazon.nova-2-lite-v1:0", &|_| false));
        assert_eq!(binding(&prof, "Bedrock", "us.amazon.nova-2-lite-v1:0"), ["work", "us-west-2"]);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn test_removable_provider_store_fallback() {
        let cfg = json!({"saved_connections": {"Ghost": {"base_url": "http://127.0.0.1:9999/v1", "format": "chat-completions", "model": "x"}}});
        let opts = options_impl(&cfg, false, false);
        assert!(opts.iter().any(|(label, _)| label == "Sonnet 5.5"));
        assert!(!opts.iter().any(|(_, (provider, _))| provider.starts_with("Saved:")));
        let with = options_impl(&cfg, false, true);
        assert!(with.iter().any(|(_, (provider, mid))| provider == "Saved:Ghost" && mid == "x"));
    }
}
#[cfg(test)]
#[path = "ported/api_errors.rs"]
mod ported_api_errors;
#[cfg(test)]
#[path = "ported/api_wire.rs"]
mod ported_api_wire;
