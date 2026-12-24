//! prefs.py: one table drives validation, the Settings console and slash commands. App-wide values live under "prefs"
//! in settings.json, per-project ones under "project_prefs". Only non-default values are stored.
use crate::{features::present, *};
use serde_json::Map;
use std::collections::HashSet;
pub use crate::prefs_table::{EFFORTS, MODULE_KEYS, SPEC};

#[derive(Clone, Copy, Debug)]
pub enum Def { S(&'static str), N(i64) }
impl Def { pub fn v(self) -> V { match self { Def::S(s) => V::from(s), Def::N(n) => V::from(n) } } }
pub enum Kind { Choices(&'static [&'static str]), Text(usize), Ports(usize), Num(i64, i64) }
pub struct Spec {
    pub key: &'static str, pub default: Def, pub kind: Kind, pub project: bool, pub url: bool, pub repo: bool, pub port: bool,
    pub legacy: &'static [(&'static str, Def)], pub help: &'static str,
}
pub fn spec(key: &str) -> Option<&'static Spec> { SPEC.iter().find(|s| s.key == key) }

/// Keys whose capability this build leaves out. Validation still reads them; the console does not offer them.
pub fn missing() -> HashSet<&'static str> {
    let mut m = HashSet::new();
    for (module, keys) in MODULE_KEYS { if !present(module) { m.extend(keys.split_whitespace()) } }
    if !present("claude_cli") && !present("codex_cli") { m.extend(["claude_timeout", "claude_idle"]) }
    if !present("claude_cli") && !present("cli") { m.insert("claude_cache"); }
    m
}
pub fn help() -> String {
    let m = missing();
    crate::prefs_table::HELP.lines().filter(|l| l.split_whitespace().next().map_or(true, |w| !m.contains(w))).collect::<Vec<_>>().join("\n")
}
pub fn lifetime(minutes: i64) -> &'static str { if minutes <= 0 { "off" } else if minutes <= 5 { "5m" } else { "1h" } }

/// Python int() of a string: whitespace, a sign, digits with single underscores between them.
pub fn py_int(t: &str) -> Option<i64> {
    let t = t.trim();
    let (neg, d) = match t.as_bytes().first() { Some(b'-') => (true, &t[1..]), Some(b'+') => (false, &t[1..]), _ => (false, t) };
    if d.is_empty() || d.starts_with('_') || d.ends_with('_') || d.contains("__") || !d.chars().all(|c| c.is_ascii_digit() || c == '_') { return None }
    let n = d.replace('_', "").parse::<i64>().unwrap_or(i64::MAX);
    Some(if neg { -n } else { n })
}

/// [(host port, guest port)] from text such as '8080:3000, 5173'.
pub fn pairs(value: &str) -> std::result::Result<Vec<(i64, i64)>, String> {
    let mut out: Vec<(i64, i64)> = vec![];
    for item in value.replace(',', " ").split_whitespace() {
        let (left, right) = item.split_once(':').unwrap_or((item, ""));
        let bad = || "Write ports as host:guest pairs, such as 8080:3000, 5173.".to_string();
        let host = py_int(left).ok_or_else(bad)?;
        let guest = if right.is_empty() { host } else { py_int(right).ok_or_else(bad)? };
        if !(1024..=65535).contains(&host) || !(1..=65535).contains(&guest) { return Err("Host ports run from 1024 to 65535 and guest ports from 1 to 65535.".into()) }
        if out.iter().any(|(h, _)| *h == host) { return Err(format!("Host port {host} is listed twice.")) }
        out.push((host, guest));
    }
    Ok(out)
}

/// The normalized value, or a message for the user.
pub fn check(key: &str, value: &V) -> std::result::Result<V, String> {
    let sp = spec(key).ok_or_else(|| format!("'{key}'"))?;
    match sp.kind {
        Kind::Choices(choices) => {
            let v = pystr(value).trim().to_lowercase();
            let v = sp.legacy.iter().find(|(k, _)| *k == v).map(|(_, d)| d.v()).unwrap_or(V::from(v));
            if !choices.iter().any(|c| v == *c) { return Err(format!("{key} must be one of: {}", choices.join(", "))) }
            Ok(v)
        }
        Kind::Text(n) => {
            let mut v = pystr(value).trim().to_string();
            if clen(&v) > n || v.contains('\0') { return Err(format!("{key} accepts up to {n} characters.")) }
            if !v.is_empty() && sp.url { v = crate::catalog::base_url(&v)? }
            if !v.is_empty() && sp.repo {
                if missing().contains(key) { return Err("Capability not installed.".into()) }
                v = crate::gitrelay::remote(&v)?;
            }
            Ok(V::from(v))
        }
        Kind::Ports(n) => {
            let found = pairs(&pystr(value))?;
            if found.len() > n { return Err(format!("{key} accepts up to {n} ports.")) }
            Ok(V::from(found.iter().map(|(h, g)| format!("{h}:{g}")).collect::<Vec<_>>().join(", ")))
        }
        Kind::Num(lo, hi) => {
            let whole = || format!("{key} needs a whole number from {lo} to {hi}.");
            if value.is_boolean() || value.is_f64() { return Err(whole()) }
            let raw = pystr(value);
            let raw = raw.trim();
            let n = match sp.legacy.iter().find(|(k, _)| *k == raw.to_lowercase()) {
                Some((_, Def::N(n))) => Some(*n),
                Some((_, Def::S(t))) => py_int(t),
                None => py_int(raw),
            }.ok_or_else(whole)?;
            if !(lo..=hi).contains(&n) { return Err(format!("{key} must be from {lo} to {hi}.")) }
            if sp.port && 0 < n && n < 1024 { return Err(format!("{key} must be 0 or from 1024 to {hi}.")) }
            Ok(V::from(n))
        }
    }
}

pub fn stored(cfg: &V, key: &str, project: &str) -> Map<String, V> {
    let saved = if spec(key).is_some_and(|s| s.project) { cfg.get("project_prefs").and_then(|p| p.as_object()).and_then(|p| p.get(project)) } else { cfg.get("prefs") };
    saved.and_then(V::as_object).cloned().unwrap_or_default()
}
/// A damaged or hand-edited entry falls back to the default instead of breaking the app.
pub fn get(cfg: &V, key: &str, project: &str) -> V {
    let sp = spec(key).expect("known setting");
    let saved = stored(cfg, key, project).get(key).cloned().unwrap_or(sp.default.v());
    check(key, &saved).unwrap_or(sp.default.v())
}
pub fn get_s(cfg: &V, key: &str, project: &str) -> String { pystr(&get(cfg, key, project)) }
pub fn get_n(cfg: &V, key: &str, project: &str) -> i64 { get(cfg, key, project).as_i64().unwrap_or(0) }

pub fn save_project(cfg: &mut V, project: &str, saved: Map<String, V>) {
    let mut every = cfg.get("project_prefs").and_then(V::as_object).cloned().unwrap_or_default();
    if saved.is_empty() { every.shift_remove(project); } else { every.insert(project.into(), V::Object(saved)); }
    let o = cfg.as_object_mut().expect("settings object");
    if every.is_empty() { o.shift_remove("project_prefs"); } else { o.insert("project_prefs".into(), V::Object(every)); }
}
pub fn put(cfg: &mut V, key: &str, value: &V, project: &str) -> std::result::Result<V, String> {
    let v = check(key, value)?;
    let sp = spec(key).expect("checked");
    if sp.project && project.is_empty() { return Err(format!("{key} belongs to a project. Open a project first.")) }
    let mut saved = stored(cfg, key, project);
    if v == sp.default.v() { saved.shift_remove(key); } else { saved.insert(key.into(), v.clone()); }
    if sp.project { save_project(cfg, project, saved) } else {
        let o = cfg.as_object_mut().expect("settings object");
        if saved.is_empty() { o.shift_remove("prefs"); } else { o.insert("prefs".into(), V::Object(saved)); }
    }
    Ok(v)
}
pub fn show(v: &V) -> String { if v == "" { "(empty)".into() } else { pystr(v) } }
pub fn describe(cfg: &V, key: &str, project: &str) -> String {
    let sp = spec(key).expect("known setting");
    let v = get(cfg, key, project);
    let scope = match sp.kind {
        Kind::Choices(c) => format!("Choices: {}.", c.join(", ")),
        Kind::Text(_) | Kind::Ports(_) => String::new(),
        Kind::Num(lo, hi) => format!("{lo} to {hi}. Default {}.", pystr(&sp.default.v())),
    };
    format!("{key} = {}{}{}{}", show(&v), if v == sp.default.v() { "" } else { "  *" }, if sp.project { "  (this project)" } else { "" },
            format!("\n    {} {scope}", sp.help).trim_end())
}

/// difflib.get_close_matches(word, possibilities, 1)
pub fn close_match<'a>(word: &str, possibilities: &[&'a str]) -> Option<&'a str> {
    let b: Vec<char> = word.chars().collect();
    let mut best: Option<(f64, &str)> = None;
    for x in possibilities {
        let a: Vec<char> = x.chars().collect();
        let r = ratio(&a, &b);
        if r >= 0.6 && best.map_or(true, |(s, y)| r > s || (r == s && *x > y)) { best = Some((r, x)) }
    }
    best.map(|b| b.1)
}
/// SequenceMatcher(None, a, b).ratio() for short strings (no autojunk below 200 characters).
pub fn ratio(a: &[char], b: &[char]) -> f64 {
    let total = a.len() + b.len();
    if total == 0 { return 1.0 }
    let mut matched = 0;
    let mut queue = vec![(0, a.len(), 0, b.len())];
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (mut bi, mut bj, mut size) = (alo, blo, 0);
        let mut j2len = std::collections::HashMap::new();
        for i in alo..ahi {
            let mut next = std::collections::HashMap::new();
            for j in blo..bhi {
                if b[j] != a[i] { continue }
                let k = j2len.get(&(j.wrapping_sub(1))).copied().unwrap_or(0) + 1;
                next.insert(j, k);
                if k > size { bi = i + 1 - k; bj = j + 1 - k; size = k }
            }
            j2len = next;
        }
        if size > 0 {
            matched += size;
            if alo < bi && blo < bj { queue.push((alo, bi, blo, bj)) }
            if bi + size < ahi && bj + size < bhi { queue.push((bi + size, ahi, bj + size, bhi)) }
        }
    }
    2.0 * matched as f64 / total as f64
}

/// One console line against cfg: (text for the user, whether cfg changed).
pub fn command(cfg: &mut V, line: &str, project: &str) -> (String, bool) {
    let line = line.trim().trim_start_matches('/').trim();
    let split2 = |t: &str| -> (String, String) {
        let t = t.trim_start();
        match t.find(char::is_whitespace) { Some(i) => (t[..i].to_string(), t[i..].trim_start().to_string()), None => (t.to_string(), String::new()) }
    };
    let (verb, mut rest) = split2(line);
    let mut verb = verb.to_lowercase();
    let missing = missing();
    if spec(&verb).is_some() {
        rest = format!("{verb} {rest}").trim().to_string();
        verb = if rest.contains(' ') { "set" } else { "get" }.into();
    }
    if verb.is_empty() || verb == "list" {
        let all: Vec<String> = SPEC.iter().filter(|s| !missing.contains(s.key)).map(|s| describe(cfg, s.key, project)).collect();
        return (all.join("\n") + "\n\n* differs from the default. Type help for commands.", false);
    }
    if verb == "help" || verb == "?" { return (help(), false) }
    if !["get", "set", "reset"].contains(&verb.as_str()) { return (format!("Unknown command {verb}. Type help."), false) }
    let (key, value) = split2(&rest);
    let key = key.to_lowercase();
    if missing.contains(key.as_str()) { return ("Capability not installed.".into(), false) }
    if verb == "reset" && key == "all" {
        if !value.is_empty() { return ("Use: reset all".into(), false) }
        let mut scoped = cfg.get("project_prefs").and_then(V::as_object).cloned().unwrap_or_default();
        let changed = cfg.get("prefs").is_some_and(truthy) || (!project.is_empty() && scoped.get(project).is_some_and(truthy));
        let o = cfg.as_object_mut().expect("settings object");
        o.shift_remove("prefs");
        scoped.shift_remove(project);
        if scoped.is_empty() { o.shift_remove("project_prefs"); } else { o.insert("project_prefs".into(), V::Object(scoped)); }
        return ("App-wide settings and this project's settings are back to their defaults.".into(), changed);
    }
    if spec(&key).is_none() {
        let offered: Vec<&str> = SPEC.iter().map(|s| s.key).filter(|k| !missing.contains(k)).collect();
        let near = close_match(&key, &offered);
        let head = if key.is_empty() { "Name a setting.".to_string() } else { format!("Unknown setting {key}.") };
        return (head + &near.map_or(" Type list to see them all.".to_string(), |n| format!(" Did you mean {n}?")), false);
    }
    if verb == "get" { return (describe(cfg, &key, project), false) }
    let old = get(cfg, &key, project);
    let value = if verb == "reset" { spec(&key).unwrap().default.v() } else if value.is_empty() { return (format!("Give a value: set {key} <value>"), false) } else { V::from(value) };
    match put(cfg, &key, &value, project) {
        Err(e) => (e, false),
        Ok(new) => (format!("{key} = {}{}", show(&new), if new != old { format!("  (was {})", show(&old)) } else { "  (unchanged)".into() }), new != old),
    }
}
#[cfg(test)]
#[path = "ported/prefs_more.rs"]
mod ported_prefs_more;
