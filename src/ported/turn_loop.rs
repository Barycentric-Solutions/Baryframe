//! The model loop from session.py, driven by a scripted Client that gives prepared replies and keeps what it was sent.
use super::*;
use std::{collections::VecDeque, path::PathBuf, sync::{Arc, Mutex}};

const MODEL: &str = "claude-sonnet-5-5";
const MEMO: &str = "## Verified\n- echo one ran and printed its line.\n## Inherited\n- Finish the task the owner set, then report.";
const MARK: &str = "FOREIGN_MARK";
const RULING: &str = "RULING: never touch the prod branch.";
const BRIEF: &str = "BRIEF: ship report.md with a checksum.";
const KEPT_WORDS: &str = "[Notice] The handoff in memory was not used and FreeHand could not write one in its place, so the earlier context is all still here. Carry on. To hand off later, put a complete handoff in the memory field of a shell call: requirements, decisions, verified state, files and next action.";
const CUT_CALL: &str = "[Notice] Your last reply reached the output limit (16,384 tokens, reasoning included) partway through a shell call, so no command in that reply ran. Send the call again in a shorter reply. Write a large file in several smaller calls.";
const SPENT: &str = "[Notice] Your last reply reached the output limit (16,384 tokens, reasoning included) before any text or shell call. Nothing ran. Think more briefly, then take one small step.";
const REFUSED: &str = "[Notice] Your last reply held a shell call that FreeHand could not accept, so no command in that reply ran. Call shell with one JSON object that has a string \"script\", then send the call again. If you were handing off, \"memory\" goes in that same object and \"script\" can be any short command.";
const INCOMPLETE: &str = "Incomplete handoff. Previous context preserved.";

type Answer = Result<(Vec<V>, V, String)>;
type Reply = Box<dyn FnOnce() -> Answer + Send>;

fn usage(i: u64, o: u64) -> V { json!({"input_tokens": i, "output_tokens": o}) }
fn call(id: &str, script: &str) -> V { json!({"type": "tool_use", "id": id, "name": "shell", "input": {"script": script}}) }
fn memo(id: &str, script: &str, memory: &str) -> V { json!({"type": "tool_use", "id": id, "name": "shell", "input": {"script": script, "memory": memory}}) }
fn reply(parts: Vec<V>, u: V, reason: &str) -> Reply { let a: Answer = Ok((parts, u, reason.into())); Box::new(move || a) }
fn says(t: &str) -> Reply { reply(vec![text(t)], usage(100, 20), "end_turn") }
fn runs(parts: Vec<V>) -> Reply { reply(parts, usage(100, 20), "tool_use") }
/// A reply stopped by the output limit. Empty text is a reply that wrote nothing at all.
fn cut_off(t: &str) -> Reply { reply(if t.is_empty() { vec![] } else { vec![text(t)] }, usage(100, 8192), "max_tokens") }
fn fails(e: Fail) -> Reply { Box::new(move || Err(e)) }

struct Sent { model: String, messages: Vec<V>, summary: bool }
fn strings(v: &V, out: &mut Vec<String>) {
    match v {
        V::String(t) if !t.is_empty() => out.push(t.clone()),
        V::Array(a) => a.iter().for_each(|x| strings(x, out)),
        V::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}
impl Sent {
    /// Every string in the request, one per line: what the model would read.
    fn said(&self) -> String { let mut out = vec![]; self.messages.iter().for_each(|m| strings(m, &mut out)); out.join("\n") }
    fn blocks(&self, kind: &str) -> Vec<V> { self.messages.iter().flat_map(|m| arr(&m["content"])).filter(|b| b["type"] == kind).cloned().collect() }
    fn calls(&self) -> Vec<String> { self.blocks("tool_use").iter().map(|b| s(&b["id"]).to_string()).collect() }
    fn results(&self) -> Vec<(String, String)> { self.blocks("tool_result").iter().map(|b| (s(&b["tool_use_id"]).to_string(), s(&b["content"]).to_string())).collect() }
}

struct Script {
    stop: Stop, replies: VecDeque<Reply>, sent: Vec<Sent>, limit: u64, cap: Option<u64>, writer: Option<String>,
    wider: Option<u64>, rooms: Vec<String>, partial: Option<V>,
}
impl Script {
    fn new(replies: Vec<Reply>) -> Script {
        Script { stop: Stop::new(), replies: replies.into(), sent: vec![], limit: 300_000, cap: Some(16384), writer: None, wider: None, rooms: vec![], partial: None }
    }
    fn left(&self) -> usize { self.replies.len() }
}
impl Client for Script {
    fn stop(&self) -> Stop { self.stop.clone() }
    fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Answer {
        self.sent.push(Sent { model: model.into(), messages: messages.to_vec(), summary });
        let Some(next) = self.replies.pop_front() else { return err("The script ran out.") };
        let answer = next();
        if let (false, Ok((parts, _, _))) = (summary, &answer) {
            for p in parts { if p["type"] == "text" { emit(s(&p["text"])) } }
        }
        answer
    }
    fn limit(&self) -> u64 { self.limit }
    fn writer(&self, model: &str) -> String { self.writer.clone().unwrap_or_else(|| model.into()) }
    fn max_output(&self) -> Option<u64> { self.cap }
    fn roomy(&mut self, writer: &str) -> Option<u64> { self.rooms.push(format!("roomy {writer}")); self.wider }
    fn unroomy(&mut self) { self.rooms.push("unroomy".into()) }
    fn take_partial_usage(&mut self) -> Option<V> { self.partial.take() }
}

struct Dir(PathBuf);
impl Drop for Dir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

/// One chat on disk, with what was run and what the desktop was shown.
struct Chat { _dir: Dir, path: PathBuf, sess: Shared, ran: Arc<Mutex<Vec<String>>>, status: Arc<Mutex<Vec<String>>>, deltas: Arc<Mutex<String>> }
struct Opts { steps: u32, compact: bool, mode: &'static str }
impl Default for Opts { fn default() -> Opts { Opts { steps: 8, compact: true, mode: "normal" } } }

impl Chat {
    fn new() -> Chat {
        let dir = Dir(std::env::temp_dir().join(format!("bf-turn-{}", token_hex(9))));
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("chat.jsonl");
        let (status, deltas) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(String::new())));
        let (st, de) = (status.clone(), deltas.clone());
        let emit: Emit = Arc::new(move |e| match e { Ev::Status(x) => st.lock().unwrap().push(x), Ev::Delta(x) => de.lock().unwrap().push_str(&x), _ => {} });
        let sess = Arc::new(Mutex::new(Session::open(&path, emit).unwrap()));
        Chat { _dir: dir, path, sess, ran: Arc::default(), status, deltas }
    }
    fn with<T>(&self, f: impl FnOnce(&mut Session) -> T) -> T { f(&mut self.sess.lock().unwrap()) }
    /// The desktop closed and opened the chat again.
    fn restart(&self) { let fresh = Session::open(&self.path, quiet()).unwrap(); *self.sess.lock().unwrap() = fresh; }
    fn go_with(&self, client: &mut Script, prompt: &str, o: Opts, execute: Box<Execute<'static>>, actions: Actions<'static>) -> Result<()> {
        run(&self.sess, client, Run { model: MODEL.into(), prompt: prompt.into(), steps: o.steps, wait: 60, mode: o.mode.into(), session_compact: o.compact,
            scheduled: None, mark: V::Null, execute, actions })
    }
    fn go(&self, client: &mut Script, prompt: &str, o: Opts) -> Result<()> {
        let ran = self.ran.clone();
        self.go_with(client, prompt, o, Box::new(move |script: &str, _: u64, _: &Stop| { ran.lock().unwrap().push(script.to_string()); Ok(("ran".to_string(), 0)) }), vec![])
    }
    fn play(&self, client: &mut Script) -> Result<()> { self.go(client, "Do the task.", Opts::default()) }
    fn ran(&self) -> Vec<String> { self.ran.lock().unwrap().clone() }
    fn ledger(&self) -> String { std::fs::read_to_string(&self.path).unwrap() }
    fn events(&self) -> Vec<V> { self.ledger().lines().map(|l| serde_json::from_str(l).unwrap()).collect() }
    fn of(&self, kind: &str) -> Vec<V> { self.events().into_iter().filter(|e| e["kind"] == kind).collect() }
    fn notes(&self) -> Vec<String> { self.of("message").iter().filter(|e| e["internal"] == true).map(|e| words(&e["value"]["content"])).collect() }
    fn ended(&self) -> Vec<String> { self.of("ended").iter().map(|e| s(&e["value"]).to_string()).collect() }
    fn memories(&self) -> Vec<(String, String, String)> {
        self.of("memory").iter().map(|e| (s(&e["source"]).to_string(), s(&e["value"]).to_string(), s(&e["meta"]["why"]).to_string())).collect()
    }
    fn messages(&self) -> Vec<V> { self.with(|x| x.messages.clone()) }
    /// The conversation as a model would be sent it again, reloaded from disk.
    fn shape(&self) -> Vec<(String, String)> {
        let mut out = vec![];
        for m in &Session::open(&self.path, quiet()).unwrap().messages {
            for b in arr(&m["content"]) {
                out.push(match s(&b["type"]) {
                    "text" => (s(&m["role"]).to_string(), s(&b["text"]).to_string()),
                    "tool_use" => ("call".into(), s(&b["input"]["script"]).to_string()),
                    _ => ("result".into(), s(&b["content"]).to_string()),
                });
            }
        }
        out
    }
    fn has(&self, who: &str, what: &str) -> bool { self.shape().iter().any(|(a, b)| a == who && b == what) }
    /// test_matrix.py's owner(): a pinned ruling and an active brief.
    fn owner(&self) {
        self.with(|x| {
            x.message("user", vec![text(RULING)], json!({"human": true})).unwrap();
            x.pin(None, true).unwrap();
            x.set_brief(BRIEF).unwrap();
        })
    }
    fn say(&self, t: &str) { self.with(|x| x.message("user", vec![text(t)], json!({"human": true})).unwrap()) }
    fn answer(&self, t: &str) { self.with(|x| x.message("assistant", vec![text(t)], json!({"model": MODEL})).unwrap()) }
}

fn rows(list: &[(&str, &str)]) -> Vec<(String, String)> { list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() }
fn actions_of(chat: &Chat) -> Vec<(String, String, String)> {
    chat.of("action").iter().map(|e| (s(&e["value"]["id"]).to_string(), s(&e["value"]["cmd"]).to_string(), s(&e["value"]["state"]).to_string())).collect()
}

/// test_matrix.py::test_two_calls_run_in_order
#[test]
fn test_two_calls_run_in_order() {
    let chat = Chat::new();
    let mut client = Script::new(vec![runs(vec![call("a", "echo first"), call("b", "echo second")]), says("Both ran.")]);
    chat.play(&mut client).unwrap();
    assert_eq!(chat.ran(), ["echo first", "echo second"]);
    assert_eq!(client.sent[1].results(), rows(&[("a", "Exit 0\nran"), ("b", "Exit 0\nran")]));
}

/// test_matrix.py::test_a_call_in_a_cut_reply_never_runs
/// A route drops such a call itself and says cut_call; the loop drops it again should a route not.
#[test]
fn test_a_call_in_a_cut_reply_never_runs() {
    for (reason, dropped_here) in [("cut_call", false), ("max_tokens", true)] {
        let mut parts = vec![text("Writing the file.")];
        if dropped_here { parts.push(call("c1", &format!("echo {MARK}"))) }
        let chat = Chat::new();
        let mut client = Script::new(vec![reply(parts, usage(100, 20), reason), runs(vec![call("c2", "echo ok")]), says("Done.")]);
        chat.play(&mut client).unwrap();
        assert_eq!((chat.ran(), client.left()), (vec!["echo ok".to_string()], 0), "{reason}");
        assert!(!chat.ledger().contains(MARK), "{reason}");
        assert_eq!(chat.notes(), [CUT_CALL], "{reason}");
        assert_eq!(chat.of("stripped").len(), dropped_here as usize, "{reason}");
    }
    // The same for a reply refused as malformed, or cut by the context window (which is handed off first).
    for reason in ["malformed", "overflow"] {
        let chat = Chat::new();
        let mut replies = vec![reply(vec![call("c1", &format!("echo {MARK}"))], usage(9000, 20), reason)];
        if reason == "overflow" { replies.push(says(MEMO)) }
        replies.push(says("Done."));
        let mut client = Script::new(replies);
        chat.play(&mut client).unwrap();
        assert_eq!((chat.ran().len(), client.left()), (0, 0), "{reason}");
        assert!(!chat.ledger().contains(MARK), "{reason}");
    }
}

/// test_matrix.py::test_a_reply_that_spends_its_budget_before_writing
#[test]
fn test_a_reply_that_spends_its_budget_before_writing() {
    let chat = Chat::new();
    let mut client = Script::new(vec![cut_off(""), runs(vec![call("c1", "echo ok")]), says("Done.")]);
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo ok".to_string()], 0));
    assert_eq!(chat.notes(), [SPENT]);
    // A client that keeps its own budget gets no number.
    let chat = Chat::new();
    let mut client = Script::new(vec![cut_off(""), says("Done.")]);
    client.cap = None;
    chat.play(&mut client).unwrap();
    assert_eq!(chat.notes(), ["[Notice] Your last reply reached the output limit before any text or shell call. Nothing ran. Think more briefly, then take one small step."]);
}

/// test_matrix.py::test_cut_text_is_continued_not_counted_as_a_fault
#[test]
fn test_cut_text_is_continued_not_counted_as_a_fault() {
    let chat = Chat::new();
    let mut client = Script::new(vec![cut_off("Part one,"), cut_off("part two,"), cut_off("part three,"), says("and the end.")]);
    chat.play(&mut client).unwrap();
    assert_eq!(client.left(), 0);
    let said: Vec<String> = chat.shape().into_iter().filter(|(a, _)| a == "assistant").map(|(_, t)| t).collect();
    assert_eq!(said, ["Part one,", "part two,", "part three,", "and the end."]);
    assert_eq!(chat.notes(), ["Continue from where your reply was cut."; 3]);
}

/// test_matrix.py::test_three_unusable_replies_stop_the_turn
#[test]
fn test_three_unusable_replies_stop_the_turn() {
    let bad = || reply(vec![], usage(100, 20), "malformed");
    let chat = Chat::new();
    let mut client = Script::new(vec![bad(), bad(), bad(), says("never asked for")]);
    let error = chat.play(&mut client).unwrap_err().msg();
    assert_eq!(error, "The model sent 3 replies in a row with a shell call FreeHand could not accept. No command in them ran. /stripped lists what was dropped. Send “continue” to try again, or choose another model.");
    assert_eq!((chat.ran().len(), client.left()), (0, 1));
    assert_eq!(chat.ended(), [error.clone()]);
    assert!(!dumps(&V::Array(Session::open(&chat.path, quiet()).unwrap().messages)).contains(&error));
    assert_eq!(chat.notes(), [REFUSED, REFUSED]);

    let chat = Chat::new();
    let mut client = Script::new(vec![cut_off(""), cut_off(""), cut_off("")]);
    let error = chat.play(&mut client).unwrap_err().msg();
    assert_eq!(error, "The model reached its output limit (16,384 tokens, reasoning included) 3 times in a row without finishing a step. Raise max_output in Settings, lower the effort, or choose a model that can write more. Send “continue” to try again.");
    assert!(chat.ran().is_empty());
}

/// test_matrix.py::test_a_finished_step_clears_the_fault_count
#[test]
fn test_a_finished_step_clears_the_fault_count() {
    let bad = || reply(vec![], usage(100, 20), "malformed");
    let chat = Chat::new();
    let mut client = Script::new(vec![bad(), bad(), runs(vec![call("a", "echo a")]), bad(), bad(), runs(vec![call("b", "echo b")]), says("Done.")]);
    chat.go(&mut client, "Do the task.", Opts { steps: 9, ..Opts::default() }).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo a".to_string(), "echo b".to_string()], 0));
}

/// test_matrix.py::test_resume_never_replays_an_unconfirmed_action
#[test]
fn test_resume_never_replays_an_unconfirmed_action() {
    for (state, expected) in [(None, "Interrupted before execution started (never ran)"), (Some("started"), "side effects unconfirmed"), (Some("done"), "Completed before interruption")] {
        let chat = Chat::new();
        chat.with(|x| {
            x.message("user", vec![text("Deploy it.")], json!({"human": true})).unwrap();
            x.message("assistant", vec![text("Deploying."), call("r1", &format!("echo {MARK}"))], json!({"model": MODEL})).unwrap();
            if state.is_some() { x.action("r1", "shell", "started", &"0".repeat(16)).unwrap() }
            if state == Some("done") { x.action("r1", "shell", "done", &"0".repeat(16)).unwrap() }
        });
        chat.restart();
        assert!(s(&chat.messages().last().unwrap()["content"][0]["content"]).contains(expected), "{state:?}");
        let mut client = Script::new(vec![says("State checked. Nothing to redo.")]);
        chat.go(&mut client, "continue", Opts { steps: 4, ..Opts::default() }).unwrap();
        assert_eq!((chat.ran().len(), client.left()), (0, 0));
        // The call is sent once, with the note that answers it.
        let first = &client.sent[0];
        assert_eq!(first.calls(), ["r1"]);
        let results = first.results();
        assert_eq!((results.len(), results[0].0.as_str()), (1, "r1"));
        assert!(results[0].1.contains(expected));
        assert!(results[0].1.contains(if state.is_some() { "Do not blindly replay" } else { "Check project state" }), "{}", results[0].1);
        assert_eq!(Session::open(&chat.path, quiet()).unwrap().messages.last().unwrap()["content"], json!([text("State checked. Nothing to redo.")]));
    }
}

/// test_matrix.py::test_session_written_handoff_keeps_brief_and_pins_verbatim
#[test]
fn test_session_written_handoff_keeps_brief_and_pins_verbatim() {
    let chat = Chat::new();
    chat.owner();
    let mut client = Script::new(vec![runs(vec![text("Handing off."), memo("c1", "echo one", MEMO)]), says("Done.")]);
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string()], 0));
    assert_eq!(chat.memories(), [("assistant".to_string(), MEMO.to_string(), "model handoff".to_string())]);
    let after = client.sent[1].said();
    for kept in [RULING, BRIEF, "Do the task.", "Exit 0"] { assert!(after.contains(kept), "{kept}") }
    assert!(!after.contains("Handing off."));
    assert!(client.sent[1].calls().is_empty());
}

/// test_matrix.py::test_project_opt_out_writes_the_handoff_itself
#[test]
fn test_project_opt_out_writes_the_handoff_itself() {
    let chat = Chat::new();
    chat.owner();
    let written = MEMO.replace("echo one", "the summary");
    let mut client = Script::new(vec![runs(vec![memo("c1", "echo one", MEMO)]), says(&written), says("Done.")]);
    chat.go(&mut client, "Do the task.", Opts { compact: false, ..Opts::default() }).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string()], 0));
    assert_eq!(chat.memories(), [(MODEL.to_string(), written.clone(), "auto fallback (session compaction off)".to_string())]);
}

/// test_matrix.py::test_invalid_handoff_falls_back_within_the_summary_budget (the loop's part; the budget is the route's)
#[test]
fn test_invalid_handoff_falls_back_within_the_summary_budget() {
    let chat = Chat::new();
    chat.owner();
    let mut client = Script::new(vec![runs(vec![memo("c1", "echo one", "ok")]), says(MEMO), says("Done.")]);
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string()], 0));
    assert_eq!(chat.memories(), [(MODEL.to_string(), MEMO.to_string(), "auto fallback (invalid model handoff)".to_string())]);
    let writer = &client.sent[1];
    assert!(writer.summary && !client.sent[0].summary && !client.sent[2].summary);
    assert_eq!((writer.model.as_str(), writer.messages.len()), (MODEL, 1));
    let asked = s(&writer.messages[0]["content"][0]["text"]);
    assert!(asked.starts_with(&format!("{HANDOFF}\n<transcript>\n[{{\"role\":\"user\",\"content\":[")), "{asked}");
    assert!(asked.ends_with(&format!("\n</transcript>\n{HANDOFF}")));
    assert!(client.sent[2].said().contains(RULING));
    assert_eq!(*chat.status.lock().unwrap(), ["Thinking", "Running Bash", &format!("Writing memory · {MODEL}"), "Thinking"]);
}

/// test_matrix.py::test_handoff_cut_short_gets_one_tighter_try
#[test]
fn test_handoff_cut_short_gets_one_tighter_try() {
    const WRITER: &str = "claude-haiku-5-5";
    let chat = Chat::new();
    chat.owner();
    let mut client = Script::new(vec![runs(vec![memo("c1", "echo one", "ok")]), reply(vec![text("## Verified\n- echo")], usage(900, 8192), "max_tokens"),
        reply(vec![text(MEMO)], usage(900, 300), "end_turn"), says("Done.")]);
    client.writer = Some(WRITER.into());
    client.wider = Some(16384);
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string()], 0));
    assert_eq!(chat.memories().iter().map(|m| (m.0.clone(), m.1.clone())).collect::<Vec<_>>(), [(WRITER.to_string(), MEMO.to_string())]);
    let (first, second) = (client.sent[1].said(), client.sent[2].said());
    assert!(second.contains("at most 700 words") && !first.contains("at most 700 words"));
    assert!(second.contains(" Your whole reply, reasoning included, must fit in 16,384 tokens."));
    assert_eq!((client.sent[1].model.as_str(), client.sent[2].model.as_str()), (WRITER, WRITER));
    assert_eq!(client.rooms, [format!("roomy {WRITER}"), "unroomy".to_string()]);
    // What the failed try cost is on the books, and is not counted as this chat's context.
    let failed: Vec<(u64, String)> = chat.of("usage").iter().filter(|e| e["helper"] == "handoff")
        .map(|e| (e["value"]["output_tokens"].as_u64().unwrap(), s(&e["model"]).to_string())).collect();
    assert_eq!(failed, [(8192, WRITER.to_string())]);
    let status = chat.status.lock().unwrap().clone();
    assert!(status.contains(&format!("Writing memory · {WRITER}")) && status.contains(&format!("Writing memory again · {WRITER}")), "{status:?}");
}

/// test_matrix.py::test_handoff_cut_short_gets_one_tighter_try (session.py: a Stop between the two tries ends it there)
#[test]
fn test_handoff_cut_short_and_stopped_is_not_tried_again() {
    let chat = Chat::new();
    let mut client = Script::new(vec![runs(vec![memo("c1", "echo one", "ok")]), says(MEMO)]);
    let stop = client.stop.clone();
    client.replies.insert(1, Box::new(move || { stop.set(); Ok((vec![text("half")], usage(900, 8192), "max_tokens".into())) }));
    assert_eq!(chat.play(&mut client).unwrap_err(), Fail::Stopped);
    assert_eq!((client.sent.len(), client.left()), (2, 1));
    assert_eq!(chat.ended(), ["Stopped."]);
    assert!(chat.memories().is_empty());
}

/// test_matrix.py::test_handoff_that_fails_twice_keeps_the_context_and_the_turn
#[test]
fn test_handoff_that_fails_twice_keeps_the_context_and_the_turn() {
    let chat = Chat::new();
    chat.owner();
    let mut client = Script::new(vec![runs(vec![memo("c1", "echo one", "ok")]), cut_off(""), cut_off("half"), says("Done.")]);
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string()], 0));
    assert!(chat.memories().is_empty());
    assert_eq!(chat.notes(), [KEPT_WORDS]);
    assert_eq!(chat.of("usage").iter().filter(|e| e["helper"] == "handoff").count(), 2);
    assert!(chat.has("user", "Do the task.") && chat.has("call", "echo one"));
}

/// test_matrix.py::test_context_limit_hands_off_before_the_next_step
#[test]
fn test_context_limit_hands_off_before_the_next_step() {
    let step = || reply(vec![call("c1", "echo one")], usage(11500, 40), "tool_use");
    let chat = Chat::new();
    chat.owner();
    let mut client = Script::new(vec![step(), says(MEMO), says("Done.")]);
    client.limit = 8000;
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string()], 0));
    let memory = chat.of("memory");
    assert_eq!(memory.len(), 1);
    assert_eq!((s(&memory[0]["source"]), s(&memory[0]["meta"]["why"]), &memory[0]["meta"]["resent"]), (MODEL, "context limit", &json!(true)));
    assert!(client.sent[1].summary);
    let resumed = "Continue this request from the handoff. It was already under way when the handoff was made, and the notes say how far it got: finish what is left of it and do not start it again.\n\nThe request, word for word:\nDo the task.";
    assert_eq!(chat.notes(), [resumed]);
    assert!(client.sent[2].calls().is_empty());

    // At the hard limit a handoff that fails twice stops the turn, and nothing is lost.
    let chat = Chat::new();
    chat.owner();
    let mut client = Script::new(vec![step(), cut_off(""), cut_off("")]);
    client.limit = 8000;
    let error = chat.play(&mut client).unwrap_err();
    assert_eq!(error, Fail::Incomplete(INCOMPLETE.into()));
    assert!(chat.memories().is_empty());
    assert_eq!(chat.ended(), [INCOMPLETE]);
    assert!(chat.has("call", "echo one"));

    // The same after a handoff the model asked for: past the limit there is no carrying on with the old context.
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![memo("c1", "echo one", "ok")], usage(11500, 40), "tool_use"), cut_off(""), cut_off(""), says("never asked for")]);
    client.limit = 8000;
    assert_eq!(chat.play(&mut client).unwrap_err().msg(), INCOMPLETE);
    assert_eq!((client.left(), chat.notes().len()), (1, 0));
}

fn too_long() -> Fail { Fail::Overflow("Bedrock 400 · The model returned the following errors: Input is too long for requested model.".into()) }

/// test_matrix.py::test_a_provider_refusal_for_length_becomes_a_handoff_under_a_lower_ceiling
#[test]
fn test_a_provider_refusal_for_length_becomes_a_handoff_under_a_lower_ceiling() {
    let step = || reply(vec![call("c1", "echo one")], usage(20000, 60), "tool_use");
    let chat = Chat::new();
    chat.owner();
    let mut client = Script::new(vec![step(), fails(too_long()), says(MEMO), says("Done.")]);
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string()], 0));
    let memory = chat.of("memory");
    let ceiling = memory[0]["meta"]["ceiling"][1].as_u64().unwrap();
    assert_eq!((s(&memory[0]["meta"]["why"]), s(&memory[0]["meta"]["ceiling"][0])), ("context overflow", MODEL));
    assert!((FLOOR..20060).contains(&ceiling), "{ceiling}");
    assert!(client.sent[3].said().contains(RULING));
    let resumed = resume("Do the task.", None);
    assert!(chat.notes().contains(&resumed) && client.sent[3].said().contains(&resumed));

    // Kept for this chat across a restart, and it is what the next turn works to.
    chat.restart();
    assert_eq!(chat.with(|x| x.ceilings.clone()), std::collections::HashMap::from([(MODEL.to_string(), ceiling)]));
    let used = ceiling / 2 + 100;
    let mut client = Script::new(vec![reply(vec![call("c2", "echo two")], usage(used, 0), "tool_use"), says("Done.")]);
    chat.play(&mut client).unwrap();
    assert!(client.sent[1].said().contains(&format!("[Meter] ~{used}/{ceiling} context used")), "{}", client.sent[1].said());

    // A chat too small for a handoff to help gets the provider's own words, once.
    let chat = Chat::new();
    let mut client = Script::new(vec![fails(too_long())]);
    assert_eq!(chat.play(&mut client).unwrap_err(), too_long());
    assert_eq!((chat.ran().len(), chat.memories().len(), client.sent.len()), (0, 0, 1));
    assert_eq!(chat.ended(), [too_long().msg()]);
}

/// test_matrix.py::test_a_provider_refusal_for_length_becomes_a_handoff_under_a_lower_ceiling (session.py: once a turn)
#[test]
fn test_a_provider_refusal_for_length_is_handed_off_only_once_a_turn() {
    // The second step is still too big for a handoff to be impossible, and under the ceiling the first refusal set.
    let step = |id: &str, size: u64| reply(vec![call(id, "echo one")], usage(size, 60), "tool_use");
    let chat = Chat::new();
    let mut client = Script::new(vec![step("c1", 20000), fails(too_long()), says(MEMO), step("c2", 9000), fails(too_long()), says("never asked for")]);
    assert_eq!(chat.play(&mut client).unwrap_err(), too_long());
    assert_eq!((chat.memories().len(), client.left()), (1, 1));

    // A reply cut short by the window is handed off the same way, then ends in FreeHand's words.
    let window = || reply(vec![], json!({}), "overflow");
    let chat = Chat::new();
    let mut client = Script::new(vec![step("c1", 20000), window(), says(MEMO), window()]);
    let error = chat.play(&mut client).unwrap_err().msg();
    assert_eq!(error, "The model ran out of context window. Start a new chat, or choose a model with a larger window.");
    assert_eq!(chat.memories().iter().map(|m| m.2.as_str()).collect::<Vec<_>>(), ["context overflow"]);
    assert_eq!(client.left(), 0);
}

/// test_matrix.py::test_a_long_transcript_is_cut_in_the_middle_for_the_writer
#[test]
fn test_a_long_transcript_is_cut_in_the_middle_for_the_writer() {
    let chat = Chat::new();
    chat.owner();
    for n in 0..40 { chat.say(&format!("step {n} {}", "x".repeat(4000))); chat.answer(&format!("answer {n}")) }
    let mut client = Script::new(vec![fails(too_long()), says(MEMO), says("Done.")]);
    chat.play(&mut client).unwrap();
    assert_eq!(client.left(), 0);
    let trimmed = chat.of("memory")[0]["meta"]["trimmed"].as_u64().unwrap();
    assert!(trimmed > 0);
    let writer = client.sent[1].said();
    assert!(writer.len() < client.sent[0].said().len());
    assert!(writer.contains(&format!("\n[… {} characters left out here so that the transcript fits the model …]\n", commas(trimmed))));
    assert!(writer.contains("step 0 ") && writer.contains("answer 39"), "the start and the end are both there");
}

/// test_matrix.py::test_a_long_transcript_is_cut_in_the_middle_for_the_writer (session.py: the writer refuses it first)
#[test]
fn test_a_long_transcript_refused_by_the_writer_is_cut_and_sent_again() {
    let chat = Chat::new();
    for n in 0..10 { chat.say(&format!("step {n} {}", "x".repeat(4000))); chat.answer(&format!("answer {n}")) }
    let used = chat.with(|x| x.used);
    assert!(used >= FLOOR);
    let mut client = Script::new(vec![fails(too_long()), says(MEMO)]);
    compact(&chat.sess, &mut client, MODEL, "Summarize now", false, false).unwrap();
    let meta = chat.of("memory")[0]["meta"].clone();
    assert_eq!(meta["ceiling"], json!([MODEL, FLOOR.max(used * 3 / 4)]));
    assert!(meta["trimmed"].as_u64().unwrap() > 0);
    assert!(client.sent[1].said().len() < client.sent[0].said().len());

    // A small chat cannot be helped by cutting: the refusal stands and nothing changes.
    let chat = Chat::new();
    chat.say("short");
    let before = chat.messages();
    let mut client = Script::new(vec![fails(too_long()), says(MEMO)]);
    assert_eq!(compact(&chat.sess, &mut client, MODEL, "Summarize now", false, false).unwrap_err(), too_long());
    assert_eq!((client.left(), chat.messages()), (1, before));
}

/// test_matrix.py::test_a_long_transcript_is_cut_in_the_middle_for_the_writer (session.fitted)
#[test]
fn test_fitted_keeps_the_start_and_the_end() {
    assert_eq!(fitted("0123456789AB", 2), ("0\n[… 6 characters left out here so that the transcript fits the model …]\n789AB".to_string(), 6));
    assert_eq!(fitted("éééééé", 2), ("éééééé".to_string(), 0));
}

/// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does (the [Meter] line and what a handoff leaves)
#[test]
fn test_what_a_model_is_told_is_what_the_harness_does() {
    assert!(SYSTEM.contains("[Meter]"));
    assert!(SYSTEM.contains("it replaces everything earlier except the owner's last two messages, brief and pins."));
    let chat = Chat::new();
    chat.owner();
    chat.say("FIRST: an early remark.");
    chat.say("SECOND: a later remark.");
    let mut client = Script::new(vec![reply(vec![call("c1", "echo one")], usage(5000, 40), "tool_use"),
        reply(vec![text("Handing off."), memo("c2", "echo two", MEMO)], usage(5200, 60), "tool_use"), says("Done.")]);
    client.limit = 8000;
    chat.play(&mut client).unwrap();
    assert_eq!((chat.ran(), client.left()), (vec!["echo one".to_string(), "echo two".to_string()], 0));
    assert!(client.sent[1].said().contains("\n[Meter] ~5040/8000 context used"), "{}", client.sent[1].said());
    assert_eq!(chat.memories().iter().map(|m| (m.0.as_str(), m.1.as_str())).collect::<Vec<_>>(), [("assistant", MEMO)]);
    let after = client.sent[2].said();
    for kept in [MEMO, "SECOND: a later remark.", "Do the task.", BRIEF, RULING] { assert!(after.contains(kept), "{kept}") }
    assert!(!after.contains("FIRST: an early remark.") && !after.contains("Handing off."));
    assert!(after.contains("finish what is left of it and do not start it again.\n\nThe request, word for word:\nDo the task.\n\nResults of the shell calls sent with the handoff:\nExit 0\nran"), "{after}");
    assert!(!after.replace(MEMO, "").contains("echo one"));

    // Under half the limit the model is not shown a meter.
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![call("c1", "echo one")], usage(3900, 40), "tool_use"), says("Done.")]);
    client.limit = 8000;
    chat.play(&mut client).unwrap();
    assert!(!client.sent[1].said().contains("[Meter]"));
}

/// test_benchmark.py::test_exact_exit_codes_and_strict_contract
/// test_benchmark.py::test_strict_prefix_is_single_line_and_ifs_independent
#[test]
fn test_exact_exit_codes_and_strict_contract() {
    assert_eq!(STRICT.matches('\n').count(), 1);
    assert!(STRICT.starts_with("set -eo pipefail; ") && STRICT.ends_with('\n'));
    assert!(STRICT.contains("_fh_a=(\"${PIPESTATUS[@]}\")") && STRICT.contains("((${#_fh_a[@]}>1))") && !STRICT.contains("== *\" \"*"));
    let codes = [0, 1, 2, 124, 143, 139, 153];
    for mode in ["normal", "strict"] {
        let chat = Chat::new();
        let mut client = Script::new(vec![runs(codes.iter().map(|c| call(&format!("c{c}"), &format!("exit {c}"))).collect()), says("done")]);
        let seen: Arc<Mutex<Vec<(String, u64)>>> = Arc::default();
        let log = seen.clone();
        chat.go_with(&mut client, "check codes", Opts { mode, ..Opts::default() }, Box::new(move |script: &str, limit: u64, _: &Stop| {
            log.lock().unwrap().push((script.to_string(), limit));
            let rc: i32 = script.split_whitespace().last().unwrap().parse().unwrap();
            Ok((format!("rc={rc}\n"), rc))
        }), vec![]).unwrap();
        let messages = chat.messages();
        let results = arr(&messages[2]["content"]);
        let seen = seen.lock().unwrap();
        assert_eq!((results.len(), seen.len()), (codes.len(), codes.len()));
        for ((rc, res), (script, limit)) in codes.iter().zip(results).zip(seen.iter()) {
            let label = if mode == "strict" { format!("Exit {rc} [strict]\n") } else { format!("Exit {rc}\n") };
            assert_eq!(s(&res["content"]), format!("{label}rc={rc}\n"));
            assert_eq!(res["is_error"], json!(*rc != 0));
            assert_eq!(*script, format!("{}exit {rc}", if mode == "strict" { STRICT } else { "" }));
            assert_eq!(*limit, 60);
        }
    }
}

fn sess_turn(chat: &Chat, mode: &str) -> (Shared, Turn) { (chat.sess.clone(), Turn { max_steps: 10, shell_timeout: 60, shell_mode: mode.into(), step: 0, limit: 0 }) }
fn send(chat: &Chat, mode: &str, script: &str, timeout: V, seen: &mut Vec<(String, u64)>) -> (String, bool) {
    let (sess, mut turn) = sess_turn(chat, mode);
    dispatch(script, &mut vec![], &mut turn, &sess, &mut |sc: &str, limit: u64, _: &Stop| { seen.push((sc.to_string(), limit)); Ok(("OK\n".to_string(), 0)) }, &timeout, &Stop::new()).unwrap()
}

/// test_redteam.py::test_strict_mode_accepts_exact_256kib_script
/// test_benchmark.py::test_exact_exit_codes_and_strict_contract (the size and NUL limits)
#[test]
fn test_strict_mode_accepts_exact_256kib_script() {
    let chat = Chat::new();
    let exact = "#".repeat(262_144 - 8) + "\necho OK";
    assert_eq!(exact.len(), 262_144);
    for mode in ["normal", "strict"] {
        let mut seen = vec![];
        let (out, bad) = send(&chat, mode, &exact, V::Null, &mut seen);
        assert_eq!((out.as_str(), bad), (if mode == "strict" { "Exit 0 [strict]\nOK\n" } else { "Exit 0\nOK\n" }, false));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, if mode == "strict" { format!("{STRICT}{exact}") } else { exact.clone() });
        // One byte over, counted in bytes, and a NUL: neither reaches the shell.
        for refused in ["x".repeat(262_145), "é".repeat(131_073), "echo \0bad".to_string()] {
            let mut seen = vec![];
            assert_eq!(send(&chat, mode, &refused, V::Null, &mut seen), ("Invalid script or script exceeds 256 KiB.".to_string(), true));
            assert!(seen.is_empty());
        }
    }
}

/// test_regressions.py::test_argument_and_step_notes
#[test]
fn test_argument_and_step_notes() {
    let chat = Chat::new();
    let answer: Reply = Box::new(|| {
        let args = json!({"script": "true", "timeout_s": "bad", "ignored": "do not echo"});
        let part = organic::shell("test", &json!("1"), &json!("shell"), &args).unwrap();
        Ok((vec![part], json!({}), "tool_use".into()))
    });
    let mut client = Script::new(vec![answer]);
    let error = chat.go(&mut client, "go", Opts { steps: 1, ..Opts::default() }).unwrap_err().msg();
    assert_eq!(error, "Paused at 1 steps. Send “continue” to resume.");
    let messages = chat.messages();
    let body = s(&messages.last().unwrap()["content"][0]["content"]);
    assert_eq!(body, "[Invalid timeout_s ignored.] [Unsupported shell arguments ignored.]\nExit 0\nran\n[Step limit reached.]");
    assert!(!chat.ledger().contains("do not echo"));
    for mode in ["normal", "strict"] {
        assert!(send(&chat, mode, &"x".repeat(262_145), json!(1), &mut vec![]).1);
    }
    let mut seen = vec![];
    assert_eq!(send(&chat, "normal", "true", json!(0), &mut seen).0, "Exit 0 [timeout_s clamped to 1]\nOK\n");
    assert_eq!(send(&chat, "strict", "true", json!(99999), &mut seen).0, "Exit 0 [strict] [timeout_s clamped to 3600]\nOK\n");
    // Python's integers have no end.
    assert_eq!(send(&chat, "strict", "true", json!(u64::MAX), &mut seen).0, "Exit 0 [strict] [timeout_s clamped to 3600]\nOK\n");
    assert_eq!(send(&chat, "normal", "true", json!(1.5), &mut seen).0, "Exit 0 [Invalid timeout_s ignored.]\nOK\n");
    assert_eq!(send(&chat, "normal", "true", json!(true), &mut seen).0, "Exit 0 [Invalid timeout_s ignored.]\nOK\n");
    assert_eq!(send(&chat, "normal", "true", json!(7), &mut seen).0, "Exit 0\nOK\n");
    assert_eq!(seen.iter().map(|x| x.1).collect::<Vec<_>>(), [1, 3600, 3600, 60, 60, 7]);
}

/// test_regressions.py::test_host_deadline_closes_vm_and_records_reason (the recorded reason; closing the VM is guest.rs)
#[test]
fn test_host_deadline_closes_vm_and_records_reason() {
    let chat = Chat::new();
    let mut client = Script::new(vec![runs(vec![call("1", "true"), call("2", "true")])]);
    let error = chat.go_with(&mut client, "go", Opts::default(), Box::new(|_: &str, _: u64, _: &Stop| Err(Fail::Timeout("Shell deadline exceeded.".into()))), vec![]).unwrap_err();
    assert_eq!(error, Fail::Timeout("Shell deadline exceeded.".into()));
    assert_eq!(chat.ended(), ["Shell deadline exceeded."]);
    assert_eq!(chat.of("ended")[0]["step"], json!(1));
    let reopened = Session::open(&chat.path, quiet()).unwrap();
    let results = arr(&reopened.messages.last().unwrap()["content"]).to_vec();
    assert_eq!(s(&results[0]["content"]), "[Host deadline exceeded. Action started; side effects unconfirmed. Do not blindly replay; verify state first.]");
    assert_eq!(s(&results[1]["content"]), "Interrupted before execution started (never ran). Check state before proceeding.");
    assert_eq!(actions_of(&chat).iter().map(|a| a.2.as_str()).collect::<Vec<_>>(), ["started", "aborted"]);
}

fn separators(chars: &[char]) {
    let chat = Chat::new();
    let mut cfg = json!({"prefs": {"max_steps": 12}});
    let settings = crate::controls::Settings::new("one");
    settings.admin(&mut cfg, "allow max_steps 100", None).unwrap();
    let mut replies: Vec<Reply> = chars.iter().enumerate().map(|(i, c)| runs(vec![call(&i.to_string(), &format!("fh{c}set max_steps 77"))])).collect();
    replies.push(says("done"));
    let mut client = Script::new(replies);
    let fh = settings.bind(&cfg, "test", &json!({}), vec![]);
    let ran = chat.ran.clone();
    chat.go_with(&mut client, "go", Opts { steps: 12, ..Opts::default() },
        Box::new(move |sc: &str, _: u64, _: &Stop| { ran.lock().unwrap().push(sc.to_string()); Ok(("fh set max_steps 450".to_string(), 0)) }),
        vec![("fh".to_string(), fh)]).unwrap();
    let results: Vec<V> = chat.messages().iter().flat_map(|m| arr(&m["content"]).to_vec()).filter(|p| p["type"] == "tool_result").collect();
    assert_eq!(results.len(), chars.len());
    for (r, c) in results.iter().zip(chars) { assert_eq!(r["is_error"], true, "{c:?}: {}", r["content"]) }
    assert!(chat.ran().is_empty(), "{:?}", chat.ran());
    assert_ne!(settings.resolve(&cfg, "max_steps", "session").1, "model");
    assert!(!dumps(&V::Array(results)).contains("effort"));
    assert_eq!(chat.messages(), Session::open(&chat.path, quiet()).unwrap().messages);
}

/// test_controls.py::test_only_horizontal_separators (as far as dispatch and command_name go)
#[test]
fn test_only_horizontal_separators() {
    separators(&['\u{a0}', '\0', '\u{b}', '\u{2028}']);
}

/// test_controls.py::test_only_horizontal_separators, the unit separator
#[test]
fn test_only_horizontal_separators_unit_separator() {
    separators(&['\u{1f}']);
}

/// test_controls.py::test_only_horizontal_separators (controls.py splits words as str.split does: the other three separators too)
#[test]
fn test_only_horizontal_separators_other_information_separators() {
    separators(&['\u{1c}', '\u{1d}', '\u{1e}']);
}

/// test_benchmark.py::test_verbatim_text_and_tool_output_preserved
#[test]
fn test_verbatim_text_and_tool_output_preserved() {
    let prompt = "/check @notes.txt café \"quoted\"\nline 2";
    let answer = "Verified: café \u{1F600}\n/literal @not-a-file";
    let tool_out = "line1\n\"exact\" \t tabs\n";
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![text("Running check."), call("t1", "echo check")], usage(50, 12), "tool_use"),
        reply(vec![text(answer)], usage(80, 18), "end_turn")]);
    chat.go_with(&mut client, prompt, Opts::default(), Box::new(move |_: &str, _: u64, _: &Stop| Ok((tool_out.to_string(), 0))), vec![]).unwrap();
    assert_eq!(client.sent[0].messages.last().unwrap()["content"], json!([text(prompt)]));
    let reloaded = Session::open(&chat.path, quiet()).unwrap();
    assert_eq!(reloaded.messages[0]["content"], json!([text(prompt)]));
    assert_eq!(reloaded.messages[2]["content"][0]["content"], json!(format!("Exit 0\n{tool_out}")));
    assert_eq!(words(&reloaded.messages.last().unwrap()["content"]), answer);
    assert_eq!(*chat.deltas.lock().unwrap(), format!("Running check.{answer}"));
    assert!(chat.ledger().contains("café \u{1F600}"), "written as text, not escapes");
}

fn counts(x: &Session) -> (u64, u64, u64, u64, u64) { (x.tokens, x.output_tokens, x.cached, x.cache_writes, x.used) }

/// test_benchmark.py::test_exact_totals_context_vs_cumulative_and_unknown_cost
#[test]
fn test_exact_totals_context_vs_cumulative_and_unknown_cost() {
    let u1 = json!({"input_tokens": 100, "output_tokens": 25, "cache_creation_input_tokens": 50, "cache_read_input_tokens": 200});
    let u2 = json!({"input_tokens": 120, "output_tokens": 30, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 250});
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![call("t1", "pwd")], u1.clone(), "tool_use"), reply(vec![text("done")], u2, "end_turn")]);
    chat.go(&mut client, "count", Opts::default()).unwrap();
    chat.with(|x| {
        assert_eq!(counts(x), (775, 55, 450, 50, 400));
        assert!(!x.unknown_cost && !x.partial_usage);
        assert!((x.cost - 0.00116).abs() < 1e-12, "{}", x.cost);
    });
    assert_eq!(counts(&Session::open(&chat.path, quiet()).unwrap()), (775, 55, 450, 50, 400));

    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![text("ok")], u1, "end_turn")]);
    run(&chat.sess, &mut client, Run { model: "custom/unknown-model".into(), prompt: "hi".into(), steps: 8, wait: 60, mode: "normal".into(), session_compact: true,
        scheduled: None, mark: V::Null, execute: Box::new(|_: &str, _: u64, _: &Stop| err("nothing to run")), actions: vec![] }).unwrap();
    chat.with(|x| assert_eq!((x.unknown_cost, x.cost, x.tokens), (true, 0.0, 375)));
}

/// test_regressions.py::test_usage_before_stop_only (the loop's part: what a failed call had counted is kept)
/// test_policy.py::test_claude_listen_context_and_partial_usage (tokens kept on Stop)
#[test]
fn test_usage_before_stop_is_kept_as_partial() {
    for error in [Fail::Stopped, Fail::Error("provider down".into())] {
        let chat = Chat::new();
        chat.with(|x| x.add("usage", usage(800, 93), json!({"model": MODEL})).unwrap());
        let stop_first = error == Fail::Stopped;
        let mut client = Script::new(vec![]);
        client.partial = Some(json!({"input_tokens": 12, "output_tokens": 4, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 8, "context_tokens": 24}));
        let (stop, e) = (client.stop.clone(), error.clone());
        client.replies.push_back(Box::new(move || { if stop_first { stop.set() } Err(e) }));
        assert_eq!(chat.play(&mut client).unwrap_err(), error);
        let used = chat.with(|x| x.used);
        let last = chat.of("usage").pop().unwrap();
        assert_eq!((&last["partial"], &last["model"]), (&json!(true), &json!(MODEL)));
        // The window from before stays: the request added its own estimate, the partial count does not replace it.
        assert_eq!(last["value"]["context_tokens"], json!(used));
        let again = Session::open(&chat.path, quiet()).unwrap();
        assert_eq!((again.partial_usage, again.tokens, again.output_tokens, again.cached, again.used), (true, 917, 97, 8, used));
        assert_eq!(chat.ended(), [if stop_first { "Stopped.".to_string() } else { "provider down".to_string() }]);
        assert_eq!(chat.of("elapsed").len(), 1);
    }
}

/// test_benchmark.py::test_failed_compaction_leaves_active_messages_untouched
/// test_policy.py::test_failed_summary
#[test]
fn test_failed_compaction_leaves_active_messages_untouched() {
    let chat = Chat::new();
    chat.say("keep this exact message");
    chat.answer("exact reply");
    let snapshot = chat.messages();
    let bad: [fn() -> Reply; 4] = [|| reply(vec![text("cut")], json!({}), "max_tokens"), || reply(vec![], json!({}), "end_turn"),
        || reply(vec![], json!({}), "max_tokens"), || fails(Fail::Error("provider down".into()))];
    for (n, step) in bad.iter().enumerate() {
        let mut client = Script::new(vec![step(), step(), says("never asked for")]);
        let error = compact(&chat.sess, &mut client, MODEL, "context limit", false, false).unwrap_err();
        assert_eq!(error.msg(), if n == 3 { "provider down" } else { INCOMPLETE });
        assert_eq!(client.sent.len(), if n == 3 { 1 } else { 2 }, "an incomplete handoff gets one more try");
        assert_eq!(chat.messages(), snapshot);
        chat.with(|x| assert_eq!(x.memory, ""));
        assert_eq!(Session::open(&chat.path, quiet()).unwrap().messages, snapshot);
    }
    // Nothing to hand off: nothing is asked.
    let empty = Chat::new();
    let mut client = Script::new(vec![says(MEMO)]);
    compact(&empty.sess, &mut client, MODEL, "Summarize now", false, false).unwrap();
    assert!(client.sent.is_empty());
}

/// test_benchmark.py::test_action_brackets_and_mid_call_stop_prevent_duplicate_writes
#[test]
fn test_action_brackets_and_mid_call_stop_prevent_duplicate_writes() {
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![call("c1", "append one"), call("c2", "append two"), call("c3", "append three")], usage(30, 10), "tool_use")]);
    let wrote: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = wrote.clone();
    let error = chat.go_with(&mut client, "write three lines", Opts::default(), Box::new(move |script: &str, _: u64, stop: &Stop| {
        log.lock().unwrap().push(script.to_string());
        if script.contains("two") { stop.set(); return Err(Fail::Stopped) }
        Ok((format!("wrote {script}"), 0))
    }), vec![]).unwrap_err();
    assert_eq!(error, Fail::Stopped);
    let row = |id: &str, state: &str| (id.to_string(), "shell".to_string(), state.to_string());
    assert_eq!(actions_of(&chat), [row("c1", "started"), row("c1", "done"), row("c2", "started"), row("c2", "aborted")]);
    let actions = chat.of("action");
    assert_eq!(actions[0]["value"]["sha256"], "2ea53190dd6fc43f");
    assert!(actions.iter().all(|a| s(&a["value"]["at"]).ends_with('Z')));
    let messages = chat.messages();
    let results = arr(&messages.last().unwrap()["content"]);
    assert_eq!(results.iter().map(|r| s(&r["tool_use_id"])).collect::<Vec<_>>(), ["c1", "c2", "c3"]);
    assert_eq!((&results[0]["is_error"], s(&results[0]["content"])), (&json!(false), "Exit 0\nwrote append one"));
    assert_eq!(s(&results[1]["content"]), "Interrupted while running. Action started; side effects unconfirmed. Do not blindly replay; verify state first.");
    assert!(s(&results[2]["content"]).contains("never ran"));
    assert_eq!(chat.ended(), ["Stopped."]);
    assert_eq!(Session::open(&chat.path, quiet()).unwrap().messages, messages);
    assert_eq!(*wrote.lock().unwrap(), ["append one", "append two"]);
}

/// test_benchmark.py::test_crash_recovery_reconciles_started_done_and_never_started_without_replay
#[test]
fn test_crash_recovery_reconciles_started_done_and_never_started_without_replay() {
    let chat = Chat::new();
    chat.with(|x| {
        x.message("user", vec![text("apply patch")], json!({"human": true})).unwrap();
        x.message("assistant", vec![call("c1", "echo step1 >> out"), call("c2", "echo step2 >> out"), call("c3", "echo step3 >> out")], json!({"model": MODEL})).unwrap();
        x.action("c1", "shell", "started", "e0523b30bd82b3dd").unwrap();
        x.action("c1", "shell", "done", "e0523b30bd82b3dd").unwrap();
        x.action("c2", "shell", "started", "1111222233334444").unwrap();
    });
    let torn = "{\"kind\":\"action\",\"value\":{\"id\":\"c2\"";
    let mut f = std::fs::OpenOptions::new().append(true).open(&chat.path).unwrap();
    std::io::Write::write_all(&mut f, torn.as_bytes()).unwrap();
    drop(f);

    chat.restart();
    let messages = chat.messages();
    let results = arr(&messages.last().unwrap()["content"]);
    assert_eq!(results.iter().map(|r| s(&r["tool_use_id"])).collect::<Vec<_>>(), ["c1", "c2", "c3"]);
    assert!(results.iter().all(|r| r["is_error"] == true));
    let note = |n: usize| s(&results[n]["content"]);
    assert!(note(0).contains("Completed before interruption") && note(0).contains("Do not blindly replay; verify state first."));
    assert!(note(1).contains("Interrupted while running") && note(1).contains("side effects unconfirmed") && note(1).contains("Do not blindly replay; verify state first."));
    assert!(note(2).contains("never ran") && !note(2).contains("Do not blindly replay"));
    let c2: Vec<String> = actions_of(&chat).into_iter().filter(|a| a.0 == "c2").map(|a| a.2).collect();
    assert_eq!(c2, ["started", "aborted"]);
    assert_eq!(chat.of("action").last().unwrap()["value"]["sha256"], "1111222233334444");
    // A second reopen changes nothing.
    let (bytes, events) = (chat.ledger(), chat.with(|x| x.events.len()));
    chat.restart();
    assert_eq!((chat.messages(), chat.with(|x| x.events.len()), chat.ledger()), (messages.clone(), events, bytes));
    assert!(!chat.ledger().contains(&format!("{torn}{{")));

    let mut client = Script::new(vec![reply(vec![text("Checked state first.")], usage(50, 8), "end_turn")]);
    chat.go(&mut client, "continue safely", Opts::default()).unwrap();
    assert!(chat.ran().is_empty());
    assert!(client.sent[0].said().contains("Do not blindly replay; verify state first."));
}

/// test_benchmark.py::test_action_events_are_rollback_safe_for_old_readers
#[test]
fn test_action_events_are_rollback_safe_for_old_readers() {
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![call("c1", "pwd")], usage(100, 20), "tool_use"), reply(vec![text("ok")], usage(130, 10), "end_turn")]);
    chat.go(&mut client, "hi", Opts::default()).unwrap();
    assert!(!chat.of("action").is_empty());
    // An old reader takes messages and usage and skips every other kind.
    let (mut messages, mut tokens, mut used) = (vec![], 0, 0);
    for e in chat.events() {
        if e["kind"] == "message" { messages.push(e["value"].clone()) }
        else if e["kind"] == "usage" {
            let n: u64 = ["input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().map(|k| e["value"][*k].as_u64().unwrap_or(0)).sum();
            tokens += n;
            used = e["value"]["context_tokens"].as_u64().unwrap_or(n);
        }
    }
    chat.with(|x| assert_eq!((messages, tokens, used), (x.messages.clone(), x.tokens, x.used)));
}

/// test_benchmark.py::test_session_compaction_default_opt_out_and_fallback_preserve_brief_and_rulings
#[test]
fn test_session_compaction_default_opt_out_and_fallback_preserve_brief_and_rulings() {
    for bad in ["", "ok", "too short handoff", &format!("{}\0bad words here now", "a".repeat(50))] { assert!(!valid_handoff(bad), "{bad:?}") }
    // Forty characters and six words with a letter or digit in them.
    assert!(!valid_handoff(&format!("one two three four five {}", "- ".repeat(30))));
    assert!(valid_handoff("alpha beta gamma delta epsilon zeta_1234"));
    assert!(!valid_handoff("alpha beta gamma delta epsilon zeta_123"));
    let good = "## Verified\n- Checked /data/project and ran offline test suite.\n## Inherited\n- Keep CSV headers unchanged.";
    assert!(valid_handoff(good));
    assert_eq!(prefs::get(&json!({}), "session_compact", ""), json!("on"));

    let setup = |ruling: &str| {
        let chat = Chat::new();
        chat.with(|x| x.set_brief("Active brief: preserve schema v2.").unwrap());
        chat.say(ruling);
        chat.with(|x| x.pin(None, true).unwrap());
        chat.answer("noted");
        chat
    };
    let step = |id: &str, memory: &str| reply(vec![memo(id, "pwd", memory)], usage(20, 5), "tool_use");
    let dumped = |c: &Script| dumps(&V::Array(c.sent.last().unwrap().messages.clone()));

    // Opted out: the writer makes the handoff, with brief and ruling verbatim.
    let chat = setup("Ruling: never touch prod disk.");
    chat.say("Previous turn request.");
    chat.answer("ack");
    let mut client = Script::new(vec![step("c1", good), says("## Verified\n- Auto writer verified state.\n## Inherited\n- Prior notes."), says("done")]);
    chat.go(&mut client, "Current request.", Opts { compact: false, ..Opts::default() }).unwrap();
    assert_eq!(chat.memories().last().map(|m| (m.0.as_str(), m.2.as_str())), Some((MODEL, "auto fallback (session compaction off)")));
    for must in ["Active brief: preserve schema v2.", "Ruling: never touch prod disk.", "Previous turn request.", "Current request."] { assert!(dumped(&client).contains(must), "{must}") }
    assert_eq!(Session::open(&chat.path, quiet()).unwrap().messages, chat.messages());

    // On, with a handoff that says nothing: the writer runs instead of wiping the context.
    let chat = setup("Ruling: strict checksums required.");
    let mut client = Script::new(vec![step("c2", "ok"), says("## Verified\n- Auto fallback rescued context.\n## Inherited\n- Checksums active."), says("done")]);
    chat.go(&mut client, "Run verification.", Opts::default()).unwrap();
    assert_eq!(chat.memories().last().map(|m| (m.0.as_str(), m.2.as_str())), Some((MODEL, "auto fallback (invalid model handoff)")));
    chat.with(|x| assert_ne!(x.memory, "ok"));
    for must in ["Active brief: preserve schema v2.", "Ruling: strict checksums required.", "Run verification."] { assert!(dumped(&client).contains(must), "{must}") }

    // On, with a real handoff: accepted with no writer call.
    let chat = setup("Ruling: keep output deterministic.");
    let mut client = Script::new(vec![step("c3", good), says("done")]);
    chat.go(&mut client, "Finalize output.", Opts::default()).unwrap();
    assert_eq!(chat.memories().last().map(|m| (m.0.as_str(), m.2.as_str())), Some(("assistant", "model handoff")));
    chat.with(|x| assert_eq!(x.memory, good));
    assert_eq!(client.sent.len(), 2);
    for must in ["Active brief: preserve schema v2.", "Ruling: keep output deterministic.", "Finalize output."] { assert!(dumped(&client).contains(must), "{must}") }
    assert_eq!(Session::open(&chat.path, quiet()).unwrap().messages, chat.messages());
}

/// test_policy.py::test_tool_memory
#[test]
fn test_tool_memory() {
    let brief = "Build report.md. Constraint: keep CSV schema exact. Deliverable: checksum.";
    let handoff = "## Verified\n- Checked /data/project workspace directory.\n## Inherited\n- Deliver final report with checksum.";
    let shell = || -> Box<Execute<'static>> { Box::new(|_: &str, _: u64, _: &Stop| Ok(("/data/project".to_string(), 0))) };
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![memo("a", "pwd", handoff)], json!({}), "tool_use"), reply(vec![text("done")], json!({}), "end_turn")]);
    chat.go_with(&mut client, brief, Opts::default(), shell(), vec![]).unwrap();
    chat.with(|x| assert_eq!(x.memory, handoff));
    assert!(client.sent[1].said().contains("/data/project") && client.sent[1].said().contains(brief));
    assert!(!dumps(&V::Array(chat.messages())).contains("pwd"));
    assert_eq!(chat.messages(), Session::open(&chat.path, quiet()).unwrap().messages);

    // A compaction in the middle of a turn keeps the same request on the next call.
    let chat = Chat::new();
    let mut client = Script::new(vec![reply(vec![call("b", "pwd")], usage(900, 50), "tool_use"),
        reply(vec![text("short summary")], usage(50, 10), "end_turn"), reply(vec![text("finished")], usage(80, 10), "end_turn")]);
    client.limit = 750;
    chat.go_with(&mut client, brief, Opts::default(), shell(), vec![]).unwrap();
    chat.with(|x| assert_eq!(x.memory, "short summary"));
    assert!(client.sent[2].said().contains(brief));
}

/// test_policy.py::test_context_budget_protects_new_prompt (the loop's part; each route's limit is provider.rs)
#[test]
fn test_context_budget_protects_new_prompt() {
    let chat = Chat::new();
    chat.with(|x| { x.message("user", vec![text("old")], V::Null).unwrap(); x.used = 754 });
    let request = "quoted \"text\"";
    let mut client = Script::new(vec![says("memo"), says("ok")]);
    client.limit = 768;
    chat.go(&mut client, request, Opts::default()).unwrap();
    assert_eq!(client.sent.len(), 2);
    assert!(client.sent[0].summary && !client.sent[0].said().contains(request));
    assert_eq!(client.sent[1].messages.last().unwrap()["content"], json!([text(request)]));
    assert_eq!(chat.of("memory")[0]["meta"]["why"], "context limit before a new request");

    let before = chat.messages();
    let mut client = Script::new(vec![says("never asked for")]);
    client.limit = 768;
    let error = chat.go(&mut client, &"x".repeat(5000), Opts::default()).unwrap_err().msg();
    assert_eq!(error, "This request and memory exceed the working context. Shorten them or choose a larger model.");
    assert_eq!((client.sent.len(), chat.messages()), (0, before));
}

/// test_policy.py::test_thresholds_and_routing (compacting at the limit, by the writer the route names)
#[test]
fn test_thresholds_and_routing() {
    let chat = Chat::new();
    chat.with(|x| { x.message("user", vec![text("Original")], V::Null).unwrap(); x.used = 100_000 });
    let mut client = Script::new(vec![says("Finished"), says("Finished")]);
    client.limit = 100_000;
    client.writer = Some("writer-model".into());
    chat.go(&mut client, "Next", Opts::default()).unwrap();
    assert_eq!(client.sent.iter().map(|x| (x.model.as_str(), x.summary)).collect::<Vec<_>>(), [("writer-model", true), (MODEL, false)]);
    assert_eq!(Session::open(&chat.path, quiet()).unwrap().memory, "Finished");
}

/// test_policy.py::test_handoff_keeps_newest_two_owner_messages_and_pins_verbatim
#[test]
fn test_handoff_keeps_newest_two_owner_messages_and_pins_verbatim() {
    let chat = Chat::new();
    for ask in ["Ruling: never force-push.", "Second ask, exact text."] { chat.say(ask); chat.answer("ok") }
    let handoff = "## Verified\n- Checked workspace files in /data/project.\n## Inherited\n- Continue with the third request.";
    let mut client = Script::new(vec![reply(vec![memo("a", "pwd", handoff)], json!({}), "tool_use"), reply(vec![text("done")], json!({}), "end_turn")]);
    chat.go(&mut client, "Third ask.", Opts::default()).unwrap();
    let seen = client.sent[1].said();
    assert!(seen.contains("Second ask, exact text."));
    assert_eq!(seen.matches("Third ask.").count(), 1, "{seen}");
    assert!(!seen.contains("never force-push"));
    let meta = chat.of("memory")[0]["meta"].clone();
    assert_eq!((&meta["brief"], &meta["kept_user_turns"], &meta["resent"]), (&json!("Third ask."), &json!(["Second ask, exact text.", "Third ask."]), &json!(true)));
    assert!(chat.ledger().contains("never force-push"), "still in the transcript");

    // Pinning by number is its own test; this records what Python's pin(first) writes.
    let first = chat.with(|x| x.events.iter().position(|e| e["human"] == true).unwrap()).to_string();
    chat.with(|x| x.add("pin", json!({"slot": "ruling", "id": first, "text": "Ruling: never force-push.", "active": true, "at": now()}), V::Null).unwrap());
    assert_eq!(Session::open(&chat.path, quiet()).unwrap().pins, chat.with(|x| x.pins.clone()));

    let summarize = || compact(&chat.sess, &mut Script::new(vec![says("Finished")]), MODEL, "Summarize now", false, false).unwrap();
    let body = || chat.with(|x| s(&x.messages[0]["content"][0]["text"]).to_string());
    summarize();
    for t in ["Ruling: never force-push.", "Second ask, exact text.", "Third ask."] { assert_eq!(body().matches(t).count(), 1, "{t}: {}", body()) }
    assert_eq!(chat.of("memory").pop().unwrap()["meta"]["rulings"], json!(["Ruling: never force-push."]));
    assert_eq!(Session::open(&chat.path, quiet()).unwrap().messages, chat.messages());

    chat.with(|x| x.set_brief("Active brief: keep wire format stable.").unwrap());
    summarize();
    assert!(body().contains("Active brief: keep wire format stable."));
    let again = Session::open(&chat.path, quiet()).unwrap();
    assert_eq!((again.brief.as_str(), again.messages), ("Active brief: keep wire format stable.", chat.messages()));

    chat.with(|x| x.pin(Some(&first), false).unwrap());
    assert!(chat.with(|x| x.pins.is_empty()));
    assert_eq!(chat.events().last().unwrap()["internal"], true);
    assert_eq!(chat.notes().last().unwrap(), "[Notice] The owner unpinned this message. It is no longer marked binding:\nRuling: never force-push.");
    assert_eq!(chat.with(|x| x.pin(Some(&first), false)).unwrap_err().msg(), "Not pinned.");
    assert_eq!(chat.with(|x| x.pin(Some("1000000"), true)).unwrap_err().msg(), "No owner message with that number.");

    // An oversized earlier message is left to the transcript; pins have a total cap.
    chat.say(&"x".repeat(50_000));
    assert_eq!(chat.with(|x| x.pin(None, true)).unwrap_err().msg(), "Pinned messages are limited to 20,000 characters in all. Unpin one or pin a shorter message.");
    chat.say("Last ask.");
    summarize();
    assert!(!body().contains(&"x".repeat(50_000)) && body().contains("Last ask."));
}

/// test_policy.py::test_audit_stays_with_the_call_even_on_failure (the chat's own record; the provider log is organic.rs)
#[test]
fn test_audit_stays_with_the_call_even_on_failure() {
    let kinds = |c: &Chat| -> Vec<String> { c.of("stripped").iter().flat_map(|e| arr(&e["value"]).to_vec()).map(|n| s(&n["kind"]).to_string()).collect() };
    let chat = Chat::new();
    let fail: Reply = Box::new(|| {
        organic::drop("Claude Code", "harness answer", &json!("private refusal"), false);
        // Another chat's background work keeps its own notices.
        std::thread::spawn(|| organic::capture("second", true, || organic::drop("Claude Code", "refresh", &json!("background only"), false))).join().unwrap();
        err("failed")
    });
    let mut client = Script::new(vec![fail]);
    assert_eq!(chat.go(&mut client, "user", Opts::default()).unwrap_err().msg(), "failed");
    assert_eq!(kinds(&chat), ["harness answer"]);
    assert!(!chat.ledger().contains("private refusal") && !chat.ledger().contains("background only"));

    let clean = Chat::new();
    clean.go(&mut Script::new(vec![says("Finished")]), "clean", Opts::default()).unwrap();
    assert!(clean.of("stripped").is_empty());

    let note: Reply = Box::new(|| {
        organic::drop("Zen", "citation", &json!("PRIVATE SOURCE"), false);
        Ok((vec![text("clean memo")], json!({}), "end_turn".into()))
    });
    compact(&chat.sess, &mut Script::new(vec![note]), MODEL, "context limit", false, false).unwrap();
    assert_eq!(kinds(&chat), ["harness answer", "citation"]);
    assert!(!chat.ledger().contains("PRIVATE SOURCE"));
    assert_eq!(Session::open(&chat.path, quiet()).unwrap().memory, "clean memo");
}
