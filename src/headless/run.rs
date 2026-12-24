//! run: one prompt from the command line to its end. Desk is a session that is open and ready for prompts.
use super::{engine::{clean, refused, Cut, Engine}, local::{self, Leave, Own}, manage::{columns, make}, out::Look, timers, pick::{self, Choice, Place}, state::{self, Refused}, vm::spoiled, Answer, Ctx, No, SCHEMA, VERSION};
use crate::{app::Launched, commas, evidence, guest, prefs, profile, provider, s, schedule, truthy, words, V};
use serde_json::{json, Map};
use std::{collections::BTreeMap, fs, io::Read, path::{Path, PathBuf}, time::{Duration, Instant}};

/// A prompt longer than this is a file that belongs in the project.
const LONGEST: usize = 1 << 20;

/// Bytes as the text they are. Windows PowerShell writes UTF-16 with a mark in front, most else writes UTF-8.
pub fn decode(raw: Vec<u8>, from: &str) -> Result<String, No> {
    let wide = |le: bool| -> Result<String, No> {
        let units: Vec<u16> = raw[2..].chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16(&units).ok().filter(|_| raw.len() % 2 == 0).ok_or_else(|| No::usage(format!("{from} is not whole UTF-16 text.")))
    };
    let text = if raw.starts_with(&[0xff, 0xfe]) { wide(true)? } else if raw.starts_with(&[0xfe, 0xff]) { wide(false)? }
        else { String::from_utf8(raw).map_err(|_| No::usage(format!("{from} is not UTF-8 text.")).hint("Save it as UTF-8. In Windows PowerShell 5.1, set $OutputEncoding = [Text.UTF8Encoding]::new() before a pipe."))? };
    if text.contains('\0') { return Err(No::usage(format!("{from} is not text."))) }
    Ok(text.trim_start_matches('\u{feff}').to_string())
}
fn too_long() -> No { No::usage("The text is longer than 1 MiB. Put the material into the project with baryframe-cli file put, and name the file instead.") }
pub fn read_input(ctx: &Ctx) -> Result<String, No> {
    if ctx.world.typed && !ctx.world.chats() { ctx.say("Type the text. End it with Ctrl-Z and Enter on a line of its own.") }
    let raw = ctx.read(LONGEST)?;
    if raw.len() > LONGEST { return Err(too_long()) }
    decode(raw, "Standard input")
}
pub fn read_file(name: &str) -> Result<String, No> {
    let no = |e: std::io::Error| No::usage(format!("The file {name} could not be read. {e}"));
    let mut raw = vec![];
    fs::File::open(name).map_err(no)?.take(LONGEST as u64 + 5).read_to_end(&mut raw).map_err(no)?;
    if raw.len() > LONGEST { return Err(too_long()) }
    decode(raw, name)
}
fn prompt(ctx: &Ctx) -> Result<String, No> {
    let words = &ctx.p.words;
    let dash = words.last().is_some_and(|w| w == "-");
    let said = &words[..words.len() - dash as usize];
    if said.len() > 1 { return Err(No::usage("Give the prompt as one argument, between quotes.")) }
    gather(ctx, said.first().map_or("", String::as_str), dash, "baryframe-cli run \"What does this project do?\"")
}
/// The whole prompt: what the command line says, a file or standard input, and with a dash after the first two, standard input
/// as well.
pub fn gather(ctx: &Ctx, said: &str, dash: bool, example: &str) -> Result<String, No> {
    let file = ctx.p.get("file");
    let first = match (said, file) {
        (said, None) => said.to_string(),
        ("", Some("-")) => return Err(No::usage("--file needs a file. A dash as the prompt reads standard input.")),
        ("", Some(f)) => read_file(f)?,
        (_, Some(_)) => return Err(No::usage("Give the prompt once: as an argument or with --file.")),
    };
    // Without any prompt, what is piped in is it. A program that leaves its end open is not waited for if it gave a prompt.
    let more = dash || (first.is_empty() && file.is_none() && !ctx.world.typed);
    let rest = if more { read_input(ctx)? } else { String::new() };
    let all = match (first.trim().is_empty(), rest.trim().is_empty()) { (true, _) => rest, (_, true) => first, _ => format!("{}\n\n{rest}", first.trim_end()) };
    if all.trim().is_empty() { return Err(No::usage("There is no prompt.").hint(format!("{example}\nIt can also come from --file FILE or from standard input."))) }
    if all.len() > LONGEST { return Err(too_long()) }
    Ok(all.trim().to_string())
}

/// What a turn runs with, all of it checked.
struct Terms { choice: Choice, effort: Option<String>, steps: i64 }
/// The model, effort and steps the command line asks for. `chat` is None for a session that is still to be made.
fn terms(ctx: &Ctx, cfg: &V, project: &str, chat: Option<&crate::ledger::Session>) -> Result<Terms, No> {
    let plan = ctx.switch("subscription", "BARYFRAME_SUBSCRIPTION");
    let allowed = |c: &Choice| !plan || c.billing(cfg) == "subscription";
    let blank;
    let chat = match chat { Some(c) => c, None => { blank = crate::ledger::Session::blank(Path::new(""), crate::ledger::quiet()); &blank } };
    let choice = match ctx.p.get("model") { Some(word) => pick::model(cfg, word, allowed)?, None => pick::usual(cfg, chat)? };
    if !allowed(&choice) {
        return Err(No::not_ready(format!("{} is billed per use, and only models of a subscription are allowed.", choice.label)).hint("Name a model of a subscription with --model. baryframe-cli model list --subscription lists them."))
    }
    // An effort given for this session stays with it, as long as it stays on the model it was given for.
    let was = pick::noted(chat);
    let kept = was["effort"].as_str().filter(|_| was["id"] == choice.id.as_str() && was["provider"] == choice.provider.as_str());
    let effort = match ctx.p.get("effort") { Some(level) => Some(pick::effort(cfg, &choice, level)?), None => kept.and_then(|l| pick::effort(cfg, &choice, l).ok()) };
    let steps = match ctx.p.get("max-steps") { Some(n) => pick::steps(n)?, None => pick::usual_steps(cfg, project) };
    // A mistake in the command line is told before what is missing here.
    pick::ready(ctx, cfg, &choice)?;
    Ok(Terms { choice, effort, steps })
}

/// What the options of a run name, before anything is opened or made.
pub struct Aim {
    /// None if it is to be made, under the name.
    pub place: Option<Place>, name: String, chat: Option<PathBuf>,
    /// The folder of this computer that a new project is to work in. None: it gets a VM.
    own: Option<Own> }
impl Aim {
    pub fn take(ctx: &Ctx) -> Result<Aim, No> {
        let p = &ctx.p;
        if p.has("session") && p.has("continue") { return Err(No::usage("--session names a session and --continue takes the newest one. Give one of them.")) }
        if p.has("create") && (p.has("session") || !p.has("project") && !p.has("workdir")) { return Err(No::usage("--create makes the project named with --project, and that project has no session yet.")) }
        let mut aim = match local::named(ctx)? { Some(named) => Aim::at(ctx, named)?, None => Aim::usual(ctx)? };
        local::agrees(ctx, aim.place.as_ref(), aim.own.is_some())?;
        if let Some(list) = p.get("tools") {
            let tools = local::tools(ctx, list)?;
            if let Some(own) = aim.place.as_mut().and_then(|p| p.local.as_mut()).or(aim.own.as_mut()) { own.tools = tools }
        }
        Ok(aim)
    }
    fn usual(ctx: &Ctx) -> Result<Aim, No> {
        let p = &ctx.p;
        let new = match p.get("project").filter(|_| p.has("create")) { Some(name) => pick::named(&pick::places(&ctx.world.data), name)?.is_none(), None => false };
        if new { return Ok(Aim { place: None, name: crate::sidebar::label(p.get("project").unwrap_or_default(), 80, false).map_err(No::usage)?, chat: None, own: None }) }
        let (place, chat) = pick::session(ctx, p.get("session"))?;
        let chat = if p.has("continue") { pick::newest(&place) } else { chat };
        if chat.is_none() && p.has("continue") && !p.has("create") { return Err(Aim::nothing(&place.name)) }
        Ok(Aim { name: place.name.clone(), place: Some(place), chat, own: None })
    }
    /// In the folder that the command line names, which has a project already or gets one.
    fn at(ctx: &Ctx, n: local::Named) -> Result<Aim, No> {
        let p = &ctx.p;
        let chat = match (&n.place, p.get("session")) {
            (Some(one), Some(word)) => pick::session(&ctx.like(p.clone().with("project", &one.id)), Some(word))?.1,
            (None, Some(word)) => return Err(No::usage(format!("There is no session {word} in {}. No project works there yet.", n.own.dir.display()))),
            (Some(one), None) if p.has("continue") => pick::newest(one),
            _ => None,
        };
        if chat.is_none() && p.has("continue") { return Err(Aim::nothing(&n.name)) }
        Ok(Aim { own: n.place.is_none().then_some(n.own), place: n.place, name: n.name, chat })
    }
    fn nothing(name: &str) -> No { No::usage(format!("Project {name} has no session to continue.")).hint("Leave out --continue to start one.") }
    fn id(&self) -> &str { self.place.as_ref().map_or("", |p| &p.id) }
    /// The project as it is, or as it would be made.
    fn seen(&self) -> Option<Place> { self.place.clone().or_else(|| Some(Place { folder: PathBuf::new(), id: String::new(), name: self.name.clone(), archived: false, local: Some(self.own.clone()?) })) }
    /// Refuses work whose commands could not run. In a VM that shows when it starts.
    pub fn ready(&self, ctx: &Ctx) -> Result<(), No> { self.seen().map_or(Ok(()), |p| local::ready(ctx, &p)) }
    /// The same for a command that the owner typed, for which nobody is asked.
    pub fn fine(&self, ctx: &Ctx) -> Result<(), No> { let leave = Leave::of(ctx)?; self.seen().map_or(Ok(()), |p| local::fine(ctx, &p, &leave)) }
    /// Whether its commands run in a folder of this computer.
    pub fn here(&self) -> bool { self.seen().is_some_and(|p| p.local.is_some()) }
    /// The project, made now if it is a new one, and its session.
    pub fn settle(self, ctx: &Ctx) -> Result<(Place, Option<PathBuf>), No> {
        if let Some(p) = self.place { return Ok((p, self.chat)) }
        let made = make(ctx, &self.name, self.own.as_ref())?;
        if let Some(own) = &made.local { ctx.notice(&format!("Project {} was made for {}.", made.name, own.dir.display())) }
        Ok((made, self.chat))
    }
}
/// What the commands of a project can reach beyond its files.
fn network(cfg: &V, project: &str, leave: Option<&Leave>) -> Vec<String> { let open = pick::openings(cfg, project); match leave { Some(l) => l.network(open), None => open } }
/// Refuses to go on with a session that ran its commands elsewhere. That can only be if its file was moved by hand.
fn agrees(chat: &crate::ledger::Session, place: &Place) -> Result<(), No> {
    match pick::noted(chat)["execution"].as_str() {
        Some(was) if was != place.mode() => Err(No::usage(format!("This session ran its commands {}, and project {} does not.", if was == "local" { "in a folder of this computer" } else { "in a VM" }, place.name)).hint("Leave out --session to start a new one.")),
        _ => Ok(()),
    }
}

/// The evidence of a project. The engine starts no turn and no VM where a set of it is damaged.
fn evidence(place: &Place) -> Result<Vec<V>, No> { evidence::records(&place.folder).map_err(|e| No::not_ready(e.msg()).hint("baryframe-cli evidence remove NAME removes a set that is damaged.")) }

/// How one turn ended.
pub struct Turned { pub status: &'static str, pub error: String, pub hint: String, pub text: String, pub data: V }
pub struct Desk { pub engine: Engine, pub place: Place, terms: Terms, plan: bool,
    /// Its session is a new one, and nothing has been asked in it.
    pub fresh: bool }
impl Desk {
    /// Opens the session the options name, or a new one, with the model, effort and steps they ask for. No turn starts, and
    /// nothing is made before all of it has been checked. `works` says that turns will follow, so that commands must be able to run.
    pub fn open(ctx: &Ctx, works: bool) -> Result<Desk, No> {
        let (aim, cfg) = (Aim::take(ctx)?, profile::settings(&ctx.world.data).map_err(No::failed)?);
        if let Some(p) = &aim.place { evidence(p)?; }
        // A new session is checked before the engine opens or a project is made, so that a command that cannot run leaves nothing behind.
        if aim.chat.is_none() { terms(ctx, &cfg, aim.id(), None)?; }
        if works { aim.ready(ctx)? }
        let (place, chat) = aim.settle(ctx)?;
        let engine = Engine::open(ctx, &place, json!({"command": ctx.command, "project": place.id, "project_name": place.name, "session": chat.as_deref().map(pick::stem)}))?;
        let (engine, terms) = engine.then(ctx, |e| {
            e.app.open_chat(&place.folder, chat.as_deref()).map_err(|e| No::failed(e.msg()))?;
            let sess = e.app.session();
            let ledger = sess.lock().unwrap();
            agrees(&ledger, &place)?;
            terms(ctx, &e.app.config, &place.id, Some(&ledger))
        })?;
        let mut desk = Desk { engine, place, terms, plan: ctx.switch("subscription", "BARYFRAME_SUBSCRIPTION"), fresh: chat.is_none() };
        if let Err(no) = desk.adopt(ctx) { let _ = desk.engine.close(ctx); return Err(no) }
        Ok(desk)
    }
    /// Gives the App what this run asked for. All of it stays in memory: the owner's settings are not touched.
    fn adopt(&mut self, ctx: &Ctx) -> Result<(), No> {
        let app = &mut self.engine.app;
        app.selected = self.terms.choice.label.clone();
        for (key, value) in [("max_steps", Some(self.terms.steps.to_string())), ("effort", self.terms.effort.clone())] {
            if let Some(v) = value { app.command(&format!("session set {key} {v}")); }
        }
        let now = app.effective();
        if prefs::get_n(&now, "max_steps", "") != self.terms.steps || self.terms.effort.as_ref().is_some_and(|e| *e != prefs::get_s(&now, "effort", "")) { return Err(No::failed("The step limit or the effort could not be set.")) }
        app.sync_effort();
        // A subagent asks its own model. On a subscription only, one that is billed per use is not offered.
        if self.plan {
            let project = self.place.id.as_str();
            let label = app.config["helpers"][project][0].as_str().map(String::from);
            if let Some(label) = label.filter(|l| provider::resolve(&app.config, l).is_none_or(|(provider, id)| Choice { label: l.clone(), provider, id }.billing(&app.config) != "subscription")) {
                // In both copies, so that it is not taken for a change of the owner's settings.
                for cfg in [Some(&mut app.config), app.base.as_mut()].into_iter().flatten() { if let Some(h) = cfg["helpers"].as_object_mut() { h.shift_remove(project); } }
                ctx.notice(&format!("The project's subagent {label} is billed per use, so this run does without it."));
            }
        }
        Ok(())
    }
    pub fn session(&self) -> String { pick::stem(&self.engine.app.chat) }
    fn effort(&self) -> String {
        let (app, c) = (&self.engine.app, &self.terms.choice);
        provider::effective_effort(&app.effective(), &c.provider, &provider::metadata(&app.config, &c.provider, &c.id))
    }
    /// Where a turn runs and on what: the start event and every result have these.
    pub fn fields(&self) -> V {
        let mut v = self.place.fields();
        let o = v.as_object_mut().expect("an object");
        o.insert("session".into(), json!(self.session()));
        if let V::Object(c) = self.terms.choice.fields(&self.engine.app.config) { o.extend(c) }
        o.insert("effort".into(), json!(self.effort()));
        v
    }
    /// Says what is about to run.
    pub fn announce(&self, ctx: &Ctx) {
        let app = &self.engine.app;
        let mut v = json!({"schema": SCHEMA, "version": VERSION, "run": ctx.run, "command": ctx.command});
        let o = v.as_object_mut().expect("an object");
        if let V::Object(f) = self.fields() { o.extend(f) }
        o.insert("new_session".into(), json!(self.fresh));
        o.insert("max_steps".into(), json!(self.terms.steps));
        let leave = self.engine.bench.as_ref().map(|b| b.leave);
        if let Some(V::Object(l)) = leave.map(|l| l.fields()) { o.extend(l) }
        let open = network(&app.config, &self.place.id, leave.as_ref());
        o.insert("network".into(), json!(open));
        let evidence = evidence::names(&self.place.folder).unwrap_or_default();
        o.insert("evidence".into(), json!(evidence));
        ctx.event("start", v);
        let effort = self.effort();
        let c = &self.terms.choice;
        let mut head = format!("{} · session {}{} · {}{} · {}", self.place.name, self.session(), if self.fresh { " (new)" } else { "" }, c.label, if effort == "default" { String::new() } else { format!(", effort {effort}") }, c.billing(&app.config));
        if let (Some(l), Some(own)) = (leave, &self.place.local) { head += &format!(" · commands run in {}, {}", own.dir.display(), l.told()) }
        else if !open.is_empty() { head += &format!(" · the VM can reach: {}", open.join(", ")) }
        if !evidence.is_empty() { head += &format!(" · evidence: {}", evidence.join(", ")) }
        // A chat has said it already.
        if !ctx.world.chats() { ctx.say(&head) }
    }
    /// Writes into the ledger how this session runs, when that has changed. A later resume goes by it.
    pub fn note(&mut self) -> Result<(), String> {
        let c = &self.terms.choice;
        let sess = self.engine.app.session();
        let mut ledger = sess.lock().unwrap();
        let was = pick::noted(&ledger);
        let mut now = json!({"model": c.label, "provider": c.provider, "id": c.id, "effort": self.terms.effort, "execution": self.place.mode()});
        if let Some(own) = &self.place.local { now["workdir"] = json!(own.dir.to_string_lossy()) }
        if now.as_object().expect("an object").iter().all(|(k, v)| was[k] == *v) { return Ok(()) }
        let mut all = json!({"at": crate::now(), "cli": VERSION});
        if let (Some(all), V::Object(now)) = (all.as_object_mut(), now) { all.extend(now) }
        ledger.add("headless", all, V::Null).map_err(|e| e.msg())
    }
    /// One turn, from its prompt to its end. `timer` is the one it is run for, which is claimed as it starts.
    pub fn turn(&mut self, ctx: &Ctx, prompt: &str, timer: Option<Map<String, V>>, limit: Option<Duration>) -> Turned {
        let began = Instant::now();
        { let mut feed = ctx.feed.borrow_mut(); feed.fresh(); feed.unbooted() }
        let no = |status: &'static str, error: String, hint: &str| Turned { status, error, hint: hint.into(), text: String::new(), data: V::Null };
        if let Err(e) = self.note() { return no("failed", format!("The session could not be written. {e}"), "") }
        if let Err(e) = self.tell_evidence() { return no(e.status, e.error, &e.hint) }
        self.engine.hold.note(json!({"session": self.session(), "model": self.terms.choice.label, "turn_started": crate::now()}));
        let before = schedule::pending(&self.place.folder);
        let started = self.engine.app.launch_turn(prompt, false, timer, V::Null);
        ctx.feed.borrow_mut().settle();
        if started != Launched::Yes {
            let said = std::mem::take(&mut ctx.feed.borrow_mut().said);
            self.forget_empty();
            return no("not_ready", if said.is_empty() { format!("{} could not be used.", self.terms.choice.label) } else { said.join("\n") }, "baryframe-cli doctor checks what a turn needs.")
        }
        let cut = self.engine.pump(ctx, limit.map(|d| began + d));
        self.fresh = false;
        // The model may have set some, and nobody else would say so here.
        for t in schedule::pending(&self.place.folder).iter().filter(|t| t["by"] == "session" && !before.iter().any(|w| w["id"] == t["id"])) {
            ctx.notice(&format!("The session set timer {} for {}: {}\n{}", t["id"], timers::when(t, crate::unix()), crate::cut(s(&t["prompt"]), 200), timers::RUNS));
        }
        self.outcome(ctx, cut, began)
    }
    /// Tells the model which evidence there is, where that is not what it was told last. The window tells only the chat that is
    /// open while a set is added or removed, and here none is.
    fn tell_evidence(&mut self) -> Result<(), No> {
        let sets = evidence(&self.place)?;
        let now: Vec<(String, String)> = sets.iter().map(|r| { let name = s(&r["name"]).to_string(); let text = evidence::notice("add", &name, Some(r)); (name, text) }).collect();
        let chat = self.engine.app.session();
        // The last word on each set: in all of the session, and in what the model still has after a handoff.
        let (mut ever, mut known) = (BTreeMap::new(), BTreeMap::new());
        {
            let x = chat.lock().unwrap();
            let from = x.events.iter().rposition(|e| e["kind"] == "memory").unwrap_or(0);
            for (i, e) in x.events.iter().enumerate().filter(|(_, e)| e["kind"] == "message" && truthy(&e["internal"])) {
                let text = words(&e["value"]["content"]);
                let Some(name) = text.strip_prefix("[Notice] Evidence set ").and_then(|t| t.split(' ').next()).map(String::from) else { continue };
                if i >= from { known.insert(name.clone(), text.clone()); }
                ever.insert(name, text);
            }
        }
        for (name, text) in ever {
            let gone = evidence::notice("remove", &name, None);
            // What it did and said with a set that is gone does not go on in a native conversation, as in the window.
            if text != gone && !now.iter().any(|n| n.1 == text) { self.engine.app.reset_boundary(&self.place.folder, &chat, &gone); known.insert(name, gone); }
        }
        for (name, text) in &now { if known.get(name) != Some(text) { chat.lock().unwrap().internal(text).map_err(|e| No::failed(format!("The session could not be written. {}", e.msg())))? } }
        Ok(())
    }
    /// A new session in which no turn could start is no session.
    pub fn forget_empty(&mut self) {
        let sess = self.engine.app.session();
        let ledger = sess.lock().unwrap();
        if self.fresh && ledger.events.iter().all(|e| e["kind"] == "headless" || truthy(&e["internal"])) { let _ = fs::remove_file(&self.engine.app.chat); }
    }
    fn outcome(&mut self, ctx: &Ctx, cut: Option<Cut>, began: Instant) -> Turned {
        let tally = std::mem::take(&mut ctx.feed.borrow_mut().tally);
        let session = self.session();
        let again = if ctx.world.chats() { String::new() } else { format!("baryframe-cli run --session {session} ") };
        let paused = tally.error.as_deref().is_some_and(|e| e.starts_with("Paused at ") && e.contains(" steps."));
        // A stop that came when the turn had already ended changed nothing.
        let status = if paused { "step_limit" } else if tally.stopped { if cut == Some(Cut::Timeout) { "timeout" } else { "stopped" } } else if tally.error.is_some() { "failed" } else { "completed" };
        // A damaged evidence image rejects a startup before a VM or command runs. The attempted
        // boot event is retained, but the result must not report it as a VM that started.
        if status == "failed" && ctx.feed.borrow().unready()
            && tally.error.as_deref().is_some_and(|e| !spoiled(e).is_empty()) {
            ctx.feed.borrow_mut().reject_unready_boot();
        }
        let (error, hint) = match status {
            "completed" => (String::new(), String::new()),
            "step_limit" => (format!("Paused at {} steps.", self.terms.steps), format!("{again}\"continue\" goes on.")),
            "timeout" => ("The turn was stopped when its time was up.".into(), format!("{again}\"continue\" goes on.")),
            "stopped" => (if cut == Some(Cut::Unread) { "Stopped, because nobody read the output any more." } else { "Stopped." }.to_string(), format!("{again}\"continue\" goes on.")),
            _ if tally.error.as_deref().is_some_and(|e| !spoiled(e).is_empty()) => { let e = tally.error.clone().unwrap_or_default(); let what = spoiled(&e); (e, what) }
            _ => (tally.error.clone().unwrap_or_default(), if again.is_empty() { "The session keeps what was completed, and your next message goes on from there.".into() } else { format!("The session keeps what was completed. {again}\"...\" goes on from there.") }),
        };
        let mut v = self.fields();
        if let (Some(v), Some(V::Object(l))) = (v.as_object_mut(), self.engine.bench.as_ref().map(|b| b.leave.fields())) { v.extend(l) }
        let sess = self.engine.app.session();
        let c = &self.terms.choice;
        let limit = self.engine.app.working_limit(&c.provider, &c.id);
        let x = sess.lock().unwrap();
        let ran = tally.calls.iter().filter(|c| c.ran()).count();
        let more = json!({"text": tally.text, "steps": tally.steps, "tool_calls": tally.calls.len(), "tools_run": ran, "handoffs": tally.handoffs, "turn_seconds": (began.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
            "usage": tally.usage.json(), "session_usage": totals(&x, Some(c)), "context": {"used": x.used, "limit": limit}, "native_thread": pick::thread(&x), "vm_started": ctx.feed.borrow().booted});
        if let (Some(v), V::Object(more)) = (v.as_object_mut(), more) { v.extend(more) }
        // That a provider lists a model says little. That it answered here is worth knowing. It informs only, so a failure to
        // write it down changes nothing.
        if status == "completed" { let _ = state::change_state(&ctx.world.data, |s| s["answered"][c.full()] = json!(crate::now())); }
        Turned { status, error, hint, text: tally.text, data: v }
    }
    /// One turn and nothing after it: it is announced, its reply is shown, and then the project and its VM are let go.
    pub fn only(mut self, ctx: &Ctx, prompt: &str, timer: Option<Map<String, V>>, limit: Option<Duration>, output: Option<&Path>) -> Turned {
        self.announce(ctx);
        let mut done = self.turn(ctx, prompt, timer, limit);
        if done.status == "completed" {
            let mut feed = ctx.feed.borrow_mut();
            let text = done.text.clone();
            // On a console the reply was shown while it was written.
            if !feed.out.live || feed.out.quiet { feed.out.answer(&text, Look::Reply) } else { feed.out.end_line() }
        } else { let mut feed = ctx.feed.borrow_mut(); let rest = std::mem::take(&mut feed.unsaid); feed.out.say(&rest, Look::Reply); }
        if let Some(p) = output.filter(|_| done.status == "completed") {
            if let Err(e) = fs::write(p, &done.text) { (done.status, done.error, done.hint) = ("failed", format!("The turn completed, but its reply could not be written to {}. {e}", p.display()), "The session has the reply.".into()) }
        }
        if done.data.is_null() { let _ = self.engine.close(ctx); return done }
        self.sum_up(ctx, &done);
        let wrong = self.engine.close(ctx);
        done.data["vm_clean"] = if done.data["vm_started"] == true { clean(ctx, &wrong) } else { V::Null };
        if let Some(e) = wrong {
            if done.status == "completed" { (done.status, done.error, done.hint) = ("failed", format!("The turn completed, but the VM did not shut down cleanly. {e}"), "The reply is complete. Check that the last file changes are there.".into()) }
            else { done.error += &format!("\nThe VM did not shut down cleanly either. {e}") }
        }
        done
    }
    /// The line a person reads when a turn is over.
    pub fn sum_up(&self, ctx: &Ctx, t: &Turned) {
        let (d, n) = (&t.data, |v: &V| commas(v.as_u64().unwrap_or(0)));
        if d.is_null() { return }
        let u = &d["usage"];
        let plural = |v: &V, one: &str, many: &str| format!("{} {}", n(v), if v == 1 { one } else { many });
        ctx.say(&format!("{} · {} · {} · {} in, {} from cache, {} out{} · context {} of {}{}", clock(d["turn_seconds"].as_f64().unwrap_or(0.0)), plural(&d["steps"], "step", "steps"), plural(&d["tools_run"], "command", "commands"),
            n(&u["input_tokens"]), n(&u["cache_read_tokens"]), n(&u["output_tokens"]), if truthy(&u["partial"]) { " (partial)" } else { "" }, n(&d["context"]["used"]), n(&d["context"]["limit"]), if ctx.world.chats() { String::new() } else { format!("\nContinue with --session {}", s(&d["session"])) }));
    }
}
/// What a session has used since it began. A price is known for models billed per use at published rates only.
pub fn totals(x: &crate::ledger::Session, c: Option<&Choice>) -> V {
    let priced = c.is_some_and(|c| !["Claude Code", "Codex"].contains(&c.provider.as_str())) && !x.unknown_cost;
    json!({"tokens": x.tokens, "output_tokens": x.output_tokens, "cache_read_tokens": x.cached, "cache_write_tokens": x.cache_writes, "partial": super::feed::unreported(&x.events),
        "estimated_usd": if priced { json!((x.cost * 1e6).round() / 1e6) } else { V::Null }, "seconds": (x.seconds * 100.0).round() / 100.0})
}
pub fn clock(seconds: f64) -> String {
    let n = seconds.round() as u64;
    if seconds < 10.0 { format!("{seconds:.1} s") } else if n < 60 { format!("{n} s") } else if n < 3600 { format!("{} min {} s", n / 60, n % 60) } else { format!("{} h {} min", n / 3600, n / 60 % 60) }
}
/// Where --output goes. Checked before the turn, so that its answer is not lost at the end.
fn target(name: &str) -> Result<PathBuf, No> {
    let p = std::path::absolute(name).map_err(|_| No::usage("--output needs a file."))?;
    if p.is_dir() || guest::reparse(&p) { return Err(No::usage(format!("--output needs a file, and {name} is not one."))) }
    if !p.parent().is_some_and(Path::is_dir) { return Err(No::usage(format!("There is no folder for {name}."))) }
    Ok(p)
}

/// What --dry-run does: all that can be checked without the provider, and what the turn would run on. It sends, opens and makes
/// nothing, and it does not wait for a project that is in use.
fn rehearse(ctx: &Ctx, prompt: &str) -> Result<Answer, No> {
    let data = &ctx.world.data;
    let (aim, cfg) = (Aim::take(ctx)?, profile::settings(data).map_err(No::failed)?);
    let ledger = aim.chat.as_deref().map(pick::peek).transpose()?;
    let place = aim.seen();
    if let (Some(x), Some(p)) = (&ledger, &place) { agrees(x, p)? }
    let t = terms(ctx, &cfg, aim.id(), ledger.as_ref())?;
    aim.ready(ctx)?;
    // A chat looks ahead in this way before a turn that may wait for the project itself.
    if !(ctx.world.chats() && ctx.p.has("wait")) {
        if state::window_open(data) { return Err(refused(Refused::Window)) }
        // What this program keeps open itself is in nobody's way, and neither is one that waits for commands in the background.
        let open = ctx.world.keep.as_ref().is_some_and(|k| k.has(aim.id())) || state::keeper(data, aim.id()).is_some_and(|k| k["idle"] == true);
        if let Some(who) = state::holder(data, aim.id()).filter(|_| !open) { return Err(refused(Refused::Project(who))) }
        if let Some(busy) = place.as_ref().and_then(|p| local::crowded(data, p)) { return Err(busy) }
    }
    let leave = place.as_ref().and_then(|p| p.local.as_ref()).map(|_| Leave::of(ctx)).transpose()?;
    let tuning = crate::controls::Settings::new(aim.id());
    if let Some(e) = &t.effort { tuning.admin(&mut cfg.clone(), &format!("session set effort {e}"), None).map_err(No::failed)?; }
    let effort = provider::effective_effort(&tuning.effective(&cfg), &t.choice.provider, &provider::metadata(&cfg, &t.choice.provider, &t.choice.id));
    let (open, sets) = (network(&cfg, aim.id(), leave.as_ref()), aim.place.as_ref().map(evidence).transpose()?.unwrap_or_default().iter().map(|r| s(&r["name"]).to_string()).collect::<Vec<_>>());
    let mut v = json!({"dry_run": true, "project": aim.place.as_ref().map(|p| &p.id), "project_name": aim.name, "execution": place.as_ref().map_or("vm", Place::mode), "session": aim.chat.as_deref().map(pick::stem), "new_session": aim.chat.is_none()});
    let more = json!({"effort": effort, "max_steps": t.steps, "network": open, "evidence": sets, "prompt_chars": crate::clen(prompt)});
    let own = place.as_ref().and_then(|p| p.local.as_ref());
    if let Some(own) = own { v["workdir"] = json!(own.dir.to_string_lossy()) }
    if let Some(v) = v.as_object_mut() { for part in [t.choice.fields(&cfg), more, leave.map_or(V::Null, |l| l.fields())] { if let V::Object(part) = part { v.extend(part) } } }
    let none = |all: &[String], none: &str| if all.is_empty() { none.to_string() } else { all.join(", ") };
    let commands = match (own, &leave) { (Some(own), Some(l)) => format!("in {}, {}{}", own.dir.display(), l.told(), own.tools.iter().map(|t| format!(", can read {}", t.display())).collect::<String>()), _ => "in a VM of the project's own".into() };
    let rows = [("Project", format!("{}{}", aim.name, aim.place.as_ref().map_or(", which would be made".into(), |p| format!(" ({})", p.id)))), ("Commands", commands), ("Session", aim.chat.as_deref().map_or("a new one".into(), pick::stem)),
        ("Model", format!("{} · {}, effort {effort}", t.choice.label, t.choice.billing(&cfg))), ("Steps", format!("{} at most", t.steps)), ("Network", none(&open, "isolated")), ("Evidence", none(&sets, "none")),
        ("Prompt", format!("{} characters", commas(crate::clen(prompt) as u64)))].map(|(k, x)| vec![k.to_string(), x]);
    Ok(Answer::new(v, format!("Nothing was sent. This is what would run:\n{}", columns(&rows))))
}

pub fn run(ctx: &Ctx) -> Result<Answer, No> {
    let limit = ctx.p.time("timeout")?;
    let output = ctx.p.get("output").map(target).transpose()?;
    let prompt = prompt(ctx)?;
    if ctx.halted() { return Err(No::new("stopped", "Stopped before anything began.")) }
    if ctx.p.has("dry-run") { return rehearse(ctx, &prompt) }
    let done = Desk::open(ctx, true)?.only(ctx, &prompt, None, limit, output.as_deref());
    if done.status == "completed" { return Ok(Answer::new(done.data, "")) }
    Err(No { status: done.status, error: done.error, hint: done.hint, data: done.data })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{fixture::{has_disk, metered}, tests::{files, Done, Rig}, Halt};
    use std::{sync::atomic::Ordering, thread};

    /// Presses Ctrl-C once something has happened.
    fn press(rig: &Rig, when: impl FnOnce() + Send + 'static) -> thread::JoinHandle<()> { let halt = rig.halt.clone(); thread::spawn(move || { when(); halt.ask(); }) }
    /// The kinds of its events in their order, without what is said on the way.
    fn kinds(d: &Done) -> Vec<String> { d.kinds().into_iter().filter(|k| k != "status").collect() }
    fn chats(rig: &Rig) -> usize { profile::chats(&rig.project()).len() }
    fn has(r: &V, want: &[(&str, V)]) { for (k, v) in want { assert_eq!(r[k], *v, "{k} of {r}") } }

    #[cfg(unix)]
    #[test]
    fn a_damaged_evidence_image_never_counts_as_a_run_command() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        let dir = rig.home.join("evidence-source");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a.txt"), "test").unwrap();
        let done = rig.json(&["evidence", "add", "site", dir.to_str().unwrap()]);
        assert_eq!(done.code, 0, "{}", done.out);
        let image = rig.project().join("evidence/site.raw");
        crate::evidence::readonly(&image, false).unwrap();
        let mut raw = fs::read(&image).unwrap();
        raw[600] ^= 1;
        fs::write(&image, raw).unwrap();
        let before = rig.boots();
        let done = rig.json(&["run", "$ cat /evidence/site/files/a.txt\n\nNever."]);
        let r = done.result();
        assert_eq!(done.code, 1, "{}", done.out);
        has(&r, &[("tools_run", json!(0)), ("vm_started", json!(false))]);
        assert!(s(&r["error"]).contains("no longer matches") && s(&r["hint"]).contains("evidence remove site"), "{r}");
        let calls: Vec<V> = done.lines().into_iter().filter(|e| e["type"] == "tool_result").collect();
        assert_eq!(calls.len(), 1);
        has(&calls[0], &[("ran", json!(false)), ("seconds", V::Null), ("exit", V::Null)]);
        assert_eq!(rig.boots(), before);
    }

    #[cfg(unix)]
    #[test]
    fn a_turn_runs_commands_in_the_vm_and_a_later_run_goes_on_from_it() {
        let (rig, model) = Rig::with_model();
        rig.vm();
        let done = rig.json(&["run", "First I look.\n$ echo one > a.txt; cat a.txt\n\n$ echo two >> a.txt; cat a.txt; exit 3\n\nIt says: {}"]);
        let r = done.result();
        assert_eq!((s(&r["status"]), s(&r["text"]).trim_end()), ("completed", "It says: Exit 3\none\ntwo"), "{}", done.out);
        assert_eq!(kinds(&done), ["start", "step", "usage", "message", "tool", "vm", "vm", "tool_result", "step", "usage", "tool", "tool_result", "step", "usage", "message", "result"]);
        let all = done.lines();
        let told: Vec<(&str, &V, &str)> = all.iter().filter(|e| e["type"] == "tool_result").map(|e| (s(&e["id"]), &e["exit"], s(&e["output"]))).collect();
        assert_eq!(told, [("call-1", &json!(0), "one\n"), ("call-2", &json!(3), "one\ntwo\n")]);
        has(&r, &[("steps", json!(3)), ("tool_calls", json!(2)), ("tools_run", json!(2)), ("vm_started", json!(true)), ("vm_clean", json!(true)), ("native_thread", V::Null), ("billing", json!("metered")), ("execution", json!("vm")),
            ("usage", json!({"requests": 3, "input_tokens": 30, "output_tokens": 15, "cache_read_tokens": 300, "cache_write_tokens": 0, "partial": false}))]);
        assert_eq!((fs::read_to_string(rig.disk().join("a.txt")).unwrap().as_str(), rig.boots()), ("one\ntwo\n", 1));
        // Another process later, with nothing but the session's ID.
        let again = rig.json(&["run", "--session", s(&r["session"]), "$ cat a.txt\n\nStill there: {}"]).result();
        assert_eq!((s(&again["text"]).trim_end(), rig.boots(), chats(&rig)), ("Still there: Exit 0\none\ntwo", 2, 1), "{again}");
        has(&again, &[("session", r["session"].clone()), ("label", r["label"].clone()), ("steps", json!(2))]);
        assert_eq!(again["session_usage"]["tokens"], json!(5 * 115));
        assert!(model.asked().pop().unwrap().to_string().contains("First I look."), "the second turn does not know the first");
        let people = rig.ledger(s(&r["session"])).iter().filter(|e| truthy(&e["human"])).count();
        assert_eq!(people, 2);
    }
    /// The window is another face of the same engine. Here each prompt is a program of its own, and the window stays open for all of them.
    #[cfg(unix)]
    #[test]
    fn the_window_asks_and_writes_the_same() {
        use super::super::{feed::{Feed, Screen}, fixture::until, out::Out};
        use std::{cell::RefCell, rc::Rc};
        let ((rig, one), (win, two)) = (Rig::with_model(), Rig::with_model());
        let all = ["Hello.", "First I look.\n$ echo one > a.txt; cat a.txt\n\n$ cat a.txt; echo beside >&2; exit 3\n\nSo: {}", "This is cut\n[cut]\n\nand goes on here.", "[fail 400 Why.]", "$ fh limits\n\nThey are: {}", "$ cat a.txt\n\nStill: {}"];
        // Unless its owner said something, a turn may take 256 steps here and 64 in the window.
        for r in [&rig, &win] { r.vm(); assert_eq!(r.go(&["config", "set", "max_steps", "40"]).code, 0) }
        for (i, p) in all.iter().enumerate() {
            let mut line = vec!["run", *p];
            if i > 0 { line.push("--continue") }
            rig.go(&line);
        }
        let (w, sink) = (win.world(""), || (Box::new(std::io::sink()) as Box<dyn std::io::Write + Send>, false));
        let feed = Rc::new(RefCell::new(Feed::new(Out::new(false, false, sink(), sink(), false), false, false)));
        let mut app = crate::app::App::new(Box::new(Screen(feed)), crate::app::Host { data: w.data, seal: w.seal, paths: w.paths, endpoint: w.endpoint }).unwrap();
        for p in all {
            assert!(app.launch(p, true), "{p}");
            until("the end of the turn", || { app.poll(); !app.busy });
        }
        app.quit();
        let (here, there) = (one.asked(), two.asked());
        assert_eq!((here.len(), there.len()), (11, 11));
        for (a, b) in here.iter().zip(&there) { assert_eq!(a, b) }
        let wrote = |rig: &Rig| {
            let when = |v: &mut V| if let Some(at) = v.as_object_mut().and_then(|o| o.get_mut("at")) { *at = V::Null };
            let mut all = rig.ledger(&pick::stem(&profile::chats(&rig.project())[0]));
            all.retain(|e| e["kind"] != "headless");
            for e in &mut all { when(e); when(&mut e["value"]); if e["kind"] == "elapsed" { e["value"] = V::Null } }
            all
        };
        let (here, there) = (wrote(&rig), wrote(&win));
        assert!(here.len() > 30 && here.len() == there.len(), "{} and {}", here.len(), there.len());
        for (a, b) in here.iter().zip(&there) { assert_eq!(a, b) }
    }
    #[cfg(unix)]
    #[test]
    fn a_plan_keeps_one_native_thread_through_commands_and_a_cold_start() {
        let (rig, codex) = Rig::with_plan();
        rig.vm();
        let done = rig.json(&["run", "Looking.\n$ echo one > a.txt; cat a.txt\n\n$ cat a.txt a.txt\n\nDone: {}", "--effort", "high"]);
        let r = done.result();
        assert_eq!((s(&r["status"]), s(&r["text"]).trim_end()), ("completed", "Done: Exit 0\none\none"), "{}", done.out);
        has(&r, &[("billing", json!("subscription")), ("effort", json!("high")), ("steps", json!(3)), ("tools_run", json!(2)), ("vm_clean", json!(true)), ("session_usage", { let mut u = r["session_usage"].clone(); u["estimated_usd"] = V::Null; u })]);
        // One process with one thread, and one native turn for all of it.
        let calls = codex.calls(0);
        assert_eq!((codex.sent().len(), calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>()), (1, vec!["thread/start", "turn/start"]));
        let thread = r["native_thread"].clone();
        assert_eq!((s(&thread["client"]), &thread["id"]), ("codex", &calls[1].1["threadId"]));
        // A new process opens the same thread, and tells it only what is new.
        let again = rig.json(&["run", "-s", s(&r["session"]), "$ cat a.txt\n\nStill: {}"]).result();
        assert_eq!(s(&again["text"]).trim_end(), "Still: Exit 0\none", "{again}");
        has(&again, &[("native_thread", thread.clone()), ("effort", json!("high")), ("provider", json!("codex"))]);
        let calls = codex.calls(1);
        assert_eq!((codex.sent().len(), calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), &calls[0].1["threadId"]), (2, vec!["thread/resume", "turn/start"], &thread["id"]));
        assert!(!calls[1].1.to_string().contains("Looking.") && calls[1].1.to_string().contains("Still: "), "{}", calls[1].1);
    }
    /// What the VM can reach is part of what the client was told when its thread began. Under other terms that thread is not gone
    /// on with: another begins, which is given all that was said.
    #[test]
    fn a_plan_starts_another_thread_when_the_vm_can_reach_something_else() {
        let (rig, codex) = Rig::with_plan();
        let first = rig.json(&["run", "The first answer."]).result();
        let id = s(&first["session"]).to_string();
        let mut thread = first["native_thread"]["id"].clone();
        assert_eq!(rig.json(&["config", "set", "mcp_url", "https://a.example/mcp"]).code, 0);
        let mut process = 0;
        for (key, value) in [("vm_egress", "web"), ("vm_ingress", "8080:3000"), ("git_remote", "https://github.com/example/example.git"), ("mcp", "on"), ("vm_egress", "off")] {
            assert_eq!(rig.json(&["config", "set", key, value]).code, 0, "{key}");
            let r = rig.json(&["run", "-s", &id, "Another answer."]).result();
            process += 1;
            let calls = codex.calls(process);
            assert_eq!((s(&r["text"]), calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>()), ("Another answer.", vec!["thread/start", "turn/start"]), "{key}: {r}");
            assert!(r["native_thread"]["id"] != thread && calls[1].1.to_string().contains("The first answer."), "{key}: {}", calls[1].1);
            thread = r["native_thread"]["id"].clone();
            // As long as nothing changes, it is the same one.
            let r = rig.json(&["run", "-s", &id, "One more."]).result();
            process += 1;
            let calls = codex.calls(process);
            assert_eq!((calls[0].0.as_str(), &calls[0].1["threadId"], &r["native_thread"]["id"]), ("thread/resume", &thread, &thread), "{key}");
            assert!(!calls[1].1.to_string().contains("The first answer."), "{key}: {}", calls[1].1);
        }
    }
    #[test]
    fn a_turn_without_commands_starts_no_vm() {
        let (mut rig, model) = Rig::with_model();
        let done = rig.go(&["run", "Hello there."]);
        assert_eq!((done.code, done.out.as_str()), (0, "Hello there.\n"), "{}", done.err);
        let id = pick::stem(&profile::chats(&rig.project())[0]);
        assert!(done.err.starts_with(&format!("Alpha · session {id} (new) · {} · metered\n", metered())) && done.err.contains(" · 1 step · 0 commands · 10 in, 100 from cache, 5 out · context ") && done.err.ends_with(&format!("Continue with --session {id}\n")), "{}", done.err);
        assert!(!has_disk(&rig.project()) && rig.boots() == 0);
        assert_eq!(model.asked().len(), 1);
        // On a console the reply is shown while it is written, and once.
        rig.live = true;
        assert_eq!(rig.go(&["run", "Hello again."]).out, "Hello again.\n");
        // For a program, all of it or only the end.
        let done = rig.json(&["run", "Hello program.", "--deltas"]);
        let all = done.lines();
        assert_eq!(kinds(&done), ["start", "step", "text", "text", "usage", "message", "result"]);
        assert_eq!(all.iter().filter(|e| e["type"] == "text").map(|e| s(&e["delta"])).collect::<String>(), "Hello program.");
        has(&all[0], &[("new_session", json!(true)), ("max_steps", json!(256)), ("network", json!([])), ("evidence", json!([])), ("schema", json!(SCHEMA)), ("project_name", json!("Alpha")), ("command", json!("run"))]);
        assert_eq!((&all[0]["session"], &all[0]["run"]), (&done.result()["session"], &done.result()["run"]));
        has(&done.result(), &[("vm_started", json!(false)), ("vm_clean", V::Null)]);
        let done = rig.json(&["run", "Hello program.", "--quiet"]);
        assert_eq!((kinds(&done), s(&done.result()["text"])), (vec!["result".to_string()], "Hello program."));
        // Quiet for a person: the answer alone.
        rig.live = false;
        let done = rig.go(&["run", "Hello.", "-q"]);
        assert_eq!((done.out.as_str(), done.err.as_str()), ("Hello.\n", ""));
    }
    #[test]
    fn ctrl_c_ends_a_reply_and_the_session_goes_on_later() {
        let (mut rig, model) = Rig::with_model();
        let pressed = press(&rig, model.watch(1));
        let done = rig.json(&["run", "Half a re\n[hang]"]);
        pressed.join().unwrap();
        let r = done.result();
        assert_eq!((done.code, s(&r["status"]), s(&r["error"]), s(&r["text"])), (130, "stopped", "Stopped.", ""), "{r}");
        // What that request used was never reported, and that is said.
        assert_eq!((&r["usage"]["requests"], &r["usage"]["partial"], &r["session_usage"]["partial"]), (&json!(0), &json!(true), &json!(true)));
        let id = s(&r["session"]);
        assert!(s(&r["hint"]).contains(&format!("run --session {id} ")));
        let kinds: Vec<String> = rig.ledger(id).iter().map(|e| s(&e["kind"]).to_string()).collect();
        assert_eq!(kinds, ["headless", "message", "ended", "elapsed"]);
        rig.halt = Halt::default();
        has(&rig.json(&["session", "status", id]).result(), &[("last_turn", json!("stopped")), ("turns", json!(1))]);
        let r = rig.json(&["run", "-c", "Going on."]).result();
        assert_eq!((s(&r["status"]), s(&r["session"]), s(&r["text"]), &r["usage"]["partial"], &r["session_usage"]["partial"]), ("completed", id, "Going on.", &json!(false), &json!(true)), "{r}");
        // Pressed before anything began, it begins nothing.
        rig.halt.ask();
        assert_eq!((rig.json(&["run", "Too late."]).code, model.asked().len(), chats(&rig)), (130, 2, 1));
    }
    #[test]
    fn an_interrupted_plan_counts_what_it_was_told() {
        let (mut rig, codex) = Rig::with_plan();
        // The first reply is whole. The second one has begun when the time is up.
        let r = rig.json(&["run", "Ready."]).result();
        let id = s(&r["session"]).to_string();
        let done = rig.json(&["run", "-s", &id, "Half a re\n[hang]", "--timeout", "1s"]);
        let r = done.result();
        assert_eq!((done.code, s(&r["status"]), s(&r["error"])), (6, "timeout", "The turn was stopped when its time was up."), "{r}");
        assert_eq!(r["usage"], json!({"requests": 1, "input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 100, "cache_write_tokens": 0, "partial": true}));
        assert_eq!((&r["session_usage"]["tokens"], &r["session_usage"]["partial"]), (&json!(230), &json!(true)));
        // Where a cut off thread stands is not known, so the next turn starts another one from the ledger. Nothing is lost or said twice.
        assert_eq!(r["native_thread"], V::Null);
        rig.halt = Halt::default();
        let r = rig.json(&["run", "-s", &id, "Going on."]).result();
        assert_eq!((s(&r["text"]), &r["usage"]["partial"]), ("Going on.", &json!(false)), "{r}");
        let calls = codex.calls(2);
        assert_eq!(calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["thread/start", "turn/start"]);
        let told = calls[1].1.to_string();
        assert!(told.contains("Ready.") && told.contains("Half a re") && told.matches("Going on.").count() == 1, "{told}");
    }
    #[cfg(unix)]
    #[test]
    fn ctrl_c_ends_a_command_and_the_vm_shuts_down() {
        let (rig, model) = Rig::with_model();
        rig.vm();
        let began = rig.disk().join("began");
        let pressed = press(&rig, move || super::super::fixture::until("the command", || began.exists()));
        let done = rig.json(&["run", "$ touch began; sleep 30; touch ended\n$ touch never\n\nNot reached."]);
        pressed.join().unwrap();
        let r = done.result();
        assert_eq!((done.code, s(&r["status"])), (130, "stopped"), "{r}");
        has(&r, &[("tool_calls", json!(2)), ("tools_run", json!(1)), ("vm_started", json!(true)), ("vm_clean", json!(true))]);
        // The request had been answered and counted. Only the command was cut off.
        assert_eq!((&r["usage"]["partial"], model.asked().len()), (&json!(false), 1));
        let told: Vec<(bool, bool)> = done.lines().iter().filter(|e| e["type"] == "tool_result").map(|e| (e["ran"] == true, e["ok"] == true)).collect();
        assert_eq!(told, [(true, false), (false, false)]);
        assert!(!rig.disk().join("ended").exists() && !rig.disk().join("never").exists());
    }
    #[cfg(unix)]
    #[test]
    fn a_turn_pauses_at_its_step_limit_and_goes_on_when_told() {
        let (rig, model) = Rig::with_model();
        rig.vm();
        let done = rig.json(&["run", "$ echo hi\n\nNot yet.", "--max-steps", "1"]);
        let r = done.result();
        assert_eq!((done.code, s(&r["status"]), s(&r["error"]), &r["steps"], &r["tools_run"]), (5, "step_limit", "Paused at 1 steps.", &json!(1), &json!(1)), "{r}");
        assert_eq!(rig.json(&["session", "status"]).result()["last_turn"], "step_limit");
        let r = rig.json(&["run", "-c", "Going on."]).result();
        assert_eq!((s(&r["text"]), model.asked().len(), chats(&rig)), ("Going on.", 2, 1));
    }
    #[test]
    fn a_reply_in_pieces_is_one_answer() {
        let (rig, model) = Rig::with_model();
        for (prompt, whole, asked) in [("One half, \n[cut]\n\nand the other.", "One half, and the other.", "Continue from where your reply was cut."), ("First.\n[pause]\n\nSecond.", "First.\n\nSecond.", "Continue.")] {
            assert_eq!(rig.go(&["run", prompt]).out, format!("{whole}\n"));
            let done = rig.json(&["run", prompt]);
            assert_eq!((s(&done.result()["text"]), &done.result()["steps"]), (whole, &json!(2)), "{}", done.out);
            // The words the engine really uses. feed.rs has a copy of them.
            assert_eq!(model.asked().last().unwrap()["messages"].as_array().unwrap().last().unwrap()["content"][0]["text"], asked);
        }
    }
    #[test]
    fn a_refusal_is_a_failure_with_its_reason() {
        let (rig, model) = Rig::with_model();
        let output = rig.home.join("reply.txt");
        let done = rig.json(&["run", "[fail 400 The model is not available to you.]", "--output", output.to_str().unwrap()]);
        let r = done.result();
        assert!(done.code == 1 && s(&r["error"]).contains("The model is not available to you.") && s(&r["text"]).is_empty(), "{r}");
        assert_eq!((&r["usage"]["requests"], &r["usage"]["partial"], model.asked().len(), output.exists()), (&json!(0), &json!(false), 1, false));
        let ended: Vec<V> = rig.ledger(s(&r["session"])).into_iter().filter(|e| e["kind"] == "ended").collect();
        assert!(ended.len() == 1 && s(&ended[0]["value"]).contains("not available"), "{ended:?}");
        assert_eq!(rig.json(&["session", "status"]).result()["last_turn"], "failed");
        // For a person: nothing on standard output that could be taken for an answer.
        let done = rig.go(&["run", "[fail 400 No.]"]);
        assert!(done.code == 1 && done.out.is_empty() && done.err.contains("No."), "{} / {}", done.out, done.err);
        // Only a completed turn shows that a model answers here.
        assert!(state::state(&rig.data())["answered"].is_null());
        rig.go(&["run", "Fine."]);
        assert!(state::state(&rig.data())["answered"][format!("anthropic/{}", provider::MODELS[0].1)].is_string());
    }
    #[test]
    fn what_cannot_run_leaves_nothing_behind() {
        let (mut rig, model) = Rig::with_model();
        // Billed per use, and only a subscription is allowed.
        rig.vars.insert("BARYFRAME_SUBSCRIPTION".into(), "1".into());
        let by_name = rig.json(&["run", "Hello.", "--model", &format!("anthropic/{}", provider::MODELS[0].1)]);
        for done in [by_name, rig.json(&["run", "Hello."])] {
            let r = done.result();
            assert!(done.code == 3 && s(&r["error"]).contains("is billed per use"), "{r}");
        }
        rig.vars.clear();
        assert_eq!(rig.json(&["run", "Hello.", "--subscription"]).code, 3);
        // No key.
        fs::remove_file(profile::keyfile(&rig.data(), "Anthropic").unwrap()).unwrap();
        let r = rig.json(&["run", "Hello."]).result();
        assert!(r["exit"] == 3 && s(&r["error"]).starts_with("No API key is saved for") && s(&r["hint"]).contains("provider set anthropic"), "{r}");
        for (line, why) in [(vec!["run", "x", "--effort", "extreme"], "has no effort extreme"), (vec!["run", "x", "--max-steps", "0"], "--max-steps needs"), (vec!["run", "x", "--timeout", "never"], "--timeout needs"),
            (vec!["run", "x", "-s", "abcd", "-c"], "Give one of them."), (vec!["run", "x", "--create"], "--create makes"), (vec!["run", "x", "-c"], "has no session to continue"), (vec!["run", "x", "--output", "no/such/folder/x"], "There is no folder"),
            (vec!["run", "x", "-p", "Nothing"], "There is no project Nothing.")] {
            let r = rig.json(&line).result();
            assert!(r["exit"] == 2 && s(&r["error"]).contains(why), "{line:?}: {r}");
        }
        assert_eq!((chats(&rig), model.asked().len(), rig.boots()), (0, 0, 0));
        assert_eq!(files(&rig.project()), ["project.json"]);
    }
    #[test]
    fn a_project_in_use_is_refused_or_waited_for() {
        let (rig, model) = Rig::with_model();
        let id = pick::stem(&rig.project());
        let hold = state::Hold::take(&rig.data(), &id, "r1", json!({"command": "run", "session": "s1"}), Duration::ZERO, &|| false).unwrap();
        let done = rig.json(&["run", "Hello."]);
        let r = done.result();
        assert_eq!((done.code, s(&r["status"]), &r["in_use"]["run"], &r["in_use"]["session"]), (4, "busy", &json!("r1"), &json!("s1")), "{r}");
        assert_eq!((chats(&rig), model.asked().len()), (0, 0));
        // Another project is free.
        assert_eq!(rig.json(&["run", "Hello.", "-p", "Beta", "--create"]).code, 0);
        let free = thread::spawn(move || { thread::sleep(Duration::from_millis(700)); drop(hold) });
        assert_eq!(s(&rig.json(&["run", "Hello.", "-p", "Alpha", "--wait", "30s"]).result()["text"]), "Hello.");
        free.join().unwrap();
        // While it runs, others are told what it does, and one of them can stop it.
        let watch = model.watch(3);
        let (data, alpha) = (rig.data(), id.clone());
        let other = thread::spawn(move || { watch(); let by = state::holder(&data, &alpha).unwrap(); state::ask_stop(&data, &alpha, s(&by["run"])).unwrap(); by });
        let done = rig.json(&["run", "-p", "Alpha", "Half a re\n[hang]"]);
        let by = other.join().unwrap();
        assert_eq!((done.code, s(&done.result()["status"])), (130, "stopped"));
        has(&by, &[("command", json!("run")), ("project_name", json!("Alpha")), ("session", done.result()["session"].clone()), ("model", json!(metered()))]);
        assert!(state::holder(&rig.data(), &id).is_none());
    }
    #[test]
    fn a_run_that_nobody_reads_stops() {
        let (rig, model) = Rig::with_model();
        rig.unread.store(true, Ordering::SeqCst);
        let done = rig.json(&["run", "One.\n[pause]\n\nTwo.\n[pause]\n\nThree.\n[hang]"]);
        assert_eq!((done.code, done.out.as_str()), (130, ""));
        assert!(model.asked().len() < 3);
        // With only the answer to write, that is noticed when it is there. It was not delivered, and the session has it.
        let done = rig.go(&["run", "The answer."]);
        assert_eq!(done.code, 1);
        assert!(rig.ledger(&pick::stem(&pick::newest(&Place::read(&rig.project()).unwrap()).unwrap())).iter().any(|e| e["value"]["role"] == "assistant"));
    }
    /// What the command line says is for this session. What the owner chose, here or in another program, stays.
    #[test]
    fn the_owners_settings_are_not_changed_by_a_run() {
        let (rig, model) = Rig::with_model();
        let project = pick::stem(&rig.project());
        let mut cfg = rig.settings();
        cfg["prefs"] = json!({"effort": "low", "max_steps": 9});
        cfg["helpers"] = json!({project.as_str(): [metered(), "Anthropic", provider::MODELS[0].1]});
        cfg["catalog"] = json!({"Codex": {"gpt-test": {"efforts": ["low", "high"]}}});
        rig.configure(cfg.clone());
        let done = rig.json(&["run", "Hello."]);
        has(&done.lines()[0], &[("max_steps", json!(9)), ("effort", json!("low"))]);
        assert_eq!(done.code, 0, "{}", done.out);
        let watch = model.watch(2);
        let (path, mut newer) = (rig.data().join("settings.json"), cfg.clone());
        newer["prefs"]["vm_ram"] = json!(512);
        let (halt, text) = (rig.halt.clone(), newer.to_string());
        let other = thread::spawn(move || { watch(); fs::write(path, text).unwrap(); halt.ask(); });
        let done = rig.json(&["run", "Half a re\n[hang]", "--effort", "high", "--max-steps", "3"]);
        other.join().unwrap();
        has(&done.lines()[0], &[("max_steps", json!(3)), ("effort", json!("high"))]);
        assert_eq!((done.code, rig.settings()), (130, newer));
    }
    #[test]
    fn on_a_plan_only_a_subagent_that_costs_money_is_left_out() {
        let (rig, _codex) = Rig::with_plan();
        let mut cfg = rig.settings();
        cfg["helpers"] = json!({pick::stem(&rig.project()): [metered(), "Anthropic", provider::MODELS[0].1]});
        rig.configure(cfg.clone());
        let done = rig.json(&["run", "Hello.", "--subscription"]);
        let said: Vec<V> = done.lines().into_iter().filter(|e| e["type"] == "notice").collect();
        assert!(done.code == 0 && said.len() == 1 && s(&said[0]["text"]).contains("is billed per use, so this run does without it."), "{}", done.out);
        // The size of its context, which the client told, is all that is new.
        let mut now = rig.settings();
        now["catalog"] = cfg["catalog"].clone();
        assert_eq!(now, cfg);
    }
    #[test]
    fn a_prompt_comes_from_an_argument_a_file_or_standard_input() {
        let (rig, _model) = Rig::with_model();
        let file = rig.home.join("prompt.md");
        let name = file.to_str().unwrap();
        fs::write(&file, "\u{feff}From a file.\r\n").unwrap();
        let output = rig.home.join("reply.txt");
        fs::write(&output, "old").unwrap();
        for (line, input, want) in [(vec!["run", "From the line."], "", "From the line."), (vec!["run"], "From a pipe.\n", "From a pipe."), (vec!["run", "-"], "From a pipe.", "From a pipe."), (vec!["run", "--file", name], "not read", "From a file."),
            (vec!["run", "From the line.\n[echo]", "-"], "and a pipe\n", "From the line.\n[echo]\n\nand a pipe"), (vec!["run", "-f", name, "-"], "", "From a file."), (vec!["run", "From the line.", "-o", output.to_str().unwrap()], "not read", "From the line.")] {
            let done = rig.go_with(&line, input);
            assert_eq!((done.code, done.out.as_str()), (0, format!("{want}\n").as_str()), "{line:?}: {}", done.err);
        }
        assert_eq!(fs::read_to_string(&output).unwrap(), "From the line.");
        fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
        for (line, input, why) in [(vec!["run"], " \n", "There is no prompt."), (vec!["run", "a", "b"], "", "between quotes"), (vec!["run", "a", "--file", name], "", "Give the prompt once"), (vec!["run", "--file", "-"], "", "--file needs a file"),
            (vec!["run", "--file", "nothing.md"], "", "The file nothing.md could not be read."), (vec!["run", "--file", name], "", "is not whole UTF-16 text."), (vec!["run"], &"x".repeat(LONGEST + 1), "longer than 1 MiB")] {
            let done = rig.go_with(&line, input);
            assert!(done.code == 2 && done.out.is_empty() && done.err.contains(why), "{line:?}: {}", done.err);
        }
    }
    #[test]
    fn text_is_read_as_it_was_written() {
        let wide = |t: &str, le: bool| { let mut raw = if le { vec![0xff, 0xfe] } else { vec![0xfe, 0xff] }; raw.extend(t.encode_utf16().flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() })); raw };
        let text = "naïve 日本 🚀\r\n";
        for raw in [text.as_bytes().to_vec(), format!("\u{feff}{text}").into_bytes(), wide(text, true), wide(text, false)] { assert_eq!(decode(raw, "x").unwrap(), text) }
        for (raw, why) in [(vec![b'a', 0xe9], "x is not UTF-8 text."), (vec![b'a', 0, b'b'], "x is not text."), (vec![0xff, 0xfe, 0x00, 0xd8], "x is not whole UTF-16 text."), (vec![0xff, 0xfe, b'a'], "x is not whole UTF-16 text.")] {
            assert_eq!(decode(raw, "x").unwrap_err().error, why);
        }
        for (seconds, want) in [(0.04, "0.0 s"), (9.94, "9.9 s"), (59.4, "59 s"), (61.0, "1 min 1 s"), (3661.0, "1 h 1 min")] { assert_eq!(clock(seconds), want) }
    }
}
