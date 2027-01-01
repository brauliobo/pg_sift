use crate::pg::NodeOpt;
use crate::plan::host::snapshot;
use core::ptr::{self, NonNull};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot, tuplesort_performsort, tuplesort_puttupleslot,
};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::Tuplesortstate;

/// A sort of `(k, ts)` rows in the memory of the query, until `end`.
#[derive(Debug)]
pub(super) struct PairSort(NonNull<Tuplesortstate>);

impl PairSort {
    pub fn begin(desc: NodeOpt<'_>, columns: [i16; 2], operators: [u32; 2]) -> Result<Self, SiftError> {
        let (collations, nulls_first) = ([0u32; 2], [false; 2]);
        let work_mem = snapshot::planner_settings().work_mem as i32;
        // SAFETY: the sort copies the two-element arrays, and `desc` describes its rows.
        let state = unsafe {
            pg_try_call(|| {
                tuplesort_begin_heap(
                    desc.as_ptr().cast(),
                    2,
                    columns.as_ptr().cast_mut(),
                    operators.as_ptr().cast_mut(),
                    collations.as_ptr().cast_mut(),
                    nulls_first.as_ptr().cast_mut(),
                    work_mem,
                    ptr::null_mut(),
                    0,
                )
            })
        }?;
        NonNull::new(state.cast()).map(Self).ok_or_else(|| SiftError::invariant("PostgreSQL began no sort"))
    }

    pub fn put(&self, slot: NodeOpt<'_>) -> Result<(), SiftError> {
        let slot = slot.as_ptr();
        // SAFETY: the sort and the slot are live.
        unsafe { pg_try_call(|| tuplesort_puttupleslot(self.0.as_ptr().cast(), slot.cast())) }
    }

    pub fn perform(&self) -> Result<(), SiftError> {
        // SAFETY: the sort is live.
        unsafe { pg_try_call(|| tuplesort_performsort(self.0.as_ptr().cast())) }
    }

    /// Reads the next row into `slot`.
    pub fn next(&self, slot: NodeOpt<'_>) -> Result<bool, SiftError> {
        let (sort, slot) = (self.0.as_ptr().cast(), slot.as_ptr());
        // SAFETY: the sort and the slot are live.
        unsafe { pg_try_call(|| tuplesort_gettupleslot(sort, true, false, slot.cast(), ptr::null_mut())) }
    }

    pub fn end(self) -> Result<(), SiftError> {
        // SAFETY: the sort is live, and its owner forgets it after this call.
        unsafe { pg_try_call(|| tuplesort_end(self.0.as_ptr().cast())) }
    }
}
