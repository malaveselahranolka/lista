//! Minimal read-only SQLite access through Windows' own `winsqlite3.dll` (no bundled SQLite).
//! Used to read the Codex and Antigravity session databases without ever writing to them.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::sync::OnceLock;
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 0x01;
const SQLITE_OPEN_URI: c_int = 0x40;
const SQLITE_NULL: c_int = 5;

type Db = *mut c_void;
type Stmt = *mut c_void;

struct Api {
    open_v2: unsafe extern "system" fn(*const c_char, *mut Db, c_int, *const c_char) -> c_int,
    close: unsafe extern "system" fn(Db) -> c_int,
    busy_timeout: unsafe extern "system" fn(Db, c_int) -> c_int,
    prepare_v2: unsafe extern "system" fn(Db, *const c_char, c_int, *mut Stmt, *mut *const c_char) -> c_int,
    step: unsafe extern "system" fn(Stmt) -> c_int,
    finalize: unsafe extern "system" fn(Stmt) -> c_int,
    column_count: unsafe extern "system" fn(Stmt) -> c_int,
    column_type: unsafe extern "system" fn(Stmt, c_int) -> c_int,
    column_text: unsafe extern "system" fn(Stmt, c_int) -> *const u8,
    column_int64: unsafe extern "system" fn(Stmt, c_int) -> i64,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("winsqlite3.dll")).ok()?;
        macro_rules! f {
            ($name:literal) => {
                std::mem::transmute(GetProcAddress(lib, s!($name))?)
            };
        }
        Some(Api {
            open_v2: f!("sqlite3_open_v2"),
            close: f!("sqlite3_close"),
            busy_timeout: f!("sqlite3_busy_timeout"),
            prepare_v2: f!("sqlite3_prepare_v2"),
            step: f!("sqlite3_step"),
            finalize: f!("sqlite3_finalize"),
            column_count: f!("sqlite3_column_count"),
            column_type: f!("sqlite3_column_type"),
            column_text: f!("sqlite3_column_text"),
            column_int64: f!("sqlite3_column_int64"),
        })
    })
    .as_ref()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Null,
    Int(i64),
    Text(String),
}

impl Val {
    pub fn text(&self) -> Option<&str> {
        match self {
            Val::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            Val::Int(i) => Some(*i),
            Val::Text(s) => s.parse().ok(),
            Val::Null => None,
        }
    }
}

pub struct Conn {
    db: Db,
    api: &'static Api,
}

impl Drop for Conn {
    fn drop(&mut self) {
        unsafe {
            (self.api.close)(self.db);
        }
    }
}

/// Opens a database without ever leaving a file behind.
///
/// A WAL database that its tool has open has `-wal` and `-shm` beside it: then `mode=ro` reads the live data
/// and only joins the shared index. When they are missing nobody has it open, the data is all in the main
/// file, and `immutable=1` reads it without creating them (plain `mode=ro` would create both).
pub fn open_ro(path: &Path) -> Option<Conn> {
    let api = api()?;
    if !path.is_file() {
        return None;
    }
    let p = path.to_string_lossy().replace('\\', "/").replace('%', "%25").replace('?', "%3f").replace('#', "%23");
    let side = |ext: &str| {
        let mut x = path.as_os_str().to_owned();
        x.push(ext);
        std::path::PathBuf::from(x).exists()
    };
    let mode = if side("-wal") && side("-shm") { "mode=ro" } else { "mode=ro&immutable=1" };
    let uri = CString::new(format!("file:///{p}?{mode}")).ok()?;
    let mut db: Db = std::ptr::null_mut();
    unsafe {
        let rc = (api.open_v2)(uri.as_ptr(), &mut db, SQLITE_OPEN_READONLY | SQLITE_OPEN_URI, std::ptr::null());
        if rc != SQLITE_OK {
            if !db.is_null() {
                (api.close)(db);
            }
            return None;
        }
        (api.busy_timeout)(db, 500);
    }
    Some(Conn { db, api })
}

impl Conn {
    /// Runs one statement and returns every row; `None` on any error.
    pub fn query(&self, sql: &str) -> Option<Vec<Vec<Val>>> {
        let sql = CString::new(sql).ok()?;
        let mut st: Stmt = std::ptr::null_mut();
        unsafe {
            if (self.api.prepare_v2)(self.db, sql.as_ptr(), -1, &mut st, std::ptr::null_mut()) != SQLITE_OK || st.is_null() {
                return None;
            }
            let n = (self.api.column_count)(st);
            let mut rows = Vec::new();
            let ok = loop {
                match (self.api.step)(st) {
                    SQLITE_ROW => {
                        let row = (0..n)
                            .map(|i| match (self.api.column_type)(st, i) {
                                SQLITE_NULL => Val::Null,
                                1 => Val::Int((self.api.column_int64)(st, i)),
                                _ => {
                                    let p = (self.api.column_text)(st, i);
                                    if p.is_null() {
                                        Val::Null
                                    } else {
                                        Val::Text(CStr::from_ptr(p as *const c_char).to_string_lossy().into_owned())
                                    }
                                }
                            })
                            .collect();
                        rows.push(row);
                    }
                    101 => break true, // SQLITE_DONE
                    _ => break false,
                }
            };
            (self.api.finalize)(st);
            ok.then_some(rows)
        }
    }
}
