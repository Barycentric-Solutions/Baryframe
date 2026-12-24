//! The connection between a command and the program that keeps its project open: on Windows a named pipe that only the account of its
//! owner can open, and elsewhere, for the tests, a socket. What goes through it are frames: a letter, a length, and that many bytes.
use std::{io, sync::{Arc, Mutex}};

/// No frame is longer. A command line of Windows has up to 32,767 characters, and what a command writes goes in pieces.
const LONGEST: usize = 4 << 20;

/// One end of a connection. Any thread may send, and one of them hears what comes.
#[derive(Clone)]
pub struct Line(Arc<(sys::End, Mutex<()>)>);
impl Line {
    fn of(end: sys::End) -> Line { Line(Arc::new((end, Mutex::new(())))) }
    /// One frame, which stays whole whoever else is sending.
    pub fn send(&self, kind: u8, body: &[u8]) -> io::Result<()> {
        let mut all = Vec::with_capacity(5 + body.len());
        all.push(kind);
        all.extend((body.len() as u32).to_le_bytes());
        all.extend(body);
        let _turn = self.0.1.lock().unwrap_or_else(|e| e.into_inner());
        let mut left = &all[..];
        while !left.is_empty() { match self.0.0.write(left)? { 0 => return Err(io::ErrorKind::WriteZero.into()), n => left = &left[n..] } }
        Ok(())
    }
    /// The next frame. None: the other end is gone.
    pub fn next(&self) -> io::Result<Option<(u8, Vec<u8>)>> {
        let mut head = [0; 5];
        if !self.fill(&mut head)? { return Ok(None) }
        let n = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if n > LONGEST { return Err(io::Error::other("What came is no frame.")) }
        let mut body = vec![0; n];
        Ok(self.fill(&mut body)?.then_some((head[0], body)))
    }
    fn fill(&self, mut to: &mut [u8]) -> io::Result<bool> {
        while !to.is_empty() { match self.0.0.read(to)? { 0 => return Ok(false), n => to = &mut std::mem::take(&mut to)[n..] } }
        Ok(true)
    }
    /// Ends the connection here, also for a thread that waits for what comes. The other end hears of it when nobody has this one any more.
    pub fn close(&self) { self.0.0.close() }
}

/// Where commands come in, until it is closed or dropped.
pub struct Door { pub name: String, sys: sys::Door }
impl Door {
    pub fn new() -> io::Result<Door> { let (name, sys) = sys::Door::new(&crate::token_hex(12))?; Ok(Door { name, sys }) }
    /// Waits for the next one who comes in.
    pub fn next(&self) -> io::Result<Line> { self.sys.next(&self.name).map(Line::of) }
    pub fn close(&self) { self.sys.close() }
}
impl Drop for Door { fn drop(&mut self) { self.close() } }
/// Comes to a door, which has to be that of the process `pid`.
pub fn knock(name: &str, pid: u32) -> io::Result<Line> { sys::knock(name, pid).map(Line::of) }

#[cfg(windows)]
mod sys {
    use crate::windows::wide;
    use std::{io, mem::{size_of, zeroed}, os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, ptr::null_mut, sync::Mutex, thread, time::{Duration, Instant}};
    use winapi::{shared::{minwindef::{BOOL, DWORD}, sddl::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
            winerror::{ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED}},
        um::{fileapi::{CreateFileW, ReadFile, WriteFile, OPEN_EXISTING}, handleapi::INVALID_HANDLE_VALUE, ioapiset::{CancelIoEx, GetOverlappedResult}, minwinbase::{OVERLAPPED, SECURITY_ATTRIBUTES}, namedpipeapi::{ConnectNamedPipe, CreateNamedPipeW},
            processthreadsapi::{GetCurrentProcess, OpenProcessToken}, securitybaseapi::GetTokenInformation, synchapi::{CreateEventW, SetEvent, WaitForMultipleObjects},
            winbase::{GetNamedPipeServerProcessId, LocalFree, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, INFINITE, PIPE_ACCESS_DUPLEX, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WAIT_OBJECT_0},
            winnt::{TokenUser, GENERIC_READ, GENERIC_WRITE, HANDLE, TOKEN_QUERY, TOKEN_USER}}};

    fn own(h: HANDLE) -> OwnedHandle { unsafe { OwnedHandle::from_raw_handle(h as _) } }
    fn raw(h: &OwnedHandle) -> HANDLE { h.as_raw_handle() as _ }
    fn event() -> io::Result<OwnedHandle> { let h = unsafe { CreateEventW(null_mut(), 1, 0, null_mut()) }; if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(own(h)) } }
    fn is(e: &io::Error, all: &[DWORD]) -> bool { e.raw_os_error().is_some_and(|n| all.contains(&(n as DWORD))) }
    /// Begins something on a pipe and waits until it is done, or until `shut` ends it. Each has an event of its own: one who waits for
    /// what comes would otherwise be in the way of one who writes.
    fn whole(pipe: &OwnedHandle, shut: &OwnedHandle, begin: impl FnOnce(*mut OVERLAPPED) -> BOOL) -> io::Result<usize> {
        let done = event()?;
        unsafe {
            let (mut o, mut n): (OVERLAPPED, DWORD) = (zeroed(), 0);
            o.hEvent = raw(&done);
            if begin(&mut o) == 0 { let e = io::Error::last_os_error(); if !is(&e, &[ERROR_IO_PENDING]) { return Err(e) } }
            // Windows writes into these two until it is done, so this does not return before that.
            if WaitForMultipleObjects(2, [raw(&done), raw(shut)].as_ptr(), 0, INFINITE) != WAIT_OBJECT_0 { CancelIoEx(raw(pipe), &mut o); }
            if GetOverlappedResult(raw(pipe), &mut o, &mut n, 1) == 0 { return Err(io::Error::last_os_error()) }
            Ok(n as usize)
        }
    }
    pub struct End { pipe: OwnedHandle, shut: OwnedHandle }
    impl End {
        pub fn read(&self, to: &mut [u8]) -> io::Result<usize> {
            match whole(&self.pipe, &self.shut, |o| unsafe { ReadFile(raw(&self.pipe), to.as_mut_ptr() as _, to.len() as DWORD, null_mut(), o) }) {
                Err(e) if is(&e, &[ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA, ERROR_OPERATION_ABORTED]) => Ok(0),
                r => r,
            }
        }
        pub fn write(&self, b: &[u8]) -> io::Result<usize> { whole(&self.pipe, &self.shut, |o| unsafe { WriteFile(raw(&self.pipe), b.as_ptr() as _, b.len() as DWORD, null_mut(), o) }) }
        pub fn close(&self) { unsafe { SetEvent(raw(&self.shut)); } }
    }

    /// The account this program runs under, as Windows writes it.
    fn account() -> io::Result<String> {
        unsafe {
            let mut t = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) == 0 { return Err(io::Error::last_os_error()) }
            let (t, mut b, mut n, mut text) = (own(t), [0u64; 64], 0, null_mut());
            if GetTokenInformation(raw(&t), TokenUser, b.as_mut_ptr() as _, size_of::<[u64; 64]>() as DWORD, &mut n) == 0 { return Err(io::Error::last_os_error()) }
            if ConvertSidToStringSidW((*(b.as_ptr() as *const TOKEN_USER)).User.Sid, &mut text) == 0 { return Err(io::Error::last_os_error()) }
            let n = (0..).take_while(|i| *text.add(*i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text as _);
            Ok(sid)
        }
    }
    /// A place for one who comes in. This account alone may use it, and no other computer. That leaves out the identities that commands
    /// in a folder of this computer are held to: they would need a word of their own.
    fn place(name: &str, first: bool) -> io::Result<OwnedHandle> {
        let rights = wide(&format!("D:P(A;;GA;;;{})", account()?));
        unsafe {
            let mut about = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(rights.as_ptr(), SDDL_REVISION_1 as DWORD, &mut about, null_mut()) == 0 { return Err(io::Error::last_os_error()) }
            let mut who = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as DWORD, lpSecurityDescriptor: about as _, bInheritHandle: 0 };
            let h = CreateNamedPipeW(wide(name).as_ptr(), PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 },
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 1 << 16, 1 << 16, 0, &mut who);
            let made = if h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(own(h)) };
            LocalFree(about as _);
            made
        }
    }
    pub struct Door { free: Mutex<Option<OwnedHandle>>, shut: OwnedHandle }
    impl Door {
        pub fn new(id: &str) -> io::Result<(String, Door)> {
            let name = format!(r"\\.\pipe\baryframe-{id}");
            let first = place(&name, true)?;
            Ok((name, Door { free: Mutex::new(Some(first)), shut: event()? }))
        }
        pub fn next(&self, name: &str) -> io::Result<End> {
            let free = self.free.lock().unwrap_or_else(|e| e.into_inner()).take();
            let pipe = match free { Some(p) => p, None => place(name, false)? };
            if let Err(e) = whole(&pipe, &self.shut, |o| unsafe { ConnectNamedPipe(raw(&pipe), o) }) { if !is(&e, &[ERROR_PIPE_CONNECTED]) { return Err(e) } }
            // The next one finds a place at once, and not only when this is called again.
            *self.free.lock().unwrap_or_else(|e| e.into_inner()) = place(name, false).ok();
            Ok(End { pipe, shut: event()? })
        }
        pub fn close(&self) { unsafe { SetEvent(raw(&self.shut)); } }
    }
    pub fn knock(name: &str, pid: u32) -> io::Result<End> {
        let (name, until) = (wide(name), Instant::now() + Duration::from_secs(2));
        loop {
            // The other side may learn who this is, and nothing more in its name.
            let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, null_mut(), OPEN_EXISTING, FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, null_mut()) };
            if h != INVALID_HANDLE_VALUE {
                let (pipe, mut whose) = (own(h), 0);
                if unsafe { GetNamedPipeServerProcessId(raw(&pipe), &mut whose) } == 0 || whose != pid { return Err(io::Error::other("It belongs to another program.")) }
                return Ok(End { pipe, shut: event()? })
            }
            let e = io::Error::last_os_error();
            // One came in, and the next place is just being made.
            if !is(&e, &[ERROR_PIPE_BUSY]) || Instant::now() >= until { return Err(e) }
            thread::sleep(Duration::from_millis(5));
        }
    }
}
#[cfg(not(windows))]
mod sys {
    use std::{fs, io::{self, Read, Write}, net::Shutdown, os::unix::net::{UnixListener, UnixStream}, sync::atomic::{AtomicBool, Ordering}, thread, time::Duration};
    pub struct End(UnixStream);
    impl End {
        pub fn read(&self, to: &mut [u8]) -> io::Result<usize> { match (&self.0).read(to) { Err(e) if e.kind() == io::ErrorKind::ConnectionReset => Ok(0), r => r } }
        pub fn write(&self, b: &[u8]) -> io::Result<usize> { (&self.0).write(b) }
        pub fn close(&self) { let _ = self.0.shutdown(Shutdown::Both); }
    }
    pub struct Door { at: UnixListener, path: String, shut: AtomicBool }
    impl Door {
        pub fn new(id: &str) -> io::Result<(String, Door)> {
            let path = std::env::temp_dir().join(format!("bf-door-{id}")).to_string_lossy().into_owned();
            let at = UnixListener::bind(&path)?;
            at.set_nonblocking(true)?;
            Ok((path.clone(), Door { at, path, shut: AtomicBool::new(false) }))
        }
        pub fn next(&self, _: &str) -> io::Result<End> {
            loop {
                if self.shut.load(Ordering::SeqCst) { return Err(io::ErrorKind::NotConnected.into()) }
                match self.at.accept() {
                    Ok((s, _)) => { s.set_nonblocking(false)?; return Ok(End(s)) }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(2)),
                    Err(e) => return Err(e),
                }
            }
        }
        pub fn close(&self) { self.shut.store(true, Ordering::SeqCst); let _ = fs::remove_file(&self.path); }
    }
    pub fn knock(name: &str, _: u32) -> io::Result<End> { UnixStream::connect(name).map(End) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::{Duration, Instant}};
    /// The end inside, and that of one who came in.
    fn pair() -> (Line, Line) {
        let door = Door::new().unwrap();
        let name = door.name.clone();
        let comes = thread::spawn(move || knock(&name, std::process::id()).unwrap());
        (door.next().unwrap(), comes.join().unwrap())
    }
    /// One thread waits for frames at an end at which others are sending.
    #[test]
    fn frames_go_both_ways_at_once_and_stay_whole() {
        let (a, b) = pair();
        let echo = thread::spawn(move || { let mut n = 0; while let Some((kind, body)) = b.next().unwrap() { if kind == b'X' { break } b.send(kind, &body).unwrap(); n += 1 } n });
        let back = { let a = a.clone(); thread::spawn(move || (0..300).map(|_| a.next().unwrap().unwrap()).collect::<Vec<_>>()) };
        // Nothing has been sent yet, and that thread waits.
        thread::sleep(Duration::from_millis(50));
        let send: Vec<_> = (0..3u8).map(|who| { let a = a.clone(); thread::spawn(move || for i in 0..100 { a.send(b'0' + who, &vec![who; i * 701]).unwrap() }) }).collect();
        for t in send { t.join().unwrap() }
        let all = back.join().unwrap();
        for who in 0..3u8 {
            let own: Vec<&Vec<u8>> = all.iter().filter(|f| f.0 == b'0' + who).map(|f| &f.1).collect();
            assert!(own.len() == 100 && own.iter().enumerate().all(|(i, b)| b.len() == i * 701 && b.iter().all(|x| *x == who)), "{who}");
        }
        a.send(b'X', &[]).unwrap();
        assert_eq!(echo.join().unwrap(), 300);
    }
    #[test]
    fn an_end_that_is_gone_is_seen_at_the_other() {
        // What was sent before that still arrives.
        let (a, b) = pair();
        b.send(b'1', b"last words").unwrap();
        drop(b);
        assert_eq!(a.next().unwrap(), Some((b'1', b"last words".to_vec())));
        assert_eq!(a.next().unwrap(), None);
        assert!((0..100).any(|_| a.send(b'1', &[0; 1 << 16]).is_err()));
        // One thread waits there, and another one closes it.
        let (a, b) = pair();
        let waits = { let b = b.clone(); thread::spawn(move || b.next().unwrap()) };
        thread::sleep(Duration::from_millis(50));
        b.close();
        drop(b);
        assert_eq!((waits.join().unwrap(), a.next().unwrap()), (None, None));
    }
    #[test]
    fn a_door_is_closed_while_somebody_waits_at_it() {
        let door = Arc::new(Door::new().unwrap());
        let (name, waits) = (door.name.clone(), { let door = door.clone(); thread::spawn(move || door.next().is_err()) });
        thread::sleep(Duration::from_millis(50));
        let began = Instant::now();
        door.close();
        assert!(waits.join().unwrap() && began.elapsed() < Duration::from_secs(5));
        drop(door);
        assert!(knock(&name, std::process::id()).is_err());
    }
    /// Many at once, and none is turned away.
    #[test]
    fn everybody_finds_a_place() {
        let door = Door::new().unwrap();
        let all: Vec<_> = (0..12u8).map(|i| { let name = door.name.clone(); thread::spawn(move || { let l = knock(&name, std::process::id()).unwrap(); l.send(b'H', &[i]).unwrap(); l.next().unwrap() }) }).collect();
        let mut came: Vec<u8> = (0..12).map(|_| { let l = door.next().unwrap(); let (_, body) = l.next().unwrap().unwrap(); l.send(b'G', &body).unwrap(); body[0] }).collect();
        came.sort();
        assert_eq!(came, (0..12).collect::<Vec<u8>>());
        for (i, t) in all.into_iter().enumerate() { assert_eq!(t.join().unwrap(), Some((b'G', vec![i as u8]))) }
    }
    #[cfg(windows)]
    #[test]
    fn a_door_of_another_program_is_not_gone_through() {
        let door = Door::new().unwrap();
        assert!(knock(&door.name, std::process::id() + 4).is_err_and(|e| e.to_string().contains("another program")));
    }
}
