//! The engine at work for one command: the window's App on one project, with nobody there to answer a dialog.
use super::{feed::Screen, keep, local::{self, Bench}, pick::Place, state::{self, Hold, Refused}, Ctx, No};
use crate::{app::{App, Msg}, prefs, Fail, Stop, V};
use serde_json::json;
use std::{cell::{Cell, RefCell}, fs::File, sync::{Arc, Mutex}, thread, time::{Duration, Instant}};

/// The loop sleeps this long when nothing happens. A message wakes it at once, so this only bounds how late Ctrl-C, a stop
/// asked for elsewhere and a time limit are seen.
pub const TICK: Duration = Duration::from_millis(200);
/// A VM gets 14 seconds for a clean stop before it is ended. The rest is for one that was still starting.
const CLOSE: Duration = Duration::from_secs(150);

/// Why work was asked to end early.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cut { Stopped, Timeout,
    /// Whoever read standard output is gone.
    Unread }

// In this order: the App lets go of its files, and commands on this computer have ended, before the project is free for another program.
pub struct Engine { pub app: App,
    /// Where commands run if the project has no VM.
    pub bench: Option<Bench>, pub hold: Hold, place: Place }

/// The engine that stays open between the commands of serve, of chat and of keep, with its VM and the model's own program, so that the
/// next command on the same project goes on at once.
pub struct Keep { slot: RefCell<Option<Kept>>,
    /// The command that keeps it, and how long an unused project may stay, where that is not left to its setting.
    by: &'static str, most: Cell<Option<Duration>>,
    /// How commands that others start come in to use it, where they can.
    door: V }
struct Kept { app: App, hold: Hold, place: Place,
    /// Since when nothing used it, and how long that may be.
    since: Instant, idle: Duration }
impl Keep {
    pub fn new(by: &'static str, most: Option<Duration>) -> Keep { Keep { slot: RefCell::default(), by, most: Cell::new(most), door: V::Null } }
    pub fn with_door(self, door: V) -> Keep { Keep { door, ..self } }
    pub fn opens(&self) -> bool { self.door.is_object() }
    pub fn has(&self, project: &str) -> bool { self.slot.borrow().as_ref().is_some_and(|k| k.place.id == project) }
    /// Whether a VM goes on in it.
    pub fn awake(&self) -> bool { self.slot.borrow().as_ref().is_some_and(|k| k.app.machine.as_ref().is_some_and(|m| m.awake())) }
    /// Lets the engine go that is open on this project, or whichever is. What did not end as it should is told.
    pub fn leave(&self, ctx: &Ctx, project: Option<&str>) { if let Some(wrong) = self.go(ctx, project) { ctx.notice(&wrong) } }
    pub fn go(&self, ctx: &Ctx, project: Option<&str>) -> Option<String> {
        let k = self.slot.borrow_mut().take_if(|k| project.is_none_or(|p| k.place.id == p))?;
        let wrong = end(ctx, k.app, None, k.hold).map(|e| format!("The VM of project {} did not shut down cleanly. {e} Check that the last file changes are there.", k.place.name));
        if wrong.is_none() { ctx.event("status", json!({"text": format!("Project {} is free again.", k.place.name)})) }
        wrong
    }
    /// The engine for one more command, if it is open on this project and all is as it was. Any other one is let go.
    fn take(&self, ctx: &Ctx, place: &Place, about: &V) -> Option<(App, Hold)> {
        let mut k = self.slot.borrow_mut().take()?;
        // A VM takes its settings when it starts. One that runs with others is started again.
        if k.place.folder == place.folder && k.place.local == place.local && !k.hold.stop_asked() && k.app.reread() == Ok(false) {
            k.hold.again(&ctx.run, about.clone());
            return Some((k.app, k.hold))
        }
        *self.slot.borrow_mut() = Some(k);
        self.leave(ctx, None);
        None
    }
    fn put(&self, ctx: &Ctx, mut app: App, mut hold: Hold, place: Place) {
        app.site = None;
        let idle = self.most.get().unwrap_or_else(|| Duration::from_secs(prefs::get_n(&app.config, "idle_seconds", &place.id).max(0) as u64));
        // The engine puts the VM to sleep by itself, but no sooner than that.
        app.idle = idle.as_secs_f64();
        // Other programs see that it waits, and can ask it to go, or come in.
        hold.door = self.door.clone();
        hold.again(&ctx.run, json!({"command": self.by, "project": place.id, "project_name": place.name, "idle": true, "vm": app.machine.as_ref().is_some_and(|m| m.awake())}));
        *self.slot.borrow_mut() = Some(Kept { app, hold, place, since: Instant::now(), idle });
    }
    /// It was used just now. With a time, it may be unused for that long from here on. Returns how long that is.
    pub fn stay(&self, most: Option<Duration>) -> Duration {
        if most.is_some() { self.most.set(most) }
        let idle = self.most.get().unwrap_or_default();
        if let Some(k) = self.slot.borrow_mut().as_mut() { (k.since, k.idle, k.app.idle) = (Instant::now(), idle, idle.as_secs_f64()) }
        idle
    }
    /// Why it is time to let the project go, once it is.
    pub fn over(&self) -> Option<String> {
        let slot = self.slot.borrow();
        let k = slot.as_ref()?;
        if k.hold.stop_asked() { Some("Another command asked for that.".into()) } else { (k.since.elapsed() >= k.idle).then(|| format!("No command came for {}.", keep::span(k.idle))) }
    }
    /// Called while nothing is asked for: the engine looks after its VM. Returns what the owner should know.
    pub fn tend(&self, ctx: &Ctx) -> Option<String> {
        self.slot.borrow_mut().as_mut()?.app.poll_wait(Duration::ZERO);
        let mut feed = ctx.feed.borrow_mut();
        feed.settle();
        feed.tally.error.take()
    }
    /// The same, and the project is let go when it is time for that.
    pub fn idle(&self, ctx: &Ctx) -> Vec<String> {
        let wrong = self.tend(ctx);
        wrong.into_iter().chain(if self.over().is_some() { self.go(ctx, None) } else { None }).collect()
    }
}

pub fn refused(r: Refused) -> No {
    match r {
        Refused::Window => No::new("busy", "The Baryframe window is open, and it has its data folder to itself.")
            .hint("Close the window, or add --wait 10m to wait until it is closed.").with(json!({"in_use": {"window": true}})),
        Refused::Project(who) => {
            let text = |k: &str| crate::s(&who[k]).to_string();
            let since = Some(text("started")).filter(|t| !t.is_empty()).map(|t| format!(", since {t}")).unwrap_or_default();
            No::new("busy", format!("Another run is using this project: {} (process {}{since}).", Some(text("command")).filter(|c| !c.is_empty()).unwrap_or("a command".into()), who["pid"]))
                .hint("Add --wait 10m to wait for it. baryframe-cli stop ends it.").with(json!({"in_use": who}))
        }
        Refused::Stopped => No::new("stopped", "Stopped while waiting."),
        Refused::Io(e) => No::failed(format!("The data folder could not be locked. {e}")),
    }
}

/// A project for this command alone, and this program's share of the data folder. Both are free again when they are dropped, the
/// project first. `about` tells other programs what this run is doing.
pub fn reserve(ctx: &Ctx, project: &str, about: V) -> Result<(Hold, File), No> { reserve_until(ctx, project, about, Instant::now() + ctx.wait()?) }
/// The same for a change beside the engine. None: it is open on that project here, so no other program has it.
pub fn beside(ctx: &Ctx, project: &str, about: V) -> Result<Option<(Hold, File)>, No> {
    if ctx.world.keep.as_ref().is_some_and(|k| k.has(project)) { Ok(None) } else { reserve(ctx, project, about).map(Some) }
}
fn reserve_until(ctx: &Ctx, project: &str, about: V, until: Instant) -> Result<(Hold, File), No> {
    // What is about to happen to it may need its files closed.
    if let Some(k) = &ctx.world.keep { k.leave(ctx, Some(project)) }
    keep::through(ctx, project, until)?;
    let (data, give_up) = (&ctx.world.data, || ctx.halted());
    let left = || until.saturating_duration_since(Instant::now());
    let share = state::share(data, left(), &give_up).map_err(refused)?;
    let hold = Hold::take(data, project, &ctx.run, about, left(), &give_up).map_err(refused)?;
    ctx.alone();
    Ok((hold, share))
}
/// The same for a project and the folder it works in. No other run may be in a part of that folder, or in one around it.
fn settle(ctx: &Ctx, place: &Place, about: V) -> Result<(Hold, File), No> {
    let until = Instant::now() + ctx.wait()?;
    loop {
        let got = reserve_until(ctx, &place.id, about.clone(), until)?;
        let Some(busy) = local::crowded(&ctx.world.data, place) else { return Ok(got) };
        // Let go while it waits, or two that wait for each other would never go on.
        drop(got);
        if ctx.halted() { return Err(refused(Refused::Stopped)) }
        if Instant::now() >= until { return Err(busy) }
        thread::sleep(Duration::from_millis(150 + u64::from(std::process::id() % 100)));
    }
}
/// The engine without a project, for a change of the settings that all of them share.
pub fn settings_app(ctx: &Ctx) -> Result<App, No> {
    let share = state::share(&ctx.world.data, ctx.wait()?, &|| ctx.halted()).map_err(refused)?;
    App::start(Box::new(Screen(ctx.feed.clone())), ctx.host(), share, true).map_err(No::failed)
}
/// Whether the settings were kept. The engine says so only when they were not, where the window would show it.
pub fn kept(ctx: &Ctx) -> Result<(), No> {
    let said = std::mem::take(&mut ctx.feed.borrow_mut().said);
    if said.is_empty() { Ok(()) } else { Err(No::failed(said.join("\n"))) }
}

impl Engine {
    /// The engine on a project that no other program uses until close().
    pub fn open(ctx: &Ctx, place: &Place, about: V) -> Result<Engine, No> {
        let (app, hold) = match ctx.world.keep.as_ref().and_then(|k| k.take(ctx, place, &about)) {
            Some(open) => open,
            None => {
                keep::by_itself(ctx, place)?;
                let (hold, share) = settle(ctx, place, about)?;
                // Only now, because the program that keeps a project open for the next commands does not end with this one.
                ctx.bind();
                (App::start(Box::new(Screen(ctx.feed.clone())), ctx.host(), share, true).map_err(No::failed)?, hold)
            }
        };
        Engine { app, bench: None, hold, place: place.clone() }.then(ctx, |e| e.ready(ctx, place)).map(|e| e.0)
    }
    /// Goes on with the engine, or lets it go as it should be if that fails.
    pub fn then<T>(mut self, ctx: &Ctx, f: impl FnOnce(&mut Engine) -> Result<T, No>) -> Result<(Engine, T), No> {
        match f(&mut self) { Ok(t) => Ok((self, t)), Err(no) => { let _ = self.close(ctx); Err(no) } }
    }
    fn ready(&mut self, ctx: &Ctx, place: &Place) -> Result<(), No> {
        // It may have been archived or moved away while this waited for it.
        let Some(now) = Place::read(&place.folder).filter(|p| !p.archived) else { return Err(No::usage(format!("Project {} is no longer there, or it was archived.", place.name)).hint("baryframe-cli project list --all lists the projects.")) };
        // From here on nothing this App does can start a VM for a project that has none.
        self.bench = Bench::new(ctx, place, self.app.teller(None))?;
        self.app.site = self.bench.as_ref().map(|b| b.site.clone() as Arc<dyn crate::site::Site>);
        if let Some(own) = place.local.as_ref().filter(|o| now.local.as_ref() != Some(o)) {
            local::keep(&place.folder, own).map_err(|e| No::failed(format!("The record of project {} could not be written. {e}", place.name)))?;
            match &now.local {
                Some(was) if was.dir != own.dir => ctx.notice(&format!("Project {} works in {} from now on.", place.name, own.dir.display())),
                Some(was) if was.mark != own.mark => ctx.notice(&format!("{} is another folder now than the one that project {} worked in. It goes on there.", own.dir.display(), place.name)),
                _ => {}
            }
        }
        Ok(())
    }
    /// One piece of work on a thread of its own, and why it was cut short if it was. With a `stop` it can be interrupted.
    pub fn work<T: Send + 'static>(&mut self, ctx: &Ctx, stop: Option<Stop>, limit: Option<Duration>, each: &mut dyn FnMut(Option<Cut>), f: impl FnOnce(&dyn Fn(&str)) -> crate::Result<T> + Send + 'static) -> (Option<Cut>, crate::Result<T>) {
        // The engine passes on only the text of an error, and not all of a long one.
        let kept: Arc<Mutex<Option<crate::Result<T>>>> = Arc::default();
        let (put, tell) = (kept.clone(), self.app.teller(None));
        ctx.feed.borrow_mut().fresh();
        self.app.client = stop;
        self.app.work(Box::new(move || { let r = f(&|t: &str| tell(Msg::Status(t.into()))); *put.lock().unwrap() = Some(r); Ok(()) }), None, false);
        let cut = self.pump_with(ctx, limit.map(|d| Instant::now() + d), each);
        let done = kept.lock().unwrap().take();
        (cut, done.unwrap_or_else(|| Err(Fail::Error(ctx.feed.borrow_mut().tally.error.take().unwrap_or("The work broke off.".into())))))
    }
    /// Lets the engine work until it is done. Whatever cuts it short does what the window's Stop button does, and the engine
    /// then still ends in its own way: what was completed is in the ledger, and the VM stays whole.
    pub fn pump(&mut self, ctx: &Ctx, until: Option<Instant>) -> Option<Cut> { self.pump_with(ctx, until, &mut |_| {}) }
    /// pump(), with `each` called every time something happened or a moment has passed, and once more at the end. It is told
    /// why the work was cut short, once it was.
    pub fn pump_with(&mut self, ctx: &Ctx, until: Option<Instant>, each: &mut dyn FnMut(Option<Cut>)) -> Option<Cut> {
        let mut cut = None;
        let mut looked = Instant::now();
        // The time that a person took to answer is not the work's.
        let mut held = Duration::ZERO;
        while self.app.busy {
            self.app.poll_wait(TICK);
            if let Some(q) = self.bench.as_ref().and_then(Bench::waiting).filter(|_| cut.is_none()) {
                // What came before the question is shown before it.
                self.app.poll_wait(Duration::ZERO);
                let asked = Instant::now();
                if let Some(b) = &self.bench { b.put(ctx, q) }
                held += asked.elapsed();
                ctx.feed.borrow_mut().held(asked.elapsed());
            }
            each(cut);
            let mut feed = ctx.feed.borrow_mut();
            feed.settle();
            feed.pulse();
            if cut.is_some() { continue }
            let asked = looked.elapsed() >= TICK && { looked = Instant::now(); self.hold.stop_asked() };
            cut = if ctx.halted() || asked { Some(Cut::Stopped) } else if until.is_some_and(|t| Instant::now() >= t + held) { Some(Cut::Timeout) }
                else if feed.out.unread() { Some(Cut::Unread) } else { None };
            drop(feed);
            if let Some(why) = cut {
                let again = if ctx.world.chats() { "Press Ctrl-C again to end the chat at once." } else { "Press Ctrl-C again to end at once." };
                if self.app.client.is_none() { ctx.say(&format!("The step that is running cannot be interrupted. This stops after it. {again}")) }
                else if why == Cut::Timeout { ctx.say("The time is up. Stopping.") } else { ctx.say(&format!("Stopping. {again}")) }
                self.app.stop();
                // Work that looks at a Stop of its own between its steps hears of it at once.
                each(cut);
            }
        }
        each(cut);
        cut
    }
    /// Puts the VM to sleep and ends the native client, then lets the project go. Returns what did not end as it should. Within serve
    /// and chat all of that goes on for the next command, and only what commands left running in a folder of this computer ends.
    pub fn close(self, ctx: &Ctx) -> Option<String> {
        let Engine { app, bench, hold, place } = self;
        let Some(keep) = ctx.world.keep.as_ref().filter(|_| !app.busy) else { return end(ctx, app, bench, hold) };
        if let Some(bench) = bench { bench.close() }
        ctx.feed.borrow_mut().fresh();
        keep.put(ctx, app, hold, place);
        None
    }
}
fn end(ctx: &Ctx, mut app: App, bench: Option<Bench>, hold: Hold) -> Option<String> {
    // The one before may have been another project's.
    { let mut feed = ctx.feed.borrow_mut(); feed.fresh(); feed.gone = false; if feed.booted || app.machine.as_ref().is_some_and(|m| m.awake()) { feed.now("Shutting the VM down") } }
    app.quit();
    let until = Instant::now() + CLOSE;
    while !ctx.feed.borrow().gone && Instant::now() < until { app.poll_wait(TICK); let mut feed = ctx.feed.borrow_mut(); feed.settle(); feed.pulse(); }
    let mut feed = ctx.feed.borrow_mut();
    let wrong = feed.tally.error.take().or_else(|| (!feed.gone).then(|| "The VM did not stop in time.".to_string()));
    feed.fresh();
    feed.out.lift();
    drop(feed);
    drop(app);
    if let Some(bench) = bench { bench.close() }
    // A native client's folder in TEMP goes with the client, which ends on a thread of its own.
    crate::run_folders_gone(Duration::from_secs(3));
    drop(hold);
    wrong
}
/// What a result says of the VM's end: whether it was as it should be, or null while the VM goes on for the next command.
pub fn clean(ctx: &Ctx, wrong: &Option<String>) -> V { if ctx.world.keep.as_ref().is_some_and(|k| k.awake()) { V::Null } else { json!(wrong.is_none()) } }
