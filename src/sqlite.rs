use crate::Result;
use std::{
    ffi::{c_char, c_int, c_uchar, c_void, CStr, CString},
    path::Path,
    ptr::{null, null_mut, NonNull},
};

#[cfg_attr(windows, link(name = "winsqlite3"))]
#[cfg_attr(not(windows), link(name = "sqlite3"))]
extern "C" {
    fn sqlite3_open_v2(
        path: *const c_char,
        db: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_errmsg(db: *mut c_void) -> *const c_char;
    fn sqlite3_prepare_v2(
        db: *mut c_void,
        sql: *const c_char,
        bytes: c_int,
        stmt: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_finalize(stmt: *mut c_void) -> c_int;
    fn sqlite3_step(stmt: *mut c_void) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut c_void, index: c_int, value: i64) -> c_int;
    fn sqlite3_bind_double(stmt: *mut c_void, index: c_int, value: f64) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut c_void,
        index: c_int,
        value: *const c_char,
        bytes: c_int,
        destroy: Option<extern "C" fn(*mut c_void)>,
    ) -> c_int;
    fn sqlite3_column_int64(stmt: *mut c_void, column: c_int) -> i64;
    fn sqlite3_column_double(stmt: *mut c_void, column: c_int) -> f64;
    fn sqlite3_column_blob(stmt: *mut c_void, column: c_int) -> *const c_void;
    fn sqlite3_column_text(stmt: *mut c_void, column: c_int) -> *const c_uchar;
    fn sqlite3_column_bytes(stmt: *mut c_void, column: c_int) -> c_int;
    fn sqlite3_changes(db: *mut c_void) -> c_int;
}

const SQLITE_OPEN_READONLY: c_int = 0x1;
const SQLITE_OPEN_READWRITE: c_int = 0x2;
const SQLITE_OPEN_CREATE: c_int = 0x4;

pub struct Db(NonNull<c_void>);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, SQLITE_OPEN_READONLY)
    }

    /// Open (or create) a database for writing. The resource builder uses this;
    /// everything the matcher does stays read-only.
    pub fn create(path: &Path) -> Result<Self> {
        Self::open_with(path, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE)
    }

    fn open_with(path: &Path, flags: c_int) -> Result<Self> {
        let utf8 = path.to_str().ok_or("SQLite path requires UTF-8")?;
        let filename = CString::new(utf8)?;
        let mut db = null_mut();
        let status = unsafe { sqlite3_open_v2(filename.as_ptr(), &mut db, flags, null()) };
        let db = Self(NonNull::new(db).ok_or("SQLite could not allocate a connection")?);
        db.check(status)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(db)
    }

    pub fn prepare<'a>(&'a self, sql: &str) -> Result<Statement<'a>> {
        let sql = CString::new(sql)?;
        let mut stmt = null_mut();
        self.check(unsafe {
            sqlite3_prepare_v2(self.0.as_ptr(), sql.as_ptr(), -1, &mut stmt, null_mut())
        })?;
        Ok(Statement {
            stmt: NonNull::new(stmt).ok_or("Empty SQL")?,
            db: self,
            texts: Vec::new(),
        })
    }

    /// Rows changed by the most recent INSERT/UPDATE/DELETE on this connection.
    pub fn changes(&self) -> u64 {
        let changed = unsafe { sqlite3_changes(self.0.as_ptr()) };
        u64::try_from(changed).unwrap_or(0)
    }

    pub fn table_exists(&self, name: &str) -> Result<bool> {
        let mut row = self.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1")?;
        row.text_arg(1, name)?;
        row.step()
    }

    fn check(&self, status: c_int) -> Result<()> {
        if status == 0 {
            return Ok(());
        }
        let error = unsafe { CStr::from_ptr(sqlite3_errmsg(self.0.as_ptr())) };
        Err(format!("SQLite {status}: {}", error.to_string_lossy()).into())
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        unsafe { sqlite3_close(self.0.as_ptr()) };
    }
}

pub struct Statement<'a> {
    stmt: NonNull<c_void>,
    db: &'a Db,
    texts: Vec<CString>,
}

impl Statement<'_> {
    pub fn integer_arg(&mut self, index: c_int, value: i64) -> Result<()> {
        self.db
            .check(unsafe { sqlite3_bind_int64(self.stmt.as_ptr(), index, value) })
    }

    pub fn real_arg(&mut self, index: c_int, value: f64) -> Result<()> {
        self.db
            .check(unsafe { sqlite3_bind_double(self.stmt.as_ptr(), index, value) })
    }

    pub fn text_arg(&mut self, index: c_int, value: &str) -> Result<()> {
        let value = CString::new(value)?;
        self.db.check(unsafe {
            sqlite3_bind_text(self.stmt.as_ptr(), index, value.as_ptr(), -1, None)
        })?;
        self.texts.push(value);
        Ok(())
    }

    pub fn step(&mut self) -> Result<bool> {
        match unsafe { sqlite3_step(self.stmt.as_ptr()) } {
            100 => Ok(true),
            101 => Ok(false),
            code => self.db.check(code).map(|()| false),
        }
    }

    pub fn integer(&self, column: c_int) -> i64 {
        unsafe { sqlite3_column_int64(self.stmt.as_ptr(), column) }
    }

    pub fn real(&self, column: c_int) -> f64 {
        unsafe { sqlite3_column_double(self.stmt.as_ptr(), column) }
    }

    pub fn blob(&self, column: c_int) -> Vec<u8> {
        let pointer = unsafe { sqlite3_column_blob(self.stmt.as_ptr(), column) };
        if pointer.is_null() {
            return Vec::new();
        }
        let length = unsafe { sqlite3_column_bytes(self.stmt.as_ptr(), column) };
        if length <= 0 {
            return Vec::new();
        }
        let bytes = unsafe { std::slice::from_raw_parts(pointer as *const u8, length as usize) };
        bytes.to_vec()
    }

    pub fn text(&self, column: c_int) -> String {
        let pointer = unsafe { sqlite3_column_text(self.stmt.as_ptr(), column) };
        if pointer.is_null() {
            return String::new();
        }
        let length = unsafe { sqlite3_column_bytes(self.stmt.as_ptr(), column) };
        let bytes = unsafe { std::slice::from_raw_parts(pointer, length as usize) };
        String::from_utf8_lossy(bytes).into_owned()
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe { sqlite3_finalize(self.stmt.as_ptr()) };
    }
}
