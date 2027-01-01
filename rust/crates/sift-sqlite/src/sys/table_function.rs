use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr::{null, null_mut};
use core::{cell, slice};
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::{Connection, Functions, api, slice_at};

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
    values: &'a [&'a api::sqlite3_value],
    given: u32,
    functions: &'static Functions,
}

impl<'a> Arguments<'a> {
    fn value(&self, argument: usize) -> Option<&'a api::sqlite3_value> {
        self.values.get(argument).copied().filter(|_| self.given >> argument & 1 != 0)
    }

    pub fn integer(&self, argument: usize) -> Option<i64> {
        self.value(argument).map(|value| (self.functions.value_int64)(value))
    }

    pub fn text(&self, argument: usize) -> Option<&[u8]> {
        let value = self.value(argument)?;
        let text = (self.functions.value_text)(value);
        let len = usize::try_from((self.functions.value_bytes)(value)).ok()?;
        // SAFETY: the text has `len` bytes, and stays as it is while the value is read as text or number only.
        (!text.is_null()).then(|| unsafe { slice_at(text, len) })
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
    functions: &'static Functions,
    rows: Option<F::Rows>,
    at: usize,
}

struct Registered<F> {
    connection: Connection<'static>,
    function: F,
}

/// Makes the function known to a connection. The result code of SQLite is the error.
pub(crate) fn register<F: TableFunction>(connection: Connection<'static>, function: F) -> Result<(), c_int> {
    let data = Box::into_raw(Box::new(Registered { connection, function })).cast();
    let create = connection.functions.create_module;
    let module = (&raw const *Callbacks::<F>::MODULE).cast();
    // SAFETY: the types of the module are those of `data` and of what `connect` and `open` make. SQLite calls `forget` with `data` once,
    // when the connection closes or the registration fails.
    let code = unsafe { create(connection.db, F::NAME.as_ptr(), module, data, Some(Callbacks::<F>::forget)) };
    if code == api::OK { Ok(()) } else { Err(code) }
}

struct Callbacks<F>(F);

impl<F: TableFunction> Callbacks<F> {
    const MODULE: &'static api::sqlite3_module<Table<F>, Cursor<F>, Registered<F>> = &api::sqlite3_module {
        iVersion: 1,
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
    };

    unsafe extern "C" fn forget(data: *mut c_void) {
        // SAFETY: `data` is the box that `register` gave away.
        drop(unsafe { Box::from_raw(data.cast::<Registered<F>>()) });
    }

    extern "C" fn connect(
        db: &api::sqlite3,
        registered: &Registered<F>,
        _: c_int,
        _: *const *const c_char,
        table: &mut MaybeUninit<Box<Table<F>>>,
        _: *mut *mut c_char,
    ) -> c_int {
        let functions = registered.connection.functions;
        // SAFETY: the declaration ends with a zero.
        let code = unsafe { (functions.declare_vtab)(db, F::COLUMNS.as_ptr()) };
        if code == api::OK {
            let (used, message) = (cell::Cell::new(0), cell::Cell::new(null_mut()));
            let base = api::sqlite3_vtab { pModule: null(), nRef: used, zErrMsg: message };
            table.write(Box::new(Table { base, functions, function: registered.function.clone() }));
        }
        code
    }

    extern "C" fn disconnect(_: Box<Table<F>>) -> c_int {
        api::OK
    }

    /// Takes the arguments that are compared for equality. `idxNum` tells `filter` which ones it gets.
    extern "C" fn best_index(_: &Table<F>, info: &mut api::sqlite3_index_info) -> c_int {
        let count = usize::try_from(info.nConstraint).unwrap_or(0);
        if count == 0 {
            return api::CONSTRAINT;
        }
        // SAFETY: SQLite passes arrays of `nConstraint` elements, apart from `info` and from each other.
        let (constraints, usage) =
            unsafe { (slice_at(info.aConstraint, count), slice::from_raw_parts_mut(info.aConstraintUsage, count)) };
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

    extern "C" fn open(table: &Table<F>, cursor: &mut MaybeUninit<Box<Cursor<F>>>) -> c_int {
        let base = api::sqlite3_vtab_cursor { pVtab: null_mut() };
        cursor.write(Box::new(Cursor { base, functions: table.functions, rows: None, at: 0 }));
        api::OK
    }

    extern "C" fn close(_: Box<Cursor<F>>) -> c_int {
        api::OK
    }

    unsafe extern "C" fn filter(
        cursor: &mut Cursor<F>,
        given: c_int,
        _: *const c_char,
        count: c_int,
        values: *const &api::sqlite3_value,
    ) -> c_int {
        // SAFETY: SQLite set `pVtab` to the table of `connect`, which outlives its cursors, and passes `count` values.
        let (table, values) =
            unsafe { (&*cursor.base.pVtab.cast::<Table<F>>(), slice_at(values, usize::try_from(count).unwrap_or(0))) };
        (cursor.rows, cursor.at) = (None, 0);
        let arguments = Arguments { values, given: given as u32, functions: table.functions };
        let found = catch_unwind(AssertUnwindSafe(|| table.function.rows(&arguments)));
        match found.unwrap_or_else(|_| Err("sift: internal error".to_owned())) {
            Ok(rows) => {
                cursor.rows = Some(rows);
                api::OK
            }
            Err(message) => {
                table.set_message(&message);
                api::ERROR
            }
        }
    }

    extern "C" fn next(cursor: &mut Cursor<F>) -> c_int {
        cursor.at += 1;
        api::OK
    }

    extern "C" fn eof(cursor: &mut Cursor<F>) -> c_int {
        c_int::from(cursor.rows.as_ref().is_none_or(|rows| cursor.at >= rows.count()))
    }

    extern "C" fn column(cursor: &mut Cursor<F>, context: &api::sqlite3_context, column: c_int) -> c_int {
        let rows = cursor.rows.as_ref().filter(|rows| cursor.at < rows.count());
        match rows.map_or(Cell::Null, |rows| rows.cell(cursor.at, column as usize)) {
            Cell::Null => {}
            Cell::Integer(value) => (cursor.functions.result_int64)(context, value),
            Cell::Text(text) => {
                let len = c_int::try_from(text.len()).unwrap_or(c_int::MAX);
                // SAFETY: SQLite copies the `len` bytes before it returns.
                unsafe { (cursor.functions.result_text)(context, text.as_ptr().cast(), len, api::TRANSIENT) };
            }
        }
        api::OK
    }

    extern "C" fn rowid(cursor: &mut Cursor<F>, rowid: &mut i64) -> c_int {
        *rowid = cursor.at as i64;
        api::OK
    }
}

impl<F> Table<F> {
    /// Replaces the message, which is a copy that SQLite frees.
    fn set_message(&self, message: &str) {
        let copy = (self.functions.malloc)(message.len() as u64 + 1).cast::<u8>();
        // SAFETY: the copy is null or has room for the message and a zero. The message before it is null or such a copy.
        unsafe {
            if !copy.is_null() {
                copy.copy_from_nonoverlapping(message.as_ptr(), message.len());
                *copy.add(message.len()) = 0;
            }
            (self.functions.free)(self.base.zErrMsg.replace(copy.cast()).cast());
        }
    }
}
