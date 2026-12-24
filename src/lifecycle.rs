//! lifecycle.py: project lifecycle (archive, restore, trash, purge), a verified Move into FreeHand, and a verified freeze export. Host-only.
use crate::{archive, evidence, features, guest, schedule, Fail, Result, V};
use serde_json::{json, Map};
use std::{fs, io::{self, Read}, path::{Path, PathBuf}};

pub const TRASH: &str = ".trash";
pub const TRASH_FILE: &str = "trash.json";
pub const JOURNAL_FILE: &str = "move_journal.json";
pub const FREEZE_FORMAT: &str = "freehand-freeze-1";
pub const FREEZE_MANIFEST: &str = "FREEZE_MANIFEST.sha256";
pub const FREEZE_RECEIPT: &str = "FREEZE_RECEIPT.json";
pub const FREEZE_NOTE: &str = "Verified freeze export (workspace files, finalized ledger & evidence digests). NOT a full backup of the VM disk, secrets, or host settings.";
pub const RESTORE_PAUSE: &str = "restored — resume manually";
pub const GUEST_HASH: &str = "python3 -ISc \"import hashlib,json,os,stat\nr,t=[],0\nfor b,ds,fs in os.walk('.'):\n ds.sort();fs.sort()\n if any(os.path.islink(os.path.join(b,d)) for d in ds):raise SystemExit(2)\n for n in fs:\n  p=os.path.join(b,n);st=os.lstat(p);h=hashlib.sha256()\n  if not stat.S_ISREG(st.st_mode):raise SystemExit(2)\n  with open(p,'rb') as f:\n   for c in iter(lambda:f.read(65536),b''):h.update(c)\n  r.append((os.path.relpath(p,'.').replace(os.sep,'/'),h.hexdigest()));t+=st.st_size\nr.sort();m=''.join(f'{h}  {k}\\n' for k,h in r).encode()\nprint(json.dumps({'files':len(r),'bytes':t,'manifest_sha256':hashlib.sha256(m).hexdigest()}))\"";

/// What a move and a freeze need from the project's VM (Machine.seed, execute, close and export).
pub trait Vm {
    fn seed(&self, root: &Path) -> Result<u64>;
    fn execute(&self, script: &str, limit: u64) -> Result<(String, i32)>;
    fn close(&self) -> Result<()>;
    fn export(&self, path: &Path) -> Result<u64>;
}
fn e<T>(m: impl Into<String>) -> Result<T> { Err(Fail::Error(m.into())) }
fn io(x: io::Error) -> Fail { Fail::Error(x.to_string()) }
fn now() -> String { crate::stamp(crate::unix() as i64, 'T', "+00:00") }
fn id_ok(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty() && b.len() <= 64 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}
fn sha_line(l: &str) -> Option<(&str, &str)> {
    let (h, rest) = (l.get(..64)?, l.get(64..)?);
    let name = rest.strip_prefix("  ")?;
    (h.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) && !name.is_empty()).then_some((h, name))
}
/// A symlink, or any reparse point (junction) on Windows.
fn is_link(p: &Path) -> bool { guest::reparse(p) || fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) }
fn idle(busy: bool) -> Result<()> { if busy { e("FreeHand is busy. Stop the active run before changing project lifecycle.") } else { Ok(()) } }
fn atomic(path: &Path, body: &str) -> Result<()> {
    let tmp = path.with_file_name(format!("{}.new", path.file_name().unwrap_or_default().to_string_lossy()));
    crate::write_text(&tmp, body).map_err(io)?;
    fs::rename(&tmp, path).map_err(io)
}
fn save(path: &Path, obj: &V) -> Result<()> { atomic(path, &crate::dumps_pretty(obj, 1)) }
fn sha256(p: &Path) -> Result<String> { guest::sha256_file(p).map_err(io) }
fn hex(b: &[u8]) -> String { let mut h = guest::Sha256::new(); h.update(b); h.hex() }
fn pause(folder: &Path, reason: &str) -> Result<usize> { if features::present("schedule") { schedule::pause_all(folder, reason).map_err(Fail::Error) } else { Ok(0) } }
fn confirm(expected: &str, given: &str, what: &str) -> Result<()> {
    if crate::py_strip(given) != crate::py_strip(expected) { return e(format!("Confirmation name must match \"{expected}\". Nothing was {what}.")) }
    Ok(())
}
fn leaf(p: &Path) -> String { p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
fn read_json(path: &Path, label: &str) -> Result<Map<String, V>> {
    let bad = || Fail::Error(format!("Invalid {label} in {}.", leaf(path.parent().unwrap_or(Path::new("")))));
    let text = fs::read(path).ok().and_then(|b| String::from_utf8(b).ok()).ok_or_else(bad)?;
    let obj: V = serde_json::from_str(&text).map_err(|_| bad())?;
    match obj { V::Object(m) if m.get("name").and_then(V::as_str).is_some_and(|n| !crate::py_strip(n).is_empty()) => Ok(m), _ => Err(bad()) }
}
fn private_dir(parent: &Path, name: &str, label: &str) -> Result<PathBuf> {
    if !id_ok(name) { return e(format!("Invalid {label} id.")) }
    let p = crate::resolve(parent).join(name);
    match fs::symlink_metadata(&p) {
        Err(x) if x.kind() == io::ErrorKind::NotFound => e(format!("{label} not found: {name}")),
        Err(x) => Err(io(x)),
        Ok(m) => if is_link(&p) || !m.is_dir() { e(format!("Expected a private {label} directory.")) } else { Ok(p) },
    }
}
fn same(a: &Path, b: &Path) -> bool { let f = |p: &Path| { let t = p.to_string_lossy().into_owned(); if cfg!(windows) { t.to_lowercase() } else { t } }; f(a) == f(b) }
fn project_dir(data: &Path, folder: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = crate::resolve(data);
    if folder.is_absolute() && !same(&crate::resolve(folder.parent().unwrap_or(Path::new(""))), &root) { return e("Project folder must live directly inside FreeHand data.") }
    let name = if folder.is_absolute() { leaf(folder) } else { folder.to_string_lossy().into_owned() };
    let p = private_dir(&root, &name, "project")?;
    if is_link(&p.join("project.json")) || !p.join("project.json").is_file() { return e(format!("Not a FreeHand project: {}", leaf(&p))) }
    Ok((root, p))
}
fn checked_trash(root:&Path,create:bool)->Result<PathBuf>{
    let trunk=root.join(TRASH);
    if create {
        match fs::create_dir(&trunk){Ok(())=>{},Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},Err(e)=>return Err(io(e))}
    }
    let meta=fs::symlink_metadata(&trunk).map_err(io)?;
    if !meta.is_dir()||is_link(&trunk)||!same(&crate::resolve(&trunk),&trunk) {
        return e("Project trash must be a private directory inside Baryframe data.")
    }
    Ok(trunk)
}
fn trash_dir(data: &Path, id: &str) -> Result<(PathBuf, PathBuf, Map<String, V>)> {
    let root = crate::resolve(data);
    let trash=checked_trash(&root,false)?;
    let p = private_dir(&trash, id, "trashed project")?;
    if is_link(&p.join(TRASH_FILE)){return e("Refusing linked trash metadata.")}
    let rec = read_json(&p.join(TRASH_FILE), "trash metadata")?;
    if rec.get("id").and_then(V::as_str) != Some(id) { return e(format!("Invalid trash metadata for {id}.")) }
    Ok((root, p, rec))
}
/// Delete a directory tree without following symlinks or junctions, clearing read-only attributes.
pub fn safe_rmtree(root: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(root)?;
    if is_link(root) { return fs::remove_dir(root).or_else(|_| fs::remove_file(root)) }
    if !m.is_dir() { let _ = evidence::readonly(root, false); return fs::remove_file(root) }
    for entry in fs::read_dir(root)? { safe_rmtree(&entry?.path())? }
    let _ = evidence::readonly(root, false);
    fs::remove_dir(root)
}
fn mtime(p: &Path) -> std::time::SystemTime { fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH) }
pub fn list_projects(data: &Path, include_archived: bool) -> Result<Vec<V>> {
    let root = crate::resolve(data);
    let mut rows = vec![];
    if !root.is_dir() { return Ok(rows) }
    let mut all: Vec<PathBuf> = fs::read_dir(&root).map_err(io)?.filter_map(|d| d.ok().map(|d| d.path())).collect();
    all.sort_by_key(|p| std::cmp::Reverse(mtime(p)));
    for p in all {
        if !id_ok(&leaf(&p)) || is_link(&p) || !p.join("project.json").is_file() { continue }
        let meta = read_json(&p.join("project.json"), "project metadata")?;
        let state = meta.get("state").cloned().unwrap_or(json!("active"));
        if include_archived || state != "archived" {
            rows.push(json!({"id": leaf(&p), "path": p.display().to_string(), "name": meta["name"], "state": state, "archived_at": meta.get("archived_at").cloned().unwrap_or(json!(""))}));
        }
    }
    Ok(rows)
}
#[cfg(test)]
mod archive_tests {
    use super::*;
    struct Tmp(PathBuf);
    impl Drop for Tmp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]
    fn archive_restore_does_not_wake_overdue_timers() {
        let tmp=Tmp(std::env::temp_dir().join(format!("bf-lifecycle-{}",crate::token_hex(9))));
        fs::create_dir(&tmp.0).unwrap();
        let p=crate::profile::create(&tmp.0,"Fixture").unwrap();
        schedule::add(&p,"abc.jsonl","in 5s fixture","you",Some(100.0),"Model").unwrap();
        assert!(schedule::due(&tmp.0,200.0,24,&|_,_|true).is_some());
        assert!(archive(&tmp.0,&p,true,None).is_err());
        assert!(!crate::profile::archived(&p));
        archive(&tmp.0,&p,false,None).unwrap();
        assert!(crate::profile::archived(&p));
        restore(&tmp.0,&p,false).unwrap();
        assert!(!crate::profile::archived(&p));
        assert!(!schedule::pending(&p)[0]["paused"].as_str().unwrap().is_empty());
        assert!(schedule::due(&tmp.0,200.0,24,&|_,_|true).is_none());
    }
    #[test]
    fn test_restored_project_does_not_wake_overdue_timers() {
        let tmp=Tmp(std::env::temp_dir().join(format!("bf-lifecycle-restore-{}",crate::token_hex(9))));
        fs::create_dir(&tmp.0).unwrap();
        let p=crate::profile::create(&tmp.0,"Fixture").unwrap();
        let task=schedule::add(&p,"abc.jsonl","in 5s Overdue after restore","you",Some(100.0),"Model").unwrap();
        let mut data=schedule::load(&p); data.tasks[0].insert("due".into(),json!(100.0-3600.0)); schedule::save(&p,&data).unwrap();
        archive(&tmp.0,&p,false,None).unwrap();
        restore(&tmp.0,&p,false).unwrap();
        assert_eq!(schedule::pending(&p)[0]["paused"], crate::lifecycle::RESTORE_PAUSE);
        assert_eq!(task["prompt"], "Overdue after restore");
        assert!(schedule::due(&tmp.0,200.0,24,&|_,_|true).is_none());
    }
}
pub fn list_trash(data: &Path) -> Vec<V> {
    let Ok(troot) = checked_trash(&crate::resolve(data),false) else{return vec![]};
    let mut rows: Vec<V> = vec![];
    for d in fs::read_dir(&troot).into_iter().flatten().flatten() {
        let p = d.path();
        if !id_ok(&leaf(&p)) || is_link(&p) || !p.join(TRASH_FILE).is_file() { continue }
        let Ok(rec) = read_json(&p.join(TRASH_FILE), "trash metadata") else { continue };
        if rec.get("id").and_then(V::as_str) == Some(leaf(&p).as_str()) { rows.push(V::Object(rec)) }
    }
    rows.sort_by(|a, b| crate::s(&b["deleted_at"]).cmp(crate::s(&a["deleted_at"])));
    rows
}
/// Archive a project in place: keep its id, disk, chats, evidence and settings, and pause all timers.
pub fn archive(data: &Path, folder: &Path, busy: bool, machine: Option<&dyn Vm>) -> Result<V> {
    idle(busy)?;
    let (_, p) = project_dir(data, folder)?;
    let mut meta = read_json(&p.join("project.json"), "project metadata")?;
    if let Some(m) = machine { m.close()? }
    let paused=pause(&p,"archived")?;
    meta.insert("state".into(), json!("archived"));
    let at = meta.get("archived_at").filter(|v| crate::truthy(v)).cloned().unwrap_or_else(|| json!(now()));
    meta.insert("archived_at".into(), at.clone());
    save(&p.join("project.json"), &V::Object(meta.clone()))?;
    Ok(json!({"id": leaf(&p), "name": meta["name"], "state": "archived", "archived_at": at, "paused": paused}))
}
/// Restore an archived project. Existing and overdue timers stay paused for a manual resume.
pub fn restore(data: &Path, folder: &Path, busy: bool) -> Result<V> {
    idle(busy)?;
    let (_, p) = project_dir(data, folder)?;
    let mut meta = read_json(&p.join("project.json"), "project metadata")?;
    let paused=pause(&p,RESTORE_PAUSE)?;
    meta.insert("state".into(), json!("active"));
    meta.shift_remove("archived_at");
    save(&p.join("project.json"), &V::Object(meta.clone()))?;
    Ok(json!({"id": leaf(&p), "name": meta["name"], "state": "active", "paused": paused}))
}
fn tally(dir: &Path, files: &mut u64, total: &mut u64) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let (mut subdirs, mut names) = (vec![], vec![]);
    for d in rd.flatten() {
        let p = d.path();
        if fs::metadata(&p).is_ok_and(|m| m.is_dir()) { subdirs.push(p) } else { names.push(p) }
    }
    for p in names {
        if let Ok(m) = fs::symlink_metadata(&p) { if !is_link(&p) && m.is_file() { *files += 1; *total += m.len() } }
    }
    for d in subdirs { if !is_link(&d) { tally(&d, files, total) } }
}
fn chats(p: &Path) -> usize {
    fs::read_dir(p).into_iter().flatten().flatten().filter(|d| { let n = d.file_name().to_string_lossy().to_lowercase(); n.ends_with(".jsonl") }).count()
}
/// Move a project to DATA/.trash/<id> after the user types its name, pausing all timers.
pub fn trash(data: &Path, folder: &Path, confirm_name: &str, busy: bool, machine: Option<&dyn Vm>) -> Result<V> {
    idle(busy)?;
    let (root, p) = project_dir(data, folder)?;
    let meta = read_json(&p.join("project.json"), "project metadata")?;
    confirm(crate::s(&meta["name"]), confirm_name, "moved to trash")?;
    let troot = checked_trash(&root,true)?;
    let dst = troot.join(leaf(&p));
    if fs::symlink_metadata(&dst).is_ok() { return e(format!("Trash already holds an entry for {}.", leaf(&p))) }
    if let Some(m) = machine { m.close()? }
    let paused = pause(&p, "trashed")?;
    let (mut files, mut total) = (0, 0);
    tally(&p, &mut files, &mut total);
    let ev = if features::present("evidence") && p.join("evidence").is_dir() { evidence::names(&p)? } else { vec![] };
    let rec = json!({"id": leaf(&p), "name": meta["name"], "deleted_at": now(), "prior_state": meta.get("state").cloned().unwrap_or(json!("active")), "paused_timers": paused,
        "will_remove": {"chats": chats(&p), "vm_disk": p.join("project.raw").is_file(), "evidence_sets": ev, "files": files, "bytes": total}});
    let marker=p.join(TRASH_FILE);
    if is_link(&marker)||is_link(&p.join(format!("{TRASH_FILE}.new"))){return e("Refusing linked trash metadata.")}
    save(&marker,&rec)?;
    if let Err(e)=fs::rename(&p,&dst){let _=fs::remove_file(marker);return Err(io(e))}
    Ok(rec)
}
/// Recover a trashed project into DATA/<id> without waking its timers.
pub fn restore_trash(data: &Path, id: &str, busy: bool) -> Result<V> {
    idle(busy)?;
    let (root, src, rec) = trash_dir(data, id)?;
    let rid = crate::s(&rec["id"]).to_string();
    let dst = root.join(&rid);
    if fs::symlink_metadata(&dst).is_ok() { return e(format!("Project {rid} already exists in FreeHand data.")) }
    if is_link(&src.join("project.json")) {return e("Refusing linked project metadata.")}
    let mut meta = read_json(&src.join("project.json"), "project metadata")?;
    let paused=pause(&src,RESTORE_PAUSE)?;
    fs::rename(&src, &dst).map_err(io)?;
    let _ = fs::remove_file(dst.join(TRASH_FILE));
    let state = rec.get("prior_state").cloned().unwrap_or(json!("active"));
    if meta.get("state").cloned().unwrap_or(json!("active")) != state { meta.insert("state".into(), state.clone()); save(&dst.join("project.json"), &V::Object(meta.clone()))? }
    Ok(json!({"id": rid, "name": meta["name"], "state": state, "path": dst.display().to_string(), "paused": paused}))
}
/// Permanently delete a project, only inside DATA/.trash/, after a separate name confirmation.
pub fn purge_trash(data: &Path, id: &str, confirm_name: &str, busy: bool) -> Result<V> {
    idle(busy)?;
    let (root, src, rec) = trash_dir(data, id)?;
    let trash=checked_trash(&root,false)?;
    if src.parent()!=Some(trash.as_path()) || !same(&crate::resolve(&src),&src) {return e("Refusing to purge outside .trash.")}
    confirm(crate::s(&rec["name"]), confirm_name, "purged")?;
    safe_rmtree(&src).map_err(io)?;
    let mut out = rec;
    out.insert("purged".into(), json!(true)); out.insert("purged_at".into(), json!(now()));
    Ok(V::Object(out))
}

/// One file a move would copy: its path, relative POSIX name and size.
pub type Included = (PathBuf, String, u64);
fn within(p: &Path, dir: &Path) -> bool {
    let f = |p: &Path| p.components().map(|c| { let s = c.as_os_str().to_string_lossy().into_owned(); if cfg!(windows) { s.to_lowercase() } else { s } }).collect::<Vec<_>>();
    let (p, d) = (f(p), f(dir));
    p.len() >= d.len() && p[..d.len()] == d[..]
}
fn rel(root: &Path, p: &Path) -> String { p.strip_prefix(root).map(|r| r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")).unwrap_or_default() }
#[cfg(test)]
thread_local! { static TEST_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) }; }
fn home() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(p) = TEST_HOME.with(|h| h.borrow().clone()) { return Some(p) }
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}
/// FreeHand's data folder and runtime bundles, as workspace._import_paths protects them.
pub fn protected(data: &Path) -> Vec<PathBuf> {
    let root = data.parent().map(Path::to_path_buf).unwrap_or_default();
    vec![data.to_path_buf(), root.join("runtime"), root.join("aws_runtime")]
}
pub fn scan_source(src: &Path, data: &Path) -> Result<(PathBuf, Vec<Included>, Vec<V>)> {
    match fs::symlink_metadata(src) {
        Err(x) if x.kind() == io::ErrorKind::NotFound => return e(format!("Source folder not found: {}", src.display())),
        Err(x) => return Err(io(x)),
        Ok(m) => if is_link(src) || !m.is_dir() { return e("Choose a real source folder, not a link or file.") },
    }
    let guard = protected(data);
    let (root, _) = guest::import_paths(src, &guard).map_err(Fail::Error)?;
    // Path.resolve() gives a Windows path its usual form. import_paths keeps the \\?\ form, which a plain path never
    // matches, so on Windows the refusal below did not fire for a folder that holds the home directory.
    let root = crate::resolve(&root);
    let freehand = data.parent().map(Path::to_path_buf).unwrap_or_default();
    for keep in home().into_iter().chain([freehand, data.to_path_buf()]) {
        // A move ends by deleting the source, so never offer it for a folder that holds the home directory or FreeHand.
        if within(&crate::resolve(&keep), &root) { return e("Move refused: this folder contains your home directory or FreeHand itself. Choose a project subfolder.") }
    }
    let shielded: Vec<PathBuf> = guard.iter().map(|p| crate::resolve(p)).collect();
    let why = |p: &Path, name: &str, is_dir: bool| -> &'static str {
        let Ok(_) = fs::symlink_metadata(p) else { return "unreadable" };
        let info = if is_dir { fs::symlink_metadata(p) } else { fs::metadata(p) };
        let Ok(info) = info else { return "unreadable" };
        if is_link(p) { return "link" }
        if shielded.iter().any(|q| same(q, &crate::resolve(p))) { return "protected" }
        if guest::ignore(name) { return "filtered" }
        if is_dir { return "" }
        if guest::links(p, &info).unwrap_or(1) > 1 { "hardlink" } else if info.is_file() { "" } else { "non-regular" }
    };
    let (mut skipped, mut raw): (Vec<V>, std::collections::BTreeSet<String>) = (vec![], Default::default());
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => { let r = rel(&root, &dir); skipped.push(json!({"path": if r.is_empty() { ".".into() } else { r }, "reason": "unreadable"})); continue }
        };
        let (mut ds, mut fs_): (Vec<String>, Vec<String>) = (vec![], vec![]);
        for d in rd.flatten() {
            let n = d.file_name().to_string_lossy().into_owned();
            if fs::metadata(d.path()).is_ok_and(|m| m.is_dir()) { ds.push(n) } else { fs_.push(n) }
        }
        ds.sort(); fs_.sort();
        let mut keep = vec![];
        for d in ds {
            let p = dir.join(&d);
            let r = why(&p, &d, true);
            if r.is_empty() { keep.push(p) } else { skipped.push(json!({"path": format!("{}/", rel(&root, &p)), "reason": r})) }
        }
        for n in fs_ {
            let p = dir.join(&n);
            let r = why(&p, &n, false);
            if r.is_empty() { raw.insert(rel(&root, &p)); } else { skipped.push(json!({"path": rel(&root, &p), "reason": r})) }
        }
        stack.extend(keep.into_iter().rev());
    }
    let mut included: Vec<Included> = vec![];
    guest::walk(&root, &guard, &mut |p, name, folder| {
        if !folder { included.push((p.to_path_buf(), name.to_string(), fs::metadata(p).map(|m| m.len()).map_err(io)?)) }
        Ok(())
    })?;
    let have: std::collections::BTreeSet<&str> = included.iter().map(|i| i.1.as_str()).collect();
    for r in raw.iter().filter(|r| !have.contains(r.as_str())) { skipped.push(json!({"path": r, "reason": "filtered"})) }
    included.sort_by(|a, b| a.1.cmp(&b.1));
    skipped.sort_by(|a, b| crate::s(&a["path"]).cmp(crate::s(&b["path"])));
    Ok((root, included, skipped))
}
fn manifest_sha(included: &[Included]) -> Result<String> {
    let mut sorted: Vec<&Included> = included.iter().collect();
    sorted.sort_by(|a, b| a.1.cmp(&b.1));
    let mut body = String::new();
    for (p, r, _) in sorted { body += &format!("{}  {r}\n", sha256(p)?) }
    Ok(hex(body.as_bytes()))
}
fn sample(skip: &[V]) -> String {
    let mut t = skip.iter().take(5).map(|s| crate::s(&s["path"]).to_string()).collect::<Vec<_>>().join(", ");
    if skip.len() > 5 { t.push('…') }
    t
}
/// Preview a move: source, destination, counts, bytes, and anything the import filters would skip.
pub fn plan_move(src: &Path, dst_folder: &Path, data: &Path) -> Result<V> {
    let (root, inc, skip) = scan_source(src, data)?;
    let reason = if skip.is_empty() { String::new() } else { format!("{} item(s) would be skipped ({}); source cannot be removed safely.", skip.len(), sample(&skip)) };
    Ok(json!({"src": root.display().to_string(), "dst": dst_folder.display().to_string(), "files": inc.len(), "bytes": inc.iter().map(|i| i.2).sum::<u64>(),
              "skipped": skip, "can_remove_source": skip.is_empty(), "reason": reason}))
}
pub fn guest_verify(machine: &dyn Vm) -> Result<V> {
    let (out, rc) = machine.execute(GUEST_HASH, 180)?;
    if rc != 0 { return e(format!("Guest verification failed: {}", crate::cut(&out, 300))) }
    out.lines().rev().map(crate::py_strip).find(|l| l.starts_with('{')).and_then(|l| serde_json::from_str(l).ok())
        .ok_or_else(|| Fail::Error("Guest verification returned unreadable digest output.".into()))
}
fn clean_source(jpath: &Path, journal: &mut Map<String, V>, root: &Path, data: &Path) -> Result<V> {
    let (_, inc, skip) = scan_source(root, data)?;
    if !skip.is_empty() || json!(inc.len()) != journal["files"] || json!(manifest_sha(&inc)?) != journal["manifest_sha256"] {
        return e("Source folder changed after verification; source left 100% intact.");
    }
    journal.insert("phase".into(), json!("cleaning")); journal.insert("at".into(), json!(now()));
    save(jpath, &V::Object(journal.clone()))?;
    safe_rmtree(root).map_err(io)?;
    for (k, v) in [("phase", json!("done")), ("source_removed", json!(true)), ("completed_at", json!(now())), ("at", json!(now()))] { journal.insert(k.into(), v); }
    save(jpath, &V::Object(journal.clone()))?;
    Ok(V::Object(journal.clone()))
}
fn num_eq(a: &V, b: u64) -> bool { a.as_f64() == Some(b as f64) && !a.is_boolean() }
/// A verified transfer into the project's VM, recorded in move_journal.json. The source stays intact on any skip or error.
pub fn move_into_freehand(src: &Path, machine: &dyn Vm, project_folder: &Path, data: &Path, remove_source: bool,
                          verify: Option<&dyn Fn(&dyn Vm) -> Result<V>>, status: &dyn Fn(&str), busy: bool) -> Result<V> {
    idle(busy)?;
    read_json(&project_folder.join("project.json"), "project metadata")?;
    let jpath = project_folder.join(JOURNAL_FILE);
    let mut journal = json!({"src": src.display().to_string(), "phase": "scanning", "files": 0, "bytes": 0, "skipped": [], "manifest_sha256": "", "source_removed": false, "at": now()})
        .as_object().cloned().unwrap();
    let save_as = |j: &mut Map<String, V>, phase: &str, extra: Vec<(&str, V)>| -> Result<()> {
        j.insert("phase".into(), json!(phase)); j.insert("at".into(), json!(now()));
        for (k, v) in extra { j.insert(k.into(), v); }
        save(&jpath, &V::Object(j.clone()))
    };
    status("Scanning source folder");
    let (root, inc, skip) = scan_source(src, data)?;
    let total: u64 = inc.iter().map(|i| i.2).sum();
    save_as(&mut journal, "scanning", vec![("src", json!(root.display().to_string())), ("files", json!(inc.len())), ("bytes", json!(total)), ("skipped", json!(skip))])?;
    if !skip.is_empty() {
        let msg = format!("Move refused: {} item(s) would be filtered or skipped ({}). Source left 100% intact; use Import copy for a filtered copy.", skip.len(), sample(&skip));
        save_as(&mut journal, "aborted", vec![("error", json!(msg))])?;
        return e(msg);
    }
    let manifest = manifest_sha(&inc)?;
    let had_disk = project_folder.join("project.raw").exists();
    let mut run = || -> Result<V> {
        status("Copying files into VM");
        save_as(&mut journal, "staging", vec![("manifest_sha256", json!(manifest))])?;
        let copied = machine.seed(&root)?;
        if copied != inc.len() as u64 { return e(format!("Transfer count mismatch: expected {}, copied {copied}. Source left intact.", inc.len())) }
        status("Verifying destination SHA-256");
        save_as(&mut journal, "verifying", vec![])?;
        let got = match verify { Some(f) => f(machine)?, None => guest_verify(machine)? };
        let (gf, gm, gb) = match &got {
            V::Object(m) if m.contains_key("manifest_sha256") && m.contains_key("files") => (m["files"].clone(), m["manifest_sha256"].clone(), m.get("bytes").cloned().unwrap_or(json!(total))),
            V::Object(m) if m.values().all(V::is_string) => {
                let mut rows: Vec<(&String, &str)> = m.iter().map(|(k, v)| (k, crate::s(v))).collect();
                rows.sort();
                let body: String = rows.iter().map(|(r, h)| format!("{h}  {r}\n")).collect();
                (json!(m.len()), json!(hex(body.as_bytes())), json!(total))
            }
            _ => return e("Guest verification returned invalid digest data. Source left intact."),
        };
        if !(num_eq(&gf, inc.len() as u64) && gm == json!(manifest) && num_eq(&gb, total)) {
            let gm12 = match &gm { V::String(t) => crate::cut(t, 12), other => crate::cut(&crate::pystr(other), 12) };
            return e(format!("Destination verification mismatch (expected {}/{}, got {}/{gm12}). Source left intact.", inc.len(), &manifest[..12], crate::pystr(&gf)));
        }
        save_as(&mut journal, "verified", vec![("verified_at", json!(now())), ("source_removed", json!(false))])?;
        if !remove_source { return Ok(V::Object(journal.clone())) }
        status("Removing original source folder");
        clean_source(&jpath, &mut journal, &root, data)
    };
    let out = run();
    if let Err(x) = &out {
        let why = x.msg();
        if journal["phase"] != "cleaning" {
            let _ = save_as(&mut journal, "aborted", vec![("error", json!(why)), ("source_removed", json!(false))]);
            if !had_disk { let _ = machine.close(); let _ = fs::remove_file(project_folder.join("project.raw")); }
        } else {
            let _ = save_as(&mut journal, "aborted", vec![("error", json!(format!("Source cleanup failed: {why}"))), ("source_removed", json!(false))]);
        }
    }
    out
}
/// The explicit second step after a verified move that kept its source.
pub fn remove_moved_source(project_folder: &Path, data: &Path, busy: bool) -> Result<V> {
    idle(busy)?;
    let jpath = project_folder.join(JOURNAL_FILE);
    let journal: V = fs::read(&jpath).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(|| Fail::Error("No move journal found for this project.".into()))?;
    let Some(mut journal) = journal.as_object().cloned() else { return e("No move journal found for this project.") };
    if journal.get("phase").and_then(V::as_str) != Some("verified") || journal.get("skipped").is_some_and(crate::truthy) || journal.get("source_removed").is_some_and(crate::truthy) {
        return e("Source removal requires a completed verified move with zero skipped files.");
    }
    let src = PathBuf::from(crate::s(&journal["src"]));
    clean_source(&jpath, &mut journal, &src, data)
}
fn ledger_digests(folder: &Path) -> Result<Vec<V>> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder).map_err(io)?.flatten().map(|d| d.path())
        .filter(|p| p.is_file() && leaf(p).to_lowercase().ends_with(".jsonl") && (cfg!(windows) || leaf(p).ends_with(".jsonl"))).collect();
    files.sort_by_key(|p| if cfg!(windows) { leaf(p).to_lowercase() } else { leaf(p) });
    let mut rows = vec![];
    for p in files {
        if is_link(&p) {return e("Refusing to read a linked project ledger.")}
        let raw = fs::read(&p).map_err(io)?;
        let (mut h, mut events, mut cursor) = (guest::Sha256::new(), 0u64, V::Null);
        for line in raw.split_inclusive(|c| *c == b'\n') {
            if !line.ends_with(b"\n") { return e(format!("Ledger {} has an unfinalized trailing line. Repair before freezing.", leaf(&p))) }
            h.update(line); events += 1;
            let ev: V = serde_json::from_slice(line).ok().filter(V::is_object).ok_or_else(|| Fail::Error(format!("Corrupt ledger entry in {}.", leaf(&p))))?;
            match crate::s(&ev["kind"]) {
                "claude_pending" | "memory" => cursor = V::Null,
                "message" if ev["value"].is_object() && ev["value"]["role"] == "assistant" => cursor = ev.get("claude").cloned().unwrap_or(V::Null),
                _ => {}
            }
        }
        rows.push(json!({"file": leaf(&p), "events": events, "bytes": raw.len(), "sha256": h.hex(), "claude_cursor": cursor}));
    }
    Ok(rows)
}
fn evidence_digests(folder: &Path) -> Result<Vec<V>> {
    if features::present("evidence") {
        let recs = evidence::records(folder)?;
        for r in &recs { evidence::verify_host(folder, r)?; }
        return Ok(recs.iter().map(|r| json!({"name": r["name"], "files": r["files"], "bytes": r["bytes"], "manifest_sha256": r["manifest_sha256"], "image_sha256": r["image_sha256"]})).collect());
    }
    if folder.join("evidence").exists() { return e("This project requires the evidence capability.") }
    Ok(vec![])
}
fn zfail(x: io::Error) -> Fail { Fail::Error(x.to_string()) }
/// The freeze archive's own checks: unique entries, a well-formed manifest naming exactly the other entries, every SHA-256 and CRC, and the receipt.
pub fn verify_zip(zip: &Path) -> Result<(u64, u64, V)> {
    let z = archive::ZipRead::open(zip).map_err(zfail)?;
    let names = z.names();
    let set: std::collections::BTreeSet<&String> = names.iter().collect();
    if set.len() != names.len() { return e("Freeze archive contains duplicate entries.") }
    if !set.iter().any(|n| *n == FREEZE_MANIFEST) || !set.iter().any(|n| *n == FREEZE_RECEIPT) { return e("Freeze archive is missing manifest or receipt.") }
    let text = String::from_utf8(z.read(FREEZE_MANIFEST).map_err(zfail)?).map_err(|_| Fail::Error("'utf-8' codec can't decode the freeze manifest".into()))?;
    let mut manifest: std::collections::BTreeMap<String, String> = Default::default();
    for ln in crate::py_splitlines(&text) {
        let Some((h, n)) = sha_line(ln) else { return e("Freeze archive manifest is malformed.") };
        if manifest.contains_key(n) || n.starts_with('/') || n.split('/').any(|x| x == "..") || n.contains('\\') || n.contains('\0') { return e("Freeze archive manifest is malformed.") }
        manifest.insert(n.to_string(), h.to_string());
    }
    let mut listed: std::collections::BTreeSet<&String> = manifest.keys().collect();
    let mname = FREEZE_MANIFEST.to_string();
    listed.insert(&mname);
    if !manifest.contains_key(FREEZE_RECEIPT) || listed != set { return e("Freeze archive entries do not match FREEZE_MANIFEST.sha256.") }
    let (mut files, mut bytes) = (0u64, 0u64);
    let mut buf = vec![0u8; 65536];
    for (name, want) in &manifest {
        let mut r = z.open_entry(z.info(name).map_err(zfail)?).map_err(zfail)?;
        let (mut h, mut size) = (guest::Sha256::new(), 0u64);
        loop { let n = r.read(&mut buf).map_err(zfail)?; if n == 0 { break } h.update(&buf[..n]); size += n as u64 }
        if h.hex() != *want { return e(format!("Freeze archive SHA-256 mismatch for {name}.")) }
        if name.starts_with("files/") { files += 1; bytes += size }
    }
    let receipt: V = String::from_utf8(z.read(FREEZE_RECEIPT).map_err(zfail)?).ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or_else(|| Fail::Error("Freeze receipt is unreadable.".into()))?;
    if !receipt.is_object() || receipt["format"] != FREEZE_FORMAT || receipt["workspace"] != json!({"files": files, "bytes": bytes}) { return e("Freeze receipt does not match archive contents.") }
    Ok((files, bytes, receipt))
}
/// An atomic verified freeze: .zip.new, then a CRC and SHA-256 check, then the rename and a sibling .sha256.
pub fn freeze_export(folder: &Path, export: &dyn Fn(&Path) -> Result<u64>, target: &Path, busy: bool, status: &dyn Fn(&str)) -> Result<V> {
    idle(busy)?;
    let meta = read_json(&folder.join("project.json"), "project metadata")?;
    let sidecar = PathBuf::from(format!("{}.sha256", target.display()));
    if fs::symlink_metadata(target).is_ok() || fs::symlink_metadata(&sidecar).is_ok() {
        return e("Choose a new filename to preserve the existing archive or checksum.")
    }
    let parent=target.parent().filter(|p|p.is_dir()).ok_or_else(||Fail::Error("Choose an existing export folder.".into()))?;
    let (ledgers, ev) = (ledger_digests(folder)?, evidence_digests(folder)?);
    // A private staging directory on the target volume. Publish without ever replacing an existing file.
    let td=parent.join(format!(".baryframe-freeze-{}",crate::token_hex(9)));
    fs::create_dir(&td).map_err(io)?;
    let raw_zip=td.join("workspace.zip");
    let tmp_zip=td.join("freeze.zip");
    let tmp_sum=td.join("freeze.sha256");
    let r = (|| -> Result<V> {
        status("Exporting workspace files");
        export(&raw_zip)?;
        status("Writing verified freeze archive");
        let (mut entries, mut seen, mut ws_files, mut ws_bytes) = (vec![], std::collections::HashSet::new(), 0u64, 0u64);
        let src = archive::ZipRead::open(&raw_zip).map_err(zfail)?;
        let out = fs::OpenOptions::new().write(true).create_new(true).open(&tmp_zip).map_err(io)?;
        let mut z = archive::Zip::new(io::BufWriter::new(out));
        let mut buf = vec![0u8; 65536];
        for info in &src.infos {
            if info.is_dir() { continue }
            let rel = info.filename.replace('\\', "/").trim_start_matches('/').to_string();
            if rel.is_empty() || rel.split('/').any(|x| x == "..") || rel.contains(':') || rel.contains('\0') { continue }
            let arc = format!("files/{rel}");
            if !seen.insert(arc.clone()) { return e(format!("Duplicate workspace entry: {rel}")) }
            let mut h = guest::Sha256::new();
            let mut r = src.open_entry(info).map_err(zfail)?;
            z.begin(&arc).map_err(io)?;
            loop { let n = r.read(&mut buf).map_err(zfail)?; if n == 0 { break } h.update(&buf[..n]); z.write(&buf[..n]).map_err(io)?; ws_bytes += n as u64 }
            z.end().map_err(io)?;
            ws_files += 1; entries.push((arc, h.hex()));
        }
        let receipt = json!({"format": FREEZE_FORMAT, "created": now(), "project": {"id": leaf(folder), "name": meta["name"], "state": meta.get("state").cloned().unwrap_or(json!("active"))},
                             "note": FREEZE_NOTE, "workspace": {"files": ws_files, "bytes": ws_bytes}, "ledgers": ledgers, "evidence": ev});
        let rbytes = crate::dumps_pretty(&crate::sorted_keys(&receipt), 2).into_bytes();
        z.writestr(FREEZE_RECEIPT, &rbytes).map_err(io)?;
        entries.push((FREEZE_RECEIPT.to_string(), hex(&rbytes)));
        entries.sort();
        let mbytes: String = entries.iter().map(|(n, h)| format!("{h}  {n}\n")).collect();
        z.writestr(FREEZE_MANIFEST, mbytes.as_bytes()).map_err(io)?;
        z.close().map_err(io)?;
        status("Verifying freeze archive");
        verify_zip(&tmp_zip)?;
        let zip_sha = sha256(&tmp_zip)?;
        fs::write(&tmp_sum,format!("{zip_sha}  {}\n",leaf(target))).map_err(io)?;
        fs::hard_link(&tmp_zip,target).map_err(io)?;
        fs::hard_link(&tmp_sum,&sidecar).map_err(|e|Fail::Error(format!("Archive saved; could not publish its checksum without overwriting: {e}")))?;
        verify_freeze(target,true)?;
        Ok(json!({"zip": target.display().to_string(), "sha256_file": sidecar.display().to_string(), "zip_sha256": zip_sha, "manifest_sha256": hex(mbytes.as_bytes()),
                  "files": ws_files, "bytes": ws_bytes, "receipt": receipt}))
    })();
    for staged in [&raw_zip,&tmp_zip,&tmp_sum] {let _=fs::remove_file(staged);}
    let _=fs::remove_dir(&td);
    r
}
/// Check a freeze archive's sibling SHA-256, ZIP CRCs, FREEZE_MANIFEST.sha256 and FREEZE_RECEIPT.json.
pub fn verify_freeze(target: &Path, require_sidecar: bool) -> Result<V> {
    if !target.is_file() { return e(format!("Freeze archive not found: {}", target.display())) }
    let zip_sha = sha256(target)?;
    let sidecar = PathBuf::from(format!("{}.sha256", target.display()));
    if sidecar.is_file() {
        let text = crate::guest::read_text(&sidecar);
        let lines = crate::py_splitlines(&text);
        let ok = lines.len() == 1 && sha_line(lines[0]).is_some_and(|(h, n)| h == zip_sha && n == leaf(target));
        if !ok { return e("Freeze archive SHA-256 sidecar does not match the archive.") }
    } else if require_sidecar { return e(format!("Missing sibling digest file: {}", leaf(&sidecar))) }
    let (files, bytes, receipt) = verify_zip(target).map_err(|x| { let m = x.msg(); if m.starts_with("Freeze ") { x } else { Fail::Error(format!("Corrupt freeze archive: {m}")) } })?;
    Ok(json!({"ok": true, "zip": target.display().to_string(), "zip_sha256": zip_sha, "files": files, "bytes": bytes, "receipt": receipt}))
}


#[cfg(test)]
mod freeze_port_tests{
    use super::*;
    struct Tmp(PathBuf);
    impl Drop for Tmp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]
    fn verified_freeze_contains_workspace_and_checksums_and_never_overwrites(){
        let tmp=Tmp(std::env::temp_dir().join(format!("bf-freeze-test-{}",crate::token_hex(9))));
        fs::create_dir(&tmp.0).unwrap();
        let folder=crate::profile::create(&tmp.0,"Synthetic").unwrap();
        let export=|out:&Path|{
            let mut z=archive::Zip::new(fs::File::create(out).map_err(io)?);
            z.writestr("fixture.txt",b"workspace fixture").map_err(io)?;
            z.close().map_err(io)?;
            Ok(1)
        };
        let target=tmp.0.join("sample.zip");
        let sidecar=tmp.0.join("sample.zip.sha256");
        fs::write(&sidecar,b"do not replace").unwrap();
        assert!(freeze_export(&folder,&export,&target,false,&|_|{}).is_err());
        assert!(!target.exists());
        assert_eq!(fs::read(&sidecar).unwrap(),b"do not replace");
        let other=tmp.0.join("new.zip");
        let out=freeze_export(&folder,&export,&other,false,&|_|{}).unwrap();
        assert_eq!(out["files"],1);
        assert_eq!(verify_freeze(&other,true).unwrap()["zip_sha256"],out["zip_sha256"]);
        assert!(freeze_export(&folder,&export,&other,false,&|_|{}).is_err());
    }
}



#[cfg(test)]
mod trash_port_tests {
    use super::*;
    struct Tmp(PathBuf);
    impl Drop for Tmp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]
    fn trash_restore_and_typed_purge_are_confined() {
        let tmp=Tmp(std::env::temp_dir().join(format!("bf-trash-test-{}",crate::token_hex(9))));
        fs::create_dir(&tmp.0).unwrap();
        let folder=crate::profile::create(&tmp.0,"Case Sensitive").unwrap();
        let id=leaf(&folder);
        fs::write(folder.join("fixture.txt"),b"not lost on restore").unwrap();
        assert!(trash(&tmp.0,&folder,"wrong",false,None).is_err());
        trash(&tmp.0,&folder,"Case Sensitive",false,None).unwrap();
        assert!(!folder.exists());
        assert_eq!(list_trash(&tmp.0)[0]["id"],id);
        assert!(purge_trash(&tmp.0,&id,"case sensitive",false).is_err());
        restore_trash(&tmp.0,&id,false).unwrap();
        assert_eq!(fs::read(folder.join("fixture.txt")).unwrap(),b"not lost on restore");
        trash(&tmp.0,&folder,"Case Sensitive",false,None).unwrap();
        assert!(purge_trash(&tmp.0,"../outside","Case Sensitive",false).is_err());
        purge_trash(&tmp.0,&id,"Case Sensitive",false).unwrap();
        assert!(list_trash(&tmp.0).is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("bf-{tag}-{}", crate::token_hex(9)));
            fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) { let _ = safe_rmtree(&self.0); }
    }

    fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        fn walk_all(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
            for ent in fs::read_dir(dir).unwrap().flatten() {
                let p = ent.path();
                if p.is_dir() { walk_all(base, &p, out); }
                else if p.is_file() { out.insert(rel(base, &p), sha256(&p).unwrap()); }
            }
        }
        walk_all(root, root, &mut out);
        out
    }

    struct FakeMachine {
        folder: PathBuf,
        guest: Tmp,
        data: PathBuf,
        closed: Cell<usize>,
        seeded: Cell<usize>,
        exported: Cell<usize>,
        fail_seed: RefCell<Option<(usize, Fail)>>,
        fail_export: RefCell<Option<Fail>>,
        corrupt_after_seed: RefCell<Option<Box<dyn Fn(&Path)>>>,
    }
    impl FakeMachine {
        fn new(folder: &Path, data: &Path) -> FakeMachine {
            FakeMachine {
                folder: folder.to_path_buf(),
                guest: Tmp::new("fake-guest"),
                data: data.to_path_buf(),
                closed: Cell::new(0),
                seeded: Cell::new(0),
                exported: Cell::new(0),
                fail_seed: RefCell::new(None),
                fail_export: RefCell::new(None),
                corrupt_after_seed: RefCell::new(None),
            }
        }
    }
    impl Vm for FakeMachine {
        fn seed(&self, root: &Path) -> Result<u64> {
            self.seeded.set(self.seeded.get() + 1);
            let disk = self.folder.join("project.raw");
            if !disk.exists() { fs::write(&disk, b"fake-disk").map_err(io)?; }
            let mut count = 0u64;
            let guard = protected(&self.data);
            guest::walk(root, &guard, &mut |p, rel_name, is_dir| {
                if is_dir { return Ok(()) }
                let dst = self.guest.0.join(rel_name);
                if let Some(par) = dst.parent() { fs::create_dir_all(par).map_err(io)?; }
                fs::copy(p, &dst).map_err(io)?;
                count += 1;
                if let Some((at, ref err)) = *self.fail_seed.borrow() {
                    if count as usize >= at { return Err(err.clone()) }
                }
                Ok(())
            })?;
            if let Some(ref f) = *self.corrupt_after_seed.borrow() { f(&self.guest.0); }
            Ok(count)
        }
        fn execute(&self, script: &str, _limit: u64) -> Result<(String, i32)> {
            if script == GUEST_HASH {
                let mut rows: Vec<(String, String)> = vec![];
                let mut total = 0u64;
                fn scan_guest(base: &Path, dir: &Path, rows: &mut Vec<(String, String)>, total: &mut u64) -> Result<()> {
                    let mut entries: Vec<_> = fs::read_dir(dir).map_err(io)?.flatten().map(|e| e.path()).collect();
                    entries.sort();
                    for p in entries {
                        let m = fs::symlink_metadata(&p).map_err(io)?;
                        if m.file_type().is_symlink() { return e("symlink in guest") }
                        if m.is_dir() { scan_guest(base, &p, rows, total)?; }
                        else if m.is_file() {
                            rows.push((rel(base, &p), sha256(&p)?));
                            *total += m.len();
                        } else { return e("non-regular in guest") }
                    }
                    Ok(())
                }
                scan_guest(&self.guest.0, &self.guest.0, &mut rows, &mut total)?;
                rows.sort();
                let manifest: String = rows.iter().map(|(k, h)| format!("{h}  {k}\n")).collect();
                let out = json!({"files": rows.len(), "bytes": total, "manifest_sha256": hex(manifest.as_bytes())}).to_string();
                return Ok((out, 0));
            }
            Ok((String::new(), 0))
        }
        fn close(&self) -> Result<()> { self.closed.set(self.closed.get() + 1); Ok(()) }
        fn export(&self, path: &Path) -> Result<u64> {
            self.exported.set(self.exported.get() + 1);
            if let Some(ref err) = *self.fail_export.borrow() { return Err(err.clone()) }
            let mut z = archive::Zip::new(fs::File::create(path).map_err(io)?);
            let mut count = 0u64;
            for (rel_name, _) in tree_snapshot(&self.guest.0) {
                let data = fs::read(self.guest.0.join(&rel_name)).map_err(io)?;
                z.writestr(&rel_name, &data).map_err(io)?;
                count += 1;
            }
            z.close().map_err(io)?;
            Ok(count)
        }
    }

    fn make_project(data: &Path, pid: &str, name: &str, with_disk: bool, with_chat: bool, with_evidence: bool) -> PathBuf {
        let folder = data.join(pid);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("project.json"), json!({"name": name}).to_string()).unwrap();
        if with_disk { fs::write(folder.join("project.raw"), format!("disk-bytes-{pid}")).unwrap(); }
        if with_chat {
            let ev1 = json!({"kind": "message", "value": {"role": "user", "content": [{"type": "text", "text": "hello"}]}, "human": true}).to_string();
            let ev2 = json!({"kind": "message", "value": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]}, "claude": {"id": "cur-123"}}).to_string();
            fs::write(folder.join("aa11bb.jsonl"), format!("{ev1}\n{ev2}\n")).unwrap();
        }
        if with_evidence {
            let evdir = folder.join("evidence");
            fs::create_dir_all(&evdir).unwrap();
            let raw = evdir.join("docs.raw");
            fs::write(&raw, b"sealed-ext4-bytes").unwrap();
            let man = evdir.join("docs.sha256");
            let man_bytes = format!("{}  files/a.txt\n", "0".repeat(64));
            fs::write(&man, man_bytes.as_bytes()).unwrap();
            let rec = json!({
                "format": evidence::FORMAT, "name": "docs", "created": "2026-12-13T10:00:00+00:00",
                "source": "C:/src/docs", "files": 1, "folders": 0, "bytes": 5,
                "manifest_sha256": guest::sha256_hex(man_bytes.as_bytes()),
                "image_sha256": guest::sha256_hex(b"sealed-ext4-bytes"),
                "image_bytes": b"sealed-ext4-bytes".len()
            });
            fs::write(evdir.join("docs.json"), rec.to_string()).unwrap();
            evidence::readonly(&raw, true).unwrap();
            evidence::readonly(&man, true).unwrap();
        }
        folder
    }

    #[test]
    fn test_busy_guard_refuses_all_mutations() {
        let root = Tmp::new("busy");
        let data = root.0.join("data"); fs::create_dir(&data).unwrap();
        let p = make_project(&data, "p1", "BusyProj", true, true, false);
        let src = root.0.join("src"); fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), "x").unwrap();
        let m = FakeMachine::new(&p, &data);
        for res in [
            archive(&data, &p, true, None),
            restore(&data, &p, true),
            trash(&data, &p, "BusyProj", true, None),
            restore_trash(&data, "p1", true),
            purge_trash(&data, "p1", "BusyProj", true),
            move_into_freehand(&src, &m, &p, &data, false, None, &|_| {}, true),
            remove_moved_source(&p, &data, true),
            freeze_export(&p, &|out| m.export(out), &root.0.join("out.zip"), true, &|_| {}),
        ] {
            let msg = res.unwrap_err().msg();
            assert!(msg.contains("busy"), "expected busy error, got: {msg}");
        }
    }

    #[test]
    fn test_archive_refuses_outside_data_or_dot_dirs() {
        let tmp = Tmp::new("arch-refuse");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let outside = tmp.0.join("external"); fs::create_dir(&outside).unwrap();
        fs::write(outside.join("project.json"), r#"{"name":"External"}"#).unwrap();
        assert!(archive(&data, &outside, false, None).is_err());
        let dot = data.join(".hidden"); fs::create_dir(&dot).unwrap();
        fs::write(dot.join("project.json"), r#"{"name":"Hidden"}"#).unwrap();
        assert!(archive(&data, &dot, false, None).is_err());
    }

    #[test]
    fn test_purge_refuses_escape_and_never_follows_junctions() {
        let tmp = Tmp::new("purge-escape");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let external = tmp.0.join("original_import"); fs::create_dir(&external).unwrap();
        fs::write(external.join("keep.txt"), "untouched original").unwrap();
        let p1 = make_project(&data, "p1", "Delete Me", true, true, true);
        let _p2 = make_project(&data, "p2", "Stay Safe", true, true, false);
        for bad in ["../p2", "..\\p2", ".trash", "p1/sub", ""] {
            assert!(purge_trash(&data, bad, "Stay Safe", false).is_err(), "purge allowed {bad}");
            assert!(restore_trash(&data, bad, false).is_err(), "restore allowed {bad}");
        }
        trash(&data, &p1, "Delete Me", false, None).unwrap();
        let link = data.join(TRASH).join("p1").join("ext_link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&external, &link).unwrap();
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J", &link.display().to_string(), &external.display().to_string()])
                .status().unwrap();
            assert!(status.success());
        }
        purge_trash(&data, "p1", "Delete Me", false).unwrap();
        assert!(!data.join(TRASH).join("p1").exists());
        assert_eq!(fs::read_to_string(external.join("keep.txt")).unwrap(), "untouched original");
    }

    #[test]
    fn test_move_refuses_ancestor_of_home_or_freehand() {
        let tmp = Tmp::new("move-anc");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "m1", "Moved", false, false, false);
        let src = tmp.0.join("source_repo"); fs::create_dir(&src).unwrap();
        fs::write(src.join("README.md"), "hello freehand\n").unwrap();
        let inner = src.join("inner"); fs::create_dir(&inner).unwrap();
        let m = FakeMachine::new(&project, &data);

        // Case 1: source is an ancestor of home directory.
        TEST_HOME.with(|h| *h.borrow_mut() = Some(inner.clone()));
        let plan_err = plan_move(&src, &project, &data).unwrap_err().msg();
        let move_err = move_into_freehand(&src, &m, &project, &data, true, None, &|_| {}, false).unwrap_err().msg();
        TEST_HOME.with(|h| *h.borrow_mut() = None);
        assert!(plan_err.contains("Move refused"), "{plan_err}");
        assert!(move_err.contains("Move refused"), "{move_err}");
        assert!(src.join("README.md").is_file());

        // Case 2: source is an ancestor of FreeHand root (data.parent() == inner).
        let inner_data = inner.join("data");
        let plan_err2 = plan_move(&src, &project, &inner_data).unwrap_err().msg();
        let move_err2 = move_into_freehand(&src, &m, &project, &inner_data, true, None, &|_| {}, false).unwrap_err().msg();
        assert!(plan_err2.contains("Move refused"), "{plan_err2}");
        assert!(move_err2.contains("Move refused"), "{move_err2}");
        assert!(src.join("README.md").is_file());
    }

    #[test]
    fn test_plan_move_reports_filtered_and_clean() {
        let tmp = Tmp::new("plan-move");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "m1", "Moved", false, false, false);
        let src = tmp.0.join("source_repo"); fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("README.md"), "hello freehand\n").unwrap();
        fs::write(src.join("sub/code.py"), "print(42)\n").unwrap();

        let clean = plan_move(&src, &project, &data).unwrap();
        assert_eq!(clean["files"], 2);
        assert_eq!(clean["skipped"], json!([]));
        assert_eq!(clean["can_remove_source"], true);

        fs::write(src.join(".env"), "SECRET=1").unwrap();
        fs::create_dir(src.join(".git")).unwrap();
        fs::write(src.join(".git/HEAD"), "ref: main").unwrap();
        fs::write(src.join("key.pem"), "PRIVATE").unwrap();
        fs::create_dir(src.join("node_modules")).unwrap();
        fs::write(src.join("node_modules/pkg.js"), "1").unwrap();

        let plan = plan_move(&src, &project, &data).unwrap();
        assert_eq!(plan["can_remove_source"], false);
        assert_eq!(plan["files"], 2);
        let reasons: BTreeMap<&str, &str> = plan["skipped"].as_array().unwrap().iter()
            .map(|s| (crate::s(&s["path"]), crate::s(&s["reason"]))).collect();
        assert_eq!(reasons.get(".env"), Some(&"filtered"));
        assert_eq!(reasons.get(".git/"), Some(&"filtered"));
        assert_eq!(reasons.get("key.pem"), Some(&"filtered"));
        assert_eq!(reasons.get("node_modules/"), Some(&"filtered"));
        assert!(crate::s(&plan["reason"]).contains("skipped"));

        // Hardlink detection (st_nlink > 1).
        let hl = tmp.0.join("readme_hardlink.md");
        fs::hard_link(src.join("README.md"), &hl).unwrap();
        let plan_hl = plan_move(&src, &project, &data).unwrap();
        let reasons_hl: BTreeMap<&str, &str> = plan_hl["skipped"].as_array().unwrap().iter()
            .map(|s| (crate::s(&s["path"]), crate::s(&s["reason"]))).collect();
        assert_eq!(reasons_hl.get("README.md"), Some(&"hardlink"));
    }

    #[test]
    fn test_move_refuses_when_any_file_skipped_and_leaves_source_intact() {
        let tmp = Tmp::new("move-skip");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "m1", "Moved", false, false, false);
        let src = tmp.0.join("source_repo"); fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("README.md"), "hello freehand\n").unwrap();
        fs::write(src.join("sub/code.py"), "print(42)\n").unwrap();
        fs::write(src.join(".env.local"), "TOKEN=abc").unwrap();

        let before = tree_snapshot(&src);
        let m = FakeMachine::new(&project, &data);
        let err = move_into_freehand(&src, &m, &project, &data, true, None, &|_| {}, false).unwrap_err().msg();
        assert!(err.contains("100% intact"), "{err}");
        assert_eq!(m.seeded.get(), 0);
        assert_eq!(tree_snapshot(&src), before);
        let journal: V = serde_json::from_str(&fs::read_to_string(project.join(JOURNAL_FILE)).unwrap()).unwrap();
        assert_eq!(journal["phase"], "aborted");
        assert_eq!(journal["source_removed"], false);
        let skipped: Vec<&str> = journal["skipped"].as_array().unwrap().iter().map(|s| crate::s(&s["path"])).collect();
        assert_eq!(skipped, vec![".env.local"]);
    }

    #[test]
    fn test_verified_move_two_step_and_single_step() {
        let tmp = Tmp::new("move-verified");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "m1", "Moved", false, false, false);
        let src = tmp.0.join("source_repo"); fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("README.md"), "hello freehand\n").unwrap();
        fs::write(src.join("sub/code.py"), "print(42)\n").unwrap();
        let before = tree_snapshot(&src);
        let m = FakeMachine::new(&project, &data);

        // Step 1: remove_source=false verifies via default guest_verify and keeps source intact.
        let j = move_into_freehand(&src, &m, &project, &data, false, None, &|_| {}, false).unwrap();
        assert_eq!((j["phase"].as_str(), j["files"].as_u64(), j["source_removed"].as_bool()), (Some("verified"), Some(2), Some(false)));
        assert_eq!(tree_snapshot(&src), before);
        assert_eq!(tree_snapshot(&m.guest.0), before);

        // Modifying source after verification blocks step-2 removal.
        fs::write(src.join("new.txt"), "added late").unwrap();
        let err = remove_moved_source(&project, &data, false).unwrap_err().msg();
        assert!(err.contains("changed after verification"), "{err}");
        assert!(src.exists());
        fs::remove_file(src.join("new.txt")).unwrap();

        // Explicit step-2 cleanup succeeds and transitions to done.
        let done = remove_moved_source(&project, &data, false).unwrap();
        assert_eq!((done["phase"].as_str(), done["source_removed"].as_bool()), (Some("done"), Some(true)));
        assert!(!src.exists());

        // Single-step remove_source=True with custom verify_guest map.
        let src2 = tmp.0.join("src2"); fs::create_dir(&src2).unwrap();
        fs::write(src2.join("x.txt"), "data").unwrap();
        let p2 = make_project(&data, "m2", "Moved2", false, false, false);
        let m2 = FakeMachine::new(&p2, &data);
        let custom_verify = |_: &dyn Vm| -> Result<V> { Ok(json!(tree_snapshot(&m2.guest.0))) };
        let j2 = move_into_freehand(&src2, &m2, &p2, &data, true, Some(&custom_verify), &|_| {}, false).unwrap();
        assert_eq!((j2["phase"].as_str(), j2["source_removed"].as_bool(), j2["files"].as_u64()), (Some("done"), Some(true), Some(1)));
        assert!(!src2.exists());
    }

    #[test]
    fn test_mid_transfer_interrupt_leaves_source_intact_and_clean_retry_never_autocleans() {
        let tmp = Tmp::new("move-int");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "m1", "Moved", false, false, false);
        let src = tmp.0.join("source_repo"); fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("README.md"), "hello freehand\n").unwrap();
        fs::write(src.join("sub/code.py"), "print(42)\n").unwrap();
        let before = tree_snapshot(&src);

        let m_fail = FakeMachine::new(&project, &data);
        *m_fail.fail_seed.borrow_mut() = Some((1, Fail::Error("power loss".into())));
        let err = move_into_freehand(&src, &m_fail, &project, &data, true, None, &|_| {}, false).unwrap_err().msg();
        assert!(err.contains("power loss"), "{err}");
        assert_eq!(tree_snapshot(&src), before);
        assert!(!project.join("project.raw").exists());
        assert_eq!(m_fail.closed.get(), 1);
        let journal: V = serde_json::from_str(&fs::read_to_string(project.join(JOURNAL_FILE)).unwrap()).unwrap();
        assert_eq!((journal["phase"].as_str(), journal["source_removed"].as_bool()), (Some("aborted"), Some(false)));

        // Retry with remove_source=false succeeds cleanly and does NOT auto-clean source.
        let m_ok = FakeMachine::new(&project, &data);
        let j2 = move_into_freehand(&src, &m_ok, &project, &data, false, None, &|_| {}, false).unwrap();
        assert_eq!((j2["phase"].as_str(), j2["source_removed"].as_bool()), (Some("verified"), Some(false)));
        assert_eq!(tree_snapshot(&src), before);
    }

    #[test]
    fn test_verification_mismatch_keeps_source_intact_and_preserves_preexisting_disk() {
        let tmp = Tmp::new("move-mismatch");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "m1", "Moved", false, false, false);
        let src = tmp.0.join("source_repo"); fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("README.md"), "hello freehand\n").unwrap();
        fs::write(src.join("sub/code.py"), "print(42)\n").unwrap();
        let before = tree_snapshot(&src);
        fs::write(project.join("project.raw"), b"existing-disk").unwrap();

        let m = FakeMachine::new(&project, &data);
        *m.corrupt_after_seed.borrow_mut() = Some(Box::new(|guest_dir| {
            fs::write(guest_dir.join("README.md"), "corrupted byte\n").unwrap();
        }));
        let err = move_into_freehand(&src, &m, &project, &data, true, None, &|_| {}, false).unwrap_err().msg();
        assert!(err.contains("verification mismatch"), "{err}");
        assert_eq!(tree_snapshot(&src), before);
        assert_eq!(fs::read(project.join("project.raw")).unwrap(), b"existing-disk");
    }

    #[test]
    fn test_freeze_refuses_unfinalized_ledger_and_bad_evidence_and_cleans_temp() {
        let tmp = Tmp::new("freeze-bad");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "f1", "FreezeProj", true, true, true);
        let m = FakeMachine::new(&project, &data);
        fs::write(m.guest.0.join("app.py"), "print(\"ok\")\n").unwrap();

        // Unfinalized trailing ledger line refused.
        let mut ledger = fs::read(project.join("aa11bb.jsonl")).unwrap();
        ledger.extend_from_slice(br#"{"kind":"partial""#);
        fs::write(project.join("aa11bb.jsonl"), ledger).unwrap();
        let err1 = freeze_export(&project, &|out| m.export(out), &tmp.0.join("bad1.zip"), false, &|_| {}).unwrap_err().msg();
        assert!(err1.contains("unfinalized"), "{err1}");
        assert!(!tmp.0.join("bad1.zip").exists());
        assert!(!tmp.0.join("bad1.zip.new").exists());
        assert!(!fs::read_dir(&tmp.0).unwrap().flatten().any(|e| leaf(&e.path()).starts_with(".baryframe-freeze-")));

        // Corrupt evidence image -> refused.
        let f2 = make_project(&data, "f2", "BadEv", true, true, true);
        let raw = f2.join("evidence/docs.raw");
        evidence::readonly(&raw, false).unwrap();
        fs::write(&raw, b"tampered-image").unwrap();
        evidence::readonly(&raw, true).unwrap();
        let err2 = freeze_export(&f2, &|out| m.export(out), &tmp.0.join("bad2.zip"), false, &|_| {}).unwrap_err().msg();
        assert!(err2.contains("SHA-256"), "{err2}");
        assert!(!tmp.0.join("bad2.zip").exists());
        assert!(!fs::read_dir(&tmp.0).unwrap().flatten().any(|e| leaf(&e.path()).starts_with(".baryframe-freeze-")));

        // Mid-export failure leaves no partial archive, sidecar, or staging folder.
        let m_bad = FakeMachine::new(&project, &data);
        *m_bad.fail_export.borrow_mut() = Some(Fail::Error("ssh drop".into()));
        let f3 = make_project(&data, "f3", "Clean", true, true, false);
        let err3 = freeze_export(&f3, &|out| m_bad.export(out), &tmp.0.join("bad3.zip"), false, &|_| {}).unwrap_err().msg();
        assert!(err3.contains("ssh drop"), "{err3}");
        assert!(!tmp.0.join("bad3.zip").exists());
        assert!(!tmp.0.join("bad3.zip.new").exists());
        assert!(!tmp.0.join("bad3.zip.sha256").exists());
        assert!(!fs::read_dir(&tmp.0).unwrap().flatten().any(|e| leaf(&e.path()).starts_with(".baryframe-freeze-")));
    }

    #[test]
    fn test_verify_freeze_detects_all_tampering() {
        let tmp = Tmp::new("freeze-tamper");
        let data = tmp.0.join("data"); fs::create_dir(&data).unwrap();
        let project = make_project(&data, "f1", "FreezeProj", true, true, true);
        let m = FakeMachine::new(&project, &data);
        fs::write(m.guest.0.join("app.py"), "print(\"ok\")\n").unwrap();
        fs::create_dir(m.guest.0.join("dir")).unwrap();
        fs::write(m.guest.0.join("dir/notes.txt"), "verified artifact\n").unwrap();

        let make_copy = |name: &str| -> (PathBuf, PathBuf) {
            let z = tmp.0.join(format!("{name}.zip"));
            freeze_export(&project, &|out| m.export(out), &z, false, &|_| {}).unwrap();
            let s = PathBuf::from(format!("{}.sha256", z.display()));
            (z, s)
        };
        let rezip = |src: &Path, mutator: &dyn Fn(Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)>, update_sidecar: bool| {
            let zin = archive::ZipRead::open(src).unwrap();
            let items: Vec<(String, Vec<u8>)> = zin.infos.iter().map(|i| (i.filename.clone(), zin.read(&i.filename).unwrap())).collect();
            let items = mutator(items);
            let mut zout = archive::Zip::new(fs::File::create(src).unwrap());
            for (k, v) in items { zout.writestr(&k, &v).unwrap(); }
            zout.close().unwrap();
            if update_sidecar {
                let sidecar = PathBuf::from(format!("{}.sha256", src.display()));
                fs::write(sidecar, format!("{}  {}\n", sha256(src).unwrap(), leaf(src))).unwrap();
            }
        };

        // 1. Tampered workspace file content (sidecar updated).
        let (z1, _) = make_copy("t_file");
        rezip(&z1, &|items| items.into_iter().map(|(k, v)| if k == "files/app.py" { (k, b"hacked".to_vec()) } else { (k, v) }).collect(), true);
        let e1 = verify_freeze(&z1, true).unwrap_err().msg();
        assert!(e1.contains("SHA-256 mismatch"), "{e1}");

        // 2. Tampered FREEZE_RECEIPT.json (sidecar updated).
        let (z2, _) = make_copy("t_receipt");
        rezip(&z2, &|items| items.into_iter().map(|(k, v)| {
            if k == FREEZE_RECEIPT { (k, String::from_utf8(v).unwrap().replace("FreezeProj", "EvilProj").into_bytes()) } else { (k, v) }
        }).collect(), true);
        let e2 = verify_freeze(&z2, true).unwrap_err().msg();
        assert!(e2.contains("SHA-256 mismatch"), "{e2}");

        // 3. Injected extra unmanifested file.
        let (z3, _) = make_copy("t_extra");
        rezip(&z3, &|mut items| { items.push(("files/injected.txt".into(), b"sneaky".to_vec())); items }, true);
        let e3 = verify_freeze(&z3, true).unwrap_err().msg();
        assert!(e3.contains("do not match"), "{e3}");

        // 4. Deleted file from zip.
        let (z4, _) = make_copy("t_del");
        rezip(&z4, &|items| items.into_iter().filter(|(k, _)| k != "files/app.py").collect(), true);
        let e4 = verify_freeze(&z4, true).unwrap_err().msg();
        assert!(e4.contains("do not match"), "{e4}");

        // 5. Tampered FREEZE_MANIFEST.sha256.
        let (z5, _) = make_copy("t_manifest");
        rezip(&z5, &|items| items.into_iter().map(|(k, v)| if k == FREEZE_MANIFEST { (k, b"not-a-manifest\n".to_vec()) } else { (k, v) }).collect(), true);
        let e5 = verify_freeze(&z5, true).unwrap_err().msg();
        assert!(e5.contains("malformed"), "{e5}");

        // 6. Duplicate entry shadowing attack.
        let (z6, _) = make_copy("t_dup");
        rezip(&z6, &|mut items| { items.push(("files/app.py".into(), b"shadow".to_vec())); items }, true);
        let e6 = verify_freeze(&z6, true).unwrap_err().msg();
        assert!(e6.contains("duplicate"), "{e6}");

        // 7. Tampered sibling .sha256 sidecar.
        let (z7, s7) = make_copy("t_sidecar");
        fs::write(&s7, format!("{}  {}\n", "0".repeat(64), leaf(&z7))).unwrap();
        let e7 = verify_freeze(&z7, true).unwrap_err().msg();
        assert!(e7.contains("sidecar"), "{e7}");

        // 8. Missing sibling .sha256 sidecar.
        let (z8, s8) = make_copy("t_missing_sidecar");
        fs::remove_file(&s8).unwrap();
        let e8 = verify_freeze(&z8, true).unwrap_err().msg();
        assert!(e8.contains("Missing sibling"), "{e8}");

        // 9. Raw byte flip (CRC / zip corruption) with sidecar updated.
        let (z9, s9) = make_copy("t_corrupt");
        let mut raw = fs::read(&z9).unwrap();
        let mid = raw.len() / 2;
        raw[mid] ^= 0xFF;
        fs::write(&z9, &raw).unwrap();
        fs::write(&s9, format!("{}  {}\n", sha256(&z9).unwrap(), leaf(&z9))).unwrap();
        let e9 = verify_freeze(&z9, true).unwrap_err().msg();
        assert!(e9.contains("Corrupt") || e9.contains("SHA-256"), "{e9}");
    }
}
#[cfg(test)]
#[path = "ported/lifecycle_more.rs"]
mod ported_lifecycle_more;
