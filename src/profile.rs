//! The data folder beside the executable, as app.py and providers.py keep it: settings.json, one folder per project
//! holding project.json and its chats (*.jsonl), and each saved API key sealed to the Windows account (<provider>.dpapi).
use crate::*;
use std::{fs, io, path::{Path, PathBuf}, time::SystemTime};

pub fn rename_project(data:&Path,folder:&Path,raw:&str)->std::result::Result<(),String>{
    let name=sidebar::label(raw,80,false)?;
    let file=folder.join("project.json");
    if folder.parent()!=Some(data)||crate::guest::reparse(folder)||crate::guest::reparse(&file)||!file.is_file(){
        return Err("Choose an existing project in this app.".into())
    }
    let mut meta:V=serde_json::from_slice(&fs::read(&file).map_err(|e|e.to_string())?).map_err(|e|e.to_string())?;
    let fields=meta.as_object_mut().ok_or("Project metadata is not an object.")?;
    fields.insert("name".into(),json!(name));
    let tmp=file.with_extension("new");
    if crate::guest::reparse(&tmp){return Err("Project metadata staging file is not a regular file.".into())}
    atomic(&file,&meta).map_err(|e|e.to_string())
}

/// app.atomic: write path.with_suffix('.new'), then replace path with it.
pub fn atomic(path: &Path, value: &V) -> io::Result<()> {
    let tmp = path.with_extension("new");
    fs::write(&tmp, dumps(value))?;
    fs::rename(&tmp, path)
}
/// settings.json, or {} when there is none yet. A damaged file stops the app, as json.loads does in Python.
pub fn settings(data: &Path) -> std::result::Result<V, String> {
    let p = data.join("settings.json");
    if !p.exists() { return Ok(json!({})) }
    let raw = fs::read(&p).map_err(|e| e.to_string())?;
    serde_json::from_slice(&raw).map_err(|e| format!("settings.json: {e}"))
}
fn mtime(p: &Path) -> SystemTime { fs::metadata(p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH) }
fn newest_first(mut v: Vec<PathBuf>) -> Vec<PathBuf> {
    // Python's sort is stable; ties keep glob order, which is directory order. Sort by name first for a fixed order.
    v.sort();
    v.sort_by(|a, b| mtime(b).cmp(&mtime(a)));
    v
}
/// DATA.glob('*/project.json'), newest folder first. Folders whose name starts with a dot are left out.
pub fn projects(data: &Path) -> Vec<PathBuf> {
    let found = fs::read_dir(data).map(|rd| rd.flatten().map(|e| e.path())
        .filter(|p| !p.file_name().map_or(true, |n| n.to_string_lossy().starts_with('.')) && p.join("project.json").is_file()).collect()).unwrap_or_default();
    newest_first(found)
}
/// Every project on disk that is not archived.
pub fn active(data: &Path) -> Vec<PathBuf> { projects(data).into_iter().filter(|p| !archived(p)).collect() }
pub fn project_meta(p: &Path) -> V {
    match fs::read(p.join("project.json")).ok().and_then(|raw| serde_json::from_slice::<V>(&raw).ok()) { Some(v) if v.is_object() => v, _ => json!({}) }
}
pub fn project_name(p: &Path) -> String {
    let meta = project_meta(p);
    if truthy(&meta["name"]) { pystr(&meta["name"]) } else { p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
}
pub fn archived(p: &Path) -> bool { project_meta(p)["state"] == "archived" }
/// App.short: the title above the chat.
pub fn short(name: &str) -> String { cut(name, 18) + if clen(name) > 18 { "…" } else { "" } }
/// A new project folder with its record. Returns the folder.
pub fn create(data: &Path, name: &str) -> io::Result<PathBuf> {
    let folder = data.join(token_hex(10));
    fs::create_dir(&folder)?;
    atomic(&folder.join("project.json"), &json!({"name": name}))?;
    Ok(folder)
}
/// p.glob('*.jsonl'), newest first.
pub fn chats(folder: &Path) -> Vec<PathBuf> {
    let found = fs::read_dir(folder).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p.is_file()).collect()).unwrap_or_default();
    newest_first(found)
}
/// The sidebar name of one chat (app.chat_list): its first owner message, or why it has none.
pub fn chat_title(path: &Path) -> String {
    if !path.exists() { return "New session".into() }
    let Ok(raw) = fs::read(path) else { return "Damaged session".into() };
    for line in raw.split_inclusive(|b| *b == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else { return "Damaged session".into() };
        if line.starts_with("{\"kind\": \"cli_thread\"") {
            return match serde_json::from_str::<V>(line).ok().and_then(|v| v.get("prompt").and_then(|p| p.as_str().map(str::to_string))) {
                Some(p) => format!("CLI · {}", cut(&p.replace('\n', " "), 20)), None => "Damaged session".into() };
        }
        if line.contains("\"human\": true") {
            return match serde_json::from_str::<V>(line).ok().and_then(|v| strict_words(&v["value"]["content"])) {
                Some(w) => cut(&w.replace('\n', " "), 25), None => "Damaged session".into() };
        }
    }
    "New session".into()
}
/// session.words, failing where Python's would raise.
fn strict_words(parts: &V) -> Option<String> {
    let mut out = vec![];
    for p in parts.as_array()? {
        if p.get("type")? == "text" { out.push(p.get("text")?.as_str()?.to_string()) }
    }
    Some(out.join("\n"))
}

/// The Windows account's data protection (vault.py). The tests use a stand-in.
pub trait Seal: Send + Sync {
    fn protect(&self, data: &[u8]) -> io::Result<Vec<u8>>;
    fn unprotect(&self, data: &[u8]) -> io::Result<Vec<u8>>;
}
pub const SLOTS: [&str; 6] = ["Anthropic", "OpenAI", "Gemini", "Zen", "Custom", "Bedrock"];
pub fn keyfile(data: &Path, name: &str) -> std::result::Result<PathBuf, String> {
    if crate::features::present("provider_store") && crate::store::is_saved(name) { return crate::store::keyfile(data, &crate::store::conn_name(name)?) }
    if !SLOTS.contains(&name) { return Err("Provider has no API key slot.".into()) }
    Ok(data.join(format!("{}.dpapi", name.to_lowercase())))
}
/// catalog.validate_key
pub fn validate_key(key: &str) -> std::result::Result<(), String> {
    if key.is_empty() || !key.bytes().all(|b| (0x21..0x7f).contains(&b)) || key.len() > 8192 { return Err("Enter a valid API key without spaces.".into()) }
    Ok(())
}
/// providers.credential: the saved key, or '' when there is none. A Custom or saved key is only given for the address it was saved with.
pub fn credential(data: &Path, seal: &dyn Seal, name: &str, base: &str) -> std::result::Result<String, String> {
    if name == "Claude Code" || name == "Codex" { return Ok(String::new()) }
    if crate::features::present("provider_store") && crate::store::is_saved(name) {
        return Ok(crate::store::credential(data, seal, &crate::store::conn_name(name)?, base));
    }
    let path = keyfile(data, name)?;
    if !path.exists() { return Ok(String::new()) }
    let raw = fs::read(&path).map_err(|e| e.to_string())?;
    let plain = seal.unprotect(&raw).map_err(|e| e.to_string())?;
    let content = String::from_utf8(plain).map_err(|e| e.to_string())?;
    // Earlier builds of this app kept the region beside a Bedrock key.
    if name == "Bedrock" { return Ok(serde_json::from_str::<V>(&content).ok().and_then(|v| v["key"].as_str().map(String::from)).unwrap_or(content)) }
    if name != "Custom" { return Ok(content) }
    let saved: V = serde_json::from_str(&content).map_err(|e| e.to_string())?;
    let (Some(b), Some(k)) = (saved.get("base"), saved.get("key")) else { return Err("'base'".into()) };
    Ok(if *b == V::String(crate::catalog::base_url(base)?) { pystr(k) } else { String::new() })
}
/// providers.set_credential: seal and save a key, or remove the saved one when key is empty.
pub fn set_credential(data: &Path, seal: &dyn Seal, name: &str, key: &str, base: &str) -> std::result::Result<(), String> {
    if crate::features::present("provider_store") && crate::store::is_saved(name) {
        return crate::store::set_credential(data, seal, &crate::store::conn_name(name)?, key, base);
    }
    let path = keyfile(data, name)?;
    if !key.is_empty() {
        validate_key(key)?;
        let content = if name == "Custom" { dumps_ascii(&json!({"base": crate::catalog::base_url(base)?, "key": key})) } else { key.to_string() };
        let tmp = path.with_extension("new");
        fs::write(&tmp, seal.protect(content.as_bytes()).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    } else if path.exists() { fs::remove_file(&path).map_err(|e| e.to_string())? }
    Ok(())
}
