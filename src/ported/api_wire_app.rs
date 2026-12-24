//! The /prompt preview against what a turn is given, and the memory choice (test_connections.py).
use super::*;

/// A window that shows nothing. An error box is a fault.
struct Still;
impl View for Still {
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
    fn open(&mut self, _: Dialog) { panic!("no window is asked for") }
    fn destroy(&mut self) {}
}
struct Plain;
impl Seal for Plain {
    fn protect(&self, b: &[u8]) -> io::Result<Vec<u8>> { Ok(b.to_vec()) }
    fn unprotect(&self, b: &[u8]) -> io::Result<Vec<u8>> { Ok(b.to_vec()) }
}
struct Dir(PathBuf);
impl Drop for Dir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
fn open(model: &str) -> (Dir, App) {
    let dir = Dir(std::env::temp_dir().join(format!("baryframe-apiwire-app-{}", token_hex(9))));
    let app = App::new(Box::new(Still), Host { data: dir.0.clone(), seal: Arc::new(Plain),
        paths: Paths { ssh: dir.0.join("no-ssh"), runtime: dir.0.join("no-vm") }, endpoint: Some((false, "127.0.0.1".into(), 9)) }).unwrap();
    let mut app = app;
    app.choose(model);
    (dir, app)
}
fn preview(app: &mut App) -> String { app.command("/prompt").split_once('\n').expect("a preview").1.to_string() }

/// test_connections.py::test_prompt_preview_and_memory_choice
/// On the Anthropic API, where Python adds no client sentence.
#[test]
fn test_prompt_preview_and_memory_choice() {
    let (dir, mut app) = open(&provider::label_for("Anthropic", provider::MODELS[1].1));
    profile::set_credential(&dir.0, &Plain, "Anthropic", "fixture-only", "").unwrap();
    app.command("instructions Preserve my formatting.");
    let expected = format!("{}\n\nInstructions from the user:\nPreserve my formatting.", crate::prompt::SYSTEM);
    assert_eq!(preview(&mut app), format!("{expected} Shell \"fh\" for limits, wake."));
    // A preview makes no client and writes nothing.
    assert!(app.client.is_none());
    app.command("wake_timers user");
    assert_eq!(preview(&mut app), format!("{expected} Shell \"fh\" for limits."));
    app.command("session_controls off");
    assert_eq!(preview(&mut app), expected);
    assert!(app.client.is_none() && app.session().lock().unwrap().events.is_empty());
    // What was previewed is what a turn's client is given.
    let (_, client, _) = app.equip(true).expect("a client");
    assert_eq!(client.active.system(), expected);
    assert!(app.session().lock().unwrap().events.is_empty());
    // "Current model" in Models & keys.
    app.save_policies("Off", "self", "Anthropic", "auto", "auto").unwrap();
    let saved: V = serde_json::from_slice(&fs::read(dir.0.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["prefs"]["handoff_writer"], "self");
}

/// test_connections.py::test_prompt_preview_and_memory_choice
/// Python shows a Claude Code model the client sentence it sends.
#[test]
fn the_preview_of_a_claude_code_model_has_the_client_sentence() {
    let (_dir, mut app) = open(&provider::label_for("Claude Code", provider::MODELS[1].1));
    app.command("instructions Preserve my formatting.");
    let expected = format!("{} # Environment describes the client only, not the workspace.\n\nInstructions from the user:\nPreserve my formatting.", crate::prompt::SYSTEM);
    assert_eq!(preview(&mut app), format!("{expected} Shell \"fh\" for limits, wake."));
}
