//! test_claude.py::test_window and test_window_keeps_cache_past_an_hour: the App with the installed Claude Code client.
//! The test's own PC, the stand-in for the API and the guard are those of claude_client.rs.
//! freehand-tests.exe --ignored --test-threads=1 ported_claude_client
use super::*;
use crate::claude_native::ported_claude_client::{count, kept_id, script, Pc, HAIKU};
use std::{cell::RefCell, rc::Rc};

/// A window with a box to type in. What it shows is kept. An error box or another window is a fault.
#[derive(Clone, Default)]
struct Page(Rc<RefCell<(String, String)>>);
impl Page {
    fn shown(&self) -> String { self.0.borrow().1.clone() }
}
impl View for Page {
    fn write(&mut self, t: &str, _: &[&'static str]) { self.0.borrow_mut().1 += t }
    fn clear(&mut self) { self.0.borrow_mut().1.clear() }
    fn status(&mut self, _: &str) {}
    fn meter(&mut self, _: &str) {}
    fn vm(&mut self, _: &str) {}
    fn title(&mut self, _: &str) {}
    fn projects(&mut self, _: &[String], _: Option<usize>) {}
    fn chats(&mut self, _: &[String], _: Option<usize>) {}
    fn face(&mut self, _: bool, _: bool) {}
    fn models(&mut self, _: &[String], _: &str) {}
    fn effort(&mut self, _: &[String], _: &str, _: bool) {}
    fn input(&self) -> String { self.0.borrow().0.clone() }
    fn clear_input(&mut self) { self.0.borrow_mut().0.clear() }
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

/// The App on the test's own PC, with Haiku on the Claude Code route. It has no VM.
struct Desk { app: App, page: Page }
impl Desk {
    fn open(pc: &Pc) -> Desk {
        let page = Page::default();
        let mut app = App::new(Box::new(page.clone()), Host { data: pc.root.join("data"), seal: Arc::new(Plain),
            paths: Paths { ssh: pc.root.join("no-ssh"), runtime: pc.root.join("no-vm") },
            // With an endpoint of its own the App does not look for the owner's sign-in.
            endpoint: Some((false, "127.0.0.1".into(), 9)) }).unwrap();
        app.choose("Haiku 5.5 (Claude Code)");
        assert_eq!(provider::resolve(&app.config, &app.selected), Some(("Claude Code".into(), HAIKU.into())));
        Desk { app, page }
    }
    /// Lets the window work until this holds.
    fn until(&mut self, done: impl Fn(&App) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&self.app) {
            assert!(Instant::now() < end, "{}", self.page.shown());
            thread::sleep(Duration::from_millis(10));
            self.app.poll();
        }
    }
    /// Types a prompt, sends it and waits for the answer.
    fn say(&mut self, prompt: &str) {
        self.page.0.borrow_mut().0 = prompt.into();
        self.app.send();
        assert!(self.app.busy, "{}", self.page.shown());
        self.until(|a| !a.busy);
        assert_eq!(words(&self.app.session().lock().unwrap().messages.last().unwrap()["content"]), "VM_OK", "{}", self.page.shown());
    }
    /// The native conversation the chat's ledger names.
    fn conversation(&self) -> String { s(&self.app.session().lock().unwrap().claude_cursor["id"]).to_string() }
}
impl Drop for Desk {
    fn drop(&mut self) {
        self.app.quit();
        // App::new set it to a file in this test's folder.
        *organic::LOG.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// test_claude.py::test_window. The first turn's command is "fh status", which the App answers itself: Bash would start the VM.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_window() {
    let pc = Pc::new();
    let mut d = Desk::open(&pc);
    pc.api.says(vec![script("toolu_01", "fh status")]);
    d.say("desktop-first");
    let (client, sid) = (pc.clients(), d.conversation());
    assert_eq!(client.len(), 1);
    assert_eq!(count(&pc.api.last()["messages"], "Haiku 5.5 (Claude Code) · Alpine Linux · context ~"), 1);
    let said = d.app.command("/claude session");
    assert!(said.starts_with(&format!("Live · {sid}\n")), "{said}");
    d.say("desktop-second");
    // The same process answered.
    assert_eq!(pc.clients(), client);
    let chat = d.app.chat.clone();
    d.app.new_chat();
    assert!(pc.clients().is_empty());
    assert!(d.app.session().lock().unwrap().claude_cursor.is_null());
    d.app.load(&chat).unwrap();
    let said = d.app.command("/claude session");
    assert!(said.starts_with(&format!("Saved · {sid}\n")), "{said}");
    d.say("desktop-reopened");
    assert_eq!(d.conversation(), sid);
    assert_eq!(pc.api.sent().len(), 4);
    let said = d.app.command("/claude session");
    assert!(said.contains("chat totals 284 tokens read from cache"), "{said}");
    assert_eq!(count(&pc.api.last()["messages"], "desktop-first"), 1);
    d.app.command("handoff_writer self");
    // The preview is, word for word, the system prompt the API was given behind the client's identity line.
    assert_eq!(d.app.command("/prompt").split_once('\n').expect("a preview").1, s(&pc.api.last()["system"][1]["text"]));
    // "Summarize now". The conversation writes its own handoff, on the prefix the API has cached.
    d.app.summarize();
    d.until(|a| !a.busy);
    assert_eq!(d.app.session().lock().unwrap().memory, "VM_OK", "{}", d.page.shown());
    let sent = pc.api.sent();
    assert_eq!(sent.len(), 5);
    assert_eq!(sent[4]["system"], sent[3]["system"]);
    assert_eq!(sent[4]["messages"][0], sent[3]["messages"][0]);
    assert_eq!(count(&sent[4]["messages"], "<transcript>"), 0);
}

/// test_claude.py::test_window_keeps_cache_past_an_hour
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_window_keeps_cache_past_an_hour() {
    let pc = Pc::new();
    let data = pc.root.join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("settings.json"), r#"{"prefs": {"claude_cache": 1440}}"#).unwrap();
    let mut d = Desk::open(&pc);
    d.say("warm-first");
    let chat = d.app.chat.clone();
    let first = d.app.warm[&chat].request.clone();
    assert_eq!(kept_id(&first), d.conversation());
    assert_eq!(d.app.cache_lifetime(), Duration::from_secs(1440 * 60));
    // Nothing is sent until the cache is close to lapsing.
    d.app.keep_at = Instant::now();
    d.app.keep(Instant::now());
    assert!(d.app.keeping.is_none());
    assert_eq!(pc.api.sent().len(), 1);
    // Fifty minutes later.
    d.app.keep_at = Instant::now();
    d.app.keep(Instant::now() + claude_native::KEEP);
    assert!(d.app.keeping.is_some());
    d.until(|a| a.keeping.is_none());
    assert_eq!(d.app.warm[&chat].count, 1);
    let sent = pc.api.sent();
    assert_eq!((sent.len(), count(&sent[1]["messages"], "Cache refresh only.")), (2, 1));
    let said = d.app.command("/claude session");
    assert!(said.contains("1 refreshes so far read 71 tokens"), "{said}");
    assert!(!d.page.shown().contains("Cache refresh only."));
    assert_eq!(d.app.session().lock().unwrap().tokens, 196);   // The chat's own counters are untouched.
    // A new turn in the chat starts the clock again. Lowering the time to an hour or less stops the refreshes.
    d.say("warm-second");
    let kept = &d.app.warm[&chat];
    assert!(!Arc::ptr_eq(&kept.request, &first) && kept.count == 0);
    let said = d.app.command("set claude_cache 60");
    assert!(said.contains("claude_cache = 60"), "{said}");
    assert!(d.app.warm.is_empty());
    d.say("warm-third");
    assert!(d.app.warm.is_empty());
    assert_eq!(pc.api.sent().len(), 4);
}
