//! Timers: a prompt that a session is given later, with nobody there. The engine keeps them in the project's schedule.json, and
//! the window runs them while it is open. Without it, timer run does, each on the model it was set for.
use super::{engine::{beside, refused, reserve}, life::more, manage::{columns, count, settings}, pick::{self, stem, Choice, Place}, run::{gather, Desk}, state::{self, Refused}, Answer, Ctx, No};
use crate::{clen, cut, local_minute, prefs, provider, schedule::{self, away, head}, stamp, truthy, unix, V};
use serde_json::{json, Map};
use std::{collections::BTreeMap, thread, time::{Duration, Instant}};

type Timer = Map<String, V>;
/// Said wherever a timer is set.
pub const RUNS: &str = "Timers run while the Baryframe window is open, or with baryframe-cli timer run.";
const HOW: &str = "The time comes first and then the prompt. The time is 30m, 14:30, 2026-12-31 09:00, every 2h or daily 09:00:\nbaryframe-cli timer add 30m \"Look whether the build is done.\"";
/// With --watch, how often it looks for one that is due, and how long one that has to wait is left alone.
const LOOK: Duration = Duration::from_secs(1);
const LATER: Duration = Duration::from_secs(15);
/// With --watch, the result names this many of the last runs.
const KEPT: usize = 1000;

pub fn id(t: &Timer) -> i64 { t.get("id").and_then(V::as_i64).unwrap_or(0) }
fn num(t: &Timer, k: &str) -> f64 { t.get(k).and_then(V::as_f64).unwrap_or(0.0) }
fn text<'a>(t: &'a Timer, k: &str) -> &'a str { t.get(k).and_then(V::as_str).unwrap_or("") }
/// Why it is paused, or nothing.
fn paused(t: &Timer) -> &str { match t.get("paused") { Some(V::String(why)) => why, Some(v) if truthy(v) => "yes", _ => "" } }
/// The start of its prompt, on one line.
pub fn about(t: &Timer) -> String { let said = text(t, "prompt").split_whitespace().collect::<Vec<_>>().join(" "); if clen(&said) > 80 { cut(&said, 80) + "…" } else { said } }
/// When it is due, and how it goes on after that.
pub fn when(t: &Timer, now: f64) -> String {
    let (due, every, daily) = (num(t, "due"), num(t, "every"), text(t, "daily"));
    let then = if every > 0.0 { format!(", then every {}", away(every)) } else if !daily.is_empty() { format!(", then daily at {daily}") } else { String::new() };
    format!("{} ({}){then}", local_minute(due), if due <= now { "due now".into() } else { format!("in {}", away(due - now)) })
}
fn row(p: &Place, t: &Timer) -> V {
    let given = |v: &str| Some(v.to_string()).filter(|v| !v.is_empty());
    json!({"timer": id(t), "project": p.id, "project_name": p.name, "session": text(t, "chat").trim_end_matches(".jsonl"), "due": stamp(num(t, "due") as i64, 'T', "Z"),
        "every_seconds": Some(num(t, "every") as i64).filter(|n| *n > 0), "daily": given(text(t, "daily")), "paused": given(paused(t)), "label": given(text(t, "model")), "prompt": text(t, "prompt"),
        "set_by": if text(t, "by") == "you" { "owner" } else { "session" }, "last": match text(t, "last") { "" => None, "ok" => Some("completed"), "error" => Some("failed"), other => Some(other) }, "failed_in_a_row": num(t, "fails") as i64})
}
fn mode(cfg: &V, project: &str) -> String { prefs::get_s(cfg, "wake_timers", project) }
/// How many unattended turns a project may have in 24 hours.
fn budget(cfg: &V) -> i64 { prefs::get(cfg, "wake_runs", "").as_i64().unwrap_or(24) }
fn open(ctx: &Ctx) -> Vec<Place> { pick::places(&ctx.world.data).into_iter().filter(|p| !p.archived).collect() }
fn pending(p: &Place) -> Result<Vec<Timer>, No> {
    schedule::pending_checked(&p.folder).map_err(|e| No::failed(format!("Project {}: {e}", p.name)))
}
fn switched_off(p: &Place) -> No {
    No::not_ready(format!("Timers are off for project {}.", p.name)).hint(format!("baryframe-cli config set wake_timers user --project {} turns yours on. With both, its sessions may set some as well.", p.id))
}

pub fn list(ctx: &Ctx) -> Result<Answer, No> {
    let every = ctx.p.has("all");
    if every && ctx.p.has("project") { return Err(No::usage("--all lists the timers of every project, and --project those of one.")) }
    let (cfg, now) = (settings(ctx)?, unix());
    let places = if every { open(ctx) } else { vec![pick::place(ctx)?] };
    let (mut rows, mut list) = (vec![], vec![]);
    for p in &places {
        let names = pick::names(&cfg, p);
        for t in &pending(p)? {
            let chat = text(t, "chat").trim_end_matches(".jsonl");
            let session = names.iter().find(|n| n.0 == chat).map_or_else(|| chat.to_string(), |n| n.1.clone());
            let mut line = vec![id(t).to_string(), if paused(t).is_empty() { when(t, now) } else { format!("paused: {}", paused(t)) }];
            if every { line.push(p.name.clone()) }
            line.extend([format!("session {session}"), text(t, "model").to_string(), about(t)]);
            rows.push(line);
            list.push(row(p, t));
        }
    }
    let day = budget(&cfg);
    let mut v = json!({"timers": list, "runs_a_day": day});
    let mut out = if !rows.is_empty() { columns(&rows) } else if every { "There are no timers.".into() } else { format!("Project {} has no timers.", places[0].name) };
    if let [p] = &places[..] { if !every {
        let (left, mode) = (schedule::left(&schedule::load(&p.folder), now, day).max(0), mode(&cfg, &p.id));
        v = more(p.fields(), more(v, json!({"wake_timers": mode, "runs_left": left})));
        if !rows.is_empty() { out += &if mode == "off" { "\nTimers are off for this project, so none of them runs.".to_string() } else { format!("\n{left} of {day} unattended runs are left for these 24 hours.") } }
    } }
    if !rows.is_empty() { out += &format!("\n{RUNS}") }
    Ok(Answer::new(v, out))
}

/// The time of a timer in the engine's words, and the prompt after it: "30m Look" is "in 30m" and "Look".
fn split(line: &str) -> Option<(String, String)> {
    let (first, rest) = head(line);
    let low = first.to_lowercase();
    let (kind, rest) = match low.as_str() {
        "in" | "at" | "every" | "daily" => (low.as_str(), rest),
        w if schedule::span(w).is_ok() => ("in", line.to_string()),
        w if w.starts_with(|c: char| c.is_ascii_digit()) && w.contains([':', '-']) => ("at", line.to_string()),
        _ => return None,
    };
    let (time, rest) = head(&rest);
    // A date has its time of day behind it, as a word of its own or after a T.
    if kind == "at" && time.contains('-') && !time.contains('T') { let (clock, rest) = head(&rest); return Some((format!("at {time} {clock}"), rest)) }
    Some((format!("{kind} {time}"), rest))
}
pub fn add(ctx: &Ctx) -> Result<Answer, No> {
    let words = &ctx.p.words;
    let dash = words.last().is_some_and(|w| w == "-");
    let (at, said) = split(&words[..words.len() - dash as usize].join(" ")).ok_or_else(|| No::usage("That does not begin with a time.").hint(HOW))?;
    let line = format!("{at} {}", gather(ctx, &said, dash, HOW)?);
    // Read before anything is opened or made, so that a mistake in it leaves nothing behind.
    schedule::parse(&line, "you", unix()).map_err(No::usage)?;
    if let Some(Place { local: Some(own), name, .. }) = super::run::Aim::take(ctx)?.place { return Err(No::usage(format!("Project {name} works in {}, on this computer, and a timer runs with nobody there to be asked for its commands.", own.dir.display())).hint("Timers are for projects with a VM.")) }
    let mut desk = Desk::open(ctx, false)?;
    let (place, v) = (desk.place.clone(), more(desk.fields(), json!({"new_session": desk.fresh})));
    let made = if mode(&desk.engine.app.config, &place.id) == "off" { Err(switched_off(&place)) } else {
        desk.note().map_err(|e| No::failed(format!("The session could not be written. {e}")))
            .and_then(|_| schedule::add(&place.folder, &format!("{}.jsonl", desk.session()), &line, "you", None, crate::s(&v["label"])).map_err(No::usage))
    };
    if made.is_err() { desk.forget_empty() }
    let _ = desk.engine.close(ctx);
    let t = made?;
    let out = format!("Timer {} is set for {}, in session {} on {}.\n{RUNS}", id(&t), when(&t, unix()), crate::s(&v["session"]), crate::s(&v["label"]));
    Ok(Answer::new(more(v, row(&place, &t)), out))
}

/// Changes the timers that the command names, while no other program can run one. `done` tells from what is on the disk then
/// whether it was kept, because the engine does not say.
fn change(ctx: &Ctx, check: &dyn Fn(&Timer) -> Result<(), No>, act: &mut dyn FnMut(&mut Vec<Timer>, usize), done: &dyn Fn(Option<&Timer>) -> bool) -> Result<(Place, Vec<Timer>), No> {
    let (place, word) = (pick::place(ctx)?, ctx.p.word(0).unwrap_or_default().trim().to_lowercase());
    if word != "all" && word.parse::<i64>().is_err() { return Err(No::usage(format!("{} needs the number of a timer, or all.", ctx.command)).hint("baryframe-cli timer list shows them.")) }
    let _mine = beside(ctx, &place.id, json!({"command": ctx.command, "project": place.id}))?;
    let hit: Vec<Timer> = pending(&place)?.into_iter().filter(|t| word == "all" || id(t).to_string() == word).collect();
    if hit.is_empty() { return Err(No::usage(if word == "all" { format!("Project {} has no timers.", place.name) } else { format!("Project {} has no timer {word}.", place.name) }).hint("baryframe-cli timer list --all lists those of every project.")) }
    for t in &hit { check(t)? }
    schedule::change_checked(&place.folder, &word, "you", None, act).map_err(|e| No::failed(format!("The timers could not be saved. {e}")))?;
    let now = pending(&place)?;
    let after: Vec<Option<&Timer>> = hit.iter().map(|t| now.iter().find(|n| id(n) == id(t))).collect();
    if !after.iter().all(|t| done(*t)) { return Err(No::failed("The timers could not be saved. They are as they were.")) }
    let all = hit.iter().zip(after).map(|(was, is)| is.unwrap_or(was).clone()).collect();
    Ok((place, all))
}
fn changed(place: &Place, all: &[Timer], one: String, many: &str) -> Answer {
    Answer::new(more(place.fields(), json!({"timers": all.iter().map(|t| row(place, t)).collect::<Vec<_>>()})), if let [t] = all { format!("Timer {} {one}", id(t)) } else { format!("{} {many}", count(all.len(), "timer", "timers")) })
}
pub fn remove(ctx: &Ctx) -> Result<Answer, No> {
    let (place, all) = change(ctx, &|_| Ok(()), &mut |all, i| { all.remove(i); }, &|t| t.is_none())?;
    Ok(changed(&place, &all, format!("is removed from project {}.", place.name), "are removed."))
}
pub fn pause(ctx: &Ctx) -> Result<Answer, No> {
    let (place, all) = change(ctx, &|_| Ok(()), &mut |all, i| { all[i].insert("paused".into(), json!("by you")); }, &|t| t.is_some_and(|t| !paused(t).is_empty()))?;
    Ok(changed(&place, &all, "is paused. baryframe-cli timer resume wakes it.".into(), "are paused. baryframe-cli timer resume wakes them."))
}
pub fn resume(ctx: &Ctx) -> Result<Answer, No> {
    let cfg = settings(ctx)?;
    let plan = ctx.switch("subscription", "BARYFRAME_SUBSCRIPTION");
    let other = ctx.p.get("model").map(|word| pick::model(&cfg, word, |c| !plan || c.billing(&cfg) == "subscription")).transpose()?;
    // It stays on the model it was set for. Moving it to another one, or to another price, is for its owner to say.
    let offered = |t: &Timer| if other.is_some() || text(t, "model").is_empty() || provider::resolve(&cfg, text(t, "model")).is_some() { Ok(()) } else {
        Err(No::not_ready(format!("Timer {} is set for {}, which is not offered now.", id(t), text(t, "model"))).hint("Name the model it is to run on: --model MODEL. baryframe-cli model list lists them."))
    };
    let (place, all) = change(ctx, &offered, &mut |all, i| {
        all[i].insert("paused".into(), json!("")); all[i].insert("fails".into(), json!(0));
        if let Some(c) = &other { all[i].insert("model".into(), json!(c.label)); }
    }, &|t| t.is_some_and(|t| paused(t).is_empty()))?;
    if mode(&cfg, &place.id) == "off" { ctx.notice(&switched_off(&place).error) }
    let one = all.first().map_or(String::new(), |t| format!("is on again, for {}{}.", when(t, unix()), if text(t, "model").is_empty() { String::new() } else { format!(", on {}", text(t, "model")) }));
    Ok(changed(&place, &all, one, "are on again."))
}

// ---- timer run ----
struct Due { place: Place, timer: Timer }
/// Every timer that is due, the one that has waited longest first. None is while its owner has them off or it is paused.
fn due(places: &[Place], cfg: &V, now: f64) -> Result<Vec<Due>, No> {
    let mut all = vec![];
    for p in places.iter().filter(|p| mode(cfg, &p.id) != "off") {
        all.extend(pending(p)?.into_iter().filter(|t| paused(t).is_empty() && num(t,"due") <= now).map(|timer| Due{place:p.clone(),timer}));
    }
    all.sort_by(|a,b|num(&a.timer,"due").total_cmp(&num(&b.timer,"due")));
    Ok(all)
}
enum Fired { Ran(V), Waits(String),
    /// Changed or run by someone else before it was this program's turn.
    Gone }
/// Runs one timer on the model it was set for.
fn fire(ctx: &Ctx, d: &Due, limit: Option<Duration>) -> Result<Fired, No> {
    let (p, t, cfg) = (&d.place, &d.timer, settings(ctx)?);
    let day = budget(&cfg);
    if schedule::left(&schedule::load(&p.folder), unix(), day) <= 0 { return Ok(Fired::Waits(format!("The {day} unattended runs that project {} may have in 24 hours are used up.", p.name))) }
    let (chat, label) = (p.folder.join(text(t, "chat")), text(t, "model"));
    let mut options = ctx.p.clone().with("project", &p.id).with("session", &stem(&chat));
    if !label.is_empty() {
        let Some((provider, id)) = provider::resolve(&cfg, label) else { return Ok(unable(ctx, d, &format!("set for {label}"), No::not_ready(format!("It is set for {label}, which is not offered now.")))) };
        let c = Choice { label: label.into(), provider, id };
        // That is a term of this run and no fault of the timer.
        if ctx.switch("subscription", "BARYFRAME_SUBSCRIPTION") && c.billing(&cfg) != "subscription" { return Ok(Fired::Waits(format!("{label} is billed per use, and only models of a subscription are allowed."))) }
        options = options.with("model", &c.full());
    }
    if !chat.is_file() { return Ok(unable(ctx, d, "its chat could not be opened", No::failed("Its session is no longer there."))) }
    let one = ctx.like(options);
    let desk = match Desk::open(&one, true) {
        Ok(desk) => desk,
        Err(no) if no.status == "busy" => return Ok(Fired::Waits(no.error)),
        Err(no) if no.status == "stopped" => return Err(no),
        Err(no) => return Ok(unable(ctx, d, if no.status == "not_ready" { "it could not start" } else { "its chat could not be opened" }, no)),
    };
    // From here on nobody else can change it.
    match pending(p) {
        Ok(rows) if rows.contains(t) => {},
        Ok(_) => { let _ = desk.engine.close(ctx); return Ok(Fired::Gone) }
        Err(e) => { let _ = desk.engine.close(ctx); return Err(e) }
    }
    ctx.say(&format!("Timer {} of project {}, due {}: {}", id(t), p.name, local_minute(num(t, "due")), about(t)));
    let done = desk.only(&one, &(schedule::banner(t) + text(t, "prompt")), Some(t.clone()), limit, None);
    if done.data.is_null() && schedule::load(&p.folder).tasks.contains(t) { return Ok(unable(ctx, d, "it could not start", No::new(done.status, done.error).hint(done.hint))) }
    Ok(told(ctx, d, done.status, &done.error, &done.hint, &done.text, done.data))
}
/// Pauses a timer that cannot run, as the window does. Left alone, it would come due again and again.
fn unable(ctx: &Ctx, d: &Due, reason: &str, no: No) -> Fired {
    let mine = reserve(ctx, &d.place.id, json!({"command": ctx.command, "project": d.place.id}));
    let held = mine.is_ok() && schedule::pause_one(&d.place.folder, &id(&d.timer).to_string(), reason).unwrap_or(false);
    let again = format!("baryframe-cli timer resume {} --project {} wakes it, with --model on another model.", id(&d.timer), d.place.id);
    told(ctx, d, no.status, &format!("{} The timer {}.", no.error, if held { "is paused" } else { "could not be paused" }), &if no.hint.is_empty() { again } else { format!("{}\n{again}", no.hint) }, "", V::Null)
}
fn told(ctx: &Ctx, d: &Due, status: &str, error: &str, hint: &str, reply: &str, data: V) -> Fired {
    let (p, t) = (&d.place, &d.timer);
    let mut v = json!({"timer": id(t), "status": status});
    if !error.is_empty() { v["error"] = json!(error); }
    if !hint.is_empty() { v["hint"] = json!(hint); }
    let mut event = more(v.clone(), more(p.fields(), json!({"session": stem(&p.folder.join(text(t, "chat")))})));
    event = more(event, data);
    ctx.event("turn", event);
    if status != "completed" { ctx.say(&format!("Timer {} of project {}: {error}", id(t), p.name)); if !hint.is_empty() { ctx.say(hint) } }
    Fired::Ran(more(more(p.fields(), json!({"session": text(t, "chat").trim_end_matches(".jsonl"), "label": text(t, "model"), "text": reply})), v))
}
pub fn run(ctx: &Ctx) -> Result<Answer, No> {
    let (limit, watch, data) = (ctx.p.time("timeout")?, ctx.p.has("watch"), &ctx.world.data);
    if let Some(n) = ctx.p.get("max-steps") { pick::steps(n)?; }
    // It goes from one project to another.
    ctx.alone();
    let only = if ctx.p.has("project") { Some(pick::place(ctx)?) } else { None };
    let places = || only.clone().map_or_else(|| open(ctx), |p| vec![p]);
    let window = || refused(Refused::Window).hint("The window runs the timers itself while it is open.");
    if !watch && state::window_open(data) { return Err(window()) }
    let (mut ran, mut waits): (Vec<V>, BTreeMap<(String, i64), (V, Instant)>) = (vec![], BTreeMap::new());
    let (mut away, mut all) = (false, due(&places(), &settings(ctx)?, unix())?);
    loop {
        for d in all.drain(..) {
            if ctx.halted() { break }
            let key = (d.place.id.clone(), id(&d.timer));
            match fire(ctx, &d, limit) {
                Ok(Fired::Ran(v)) => { waits.remove(&key); ran.push(v); if watch && ran.len() > KEPT { ran.remove(0); } }
                Ok(Fired::Waits(why)) => {
                    let news = waits.get(&key).is_none_or(|w| w.0["why"] != why.as_str());
                    if news { ctx.notice(&format!("Timer {} of project {} has to wait. {why}", key.1, d.place.name)) }
                    waits.insert(key, (more(d.place.fields(), json!({"timer": id(&d.timer), "why": why})), Instant::now() + LATER));
                }
                Ok(Fired::Gone) => { waits.remove(&key); }
                Err(no) if no.status == "stopped" => break,
                Err(no) => return Err(no),
            }
        }
        if !watch || ctx.halted() || ctx.feed.borrow().out.unread() { break }
        let until = Instant::now() + LOOK;
        while Instant::now() < until && !ctx.halted() { thread::sleep(Duration::from_millis(50)) }
        // The window has the whole data folder then, and looks after the timers itself.
        if state::window_open(data) { if !away { away = true; ctx.notice(&window().hint) } continue }
        away = false;
        // One at a time: its turn may take long, and change what is due.
        all = due(&places(), &settings(ctx)?, unix())?.into_iter().filter(|d| waits.get(&(d.place.id.clone(), id(&d.timer))).is_none_or(|w| w.1 <= Instant::now())).take(1).collect();
    }
    let (cfg, now) = (settings(ctx)?, unix());
    let mut upcoming = vec![];
    for p in places().iter().filter(|p| mode(&cfg, &p.id) != "off") {
        upcoming.extend(pending(p)?.into_iter().filter(|t| paused(t).is_empty() && num(t,"due") > now).map(|t|(p.clone(),t)));
    }
    let next = upcoming.into_iter().min_by(|a,b|num(&a.1,"due").total_cmp(&num(&b.1,"due")));
    let bad: Vec<String> = ran.iter().filter(|r| r["status"] != "completed").map(|r| format!("timer {} of {}: {}", r["timer"], crate::s(&r["project_name"]), crate::s(&r["error"]))).collect();
    let waiting: Vec<V> = waits.into_values().map(|w| w.0).collect();
    let (n, v) = (ran.len(), json!({"ran": ran, "waiting": waiting, "next": next.as_ref().map(|(p, t)| row(p, t))}));
    if ctx.halted() { return Err(No::new("stopped", "Stopped.").with(v)) }
    if !bad.is_empty() { return Err(No::failed(format!("{} of {} did not complete: {}", bad.len(), count(n, "timer", "timers"), cut(&bad.join("; "), 600))).with(v)) }
    if n == 0 && !waiting.is_empty() && waiting.iter().all(|w| crate::s(&w["why"]).starts_with("Another run is using")) { return Err(No::new("busy", format!("{} due, and the project is in use.", count(waiting.len(), "timer is", "timers are"))).hint("Add --wait 10m to wait for it.").with(v)) }
    ctx.say(&format!("{}{}", if n == 0 { "No timer was run.".to_string() } else { format!("{} run.", count(n, "timer was", "timers were")) }, next.map_or(String::new(), |(p, t)| format!(" The next is timer {} of project {}, {}.", id(&t), p.name, when(&t, now)))));
    Ok(Answer::new(v, ""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{fixture::metered, tests::{Done, Rig}, Halt};
    use crate::{arr, profile, s, words};
    use std::fs;

    fn ok(rig: &Rig, line: &[&str]) -> V { let r = rig.json(line).result(); assert_eq!(r["ok"], true, "{line:?}: {r}"); r }
    fn no(rig: &Rig, line: &[&str], code: i32, why: &str) -> V { let r = rig.json(line).result(); assert!(r["exit"] == code && s(&r["error"]).contains(why), "{line:?}: {r}"); r }
    fn timers(rig: &Rig) -> Vec<V> { arr(&ok(rig, &["timer"])["timers"]).to_vec() }
    /// Makes a timer due at another time than the one it was set for.
    fn shift(rig: &Rig, timer: i64, seconds: f64) { shift_in(&rig.project(), timer, seconds) }
    fn shift_in(project: &std::path::Path, timer: i64, seconds: f64) {
        let f = project.join(schedule::FILE);
        let mut v: V = serde_json::from_slice(&fs::read(&f).unwrap()).unwrap();
        for t in v["tasks"].as_array_mut().unwrap() { if t["id"] == timer { t["due"] = json!(unix() + seconds) } }
        fs::write(f, v.to_string()).unwrap();
    }
    fn run(rig: &Rig, more: &[&str]) -> Done { rig.json(&[&["timer", "run"], more].concat()) }

    #[test]
    fn a_time_may_be_written_in_many_ways() {
        for (line, at, said) in [("30m Look.", "in 30m", "Look."), ("in 1h30m Look at it.", "in 1h30m", "Look at it."), ("14:30 Look.", "at 14:30", "Look."), ("at 9:00", "at 9:00", ""), ("2026-12-31 09:00 Look.\nTwice.", "at 2026-12-31 09:00", "Look.\nTwice."),
            ("2026-12-31T09:00 Look.", "at 2026-12-31T09:00", "Look."), ("Every 2h Look.", "every 2h", "Look."), ("daily 09:00 In the morning.", "daily 09:00", "In the morning.")] {
            assert_eq!(split(line), Some((at.into(), said.into())), "{line}");
        }
        for line in ["Look at 14:30.", "", "tomorrow Look.", "3 times"] { assert_eq!(split(line), None, "{line}") }
    }
    #[test]
    fn a_timer_is_set_and_changed_by_its_number() {
        let (rig, model) = Rig::with_model();
        assert_eq!(rig.go(&["timer"]).out, "Project Alpha has no timers.\n");
        // Whatever is wrong with it, nothing is left behind.
        for (line, why) in [(vec!["timer", "add", "soon", "Look."], "That does not begin with a time."), (vec!["timer", "add", "30m"], "There is no prompt."), (vec!["timer", "add", "2s", "Look."], "The shortest \"in\" allowed here is 5 seconds"), (vec!["timer", "add", "25:00", "Look."], "Write a time of day"),
            (vec!["timer", "add", "at", "2020-01-01", "09:00", "Look."], "That time has already passed."), (vec!["timer", "add", "30m", "Look.", "--model", "none-such"], "There is no model none-such."), (vec!["timer", "add", "30m", &"x".repeat(4001)], "The prompt can be up to 4000 characters.")] { no(&rig, &line, 2, why); }
        assert!(profile::chats(&rig.project()).is_empty() && !rig.project().join(schedule::FILE).exists());
        let r = ok(&rig, &["timer", "add", "every", "2h", "Look whether", "it is done.", "--effort", "high"]);
        assert!(r["timer"] == 1 && r["every_seconds"] == 7200 && r["daily"].is_null() && r["prompt"] == "Look whether it is done." && r["new_session"] == true && r["set_by"] == "owner" && r["effort"] == "high" && r["label"] == metered().as_str() && s(&r["due"]).ends_with('Z'), "{r}");
        let session = s(&r["session"]).to_string();
        let done = rig.go_with(&["timer", "add", "daily 09:00", "-", "-s", &session], "Two\nlines.\n");
        assert!(done.code == 0 && done.out.starts_with("Timer 2 is set for ") && done.out.contains(&format!(", then daily at 09:00, in session {session} on ")), "{} {}", done.out, done.err);
        fs::write(rig.home.join("p.txt"), "From a file.").unwrap();
        ok(&rig, &["timer", "add", "300d", "x"]);
        ok(&rig, &["timer", "add", "23h", "--file", rig.home.join("p.txt").to_str().unwrap(), "-c"]);
        no(&rig, &["timer", "add", "23h", "Said.", "--file", rig.home.join("p.txt").to_str().unwrap()], 2, "Give the prompt once");
        let all = timers(&rig);
        assert_eq!(all.iter().map(|t| (t["timer"].as_i64().unwrap(), s(&t["prompt"]))).collect::<BTreeMap<_, _>>(), BTreeMap::from([(1, "Look whether it is done."), (2, "Two\nlines."), (3, "x"), (4, "From a file.")]));
        assert_eq!(all.iter().filter(|t| t["session"] == session.as_str()).count(), 2);
        assert!(model.asked().is_empty());
        // Its session takes a name, and the list says it.
        ok(&rig, &["session", "rename", &session, "nightly"]);
        let out = rig.go(&["timer", "list"]).out;
        assert!(out.contains("session nightly") && out.contains("24 of 24 unattended runs are left") && out.ends_with(&format!("{RUNS}\n")), "{out}");
        // Changed by number, or all of them.
        for (line, why) in [(vec!["timer", "pause", "9"], "Project Alpha has no timer 9."), (vec!["timer", "pause", "x"], "timer pause needs the number of a timer, or all."), (vec!["timer", "remove", "-1"], "")] { assert_eq!(rig.json(&line).result()["exit"], 2, "{line:?} {why}"); }
        assert_eq!(ok(&rig, &["timer", "pause", "2"])["timers"][0]["paused"], "by you");
        assert!(rig.go(&["timer"]).out.contains("paused: by you"));
        assert_eq!(rig.go(&["timer", "pause", "all"]).out, "4 timers are paused. baryframe-cli timer resume wakes them.\n");
        let r = ok(&rig, &["timer", "resume", "2"]);
        assert!(r["timers"][0]["paused"].is_null() && r["timers"][0]["label"] == metered().as_str(), "{r}");
        assert_eq!(rig.go(&["timer", "remove", "3"]).out, "Timer 3 is removed from project Alpha.\n");
        assert_eq!(arr(&ok(&rig, &["timer", "remove", "all"])["timers"]).len(), 3);
        assert!(timers(&rig).is_empty());
        no(&rig, &["timer", "remove", "all"], 2, "Project Alpha has no timers.");
    }
    #[test]
    fn integrated_timer_rejects_unsaved_and_quarantined_state() {
        let (rig, model)=Rig::with_model();
        ok(&rig,&["timer","add","1h","Look."]);
        let file=rig.project().join(schedule::FILE);
        let before=fs::read(&file).unwrap();
        let obstruction=rig.project().join(format!("{}.new",schedule::FILE));
        fs::create_dir(&obstruction).unwrap();
        // Already unpaused; a disk reread alone was not proof the resume committed.
        no(&rig,&["timer","resume","1"],1,"could not be saved");
        assert_eq!(fs::read(&file).unwrap(),before);
        fs::remove_dir(&obstruction).unwrap();
        let mut broken:V=serde_json::from_slice(&before).unwrap();
        broken["tasks"][0]["paused"]=json!(true);
        broken["tasks"][0]["due"]=json!(unix()-5.0);
        let broken=broken.to_string();
        fs::write(&file,&broken).unwrap();
        no(&rig,&["timer","list"],1,"Timers quarantined");
        no(&rig,&["timer","run"],1,"Timers quarantined");
        no(&rig,&["timer","remove","1"],1,"Timers quarantined");
        assert_eq!(fs::read_to_string(&file).unwrap(),broken);
        assert!(model.asked().is_empty());
    }
    /// The next project does not open before the VM of the last one is down.
    #[cfg(unix)]
    #[test]
    fn each_project_has_its_vm_shut_down() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        ok(&rig, &["project", "create", "Beta"]);
        for p in ["Alpha", "Beta"] { ok(&rig, &["timer", "add", "1h", "$ touch a.txt\n\nDone.", "-p", p]); }
        for p in profile::projects(&rig.data()) { shift_in(&p, 1, -30.0) }
        let done = run(&rig, &[]);
        let ended: Vec<V> = done.lines().into_iter().filter(|e| e["type"] == "turn").collect();
        assert!(done.code == 0 && ended.len() == 2 && ended.iter().all(|e| e["status"] == "completed" && e["vm_started"] == true && e["vm_clean"] == true), "{}", done.out);
        assert_eq!((rig.boots(), rig.ends()), (2, 2));
    }
    #[test]
    fn what_is_due_runs_once_and_is_told_that_nobody_is_there() {
        let (rig, model) = Rig::with_model();
        let session = s(&ok(&rig, &["timer", "add", "1h", "The build is done."])["session"]).to_string();
        ok(&rig, &["timer", "add", "every", "2h", "Nothing new.", "-c"]);
        // Nothing is due yet.
        let r = run(&rig, &[]).result();
        assert!(r["ok"] == true && r["ran"] == json!([]) && r["waiting"] == json!([]) && r["next"]["timer"] == 1 && model.asked().is_empty(), "{r}");
        shift(&rig, 2, -60.0); shift(&rig, 1, -30.0);
        let done = run(&rig, &[]);
        let r = done.result();
        assert_eq!(arr(&r["ran"]).iter().map(|t| (t["timer"].as_i64().unwrap(), s(&t["status"]), s(&t["text"]), s(&t["session"]))).collect::<Vec<_>>(), [(2, "completed", "Nothing new.", session.as_str()), (1, "completed", "The build is done.", session.as_str())], "{}", done.out);
        assert_eq!(done.kinds().iter().filter(|k| ["start", "turn"].contains(&k.as_str())).count(), 4);
        let turn = done.lines().into_iter().find(|e| e["type"] == "turn").unwrap();
        assert!(turn["timer"] == 2 && turn["usage"]["requests"] == 1 && turn["vm_started"] == false && turn["billing"] == "metered", "{turn}");
        assert!(words(&model.asked()[0]["messages"][0]["content"]).starts_with("[Scheduled task 2 · set by the user on ") && r["next"]["timer"] == 2, "{r}");
        // The one that was for once is gone, and the other one waits for its next time.
        let left = timers(&rig);
        assert!(left.len() == 1 && left[0]["timer"] == 2 && left[0]["last"] == "completed", "{left:?}");
        assert_eq!(ok(&rig, &["timer", "list"])["runs_left"], 22);
        let shown = ok(&rig, &["session", "show", &session]);
        assert_eq!(arr(&shown["turns"]).iter().map(|t| s(&t["from"])).collect::<Vec<_>>(), ["timer 2", "timer 1"]);
        // For a person who sends the replies to a file, there is nothing else in it.
        shift(&rig, 2, -1.0);
        let done = rig.go(&["timer", "run"]);
        assert!(done.code == 0 && done.out == "Nothing new.\n" && done.err.contains("Timer 2 of project Alpha, due ") && done.err.contains("1 timer was run. The next is timer 2"), "{} {}", done.out, done.err);
    }
    #[test]
    fn a_timer_stays_on_its_model_or_does_not_run() {
        let (rig, model) = Rig::with_model();
        // Its label alone would fit two routes at two prices.
        let (other, named) = (provider::label_for("Anthropic", provider::MODELS[1].1), format!("anthropic/{}", provider::MODELS[1].1));
        ok(&rig, &["timer", "add", "1h", "One.", "--model", &named]);
        shift(&rig, 1, -1.0);
        // Another model is chosen in the settings, and the timer keeps its own.
        assert_eq!(rig.settings()["selected"], metered().as_str());
        assert_eq!(arr(&run(&rig, &[]).result()["ran"])[0]["label"], other.as_str());
        assert_eq!(model.asked()[0]["model"], provider::MODELS[1].1);
        // One that is billed per use waits where only a subscription is allowed. It is not paused for that.
        ok(&rig, &["timer", "add", "1h", "Two."]);
        shift(&rig, 2, -1.0);
        let r = run(&rig, &["--subscription"]).result();
        assert!(r["ok"] == true && r["ran"] == json!([]) && s(&r["waiting"][0]["why"]).contains("billed per use") && timers(&rig)[0]["paused"].is_null(), "{r}");
        // A model that is not offered any more is not replaced by another one.
        let f = rig.project().join(schedule::FILE);
        fs::write(&f, fs::read_to_string(&f).unwrap().replace(&metered(), "Model Of Yesterday")).unwrap();
        let r = no(&rig, &["timer", "run"], 1, "1 of 1 timer did not complete: timer 2 of Alpha: It is set for Model Of Yesterday, which is not offered now. The timer is paused.");
        assert_eq!(r["ran"][0]["status"], "not_ready");
        assert_eq!(timers(&rig)[0]["paused"], "set for Model Of Yesterday");
        assert!(run(&rig, &[]).result()["ok"] == true && model.asked().len() == 1);
        no(&rig, &["timer", "resume", "2"], 3, "which is not offered now");
        no(&rig, &["timer", "resume", "2", "--model", &other], 2, "2 models fit");
        assert_eq!(ok(&rig, &["timer", "resume", "2", "--model", &named])["timers"][0]["label"], other.as_str());
        assert_eq!(run(&rig, &[]).result()["ran"][0]["status"], "completed");
        // Without its key, or its session, one cannot start either.
        ok(&rig, &["timer", "add", "1h", "Three."]);
        let gone = s(&ok(&rig, &["timer", "add", "1h", "Four."])["session"]).to_string();
        for n in [3, 4] { shift(&rig, n, -1.0) }
        fs::remove_file(rig.project().join(format!("{gone}.jsonl"))).unwrap();
        ok(&rig, &["provider", "remove", "anthropic"]);
        let r = run(&rig, &[]).result();
        assert_eq!((r["exit"].as_i64(), arr(&r["ran"]).iter().map(|t| s(&t["status"])).collect::<Vec<_>>()), (Some(1), vec!["not_ready", "failed"]), "{r}");
        assert_eq!(timers(&rig).iter().map(|t| s(&t["paused"]).to_string()).collect::<Vec<_>>(), ["it could not start", "its chat could not be opened"]);
    }
    #[test]
    fn a_timer_that_keeps_failing_is_paused_and_a_day_has_only_so_many_runs() {
        let (rig, model) = Rig::with_model();
        ok(&rig, &["timer", "add", "every", "1h", "[fail 400 Not today.]"]);
        for n in 1..=3 {
            shift(&rig, 1, -1.0);
            let r = no(&rig, &["timer", "run"], 1, "Not today.");
            assert_eq!((r["ran"][0]["status"].clone(), timers(&rig)[0]["failed_in_a_row"].as_i64()), (json!("failed"), Some(n)), "{r}");
        }
        assert_eq!(timers(&rig)[0]["paused"], "3 runs in a row failed");
        assert_eq!(rig.json(&["config", "set", "wake_runs", "4"]).code, 0);
        for n in [2, 3] { ok(&rig, &["timer", "add", "1h", "Fine."]); shift(&rig, n, -1.0) }
        let r = run(&rig, &[]).result();
        assert!(r["ok"] == true && arr(&r["ran"]).len() == 1 && s(&r["waiting"][0]["why"]).starts_with("The 4 unattended runs that project Alpha may have in 24 hours"), "{r}");
        assert_eq!((model.asked().len(), timers(&rig).len()), (4, 2));
        // Off, none runs and none can be set.
        assert_eq!(rig.json(&["config", "set", "wake_timers", "off"]).code, 0);
        assert_eq!(run(&rig, &[]).result()["waiting"], json!([]));
        let chats = profile::chats(&rig.project()).len();
        let r = no(&rig, &["timer", "add", "1h", "Later."], 3, "Timers are off for project Alpha.");
        assert!(s(&r["hint"]).contains("wake_timers user") && profile::chats(&rig.project()).len() == chats, "{r}");
        assert!(rig.go(&["timer"]).out.contains("Timers are off for this project"));
    }
    #[test]
    fn a_watch_runs_what_comes_due_until_it_is_stopped() {
        let (mut rig, model) = Rig::with_model();
        ok(&rig, &["timer", "add", "1h", "On time."]);
        shift(&rig, 1, 1.5);
        let (halt, asked) = (rig.halt.clone(), model.watch(1));
        let t = thread::spawn(move || { asked(); thread::sleep(Duration::from_millis(1500)); halt.ask(); });
        let r = run(&rig, &["--watch"]).result();
        t.join().unwrap();
        assert!(r["exit"] == 130 && r["ran"][0]["text"] == "On time." && timers(&rig).is_empty(), "{r}");
        rig.halt = Halt::default();
        // Stopped in the middle of a turn, the timer counts as run, and its session keeps what was said.
        ok(&rig, &["timer", "add", "1h", "Never ends.\n[hang]"]);
        shift(&rig, 2, -1.0);
        let (halt, asked) = (rig.halt.clone(), model.watch(2));
        let t = thread::spawn(move || { asked(); halt.ask(); });
        let r = run(&rig, &["--watch"]).result();
        t.join().unwrap();
        assert!(r["exit"] == 130 && r["ran"][0]["status"] == "stopped" && timers(&rig).is_empty(), "{r}");
    }
    #[test]
    fn a_project_in_use_keeps_its_timers_for_later() {
        let (rig, model) = Rig::with_model();
        ok(&rig, &["timer", "add", "1h", "Later."]);
        shift(&rig, 1, -1.0);
        {
            let _mine = state::Hold::take(&rig.data(), &pick::places(&rig.data())[0].id, "x", json!({"command": "run"}), Duration::ZERO, &|| false).unwrap();
            let r = no(&rig, &["timer", "run"], 4, "1 timer is due, and the project is in use.");
            assert!(s(&r["waiting"][0]["why"]).starts_with("Another run is using this project: run"), "{r}");
            no(&rig, &["timer", "remove", "1"], 4, "Another run is using this project");
        }
        {
            let _window = crate::app::lock_as(&rig.data().join("desktop.lock"), true).unwrap();
            assert!(s(&no(&rig, &["timer", "run"], 4, "The Baryframe window is open")["hint"]).contains("runs the timers itself"));
        }
        assert!(model.asked().is_empty() && timers(&rig)[0]["paused"].is_null());
        assert_eq!(run(&rig, &[]).result()["ran"][0]["status"], "completed");
        // Those of all projects are listed and run together, but never those of an archived one.
        rig.go(&["project", "create", "Beta"]);
        for (n, p) in ["Alpha", "Beta"].iter().enumerate() { ok(&rig, &["timer", "add", "1h", &format!("Of {p}."), "-p", p]); assert_eq!(arr(&ok(&rig, &["timer", "--all"])["timers"]).len(), n + 1); }
        rig.go(&["project", "archive", "Beta"]);
        assert_eq!(arr(&ok(&rig, &["timer", "--all"])["timers"]).len(), 1);
        no(&rig, &["timer", "--all", "-p", "Alpha"], 2, "--all lists the timers of every project");
    }
    /// The model can set timers too, as far as the owner lets it, and here the owner hears of it.
    #[test]
    fn a_timer_that_a_session_sets_is_told_to_its_owner() {
        let (rig, _model) = Rig::with_model();
        let done = rig.json(&["run", "$ wake in 2h Look again.\n\nIt is set."]);
        assert_eq!(done.result()["ok"], true, "{}", done.out);
        let said: Vec<String> = done.lines().iter().filter(|e| e["type"] == "notice").map(|e| s(&e["text"]).to_string()).collect();
        assert!(said.iter().any(|t| t.starts_with("The session set timer 1 for ") && t.contains("): Look again.\n") && t.ends_with(RUNS)), "{said:?}");
        let t = timers(&rig).remove(0);
        assert!(t["set_by"] == "session" && t["label"] == metered().as_str(), "{t}");
        // Said once, not at every turn.
        assert!(!rig.go(&["run", "Hello."]).err.contains("The session set timer"));
    }
}
