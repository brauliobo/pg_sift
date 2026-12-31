use core::ffi::c_int;
use core::ptr::null_mut;
use std::ffi::CString;

use sift_host::SiftError;

use super::{Connection, api};
use crate::store::ChunkRows;

/// The rows of a chunk table, read through one blob handle that moves from row to row.
#[derive(Debug)]
pub struct ChunkBlobs {
    connection: Connection,
    schema: CString,
    table: CString,
    name: String,
    blob: *mut api::sqlite3_blob,
}

impl ChunkBlobs {
    /// `name` is the table of the user, whose chunks are in `<name>_chunks`.
    pub fn new(connection: Connection, schema: &str, name: &str) -> Result<Self, SiftError> {
        let c_name =
            |name: String| CString::new(name).map_err(|_| SiftError::invariant("a table name with a zero byte"));
        let (schema, table) = (c_name(schema.to_owned())?, c_name(format!("{name}_chunks"))?);
        Ok(Self { connection, schema, table, name: name.to_owned(), blob: null_mut() })
    }

    /// Moves to a row. SQLite reports a missing one as a plain error.
    fn seek(&mut self, row: i64) -> Result<bool, SiftError> {
        let functions = self.connection.functions;
        // SAFETY: the connection is open, the names end with a zero, and `blob` is open or null.
        let code = unsafe {
            if self.blob.is_null() {
                let (db, column) = (self.connection.db, c"data".as_ptr());
                (functions.blob_open)(db, self.schema.as_ptr(), self.table.as_ptr(), column, row, 0, &raw mut self.blob)
            } else {
                (functions.blob_reopen)(self.blob, row)
            }
        };
        if code == api::OK {
            return Ok(true);
        }
        let message = self.connection.message();
        self.close();
        if code == api::ERROR { Ok(false) } else { Err(self.unreadable(row, &message)) }
    }

    fn unreadable(&self, row: i64, reason: &str) -> SiftError {
        SiftError::corrupt_index(format!("sift: cannot read chunk {row} of \"{}\": {reason}", self.name))
    }

    fn close(&mut self) {
        // SAFETY: the handle is open or null, and forgotten here.
        unsafe { (self.connection.functions.blob_close)(self.blob) };
        self.blob = null_mut();
    }
}

impl ChunkRows for ChunkBlobs {
    fn read(&mut self, row: i64, dst: &mut [u8]) -> Result<Option<usize>, SiftError> {
        if !self.seek(row)? {
            return Ok(None);
        }
        let functions = self.connection.functions;
        // SAFETY: `seek` left the handle open.
        let len = unsafe { (functions.blob_bytes)(self.blob) };
        let stored = usize::try_from(len).ok().and_then(|len| dst.get_mut(..len));
        let stored = stored.ok_or_else(|| self.unreadable(row, "it is longer than a chunk"))?;
        // SAFETY: `stored` has room for the `len` bytes of the row.
        let code: c_int = unsafe { (functions.blob_read)(self.blob, stored.as_mut_ptr().cast(), len, 0) };
        if code != api::OK {
            return Err(self.unreadable(row, &self.connection.message()));
        }
        Ok(Some(stored.len()))
    }

    fn table(&self) -> &str {
        &self.name
    }

    /// An open handle keeps the read lock of SQLite after its statement has ended.
    fn release(&mut self) {
        self.close();
    }
}

impl Drop for ChunkBlobs {
    fn drop(&mut self) {
        self.close();
    }
}
