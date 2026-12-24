//! keep: a program in the background that holds a project open, with its VM and the model's own program, for commands that follow one by
//! one. And the way in which a command goes on there: it hands over its line, passes on what is typed, and shows what comes back.
use super::{act, args, console, door::{self, Door, Line}, engine::{refused, reserve, Engine, Keep, TICK}, feed::Feed, finish, manage::{count, meant}, out::Out, pick::{self, Place}, state::{self, Refused}, vm, Answer, Ask, Ctx, Halt, How, No, World, ENDS, SCHEMA, VERSION};
use crate::{arr, s, V};
use serde_json::json;
use std::{cell::{Cell, RefCell}, collections::HashMap, fs::{self, File}, io::{self, Cursor, Read, Write}, path::Path, rc::Rc, sync::{atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::SeqCst}, mpsc::{self, Receiver, RecvTimeoutError, Sender}, Arc, Mutex, MutexGuard}, thread, time::{Duration, Instant}};

pub const HOW: &str = "From then on that program does the commands on this project, each as if it ran by itself: the same output and exit code, and its\nown folder, BARYFRAME variables and standard input. The VM starts with the first command that needs it and goes on for the next\nones, and so does the model's own program.\nIt ends when no command came for the time of --idle, by baryframe-cli stop, and when the project is archived or goes to the\ntrash. What cannot run in it takes the project over: chat, serve, timer run, and Bash as a session.\nWhile it is at work, another command on this project is refused as busy, or waits for it with --wait. The window cannot open\nas long as a project is kept. vm_clean is null while the VM goes on.\nBARYFRAME_KEEP=10m does this by itself: the first command on a project with a VM then keeps it open for the next ones.\n--foreground does it in this console, or under a program that looks after it, and tells of each command.";
/// How long an unused project stays, where nobody says otherwise.
const IDLE: Duration = Duration::from_secs(600);
/// Who lets a project go shuts its VM down first, which may take this long.
const LEAVES: Duration = Duration::from_secs(40);
/// What goes through the connection at a time.
const PIECE: usize = 1 << 16;

// ---- a command that goes on there ----
/// Standard input. What is read of it is kept as long as the command may still go on in another program, which has to hear all of it.
struct Source { from: Box<dyn Read + Send>, seen: Vec<u8>, keeps: bool, begun: bool, over: bool }
impl Source {
    fn next(&mut self, b: &mut [u8]) -> io::Result<usize> {
        // A console gives more after its end, to whoever asks again.
        if self.over { return Ok(0) }
        self.begun = true;
        let n = self.from.read(b)?;
        self.over = n == 0 && !b.is_empty();
        Ok(n)
    }
    /// All of it once more, for the program that does the command.
    fn again(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.seen.is_empty() { return self.next(b) }
        let n = self.seen.len().min(b.len());
        b[..n].copy_from_slice(&self.seen[..n]);
        self.seen.drain(..n);
        Ok(n)
    }
}
struct Tee(Arc<Mutex<Source>>);
impl Read for Tee {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let mut s = lock(&self.0);
        let n = s.next(b)?;
        if s.keeps { s.seen.extend_from_slice(&b[..n]) }
        Ok(n)
    }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

/// What a command needs to go on in the program that keeps its project open.
pub struct Hand { line: Vec<String>, input: Arc<Mutex<Source>>,
    /// The command has to do its work itself, or has begun to.
    own: Cell<bool>,
    /// It went in there, and this is the connection.
    pub open: RefCell<Option<Line>> }
impl Hand {
    /// From here on the command goes nowhere else.
    pub fn stay(&self) { self.own.set(true); let mut s = lock(&self.input); s.keeps = false; s.seen = vec![]; }
}
impl World {
    /// The same world for a command line that may go on elsewhere.
    pub fn with_hand(self, line: &[String]) -> World {
        let Some(from) = self.input.take() else { return self };
        let input = Arc::new(Mutex::new(Source { from, seen: vec![], keeps: true, begun: false, over: false }));
        World { input: RefCell::new(Some(Box::new(Tee(input.clone())))), hand: Some(Rc::new(Hand { line: line.to_vec(), input, own: Cell::new(false), open: RefCell::default() })), ..self }
    }
}
/// This very program with its folder. Another build may do a command in another way, so none is handed to one.
fn program(w: &World) -> String {
    let exe = std::env::current_exe().and_then(fs::metadata).ok();
    let changed = exe.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    format!("{} {changed} {}", exe.map_or(0, |m| m.len()), crate::resolve(&w.home).display())
}
enum Came { In, Busy, Leaves }
/// Knocks at the door of a project that is kept open.
fn knock(ctx: &Ctx, hand: &Hand, who: &V) -> Came {
    let Ok(line) = door::knock(s(&who["door"]["pipe"]), who["pid"].as_u64().unwrap_or(0) as u32) else { return Came::Leaves };
    let hello = {
        let (feed, w) = (ctx.feed.borrow(), &ctx.world);
        let ((live, side), color) = (feed.out.consoles(), feed.out.color);
        json!({"args": hand.line, "run": ctx.run, "folder": std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned()), "vars": w.vars, "json": feed.out.json, "live": [live, side], "color": [color.0, color.1],
            "wide": (feed.out.wide)(), "typed": w.typed && !lock(&hand.input).begun, "asks": w.ask.is_some(), "past": feed.out.at()})
    };
    if line.send(b'H', hello.to_string().as_bytes()).is_err() { return Came::Leaves }
    match line.next() {
        Ok(Some((b'G', _))) => { *hand.open.borrow_mut() = Some(line); Came::In }
        Ok(Some((b'B', _))) => Came::Busy,
        _ => Came::Leaves,
    }
}
/// Called before a command takes a project. If a program keeps it open, the command goes on there: this ends with an error that
/// nobody sees, because act() finds the connection and follows it. A command that has to do its work itself takes the project over
/// from a program that only keeps it, and so does one of another build.
pub fn through(ctx: &Ctx, project: &str, until: Instant) -> Result<(), No> {
    let data = &ctx.world.data;
    let (mut asked, mut leaves) = (String::new(), None);
    while let Some(who) = state::keeper(data, project) {
        if ctx.halted() { return Err(refused(Refused::Stopped)) }
        let came = match ctx.world.hand.as_ref().filter(|h| !h.own.get() && who["door"]["program"] == program(&ctx.world).as_str()) {
            Some(h) => knock(ctx, h, &who),
            None if who["idle"] == true => {
                if asked != s(&who["run"]) { asked = s(&who["run"]).into(); let _ = state::ask_stop(data, project, &asked); }
                Came::Leaves
            }
            None => Came::Busy,
        };
        match came {
            Came::In => return Err(No::new("busy", "The command goes on in another program.")),
            Came::Busy if Instant::now() >= until => return Err(refused(Refused::Project(state::told(who)))),
            Came::Busy => {}
            // Something else has it by now, or it is stuck. The lock will tell.
            Came::Leaves if leaves.get_or_insert_with(Instant::now).elapsed() >= LEAVES => return Ok(()),
            Came::Leaves => {}
        }
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}
/// The same for a command that asks its owner something before it takes the project. The question comes from the one that does it.
pub fn before_asking(ctx: &Ctx, project: &str) -> Result<(), No> {
    // It may be the one who keeps it.
    if ctx.world.keep.as_ref().is_some_and(|k| k.has(project)) { Ok(()) } else { through(ctx, project, Instant::now() + ctx.wait()?) }
}

/// Shows what comes back from a command that went on elsewhere, and passes on what is typed here, until it has ended there.
pub fn follow(hand: &Hand, line: Line, halt: &Halt, ask: Option<&Ask>, feed: &RefCell<Feed>) -> Result<Answer, No> {
    console::elsewhere();
    let (tx, rx) = mpsc::sync_channel(4);
    { let line = line.clone(); thread::spawn(move || while let Ok(Some(frame)) = line.next() { if tx.send(frame).is_err() { break } }); }
    // Standard input is read only as far as it is asked for, on a thread of its own, because nobody knows when something comes.
    let (more, wanted) = mpsc::channel::<()>();
    { let (line, input) = (line.clone(), hand.input.clone());
        thread::spawn(move || { let mut b = vec![0; PIECE]; while wanted.recv().is_ok() { let n = lock(&input).again(&mut b).unwrap_or(0); if line.send(if n > 0 { b'I' } else { b'E' }, &b[..n]).is_err() { break } } }); }
    let (mut stops, mut unread) = (0, false);
    // One for each press of Ctrl-C. Those that fell on a question go before its answer.
    let mut stop = || while stops < halt.count() { stops += 1; let _ = line.send(b'S', &[]); };
    let code = loop {
        stop();
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((side @ (b'1' | b'2'), raw)) => {
                let mut feed = feed.borrow_mut();
                feed.out.raw(side == b'2', &raw);
                if feed.out.unread() && !unread { unread = true; let _ = line.send(b'U', &[]); }
            }
            Ok((b'R', _)) => { let _ = more.send(()); }
            Ok((b'Q', raw)) => {
                let q: V = serde_json::from_slice(&raw).unwrap_or_default();
                let said = ask.map_or_else(|| Err(io::Error::other("There is no console to type in.")), |ask| ask(s(&q["prompt"]), if q["hidden"] == true { How::Hidden } else { How::Answer }));
                stop();
                let _ = line.send(b'A', match said { Ok(t) => json!({"said": t}), Err(e) => json!({"error": e.to_string()}) }.to_string().as_bytes());
            }
            Ok((b'X', raw)) => break raw.try_into().ok().map(i32::from_le_bytes),
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break None,
        }
    };
    line.close();
    let Some(code) = code else { return Err(No::failed("The program that keeps the project open ended while this command was at work.").hint("What was completed before is kept. The next command opens the project again.")) };
    // All there is to say has been said.
    feed.borrow_mut().out.handed = Some(code);
    Ok(Answer::default())
}

// ---- the program that keeps it ----
/// Who may come in: one at a time, and nobody once the project is let go.
#[derive(Default)]
struct Gate { state: AtomicU8,
    /// How many connections there are.
    inside: AtomicUsize }
const FREE: u8 = 0;
const WORK: u8 = 1;
const LEFT: u8 = 2;
impl Gate {
    fn turn(&self, to: u8) -> bool { self.state.compare_exchange(FREE, to, SeqCst, SeqCst).is_ok() }
    fn set(&self, to: u8) { self.state.store(to, SeqCst) }
    fn is(&self, what: u8) -> bool { self.state.load(SeqCst) == what }
}
/// A command that came in, and what whoever started it sends meanwhile.
struct Visit { hello: V, line: Line, halt: Halt, unread: Arc<AtomicBool>, input: Receiver<Option<Vec<u8>>>, said: Receiver<io::Result<String>> }
/// Tells one who knocks whether there is room, and hears them until they are gone.
fn meet(line: Line, gate: &Gate, all: &Halt, to: &Sender<Visit>) {
    let Ok(Some((b'H', raw))) = line.next() else { return };
    let Ok(hello) = serde_json::from_slice::<V>(&raw) else { return };
    if !gate.turn(WORK) { let _ = line.send(if gate.is(LEFT) { b'L' } else { b'B' }, &[]); return }
    let ((give, input), (answer, said), halt, unread) = (mpsc::channel(), mpsc::channel(), all.part(), Arc::<AtomicBool>::default());
    let _ = line.send(b'G', &[]);
    if to.send(Visit { hello, line: line.clone(), halt: halt.clone(), unread: unread.clone(), input, said }).is_err() { return }
    while let Ok(Some((kind, raw))) = line.next() {
        match kind {
            b'S' => { halt.ask(); }
            b'I' => { let _ = give.send(Some(raw)); }
            b'E' => { let _ = give.send(None); }
            b'A' => { let a: V = serde_json::from_slice(&raw).unwrap_or_default(); let _ = answer.send(a["said"].as_str().map(String::from).ok_or_else(|| io::Error::other(s(&a["error"]).to_string()))); }
            b'U' => unread.store(true, SeqCst),
            _ => {}
        }
    }
    // They have their answer, or were ended in the middle of it. Then the work ends as well, as it would have with them.
    unread.store(true, SeqCst);
    halt.ask();
}
/// Standard input of a command that came in.
struct Far { line: Line, from: Receiver<Option<Vec<u8>>>, piece: Cursor<Vec<u8>>, over: bool }
impl Read for Far {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.piece.read(b)?;
        if n > 0 || self.over || b.is_empty() { return Ok(n) }
        self.line.send(b'R', &[])?;
        // Whoever is gone in the middle of it has not said all, so that is no end of it.
        match self.from.recv().map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))? { Some(raw) => { self.piece = Cursor::new(raw); self.piece.read(b) } None => { self.over = true; Ok(0) } }
    }
}
/// What a command that came in writes.
struct Tube { line: Line, kind: u8, unread: Arc<AtomicBool> }
impl Write for Tube {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.unread.load(SeqCst) { return Err(io::ErrorKind::BrokenPipe.into()) }
        let mut n = b.len().min(PIECE);
        // Not in the middle of a character, because a console shows each piece by itself.
        if n < b.len() { n -= (0..3).take_while(|i| b[n - i] & 0xC0 == 0x80).count() }
        self.line.send(self.kind, &b[..n]).map(|_| n)
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
/// Does the command of one who came in, as a program of its own would. Returns its name and its exit code.
fn answer(own: &Ctx, keep: &Rc<Keep>, v: Visit) -> (&'static str, i32) {
    let Visit { hello, line, halt, unread, input, said } = v;
    let (yes, wide) = (|v: &V| v == true, hello["wide"].as_u64().unwrap_or(0) as usize);
    let to = |i: usize| (Box::new(Tube { line: line.clone(), kind: b'1' + i as u8, unread: unread.clone() }) as Box<dyn Write + Send>, yes(&hello["live"][i]));
    let mut out = Out::new(yes(&hello["json"]), false, to(0), to(1), false);
    out.color = (yes(&hello["color"][0]), yes(&hello["color"][1]));
    (out.wide, out.gone) = (Box::new(move || wide), Some(unread.clone()));
    // The engine writes through this very feed, so only what is behind it changes.
    let was = std::mem::replace(&mut own.feed.borrow_mut().out, out);
    own.feed.borrow_mut().renew(None, false);
    { let out = &mut own.feed.borrow_mut().out; if let Some(began) = out.began.checked_sub(Duration::from_secs_f64(hello["past"].as_f64().unwrap_or(0.0).clamp(0.0, 3600.0))) { out.began = began } }
    let ask = yes(&hello["asks"]).then(|| { let (line, said) = (line.clone(), Mutex::new(said)); Arc::new(move |prompt: &str, how: How| {
        line.send(b'Q', json!({"prompt": prompt, "hidden": how == How::Hidden}).to_string().as_bytes())?;
        lock(&said).recv().unwrap_or_else(|_| Err(io::ErrorKind::BrokenPipe.into()))
    }) as Ask });
    let words: Vec<String> = arr(&hello["args"]).iter().map(|w| s(w).to_string()).collect();
    let vars: HashMap<String, String> = hello["vars"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), s(v).to_string())).collect()).unwrap_or_default();
    let (run, mut name) = (s(&hello["run"]).to_string(), "");
    // Relative paths count from where it was typed. The tests have one folder for all of their commands.
    let there = if own.world.installed { std::env::set_current_dir(s(&hello["folder"])).map_err(|e| No::failed(format!("The folder {} could not be used. {e}", s(&hello["folder"])))) } else { Ok(()) };
    let ended = there.and_then(|_| act(&words, &own.feed, &run, &mut name, |_| Ok(World { vars, input: RefCell::new(Some(Box::new(Far { line: line.clone(), from: input, piece: Cursor::default(), over: false }))), typed: yes(&hello["typed"]), ask, halt, ..own.world.within(keep) })));
    let code = finish(&own.feed, &run, name, ended);
    // Nobody could remove the folder as long as this program is in it.
    if own.world.installed { let _ = std::env::set_current_dir(&own.world.data); }
    let (mut feed, began) = (own.feed.borrow_mut(), was.began);
    feed.out = was;
    feed.renew(None, own.p.has("quiet"));
    // What this program says of itself counts from its own beginning.
    feed.out.began = began;
    (name, code)
}
/// What it did, for its owner to look up: begun anew each time, without anything that a command line or an answer said.
struct Log<'a> { ctx: &'a Ctx, to: Option<File> }
impl Log<'_> { fn say(&mut self, t: &str) { if let Some(f) = &mut self.to { let _ = writeln!(f, "{} {t}", crate::now()); } self.ctx.say(t); self.ctx.event("status", json!({"text": t})) } }

/// Opens the project for the commands that will come. Its VM starts when one of them needs it.
fn hold(own: &Ctx, place: &Place) -> Result<(), No> {
    match Engine::open(own, place, json!({"command": own.command, "project": place.id, "project_name": place.name}))?.close(own) { None => Ok(()), Some(wrong) => Err(No::failed(wrong)) }
}
pub fn span(d: Duration) -> String {
    let n = d.as_secs() as usize;
    if n % 3600 == 0 { count(n / 3600, "hour", "hours") } else if n % 60 == 0 { count(n / 60, "minute", "minutes") } else { count(n, "second", "seconds") }
}
fn fields(place: &Place, pid: &V, idle: Duration, already: bool, data: &Path) -> V {
    let mut v = place.fields();
    if let (Some(v), V::Object(more)) = (v.as_object_mut(), json!({"pid": pid, "idle_seconds": idle.as_secs(), "already": already, "log": state::log(data, &place.id).display().to_string()})) { v.extend(more) }
    v
}
/// The program itself, until nothing needs it any more.
fn stay(ctx: &Ctx, mut place: Place, idle: Duration) -> Result<Answer, No> {
    ctx.alone();
    let data = &ctx.world.data;
    let door = Arc::new(Door::new().map_err(|e| No::failed(format!("Other commands could not come in. {e}")))?);
    let keep = Rc::new(Keep::new(ctx.command, Some(idle)).with_door(json!({"pipe": door.name, "program": program(&ctx.world), "bound": background::bound()})));
    let own = Ctx { world: Rc::new(ctx.world.within(&keep)), ..ctx.like(ctx.p.clone()) };
    hold(&own, &place)?;
    let mut log = Log { ctx, to: File::create(state::log(data, &place.id)).ok() };
    let (gate, (tx, rx)) = (Arc::new(Gate::default()), mpsc::channel());
    { let (door, gate, all) = (door.clone(), gate.clone(), ctx.world.halt.clone());
        thread::spawn(move || while !gate.is(LEFT) {
            let Ok(line) = door.next() else { thread::sleep(Duration::from_millis(20)); continue };
            let (gate, all, tx) = (gate.clone(), all.clone(), tx.clone());
            gate.inside.fetch_add(1, SeqCst);
            thread::spawn(move || { meet(line, &gate, &all, &tx); gate.inside.fetch_sub(1, SeqCst); });
        }); }
    ctx.event("ready", json!({"schema": SCHEMA, "version": VERSION, "run": ctx.run, "pid": std::process::id()}));
    log.say(&format!("Project {} stays open. Process {}, for {} without a command.", place.name, std::process::id(), span(idle)));
    let (why, stopped) = loop {
        match rx.recv_timeout(TICK) {
            Ok(v) => {
                let (line, run, began) = (v.line.clone(), s(&v.hello["run"]).to_string(), Instant::now());
                let (name, code) = answer(&own, &keep, v);
                log.say(&format!("{name} {run}: exit {code}, {:.2} s", began.elapsed().as_secs_f64()));
                // Some commands need its files closed and let it go. It may have another name by now, or have been put away.
                let again = if keep.has(&place.id) { keep.stay(None); Ok(()) } else {
                    match Place::read(&place.folder).filter(|p| !p.archived) { Some(now) => { place = now; hold(&own, &place) } None => Err(No::usage("The project was put away.")) }
                };
                // Whoever comes next, once this command has ended, finds room.
                gate.set(if again.is_ok() { FREE } else { LEFT });
                let _ = line.send(b'X', &code.to_le_bytes());
                if let Err(no) = again { break (no.error, false) }
            }
            Err(_) => {
                if let Some(t) = keep.tend(&own) { log.say(&t) }
                // One who came in at this very moment goes first.
                if let Some(why) = if ctx.halted() { Some(("Stopped.".to_string(), true)) } else { keep.over().map(|t| (t, false)) } { if gate.turn(LEFT) { break why } }
            }
        }
    };
    let wrong = keep.go(&own, None);
    log.say(&format!("Project {} is no longer kept open. {why}", place.name));
    if let Some(wrong) = &wrong { log.say(wrong) }
    door.close();
    // Those who have their answer still take it in.
    let until = Instant::now() + Duration::from_secs(2);
    while gate.inside.load(SeqCst) > 0 && Instant::now() < until { thread::sleep(Duration::from_millis(5)) }
    let v = fields(&place, &json!(std::process::id()), idle, false, data);
    if let Some(wrong) = wrong { return Err(No::failed(wrong).with(v)) }
    if stopped { return Err(No::new("stopped", "Stopped.").with(v)) }
    Ok(Answer::new(v, ""))
}

// ---- the command ----
pub fn keep(ctx: &Ctx) -> Result<Answer, No> {
    let idle = ctx.p.time("idle")?;
    let place = match (ctx.p.word(0), ctx.p.has("project")) {
        (Some(_), true) => return Err(No::usage("Name the project once.")),
        (Some(word), false) => meant(ctx, word)?,
        _ => pick::place(ctx)?,
    };
    if place.archived { return Err(pick::archived(&place)) }
    if place.local.is_some() { return Err(pick::no_vm(ctx, &place)) }
    let data = &ctx.world.data;
    let told = |v: V, idle: Duration| { let text = format!("Project {} {} open in the background, in process {}, until no command came for {}. baryframe-cli stop ends that.", place.name, if v["already"] == true { "was already kept" } else { "stays" }, v["pid"], span(idle)); Ok(Answer::new(v, text)) };
    if let Some(k) = &ctx.world.keep {
        // This is the program that keeps it.
        if !k.opens() { return Err(No::usage(format!("{} keeps its project open by itself.", if ctx.world.chats() { "A chat" } else { "serve" }))) }
        let idle = k.stay(idle);
        return told(fields(&place, &json!(std::process::id()), idle, true, data), idle)
    }
    vm::able(ctx)?;
    if elevated() { return Err(No::not_ready("This program runs with the rights of an administrator, and every other program of this account could use them by way of it.").hint("Start it from a console without them.")) }
    let idle = idle.unwrap_or(IDLE);
    if ctx.p.has("foreground") { return stay(ctx, place, idle) }
    let mut tries = 0;
    loop {
        // Nobody has it, or this very line goes on in the program that keeps it already.
        drop(reserve(ctx, &place.id, json!({"command": ctx.command, "project": place.id, "project_name": place.name}))?);
        if let Some(h) = &ctx.world.hand { h.own.set(false) }
        tries += 1;
        match start(ctx, &place, idle) {
            // Another one was faster.
            Err(no) if no.status == "busy" && tries < 3 => {}
            Err(no) => return Err(no),
            Ok(pid) => return told(fields(&place, &json!(pid), idle, false, data), idle),
        }
    }
}
fn elevated() -> bool { #[cfg(windows)] { super::confine::elevated() } #[cfg(not(windows))] { false } }
/// With BARYFRAME_KEEP=TIME, the first command that opens a project keeps it open for the next ones, and goes on there itself.
/// Where that cannot be, it does its work as it would without that variable.
pub fn by_itself(ctx: &Ctx, place: &Place) -> Result<(), No> {
    let w = &ctx.world;
    let Some(t) = w.var("BARYFRAME_KEEP").filter(|t| t.trim() != "0") else { return Ok(()) };
    let idle = args::time(t).ok_or_else(|| No::usage("BARYFRAME_KEEP needs a time such as 90s, 10m or 1h30m, or 0 for none."))?;
    if place.local.is_some() || w.hand.as_ref().is_none_or(|h| h.own.get()) || state::holder(&w.data, &place.id).is_some() || vm::able(ctx).is_err() || elevated() { return Ok(()) }
    match start(ctx, place, idle) {
        Ok(pid) => { let t = format!("Project {} stays open in the background, in process {pid}, until no command came for {}.", place.name, span(idle)); ctx.say(&t); ctx.event("status", json!({"text": t})) }
        // Another one was faster, and this command goes on there.
        Err(no) if no.status == "busy" => {}
        Err(no) if no.status == "stopped" => return Err(no),
        Err(no) => ctx.notice(&format!("The project is not kept open for the next command. {}", no.error)),
    }
    Ok(())
}
/// Starts the program in the background and waits until it has the project. Returns its process.
fn start(ctx: &Ctx, place: &Place, idle: Duration) -> Result<u32, No> {
    let (w, data) = (&ctx.world, &ctx.world.data);
    let words = ["keep", &place.id, "--foreground", "--idle", &format!("{}s", idle.as_secs()), "--home", &w.home.to_string_lossy(), "--data", &data.to_string_lossy()].map(String::from);
    let _ = fs::remove_file(state::log(data, &place.id));
    let child = background::start(&words, data).map_err(|e| No::failed(format!("The program in the background could not be started. {e}")))?;
    let until = Instant::now() + Duration::from_secs(30);
    let bound = loop {
        if let Some(k) = state::keeper(data, &place.id).filter(|k| k["pid"] == child.pid && k["idle"] == true) { break k["door"]["bound"] == true }
        if let Some(code) = child.ended() {
            let status = ENDS.iter().find(|e| e.1 == code && code != 0).map_or("failed", |e| e.0);
            return Err(No::new(status, format!("The program in the background ended at once with exit code {code}.")).hint(format!("This shows why:\n  baryframe-cli keep {} --foreground", place.id)))
        }
        if ctx.halted() || Instant::now() >= until {
            child.end();
            return Err(if ctx.halted() { No::new("stopped", "Stopped. The project is not kept open.") } else { No::failed("The program in the background did not open the project within 30 seconds, and was ended.") })
        }
        thread::sleep(Duration::from_millis(10));
    };
    if bound { ctx.notice("Whatever started this command ends all of its programs with itself. The project stays open only until then.") }
    Ok(child.pid)
}
/// One word of a command line, as a program of Windows reads it again.
#[cfg_attr(not(windows), allow(dead_code))]
fn quoted(w: &str) -> String {
    if !w.is_empty() && !w.contains([' ', '\t', '"']) { return w.into() }
    let (mut out, mut slashes) = (String::from("\""), 0);
    for c in w.chars() {
        // Backslashes are only special before a quote.
        if c == '"' { out += &"\\".repeat(slashes + 1) }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
        out.push(c);
    }
    out + &"\\".repeat(slashes) + "\""
}
/// A program of its own, without a console, a window or any handle of this one. Whoever waits for the end of what this program writes
/// would otherwise wait for that one too.
#[cfg(windows)]
mod background {
    use super::*;
    use crate::windows::wide;
    use std::{mem::{size_of, zeroed}, os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, ptr::null_mut};
    use winapi::{shared::minwindef::DWORD, um::{handleapi::CloseHandle, jobapi2::QueryInformationJobObject, processthreadsapi::{CreateProcessW, GetExitCodeProcess, TerminateProcess, PROCESS_INFORMATION, STARTUPINFOW}, synchapi::WaitForSingleObject,
        winbase::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, WAIT_OBJECT_0}, winnt::{JobObjectExtendedLimitInformation, HANDLE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE}}};
    pub struct Child { process: OwnedHandle, pub pid: u32 }
    impl Child {
        fn raw(&self) -> HANDLE { self.process.as_raw_handle() as _ }
        pub fn ended(&self) -> Option<i32> { unsafe { let mut code = 0; (WaitForSingleObject(self.raw(), 0) == WAIT_OBJECT_0 && GetExitCodeProcess(self.raw(), &mut code) != 0).then_some(code as i32) } }
        pub fn end(&self) { unsafe { TerminateProcess(self.raw(), 1); } }
    }
    /// Whether this program is in a group of programs that all end as soon as nobody holds the group any more. Whoever started it cannot
    /// tell: it may have been let out of that one's group, and be in another.
    pub fn bound() -> bool {
        unsafe {
            let mut limit: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            QueryInformationJobObject(null_mut(), JobObjectExtendedLimitInformation, &mut limit as *mut _ as _, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as DWORD, null_mut()) != 0
                && limit.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0
        }
    }
    pub fn start(words: &[String], dir: &Path) -> io::Result<Child> {
        let exe = std::env::current_exe()?.to_string_lossy().into_owned();
        let line = std::iter::once(&exe).chain(words).map(|w| quoted(w)).collect::<Vec<_>>().join(" ");
        let go = |more: DWORD| unsafe {
            let (mut start, mut made): (STARTUPINFOW, PROCESS_INFORMATION) = (zeroed(), zeroed());
            start.cb = size_of::<STARTUPINFOW>() as DWORD;
            if CreateProcessW(wide(&exe).as_ptr(), wide(&line).as_mut_ptr(), null_mut(), null_mut(), 0, DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | more, null_mut(), wide(&dir.to_string_lossy()).as_ptr(), &mut start, &mut made) == 0 { return Err(io::Error::last_os_error()) }
            CloseHandle(made.hThread);
            Ok(Child { process: OwnedHandle::from_raw_handle(made.hProcess as _), pid: made.dwProcessId })
        };
        // Some programs end all that was started below them when they end themselves. This one is let out of that where they allow it.
        go(CREATE_BREAKAWAY_FROM_JOB).or_else(|_| go(0))
    }
}
#[cfg(not(windows))]
mod background {
    use super::*;
    pub struct Child { pub pid: u32 }
    impl Child { pub fn ended(&self) -> Option<i32> { None } pub fn end(&self) {} }
    pub fn bound() -> bool { false }
    pub fn start(_: &[String], _: &Path) -> io::Result<Child> { Err(io::Error::other("That needs Windows. --foreground does not.")) }
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code, unused_imports))] // The VM's stand-in needs Unix, and most of these need the VM.
mod tests {
    use super::*;
    use super::super::{fixture::until, tests::{Done, Rig}};
    use crate::profile;
    use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

    /// The record of the program that keeps a project open, while it waits for a command.
    fn waits(rig: &Rig) -> Option<V> { profile::projects(&rig.data()).iter().filter_map(|p| state::keeper(&rig.data(), &p.file_name()?.to_string_lossy())).find(|k| k["idle"] == true) }
    /// A program that keeps a project open, while `work` goes on beside it. It is asked to go at the end of that, whatever happened.
    /// It runs in the thread of the test, which is the one that has the stand-in for the client of a plan.
    fn beside<T: Send>(rig: &Rig, line: &[&str], work: impl FnOnce() -> T + Send) -> (Done, T) {
        let halt = Halt::default();
        thread::scope(|all| {
            let ends = halt.clone();
            let other = all.spawn(move || {
                let done = catch_unwind(AssertUnwindSafe(|| { until("the project to be kept open", || waits(rig).is_some()); work() }));
                ends.ask();
                done
            });
            let keeper = rig.go_in(&[&["--json", "keep", "--foreground"], line].concat(), World { halt, ..rig.world("") });
            match other.join().unwrap() { Ok(t) => (keeper, t), Err(e) => { eprintln!("{}{}", keeper.out, keeper.err); resume_unwind(e) } }
        })
    }
    fn log(rig: &Rig) -> String { fs::read_to_string(state::log(&rig.data(), &rig.project().file_name().unwrap().to_string_lossy())).unwrap() }
    /// A person at a console who types one line for each question.
    fn person(rig: &Rig, says: &[&str]) -> World {
        let all = Mutex::new(says.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_iter());
        World { typed: true, ask: Some(Arc::new(move |_: &str, _: How| lock(&all).next().ok_or_else(|| io::Error::other("Nobody answers.")))), ..rig.world("") }
    }
    /// What a command says, without what differs from one run to the next: IDs, times, and where all of it lies.
    fn plain(rig: &Rig, t: &str) -> String {
        let (mut out, mut word) = (String::new(), String::new());
        // A date and a time of day are one word each, or one together.
        let clock = |w: &str| w.starts_with(|c: char| c.is_ascii_digit()) && w.bytes().all(|b| b.is_ascii_digit() || b":-TZ".contains(&b));
        for c in t.replace(&*rig.home.to_string_lossy(), "HOME").chars().chain(['\n']) {
            if c.is_ascii_alphanumeric() || c == '.' || (c == ':' || c == '-') && clock(&word) && word.bytes().rev().take_while(u8::is_ascii_digit).count() <= 4 { word.push(c); continue }
            out += if word.len() >= 12 && word.bytes().all(|b| b.is_ascii_hexdigit()) { "ID" } else if word.contains('.') && word.parse::<f64>().is_ok() { "N" }
                else if clock(&word) && word.len() >= 4 && word.contains([':', '-']) { "WHEN" } else { &word };
            word.clear();
            out.push(c);
        }
        out
    }

    #[cfg(unix)]
    #[test]
    fn a_command_does_and_says_the_same_there_as_by_itself() {
        let ((alone, _one), (rig, _two)) = (Rig::with_model(), Rig::with_model());
        for r in [&alone, &rig] { r.vm() }
        let all = |rig: &Rig| {
            let b = rig.home.join("b.txt").to_string_lossy().into_owned();
            let lines: &[&[&str]] = &[&["run", "$ echo one > a.txt; echo two >&2\n\nWritten."], &["run", "--continue", "$ cat a.txt\n\nIt says: {}"], &["run", "[fail 400 Why.]"], &["run", "--model", "none", "x"], &["session", "show"],
                &["shell", "cat a.txt; echo err >&2; exit 3"], &["shell", "echo", "a  b", "$X", "*.txt"], &["shell", "-t", "x", "true"], &["shell", "kill -9 $$"], &["shell", "sleep 2", "-t", "1s"],
                &["file", "list"], &["file", "get", "a.txt", &b, "--replace"], &["file", "get", "none"], &["evidence", "list"], &["timer", "add", "2h", "Look."], &["nonsense"]];
            let mut said = vec![];
            for json in [false, true] {
                for line in lines {
                    let done = rig.go(&[if json { &["--json"][..] } else { &[] }, line].concat());
                    // Whether a VM was started for it and shut down after it is all that may differ.
                    let out = if json {
                        let mut all: Vec<V> = done.lines().into_iter().filter(|e| e["type"] != "vm").map(|mut e| { for k in ["vm_started", "vm_clean"] { e.as_object_mut().unwrap().remove(k); } e }).collect();
                        // Each stream has a reader of its own, so which one is first with what was written to both at once is open.
                        for both in all.chunk_by_mut(|a, b| a["type"] == "output" && b["type"] == "output") { both.sort_by_key(|e| s(&e["stream"]).to_string()) }
                        all.iter().map(|e| format!("{e}\n")).collect()
                    } else { done.out.clone() };
                    let err = done.err.lines().filter(|l| !l.contains("VM")).collect::<Vec<_>>().join("\n");
                    said.push((plain(rig, &line.join(" ")), done.code, plain(rig, &out), plain(rig, &err)));
                }
            }
            said
        };
        let here = all(&alone);
        let (keeper, there) = beside(&rig, &[], || all(&rig));
        for (here, there) in here.iter().zip(&there) { assert_eq!(here, there) }
        assert!(here.iter().map(|x| x.1).filter(|c| *c == 0).count() >= 16, "{here:?}");
        // The one that reached its time limit took the VM with it, as always.
        assert_eq!((rig.boots(), rig.ends(), keeper.code, waits(&rig)), (3, 3, 130, None), "{}", keeper.out);
        assert!(alone.boots() >= 18, "{}", alone.boots());
        // What it did can be looked up, and not what was said.
        let log = log(&rig);
        assert!(log.contains(" shell ") && log.contains(": exit 1, ") && log.contains(": exit 6, ") && log.trim_end().ends_with(" Project Alpha is no longer kept open. Stopped.") && !log.contains("Written") && !log.contains("a.txt"), "{log}");
        let r = keeper.result();
        assert!(r["already"] == false && r["pid"] == std::process::id() && r["idle_seconds"] == 600 && r["project_name"] == "Alpha" && r["execution"] == "vm", "{r}");
    }
    /// The client of a plan goes on with its thread, in the program that it had for the turn before.
    #[cfg(unix)]
    #[test]
    fn the_models_own_program_goes_on_too() {
        let (rig, codex) = Rig::with_plan();
        rig.vm();
        let (_, session) = beside(&rig, &[], || {
            let r = rig.json(&["run", "$ echo one > a.txt\n\nWritten."]).result();
            assert!(r["ok"] == true && r["vm_started"] == true && r["vm_clean"].is_null(), "{r}");
            let r = rig.json(&["run", "--continue", "$ cat a.txt\n\nIt says: {}"]).result();
            assert!(s(&r["text"]).contains("one") && r["vm_started"] == false, "{r}");
            r["session"].clone()
        });
        assert_eq!((codex.sent().len(), rig.boots(), rig.ends()), (1, 1, 1));
        let calls = codex.calls(0);
        assert_eq!(calls.iter().filter(|c| c.0 == "turn/start").count(), 2, "{calls:?} {session}");
    }
    #[cfg(unix)]
    #[test]
    fn standard_input_goes_with_the_command() {
        /// Says its first line, waits for a file, and then says the second one.
        struct Slow(u8, std::path::PathBuf);
        impl Read for Slow {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0 += 1;
                let t: &[u8] = match self.0 { 1 => b"one\n", 2 => { until("the answer", || self.1.exists()); b"two\n" } _ => b"" };
                b[..t.len()].copy_from_slice(t);
                Ok(t.len())
            }
        }
        let (rig, _model) = Rig::with_model();
        rig.vm();
        beside(&rig, &[], || {
            // Read here, before anybody knew that the command goes on there: a prompt, and a script.
            assert_eq!(rig.go_with(&["--json", "run", "-"], "Whole.").result()["text"], "Whole.");
            assert_eq!(rig.go_with(&["--json", "shell"], "echo script\r\ncat").result()["stdout"], "script\n");
            // Read there, and more than goes through at a time.
            let all = "0123456789 abcd\n".repeat(200_000);
            let done = rig.go_with(&["shell", "cat"], &all);
            assert!(done.code == 0 && done.out == all, "{} {} {}", done.code, done.out.len(), done.err);
            // A command that takes only a part of it does not wait for the rest.
            assert_eq!(rig.go_with(&["shell", "head -c 4"], &all).out, "0123");
            assert_eq!(rig.go(&["--json", "shell", "cat"]).result()["stdout"], "");
            // One that answers before more is typed.
            let world = World { input: RefCell::new(Some(Box::new(Slow(0, rig.disk().join("seen"))))), ..rig.world("") };
            let r = rig.go_in(&["--json", "shell", "read a; echo \"$a\" > seen; read b; echo \"$a $b\"; cat"], world).result();
            assert_eq!(r["stdout"], "one two\n", "{r}");
        });
        assert_eq!(rig.boots(), 1);
    }
    /// Colors, variables and who can be asked are those of the place where it was typed.
    #[cfg(unix)]
    #[test]
    fn a_command_brings_what_it_has_from_its_console() {
        let ((mut alone, _one), (mut rig, _two)) = (Rig::with_model(), Rig::with_model());
        for r in [&mut alone, &mut rig] { r.vm(); r.live = true }
        let line = ["run", "# Title\n**bold** and `code` \u{e4}\u{65e5}."];
        let here = alone.go(&line);
        assert_eq!(rig.go(&["project", "create", "Beta"]).code, 0);
        beside(&rig, &["Beta"], || {
            let beta = || World { vars: HashMap::from([("BARYFRAME_PROJECT".to_string(), "Beta".to_string())]), ..rig.world("") };
            let there = rig.go_in(&line, beta());
            assert!(here.out.contains("\u{1b}[") && here.out == there.out && there.err.contains("Beta"), "{:?} {:?} {:?}", here.out, there.out, there.err);
            assert_eq!(rig.go_in(&["--json", "shell", "echo hi"], beta()).result()["project_name"], "Beta");
            // Without them it is the one that is selected, which nobody keeps open.
            let r = rig.json(&["shell", "echo hi"]).result();
            assert!(r["project_name"] == "Alpha" && r["vm_clean"] == true, "{r}");
        });
        assert_eq!((rig.boots(), rig.ends()), (2, 2));
    }
    #[cfg(unix)]
    #[test]
    fn a_question_is_asked_once_and_a_project_in_the_trash_is_kept_no_longer() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        fs::create_dir(rig.home.join("set")).unwrap();
        fs::write(rig.home.join("set").join("x.txt"), "sealed\n").unwrap();
        let (keeper, id) = beside(&rig, &[], || {
            let id = rig.project().file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(rig.go(&["shell", "echo one > a.txt"]).code, 0);
            // These close its files and let it go. It is held again for the next command.
            let r = rig.json(&["evidence", "add", "notes", rig.home.join("set").to_str().unwrap()]).result();
            assert!(r["ok"] == true, "{r}");
            let r = rig.json(&["evidence", "verify", "notes"]).result();
            assert!(r["ok"] == true && r["checked_in_vm"] == true && r["files"] == 1, "{r}");
            assert_eq!(rig.go_in(&["evidence", "remove", "notes"], person(&rig, &["other"])).code, 7);
            assert_eq!(rig.go_in(&["evidence", "remove", "notes"], person(&rig, &["notes"])).code, 0);
            assert_eq!(rig.go(&["project", "rename", "Alpha", "Gamma"]).code, 0);
            until("the project to be held again", || waits(&rig).is_some_and(|k| k["project_name"] == "Gamma"));
            assert_eq!(rig.go(&["shell", "-p", "Gamma", "cat a.txt"]).out, "one\n");
            // A program is not asked, and one who types another name has not said it.
            assert_eq!(rig.go(&["project", "trash", "Gamma"]).code, 7);
            assert_eq!(rig.go_in(&["project", "trash", "Gamma"], person(&rig, &["gamma"])).code, 7);
            assert!(waits(&rig).is_some());
            assert_eq!(rig.go_in(&["project", "trash", "Gamma"], person(&rig, &["Gamma"])).code, 0);
            id
        });
        assert!(keeper.code == 0 && keeper.out.contains("Project Gamma is no longer kept open. The project was put away.") && state::holder(&rig.data(), &id).is_none(), "{}", keeper.out);
        assert_eq!((rig.boots(), rig.ends(), profile::projects(&rig.data()).len()), (rig.ends(), rig.boots(), 0));
    }
    #[cfg(unix)]
    #[test]
    fn a_command_is_stopped_where_it_was_typed_and_the_project_stays() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        // The stand-in for the VM lets a command run to its end, so none of these is long.
        let (begun, slow) = (rig.disk().join("begun"), "touch begun; sleep 2");
        let (keeper, _) = beside(&rig, &[], || {
            let again = || { let _ = fs::remove_file(&begun); until("the project to be free", || waits(&rig).is_some()); };
            // Ctrl-C at its console.
            let halt = Halt::default();
            let presses = { let (halt, begun) = (halt.clone(), begun.clone()); thread::spawn(move || { until("the command", || begun.exists()); halt.ask(); }) };
            let r = rig.go_in(&["--json", "shell", slow], World { halt, ..rig.world("") }).result();
            presses.join().unwrap();
            assert!(r["status"] == "stopped" && r["exit"] == 130 && r["vm_clean"] == true && r["exit_code"].is_null(), "{r}");
            again();
            // Whoever started it is gone, or was ended.
            let who = waits(&rig).unwrap();
            let line = door::knock(s(&who["door"]["pipe"]), std::process::id()).unwrap();
            line.send(b'H', json!({"args": ["shell", slow], "run": "gone", "json": true}).to_string().as_bytes()).unwrap();
            assert_eq!(line.next().unwrap().unwrap().0, b'G');
            until("the command", || begun.exists());
            line.close();
            drop(line);
            again();
            // Nobody reads what it writes.
            rig.unread.store(true, SeqCst);
            assert_eq!(rig.go(&["shell", "echo hi; sleep 2"]).code, 130);
            rig.unread.store(false, SeqCst);
            again();
            assert_eq!(rig.go(&["shell", "echo hi"]).out, "hi\n");
        });
        // Each of the three took the VM down, as it does by itself.
        assert_eq!((rig.boots(), rig.ends()), (4, 4), "{}", keeper.out);
    }
    #[cfg(unix)]
    #[test]
    fn one_command_at_a_time_and_stop_ends_the_command_first() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        let begun = rig.disk().join("begun");
        let (keeper, _) = beside(&rig, &[], || thread::scope(|all| {
            let first = all.spawn(|| rig.json(&["shell", "touch begun; sleep 2; echo done"]).result());
            until("the command", || begun.exists());
            let r = rig.json(&["shell", "echo mine"]).result();
            assert!(r["exit"] == 4 && r["in_use"]["command"] == "shell" && r["in_use"].get("door").is_none(), "{r}");
            assert!(rig.go(&["status"]).out.contains("Alpha \u{b7} shell"));
            let done = rig.json(&["shell", "echo mine", "--wait", "20s"]);
            assert!(done.result()["stdout"] == "mine\n" && !done.kinds().contains(&"vm".to_string()), "{}", done.out);
            assert_eq!(first.join().unwrap()["stdout"], "done\n");
            // stop ends what is at work. The project stays with the program that keeps it.
            fs::remove_file(&begun).unwrap();
            let first = all.spawn(|| rig.json(&["shell", "touch begun; sleep 3"]).result());
            until("the command", || begun.exists());
            let r = rig.json(&["stop"]).result();
            assert!(r["was_running"] == true && r["kept"] == true && r.get("idle").is_none() && r["pid"] == std::process::id(), "{r}");
            assert_eq!(first.join().unwrap()["status"], "stopped");
            let r = rig.json(&["shell", "echo again"]).result();
            assert_eq!(r["stdout"], "again\n", "{r}");
            assert!(rig.go(&["status"]).out.contains("Alpha \u{b7} keep \u{b7} its VM is running"), "{}", rig.go(&["status"]).out);
            // And then it lets the project go.
            let done = rig.go(&["stop", "Alpha"]);
            assert_eq!((done.out.as_str(), done.code, waits(&rig)), ("Project Alpha is no longer kept open.\n", 0, None), "{}", done.err);
            assert_eq!(rig.json(&["stop"]).result()["was_running"], false);
        }));
        assert!(keeper.code == 0 && keeper.out.contains("Another command asked for that.") && rig.boots() == rig.ends(), "{}", keeper.out);
    }
    #[cfg(unix)]
    #[test]
    fn it_ends_when_nothing_came_for_long_enough() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        let (keeper, _) = beside(&rig, &["--idle", "1s"], || {
            // Asked for again, it only says how long from now on.
            let done = rig.json(&["keep", "Alpha", "--idle", "20m"]).result();
            assert!(done["already"] == true && done["idle_seconds"] == 1200 && done["pid"] == std::process::id(), "{done}");
            thread::sleep(Duration::from_millis(1500));
            assert_eq!(rig.go(&["keep"]).out, format!("Project Alpha was already kept open in the background, in process {}, until no command came for 20 minutes. baryframe-cli stop ends that.\n", std::process::id()));
            assert_eq!(rig.go(&["shell", "echo hi"]).out, "hi\n");
            assert_eq!(rig.json(&["keep", "--idle", "1s"]).result()["idle_seconds"], 1);
            until("the end", || waits(&rig).is_none());
        });
        assert!(keeper.code == 0 && keeper.out.contains("No command came for 1 second."), "{}", keeper.out);
        assert_eq!((rig.boots(), rig.ends()), (1, 1));
    }
    /// What has to do its work itself takes the project over, and so does another build of this program.
    #[cfg(unix)]
    #[test]
    fn what_cannot_go_on_there_takes_the_project_over() {
        for how in ["serve", "timer", "build"] {
            let (rig, _model) = Rig::with_model();
            rig.vm();
            let (keeper, _) = beside(&rig, &[], || {
                assert_eq!(rig.go(&["shell", "echo one > a.txt"]).code, 0);
                match how {
                    "serve" => { let done = rig.go_with(&["serve"], "[\"shell\", \"cat a.txt\"]\n"); assert!(done.code == 0 && done.out.contains("\"stdout\":\"one\\n\""), "{}", done.out) }
                    "timer" => {
                        assert_eq!(rig.go(&["timer", "add", "2h", "Now."]).code, 0);
                        let f = rig.project().join(crate::schedule::FILE);
                        let mut v: V = serde_json::from_slice(&fs::read(&f).unwrap()).unwrap();
                        v["tasks"][0]["due"] = json!(crate::unix() - 1.0);
                        fs::write(&f, v.to_string()).unwrap();
                        let r = rig.json(&["timer", "run"]).result(); assert!(r["ran"][0]["status"] == "completed", "{r}");
                    }
                    _ => {
                        let record = rig.data().join(".cli").join(format!("project-{}.run", rig.project().file_name().unwrap().to_string_lossy()));
                        let mut v: V = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
                        v["door"]["program"] = "another one".into();
                        profile::atomic(&record, &v).unwrap();
                        let r = rig.json(&["shell", "cat a.txt"]).result();
                        assert!(r["stdout"] == "one\n" && r["vm_clean"] == true, "{r}");
                    }
                }
                assert!(waits(&rig).is_none(), "{how}");
            });
            assert!(keeper.code == 0 && keeper.out.contains("Another command asked for that.") && rig.boots() == rig.ends(), "{how} {}", keeper.out);
        }
    }
    #[cfg(unix)]
    #[test]
    fn a_project_that_cannot_be_kept_is_refused() {
        let (mut rig, _model) = Rig::with_model();
        let no = |rig: &Rig, line: &[&str], code: i32, why: &str| { let r = rig.json(line).result(); assert!(r["exit"] == code && s(&r["error"]).contains(why), "{line:?}: {r}") };
        no(&rig, &["keep"], 3, "A VM cannot start here.");
        rig.vm();
        rig.yard();
        let site = rig.site("site");
        assert_eq!(rig.go(&["project", "create", "Site", "-x", "local", "-C", site.to_str().unwrap()]).code, 0);
        no(&rig, &["keep", "Site"], 2, "so it has no VM");
        no(&rig, &["keep", "Alpha", "-p", "Alpha"], 2, "Name the project once.");
        no(&rig, &["keep", "none"], 2, "none");
        no(&rig, &["keep", "--idle", "x"], 2, "--idle needs a time");
        no(&rig, &["keep", "--idle", "0"], 2, "--idle needs a time");
        // The program in the background is one of Windows.
        no(&rig, &["keep"], 1, "That needs Windows.");
        let done = rig.go_with(&["serve"], "[\"keep\"]\n[\"shell\", \"true\"]\n[\"keep\"]\n");
        let r: Vec<V> = done.lines().into_iter().filter(|e| e["type"] == "result").collect();
        assert!([&r[0], &r[2]].iter().all(|r| r["exit"] == 2 && r["error"] == "serve keeps its project open by itself."), "{}", done.out);
        assert_eq!(rig.go(&["project", "archive", "Alpha"]).code, 0);
        no(&rig, &["keep", "Alpha"], 2, "is archived");
        assert!(rig.boots() == 1 && waits(&rig).is_none());
    }
    /// The variable asks for it with every command. What cannot be kept open, or need not be, goes on as it does without.
    #[cfg(unix)]
    #[test]
    fn a_command_does_its_work_where_the_variable_cannot_keep_the_project() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        let with = |time: &str, line: &[&str]| rig.go_in(line, World { vars: HashMap::from([("BARYFRAME_KEEP".to_string(), time.to_string())]), ..rig.world("") });
        // The program in the background is one of Windows, so here it says that this could not be.
        let done = with("10m", &["shell", "echo hi"]);
        assert!(done.code == 0 && done.out == "hi\n" && done.err.contains("The project is not kept open for the next command. ") && done.err.contains("That needs Windows."), "{} {}", done.out, done.err);
        let done = with("10m", &["--json", "run", "$ echo hi\n\nDone."]);
        assert!(done.kinds().contains(&"notice".to_string()) && done.result()["vm_clean"] == true && done.result()["text"] == "Done.", "{}", done.out);
        // One that opens nothing, and one that is to leave nothing open.
        for (time, line) in [("0", &["shell", "echo hi"][..]), ("10m", &["project", "status"]), ("10m", &["session", "show"])] { let done = with(time, line); assert!(done.code == 0 && !done.err.contains("kept open"), "{line:?} {}", done.err) }
        let done = with("soon", &["shell", "echo hi"]);
        assert!(done.code == 2 && done.err.contains("BARYFRAME_KEEP needs a time"), "{}", done.err);
        // If it is kept open already, the command goes there.
        let before = rig.boots();
        beside(&rig, &[], || for _ in 0..3 { let done = with("10m", &["shell", "echo hi"]); assert!(done.out == "hi\n" && !done.err.contains("kept open"), "{}", done.err) });
        assert_eq!(rig.boots(), before + 1);
    }
    #[test]
    fn a_word_is_quoted_as_windows_reads_it() {
        for (w, want) in [("keep", "keep"), ("C:\\a\\b", "C:\\a\\b"), ("C:\\a b\\", "\"C:\\a b\\\\\""), ("C:\\a b\\c", "\"C:\\a b\\c\""), ("", "\"\""), ("a\"b", "\"a\\\"b\""), ("a\\\"b", "\"a\\\\\\\"b\""), ("a\tb", "\"a\tb\"")] { assert_eq!(quoted(w), want, "{w}") }
        for (d, want) in [(1, "1 second"), (90, "90 seconds"), (600, "10 minutes"), (3600, "1 hour"), (7200, "2 hours")] { assert_eq!(span(Duration::from_secs(d)), want) }
    }
}
