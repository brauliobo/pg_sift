#![allow(unused_imports, dead_code)]
use super::leaf_b1::*;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::{SiftCDictC, SiftColValueC};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip2_f1::batch_copy::{sift_rs_cbatch_add_scoped_rows, sift_rs_cbatch_add_ver};
use crate::flip2_f1::rowpack::{sift_colrow_pack, sift_colrow_unpack};
use crate::flip2_f1::unit_read::sift_rs_cunit_row_keys;
use crate::flip2_f1::{SiftCUnitViewC, SiftColBatchC};
use crate::flip7_core_root::extent::SiftExtent;
use crate::r3_col_ffi::compress::{sift_colz_available, sift_colz_decompress};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_core_ffi::reader::{
    sift_rs_r3_sr_get, sift_rs_r3_sr_init, sift_rs_r3_sr_read_ranges, sift_sr_point,
    sift_sr_release, sift_sr_unlock,
};
use crate::r3_core_ffi::writer::{sift_rs_r3_sw_finish, sift_rs_r3_sw_write};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SIFT_COLK_GROUP, SIFT_PAGE_PAYLOAD, SiftColFillC, SiftColFirstUnitFn,
    SiftConnStampC, SiftMemTrackerC, SiftSegHeaderDataC,
};
use crate::r3_f1_bm_ffi::order::sort::SortKeysC;
use crate::r3_f1_bm_ffi::seg::seg_core::SiftSrRangeC;
use crate::r3_f1_bm_ffi::seg::{DictLookC, SiftColSegmentC, SiftLiveAuditC, SiftLiveUnitC};
use crate::r3_f1_ct_ffi::core_f1_live::{
    CSiftLiveBridge, live_byte_kept_rs, live_byte_rs, live_clear_rs, live_start,
    seg_read_header_used_rs,
};
use crate::r3_f1_ct_ffi::core_f1_store_abi::dir_read_segs_rs;
use crate::r3_f1_ct_ffi::core_f1_store_ops::{CSiftDirSnapshot, dir_read_rs};
use crate::r3_f1_ct_ffi::core_live_repair::{sift_rs_f1_live_audit, sift_rs_f1_live_repair};
use crate::r3_f2_pc_ffi::{CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

/// Reads the raw segment array pointer and count from an already-read `SiftDirSnapshot`.
///
/// # Safety
/// `dir` must be a valid `SiftDirSnapshot*` and `nsegs_out` writable.
pub(crate) unsafe fn sift_r3_dir_segs_raw_ptr(
    dir: *mut c_void,
    nsegs_out: *mut c_int,
) -> *mut SiftSegEntry {
    // SAFETY: `SiftDirSnapshot` stores `uint16 nsegs` at byte offset 4, `SiftSegEntry segs[]` at 8.
    unsafe {
        let n = *dir.cast::<u8>().add(4).cast::<u16>() as c_int;
        if !nsegs_out.is_null() {
            *nsegs_out = n;
        }
        dir.cast::<u8>().add(8).cast::<SiftSegEntry>()
    }
}

// =========================================================================
// Sort PG helpers (replacing `f1_pg_order_write.c` sort functions)
// =========================================================================

pub(crate) unsafe fn sift_r3_sort_pg_begin(
    cx: *mut HostMemCtx,
    nleaf: c_int,
    work_kb: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[1] = i64::from(nleaf);
    c.i[2] = i64::from(work_kb);
    c.p[0] = cx.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(33, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

pub(crate) unsafe fn sift_r3_sort_pg_ts_begin(
    pg_ts: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = pg_ts;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(33, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_sort_pg_ts_end(
    pg_ts: *mut c_void,
    count_stats: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = pg_ts;
    c.b[0] = count_stats;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(33, &mut c, err) }
}

unsafe fn pack_sort_row(
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    k: *const SortKeysC,
    buf: *mut StringInfoDataC,
) {
    // SAFETY: resets PG StringInfo and writes varlena header + 8-byte ver + packed row.
    unsafe {
        (*buf).len = 0;
        if !(*buf).data.is_null() {
            *(*buf).data = 0;
        }
        appendStringInfoSpaces(buf, 4);
        crate::pg::externs::appendBinaryStringInfo(buf.cast(), (*k).ver.as_ptr().cast(), 8);
        sift_colrow_pack(buf.cast(), schema, row);
        let sz = ((*buf).len as u32) << 2;
        ptr::write_unaligned((*buf).data.cast::<u32>(), sz);
    }
}

pub(crate) unsafe fn sift_r3_sort_pg_put_tuple(
    pg_ts: *mut c_void,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    k: *const SortKeysC,
    buf: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: packs row into `buf` in Rust, then puts slot into PG tuplesort under `SIFT_HOST_TRY`.
    unsafe { pack_sort_row(schema, row, k, buf) };
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = pg_ts;
    c.p[1] = k.cast_mut().cast();
    // SAFETY: `buf` is valid after `pack_sort_row`.
    c.p[2] = unsafe { (*buf).data.cast() };
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(33, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_sort_pg_pack_len(
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    k: *const SortKeysC,
    buf: *mut StringInfoDataC,
    len_out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: packs row and reads `buf.len`.
    unsafe {
        pack_sort_row(schema, row, k, buf);
        *len_out = (*buf).len as u32;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_sort_pg_perform(
    pg_ts: *mut c_void,
    rows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.p[0] = pg_ts;
    c.u[0] = rows;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(33, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_sort_pg_next(
    pg_ts: *mut c_void,
    schema: *const SiftColSchema,
    rcx: *mut HostMemCtx,
    in_row: *mut SiftColRowC,
    b: *mut SiftColBatchC,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.p[0] = pg_ts;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(33, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let q = c.u[0] as usize as *const u8;
    if q.is_null() {
        // SAFETY: valid out pointer.
        unsafe { *got_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: unpacks sorted row in `rcx`, adds to batch `b`, resets `rcx`.
    unsafe {
        let ver = ptr::read_unaligned(q.cast::<[u32; 2]>());
        let old = crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(rcx);
        let _ = sift_colrow_unpack(q.add(8).cast(), schema, in_row);
        crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_switch(old);
        let st = sift_rs_cbatch_add_ver(b, in_row, ver[0], ver[1], err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_reset(rcx, err);
        if st != SiftStatus::Ok {
            return st;
        }
        *got_out = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_sort_pg_drop(pg_ts: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 7;
    c.p[0] = pg_ts;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(33, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_sort_spill_gate(
    rows: u64,
    nranges: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = rows;
    c.i[0] = i64::from(nranges);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(34, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_sort_read_keys(
    _schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    row: *const SiftColRowC,
    k: *mut SortKeysC,
) {
    let nl = (nleaf.max(0) as usize).min(SIFT_COL_CUT_MAX);
    // SAFETY: `leaf[..nl]`, `row.val`, and `k` are valid per caller contract.
    unsafe {
        let kr = &mut *k;
        let rr = &*row;
        for i in 0..nl {
            let v = &*rr.val.add(*leaf.add(i) as usize);
            let nul = v.isnull || v.overflow;
            kr.isnull[i] = nul;
            kr.key[i] = if nul { 0 } else { v.v as i64 };
        }
        kr.isnull[nl] = false;
        let tid: CItemPointerData = rr.tid;
        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
        kr.key[nl] = ((u64::from(blk) << 16) | u64::from(tid.ip_posid)) as i64;
    }
}

pub(crate) unsafe fn sift_r3_sort_row_init(
    cx: *mut HostMemCtx,
    ncols: c_int,
    row: *mut SiftColRowC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let n = ncols.max(0) as usize;
    let val_sz = n.max(1) * core::mem::size_of::<SiftColValueC>();
    let elem_sz = (n + 1) * core::mem::size_of::<*mut SiftColValueC>();
    // SAFETY: allocates zeroed buffers in `cx` via `sift_cpg_palloc`.
    unsafe {
        let mut v = ptr::null_mut();
        let st = crate::r3_col_ffi::pg_prim::sift_cpg_palloc(cx, val_sz, true, &mut v, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut e = ptr::null_mut();
        let st = crate::r3_col_ffi::pg_prim::sift_cpg_palloc(cx, elem_sz, true, &mut e, err);
        if st != SiftStatus::Ok {
            return st;
        }
        (*row).val = v.cast();
        (*row).elem = e.cast();
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_sort_row_scope_patch(
    schema: *const SiftColSchema,
    row: *mut SiftColRowC,
    scope_leaf: c_int,
    key: i64,
    kept: *const bool,
) {
    // SAFETY: `schema`, `row.val`, and optional `kept` are valid for `0..schema.ncols`.
    unsafe {
        let sr = &*schema;
        let vals = (*row).val;
        for id in 0..(sr.ncols.max(0) as usize) {
            let col = &*sr.cols.add(id);
            if col.parent >= 0 {
                continue;
            }
            if id as c_int == scope_leaf {
                ptr::write_bytes(vals.add(id), 0, 1);
                (*vals.add(id)).tag = SIFT_COLTAG_UNKNOWN;
                (*vals.add(id)).v = key as usize;
            } else if !kept.is_null()
                && !*kept.add(id)
                && col.kind != SIFT_COLK_GROUP
                && col.store != SIFT_COLS_VAR
            {
                ptr::write_bytes(vals.add(id), 0, 1);
                (*vals.add(id)).tag = SIFT_COLTAG_UNKNOWN;
                (*vals.add(id)).isnull = true;
            }
        }
    }
}
