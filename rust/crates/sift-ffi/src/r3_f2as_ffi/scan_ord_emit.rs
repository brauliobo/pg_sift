//! Split from `scan_ord_exec.rs` (emit_row, scan_sort_end/put, sorted_gettuple).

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

const OFF_SCAN_OPAQUE: usize = 56;
const OFF_SCAN_XS_WANT_ITUP: usize = 48;

const OFF_S_ITUPDESC: usize = 2048;
const OFF_S_NRET: usize = 2076;
const OFF_S_RET_ATT: usize = 2080;
const OFF_S_RET_LEAF: usize = 2208;
const OFF_S_SORT: usize = 2352;
const OFF_S_ORD: usize = 5424;
const OFF_S_GET: usize = 2368;

const OFF_OS_S: usize = 0;
const OFF_OS_REL: usize = 8;
const OFF_OS_SCHEMA: usize = 40;
const OFF_OS_BYREF_LEAVES: usize = 376;
const OFF_OS_NBYREF_LEAVES: usize = 504;
const OFF_OS_RET_SLOT: usize = 508;
const OFF_OS_ROWCX: usize = 680;
const OFF_OS_MAT_CX: usize = 688;
const OFF_OS_MAT_PART_GEN: usize = 696;
const OFF_OS_MAT_G: usize = 704;
const OFF_OS_MAT_VALID: usize = 708;
const OFF_OS_MAT_LG: usize = 712;
const OFF_OS_MAT_V: usize = 816;
const OFF_OS_ITUP_OK: usize = 912;

const OFF_C_PIN: usize = 8;
const OFF_C_PCX_PP: usize = 56;
const OFF_C_WIN: usize = 476;
const OFF_C_SLAB_SORT: usize = 512;
const OFF_PP_CD_MAP: usize = 24;

const OFF_ORDROW_RET: usize = 48;

use crate::r3_f2as_ffi::scan_ord_exec::ord_end_slabs_impl;

/// Rust-migrated `ord_emit_row` (including lazy byref materialization).
pub(crate) unsafe fn ord_emit_row_impl(
    scan: *mut c_void,
    os: *mut c_void,
    c: *mut c_void,
    o_raw: *const c_void,
    tid: u64,
    maybe: bool,
    err: *mut SiftErrBuf,
) {
    let want_itup = unsafe { rd_off::<bool>(scan, OFF_SCAN_XS_WANT_ITUP) };
    if !want_itup {
        unsafe {
            sift_f2as_pg_ord_form_tuple(
                scan,
                os,
                c,
                ptr::null(),
                ptr::null(),
                tid,
                maybe,
                false,
                err,
            )
        };
        return;
    }
    let s = unsafe { rd_off::<*mut c_void>(os, OFF_OS_S) };
    let nret = unsafe { rd_off::<c_int>(s, OFF_S_NRET) }.max(0) as usize;
    let ret_att = unsafe { s.cast::<u8>().add(OFF_S_RET_ATT).cast::<c_int>() };
    let ret_leaf = unsafe { s.cast::<u8>().add(OFF_S_RET_LEAF).cast::<c_int>() };
    let ret_slot = unsafe { os.cast::<u8>().add(OFF_OS_RET_SLOT).cast::<c_int>() };
    let mut vals = [0u64; 32];
    let mut nulls = [true; 32];
    let slab_sort = unsafe { rd_off::<*mut c_void>(c, OFF_C_SLAB_SORT) };
    if !slab_sort.is_null() {
        unsafe {
            sift_f2as_pg_ord_form_tuple(
                scan,
                os,
                c,
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
                tid,
                maybe,
                true,
                err,
            );
        }
        return;
    }
    let o = unsafe { &*o_raw.cast::<COrdRow>() };
    let ret_arr = unsafe { o_raw.cast::<u8>().add(OFF_ORDROW_RET).cast::<u64>() };
    for j in 0..nret {
        let slot = unsafe { *ret_slot.add(j) };
        if slot >= 0 {
            let att = (unsafe { *ret_att.add(j) } - 1) as usize;
            vals[att] = unsafe { *ret_arr.add(slot as usize) };
            nulls[att] = ((o.retnull >> j) & 1) != 0;
        }
    }
    let itup_ok = unsafe { rd_off::<bool>(os, OFF_OS_ITUP_OK) };
    if !itup_ok {
        let pin = unsafe { &*rd_off::<*const CSiftF2PartPin>(c, OFF_C_PIN) };
        let g = unsafe { ord_cur_granule(c, rd_off::<OrdWin>(c, OFF_C_WIN).gi) };
        let pgen = unsafe { (*pin.part).hdr.part_gen };
        let rel = unsafe { rd_off::<*mut c_void>(os, OFF_OS_REL) };
        let mat_valid = unsafe { rd_off::<bool>(os, OFF_OS_MAT_VALID) };
        let mat_pgen = unsafe { rd_off::<u64>(os, OFF_OS_MAT_PART_GEN) };
        let mat_g = unsafe { rd_off::<u32>(os, OFF_OS_MAT_G) };
        let nbyref = unsafe { rd_off::<c_int>(os, OFF_OS_NBYREF_LEAVES) }.max(0) as usize;
        let byref = unsafe { os.cast::<u8>().add(OFF_OS_BYREF_LEAVES).cast::<c_int>() };
        let mat_lg = unsafe {
            os.cast::<u8>()
                .add(OFF_OS_MAT_LG)
                .cast::<CSiftLazyGranule>()
        };
        let mat_v = unsafe { os.cast::<u8>().add(OFF_OS_MAT_V).cast::<c_void>() };
        if !mat_valid || mat_pgen != pgen || mat_g != g {
            let mcx = unsafe { rd_off::<*mut HostMemCtx>(os, OFF_OS_MAT_CX) };
            unsafe { sift_host_pg_mcxt_reset(mcx, err) };
            if err_failed(err) {
                return;
            }
            let old = unsafe { sift_r3_pg_mcxt_switch(mcx) };
            unsafe {
                sift_f2as_pg_lazy_gran_open(
                    rel,
                    pin.part,
                    g,
                    pin.gdir.add(g as usize),
                    mat_lg,
                    mat_v,
                    err,
                );
            }
            let mut chunks = [0i32; 32];
            for k in 0..nbyref {
                chunks[k] = unsafe { *byref.add(k) } + 1;
            }
            if !err_failed(err) {
                unsafe {
                    sift_f2as_pg_lazy_gran_load(rel, mat_lg, chunks.as_ptr(), nbyref as c_int, err)
                };
            }
            unsafe { sift_r3_pg_mcxt_switch(old) };
            if err_failed(err) {
                return;
            }
            unsafe {
                wr_off(os, OFF_OS_MAT_PART_GEN, pgen);
                wr_off(os, OFF_OS_MAT_G, g);
                wr_off(os, OFF_OS_MAT_VALID, true);
            }
        }
        let rowcx = unsafe { rd_off::<*mut HostMemCtx>(os, OFF_OS_ROWCX) };
        let old = unsafe { sift_r3_pg_mcxt_switch(rowcx) };
        let schema = unsafe { &*rd_off::<*const CSiftColSchema>(os, OFF_OS_SCHEMA) };
        let views = unsafe {
            host_alloc_in(
                rowcx,
                (schema.ncols.max(1) as usize) * size_of::<CColView>(),
                8,
                true,
            )
        }
        .cast::<CColView>();
        let r16 = o.row_idx as u16;
        let nrows = c_int::from(unsafe { (*mat_lg).gd.nrows });
        for k in 0..nbyref {
            let lf = unsafe { *byref.add(k) };
            let col = unsafe { schema.cols.add(lf as usize) };
            let v = unsafe { sift_f2_decode_view(col.cast(), mat_v, lf, nrows, false, &r16, 1) };
            unsafe { *views.add(lf as usize) = v };
            let path = unsafe { (*col).path };
            if !path.is_null()
                && unsafe { *path != 0 }
                && unsafe { (*views.add(lf as usize)).xpay.is_null() }
            {
                unsafe { sift_f2_decode_payloads(mat_v, lf, views.add(lf as usize)) };
            }
        }
        let cd_map = unsafe {
            rd_off::<*const c_void>(c.cast::<u8>().add(OFF_C_PCX_PP).cast(), OFF_PP_CD_MAP)
        };
        if !cd_map.is_null() {
            unsafe {
                sift_f2as_pg_cdi_map_patch(
                    cd_map,
                    ptr::from_ref(schema).cast(),
                    g,
                    views,
                    nrows,
                    rowcx,
                    err,
                )
            };
        }
        let itupdesc = unsafe { rd_off::<*const c_void>(s, OFF_S_ITUPDESC) };
        for j in 0..nret {
            if err_failed(err) {
                break;
            }
            if unsafe { *ret_slot.add(j) } >= 0 {
                continue;
            }
            let lf = unsafe { *ret_leaf.add(j) } as usize;
            let att = (unsafe { *ret_att.add(j) } - 1) as usize;
            let ok = unsafe {
                sift_f2as_pg_view_datum_idx(
                    schema.cols.add(lf).cast(),
                    views.add(lf),
                    o.row_idx as c_int,
                    &mut vals[att],
                    itupdesc,
                    att as c_int,
                    err,
                )
            };
            nulls[att] = !ok;
        }
        unsafe { sift_r3_pg_mcxt_switch(old) };
        if err_failed(err) {
            return;
        }
    }
    unsafe {
        sift_f2as_pg_ord_form_tuple(
            scan,
            os,
            c,
            vals.as_ptr(),
            nulls.as_ptr(),
            tid,
            maybe,
            false,
            err,
        );
    }
}

/// Rust-migrated `scan_sort_end`.
pub(crate) unsafe fn scan_sort_end_impl(s: *mut c_void, err: *mut SiftErrBuf) {
    let os = unsafe { rd_off::<*mut c_void>(s, OFF_S_ORD) };
    if !os.is_null() {
        unsafe { ord_end_slabs_impl(os, err) };
    }
    if err_failed(err) {
        return;
    }
    let sort_ptr = unsafe { rd_off::<*mut c_void>(s, OFF_S_SORT) };
    if !sort_ptr.is_null() {
        let put = unsafe { rd_off::<*mut c_void>(s, 2360) };
        let get = unsafe { rd_off::<*mut c_void>(s, OFF_S_GET) };
        unsafe { sift_f2as_pg_scan_sort_end_pg(sort_ptr, put, get, err) };
    }
}

/// Rust-migrated `scan_sort_put` (called via `sift_r3_rs_f2_scan_sort_put`).
pub(crate) unsafe fn scan_sort_put_impl(
    s: *mut c_void,
    schema: *const c_void,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    r: c_int,
    err: *mut SiftErrBuf,
) {
    let key = (tid << 1) | u64::from(maybe);
    let sort_ptr = unsafe { rd_off::<*mut c_void>(s, OFF_S_SORT) };
    let nret = unsafe { rd_off::<c_int>(s, OFF_S_NRET) };
    if sort_ptr.is_null()
        && nret == 0
        && unsafe { crate::flip5_agg_exec::f2_bridge_stream::sift_f2_stream_put(s, key) }
    {
        return;
    }
    if sort_ptr.is_null() {
        unsafe { sift_f2as_pg_scan_sort_drain_begin(s, err) };
        if err_failed(err) {
            return;
        }
    }
    unsafe { sift_f2as_pg_scan_sort_put_row(s, schema, key, views, r, err) };
}

/// Rust-migrated `ord_sorted_gettuple`.
pub(crate) unsafe fn ord_sorted_gettuple_impl(
    scan: *mut c_void,
    dir: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let s = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_OPAQUE) };
    let os = unsafe { rd_off::<*const c_void>(s, 5424) };
    let sort_fwd = unsafe { rd_off::<bool>(os, 652) };
    let fwd = (dir > 0) == sort_fwd;
    let sort_ptr = unsafe { rd_off::<*mut c_void>(s, OFF_S_SORT) };
    let get = unsafe { rd_off::<*mut c_void>(s, OFF_S_GET) };
    let mut t = 0u64;
    if !unsafe {
        crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_tuplesort_get_tid(sort_ptr, get, fwd, &mut t, err)
    } || err_failed(err)
    {
        return false;
    }
    unsafe { sift_f2as_pg_scan_emit_tid(scan, s, t, err) };
    !err_failed(err)
}
