//! Single files and folders between this computer and a project: file list, get and put. Nothing that is there is replaced unless
//! the owner says so, and what arrives is whole or is not there: it gets its name only at the end.
use super::{bring::{allowed, secret, survey, without, NAMED}, engine::clean, life::more, manage::{columns, count}, pick::{self, Place}, system::size, vm::{able, shielded, talk, visit}, Answer, Ctx, No};
use crate::{archive::TarIn, arr, err, guest::{self, Machine}, s, Fail, RunFolder, Stop, V};
use serde_json::json;
use std::{collections::HashMap, fs, io::{self, Read, Write}, path::{Path, PathBuf}, process::Stdio, sync::{Arc, Mutex}, thread, time::Duration};

/// The same bounds as for an import and an export.
const MOST_BYTES: u64 = 1 << 30;
const MOST_FILES: u64 = 80_000;
/// So many entries a list has at most.
const ROWS: usize = 10_000;
fn limit(ctx: &Ctx) -> Result<Option<Duration>, No> { Ok(Some(ctx.p.time("timeout")?.unwrap_or(Duration::from_secs(600)))) }

// ---- a path in the VM ----
/// A path in the project as the command line has it, without /data/project in front, and whether it ends as a folder does.
fn inside(word: &str) -> Result<(String, bool), No> {
    let t = word.replace('\\', "/");
    let b = t.as_bytes();
    if b.len() > 2 && b[0].is_ascii_alphabetic() && &b[1..3] == b":/" { return Err(No::usage(format!("{word} is a path of Windows, and this one is in the VM.")).hint("Paths in the VM begin in the project's folder: src/main.rs. Git Bash makes a path of Windows out of /data/project/src, so leave /data/project out.")) }
    let rest = t.strip_prefix("/data/project").filter(|r| r.is_empty() || r.starts_with('/')).map(|r| r.trim_start_matches('/')).unwrap_or(&t);
    if rest.starts_with('/') || rest.split('/').any(|p| p == "..") { return Err(No::usage(format!("{word} is not in the project's folder, /data/project.")).hint("Paths in the VM begin there: src/main.rs.")) }
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    Ok((parts.join("/"), parts.is_empty() || rest.ends_with('/')))
}
fn shown(path: &str) -> &str { if path.is_empty() { "The project's folder" } else { path } }
/// A script of ours for the VM's shell, and the words it works on. No word is ever taken for a part of it.
fn command(shell: &str, script: &str, words: &[&str]) -> String { format!("cd /data/project || exit 1; exec {shell} {}{}", guest::shlex_quote(script), words.iter().map(|w| format!(" {}", guest::shlex_quote(w))).collect::<String>()) }
const SH: &str = "/bin/sh -c";
/// What a command in the VM came to: its exit code, what it printed, and what it said went wrong.
type Ran<T> = (i32, T, String);
fn within_vm<T: Send + 'static>(m: &mut Machine, cmd: &str, input: Stdio, out: impl FnOnce(std::process::ChildStdout) -> crate::Result<T> + Send + 'static, stop: &Stop) -> crate::Result<Ran<T>> {
    let (rc, out, er) = talk(m, cmd, input, None, out, |mut e| { let mut b = vec![]; let _ = e.read_to_end(&mut b); String::from_utf8_lossy(&b).trim().to_string() }, stop)?;
    if rc == 255 || m.vm.as_mut().is_none_or(|vm| vm.exit_code().is_some()) { return err("The connection to the VM broke.") }
    Ok((rc, out, er))
}
fn all_of(mut o: std::process::ChildStdout) -> crate::Result<Vec<u8>> { let mut b = vec![]; o.read_to_end(&mut b)?; Ok(b) }
/// Why a script of ours did not do it. Its own exit codes begin at 41.
fn refusal(rc: i32, said: &str, place: &Place, path: &str) -> No {
    let p = shown(path);
    match rc {
        41 | 46 => No::usage(format!("{p} is a link in project {}.", place.name)).hint("Name what it points to."),
        42 => No::usage(format!("There is no {p} in project {}.", place.name)).hint("baryframe-cli file list shows what is there."),
        43 => No::usage(format!("{p} is neither a file nor a folder.")),
        44 => No::usage(format!("{p} is there already in project {}.", place.name)).hint("--replace replaces the file. Of a folder, it replaces the files of the same name and leaves the others."),
        45 => No::usage(format!("{p} is a folder in project {}, so no file can have that name.", place.name)),
        47 => No::failed("The file changed while it was read. Nothing was put into the project."),
        48 => No::usage(format!("{p} is a file in project {}, so no folder can have that name.", place.name)),
        _ => No::failed(format!("It did not work in the VM. {}", crate::cut(said, 600))),
    }
}
/// A VM that has ended without confirming it does not undo what was done. The result says both.
fn ended(done: Answer, wrong: Option<String>) -> Result<Answer, No> {
    match wrong { None => Ok(done), Some(e) => Err(No::failed(format!("{} But the VM did not shut down cleanly. {e}", done.text)).with(done.data)) }
}
/// Without a disk, a project has no files yet, and there is no need to start a VM for that.
fn untouched(place: &Place) -> bool { !place.folder.join("project.raw").exists() }

// ---- file list ----
/// The folders nearest to the start come first, so that a list that is too long has the most of what one looks for.
const LIST: &str = r#"import json,os,stat,sys
at,deep,most=os.fsencode(sys.argv[1]),sys.argv[2]=='1',int(sys.argv[3])
def row(p,s):
 m=s.st_mode
 k='link' if stat.S_ISLNK(m) else 'folder' if stat.S_ISDIR(m) else 'file' if stat.S_ISREG(m) else 'other'
 return [p.decode('utf-8','replace'),k,s.st_size,int(s.st_mtime)]
try: s=os.lstat(at or b'.')
except (FileNotFoundError,NotADirectoryError): sys.exit(42)
out,cut,todo=[],False,[at]
if not stat.S_ISDIR(s.st_mode): out,todo=[row(at,s)],[]
while todo and not cut:
 later=[]
 for d in todo:
  try: names=sorted(os.listdir(d or b'.'))
  except OSError: continue
  for n in names:
   if len(out)==most: cut=True; break
   p=os.path.join(d,n)
   try: s=os.lstat(p)
   except OSError: continue
   out.append(row(p,s))
   if deep and stat.S_ISDIR(s.st_mode) and n!=b'.git': later.append(p)
  if cut: break
 todo=later
json.dump([out,cut],sys.stdout)"#;
pub fn list(ctx: &Ctx) -> Result<Answer, No> {
    let (limit, place) = (limit(ctx)?, pick::with_vm(ctx)?);
    let (path, _) = inside(ctx.p.word(0).unwrap_or_default())?;
    let (got, wrong) = if untouched(&place) { if path.is_empty() { (json!([[], false]), None) } else { return Err(refusal(42, "", &place, &path)) } } else {
        let cmd = command(guest::PYTHON, LIST, &[&path, if ctx.p.has("recursive") { "1" } else { "0" }, &ROWS.to_string()]);
        let ((rc, raw, said), wrong) = visit(ctx, &place, limit, move |m, stop| within_vm(m, &cmd, Stdio::null(), all_of, stop))?;
        if rc != 0 { return Err(refusal(rc, &said, &place, &path)) }
        (serde_json::from_slice(&raw).map_err(|_| No::failed("The VM's list could not be read."))?, wrong)
    };
    let mut all: Vec<&V> = arr(&got[0]).iter().collect();
    all.sort_by(|a, b| s(&a[0]).cmp(s(&b[0])));
    let at = |r: &V| r[3].as_i64().unwrap_or(0);
    let entries: Vec<V> = all.iter().map(|r| json!({"path": r[0], "kind": r[1], "bytes": if r[1] == "file" { r[2].clone() } else { V::Null }, "modified": crate::stamp(at(r), 'T', "Z")})).collect();
    let rows: Vec<Vec<String>> = all.iter().map(|r| vec![if r[1] == "file" { size(r[2].as_u64().unwrap_or(0)) } else { s(&r[1]).into() }, crate::local_minute(at(r) as f64), format!("{}{}", s(&r[0]), if r[1] == "folder" { "/" } else { "" })]).collect();
    let cut = got[1] == true;
    let text = if rows.is_empty() { if path.is_empty() { format!("Project {} has no files yet.", place.name) } else { format!("{path} is empty.") } } else { columns(&rows) + &if cut { format!("\nThere is more. These are the first {} entries, nearest to the top.", crate::commas(ROWS as u64)) } else { String::new() } };
    ended(Answer::new(more(place.fields(), json!({"path": path, "entries": entries, "cut": cut})), text), wrong)
}

// ---- file get ----
const GET: &str = r#"p=./$1
[ -L "$p" ] && exit 41
[ -e "$p" ] || exit 42
if [ -d "$p" ]; then cd "$p" && exec tar -cf - .
elif [ -f "$p" ]; then cd "${p%/*}" && exec tar -cf - "./${p##*/}"
else exit 43; fi"#;
/// Where on this computer something from the VM goes.
struct Target { to: PathBuf, leaf: String, into: bool, replace: bool }
impl Target {
    fn read(ctx: &Ctx, leaf: &str) -> Result<Target, No> {
        let word = ctx.p.word(1).unwrap_or(".");
        let into = word.ends_with(['/', '\\']) || matches!(word.rsplit(['/', '\\']).next(), Some("." | ".."));
        if into && leaf.is_empty() { return Err(No::usage("The whole project needs a name for its folder here.").hint("baryframe-cli file get . NEW-FOLDER")) }
        let to = std::path::absolute(word).map_err(|_| No::usage("file get needs a place for it."))?;
        if into && !to.is_dir() { return Err(No::usage(format!("There is no folder {word}."))) }
        let name = if into || to.is_dir() { leaf.to_string() } else { to.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()) };
        if guest::reserved(&name) { return Err(No::usage(format!("Windows cannot have a file called {name}.")).hint(format!("Another name can follow the path: baryframe-cli file get {} NAME", ctx.p.word(0).unwrap_or_default()))) }
        let folder = if into { Some(to.as_path()) } else { to.parent().filter(|p| p.is_dir()) };
        let Some(folder) = folder else { return Err(No::usage(format!("There is no folder for {word}."))) };
        let folder = crate::resolve(if to.is_dir() { &to } else { folder });
        if shielded(&ctx.world).iter().any(|q| guest::within(&folder, &crate::resolve(q))) { return Err(No::usage("Nothing from a VM goes into one of Baryframe's own folders.")) }
        let target = Target { to, leaf: leaf.into(), into, replace: ctx.p.has("replace") };
        target.at(leaf.is_empty()).map_err(No::usage)?;
        Ok(target)
    }
    /// The exact place of a file or of a folder, if it is free. Nothing replaces a folder, and a folder replaces nothing.
    fn at(&self, folder: bool) -> Result<PathBuf, String> {
        let p = if self.into || !folder && self.to.is_dir() { self.to.join(&self.leaf) } else { self.to.clone() };
        let Ok(m) = fs::symlink_metadata(&p) else { return Ok(p) };
        if m.is_dir() && !guest::reparse(&p) { return Err(format!("{} is there already, and a folder is never replaced. Take another name.", p.display())) }
        if folder { return Err(format!("{} is there already, and a folder never replaces anything. Take another name.", p.display())) }
        if guest::reparse(&p) || !m.is_file() { return Err(format!("{} is there already, and it is not a file.", p.display())) }
        if self.replace { Ok(p) } else { Err(format!("{} is there already. --replace replaces it.", p.display())) }
    }
}
/// Something on its way, beside the place it goes to. It is gone again unless it got there.
struct Part(PathBuf);
impl Drop for Part { fn drop(&mut self) { if fs::remove_file(&self.0).is_err() { let _ = fs::remove_dir_all(&self.0); } } }
impl Part {
    fn beside(to: &Path) -> Part { Part(to.with_file_name(format!(".baryframe-{}", crate::token_hex(9)))) }
    /// Gives it its name. A file gets there with a hard link, which never replaces anything. Where the drive has none, and for a
    /// folder, it is renamed after a last look.
    fn settle(&self, to: &Path, folder: bool, replace: bool) -> io::Result<()> {
        if !folder && !replace {
            match fs::hard_link(&self.0, to) { Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {} r => return r }
        }
        if (folder || !replace) && fs::symlink_metadata(to).is_ok() { return Err(io::ErrorKind::AlreadyExists.into()) }
        // A scanner may still be reading what was just written.
        let mut tries = 0;
        loop {
            match fs::rename(&self.0, to) { Err(e) if e.kind() == io::ErrorKind::PermissionDenied && tries < 40 => { tries += 1; thread::sleep(Duration::from_millis(50)) } r => return r }
        }
    }
}
struct Got { part: Part, to: PathBuf, folder: bool, files: u64, bytes: u64, left: Vec<V> }
/// Whether Windows can have this path beside those that are there already. To it, README and readme are one name.
fn fits(seen: &mut HashMap<String, String>, path: &str) -> bool {
    let ends = path.match_indices('/').map(|(i, _)| i).chain([path.len()]);
    for end in ends { let p = &path[..end]; if seen.entry(p.to_lowercase()).or_insert_with(|| p.into()) != p { return false } }
    true
}
/// Takes in what the VM sends. Its names are only names: none leads out of the folder that is made for them.
fn unpack(from: impl Read, target: &Target, refused: &Mutex<Option<String>>) -> crate::Result<Got> {
    let mut tar = TarIn::new(from);
    let Some(first) = tar.next()? else { return err("The VM sent nothing.") };
    let folder = first.kind == b'5';
    let to = target.at(folder).map_err(|e| { *refused.lock().unwrap() = Some(e); Fail::Stopped })?;
    let mut got = Got { part: Part::beside(&to), to, folder, files: 0, bytes: 0, left: vec![] };
    let mut buf = vec![0; 1 << 16];
    let mut take = |tar: &mut TarIn<_>, m: &crate::archive::Member, to: &Path, got: &mut Got| -> crate::Result<()> {
        got.files += 1; got.bytes += m.size;
        if got.bytes > MOST_BYTES || got.files > MOST_FILES { return err("That is more than 1 GiB or 80,000 files. Get a part of it, or let baryframe-cli shell pack it first.") }
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(to)?;
        loop { let n = tar.read(&mut buf)?; if n == 0 { break } f.write_all(&buf[..n])? }
        Ok(())
    };
    if !folder {
        if !first.isfile() { return err("The VM sent something else than a file.") }
        let to = got.part.0.clone();
        take(&mut tar, &first, &to, &mut got)?;
    } else {
        fs::create_dir(&got.part.0)?;
        let mut seen = HashMap::new();
        while let Some(m) = tar.next()? {
            let name = guest::exportable(&m.name).ok().flatten().filter(|n| fits(&mut seen, n));
            let reason = match (&name, m.kind) { (_, b'2') => "link", (_, b'1') => "hardlink", (None, _) => "name", (Some(_), b'5') => "", _ if m.isfile() => "", _ => "special" };
            if let (Some(name), "") = (&name, reason) {
                let to = got.part.0.join(name);
                if m.kind == b'5' { fs::create_dir_all(&to)?; continue }
                if let Some(p) = to.parent() { fs::create_dir_all(p)? }
                take(&mut tar, &m, &to, &mut got)?;
            } else { got.left.push(json!({"path": String::from_utf8_lossy(&m.name).trim_start_matches("./"), "reason": reason})) }
        }
    }
    // What comes after the end of the archive is only filling, and the client ends when all of it was read.
    io::copy(&mut tar.into_inner(), &mut io::sink())?;
    got.left.sort_by(|a, b| s(&a["path"]).cmp(s(&b["path"])));
    Ok(got)
}
pub fn get(ctx: &Ctx) -> Result<Answer, No> {
    let (limit, place) = (limit(ctx)?, pick::with_vm(ctx)?);
    let (path, _) = inside(ctx.p.word(0).unwrap_or_default())?;
    let target = Target::read(ctx, path.rsplit('/').next().unwrap_or_default())?;
    if untouched(&place) { return Err(if path.is_empty() { No::usage(format!("Project {} has no files yet.", place.name)) } else { refusal(42, "", &place, &path) }) }
    let (cmd, replace) = (command(SH, GET, &["sh", &path]), target.replace);
    let refused: Arc<Mutex<Option<String>>> = Arc::default();
    let why = refused.clone();
    let done = visit(ctx, &place, limit, move |m, stop| {
        // A name that is not there gives no archive. What the script says about that is worth more than what the reader says.
        let failed: Arc<Mutex<Option<Fail>>> = Arc::default();
        let (keep, no) = (failed.clone(), why.clone());
        let (rc, got, said) = within_vm(m, &cmd, Stdio::null(), move |o| Ok(unpack(o, &target, &no).map_err(|e| *keep.lock().unwrap() = Some(e)).ok()), stop)?;
        if why.lock().unwrap().is_some() { return Err(Fail::Stopped) }
        if rc >= 41 { return Ok(Err((rc, said))) }
        let Some(got) = got else { return Err(failed.lock().unwrap().take().unwrap_or(Fail::Stopped)) };
        if rc != 0 { return Ok(Err((rc, said))) }
        got.part.settle(&got.to, got.folder, replace).map_err(|e| Fail::Error(format!("{} could not be written. {e}", got.to.display())))?;
        Ok(Ok(got))
    });
    if let Some(e) = refused.lock().unwrap().take() { return Err(No::usage(e)) }
    let (got, wrong) = done?;
    let got = got.map_err(|(rc, said)| refusal(rc, &said, &place, &path))?;
    let v = json!({"path": path, "saved": got.to.display().to_string(), "kind": if got.folder { "folder" } else { "file" }, "files": got.files, "bytes": got.bytes, "left_out": &got.left[..got.left.len().min(NAMED)], "left_out_count": got.left.len(), "vm_clean": clean(ctx, &wrong)});
    let text = if got.folder { format!("{} ({}) are in {}.{}", count(got.files as usize, "file", "files"), size(got.bytes), got.to.display(), without(&got.left, got.left.len())) } else { format!("{} ({}) is here.", got.to.display(), size(got.bytes)) };
    ended(Answer::new(more(place.fields(), v), text), wrong)
}

// ---- file put ----
/// Its words: the path, 1 to replace, 1 for a path that ends as a folder does, the name on this computer, and the size.
/// A refusal prints the exact path it is about, because only the VM knows whether the path is a folder to go into.
const PUT: &str = r#"t=./$1
no() { printf %s "$t"; exit $1; }
if [ "$3" = 1 ] || { [ -d "$t" ] && [ ! -L "$t" ]; }; then t=${t%/}/$4; fi
[ -L "$t" ] && no 46
[ -d "$t" ] && no 45
had=0; [ -e "$t" ] && had=1
[ $had = 1 ] && [ "$2" != 1 ] && no 44
p=${t%/*}; mkdir -p "$p" && n=$(mktemp "$p/.put.XXXXXX") || exit 1
trap 'rm -f "$n"' EXIT; trap 'exit 1' HUP INT TERM
cat > "$n" || exit 1
[ "$(stat -c %s "$n")" = "$5" ] || exit 47
if [ $had = 1 ]; then mode=$(stat -c %a "$t"); elif head -c 2 "$n" | grep -q '^#!'; then mode=755; else mode=644; fi
chmod "$mode" "$n" && mv -f "$n" "$t" && sync && printf '%s%s' $had "$t""#;
/// The same for a folder, which arrives as an archive.
const PUT_ALL: &str = r#"t=./$1
no() { printf %s "$t"; exit $1; }
if [ "$3" = 1 ]; then t=${t%/}/$4; fi
[ -L "$t" ] && no 46
if [ -e "$t" ]; then
  [ -d "$t" ] || no 48
  [ "$2" = 1 ] || no 44
  tar -xf - -C "$t" && sync && printf '1%s' "$t"
  exit
fi
p=${t%/*}; mkdir -p "$p" && n=$(mktemp -d "$p/.put.XXXXXX") || exit 1
trap 'rm -rf "$n"' EXIT; trap 'exit 1' HUP INT TERM
tar -xf - -C "$n" && chmod 755 "$n" && mv "$n" "$t" && sync && printf '0%s' "$t""#;
pub fn put(ctx: &Ctx) -> Result<Answer, No> {
    let (limit, word) = (limit(ctx)?, ctx.p.word(0).unwrap_or_default());
    if word == "-" { return Err(No::usage("file put needs a file or a folder.").hint("What is piped in can go to a command instead: baryframe-cli shell \"cat > notes.txt\"")) }
    let src = std::path::absolute(word).ok().filter(|p| !word.trim().is_empty() && fs::symlink_metadata(p).is_ok()).ok_or_else(|| No::usage(format!("There is no file or folder {word}.")))?;
    if guest::reparse(&src) { return Err(No::usage(format!("{word} is a link, and those are never copied into a VM.")).hint("Name what it points to.")) }
    let (src, own, folder) = (crate::resolve(&src), shielded(&ctx.world), src.is_dir());
    let leaf = src.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    // What may go in, and how much of it there is, before anything starts.
    let (files, bytes, left) = if folder {
        allowed(&src, &own)?;
        let found = survey(&src, &own)?;
        if found.files == 0 { return Err(No::usage(format!("There is nothing to copy in {word}.{}", without(&found.left, found.left.len())))) }
        (found.files, found.bytes, found.left)
    } else {
        let m = fs::metadata(&src).map_err(|e| No::usage(format!("{word} could not be read. {e}")))?;
        if !m.is_file() { return Err(No::usage(format!("{word} is neither a file nor a folder."))) }
        if secret(&src) { return Err(No::usage(format!("{word} can hold keys, going by its name, so it is never copied into a VM."))) }
        if own.iter().any(|q| guest::within(&src, &crate::resolve(q))) { return Err(No::usage(format!("{word} is one of Baryframe's own files, which are never copied into a VM."))) }
        if guest::links(&src, &m).is_ok_and(|n| n > 1) { return Err(No::usage(format!("{word} is one of several names of the same file, and such a file is never copied into a VM.")).hint("Make a copy of it and name that.")) }
        if m.len() > MOST_BYTES { return Err(No::usage(format!("{word} is larger than 1 GiB."))) }
        (1, m.len(), vec![])
    };
    let place = pick::with_vm(ctx)?;
    let (path, into) = match ctx.p.word(1) { Some(w) => inside(w)?, None => (String::new(), true) };
    // A folder of the project named by a dot is a place to go into for a file. For a folder it is one that is there already.
    let into = into && !(folder && path.is_empty() && ctx.p.word(1).is_some_and(|w| !w.ends_with(['/', '\\'])));
    able(ctx)?;
    let words = [path.as_str(), if ctx.p.has("replace") { "1" } else { "0" }, if into { "1" } else { "0" }, &leaf, &bytes.to_string()].map(String::from);
    let cmd = command(SH, if folder { PUT_ALL } else { PUT }, &std::iter::once("sh").chain(words.iter().map(String::as_str)).collect::<Vec<_>>());
    let from = src.clone();
    let ((rc, raw, said), wrong) = visit(ctx, &place, limit, move |m, stop| {
        // The archive is made here first, as for an import, so that nothing half of it is ever unpacked.
        let pack = if folder { Some(RunFolder::new("put")?) } else { None };
        let input = match &pack { Some(dir) => { let tar = dir.join("put.tar"); guest::copy_in(&from, &own, &tar)?; fs::File::open(tar)? } None => fs::File::open(&from)? };
        if stop.is_set() { return Err(Fail::Stopped) }
        within_vm(m, &cmd, Stdio::from(input), all_of, stop)
    })?;
    let raw = String::from_utf8_lossy(&raw).into_owned();
    if rc != 0 { return Err(refusal(rc, &said, &place, raw.trim_start_matches("./"))) }
    let (replaced, at) = (raw.starts_with('1'), raw.get(1..).unwrap_or_default().trim_start_matches("./").to_string());
    let v = json!({"source": src.display().to_string(), "path": at, "kind": if folder { "folder" } else { "file" }, "files": files, "bytes": bytes, "replaced": replaced, "left_out": &left[..left.len().min(NAMED)], "left_out_count": left.len(), "vm_clean": clean(ctx, &wrong)});
    let what = if folder { format!("{} ({}) are in project {} in {}.", count(files as usize, "file", "files"), size(bytes), place.name, if at.is_empty() || at == "." { "its folder" } else { &at }) } else { format!("{at} ({}) is in project {}.", size(bytes), place.name) };
    let text = format!("{what}{}{}", match (replaced, folder) { (false, _) => "", (true, false) => " It replaced the file that was there.", (true, true) => " Files of the same name were replaced." }, without(&left, left.len()));
    ended(Answer::new(more(place.fields(), v), text), wrong)
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code, unused_imports))] // The VM's stand-in needs Unix, and most of these need the VM.
mod tests {
    use super::*;
    use super::super::{fixture::has_disk, tests::{files, Rig}, Halt};
    use crate::profile;

    fn no(rig: &Rig, line: &[&str], code: i32, why: &str) -> V {
        let r = rig.json(line).result();
        assert!(r["exit"] == code && s(&r["error"]).contains(why), "{line:?}: {r}");
        r
    }
    fn yes(rig: &Rig, line: &[&str]) -> V { let r = rig.json(line).result(); assert_eq!(r["ok"], true, "{line:?}: {r}"); r }
    #[cfg(unix)]
    fn ready() -> Rig { let rig = Rig::new(); assert_eq!(rig.go(&["project", "create", "Alpha"]).code, 0); rig.vm(); rig }
    /// Puts files into the VM's project folder without this program.
    #[cfg(unix)]
    fn write(rig: &Rig, all: &[(&str, &str)]) { for (f, t) in all { let p = rig.disk().join(f); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, t).unwrap() } fs::write(rig.project().join("project.raw"), "").unwrap(); fs::OpenOptions::new().write(true).open(rig.project().join("project.raw")).unwrap().set_len(guest::DISK.load(std::sync::atomic::Ordering::Relaxed)).unwrap() }
    fn read(p: impl AsRef<Path>) -> String { fs::read_to_string(p).unwrap() }

    #[test]
    fn paths_in_the_vm_begin_in_the_projects_folder() {
        for (w, path, folder) in [("src/a.txt", "src/a.txt", false), ("src\\a.txt", "src/a.txt", false), ("/data/project/x", "x", false), ("/data/project", "", true), ("", "", true), (".", "", true), ("./a/", "a", true), ("a//b/./c", "a/b/c", false), ("a:b", "a:b", false), ("-x", "-x", false)] {
            assert_eq!(inside(w).unwrap(), (path.to_string(), folder), "{w}");
        }
        for w in ["/etc/passwd", "..", "a/../b", "a\\..\\..\\b", "/data/projects/x", "/", "C:/Program Files/Git/data/project/x", "c:\\x"] { assert_eq!(inside(w).unwrap_err().status, "usage", "{w}") }
        assert!(inside("C:/Program Files/Git/data/project/x").unwrap_err().hint.contains("Git Bash"));
        assert_eq!(command(SH, "cat \"$1\"", &["sh", "it's; rm -rf ~"]), "cd /data/project || exit 1; exec /bin/sh -c 'cat \"$1\"' sh 'it'\"'\"'s; rm -rf ~'");
    }
    #[test]
    fn windows_has_one_name_where_the_vm_has_two() {
        let mut seen = HashMap::new();
        for (p, ok) in [("a/README", true), ("a/readme", false), ("a/x", true), ("A/y", false), ("a", true), ("Ä.txt", true), ("ä.txt", false), ("b/c/d", true), ("b/C", false)] { assert_eq!(fits(&mut seen, p), ok, "{p}") }
    }
    #[cfg(unix)]
    #[test]
    fn a_project_shows_what_is_in_it() {
        let rig = ready();
        // Nothing was ever in it, and no VM has to say so.
        assert_eq!(rig.go(&["file", "list"]).out, "Project Alpha has no files yet.\n");
        no(&rig, &["file", "list", "src"], 2, "There is no src in project Alpha.");
        no(&rig, &["file", "get", "."], 2, "needs a name for its folder here");
        assert_eq!((rig.boots(), has_disk(&rig.project())), (0, false));
        write(&rig, &[("src/a.txt", "one\n"), ("src/deep/b.txt", "x"), (".git/objects/x", "x"), ("naïve b.txt", "12345")]);
        std::os::unix::fs::symlink("a.txt", rig.disk().join("src").join("link")).unwrap();
        fs::create_dir(rig.disk().join("empty")).unwrap();
        let paths = |line: &[&str]| -> Vec<String> { arr(&yes(&rig, line)["entries"]).iter().map(|e| format!("{} {}", s(&e["kind"]), s(&e["path"]))).collect() };
        assert_eq!(paths(&["file", "list"]), ["folder .git", "folder empty", "file naïve b.txt", "folder src"]);
        assert_eq!(paths(&["file", "list", "-r"]), ["folder .git", "folder empty", "file naïve b.txt", "folder src", "file src/a.txt", "folder src/deep", "file src/deep/b.txt", "link src/link"]);
        assert_eq!(paths(&["file", "list", "/data/project/src/"]), ["file src/a.txt", "folder src/deep", "link src/link"]);
        let r = yes(&rig, &["file", "list", "src\\a.txt"]);
        assert!(r["path"] == "src/a.txt" && r["cut"] == false && arr(&r["entries"]).len() == 1 && r["entries"][0]["bytes"] == 4 && s(&r["entries"][0]["modified"]).ends_with('Z'), "{r}");
        no(&rig, &["file", "list", "nothing"], 2, "There is no nothing in project Alpha.");
        no(&rig, &["file", "list", "src/a.txt/x"], 2, "There is no src/a.txt/x");
        let out = rig.go(&["file", "list"]).out;
        assert!(out.lines().count() == 4 && out.starts_with("folder   20") && out.contains("5 bytes  20") && out.ends_with("  src/\n"), "{out}");
        assert_eq!(rig.go(&["file", "list", "empty"]).out, "empty is empty.\n");
        // It is no session.
        assert!(profile::chats(&rig.project()).is_empty());
    }
    #[cfg(unix)]
    #[test]
    fn what_comes_out_of_a_project_replaces_nothing_unless_told_to() {
        let mut rig = ready();
        write(&rig, &[("src/a.txt", "one\n"), ("src/deep/ü b.txt", "two\n"), ("src/README", "r"), ("src/readme", "R"), ("src/a:b", "x"), ("src/aux/x.txt", "x"), ("-dash", "d")]);
        std::os::unix::fs::symlink("a.txt", rig.disk().join("src").join("link")).unwrap();
        fs::hard_link(rig.disk().join("src/a.txt"), rig.disk().join("src/hard")).unwrap();
        fs::create_dir(rig.disk().join("src").join("empty")).unwrap();
        let out = rig.home.join("out");
        fs::create_dir(&out).unwrap();
        let to = |name: &str| out.join(name).to_str().unwrap().to_string();
        let r = yes(&rig, &["file", "get", "src/a.txt", &to("")]);
        assert!(r["saved"] == to("a.txt") && r["kind"] == "file" && r["files"] == 1 && r["bytes"] == 4 && r["left_out_count"] == 0 && r["vm_clean"] == true, "{r}");
        assert_eq!(read(to("a.txt")), "one\n");
        // A folder that is there takes a file in, also without a slash. What is there stays.
        write(&rig, &[("src/a.txt", "new\n")]);
        let boots = rig.boots();
        no(&rig, &["file", "get", "src/a.txt", out.to_str().unwrap()], 2, "a.txt is there already. --replace replaces it.");
        no(&rig, &["file", "get", "src/a.txt", &to("a.txt")], 2, "a.txt is there already.");
        no(&rig, &["file", "get", "src/a.txt", &to("no/x")], 2, "There is no folder for");
        no(&rig, &["file", "get", "src/a.txt", &to("no/")], 2, "There is no folder ");
        no(&rig, &["file", "get", "src/a.txt", &to("CON")], 2, "Windows cannot have a file called CON.");
        no(&rig, &["file", "get", "src/a:b", &to("")], 2, "Windows cannot have a file called a:b.");
        no(&rig, &["file", "get", "src/a.txt", rig.data().to_str().unwrap()], 2, "one of Baryframe's own folders");
        no(&rig, &["file", "get", ".", &to("")], 2, "needs a name for its folder here");
        assert_eq!((rig.boots(), read(to("a.txt")).as_str()), (boots, "one\n"));
        yes(&rig, &["file", "get", "src/a.txt", &to("a.txt"), "--replace"]);
        assert_eq!(read(to("a.txt")), "new\n");
        assert_eq!(rig.go(&["file", "get", "-p", "Alpha", "--json", "--", "-dash", &to("dash")]).result()["path"], "-dash");
        // A folder comes whole, without what Windows cannot have.
        let r = yes(&rig, &["file", "get", "src", &to("")]);
        assert!(r["saved"] == to("src") && r["kind"] == "folder", "{r}");
        let left: Vec<String> = arr(&r["left_out"]).iter().map(|l| format!("{} {}", s(&l["reason"]), s(&l["path"]))).collect();
        assert!(left.len() == 6 && ["name a:b", "name aux", "name aux/x.txt", "link link"].iter().all(|w| left.contains(&w.to_string())) && left.iter().filter(|l| l.starts_with("hardlink ")).count() == 1 && left.iter().any(|l| l.eq_ignore_ascii_case("name readme")), "{left:?}");
        assert_eq!((read(out.join("src/deep/ü b.txt")).as_str(), files(&out.join("src")).len(), r["files"].as_u64()), ("two\n", 4, Some(3)));
        no(&rig, &["file", "get", "src", &to("")], 2, "and a folder is never replaced");
        no(&rig, &["file", "get", "src", &to("src"), "--replace"], 2, "and a folder is never replaced");
        no(&rig, &["file", "get", "src", &to("a.txt"), "--replace"], 2, "and a folder never replaces anything");
        let done = rig.go(&["file", "get", ".", &to("all")]);
        assert!(done.code == 0 && done.out.contains("all. Left out: ") && read(to("all/src/a.txt")) == "new\n", "{} {}", done.out, done.err);
        no(&rig, &["file", "get", "nothing", &to("")], 2, "There is no nothing in project Alpha.");
        no(&rig, &["file", "get", "src/link", &to("")], 2, "src/link is a link in project Alpha.");
        // Stopped, it leaves nothing.
        let t = rig.stop_at_boot();
        no(&rig, &["file", "get", "src", &to("late")], 130, "Stopped.");
        t.join().unwrap();
        rig.halt = Halt::default();
        assert_eq!(files(&out), ["a.txt", "all", "dash", "src"]);
    }
    #[cfg(unix)]
    #[test]
    fn what_goes_into_a_project_is_whole_and_holds_no_keys() {
        use std::os::unix::fs::PermissionsExt;
        let mut rig = ready();
        let here = rig.home.join("here");
        for (f, t) in [("notes.txt", "one\n"), ("build.sh", "#!/bin/sh\necho hi\n"), (".env", "K=1"), ("a.pem", "k"), (".ssh/config", "k"), ("site/i.html", "<p>"), ("site/sub/ü.css", "p {}"), ("site/.git/config", "x"), ("dist/app.js", "1"), ("bare/.git/x", "x")] {
            fs::create_dir_all(here.join(f).parent().unwrap()).unwrap(); fs::write(here.join(f), t).unwrap();
        }
        std::os::unix::fs::symlink("notes.txt", here.join("link")).unwrap();
        fs::write(here.join("h1"), "x").unwrap(); fs::hard_link(here.join("h1"), here.join("h2")).unwrap();
        let at = |name: &str| here.join(name).to_str().unwrap().to_string();
        // What is refused, before a VM starts.
        for (line, why) in [(vec!["file", "put", "-"], "needs a file or a folder"), (vec!["file", "put", "no-such-file"], "There is no file or folder no-such-file."), (vec!["file", "put", &at(".env")], "can hold keys, going by its name"), (vec!["file", "put", &at("a.pem")], "can hold keys"),
            (vec!["file", "put", &at(".ssh")], "can hold keys"), (vec!["file", "put", &at(".ssh/config")], "can hold keys"), (vec!["file", "put", &at("link")], "is a link"), (vec!["file", "put", &at("h1")], "one of several names of the same file"), (vec!["file", "put", &at("bare")], "Left out: .git/."),
            (vec!["file", "put", rig.project().join("project.json").to_str().unwrap()], "one of Baryframe's own files"), (vec!["file", "put", rig.data().to_str().unwrap()], "is never copied into a VM"), (vec!["file", "put", &at("notes.txt"), "/etc/x"], "is not in the project's folder"), (vec!["file", "put", &at("notes.txt"), "../x"], "is not in the project's folder")] { no(&rig, &line, 2, why); }
        assert_eq!((rig.boots(), has_disk(&rig.project())), (0, false));
        // A file, as itself, into folders that are there or not, and under another name.
        let r = yes(&rig, &["file", "put", &at("notes.txt")]);
        assert!(r["path"] == "notes.txt" && r["files"] == 1 && r["bytes"] == 4 && r["replaced"] == false && r["source"] == at("notes.txt"), "{r}");
        for (dest, path) in [("docs/new/", "docs/new/notes.txt"), ("docs", "docs/notes.txt"), ("docs/x y.md", "docs/x y.md"), (".", "notes.txt")] {
            let r = rig.json(&["file", "put", &at("notes.txt"), dest]).result();
            if path == "notes.txt" { assert!(r["exit"] == 2 && s(&r["error"]) == "notes.txt is there already in project Alpha.", "{r}") } else { assert_eq!(r["path"], path, "{r}") }
            assert_eq!(read(rig.disk().join(path)), "one\n");
        }
        let mode = |name: &str| fs::metadata(rig.disk().join(name)).unwrap().permissions().mode() & 0o777;
        yes(&rig, &["file", "put", &at("build.sh")]);
        assert_eq!((mode("build.sh"), mode("notes.txt")), (0o755, 0o644));
        // Only when told to is something replaced, and it stays as it was except for what is in it.
        no(&rig, &["file", "put", &at("notes.txt")], 2, "notes.txt is there already");
        fs::set_permissions(rig.disk().join("notes.txt"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(here.join("notes.txt"), "two\n").unwrap();
        let done = rig.go(&["file", "put", &at("notes.txt"), "--replace"]);
        assert_eq!((done.code, done.out.as_str(), read(rig.disk().join("notes.txt")).as_str(), mode("notes.txt")), (0, "notes.txt (4 bytes) is in project Alpha. It replaced the file that was there.\n", "two\n", 0o600));
        // A folder.
        let r = yes(&rig, &["file", "put", &at("site")]);
        assert!(r["path"] == "site" && r["kind"] == "folder" && r["files"] == 2 && r["left_out"] == json!([{"path": ".git/", "reason": "filtered"}]), "{r}");
        assert_eq!((files(&rig.disk().join("site")), read(rig.disk().join("site/sub/ü.css")).as_str(), mode("site")), (vec!["i.html".to_string(), "sub".into()], "p {}", 0o755));
        no(&rig, &["file", "put", &at("site")], 2, "site is there already");
        fs::write(rig.disk().join("site/own.txt"), "mine").unwrap();
        fs::write(here.join("site/i.html"), "<h1>").unwrap();
        let r = yes(&rig, &["file", "put", &at("site"), "--replace"]);
        assert!(r["replaced"] == true && read(rig.disk().join("site/i.html")) == "<h1>" && read(rig.disk().join("site/own.txt")) == "mine", "{r}");
        assert_eq!(yes(&rig, &["file", "put", &at("site"), "copies/"])["path"], "copies/site");
        // Build output goes in when the owner names it.
        assert_eq!(yes(&rig, &["file", "put", &at("dist"), "web"])["path"], "web");
        // What has the name already and is something else.
        fs::create_dir(rig.disk().join("docs/build.sh")).unwrap();
        no(&rig, &["file", "put", &at("build.sh"), "docs", "--replace"], 2, "docs/build.sh is a folder in project Alpha");
        no(&rig, &["file", "put", &at("site"), "notes.txt", "--replace"], 2, "notes.txt is a file in project Alpha");
        std::os::unix::fs::symlink("notes.txt", rig.disk().join("way")).unwrap();
        no(&rig, &["file", "put", &at("build.sh"), "way", "--replace"], 2, "way is a link");
        // Stopped, it leaves nothing, and nothing else was left behind either.
        let t = rig.stop_at_boot();
        no(&rig, &["file", "put", &at("site"), "late"], 130, "Stopped.");
        t.join().unwrap();
        rig.halt = Halt::default();
        assert_eq!(files(&rig.disk()), ["build.sh", "copies", "docs", "notes.txt", "site", "way", "web"]);
        assert_eq!(files(&rig.disk().join("docs")), ["build.sh", "new", "notes.txt", "x y.md"]);
    }
    /// Without the files of the VM nothing can be done, and that is said before anything is made.
    #[test]
    fn without_a_vm_there_is_no_way_in_or_out() {
        let rig = Rig::new();
        rig.go(&["project", "create", "Alpha"]);
        fs::write(rig.home.join("a.txt"), "x").unwrap();
        no(&rig, &["file", "put", rig.home.join("a.txt").to_str().unwrap()], 3, "A VM cannot start here.");
        assert_eq!(files(&rig.project()), ["project.json"]);
    }
}
