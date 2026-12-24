//! organic.py, the return filter as a unit: what is kept, what is dropped, what is logged and what /stripped prints.
use super::*;
use std::{path::Path, sync::{Arc, Mutex as Lock}};

/// (route, kind, keep) of each notice.
fn listed(notices: &[V]) -> Vec<(String, String, bool)> { notices.iter().map(|n| (s(&n["route"]).to_string(), s(&n["kind"]).to_string(), n["keep"] == true)).collect() }
fn kinds(notices: &[V]) -> Vec<&str> { notices.iter().map(|n| s(&n["kind"])).collect() }

#[test]
fn only_the_models_text_and_shell_calls_are_kept() {
    let parts = [json!({"type": "text", "text": "hello"}), json!({"type": "text", "text": " \n\t "}), json!({"type": "text", "text": 5}),
        json!({"type": "text", "role": "assistant", "text": "more", "citations": [{"a": 1}], "cache_control": {}, "annotations": [], "note": "", "gone": null, "flag": false, "n": 0}),
        json!({"type": "thinking", "thinking": "mine"}), json!({"type": "redacted_thinking", "data": "x"}), json!({"type": "reasoning"}), json!({"type": "reasoningContent"}),
        json!({"type": "server_tool_use", "name": "web_search"}), json!({"type": "web_search_tool_result"}), json!({"type": "compaction"}), json!({"no": "type"}),
        json!({"type": "text", "role": "user", "text": "FOREIGN"}), json!({"type": "text", "role": null, "text": "FOREIGN"}), json!("stray"),
        json!({"type": "tool_use", "id": "c1", "name": "shell", "input": {"script": "pwd"}, "caller": {"type": "direct"}})];
    let (out, notices) = capture("fixture", false, || blocks("Anthropic", &parts, None));
    assert_eq!(out.unwrap(), vec![text("hello"), text("more"), json!({"type": "tool_use", "id": "c1", "name": "shell", "input": {"script": "pwd"}})]);
    assert_eq!(kinds(&notices), ["invalid text", "citations", "flag", "n", "server_tool_use", "web_search_tool_result", "compaction", "None",
                                 "non-assistant message", "non-assistant message", "non-assistant message"]);
}

#[test]
fn a_missing_role_is_the_assistant_and_another_author_is_not() {
    let (got, notices) = capture("fixture", false, || [json!({}), json!({"role": "assistant"}), json!({"role": "user"}), json!({"role": "developer"}),
        json!({"role": null}), json!("text"), json!([]), V::Null].iter().map(|m| assistant("Zen", m)).collect::<Vec<_>>());
    assert_eq!(got, [true, true, false, false, false, false, false, false]);
    assert_eq!(kinds(&notices), ["non-assistant message"; 6]);
}

#[test]
fn one_bad_call_keeps_the_text_and_no_call() {
    let good = json!({"type": "tool_use", "id": "g1", "name": "shell", "input": {"script": "echo good"}});
    for bad in [json!({"type": "tool_use", "id": "b1", "name": "bash", "input": {"script": "ls"}}), json!({"type": "tool_use", "name": "shell", "input": {"script": "ls"}})] {
        let parts = [text("said"), good.clone(), bad, good.clone()];
        let (out, notices) = capture("fixture", false, || blocks("Anthropic", &parts, None));
        assert_eq!((out, kinds(&notices)), (Err(vec![text("said")]), vec!["unexpected tool call"]));
    }
    // Claude Code delivers its real call on the control channel, so the block naming it is passed over.
    let parts = [text("said"), json!({"type": "tool_use", "id": "t1", "name": "mcp__freehand__shell", "input": {"script": "ls"}})];
    let (out, notices) = capture("fixture", false, || blocks("Claude Code", &parts, Some("mcp__freehand__shell")));
    assert_eq!((out, notices.len()), (Ok(vec![text("said")]), 0));
}

#[test]
fn a_call_that_is_not_a_plain_shell_call_is_refused() {
    let script = json!({"script": "ls"});
    for (id, name, args) in [(json!("c"), json!("bash"), script.clone()), (json!("c"), V::Null, script.clone()), (json!(7), json!("shell"), script.clone()),
        (V::Null, json!("shell"), script.clone()), (json!(""), json!("shell"), script.clone()), (json!("  "), json!("shell"), script.clone()),
        (json!("c\n"), json!("shell"), script.clone()), (json!("c\u{7f}"), json!("shell"), script.clone()), (json!("c"), json!("shell"), json!(["ls"])),
        (json!("c"), json!("shell"), V::Null), (json!("c"), json!("shell"), json!({})), (json!("c"), json!("shell"), json!({"script": ["ls"]})),
        (json!("c"), json!("shell"), json!({"command": "ls"}))] {
        let (out, notices) = capture("fixture", false, || shell("OpenAI", &id, &name, &args));
        assert_eq!((out, listed(&notices)), (Err(()), vec![("OpenAI".into(), "unexpected tool call".into(), false)]), "{id} {name} {args}");
        assert_eq!(notices[0]["chars"], clen(&dumps(&json!({"name": name, "arguments": args}))));
    }
}

#[test]
fn extra_shell_arguments_are_dropped_logged_and_named_without_being_repeated() {
    const TIMEOUT: &str = "[Invalid timeout_s ignored.]";
    const EXTRA: &str = "[Unsupported shell arguments ignored.]";
    let both = format!("{TIMEOUT} {EXTRA}");
    for (args, kept, note, logged) in [
        (json!({"script": "ls", "timeout_s": 9, "memory": "notes"}), json!({"script": "ls", "timeout_s": 9, "memory": "notes"}), "", vec![]),
        (json!({"script": "ls", "timeout_s": "5"}), json!({"script": "ls"}), TIMEOUT, vec!["timeout_s"]),
        (json!({"script": "ls", "timeout_s": true}), json!({"script": "ls"}), TIMEOUT, vec!["timeout_s"]),
        (json!({"script": "ls", "timeout_s": 5.5, "cwd": "/tmp"}), json!({"script": "ls"}), both.as_str(), vec!["timeout_s", "cwd"]),
        (json!({"script": "ls", "memory": 7}), json!({"script": "ls"}), EXTRA, vec!["memory"]),
        (json!({"script": "ls", "extra": null}), json!({"script": "ls"}), EXTRA, vec![]),
    ] {
        let ((out, first, second), notices) = capture("fixture", false, || (shell("Zen", &json!("c1"), &json!("shell"), &args), shell_notice("c1"), shell_notice("c1")));
        assert_eq!(out.unwrap()["input"], kept, "{args}");
        assert_eq!((first.as_str(), second.as_str(), kinds(&notices)), (note, "", logged), "{args}");
    }
    // Outside a turn there is nowhere to put a note.
    assert!(shell("Zen", &json!("c1"), &json!("shell"), &json!({"script": "ls", "x": 1})).is_ok());
    assert_eq!(shell_notice("c1"), "");
}

#[test]
fn only_numeric_timing_fields_are_cosmetic() {
    let timing = json!({"duration_ms": 5, "durationMs": 0, "ttft_ms": 1.5, "elapsed_ms": 2, "elapsedMs": 3, "startedAtMs": 4, "completedAtMs": 6, "id": "known"});
    let (_, notices) = capture("fixture", false, || extras("Codex", &timing, &["id"]));
    assert_eq!(kinds(&notices), ["duration_ms", "durationMs", "ttft_ms", "elapsed_ms", "elapsedMs", "startedAtMs", "completedAtMs"]);
    assert!(listed(&notices).iter().all(|n| n.2));
    for other in [json!({"duration_ms": -1}), json!({"elapsed_ms": "5"}), json!({"ttft_ms": true}), json!({"latency_ms": 5}), json!({"durationMs": {"v": 1}})] {
        let (_, notices) = capture("fixture", false, || extras("Codex", &other, &[]));
        assert_eq!(listed(&notices).iter().map(|n| n.2).collect::<Vec<_>>(), [false], "{other}");
    }
}

#[test]
fn a_notice_says_what_and_how_much_and_nested_scopes_keep_their_own() {
    // Alone, so that no other test's log setting marks a notice unsaved.
    alone("a_notice_says_what_and_how_much_and_nested_scopes_keep_their_own", || {
        let ((), outer) = capture("outer", false, || {
            drop("A", "  call \n\t cut  ", &json!("héllo"), false);
            let ((), inner) = capture("inner", false, || drop("B", &"k".repeat(100), &json!({"a": "é"}), true));
            assert_eq!(inner, vec![json!({"route": "B", "kind": "k".repeat(80), "chars": 10, "keep": true})]);
            drop("C", "after", &json!([1, 2]), false);
        });
        let brief: Vec<_> = outer.iter().map(|n| (s(&n["route"]), s(&n["kind"]), n["chars"].as_u64().unwrap(), n.get("keep").is_some())).collect();
        assert_eq!(brief, [("A", "call cut", 5, false), ("C", "after", 6, false)]);
    });
}

/// The log is one setting for the whole process, and other tests set it too. The body runs alone in a process of its own.
fn alone(name: &str, body: fn()) {
    if std::env::var("FH_LOG_TEST").as_deref() == Ok(name) { return body() }
    let path = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args([path.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env("FH_LOG_TEST", name).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
}
fn temp() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("baryframe-organic-{}", token_hex(9)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn set_log(path: Option<PathBuf>) { *LOG.lock().unwrap() = path }
const NOTHING: &str = "Nothing has been stripped from a provider return.";

#[test]
fn the_log_holds_the_text_only_with_detail() {
    alone("the_log_holds_the_text_only_with_detail", || {
        let dir = temp();
        let log = dir.join("stripped.jsonl");
        assert_eq!(tail(None, 20), NOTHING);
        set_log(Some(log.clone()));
        assert_eq!(tail(None, 20), NOTHING);
        capture("chat-a", false, || drop("Anthropic", "citations", &json!("secret words"), false));
        capture("chat-b", true, || drop("Zen", "annotations", &json!("é".repeat(3000)), true));
        drop("OpenAI", "outside", &json!("unseen"), false);
        let raw = std::fs::read_to_string(&log).unwrap();
        assert!(raw.is_ascii() && !raw.contains("secret words") && !raw.contains("unseen"), "{raw}");
        let rows: Vec<V> = raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let at: Vec<&str> = rows.iter().map(|r| s(&r["at"])).collect();
        assert!(at.iter().all(|a| a.len() == 19 && &a[4..5] == "-" && &a[10..11] == " " && &a[13..14] == ":"), "{at:?}");
        let keys = |r: &V| r.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&rows[0]), ["route", "kind", "chars", "at", "chat"]);
        assert_eq!(keys(&rows[1]), ["route", "kind", "chars", "keep", "at", "chat", "detail"]);
        assert_eq!((s(&rows[1]["chat"]), clen(s(&rows[1]["detail"])), s(&rows[2]["chat"])), ("chat-b", 2000, ""));
        let first = format!("{} · Anthropic · citations · 12 characters", at[0]);
        let second = format!("{} · Zen · annotations · 3000 characters\n    {}", at[1], "é".repeat(300));
        let third = format!("{} · OpenAI · outside · 6 characters", at[2]);
        assert_eq!(tail(None, 20), format!("{first}\n{second}\n{third}\nLast 3 · {}", log.display()));
        assert_eq!(tail(Some(Path::new("data/chat-a.jsonl")), 20), format!("{first}\nLast 1 · {}", log.display()));
        assert_eq!(tail(Some(Path::new("data/chat-c.jsonl")), 20), NOTHING);
        set_log(None);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn stripped_shows_the_last_twenty_and_passes_over_broken_lines() {
    alone("stripped_shows_the_last_twenty_and_passes_over_broken_lines", || {
        let dir = temp();
        let log = dir.join("stripped.jsonl");
        std::fs::write(&log, "not json\n[1]\n{\"at\":\"x\",\"route\":\"R\",\"kind\":\"no chars\"}\n\n").unwrap();
        set_log(Some(log.clone()));
        assert_eq!(tail(None, 20), NOTHING);
        for i in 0..25 { drop("R", &format!("kind{i}"), &json!("x"), false) }
        let shown = tail(None, 20);
        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(lines.len(), 21);
        assert!(lines[0].contains(" · R · kind5 · 1 characters") && lines[19].contains(" · R · kind24 · "), "{shown}");
        assert_eq!(lines[20], format!("Last 20 · {}", log.display()));
        set_log(None);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn a_log_that_cannot_be_written_is_said_so() {
    alone("a_log_that_cannot_be_written_is_said_so", || {
        let dir = temp();
        set_log(Some(dir.clone())); // A folder stands where the file should.
        let (_, notices) = capture("chat", false, || drop("R", "k", &json!("x"), false));
        assert_eq!(notices, vec![json!({"route": "R", "kind": "k", "chars": 1, "unsaved": true})]);
        assert_eq!(tail(None, 20), "Could not read the provider return log.");
        set_log(None);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

type Step = Box<dyn FnMut() -> Result<(Vec<V>, V, String)> + Send>;
struct Stub { step: Step, detail: bool, stop: Stop }
impl crate::turn::Client for Stub {
    fn stop(&self) -> Stop { self.stop.clone() }
    fn call(&mut self, _: &str, _: &[V], _: &mut dyn FnMut(&str), _: bool) -> Result<(Vec<V>, V, String)> { (self.step)() }
    fn limit(&self) -> u64 { 300000 }
    fn strip_detail(&self) -> bool { self.detail }
}
fn stub(step: impl FnMut() -> Result<(Vec<V>, V, String)> + Send + 'static) -> Stub { Stub { step: Box::new(step), detail: false, stop: Stop::new() } }
fn turn(sess: &crate::ledger::Shared, client: &mut Stub, prompt: &str) -> Result<()> {
    crate::turn::run(sess, client, crate::turn::Run { model: "model".into(), prompt: prompt.into(), steps: 4, wait: 60, mode: "normal".into(), session_compact: true,
        scheduled: None, mark: V::Null, execute: Box::new(|_, _, _| panic!("no command may run")), actions: vec![] })
}

/// test_policy.py::test_audit_stays_with_the_call_even_on_failure
#[test]
fn test_audit_stays_with_the_call_even_on_failure() {
    alone("test_audit_stays_with_the_call_even_on_failure", || {
        let dir = temp();
        let log = dir.join("log.audit");
        set_log(Some(log.clone()));
        let (a_path, b_path) = (dir.join("log.jsonl"), dir.join("second.jsonl"));
        let open = |p: &Path| -> crate::ledger::Shared { Arc::new(Lock::new(crate::ledger::Session::open(p, crate::ledger::quiet()).unwrap())) };
        let (a, b) = (open(&a_path), open(&b_path));
        let mut failing = stub(|| {
            drop("Claude Code", "harness answer", &json!("private refusal"), false);
            std::thread::spawn(|| { capture("second", true, || drop("Claude Code", "refresh", &json!("background only"), false)); }).join().unwrap();
            err("failed")
        });
        assert_eq!(turn(&a, &mut failing, "user").unwrap_err().msg(), "failed");
        assert!(!std::fs::read_to_string(&log).unwrap().contains("private refusal"));
        assert!(tail(Some(&a_path), 20).contains("harness answer"));
        assert!(!tail(Some(&a_path), 20).contains("background only"));
        assert!(tail(Some(&b_path), 20).contains("background only"));
        turn(&b, &mut stub(|| Ok((vec![text("Finished")], json!({}), "end_turn".into()))), "clean").unwrap();
        assert!(!b.lock().unwrap().events.iter().any(|e| e["kind"] == "stripped"));
        let stripped: Vec<String> = a.lock().unwrap().events.iter().filter(|e| e["kind"] == "stripped")
            .flat_map(|e| arr(&e["value"]).iter().map(|x| s(&x["kind"]).to_string())).collect();
        assert_eq!(stripped, ["harness answer"]);
        assert!(!std::fs::read_to_string(&a_path).unwrap().contains("private refusal"));
        let mut memo = stub(|| { drop("Zen", "citation", &json!("PRIVATE SOURCE"), false); Ok((vec![text("clean memo")], json!({}), "end_turn".into())) });
        memo.detail = true;
        crate::turn::compact(&a, &mut memo, "model", "owner request", false, false).unwrap();
        assert!(tail(Some(&a_path), 20).contains("PRIVATE SOURCE"));
        assert!(!std::fs::read_to_string(&a_path).unwrap().contains("PRIVATE SOURCE"));
        assert_eq!(crate::ledger::Session::open(&a_path, crate::ledger::quiet()).unwrap().memory, "clean memo");
        set_log(None);
        let _ = std::fs::remove_dir_all(&dir);
    });
}
