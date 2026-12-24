//! As much of SQLite as is needed here. It is the system's, which Linux loads
//! when it is first used.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result};

type Handle = *mut c_void;

/// Declares the functions once for both ways to find them.
macro_rules! functions {
    ($($own:ident = $name:ident($($arg:ty),*) -> $out:ty;)*) => {
        struct Sqlite {
            $($own: unsafe extern "C" fn($($arg),*) -> $out,)*
        }

        #[cfg(target_os = "ios")]
        fn load() -> Option<Sqlite> {
            #[link(name = "sqlite3")]
            unsafe extern "C" {
                $(fn $name($(_: $arg),*) -> $out;)*
            }
            Some(Sqlite { $($own: $name,)* })
        }

        #[cfg(not(target_os = "ios"))]
        fn load() -> Option<Sqlite> {
            use crate::net::{library, symbol};
            let all = library(&[c"libsqlite3.so.0"])?;
            unsafe {
                Some(Sqlite {
                    $($own: symbol(
                        all,
                        CStr::from_bytes_until_nul(concat!(stringify!($name), "\0").as_bytes()).ok()?,
                    )?,)*
                })
            }
        }
    };
}

functions! {
    open = sqlite3_open_v2(*const c_char, *mut Handle, c_int, *const c_char) -> c_int;
    close = sqlite3_close(Handle) -> c_int;
    run = sqlite3_exec(Handle, *const c_char, *const c_void, *const c_void, *const c_void) -> c_int;
    prepare = sqlite3_prepare_v2(Handle, *const c_char, c_int, *mut Handle, *const c_void) -> c_int;
    bind_null = sqlite3_bind_null(Handle, c_int) -> c_int;
    bind_number = sqlite3_bind_int64(Handle, c_int, i64) -> c_int;
    bind_text = sqlite3_bind_text(Handle, c_int, *const u8, c_int, *const c_void) -> c_int;
    step = sqlite3_step(Handle) -> c_int;
    reset = sqlite3_reset(Handle) -> c_int;
    finalize = sqlite3_finalize(Handle) -> c_int;
    kind = sqlite3_column_type(Handle, c_int) -> c_int;
    number = sqlite3_column_int64(Handle, c_int) -> i64;
    blob = sqlite3_column_blob(Handle, c_int) -> *const u8;
    bytes = sqlite3_column_bytes(Handle, c_int) -> c_int;
    code = sqlite3_extended_errcode(Handle) -> c_int;
    error = sqlite3_errmsg(Handle) -> *const c_char;
}

/// What SQLite says went wrong.
#[derive(Debug)]
pub struct Trouble {
    code: c_int,
    text: String,
}

impl Trouble {
    /// The file is not a whole database, or the disk cannot read it.
    pub fn is_damage(&self) -> bool {
        const CORRUPT: c_int = 11;
        const NOT_ONE: c_int = 26;
        const CANNOT_READ: c_int = 10 | 1 << 8;
        const BAD_SUM: c_int = 10 | 33 << 8;
        matches!(self.code & 0xff, CORRUPT | NOT_ONE) || matches!(self.code, CANNOT_READ | BAD_SUM)
    }
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}
impl std::error::Error for Trouble {}

pub struct Db(Handle, &'static Sqlite);
// It is used by one thread at a time.
unsafe impl Send for Db {}

#[derive(Clone, Copy)]
pub enum Mode {
    Read = 1,
    Write = 2,
    Create = 6,
}

/// A value for a statement.
pub enum Value<'a> {
    Number(Option<i64>),
    Text(Option<&'a str>),
}

impl From<i64> for Value<'_> {
    fn from(n: i64) -> Self {
        Value::Number(Some(n))
    }
}
impl From<Option<i64>> for Value<'_> {
    fn from(n: Option<i64>) -> Self {
        Value::Number(n)
    }
}
impl<'a> From<&'a str> for Value<'a> {
    fn from(text: &'a str) -> Self {
        Value::Text(Some(text))
    }
}
impl<'a> From<Option<&'a str>> for Value<'a> {
    fn from(text: Option<&'a str>) -> Self {
        Value::Text(text)
    }
}

impl Db {
    pub fn open(path: &Path, mode: Mode) -> Result<Db> {
        static SQLITE: OnceLock<Option<Sqlite>> = OnceLock::new();
        let lib = SQLITE.get_or_init(load).as_ref();
        let lib = lib.context("SQLite is missing. Install it and start brenTV again")?;
        let name = CString::new(path.as_os_str().as_encoded_bytes())?;
        let mut db = std::ptr::null_mut();
        // Without locks: a connection is never used by two threads at once.
        const NO_MUTEX: c_int = 0x8000;
        let mode = mode as c_int | NO_MUTEX;
        let result = unsafe { (lib.open)(name.as_ptr(), &mut db, mode, std::ptr::null()) };
        Db(db, lib).check(result)
    }

    fn check(self, result: c_int) -> Result<Db> {
        self.good(result)?;
        Ok(self)
    }

    fn good(&self, result: c_int) -> Result<()> {
        if result == 0 {
            return Ok(());
        }
        let text = unsafe { CStr::from_ptr((self.1.error)(self.0)) };
        let text = text.to_string_lossy().into_owned();
        let code = unsafe { (self.1.code)(self.0) };
        Err(Trouble { code, text }.into())
    }

    /// Runs statements that have nothing to tell.
    pub fn run(&self, sql: &str) -> Result<()> {
        let sql = CString::new(sql)?;
        let none = std::ptr::null();
        self.good(unsafe { (self.1.run)(self.0, sql.as_ptr(), none, none, none) })
    }

    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        let sql = CString::new(sql)?;
        let mut s = std::ptr::null_mut();
        let none = std::ptr::null();
        self.good(unsafe { (self.1.prepare)(self.0, sql.as_ptr(), -1, &mut s, none) })?;
        Ok(Statement(self, s))
    }

    /// Tells `row` of each row a question finds.
    pub fn each(&self, sql: &str, row: impl FnMut(Cells)) -> Result<()> {
        self.prepare(sql)?.each(&[], row)
    }

    /// The first value of the first row.
    pub fn number(&self, sql: &str) -> Result<i64> {
        let mut number = None;
        self.each(sql, |c| number = number.or(c.number(0)))?;
        number.context("SQLite has no answer")
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        unsafe { (self.1.close)(self.0) };
    }
}

pub struct Statement<'a>(&'a Db, Handle);

impl Statement<'_> {
    pub fn run(&self, values: &[Value]) -> Result<()> {
        self.each(values, |_| {})
    }

    pub fn each(&self, values: &[Value], mut row: impl FnMut(Cells)) -> Result<()> {
        let (db, lib) = (self.0, self.0.1);
        for (i, value) in (1..).zip(values) {
            // The texts outlive the steps below, so they need not be copied.
            db.good(unsafe {
                match value {
                    Value::Number(Some(n)) => (lib.bind_number)(self.1, i, *n),
                    Value::Text(Some(t)) => {
                        (lib.bind_text)(self.1, i, t.as_ptr(), t.len() as c_int, std::ptr::null())
                    }
                    _ => (lib.bind_null)(self.1, i),
                }
            })?;
        }
        let end = loop {
            match unsafe { (lib.step)(self.1) } {
                100 => row(Cells(lib, self.1)),
                101 => break Ok(()),
                end => break db.good(end),
            }
        };
        unsafe { (lib.reset)(self.1) };
        end
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.1.finalize)(self.1) };
    }
}

/// The columns of a row.
pub struct Cells<'a>(&'a Sqlite, Handle);

impl Cells<'_> {
    pub fn number(&self, i: c_int) -> Option<i64> {
        let null = unsafe { (self.0.kind)(self.1, i) } == 5;
        (!null).then(|| unsafe { (self.0.number)(self.1, i) })
    }

    pub fn blob(&self, i: c_int) -> &[u8] {
        let (at, len) = unsafe { ((self.0.blob)(self.1, i), (self.0.bytes)(self.1, i)) };
        if at.is_null() || len <= 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(at, len as usize) }
    }

    pub fn text(&self, i: c_int) -> &str {
        std::str::from_utf8(self.blob(i)).unwrap_or("")
    }

    pub fn string(&self, i: c_int) -> String {
        self.text(i).into()
    }
}
