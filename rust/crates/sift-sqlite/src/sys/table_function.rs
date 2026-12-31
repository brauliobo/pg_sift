use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::{null, null_mut};
use core::slice;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::{Connection, Functions, api};

/// A read-only table whose rows depend on arguments: `SELECT .. FROM name(argument, ..)`.
pub trait TableFunction: Clone + 'static {
    const NAME: &'static CStr;
    /// `CREATE TABLE x(..)`, with the arguments as hidden columns at the end.
    const COLUMNS: &'static CStr;
    /// The column of the first argument, and how many of the arguments must be given.
    const FIRST_ARGUMENT: c_int;
    const REQUIRED: u32;
    type Rows: RowSet;

    fn rows(&self, arguments: &Arguments<'_>) -> Result<Self::Rows, String>;
}

pub trait RowSet: 'static {
    fn count(&self) -> usize;
    fn cell(&self, row: usize, column: usize) -> Cell<'_>;
}

#[derive(Copy, Clone, Debug)]
pub enum Cell<'r> {
    Null,
    Integer(i64),
    Text(&'r [u8]),
}

/// The arguments of a call. One that is not given is `None`, as is a text that is NULL.
#[derive(Debug)]
pub struct Arguments<'a> {
    values: &'a [*mut api::sqlite3_value],
    given: u32,
    functions: &'static Functions,
}

impl Arguments<'_> {
    fn value(&self, argument: usize) -> Option<*mut api::sqlite3_value> {
        self.values.get(argument).copied().filter(|_| self.given >> argument & 1 != 0)
    }

    pub fn integer(&self, argument: usize) -> Option<i64> {
        // SAFETY: SQLite passes valid values for the call.
        self.value(argument).map(|value| unsafe { (self.functions.value_int64)(value) })
    }

    pub fn text(&self, argument: usize) -> Option<&[u8]> {
        let value = self.value(argument)?;
        // SAFETY: SQLite passes valid values for the call, and converts one only when it is read as another type.
        unsafe {
            let text = (self.functions.value_text)(value);
            let len = usize::try_from((self.functions.value_bytes)(value)).ok()?;
            (!text.is_null()).then(|| slice::from_raw_parts(text, len))
        }
    }
}

#[repr(C)]
struct Table<F> {
    base: api::sqlite3_vtab,
    functions: &'static Functions,
    function: F,
}

#[repr(C)]
struct Cursor<F: TableFunction> {
    base: api::sqlite3_vtab_cursor,
    rows: Option<F::Rows>,
    at: usize,
}

struct Registered<F> {
    connection: Connection,
    function: F,
}

/// Makes the function known to a connection. The result code of SQLite is the error.
pub fn register<F: TableFunction>(connection: Connection, function: F) -> Result<(), c_int> {
    let data = Box::into_raw(Box::new(Registered { connection, function })).cast::<c_void>();
    // SAFETY: SQLite calls `forget` with `data` once, when the connection closes or the registration fails.
    let code = unsafe {
        let create = connection.functions.create_module;
        create(connection.db, F::NAME.as_ptr(), &raw const *Callbacks::<F>::MODULE, data, Some(Callbacks::<F>::forget))
    };
    if code == api::OK { Ok(()) } else { Err(code) }
}

struct Callbacks<F>(F);

// SAFETY of all callbacks: SQLite passes the objects that `connect` and `open` made, one call at a time for each connection.
impl<F: TableFunction> Callbacks<F> {
    const MODULE: &'static api::sqlite3_module = &api::sqlite3_module {
        iVersion: 3,
        xCreate: null(),
        xConnect: Some(Self::connect),
        xBestIndex: Some(Self::best_index),
        xDisconnect: Some(Self::disconnect),
        xDestroy: null(),
        xOpen: Some(Self::open),
        xClose: Some(Self::close),
        xFilter: Some(Self::filter),
        xNext: Some(Self::next),
        xEof: Some(Self::eof),
        xColumn: Some(Self::column),
        xRowid: Some(Self::rowid),
        xUpdate: null(),
        xBegin: null(),
        xSync: null(),
        xCommit: null(),
        xRollback: null(),
        xFindFunction: null(),
        xRename: null(),
        xSavepoint: null(),
        xRelease: null(),
        xRollbackTo: null(),
        xShadowName: null(),
        xIntegrity: null(),
    };

    unsafe extern "C" fn forget(data: *mut c_void) {
        // SAFETY: `data` is the box that `register` gave away.
        drop(unsafe { Box::from_raw(data.cast::<Registered<F>>()) });
    }

    unsafe extern "C" fn connect(
        db: *mut api::sqlite3,
        data: *mut c_void,
        _: c_int,
        _: *const *const c_char,
        table: *mut *mut api::sqlite3_vtab,
        _: *mut *mut c_char,
    ) -> c_int {
        // SAFETY: `data` is the box of `register`, which lives until the connection closes; `table` is writable.
        unsafe {
            let Registered { connection, function } = &*data.cast::<Registered<F>>();
            let code = (connection.functions.declare_vtab)(db, F::COLUMNS.as_ptr());
            if code == api::OK {
                let base = api::sqlite3_vtab { pModule: null(), nRef: 0, zErrMsg: null_mut() };
                let opened = Box::new(Table { base, functions: connection.functions, function: function.clone() });
                *table = Box::into_raw(opened).cast();
            }
            code
        }
    }

    unsafe extern "C" fn disconnect(table: *mut api::sqlite3_vtab) -> c_int {
        // SAFETY: `table` is the box of `connect`, not used after this.
        drop(unsafe { Box::from_raw(table.cast::<Table<F>>()) });
        api::OK
    }

    /// Takes the arguments that are compared for equality. `idxNum` tells `filter` which ones it gets.
    unsafe extern "C" fn best_index(_: *mut api::sqlite3_vtab, info: *mut api::sqlite3_index_info) -> c_int {
        // SAFETY: SQLite passes a description that is ours for the call.
        let info = unsafe { &mut *info };
        let count = usize::try_from(info.nConstraint).unwrap_or(0);
        if count == 0 {
            return api::CONSTRAINT;
        }
        // SAFETY: both arrays have `nConstraint` elements and are apart from `info`.
        let (constraints, usage) = unsafe {
            let constraints = slice::from_raw_parts(info.aConstraint, count);
            (constraints, slice::from_raw_parts_mut(info.aConstraintUsage, count))
        };
        let mut given = 0_u32;
        for (constraint, usage) in constraints.iter().zip(usage) {
            let argument = constraint.iColumn - F::FIRST_ARGUMENT;
            if constraint.usable != 0 && c_int::from(constraint.op) == api::INDEX_CONSTRAINT_EQ && argument >= 0 {
                (usage.argvIndex, usage.omit) = (argument + 1, 1);
                given |= 1 << argument;
            }
        }
        let required = (1 << F::REQUIRED) - 1;
        if given & required != required {
            return api::CONSTRAINT;
        }
        info.idxNum = given as c_int;
        info.estimatedCost = 1000.0;
        api::OK
    }

    unsafe extern "C" fn open(_: *mut api::sqlite3_vtab, cursor: *mut *mut api::sqlite3_vtab_cursor) -> c_int {
        let opened = Box::new(Cursor::<F> { base: api::sqlite3_vtab_cursor { pVtab: null_mut() }, rows: None, at: 0 });
        // SAFETY: `cursor` is writable.
        unsafe { *cursor = Box::into_raw(opened).cast() };
        api::OK
    }

    unsafe extern "C" fn close(cursor: *mut api::sqlite3_vtab_cursor) -> c_int {
        // SAFETY: `cursor` is the box of `open`, not used after this.
        drop(unsafe { Box::from_raw(cursor.cast::<Cursor<F>>()) });
        api::OK
    }

    unsafe extern "C" fn filter(
        cursor: *mut api::sqlite3_vtab_cursor,
        given: c_int,
        _: *const c_char,
        count: c_int,
        values: *mut *mut api::sqlite3_value,
    ) -> c_int {
        // SAFETY: `cursor` is the box of `open`, whose `pVtab` SQLite set to the box of `connect`; `values` has `count` elements.
        let (cursor, table, values) = unsafe {
            let cursor = &mut *cursor.cast::<Cursor<F>>();
            let table = &mut *cursor.base.pVtab.cast::<Table<F>>();
            let count = usize::try_from(count).unwrap_or(0);
            (cursor, table, if count == 0 { &[][..] } else { slice::from_raw_parts(values, count) })
        };
        (cursor.rows, cursor.at) = (None, 0);
        let arguments = Arguments { values, given: given as u32, functions: table.functions };
        let found = catch_unwind(AssertUnwindSafe(|| table.function.rows(&arguments)));
        match found.unwrap_or_else(|_| Err("sift: internal error".to_owned())) {
            Ok(rows) => {
                cursor.rows = Some(rows);
                api::OK
            }
            Err(message) => {
                set_message(table.functions, &mut table.base.zErrMsg, &message);
                api::ERROR
            }
        }
    }

    unsafe extern "C" fn next(cursor: *mut api::sqlite3_vtab_cursor) -> c_int {
        // SAFETY: see above.
        unsafe { (*cursor.cast::<Cursor<F>>()).at += 1 };
        api::OK
    }

    unsafe extern "C" fn eof(cursor: *mut api::sqlite3_vtab_cursor) -> c_int {
        // SAFETY: see above.
        let cursor = unsafe { &*cursor.cast::<Cursor<F>>() };
        c_int::from(cursor.rows.as_ref().is_none_or(|rows| cursor.at >= rows.count()))
    }

    unsafe extern "C" fn column(
        cursor: *mut api::sqlite3_vtab_cursor,
        context: *mut api::sqlite3_context,
        column: c_int,
    ) -> c_int {
        // SAFETY: see above; the module data of the table names the functions, and SQLite frees the copy of the text.
        unsafe {
            let cursor = &*cursor.cast::<Cursor<F>>();
            let functions = (*cursor.base.pVtab.cast::<Table<F>>()).functions;
            let rows = cursor.rows.as_ref().filter(|rows| cursor.at < rows.count());
            match rows.map_or(Cell::Null, |rows| rows.cell(cursor.at, column as usize)) {
                Cell::Null => {}
                Cell::Integer(value) => (functions.result_int64)(context, value),
                Cell::Text(text) => {
                    let len = c_int::try_from(text.len()).unwrap_or(c_int::MAX);
                    (functions.result_text)(context, copied(functions, text), len, Some(functions.free));
                }
            }
        }
        api::OK
    }

    unsafe extern "C" fn rowid(cursor: *mut api::sqlite3_vtab_cursor, rowid: *mut i64) -> c_int {
        // SAFETY: see above; `rowid` is writable.
        unsafe { *rowid = (*cursor.cast::<Cursor<F>>()).at as i64 };
        api::OK
    }
}

/// A copy of a text, with a zero after it, that SQLite frees. Null when there is no memory.
fn copied(functions: &Functions, text: &[u8]) -> *mut c_char {
    // SAFETY: the allocation has room for the text and the zero.
    unsafe {
        let copy = (functions.malloc)(text.len() as u64 + 1).cast::<u8>();
        if !copy.is_null() {
            copy.copy_from_nonoverlapping(text.as_ptr(), text.len());
            *copy.add(text.len()) = 0;
        }
        copy.cast()
    }
}

/// Replaces the message of a table.
fn set_message(functions: &Functions, slot: &mut *mut c_char, message: &str) {
    // SAFETY: the slot holds null or a copy that SQLite would free.
    unsafe { (functions.free)((*slot).cast()) };
    *slot = copied(functions, message.as_bytes());
}
