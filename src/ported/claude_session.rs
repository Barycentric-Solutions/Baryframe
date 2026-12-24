//! A chat's Claude Code process and prompt cache between turns (test_benchmark.py, test_claude.py). Here, as a child of
//! claude_native, both can be made without running Claude Code.
use super::*;
use crate::app::{App, Dialog, Host, View};
use crate::profile::Seal;
use std::collections::VecDeque;

struct Blank;
impl View for Blank {
    fn write(&mut self, _: &str, _: &[&'static str]) {}
    fn clear(&mut self) {}
    fn status(&mut self, _: &str) {}
    fn meter(&mut self, _: &str) {}
    fn vm(&mut self, _: &str) {}
    fn title(&mut self, _: &str) {}
    fn projects(&mut self, _: &[String], _: Option<usize>) {}
    fn chats(&mut self, _: &[String], _: Option<usize>) {}
    fn face(&mut self, _: bool, _: bool) {}
    fn models(&mut self, _: &[String], _: &str) {}
    fn effort(&mut self, _: &[String], _: &str, _: bool) {}
    fn input(&self) -> String { String::new() }
    fn clear_input(&mut self) {}
    fn tools(&mut self, _: bool) {}
    fn font(&mut self, _: i64) {}
    fn info(&mut self, _: &str, _: &str) {}
    fn error(&mut self, t: &str) { panic!("{t}") }
    fn open(&mut self, _: Dialog) { panic!("a window was opened") }
    fn destroy(&mut self) {}
}
struct PlainSeal;
impl Seal for PlainSeal {
    fn protect(&self, b: &[u8]) -> std::io::Result<Vec<u8>> { Ok(b.to_vec()) }
    fn unprotect(&self, b: &[u8]) -> std::io::Result<Vec<u8>> { Ok(b.to_vec()) }
}
struct Scratch(PathBuf);
impl Drop for Scratch { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

const SID: &str = "01234567-89ab-4def-8123-456789abcdef";
const COPY: &str = "11234567-89ab-4def-8123-456789abcdef";
const MODEL: &str = "claude-opus-5-5";

/// A Claude Code process that has ended with this status, or one that still runs.
struct Process(Option<i32>);
impl Wire for Process {
    fn running(&mut self) -> bool { self.0.is_none() }
    fn exit_code(&mut self) -> Option<i32> { self.0 }
    fn send(&mut self, _: V, _: Instant, _: &Stop) -> Result<()> { err("closed") }
    fn recv(&mut self, _: Instant, _: &Stop) -> Result<V> { err("closed") }
}
/// The unsaved copy of a conversation that reads its cache again.
struct Replay(VecDeque<V>);
impl Wire for Replay {
    fn send(&mut self, v: V, _: Instant, _: &Stop) -> Result<()> { assert!(crate::dumps(&v).contains(PING), "{v}"); Ok(()) }
    fn recv(&mut self, _: Instant, _: &Stop) -> Result<V> { self.0.pop_front().ok_or_else(|| Fail::Error("fixture ended".into())) }
}
/// What a finished turn leaves to read its cache again. A refresh of it reports this many tokens read. A reply with something
/// extra in it carries a field Claude Code does not send. None: Claude Code cannot be started.
pub(crate) fn warm(reads: Option<u64>, extra: bool) -> Warm {
    fn spawn(_: &Path, _: &Path, model: &str, system: &str, _: &str, ttl: &str, _: u64, sid: &str, resume: bool, fork: bool, _: &Stop) -> Result<Box<dyn Wire>> {
        assert_eq!((ttl, sid, resume, fork), ("1h", SID, true, true));
        let script: V = serde_json::from_str(system).unwrap();
        let Some(reads) = script["reads"].as_u64() else { return err("Claude Code could not be started.") };
        let used = json!({"input_tokens": 3, "output_tokens": 1, "cache_read_input_tokens": reads});
        let mut said = json!({"type": "text", "text": "ok"});
        if script["extra"] == true { said["note"] = json!("from the harness") }
        Ok(Box::new(Replay([
            json!({"type": "system", "subtype": "init", "session_id": COPY, "claude_code_version": VERSION, "model": model,
                "tools": [TOOL], "mcp_servers": [{"name": SERVER, "status": "connected"}]}),
            json!({"type": "assistant", "session_id": COPY, "message": {"role": "assistant", "id": "msg_1", "model": model, "content": [said], "usage": used}}),
            json!({"type": "result", "subtype": "success", "session_id": COPY, "is_error": false, "permission_denials": [], "usage": used}),
        ].into())))
    }
    Warm { exe: "fixture.exe".into(), folder: std::env::temp_dir(), system: json!({"reads": reads, "extra": extra}).to_string(), model: MODEL.into(), sid: SID.into(),
        effort: String::new(), ttl: "1h".into(), cap: 0, version: VERSION, verify: |_, _, _| Ok(VERSION), spawn }
}

/// claude_cli.refresh: the tokens read from the cache, by a copy with a session of its own. A stopped refresh asks nothing.
#[test]
fn a_refresh_reports_what_it_read() {
    assert_eq!(warm(Some(71), false).refresh(&Stop::new()).unwrap(), 71);
    assert_eq!(warm(None, false).refresh(&Stop::new()).unwrap_err().msg(), "Claude Code could not be started.");
    let stop = Stop::new();
    stop.set();
    assert!(matches!(warm(Some(71), false).refresh(&stop), Err(Fail::Stopped)));
}

/// test_benchmark.py::test_coauthored_review_regressions_and_lifecycle, for Claude Code: claude session says how a process
/// that ended by itself did so. App.poll closes one, running or not, when it has been unused for claude_idle seconds.
#[test]
fn claude_session_reports_the_exit_code_until_the_process_is_let_go() {
    let scratch = Scratch(std::env::temp_dir().join(format!("bf-ported-claude-{}", crate::token_hex(9))));
    let mut a = App::new(Box::new(Blank), Host { data: scratch.0.clone(), seal: std::sync::Arc::new(PlainSeal),
        paths: crate::guest::Paths { ssh: scratch.0.join("no-ssh"), runtime: scratch.0.join("no-vm") }, endpoint: None }).unwrap();
    assert!(a.command("/set claude_idle 30").contains("claude_idle = 30"));
    let sess = a.session.clone().unwrap();
    sess.lock().unwrap().claude_cursor = json!({"kind": "rust-claude-1", "id": SID});
    let hold = |status: Option<i32>, since: Instant| {
        let session = Session::new(Box::new(Process(status)), Stop::new(), SID.into(), MODEL.into());
        sess.lock().unwrap().claude = Some(Held { session, cursor: V::Null, shape: warm(None, false), since });
    };
    let first = |a: &mut App| a.command("/claude session").lines().next().unwrap().to_string();
    let now = Instant::now();
    hold(Some(9), now);
    a.poll();
    assert_eq!(first(&mut a), format!("Saved \u{00b7} {SID} (exited 9)"));
    // An access violation, as Windows and Python show it.
    hold(Some(0xC0000005u32 as i32), now);
    let shown = if cfg!(windows) { "3221225477" } else { "-1073741819" };
    assert_eq!(first(&mut a), format!("Saved \u{00b7} {SID} (exited {shown})"));
    hold(None, now);
    a.poll();
    assert_eq!(first(&mut a), format!("Live \u{00b7} {SID}"));
    for status in [Some(9), None] {
        hold(status, now.checked_sub(Duration::from_secs(31)).unwrap());
        a.poll();
        assert!(sess.lock().unwrap().claude.is_none());
        assert_eq!(first(&mut a), format!("Saved \u{00b7} {SID}"));
    }
}
