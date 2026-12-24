//! What the console program keeps beside the projects, in data\.cli: which project is in use and by which run, which run was
//! asked to stop, and the project used when none is named. The engine leaves folders with a leading dot alone.
use crate::{app, guest, profile, V};
use serde_json::json;
use std::{fs::{self, File}, io, path::{Path, PathBuf}, thread, time::{Duration, Instant}};

/// A lock that another program only looks at is free again at once. It is not called busy before this is over.
const GLANCE: Duration = Duration::from_millis(400);

/// Why this program may not go ahead.
#[derive(Debug)]
pub enum Refused {
    /// The window has the whole data folder.
    Window,
    /// Another console program has the project. Its record, as far as it could be read.
    Project(V),
    /// The wait was given up.
    Stopped,
    Io(String),
}

fn folder(data: &Path) -> io::Result<PathBuf> {
    let p = data.join(".cli");
    fs::create_dir_all(&p)?;
    if guest::reparse(&p) { return Err(io::Error::other("The .cli folder in the data folder is a link. Baryframe does not write there.")) }
    Ok(p)
}
fn part(data: &Path, project: &str, end: &str) -> PathBuf { data.join(".cli").join(format!("project-{project}.{end}")) }
/// Whether a lock was refused because someone has it. Any other error is a real one.
fn taken(e: &io::Error) -> bool {
    if cfg!(windows) { matches!(e.raw_os_error(), Some(33 | 997)) } else { e.kind() == io::ErrorKind::WouldBlock }
}
/// A lock, asked for again until `wait` is over. Ok(None): it is still taken.
fn patient(path: &Path, whole: bool, wait: Duration, give_up: &dyn Fn() -> bool) -> Result<Option<File>, Refused> {
    let until = Instant::now() + wait.max(GLANCE);
    loop {
        match app::lock_as(path, whole) {
            Ok(f) => return Ok(Some(f)),
            Err(e) if !taken(&e) => return Err(Refused::Io(e.to_string())),
            Err(_) => {}
        }
        if give_up() { return Err(Refused::Stopped) }
        if Instant::now() >= until { return Ok(None) }
        thread::sleep(Duration::from_millis(40));
    }
}
fn read(path: &Path) -> V { fs::read(path).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).filter(V::is_object).unwrap_or_else(|| json!({})) }

/// This program's share of the data folder's lock. The window takes that lock whole, so neither starts while the other runs.
pub fn share(data: &Path, wait: Duration, give_up: &dyn Fn() -> bool) -> Result<File, Refused> {
    fs::create_dir_all(data).map_err(|e| Refused::Io(e.to_string()))?;
    patient(&data.join("desktop.lock"), false, wait, give_up)?.ok_or(Refused::Window)
}
/// Whether the window has the data folder open. Creates nothing.
pub fn window_open(data: &Path) -> bool {
    let path = data.join("desktop.lock");
    path.is_file() && matches!(app::lock_as(&path, false), Err(e) if taken(&e))
}

/// A project in use by this program. No other one writes to it or starts its VM until this is dropped.
pub struct Hold { record: PathBuf, stop: PathBuf, pub run: String, about: V,
    /// How commands of other programs come in to use it, where they can. Every record says so.
    pub door: V, _lock: File }
impl Hold {
    pub fn take(data: &Path, project: &str, run: &str, about: V, wait: Duration, give_up: &dyn Fn() -> bool) -> Result<Hold, Refused> {
        folder(data).map_err(|e| Refused::Io(e.to_string()))?;
        let (record, stop) = (part(data, project, "run"), part(data, project, "stop"));
        let lock = patient(&part(data, project, "lock"), true, wait, give_up)?.ok_or_else(|| Refused::Project(told(read(&record))))?;
        let mut hold = Hold { record, stop, run: String::new(), about: V::Null, door: V::Null, _lock: lock };
        hold.again(run, about);
        Ok(hold)
    }
    /// The project stays with this program, for another run of it.
    pub fn again(&mut self, run: &str, about: V) {
        // Left by a program that was killed, or meant for the run before.
        let _ = fs::remove_file(&self.stop);
        self.run = run.into();
        self.about = json!({"run": run, "pid": std::process::id(), "started": crate::now()});
        if self.door.is_object() { self.about["door"] = self.door.clone() }
        self.note(about);
    }
    /// Adds to what other programs are told about this run. It informs only, so a failure to write it stops nothing.
    pub fn note(&mut self, more: V) {
        if let (Some(about), V::Object(more)) = (self.about.as_object_mut(), more) { about.extend(more) }
        let _ = profile::atomic(&self.record, &self.about);
    }
    pub fn stop_asked(&self) -> bool { fs::read_to_string(&self.stop).is_ok_and(|run| run == self.run) }
}
impl Drop for Hold {
    // The lock is let go after this, so a record is never taken from the next run.
    fn drop(&mut self) {
        for p in [&self.record, &self.stop] { let _ = fs::remove_file(p); }
        // On Unix, a program that another thread is just starting has a copy of the file for a moment, and the lock with it.
        #[cfg(unix)]
        {
            extern "C" { fn flock(fd: i32, op: i32) -> i32; }
            unsafe { flock(std::os::fd::AsRawFd::as_raw_fd(&self._lock), 8); }
        }
    }
}
/// The run that has a project now, or None. A record without its lock was left by a program that was killed.
pub fn holder(data: &Path, project: &str) -> Option<V> { held(data, project).then(|| told(read(&part(data, project, "run")))) }
fn held(data: &Path, project: &str) -> bool { let lock = part(data, project, "lock"); lock.is_file() && matches!(app::lock_as(&lock, false), Err(e) if taken(&e)) }
/// A record as anybody may see it. The way in is of use only to this program itself.
pub fn told(mut who: V) -> V { if let Some(who) = who.as_object_mut() { who.shift_remove("door"); } who }
/// The program that keeps a project open for the commands of others, if one does: its record, with the way in.
pub fn keeper(data: &Path, project: &str) -> Option<V> {
    let who = Some(read(&part(data, project, "run"))).filter(|w| w["door"].is_object())?;
    held(data, project).then_some(who)
}
/// Where the program that keeps a project open writes down what it did.
pub fn log(data: &Path, project: &str) -> PathBuf { part(data, project, "log") }
pub fn ask_stop(data: &Path, project: &str, run: &str) -> io::Result<()> { fs::write(part(data, project, "stop"), run) }
/// What is kept here about a project that is gone for good.
pub fn forget(data: &Path, project: &str) { for end in ["lock", "log"] { let _ = fs::remove_file(part(data, project, end)); } }

/// Held while settings.json or state.json is read, changed and written back.
pub(crate) fn settings_lock(data: &Path) -> io::Result<File> {
    let path = folder(data)?.join("settings.lock");
    match patient(&path, true, Duration::from_secs(10), &|| false) {
        Ok(Some(f)) => Ok(f),
        Err(Refused::Io(e)) => Err(io::Error::other(e)),
        _ => Err(io::Error::other("Another Baryframe program is still writing the settings. Try again.")),
    }
}
/// Puts what changed between `base` and `mine` into `now`, key by key. The rest of `now` stays as another program left it.
pub(crate) fn carry_over(now: &mut V, base: &V, mine: &V) {
    if base == mine { return }
    let (Some(was), Some(is)) = (base.as_object(), mine.as_object()) else { *now = mine.clone(); return };
    if !now.is_object() { *now = json!({}) }
    let out = now.as_object_mut().expect("an object");
    let none = json!({});
    for (k, old) in was.iter().filter(|(k, _)| !is.contains_key(*k)) {
        // A table this program emptied may have got a row from another one.
        let left = out.get_mut(k).filter(|v| old.is_object() && v.is_object()).is_some_and(|v| { carry_over(v, old, &none); v != &none });
        if !left { out.shift_remove(k); }
    }
    for (k, new) in is {
        let old = was.get(k);
        if old == Some(new) { continue }
        if new.is_object() && old.is_none_or(V::is_object) { carry_over(out.entry(k.clone()).or_insert_with(|| json!({})), old.unwrap_or(&none), new) }
        else { out.insert(k.clone(), new.clone()); }
    }
}

/// state.json: the project used when none is named, and which models have really answered here.
pub fn state(data: &Path) -> V { read(&data.join(".cli").join("state.json")) }
pub fn change_state(data: &Path, change: impl FnOnce(&mut V)) -> io::Result<()> {
    let _held = settings_lock(data)?;
    let mut now = state(data);
    change(&mut now);
    profile::atomic(&folder(data)?.join("state.json"), &now)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Tmp(PathBuf);
    impl Tmp { fn new() -> Tmp { let p = std::env::temp_dir().join(format!("bf-cli-state-{}", crate::token_hex(9))); fs::create_dir(&p).unwrap(); Tmp(p) } }
    impl Drop for Tmp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    const NO_WAIT: Duration = Duration::ZERO;
    fn never() -> bool { false }

    #[test]
    fn only_this_programs_changes_are_carried_into_the_settings() {
        let base = json!({"selected": "A", "prefs": {"effort": "high", "max_steps": 9}, "gone": 1, "catalog": {"Codex": {"m": {}}}});
        // Meanwhile another program chose a model, set a limit of its own and got a list.
        let mut now = json!({"selected": "B", "prefs": {"effort": "high", "max_steps": 9, "vm_ram": 512}, "gone": 1, "catalog": {"Codex": {"m": {}}, "Zen": {"z": {}}}});
        let mine = json!({"selected": "A", "prefs": {"effort": "low"}, "catalog": {"Codex": {"m": {"context": 5}}}, "helpers": {"p": ["x"]}});
        carry_over(&mut now, &base, &mine);
        assert_eq!(now, json!({"selected": "B", "prefs": {"effort": "low", "vm_ram": 512}, "catalog": {"Codex": {"m": {"context": 5}}, "Zen": {"z": {}}}, "helpers": {"p": ["x"]}}));
        // A table that both programs made, and one that this program emptied while the other added to it.
        let mut now = json!({"project_prefs": {"p2": {"mcp": "on"}}, "prefs": {"effort": "high", "vm_ram": 512}});
        carry_over(&mut now, &json!({"prefs": {"effort": "high"}}), &json!({"project_prefs": {"p1": {"mcp": "on"}}}));
        assert_eq!(now, json!({"project_prefs": {"p2": {"mcp": "on"}, "p1": {"mcp": "on"}}, "prefs": {"vm_ram": 512}}));
        // Nothing changed here, so nothing is written over.
        let mut now = json!({"selected": "B"});
        carry_over(&mut now, &base, &base);
        assert_eq!(now, json!({"selected": "B"}));
    }
    #[test]
    fn console_programs_run_beside_each_other_but_never_beside_the_window() {
        let t = Tmp::new();
        let one = share(&t.0, NO_WAIT, &never).unwrap();
        let two = share(&t.0, NO_WAIT, &never).unwrap();
        assert!(app::lock(&t.0.join("desktop.lock")).is_err(), "the window would start beside a console program");
        assert!(!window_open(&t.0));
        drop((one, two));
        let window = app::lock(&t.0.join("desktop.lock")).unwrap();
        assert!(window_open(&t.0));
        assert!(matches!(share(&t.0, NO_WAIT, &never), Err(Refused::Window)));
        assert!(matches!(share(&t.0, Duration::from_secs(60), &|| true), Err(Refused::Stopped)));
        drop(window);
        assert!(share(&t.0, NO_WAIT, &never).is_ok());
    }
    #[test]
    fn a_project_has_one_writer_and_says_which() {
        let t = Tmp::new();
        assert!(holder(&t.0, "p1").is_none() && !t.0.join(".cli").exists(), "looking made something");
        let mut first = Hold::take(&t.0, "p1", "r1", json!({"command": "run"}), NO_WAIT, &never).unwrap();
        first.note(json!({"session": "s1"}));
        let Err(Refused::Project(who)) = Hold::take(&t.0, "p1", "r2", json!({}), NO_WAIT, &never) else { panic!("two writers") };
        assert_eq!((&who["run"], &who["command"], &who["session"], &who["pid"]), (&json!("r1"), &json!("run"), &json!("s1"), &json!(std::process::id())));
        assert_eq!(holder(&t.0, "p1").unwrap()["run"], "r1");
        assert!(Hold::take(&t.0, "p2", "r3", json!({}), NO_WAIT, &never).is_ok(), "another project is free");
        // Only the run that is meant is stopped.
        assert!(!first.stop_asked());
        ask_stop(&t.0, "p1", "r0").unwrap();
        assert!(!first.stop_asked());
        ask_stop(&t.0, "p1", "r1").unwrap();
        assert!(first.stop_asked());
        drop(first);
        assert!(holder(&t.0, "p1").is_none() && !part(&t.0, "p1", "run").exists() && !part(&t.0, "p1", "stop").exists());
        // A killed program leaves its files but not its lock.
        fs::write(part(&t.0, "p1", "run"), r#"{"run":"dead"}"#).unwrap();
        ask_stop(&t.0, "p1", "r4").unwrap();
        assert!(holder(&t.0, "p1").is_none());
        assert!(!Hold::take(&t.0, "p1", "r4", json!({}), NO_WAIT, &never).unwrap().stop_asked());
    }
    #[test]
    fn a_waiting_program_gets_the_project_when_it_is_free() {
        let t = Tmp::new();
        let first = Hold::take(&t.0, "p1", "r1", json!({}), NO_WAIT, &never).unwrap();
        let data = t.0.clone();
        let next = thread::spawn(move || Hold::take(&data, "p1", "r2", json!({}), Duration::from_secs(20), &never).map(|h| h.run.clone()));
        thread::sleep(Duration::from_millis(600));
        assert!(!next.is_finished());
        drop(first);
        assert_eq!(next.join().unwrap().unwrap(), "r2");
    }
    #[test]
    fn state_is_changed_one_program_at_a_time() {
        let t = Tmp::new();
        assert_eq!(state(&t.0), json!({}));
        let all: Vec<_> = (0..8).map(|i| { let data = t.0.clone(); thread::spawn(move || change_state(&data, |s| s[format!("k{i}")] = json!(i)).unwrap()) }).collect();
        for one in all { one.join().unwrap() }
        assert_eq!(state(&t.0).as_object().unwrap().len(), 8);
        fs::write(t.0.join(".cli").join("state.json"), "damaged").unwrap();
        assert_eq!(state(&t.0), json!({}));
    }
}
