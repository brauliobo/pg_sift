use core::ffi::c_void;
use sift_abi::bytes::word_at_le;
use sift_host::SiftError;
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{PgMcxtGuard, guard};
use sift_pg_base::sys::pg::{
    BYTEAOID, ByteaLessOperator, DatumGetPointer, InvalidOid, TUPLESORT_NONE, Tuplesortstate, VARDATA_ANY,
    VARSIZE_ANY_EXHDR, tuplesort_begin_datum, tuplesort_end, tuplesort_getdatum, tuplesort_performsort,
    tuplesort_putdatum,
};
/// What stands before a row in its record: the header of the value with 4 unused bytes, the hash and the number
/// of the row. The last two have their highest byte first, so that the bytes sort like the numbers.
const HEAD_WORDS: usize = 3;
const HEAD: usize = HEAD_WORDS * size_of::<u64>();
const VALUE_HEADER: usize = 4;
/// Rows in the order of the hashes of their keys. Rows with the same hash stay in the order they came in.
#[derive(Debug)]
pub struct SpillKeySort {
    state: *mut Tuplesortstate,
    record: Vec<u64>,
    rows: u64,
    /// The hash and the bytes of the row that `next` returned last. The sort keeps them until it is asked again.
    last: Option<(u64, *const [u8])>,
    again: bool,
}
impl SpillKeySort {
    /// # Safety
    /// The current memory context after `switch(cx)` must be live, and stay so for as long as the value is used. What
    /// a value that is not ended still holds goes away with `cx`.
    pub unsafe fn begin(cx: *mut sift_abi::HostMemCtx, work_kb: i32) -> Result<Self, SiftError> {
        // SAFETY: `cx` is live, and the operator orders values of this type.
        let state = unsafe {
            let _in = PgMcxtGuard::switch(cx);
            guard(|| {
                let order = (BYTEAOID, ByteaLessOperator, InvalidOid);
                let none = core::ptr::null_mut();
                tuplesort_begin_datum(order.0, order.1, order.2, false, work_kb, none, TUPLESORT_NONE as i32)
            })?
        };
        Ok(Self { state, record: Vec::new(), rows: 0, last: None, again: false })
    }
    pub fn put(&mut self, hash: u64, row: &[u8]) -> Result<(), SiftError> {
        let len = HEAD + row.len();
        if len > MAX_ALLOC_SIZE {
            return Err(SiftError::limit(
                format!("a spilled row of {len} bytes is over 1 GB"),
                "Use shorter or fewer key and value columns.",
            ));
        }
        self.record.clear();
        self.record.extend([(len as u64) << 2, hash.to_be(), self.rows.to_be()]);
        self.record.extend(row.chunks(size_of::<u64>()).map(word_at_le));
        self.rows += 1;
        let (state, record) = (self.state, self.record.as_ptr().expose_provenance());
        // SAFETY: the sort is open, and the record is a value with a header of 4 bytes, which the sort copies.
        Ok(guard(|| unsafe { tuplesort_putdatum(state, record, false) })?)
    }
    /// Sorts. All rows are there.
    pub fn sort(&mut self) -> Result<(), SiftError> {
        self.record = Vec::new();
        let state = self.state;
        // SAFETY: the sort is open. Sorting it a second time is an error of PostgreSQL.
        Ok(guard(|| unsafe { tuplesort_performsort(state) })?)
    }
    /// The hash and the bytes of the next row.
    pub fn next(&mut self) -> Result<Option<(u64, &[u8])>, SiftError> {
        if !core::mem::take(&mut self.again) {
            self.last = None;
            self.last = self.fetch()?;
        }
        // SAFETY: the sort keeps the row until `fetch` runs again, which needs `&mut self`.
        Ok(self.last.map(|(hash, row)| (hash, unsafe { &*row })))
    }
    /// Lets `next` return its last row again.
    pub fn unread(&mut self) {
        self.again = true;
    }
    /// Whether `next` has said that there are no more rows.
    pub fn is_done(&self) -> bool {
        self.last.is_none()
    }
    fn fetch(&mut self) -> Result<Option<(u64, *const [u8])>, SiftError> {
        let (state, mut value, mut is_null) = (self.state, 0, false);
        // SAFETY: the sort is open. Reading it before it is sorted is an error of PostgreSQL.
        let more = guard(|| unsafe {
            tuplesort_getdatum(state, true, false, &mut value, &mut is_null, core::ptr::null_mut())
        })?;
        if !more {
            return Ok(None);
        }
        // SAFETY: the value is a record of `put`.
        let record = unsafe {
            let value = DatumGetPointer::<c_void>(value).cast_const();
            opt_slice(VARDATA_ANY(value).cast::<u8>(), VARSIZE_ANY_EXHDR(value))
        };
        let split = record.split_at_checked(HEAD - VALUE_HEADER);
        let (head, row) = split.ok_or_else(|| SiftError::invariant("a sorted row has no head"))?;
        Ok(Some((word_at_le(&head[VALUE_HEADER..]).swap_bytes(), row)))
    }
    pub fn end(self) -> Result<(), SiftError> {
        // SAFETY: the sort is open, and is not used after this.
        Ok(guard(|| unsafe { tuplesort_end(self.state) })?)
    }
}
