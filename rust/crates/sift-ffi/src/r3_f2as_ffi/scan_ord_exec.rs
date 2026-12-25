//! Rust-migrated ordered-scan execution (`ord_sink`, `ord_cur_load`, `ord_slab_seek`,
//! `ord_part_cursors`, `ord_begin_init`, `ord_emit_row`, `scan_prepare`, `scan_sort`),
//! eliminating `f2as_hooks_ext.c`, `f2as_cursor_hooks.c`, and `f2as_stream_hooks.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_abi::SiftErrBuf;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_f2_agg::scan::{OrdWin, push_unique_leaf};

use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::prune_ffi::{
    CF2TimeWin, sift_f2_entry_overlaps, sift_f2_part_meets_time, sift_f2_part_overlaps,
};
use crate::f2d_storage_ffi::pull_prune_ffi::sift_f2_time_window_clean_flags;
use crate::f2d_storage_ffi::view_api::{sift_f2_decode_payloads, sift_f2_decode_view};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::{host_alloc_in, host_realloc_ptr};
use crate::r3_f2as_ffi::pg_leaf::{
    CF2Batch, CSiftLazyGranule, CSiftPlanPartList, OFF_PLAN_MVER, OFF_PLAN_PARTITIONS,
    OFF_PLAN_PARTLISTS, OFF_PLAN_TAILS, rd_off, sift_f2agg_mcxt_create, sift_f2as_pg_cdi_map_patch,
    sift_f2as_pg_col_rel, sift_f2as_pg_f2_rel, sift_f2as_pg_frontier_scan_span,
    sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open, sift_f2as_pg_ord_form_tuple,
    sift_f2as_pg_ord_part_open, sift_f2as_pg_ord_qsort_rows, sift_f2as_pg_ord_scan_slab,
    sift_f2as_pg_ord_sink_fn, sift_f2as_pg_ord_slab_seek, sift_f2as_pg_ord_sort_slot_put,
    sift_f2as_pg_pending_head, sift_f2as_pg_phase, sift_f2as_pg_pin_open,
    sift_f2as_pg_pin_slot_detach, sift_f2as_pg_scan_count, sift_f2as_pg_scan_emit_tid,
    sift_f2as_pg_scan_plan_get, sift_f2as_pg_scan_prepare_run, sift_f2as_pg_scan_sort_drain_begin,
    sift_f2as_pg_scan_sort_end_pg, sift_f2as_pg_scan_sort_put_row, sift_f2as_pg_slab_wanted,
    sift_f2as_pg_stage_plan_init, sift_f2as_pg_tuplesort_op, sift_f2as_pg_view_datum_idx,
    sift_r3_pg_mcxt_switch, wr_off,
};
use crate::r3_f2as_ffi::scan_ord_cursor::{COrdRow, ord_cur_granule, ord_cur_init};
use crate::r3_f2as_ffi::scan_rescan::{
    rescan_begin_impl, rescan_granule_impl, rescan_part_ok_impl,
};
use crate::r3_f2as_ffi::{err_failed, sift_host_pg_mcxt_reset};

const OFF_SCAN_INDEX_REL: usize = 8;
const OFF_SCAN_SNAP: usize = 16;
const OFF_SCAN_OPAQUE: usize = 56;
const OFF_SCAN_XS_ITUPDESC: usize = 80;

const OFF_S_SINK: usize = 8;
const OFF_S_SINK_ARG: usize = 16;
const OFF_S_PART: usize = 80;
const OFF_S_CANDS: usize = 88;
const OFF_S_SINK_LEAVES: usize = 104;
const OFF_S_NSINK_LEAVES: usize = 112;
const OFF_S_SINK_MAYBE: usize = 116;
const OFF_S_CX: usize = 128;
const OFF_S_KEYS: usize = 176;
const OFF_S_TIME: usize = 2000;
const OFF_S_POSSIBLE: usize = 2040;
const OFF_S_PREPARED: usize = 2041;
const OFF_S_RECHECK_ALL: usize = 2043;
const OFF_S_ITUPDESC: usize = 2048;
const OFF_S_NRET: usize = 2076;
const OFF_S_RET_ATT: usize = 2080;
const OFF_S_RET_LEAF: usize = 2208;
const OFF_S_SORT: usize = 2352;
const OFF_S_COMPILED: usize = 3944;
const OFF_S_SURVEY: usize = 4038;
const OFF_S_ROWCMP: usize = 4096;
const OFF_S_NROWCMP: usize = 5408;
const OFF_S_ROWWIN_LO: usize = 5412;
const OFF_S_ROWWIN_HI: usize = 5414;
const OFF_S_ROWWIN_KEEP: usize = 5416;
const OFF_S_ROWWIN_FWD: usize = 5418;
const OFF_S_ROWWIN_END: usize = 5420;
const ROW_BOUND_SIZE: usize = 328;

const OFF_OS_S: usize = 0;
const OFF_OS_REL: usize = 8;
const OFF_OS_SNAP: usize = 16;
const OFF_OS_PLAN: usize = 24;
const OFF_OS_F: usize = 32;
const OFF_OS_SCHEMA: usize = 40;
const OFF_OS_STAGED_PX: usize = 48;
const OFF_OS_RC: usize = 56;
const OFF_OS_NKEY: usize = 64;
const OFF_OS_KEY_LEAF: usize = 68;
const OFF_OS_NULLS_FIRST: usize = 80;
const OFF_OS_DESC: usize = 83;
const OFF_OS_LEAVES: usize = 88;
const OFF_OS_NLEAVES: usize = 228;
const OFF_OS_ALL_LEAVES: usize = 232;
const OFF_OS_NALL_LEAVES: usize = 372;
const OFF_OS_BYREF_LEAVES: usize = 376;
const OFF_OS_NBYREF_LEAVES: usize = 504;
const OFF_OS_RET_SLOT: usize = 508;
const OFF_OS_NRET_BYVAL: usize = 636;
const OFF_OS_STRIDE: usize = 640;
const OFF_OS_WINDOW_ROWS: usize = 648;
const OFF_OS_PLO: usize = 656;
const OFF_OS_PHI: usize = 660;
const OFF_OS_PART: usize = 664;
const OFF_OS_FWD: usize = 668;
const OFF_OS_ENDED: usize = 669;
const OFF_OS_PCX: usize = 672;
const OFF_OS_ROWCX: usize = 680;
const OFF_OS_MAT_CX: usize = 688;
const OFF_OS_MAT_VALID: usize = 708;
const OFF_OS_CUR: usize = 880;
const OFF_OS_NCUR: usize = 888;
const OFF_OS_HEAP: usize = 896;
const OFF_OS_NHEAP: usize = 904;
const OFF_OS_LAST: usize = 908;
const OFF_OS_ITUP_OK: usize = 912;
const ORD_STREAM_SIZE: usize = 952;

const ORD_CURSOR_SIZE: usize = 608;
const OFF_C_OS: usize = 0;
const OFF_C_PIN: usize = 8;
const OFF_C_PIN_SLOT: usize = 16;
const OFF_C_PCX_PP: usize = 56;
const OFF_C_CANDS: usize = 264;
const OFF_C_E: usize = 272;
const OFF_C_D: usize = 280;
const OFF_C_PX: usize = 288;
const OFF_C_TV: usize = 296;
const OFF_C_MANIFEST_VER: usize = 304;
const OFF_C_L0_HEAD: usize = 312;
const OFF_C_CACHED: usize = 316;
const OFF_C_SPANS: usize = 320;
const OFF_C_SPAN_ENDS: usize = 456;
const OFF_C_NGRAN: usize = 468;
const OFF_C_LOADED: usize = 472;
const OFF_C_WIN: usize = 476;
const OFF_C_ROWS: usize = 488;
const OFF_C_NROWS: usize = 496;
const OFF_C_CAP: usize = 500;
const OFF_C_SLAB_SORT: usize = 512;
const OFF_C_SLAB_PUT: usize = 520;
const OFF_C_SLAB_GET: usize = 528;
const OFF_C_SLAB_NROWS: usize = 536;
const OFF_C_SLAB_POS: usize = 544;
const OFF_C_SLAB_CURSOR: usize = 552;
const OFF_C_SLAB_FWD: usize = 560;
const OFF_C_SLAB_SORTING: usize = 561;
const OFF_C_SLAB_SLOT_VALID: usize = 562;

const SIFT_KOP_LT: u32 = 2;
const SIFT_KOP_GT: u32 = 4;
const SIFT_KOP_GE: u32 = 5;
const OFF_ORDROW_RET: usize = 48;
const SIFT_F2_MAX_RANGES: c_int = 16;
const OFF_COLREL_SCHEMA: usize = 8;

#[inline]
fn batch_rows(b: &CF2Batch) -> c_int {
    let words = (b.n.max(0) as usize).div_ceil(64);
    let mut tot = 0u32;
    for w in 0..words {
        let bits = unsafe { *b.live.add(w) | *b.maybe.add(w) };
        tot += bits.count_ones();
    }
    tot as c_int
}

#[inline]
unsafe fn leaf_add_arr(leaves: *mut c_int, nleaves: *mut c_int, leaf: c_int) {
    let mut n = unsafe { *nleaves } as usize;
    let buf = unsafe { slice::from_raw_parts_mut(leaves, n + 1) };
    push_unique_leaf(buf, &mut n, leaf);
    unsafe { *nleaves = n as c_int };
}

/// Rust-migrated `ord_sink` (replaces `f2as_hooks_ext.c`).
pub(crate) unsafe fn ord_sink_impl(arg: *mut c_void, b_ptr: *const CF2Batch, err: *mut SiftErrBuf) {
    let c = arg;
    let os = unsafe { rd_off::<*mut c_void>(c, OFF_C_OS) };
    let s = unsafe { rd_off::<*mut c_void>(os, OFF_OS_S) };
    let b = unsafe { &*b_ptr };
    let sort_ptr = unsafe { rd_off::<*mut c_void>(s, OFF_S_SORT) };
    let slab_sorting = unsafe { rd_off::<bool>(c, OFF_C_SLAB_SORTING) };
    let to_sort = !sort_ptr.is_null() || slab_sorting;
    let cur_nrows = unsafe { rd_off::<c_int>(c, OFF_C_NROWS) };
    let nlive = if to_sort {
        1
    } else {
        cur_nrows + batch_rows(b)
    };
    let cap = unsafe { rd_off::<c_int>(c, OFF_C_CAP) };
    let stride = unsafe { rd_off::<usize>(os, OFF_OS_STRIDE) };
    if nlive > cap {
        let old_rows = unsafe { rd_off::<*mut c_void>(c, OFF_C_ROWS) };
        let pcx = unsafe { rd_off::<*mut HostMemCtx>(os, OFF_OS_PCX) };
        let bytes = (nlive as usize) * stride;
        let new_rows = if old_rows.is_null() {
            unsafe { host_alloc_in(pcx, bytes, 8, false) }
        } else {
            unsafe { host_realloc_ptr(old_rows, bytes) }
        };
        unsafe {
            wr_off(c, OFF_C_ROWS, new_rows);
            wr_off(c, OFF_C_CAP, nlive);
        }
    }
    let rows_base = unsafe { rd_off::<*mut u8>(c, OFF_C_ROWS) };
    let recheck_all = unsafe { rd_off::<bool>(s, OFF_S_RECHECK_ALL) };
    let nkey = unsafe { rd_off::<c_int>(os, OFF_OS_NKEY) }.max(0) as usize;
    let key_leaf = unsafe { os.cast::<u8>().add(OFF_OS_KEY_LEAF).cast::<c_int>() };
    let nrowcmp = unsafe { rd_off::<c_int>(s, OFF_S_NROWCMP) }.max(0) as usize;
    let nret = unsafe { rd_off::<c_int>(s, OFF_S_NRET) }.max(0) as usize;
    let ret_leaf = unsafe { s.cast::<u8>().add(OFF_S_RET_LEAF).cast::<c_int>() };
    let ret_att = unsafe { s.cast::<u8>().add(OFF_S_RET_ATT).cast::<c_int>() };
    let ret_slot = unsafe { os.cast::<u8>().add(OFF_OS_RET_SLOT).cast::<c_int>() };
    let schema = unsafe { &*rd_off::<*const CSiftColSchema>(os, OFF_OS_SCHEMA) };
    let itupdesc = unsafe { rd_off::<*const c_void>(s, OFF_S_ITUPDESC) };
    let words = (b.n.max(0) as usize).div_ceil(64);
    for w in 0..words {
        let mut bits = unsafe { *b.live.add(w) | *b.maybe.add(w) };
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + bit;
            let idx = unsafe { rd_off::<c_int>(c, OFF_C_NROWS) };
            unsafe { wr_off(c, OFF_C_NROWS, idx + 1) };
            let o_ptr = unsafe { rows_base.add((idx as usize) * stride) };
            let o = unsafe { &mut *o_ptr.cast::<COrdRow>() };
            o.tid = unsafe { *b.tid.add(r) };
            let mb = unsafe { (*b.maybe.add(w) >> (r & 63)) & 1 };
            o.maybe = u8::from(mb != 0 || recheck_all);
            o.row_idx = r as u32;
            o.knull = 0;
            o.retnull = 0;
            for k in 0..nkey {
                let lf = unsafe { *key_leaf.add(k) } as usize;
                let cv = unsafe { &*b.views.add(lf) };
                let isnull = unsafe { *cv.isnull.add(r) };
                o.key[k] = if isnull { 0 } else { unsafe { *cv.i.add(r) } };
                o.knull |= u8::from(isnull) << k;
            }
            let mut acc = true;
            for j in 0..nrowcmp {
                if !acc {
                    break;
                }
                let rb = unsafe { s.cast::<u8>().add(OFF_S_ROWCMP + j * ROW_BOUND_SIZE) };
                let rb_op = unsafe { rd_off::<u32>(rb.cast(), 0) };
                let rb_n = unsafe { rd_off::<c_int>(rb.cast(), 4) }.max(0) as usize;
                let mut cmp = 0i32;
                for k in 0..rb_n {
                    if cmp != 0 {
                        break;
                    }
                    if ((o.knull >> k) & 1) != 0 {
                        acc = false;
                        break;
                    }
                    let rv = unsafe { rd_off::<i64>(rb.add(8 + k * 40 + 8).cast(), 0) };
                    cmp = if o.key[k] < rv {
                        -1
                    } else if o.key[k] > rv {
                        1
                    } else {
                        0
                    };
                }
                if acc {
                    let pass = match rb_op {
                        SIFT_KOP_GT => cmp > 0,
                        SIFT_KOP_GE => cmp >= 0,
                        SIFT_KOP_LT => cmp < 0,
                        _ => cmp <= 0,
                    };
                    if !pass {
                        acc = false;
                    }
                }
            }
            if !acc {
                unsafe { wr_off(c, OFF_C_NROWS, idx) };
                continue;
            }
            if !sort_ptr.is_null() {
                unsafe {
                    sift_f2as_pg_phase(9);
                    sift_f2as_pg_ord_sort_slot_put(
                        os,
                        c,
                        false,
                        o_ptr.cast(),
                        b_ptr,
                        r as c_int,
                        err,
                    );
                    wr_off(c, OFF_C_NROWS, 0i32);
                }
                if err_failed(err) {
                    return;
                }
                continue;
            }
            if slab_sorting {
                unsafe {
                    sift_f2as_pg_ord_sort_slot_put(
                        os,
                        c,
                        true,
                        o_ptr.cast(),
                        b_ptr,
                        r as c_int,
                        err,
                    );
                    let sn = rd_off::<i64>(c, OFF_C_SLAB_NROWS);
                    wr_off(c, OFF_C_SLAB_NROWS, sn + 1);
                    wr_off(c, OFF_C_NROWS, 0i32);
                }
                if err_failed(err) {
                    return;
                }
                continue;
            }
            let ret_arr = unsafe { o_ptr.add(OFF_ORDROW_RET).cast::<u64>() };
            for j in 0..nret {
                let slot = unsafe { *ret_slot.add(j) };
                if slot >= 0 {
                    let lf = unsafe { *ret_leaf.add(j) } as usize;
                    let att = unsafe { *ret_att.add(j) };
                    let ok = unsafe {
                        sift_f2as_pg_view_datum_idx(
                            schema.cols.add(lf).cast(),
                            b.views.add(lf),
                            r as c_int,
                            ret_arr.add(slot as usize),
                            itupdesc,
                            att - 1,
                            err,
                        )
                    };
                    if err_failed(err) {
                        return;
                    }
                    if !ok {
                        o.retnull |= 1u32 << j;
                    }
                }
            }
        }
    }
}

/// Rust-migrated `ord_cur_load`.
pub(crate) unsafe fn ord_cur_load_impl(
    os: *mut c_void,
    c: *mut c_void,
    gi: u32,
    lo: u16,
    hi: u16,
    keep: c_int,
    fwd: bool,
    err: *mut SiftErrBuf,
) {
    let s = unsafe { rd_off::<*mut c_void>(os, OFF_OS_S) };
    let scx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_S_CX) };
    let old = unsafe { sift_r3_pg_mcxt_switch(scx) };
    unsafe {
        wr_off(c, OFF_C_NROWS, 0i32);
        wr_off(c, OFF_C_WIN, OrdWin { gi, lo, hi });
        wr_off(c, OFF_C_LOADED, true);
        wr_off(s, OFF_S_SINK_ARG, c);
        wr_off(s, OFF_S_PART, rd_off::<*const c_void>(c, OFF_C_D));
    }
    let pin = unsafe { rd_off::<*mut c_void>(c, OFF_C_PIN) };
    let rel = unsafe { rd_off::<*mut c_void>(os, OFF_OS_REL) };
    let f = unsafe { rd_off::<*const CSiftF2Rel>(os, OFF_OS_F) };
    let schema = unsafe { rd_off::<*const CSiftColSchema>(os, OFF_OS_SCHEMA) };
    let snap = unsafe { rd_off::<*mut c_void>(os, OFF_OS_SNAP) };
    let e = unsafe { rd_off::<*const CSiftPartitionEntry>(c, OFF_C_E) };
    let px = unsafe { rd_off::<*const c_void>(c, OFF_C_PX) };
    if pin.is_null() {
        let sort_ptr = unsafe { rd_off::<*mut c_void>(s, OFF_S_SORT) };
        let itup_ok = unsafe { rd_off::<bool>(os, OFF_OS_ITUP_OK) };
        let tv = unsafe { rd_off::<*const CSiftPartTailView>(c, OFF_C_TV) };
        let win_rows = unsafe { rd_off::<c_int>(os, OFF_OS_WINDOW_ROWS) } as u64;
        let l0_head = unsafe { rd_off::<u32>(c, OFF_C_L0_HEAD) };
        let use_slab_sort = sort_ptr.is_null()
            && (!itup_ok || (!tv.is_null() && unsafe { (*tv).l0_rows } > win_rows));
        if use_slab_sort {
            unsafe {
                wr_off(c, OFF_C_SLAB_SORTING, true);
                wr_off(c, OFF_C_SLAB_FWD, fwd);
                wr_off(c, OFF_C_SLAB_NROWS, 0i64);
                wr_off(c, OFF_C_SLAB_POS, 0i64);
                wr_off(c, OFF_C_SLAB_CURSOR, -1i64);
                wr_off(c, OFF_C_SLAB_SLOT_VALID, false);
                if !itup_ok {
                    wr_off(
                        s,
                        OFF_S_SINK_LEAVES,
                        os.cast::<u8>().add(OFF_OS_ALL_LEAVES).cast::<c_int>(),
                    );
                    wr_off(
                        s,
                        OFF_S_NSINK_LEAVES,
                        rd_off::<c_int>(os, OFF_OS_NALL_LEAVES),
                    );
                }
                sift_f2as_pg_ord_scan_slab(rel, s, f, schema, e, l0_head, px, snap, err);
                wr_off(
                    s,
                    OFF_S_SINK_LEAVES,
                    os.cast::<u8>().add(OFF_OS_LEAVES).cast::<c_int>(),
                );
                wr_off(s, OFF_S_NSINK_LEAVES, rd_off::<c_int>(os, OFF_OS_NLEAVES));
                wr_off(c, OFF_C_SLAB_SORTING, false);
            }
            if !err_failed(err) {
                let ssort = unsafe { rd_off::<*mut c_void>(c, OFF_C_SLAB_SORT) };
                if !ssort.is_null() {
                    unsafe { sift_f2as_pg_tuplesort_op(ssort, 0, err) };
                }
            }
        } else {
            unsafe { sift_f2as_pg_ord_scan_slab(rel, s, f, schema, e, l0_head, px, snap, err) };
            if !err_failed(err) && sort_ptr.is_null() {
                let nr = unsafe { rd_off::<c_int>(c, OFF_C_NROWS) };
                if nr > 1 {
                    let rows = unsafe { rd_off::<*mut c_void>(c, OFF_C_ROWS) };
                    let stride = unsafe { rd_off::<usize>(os, OFF_OS_STRIDE) };
                    unsafe { sift_f2as_pg_ord_qsort_rows(rows, nr as usize, stride, os) };
                }
            }
        }
    } else if unsafe { rd_off::<bool>(c, OFF_C_CACHED) } {
        let rc = unsafe {
            rd_off::<*mut crate::r3_f2as_ffi::scan_rescan::SiftRescanScan>(os, OFF_OS_RC)
        };
        let tv = unsafe { rd_off::<*const c_void>(c, OFF_C_TV) };
        let mver = unsafe { rd_off::<u64>(c, OFF_C_MANIFEST_VER) };
        let g = unsafe { ord_cur_granule(c, gi) };
        unsafe { rescan_granule_impl(rel, s, rc, schema.cast(), pin, tv, mver, g, px, snap, err) };
    } else {
        let g = unsafe { ord_cur_granule(c, gi) };
        let pp = unsafe { c.cast::<u8>().add(OFF_C_PCX_PP).cast::<c_void>() };
        unsafe {
            wr_off(s, OFF_S_CANDS, rd_off::<*const c_void>(c, OFF_C_CANDS));
            wr_off(s, OFF_S_ROWWIN_LO, lo);
            wr_off(s, OFF_S_ROWWIN_HI, hi);
            wr_off(s, OFF_S_ROWWIN_KEEP, keep as u16);
            wr_off(s, OFF_S_ROWWIN_FWD, fwd);
            wr_off(s, OFF_S_ROWWIN_END, if fwd { hi } else { lo });
            sift_f2as_pg_frontier_scan_span(
                rel,
                s,
                schema.cast(),
                pin,
                pp,
                g,
                g + 1,
                px,
                snap,
                err,
            );
        }
        if !err_failed(err) {
            let end = unsafe { rd_off::<u16>(s, OFF_S_ROWWIN_END) };
            let mut win = unsafe { rd_off::<OrdWin>(c, OFF_C_WIN) };
            if fwd {
                win.hi = end;
            } else {
                win.lo = end;
            }
            unsafe {
                wr_off(c, OFF_C_WIN, win);
                wr_off(s, OFF_S_ROWWIN_LO, 0u16);
                wr_off(s, OFF_S_ROWWIN_HI, 0u16);
                wr_off(s, OFF_S_ROWWIN_KEEP, 0u16);
                wr_off(s, OFF_S_ROWWIN_FWD, false);
                wr_off(s, OFF_S_ROWWIN_END, 0u16);
                wr_off(s, OFF_S_CANDS, ptr::null::<c_void>());
            }
        }
    }
    unsafe { sift_r3_pg_mcxt_switch(old) };
}

/// Rust-migrated `ord_slab_restore`.
pub(crate) unsafe fn ord_slab_restore_impl(c: *mut c_void, slab_cursor: i64, err: *mut SiftErrBuf) {
    let ssort = unsafe { rd_off::<*mut c_void>(c, OFF_C_SLAB_SORT) };
    if slab_cursor >= 0 {
        unsafe { sift_f2as_pg_tuplesort_op(ssort, 3, err) };
        if !err_failed(err) {
            unsafe { wr_off(c, OFF_C_SLAB_CURSOR, slab_cursor) };
        }
    } else {
        unsafe { sift_f2as_pg_tuplesort_op(ssort, 1, err) };
        if !err_failed(err) {
            unsafe { wr_off(c, OFF_C_SLAB_CURSOR, -1i64) };
        }
    }
}

/// Rust-migrated `ord_slab_seek`.
pub(crate) unsafe fn ord_slab_seek_impl(
    os: *mut c_void,
    c: *mut c_void,
    want: i64,
    err: *mut SiftErrBuf,
) {
    let cur = unsafe { rd_off::<i64>(c, OFF_C_SLAB_CURSOR) };
    let valid = unsafe { rd_off::<bool>(c, OFF_C_SLAB_SLOT_VALID) };
    if cur != want || !valid {
        unsafe { sift_f2as_pg_ord_slab_seek(os, c, want, err) };
    }
}

/// Rust-migrated `ord_end_slabs`.
pub(crate) unsafe fn ord_end_slabs_impl(os: *mut c_void, err: *mut SiftErrBuf) {
    let ncur = unsafe { rd_off::<c_int>(os, OFF_OS_NCUR) }.max(0) as usize;
    let base = unsafe { rd_off::<*mut u8>(os, OFF_OS_CUR) };
    for i in 0..ncur {
        let c = unsafe { base.add(i * ORD_CURSOR_SIZE).cast::<c_void>() };
        let ssort = unsafe { rd_off::<*mut c_void>(c, OFF_C_SLAB_SORT) };
        if !ssort.is_null() {
            let sput = unsafe { rd_off::<*mut c_void>(c, OFF_C_SLAB_PUT) };
            let sget = unsafe { rd_off::<*mut c_void>(c, OFF_C_SLAB_GET) };
            unsafe {
                sift_f2as_pg_scan_sort_end_pg(ssort, sput, sget, err);
                wr_off(c, OFF_C_SLAB_SORT, ptr::null_mut::<c_void>());
            }
            if err_failed(err) {
                return;
            }
        }
    }
}

/// Rust-migrated `ord_part_cursors`.
pub(crate) unsafe fn ord_part_cursors_impl(
    os: *mut c_void,
    idx: c_int,
    first: c_int,
    end: c_int,
    err: *mut SiftErrBuf,
) {
    unsafe { ord_end_slabs_impl(os, err) };
    if err_failed(err) {
        return;
    }
    unsafe { wr_off(os, OFF_OS_MAT_VALID, false) };
    let mat_cx = unsafe { rd_off::<*mut HostMemCtx>(os, OFF_OS_MAT_CX) };
    if !mat_cx.is_null() {
        unsafe { sift_host_pg_mcxt_reset(mat_cx, err) };
        if err_failed(err) {
            return;
        }
    }
    let pcx = unsafe { rd_off::<*mut HostMemCtx>(os, OFF_OS_PCX) };
    unsafe { sift_host_pg_mcxt_reset(pcx, err) };
    if err_failed(err) {
        return;
    }
    unsafe {
        wr_off(os, OFF_OS_NCUR, 0i32);
        wr_off(os, OFF_OS_NHEAP, 0i32);
        wr_off(os, OFF_OS_LAST, -1i32);
    }
    let s = unsafe { rd_off::<*mut c_void>(os, OFF_OS_S) };
    let plan = unsafe { rd_off::<*const c_void>(os, OFF_OS_PLAN) };
    let iu = idx as usize;
    let e = unsafe { rd_off::<*const CSiftPartitionEntry>(plan, OFF_PLAN_PARTITIONS).add(iu) };
    let list = unsafe { &*rd_off::<*const CSiftPlanPartList>(plan, OFF_PLAN_PARTLISTS).add(iu) };
    let tv = unsafe { rd_off::<*const CSiftPartTailView>(plan, OFF_PLAN_TAILS).add(iu) };
    let mver = unsafe { rd_off::<u64>(plan, OFF_PLAN_MVER) };
    let keys = unsafe { s.cast::<u8>().add(OFF_S_KEYS).cast::<c_void>() };
    if !unsafe { sift_f2_entry_overlaps(e.cast(), keys.cast()) } {
        return;
    }
    let cd_flags = if unsafe { (*tv).has_col_delta } {
        unsafe { (*tv).col_delta[0] as u16 }
    } else {
        0
    };
    let time_ptr = unsafe { s.cast::<u8>().add(OFF_S_TIME).cast::<CF2TimeWin>() };
    let win = unsafe { sift_f2_time_window_clean_flags(cd_flags, time_ptr) };
    let in_window =
        unsafe { crate::f2d_storage_ffi::prune_ffi::sift_f2_entry_meets_time(e.cast(), &win) };
    let old = unsafe { sift_r3_pg_mcxt_switch(pcx) };
    let rel = unsafe { rd_off::<*mut c_void>(os, OFF_OS_REL) };
    let snap = unsafe { rd_off::<*mut c_void>(os, OFF_OS_SNAP) };
    let staged_px = unsafe { rd_off::<*const c_void>(os, OFF_OS_STAGED_PX) };
    let rc = unsafe { rd_off::<*mut c_void>(os, OFF_OS_RC) };
    let win_rows = unsafe { rd_off::<c_int>(os, OFF_OS_WINDOW_ROWS) } as u64;
    let cap = ((end - first + 1).max(1)) as usize;
    unsafe {
        let cur = host_alloc_in(pcx, cap * ORD_CURSOR_SIZE, 8, true);
        let heap = host_alloc_in(pcx, cap * size_of::<c_int>(), 4, false);
        wr_off(os, OFF_OS_CUR, cur);
        wr_off(os, OFF_OS_HEAP, heap);
        crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_ord_reg_release(pcx, os, err);
    }
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    let survey = unsafe { rd_off::<bool>(s, OFF_S_SURVEY) };
    let want_slab =
        first == 0 && !survey && unsafe { sift_f2as_pg_slab_wanted(rel, s, e, tv, err) };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    if in_window || want_slab {
        let px = unsafe {
            sift_f2as_pg_pending_head(rel, (*e).part_id, (*tv).pd_head, snap, staged_px, err)
        };
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return;
        }
        let cur_base = unsafe { rd_off::<*mut u8>(os, OFF_OS_CUR) };
        if want_slab {
            let ncur = unsafe { rd_off::<c_int>(os, OFF_OS_NCUR) };
            let c = unsafe {
                cur_base
                    .add((ncur as usize) * ORD_CURSOR_SIZE)
                    .cast::<c_void>()
            };
            unsafe {
                ord_cur_init(os, c, e.cast(), ptr::null(), px);
                wr_off(c, OFF_C_TV, tv);
                wr_off(c, OFF_C_MANIFEST_VER, mver);
                wr_off(c, OFF_C_L0_HEAD, (*tv).l0_head);
                wr_off(os, OFF_OS_NCUR, ncur + 1);
            }
        }
        for p in first..end {
            let d = unsafe { list.parts.add(p as usize) };
            if !in_window
                || !unsafe { sift_f2_part_overlaps(d.cast(), keys.cast()) }
                || !unsafe { sift_f2_part_meets_time(d.cast(), &win) }
            {
                continue;
            }
            let ncur = unsafe { rd_off::<c_int>(os, OFF_OS_NCUR) };
            let c = unsafe {
                cur_base
                    .add((ncur as usize) * ORD_CURSOR_SIZE)
                    .cast::<c_void>()
            };
            unsafe {
                ord_cur_init(os, c, e.cast(), d.cast(), px);
                wr_off(c, OFF_C_TV, tv);
                wr_off(c, OFF_C_MANIFEST_VER, mver);
                wr_off(os, OFF_OS_NCUR, ncur + 1);
            }
            let pin =
                unsafe { sift_f2as_pg_pin_open(rel, d, (*e).part_id as u32, true, false, err) };
            if err_failed(err) || pin.is_null() {
                break;
            }
            let nspans = unsafe { sift_f2as_pg_ord_part_open(os, c, pin, d, pcx, err) };
            if err_failed(err) {
                break;
            }
            let cached = nspans > 0
                && win_rows >= u64::from(unsafe { (*d).nrows })
                && !rc.is_null()
                && unsafe { rescan_part_ok_impl(rel, e.cast(), tv.cast(), mver, pin.cast(), err) };
            if err_failed(err) {
                break;
            }
            unsafe { wr_off(c, OFF_C_CACHED, cached) };
            let mut ngran = 0u32;
            let open_ok = nspans > 0
                && (cached
                    || unsafe {
                        crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_ord_part_slot_open(
                            os, c, e, tv, mver, err,
                        )
                    });
            if err_failed(err) {
                break;
            }
            if open_ok {
                let items = unsafe { rd_off::<*const [u32; 2]>(c, OFF_C_SPANS) };
                let span_ends = if nspans > SIFT_F2_MAX_RANGES {
                    let se = unsafe {
                        host_alloc_in(pcx, (nspans as usize) * size_of::<u32>(), 4, false)
                    }
                    .cast::<u32>();
                    unsafe { wr_off(c, OFF_C_SPAN_ENDS, se) };
                    se
                } else {
                    ptr::null_mut()
                };
                for i in 0..nspans as usize {
                    let sp = unsafe { *items.add(i) };
                    ngran += sp[1] - sp[0];
                    if !span_ends.is_null() {
                        unsafe { *span_ends.add(i) = ngran };
                    }
                }
                unsafe {
                    wr_off(c, OFF_C_CANDS, rd_off::<*const c_void>(s, OFF_S_CANDS));
                    wr_off(s, OFF_S_CANDS, ptr::null::<c_void>());
                }
            }
            unsafe { wr_off(c, OFF_C_NGRAN, ngran) };
            if ngran == 0 {
                unsafe {
                    sift_f2as_pg_pin_slot_detach(
                        c.cast::<u8>().add(OFF_C_PIN_SLOT).cast(),
                        rd_off::<*mut c_void>(c, OFF_C_PIN),
                    );
                    wr_off(os, OFF_OS_NCUR, ncur);
                }
            }
        }
    }
    unsafe { sift_r3_pg_mcxt_switch(old) };
}

/// Rust-migrated `ord_begin_init`.
pub(crate) unsafe fn ord_begin_init_impl(
    scan: *mut c_void,
    fwd: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let s = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_OPAQUE) };
    let rel = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_INDEX_REL) };
    let scx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_S_CX) };
    let os = unsafe { host_alloc_in(scx, ORD_STREAM_SIZE, 8, true) };
    let old = unsafe { sift_r3_pg_mcxt_switch(scx) };
    unsafe { sift_f2as_pg_scan_count(scan, err) };
    if !err_failed(err) && unsafe { !rd_off::<bool>(s, OFF_S_PREPARED) } {
        unsafe { sift_f2as_pg_scan_prepare_run(scan, s, err) };
    }
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return ptr::null_mut();
    }
    let f = unsafe { sift_f2as_pg_f2_rel(rel, err) };
    let cr = if !err_failed(err) {
        unsafe { sift_f2as_pg_col_rel(rel, false, ptr::null_mut(), err) }
    } else {
        ptr::null()
    };
    let pcx = if !err_failed(err) {
        unsafe { sift_f2agg_mcxt_create(scx, c"sift f2 ordered partition".as_ptr(), err) }
    } else {
        ptr::null_mut()
    };
    let rowcx = if !err_failed(err) {
        unsafe { sift_f2agg_mcxt_create(scx, c"sift f2 ordered row".as_ptr(), err) }
    } else {
        ptr::null_mut()
    };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return ptr::null_mut();
    }
    let schema = unsafe { rd_off::<*const CSiftColSchema>(cr, OFF_COLREL_SCHEMA) };
    let snap = {
        let sn = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_SNAP) };
        if !sn.is_null() {
            sn
        } else {
            unsafe { crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_active_snap(err) }
        }
    };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return ptr::null_mut();
    }
    let nkey = unsafe { (*f).nkey };
    unsafe {
        wr_off(os, OFF_OS_S, s);
        wr_off(os, OFF_OS_REL, rel);
        wr_off(os, OFF_OS_SNAP, snap);
        wr_off(os, OFF_OS_F, f);
        wr_off(os, OFF_OS_SCHEMA, schema);
        wr_off(os, OFF_OS_FWD, fwd);
        wr_off(os, OFF_OS_LAST, -1i32);
        wr_off(os, OFF_OS_NKEY, nkey);
        wr_off(os, OFF_OS_PCX, pcx);
        wr_off(os, OFF_OS_ROWCX, rowcx);
    }
    let leaves = unsafe { os.cast::<u8>().add(OFF_OS_LEAVES).cast::<c_int>() };
    let nleaves = unsafe { os.cast::<u8>().add(OFF_OS_NLEAVES).cast::<c_int>() };
    let all_leaves = unsafe { os.cast::<u8>().add(OFF_OS_ALL_LEAVES).cast::<c_int>() };
    let nall_leaves = unsafe { os.cast::<u8>().add(OFF_OS_NALL_LEAVES).cast::<c_int>() };
    let byref_leaves = unsafe { os.cast::<u8>().add(OFF_OS_BYREF_LEAVES).cast::<c_int>() };
    let nbyref_leaves = unsafe { os.cast::<u8>().add(OFF_OS_NBYREF_LEAVES).cast::<c_int>() };
    let kl_arr = unsafe { os.cast::<u8>().add(OFF_OS_KEY_LEAF).cast::<c_int>() };
    let desc_arr = unsafe { os.cast::<u8>().add(OFF_OS_DESC).cast::<bool>() };
    let nf_arr = unsafe { os.cast::<u8>().add(OFF_OS_NULLS_FIRST).cast::<bool>() };
    for k in 0..nkey.max(0) as usize {
        let kl = c_int::from(unsafe { (*f).key_cols[k] });
        let sf = u32::from(unsafe { (*f).spec.sort_flags[k] });
        unsafe {
            *kl_arr.add(k) = kl;
            *desc_arr.add(k) = (sf & SIFT_KEY_DESC) != 0;
            *nf_arr.add(k) = (sf & SIFT_KEY_NULLS_FIRST) != 0;
            leaf_add_arr(leaves, nleaves, kl);
            leaf_add_arr(all_leaves, nall_leaves, kl);
        }
    }
    let nret = unsafe { rd_off::<c_int>(s, OFF_S_NRET) }.max(0) as usize;
    let itupdesc = unsafe { rd_off::<*const c_void>(s, OFF_S_ITUPDESC) };
    let ret_att = unsafe { s.cast::<u8>().add(OFF_S_RET_ATT).cast::<c_int>() };
    let ret_leaf = unsafe { s.cast::<u8>().add(OFF_S_RET_LEAF).cast::<c_int>() };
    let ret_slot = unsafe { os.cast::<u8>().add(OFF_OS_RET_SLOT).cast::<c_int>() };
    let mut itup_ok = true;
    let mut nret_byval = 0i32;
    for j in 0..nret {
        let att = unsafe { *ret_att.add(j) };
        let lf = unsafe { *ret_leaf.add(j) };
        let byval =
            unsafe { crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_tupdesc_byval(itupdesc, att - 1) };
        unsafe { leaf_add_arr(all_leaves, nall_leaves, lf) };
        if byval {
            unsafe {
                *ret_slot.add(j) = nret_byval;
                leaf_add_arr(leaves, nleaves, lf);
            }
            nret_byval += 1;
        } else {
            unsafe {
                *ret_slot.add(j) = -1;
                leaf_add_arr(byref_leaves, nbyref_leaves, lf);
            }
            itup_ok = false;
        }
    }
    unsafe {
        wr_off(os, OFF_OS_ITUP_OK, itup_ok);
        wr_off(os, OFF_OS_NRET_BYVAL, nret_byval);
    }
    if !itup_ok {
        let mcx = unsafe { sift_f2agg_mcxt_create(scx, c"sift f2 ordered mat".as_ptr(), err) };
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return ptr::null_mut();
        }
        unsafe { wr_off(os, OFF_OS_MAT_CX, mcx) };
    }
    let stride = OFF_ORDROW_RET + (nret_byval as usize) * size_of::<u64>();
    unsafe {
        wr_off(scan, OFF_SCAN_XS_ITUPDESC, itupdesc);
        wr_off(os, OFF_OS_STRIDE, stride);
        wr_off(s, OFF_S_SINK, sift_f2as_pg_ord_sink_fn());
        wr_off(s, OFF_S_SINK_LEAVES, leaves);
        wr_off(s, OFF_S_NSINK_LEAVES, *nleaves);
        wr_off(s, OFF_S_SINK_MAYBE, true);
    }
    if !unsafe { rd_off::<bool>(s, OFF_S_POSSIBLE) } {
        unsafe { wr_off(os, OFF_OS_ENDED, true) };
    } else {
        let mut staged_px = ptr::null();
        unsafe {
            sift_f2as_pg_stage_plan_init(rel, snap, scx, &mut staged_px, ptr::null_mut(), err);
        }
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return ptr::null_mut();
        }
        unsafe { wr_off(os, OFF_OS_STAGED_PX, staged_px) };
        if !unsafe { rd_off::<bool>(s, OFF_S_COMPILED) } {
            unsafe { crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_compile_preds(s, schema, err) };
            if err_failed(err) {
                unsafe { sift_r3_pg_mcxt_switch(old) };
                return ptr::null_mut();
            }
        }
        let rc = unsafe { rescan_begin_impl(s, f.cast(), schema.cast(), err) };
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return ptr::null_mut();
        }
        let mut plo = 0i32;
        let mut phi = -1i32;
        let plan = unsafe { sift_f2as_pg_scan_plan_get(rel, s, &mut plo, &mut phi, err) };
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return ptr::null_mut();
        }
        unsafe {
            wr_off(os, OFF_OS_RC, rc);
            wr_off(os, OFF_OS_PLAN, plan);
            wr_off(os, OFF_OS_PLO, plo);
            wr_off(os, OFF_OS_PHI, phi);
            wr_off(os, OFF_OS_PART, if fwd { plo - 1 } else { phi + 1 });
        }
    }
    unsafe { sift_r3_pg_mcxt_switch(old) };
    os
}

pub(crate) use crate::r3_f2as_ffi::scan_ord_emit::{
    ord_emit_row_impl, ord_sorted_gettuple_impl, scan_sort_end_impl, scan_sort_put_impl,
};
