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

// =========================================================================
// Seg drop-in wrappers (replacing `f1_pg_seg.c`)
// =========================================================================

#[inline]
pub(crate) unsafe fn sift_r3_sr_point(seg: *mut SiftColSegmentC) {
    // SAFETY: direct non-throwing Rust `sift_sr_point`.
    unsafe { sift_sr_point((&raw mut (*seg).sr).cast()) };
}

pub(crate) unsafe fn sift_r3_f1bm_colz_decompress(
    alg: u8,
    what: *const c_char,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    dlen: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !sift_colz_available(c_int::from(alg)) {
        let name = if what.is_null() {
            "segment"
        } else {
            // SAFETY: caller provides C string.
            unsafe { core::ffi::CStr::from_ptr(what) }
                .to_str()
                .unwrap_or("segment")
        };
        let msg = format!("codec {alg} unavailable for {name}");
        let bytes = msg.as_bytes();
        let n = bytes.len().min(255);
        // SAFETY: populates `SiftErrBuf` message.
        unsafe {
            (*err).status = SiftStatus::ErrUnsupported as u32;
            (*err).msg_len = n as u32;
            ptr::copy_nonoverlapping(bytes.as_ptr(), (*err).msg.as_mut_ptr(), n);
            (*err).msg[n] = 0;
        }
        return SiftStatus::ErrUnsupported;
    }
    // SAFETY: direct Rust `sift_colz_decompress`.
    unsafe { *ok_out = sift_colz_decompress(c_int::from(alg), src.cast(), slen, dst.cast(), dlen) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_r3_live_audit(
    seg: *mut SiftColSegmentC,
    units: *const SiftLiveUnitC,
    nunits: u32,
    a: *mut SiftLiveAuditC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `SegPrivC.live` is 40-byte `CSiftLiveBridge` at offset 0.
    unsafe { sift_rs_f1_live_audit((*seg).priv_ptr.cast(), units.cast(), nunits, a.cast(), err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_live_repair(
    seg: *mut SiftColSegmentC,
    units: *const SiftLiveUnitC,
    nunits: u32,
    a: *mut SiftLiveAuditC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `SegPrivC.live` is 40-byte `CSiftLiveBridge` at offset 0.
    unsafe { sift_rs_f1_live_repair((*seg).priv_ptr.cast(), units.cast(), nunits, a.cast(), err) }
}

pub(crate) unsafe fn sift_r3_live_corrupt_report(
    seg: *mut SiftColSegmentC,
    detail: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = seg.cast();
    c.p[1] = detail.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(91, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_colk_zone_range(
    mn: *const i64,
    mx: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
    out: *mut u64,
) {
    let mut c = CpgCall::default();
    c.p[0] = mn.cast_mut().cast();
    c.p[1] = mx.cast_mut().cast();
    c.p[2] = out.cast();
    c.u[0] = u64::from(n);
    c.i[0] = lo;
    c.i[1] = hi;
    // SAFETY: non-throwing SIMD zone kernel.
    unsafe { b1_q(22, &mut c) };
}

pub(crate) unsafe fn sift_r3_colk_zone_notnull(
    nnull: *const u32,
    nvals: *const u32,
    n: u32,
    keep: *mut u64,
) {
    let mut c = CpgCall::default();
    c.p[0] = nnull.cast_mut().cast();
    c.p[1] = nvals.cast_mut().cast();
    c.p[2] = keep.cast();
    c.u[0] = u64::from(n);
    // SAFETY: non-throwing SIMD zone kernel.
    unsafe { b1_q(23, &mut c) };
}

pub(crate) unsafe fn sift_r3_colk_zone_set(
    set: *const [u64; 4],
    n: u32,
    fold: *const u64,
    keep: *mut u64,
) {
    let mut c = CpgCall::default();
    c.p[0] = set.cast_mut().cast();
    c.p[1] = fold.cast_mut().cast();
    c.p[2] = keep.cast();
    c.u[0] = u64::from(n);
    // SAFETY: non-throwing SIMD zone kernel.
    unsafe { b1_q(24, &mut c) };
}

pub(crate) unsafe fn sift_r3_make_stringinfo(
    out: *mut *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(92, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as usize as *mut StringInfoDataC };
    }
    st
}

pub(crate) unsafe fn sift_r3_unit_cache_init(
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(92, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *cx_out = c.u[0] as usize as *mut HostMemCtx };
    }
    st
}

pub(crate) unsafe fn sift_r3_dead_cache_init(
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(92, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *cx_out = c.u[0] as usize as *mut HostMemCtx };
    }
    st
}

pub(crate) unsafe fn sift_r3_dead_entry_alloc(
    parent: *mut HostMemCtx,
    n: u32,
    cx_out: *mut *mut HostMemCtx,
    buf_out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = parent.cast();
    c.u[0] = u64::from(n);
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(92, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *cx_out = c.u[0] as usize as *mut HostMemCtx;
            *buf_out = c.p[1].cast();
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_live_ndead(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = seg.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(91, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_work_mem_kb() -> u64 {
    // SAFETY: reads PG global `work_mem`.
    unsafe { work_mem as u64 }
}

pub(crate) unsafe fn sift_r3_rel_locator(
    seg: *const SiftColSegmentC,
    db_out: *mut u32,
    rel_out: *mut u32,
) {
    let mut c = CpgCall::default();
    c.p[0] = seg.cast_mut().cast();
    // SAFETY: non-throwing rel_locator read.
    let db = unsafe { b1_q(26, &mut c) };
    // SAFETY: valid out pointers.
    unsafe {
        *db_out = db as u32;
        *rel_out = c.u[1] as u32;
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_dv_bits(seg: *const SiftColSegmentC, u: u32) -> *const u64 {
    let mut c = CpgCall::default();
    c.p[0] = seg.cast_mut().cast();
    c.u[0] = u64::from(u);
    // SAFETY: non-throwing `seg->dv->unit`.
    unsafe { b1_q(27, &mut c) as usize as *const u64 }
}

#[inline]
pub(crate) unsafe fn sift_r3_dv_has_unit(seg: *const SiftColSegmentC, u: u32) -> bool {
    // SAFETY: delegates to `sift_r3_dv_bits`.
    !unsafe { sift_r3_dv_bits(seg, u) }.is_null()
}

#[inline]
pub(crate) unsafe fn sift_r3_cseg_unit_view(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *mut SiftCUnitViewC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_cseg_unit_view`.
    unsafe {
        crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_unit_view(seg, u, v, ok_out, err)
    }
}

#[inline]
pub(crate) unsafe fn ensure_keyed_body(
    v: *const SiftCUnitViewC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let vr = unsafe { &mut *v.cast_mut() };
    if vr.keyed && vr.kbody_at != 0 && !vr.kbody_here {
        if vr.fill_seg.is_null() {
            return SiftStatus::ErrInvariant;
        }
        let st = unsafe {
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_unit_fill(
                vr.fill_seg.cast(),
                vr.fill_u,
                vr.kbody_at,
                vr.kbody_end - vr.kbody_at,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        vr.kbody_here = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_cunit_row_keys(
    v: *const SiftCUnitViewC,
    sb: u32,
    ords: *const u32,
    n: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { ensure_keyed_body(v, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: direct Rust `sift_rs_cunit_row_keys`.
    unsafe { sift_rs_cunit_row_keys(v, sb, ords, n, out, err) }
}

pub(crate) unsafe fn sift_r3_probe_check_heap(
    index: *mut c_void,
    attno: i16,
    col_type: u8,
    hatt_out: *mut i16,
    hrel_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ty: u32 = match col_type {
        0 => 21,   // INT2OID
        1 => 23,   // INT4OID
        2 => 20,   // INT8OID
        7 => 1082, // DATEOID
        8 => 1114, // TIMESTAMPOID
        9 => 1184, // TIMESTAMPTZOID
        _ => 0,
    };
    // SAFETY: initialize outputs.
    unsafe {
        *hatt_out = 0;
        *hrel_out = 0;
        *ok_out = false;
    }
    if attno < 1 || ty == 0 {
        return SiftStatus::Ok;
    }
    let mut qi = CpgCall::default();
    qi.p[0] = index;
    qi.i[0] = i64::from(attno - 1);
    // SAFETY: non-throwing relcache read.
    unsafe { b1_q(5, &mut qi) };
    let indnatts = qi.i[2] as i16;
    let hatt = qi.i[0] as i16;
    let hrel = qi.u[1] as u32;
    if attno > indnatts || hatt <= 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: valid out pointers.
    unsafe {
        *hatt_out = hatt;
        *hrel_out = hrel;
    }
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[2] = i64::from(hatt);
    c.u[0] = u64::from(hrel);
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(94, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !c.p[0].is_null() {
        let ok = c.b[0] && i64::from(hatt) <= c.i[1] && c.b[1] && c.u[1] == u64::from(ty);
        // SAFETY: valid out pointer.
        unsafe { *ok_out = ok };
        let mut cc = CpgCall::default();
        cc.i[0] = 1;
        cc.p[0] = c.p[0];
        // SAFETY: close opened heap relation.
        return unsafe { b1_op(94, &mut cc, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_probe_open_rel(
    hrel: u32,
    rel_out: *mut *mut c_void,
    nblocks_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.u[0] = u64::from(hrel);
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(94, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *rel_out = c.p[0];
            *nblocks_out = c.u[0] as u32;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_probe_close_rel(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = rel;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(94, &mut c, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_probe_read_key(
    rel: *mut c_void,
    blk: u32,
    off: u16,
    att: i16,
    wide: bool,
    two: bool,
    key_out: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.i[1] = i64::from(att);
    c.p[0] = rel;
    c.u[0] = u64::from(blk);
    c.u[1] = u64::from(off);
    c.b[0] = wide;
    c.b[1] = two;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(94, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *ok_out = c.u[0] != 0;
            if *ok_out {
                *key_out = c.i[0];
            }
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_sr_get_copy(
    seg: *mut SiftColSegmentC,
    mut off: u64,
    len: usize,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut p = dst;
    let mut rem = len;
    let sr = unsafe { (&raw mut (*seg).sr).cast() };
    while rem > 0 {
        let n = rem.min(SIFT_PAGE_PAYLOAD * 8);
        let mut src: *const c_void = ptr::null();
        // SAFETY: direct Rust `sift_rs_r3_sr_get`.
        let st = unsafe { sift_rs_r3_sr_get(sr, off, n, p.cast(), &mut src, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if src != p.cast() {
            // SAFETY: non-overlapping stream buffer copy.
            unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), p, n) };
        }
        // SAFETY: advance cursor within `[dst, dst + len)`.
        p = unsafe { p.add(n) };
        off += n as u64;
        rem -= n;
    }
    // SAFETY: releases stream reader buffer lock.
    unsafe { sift_sr_unlock(sr) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_sr_init(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `hdr->extents` starts at byte offset 132 (`SEG_HDR_EXTENTS_OFF`).
    unsafe {
        let s = &mut *seg;
        let hdr = s.hdr;
        let exts = hdr
            .cast::<u8>()
            .add(crate::r3_f1_bm_ffi::abi::SEG_HDR_EXTENTS_OFF);
        sift_rs_r3_sr_init(
            (&raw mut s.sr).cast(),
            s.index,
            exts.cast(),
            (*hdr).nextents as c_int,
            s.entry.seg_gen,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_sr_release(
    seg: *mut SiftColSegmentC,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct non-throwing Rust `sift_sr_release`.
    unsafe { sift_sr_release((&raw mut (*seg).sr).cast()) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_sr_read_ranges(
    seg: *mut SiftColSegmentC,
    r: *const SiftSrRangeC,
    n: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust `sift_rs_r3_sr_read_ranges`.
    unsafe { sift_rs_r3_sr_read_ranges((&raw mut (*seg).sr).cast(), r.cast(), n, out, err) }
}

pub(crate) unsafe fn sift_r3_format_error(
    index: *mut c_void,
    fmt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.i[1] = i64::from(fmt);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(96, &mut c, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_seg_read_header_used(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    used: *mut u32,
    out: *mut *mut SiftSegHeaderDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut h = ptr::null_mut();
    let mut u = 0u32;
    // SAFETY: direct Rust `seg_read_header_used_rs`.
    let st = unsafe { seg_read_header_used_rs(index, &*entry.cast(), &mut u, &mut h, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *out = h.cast();
            if !used.is_null() {
                *used = u;
            }
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_live_init_check(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.p[0] = seg.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(91, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_release_live_pin(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.p[0] = seg.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(91, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_set_unit_view_fill(
    v: *mut SiftCUnitViewC,
    seg: *mut SiftColSegmentC,
    u: u32,
) {
    let mut c = CpgCall::default();
    c.p[0] = v.cast();
    c.p[1] = seg.cast();
    c.u[0] = u64::from(u);
    // SAFETY: non-throwing struct setter.
    unsafe { b1_q(28, &mut c) };
}

pub(crate) unsafe fn sift_r3_live_byte_kept(
    seg: *mut SiftColSegmentC,
    byte_off: u32,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `SegPrivC.live` is `CSiftLiveBridge` at offset 0 and `live_pin` is at offset 40.
    unsafe {
        let pv = &mut *(*seg).priv_ptr;
        let l = &*(pv.live.as_ptr().cast::<CSiftLiveBridge>());
        live_byte_kept_rs(
            l,
            SIFT_LIVE_HDR_BYTES + u64::from(byte_off),
            &mut pv.live_pin,
            &mut *out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_live_dirty_scan(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    bits_out: *mut u64,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf: i32 = 0;
    let mut any = false;
    if !bits_out.is_null() {
        let nw = (n as usize).div_ceil(64);
        // SAFETY: caller provides `bits_out` of at least `nw` u64 words.
        unsafe { ptr::write_bytes(bits_out, 0, nw) };
    }
    // SAFETY: reads `seg->sbdir`, `seg->hdr->sb_lo`, `SegPrivC.live`.
    let (sbdir, sb_lo, live) = unsafe {
        let s = &*seg;
        let pv = &*s.priv_ptr;
        (
            s.sbdir,
            (*s.hdr).sb_lo,
            *(pv.live.as_ptr().cast::<CSiftLiveBridge>()),
        )
    };
    let mut u = first;
    while u < first + n && (!bits_out.is_null() || !any) {
        // SAFETY: `u` within unit bounds.
        let i = unsafe { (*sbdir.add(u as usize)).id - sb_lo };
        let mut d = !unsafe { sift_r3_dv_bits(seg, u) }.is_null();
        if !d {
            let mut byte = 0u8;
            let st = live_byte_rs(
                &live,
                SIFT_LIVE_HDR_BYTES + u64::from(i / 8),
                &mut buf,
                &mut byte,
                err,
            );
            if st != SiftStatus::Ok {
                if buf != 0 {
                    let mut cc = CpgCall::default();
                    cc.i[0] = 8;
                    cc.i[1] = i64::from(buf);
                    let mut eb2 = SiftErrBuf::zeroed();
                    let _ = unsafe { b1_op(91, &mut cc, &mut eb2) };
                }
                return st;
            }
            d = ((byte >> (i % 8)) & 1) != 0;
        }
        if d {
            any = true;
            if !bits_out.is_null() {
                // SAFETY: `u / 64` within `bits_out`.
                unsafe { *bits_out.add((u / 64) as usize) |= 1u64 << (u % 64) };
            }
        }
        u += 1;
    }
    if buf != 0 {
        let mut cc = CpgCall::default();
        cc.i[0] = 8;
        cc.i[1] = i64::from(buf);
        // SAFETY: releases pinned PG buffer.
        let st = unsafe { b1_op(91, &mut cc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *any_out = any };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_live_bits(
    seg: *mut SiftColSegmentC,
    rank_base: u64,
    nrows: u32,
    bits: *mut u64,
    nw: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 9;
    c.p[0] = seg.cast();
    c.p[1] = bits.cast();
    c.u[0] = rank_base;
    c.u[1] = u64::from(nrows);
    c.u[2] = u64::from(nw);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(91, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_dir_read(
    index: *mut c_void,
    kind: c_int,
    keys: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap: *mut CSiftDirSnapshot = ptr::null_mut();
    let st = match kind {
        0 => dir_read_rs(index, true, ptr::null(), &mut snap, err),
        1 => dir_read_segs_rs(index, &mut snap, err),
        _ => dir_read_rs(index, true, keys, &mut snap, err),
    };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = snap.cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_dir_copy(
    snap: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = snap.cast_mut();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(97, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_dir_segs(
    snap: *const c_void,
    nsegs_out: *mut c_int,
) -> *mut SiftSegEntry {
    // SAFETY: `CSiftDirSnapshot` is 736 bytes with `segs[]` immediately following.
    unsafe {
        *nsegs_out = (*snap.cast::<CSiftDirSnapshot>()).nsegs;
        snap.cast_mut()
            .cast::<u8>()
            .add(core::mem::size_of::<CSiftDirSnapshot>())
            .cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_dir_set_nsegs(snap: *mut c_void, nsegs: c_int) {
    // SAFETY: valid `CSiftDirSnapshot` pointer.
    unsafe { (*snap.cast::<CSiftDirSnapshot>()).nsegs = nsegs };
}

pub(crate) unsafe fn sift_r3_dict_cached(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = seg.cast();
    c.i[1] = i64::from(col);
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(93, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as usize as *mut SiftCDictC };
    }
    st
}

pub(crate) unsafe fn sift_r3_set_dict_look(l: *mut DictLookC, kind: c_int) {
    let mut c = CpgCall::default();
    c.p[0] = l.cast();
    c.i[0] = i64::from(kind);
    // SAFETY: non-throwing callback table setup.
    unsafe { b1_q(31, &mut c) };
}

pub(crate) unsafe fn sift_r3_set_lazy_view(
    l: *mut DictLookC,
    view: *mut crate::am_table_ffi::f1_dict::SiftColDictC,
) {
    let mut c = CpgCall::default();
    c.p[0] = l.cast();
    c.p[1] = view.cast();
    // SAFETY: non-throwing callback table setup.
    unsafe { b1_q(32, &mut c) };
}

pub(crate) unsafe fn sift_r3_call_tid_cb(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = fn_ptr.cast_mut();
    c.p[1] = arg;
    c.u[0] = tid;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(98, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_call_freeze_cb(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    xmin: u32,
    cmin: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = fn_ptr.cast_mut();
    c.p[1] = arg;
    c.u[0] = u64::from(xmin);
    c.u[1] = u64::from(cmin);
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(98, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_call_dead_cb(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    key: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = fn_ptr.cast_mut();
    c.p[1] = arg;
    c.u[0] = key;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(98, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_call_found_cb(
    fn_ptr: *const c_void,
    u: u32,
    rows: *const u32,
    at: *const u64,
    nl: u32,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = fn_ptr.cast_mut();
    c.p[1] = rows.cast_mut().cast();
    c.p[2] = at.cast_mut().cast();
    c.p[3] = arg;
    c.u[0] = u64::from(u);
    c.u[1] = u64::from(nl);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(98, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_mark_dirty_clear(
    seg: *mut SiftColSegmentC,
    sbidx: u32,
    gone: *const u64,
    nd: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 10;
    c.p[0] = seg.cast();
    // SAFETY: marks segment dirty via `sift_f1b1_op`.
    let st = unsafe { b1_op(91, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: `SegPrivC.live` is `CSiftLiveBridge` at offset 0; `gone[..nd]` valid.
    unsafe {
        let l = &*((*(*seg).priv_ptr).live.as_ptr().cast::<CSiftLiveBridge>());
        let bits = crate::guard::opt_slice(gone, nd.max(0) as usize);
        live_clear_rs(
            l,
            SIFT_LIVE_HDR_BYTES + u64::from(sbidx / 8),
            1u8 << (sbidx % 8),
            live_start(l.nsb) * 8,
            bits,
            None,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_bulkdelete_stats_add(
    stats: *mut c_void,
    num_tuples: i64,
    removed: i64,
) {
    // SAFETY: `IndexBulkDeleteResult` layout matches `maint_pg_ffi::vacuum` (`num_index_tuples` @ 8, `tuples_removed` @ 16).
    unsafe {
        let p = stats.cast::<u8>();
        *p.add(8).cast::<f64>() += num_tuples as f64;
        *p.add(16).cast::<f64>() += removed as f64;
    }
}
