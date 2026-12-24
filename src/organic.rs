//! organic.py: what a provider sends back passes through here before FreeHand accepts it.
use crate::*;
use std::{cell::RefCell, collections::HashMap, io::Write, path::PathBuf, sync::Mutex};

/// Set by the desktop to data/stripped.jsonl. Tests never write to a profile.
pub static LOG: Mutex<Option<PathBuf>> = Mutex::new(None);
pub const REASONING: [&str; 4] = ["thinking", "redacted_thinking", "reasoning", "reasoningContent"];
const TIMING: [&str; 7] = ["duration_ms", "durationMs", "ttft_ms", "elapsed_ms", "elapsedMs", "startedAtMs", "completedAtMs"];
struct Scope { chat: String, detail: bool, notices: Vec<V>, notes: HashMap<String, String> }
thread_local! { static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) }; }

/// organic.capture: notices for this caller only, nested scopes restored afterwards.
pub fn capture<T>(chat: &str, detail: bool, f: impl FnOnce() -> T) -> (T, Vec<V>) {
    let fresh = Scope { chat: chat.into(), detail, notices: vec![], notes: HashMap::new() };
    let prev = SCOPE.with(|c| c.borrow_mut().replace(fresh));
    let out = f();
    let mine = SCOPE.with(|c| std::mem::replace(&mut *c.borrow_mut(), prev));
    (out, mine.map(|m| m.notices).unwrap_or_default())
}
/// organic.mark and organic.since: where this caller's notices stand, and those added after it.
pub fn mark() -> usize { SCOPE.with(|c| c.borrow().as_ref().map_or(0, |x| x.notices.len())) }
pub fn since(mark: usize) -> Vec<V> { SCOPE.with(|c| c.borrow().as_ref().map_or(vec![], |x| x.notices.iter().skip(mark).cloned().collect())) }
pub fn drop(route: &str, kind: &str, item: &V, keep: bool) {
    let detail = match item { V::String(t) => t.clone(), _ => dumps(item) };
    let mut notice = json!({"route": route, "kind": cut(&kind.split_whitespace().collect::<Vec<_>>().join(" "), 80), "chars": clen(&detail)});
    if keep { notice["keep"] = json!(true) }
    let (chat, preview) = SCOPE.with(|c| c.borrow().as_ref().map(|x| (x.chat.clone(), x.detail))).unwrap_or_default();
    let log = LOG.lock().unwrap();
    if let Some(path) = log.as_ref() {
        let mut entry = notice.clone();
        entry["at"] = json!(local_stamp());
        entry["chat"] = json!(chat);
        if preview { entry["detail"] = json!(cut(&detail, 2000)) }
        let line = dumps_ascii(&entry) + "\n";
        if std::fs::OpenOptions::new().append(true).create(true).open(path).and_then(|mut f| f.write_all(line.as_bytes())).is_err() {
            notice["unsaved"] = json!(true)
        }
    }
    SCOPE.with(|c| { if let Some(x) = c.borrow_mut().as_mut() { x.notices.push(notice) } });
}
pub fn assistant(route: &str, m: &V) -> bool {
    if m.is_object() && m.get("role").map_or(true, |r| r == "assistant") { return true }
    drop(route, "non-assistant message", m, false);
    false
}
fn filled(v: &V) -> bool { !(v.is_null() || v.as_str() == Some("") || v.as_array().is_some_and(|a| a.is_empty()) || v.as_object().is_some_and(|o| o.is_empty())) }
pub fn extras(route: &str, item: &V, known: &[&str]) {
    let Some(o) = item.as_object() else { return };
    for (k, v) in o {
        if !known.contains(&k.as_str()) && filled(v) {
            let keep = TIMING.contains(&k.as_str()) && v.as_f64().is_some_and(|x| x.is_finite() && x >= 0.0);
            drop(route, k, v, keep)
        }
    }
}
/// One shape in the ledger. Err means Malformed: 'Unexpected or incomplete shell call. No command ran.'
pub fn shell(route: &str, ident: &V, name: &V, args: &V) -> Result<V, ()> {
    let id = s(ident);
    let ok = name == "shell" && ident.is_string() && !id.trim().is_empty() && !id.chars().any(|c| (c as u32) < 32 || c as u32 == 127)
        && args.is_object() && args["script"].is_string();
    if !ok {
        drop(route, "unexpected tool call", &json!({"name": name, "arguments": args}), false);
        return Err(());
    }
    let given = args.as_object().unwrap();
    let mut data = serde_json::Map::new();
    data.insert("script".into(), args["script"].clone());
    if given.get("timeout_s").is_some_and(|t| t.is_i64() || t.is_u64()) { data.insert("timeout_s".into(), args["timeout_s"].clone()); }
    if given.get("memory").is_some_and(V::is_string) { data.insert("memory".into(), args["memory"].clone()); }
    if given.len() != data.len() {
        SCOPE.with(|c| {
            if let Some(x) = c.borrow_mut().as_mut() {
                let mut notes = vec![];
                if given.contains_key("timeout_s") && !data.contains_key("timeout_s") { notes.push("[Invalid timeout_s ignored.]") }
                if given.keys().any(|k| !data.contains_key(k) && k != "timeout_s") { notes.push("[Unsupported shell arguments ignored.]") }
                x.notes.insert(id.into(), notes.join(" "));
            }
        });
    }
    let known: Vec<&str> = data.keys().map(String::as_str).collect();
    extras(route, args, &known);
    Ok(json!({"type": "tool_use", "id": id, "name": "shell", "input": V::Object(data)}))
}
pub fn shell_notice(id: &str) -> String { SCOPE.with(|c| c.borrow_mut().as_mut().and_then(|x| x.notes.remove(id))).unwrap_or_default() }
/// Content blocks reduced to the model's text and shell calls. Err holds the text kept when one call was malformed.
pub fn blocks(route: &str, parts: &[V], native_tool: Option<&str>) -> Result<Vec<V>, Vec<V>> {
    let (mut kept, mut bad) = (vec![], false);
    for p in parts {
        if !assistant(route, p) { continue }
        match p.get("type").map(|t| t.as_str().map(str::to_string).unwrap_or_else(|| t.to_string())).unwrap_or_else(|| "None".into()).as_str() {
            "text" => {
                extras(route, p, &["type", "role", "text"]);
                match p.get("text").and_then(V::as_str) { None => drop(route, "invalid text", p, false), Some(t) if !t.trim().is_empty() => kept.push(text(t)), _ => {} }
            }
            "tool_use" => {
                extras(route, p, &["type", "role", "id", "name", "input", "caller"]);
                if native_tool.is_some() && p.get("name").and_then(V::as_str) == native_tool { continue }
                match shell(route, &p["id"], &p["name"], &p["input"]) { Ok(c) => kept.push(c), Err(()) => bad = true }
            }
            k if REASONING.contains(&k) => {}
            k => drop(route, k, p, false),
        }
    }
    if bad { return Err(kept.into_iter().filter(|p| p["type"] == "text").collect()) }
    Ok(kept)
}
/// organic.tail: the last log entries as text, for the /stripped command. path limits them to one chat.
pub fn tail(path: Option<&std::path::Path>, count: usize) -> String {
    let Some(log) = LOG.lock().unwrap().clone() else { return "Nothing has been stripped from a provider return.".into() };
    let mut rows: std::collections::VecDeque<V> = Default::default();
    if log.exists() {
        let Ok(raw) = std::fs::read(&log) else { return "Could not read the provider return log.".into() };
        let stem = path.and_then(|p| p.file_stem()).map(|x| x.to_string_lossy().into_owned());
        for line in raw.split_inclusive(|b| *b == b'\n') {
            let Ok(r) = serde_json::from_slice::<V>(line) else { continue };
            if !r.is_object() || !["at", "route", "kind", "chars"].iter().all(|k| r.get(*k).is_some()) { continue }
            if stem.as_ref().is_none_or(|c| r.get("chat").and_then(V::as_str) == Some(c)) {
                rows.push_back(r);
                if rows.len() > count { rows.pop_front(); }
            }
        }
    }
    if rows.is_empty() { return "Nothing has been stripped from a provider return.".into() }
    let show = |v: &V| match v { V::String(t) => t.clone(), other => pystr(other) };
    rows.iter().map(|r| format!("{} · {} · {} · {} characters{}", show(&r["at"]), show(&r["route"]), show(&r["kind"]), show(&r["chars"]),
        if truthy(&r["detail"]) { format!("\n    {}", cut(&show(&r["detail"]), 300)) } else { String::new() }))
        .collect::<Vec<_>>().join("\n") + &format!("\nLast {} · {}", rows.len(), log.display())
}

/// organic.spoken: a reply's text without the reasoning a model wrote into it, either inside <think> and </think> at the
/// start, or as plain words that end at a line holding only </think>. A <think> that never closes is all reasoning in a
/// reply cut by its limit, and is left as written in a whole reply.
pub fn spoken(text: &str, cut: bool) -> String {
    let lead = crate::py_lstrip(text);
    if let Some(after) = lead.strip_prefix("<think>") {
        return match after.find("</think>") {
            Some(i) => crate::py_lstrip(&after[i + 8..]).to_string(),
            None => if cut { String::new() } else { text.to_string() },
        };
    }
    // CLOSED = ^[ \t]*</think>[ \t]*$ (multiline)
    let mut start = 0;
    loop {
        let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
        if text[start..end].trim_matches([' ', '\t']) == "</think>" {
            return if !text[..start].contains("<think>") { crate::py_lstrip(&text[end..]).to_string() } else { text.to_string() };
        }
        if end >= text.len() { return text.to_string() }
        start = end + 1;
    }
}
#[cfg(test)]
#[path = "ported/organic_filter.rs"]
mod ported_organic_filter;
