//! C-ABI FFI cutover for `src/col/f2/scan/rescan_cache.c` (`col/f2/scan/rescan_cache.h`):
//! Decoded-granule LRU cache for rescanned ordered index scans (parameterized nested loops),
//! with compact 32/64-bit value/TID packing and binary-search key windowing in `sift_f2_agg::scan`.

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_cache_room;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_f2_agg::scan::{RescanBound, rescan_rows_window};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::eval::sift_f2_undecided;
use crate::f2e_f2agg_ffi::pred::{CColView, V_MAYBE, V_NO, V_YES};
use crate::f2e_f2agg_ffi::scan_verdict::sift_f2_row_verdict;
use crate::r3_core_ffi::cachebudget_evict::sift_cache_tick;
use crate::r3_f2as_ffi::pg_leaf::{
    CF2Batch, CSiftLazyGranule, SIFT_COL_TID_IDX, rd_off, sift_f2agg_mcxt_create,
    sift_f2as_pg_call_f2_sink, sift_f2as_pg_dv_mask64, sift_f2as_pg_err_raise,
    sift_f2as_pg_gran_read, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open,
    sift_f2as_pg_part_tail_read_ver, sift_f2as_pg_pfree, sift_f2as_pg_pin_aux,
    sift_f2as_pg_pin_exc, sift_r3_pg_cache_delete_context, sift_r3_pg_mcxt_switch, wr_off,
};
use crate::r3_f2as_ffi::{err_failed, sift_host_pg_mcxt_delete};

const OFF_S_SINK: usize = 8;
const OFF_S_PART_SINK: usize = 24;
const OFF_S_PART: usize = 80;
const OFF_S_SINK_LEAVES: usize = 104;
const OFF_S_NSINK_LEAVES: usize = 112;
const OFF_S_SINK_MAYBE: usize = 116;
const OFF_S_CX: usize = 128;
const OFF_S_PREDS: usize = 152;
const OFF_S_NPRED: usize = 168;
const OFF_S_BRIDGE: usize = 3952;
const OFF_S_ROUTER: usize = 4008;
const OFF_S_N_EXT_PREDS: usize = 4032;
const OFF_S_SURVEY: usize = 4038;
const OFF_S_NSKIP_GENS: usize = 4064;
const OFF_S_PINNED_PLAN: usize = 4080;
const OFF_S_MORSEL: usize = 4088;
const OFF_S_ROWCMP: usize = 4096;
const OFF_S_NROWCMP: usize = 5408;
const OFF_S_RESCANS: usize = 5436;
const OFF_S_RESCAN: usize = 5440;
const ROW_BOUND_SIZE: usize = 328;
const OFF_PIN_CX: usize = 48;
const OFF_PIN_UNCACHED: usize = 33;
const OFF_PIN_COL_MAP: usize = 512;
const OFF_PIN_RESCAN: usize = 680;
use sift_abi::SiftErrBuf;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_ISNULL, SIFT_COLOP_LE, SIFT_COLOP_LT,
    SIFT_COLOP_NOTNULL,
};
use sift_abi::format::{
    SIFT_DV_MASK_WORDS, SIFT_GRANULE_ROWS, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST,
};

const RC_SLOTS: usize = 64;
const RC_MIN_RESCANS: u32 = 2;

const SIFT_KOP_GT: u8 = 4;
const SIFT_KOP_GE: u8 = 5;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct RcCol {
    wide: bool,
    nnull: c_int,
    nulls: *const bool,
    v: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct RcGranule {
    cx: *mut HostMemCtx,
    g: u32,
    leaves: *mut c_void,
    tick: u64,
    n: c_int,
    tid_base: u64,
    tid_wide: bool,
    tid: *const c_void,
    col: *mut RcCol,
}

#[repr(C)]
#[derive(Debug)]
struct SiftRescanPart {
    cx: *mut HostMemCtx,
    manifest_version: u64,
    tail_blk: u32,
    tail_seq: u64,
    slot: [RcGranule; RC_SLOTS],
}

/// Opaque C struct `SiftRescanScan` (`src/col/f2/scan/rescan_cache.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftRescanScan {
    cx: *mut HostMemCtx,
    views: *mut CColView,
    none: *mut bool,
    tid: *mut u64,
    vals: *mut *mut i64,
    leaves: *mut c_void,
    nleaf: c_int,
    leaf: *mut c_int,
    key0: c_int,
    key_pos: c_int,
    desc: bool,
    nulls_first: bool,
    nonnull: bool,
    null_only: bool,
    first: RescanBound,
    last: RescanBound,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CRescanBeginView {
    eligible: bool,
    nkey: c_int,
    key0: c_int,
    sort_flag0: u32,
    scan_cx: *mut HostMemCtx,
    rescan: *mut SiftRescanScan,
    preds: *const SiftColPred,
    npreds: c_int,
    sink_leaves: *const c_int,
    nsink_leaves: c_int,
    nrowcmp: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CRowCmpVal {
    op: u8,
    isnull: bool,
    v0: i64,
}

use crate::f2d_storage_ffi::f2_root_plan_ffi::cost::sift_f2_integer_leaf;

use super::pg_bridge_a::{
    sift_r3_pg_bms_add, sift_r3_pg_bms_copy, sift_r3_pg_bms_equal, sift_r3_pg_bms_free,
    sift_r3_pg_bms_next, sift_r3_pg_cache_adopt_in, sift_r3_pg_mcxt_bytes, sift_r3_pg_mcxt_parent,
};

unsafe extern "C" {
    fn sift_f2e_pg_pdel_idx_has(px: *const c_void, tid: u64) -> bool;
}

unsafe fn rescan_part_drop(pin: *mut c_void, err: *mut SiftErrBuf) {
    let rp = unsafe { rd_off::<*mut SiftRescanPart>(pin, OFF_PIN_RESCAN) };
    if !rp.is_null() {
        unsafe {
            sift_r3_pg_cache_delete_context((*rp).cx, err);
            sift_f2as_pg_pfree(rp.cast());
            wr_off(pin, OFF_PIN_RESCAN, ptr::null_mut::<c_void>());
        }
    }
}

unsafe fn read_rescan_begin_view(s: *const c_void, f_raw: *const c_void) -> CRescanBeginView {
    let f = unsafe { &*f_raw.cast::<CSiftF2Rel>() };
    let eligible = unsafe {
        rd_off::<u32>(s, OFF_S_RESCANS) >= RC_MIN_RESCANS
            && !rd_off::<*const c_void>(s, OFF_S_SINK).is_null()
            && rd_off::<*const c_void>(s, OFF_S_BRIDGE).is_null()
            && rd_off::<*const c_void>(s, OFF_S_ROUTER).is_null()
            && rd_off::<c_int>(s, OFF_S_NSKIP_GENS) == 0
            && rd_off::<c_int>(s, OFF_S_N_EXT_PREDS) == 0
            && rd_off::<*const c_void>(s, OFF_S_PART_SINK).is_null()
            && !rd_off::<bool>(s, OFF_S_SURVEY)
            && rd_off::<*const c_void>(s, OFF_S_MORSEL).is_null()
            && rd_off::<*const c_void>(s, OFF_S_PINNED_PLAN).is_null()
    };
    let sort_flag0 = u32::from(f.spec.sort_flags[0]);
    CRescanBeginView {
        eligible,
        nkey: f.nkey,
        key0: if f.nkey > 0 {
            c_int::from(f.key_cols[0])
        } else {
            -1
        },
        sort_flag0,
        scan_cx: unsafe { rd_off(s, OFF_S_CX) },
        rescan: unsafe { rd_off(s, OFF_S_RESCAN) },
        preds: unsafe { rd_off(s, OFF_S_PREDS) },
        npreds: unsafe { rd_off(s, OFF_S_NPRED) },
        sink_leaves: unsafe { rd_off(s, OFF_S_SINK_LEAVES) },
        nsink_leaves: unsafe { rd_off(s, OFF_S_NSINK_LEAVES) },
        nrowcmp: unsafe { rd_off(s, OFF_S_NROWCMP) },
    }
}

#[inline]
unsafe fn col_at(c: &RcCol, r: usize) -> i64 {
    if c.wide {
        // SAFETY: `c.v` holds `i64` elements.
        unsafe { *c.v.cast::<i64>().add(r) }
    } else {
        // SAFETY: `c.v` holds `i32` elements.
        i64::from(unsafe { *c.v.cast::<i32>().add(r) })
    }
}

#[inline]
unsafe fn tid_at(gr: &RcGranule, r: usize) -> u64 {
    if gr.tid_wide {
        // SAFETY: `gr.tid` holds `u64` elements.
        unsafe { *gr.tid.cast::<u64>().add(r) }
    } else {
        // SAFETY: `gr.tid` holds `u32` deltas from `tid_base`.
        gr.tid_base
            .wrapping_add(u64::from(unsafe { *gr.tid.cast::<u32>().add(r) }))
    }
}

#[inline]
fn bound_lower(sc: &mut SiftRescanScan, v: i64, incl: bool) {
    let dst = if sc.desc { &mut sc.last } else { &mut sc.first };
    dst.tighten(true, v, incl);
    sc.nonnull = true;
}

#[inline]
fn bound_upper(sc: &mut SiftRescanScan, v: i64, incl: bool) {
    let dst = if sc.desc { &mut sc.first } else { &mut sc.last };
    dst.tighten(false, v, incl);
    sc.nonnull = true;
}

unsafe fn bound_pred(sc: &mut SiftRescanScan, cols: *const SiftColDef, p: &SiftColPred) {
    if p.col != sc.key0 {
        return;
    }
    if p.op == SIFT_COLOP_ISNULL {
        sc.null_only = true;
    } else if p.op == SIFT_COLOP_NOTNULL {
        sc.nonnull = true;
    }
    if p.nvals <= 0 || p.vals.is_null() {
        return;
    }
    // SAFETY: `p.vals` has at least 1 entry.
    let v0 = unsafe { &*p.vals };
    // SAFETY: `p.col` indexes `cols`.
    let undecided = unsafe { sift_f2_undecided(cols.add(p.col as usize), p) };
    if v0.isnull || v0.overflow || undecided {
        return;
    }
    // SAFETY: integer union member valid for integer leaf predicates.
    let v = unsafe { v0.v.i };
    match p.op {
        SIFT_COLOP_EQ => {
            bound_lower(sc, v, true);
            bound_upper(sc, v, true);
        }
        SIFT_COLOP_GT | SIFT_COLOP_GE => bound_lower(sc, v, p.op == SIFT_COLOP_GE),
        SIFT_COLOP_LT | SIFT_COLOP_LE => bound_upper(sc, v, p.op == SIFT_COLOP_LE),
        _ => {}
    }
}

unsafe fn keep_wide_or_narrow<W: Copy, N: Copy>(
    cx: *mut HostMemCtx,
    wide: bool,
    src: &[W],
    narrow: impl Fn(W) -> N,
) -> Option<*mut c_void> {
    if wide {
        let bytes = core::mem::size_of_val(src);
        // SAFETY: allocates `bytes` in `cx`.
        let p = unsafe { host_alloc_in(cx, bytes, 8, false) }.cast::<W>();
        if p.is_null() {
            return None;
        }
        // SAFETY: copies `src.len()` elements.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), p, src.len()) };
        Some(p.cast::<c_void>())
    } else {
        let bytes = src.len() * size_of::<N>();
        // SAFETY: allocates `bytes` in `cx`.
        let p = unsafe { host_alloc_in(cx, bytes, 4, false) }.cast::<N>();
        if p.is_null() {
            return None;
        }
        for (r, &val) in src.iter().enumerate() {
            // SAFETY: `r < src.len()`.
            unsafe { *p.add(r) = narrow(val) };
        }
        Some(p.cast::<c_void>())
    }
}

unsafe fn col_keep(cx: *mut HostMemCtx, c: &mut RcCol, iv: &[i64], nl: &[bool]) -> bool {
    let n = iv.len();
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut nnull = 0i32;
    for r in 0..n {
        lo = lo.min(iv[r]);
        hi = hi.max(iv[r]);
        if nl[r] {
            nnull += 1;
        }
    }
    c.nnull = nnull;
    c.wide = lo < i64::from(i32::MIN) || hi > i64::from(i32::MAX);
    if nnull > 0 {
        // SAFETY: allocates `n` bytes in `cx`.
        let p = unsafe { host_alloc_in(cx, n, 1, false) }.cast::<bool>();
        if p.is_null() {
            return false;
        }
        // SAFETY: copies `n` bools.
        unsafe { ptr::copy_nonoverlapping(nl.as_ptr(), p, n) };
        c.nulls = p;
    } else {
        c.nulls = ptr::null();
    }
    // SAFETY: allocates wide or narrow int buffer in `cx`.
    let Some(vp) = (unsafe { keep_wide_or_narrow(cx, c.wide, iv, |v| v as i32) }) else {
        return false;
    };
    c.v = vp;
    true
}

unsafe fn tids_keep(cx: *mut HostMemCtx, gr: &mut RcGranule, tv: &[u64]) -> bool {
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    for &t in tv {
        lo = lo.min(t);
        hi = hi.max(t);
    }
    gr.tid_base = lo;
    gr.tid_wide = hi.saturating_sub(lo) > u64::from(u32::MAX);
    // SAFETY: allocates wide or narrow tid buffer in `cx`.
    let Some(tp) = (unsafe { keep_wide_or_narrow(cx, gr.tid_wide, tv, |t| (t - lo) as u32) })
    else {
        return false;
    };
    gr.tid = tp;
    true
}

/// Internal Rust helper replacing `sift_rescan_begin` (`rescan_cache.c`).
pub(crate) unsafe fn rescan_begin_impl(
    s: *mut c_void,
    f: *const c_void,
    schema: *const SiftColSchema,
    err: *mut SiftErrBuf,
) -> *mut SiftRescanScan {
    let _res: *mut SiftRescanScan = 'body: {
        let _ = RC_MIN_RESCANS;
        if s.is_null() || f.is_null() || schema.is_null() {
            break 'body ptr::null_mut();
        }
        let bv = unsafe { read_rescan_begin_view(s, f) };
        if !bv.eligible || bv.nkey == 0 {
            break 'body ptr::null_mut();
        }
        // SAFETY: `schema` is valid.
        let sch = unsafe { &*schema };
        let ncols = sch.ncols.max(1) as usize;
        let cols = sch.cols.cast::<SiftColDef>();

        let mut sc_ptr = bv.rescan;
        if sc_ptr.is_null() {
            // SAFETY: gets parent of `s->cx`.
            let parent = unsafe { sift_r3_pg_mcxt_parent(bv.scan_cx) };
            // SAFETY: creates rescan context.
            let cx =
                unsafe { sift_f2agg_mcxt_create(parent, c"sift f2 rescan scan".as_ptr(), err) };
            if err_failed(err) || cx.is_null() {
                break 'body ptr::null_mut();
            }
            // SAFETY: allocates `SiftRescanScan` and its arrays in `cx`.
            sc_ptr = unsafe { host_alloc_in(cx, size_of::<SiftRescanScan>(), 8, true) }
                .cast::<SiftRescanScan>();
            if sc_ptr.is_null() {
                break 'body ptr::null_mut();
            }
            // SAFETY: `sc_ptr` is newly allocated.
            let sc = unsafe { &mut *sc_ptr };
            sc.cx = cx;
            // SAFETY: allocates `leaf` buffer in `cx`.
            sc.leaf =
                unsafe { host_alloc_in(cx, ncols * size_of::<c_int>(), 4, false) }.cast::<c_int>();
            // SAFETY: allocates `vals` pointer array in `cx`.
            sc.vals = unsafe { host_alloc_in(cx, ncols * size_of::<*mut i64>(), 8, true) }
                .cast::<*mut i64>();
            // SAFETY: allocates `views` array in `cx`.
            sc.views = unsafe { host_alloc_in(cx, ncols * size_of::<CColView>(), 8, true) }
                .cast::<CColView>();
            unsafe { wr_off(s, OFF_S_RESCAN, sc_ptr) };
        }
        // SAFETY: `sc_ptr` is valid.
        let sc = unsafe { &mut *sc_ptr };
        if !sc.leaves.is_null() {
            // SAFETY: frees prior bitmapset.
            unsafe { sift_r3_pg_bms_free(sc.leaves) };
            sc.leaves = ptr::null_mut();
        }
        sc.nonnull = false;
        sc.null_only = false;
        sc.first = RescanBound::default();
        sc.last = RescanBound::default();
        sc.key0 = bv.key0;
        sc.desc = (bv.sort_flag0 & SIFT_KEY_DESC) != 0;
        sc.nulls_first = (bv.sort_flag0 & SIFT_KEY_NULLS_FIRST) != 0;

        let add_leaf = |sc: &mut SiftRescanScan, leaf: c_int| -> bool {
            if leaf < 0 || leaf >= sch.ncols {
                return false;
            }
            // SAFETY: `leaf < sch.ncols`.
            if unsafe { !sift_f2_integer_leaf(cols.add(leaf as usize).cast()) } {
                return false;
            }
            // SAFETY: guarded `bms_add_member` in `sc.cx`.
            sc.leaves = unsafe { sift_r3_pg_bms_add(sc.cx, sc.leaves, leaf, err) };
            !err_failed(err)
        };

        for k in 0..bv.npreds.max(0) as usize {
            // SAFETY: `k < bv.npreds`.
            let col = unsafe { (*bv.preds.add(k)).col };
            if !add_leaf(sc, col) {
                break 'body ptr::null_mut();
            }
        }
        for j in 0..bv.nsink_leaves.max(0) as usize {
            // SAFETY: `j < bv.nsink_leaves`.
            let leaf = unsafe { *bv.sink_leaves.add(j) };
            if !add_leaf(sc, leaf) {
                break 'body ptr::null_mut();
            }
        }
        if !add_leaf(sc, sc.key0) {
            break 'body ptr::null_mut();
        }

        sc.nleaf = 0;
        let mut leaf = -1i32;
        loop {
            // SAFETY: non-throwing bitmapset iterator.
            leaf = unsafe { sift_r3_pg_bms_next(sc.leaves, leaf) };
            if leaf < 0 {
                break;
            }
            if leaf == sc.key0 {
                sc.key_pos = sc.nleaf;
            }
            // SAFETY: `sc.nleaf < ncols`.
            unsafe { *sc.leaf.add(sc.nleaf as usize) = leaf };
            sc.nleaf += 1;
        }
        for k in 0..bv.npreds.max(0) as usize {
            // SAFETY: `k < bv.npreds`.
            let pr = unsafe { &*bv.preds.add(k) };
            // SAFETY: pure predicate bound tightening.
            unsafe { bound_pred(sc, cols, pr) };
        }
        for j in 0..bv.nrowcmp.max(0) as usize {
            let rb = unsafe {
                s.cast::<u8>()
                    .add(OFF_S_ROWCMP + j * ROW_BOUND_SIZE)
                    .cast::<c_void>()
            };
            let rcv = CRowCmpVal {
                op: unsafe { rd_off::<u32>(rb, 0) as u8 },
                isnull: unsafe { rd_off::<bool>(rb, 8) },
                v0: unsafe { rd_off::<i64>(rb, 16) },
            };
            if rcv.isnull {
                continue;
            }
            if rcv.op == SIFT_KOP_GT || rcv.op == SIFT_KOP_GE {
                bound_lower(sc, rcv.v0, true);
            } else {
                bound_upper(sc, rcv.v0, true);
            }
        }
        sc_ptr
    };
    _res
}

/// Internal Rust helper replacing `sift_rescan_end` (`rescan_cache.c`).
pub(crate) unsafe fn rescan_end_impl(s: *mut c_void, err: *mut SiftErrBuf) {
    if s.is_null() {
        return;
    }
    let sc = unsafe { rd_off::<*mut SiftRescanScan>(s, OFF_S_RESCAN) };
    if !sc.is_null() {
        unsafe {
            sift_host_pg_mcxt_delete((*sc).cx, err);
            wr_off(s, OFF_S_RESCAN, ptr::null_mut::<SiftRescanScan>());
        }
    }
}

/// Internal Rust helper replacing `sift_rescan_part_ok` (`rescan_cache.c`).
pub(crate) unsafe fn rescan_part_ok_impl(
    rel: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    snap_manifest_ver: u64,
    pin: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut local_tv: CSiftPartTailView = unsafe { core::mem::zeroed() };
    let use_tv = if tv.is_null() {
        if !unsafe {
            sift_f2as_pg_part_tail_read_ver(
                rel,
                e.cast::<CSiftPartitionEntry>(),
                snap_manifest_ver,
                &mut local_tv,
                err,
            )
        } {
            if !err_failed(err) {
                unsafe { rescan_part_drop(pin, err) };
            }
            return false;
        }
        &local_tv
    } else {
        unsafe { &*tv.cast::<CSiftPartTailView>() }
    };
    if use_tv.has_col_delta {
        unsafe { rescan_part_drop(pin, err) };
        return false;
    }
    let uncached = unsafe { rd_off::<bool>(pin, OFF_PIN_UNCACHED) };
    let col_map = unsafe { rd_off::<*const c_void>(pin, OFF_PIN_COL_MAP) };
    if uncached || !col_map.is_null() {
        return false;
    }
    let rp = unsafe { rd_off::<*const SiftRescanPart>(pin, OFF_PIN_RESCAN) };
    if !rp.is_null() {
        let r = unsafe { &*rp };
        if r.tail_blk != use_tv.tail_blk
            || r.tail_seq != use_tv.tail_seq
            || (snap_manifest_ver != 0 && r.manifest_version != snap_manifest_ver)
        {
            unsafe { rescan_part_drop(pin, err) };
            if err_failed(err) {
                return false;
            }
        }
    }
    let mut nexc = 0i32;
    let _ = unsafe { sift_f2as_pg_pin_exc(rel, pin.cast::<CSiftF2PartPin>(), &mut nexc, err) };
    !err_failed(err) && nexc == 0
}

unsafe fn slot_for(rp: &mut SiftRescanPart, g: u32, leaves: *const c_void) -> (usize, bool) {
    let mut victim = 0usize;
    for i in 0..RC_SLOTS {
        let gr = &rp.slot[i];
        // SAFETY: `bms_equal` is non-throwing.
        if !gr.cx.is_null() && gr.g == g && unsafe { sift_r3_pg_bms_equal(gr.leaves, leaves) } {
            return (i, true);
        }
        if gr.cx.is_null() || (!rp.slot[victim].cx.is_null() && gr.tick < rp.slot[victim].tick) {
            victim = i;
        }
    }
    (victim, false)
}

unsafe fn fill_granule(
    rel: *mut c_void,
    sc: &SiftRescanScan,
    pin: *mut c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> *mut RcGranule {
    // SAFETY: creates granule cache context.
    let cx = unsafe {
        sift_f2agg_mcxt_create(
            ptr::null_mut(),
            c"sift cache f2 rescan granule".as_ptr(),
            err,
        )
    };
    if err_failed(err) || cx.is_null() {
        return ptr::null_mut();
    }
    let tmp_cx =
        unsafe { sift_f2agg_mcxt_create(ptr::null_mut(), c"sift f2 rescan decode".as_ptr(), err) };
    if err_failed(err) || tmp_cx.is_null() {
        unsafe { sift_host_pg_mcxt_delete(cx, err) };
        return ptr::null_mut();
    }
    let old = unsafe { sift_r3_pg_mcxt_switch(tmp_cx) };
    let pin_ref = unsafe { &*pin.cast::<CSiftF2PartPin>() };
    let mut lg: CSiftLazyGranule = unsafe { core::mem::zeroed() };
    let mut gv = [0u8; 64];
    unsafe {
        sift_f2as_pg_lazy_gran_open(
            rel,
            pin_ref.part,
            g,
            pin_ref.gdir.add(g as usize),
            &mut lg,
            gv.as_mut_ptr().cast(),
            err,
        );
    }
    let nleaf = sc.nleaf.max(0) as usize;
    let mut chunks = Vec::with_capacity(nleaf + 1);
    chunks.push(SIFT_COL_TID_IDX);
    for i in 0..nleaf {
        chunks.push(unsafe { *sc.leaf.add(i) } + 1);
    }
    if !err_failed(err) {
        unsafe {
            sift_f2as_pg_lazy_gran_load(rel, &mut lg, chunks.as_ptr(), chunks.len() as c_int, err);
        }
    }
    let n = c_int::from(lg.gd.nrows);
    let nu = n.max(0) as usize;
    let mut tids: *mut u64 = ptr::null_mut();
    let mut vals: *mut i64 = ptr::null_mut();
    let mut nulls: *mut bool = ptr::null_mut();
    if !err_failed(err) {
        tids = unsafe { host_alloc_in(tmp_cx, nu.max(1) * size_of::<u64>(), 8, false) }.cast();
        vals = unsafe {
            host_alloc_in(
                tmp_cx,
                nu.max(1) * nleaf.max(1) * size_of::<i64>(),
                8,
                false,
            )
        }
        .cast();
        nulls = unsafe { host_alloc_in(tmp_cx, nu.max(1) * nleaf.max(1), 1, false) }.cast();
        unsafe {
            sift_f2as_pg_gran_read(
                gv.as_ptr().cast(),
                0,
                0,
                tids.cast(),
                ptr::null_mut(),
                0,
                err,
            );
        }
        for i in 0..nleaf {
            if err_failed(err) {
                break;
            }
            let lf = unsafe { *sc.leaf.add(i) };
            unsafe {
                sift_f2as_pg_gran_read(
                    gv.as_ptr().cast(),
                    lf,
                    3,
                    vals.add(i * nu).cast(),
                    nulls.add(i * nu).cast(),
                    0,
                    err,
                );
            }
        }
    }
    unsafe { sift_r3_pg_mcxt_switch(old) };
    if err_failed(err) {
        unsafe {
            sift_host_pg_mcxt_delete(tmp_cx, err);
            sift_host_pg_mcxt_delete(cx, err);
        }
        return ptr::null_mut();
    }
    // SAFETY: allocates `RcGranule` in `cx`.
    let gr_ptr = unsafe { host_alloc_in(cx, size_of::<RcGranule>(), 8, true) }.cast::<RcGranule>();
    if gr_ptr.is_null() {
        // SAFETY: cleans up temporary decode context.
        unsafe {
            if !tmp_cx.is_null() {
                sift_host_pg_mcxt_delete(tmp_cx, err);
            }
            sift_host_pg_mcxt_delete(cx, err);
        }
        return ptr::null_mut();
    }
    // SAFETY: `gr_ptr` is newly allocated.
    let gr = unsafe { &mut *gr_ptr };
    gr.cx = cx;
    gr.g = g;
    gr.n = n;
    // SAFETY: copies `sc.leaves` into `cx`.
    gr.leaves = unsafe { sift_r3_pg_bms_copy(cx, sc.leaves, err) };
    if err_failed(err) {
        // SAFETY: cleans up.
        unsafe {
            if !tmp_cx.is_null() {
                sift_host_pg_mcxt_delete(tmp_cx, err);
            }
            sift_host_pg_mcxt_delete(cx, err);
        }
        return ptr::null_mut();
    }
    let nu = n.max(0) as usize;
    let nleaf = sc.nleaf.max(0) as usize;
    // SAFETY: `tids` has `nu` entries in `tmp_cx`.
    let tv = unsafe { slice::from_raw_parts(tids, nu) };
    // SAFETY: packs `tv` into `cx`.
    let ok_tids = unsafe { tids_keep(cx, gr, tv) };
    // SAFETY: allocates `RcCol[nleaf]` in `cx`.
    gr.col =
        unsafe { host_alloc_in(cx, nleaf.max(1) * size_of::<RcCol>(), 8, true) }.cast::<RcCol>();
    let mut ok = ok_tids && !gr.col.is_null();
    for i in 0..nleaf {
        if !ok {
            break;
        }
        // SAFETY: `vals` is a flat `[nleaf * nu]` array.
        let iv = unsafe { slice::from_raw_parts(vals.add(i * nu), nu) };
        // SAFETY: `nulls` is a flat `[nleaf * nu]` array.
        let nl = unsafe { slice::from_raw_parts(nulls.add(i * nu), nu) };
        // SAFETY: `i < nleaf`.
        let rc = unsafe { &mut *gr.col.add(i) };
        // SAFETY: packs column `i` into `cx`.
        ok = unsafe { col_keep(cx, rc, iv, nl) };
    }
    if !tmp_cx.is_null() {
        // SAFETY: frees temporary decode context.
        unsafe { sift_host_pg_mcxt_delete(tmp_cx, err) };
    }
    if !ok {
        // SAFETY: frees `cx` on OOM.
        unsafe { sift_host_pg_mcxt_delete(cx, err) };
        return ptr::null_mut();
    }
    gr_ptr
}

/// Internal Rust helper replacing `sift_rescan_granule` (`rescan_cache.c`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rescan_granule_impl(
    rel: *mut c_void,
    s: *mut c_void,
    sc_ptr: *mut SiftRescanScan,
    schema: *const SiftColSchema,
    pin: *mut c_void,
    tv: *const c_void,
    snap_manifest_ver: u64,
    g: u32,
    px: *const c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) {
    'body: {
        if sc_ptr.is_null() || pin.is_null() {
            break 'body;
        }
        // SAFETY: `sc_ptr` is valid.
        let sc = unsafe { &mut *sc_ptr };
        let mut rp_raw = unsafe { rd_off::<*mut SiftRescanPart>(pin, OFF_PIN_RESCAN) };
        if rp_raw.is_null() {
            let pin_cx = unsafe { rd_off::<*mut HostMemCtx>(pin, OFF_PIN_CX) };
            let rcx = unsafe {
                sift_f2agg_mcxt_create(pin_cx, c"sift cache f2 rescan granules".as_ptr(), err)
            };
            if err_failed(err) || rcx.is_null() {
                break 'body;
            }
            rp_raw = unsafe { host_alloc_in(pin_cx, size_of::<SiftRescanPart>(), 8, true) }
                .cast::<SiftRescanPart>();
            if rp_raw.is_null() {
                break 'body;
            }
            unsafe {
                (*rp_raw).cx = rcx;
                if !tv.is_null() {
                    let tv_ref = &*tv.cast::<CSiftPartTailView>();
                    (*rp_raw).tail_blk = tv_ref.tail_blk;
                    (*rp_raw).tail_seq = tv_ref.tail_seq;
                }
                (*rp_raw).manifest_version = snap_manifest_ver;
                wr_off(pin, OFF_PIN_RESCAN, rp_raw);
            }
        }
        let uncached = unsafe { rd_off::<bool>(pin, OFF_PIN_UNCACHED) };
        let rp = unsafe { &mut *rp_raw };
        // SAFETY: selects matching slot or LRU victim in `rp`.
        let (slot_idx, found) = unsafe { slot_for(rp, g, sc.leaves) };
        let mut kept = true;
        let gr_copy: RcGranule;
        if found {
            rp.slot[slot_idx].tick = sift_cache_tick();
            gr_copy = rp.slot[slot_idx];
        } else {
            // SAFETY: decodes granule `g` into a fresh context.
            let gr_ptr = unsafe { fill_granule(rel, sc, pin, g, err) };
            if err_failed(err) || gr_ptr.is_null() {
                break 'body;
            }
            // SAFETY: `gr_ptr` is valid.
            let gr_val = unsafe { *gr_ptr };
            // SAFETY: checks global cache budget.
            let bytes = unsafe { sift_r3_pg_mcxt_bytes(gr_val.cx) };
            // SAFETY: checks global cache room.
            let fits = !uncached && unsafe { sift_cache_room(bytes) };
            if !fits {
                kept = false;
                gr_copy = gr_val;
            } else {
                if !rp.slot[slot_idx].cx.is_null() {
                    // SAFETY: evicts LRU victim context.
                    unsafe { sift_r3_pg_cache_delete_context(rp.slot[slot_idx].cx, err) };
                    if err_failed(err) {
                        // SAFETY: cleans up newly decoded context.
                        unsafe { sift_host_pg_mcxt_delete(gr_val.cx, err) };
                        break 'body;
                    }
                }
                rp.slot[slot_idx] = gr_val;
                // SAFETY: updates tick and adopts context under `rp.cx`.
                unsafe {
                    rp.slot[slot_idx].tick = sift_cache_tick();
                    sift_r3_pg_cache_adopt_in(rp.slot[slot_idx].cx, rp.cx);
                }
                gr_copy = rp.slot[slot_idx];
            }
        }

        // Binary search key window `[lo, hi)`.
        // SAFETY: `sc.key_pos < sc.nleaf` indexes `gr_copy.col`.
        let key_col = unsafe { &*gr_copy.col.add(sc.key_pos as usize) };
        let (lo, hi) = rescan_rows_window(
            gr_copy.n.max(0) as usize,
            key_col.nnull.max(0) as usize,
            sc.desc,
            sc.nulls_first,
            sc.null_only,
            sc.nonnull,
            sc.first,
            sc.last,
            |idx| {
                // SAFETY: `idx < gr_copy.n` within `key_col`.
                unsafe { col_at(key_col, idx) }
            },
        );

        // Materialize `sc.views` for `[lo, hi)`.
        if sc.tid.is_null() {
            // SAFETY: allocates reusable per-scan TID buffer in `sc.cx`.
            sc.tid =
                unsafe { host_alloc_in(sc.cx, SIFT_GRANULE_ROWS * size_of::<u64>(), 8, false) }
                    .cast::<u64>();
            // SAFETY: allocates reusable per-scan all-false null buffer in `sc.cx`.
            sc.none = unsafe { host_alloc_in(sc.cx, SIFT_GRANULE_ROWS, 1, true) }.cast::<bool>();
        }
        for r in lo..hi {
            // SAFETY: `r < SIFT_GRANULE_ROWS`.
            unsafe { *sc.tid.add(r) = tid_at(&gr_copy, r) };
        }
        for i in 0..sc.nleaf.max(0) as usize {
            // SAFETY: `i < sc.nleaf`.
            let c = unsafe { &*gr_copy.col.add(i) };
            // SAFETY: `i < sc.nleaf` within `sc.vals`.
            let val_slot = unsafe { &mut *sc.vals.add(i) };
            if val_slot.is_null() {
                // SAFETY: allocates reusable i64 buffer in `sc.cx`.
                *val_slot =
                    unsafe { host_alloc_in(sc.cx, SIFT_GRANULE_ROWS * size_of::<i64>(), 8, false) }
                        .cast::<i64>();
            }
            for r in lo..hi {
                // SAFETY: `r < SIFT_GRANULE_ROWS`.
                unsafe { *(*val_slot).add(r) = col_at(c, r) };
            }
            // SAFETY: `leaf_idx` indexes `sc.views`.
            let leaf_idx = unsafe { *sc.leaf.add(i) } as usize;
            // SAFETY: populates `ColView`.
            unsafe {
                *sc.views.add(leaf_idx) = CColView {
                    kind: SIFT_CELL_INT,
                    i: *val_slot,
                    f: ptr::null(),
                    s: ptr::null(),
                    slen: ptr::null(),
                    dcode: ptr::null(),
                    dict: ptr::null(),
                    isnull: if !c.nulls.is_null() { c.nulls } else { sc.none },
                    tag: ptr::null(),
                    xpay: ptr::null(),
                    xplen: ptr::null(),
                    keyp: ptr::null(),
                };
            }
        }

        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let npreds = unsafe { rd_off::<c_int>(s, OFF_S_NPRED) };
        let dg = unsafe { sift_f2as_pg_pin_aux(rel, pin.cast::<CSiftF2PartPin>(), 1, g, err) };
        let has_dead = !err_failed(err)
            && !dg.is_null()
            && unsafe { sift_f2as_pg_dv_mask64(dg, snap, dead.as_mut_ptr(), err) } > 0;
        if err_failed(err) {
            if !kept {
                unsafe { sift_host_pg_mcxt_delete(gr_copy.cx, err) };
            }
            break 'body;
        }
        let words = hi.div_ceil(64) + 1;
        let mut live = vec![0u64; words];
        let mut maybe = vec![0u64; words];
        let decided = vec![false; npreds.max(1) as usize];
        let sink_maybe = unsafe { rd_off::<bool>(s, OFF_S_SINK_MAYBE) };

        for r in lo..hi {
            if has_dead && ((dead[r >> 6] >> (r & 63)) & 1) != 0 {
                continue;
            }
            let tid = unsafe { *sc.tid.add(r) };
            if !px.is_null() && unsafe { sift_f2e_pg_pdel_idx_has(px, tid) } {
                continue;
            }
            let v =
                unsafe { sift_f2_row_verdict(schema, s, sc.views, decided.as_ptr(), r as c_int) };
            if v != V_NO {
                if v == V_MAYBE && !sink_maybe {
                    unsafe {
                        sift_f2as_pg_err_raise(
                            0,
                            ptr::null_mut(),
                            0,
                            c"a qual of the aggregate cannot be decided on the stored values"
                                .as_ptr(),
                            c"Run the statement with sift.enable_agg = off: the heap decides such a qual."
                                .as_ptr(),
                            err,
                        );
                    }
                    break;
                }
                if v == V_YES {
                    live[r >> 6] |= 1u64 << (r & 63);
                } else if v == V_MAYBE {
                    maybe[r >> 6] |= 1u64 << (r & 63);
                }
            }
        }
        if !err_failed(err) {
            let batch = CF2Batch {
                views: sc.views,
                tid: sc.tid,
                live: live.as_ptr(),
                scores: ptr::null(),
                maybe: maybe.as_ptr(),
                part: unsafe { rd_off(s, OFF_S_PART) },
                n: hi as c_int,
                _pad0: 0,
                load_leaves: ptr::null(),
                load_elems: ptr::null(),
                leaf_zone: ptr::null(),
                load_ctx: ptr::null_mut(),
            };
            unsafe { sift_f2as_pg_call_f2_sink(s, &batch, err) };
        }
        if !kept {
            unsafe { sift_host_pg_mcxt_delete(gr_copy.cx, err) };
        }
    }
}
