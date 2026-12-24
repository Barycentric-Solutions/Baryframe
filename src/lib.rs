//! FreeHand desktop client, ported from the installed Python app (python-source/FreeHand), which stays the reference.
pub use serde_json::{json, Value as V};
use std::sync::{atomic::{AtomicU64, Ordering}, Arc, Condvar, Mutex};
use std::time::Duration;
#[cfg(all(windows, fh_selflink))]
pub mod selflink;
pub mod prompt;
pub mod features;
pub mod prefs;
pub mod prefs_table;
pub mod organic;
pub mod ledger;
pub mod turn;
pub mod controls;
pub mod helper;
pub mod mcplink;
pub mod schedule;
pub mod egress;
pub mod gitrelay;
pub mod github_flow;
pub mod sqlite;
pub mod postbox;
pub mod xmail;
pub mod workers;
pub mod remote;
pub mod evidence;
pub mod lifecycle;
pub mod cli;
pub mod provider;
pub mod codex_continuity;
pub mod codex_metadata;
pub mod codex_native;
pub mod claude_native;
pub mod catalog;
pub mod model_discovery;
pub mod aws;
pub mod store;
pub mod alternate;
pub mod archive;
pub mod guest;
pub mod site;
pub mod profile;
pub mod sidebar;
pub mod deskui;
pub mod app;
pub mod headless;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub mod gui;

/// Python's exception classes as far as callers tell them apart.
#[derive(Debug, Clone, PartialEq)]
pub enum Fail { Stopped, Overflow(String), Timeout(String), Incomplete(String), Error(String) }
impl Fail {
    pub fn msg(&self) -> String {
        match self { Fail::Stopped => String::new(), Fail::Overflow(m) | Fail::Timeout(m) | Fail::Incomplete(m) | Fail::Error(m) => m.clone() }
    }
}
impl std::fmt::Display for Fail { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str(&self.msg()) } }
impl From<std::io::Error> for Fail { fn from(e: std::io::Error) -> Self { Fail::Error(e.to_string()) } }
impl From<String> for Fail { fn from(e: String) -> Self { Fail::Error(e) } }
impl From<&str> for Fail { fn from(e: &str) -> Self { Fail::Error(e.into()) } }
pub type Result<T, E = Fail> = std::result::Result<T, E>;
pub fn err<T>(m: impl Into<String>) -> Result<T> { Err(Fail::Error(m.into())) }

pub fn s(v: &V) -> &str { v.as_str().unwrap_or_default() }
pub fn arr(v: &V) -> &[V] { v.as_array().map(Vec::as_slice).unwrap_or_default() }
pub fn text(t: &str) -> V { json!({"type": "text", "text": t}) }
pub fn user(t: &str) -> V { json!({"role": "user", "content": [text(t)]}) }
/// session.words: the text blocks of a content list, one per line.
pub fn words(parts: &V) -> String { arr(parts).iter().filter(|p| p["type"] == "text").map(|p| s(&p["text"])).collect::<Vec<_>>().join("\n") }
pub fn calls(parts: &V) -> Vec<V> { arr(parts).iter().filter(|p| p["type"] == "tool_use").cloned().collect() }
/// Python truthiness of a JSON value.
pub fn truthy(v: &V) -> bool {
    match v { V::Null => false, V::Bool(b) => *b, V::Number(n) => n.as_f64() != Some(0.0), V::String(t) => !t.is_empty(),
              V::Array(a) => !a.is_empty(), V::Object(o) => !o.is_empty() }
}
/// Python's s[:n] on code points.
/// Python str() of a JSON value.
pub fn pystr(v: &V) -> String {
    match v {
        V::String(t) => t.clone(),
        V::Null => "None".into(),
        V::Bool(b) => if *b { "True" } else { "False" }.into(),
        V::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() == 0.0 && f.abs() < 1e16 { format!("{f:.1}") } else { format!("{f:?}") }
        }
        V::Number(n) => n.to_string(),
        other => dumps(other),
    }
}
pub fn cut(t: &str, n: usize) -> String { t.chars().take(n).collect() }
pub fn clen(t: &str) -> usize { t.chars().count() }
/// f'{n:,}'
pub fn commas(n: u64) -> String {
    let d = n.to_string(); let mut out = String::new();
    for (i, c) in d.chars().enumerate() { if i > 0 && (d.len() - i) % 3 == 0 { out.push(',') } out.push(c) }
    out
}

struct Py;
impl serde_json::ser::Formatter for Py {
    fn begin_array_value<W: ?Sized + std::io::Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> { if first { Ok(()) } else { w.write_all(b", ") } }
    fn begin_object_key<W: ?Sized + std::io::Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> { if first { Ok(()) } else { w.write_all(b", ") } }
    fn begin_object_value<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> { w.write_all(b": ") }
}
/// json.dumps(v, ensure_ascii=False): the bytes Python writes to a ledger.
pub fn dumps(v: &V) -> String {
    use serde::Serialize;
    let mut out = Vec::new();
    v.serialize(&mut serde_json::Serializer::with_formatter(&mut out, Py)).expect("json");
    String::from_utf8(out).expect("utf8")
}
/// json.dumps(v): non-ASCII escaped as \uXXXX.
pub fn dumps_ascii(v: &V) -> String {
    let mut out = String::new();
    for c in dumps(v).chars() {
        if c.is_ascii() { out.push(c) } else { let mut b = [0u16; 2]; for u in c.encode_utf16(&mut b) { out += &format!("\\u{:04x}", u) } }
    }
    out
}
/// A new folder in %TEMP% for one run of a provider's client, gone again when the run is over: Python's TemporaryDirectory.
/// Something the client started may hold its folder for a moment after the client itself was ended.
pub(crate) struct RunFolder(std::path::PathBuf);
static RUN_FOLDERS: AtomicU64 = AtomicU64::new(0);
impl RunFolder {
    pub(crate) fn new(what: &str) -> Result<Self> {
        let p = std::env::temp_dir().join(format!("baryframe-{what}-{}", token_hex(9)));
        std::fs::create_dir(&p)?;
        RUN_FOLDERS.fetch_add(1, Ordering::SeqCst);
        Ok(RunFolder(p))
    }
}
impl std::ops::Deref for RunFolder { type Target = std::path::Path; fn deref(&self) -> &std::path::Path { &self.0 } }
impl Drop for RunFolder {
    fn drop(&mut self) {
        for _ in 0..80 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() { break }
            std::thread::sleep(Duration::from_millis(25));
        }
        RUN_FOLDERS.fetch_sub(1, Ordering::SeqCst);
    }
}
/// The window does not wait for a model list it has just given up. The app waits here, at its very end, or the folder would stay.
pub(crate) fn run_folders_gone(limit: Duration) {
    let until = std::time::Instant::now() + limit;
    while RUN_FOLDERS.load(Ordering::SeqCst) > 0 && std::time::Instant::now() < until { std::thread::sleep(Duration::from_millis(10)) }
}
#[cfg(test)]
mod run_folder_tests {
    use super::*;
    /// The run is in another thread and the app is at its end: it waits for the folder, but not for ever.
    #[test]
    fn the_app_waits_for_a_run_that_was_given_up() {
        let (tx, rx) = std::sync::mpsc::channel();
        let run = std::thread::spawn(move || {
            let folder = RunFolder::new("test-run").unwrap();
            std::fs::create_dir(folder.join("deep")).unwrap();
            std::fs::write(folder.join("deep").join("left.txt"), "x").unwrap();
            tx.send(folder.to_path_buf()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
        });
        let folder = rx.recv().unwrap();
        assert!(folder.is_dir());
        let now = std::time::Instant::now();
        run_folders_gone(Duration::from_millis(50));
        assert!(now.elapsed() < Duration::from_millis(280) && folder.is_dir());
        run_folders_gone(Duration::from_secs(20));
        assert!(!folder.exists());
        run.join().unwrap();
    }
}
/// time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())
pub fn now() -> String { stamp(unix() as i64, 'T', "Z") }
pub fn unix() -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0) }
pub fn stamp(t: i64, sep: char, z: &str) -> String {
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    // Civil from days (Howard Hinnant).
    let z0 = days + 719468; let era = z0.div_euclid(146097); let doe = z0 - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153; let d = doy - (153 * mp + 2) / 5 + 1; let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}{sep}{:02}:{:02}:{:02}{z}", secs / 3600, secs / 60 % 60, secs % 60)
}
/// time.strftime('%Y-%m-%d %H:%M:%S'): local time.
pub fn local_stamp() -> String {
    #[cfg(windows)]
    return windows::local_stamp();
    #[cfg(not(windows))]
    {
        let t = unix() as i64;
        #[cfg(unix)]
        {
            extern "C" { fn localtime_r(t: *const i64, out: *mut [i32; 16]) -> *mut [i32; 16]; }
            let mut tm = [0i32; 16];
            if !unsafe { localtime_r(&t, &mut tm) }.is_null() {
                return format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm[5] + 1900, tm[4] + 1, tm[3], tm[2], tm[1], tm[0]);
            }
        }
        stamp(t, ' ', "")
    }
}
/// secrets.token_hex(n)
pub fn token_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    #[cfg(windows)]
    windows::random(&mut b);
    #[cfg(not(windows))]
    { use std::io::Read; std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).expect("urandom"); }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// threading.Event, plus hooks that abort a blocking call (Python shuts the socket down) when it is set.
#[derive(Clone, Default)]
pub struct Stop(Arc<StopInner>);
#[derive(Default)]
struct StopInner { flag: Mutex<bool>, cv: Condvar, hooks: Mutex<Vec<(u64, Box<dyn Fn() + Send>)>>, next: AtomicU64 }
pub struct Hook(Stop, u64);
impl Stop {
    pub fn new() -> Self { Self::default() }
    pub fn set(&self) {
        *self.0.flag.lock().unwrap() = true;
        self.0.cv.notify_all();
        for (_, h) in self.0.hooks.lock().unwrap().iter() { h() }
    }
    pub fn is_set(&self) -> bool { *self.0.flag.lock().unwrap() }
    /// Event.wait(seconds): true when set.
    pub fn wait(&self, d: Duration) -> bool {
        let g = self.0.flag.lock().unwrap();
        *self.0.cv.wait_timeout_while(g, d, |f| !*f).unwrap().0
    }
    pub fn hook(&self, f: Box<dyn Fn() + Send>) -> Hook {
        let id = self.0.next.fetch_add(1, Ordering::SeqCst);
        let mut hooks = self.0.hooks.lock().unwrap();
        if *self.0.flag.lock().unwrap() { f() }
        hooks.push((id, f));
        Hook(self.clone(), id)
    }
}
impl Drop for Hook { fn drop(&mut self) { let id = self.1; self.0 .0.hooks.lock().unwrap().retain(|(i, _)| *i != id) } }

/// Python's str.isspace for one character.
pub fn py_space(c: char) -> bool { c.is_whitespace() || ('\x1c'..='\x1f').contains(&c) }
/// Python's str.split() with no arguments.
pub fn py_split(t: &str) -> Vec<&str> { t.split(py_space).filter(|w| !w.is_empty()).collect() }
/// Python's str.split(None, n): at most n splits, the rest of the text in the last part.
pub fn py_split_max(t: &str, n: usize) -> Vec<&str> {
    let (mut out, mut rest) = (vec![], py_lstrip(t));
    while !rest.is_empty() {
        if out.len() == n { out.push(rest); break }
        let end = rest.find(py_space).unwrap_or(rest.len());
        out.push(&rest[..end]);
        rest = py_lstrip(&rest[end..]);
    }
    out
}
/// Python's str.strip(), lstrip() and rstrip() with no arguments.
pub fn py_strip(t: &str) -> &str { t.trim_matches(py_space) }
pub fn py_lstrip(t: &str) -> &str { t.trim_start_matches(py_space) }
pub fn py_rstrip(t: &str) -> &str { t.trim_end_matches(py_space) }
/// Python's str.isprintable for one character: not Other (Cc, Cf, Cs, Co, Cn) and not a Separator other than the space.
/// Unassigned code points are known only where Unicode reserves them as noncharacters or as unassigned planes.
pub fn printable_char(c: char) -> bool {
    if c == ' ' { return true }
    if c.is_control() || py_space(c) { return false }
    let u = c as u32;
    const CF: [(u32, u32); 21] = [(0xAD, 0xAD), (0x600, 0x605), (0x61C, 0x61C), (0x6DD, 0x6DD), (0x70F, 0x70F), (0x890, 0x891), (0x8E2, 0x8E2),
        (0x180E, 0x180E), (0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x2064), (0x2066, 0x206F), (0xFEFF, 0xFEFF), (0xFFF9, 0xFFFB),
        (0x110BD, 0x110BD), (0x110CD, 0x110CD), (0x13430, 0x1343F), (0x1BCA0, 0x1BCA3), (0x1D173, 0x1D17A), (0xE0001, 0xE0001), (0xE0020, 0xE007F)];
    if CF.iter().any(|(a, b)| (*a..=*b).contains(&u)) { return false }
    if (0xE000..=0xF8FF).contains(&u) || u >= 0xF0000 { return false }
    if (0xFDD0..=0xFDEF).contains(&u) || u & 0xFFFE == 0xFFFE || (0x40000..=0xDFFFF).contains(&u) || (0xE0080..=0xEFFFF).contains(&u) { return false }
    true
}
pub fn printable(t: &str) -> bool { t.chars().all(printable_char) }
/// a or b or c in Python: the first truthy value, else the last.
pub fn py_or<'a>(vals: &[&'a V]) -> &'a V { vals.iter().find(|v| truthy(v)).copied().unwrap_or_else(|| vals.last().copied().unwrap_or(&V::Null)) }
/// int(v) on a JSON value, as Python converts what a provider reports.
pub fn py_int(v: &V) -> Result<i64> {
    match v {
        V::Null => err("int() argument must be a string, a bytes-like object or a real number, not 'NoneType'"),
        V::Bool(b) => Ok(*b as i64),
        V::Number(n) => Ok(n.as_i64().or_else(|| n.as_u64().map(|u| u.min(i64::MAX as u64) as i64)).unwrap_or_else(|| n.as_f64().unwrap_or(0.0).trunc() as i64)),
        V::String(t) => py_strip(t).replace('_', "").parse::<i64>().or_else(|_| err(format!("invalid literal for int() with base 10: {}", py_repr(t)))),
        V::Array(_) => err("int() argument must be a string, a bytes-like object or a real number, not 'list'"),
        V::Object(_) => err("int() argument must be a string, a bytes-like object or a real number, not 'dict'"),
    }
}
/// int(x or 0)
pub fn py_int0(v: &V) -> Result<i64> { if truthy(v) { py_int(v) } else { Ok(0) } }
/// repr() of a str, as Python quotes it.
pub fn py_repr(t: &str) -> String {
    let q = if t.contains('\'') && !t.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in t.chars() {
        match c {
            '\\' => out.push_str("\\\\"), '\n' => out.push_str("\\n"), '\r' => out.push_str("\\r"), '\t' => out.push_str("\\t"),
            c if c == q => { out.push('\\'); out.push(c) }
            c if !printable_char(c) => { let u = c as u32; out.push_str(&if u < 0x100 { format!("\\x{u:02x}") } else if u < 0x10000 { format!("\\u{u:04x}") } else { format!("\\U{u:08x}") }) }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400); let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z0 = days + 719468; let era = z0.div_euclid(146097); let doe = z0 - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153; let d = doy - (153 * mp + 2) / 5 + 1; let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}
pub fn month_days(y: i64, m: i64) -> i64 {
    match m { 1 | 3 | 5 | 7 | 8 | 10 | 12 => 31, 4 | 6 | 9 | 11 => 30, 2 => if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 }, _ => 0 }
}
/// time.localtime(t)[:6]: local calendar fields for a Unix time.
pub fn localtime(t: f64) -> [i64; 6] {
    #[cfg(windows)]
    if let Some(v) = windows::localtime(t) { return v }
    #[cfg(unix)]
    {
        extern "C" { fn localtime_r(t: *const i64, out: *mut [i32; 16]) -> *mut [i32; 16]; }
        let mut tm = [0i32; 16];
        let s = t.floor() as i64;
        if !unsafe { localtime_r(&s, &mut tm) }.is_null() {
            return [tm[5] as i64 + 1900, tm[4] as i64 + 1, tm[3] as i64, tm[2] as i64, tm[1] as i64, tm[0] as i64];
        }
    }
    let s = t.floor() as i64;
    let (y, m, d) = civil_from_days(s.div_euclid(86400));
    let r = s.rem_euclid(86400);
    [y, m, d, r / 3600, r / 60 % 60, r % 60]
}
/// datetime(y, m, d, h, mi, s).timestamp() for a naive local time. None when the fields are not a real date.
pub fn mktime(y: i64, m: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<f64> {
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || d < 1 || d > month_days(y, m) || !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..60).contains(&s) { return None }
    #[cfg(windows)]
    return windows::mktime(y, m, d, h, mi, s);
    #[cfg(unix)]
    {
        extern "C" { fn mktime(tm: *mut [i32; 16]) -> i64; }
        let mut tm = [0i32; 16];
        tm[0] = s as i32; tm[1] = mi as i32; tm[2] = h as i32; tm[3] = d as i32; tm[4] = m as i32 - 1; tm[5] = y as i32 - 1900; tm[8] = -1;
        let t = unsafe { mktime(&mut tm) };
        return if t == -1 && !(y == 1969 && m == 12 && d == 31) { None } else { Some(t as f64) };
    }
    #[allow(unreachable_code)]
    Some((days_from_civil(y, m, d) * 86400 + h * 3600 + mi * 60 + s) as f64)
}
/// time.strftime('%Y-%m-%d %H:%M', time.localtime(at))
pub fn local_minute(at: f64) -> String { let t = localtime(at); format!("{:04}-{:02}-{:02} {:02}:{:02}", t[0], t[1], t[2], t[3], t[4]) }
/// base64.b64encode(...).decode()
pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 { out.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' }) }
    }
    out
}
/// json.dumps(v, indent=n): ensure_ascii, separators (',', ': ').
pub fn dumps_indent(v: &V, n: usize) -> String {
    use serde::Serialize;
    let ind = vec![b' '; n];
    let mut out = Vec::new();
    v.serialize(&mut serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(&ind))).expect("json");
    let t = String::from_utf8(out).expect("utf8");
    let mut s = String::new();
    for c in t.chars() { if c.is_ascii() { s.push(c) } else { let mut b = [0u16; 2]; for u in c.encode_utf16(&mut b) { s += &format!("\\u{:04x}", u) } } }
    s
}
/// json.dumps(v, ensure_ascii=False, indent=n).
pub fn dumps_pretty(v: &V, n: usize) -> String {
    use serde::Serialize;
    let ind = vec![b' '; n];
    let mut out = Vec::new();
    v.serialize(&mut serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(&ind))).expect("json");
    String::from_utf8(out).expect("utf8")
}
/// sort_keys=True: every object's keys in code point order.
pub fn sorted_keys(v: &V) -> V {
    match v {
        V::Object(m) => { let mut k: Vec<&String> = m.keys().collect(); k.sort(); V::Object(k.into_iter().map(|k| (k.clone(), sorted_keys(&m[k]))).collect()) }
        V::Array(a) => V::Array(a.iter().map(sorted_keys).collect()),
        x => x.clone(),
    }
}
/// Path.write_text(body, encoding='utf8'): text mode, so Windows writes each newline as CRLF.
pub fn write_text(p: &std::path::Path, body: &str) -> std::io::Result<()> {
    if cfg!(windows) { std::fs::write(p, body.replace('\n', "\r\n")) } else { std::fs::write(p, body) }
}
/// str.splitlines(): every line boundary Python knows, without the separators.
pub fn py_splitlines(t: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0usize;
    let mut it = t.char_indices().peekable();
    while let Some((at, c)) = it.next() {
        if !matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') { continue }
        out.push(&t[start..at]);
        start = at + c.len_utf8();
        if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') { it.next(); start += 1 }
    }
    if start < t.len() { out.push(&t[start..]) }
    out
}
/// Path.resolve(): the final path of what exists, else the absolute path. Windows paths keep their usual form, without the \\?\ prefix.
pub fn resolve(p: &std::path::Path) -> std::path::PathBuf {
    let r = std::fs::canonicalize(p).or_else(|_| std::path::absolute(p)).unwrap_or_else(|_| p.to_path_buf());
    let t = r.to_string_lossy();
    if let Some(rest) = t.strip_prefix(r"\\?\UNC\") { return std::path::PathBuf::from(format!(r"\\{rest}")) }
    if let Some(rest) = t.strip_prefix(r"\\?\") { if rest.as_bytes().get(1) == Some(&b':') { return std::path::PathBuf::from(rest) } }
    r
}
