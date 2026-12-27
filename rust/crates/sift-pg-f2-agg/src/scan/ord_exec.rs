//! Rust-migrated ordered-scan execution (`ord_sink`, `ord_cur_load`, `ord_slab_seek`,
//! `ord_part_cursors`, `ord_begin_init`, `ord_emit_row`, `scan_prepare`, `scan_sort`),
//! eliminating `f2as_hooks_ext.c`, `f2as_cursor_hooks.c`, and `f2as_stream_hooks.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::scan::{OrdWin, push_unique_leaf};

use crate::common::{err_failed, host_alloc_in, host_realloc_ptr, sift_host_pg_mcxt_reset};
use crate::leaf::pg_leaf::{
    CF2Batch, CSiftPlanPartList, OFF_PLAN_MVER, OFF_PLAN_PARTITIONS, OFF_PLAN_PARTLISTS,
    OFF_PLAN_TAILS, rd_off, sift_f2agg_mcxt_create, sift_f2as_pg_col_rel, sift_f2as_pg_f2_rel,
    sift_f2as_pg_frontier_scan_span, sift_f2as_pg_ord_part_open, sift_f2as_pg_ord_qsort_rows,
    sift_f2as_pg_ord_scan_slab, sift_f2as_pg_ord_sink_fn, sift_f2as_pg_ord_slab_seek,
    sift_f2as_pg_ord_sort_slot_put, sift_f2as_pg_pending_head, sift_f2as_pg_phase,
    sift_f2as_pg_pin_open, sift_f2as_pg_pin_slot_detach, sift_f2as_pg_scan_count,
    sift_f2as_pg_scan_plan_get, sift_f2as_pg_scan_prepare_run, sift_f2as_pg_scan_sort_end_pg,
    sift_f2as_pg_slab_wanted, sift_f2as_pg_stage_plan_init, sift_f2as_pg_tuplesort_op,
    sift_f2as_pg_view_datum_idx, sift_r3_pg_mcxt_switch, wr_off,
};
use crate::scan::ord_cursor::{COrdRow, ord_cur_granule, ord_cur_init};
use crate::scan::rescan::{rescan_begin_impl, rescan_granule_impl, rescan_part_ok_impl};
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2Rel, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::part::prune::{
    CF2TimeWin, sift_f2_entry_overlaps, sift_f2_part_meets_time, sift_f2_part_overlaps,
};
use sift_pg_f2_storage::storage::part::pull_prune::sift_f2_time_window_clean_flags;

const OFF_SCAN_INDEX_REL: usize = 8;
use crate::consts::{
    OFF_C_CACHED, OFF_C_D, OFF_C_E, OFF_C_LOADED, OFF_C_NGRAN, OFF_C_NROWS, OFF_C_OS, OFF_C_PCX_PP,
    OFF_C_PIN, OFF_C_PX, OFF_C_ROWS, OFF_C_SLAB_CURSOR, OFF_C_SLAB_FWD, OFF_C_SLAB_NROWS,
    OFF_C_SLAB_POS, OFF_C_SLAB_SLOT_VALID, OFF_C_SLAB_SORT, OFF_C_SPAN_ENDS, OFF_C_SPANS,
    OFF_C_WIN, OFF_COLREL_SCHEMA, OFF_ORDROW_RET, OFF_OS_ALL_LEAVES, OFF_OS_BYREF_LEAVES,
    OFF_OS_CUR, OFF_OS_DESC, OFF_OS_ENDED, OFF_OS_FWD, OFF_OS_HEAP, OFF_OS_ITUP_OK, OFF_OS_LAST,
    OFF_OS_MAT_CX, OFF_OS_MAT_VALID, OFF_OS_NALL_LEAVES, OFF_OS_NBYREF_LEAVES, OFF_OS_NCUR,
    OFF_OS_NHEAP, OFF_OS_NKEY, OFF_OS_NULLS_FIRST, OFF_OS_PART, OFF_OS_PCX, OFF_OS_PHI,
    OFF_OS_PLAN, OFF_OS_PLO, OFF_OS_REL, OFF_OS_RET_SLOT, OFF_OS_ROWCX, OFF_OS_S, OFF_OS_SCHEMA,
    OFF_OS_STRIDE, OFF_OS_WINDOW_ROWS, OFF_S_CANDS, OFF_S_CX, OFF_S_ITUPDESC, OFF_S_NRET,
    OFF_S_NROWCMP, OFF_S_NSINK_LEAVES, OFF_S_PART, OFF_S_PREPARED, OFF_S_RECHECK_ALL,
    OFF_S_RET_ATT, OFF_S_RET_LEAF, OFF_S_ROWCMP, OFF_S_SINK, OFF_S_SINK_ARG, OFF_S_SINK_LEAVES,
    OFF_S_SINK_MAYBE, OFF_S_SORT, OFF_S_SURVEY, OFF_SCAN_OPAQUE, OFF_SCAN_SNAP, ORD_CURSOR_SIZE,
    ROW_BOUND_SIZE,
};

const OFF_S_KEYS: usize = 176;
const OFF_S_TIME: usize = 2000;
const OFF_S_POSSIBLE: usize = 2040;
const OFF_S_COMPILED: usize = 3944;
const OFF_S_ROWWIN_LO: usize = 5412;
const OFF_S_ROWWIN_HI: usize = 5414;
const OFF_S_ROWWIN_KEEP: usize = 5416;
const OFF_S_ROWWIN_FWD: usize = 5418;
const OFF_S_ROWWIN_END: usize = 5420;

const OFF_OS_SNAP: usize = 16;
const OFF_OS_F: usize = 32;
const OFF_OS_STAGED_PX: usize = 48;
const OFF_OS_RC: usize = 56;
const OFF_OS_KEY_LEAF: usize = 68;
const OFF_OS_LEAVES: usize = 88;
const OFF_OS_NLEAVES: usize = 228;
const OFF_OS_NRET_BYVAL: usize = 636;
const ORD_STREAM_SIZE: usize = 952;

const OFF_C_PIN_SLOT: usize = 16;
const OFF_C_CANDS: usize = 264;
const OFF_C_TV: usize = 296;
const OFF_C_MANIFEST_VER: usize = 304;
const OFF_C_L0_HEAD: usize = 312;
const OFF_C_CAP: usize = 500;
const OFF_C_SLAB_PUT: usize = 520;
const OFF_C_SLAB_GET: usize = 528;
const OFF_C_SLAB_SORTING: usize = 561;

use sift_pg_f2_storage::consts::SIFT_KOP_LT;

use sift_pg_f2_storage::consts::SIFT_KOP_GT;

use sift_pg_f2_storage::consts::SIFT_KOP_GE;

use sift_pg_f2_storage::consts::SIFT_F2_MAX_RANGES;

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
unsafe fn leaf_add_arr(leaves: *mut c_int, nleaves: &mut c_int, leaf: c_int) {
    let mut n = *nleaves as usize;
    let buf = unsafe { slice::from_raw_parts_mut(leaves, n + 1) };
    push_unique_leaf(buf, &mut n, leaf);
    *nleaves = n as c_int;
}

/// Rust-migrated `ord_sink` (replaces `f2as_hooks_ext.c`).
pub(crate) unsafe fn ord_sink_impl(arg: *mut c_void, b_ptr: *const CF2Batch, err: *mut SiftErrBuf) {
    let c = arg;
    let os = unsafe { rd_off::<*mut c_void>(c, OFF_C_OS) };
    let (s, b) = unsafe { (rd_off::<*mut c_void>(os, OFF_OS_S), &*b_ptr) };
    let (sort_ptr, slab_sorting) = unsafe {
        (
            rd_off::<*mut c_void>(s, OFF_S_SORT),
            rd_off::<bool>(c, OFF_C_SLAB_SORTING),
        )
    };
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
    let key_leaf = unsafe { os.byte_add(OFF_OS_KEY_LEAF).cast::<c_int>() };
    let nrowcmp = unsafe { rd_off::<c_int>(s, OFF_S_NROWCMP) }.max(0) as usize;
    let nret = unsafe { rd_off::<c_int>(s, OFF_S_NRET) }.max(0) as usize;
    let (ret_leaf, ret_att, ret_slot, schema) = unsafe {
        (
            s.byte_add(OFF_S_RET_LEAF).cast::<c_int>(),
            s.byte_add(OFF_S_RET_ATT).cast::<c_int>(),
            os.byte_add(OFF_OS_RET_SLOT).cast::<c_int>(),
            &*rd_off::<*const CSiftColSchema>(os, OFF_OS_SCHEMA),
        )
    };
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
                let rb_op = unsafe { rd_off::<u32>(rb, 0) };
                let rb_n = unsafe { rd_off::<c_int>(rb, 4) }.max(0) as usize;
                let mut cmp = 0i32;
                for k in 0..rb_n {
                    if cmp != 0 {
                        break;
                    }
                    if ((o.knull >> k) & 1) != 0 {
                        acc = false;
                        break;
                    }
                    let rv = unsafe { rd_off::<i64>(rb.add(8 + k * 40 + 8), 0) };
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
                return_on_error!(err);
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
                return_on_error!(err);
                continue;
            }
            let ret_arr = unsafe { o_ptr.add(OFF_ORDROW_RET).cast::<u64>() };
            // SAFETY: `ret_slot` covers the input range.
            for (j, &slot) in unsafe { sift_pg_base::guard::opt_slice(ret_slot, nret) }
                .iter()
                .enumerate()
            {
                if slot >= 0 {
                    let lf = unsafe { *ret_leaf.add(j) } as usize;
                    let att = unsafe { *ret_att.add(j) };
                    let ok = unsafe {
                        sift_f2as_pg_view_datum_idx(
                            schema.cols.add(lf).cast(),
                            b.views.add(lf),
                            r as c_int,
                            ret_arr.add(slot as usize),
                            itupdesc.cast(),
                            att - 1,
                            err,
                        )
                    };
                    return_on_error!(err);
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
    let s = unsafe { rd_off::<*mut sift_abi::HostF2Scan>(os, OFF_OS_S) };
    let scx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_S_CX) };
    let old = unsafe { sift_r3_pg_mcxt_switch(scx) };
    unsafe {
        wr_off(c, OFF_C_NROWS, 0i32);
        wr_off(c, OFF_C_WIN, OrdWin { gi, lo, hi });
        wr_off(c, OFF_C_LOADED, true);
        wr_off(s, OFF_S_SINK_ARG, c);
        wr_off(s, OFF_S_PART, rd_off::<*const c_void>(c, OFF_C_D));
    }
    let (pin, rel, f, schema) = unsafe {
        (
            rd_off::<*mut c_void>(c, OFF_C_PIN),
            rd_off::<*mut c_void>(os, OFF_OS_REL),
            rd_off::<*const CSiftF2Rel>(os, OFF_OS_F),
            rd_off::<*const CSiftColSchema>(os, OFF_OS_SCHEMA),
        )
    };
    let (snap, e, px) = unsafe {
        (
            rd_off::<*mut sift_abi::HostSnap>(os, OFF_OS_SNAP),
            rd_off::<*const CSiftPartitionEntry>(c, OFF_C_E),
            rd_off::<*const sift_abi::HostPendingIndex>(c, OFF_C_PX),
        )
    };
    if pin.is_null() {
        let (sort_ptr, itup_ok, tv) = unsafe {
            (
                rd_off::<*mut c_void>(s, OFF_S_SORT),
                rd_off::<bool>(os, OFF_OS_ITUP_OK),
                rd_off::<*const CSiftPartTailView>(c, OFF_C_TV),
            )
        };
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
                        os.byte_add(OFF_OS_ALL_LEAVES).cast::<c_int>(),
                    );
                    wr_off(
                        s,
                        OFF_S_NSINK_LEAVES,
                        rd_off::<c_int>(os, OFF_OS_NALL_LEAVES),
                    );
                }
                sift_f2as_pg_ord_scan_slab(rel.cast(), s, f, schema, e, l0_head, px, snap, err);
                wr_off(
                    s,
                    OFF_S_SINK_LEAVES,
                    os.byte_add(OFF_OS_LEAVES).cast::<c_int>(),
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
            unsafe {
                sift_f2as_pg_ord_scan_slab(rel.cast(), s, f, schema, e, l0_head, px, snap, err)
            };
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
        let (rc, tv, mver) = unsafe {
            (
                rd_off::<*mut crate::scan::rescan::SiftRescanScan>(os, OFF_OS_RC),
                rd_off::<*const c_void>(c, OFF_C_TV),
                rd_off::<u64>(c, OFF_C_MANIFEST_VER),
            )
        };
        let g = unsafe { ord_cur_granule(c, gi) };
        unsafe {
            rescan_granule_impl(
                rel.cast(),
                s,
                rc,
                schema.cast(),
                pin,
                tv,
                mver,
                g,
                px,
                snap,
                err,
            )
        };
    } else {
        let g = unsafe { ord_cur_granule(c, gi) };
        let pp = unsafe { c.byte_add(OFF_C_PCX_PP) };
        unsafe {
            wr_off(s, OFF_S_CANDS, rd_off::<*const c_void>(c, OFF_C_CANDS));
            wr_off(s, OFF_S_ROWWIN_LO, lo);
            wr_off(s, OFF_S_ROWWIN_HI, hi);
            wr_off(s, OFF_S_ROWWIN_KEEP, keep as u16);
            wr_off(s, OFF_S_ROWWIN_FWD, fwd);
            wr_off(s, OFF_S_ROWWIN_END, if fwd { hi } else { lo });
            sift_f2as_pg_frontier_scan_span(
                rel.cast(),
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
            return_on_error!(err);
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
    return_on_error!(err);
    unsafe { wr_off(os, OFF_OS_MAT_VALID, false) };
    let mat_cx = unsafe { rd_off::<*mut HostMemCtx>(os, OFF_OS_MAT_CX) };
    if !mat_cx.is_null() {
        unsafe { sift_host_pg_mcxt_reset(mat_cx, err) };
        return_on_error!(err);
    }
    let pcx = unsafe { rd_off::<*mut HostMemCtx>(os, OFF_OS_PCX) };
    unsafe { sift_host_pg_mcxt_reset(pcx, err) };
    return_on_error!(err);
    unsafe {
        wr_off(os, OFF_OS_NCUR, 0i32);
        wr_off(os, OFF_OS_NHEAP, 0i32);
        wr_off(os, OFF_OS_LAST, -1i32);
    }
    let s = unsafe { rd_off::<*mut c_void>(os, OFF_OS_S) };
    let plan = unsafe { rd_off::<*const c_void>(os, OFF_OS_PLAN) };
    let iu = idx as usize;
    let (e, list) = unsafe {
        (
            rd_off::<*const CSiftPartitionEntry>(plan, OFF_PLAN_PARTITIONS).add(iu),
            &*rd_off::<*const CSiftPlanPartList>(plan, OFF_PLAN_PARTLISTS).add(iu),
        )
    };
    let (tv, mver, keys) = unsafe {
        (
            rd_off::<*const CSiftPartTailView>(plan, OFF_PLAN_TAILS).add(iu),
            rd_off::<u64>(plan, OFF_PLAN_MVER),
            s.byte_add(OFF_S_KEYS),
        )
    };
    if !unsafe { sift_f2_entry_overlaps(e.cast(), keys.cast()) } {
        return;
    }
    let cd_flags = if unsafe { (*tv).has_col_delta } {
        unsafe { (*tv).col_delta.magic as u16 }
    } else {
        0
    };
    let time_ptr = unsafe { s.byte_add(OFF_S_TIME).cast::<CF2TimeWin>() };
    let win = unsafe { sift_f2_time_window_clean_flags(cd_flags, time_ptr) };
    let in_window = unsafe {
        sift_pg_f2_storage::storage::part::prune::sift_f2_entry_meets_time(e.cast(), &win)
    };
    let old = unsafe { sift_r3_pg_mcxt_switch(pcx) };
    let (rel, snap, staged_px, rc) = unsafe {
        (
            rd_off::<*mut c_void>(os, OFF_OS_REL),
            rd_off::<*mut sift_abi::HostSnap>(os, OFF_OS_SNAP),
            rd_off::<*const c_void>(os, OFF_OS_STAGED_PX),
            rd_off::<*mut c_void>(os, OFF_OS_RC),
        )
    };
    let win_rows = unsafe { rd_off::<c_int>(os, OFF_OS_WINDOW_ROWS) } as u64;
    let cap = ((end - first + 1).max(1)) as usize;
    unsafe {
        let cur = host_alloc_in(pcx, cap * ORD_CURSOR_SIZE, 8, true);
        let heap = host_alloc_in(pcx, cap * size_of::<c_int>(), 4, false);
        wr_off(os, OFF_OS_CUR, cur);
        wr_off(os, OFF_OS_HEAP, heap);
        crate::leaf::pg_leaf::sift_f2as_pg_ord_reg_release(pcx, os, err);
    }
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    let survey = unsafe { rd_off::<bool>(s, OFF_S_SURVEY) };
    let want_slab =
        first == 0 && !survey && unsafe { sift_f2as_pg_slab_wanted(rel.cast(), s, e, tv, err) };
    if err_failed(err) {
        unsafe { sift_r3_pg_mcxt_switch(old) };
        return;
    }
    if in_window || want_slab {
        let px = unsafe {
            sift_f2as_pg_pending_head(
                rel.cast(),
                (*e).part_id,
                (*tv).pd_head,
                snap,
                staged_px,
                err,
            )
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
            let pin = unsafe {
                sift_f2as_pg_pin_open(rel.cast(), d, (*e).part_id as u32, true, false, err)
            };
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
                && unsafe {
                    rescan_part_ok_impl(rel.cast(), e.cast(), tv.cast(), mver, pin.cast(), err)
                };
            if err_failed(err) {
                break;
            }
            unsafe { wr_off(c, OFF_C_CACHED, cached) };
            let mut ngran = 0u32;
            let open_ok = nspans > 0
                && (cached
                    || unsafe {
                        crate::leaf::pg_leaf::sift_f2as_pg_ord_part_slot_open(
                            os, c, e, tv, mver, err,
                        )
                    });
            if err_failed(err) {
                break;
            }
            if open_ok {
                let items = unsafe { rd_off::<*const [u32; 2]>(c, OFF_C_SPANS) };
                let span_ends = if nspans > SIFT_F2_MAX_RANGES as i32 {
                    let se = unsafe {
                        host_alloc_in(pcx, (nspans as usize) * size_of::<u32>(), 4, false)
                    }
                    .cast::<u32>();
                    unsafe { wr_off(c, OFF_C_SPAN_ENDS, se) };
                    se
                } else {
                    ptr::null_mut()
                };
                for (i, &sp) in unsafe { sift_pg_base::guard::opt_slice(items, nspans as usize) }
                    .iter()
                    .enumerate()
                {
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
                        c.byte_add(OFF_C_PIN_SLOT),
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
    scan: *mut sift_abi::HostF2Scan,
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
    let f = unsafe { sift_f2as_pg_f2_rel(rel.cast(), err) };
    let cr = if !err_failed(err) {
        unsafe { sift_f2as_pg_col_rel(rel.cast(), false, ptr::null_mut(), err) }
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
            unsafe { crate::leaf::pg_leaf::sift_f2as_pg_active_snap(err) }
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
    let (leaves, nleaves, all_leaves, nall_leaves) = unsafe {
        (
            os.byte_add(OFF_OS_LEAVES).cast::<c_int>(),
            os.byte_add(OFF_OS_NLEAVES).cast::<c_int>(),
            os.byte_add(OFF_OS_ALL_LEAVES).cast::<c_int>(),
            os.byte_add(OFF_OS_NALL_LEAVES).cast::<c_int>(),
        )
    };
    let (byref_leaves, nbyref_leaves, kl_arr, desc_arr) = unsafe {
        (
            os.byte_add(OFF_OS_BYREF_LEAVES).cast::<c_int>(),
            os.byte_add(OFF_OS_NBYREF_LEAVES).cast::<c_int>(),
            os.byte_add(OFF_OS_KEY_LEAF).cast::<c_int>(),
            os.byte_add(OFF_OS_DESC).cast::<bool>(),
        )
    };
    let nf_arr = unsafe { os.byte_add(OFF_OS_NULLS_FIRST).cast::<bool>() };
    for k in 0..nkey.max(0) as usize {
        let kl = c_int::from(unsafe { (*f).key_cols[k] });
        let sf = u32::from(unsafe { (*f).spec.sort_flags[k] });
        unsafe {
            *kl_arr.add(k) = kl;
            *desc_arr.add(k) = (sf & SIFT_KEY_DESC) != 0;
            *nf_arr.add(k) = (sf & SIFT_KEY_NULLS_FIRST) != 0;
            leaf_add_arr(leaves, &mut *(nleaves), kl);
            leaf_add_arr(all_leaves, &mut *(nall_leaves), kl);
        }
    }
    let nret = unsafe { rd_off::<c_int>(s, OFF_S_NRET) }.max(0) as usize;
    let (itupdesc, ret_att, ret_leaf, ret_slot) = unsafe {
        (
            rd_off::<*const c_void>(s, OFF_S_ITUPDESC),
            s.byte_add(OFF_S_RET_ATT).cast::<c_int>(),
            s.byte_add(OFF_S_RET_LEAF).cast::<c_int>(),
            os.byte_add(OFF_OS_RET_SLOT).cast::<c_int>(),
        )
    };
    let mut itup_ok = true;
    let mut nret_byval = 0i32;
    for (j, &att) in unsafe { sift_pg_base::guard::opt_slice(ret_att, nret) }
        .iter()
        .enumerate()
    {
        let lf = unsafe { *ret_leaf.add(j) };
        let byval =
            unsafe { crate::leaf::pg_leaf::sift_f2as_pg_tupdesc_byval(itupdesc.cast(), att - 1) };
        unsafe { leaf_add_arr(all_leaves, &mut *(nall_leaves), lf) };
        if byval {
            unsafe {
                *ret_slot.add(j) = nret_byval;
                leaf_add_arr(leaves, &mut *(nleaves), lf);
            }
            nret_byval += 1;
        } else {
            unsafe {
                *ret_slot.add(j) = -1;
                leaf_add_arr(byref_leaves, &mut *(nbyref_leaves), lf);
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
        wr_off(
            scan,
            sift_pg_table::pg_leaf::dispatch::pg_off::get(
                sift_pg_table::pg_leaf::dispatch::pg_off::ISCAN_ITUPDESC,
            ),
            itupdesc,
        );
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
            sift_f2as_pg_stage_plan_init(
                rel.cast(),
                snap.cast(),
                scx,
                &mut staged_px,
                ptr::null_mut(),
                err,
            );
        }
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return ptr::null_mut();
        }
        unsafe { wr_off(os, OFF_OS_STAGED_PX, staged_px) };
        if !unsafe { rd_off::<bool>(s, OFF_S_COMPILED) } {
            unsafe { crate::leaf::pg_leaf::sift_f2as_pg_compile_preds(s, schema, err) };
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
        let plan = unsafe { sift_f2as_pg_scan_plan_get(rel.cast(), s, &mut plo, &mut phi, err) };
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

pub(crate) use crate::scan::ord_emit::{
    ord_emit_row_impl, ord_sorted_gettuple_impl, scan_sort_end_impl, scan_sort_put_impl,
};
