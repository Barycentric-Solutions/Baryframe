//! session.py's Session: the append-only chat ledger and the state replayed from it.
use crate::*;
use std::{collections::HashMap, fs::{self, File, OpenOptions}, io::{BufRead, BufReader, Seek, SeekFrom, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex}};

pub const KEEP: usize = 2;
pub const CARRY: usize = 40000;
pub const PINS: usize = 20000;
pub const FLOOR: u64 = 8000;
pub enum Ev { Status(String), Begin(String), Delta(String), Notice(String), Event(V),
    /// Peer mail was sent or read, so the unread counts beside the chats have changed.
    Mail,
    /// SignedCodex.seen: (model, context size) as the turn's Codex thread reported it, for the meter and the catalog.
    Seen(String, u64) }
pub type Emit = Arc<dyn Fn(Ev) + Send + Sync>;
pub type Shared = Arc<Mutex<Session>>;
pub fn quiet() -> Emit { Arc::new(|_| {}) }

pub struct Session {
    pub(crate) codex:Option<codex_native::Held>,
    pub(crate) claude:Option<claude_native::Held>,
    pub path: PathBuf, pub emit: Emit, pub events: Vec<V>, pub messages: Vec<V>,
    pub used: u64, pub cost: f64, pub unknown_cost: bool, pub tokens: u64, pub output_tokens: u64, pub cached: u64, pub cache_writes: u64,
    pub seconds: f64, pub partial_usage: bool, pub memory: String, pub brief: String, pub pins: Vec<(String, V)>,
    pub ceilings: HashMap<String, u64>, pub claude_cursor: V, pub cli_threads: HashMap<String, String>, pub writable: bool,
    /// Session.turn: the running turn's step and limit, which the owner may raise while it runs.
    pub live: Arc<LiveTurn>,
}
#[derive(Default)]
pub struct LiveTurn { pub on: std::sync::atomic::AtomicBool, pub step: std::sync::atomic::AtomicU32, pub max_steps: std::sync::atomic::AtomicU32 }
#[derive(Debug)]
pub enum OpenError { Corrupt { line: usize, offset: u64, message: String }, Io(String) }
impl OpenError { pub fn msg(&self) -> String { match self { OpenError::Corrupt { message, .. } => message.clone(), OpenError::Io(m) => m.clone() } } }

/// len(json.dumps(message, ensure_ascii=False))//3
pub fn estimate(m: &V) -> u64 { (clen(&dumps(m)) / 3) as u64 }
/// session.carry: the one message a handoff leaves in active context.
pub fn carry(memory: &str, meta: &V) -> String {
    let strings = |k: &str| arr(&meta[k]).iter().filter_map(V::as_str).filter(|t| !t.is_empty()).map(str::to_string).collect::<Vec<_>>();
    let raw = strings("kept_user_turns");
    let resent = truthy(&meta["resent"]);
    let resent_text = if resent { raw.last().cloned().unwrap_or_default() } else { String::new() };
    let mut kept: Vec<String> = if resent { raw[..raw.len().saturating_sub(1)].to_vec() } else { raw.clone() };
    let mut out = format!("Prior session notes (reference only)\n{memory}");
    let brief = meta["brief"].as_str().filter(|b| !b.trim().is_empty()).unwrap_or("");
    let show_brief = !brief.is_empty() && brief != resent_text;
    if show_brief { out += &format!("\n\nActive brief, verbatim:\n{brief}") }
    let rulings = strings("rulings");
    if !rulings.is_empty() { out += &format!("\n\nPinned by the owner, verbatim and still binding:\n{}", rulings.iter().map(|r| format!("- {r}")).collect::<Vec<_>>().join("\n")) }
    kept.retain(|t| !rulings.contains(t) && !(show_brief && t == brief));
    while kept.iter().map(|t| clen(t)).sum::<usize>() > CARRY { kept.remove(0); }
    if !kept.is_empty() { out += &format!("\n\nRecent owner messages, verbatim, oldest first:\n{}", kept.join("\n---\n")) }
    out
}
fn need<'a>(v: &'a V, k: &str) -> Result<&'a V, String> {
    if !v.is_object() { return Err(format!("TypeError: expected an object for '{k}'")) }
    v.get(k).ok_or_else(|| format!("KeyError: '{k}'"))
}
/// A count as a whole number. JSON from a provider may write 12 as 12.0.
fn whole(n: &V) -> Option<u64> { n.as_u64().or_else(|| n.as_f64().filter(|x| x.is_finite() && *x >= 0.0).map(|x| x.round() as u64)) }
fn count(v: &V, k: &str) -> Result<u64, String> {
    match v.get(k) { None => Ok(0), Some(n) => whole(n).ok_or_else(|| format!("TypeError: {k} is not a count")) }
}
const COUNTS: [&str; 4] = ["input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"];
pub fn rate(model: &str) -> Option<[f64; 4]> {
    provider::MODELS.iter().position(|(_, m)| *m == model).map(|i| provider::RATES[i])
}

impl Session {
    pub fn blank(path: &Path, emit: Emit) -> Self {
        Session { path: path.into(), emit, events: vec![], messages: vec![], used: 0, cost: 0.0, unknown_cost: false, tokens: 0, output_tokens: 0,
                  cached: 0, cache_writes: 0, seconds: 0.0, partial_usage: false, memory: String::new(), brief: String::new(), pins: vec![],
                  codex:None, claude:None, ceilings: HashMap::new(), claude_cursor: V::Null, cli_threads: HashMap::new(), writable: true, live: Arc::default() }
    }
    /// Session.__init__: replay, trim a torn final append, then repair().
    pub fn open(path: &Path, emit: Emit) -> Result<Self, OpenError> {
        let io = |e: std::io::Error| OpenError::Io(e.to_string());
        let mut s = Self::blank(path, emit);
        if !path.exists() { return Ok(s) }
        let file = match OpenOptions::new().read(true).write(true).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => { s.writable = false; File::open(path).map_err(io)? }
            Err(e) => return Err(io(e)),
        };
        let mut r = BufReader::new(file);
        let (mut pos, mut number) = (0u64, 0usize);
        loop {
            let mut buf = Vec::new();
            let n = r.read_until(b'\n', &mut buf).map_err(io)?;
            if n == 0 { break }
            number += 1;
            let whole = buf.ends_with(b"\n");
            let parsed = if buf.contains(&0) { Err("NUL byte in ledger line.".to_string()) } else {
                match serde_json::from_slice::<V>(&buf) { Ok(v) if v.get("kind").is_some() => Ok(v), Ok(_) => Err("Invalid ledger entry.".into()), Err(e) => Err(e.to_string()) }
            };
            let corrupt = |cause: &str| OpenError::Corrupt { line: number, offset: pos, message: format!(
                "This chat was not opened. Line {number} of its ledger (byte {pos}) is damaged ({}). Nothing in the file was changed. Copy it before repairing or removing that line by hand: {}",
                cut(cause, 120), path.display()) };
            match parsed {
                Err(cause) => {
                    if whole { return Err(corrupt(&cause)) }
                    if s.writable { let f = r.get_mut(); f.set_len(pos).map_err(io)?; f.sync_all().map_err(io)?; }
                    break;
                }
                Ok(e) => {
                    s.apply(e).map_err(|c| corrupt(&c))?;
                    if !whole && s.writable { let f = r.get_mut(); f.seek(SeekFrom::End(0)).map_err(io)?; f.write_all(b"\n").map_err(io)?; f.sync_all().map_err(io)?; }
                }
            }
            pos += n as u64;
        }
        if s.writable { s.repair().map_err(|e| OpenError::Io(e.msg()))? }
        Ok(s)
    }
    pub fn apply(&mut self, e: V) -> Result<(), String> {
        let v = &e["value"];
        match e["kind"].as_str().unwrap_or("") {
            "claude_pending" => { self.codex=None; self.claude=None; self.claude_cursor = V::Null; }
            "cli_thread" => { let m = need(&e, "model")?; self.cli_threads.insert(m.as_str().unwrap_or_default().into(), v.as_str().unwrap_or_default().into()); }
            "memory" => {
                let memo = need(&e, "value")?.as_str().ok_or("TypeError: memory is not text")?;
                let t = carry(memo, &e["meta"]);
                self.codex=None; self.claude=None;
                self.claude_cursor = V::Null;
                self.memory = memo.into();
                self.used = (clen(&t) / 3) as u64;
                self.messages = vec![user(&t)];
                if let [m, n] = arr(&e["meta"]["ceiling"]) { if let (Some(m), Some(n)) = (m.as_str(), n.as_u64()) { if n >= FLOOR { self.ceilings.insert(m.into(), n); } } }
            }
            "pin" => {
                let on = v.get("active").map_or(true, truthy);
                if v.get("slot").is_some_and(|x| x == "brief") { self.brief = if on { v["text"].as_str().unwrap_or("").into() } else { String::new() } }
                else {
                    let id = need(v, "id")?; let id = id.as_str().map(str::to_string).unwrap_or_else(|| id.to_string());
                    let at = self.pins.iter().position(|(k, _)| *k == id);
                    match (on, at) { (true, Some(i)) => self.pins[i].1 = v.clone(), (true, None) => self.pins.push((id, v.clone())), (false, Some(i)) => { self.pins.remove(i); } _ => {} }
                }
            }
            "message" => {
                let role = need(v, "role")?;
                if role == "assistant" { self.claude_cursor = e.get("claude").cloned().unwrap_or(V::Null) }
                if role == "user" { self.used += estimate(v) }
                self.messages.push(v.clone());
            }
            "usage" => {
                let mut n = [0u64; 4];
                for (i, k) in COUNTS.iter().enumerate() { n[i] = count(need(&e, "value")?, k)?; }
                let partial = truthy(&e["partial"]);
                if partial && n.iter().all(|x| *x == 0) { self.events.push(e); return Ok(()) }
                let model = need(&e, "model")?;
                match rate(s(model)).or_else(|| provider::bedrock_rate(s(model))) {
                    None => self.unknown_cost = true,
                    Some(r) => self.cost += n.iter().zip(r).map(|(a, b)| *a as f64 * b).sum::<f64>() / 1e6,
                }
                let total: u64 = n.iter().sum();
                self.output_tokens += n[1];
                if partial { self.partial_usage = true }
                self.cached += n[3]; self.cache_writes += n[2]; self.tokens += total;
                if !truthy(&e["helper"]) && !partial {
                    let ctx = &v["context_tokens"];
                    if truthy(ctx) { self.used = whole(ctx).unwrap_or(self.used) }
                    else if n[0] > 0 || n[2] > 0 || n[3] > 0 || self.used == 0 { self.used = total }
                    else { self.used += n[1] }
                }
            }
            "elapsed" => self.seconds += need(&e, "value")?.as_f64().ok_or("TypeError: elapsed is not a number")?,
            _ => {}
        }
        self.events.push(e);
        Ok(())
    }
    /// Session.add: one compact line, flushed and fsynced, then applied and shown.
    pub fn add(&mut self, kind: &str, mut value: V, kw: V) -> Result<()> {
        if kind == "usage" && truthy(&kw["partial"]) {
            if let V::Object(o) = value { let mut o: serde_json::Map<String, V> = o.into_iter().filter(|(k, _)| k != "context_tokens").collect(); if self.used > 0 { o.insert("context_tokens".into(), json!(self.used)); } value = V::Object(o) }
        }
        if let (true, Some(o)) = (kind == "usage", value.as_object_mut()) {
            for k in COUNTS { if let Some(n) = o.get(k).filter(|n| n.as_u64().is_none()).map(whole) { o.insert(k.into(), json!(n.unwrap_or(0))); } }
        }
        let mut e = serde_json::Map::new();
        e.insert("kind".into(), json!(kind));
        e.insert("value".into(), value);
        if let V::Object(k) = kw { e.extend(k) }
        let e = V::Object(e);
        if let Some(p) = self.path.parent() { fs::create_dir_all(p)? }
        let mut f = OpenOptions::new().append(true).create(true).open(&self.path)?;
        f.write_all((dumps(&e) + "\n").as_bytes())?;
        f.sync_all()?;
        self.apply(e.clone()).map_err(Fail::Error)?;
        (self.emit)(Ev::Event(e));
        Ok(())
    }
    pub fn message(&mut self, role: &str, parts: Vec<V>, kw: V) -> Result<()> { self.add("message", json!({"role": role, "content": parts}), kw) }
    pub fn internal(&mut self, t: &str) -> Result<()> { self.message("user", vec![text(t)], json!({"internal": true})) }
    pub fn action(&mut self, id: &str, cmd: &str, state: &str, digest: &str) -> Result<()> {
        self.add("action", json!({"id": id, "cmd": cmd, "state": state, "at": now(), "sha256": digest}), V::Null)
    }
    /// Session.repair: answer every call of an assistant message the ledger ends with, saying what is known of it.
    pub fn repair(&mut self) -> Result<()> {
        let Some(last) = self.messages.last().filter(|m| m["role"] == "assistant") else { return Ok(()) };
        let pending = calls(&last["content"]);
        if pending.is_empty() { return Ok(()) }
        let mut states: HashMap<String, V> = HashMap::new();
        for e in self.events.iter().rev() {
            if e["kind"] == "message" { break }
            if e["kind"] == "action" && e["value"].is_object() {
                let id = s(&e["value"]["id"]);
                if !id.is_empty() && !states.contains_key(id) { states.insert(id.into(), e["value"].clone()); }
            }
        }
        let mut answers = vec![];
        for p in pending {
            let id = p["id"].as_str().ok_or("KeyError: 'id'")?.to_string();
            let act = states.get(&id).cloned().unwrap_or(V::Null);
            let cmd = act["cmd"].as_str().filter(|c| !c.is_empty()).unwrap_or("shell").to_string();
            let note = match s(&act["state"]) {
                "started" => {
                    let digest = act["sha256"].as_str().map(str::to_string).unwrap_or_else(|| if truthy(&act["sha256"]) { act["sha256"].to_string() } else { String::new() });
                    self.action(&id, &cmd, "aborted", &digest)?;
                    format!("Interrupted while running ({cmd} action started; side effects unconfirmed). Do not blindly replay; verify state first.")
                }
                "aborted" => format!("Aborted while running ({cmd} action started; side effects unconfirmed). Do not blindly replay; verify state first."),
                "done" => format!("Completed before interruption ({cmd} action finished, output lost; side effects may have occurred). Do not blindly replay; verify state first."),
                _ => "Interrupted before execution started (never ran). Check project state before continuing.".into(),
            };
            answers.push(json!({"type": "tool_result", "tool_use_id": id, "content": note, "is_error": true}));
        }
        self.message("user", answers, V::Null)
    }
    /// Session.span: what a new handoff replaces, and the owner words it carries.
    pub fn span(&self, why: &str, resent: bool) -> V {
        let last = self.events.iter().rposition(|e| e["kind"] == "memory").map_or(-1, |i| i as i64);
        let humans: Vec<String> = self.events.iter().filter(|e| e["kind"] == "message" && truthy(&e["human"])).map(|e| words(&e["value"]["content"])).collect();
        let kept = &humans[humans.len().saturating_sub(KEEP)..];
        let active: Vec<String> = if resent { kept.last().cloned().into_iter().collect() } else { vec![] };
        let mut earlier = kept[..kept.len() - active.len()].to_vec();
        while earlier.iter().map(|t| clen(t)).sum::<usize>() > CARRY { earlier.remove(0); }
        let brief = if !self.brief.is_empty() { self.brief.clone() } else { active.first().cloned().unwrap_or_default() };
        earlier.extend(active);
        let mut meta = json!({"at": now(), "why": why, "source_range": [last + 1, self.events.len() as i64 - 1], "kept_user_turns": earlier,
                              "resent": resent, "rulings": self.pins.iter().map(|(_, p)| p["text"].clone()).collect::<Vec<_>>()});
        if !brief.is_empty() { meta["brief"] = json!(brief) }
        meta
    }
    pub fn lower(&mut self, model: &str) -> u64 { let c = FLOOR.max(self.used * 3 / 4); self.ceilings.insert(model.into(), c); c }
    /// Owner-only: set or clear the active brief.
    pub fn set_brief(&mut self, brief: &str) -> Result<String> {
        let clean = brief.trim().to_string();
        if clen(&clean) > PINS || clean.contains('\0') { return err(format!("Active brief is limited to {} characters without NUL bytes.", commas(PINS as u64))) }
        let had = !self.brief.is_empty();
        self.add("pin", json!({"slot": "brief", "id": "brief", "text": clean, "active": !clean.is_empty(), "at": now()}), V::Null)?;
        if clean.is_empty() && had { self.internal("[Notice] The owner cleared the active brief.")? }
        Ok(clean)
    }
    /// Owner-only: mark one owner message (default: the newest) as binding, or unpin one. Pinned text survives every handoff verbatim.
    pub fn pin(&mut self, ident: Option<&str>, active: bool) -> Result<String> {
        let humans: Vec<(String, String)> = self.events.iter().enumerate().filter(|(_, e)| e["kind"] == "message" && truthy(&e["human"]))
            .map(|(i, e)| (i.to_string(), words(&e["value"]["content"]))).collect();
        let id = match ident { Some(x) => x.to_string(), None => humans.last().map(|h| h.0.clone()).unwrap_or_default() };
        let said = humans.iter().find(|h| h.0 == id && active).map(|h| h.1.clone());
        if active && said.is_none() { return err("No owner message with that number.") }
        if !active && !self.pins.iter().any(|(k, _)| *k == id) { return err("Not pinned.") }
        let text_now = said.unwrap_or_default();
        if active && clen(&text_now) + self.pins.iter().filter(|(k, _)| *k != id).map(|(_, p)| clen(s(&p["text"]))).sum::<usize>() > PINS {
            return err(format!("Pinned messages are limited to {} characters in all. Unpin one or pin a shorter message.", commas(PINS as u64)))
        }
        let old = self.pins.iter().find(|(k, _)| *k == id).map(|(_, p)| s(&p["text"]).to_string()).unwrap_or_default();
        self.add("pin", json!({"slot": "ruling", "id": id, "text": text_now, "active": active, "at": now()}), V::Null)?;
        if !active { self.internal(&format!("[Notice] The owner unpinned this message. It is no longer marked binding:\n{}", cut(&old, 300)))? }
        Ok(id)
    }
}
#[cfg(test)]
#[path = "ported/ledger_replay.rs"]
mod ported_ledger_replay;
