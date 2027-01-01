use crate::abi::ws::SiftColVecC;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::scan::SIFT_GORD_PIN_MAX;
use crate::table::col::api::SiftColDef;
use ::core::ffi::c_char;
use ::core::ffi::c_int;
use ::core::ffi::c_void;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
pub mod core;
pub mod cost_ranges;
pub(crate) mod ord_merge;
pub mod ordered;
pub mod pg;
pub mod pg_cost_paths;
pub mod pg_ord_hooks;
pub mod pg_scan_itup;
pub(crate) mod plan_view;
pub use crate::consts::SIFT_CGORD_STR_MAX;
pub const GORD_TREE_MIN: c_int = 4;
pub use crate::consts::INDEX_MAX_KEYS;
pub const COL_LAZY_FIRST: u32 = 16;
pub const COL_LAZY_MAX: u32 = 512;
pub use crate::consts::SIFT_GORD_EXACT;
pub const SIFT_GORD_CHECK: c_int = 0;
pub const SIFT_GORD_DEAD: c_int = -1;
pub const SIFT_GORD_UNKNOWN: c_int = -2;
pub const GBUF_SIZE: usize = ::core::mem::size_of::<crate::seg::SiftCGOrdBufC>();
/// C-ABI mirror of `SiftOrdBound` (264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftOrdBoundC {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub slo: *const c_char,
    pub shi: *const c_char,
    pub slolen: u32,
    pub shilen: u32,
    pub slo_excl: bool,
    pub shi_excl: bool,
    pub npin: c_int,
    pub pinleaf: [c_int; SIFT_GORD_PIN_MAX],
    pub pinval: [i64; SIFT_GORD_PIN_MAX],
    pub nin: u32,
    pub in_arr: *const i64,
}
sift_pg_base::from_zeros!(SiftOrdBoundC);
/// C-ABI mirror of `ColScanOpaque` (3,376 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct ColScanOpaqueC {
    pub hdr_ops: *const c_void,
    pub cxt: *mut HostMemCtx,
    pub batch: *mut HostMemCtx,
    pub scx: *mut HostMemCtx,
    heap: *mut HostRel,
    pub dirty_rows: i64,
    pub src: *mut crate::abi::src::SiftColSourceC,
    pub ssnap: *mut sift_abi::HostSnap,
    pub sflags: u32,
    pub preds: *mut SiftColPredC,
    pub keys: SiftKeyRangeC,
    pub npreds: c_int,
    pub started: bool,
    pub unsat: bool,
    pub recheck: bool,
    pub first: *mut c_int,
    pub natts: c_int,
    pub defs: *mut SiftColDef,
    pub n: u32,
    pub pos: u32,
    pub cap: u32,
    pub tids: *mut CItemPointerData,
    pub dtids: *mut CItemPointerData,
    pub ndtids: u32,
    pub ltids: *mut CItemPointerData,
    pub nlazy: u32,
    pub vals: *mut usize,
    pub nulls: *mut bool,
    pub itup: *mut c_void,
    pub project: bool,
    pub want: *mut c_void,
    pub ordered: bool,
    pub ordpair: bool,
    pub fetch: *mut c_void,
    pub slot: *mut sift_abi::HostSlot,
    pub fast: c_int,
    pub ftup: *mut c_void,
    pub nfast: c_int,
    pub fatt: [c_int; INDEX_MAX_KEYS],
    pub foff: [u16; INDEX_MAX_KEYS],
    pub fvec: [SiftColVecC; INDEX_MAX_KEYS],
    pub funit: bool,
    pub(crate) ord: Option<::core::ptr::NonNull<ordered::OrdScan>>,
    pub log: *mut sift_abi::HostF1Log,
}
impl ColScanOpaqueC {
    fn open_heap(&mut self, oid: u32) -> Result<(), sift_host::SiftError> {
        use sift_pg_base::pg::{LockMode, OpenRel, TableRel};
        if self.heap.is_null() {
            self.heap = OpenRel::<TableRel>::open(oid, LockMode::ACCESS_SHARE)?.into_raw();
        }
        Ok(())
    }

    fn heap(&self) -> Result<&HostRel, sift_host::SiftError> {
        // SAFETY: only open_heap sets this field, and close_heap consumes the open.
        unsafe { self.heap.as_ref() }.ok_or_else(|| sift_host::SiftError::invariant("scan heap is not open"))
    }

    fn close_heap(&mut self) {
        let raw = ::core::mem::replace(&mut self.heap, ::core::ptr::null_mut());
        // SAFETY: the scan owns this open and keeps its lock until transaction end.
        drop(unsafe { sift_pg_base::pg::OpenRel::from_open(raw) });
    }
}

#[inline]
pub fn key_to_tid_d(k: u64) -> CItemPointerData {
    let blk = (k >> 16) as u32;
    CItemPointerData { bi_hi: (blk >> 16) as u16, bi_lo: (blk & 0xFFFF) as u16, ip_posid: (k & 0xFFFF) as u16 }
}
#[inline]
pub fn tid_to_key_d(tid: &CItemPointerData) -> u64 {
    let blk = ((tid.bi_hi as u64) << 16) | (tid.bi_lo as u64);
    (blk << 16) | (tid.ip_posid as u64)
}
pub(crate) use crate::amscan::pg::{
    amendscan_finish_pg_try, amrescan_copy_keys, fetch_end_pg, gbuf_register, gdead_stat_add, noskip_enabled,
    ord_check_open_pg_try, ord_index_rel, ord_open_heap_first_pg_try, ord_snapshot, ord_spill_visit, ord_want_itup,
    ord_work_mem_kb,
};
pub(crate) use pg_ord_hooks::scan_init_pg;
pub(crate) use pg_scan_itup::{
    amcanreturn_pg_try, emit_tuple_pg_try, fill_batch_itup_pg_try, returns_str_pg, scan_begin_pg_try,
    tbm_add_tuples_try, tomb_hides_pg_try,
};
