#![allow(unused_imports, dead_code)]
//! Rust PG leaf wrappers & scan/DV/HF/open orchestration replacing `r3_c_*`
//! from `f1_pg_scan.c` and `f1_pg_reader.c`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::f1_tbl_dml_ffi::f1_tomb_dv::CSiftDvRec;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftCChunkC;
use crate::flip2_f1::SiftCUnitViewC;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::chunk::{sift_rs_cchunk_istr_codes, sift_rs_cchunk_strs};
use crate::flip2_f1::chunk_dec::{
    sift_rs_cchunk_decode, sift_rs_cchunk_decode_codes, sift_rs_cchunk_decode_f8,
    sift_rs_cchunk_decode_sel, sift_rs_cchunk_decode_u32,
};
use crate::flip2_f1::ctest::{SiftCTestC, SiftColPredC};
use crate::flip2_f1::ctest_run::sift_rs_ctest_run;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip2_f1::unit::sift_rs_cunit_keyed_load;
use crate::flip2_f1::unit_read::{sift_rs_cunit_chunk, sift_rs_cunit_keys, sift_rs_cunit_row_keys};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_mcxt_create, sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_xid_state,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_csys_ffi::vis::{
    sift_rs_vis_begin, sift_rs_vis_blocks_allvisible, sift_rs_vis_range_allvisible,
};
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::leaf_b1::{
    b1_op, sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::gorder_scan::{
    sift_rs_cseg_gorder_count, sift_rs_cseg_gorder_each, sift_rs_cseg_gorder_strkeys,
    sift_rs_cseg_gorder_tids,
};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_col_dir_read, sift_rs_cseg_close, sift_rs_cseg_open, sift_rs_unit_dirty,
};
use crate::r3_f1_bm_ffi::track::b2_trk::sift_r3_trk_xid_is_current;
use crate::r3_f1_bm_ffi::track::sift_col_track_on;
use crate::r3_f1_bm_ffi::track::track::{sift_rs_col_track_ask, sift_rs_col_track_ok};
use crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot;
use crate::r3_f1_ct_ffi::core_tomb_iter::{sift_rs_f1_dv_next, sift_rs_f1_tomb_key_begin};
use crate::r3_f1_ct_ffi::core_tomb_verdict::{
    sift_rs_f1_tomb_deleted_blocks, sift_rs_f1_tomb_deleted_in, sift_rs_f1_tomb_deleted_offsets,
    sift_rs_f1_tomb_verdict,
};
use crate::r3_f1_ws_ffi::abi_src::SiftColSourceC;
use crate::r3_f1_ws_ffi::leaf_b3::{
    b3_op, b3_q, sift_col_hf_asked, sift_col_hf_taken, sift_col_segments_opened,
};
use crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_check_access;
use crate::r3_f1_ws_ffi::scan::unit::seg::{sift_rs_col_hf_open, sift_rs_segments_pin};
use crate::r3_f1_ws_ffi::scan::view_mem::{sift_rs_col_dv_open, sift_rs_scan_view_load};
use crate::r3_f1_ws_ffi::scan::{COLO_TABLE, ColCursorC, ColUnitC, SiftColDvUnitC};
use crate::r3_f1_ws_ffi::scan::{SiftColRangeC, SiftColVisibilityC};
use crate::r3_f1_ws_ffi::wbuf::SiftSegEntryC;

use super::b3_scan::*;

pub(crate) unsafe fn r3_c_cchunk_strs_try(
    c: *const SiftCChunkC,
    cx: *mut HostMemCtx,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_cchunk_strs(c, cx, off, bytes, err) }
}

pub(crate) unsafe fn r3_c_cchunk_decode_try(
    c: *const SiftCChunkC,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if idx.is_null() {
        unsafe { sift_rs_cchunk_decode(c, dst, err) }
    } else {
        unsafe { sift_rs_cchunk_decode_sel(c, idx, m, dst, err) }
    }
}

pub(crate) unsafe fn r3_c_cchunk_decode_lane_try(
    c: *const SiftCChunkC,
    lane: c_int,
    ndict: u32,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match lane {
        SIFT_COLL_CODE => unsafe { sift_rs_cchunk_decode_codes(c, ndict, dst.cast(), err) },
        SIFT_COLL_I64 => unsafe { sift_rs_cchunk_decode(c, dst.cast(), err) },
        SIFT_COLL_F64 => unsafe { sift_rs_cchunk_decode_f8(c, dst.cast(), err) },
        _ => unsafe { sift_rs_cchunk_decode_u32(c, dst.cast(), err) },
    }
}

pub(crate) unsafe fn r3_c_ccodes_below_try(
    codes: *const u32,
    m: u32,
    limit: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = codes.cast_mut().cast();
    c.u[0] = u64::from(m);
    c.u[1] = u64::from(limit);
    unsafe { b3_op(90, &mut c, err) }
}

pub(crate) unsafe fn r3_c_cdict_match_try(
    d: *mut SiftCDictC,
    op: c_int,
    c_val: *const SiftColValueC,
    lut: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.i[1] = i64::from(op);
    c.p[0] = d.cast();
    c.p[1] = c_val.cast_mut().cast();
    c.p[2] = lut.cast();
    unsafe { b3_op(90, &mut c, err) }
}

pub(crate) unsafe fn r3_c_sb_append_try(
    cx: *mut HostMemCtx,
    buf: *mut *mut c_char,
    len: *mut usize,
    cap: *mut usize,
    s: *const c_char,
    slen: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur_len = unsafe { *len };
    let cur_cap = unsafe { *cap };
    let sl = slen as usize;
    let need = cur_len + sl + 1;
    if need > cur_cap {
        let mut ncap = if cur_cap != 0 { cur_cap * 2 } else { 256 };
        while ncap < need {
            ncap *= 2;
        }
        let cur_buf = unsafe { *buf };
        let new_p = if cur_buf.is_null() {
            let mut raw = ptr::null_mut();
            let st = unsafe { sift_cpg_palloc(cx.cast(), ncap, false, &mut raw, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            raw
        } else {
            let p = unsafe {
                crate::c_host::sift_host_realloc(cur_buf.cast(), ptr::null_mut(), ncap, err)
            };
            if p.is_null() {
                return if unsafe { (*err).status } != 0 {
                    SiftStatus::from_u32(unsafe { (*err).status })
                } else {
                    SiftStatus::ErrOom
                };
            }
            p
        };
        unsafe {
            *buf = new_p.cast();
            *cap = ncap;
        }
    }
    let dst = unsafe { *buf };
    if sl > 0 {
        unsafe { ptr::copy_nonoverlapping(s.cast::<u8>(), dst.cast::<u8>().add(cur_len), sl) };
    }
    unsafe {
        *len = cur_len + sl;
        *dst.add(cur_len + sl) = 0;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_c_cunit_keys_try(
    v: *const SiftCUnitViewC,
    sb: u32,
    keys: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { crate::r3_f1_bm_ffi::leaf_b1::ensure_keyed_body(v, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_rs_cunit_keys(v, sb, keys, err) }
}

pub(crate) unsafe fn r3_c_cunit_row_keys_try(
    v: *const SiftCUnitViewC,
    sb: u32,
    ords: *const u32,
    n: u32,
    keys: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { crate::r3_f1_bm_ffi::leaf_b1::ensure_keyed_body(v, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_rs_cunit_row_keys(v, sb, ords, n, keys, err) }
}

pub(crate) unsafe fn r3_c_ctest_run_try(
    t: *const SiftCTestC,
    c: *const SiftCChunkC,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_ctest_run(t.cast(), c, bits, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_cgord_str_order_try(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
    collid: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 8;
    c.p[0] = a.cast_mut().cast();
    c.u[0] = u64::from(alen);
    c.p[1] = b.cast_mut().cast();
    c.u[1] = u64::from(blen);
    c.u[2] = u64::from(collid);
    let st = unsafe { b3_op(90, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_c_cseg_decode_unit_leaves_try(
    seg: *mut c_void,
    u: u32,
    want: *const bool,
    b: *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 9;
    c.p[0] = seg;
    c.u[0] = u64::from(u);
    c.p[1] = want.cast_mut().cast();
    c.p[2] = b.cast();
    unsafe { b3_op(90, &mut c, err) }
}

pub(crate) unsafe fn r3_c_cache_create_in_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = parent.cast();
    c.p[1] = name.cast_mut().cast();
    let st = unsafe { b3_op(91, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut HostMemCtx };
    }
    st
}

pub(crate) unsafe fn r3_c_gkept_fail_hook_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    unsafe { b3_op(93, &mut c, err) }
}

pub(crate) unsafe fn r3_c_check_access_try(
    heap: *mut c_void,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = heap;
    c.u[0] = u64::from(flags);
    unsafe { b3_op(92, &mut c, err) }
}

pub(crate) unsafe fn dv_unit_cb_rs(
    base: *mut c_void,
    seg_p: *mut c_void,
    u: u32,
) -> *const SiftColDvUnitC {
    let o = unsafe { &mut *base.cast::<ColDvOvC>() };
    let seg = unsafe { &*seg_p.cast::<SiftColSegmentC>() };
    if o.cur_gen != seg.entry.seg_gen || o.cur_unit != u {
        let mut out_err_ptr: *const SiftColDvUnitC = ptr::null();
        let src = unsafe { &mut *o.src };
        let log = src.hflog;
        let n = unsafe { (*seg.sbdir.add(u as usize)).nrows };
        let nw = n.div_ceil(64) as usize;
        let bits = o.scratch;
        unsafe { ptr::write_bytes(bits, 0, nw) };
        let mut lq = CpgCall::default();
        lq.i[0] = 0;
        lq.p[0] = log;
        let mut ch = [0u8; 64];
        lq.p[1] = ch.as_mut_ptr().cast();
        unsafe { b2_q(23, &mut lq) };
        let log_gen = lq.u[1];
        if log_gen != src.hfgen {
            src.hf = -1;
        } else {
            unsafe {
                pg_rs_call(seg.index, |eb| {
                    let mut w = [0u8; 256];
                    let st = sift_rs_f1_tomb_key_begin(
                        w.as_mut_ptr().cast(),
                        log.cast(),
                        dv_key(seg.entry.seg_gen, u),
                        o.walk_cx.cast(),
                        eb,
                    );
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    let mut got = false;
                    loop {
                        let st =
                            sift_rs_f1_dv_next(w.as_mut_ptr().cast(), o.rec.cast(), &mut got, eb);
                        if st != SiftStatus::Ok {
                            sift_tomb_key_end(w.as_mut_ptr().cast());
                            return st;
                        }
                        if !got {
                            break;
                        }
                        let r = &*o.rec;
                        if r.generation != seg.entry.seg_gen || r.desc.part != u {
                            continue;
                        }
                        let dels = if r.xid == o.memo_xid && !sift_r3_trk_xid_is_current(r.xid) {
                            o.memo_deletes
                        } else {
                            let head = sift_abi::ffi::CSiftTomb {
                                key: 0,
                                xid: r.xid,
                                cid: r.cid,
                                succ: 0,
                                kind: SIFT_TOMB_DELETE,
                                flags: 0,
                                seq: 0,
                            };
                            let mut v = 0i32;
                            let st = sift_rs_f1_tomb_verdict(src.snap, &head, &mut v, eb);
                            if st != SiftStatus::Ok {
                                sift_tomb_key_end(w.as_mut_ptr().cast());
                                return st;
                            }
                            if v == SIFT_TOMB_UNKNOWN {
                                sift_tomb_key_end(w.as_mut_ptr().cast());
                                let mut q = CpgCall::default();
                                q.p[0] = src.index;
                                b2_q(21, &mut q);
                                let nm = core::ffi::CStr::from_ptr(q.p[1].cast()).to_string_lossy();
                                let msg = CString::new(format!(
                                    "a deletion record of index \"{nm}\" names a transaction that the commit log no longer holds"
                                ))
                                .unwrap_or_default();
                                let mut dc = CpgCall::default();
                                dc.i[0] = 14;
                                dc.i[1] = 3;
                                dc.p[0] = msg.as_ptr().cast_mut().cast();
                                dc.p[1] = src.index;
                                dc.p[2] = c"VACUUM the table to fold it, or REINDEX."
                                    .as_ptr()
                                    .cast_mut()
                                    .cast();
                                return b3_op(95, &mut dc, eb);
                            }
                            o.memo_xid = r.xid;
                            o.memo_deletes = v == B3_TOMB_DELETES;
                            o.memo_deletes
                        };
                        if !dels {
                            continue;
                        }
                        if r.desc.row_lo + r.desc.span > n {
                            sift_tomb_key_end(w.as_mut_ptr().cast());
                            let mut q = CpgCall::default();
                            q.p[0] = seg.index;
                            b2_q(21, &mut q);
                            let nm = core::ffi::CStr::from_ptr(q.p[1].cast()).to_string_lossy();
                            let msg = CString::new(format!(
                                "sift_col: a deletion record of index \"{nm}\" names rows past unit {u} of segment {}",
                                seg.entry.seg_gen
                            ))
                            .unwrap_or_default();
                            let mut dc = CpgCall::default();
                            dc.i[0] = 14;
                            dc.i[1] = 2;
                            dc.p[0] = msg.as_ptr().cast_mut().cast();
                            dc.p[1] = seg.index;
                            return b3_op(95, &mut dc, eb);
                        }
                        sift_dv_or_bits(o.rec, bits);
                    }
                    sift_tomb_key_end(w.as_mut_ptr().cast());
                    crate::r3_aex_ffi::sift_r3_mcxt_reset(o.walk_cx.cast());
                    SiftStatus::Ok
                });
            }
        }
        let mut ndead = 0u32;
        for i in 0..nw {
            ndead += unsafe { (*bits.add(i)).count_ones() };
        }
        o.cur_gen = seg.entry.seg_gen;
        o.cur_unit = u;
        o.cur_val = SiftColDvUnitC {
            ndead,
            bits: if ndead > 0 { bits } else { ptr::null() },
        };
        if ndead > 0 {
            unsafe {
                sift_col_marks_note(
                    src.index,
                    log_gen,
                    (COL_DV_UNIT_PRICE as u64) + u64::from(ndead) * (COL_DV_ROW_PRICE as u64),
                )
            };
        }
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_r3_mem_assert_within(&mut o.mt, eb)
            });
        }
        let _ = out_err_ptr;
    }
    if o.cur_val.ndead > 0 {
        &raw const o.cur_val
    } else {
        ptr::null()
    }
}

pub(crate) unsafe fn r3_c_dvec_open_try(src_p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let src = unsafe { &mut *src_p.cast::<SiftColSourceC>() };
    let mut skip = src.hflog.is_null();
    if !skip {
        let mut lq = CpgCall::default();
        lq.i[0] = 0;
        lq.p[0] = src.hflog;
        let mut ch = [0u8; 64];
        lq.p[1] = ch.as_mut_ptr().cast();
        let dvecs = unsafe { b2_q(23, &mut lq) };
        skip = dvecs == 0 || unsafe { r3_c_hf_ignore_tombs() };
    }
    if skip {
        return SiftStatus::Ok;
    }
    let mut oq = CpgCall::default();
    oq.i[0] = 22;
    oq.p[0] = src.hflog;
    let dv_oldest = unsafe { b3_q(17, &mut oq) as u32 };
    if xid_is_normal(dv_oldest) {
        let xs = unsafe { sift_cpg_xid_state(dv_oldest) };
        if xs == SIFT_XID_UNKNOWN {
            src.hf = -1;
            return SiftStatus::Ok;
        }
    }
    let mut raw = ptr::null_mut();
    let st =
        unsafe { sift_cpg_palloc(src.mcxt.cast(), size_of::<ColDvOvC>(), true, &mut raw, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let o = unsafe { &mut *raw.cast::<ColDvOvC>() };
    let st = unsafe {
        sift_cpg_mcxt_create(
            src.mcxt.cast(),
            c"sift_col deletion records".as_ptr(),
            false,
            (&raw mut o.cx).cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe {
        sift_cpg_mcxt_create(
            o.cx.cast(),
            c"sift_col deletion walk".as_ptr(),
            false,
            (&raw mut o.walk_cx).cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let budget = unsafe { sift_cpg_mem_budget(1, 1, 1) };
    let st =
        unsafe { sift_r3_mem_init_sub(&mut o.mt, c"col_dv_overlay".as_ptr(), o.cx, budget, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe {
        sift_cpg_palloc(
            o.cx.cast(),
            size_of::<CSiftDvRec>(),
            false,
            (&raw mut o.rec).cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe {
        sift_cpg_palloc(
            o.cx.cast(),
            SIFT_COL_NWORDS_MAX * size_of::<u64>(),
            false,
            (&raw mut o.scratch).cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut fq = CpgCall::default();
    fq.i[0] = 20;
    o.unit_fn = unsafe { b3_q(17, &mut fq) as usize as *const c_void };
    o.src = src;
    for i in 0..(src.nseg.max(0) as usize) {
        let seg = unsafe { (*src.seg.add(i)).seg.cast::<SiftColSegmentC>() };
        unsafe { (*seg).dv = (&raw mut o.unit_fn).cast() };
    }
    src.dvov = raw;
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_c_vis_filter_page_try(
    v: *const SiftColVisibilityC,
    blk: u32,
    om: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = v.cast_mut().cast();
    c.u[0] = u64::from(blk);
    c.p[1] = om.cast();
    unsafe { b3_op(85, &mut c, err) }
}

pub(crate) unsafe fn r3_c_vis_stream_try(
    v: *const SiftColVisibilityC,
    next: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    nextarg: *mut c_void,
    whole: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.p[0] = v.cast_mut().cast();
    c.p[1] = next.map_or(ptr::null_mut(), |f| f as *mut c_void);
    c.p[2] = nextarg;
    c.b[0] = whole;
    unsafe { b3_op(85, &mut c, err) }
}

#[inline]
pub(crate) unsafe fn r3_c_vis_counters_call(v: *const SiftColVisibilityC, hp: *mut i64) {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.p[0] = v.cast_mut().cast();
    c.p[1] = hp.cast();
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { b3_op(85, &mut c, &mut eb) };
}

unsafe fn col_source_alloc_rs(
    heap: *mut c_void,
    store: *mut c_void,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    flags: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftColSourceC, SiftStatus> {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = heap;
    c.p[1] = store;
    c.p[2] = schema.cast_mut().cast();
    c.p[3] = mcxt.cast();
    c.u[0] = u64::from(flags);
    let st = unsafe { b3_op(95, &mut c, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(c.u[0] as usize as *mut SiftColSourceC)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_open_table_pg_try(
    rel: *mut c_void,
    schema: *const SiftColSchema,
    dir: *mut c_void,
    layouts: *const *const SiftColSchema,
    vis: *const SiftColVisibilityC,
    heap_sbs: u32,
    mcxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let src_ptr = match unsafe {
        col_source_alloc_rs(
            rel,
            rel,
            schema,
            mcxt,
            SIFT_COLO_NOWBUF | SIFT_COLO_NOCHECKS | COLO_TABLE,
            err,
        )
    } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let old = unsafe { sift_cpg_mcxt_switch(mcxt.cast()) };
    let mut nsegs = 0 as c_int;
    let segs = unsafe { sift_r3_dir_segs(dir, &mut nsegs) };
    let shash = unsafe { (*schema).hash };
    let mut nseg = 0usize;
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(i) };
        let lay = unsafe { *layouts.add(i) };
        if e.kind == SIFT_SEG_IMMUTABLE
            && (e.flags & SIFT_SEG_SCOPE) == 0
            && unsafe { (*lay).hash } == shash
        {
            nseg += 1;
        }
    }
    let src = unsafe { &mut *src_ptr };
    src.dir = dir.cast();
    let mut seg_raw = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            ptr::null_mut(),
            nseg.max(1) * size_of::<ColCursorC>(),
            true,
            &mut seg_raw,
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_mcxt_switch(old) };
        return st;
    }
    src.seg = seg_raw.cast();
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &*segs.add(i) };
        let lay = unsafe { *layouts.add(i) };
        if e.kind == SIFT_SEG_IMMUTABLE
            && (e.flags & SIFT_SEG_SCOPE) == 0
            && unsafe { (*lay).hash } == shash
        {
            let mut seg_p: *mut SiftColSegmentC = ptr::null_mut();
            let st = unsafe { sift_rs_cseg_open(rel, e, mcxt, &mut seg_p, err) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_mcxt_switch(old) };
                return st;
            }
            if unsafe { (*(*seg_p).schema).hash } != shash {
                unsafe { sift_cpg_mcxt_switch(old) };
                return unsafe {
                    r3_c_invariant_fail_try(
                        c"sift_table: a segment holds another layout than its directory entry names".as_ptr(),
                        err,
                    )
                };
            }
            unsafe { (*src.seg.add(src.nseg as usize)).seg = seg_p.cast() };
            src.nseg += 1;
        }
    }
    unsafe { sift_col_segments_opened += i64::from(src.nseg) };
    src.visibility = unsafe { *vis };
    src.heap_sbs = heap_sbs;
    src.cnt.segments = src.nseg as u64;
    unsafe {
        sift_cpg_mcxt_switch(old);
        *out = src_ptr.cast();
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_c_open_pg_try(
    heap: *mut c_void,
    index: *mut c_void,
    snapshot: *mut c_void,
    mcxt: *mut HostMemCtx,
    flags: u32,
    view: *const c_void,
    mut keys: *const SiftKeyRangeC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { sift_cpg_mcxt_switch(mcxt.cast()) };
    let mut rq = CpgCall::default();
    rq.i[0] = 26;
    rq.p[0] = index;
    let rel_p = unsafe { b3_q(18, &mut rq) as usize as *const *const SiftColSchema };
    // `SiftColRel`: hdr(8), schema(8 @ offset 8)
    let schema = unsafe { *rel_p.add(1) };
    let src_ptr = match unsafe { col_source_alloc_rs(heap, index, schema, mcxt, flags, err) } {
        Ok(p) => p,
        Err(st) => {
            unsafe { sift_cpg_mcxt_switch(old) };
            return st;
        }
    };
    let src = unsafe { &mut *src_ptr };
    let mut tq = CpgCall::default();
    tq.i[0] = 18;
    let is_ser = unsafe { b3_q(17, &mut tq) != 0 };
    if tq.b[3] {
        keys = ptr::null();
    }
    let st = (|| -> SiftStatus {
        if (flags & SIFT_COLO_NOCHECKS) == 0 {
            let s = unsafe { sift_rs_col_check_access(heap, flags, err) };
            if s != SiftStatus::Ok {
                return s;
            }
        }
        if is_ser {
            let mut pc = CpgCall::default();
            pc.i[0] = 1;
            pc.p[0] = heap;
            pc.p[1] = snapshot;
            let s = unsafe { b3_op(95, &mut pc, err) };
            if s != SiftStatus::Ok {
                return s;
            }
        }
        if (flags & SIFT_COLO_SNAP_HELD) != 0 {
            src.snap = snapshot;
        } else {
            let mut sc = CpgCall::default();
            sc.i[0] = 10;
            sc.p[0] = snapshot;
            let s = unsafe { b3_op(95, &mut sc, err) };
            if s != SiftStatus::Ok {
                return s;
            }
            src.snap = sc.u[0] as usize as *mut c_void;
        }
        let mut leader_end = false;
        let s = unsafe {
            sift_rs_scan_view_load(src_ptr.cast(), heap, view, keys, &mut leader_end, err)
        };
        if s != SiftStatus::Ok {
            return s;
        }
        let s = unsafe { sift_rs_segments_pin(src_ptr.cast(), flags, err) };
        if s != SiftStatus::Ok {
            return s;
        }
        let dir_ref = unsafe { &*src.dir.cast::<CSiftDirSnapshot>() };
        let meta_flags = u32::from_ne_bytes([
            dir_ref.meta[20],
            dir_ref.meta[21],
            dir_ref.meta[22],
            dir_ref.meta[23],
        ]);
        let mut qc = CpgCall::default();
        qc.i[0] = 11;
        qc.p[0] = index;
        qc.u[0] = u64::from(meta_flags);
        let s = unsafe { b3_op(95, &mut qc, err) };
        if s != SiftStatus::Ok {
            return s;
        }
        let s = unsafe { sift_rs_col_hf_open(src_ptr.cast(), err) };
        if s != SiftStatus::Ok {
            return s;
        }
        let mut gc = CpgCall::default();
        gc.i[0] = 2;
        let s = unsafe { b3_op(93, &mut gc, err) };
        if s != SiftStatus::Ok {
            return s;
        }
        let mut dc = CpgCall::default();
        dc.i[0] = 4;
        dc.p[0] = src.dir.cast();
        dc.u[0] = u64::from(unsafe { (*src.schema).hash });
        dc.b[0] = false;
        let s = unsafe { b3_op(95, &mut dc, err) };
        if s != SiftStatus::Ok {
            return s;
        }
        if (meta_flags & SIFT_COL_META_FLAG) == 0 || dc.u[0] != 0 {
            let mut ec = CpgCall::default();
            ec.i[0] = 4;
            ec.p[0] = index;
            ec.b[0] = true;
            return unsafe { b3_op(95, &mut ec, err) };
        }
        let mut nsegs = 0 as c_int;
        let segs = unsafe { sift_r3_dir_segs(src.dir.cast(), &mut nsegs) };
        let mut seg_raw = ptr::null_mut();
        let s = unsafe {
            sift_cpg_palloc(
                ptr::null_mut(),
                (nsegs.max(1) as usize) * size_of::<ColCursorC>(),
                true,
                &mut seg_raw,
                err,
            )
        };
        if s != SiftStatus::Ok {
            return s;
        }
        src.seg = seg_raw.cast();
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_IMMUTABLE {
                let mut seg_p: *mut SiftColSegmentC = ptr::null_mut();
                let s = unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg_p, err) };
                if s != SiftStatus::Ok {
                    return s;
                }
                unsafe { (*src.seg.add(src.nseg as usize)).seg = seg_p.cast() };
                src.nseg += 1;
            }
        }
        unsafe { sift_col_segments_opened += i64::from(src.nseg) };
        let s = unsafe { sift_rs_col_dv_open(src_ptr.cast(), err) };
        if s != SiftStatus::Ok {
            return s;
        }
        let s =
            unsafe { sift_rs_vis_begin(&raw mut src.vis, heap, snapshot, ptr::null_mut(), 0, err) };
        if s != SiftStatus::Ok {
            return s;
        }
        unsafe { r3_c_jitter() };
        let mut vq = CpgCall::default();
        vq.i[0] = 21;
        vq.p[0] = src_ptr.cast();
        unsafe { b3_q(17, &mut vq) };
        if !leader_end {
            for i in 0..(src.nseg.max(0) as usize) {
                let seg = unsafe { &*(*src.seg.add(i)).seg.cast::<SiftColSegmentC>() };
                if unsafe { r3_c_cseg_keyed((&raw const seg.entry).cast()) } && seg.nsb > 0 {
                    let last_id = unsafe { (*seg.sbdir.add((seg.nsb - 1) as usize)).id };
                    src.heap_sbs = src.heap_sbs.max(last_id + 1);
                }
            }
        }
        src.cnt.segments = src.nseg as u64;
        SiftStatus::Ok
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    if st == SiftStatus::Ok {
        unsafe { *out = src_ptr.cast() };
    }
    st
}

pub(crate) unsafe fn r3_c_close_pg_try(src_p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let src = unsafe { &mut *src_p.cast::<SiftColSourceC>() };
    for i in 0..(src.nseg.max(0) as usize) {
        let seg = unsafe { (*src.seg.add(i)).seg.cast::<SiftColSegmentC>() };
        let st = unsafe { sift_rs_cseg_close(seg, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if (src.flags & COLO_TABLE) == 0 {
        let mut rc = CpgCall::default();
        rc.i[1] = i64::from(src.dirbuf);
        let st = unsafe { b2_op(111, &mut rc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut vc = CpgCall::default();
        vc.i[0] = 6;
        vc.p[0] = src_p;
        let st = unsafe { b3_op(85, &mut vc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if (src.flags & SIFT_COLO_SNAP_HELD) == 0 {
            let mut uc = CpgCall::default();
            uc.i[0] = 1;
            uc.p[0] = src.snap;
            let st = unsafe { b1_op(60, &mut uc, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn r3_c_paranoid_report(
    src: *mut c_void,
    cu: *const ColUnitC,
    blk: u32,
    off: u16,
) {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = src;
    c.p[1] = cu.cast_mut().cast();
    c.u[0] = u64::from(blk);
    c.u[1] = u64::from(off);
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { b3_op(93, &mut c, &mut eb) };
}
