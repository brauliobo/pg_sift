//! Pure-Rust build, stream, and P1/stage-slice PG leaf wrappers replacing
//! `src/host_pg/f2_build_pg.c`, `f2_build_pg_stream.c`, and P1/stage_slice leaves.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::fsm_rt_release::{sift_fsm_cache_discard_rel, sift_fsm_reclaim};
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_mark_clean_init;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{new_gen_inner, sift_manifest_anchor_forget};
use crate::f2_fsm_manifest_ffi::mf_rt_edit::split_empty_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::commit_many_inner;
use crate::f2c_preagg_derived_ffi::lookup_host_rs::sift_derived_list_prepare;
use crate::f2c_preagg_derived_ffi::preagg_api::engine_v2::sift_preagg_v2_add_granule;
use crate::f2c_preagg_derived_ffi::preagg_api::stream_img::sift_preagg_v2_begin;
use crate::f2c_preagg_derived_ffi::preagg_plan::SiftPreaggPlan;
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::abi::{CColIn, CExtent, CPartDesc};
use crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_f2_stage_check_unique;
use crate::f2d_storage_ffi::f2_root_maint_ffi::pack::sift_compact_pack_tails;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel;
use crate::f2d_storage_ffi::stor_pg::{SiftF2StorReq, st_op, stor_mcxt_create, stor_rel_info};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_tail_shrink;
use crate::r3_f2_gp_ffi::bl_pg::{SiftF2BlReq, bl_fast, bl_op, bl_op_res};
use crate::r3_f2_gp_ffi::build_ffi::build::build_exports::sift_r3_f2_build_begin;
use crate::r3_f2_gp_ffi::build_ffi::build::{
    CBuildSample, CColSample, CEpochSink, CIndexBuildResult,
};
use crate::r3_f2_gp_ffi::build_ffi::par::sift_r3_f2_build_workers;
use crate::r3_f2_gp_ffi::build_ffi::{CBuildPtr, CManifestEdit};
use crate::r3_f2_gp_ffi::du_pg::{res_to_status, unit_to_status};
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_gbuf_forget;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::write::sift_r3_part_write_rows;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_r3_stage_discard;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::CF2Rel;
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CCell, CPartSpec, CRowBuf, CRows};
use crate::r3_f2_gp_ffi::uniq_ffi::parts::sift_uniq_parts_forget;
use crate::r3_f2_gp_ffi::uniq_ffi::shm::sift_uniq_shm_release;
use crate::r3_f2_gp_ffi::uniq_ffi::slab::sift_uniq_slab_forget;

const SIFT_BUILD_TARGET_PART_BYTES: f64 = 134217728.0;
const SIFT_BUILD_PART_FLOOR_BYTES: f64 = 1048576.0;
const SIFT_BUILD_MAX_PARTS: u64 = 65536;
const SIFT_BUILD_SAMPLE_ROWS: u64 = 8192;
const SIFT_BUILD_SAMPLE_RANGES: u32 = 32;
const SIFT_F2_PHASE_SAMPLE: c_int = 10;
const SIFT_COMPAT_TRACK_DELETES: u32 = 4;
const SIFT_META_FLAG_UNKEYED: u32 = 2;
const SIFT_META_FLAG_AUTO_PENDING: u32 = 4;
const SIFT_BASE_COMPRESSED: u32 = 4;
const SIFT_BASE_REBUILT: u32 = 8;

pub use super::pg_stream::*;
/* ---- `build_ffi/build/mod.rs` hooks ---- */

pub unsafe fn sift_r3_bld_f2_rel_try(
    index: *mut c_void,
    out: *mut *const CF2Rel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 0;
    r.p[0] = index;
    // `sift_f2_rel` is Rust (`f2_root_rel_ffi::rel::sift_f2_rel`).
    let _ = (err, &mut r);
    unsafe { *out = sift_f2_rel(index).cast() };
    SiftStatus::Ok
}

pub unsafe fn sift_r3_bld_manifest_commit_try(
    index: *mut c_void,
    edit: *const CManifestEdit,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = commit_many_inner(index, edit.cast(), 1).map(|_| ());
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_bld_manifest_new_gen_try(
    index: *mut c_void,
    n: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(new_gen_inner(index, n as u32), err) };
    if let Some(g) = v {
        unsafe { *out = g };
    }
    st
}

pub unsafe fn sift_r3_bld_manifest_split_empty_try(
    index: *mut c_void,
    bounds: *const [u8; SIFT_BOUND_BYTES],
    nbounds: c_int,
    out_id: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(split_empty_inner(index, bounds, nbounds), err) };
    if let Some(id) = v {
        unsafe { *out_id = id };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_part_write_rows_try(
    index: *mut c_void,
    pid: u32,
    pgen: u64,
    level: u16,
    tier: c_int,
    rows: *const CRows,
    out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_r3_part_write_rows(
            index,
            pid,
            pgen,
            level,
            tier,
            rows.cast(),
            ptr::null_mut(),
            out,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_epoch_split_try(
    cut: *const u8,
    spec: *const CPartSpec,
    rb: *mut CRowBuf,
    es: *mut CEpochSink,
    runcx: *mut c_void,
    single_ep: *mut i64,
    split_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r =
        crate::r3_f2_gp_ffi::bl_pg::bl_req(2, 3, cut.cast_mut().cast(), spec.cast_mut().cast());
    r.p[2] = rb.cast();
    r.p[3] = es.cast();
    r.p[4] = runcx;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*single_ep, *split_out) = (r.i64s[0], r.i32s[2] != 0);
        }
    }
    st
}

pub unsafe fn sift_r3_bld_f2_progress_phase(phase: c_int) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 0;
    r.i32s[2] = phase;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_f2_progress_row(tick: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 1;
    r.p[0] = tick;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_f2_progress_rows_flush(tick: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 2;
    r.p[0] = tick;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_f2_progress_heap(heap: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 3;
    r.p[0] = heap;
    unsafe { bl_fast(1, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_read_ended_try(
    heap: *mut c_void,
    tid: *const c_void,
    xmin: *mut u32,
    cmin: *mut u32,
    del: *mut CPendDelRec,
    held_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.p[0] = heap;
    r.p[1] = tid.cast_mut();
    r.p[2] = del.cast();
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *xmin = r.u32s[0];
            *cmin = r.u32s[1];
            *held_out = r.i32s[2] != 0;
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_f2_row_try(
    index: *mut c_void,
    f: *const CF2Rel,
    rowcxt: *mut c_void,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    cells: *mut CCell,
    elem: *mut *mut CCell,
    key: *mut u8,
    tid64_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(1, 0, index, f.cast_mut().cast());
    r.p[2] = rowcxt;
    r.p[3] = tid.cast_mut();
    r.p[4] = values.cast_mut();
    r.p[5] = isnull.cast_mut().cast();
    r.p[6] = cells.cast();
    r.p[7] = elem.cast();
    r.p[8] = key.cast();
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *tid64_out = r.u64s[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_f2_key_of_try(
    index: *mut c_void,
    f: *const CF2Rel,
    cells: *mut CCell,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    key: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(1, 1, index, f.cast_mut().cast());
    r.p[2] = cells.cast();
    r.p[3] = tid.cast_mut();
    r.p[4] = values.cast_mut();
    r.p[5] = isnull.cast_mut().cast();
    r.p[6] = key.cast();
    unsafe { bl_op(1, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_table_index_scan_try(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    progress: bool,
    bs: *mut c_void,
    scan: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(2, 0, heap, index);
    r.i32s[2] = i32::from(progress);
    r.p[2] = info;
    r.p[3] = bs;
    r.p[4] = scan;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.f64s[0] };
    }
    st
}

pub unsafe fn sift_r3_bld_sample_plan_try(
    heap: *mut c_void,
    pages_out: *mut u32,
    tuples_out: *mut f64,
    toast_pages_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(2, 1, heap, ptr::null_mut());
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*pages_out, *tuples_out, *toast_pages_out) = (r.u32s[0], r.f64s[0], r.u32s[1]);
        }
    }
    st
}

pub unsafe fn sift_r3_bld_sample_visit_try(
    heap: *mut c_void,
    info: *mut c_void,
    plan: *const CColSample,
    sample: *mut CBuildSample,
    sample_cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 2;
    r.p[0] = heap;
    r.p[1] = info;
    r.p[2] = plan.cast_mut().cast();
    r.p[3] = sample.cast();
    r.p[4] = sample_cx;
    unsafe { bl_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_bld_derived_view_end(view: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 4;
    r.p[0] = view;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_forget_file_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut loc = crate::f2d_storage_ffi::abi::CRelFileLocator::default();
        unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
        host_try(|eb| unsafe { sift_r3_stage_discard(rel, eb) })?;
        unsafe {
            sift_f2_gbuf_forget(rel);
            sift_fsm_cache_discard_rel(rel);
            sift_manifest_anchor_forget();
            sift_uniq_parts_forget((&raw const loc).cast());
            sift_uniq_slab_forget((&raw const loc).cast());
            sift_uniq_shm_release((&raw const loc).cast());
        }
        let mut r = SiftF2BlReq::default();
        r.i32s[0] = 2;
        r.i32s[1] = 4;
        r.p[0] = rel;
        unsafe { bl_op_res(1, &mut r)? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_bld_stats_monotonic() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 2;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_stats_set(
    stats: *const c_void,
    ranges: i32,
    parts_written: i32,
    workers: i32,
) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 3;
    r.p[0] = stats.cast_mut();
    r.i32s[2] = ranges;
    r.i32s[3] = parts_written;
    r.i32s[4] = workers;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_stats_on_error() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 4;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_set_col_building(oid: u32) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 0;
    r.u32s[0] = oid;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_bld_info_flags(
    info: *const c_void,
    unique_out: *mut bool,
    concurrent_out: *mut bool,
    workers_out: *mut c_int,
) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 1;
    r.p[0] = info.cast_mut();
    unsafe { bl_fast(1, &mut r) };
    unsafe {
        *unique_out = r.i32s[2] != 0;
        *concurrent_out = r.i32s[3] != 0;
        *workers_out = r.i32s[4];
    }
}

pub unsafe fn sift_r3_bld_ambuild_prelude_try(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    outer_out: *mut u32,
    start_out: *mut i64,
    choices_out: *mut [u8; 3],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        // Save outer `sift_col_building` and timestamp.
        let mut ts = SiftF2BlReq::default();
        ts.i32s[0] = 1;
        ts.i32s[1] = 21;
        unsafe { bl_fast(1, &mut ts) };
        let mut og = SiftF2BlReq::default();
        og.i32s[0] = 1;
        og.i32s[1] = 17;
        og.p[0] = index;
        unsafe { bl_fast(1, &mut og) };
        unsafe {
            *outer_out = og.u32s[0];
            *start_out = ts.i64s[0];
            let mut lg = SiftF2BlReq::default();
            lg.i32s[0] = 1;
            lg.i32s[1] = 18;
            lg.u32s[0] = og.u32s[0];
            lg.u32s[1] = og.u32s[1];
            bl_fast(1, &mut lg);
        }
        let mut nw: c_int = 0;
        host_try(|eb| unsafe { sift_r3_f2_build_workers(heap, info, &mut nw, eb) })?;
        host_try(|eb| unsafe { sift_r3_bld_forget_file_try(index, eb) })?;
        let mut r = SiftF2BlReq::default();
        r.i32s[0] = 3;
        r.i32s[1] = 0;
        r.i32s[2] = nw;
        r.p[0] = heap;
        r.p[1] = index;
        r.p[2] = info;
        r.p[3] = choices_out.cast();
        unsafe { bl_op_res(1, &mut r)? };
        let relid = unsafe { stor_rel_info(index, ptr::null_mut()).u32s[1] };
        unsafe { sift_r3_bld_set_col_building(relid) };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_ambuild_setup_try(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    choices: *const [u8; 3],
    cx: *mut c_void,
    budget: usize,
    plan: *mut CColSample,
    bs_out: *mut *mut c_void,
    sample_cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let sample_cx = unsafe { stor_mcxt_create(cx, c"sift f2 auto sample".as_ptr(), 0)? };
        unsafe { *sample_cx_out = sample_cx };
        let old = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_mcxt_switch(sample_cx) };
        let mut pending: u32 = 0;
        let sample_res = (|| -> Result<(), SiftError> {
            let mut mr = SiftF2BlReq::default();
            mr.i32s[0] = 3;
            mr.i32s[1] = 2;
            mr.p[0] = index;
            unsafe { bl_op_res(1, &mut mr)? };
            let auto_pend = mr.i32s[2] != 0;
            let ch_paths = unsafe { (*choices)[1] != 0 };
            let do_sample = auto_pend || ch_paths;
            if do_sample {
                unsafe { sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_SAMPLE) };
                let mut pages: u32 = 0;
                let mut tuples: f64 = 0.0;
                let mut toast_pages: u32 = 0;
                host_try(|eb| unsafe {
                    sift_r3_bld_sample_plan_try(heap, &mut pages, &mut tuples, &mut toast_pages, eb)
                })?;
                let pl = unsafe { &mut *plan };
                pl.pages = pages;
                pl.tuples = tuples;
                let bg = budget as f64;
                let pt =
                    SIFT_BUILD_TARGET_PART_BYTES.min(SIFT_BUILD_PART_FLOOR_BYTES.max(bg / 2.0));
                let mc = 64u64.max((budget as u64) / (4 * (SIFT_BOUND_BYTES as u64)));
                let maxc = SIFT_BUILD_MAX_PARTS * 2;
                let mut want = SIFT_BUILD_SAMPLE_ROWS;
                let ep =
                    (((f64::from(pages) + f64::from(toast_pages)) * (BLCKSZ as f64)) / pt).ceil();
                if ep > (SIFT_BUILD_SAMPLE_ROWS / 2) as f64 {
                    let cand = if ep >= SIFT_BUILD_MAX_PARTS as f64 {
                        maxc
                    } else {
                        (ep as u64).saturating_mul(2)
                    };
                    want = want.max(cand);
                }
                pl.capacity = want.min(maxc).min(mc) as c_int;
                let mut uniq = false;
                let mut conc = false;
                let mut nw: c_int = 0;
                unsafe { sift_r3_bld_info_flags(info, &mut uniq, &mut conc, &mut nw) };
                pl.page_budget = if conc {
                    1u32.max(((u64::from(pages) * 7) / 100) as u32)
                } else {
                    pages
                };
                pl.nranges = pl.page_budget.min(SIFT_BUILD_SAMPLE_RANGES) as c_int;
            }
            let mut sr = SiftF2BlReq::default();
            sr.i32s[0] = 3;
            sr.i32s[1] = 1;
            sr.i32s[2] = i32::from(do_sample);
            sr.u64s[0] = (budget / 4) as u64;
            sr.p[0] = heap;
            sr.p[1] = index;
            sr.p[3] = plan.cast();
            unsafe { bl_op_res(1, &mut sr)? };
            pending = sr.u32s[0];
            Ok(())
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        sample_res?;
        let mut uniq = false;
        let mut conc = false;
        let mut nw: c_int = 0;
        unsafe { sift_r3_bld_info_flags(info, &mut uniq, &mut conc, &mut nw) };
        let mut bs: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe { sift_r3_f2_build_begin(heap, index, nw + 1, &mut bs, eb) })?;
        let derived = unsafe { sift_derived_list_prepare(index) };
        let bp = CBuildPtr(bs.cast());
        unsafe { *bp.field(24) = derived };
        let mut mr = SiftF2BlReq::default();
        mr.i32s[0] = 3;
        mr.i32s[1] = 2;
        mr.p[0] = index;
        unsafe { bl_op_res(1, &mut mr)? };
        let compat = if mr.i32s[3] != 0 {
            SIFT_COMPAT_TRACK_DELETES
        } else {
            0
        };
        let nkey = unsafe {
            (*bp.f()
                .cast::<crate::f2d_storage_ffi::abi_structs::CSiftF2Rel>())
            .nkey
        };
        let flags = (if nkey == 0 { SIFT_META_FLAG_UNKEYED } else { 0 }) | pending;
        let mut ir = SiftF2BlReq::default();
        ir.i32s[0] = 3;
        ir.i32s[1] = 6;
        ir.i32s[2] = 0;
        ir.p[0] = index;
        ir.u32s[0] = compat;
        ir.u32s[1] = mr.u32s[0];
        ir.u32s[2] = flags;
        unsafe { bl_op_res(1, &mut ir)? };
        unsafe { *bs_out = bs };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_bld_ambuild_after_ranges_try(
    index: *mut c_void,
    sample_cx: *mut c_void,
    heap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 3;
    r.p[0] = index;
    r.p[1] = sample_cx;
    r.p[2] = heap;
    unsafe { bl_op(1, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_bld_ambuild_epilogue_try(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    res_in: *mut CIndexBuildResult,
    start: i64,
    choices: *const [u8; 3],
    tiny: bool,
    fused: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut r = SiftF2BlReq::default();
        r.i32s[0] = 3;
        r.i32s[1] = 4;
        r.u32s[0] = fused;
        r.p[0] = heap;
        r.p[1] = index;
        r.p[2] = info;
        unsafe { bl_op_res(1, &mut r)? };
        let scoped = r.i32s[3] != 0;
        let standby_blocks = r.i32s[4] != 0;
        unsafe { sift_fsm_mark_clean_init(index) };
        if tiny || scoped {
            let _ = unsafe { sift_compact_pack_tails(index) };
        }
        if standby_blocks {
            let _ = unsafe { sift_fsm_reclaim(index) };
        }
        let _ = unsafe { sift_fsm_tail_shrink(index, false) };
        let mut r2 = SiftF2BlReq::default();
        r2.i32s[0] = 3;
        r2.i32s[1] = 5;
        r2.i64s[0] = start;
        r2.p[0] = heap;
        r2.p[1] = index;
        r2.p[2] = info;
        r2.p[3] = res_in.cast();
        r2.p[4] = choices.cast_mut().cast();
        unsafe { bl_op_res(1, &mut r2)? };
        let mut uniq = false;
        let mut conc = false;
        let mut nw: c_int = 0;
        unsafe { sift_r3_bld_info_flags(info, &mut uniq, &mut conc, &mut nw) };
        if !conc {
            let mut dr = SiftF2BlReq::default();
            dr.i32s[0] = 2;
            dr.i32s[1] = 4;
            dr.i32s[2] = 2;
            dr.p[0] = index;
            unsafe { bl_op_res(4, &mut dr)? };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_bld_ambuildempty_try(index: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let f = unsafe { sift_f2_rel(index) };
        let mut mr = SiftF2BlReq::default();
        mr.i32s[0] = 3;
        mr.i32s[1] = 2;
        mr.p[0] = index;
        unsafe { bl_op_res(1, &mut mr)? };
        let pending = if mr.i32s[4] != 0 || mr.i32s[2] != 0 {
            SIFT_META_FLAG_AUTO_PENDING
        } else {
            0
        };
        let compat = if mr.i32s[3] != 0 {
            SIFT_COMPAT_TRACK_DELETES
        } else {
            0
        };
        let flags = (if unsafe { (*f).nkey } == 0 {
            SIFT_META_FLAG_UNKEYED
        } else {
            0
        }) | pending;
        let mut ir = SiftF2BlReq::default();
        ir.i32s[0] = 3;
        ir.i32s[1] = 6;
        ir.i32s[2] = 1;
        ir.p[0] = index;
        ir.u32s[0] = compat;
        ir.u32s[1] = mr.u32s[0];
        ir.u32s[2] = flags;
        unsafe { bl_op_res(1, &mut ir)? };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_bld_stage_check_unique_try(
    st: *mut c_void,
    bs: *mut c_void,
    next: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_rs_f2_stage_check_unique(
            st, bs, next, ok_out, err,
        )
    }
}

pub unsafe fn sift_r3_bld_gate_scan_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 0;
    unsafe { bl_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_bld_gate_write_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 1;
    unsafe { bl_op(1, &mut r, err) }
}
