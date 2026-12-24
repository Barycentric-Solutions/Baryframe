//! chat: one turn after another with a person at the console. A turn is one of run, and whatever else can be typed is a command of
//! this program or a line of the window's console. All of it works on an engine that stays open, as within serve.
use super::{args::{self, Cmd, Parsed}, complete::Eyes, console::How, engine::{Keep, TICK}, feed::{CHARS, LINES}, finish, has_key, line, local::Leave, manage::count, out::{short, Look}, perform, pick, serve::same_folders, Answer, Ctx, No, World, COMMANDS};
use crate::{arr, s, V};
use serde_json::json;
use std::{path::PathBuf, rc::Rc, sync::mpsc::{self, RecvTimeoutError}, thread};

/// What can be typed, for the help of this command and for /help.
pub const TYPED: &str = r#"What you type goes to the model. Lines pasted together are one message, and so is what stands between two lines of """.
  !COMMAND          run a command yourself, where the model's commands run. The model is not told. ! alone opens Bash in the VM
  /new [PROJECT]    begin a new session, here or in another project. Options of chat may follow it, and /open too
  /open SESSION     go on with another session, by its name or the start of its ID
  /use MODEL        go on with another model
  /effort LEVEL     how hard it thinks: default, low, medium, high, xhigh or max
  /approve HOW      ask or confined, for commands in a folder of this computer
  /compact          replace the session's context with a summary that its model writes
  /exit             end the chat, as Ctrl-C twice does
Every other command of this program works too, on this project and this session: /session show, /file get report.pdf,
/timer add 2h "Look again.", /config set max_steps 100, /help file. So do the lines of the window's console, such as /brief and /gh.
Tab completes a command, an option, a name, a model or a path, or lists what there is.
Ctrl-C stops a turn. What it had done is kept, and the chat goes on."#;
/// What a chat has words for, for Tab, in the form of the other commands. TYPED says more of each.
pub const OWN: &[Cmd] = &[
    own("new", "[PROJECT]", BESIDE, "Begin a new session, here or in another project."),
    own("open", "[SESSION]", BESIDE, "Go on with another session."),
    own("use", "MODEL", "", "Go on with another model."),
    own("effort", "LEVEL", "", "Set how hard the model thinks."),
    own("approve", "HOW", "", "Say whether commands in a folder of this computer are asked for."),
    own("compact", "", "", "Replace the session's context with a summary of it."),
    own("cost", "", "", "Show what the session used."),
    own("model", "MODEL", "", "List the models, or go on with one."),
    own("help", "[COMMAND] [VERB]", "", "Show what can be typed here, or explain a command."),
    own("exit", "", "", "End the chat."),
];
/// The options of chat that can stand behind /new and /open.
const BESIDE: &str = "project session continue create execution workdir tools approve allow-network unconfined model effort max-steps subscription verbose wait";
const fn own(name: &'static str, args: &'static str, options: &'static str, help: &'static str) -> Cmd { Cmd { name, args, help, options, more: "", gives: "", act: chat } }
/// Options that say where the first turn runs. The next ones go on in its session.
const PLACE: [&str; 7] = ["project", "session", "continue", "create", "execution", "workdir", "tools"];
/// What commands may do in a folder of this computer. It was said for one project, and is not taken along to another.
const LEAVE: [&str; 3] = ["approve", "allow-network", "unconfined"];

struct Talk<'a> { ctx: &'a Ctx, keep: Rc<Keep>,
    /// What run is told for the next turn.
    p: Parsed,
    /// Where the chat is, as far as it is anywhere yet, and on which model.
    project: String, session: String, model: String, effort: String, turns: u64,
    /// The folder of this computer that its commands run in, if they do.
    folder: Option<PathBuf>,
    /// The ID of what is at work, as every command has one.
    run: String }
/// Something was typed that ends the chat, or it goes on.
enum Next { On, End }
fn command(name: &str) -> &'static Cmd { COMMANDS.iter().find(|c| c.name == name).expect("a command") }

impl Talk<'_> {
    /// One command as if it had been typed after the program's name, with this chat's project as the one to use.
    fn go(&self, cmd: &'static Cmd, p: Parsed) -> Result<Answer, No> {
        same_folders(&p)?;
        let w = &self.ctx.world;
        let mut vars = w.vars.clone();
        if !self.project.is_empty() { vars.insert("BARYFRAME_PROJECT".into(), self.project.clone()); }
        perform(cmd, p, &self.ctx.feed, &self.run, World { vars, typed: true, chat: true, ..w.within(&self.keep) })
    }
    /// The last word on what was typed. Nothing of it stays for what is typed next. What it says to do can be typed here as well.
    fn over(&self, cmd: &str, ended: Result<Answer, No>) {
        let here = |t: String| t.replace("baryframe-cli run starts one.", "Your next message starts one.").replace("baryframe-cli ", "/");
        let ended = ended.map_err(|no| No { error: here(no.error), hint: here(no.hint), ..no });
        finish(&self.ctx.feed, &self.run, cmd, ended);
        self.fresh();
    }
    fn fresh(&self) {
        let mut feed = self.ctx.feed.borrow_mut();
        feed.renew(None, self.ctx.p.has("quiet"));
        feed.out.json = false;
        feed.out.rest();
        self.ctx.world.halt.clear();
    }
    fn say(&self, t: &str, look: Look) { self.ctx.feed.borrow_mut().out.say(t, look) }
    fn tell(&self, t: &str, look: Look) { self.ctx.feed.borrow_mut().out.tell(t, look) }

    /// Where the next turn would run and on what. Nothing is sent.
    fn seen(&self, p: &Parsed) -> Result<V, No> {
        let mut p = p.clone().with("dry-run", "");
        p.words = vec!["Hello".into()];
        Ok(self.go(command("run"), p)?.data)
    }
    /// Goes on with these options, if a turn could run with them, and says what they mean.
    fn change(&mut self, p: Parsed) -> Result<(), No> {
        let v = self.seen(&p)?;
        let text = |k: &str| s(&v[k]).to_string();
        let leave = v["workdir"].as_str().map(|dir| Ok::<_, No>(format!("\nCommands run in {dir}, {}", Leave::of(&self.ctx.like(p.clone()))?.told()))).transpose()?.unwrap_or_default();
        (self.p, self.project, self.session, self.model, self.effort) = (p, text("project"), text("session"), format!("{}/{}", text("provider"), text("model")), text("effort"));
        self.folder = v["workdir"].as_str().map(PathBuf::from);
        // Another program may begin a newer session meanwhile. The one that was found is meant.
        if self.p.has("continue") { self.p = self.p.clone().without(&["continue", "create"]).with("session", &self.session) }
        let effort = if self.effort == "default" { String::new() } else { format!(" · effort {}", self.effort) };
        self.say(&format!("{} · {} · {} · {}{effort}{leave}", text("project_name"), if self.session.is_empty() { "new session".into() } else { format!("session {}", self.session) }, text("label"), text("billing")), Look::Bold);
        Ok(())
    }
    /// /use: another model for the same session. It keeps the effort in use, if it has it.
    fn take(&mut self, model: &str) -> Result<(), No> {
        let p = self.p.clone().with("model", model);
        let p = if p.has("effort") && self.seen(&p).is_err() { p.without(&["effort"]) } else { p };
        self.change(p)
    }
    /// What stands behind /new and /open: one name, and options as at the start of a chat.
    fn said(verb: &str, words: &[String]) -> Result<(Option<String>, Parsed), No> {
        let line: Vec<String> = std::iter::once("chat".to_string()).chain(words.iter().cloned()).collect();
        let p = args::parse(&line).map_err(|no| if no.error.starts_with("chat takes ") { No::usage(format!("/{verb} takes one name.")).hint("Put a name with spaces in it between quotes.") } else { no })?.1;
        if let Some(x) = ["json", "quiet", "idle", "home", "data", "help", "version"].iter().find(|x| p.has(x)) { return Err(No::usage(format!("--{x} has no place behind /{verb}.")).hint("/help says what it means.")) }
        Ok((p.word(0).map(String::from), p))
    }
    /// /new: a session that goes on with the model in use.
    fn begin(&mut self, words: &[String]) -> Result<(), No> {
        let (project, mut said) = Self::said("new", words)?;
        if let Some(p) = &project { if said.has("project") { return Err(No::usage("Name the project once.")) } said = said.with("project", p) }
        // Where nothing was asked yet, the project may still have to be made.
        if self.project.is_empty() && !PLACE.iter().any(|x| said.has(x)) { let p = self.p.clone().and(&said); return self.change(p) }
        let mut on = self.p.clone().without(&PLACE).without(&["effort"]).with("model", &self.model);
        if self.effort != "default" && !said.has("model") { on = on.with("effort", &self.effort) }
        self.turn_to(on, &said)
    }
    /// /open: a session that was there, with its own model.
    fn open(&mut self, words: &[String]) -> Result<(), No> {
        let (name, said) = Self::said("open", words)?;
        let mut on = self.p.clone().without(&PLACE).without(&["model", "effort"]);
        match name {
            Some(_) if said.has("session") || said.has("continue") => return Err(No::usage("Name the session once.")),
            Some(name) => {
                // One of this project goes before one with the same name in another.
                let here = Some(&self.project).filter(|p| !p.is_empty() && !said.has("project")).and_then(|p| pick::session(&self.ctx.like(Parsed::default().with("project", p)), Some(&name)).ok()?.1);
                on = on.with("session", &here.map_or(name, |chat| pick::stem(&chat)));
            }
            None if said.has("session") || said.has("continue") => {}
            None => return Err(No::usage("/open needs the name of a session, or the start of its ID.").hint("/open alone lists them.")),
        }
        self.turn_to(on, &said)?;
        self.recall();
        Ok(())
    }
    /// The same in another session or project, with what was said for it. What commands may do in a folder is said again for another one.
    fn turn_to(&mut self, on: Parsed, said: &Parsed) -> Result<(), No> {
        let bare = on.clone().without(&LEAVE).and(said);
        let same = self.seen(&bare)?["project"] == self.project.as_str();
        self.change(if same { on.and(said) } else { bare })
    }
    /// The last turn of a session, for a person who goes on with it.
    fn recall(&self) {
        if self.session.is_empty() { return }
        let Ok(a) = self.go(command("session show"), Parsed::of(vec![self.session.clone()]).with("last", "1")) else { return };
        let (v, last) = (&a.data, &a.data["turns"][0]);
        if last.is_null() { return }
        let brief = |t: &str, lines: usize| { let (text, more) = short(t, lines, CHARS); if more > 0 { format!("{text}\n[{more} more lines. /session show has all of it.]") } else { text } };
        let reply = arr(&last["steps"]).iter().rev().map(|x| s(&x["text"]).trim()).find(|t| !t.is_empty()).unwrap_or_default();
        self.say(&format!("It has {}. The last one:", count(v["turns_in_all"].as_u64().unwrap_or(0) as usize, "turn", "turns")), Look::Dim);
        self.say(&format!("> {}", brief(s(&last["prompt"]).trim(), 3)), Look::Dim);
        self.say(&brief(reply, LINES), Look::Reply);
    }
    /// Where Tab finds what a line may go on with.
    fn eyes(&self) -> Eyes {
        let some = |t: &str| Some(t.to_string()).filter(|t| !t.is_empty());
        Eyes { data: self.ctx.world.data.clone(), project: some(&self.project), model: some(&self.model), chat: true, folder: self.folder.clone() }
    }
    /// The next line from the console. The engine is looked after while someone types, and writes nothing into what is typed.
    fn line(&self, prompt: &'static str, eyes: Option<Eyes>) -> Result<String, No> {
        let Some(ask) = self.ctx.world.ask.clone() else { return Err(No::failed("There is no console to type in.")) };
        let halt = &self.ctx.world.halt;
        let (tx, rx) = mpsc::channel();
        halt.rest(true);
        thread::spawn(move || { let _ = tx.send(ask(prompt, How::Talk(eyes))); });
        let mut news = vec![];
        let said = loop {
            match rx.recv_timeout(TICK) {
                Ok(said) => break said.map_err(|e| No::failed(format!("The console could not be read. {e}"))),
                Err(RecvTimeoutError::Disconnected) => break Err(No::failed("The console could not be read.")),
                // The console is closing, and nothing will be typed in it any more.
                Err(RecvTimeoutError::Timeout) if halt.count() > 1 => break Ok(String::new()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let quiet = std::mem::replace(&mut self.ctx.feed.borrow_mut().out.quiet, true);
            news.extend(self.keep.idle(self.ctx));
            self.ctx.feed.borrow_mut().out.quiet = quiet;
        };
        halt.rest(false);
        for t in news { self.tell(&t, Look::Bad) }
        said
    }
    /// What is typed next: a line, several that were pasted together, or all that stands between two lines of three quotes.
    fn text(&self) -> Result<String, No> {
        const BLOCK: &str = "\"\"\"";
        let first = self.line("> ", Some(self.eyes()))?;
        if first.trim() != BLOCK { return Ok(first) }
        let mut all = vec![];
        loop {
            // Here a tab is one of the text.
            let l = self.line("  ", None)?;
            if self.ctx.halted() || l.starts_with('\x1a') { return Ok(String::new()) }
            if l.trim() == BLOCK { return Ok(all.join("\n")) }
            all.push(l);
        }
    }
    fn turn(&mut self, text: &str) {
        let mut p = self.p.clone();
        p.words = vec![text.into()];
        let ended = self.go(command("run"), p);
        let v = match &ended { Ok(a) => &a.data, Err(no) => &no.data };
        if let Some(id) = v["session"].as_str().map(String::from) {
            self.turns += 1;
            (self.project, self.p) = (s(&v["project"]).into(), self.p.clone().without(&PLACE).with("session", &id));
            self.session = id;
        }
        self.over("run", ended);
    }
    /// What begins with a slash. The words of this chat itself come first.
    fn slash(&mut self, rest: &str) -> Next {
        let words = split(rest);
        let w: Vec<&str> = words.iter().map(String::as_str).collect();
        let verb = |v: &str| COMMANDS.iter().any(|c| c.name.split_once(' ') == Some(("model", v)));
        let of = |a: &str, b: &str| vec![a.to_string(), b.to_string()];
        let r = match w[..] {
            [] | ["help" | "?"] => { self.tell(TYPED, Look::Help); Ok(()) }
            ["exit" | "quit"] => return Next::End,
            ["new" | "clear", ..] => self.begin(&words[1..]),
            ["open" | "resume"] => { self.any("session list", of("session", "list")); return Next::On }
            ["open" | "resume", ..] => self.open(&words[1..]),
            ["use", model] => self.take(model),
            ["model", model] if !verb(model) => self.take(model),
            ["effort", level] => self.change(self.p.clone().with("effort", level)),
            ["approve", how] => self.change(self.p.clone().with("approve", how)),
            ["use" | "effort" | "approve", ..] => Err(No::usage(format!("/{} needs one word after it.", w[0])).hint("/help says what it means.")),
            ["compact"] => { self.any("session compact", of("session", "compact")); return Next::On }
            ["cost" | "usage"] => { self.any("session status", of("session", "status")); return Next::On }
            _ => { self.any(rest.trim(), words.clone()); return Next::On }
        };
        self.over("chat", r.map(|_| Answer::default()));
        Next::On
    }
    fn any(&self, text: &str, words: Vec<String>) {
        let mut name = "";
        let ended = self.other(text, words, &mut name);
        self.over(name, ended);
    }
    /// A command of this program, or else a line of the window's console, `text` as it was typed.
    fn other(&self, text: &str, mut words: Vec<String>, name: &mut &'static str) -> Result<Answer, No> {
        let first = words[0].clone();
        if ["run", "chat"].contains(&first.as_str()) { return Err(No::usage(format!("What you type goes to the model as it is, without /{first}."))) }
        if first == "serve" { return Err(No::usage("serve is for programs, and there is none within a chat.")) }
        // A message may be about anything. The settings and a session's brief are no place for a key.
        if has_key(text) && !["shell", "timer"].contains(&first.as_str()) { return Err(No::usage("There is a key in this line. Nothing was done.").hint("/provider set PROVIDER asks for a key and does not show it.")) }
        if !COMMANDS.iter().any(|c| c.name.split(' ').next() == Some(first.as_str())) {
            let Some(session) = line::known(&first) else {
                let why = args::find(&words, COMMANDS).err().map_or_else(|| "There is no such command.".into(), |no| no.error);
                return Err(No::usage(why).hint("/help lists what there is. A message that begins with a slash goes after a space."))
            };
            let mut p = Parsed::of(vec![text.into()]);
            if session && !self.session.is_empty() { p = p.with("session", &self.session) }
            *name = "command";
            return self.go(command("command"), p)
        }
        // The session of this chat is the one that is meant if none is named.
        if words.len() == 3 && words[..2] == ["session", "rename"] && !self.session.is_empty() { words.insert(2, self.session.clone()) }
        if let (Ok((Some(cmd), p)), false) = (args::parse(&words), self.session.is_empty()) {
            if ["session show", "session status", "session compact"].contains(&cmd.name) && p.words.is_empty() { words.push(self.session.clone()) }
            if cmd.name == "timer add" && !p.has("session") && !p.has("continue") { words.splice(0..0, ["--session".to_string(), self.session.clone()]); }
        }
        self.ctx.feed.borrow_mut().out.json = args::wants_json(&words);
        match args::parse(&words)? {
            (Some(cmd), p) => { *name = cmd.name; self.go(cmd, p) }
            // Only help was asked for.
            (None, p) => { *name = "help"; self.go(command("help"), Parsed::of(p.words)) }
        }
    }
    fn heard(&mut self, text: &str) -> Next {
        self.run = crate::token_hex(6);
        if let Some(script) = text.strip_prefix('!') {
            let r = self.go(command("shell"), Parsed::of(Some(script.trim()).filter(|t| !t.is_empty()).map(String::from).into_iter().collect()));
            self.over("shell", r);
        } else if let Some(rest) = text.strip_prefix('/') { return self.slash(rest) }
        else if !text.trim().is_empty() { self.turn(text.trim()) }
        Next::On
    }
}
/// The words of a line. Quotes around a word, or around what follows "=", keep the spaces in it. A backslash is only that, as in the
/// names of files on Windows, and so is an apostrophe within a word.
fn split(line: &str) -> Vec<String> { pieces(line).0 }
/// Where the last word begins, if the line ends within it, and the quote that is still open there.
type Within = Option<(usize, Option<(usize, char)>)>;
pub fn pieces(line: &str) -> (Vec<String>, Within) {
    let (mut all, mut word, mut quote): (Vec<String>, Option<(usize, String)>, Option<(usize, char)>) = (vec![], None, None);
    let mut it = line.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let last = it.peek().is_none_or(|(_, n)| n.is_whitespace());
        match quote {
            Some((_, q)) if c == q && last => quote = None,
            None if c.is_whitespace() => all.extend(word.take().map(|w| w.1)),
            None if matches!(c, '"' | '\'') && word.as_ref().is_none_or(|w| w.1.ends_with('=')) => { quote = Some((i, c)); word.get_or_insert((i, String::new())); }
            _ => word.get_or_insert((i, String::new())).1.push(c),
        }
    }
    let within = word.as_ref().map(|w| (w.0, quote));
    all.extend(word.map(|w| w.1));
    (all, within)
}

pub fn chat(ctx: &Ctx) -> Result<Answer, No> {
    if ctx.world.keep.is_some() { return Err(No::usage("There is no chat within serve or within another chat.")) }
    if ctx.world.ask.is_none() || ctx.p.has("json") { return Err(No::usage("A chat needs a person at a console.").hint("baryframe-cli serve does the same for a program, and baryframe-cli run takes a single prompt.")) }
    ctx.alone();
    let keep = Rc::new(Keep::new(ctx.command, ctx.p.time("idle")?));
    let mut t = Talk { ctx, keep, p: Parsed::default(), project: String::new(), session: String::new(), model: String::new(), effort: String::new(), turns: 0, folder: None, run: ctx.run.clone() };
    let mut p = ctx.p.clone().only(command("run").options);
    p.words.clear();
    if let Some(w) = ctx.p.get("wait") { p = p.with("wait", w) }
    // Where a turn could not run is told before anything is typed.
    t.change(p)?;
    t.recall();
    t.say("/help says what else can be typed. Ctrl-C stops a turn, and /exit ends the chat.", Look::Dim);
    let (mut next, mut pressed) = (ctx.p.word(0).map(String::from), false);
    let ended = loop {
        let text = match next.take() { Some(first) => Ok(first), None => t.text() };
        // Once at the prompt may have been meant for a turn that had just ended. Twice ends the chat.
        let times = ctx.world.halt.count();
        if times > 0 {
            t.fresh();
            if times > 1 || std::mem::replace(&mut pressed, true) { break Ok(()) }
            t.tell("Ctrl-C again, or /exit, ends the chat.", Look::Dim);
            continue;
        }
        pressed = false;
        let text = match text { Ok(text) => text, Err(no) => break Err(no) };
        if text.starts_with('\x1a') { break Ok(()) }
        if let Next::End = t.heard(&text) { break Ok(()) }
        if ctx.feed.borrow().out.unread() { break Ok(()) }
    };
    t.keep.leave(ctx, None);
    let v = json!({"session": if t.session.is_empty() { V::Null } else { json!(t.session) }, "turns": t.turns});
    if t.turns > 0 { ctx.say(&format!("Go on with baryframe-cli chat --session {}", t.session)) }
    ended.map(|_| Answer::new(v.clone(), "")).map_err(|no| no.with(v))
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code, unused_imports))] // The VM's stand-in needs Unix.
mod tests {
    use super::*;
    use super::super::{fixture::{count as times, metered, until}, state, tests::{Done, Rig}, Ask};
    use crate::{profile, provider};
    use std::{io, sync::{Arc, Mutex}, time::{Duration, Instant}};

    /// A chat with somebody who sees each prompt and types what comes back.
    fn with(rig: &Rig, line: &[&str], person: impl Fn(&str) -> io::Result<String> + Send + Sync + 'static) -> Done {
        let ask: Ask = Arc::new(move |prompt, _| person(prompt));
        rig.go_in(&[&["chat"], line].concat(), World { ask: Some(ask), ..rig.world("") })
    }
    /// A chat in which this is typed, one text at each prompt or question. Each "^C" in one is a press of Ctrl-C there.
    fn talk(rig: &Rig, line: &[&str], typed: &[&str]) -> Done {
        let (all, halt) = (Mutex::new(typed.iter().map(|t| t.to_string()).collect::<Vec<_>>().into_iter()), rig.halt.clone());
        with(rig, line, move |_| {
            let t = all.lock().unwrap().next().ok_or_else(|| io::Error::other("Nobody answers."))?;
            let n = t.matches("^C").count();
            for _ in 0..n { halt.ask(); }
            Ok(if n > 0 { String::new() } else { t })
        })
    }
    /// What the model was asked last with each request.
    fn last(m: &V) -> String { arr(&m["messages"]).iter().rev().find(|m| m["role"] == "user").map(|m| crate::words(&m["content"])).unwrap_or_default() }
    fn heads(d: &Done) -> Vec<String> { d.err.lines().filter(|l| l.contains(" · metered")).map(String::from).collect() }
    fn id(rig: &Rig) -> String { pick::stem(&rig.project()) }

    #[cfg(unix)]
    #[test]
    fn messages_follow_each_other_in_one_session_and_one_vm() {
        let (rig, model) = Rig::with_model();
        rig.vm();
        let done = talk(&rig, &["Hello."], &["$ echo one > a.txt\n\nWritten.", "", "  ", "$ cat a.txt\n\nIt says: {}", "!cat a.txt; echo two >> a.txt", "!exit 3", "!", " /etc is a folder.", "$ cat a.txt\n\nNow: {}", "/exit"]);
        assert_eq!(done.out.lines().collect::<Vec<_>>(), ["Hello.", "Written.", "It says: Exit 0", "one", "one", "/etc is a folder.", "Now: Exit 0", "one", "two"], "{}", done.err);
        let chats = profile::chats(&rig.project());
        assert_eq!((done.code, rig.boots(), rig.ends(), chats.len(), model.asked().len()), (0, 1, 1, 1, 8), "{}", done.err);
        // Where it is and on what is said once. Each turn has its numbers.
        assert!(done.err.starts_with(&format!("Alpha · new session · {} · metered\n/help says", metered())) && heads(&done).len() == 1 && done.err.matches(" from cache, ").count() == 5, "{}", done.err);
        assert!(done.err.contains("The command ended with exit code 3.") && done.err.contains("There is no command.") && !done.err.contains("Continue with --session"), "{}", done.err);
        assert!(done.err.ends_with(&format!("Go on with baryframe-cli chat --session {}\n", pick::stem(&chats[0]))), "{}", done.err);
        // The model is not told what its owner did beside it.
        assert!(!model.asked().pop().unwrap().to_string().contains("echo two") && state::holder(&rig.data(), &id(&rig)).is_none());
    }
    #[test]
    fn a_native_client_answers_one_message_after_another() {
        let (rig, codex) = Rig::with_plan();
        let done = talk(&rig, &[], &["One.", "Two.", "/new", "Three.", "/exit"]);
        assert_eq!((done.code, done.out.as_str()), (0, "One.\nTwo.\nThree.\n"), "{}", done.err);
        assert_eq!(codex.calls(0).iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["thread/start", "turn/start", "turn/start"]);
        assert_eq!((codex.sent().len(), profile::chats(&rig.project()).len()), (2, 2));
    }
    #[test]
    fn a_chat_moves_between_sessions_models_and_projects() {
        let (rig, model) = Rig::with_model();
        assert_eq!(rig.go(&["project", "create", "Beta"]).code, 0);
        let (first, other) = (provider::MODELS[0].1, provider::MODELS[1].1);
        let named = format!("anthropic/{other}");
        let a = rig.json(&["run", "-p", "Alpha", "Before."]).result()["session"].as_str().unwrap().to_string();
        let b = rig.json(&["run", "-p", "Beta", "-m", &named, "Elsewhere."]).result()["session"].as_str().unwrap().to_string();
        for one in [&a, &b] { assert_eq!(rig.go(&["session", "rename", one, "main"]).code, 0) }
        let done = talk(&rig, &["-p", "Alpha", "--continue"], &["One.", "/effort high", "/new", "Two.", &format!("/use {named}"), "Three.", "/open main", "Four.", "/new Beta", "Five.", "/open MAIN", "Six.", "/open --continue -p Alpha", "/new --model anthropic/sonnet --effort low", "/exit"]);
        assert_eq!((done.code, done.out.as_str()), (0, "One.\nTwo.\nThree.\nFour.\nFive.\nSix.\n"), "{}", done.err);
        assert_eq!(model.asked()[2..].iter().map(|m| (last(m), s(&m["model"]).to_string())).collect::<Vec<_>>(), [("One.", first), ("Two.", first), ("Three.", other), ("Four.", first), ("Five.", first), ("Six.", other)].map(|(t, m)| (t.to_string(), m.to_string())));
        // A new session goes on with the model and the effort in use. One that was there has its own.
        let c = heads(&done).iter().find_map(|h| h.split("session ").nth(1).filter(|_| h.contains("Haiku")).map(|r| r.split(' ').next().unwrap_or("").to_string())).unwrap();
        let (x, y) = (metered(), provider::label_for("Anthropic", other));
        assert_eq!(heads(&done), [format!("Alpha · session {a} · {x} · metered"), format!("Alpha · session {a} · {x} · metered · effort high"), format!("Alpha · new session · {x} · metered · effort high"), format!("Alpha · session {c} · {y} · metered · effort high"),
            format!("Alpha · session {a} · {x} · metered"), format!("Beta · new session · {x} · metered"), format!("Beta · session {b} · {y} · metered"), format!("Alpha · session {a} · {x} · metered"), format!("Alpha · new session · {x} · metered · effort low")], "{}", done.err);
        // Whoever goes on with a session sees where it was.
        for part in ["It has 1 turn. The last one:\n> Before.\nBefore.\n", "It has 2 turns. The last one:\n> One.\nOne.\n", "It has 1 turn. The last one:\n> Elsewhere.\nElsewhere.\n", "It has 3 turns. The last one:\n> Four.\nFour.\n"] { assert!(done.err.contains(part), "{part}: {}", done.err) }
        let four = model.asked()[5].to_string();
        assert!(four.contains("Before.") && four.contains("One.") && !four.contains("Two."), "{four}");
    }
    #[test]
    fn a_mistake_is_said_and_the_chat_goes_on() {
        let (rig, model) = Rig::with_model();
        let wrong = [("/use nonsense", "There is no model nonsense."), ("/effort", "/effort needs one word after it."), ("/effort silly", "has no effort silly. It has default, low, medium, high"), ("/approve confined", "--approve is about commands that run on this computer, and here they run in a VM."),
            ("/new Nowhere", "There is no project Nowhere."), ("/new a b", "/new takes one name."), ("/new --json", "--json has no place behind /new."), ("/new --nonsense", "There is no option --nonsense."), ("/new Alpha -p Alpha", "Name the project once."), ("/new --file x", "chat does not take --file."),
            ("/open nobody", "There is no session nobody."), ("/open --effort high", "/open needs the name of a session, or the start of its ID."), ("/open x --continue", "Name the session once."), ("/nonsense", "There is no command nonsense."), ("/run x", "What you type goes to the model as it is, without /run."),
            ("/chat", "What you type goes to the model as it is, without /chat."), ("/serve", "serve is for programs, and there is none within a chat."), ("/status --home x", "--home and --data have no place here."), ("/project nonsense", "project has no command nonsense."), ("/session show", "Project Alpha has no session yet.\nYour next message starts one."),
            ("/timer add 2h -", "Nothing can be read from standard input here"), ("/timer add 2h", "There is no prompt.")];
        let done = talk(&rig, &[], &wrong.iter().map(|w| w.0).chain(["Still here.", "/exit"]).collect::<Vec<_>>());
        for (typed, why) in wrong { assert!(done.err.contains(why), "{typed}: {}", done.err) }
        assert_eq!((done.code, done.out.as_str(), model.asked().len(), heads(&done).len()), (0, "Still here.\n", 1, 1), "{}", done.err);
        assert!(done.err.contains("/help lists what there is. A message that begins with a slash goes after a space."), "{}", done.err);
        // What it says to do can be typed in the chat.
        assert_eq!(done.err.matches("baryframe-cli").count(), 1, "{}", done.err);
        assert!(done.err.contains("/session list lists a project's sessions."), "{}", done.err);
    }
    #[test]
    fn the_other_commands_work_on_the_session_of_the_chat() {
        let (rig, _model) = Rig::with_model();
        rig.json(&["run", "Another session."]);
        let done = talk(&rig, &[], &["Hello there.", "/session show", "/cost", "/brief Keep it short.", "/timer add 2h \"Look again.\"", "/session rename chief", "/name", "/help run", "/", "/project list --json", "/project", "/new", "/open chief", "Bye.", "/exit"]);
        assert_eq!(done.code, 0, "{}", done.err);
        for part in ["## You\n\nHello there.\n", "is called chief now.", "Usage: baryframe-cli run [PROMPT] [-] [OPTIONS]", "\"command\":\"project list\"", "\nBye.\n"] { assert!(done.out.contains(part), "{part}: {} / {}", done.out, done.err) }
        assert!(!done.out.contains("Another session.") && done.err.contains("!COMMAND  ") && done.err.contains("It has 1 turn. The last one:\n> Hello there.\n"), "{} / {}", done.out, done.err);
        // Only the line that asked for it was answered in JSON.
        assert_eq!(done.out.lines().filter(|l| l.starts_with('{')).count(), 1, "{}", done.out);
        let chat = profile::chats(&rig.project()).into_iter().map(|p| pick::stem(&p)).find(|id| rig.ledger(id).iter().any(|e| e.to_string().contains("Hello there."))).unwrap();
        assert!(rig.ledger(&chat).iter().any(|e| e["value"]["slot"] == "brief" && e["value"]["text"] == "Keep it short."), "{:?}", rig.ledger(&chat));
        let timer = rig.json(&["timer", "list"]).result()["timers"][0].clone();
        assert!(timer["session"] == chat.as_str() && timer["prompt"] == "Look again.", "{timer}");
    }
    #[test]
    fn a_text_of_several_lines_is_one_message() {
        let (rig, model) = Rig::with_model();
        let done = talk(&rig, &[], &["\"\"\"", "First line.", "", "/exit", "!ls", " \"\"\" ", "One.\nTwo.\n/new", "\"\"\"", "given up", "^C", "\"\"\"", "given up", "\u{1a}", "Three.", "/exit"]);
        assert_eq!(done.code, 0, "{}", done.err);
        assert_eq!(model.asked().iter().map(last).collect::<Vec<_>>(), ["First line.\n\n/exit\n!ls", "One.\nTwo.\n/new", "Three."]);
        assert!(done.err.contains("Ctrl-C again, or /exit, ends the chat."), "{}", done.err);
    }
    #[test]
    fn a_key_stays_out_of_what_is_saved() {
        let (rig, model) = Rig::with_model();
        let key = "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz";
        let done = talk(&rig, &[], &[&format!("/config set instructions {key}"), &format!("/brief {key}"), &format!("/use {key}"), &format!("/new {key}"), &format!("What is {key}"), "/exit"]);
        assert_eq!((done.code, done.err.matches("There is a key in this line. Nothing was done.").count(), done.err.matches("(a key)").count(), done.err.contains(key), model.asked().len()), (0, 2, 2, false, 1), "{}", done.err);
        assert!(!rig.settings().to_string().contains(key) && done.out.contains(key));
    }
    #[test]
    fn ctrl_c_stops_a_turn_and_twice_at_the_prompt_ends_the_chat() {
        let (rig, model) = Rig::with_model();
        let (seen, halt) = (model.watch(1), rig.halt.clone());
        let t = thread::spawn(move || { seen(); halt.ask(); });
        let done = talk(&rig, &[], &["Begun.\n[hang]", "Whole.", "^C", "After it.", "^C", "^C", "never"]);
        t.join().unwrap();
        assert_eq!((done.code, done.out.as_str(), model.asked().len()), (0, "Whole.\nAfter it.\n", 3), "{}", done.err);
        assert!(done.err.contains("Stopping. Press Ctrl-C again to end the chat at once.") && done.err.contains("Stopped.\n\"continue\" goes on.") && done.err.matches("Ctrl-C again, or /exit, ends the chat.").count() == 2, "{}", done.err);
        // Two at once, or Ctrl-Z, end it as well.
        for end in ["^C^C", "\u{1a}", "\u{1a}\r"] { let done = talk(&rig, &[], &["Hello.", end, "never"]); assert!(done.code == 0 && done.out == "Hello.\n" && done.err.contains("Go on with"), "{end:?} {}", done.err) }
        // While the console closes nobody types any more.
        let (halt, began) = (rig.halt.clone(), Instant::now());
        let done = with(&rig, &[], move |_| { halt.ask(); halt.ask(); thread::sleep(Duration::from_secs(20)); Ok("never".into()) });
        assert!(done.code == 0 && began.elapsed() < Duration::from_secs(10), "{}", done.err);
        rig.halt.clear();
        // A console that cannot be read is no reason to go on for ever.
        let done = talk(&rig, &[], &["Hello."]);
        assert!(done.code == 1 && done.out == "Hello.\n" && done.err.contains("The console could not be read. Nobody answers."), "{}", done.err);
        assert_eq!(model.asked().len(), 7);
    }
    #[test]
    fn a_chat_needs_a_person_and_a_model() {
        let (rig, model) = Rig::with_model();
        let done = rig.go(&["chat", "Hello."]);
        assert!(done.code == 2 && done.err.contains("A chat needs a person at a console.") && done.err.contains("baryframe-cli serve"), "{}", done.err);
        assert_eq!(with(&rig, &["--json"], |_| Ok("never".into())).result()["exit"], 2);
        let done = rig.go_with(&["serve"], "[\"chat\"]\n");
        assert!(done.lines()[1]["error"] == "There is no chat within serve or within another chat.", "{}", done.out);
        for (line, code, why) in [(&["-p", "Nowhere"][..], 2, "There is no project Nowhere."), (&["-c"], 2, "Project Alpha has no session to continue."), (&["-m", "nonsense"], 2, "There is no model nonsense."), (&["--subscription"], 3, "is billed per use"), (&["--approve", "confined"], 2, "here they run in a VM"), (&["--idle", "x"], 2, "--idle needs a time")] {
            let done = talk(&rig, line, &["never"]);
            assert!(done.code == code && done.err.contains(why) && done.out.is_empty(), "{line:?}: {} {}", done.code, done.err);
        }
        assert!(model.asked().is_empty() && profile::chats(&rig.project()).is_empty());
        // One that is still to be made is made by the first message, and not before.
        let done = talk(&rig, &["-p", "Gamma", "--create"], &["/new", "/exit"]);
        assert!(done.code == 0 && profile::projects(&rig.data()).len() == 1, "{}", done.err);
        let done = talk(&rig, &["-p", "Gamma", "--create"], &["Hello.", "Again.", "/exit"]);
        assert_eq!((done.code, profile::projects(&rig.data()).len(), model.asked().len()), (0, 2, 2), "{}", done.err);
    }
    #[cfg(unix)]
    #[test]
    fn commands_in_a_folder_are_asked_for_until_the_owner_says_otherwise() {
        let (mut rig, model) = Rig::with_model();
        let (yard, site, more) = (rig.yard(), rig.site("site"), rig.site("more"));
        let (at, other) = (site.to_string_lossy().into_owned(), more.to_string_lossy().into_owned());
        let done = talk(&rig, &["-x", "local", "-C", &at], &["$ echo two >> notes.txt\n\nDone.", "y", "$ echo three >> notes.txt\n\nDone.", "", "/approve confined", "$ echo four >> notes.txt\n\nDone.", "!cat notes.txt", "/new", "/new Alpha", "/new site", &format!("/new -x local -C {other}"), "$ echo five >> notes.txt\n\nDone.", "y", "/exit"]);
        assert_eq!((done.code, done.out.as_str()), (0, "Done.\nDone.\nDone.\none\ntwo\nfour\nDone.\n"), "{}", done.err);
        assert_eq!((std::fs::read_to_string(site.join("notes.txt")).unwrap().as_str(), std::fs::read_to_string(more.join("notes.txt")).unwrap().as_str()), ("one\ntwo\nfour\n", "one\nfive\n"));
        assert_eq!((done.err.matches("The model wants to run this in").count(), rig.boots(), rig.sites().len(), model.asked().len()), (3, 0, 2, 8), "{}", done.err);
        // It was said for this project. In another one, and back in it later, each command is asked for again.
        let told: Vec<&str> = done.err.lines().filter(|l| l.starts_with("Commands run in ")).collect();
        let (ask, not) = ("confined to the folder, each command is asked for", "confined to the folder, not asked for");
        assert_eq!(told, [format!("Commands run in {at}, {ask}"), format!("Commands run in {at}, {not}"), format!("Commands run in {at}, {not}"), format!("Commands run in {at}, {ask}"), format!("Commands run in {other}, {ask}")], "{}", done.err);
        // The folder is free again, and so is everything the engine had of it.
        assert!(yard.opened.lock().unwrap().iter().all(|o| !o.1 && o.2) && rig.json(&["status"]).result()["runs"] == json!([]));
    }
    #[test]
    fn a_project_in_use_is_waited_for_only_when_that_was_asked_for() {
        let (rig, model) = Rig::with_model();
        let hold = state::Hold::take(&rig.data(), &id(&rig), "other", json!({"command": "run"}), Duration::ZERO, &|| false).unwrap();
        let done = talk(&rig, &[], &["never"]);
        assert!(done.code == 4 && done.err.contains("Another run is using this project"), "{}", done.err);
        let t = thread::spawn(move || { thread::sleep(Duration::from_millis(700)); drop(hold) });
        let done = talk(&rig, &["--wait", "20s"], &["Hello.", "/exit"]);
        t.join().unwrap();
        assert_eq!((done.code, done.out.as_str(), model.asked().len()), (0, "Hello.\n", 1), "{}", done.err);
        // Once it is open here it is in nobody's way here, and in everybody's elsewhere.
        let (data, project) = (rig.data(), id(&rig));
        let done = with(&rig, &[], { let n = Mutex::new(0); move |_| { let mut n = n.lock().unwrap(); *n += 1; Ok(match *n { 1 => "One.", 2 => { assert_eq!(state::holder(&data, &project).unwrap()["command"], "chat"); "/effort low" } 3 => "Two.", _ => "/exit" }.into()) } });
        assert_eq!((done.code, done.out.as_str()), (0, "One.\nTwo.\n"), "{}", done.err);
    }
    #[cfg(unix)]
    #[test]
    fn a_project_is_let_go_while_nothing_is_typed() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        let (home, n) = (rig.home.clone(), Mutex::new(0));
        let done = with(&rig, &["--idle", "1s"], move |_| {
            let mut n = n.lock().unwrap();
            *n += 1;
            Ok(match *n { 1 => "$ echo one > a.txt\n\nWritten.", 2 => { until("the end of the VM", || times(&home, "ends") == 1); "$ cat a.txt\n\nIt says: {}" } _ => "/exit" }.into())
        });
        assert_eq!((done.code, rig.boots(), rig.ends(), done.out.as_str()), (0, 2, 2, "Written.\nIt says: Exit 0\none\n"), "{}", done.err);
    }
    #[test]
    fn a_line_is_split_as_a_person_means_it() {
        let all = |t: &str| split(t);
        assert_eq!(all("session  show\t-v "), ["session", "show", "-v"]);
        assert_eq!(all(r#"new -C "D:\my site\" --tools=node"#), ["new", "-C", r"D:\my site\", "--tools=node"]);
        assert_eq!(all(r#"timer add 2h 'Look at "it", don't stop.' --name="a b""#), ["timer", "add", "2h", r#"Look at "it", don't stop."#, "--name=a b"]);
        assert_eq!(all("brief don't stop, it's 5\" wide"), ["brief", "don't", "stop,", "it's", "5\"", "wide"]);
        assert_eq!(all(r#"config set instructions """#), ["config", "set", "instructions", ""]);
        assert_eq!(all(r#""never closed at all"#), ["never closed at all"]);
        assert!(all("  \t").is_empty());
    }
}
