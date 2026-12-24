//! catalog.py: user-initiated model discovery. No projects, chat messages or redirects.
use crate::*;
use crate::provider::{Request, Transport};
use std::{io::{self, Read}, sync::Arc, time::Duration};

pub const BASES: [(&str, &str); 4] = [("Anthropic", "https://api.anthropic.com/v1"), ("OpenAI", "https://api.openai.com/v1"),
    ("Gemini", "https://generativelanguage.googleapis.com/v1beta/openai"), ("Zen", "https://opencode.ai/inference/v1")];
pub fn base_for(p: &str) -> Option<&'static str> { BASES.iter().find(|b| b.0 == p).map(|b| b.1) }
pub const ROUTES: [&str; 3] = ["messages", "responses", "chat-completions"];
pub const LEVELS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// model.MODEL_RE
pub fn model_ok(mid: &str) -> bool {
    let b = mid.as_bytes();
    !b.is_empty() && b.len() <= 200 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || b"._:/-".contains(c))
}
/// model.REGION_RE: [a-z]{2}(-[a-z]+)+-\d
pub fn region_ok(r: &str) -> bool {
    let parts: Vec<&str> = r.split('-').collect();
    parts.len() >= 3 && parts[0].len() == 2 && parts[0].bytes().all(|c| c.is_ascii_lowercase())
        && parts[1..parts.len() - 1].iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_lowercase()))
        && parts[parts.len() - 1].len() == 1 && parts[parts.len() - 1].bytes().all(|c| c.is_ascii_digit())
}
/// NON_CHAT: model IDs that are not text chat, matched between separators.
pub fn non_chat(mid: &str) -> bool {
    const WORDS: [&str; 17] = ["audio", "image", "embedding", "moderation", "realtime", "transcribe", "tts", "whisper", "sora", "dall-e", "babbage",
        "davinci", "search-preview", "imagen", "veo", "aqa", ""];
    let low = mid.to_ascii_lowercase();
    let b = low.as_bytes();
    let sep = |c: u8| b"/:._-".contains(&c);
    (0..=b.len()).any(|i| (i == 0 || sep(b[i - 1])) && WORDS[..16].iter().any(|w| {
        let j = i + w.len();
        b[i..].starts_with(w.as_bytes()) && (j == b.len() || sep(b[j]))
    }))
}
/// BEDROCK_OTHER
pub fn bedrock_other(mid: &str) -> bool { ["embed", "canvas", "reel", "sonic", "rerank", "pegasus", "stability."].iter().any(|w| mid.contains(w)) }

/// The parts of urllib.parse.urlsplit that FreeHand reads, for text base_url already let through.
#[derive(Debug, Clone, PartialEq)]
pub struct Url { pub scheme: String, pub host: Option<String>, pub port: Option<u16>, pub path: String }
pub fn urlsplit(value: &str) -> std::result::Result<Url, ()> {
    let mut rest = value;
    let mut scheme = String::new();
    if let Some(i) = rest.find(':') {
        let head = &rest[..i];
        if i > 0 && head.as_bytes()[0].is_ascii_alphabetic() && head.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c)) {
            scheme = head.to_ascii_lowercase();
            rest = &rest[i + 1..];
        }
    }
    let mut netloc = "";
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = &after[..end];
        rest = &after[end..];
        if netloc.contains('[') != netloc.contains(']') { return Err(()) }
        if netloc.contains('[') {
            let inner = netloc.split_once('[').map(|x| x.1).unwrap_or("").split(']').next().unwrap_or("");
            if let Some(v) = inner.strip_prefix('v') {
                let ok = v.split_once('.').is_some_and(|(hex, tail)| !hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit()) && !tail.is_empty());
                if !ok { return Err(()) }
            } else if inner.parse::<std::net::Ipv6Addr>().is_err() { return Err(()) }
        }
    }
    let info = netloc.rsplit_once('@').map_or(netloc, |x| x.1);
    let (host, port) = match info.split_once('[') {
        Some((_, br)) => { let (h, p) = br.split_once(']').unwrap_or((br, "")); (h, p.split_once(':').map_or("", |x| x.1)) }
        None => info.split_once(':').unwrap_or((info, "")),
    };
    let port = if port.is_empty() { None } else {
        if !port.bytes().all(|c| c.is_ascii_digit()) { return Err(()) }
        Some(port.parse::<u32>().ok().filter(|p| *p <= 65535).ok_or(())? as u16)
    };
    let host = if host.is_empty() { None } else { Some(host.to_ascii_lowercase()) };
    let path = rest.split(['?', '#']).next().unwrap_or("").to_string();
    Ok(Url { scheme, host, port, path })
}
/// catalog.base_url: the address, checked, without a trailing slash. Err is CatalogError's text.
pub fn base_url(value: &str) -> std::result::Result<String, String> {
    if value.is_empty() || !value.is_ascii() || value.len() > 512 || value.chars().any(|c| py_space(c) || !printable_char(c) || "\\?#@%".contains(c)) {
        return Err("Enter a base URL without credentials, query parameters or spaces.".into());
    }
    let u = urlsplit(value).map_err(|_| "Invalid provider address or port.".to_string())?;
    let host = u.host.clone().unwrap_or_default();
    if host.is_empty() || u.port == Some(0) || !host.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c)) { return Err("Invalid provider host.".into()) }
    if u.scheme != "https" && !(u.scheme == "http" && ["127.0.0.1", "::1", "localhost"].contains(&host.as_str())) {
        return Err("Use HTTPS. Plain HTTP is supported only on this computer.".into());
    }
    if !u.path.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._~-".contains(&c)) || u.path.split('/').any(|x| x == "." || x == "..") { return Err("Invalid API path.".into()) }
    let p = u.path.trim_end_matches('/');
    if ["/models", "/chat/completions", "/responses"].iter().any(|t| p.ends_with(t)) { return Err("Use the base URL, usually ending in /v1.".into()) }
    Ok(value.trim_end_matches('/').to_string())
}
/// Where catalog.connection sends: (https, host, port, path prefix).
#[derive(Debug, Clone, PartialEq)]
pub struct Dest { pub https: bool, pub host: String, pub port: u16, pub path: String }
pub fn connection(base: &str) -> std::result::Result<Dest, String> {
    let u = urlsplit(&base_url(base)?).map_err(|_| "Invalid provider address or port.".to_string())?;
    let https = u.scheme == "https";
    Ok(Dest { https, host: u.host.unwrap_or_default(), port: u.port.unwrap_or(if https { 443 } else { 80 }), path: u.path })
}
pub fn validate_key(key: &str) -> std::result::Result<(), String> { crate::profile::validate_key(key) }

/// The transport a lookup goes through. `pin` sends every request to one test server instead of the provider's host.
#[derive(Clone)]
pub struct Net { pub transport: Arc<dyn Transport>, pub pin: Option<(bool, String, u16)> }
impl Default for Net { fn default() -> Self { Net { transport: provider::default_transport(), pin: None } } }
pub struct Got { pub status: u16, pub headers: Vec<(String, String)>, pub body: Vec<u8> }
impl Got { pub fn header(&self, name: &str) -> Option<String> { let v: Vec<&str> = self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect(); if v.is_empty() { None } else { Some(v.join(", ")) } } }
impl Net {
    /// One request and its body, read up to `cap` bytes (status 200) or `other` bytes (any other status).
    pub fn send(&self, method: &str, d: &Dest, path: &str, headers: &[(&str, &str)], body: &[u8], timeout: Duration, cap: u64, other: u64, stop: &Stop) -> io::Result<Got> {
        let (https, host, port) = match &self.pin { Some((h, n, p)) => (*h, n.clone(), *p), None => (d.https, d.host.clone(), d.port) };
        let req = Request { method, https, host: &host, port, path, headers, body, timeout };
        let mut r = self.transport.post(&req, stop)?;
        let mut buf = vec![];
        (&mut r.body).take(if r.status == 200 { cap } else { other }).read_to_end(&mut buf)?;
        Ok(Got { status: r.status, headers: r.headers.clone(), body: buf })
    }
}
/// type(exc).__name__ for what the socket, TLS and HTTP layers raise.
pub fn py_name(e: &io::Error) -> String {
    use io::ErrorKind::*;
    let t = e.to_string();
    for (code, name) in [("(12007)", "gaierror"), ("(12029)", "ConnectionRefusedError"), ("(12030)", "ConnectionResetError"), ("(12152)", "BadStatusLine"),
                         ("(12175)", "SSLError"), ("(12045)", "SSLCertVerificationError"), ("(12044)", "SSLError"), ("(12037)", "SSLCertVerificationError"), ("(12038)", "SSLCertVerificationError")] {
        if t.ends_with(code) { return name.into() }
    }
    match e.kind() {
        ConnectionRefused => "ConnectionRefusedError", ConnectionReset => "ConnectionResetError", ConnectionAborted => "ConnectionAbortedError",
        TimedOut | WouldBlock => "TimeoutError", NotFound => "gaierror", UnexpectedEof => "RemoteDisconnected", InvalidData => "BadStatusLine",
        BrokenPipe => "BrokenPipeError", _ => "OSError",
    }.into()
}
fn json_name(e: &serde_json::Error) -> &'static str { if e.to_string().contains("recursion limit") { "RecursionError" } else { "JSONDecodeError" } }
const MIB4: u64 = 4 * 1024 * 1024;

fn supported(v: &V) -> Option<bool> { let v = if v.is_object() { &v["supported"] } else { v }; v.as_bool() }
fn obj(v: &V) -> serde_json::Map<String, V> { v.as_object().cloned().unwrap_or_default() }
fn number(vals: &[&V]) -> Option<u64> { vals.iter().find_map(|v| v.as_u64().filter(|n| (1..=100_000_000).contains(n))) }
/// catalog.model_config: only typed model facts. Nothing here can name a destination.
pub fn model_config(entry: &V) -> serde_json::Map<String, V> {
    let cap = obj(&entry["capabilities"]);
    let cap = V::Object(cap);
    let reasoning = V::Object(obj(&cap["reasoning"]));
    let mut effort = if cap.get("effort").is_some() { cap["effort"].clone() } else { reasoning["effort"].clone() };
    if effort.is_null() {
        for f in ["supported_reasoning_efforts", "reasoning_efforts", "reasoning_effort", "efforts"] {
            if entry[f].is_array() { effort = entry[f].clone(); break }
        }
    }
    let mut info = serde_json::Map::new();
    if supported(&effort) == Some(false) || supported(&cap["reasoning"]) == Some(false) { info.insert("efforts".into(), json!([])); }
    else if effort.is_object() {
        let v: Vec<&str> = LEVELS.iter().copied().filter(|k| supported(&effort[*k]) == Some(true)).collect();
        if !v.is_empty() { info.insert("efforts".into(), json!(v)); }
    } else if let Some(list) = effort.as_array() {
        info.insert("efforts".into(), json!(LEVELS.iter().filter(|k| list.iter().any(|x| x == **k)).collect::<Vec<_>>()));
    }
    let lim = V::Object(obj(&entry["limit"]));
    let top = V::Object(obj(&entry["top_provider"]));
    for (k, n) in [("window", number(&[&lim["context"], &entry["context_length"], &entry["context_window"]])), ("input", number(&[&lim["input"], &entry["max_input_tokens"]])),
                   ("output", number(&[&lim["output"], &entry["max_output_tokens"], &entry["max_tokens"], &top["max_completion_tokens"]]))] {
        if let Some(n) = n { info.insert(k.into(), json!(n)); }
    }
    let pick = |a: &str, b: &str| if cap.get(a).is_some() { cap[a].clone() } else { cap[b].clone() };
    let mut flags: Vec<(&str, V)> = vec![("tools", pick("tools", "tool_use")), ("temperature", cap["temperature"].clone()), ("reasoning", pick("reasoning", "thinking")),
        ("structured", pick("structured_output", "structured_outputs")), ("images", cap["image_input"].clone()), ("pdf", cap["pdf_input"].clone()), ("batch", cap["batch"].clone())];
    if let Some(inputs) = entry["modalities"].as_object().and_then(|m| m.get("input")).and_then(V::as_array) {
        flags[4].1 = json!(inputs.iter().any(|x| x == "image"));
        flags[5].1 = json!(inputs.iter().any(|x| x == "pdf"));
    }
    if let Some(params) = entry["supported_parameters"].as_array() {
        for i in [0, 1] { if flags[i].1.is_null() { flags[i].1 = json!(params.iter().any(|x| x == flags[i].0)) } }
    }
    for (name, v) in flags { if let Some(b) = supported(&v) { info.insert(name.into(), json!(b)); } }
    if let Some(t) = cap["service_tier"].as_array() { info.insert("tiers".into(), json!(["priority", "flex", "standard"].iter().filter(|k| t.iter().any(|x| x == **k)).collect::<Vec<_>>())); }
    info
}
/// The bundled OpenAI reference, so adding an OpenAI key never contacts a second provider.
pub fn reference() -> &'static serde_json::Map<String, V> {
    static R: std::sync::OnceLock<serde_json::Map<String, V>> = std::sync::OnceLock::new();
    R.get_or_init(|| serde_json::from_str::<V>(include_str!("assets/model_reference.json")).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default())
}
/// The published prices, exactly as catalog.rates returns them.
pub fn rates() -> Vec<(String, [f64; 4])> { crate::provider::published_rates() }
/// dict.get on a value that must be a dict when present (AttributeError otherwise, which skips the entry).
fn dget<'a>(v: &'a V, k: &str) -> std::result::Result<&'a V, ()> { match v { V::Object(o) => Ok(o.get(k).unwrap_or(&V::Null)), _ => Err(()) } }
/// catalog.normalize. None also covers the entries Python skips by TypeError or AttributeError.
pub fn normalize(provider: &str, entry: &V, api_override: Option<&str>) -> Option<(String, serde_json::Map<String, V>)> {
    let mut mid = dget(entry, "id").ok()?.as_str()?.to_string();
    if provider == "Gemini" && mid.starts_with("models/") { mid = mid[7..].to_string() }
    if !model_ok(&mid) { return None }
    let mut api = api_override.filter(|a| !a.is_empty()).map(str::to_string).unwrap_or_else(|| match provider {
        "Anthropic" => "messages", "OpenAI" => "responses", _ => "chat-completions" }.to_string());
    if provider == "Zen" {
        if entry["type"] != "chat" { return None }
        api = entry["recommended_api"].as_str().filter(|a| ROUTES.contains(a))?.to_string();
        let caps = match entry.get("capabilities") { None => &V::Null, Some(c) => { if !c.is_object() { return None } c } };
        let tools = match caps.get("tools") { None => &V::Null, Some(t) => { if !t.is_object() { return None } t } };
        if tools["supported"] == V::Bool(false) { return None }
    }
    let mut item = serde_json::Map::new();
    item.insert("api".into(), json!(api));
    let reported = model_config(entry);
    if provider == "OpenAI" && !reported.contains_key("efforts") {
        if let Some(fb) = reference().get(&mid).filter(|f| truthy(f)) {
            if let Some(o) = fb.as_object() { for (k, v) in o { item.insert(k.clone(), v.clone()); } }
            item.insert("reference".into(), json!(true));
        }
    }
    for (k, v) in reported { item.insert(k, v); }
    if provider == "Gemini" {
        item.entry("window").or_insert(json!(1048576));
        item.entry("output").or_insert(json!(65536));
        if !item.contains_key("efforts") && (!mid.to_lowercase().contains("flash-lite") || item.get("reasoning") == Some(&V::Bool(true))) {
            item.insert("efforts".into(), json!(["none", "low", "medium", "high"]));
        }
    }
    if non_chat(&mid) && provider != "Anthropic" && provider != "Zen" { item.insert("other".into(), json!(true)); }
    let caps: Vec<u64> = ["window", "input"].iter().filter_map(|k| item.get(*k).and_then(V::as_u64).filter(|n| *n >= 1024)).collect();
    if let Some(m) = caps.iter().min() { item.insert("context".into(), json!(m)); }
    let title = py_or(&[dget(entry, "display_name").ok()?, &entry["name"]]);
    if let Some(t) = title.as_str() { if printable(t) && clen(t) <= 100 && t != mid { item.insert("name".into(), json!(t)); } }
    if provider == "Zen" {
        let cost = py_or(&[&entry["cost"], &json!({})]).clone();
        let price = py_or(&[dget(&cost, "text").ok()?, &json!({})]).clone();
        let zero = |k: &str| -> Option<bool> { let p = py_or(&[dget(&price, k).ok()?, &json!({})]).clone(); let v = dget(&p, "price").ok()?.clone(); Some(v == json!(0) || v.as_f64() == Some(0.0) || v == V::Bool(false)) };
        if zero("input")? && zero("output")? { item.insert("free".into(), json!(true)); }
    }
    Some((mid, item))
}
fn sorted(models: serde_json::Map<String, V>) -> serde_json::Map<String, V> {
    let mut v: Vec<(String, V)> = models.into_iter().collect();
    v.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    v.into_iter().collect()
}
/// urllib.parse.quote(t, safe)
pub fn quote(t: &str, safe: &str) -> String {
    t.bytes().map(|b| if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) || safe.as_bytes().contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
/// urllib.parse.urlencode of (key, value) pairs.
pub fn urlencode(pairs: &[(&str, &str)]) -> String {
    let plus = |t: &str| quote(t, " ").replace(' ', "+");
    pairs.iter().map(|(k, v)| format!("{}={}", plus(k), plus(v))).collect::<Vec<_>>().join("&")
}
/// catalog.fetch: one page of GET <base>/models.
pub fn fetch(net: &Net, base: &str, headers: &[(&str, &str)], query: &str) -> std::result::Result<V, String> {
    let d = connection(base)?;
    let fail = |name: String| format!("Model list unavailable. Check the provider connection. {name}");
    let r = net.send("GET", &d, &format!("{}/models{query}", d.path), headers, b"", Duration::from_secs(15), MIB4 + 1, 0, &Stop::new()).map_err(|e| fail(py_name(&e)))?;
    if r.status == 401 || r.status == 403 { return Err("Key rejected or missing model-list permission. Check the key and workspace.".into()) }
    if r.status == 404 { return Err("No model list at this address (HTTP 404). Check the base URL. If it is right, the service lists no models here: enter a model ID and choose Use model.".into()) }
    if r.status != 200 { return Err(format!("Model list returned HTTP {}. Check the provider and base URL.", r.status)) }
    if r.body.len() as u64 > MIB4 { return Err("Model list exceeds 4 MiB.".into()) }
    let data: V = serde_json::from_slice(&r.body).map_err(|e| fail(json_name(&e).into()))?;
    if !data["data"].is_array() { return Err("Expected a models response with a data list.".into()) }
    Ok(data)
}
/// What discover is asked for: Connections.params.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Params { pub name: String, pub key: String, pub base: String, pub profile: String, pub region: String, pub format: String, pub auth: String }
/// catalog.discover: the provider's chat models, sorted by ID without regard to case.
pub fn discover(net: &Net, p: &Params) -> std::result::Result<serde_json::Map<String, V>, String> {
    if p.name == "Bedrock" {
        return if p.auth == "api_key" { bedrock_models_api_key(net, &p.key, &p.region) } else { bedrock_models(net, &p.profile, &p.region) };
    }
    let provider = p.name.as_str();
    let saved = provider == "Saved" || provider.starts_with("Saved:");
    let base = if !saved && provider != "Custom" { base_for(provider).ok_or_else(|| format!("'{provider}'"))?.to_string() } else { p.base.clone() };
    let base = base_url(&base)?;
    if !p.key.is_empty() || (!saved && provider != "Custom" && provider != "Zen") { validate_key(&p.key)? }
    let fmt = if saved { Some(if p.format.is_empty() { "chat-completions".to_string() } else { p.format.clone() }) } else { None };
    if fmt.as_ref().is_some_and(|f| !ROUTES.contains(&f.as_str())) { return Err("Unsupported API format.".into()) }
    let messages = provider == "Anthropic" || fmt.as_deref() == Some("messages");
    let bearer = format!("Bearer {}", p.key);
    let mut headers: Vec<(&str, &str)> = vec![("Accept", "application/json")];
    if messages {
        headers.push(("anthropic-version", "2023-06-01"));
        if !p.key.is_empty() { headers.push(("x-api-key", &p.key)) }
    } else if !p.key.is_empty() { headers.push(("Authorization", &bearer)) }
    let mut models = serde_json::Map::new();
    let mut query = if messages { "?limit=100".to_string() } else { String::new() };
    for _ in 0..20 {
        let data = fetch(net, &base, &headers, &query)?;
        for entry in arr(&data["data"]) {
            if let Some((mid, item)) = normalize(provider, entry, fmt.as_deref()) { models.insert(mid, V::Object(item)); }
            if models.len() >= 4000 { break }
        }
        if models.len() >= 4000 || !messages || !truthy(&data["has_more"]) { break }
        let cursor = data["last_id"].as_str().filter(|c| model_ok(c)).ok_or("Invalid model list cursor.")?;
        query = format!("?limit=100&{}", urlencode(&[("after_id", cursor)]));
    }
    if models.is_empty() { return Err("No compatible models returned. You can enter a model ID manually.".into()) }
    Ok(sorted(models))
}

// ---- Bedrock: foundation models and inference profiles ----
/// _foundation: by model ID, whether it reads and writes text and whether its own ID is called on demand.
pub fn foundation(rows: &V) -> serde_json::Map<String, V> {
    let mut found = serde_json::Map::new();
    for row in arr(rows) {
        let Some(mid) = row.get("modelId").and_then(V::as_str).filter(|m| model_ok(m)) else { continue };
        let has = |f: &str, v: &str| row[f].as_array().is_some_and(|a| a.iter().any(|x| x == v));
        let life = &row["modelLifecycle"];
        found.insert(mid.into(), json!({"chat": has("inputModalities", "TEXT") && has("outputModalities", "TEXT"),
            "direct": has("inferenceTypesSupported", "ON_DEMAND") && life.is_object() && life["status"] == "ACTIVE"}));
    }
    found
}
fn other(mid: &str, listed: Option<&V>) -> bool { non_chat(mid) || bedrock_other(mid) || listed.is_some_and(|l| l["chat"] == V::Bool(false)) }
pub fn bedrock_catalog(rows: &[V], found: &serde_json::Map<String, V>) -> std::result::Result<serde_json::Map<String, V>, String> {
    let mut models = serde_json::Map::new();
    for row in rows {
        if models.len() >= 4000 { break }
        let Some(mid) = row.get("inferenceProfileId").and_then(V::as_str) else { continue };
        if row["status"] == "ACTIVE" && model_ok(mid) {
            let rest = mid.split_once('.').map_or("", |x| x.1);
            models.insert(mid.into(), json!({"api": "converse", "other": other(mid, found.get(rest))}));
        }
    }
    for (mid, listed) in found {
        if listed["direct"] == V::Bool(true) && !models.contains_key(mid) && models.len() < 4000 { models.insert(mid.clone(), json!({"api": "converse", "other": other(mid, Some(listed))})); }
    }
    if models.is_empty() { return Err("No active Bedrock models or inference profiles returned. You can enter a model ID manually.".into()) }
    Ok(sorted(models))
}
fn bedrock_dest(region: &str) -> Dest { Dest { https: true, host: format!("bedrock.{region}.amazonaws.com"), port: 443, path: String::new() } }
/// One page of the Bedrock control plane, with a key (Bearer) or signed with the profile's credentials.
fn bedrock_page(net: &Net, auth: &Auth, region: &str, path: &str, query: &[(&str, &str)], field: &str) -> std::result::Result<V, (String, String)> {
    if !region_ok(region) { return Err(("Choose a valid AWS region, such as us-east-1.".into(), String::new())) }
    let d = bedrock_dest(region);
    let q = crate::aws::canonical_query(query);
    let full = if q.is_empty() { path.to_string() } else { format!("{path}?{q}") };
    let mut hs: Vec<(String, String)> = vec![("Accept".into(), "application/json".into())];
    match auth {
        Auth::Key(k) => hs.push(("Authorization".into(), format!("Bearer {k}"))),
        Auth::Signed(c) => hs.extend(crate::aws::sign(c, "GET", &d.host, path, &q, b"", region, "bedrock", unix())),
    }
    let h: Vec<(&str, &str)> = hs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let r = net.send("GET", &d, &full, &h, b"", Duration::from_secs(15), MIB4 + 1, 8192, &Stop::new()).map_err(|e| (String::new(), match e.kind() { io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "ReadTimeoutError".into(), _ => if matches!(auth, Auth::Key(_)) { py_name(&e) } else { "EndpointConnectionError".into() } }))?;
    if r.status != 200 {
        if let Auth::Signed(_) = auth { return Err((String::new(), crate::aws::error_name(&r))) }
        if r.status == 401 || r.status == 403 { return Err(("Bedrock API key rejected or missing model-list permission. Check the key and region.".into(), String::new())) }
        return Err((format!("Bedrock model list returned HTTP {}. Check the region and API key.", r.status), String::new()));
    }
    if r.body.len() as u64 > MIB4 { return Err(("Model list exceeds 4 MiB.".into(), String::new())) }
    let data: V = serde_json::from_slice(&r.body).map_err(|e| (String::new(), json_name(&e).to_string()))?;
    if !data[field].is_array() { return Err(("Expected a Bedrock model-list response.".into(), String::new())) }
    Ok(data)
}
enum Auth { Key(String), Signed(crate::aws::Creds) }
/// Model lists over the API key: what is wrong, worded for the key, or the exception's name.
fn listing(net: &Net, auth: &Auth, region: &str, cap: Option<usize>) -> std::result::Result<serde_json::Map<String, V>, (String, String)> {
    let found = bedrock_page(net, auth, region, "/foundation-models", &[], "modelSummaries").map(|d| foundation(&d["modelSummaries"])).unwrap_or_default();
    let mut rows: Vec<V> = vec![];
    let mut next = String::new();
    let mut pages = 0;
    let got: std::result::Result<(), (String, String)> = (|| {
        loop {
            let mut q = vec![("typeEquals", "SYSTEM_DEFINED")];
            if !next.is_empty() { q.push(("nextToken", next.as_str())) }
            let data = bedrock_page(net, auth, region, "/inference-profiles", &q, "inferenceProfileSummaries")?;
            rows.extend(arr(&data["inferenceProfileSummaries"]).iter().cloned());
            let tok = py_or(&[&data["nextToken"], &json!("")]).clone();
            pages += 1;
            let more = tok.as_str().filter(|t| !t.is_empty() && *t != next).map(str::to_string);
            match (more, cap) {
                (Some(t), Some(c)) if rows.len() < 4000 && pages < c => next = t,
                (Some(t), None) => next = t,
                _ => return Ok(()),
            }
        }
    })();
    if let Err(e) = got {
        if !rows.is_empty() || !found.values().any(|m| m["direct"] == V::Bool(true)) { return Err(e) }
    }
    bedrock_catalog(&rows, &found).map_err(|m| (m, String::new()))
}
pub fn bedrock_models_api_key(net: &Net, key: &str, region: &str) -> std::result::Result<serde_json::Map<String, V>, String> {
    validate_key(key)?;
    if !region_ok(region) { return Err("Choose a valid AWS region for Bedrock API key access, such as us-east-1.".into()) }
    listing(net, &Auth::Key(key.into()), region, Some(20)).map_err(|(m, name)| if m.is_empty() { format!("Could not list Bedrock models. Check the network and region. {name}") } else { m })
}
/// bedrock_models: boto3 in Python. Here the profile's credentials come from the AWS CLI's own files or the Windows AWS CLI.
pub fn bedrock_models(net: &Net, profile: &str, region: &str) -> std::result::Result<serde_json::Map<String, V>, String> {
    let fail = |name: &str| format!("Could not list Bedrock models. Check the selected AWS login and permissions. {name}");
    let creds = crate::aws::credentials(profile).map_err(|n| fail(&n))?;
    let region = if region.is_empty() { crate::aws::region(profile) } else { region.to_string() };
    if !region_ok(&region) { return Err("Choose a valid AWS region.".into()) }
    listing(net, &Auth::Signed(creds), &region, None).map_err(|(m, name)| if m.is_empty() { fail(&name) } else { m })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Request, Response, Transport};
    use std::collections::HashMap;
    use std::fs;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    const KEY: &str = "matrix-key";
    const REGION: &str = "us-east-1";
    const MANTLE: &str = "https://bedrock-mantle.us-east-1.api.aws/v1";
    const RUNTIME: &str = "bedrock-runtime.us-east-1.amazonaws.com";
    #[derive(Clone)]
    struct Call { host: String, path: String, headers: Vec<(String, String)> }
    struct Fake { calls: Arc<Mutex<Vec<Call>>>, route: Box<dyn Fn(&Request) -> (u16, Vec<u8>) + Send + Sync> }
    impl Fake {
        fn new(route: impl Fn(&Request) -> (u16, Vec<u8>) + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Fake { calls: Arc::new(Mutex::new(vec![])), route: Box::new(route) })
        }
        fn calls(&self) -> Vec<Call> { self.calls.lock().unwrap().clone() }
    }
    impl Transport for Fake {
        fn post(&self, r: &Request, _: &Stop) -> std::io::Result<Response> {
            self.calls.lock().unwrap().push(Call { host: r.host.into(), path: r.path.into(),
                headers: r.headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() });
            let (status, body) = (self.route)(r);
            Ok(Response { status, headers: vec![("Content-Type".into(), "application/json".into())],
                body: Box::new(Cursor::new(body)), hook: None })
        }
    }
    fn net(fake: &Arc<Fake>) -> Net { Net { transport: fake.clone(), pin: None } }
    fn reply(value: V) -> Vec<u8> { serde_json::to_vec(&value).unwrap() }
    fn fm(mid: &str, reads: &[&str], writes: &[&str], types: &[&str], life: &str) -> V {
        json!({"modelId": mid, "modelName": mid, "providerName": mid.split('.').next().unwrap(),
            "inputModalities": reads, "outputModalities": writes, "inferenceTypesSupported": types,
            "modelLifecycle": {"status": life}})
    }
    fn profile(mid: &str, status: &str) -> V {
        json!({"inferenceProfileId": mid, "inferenceProfileName": mid, "status": status,
            "type": "SYSTEM_DEFINED", "models": [{"modelArn": format!("arn:aws:bedrock:{REGION}::foundation-model/{}", mid.split_once('.').map_or("", |x| x.1))}]})
    }
    fn foundation() -> V { json!({"modelSummaries": [
        fm("qwen.qwen3-32b-v1:0", &["TEXT"], &["TEXT"], &["ON_DEMAND"], "ACTIVE"),
        fm("nvidia.nemotron-super-3-120b", &["TEXT"], &["TEXT"], &["ON_DEMAND"], "ACTIVE"),
        fm("moonshotai.kimi-k2.5", &["TEXT", "IMAGE"], &["TEXT"], &["ON_DEMAND"], "ACTIVE"),
        fm("amazon.titan-embed-text-v2:0", &["TEXT"], &["EMBEDDING"], &["ON_DEMAND"], "ACTIVE"),
        fm("stability.sd3-5-large-v1:0", &["TEXT"], &["IMAGE"], &["ON_DEMAND"], "ACTIVE"),
        fm("cohere.rerank-v3-5:0", &["TEXT"], &["TEXT"], &["ON_DEMAND"], "ACTIVE"),
        fm("anthropic.claude-mythos-5-2", &["TEXT"], &["TEXT"], &["INFERENCE_PROFILE"], "ACTIVE"),
        fm("amazon.ergo-1.0", &["TEXT"], &["TEXT"], &["INFERENCE_PROFILE"], "ACTIVE"),
        fm("twelvelabs.pegasus-1-2-v1:0", &["TEXT", "VIDEO"], &["TEXT"], &["INFERENCE_PROFILE"], "ACTIVE"),
        fm("moonshot.kimi-k2-thinking", &["TEXT"], &["TEXT"], &["ON_DEMAND"], "LEGACY"),
        fm("meta.llama3-70b-instruct-v1:0:8k", &["TEXT"], &["TEXT"], &["PROVISIONED"], "ACTIVE"),
        json!({"modelId": 7}), json!("not a row")
    ]}) }
    fn profiles() -> V { json!({"inferenceProfileSummaries": [
        profile("us.amazon.ergo-1.0", "ACTIVE"), profile("global.amazon.ergo-1.0", "ACTIVE"),
        profile("us.moonshotai.kimi-k3.1", "ACTIVE"), profile("us.anthropic.claude-mythos-5-2", "ACTIVE"),
        profile("us.twelvelabs.pegasus-1-2-v1:0", "ACTIVE"), profile("us.stability.stable-fast-upscale-v1:0", "ACTIVE"),
        profile("us.anthropic.claude-sonnet-5-5", "INACTIVE")
    ]}) }
    const CHAT: [&str; 7] = ["us.amazon.ergo-1.0", "global.amazon.ergo-1.0", "us.moonshotai.kimi-k3.1",
        "us.anthropic.claude-mythos-5-2", "qwen.qwen3-32b-v1:0", "nvidia.nemotron-super-3-120b", "moonshotai.kimi-k2.5"];
    const OTHER: [&str; 5] = ["us.twelvelabs.pegasus-1-2-v1:0", "us.stability.stable-fast-upscale-v1:0",
        "amazon.titan-embed-text-v2:0", "stability.sd3-5-large-v1:0", "cohere.rerank-v3-5:0"];
    const DIRECT: [&str; 6] = ["qwen.qwen3-32b-v1:0", "nvidia.nemotron-super-3-120b", "moonshotai.kimi-k2.5",
        "amazon.titan-embed-text-v2:0", "stability.sd3-5-large-v1:0", "cohere.rerank-v3-5:0"];
    fn sorted_keys(models: &serde_json::Map<String, V>) -> Vec<String> { let mut v: Vec<String> = models.keys().cloned().collect(); v.sort(); v }
    fn sorted(mut v: Vec<&str>) -> Vec<String> { v.sort(); v.into_iter().map(String::from).collect() }
    fn bedrock_lists(foundation_reply: (u16, V), profiles_reply: (u16, V)) -> Arc<Mutex<HashMap<String, (u16, V)>>> {
        let mut lists = HashMap::new();
        lists.insert("/foundation-models".to_string(), foundation_reply);
        lists.insert("/inference-profiles".to_string(), profiles_reply);
        Arc::new(Mutex::new(lists))
    }
    fn fake_lists(lists: Arc<Mutex<HashMap<String, (u16, V)>>>) -> Arc<Fake> {
        Fake::new(move |r| {
            let path = r.path.split('?').next().unwrap_or("");
            let (status, body) = lists.lock().unwrap().get(path).cloned().unwrap_or((404, json!({"message": "not found"})));
            (status, reply(body))
        })
    }
    fn signed_discover(net: &Net) -> Result<serde_json::Map<String, V>, String> {
        let creds = crate::aws::Creds { key: "TESTKEY".into(), secret: "TESTSECRET".into(), token: String::new(), expires: None };
        listing(net, &Auth::Signed(creds), REGION, None).map_err(|(m, name)| if m.is_empty() {
            format!("Could not list Bedrock models. Check the selected AWS login and permissions. {name}")
        } else { m })
    }
    fn discover_both(auth: &str, lists: Arc<Mutex<HashMap<String, (u16, V)>>>) -> (Result<serde_json::Map<String, V>, String>, Arc<Fake>) {
        let fake = fake_lists(lists);
        let result = if auth == "api_key" { bedrock_models_api_key(&net(&fake), KEY, REGION) } else { signed_discover(&net(&fake)) };
        (result, fake)
    }

    #[test]
    fn test_model_config() {
        let (_, a) = normalize("Anthropic", &json!({"id": "claude-test", "max_input_tokens": 200000, "max_tokens": 16384,
            "capabilities": {"effort": {"supported": true, "high": {"supported": true}, "max": {"supported": false}},
                              "image_input": {"supported": true}}}), None).unwrap();
        assert_eq!(a["efforts"], json!(["high"]));
        assert_eq!((a["context"].as_u64(), a["output"].as_u64(), a["images"].as_bool()), (Some(200000), Some(16384), Some(true)));
        let (_, b) = normalize("Zen", &json!({"id": "example", "type": "chat", "recommended_api": "responses",
            "capabilities": {"reasoning": {"supported": true, "effort": ["none", "minimal", "high"]}},
            "limit": {"input": 140000, "context": 200000, "output": 8192}}), None).unwrap();
        assert_eq!(crate::provider::efforts("Zen", &V::Object(b.clone())), vec!["default", "none", "minimal", "high"]);
        assert_eq!((b["window"].as_u64(), b["context"].as_u64(), b["output"].as_u64()), (Some(200000), Some(140000), Some(8192)));
        let (_, reference) = normalize("OpenAI", &json!({"id": "gpt-5.4"}), None).unwrap();
        assert_eq!(reference["reference"], json!(true));
        assert!(reference["efforts"].as_array().unwrap().iter().any(|e| e == "xhigh"));
        let (_, direct) = normalize("OpenAI", &json!({"id": "gpt-5.4", "efforts": ["low"]}), None).unwrap();
        assert_eq!(direct["efforts"], json!(["low"]));
        assert!(direct.get("reference").is_none());
        assert!(normalize("Custom", &json!({"id": "gpt-5.4"}), None).unwrap().1.get("efforts").is_none());
    }

    #[test]
    fn test_formats() {
        let fake = Fake::new(|r| {
            if r.path.contains("after_id=a") { (200, reply(json!({"data": [{"id": "b"}]}))) }
            else { (200, reply(json!({"data": [{"id": "a"}], "has_more": true, "last_id": "a"}))) }
        });
        let models = discover(&net(&fake), &Params { name: "Anthropic".into(), key: "fake-key".into(), ..Default::default() }).unwrap();
        assert_eq!(models.keys().cloned().collect::<Vec<_>>(), ["a", "b"]);
        let calls = fake.calls();
        assert!(calls.iter().all(|c| c.host == "api.anthropic.com"));
        assert!(calls[0].headers.iter().any(|(k, v)| k == "x-api-key" && v == "fake-key"));
        assert!(calls[1].path.contains("after_id=a"));

        let fake = Fake::new(|_| (200, reply(json!({"data": [{"id": "one"}]}))));
        let one = discover(&net(&fake), &Params { name: "OpenAI".into(), key: "fake-key".into(), ..Default::default() }).unwrap();
        assert_eq!(one["one"]["api"], "responses");
        assert!(fake.calls()[0].headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer fake-key"));

        let formats = ["chat-completions", "messages", "responses"];
        let fake = Fake::new(move |_| {
            let mut data: Vec<V> = formats.iter().map(|f| json!({"id": f, "type": "chat", "recommended_api": f})).collect();
            data.push(json!({"id": "unsupported", "type": "chat", "recommended_api": "unsupported"}));
            (200, reply(json!({"data": data})))
        });
        let models = discover(&net(&fake), &Params { name: "Zen".into(), key: "fake-key".into(), ..Default::default() }).unwrap();
        assert_eq!(sorted_keys(&models), formats);
        let cfg = json!({"catalog": {"Zen": models}});
        for mid in models.keys() {
            assert_eq!(crate::provider::route(&cfg, "Zen", mid).as_deref(), Some(mid.as_str()));
        }
    }

    #[test]
    fn test_bedrock_discovery_lists_profiles_and_models_called_by_their_own_id() {
        for auth in ["api_key", "profile"] {
            let lists = bedrock_lists((200, foundation()), (200, profiles()));
            let (found, fake) = discover_both(auth, lists);
            let found = found.unwrap();
            let chat: Vec<String> = found.iter().filter(|(_, i)| i["other"] == json!(false)).map(|(m, _)| m.clone()).collect();
            let other: Vec<String> = found.iter().filter(|(_, i)| i["other"] == json!(true)).map(|(m, _)| m.clone()).collect();
            let mut chat_sorted = chat.clone(); chat_sorted.sort();
            let mut other_sorted = other.clone(); other_sorted.sort();
            assert_eq!(chat_sorted, sorted(CHAT.to_vec()), "{auth}");
            assert_eq!(other_sorted, sorted(OTHER.to_vec()), "{auth}");
            let mut lower: Vec<String> = found.keys().cloned().collect();
            lower.sort_by_key(|k| k.to_lowercase());
            assert_eq!(found.keys().cloned().collect::<Vec<_>>(), lower);
            assert!(found.values().all(|i| i["api"] == "converse"));
            let mut paths: Vec<String> = fake.calls().iter().map(|c| c.path.split('?').next().unwrap().to_string()).collect();
            paths.sort();
            assert_eq!(paths, ["/foundation-models", "/inference-profiles"]);
            if auth == "api_key" {
                assert!(fake.calls().iter().all(|c| c.headers.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {KEY}"))));
                assert!(fake.calls().iter().all(|c| c.host == format!("bedrock.{REGION}.amazonaws.com")));
            }
            let cfg = json!({"catalog": {"Bedrock": found}, "bedrock_auth": "api_key", "region": REGION});
            let contexts: Vec<Option<u64>> = ["qwen.qwen3-32b-v1:0", "us.amazon.ergo-1.0", "nvidia.nemotron-super-3-120b"].iter()
                .map(|m| crate::provider::metadata(&cfg, "Bedrock", m).get("context").and_then(V::as_u64)).collect();
            assert_eq!(contexts, [Some(32000), Some(1000000), Some(256000)]);
            let offered: std::collections::HashSet<String> = crate::provider::options(&cfg, false).into_iter()
                .filter(|(_, (p, _))| p == "Bedrock").map(|(_, (_, m))| m).collect();
            assert_eq!(offered, CHAT.iter().map(|s| s.to_string()).collect());
        }
    }

    #[test]
    fn test_bedrock_discovery_survives_one_refused_list() {
        let refused = (403, json!({"message": "not authorized to perform this action"}));
        for auth in ["api_key", "profile"] {
            let (found, _) = discover_both(auth, bedrock_lists(refused.clone(), (200, profiles())));
            let found = found.unwrap();
            let mut ids = sorted_keys(&found);
            let mut expected: Vec<String> = profiles()["inferenceProfileSummaries"].as_array().unwrap().iter()
                .filter(|p| p["status"] == "ACTIVE").map(|p| p["inferenceProfileId"].as_str().unwrap().to_string()).collect();
            ids.sort(); expected.sort();
            assert_eq!(ids, expected, "{auth}");
            assert_eq!(found.iter().filter(|(_, i)| i["other"] == json!(true)).map(|(m, _)| m.clone()).collect::<Vec<_>>(),
                ["us.stability.stable-fast-upscale-v1:0", "us.twelvelabs.pegasus-1-2-v1:0"]);

            let (found, _) = discover_both(auth, bedrock_lists((200, foundation()), refused.clone()));
            let found = found.unwrap();
            assert_eq!(sorted_keys(&found), sorted(CHAT.iter().chain(OTHER.iter()).copied().filter(|m| DIRECT.contains(m)).collect()));

            let (failed, _) = discover_both(auth, bedrock_lists(refused.clone(), refused.clone()));
            let err = failed.unwrap_err();
            assert!(!err.contains(KEY), "{err}");
            let (failed, _) = discover_both(auth, bedrock_lists((200, json!({"modelSummaries": []})), (200, json!({"inferenceProfileSummaries": []}))));
            assert!(failed.unwrap_err().contains("enter a model ID manually"));
        }
    }

    #[test]
    fn test_mantle_discovery_keeps_its_own_ids() {
        let ids = ["qwen.qwen3-32b", "qwen.qwen3-coder-next", "moonshotai.kimi-k2-thinking", "nvidia.nemotron-nano-9b-v2", "vendor.unknown-model"];
        let fake = Fake::new(move |_| (200, reply(json!({"object": "list", "data": ids.iter().map(|m| json!({"id": m, "object": "model"})).collect::<Vec<_>>()}))));
        let found = discover(&net(&fake), &Params { name: "Custom".into(), key: KEY.into(), base: MANTLE.into(), ..Default::default() }).unwrap();
        assert_eq!(sorted_keys(&found), sorted(ids.to_vec()));
        assert!(fake.calls().iter().all(|c| c.host == "bedrock-mantle.us-east-1.api.aws"));
        assert!(found.values().all(|v| v == &json!({"api": "chat-completions"})));
        let cfg = json!({"CustomBase": MANTLE, "catalog": {"Custom": found}});
        let contexts: Vec<Option<u64>> = ids.iter().map(|m| crate::provider::metadata(&cfg, "Custom", m).get("context").and_then(V::as_u64)).collect();
        assert_eq!(contexts, [Some(32000), Some(256000), Some(256000), Some(128000), None]);
        let keys: crate::provider::Keys = Arc::new(|_, _| KEY.into());
        let backend = crate::provider::Backend::new("Custom", Stop::new(), &cfg, Some("qwen.qwen3-32b"), keys).unwrap();
        assert_eq!(backend.public["max_output"], 8000);
        assert_eq!(crate::provider::context_limit(&cfg, "Custom", "qwen.qwen3-32b", None, None), 24000);
        match &backend.active { crate::provider::Active::Alt(a) => assert_eq!(a.summary_max, Some(8000)), _ => panic!("alternate") }
        assert!(cfg["catalog"]["Custom"]["qwen.qwen3-32b"].get("context").is_none());
    }

    #[test]
    fn test_the_runtime_compatible_address_lists_nothing_and_says_what_to_do() {
        let base = format!("https://{RUNTIME}/openai/v1");
        let fake = Fake::new(|_| (404, reply(json!({"message": "not found"}))));
        let err = discover(&net(&fake), &Params { name: "Saved:Runtime".into(), key: KEY.into(), base: base.clone(), format: "responses".into(), ..Default::default() }).unwrap_err();
        assert!(err.contains("enter a model ID"), "{err}");
        let calls = fake.calls();
        assert_eq!((calls[0].host.as_str(), calls[0].path.as_str()), (RUNTIME, "/openai/v1/models"));
        assert!(!err.contains(KEY));
        let cfg = json!({"saved_connections": {"Runtime": {"base_url": base, "format": "responses", "model": "us.amazon.ergo-1.0"}}});
        let known: Vec<V> = ["us.", "global."].iter().map(|geo| crate::provider::metadata(&cfg, "Saved:Runtime", &format!("{geo}amazon.ergo-1.0"))).collect();
        let facts: Vec<(Option<u64>, Option<u64>, Vec<String>)> = known.iter().map(|k| (k["context"].as_u64(), k["output"].as_u64(),
            k["efforts"].as_array().unwrap().iter().map(|e| e.as_str().unwrap().to_string()).collect())).collect();
        assert_eq!(facts, vec![(Some(1000000), Some(131072), vec!["low".into(), "medium".into(), "high".into(), "xhigh".into(), "max".into()]); 2]);
        assert_eq!(crate::provider::efforts("Saved:Runtime", &known[0]), vec!["default", "low", "medium", "high", "xhigh", "max"]);
        let keyed = json!({"bedrock_auth": "api_key", "region": REGION});
        assert_eq!(crate::provider::efforts("Bedrock", &crate::provider::metadata(&keyed, "Bedrock", "us.amazon.ergo-1.0")), vec!["default"]);
    }

    #[test]
    fn test_published_prices_are_counted_and_none_is_guessed() {
        let expected = {
            let mut v = vec![];
            for (mid, geos) in [("amazon.ergo-1.0", vec!["global", "us"]), ("moonshotai.kimi-k3", vec!["global", "in", "us"]),
                                ("moonshotai.kimi-k3.1", vec!["global", "in", "us"])] {
                for geo in geos { v.push(format!("{geo}.{mid}")); }
            }
            v.sort(); v
        };
        assert_eq!(rates().into_iter().map(|(k, _)| k).collect::<Vec<_>>(), expected);
        assert_eq!(rates().into_iter().find(|(k, _)| k == "global.moonshotai.kimi-k3.1").unwrap().1, [4.0, 20.0, 5.0, 0.2]);

        let root = std::env::temp_dir().join(format!("baryframe-rates-{}", crate::token_hex(9)));
        fs::create_dir_all(&root).unwrap();
        let usage = json!({"input_tokens": 1_000_000, "output_tokens": 100_000, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0});
        let mut s = crate::ledger::Session::blank(&root.join("chat.jsonl"), crate::ledger::quiet());
        s.add("usage", usage.clone(), json!({"model": "us.amazon.ergo-1.0"})).unwrap();
        assert!(!s.unknown_cost);
        assert!((s.cost - 1.43).abs() < 1e-9, "{}", s.cost);
        let mut unknown = crate::ledger::Session::blank(&root.join("other.jsonl"), crate::ledger::quiet());
        unknown.add("usage", json!({"input_tokens": 1, "output_tokens": 1}), json!({"model": "qwen.qwen3-32b-v1:0"})).unwrap();
        assert!(unknown.unknown_cost);
        let _ = fs::remove_dir_all(&root);
    }
}

