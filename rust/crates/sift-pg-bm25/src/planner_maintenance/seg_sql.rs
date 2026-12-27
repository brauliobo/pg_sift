use super::exports_plan::CSiftIndexStats;
use super::sql_workers;
use super::wbuf_open::wbuf_summary;
use super::{COL_BOOL, COL_CSTR, COL_F64, COL_I32, COL_I64, COL_TS, pg_emit_row, pg_result_row};
use crate::SiftSegEntry;
use crate::consts::{
    SIFT_DF_CLASSES, SIFT_SEC_DICTIDX, SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED,
};
use crate::dispatch::eval::eval_dir_k1_b;
use crate::dispatch::io::pg_dir_segs;
use crate::dispatch::live::seg_live_ndead;
use crate::dispatch::seg::seg_read_header;
use crate::dispatch::{pg_mcxt_reset, pg_mcxt_switch, pg_pfree};
use crate::guard::opt_slice;
use crate::liveness::sift_rs_r3_seg_live_docs;
use crate::planner_maintenance::{maintenance, write_buffer};
use crate::seg_abi::{
    CSiftLive, CSiftScoreRef, CSiftSegment, SIFT_SEC_DICT, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS,
};
use crate::segment::{sift_rs_r3_seg_open, sift_seg_close};
use crate::walk_api::CSiftSegStats;
use core::ffi::{CStr, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_DIR_POLICY_MAX;
const PG_BLCKSZ_I64: i64 = sift_abi::pg::BLCKSZ as i64;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SIFT_SEG_TOMB;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SIFT_SEG_VALRUN;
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
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntry,
    mcxt: *mut sift_abi::HostMemCtx,
    once: bool,
) -> Result<*mut CSiftSegment, SiftError> {
    let mut seg = ptr::null_mut();
    host_status!(sift_rs_r3_seg_open, index, entry, mcxt, once, &raw mut seg)?;
    Ok(seg)
}
pub(crate) fn meta_ref_from_snap(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
) -> CSiftScoreRef {
    let (mut k1, mut b) = (0.0f32, 0.0f32);
    unsafe { eval_dir_k1_b(snap.cast(), &raw mut k1, &raw mut b) };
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
    visit: crate::walk_api::SiftWalkVisitFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    super::pg_syms::pg_try(|| unsafe {
        crate::walk_api::sift_seg_walk(seg, score_ref, verify, st, visit, arg)
    })
}
pub(crate) fn with_srf_segs(
    fcinfo: *mut sift_abi::HostCallInfo,
    col_fn: Option<&CStr>,
    f: impl FnOnce(*mut c_void, *mut c_void, *mut c_void, u64, &[SiftSegEntry]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let beg = sql_workers::sql_open(
        fcinfo,
        col_fn.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()),
        true,
        false,
    )?;
    let (index, snap, cxt) = (beg.index, beg.snap, beg.context);
    let mut nsegs: c_int = 0;
    let segs = unsafe { opt_slice(pg_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) }.to_vec();
    let res = f(index.cast(), snap.cast(), cxt.cast(), beg.minor, &segs);
    let _ = write_buffer::close_index(index, false);
    res
}
pub(crate) fn sql_sift_segments(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        const SEGMENTS_KINDS: [u8; 17] = [
            COL_I64, COL_CSTR, COL_I64, COL_I64, COL_F64, COL_I64, COL_I32, COL_I32, COL_BOOL,
            COL_I64, COL_F64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I32, COL_I64,
        ];
        with_srf_segs(
            fcinfo,
            Some(c"col_segments"),
            |index, _snap, cxt, _fm, segs| {
                for e in segs {
                    let (ndocs, sum_dl, bytes) = if e.kind != SIFT_SEG_IMMUTABLE {
                        let (nd, dl, np) = wbuf_summary(index.cast(), e)?;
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
                        let seg = open_seg_rs(index.cast(), e, cxt.cast(), false)?;
                        let mut live_docs = 0u64;
                        let lr = host_status!(sift_rs_r3_seg_live_docs, seg, &raw mut live_docs);
                        let hdr = *(*seg).hdr;
                        sift_seg_close(seg);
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
                    pg_emit_row(fcinfo, &SEGMENTS_KINDS, &vals, &nulls)?;
                    if e.kind == SIFT_SEG_IMMUTABLE {
                        pg_mcxt_reset(cxt.cast());
                    }
                }
                Ok(())
            },
        )
    }
}
pub(crate) fn bm25_stats_snap(
    index: *mut sift_abi::HostRel,
    snap: *const c_void,
    st_ptr: *mut CSiftIndexStats,
) -> Result<(), SiftError> {
    unsafe {
        let mut nsegs: c_int = 0;
        let segs =
            (opt_slice(pg_dir_segs(snap.cast(), &mut nsegs), nsegs.max(0) as usize)).to_vec();
        let (mut segments, mut rows, mut dead_rows) = (0i64, 0u64, 0u64);
        let mut buffered_rows = 0u64;
        for e in &segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                segments += 1;
                rows += e.ndocs;
                if (e.flags & SIFT_SEG_DIRTY) != 0 {
                    let mut hdr = ptr::null_mut();
                    host_status!(seg_read_header, index, e, &raw mut hdr)?;
                    let h = *hdr;
                    pg_pfree(hdr);
                    let live = CSiftLive {
                        index,
                        seg_gen: e.seg_gen,
                        first: h.live_first,
                        npages: h.live_npages,
                        nsb: h.sb_hi.wrapping_sub(h.sb_lo).wrapping_add(1),
                        nbits: h.ndocs,
                    };
                    let mut ndead = 0u64;
                    host_status!(seg_live_ndead, &raw const live, &raw mut ndead)?;
                    dead_rows += ndead;
                }
            } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (nd, _, _) = wbuf_summary(index, e)?;
                buffered_rows += nd;
            }
        }
        (*st_ptr).segments += segments;
        (*st_ptr).rows += rows as i64;
        (*st_ptr).dead_rows += dead_rows as i64;
        (*st_ptr).buffered_rows += buffered_rows as i64;
        Ok(())
    }
}
pub(crate) fn bm25_stats(
    index: *mut sift_abi::HostRel,
    st_ptr: *mut CSiftIndexStats,
) -> Result<(), SiftError> {
    let snap = maintenance::read_dir(index)?.snap;
    let res = bm25_stats_snap(index, snap.cast(), st_ptr);
    let _ = maintenance::free_dir(snap);
    res
}
pub(crate) fn maintenance_busy(index: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    Ok(write_buffer::maintenance_busy(index)?)
}
pub(crate) fn sql_sift_index_info(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    let beg = sql_workers::sql_open(
        fcinfo,
        c"col_index_info".as_ptr().cast_mut().cast(),
        false,
        true,
    )?;
    let index = beg.index;
    let snap = beg.snap;
    let in_rec = beg.recovery;
    let mut nsegs: c_int = 0;
    let _ = unsafe { pg_dir_segs(snap, &mut nsegs) };
    let busy = if in_rec {
        false
    } else {
        maintenance_busy(index)?
    };
    let _ = write_buffer::close_index(index, false);
    const INDEX_INFO_KINDS: [u8; 10] = [
        COL_I64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I32, COL_I32, COL_I64, COL_I64, COL_BOOL,
    ];
    let vals = [
        beg.blocks,
        beg.high_water,
        beg.free_blocks,
        beg.reusable,
        beg.records,
        nsegs as u64,
        SIFT_DIR_POLICY_MAX as u64,
        beg.docs,
        beg.length,
        u64::from(busy),
    ];
    let mut nulls = [false; 10];
    nulls[9] = in_rec;
    let d = pg_result_row(fcinfo, &INDEX_INFO_KINDS, &vals, &nulls)?;
    unsafe { *out = d };
    Ok(())
}
pub(crate) fn sql_sift_worker_state_dir(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = sql_workers::worker_dir_sql(fcinfo, false)?;
        if r.missing {
            *isnull = true;
            return Ok(());
        }
        let (fails, failed_at, in_rec, busy) = (r.failures, r.timestamp, r.recovery, r.busy);
        const WORKER_STATE_DIR_KINDS: [u8; 8] = [
            COL_I32, COL_I32, COL_BOOL, COL_I32, COL_TS, COL_TS, COL_CSTR, COL_CSTR,
        ];
        let vals = [
            r.segments,
            r.sealed,
            u64::from(!in_rec && busy),
            fails,
            failed_at as u64,
            r.retry as u64,
            r.state as usize as u64,
            r.message as usize as u64,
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
        let d = pg_result_row(fcinfo, &WORKER_STATE_DIR_KINDS, &vals, &nulls)?;
        *out = d;
        *isnull = false;
        Ok(())
    }
}
pub(crate) fn sql_sift_worker_history_dir(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = sql_workers::worker_dir_sql(fcinfo, true)?;
        if r.missing {
            *isnull = true;
            return Ok(());
        }
        const WORKER_HISTORY_DIR_KINDS: [u8; 4] = [COL_TS, COL_CSTR, COL_I64, COL_I64];
        if r.recovery {
            let d = pg_result_row(fcinfo, &WORKER_HISTORY_DIR_KINDS, &[0; 4], &[true; 4])?;
            *out = d;
            *isnull = false;
            return Ok(());
        }
        let ok_at = r.start;
        let vals = [
            ok_at as u64,
            r.state as usize as u64,
            r.timestamp as u64,
            r.segments,
        ];
        let nulls = [ok_at == 0, ok_at == 0, ok_at == 0, false];
        let d = pg_result_row(fcinfo, &WORKER_HISTORY_DIR_KINDS, &vals, &nulls)?;
        *out = d;
        *isnull = false;
        Ok(())
    }
}
pub(crate) fn sql_sift_segment_postings(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), SiftError> {
    unsafe {
        const SEGMENT_POSTINGS_KINDS: [u8; 10] = [
            COL_I64, COL_CSTR, COL_I64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I64, COL_I64,
            COL_F64,
        ];
        let nulls = [false; 10];
        with_srf_segs(fcinfo, None, |index, snap, cxt, _fm, segs| {
            let score_ref = meta_ref_from_snap(snap.cast());
            for e in segs {
                if e.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let old = pg_mcxt_switch(cxt.cast());
                let seg = open_seg_rs(index.cast(), e, cxt.cast(), false);
                let mut st = MaybeUninit::<CSiftSegStats>::zeroed().assume_init();
                let wr = seg.and_then(|s| {
                    let r = seg_walk_op(s, &score_ref, false, &mut st, None, ptr::null_mut());
                    sift_seg_close(s);
                    r
                });
                pg_mcxt_switch(old);
                wr?;
                for (cl, name) in DF_CLASS_NAMES.iter().enumerate() {
                    let s = &st.cls[cl];
                    if s.terms == 0 {
                        continue;
                    }
                    let bpp =
                        8.0 * ((s.codec_bytes + s.sidecar_bytes) as f64) / (s.postings as f64);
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
                    pg_emit_row(fcinfo, &SEGMENT_POSTINGS_KINDS, &vals, &nulls)?;
                }
                pg_mcxt_reset(cxt.cast());
            }
            Ok(())
        })
    }
}
pub(crate) use super::seg_verify::{
    bm25_check, sql_sift_verify, sql_test_wbuf_legacy_summary, verify_step_heap,
    verify_step_segment, verify_step_totals,
};
