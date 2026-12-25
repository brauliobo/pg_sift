//! Rust drivers for Format 1 SQL maintenance/inspection functions (`sift.col_f1_*`,
//! `sift.col_repair`, `sift.col_stats`) and background worker / build_merge / track_step /
//! promote / roots_verify orchestration, calling thin PG leaf primitives in `f1_pg_maint.c`
//! and shared `col_pg_prim.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use std::ffi::CString;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_arg_bool, sift_cpg_arg_oid, sift_cpg_cstr_to_text, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_srf_init, sift_cpg_tuple_form_datum,
    sift_host_pg_mcxt_delete,
};
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::maint::inspect_orch::{
    R3ExtRowC, SiftIndexStatsC, sift_rs_maint_extents_emit, sift_rs_maint_index_info_scan,
    sift_rs_maint_leaves_emit, sift_rs_maint_leaves_scan, sift_rs_maint_repair_scan,
    sift_rs_maint_segments_sql, sift_rs_maint_stats_scan,
};
use crate::r3_f1_bm_ffi::maint::merge_orch::{begin_colw_with_fill, sift_rs_maint_set_unordered};
use crate::r3_f1_bm_ffi::maint::ops::{
    MNT_OP_BUILD_MERGE_RUN, MNT_OP_CLOSE_REL, MNT_OP_DIR_FREE, MNT_OP_DIR_READ,
    MNT_OP_OPEN_INSPECT, MNT_OP_PROMOTE_COMMIT, MNT_OP_PROMOTE_POST_WRITE, MNT_OP_PROMOTE_PREP,
    MNT_OP_ROOTS_CHECK_COMMIT, MNT_OP_SQL_EXTENTS, MNT_OP_SQL_INFO_AUX, MNT_OP_SQL_LEAVES_NAMES,
    MNT_OP_SQL_MAINTAIN, MNT_OP_SQL_REPAIR_LOCK, MNT_OP_SQL_SPACE, MNT_OP_SQL_STATUS_AUX,
    MNT_OP_TRACK_STEP, MNT_OP_WORKER_FAIL_SWEEP, MNT_OP_WORKER_RUN, MNT_OP_WORKER_STEP_TX, mnt_op,
    sift_cpg_mnt_is_ov_cb, sift_cpg_mnt_leaves_unit_cb, sift_cpg_mnt_pagg_rewrite_cb,
    sift_cpg_mnt_repair_gate_cb,
};
use crate::r3_f1_bm_ffi::maint::{
    maint_after_build, maint_merge_workers, sift_rs_maint_overlay_rows,
    sift_rs_maint_reindex_wanted, sift_rs_maint_unit_floor_applies,
};
use crate::r3_f1_bm_ffi::order::sift_rs_colk_write;
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{sift_colw_rows, sift_colw_set_index_rows};
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_add, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};
use crate::r3_f1_ws_ffi::wbuf::SIFT_SEG_WBUF_SEALED;
use crate::r3_f1_ws_ffi::wbuf::stream::{
    SiftCWbufStreamC, sift_cwbuf_stream_batches, sift_cwbuf_stream_kinds_exact,
    sift_cwbuf_stream_rows, sift_rs_cwbuf_stream_collect, sift_rs_cwbuf_stream_next,
};

static WORKER_WORKED: AtomicBool = AtomicBool::new(false);

const SIFT_STEP_IDLE: c_int = 0;
const SIFT_STEP_DONE: c_int = 1;
const SIFT_STEP_FAILED: c_int = 2;
const SIFT_SEG_ROOTS: u16 = 0x0004;
const SIFT_SEG_XPENDING: u16 = 64;
const SIFT_DIR_POLICY_MAX: i32 = 1024;
const SIFT_SHRINK_OPEN: i64 = 0;

#[inline]
fn cstr_datum(s: *const c_char) -> Result<usize, SiftError> {
    let bytes = if s.is_null() {
        b"" as &[u8]
    } else {
        unsafe { CStr::from_ptr(s) }.to_bytes()
    };
    let mut d: usize = 0;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(bytes.as_ptr().cast(), bytes.len() as c_int, &mut d, eb)
    })?;
    Ok(d)
}

#[inline]
fn str_datum(s: &str) -> Result<usize, SiftError> {
    let mut d: usize = 0;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast(), s.len() as c_int, &mut d, eb)
    })?;
    Ok(d)
}

#[inline]
fn form_row(fcinfo: *mut c_void, vals: &[usize], nulls: &[bool]) -> Result<usize, SiftError> {
    let mut out: usize = 0;
    host_try(|eb| unsafe {
        sift_cpg_tuple_form_datum(fcinfo, vals.as_ptr(), nulls.as_ptr(), &mut out, eb)
    })?;
    Ok(out)
}

fn open_inspect(relid: u32, bm25_use: *const c_char) -> Result<*mut c_void, SiftError> {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(relid);
    c.p[0] = bm25_use.cast_mut().cast();
    mnt_op(MNT_OP_OPEN_INSPECT, &mut c)?;
    Ok(c.p[0])
}

fn close_rel(index: *mut c_void, exclusive: bool) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.b[0] = exclusive;
    mnt_op(MNT_OP_CLOSE_REL, &mut c)
}

fn dir_read(index: *mut c_void, col_dir: bool) -> Result<CpgCall, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.b[0] = col_dir;
    mnt_op(MNT_OP_DIR_READ, &mut c)?;
    Ok(c)
}

fn dir_free(snap: *mut c_void) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = snap;
    mnt_op(MNT_OP_DIR_FREE, &mut c)
}

/// Rust driver for `sift_col_f1_*` and `sift_col_repair` SQL functions (`which = 0..=9`).
pub(crate) fn maint_sql_impl(which: c_int, fcinfo: *mut c_void) -> Result<usize, SiftError> {
    let relid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    match which {
        0 => {
            let index = open_inspect(relid, ptr::null())?;
            let mut sc = CpgCall::default();
            sc.p[0] = index;
            sc.b[0] = true;
            let res = mnt_op(MNT_OP_SQL_STATUS_AUX, &mut sc);
            let _ = close_rel(index, false);
            res?;
            let why = sc.p[0].cast::<c_char>();
            if why.is_null() {
                let mut nc = CpgCall::default();
                nc.p[0] = fcinfo;
                nc.i[0] = 1;
                mnt_op(MNT_OP_SQL_MAINTAIN, &mut nc)?;
                Ok(0)
            } else {
                cstr_datum(why)
            }
        }
        1 => {
            let index = open_inspect(relid, ptr::null())?;
            let mut sc = CpgCall::default();
            sc.p[0] = index;
            sc.b[0] = false;
            let res = (|| -> Result<usize, SiftError> {
                mnt_op(MNT_OP_SQL_STATUS_AUX, &mut sc)?;
                let (why, idx_ref) = (sc.p[0].cast::<c_char>(), sc.p[1].cast::<c_char>());
                let [last_vac, ch, th, maint_req_at, ..] = sc.i;
                let [has_ch, async_on, recovery, is_temp] = sc.b;
                let heap_oid = sc.u[0] as u32;
                let mut bl: Vec<usize> = Vec::with_capacity(4);
                if !async_on {
                    bl.push(str_datum("sift.async_maintenance is off")?);
                }
                if recovery {
                    bl.push(str_datum("standby")?);
                }
                if is_temp {
                    bl.push(str_datum("temporary table")?);
                }
                if !why.is_null() && unsafe { sift_rs_maint_reindex_wanted(why) } {
                    let ws = unsafe { CStr::from_ptr(why) }.to_string_lossy();
                    let rs = if idx_ref.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(idx_ref) }
                            .to_string_lossy()
                            .into_owned()
                    };
                    let msg = format!(
                        "REINDEX recommended ({ws}): the server does not rewrite an index by itself, REINDEX INDEX CONCURRENTLY {rs} does"
                    );
                    bl.push(str_datum(&msg)?);
                }
                let mut ac = CpgCall::default();
                ac.p[0] = bl.as_ptr().cast_mut().cast();
                ac.i[0] = bl.len() as i64;
                ac.i[1] = 2;
                mnt_op(MNT_OP_SQL_MAINTAIN, &mut ac)?;
                let vals: [usize; 7] = [
                    heap_oid as usize,
                    last_vac as usize,
                    ch as usize,
                    th as usize,
                    if why.is_null() { 0 } else { cstr_datum(why)? },
                    maint_req_at as usize,
                    ac.u[0] as usize,
                ];
                let nulls: [bool; 7] = [
                    false,
                    !has_ch || last_vac == 0,
                    !has_ch,
                    !has_ch,
                    why.is_null(),
                    maint_req_at == 0,
                    false,
                ];
                form_row(fcinfo, &vals, &nulls)
            })();
            let _ = close_rel(index, false);
            res
        }
        2 => {
            let mut mc = CpgCall::default();
            mc.u[0] = u64::from(relid);
            mc.i[0] = 0;
            mnt_op(MNT_OP_SQL_MAINTAIN, &mut mc)?;
            Ok(usize::from(mc.b[0]))
        }
        3 => {
            let dry = unsafe { sift_cpg_arg_bool(fcinfo, 1) };
            let mut rsi: *mut c_void = ptr::null_mut();
            let mut lc = CpgCall::default();
            lc.u[0] = u64::from(relid);
            lc.b[0] = true;
            mnt_op(MNT_OP_SQL_REPAIR_LOCK, &mut lc)?;
            let index = lc.p[0];
            let res = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                let dc = dir_read(index, false)?;
                let mcxt = unsafe { sift_cpg_mcxt_current() };
                host_try(|heb| unsafe {
                    sift_rs_maint_repair_scan(
                        index,
                        mcxt,
                        dc.p[1].cast::<SiftSegEntry>(),
                        dc.i[0] as c_int,
                        dry,
                        sift_cpg_mnt_repair_gate_cb,
                        rsi,
                        heb,
                    )
                })
            })();
            let mut uc = CpgCall::default();
            uc.p[0] = index;
            uc.b[0] = false;
            let _ = mnt_op(MNT_OP_SQL_REPAIR_LOCK, &mut uc);
            res?;
            Ok(0)
        }
        4 => {
            let index = open_inspect(relid, c"index_info".as_ptr())?;
            let res = (|| -> Result<usize, SiftError> {
                let dc = dir_read(index, true)?;
                let segs = dc.p[1].cast::<SiftSegEntry>();
                let nsegs = dc.i[0] as c_int;
                let nblocks = dc.i[1];
                let high_water = dc.i[2];
                let mut ic = CpgCall::default();
                ic.p[0] = index;
                ic.i[0] = i64::from(nsegs);
                ic.b[0] = false;
                mnt_op(MNT_OP_SQL_INFO_AUX, &mut ic)?;
                let [plain, plain_segs_p, nplain_p, simd_p, ..] = ic.p;
                let [fs_blocks, fs_reusable, fs_records, ncols, ..] = ic.i;
                let [rec, busy, ..] = ic.b;
                let (plain_segs, nplain_ptr, simd_name) = (
                    plain_segs_p.cast::<SiftSegEntry>(),
                    nplain_p.cast::<c_int>(),
                    simd_p.cast::<c_char>(),
                );
                let (mut rows, mut bytes, mut units, mut pb, mut pu) =
                    (0i64, 0i64, 0i64, 0i64, 0i64);
                let mut nwbuf: c_int = 0;
                let mcxt = unsafe { sift_cpg_mcxt_current() };
                host_try(|heb| unsafe {
                    sift_rs_maint_index_info_scan(
                        index, mcxt, segs, nsegs, plain_segs, nplain_ptr, &mut rows, &mut bytes,
                        &mut units, &mut pb, &mut pu, &mut nwbuf, heb,
                    )
                })?;
                let mut fc = CpgCall::default();
                fc.p[0] = plain;
                fc.b[0] = true;
                mnt_op(MNT_OP_SQL_INFO_AUX, &mut fc)?;
                units += fc.i[0];
                let vals: [usize; 16] = [
                    nblocks as usize,
                    high_water as usize,
                    fs_blocks as usize,
                    fs_reusable as usize,
                    fs_records as usize,
                    nsegs as usize,
                    SIFT_DIR_POLICY_MAX as usize,
                    rows as usize,
                    bytes as usize,
                    units as usize,
                    nwbuf as usize,
                    ncols as usize,
                    usize::from(!rec && busy),
                    cstr_datum(simd_name)?,
                    pb as usize,
                    pu as usize,
                ];
                let mut nulls = [false; 16];
                nulls[12] = rec;
                form_row(fcinfo, &vals, &nulls)
            })();
            let _ = close_rel(index, false);
            res
        }
        5 => {
            let index = open_inspect(relid, ptr::null())?;
            let res = (|| -> Result<(), SiftError> {
                let mut rsi: *mut c_void = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                let mut ec = CpgCall::default();
                ec.p[0] = index;
                mnt_op(MNT_OP_SQL_EXTENTS, &mut ec)?;
                host_try(|heb| unsafe {
                    sift_rs_maint_extents_emit(
                        rsi,
                        ec.p[1].cast::<R3ExtRowC>(),
                        ec.i[0] as c_int,
                        heb,
                    )
                })
            })();
            let _ = close_rel(index, false);
            res?;
            Ok(0)
        }
        6 => {
            let index = open_inspect(relid, ptr::null())?;
            let res = (|| -> Result<usize, SiftError> {
                let dc = dir_read(index, false)?;
                let mut sc = CpgCall::default();
                sc.p[0] = index;
                mnt_op(MNT_OP_SQL_SPACE, &mut sc)?;
                let tail_what = sc.p[1].cast::<c_char>();
                let tail_gen = sc.u[0];
                let tail_end = sc.u[1];
                let to_blk = sc.u[2];
                let vals: [usize; 12] = [
                    dc.i[1] as usize,
                    dc.i[2] as usize,
                    sc.i[0] as usize,
                    sc.i[1] as usize,
                    sc.i[2] as usize,
                    sc.i[3] as usize,
                    sc.i[4] as usize,
                    if tail_what.is_null() {
                        str_datum("none")?
                    } else {
                        cstr_datum(tail_what)?
                    },
                    tail_gen as usize,
                    tail_end as usize,
                    to_blk as usize,
                    sc.i[5] as usize,
                ];
                let mut nulls = [false; 12];
                nulls[8] = tail_gen == 0;
                form_row(fcinfo, &vals, &nulls)
            })();
            let _ = close_rel(index, false);
            res
        }
        7 => {
            let index = open_inspect(relid, ptr::null())?;
            let res = (|| -> Result<usize, SiftError> {
                let dc = dir_read(index, false)?;
                let blocked_name = dc.p[2].cast::<c_char>();
                let blocked_code = dc.i[3];
                let last_shrink = dc.i[4];
                let vals: [usize; 2] = [cstr_datum(blocked_name)?, last_shrink as usize];
                let nulls: [bool; 2] = [blocked_code == SIFT_SHRINK_OPEN, last_shrink == 0];
                form_row(fcinfo, &vals, &nulls)
            })();
            let _ = close_rel(index, false);
            res
        }
        8 => {
            let index = open_inspect(relid, c"segments".as_ptr())?;
            let res = (|| -> Result<(), SiftError> {
                let mut rsi: *mut c_void = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                let dc = dir_read(index, false)?;
                let mcxt = unsafe { sift_cpg_mcxt_current() };
                host_try(|heb| unsafe {
                    sift_rs_maint_segments_sql(
                        rsi,
                        index,
                        mcxt,
                        dc.p[1].cast::<SiftSegEntry>(),
                        dc.i[0] as c_int,
                        dc.i[5],
                        heb,
                    )
                })
            })();
            let _ = close_rel(index, false);
            res?;
            Ok(0)
        }
        9 => {
            let index = open_inspect(relid, ptr::null())?;
            let res = (|| -> Result<(), SiftError> {
                let mut rsi: *mut c_void = ptr::null_mut();
                host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                let dc = dir_read(index, false)?;
                let sc = dc.p[3].cast::<SiftColSchema>();
                let nsegs = dc.i[0] as c_int;
                let ncols = (dc.u[0] as usize).max(1);
                let mut ch = vec![0i64; ncols * 5];
                let mut by = vec![0i64; ncols];
                let mut dn = vec![0i64; ncols];
                let mut db = vec![0i64; ncols];
                let mut paths: Vec<*const c_char> = vec![ptr::null(); ncols];
                let mut types: Vec<*const c_char> = vec![ptr::null(); ncols];
                let mcxt = unsafe { sift_cpg_mcxt_current() };
                host_try(|heb| unsafe {
                    sift_rs_maint_leaves_scan(
                        index,
                        mcxt,
                        sc,
                        dc.p[1].cast::<SiftSegEntry>(),
                        nsegs,
                        sift_cpg_mnt_leaves_unit_cb,
                        ch.as_mut_ptr(),
                        by.as_mut_ptr(),
                        dn.as_mut_ptr(),
                        db.as_mut_ptr(),
                        heb,
                    )
                })?;
                let mut nc = CpgCall::default();
                nc.p[0] = index;
                nc.p[1] = sc.cast();
                nc.p[2] = paths.as_mut_ptr().cast();
                nc.p[3] = types.as_mut_ptr().cast();
                mnt_op(MNT_OP_SQL_LEAVES_NAMES, &mut nc)?;
                host_try(|heb| unsafe {
                    sift_rs_maint_leaves_emit(
                        rsi,
                        sc,
                        paths.as_ptr(),
                        types.as_ptr(),
                        ch.as_ptr(),
                        by.as_ptr(),
                        db.as_ptr(),
                        heb,
                    )
                })
            })();
            let _ = close_rel(index, false);
            res?;
            Ok(0)
        }
        _ => Ok(0),
    }
}

pub(crate) fn col_stats_impl(index: *mut c_void, st: *mut c_void) -> Result<(), SiftError> {
    let dc = dir_read(index, false)?;
    let mcxt = unsafe { sift_cpg_mcxt_current() };
    host_try(|heb| unsafe {
        sift_rs_maint_stats_scan(
            index,
            mcxt,
            dc.p[1].cast::<SiftSegEntry>(),
            dc.i[0] as c_int,
            st.cast::<SiftIndexStatsC>(),
            heb,
        )
    })
}

pub(crate) fn roots_verify_impl(index: *mut c_void, heap: *mut c_void) -> Result<(), SiftError> {
    let dc = dir_read(index, false)?;
    if dc.b[0] {
        let _ = dir_free(dc.p[0]);
        return Ok(());
    }
    let segs = dc.p[1].cast::<SiftSegEntry>();
    let nsegs = dc.i[0] as usize;
    let mut gens: Vec<u64> = Vec::new();
    let mut nd = 0u64;
    for i in 0..nsegs {
        let e = unsafe { &*segs.add(i) };
        if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_ROOTS) == 0 {
            gens.push(e.seg_gen);
            nd += e.ndocs;
        }
    }
    let _ = dir_free(dc.p[0]);
    if gens.is_empty() {
        return Ok(());
    }
    let mut rc = CpgCall::default();
    rc.p[0] = index;
    rc.p[1] = heap;
    rc.p[2] = gens.as_mut_ptr().cast();
    rc.i[0] = gens.len() as i64;
    rc.u[0] = nd;
    mnt_op(MNT_OP_ROOTS_CHECK_COMMIT, &mut rc)
}

#[repr(C)]
pub(crate) struct PromotePrepC {
    pub cx: *mut HostMemCtx,
    pub old_cx: *mut HostMemCtx,
    pub wt: *mut c_void,
    pub st: *mut SiftCWbufStreamC,
    pub schema: *const SiftColSchema,
    pub policy: *const c_void,
    pub pagg: *mut SiftCPaggSpecC,
    pub fill: *mut c_void,
    pub s_flags: u16,
    pub is_index: bool,
    pub key_cut: bool,
    pub cut: *const c_int,
    pub ncut: c_int,
    pub unit_floor: u32,
    pub aim: u32,
    pub budget: usize,
    pub ba: *mut SiftColBatchC,
    pub neu0: *mut SiftSegEntry,
    pub nb: c_int,
    pub fmt: c_int,
    pub ctx_state: *mut c_void,
}

pub(crate) fn promote_next_impl(index: *mut c_void) -> Result<c_int, SiftError> {
    let dc = dir_read(index, true)?;
    let snap = dc.p[0];
    let segs = dc.p[1].cast::<SiftSegEntry>();
    let nsegs = dc.i[0] as usize;
    let mut sealed_idx: Option<usize> = None;
    let mut imm: Vec<SiftSegEntry> = Vec::new();
    let mut xpend: Vec<usize> = Vec::new();
    for i in 0..nsegs {
        let e = unsafe { *segs.add(i) };
        if e.kind == SIFT_SEG_IMMUTABLE {
            imm.push(e);
            if (e.flags & SIFT_SEG_XPENDING) != 0 {
                xpend.push(i);
            }
        } else if e.kind == SIFT_SEG_WBUF_SEALED && sealed_idx.is_none() {
            sealed_idx = Some(i);
        }
    }
    let mut prep = core::mem::MaybeUninit::<PromotePrepC>::zeroed();
    let mut bc = CpgCall::default();
    bc.p[0] = index;
    bc.p[1] = snap;
    bc.p[2] = xpend.as_ptr().cast_mut().cast();
    bc.p[3] = prep.as_mut_ptr().cast();
    bc.i[0] = xpend.len() as i64;
    bc.i[1] = sealed_idx.map_or(-1, |x| x as i64);
    let prep_res = mnt_op(MNT_OP_PROMOTE_PREP, &mut bc);
    if prep_res.is_err() || sealed_idx.is_none() {
        let _ = dir_free(snap);
        prep_res?;
        return Ok(SIFT_STEP_IDLE);
    }
    let p = unsafe { prep.assume_init() };
    let mut rows = 0u64;
    let mut fmt = p.fmt;
    let mut idx_rows = 0u64;
    let write_res = (|| -> Result<(), SiftError> {
        if p.nb > 0 {
            let (r_out, f_out, ir_out) = promote_write_impl(index, &p, &imm)?;
            rows = r_out;
            fmt = f_out;
            idx_rows = ir_out;
            let mut pc = CpgCall::default();
            pc.p[0] = p.ctx_state;
            pc.i[0] = i64::from(fmt);
            pc.u[0] = idx_rows;
            mnt_op(MNT_OP_PROMOTE_POST_WRITE, &mut pc)?;
        }
        Ok(())
    })();
    let mut cc = CpgCall::default();
    cc.p[0] = p.ctx_state;
    cc.u[0] = rows;
    cc.b[0] = write_res.is_ok();
    let commit_res = mnt_op(MNT_OP_PROMOTE_COMMIT, &mut cc);
    unsafe { sift_cpg_mcxt_switch(p.old_cx) };
    let _ = dir_free(snap);
    let _ = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(p.cx, eb) });
    write_res?;
    commit_res?;
    Ok(SIFT_STEP_DONE)
}

fn promote_write_impl(
    index: *mut c_void,
    p: &PromotePrepC,
    imm: &[SiftSegEntry],
) -> Result<(u64, c_int, u64), SiftError> {
    const SIFT_COL_FORMAT_TAGS: c_int = 4;
    let mut fmt = sift_col_format_minor.load(Ordering::Relaxed);
    let nbr = unsafe { sift_cwbuf_stream_rows(p.st) };
    let nb = unsafe { sift_cwbuf_stream_batches(p.st) };
    if !unsafe { sift_cwbuf_stream_kinds_exact(p.st) } {
        fmt = fmt.min(SIFT_COL_FORMAT_TAGS);
    }
    let w = begin_colw_with_fill(index, p.wt, p.schema, p.policy, fmt, p.cx, p.budget, p.fill)?;
    let mut idx_rows = nbr;
    let mut largest = 0u64;
    for e in imm {
        idx_rows += e.ndocs;
        largest = largest.max(e.ndocs);
    }
    unsafe { sift_colw_set_index_rows(w, idx_rows) };
    if p.is_index {
        host_try(|eb| unsafe {
            sift_cpg_mnt_pagg_rewrite_cb(index, imm.as_ptr(), imm.len() as c_int, p.pagg, eb)
        })?;
    }
    unsafe { (*p.pagg).lean = p.is_index && sift_cpg_mnt_is_ov_cb(nbr, largest) };
    let ovr =
        unsafe { sift_rs_maint_overlay_rows(imm.as_ptr(), imm.len() as c_int, ptr::null(), 0) };
    unsafe { sift_rs_maint_set_unordered(p.pagg, p.schema, nbr + ovr, idx_rows) };
    host_try(|eb| unsafe { sift_rs_colw_set_preagg(w, p.pagg, eb) })?;
    let use_floor = !p.key_cut
        && unsafe { sift_rs_maint_unit_floor_applies(p.unit_floor, nbr, nb.max(0) as u64) };
    if p.key_cut || use_floor {
        let (c_ptr, c_n, u_rows) = if p.key_cut {
            (p.cut, p.ncut, sift_colk_unit_rows(p.aim))
        } else {
            (ptr::null(), 0, p.unit_floor)
        };
        host_try(|eb| unsafe { sift_rs_colw_set_keyed(w, p.aim, c_ptr, c_n, eb) })?;
        let mut bs = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_cwbuf_stream_collect(p.st, p.cx, &mut bs, eb) })?;
        let mut wr = 0i32;
        host_try(|eb| unsafe {
            sift_rs_colk_write(
                w.cast(),
                bs,
                nb,
                p.schema,
                c_ptr,
                c_n,
                u_rows,
                p.cx,
                0,
                &mut wr,
                eb,
            )
        })?;
    } else {
        loop {
            let mut got = false;
            host_try(|eb| unsafe { sift_rs_cwbuf_stream_next(p.st, p.ba, &mut got, eb) })?;
            if !got {
                break;
            }
            host_try(|eb| unsafe { sift_rs_colw_add(w, p.ba, eb) })?;
        }
    }
    let rows = unsafe { sift_colw_rows(w) };
    host_try(|eb| unsafe { sift_rs_colw_finish(w, p.neu0, eb) })?;
    unsafe { (*p.neu0).flags |= p.s_flags & SIFT_SEG_ROOTS };
    Ok((rows, fmt, idx_rows))
}

pub(crate) fn build_merge_impl(
    index: *mut c_void,
    gap: u32,
    gapn: u32,
    workers: c_int,
) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.u[0] = u64::from(gap);
    c.u[1] = u64::from(gapn);
    c.i[0] = i64::from(workers);
    let res = mnt_op(MNT_OP_BUILD_MERGE_RUN, &mut c);
    maint_merge_workers.store(0, Ordering::Relaxed);
    maint_after_build.store(false, Ordering::Relaxed);
    res
}

pub(crate) fn track_step_impl(index: *mut c_void) -> Result<c_int, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    mnt_op(MNT_OP_TRACK_STEP, &mut c)?;
    Ok(c.i[0] as c_int)
}

pub(crate) fn worker_main_impl(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.u[0] = main_arg as u64;
    c.i[0] = i64::from(kind);
    mnt_op(MNT_OP_WORKER_RUN, &mut c)
}

pub(crate) fn worker_step_impl(indexoid: u32, last: bool) -> Result<c_int, SiftError> {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(indexoid);
    c.b[0] = last;
    c.b[1] = WORKER_WORKED.load(Ordering::Relaxed);
    mnt_op(MNT_OP_WORKER_STEP_TX, &mut c)?;
    let r = c.i[0] as c_int;
    if r == SIFT_STEP_DONE {
        WORKER_WORKED.store(true, Ordering::Relaxed);
    } else if r == SIFT_STEP_FAILED {
        for cut in 0..2 {
            let mut sc = CpgCall::default();
            sc.u[0] = u64::from(indexoid);
            sc.i[0] = cut;
            mnt_op(MNT_OP_WORKER_FAIL_SWEEP, &mut sc)?;
            if cut == 0 && sc.i[1] <= 0 {
                break;
            }
        }
    }
    let _ = (CString::default, sift_cpg_pfree);
    Ok(r)
}
