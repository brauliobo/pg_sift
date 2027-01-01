use crate::host::unwrap_or_raise;
use crate::index_access::check_interrupts;
use crate::index_access::host::system::bm25a_max_alloc_size;
use crate::index_access::sqlstate::PROGRAM_LIMIT_EXCEEDED;
use crate::index_access::stored::payload;
use crate::planner_maintenance::pg_syms::{BYTEA_LESS_OP, BYTEAOID};
use core::ptr;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, PgVec, guard};
use sift_pg_base::sys::pg::{self, Tuplesortstate};

const RECORD_HEADER: usize = size_of::<u32>();

/// How often a sort is read.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Reads {
    Once,
    Again,
    /// Only the first ones, which need less memory.
    First(i64),
}

/// Records in the order of their bytes, on disk when they need more than the memory of the sort.
#[derive(Debug)]
pub(crate) struct ByteSort<'a> {
    sort: ptr::NonNull<Tuplesortstate>,
    record: PgVec<'a, u8>,
}

#[derive(Debug)]
pub(crate) struct SortedBytes<'a>(ByteSort<'a>);

#[derive(Clone, Copy, Debug)]
pub(crate) struct SortSpace {
    pub kb: u64,
    pub on_disk: bool,
    pub quick: bool,
}

impl<'a> ByteSort<'a> {
    pub(crate) fn begin(memory_kb: i32, reads: Reads, cx: McxtRef<'a>) -> Result<Self, PgError> {
        let options = match reads {
            Reads::Once => 0,
            Reads::Again => pg::TUPLESORT_RANDOMACCESS,
            Reads::First(_) => pg::TUPLESORT_ALLOWBOUNDED,
        };
        let sort = cx.switch(|| {
            // SAFETY: the operator sorts the type, and the sort lives in the context that is current.
            guard(|| unsafe {
                let coordinate = ptr::null_mut();
                let sort = pg::tuplesort_begin_datum(BYTEAOID, BYTEA_LESS_OP, 0, false, memory_kb, coordinate, options);
                if let Reads::First(count) = reads {
                    pg::tuplesort_set_bound(sort, count);
                }
                sort
            })
        })?;
        let sort = ptr::NonNull::new(sort).ok_or_else(|| sift_host::SiftError::invariant("missing byte sort"))?;
        Ok(Self { sort, record: PgVec::new_in(cx) })
    }

    pub(crate) fn put(&mut self, bytes: &[u8]) -> Result<(), PgError> {
        let size = RECORD_HEADER + bytes.len();
        if size > bm25a_max_alloc_size() {
            return Err(PgError::new(
                PROGRAM_LIMIT_EXCEEDED,
                format!("a record of {} kB is too large to sort", size / 1024),
            ));
        }
        self.record.clear();
        self.record.extend_from_slice(&((size as u32) << 2).to_ne_bytes())?;
        self.record.extend_from_slice(bytes)?;
        let record = pg::PointerGetDatum(self.record.as_ptr());
        // SAFETY: the sort copies the value, which starts at the start of an aligned chunk.
        guard(|| unsafe { pg::tuplesort_putdatum(self.sort.as_ptr(), record, false) })
    }

    pub(crate) fn finish(self) -> Result<SortedBytes<'a>, PgError> {
        // SAFETY: this value owns the sort, which has not been performed yet.
        guard(|| unsafe { pg::tuplesort_performsort(self.sort.as_ptr()) })?;
        Ok(SortedBytes(self))
    }
}

impl Drop for ByteSort<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the sort, whose context is still live.
        unsafe { pg::tuplesort_end(self.sort.as_ptr()) };
    }
}

impl SortedBytes<'_> {
    /// The next record, which lives until the sort moves.
    ///
    /// # Safety
    /// The sort must be performed, must hold bytea values and must not move for `'d`. Can raise an error.
    unsafe fn next_record<'d>(&mut self) -> Option<&'d [u8]> {
        let (mut value, mut null) = (0, false);
        // SAFETY: the caller upholds the contract, and `ByteSort` puts only plain bytea values.
        unsafe {
            pg::tuplesort_getdatum(self.0.sort.as_ptr(), true, false, &raw mut value, &raw mut null, ptr::null_mut())
                .then(|| payload(&*pg::DatumGetPointer(value)))
        }
    }

    pub(crate) fn next(&mut self) -> Result<Option<&[u8]>, PgError> {
        self.next_where(|_| true)
    }

    /// The next record that `wanted` accepts.
    pub(crate) fn next_where(&mut self, mut wanted: impl FnMut(&[u8]) -> bool) -> Result<Option<&[u8]>, PgError> {
        // SAFETY: the result borrows this value, so the sort cannot move under it.
        guard(|| unsafe {
            loop {
                match self.next_record() {
                    Some(record) if !wanted(record) => {}
                    found => return found,
                }
            }
        })
    }

    /// Shows the next records to `visit` until it returns false. They stay the next ones.
    /// Needs [`Reads::Again`].
    pub(crate) fn peek(&mut self, mut visit: impl FnMut(&[u8]) -> bool) -> Result<(), PgError> {
        // SAFETY: no record of the sort is borrowed.
        guard(|| unsafe {
            pg::tuplesort_markpos(self.0.sort.as_ptr());
            while self.next_record().is_some_and(&mut visit) {}
            pg::tuplesort_restorepos(self.0.sort.as_ptr());
        })
    }

    /// Passes the next `limit` records to `visit`, which can raise an error.
    pub(crate) fn visit(&mut self, limit: usize, mut visit: impl FnMut(&[u8])) -> Result<(), PgError> {
        // SAFETY: no record of the sort is borrowed.
        guard(|| unsafe {
            for _ in 0..limit {
                unwrap_or_raise(check_interrupts());
                let Some(record) = self.next_record() else { break };
                visit(record);
            }
        })
    }

    /// Makes the first record the next one again. Needs [`Reads::Again`].
    pub(crate) fn rewind(&mut self) -> Result<(), PgError> {
        // SAFETY: no record of the sort is borrowed.
        guard(|| unsafe { pg::tuplesort_rescan(self.0.sort.as_ptr()) })
    }

    pub(crate) fn space(&self) -> SortSpace {
        let mut stats = pg::TuplesortInstrumentation {
            sortMethod: pg::TuplesortMethod::SORT_TYPE_STILL_IN_PROGRESS,
            spaceType: pg::TuplesortSpaceType::SORT_SPACE_TYPE_MEMORY,
            spaceUsed: 0,
        };
        // SAFETY: the sort has been performed, and the call fills every field.
        unsafe { pg::tuplesort_get_stats(self.0.sort.as_ptr(), &raw mut stats) };
        SortSpace {
            kb: stats.spaceUsed as u64,
            on_disk: stats.spaceType == pg::TuplesortSpaceType::SORT_SPACE_TYPE_DISK,
            quick: stats.sortMethod == pg::TuplesortMethod::SORT_TYPE_QUICKSORT,
        }
    }
}
