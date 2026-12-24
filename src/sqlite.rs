//! Python's sqlite3 module, as far as postbox.py uses it: the SQLite that the system already has, loaded when first asked for.
//! Windows ships it as winsqlite3.dll in System32; elsewhere it is libsqlite3.so.0. Nothing is linked at build time, so a PC
//! without the library still runs, and a mailbox there is unavailable.
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::sync::OnceLock;

/// sqlite3.Error. The text is SQLite's own and is never shown: callers answer with their fixed message.
#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);
pub type Result<T> = std::result::Result<T, Error>;

/// A value bound to a statement or read from a row. Python's None, int and str.
#[derive(Debug, Clone, PartialEq)]
pub enum Value { Null, Int(i64), Text(String) }
impl Value {
    pub fn int(&self) -> Option<i64> { if let Value::Int(n) = self { Some(*n) } else { None } }
    pub fn text(&self) -> Option<&str> { if let Value::Text(t) = self { Some(t) } else { None } }
}
impl From<i64> for Value { fn from(n: i64) -> Value { Value::Int(n) } }
impl From<&str> for Value { fn from(t: &str) -> Value { Value::Text(t.into()) } }
impl From<&String> for Value { fn from(t: &String) -> Value { Value::Text(t.clone()) } }
impl From<Option<i64>> for Value { fn from(n: Option<i64>) -> Value { n.map_or(Value::Null, Value::Int) } }

type Db = *mut c_void;
type Stmt = *mut c_void;
macro_rules! library {
    ($($name:ident: fn($($arg:ty),*) -> $ret:ty;)*) => {
        struct Lib { $($name: unsafe extern "C" fn($($arg),*) -> $ret),* }
        fn bind(get: &dyn Fn(&str) -> *const c_void) -> Option<Lib> {
            Some(Lib { $($name: {
                let p = get(concat!("sqlite3_", stringify!($name)));
                if p.is_null() { return None }
                // The address of a C function of exactly this signature, as sqlite3.h declares it.
                unsafe { std::mem::transmute::<*const c_void, unsafe extern "C" fn($($arg),*) -> $ret>(p) }
            }),* })
        }
    };
}
library! {
    open_v2: fn(*const c_char, *mut Db, c_int, *const c_char) -> c_int;
    close: fn(Db) -> c_int;
    busy_timeout: fn(Db, c_int) -> c_int;
    errmsg: fn(Db) -> *const c_char;
    prepare_v2: fn(Db, *const c_char, c_int, *mut Stmt, *mut *const c_char) -> c_int;
    bind_null: fn(Stmt, c_int) -> c_int;
    bind_int64: fn(Stmt, c_int, i64) -> c_int;
    bind_text: fn(Stmt, c_int, *const c_char, c_int, isize) -> c_int;
    step: fn(Stmt) -> c_int;
    column_count: fn(Stmt) -> c_int;
    column_type: fn(Stmt, c_int) -> c_int;
    column_int64: fn(Stmt, c_int) -> i64;
    column_text: fn(Stmt, c_int) -> *const u8;
    column_bytes: fn(Stmt, c_int) -> c_int;
    finalize: fn(Stmt) -> c_int;
    last_insert_rowid: fn(Db) -> i64;
    get_autocommit: fn(Db) -> c_int;
}

#[cfg(windows)]
fn load() -> Option<Lib> {
    use winapi::um::libloaderapi::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    let name: Vec<u16> = "winsqlite3.dll\0".encode_utf16().collect();
    // From System32 only: never a file of that name beside the program or in the folder it was started from.
    let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() { return None }
    bind(&|symbol| CString::new(symbol).map_or(std::ptr::null(), |c| unsafe { GetProcAddress(module, c.as_ptr()) } as *const c_void))
}
#[cfg(not(windows))]
fn load() -> Option<Lib> {
    extern "C" {
        fn dlopen(name: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    const NOW: c_int = 2;
    let module = ["libsqlite3.so.0", "libsqlite3.so", "libsqlite3.dylib"].iter().find_map(|n| {
        let name = CString::new(*n).ok()?;
        let h = unsafe { dlopen(name.as_ptr(), NOW) };
        (!h.is_null()).then_some(h)
    })?;
    bind(&|symbol| CString::new(symbol).map_or(std::ptr::null(), |c| unsafe { dlsym(module, c.as_ptr()) } as *const c_void))
}
fn lib() -> Result<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().ok_or_else(|| Error("SQLite is not available on this computer.".into()))
}

const OK: c_int = 0;
const ROW: c_int = 100;
const DONE: c_int = 101;
const READWRITE_CREATE: c_int = 0x2 | 0x4;
const INTEGER: c_int = 1;
const TEXT: c_int = 3;
const NULL: c_int = 5;
/// SQLITE_TRANSIENT: SQLite copies the text before the call returns.
const TRANSIENT: isize = -1;

/// sqlite3.connect(path, timeout=seconds, isolation_level=None): every statement runs as it is given, and the caller
/// writes BEGIN and COMMIT. Closed when dropped.
pub struct Conn { lib: &'static Lib, db: Db }
impl Conn {
    pub fn open(path: &Path, timeout: f64) -> Result<Conn> {
        let lib = lib()?;
        let name = CString::new(path.to_str().ok_or_else(|| Error("unable to open database file".into()))?).map_err(|_| Error("unable to open database file".into()))?;
        let mut db: Db = std::ptr::null_mut();
        let rc = unsafe { (lib.open_v2)(name.as_ptr(), &mut db, READWRITE_CREATE, std::ptr::null()) };
        // SQLite hands back a connection even when it could not open the file, to carry the message. It is closed either way.
        let conn = Conn { lib, db };
        if rc != OK || db.is_null() { return Err(conn.error()) }
        unsafe { (lib.busy_timeout)(db, (timeout * 1000.0) as c_int) };
        Ok(conn)
    }
    fn error(&self) -> Error {
        if self.db.is_null() { return Error("out of memory".into()) }
        let m = unsafe { (self.lib.errmsg)(self.db) };
        Error(if m.is_null() { "database error".into() } else { unsafe { CStr::from_ptr(m) }.to_string_lossy().into_owned() })
    }
    /// cursor.execute(sql, values).fetchall(): one statement, every row.
    pub fn execute(&self, sql: &str, values: &[Value]) -> Result<Vec<Vec<Value>>> {
        let lib = self.lib;
        let text = CString::new(sql).map_err(|_| Error("the query contains a null character".into()))?;
        let mut st: Stmt = std::ptr::null_mut();
        if unsafe { (lib.prepare_v2)(self.db, text.as_ptr(), -1, &mut st, std::ptr::null_mut()) } != OK { return Err(self.error()) }
        if st.is_null() { return Ok(vec![]) }
        let run = || -> Result<Vec<Vec<Value>>> {
            for (i, v) in values.iter().enumerate() {
                let at = i as c_int + 1;
                let rc = match v {
                    Value::Null => unsafe { (lib.bind_null)(st, at) },
                    Value::Int(n) => unsafe { (lib.bind_int64)(st, at, *n) },
                    Value::Text(t) => unsafe { (lib.bind_text)(st, at, t.as_ptr() as *const c_char, t.len() as c_int, TRANSIENT) },
                };
                if rc != OK { return Err(self.error()) }
            }
            let mut rows = vec![];
            loop {
                match unsafe { (lib.step)(st) } {
                    DONE => return Ok(rows),
                    ROW => {
                        let n = unsafe { (lib.column_count)(st) };
                        let mut row = Vec::with_capacity(n as usize);
                        for c in 0..n {
                            row.push(match unsafe { (lib.column_type)(st, c) } {
                                NULL => Value::Null,
                                INTEGER => Value::Int(unsafe { (lib.column_int64)(st, c) }),
                                TEXT => {
                                    let p = unsafe { (lib.column_text)(st, c) };
                                    let len = unsafe { (lib.column_bytes)(st, c) } as usize;
                                    let bytes = if p.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(p, len) } };
                                    Value::Text(String::from_utf8(bytes.to_vec()).map_err(|_| Error("Could not decode to UTF-8".into()))?)
                                }
                                // A real number or a blob: nothing this program stores.
                                _ => return Err(Error("unsupported column type".into())),
                            });
                        }
                        rows.push(row);
                    }
                    _ => return Err(self.error()),
                }
            }
        };
        let out = run();
        unsafe { (lib.finalize)(st) };
        out
    }
    /// cursor.lastrowid after an INSERT.
    pub fn last_insert_rowid(&self) -> i64 { unsafe { (self.lib.last_insert_rowid)(self.db) } }
    /// connection.in_transaction
    pub fn in_transaction(&self) -> bool { unsafe { (self.lib.get_autocommit)(self.db) == 0 } }
}
impl Drop for Conn { fn drop(&mut self) { if !self.db.is_null() { unsafe { (self.lib.close)(self.db) }; } } }

#[cfg(test)]
mod tests {
    use super::*;

    /// What postbox.py relies on in sqlite3: a file made on the first write, explicit transactions, bound values,
    /// lastrowid, the default timestamp, a waiting writer, and sqlite3.Error for a file that is not a database.
    #[test]
    fn test_the_systems_sqlite_does_what_the_mailbox_needs() {
        let dir = std::env::temp_dir().join(format!("bf-sqlite-{}", crate::token_hex(8)));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("mail.sqlite3");
        {
            let db = Conn::open(&path, 1.0).unwrap();
            assert!(!db.in_transaction());
            db.execute("BEGIN IMMEDIATE", &[]).unwrap();
            assert!(db.in_transaction());
            db.execute("CREATE TABLE IF NOT EXISTS mail(id INTEGER PRIMARY KEY, src TEXT, body TEXT, reply INTEGER, sent TEXT DEFAULT CURRENT_TIMESTAMP)", &[]).unwrap();
            assert_eq!(db.execute("INSERT INTO mail(src,body,reply) VALUES(?,?,?)", &["one".into(), "h\u{e9}llo \u{2192} \"x\"\n".into(), Value::Null]).unwrap(), Vec::<Vec<Value>>::new());
            assert_eq!(db.last_insert_rowid(), 1);
            db.execute("INSERT INTO mail(src,body,reply) VALUES(?,?,?)", &["two".into(), "".into(), Value::from(Some(1))]).unwrap();
            // A second connection cannot write while this one does, and gives up after its own timeout.
            let other = Conn::open(&path, 0.05).unwrap();
            assert!(other.execute("BEGIN IMMEDIATE", &[]).unwrap_err().0.contains("locked"));
            assert!(!other.in_transaction());
            db.execute("COMMIT", &[]).unwrap();
            other.execute("BEGIN IMMEDIATE", &[]).unwrap();
            other.execute("ROLLBACK", &[]).unwrap();
        }
        let db = Conn::open(&path, 1.0).unwrap();
        let rows = db.execute("SELECT id,src,body,reply,sent FROM mail WHERE id<? ORDER BY id", &[Value::Int(i64::MAX)]).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][..4], [Value::Int(1), "one".into(), "h\u{e9}llo \u{2192} \"x\"\n".into(), Value::Null]);
        assert_eq!(rows[1][..4], [Value::Int(2), "two".into(), "".into(), Value::Int(1)]);
        let sent = rows[0][4].text().unwrap().as_bytes();
        assert!(sent.len() == 19 && sent[4] == b'-' && sent[10] == b' ' && sent[13] == b':', "{:?}", rows[0][4]);
        assert_eq!(db.execute("SELECT count(*) FROM mail WHERE src=?", &["two".into()]).unwrap(), [[Value::Int(1)]]);
        assert!(db.execute("SELECT nothing FROM nowhere", &[]).is_err());
        drop(db);
        // Opening never fails for a file that is not a database; the first statement does.
        std::fs::write(&path, b"not a sqlite database").unwrap();
        let db = Conn::open(&path, 1.0).unwrap();
        assert!(db.execute("SELECT count(*) FROM mail", &[]).is_err());
        drop(db);
        assert!(Conn::open(&dir, 1.0).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
