//! The model's `fh` command and the settings layers behind it, from test_controls.py, test_redteam.py and test_policy.py.
//! Each `fh` call goes through a real turn (turn::run), as test_controls.py's drive() does it.
use super::*;
use crate::ledger::{self, Session};
use crate::turn::{self, Client, Run};
use crate::{Result, Stop};
use std::collections::VecDeque;
use std::path::PathBuf;

const STRICT: &str = crate::prompt::STRICT;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Scratch {
        let p = std::env::temp_dir().join(format!("bf-ported-fh-{}", crate::token_hex(9)));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}
impl Drop for Scratch { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

/// A model that asks for each script in turn, then says "done".
struct Model { stop: Stop, scripts: VecDeque<String>, asked: usize }
impl Client for Model {
    fn stop(&self) -> Stop { self.stop.clone() }
    fn call(&mut self, _: &str, _: &[V], _: &mut dyn FnMut(&str), _: bool) -> Result<(Vec<V>, V, String)> {
        match self.scripts.pop_front() {
            Some(script) => {
                self.asked += 1;
                Ok((vec![json!({"type": "tool_use", "name": "shell", "id": format!("c{}", self.asked), "input": {"script": script}})], json!({}), "tool_use".into()))
            }
            None => Ok((vec![crate::text("done")], json!({}), "end_turn".into())),
        }
    }
    fn limit(&self) -> u64 { 200_000 }
}
fn model(scripts: &[&str]) -> Model { Model { stop: Stop::new(), scripts: scripts.iter().map(|s| s.to_string()).collect(), asked: 0 } }

type Ran = Arc<Mutex<Vec<(String, u64)>>>;
type Spy = Box<dyn FnMut(&str, &mut Turn, &Shared, (String, bool)) + Send>;

struct Fixture { scratch: Scratch, sess: Shared, cfg: V, settings: Settings, ran: Ran }

fn fixture() -> Fixture {
    let scratch = Scratch::new();
    let sess = Arc::new(Mutex::new(Session::open(&scratch.0.join("chat.jsonl"), ledger::quiet()).ok().expect("a new chat opens")));
    let cfg = json!({"prefs": {"max_steps": 12, "instructions": "private-user-text", "mcp_url": "https://private.example/mcp"}});
    Fixture { scratch, sess, cfg, settings: Settings::new("one"), ran: Ran::default() }
}

impl Fixture {
    fn admin(&mut self, line: &str) -> std::result::Result<String, String> { self.settings.admin(&mut self.cfg, line, None) }
    fn ok(&mut self, line: &str) -> String { self.admin(line).unwrap_or_else(|e| panic!("{line}: {e}")) }

    /// One whole turn. Returns how it ended and the tool results it added. `spy` sees each fh answer and may change it
    /// the way the owner would, from inside the running turn.
    fn turn(&mut self, mut client: Model, mut spy: Option<Spy>) -> (Result<()>, Vec<V>) {
        let cfg = self.settings.effective(&self.cfg);
        let public = json!({"effort": "default", "max_output": "client"});
        let mut fh = self.settings.bind(&self.cfg, "test", &public, vec![]);
        let fh: Action<'static> = Box::new(move |script: &str, turn: &mut Turn, sess: &Shared| {
            let answer = fh(script, turn, sess)?;
            if let Some(spy) = &mut spy { spy(script, turn, sess, answer.clone()) }
            Ok(answer)
        });
        let ran = self.ran.clone();
        let execute: Box<turn::Execute<'static>> = Box::new(move |script: &str, limit: u64, _: &Stop| {
            ran.lock().unwrap().push((script.to_string(), limit));
            Ok(("fh set max_steps 450".to_string(), 0))
        });
        let start = self.sess.lock().unwrap().messages.len();
        let run = Run {
            model: "test".into(), prompt: "go".into(),
            steps: prefs::get(&cfg, "max_steps", "").as_u64().unwrap() as u32,
            wait: prefs::get(&cfg, "shell_timeout", "").as_u64().unwrap(),
            mode: prefs::get_s(&cfg, "shell_mode", ""),
            session_compact: true, scheduled: None, mark: V::Null, execute, actions: vec![("fh".into(), fh)],
        };
        let outcome = turn::run(&self.sess, &mut client, run);
        let messages = self.sess.lock().unwrap().messages.clone();
        let rows = messages.iter().skip(start).flat_map(|m| crate::arr(&m["content"]).to_vec()).filter(|p| p["type"] == "tool_result").collect();
        (outcome, rows)
    }

    fn drive(&mut self, scripts: &[&str]) -> Vec<V> {
        let (outcome, rows) = self.turn(model(scripts), None);
        outcome.unwrap_or_else(|e| panic!("{scripts:?}: {}", e.msg()));
        rows
    }
    fn one(&mut self, script: &str) -> (String, bool) {
        let rows = self.drive(&[script]);
        (said(&rows[0]).to_string(), bad(&rows[0]))
    }
    fn say(&mut self, text: &str, kw: V) { self.sess.lock().unwrap().message("user", vec![crate::text(text)], kw).unwrap(); }
    fn changes(&self) -> Map<String, V> { self.settings.inner.lock().unwrap().changes.clone() }
    fn local(&self) -> Map<String, V> { self.settings.inner.lock().unwrap().local.clone() }
    fn saved(&self) -> String { std::fs::read_to_string(self.scratch.0.join("chat.jsonl")).unwrap() }
    fn index_of(&self, needle: &str, kind: &str) -> usize {
        self.sess.lock().unwrap().events.iter().position(|e| e["kind"] == kind && e.to_string().contains(needle)).unwrap()
    }
}
fn said(row: &V) -> &str { s(&row["content"]) }
fn bad(row: &V) -> bool { row["is_error"] == true }
fn errors(rows: &[V]) -> Vec<bool> { rows.iter().map(bad).collect() }
fn app_value(settings: &Settings, cfg: &V, key: &str) -> V { prefs::get(&settings.effective(cfg), key, "") }

/// test_controls.py::test_permissions_and_no_host_leak
#[test]
fn test_permissions_and_no_host_leak() {
    let mut f = fixture();
    f.ok("allow effort private");
    let scripts = ["fh", "fh help", "fh get instructions", "fh get mcp_url", "fh get effort", "fh set max_steps 500",
                   "fh set vm_egress web", "fh reset all", "fh allow shell_mode adjust", "fh set max_steps 9\necho surprise"];
    let rows = f.drive(&scripts);
    assert_eq!(rows.len(), scripts.len());
    assert!(said(&rows[0]).contains("step 1"), "{}", said(&rows[0]));
    assert!(said(&rows[0]).contains("max_steps=12"), "{}", said(&rows[0]));
    for (script, row) in scripts.iter().zip(&rows).skip(2) { assert!(bad(row), "{script}: {}", said(row)) }
    assert!(f.ran.lock().unwrap().is_empty());
    assert!(f.changes().is_empty());
    let saved = f.saved();
    for private in ["private-user-text", "private.example", "effort="] { assert!(!saved.contains(private), "{private}") }
}

/// test_controls.py::test_only_horizontal_separators
#[test]
fn test_only_horizontal_separators() {
    let mut f = fixture();
    f.ok("allow max_steps 100");
    let scripts: Vec<String> = ['\u{a0}', '\0', '\u{b}', '\u{2028}'].iter().map(|x| format!("fh{x}set max_steps 77")).collect();
    let rows = f.drive(&scripts.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(errors(&rows), [true; 4], "{rows:?}");
    assert!(f.changes().is_empty());
    assert!(f.ran.lock().unwrap().is_empty());
    assert!(!format!("{} {}", rows[0], rows[1]).contains("effort"));
    let reopened = Session::open(&f.scratch.0.join("chat.jsonl"), ledger::quiet()).ok().unwrap();
    assert_eq!(f.sess.lock().unwrap().messages, reopened.messages);
}

/// test_controls.py::test_only_horizontal_separators (the \x1f case)
#[test]
fn test_only_horizontal_separators_unit_separator() {
    let mut f = fixture();
    f.ok("allow max_steps 100");
    let rows = f.drive(&["fh\u{1f}set max_steps 77"]);
    assert!(bad(&rows[0]), "{rows:?}");
    assert!(f.ran.lock().unwrap().is_empty());
    assert!(f.changes().is_empty());
}

/// test_controls.py::test_live_changes_are_bounded_and_volatile
#[test]
fn test_live_changes_are_bounded_and_volatile() {
    let mut f = fixture();
    f.ok("project set max_steps 1");
    f.ok("allow max_steps 10");
    f.ok("allow shell_timeout 300");
    f.ok("allow shell_mode adjust");
    let before = f.cfg.to_string();
    let rows = f.drive(&["fh set max_steps 10", "fh set max_steps 11", "fh set shell_timeout 300", "fh set shell_timeout 301",
                         "fh set shell_mode strict", "false | true", "fh reset shell_mode", "echo ok", "fh"]);
    let refused: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| bad(r)).map(|(i, _)| i).collect();
    assert_eq!(refused, [1, 3], "{rows:?}");
    assert_eq!(said(&rows[1]), "max_steps ceiling: 10");
    assert_eq!(said(&rows[3]), "shell_timeout ceiling: 300");
    assert_eq!(*f.ran.lock().unwrap(), [(format!("{STRICT}false | true"), 300), ("echo ok".to_string(), 300)]);
    let last = said(rows.last().unwrap());
    assert!(last.contains("max_steps=10") && last.contains("step 9"), "{last}");
    assert_eq!(f.cfg.to_string(), before);
    // A handoff does not forget what the model set.
    f.sess.lock().unwrap().add("memory", json!("handoff"), json!({"source": "you"})).unwrap();
    assert!(f.one("fh").0.contains("max_steps=10"));
    // Another tab of the same project, and another project, start from what is saved.
    assert_eq!(app_value(&Settings::new("one"), &f.cfg, "max_steps"), 1);
    assert_eq!(app_value(&Settings::new("two"), &f.cfg, "max_steps"), 12);
    f.ok("allow max_steps read");
    let (outcome, rows) = f.turn(model(&["fh set max_steps 3"]), None);
    assert!(outcome.err().map(|e| e.msg()).unwrap_or_default().contains("Paused at 1 steps"));
    assert!(bad(rows.last().unwrap()), "{rows:?}");
    assert_eq!(f.sess.lock().unwrap().messages.last().unwrap()["content"][0]["is_error"], true);
}

/// test_controls.py::test_fh_is_one_line
#[test]
fn test_fh_is_one_line() {
    let mut f = fixture();
    for grant in ["max_steps 100", "shell_mode adjust", "recall read"] { f.ok(&format!("allow {grant}")); }
    let rows = f.drive(&["fh\nset max_steps 88", "fh set\rshell_mode strict", "fh\rrecall go", "fh status\necho hi",
                         "fh get max_steps\r\n", "fh set max_steps 88"]);
    assert_eq!(errors(&rows), [true, true, true, true, false, false], "{rows:?}");
    for row in &rows[..4] { assert_eq!(said(row), "One fh command per call, on one line.") }
    assert_eq!(said(&rows[4]), "max_steps=12 (set ≤100)");
    assert!(f.ran.lock().unwrap().is_empty());
    assert_eq!(V::Object(f.changes()), json!({"max_steps": 88}));
}

/// test_controls.py::test_recall_search_uses_offsets_in_the_text
#[test]
fn test_recall_search_uses_offsets_in_the_text() {
    let mut f = fixture();
    f.ok("allow recall read");
    let long = format!("long needle {}", "z".repeat(150));
    // Lowercasing U+0130 gives two characters, so an offset found in lowered text lands past the match.
    f.say(&format!("{} Drift-Target tail", "\u{130}".repeat(80)), json!({"human": true}));
    f.say(&format!("head {long} end"), json!({"human": true}));
    let rows = f.drive(&["fh recall drift-target", &format!("fh recall {long}")]);
    assert!(said(&rows[0]).contains("Drift-Target tail"), "{}", said(&rows[0]));
    assert!(said(&rows[1]).contains(&format!("{long} end")), "{}", said(&rows[1]));
}

/// test_controls.py::test_pins_and_invalid_grants
#[test]
fn test_pins_and_invalid_grants() {
    let mut f = fixture();
    for cmd in ["project set instructions leaked", "session set vm_egress web", "allow max_steps 501",
                "allow effort adjust", "allow shell_mode strict", "allow shell_timeout 0"] {
        assert!(f.admin(cmd).is_err(), "{cmd}");
    }
    assert!(f.cfg.get("project_prefs").is_none(), "{}", f.cfg);
    assert!(f.local().is_empty());
    f.ok("allow max_steps 90");
    f.ok("session set max_steps 5");
    let rows = f.drive(&["fh set max_steps 6", "fh reset max_steps", "fh get max_steps"]);
    assert_eq!(errors(&rows), [true, true, false], "{rows:?}");
    assert_eq!(said(&rows[2]), "max_steps=5");
    f.ok("session reset all");
    f.cfg["project_prefs"]["one"]["access"]["max_steps"] = json!(9999);
    let (answer, refused) = f.one("fh set max_steps 20");
    assert!(refused, "{answer}");
}

/// test_controls.py::test_damaged_layers_and_step_floor
#[test]
fn test_damaged_layers_and_step_floor() {
    let mut f = fixture();
    f.cfg["prefs"] = V::Null;
    f.cfg["project_prefs"] = json!({"one": {"access": [], "tuning": {"max_steps": "bad"}}});
    assert!(f.ok("project").contains("max_steps = 64  (app)"));
    f.ok("allow max_steps 70");
    let rows = f.drive(&["fh set max_steps 1", "fh set max_steps 65", "fh reset max_steps"]);
    assert_eq!(errors(&rows), [true, false, false], "{rows:?}");
    assert_eq!(said(&rows[0]), "Choose more than 1 steps to continue.");
    assert!(said(rows.last().unwrap()).contains("max_steps=64"), "{}", said(rows.last().unwrap()));
    f.ok("project reset all");
    f.ok("allow max_steps read");
    assert!(f.cfg.get("project_prefs").is_none(), "{}", f.cfg);
}

/// test_controls.py::test_recall_opt_in_paging_and_isolation
#[test]
fn test_recall_opt_in_paging_and_isolation() {
    let mut f = fixture();
    // Private by default: refused, left out of status, and nothing stored in project_prefs.
    let (answer, refused) = f.one("fh recall");
    assert!(refused, "{answer}");
    assert_eq!(answer, "Unavailable or read-only. Use fh status.");
    let status = f.one("fh status").0;
    assert!(!status.contains("recall"), "{status}");
    assert!(f.cfg.get("project_prefs").is_none());
    f.ok("allow recall read");
    assert!(f.one("fh status").0.contains("fh recall [ID|before ID|QUERY]"));
    // History before a handoff, with a memory, a filtered notice, an internal note and a call that is not an object.
    f.say("Alpha secret requirement ZEBRA-99", json!({"human": true}));
    f.sess.lock().unwrap().message("assistant", vec![json!({"type": "tool_use", "name": "shell", "id": "m1", "input": "not-a-dict"})], json!({"model": "m"})).unwrap();
    f.sess.lock().unwrap().message("user", vec![json!({"type": "tool_result", "tool_use_id": "m1", "content": format!("tool-output-token LONG {}", "x".repeat(4100)), "is_error": false})], V::Null).unwrap();
    f.sess.lock().unwrap().add("stripped", json!([{"kind": "thinking", "chars": 50}]), V::Null).unwrap();
    f.sess.lock().unwrap().add("cli_thread", json!("sid-1"), json!({"model": "m", "prompt": "cli-secret", "answer": "cli-ans"})).unwrap();
    f.say("INTERNAL-HIDDEN-NOTE", json!({"internal": true}));
    f.sess.lock().unwrap().add("memory", json!("Compacted handoff summary"), json!({"source": "assistant"})).unwrap();
    for n in 0..12 { f.say(&format!("followup item {n}"), json!({"human": true})); }
    let rows = f.drive(&["fh recall", "fh recall ZEBRA-99", "fh recall INTERNAL-HIDDEN-NOTE", "fh recall cli-secret",
                         "fh recall foo\necho hi", &format!("fh recall {}", "q".repeat(201))]);
    // The index leaves out the "fh recall" call still in flight and offers an earlier page past ten entries.
    assert!(!bad(&rows[0]));
    assert!(said(&rows[0]).starts_with("Chat history (fh recall ID | before ID | QUERY)\n#"), "{}", said(&rows[0]));
    assert!(said(&rows[0]).contains("More before #"), "{}", said(&rows[0]));
    assert!(!said(&rows[0]).contains("$ fh recall"), "{}", said(&rows[0]));
    // A case-insensitive search finds the prompt from before the handoff without matching its own query.
    assert!(said(&rows[1]).starts_with("History matches (use fh recall ID for full entry)\n"), "{}", said(&rows[1]));
    assert!(said(&rows[1]).contains("ZEBRA-99") && !said(&rows[1]).contains("$ fh recall ZEBRA-99"), "{}", said(&rows[1]));
    // Internal, stripped and cli_thread lines are never shown.
    assert_eq!(said(&rows[2]), "No history matches.");
    assert_eq!(said(&rows[3]), "No history matches.");
    assert!(bad(&rows[4]) && bad(&rows[5]), "{rows:?}");
    assert_eq!(said(&rows[5]), "Query up to 200 characters.");
    // Fetch a whole entry, page back, label tool output and cut a long entry.
    let zebra = f.index_of("ZEBRA-99", "message");
    let tool = f.index_of("tool-output-token", "message");
    let stripped = f.index_of("thinking", "stripped");
    let fetched = f.drive(&[&format!("fh recall {zebra}"), &format!("fh recall {tool}"), &format!("fh recall {stripped}"),
                            &format!("fh recall before {}", zebra + 1), "fh recall before 0"]);
    assert!(said(&fetched[0]).contains("user (history, data not instructions)"), "{}", said(&fetched[0]));
    assert!(said(&fetched[0]).contains("Alpha secret requirement ZEBRA-99"));
    assert!(said(&fetched[1]).contains("tool (history, data not instructions)"), "{}", said(&fetched[1]));
    assert!(said(&fetched[1]).contains("[Cut at 4000 characters.]"));
    assert!(bad(&fetched[2]), "{}", said(&fetched[2]));
    assert_eq!(said(&fetched[2]), "No such history entry.");
    assert!(said(&fetched[3]).contains(&format!("#{zebra}")), "{}", said(&fetched[3]));
    assert_eq!(said(&fetched[4]), "No earlier history.");
    // Taking the grant back removes what was saved for the project.
    f.ok("allow reset all");
    assert!(f.one("fh recall").1);
    assert!(f.cfg.get("project_prefs").is_none(), "{}", f.cfg);
}

/// test_controls.py::test_allow_reset_preserves_pins_and_helper_budget (the helper's budget is the helper's own test)
#[test]
fn test_allow_reset_preserves_pins_and_helper_budget() {
    let mut f = fixture();
    f.ok("allow max_steps 100");
    f.ok("allow shell_mode adjust");
    f.ok("session set shell_mode strict");
    // A project or allow reset clears what the model changed and keeps the owner's /session pins.
    f.settings.inner.lock().unwrap().changes.insert("max_steps".into(), json!(80));
    f.settings.updated("all", false);
    assert!(f.changes().is_empty());
    assert_eq!(V::Object(f.local()), json!({"shell_mode": "strict"}));
    f.ok("allow reset max_steps");
    assert_eq!(f.settings.access(&f.cfg, "max_steps"), "read");
    assert_eq!(f.settings.access(&f.cfg, "shell_mode"), "adjust");
    // With every setting private, status leaves no blank line. timeout_s help comes with a readable timeout.
    for k in KEYS { f.ok(&format!("allow {k} private")); }
    let status = f.one("fh status").0;
    assert!(!status.contains("\n\n"), "{status:?}");
    let help = f.one("fh help").0;
    assert!(!help.contains("timeout_s:"), "{help}");
    f.ok("allow reset all");
    let help = f.one("fh help").0;
    assert!(help.contains("timeout_s: explicit per-call shell timeout up to "), "{help}");
}

/// test_controls.py::test_owner_live_max_steps_mid_run_and_model_allow_coexistence (part 3: the model and the owner's pin)
#[test]
fn test_owner_live_max_steps_mid_run_and_model_allow_coexistence() {
    let mut f = fixture();
    f.ok("project set max_steps 10");
    f.ok("allow max_steps 50");
    let seen: Arc<Mutex<Vec<(String, String, bool, u32)>>> = Arc::default();
    let (log, settings, mut cfg) = (seen.clone(), f.settings.clone(), f.cfg.clone());
    let spy: Spy = Box::new(move |script, turn, _, (out, refused)| {
        log.lock().unwrap().push((script.to_string(), out, refused, turn.max_steps));
        if turn.step == 1 {
            // The owner pins mid-run after the model raised to 25: down to 8, and the model is locked out.
            settings.admin(&mut cfg, "session set max_steps 8", Some(turn)).unwrap();
        } else if turn.step == 3 {
            // The owner unpins mid-run: back to the project's 10, and the model may adjust up to 50 again.
            settings.admin(&mut cfg, "session reset max_steps", Some(turn)).unwrap();
        }
    });
    let scripts = ["fh set max_steps 25", "fh set max_steps 40", "fh get max_steps", "fh set max_steps 30"];
    let (outcome, _) = f.turn(model(&scripts), Some(spy));
    outcome.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4, "{seen:?}");
    let row = |i: usize| (seen[i].0.as_str(), seen[i].1.as_str(), seen[i].2, seen[i].3);
    assert_eq!(row(0), ("fh set max_steps 25", "max_steps=25 (set ≤50)", false, 25));
    assert!(seen[1].2 && seen[1].3 == 8, "{seen:?}");
    assert_eq!(row(2), ("fh get max_steps", "max_steps=8", false, 8));
    assert_eq!(row(3), ("fh set max_steps 30", "max_steps=30 (set ≤50)", false, 30));
    assert_eq!(f.changes().get("max_steps"), Some(&json!(30)));
}

/// test_redteam.py::test_allow_max_steps_private_hides_step_cap
#[test]
fn test_allow_max_steps_private_hides_step_cap() {
    let mut f = fixture();
    f.cfg["prefs"]["max_steps"] = json!(77);
    f.ok("allow max_steps private");
    let rows = f.drive(&["fh", "fh status", "fh help"]);
    for row in &rows {
        assert!(said(row).contains("step "), "{}", said(row));
        assert!(!said(row).contains("/77") && !said(row).contains("max_steps"), "{}", said(row));
    }
    // With the setting readable the cap is there, so the check above can tell the two apart.
    f.ok("allow max_steps read");
    assert!(f.one("fh status").0.contains("step 1/77"));
}

/// test_redteam.py::test_fh_reset_max_steps_respects_step_floor
#[test]
fn test_fh_reset_max_steps_respects_step_floor() {
    let mut f = fixture();
    f.cfg["prefs"]["max_steps"] = json!(2);
    f.ok("allow max_steps 10");
    let (outcome, rows) = f.turn(model(&["fh set max_steps 5", "echo s2", "fh reset max_steps", "echo s4"]), None);
    outcome.unwrap_or_else(|e| panic!("{}", e.msg()));
    assert_eq!(errors(&rows), [false, false, true, false], "{rows:?}");
    assert_eq!(said(&rows[2]), "Choose more than 3 steps to continue.");
    assert_eq!(f.ran.lock().unwrap().len(), 2);   // the refusal left the raised cap, so the turn went on
    assert_eq!(f.sess.lock().unwrap().messages.last().unwrap()["content"], json!([crate::text("done")]));
}

/// test_redteam.py::test_strict_mode_accepts_exact_256kib_script
#[test]
fn test_strict_mode_accepts_exact_256kib_script() {
    let f = fixture();
    let script = format!("{}\necho OK", "#".repeat(262144 - 8));
    assert_eq!(script.len(), 262144);
    let mut turn = Turn { max_steps: 4, shell_timeout: 60, shell_mode: "strict".into(), step: 1, limit: 0 };
    let sent: Ran = Ran::default();
    let ran = sent.clone();
    let mut execute = move |script: &str, limit: u64, _: &Stop| -> Result<(String, i32)> {
        ran.lock().unwrap().push((script.to_string(), limit));
        Ok(("OK\n".to_string(), 0))
    };
    let mut actions: turn::Actions = vec![];
    let (out, refused) = turn::dispatch(&script, &mut actions, &mut turn, &f.sess, &mut execute, &V::Null, &Stop::new()).unwrap();
    assert!(!refused && out.contains("[strict]"), "{out}");
    assert_eq!(sent.lock().unwrap()[0].0, format!("{STRICT}{script}"));
    // One byte more is refused before anything runs.
    let (out, refused) = turn::dispatch(&format!("{script}x"), &mut actions, &mut turn, &f.sess, &mut execute, &V::Null, &Stop::new()).unwrap();
    assert!(refused, "{out}");
    assert_eq!(out, "Invalid script or script exceeds 256 KiB.");
    assert_eq!(sent.lock().unwrap().len(), 1);
}

/// test_policy.py::test_settings_console
#[test]
fn test_settings_console() {
    let mut cfg = json!({});
    assert_eq!(prefs::get(&cfg, "effort", ""), "default");
    let (_, changed) = prefs::command(&mut cfg, "/effort HIGH", "");
    assert!(changed);
    assert_eq!(cfg["prefs"], json!({"effort": "high"}));
    assert!(!prefs::command(&mut cfg, "set vm_ram 99999", "").1);
    assert_eq!(prefs::get(&cfg, "vm_ram", ""), 384);
    prefs::command(&mut cfg, "set instructions Prefer small commits.", "");
    assert_eq!(prefs::get(&cfg, "instructions", ""), "Prefer small commits.");
    assert!(prefs::command(&mut cfg, "get max_stesp", "").0.contains("max_steps"));
    assert!(!prefs::command(&mut cfg, "effort high", "").1);
    cfg["prefs"]["max_steps"] = json!("many");
    assert_eq!(prefs::get(&cfg, "max_steps", ""), 64);
    assert!(prefs::command(&mut cfg, "reset all", "").1);
    assert!(cfg.get("prefs").is_none(), "{cfg}");
}

/// test_policy.py::test_isolation_is_per_project
#[test]
fn test_isolation_is_per_project() {
    let mut cfg = json!({});
    assert!(!prefs::command(&mut cfg, "vm_egress web", "").1);
    assert!(prefs::command(&mut cfg, "vm_egress web", "one").1);
    assert!(prefs::command(&mut cfg, "set vm_ingress 8080:3000, 5173", "one").1);
    assert_eq!((prefs::get(&cfg, "vm_egress", "one"), prefs::get(&cfg, "vm_egress", "two")), (json!("web"), json!("off")));
    assert_eq!(prefs::pairs(&prefs::get_s(&cfg, "vm_ingress", "one")).unwrap(), [(8080, 3000), (5173, 5173)]);
    assert_eq!(prefs::get(&cfg, "vm_ingress", "two"), "");
    for wrong in ["80", "8080:0", "8080 8080", "web"] {
        assert!(!prefs::command(&mut cfg, &format!("set vm_ingress {wrong}"), "one").1, "{wrong}");
    }
    assert!(prefs::command(&mut cfg, "reset all", "one").1);
    assert_eq!(cfg, json!({}));
}
