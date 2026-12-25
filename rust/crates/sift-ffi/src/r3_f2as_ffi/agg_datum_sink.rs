//! C-ABI FFI cutover for:
//! - `src/col/f2/agg/datum.c`
//! - `src/col/f2/agg/scan_sink.c`
//! - `src/col/f2/store/ops_hybrid.c`

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_C_TEXT, SIFT_CELL_INT};
use sift_abi::col::{
    SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLT_NUMERIC, SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DATUM, SVEC_NUM64, SVEC_UUID};
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2e_f2agg_ffi::colstat::{AggColStat, sift_agg_colstat_note};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_aex_ffi::group_dist::group_dist_dict_only;
use crate::r3_f2as_ffi::agg_table_arms::sift_agg_fold_cols;
use crate::r3_f2as_ffi::pg_leaf::{
    CF2Batch, rd_off, sift_f2as_pg_agg_arms_batch_ctrl, sift_f2as_pg_agg_fold_slice,
    sift_f2as_pg_agg_vet_slice, sift_f2as_pg_datum_one, sift_f2as_pg_hybrid_scan,
    sift_f2as_pg_hybrid_survey, sift_r3_pg_mcxt_switch, wr_off,
};
use crate::r3_f2as_ffi::{err_failed, err_status};

const SIFT_COL_ARRLEN_LANES: u8 = 3;
const AGG_DCAP_GROUP: u8 = 1 << 0;
const AGG_DCAP_DIST: u8 = 1 << 1;
const AGG_DCAP_FILTER: u8 = 1 << 2;
const AGG_DCAP_COUNT: u8 = 1 << 3;
const AGG_DCAP_BLOCK: u8 = 1 << 7;
const SC_DICT_COLS: c_int = 32 + 16;

// Verified byte offsets in `AggScan` (6208B), `AggCol` (760B), `SiftAggSpec`, `SiftF2GranCounts` (200B), `SiftAggScanStats` (632B).
const OFF_AS_SPEC: usize = 0;
const OFF_AS_GROUP: usize = 8;
const OFF_AS_ROWS: usize = 16;
const OFF_AS_EMIT: usize = 24;
const OFF_AS_STATS: usize = 48;
const OFF_AS_NCOLS: usize = 248;
const OFF_AS_COLS: usize = 256;
const OFF_AS_SCOPE_MEMBER: usize = 264;
const OFF_AS_NBINS: usize = 288;
const OFF_AS_NDERIVED: usize = 304;
const OFF_AS_BQ: usize = 336;
const OFF_AS_BQ_UNCAST: usize = 344;
const OFF_AS_STAT: usize = 5240;
const OFF_AS_PIPE: usize = 5264;
const OFF_AS_GATE: usize = 5352;
const OFF_AS_ROUTER: usize = 5368;
const OFF_AS_GRANS: usize = 5960;

const OFF_SPEC_CPU_ROWS: usize = 0;
const OFF_SPEC_EXT: usize = 6904;
const OFF_SPEC_TID_RANGE: usize = 26496;

const OFF_AC_LEAF: usize = 0;
const OFF_AC_JSON: usize = 12;
const OFF_AC_TYPID: usize = 20;
const OFF_AC_CLS: usize = 24;
const OFF_AC_VEC: usize = 32;
const OFF_AC_VALID: usize = 104;
const OFF_AC_NAN: usize = 360;
const OFF_AC_KEY_ONLY: usize = 616;
const OFF_AC_DICT_CAPS: usize = 617;
const OFF_AC_DEF: usize = 672;
const OFF_AC_TYPLEN: usize = 680;
const OFF_AC_TYPBYVAL: usize = 682;
const OFF_AC_BARE: usize = 683;
const OFF_AC_IS_TABLE: usize = 684;
const AGG_COL_SIZE: usize = 760;

const OFF_SQ_NPREDS: usize = 24;

// (offset in SiftF2GranCounts, offset in SiftAggScanStats) pairs for u64 counter flush.
const GRAN_TO_STATS_U64: [(usize, usize); 17] = [
    (0, 8),     // scanned -> grans
    (8, 16),    // pruned_zone
    (16, 24),   // pruned_bloom
    (24, 32),   // pruned_skip
    (32, 40),   // pruned_dict
    (40, 216),  // pruned_search
    (48, 56),   // pruned_tid
    (56, 64),   // pruned_router
    (64, 72),   // l0_slabs_read
    (72, 80),   // bytes_compressed
    (80, 88),   // bytes_decoded
    (152, 560), // bridge_rows
    (160, 224), // point_rows
    (168, 184), // aio_batches
    (176, 192), // aio_blocks
    (184, 328), // dirty_rows
    (192, 48),  // sparse_decodes
];
const OFF_GRANS_CACHE: usize = 88;
const OFF_STATS_CACHE: usize = 96;
const OFF_STATS_BATCHES: usize = 0;
const OFF_STATS_ROWS: usize = 240;
const GRAN_COUNTS_SIZE: usize = 200;

#[inline]
fn col_def_value_lanes(d: &SiftColDef) -> c_int {
    let arrlen_head = d.col_type == SIFT_COLT_VARLENA
        && d.lanes == SIFT_COL_ARRLEN_LANES
        && (d.flags & SIFT_COLD_SHAPE) == 0;
    let shape = d.lane == 0
        && d.col_type == SIFT_COLT_VARLENA
        && (d.flags & SIFT_COLD_SHAPE) != 0
        && ((d.flags & SIFT_COLD_NET) != 0 || d.lanes == 3);
    if arrlen_head || shape || d.lanes < 2 {
        1
    } else {
        c_int::from(d.lanes)
    }
}

/// C-ABI mirror of `SiftHybridOps` (`src/core/store/ops.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridOps {
    pub numeric_keys: bool,
    pub facet_docvalues: bool,
    pub scan: Option<unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void)>,
    pub survey: Option<unsafe extern "C" fn(*const c_void) -> u64>,
    pub table_has_preds: Option<unsafe extern "C" fn(*const c_void) -> bool>,
    pub fold_begin: Option<
        unsafe extern "C" fn(
            *const c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *const c_void,
            *mut c_void,
        ) -> *mut c_void,
    >,
    pub fold_cols: Option<unsafe extern "C" fn(*const c_void, *mut c_int) -> *const c_void>,
    pub fold_batch_scored: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const u64,
            *const u64,
            *const u64,
            *const c_void,
            *const f32,
            c_int,
            *const c_void,
            *mut c_void,
        ),
    >,
    pub fold_end: Option<unsafe extern "C" fn(*mut c_void)>,
    pub can_hybrid: Option<unsafe extern "C" fn(u32, bool) -> bool>,
    pub open_hybrid: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_void,
            *const c_void,
            *const c_void,
            bool,
        ) -> *mut c_void,
    >,
    pub batch_scores: Option<unsafe extern "C" fn(*mut c_void, *mut *const f32, *mut u16) -> bool>,
}

const _: () = {
    assert!(size_of::<CSiftHybridOps>() == 88);
};

unsafe extern "C" fn hybrid_table_has_preds(q: *const c_void) -> bool {
    unsafe { rd_off::<c_int>(q, OFF_SQ_NPREDS) > 0 }
}

use super::trampolines::{sift_agg_fold_batch_scored, sift_agg_fold_begin, sift_agg_fold_end};

/// Exported `SiftHybridOps` vtable (`src/col/f2/store/ops_hybrid.c`).
#[unsafe(no_mangle)]
pub static sift_f2_hybrid_ops: CSiftHybridOps = CSiftHybridOps {
    numeric_keys: true,
    facet_docvalues: true,
    scan: Some(sift_f2as_pg_hybrid_scan),
    survey: Some(sift_f2as_pg_hybrid_survey),
    table_has_preds: Some(hybrid_table_has_preds),
    fold_begin: Some(sift_agg_fold_begin),
    fold_cols: Some(sift_agg_fold_cols),
    fold_batch_scored: Some(sift_agg_fold_batch_scored),
    fold_end: Some(sift_agg_fold_end),
    can_hybrid: None,
    open_hybrid: None,
    batch_scores: None,
};

#[inline]
unsafe fn nan_cell(cv: &CColView, r: usize) -> bool {
    !cv.tag.is_null() && unsafe { *cv.tag.add(r) } != 0
}

unsafe fn fill_native_key(
    c: *mut c_void,
    head: &CColView,
    off: c_int,
    n: c_int,
    mask: *const u64,
) -> bool {
    let (key_only, json, is_table, def_ptr) = unsafe {
        (
            rd_off::<bool>(c, OFF_AC_KEY_ONLY),
            rd_off::<bool>(c, OFF_AC_JSON),
            rd_off::<bool>(c, OFF_AC_IS_TABLE),
            rd_off::<*const SiftColDef>(c, OFF_AC_DEF),
        )
    };
    if !key_only || json || def_ptr.is_null() {
        return false;
    }
    let def = unsafe { &*def_ptr };
    let num = def.col_type == SIFT_COLT_NUMERIC
        && head.kind == SIFT_CELL_INT
        && (is_table || col_def_value_lanes(def) == 1);
    let uuid = def.col_type == SIFT_COLT_UUID && !is_table;
    if !(num || uuid) {
        return false;
    }
    let v = unsafe { &mut *c.cast::<u8>().add(OFF_AC_VEC).cast::<CSiftVec>() };
    let valid = unsafe { c.cast::<u8>().add(OFF_AC_VALID).cast::<u64>() };
    let nan = unsafe { c.cast::<u8>().add(OFF_AC_NAN).cast::<u64>() };
    unsafe {
        ptr::write_bytes(valid, 0, VEC_WORDS);
        ptr::write_bytes(nan, 0, VEC_WORDS);
    }
    let nu = n.max(0) as usize;
    if !for_each_mask_row(mask, nu, |w, b, i| {
        let r = (off as usize) + i;
        let isnull = unsafe { *head.isnull.add(r) };
        let is_nan = isnull && unsafe { nan_cell(head, r) };
        if is_nan && !head.xpay.is_null() && unsafe { *head.xplen.add(r) } > 0 {
            return false;
        }
        if isnull {
            if is_nan {
                unsafe { *nan.add(w) |= 1u64 << b };
            }
        } else if num {
            unsafe { *v.data.cast::<i64>().add(i) = *head.i.add(r) };
        } else {
            let sp = unsafe { (*head.s.add(r)).cast::<u8>() };
            let mut hi_b = [0u8; 8];
            let mut lo_b = [0u8; 8];
            unsafe {
                ptr::copy_nonoverlapping(sp, hi_b.as_mut_ptr(), 8);
                ptr::copy_nonoverlapping(sp.add(8), lo_b.as_mut_ptr(), 8);
                *v.data.cast::<[u64; 2]>().add(i) =
                    [u64::from_be_bytes(hi_b), u64::from_be_bytes(lo_b)];
            }
        }
        if !isnull {
            unsafe { *valid.add(w) |= 1u64 << b };
        }
        true
    }) {
        return false;
    }
    v.r#type = if num { SVEC_NUM64 } else { SVEC_UUID };
    v.scale = i16::from(def.scale);
    v.nan = if num { nan } else { ptr::null() };
    v.valid = valid;
    v.all_valid = false;
    v.len = n as u16;
    v.dense = true;
    v.sel = ptr::null_mut();
    true
}

fn for_each_mask_row(
    mask: *const u64,
    nu: usize,
    mut body: impl FnMut(usize, usize, usize) -> bool,
) -> bool {
    let words = nu.div_ceil(64);
    for w in 0..words {
        let mut bits = if !mask.is_null() {
            unsafe { *mask.add(w) }
        } else {
            !0u64
        };
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let i = w * 64 + b;
            if i >= nu {
                break;
            }
            if !body(w, b, i) {
                return false;
            }
        }
    }
    true
}

/// Rust worker behind `sift_f2_agg_fill_datum` (`datum.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_agg_fill_datum(
    c: *mut c_void,
    views: *const CColView,
    off: c_int,
    n: c_int,
    cx: *mut HostMemCtx,
    mask: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        let leaf = unsafe { rd_off::<c_int>(c, OFF_AC_LEAF) };
        let head = unsafe { &*views.add(leaf as usize) };
        if unsafe { fill_native_key(c, head, off, n, mask) } {
            break 'body;
        }
        let (is_table, json, typid, typlen, typbyval, bare, def_ptr) = unsafe {
            (
                rd_off::<bool>(c, OFF_AC_IS_TABLE),
                rd_off::<bool>(c, OFF_AC_JSON),
                rd_off::<u32>(c, OFF_AC_TYPID),
                rd_off::<i16>(c, OFF_AC_TYPLEN),
                rd_off::<bool>(c, OFF_AC_TYPBYVAL),
                rd_off::<bool>(c, OFF_AC_BARE),
                rd_off::<*const SiftColDef>(c, OFF_AC_DEF),
            )
        };
        let v = unsafe { &mut *c.cast::<u8>().add(OFF_AC_VEC).cast::<CSiftVec>() };
        let valid = unsafe { c.cast::<u8>().add(OFF_AC_VALID).cast::<u64>() };
        let out = v.data.cast::<usize>();
        let kind: c_int = if is_table {
            1
        } else if json && typid == JSONBOID {
            2
        } else {
            0
        };
        let old = unsafe { sift_r3_pg_mcxt_switch(cx) };
        unsafe { ptr::write_bytes(valid, 0, VEC_WORDS) };
        let nu = n.max(0) as usize;
        let ok_all = for_each_mask_row(mask, nu, |w, b, i| {
            let r = off + (i as c_int);
            let ok = unsafe {
                sift_f2as_pg_datum_one(
                    kind,
                    def_ptr,
                    typid,
                    typlen,
                    if is_table { bare } else { typbyval },
                    head,
                    r,
                    cx,
                    out.add(i),
                    err,
                )
            };
            if err_failed(err) {
                return false;
            }
            if ok {
                unsafe { *valid.add(w) |= 1u64 << b };
            }
            true
        });
        unsafe { sift_r3_pg_mcxt_switch(old) };
        if !ok_all {
            break 'body;
        }
        v.r#type = SVEC_DATUM;
        v.valid = valid;
        v.nan = ptr::null();
        v.all_valid = false;
        v.len = n as u16;
        v.dense = true;
        v.sel = ptr::null_mut();
    };
    err_status(err)
}

/// Direct export of `sift_f2_agg_scan_leaves` (`scan_sink.c`).
///
/// # Safety
/// `s` and `nleaves` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_scan_leaves(
    s: *const c_void,
    nleaves: *mut c_int,
) -> *mut c_int {
    let ncols = unsafe { rd_off::<c_int>(s, OFF_AS_NCOLS) }.max(0) as usize;
    let cols = unsafe { rd_off::<*const u8>(s, OFF_AS_COLS) };
    let leaves =
        unsafe { host_alloc_in(ptr::null_mut(), ncols.max(1) * size_of::<c_int>(), 4, false) }
            .cast::<c_int>();
    let mut n = 0usize;
    if !leaves.is_null() {
        for i in 0..ncols {
            let lf = unsafe { ptr::read(cols.add(i * AGG_COL_SIZE + OFF_AC_LEAF).cast::<c_int>()) };
            if lf >= 0 {
                unsafe { *leaves.add(n) = lf };
                n += 1;
            }
        }
    }
    if !nleaves.is_null() {
        unsafe { *nleaves = n as c_int };
    }
    leaves
}

/// Pure-Rust export of `sift_f2_agg_flush_grans` (`scan_sink.c`).
///
/// # Safety
/// `s` must be a valid `AggScan *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_flush_grans(s: *mut c_void) {
    if s.is_null() {
        return;
    }
    unsafe {
        let stats: *mut c_void = rd_off(s, OFF_AS_STATS);
        let grans = s.cast::<u8>().add(OFF_AS_GRANS).cast::<c_void>();
        for &(goff, soff) in &GRAN_TO_STATS_U64 {
            let add: u64 = rd_off(grans, goff);
            let cur: u64 = rd_off(stats, soff);
            wr_off(stats, soff, cur.wrapping_add(add));
        }
        // SiftScanCacheStats: 8 u64s (hits[4] + misses[4]) = 64 bytes.
        let gc = grans.cast::<u8>().add(OFF_GRANS_CACHE).cast::<u64>();
        let sc = stats.cast::<u8>().add(OFF_STATS_CACHE).cast::<u64>();
        for i in 0..8usize {
            *sc.add(i) = (*sc.add(i)).wrapping_add(*gc.add(i));
        }
        ptr::write_bytes(grans.cast::<u8>(), 0, GRAN_COUNTS_SIZE);
    }
}

/// Pure-Rust export of `sift_f2_agg_can_part_dict` (`scan_sink.c`).
///
/// # Safety
/// `s` must be a valid `AggScan *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_can_part_dict(s: *const c_void) -> bool {
    if s.is_null() {
        return false;
    }
    unsafe {
        let spec: *const c_void = rd_off(s, OFF_AS_SPEC);
        let group: *const c_void = rd_off(s, OFF_AS_GROUP);
        let ncols: c_int = rd_off(s, OFF_AS_NCOLS);
        if !rd_off::<*const c_void>(s, OFF_AS_EMIT).is_null()
            || !rd_off::<*const c_void>(s, OFF_AS_PIPE).is_null()
            || !rd_off::<*const c_void>(s, OFF_AS_ROWS).is_null()
            || !rd_off::<*const c_void>(s, OFF_AS_GATE).is_null()
            || group.is_null()
            || !rd_off::<*const c_void>(s, OFF_AS_BQ).is_null()
            || !rd_off::<*const c_void>(s, OFF_AS_BQ_UNCAST).is_null()
            || !rd_off::<*const c_void>(spec, OFF_SPEC_EXT).is_null()
            || !rd_off::<*const c_void>(s, OFF_AS_SCOPE_MEMBER).is_null()
            || !rd_off::<*const c_void>(s, OFF_AS_ROUTER).is_null()
            || !rd_off::<*const c_void>(spec, OFF_SPEC_CPU_ROWS).is_null()
            || rd_off::<bool>(spec, OFF_SPEC_TID_RANGE)
            || rd_off::<c_int>(s, OFF_AS_NBINS) != 0
            || rd_off::<c_int>(s, OFF_AS_NDERIVED) != 0
            || ncols <= 0
            || ncols > SC_DICT_COLS
            || !group_dist_dict_only(group.cast())
        {
            return false;
        }
        let cols: *const u8 = rd_off(s, OFF_AS_COLS);
        for i in 0..(ncols as usize) {
            let col = cols.add(i * AGG_COL_SIZE).cast::<c_void>();
            let leaf: c_int = rd_off(col, OFF_AC_LEAF);
            let cls: u32 = rd_off(col, OFF_AC_CLS);
            let json: bool = rd_off(col, OFF_AC_JSON);
            let dcaps: u8 = rd_off(col, OFF_AC_DICT_CAPS);
            let dict_ok = cls == SAGG_C_TEXT
                && !json
                && (dcaps & (AGG_DCAP_GROUP | AGG_DCAP_DIST | AGG_DCAP_FILTER | AGG_DCAP_COUNT))
                    != 0
                && (dcaps & AGG_DCAP_BLOCK) == 0;
            if leaf < 0 || !dict_ok || (dcaps & AGG_DCAP_DIST) == 0 {
                return false;
            }
        }
        true
    }
}

/// Rust worker behind `sift_f2_agg_sink` (`scan_sink.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_agg_sink(
    arg: *mut c_void,
    b_ptr: *const CF2Batch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        let s = arg;
        let b = unsafe { &*b_ptr };
        let stats: *mut c_void = unsafe { rd_off(s, OFF_AS_STATS) };
        let mut visible = false;
        unsafe { sift_f2as_pg_agg_arms_batch_ctrl(s, b_ptr.cast(), true, &mut visible, err) };
        if err_failed(err) {
            break 'body;
        }
        let stat: *mut AggColStat = unsafe { rd_off(s, OFF_AS_STAT) };
        let noted = if !stat.is_null() && visible {
            unsafe { sift_agg_colstat_note(stat, b_ptr.cast()) }
        } else {
            u64::MAX
        };
        if noted != u64::MAX {
            unsafe {
                let nb = (b.n as u64).div_ceil(VEC_LEN as u64);
                let cur_b: u64 = rd_off(stats, OFF_STATS_BATCHES);
                let cur_r: u64 = rd_off(stats, OFF_STATS_ROWS);
                wr_off(stats, OFF_STATS_BATCHES, cur_b + nb);
                wr_off(stats, OFF_STATS_ROWS, cur_r + noted);
                sift_f2as_pg_agg_arms_batch_ctrl(s, ptr::null(), false, ptr::null_mut(), err);
            }
            break 'body;
        }
        let has_part = !b.part.is_null();
        let why: c_int = if visible {
            0
        } else if has_part {
            1
        } else {
            2
        };
        let pgen: u64 = if has_part {
            unsafe { (*b.part).part_gen }
        } else {
            0
        };
        let mut off = 0i32;
        while off < b.n {
            let n = (VEC_LEN as c_int).min(b.n - off);
            unsafe {
                let cur_b: u64 = rd_off(stats, OFF_STATS_BATCHES);
                wr_off(stats, OFF_STATS_BATCHES, cur_b + 1);
            }
            let kept =
                unsafe { sift_f2as_pg_agg_vet_slice(s, b.part, b.live, b.tid, why, off, n, err) };
            if err_failed(err) {
                break;
            }
            if kept > 0 {
                unsafe {
                    sift_f2as_pg_agg_fold_slice(
                        s,
                        b.views.cast(),
                        b.scores,
                        b.tid,
                        pgen,
                        off,
                        n,
                        err,
                    );
                }
                if err_failed(err) {
                    break;
                }
            }
            off += VEC_LEN as c_int;
        }
        unsafe { sift_f2as_pg_agg_arms_batch_ctrl(s, ptr::null(), false, ptr::null_mut(), err) };
    };
    err_status(err)
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_rs_f2_index_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    head: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d_out: *mut usize,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res =
        unsafe { sift_f2as_pg_datum_one(0, def, typid, typlen, typbyval, head, r, cx, d_out, err) };
    unsafe { crate::r3_f2as_ffi::finish_out(out, err, res) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_rs_f2_table_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    bare: bool,
    cv: *const CColView,
    r: c_int,
    cx: *mut HostMemCtx,
    d_out: *mut usize,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe { sift_f2as_pg_datum_one(1, def, typid, typlen, bare, cv, r, cx, d_out, err) };
    unsafe { crate::r3_f2as_ffi::finish_out(out, err, res) }
}
