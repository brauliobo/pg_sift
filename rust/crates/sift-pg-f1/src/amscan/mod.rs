use crate::abi::ws::SiftColVecC;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::scan::{SIFT_GORD_PIN_MAX, SiftCGOrdCutsC};
use crate::table::col::api::SiftColDef;
use ::core::ffi::c_char;
use ::core::ffi::c_int;
use ::core::ffi::c_void;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
pub mod core;
pub mod cost_ranges;
pub mod ord_merge;
pub mod ord_merge_cut_group;
pub mod ordered;
pub mod pg;
pub mod pg_cost_paths;
pub mod pg_ord_hooks;
pub mod pg_scan_itup;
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
/// C-ABI mirror of `SiftOrdPend` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftOrdPendC {
    pub tid: u64,
    pub key: i64,
    pub check: bool,
    pub cur: c_int,
}
/// C-ABI mirror of `OrdMergeCur` (416 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct OrdMergeCurC {
    pub src: c_int,
    pub slot: c_int,
    pub entries: u32,
    pub values: u32,
    pub vs: u32,
    pub ve: u32,
    pub rvs: u32,
    pub rve: u32,
    pub ns: u32,
    pub ne: u32,
    pub sk: u32,
    pub region: c_int,
    pub pos: u32,
    pub end: u32,
    pub gs: u32,
    pub ge: u32,
    pub ends: bool,
    pub lazy: bool,
    pub gm: bool,
    pub gnull: bool,
    pub ngrp: u32,
    pub gnext: u32,
    pub gskip: u32,
    pub gval: i64,
    pub cuts: SiftCGOrdCutsC,
    pub have: bool,
    pub cls: c_int,
    pub k: i64,
    pub tid: u64,
    pub slen: u32,
    pub skey: i64,
    pub clean: i8,
    pub buf: *mut u8,
    pub str_buf: [u8; SIFT_CGORD_STR_MAX],
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct OrdMerge {
    src: *mut crate::abi::src::SiftColSourceC,
    leaf: c_int,
    desc: bool,
    nulls_first: bool,
    grouped: c_int,
    bounded: bool,
    nin: u32,
    iin: u32,
    in_arr: *mut i64,
    far: i64,
    head: u32,
    ncur: c_int,
    cur: *mut *mut OrdMergeCurC,
    started: bool,
    prev: *mut OrdMergeCurC,
    runner: *mut OrdMergeCurC,
    tree: *mut c_int,
    ends: bool,
    gm: bool,
    short_: bool,
    cxt: *mut HostMemCtx,
    pend: *mut SiftOrdPendC,
    npend: u32,
    cpend: u32,
    last_set: bool,
    repeat: bool,
    last_cls: c_int,
    last_key: i64,
    last_tid: u64,
    collid: u32,
    last_len: u32,
    last_str: [u8; SIFT_CGORD_STR_MAX],
}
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
    pub ord: *mut c_void,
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
    ord_check_open_pg_try, ord_fill_pg, ord_heap_key_pg_try, ord_index_rel, ord_open_heap_first_pg_try,
    ord_pair_key_pg_try, ord_snapshot, ord_sort_begin_pg_try, ord_sort_end_pg, ord_sort_next_pg_try,
    ord_sort_perform_pg_try, ord_sort_put_pg_try, ord_spill_visit, ord_tuples_pg_try, ord_want_itup, ord_work_mem_kb,
};
pub(crate) use pg_ord_hooks::scan_init_pg;
pub(crate) use pg_scan_itup::{
    amcanreturn_pg_try, emit_tuple_pg_try, fill_batch_itup_pg_try, returns_str_pg, scan_begin_pg_try,
    tbm_add_tuples_try, tomb_hides_pg_try,
};
