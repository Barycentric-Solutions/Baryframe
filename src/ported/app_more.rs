//! test_wiring.py, test_benchmark.py: what app.rs does with refresh, export, evidence and permission changes.
use super::*;
use std::cell::RefCell;

// ---- a window that records what it is shown ----
#[derive(Default, Clone)]
struct Seen { written: String, statuses: Vec<String>, info: String, projects: (Vec<String>, Option<usize>), chats: (Vec<String>, Option<usize>) }
thread_local!{ static SEEN: RefCell<Seen> = Default::default(); }
fn note_down(f: impl FnOnce(&mut Seen)) { SEEN.with(|s| f(&mut s.borrow_mut())) }
fn seen() -> Seen { SEEN.with(|s| s.borrow().clone()) }

struct Window;
impl View for Window {
    fn write(&mut self, t: &str, _: &[&'static str]) { note_down(|s| s.written.push_str(t)) }
    fn clear(&mut self) {}
    fn status(&mut self, t: &str) { note_down(|s| s.statuses.push(t.to_string())) }
    fn meter(&mut self, _: &str) {}
    fn vm(&mut self, _: &str) {}
    fn title(&mut self, _: &str) {}
    fn projects(&mut self, rows: &[String], at: Option<usize>) { note_down(|s| s.projects = (rows.to_vec(), at)) }
    fn chats(&mut self, rows: &[String], at: Option<usize>) { note_down(|s| s.chats = (rows.to_vec(), at)) }
    fn face(&mut self, _: bool, _: bool) {}
    fn models(&mut self, _: &[String], _: &str) {}
    fn effort(&mut self, _: &[String], _: &str, _: bool) {}
    fn input(&self) -> String { String::new() }
    fn clear_input(&mut self) {}
    fn tools(&mut self, _: bool) {}
    fn font(&mut self, _: i64) {}
    fn info(&mut self, title: &str, t: &str) { note_down(|s| s.info = format!("{title}: {t}")) }
    fn error(&mut self, t: &str) { panic!("{t}") }
    fn open(&mut self, _: Dialog) {}
    fn destroy(&mut self) {}
}
struct Plain;
impl Seal for Plain {
    fn protect(&self, b: &[u8]) -> io::Result<Vec<u8>> { Ok(b.to_vec()) }
    fn unprotect(&self, b: &[u8]) -> io::Result<Vec<u8>> { Ok(b.to_vec()) }
}

struct Tmp(PathBuf);
// safe_rmtree clears the read-only attribute evidence files carry.
impl Drop for Tmp { fn drop(&mut self) { let _ = lifecycle::safe_rmtree(&self.0); } }

/// An app on a new profile. Its VM tools are whatever lies in <root>/tools, so there are none until fake_tools().
fn desk() -> (App, Tmp) {
    SEEN.with(|s| *s.borrow_mut() = Seen::default());
    let tmp = Tmp(std::env::temp_dir().join(format!("bf-app-more-{}", token_hex(9))));
    let tools = tmp.0.join("tools");
    let host = Host { data: tmp.0.join("data"), seal: Arc::new(Plain), paths: Paths { ssh: tools.join("ssh"), runtime: tools.join("runtime") }, endpoint: None };
    (App::new(Box::new(Window), host).unwrap(), tmp)
}
fn settle(a: &mut App) {
    let till = Instant::now() + Duration::from_secs(60);
    while a.engaged() && Instant::now() < till { thread::sleep(Duration::from_millis(10)); a.poll(); }
    assert!(!a.engaged(), "the desktop stayed busy");
}
/// One typed message and one answer that left a native conversation behind.
fn conversation(a: &App, id: &str) {
    let session = a.session();
    let mut s = session.lock().unwrap();
    s.message("user", vec![json!({"type": "text", "text": "look at the logs"})], json!({"human": true})).unwrap();
    s.message("assistant", vec![json!({"type": "text", "text": "ok"})], json!({"claude": {"id": id, "binding": "b", "count": 2}})).unwrap();
}
/// (the last event is internal, its text, the Claude conversation id, how many claude_pending events)
fn ledger_end(a: &App) -> (bool, String, V, usize) {
    let session = a.session();
    let s = session.lock().unwrap();
    let last = s.events.last().unwrap();
    assert_eq!(s.messages.last(), Some(&last["value"]));
    (last["internal"] == true, pystr(&last["value"]["content"][0]["text"]), s.claude_cursor["id"].clone(),
     s.events.iter().filter(|e| e["kind"] == "claude_pending").count())
}
fn write_set(folder: &Path, name: &str) {
    let w = folder.join("evidence");
    fs::create_dir_all(&w).unwrap();
    let (image, manifest) = (format!("img-{name}"), format!("{}  files/x.txt\n", "a".repeat(64)));
    fs::write(w.join(format!("{name}.raw")), &image).unwrap();
    fs::write(w.join(format!("{name}.sha256")), &manifest).unwrap();
    let record = json!({"format": evidence::FORMAT, "name": name, "created": "2026-12-14T00:00:00+00:00", "source": "fixture", "files": 1, "bytes": 4,
        "folders": 0, "manifest_sha256": guest::sha256_hex(manifest.as_bytes()), "image_sha256": guest::sha256_hex(image.as_bytes()), "image_bytes": image.len()});
    fs::write(w.join(format!("{name}.json")), record.to_string()).unwrap();
    for part in ["raw", "sha256"] { evidence::readonly(&w.join(format!("{name}.{part}")), true).unwrap(); }
}

#[cfg(unix)]
fn fake_tools(tmp: &Tmp) {
    let tools = tmp.0.join("tools");
    stand_ins(&tools, &tools.join("ssh"), &tools.join("runtime"));
    for (name, body) in [("app.py", "print(1)\n"), ("dir/notes.txt", "verified artifact\n"), ("readme.md", "hello\n")] {
        fs::write(tools.join("guest").join(name), body).unwrap();
    }
}
/// Shell scripts that stand in for QEMU and OpenSSH, so a VM "boots" on the Linux test machine. The guest's /data/project is
/// <state>/guest. A shell call prints nothing: <state>/ran gets the script the guest was given, then its time limit and file
/// size. QEMU exits when the guest is told to stop, or by itself after ten seconds.
#[cfg(unix)]
pub(super) fn stand_ins(state: &Path, ssh: &Path, runtime: &Path) {
    let guest = state.join("guest/dir");
    for dir in [ssh, runtime, &guest] { fs::create_dir_all(dir).unwrap(); }
    let t = state.display();
    let keygen = "for a in \"$@\"; do last=$a; done\necho 'ssh-ed25519 AAAAfixture fixture' > \"$last.pub\"\n: > \"$last\"\n".to_string();
    let client = format!("for a in \"$@\"; do last=$a; done\ncase \"$last\" in\n'touch /tmp/freehand-stop') : > '{t}/stop' ;;\n\
        *'exec /usr/bin/python3 '*) limits=${{last##*\"' \"}}; {{ /bin/cat; printf '\\n[%s]\\n' \"$limits\"; }} >> '{t}/ran' ;;\n\
        *'tar -cf - .'*) exec /bin/tar -C '{t}/guest' -cf - . ;;\n*'tar -xf -'*|'cat >/dev/null') exec /bin/cat >/dev/null ;;\nesac\nexit 0\n");
    let qemu = format!("for a in \"$@\"; do case \"$a\" in file:*) log=${{a#file:}} ;; esac; done\n/bin/rm -f '{t}/stop'\n\
        printf 'FREEHAND_HOST ssh-ed25519 AAAA\\nFREEHAND_EVIDENCE_SEALED\\nFREEHAND_STOPPED\\n' > \"$log\"\n\
        i=0\nwhile [ ! -f '{t}/stop' ] && [ $i -lt 200 ]; do /bin/sleep 0.05; i=$((i+1)); done\n");
    for (exe, body) in [(ssh.join("ssh-keygen.exe"), keygen), (ssh.join("ssh.exe"), client), (runtime.join("qemu-system-x86_64.exe"), qemu)] {
        let draft = exe.with_extension("draft");
        fs::write(&draft, format!("#!/bin/sh\n{body}")).unwrap();
        // Another process writes the program file: a file this process holds open for writing cannot be run.
        assert!(std::process::Command::new("/usr/bin/install").args(["-m", "755"]).arg(&draft).arg(&exe).status().unwrap().success());
    }
}

/// test_schedule.py::test_strict_shell_is_opt_in. The owner's command reaches the guest as it was typed, and with the strict lines
/// in front only when that was chosen. An empty one runs nothing.
#[cfg(unix)]
#[test]
fn test_strict_shell_is_opt_in() {
    let (mut a, tmp) = desk();
    fake_tools(&tmp);
    assert!(!a.shell_run(" \n", true) && !a.busy);
    for strict in [false, true] {
        assert!(a.shell_run(" false | true\n", strict));
        settle(&mut a);
    }
    let ran = fs::read_to_string(tmp.0.join("tools/ran")).unwrap_or_else(|e| panic!("{e}: {}", seen().written));
    assert_eq!(ran, format!("false | true\n[120 16]\n{}false | true\n[120 16]\n", prompt::STRICT));
    a.machine.clone().unwrap().close().unwrap();
}

/// test_wiring.py::test_refresh_rescans_and_keeps_selection_without_touching_run_or_vm
#[test]
fn test_refresh_rescans_and_keeps_selection_without_touching_run_or_vm() {
    let (mut a, tmp) = desk();
    let data = tmp.0.join("data");
    let (folder, chat, session, machine) = (a.folder.clone().unwrap(), a.chat.clone(), a.session(), a.machine.clone().unwrap());
    let (other, dot) = (data.join("b0b0b0b0b0"), data.join(".staged"));
    for (at, name) in [(&other, "Other"), (&dot, "IgnoredDot")] {
        fs::create_dir(at).unwrap();
        fs::write(at.join("project.json"), json!({"name": name}).to_string()).unwrap();
    }
    let set = folder.join("evidence").join("ev1");
    fs::create_dir_all(&set).unwrap();
    let later = folder.join("feedfacefeedfacefe.jsonl");
    // The ledger as Python and the app write it, with a space after each colon.
    let line = json!({"kind": "message", "value": {"role": "user", "content": [{"type": "text", "text": "later"}]}, "human": true});
    fs::write(&later, dumps(&line) + "\n").unwrap();
    // A run in progress, an awake VM and a cache refresh under way.
    machine.0.awake.store(true, Ordering::SeqCst);
    let keeping = Stop::new();
    a.keeping = Some((chat.clone(), keeping.clone()));
    a.busy = true;

    a.rescan();

    assert!(a.busy);
    assert!(machine.awake() && !keeping.is_set() && a.sleeping == 0 && a.done.is_none());
    assert!(set.is_dir());
    let s = seen();
    assert!(s.projects.0.iter().any(|r| r.contains("Other")), "{:?}", s.projects.0);
    assert!(!s.projects.0.iter().any(|r| r.contains("IgnoredDot")), "{:?}", s.projects.0);
    assert!(!profile::active(&data).contains(&dot) && profile::active(&data).contains(&other));
    assert_eq!((a.folder.as_ref(), &a.chat), (Some(&folder), &chat));
    assert!(Arc::ptr_eq(&a.session(), &session) && a.machine.as_ref().is_some_and(|m| m.same(&machine)));
    assert_eq!(s.projects.1, a.paths.iter().position(|r| matches!(r, sidebar::Row::Project(p) if *p == folder)));
    assert!(a.files.contains(&later) && a.files.contains(&chat), "{:?}", a.files);
    assert_eq!(s.chats.1, a.files.iter().position(|p| *p == chat));
    assert!(s.chats.0.iter().any(|r| r.contains("later")), "{:?}", s.chats.0);
    // Idle, where a VM could be put to sleep at once: Refresh starts no work and keeps the VM.
    a.busy = false;
    a.rescan();
    assert!(!a.busy && a.sleeping == 0 && machine.awake() && !keeping.is_set(), "Refresh started work");
    assert!(a.machine.as_ref().is_some_and(|m| m.same(&machine)));
    machine.0.awake.store(false, Ordering::SeqCst);
}

/// test_wiring.py::test_export_offers_verified_freeze_or_plain_export. The window's yes or no picks export_freeze or export.
#[cfg(unix)]
#[test]
fn test_export_offers_verified_freeze_or_plain_export() {
    let (mut a, tmp) = desk();
    fake_tools(&tmp);
    let out = tmp.0.join("out");
    fs::create_dir(&out).unwrap();
    let (plain, frozen) = (out.join("plain.zip"), out.join("frozen.zip"));

    a.export(plain.clone());
    settle(&mut a);
    let mut names = archive::ZipRead::open(&plain).unwrap_or_else(|e| panic!("{e}: {}", seen().written)).names();
    names.sort();
    assert_eq!(names, ["app.py", "dir/notes.txt", "readme.md"]);
    assert!(seen().written.contains(&format!("Exported 3 files to {}", plain.display())), "{}", seen().written);
    assert!(!out.join("plain.zip.sha256").exists());

    a.export_freeze(frozen.clone());
    settle(&mut a);
    let checked = lifecycle::verify_freeze(&frozen, true).unwrap_or_else(|e| panic!("{}: {}", e.msg(), seen().written));
    assert_eq!((&checked["ok"], &checked["files"]), (&json!(true), &json!(3)));
    let sha = s(&checked["zip_sha256"]);
    assert!(seen().written.contains(&format!("Verified freeze: 3 files, archive SHA-256 {}", &sha[..16])), "{}", seen().written);
    assert!(seen().written.contains("frozen.zip.sha256"));

    // An existing archive is kept.
    let kept = fs::read(&plain).unwrap();
    a.export(plain.clone());
    assert_eq!(seen().info, "Export: Choose a new filename to preserve the existing archive.");
    assert!(!a.busy);
    assert_eq!(fs::read(&plain).unwrap(), kept);
    a.machine.clone().unwrap().close().unwrap();
}

/// app.py export(): the notice gives the first 16 characters of the archive's SHA-256.
#[cfg(unix)]
#[test]
fn test_freeze_notice_shortens_the_digest() {
    let (mut a, tmp) = desk();
    fake_tools(&tmp);
    let frozen = tmp.0.join("frozen.zip");
    a.export_freeze(frozen.clone());
    settle(&mut a);
    let sha = guest::sha256_file(&frozen).unwrap();
    assert!(seen().written.contains(&sha[..16]) && !seen().written.contains(&sha), "{}", seen().written);
    a.machine.clone().unwrap().close().unwrap();
}

#[cfg(unix)]
fn add_logs(a: &mut App, tmp: &Tmp) {
    fake_tools(tmp);
    let src = tmp.0.join("src");
    fs::create_dir(&src).unwrap();
    for name in ["a.log", "b.log", "c.log"] { fs::write(src.join(name), name).unwrap(); }
    conversation(a, "sid1");
    a.evidence_update("logs".into(), Some(src));
    settle(a);
}

/// test_wiring.py::test_evidence_add_appends_notice_and_keeps_native_conversation and
/// test_benchmark.py::test_evidence_add_preserves_machine_note_and_native_binding
#[cfg(unix)]
#[test]
fn test_evidence_add_appends_notice_and_keeps_native_conversation() {
    let (mut a, tmp) = desk();
    let machine = a.machine.clone().unwrap();
    let before = machine.with(|m| m.note()).unwrap();
    add_logs(&mut a, &tmp);
    let s = seen();
    assert_eq!(evidence::names(a.folder.as_ref().unwrap()).unwrap(), ["logs"], "{}", s.written);
    let stages: Vec<&str> = s.statuses.iter().map(String::as_str)
        .filter(|t| ["Hashing", "Building", "Sealing"].iter().any(|w| t.contains(w))).collect();
    assert_eq!(stages.len(), 3, "{:?}", s.statuses);
    for (shown, word) in stages.iter().zip(["Hashing evidence files", "Building evidence image", "Sealing evidence image"]) {
        assert!(shown.contains(word), "{:?}", stages);
    }
    // The static system note does not change, so a native conversation stays bound to it.
    assert_eq!(machine.with(|m| m.note()).unwrap(), before);
    let (internal, text, id, pending) = ledger_end(&a);
    assert!(internal && text.contains("mounted read-only at /evidence/logs: 3 files"), "{text}");
    assert_eq!((id, pending), (json!("sid1"), 0), "appended, not rebuilt");
    assert!(s.written.contains("Evidence set logs: 3 files, "), "{}", s.written);
    assert!(s.written.contains("read-only at /evidence/logs. Manifest SHA-256 "), "{}", s.written);
}

/// app.py evidence(): progress names the set, and the final notice gives its size.
#[cfg(unix)]
#[test]
fn test_evidence_progress_names_the_set_and_size() {
    let (mut a, tmp) = desk();
    add_logs(&mut a, &tmp);
    let s = seen();
    assert!(s.statuses.iter().any(|t| t.contains("Evidence ") && t.contains("logs")), "{:?}", s.statuses);
    assert!(s.written.contains("Evidence set logs: 3 files, 0.0 MiB, read-only at /evidence/logs."), "{}", s.written);
}

/// test_wiring.py::test_evidence_remove_and_permission_change_trigger_safe_reset
#[test]
fn test_evidence_remove_and_permission_change_trigger_safe_reset() {
    let (mut a, _tmp) = desk();
    let folder = a.folder.clone().unwrap();
    conversation(&a, "sid1");
    write_set(&folder, "logs");

    a.evidence_update("logs".into(), None);
    settle(&mut a);
    assert!(evidence::names(&folder).unwrap().is_empty(), "{}", seen().written);
    let (internal, text, id, pending) = ledger_end(&a);
    assert!(internal && text.contains("was removed by the owner"), "{text}");
    assert_eq!((id, pending), (V::Null, 1));
    assert!(seen().written.contains("Removed evidence set logs."), "{}", seen().written);

    conversation(&a, "sid2");
    let said = a.command("/set vm_egress web");
    assert!(said.contains("vm_egress = web"), "{said}");
    let session = a.session();
    let s = session.lock().unwrap();
    assert_eq!(s.claude_cursor, V::Null);
    assert_eq!(s.events.iter().filter(|e| e["kind"] == "claude_pending").count(), 2);
}

/// test_wiring.py: once the owner has confirmed it in the window, the chat names what is being done and what came of it.
#[test]
fn test_evidence_remove_command_reply() {
    let (mut a, _tmp) = desk();
    write_set(a.folder.as_ref().unwrap(), "logs");
    assert_eq!(a.command("/evidence remove logs"), "Confirm the evidence change in the window.");
    a.evidence_update("logs".into(), None);
    settle(&mut a);
    assert!(seen().written.ends_with("Removing logs.\nRemoved evidence set logs.\n"), "{}", seen().written);
}

/// app.py evidence(): the three answers that change nothing.
#[test]
fn test_evidence_command_words() {
    let (mut a, _tmp) = desk();
    write_set(a.folder.as_ref().unwrap(), "docs");
    let exists = a.command("/evidence add docs");
    let usage = a.command("/evidence purge docs");
    a.busy = true;
    let busy = a.command("/evidence add more");
    a.busy = false;
    assert_eq!([exists, usage, busy], [
        "Evidence set docs already exists. Remove it first or choose another name.",
        "Type evidence, evidence add <name>, evidence remove <name> or evidence verify <name>.",
        "FreeHand is busy. Try again when the current task finishes.",
    ]);
}

/// The parts of the same command that agree: list, a missing set, and a damaged record that fails closed.
#[test]
fn test_evidence_command_lists_and_fails_closed() {
    let (mut a, _tmp) = desk();
    let folder = a.folder.clone().unwrap();
    assert!(a.command("/evidence").starts_with("No evidence sets in this project."));
    write_set(&folder, "docs");
    assert!(a.command("/evidence list").contains("/evidence/docs"));
    assert_eq!(a.command("/evidence remove gone"), "No evidence set named gone.");
    assert_eq!(a.command("/evidence verify gone"), "No evidence set named gone.");
    fs::write(folder.join("evidence").join("docs.json"), "{broken").unwrap();
    let said = a.command("/evidence list");
    assert!(said.contains("Invalid record docs.json"), "{said}");
}

/// app.py drop(): a removal that fails says the set is not fully gone, and keeps the native conversation.
#[cfg(unix)]
#[test]
fn test_failed_evidence_removal_keeps_the_conversation() {
    use std::os::unix::fs::PermissionsExt;
    let (mut a, _tmp) = desk();
    let folder = a.folder.clone().unwrap();
    conversation(&a, "sid1");
    write_set(&folder, "logs");
    let w = folder.join("evidence");
    fs::set_permissions(&w, fs::Permissions::from_mode(0o500)).unwrap();
    a.evidence_update("logs".into(), None);
    settle(&mut a);
    fs::set_permissions(&w, fs::Permissions::from_mode(0o700)).unwrap();
    let id = a.session().lock().unwrap().claude_cursor["id"].clone();
    let written = seen().written;
    assert_eq!((id, written.contains("Evidence set logs was not fully removed.")), (json!("sid1"), true), "{written}");
}

#[path = "kept_caches.rs"]
mod kept_caches;
