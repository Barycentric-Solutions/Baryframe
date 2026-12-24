//! provider_store.py: saved named provider connections and nonsecret config validation.
//! Nonsecret connection definitions live under "saved_connections" in settings.json. Each connection's API key is
//! DPAPI-sealed separately in data/conn_<slug>.dpapi and bound to its normalized base_url, so changing a URL never
//! reuses an old key.
use crate::*;
use crate::catalog::{base_url, model_ok, validate_key};
use crate::profile::Seal;
use std::{fs, path::{Path, PathBuf}};
type R<T> = std::result::Result<T, String>;
type Map = serde_json::Map<String, V>;

pub const PREFIX: &str = "Saved:";
pub const FORMATS: [&str; 3] = ["chat-completions", "responses", "messages"];
pub fn format_label(f: &str) -> Option<&'static str> {
    match f { "chat-completions" => Some("OpenAI Chat Completions"), "responses" => Some("OpenAI Responses"), "messages" => Some("Anthropic Messages"), _ => None }
}
const RESERVED: [&str; 11] = ["anthropic", "openai", "opencode", "zen", "compatible api", "custom", "aws bedrock", "bedrock", "claude code", "codex", "chatgpt"];
const BAD_NAME: &str = "Name a connection with 1–40 letters, digits, spaces, ., - or _ (starting with a letter or digit).";

pub fn is_saved(provider: &str) -> bool { provider.starts_with(PREFIX) && provider.len() > PREFIX.len() }
pub fn conn_name(provider: &str) -> R<String> {
    if !is_saved(provider) { return Err("Not a saved connection.".into()) }
    Ok(provider[PREFIX.len()..].to_string())
}
/// NAME_RE = [A-Za-z0-9][A-Za-z0-9 _.-]{0,39}
fn name_re(t: &str) -> bool {
    let b = t.as_bytes();
    !b.is_empty() && b.len() <= 40 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || b" _.-".contains(c))
}
pub fn check_name(name: &str) -> R<String> {
    let clean = py_split(name).join(" ");
    if clean.is_empty() || clean.contains('·') || !name_re(&clean) || RESERVED.contains(&clean.to_lowercase().as_str())
        || crate::guest::reserved(&clean) || clean.ends_with(['.', ' ']) {
        return Err(BAD_NAME.into());
    }
    Ok(clean)
}
pub fn check_name_v(name: &V) -> R<String> {
    match name.as_str() { Some(n) => check_name(n), None => Err("Enter a name for this connection.".into()) }
}
pub fn provider_id(name: &str) -> R<String> { Ok(format!("{PREFIX}{}", check_name(name)?)) }
pub fn check_format(fmt: &str) -> R<String> {
    if !FORMATS.contains(&fmt) { return Err(format!("Choose a supported format: {}.", FORMATS.join(", "))) }
    Ok(fmt.to_string())
}
pub fn slug(name: &str) -> R<String> {
    let clean = check_name(name)?;
    let low = clean.to_lowercase();
    let mut stem = String::new();
    let mut gap = false;
    for c in low.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() { if gap { stem.push('-'); gap = false } stem.push(c) } else { gap = true }
    }
    if gap { stem.push('-') }
    let stem: String = stem.trim_matches('-').chars().take(24).collect();
    let stem = if stem.is_empty() { "conn".to_string() } else { stem };
    Ok(format!("{stem}-{}", &crate::guest::sha256_hex(low.as_bytes())[..8]))
}
pub fn keyfile(data: &Path, name: &str) -> R<PathBuf> { Ok(data.join(format!("conn_{}.dpapi", slug(name)?))) }
/// The saved key for this connection, or '' when there is none, it cannot be read, or it was saved for another URL.
pub fn credential(data: &Path, seal: &dyn Seal, name: &str, base: &str) -> String {
    let (Ok(path), Ok(target)) = (keyfile(data, name), base_url(base)) else { return String::new() };
    if !path.exists() { return String::new() }
    let Some(saved) = fs::read(&path).ok().and_then(|raw| seal.unprotect(&raw).ok()).and_then(|p| String::from_utf8(p).ok())
        .and_then(|t| serde_json::from_str::<V>(&t).ok()) else { return String::new() };
    if !saved.is_object() || saved.get("base") != Some(&V::String(target)) { return String::new() }
    saved.get("key").and_then(V::as_str).unwrap_or_default().to_string()
}
pub fn set_credential(data: &Path, seal: &dyn Seal, name: &str, key: &str, base: &str) -> R<()> {
    let path = keyfile(data, name)?;
    if !key.is_empty() {
        validate_key(key)?;
        let content = dumps_ascii(&json!({"base": base_url(base)?, "key": key}));
        let tmp = path.with_extension("new");
        fs::write(&tmp, seal.protect(content.as_bytes()).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    } else if path.exists() { fs::remove_file(&path).map_err(|e| e.to_string())? }
    Ok(())
}
fn clean_entry(raw: &V) -> Option<V> {
    let raw = raw.as_object()?;
    let url = base_url(raw.get("base_url").and_then(V::as_str).unwrap_or_default()).ok()?;
    let fmt = check_format(raw.get("format").and_then(V::as_str).unwrap_or_default()).ok()?;
    let model = match raw.get("model").and_then(V::as_str) { Some(m) if m.is_empty() || model_ok(m) => m.to_string(), _ => String::new() };
    Some(json!({"base_url": url, "format": fmt, "model": model}))
}
/// Saved connections by clean name, first spelling of each name winning, with damaged entries left out.
pub fn list_connections(cfg: &V) -> Vec<(String, V)> {
    let Some(raw) = cfg.get("saved_connections").and_then(V::as_object) else { return vec![] };
    let mut out: Vec<(String, V)> = vec![];
    let mut seen: Vec<String> = vec![];
    for (name, item) in raw {
        let Ok(clean) = check_name(name) else { continue };
        if seen.contains(&clean.to_lowercase()) { continue }
        if let Some(entry) = clean_entry(item) {
            // A later clean name equal to an earlier one replaces it in place, as dict assignment does.
            if let Some(slot) = out.iter_mut().find(|(k, _)| *k == clean) { slot.1 = entry } else { out.push((clean.clone(), entry)) }
            seen.push(clean.to_lowercase());
        }
    }
    out
}
/// The provider ID a saved connection is kept under. Its name is the same one in another case, as in get_connection,
/// while its model list is kept under the spelling it was saved with.
pub fn kept_id(cfg: &V, id: &str) -> String {
    let Ok(name) = conn_name(id) else { return id.into() };
    let conns = list_connections(cfg);
    if conns.iter().any(|(k, _)| *k == name) { return id.into() }
    let low = name.to_lowercase();
    conns.into_iter().find(|(k, _)| k.to_lowercase() == low).map_or_else(|| id.into(), |(k, _)| format!("{PREFIX}{k}"))
}
pub fn get_connection(cfg: &V, name: &str) -> Option<V> {
    let conns = list_connections(cfg);
    if let Some((_, v)) = conns.iter().find(|(k, _)| k == name) { return Some(v.clone()) }
    let low = name.to_lowercase();
    conns.into_iter().find(|(k, _)| k.to_lowercase() == low).map(|(_, v)| v)
}
fn obj<'a>(cfg: &'a mut V, key: &str) -> &'a mut Map {
    let m = cfg.as_object_mut().expect("settings are an object");
    if !m.get(key).is_some_and(V::is_object) { m.insert(key.into(), json!({})); }
    m.get_mut(key).and_then(V::as_object_mut).unwrap()
}
pub fn save_connection(cfg: &mut V, data: &Path, seal: &dyn Seal, name: &str, url: &str, fmt: &str, model: &str, key: Option<&str>, models: Option<V>) -> R<V> {
    let clean = check_name(name)?;
    let url = base_url(url)?;
    let fmt = check_format(fmt)?;
    let model = py_strip(model).to_string();
    if !model.is_empty() && !model_ok(&model) { return Err("Enter a valid model ID.".into()) }
    let key = key.filter(|k| !k.is_empty());
    if let Some(k) = key { validate_key(k)? }
    let low = clean.to_lowercase();
    let saved = obj(cfg, "saved_connections");
    let prior_key = saved.keys().find(|k| k.to_lowercase() == low).cloned();
    let old_url = prior_key.as_ref().and_then(|k| saved.get(k)).and_then(|p| p.get("base_url")).and_then(V::as_str).unwrap_or_default().to_string();
    if let Some(pk) = prior_key.as_ref().filter(|pk| **pk != clean) {
        saved.shift_remove(pk);
        let pk = pk.clone();
        if let Some(cat) = cfg.get_mut("catalog").and_then(V::as_object_mut) { cat.shift_remove(&format!("{PREFIX}{pk}")); }
    }
    if key.is_none() && !old_url.is_empty() && old_url != url && keyfile(data, &clean)?.exists() { set_credential(data, seal, &clean, "", "")? }
    if let Some(k) = key { set_credential(data, seal, &clean, k, &url)? }
    let entry = json!({"base_url": url, "format": fmt, "model": model});
    obj(cfg, "saved_connections").insert(clean.clone(), entry.clone());
    if let Some(m) = models { obj(cfg, "catalog").insert(format!("{PREFIX}{clean}"), m); }
    Ok(entry)
}
pub fn delete_connection(cfg: &mut V, data: &Path, seal: &dyn Seal, name: &str) -> R<()> {
    let clean = check_name(name)?;
    set_credential(data, seal, &clean, "", "")?;
    let low = clean.to_lowercase();
    let m = cfg.as_object_mut().expect("settings are an object");
    if let Some(saved) = m.get_mut("saved_connections").and_then(V::as_object_mut) {
        let gone: Vec<String> = saved.keys().filter(|k| k.to_lowercase() == low).cloned().collect();
        for k in gone { saved.shift_remove(&k); }
        if saved.is_empty() { m.shift_remove("saved_connections"); }
    }
    if let Some(cat) = m.get_mut("catalog").and_then(V::as_object_mut) { cat.shift_remove(&format!("{PREFIX}{clean}")); }
    Ok(())
}

fn secret_key(k: &str) -> bool {
    let l = k.to_lowercase();
    ["secret", "password", "token", "bearer", "credential"].iter().any(|w| l.contains(w))
        || l.match_indices("api").any(|(i, _)| { let r = &l[i + 3..]; r.starts_with("key") || r.starts_with("_key") || r.starts_with("-key") })
}
fn run_of(t: &str, start: usize, ok: impl Fn(u8) -> bool) -> usize { t.as_bytes()[start..].iter().take_while(|c| ok(**c)).count() }
pub(crate) fn secret_val(t: &str) -> bool {
    if t.contains("sk-ant-") || t.contains("sk-proj-") || t.contains("github_pat_") { return true }
    for (i, _) in t.match_indices("sk-") { if run_of(t, i + 3, |c| c.is_ascii_alphanumeric()) >= 16 { return true } }
    for (i, _) in t.match_indices("ABSK") { if run_of(t, i + 4, |c| c.is_ascii_alphanumeric() || b"+/=".contains(&c)) >= 12 { return true } }
    for (i, _) in t.match_indices("AKIA") { if run_of(t, i + 4, |c| c.is_ascii_digit() || c.is_ascii_uppercase()) >= 16 { return true } }
    for (i, _) in t.match_indices("ghp_") { if run_of(t, i + 4, |c| c.is_ascii_alphanumeric()) >= 20 { return true } }
    false
}
/// PRIVATE_PATH = (?:[A-Za-z]:\\Users\\[^\\]+|/Users/[^/]+|/home/[^/]+), case-insensitive.
fn private_path(t: &str) -> bool {
    let l: Vec<char> = t.chars().flat_map(char::to_lowercase).collect();
    let at = |i: usize, pat: &str| { let p: Vec<char> = pat.chars().collect(); l.len() >= i + p.len() && l[i..i + p.len()] == p[..] };
    for i in 0..l.len() {
        if l[i].is_ascii_alphabetic() && at(i + 1, ":\\users\\") && l.get(i + 9).is_some_and(|c| *c != '\\') { return true }
        if at(i, "/users/") && l.get(i + 7).is_some_and(|c| *c != '/') { return true }
        if at(i, "/home/") && l.get(i + 6).is_some_and(|c| *c != '/') { return true }
    }
    false
}
/// Verify a starter settings dict is nonsecret, safe by default, and structurally valid.
pub fn validate_example(cfg: &V) -> Vec<String> {
    let mut errors = vec![];
    if !cfg.is_object() { return vec!["Example config must be a JSON object.".into()] }
    fn scan(obj: &V, path: &str, errors: &mut Vec<String>) {
        match obj {
            V::Object(m) => for (k, v) in m {
                if secret_key(k) && !(v == "" || *v == V::Bool(false) || v.is_null() || *v == json!(0) || *v == json!(0.0)) { errors.push(format!("Secret-like key populated at {path}{k}.")) }
                scan(v, &format!("{path}{k}."), errors);
            },
            V::Array(a) => for (i, v) in a.iter().enumerate() { scan(v, &format!("{path}[{i}]."), errors) },
            V::String(t) => {
                if secret_val(t) { errors.push(format!("Secret-like value at {}.", path.trim_end_matches('.'))) }
                if private_path(t) { errors.push(format!("Private user path at {}.", path.trim_end_matches('.'))) }
            }
            _ => {}
        }
    }
    scan(cfg, "", &mut errors);
    if let Some(p) = cfg.get("prefs").and_then(V::as_object) {
        if p.get("remote_port").is_some_and(truthy) { errors.push("Example config must leave remote_port off (0).".into()) }
        if p.get("vm_egress").is_some_and(|v| v != "off") { errors.push("Example config must leave vm_egress off.".into()) }
    }
    if let Some(pp) = cfg.get("project_prefs").and_then(V::as_object) {
        for (proj, row) in pp { if row.get("vm_egress").is_some_and(|v| v != "off") { errors.push(format!("Project {proj} must leave vm_egress off.")) } }
    }
    if let Some(raw) = cfg.get("saved_connections") {
        if !raw.is_null() {
            match raw.as_object() {
                None => errors.push("saved_connections must be a JSON object.".into()),
                Some(m) => for (name, entry) in m {
                    if let Err(e) = check_name(name) { errors.push(e) }
                    if clean_entry(entry).is_none() { errors.push(format!("Invalid saved_connections entry: {name}.")) }
                },
            }
        }
    }
    if cfg.get("bedrock_auth").is_some_and(|v| v != "profile" && v != "api_key") { errors.push("bedrock_auth must be profile or api_key.".into()) }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Active, Backend, Keys, Request, Response, Transport};
    use crate::Stop;
    use std::io::{self, Cursor};
    use std::sync::Arc;

    struct Mask;
    impl Seal for Mask {
        fn protect(&self, data: &[u8]) -> io::Result<Vec<u8>> { Ok(data.iter().rev().copied().collect()) }
        fn unprotect(&self, data: &[u8]) -> io::Result<Vec<u8>> { Ok(data.iter().rev().copied().collect()) }
    }
    struct Fake { route: Box<dyn Fn(&Request) -> (u16, Vec<u8>) + Send + Sync> }
    impl Fake {
        fn new(route: impl Fn(&Request) -> (u16, Vec<u8>) + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Fake { route: Box::new(route) })
        }
    }
    impl Transport for Fake {
        fn post(&self, r: &Request, _: &Stop) -> io::Result<Response> {
            let (status, body) = (self.route)(r);
            Ok(Response { status, headers: vec![], body: Box::new(Cursor::new(body)), hook: None })
        }
    }
    fn reply(v: V) -> Vec<u8> { serde_json::to_vec(&v).unwrap() }
    fn temp() -> PathBuf {
        let p = std::env::temp_dir().join(format!("baryframe-store-{}", crate::token_hex(9)));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn test_saved_named_connections_formats_and_manual_fallback() {
        let data = temp();
        let base = "http://127.0.0.1:8124/v1";
        let mut cfg = json!({});
        save_connection(&mut cfg, &data, &Mask, "Local Chat", base, "chat-completions", "local-model-1", Some("saved-secret"), None).unwrap();
        save_connection(&mut cfg, &data, &Mask, "Local Resp", base, "responses", "local-model-1", Some("saved-secret"), None).unwrap();
        save_connection(&mut cfg, &data, &Mask, "Anthropic Proxy", base, "messages", "claude-proxy-1", Some("msg-secret"), None).unwrap();
        assert!(!serde_json::to_string(&cfg).unwrap().contains("saved-secret"));
        assert!(!serde_json::to_string(&cfg).unwrap().contains("msg-secret"));
        let pid_chat = provider_id("Local Chat").unwrap();
        assert_eq!(crate::profile::credential(&data, &Mask, &pid_chat, base).unwrap(), "saved-secret");
        assert_eq!(crate::profile::credential(&data, &Mask, &pid_chat, &format!("{base}/other")).unwrap(), "");
        save_connection(&mut cfg, &data, &Mask, "Local Chat", &format!("{base}/alt"), "chat-completions", "local-model-1", None, None).unwrap();
        assert_eq!(crate::profile::credential(&data, &Mask, &pid_chat, base).unwrap(), "");
        save_connection(&mut cfg, &data, &Mask, "Local Chat", base, "chat-completions", "local-model-1", Some("saved-secret"), None).unwrap();

        let opts = crate::provider::options(&cfg, false);
        for label in ["local-model-1 · Local Chat", "local-model-1 · Local Resp", "claude-proxy-1 · Anthropic Proxy"] {
            assert!(opts.iter().any(|(l, _)| l == label), "{label}");
            let (p, m) = crate::provider::resolve(&cfg, label).unwrap();
            assert_eq!(crate::provider::label_for(&p, &m), label);
        }
        assert!(opts.iter().any(|(l, _)| l == "Sonnet 5.5"));

        let fake = Fake::new(|r| {
            if r.path.ends_with("/messages") {
                (200, reply(json!({"role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": "messages ok"}],
                    "usage": {"input_tokens": 7, "output_tokens": 4}})))
            } else if r.path.ends_with("/responses") {
                (200, reply(json!({"status": "completed", "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "responses ok"}]}],
                    "usage": {"input_tokens": 9, "output_tokens": 3}})))
            } else {
                (200, reply(json!({"choices": [{"message": {"content": "chat ok"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 6, "completion_tokens": 2}})))
            }
        });
        let msg = vec![json!({"role": "user", "content": [{"type": "text", "text": "ping"}]})];
        let key_data = data.clone();
        let keys: Keys = Arc::new(move |name, base| crate::profile::credential(&key_data, &Mask, name, base).unwrap_or_default());
        for (name, mid, expect) in [("Saved:Local Chat", "local-model-1", "chat ok"),
                                    ("Saved:Local Resp", "local-model-1", "responses ok"),
                                    ("Saved:Anthropic Proxy", "claude-proxy-1", "messages ok")] {
            let mut backend = Backend::new(name, Stop::new(), &cfg, Some(mid), keys.clone()).unwrap();
            backend.active.set_transport(fake.clone());
            let (parts, _, _) = backend.active.call(mid, &msg, &mut |_| {}, false).unwrap();
            assert_eq!(parts, vec![json!({"type": "text", "text": expect})], "{name}");
            if let Active::Alt(a) = &backend.active { assert_eq!(a.route, store::conn_name(name).unwrap()); } else { panic!("alternate") }
        }

        save_connection(&mut cfg, &data, &Mask, "Manual Box", "http://127.0.0.1:8124/fail/v1", "chat-completions", "manual-qwen-7b", Some("saved-secret"), None).unwrap();
        let label = "manual-qwen-7b · Manual Box";
        assert_eq!(crate::provider::label_for("Saved:Manual Box", "manual-qwen-7b"), label);
        assert_eq!(crate::provider::resolve(&cfg, label), Some(("Saved:Manual Box".into(), "manual-qwen-7b".into())));
        assert!(cfg["saved_connections"].get("Manual Box").is_some());
        assert!(!serde_json::to_string(&cfg).unwrap().contains("saved-secret"));
        assert!(keyfile(&data, "Manual Box").unwrap().exists());
        delete_connection(&mut cfg, &data, &Mask, "Manual Box").unwrap();
        assert!(cfg.get("saved_connections").and_then(|v| v.get("Manual Box")).is_none());
        assert!(!keyfile(&data, "Manual Box").unwrap().exists());
        let _ = fs::remove_dir_all(&data);
    }
}
