//! The Windows services the Python app reached through ctypes, msvcrt and http.client: the data-folder lock,
//! sparse disks, DPAPI, local time, the system RNG, and HTTPS (WinHTTP, so Windows supplies TLS and its trust store).
#![allow(non_snake_case)]
use crate::provider::{Request, Response, Transport};
use crate::Stop;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Condvar, Mutex};
use winapi::shared::minwindef::{DWORD, LPVOID};
use winapi::um::winhttp::*;

pub fn wide(s: &str) -> Vec<u16> { OsStr::new(s).encode_wide().chain(Some(0)).collect() }

/// msvcrt.locking(fd, LK_NBLCK, 1): one byte at the start, and fail at once when another copy holds it.
pub fn lock(f: &File) -> io::Result<()> { lock_as(f, true) }
/// The same byte, whole or shared. A share is refused while another copy holds the byte whole, and the other way round.
pub(crate) fn lock_as(f: &File, whole: bool) -> io::Result<()> {
    use winapi::um::minwinbase::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, OVERLAPPED};
    let mut o: OVERLAPPED = unsafe { std::mem::zeroed() };
    let how = LOCKFILE_FAIL_IMMEDIATELY | if whole { LOCKFILE_EXCLUSIVE_LOCK } else { 0 };
    let ok = unsafe { winapi::um::fileapi::LockFileEx(f.as_raw_handle() as _, how, 0, 1, 0, &mut o) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
/// guest.sparse: FSCTL_SET_SPARSE on the new disk before it is sized.
pub fn set_sparse(f: &File) -> crate::Result<()> {
    let mut count: DWORD = 0;
    let ok = unsafe { winapi::um::ioapiset::DeviceIoControl(f.as_raw_handle() as _, winapi::um::winioctl::FSCTL_SET_SPARSE, null_mut(), 0, null_mut(), 0, &mut count, null_mut()) };
    if ok == 0 { return crate::err("Sparse disk creation failed. Use NTFS.") }
    Ok(())
}
/// secrets.token_bytes: the system's preferred RNG.
pub fn random(b: &mut [u8]) {
    let st = unsafe { winapi::shared::bcrypt::BCryptGenRandom(null_mut(), b.as_mut_ptr(), b.len() as u32, winapi::shared::bcrypt::BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(st >= 0, "BCryptGenRandom failed");
}
/// time.strftime('%Y-%m-%d %H:%M:%S')
pub fn local_stamp() -> String {
    let mut t: winapi::um::minwinbase::SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { winapi::um::sysinfoapi::GetLocalTime(&mut t) };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// time.localtime(t)[:6] through the system's time zone rules.
pub fn localtime(t: f64) -> Option<[i64; 6]> {
    use winapi::um::minwinbase::SYSTEMTIME;
    use winapi::shared::minwindef::FILETIME;
    let ticks = ((t.floor() as i64) * 10_000_000 + 116_444_736_000_000_000) as u64;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    unsafe {
        if winapi::um::timezoneapi::FileTimeToSystemTime(&ft, &mut utc) == 0 { return None }
        if winapi::um::timezoneapi::SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) == 0 { return None }
    }
    Some([local.wYear as i64, local.wMonth as i64, local.wDay as i64, local.wHour as i64, local.wMinute as i64, local.wSecond as i64])
}
/// datetime(...).timestamp() for a naive local time.
pub fn mktime(y: i64, m: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<f64> {
    use winapi::um::minwinbase::SYSTEMTIME;
    use winapi::shared::minwindef::FILETIME;
    let local = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDayOfWeek: 0, wDay: d as u16, wHour: h as u16, wMinute: mi as u16, wSecond: s as u16, wMilliseconds: 0 };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    unsafe {
        if winapi::um::timezoneapi::TzSpecificLocalTimeToSystemTime(null(), &local, &mut utc) == 0 { return None }
        if winapi::um::timezoneapi::SystemTimeToFileTime(&utc, &mut ft) == 0 { return None }
    }
    let ticks = (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64;
    Some(((ticks as i64 - 116_444_736_000_000_000) / 10_000_000) as f64)
}

/// vault.protect: only the current Windows account can unseal (CRYPTPROTECT_UI_FORBIDDEN, no description or entropy).
pub struct Dpapi;
impl Dpapi {
    fn run(data: &[u8], encrypt: bool) -> io::Result<Vec<u8>> {
        use winapi::um::wincrypt::DATA_BLOB;
        let mut src = DATA_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = DATA_BLOB { cbData: 0, pbData: null_mut() };
        let ok = unsafe {
            if encrypt { winapi::um::dpapi::CryptProtectData(&mut src, null(), null_mut(), null_mut(), null_mut(), 1, &mut out) }
            else { winapi::um::dpapi::CryptUnprotectData(&mut src, null_mut(), null_mut(), null_mut(), null_mut(), 1, &mut out) }
        };
        if ok == 0 { return Err(io::Error::last_os_error()) }
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { winapi::um::winbase::LocalFree(out.pbData as _) };
        Ok(v)
    }
}
impl crate::profile::Seal for Dpapi {
    fn protect(&self, data: &[u8]) -> io::Result<Vec<u8>> { Dpapi::run(data, true) }
    fn unprotect(&self, data: &[u8]) -> io::Result<Vec<u8>> { Dpapi::run(data, false) }
}

// ---- HTTPS ----
// One session, connection and request per POST, like a fresh HTTPSConnection. WinHTTP runs asynchronously so Stop can
// close the request handle, which is the documented way to cancel a request in flight (Python shuts the socket down).
const READ: usize = 16384;
enum Ev { Sent, Headers, Ready(usize), Read(usize), Fail(u32) }
#[derive(Default)]
struct St { done: Option<Ev>, closed: bool }
/// What WinHTTP may still touch after the caller has gone: freed only at HANDLE_CLOSING of the request.
struct Ctx { st: Mutex<St>, cv: Condvar, body: Vec<u8>, buf: *mut u8 }
unsafe impl Send for Ctx {}
unsafe impl Sync for Ctx {}
impl Drop for Ctx { fn drop(&mut self) { drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.buf, READ)) }) } }
#[repr(C)]
struct AsyncResult { result: usize, error: u32 }

unsafe extern "system" fn callback(_h: HINTERNET, context: usize, status: DWORD, info: LPVOID, len: DWORD) {
    if context == 0 { return }
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING { drop(Arc::from_raw(context as *const Ctx)); return }
    let ctx = &*(context as *const Ctx);
    let ev = match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => Ev::Sent,
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => Ev::Headers,
        WINHTTP_CALLBACK_STATUS_DATA_AVAILABLE => Ev::Ready(if info.is_null() { 0 } else { *(info as *const DWORD) as usize }),
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE => Ev::Read(len as usize),
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => Ev::Fail(if info.is_null() { 0 } else { (*(info as *const AsyncResult)).error }),
        _ => return,
    };
    if let Ok(mut st) = ctx.st.lock() { st.done = Some(ev); ctx.cv.notify_all() }
}

/// The handles of one POST. Calls are issued under `issue` and closing takes it too, so no call follows the close.
struct Call { issue: Mutex<bool>, session: usize, connect: usize, request: usize, ctx: Arc<Ctx> }
unsafe impl Send for Call {}
unsafe impl Sync for Call {}
/// What a call answers once Stop has closed it. Not ErrorKind::Interrupted: read_until and read_to_end answer that by reading again,
/// so a closed reply would never end. This is the kind Windows gives Python when its own side shuts the socket.
fn stopped() -> io::Error { io::Error::new(io::ErrorKind::ConnectionAborted, "Stopped") }
/// ERROR_WINHTTP_* as text, from winhttp.dll's message table.
fn failure(code: u32) -> io::Error {
    use winapi::um::winbase::{FormatMessageW, FORMAT_MESSAGE_FROM_HMODULE, FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS};
    if code == ERROR_WINHTTP_TIMEOUT { return io::Error::new(io::ErrorKind::TimedOut, "timed out") }
    if code == ERROR_WINHTTP_OPERATION_CANCELLED { return stopped() }
    let mut buf = [0u16; 512];
    let module = unsafe { winapi::um::libloaderapi::GetModuleHandleW(wide("winhttp.dll").as_ptr()) };
    let n = unsafe { FormatMessageW(FORMAT_MESSAGE_FROM_HMODULE | FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS, module as _, code, 0, buf.as_mut_ptr(), buf.len() as u32, null_mut()) };
    let text = String::from_utf16_lossy(&buf[..n as usize]).trim().to_string();
    io::Error::new(io::ErrorKind::Other, if text.is_empty() { format!("WinHTTP error {code}") } else { format!("{text} ({code})") })
}
fn last() -> io::Error { failure(unsafe { winapi::um::errhandlingapi::GetLastError() }) }
impl Call {
    fn close(&self) {
        let mut closed = self.issue.lock().unwrap_or_else(|e| e.into_inner());
        if !*closed { *closed = true; unsafe { WinHttpCloseHandle(self.request as HINTERNET) }; }
        drop(closed);
        let mut st = self.ctx.st.lock().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        self.ctx.cv.notify_all();
    }
    /// Issue one asynchronous call and wait for its completion, or for Stop.
    fn run(&self, f: impl FnOnce(HINTERNET) -> i32) -> io::Result<Ev> {
        {
            let closed = self.issue.lock().unwrap_or_else(|e| e.into_inner());
            if *closed { return Err(stopped()) }
            self.ctx.st.lock().unwrap_or_else(|e| e.into_inner()).done = None;
            if f(self.request as HINTERNET) == 0 { return Err(last()) }
        }
        let mut st = self.ctx.st.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if st.closed { return Err(stopped()) }
            match st.done.take() { Some(Ev::Fail(code)) => return Err(failure(code)), Some(ev) => return Ok(ev), None => {} }
            st = self.ctx.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
    fn query(&self, what: DWORD) -> io::Result<Vec<u16>> {
        let closed = self.issue.lock().unwrap_or_else(|e| e.into_inner());
        if *closed { return Err(stopped()) }
        let mut size: DWORD = 0;
        unsafe { WinHttpQueryHeaders(self.request as HINTERNET, what, null(), null_mut(), &mut size, null_mut()) };
        let mut buf = vec![0u16; size as usize / 2 + 1];
        size = (buf.len() * 2) as DWORD;
        if unsafe { WinHttpQueryHeaders(self.request as HINTERNET, what, null(), buf.as_mut_ptr() as LPVOID, &mut size, null_mut()) } == 0 { return Err(last()) }
        buf.truncate(size as usize / 2);
        Ok(buf)
    }
}
impl Drop for Call {
    fn drop(&mut self) {
        self.close();
        unsafe { WinHttpCloseHandle(self.connect as HINTERNET); WinHttpCloseHandle(self.session as HINTERNET); }
    }
}
struct Body { call: Arc<Call>, eof: bool }
impl Read for Body {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.eof || out.is_empty() { return Ok(0) }
        let odd = || Err(io::Error::new(io::ErrorKind::InvalidData, "Unexpected WinHTTP completion."));
        // WinHttpReadData waits until all it was asked for is there. Asked for no more than has arrived, it lets a reply be read as it is
        // written, which is what recv does for Python. Nothing left means the reply has ended.
        let Ev::Ready(there) = self.call.run(|h| unsafe { WinHttpQueryDataAvailable(h, null_mut()) })? else { return odd() };
        if there == 0 { self.eof = true; return Ok(0) }
        let want = out.len().min(READ).min(there) as DWORD;
        let buf = self.call.ctx.buf as LPVOID;
        match self.call.run(|h| unsafe { WinHttpReadData(h, buf, want, null_mut()) })? {
            Ev::Read(n) => {
                let n = n.min(want as usize);
                out[..n].copy_from_slice(unsafe { std::slice::from_raw_parts(self.call.ctx.buf, n) });
                if n == 0 { self.eof = true }
                Ok(n)
            }
            _ => odd(),
        }
    }
}

pub struct WinHttp;
impl Transport for WinHttp {
    fn post(&self, r: &Request, stop: &Stop) -> io::Result<Response> {
        let ms = r.timeout.as_millis().min(i32::MAX as u128) as i32;
        let session = unsafe { WinHttpOpen(null(), WINHTTP_ACCESS_TYPE_NO_PROXY, null(), null(), WINHTTP_FLAG_ASYNC) };
        if session.is_null() { return Err(last()) }
        let ctx = Arc::new(Ctx { st: Mutex::new(St::default()), cv: Condvar::new(), body: r.body.to_vec(), buf: Box::into_raw(vec![0u8; READ].into_boxed_slice()) as *mut u8 });
        let mut call = Call { issue: Mutex::new(true), session: session as usize, connect: 0, request: 0, ctx: ctx.clone() };
        let cb: WINHTTP_STATUS_CALLBACK = Some(callback);
        unsafe {
            WinHttpSetStatusCallback(session, cb, WINHTTP_CALLBACK_FLAG_ALL_COMPLETIONS | WINHTTP_CALLBACK_FLAG_HANDLES, 0);
            WinHttpSetTimeouts(session, ms, ms, ms, ms);
            let mut wait = ms as DWORD;
            WinHttpSetOption(session, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, &mut wait as *mut DWORD as LPVOID, 4);
        }
        let connect = unsafe { WinHttpConnect(session, wide(r.host).as_ptr(), r.port, 0) };
        if connect.is_null() { return Err(last()) }
        call.connect = connect as usize;
        let request = unsafe { WinHttpOpenRequest(connect, wide(r.method).as_ptr(), wide(r.path).as_ptr(), null(), null(), null_mut(), if r.https { WINHTTP_FLAG_SECURE } else { 0 }) };
        if request.is_null() { return Err(last()) }
        call.request = request as usize;
        *call.issue.get_mut().unwrap() = false;
        // http.client sends no cookies, follows no redirects and answers no auth challenges.
        let mut off: DWORD = 1 | 2 | 4;
        unsafe { WinHttpSetOption(request, WINHTTP_OPTION_DISABLE_FEATURE, &mut off as *mut DWORD as LPVOID, 4) };
        let raw = Arc::into_raw(ctx.clone()) as usize;
        let mut value = raw;
        if unsafe { WinHttpSetOption(request, WINHTTP_OPTION_CONTEXT_VALUE, &mut value as *mut usize as LPVOID, std::mem::size_of::<usize>() as DWORD) } == 0 {
            let e = last();
            drop(unsafe { Arc::from_raw(raw as *const Ctx) });
            return Err(e);
        }
        let call = Arc::new(call);
        let closer = call.clone();
        let hook = stop.hook(Box::new(move || closer.close()));
        let mut head = String::from("Accept-Encoding: identity\r\n");
        for (k, v) in r.headers { head += &format!("{k}: {v}\r\n") }
        let head = wide(&head);
        let (body, len) = (ctx.body.as_ptr() as LPVOID, ctx.body.len() as DWORD);
        call.run(|h| unsafe { WinHttpSendRequest(h, head.as_ptr(), (head.len() - 1) as DWORD, body, len, len, raw) })?;
        call.run(|h| unsafe { WinHttpReceiveResponse(h, null_mut()) })?;
        let code = String::from_utf16_lossy(&call.query(WINHTTP_QUERY_STATUS_CODE)?);
        let status = code.trim().parse().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Bad HTTP response."))?;
        let raw_head = String::from_utf16_lossy(&call.query(WINHTTP_QUERY_RAW_HEADERS_CRLF)?);
        let headers = raw_head.split("\r\n").skip(1).filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
        Ok(Response { status, headers, body: Box::new(BufReader::with_capacity(READ, Body { call, eof: false })), hook: Some(hook) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Seal;

    /// test_policy.py::test_windows_vault. Data that this account did not seal, or that was changed, is refused.
    #[test]
    fn test_windows_vault() {
        let sealed = Dpapi.protect(b"synthetic-key").unwrap();
        assert!(!sealed.windows(13).any(|w| w == b"synthetic-key"));
        assert_eq!(Dpapi.unprotect(&sealed).unwrap(), b"synthetic-key");
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(Dpapi.unprotect(&changed).is_err() && Dpapi.unprotect(b"synthetic-key").is_err());
    }

    /// model.Claude.cancel: what has arrived of a reply is read at once, and Stop ends the rest of it, whichever way it is being read. The
    /// reading is done on a thread of its own, so that one that never ends fails here instead of holding up the run.
    #[test]
    fn stop_ends_a_half_read_reply() {
        use std::{io::{BufRead, Write}, time::{Duration, Instant}};
        for (shape, whole) in [(0, false), (0, true), (1, false), (1, true), (2, false), (2, true)] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            // Every kind of reply: of a known length, in chunks as the providers stream, and one that lasts until the server closes.
            let (head, tail) = [("Content-Length: 100\r\n\r\n", ""), ("Transfer-Encoding: chunked\r\n\r\n7\r\n", "\r\n"), ("Connection: close\r\n\r\n", "")][shape];
            let (quit, wait) = std::sync::mpsc::channel::<()>();
            let server = std::thread::spawn(move || {
                let (mut sock, _) = listener.accept().unwrap();
                let _ = sock.read(&mut [0; 4096]);
                sock.write_all(format!("HTTP/1.1 200 OK\r\n{head}one\ntwo{tail}").as_bytes()).unwrap();
                let _ = wait.recv_timeout(Duration::from_secs(20));
            });
            let stop = Stop::new();
            let (tell, told) = std::sync::mpsc::channel();
            let own = stop.clone();
            std::thread::spawn(move || {
                let mut r = WinHttp.post(&Request { method: "POST", https: false, host: "127.0.0.1", port, path: "/", headers: &[], body: b"{}", timeout: Duration::from_secs(20) }, &own).unwrap();
                let mut got = vec![];
                r.body.read_until(b'\n', &mut got).unwrap();
                tell.send((got.clone(), None)).unwrap();
                let end = if whole { r.body.read_to_end(&mut got) } else { r.body.read_until(b'\n', &mut got) };
                let _ = tell.send((got, Some(end.map_err(|e| e.kind()))));
            });
            assert_eq!(told.recv_timeout(Duration::from_secs(10)).unwrap(), (b"one\n".to_vec(), None));
            std::thread::sleep(Duration::from_millis(100));
            let began = Instant::now();
            stop.set();
            assert_eq!(told.recv_timeout(Duration::from_secs(5)).expect("the reader never came back"), (b"one\ntwo".to_vec(), Some(Err(io::ErrorKind::ConnectionAborted))));
            assert!(began.elapsed() < Duration::from_millis(800), "{:?}", began.elapsed());
            let _ = quit.send(());
            server.join().unwrap();
        }
    }
}

/// One snapshot for os.stat fields. Request attributes only, including for credential files.
pub(crate) fn file_info(p: &std::path::Path) -> std::io::Result<winapi::um::fileapi::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use winapi::um::fileapi::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let f = std::fs::OpenOptions::new().access_mode(0x80).custom_flags(0x0200_0000).open(p)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } == 0 { return Err(std::io::Error::last_os_error()) }
    Ok(info)
}
pub fn links(p: &std::path::Path) -> std::io::Result<u32> {
    Ok(file_info(p)?.nNumberOfLinks)
}
