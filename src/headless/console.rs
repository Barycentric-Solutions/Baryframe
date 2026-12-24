//! The console on Windows: Ctrl-C, colors, a key typed without being shown, and the job object that ends whatever this program
//! started when it ends itself.
use super::{complete::Eyes, out, Halt};
#[cfg(windows)]
use super::complete::{rows, tab, Tab};
use serde_json::json;
use std::{io::{self, Write}, sync::{atomic::{AtomicBool, Ordering}, mpsc, OnceLock}, thread, time::Duration};
#[cfg(windows)]
use std::time::Instant;

/// What the Ctrl-C handler needs, which runs on a thread of its own.
static AT_WORK: OnceLock<(Halt, bool, String)> = OnceLock::new();

/// Sets up the console. Returns whether it shows colors.
pub fn prepare(halt: &Halt, json: bool, run: &str) -> bool {
    let _ = AT_WORK.set((halt.clone(), json, run.into()));
    sys::prepare()
}
/// Puts the console back as it was. The shell this was started from goes on using it.
pub fn restore() { sys::restore() }
/// How many letters a line of the console has. 0: there is none.
pub fn wide() -> usize { sys::wide() }
/// What a line at the console is for.
#[derive(Clone, PartialEq, Debug)]
pub enum How {
    /// What a chat hears next, which may have been typed while something else went on. With eyes, Tab completes it.
    Talk(Option<Eyes>),
    /// The answer to a question. What was typed before it was asked does not count.
    Answer,
    /// The same, and the console does not show it.
    Hidden }
/// A line typed at the console, or all of them where several were pasted at once. Empty after Ctrl-C.
pub fn line(prompt: &str, how: How) -> io::Result<String> { sys::line(prompt, how) }

/// Presses of Ctrl-C closer together than this are one. A key that is held down repeats after half a second, and then all the time.
const APART: Duration = Duration::from_millis(600);
/// Whether one more Ctrl-C ends the program by force: `times` it was pressed since work began, and `since` the last time before.
#[cfg_attr(not(windows), allow(dead_code))]
fn by_force(halt: &Halt, times: u32, since: Option<Duration>) -> bool { times > 1 && !halt.calm() && since.is_none_or(|d| d >= APART) }

/// Whether another program does the work of this one's command. A Ctrl-C by force ends only this one then.
static ELSEWHERE: AtomicBool = AtomicBool::new(false);
pub fn elsewhere() { ELSEWHERE.store(true, Ordering::SeqCst) }

/// Ctrl-C came again before the work had ended. The program ends now, and the job object ends the VM and the native client
/// with it. The next start checks the disk.
#[cfg_attr(not(windows), allow(dead_code))]
fn forced() -> ! {
    if let Some((_, json, run)) = AT_WORK.get() {
        let (error, hint) = if ELSEWHERE.load(Ordering::SeqCst) { ("Ended at once. The program that keeps the project open is still stopping the work.", "What was completed before is kept. baryframe-cli status shows when it is done.") }
            else { ("Ended at once. The work was cut off, and a running VM did not shut down cleanly.", "What was completed before is kept. The project's disk is checked at the next start.") };
        let line = if *json { out::line(&json!({"type": "result", "ok": false, "status": "stopped", "exit": super::exit_code("stopped"), "run": run, "forced": true, "error": error, "hint": hint})) + "\n" } else { String::new() };
        // The main thread may be stuck in a write that nobody reads. This one is not waited for longer than a moment.
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            if line.is_empty() { let _ = writeln!(io::stderr(), "\n{error}\n{hint}"); } else { let _ = io::stdout().write_all(line.as_bytes()).and_then(|_| io::stdout().flush()); }
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(Duration::from_millis(500));
    }
    restore();
    std::process::exit(super::exit_code("stopped"))
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::{ptr::null_mut, sync::Mutex};
    use winapi::{shared::minwindef::{BOOL, DWORD, FALSE, TRUE},
        um::{consoleapi::{GetConsoleMode, ReadConsoleW, SetConsoleCtrlHandler, SetConsoleMode}, handleapi::INVALID_HANDLE_VALUE, jobapi2::{AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject}, processenv::GetStdHandle,
            processthreadsapi::GetCurrentProcess, winbase::{STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
            wincon::{FlushConsoleInputBuffer, GetConsoleScreenBufferInfo, PeekConsoleInputW, CONSOLE_READCONSOLE_CONTROL, CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WRAP_AT_EOL_OUTPUT, INPUT_RECORD, KEY_EVENT},
            winnt::{HANDLE, JobObjectExtendedLimitInformation, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE}}};

    /// The console modes this program changed, as they were.
    static WERE: Mutex<Vec<(DWORD, DWORD)>> = Mutex::new(vec![]);

    unsafe extern "system" fn handler(kind: DWORD) -> BOOL {
        let Some((halt, ..)) = AT_WORK.get() else { return FALSE };
        let times = halt.ask();
        if matches!(kind, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
            static LAST: Mutex<Option<Instant>> = Mutex::new(None);
            let since = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(Instant::now()).map(|t| t.elapsed());
            if by_force(halt, times, since) { forced() }
        }
        // The console is closing or Windows is shutting down. Windows ends this program when this returns, or a few seconds
        // from now. Until then the work can still end by itself, which ends the program from the main thread. A chat ends as well.
        else { halt.ask(); thread::sleep(Duration::from_secs(30)) }
        TRUE
    }
    fn mode(which: DWORD) -> Option<DWORD> {
        let mut mode = 0;
        let h = unsafe { GetStdHandle(which) };
        (!h.is_null() && h != INVALID_HANDLE_VALUE && unsafe { GetConsoleMode(h, &mut mode) } != 0).then_some(mode)
    }
    fn change(which: DWORD, to: DWORD) -> bool {
        let Some(was) = mode(which) else { return false };
        if unsafe { SetConsoleMode(GetStdHandle(which), to) } == 0 { return false }
        let mut were = WERE.lock().unwrap_or_else(|e| e.into_inner());
        if !were.iter().any(|w| w.0 == which) { were.push((which, was)) }
        true
    }
    pub fn prepare() -> bool {
        unsafe {
            // A program started with Ctrl-C ignored, as some launchers do, would never hear it.
            SetConsoleCtrlHandler(None, FALSE);
            SetConsoleCtrlHandler(Some(handler), TRUE);
        }
        let vt = ENABLE_PROCESSED_OUTPUT | ENABLE_WRAP_AT_EOL_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        let consoles: Vec<DWORD> = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].into_iter().filter(|h| mode(*h).is_some()).collect();
        let able: Vec<bool> = consoles.iter().map(|h| change(*h, mode(*h).unwrap_or(0) | vt)).collect();
        !consoles.is_empty() && able.iter().all(|a| *a)
    }
    pub fn restore() {
        for (which, was) in WERE.lock().unwrap_or_else(|e| e.into_inner()).drain(..) { unsafe { SetConsoleMode(GetStdHandle(which), was); } }
    }
    /// No more than this is taken as one text, in UTF-16 units.
    const LONGEST: usize = 1 << 20;
    /// Whether more was typed than the line that was read. Nobody types that fast, so it was pasted.
    unsafe fn pasted(input: HANDLE) -> bool {
        for _ in 0..6 {
            let mut all: Vec<INPUT_RECORD> = vec![std::mem::zeroed(); 256];
            let mut n = 0;
            if PeekConsoleInputW(input, all.as_mut_ptr(), all.len() as DWORD, &mut n) == 0 { return false }
            if all[..n as usize].iter().any(|r| r.EventType == KEY_EVENT && { let k = r.Event.KeyEvent(); k.bKeyDown != 0 && *k.uChar.UnicodeChar() != 0 }) { return true }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }
    const TAB: u16 = 9;
    /// Room for a line, in the same units. A longer one comes in pieces.
    const ROOM: usize = 32_768;
    pub fn wide() -> usize {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        let found = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].iter().any(|h| unsafe { GetConsoleScreenBufferInfo(GetStdHandle(*h), &mut info) } != 0);
        if found { (info.srWindow.Right - info.srWindow.Left + 1).max(0) as usize } else { 0 }
    }
    pub fn line(prompt: &str, how: How) -> io::Result<String> {
        let Some(was) = mode(STD_INPUT_HANDLE) else { return Err(io::Error::other("There is no console to type in.")) };
        let (input, hidden) = (unsafe { GetStdHandle(STD_INPUT_HANDLE) }, how == How::Hidden);
        let eyes = if let How::Talk(eyes) = how { eyes } else { unsafe { FlushConsoleInputBuffer(input); } None };
        eprint!("{prompt}");
        let to = was | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_ECHO_INPUT;
        if unsafe { SetConsoleMode(input, if hidden { to & !ENABLE_ECHO_INPUT } else { to }) } == 0 { return Err(io::Error::last_os_error()) }
        // What is read, and the beginning of a line that the next read goes on with. It is on the screen already.
        let (mut text, mut begun, mut failed) = (Vec::<u16>::new(), Vec::<u16>::new(), None);
        while text.len() < LONGEST && (!begun.is_empty() || text.last() != Some(&(b'\n' as u16)) || unsafe { pasted(input) }) {
            let (had, mut n) = (begun.len(), 0);
            let mut piece = std::mem::take(&mut begun);
            piece.resize(had + ROOM, 0);
            let mut control = CONSOLE_READCONSOLE_CONTROL { nLength: std::mem::size_of::<CONSOLE_READCONSOLE_CONTROL>() as u32, nInitialChars: had as u32, dwCtrlWakeupMask: if eyes.is_some() { 1 << TAB } else { 0 }, dwControlKeyState: 0 };
            if unsafe { ReadConsoleW(input, piece.as_mut_ptr() as _, piece.len() as u32, &mut n, &mut control) } == 0 { failed = Some(io::Error::last_os_error()); break }
            // Ctrl-C ends the read with nothing. The handler, on its own thread, may count it a moment later.
            if n == 0 { text.clear(); thread::sleep(Duration::from_millis(100)); break }
            piece.truncate(n as usize);
            let (Some(eyes), Some(at)) = (&eyes, piece.iter().position(|c| *c == TAB)) else { text.append(&mut piece); continue };
            // A tab that was pasted is one of the text. The console could not show rightly what stands before it if that went on being changed.
            if unsafe { pasted(input) } { eprint!("\t"); text.extend_from_slice(&piece[..=at]); continue }
            // The console gives what stands before the cursor. An older one leaves the rest of the line on the screen.
            if mode(STD_ERROR_HANDLE).is_some_and(|m| m & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0) { eprint!("\x1b[J"); }
            let mut said = String::from_utf16_lossy(&piece[..at]);
            match if text.is_empty() { tab(eyes, &said) } else { Tab::Nothing } {
                Tab::Nothing => {}
                Tab::More(more) => { eprint!("{more}"); said += &more }
                Tab::Instead(line) => { eprint!("\n{prompt}{line}"); said = line }
                Tab::Several(all) => eprint!("\n{}{prompt}{said}", rows(&all, wide().max(20))),
            }
            begun = said.encode_utf16().collect();
        }
        unsafe { SetConsoleMode(input, was); }
        if hidden || text.is_empty() { eprintln!(); }
        match failed { Some(e) => Err(e), None => Ok(String::from_utf16_lossy(&text).replace("\r\n", "\n").trim_end_matches(['\r', '\n']).to_string()) }
    }
    /// Puts this program into a job that ends with it, and with it everything it starts from now on: the VM, ssh, a native client.
    /// Without this a program that was ended from outside would leave a VM running that nothing can stop.
    pub fn bind_children() -> io::Result<()> {
        unsafe {
            let job = CreateJobObjectW(null_mut(), null_mut());
            if job.is_null() { return Err(io::Error::last_os_error()) }
            let mut limit: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // The handle is never closed by hand. Windows closes it with the program, and that ends the job.
            if SetInformationJobObject(job, JobObjectExtendedLimitInformation, &mut limit as *mut _ as _, std::mem::size_of_val(&limit) as u32) == 0
                || AssignProcessToJobObject(job, GetCurrentProcess()) == 0 { return Err(io::Error::last_os_error()) }
        }
        Ok(())
    }
}
#[cfg(not(windows))]
mod sys {
    use super::*;
    pub fn prepare() -> bool { true }
    pub fn restore() {}
    pub fn wide() -> usize { 0 }
    pub fn line(_: &str, _: How) -> io::Result<String> { Err(io::Error::other("There is no console to type in.")) }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// By force, a VM ends without having written all it had. So it takes a second press that is meant as one.
    #[test]
    fn a_second_ctrl_c_is_one_that_was_meant() {
        let (halt, ms) = (Halt::default(), |n| Some(Duration::from_millis(n)));
        assert!(!by_force(&halt, 1, None) && !by_force(&halt, 1, ms(5000)));
        // A key that is held down, and a hasty press.
        assert!(!by_force(&halt, 2, ms(500)) && !by_force(&halt, 9, ms(33)));
        assert!(by_force(&halt, 2, ms(600)) && by_force(&halt, 9, ms(60_000)));
        // A chat that waits for what is typed has nothing at work.
        halt.rest(true);
        assert!(!by_force(&halt, 2, ms(1000)));
        halt.rest(false);
        assert!(by_force(&halt, 2, ms(1000)));
    }
}
/// Everything this program starts from now on ends with it, however it ends. Once is enough. A second time would put this program one
/// group deeper, and a group that commands on this computer were put into before could not take in another one.
pub fn bind_children() -> io::Result<()> {
    #[cfg(windows)]
    {
        static DONE: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
        let mut done = DONE.lock().unwrap();
        if !*done { sys::bind_children()?; *done = true }
    }
    Ok(())
}
