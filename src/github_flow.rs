//! github_flow.py: optional host-only GitHub branch and pull request workflow.
//! Uses gitrelay's remote and credential read-only, so the relay stays fetch and pull only. Credentials stay on the host:
//! workspace branches cross as git bundle bytes, pushing runs from a disposable host bare repository (never forced),
//! and pull request and merge actions are for the owner at the desktop only.
use crate::catalog::{self, Dest, Net};
use crate::{clen, cut, dumps_ascii, dumps_indent, json, py_repr, py_space, py_split, py_splitlines, py_strip, pystr, s, sorted_keys, truthy, Stop, V};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const FILE: &str = "github_flow.json";
pub const API_BASE: &str = "https://api.github.com";
pub const BUNDLE_LIMIT: usize = 64 * 1024 * 1024;
const PROTECTED: [&str; 6] = ["main", "master", "trunk", "release", "production", "prod"];
const STATE_KEYS: [&str; 9] = ["repo", "branch", "base", "head_sha", "pr_number", "pr_url", "checked_at", "checks_ok", "reviews_ok"];
const BAD_BRANCH: [&str; 11] = ["..", "@{", "//", "\\", ":", "~", "^", "?", "*", "[", "\x7f"];
pub const HELP: &str = "gh [status] · gh pull <branch> · gh branch <name> <base> · gh diff [base] · gh commit <msg> · gh push <branch> <base> [--confirm <sha>] · gh pr create <head> <base> <title> [| <body>] · gh pr inspect <n> · gh pr merge <n> <sha> --confirm";
const OK: &[u16] = &[200, 201];
const MIB2: u64 = 2 * 1024 * 1024;

/// FlowError as its text: a workflow, policy or GitHub API refusal. Every refusal leaves things as they were.
pub type Flow<T> = Result<T, String>;
type Map = serde_json::Map<String, V>;

fn word(c: char) -> bool { c.is_alphanumeric() || c == '_' }
fn starts(t: &[char], at: usize, lit: &str) -> bool { lit.chars().enumerate().all(|(i, l)| t.get(at + i).is_some_and(|c| c.to_ascii_lowercase() == l)) }
/// (?i)(authorization\s*[:=]\s*)(?:basic|bearer|token)\s+\S+ at `at`: where the kept part ends and where the match ends.
fn header(t: &[char], at: usize) -> Option<(usize, usize)> {
    if !starts(t, at, "authorization") { return None }
    let space = |mut i: usize| { while t.get(i).is_some_and(|c| py_space(*c)) { i += 1 } i };
    let mut i = space(at + 13);
    if !matches!(t.get(i), Some(':' | '=')) { return None }
    i = space(i + 1);
    let keep = i;
    let kind = ["basic", "bearer", "token"].into_iter().find(|k| starts(t, i, k))?;
    i += kind.len();
    let from = space(i);
    if from == i { return None }
    let mut end = from;
    while t.get(end).is_some_and(|c| !py_space(*c)) { end += 1 }
    (end > from).then_some((keep, end))
}
/// (?i)\b(gh[pousr]_[A-Za-z0-9_]+|github_pat_[A-Za-z0-9_]+)\b at `at`: where the match ends.
fn token(t: &[char], at: usize) -> Option<usize> {
    if at > 0 && word(t[at - 1]) { return None }
    let run = |from: usize| {
        let mut i = from;
        while t.get(i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_') { i += 1 }
        (i > from && !t.get(i).is_some_and(|c| word(*c))).then_some(i)
    };
    if starts(t, at, "gh") && t.get(at + 2).is_some_and(|c| "pousr".contains(c.to_ascii_lowercase())) && t.get(at + 3) == Some(&'_') {
        if let Some(end) = run(at + 4) { return Some(end) }
    }
    if starts(t, at, "github_pat_") { return run(at + 11) }
    None
}
/// _redact: the given secrets, any Authorization value and anything shaped like a GitHub token, replaced.
pub fn redact(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets { if !secret.is_empty() { out = out.replace(secret, "[REDACTED]") } }
    let t: Vec<char> = out.chars().collect();
    let (mut kept, mut i) = (String::new(), 0);
    while i < t.len() {
        match header(&t, i) { Some((keep, end)) => { kept.extend(&t[i..keep]); kept += "[REDACTED]"; i = end } None => { kept.push(t[i]); i += 1 } }
    }
    let t: Vec<char> = kept.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < t.len() {
        match token(&t, i) { Some(end) => { out += "[REDACTED]"; i = end } None => { out.push(t[i]); i += 1 } }
    }
    out
}

fn segment(t: &str) -> bool { let b = t.as_bytes(); !b.is_empty() && b.len() <= 100 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(c)) }
fn sha(t: &str) -> bool { t.len() == 40 && t.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) }

#[derive(Clone, Debug, PartialEq)]
pub struct Repo { pub url: String, pub owner: String, pub repo: String, pub slug: String }
/// Validate an owner-connected https://github.com/<owner>/<repo> address.
pub fn parse_repo(url: &str, expected: Option<&str>) -> Flow<Repo> {
    if py_strip(url).is_empty() { return Err("No GitHub repository is connected for this project.".into()) }
    let norm = crate::gitrelay::remote(url)?;
    let rest = norm.strip_prefix("https://").unwrap_or(&norm);
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if host != "github.com" || parts.len() != 2 { return Err("Only https://github.com/<owner>/<repo> repositories are supported.".into()) }
    let (owner, repo) = (parts[0], parts[1].strip_suffix(".git").unwrap_or(parts[1]));
    if !segment(owner) || !segment(repo) || owner.ends_with('.') || repo.ends_with('.') { return Err("Invalid GitHub owner or repository name.".into()) }
    let info = Repo { url: norm.clone(), owner: owner.into(), repo: repo.into(), slug: format!("{owner}/{repo}") };
    if let Some(expected) = expected {
        let exp = py_strip(expected);
        let slug = if exp.contains('/') && !exp.contains("://") { exp.to_string() } else { parse_repo(exp, None)?.slug };
        if info.slug.to_lowercase() != slug.to_lowercase() { return Err(format!("Repository mismatch: expected {slug}, got {}.", info.slug)) }
    }
    Ok(info)
}
pub fn check_branch<'a>(name: &'a str, label: &str) -> Flow<&'a str> {
    if name.is_empty() || clen(name) > 120 || name.starts_with(['-', '+', '/', '.']) || name.ends_with(['/', '.']) || name.ends_with(".lock")
        || name.chars().any(|c| c as u32 <= 32) || BAD_BRANCH.iter().any(|t| name.contains(t)) {
        return Err(format!("Invalid {label} name: {}.", py_repr(name)));
    }
    Ok(name)
}
pub fn check_api_base(api_base: &str) -> Flow<Dest> {
    let text = py_strip(if api_base.is_empty() { API_BASE } else { api_base }).trim_end_matches('/');
    let bad = || "Invalid GitHub API base URL.".to_string();
    let u = catalog::urlsplit(text).map_err(|_| bad())?;
    let after = text.split_once("//").map_or("", |x| x.1);
    let netloc = &after[..after.find(['/', '?', '#']).unwrap_or(after.len())];
    let tail = &after[netloc.len()..];
    let (rest, fragment) = tail.split_once('#').unwrap_or((tail, ""));
    let query = rest.split_once('?').map_or("", |x| x.1);
    let signed = netloc.rsplit_once('@').is_some_and(|(info, _)| info.split_once(':').map_or(!info.is_empty(), |(user, pass)| !user.is_empty() || !pass.is_empty()));
    let host = u.host.clone().unwrap_or_default();
    if host.is_empty() || signed || !query.is_empty() || !fragment.is_empty() { return Err(bad()) }
    let https = u.scheme == "https";
    if !https && !(u.scheme == "http" && ["127.0.0.1", "localhost", "::1"].contains(&host.as_str())) { return Err("GitHub API base URL must use https outside loopback.".into()) }
    Ok(Dest { https, host, port: u.port.filter(|p| *p != 0).unwrap_or(if https { 443 } else { 80 }), path: u.path })
}

fn os_name(e: &std::io::Error) -> &'static str {
    match e.kind() { std::io::ErrorKind::NotFound => "FileNotFoundError", std::io::ErrorKind::PermissionDenied => "PermissionError", _ => "OSError" }
}
fn collect(r: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || { let mut b = vec![]; if let Some(mut r) = r { let _ = r.read_to_end(&mut b); } b })
}
/// The process _host_git runs: Git on the host, never prompting. A sign-in goes in the environment, scoped to one repository, and never in the arguments.
pub fn git_command(args: &[&str], cwd: Option<&Path>, auth: Option<&str>, scope: Option<&str>) -> Flow<Command> {
    let exe = crate::gitrelay::which("git").ok_or("Git is not installed on the host.")?;
    let mut c = Command::new(exe);
    crate::guest::hidden(&mut c).env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never");
    if let (Some(auth), Some(scope)) = (auth.filter(|a| !a.is_empty()), scope.filter(|x| !x.is_empty())) {
        c.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", format!("http.{scope}.extraHeader")).env("GIT_CONFIG_VALUE_0", format!("Authorization: {auth}"));
    }
    if let Some(d) = cwd { c.arg("-C").arg(d); }
    c.args(args);
    Ok(c)
}
/// _host_git: (exit code, stdout, stderr), both redacted.
pub fn host_git(args: &[&str], cwd: Option<&Path>, auth: Option<&str>, scope: Option<&str>, timeout: u64) -> Flow<(i32, String, String)> {
    let secrets: Vec<&str> = match (auth.filter(|a| !a.is_empty()), scope.filter(|x| !x.is_empty())) { (Some(a), Some(_)) => vec![a], _ => vec![] };
    let mut c = git_command(args, cwd, auth, scope)?;
    let failed = |name: &str| redact(&format!("Git command failed: {name}"), &secrets);
    let mut p = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| failed(os_name(&e)))?;
    let (out, err) = (collect(p.stdout.take()), collect(p.stderr.take()));
    let until = Instant::now() + Duration::from_secs(timeout);
    let status = loop {
        match p.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            other => { let _ = p.kill(); let _ = p.wait(); return Err(failed(match &other { Err(e) => os_name(e), _ => "TimeoutExpired" })) }
        }
    };
    let text = |h: std::thread::JoinHandle<Vec<u8>>| redact(&String::from_utf8_lossy(&h.join().unwrap_or_default()), &secrets);
    Ok((crate::guest::code(status), text(out), text(err)))
}
fn host_ok(args: &[&str], prefix: &str, cwd: Option<&Path>, auth: Option<&str>, scope: Option<&str>) -> Flow<String> {
    let (rc, out, err) = host_git(args, cwd, auth, scope, 60)?;
    if rc != 0 { return Err(format!("{prefix}: {}", cut(py_strip(if err.is_empty() { &out } else { &err }), 300))) }
    Ok(out)
}

pub fn load_state(folder: &Path) -> Map {
    let Ok(raw) = std::fs::read(folder.join(FILE)) else { return Map::new() };
    match std::str::from_utf8(&raw).ok().and_then(|t| serde_json::from_str::<V>(t).ok()) {
        Some(V::Object(m)) => STATE_KEYS.iter().filter_map(|k| m.get(*k).map(|v| (k.to_string(), v.clone()))).collect(),
        _ => Map::new(),
    }
}
/// Only the known, non-secret keys are ever written.
pub fn save_state(folder: &Path, updates: &V) -> Flow<Map> {
    let mut cur = load_state(folder);
    for k in STATE_KEYS { if let Some(v) = updates.get(k) { cur.insert(k.into(), v.clone()); } }
    let (path, tmp) = (folder.join(FILE), folder.join(format!("{FILE}.new")));
    crate::write_text(&tmp, &(dumps_indent(&sorted_keys(&V::Object(cur.clone())), 2) + "\n")).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| e.to_string())?;
    Ok(cur)
}

/// shlex.split: POSIX words, quotes and backslashes. Err is the ValueError's text.
pub fn shlex_split(text: &str) -> Result<Vec<String>, &'static str> {
    let (mut out, mut tok, mut quoted) = (vec![], String::new(), false);
    let mut it = text.chars();
    while let Some(c) = it.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => { if !tok.is_empty() || quoted { out.push(std::mem::take(&mut tok)) } quoted = false }
            '\\' => tok.push(it.next().ok_or("No escaped character")?),
            '\'' => { quoted = true; loop { match it.next() { None => return Err("No closing quotation"), Some('\'') => break, Some(x) => tok.push(x) } } }
            '"' => {
                quoted = true;
                loop {
                    match it.next() {
                        None => return Err("No closing quotation"),
                        Some('"') => break,
                        // Inside double quotes only the quote and the backslash can be escaped.
                        Some('\\') => { let x = it.next().ok_or("No escaped character")?; if x != '\\' && x != '"' { tok.push('\\') } tok.push(x) }
                        Some(x) => tok.push(x),
                    }
                }
            }
            x => tok.push(x),
        }
    }
    if !tok.is_empty() || quoted { out.push(tok) }
    Ok(out)
}
/// base64.b64decode as Python reads a sign-in: characters outside the alphabet are skipped.
fn unb64(t: &str) -> Vec<u8> {
    let (mut out, mut acc, mut bits) = (vec![], 0u32, 0u32);
    for c in t.bytes() {
        let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, b'=' => break, _ => continue };
        acc = acc << 6 | v as u32; bits += 6;
        if bits >= 8 { bits -= 8; out.push((acc >> bits) as u8); acc &= (1 << bits) - 1 }
    }
    out
}

/// What a project's VM gives the workflow. The sign-in is never passed to it.
pub trait Guestspace: Send + Sync {
    /// The repository this VM is set to fetch from.
    fn git(&self) -> String;
    /// Machine.execute: one script in the guest, (output, exit code).
    fn execute(&self, script: &str, limit: u64, stop: &Stop) -> crate::Result<(String, i32)>;
    /// One branch as git bundle bytes: whole, or as the output of a process still running.
    fn bundle(&self, branch: &str) -> Flow<Bundle>;
}
pub enum Bundle { Bytes(Vec<u8>), Stream(Child) }
#[derive(Clone)]
pub enum Workspace { None, Folder(PathBuf), Guest(Arc<dyn Guestspace>) }

/// What admin and GitHubFlow take besides the folder and the repository. The app sets the connected address and the workspace; the rest is for tests.
#[derive(Clone)]
pub struct Setup {
    pub connected_url: Option<String>, pub workspace: Workspace, pub default_base: String, pub actor: String, pub api_base: String, pub push_remote: Option<PathBuf>,
    pub token: Option<fn(&str) -> String>, pub git_auth: Option<fn(&str) -> Option<String>>,
    /// gitrelay.credential: the Windows Git sign-in.
    pub sign_in: fn(&str) -> Option<String>,
    pub net: Net,
}
impl Default for Setup {
    fn default() -> Setup {
        Setup { connected_url: None, workspace: Workspace::None, default_base: String::new(), actor: "owner".into(), api_base: API_BASE.into(), push_remote: None,
                token: None, git_auth: None, sign_in: crate::gitrelay::credential, net: Net::default() }
    }
}
#[derive(Default, Clone, Copy)]
pub struct Push<'a> { pub force: bool, pub force_with_lease: bool, pub refspec: Option<&'a str>, pub expected_head_sha: Option<&'a str> }

struct Temp(PathBuf);
impl Temp {
    fn new() -> Flow<Temp> {
        let p = std::env::temp_dir().join(format!("fh-gh-{}", crate::token_hex(8)));
        std::fs::create_dir(&p).map_err(|e| e.to_string())?;
        Ok(Temp(p))
    }
}
impl Drop for Temp { fn drop(&mut self) { sweep(&self.0) } }
/// TemporaryDirectory's cleanup. Git marks its object files read-only, which Windows may refuse to delete as they are.
pub fn sweep(dir: &Path) {
    if std::fs::remove_dir_all(dir).is_ok() { return }
    #[cfg(windows)]
    {
        fn open(p: &Path) {
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                let q = e.path();
                if q.is_dir() { open(&q) } else if let Ok(m) = q.metadata() { let mut perm = m.permissions(); perm.set_readonly(false); let _ = std::fs::set_permissions(&q, perm); }
            }
        }
        open(dir);
    }
    let _ = std::fs::remove_dir_all(dir);
}
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) { a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase() } else { a == b }
}
/// The guest's bundle as it arrives: at most BUNDLE_LIMIT bytes, within two minutes, from a process that then exits cleanly.
fn stream(mut p: Child, dest: &Path) -> Flow<()> {
    let (stdout, errs) = (p.stdout.take(), collect(p.stderr.take()));
    let file = dest.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let copy = || -> Flow<()> {
            let mut out = stdout.ok_or("Failed to export branch bundle: no output.")?;
            let mut f = std::fs::File::create(&file).map_err(|e| e.to_string())?;
            let (mut buf, mut total) = (vec![0u8; 65536], 0usize);
            loop {
                let n = out.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 { return Ok(()) }
                total += n;
                if total > BUNDLE_LIMIT { return Err("Git bundle exceeds size limit.".into()) }
                f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
        };
        let _ = tx.send(copy());
    });
    let read = match rx.recv_timeout(Duration::from_secs(120)) { Ok(r) => r, Err(_) => { let _ = p.kill(); rx.recv().unwrap_or(Ok(())) } };
    let until = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if read.is_err() { break None }
        match p.try_wait() { Ok(Some(st)) => break Some(st), Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)), _ => break None }
    };
    if status.is_none() { let _ = p.kill(); let _ = p.wait(); }
    read?;
    if status.is_some_and(|st| st.success()) { return Ok(()) }
    Err(format!("Failed to export branch bundle: {}", cut(&redact(py_strip(&String::from_utf8_lossy(&errs.join().unwrap_or_default())), &[]), 200)))
}

fn odd<T>() -> Flow<T> { Err("GitHub returned a reply in a form this workflow does not accept.".into()) }
/// d.get(k, default) where Python needs d to be a dict.
fn get_or(d: &V, k: &str, default: V) -> Flow<V> { match d { V::Object(m) => Ok(m.get(k).cloned().unwrap_or(default)), _ => odd() } }
fn get(d: &V, k: &str) -> Flow<V> { get_or(d, k, V::Null) }
/// x or {}
fn or_empty(v: V) -> V { if truthy(&v) { v } else { json!({}) } }
/// A list to walk, or [] for anything falsy.
fn list(v: V) -> Flow<Vec<V>> { match v { V::Array(a) => Ok(a), other if !truthy(&other) => Ok(vec![]), _ => odd() } }
fn text(v: &V) -> Flow<&str> { v.as_str().map_or_else(odd, Ok) }
fn repr(v: &V) -> String { match v { V::String(t) => py_repr(t), other => pystr(other) } }

/// Host-only GitHub branch, non-force push, pull request and owner-confirmed merge.
pub struct GitHubFlow {
    folder: PathBuf, pub repo: Repo, workspace: Workspace, push_remote: Option<PathBuf>, api: Dest,
    token: Option<fn(&str) -> String>, git_auth: Option<fn(&str) -> Option<String>>, sign_in: fn(&str) -> Option<String>, stop: Stop, net: Net,
}
impl GitHubFlow {
    pub fn new(folder: &Path, repo_url: &str, setup: &Setup) -> Flow<GitHubFlow> {
        Ok(GitHubFlow { folder: folder.into(), repo: parse_repo(repo_url, setup.connected_url.as_deref())?, workspace: setup.workspace.clone(),
            push_remote: setup.push_remote.as_deref().map(crate::resolve), api: check_api_base(&setup.api_base)?, token: setup.token, git_auth: setup.git_auth,
            sign_in: setup.sign_in, stop: Stop::new(), net: setup.net.clone() })
    }
    fn save(&self, mut updates: V) -> Flow<()> { updates["repo"] = json!(self.repo.slug); save_state(&self.folder, &updates).map(|_| ()) }
    fn ws_git(&self, args: &[&str]) -> Flow<(i32, String, String)> {
        match &self.workspace {
            Workspace::None => Err("No workspace is attached to this workflow.".into()),
            Workspace::Folder(d) => host_git(args, Some(d), None, None, 60),
            Workspace::Guest(g) => {
                let script = format!("git {}", args.iter().map(|a| crate::guest::shlex_quote(a)).collect::<Vec<_>>().join(" "));
                let (out, rc) = g.execute(&script, 60, &self.stop).map_err(|e| e.msg())?;
                Ok((rc, out, String::new()))
            }
        }
    }
    fn ws_ok(&self, args: &[&str]) -> Flow<String> {
        let (rc, out, err) = self.ws_git(args)?;
        if rc != 0 {
            let said = if !err.is_empty() { err } else if !out.is_empty() { out } else { format!("git {} failed (exit {rc})", args[0]) };
            return Err(cut(py_strip(&said), 400));
        }
        Ok(out)
    }
    fn has(&self, args: &[&str]) -> Flow<bool> { Ok(self.ws_git(args)?.0 == 0) }
    fn verify_remote(&self, remote: &str) -> Flow<()> {
        if let Workspace::Guest(g) = &self.workspace { parse_repo(&g.git(), Some(&self.repo.url))?; }
        let origin = self.ws_ok(&["remote", "get-url", remote])?;
        let mut origin = py_strip(&origin).to_string();
        // The guest's Git shows the relay's address in the place of the connected one, because it is told to go there instead.
        if let Workspace::Guest(g) = &self.workspace { origin = crate::gitrelay::behind(&g.git(), &origin) }
        match &self.push_remote {
            None => { parse_repo(&origin, Some(&self.repo.url))?; }
            Some(want) => if !same_path(&crate::resolve(Path::new(&origin)), want) { return Err("Workspace remote does not match the configured repository.".into()) },
        }
        Ok(())
    }
    fn require_clean(&self) -> Flow<()> {
        if !py_strip(&self.ws_ok(&["status", "--porcelain"])?).is_empty() { return Err("Workspace has uncommitted changes; clean or commit before continuing.".into()) }
        Ok(())
    }
    fn head(&self) -> Flow<String> { Ok(py_strip(&self.ws_ok(&["rev-parse", "HEAD"])?).to_string()) }
    fn export_bundle(&self, branch: &str, dest: &Path) -> Flow<()> {
        match &self.workspace {
            Workspace::None => Err("No workspace is attached to this workflow.".into()),
            Workspace::Folder(_) => self.ws_ok(&["bundle", "create", &dest.display().to_string(), &format!("refs/heads/{branch}")]).map(|_| ()),
            Workspace::Guest(g) => match g.bundle(branch)? {
                Bundle::Bytes(data) => {
                    if data.len() > BUNDLE_LIMIT { return Err("Invalid or oversized git bundle from workspace.".into()) }
                    std::fs::write(dest, data).map_err(|e| e.to_string())
                }
                Bundle::Stream(p) => stream(p, dest),
            },
        }
    }
    fn auth(&self) -> Flow<(Option<String>, Option<String>)> {
        if self.push_remote.is_some() { return Ok((None, None)) }
        let auth = match self.git_auth { Some(f) => f(&self.repo.url), None => (self.sign_in)(&self.repo.url) };
        let auth = auth.filter(|a| !a.is_empty()).ok_or("No Windows Git sign-in was found for this repository.")?;
        Ok((Some(auth), Some(format!("https://github.com/{}", self.repo.slug))))
    }
    fn api_token(&self) -> Flow<String> {
        let tok = match self.token {
            Some(f) => f(&self.repo.url),
            None => {
                let raw = (self.sign_in)(&self.repo.url).unwrap_or_default();
                if raw.get(..6).is_some_and(|h| h.eq_ignore_ascii_case("basic ")) {
                    let pair = String::from_utf8_lossy(&unb64(&raw[6..])).into_owned();
                    pair.split_once(':').map_or(String::new(), |x| x.1.to_string())
                } else { String::new() }
            }
        };
        let mut tok = py_strip(&tok).to_string();
        if tok.get(..7).is_some_and(|h| h.eq_ignore_ascii_case("bearer ")) { tok = py_strip(&tok[7..]).to_string() }
        if tok.is_empty() || tok.contains(['\r', '\n', '\0']) { return Err("No GitHub credential was found for this repository.".into()) }
        Ok(tok)
    }
    pub fn fetch_pull(&self, branch: &str) -> Flow<V> {
        check_branch(branch, "branch")?; self.verify_remote("origin")?; self.require_clean()?;
        self.ws_ok(&["fetch", "--prune", "origin", branch])?;
        if self.has(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])? { self.ws_ok(&["checkout", branch])?; }
        else { self.ws_ok(&["checkout", "-b", branch, "--track", &format!("origin/{branch}")])?; }
        self.ws_ok(&["pull", "--ff-only", "origin", branch])?;
        let sha = self.head()?;
        self.save(json!({"branch": branch, "head_sha": sha}))?;
        Ok(json!({"repo": self.repo.slug, "branch": branch, "head_sha": sha}))
    }
    pub fn create_branch(&self, branch: &str, base: &str) -> Flow<V> {
        check_branch(branch, "branch")?; check_branch(base, "base branch")?;
        if branch == base { return Err("New branch must differ from base branch.".into()) }
        self.verify_remote("origin")?; self.require_clean()?;
        let mut base_ref = None;
        for c in [format!("refs/remotes/origin/{base}"), format!("refs/heads/{base}")] { if self.has(&["rev-parse", "--verify", "--quiet", &c])? { base_ref = Some(c); break } }
        let Some(base_ref) = base_ref else { return Err(format!("Base branch {} does not exist.", py_repr(base))) };
        if self.has(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])? { return Err(format!("Branch {} already exists.", py_repr(branch))) }
        self.ws_ok(&["checkout", "-b", branch, &base_ref])?;
        let sha = self.head()?;
        self.save(json!({"branch": branch, "base": base, "head_sha": sha}))?;
        Ok(json!({"repo": self.repo.slug, "branch": branch, "base": base, "head_sha": sha}))
    }
    pub fn diff_summary(&self, base: Option<&str>) -> Flow<V> {
        self.verify_remote("origin")?;
        let (branch, sha) = (py_strip(&self.ws_ok(&["rev-parse", "--abbrev-ref", "HEAD"])?).to_string(), self.head()?);
        let listed = self.ws_ok(&["status", "--porcelain"])?;
        let status: Vec<&str> = py_splitlines(&listed).into_iter().filter(|l| !py_strip(l).is_empty()).collect();
        let files: Vec<String> = status.iter().map(|l| py_strip(&l.chars().skip(3).collect::<String>()).to_string()).collect();
        let mut out = json!({"repo": self.repo.slug, "branch": branch, "head_sha": sha, "dirty": !status.is_empty(), "status": status,
                             "stat": py_strip(&self.ws_ok(&["diff", "--stat", "HEAD"])?), "files": files});
        if let Some(base) = base.filter(|b| !b.is_empty()) {
            check_branch(base, "base branch")?;
            let mut found = base.to_string();
            for c in [format!("refs/heads/{base}"), format!("refs/remotes/origin/{base}")] { if self.has(&["rev-parse", "--verify", "--quiet", &c])? { found = c; break } }
            out["base_diff"] = json!(py_strip(&self.ws_ok(&["diff", "--stat", &format!("{found}...HEAD")])?));
        }
        Ok(out)
    }
    pub fn stage_and_commit(&self, message: &str, paths: &[&str]) -> Flow<V> {
        if py_strip(message).is_empty() || message.contains('\0') { return Err("Commit message must be non-empty text.".into()) }
        self.verify_remote("origin")?;
        if paths.is_empty() { self.ws_ok(&["add", "-A"])?; } else {
            for p in paths {
                if p.is_empty() || p.starts_with(['-', '/']) || Path::new(p).components().any(|c| c == std::path::Component::ParentDir) || p.contains('\0') {
                    return Err(format!("Invalid path to stage: {}.", py_repr(p)));
                }
            }
            let mut argv = vec!["add", "--"];
            argv.extend_from_slice(paths);
            self.ws_ok(&argv)?;
        }
        let listed = self.ws_ok(&["diff", "--cached", "--name-only"])?;
        let staged: Vec<&str> = py_splitlines(&listed).into_iter().filter(|l| !py_strip(l).is_empty()).collect();
        if staged.is_empty() { return Err("Nothing staged to commit.".into()) }
        self.ws_ok(&["commit", "-m", py_strip(message)])?;
        let (branch, sha) = (py_strip(&self.ws_ok(&["rev-parse", "--abbrev-ref", "HEAD"])?).to_string(), self.head()?);
        self.save(json!({"branch": branch, "head_sha": sha}))?;
        Ok(json!({"repo": self.repo.slug, "branch": branch, "head_sha": sha, "files": staged, "message": py_strip(message)}))
    }
    fn stage_push(&self, branch: &str, base: &str, how: Push, publish: bool) -> Flow<V> {
        if how.force || how.force_with_lease { return Err("Force push is not allowed.".into()) }
        if let Some(r) = how.refspec {
            if r.starts_with('+') || r.contains(":+") || r.contains("--force") { return Err("Force refspec is not allowed.".into()) }
            if r != branch && r != format!("refs/heads/{branch}:refs/heads/{branch}") { return Err("Explicit non-force branch refspec required.".into()) }
        }
        if how.expected_head_sha.is_some_and(|x| !sha(x)) { return Err("Expected 40-hex branch head SHA is required.".into()) }
        check_branch(branch, "branch")?; check_branch(base, "base branch")?;
        if PROTECTED.contains(&branch.to_lowercase().as_str()) || branch == base { return Err(format!("Direct push to protected or base branch {} is refused.", py_repr(branch))) }
        self.verify_remote("origin")?; self.require_clean()?;
        let target = match &self.push_remote { Some(p) => p.display().to_string(), None => self.repo.url.clone() };
        let (auth, scope) = self.auth()?;
        let (auth, scope) = (auth.as_deref(), scope.as_deref());
        let tmp = Temp::new()?;
        let (bundle, stage) = (tmp.0.join("branch.bundle"), tmp.0.join("stage.git"));
        let (bundle_s, stage_s) = (bundle.display().to_string(), stage.display().to_string());
        let (here, own) = (Some(stage.as_path()), format!("refs/heads/{branch}:refs/heads/{branch}"));
        self.export_bundle(branch, &bundle)?;
        host_ok(&["init", "--bare", &stage_s], "Could not stage branch bundle", None, None, None)?;
        host_ok(&["bundle", "verify", &bundle_s], "Invalid branch bundle", here, None, None)?;
        host_ok(&["fetch", &bundle_s, &own], "Invalid branch bundle", here, None, None)?;
        let listed = host_ok(&["ls-remote", "--heads", &target, base, branch], "Could not read remote refs", here, auth, scope)?;
        let refs: Vec<&str> = py_splitlines(&listed).into_iter().filter_map(|l| { let p = py_split(l); (p.len() == 2).then(|| p[1]) }).collect();
        if !refs.contains(&format!("refs/heads/{base}").as_str()) { return Err(format!("Base branch {} does not exist on remote.", py_repr(base))) }
        host_ok(&["fetch", &target, &format!("refs/heads/{base}:refs/remotes/origin/{base}")], "Could not fetch base branch", here, auth, scope)?;
        let head = py_strip(&host_ok(&["rev-parse", &format!("refs/heads/{branch}")], "Could not read branch head", here, None, None)?).to_string();
        if let Some(want) = how.expected_head_sha { if head != want { return Err(format!("Branch head SHA changed ({} -> {}).", cut(want, 8), cut(&head, 8))) } }
        if refs.contains(&format!("refs/heads/{branch}").as_str()) {
            host_ok(&["fetch", &target, &format!("refs/heads/{branch}:refs/remotes/origin/{branch}")], "Could not fetch remote branch", here, auth, scope)?;
            if host_git(&["merge-base", "--is-ancestor", &format!("refs/remotes/origin/{branch}"), &format!("refs/heads/{branch}")], here, None, None, 60)?.0 != 0 {
                return Err("Non-fast-forward push refused; force push is not allowed.".into());
            }
        }
        let log = host_git(&["log", "--format=%H%x00%s", &format!("refs/remotes/origin/{base}..refs/heads/{branch}")], here, None, None, 60)?.1;
        let commits: Vec<V> = py_splitlines(&log).into_iter().filter_map(|l| l.split_once('\0')).map(|(a, b)| json!({"sha": a, "subject": b})).collect();
        let changed = host_git(&["diff", "--name-only", &format!("refs/remotes/origin/{base}...refs/heads/{branch}")], here, None, None, 60)?.1;
        let files: Vec<&str> = py_splitlines(&changed).into_iter().filter(|f| !py_strip(f).is_empty()).collect();
        let mut preview = json!({"repo": self.repo.slug, "branch": branch, "base": base, "head_sha": head, "commits": commits, "files": files, "pushed": false});
        if publish {
            host_ok(&["push", &target, &own], "Push refused by remote", here, auth, scope)?;
            preview["pushed"] = json!(true);
            self.save(json!({"branch": branch, "base": base, "head_sha": head}))?;
        }
        Ok(preview)
    }
    pub fn push_preview(&self, branch: &str, base: &str, how: Push) -> Flow<V> { self.stage_push(branch, base, how, false) }
    pub fn push(&self, branch: &str, base: &str, how: Push) -> Flow<V> { self.stage_push(branch, base, how, true) }
    fn api(&self, method: &str, path: &str, body: Option<&V>, ok: &[u16]) -> Flow<(u16, V)> {
        let token = self.api_token()?;
        let auth = format!("Bearer {token}");
        let payload = body.map(|b| dumps_ascii(b).into_bytes()).unwrap_or_default();
        let mut headers = vec![("Accept", "application/vnd.github+json"), ("X-GitHub-Api-Version", "2022-11-28"), ("User-Agent", "FreeHand"), ("Authorization", auth.as_str())];
        if body.is_some() { headers.push(("Content-Type", "application/json")) }
        let got = self.net.send(method, &self.api, &format!("{}{path}", self.api.path), &headers, &payload, Duration::from_secs(30), MIB2, MIB2, &Stop::new())
            .map_err(|e| redact(&format!("GitHub API request failed: {}", catalog::py_name(&e)), &[token.as_str()]))?;
        let data = std::str::from_utf8(&got.body).ok().filter(|t| !t.is_empty()).and_then(|t| serde_json::from_str::<V>(t).ok()).unwrap_or_else(|| json!({}));
        if !ok.contains(&got.status) {
            let msg = data.get("message").filter(|m| truthy(m)).map_or(String::new(), |m| format!(": {}", pystr(m)));
            return Err(redact(&format!("GitHub API HTTP {}{msg}", got.status), &[token.as_str()]));
        }
        Ok((got.status, data))
    }
    pub fn create_pr(&self, head: &str, base: &str, title: &str, body: &str, draft: bool, auto_merge: bool) -> Flow<V> {
        if auto_merge { return Err("Auto-merge is not allowed.".into()) }
        check_branch(head, "head branch")?; check_branch(base, "base branch")?;
        if head == base || PROTECTED.contains(&head.to_lowercase().as_str()) { return Err("PR head branch cannot be the base or a protected branch.".into()) }
        let title = py_strip(title);
        if title.is_empty() || title.contains('\0') || body.contains('\0') { return Err("PR title must be non-empty text.".into()) }
        let pr = self.api("POST", &format!("/repos/{}/pulls", self.repo.slug), Some(&json!({"head": head, "base": base, "title": title, "body": body, "draft": draft})), OK)?.1;
        let out = json!({"repo": self.repo.slug, "pr_number": get(&pr, "number")?, "pr_url": get_or(&pr, "html_url", json!(""))?, "branch": head, "base": base,
                         "head_sha": get_or(&or_empty(get(&pr, "head")?), "sha", json!(""))?, "title": get_or(&pr, "title", json!(title))?, "body": get_or(&pr, "body", json!(body))?,
                         "draft": truthy(&get(&pr, "draft")?), "auto_merge": false});
        self.save(json!({"branch": head, "base": base, "head_sha": out["head_sha"], "pr_number": out["pr_number"], "pr_url": out["pr_url"]}))?;
        Ok(out)
    }
    pub fn inspect_pr(&self, number: i64) -> Flow<V> {
        if number <= 0 { return Err("Pull request number must be a positive integer.".into()) }
        let slug = &self.repo.slug;
        let pr = self.api("GET", &format!("/repos/{slug}/pulls/{number}"), None, OK)?.1;
        let base_repo = get(&or_empty(get(&or_empty(get(&pr, "base")?), "repo")?), "full_name")?;
        if truthy(&base_repo) {
            let name = text(&base_repo)?;
            if name.to_lowercase() != slug.to_lowercase() { return Err(format!("PR belongs to {name}, expected {slug}.")) }
        }
        let (head, base) = (or_empty(get(&pr, "head")?), or_empty(get(&pr, "base")?));
        let head_sha = get_or(&head, "sha", json!(""))?;
        if !head_sha.as_str().is_some_and(sha) { return Err("PR head SHA is missing or invalid.".into()) }
        let head_sha = s(&head_sha).to_string();
        let chk = self.api("GET", &format!("/repos/{slug}/commits/{head_sha}/check-runs"), None, OK)?.1;
        let revs = self.api("GET", &format!("/repos/{slug}/pulls/{number}/reviews"), None, OK)?.1;
        let base_name = get_or(&base, "ref", json!(""))?;
        let Some(base_ref) = base_name.as_str() else { return Err(format!("Invalid base branch name: {}.", pystr(&base_name))) };
        check_branch(base_ref, "base branch")?;
        let (pst, prot) = self.api("GET", &format!("/repos/{slug}/branches/{}/protection", catalog::quote(base_ref, "")), None, &[200, 403, 404])?;
        let prot = if pst == 200 && prot.is_object() { prot } else { json!({}) };
        let mut reasons: Vec<String> = vec![];
        let state = get(&pr, "state")?;
        if state != "open" { reasons.push(format!("PR state is {}", repr(&state))) }
        if truthy(&get(&pr, "draft")?) { reasons.push("PR is a draft".into()) }
        if truthy(&get(&pr, "auto_merge")?) { reasons.push("Auto-merge is enabled on PR".into()) }
        let runs = if chk.is_object() { list(get_or(&chk, "check_runs", json!([]))?)? } else { vec![] };
        let (mut pending, mut failed, mut passed) = (vec![], vec![], vec![]);
        for r in &runs {
            let good = get(r, "conclusion")?.as_str().is_some_and(|c| ["success", "neutral", "skipped"].contains(&c));
            if get(r, "status")? != "completed" { pending.push(pystr(&get_or(r, "name", json!("?"))?)) }
            else if !good { failed.push(pystr(&get_or(r, "name", json!("?"))?)) }
            else { passed.push(get(r, "name")?) }
        }
        let rsc = or_empty(get(&prot, "required_status_checks")?);
        let mut required = list(get(&rsc, "contexts")?)?;
        for c in list(get(&rsc, "checks")?)? { if c.is_object() && truthy(&c["context"]) { required.push(c["context"].clone()) } }
        let (mut missing, mut seen): (Vec<String>, Vec<&V>) = (vec![], vec![]);
        for c in &required {
            if seen.contains(&c) { continue }
            seen.push(c);
            if !passed.contains(c) { missing.push(pystr(c)) }
        }
        for (label, items) in [("Checks pending", &pending), ("Checks failing", &failed), ("Required checks missing", &missing)] {
            if !items.is_empty() { reasons.push(format!("{label}: {}", items.join(", "))) }
        }
        let checks_ok = pending.is_empty() && failed.is_empty() && missing.is_empty();
        // Each reviewer's latest decision, in the order each first decided.
        let mut latest: Vec<(String, String)> = vec![];
        if let V::Array(all) = &revs {
            for (idx, rev) in all.iter().enumerate() {
                let st = get(rev, "state")?;
                let st = if truthy(&st) { text(&st)?.to_uppercase() } else { String::new() };
                if !["APPROVED", "CHANGES_REQUESTED", "DISMISSED"].contains(&st.as_str()) { continue }
                let login = get(&or_empty(get(rev, "user")?), "login")?;
                let who = if truthy(&login) { pystr(&login) } else { format!("#{idx}") };
                match latest.iter_mut().find(|(u, _)| *u == who) { Some(row) => row.1 = st, None => latest.push((who, st)) }
            }
        }
        let rejected: Vec<&str> = latest.iter().filter(|(_, st)| st == "CHANGES_REQUESTED").map(|(u, _)| u.as_str()).collect();
        let approved = latest.iter().filter(|(_, st)| st == "APPROVED").count() as i64;
        let rpr = or_empty(get(&prot, "required_pull_request_reviews")?);
        let count = if rpr.is_object() { rpr["required_approving_review_count"].clone() } else { json!(0) };
        let needed = crate::py_int0(&count).or_else(|_| odd())?.max(0);
        if !rejected.is_empty() { reasons.push(format!("Changes requested by {}", rejected.join(", "))) }
        if approved < needed { reasons.push(format!("Missing approving reviews ({approved}/{needed})")) }
        let reviews_ok = rejected.is_empty() && approved >= needed;
        let ms = get(&pr, "mergeable_state")?;
        let mstate = if truthy(&ms) { text(&ms)?.to_lowercase() } else { "unknown".to_string() };
        let blocked = get(&pr, "mergeable")? == false || !["clean", "has_hooks"].contains(&mstate.as_str())
            || truthy(&get(&or_empty(get(&prot, "lock_branch")?), "enabled")?) || truthy(&get(&prot, "blocked")?);
        if blocked { reasons.push(format!("Branch protection or merge state blocks merge ({mstate})")) }
        let checked_at = crate::now();
        let (branch, url) = (get_or(&head, "ref", json!(""))?, get_or(&pr, "html_url", json!(""))?);
        self.save(json!({"branch": branch, "base": base_name, "head_sha": head_sha, "pr_number": number, "pr_url": url, "checked_at": checked_at, "checks_ok": checks_ok, "reviews_ok": reviews_ok}))?;
        Ok(json!({"repo": slug, "pr_number": number, "pr_url": url, "title": get_or(&pr, "title", json!(""))?, "state": get_or(&pr, "state", json!(""))?, "draft": truthy(&get(&pr, "draft")?),
                  "branch": branch, "base": base_name, "head_sha": head_sha, "mergeable": get(&pr, "mergeable")?, "mergeable_state": mstate, "checks_ok": checks_ok, "reviews_ok": reviews_ok,
                  "protection_ok": !blocked, "ready": reasons.is_empty(), "reasons": reasons, "checked_at": checked_at}))
    }
    pub fn merge_pr(&self, number: i64, expected: &str, confirm: bool, method: &str, auto_merge: bool) -> Flow<V> {
        if auto_merge { return Err("Auto-merge is not allowed.".into()) }
        if !confirm { return Err("Explicit owner confirmation is required to merge.".into()) }
        if !sha(expected) { return Err("Expected 40-hex PR head SHA is required.".into()) }
        if !["merge", "squash", "rebase"].contains(&method) { return Err("Merge method must be merge, squash, or rebase.".into()) }
        let info = self.inspect_pr(number)?;
        if info["head_sha"] != expected { return Err(format!("PR #{number} head SHA changed ({} -> {}); re-inspect before merging.", cut(expected, 8), cut(s(&info["head_sha"]), 8))) }
        if info["ready"] != true { return Err(format!("Merge refused: {}", crate::arr(&info["reasons"]).iter().map(s).collect::<Vec<_>>().join("; "))) }
        let res = self.api("PUT", &format!("/repos/{}/pulls/{number}/merge", self.repo.slug), Some(&json!({"sha": expected, "merge_method": method})), OK)?.1;
        if !truthy(&get(&res, "merged")?) {
            let said = get(&res, "message")?;
            return Err(if truthy(&said) { pystr(&said) } else { "GitHub did not merge the pull request.".into() });
        }
        Ok(json!({"repo": self.repo.slug, "pr_number": number, "head_sha": expected, "merged": true, "sha": get_or(&res, "sha", json!(""))?, "message": get_or(&res, "message", json!(""))?}))
    }
}

/// Owner-only desktop command handler for /gh. The model and the remote page never reach it.
pub fn admin(folder: &Path, repo_url: &str, line: &str, setup: &Setup) -> Flow<String> {
    if setup.actor != "owner" { return Err("GitHub workflow commands are owner-only on desktop.".into()) }
    let tokens = shlex_split(py_strip(line).trim_start_matches('/')).map_err(|e| format!("Invalid command syntax: {e}"))?;
    if tokens.first().is_none_or(|t| t.to_lowercase() != "gh") { return Err(HELP.into()) }
    let args: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();
    if args.iter().any(|a| *a == "-f" || a.starts_with("--force") || a.starts_with('+') || a.contains(":+")) { return Err("Force push is not allowed.".into()) }
    if args.iter().any(|a| *a == "--auto-merge" || a.starts_with("--auto-merge=")) { return Err("Auto-merge is not allowed.".into()) }
    if args.is_empty() || args[0].to_lowercase() == "status" {
        let st = load_state(folder);
        let repo = if repo_url.is_empty() { "none".to_string() } else { parse_repo(repo_url, setup.connected_url.as_deref())?.slug };
        let set = |k: &str| st.get(k).filter(|v| truthy(v));
        let pr = match set("pr_number") { Some(n) => format!("#{} ({})", pystr(n), st.get("pr_url").map_or(String::new(), pystr)), None => "none".into() };
        let base = set("base").map(pystr).unwrap_or_else(|| if setup.default_base.is_empty() { "unset".into() } else { setup.default_base.clone() });
        return Ok(format!("Repo: {repo} · Base: {base} · Branch: {} · PR: {pr}\n{HELP}", set("branch").map_or("none".into(), pystr)));
    }
    let flow = GitHubFlow::new(folder, repo_url, setup)?;
    let (verb, rest) = (args[0].to_lowercase(), &args[1..]);
    let short = |v: &V| cut(s(v), 8);
    let count = |v: &V| crate::arr(v).len();
    match (verb.as_str(), rest.len()) {
        ("pull", 1) => { let r = flow.fetch_pull(rest[0])?; return Ok(format!("Pulled {} at {}.", s(&r["branch"]), short(&r["head_sha"]))) }
        ("branch", 1 | 2) => {
            let r = flow.create_branch(rest[0], rest.get(1).copied().unwrap_or(setup.default_base.as_str()))?;
            return Ok(format!("Created branch {} from {} at {}.", s(&r["branch"]), s(&r["base"]), short(&r["head_sha"])));
        }
        ("diff", 0 | 1) => {
            let d = flow.diff_summary(rest.first().copied())?;
            let stat = s(&d["stat"]);
            return Ok(format!("Branch {} ({}) · {} · {} file(s){}", s(&d["branch"]), short(&d["head_sha"]), if d["dirty"] == true { "dirty" } else { "clean" }, count(&d["files"]),
                              if stat.is_empty() { String::new() } else { format!("\n{stat}") }));
        }
        ("commit", n) if n > 0 => {
            let r = flow.stage_and_commit(&rest.join(" "), &[])?;
            return Ok(format!("Committed {} on {} ({} file(s)).", short(&r["head_sha"]), s(&r["branch"]), count(&r["files"])));
        }
        ("push", 4) if rest[2] == "--confirm" => {
            let r = flow.push(rest[0], rest[1], Push { expected_head_sha: Some(rest[3]), ..Default::default() })?;
            return Ok(format!("Pushed {} ({}) to {} ({} commit(s), {} file(s)).", s(&r["branch"]), short(&r["head_sha"]), s(&r["repo"]), count(&r["commits"]), count(&r["files"])));
        }
        ("push", 2) => {
            let r = flow.push_preview(rest[0], rest[1], Push::default())?;
            return Ok(format!("Preview push {} -> {} (base {}, head {}, {} commit(s), {} file(s)). Run: gh push {} {} --confirm {}", s(&r["branch"]), s(&r["repo"]), s(&r["base"]),
                              short(&r["head_sha"]), count(&r["commits"]), count(&r["files"]), rest[0], rest[1], s(&r["head_sha"])));
        }
        ("pr", n) if n > 0 => {
            let (sub, tail) = (rest[0].to_lowercase(), &rest[1..]);
            let number = |t: &str| t.parse::<i64>().ok().filter(|_| t.bytes().all(|b| b.is_ascii_digit()));
            if sub == "create" && tail.len() >= 3 {
                let joined = tail[2..].join(" ");
                let (title, body) = joined.split_once('|').unwrap_or((&joined, ""));
                let r = flow.create_pr(tail[0], tail[1], py_strip(title), py_strip(body), false, false)?;
                return Ok(format!("Created PR #{} ({}) {} -> {} (auto-merge off).", pystr(&r["pr_number"]), pystr(&r["pr_url"]), s(&r["branch"]), s(&r["base"])));
            }
            if sub == "inspect" && tail.len() == 1 {
                if let Some(n) = number(tail[0]) {
                    let r = flow.inspect_pr(n)?;
                    let verdict = if r["ready"] == true { "READY".to_string() } else { format!("BLOCKED: {}", crate::arr(&r["reasons"]).iter().map(s).collect::<Vec<_>>().join("; ")) };
                    return Ok(format!("PR #{n} {}->{} @ {} · {verdict}", pystr(&r["branch"]), pystr(&r["base"]), short(&r["head_sha"])));
                }
            }
            if sub == "merge" && tail.len() >= 2 {
                if let Some(n) = number(tail[0]) {
                    if tail.len() != 3 || tail[2] != "--confirm" { return Err("Explicit owner confirmation (--confirm) is required to merge.".into()) }
                    let r = flow.merge_pr(n, tail[1], true, "squash", false)?;
                    return Ok(format!("Merged PR #{n} at {}.", short(&r["head_sha"])));
                }
            }
        }
        _ => {}
    }
    Err(HELP.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::PlainHttp;
    use std::collections::{BTreeMap, HashMap};
    use std::io::{BufRead, BufReader};
    use std::sync::Mutex;

    const REPO_URL: &str = "https://github.com/acme/widget.git";
    const SECRET_TOKEN: &str = "ghp_TestSecretToken0123456789abcdef";
    fn basic_auth() -> String { format!("Basic {}", crate::b64(format!("x-access-token:{SECRET_TOKEN}").as_bytes())) }
    fn run_git(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(cwd).args(args).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    fn write(p: PathBuf, body: &str) { std::fs::write(p, body).unwrap() }
    fn failed(r: Flow<V>, want: &str) { let e = r.expect_err(want); assert!(e.contains(want), "{e:?} lacks {want:?}") }

    /// Stands in for api.github.com on loopback, as the Python test's handler does.
    #[derive(Default)]
    struct Mock {
        requests: Vec<(String, String, String, V)>, next_pr: i64, prs: BTreeMap<i64, V>, checks: HashMap<String, V>, reviews: HashMap<i64, V>,
        protection: HashMap<String, V>, fail_next: Option<(u16, V)>, race: bool,
    }
    impl Mock {
        fn answer(&mut self, method: &str, path: &str, auth: &str, body: V) -> (u16, V) {
            self.requests.push((method.into(), path.into(), auth.into(), body.clone()));
            if auth != format!("Bearer {SECRET_TOKEN}") { return (401, json!({"message": "Bad credentials"})) }
            if let Some(f) = self.fail_next.take() { return f }
            let Some(sub) = path.strip_prefix("/repos/acme/widget") else { return (404, json!({"message": "Not Found"})) };
            if method == "POST" && sub == "/pulls" {
                let n = self.next_pr;
                self.next_pr += 1;
                let pr = json!({"number": n, "html_url": format!("https://github.com/acme/widget/pull/{n}"), "state": "open", "draft": truthy(&body["draft"]), "title": body["title"],
                    "body": body.get("body").cloned().unwrap_or(json!("")), "head": {"ref": body["head"], "sha": "a".repeat(40)}, "base": {"ref": body["base"], "repo": {"full_name": "acme/widget"}},
                    "mergeable": true, "mergeable_state": "clean", "auto_merge": body.get("auto_merge").cloned().unwrap_or(V::Null)});
                self.prs.insert(n, pr.clone());
                return (201, pr);
            }
            let parts: Vec<&str> = sub.split('/').filter(|p| !p.is_empty()).collect();
            let number = |t: &str| t.parse::<i64>().ok();
            match (method, parts.as_slice()) {
                ("GET", ["pulls", n]) => match number(n).and_then(|n| self.prs.get(&n)) { Some(pr) => (200, pr.clone()), None => (404, json!({"message": "Not Found"})) },
                ("GET", ["commits", sha, "check-runs"]) => (200, json!({"check_runs": self.checks.get(*sha).cloned().unwrap_or(json!([]))})),
                ("GET", ["pulls", n, "reviews"]) => (200, number(n).and_then(|n| self.reviews.get(&n)).cloned().unwrap_or(json!([]))),
                ("GET", ["branches", b, "protection"]) => match self.protection.get(*b) { Some(p) => (200, p.clone()), None => (404, json!({"message": "Branch not protected"})) },
                ("PUT", ["pulls", n, "merge"]) => {
                    if self.race { return (409, json!({"message": "Head branch was modified"})) }
                    let Some(pr) = number(n).and_then(|n| self.prs.get_mut(&n)) else { return (404, json!({"message": "Not Found"})) };
                    if body["sha"] != pr["head"]["sha"] { return (409, json!({"message": "Head branch was modified"})) }
                    pr["state"] = json!("closed");
                    (200, json!({"merged": true, "sha": "f".repeat(40), "message": "Pull Request successfully merged"}))
                }
                _ => (404, json!({"message": "Unhandled path"})),
            }
        }
    }
    fn serve(state: Arc<Mutex<Mock>>) -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let mut r = BufReader::new(c);
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 { continue }
                let mut first = line.split_whitespace();
                let (method, path) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
                let (mut length, mut auth) = (0usize, String::new());
                loop {
                    line.clear();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() { break }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("Content-Length") { length = v.trim().parse().unwrap_or(0) }
                        if k.eq_ignore_ascii_case("Authorization") { auth = v.trim().to_string() }
                    }
                }
                let mut raw = vec![0u8; length];
                if r.read_exact(&mut raw).is_err() { continue }
                let body: V = if raw.is_empty() { V::Null } else { serde_json::from_slice(&raw).unwrap() };
                let (status, reply) = state.lock().unwrap().answer(&method, &path, &auth, body);
                let text = reply.to_string();
                let _ = write!(r.get_mut(), "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        port
    }

    /// Mimics a project's VM without one, so the bundle crossing is tested end to end.
    struct FakeMachine { ws: PathBuf, git: String, commands: Mutex<Vec<String>>, streamed: bool }
    impl Guestspace for FakeMachine {
        fn git(&self) -> String { self.git.clone() }
        fn execute(&self, script: &str, _: u64, _: &Stop) -> crate::Result<(String, i32)> {
            self.commands.lock().unwrap().push(script.into());
            let argv = shlex_split(script).unwrap();
            let out = Command::new(&argv[0]).arg("-C").arg(&self.ws).args(&argv[1..]).output().unwrap();
            Ok((format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)), crate::guest::code(out.status)))
        }
        fn bundle(&self, branch: &str) -> Flow<Bundle> {
            self.commands.lock().unwrap().push(format!("bundle:{branch}"));
            let mut c = Command::new("git");
            c.arg("-C").arg(&self.ws).args(["bundle", "create", "-", &format!("refs/heads/{branch}")]);
            if self.streamed { return Ok(Bundle::Stream(c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap())) }
            let out = c.output().unwrap();
            assert!(out.status.success());
            Ok(Bundle::Bytes(out.stdout))
        }
    }

    struct Rig { root: PathBuf, proj: PathBuf, bare: PathBuf, ws: PathBuf, seed: PathBuf, state: Arc<Mutex<Mock>>, api_base: String }
    impl Drop for Rig { fn drop(&mut self) { sweep(&self.root) } }
    /// A real local bare repository, a seed clone that plays the other contributor, a workspace clone, and the loopback API.
    fn rig() -> Rig {
        let root = crate::resolve(&std::env::temp_dir()).join(format!("bf-gh-{}", crate::token_hex(9)));
        let (proj, bare, seed, ws) = (root.join("project"), root.join("remote.git"), root.join("seed"), root.join("workspace"));
        for d in [&proj, &bare, &seed] { std::fs::create_dir_all(d).unwrap() }
        run_git(&bare, &["init", "--bare", "--initial-branch=main"]);
        run_git(&seed, &["init", "--initial-branch=main"]);
        run_git(&seed, &["config", "user.name", "Test Owner"]);
        run_git(&seed, &["config", "user.email", "owner@example.test"]);
        write(seed.join("README.md"), "hello\n");
        run_git(&seed, &["add", "README.md"]);
        run_git(&seed, &["commit", "-m", "Initial commit"]);
        run_git(&seed, &["remote", "add", "origin", &bare.display().to_string()]);
        run_git(&seed, &["push", "origin", "main"]);
        // An existing remote branch, for fetch_pull.
        run_git(&seed, &["checkout", "-b", "existing-branch"]);
        write(seed.join("notes.txt"), "from remote\n");
        run_git(&seed, &["add", "notes.txt"]);
        run_git(&seed, &["commit", "-m", "Add remote notes"]);
        run_git(&seed, &["push", "origin", "existing-branch"]);
        run_git(&root, &["clone", &bare.display().to_string(), &ws.display().to_string()]);
        run_git(&ws, &["config", "user.name", "Test Owner"]);
        run_git(&ws, &["config", "user.email", "owner@example.test"]);
        let state = Arc::new(Mutex::new(Mock { next_pr: 7, ..Default::default() }));
        let api_base = format!("http://127.0.0.1:{}", serve(state.clone()));
        Rig { root, proj, bare, ws, seed, state, api_base }
    }
    impl Rig {
        fn setup(&self) -> Setup {
            Setup { connected_url: Some(REPO_URL.into()), workspace: Workspace::Folder(self.ws.clone()), push_remote: Some(self.bare.clone()), api_base: self.api_base.clone(),
                    token: Some(|_| SECRET_TOKEN.to_string()), net: Net { transport: Arc::new(PlainHttp), pin: None }, ..Default::default() }
        }
        fn flow(&self) -> GitHubFlow { GitHubFlow::new(&self.proj, REPO_URL, &self.setup()).unwrap() }
        fn mock(&self) -> std::sync::MutexGuard<'_, Mock> { self.state.lock().unwrap() }
        /// What the Python tests set on a pull request the mock holds.
        fn pr(&self, n: i64, key: &str, value: V) {
            let mut m = self.mock();
            let pr = m.prs.get_mut(&n).unwrap();
            match key { "sha" => pr["head"]["sha"] = value, "full_name" => pr["base"]["repo"]["full_name"] = value, _ => pr[key] = value }
        }
        fn passing(&self, sha: &str, name: &str) { self.mock().checks.insert(sha.into(), json!([{"name": name, "status": "completed", "conclusion": "success"}])); }
        fn reviews(&self, n: i64, rows: V) { self.mock().reviews.insert(n, rows); }
        fn protect(&self, rules: V) { self.mock().protection.insert("main".into(), rules); }
        fn puts(&self) -> Vec<(String, String, String, V)> { self.mock().requests.iter().filter(|r| r.0 == "PUT").cloned().collect() }
    }
    fn number(v: &V) -> i64 { v["pr_number"].as_i64().unwrap() }
    fn expect(sha: &str) -> Push<'_> { Push { expected_head_sha: Some(sha), ..Default::default() } }

    #[test]
    fn test_repo_parsing_and_refusals() {
        let rig = rig();
        let info = parse_repo("https://GitHub.com/Acme/Widget.git/", Some("https://github.com/acme/widget")).unwrap();
        assert_eq!(info.slug, "Acme/Widget");
        for bad in ["", "   ", "http://github.com/acme/widget", "git@github.com:acme/widget.git", "https://u:p@github.com/acme/widget", "https://github.com/acme/widget?x=1",
                    "https://github.com:8443/acme/widget", "https://gitlab.com/acme/widget", "https://github.com/acme", "https://github.com/acme/widget/extra",
                    "https://github.com/acme/widget.", "https://github.com/../widget"] {
            assert!(parse_repo(bad, None).is_err(), "{bad}");
        }
        assert!(parse_repo("https://github.com/other/widget", Some(REPO_URL)).unwrap_err().contains("mismatch"));
        assert!(parse_repo("https://github.com/acme/other", Some(REPO_URL)).unwrap_err().contains("mismatch"));
        assert!(check_api_base("http://api.github.com").unwrap_err().contains("https"));
        assert!(check_api_base("http://example.com").unwrap_err().contains("https"));
        assert_eq!(check_api_base(&rig.api_base).unwrap().host, "127.0.0.1");
        // A workspace whose remote is another repository is refused.
        let other = rig.root.join("other.git");
        std::fs::create_dir(&other).unwrap();
        run_git(&other, &["init", "--bare", "--initial-branch=main"]);
        let wrong = GitHubFlow::new(&rig.proj, REPO_URL, &Setup { push_remote: Some(other), ..rig.setup() }).unwrap();
        failed(wrong.diff_summary(None), "remote does not match");
    }

    #[test]
    fn test_happy_path_end_to_end() {
        let rig = rig();
        let flow = rig.flow();
        // Fetch and pull a branch that exists on the remote.
        let pulled = flow.fetch_pull("existing-branch").unwrap();
        assert_eq!(pulled["branch"], "existing-branch");
        assert!(rig.ws.join("notes.txt").is_file());
        // Back to main, then a new branch from a named base.
        flow.fetch_pull("main").unwrap();
        let created = flow.create_branch("feat/add-tool", "main").unwrap();
        assert_eq!((s(&created["branch"]), s(&created["base"])), ("feat/add-tool", "main"));
        // Edit a file, look at the difference, stage and commit.
        write(rig.ws.join("feature.py"), "VALUE = 42\n");
        let diff = flow.diff_summary(Some("main")).unwrap();
        assert_eq!(diff["dirty"], true);
        assert!(crate::arr(&diff["files"]).contains(&json!("feature.py")));
        let committed = flow.stage_and_commit("Add feature module", &[]).unwrap();
        let head = s(&committed["head_sha"]).to_string();
        assert_eq!(committed["files"], json!(["feature.py"]));
        // The preview says what would go, and nothing reaches the remote.
        let preview = flow.push_preview("feat/add-tool", "main", Push::default()).unwrap();
        assert_eq!(preview["pushed"], false);
        assert_eq!(preview["head_sha"], head.as_str());
        assert_eq!(preview["files"], json!(["feature.py"]));
        assert_eq!(crate::arr(&preview["commits"]).len(), 1);
        assert_eq!(run_git(&rig.bare, &["branch", "--list", "feat/add-tool"]), "");
        // The push itself, never forced.
        let pushed = flow.push("feat/add-tool", "main", expect(&head)).unwrap();
        assert_eq!(pushed["pushed"], true);
        assert_eq!(run_git(&rig.bare, &["rev-parse", "refs/heads/feat/add-tool"]), head);
        // A pull request, with auto-merge never set.
        let pr = flow.create_pr("feat/add-tool", "main", "Add feature module", "Implements widget helper.", false, false).unwrap();
        let n = number(&pr);
        rig.pr(n, "sha", json!(head));
        let posts: Vec<V> = rig.mock().requests.iter().filter(|r| r.0 == "POST" && r.1.ends_with("/pulls")).map(|r| r.3.clone()).collect();
        assert_eq!(posts.len(), 1);
        assert!(posts[0].get("auto_merge").is_none());
        assert_eq!((s(&posts[0]["head"]), s(&posts[0]["base"])), ("feat/add-tool", "main"));
        // Passing checks, an approving review and branch protection.
        rig.passing(&head, "ci/unit");
        rig.reviews(n, json!([{"user": {"login": "reviewer1"}, "state": "APPROVED"}]));
        rig.protect(json!({"required_status_checks": {"contexts": ["ci/unit"]}, "required_pull_request_reviews": {"required_approving_review_count": 1}}));
        let inspected = flow.inspect_pr(n).unwrap();
        assert_eq!(inspected["ready"], true);
        assert!(inspected["checks_ok"] == true && inspected["reviews_ok"] == true && inspected["protection_ok"] == true);
        // The owner-confirmed merge goes through with the matching head.
        let merged = flow.merge_pr(n, &head, true, "squash", false).unwrap();
        assert_eq!(merged["merged"], true);
        let puts = rig.puts();
        assert_eq!(puts.len(), 1);
        assert!(puts[0].1.ends_with("/merge") && puts[0].3["sha"] == head.as_str());
        // What is kept about the work holds no secret.
        let saved = load_state(&rig.proj);
        assert_eq!(saved["pr_number"], n);
        assert_eq!(saved["head_sha"], head.as_str());
        assert!(saved["checks_ok"] == true && saved["reviews_ok"] == true);
        let raw = std::fs::read_to_string(rig.proj.join(FILE)).unwrap();
        assert!(!raw.contains(SECRET_TOKEN) && !raw.contains("Bearer"));
    }

    #[test]
    fn test_dirty_workspace_and_missing_base_refused() {
        let rig = rig();
        let flow = rig.flow();
        // An untracked file blocks both.
        write(rig.ws.join("untracked.txt"), "wip\n");
        failed(flow.fetch_pull("existing-branch"), "uncommitted");
        failed(flow.create_branch("feat/a", "main"), "uncommitted");
        std::fs::remove_file(rig.ws.join("untracked.txt")).unwrap();
        // So does a changed tracked file.
        write(rig.ws.join("README.md"), "dirty\n");
        failed(flow.fetch_pull("existing-branch"), "uncommitted");
        failed(flow.create_branch("feat/a", "main"), "uncommitted");
        run_git(&rig.ws, &["checkout", "--", "README.md"]);
        // A base that is missing or does not exist.
        assert!(flow.create_branch("feat/a", "").is_err());
        failed(flow.create_branch("feat/a", "no-such-base"), "does not exist");
    }

    #[test]
    fn test_force_push_protected_and_non_ff_refused() {
        let rig = rig();
        let flow = rig.flow();
        flow.create_branch("feat/ff", "main").unwrap();
        write(rig.ws.join("a.txt"), "one\n");
        let first = flow.stage_and_commit("Commit one", &[]).unwrap();
        let sha1 = s(&first["head_sha"]);
        // Force flags and a + refspec.
        failed(flow.push("feat/ff", "main", Push { force: true, ..Default::default() }), "Force push");
        failed(flow.push("feat/ff", "main", Push { force_with_lease: true, ..Default::default() }), "Force push");
        failed(flow.push("feat/ff", "main", Push { refspec: Some("+feat/ff:feat/ff"), ..Default::default() }), "Force refspec");
        failed(flow.push("feat/ff", "main", Push { refspec: Some("refs/heads/feat/ff:+refs/heads/feat/ff"), ..Default::default() }), "Force refspec");
        failed(flow.push("+feat/ff", "main", Push::default()), "Invalid branch");
        // A protected branch, and the base itself.
        failed(flow.push("main", "existing-branch", Push::default()), "protected or base");
        failed(flow.push("feat/ff", "feat/ff", Push::default()), "protected or base");
        // The first clean push goes through.
        flow.push("feat/ff", "main", expect(sha1)).unwrap();
        // The other contributor moves the remote branch on, so the two have diverged.
        run_git(&rig.seed, &["fetch", "origin", "feat/ff"]);
        run_git(&rig.seed, &["checkout", "-B", "feat/ff", "FETCH_HEAD"]);
        write(rig.seed.join("remote_only.txt"), "remote\n");
        run_git(&rig.seed, &["add", "remote_only.txt"]);
        run_git(&rig.seed, &["commit", "-m", "Remote diverged commit"]);
        let theirs = run_git(&rig.seed, &["rev-parse", "HEAD"]);
        run_git(&rig.seed, &["push", "origin", "feat/ff"]);
        // A local commit on the old head cannot be pushed without force, so it is refused.
        write(rig.ws.join("local_only.txt"), "local\n");
        flow.stage_and_commit("Local diverged commit", &[]).unwrap();
        failed(flow.push("feat/ff", "main", Push::default()), "Non-fast-forward");
        assert_eq!(run_git(&rig.bare, &["rev-parse", "refs/heads/feat/ff"]), theirs);
    }

    #[test]
    fn test_pr_merge_mandatory_refusals() {
        let rig = rig();
        let flow = rig.flow();
        let sha = "1".repeat(40);
        // Auto-merge is refused when creating and when merging.
        failed(flow.create_pr("feat/x", "main", "Title", "", false, true), "Auto-merge");
        let n = number(&flow.create_pr("feat/x", "main", "Title", "Body", false, false).unwrap());
        let merge = || flow.merge_pr(n, &sha, true, "squash", false);
        rig.pr(n, "sha", json!(sha));
        rig.passing(&sha, "ci");
        rig.reviews(n, json!([{"user": {"login": "alice"}, "state": "APPROVED"}]));
        failed(flow.merge_pr(n, &sha, true, "squash", true), "Auto-merge");
        failed(flow.merge_pr(n, &sha, false, "squash", false), "confirmation");
        // A head that moved.
        let moved = "2".repeat(40);
        rig.pr(n, "sha", json!(moved));
        rig.passing(&moved, "ci");
        failed(merge(), "head SHA changed");
        rig.pr(n, "sha", json!(sha));
        // A draft.
        rig.pr(n, "draft", json!(true));
        failed(merge(), "draft");
        rig.pr(n, "draft", json!(false));
        // A check still running, then one that failed.
        rig.mock().checks.insert(sha.clone(), json!([{"name": "ci", "status": "in_progress", "conclusion": null}]));
        failed(merge(), "Checks pending");
        rig.mock().checks.insert(sha.clone(), json!([{"name": "ci", "status": "completed", "conclusion": "failure"}]));
        failed(merge(), "Checks failing");
        rig.passing(&sha, "ci");
        // A check the branch requires that never ran.
        rig.protect(json!({"required_status_checks": {"contexts": ["ci", "lint"]}}));
        failed(merge(), "Required checks missing: lint");
        // A branch that requires an approval refuses none, and a comment is not one.
        rig.protect(json!({"required_pull_request_reviews": {"required_approving_review_count": 1}}));
        rig.reviews(n, json!([]));
        failed(merge(), "Missing approving reviews");
        rig.reviews(n, json!([{"user": {"login": "alice"}, "state": "COMMENTED"}]));
        failed(merge(), "Missing approving reviews");
        rig.mock().protection.clear();
        // Changes requested, with no approval required or after someone else approved.
        rig.reviews(n, json!([{"user": {"login": "alice"}, "state": "APPROVED"}, {"user": {"login": "bob"}, "state": "CHANGES_REQUESTED"}]));
        failed(merge(), "Changes requested by bob");
        rig.reviews(n, json!([{"user": {"login": "bob"}, "state": "CHANGES_REQUESTED"}]));
        failed(merge(), "Changes requested by bob");
        rig.reviews(n, json!([{"user": {"login": "alice"}, "state": "APPROVED"}]));
        // Branch protection or the merge state blocks it.
        rig.pr(n, "mergeable_state", json!("blocked"));
        failed(merge(), "Branch protection");
        rig.pr(n, "mergeable_state", json!("clean"));
        rig.pr(n, "mergeable", json!(false));
        failed(merge(), "Branch protection");
        rig.pr(n, "mergeable", json!(true));
        rig.protect(json!({"lock_branch": {"enabled": true}}));
        failed(merge(), "Branch protection");
        rig.mock().protection.clear();
        // A pull request that belongs to another repository.
        rig.pr(n, "full_name", json!("other/repo"));
        failed(flow.inspect_pr(n), "PR belongs to other/repo");
        // Through every refusal no merge was ever asked for.
        assert!(rig.puts().is_empty());
    }

    #[test]
    fn test_solo_owner_zero_approval_merge_and_protected_refusals() {
        let rig = rig();
        let flow = rig.flow();
        let merge = |n: i64, sha: &str| flow.merge_pr(n, sha, true, "squash", false);
        // 1. No branch protection: no review is needed, the owner's confirmation still is.
        let sha1 = "3".repeat(40);
        let n1 = number(&flow.create_pr("feat/solo-unprotected", "main", "Solo unprotected PR", "", false, false).unwrap());
        rig.pr(n1, "sha", json!(sha1));
        rig.passing(&sha1, "ci");
        rig.reviews(n1, json!([]));
        let info = flow.inspect_pr(n1).unwrap();
        assert!(info["ready"] == true && info["reviews_ok"] == true && info["checks_ok"] == true);
        failed(flow.merge_pr(n1, &sha1, false, "squash", false), "confirmation");
        assert_eq!(merge(n1, &sha1).unwrap()["merged"], true);
        // 2. Protection that asks for no approvals: a comment is fine; checks, drafts, requested changes and the head still count.
        let sha2 = "4".repeat(40);
        let n2 = number(&flow.create_pr("feat/solo-zero-req", "main", "Solo zero-review protected PR", "", false, false).unwrap());
        rig.pr(n2, "sha", json!(sha2));
        rig.protect(json!({"required_status_checks": {"contexts": ["ci"]}, "required_pull_request_reviews": {"required_approving_review_count": 0}}));
        rig.passing(&sha2, "ci");
        rig.reviews(n2, json!([{"user": {"login": "alice"}, "state": "COMMENTED"}, {"user": {"login": "bob"}, "state": "CHANGES_REQUESTED"}]));
        failed(merge(n2, &sha2), "Changes requested by bob");
        rig.reviews(n2, json!([{"user": {"login": "alice"}, "state": "COMMENTED"}]));
        rig.pr(n2, "draft", json!(true));
        failed(merge(n2, &sha2), "draft");
        rig.pr(n2, "draft", json!(false));
        rig.mock().checks.insert(sha2.clone(), json!([]));
        failed(merge(n2, &sha2), "Required checks missing: ci");
        rig.passing(&sha2, "ci");
        failed(merge(n2, &"5".repeat(40)), "head SHA changed");
        assert_eq!(merge(n2, &sha2).unwrap()["merged"], true);
        // 3. Protection that asks for one approval: refused with none, merged once approved.
        let sha3 = "6".repeat(40);
        let n3 = number(&flow.create_pr("feat/protected-one", "main", "Protected PR", "", false, false).unwrap());
        rig.pr(n3, "sha", json!(sha3));
        rig.passing(&sha3, "ci");
        rig.reviews(n3, json!([]));
        rig.protect(json!({"required_status_checks": {"contexts": ["ci"]}, "required_pull_request_reviews": {"required_approving_review_count": 1}}));
        failed(merge(n3, &sha3), "Missing approving reviews (0/1)");
        rig.reviews(n3, json!([{"user": {"login": "reviewer1"}, "state": "APPROVED"}]));
        assert_eq!(merge(n3, &sha3).unwrap()["merged"], true);
    }

    #[test]
    fn test_vm_bundle_isolation_and_zero_credential_leakage() {
        let rig = rig();
        let machine = |git: &str, streamed: bool| Arc::new(FakeMachine { ws: rig.ws.clone(), git: git.into(), commands: Mutex::new(vec![]), streamed });
        let with = |vm: &Arc<FakeMachine>| GitHubFlow::new(&rig.proj, REPO_URL, &Setup { workspace: Workspace::Guest(vm.clone()), ..rig.setup() }).unwrap();
        // A VM set to another repository is refused.
        failed(with(&machine("https://github.com/evil/other.git", false)).diff_summary(None), "mismatch");
        // The branch crosses as bundle bytes, and the sign-in never reaches the VM.
        let vm = machine(REPO_URL, false);
        let flow = with(&vm);
        flow.create_branch("feat/vm-bundle", "main").unwrap();
        write(rig.ws.join("vm.txt"), "guest work\n");
        let done = flow.stage_and_commit("Guest commit", &[]).unwrap();
        let sha = s(&done["head_sha"]);
        assert_eq!(flow.push("feat/vm-bundle", "main", expect(sha)).unwrap()["pushed"], true);
        assert_eq!(run_git(&rig.bare, &["rev-parse", "refs/heads/feat/vm-bundle"]), sha);
        let ran = vm.commands.lock().unwrap().join("\n");
        assert!(ran.contains("bundle:feat/vm-bundle"));
        assert!(!ran.contains(SECRET_TOKEN) && !ran.contains(&basic_auth()));
        // The same crossing as the app makes it from a real VM: the bundle read from a running process.
        let vm = machine(REPO_URL, true);
        let flow = with(&vm);
        write(rig.ws.join("vm2.txt"), "more guest work\n");
        let done = flow.stage_and_commit("Second guest commit", &[]).unwrap();
        let sha = s(&done["head_sha"]);
        assert_eq!(flow.push("feat/vm-bundle", "main", expect(sha)).unwrap()["pushed"], true);
        assert_eq!(run_git(&rig.bare, &["rev-parse", "refs/heads/feat/vm-bundle"]), sha);
        // The Windows Git sign-in is decoded on the host only, and an error that echoes it is redacted.
        let signed = GitHubFlow::new(&rig.proj, REPO_URL, &Setup { token: None, sign_in: |_| Some(basic_auth()), ..rig.setup() }).unwrap();
        rig.mock().fail_next = Some((500, json!({"message": format!("Server echo {SECRET_TOKEN} Authorization: Bearer {SECRET_TOKEN}")})));
        let said = signed.create_pr("feat/vm-bundle", "main", "Err test", "", false, false).unwrap_err();
        assert!(!said.contains(SECRET_TOKEN) && said.contains("[REDACTED]"), "{said}");
        assert_eq!(rig.mock().requests.last().unwrap().2, format!("Bearer {SECRET_TOKEN}"));
    }

    #[test]
    fn test_admin_desktop_owner_only_and_commands() {
        let rig = rig();
        let setup = Setup { default_base: "main".into(), ..rig.setup() };
        let gh = |line: &str| admin(&rig.proj, REPO_URL, line, &setup);
        // Not for the model, the remote page or a session.
        for actor in ["model", "remote", "session", ""] {
            assert!(admin(&rig.proj, REPO_URL, "gh status", &Setup { actor: actor.into(), ..setup.clone() }).unwrap_err().contains("owner-only"));
        }
        // Force flags and auto-merge are refused as typed.
        for bad in ["gh push feat/a main --force", "gh push feat/a main -f", "gh push feat/a main --force-with-lease", "gh push +feat/a main", "gh pr create feat/a main Title --auto-merge"] {
            assert!(gh(bad).is_err(), "{bad}");
        }
        assert!(gh("/gh status").unwrap().contains("acme/widget"));
        assert!(gh("/gh branch feat/cli").unwrap().contains("Created branch feat/cli"));
        write(rig.ws.join("cli.txt"), "cli change\n");
        assert!(gh("/gh diff").unwrap().contains("dirty"));
        assert!(gh("/gh commit Add cli change").unwrap().contains("Committed"));
        let sha = run_git(&rig.ws, &["rev-parse", "HEAD"]);
        let preview = gh("/gh push feat/cli main").unwrap();
        assert!(preview.contains("Preview push") && preview.contains(&sha) && !preview.contains(SECRET_TOKEN), "{preview}");
        assert!(gh(&format!("/gh push feat/cli main --confirm {sha}")).unwrap().contains("Pushed feat/cli"));
        assert!(gh("/gh pr create feat/cli main \"CLI PR | Body text\"").unwrap().contains("auto-merge off"));
        let n = load_state(&rig.proj)["pr_number"].as_i64().unwrap();
        assert_eq!(rig.mock().prs[&n]["title"], "CLI PR");
        assert_eq!(rig.mock().prs[&n]["body"], "Body text");
        rig.pr(n, "sha", json!(sha));
        rig.passing(&sha, "ci");
        rig.reviews(n, json!([{"user": {"login": "rev"}, "state": "APPROVED"}]));
        assert!(gh(&format!("/gh pr inspect {n}")).unwrap().contains("READY"));
        assert!(gh(&format!("/gh pr merge {n} {sha}")).unwrap_err().contains("--confirm"));
        assert!(gh(&format!("/gh pr merge {n} {sha} --confirm")).unwrap().contains(&format!("Merged PR #{n}")));
        assert!(gh("/gh status").unwrap().starts_with(&format!("Repo: acme/widget · Base: main · Branch: feat/cli · PR: #{n} (https://github.com/acme/widget/pull/{n})\n{HELP}")));
        // A force flag with a value, and a quote left open.
        assert!(gh("gh push feat/cli main --force-with-lease=feat/cli:abc").unwrap_err().contains("Force push"));
        assert_eq!(gh("gh commit \"unclosed").unwrap_err(), "Invalid command syntax: No closing quotation");
        assert_eq!(gh("gh nonsense").unwrap_err(), HELP);
    }

    #[test]
    fn test_edge_cases_ff_second_push_protection_and_hygiene() {
        let rig = rig();
        let flow = rig.flow();
        // A second commit on a pushed branch goes up as a fast-forward.
        flow.create_branch("feat/two", "main").unwrap();
        write(rig.ws.join("f1.txt"), "1\n");
        let first = flow.stage_and_commit("First", &[]).unwrap();
        let s1 = s(&first["head_sha"]);
        flow.push("feat/two", "main", expect(s1)).unwrap();
        write(rig.ws.join("f2.txt"), "2\n");
        let second = flow.stage_and_commit("Second", &[]).unwrap();
        let s2 = s(&second["head_sha"]);
        failed(flow.push("feat/two", "main", expect(s1)), "head SHA changed");
        let res = flow.push("feat/two", "main", expect(s2)).unwrap();
        assert_eq!(crate::arr(&res["commits"]).len(), 2);
        assert_eq!(run_git(&rig.bare, &["rev-parse", "refs/heads/feat/two"]), s2);
        // Saving keeps only the known fields.
        let auth = basic_auth();
        save_state(&rig.proj, &json!({"token": SECRET_TOKEN, "authorization": auth, "password": "pw", "branch": "feat/two"})).unwrap();
        let raw = std::fs::read_to_string(rig.proj.join(FILE)).unwrap();
        assert!(!raw.contains(SECRET_TOKEN) && !raw.contains(&auth) && !raw.contains("password"));
        assert!(raw.ends_with('\n') && raw.contains("  \"branch\": \"feat/two\""), "{raw}");
        // Host Git gets the sign-in in its environment, scoped to the repository, never as an argument, and what it prints is redacted.
        let scope = "https://github.com/acme/widget";
        let c = git_command(&["ls-remote", REPO_URL], None, Some(&auth), Some(scope)).unwrap();
        assert!(!c.get_args().any(|a| a.to_string_lossy().contains(&auth)));
        let env: HashMap<String, String> = c.get_envs().filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))).collect();
        assert_eq!(env["GIT_CONFIG_KEY_0"], "http.https://github.com/acme/widget.extraHeader");
        assert_eq!((env["GIT_CONFIG_COUNT"].as_str(), env["GIT_CONFIG_VALUE_0"].as_str(), env["GIT_TERMINAL_PROMPT"].as_str(), env["GCM_INTERACTIVE"].as_str()), ("1", format!("Authorization: {auth}").as_str(), "0", "never"));
        let said = redact(&format!("fatal: auth failed {auth} {SECRET_TOKEN}"), &[auth.as_str()]);
        assert_eq!(said, "fatal: auth failed [REDACTED] [REDACTED]");
        let (rc, _, err) = host_git(&["ls-remote", &rig.root.join("no-such-repository").display().to_string()], None, Some(&auth), Some(scope), 60).unwrap();
        assert!(rc != 0 && !err.contains(&auth), "{err}");
        assert_eq!(redact("Authorization: token abc and github_pat_11AAA_bbb, xghp_no ghp_yes.", &[]), "Authorization: [REDACTED] and [REDACTED], xghp_no [REDACTED].");
        // An unknown merge state is not ready; each reviewer's latest decision is the one that counts.
        let n = number(&flow.create_pr("feat/two", "main", "Two commits", "", false, false).unwrap());
        rig.pr(n, "sha", json!(s2));
        rig.passing(s2, "ci");
        rig.reviews(n, json!([{"user": {"login": "alice"}, "state": "APPROVED"}]));
        rig.pr(n, "mergeable_state", V::Null);
        assert_eq!(flow.inspect_pr(n).unwrap()["ready"], false);
        rig.pr(n, "mergeable_state", json!("clean"));
        rig.protect(json!({"required_pull_request_reviews": {"required_approving_review_count": 2}}));
        assert_eq!(flow.inspect_pr(n).unwrap()["ready"], false);
        rig.reviews(n, json!([{"user": {"login": "alice"}, "state": "APPROVED"}, {"user": {"login": "bob"}, "state": "CHANGES_REQUESTED"}]));
        assert_eq!(flow.inspect_pr(n).unwrap()["ready"], false);
        rig.reviews(n, json!([{"user": {"login": "alice"}, "state": "APPROVED"}, {"user": {"login": "bob"}, "state": "CHANGES_REQUESTED"}, {"user": {"login": "bob"}, "state": "APPROVED"}]));
        assert_eq!(flow.inspect_pr(n).unwrap()["ready"], true);
        // The head moving between the check and the merge is GitHub's 409, passed on as a refusal.
        rig.mock().protection.clear();
        rig.mock().race = true;
        failed(flow.merge_pr(n, s2, true, "squash", false), "409");
        // A reply in the wrong form is refused, never read as ready.
        rig.mock().race = false;
        rig.reviews(n, json!(["APPROVED"]));
        assert!(flow.inspect_pr(n).is_err());
        assert!(crate::features::present("github_flow"));
    }
}
