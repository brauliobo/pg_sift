use super::*;
use crate::f2::storage::abi::base::{CColIn, CExtent, CPartDesc};
use crate::f2::storage::build::core::build::exports::sift_r3_f2_build_note_tiny;
use crate::f2::storage::build::core::stage::exports::{
    SiftR3F2StageBeginArgs, sift_r3_f2_stage_begin, sift_r3_f2_stage_close, sift_r3_f2_stage_dsa,
    sift_r3_f2_stage_set_shared_codecs,
};
use crate::f2::storage::build::core::stage_cursor::exports::sift_f2_stage_cursor_emit;
use crate::f2::storage::codec::p1::CF2Rel;
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput};
use crate::f2::storage::l0::rowbuf::{CClusterGate, CPartSpec, CRowBuf, CRows};
use crate::f2::storage::part::base::CSecDirEntry;
use crate::f2::storage::part::base::format_exports::{
    SiftPartBuildDescArgs, sift_part_build_desc, sift_part_inline_sections, sift_part_secdir_init,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgDsaArea, SiftErrBuf, SiftStatus};
pub(crate) struct SiftR3BsStageBeginTryArgs<'a0, 'a1> {
    pub(crate) index: *mut HostRel,
    pub(crate) f: *const CF2Rel,
    pub(crate) splits: *const CBuildRange,
    pub(crate) nparts: c_int,
    pub(crate) budget: usize,
    pub(crate) parallel: bool,
    pub(crate) direct_spill: bool,
    pub(crate) est_stage_bytes: usize,
    pub(crate) worker_id: c_int,
    pub(crate) nparticipants: c_int,
    pub(crate) dsa: *mut PgDsaArea,
    pub(crate) fileset: *mut c_void,
    pub(crate) slots: *mut c_void,
    pub(crate) shared_pool_used: *mut c_void,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) out: &'a0 mut *mut c_void,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_bs_stage_begin_try(
    SiftR3BsStageBeginTryArgs {
        index,
        f,
        splits,
        nparts,
        budget,
        parallel,
        direct_spill,
        est_stage_bytes,
        worker_id,
        nparticipants,
        dsa,
        fileset,
        slots,
        shared_pool_used,
        stats,
        out,
        err,
    }: SiftR3BsStageBeginTryArgs<'_, '_>,
) -> SiftStatus {
    let mut st_out = ptr::null_mut();
    let rc = unsafe {
        sift_r3_f2_stage_begin(SiftR3F2StageBeginArgs {
            index,
            f,
            splits,
            nparts,
            budget,
            parallel,
            direct_spill,
            est_stage_bytes,
            worker_id,
            nparticipants,
            dsa,
            fileset,
            slots: slots.cast(),
            shared_pool_used: shared_pool_used.cast(),
            stats,
            out: &mut st_out,
            err,
        })
    };
    *out = st_out.cast();
    rc
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_set_shared_codecs(st: *mut c_void, sc: *mut c_void) {
    unsafe { sift_r3_f2_stage_set_shared_codecs(st.cast(), sc) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_end_try(
    st: *mut c_void,
    unwind: bool,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_f2_stage_close(st.cast(), unwind) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_dsa(st: *const c_void) -> *mut PgDsaArea {
    unsafe { sift_r3_f2_stage_dsa(st.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_allocset_create_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cx = crate::f2::storage::abi::base::sift_f2d_mcxt_create(parent, name, err);
        if cx.is_null() {
            return crate::f2::storage::common::status_from_eb(&*err, SiftStatus::ErrOom);
        }
        *out = cx;
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_str_arena_free(arena: *mut c_void) {
    unsafe { crate::f2::storage::root::entry::sift_str_arena_free(arena.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_str_arena_copy_try(
    arena: *mut c_void,
    s: *const c_char,
    len: u32,
    out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::storage::root::entry::sift_str_arena_copy(arena.cast(), s, len);
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_new_try(
    spec: *const CPartSpec,
    out: &mut *mut CRowBuf,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_new_named(
            spec,
            c"sift f2 rowbuf".as_ptr(),
            out,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_rows_try(
    rb: *const CRowBuf,
    gcols: *mut CColIn,
    spec: *const CPartSpec,
    out: &mut CRows,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows(
            rb.cast_mut(),
            gcols,
            spec,
        );
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_cluster_gated_try(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
    gate: *mut CClusterGate,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut moved = false;
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_cluster_ex(
                crate::f2::storage::l0::rowbuf::SiftR3RowbufClusterExArgs {
                    rb,
                    spec,
                    tier,
                    gate,
                    orig_kinds: ptr::null(),
                    allow_morton: false,
                    cross_out: ptr::null_mut(),
                    moved_out: &mut moved,
                },
            )
        })
    }
}
#[inline]
pub(crate) fn sift_r3_bs_granule_rows() -> c_int {
    unsafe { crate::f2::storage::l0::rowbuf::sift_r3_rb_granule_rows() }
}
#[inline]
pub(crate) fn sift_r3_bs_format_version() -> u32 {
    crate::f2::storage::abi::base::sift_f2d_format_version() as u32
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_build_note_tiny(bs: *mut sift_abi::HostF2Build, tiny: bool) {
    unsafe { sift_r3_f2_build_note_tiny(bs, tiny) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_cursor_emit_try(
    cur: *mut CStageSliceCursor,
    rb: *mut CRowBuf,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2_stage_cursor_emit(cur, rb, ptr::null_mut(), ptr::null_mut()) };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_preagg_basic_plan(nc: c_int, plan_out: *mut c_void) {
    unsafe { crate::host::sift_preagg_basic_plan(nc, plan_out.cast()) };
}
pub(crate) use crate::f2::storage::part::base::format_abi::sift_r3_pf_preagg_cell_counts_try as sift_r3_bs_preagg_cell_counts_try;
#[inline]
pub(crate) unsafe fn sift_r3_bs_agg_totals_begin_try(
    nc: c_int,
    gcols: *const CColIn,
    cap: u32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out =
            crate::f2::storage::part::agg_totals::sift_part_agg_totals_begin(nc, gcols, cap).cast();
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_agg_totals_finish_try(
    at: *mut c_void,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::part::agg_totals::sift_part_agg_totals_finish(
            at.cast(),
            ng,
            len_out,
        );
    }
    SiftStatus::Ok
}
pub(crate) use crate::f2::storage::granule::part::sift_granule_xid_bounds as sift_r3_bs_granule_xid_bounds;
#[inline]
pub(crate) unsafe fn sift_r3_bs_range_zone_types_try(
    rel: *mut HostRel,
    dummy: *const CRows,
    out: &mut *const u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::storage::granule::put::sift_range_zone_types(rel, dummy.cast());
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_col_stats_begin_try(
    nc: u16,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = crate::f2::storage::meta::stats::sift_col_stats_begin(nc).cast() };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_col_stats_codes_try(
    cs: *mut c_void,
    c: c_int,
    dict: *const c_void,
    seen: *const u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::part::marks::sift_f2_col_stats_codes(cs, c, dict.cast(), seen);
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_col_stats_finish_try(
    cs: *mut c_void,
    nc: c_int,
    ng: u32,
    len_out: &mut u64,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::storage::part::marks::sift_f2_col_stats_finish(
            cs.cast(),
            nc,
            ptr::null(),
            ng,
            len_out,
        );
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_mstats_begin_try(
    nc: u16,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = crate::f2::storage::meta::mstats_build::sift_mstats_begin(nc).cast() };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_mstats_finish_try(
    ms: *mut c_void,
    ng: u32,
    nrows: u64,
    len_out: &mut u64,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::storage::meta::mstats_build::sift_mstats_finish(
            ms.cast(),
            ng,
            nrows,
            len_out,
        );
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_mstats_free(ms: *mut c_void) {
    unsafe { crate::f2::storage::meta::mstats_build::sift_mstats_free(ms.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_daymask_begin_try(
    col: u16,
    is_date: bool,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = crate::f2::storage::meta::daymask::sift_daymask_begin(col, is_date).cast() };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_daymask_add_try(
    dm: *mut c_void,
    col: *const CColIn,
    cnt: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::meta::daymask::sift_daymask_add_granule(dm.cast(), col.cast(), cnt)
    };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_daymask_add_section_try(
    dm: *mut *mut c_void,
    secs: *mut CSecInput,
    nsec: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::meta::daymask::sift_daymask_add_section(dm.cast(), secs.cast(), nsec);
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_begin_try(
    spec: *const sift_abi::handles::SiftAggSpec,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::storage::meta::key_marks::sift_key_marks_begin(spec.cast(), true).cast()
    };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_enable_subgran_try(
    km: *mut c_void,
    tcol: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_enable_subgran(km.cast(), tcol) };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_cap_subgran(km: *mut c_void, cap: u64) {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_cap_subgran(km.cast(), cap) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_finish_try(
    km: *mut c_void,
    len_out: &mut u64,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::storage::meta::key_marks::sift_key_marks_finish(km.cast(), len_out);
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_sound_try(
    marks: *mut c_void,
    len: u64,
    spec: *const sift_abi::handles::SiftAggSpec,
    ng: u32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out =
            crate::f2::storage::meta::key_marks::sift_key_marks_sound(marks, len, spec.cast(), ng);
    }
    Ok(())
}
pub(crate) use crate::f2::storage::meta::key_marks::sift_key_marks_aux_bytes as sift_r3_bs_key_marks_aux_bytes;
#[inline]
pub(crate) unsafe fn sift_r3_bs_kll_begin_try(
    cx: *mut HostMemCtx,
    cols: *const c_void,
    part_gen: u64,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut b = ptr::null_mut();
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            crate::host::sift_rs_f2_kll_begin(cx, cols.cast(), part_gen, &mut b)
        })
    };
    *out = b.cast();
    st
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_kll_add_col_try(
    kll: *mut c_void,
    s: c_int,
    col: *const CColIn,
    cnt: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::host::sift_f2_kll_add_col(kll.cast(), s, col.cast(), cnt) };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_uniq_filter_finish_try(
    uf: *mut c_void,
    len_out: &mut u64,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = crate::f2::storage::l0::gc_retire::sift_uniq_filter_finish(uf, len_out) };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stream_point_free(w: *mut c_void) {
    unsafe { crate::f2::storage::build::stream::point::sift_stream_point_free(w) };
}
pub(crate) use crate::f2::storage::abi::base::sift_f2d_fsm_release_try as sift_r3_bs_fsm_release_try;
pub(crate) use crate::f2::storage::l0::delvec::sift_r3_dv_fsm_alloc_meta as sift_r3_bs_fsm_alloc_meta_page_try;
#[inline]
pub(crate) unsafe fn sift_r3_bs_extlist_write_try(
    rel: *mut HostRel,
    part_gen: u64,
    part_id: u32,
    exts: *const CExtent,
    n: c_int,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::manifest::core_ext_vis::sift_rs_extlist_write_guarded(
            rel,
            part_gen,
            part_id,
            exts,
            n,
            ptr::null_mut(),
            out,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_vers_maybe_compact_try(
    allow: bool,
    vers: *mut CPartBuf,
    fmt21_flags: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::l0::vers_codec::sift_vers_v2_maybe_compact(
            allow,
            vers.cast(),
            fmt21_flags,
        );
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_aux_begin(
    aux: *mut c_void,
    gdata: u64,
    gcomp: u64,
    inline_b: u64,
    nrows: u32,
    ng: u32,
    level: u16,
) {
    unsafe {
        crate::f2::storage::meta::aux_budget::sift_aux_begin(
            aux.cast(),
            gdata,
            gcomp,
            inline_b,
            nrows,
            ng,
            u32::from(level),
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_aux_marks(aux: *mut c_void, bytes: u64) -> bool {
    unsafe { crate::f2::storage::meta::aux_budget::sift_aux_marks(aux.cast(), bytes) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_aux_col_stats(aux: *mut c_void, bytes: u64) -> bool {
    unsafe { crate::f2::storage::meta::aux_budget::sift_aux_col_stats(aux.cast(), bytes) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_aux_charge(aux: *mut c_void, bytes: u64) -> bool {
    unsafe { crate::f2::storage::meta::aux_budget::sift_aux_charge(aux.cast(), bytes) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_aux_kll_k(aux: *const c_void, req: u16) -> u16 {
    unsafe {
        crate::f2::storage::meta::aux_budget::sift_aux_kll_k(aux.cast(), u32::from(req)) as u16
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_inline_sections(
    secs: *mut CSecInput,
    nsec: c_int,
    reserve: u32,
) {
    unsafe { sift_part_inline_sections(secs, nsec, u64::from(reserve)) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_secdir_init(de: &mut CSecDirEntry, si: &CSecInput) {
    unsafe { sift_part_secdir_init(de, si) };
}
pub(crate) struct SiftR3BsPartBuildDescArgs<'a0> {
    pub(crate) pin: *const CPartIn,
    pub(crate) hdr_blk: u32,
    pub(crate) stream_off: u64,
    pub(crate) hdr_ver: u16,
    pub(crate) fmt21_flags: u32,
    pub(crate) tid_bounds: *const u64,
    pub(crate) excs_data: *const u8,
    pub(crate) excs_len: u64,
    pub(crate) has_excs: bool,
    pub(crate) out: &'a0 mut CPartDesc,
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_build_desc(
    SiftR3BsPartBuildDescArgs {
        pin,
        hdr_blk,
        stream_off,
        hdr_ver,
        fmt21_flags,
        tid_bounds,
        excs_data,
        excs_len,
        has_excs,
        out,
    }: SiftR3BsPartBuildDescArgs<'_>,
) {
    unsafe {
        *out = sift_part_build_desc(SiftPartBuildDescArgs {
            pin,
            header_blk: hdr_blk,
            nbytes: stream_off,
            hdr_version: hdr_ver,
            fmt21_flags,
            tid_bounds,
            exc_data: excs_data.cast(),
            exc_len: excs_len,
            has_exc: has_excs,
        });
    }
}
