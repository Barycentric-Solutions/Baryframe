//! alternate.py: OpenAI Responses, Chat Completions (OpenCode Zen, Gemini, compatible and saved APIs), Anthropic
//! Messages on a saved address, and AWS Bedrock Converse. Host side only: it builds HTTPS requests from the
//! Anthropic-format history and never executes anything. Replies are not streamed: emit fires once.
use crate::{aws, catalog::{self, Net}, organic, prompt::*, provider::{is_gemini, overflow_text, retry_delay}, *};
use std::{path::Path, sync::{atomic::{AtomicU64, Ordering}, Mutex}, time::Duration};

pub const MAX_OUT: u64 = 8192;
pub const MAX_BODY: u64 = 32 << 20;
pub const TIMEOUT: u64 = 120;
const KINDS: [&str; 3] = ["text", "tool_use", "tool_result"];
/// Bedrock Runtime takes a request's whole reply budget off the per-minute quota while it runs.
pub const RESERVED: &str = " Bedrock holds each request's full reply budget against the per-minute token quota while it runs, so a lower Reply tokens setting in Models & keys leaves more of it.";
fn void(reason: &str) -> &'static str {
    match reason { "max_tokens" => "call cut by output limit", "malformed" => "call in malformed reply", "overflow" => "call past context window", _ => "call in incomplete reply" }
}
fn stops(sr: &str) -> &'static str {
    match sr { "max_tokens" => "max_tokens", "malformed_tool_use" | "malformed_model_output" => "malformed", "model_context_window_exceeded" => "overflow", _ => "end_turn" }
}
/// (host, path) of a built-in provider.
fn hosts(p: &str) -> Option<(&'static str, &'static str)> {
    match p { "OpenAI" => Some(("api.openai.com", "/v1/responses")), "Gemini" => Some(("generativelanguage.googleapis.com", "/v1beta/openai/chat/completions")),
              "Zen" => Some(("opencode.ai", "/inference/openai/v1/chat/completions")), _ => None }
}
fn scalar_text(x: &V) -> Option<String> {
    let t = match x { V::String(t) => t.clone(), V::Number(n) if n.is_i64() || n.is_u64() => n.to_string(), _ => return None };
    if py_strip(&t).is_empty() { None } else { Some(py_split(&t).join(" ")) }
}
/// _detail: the provider's own error type and message as one bounded line. Never a body FreeHand sent.
pub fn detail(raw: &[u8], kind: &str) -> String {
    let d: V = serde_json::from_slice(raw).ok().filter(V::is_object).unwrap_or_else(|| json!({}));
    let e = &d["error"];
    let k0 = V::from(kind);
    let (k, m) = if e.is_object() { (py_or(&[&k0, &e["type"], &e["code"]]).clone(), e["message"].clone()) }
                 else { (py_or(&[&k0, &d["__type"]]).clone(), py_or(&[&d["message"], &d["Message"], e]).clone()) };
    let found: Vec<String> = [k, m].iter().filter_map(scalar_text).collect();
    found.join(": ").chars().filter(|c| printable_char(*c)).take(300).collect()
}
fn denied(t: &str) -> bool {
    let l = t.to_lowercase();
    ["not available for this account", "not available for your account", "access to the model", "access to this model", "model access"].iter().any(|w| l.contains(w))
}

// ---- Gemini thought signatures: (chat, connection, tool-call ID) -> signature, one store for the whole process ----
static SIGS: Mutex<Vec<((String, String, String), String)>> = Mutex::new(vec![]);
const SIGS_MAX: usize = 512;
fn thought_sig(extra: &V) -> Option<String> {
    let e = extra.as_object().filter(|o| o.len() == 1)?;
    let g = e.get("google")?.as_object().filter(|o| o.len() == 1)?;
    let sig = g.get("thought_signature")?.as_str()?;
    (clen(sig) > 0 && clen(sig) <= 32768 && sig.is_ascii() && printable(sig)).then(|| sig.to_string())
}
fn remember_sig(scope: &(String, String), cid: &V, sig: &str) {
    let Some(cid) = cid.as_str().filter(|c| !c.is_empty()) else { return };
    if sig.is_empty() { return }
    let key = (scope.0.clone(), scope.1.clone(), cid.to_string());
    let mut s = SIGS.lock().unwrap();
    s.retain(|e| e.0 != key);
    s.push((key, sig.to_string()));
    while s.len() > SIGS_MAX { s.remove(0); }
}
fn recall_sig(scope: &(String, String), cid: &str) -> String {
    SIGS.lock().unwrap().iter().find(|e| e.0.0 == scope.0 && e.0.1 == scope.1 && e.0.2 == cid).map(|e| e.1.clone())
        .unwrap_or_else(|| "skip_thought_signature_validator".into())
}

fn blocks_of(m: &V) -> Vec<V> {
    match &m["content"] { V::String(c) => vec![text(c)], V::Array(a) => a.clone(), _ => vec![] }
}
fn coalesce(messages: &[V]) -> Vec<V> {
    let mut merged: Vec<V> = vec![];
    for msg in messages {
        if let Some(last) = merged.last_mut().filter(|l| l["role"] == msg["role"]) {
            if let Some(c) = last["content"].as_array_mut() { c.extend(blocks_of(msg)) }
        } else { merged.push(json!({"role": msg["role"], "content": blocks_of(msg)})) }
    }
    merged
}
fn result_text(b: &V) -> String {
    let c = &b["content"];
    let t = match c { V::String(t) => t.clone(), V::Array(a) => a.iter().filter(|x| x["type"] == "text").map(|x| s(&x["text"]).to_string()).collect::<Vec<_>>().join("\n"), _ => String::new() };
    format!("{}{}", if truthy(&b["is_error"]) { "[error] " } else { "" }, if t.is_empty() { "(no output)" } else { &t })
}
fn flat(messages: &[V]) -> Vec<V> {
    messages.iter().map(|m| {
        let t: Vec<String> = blocks_of(m).iter().map(|b| match s(&b["type"]) {
            "text" => s(&b["text"]).to_string(),
            "tool_use" => format!("[tool call] {}", dumps_ascii(&b["input"])),
            _ => format!("[tool result] {}", result_text(b)),
        }).collect();
        let joined = t.join("\n");
        json!({"role": m["role"], "content": if joined.is_empty() { "(empty)".to_string() } else { joined }})
    }).collect()
}
/// _usage: Responses and chat include cached tokens in input. Converse reports them separately.
fn usage(u: &V, i: &str, o: &str) -> Result<V> {
    let total = py_int0(&u[i])?;
    let read = total.min(0.max(py_int0(&u[format!("{i}_details")]["cached_tokens"])?));
    let cache_read = if read != 0 { read } else { py_int0(&u["cacheReadInputTokens"])? };
    Ok(json!({"input_tokens": total - read, "output_tokens": py_int0(&u[o])?, "cache_read_input_tokens": cache_read,
              "cache_creation_input_tokens": py_int0(&u["cacheWriteInputTokens"])?}))
}
/// The shell tool of the chat that has this system prompt.
fn tool(system: &str) -> V { serde_json::from_str(crate::site::tool(system)).expect("tool schema") }
fn function(system: &str) -> V {
    let t = tool(system);
    let d = if truthy(&t["description"]) { t["description"].clone() } else { json!("shell") };
    json!({"name": t["name"], "description": d, "parameters": t["input_schema"]})
}
fn key_ok(k: &str) -> bool { !k.is_empty() && k.is_ascii() && printable(k) && !k.contains(' ') }
static OBJECTS: AtomicU64 = AtomicU64::new(1);
/// pathlib's resolve() as Windows prints it: absolute, without the \\?\ prefix canonicalize adds.
pub fn resolved(path: &Path) -> String {
    let full = std::fs::canonicalize(path).ok()
        .or_else(|| path.parent().and_then(|p| std::fs::canonicalize(p).ok()).and_then(|p| path.file_name().map(|n| p.join(n))))
        .or_else(|| std::path::absolute(path).ok()).unwrap_or_else(|| path.to_path_buf());
    let t = full.to_string_lossy().into_owned();
    if let Some(rest) = t.strip_prefix(r"\\?\UNC\") { format!(r"\\{rest}") } else if let Some(rest) = t.strip_prefix(r"\\?\") { rest.to_string() } else { t }
}

type Calls = Vec<(V, V, V)>;
pub struct Alternate {
    pub provider: String, key: String, pub stop: Stop, pub base: String, pub route: String,
    pub system: String, pub effort: String, pub cache_key: String, pub cache_mode: String, pub service_tier: String,
    /// From the model's card, for Bedrock: how Converse carries an effort level, and whether the model takes cache points.
    pub effort_via: String, pub cache: bool, pub api: String,
    pub auth: String, pub profile: String, pub region: String, pub advertised_efforts: V,
    /// The turn's and the handoff's reply budgets once the app sets them; MAX_OUT until then.
    pub max_out: Option<u64>, pub summary_max: Option<u64>,
    pub net: Net, chat: String,
}
impl Alternate {
    pub fn new(provider: &str, key: &str, stop: Stop, base: Option<&str>, public: bool) -> std::result::Result<Self, String> {
        if !["OpenAI", "Gemini", "Zen", "Bedrock"].contains(&provider) { return Err("unknown provider".into()) }
        let base = base.unwrap_or("").to_string();
        if provider != "Bedrock" && base.is_empty() && !public && !key_ok(key) { return Err(format!("{provider} API key missing or malformed")) }
        Ok(Alternate {
            provider: provider.into(), key: key.into(), stop, route: if base.is_empty() { provider.into() } else { "Compatible API".into() }, base,
            system: SYSTEM.into(), effort: String::new(), cache_key: String::new(), cache_mode: "auto".into(), service_tier: String::new(),
            effort_via: String::new(), cache: false, api: if provider == "Gemini" { "zen".into() } else { provider.to_lowercase() },
            auth: "profile".into(), profile: "default".into(), region: String::new(), advertised_efforts: json!([]),
            max_out: None, summary_max: None, net: Net::default(), chat: format!("object:{}", OBJECTS.fetch_add(1, Ordering::Relaxed)),
        })
    }
    fn sig_scope(&self) -> (String, String) {
        let conn = ["fh-sig-1", &self.provider, &self.base, &self.key].join("\0");
        (self.chat.clone(), crate::guest::sha256_hex(conn.as_bytes()))
    }
    /// Derive a per-chat cache key; signatures are then shared by every client of this chat on this connection.
    pub fn bind(&mut self, path: Option<&Path>) {
        match path {
            Some(p) => {
                let r = resolved(p);
                self.cache_key = crate::guest::sha256_hex(format!("fh-cache-1:{r}").as_bytes())[..32].to_string();
                self.chat = crate::guest::sha256_hex(format!("fh-sig-1:{r}").as_bytes());
            }
            None => { self.cache_key.clear(); self.chat = format!("object:{}", OBJECTS.fetch_add(1, Ordering::Relaxed)) }
        }
    }
    fn budget(&self, tools: bool) -> u64 { if tools { self.max_out } else { self.summary_max }.unwrap_or(MAX_OUT) }
    /// Whether requests go to Bedrock Runtime, by Converse or by the compatible API on the same host.
    fn reserves(&self) -> bool {
        if self.base.is_empty() { return self.provider == "Bedrock" }
        let host = catalog::urlsplit(&self.base).ok().and_then(|u| u.host).unwrap_or_default();
        let rest = host.strip_prefix("bedrock-runtime-fips.").or_else(|| host.strip_prefix("bedrock-runtime."));
        rest.and_then(|r| r.strip_suffix(".amazonaws.com")).is_some_and(|mid| !mid.is_empty() && mid.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'))
    }
    /// Some APIs distinguish max from xhigh. Explicitly advertised levels are kept.
    pub fn effort_level(&self) -> String {
        let listed = match &self.advertised_efforts { V::Array(a) => a.iter().any(|x| x == self.effort.as_str()), V::String(t) => t.contains(&self.effort), _ => false };
        if listed { return self.effort.clone() }
        if self.effort == "max" { "xhigh".into() } else { self.effort.clone() }
    }
    fn clean(&self, msg: String) -> String { if self.key.is_empty() { msg } else { msg.replace(&self.key, "[key]") } }

    pub fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>, V, String)> {
        if !catalog::model_ok(model) { return err("model identifier rejected") }
        for m in messages {
            if !(m["role"] == "user" || m["role"] == "assistant") || blocks_of(m).iter().any(|b| !b["type"].as_str().is_some_and(|t| KINDS.contains(&t))) {
                return err("unsupported message in history");
            }
        }
        if self.stop.is_set() { return Err(Fail::Stopped) }
        let msgs = if summary { flat(messages) } else { messages.to_vec() };
        let (text, calls, used, mut reason) = match self.api.as_str() {
            "openai" => self.openai(model, &msgs, !summary)?,
            "zen" => self.zen(model, &msgs, !summary)?,
            "messages" => self.messages(model, &msgs, !summary)?,
            "bedrock" => self.bedrock(model, &msgs, !summary)?,
            other => return err(format!("'Alternate' object has no attribute '_{other}'")),
        };
        let text = organic::spoken(&text, reason == "max_tokens");
        if self.stop.is_set() { return Err(Fail::Stopped) }
        let listed = || V::Array(calls.iter().map(|(a, b, c)| json!([a, b, c])).collect());
        if summary && !calls.is_empty() {
            organic::drop(&self.route, "tool in text-only response", &listed(), false);
            return err("Unexpected tool call in text-only response");
        }
        let parts: Vec<V> = if text.is_empty() { vec![] } else { vec![crate::text(&text)] };
        let mut kept = vec![];
        if !calls.is_empty() && reason != "end_turn" {
            // Cut by a limit or flagged by the provider. No call in such a reply can be trusted to be whole.
            organic::drop(&self.route, void(&reason), &listed(), false);
            if reason == "max_tokens" { reason = "cut_call".into() }
        } else {
            for (cid, name, args) in &calls {
                let inp = if args.is_object() { args.clone() } else {
                    match args { V::String(t) if !t.is_empty() => serde_json::from_str(t).unwrap_or(V::Null), _ => V::Null }
                };
                match organic::shell(&self.route, cid, name, &inp) {
                    Ok(c) => kept.push(c),
                    // One bad call voids the reply's calls. Nothing runs and the session asks again.
                    Err(()) => { kept.clear(); reason = "malformed".into(); break }
                }
            }
        }
        if !kept.is_empty() { reason = "tool_use".into() }
        if parts.is_empty() && kept.is_empty() && reason == "end_turn" { return err(format!("{} returned an empty response", self.provider)) }
        if !text.is_empty() && !summary { emit(&text) }
        Ok((parts.into_iter().chain(kept).collect(), used, reason))
    }

    /// _post: one JSON request with retries on 429 and 5xx. Redirects are never followed.
    fn post(&mut self, body: &V, endpoint: Option<(catalog::Dest, String)>) -> Result<V> {
        let label = if self.base.is_empty() { self.provider.clone() } else { self.route.clone() };
        let payload = dumps(body);
        let mut headers: Vec<(String, String)> = vec![("Content-Type".into(), "application/json".into()), ("Accept".into(), "application/json".into())];
        if self.api == "messages" && !self.base.is_empty() {
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            if !self.key.is_empty() { headers.push(("x-api-key".into(), self.key.clone())) }
        } else if !self.key.is_empty() { headers.push(("Authorization".into(), format!("Bearer {}", self.key))) }
        let hdrs: Vec<(&str, &str)> = headers.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let timeout = Duration::from_secs(if self.service_tier == "flex" { 600 } else { TIMEOUT });
        for attempt in 0..4u32 {
            if self.stop.is_set() { return Err(Fail::Stopped) }
            let (dest, path) = if let Some((d, p)) = &endpoint { (d.clone(), p.clone()) }
            else if !self.base.is_empty() {
                let d = catalog::connection(&self.base).map_err(Fail::Error)?;
                let tail = match self.api.as_str() { "openai" => "/responses", "messages" => "/messages", _ => "/chat/completions" };
                let p = format!("{}{tail}", d.path);
                (d, p)
            } else {
                let (host, mut path) = hosts(&self.provider).ok_or_else(|| Fail::Error(format!("'{}'", self.provider)))?;
                if self.provider == "Zen" && self.api == "openai" { path = "/inference/openai/v1/responses" }
                (catalog::Dest { https: true, host: host.into(), port: 443, path: String::new() }, path.to_string())
            };
            let got = self.net.send("POST", &dest, &path, &hdrs, payload.as_bytes(), timeout, MAX_BODY + 1, 8192, &self.stop);
            let r = match got {
                Ok(r) => r,
                Err(e) => {
                    if self.stop.is_set() { return Err(Fail::Stopped) }
                    return Err(Fail::Error(self.clean(format!("{label} network failure: {}", catalog::py_name(&e)))));
                }
            };
            if self.stop.is_set() { return Err(Fail::Stopped) }
            let delay = r.header("retry-after").map(|d| py_strip(&d).to_string()).unwrap_or_default();
            let kind = r.header("x-amzn-errortype").unwrap_or_default().split(':').next().unwrap_or("").to_string();
            if [429, 500, 502, 503, 504, 529].contains(&r.status) && attempt < 3 {
                let seconds = retry_delay(Some(&delay), attempt);
                if seconds <= 60 {
                    if self.stop.wait(Duration::from_secs(seconds)) { return Err(Fail::Stopped) }
                    continue;
                }
            }
            if r.status != 200 {
                // Say what the provider said: its error type and message, bounded. A refusal is then something to act on.
                let said = detail(&r.body, &kind);
                let st = r.status;
                if (st == 400 || st == 413) && overflow_text(&said) { return Err(Fail::Overflow(self.clean(format!("{label} HTTP {st} · {said}")))) }
                if st == 403 && denied(&said) { return err(self.clean(format!("{label} does not offer this model to this account (HTTP 403) · {said}"))) }
                if st == 401 || st == 403 { return err(self.clean(format!("{label} rejected the credentials (HTTP {st}){}", if said.is_empty() { String::new() } else { format!(" · {said}") }))) }
                let held = if st == 429 && self.reserves() && !said.to_lowercase().contains("per day") { RESERVED } else { "" };
                let tail = if said.is_empty() { ". Check model access, context length and provider limits.".to_string() } else { format!(" · {said}") };
                return err(self.clean(format!("{label} HTTP {st}{tail}")) + held);
            }
            let d = if (r.body.len() as u64) <= MAX_BODY { serde_json::from_slice::<V>(&r.body).ok() } else { None };
            return match d { Some(d) if d.is_object() => Ok(d), _ => err(self.clean(format!("{label} returned an oversized or malformed body"))) };
        }
        unreachable!("every attempt returns or continues")
    }

    /// The parts a reply lists. alternate.py walks whatever stands in that place; what is not a list is logged as not the
    /// assistant's, and nothing in it is used.
    fn parts<'a>(route: &str, v: &'a V) -> &'a [V] {
        if truthy(v) && !v.is_array() { organic::drop(route, "non-assistant message", v, false) }
        arr(v)
    }
    fn messages(&mut self, model: &str, messages: &[V], tools: bool) -> Result<(String, Calls, V, String)> {
        let mut body = json!({"model": model, "messages": coalesce(messages), "max_tokens": self.budget(tools)});
        if tools {
            body["system"] = json!(self.system);
            body["tools"] = json!([tool(&self.system)]);
            if !self.effort.is_empty() { body["output_config"] = json!({"effort": self.effort_level()}) }
        }
        let d = self.post(&body, None)?;
        let route = self.route.clone();
        if !organic::assistant(&route, &d) { return err("Expected an assistant reply.") }
        organic::extras(&route, &d, &["id", "type", "role", "model", "content", "usage", "stop_reason", "stop_sequence", "container", "context_management"]);
        let sr = &d["stop_reason"];
        if !(sr.is_null() || ["end_turn", "tool_use", "max_tokens", "stop_sequence", "pause_turn", "model_context_window_exceeded"].iter().any(|x| sr == *x)) {
            return err(format!("{route} stop reason: {}", cut(&pystr(sr), 40)));
        }
        let content = Self::parts(&route, &d["content"]);
        // Calls go to call() unchecked, so a cut or malformed one is handled there as on every other route.
        let is_raw = |b: &V| b.is_object() && b["type"] == "tool_use" && b.get("role").map_or(true, |r| r == "assistant");
        let raw: Vec<&V> = content.iter().filter(|b| is_raw(b)).collect();
        let rest: Vec<V> = content.iter().filter(|b| !is_raw(b)).cloned().collect();
        let kept = organic::blocks(&route, &rest, None).unwrap_or_else(|k| k);
        for b in &raw { organic::extras(&route, b, &["type", "role", "id", "name", "input", "caller"]) }
        let text: String = kept.iter().filter(|b| b["type"] == "text").map(|b| s(&b["text"])).collect();
        let calls: Calls = raw.iter().map(|b| (b["id"].clone(), b["name"].clone(), b["input"].clone())).collect();
        let u = &d["usage"];
        let spent = json!({"input_tokens": py_int0(&u["input_tokens"])?, "output_tokens": py_int0(&u["output_tokens"])?,
                           "cache_creation_input_tokens": py_int0(&u["cache_creation_input_tokens"])?, "cache_read_input_tokens": py_int0(&u["cache_read_input_tokens"])?});
        let reason = if sr == "max_tokens" { "max_tokens" } else if sr == "model_context_window_exceeded" { "overflow" } else { "end_turn" };
        Ok((text, calls, spent, reason.into()))
    }

    fn openai(&mut self, model: &str, messages: &[V], tools: bool) -> Result<(String, Calls, V, String)> {
        let mut items = vec![];
        for m in messages {
            for b in blocks_of(m) {
                match s(&b["type"]) {
                    "text" => items.push(json!({"role": m["role"], "content": b["text"]})),
                    "tool_use" => items.push(json!({"type": "function_call", "call_id": b["id"], "name": b["name"], "arguments": dumps_ascii(&b["input"])})),
                    _ => items.push(json!({"type": "function_call_output", "call_id": b["tool_use_id"], "output": result_text(&b)})),
                }
            }
        }
        let mut body = json!({"model": model, "instructions": self.system, "input": items, "max_output_tokens": self.budget(tools), "store": false});
        if tools {
            let mut f = json!({"type": "function", "strict": false});
            for (k, v) in function(&self.system).as_object().unwrap() { f[k] = v.clone() }
            body["tools"] = json!([f]);
        }
        if tools && !self.effort.is_empty() { body["reasoning"] = json!({"effort": self.effort_level()}) }
        if self.provider == "OpenAI" && self.base.is_empty() && self.cache_mode != "off" {
            if !self.cache_key.is_empty() { body["prompt_cache_key"] = json!(self.cache_key) }
            let b = model.as_bytes();
            if self.cache_mode == "24h" && b.len() >= 5 && b[..4].eq_ignore_ascii_case(b"gpt-") && (b'5'..=b'9').contains(&b[4]) { body["prompt_cache_retention"] = json!("24h") }
        }
        if self.service_tier == "flex" || self.service_tier == "priority" { body["service_tier"] = json!(self.service_tier) }
        let d = self.post(&body, None)?;
        let route = self.route.clone();
        let cut_off = d["incomplete_details"]["reason"] == "max_output_tokens";
        if truthy(&d["error"]) || !(d["status"] == "completed" || cut_off) {
            return err(format!("OpenAI response status: {}", cut(&pystr(&d["status"]), 40)));
        }
        // Responses echoes request settings (including our own instructions and tool schema).
        organic::extras(&route, &d, &["id", "object", "created_at", "completed_at", "status", "error", "incomplete_details",
            "model", "output", "usage", "instructions", "tools", "tool_choice", "parallel_tool_calls", "max_output_tokens",
            "max_tool_calls", "reasoning", "text", "background", "billing", "metadata", "prompt", "prompt_cache_key",
            "prompt_cache_retention", "service_tier", "store", "temperature", "top_p", "top_logprobs", "truncation", "frequency_penalty", "presence_penalty",
            "safety_identifier", "user", "previous_response_id", "conversation", "context_management"]);
        let (mut text, mut calls) = (String::new(), vec![]);
        for o in Self::parts(&route, &d["output"]) {
            if !organic::assistant(&route, o) { continue }
            if o["type"] == "message" {
                organic::extras(&route, o, &["id", "type", "role", "content", "status", "phase"]);
                for c in Self::parts(&route, &o["content"]) {
                    if !organic::assistant(&route, c) { continue }
                    let kind = c.get("type").cloned().unwrap_or(json!("output_text"));
                    if !(kind == "output_text" || kind == "refusal") { organic::drop(&route, &pystr(&kind), c, false); continue }
                    let field = if kind == "refusal" { "refusal" } else { "text" };
                    if let Some(t) = c[field].as_str() { text.push_str(t) }
                    organic::extras(&route, c, &["type", "role", field, "logprobs"]);
                }
            } else if o["type"] == "function_call" {
                organic::extras(&route, o, &["id", "type", "role", "call_id", "name", "arguments", "status"]);
                calls.push((o["call_id"].clone(), o["name"].clone(), o["arguments"].clone()));
            } else if !o["type"].as_str().is_some_and(|t| organic::REASONING.contains(&t)) {
                // Whatever else the provider put in the output (its own tools, their results, compaction) is not the model's.
                organic::drop(&route, &pystr(&o["type"]), o, false);
            }
        }
        Ok((text, calls, usage(&d["usage"], "input_tokens", "output_tokens")?, if cut_off { "max_tokens" } else { "end_turn" }.into()))
    }

    fn zen(&mut self, model: &str, messages: &[V], tools: bool) -> Result<(String, Calls, V, String)> {
        let mut out = vec![json!({"role": "system", "content": self.system})];
        let gemini = is_gemini(&self.provider, &self.base);
        let scope = self.sig_scope();
        for m in messages {
            let bl = blocks_of(m);
            let text = bl.iter().filter(|b| b["type"] == "text").map(|b| s(&b["text"])).collect::<Vec<_>>().join("\n");
            if m["role"] == "assistant" {
                let mut tc = vec![];
                for b in bl.iter().filter(|b| b["type"] == "tool_use") {
                    let mut call = json!({"id": b["id"], "type": "function", "function": {"name": b["name"], "arguments": dumps_ascii(&b["input"])}});
                    if gemini { call["extra_content"] = json!({"google": {"thought_signature": recall_sig(&scope, s(&b["id"]))}}) }
                    tc.push(call);
                }
                let content = if !text.is_empty() { json!(text) } else if !tc.is_empty() { V::Null } else { json!("") };
                let mut msg = json!({"role": "assistant", "content": content});
                if !tc.is_empty() { msg["tool_calls"] = V::Array(tc) }
                out.push(msg);
            } else {
                // Tool results must directly follow the assistant turn, before any user text.
                for b in bl.iter().filter(|b| b["type"] == "tool_result") { out.push(json!({"role": "tool", "tool_call_id": b["tool_use_id"], "content": result_text(b)})) }
                if !text.is_empty() { out.push(json!({"role": "user", "content": text})) }
            }
        }
        let mut body = json!({"model": model, "messages": out, "max_tokens": self.budget(tools)});
        if tools { body["tools"] = json!([{"type": "function", "function": function(&self.system)}]) }
        if tools && !self.effort.is_empty() { body["reasoning_effort"] = json!(self.effort_level()) }
        if self.service_tier == "flex" || self.service_tier == "priority" { body["service_tier"] = json!(self.service_tier) }
        let d = self.post(&body, None)?;
        let route = self.route.clone();
        let label = if self.base.is_empty() { self.provider.clone() } else { self.route.clone() };
        let Some(ch) = d["choices"].as_array().and_then(|c| c.first()).filter(|c| c.get("message").is_some()) else { return err(format!("{label} response malformed")) };
        let msg = &ch["message"];
        let mut fin = ch["finish_reason"].clone();
        if fin == "content_filter" { return err(format!("{label}: the provider's content filter stopped this reply. Nothing ran.")) }
        // Some compatible servers leave the finish reason out of a whole reply. One with nothing in it is still refused below.
        if fin.is_null() && msg.is_object() && (truthy(&msg["content"]) || truthy(&msg["tool_calls"])) { fin = json!("stop") }
        if !(fin == "stop" || fin == "tool_calls" || fin == "length") { return err(format!("{label} finish reason: {}", cut(&pystr(&fin), 40))) }
        // Only the content and the tool calls are read. Anything else a provider attaches to the message is logged.
        if !organic::assistant(&route, msg) { return err("Expected an assistant reply.") }
        let msg_sig = thought_sig(&msg["extra_content"]);
        let mut known = vec!["role", "content", "tool_calls", "refusal", "reasoning", "reasoning_content", "reasoning_details"];
        if msg_sig.is_some() { known.push("extra_content") }
        organic::extras(&route, msg, &known);
        organic::extras(&route, ch, &["index", "message", "finish_reason", "logprobs", "native_finish_reason"]);
        organic::extras(&route, &d, &["id", "object", "created", "provider", "model", "usage", "choices", "service_tier", "system_fingerprint"]);
        let mut calls = vec![];
        for c in Self::parts(&route, &msg["tool_calls"]) {
            if !organic::assistant(&route, c) { continue }
            if c.get("type").is_some_and(|t| t != "function") { organic::drop(&route, "unexpected tool", c, false); continue }
            let f = if truthy(&c["function"]) { c["function"].clone() } else { json!({}) };
            let call_sig = thought_sig(&c["extra_content"]);
            let mut ck = vec!["id", "type", "function", "index"];
            if call_sig.is_some() { ck.push("extra_content") }
            organic::extras(&route, c, &ck);
            organic::extras(&route, &f, &["name", "arguments"]);
            if let Some(sig) = call_sig.as_ref().or(msg_sig.as_ref()) { remember_sig(&scope, &c["id"], sig) }
            calls.push((c["id"].clone(), f["name"].clone(), f["arguments"].clone()));
        }
        let t = py_or(&[&msg["content"], &msg["refusal"]]).clone();
        let text = match &t {
            V::Array(a) => organic::blocks(&route, a, None).map_err(|_| Fail::Error("Unexpected or incomplete shell call. No command ran.".into()))?
                .iter().filter(|b| b["type"] == "text").map(|b| s(&b["text"]).to_string()).collect(),
            V::String(x) => x.clone(),
            _ if !truthy(&t) => String::new(),
            other => { organic::drop(&route, "unrecognized content", other, false); String::new() }
        };
        Ok((text, calls, usage(&d["usage"], "prompt_tokens", "completion_tokens")?, if fin == "length" { "max_tokens" } else { "end_turn" }.into()))
    }

    /// What cli.forward asks of _bedrock for the AWS CLI: one user text in, the reply's text and its usage out. No tools.
    pub fn converse_text(&mut self, model: &str, text: &str) -> Result<(String, V)> {
        let (answer, _, usage, _) = self.bedrock(model, &[json!({"role": "user", "content": [{"type": "text", "text": text}]})], false)?;
        Ok((answer, usage))
    }
    fn bedrock(&mut self, model: &str, messages: &[V], tools: bool) -> Result<(String, Calls, V, String)> {
        let mut out: Vec<V> = vec![];
        for m in coalesce(messages) {
            let mut c = vec![];
            for b in blocks_of(&m) {
                match s(&b["type"]) {
                    "text" => if !py_strip(s(&b["text"])).is_empty() { c.push(json!({"text": b["text"]})) },
                    "tool_use" => c.push(json!({"toolUse": {"toolUseId": b["id"], "name": b["name"], "input": b["input"]}})),
                    _ => c.push(json!({"toolResult": {"toolUseId": b["tool_use_id"], "content": [{"text": result_text(&b)}], "status": if truthy(&b["is_error"]) { "error" } else { "success" }}})),
                }
            }
            if c.is_empty() { c.push(json!({"text": "(empty)"})) }
            out.push(json!({"role": m["role"], "content": c}));
        }
        let mut kw = json!({"messages": [], "system": [{"text": self.system}], "inferenceConfig": {"maxTokens": self.budget(tools)}});
        if tools {
            let t = tool(&self.system);
            let d = if truthy(&t["description"]) { t["description"].clone() } else { json!("shell") };
            kw["toolConfig"] = json!({"tools": [{"toolSpec": {"name": t["name"], "description": d, "inputSchema": {"json": t["input_schema"]}}}]});
            if !self.effort.is_empty() && self.effort_via == "output" { kw["outputConfig"] = json!({"effort": self.effort_level()}) }
            else if !self.effort.is_empty() && self.effort_via == "field" { kw["additionalModelRequestFields"] = json!({"reasoning_effort": self.effort_level()}) }
            if self.cache && self.cache_mode != "off" {
                // Bedrock caches nothing unless a request marks where. The newer mark writes this request's prefix;
                // the older one is where the last request wrote its own, so that one is read back.
                let point = json!({"cachePoint": {"type": "default"}});
                kw["system"].as_array_mut().unwrap().push(point.clone());
                let users: Vec<usize> = out.iter().enumerate().filter(|(_, m)| m["role"] == "user").map(|(i, _)| i).collect();
                for i in users.iter().rev().take(2) { out[*i]["content"].as_array_mut().unwrap().push(point.clone()) }
            }
        }
        kw["messages"] = V::Array(out);
        let quoted = catalog::quote(model, "");
        let path = format!("/model/{quoted}/converse");
        let d = if self.auth == "api_key" || !self.key.is_empty() {
            if !key_ok(&self.key) { return err("Bedrock API key missing or malformed") }
            if !catalog::region_ok(&self.region) { return err("Bedrock: choose a valid AWS region for API key access") }
            let dest = catalog::Dest { https: true, host: format!("bedrock-runtime.{}.amazonaws.com", self.region), port: 443, path: String::new() };
            self.post(&kw, Some((dest, path)))?
        } else { self.converse(model, &kw, &path)? };
        let sr = &d["stopReason"];
        if sr == "content_filtered" || sr == "guardrail_intervened" {
            return err(format!("Bedrock: {} stopped this reply. Nothing ran.", if sr == "guardrail_intervened" { "a guardrail" } else { "the content filter" }));
        }
        if !["end_turn", "tool_use", "max_tokens", "stop_sequence", "malformed_tool_use", "malformed_model_output", "model_context_window_exceeded"].iter().any(|x| sr == *x) {
            return err(format!("Bedrock stop reason: {}", cut(&pystr(sr), 40)));
        }
        let route = self.route.clone();
        let msg = if truthy(&d["output"]["message"]) { d["output"]["message"].clone() } else { json!({}) };
        if !organic::assistant(&route, &msg) { return err("Expected an assistant reply.") }
        organic::extras(&route, &msg, &["role", "content"]);
        organic::extras(&route, &d, &["ResponseMetadata", "stopReason", "output", "usage", "metrics", "performanceConfig", "serviceTier"]);
        let content: Vec<&V> = Self::parts(&route, &msg["content"]).iter().filter(|c| organic::assistant(&route, c)).collect();
        for c in &content {
            if c.get("text").is_some_and(|t| !t.is_string()) { organic::drop(&route, "invalid text", c, false) }
            if c.get("toolUse").is_some_and(|t| !t.is_object()) { organic::drop(&route, "invalid tool", c, false) }
        }
        let text: String = content.iter().filter_map(|c| c["text"].as_str()).collect();
        let calls: Calls = content.iter().filter(|c| c["toolUse"].is_object()).map(|c| { let t = &c["toolUse"]; (t["toolUseId"].clone(), t["name"].clone(), t["input"].clone()) }).collect();
        let mut known = vec!["text", "toolUse"];
        known.extend(organic::REASONING);
        for c in &content { organic::extras("Bedrock", c, &known) }
        Ok((text, calls, usage(&d["usage"], "inputTokens", "outputTokens")?, stops(s(sr)).into()))
    }

    /// The boto3 path: a SigV4-signed Converse call with the AWS profile's credentials, retried as botocore does.
    fn converse(&mut self, model: &str, kw: &V, path: &str) -> Result<V> {
        let region = if self.region.is_empty() { aws::region(&self.profile) } else { self.region.clone() };
        let gone = |name: &str| -> Fail {
            if ["LoginRefreshRequired", "TokenRetrievalError", "UnauthorizedSSOTokenError", "NoCredentialsError"].contains(&name) {
                Fail::Error("AWS credentials expired or missing. Choose Models & keys → Sign in to AWS.".into())
            } else { Fail::Error(format!("Bedrock failure: {name}")) }
        };
        if !aws::profile_exists(&self.profile) { return Err(gone("ProfileNotFound")) }
        if !catalog::region_ok(&region) { return err("Bedrock: no valid default AWS region configured") }
        let creds = aws::credentials(&self.profile).map_err(|n| gone(&n))?;
        let host = format!("bedrock-runtime.{region}.amazonaws.com");
        let body = dumps(kw);
        let dest = catalog::Dest { https: true, host: host.clone(), port: 443, path: String::new() };
        let mut attempt = 0u32;
        let r = loop {
            if self.stop.is_set() { return Err(Fail::Stopped) }
            let signed = aws::sign_with(&creds, "POST", &host, path, "", &[("Content-Type", "application/json")], body.as_bytes(), &region, "bedrock", unix());
            let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/json"), ("Accept", "application/json")];
            headers.extend(signed.iter().map(|(a, b)| (a.as_str(), b.as_str())));
            let got = self.net.send("POST", &dest, path, &headers, body.as_bytes(), Duration::from_secs(TIMEOUT), MAX_BODY + 1, 1 << 20, &self.stop);
            if self.stop.is_set() { return Err(Fail::Stopped) }
            let retry = match &got {
                Err(_) => true,
                Ok(r) => [429, 500, 502, 503, 504].contains(&r.status) || ["ThrottlingException", "Throttling", "TooManyRequestsException", "RequestTimeout", "RequestTimeoutException"].contains(&aws::code_of(r).as_str()) && r.status != 200,
            };
            if retry && attempt < 2 {
                // botocore's standard backoff: a random part of 2^attempt seconds, at most 20.
                let wait = if cfg!(test) { 0.0 } else { (rand01() * f64::from(1u32 << attempt)).min(20.0) };
                attempt += 1;
                if self.stop.wait(Duration::from_secs_f64(wait)) { return Err(Fail::Stopped) }
                continue;
            }
            match got {
                Ok(r) => break r,
                Err(e) => return err(format!("Bedrock failure: {}", boto_name(&e))),
            }
        };
        if r.status == 200 {
            return match serde_json::from_slice::<V>(&r.body) { Ok(d) if d.is_object() => Ok(d), _ => err("Bedrock failure: ResponseParserError") };
        }
        let code = aws::code_of(&r);
        let body: V = serde_json::from_slice(&r.body).unwrap_or(V::Null);
        let message = py_or(&[&body["message"], &body["Message"]]).clone();
        if code == "ExpiredTokenException" || code == "ExpiredToken" { return Err(gone("NoCredentialsError")) }
        if code == "ThrottlingException" {
            let daily = message.as_str().unwrap_or("").to_lowercase().contains("tokens per day");
            let limit = if daily { "daily token quota reached" } else { "request throttled" };
            return err(format!("Bedrock {limit} for {model} in {region}. Check AWS model quotas or choose another provider. Signing in again will not change quotas.{}", if daily { "" } else { RESERVED }));
        }
        if code == "ValidationException" {
            // What Bedrock says is wrong with the request itself: the model ID, a limit, a field. It names no caller.
            let said = detail(dumps(&json!({"message": message})).as_bytes(), "");
            if overflow_text(&said) { return Err(Fail::Overflow(format!("Bedrock failure: ValidationException · {said}"))) }
            if !said.is_empty() { return err(format!("Bedrock failure: ValidationException · {said}")) }
        }
        err(format!("Bedrock failure: {}", if code.is_empty() { aws::error_name(&r) } else { code }))
    }
}
/// What botocore raises when no reply came back.
fn boto_name(e: &std::io::Error) -> &'static str {
    match catalog::py_name(e).as_str() {
        "TimeoutError" => "ReadTimeoutError", "SSLError" | "SSLCertVerificationError" => "SSLError",
        "ConnectionResetError" | "RemoteDisconnected" | "BadStatusLine" | "BrokenPipeError" | "ConnectionAbortedError" => "ConnectionClosedError",
        _ => "EndpointConnectionError",
    }
}
fn rand01() -> f64 { u64::from_str_radix(&token_hex(6), 16).map(|n| n as f64 / (1u64 << 48) as f64).unwrap_or(0.5) }

impl crate::turn::Client for Alternate {
    fn stop(&self) -> Stop { self.stop.clone() }
    fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>, V, String)> { Alternate::call(self, model, messages, emit, summary) }
    fn limit(&self) -> u64 { crate::provider::threshold("", None) }
    fn bind(&mut self, path: Option<&Path>) { Alternate::bind(self, path) }
}
#[cfg(test)]
#[path = "ported/alternate_errors.rs"]
mod ported_alternate_errors;
#[cfg(test)]
#[path = "ported/aws_signed.rs"]
mod ported_aws_signed;
