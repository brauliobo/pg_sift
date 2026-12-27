//! Live C-ABI cutover for `src/col/f1/amscan/*` (9 C files).

use ::core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CItemPointerData;

use sift_abi::{HostMemCtx, HostRel};

use crate::abi::ws::SiftColVecC;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::scan::{SIFT_GORD_PIN_MAX, SiftCGOrdCutsC};
use crate::table::col::api::SiftColDef;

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

// Verified offsets into `SiftCGOrdBuf` (24,936 bytes)
pub const GBUF_SIZE: usize = 24936;
pub const GBUF_OFF_AT: usize = 0;
pub const GBUF_OFF_CM: usize = 4;
pub const GBUF_OFF_AFROM: usize = 8;
pub const GBUF_OFF_AN: usize = 12;
pub const GBUF_OFF_DESC: usize = 16;
pub const GBUF_OFF_ROWS: usize = 20;
pub const GBUF_OFF_KFROM: usize = 24;
pub const GBUF_OFF_KN: usize = 28;
pub const GBUF_OFF_STORED: usize = 32;
pub const GBUF_OFF_COMPACT: usize = 33;
pub const GBUF_OFF_KEY: usize = 40;
pub const GBUF_OFF_ADDR: usize = 8296;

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
    pub buf: *mut c_void,
    pub str_buf: [u8; SIFT_CGORD_STR_MAX],
}

/// C-ABI mirror of `SiftOrdMerge` (440 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftOrdMergeC {
    pub src: *mut crate::abi::src::SiftColSourceC,
    pub leaf: c_int,
    pub desc: bool,
    pub nulls_first: bool,
    pub grouped: c_int,
    pub bounded: bool,
    pub nin: u32,
    pub iin: u32,
    pub in_arr: *mut i64,
    pub far: i64,
    pub head: u32,
    pub ncur: c_int,
    pub cur: *mut *mut OrdMergeCurC,
    pub started: bool,
    pub prev: *mut OrdMergeCurC,
    pub runner: *mut OrdMergeCurC,
    pub tree: *mut c_int,
    pub ends: bool,
    pub gm: bool,
    pub short_: bool,
    pub cxt: *mut HostMemCtx,
    pub pend: *mut SiftOrdPendC,
    pub npend: u32,
    pub cpend: u32,
    pub last_set: bool,
    pub repeat: bool,
    pub last_cls: c_int,
    pub last_key: i64,
    pub last_tid: u64,
    pub collid: u32,
    pub last_len: u32,
    pub last_str: [u8; SIFT_CGORD_STR_MAX],
    pub release: [u8; 24],
}

/// C-ABI mirror of `ColScanOpaque` (3,376 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColScanOpaqueC {
    pub hdr_ops: *const c_void,
    pub cxt: *mut HostMemCtx,
    pub batch: *mut HostMemCtx,
    pub scx: *mut HostMemCtx,
    pub heap: *mut HostRel,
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

#[inline]
pub fn key_to_tid_d(k: u64) -> CItemPointerData {
    let blk = (k >> 16) as u32;
    CItemPointerData {
        bi_hi: (blk >> 16) as u16,
        bi_lo: (blk & 0xFFFF) as u16,
        ip_posid: (k & 0xFFFF) as u16,
    }
}

#[inline]
pub fn tid_to_key_d(tid: &CItemPointerData) -> u64 {
    let blk = ((tid.bi_hi as u64) << 16) | (tid.bi_lo as u64);
    (blk << 16) | (tid.ip_posid as u64)
}

pub(crate) use crate::amscan::pg::ambeginscan_pg_try;
pub(crate) use crate::amscan::pg::amendscan_finish_pg_try;
pub(crate) use crate::amscan::pg::amrescan_copy_keys;
pub(crate) use crate::amscan::pg::cgord_str_order_try;
pub(crate) use crate::amscan::pg::fetch_end_pg;
pub(crate) use crate::amscan::pg::gbuf_register;
pub(crate) use crate::amscan::pg::gdead_stat_add;
pub(crate) use crate::amscan::pg::noskip_enabled;
pub(crate) use crate::amscan::pg::ord_check_open_pg_try;
pub(crate) use crate::amscan::pg::ord_fill_pg;
pub(crate) use crate::amscan::pg::ord_heap_key_pg_try;
pub(crate) use crate::amscan::pg::ord_index_rel;
pub(crate) use crate::amscan::pg::ord_open_heap_first_pg_try;
pub(crate) use crate::amscan::pg::ord_pair_key_pg_try;
pub(crate) use crate::amscan::pg::ord_snapshot;
pub(crate) use crate::amscan::pg::ord_sort_begin_pg_try;
pub(crate) use crate::amscan::pg::ord_sort_end_pg;
pub(crate) use crate::amscan::pg::ord_sort_next_pg_try;
pub(crate) use crate::amscan::pg::ord_sort_perform_pg_try;
pub(crate) use crate::amscan::pg::ord_sort_put_pg_try;
pub(crate) use crate::amscan::pg::ord_spill_visit;
pub(crate) use crate::amscan::pg::ord_tuples_pg_try;
pub(crate) use crate::amscan::pg::ord_want_itup;
pub(crate) use crate::amscan::pg::ord_work_mem_kb;
pub(crate) use crate::amscan::pg::ordm_register_release_try;
pub(crate) use crate::amscan::pg::scan_opaque;
pub(crate) use pg_ord_hooks::scan_init_pg;
pub(crate) use pg_scan_itup::{
    amcanreturn_pg_try, emit_tuple_pg_try, fill_batch_itup_pg_try, returns_str_pg,
    scan_begin_pg_try, tbm_add_tuples_try, tomb_hides_pg_try,
};
