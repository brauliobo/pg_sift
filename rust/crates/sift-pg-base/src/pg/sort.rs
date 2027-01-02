use core::ffi::c_int;
use core::ptr;

use sift_host::SiftError;
use sift_pg_sys::pg;

use super::{McxtOps, McxtRef, PgError, PgMemCtx, guard};
use crate::guard::opt_slice;

const _: () = assert!(cfg!(target_endian = "little"));
const SORT_VARLENA_HEADER: usize = size_of::<u32>();

/// Sorts byte strings by a list of numbers, in memory or in temporary files. NULL comes last.
#[derive(Debug)]
pub struct RowSorter<'p> {
    state: *mut pg::Tuplesortstate,
    put: *mut pg::TupleTableSlot,
    get: *mut pg::TupleTableSlot,
    descriptor: pg::TupleDesc,
    keys: usize,
    work_kb: c_int,
    row: Vec<u8>,
    cx: PgMemCtx<'p>,
}

impl<'p> RowSorter<'p> {
    /// A sort by `keys` numbers that uses about `work_kb` of memory.
    pub fn new(parent: McxtRef<'p>, keys: usize, work_kb: c_int) -> Result<Self, PgError> {
        let cx = PgMemCtx::growing(parent, c"sift row sort")?;
        let (descriptor, put, get) = cx.mcxt().switch(|| {
            guard(|| {
                // SAFETY: the descriptor has a column for each key and one for the row.
                unsafe {
                    let descriptor = pg::tuple_desc(keys as c_int + 1, |descriptor| {
                        for key in 1..=keys as i16 {
                            pg::TupleDescInitEntry(descriptor, key, c"k".as_ptr(), pg::INT8OID, -1, 0);
                        }
                        pg::TupleDescInitEntry(descriptor, keys as i16 + 1, c"row".as_ptr(), pg::BYTEAOID, -1, 0);
                    });
                    let slot = |kind| pg::MakeSingleTupleTableSlot(descriptor, kind);
                    (descriptor, slot(&raw const pg::TTSOpsVirtual), slot(&raw const pg::TTSOpsMinimalTuple))
                }
            })
        })?;
        Ok(Self { state: ptr::null_mut(), put, get, descriptor, keys, work_kb, row: Vec::new(), cx })
    }

    /// Starts to take rows. Those of an earlier sort are gone.
    pub fn start(&mut self) -> Result<(), PgError> {
        self.stop()?;
        let mut columns: Vec<i16> = (1..=self.keys as i16).collect();
        let mut operators = vec![pg::Int8LessOperator; self.keys];
        let mut collations = vec![pg::InvalidOid; self.keys];
        let mut nulls_first = vec![false; self.keys];
        let (descriptor, keys, work_kb) = (self.descriptor, self.keys as c_int, self.work_kb);
        self.state = self.cx.mcxt().switch(|| {
            // SAFETY: the lists have an entry for each key, and PostgreSQL copies them.
            guard(|| unsafe {
                pg::tuplesort_begin_heap(
                    descriptor,
                    keys,
                    columns.as_mut_ptr(),
                    operators.as_mut_ptr(),
                    collations.as_mut_ptr(),
                    nulls_first.as_mut_ptr(),
                    work_kb,
                    ptr::null_mut(),
                    0,
                )
            })
        })?;
        Ok(())
    }

    /// Ends the sort and gives back its memory and files.
    pub fn stop(&mut self) -> Result<(), PgError> {
        let state = core::mem::replace(&mut self.state, ptr::null_mut());
        if state.is_null() {
            return Ok(());
        }
        let get = self.get;
        // SAFETY: the slot lets go of the last row before the sort that holds it ends.
        guard(|| unsafe {
            clear(&mut *get);
            pg::tuplesort_end(state);
        })
    }

    fn state(&self) -> Result<*mut pg::Tuplesortstate, SiftError> {
        if self.state.is_null() {
            Err(SiftError::invariant("a row sort was used before its start"))
        } else {
            Ok(self.state)
        }
    }

    /// Adds the row that `write` appends to a buffer. Missing keys are NULL.
    pub fn put(
        &mut self,
        keys: impl IntoIterator<Item = Option<i64>>,
        write: impl FnOnce(&mut Vec<u8>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let (state, slot, last) = (self.state()?, self.put, self.keys);
        self.row.clear();
        self.row.extend_from_slice(&[0; SORT_VARLENA_HEADER]);
        write(&mut self.row)?;
        let header = varlena_header(self.row.len())?;
        self.row[..SORT_VARLENA_HEADER].copy_from_slice(&header.to_ne_bytes());
        // SAFETY: a virtual slot has room for each column. It refers to the row until the sort has copied it.
        unsafe {
            clear(&mut *slot);
            let mut keys = keys.into_iter();
            for at in 0..last {
                let key = keys.next().flatten();
                *(*slot).tts_isnull.add(at) = key.is_none();
                *(*slot).tts_values.add(at) = key.unwrap_or(0) as pg::Datum;
            }
            *(*slot).tts_isnull.add(last) = false;
            *(*slot).tts_values.add(last) = self.row.as_ptr().expose_provenance() as pg::Datum;
        }
        // SAFETY: the sort runs, and each column of the slot is set.
        Ok(guard(|| unsafe {
            pg::ExecStoreVirtualTuple(slot);
            pg::tuplesort_puttupleslot(state, slot);
        })?)
    }

    /// Sorts the rows. [`next`](Self::next) then gives them back in order.
    pub fn sort(&mut self) -> Result<(), SiftError> {
        let state = self.state()?;
        // SAFETY: the sort runs.
        Ok(guard(|| unsafe { pg::tuplesort_performsort(state) })?)
    }

    /// The next row, valid until the next call. `None` at the end, and before a start.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<&[u8]>, SiftError> {
        if self.state.is_null() {
            return Ok(None);
        }
        let (state, slot, column) = (self.state, self.get, self.keys as c_int + 1);
        let row = guard(|| {
            // SAFETY: the sort is done, and the slot has the columns of its rows.
            unsafe {
                let found = pg::tuplesort_gettupleslot(state, true, false, slot, ptr::null_mut());
                found.then(|| pg::slot_getattr(slot, column, &mut false))
            }
        })?;
        // SAFETY: the column is a bytea that is neither compressed nor stored elsewhere, in the memory of the sort.
        Ok(row
            .and_then(|row| unsafe { super::borrow::PgRef::from_raw(ptr::with_exposed_provenance::<u8>(row as usize)) })
            .map(inline_bytes))
    }

    /// The kilobytes of temporary files, or `None` when the rows fit into memory.
    #[cfg(feature = "testing")]
    pub fn spilled_kb(&self) -> Result<Option<i64>, SiftError> {
        let state = self.state()?;
        // SAFETY: the sort is done, and PostgreSQL fills the numbers.
        let stats = guard(|| unsafe {
            let mut stats = pg::TuplesortInstrumentation {
                sortMethod: pg::TuplesortMethod(0),
                spaceType: pg::TuplesortSpaceType::SORT_SPACE_TYPE_DISK,
                spaceUsed: 0,
            };
            pg::tuplesort_get_stats(state, &mut stats);
            stats
        })?;
        Ok((stats.spaceType == pg::TuplesortSpaceType::SORT_SPACE_TYPE_DISK).then_some(stats.spaceUsed))
    }
}

impl Drop for RowSorter<'_> {
    fn drop(&mut self) {
        drop(self.stop());
    }
}

fn clear(slot: &mut pg::TupleTableSlot) {
    // SAFETY: each kind of slot has this function.
    unsafe { (*slot.tts_ops).clear.unwrap_unchecked()(ptr::from_mut(slot)) };
}

fn varlena_header(len: usize) -> Result<u32, SiftError> {
    if len >= 1 << 30 {
        return Err(SiftError::invalid("a row to sort has more than 1 GB"));
    }
    Ok((len as u32) << 2)
}

fn inline_bytes<'a>(value: super::borrow::PgRef<'a, u8>) -> &'a [u8] {
    let value = value.as_ptr().cast_const();
    // SAFETY: the first byte says how long the header is, and the header how long the value is.
    unsafe {
        let (header, len) = match *value {
            short if short & 1 != 0 => (1, usize::from(short >> 1)),
            _ => (SORT_VARLENA_HEADER, (value.cast::<u32>().read_unaligned() >> 2) as usize),
        };
        opt_slice(value.add(header), len - header)
    }
}

pub fn tuplesort_end(sort: core::ptr::NonNull<pg::Tuplesortstate>) -> Result<(), SiftError> {
    // SAFETY: `sort` is a live `Tuplesortstate`.
    unsafe { super::pg_try_call(|| pg::tuplesort_end(sort.as_ptr())) }
}

pub fn tuplesort_performsort(sort: &mut pg::Tuplesortstate) -> Result<(), SiftError> {
    // SAFETY: `sort` is a live `Tuplesortstate`.
    unsafe { super::pg_try_call(|| pg::tuplesort_performsort(sort)) }
}
