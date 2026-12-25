//! Live C-ABI cutover for `src/col/f1/amscan/*` (9 C files).

use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CItemPointerData;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColDef;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::r3_f1_ws_ffi::abi::{SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::r3_f1_ws_ffi::scan::{SIFT_GORD_PIN_MAX, SiftCGOrdCutsC};

pub mod amscan_core;
pub mod cost_ranges;
pub mod ord_merge;
pub mod ord_merge_cut_group;
pub mod ordered;

pub const SIFT_CGORD_STR_MAX: usize = 256;
pub const GORD_TREE_MIN: c_int = 4;
pub const GORD_PEND_MAX: u32 = 1 << 20;
pub const INDEX_MAX_KEYS: usize = 32;
pub const COL_LAZY_FIRST: u32 = 16;
pub const COL_LAZY_MAX: u32 = 512;

pub const SIFT_GORD_EXACT: c_int = 1;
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
    pub src: *mut c_void,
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
    pub heap: *mut c_void,
    pub dirty_rows: i64,
    pub src: *mut c_void,
    pub ssnap: *mut c_void,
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
    pub slot: *mut c_void,
    pub fast: c_int,
    pub ftup: *mut c_void,
    pub nfast: c_int,
    pub fatt: [c_int; INDEX_MAX_KEYS],
    pub foff: [u16; INDEX_MAX_KEYS],
    pub fvec: [SiftColVecC; INDEX_MAX_KEYS],
    pub funit: bool,
    pub ord: *mut c_void,
    pub log: *mut c_void,
}

/// C-ABI mirror of `ColEstimate` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColEstimateC {
    pub ls: *const c_void,
    pub z: *const c_void,
    pub first: [c_int; INDEX_MAX_KEYS + 1],
    pub nleaves: c_int,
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

#[allow(dead_code)]
unsafe extern "C" {
    // ord_merge / ord_merge_buf / ord_merge_cut
    pub fn r3_d_gbuf_register();
    pub fn r3_d_ordm_register_release_try(
        cxt: *mut HostMemCtx,
        g: *mut SiftOrdMergeC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_noskip_enabled() -> bool;
    pub fn r3_d_gdead_stat_add(delta: u64);
    pub fn r3_d_cgord_str_order_try(
        a: *const c_char,
        alen: u32,
        b: *const c_char,
        blen: u32,
        collid: u32,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // ordered.c PG hooks
    pub fn r3_d_ord_tuples_pg_try(
        scan: *mut c_void,
        pair: bool,
        out_type: *mut u32,
        out_gtype: *mut u32,
        out_ktup: *mut *mut c_void,
        out_ntup: *mut *mut c_void,
        out_koff: *mut usize,
        out_goff: *mut usize,
        out_goffn: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_open_heap_first_pg_try(
        scan: *mut c_void,
        so: *mut ColScanOpaqueC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_heap_key_pg_try(
        scan: *mut c_void,
        so: *mut ColScanOpaqueC,
        pair: bool,
        otype: u32,
        gtype: u32,
        gcur: i64,
        tid: *const CItemPointerData,
        key: *mut i64,
        isnull: *mut bool,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_work_mem_kb() -> usize;
    pub fn r3_d_ord_spill_visit();
    pub fn r3_d_ord_sort_begin_pg_try(
        cxt: *mut HostMemCtx,
        desc: bool,
        pair: bool,
        mem_kb: usize,
        sort_out: *mut *mut c_void,
        sput_out: *mut *mut c_void,
        sget_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_sort_put_pg_try(
        sort: *mut c_void,
        sput: *mut c_void,
        g: i64,
        k: i64,
        knull: bool,
        tid: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_sort_perform_pg_try(sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_d_ord_sort_next_pg_try(
        sort: *mut c_void,
        sget: *mut c_void,
        g: *mut i64,
        k: *mut i64,
        knull: *mut bool,
        tid: *mut CItemPointerData,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_sort_end_pg(sort: *mut c_void, sput: *mut c_void, sget: *mut c_void);
    pub fn r3_d_ord_pair_key_pg_try(
        scan: *mut c_void,
        gtype: u32,
        has_key: *mut bool,
        is_null: *mut bool,
        only: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_check_open_pg_try(
        scan: *mut c_void,
        ordpair: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_ord_fill_pg(
        scan: *mut c_void,
        ktup: *mut c_void,
        ntup: *mut c_void,
        otype: u32,
        gtype: u32,
        koff: usize,
        goff: usize,
        goffn: usize,
        pair: bool,
        g: i64,
        key: i64,
        isnull: bool,
        tid: *const CItemPointerData,
    );
    pub fn r3_d_ord_want_itup(scan: *const c_void) -> bool;
    pub fn r3_d_ord_index_rel(scan: *const c_void) -> *mut c_void;
    pub fn r3_d_ord_snapshot(scan: *const c_void) -> *mut c_void;

    // amscan.c PG hooks
    pub fn r3_d_ambeginscan_pg_try(
        index: *mut c_void,
        nkeys: c_int,
        norderbys: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_fetch_end_pg(so: *mut ColScanOpaqueC);
    pub fn r3_d_amrescan_copy_keys(scan: *mut c_void, keys: *const c_void);
    pub fn r3_d_amendscan_finish_pg_try(
        scan: *mut c_void,
        so: *mut ColScanOpaqueC,
        dirty_rows: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_scan_begin_pg_try(
        scan: *mut c_void,
        lazy: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_tomb_hides_pg_try(
        so: *mut ColScanOpaqueC,
        snap: *mut c_void,
        tid: *const CItemPointerData,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_tbm_add_tuples_try(
        tbm: *mut c_void,
        tids: *const CItemPointerData,
        ntids: c_int,
        recheck: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_returns_str_pg(desc: *const c_void, a: c_int, nleaves: c_int, json: bool) -> bool;
    pub fn r3_d_amcanreturn_pg_try(
        index: *mut c_void,
        attno: c_int,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_fill_batch_itup_pg_try(
        scan: *mut c_void,
        so: *mut ColScanOpaqueC,
        unit: *const SiftColUnitC,
        sel: *const SiftColSelC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_emit_tuple_pg_try(
        scan: *mut c_void,
        so: *mut ColScanOpaqueC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_scan_opaque(scan: *const c_void) -> *mut ColScanOpaqueC;
    pub fn r3_d_errctx_run_bitmap_try(
        scan: *mut c_void,
        tbm: *mut c_void,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_errctx_run_tuple_try(
        scan: *mut c_void,
        dir: c_int,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    // cost / ranges / ordpath PG hooks
    pub fn r3_d_add_ordered_paths_pg_try(
        root: *mut c_void,
        rel: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_d_scan_init_pg();
}
