//! BM25 segment inspection & verification (`sift.segments`, `sift.index_info`,
//! `sift.worker_state_dir`, `sift.worker_history_dir`, `sift.segment_postings`,
//! `sift.verify`, `sift_bm25_check`, `sift_bm25_stats`, `sift_maintenance_busy`)
//! (migrated from `src/host_pg/bm25_seg_sql.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_bm25::highlight::SeenBlocks;
use sift_host::SiftError;

use super::exports_plan::CSiftIndexStats;
use super::wbuf_open::wbuf_summary;
use super::wread::{wbuf_close, wbuf_next, wbuf_open, wbuf_verify};
use super::{
    COL_BOOL, COL_CSTR, COL_F64, COL_I32, COL_I64, COL_TS, pg_emit_row, pg_op, pg_result_row,
};
use crate::bm25_engine::analyze::{
    RsAnalyzer, sift_analyzer_reset, sift_rs_analyzer_create, sift_rs_analyzer_drop,
};
use crate::bm25_engine::analyze_doc::{
    sift_analyzer_spare_terms, sift_rs_analyze_doc, sift_rs_analyzer_expand_prefixes,
};
use crate::bm25_engine::query_api::read_bm25_limits;
use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq};
use crate::flip1_bm25::walk_api::CSiftSegStats;
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};
use crate::guard::{host_try, opt_slice};
use crate::r3_bm25_ffi::eval_abi::CSiftWbufDoc;
use crate::r3_bm25_ffi::host_ops::eval_ops::r3_eval_dir_k1_b;
use crate::r3_bm25_ffi::host_ops::io_ops::{r3_host_dir_segs, r3_seg_maint_budget};
use crate::r3_bm25_ffi::host_ops::live_ops::{r3_host_analyzer_cfg_from_index, r3_seg_live_ndead};
use crate::r3_bm25_ffi::host_ops::seg_ops::r3_seg_read_header;
use crate::r3_bm25_ffi::host_ops::{
    r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_reset,
    r3_host_mcxt_switch, r3_host_pfree, sift_bm25_host_is_utf8,
};
use crate::r3_bm25_ffi::liveness::{sift_rs_r3_seg_live_docs, sift_rs_r3_seg_page_live};
use crate::r3_bm25_ffi::livestream::sift_rs_r3_seg_stream;
use crate::r3_bm25_ffi::seg_abi::{
    CSiftDocChunk, CSiftLive, CSiftScoreRef, CSiftSegSink, CSiftSegment, SIFT_SEC_DICT,
    SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS,
};
const SIFT_SEC_DICTIDX: usize = 3;
use crate::r3_bm25_ffi::segment::{sift_rs_r3_seg_docs_next, sift_rs_r3_seg_open, sift_seg_close};

const PG_BLCKSZ_I64: i64 = sift_abi::pg::BLCKSZ as i64;
const SIFT_SEG_WBUF_OPEN: u8 = 2;
const SIFT_SEG_WBUF_SEALED: u8 = 3;
const SIFT_SEG_TOMB: u8 = 4;
const SIFT_SEG_VALRUN: u8 = 5;
const SIFT_SEG_DIRTY: u16 = 0x0001;
const SIFT_SB_PAGES: u32 = 256;
const SIFT_DF_CLASSES: usize = 9;
const SIFT_DIR_POLICY_MAX: i32 = 1024;
const SIFT_WBUF_SUMMARY_OFF: usize = 104;
const SIFT_WBUF_SUMMARY_MAGIC: u32 = 0x5357_4253;
const SIFT_PT_WBUFHEADER: u64 = 6;
const DF_CLASS_NAMES: [&CStr; SIFT_DF_CLASSES] = [
    c"1",
    c"2",
    c"3-15",
    c"16-127",
    c"128-1K",
    c"1K-8K",
    c"8K-64K",
    c"64K-512K",
    c"512K+",
];

pub(crate) fn kind_name_cstr(kind: u8) -> &'static CStr {
    match kind {
        SIFT_SEG_IMMUTABLE => c"immutable",
        SIFT_SEG_WBUF_OPEN => c"buffer",
        SIFT_SEG_WBUF_SEALED => c"sealed buffer",
        SIFT_SEG_TOMB => c"tombstones",
        SIFT_SEG_VALRUN => c"value run",
        _ => c"unknown",
    }
}

pub(crate) fn open_seg_rs(
    index: *mut c_void,
    entry: &SiftSegEntry,
    mcxt: *mut c_void,
    once: bool,
) -> Result<*mut CSiftSegment, SiftError> {
    let mut seg = ptr::null_mut();
    host_try(|eb| unsafe { sift_rs_r3_seg_open(index, entry, mcxt, once, &raw mut seg, eb) })?;
    Ok(seg)
}

pub(crate) fn meta_ref_from_snap(snap: *const c_void) -> CSiftScoreRef {
    let mut k1 = 0.0f32;
    let mut b = 0.0f32;
    unsafe { r3_eval_dir_k1_b(snap, &raw mut k1, &raw mut b) };
    CSiftScoreRef {
        k1,
        b,
        avgdl: 0.0,
        avgdl_ref: [0.0; 14],
    }
}

pub(crate) fn seg_walk_op(
    seg: *mut CSiftSegment,
    score_ref: &CSiftScoreRef,
    verify: bool,
    st: &mut CSiftSegStats,
    visit: *mut c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let _ = pg_op(30, 6, |c| {
        c.p[0] = seg.cast();
        c.p[1] = (score_ref as *const CSiftScoreRef).cast_mut().cast();
        c.p[2] = (st as *mut CSiftSegStats).cast();
        c.p[3] = visit;
        c.p[4] = arg;
        c.b[0] = verify;
    })?;
    Ok(())
}

pub(crate) fn with_srf_segs(
    fcinfo: *mut c_void,
    col_fn: Option<&CStr>,
    f: impl FnOnce(*mut c_void, *mut c_void, *mut c_void, u64, &[SiftSegEntry]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let beg = pg_op(30, 0, |c| {
        c.p[0] = fcinfo;
        c.p[1] = col_fn.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
        c.b[0] = true;
    })?;
    let (index, snap, cxt) = (beg.p[1], beg.p[2], beg.p[3]);
    let mut nsegs: c_int = 0;
    let segs =
        unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) }.to_vec();
    let res = f(index, snap, cxt, beg.u[0], &segs);
    let _ = pg_op(30, 3, |c| c.p[0] = index);
    res
}

pub(crate) fn sql_sift_segments(fcinfo: *mut c_void) -> Result<(), SiftError> {
    const KINDS: [u8; 17] = [
        COL_I64, COL_CSTR, COL_I64, COL_I64, COL_F64, COL_I64, COL_I32, COL_I32, COL_BOOL, COL_I64,
        COL_F64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I32, COL_I64,
    ];
    with_srf_segs(
        fcinfo,
        Some(c"col_segments"),
        |index, _snap, cxt, _fm, segs| {
            for e in segs {
                let (ndocs, sum_dl, bytes) = if e.kind != SIFT_SEG_IMMUTABLE {
                    let (nd, dl, np) = wbuf_summary(index, e)?;
                    (nd, dl, np * (PG_BLCKSZ_I64 as u64))
                } else {
                    (e.ndocs, e.sum_dl, e.bytes)
                };
                let avgdl = if ndocs != 0 {
                    (sum_dl as f64) / (ndocs as f64)
                } else {
                    0.0
                };
                let mut vals = [0u64; 17];
                let mut nulls = [false; 17];
                vals[0] = e.seg_gen;
                vals[1] = kind_name_cstr(e.kind).as_ptr() as usize as u64;
                vals[2] = ndocs;
                vals[3] = sum_dl;
                vals[4] = avgdl.to_bits();
                vals[5] = bytes;
                vals[6] = u64::from(e.sb_lo);
                vals[7] = u64::from(e.sb_hi);
                vals[8] = u64::from((e.flags & SIFT_SEG_DIRTY) != 0);
                nulls[9..17].fill(true);
                if e.kind == SIFT_SEG_IMMUTABLE {
                    let seg = open_seg_rs(index, e, cxt, false)?;
                    let mut live_docs = 0u64;
                    let lr = host_try(|eb| unsafe {
                        sift_rs_r3_seg_live_docs(seg, &raw mut live_docs, eb)
                    });
                    let hdr = unsafe { *(*seg).hdr };
                    unsafe { sift_seg_close(seg) };
                    lr?;
                    let s = hdr.sections;
                    vals[9] = hdr.nterms;
                    vals[10] = f64::from(hdr.avgdl_ref).to_bits();
                    vals[11] = s[SIFT_SEC_DOCMAP].len;
                    vals[12] = s[SIFT_SEC_POSTINGS].len;
                    vals[13] = s[SIFT_SEC_DICT].len
                        + s[SIFT_SEC_DICTIDX].len
                        + u64::from(hdr.dictroot_n) * 8;
                    vals[14] = u64::from(hdr.live_npages) * (PG_BLCKSZ_I64 as u64);
                    vals[15] = u64::from(hdr.nextents);
                    vals[16] = e.ndocs.saturating_sub(live_docs);
                    nulls[9..17].fill(false);
                }
                pg_emit_row(fcinfo, &KINDS, &vals, &nulls)?;
                if e.kind == SIFT_SEG_IMMUTABLE {
                    unsafe { r3_host_mcxt_reset(cxt) };
                }
            }
            Ok(())
        },
    )
}

pub(crate) fn bm25_stats_snap(
    index: *mut c_void,
    snap: *const c_void,
    st_ptr: *mut CSiftIndexStats,
) -> Result<(), SiftError> {
    let mut nsegs: c_int = 0;
    let segs =
        unsafe { opt_slice(r3_host_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) }.to_vec();
    let mut segments = 0i64;
    let mut rows = 0u64;
    let mut dead_rows = 0u64;
    let mut buffered_rows = 0u64;
    for e in &segs {
        if e.kind == SIFT_SEG_IMMUTABLE {
            segments += 1;
            rows += e.ndocs;
            if (e.flags & SIFT_SEG_DIRTY) != 0 {
                let mut hdr = ptr::null_mut();
                host_try(|eb| unsafe { r3_seg_read_header(index, e, &raw mut hdr, eb) })?;
                let h = unsafe { *hdr };
                unsafe { r3_host_pfree(hdr.cast()) };
                let live = CSiftLive {
                    index,
                    seg_gen: e.seg_gen,
                    first: h.live_first,
                    npages: h.live_npages,
                    nsb: h.sb_hi.wrapping_sub(h.sb_lo).wrapping_add(1),
                    nbits: h.ndocs,
                };
                let mut ndead = 0u64;
                host_try(|eb| unsafe { r3_seg_live_ndead(&raw const live, &raw mut ndead, eb) })?;
                dead_rows += ndead;
            }
        } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
            let (nd, _, _) = wbuf_summary(index, e)?;
            buffered_rows += nd;
        }
    }
    unsafe {
        (*st_ptr).segments += segments;
        (*st_ptr).rows += rows as i64;
        (*st_ptr).dead_rows += dead_rows as i64;
        (*st_ptr).buffered_rows += buffered_rows as i64;
    }
    Ok(())
}

pub(crate) fn bm25_stats(
    index: *mut c_void,
    st_ptr: *mut CSiftIndexStats,
) -> Result<(), SiftError> {
    let snap = pg_op(10, 1, |c| c.p[0] = index)?.p[1];
    let res = bm25_stats_snap(index, snap, st_ptr);
    let _ = pg_op(10, 2, |c| c.p[0] = snap);
    res
}

pub(crate) fn maintenance_busy(index: *mut c_void) -> Result<bool, SiftError> {
    Ok(pg_op(30, 4, |c| c.p[0] = index)?.b[0])
}

pub(crate) fn sql_sift_index_info(fcinfo: *mut c_void, out: *mut u64) -> Result<(), SiftError> {
    let beg = pg_op(30, 0, |c| {
        c.p[0] = fcinfo;
        c.p[1] = c"col_index_info".as_ptr().cast_mut().cast();
        c.b[1] = true;
    })?;
    let index = beg.p[1];
    let snap = beg.p[2];
    let in_rec = beg.b[0];
    let mut nsegs: c_int = 0;
    let _ = unsafe { r3_host_dir_segs(snap, &mut nsegs) };
    let busy = if in_rec {
        false
    } else {
        maintenance_busy(index)?
    };
    let _ = pg_op(30, 3, |c| c.p[0] = index);
    const KINDS: [u8; 10] = [
        COL_I64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I32, COL_I32, COL_I64, COL_I64, COL_BOOL,
    ];
    let vals = [
        beg.u[1],
        beg.u[2],
        beg.u[3],
        beg.u[4],
        beg.u[5],
        nsegs as u64,
        SIFT_DIR_POLICY_MAX as u64,
        beg.u[6],
        beg.u[7],
        u64::from(busy),
    ];
    let mut nulls = [false; 10];
    nulls[9] = in_rec;
    let d = pg_result_row(fcinfo, &KINDS, &vals, &nulls)?;
    unsafe { *out = d };
    Ok(())
}

pub(crate) fn sql_sift_worker_state_dir(
    fcinfo: *mut c_void,
    out: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    let r = pg_op(30, 5, |c| {
        c.p[0] = fcinfo;
        c.b[0] = false;
    })?;
    if r.b[0] {
        unsafe { *isnull = true };
        return Ok(());
    }
    let fails = r.u[2];
    let failed_at = r.i[2];
    let in_rec = r.b[1];
    let busy = r.b[2];
    const KINDS: [u8; 8] = [
        COL_I32, COL_I32, COL_BOOL, COL_I32, COL_TS, COL_TS, COL_CSTR, COL_CSTR,
    ];
    let vals = [
        r.u[0],
        r.u[1],
        u64::from(!in_rec && busy),
        fails,
        failed_at as u64,
        r.i[3] as u64,
        r.p[1] as usize as u64,
        r.p[2] as usize as u64,
    ];
    let nulls = [
        false,
        false,
        in_rec,
        false,
        failed_at == 0,
        fails == 0,
        failed_at == 0,
        failed_at == 0,
    ];
    let d = pg_result_row(fcinfo, &KINDS, &vals, &nulls)?;
    unsafe {
        *out = d;
        *isnull = false;
    }
    Ok(())
}

pub(crate) fn sql_sift_worker_history_dir(
    fcinfo: *mut c_void,
    out: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    let r = pg_op(30, 5, |c| {
        c.p[0] = fcinfo;
        c.b[0] = true;
    })?;
    if r.b[0] {
        unsafe { *isnull = true };
        return Ok(());
    }
    const KINDS: [u8; 4] = [COL_TS, COL_CSTR, COL_I64, COL_I64];
    if r.b[1] {
        let d = pg_result_row(fcinfo, &KINDS, &[0; 4], &[true; 4])?;
        unsafe {
            *out = d;
            *isnull = false;
        }
        return Ok(());
    }
    let ok_at = r.i[1];
    let vals = [ok_at as u64, r.p[1] as usize as u64, r.i[2] as u64, r.u[0]];
    let nulls = [ok_at == 0, ok_at == 0, ok_at == 0, false];
    let d = pg_result_row(fcinfo, &KINDS, &vals, &nulls)?;
    unsafe {
        *out = d;
        *isnull = false;
    }
    Ok(())
}

pub(crate) fn sql_sift_segment_postings(fcinfo: *mut c_void) -> Result<(), SiftError> {
    const KINDS: [u8; 10] = [
        COL_I64, COL_CSTR, COL_I64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I64, COL_F64,
    ];
    let nulls = [false; 10];
    with_srf_segs(fcinfo, None, |index, snap, cxt, _fm, segs| {
        let score_ref = meta_ref_from_snap(snap);
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let old = unsafe { r3_host_mcxt_switch(cxt) };
            let seg = open_seg_rs(index, e, cxt, false);
            let mut st = unsafe { MaybeUninit::<CSiftSegStats>::zeroed().assume_init() };
            let wr = seg.and_then(|s| {
                let r = seg_walk_op(
                    s,
                    &score_ref,
                    false,
                    &mut st,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                unsafe { sift_seg_close(s) };
                r
            });
            unsafe { r3_host_mcxt_switch(old) };
            wr?;
            for (cl, name) in DF_CLASS_NAMES.iter().enumerate() {
                let s = &st.cls[cl];
                if s.terms == 0 {
                    continue;
                }
                let bpp = 8.0 * ((s.codec_bytes + s.sidecar_bytes) as f64) / (s.postings as f64);
                let vals = [
                    e.seg_gen,
                    name.as_ptr() as usize as u64,
                    s.terms,
                    s.postings,
                    s.inline_terms,
                    s.list_terms,
                    s.grouped_terms,
                    s.codec_bytes,
                    s.sidecar_bytes,
                    bpp.to_bits(),
                ];
                pg_emit_row(fcinfo, &KINDS, &vals, &nulls)?;
            }
            unsafe { r3_host_mcxt_reset(cxt) };
        }
        Ok(())
    })
}

pub(crate) use super::seg_verify::{
    bm25_check, dispatch_entry, sql_sift_verify, sql_test_wbuf_legacy_summary, verify_step_heap,
    verify_step_segment, verify_step_totals,
};
