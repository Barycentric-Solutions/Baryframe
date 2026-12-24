//! What happens to a project or a session as a whole: another name, the archive and the trash, a session that is made before
//! its first turn, and a session read back from its ledger.
use super::{engine::{kept, reserve, settings_app, Cut, Engine}, feed::{outcome, used, CHARS, LINES}, keep::before_asking, local::{self, Leave, Room}, manage::{columns, count, ended, free_name, meant, selected, settings, title, written}, out::{short, Look}, pick::{self, stem, Place}, run::{clock, read_file, read_input, Desk}, state, system, Answer, Ctx, No};
use crate::{app::App, arr, calls, commas, evidence, lifecycle, postbox, profile, py_strip, pystr, s, schedule, sidebar, truthy, words, V};
use serde_json::json;
use std::{path::{Path, PathBuf}, time::Instant};

/// The owner's word for what is not simply undone: the exact name, after --confirm or typed at the console.
pub fn confirmed(ctx: &Ctx, name: &str, what: &str, data: V) -> Result<String, No> {
    let said = match ctx.p.get("confirm") { Some(t) => Some(t.to_string()), None => ctx.ask(&format!("{what}\nType its name to go on, or nothing to leave it."), false)? };
    match said {
        Some(t) if py_strip(&t) == py_strip(name) => Ok(t),
        Some(_) => Err(No::new("denied", format!("That is not its name, which is {name}. Nothing was changed.")).with(data)),
        None => Err(No::new("denied", what).hint(format!("Add --confirm \"{name}\" to go ahead.")).with(data)),
    }
}
pub fn more(mut v: V, with: V) -> V { if let (Some(v), V::Object(with)) = (v.as_object_mut(), with) { v.extend(with) } v }
/// What the engine calls a time in UTC, spelled as everywhere else here.
fn utc(v: &V) -> V { v.as_str().map_or(V::Null, |t| json!(t.replace("+00:00", "Z"))) }

// ---- projects ----
pub fn project_status(ctx: &Ctx) -> Result<Answer, No> {
    let data = &ctx.world.data;
    let place = match ctx.p.word(0) { Some(word) => meant(ctx, word)?, None => pick::place(ctx)? };
    let (cfg, chats, chosen) = (settings(ctx)?, profile::chats(&place.folder), selected(data, &place));
    let (at, when) = chats.first().map_or((V::Null, String::new()), |c| written(c));
    // A set that is damaged is worth more than the rest of this.
    let (sets, damage) = match evidence::names(&place.folder) { Ok(all) => (all, None), Err(e) => (vec![], Some(e.msg())) };
    let timers = schedule::pending(&place.folder);
    let (waiting, paused): (Vec<_>, Vec<_>) = timers.iter().partition(|t| !truthy(&t["paused"]));
    let next = waiting.first().and_then(|t| t["due"].as_f64());
    let (mut open, by) = (pick::openings(&cfg, &place.id), state::holder(data, &place.id));
    // The other ways out are those of a VM.
    if place.local.is_some() { open.retain(|o| o == "mcp") }
    let (disk, bytes) = (place.folder.join("project.raw").is_file(), system::weight(&place.folder));
    let mut v = more(place.fields(), json!({"selected": chosen, "archived": place.archived, "sessions": chats.len(), "session": chats.first().map(|c| stem(c)), "updated": at, "vm_disk": disk, "disk_bytes": bytes, "network": open, "evidence": sets,
        "timers": timers.len(), "timers_paused": paused.len(), "next_timer": next.map(|t| crate::stamp(t as i64, 'T', "Z")), "path": place.folder.display().to_string(), "in_use": by}));
    if let Some(e) = &damage { v["evidence_error"] = json!(e) }
    let rows = [("Project", format!("{} ({}){}", place.name, place.id, if place.archived { ", archived" } else if chosen { ", used whenever none is named" } else { "" })),
        ("Sessions", chats.first().map_or("none yet".into(), |c| format!("{}, the last one {when}: {} · {}", chats.len(), stem(c), title(c, 60)))),
        match &place.local {
            Some(own) => ("Commands", format!("run in {}, on this computer{}", own.dir.display(), own.tools.iter().map(|t| format!(", and can read {}", t.display())).collect::<String>())),
            None => ("VM", format!("{}, {}", if disk { "has a disk" } else { "not started yet" }, if open.is_empty() { "isolated".to_string() } else { format!("can reach: {}", open.join(", ")) })),
        },
        ("Disk", system::size(bytes)), ("Evidence", damage.unwrap_or_else(|| if sets.is_empty() { "none".into() } else { sets.join(", ") })),
        ("Timers", match (timers.len(), next) { (0, _) => "none".into(), (n, None) => format!("{n}, all paused"), (n, Some(t)) => format!("{n}, the next one {}{}", crate::local_minute(t), if paused.is_empty() { String::new() } else { format!(", {} paused", paused.len()) }) }),
        ("In use", by.map_or("no".into(), |b| format!("by {} since {}", s(&b["command"]), s(&b["started"])))), ("Folder", place.folder.display().to_string())];
    Ok(Answer::new(v, columns(&rows.map(|(k, x)| vec![k.to_string(), x]))))
}
pub fn project_rename(ctx: &Ctx) -> Result<Answer, No> {
    let (data, was) = (&ctx.world.data, meant(ctx, ctx.p.word(0).unwrap_or_default())?);
    let name = sidebar::label(ctx.p.word(1).unwrap_or_default(), 80, false).map_err(No::usage)?;
    let _mine = reserve(ctx, &was.id, json!({"command": ctx.command, "project": was.id}))?;
    let _held = state::settings_lock(data).map_err(|e| No::failed(e.to_string()))?;
    free_name(&pick::places(data), &name, &was.id)?;
    profile::rename_project(was.root(), &was.folder, &name).map_err(No::failed)?;
    let now = Place { name, ..was.clone() };
    Ok(Answer::new(more(now.fields(), json!({"previous_name": was.name})), format!("Project {} is called {} now.", was.name, now.name)))
}
pub fn project_archive(ctx: &Ctx) -> Result<Answer, No> { shelve(ctx, true) }
pub fn project_restore(ctx: &Ctx) -> Result<Answer, No> { shelve(ctx, false) }
/// Into the archive or out of it. One that is there already is left as it is: its timers are paused only by a real change.
fn shelve(ctx: &Ctx, away: bool) -> Result<Answer, No> {
    let place = meant(ctx, ctx.p.word(0).unwrap_or_default())?;
    let _mine = reserve(ctx, &place.id, json!({"command": ctx.command, "project": place.id}))?;
    let place = Place::read(&place.folder).ok_or_else(|| No::usage(format!("Project {} is no longer there.", place.name)))?;
    if away && !place.archived { withdraw(ctx, &place) }
    let done = if place.archived == away { json!({"paused": 0}) } else if away { lifecycle::archive(place.root(), &place.folder, false, None).map_err(|e| No::failed(e.msg()))? } else { lifecycle::restore(place.root(), &place.folder, false).map_err(|e| No::failed(e.msg()))? };
    let n = done["paused"].as_u64().unwrap_or(0) as usize;
    let text = match (place.archived == away, away) {
        (true, true) => format!("Project {} was archived already.", place.name), (true, false) => format!("Project {} was not archived.", place.name),
        (_, true) if place.local.is_some() => format!("Project {} is archived. Its sessions stay as they are, and so does the folder it works in.", place.name),
        (_, true) => format!("Project {} is archived. Its sessions, its VM's disk and its evidence stay as they are.", place.name), (_, false) => format!("Project {} is open again.", place.name),
    } + &if n > 0 { format!(" {} paused. baryframe-cli timer resume wakes a timer.", count(n, "timer is", "timers are")) } else { String::new() };
    Ok(Answer::new(more(place.fields(), json!({"archived": away, "timers_paused": n})), text))
}
/// Takes back what commands were allowed in the folder of a project that goes out of use. The next run gives it to them again.
fn withdraw(ctx: &Ctx, place: &Place) {
    let Some(room) = Room::of(place, &Leave { ask: true, net: false, confined: true }).filter(|r| r.calls().is_dir()) else { return };
    ctx.say("Taking back what commands were allowed in the folder");
    if let Err(e) = ctx.world.cages.release(&room) { ctx.notice(&format!("Something in {} keeps a permission that commands of this project had. Nothing else uses it. {}", room.dir.display(), e.msg())) }
}
/// What the folder of this computer means for a project that is about to go.
fn stays(workdir: &V) -> String { workdir.as_str().map_or(String::new(), |d| format!(" The folder {d} and everything in it stays as it is.")) }
pub fn project_trash(ctx: &Ctx) -> Result<Answer, No> {
    let place = meant(ctx, ctx.p.word(0).unwrap_or_default())?;
    before_asking(ctx, &place.id)?;
    let sets = evidence::names(&place.folder).unwrap_or_default();
    let holds = json!({"sessions": profile::chats(&place.folder).len(), "vm_disk": place.folder.join("project.raw").is_file(), "evidence": sets, "disk_bytes": system::weight(&place.folder)});
    let what = format!("Project {} would go to the trash with {}{}. baryframe-cli trash restore brings it back.{}", place.name, count(holds["sessions"].as_u64().unwrap_or(0) as usize, "session", "sessions"),
        if holds["vm_disk"] == true { " and its VM's disk" } else { "" }, stays(&place.fields()["workdir"]));
    let name = confirmed(ctx, &place.name, &what, more(place.fields(), holds.clone()))?;
    let _mine = reserve(ctx, &place.id, json!({"command": ctx.command, "project": place.id}))?;
    withdraw(ctx, &place);
    let done = lifecycle::trash(place.root(), &place.folder, &name, false, None).map_err(|e| No::failed(e.msg()))?;
    Ok(Answer::new(more(place.fields(), more(holds, json!({"deleted_at": utc(&done["deleted_at"]), "timers_paused": done["paused_timers"]}))),
        format!("Project {} is in the trash. baryframe-cli trash restore {} brings it back.", place.name, place.id)))
}

// ---- the trash ----
/// All that is in the trash: the engine's record of each project, and the folder that it goes back to. Those that work in a folder of
/// this computer have a trash of their own.
fn thrown(data: &Path) -> Vec<(PathBuf, V)> { [data.to_path_buf(), local::shelf(data)].iter().flat_map(|root| lifecycle::list_trash(root).into_iter().map(|r| (root.clone(), r))).collect() }
/// The same as projects, so that a word finds one of them in the way that it finds one outside.
pub fn gone(data: &Path) -> Vec<Place> { thrown(data).iter().map(|(_, r)| Place { folder: Default::default(), id: s(&r["id"]).into(), name: pystr(&r["name"]), archived: false, local: None }).collect() }
/// One of them, as its record says.
fn trashed(ctx: &Ctx, root: &Path, r: &V) -> V {
    let (gone, folder) = (&r["will_remove"], root.join(lifecycle::TRASH).join(s(&r["id"])));
    let mut v = json!({"project": r["id"], "project_name": r["name"], "execution": "vm", "deleted_at": utc(&r["deleted_at"]), "sessions": gone["chats"], "vm_disk": gone["vm_disk"], "evidence": gone["evidence_sets"], "disk_bytes": system::weight(&folder)});
    if root != ctx.world.data { v["execution"] = json!("local"); v["workdir"] = profile::project_meta(&folder)["local"]["dir"].clone() }
    v
}
pub fn trash_list(ctx: &Ctx) -> Result<Answer, No> {
    let all: Vec<V> = thrown(&ctx.world.data).iter().map(|(root, r)| trashed(ctx, root, r)).collect();
    let rows: Vec<Vec<String>> = all.iter().map(|r| vec![s(&r["project"]).into(), s(&r["project_name"]).into(), format!("since {}", crate::cut(s(&r["deleted_at"]), 10)), count(r["sessions"].as_u64().unwrap_or(0) as usize, "session", "sessions"), system::size(r["disk_bytes"].as_u64().unwrap_or(0)), s(&r["workdir"]).into()]).collect();
    Ok(Answer::new(json!({"trash": all}), if rows.is_empty() { "The trash is empty.".into() } else { columns(&rows) }))
}
/// The project in the trash that a word means.
fn meant_there(ctx: &Ctx, word: &str) -> Result<(PathBuf, V), No> {
    let data = &ctx.world.data;
    let one = pick::named(&gone(data), word)?.ok_or_else(|| No::usage(format!("There is no project {word} in the trash.")).hint("baryframe-cli trash list shows what is there."))?;
    thrown(data).into_iter().find(|(_, r)| r["id"] == one.id.as_str()).ok_or_else(|| No::failed("The project was taken out of the trash meanwhile."))
}
pub fn trash_restore(ctx: &Ctx) -> Result<Answer, No> {
    let (data, (root, r)) = (&ctx.world.data, meant_there(ctx, ctx.p.word(0).unwrap_or_default())?);
    let id = s(&r["id"]);
    let _mine = reserve(ctx, id, json!({"command": ctx.command, "project": id}))?;
    let done = lifecycle::restore_trash(&root, id, false).map_err(|e| No::failed(e.msg()))?;
    let place = Place::read(&root.join(id)).ok_or_else(|| No::failed("The project could not be read back."))?;
    let n = done["paused"].as_u64().unwrap_or(0) as usize;
    let mut text = format!("Project {} is back{}.", place.name, if place.archived { ", in the archive as before" } else { "" });
    if n > 0 { text += &format!(" {} paused.", count(n, "timer is", "timers are")) }
    // Its name may have been given to another one meanwhile.
    if free_name(&pick::places(data), &place.name, id).is_err() { text += &format!(" Another project has the same name, so use its ID, {id}, or rename one of them.") }
    Ok(Answer::new(more(place.fields(), json!({"archived": place.archived, "timers_paused": n})), text))
}
pub fn trash_purge(ctx: &Ctx) -> Result<Answer, No> {
    let (root, r) = meant_there(ctx, ctx.p.word(0).unwrap_or_default())?;
    let (id, name, fields) = (s(&r["id"]), pystr(&r["name"]), trashed(ctx, &root, &r));
    let what = format!("Project {name} would be deleted for good: {}{}, {} in all. Nothing brings it back.{}", count(fields["sessions"].as_u64().unwrap_or(0) as usize, "session", "sessions"), if fields["execution"] == "vm" { ", its VM's disk and its evidence" } else { "" },
        system::size(fields["disk_bytes"].as_u64().unwrap_or(0)), stays(&fields["workdir"]));
    let word = confirmed(ctx, &name, &what, fields.clone())?;
    {
        let _mine = reserve(ctx, id, json!({"command": ctx.command, "project": id}))?;
        lifecycle::purge_trash(&root, id, &word, false).map_err(|e| No::failed(e.msg()))?;
    }
    state::forget(&ctx.world.data, id);
    Ok(Answer::new(fields, format!("Project {name} is deleted for good.")))
}

// ---- sessions ----
/// Gives a session the name its owner chose, which the window shows and other sessions of the project know it by. Returns the
/// one it had. A session without a file gets one.
fn call_it(app: &mut App, place: &Place, chat: &Path, name: &str) -> Result<Option<String>, No> {
    let mut mail = postbox::Mail::new(&app.config, chat, &profile::chats(&place.folder));
    let was = mail.names.iter().find(|n| n.0 == stem(chat)).map(|n| n.1.clone());
    // The engine takes one word. It says itself what is wrong with any other.
    let word = if name.split_whitespace().count() == 1 { name.trim() } else { "-" };
    mail.admin(&mut app.config, &format!("name {word}")).map_err(No::usage)?;
    app.save();
    Ok(was)
}
pub fn session_new(ctx: &Ctx) -> Result<Answer, No> {
    let mut desk = Desk::open(ctx, false)?;
    let (place, chat) = (desk.place.clone(), desk.engine.app.chat.clone());
    let made = (|| {
        if let Some(name) = ctx.p.get("name") { call_it(&mut desk.engine.app, &place, &chat, name)?; kept(ctx)? }
        // The note says what the session is for, and makes its file.
        desk.note().map_err(|e| No::failed(format!("The session could not be written. {e}")))
    })();
    let v = more(desk.fields(), json!({"name": ctx.p.get("name").map(str::trim), "path": chat.display().to_string()}));
    let _ = desk.engine.close(ctx);
    made?;
    let id = stem(&chat);
    Ok(Answer::new(v.clone(), format!("Session {id} is ready in {}, for {}.\nbaryframe-cli run --session {id} \"...\" gives it a prompt.", place.name, s(&v["label"]))))
}
pub fn session_rename(ctx: &Ctx) -> Result<Answer, No> {
    let (place, chat) = pick::session_or_newest(ctx, ctx.p.word(0))?;
    let name = ctx.p.word(1).unwrap_or_default();
    let mut app = settings_app(ctx)?;
    let was = call_it(&mut app, &place, &chat, name)?;
    kept(ctx)?;
    let (id, name) = (stem(&chat), name.trim());
    Ok(Answer::new(more(place.fields(), json!({"session": id, "name": name, "previous_name": was})), format!("Session {id} is called {name} now.")))
}
/// Ends the context of a session with a summary of it, from which the next turn goes on: one that its model writes now, or the
/// owner's own. The whole transcript stays in the ledger.
pub fn session_compact(ctx: &Ctx) -> Result<Answer, No> {
    let own = match ctx.p.get("file") { None => None, Some("-") => Some(read_input(ctx)?), Some(f) => Some(read_file(f)?) };
    if own.as_ref().is_some_and(|t| t.trim().is_empty()) { return Err(No::usage("The summary is empty.")) }
    if own.is_some() && ["model", "effort", "timeout"].iter().any(|o| ctx.p.has(o)) { return Err(No::usage("--file gives the summary itself, so no model writes one.")) }
    let limit = ctx.p.time("timeout")?;
    let (place, chat) = pick::session_or_newest(ctx, ctx.p.word(0))?;
    let id = stem(&chat);
    let empty = || No::usage(format!("Session {id} is empty, so there is nothing to sum up."));
    if pick::peek(&chat)?.messages.is_empty() { return Err(empty()) }
    let used = |app: &App| app.session().lock().unwrap().used;
    let Some(text) = own else {
        let began = Instant::now();
        let mut desk = Desk::open(&ctx.like(ctx.p.clone().with("project", &place.id).with("session", &id)), false)?;
        let (v, before) = (desk.fields(), used(&desk.engine.app));
        ctx.feed.borrow_mut().fresh();
        desk.engine.app.summarize();
        if !desk.engine.app.busy {
            let said = std::mem::take(&mut ctx.feed.borrow_mut().said);
            let _ = desk.engine.close(ctx);
            return Err(No::not_ready(if said.is_empty() { "The model could not be used.".into() } else { said.join("\n") }).hint("baryframe-cli doctor checks what a turn needs.").with(v))
        }
        let cut = desk.engine.pump(ctx, limit.map(|d| began + d));
        let tally = std::mem::take(&mut ctx.feed.borrow_mut().tally);
        let (memory, now) = { let sess = desk.engine.app.session(); let x = sess.lock().unwrap(); (x.memory.clone(), x.used) };
        let _ = desk.engine.close(ctx);
        let v = more(v, json!({"source": "model", "text": if tally.handoffs > 0 { json!(memory) } else { V::Null }, "usage": tally.usage.json(), "context_before": before, "context_after": now}));
        if tally.handoffs == 0 {
            let (status, why) = if tally.stopped { if cut == Some(Cut::Timeout) { ("timeout", "Stopped, because the time was up.".into()) } else { ("stopped", "Stopped.".into()) } } else { ("failed", tally.error.unwrap_or("The model wrote no summary.".into())) };
            return Err(No::new(status, why).hint("The session's context is as it was.").with(v))
        }
        ctx.say(&format!("Session {id} goes on from this summary. Its context was {} tokens and is about {} now.", commas(before), commas(now)));
        return Ok(Answer::new(v, memory).looks(Look::Reply))
    };
    let engine = Engine::open(ctx, &place, json!({"command": ctx.command, "project": place.id, "project_name": place.name, "session": id}))?;
    let (mut engine, before) = engine.then(ctx, |e| { e.app.open_chat(&place.folder, Some(&chat)).map_err(|e| No::failed(e.msg()))?; Ok(used(&e.app)) })?;
    let done = engine.app.memory_save(&text);
    let (memory, now, saved) = { let sess = engine.app.session(); let x = sess.lock().unwrap(); (x.memory.clone(), x.used, kept(ctx)) };
    let _ = engine.close(ctx);
    saved?;
    if !done && memory != text.trim() { return Err(No::failed("The summary could not be saved.")) }
    let v = more(place.fields(), json!({"session": id, "source": "owner", "text": memory, "usage": V::Null, "context_before": before, "context_after": now}));
    Ok(Answer::new(v, format!("Session {id} goes on from your summary.")))
}
/// The turns of a session, from its ledger: what was asked, each reply with the commands in it and what they gave back, and how
/// it ended.
pub fn turns(events: &[V]) -> Vec<V> {
    let starts = |e: &V| e["kind"] == "cli_thread" || e["kind"] == "message" && truthy(&e["human"]);
    let at: Vec<usize> = (0..events.len()).filter(|i| starts(&events[*i])).chain([events.len()]).collect();
    at.windows(2).map(|w| turn(&events[w[0]..w[1]])).collect()
}
fn turn(events: &[V]) -> V {
    let first = &events[0];
    if first["kind"] == "cli_thread" {
        return json!({"prompt": first["prompt"], "from": "project cli", "steps": [{"model": first["model"], "text": pystr(&first["answer"]).trim(), "usage": null, "calls": []}], "status": "completed", "error": "", "seconds": null, "handoffs": 0})
    }
    let (mut steps, mut spent, mut seconds, mut handoffs) = (Vec::<V>::new(), V::Null, V::Null, 0);
    for e in &events[1..] {
        let v = &e["value"];
        // The newest call that has an ID is meant.
        let place = |steps: &[V], id: &V| steps.iter().enumerate().rev().find_map(|(i, x)| arr(&x["calls"]).iter().position(|c| c["id"] == *id).map(|j| (i, j)));
        match s(&e["kind"]) {
            "usage" if !truthy(&e["helper"]) => spent = used(e),
            "message" if v["role"] == "assistant" => {
                let calls: Vec<V> = calls(&v["content"]).iter().map(|c| json!({"id": c["id"], "name": "shell", "script": c["input"].get("script").map(pystr).unwrap_or_default(), "ran": false, "ok": null, "exit": null, "output": null})).collect();
                steps.push(json!({"model": e["model"], "text": words(&v["content"]), "usage": spent.take(), "calls": calls}));
            }
            "action" if v["state"] == "started" => if let Some((i, j)) = place(&steps, &v["id"]) { let c = &mut steps[i]["calls"][j]; c["ran"] = json!(true); c["name"] = v["cmd"].clone() },
            "message" if !truthy(&e["internal"]) => for p in arr(&v["content"]).iter().filter(|p| p["type"] == "tool_result") {
                let Some((i, j)) = place(&steps, &p["tool_use_id"]) else { continue };
                let (c, text) = (&mut steps[i]["calls"][j], pystr(&p["content"]));
                let (exit, output) = if c["ran"] == true && c["name"] == "shell" { outcome(&text) } else { (None, text.as_str()) };
                (c["ok"], c["exit"], c["output"]) = (json!(!truthy(&p["is_error"])), json!(exit), json!(output));
            },
            "memory" => handoffs += 1,
            "elapsed" => seconds = v.clone(),
            _ => {}
        }
    }
    let from = if truthy(&first["scheduled"]) { format!("timer {}", pystr(&first["scheduled"])) } else if truthy(&first["remote"]) { "remote".into() } else { "owner".into() };
    let (status, error) = ended(events);
    json!({"prompt": words(&first["value"]["content"]), "from": from, "steps": steps, "status": status, "error": error, "seconds": seconds, "handoffs": handoffs})
}
/// The same for a person, as Markdown, so that it is also a document when it is sent to a file.
fn transcript(turns: &[V], whole: bool) -> String {
    let mut out: Vec<String> = vec![];
    for t in turns {
        out.push(format!("## You{}\n\n{}", if t["from"] == "owner" { String::new() } else { format!(" ({})", s(&t["from"])) }, s(&t["prompt"]).trim_end()));
        let mut who = V::Null;
        for x in arr(&t["steps"]) {
            if x["model"] != who { who = x["model"].clone(); out.push(format!("## {}", who.as_str().unwrap_or("The model"))) }
            let text = s(&x["text"]).trim();
            if !text.is_empty() { out.push(text.into()) }
            for c in arr(&x["calls"]) {
                let (output, left) = if whole { (s(&c["output"]).trim_end().to_string(), 0) } else { short(s(&c["output"]), LINES, CHARS) };
                let mut lines: Vec<String> = s(&c["script"]).trim_end().lines().enumerate().map(|(i, l)| format!("{}{l}", if i == 0 { "$ " } else { "  " })).chain(output.lines().map(String::from)).collect();
                let mut end = vec![];
                if left > 0 { end.push(format!("{left} more lines")) }
                if c["ran"] != true { end.push("never ran".into()) } else if let Some(n) = c["exit"].as_i64().filter(|n| *n != 0) { end.push(format!("exit {n}")) }
                if !end.is_empty() { lines.push(format!("[{}]", end.join(", "))) }
                out.push(lines.iter().map(|l| format!("    {l}").trim_end().to_string()).collect::<Vec<_>>().join("\n"));
            }
        }
        let mut end = vec![s(&t["status"]).replace('_', " ")];
        if let Some(n) = t["seconds"].as_f64() { end.push(clock(n)) }
        if t["status"] == "failed" { end.push(s(&t["error"]).into()) }
        out.push(format!("({})", end.join(", ")));
    }
    out.join("\n\n")
}
pub fn session_show(ctx: &Ctx) -> Result<Answer, No> {
    let last = match ctx.p.number("last")? { Some(n) if n < 1 => return Err(No::usage("--last needs a number of turns from 1.")), n => n.map_or(usize::MAX, |n| n as usize) };
    let (place, chat) = pick::session_or_newest(ctx, ctx.p.word(0))?;
    let (x, id) = (pick::peek(&chat)?, stem(&chat));
    let all = turns(&x.events);
    let shown = &all[all.len().saturating_sub(last)..];
    let name = pick::names(&settings(ctx)?, &place).into_iter().find(|n| n.0 == id).map(|n| n.1);
    let text = if all.is_empty() { format!("Session {id} has no turn yet.") } else { transcript(shown, ctx.p.has("verbose")) };
    Ok(Answer::new(more(place.fields(), json!({"session": id, "name": name, "turns_in_all": all.len(), "turns": shown})), text).looks(Look::Record))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{fixture::{has_disk, metered}, tests::{files, Rig}};
    use std::{fs, time::Duration};
    fn has(r: &V, want: &[(&str, V)]) { for (k, v) in want { assert_eq!(r[k], *v, "{k} of {r}") } }
    fn made(rig: &Rig, name: &str) -> String { s(&rig.json(&["project", "create", name]).result()["project"]).to_string() }

    #[test]
    fn a_project_is_renamed_archived_and_opened_again() {
        let rig = Rig::new();
        let (a, _) = (made(&rig, "Alpha"), made(&rig, "Beta"));
        for (line, why) in [(["Alpha", "beta"], "There is already a project Beta."), (["Alpha", " "], "Project name must be 1 to 80"), (["Gamma", "x"], "There is no project Gamma.")] {
            let r = rig.json(&["project", "rename", line[0], line[1]]).result();
            assert!(r["exit"] == 2 && s(&r["error"]).starts_with(why), "{r}");
        }
        has(&rig.json(&["project", "rename", "alpha", " Alpha Two "]).result(), &[("project", json!(a)), ("project_name", json!("Alpha Two")), ("previous_name", json!("Alpha"))]);
        // Only the spelling changes.
        assert_eq!(rig.json(&["project", "rename", "alpha two", "ALPHA"]).code, 0);
        schedule::add(&rig.data().join(&a), "abc.jsonl", "in 5h look", "you", None, "m").unwrap();
        has(&rig.json(&["project", "archive", "ALPHA"]).result(), &[("archived", json!(true)), ("timers_paused", json!(1)), ("project", json!(a))]);
        // It was the one used when none is named. The only one left takes its place until it is back.
        assert_eq!(rig.json(&["project", "status"]).result()["project_name"], "Beta");
        let r = rig.json(&["run", "x", "--project", "ALPHA"]).result();
        assert!(r["exit"] == 2 && s(&r["hint"]).contains(&format!("project restore {a}")), "{r}");
        assert!(!rig.go(&["project"]).out.contains("ALPHA") && rig.go(&["project", "--all"]).out.contains("archived"));
        has(&rig.json(&["project", "archive", "ALPHA"]).result(), &[("archived", json!(true)), ("timers_paused", json!(0))]);
        has(&rig.json(&["project", "restore", &a]).result(), &[("archived", json!(false)), ("timers_paused", json!(1))]);
        has(&rig.json(&["project", "status"]).result(), &[("project_name", json!("ALPHA")), ("selected", json!(true)), ("timers", json!(1)), ("timers_paused", json!(1)), ("next_timer", V::Null)]);
        // Restoring one that is open does not touch its timers.
        schedule::hold(&rig.data().join(&a), "all", "", "m");
        has(&rig.json(&["project", "restore", "ALPHA"]).result(), &[("timers_paused", json!(0))]);
        let r = rig.json(&["project", "status", "ALPHA"]).result();
        assert!(r["next_timer"].is_string() && r["timers_paused"] == 0, "{r}");
    }
    #[test]
    fn the_trash_takes_a_project_only_by_its_name_and_gives_it_back() {
        let mut rig = Rig::new();
        let (a, b) = (made(&rig, "Alpha"), made(&rig, "Beta"));
        fs::write(rig.data().join(&a).join("aaaa11112222333344.jsonl"), "").unwrap();
        let r = rig.json(&["project", "trash", "Alpha"]).result();
        has(&r, &[("exit", json!(7)), ("status", json!("denied")), ("project", json!(a)), ("sessions", json!(1)), ("vm_disk", json!(false)), ("hint", json!("Add --confirm \"Alpha\" to go ahead."))]);
        assert!(s(&r["error"]).contains("would go to the trash with 1 session."), "{r}");
        assert_eq!(rig.json(&["project", "trash", "Alpha", "--confirm", "alpha"]).code, 7);
        assert!(rig.data().join(&a).is_dir() && !rig.data().join(".trash").exists());
        has(&rig.json(&["project", "trash", "Alpha", "--confirm", "Alpha"]).result(), &[("project_name", json!("Alpha")), ("timers_paused", json!(0)), ("sessions", json!(1))]);
        assert!(!rig.data().join(&a).exists());
        let list = rig.json(&["trash"]).result();
        has(&list["trash"][0], &[("project", json!(a)), ("project_name", json!("Alpha")), ("sessions", json!(1))]);
        assert!(s(&list["trash"][0]["deleted_at"]).ends_with('Z') && rig.go(&["trash", "list"]).out.contains("Alpha"));
        // Another project got its name meanwhile.
        made(&rig, "alpha");
        assert!(s(&rig.json(&["trash", "restore", "nothing"]).result()["error"]).contains("in the trash"));
        let done = rig.go(&["trash", "restore", &a[..6]]);
        assert!(done.code == 0 && done.out.contains(&format!("Another project has the same name, so use its ID, {a}")), "{}", done.err);
        assert_eq!(files(&rig.data().join(&a)), ["aaaa11112222333344.jsonl", "project.json"]);
        // A person is asked. Nothing typed, or another name, leaves it where it is.
        for (typed, code) in [("", 7), ("Bet", 7), ("Beta", 0)] {
            rig.says = Some(vec![typed.into()]);
            let done = rig.go(&["project", "trash", &b]);
            assert_eq!((done.code, rig.data().join(&b).exists()), (code, code != 0), "{}", done.err);
            assert!(done.err.starts_with("Project Beta would go to the trash") && done.err.contains("Type its name to go on"), "{}", done.err);
        }
        // A program is not asked, even at a console.
        rig.says = Some(vec!["Beta".into()]);
        let r = rig.json(&["trash", "purge", "Beta"]).result();
        assert!(r["exit"] == 7 && s(&r["error"]).contains("Nothing brings it back."), "{r}");
        assert_eq!(rig.go(&["trash", "purge", "Beta"]).out, "Project Beta is deleted for good.\n");
        assert!(rig.json(&["trash"]).result()["trash"] == json!([]) && files(&rig.data().join(".cli")).iter().all(|n| !n.contains(&b)), "{:?}", files(&rig.data().join(".cli")));
    }
    #[test]
    fn a_project_in_use_is_left_alone() {
        let rig = Rig::new();
        let a = made(&rig, "Alpha");
        let hold = state::Hold::take(&rig.data(), &a, "r1", json!({"command": "run"}), Duration::ZERO, &|| false).unwrap();
        for line in [vec!["project", "rename", "Alpha", "B"], vec!["project", "archive", "Alpha"], vec!["project", "trash", "Alpha", "--confirm", "Alpha"]] {
            has(&rig.json(&line).result(), &[("exit", json!(4)), ("status", json!("busy"))]);
        }
        let r = rig.json(&["project", "status"]).result();
        has(&r, &[("project_name", json!("Alpha")), ("archived", json!(false))]);
        assert_eq!(r["in_use"]["run"], "r1");
        drop(hold);
        assert_eq!(rig.json(&["project", "status"]).result()["in_use"], V::Null);
    }
    #[test]
    fn a_session_made_beforehand_keeps_its_model_effort_and_name() {
        let (rig, codex) = Rig::with_plan();
        let project = rig.project();
        for (line, code) in [(vec!["--name", "two words"], 2), (vec!["--name", "all"], 2), (vec!["--effort", "extreme"], 2), (vec!["--model", "nothing"], 2)] {
            let done = rig.json(&[&["session", "new"][..], &line].concat());
            assert_eq!(done.code, code, "{line:?}: {}", done.out);
        }
        assert_eq!(files(&project), ["project.json"]);
        let r = rig.json(&["session", "new", "--effort", "high", "--name", "Parser"]).result();
        has(&r, &[("name", json!("Parser")), ("effort", json!("high")), ("provider", json!("codex")), ("billing", json!("subscription"))]);
        let id = s(&r["session"]).to_string();
        assert!(codex.sent().is_empty() && !has_disk(&project) && Path::new(s(&r["path"])).is_file());
        has(&rig.json(&["session", "status", "parser"]).result(), &[("session", json!(id)), ("last_turn", json!("empty")), ("model", json!("gpt-test")), ("turns", json!(0))]);
        // The owner chooses another model afterwards. This session was made for the plan's.
        let mut cfg = rig.settings();
        cfg["selected"] = json!(metered());
        rig.configure(cfg);
        let r = rig.json(&["run", "-s", "parser", "Hello."]).result();
        has(&r, &[("status", json!("completed")), ("session", json!(id)), ("provider", json!("codex")), ("effort", json!("high")), ("text", json!("Hello."))]);
        has(&rig.json(&["session", "rename", &id[..8], "Lexer"]).result(), &[("name", json!("Lexer")), ("previous_name", json!("Parser")), ("session", json!(id))]);
        assert_eq!(rig.json(&["session"]).result()["sessions"][0]["name"], "Lexer");
        assert_eq!(rig.json(&["session", "new", "--name", "lexer", "--model", "codex/gpt-test"]).code, 2);
        assert_eq!(profile::chats(&project).len(), 1);
    }
    #[cfg(unix)]
    #[test]
    fn a_session_is_read_back_as_it_happened() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        let first = rig.json(&["run", "Looking.\n$ echo one > a.txt; cat a.txt\n$ seq 30; exit 3\n\nDone: {}"]).result();
        rig.json(&["run", "-c", "[fail 400 No.]"]);
        let r = rig.json(&["session", "show"]).result();
        has(&r, &[("session", first["session"].clone()), ("turns_in_all", json!(2)), ("name", V::Null)]);
        let (a, b) = (&r["turns"][0], &r["turns"][1]);
        has(a, &[("status", json!("completed")), ("from", json!("owner")), ("error", json!("")), ("handoffs", json!(0))]);
        assert!(s(&a["prompt"]).starts_with("Looking.\n$ echo") && a["seconds"].is_number());
        let (one, two) = (&a["steps"][0]["calls"][0], &a["steps"][0]["calls"][1]);
        has(one, &[("name", json!("shell")), ("script", json!("echo one > a.txt; cat a.txt")), ("ran", json!(true)), ("ok", json!(true)), ("exit", json!(0)), ("output", json!("one\n"))]);
        has(two, &[("exit", json!(3)), ("ran", json!(true))]);
        assert_eq!((s(&a["steps"][0]["text"]), &a["steps"][0]["usage"]["cache_read_tokens"], arr(&a["steps"]).len()), ("Looking.", &json!(100), 2));
        assert!(s(&a["steps"][1]["text"]).starts_with("Done: Exit 3") && a["steps"][1]["calls"] == json!([]));
        assert!(b["status"] == "failed" && s(&b["error"]).contains("No.") && b["steps"] == json!([]), "{b}");
        assert_eq!(rig.json(&["session", "show", "--last", "1"]).result()["turns"], json!([b]));
        assert_eq!(rig.json(&["session", "show", "--last", "0"]).code, 2);
        let text = rig.go(&["session", "show"]).out;
        let id = provider_model();
        assert!(text.starts_with("## You\n\nLooking.\n$ echo") && text.contains(&format!("\n\n## {id}\n\nLooking.\n\n    $ echo one > a.txt; cat a.txt\n    one\n\n    $ seq 30; exit 3\n    1\n")), "{text}");
        assert!(text.contains("    12\n    [18 more lines, exit 3]\n\nDone: Exit 3") && text.contains("\n\n(completed, ") && text.trim_end().ends_with("No.)"), "{text}");
        assert!(rig.go(&["session", "show", "-v"]).out.contains("    30\n    [exit 3]"));
    }
    #[cfg(unix)]
    fn provider_model() -> &'static str { crate::provider::MODELS[0].1 }
    #[test]
    fn a_session_goes_on_from_a_summary() {
        let (rig, model) = Rig::with_model();
        let r = rig.json(&["session", "compact"]).result();
        assert!(r["exit"] == 2 && r["error"] == "Project Alpha has no session yet.", "{r}");
        let blank = s(&rig.json(&["session", "new"]).result()["session"]).to_string();
        let r = rig.json(&["session", "compact", &blank]).result();
        assert!(r["exit"] == 2 && s(&r["error"]).ends_with("is empty, so there is nothing to sum up."), "{r}");
        let id = s(&rig.json(&["run", "The word is apricot."]).result()["session"]).to_string();
        // Its model writes it, and is given all that was said.
        let done = rig.json(&["session", "compact", &id]);
        let r = done.result();
        has(&r, &[("ok", json!(true)), ("session", json!(id)), ("source", json!("model")), ("label", json!(metered()))]);
        let summary = s(&r["text"]).to_string();
        assert!(!summary.is_empty() && r["usage"]["requests"] == 1 && done.kinds().contains(&"handoff".to_string()), "{}", done.out);
        assert!(model.asked().len() == 2 && words(&model.asked()[1]["messages"][0]["content"]).contains("apricot"));
        // The next turn goes on from it. What was said before is only in the ledger, except the owner's last words, which the
        // engine keeps as they are.
        assert_eq!(rig.json(&["run", "-s", &id, "Go on."]).code, 0);
        let sent = arr(&model.asked()[2]["messages"]).iter().map(|m| words(&m["content"])).collect::<Vec<_>>();
        assert!(sent.len() == 2 && sent[0].starts_with("Prior session notes (reference only)\n") && sent[0].ends_with("oldest first:\nThe word is apricot.") && sent[1] == "Go on.", "{sent:?}");
        assert!(rig.go(&["session", "show", &id]).out.contains("The word is apricot."));
        // One of the owner's is not sent anywhere.
        let done = rig.go_with(&["session", "compact", &id, "--file", "-"], "The word was a pear.\n");
        assert_eq!((done.code, done.out.as_str(), model.asked().len()), (0, format!("Session {id} goes on from your summary.\n").as_str(), 3), "{}", done.err);
        assert_eq!(rig.json(&["run", "-s", &id, "And now?"]).code, 0);
        assert!(model.asked()[3]["messages"].to_string().contains("The word was a pear."));
        assert_eq!(rig.go_with(&["session", "compact", &id, "--file", "-"], " \n").code, 2);
        assert_eq!(rig.go_with(&["session", "compact", &id, "--file", "-", "--effort", "high"], "x").code, 2);
    }
    /// On a plan, the native conversation writes its own summary and ends with it. The next turn begins another one.
    #[test]
    fn a_native_conversation_ends_with_its_summary() {
        let (rig, codex) = Rig::with_plan();
        let one = rig.json(&["run", "The word is apricot."]).result();
        let r = rig.json(&["session", "compact"]).result();
        assert!(r["ok"] == true && r["source"] == "model" && r["billing"] == "subscription", "{r}");
        let two = rig.json(&["run", "-c", "Go on."]).result();
        assert!(two["ok"] == true && !two["native_thread"].is_null() && two["native_thread"] != one["native_thread"], "{one}\n{two}");
        assert!(codex.sent().len() >= 2);
    }
    #[test]
    fn a_dry_run_checks_and_leaves_nothing() {
        let (mut rig, model) = Rig::with_model();
        let before = (files(&rig.data()), files(&rig.data().join(".cli")), files(&rig.project()));
        let r = rig.json(&["run", "Hello.", "--dry-run", "--max-steps", "7", "--effort", "high"]).result();
        has(&r, &[("dry_run", json!(true)), ("project_name", json!("Alpha")), ("session", V::Null), ("new_session", json!(true)), ("label", json!(metered())), ("billing", json!("metered")), ("effort", json!("high")), ("max_steps", json!(7)), ("network", json!([])), ("evidence", json!([])), ("prompt_chars", json!(6))]);
        // A project that is not there yet is not made.
        has(&rig.json(&["run", "Hello.", "--dry-run", "-p", "New", "--create"]).result(), &[("project", V::Null), ("project_name", json!("New"))]);
        for (line, code) in [(vec!["--project", "None"], 2), (vec!["--effort", "extreme"], 2), (vec!["--continue"], 2), (vec!["--subscription"], 3), (vec!["-p", "a\nb", "--create"], 2)] {
            assert_eq!(rig.json(&[&["run", "Hello.", "--dry-run"][..], &line].concat()).code, code, "{line:?}");
        }
        assert_eq!((files(&rig.data()), files(&rig.data().join(".cli")), files(&rig.project())), before);
        let id = pick::stem(&rig.project());
        let hold = state::Hold::take(&rig.data(), &id, "r1", json!({"command": "run"}), Duration::ZERO, &|| false).unwrap();
        assert_eq!(rig.json(&["run", "Hello.", "--dry-run"]).code, 4);
        drop(hold);
        // With a session it shows what that one runs on.
        let r = rig.json(&["run", "Hello.", "--effort", "low"]).result();
        has(&rig.json(&["run", "-c", "More.", "--dry-run"]).result(), &[("session", r["session"].clone()), ("new_session", json!(false)), ("effort", json!("low"))]);
        let out = rig.go(&["run", "-c", "More.", "--dry-run"]).out;
        assert!(out.starts_with("Nothing was sent.") && out.contains(s(&r["session"])) && out.contains("metered, effort low"), "{out}");
        rig.vars.insert("BARYFRAME_SUBSCRIPTION".into(), "1".into());
        assert_eq!((rig.json(&["run", "-c", "More.", "--dry-run"]).code, model.asked().len()), (3, 1));
    }
}
