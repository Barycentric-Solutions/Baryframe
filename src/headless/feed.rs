//! What the engine reports while it works, put into words for a person or into events for a program, and counted for the
//! result. Every number here comes from the ledger's own events: nothing is estimated.
use super::out::{short, Look, Out};
use crate::{app::{Dialog, Msg, View}, arr, calls, clen, pystr, s, truthy, words, V};
use serde_json::json;
use std::{cell::RefCell, path::{Path, PathBuf}, rc::Rc, time::{Duration, Instant}};

/// Lines and characters of a command's output that a person is shown without --verbose. A program gets all of it.
pub const LINES: usize = 12;
pub const CHARS: usize = 1800;
/// Status lines that say nothing the events do not say already.
const ROUTINE: [&str; 5] = ["Thinking", "Running Bash", "Working…", "Receiving reply…", "Tool finished. Waiting for Claude…"];
/// How the engine asks for the rest of a reply, and what goes between the two parts of it. After any other word from the
/// engine, or none, the next reply is one of its own.
const GOES_ON: [(&str, &str); 2] = [("Continue from where your reply was cut.", ""), ("Continue.", "\n\n")];
/// Seconds until a person who waits is told what for.
const PATIENCE: u64 = 2;

/// The events of --json: what each means, and its fields beside `type` and `at`. A question mark says that a field is there
/// only when it applies. The tests hold every event to this table, and `help --json` prints it.
pub const EVENTS: &[(&str, &str, &str)] = &[
    ("ready", "serve, or keep in the foreground, has begun and takes requests.", "schema version run pid"),
    ("start", "A turn is about to run, with all it runs on.", "schema version run command project project_name execution workdir? confined? approval? session new_session model provider label billing effort max_steps network evidence"),
    ("step", "The model was asked for its next reply.", "step"),
    ("text", "A piece of a reply while it is being written. Only with --deltas.", "step delta"),
    ("message", "A whole reply of the model. The last one, joined with what it continues, is the text of the result.", "step text"),
    ("tool", "A command the model runs, when it starts.", "step id name script timeout_s?"),
    ("tool_result", "What the model was told about a command. ran is false for one that never started, and exit is null then.", "step id ran ok exit seconds output"),
    ("usage", "What one request used, as its provider reported it.", "step model input_tokens output_tokens cache_read_tokens cache_write_tokens partial helper?"),
    ("output", "What a command given to shell writes, while it writes it. stream is stdout or stderr. Each of the two keeps its order. What the command writes to both at the same moment may come in either.", "stream text"),
    ("vm", "The project's private VM: booting, then ready.", "state seconds?"),
    ("status", "What the engine is doing, when it is none of the above.", "text"),
    ("notice", "Something the owner should know, or that the engine told the model (to).", "text to?"),
    ("handoff", "The context was replaced by a summary of it, and the turn goes on.", "source why chars"),
    ("turn", "How one turn ended, where a command runs more than one. After a turn that began, it has what the result of run has.", "timer status error? hint? project project_name execution workdir? confined? approval? session model? provider? label? billing? effort? text? steps? tool_calls? tools_run? handoffs? turn_seconds? usage? session_usage? context? native_thread? vm_started? vm_clean?"),
    ("result", "The end. Always the last line, and there is always one.", super::RESULT),
];

pub struct Call { pub id: String, step: u32, script: String, wait: V, cmd: String, began: Option<Instant>, seconds: Option<f64>,
    /// The VM is being started for it and is not ready yet.
    waits: bool }
impl Call {
    /// Whether it began. Of the calls in one reply, those after a stop never do, and none does in a VM that did not start.
    pub fn ran(&self) -> bool { self.began.is_some() && !self.waits }
}
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Usage { pub requests: u64, pub input: u64, pub output: u64, pub read: u64, pub written: u64, pub partial: bool }
impl Usage {
    /// What a usage event of the ledger says of its request.
    fn of(e: &V) -> Usage {
        let n = |k: &str| e["value"][k].as_u64().unwrap_or(0);
        Usage { requests: 1, input: n("input_tokens"), output: n("output_tokens"), read: n("cache_read_input_tokens"), written: n("cache_creation_input_tokens"), partial: truthy(&e["partial"]) }
    }
    pub fn json(&self) -> V {
        json!({"requests": self.requests, "input_tokens": self.input, "output_tokens": self.output, "cache_read_tokens": self.read, "cache_write_tokens": self.written, "partial": self.partial})
    }
}
/// The same for one request, which is not counted.
pub fn used(e: &V) -> V { let mut v = Usage::of(e).json(); if let Some(v) = v.as_object_mut() { v.shift_remove("requests"); } v }
/// Follows a session's events to tell whether its numbers are whole. A request that was cut off is in none of them, unless its
/// provider had said by then what it used, and neither is a reply that came without numbers.
#[derive(Default)]
struct Meter { on: bool, asked: bool, missing: bool }
/// How the ledger answers a call whose turn ended there. No request follows such an answer.
const NO_MORE: [&str; 3] = ["Interrupted ", "Aborted while running", "Completed before interruption"];
impl Meter {
    /// `begun` says that a reply was seen to begin, which the ledger does not keep.
    fn see(&mut self, e: &V, begun: bool) {
        let v = &e["value"];
        match s(&e["kind"]) {
            "usage" if truthy(&e["partial"]) => (self.missing, self.asked) = (true, false),
            "usage" if !truthy(&e["helper"]) => self.asked = false,
            "message" if v["role"] == "assistant" => { self.missing |= self.asked; self.asked = false }
            "message" => {
                let human = truthy(&e["human"]);
                // A turn without an end was cut off together with its program.
                self.missing |= self.asked && human;
                self.on |= human;
                self.asked = self.on && !arr(&v["content"]).iter().any(|p| NO_MORE.iter().any(|w| s(&p["content"]).starts_with(w)));
            }
            "ended" => { self.missing |= self.asked && (begun || v == "Stopped."); self.asked = false }
            "elapsed" => (self.on, self.asked) = (false, false),
            _ => {}
        }
    }
}
/// Whether something a session used is missing from its numbers.
pub fn unreported(events: &[V]) -> bool { let mut m = Meter::default(); for e in events { m.see(e, false) } m.missing }
/// One turn, or one piece of other work, from its start to its end.
#[derive(Default)]
pub struct Tally {
    pub steps: u32, pub calls: Vec<Call>, pub usage: Usage,
    /// The last reply that had text, from its beginning.
    pub text: String,
    /// Why it ended, if it did not end well.
    pub error: Option<String>, pub stopped: bool,
    pub handoffs: u32,
    /// What the engine said to its owner on the way.
    pub notices: Vec<String>,
}
pub struct Feed {
    pub out: Out, pub deltas: bool, pub verbose: bool,
    /// The owner is asked before each command and shown it then, so it is not shown when it is asked for.
    pub asks: bool,
    pub tally: Tally,
    /// What the engine wrote outside a message: why something was refused or could not start, or how work ended.
    pub said: Vec<String>,
    /// The window would be gone now: everything has ended.
    pub gone: bool,
    /// A folder that was moved in and verified, and its original.
    pub original: Option<(PathBuf, String)>,
    /// Whether the VM was started, and when a start in progress began.
    pub booted: bool, boot: Option<Instant>,
    // Latched until unbooted(): an earlier VM may have been ready before a later boot failed.
    ready_this_turn: bool,
    /// The writes that follow repeat a message that was reported already.
    echo: bool,
    /// Whether the reply asked for has begun, and whether pieces of it were shown.
    begun: bool, shown: bool, meter: Meter,
    /// What goes before the next reply if it is the rest of the last one.
    join: Option<&'static str>,
    /// The reply so far, where standard output is no console: it is the answer only if nothing follows it.
    pub unsaid: String,
    status: String,
    /// What is going on, since when, and the last second a person was told of.
    doing: (String, Instant, u64),
}
impl Feed {
    pub fn new(out: Out, deltas: bool, verbose: bool) -> Feed {
        Feed { out, deltas, verbose, asks: false, tally: Tally::default(), said: vec![], gone: false, original: None, booted: false, boot: None, ready_this_turn: false, echo: false, begun: false, shown: false, meter: Meter::default(), join: None, unsaid: String::new(), status: String::new(),
            doing: (String::new(), Instant::now(), 0) }
    }
    /// A new count, for the next turn or piece of work.
    pub fn fresh(&mut self) {
        self.tally = Tally::default(); self.meter = Meter::default(); self.said.clear(); (self.begun, self.shown, self.echo) = (false, false, false); self.status.clear(); self.join = None; self.unsaid.clear();
        self.now("");
    }
    /// For the next request of serve, or the next line of chat: nothing stays of the one before.
    pub fn renew(&mut self, request: Option<V>, quiet: bool) {
        self.fresh();
        (self.deltas, self.verbose, self.asks, self.gone, self.original) = (false, false, false, false, None);
        self.unbooted();
        self.out.renew(request, quiet);
    }
    /// The turn or request that begins has started no VM yet.
    pub fn unbooted(&mut self) { (self.booted, self.boot, self.ready_this_turn) = (false, None, false) }
    /// Ends what poll() was doing: what is written from here on was not reported yet.
    pub fn settle(&mut self) { self.echo = false }
    /// What goes on from here, for pulse().
    pub fn now(&mut self, what: &str) { self.doing = (what.into(), Instant::now(), 0) }
    /// A command waited this long for the owner's word. That is no time of its own.
    pub fn held(&mut self, d: Duration) {
        self.doing.1 += d;
        if let Some(began) = self.tally.calls.iter_mut().rev().find(|c| c.seconds.is_none()).and_then(|c| c.began.as_mut()) { *began += d }
    }
    /// Tells a person who is watching what has been going on for how long. Asked for several times a second.
    pub fn pulse(&mut self) {
        let n = self.doing.1.elapsed().as_secs();
        if self.doing.0.is_empty() || n < PATIENCE || n == self.doing.2 { return }
        self.doing.2 = n;
        let time = if n < 60 { format!("{n} s") } else { format!("{}:{:02}", n / 60, n % 60) };
        self.out.pulse(&self.doing.0, &time);
    }
    fn hear(&mut self, msg: &Msg) {
        self.echo = matches!(msg, Msg::Notice(_) | Msg::Error(_) | Msg::Event(_) | Msg::Delta(_) | Msg::Begin);
        match msg {
            Msg::Begin => {
                self.tally.steps += 1;
                (self.begun, self.shown) = (false, false);
                if self.join != Some("") { self.out.end_line() }
                self.now("Thinking");
                let step = self.tally.steps;
                self.out.event("step", json!({"step": step}));
            }
            Msg::Delta(d) => {
                self.begun = true;
                if self.deltas { let step = self.tally.steps; self.out.event("text", json!({"step": step, "delta": d})) }
                // Elsewhere than on a console it is not known yet whether this is the answer or something said on the way to it.
                if self.out.live { self.shown = true; self.out.stream(d) }
            }
            Msg::Event(e) => self.event(e),
            Msg::Notice(t) if t == "Stopped." => self.tally.stopped = true,
            Msg::Notice(t) => {
                self.tally.notices.push(t.clone());
                self.out.event("notice", json!({"text": t}));
                self.out.say(t, Look::Dim);
            }
            Msg::Error(t) => { self.tally.error.get_or_insert(t.clone()); }
            Msg::Vm(_, t) => self.vm(t),
            Msg::Status(t) => self.status(t),
            _ => {}
        }
    }
    fn vm(&mut self, t: &str) {
        match t {
            "Booting private VM" => {
                self.booted = true; self.boot = Some(Instant::now());
                for c in self.tally.calls.iter_mut().filter(|c| c.cmd == "shell" && c.began.is_some() && c.seconds.is_none()) { c.waits = true }
                self.now("Starting the private VM");
                self.out.event("vm", json!({"state": "booting"}));
                self.out.say("Starting the private VM", Look::Dim);
            }
            "VM ready" => {
                self.ready_this_turn = true;
                let seconds = self.boot.take().map(took);
                for c in &mut self.tally.calls { c.waits = false }
                self.now("Running");
                self.out.event("vm", json!({"state": "ready", "seconds": seconds}));
            }
            t => self.status(t),
        }
    }
    /// Whether a VM was to start and did not get ready.
    pub fn unready(&self) -> bool { self.boot.is_some() }
    /// A known pre-start rejection is not a started VM unless an earlier VM was ready this turn.
    pub fn reject_unready_boot(&mut self) {
        if self.unready() && !self.ready_this_turn { self.booted = false }
    }
    fn status(&mut self, t: &str) {
        // Commands on this computer run, once their folder is ready.
        if t == "Running" { return self.now(t) }
        if ROUTINE.contains(&t) || t == self.status { return }
        self.status = t.into();
        self.now(t);
        self.out.event("status", json!({"text": t}));
        self.out.say(t, Look::Dim);
    }
    fn event(&mut self, e: &V) {
        self.meter.see(e, self.begun);
        self.tally.usage.partial = self.meter.missing;
        let v = &e["value"];
        match s(&e["kind"]) {
            "message" if truthy(&e["human"]) => {}
            "message" if truthy(&e["internal"]) => {
                let text = words(&v["content"]);
                self.join = GOES_ON.iter().find(|g| g.0 == text).map(|g| g.1);
                self.out.event("notice", json!({"to": "model", "text": text}));
            }
            "message" if v["role"] == "assistant" => self.reply(&v["content"]),
            "message" => self.results(&v["content"]),
            "action" => self.action(v),
            "usage" => self.usage(e),
            "memory" => {
                self.tally.handoffs += 1;
                let why = s(&e["meta"]["why"]);
                self.out.event("handoff", json!({"source": e["source"], "why": why, "chars": clen(s(v))}));
                self.out.say(&format!("Memory updated ({why})"), Look::Dim);
            }
            "stripped" => {
                let mut kinds: Vec<String> = vec![];
                for x in arr(v) { let kind = pystr(&x["kind"]); if !kinds.contains(&kind) { kinds.push(kind) } }
                let text = format!("Filtered from the provider's reply: {}", kinds.join(", "));
                self.out.event("notice", json!({"text": text}));
                self.out.say(&text, Look::Dim);
            }
            _ => {}
        }
    }
    fn reply(&mut self, parts: &V) {
        let (text, step, calls) = (words(parts), self.tally.steps, calls(parts));
        let join = self.join.take();
        if !text.trim().is_empty() {
            self.out.event("message", json!({"step": step, "text": text}));
            if self.out.live { if !self.shown { self.out.stream(&text) } }
            else {
                let before = std::mem::take(&mut self.unsaid);
                match join { Some(gap) => self.unsaid = before + gap + &text, None => { self.out.say(before.trim_end(), Look::Reply); self.unsaid = text.clone() } }
            }
            self.tally.text = match join { Some(gap) => std::mem::take(&mut self.tally.text) + gap + &text, None => text };
        }
        // It was said on the way to a command, so it is not the answer.
        if !calls.is_empty() { self.out.end_line(); let before = std::mem::take(&mut self.unsaid); self.out.say(before.trim_end(), Look::Reply) }
        (self.begun, self.shown) = (false, false);
        for p in calls {
            let script = p["input"].get("script").map(pystr).unwrap_or_default();
            self.tally.calls.push(Call { id: s(&p["id"]).into(), step, script, wait: p["input"]["timeout_s"].clone(), cmd: "shell".into(), began: None, seconds: None, waits: false });
        }
    }
    /// An ID may come back in a later reply: the newest call that has it is meant.
    fn call(&mut self, id: &str) -> Option<&mut Call> { self.tally.calls.iter_mut().rev().find(|c| c.id == id) }
    fn action(&mut self, v: &V) {
        let Some(call) = self.call(s(&v["id"])) else { return };
        if v["state"] == "started" {
            (call.began, call.cmd) = (Some(Instant::now()), s(&v["cmd"]).into());
            let (event, script) = (shape(call), call.script.clone());
            self.now("Running");
            self.out.event("tool", event);
            if !self.asks { self.out.say(&script.trim_end().lines().enumerate().map(|(i, l)| format!("{}{l}", if i == 0 { "$ " } else { "  " })).collect::<Vec<_>>().join("\n"), Look::Plain) }
        } else if let Some(began) = call.began { call.seconds = Some(took(began)) }
    }
    fn results(&mut self, parts: &V) {
        for p in arr(parts).iter().filter(|p| p["type"] == "tool_result") {
            let (id, content) = (s(&p["tool_use_id"]).to_string(), pystr(&p["content"]));
            let Some(call) = self.call(&id) else { continue };
            let (ran, step, waits) = (call.ran(), call.step, call.waits);
            let seconds = call.seconds.filter(|_| ran);
            let (exit, output) = if ran && call.cmd == "shell" { outcome(&content) } else { (None, content.as_str()) };
            // A call whose turn never came is still shown with what the model was told about it.
            let asked = call.began.is_none().then(|| shape(call));
            let ok = !truthy(&p["is_error"]);
            if let Some(asked) = asked { self.out.event("tool", asked) }
            self.out.event("tool_result", json!({"step": step, "id": id, "ran": ran, "ok": ok, "exit": exit, "seconds": seconds, "output": output}));
            // The model is told only that it was interrupted. That it did not run is certain here.
            let output = if waits { "The VM did not start, so this did not run." } else { output };
            let (text, more) = if self.verbose { (output.trim_end().to_string(), 0) } else { short(output, LINES, CHARS) };
            self.out.say(&text, Look::Dim);
            let mut end = vec![];
            if more > 0 { end.push(format!("{more} more lines")) }
            if !ok { end.push(exit.map_or("failed".to_string(), |x| format!("exit {x}"))) }
            if !end.is_empty() { self.out.say(&format!("[{}]", end.join(", ")), if ok { Look::Dim } else { Look::Bad }) }
        }
    }
    fn usage(&mut self, e: &V) {
        let (one, u) = (Usage::of(e), &mut self.tally.usage);
        u.requests += 1; u.input += one.input; u.output += one.output; u.read += one.read; u.written += one.written;
        let mut event = used(e);
        let step = self.tally.steps;
        if let Some(o) = event.as_object_mut() {
            o.insert("step".into(), json!(step));
            o.insert("model".into(), e["model"].clone());
            if truthy(&e["helper"]) { o.insert("helper".into(), e["helper"].clone()); }
        }
        self.out.event("usage", event);
    }
}
fn took(since: Instant) -> f64 { (since.elapsed().as_secs_f64() * 1000.0).round() / 1000.0 }
fn shape(c: &Call) -> V {
    let mut v = json!({"step": c.step, "id": c.id, "name": c.cmd, "script": c.script});
    if !c.wait.is_null() { v["timeout_s"] = c.wait.clone() }
    v
}
/// "Exit 1 [strict]\noutput" as turn::dispatch writes it: the exit code, and the output.
pub fn outcome(content: &str) -> (Option<i64>, &str) {
    let (head, rest) = content.split_once('\n').unwrap_or((content, ""));
    match head.strip_prefix("Exit ").and_then(|h| h.split(' ').next()).and_then(|n| n.parse().ok()) { Some(code) => (Some(code), rest), None => (None, content) }
}

/// The engine's window, where there is none: it hears every message, and draws nothing.
pub struct Screen(pub Rc<RefCell<Feed>>);
impl Screen { fn note(&self, t: &str) { let mut f = self.0.borrow_mut(); if !f.echo && !t.trim().is_empty() { f.said.push(t.trim().into()) } } }
impl View for Screen {
    fn write(&mut self, t: &str, _: &[&'static str]) { self.note(t) }
    fn info(&mut self, _: &str, t: &str) { self.note(t) }
    fn error(&mut self, t: &str) { self.note(t) }
    fn open(&mut self, dialog: Dialog) {
        match dialog {
            Dialog::Original { folder, src } => self.0.borrow_mut().original = Some((folder, src)),
            // Nothing this program calls asks for another one. If something does, it is refused, never answered.
            Dialog::Keys(name) => self.note(&format!("{} is not set up.", name.unwrap_or("The model".into()))),
            _ => self.note("This needs the Baryframe window."),
        }
    }
    fn destroy(&mut self) { self.0.borrow_mut().gone = true }
    fn message(&mut self, _: Option<&Path>, msg: &Msg) { self.0.borrow_mut().hear(msg) }
    /// Timers fire only where they are asked for, never beside another turn.
    fn scheduling_blocked(&self) -> bool { true }
    fn input(&self) -> String { String::new() }
    fn call_start(&mut self, _: crate::deskui::Call) {}
    fn call_result(&mut self, _: &str, _: &str, _: &str, _: bool, _: bool) {}
    fn clear(&mut self) {} fn clear_input(&mut self) {} fn status(&mut self, _: &str) {} fn meter(&mut self, _: &str) {} fn vm(&mut self, _: &str) {}
    fn title(&mut self, _: &str) {} fn projects(&mut self, _: &[String], _: Option<usize>) {} fn chats(&mut self, _: &[String], _: Option<usize>) {}
    fn face(&mut self, _: bool, _: bool) {} fn models(&mut self, _: &[String], _: &str) {} fn effort(&mut self, _: &[String], _: &str, _: bool) {}
    fn tools(&mut self, _: bool) {} fn font(&mut self, _: i64) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::out::tests::pair;
    fn all(text: &str) -> Vec<V> { text.lines().map(|l| { let mut v: V = serde_json::from_str(l).unwrap(); v.as_object_mut().unwrap().shift_remove("at"); v }).collect() }
    fn ev(v: V) -> Msg { Msg::Event(v) }
    /// The messages of one step with two calls, as turn::run sends them.
    fn step() -> Vec<Msg> {
        let call = |id: &str, script: &str| json!({"type": "tool_use", "id": id, "name": "shell", "input": {"script": script}});
        let act = |id: &str, state: &str| ev(json!({"kind": "action", "value": {"id": id, "cmd": "shell", "state": state, "at": "", "sha256": ""}}));
        vec![Msg::Status("Thinking".into()), Msg::Begin, Msg::Delta("Loo".into()), Msg::Delta("king".into()),
            ev(json!({"kind": "usage", "value": {"input_tokens": 10, "output_tokens": 5, "cache_creation_input_tokens": 3, "cache_read_input_tokens": 100}, "model": "m"})),
            ev(json!({"kind": "message", "value": {"role": "assistant", "content": [{"type": "text", "text": "Looking"}, call("a", "ls"), call("b", "false")]}, "model": "m"})),
            act("a", "started"), Msg::Vm("p".into(), "Booting private VM".into()), Msg::Vm("p".into(), "VM ready".into()), act("a", "done"), act("b", "started"), act("b", "done"),
            ev(json!({"kind": "message", "value": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a", "content": "Exit 0\none\ntwo\n", "is_error": false},
                {"type": "tool_result", "tool_use_id": "b", "content": "Exit 1 [strict]\n", "is_error": true}, {"type": "text", "text": "[Meter]"}]}}))]
    }

    #[test]
    fn a_step_is_told_as_events_in_the_order_it_happened() {
        let (out, main, side) = pair(true, false, false);
        let mut f = Feed::new(out, true, false);
        for m in step() { f.hear(&m) }
        let got = all(&main.read());
        let kinds: Vec<&str> = got.iter().map(|e| s(&e["type"])).collect();
        assert_eq!(kinds, ["step", "text", "text", "usage", "message", "tool", "vm", "vm", "tool", "tool_result", "tool_result"]);
        assert_eq!(got[3], json!({"type": "usage", "input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 100, "cache_write_tokens": 3, "partial": false, "step": 1, "model": "m"}));
        assert_eq!(got[5], json!({"type": "tool", "step": 1, "id": "a", "name": "shell", "script": "ls"}));
        assert_eq!((&got[9]["exit"], &got[9]["ok"], &got[9]["ran"], &got[9]["output"]), (&json!(0), &json!(true), &json!(true), &json!("one\ntwo\n")));
        assert_eq!((&got[10]["exit"], &got[10]["ok"], &got[10]["output"]), (&json!(1), &json!(false), &json!("")));
        assert!(got[9]["seconds"].is_f64() && f.booted && side.read().is_empty());
        assert_eq!((f.tally.steps, f.tally.calls.len(), f.tally.text.as_str()), (1, 2, "Looking"));
        assert_eq!(f.tally.usage, Usage { requests: 1, input: 10, output: 5, read: 100, written: 3, partial: false });
    }
    #[test]
    fn a_person_sees_the_same_step_as_text() {
        let (out, main, side) = pair(false, false, false);
        let mut f = Feed::new(out, false, false);
        for m in step() { f.hear(&m) }
        assert_eq!((main.read().as_str(), side.read().as_str()), ("", "Looking\n$ ls\nStarting the private VM\n$ false\none\ntwo\n[exit 1]\n"));
    }
    #[test]
    fn a_call_that_never_ran_and_a_host_command_are_told_as_such() {
        let (out, main, _) = pair(true, false, false);
        let mut f = Feed::new(out, false, false);
        let call = |id: &str, script: &str| json!({"type": "tool_use", "id": id, "name": "shell", "input": {"script": script, "timeout_s": 5}});
        f.hear(&Msg::Begin);
        f.hear(&ev(json!({"kind": "message", "value": {"role": "assistant", "content": [call("a", "fh status"), call("b", "ls")]}})));
        f.hear(&ev(json!({"kind": "action", "value": {"id": "a", "cmd": "fh", "state": "started"}})));
        f.hear(&ev(json!({"kind": "action", "value": {"id": "a", "cmd": "fh", "state": "done"}})));
        f.hear(&ev(json!({"kind": "message", "value": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a", "content": "Exit 3 is only text here", "is_error": false},
            {"type": "tool_result", "tool_use_id": "b", "content": "Interrupted before execution started", "is_error": true}]}})));
        f.hear(&ev(json!({"kind": "message", "internal": true, "value": {"role": "user", "content": [{"type": "text", "text": "[Notice] x"}]}})));
        f.hear(&ev(json!({"kind": "memory", "value": "memo", "source": "m", "meta": {"why": "context limit"}})));
        let got = all(&main.read());
        assert_eq!((&got[1]["name"], &got[1]["timeout_s"]), (&json!("fh"), &json!(5)));
        assert_eq!((&got[2]["exit"], &got[2]["output"], &got[2]["ran"]), (&V::Null, &json!("Exit 3 is only text here"), &json!(true)));
        assert_eq!((s(&got[3]["type"]), s(&got[3]["id"])), ("tool", "b"));
        assert_eq!((&got[4]["ran"], &got[4]["ok"], &got[4]["exit"]), (&json!(false), &json!(false), &V::Null));
        assert_eq!(got[5], json!({"type": "notice", "to": "model", "text": "[Notice] x"}));
        assert_eq!(got[6], json!({"type": "handoff", "source": "m", "why": "context limit", "chars": 4}));
    }
    #[test]
    fn rejected_reboot_preserves_an_earlier_ready_vm_only_this_turn() {
        let (out, _, _) = pair(true, false, false);
        let mut f = Feed::new(out, false, false);
        f.vm("Booting private VM");
        f.reject_unready_boot();
        assert!(!f.booted && f.unready());
        f.unbooted();
        f.vm("Booting private VM");
        f.vm("VM ready");
        f.vm("Booting private VM");
        f.reject_unready_boot();
        assert!(f.booted && f.unready());
        // The next turn must not inherit the earlier ready status.
        f.unbooted();
        f.vm("Booting private VM");
        f.reject_unready_boot();
        assert!(!f.booted && f.unready());
    }
    /// A command that a VM was started for has not run if the VM never got ready. One that ran in it before has.
    #[test]
    fn a_command_in_a_vm_that_did_not_start_never_ran() {
        let (out, main, _) = pair(true, false, false);
        let (plain, _, side) = pair(false, false, false);
        let (mut f, mut person) = (Feed::new(out, false, false), Feed::new(plain, false, false));
        let (begun, over) = (|id: &str| ev(json!({"kind": "action", "value": {"id": id, "cmd": "shell", "state": "started"}})), |id: &str| ev(json!({"kind": "action", "value": {"id": id, "cmd": "shell", "state": "done"}})));
        let vm = |t: &str| Msg::Vm("p".into(), t.into());
        let call = |id: &str| json!({"type": "tool_use", "id": id, "name": "shell", "input": {"script": "ls"}});
        let told = |id: &str, t: &str| json!({"type": "tool_result", "tool_use_id": id, "content": t, "is_error": t.starts_with("Int")});
        let mut both = |all: Vec<Msg>| { for m in &all { f.hear(m); person.hear(m) } (f.unready(), person.unready()) };
        both(vec![Msg::Begin, ev(json!({"kind": "message", "value": {"role": "assistant", "content": [call("a"), call("b"), call("c")]}}))]);
        assert_eq!(both(vec![begun("a"), vm("Booting private VM"), vm("VM ready"), over("a")]), (false, false));
        // It ended meanwhile, and does not start again.
        assert_eq!(both(vec![begun("b"), vm("Booting private VM"), over("b")]), (true, true));
        both(vec![ev(json!({"kind": "message", "value": {"role": "user", "content": [told("a", "Exit 0\none\n"), told("b", "Interrupted while running."), told("c", "Interrupted before execution started")]}}))]);
        assert_eq!(side.read(), "$ ls\nStarting the private VM\n$ ls\nStarting the private VM\none\nThe VM did not start, so this did not run.\n[failed]\nInterrupted before execution started\n[failed]\n");
        let got: Vec<V> = all(&main.read()).into_iter().filter(|e| e["type"] == "tool" || e["type"] == "tool_result").collect();
        let seen: Vec<(&str, &str, bool)> = got.iter().map(|e| (s(&e["type"]), s(&e["id"]), e["ran"] == true)).collect();
        assert_eq!(seen, [("tool", "a", false), ("tool", "b", false), ("tool_result", "a", true), ("tool_result", "b", false), ("tool", "c", false), ("tool_result", "c", false)]);
        assert!(got[2]["seconds"].is_f64() && got[3]["seconds"].is_null() && got[3]["exit"].is_null() && got[3]["output"] == "Interrupted while running.");
        assert_eq!(f.tally.calls.iter().filter(|c| c.ran()).count(), 1);
    }
    #[test]
    fn numbers_that_are_not_whole_are_called_partial() {
        let said = |role: &str, more: V| { let mut e = json!({"kind": "message", "value": {"role": role, "content": [{"type": "text", "text": "x"}]}}); e.as_object_mut().unwrap().extend(more.as_object().unwrap().clone()); e };
        let (human, reply, note) = (said("user", json!({"human": true})), said("assistant", json!({})), said("user", json!({"internal": true})));
        let used = json!({"kind": "usage", "value": {"input_tokens": 1}, "model": "m"});
        let result = |t: &str| json!({"kind": "message", "value": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a", "content": t}]}});
        let ended = |why: &str| json!({"kind": "ended", "value": why});
        let over = json!({"kind": "elapsed", "value": 1.0});
        let whole = [&human, &used, &reply, &result("Exit 0\n"), &used, &reply, &over].map(V::clone);
        assert!(!unreported(&whole) && !unreported(&[]));
        // What the engine says between turns asks for nothing.
        assert!(!unreported(&[&whole[..], &[note.clone()], &whole[..]].concat()));
        for (events, want, why) in [(vec![human.clone(), ended("Stopped."), over.clone()], true, "stopped while the model was asked"), (vec![human.clone(), used.clone(), reply.clone(), result("Interrupted while running. Action started"), ended("Stopped."), over.clone()], false, "stopped in a command"),
            (vec![human.clone(), ended("Anthropic 400 · No."), over.clone()], false, "refused"), (vec![human.clone(), reply.clone(), over.clone()], true, "a reply without numbers"), (vec![human.clone(), human.clone(), used.clone(), reply.clone(), over.clone()], true, "ended with its program"),
            (vec![human.clone(), json!({"kind": "usage", "value": {"input_tokens": 1}, "model": "m", "partial": true}), ended("Stopped."), over.clone()], true, "counted as far as it was told")] {
            assert_eq!(unreported(&events), want, "{why}");
        }
        // Only who saw the reply begin knows that a broken connection had cost something.
        for (begun, want) in [(false, false), (true, true)] {
            let mut f = Feed::new(pair(true, false, false).0, false, false);
            f.hear(&ev(human.clone())); f.hear(&Msg::Begin);
            if begun { f.hear(&Msg::Delta("Hal".into())) }
            f.hear(&ev(ended("The stream ended early.")));
            assert_eq!(f.tally.usage.partial, want);
            f.fresh();
            assert!(!f.tally.usage.partial);
        }
    }
    #[test]
    fn what_the_window_would_show_is_kept_once() {
        let (out, _, _) = pair(true, false, false);
        let feed = Rc::new(RefCell::new(Feed::new(out, false, false)));
        let mut v = Screen(feed.clone());
        v.write("Add a key first.\n", &["err"]);
        // App::poll writes every notice it takes from the queue as well.
        v.message(None, &Msg::Notice("Copied 3 files into the VM.".into()));
        v.write("Copied 3 files into the VM.\n", &["info"]);
        v.message(None, &Msg::Error("Boot failed.".into()));
        v.write("\nBoot failed.\n", &["err"]);
        v.message(None, &Msg::Done);
        v.write("Removed evidence set a.\n", &["info"]);
        v.open(Dialog::Settings(String::new()));
        let mut f = feed.borrow_mut();
        assert_eq!(f.said, ["Add a key first.", "Removed evidence set a.", "This needs the Baryframe window."]);
        assert_eq!((f.tally.notices.as_slice(), f.tally.error.as_deref()), (&["Copied 3 files into the VM.".to_string()][..], Some("Boot failed.")));
        f.hear(&Msg::Notice("Stopped.".into()));
        assert!(f.tally.stopped && f.tally.notices.len() == 1);
        f.fresh();
        assert!(f.said.is_empty() && f.tally.error.is_none() && !f.tally.stopped);
    }
}
