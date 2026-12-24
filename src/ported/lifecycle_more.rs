//! test_projects.py: what archive, restore, trash, purge and freeze leave behind.
use super::*;
use std::cell::Cell;

const NOW: f64 = 1_797_000_000.0;

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("bf-life-more-{}", crate::token_hex(9)));
        fs::create_dir(&p).unwrap();
        Tmp(p)
    }
}
// safe_rmtree clears the read-only attribute the evidence files carry.
impl Drop for Tmp { fn drop(&mut self) { let _ = safe_rmtree(&self.0); } }

/// The VM as lifecycle sees it: close is counted, export writes the given workspace files.
#[derive(Default)]
struct Machine { closed: Cell<usize>, files: Vec<(&'static str, &'static str)> }
impl Vm for Machine {
    fn seed(&self, _: &Path) -> Result<u64> { panic!("nothing is copied into the VM here") }
    fn execute(&self, _: &str, _: u64) -> Result<(String, i32)> { panic!("nothing runs in the VM here") }
    fn close(&self) -> Result<()> { self.closed.set(self.closed.get() + 1); Ok(()) }
    fn export(&self, path: &Path) -> Result<u64> {
        let mut z = archive::Zip::new(fs::File::create(path).map_err(io)?);
        for (name, body) in &self.files { z.writestr(name, body.as_bytes()).map_err(io)?; }
        z.close().map_err(io)?;
        Ok(self.files.len() as u64)
    }
}

/// test_projects.py _make_project
fn project(data: &Path, id: &str, name: &str, with_evidence: bool) -> PathBuf {
    let folder = data.join(id);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("project.json"), json!({"name": name}).to_string()).unwrap();
    fs::write(folder.join("project.raw"), format!("disk-bytes-{id}")).unwrap();
    let one = json!({"kind": "message", "value": {"role": "user", "content": [{"type": "text", "text": "hello"}]}, "human": true});
    let two = json!({"kind": "message", "value": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]}, "claude": {"id": "cur-123"}});
    fs::write(folder.join("aa11bb.jsonl"), format!("{one}\n{two}\n")).unwrap();
    if with_evidence {
        let set = folder.join("evidence");
        fs::create_dir(&set).unwrap();
        let raw = b"sealed-ext4-bytes";
        let manifest = format!("{}  files/a.txt\n", "0".repeat(64));
        fs::write(set.join("docs.raw"), raw).unwrap();
        fs::write(set.join("docs.sha256"), &manifest).unwrap();
        let record = json!({"format": evidence::FORMAT, "name": "docs", "created": "2026-12-13T10:00:00+00:00", "source": "C:/src/docs",
            "files": 1, "folders": 0, "bytes": 5, "manifest_sha256": hex(manifest.as_bytes()), "image_sha256": hex(raw), "image_bytes": raw.len()});
        fs::write(set.join("docs.json"), record.to_string()).unwrap();
        evidence::readonly(&set.join("docs.raw"), true).unwrap();
        evidence::readonly(&set.join("docs.sha256"), true).unwrap();
    }
    folder
}
fn timer(folder: &Path, text: &str, by: &str) { schedule::add(folder, "aa11bb.jsonl", text, by, Some(NOW), "").unwrap(); }
fn ids(rows: &[V]) -> Vec<String> {
    let mut out: Vec<String> = rows.iter().map(|r| crate::s(&r["id"]).to_string()).collect();
    out.sort();
    out
}
fn any(_: &str, _: &str) -> bool { true }

#[test]
fn test_archive_and_restore_preserves_state_and_keeps_overdue_timers_paused() {
    let tmp = Tmp::new();
    let data = tmp.0.join("data");
    fs::create_dir(&data).unwrap();
    let settings = data.join("settings.json");
    fs::write(&settings, json!({"project_prefs": {"p1": {"wake_timers": "both"}}}).to_string()).unwrap();
    let p1 = project(&data, "p1", "Alpha", true);
    let p2 = project(&data, "p2", "Beta", false);
    timer(&p1, "in 10s user overdue", "you");
    timer(&p1, "in 2m session overdue", "session");
    timer(&p2, "in 10s active project", "you");
    let before = (fs::read(p1.join("project.raw")).unwrap(), fs::read(p1.join("aa11bb.jsonl")).unwrap(), fs::read(&settings).unwrap());
    let m = Machine::default();

    let info = archive(&data, &p1, false, Some(&m)).unwrap();
    assert_eq!((&info["id"], &info["state"], &info["paused"], m.closed.get()), (&json!("p1"), &json!("archived"), &json!(2), 1));
    assert!(!crate::s(&info["archived_at"]).is_empty());
    // The disk, the chat, the settings and the evidence stay where they were, unchanged.
    assert_eq!((fs::read(p1.join("project.raw")).unwrap(), fs::read(p1.join("aa11bb.jsonl")).unwrap(), fs::read(&settings).unwrap()), before);
    assert_eq!(evidence::names(&p1).unwrap(), ["docs"]);
    assert_eq!(ids(&list_projects(&data, false).unwrap()), ["p2"]);
    assert_eq!(ids(&list_projects(&data, true).unwrap()), ["p1", "p2"]);
    assert!(schedule::pending(&p1).iter().all(|t| t["paused"] == "archived"));
    assert_eq!(schedule::due(&data, NOW + 3600.0, 24, &any).unwrap().0.file_name(), p2.file_name());
    // Even with the timers unpaused by hand, an archived project is skipped.
    let mut held = schedule::load(&p1);
    for t in &mut held.tasks { t.insert("paused".into(), json!("")); }
    schedule::save(&p1, &held).unwrap();
    assert!(schedule::due(&data, NOW + 3600.0, 24, &|name, _| name == "p1").is_none());

    let restored = restore(&data, &p1, false).unwrap();
    assert_eq!((&restored["state"], &restored["paused"]), (&json!("active"), &json!(2)));
    assert_eq!(ids(&list_projects(&data, false).unwrap()), ["p1", "p2"]);
    let tasks = schedule::pending(&p1);
    assert!(tasks.iter().all(|t| t["paused"] == RESTORE_PAUSE));
    assert!(schedule::due(&data, NOW + 7200.0, 24, &|name, _| name == "p1").is_none());
    // Only an explicit resume makes a timer due again.
    let first = crate::pystr(&tasks[0]["id"]);
    assert_eq!(schedule::hold(&p1, &first, "", ""), 1);
    assert_eq!(schedule::due(&data, NOW + 7200.0, 24, &|name, _| name == "p1").unwrap().1["id"], tasks[0]["id"]);
}

#[test]
fn test_trash_restore_and_explicit_purge() {
    let tmp = Tmp::new();
    let data = tmp.0.join("data");
    let original = tmp.0.join("original_import");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&original).unwrap();
    fs::write(original.join("keep.txt"), "untouched original").unwrap();
    let p1 = project(&data, "p1", "Delete Me", true);
    let p2 = project(&data, "p2", "Stay Safe", false);
    timer(&p1, "in 10s old timer", "you");
    let m = Machine::default();

    let refused = trash(&data, &p1, "Wrong Name", false, Some(&m)).unwrap_err().msg();
    assert!(refused.contains("Confirmation name"), "{refused}");
    assert!(p1.exists());
    assert_eq!(m.closed.get(), 0, "a refused trash leaves the VM running");

    let rec = trash(&data, &p1, "Delete Me", false, Some(&m)).unwrap();
    assert_eq!((&rec["id"], &rec["name"], &rec["prior_state"], &rec["paused_timers"], m.closed.get()),
               (&json!("p1"), &json!("Delete Me"), &json!("active"), &json!(1), 1));
    let gone = &rec["will_remove"];
    assert_eq!((&gone["chats"], &gone["vm_disk"], &gone["evidence_sets"]), (&json!(1), &json!(true), &json!(["docs"])));
    assert!(!p1.exists());
    let binned = data.join(TRASH).join("p1");
    assert!(binned.join(TRASH_FILE).is_file());
    assert_eq!(ids(&list_trash(&data)), ["p1"]);
    assert_eq!(ids(&list_projects(&data, true).unwrap()), ["p2"]);
    assert!(schedule::due(&data, NOW + 3600.0, 24, &any).is_none());

    let back = restore_trash(&data, "p1", false).unwrap();
    assert_eq!((&back["id"], &back["state"], &back["paused"]), (&json!("p1"), &json!("active"), &json!(1)));
    assert!(p1.exists());
    assert!(!p1.join(TRASH_FILE).exists());
    assert_eq!(evidence::names(&p1).unwrap(), ["docs"]);
    assert!(schedule::due(&data, NOW + 7200.0, 24, &any).is_none());

    // An archived project comes back from trash still archived.
    archive(&data, &p1, false, None).unwrap();
    assert_eq!(trash(&data, &p1, "Delete Me", false, None).unwrap()["prior_state"], "archived");
    assert_eq!(restore_trash(&data, "p1", false).unwrap()["state"], "archived");
    let meta: V = serde_json::from_slice(&fs::read(p1.join("project.json")).unwrap()).unwrap();
    assert_eq!(meta["state"], "archived");

    // Purging asks for the name again, and takes the read-only evidence files with it.
    trash(&data, &p1, "Delete Me", false, None).unwrap();
    let refused = purge_trash(&data, "p1", "Wrong", false).unwrap_err().msg();
    assert!(refused.contains("Confirmation name"), "{refused}");
    assert!(binned.exists());
    assert_eq!(purge_trash(&data, "p1", "Delete Me", false).unwrap()["purged"], true);
    assert!(!binned.exists());
    assert!(p2.exists());
    assert_eq!(fs::read_to_string(original.join("keep.txt")).unwrap(), "untouched original");
}

#[test]
fn test_freeze_export_and_verify_happy_path() {
    let tmp = Tmp::new();
    let data = tmp.0.join("data");
    let exports = tmp.0.join("exports");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&exports).unwrap();
    let folder = project(&data, "f1", "FreezeProj", true);
    let m = Machine { files: vec![("app.py", "print(\"ok\")\n"), ("dir/notes.txt", "verified artifact\n")], ..Machine::default() };
    let out = exports.join("snap.zip");

    let res = freeze_export(&folder, &|p| m.export(p), &out, false, &|_| {}).unwrap();
    assert!(out.is_file());
    // Nothing half written stays beside the archive.
    let mut left: Vec<String> = fs::read_dir(&exports).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, ["snap.zip", "snap.zip.sha256"]);
    let sidecar = fs::read_to_string(crate::s(&res["sha256_file"])).unwrap();
    assert_eq!(sidecar.trim(), format!("{}  snap.zip", crate::s(&res["zip_sha256"])));
    let v = verify_freeze(&out, true).unwrap();
    assert_eq!((&v["ok"], &v["files"]), (&json!(true), &json!(2)));
    let receipt = &v["receipt"];
    assert_eq!(receipt["format"], "freehand-freeze-1");
    assert!(crate::s(&receipt["note"]).contains("NOT a full backup"));
    assert_eq!(receipt["ledgers"][0]["events"], 2);
    assert_eq!(receipt["ledgers"][0]["claude_cursor"], json!({"id": "cur-123"}));
    assert_eq!(receipt["evidence"][0]["name"], "docs");

    let kept = fs::read(&out).unwrap();
    let again = freeze_export(&folder, &|p| m.export(p), &out, false, &|_| {}).unwrap_err().msg();
    assert!(again.contains("Choose a new filename"), "{again}");
    assert_eq!(fs::read(&out).unwrap(), kept);
}
