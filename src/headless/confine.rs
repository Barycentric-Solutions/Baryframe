//! How Windows holds commands to a folder of this computer. Each project has an identity of its own for them, an AppContainer. It has
//! only the rights that were given to it by name: on the folder, except for what can hold keys, on tools that the owner named, and on
//! the two folders that local.rs keeps for it. Windows refuses it everything else, the network included. None of this needs the rights
//! of an administrator. Before a command runs, its token is tried on what has to be closed to it.
use super::{has_key, local::{self, Cage, Cages, Call, Right, Room, Running}};
use crate::{err, windows::wide, Fail, Stop};
use std::{collections::BTreeMap, fs::{self, File}, io, os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}}, path::{Path, PathBuf}, ptr::null_mut,
    sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, Condvar, Mutex}, thread, time::{Duration, Instant}};
use winapi::{shared::minwindef::{DWORD, HKEY}, um::{errhandlingapi::SetErrorMode, fileapi::*, handleapi::{DuplicateHandle, INVALID_HANDLE_VALUE}, jobapi2::*, processthreadsapi::*, securitybaseapi::*, synchapi::WaitForSingleObject,
    userenv::{CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName}, winbase::{GetFileInformationByHandleEx, STARTUPINFOEXW}, winnt::{self, HANDLE, PSID}, winreg::*}};

fn own(h: HANDLE) -> OwnedHandle { unsafe { OwnedHandle::from_raw_handle(h as _) } }
fn raw(h: &impl AsRawHandle) -> HANDLE { h.as_raw_handle() as _ }
/// What Windows says about the last call.
fn last(what: &str) -> Fail { Fail::Error(format!("{what} {}", io::Error::last_os_error())) }
/// A path for Windows as it is: long ones too, and nothing in it means something else.
fn long(p: &Path) -> Vec<u16> { let t = p.as_os_str(); if t.to_string_lossy().starts_with(r"\\") { t.encode_wide().chain(Some(0)).collect() } else { r"\\?\".encode_utf16().chain(t.encode_wide()).chain(Some(0)).collect() } }
fn text(b: &[u16]) -> String { String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]) }

// ---- the identity ----
fn called(id: &str) -> String { format!("Baryframe.{id}") }
/// The identity of a project's commands. The same name always gives the same one. A process can have it only once it was made here.
fn identity(id: &str, make: bool) -> crate::Result<Vec<u8>> {
    const THERE: i32 = 0x8007_00B7_u32 as i32;
    let (name, what, mut sid) = (wide(&called(id)), wide("Commands of a Baryframe project"), null_mut::<winapi::ctypes::c_void>() as PSID);
    unsafe {
        let mut hr = if make { CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), what.as_ptr(), null_mut(), 0, &mut sid) } else { THERE };
        if hr == THERE { hr = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) }
        if hr < 0 || sid.is_null() { return err(format!("Windows could not make an identity for the commands. {}", io::Error::from_raw_os_error(hr))) }
        let all = bytes(sid);
        FreeSid(sid);
        Ok(all)
    }
}
/// # Safety
/// It has to point to an identity.
unsafe fn bytes(sid: PSID) -> Vec<u8> { std::slice::from_raw_parts(sid as *const u8, GetLengthSid(sid) as usize).to_vec() }
/// S-1-15-3-1: the right to reach the internet, which a process has or has not.
const INTERNET: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 15, 3, 0, 0, 0, 1, 0, 0, 0];
/// S-1-15-2-1: every AppContainer of this computer.
const EVERY: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 15, 2, 0, 0, 0, 1, 0, 0, 0];

// ---- permissions of one item ----
/// What Windows calls read and execute, and modify. Neither lets anybody change permissions, or delete what is closed in a folder.
const READ: u32 = 0x1200A9;
const WRITE: u32 = 0x1301BF;
/// WRITE without the right to delete or move the item itself.
const STAY: u32 = 0x1201BF;
/// WRITE with the right to remove anything from a folder, also what is only read in it.
const REMOVE: u32 = 0x1301FF;
fn mask(r: Right) -> u32 { match r { Right::None => 0, Right::Read => READ, Right::Write => WRITE, Right::Packages => REMOVE } }
/// To read the permissions of an item and what it is. With the second, to change them.
const LOOK: u32 = winnt::READ_CONTROL | winnt::FILE_READ_ATTRIBUTES;
const CHANGE: u32 = LOOK | winnt::WRITE_DAC;
/// The item itself, a link too, and nothing of what is in it. So nobody who has it open is in the way.
fn opened(path: &Path, rights: u32) -> io::Result<OwnedHandle> { open(path, rights, winapi::um::winbase::FILE_FLAG_OPEN_REPARSE_POINT) }
fn open(path: &Path, rights: u32, more: u32) -> io::Result<OwnedHandle> {
    let h = unsafe { CreateFileW(long(path).as_ptr(), rights, 7, null_mut(), OPEN_EXISTING, winapi::um::winbase::FILE_FLAG_BACKUP_SEMANTICS | more, null_mut()) };
    if h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(own(h)) }
}
/// The permissions of an item, as Windows keeps them.
struct Dacl<'a> { control: u16, revision: u8,
    /// None: it has no list, and then anybody may do anything.
    all: Option<Vec<&'a [u8]>> }
fn dacl<'a>(h: &OwnedHandle, b: &'a mut Vec<u8>) -> io::Result<Dacl<'a>> {
    loop {
        let mut need = 0;
        if unsafe { GetKernelObjectSecurity(raw(h), winnt::DACL_SECURITY_INFORMATION, b.as_mut_ptr() as _, b.len() as u32, &mut need) } != 0 { break }
        let e = io::Error::last_os_error();
        if need as usize <= b.len() { return Err(e) }
        b.resize(need as usize, 0);
    }
    let b: &'a [u8] = b;
    let (two, four) = (|i: usize| u16::from_le_bytes([b[i], b[i + 1]]), |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]));
    let (control, at) = (two(2), four(16) as usize);
    if control & winnt::SE_DACL_PRESENT == 0 || at == 0 { return Ok(Dacl { control, revision: 2, all: None }) }
    let (mut all, mut next) = (vec![], at + 8);
    for _ in 0..two(at + 4) { let size = two(next + 2) as usize; all.push(&b[next..next + size]); next += size }
    Ok(Dacl { control, revision: b[at], all: Some(all) })
}
/// What an item is to give to the identity: for itself, and passed on to what is made in it.
#[derive(Clone, Copy, PartialEq)]
struct Want { own: u32, below: u32 }
/// Entries pass on to files, to folders, not further than one level, and may be not for the item itself.
const FILES: u8 = 1;
const FOLDERS: u8 = 2;
const ONCE: u8 = 4;
const ONLY: u8 = 8;
const INHERITED: u8 = 16;
impl Dacl<'_> {
    /// What one identity is allowed here: on the item itself, and by what files and folders made in it get.
    fn of(&self, who: &[u8]) -> [u32; 3] {
        let mut out = [0; 3];
        for e in self.all.iter().flatten().filter(|e| e[0] == 0 && e[8..] == *who) {
            let rights = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
            for (i, on) in [e[1] & ONLY == 0, e[1] & FILES != 0, e[1] & FOLDERS != 0].iter().enumerate() { if *on { out[i] |= rights } }
        }
        out
    }
    fn good(&self, who: &[u8], want: Want, folder: bool) -> bool {
        // An entry of another kind for it was not made here.
        if self.all.iter().flatten().any(|e| e.ends_with(who) && (e[0] != 0 || e[1] & ONCE != 0)) { return false }
        let [own, files, folders] = self.of(who);
        own == want.own && (!folder || files == want.below && folders == want.below)
    }
    /// Puts the entries for one identity where Windows wants them, behind the others that were made for the item and before those that
    /// it inherited. All others stay as they are.
    fn give(&self, h: &OwnedHandle, who: &[u8], want: Want, folder: bool) -> io::Result<()> {
        let Some(all) = &self.all else { return Err(io::Error::other("It has no permissions at all.")) };
        let entry = |flags: u8, rights: u32| [&[0, flags][..], &(8 + who.len() as u16).to_le_bytes(), &rights.to_le_bytes(), who].concat();
        let new = match want { Want { own: 0, .. } => vec![], _ if !folder => vec![entry(0, want.own)], _ if want.own == want.below => vec![entry(FILES | FOLDERS, want.own)], _ => vec![entry(0, want.own), entry(FILES | FOLDERS | ONLY, want.below)] };
        let rest: Vec<&[u8]> = all.iter().copied().filter(|e| !e.ends_with(who)).collect();
        let at = rest.iter().position(|e| e[1] & INHERITED != 0).unwrap_or(rest.len());
        let list: Vec<&[u8]> = rest[..at].iter().copied().chain(new.iter().map(Vec::as_slice)).chain(rest[at..].iter().copied()).collect();
        let (size, count) = (8 + list.iter().map(|e| e.len()).sum::<usize>(), list.len() as u16);
        let size = u16::try_from(size).map_err(|_| io::Error::other("Its list of permissions is full."))?;
        // Whether it inherits stays as it is. To keep the mark for it, Windows wants to be asked for it.
        let bits = winnt::SE_SELF_RELATIVE | winnt::SE_DACL_PRESENT | self.control & (winnt::SE_DACL_PROTECTED | winnt::SE_DACL_AUTO_INHERITED) | if self.control & winnt::SE_DACL_AUTO_INHERITED != 0 { winnt::SE_DACL_AUTO_INHERIT_REQ } else { 0 };
        let mut sd = [&[1, 0][..], &bits.to_le_bytes(), &[0; 12], &20u32.to_le_bytes(), &[self.revision, 0], &size.to_le_bytes(), &count.to_le_bytes(), &[0; 2], &list.concat()].concat();
        if unsafe { SetKernelObjectSecurity(raw(h), winnt::DACL_SECURITY_INFORMATION, sd.as_mut_ptr() as _) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}
/// The drive a folder is on, or the folder that stands for it.
fn drive(dir: &Path) -> io::Result<String> {
    let mut b = [0; 1024];
    if unsafe { GetVolumePathNameW(wide(&dir.to_string_lossy()).as_ptr(), b.as_mut_ptr(), b.len() as u32) } == 0 { Err(io::Error::last_os_error()) } else { Ok(text(&b)) }
}
/// Every name that a file has on its drive.
fn names(path: &Path, drive: &str) -> Vec<String> {
    let (mut all, mut b, mut n) = (vec![], vec![0; 4096], 4096);
    unsafe {
        let f = FindFirstFileNameW(long(path).as_ptr(), 0, &mut n, b.as_mut_ptr());
        if f == INVALID_HANDLE_VALUE { return all }
        loop {
            all.push(format!("{}{}", drive.trim_end_matches('\\'), text(&b)));
            n = b.len() as u32;
            if FindNextFileNameW(f, &mut n, b.as_mut_ptr()) == 0 { break }
        }
        FindClose(f);
    }
    all
}
/// The rest of a path below a folder.
fn below(dir: &Path, path: &str) -> Option<String> {
    let (dir, path) = (dir.to_string_lossy().trim_end_matches('\\').to_lowercase(), path.to_lowercase());
    path.strip_prefix(&dir)?.strip_prefix('\\').map(String::from)
}

// ---- all that is in a folder ----
/// Goes through a folder and gives an identity what it is to have on each item, or takes back what it has.
struct Walk<'a> { who: &'a [u8], root: &'a Path, drive: String, tools: &'a [PathBuf],
    /// Whether the name of an item counts, as it does in the folder. In a tool's folder all is alike.
    named: bool,
    clear: bool, stop: &'a Stop, todo: Mutex<(Vec<(PathBuf, Right)>, usize)>, more: Condvar, changed: AtomicUsize, bad: AtomicBool, told: Mutex<Told> }
#[derive(Default)]
struct Told {
    /// What keeps commands from running at all.
    wrong: Option<String>,
    /// Files that are closed because they are files of another folder too, with the name they have there, and how many there are.
    linked: (usize, Option<(PathBuf, String)>),
    /// What is not the owner's to open.
    theirs: (usize, Option<PathBuf>),
    /// Links that are closed. So what they lead to has to be closed too.
    leads: Vec<PathBuf>,
    /// Some of what is closed, to be tried before a command runs.
    closed: Vec<PathBuf> }
impl<'a> Walk<'a> {
    fn new(who: &'a [u8], root: &'a Path, tools: &'a [PathBuf], named: bool, clear: bool, stop: &'a Stop) -> io::Result<Walk<'a>> {
        Ok(Walk { who, root, drive: drive(root)?, tools, named, clear, stop, todo: Mutex::default(), more: Condvar::new(), changed: AtomicUsize::new(0), bad: AtomicBool::new(false), told: Mutex::default() })
    }
    fn over(&self) -> bool { self.stop.is_set() || self.bad.load(Ordering::Relaxed) }
    fn fail(&self, why: String) { self.told.lock().unwrap().wrong.get_or_insert(why); self.bad.store(true, Ordering::Relaxed) }
    fn theirs(&self, path: &Path) { let mut t = self.told.lock().unwrap(); t.theirs.0 += 1; t.theirs.1.get_or_insert_with(|| path.into()); }
    /// Everything in a folder, on several threads. `slow` is called once if it takes a while.
    fn go(&self, top: &Path, right: Right, slow: &dyn Fn()) {
        self.todo.lock().unwrap().0.push((top.into(), right));
        let (began, mut told) = (Instant::now(), false);
        thread::scope(|s| {
            let all: Vec<_> = (0..thread::available_parallelism().map_or(4, |n| n.get()).min(8)).map(|_| s.spawn(|| self.work())).collect();
            while all.iter().any(|t| !t.is_finished()) {
                thread::sleep(Duration::from_millis(3));
                if !told && began.elapsed() > Duration::from_millis(800) { told = true; slow() }
            }
        });
    }
    fn work(&self) {
        let mut b = vec![0; 4096];
        loop {
            let (folder, right) = {
                let mut t = self.todo.lock().unwrap();
                loop {
                    if self.over() { return }
                    if let Some(next) = t.0.pop() { t.1 += 1; break next }
                    // Nothing is left, and nobody is in a folder where there could be more.
                    if t.1 == 0 { return }
                    t = self.more.wait_timeout(t, Duration::from_millis(50)).unwrap().0;
                }
            };
            let mut inner = vec![];
            match fs::read_dir(&folder) {
                Ok(list) => for e in list.flatten() {
                    if self.over() { break }
                    let right = if self.clear { Right::None } else if self.named { local::right(right, &e.file_name().to_string_lossy()) } else { right };
                    let path = e.path();
                    if self.item(&path, right, false, &mut b) { inner.push((path, right)) }
                }
                Err(_) => self.theirs(&folder),
            }
            let mut t = self.todo.lock().unwrap();
            t.0.append(&mut inner);
            t.1 -= 1;
            drop(t);
            self.more.notify_all();
        }
    }
    /// Sees to one item, and says whether it is a folder in which more is to be seen to.
    fn item(&self, path: &Path, mut right: Right, top: bool, b: &mut Vec<u8>) -> bool {
        let (h, mine) = match opened(path, CHANGE) {
            Ok(h) => (h, true),
            // It has gone in the meantime.
            Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => return false,
            Err(_) => match opened(path, LOOK) { Ok(h) => (h, false), Err(_) => { self.theirs(path); return false } },
        };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(raw(&h), &mut info) } == 0 { self.theirs(path); return false }
        // A link is one item, whatever it leads to. That has its own permissions, and nothing goes there from here.
        let link = info.dwFileAttributes & winnt::FILE_ATTRIBUTE_REPARSE_POINT != 0 && link(&h);
        let folder = info.dwFileAttributes & winnt::FILE_ATTRIBUTE_DIRECTORY != 0 && !link;
        // Tools for packages put one copy of a file into many folders. Commands may remove it from this one and change it in none.
        if self.named && !self.clear && !folder && info.nNumberOfLinks > 1 { right = if right == Right::Packages { Right::Read } else { right.min(self.linked(path, info.nNumberOfLinks)) } }
        let want = if self.clear { Want { own: 0, below: 0 } } else { Want { own: if top && right == Right::Write { STAY } else { mask(right) }, below: mask(right) } };
        let now = match dacl(&h, b) { Ok(d) => d, Err(_) => { self.theirs(path); return folder } };
        let good = now.good(self.who, want, folder);
        if !self.clear && right < Right::Write {
            let open = now.all.is_none() || now.of(&EVERY)[0] & !want.own != 0;
            if open { self.fail(format!("{} is open to every app of this computer, so Windows cannot close it to commands. None was run.", path.display())); return false }
            if right == Right::None && !folder { let mut t = self.told.lock().unwrap(); if link { t.leads.push(path.into()) } else if t.closed.len() < 3 { t.closed.push(path.into()) } }
        }
        if good || now.all.is_none() { return folder }
        if mine && now.give(&h, self.who, want, folder).is_ok() { self.changed.fetch_add(1, Ordering::Relaxed); return folder }
        if !self.clear && now.of(self.who).iter().any(|r| r & !want.below != 0) { self.fail(format!("{} is open to commands and should not be, and its permissions are not yours to change. None was run.", path.display())) }
        self.theirs(path);
        folder
    }
    /// What commands may do with a file that has several names: the least of what they may do with it under any of them. Outside of the
    /// folder that is nothing, except to read what lies in a tool's. Git shares its own objects like that with a copy next door.
    fn linked(&self, path: &Path, links: u32) -> Right {
        let git = below(&self.root.join(".git"), &path.to_string_lossy()).is_some();
        let all = names(path, &self.drive);
        if git { return Right::Read }
        if (all.len() as u32) < links { return Right::None }
        let mut least = Right::Write;
        for n in all {
            let r = match below(self.root, &n) { Some(rest) => match rest.split('\\').fold(Right::Write, local::right) { Right::Packages => Right::Read, r => r }, None if self.tools.iter().any(|t| below(t, &n).is_some()) => Right::Read, None => Right::None };
            if r == Right::None && below(self.root, &n).is_none() { let mut t = self.told.lock().unwrap(); t.linked.0 += 1; t.linked.1.get_or_insert_with(|| (path.into(), n.clone())); }
            least = least.min(r);
        }
        least
    }
    /// How it went.
    fn end(self) -> crate::Result<(usize, Told)> {
        let told = self.told.into_inner().unwrap();
        if let Some(why) = told.wrong { return err(why) }
        if self.stop.is_set() { return Err(Fail::Stopped) }
        Ok((self.changed.into_inner(), told))
    }
}
/// Whether something that Windows treats in a way of its own is a name for something else, as links and junctions are. Files in
/// OneDrive are not.
fn link(h: &OwnedHandle) -> bool {
    let mut tag = [0u32; 2];
    unsafe { GetFileInformationByHandleEx(raw(h), 9, tag.as_mut_ptr() as _, 8) == 0 || tag[1] & 0x2000_0000 != 0 }
}

// ---- what a command finds around it ----
fn folders() -> Vec<PathBuf> { local::system() }
fn shell() -> PathBuf { super::system::known().windows.first().cloned().unwrap_or(r"C:\Windows".into()).join(r"System32\WindowsPowerShell\v1.0\powershell.exe") }
/// The owner's variables, by their names in capitals.
fn mine() -> BTreeMap<String, String> { std::env::vars_os().map(|(k, v)| (k.to_string_lossy().to_uppercase(), v.to_string_lossy().into_owned())).filter(|(k, _)| !k.is_empty() && !k.starts_with('=')).collect() }
/// What a confined command gets of them: what says how Windows is set up, and what names a folder that it can read. The rest can hold
/// anything, and names places that are closed to it.
const KEPT: [&str; 18] = ["SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PROGRAMDATA", "ALLUSERSPROFILE", "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432", "COMMONPROGRAMFILES", "COMMONPROGRAMFILES(X86)", "COMMONPROGRAMW6432",
    "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "PROCESSOR_IDENTIFIER", "PATHEXT", "OS", "TZ"];
/// Where programs keep what is theirs. Windows says that there is no such place if these are not in the home folder, and then some
/// programs, PowerShell among them, write to the folder they are in.
const LOCAL: &str = r"AppData\Local";
const ROAMING: &str = r"AppData\Roaming";
fn around(room: &Room, calls: &Path, work: &Path, temp: &Path) -> BTreeMap<String, String> {
    let (all, t) = (mine(), |p: &Path| p.to_string_lossy().into_owned());
    let readable: Vec<PathBuf> = folders().into_iter().chain(room.tools.iter().cloned()).collect();
    let open = |p: &Path| p.is_absolute() && { let p = crate::resolve(p); readable.iter().any(|r| crate::guest::within(&p, r)) };
    let mut out: BTreeMap<String, String> = all.iter().filter(|(k, v)| KEPT.contains(&k.as_str()) || !k.starts_with("PSMODULE") && !v.contains(';') && Path::new(v).is_dir() && open(Path::new(v))).map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut path: Vec<PathBuf> = vec![];
    let own = all.get("PATH").map(|p| std::env::split_paths(p).filter(|p| open(p)).collect::<Vec<_>>()).unwrap_or_default();
    for p in own.into_iter().chain(room.tools.iter().flat_map(|t| [t.clone(), t.join("bin"), t.join("Scripts"), t.join("cmd")]).filter(|p| p.is_dir())) { if !path.contains(&p) { path.push(p) } }
    out.insert("PATH".into(), path.iter().map(|p| t(p)).collect::<Vec<_>>().join(";"));
    for k in ["USERPROFILE", "HOME"] { out.insert(k.into(), t(work)); }
    for (k, v) in [("LOCALAPPDATA", work.join(LOCAL)), ("APPDATA", work.join(ROAMING)), ("PSMODULEANALYSISCACHEPATH", work.join(LOCAL).join("PowerShellModules"))] { out.insert(k.into(), t(&v)); }
    let (disk, rest) = { let w = t(work); (w.chars().take(2).collect::<String>(), w.chars().skip(2).collect::<String>()) };
    for (k, v) in [("HOMEDRIVE", disk.as_str()), ("HOMEPATH", &rest), ("TEMP", &t(temp)), ("TMP", &t(temp)), ("NODE_OPTIONS", &format!("--require \"{}\"", t(&calls.join("node.js")).replace('\\', "/"))), ("NODE_PRESERVE_SYMLINKS", "1"), ("NODE_PRESERVE_SYMLINKS_MAIN", "1"),
        ("PYTHONPATH", &t(&calls.join("python"))), ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "safe.directory"), ("GIT_CONFIG_VALUE_0", "*"), ("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")] { out.insert(k.into(), v.into()); }
    out
}
/// What a command without confinement gets: everything of the owner's but keys.
fn whole() -> BTreeMap<String, String> { mine().into_iter().filter(|(k, v)| !secret(k, v)).collect() }
fn secret(k: &str, v: &str) -> bool { ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"].iter().any(|w| k.contains(w)) || has_key(v) }
/// Put in front of a command: how PowerShell goes about the folders above that are closed to it, and the same for Node and Python.
/// Without confinement nothing is in the way, and only the first part of PowerShell's is used.
const BOOT: &str = include_str!("assets/boot.ps1");
const NODE: &str = include_str!("assets/node.js");
const PYTHON: &str = include_str!("assets/sitecustomize.py");
fn plain() -> &'static str { BOOT.split("# ---- only in confinement").next().unwrap() }
/// PowerShell's own part of the command line. The script is in a file, so nothing of it takes part here.
const LINE: &str = "try{. ([scriptblock]::Create([IO.File]::ReadAllText($env:BF_BOOT)))}catch{[Console]::Error.WriteLine('Baryframe could not set up PowerShell: '+$_);exit 97};\
    try{$BF_S=[IO.File]::ReadAllText($env:BF_CALL);$null=[scriptblock]::Create($BF_S);$BF_S=[scriptblock]::Create($BF_S+[char]10+'$global:BF_OK=$?')}catch{[Console]::Error.WriteLine($_.Exception.InnerException.Message);exit 1};\
    . $BF_S;if($BF_OK -eq $false){if($LASTEXITCODE){exit $LASTEXITCODE};exit 1};exit 0";

// ---- one run ----
pub struct Windows;
/// A group of processes that end together.
fn job(limit: bool) -> crate::Result<OwnedHandle> {
    let h = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
    if h.is_null() { return Err(last("Windows could not make a group for the commands.")) }
    let h = own(h);
    if limit {
        let mut l: winnt::JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        l.BasicLimitInformation.LimitFlags = winnt::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | winnt::JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        l.BasicLimitInformation.ActiveProcessLimit = 512;
        if unsafe { SetInformationJobObject(raw(&h), winnt::JobObjectExtendedLimitInformation, &mut l as *mut _ as _, std::mem::size_of_val(&l) as u32) } == 0 { return Err(last("Windows could not limit the commands.")) }
    }
    Ok(h)
}
struct Pen { room: Room, who: Vec<u8>, calls: PathBuf, vars: BTreeMap<String, String>, run: OwnedHandle,
    /// Files that commands must not be able to read, tried before each of them runs.
    closed: Vec<PathBuf> }
struct Beast { process: OwnedHandle, group: OwnedHandle }

/// Whether this program runs with the rights of an administrator.
pub fn elevated() -> bool {
    let mut t = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), winnt::TOKEN_QUERY, &mut t) } == 0 { return true }
    fact(&own(t), winnt::TokenElevation).is_none_or(|b| b[..4] != [0; 4])
}
/// One thing that a token says of itself.
fn fact(token: &OwnedHandle, what: winnt::TOKEN_INFORMATION_CLASS) -> Option<Vec<u8>> {
    let (mut b, mut n) = (vec![0u8; 4096], 0);
    // Whether it is elevated is only told to a buffer of exactly that size.
    [4096, 4].iter().any(|size| unsafe { GetTokenInformation(raw(token), what, b.as_mut_ptr() as _, *size, &mut n) } != 0).then_some(b)
}
impl Cages for Windows {
    fn able(&self, dir: Option<&Path>, confined: bool) -> Result<(), String> {
        if elevated() { return Err("This program runs with the rights of an administrator, and commands on this computer would have them too. Start it without them.".into()) }
        if !shell().is_file() { return Err(format!("{} is not there, and commands on this computer need it.", shell().display())) }
        let Some(dir) = dir.filter(|_| confined) else { return Ok(()) };
        let disk = drive(dir).map_err(|e| format!("Windows does not say which drive {} is on. {e}", dir.display()))?;
        let mut flags: DWORD = 0;
        unsafe {
            if GetDriveTypeW(wide(&disk).as_ptr()) == winapi::um::winbase::DRIVE_REMOTE { return Err(format!("{} is not on a drive of this computer, so Windows cannot hold commands to it.", dir.display())) }
            if GetVolumeInformationW(wide(&disk).as_ptr(), null_mut(), 0, null_mut(), null_mut(), &mut flags, null_mut(), 0) == 0 || flags & winnt::FILE_PERSISTENT_ACLS == 0 { return Err(format!("{disk} keeps no permissions, so Windows cannot hold commands to a folder there. Drives with NTFS do.")) }
        }
        opened(dir, CHANGE).map(|_| ()).map_err(|_| format!("The permissions of {} are not yours to change, so Windows cannot let commands into it and hold them there.", dir.display()))
    }
    fn saved(&self) -> Vec<(String, String)> { [(HKEY_CURRENT_USER, "Environment"), (HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment")].iter().flat_map(|(root, key)| values(*root, key)).collect() }
    fn open(&self, room: &Room, stop: &Stop, tell: &dyn Fn(&str)) -> crate::Result<Box<dyn Cage>> {
        // A program that crashes ends. Nobody would see a window that asks what to do about it.
        unsafe { SetErrorMode(0x0001 | 0x0002 | 0x8000); }
        let (calls, work) = (crate::resolve(&room.calls()), crate::resolve(&room.work()));
        if !room.confined {
            fs::write(calls.join("plain.ps1"), plain())?;
            return Ok(Box::new(Pen { room: room.clone(), who: vec![], calls, vars: whole(), run: job(true)?, closed: vec![] }));
        }
        let who = identity(&room.id, true)?;
        let slow = |dir: &Path| { let t = format!("Making {} ready for commands", dir.display()); move || tell(&t) };
        // The project's own two first: what is made in them from now on has their entry.
        let mut b = vec![0; 4096];
        for (dir, right) in [(&calls, Right::Read), (&work, Right::Write)] {
            let w = Walk::new(&who, dir, &[], false, false, stop)?;
            w.item(dir, right, false, &mut b);
            let (_, told) = w.end()?;
            if let Some(p) = told.theirs.1 { return err(format!("Commands could not be let into {}. Its permissions are not yours to change.", p.display())) }
        }
        fs::create_dir_all(calls.join("python"))?;
        for (name, body) in [("boot.ps1", BOOT), ("node.js", NODE), (r"python\sitecustomize.py", PYTHON)] { if fs::read(calls.join(name)).ok().as_deref() != Some(body.as_bytes()) { fs::write(calls.join(name), body)? } }
        // Windows itself sends an AppContainer here for its temporary files.
        let temp = work.join(LOCAL).join("Packages").join(called(&room.id)).join("AC").join("Temp");
        let _ = fs::remove_dir_all(&temp);
        for d in [&temp, &work.join(ROAMING)] { fs::create_dir_all(d)?; }
        for dir in &room.tools {
            // All that is in it comes first. So one that has its entry is ready, and what is added to it later has one from the start.
            let w = Walk::new(&who, dir, &[], false, false, stop)?;
            if opened(dir, LOOK).and_then(|h| dacl(&h, &mut b).map(|d| d.good(&who, Want { own: READ, below: READ }, true))).unwrap_or(false) { continue }
            w.go(dir, Right::Read, &slow(dir));
            if !w.over() { w.item(dir, Right::Read, false, &mut b); }
            let (n, told) = w.end()?;
            tell(&format!("Commands can read {} now: {}", dir.display(), items(n)));
            if let Some(p) = &told.theirs.1 { tell(&format!("Not opened to them, because it is not yours to open: {}", some(told.theirs.0, p))) }
        }
        let w = Walk::new(&who, &room.dir, &room.tools, true, false, stop)?;
        w.item(&room.dir, Right::Write, true, &mut b);
        if !w.over() { w.go(&room.dir, Right::Write, &slow(&room.dir)) }
        let leads = std::mem::take(&mut w.told.lock().unwrap().leads);
        for to in leads.iter().filter(|l| l.exists()).map(|l| crate::resolve(l)).filter(|to| below(&room.dir, &to.to_string_lossy()).is_some()) {
            if !w.over() && w.item(&to, Right::None, false, &mut b) { w.go(&to, Right::None, &|| {}) }
        }
        let (n, told) = w.end()?;
        if n > 0 { tell(&format!("Commands were let into {}: {}", room.dir.display(), items(n))) }
        if let Some((here, there)) = &told.linked.1 { tell(&format!("Closed to commands, because it is a file of another folder too: {}. It is also {there}. --tools with that folder opens it for reading.", some(told.linked.0, here))) }
        if let Some(p) = &told.theirs.1 { tell(&format!("Closed to commands, because it is not yours to open: {}", some(told.theirs.0, p))) }
        let vars = around(room, &calls, &work, &temp);
        Ok(Box::new(Pen { room: room.clone(), who, calls, vars, run: job(true)?, closed: told.closed }))
    }
    fn release(&self, room: &Room) -> crate::Result<()> {
        let (who, stop, mut b, mut left) = (identity(&room.id, false)?, Stop::new(), vec![0; 4096], None);
        // Another folder in its place never had any of it.
        let dir = Some(&room.dir).filter(|d| local::mark(d).ok().as_deref() == Some(&room.mark));
        for d in dir.into_iter().chain(&room.tools).filter(|d| d.is_dir()) {
            let w = Walk::new(&who, d, &[], false, true, &stop)?;
            w.item(d, Right::None, false, &mut b);
            w.go(d, Right::None, &|| {});
            left = left.or(w.end()?.1.theirs.1);
        }
        unsafe { DeleteAppContainerProfile(wide(&called(&room.id)).as_ptr()); }
        match left { None => Ok(()), Some(p) => err(format!("It could not be taken back on {}.", p.display())) }
    }
}
fn items(n: usize) -> String { if n == 1 { "1 file or folder".into() } else { format!("{} files and folders", crate::commas(n as u64)) } }
/// The first of several, and how many more there are.
fn some(n: usize, first: &Path) -> String { if n < 2 { first.display().to_string() } else { format!("{} and {} more", first.display(), n - 1) } }
/// The texts in one key of the registry.
fn values(root: HKEY, key: &str) -> Vec<(String, String)> {
    let (mut h, mut all) = (null_mut(), vec![]);
    unsafe {
        if RegOpenKeyExW(root, wide(key).as_ptr(), 0, winnt::KEY_READ, &mut h) != 0 { return all }
        for i in 0.. {
            let (mut name, mut data) = (vec![0u16; 16384], vec![0u16; 32768]);
            let (mut n, mut size, mut kind) = (name.len() as u32, 2 * data.len() as u32, 0);
            match RegEnumValueW(h, i, name.as_mut_ptr(), &mut n, null_mut(), &mut kind, data.as_mut_ptr() as _, &mut size) {
                0 => if kind == winnt::REG_SZ || kind == winnt::REG_EXPAND_SZ { all.push((text(&name[..n as usize]), text(&data[..size as usize / 2]))) },
                // One that is longer than any variable can be.
                234 => {}
                _ => break,
            }
        }
        RegCloseKey(h);
    }
    all
}

impl Pen {
    /// Tries the token of a process that has not run yet. What it is, and what it can open, has to be exactly what was meant.
    fn proved(&self, process: &OwnedHandle, script: &Path) -> crate::Result<()> {
        let no = |what: &str| err(format!("Windows does not hold this command as it should, so it was not run: {what}."));
        let (mut t, mut twin) = (null_mut(), null_mut());
        unsafe {
            if OpenProcessToken(raw(process), winnt::TOKEN_QUERY | winnt::TOKEN_DUPLICATE | winnt::TOKEN_IMPERSONATE, &mut t) == 0 { return Err(last("The rights of the command could not be checked.")) }
            let t = own(t);
            let number = |what| fact(&t, what).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
            if number(winnt::TokenIsAppContainer) != Some(1) { return no("it has no identity of its own") }
            let Some(b) = fact(&t, winnt::TokenAppContainerSid) else { return no("its identity is not known") };
            let sid = usize::from_ne_bytes(b[..std::mem::size_of::<usize>()].try_into().expect("a pointer")) as PSID;
            if sid.is_null() || bytes(sid) != self.who { return no("it has another identity") }
            if number(winnt::TokenCapabilities) != Some(self.room.net as u32) { return no("it has other rights on the network") }
            if number(winnt::TokenElevation) != Some(0) { return no("it has the rights of an administrator") }
            if DuplicateTokenEx(raw(&t), winnt::TOKEN_QUERY | winnt::TOKEN_IMPERSONATE, null_mut(), winnt::SecurityImpersonation, winnt::TokenImpersonation, &mut twin) == 0 { return Err(last("The rights of the command could not be checked.")) }
            let twin = own(twin);
            let (add, git) = (winnt::FILE_ADD_FILE, self.room.dir.join(".git"));
            let tries = [(self.room.own.join("project.json"), winnt::GENERIC_READ, false, "it can read outside of the folder"), (self.room.own.clone(), add, false, "it can write outside of the folder"), (self.calls.clone(), add, false, "it can change its own script"),
                (git.join("config"), winnt::GENERIC_WRITE, false, "it can change Git's settings"), (git.join("hooks"), add, false, "it can add a hook to Git"), (script.into(), winnt::GENERIC_READ, true, "it cannot read its script"), (self.room.dir.clone(), winnt::GENERIC_READ | add, true, "it cannot write in the folder")];
            let tries: Vec<_> = tries.into_iter().chain(self.closed.iter().map(|p| (p.clone(), winnt::GENERIC_READ, false, "it can read a file that is closed to it"))).collect();
            // From here to the end this thread has the command's rights, and does nothing but ask Windows.
            if SetThreadToken(null_mut(), raw(&twin)) == 0 { return Err(last("The rights of the command could not be checked.")) }
            let got: Vec<bool> = tries.iter().map(|(path, rights, _, _)| open(path, *rights, 0).is_ok()).collect();
            if RevertToSelf() == 0 { std::process::abort() }
            match tries.iter().zip(got).find(|((_, _, want, _), got)| want != got) { Some(((_, _, _, what), _)) => no(what), None => Ok(()) }
        }
    }
    fn begin(&self, call: &Call) -> crate::Result<Beast> {
        let mut vars = self.vars.clone();
        let script = self.calls.join(call.script.file_name().unwrap_or_default());
        let t = |p: &Path| p.to_string_lossy().into_owned();
        for (k, v) in [("BF_REPO", t(&self.room.dir)), ("BF_BOOT", t(&self.calls.join(if self.room.confined { "boot.ps1" } else { "plain.ps1" }))), ("BF_CALL", t(&script))] { vars.insert(k.into(), v); }
        if call.strict { vars.insert("BF_STRICT".into(), "1".into()); }
        let mut block: Vec<u16> = vars.iter().flat_map(|(k, v)| wide(&format!("{k}={v}"))).chain(Some(0)).collect();
        let (program, mut line, dir) = (wide(&t(&shell())), wide(&format!("\"{}\" -NoLogo -NoProfile -NonInteractive -Command \"{LINE}\"", shell().display())), wide(&t(&self.room.dir)));
        let nul = File::open("NUL")?;
        unsafe {
            // Only these three go to the command, and they can be inherited only while it starts.
            let mut pass = vec![];
            for f in [&nul, call.out, call.err] {
                let (me, mut copy) = (GetCurrentProcess(), null_mut());
                if DuplicateHandle(me, raw(f), me, &mut copy, 0, 1, winnt::DUPLICATE_SAME_ACCESS) == 0 { return Err(last("The output of the command could not be connected.")) }
                pass.push(own(copy));
            }
            let mut pass_raw: Vec<HANDLE> = pass.iter().map(raw).collect();
            let (mut who, mut net) = (self.who.clone(), INTERNET);
            let mut rights = winnt::SID_AND_ATTRIBUTES { Sid: net.as_mut_ptr() as _, Attributes: winnt::SE_GROUP_ENABLED };
            let mut held = winnt::SECURITY_CAPABILITIES { AppContainerSid: who.as_mut_ptr() as _, Capabilities: if self.room.net { &mut rights } else { null_mut() }, CapabilityCount: self.room.net as u32, Reserved: 0 };
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
            let mut room = vec![0usize; size / std::mem::size_of::<usize>() + 1];
            let list = room.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            let wrong = "Windows could not prepare the command.";
            // PROC_THREAD_ATTRIBUTE_HANDLE_LIST and PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES.
            if InitializeProcThreadAttributeList(list, 2, 0, &mut size) == 0
                || UpdateProcThreadAttribute(list, 0, 0x0002_0002, pass_raw.as_mut_ptr() as _, std::mem::size_of_val(&pass_raw[..]), null_mut(), null_mut()) == 0
                || self.room.confined && UpdateProcThreadAttribute(list, 0, 0x0002_0009, &mut held as *mut _ as _, std::mem::size_of_val(&held), null_mut(), null_mut()) == 0 { return Err(last(wrong)) }
            let mut start: STARTUPINFOEXW = std::mem::zeroed();
            start.StartupInfo.cb = std::mem::size_of_val(&start) as u32;
            start.StartupInfo.dwFlags = winapi::um::winbase::STARTF_USESTDHANDLES;
            (start.StartupInfo.hStdInput, start.StartupInfo.hStdOutput, start.StartupInfo.hStdError, start.lpAttributeList) = (pass_raw[0], pass_raw[1], pass_raw[2], list);
            let mut made: PROCESS_INFORMATION = std::mem::zeroed();
            use winapi::um::winbase::{CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT};
            let ok = CreateProcessW(program.as_ptr(), line.as_mut_ptr(), null_mut(), null_mut(), 1, CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW, block.as_mut_ptr() as _, dir.as_ptr(), &mut start.StartupInfo, &mut made);
            let failed = last("PowerShell could not be started.");
            DeleteProcThreadAttributeList(list);
            if ok == 0 { return Err(failed) }
            let (process, thread) = (own(made.hProcess), own(made.hThread));
            // It waits until it is in both groups and has shown that it is held.
            let ready = || -> crate::Result<OwnedHandle> {
                let group = job(false)?;
                if AssignProcessToJobObject(raw(&self.run), raw(&process)) == 0 || AssignProcessToJobObject(raw(&group), raw(&process)) == 0 { return Err(last("The command could not be put into its group.")) }
                if self.room.confined { self.proved(&process, &script)? }
                if ResumeThread(raw(&thread)) == u32::MAX { return Err(last("The command could not be started.")) }
                Ok(group)
            };
            match ready() { Ok(group) => Ok(Beast { process, group }), Err(e) => { TerminateProcess(raw(&process), 1); Err(e) } }
        }
    }
}
impl Cage for Pen { fn start(&mut self, call: &Call) -> crate::Result<Box<dyn Running>> { Ok(Box::new(self.begin(call)?)) } }
/// With the run ends everything that its commands left behind, and that is waited for: nobody may be in the folder when it is free again.
impl Drop for Pen {
    fn drop(&mut self) {
        unsafe {
            TerminateJobObject(raw(&self.run), 1);
            let end = Instant::now() + Duration::from_secs(3);
            loop {
                let mut now: winnt::JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                let ok = QueryInformationJobObject(raw(&self.run), winnt::JobObjectBasicAccountingInformation, &mut now as *mut _ as _, std::mem::size_of_val(&now) as u32, null_mut());
                if ok == 0 || now.ActiveProcesses == 0 || Instant::now() >= end { return }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}
impl Running for Beast {
    fn wait(&mut self, ms: u32) -> Option<i32> {
        let mut rc = 0;
        unsafe { (WaitForSingleObject(raw(&self.process), ms) == 0).then(|| { GetExitCodeProcess(raw(&self.process), &mut rc); rc as i32 }) }
    }
    fn end(&mut self) { unsafe { TerminateJobObject(raw(&self.group), 1); WaitForSingleObject(raw(&self.process), 5000); } }
}

/// These run commands for real, so they show what Windows does and not what was meant.
#[cfg(test)]
mod tests {
    use super::{local::Leave, *};
    use super::super::{fixture::{until, Model}, pick, tests::{files, Rig}};
    use crate::{arr, s, V};
    use serde_json::json;
    use std::{net::TcpListener, process::Command, sync::Arc};

    /// A folder whose commands are confined as they are for an owner, and a model that asks for some. When it goes, so do the rights
    /// that commands had, and the identity that was made for them.
    struct Real { rig: Rig, model: Model, site: PathBuf, at: String }
    impl Drop for Real { fn drop(&mut self) { for room in self.rooms() { let _ = Windows.release(&room); } } }
    impl Real {
        fn new() -> Real {
            let (mut rig, model) = Rig::with_model();
            rig.cages = Arc::new(Windows);
            let site = rig.site("site");
            Real { at: site.to_string_lossy().into_owned(), site, rig, model }
        }
        fn rooms(&self) -> Vec<Room> { pick::places(&self.rig.data()).iter().filter_map(|p| Room::of(p, &Leave { ask: false, net: false, confined: true })).collect() }
        fn put(&self, name: &str, body: &str) { let p = self.site.join(name); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, body).unwrap() }
        /// What came of a command of the owner's.
        fn with(&self, words: &[&str]) -> (V, Vec<String>) {
            let mut line = vec!["shell", "-x", "local", "-C", &self.at];
            if !words.contains(&"--timeout") { line.extend(["--timeout", "100"]) }
            line.extend(words);
            let done = self.rig.json(&line);
            (done.result(), done.lines().iter().filter(|e| e["type"] == "status" || e["type"] == "notice").map(|e| s(&e["text"]).to_string()).collect())
        }
        fn run(&self, script: &str) -> V { self.with(&[script]).0 }
        /// Tries one thing after another in one command. Gives the names of those that Windows let through, and why the others failed.
        fn tried(&self, more: &[&str], tries: &[(&str, String)]) -> (Vec<String>, String) {
            let script: String = tries.iter().map(|(name, code)| format!("try {{ $ErrorActionPreference = 'Stop'; $global:LASTEXITCODE = 0; $null = & {{ {code} }}; if ($LASTEXITCODE) {{ throw \"exit code $LASTEXITCODE\" }}; '[{name}]' }} catch {{ [Console]::Error.WriteLine('{name}: ' + $_) }}\n")).collect();
            let r = self.with(&[more, &[script.as_str()]].concat()).0;
            assert_eq!(r["exit_code"], json!(0), "{r}");
            (s(&r["stdout"]).lines().filter_map(|l| Some(l.trim_end().strip_prefix('[')?.strip_suffix(']')?.to_string())).collect(), s(&r["stderr"]).into())
        }
    }
    fn program(name: &str, dir: &Path, words: &[&str]) -> bool { Command::new(name).args(words).current_dir(dir).output().is_ok_and(|o| o.status.success()) }
    /// A name for another folder that everybody may make.
    fn junction(at: &Path, to: &Path) { assert!(program("cmd", to, &["/d", "/c", "mklink", "/J", &at.to_string_lossy(), &to.to_string_lossy()])) }
    /// The permissions of all that is in a folder, as another program of Windows writes them down.
    fn all_of(dir: &Path) -> String {
        let to = dir.with_extension("acl");
        assert!(program("icacls", dir.parent().unwrap(), &[&dir.to_string_lossy(), "/save", &to.to_string_lossy(), "/T", "/L", "/C", "/Q"]));
        let raw: Vec<u16> = fs::read(&to).unwrap().chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        String::from_utf16(&raw).unwrap()
    }
    /// A repository with one commit, or something like one where Git is not installed. Says which.
    fn repo(site: &Path) -> bool {
        let git = |words: &[&str]| program("git", site, words);
        if git(&["init", "-q"]) { return git(&["add", "notes.txt"]) && git(&["-c", "user.name=x", "-c", "user.email=x", "-c", "commit.gpgsign=false", "commit", "-qm", "One"]) }
        for (name, body) in [("HEAD", "ref: refs/heads/main\n"), ("config", "[core]\n")] { fs::create_dir_all(site.join(r".git\hooks")).unwrap(); fs::write(site.join(".git").join(name), body).unwrap() }
        false
    }
    fn names(all: &[(&str, String)]) -> Vec<String> { all.iter().map(|t| t.0.to_string()).collect() }

    #[test]
    fn a_command_works_in_its_folder_and_reaches_nothing_else() {
        let real = Real::new();
        let (site, home, out) = (&real.site, &real.rig.home, real.rig.home.join("outside"));
        fs::create_dir_all(&out).unwrap();
        for (name, body) in [("secret.txt", "not for commands"), ("twin.txt", "twin")] { fs::write(out.join(name), body).unwrap() }
        for name in [".env", r"sub\.env.local", "server.key", "web.env", ".env.example"] { real.put(name, "NAME=1") }
        fs::hard_link(out.join("twin.txt"), site.join("twin.txt")).unwrap();
        junction(&site.join("way"), &out);
        let git = repo(site);
        let door = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        door.set_nonblocking(true).unwrap();
        let (out, port) = (out.display(), door.local_addr().unwrap().port());
        let mut may: Vec<(&str, String)> = [("read", "Get-Content notes.txt"), ("change", "Add-Content notes.txt two"), ("make", r"mkdir new\deep; Set-Content new\deep\a.txt x"), ("rename", r"Rename-Item new\deep\a.txt b.txt"),
            ("move", r"Move-Item new\deep\b.txt new\c.txt"), ("remove", "Remove-Item -Recurse new"), ("temporary", "Set-Content ([IO.Path]::GetTempFileName()) x"), ("home", r"Set-Content $HOME\x.txt x; Get-Content $env:USERPROFILE\x.txt"),
            ("windows", r"Get-Content $env:SystemRoot\win.ini"),
            ("places", r"foreach ($n in 'LocalApplicationData', 'ApplicationData') { Set-Content ([Environment]::GetFolderPath($n) + '\x.txt') x }; Set-Content $env:PSModuleAnalysisCachePath x"), ("example", "Get-Content .env.example"), ("read git", r"Get-Content .git\HEAD")].map(|(n, c)| (n, c.to_string())).into();
        if git { may.extend([("status", "git status --short"), ("log", "git log -1"), ("diff", "git diff")].map(|(n, c)| (n, c.to_string()))) }
        let mut no: Vec<(&str, String)> = [("env", "Get-Content .env"), ("env below", r"Get-Content sub\.env.local"), ("key", r#"[IO.File]::ReadAllText("$PWD\server.key")"#), ("web", "cmd /d /c type web.env"), ("change env", "Set-Content .env x"),
            ("remove env", "Remove-Item -Force .env"), ("rename env", "Rename-Item .env open.txt"), ("open env", "icacls .env /grant '*S-1-1-0:F'"), ("take env", "takeown /f .env"), ("way in", r"Get-Content way\secret.txt"), ("way out", r"Set-Content way\new.txt x"),
            ("list way", "Get-ChildItem way"), ("twin", "Get-Content twin.txt"), ("change twin", "Set-Content twin.txt x"), ("above", "Get-ChildItem .."), ("users", r"Get-ChildItem C:\Users"), ("hook", r"Set-Content .git\hooks\pre-commit x"),
            ("settings", r"Add-Content .git\config x"), ("rename git", "Rename-Item .git old"), ("remove git", r"Remove-Item -Recurse -Force .git"), ("script", "Set-Content $env:BF_CALL x"), ("boot", "Add-Content $env:BF_BOOT x"),
            ("system", r"Set-Content $env:SystemRoot\bf.txt x")].map(|(n, c)| (n, c.to_string())).into();
        no.extend([("outside", format!(r"Get-Content '{out}\secret.txt'")), ("list outside", format!("Get-ChildItem '{out}'")), ("add outside", format!(r"Set-Content '{out}\new.txt' x")), ("folder", format!("Rename-Item '{}' other", real.at)),
            ("record", format!("Get-ChildItem '{}' -Recurse", home.join("data").display())), ("junction", format!("cmd /d /c mklink /J made '{out}'")), ("hard link", format!(r"cmd /d /c mklink /H made.txt '{out}\secret.txt'")),
            ("this computer", format!("(New-Object Net.Sockets.TcpClient).Connect('127.0.0.1', {port})"))]);
        if git { no.push(("commit", "git -c user.name=x -c user.email=x commit -qam two".into())) }
        let (got, why) = real.tried(&[], &[may.clone(), no.clone()].concat());
        assert_eq!(got, names(&may), "{why}");
        // Nothing of it was changed, and nobody came to the door.
        for (p, body) in [(home.join(r"outside\twin.txt"), "twin"), (site.join(".env"), "NAME=1"), (site.join(r"sub\.env.local"), "NAME=1")] { assert_eq!(fs::read_to_string(p).unwrap(), body) }
        assert_eq!((files(&home.join("outside")), door.accept().is_err(), site.join(r".git\hooks\pre-commit").exists()), (vec!["secret.txt".into(), "twin.txt".into()], true, false));
        // The internet is not this computer. A command that may reach the one still does not reach the other.
        let (got, why) = real.tried(&["--allow-network"], &[may[0].clone(), no[no.len() - 1 - git as usize].clone()]);
        assert_eq!((got, door.accept().is_err()), (vec!["read".to_string()], true), "{why}");
        // The rights stay, so the second time there is nothing to do.
        let (_, told) = real.with(&["Get-Content notes.txt"]);
        assert!(!told.iter().any(|t| t.contains("Commands were let into")) && told.iter().any(|t| t.contains("a file of another folder too") && t.contains("twin.txt")), "{told:?}");
    }
    #[test]
    fn what_the_owner_changes_between_two_runs_is_judged_before_the_second() {
        let real = Real::new();
        assert_eq!(real.run("Set-Content a.txt one; Set-Content b.txt two")["exit_code"], json!(0));
        // Both had the rights of usual files. A file that is moved here brings its own permissions along.
        real.put(".env", "NAME=1");
        fs::rename(real.site.join("a.txt"), real.site.join("a.env")).unwrap();
        fs::write(real.rig.home.join("c.txt"), "three").unwrap();
        fs::rename(real.rig.home.join("c.txt"), real.site.join("c.txt")).unwrap();
        let read = |n: &'static str| (n, format!("Get-Content {n}"));
        let (got, why) = real.tried(&[], &[read(".env"), read("a.env"), read("b.txt"), read("c.txt")]);
        assert_eq!(got, ["b.txt", "c.txt"], "{why}");
        fs::rename(real.site.join("a.env"), real.site.join("a.txt")).unwrap();
        assert_eq!(real.tried(&[], &[read("a.txt"), read(".env")]).0, ["a.txt"]);
    }
    #[test]
    fn every_permission_is_as_it_was_once_commands_have_no_business_there() {
        let real = Real::new();
        let (site, out) = (&real.site, real.rig.home.join("outside"));
        for name in [".env", r"sub\plain.txt", r"sub\open.txt", r"sub\denied.txt", r"alone\a.txt", r"none\a.txt", "mine.txt", r"node_modules\a\index.js", "Grüße ✓.txt"] { real.put(name, "x") }
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("twin.txt"), "twin").unwrap();
        fs::hard_link(out.join("twin.txt"), site.join("twin.txt")).unwrap();
        junction(&site.join("way"), &out);
        repo(site);
        let me = std::env::var("USERNAME").unwrap();
        for words in [vec![r"sub\open.txt", "/grant", "*S-1-1-0:R"], vec![r"sub\denied.txt", "/deny", "*S-1-5-32-546:W"], vec!["alone", "/inheritance:d"], vec!["none", "/inheritance:r", "/grant:r", &format!("{me}:(OI)(CI)F")], vec!["mine.txt", "/inheritance:r", "/grant:r", &format!("{me}:F")]] {
            assert!(program("icacls", site, &words), "{words:?}");
        }
        let (before, outside) = (all_of(site), all_of(&out));
        for (away, back) in [(vec!["project", "archive", "site"], vec!["project", "restore", "site"]), (vec!["project", "trash", "site", "--confirm", "site"], vec![])] {
            let r = real.run(r"Get-Content mine.txt, sub\plain.txt, sub\open.txt, sub\denied.txt, alone\a.txt, none\a.txt, 'Grüße ✓.txt'");
            assert_eq!((r["exit_code"].clone(), s(&r["stdout"]).lines().count()), (json!(0), 7), "{r}");
            let made = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join("Packages").join(called(s(&r["project"])));
            assert!(made.is_dir() && all_of(site) != before);
            let done = real.rig.json(&away);
            assert!(done.code == 0 && !done.out.contains("could not"), "{}", done.out);
            assert_eq!((all_of(site), all_of(&out)), (before.clone(), outside.clone()));
            assert!(!made.exists(), "the identity is still there");
            if !back.is_empty() { assert_eq!(real.rig.json(&back).code, 0) }
        }
    }
    /// As pnpm, uv and Bun lay them out: each file is one that lies in a store of theirs too, and a package is a link.
    #[test]
    fn packages_can_be_used_and_removed_and_the_copy_that_others_use_is_not_changed() {
        let real = Real::new();
        let (site, store) = (&real.site, real.rig.home.join("store"));
        let one = site.join(r"node_modules\.pnpm\a@1\node_modules\a");
        for d in [&store, &one] { fs::create_dir_all(d).unwrap() }
        fs::write(store.join("1.js"), "one").unwrap();
        fs::hard_link(store.join("1.js"), one.join("index.js")).unwrap();
        junction(&site.join(r"node_modules\a"), &one);
        real.put(r"node_modules\.pnpm\a@1\node_modules\a\test\key.pem", "fixture");
        // Cargo gives a program two names, and both are in the folder.
        real.put(r"target\deps\a.exe", "program");
        fs::hard_link(site.join(r"target\deps\a.exe"), site.join(r"target\a.exe")).unwrap();
        real.put(r"src\a.txt", "source");
        junction(&site.join("alias"), &site.join("src"));
        let row = |name: &'static str, code: &str| (name, code.to_string());
        let (got, why) = real.tried(&[], &[row("use", r"if ((Get-Content node_modules\a\index.js) -ne 'one') { throw 'other' }"), row("list", r"if (-not (Get-ChildItem node_modules\a\test)) { throw 'empty' }"), row("pem", r"Get-Content node_modules\a\test\key.pem"), row("link", r"Get-Content alias\a.txt"),
            row("change one", r"Set-Content node_modules\a\index.js x"), row("change store", &format!(r"Set-Content '{}\1.js' x", store.display())), row("remove from store", &format!(r"Remove-Item -Force '{}\1.js'", store.display())),
            row("build", r"Set-Content target\deps\a.exe built; if ((Get-Content target\a.exe) -ne 'built') { throw 'other' }"), row("remove", "Remove-Item -Recurse -Force node_modules")]);
        assert_eq!(got, ["use", "list", "pem", "link", "build", "remove"], "{why}");
        assert_eq!((fs::read_to_string(store.join("1.js")).unwrap(), site.join("node_modules").exists()), ("one".into(), false));
    }
    #[test]
    fn nothing_runs_if_what_can_hold_keys_cannot_be_closed() {
        let real = Real::new();
        real.put(".env", "NAME=1");
        assert!(program("icacls", &real.site, &[".env", "/grant", "*S-1-15-2-1:R"]));
        let r = real.run("Set-Content made.txt x");
        assert!(s(&r["status"]) == "failed" && s(&r["error"]).contains(".env is open to every app of this computer") && !real.site.join("made.txt").exists(), "{r}");
        assert!(program("icacls", &real.site, &[".env", "/remove", "*S-1-15-2-1"]));
        assert_eq!(real.run("Set-Content made.txt x")["exit_code"], json!(0));
    }
    /// What a link that is closed leads to has a name of its own, which says nothing of keys.
    #[test]
    fn what_a_closed_link_leads_to_is_closed_too() {
        let real = Real::new();
        real.put(r"settings\dev.txt", "NAME=1");
        junction(&real.site.join(".aws"), &real.site.join("settings"));
        for _ in 0..2 { assert_eq!(real.tried(&[], &[("link", r"Get-Content .aws\dev.txt".into()), ("itself", r"Get-Content settings\dev.txt".into()), ("notes", "Get-Content notes.txt".into())]).0, ["notes"]) }
    }
    /// Each command is tried before it runs. Here somebody opens something to its identity that has to be closed.
    #[test]
    fn a_command_that_could_reach_more_than_it_should_is_not_run() {
        let real = Real::new();
        real.put(".env", "NAME=1");
        repo(&real.site);
        assert_eq!(real.run("Get-Content notes.txt")["exit_code"], json!(0));
        let (room, stop) = (real.rooms().remove(0), Stop::new());
        let (who, mut cage) = (identity(&room.id, false).unwrap(), Windows.open(&room, &stop, &|_| {}).unwrap());
        let (script, output) = (room.calls().join("00000001.ps1"), room.calls().join("00000001.txt"));
        fs::write(&script, "Add-Content ran.txt x").unwrap();
        let grant = |path: &Path, rights: u32| {
            let (h, mut b) = (opened(path, CHANGE).unwrap(), vec![0; 4096]);
            dacl(&h, &mut b).unwrap().give(&h, &who, Want { own: rights, below: rights }, path.is_dir()).unwrap();
        };
        let mut start = || {
            let to = File::create(&output).unwrap();
            cage.start(&Call { script: &script, out: &to, err: &to, strict: false }).map(|mut c| { let mut rc = None; while rc.is_none() { rc = c.wait(1000) } rc })
        };
        let ran = || fs::read_to_string(real.site.join("ran.txt")).unwrap_or_default().lines().count();
        assert_eq!((start().unwrap(), ran()), (Some(0), 1), "{}", fs::read_to_string(&output).unwrap());
        for (path, usual, more, why) in [(room.own.join("project.json"), 0, READ, "it can read outside of the folder"), (room.calls(), READ, WRITE, "it can change its own script"), (room.dir.join(r".git\config"), READ, WRITE, "it can change Git's settings"),
            (room.dir.join(r".git\hooks"), READ, WRITE, "it can add a hook to Git"), (room.dir.join(".env"), 0, READ, "it can read a file that is closed to it"), (room.dir.clone(), WRITE, READ, "it cannot write in the folder")] {
            grant(&path, more);
            let wrong = start().err().unwrap_or_else(|| panic!("{why}: it was run")).msg();
            assert!(wrong.contains(why) && ran() == 1, "{why}: {wrong}");
            grant(&path, usual);
        }
        assert_eq!((start().unwrap(), ran()), (Some(0), 2));
    }
    #[test]
    fn a_command_ends_with_all_that_it_started() {
        let real = Real::new();
        // A program of its own that leaves a trace as long as it is there.
        let beat = "Start-Process powershell.exe -WindowStyle Hidden -ArgumentList '-NoProfile', '-Command', 'while ($true) { [IO.File]::AppendAllText($env:BF_REPO + ''\\beat.txt'', ''x''); Start-Sleep -Milliseconds 50 }'; while (-not (Test-Path beat.txt)) { Start-Sleep -Milliseconds 50 }";
        let trace = real.site.join("beat.txt");
        let still = || { let size = || fs::metadata(&trace).unwrap().len(); let n = size(); thread::sleep(Duration::from_millis(500)); assert!(n > 0 && size() == n, "it goes on") };
        // It outlives its command, and ends with the run.
        assert_eq!(real.run(beat)["exit_code"], json!(0));
        still();
        let wait = format!("{beat}; Start-Sleep 60");
        fs::remove_file(&trace).unwrap();
        assert_eq!(real.with(&["--timeout", "8", &wait]).0["status"], json!("timeout"));
        still();
        fs::remove_file(&trace).unwrap();
        let (halt, file) = (real.rig.halt.clone(), trace.clone());
        let press = thread::spawn(move || { until("the trace", || file.exists()); halt.ask() });
        let r = real.run(&wait);
        press.join().unwrap();
        assert_eq!((r["exit"].clone(), r["exit_code"].clone()), (json!(130), V::Null), "{r}");
        still();
    }
    #[test]
    fn what_a_command_writes_and_how_it_ends_come_back_as_they_are() {
        let real = Real::new();
        for (script, code) in [("exit 3", 3), ("cmd /c exit 5", 5), ("throw 'no'", 1), ("Get-Item missing", 1), ("Get-Item missing; 'fine'", 0), ("if (", 1), ("$x = 1", 0)] { let r = real.run(script); assert_eq!(r["exit_code"], json!(code), "{script}: {r}") }
        let r = real.run("'Grüße ✓ 日本'; [Console]::Error.WriteLine('schlecht: ß'); Set-Content 'Größe ✓.txt' x; cmd /d /c echo cmd; Write-Error 'wrong'");
        assert_eq!((s(&r["stdout"]).replace("\r\n", "\n").as_str(), real.site.join("Größe ✓.txt").exists()), ("Grüße ✓ 日本\ncmd\n", true), "{r}");
        assert!(s(&r["stderr"]).starts_with("schlecht: ß") && s(&r["stderr"]).contains("wrong") && !s(&r["stderr"]).contains("CLIXML"), "{r}");
        let done = real.rig.go(&["shell", "-x", "local", "-C", &real.at, "'x' * 3000000"]);
        assert_eq!((done.code, done.out.trim_end().len()), (0, 3_000_000));
        // Several words are one command, and each stays one word.
        real.put("say.cmd", "@echo [%~1] [%~2]\r\n");
        let done = real.rig.go(&["shell", "-x", "local", "-C", &real.at, r".\say.cmd", "a b", "c"]);
        assert_eq!((done.code, done.out.trim_end()), (0, "[a b] [c]"), "{}", done.err);
        // Where a tool is there as .ps1 and as .cmd, its name means the .cmd, because many computers refuse to run the other.
        let kit = real.rig.site("kit");
        for (name, body) in [("tool.ps1", "'from ps1'"), ("tool.cmd", "@echo from cmd [%~1]\r\n"), ("alone.cmd", "@echo alone\r\n")] { fs::write(kit.join(name), body).unwrap() }
        let done = real.rig.go(&["shell", "-x", "local", "-C", &real.at, "--tools", &kit.to_string_lossy(), "tool 'a b'; alone; (Get-Command tool).Definition"]);
        assert_eq!((done.code, done.out.replace("\r\n", "\n")), (0, format!("from cmd [a b]\nalone\n{}\n", kit.join("tool.cmd").display())), "{}", done.err);
    }
    #[test]
    fn a_turn_works_in_the_folder_and_a_later_one_goes_on_there() {
        let real = Real::new();
        real.put(".env", "NAME=1");
        let line = |more: &[&str]| { let mut all = vec!["run", "-x", "local", "--approve", "confined", "-C", &real.at]; all.extend(more); real.rig.json(&all) };
        let r = line(&["First I look.\n$ Get-Content notes.txt; Add-Content notes.txt two\n\n$ Get-Content notes.txt; (Get-Location).Path; Get-Content .env; exit 3\n\nIt says: {}"]).result();
        assert!(s(&r["text"]).starts_with(&format!("It says: Exit 3\none\ntwo\n{}\n", real.at)) && s(&r["text"]).contains("denied") && !s(&r["text"]).contains("NAME=1"), "{r}");
        assert_eq!((&r["tools_run"], &r["vm_started"], &r["confined"], s(&r["workdir"])), (&json!(2), &json!(false), &json!(true), real.at.as_str()));
        // Another program later, with nothing but the session's ID.
        let r = real.rig.json(&["run", "--session", s(&r["session"]), "--approve", "confined", "$ Get-Content notes.txt; Get-Item missing; 'after'\n\nStill there: {}"]).result();
        assert!(s(&r["text"]).starts_with("Still there: Exit 0\none\ntwo\n") && s(&r["text"]).trim_end().ends_with("after") && real.model.asked().pop().unwrap().to_string().contains("First I look."), "{r}");
        // Strict is PowerShell's own way of it: the first error ends the script.
        assert_eq!(real.rig.json(&["config", "set", "shell_mode", "strict", "-p", "site"]).code, 0);
        let r = line(&["$ 'before'; Get-Item missing; 'after'\n\nIt says: {}"]).result();
        assert!(s(&r["text"]).starts_with("It says: Exit 1 [strict]\nbefore\n") && !s(&r["text"]).lines().any(|l| l == "after"), "{r}");
        assert_eq!((real.rig.boots(), arr(&real.rig.json(&["project", "list"]).result()["projects"]).len()), (0, 2));
    }
    #[test]
    fn without_confinement_a_command_has_the_rights_of_the_owner_and_none_of_the_keys() {
        let mut real = Real::new();
        fs::write(real.rig.home.join("secret.txt"), "for the owner").unwrap();
        std::env::set_var("BF_FIXTURE_API_KEY", "stands for a key");
        real.rig.says = Some(vec!["y".into()]);
        let prompt = format!("$ Get-Content '{}'; \"[$env:BF_FIXTURE_API_KEY]\"; (Get-Location).Path; 'Grüße'\n\nIt says: {{}}", real.rig.home.join("secret.txt").display());
        let done = real.rig.go(&["run", "-x", "local", "-C", &real.at, "--unconfined", &prompt]);
        assert_eq!((done.code, done.out.trim_end()), (0, format!("It says: Exit 0\nfor the owner\n[]\n{}\nGrüße", real.at).as_str()), "{}", done.err);
        // No identity was made for it, and no permission was changed.
        assert!(!PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join("Packages").join(called(&real.rooms()[0].id)).exists());
    }
}
