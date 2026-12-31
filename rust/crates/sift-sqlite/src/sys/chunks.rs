use core::ffi::{CStr, c_int};
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use super::{Connection, api};
use crate::store::ChunkRows;

/// An open blob of a column `data`.
#[derive(Debug)]
struct Blob<'c> {
    connection: Connection<'c>,
    handle: &'c api::sqlite3_blob,
}

impl<'c> Blob<'c> {
    fn open(
        connection: Connection<'c>,
        schema: &CStr,
        table: &CStr,
        row: i64,
    ) -> Result<Option<Self>, (c_int, String)> {
        let mut handle = None;
        let (open, column) = (connection.functions.blob_open, c"data".as_ptr());
        // SAFETY: the names end with a zero.
        let code = unsafe { open(connection.db, schema.as_ptr(), table.as_ptr(), column, row, 0, &mut handle) };
        connection.check(code)?;
        Ok(handle.map(|handle| Self { connection, handle }))
    }

    /// Moves to another row. A blob that cannot move is closed.
    fn reopen(self, row: i64) -> Result<Option<Self>, (c_int, String)> {
        self.connection.check((self.connection.functions.blob_reopen)(self.handle, row))?;
        Ok(Some(self))
    }

    fn len(&self) -> Option<usize> {
        usize::try_from((self.connection.functions.blob_bytes)(self.handle)).ok()
    }

    /// Fills `dst` from the start of the blob.
    fn read(&self, dst: &mut [u8]) -> Result<(), (c_int, String)> {
        let len = c_int::try_from(dst.len()).unwrap_or(c_int::MAX);
        // SAFETY: `dst` has room for `len` bytes.
        let code = unsafe { (self.connection.functions.blob_read)(self.handle, dst.as_mut_ptr().cast(), len, 0) };
        self.connection.check(code)
    }
}

impl Drop for Blob<'_> {
    fn drop(&mut self) {
        // SAFETY: the blob is open and not used after this.
        unsafe { (self.connection.functions.blob_close)(ptr::from_ref(self.handle).cast_mut()) };
    }
}

/// The rows of a chunk table, read through one blob that moves from row to row.
#[derive(Debug)]
pub struct ChunkBlobs<'c> {
    connection: Connection<'c>,
    schema: CString,
    table: CString,
    name: String,
    blob: Option<Blob<'c>>,
}

impl<'c> ChunkBlobs<'c> {
    /// `name` is the table of the user, whose chunks are in `<name>_chunks`.
    pub(crate) fn new(connection: Connection<'c>, schema: &str, name: &str) -> Result<Self, SiftError> {
        let c_name =
            |name: String| CString::new(name).map_err(|_| SiftError::invariant("a table name with a zero byte"));
        let (schema, table) = (c_name(schema.to_owned())?, c_name(format!("{name}_chunks"))?);
        Ok(Self { connection, schema, table, name: name.to_owned(), blob: None })
    }

    /// The blob of a row. SQLite reports a missing one as a plain error.
    fn seek(&mut self, row: i64) -> Result<Option<&Blob<'c>>, SiftError> {
        let moved = match self.blob.take() {
            None => Blob::open(self.connection, &self.schema, &self.table, row),
            Some(blob) => blob.reopen(row),
        };
        match moved {
            Ok(blob) => self.blob = blob,
            Err((api::ERROR, _)) => {}
            Err((_, message)) => return Err(self.unreadable(row, &message)),
        }
        Ok(self.blob.as_ref())
    }

    fn unreadable(&self, row: i64, reason: &str) -> SiftError {
        SiftError::corrupt_index(format!("sift: cannot read chunk {row} of \"{}\": {reason}", self.name))
    }
}

impl ChunkRows for ChunkBlobs<'_> {
    fn read(&mut self, row: i64, dst: &mut [u8]) -> Result<Option<usize>, SiftError> {
        let Some(blob) = self.seek(row)? else { return Ok(None) };
        let stored = blob.len().and_then(|len| dst.get_mut(..len));
        let Some(stored) = stored else { return Err(self.unreadable(row, "it is longer than a chunk")) };
        match blob.read(stored) {
            Ok(()) => Ok(Some(stored.len())),
            Err((_, message)) => Err(self.unreadable(row, &message)),
        }
    }

    fn table(&self) -> &str {
        &self.name
    }

    /// An open blob keeps the read lock of SQLite after its statement has ended.
    fn release(&mut self) {
        self.blob = None;
    }
}
