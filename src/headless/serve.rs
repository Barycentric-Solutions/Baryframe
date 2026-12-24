//! serve: one command after another from one program. What takes time to start, a project's VM and the model's own program, stays
//! open from one request to the next.
use super::{act, args::Parsed, engine::{Keep, TICK}, finish, Answer, Ctx, Halt, No, World, SCHEMA, VERSION};
use crate::{cut, V};
use serde_json::{json, Map};
use std::{cell::RefCell, collections::VecDeque, io::{BufRead, BufReader, Cursor, Read}, rc::Rc, sync::{mpsc::{self, RecvTimeoutError, Sender}, Arc, Mutex}, thread};

pub const HOW: &str = r#"Each line of the input is one command line: a JSON list of its words, or an object with more about it.
  ["run", "--project", "Site", "Fix the failing test."]
  {"id": 2, "args": ["shell", "python3 -m unittest"]}
  {"id": 3, "args": ["run", "--continue", "Review this change.", "-"], "stdin": "..."}
The answer to it is what --json writes for that command, up to its result line. Each line of it has the id, as request.
Requests are answered one after another, in their order. {"stop": 2} stops one at once, also while it waits, and
{"stop": true} the one at work.
The end of the input ends serve when every request has its answer. Ctrl-C stops what is at work, and then serve.

The project of a request stays open for the next one, which goes on in the same VM and with the same native client. No other
program can use it meanwhile, and the window cannot open. It is let go after --idle, when a request opens another project, and by
stop. vm_started tells whether a request started the VM. vm_clean is null while the VM goes on.
Nobody is there to be asked: what needs a confirmation needs --confirm, and commands on this computer --approve confined."#;
/// The longest line. A prompt has up to 1 MiB, and JSON may write a character of it in six.
const LINE: usize = 8 << 20;

struct Request { id: Option<V>, line: Vec<String>, stdin: String, halt: Halt }
/// What the input brings, in its order. A stop is not in it, unless there was nothing to stop.
enum Heard { Ask(Request), Wrong(Option<V>, String), Say(String), Broke(String) }
/// The requests that have no answer yet, the one at work first. Whoever reads the input stops them.
type Open = Arc<Mutex<VecDeque<(Option<V>, Halt)>>>;

/// One line of the input, if it is one that can be understood. Otherwise why not, and for which request.
enum Line { Ask(Option<V>, Vec<String>, String), Stop(V) }
fn read(line: &str) -> Result<Line, (Option<V>, String)> {
    let named = |v: &V| v.is_string() || v.is_number();
    let mut o = match serde_json::from_str(line) {
        Ok(V::Array(words)) => Map::from_iter([("args".to_string(), V::Array(words))]),
        Ok(V::Object(o)) => o,
        Ok(_) => return Err((None, "A request is a list of words, or an object with args.".into())),
        Err(e) => return Err((None, format!("The line is not JSON: {e}."))),
    };
    let id = o.shift_remove("id").filter(|v| !v.is_null());
    if id.as_ref().is_some_and(|v| !named(v)) { return Err((None, "An id is a text or a number.".into())) }
    let no = |why: &str| Err((id.clone(), why.to_string()));
    if let Some(which) = o.shift_remove("stop") {
        if id.is_some() || !o.is_empty() { return no("A stop has nothing beside it: {\"stop\": 2}.") }
        return if which == true || named(&which) { Ok(Line::Stop(which)) } else { no("stop needs the id of a request, or true.") }
    }
    let Some(V::Array(words)) = o.shift_remove("args") else { return no("A request needs args, the list of its words.") };
    let words: Option<Vec<String>> = words.into_iter().map(|w| match w { V::String(t) => Some(t), V::Number(n) => Some(n.to_string()), _ => None }).collect();
    let Some(words) = words.filter(|w| !w.is_empty()) else { return no("args needs at least one word, and every word is a text.") };
    let stdin = match o.shift_remove("stdin") { None | Some(V::Null) => String::new(), Some(V::String(t)) => t, Some(_) => return no("stdin is a text.") };
    if let Some(k) = o.keys().next() { return no(&format!("A request has args, id and stdin, but no {}.", cut(k, 40))) }
    Ok(Line::Ask(id, words, stdin))
}
/// Reads the input to its end, on a thread of its own, so that a stop is heard while a request is at work.
fn hear(input: Box<dyn Read + Send>, all: &Halt, open: &Open, to: &Sender<Heard>) {
    let mut from = BufReader::new(input);
    loop {
        let mut raw = vec![];
        let got = (&mut from).take(LINE as u64 + 1).read_until(b'\n', &mut raw).and_then(|_| {
            let long = raw.len() > LINE && !raw.ends_with(b"\n");
            // The rest of a line that is too long is no request either.
            if long { loop { raw.clear(); if (&mut from).take(LINE as u64).read_until(b'\n', &mut raw)? == 0 || raw.ends_with(b"\n") { break } } }
            Ok(long)
        });
        let heard = match got {
            Err(e) => { let _ = to.send(Heard::Broke(e.to_string())); return }
            Ok(true) => Heard::Wrong(None, format!("The line is longer than {} MB.", LINE >> 20)),
            Ok(false) if raw.is_empty() => return,
            Ok(false) => {
                let text = std::str::from_utf8(&raw).map(|t| t.trim_start_matches('\u{feff}').trim());
                if text == Ok("") { continue }
                match text.map_err(|_| (None, "The line is not UTF-8.".to_string())).and_then(read) {
                    Err((id, why)) => Heard::Wrong(id, why),
                    Ok(Line::Ask(id, line, stdin)) => {
                        let halt = all.part();
                        open.lock().unwrap().push_back((id.clone(), halt.clone()));
                        Heard::Ask(Request { id, line, stdin, halt })
                    }
                    Ok(Line::Stop(which)) => {
                        let open = open.lock().unwrap();
                        let hit = open.iter().enumerate().filter(|(i, r)| if which == true { *i == 0 } else { r.0.as_ref() == Some(&which) }).map(|(_, r)| r.1.ask()).count();
                        if hit > 0 { continue }
                        Heard::Say(if which == true { "No request is at work, so nothing was stopped.".into() } else { format!("No request {which} is at work or waiting, so nothing was stopped.") })
                    }
                }
            }
        };
        if to.send(heard).is_err() { return }
    }
}

/// Refuses a command that names other folders than those this program has open.
pub fn same_folders(p: &Parsed) -> Result<(), No> {
    if p.has("home") || p.has("data") { Err(No::usage("--home and --data have no place here. The folders are the ones that this program was started with.")) } else { Ok(()) }
}
/// Gives one request its answer, as a program of its own would.
fn answer(ctx: &Ctx, keep: &Rc<Keep>, r: Request) {
    let (w, run) = (&ctx.world, crate::token_hex(6));
    ctx.feed.borrow_mut().renew(r.id, ctx.p.has("quiet"));
    let mut name = "";
    let ended = if r.halt.count() > 0 { Err(No::new("stopped", "Stopped before it began.")) } else {
        act(&r.line, &ctx.feed, &run, &mut name, |p| {
            same_folders(p)?;
            Ok(World { input: RefCell::new(Some(Box::new(Cursor::new(r.stdin.into_bytes())))), typed: false, ask: None, halt: r.halt, ..w.within(keep) })
        })
    };
    finish(&ctx.feed, &run, name, ended);
    between(ctx);
}
/// What is said from here on belongs to no request.
fn between(ctx: &Ctx) { ctx.feed.borrow_mut().renew(None, ctx.p.has("quiet")) }

pub fn serve(ctx: &Ctx) -> Result<Answer, No> {
    if ctx.world.keep.is_some() { return Err(No::usage("There is no serve within a chat or within another serve.")) }
    ctx.alone();
    let keep = Rc::new(Keep::new(ctx.command, ctx.p.time("idle")?));
    let Some(input) = ctx.world.input.borrow_mut().take() else { return Err(No::usage("Standard input was read already.")) };
    let ((tx, rx), open) = (mpsc::channel(), Open::default());
    { let (all, open) = (ctx.world.halt.clone(), open.clone()); thread::spawn(move || hear(input, &all, &open, &tx)); }
    ctx.event("ready", json!({"schema": SCHEMA, "version": VERSION, "run": ctx.run, "pid": std::process::id()}));
    let (mut n, mut broke) = (0, None);
    let wrong = |id: Option<V>, why: String| {
        ctx.feed.borrow_mut().renew(id, ctx.p.has("quiet"));
        finish(&ctx.feed, &ctx.run, ctx.command, Err(No::usage(why).hint("baryframe-cli help serve explains the input.")));
        between(ctx);
    };
    while !ctx.halted() && !ctx.feed.borrow().out.unread() {
        match rx.recv_timeout(TICK) {
            // It leaves the list when its answer is out. A stop that comes a moment too late then hits nothing else.
            Ok(Heard::Ask(r)) => { n += 1; answer(ctx, &keep, r); open.lock().unwrap().pop_front(); }
            Ok(Heard::Wrong(id, why)) => wrong(id, why),
            Ok(Heard::Say(t)) => ctx.notice(&t),
            Ok(Heard::Broke(e)) => { broke = Some(e); break }
            Err(RecvTimeoutError::Timeout) => for t in keep.idle(ctx) { ctx.notice(&t) },
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    // Every request has an answer, also one that will not be done any more.
    for heard in rx.try_iter() { if let Heard::Ask(r) = heard { r.halt.ask(); n += 1; answer(ctx, &keep, r) } }
    keep.leave(ctx, None);
    let v = json!({"requests": n});
    if ctx.halted() { return Err(No::new("stopped", "Stopped.").with(v)) }
    if let Some(e) = broke { return Err(No::failed(format!("Standard input could not be read. {e}")).with(v)) }
    Ok(Answer::new(v, ""))
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code, unused_imports))] // The VM's stand-in needs Unix, and most of these need the VM.
mod tests {
    use super::*;
    use super::super::{fixture::{count, until}, state, tests::{Done, Rig}};
    use crate::s;
    use std::{io, path::PathBuf};

    /// Standard input from a program that writes its requests while others are at work, until it lets go of its end.
    struct Pipe(mpsc::Receiver<String>, Cursor<Vec<u8>>);
    impl Read for Pipe {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            loop {
                let n = self.1.read(b)?;
                if n > 0 { return Ok(n) }
                match self.0.recv() { Ok(t) => self.1 = Cursor::new((t + "\n").into_bytes()), Err(_) => return Ok(0) }
            }
        }
    }
    fn beside(rig: &Rig, line: &[&str], program: impl FnOnce(&dyn Fn(V)) + Send + 'static) -> Done {
        let (tx, rx) = mpsc::channel();
        let t = thread::spawn(move || program(&|v| tx.send(v.to_string()).unwrap()));
        let done = rig.go_in(&[&["serve"], line].concat(), World { input: RefCell::new(Some(Box::new(Pipe(rx, Cursor::new(vec![]))))), ..rig.world("") });
        t.join().unwrap();
        done
    }
    fn all(rig: &Rig, requests: &[V]) -> Done { rig.go_with(&["serve"], &requests.iter().map(|r| format!("{r}\n")).collect::<String>()) }
    /// The result of each request in turn. The last one is that of serve itself.
    fn results(d: &Done) -> Vec<V> { d.lines().into_iter().filter(|e| e["type"] == "result").collect() }
    /// The requests in which a VM was started.
    fn booted(d: &Done) -> Vec<V> { d.lines().iter().filter(|e| e["state"] == "booting").map(|e| e["request"].clone()).collect() }
    fn id(rig: &Rig) -> String { rig.project().file_name().unwrap().to_string_lossy().into_owned() }

    #[cfg(unix)]
    #[test]
    fn requests_follow_each_other_in_one_vm_and_each_line_says_whose_it_is() {
        let (rig, model) = Rig::with_model();
        rig.vm();
        let done = all(&rig, &[json!({"id": 1, "args": ["run", "$ echo one > a.txt\n\nWritten."]}), json!({"id": "two", "args": ["run", "--continue", "$ cat a.txt\n\nIt says: {}"]}), json!(["shell", "cat a.txt; cat; exit 3"]),
            json!({"id": 4, "args": ["shell", "cat"], "stdin": "piped\n"}), json!({"id": 5, "args": ["file", "list"]})]);
        let (lines, r) = (done.lines(), results(&done));
        assert_eq!((done.code, rig.boots(), rig.ends(), booted(&done)), (0, 1, 1, vec![json!(1)]), "{}", done.out);
        assert!(lines[0]["type"] == "ready" && lines[0]["pid"] == std::process::id() && lines[0]["schema"] == SCHEMA, "{}", lines[0]);
        let mut ids: Vec<V> = lines.iter().map(|e| e["request"].clone()).collect();
        ids.dedup();
        assert_eq!(ids, [V::Null, json!(1), json!("two"), V::Null, json!(4), json!(5), V::Null], "{}", done.out);
        // Which request started the VM is said, and none shut it down.
        for (r, started) in [(&r[0], true), (&r[1], false)] { assert!(r["ok"] == true && r["vm_started"] == started && r["vm_clean"].is_null(), "{r}") }
        assert!(s(&r[1]["text"]).starts_with("It says: Exit 0\none") && r[0]["session"] == r[1]["session"] && r[0]["run"] != r[1]["run"], "{}", r[1]);
        assert!(r[2]["exit"] == 1 && r[2]["exit_code"] == 3 && r[2]["stdout"] == "one\n" && r[2]["vm_clean"].is_null(), "{}", r[2]);
        assert!(r[3]["stdout"] == "piped\n" && r[4]["entries"][0]["path"] == "a.txt", "{} {}", r[3], r[4]);
        assert!(r[5]["command"] == "serve" && r[5]["requests"] == 5 && r[5]["status"] == "completed" && r.len() == 6, "{}", r[5]);
        assert!(model.asked().len() == 4 && state::holder(&rig.data(), &id(&rig)).is_none() && !done.out.contains("cleanly"), "{}", done.out);
    }
    #[cfg(unix)]
    #[test]
    fn one_request_can_be_stopped_at_work_or_while_it_waits() {
        let (rig, model) = Rig::with_model();
        rig.vm();
        let begun = rig.disk().join("begun");
        let done = beside(&rig, &[], move |ask| {
            ask(json!({"id": 1, "args": ["run", "$ touch begun; sleep 4; touch late\n\nDone."]}));
            ask(json!({"id": 2, "args": ["project", "list"]}));
            ask(json!({"id": 3, "args": ["project", "create", "Beta"]}));
            until("the command", || begun.exists());
            for which in [3, 9, 1] { ask(json!({"stop": which})) }
        });
        let r = results(&done);
        assert_eq!(r.iter().map(|r| (r["request"].as_i64(), s(&r["status"]), s(&r["error"]))).collect::<Vec<_>>(), [(Some(1), "stopped", "Stopped."), (Some(2), "completed", ""), (Some(3), "stopped", "Stopped before it began."), (None, "completed", "")], "{}", done.out);
        // A stop during a command takes the VM down with it, as in the window.
        assert!(r[0]["vm_clean"] == true && rig.ends() == 1 && done.code == 0 && done.out.contains("No request 9 is at work or waiting, so nothing was stopped."), "{}", done.out);
        assert_eq!(crate::arr(&r[1]["projects"]).len(), 1);
        // The one at work, whatever it is called, and then the next one goes on in the same session.
        let seen = model.watch(2);
        let done = beside(&rig, &[], move |ask| {
            ask(json!({"stop": true}));
            ask(json!(["run", "--continue", "Begun.\n[hang]"]));
            seen();
            ask(json!({"stop": true}));
            ask(json!(["run", "--continue", "Whole."]));
        });
        assert_eq!(results(&done).iter().map(|r| (s(&r["status"]), s(&r["text"]))).collect::<Vec<_>>(), [("stopped", ""), ("completed", "Whole."), ("completed", "")], "{}", done.out);
        assert!(done.out.contains("No request is at work, so nothing was stopped."), "{}", done.out);
    }
    /// Ctrl-C, and a reader that has gone, end the request at work and all the others.
    #[cfg(unix)]
    #[test]
    fn it_can_be_ended_as_a_whole() {
        for gone in [false, true] {
            let (rig, _model) = Rig::with_model();
            rig.vm();
            let (begun, halt, unread) = (rig.disk().join("begun"), rig.halt.clone(), rig.unread.clone());
            let done = beside(&rig, &[], move |ask| {
                ask(json!({"id": 1, "args": ["shell", "touch begun; sleep 2"]}));
                ask(json!({"id": 2, "args": ["project", "create", "Beta"]}));
                until("the command", || begun.exists());
                if gone { unread.store(true, std::sync::atomic::Ordering::SeqCst); ask(json!({"stop": 7})) } else { halt.ask(); }
            });
            assert_eq!((rig.boots(), rig.ends(), crate::profile::projects(&rig.data()).len()), (1, 1, 1), "{gone} {}", done.out);
            if gone { assert_eq!(done.code, 1); continue }
            let r = results(&done);
            assert!(done.code == 130 && r[2]["requests"] == 2 && r.iter().all(|r| r["status"] == "stopped") && r[1]["error"] == "Stopped before it began.", "{}", done.out);
        }
    }
    #[test]
    fn a_line_that_is_no_request_is_answered_too() {
        let rig = Rig::new();
        for (line, id, why) in [("nonsense", V::Null, "The line is not JSON: "), ("\"status\"", V::Null, "A request is a list of words, or an object with args."), ("{}", V::Null, "A request needs args"),
            (r#"{"id": 1, "args": []}"#, json!(1), "args needs at least one word"), (r#"{"id": 1, "args": ["status", true]}"#, json!(1), "args needs at least one word"), (r#"{"id": 1, "args": "status"}"#, json!(1), "A request needs args"),
            (r#"{"id": [1], "args": ["status"]}"#, V::Null, "An id is a text or a number."), (r#"{"id": 1, "args": ["status"], "cwd": "x"}"#, json!(1), "A request has args, id and stdin, but no cwd."), (r#"{"id": 1, "args": ["status"], "stdin": 5}"#, json!(1), "stdin is a text."),
            (r#"{"id": 1, "stop": 2}"#, json!(1), "A stop has nothing beside it"), (r#"{"stop": false}"#, V::Null, "stop needs the id of a request, or true."), (&"x".repeat(LINE + 1), V::Null, "The line is longer than 8 MB.")] {
            let done = rig.go_with(&["serve"], &format!("\u{feff}\r\n  \n{line}\r\n[\"version\"]"));
            let r = results(&done);
            assert!(r.len() == 3 && r[0]["exit"] == 2 && r[0]["command"] == "serve" && r[0]["request"] == id && s(&r[0]["error"]).starts_with(why) && s(&r[0]["hint"]).contains("help serve"), "{}: {}", cut(line, 60), done.out);
            assert!(r[1]["command"] == "version" && r[1]["ok"] == true && r[2]["requests"] == 1 && done.code == 0, "{}", done.out);
        }
        let done = rig.go_in(&["serve"], World { input: RefCell::new(Some(Box::new(Cursor::new(b"[\"caf\xe9\"]\n[\"version\"]\n".to_vec())))), ..rig.world("") });
        assert!(results(&done)[0]["error"] == "The line is not UTF-8." && results(&done)[1]["ok"] == true, "{}", done.out);
        // A command line that is wrong, or that has no place here.
        let key = "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz";
        let done = all(&rig, &[json!(["nonsense"]), json!(["serve"]), json!(["status", "--home", "x"]), json!(["status", "--data", "x"]), json!(["config", "set", "instructions", key]), json!(["status"])]);
        let r = results(&done);
        for (r, why) in r.iter().zip(["There is no command nonsense.", "There is no serve within a chat or within another serve.", "--home and --data have no place here.", "--home and --data have no place here.", "There is a key on the command line"]) { assert!(r["exit"] == 2 && s(&r["error"]).starts_with(why), "{why} {r}") }
        assert!(r[5]["ok"] == true && !done.out.contains(key), "{}", done.out);
        // Its own mistakes are said in JSON as well. Only its help is for a person.
        for line in [&["serve", "--nonsense"][..], &["serve", "x"], &["serve", "--idle", "x"], &["-q", "serve", "--idle"]] { assert_eq!((rig.go(line).code, rig.go(line).result()["exit"].as_i64()), (2, Some(2)), "{line:?}") }
        assert!(rig.go(&["serve", "--help"]).out.starts_with("Usage: baryframe-cli serve [OPTIONS]") && rig.go(&["help", "serve"]).out.contains("{\"stop\": 2}"));
        assert_eq!(rig.go(&["serve"]).result()["requests"], 0);
    }
    #[test]
    fn what_one_request_asks_for_ends_with_it() {
        let (rig, model) = Rig::with_model();
        let done = all(&rig, &[json!({"id": 1, "args": ["run", "One.", "--max-steps", 7, "--effort", "high", "--deltas"]}), json!({"id": 2, "args": ["run", "Two."]}), json!({"id": 3, "args": ["run", "Three.", "--subscription"]}),
            json!({"id": 4, "args": ["run", "Four.", "--quiet"]}), json!({"id": 5, "args": ["run", "Five.\n[echo]", "-"], "stdin": "And this."}), json!({"id": 6, "args": ["run"]})]);
        let (lines, r) = (done.lines(), results(&done));
        let of = |id: i64, kind: &str| -> Vec<&V> { lines.iter().filter(|e| e["request"] == id && e["type"] == kind).collect() };
        for (id, steps, effort) in [(1, 7, "high"), (2, 256, "default"), (5, 256, "default")] { let e = of(id, "start"); assert!(e.len() == 1 && e[0]["max_steps"] == steps && e[0]["effort"] == effort && e[0]["new_session"] == true, "{e:?}") }
        assert!(!of(1, "text").is_empty() && of(2, "text").is_empty() && lines.iter().filter(|e| e["request"] == 4).count() == 1, "{}", done.out);
        assert_eq!(r.iter().map(|r| r["exit"].as_i64().unwrap()).collect::<Vec<_>>(), [0, 0, 3, 0, 0, 2, 0], "{}", done.out);
        assert!(s(&r[4]["text"]).ends_with("And this.") && s(&r[5]["error"]).contains("no prompt") && model.asked().len() == 4, "{}", done.out);
        // With --quiet for all of them there are only results.
        let done = rig.go_with(&["serve", "--quiet"], "[\"run\", \"One.\"]\n[\"run\", \"Two.\"]\n");
        assert_eq!(done.kinds(), ["result"; 3], "{}", done.out);
    }
    /// The VM goes on through whatever does not need it to end. Other settings, another project and what needs its files closed do.
    #[cfg(unix)]
    #[test]
    fn a_vm_goes_on_until_something_needs_its_end() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        // Its label alone would fit the subscription's route as well.
        let model = format!("anthropic/{}", crate::provider::MODELS[0].1);
        let look = |p: &str| json!({"id": format!("look {p}"), "args": ["shell", "-p", p, "true"]});
        let done = all(&rig, &[look("Alpha"), json!(["model", "select", model]), json!(["session", "new", "-p", "Alpha", "--name", "main"]), json!(["session", "rename", "main", "chief", "-p", "Alpha"]), json!(["timer", "add", "2h", "Look.", "-p", "Alpha", "-c"]),
            json!(["timer", "pause", "1", "-p", "Alpha"]), json!(["command", "-p", "Alpha", "brief Be brief."]), json!(["config", "set", "max_output", "9000"]), look("Alpha"), json!(["config", "set", "vm_ram", "512"]), look("Alpha"), look("Alpha"),
            json!(["project", "rename", "Alpha", "Gamma"]), look("Gamma"), json!(["project", "create", "Beta"]), look("Gamma"), look("Beta"), json!({"id": "stop", "args": ["stop"]}), json!({"id": "again", "args": ["stop"]}), look("Beta"), json!(["project", "archive", "Beta"]), look("Gamma"), json!(["project", "trash", "Gamma", "--confirm", "Gamma"])]);
        let r = results(&done);
        assert!(done.code == 0 && r.iter().all(|r| r["ok"] == true), "{}", done.out);
        assert_eq!(booted(&done), ["look Alpha", "look Alpha", "look Gamma", "look Beta", "look Beta", "look Gamma"].map(|t| json!(t)), "{}", done.out);
        assert_eq!((rig.boots(), rig.ends()), (6, 6));
        let was = |id: &str| r.iter().find(|r| r["request"] == id).unwrap()["was_running"].clone();
        assert_eq!((was("stop"), was("again")), (json!(true), json!(false)));
        assert!(!done.out.contains("cleanly"), "{}", done.out);
    }
    /// Nobody else can use a project that is open here, so it does not stay open for long, and not when another program asks for it.
    #[cfg(unix)]
    #[test]
    fn a_project_that_nobody_uses_is_let_go() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        let (home, data, project): (PathBuf, PathBuf, String) = (rig.home.clone(), rig.data(), id(&rig));
        let free = move |home: &PathBuf, data: &PathBuf, n: usize| until("the end of its VM", || count(home, "ends") == n && state::holder(data, &project).is_none());
        let (h, d, f) = (home.clone(), data.clone(), free.clone());
        let done = beside(&rig, &["--idle", "1s"], move |ask| { ask(json!(["shell", "true"])); f(&h, &d, 1); ask(json!(["shell", "true"])) });
        assert!(done.code == 0 && booted(&done).len() == 2 && rig.ends() == 2 && done.out.matches("Project Alpha is free again.").count() == 2, "{}", done.out);
        let project = id(&rig);
        let done = beside(&rig, &[], move |ask| {
            ask(json!(["shell", "true"]));
            let mut who = V::Null;
            until("the wait", || { who = state::holder(&data, &project).unwrap_or_default(); who["idle"] == true });
            assert!(who["command"] == "serve" && who["pid"] == std::process::id(), "{who}");
            state::ask_stop(&data, &project, s(&who["run"])).unwrap();
            free(&home, &data, 3);
            ask(json!(["status"]));
        });
        assert!(done.code == 0 && results(&done)[1]["runs"] == json!([]) && rig.ends() == 3, "{}", done.out);
    }
    #[cfg(unix)]
    #[test]
    fn a_native_client_goes_on_and_answers_the_next_request() {
        let (rig, codex) = Rig::with_plan();
        rig.vm();
        let done = all(&rig, &[json!(["run", "$ echo one > a.txt\n\nWritten."]), json!(["run", "--continue", "$ cat a.txt\n\nIt says: {}"]), json!(["run", "Another."])]);
        let r = results(&done);
        assert!(r.iter().all(|r| r["ok"] == true) && s(&r[1]["text"]).contains("one") && r[0]["native_thread"] == r[1]["native_thread"] && r[0]["native_thread"] != r[2]["native_thread"], "{}", done.out);
        // The second one needed no start and no resume. Another session has a client of its own.
        assert_eq!(codex.calls(0).iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["thread/start", "turn/start", "turn/start"]);
        assert_eq!((codex.sent().len(), rig.boots(), rig.ends()), (2, 1, 1));
    }
    /// What is about no session leaves the open one as it is, with its client.
    #[cfg(unix)]
    #[test]
    fn a_command_between_two_turns_does_not_end_the_client() {
        let (rig, codex) = Rig::with_plan();
        rig.vm();
        let done = all(&rig, &[json!(["run", "$ echo one > a.txt\n\nWritten."]), json!(["shell", "cat a.txt"]), json!(["file", "list"]), json!(["session", "list"]), json!(["run", "--continue", "$ cat a.txt\n\nIt says: {}"])]);
        let r = results(&done);
        assert!(r.iter().all(|r| r["ok"] == true) && r[1]["stdout"] == "one\n" && r[0]["native_thread"] == r[4]["native_thread"], "{}", done.out);
        assert_eq!(codex.calls(0).iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["thread/start", "turn/start", "turn/start"]);
        assert_eq!((codex.sent().len(), rig.boots(), rig.ends()), (1, 1, 1));
    }
    #[cfg(unix)]
    #[test]
    fn a_folder_of_this_computer_is_opened_for_each_request() {
        let (mut rig, _model) = Rig::with_model();
        let (yard, site) = (rig.yard(), rig.site("site"));
        let dir = site.to_string_lossy().into_owned();
        let done = all(&rig, &[json!(["shell", "-x", "local", "-C", dir, "(sleep 2; touch late) & echo one > a.txt"]), json!(["shell", "-x", "local", "-C", dir, "cat a.txt"]), json!(["run", "-x", "local", "-C", dir, "--approve", "confined", "$ cat a.txt\n\nIt says: {}"]), json!(["run", "-x", "local", "-C", dir, "$ cat a.txt"])]);
        let r = results(&done);
        assert!(r[1]["stdout"] == "one\n" && r[1]["vm_clean"].is_null() && s(&r[2]["text"]).starts_with("It says: Exit 0\none") && r[0]["project"] == r[2]["project"], "{}", done.out);
        // Nobody is there to be asked.
        assert!(r[3]["exit"] == 7 && s(&r[3]["hint"]).contains("--approve confined"), "{}", r[3]);
        assert_eq!((yard.opened.lock().unwrap().len(), rig.boots()), (3, 0));
        // What a command left running has ended with its request.
        thread::sleep(std::time::Duration::from_millis(2200));
        assert!(!site.join("late").exists());
    }
}