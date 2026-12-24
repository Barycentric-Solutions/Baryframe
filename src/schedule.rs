//! schedule.py: scheduled tasks and wake timers. One schedule.json per project. No window and no model calls here.
//! A task holds a prompt for one chat. When it is due, the app sends that prompt to that chat as a new turn.
use crate::{dumps, local_minute, localtime, mktime, py_strip, unix, V};
use serde_json::{json, Map};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FILE: &str = "schedule.json";
static LOCK: Mutex<()> = Mutex::new(());
pub struct Limit { pub delay: f64, pub repeat: f64, pub tasks: usize }
pub fn limits(by: &str) -> Limit { if by == "you" { Limit { delay: 5.0, repeat: 60.0, tasks: 50 } } else { Limit { delay: 60.0, repeat: 300.0, tasks: 5 } } }
pub const PROMPT: usize = 4000;
pub const FAILS: i64 = 3;
pub const PAUSE: f64 = 15.0;
pub const YEAR: f64 = 366.0 * 86400.0;
pub const NOTE: &str = "Shell \"wake in 30m <prompt>\" schedules an unattended turn here. Also: at 14:30, every 2h, daily 09:00, list, cancel <id>.";
pub const USAGE: &str = "Use: wake in 30m <prompt> · wake at 14:30 <prompt> · wake at 2026-12-31 09:00 <prompt> · wake every 2h <prompt> · wake daily 09:00 <prompt> · wake list · wake cancel <id>";
pub const WAKE_OPTIONS: [(&str, &str); 3] = [("both", "You and the session"), ("user", "You only"), ("off", "Off")];
pub fn wake_option(mode: &str) -> &'static str { WAKE_OPTIONS.iter().find(|o| o.0 == mode).map_or("Off", |o| o.1) }

type R<T> = std::result::Result<T, String>;
fn unit(c: char) -> Option<i64> { match c { 's' => Some(1), 'm' => Some(60), 'h' => Some(3600), 'd' => Some(86400), _ => None } }

/// Seconds from text such as 90s, 30m, 2h or 1h30m.
pub fn span(word: &str) -> R<i64> {
    let w = word.to_lowercase();
    let bad = || "Write a length of time such as 90s, 30m, 2h or 1h30m.".to_string();
    let (mut total, mut digits) = (0i64, String::new());
    if w.is_empty() { return Err(bad()) }
    for c in w.chars() {
        if c.is_ascii_digit() { digits.push(c); if digits.len() > 6 { return Err(bad()) } continue }
        match unit(c) { Some(u) if !digits.is_empty() => { total += digits.parse::<i64>().unwrap() * u; digits.clear() } _ => return Err(bad()) }
    }
    if !digits.is_empty() { return Err(bad()) }
    Ok(total)
}
pub fn clock(word: &str) -> R<(i64, i64)> {
    let bad = || "Write a time of day as HH:MM, such as 09:00 or 14:30.".to_string();
    let (h, m) = word.split_once(':').ok_or_else(bad)?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) { return Err(bad()) }
    let (h, m) = (h.parse::<i64>().unwrap(), m.parse::<i64>().unwrap());
    if h > 23 || m > 59 { return Err(bad()) }
    Ok((h, m))
}
/// The next local time HH:MM after now, as seconds since 1970.
pub fn following(hour: i64, minute: i64, now: f64) -> f64 {
    let t = localtime(now);
    let at = mktime(t[0], t[1], t[2], hour, minute, 0).unwrap_or(now);
    if at > now { return at }
    let (y, m, d) = crate::civil_from_days(crate::days_from_civil(t[0], t[1], t[2]) + 1);
    mktime(y, m, d, hour, minute, 0).unwrap_or(at + 86400.0)
}
/// re.match(r'\s*(\S+)\s*(.*)', text, re.S) -> (word, rest.strip())
pub fn head(text: &str) -> (String, String) {
    let t = crate::py_lstrip(text);
    if t.is_empty() { return (String::new(), String::new()) }
    let end = t.find(crate::py_space).unwrap_or(t.len());
    (t[..end].to_string(), py_strip(&t[end..]).to_string())
}
fn num(v: &V) -> f64 { v.as_f64().unwrap_or(0.0) }
fn date_word(word: &str) -> Option<(i64, i64, i64, Option<String>)> {
    let (day, time) = match word.split_once('T') { Some((d, t)) => (d, Some(t)), None => (word, None) };
    let b = day.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) { return None }
    if let Some(t) = time {
        let ok = t.split_once(':').is_some_and(|(h, m)| (1..=2).contains(&h.len()) && m.len() == 2 && h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit()));
        if !ok { return None }
    }
    Some((day[..4].parse().ok()?, day[5..7].parse().ok()?, day[8..].parse().ok()?, time.map(String::from)))
}
/// A new task (without id or chat) from "in 30m <prompt>" and its relatives, or an error for the person or model.
pub fn parse(text: &str, by: &str, now: f64) -> R<Map<String, V>> {
    let (kind, rest) = head(text);
    let kind = kind.to_lowercase();
    let lim = limits(by);
    let mut task = Map::new();
    task.insert("every".into(), json!(0)); task.insert("daily".into(), json!(""));
    let prompt;
    match kind.as_str() {
        "in" | "every" => {
            let (word, p) = head(&rest); prompt = p;
            let seconds = span(&word)? as f64;
            let low = if kind == "in" { lim.delay } else { lim.repeat };
            if !(low <= seconds && seconds <= YEAR) { return Err(format!("The shortest \"{kind}\" allowed here is {} seconds and the longest is 366 days.", low as i64)) }
            task.insert("due".into(), json!(now + seconds));
            if kind == "every" { task.insert("every".into(), json!(seconds as i64)); }
        }
        "daily" => {
            let (word, p) = head(&rest); prompt = p;
            let (h, m) = clock(&word)?;
            task.insert("due".into(), json!(following(h, m, now)));
            task.insert("daily".into(), json!(format!("{h:02}:{m:02}")));
        }
        "at" => {
            let (word, p) = head(&rest);
            if let Some((y, mo, d, t)) = date_word(&word) {
                let (time_word, p) = match t { Some(t) => (t, p), None => head(&p) };
                prompt = p;
                let (h, mi) = clock(&time_word)?;
                let at = mktime(y, mo, d, h, mi, 0).ok_or("That date does not exist.")?;
                if at <= now { return Err("That time has already passed.".into()) }
                if at - now > YEAR { return Err("Timers can be set up to 366 days ahead.".into()) }
                task.insert("due".into(), json!(at));
            } else {
                prompt = p;
                let (h, m) = clock(&word)?;
                task.insert("due".into(), json!(following(h, m, now)));
            }
        }
        _ => return Err(USAGE.into()),
    }
    if num(&task["due"]) - now < lim.delay { return Err(format!("Allow at least {} seconds before the timer fires.", lim.delay as i64)) }
    let prompt = py_strip(&prompt).to_string();
    if prompt.is_empty() { return Err(format!("Add the prompt to send when the timer fires. {USAGE}")) }
    if prompt.chars().count() > PROMPT || prompt.contains('\0') { return Err(format!("The prompt can be up to {PROMPT} characters.")) }
    task.insert("prompt".into(), json!(prompt)); task.insert("by".into(), json!(by)); task.insert("made".into(), json!(now));
    task.insert("paused".into(), json!("")); task.insert("fails".into(), json!(0));
    Ok(task)
}
pub struct Data { pub next: i64, pub tasks: Vec<Map<String, V>>, pub runs: Vec<V> }
fn int(v: &V) -> bool { v.is_i64() || v.is_u64() }
fn chat_name(t: &str) -> bool { t.strip_suffix(".jsonl").is_some_and(|h| (1..=40).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))) }
pub fn load(folder: &Path) -> Data {
    let data: V = fs::read(folder.join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(V::Null);
    decode(data)
}
fn decode(data: V) -> Data {
    let tasks: Vec<Map<String, V>> = data["tasks"].as_array().map(|a| a.iter().filter_map(|t| t.as_object()).filter(|t| {
        t.get("id").and_then(V::as_i64).is_some_and(|id| (1..i64::MAX).contains(&id))
            && t.get("due").is_some_and(V::is_number) && t.get("prompt").is_some_and(V::is_string)
            && t.get("chat").and_then(V::as_str).is_some_and(chat_name)
            && matches!(t.get("by").and_then(V::as_str), Some("you" | "session"))
            && ["paused", "made", "every", "daily"].iter().all(|key| t.contains_key(*key))
    }).cloned().collect()).unwrap_or_default();
    let runs: Vec<V> = data["runs"].as_array().map(|a| a.iter().filter(|r| r.is_number()).cloned().collect()).unwrap_or_default();
    let next = tasks.iter().map(|t| t["id"].as_i64().unwrap_or(0) + 1).chain(std::iter::once(if int(&data["next"]) { data["next"].as_i64().unwrap_or(1) } else { 1 })).max().unwrap_or(1);
    Data { next, tasks, runs }
}
// Do not silently rewrite or execute ambiguous persisted scheduler state. A damaged project is
// quarantined in place until the owner explicitly restores valid data; no timing or IDs are invented.
fn quarantine(reason: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, format!("Timers quarantined: {reason}. No timer will run or change until schedule.json is corrected."))
}
fn checked_load(folder: &Path) -> std::io::Result<Data> {
    let bytes=match fs::read(folder.join(FILE)) {
        Ok(b)=>b,
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(decode(V::Null)),
        Err(_)=>return Err(quarantine("schedule.json could not be read")),
    };
    let data:V=serde_json::from_slice(&bytes).map_err(|_|quarantine("schedule.json is not valid JSON"))?;
    if !data.is_object(){return Err(quarantine("schedule.json is not an object"))}
    if data.get("next").is_some_and(|n|!n.as_i64().is_some_and(|n|(1..i64::MAX).contains(&n))){
        return Err(quarantine("the next timer ID is invalid or exhausted"))
    }
    if let Some(rows)=data.get("tasks") {
        let rows=rows.as_array().ok_or_else(||quarantine("the timer list is invalid"))?;
        if rows.iter().any(|t|!t.get("paused").is_some_and(V::is_string)){
            return Err(quarantine("a timer has an invalid pause state"))
        }
    }
    let decoded=decode(data);
    if !(1..i64::MAX).contains(&decoded.next){return Err(quarantine("the next timer ID is invalid or exhausted"))}
    Ok(decoded)
}
pub fn save(folder: &Path, d: &Data) -> std::io::Result<()> {
    let tmp = folder.join(format!("{FILE}.new"));
    {
        use std::io::Write;
        let mut file = fs::File::create(&tmp)?;
        file.write_all(dumps(&json!({"next": d.next, "tasks": d.tasks, "runs": d.runs})).as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp, folder.join(FILE))
}
fn lock() -> std::sync::MutexGuard<'static, ()> { LOCK.lock().unwrap_or_else(|e| e.into_inner()) }
pub fn pending(folder: &Path) -> Vec<Map<String, V>> {
    pending_checked(folder).unwrap_or_default()
}
pub fn pending_checked(folder: &Path) -> std::io::Result<Vec<Map<String, V>>> {
    let _g = lock();
    let mut t = checked_load(folder)?.tasks;
    t.sort_by(|a, b| num(&a["due"]).total_cmp(&num(&b["due"])));
    Ok(t)
}
/// Save a new task for one chat file name, to run on the model selected now. Returns the task.
pub fn add(folder: &Path, chat: &str, text: &str, by: &str, now: Option<f64>, model: &str) -> R<Map<String, V>> {
    if !chat_name(chat) { return Err("Open a valid chat before setting a timer.".into()) }
    let now = now.unwrap_or_else(unix);
    let mut task = parse(text, by, now)?;
    let _g = lock();
    let mut data = checked_load(folder).map_err(|e|e.to_string())?;
    // Do not save a new timer if its successor ID would make the schedule unusable.
    if data.next>=i64::MAX-1 {return Err("Timer ID space is exhausted; no timer was added.".into())}
    let lim = limits(by).tasks;
    if data.tasks.iter().filter(|t| t["by"] == by).count() >= lim {
        return Err(format!("This project already holds {lim} timers set by {}. Cancel one first.", if by == "you" { "you" } else { "sessions" }));
    }
    task.insert("id".into(), json!(data.next)); task.insert("chat".into(), json!(chat)); task.insert("model".into(), json!(model));
    data.next += 1;
    data.tasks.push(task.clone());
    save(folder, &data).map_err(|e| e.to_string())?;
    Ok(task)
}
pub fn visible(t: &Map<String, V>, by: &str, chat: Option<&str>) -> bool { by == "you" || (by == "session" && t["by"] == "session" && chat.is_some_and(|c| t["chat"] == c)) }
fn id_str(t: &Map<String, V>) -> String { t["id"].to_string() }
/// Apply act to matching timers in the caller's scope. Returns how many.
pub fn change(folder: &Path, ident: &str, by: &str, chat: Option<&str>, act: &mut dyn FnMut(&mut Vec<Map<String, V>>, usize)) -> usize {
    change_checked(folder,ident,by,chat,act).unwrap_or_default()
}
pub fn change_checked(folder: &Path, ident: &str, by: &str, chat: Option<&str>, act: &mut dyn FnMut(&mut Vec<Map<String, V>>, usize)) -> std::io::Result<usize> {
    let _g = lock();
    let mut data = checked_load(folder)?;
    let mut count = 0;
    let mut i = 0;
    while i < data.tasks.len() {
        let len = data.tasks.len();
        if (ident == "all" || id_str(&data.tasks[i]) == ident) && visible(&data.tasks[i], by, chat) {
            act(&mut data.tasks, i); count += 1;
            if data.tasks.len() < len { continue }
        }
        i += 1;
    }
    if count > 0 { save(folder, &data)?; }
    Ok(count)
}
pub fn cancel(folder: &Path, ident: &str, by: &str, chat: Option<&str>) -> usize {
    cancel_checked(folder,ident,by,chat).unwrap_or_default()
}
pub fn cancel_checked(folder: &Path, ident: &str, by: &str, chat: Option<&str>) -> std::io::Result<usize> {
    change_checked(folder, ident, by, chat, &mut |tasks, i| { tasks.remove(i); })
}
/// Pause with a reason, or resume with an empty one, on the model selected now. A resumed task that is overdue runs at once.
pub fn hold(folder: &Path, ident: &str, reason: &str, model: &str) -> usize {
    hold_checked(folder,ident,reason,model).unwrap_or_default()
}
pub fn hold_checked(folder: &Path, ident: &str, reason: &str, model: &str) -> std::io::Result<usize> {
    change_checked(folder, ident, "you", None, &mut |tasks, i| {
        let t = &mut tasks[i];
        t.insert("paused".into(), json!(reason));
        if reason.is_empty() { t.insert("fails".into(), json!(0)); t.insert("model".into(), json!(model)); }
    })
}
/// Pause every timer in a project with a non-empty reason. Never resumes timers.
pub fn pause_one(folder: &Path, ident: &str, reason: &str) -> std::io::Result<bool> {
    let _g = lock();
    let mut data = checked_load(folder)?;
    let Some(task) = data.tasks.iter_mut().find(|t| id_str(t) == ident) else { return Ok(false) };
    task.insert("paused".into(), json!(reason));
    save(folder, &data)?;
    Ok(true)
}
pub fn pause_all(folder: &Path, reason: &str) -> R<usize> {
    let reason = py_strip(reason);
    if reason.is_empty() { return Err("Pause reason is required.".into()) }
    let _g=lock();
    let mut data=checked_load(folder).map_err(|e|e.to_string())?;
    let count=data.tasks.len();
    for task in &mut data.tasks { task.insert("paused".into(),json!(reason)); }
    if count>0 { save(folder,&data).map_err(|e|e.to_string())?; }
    Ok(count)
}
fn active(folder: &Path) -> bool {
    let meta: V = fs::read(folder.join("project.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(V::Null);
    meta.is_object() && meta.get("state").map_or(true, |s| s == "active")
}
pub fn left(d: &Data, now: f64, budget: i64) -> i64 { budget - d.runs.iter().filter(|r| now - num(r) < 86400.0).count() as i64 }
/// (project folder, task) for the task that has been due longest across every project, or None.
pub fn due(root: &Path, now: f64, budget: i64, allowed: &dyn Fn(&str, &str) -> bool) -> Option<(PathBuf, Map<String, V>)> {
    let mut best: Option<(PathBuf, Map<String, V>)> = None;
    for e in fs::read_dir(root).into_iter().flatten().flatten() {
        let folder = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if !folder.join(FILE).is_file() || name.starts_with('.') || !active(&folder) { continue }
        let Ok(data) = ({ let _g = lock(); checked_load(&folder) }) else {continue};
        if left(&data, now, budget) <= 0 { continue }
        for t in data.tasks {
            if allowed(&name, t["by"].as_str().unwrap_or_default()) && ready(&t, now)
                && best.as_ref().is_none_or(|b| num(&t["due"]) < num(&b.1["due"])) {
                best = Some((folder.clone(), t))
            }
        }
    }
    best
}
fn paused(t: &Map<String, V>) -> String { crate::pystr(&t["paused"]) }
fn daily(t: &Map<String, V>) -> String { crate::pystr(&t["daily"]) }
fn every(t: &Map<String, V>) -> f64 { num(&t["every"]) }
fn ready(task: &Map<String, V>, now: f64) -> bool {
    task["paused"].as_str().is_some_and(str::is_empty) && num(&task["due"]) <= now
}
/// Claim exactly the task we inspected, saving the charge before launch. Stale or blocked tasks cannot run.
pub fn claim(folder: &Path, task: &Map<String, V>, now: f64, budget: i64) -> std::io::Result<bool> {
    let _g = lock();
    let mut data = checked_load(folder)?;
    if !active(folder) || !ready(task, now) || left(&data, now, budget) <= 0 { return Ok(false) }
    let Some(i) = data.tasks.iter().position(|t| t == task) else { return Ok(false) };
    data.runs.retain(|r| now - num(r) < 86400.0);
    data.runs.push(json!(now));
    let t = &mut data.tasks[i];
    if !daily(t).is_empty() {
        let (h, m) = clock(&daily(t)).map_err(std::io::Error::other)?;
        t.insert("due".into(), json!(following(h, m, now)));
    } else if every(t) > 0.0 {
        let next = now + every(t);
        t.insert("due".into(), json!(next));
    } else {
        data.tasks.remove(i);
    }
    save(folder, &data)?;
    Ok(true)
}
/// outcome is ok, stopped or error. Repeated errors pause a repeating task, so it cannot fail all night.
pub fn finished(folder: &Path, ident: i64, outcome: &str) -> std::io::Result<()> {
    let _g = lock();
    let mut data = checked_load(folder)?;
    let Some(i) = data.tasks.iter().position(|t| t["id"].as_i64() == Some(ident)) else { return Ok(()) };
    let t = &mut data.tasks[i];
    t.insert("last".into(), json!(outcome));
    let fails = if outcome == "error" { t.get("fails").and_then(V::as_i64).unwrap_or(0) + 1 } else { 0 };
    t.insert("fails".into(), json!(fails));
    if fails >= FAILS { t.insert("paused".into(), json!(format!("{FAILS} runs in a row failed"))); }
    save(folder, &data)
}
pub fn when(at: f64) -> String { local_minute(at) }
/// A length of time in its two largest units, such as 1h30m.
pub fn away(seconds: f64) -> String {
    let total = seconds.max(0.0).round_ties_even() as i64;
    let (days, rest) = (total / 86400, total % 86400);
    let (hours, rest) = (rest / 3600, rest % 3600);
    let (minutes, secs) = (rest / 60, rest % 60);
    let parts: Vec<String> = [(days, 'd'), (hours, 'h'), (minutes, 'm'), (secs, 's')].iter().filter(|(n, _)| *n != 0).map(|(n, u)| format!("{n}{u}")).take(2).collect();
    if parts.is_empty() { "0s".into() } else { parts.concat() }
}
pub fn rhythm(t: &Map<String, V>) -> String {
    if every(t) != 0.0 { format!(" · every {}", away(every(t))) } else if !daily(t).is_empty() { format!(" · daily at {}", daily(t)) } else { String::new() }
}
pub fn line(t: &Map<String, V>, now: f64) -> String {
    let due = num(&t["due"]);
    let state = if !paused(t).is_empty() { format!("paused ({})", paused(t)) } else if due <= now { "due now".into() } else { format!("in {}", away(due - now)) };
    let words = crate::py_split(t["prompt"].as_str().unwrap_or("")).join(" ");
    let chat: String = t["chat"].as_str().unwrap_or("").chars().take(6).collect();
    let model = t.get("model").map(crate::pystr).filter(|m| !m.is_empty() && m != "None").map(|m| format!(" · {m}")).unwrap_or_default();
    format!("{:>3}  {} · {state}{} · set by {} · chat {chat}{model}\n     {}{}", id_str(t), when(due), rhythm(t), if t["by"] == "you" { "you" } else { "the session" },
            crate::cut(&words, 110), if words.chars().count() > 110 { "…" } else { "" })
}
pub fn describe(folder: &Path, budget: i64, now: Option<f64>, by: &str, chat: Option<&str>) -> String {
    describe_checked(folder,budget,now,by,chat).unwrap_or_else(|e|e.to_string())
}
fn describe_checked(folder: &Path, budget: i64, now: Option<f64>, by: &str, chat: Option<&str>) -> std::io::Result<String> {
    let now = now.unwrap_or_else(unix);
    let data = { let _g = lock(); checked_load(folder)? };
    let mut tasks: Vec<&Map<String, V>> = data.tasks.iter().filter(|t| visible(t, by, chat)).collect();
    tasks.sort_by(|a, b| num(&a["due"]).total_cmp(&num(&b["due"])));
    if tasks.is_empty() { return Ok(if by == "you" { "No timers are set in this project.".into() } else { "No timers set by this session.".into() }) }
    let spare = left(&data, now, budget);
    let tail = format!("\n{} of {budget} unattended runs left in this project for the next 24 hours.{}", spare.max(0), if spare > 0 { "" } else { " Timers wait until runs free up." });
    Ok(tasks.iter().map(|t| line(t, now)).collect::<Vec<_>>().join("\n") + &tail)
}
pub fn confirm(t: &Map<String, V>, now: Option<f64>) -> String {
    let now = now.unwrap_or_else(unix);
    let due = num(&t["due"]);
    format!("Timer {} is set for {} (in {}){}. It sends its prompt to this chat as a new turn.", id_str(t), when(due), away(due - now), rhythm(t))
}
/// First line of the prompt a due task sends, so the model knows nobody typed it just now.
pub fn banner(t: &Map<String, V>) -> String {
    format!("[Scheduled task {} · set by {} on {}{} · running unattended]\n", id_str(t), if t["by"] == "you" { "the user" } else { "this session" }, when(num(&t["made"])), rhythm(t))
}
/// What one turn of the lead model may do with timers. Answers "wake ..." scripts on the host.
#[derive(Clone)]
pub struct Alarm { pub folder: PathBuf, pub chat: String, pub on: bool, pub budget: i64, pub model: String }
impl Alarm {
    pub const HINT: &'static str = NOTE;
    /// (text for the model, whether it is an error).
    pub fn run(&self, script: &str, emit: Option<&crate::ledger::Emit>) -> (String, bool) {
        if let Some(e) = emit { e(crate::ledger::Ev::Status("Setting a wake timer".into())) }
        if !self.on { return ("Timers set by the session are off for this project. The user can allow them in Settings with: wake_timers both".into(), true) }
        let body = head(script).1;
        let (verb, rest) = head(&body);
        let verb = verb.to_lowercase();
        if (verb.is_empty() || verb == "list") && rest.is_empty() {
            return match describe_checked(&self.folder,self.budget,None,"session",Some(&self.chat)) {
                Ok(s)=>(s,false),Err(e)=>(e.to_string(),true)
            }
        }
        if verb == "cancel" {
            let ident = py_strip(&rest).to_lowercase();
            if !(ident == "all" || ((1..=9).contains(&ident.len()) && ident.bytes().all(|b| b.is_ascii_digit()))) { return ("Use: wake cancel <id> or wake cancel all".into(), true) }
            let n = match cancel_checked(&self.folder,&ident,"session",Some(&self.chat)) {
                Ok(n)=>n,Err(e)=>return (format!("Timer change could not be saved: {e}"),true)
            };
            return (if n > 0 { format!("Cancelled {n} timer{}.", if n != 1 { "s" } else { "" }) } else { "No timer set by this session has that id.".into() }, n == 0);
        }
        match add(&self.folder, &self.chat, &body, "session", None, &self.model) { Ok(t) => (confirm(&t, None), false), Err(e) => (e, true) }
    }
    pub fn action(self) -> crate::turn::Action<'static> {
        crate::turn::plain(move |script, _turn, sess| { let e = sess.lock().unwrap().emit.clone(); self.run(script, Some(&e)) })
    }
}
/// Local wake/schedule console command. Returns (text, whether timers changed).
pub fn admin(folder: &Path, chat: &str, mode: &str, budget: i64, model: &str, line_text: &str) -> (String, bool) {
    let rest = head(py_strip(line_text).trim_start_matches('/')).1;
    let (verb, arg) = head(&rest);
    let (verb, arg) = (verb.to_lowercase(), py_strip(&arg).to_lowercase());
    if verb.is_empty() || verb == "list" {
        return (format!("{}\nWho may set timers here: {}.{} Timers fire only while FreeHand is open.", describe(folder, budget, None, "you", None), wake_option(mode),
                        if mode == "off" { " Timers do not fire while this is Off." } else { "" }), false);
    }
    if ["cancel", "pause", "resume"].contains(&verb.as_str()) {
        let digits = !arg.is_empty() && arg.chars().all(|c| c.is_numeric());
        if !digits && !(verb == "cancel" && arg == "all") { return (format!("Use: wake {verb} <id>{}", if verb == "cancel" { " or wake cancel all" } else { "" }), false) }
        let n = match if verb == "cancel" { cancel_checked(folder,&arg,"you",None) } else { hold_checked(folder,&arg,if verb=="pause" {"by you"} else {""},model) } {
            Ok(n)=>n,Err(e)=>return (format!("Timer change could not be saved: {e}"),false)
        };
        let word = match verb.as_str() { "cancel" => "Cancelled", "pause" => "Paused", _ => "Resumed" };
        return (if n > 0 { format!("{word} {n} timer{}.", if n != 1 { "s" } else { "" }) } else { "No timer has that id. Type wake to list them.".into() }, n > 0);
    }
    if mode == "off" { return ("Timers are off for this project. Turn them on with: wake_timers both (you and the session) or wake_timers user (only you).".into(), false) }
    match add(folder, chat, &rest, "you", None, model) { Ok(t) => (confirm(&t, None), true), Err(e) => (e, false) }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("baryframe-schedule-{name}-{}", crate::token_hex(9)));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn project(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            fs::create_dir_all(&p).unwrap();
            p
        }
    }
    impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    fn now_at(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> f64 { crate::mktime(y, mo, d, h, mi, s).unwrap() }
    fn started(folder: &Path, ident: i64, at: f64, budget: i64) {
        let task = load(folder).tasks.into_iter().find(|t| t["id"].as_i64() == Some(ident)).unwrap();
        assert!(claim(folder, &task, at, budget).unwrap());
    }

    #[test]
    fn scheduler_safety_failed_save_is_not_success(){
        let f=Temp::new("failed-save");let p=f.project("project");
        add(&p,"abc.jsonl","in 5s owner","you",Some(1000.0),"Model").unwrap();
        add(&p,"abc.jsonl","in 1m session","session",Some(1000.0),"Model").unwrap();
        let before=fs::read(p.join(FILE)).unwrap();
        fs::create_dir(p.join("schedule.json.new")).unwrap();
        for verb in ["cancel","pause","resume"]{
            let (msg,changed)=admin(&p,"abc.jsonl","both",24,"Model",&format!("/wake {verb} 1"));
            assert!(!changed,"{msg}");
            assert!(msg.contains("could not be saved"),"{msg}");
            assert_eq!(fs::read(p.join(FILE)).unwrap(),before);
        }
        let a=Alarm{folder:p.clone(),chat:"abc.jsonl".into(),on:true,budget:24,model:"Model".into()};
        let (msg,error)=a.run("wake cancel 2",None);
        assert!(error && msg.contains("could not be saved"),"{msg}");
        assert_eq!(cancel(&p,"1","you",None),0);
        assert_eq!(hold(&p,"1","x","Model"),0);
        assert_eq!(fs::read(p.join(FILE)).unwrap(),before);
    }

    #[test]
    fn scheduler_safety_ambiguous_pause_quarantines(){
        let f=Temp::new("bad-pause");let p=f.project("project");fs::write(p.join("project.json"),"{}").unwrap();
        let t=add(&p,"abc.jsonl","in 5s owner","you",Some(1000.0),"Model").unwrap();
        for value in [V::Null,json!(false),json!(0),json!([]),json!({})]{
            let mut corrupt=t.clone();corrupt.insert("paused".into(),value);
            let before=crate::dumps(&json!({"next":2,"tasks":[corrupt],"runs":[]}));
            fs::write(p.join(FILE),&before).unwrap();
            assert!(due(&f.0,2000.0,24,&|_,_|true).is_none());
            assert!(claim(&p,&corrupt,2000.0,24).is_err());
            assert!(describe(&p,24,Some(2000.0),"you",None).contains("quarantined"));
            assert!(add(&p,"abc.jsonl","in 5s new","you",Some(1000.0),"Model").unwrap_err().contains("quarantined"));
            let (msg,changed)=admin(&p,"abc.jsonl","both",24,"Model","/wake cancel 1");
            assert!(!changed && msg.contains("quarantined"),"{msg}");
            assert_eq!(fs::read_to_string(p.join(FILE)).unwrap(),before);
        }
    }

    #[test]
    fn scheduler_safety_invalid_next_never_acknowledges_add(){
        let f=Temp::new("invalid-next");let p=f.project("project");
        for next in [json!(0),json!(-5),json!(i64::MAX),json!("1"),json!(null)]{
            let before=crate::dumps(&json!({"next":next,"tasks":[],"runs":[]}));
            fs::write(p.join(FILE),&before).unwrap();
            let e=add(&p,"abc.jsonl","in 5s owner","you",Some(1000.0),"Model").unwrap_err();
            assert!(e.contains("quarantined"),"{e}");
            assert!(describe(&p,24,Some(2000.0),"you",None).contains("quarantined"));
            assert_eq!(fs::read_to_string(p.join(FILE)).unwrap(),before);
        }
    }

    #[test]
    fn scheduler_safety_exhausted_successor_does_not_save(){
        let f=Temp::new("last-id");let p=f.project("project");
        let before=crate::dumps(&json!({"next":i64::MAX-1,"tasks":[],"runs":[]}));
        fs::write(p.join(FILE),&before).unwrap();
        assert!(add(&p,"abc.jsonl","in 5s owner","you",Some(1000.0),"Model").unwrap_err().contains("exhausted"));
        assert_eq!(fs::read_to_string(p.join(FILE)).unwrap(),before);
    }

    #[test]
    fn test_parsing() {
        let now = now_at(2026, 12, 12, 10, 0, 0);
        let p = |s: &str, by: &str| parse(s, by, now).unwrap();
        assert_eq!(p("in 1h30m check the build", "you")["due"], json!(now + 5400.0));
        let every = p("every 2h go", "you");
        assert_eq!((every["every"].as_i64(), every["due"].as_f64()), (Some(7200), Some(now + 7200.0)));
        assert_eq!(p("at 14:30 look", "you")["due"], json!(now_at(2026, 12, 12, 14, 30, 0)));
        assert_eq!(p("at 09:00 look", "you")["due"], json!(now_at(2026, 12, 13, 9, 0, 0)));
        assert_eq!(p("at 2026-12-31 09:00 year end", "you")["due"], json!(now_at(2026, 12, 31, 9, 0, 0)));
        assert_eq!(p("at 2026-12-31T09:05 year end", "you")["prompt"], "year end");
        let daily = p("daily 08:15 report\nsecond line", "you");
        assert_eq!(daily["daily"], "08:15");
        assert_eq!(daily["due"], json!(now_at(2026, 12, 13, 8, 15, 0)));
        assert_eq!(daily["prompt"], "report\nsecond line");
        for bad in ["in 30 x", "in 2s x", "every 30s x", "at 25:00 x", "at 2026-02-30 09:00 x",
                    "at 2020-01-01 09:00 x", "in 400d x", "in 5m", "soon x", &format!("in 5m {}", "x".repeat(4001))] {
            assert!(parse(bad, "you", now).is_err(), "{bad}");
        }
        for bad in ["in 30s x", "every 2m x"] { assert!(parse(bad, "session", now).is_err(), "{bad}"); }
        assert_eq!(p("in 1m x", "session")["by"], "session");
        let got: Vec<String> = [0.0, 45.0, 90.0, 3600.0, 5400.0, 90000.0].iter().map(|n| away(*n)).collect();
        assert_eq!(got, ["0s", "45s", "1m30s", "1h", "1h30m", "1d1h"]);
    }

    #[test]
    fn test_lifecycle_and_limits() {
        let tmp = Temp::new("life");
        let f = tmp.project("p");
        fs::write(f.join("project.json"), r#"{"name":"p"}"#).unwrap();
        let now = now_at(2026, 12, 12, 10, 0, 0);
        let one = add(&f, "aa.jsonl", "in 10s once", "you", Some(now), "").unwrap();
        let rep = add(&f, "aa.jsonl", "every 1h again", "you", Some(now), "").unwrap();
        assert_eq!((one["id"].as_i64(), rep["id"].as_i64()), (Some(1), Some(2)));
        let root = tmp.0.clone();
        let only = |name: &str, _: &str| name == f.file_name().unwrap().to_string_lossy();
        assert!(due(&root, now + 5.0, 24, &only).is_none());
        assert_eq!(due(&root, now + 11.0, 24, &only).unwrap().1["id"], 1);
        assert!(due(&root, now + 11.0, 24, &|_, _| false).is_none());
        started(&f, 1, now + 11.0, 24);
        assert_eq!(pending(&f).iter().map(|t| t["id"].as_i64().unwrap()).collect::<Vec<_>>(), [2]);
        assert_eq!(due(&root, now + 3700.0, 24, &only).unwrap().1["id"], 2);
        started(&f, 2, now + 3700.0, 24);
        assert_eq!(pending(&f)[0]["due"], json!(now + 3700.0 + 3600.0));
        assert!(due(&root, now + 8000.0, 2, &only).is_none());
        assert_eq!(due(&root, now + 8000.0, 3, &only).unwrap().1["id"], 2);
        assert_eq!(due(&root, now + 3700.0 + 86401.0, 2, &only).unwrap().1["id"], 2);
        for _ in 0..FAILS { finished(&f, 2, "error").unwrap(); }
        assert!(pending(&f)[0]["paused"].as_str().unwrap().contains("failed"));
        assert!(due(&root, now + 90000.0, 24, &only).is_none());
        assert_eq!(hold(&f, "2", "", "Model"), 1);
        assert_eq!(due(&root, now + 90000.0, 24, &only).unwrap().1["id"], 2);
        assert!(describe(&f, 24, Some(now), "you", None).contains("every 1h"));
        assert!(banner(&rep).contains("set by the user"));
        assert_eq!(cancel(&f, "all", "you", None), 1);
        assert_eq!(describe(&f, 24, Some(now), "you", None), "No timers are set in this project.");
        assert_eq!(add(&f, "aa.jsonl", "in 1m x", "you", Some(now), "").unwrap()["id"], 3);
        fs::write(f.join(FILE), r#"{"tasks":[{"id":"x"},7],"runs":"no"}"#).unwrap();
        assert!(pending(&f).is_empty());
    }

    #[test]
    fn test_session_alarm() {
        let tmp = Temp::new("alarm");
        let f = tmp.project("p");
        let now = now_at(2026, 12, 12, 10, 0, 0);
        let mine = add(&f, "aa.jsonl", "in 1h user task", "you", Some(now), "").unwrap();
        let off = Alarm { folder: f.clone(), chat: "aa.jsonl".into(), on: false, budget: 24, model: String::new() };
        assert!(off.run("wake in 5m x", None).1);
        assert!(off.run("wake in 5m x", None).0.contains("wake_timers both"));
        let alarm = Alarm { folder: f.clone(), chat: "aa.jsonl".into(), on: true, budget: 24, model: String::new() };
        let names: Vec<&str> = ["wake in 5m x", " wake\nlist", "wakeup", "echo wake"].into_iter().map(crate::turn::command_name).collect();
        assert_eq!(names, ["wake", "wake", "wakeup", "echo"]);
        let (said, bad) = alarm.run("wake in 5m check the long job\nand report", None);
        assert!(!bad);
        assert!(said.contains("Timer 2 is set"));
        let made = pending(&f).into_iter().find(|t| t["id"].as_i64() == Some(2)).unwrap();
        assert_eq!((made["by"].as_str(), made["chat"].as_str(), made["prompt"].as_str()),
                   (Some("session"), Some("aa.jsonl"), Some("check the long job\nand report")));
        assert!(alarm.run("wake in 10s too soon", None).1);
        let listing = alarm.run("wake list", None).0;
        assert!(listing.contains("check the long job"));
        assert!(!listing.contains("user task"));
        assert_eq!(alarm.run("wake list\necho never-ran", None), (USAGE.to_string(), true));
        assert!(alarm.run(&format!("wake cancel {}", mine["id"].as_i64().unwrap()), None).1);
        assert_eq!(pending(&f).len(), 2);
        for i in 0..(limits("session").tasks - 1) {
            assert!(!alarm.run(&format!("wake in {}m more", i + 2), None).1);
        }
        assert!(alarm.run("wake in 9m one too many", None).0.contains("Cancel one first"));
        assert_eq!(alarm.run("wake cancel all", None), ("Cancelled 5 timers.".to_string(), false));
        assert_eq!(pending(&f).iter().map(|t| t["id"].as_i64().unwrap()).collect::<Vec<_>>(), [mine["id"].as_i64().unwrap()]);
    }

    #[test]
    fn test_session_timer_scope_and_clock_floor() {
        let tmp = Temp::new("scope");
        let f = tmp.project("p");
        let a = Alarm { folder: f.clone(), chat: "a.jsonl".into(), on: true, budget: 24, model: String::new() };
        let b = Alarm { folder: f.clone(), chat: "b.jsonl".into(), on: true, budget: 24, model: String::new() };
        assert!(!a.run("wake in 1h private task", None).1);
        assert!(!b.run("wake list", None).0.contains("private task"));
        assert!(b.run("wake cancel 1", None).1);
        assert!(!b.run("wake in 2h own task", None).1);
        assert_eq!(b.run("wake cancel all", None), ("Cancelled 1 timer.".to_string(), false));
        assert!(a.run("wake list", None).0.contains("private task"));
        assert_eq!(cancel(&f, "all", "you", None), 1);
        let now = now_at(2026, 12, 13, 14, 29, 55);
        for cmd in ["at 14:30 hi", "daily 14:30 hi", "at 2026-12-13 14:30 hi"] {
            let err = parse(cmd, "session", now).unwrap_err();
            assert!(err.contains("60 seconds"), "{err}");
            assert_eq!(parse(cmd, "session", now - 55.0).unwrap()["due"], json!(now + 5.0));
        }
    }

    /// test_schedule.py::test_settings
    #[test]
    fn test_settings() {
        let tmp = Temp::new("settings");
        let f = tmp.project("p");
        let mut cfg = json!({});
        assert_eq!((crate::prefs::get(&cfg, "wake_timers", "p"), crate::prefs::get(&cfg, "wake_runs", ""), crate::prefs::get(&cfg, "remote_port", "")),
                   (json!("both"), json!(24), json!(0)));
        assert!(crate::prefs::command(&mut cfg, "wake_timers user", "p").1);
        assert_eq!((crate::prefs::get(&cfg, "wake_timers", "p"), crate::prefs::get(&cfg, "wake_timers", "q")), (json!("user"), json!("both")));
        assert!(!crate::prefs::command(&mut cfg, "set remote_port 80", "p").1);
        assert!(crate::prefs::command(&mut cfg, "set remote_port 8765", "p").1);
        // A tab from the chat box separates words like a space does.
        assert_eq!(crate::prefs::command(&mut cfg, "/set\tmax_steps\t70", "p"), ("max_steps = 70  (was 64)".to_string(), true));
        let (said, _) = admin(&f, "aa.jsonl", "both", 24, "", "/wake\tin 5m tabbed");
        assert!(said.contains("Timer 1 is set"), "{said}");
    }

    #[test]
    fn test_pause_all_and_archived_skipped() {
        let tmp = Temp::new("arch");
        let active = tmp.project("active");
        fs::write(active.join("project.json"), r#"{"name":"Active"}"#).unwrap();
        let arch = tmp.project("arch");
        fs::write(arch.join("project.json"), r#"{"name":"Archived","state":"archived"}"#).unwrap();
        let dot = tmp.project(".trash");
        fs::write(dot.join("project.json"), r#"{"name":"Dot"}"#).unwrap();
        let now = now_at(2026, 12, 12, 10, 0, 0);
        add(&active, "aa.jsonl", "in 10s active due", "you", Some(now), "").unwrap();
        add(&arch, "aa.jsonl", "in 10s arch user", "you", Some(now), "").unwrap();
        add(&arch, "bb.jsonl", "in 1m arch session", "session", Some(now), "").unwrap();
        add(&dot, "aa.jsonl", "in 10s dot due", "you", Some(now), "").unwrap();
        let root = tmp.0.clone();
        assert_eq!(due(&root, now + 120.0, 24, &|_, _| true).unwrap().0, active);
        assert!(due(&root, now + 120.0, 24, &|name, _| name == "arch" || name == ".trash").is_none());
        assert!(pause_all(&arch, "").is_err());
        assert!(pause_all(&arch, "   ").is_err());
        assert_eq!(pause_all(&arch, "archived").unwrap(), 2);
        assert_eq!(pending(&arch).iter().map(|t| t["paused"].as_str().unwrap()).collect::<Vec<_>>(), ["archived", "archived"]);
        let reason = "restored — resume manually";
        assert_eq!(pause_all(&arch, reason).unwrap(), 2);
        assert_eq!(pending(&arch).iter().map(|t| t["paused"].as_str().unwrap()).collect::<Vec<_>>(), [reason, reason]);
    }
}

#[cfg(test)]
mod app_timer_tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("baryframe-timer-{}", crate::token_hex(9)));
            fs::create_dir_all(root.join("p")).unwrap();
            fs::write(root.join("p/project.json"), r#"{"state":"active"}"#).unwrap();
            Self(root)
        }
        fn project(&self) -> PathBuf { self.0.join("p") }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    #[test]
    fn once_budget_and_exact_claim() {
        let f=Fixture::new(); let p=f.project();
        let a=add(&p,"abc.jsonl","in 5s first","you",Some(1000.0),"Model").unwrap();
        add(&p,"abc.jsonl","in 6s second","you",Some(1000.0),"Model").unwrap();
        assert!(due(&f.0,1004.0,1,&|_,_|true).is_none());
        let (folder, task)=due(&f.0,1007.0,1,&|_,_|true).unwrap();
        assert_eq!((folder, &task), (p.clone(),&a));
        assert!(claim(&p,&task,1007.0,1).unwrap());
        assert!(!claim(&p,&task,1008.0,2).unwrap());
        assert!(due(&f.0,1008.0,1,&|_,_|true).is_none());
        assert_eq!(due(&f.0,1008.0,2,&|_,_|true).unwrap().1["prompt"],"second");
    }
    #[test]
    fn repeat_and_three_failures_pause() {
        let f=Fixture::new(); let p=f.project();
        let a=add(&p,"abc.jsonl","every 1m repeat","you",Some(1000.0),"Model").unwrap();
        for n in 1..=3 {
            let t=1000.0+f64::from(n)*60.0;
            let (_,task)=due(&f.0,t,24,&|_,_|true).unwrap();
            assert!(claim(&p,&task,t,24).unwrap());
            finished(&p,a["id"].as_i64().unwrap(),"error").unwrap();
        }
        assert!(due(&f.0,2000.0,24,&|_,_|true).is_none());
        assert!(pending(&p)[0]["paused"].as_str().unwrap().contains("3 runs"));
    }
    #[test]
    fn permission_and_failed_save_do_not_issue() {
        let f=Fixture::new(); let p=f.project();
        let task=add(&p,"abc.jsonl","in 1m session","session",Some(1000.0),"Model").unwrap();
        assert!(due(&f.0,1100.0,24,&|_,by|by=="you").is_none());
        fs::create_dir(p.join("schedule.json.new")).unwrap();
        assert!(claim(&p,&task,1100.0,24).is_err());
        assert!(load(&p).runs.is_empty());
        assert_eq!(pending(&p)[0],task);
    }
}
