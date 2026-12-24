//! The commands that look after projects, sessions, models and running work. Those that only look take no lock and start no
//! engine, so they answer at once, also while the window is open or a run is going on.
use super::{args::{self, Cmd}, engine::{kept, refused, settings_app}, feed::EVENTS, life, local::{self, Own}, out::Look, pick::{self, Choice, Place}, run, state, Answer, Ctx, No, COMMANDS, ENDS, OPTIONS, RESULT, SCHEMA, VERSION};
use crate::{cut, clen, local_minute, model_discovery, profile, provider, s, sidebar, stamp, truthy, words, V};
use serde_json::json;
use std::{fs, io::{BufRead, BufReader}, path::Path, thread, time::{Duration, Instant, UNIX_EPOCH}};

/// Rows under each other in columns. Nothing follows the last column, so it may be of any length.
pub fn columns(rows: &[Vec<String>]) -> String {
    let wide: Vec<usize> = (0..rows.iter().map(Vec::len).max().unwrap_or(0)).map(|i| rows.iter().filter_map(|r| r.get(i)).map(|c| clen(c)).max().unwrap_or(0)).collect();
    rows.iter().map(|r| {
        let line: String = r.iter().enumerate().map(|(i, c)| format!("{c}{}", " ".repeat(wide[i].saturating_sub(clen(c)) + 2))).collect();
        line.trim_end().to_string()
    }).collect::<Vec<_>>().join("\n")
}
/// When a file was last written, for a program and for a person.
pub fn written(p: &Path) -> (V, String) {
    match fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
        Some(t) => (json!(stamp(t.as_secs() as i64, 'T', "Z")), local_minute(t.as_secs_f64())), None => (V::Null, "-".into()),
    }
}
pub fn settings(ctx: &Ctx) -> Result<V, No> { profile::settings(&ctx.world.data).map_err(No::failed) }
pub fn count(n: usize, one: &str, many: &str) -> String { format!("{} {}", crate::commas(n as u64), if n == 1 { one } else { many }) }

// ---- projects ----
pub fn projects(ctx: &Ctx) -> Result<Answer, No> {
    let data = &ctx.world.data;
    let chosen = state::state(data)["project"].clone();
    let (mut rows, mut list) = (vec![], vec![]);
    for p in pick::places(data).iter().filter(|p| ctx.p.has("all") || !p.archived) {
        let chats = profile::chats(&p.folder);
        let (at, when) = chats.first().map_or((V::Null, "-".into()), |c| written(c));
        let (by, selected) = (state::holder(data, &p.id), chosen == p.id.as_str());
        rows.push(vec![if selected { "*" } else { " " }.into(), p.id.clone(), p.name.clone(), count(chats.len(), "session", "sessions"), when, if by.is_some() { "running" } else if p.archived { "archived" } else { "" }.into(), p.local.as_ref().map_or(String::new(), |o| o.dir.display().to_string())]);
        let mut v = p.fields();
        if let Some(v) = v.as_object_mut() {
            for (k, x) in [("selected", json!(selected)), ("archived", json!(p.archived)), ("sessions", json!(chats.len())), ("updated", at), ("in_use", by.unwrap_or(V::Null))] { v.insert(k.into(), x); }
        }
        list.push(v);
    }
    let text = if rows.is_empty() { "There is no project yet. baryframe-cli project create NAME makes one.".into() } else { columns(&rows) };
    Ok(Answer::new(json!({"projects": list}), text))
}
/// No two projects have the same name, so that the name is enough to mean one. `but` is the one that gets it.
pub fn free_name(all: &[Place], name: &str, but: &str) -> Result<(), No> {
    let Some(p) = all.iter().find(|p| p.id != but && p.name.to_lowercase() == name.to_lowercase()) else { return Ok(()) };
    Err(No::usage(format!("There is already a project {}{}.", p.name, if p.archived { ", which is archived" } else { "" })).hint(format!("Its ID is {}. Use it, or take another name.", p.id)))
}
/// A new project: with a VM, or for a folder of this computer.
pub fn make(ctx: &Ctx, raw: &str, own: Option<&Own>) -> Result<Place, No> {
    let data = &ctx.world.data;
    let name = sidebar::label(raw, 80, false).map_err(No::usage)?;
    let _share = state::share(data, ctx.wait()?, &|| ctx.halted()).map_err(refused)?;
    let failed = |e: std::io::Error| No::failed(format!("The project could not be made. {e}"));
    let held = state::settings_lock(data).map_err(failed)?;
    let all = pick::places(data);
    free_name(&all, &name, "")?;
    let folder = match own {
        None => profile::create(data, &name).map_err(failed)?,
        Some(own) => {
            let shelf = local::shelf(data);
            fs::create_dir_all(&shelf).map_err(failed)?;
            if crate::guest::reparse(&shelf) { return Err(No::failed(format!("{} is a link. Baryframe does not write there.", shelf.display()))) }
            let folder = profile::create(&shelf, &name).map_err(failed)?;
            if let Err(e) = local::keep(&folder, own) { let _ = fs::remove_dir_all(&folder); return Err(failed(e)) }
            folder
        }
    };
    let place = Place::read(&folder).ok_or_else(|| No::failed("The project could not be read back."))?;
    drop(held);
    // The first one is chosen, unless its commands run on this computer: for that the owner says so each time, or chooses it.
    let chosen = state::state(data)["project"].clone();
    if own.is_none() && !all.iter().any(|p| !p.archived && (p.local.is_none() || chosen == p.id.as_str())) { state::change_state(data, |s| s["project"] = json!(place.id)).map_err(failed)? }
    Ok(place)
}
pub fn selected(data: &Path, p: &Place) -> bool { state::state(data)["project"] == p.id.as_str() }
pub fn project_create(ctx: &Ctx) -> Result<Answer, No> {
    let named = local::named(ctx)?;
    if let Some(p) = named.as_ref().and_then(|n| n.place.as_ref()) { return Err(No::usage(format!("Project {} works in that folder already.", p.name)).hint(format!("Its ID is {}. baryframe-cli project rename gives it another name.", p.id))) }
    local::agrees(ctx, None, named.is_some())?;
    let mut own = named.map(|n| n.own);
    if let (Some(own), Some(list)) = (&mut own, ctx.p.get("tools")) { own.tools = local::tools(ctx, list)? }
    let place = make(ctx, ctx.p.word(0).unwrap_or_default(), own.as_ref())?;
    let chosen = selected(&ctx.world.data, &place);
    let mut v = place.fields();
    v["selected"] = json!(chosen);
    let how = match &place.local { Some(own) => format!(" Its commands run in {}, confined to it by Windows. It is used where it is named, or after baryframe-cli project select.", own.dir.display()), None if chosen => " It is used whenever none is named.".into(), None => String::new() };
    Ok(Answer::new(v, format!("Project {} is ready. Its ID is {}.{how}", place.name, place.id)))
}
/// The project a word means, for a command that works on projects rather than in one.
pub fn meant(ctx: &Ctx, word: &str) -> Result<Place, No> {
    let all = pick::places(&ctx.world.data);
    pick::named(&all, word)?.ok_or_else(|| pick::no_project(&all, word))
}
pub fn project_select(ctx: &Ctx) -> Result<Answer, No> {
    let place = meant(ctx, ctx.p.word(0).unwrap_or_default())?;
    if place.archived { return Err(pick::archived(&place)) }
    state::change_state(&ctx.world.data, |s| s["project"] = json!(place.id)).map_err(|e| No::failed(format!("The choice could not be saved. {e}")))?;
    let mut v = place.fields();
    v["selected"] = json!(true);
    Ok(Answer::new(v, format!("Project {} is used whenever none is named.", place.name)))
}

// ---- sessions ----
/// What a session is about: the start of its first prompt. Only as much of the file is read as that takes.
pub fn title(path: &Path, chars: usize) -> String {
    let Ok(file) = fs::File::open(path) else { return "Damaged session".into() };
    for line in BufReader::new(file).split(b'\n') {
        let Ok(line) = line else { return "Damaged session".into() };
        let cli = line.starts_with(b"{\"kind\": \"cli_thread\"");
        if !cli && !line.windows(13).any(|w| w == b"\"human\": true") { continue }
        let Ok(e) = serde_json::from_slice::<V>(&line) else { return "Damaged session".into() };
        let text = if cli { format!("CLI · {}", s(&e["prompt"])) } else { words(&e["value"]["content"]) };
        let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
        return if clen(&one) > chars { cut(&one, chars).trim_end().to_string() + "…" } else { one }
    }
    "New session".into()
}
pub fn sessions(ctx: &Ctx) -> Result<Answer, No> {
    let place = pick::place(ctx)?;
    let names = pick::names(&settings(ctx)?, &place);
    let by = state::holder(&ctx.world.data, &place.id).unwrap_or(V::Null);
    let (mut rows, mut list) = (vec![], vec![]);
    for p in profile::chats(&place.folder) {
        let (id, (at, when), title) = (pick::stem(&p), written(&p), title(&p, 60));
        let name = names.iter().find(|n| n.0 == id).map(|n| n.1.clone());
        let running = by["session"] == id.as_str();
        rows.push(vec![id.clone(), when, if running { "running" } else { "" }.into(), name.as_ref().map_or(title.clone(), |n| format!("{n} · {title}"))]);
        list.push(json!({"session": id, "name": name, "title": title, "updated": at, "bytes": fs::metadata(&p).map(|m| m.len()).unwrap_or(0), "running": running}));
    }
    let text = if rows.is_empty() { format!("Project {} has no session yet.", place.name) } else { columns(&rows) };
    let mut v = place.fields();
    v["sessions"] = json!(list);
    Ok(Answer::new(v, text))
}
/// How a session's last turn ended, or that it has none.
fn last_turn(x: &crate::ledger::Session) -> (&'static str, String) {
    x.events.iter().rposition(|e| e["kind"] == "message" && truthy(&e["human"])).map_or(("empty", String::new()), |at| ended(&x.events[at..]))
}
/// How a turn ended, from its events, and the reason: one of the statuses a run ends with, or unfinished.
pub fn ended(turn: &[V]) -> (&'static str, String) {
    match turn.iter().rev().find(|e| e["kind"] == "ended").map(|e| s(&e["value"]).to_string()) {
        Some(why) if why == "Stopped." => ("stopped", String::new()),
        Some(why) if why.starts_with("Paused at ") => ("step_limit", why),
        Some(why) => ("failed", why),
        None if turn.iter().any(|e| e["kind"] == "elapsed") => ("completed", String::new()),
        None => ("unfinished", String::new()),
    }
}
pub fn session_status(ctx: &Ctx) -> Result<Answer, No> {
    let data = &ctx.world.data;
    let (place, chat) = pick::session_or_newest(ctx, ctx.p.word(0))?;
    let (x, cfg, id) = (pick::peek(&chat)?, settings(ctx)?, pick::stem(&chat));
    let running = state::holder(data, &place.id).filter(|h| h["session"] == id.as_str());
    let (mut last, why) = last_turn(&x);
    if running.is_some() { last = "running" }
    // The model the next turn takes when none is named, which may be none.
    let next = pick::usual(&cfg, &x);
    let (used, limit) = (x.used, next.as_ref().ok().map(|c| pick::limit(&cfg, &place.id, &x, c)));
    let turns = x.events.iter().filter(|e| e["kind"] == "message" && truthy(&e["human"])).count();
    let commands = x.events.iter().filter(|e| e["kind"] == "action" && e["value"]["state"] == "started").count();
    let handoffs = x.events.iter().filter(|e| e["kind"] == "memory").count();
    let (at, when) = written(&chat);
    let thread = pick::thread(&x);
    let name = pick::names(&cfg, &place).into_iter().find(|n| n.0 == id).map(|n| n.1);
    let mut v = place.fields();
    let more = json!({"session": id, "name": name, "title": title(&chat, 200), "last_turn": last, "last_error": why, "updated": at, "turns": turns, "tools_run": commands, "handoffs": handoffs,
        "session_usage": run::totals(&x, next.as_ref().ok()), "context": {"used": used, "limit": limit}, "native_thread": thread, "path": chat.display().to_string()});
    let none = json!({"model": null, "provider": null, "label": null, "billing": null});
    if let Some(v) = v.as_object_mut() { for part in [next.as_ref().map_or(none, |c| c.fields(&cfg)), more] { if let V::Object(part) = part { v.extend(part) } } }
    let n = |v: &V| crate::commas(v.as_u64().unwrap_or(0));
    let u = &v["session_usage"];
    let mut rows = vec![vec!["Session".into(), format!("{id}{}, last written {when}", v["name"].as_str().map_or(String::new(), |n| format!(" ({n})")))], vec!["Project".into(), format!("{} ({})", place.name, place.id)], vec!["About".into(), title(&chat, 100)],
        vec!["Last turn".into(), if why.is_empty() { last.into() } else { format!("{last}: {why}") }],
        vec!["Model".into(), match &next { Ok(c) => format!("{} · {}", c.label, c.billing(&cfg)), Err(e) => e.error.clone() }],
        vec!["Work".into(), format!("{}, {}, {}, {}", count(turns, "turn", "turns"), count(commands, "command", "commands"), count(handoffs, "handoff", "handoffs"), run::clock(x.seconds))],
        vec!["Tokens".into(), format!("{} in all, {} from cache, {} out{}", n(&u["tokens"]), n(&u["cache_read_tokens"]), n(&u["output_tokens"]), if truthy(&u["partial"]) { " (partial)" } else { "" })],
        vec!["Context".into(), format!("{} of {}", crate::commas(used), limit.map_or("-".into(), crate::commas))]];
    if !v["native_thread"].is_null() { rows.push(vec!["Native".into(), format!("{} {}", s(&v["native_thread"]["client"]), s(&v["native_thread"]["id"]))]) }
    Ok(Answer::new(v, columns(&rows)))
}

// ---- models ----
/// Whether a row of a list has the text that the command line asks for. Without one, every row does.
pub fn fits(ctx: &Ctx, cells: &[&str]) -> bool { ctx.p.word(0).is_none_or(|t| { let t = t.trim().to_lowercase(); cells.iter().any(|c| c.to_lowercase().contains(&t)) }) }
pub fn models(ctx: &Ctx) -> Result<Answer, No> {
    let (data, cfg) = (&ctx.world.data, settings(ctx)?);
    let (chosen, answered) = (pick::saved(&cfg), state::state(data)["answered"].clone());
    let plan = ctx.switch("subscription", "BARYFRAME_SUBSCRIPTION");
    let (mut rows, mut list) = (vec![], vec![]);
    for c in pick::models(&cfg, ctx.p.has("all")).iter().filter(|c| (!plan || c.billing(&cfg) == "subscription") && fits(ctx, &[&c.full(), &c.label, c.billing(&cfg)])) {
        let (name, meta) = (c.full(), provider::metadata(&cfg, &c.provider, &c.id));
        let listed = model_discovery::offered(&cfg, &c.provider, &c.id);
        let keyless = provider::needs_key(&cfg, &c.provider, &c.id, &|n| profile::keyfile(data, n).is_ok_and(|p| p.exists()));
        let (selected, when) = (chosen.as_ref() == Some(c), answered[&name].clone());
        // A list says what a provider offers. Only a turn that completed shows that it answers here.
        let known = match when.as_str() { Some(t) => format!("answered {}", cut(t, 10)), None if listed => "listed".into(), None => "built in".into() };
        rows.push(vec![if selected { "*" } else { " " }.into(), name.clone(), c.label.clone(), format!("{}{}", c.billing(&cfg), if keyless { ", no key" } else { "" }), known]);
        list.push(json!({"name": name, "model": c.id, "provider": pick::spelled(&c.provider), "label": c.label, "billing": c.billing(&cfg), "selected": selected, "listed": listed, "answered": when, "needs_key": keyless,
            "efforts": provider::efforts(&c.provider, &meta), "context": provider::context_limit(&cfg, &c.provider, &c.id, Some(&meta), None)}));
    }
    let text = if rows.is_empty() { "No model fits.".into() } else { columns(&rows) };
    Ok(Answer::new(json!({"models": list}), text))
}
pub fn model_select(ctx: &Ctx) -> Result<Answer, No> {
    let cfg = settings(ctx)?;
    let one = pick::model(&cfg, ctx.p.word(0).unwrap_or_default(), |_: &Choice| true)?;
    let mut app = settings_app(ctx)?;
    app.choose(&one.label);
    kept(ctx)?;
    let mut v = one.fields(&app.config);
    v["selected"] = json!(true);
    Ok(Answer::new(v, format!("{} is used whenever no model is named. It is {}.", one.label, match one.billing(&app.config) { "subscription" => "part of a subscription", "free" => "free", "custom" => "on a connection of your own", _ => "billed per use" })))
}

// ---- running work ----
/// The runs that have a project now.
fn running(data: &Path) -> Vec<(Place, V)> { pick::places(data).into_iter().filter_map(|p| state::holder(data, &p.id).map(|by| (p, by))).collect() }
fn row(p: &Place, by: &V) -> V {
    let mut v = p.fields();
    if let (Some(v), V::Object(by)) = (v.as_object_mut(), by) { for (k, x) in by { v.entry(k.clone()).or_insert_with(|| x.clone()); } }
    v
}
pub fn status(ctx: &Ctx) -> Result<Answer, No> {
    let (data, cfg) = (&ctx.world.data, settings(ctx)?);
    let (window, runs) = (state::window_open(data), running(data));
    let (place, model) = (pick::place(ctx).ok(), pick::saved(&cfg));
    let mut rows = vec![vec!["Data".into(), data.display().to_string()],
        vec!["Project".into(), place.as_ref().map_or("none is chosen".into(), |p| format!("{} ({})", p.name, p.id))],
        vec!["Model".into(), model.as_ref().map_or("none is chosen".into(), |c| format!("{} · {}", c.label, c.billing(&cfg)))],
        vec!["Window".into(), if window { "open: it has the data folder to itself" } else { "closed" }.into()]];
    if runs.is_empty() { rows.push(vec!["Runs".into(), "none".into()]) }
    for (p, by) in &runs {
        let (what, since) = (s(&by["command"]), format!("since {} · process {}", by["started"].as_str().unwrap_or("-"), by["pid"]));
        rows.push(if by["idle"] == true { vec!["Kept open".into(), format!("{} · {what} · {} · unused {since}", p.name, if by["vm"] == true { "its VM is running" } else { "no VM is running" })] }
            else { vec!["Run".into(), format!("{} · {what} · session {} · {since}", p.name, by["session"].as_str().unwrap_or("-"))] })
    }
    Ok(Answer::new(json!({"home": ctx.world.home.display().to_string(), "data": data.display().to_string(), "window_open": window,
        "selected_project": place.map(|p| p.fields()), "selected_model": model.map(|c| c.fields(&cfg)), "runs": runs.iter().map(|(p, by)| row(p, by)).collect::<Vec<_>>()}), columns(&rows)))
}
pub fn stop(ctx: &Ctx) -> Result<Answer, No> {
    let data = &ctx.world.data;
    let mut all = running(data);
    let wanted = match (ctx.p.word(0), ctx.p.has("project")) {
        (Some(_), true) => return Err(No::usage("Name the project once.")),
        (Some(word), false) => Some(meant(ctx, word)?),
        (None, true) => Some(pick::place(ctx)?),
        (None, false) => None,
    };
    if let Some(wanted) = wanted { all.retain(|(p, _)| p.id == wanted.id) }
    if all.len() > 1 {
        return Err(No::usage(format!("{} projects are in use. Name one.", all.len())).hint(all.iter().map(|(p, by)| format!("{}  {} · {}{}", p.id, p.name, s(&by["command"]), if by["idle"] == true { ", which only keeps it open" } else { "" })).collect::<Vec<_>>().join("\n")))
    }
    let Some((place, by)) = all.pop() else { return Ok(Answer::new(json!({"was_running": false}), "Nothing is running.")) };
    let (run, idle) = (s(&by["run"]).to_string(), by["idle"] == true);
    let told = |mut v: V, kept: bool| {
        v["kept"] = kept.into();
        let text = if idle { format!("Project {} is no longer kept open.", place.name) } else { format!("The run in {} has stopped. Its session keeps what was completed.{}", place.name, if kept { " The project stays open for the next command, and baryframe-cli stop lets it go." } else { "" }) };
        Ok(Answer::new(v, text))
    };
    // The one that this program itself keeps open is no run to wait for. It is let go.
    if let Some(k) = ctx.world.keep.as_ref().filter(|k| k.has(&place.id)) {
        k.leave(ctx, None);
        return told(life::more(place.fields(), json!({"was_running": true, "idle": true, "target_run": run})), false)
    }
    let ask = |run: &str| state::ask_stop(data, &place.id, run).map_err(|e| No::failed(format!("The run could not be asked to stop. {e}")));
    ask(&run)?;
    // The result line has a run and a command of its own.
    let mut v = json!({"was_running": true, "target_run": run});
    if let (Some(v), V::Object(more)) = (v.as_object_mut(), row(&place, &by)) { v.extend(more.into_iter().filter(|(k, _)| k != "run" && k != "command")) }
    let (until, mut asked) = (Instant::now() + ctx.p.time("wait")?.unwrap_or(Duration::from_secs(60)), run.clone());
    let kept = loop {
        match state::holder(data, &place.id) {
            // It could not be read at this moment.
            Some(now) if now["pid"].is_null() => {}
            Some(now) if now["pid"] == by["pid"] => {
                let waits = now["idle"] == true;
                // The run is over, and its program goes on with the project.
                if !idle && (waits || now["run"] != run.as_str()) { break true }
                // Another command came in just before, and is done.
                if idle && waits && now["run"] != asked.as_str() { asked = s(&now["run"]).into(); ask(&asked)?; }
            }
            // Nobody has it, or another program by now.
            _ => break false,
        }
        if ctx.halted() { return Err(No::new("stopped", "Stopped waiting. The run was asked to stop, and may still be ending.").with(v)) }
        if Instant::now() >= until { return Err(No::new("timeout", "The run was asked to stop and has not ended yet.").hint("It may be shutting its VM down. baryframe-cli status shows whether it is still there.").with(v)) }
        thread::sleep(Duration::from_millis(50));
    };
    told(v, kept)
}

// ---- about this program ----
pub fn about() -> Answer { Answer::new(json!({"version": VERSION, "schema": SCHEMA}), format!("baryframe-cli {VERSION}")) }
pub fn version(_: &Ctx) -> Result<Answer, No> { Ok(about()) }
pub fn help(ctx: &Ctx) -> Result<Answer, No> { explain(&ctx.p.words) }
/// Help on what the first words of a line mean: a command, a group of them, or all.
pub fn explain(words: &[String]) -> Result<Answer, No> {
    let (found, _) = args::find(words, COMMANDS)?;
    let mut v = json!({"version": VERSION, "schema": SCHEMA});
    let table = |all: &[Cmd]| if let V::Object(t) = args::table(OPTIONS, all) { t } else { unreachable!() };
    let all: Vec<Cmd> = found.iter().map(|c| **c).collect();
    v.as_object_mut().expect("an object").extend(table(&all));
    if let [one] = all[..] { return Ok(Answer::new(v, args::describe(&one, OPTIONS)).looks(Look::Help)) }
    if all.len() < COMMANDS.len() {
        return Ok(Answer::new(v, format!("Usage: baryframe-cli {} COMMAND [OPTIONS]\n\n{}\nbaryframe-cli help {0} COMMAND explains one.", words[0], args::overview(&all))).looks(Look::Help))
    }
    v["exits"] = ENDS.iter().map(|(status, exit, what)| json!({"status": status, "exit": exit, "help": what})).collect();
    v["events"] = EVENTS.iter().map(|(kind, what, fields)| json!({"type": kind, "help": what, "fields": fields.split_whitespace().collect::<Vec<_>>()})).collect();
    v["result"] = RESULT.split_whitespace().collect();
    Ok(Answer::new(v, format!("Baryframe without its window: the same projects, sessions, models and private VMs.\n\nUsage: baryframe-cli COMMAND [OPTIONS]\n\n{}\nbaryframe-cli help COMMAND explains one. With --json, help describes all of this for a program.\nExit codes: {}.",
        args::overview(&all), ENDS.iter().map(|e| format!("{} {}", e.1, e.0)).collect::<Vec<_>>().join(", "))).looks(Look::Help))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{files, Rig};
    use crate::ledger::{quiet, Session};

    #[test]
    fn projects_are_made_listed_and_selected() {
        let rig = Rig::new();
        assert_eq!(rig.json(&["project"]).result()["projects"], json!([]));
        assert!(rig.go(&["project"]).out.contains("project create NAME"));
        assert!(!rig.data().exists(), "looking made something");
        let a = rig.json(&["project", "create", " Alpha "]).result();
        assert_eq!((s(&a["project_name"]), &a["selected"], s(&a["execution"]), s(&a["project"]).len()), ("Alpha", &json!(true), "vm", 20));
        let b = rig.json(&["project", "create", "Beta"]).result();
        assert_eq!(b["selected"], false);
        // The window reads the same record.
        assert_eq!(profile::project_name(&rig.data().join(s(&b["project"]))), "Beta");
        for (name, why) in [("alpha", "There is already a project Alpha."), ("", "Project name must be 1 to 80"), ("a\nb", "Project name must be 1 to 80")] {
            let no = rig.json(&["project", "create", name]).result();
            assert!(s(&no["error"]).starts_with(why) && no["exit"] == 2, "{no}");
        }
        assert_eq!(rig.json(&["project", "select", "beta"]).result()["project"], b["project"]);
        let list = rig.json(&["project", "list"]).result();
        let chosen: Vec<(&str, bool)> = crate::arr(&list["projects"]).iter().map(|p| (s(&p["project_name"]), p["selected"] == true)).collect();
        assert!(chosen.contains(&("Alpha", false)) && chosen.contains(&("Beta", true)) && chosen.len() == 2, "{chosen:?}");
        let text = rig.go(&["project", "list"]).out;
        assert!(text.contains(&format!("*  {}  Beta", s(&b["project"]))), "{text}");
        // Nothing but projects, the lock and this program's own folder.
        assert_eq!(files(&rig.data()).iter().filter(|n| n.len() != 20).cloned().collect::<Vec<_>>(), [".cli", "desktop.lock"]);
    }
    #[test]
    fn nothing_is_changed_while_the_window_is_open_and_looking_still_works() {
        let rig = Rig::new();
        rig.go(&["project", "create", "Alpha"]);
        let window = crate::app::lock(&rig.data().join("desktop.lock")).unwrap();
        for line in [vec!["project", "create", "Beta"], vec!["model", "select", "claude/claude-opus-5-6"], vec!["run", "hello", "--model", "zen/big-pickle"]] {
            rig.configure(json!({"catalog": {"Zen": {"big-pickle": {"free": true}}}}));
            let no = rig.json(&line).result();
            assert_eq!((no["exit"].as_i64(), s(&no["status"]), &no["in_use"]["window"]), (Some(4), "busy", &json!(true)), "{line:?}: {no}");
        }
        assert_eq!(rig.json(&["project"]).result()["projects"].as_array().unwrap().len(), 1);
        assert_eq!(rig.json(&["status"]).result()["window_open"], true);
        drop(window);
        assert_eq!(rig.json(&["status"]).result()["window_open"], false);
    }
    #[test]
    fn a_model_is_chosen_for_the_window_as_well_and_other_settings_stay() {
        let rig = Rig::new();
        rig.configure(json!({"prefs": {"effort": "high"}, "catalog": {"Codex": {"gpt-5.4": {"efforts": ["low", "high"]}}, "OpenAI": {"gpt-5.4": {}}}}));
        assert_eq!(rig.json(&["model", "select", "gpt-5.4"]).result()["candidates"].as_array().unwrap().len(), 2);
        assert!(rig.settings().get("selected").is_none());
        let r = rig.json(&["model", "select", "codex/gpt-5.4"]).result();
        assert_eq!((s(&r["provider"]), s(&r["model"]), s(&r["billing"]), &r["selected"]), ("codex", "gpt-5.4", "subscription", &json!(true)));
        let now = rig.settings();
        assert_eq!((s(&now["selected"]), s(&now["prefs"]["effort"])), ("gpt-5.4 (ChatGPT)", "high"));
        assert_eq!(s(&rig.json(&["status"]).result()["selected_model"]["label"]), "gpt-5.4 (ChatGPT)");
        let list = rig.json(&["model", "list"]).result();
        let one = |name: &str| crate::arr(&list["models"]).iter().find(|m| m["name"] == name).unwrap_or_else(|| panic!("{name} is not in {list}")).clone();
        assert_eq!((&one("codex/gpt-5.4")["selected"], &one("codex/gpt-5.4")["listed"], &one("codex/gpt-5.4")["answered"], &one("codex/gpt-5.4")["needs_key"]), (&json!(true), &json!(true), &V::Null, &json!(false)));
        assert_eq!((&one("openai/gpt-5.4")["needs_key"], &one("claude/claude-opus-5-6")["listed"], s(&one("openai/gpt-5.4")["billing"])), (&json!(true), &json!(false), "metered"));
        // Its ID was typed in, so no list had it as far as is known.
        assert_eq!(one("openai/gpt-5.4")["listed"], false);
        let plan = rig.json(&["model", "list", "--subscription"]).result();
        assert!(crate::arr(&plan["models"]).iter().all(|m| m["billing"] == "subscription") && !crate::arr(&plan["models"]).is_empty());
        // A text keeps to the rows that have it, however it is written.
        let some = rig.json(&["model", "list", " OpenAI/ "]).result();
        assert!(crate::arr(&some["models"]).iter().all(|m| m["provider"] == "openai") && !crate::arr(&some["models"]).is_empty(), "{some}");
        assert_eq!(rig.json(&["model", "list", "subscription"]).result()["models"], plan["models"]);
        assert_eq!((rig.json(&["model", "list", "no-such-thing"]).result()["models"].clone(), rig.go(&["model", "list", "no-such-thing"]).out), (json!([]), "No model fits.\n".to_string()));
    }
    /// A ledger with one whole turn, as the engine writes it.
    fn turn(rig: &Rig, project: &str, id: &str, prompt: &str, end: &[(&str, V)]) -> std::path::PathBuf {
        let p = rig.data().join(project).join(format!("{id}.jsonl"));
        let mut x = Session::open(&p, quiet()).unwrap();
        x.message("user", vec![crate::text(prompt)], json!({"human": true})).unwrap();
        x.add("usage", json!({"input_tokens": 10, "output_tokens": 5, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 85}), json!({"model": "gpt-5.4"})).unwrap();
        x.message("assistant", vec![crate::text("Done.")], json!({"model": "gpt-5.4", "claude": {"kind": "rust-codex-1", "id": "thread-1"}})).unwrap();
        for (kind, v) in end { x.add(kind, v.clone(), V::Null).unwrap() }
        p
    }
    #[test]
    fn sessions_are_listed_and_described_from_their_ledgers() {
        let rig = Rig::new();
        rig.configure(json!({"catalog": {"Codex": {"gpt-5.4": {}}, "OpenAI": {"gpt-5.4": {}}}}));
        let project = s(&rig.json(&["project", "create", "Alpha"]).result()["project"]).to_string();
        assert!(s(&rig.json(&["session", "status"]).result()["error"]).starts_with("Project Alpha has no session yet."));
        let p = turn(&rig, &project, "aaaa11112222333344", "Fix the\n  parser, please", &[("elapsed", json!(12.5))]);
        let before = fs::read(&p).unwrap();
        let list = rig.json(&["session"]).result();
        let one = &list["sessions"][0];
        assert_eq!((s(&one["session"]), s(&one["title"]), &one["running"], &one["name"]), ("aaaa11112222333344", "Fix the parser, please", &json!(false), &V::Null));
        // The start of an ID is enough, without the project.
        let r = rig.json(&["session", "status", "aaaa1"]).result();
        assert_eq!((s(&r["last_turn"]), s(&r["provider"]), s(&r["model"]), r["turns"].as_u64(), &r["context"]["used"]), ("completed", "codex", "gpt-5.4", Some(1), &json!(100)), "{r}");
        assert_eq!((&r["native_thread"], &r["session_usage"]["tokens"], &r["session_usage"]["estimated_usd"], &r["session_usage"]["seconds"]), (&json!({"client": "codex", "id": "thread-1"}), &json!(100), &V::Null, &json!(12.5)));
        assert!(rig.go(&["session", "status"]).out.contains("Fix the parser, please"));
        assert_eq!(fs::read(&p).unwrap(), before, "looking changed the ledger");
        for (id, end, want) in [("bbbb11112222333344", vec![("ended", json!("Stopped.")), ("elapsed", json!(1))], "stopped"), ("cccc11112222333344", vec![("ended", json!("Paused at 3 steps. Send “continue” to resume.")), ("elapsed", json!(1))], "step_limit"),
            ("dddd11112222333344", vec![("ended", json!("No route.")), ("elapsed", json!(1))], "failed"), ("eeee11112222333344", vec![], "unfinished")] {
            turn(&rig, &project, id, "x", &end);
            let r = rig.json(&["session", "status", id]).result();
            assert_eq!((s(&r["last_turn"]), s(&r["last_error"]) == "No route."), (want, want == "failed"), "{r}");
        }
        for word in ["ffff", "nothing"] { assert!(s(&rig.json(&["session", "status", word]).result()["error"]).starts_with("There is no session")) }
    }
    #[test]
    fn a_session_is_known_by_the_name_the_owner_gave_it() {
        let rig = Rig::new();
        let project = s(&rig.json(&["project", "create", "Alpha"]).result()["project"]).to_string();
        turn(&rig, &project, "aaaa11112222333344", "x", &[]);
        rig.configure(json!({"project_prefs": {&project: {"mail_names": {"aaaa11112222333344": "Parser"}}}}));
        assert_eq!(rig.json(&["session", "status", "parser"]).result()["session"], "aaaa11112222333344");
        assert_eq!(rig.json(&["session"]).result()["sessions"][0]["name"], "Parser");
    }
    #[test]
    fn stop_reaches_a_run_and_waits_for_its_end() {
        let rig = Rig::new();
        assert_eq!(rig.json(&["stop"]).result()["was_running"], false);
        let ids: Vec<String> = ["Alpha", "Beta"].iter().map(|n| s(&rig.json(&["project", "create", n]).result()["project"]).to_string()).collect();
        let hold = |id: &str| state::Hold::take(&rig.data(), id, &format!("run-{id}"), json!({"command": "run", "session": "s1"}), Duration::ZERO, &|| false).unwrap();
        let (a, b) = (hold(&ids[0]), hold(&ids[1]));
        let all = rig.json(&["status"]).result();
        assert_eq!((all["runs"].as_array().unwrap().len(), s(&all["runs"][0]["command"])), (2, "run"));
        let no = rig.json(&["stop"]).result();
        assert!(no["exit"] == 2 && s(&no["error"]).starts_with("2 projects are in use."), "{no}");
        // The run that is asked ends by itself, as the engine's loop does.
        let ends = thread::spawn(move || { while !a.stop_asked() { thread::sleep(Duration::from_millis(20)) } thread::sleep(Duration::from_millis(150)); drop(a) });
        let r = rig.json(&["stop", "Alpha"]).result();
        assert_eq!((&r["was_running"], s(&r["target_run"]), s(&r["project_name"]), s(&r["command"])), (&json!(true), format!("run-{}", ids[0]).as_str(), "Alpha", "stop"), "{r}");
        ends.join().unwrap();
        // One that does not end is reported as such.
        let r = rig.json(&["stop", "--wait", "1s"]).result();
        assert_eq!((r["exit"].as_i64(), s(&r["project_name"])), (Some(6), "Beta"), "{r}");
        drop(b);
    }
    #[test]
    fn columns_line_up() {
        let row = |r: &[&str]| r.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        assert_eq!(columns(&[row(&["a", "bb", "c"]), row(&["naïve", "b", "", "d"])]), "a      bb  c\nnaïve  b      d");
        assert_eq!(columns(&[]), "");
    }
}
