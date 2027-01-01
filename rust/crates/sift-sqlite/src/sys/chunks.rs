use core::ffi::{c_char, c_int};
use std::ffi::CString;

use sift_host::SiftError;

use super::{Connection, Failure, api, slice_at, text_at};
use crate::store::ChunkRows;
use sift_page::PageBytes;

enum Transfer<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

/// The rows of a chunk table, read through one blob that moves from row to row.
#[derive(Debug)]
pub struct ChunkBlobs<'c> {
    connection: Connection<'c>,
    schema: CString,
    table: CString,
    name: String,
    blob: Option<api::BlobHandle<'c>>,
}

impl<'c> ChunkBlobs<'c> {
    /// `name` is the table of the user, whose chunks are in `<name>_chunks`.
    pub(crate) fn new(connection: Connection<'c>, schema: &str, name: &str) -> Result<Self, SiftError> {
        let c_name =
            |name: String| CString::new(name).map_err(|_| SiftError::invariant("a table name with a zero byte"));
        let (schema, table) = (c_name(schema.to_owned())?, c_name(format!("{name}_chunks"))?);
        Ok(Self { connection, schema, table, name: name.to_owned(), blob: None })
    }

    fn seek(&mut self, row: i64, write: bool) -> Result<(), (c_int, String)> {
        let f = self.connection.functions;
        let code = match &self.blob {
            Some(blob) => (f.blob_reopen)(blob.borrow(), row),
            // SAFETY: names are terminated and SQLite initializes the handle on success.
            None => unsafe {
                (f.blob_open)(
                    self.connection.db,
                    self.schema.as_ptr(),
                    self.table.as_ptr(),
                    c"data".as_ptr(),
                    row,
                    write.into(),
                    &mut self.blob,
                )
            },
        };
        let result = self.connection.check(code);
        if result.is_err() {
            self.release();
        }
        result
    }

    fn transfer(&self, blob: &api::sqlite3_blob, offset: c_int, data: Transfer<'_>) -> Result<(), (c_int, String)> {
        let f = self.connection.functions;
        // SAFETY: SQLite copies the slice synchronously. Chunk sizes fit in a C int.
        let code = unsafe {
            match data {
                Transfer::Read(dst) => (f.blob_read)(blob, dst.as_mut_ptr(), dst.len() as c_int, offset),
                Transfer::Write(src) => (f.blob_write)(blob, src.as_ptr(), src.len() as c_int, offset),
            }
        };
        self.connection.check(code)
    }

    fn unreadable(&self, row: i64, reason: &str) -> SiftError {
        SiftError::corrupt_index(format!("sift: cannot read chunk {row} of \"{}\": {reason}", self.name))
    }
}

impl ChunkRows for ChunkBlobs<'_> {
    fn read(&mut self, row: i64, dst: &mut [u8]) -> Result<Option<usize>, SiftError> {
        match self.seek(row, false) {
            Ok(()) => {}
            Err((api::ERROR, _)) => return Ok(None),
            Err((_, message)) => return Err(self.unreadable(row, &message)),
        }
        let Some(blob) = self.blob.as_ref().map(api::BlobHandle::borrow) else { return Ok(None) };
        let stored = dst.get_mut(..(self.connection.functions.blob_bytes)(blob) as usize);
        let Some(stored) = stored else { return Err(self.unreadable(row, "it is longer than a chunk")) };
        match self.transfer(blob, 0, Transfer::Read(stored)) {
            Ok(()) => Ok(Some(stored.len())),
            Err((_, message)) => Err(self.unreadable(row, &message)),
        }
    }

    fn table(&self) -> &str {
        &self.name
    }

    /// An open blob keeps the read lock of SQLite after its statement has ended.
    fn release(&mut self) {
        if let Some(blob) = self.blob.take() {
            (self.connection.functions.blob_close)(blob);
        }
    }
}

impl Drop for ChunkBlobs<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

#[repr(C)]
#[derive(Debug)]
struct DirtyPage<'c> {
    page: &'c PageBytes,
    block: u32,
}

impl ChunkBlobs<'_> {
    fn flush(&mut self, pages: &[DirtyPage<'_>], row_bytes: usize) -> Result<(), SiftError> {
        let mut old = [0; size_of::<PageBytes>()];
        for &DirtyPage { page, block } in pages {
            let block = block as usize;
            let unit = block / (row_bytes / page.len()).max(1);
            for (i, part) in page.chunks(row_bytes).enumerate() {
                let pos = block as u64 * page.len() as u64 + (i * row_bytes) as u64;
                let row = (pos / row_bytes as u64) as i64;
                let offset = (pos % row_bytes as u64) as c_int;
                let failed = |name: &str, action: &str, (_, message): (c_int, String)| {
                    SiftError::invalid(format!(r#"sift: cannot {action} chunk {unit} of "{name}": {message}"#))
                };
                self.seek(row, true).map_err(|e| failed(&self.name, "read", e))?;
                let blob = self.blob.as_ref().ok_or_else(|| SiftError::invariant("missing writable blob"))?.borrow();
                let before = &mut old[..part.len()];
                self.transfer(blob, offset, Transfer::Read(before)).map_err(|e| failed(&self.name, "read", e))?;
                for range in crate::store::changes(before, part) {
                    self.transfer(blob, offset + range.start as c_int, Transfer::Write(&part[range]))
                        .map_err(|e| failed(&self.name, "write", e))?;
                }
            }
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct Flush<'c> {
    schema: *const c_char,
    name: *const c_char,
    pages: *const DirtyPage<'c>,
    count: usize,
    chunk_bytes: u32,
}

#[unsafe(no_mangle)]
pub extern "C" fn sq_flush(
    api: &api::sqlite3_api_routines,
    db: &api::sqlite3,
    call: &Flush<'_>,
    failure: &mut Failure,
) {
    // SAFETY: SqFlush borrows terminated names and the dirty pages held by the cache for this call.
    let (schema, name, pages) = unsafe { (text_at(call.schema), text_at(call.name), slice_at(call.pages, call.count)) };
    let writer = Connection::require(api, db).and_then(|db| ChunkBlobs::new(db, &schema, &name));
    failure.of(writer.and_then(|mut rows| rows.flush(pages, call.chunk_bytes as usize)));
}
