//! An equality probe of one of the indexes of a scope union.
use crate::pg::NodeOpt;
use crate::plan::host::client::struct_size;
use crate::plan::host::externs::{ScanKeyInit, index_getnext_slot, index_rescan};
use crate::plan::host::fields::SZ_SCANKEYDATA;
use crate::plan::host::inlines;
use core::ptr;
use sift_abi::{HostSnap, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{ExecDropSingleTupleTableSlot, index_endscan, table_slot_create};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::pg_try_call;

const BT_EQUAL_STRATEGY: u16 = 3;
const FORWARD: core::ffi::c_int = 1;

#[derive(Clone, Copy, Debug)]
pub(crate) struct EqKey {
    pub column: i16,
    pub eq_proc: u32,
    pub value: u64,
}

/// A started index scan and the slot that receives its rows, until `close`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IndexProbe {
    scan: *mut PgNode,
    slot: *mut PgNode,
}

impl IndexProbe {
    pub fn open(
        heap: &sift_abi::HostRel,
        index: &sift_abi::HostRel,
        keys: &[EqKey],
        snapshot: Option<&HostSnap>,
    ) -> Result<Self, SiftError> {
        let (size, nkeys) = (struct_size(SZ_SCANKEYDATA) as usize, keys.len() as i64);
        let mut scan_keys = [0u64; 32];
        // SAFETY: the buffer holds the two scan keys that a probe has at most.
        unsafe {
            pg_try_call(|| {
                for (at, key) in keys.iter().enumerate() {
                    let slot = scan_keys.as_mut_ptr().byte_add(at * size);
                    ScanKeyInit(slot.cast(), key.column, BT_EQUAL_STRATEGY, key.eq_proc, key.value);
                }
            })
        }?;
        let scan = inlines::sift_index_beginscan(
            heap.as_ptr().cast(),
            index.as_ptr().cast(),
            snapshot.map_or(ptr::null_mut(), HostSnap::as_ptr),
            nkeys,
        )?;
        // SAFETY: the scan was just begun on the open relations, with `nkeys` keys.
        let slot = unsafe {
            pg_try_call(|| {
                index_rescan(scan.cast(), scan_keys.as_mut_ptr().cast(), nkeys as i32, ptr::null_mut(), 0);
                table_slot_create(heap.as_ptr().cast(), ptr::null_mut()).cast()
            })
        }?;
        Ok(Self { scan, slot })
    }

    /// Reads the next row into the slot.
    pub fn next(self) -> Result<bool, SiftError> {
        // SAFETY: the scan and the slot are live until `close`.
        unsafe { pg_try_call(|| index_getnext_slot(self.scan.cast(), FORWARD, self.slot.cast())) }
    }

    pub fn slot<'a>(self) -> NodeOpt<'a> {
        // SAFETY: the slot lives until `close`.
        unsafe { PgRef::from_raw(self.slot) }
    }

    pub fn close(self) -> Result<(), SiftError> {
        // SAFETY: the scan and the slot are live, and the owner forgets them after this call.
        unsafe {
            pg_try_call(|| {
                ExecDropSingleTupleTableSlot(self.slot.cast());
                index_endscan(self.scan.cast());
            })
        }
    }
}
