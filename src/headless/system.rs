//! What this computer has, and what a project takes of it.
use crate::guest;
use std::{fs, path::{Path, PathBuf}};

/// What a file takes on the disk. A VM's disk is mostly holes, so its length says little.
#[cfg(windows)]
fn taken(p: &Path, m: &fs::Metadata) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::{errhandlingapi::{GetLastError, SetLastError}, fileapi::{GetCompressedFileSizeW, INVALID_FILE_SIZE}};
    let name: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut high = 0;
    let low = unsafe { SetLastError(0); GetCompressedFileSizeW(name.as_ptr(), &mut high) };
    if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != 0 { return m.len() }
    (high as u64) << 32 | low as u64
}
#[cfg(not(windows))]
fn taken(_: &Path, m: &fs::Metadata) -> u64 { use std::os::unix::fs::MetadataExt; m.blocks() * 512 }

/// What everything in a folder takes on the disk. Links are not followed out of it.
pub fn weight(folder: &Path) -> u64 {
    let (mut total, mut left) = (0, vec![folder.to_path_buf()]);
    while let Some(dir) = left.pop() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            let Ok(m) = fs::symlink_metadata(&p) else { continue };
            if guest::reparse(&p) { continue }
            if m.is_dir() { left.push(p) } else { total += taken(&p, &m) }
        }
    }
    total
}
/// Folders with more in them than one project, as Windows itself names them. The variables that say it too come from whoever started
/// this program, and may be missing.
#[derive(Default, Debug)]
pub struct Known { pub windows: Vec<PathBuf>, pub shared: Vec<PathBuf>, pub account: Vec<PathBuf> }
#[cfg(windows)]
pub fn known() -> &'static Known {
    use std::{os::windows::ffi::OsStringExt, ptr::null_mut, sync::OnceLock};
    use winapi::{shared::guiddef::GUID, um::{combaseapi::CoTaskMemFree, knownfolders::*, shlobj::SHGetKnownFolderPath}};
    static ALL: OnceLock<Known> = OnceLock::new();
    ALL.get_or_init(|| {
        let ask = |all: &[&GUID]| -> Vec<PathBuf> { all.iter().filter_map(|id| unsafe {
            let mut p = null_mut();
            let there = SHGetKnownFolderPath(*id, 0, null_mut(), &mut p) >= 0 && !p.is_null();
            let dir = there.then(|| { let n = (0..).take_while(|i| *p.add(*i) != 0).count(); crate::resolve(&PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, n)))) });
            CoTaskMemFree(p as _);
            dir
        }).collect() };
        // Windows knows the profile by the account. The two in it, it finds by way of USERPROFILE, which may lead elsewhere.
        let mut account = ask(&[&FOLDERID_Profile]);
        let below: Vec<PathBuf> = account.iter().flat_map(|p| ["Roaming", "Local"].map(|n| crate::resolve(&p.join("AppData").join(n)))).chain(ask(&[&FOLDERID_RoamingAppData, &FOLDERID_LocalAppData])).collect();
        for p in below { if !account.contains(&p) { account.push(p) } }
        Known { windows: ask(&[&FOLDERID_Windows, &FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX64, &FOLDERID_ProgramFilesX86]), shared: ask(&[&FOLDERID_ProgramData]), account }
    })
}
#[cfg(not(windows))]
pub fn known() -> &'static Known { static NONE: Known = Known { windows: Vec::new(), shared: Vec::new(), account: Vec::new() }; &NONE }
/// Whoever starts this program may give it next to no variables. A VM cannot do without two of them: programs find the network by way
/// of SystemRoot, and the ssh-keygen of Windows ends without a word if there is no ProgramData. By way of the profile the models' own
/// programs and their sign-ins are found, and without a folder for temporary files Windows names the profile itself, or its own.
/// These are the ones that are missing, with what Windows says of them.
#[cfg(any(windows, test))]
fn lacking(get: &dyn Fn(&str) -> Option<std::ffi::OsString>, known: &dyn Fn() -> &'static Known) -> Vec<(&'static str, PathBuf)> {
    let set = |name: &str| get(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut all = vec![];
    let mut settle = |name: &'static str, other: &dyn Fn() -> Option<PathBuf>| set(name).or_else(|| { let p = other()?; all.push((name, p.clone())); Some(p) });
    settle("SystemRoot", &|| known().windows.first().cloned());
    settle("ProgramData", &|| known().shared.first().cloned());
    let home = settle("USERPROFILE", &|| known().account.first().cloned());
    let below = |name: &str| home.as_ref().map(|h| h.join("AppData").join(name));
    settle("APPDATA", &|| below("Roaming"));
    let local = settle("LOCALAPPDATA", &|| below("Local"));
    if set("TMP").is_none() { settle("TEMP", &|| local.as_ref().map(|l| l.join("Temp"))); }
    all
}
/// Called before there is a thread, and before known() is first asked: Windows finds ProgramData only by way of SystemDrive.
#[cfg(windows)]
pub fn complete_variables() {
    if std::env::var_os("SystemDrive").is_none_or(|v| v.is_empty()) {
        let mut name = [0u16; 300];
        let n = unsafe { winapi::um::sysinfoapi::GetSystemWindowsDirectoryW(name.as_mut_ptr(), name.len() as u32) } as usize;
        if (2..name.len()).contains(&n) && name[1] == b':' as u16 { std::env::set_var("SystemDrive", String::from_utf16_lossy(&name[..2])) }
    }
    for (name, folder) in lacking(&|name| std::env::var_os(name), &known) { if folder.is_dir() { std::env::set_var(name, folder) } }
}
/// What this computer has for a VM. A part that cannot be told is None.
#[derive(Default)]
pub struct Computer {
    /// Bytes of memory: all of it, and what is free now.
    pub memory: Option<(u64, u64)>,
    /// Bytes this account may still write where the data folder is.
    pub room: Option<u64>,
    /// Whether Windows lets a program run a VM on its own hypervisor.
    pub hypervisor: Option<Result<(), String>>,
}
#[cfg(windows)]
pub fn computer(folder: &Path) -> Computer {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::{fileapi::GetDiskFreeSpaceExW, libloaderapi::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32}, sysinfoapi::{GlobalMemoryStatusEx, MEMORYSTATUSEX}, winnt::ULARGE_INTEGER};
    // The folder may not be there yet. What holds it is on the same drive.
    let there = folder.ancestors().find(|p| p.is_dir()).unwrap_or(folder);
    let name: Vec<u16> = there.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        let memory = (GlobalMemoryStatusEx(&mut m) != 0).then(|| (m.ullTotalPhys, m.ullAvailPhys));
        let mut free: ULARGE_INTEGER = std::mem::zeroed();
        let room = (GetDiskFreeSpaceExW(name.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) != 0).then(|| *free.QuadPart());
        // The library is there only when the Windows feature is on, and it says whether the hypervisor runs.
        let off = "Windows Hypervisor Platform is not turned on.".to_string();
        let library: Vec<u16> = "WinHvPlatform.dll\0".encode_utf16().collect();
        let module = LoadLibraryExW(library.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        let ask = if module.is_null() { std::ptr::null_mut() } else { GetProcAddress(module, c"WHvGetCapability".as_ptr() as _) };
        let hypervisor = if ask.is_null() { Err(off) } else {
            type Ask = unsafe extern "system" fn(u32, *mut i32, u32, *mut u32) -> i32;
            let ask: Ask = std::mem::transmute(ask);
            let (mut present, mut written) = (0i32, 0u32);
            if ask(0, &mut present, 4, &mut written) < 0 || present == 0 { Err("The Windows hypervisor is not running.".to_string()) } else { Ok(()) }
        };
        Computer { memory, room, hypervisor: Some(hypervisor) }
    }
}
#[cfg(not(windows))]
pub fn computer(_: &Path) -> Computer { Computer::default() }
/// A size for a person.
pub fn size(n: u64) -> String {
    let (mut x, mut unit) = (n as f64, "bytes");
    for next in ["KB", "MB", "GB", "TB"] { if x < 1000.0 { break } x /= 1024.0; unit = next }
    if unit == "bytes" { format!("{n} bytes") } else if x < 10.0 { format!("{x:.1} {unit}") } else { format!("{x:.0} {unit}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn windows_names_its_own_folders_and_those_of_this_account() {
        let k = known();
        let there = |all: &[PathBuf], var: &str| all.contains(&crate::resolve(Path::new(&std::env::var_os(var).unwrap())));
        assert!(there(&k.windows, "SystemRoot") && there(&k.windows, "ProgramFiles") && there(&k.shared, "ProgramData") && there(&k.account, "USERPROFILE") && there(&k.account, "LOCALAPPDATA"), "{k:?}");
        assert!(["Roaming", "Local"].iter().all(|n| k.account.contains(&k.account[0].join("AppData").join(n))), "{k:?}");
    }
    #[test]
    fn missing_variables_are_the_ones_that_windows_tells() {
        let known: &'static Known = Box::leak(Box::new(Known { windows: vec!["W".into()], shared: vec!["S".into()], account: vec!["P".into()] }));
        let with = |all: &[(&str, &str)]| lacking(&|name| all.iter().find(|v| v.0 == name).map(|v| v.1.into()), &|| known);
        let app = |home: &str, name: &str| Path::new(home).join("AppData").join(name);
        assert_eq!(with(&[]), [("SystemRoot", "W".into()), ("ProgramData", "S".into()), ("USERPROFILE", "P".into()), ("APPDATA", app("P", "Roaming")), ("LOCALAPPDATA", app("P", "Local")), ("TEMP", app("P", "Local").join("Temp"))]);
        // What is there counts, and what goes by it follows it.
        assert_eq!(with(&[("SystemRoot", "w"), ("ProgramData", ""), ("USERPROFILE", "other"), ("TMP", "t")]), [("ProgramData", "S".into()), ("APPDATA", app("other", "Roaming")), ("LOCALAPPDATA", app("other", "Local"))]);
        // Nothing is asked of Windows if nothing is missing.
        let all = ["SystemRoot", "ProgramData", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP"];
        assert!(lacking(&|name| all.contains(&name).then(|| "x".into()), &|| panic!("asked")).is_empty());
    }
    #[test]
    fn a_disk_with_holes_counts_for_what_it_takes() {
        let dir = std::env::temp_dir().join(format!("bf-cli-size-{}", crate::token_hex(9)));
        fs::create_dir_all(dir.join("sub")).unwrap();
        guest::sparse(&dir.join("sub").join("disk.raw"), 64 << 20).unwrap();
        fs::write(dir.join("a.txt"), vec![b'x'; 200_000]).unwrap();
        let n = weight(&dir);
        fs::remove_dir_all(&dir).unwrap();
        assert!((190_000..4 << 20).contains(&n), "{n}");
        assert_eq!(weight(&dir), 0);
        for (n, want) in [(0, "0 bytes"), (999, "999 bytes"), (1000, "1.0 KB"), (1536, "1.5 KB"), (10 << 20, "10 MB"), (3 << 30, "3.0 GB"), (1 << 50, "1024 TB")] { assert_eq!(size(n), want) }
    }
}
