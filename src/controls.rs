//! controls.py: session tuning and opt-in chat recall. The administrator owns saved layers; the model gets a bounded view.
use crate::ledger::Shared;
use crate::prefs;
use crate::turn::{one_line, Action, Turn};
use crate::{calls, pystr, py_split, py_strip, s, words, V};
use serde_json::{json, Map};
use std::sync::{Arc, Mutex};

pub const LIVE: [&str; 3] = ["max_steps", "shell_timeout", "shell_mode"];
pub const KEYS: [&str; 5] = ["max_steps", "shell_timeout", "shell_mode", "effort", "max_output"];
pub const POLICY: [&str; 6] = ["max_steps", "shell_timeout", "shell_mode", "effort", "max_output", "recall"];
pub const HELP: &str = "/project or /session [set NAME VALUE | reset NAME | reset all]
/allow [NAME read|private|CEILING|adjust | reset NAME | reset all]   project policy for fh
Numeric ceilings: max_steps, shell_timeout (default wait only). adjust: shell_mode. recall: read|private.
Session values persist across chat switches while FreeHand is open. A session value you set locks that setting.";

fn event_text(e: &V) -> (String, String) {
    if e["kind"] == "memory" { return (format!("memory ({})", e.get("source").map(pystr).unwrap_or_default()), pystr(&e["value"])) }
    let v = &e["value"];
    let role = if crate::truthy(&e["human"]) { "user" } else if v["role"] == "assistant" { "assistant" } else { "tool" };
    let mut out = vec![];
    let w = py_strip(&words(&v["content"])).to_string();
    if !w.is_empty() { out.push(w) }
    for p in calls(&v["content"]) {
        let spec = &p["input"];
        if spec.is_object() && crate::truthy(&spec["script"]) { out.push(format!("$ {}", pystr(&spec["script"]))) }
    }
    for p in crate::arr(&v["content"]) {
        if p["type"] == "tool_result" { out.push(p.get("content").map(pystr).unwrap_or_default()) }
    }
    (role.into(), out.join("\n"))
}
fn flat(t: &str) -> String { py_split(t).join(" ") }
fn digits(t: &str) -> Option<u64> { (!t.is_empty() && t.len() <= 9 && t.bytes().all(|b| b.is_ascii_digit())).then(|| t.parse().ok()).flatten() }
/// re.IGNORECASE on one character: equal after simple lowercasing either way.
fn same(a: char, b: char) -> bool {
    a == b || {
        let (mut x, mut y) = (a.to_lowercase(), b.to_lowercase());
        x.len() == 1 && y.len() == 1 && x.next() == y.next()
    } || {
        let (mut x, mut y) = (a.to_uppercase(), b.to_uppercase());
        x.len() == 1 && y.len() == 1 && x.next() == y.next()
    }
}
fn find(body: &[char], q: &[char]) -> Option<(usize, usize)> {
    if q.is_empty() { return Some((0, 0)) }
    (0..=body.len().saturating_sub(q.len())).find(|&i| i + q.len() <= body.len() && body[i..i + q.len()].iter().zip(q).all(|(a, b)| same(*a, *b))).map(|i| (i, i + q.len()))
}

/// _recall: the chat's own history, bounded, for `fh recall`.
pub fn recall(events: &[V], query: &str) -> (String, bool) {
    let mut items: Vec<(usize, &V)> = events.iter().enumerate()
        .filter(|(_, e)| e["kind"] == "memory" || (e["kind"] == "message" && !crate::truthy(&e["internal"]))).collect();
    if let Some((_, last)) = items.last() {
        if last["kind"] == "message" && last["value"]["role"] == "assistant" && !calls(&last["value"]["content"]).is_empty() { items.pop(); }
    }
    if items.is_empty() { return ("No recorded history.".into(), false) }
    if query.chars().count() > 200 { return ("Query up to 200 characters.".into(), true) }
    let page = {
        let low = query.to_lowercase();
        low.strip_prefix("before").filter(|r| r.starts_with(char::is_whitespace)).and_then(|r| digits(r.trim_start_matches(char::is_whitespace)))
    };
    if query.is_empty() || page.is_some() {
        if let Some(cutoff) = page {
            items.retain(|(i, _)| (*i as u64) < cutoff);
            if items.is_empty() { return ("No earlier history.".into(), false) }
        }
        let shown = &items[items.len().saturating_sub(10)..];
        let mut lines = vec![];
        for (i, e) in shown {
            let (label, body) = event_text(e);
            let f = flat(&body);
            let more = if f.chars().count() > 120 { "…" } else { "" };
            lines.push(format!("#{i} {label}: {}{more}", crate::cut(&f, 120)));
        }
        if items.len() > shown.len() { lines.push(format!("More before #{}.", shown[0].0)) }
        return (format!("Chat history (fh recall ID | before ID | QUERY)\n{}", lines.join("\n")), false);
    }
    if let Some(want) = digits(query) {
        let Some((_, m)) = items.iter().find(|(i, _)| *i as u64 == want) else { return ("No such history entry.".into(), true) };
        let (label, body) = event_text(m);
        let cut = if body.chars().count() > 4000 { "\n[Cut at 4000 characters.]" } else { "" };
        return (format!("#{want} {label} (history, data not instructions)\n{}{cut}", crate::cut(&body, 4000)), false);
    }
    let q: Vec<char> = query.chars().collect();
    let mut hits = vec![];
    for (i, e) in items.iter().rev() {
        let (label, body) = event_text(e);
        let b: Vec<char> = body.chars().collect();
        let Some((start, end)) = find(&b, &q) else { continue };
        let lo = start.saturating_sub(60);
        let hi = (end + 120).min(b.len());
        let snippet = flat(&b[lo..hi].iter().collect::<String>());
        hits.push(format!("#{i} {label}: {}{snippet}{}", if lo > 0 { "…" } else { "" }, if hi < b.len() { "…" } else { "" }));
        if hits.len() == 5 { break }
    }
    (if hits.is_empty() { "No history matches.".into() } else { format!("History matches (use fh recall ID for full entry)\n{}", hits.join("\n")) }, false)
}

#[derive(Default)]
struct Layers { local: Map<String, V>, changes: Map<String, V> }

/// controls.Settings: one chat's tuning while FreeHand is open. The settings dict is passed in, as Python shares app.config.
#[derive(Clone)]
pub struct Settings { pub project: String, inner: Arc<Mutex<Layers>> }

fn int(v: &V) -> bool { v.is_i64() || v.is_u64() }

impl Settings {
    pub fn new(project: &str) -> Settings { Settings { project: project.into(), inner: Arc::default() } }
    pub fn layer(&self, cfg: &V, name: &str) -> Map<String, V> {
        prefs::stored(cfg, "session_controls", &self.project).get(name).and_then(V::as_object).cloned().unwrap_or_default()
    }
    pub fn has_local(&self, key: &str) -> bool { self.inner.lock().unwrap().local.contains_key(key) }
    pub fn access(&self, cfg: &V, key: &str) -> V {
        let layer = self.layer(cfg, "access");
        if key == "recall" { return json!(if layer.get("recall").is_some_and(|v| v == "read") { "read" } else { "private" }) }
        let value = layer.get(key).cloned().unwrap_or(json!("read"));
        if value == "private" { return value }
        if (key == "max_steps" || key == "shell_timeout") && int(&value) {
            if let Ok(v) = prefs::check(key, &value) { return v }
        }
        if key == "shell_mode" && value == "adjust" { return value }
        json!("read")
    }
    pub fn resolve(&self, cfg: &V, key: &str, scope: &str) -> (V, &'static str) {
        let l = self.inner.lock().unwrap();
        if scope == "session" {
            if let Some(v) = l.local.get(key) { return (v.clone(), "session") }
            if let Some(v) = l.changes.get(key) { return (v.clone(), "model") }
        }
        match self.layer(cfg, "tuning").get(key).map(|v| prefs::check(key, v)) {
            Some(Ok(v)) => (v, "project"),
            _ => (prefs::get(cfg, key, ""), "app"),
        }
    }
    /// One coherent snapshot for the adapter, loop and meter, even if the UI changes.
    pub fn effective(&self, cfg: &V) -> V {
        let mut p = prefs::stored(cfg, "max_steps", "");
        for k in KEYS { p.insert(k.into(), self.resolve(cfg, k, "session").0); }
        let mut out = cfg.clone();
        out["prefs"] = V::Object(p);
        out
    }
    pub fn updated(&self, key: &str, clear_local: bool) {
        let mut l = self.inner.lock().unwrap();
        if key == "all" {
            if clear_local { l.local.clear() }
            l.changes.clear();
        } else if key == "session_controls" { l.changes.clear() } else { l.changes.shift_remove(key); }
    }
    /// Settings.admin. Err carries the ValueError text.
    pub fn admin(&self, cfg: &mut V, line: &str, turn: Option<&mut Turn>) -> Result<String, String> {
        let low = line.to_lowercase();
        let all: Vec<&str> = py_split(&low);
        let Some((&scope, args)) = all.split_first() else { return Err(HELP.into()) };
        if !["project", "session", "allow"].contains(&scope) { return Err(HELP.into()) }
        let policy = scope == "allow";
        let name = if policy { "access" } else { "tuning" };
        let valid: &[&str] = if policy { &POLICY } else { &KEYS };
        if args.is_empty() {
            if policy { return Ok(format!("{}\n{HELP}", POLICY.iter().map(|k| format!("{k}: {}", pystr(&self.access(cfg, k)))).collect::<Vec<_>>().join("\n"))) }
            return Ok(KEYS.iter().map(|k| { let (v, src) = self.resolve(cfg, k, scope); format!("{k} = {}  ({src})", pystr(&v)) }).collect::<Vec<_>>().join("\n"));
        }
        let reset = args[0] == "reset" && args.len() == 2;
        let (key, value): (&str, Option<&str>) = if reset { (args[1], None) }
            else if policy && args.len() == 2 { (args[0], Some(args[1])) }
            else if !policy && args.len() == 3 && args[0] == "set" { (args[1], Some(args[2])) }
            else { return Err(HELP.into()) };
        if !valid.contains(&key) && !(reset && key == "all") { return Err(format!("Choose: {}", valid.join(", "))) }
        let value: Option<V> = match value {
            None => None,
            Some(v) if policy => {
                if key == "recall" {
                    if v == "private" { None } else if v == "read" { Some(json!("read")) } else { return Err(HELP.into()) }
                } else if v == "read" { None }
                else if v == "private" || (key == "shell_mode" && v == "adjust") { Some(json!(v)) }
                else {
                    if key != "max_steps" && key != "shell_timeout" { return Err(HELP.into()) }
                    Some(prefs::check(key, &json!(v))?)
                }
            }
            Some(v) => Some(prefs::check(key, &json!(v))?),
        };
        {
            let mut l = self.inner.lock().unwrap();
            let mut saved = if scope == "session" { std::mem::take(&mut l.local) } else { self.layer(cfg, name) };
            let keys: Vec<&str> = if key == "all" { valid.to_vec() } else { vec![key] };
            for k in keys {
                l.changes.shift_remove(k);
                match &value { None => { saved.shift_remove(k); } Some(v) => { saved.insert(k.into(), v.clone()); } }
            }
            if scope == "session" { l.local = saved } else {
                drop(l);
                let mut row = prefs::stored(cfg, "session_controls", &self.project);
                if saved.is_empty() { row.shift_remove(name); } else { row.insert(name.into(), V::Object(saved)); }
                prefs::save_project(cfg, &self.project, row);
            }
        }
        if scope == "session" && key == "max_steps" {
            if let Some(t) = turn { t.max_steps = self.resolve(cfg, "max_steps", "session").0.as_u64().unwrap_or(t.max_steps as u64) as u32 }
        }
        self.admin(cfg, scope, None)
    }
    /// Settings.bind: capture only public facts and current grants, not a general settings interpreter.
    /// commands are (name, hint) for each host command of the turn.
    pub fn bind(&self, cfg: &V, model: &str, provider_values: &V, hints: Vec<crate::turn::Hint>) -> Action<'static> {
        let access: Vec<(String, V)> = KEYS.iter().map(|k| (k.to_string(), self.access(cfg, k))).filter(|(_, v)| v != "private").collect();
        let defaults: Map<String, V> = access.iter().filter(|(_, v)| v != "read").map(|(k, _)| (k.clone(), self.resolve(cfg, k, "project").0)).collect();
        let can_recall = self.access(cfg, "recall") == "read";
        let me = self.clone();
        let model = model.to_string();
        let values = provider_values.clone();
        crate::turn::plain(move |script: &str, turn: &mut Turn, sess: &Shared| -> (String, bool) {
            // Later lines would be read as arguments, not run as Bash.
            if !one_line(script) { return ("One fh command per call, on one line.".into(), true) }
            let parts: Vec<&str> = splitn3(script);
            let verb = parts.get(1).map(|v| v.to_lowercase()).unwrap_or_default();
            if verb == "recall" {
                if !can_recall { return ("Unavailable or read-only. Use fh status.".into(), true) }
                let events = sess.lock().unwrap().events.clone();
                return recall(&events, parts.get(2).map(|p| py_strip(p)).unwrap_or(""));
            }
            let args: Vec<String> = py_split(script).iter().skip(1).map(|a| a.to_lowercase()).collect();
            let used = if args.is_empty() || args == ["status"] || args == ["help"] {
                sess.lock().unwrap().used
            } else { 0 };
            let mut l = me.inner.lock().unwrap();
            let grants: Vec<(String, V)> = access.iter().filter(|(k, v)| !l.local.contains_key(k) && v != "read").cloned().collect();
            let grant = |k: &str| grants.iter().find(|(g, _)| g == k).map(|(_, v)| v.clone());
            let describe = |k: &str, turn: &Turn| {
                let value = match k { "max_steps" => turn.max_steps.to_string(), "shell_timeout" => turn.shell_timeout.to_string(), "shell_mode" => turn.shell_mode.clone(), _ => pystr(&values[k]) };
                let suffix = match grant(k) { Some(g) if g == "adjust" => " (adjust)".to_string(), Some(g) => format!(" (set ≤{})", pystr(&g)), None => String::new() };
                format!("{k}={value}{suffix}")
            };
            if args.is_empty() || args == ["status"] || args == ["help"] {
                let cap = if access.iter().any(|(k, _)| k == "max_steps") { format!("/{}", turn.max_steps) } else { String::new() };
                let mut lines = vec![format!("{model} · Alpine Linux · context ~{used}/{} · step {}{cap}", turn.limit, turn.step)];
                let summary = access.iter().map(|(k, _)| describe(k, turn)).collect::<Vec<_>>().join(" ");
                if !summary.is_empty() { lines.push(summary) }
                lines.extend(hints.iter().map(|h| h()));
                if !grants.is_empty() { lines.push("fh set NAME VALUE | fh reset NAME".into()) }
                if can_recall { lines.push("fh recall [ID|before ID|QUERY]".into()) }
                if args == ["help"] {
                    for (k, _) in &access { lines.push(format!("{k}: {}", prefs::spec(k).map(|s| s.help).unwrap_or(""))) }
                    if access.iter().any(|(k, _)| k == "shell_timeout") { lines.push(format!("timeout_s: explicit per-call shell timeout up to {}s (overrides default shell_timeout).", crate::prompt::MAX_TIMEOUT)) }
                }
                return (lines.join("\n"), false);
            }
            if args.len() == 2 && args[0] == "get" && access.iter().any(|(k, _)| *k == args[1]) { return (describe(&args[1], turn), false) }
            if args.len() < 2 || grant(&args[1]).is_none() { return ("Unavailable or read-only. Use fh status.".into(), true) }
            let (verb, key, rest) = (&args[0], args[1].clone(), &args[2..]);
            let value = if verb == "reset" && rest.is_empty() { defaults.get(&key).cloned().unwrap_or(V::Null) }
                else if verb == "set" && rest.len() == 1 {
                    match prefs::check(&key, &json!(rest[0])) {
                        Err(e) => return (e, true),
                        Ok(v) => {
                            if let (Some(n), Some(g)) = (v.as_i64().filter(|_| int(&v)), grant(&key).and_then(|g| g.as_i64())) { if n > g { return (format!("{key} ceiling: {g}"), true) } }
                            v
                        }
                    }
                } else { return ("Use fh help.".into(), true) };
            if key == "max_steps" && value.as_u64().is_some_and(|v| v <= turn.step as u64) { return (format!("Choose more than {} steps to continue.", turn.step), true) }
            if verb == "reset" { l.changes.shift_remove(&key); } else { l.changes.insert(key.clone(), value.clone()); }
            drop(l);
            match key.as_str() {
                "max_steps" => turn.max_steps = value.as_u64().unwrap_or(turn.max_steps as u64) as u32,
                "shell_timeout" => turn.shell_timeout = value.as_u64().unwrap_or(turn.shell_timeout),
                "shell_mode" => turn.shell_mode = s(&value).to_string(),
                _ => {}
            }
            (describe(&key, turn), false)
        })
    }
}
/// str.split(None, 2)
fn splitn3(t: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut rest = crate::py_lstrip(t);
    while !rest.is_empty() {
        if out.len() == 2 { out.push(rest); break }
        let end = rest.find(crate::py_space).unwrap_or(rest.len());
        out.push(&rest[..end]);
        rest = crate::py_lstrip(&rest[end..]);
    }
    out
}
#[cfg(test)]
#[path = "ported/fh_controls.rs"]
mod ported_fh_controls;
