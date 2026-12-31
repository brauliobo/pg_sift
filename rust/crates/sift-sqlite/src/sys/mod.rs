//! The interface of SQLite: the only module with unsafe code.
#![allow(unsafe_code)]

mod api;
mod chunks;
pub(crate) mod engine;
mod merge;
mod table_function;

use core::ffi::{CStr, c_char};
use std::sync::OnceLock;

pub(crate) use chunks::ChunkBlobs;
pub(crate) use table_function::{Arguments, Cell, RowSet, TableFunction, register};

/// The functions of SQLite that this crate calls.
#[derive(Debug)]
struct Functions {
    errmsg: api::errmsg,
    malloc: api::malloc64,
    free: api::free,
    blob_open: api::blob_open,
    blob_reopen: api::blob_reopen,
    blob_bytes: api::blob_bytes,
    blob_read: api::blob_read,
    blob_close: api::blob_close,
    declare_vtab: api::declare_vtab,
    create_module: api::create_module_v2,
    value_text: api::value_text,
    value_bytes: api::value_bytes,
    value_int64: api::value_int64,
    result_text: api::result_text,
    result_int64: api::result_int64,
}

/// A connection of the application. It outlives everything registered with it.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Connection {
    db: *mut api::sqlite3,
    functions: &'static Functions,
}

impl Connection {
    /// `None` when the SQLite that loads the extension lacks a function.
    ///
    /// # Safety
    /// `routines` and `db` are what SQLite passed to the entry point of the extension.
    pub(crate) unsafe fn new(routines: *const api::sqlite3_api_routines, db: *mut api::sqlite3) -> Option<Self> {
        static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
        // SAFETY: SQLite passes a table that lives as long as the process.
        let table = unsafe { routines.as_ref() }?;
        let functions = Functions {
            errmsg: table.errmsg?,
            malloc: table.malloc64?,
            free: table.free?,
            blob_open: table.blob_open?,
            blob_reopen: table.blob_reopen?,
            blob_bytes: table.blob_bytes?,
            blob_read: table.blob_read?,
            blob_close: table.blob_close?,
            declare_vtab: table.declare_vtab?,
            create_module: table.create_module_v2?,
            value_text: table.value_text?,
            value_bytes: table.value_bytes?,
            value_int64: table.value_int64?,
            result_text: table.result_text?,
            result_int64: table.result_int64?,
        };
        Some(Self { db, functions: FUNCTIONS.get_or_init(|| functions) })
    }

    fn message(&self) -> String {
        // SAFETY: the connection is open, and the text is copied before the next call.
        unsafe { text_at((self.functions.errmsg)(self.db)) }
    }
}

/// A copy of a C text, empty for null.
///
/// # Safety
/// A pointer that is not null points to bytes with a zero at their end, which do not change during the call.
unsafe fn text_at(at: *const c_char) -> String {
    if at.is_null() {
        return String::new();
    }
    // SAFETY: the promise of the caller.
    unsafe { CStr::from_ptr(at) }.to_string_lossy().into_owned()
}
