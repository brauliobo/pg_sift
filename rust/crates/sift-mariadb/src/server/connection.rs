use core::ffi::{c_char, c_uint, c_ulong};
use core::marker::PhantomData;
use core::ptr::NonNull;

use sift_host::SiftError;

use super::abi::{Mysql, MysqlRes, SqlService, sql_service_handler};
use super::process::text;

fn service() -> &'static SqlService {
    // SAFETY: the server fills this table before it loads a library and never changes it.
    unsafe { &sql_service_handler }
}

/// A connection to the server this library runs in, as the server itself: no user, no network, no current database.
#[derive(Debug)]
pub struct Connection(NonNull<Mysql>);

impl Connection {
    pub fn open() -> Result<Self, SiftError> {
        let refused = || SiftError::invalid("sift: could not open a local connection to the server");
        // SAFETY: a null argument asks for a new handle, which `Self` closes.
        let handle = Self(NonNull::new(unsafe { (service().init)(core::ptr::null_mut()) }).ok_or_else(refused)?);
        // SAFETY: the handle is new and not connected.
        if unsafe { (service().real_connect_local)(handle.0.as_ptr()) }.is_null() {
            return Err(refused());
        }
        // SAFETY: the handle is connected; the name is NUL-terminated.
        unsafe { (service().set_character_set)(handle.0.as_ptr(), c"utf8mb4".as_ptr()) };
        Ok(handle)
    }

    /// Runs a statement and shows each of its rows as it arrives. The first error, of the statement, of `each` or of the stream, is returned.
    pub fn rows(
        &mut self,
        statement: &str,
        mut each: impl FnMut(&Row<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let mut rows = self.run(statement)?;
        while let Some(row) = rows.next() {
            each(&row)?;
        }
        drop(rows);
        // SAFETY: the handle is connected.
        if unsafe { (service().errno)(self.0.as_ptr()) } != 0 { Err(self.failure()) } else { Ok(()) }
    }

    fn run(&mut self, statement: &str) -> Result<Rows<'_>, SiftError> {
        // SAFETY: the handle is connected and has no open result, because `Rows` borrows it; the statement is as long as it says.
        let rows = unsafe {
            let failed =
                (service().real_query)(self.0.as_ptr(), statement.as_ptr().cast(), statement.len() as c_ulong) != 0;
            if failed { None } else { NonNull::new((service().use_result)(self.0.as_ptr())) }
        };
        let handle = rows.ok_or_else(|| self.failure())?;
        // SAFETY: the result is open.
        let columns = unsafe { (service().num_fields)(handle.as_ptr()) };
        Ok(Rows { handle, columns, connection: PhantomData })
    }

    fn failure(&self) -> SiftError {
        // SAFETY: the text lives until the next call with this handle.
        let text = unsafe { text((service().error)(self.0.as_ptr())) }.unwrap_or_default();
        SiftError::invalid(format!("sift: reading the table failed: {text}"))
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the handle came from `init` and is closed once.
        unsafe { (service().close)(self.0.as_ptr()) };
    }
}

struct Rows<'c> {
    handle: NonNull<MysqlRes>,
    columns: c_uint,
    connection: PhantomData<&'c mut Connection>,
}

impl Rows<'_> {
    fn next(&mut self) -> Option<Row<'_>> {
        // SAFETY: the result is open. Both arrays have one entry for each column and live until the next fetch, which needs `self`.
        unsafe {
            let values = NonNull::new((service().fetch_row)(self.handle.as_ptr()))?;
            let lengths = NonNull::new((service().fetch_lengths)(self.handle.as_ptr()))?;
            let columns = self.columns as usize;
            Some(Row {
                values: core::slice::from_raw_parts(values.as_ptr(), columns),
                lengths: core::slice::from_raw_parts(lengths.as_ptr(), columns),
            })
        }
    }
}

impl Drop for Rows<'_> {
    fn drop(&mut self) {
        // SAFETY: the result is open and freed once; the server reads what is left of it.
        unsafe { (service().free_result)(self.handle.as_ptr()) };
    }
}

/// The values of one row, valid until the next one.
#[derive(Debug)]
pub struct Row<'r> {
    values: &'r [*mut c_char],
    lengths: &'r [c_ulong],
}

impl<'r> Row<'r> {
    /// The bytes of a column; `None` for NULL or a column the statement does not have.
    pub fn bytes(&self, column: usize) -> Option<&'r [u8]> {
        let (at, len) = (*self.values.get(column)?, *self.lengths.get(column)?);
        // SAFETY: a value that is not NULL has that many bytes, which live as long as the row.
        (!at.is_null()).then(|| unsafe { core::slice::from_raw_parts(at.cast_const().cast(), len as usize) })
    }

    pub fn integer<T: core::str::FromStr>(&self, column: usize) -> Option<T> {
        core::str::from_utf8(self.bytes(column)?).ok()?.parse().ok()
    }
}
