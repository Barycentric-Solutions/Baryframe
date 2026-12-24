//! session.py's ledger: what is replayed from disk, how an interrupted turn is answered, and what a handoff carries.
use super::*;

const MODEL: &str = "claude-sonnet-5-5";

struct Dir(PathBuf);
impl Drop for Dir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
impl Dir {
    fn new() -> Dir {
        let d = Dir(std::env::temp_dir().join(format!("bf-ledger-{}", token_hex(9))));
        fs::create_dir_all(&d.0).unwrap();
        d
    }
    fn open(&self) -> Session { Session::open(&self.0.join("chat.jsonl"), quiet()).unwrap() }
    fn append(&self, raw: &str) { OpenOptions::new().append(true).open(self.0.join("chat.jsonl")).unwrap().write_all(raw.as_bytes()).unwrap() }
    fn read(&self) -> String { fs::read_to_string(self.0.join("chat.jsonl")).unwrap() }
}
fn call(id: &str, script: &str) -> V { json!({"type": "tool_use", "id": id, "name": "shell", "input": {"script": script}}) }
fn usage(i: u64, o: u64) -> V { json!({"input_tokens": i, "output_tokens": o}) }
fn spent(s: &mut Session, value: V) { s.add("usage", value, json!({"model": MODEL})).unwrap() }
fn partial(s: &mut Session, value: V) { s.add("usage", value, json!({"partial": true, "model": MODEL})).unwrap() }
fn owner(s: &mut Session, t: &str) { s.message("user", vec![text(t)], json!({"human": true})).unwrap() }
fn answers(s: &Session) -> Vec<V> { arr(&s.messages.last().unwrap()["content"]).to_vec() }
fn states(s: &Session, id: &str) -> Vec<String> {
    s.events.iter().filter(|e| e["kind"] == "action" && e["value"]["id"] == id).map(|e| crate::s(&e["value"]["state"]).to_string()).collect()
}

/// test_policy.py::test_incomplete_tool
#[test]
fn test_incomplete_tool() {
    let d = Dir::new();
    d.open().message("assistant", vec![json!({"type": "tool_use", "input": {}, "id": "c01", "name": "shell"})], V::Null).unwrap();
    d.append("{\"kind\":");
    let s = d.open();
    assert_eq!(answers(&s)[0]["tool_use_id"], "c01");
    assert!(!d.read().contains("{\"kind\":{"), "the torn tail is trimmed before anything is added");
    assert!(d.read().ends_with('\n'));
    assert_eq!(s.messages, d.open().messages);
}

/// test_policy.py::test_action_journal_and_repair_distinguish_started_vs_never_started
#[test]
fn test_action_journal_and_repair_distinguish_started_vs_never_started() {
    let d = Dir::new();
    let mut s = d.open();
    owner(&mut s, "run");
    s.message("assistant", vec![call("a1", "touch x"), call("a2", "touch y")], json!({"model": MODEL})).unwrap();
    s.action("a1", "shell", "started", "0123456789abcdef").unwrap();
    let repaired = d.open();
    let res = answers(&repaired);
    assert_eq!(res.iter().map(|r| crate::s(&r["tool_use_id"])).collect::<Vec<_>>(), ["a1", "a2"]);
    assert!(crate::s(&res[0]["content"]).contains("Do not blindly replay; verify state first."));
    assert!(crate::s(&res[1]["content"]).contains("never ran"));
    assert_eq!(states(&repaired, "a1"), ["started", "aborted"]);
    assert_eq!(repaired.messages, d.open().messages);
}

/// test_benchmark.py::test_crash_recovery_reconciles_started_done_and_never_started_without_replay
/// test_matrix.py::test_resume_never_replays_an_unconfirmed_action (session.py's words for each state)
#[test]
fn test_repair_says_what_is_known_of_each_call() {
    let d = Dir::new();
    let mut s = d.open();
    owner(&mut s, "go");
    s.message("assistant", vec![call("a", "1"), call("b", "2"), call("c", "3"), call("d", "4")], json!({"model": MODEL})).unwrap();
    s.action("a", "fh", "started", "aa").unwrap();
    s.action("a", "fh", "done", "aa").unwrap();
    s.action("b", "consult", "started", "bb").unwrap();
    s.action("b", "consult", "aborted", "bb").unwrap();
    s.action("c", "wake", "started", "cc").unwrap();
    let s = d.open();
    let got: Vec<String> = answers(&s).iter().map(|r| crate::s(&r["content"]).to_string()).collect();
    assert_eq!(got, [
        "Completed before interruption (fh action finished, output lost; side effects may have occurred). Do not blindly replay; verify state first.",
        "Aborted while running (consult action started; side effects unconfirmed). Do not blindly replay; verify state first.",
        "Interrupted while running (wake action started; side effects unconfirmed). Do not blindly replay; verify state first.",
        "Interrupted before execution started (never ran). Check project state before continuing.",
    ]);
    assert_eq!(states(&s, "c"), ["started", "aborted"]);

    // A journal from before the last message says nothing about the calls after it.
    let d = Dir::new();
    let mut s = d.open();
    s.message("assistant", vec![call("a", "1")], V::Null).unwrap();
    s.action("a", "shell", "done", "aa").unwrap();
    s.message("user", vec![json!({"type": "tool_result", "tool_use_id": "a", "content": "Exit 0\n"})], V::Null).unwrap();
    s.message("assistant", vec![call("a", "1 again")], V::Null).unwrap();
    assert!(crate::s(&answers(&d.open())[0]["content"]).contains("never ran"));
}

/// test_benchmark.py::test_output_only_reconciliation_never_shrinks_session_used
#[test]
fn test_output_only_reconciliation_never_shrinks_session_used() {
    let d = Dir::new();
    let mut s = d.open();
    spent(&mut s, usage(90000, 10));
    assert_eq!(s.used, 90010);
    spent(&mut s, json!({"input_tokens": 0, "output_tokens": 40, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}));
    assert_eq!((s.used, s.tokens, s.output_tokens), (90050, 90050, 50));
    assert_eq!(d.open().used, 90050);
}

/// test_regressions.py::test_usage_before_stop_only (the ledger's part)
#[test]
fn test_usage_before_stop_only() {
    let none = json!({"input_tokens": 0, "output_tokens": 0, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0});
    let part = json!({"input_tokens": 12, "output_tokens": 4, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 8});
    let d = Dir::new();
    let mut s = d.open();
    partial(&mut s, none);
    assert!(!d.open().partial_usage);
    partial(&mut s, part.clone());
    let loaded = d.open();
    assert!(loaded.partial_usage);
    assert_eq!((loaded.tokens, loaded.output_tokens, loaded.cached, loaded.used), (24, 4, 8, 0));
    spent(&mut s, usage(800, 93));
    // The context size is left as it was, and a window of the part's own is not taken.
    let mut own = part.clone();
    own["context_tokens"] = json!(5);
    partial(&mut s, own);
    let loaded = d.open();
    assert_eq!(loaded.events.last().unwrap()["value"]["context_tokens"], 893);
    assert_eq!((loaded.used, loaded.tokens), (893, 941));
}

/// test_benchmark.py::test_mid_stream_stop_reconciles_buffered_usage_for_claude_and_codex (the ledger's part)
/// test_policy.py::test_claude_listen_context_and_partial_usage (context size after a late count)
#[test]
fn test_mid_stream_stop_reconciles_buffered_usage_for_claude_and_codex() {
    let d = Dir::new();
    let mut s = d.open();
    spent(&mut s, usage(4000, 200));
    assert_eq!((s.used, s.tokens, s.output_tokens), (4200, 4200, 200));
    partial(&mut s, json!({"input_tokens": 4500, "cache_read_input_tokens": 500, "output_tokens": 37}));
    let r = d.open();
    assert!(r.partial_usage);
    assert_eq!((r.used, r.output_tokens, r.tokens, r.cached), (4200, 237, 4200 + 4500 + 500 + 37, 500));

    // context_tokens, when a route reports it, is the window; a helper's cost never is.
    let d = Dir::new();
    let mut s = d.open();
    spent(&mut s, json!({"input_tokens": 300, "output_tokens": 27, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 96, "context_tokens": 416}));
    assert_eq!((s.used, s.tokens, s.output_tokens), (416, 423, 27));
    s.add("usage", usage(9000, 1), json!({"model": MODEL, "helper": "handoff"})).unwrap();
    assert_eq!((s.used, s.tokens), (416, 9424));
    assert_eq!(d.open().used, 416);
}

/// test_regressions.py::test_interrupted_tool_call_does_not_replay_on_rebuild (the ledger's part)
#[test]
fn test_interrupted_tool_call_does_not_replay_on_rebuild() {
    let d = Dir::new();
    let mut s = d.open();
    s.message("user", vec![text("run it")], V::Null).unwrap();
    s.message("assistant", vec![call("call1", "make all")], json!({"model": "model", "claude": {"id": "gone", "binding": "stale-binding", "count": 2, "pending": "call1"}})).unwrap();
    let s = d.open();
    let res = answers(&s);
    assert_eq!((res.len(), crate::s(&res[0]["tool_use_id"]), &res[0]["is_error"]), (1, "call1", &json!(true)));
    assert!(crate::s(&res[0]["content"]).contains("Interrupted"));
    assert_eq!(s.messages.len(), 3);
    assert_eq!(d.open().messages, s.messages);
}

/// test_regressions.py::test_stale_rebuild_is_bounded_by_the_compaction_checkpoint (the bounds)
#[test]
fn test_stale_rebuild_is_bounded_by_the_compaction_checkpoint() {
    let d = Dir::new();
    let mut s = d.open();
    for i in 0..20 {
        s.message("user", vec![text(&format!("old request {i} {}", "x".repeat(400)))], V::Null).unwrap();
        s.message("assistant", vec![text(&format!("old answer {i} {}", "y".repeat(400)))], json!({"claude": {"id": "one"}})).unwrap();
    }
    s.add("memory", json!(format!("HANDOFF notes {}", "m".repeat(300))), json!({"source": "test"})).unwrap();
    assert!(s.claude_cursor.is_null());
    let brief = "Continue this request from the handoff.\nBRIEF-EXACT: fix it, touch nothing else.";
    s.internal(brief).unwrap();
    for s in [&s, &d.open()] {
        assert_eq!(s.messages.len(), 2);
        let sent = dumps(&V::Array(s.messages.clone()));
        assert_eq!(words(&s.messages[1]["content"]), brief);
        assert!(sent.contains("HANDOFF notes") && !sent.contains("old request 0"));
        assert!(sent.len() < 4000, "the checkpoint and the clean tail, not the full transcript: {}", sent.len());
        assert_eq!(s.used, (clen(&words(&s.messages[0]["content"])) / 3) as u64 + estimate(&s.messages[1]));
    }
}

/// test_policy.py::test_handoff_keeps_newest_two_owner_messages_and_pins_verbatim (session.py: the size bounds and the brief)
#[test]
fn test_a_handoff_never_carries_more_than_the_window_can_take() {
    let meta = |turns: &[&str], extra: V| { let mut m = json!({"kept_user_turns": turns}); for (k, v) in extra.as_object().unwrap() { m[k] = v.clone() } m };
    let big = "b".repeat(39_999);
    assert!(carry("n", &meta(&["a", &big], json!({}))).contains("oldest first:\na\n---\nbbb"), "40,000 characters are carried whole");
    let over = "b".repeat(40_000);
    assert!(carry("n", &meta(&["a", &over], json!({}))).ends_with(&format!("oldest first:\n{over}")));
    assert_eq!(carry("n", &meta(&[&"c".repeat(40_001)], json!({}))), "Prior session notes (reference only)\nn");
    // The newest one follows as the continued request, and a pinned or briefed one is not said twice.
    assert_eq!(carry("n", &meta(&["one", "two"], json!({"resent": true, "brief": "two"}))),
        "Prior session notes (reference only)\nn\n\nRecent owner messages, verbatim, oldest first:\none");
    assert_eq!(carry("n", &meta(&["rule", "goal", "last"], json!({"brief": "goal", "rulings": ["rule"]}))),
        "Prior session notes (reference only)\nn\n\nActive brief, verbatim:\ngoal\n\nPinned by the owner, verbatim and still binding:\n- rule\n\nRecent owner messages, verbatim, oldest first:\nlast");

    let d = Dir::new();
    let mut s = d.open();
    owner(&mut s, &"d".repeat(40_001));
    owner(&mut s, "new");
    assert_eq!(s.span("Summarize now", false)["kept_user_turns"], json!(["new"]), "only what is carried is recorded");

    assert_eq!(s.set_brief(&"e".repeat(20_001)).unwrap_err().msg(), "Active brief is limited to 20,000 characters without NUL bytes.");
    assert!(s.set_brief("a\0b").is_err());
    assert_eq!(s.set_brief("  keep it  ").unwrap(), "keep it");
    s.set_brief("").unwrap();
    assert_eq!(words(&s.messages.last().unwrap()["content"]), "[Notice] The owner cleared the active brief.");
    assert_eq!(d.open().brief, "");
    let count = s.events.len();
    s.set_brief("").unwrap();
    assert_eq!(s.events.len(), count + 1, "clearing nothing says nothing to the model");
}

/// test_benchmark.py::test_session_compaction_default_opt_out_and_fallback_preserve_brief_and_rulings (pin(1))
/// test_policy.py::test_handoff_keeps_newest_two_owner_messages_and_pins_verbatim (pin(first))
#[test]
fn test_an_owner_message_can_be_pinned_by_its_number() {
    let d = Dir::new();
    let mut s = d.open();
    owner(&mut s, "Ruling: never force-push.");
    owner(&mut s, "Second ask.");
    assert_eq!(s.pin(Some("0"), true).unwrap(), "0");
    assert_eq!(s.pins[0].1["text"], "Ruling: never force-push.");
}

/// session.py takes any number as a count. What a provider reports is written as whole numbers, so the chat opens again.
#[test]
fn odd_usage_counts_do_not_close_the_chat() {
    let d = Dir::new();
    let mut s = d.open();
    owner(&mut s, "go");
    spent(&mut s, json!({"input_tokens": 12.0, "output_tokens": null, "cache_read_input_tokens": "7", "cache_creation_input_tokens": -1}));
    spent(&mut s, json!({"input_tokens": 100, "output_tokens": 20.4, "context_tokens": 130.0}));
    let totals = |s: &Session| (s.tokens, s.output_tokens, s.cached, s.cache_writes, s.used);
    assert_eq!(totals(&s), (132, 20, 0, 0, 130));
    assert_eq!(totals(&d.open()), totals(&s));
    // As an older build or Python wrote it.
    d.append("{\"kind\": \"usage\", \"value\": {\"input_tokens\": 5.0, \"output_tokens\": 1.0}, \"model\": \"claude-sonnet-5-5\"}\n");
    assert_eq!(d.open().tokens, 138);
}
