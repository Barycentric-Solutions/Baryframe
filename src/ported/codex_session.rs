//! /codex session on a chat whose Codex process has ended (test_benchmark.py). Here, as a child of codex_native, a held
//! process can be made without running Codex.
use super::*;
use crate::app::{App, Dialog, Host, View};
use crate::profile::Seal;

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
/// A process that has ended with status 9.
struct Ended;
impl Wire for Ended {
    fn exit_code(&mut self) -> Option<i32> { Some(9) }
    fn send(&mut self, _: V, _: Instant, _: &Stop) -> Result<()> { err("closed") }
    fn recv(&mut self, _: Instant, _: &Stop) -> Result<V> { err("closed") }
}
struct Scratch(PathBuf);
impl Drop for Scratch { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

/// test_benchmark.py::test_coauthored_review_regressions_and_lifecycle (the exit code /codex session reports)
#[test]
fn codex_session_reports_the_exit_code() {
    let scratch = Scratch(std::env::temp_dir().join(format!("bf-ported-codex-{}", crate::token_hex(9))));
    let mut a = App::new(Box::new(Blank), Host { data: scratch.0.clone(), seal: std::sync::Arc::new(PlainSeal),
        paths: crate::guest::Paths { ssh: scratch.0.join("no-ssh"), runtime: scratch.0.join("no-vm") }, endpoint: None }).unwrap();
    let sess = a.session.clone().unwrap();
    let mut conn = Connection::new(Box::new(Ended), Stop::new());
    conn.thread = "thr-1".into();
    {
        let mut ledger = sess.lock().unwrap();
        ledger.claude_cursor = json!({"kind": "rust-codex-1", "id": "thr-1"});
        ledger.codex = Some(Held { conn, cursor: V::Null, effort: String::new(), since: Instant::now() });
    }
    assert_eq!(a.command("/codex session"), "Saved · thr-1 (exited 9)\nCodex manages its own prompt caching · chat totals 0 tokens read from cache.");
}
