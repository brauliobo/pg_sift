use crate::f2::consts::{SIFT_BUILD_PART_FLOOR_BYTES, SIFT_BUILD_TARGET_PART_BYTES};
use crate::f2::manifest::fsm::entry::sift_fsm_tail_shrink;
use crate::f2::manifest::fsm::rt_release::{sift_fsm_cache_discard_rel, sift_fsm_reclaim};
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_mark_clean_init;
use crate::f2::manifest::mf::rt_edit::split_empty_inner;
use crate::f2::manifest::mf::rt_parts::{new_gen_inner, sift_manifest_anchor_forget};
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::abi::consts::{
    SIFT_BUILD_MAX_PARTS, SIFT_BUILD_SAMPLE_RANGES, SIFT_BUILD_SAMPLE_ROWS,
    SIFT_COMPAT_TRACK_DELETES, SIFT_F2_PHASE_SAMPLE, SIFT_META_FLAG_AUTO_PENDING,
    SIFT_META_FLAG_UNKEYED,
};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::bl::{SiftF2BlReq, bl_fast, bl_op, bl_op_res};
use crate::f2::storage::build::core::build::exports::sift_r3_f2_build_begin;
use crate::f2::storage::build::core::build::{
    CBuildSample, CColSample, CEpochSink, CIndexBuildResult,
};
use crate::f2::storage::build::core::par::sift_r3_f2_build_workers;
use crate::f2::storage::build::core::{CBuildPtr, CManifestEdit};
use crate::f2::storage::build::du::{res_to_status, unit_to_status};
use crate::f2::storage::codec::p1::CF2Rel;
use crate::f2::storage::granule::part::write::{SiftR3PartWriteRowsArgs, sift_r3_part_write_rows};
use crate::f2::storage::l0::gbuf::pin_cache::sift_f2_gbuf_forget;
use crate::f2::storage::l0::ops::stage_exports::sift_r3_stage_discard;
use crate::f2::storage::l0::rowbuf::{CCell, CPartSpec, CRowBuf, CRows};
use crate::f2::storage::l0::uniq::parts::sift_uniq_parts_forget;
use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
use crate::f2::storage::l0::uniq::slab::sift_uniq_slab_forget;
use crate::f2::storage::root::maint::pack::sift_compact_pack_tails;
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::{stor_mcxt_create, stor_rel_info};
use crate::host::sift_derived_list_prepare;
pub use crate::storage::build::core::pg::stream::*;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
/* ---- `build_ffi/build/mod.rs` hooks ---- */
pub unsafe fn sift_r3_bld_f2_rel_try(
    index: *mut HostRel,
    out: &mut *const CF2Rel,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_f2_rel(index).cast() };
    SiftStatus::Ok
}
pub unsafe fn sift_r3_bld_manifest_commit_try(
    index: *mut HostRel,
    edit: *const CManifestEdit,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = manifest_commit_inner(index, &*edit.cast()).map(|_| ());
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_bld_manifest_new_gen_try(
    index: *mut HostRel,
    n: c_int,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(new_gen_inner(index, n as u32), err) };
    if let Some(g) = v {
        *out = g;
    }
    st
}
pub unsafe fn sift_r3_bld_manifest_split_empty_try(
    index: *mut HostRel,
    bounds: *const [u8; SIFT_BOUND_BYTES],
    nbounds: c_int,
    out_id: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(split_empty_inner(index, bounds, nbounds), err) };
    if let Some(id) = v {
        *out_id = id;
    }
    st
}
pub unsafe fn sift_r3_bld_part_write_rows_try(
    index: *mut HostRel,
    pid: u32,
    pgen: u64,
    level: u16,
    tier: c_int,
    rows: *const CRows,
    out: &mut CPartDesc,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_part_write_rows(SiftR3PartWriteRowsArgs {
            rel: index,
            part_id: pid,
            part_gen: pgen,
            level,
            tier,
            rows: rows.cast(),
            memory: ptr::null_mut(),
            out,
        })
    }
}
pub unsafe fn sift_r3_bld_epoch_split_try(
    cut: *const u8,
    spec: *const CPartSpec,
    rb: *mut CRowBuf,
    es: *mut CEpochSink,
    runcx: *mut c_void,
    single_ep: &mut i64,
    split_out: &mut bool,
) -> Result<(), SiftError> {
    let mut r =
        crate::f2::storage::build::bl::bl_req(2, 3, cut.cast_mut().cast(), spec.cast_mut().cast());
    r.p[2] = rb.cast();
    r.p[3] = es.cast();
    r.p[4] = runcx;
    unsafe { bl_op_res(1, &mut r) }?;
    (*single_ep, *split_out) = (r.i64s[0], r.i32s[2] != 0);
    Ok(())
}
pub unsafe fn sift_r3_bld_f2_progress_phase(phase: c_int) {
    let mut r = SiftF2BlReq::default().with_i32s([0, 0, phase]);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bld_f2_progress_row(tick: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([0, 1]).p(0, tick);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bld_f2_progress_rows_flush(tick: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([0, 2]).p(0, tick);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bld_f2_progress_heap(heap: *mut HostRel) {
    let mut r = SiftF2BlReq::default().with_i32s([0, 3]).p(0, heap);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bld_read_ended_try(
    heap: *mut HostRel,
    tid: *const c_void,
    xmin: &mut u32,
    cmin: &mut u32,
    del: *mut CPendDelRec,
    held_out: &mut bool,
) -> Result<(), SiftError> {
    let mut r = SiftF2BlReq::default().ptrs((heap, tid.cast_mut(), del));
    unsafe { bl_op_res(1, &mut r) }?;
    *xmin = r.u32s[0];
    *cmin = r.u32s[1];
    *held_out = r.i32s[2] != 0;
    Ok(())
}
#[derive(Debug)]
pub struct SiftR3BldF2RowTryArgs<'a0> {
    pub index: *mut HostRel,
    pub f: *const CF2Rel,
    pub rowcxt: *mut sift_abi::HostMemCtx,
    pub tid: *const c_void,
    pub values: *const c_void,
    pub isnull: *const bool,
    pub cells: *mut CCell,
    pub elem: *mut *mut CCell,
    pub key: *mut u8,
    pub tid64_out: &'a0 mut u64,
}
pub unsafe fn sift_r3_bld_f2_row_try(
    SiftR3BldF2RowTryArgs {
        index,
        f,
        rowcxt,
        tid,
        values,
        isnull,
        cells,
        elem,
        key,
        tid64_out,
    }: SiftR3BldF2RowTryArgs<'_>,
) -> Result<(), SiftError> {
    let mut r = SiftF2BlReq::default().with_i32s([1, 0]).ptrs((
        index,
        f.cast_mut(),
        rowcxt,
        tid.cast_mut(),
        values.cast_mut(),
        isnull.cast_mut(),
        cells,
        elem,
        key,
    ));
    unsafe { bl_op_res(1, &mut r) }?;
    *tid64_out = r.u64s[0];
    Ok(())
}
pub unsafe fn sift_r3_bld_f2_key_of_try(
    index: *mut HostRel,
    f: *const CF2Rel,
    cells: *mut CCell,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    key: *mut u8,
) -> Result<(), SiftError> {
    let mut r = crate::f2::storage::build::bl::bl_req(1, 1, index.cast(), f.cast_mut().cast());
    r.p[2] = cells.cast();
    r.p[3] = tid.cast_mut();
    r.p[4] = values.cast_mut();
    r.p[5] = isnull.cast_mut().cast();
    r.p[6] = key.cast();
    unsafe { bl_op_res(1, &mut r) }
}
#[derive(Debug)]
pub struct SiftR3BldTableIndexScanTryArgs<'a0, 'a1> {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub info: *mut c_void,
    pub progress: bool,
    pub bs: *mut sift_abi::HostF2Build,
    pub scan: *mut c_void,
    pub out: &'a0 mut f64,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_bld_table_index_scan_try(
    SiftR3BldTableIndexScanTryArgs {
        heap,
        index,
        info,
        progress,
        bs,
        scan,
        out,
        err,
    }: SiftR3BldTableIndexScanTryArgs<'_, '_>,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl::bl_req(2, 0, heap.cast(), index.cast());
    r.i32s[2] = i32::from(progress);
    r.p[2] = info;
    r.p[3] = bs.cast();
    r.p[4] = scan;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.f64s[0];
    }
    st
}
pub unsafe fn sift_r3_bld_sample_plan_try(
    heap: *mut HostRel,
    pages_out: &mut u32,
    tuples_out: &mut f64,
    toast_pages_out: &mut u32,
) -> Result<(), SiftError> {
    let mut r = crate::f2::storage::build::bl::bl_req(2, 1, heap.cast(), ptr::null_mut());
    unsafe { bl_op_res(1, &mut r) }?;
    (*pages_out, *tuples_out, *toast_pages_out) = (r.u32s[0], r.f64s[0], r.u32s[1]);
    Ok(())
}
pub unsafe fn sift_r3_bld_sample_visit_try(
    heap: *mut HostRel,
    info: *mut c_void,
    plan: *const CColSample,
    sample: *mut CBuildSample,
    sample_cx: *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([2, 2]).ptrs((
        heap,
        info,
        plan.cast_mut(),
        sample,
        sample_cx,
    ));
    unsafe { bl_op(1, &mut r, err) }
}
pub unsafe fn sift_r3_bld_derived_view_end(view: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([0, 4]).p(0, view);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bld_forget_file_try(rel: *mut HostRel, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut loc = crate::f2::storage::abi::base::CRelFileLocator::default();
            stor_rel_info(rel, (&raw mut loc).cast());
            sift_r3_stage_discard(rel)?;
            sift_f2_gbuf_forget(rel);
            sift_fsm_cache_discard_rel(rel);
            sift_manifest_anchor_forget();
            sift_uniq_parts_forget((&raw const loc));
            sift_uniq_slab_forget((&raw const loc));
            sift_uniq_shm_release((&raw const loc));
            let mut r = SiftF2BlReq::default().with_i32s([2, 4]).p(0, rel);
            bl_op_res(1, &mut r)?;
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_bld_stats_monotonic() {
    let mut r = SiftF2BlReq::default().with_i32s([1, 2]);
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
    let mut r = SiftF2BlReq::default().with_i32s([1, 4]);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bld_set_col_building(oid: u32) {
    let mut r = SiftF2BlReq::default().with_i32s([1, 0]).with_u32s([oid]);
    unsafe { bl_fast(1, &mut r) };
}
pub unsafe fn sift_r3_bld_info_flags(
    info: *const c_void,
    unique_out: &mut bool,
    concurrent_out: &mut bool,
    workers_out: &mut c_int,
) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 1])
        .p(0, info.cast_mut());
    unsafe { bl_fast(1, &mut r) };
    *unique_out = r.i32s[2] != 0;
    *concurrent_out = r.i32s[3] != 0;
    *workers_out = r.i32s[4];
}
pub unsafe fn sift_r3_bld_ambuild_prelude_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    outer_out: &mut u32,
    start_out: &mut i64,
    choices_out: *mut [u8; 3],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut ts = SiftF2BlReq::default().with_i32s([1, 21]);
            bl_fast(1, &mut ts);
            let mut og = SiftF2BlReq::default().with_i32s([1, 17]).p(0, index);
            {
                bl_fast(1, &mut og);
                *outer_out = og.u32s[0];
                *start_out = ts.i64s[0];
                let mut lg = SiftF2BlReq::default()
                    .with_i32s([1, 18])
                    .with_u32s([og.u32s[0], og.u32s[1]]);
                bl_fast(1, &mut lg);
            }
            let nw: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_r3_f2_build_workers(heap, info, output, eb)
            })?;
            host_result!(sift_r3_bld_forget_file_try(index))?;
            let mut r =
                SiftF2BlReq::default()
                    .with_i32s([3, 0, nw])
                    .ptrs((heap, index, info, choices_out));
            bl_op_res(1, &mut r)?;
            let relid = stor_rel_info(index, ptr::null_mut()).u32s[1];
            sift_r3_bld_set_col_building(relid);
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
#[derive(Debug)]
pub struct SiftR3BldAmbuildSetupTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub info: *mut c_void,
    pub choices: &'a0 [u8; 3],
    pub cx: *mut sift_abi::HostMemCtx,
    pub budget: usize,
    pub plan: *mut CColSample,
    pub bs_out: &'a1 mut *mut sift_abi::HostF2Build,
    pub sample_cx_out: &'a2 mut *mut sift_abi::HostMemCtx,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_r3_bld_ambuild_setup_try(
    SiftR3BldAmbuildSetupTryArgs {
        heap,
        index,
        info,
        choices,
        cx,
        budget,
        plan,
        bs_out,
        sample_cx_out,
        err,
    }: SiftR3BldAmbuildSetupTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let sample_cx = stor_mcxt_create(cx, c"sift f2 auto sample".as_ptr(), 0)?;
            *sample_cx_out = sample_cx;
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(sample_cx);
            let mut pending = 0u32;
            let sample_res = (|| -> Result<(), SiftError> {
                let mut mr = SiftF2BlReq::default().with_i32s([3, 2]).p(0, index);
                bl_op_res(1, &mut mr)?;
                let auto_pend = mr.i32s[2] != 0;
                let ch_paths = (*choices)[1] != 0;
                let do_sample = auto_pend || ch_paths;
                if do_sample {
                    sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
                    let mut pages = 0u32;
                    let mut tuples: f64 = 0.0;
                    let mut toast_pages = 0u32;
                    (sift_r3_bld_sample_plan_try(heap, &mut pages, &mut tuples, &mut toast_pages))?;
                    let pl = &mut *plan;
                    pl.pages = pages;
                    pl.tuples = tuples;
                    let bg = budget as f64;
                    let pt =
                        SIFT_BUILD_TARGET_PART_BYTES.min(SIFT_BUILD_PART_FLOOR_BYTES.max(bg / 2.0));
                    let mc = 64u64.max((budget as u64) / (4 * (SIFT_BOUND_BYTES as u64)));
                    let (maxc, mut want) = (SIFT_BUILD_MAX_PARTS * 2, SIFT_BUILD_SAMPLE_ROWS);
                    let ep = (((f64::from(pages) + f64::from(toast_pages)) * (BLCKSZ as f64)) / pt)
                        .ceil();
                    if ep > (SIFT_BUILD_SAMPLE_ROWS / 2) as f64 {
                        let cand = if ep >= SIFT_BUILD_MAX_PARTS as f64 {
                            maxc
                        } else {
                            (ep as u64).saturating_mul(2)
                        };
                        want = want.max(cand);
                    }
                    pl.capacity = want.min(maxc).min(mc) as i32;
                    let (mut uniq, mut conc) = (false, false);
                    let mut nw: c_int = 0;
                    sift_r3_bld_info_flags(info, &mut uniq, &mut conc, &mut nw);
                    pl.page_budget = if conc {
                        1u32.max(((u64::from(pages) * 7) / 100) as u32)
                    } else {
                        pages
                    };
                    pl.nranges = pl.page_budget.min(SIFT_BUILD_SAMPLE_RANGES) as i32;
                }
                let mut sr = SiftF2BlReq::default()
                    .with_i32s([3, 1, i32::from(do_sample)])
                    .with_u64s([(budget / 4) as u64])
                    .ptrs((heap, index));
                sr.p[3] = plan.cast();
                bl_op_res(1, &mut sr)?;
                pending = sr.u32s[0];
                Ok(())
            })();
            sift_r3_mcxt_switch(old);
            sample_res?;
            let (mut uniq, mut conc) = (false, false);
            let mut nw: c_int = 0;
            sift_r3_bld_info_flags(info, &mut uniq, &mut conc, &mut nw);
            let bs = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_f2_build_begin(heap, index, nw + 1, output, eb)
            })?;
            let derived = sift_derived_list_prepare(index);
            let bp = CBuildPtr(bs.cast());
            *bp.field(24) = derived;
            let mut mr = SiftF2BlReq::default().with_i32s([3, 2]).p(0, index);
            bl_op_res(1, &mut mr)?;
            let compat = if mr.i32s[3] != 0 {
                SIFT_COMPAT_TRACK_DELETES
            } else {
                0
            };
            let nkey = (*bp
                .f()
                .cast::<crate::f2::storage::abi::structs::CSiftF2Rel>())
            .nkey;
            let flags = (if nkey == 0 { SIFT_META_FLAG_UNKEYED } else { 0 }) | pending;
            let mut ir = SiftF2BlReq::default()
                .with_i32s([3, 6, 0])
                .p(0, index)
                .with_u32s([compat, mr.u32s[0], flags]);
            bl_op_res(1, &mut ir)?;
            *bs_out = bs;
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_bld_ambuild_after_ranges_try(
    index: *mut HostRel,
    sample_cx: *mut sift_abi::HostMemCtx,
    heap: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([3, 3])
        .ptrs((index, sample_cx, heap));
    unsafe { bl_op(1, &mut r, err) }
}
#[derive(Debug)]
pub struct SiftR3BldAmbuildEpilogueTryArgs<'a0> {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub info: *mut c_void,
    pub res_in: *mut CIndexBuildResult,
    pub start: i64,
    pub choices: *const [u8; 3],
    pub tiny: bool,
    pub fused: u32,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_bld_ambuild_epilogue_try(
    SiftR3BldAmbuildEpilogueTryArgs {
        heap,
        index,
        info,
        res_in,
        start,
        choices,
        tiny,
        fused,
        err,
    }: SiftR3BldAmbuildEpilogueTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut r = SiftF2BlReq::default()
                .with_i32s([3, 4])
                .with_u32s([fused])
                .ptrs((heap, index, info));
            bl_op_res(1, &mut r)?;
            let scoped = r.i32s[3] != 0;
            let standby_blocks = r.i32s[4] != 0;
            sift_fsm_mark_clean_init(index);
            if tiny || scoped {
                let _ = sift_compact_pack_tails(index);
            }
            if standby_blocks {
                let _ = sift_fsm_reclaim(index);
            }
            let _ = sift_fsm_tail_shrink(index, false);
            let mut r2 = SiftF2BlReq::default()
                .with_i32s([3, 5])
                .with_i64s([start])
                .ptrs((heap, index, info, res_in, choices.cast_mut()));
            bl_op_res(1, &mut r2)?;
            let (mut uniq, mut conc) = (false, false);
            let mut nw: c_int = 0;
            sift_r3_bld_info_flags(info, &mut uniq, &mut conc, &mut nw);
            if !conc {
                let mut dr = SiftF2BlReq::default().with_i32s([2, 4, 2]).p(0, index);
                bl_op_res(4, &mut dr)?;
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_bld_ambuildempty_try(
    index: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let f = sift_f2_rel(index);
            let mut mr = SiftF2BlReq::default().with_i32s([3, 2]).p(0, index);
            bl_op_res(1, &mut mr)?;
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
            let flags = (if (*f).nkey == 0 {
                SIFT_META_FLAG_UNKEYED
            } else {
                0
            }) | pending;
            let mut ir = SiftF2BlReq::default()
                .with_i32s([3, 6, 1])
                .p(0, index)
                .with_u32s([compat, mr.u32s[0], flags]);
            bl_op_res(1, &mut ir)?;
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub use crate::f2::storage::tier::build_anchor::sift_rs_f2_stage_check_unique as sift_r3_bld_stage_check_unique_try;
pub unsafe fn sift_r3_bld_gate_scan_try(err: &mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([4, 0]);
    unsafe { bl_op(1, &mut r, err) }
}
pub unsafe fn sift_r3_bld_gate_write_try() -> Result<(), SiftError> {
    let mut r = SiftF2BlReq::default().with_i32s([4, 1]);
    unsafe { bl_op_res(1, &mut r) }
}
