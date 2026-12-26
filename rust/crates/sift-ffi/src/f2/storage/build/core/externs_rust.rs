//! Direct Rust replacements for ping-pong and duplicate C hooks formerly in
//! `f2_build_pg_stream.c`, `f2_build_pg_stream_ext.c`, and `f2_build_pg_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::*;
use crate::f2::storage::abi::base::{CColIn, CExtent, CPartDesc};
use crate::f2::storage::build::core::build::build_exports::{
    sift_r3_f2_build_budget, sift_r3_f2_build_note_tiny,
};
use crate::f2::storage::build::core::stage::stage_exports::{
    sift_r3_f2_stage_begin, sift_r3_f2_stage_close, sift_r3_f2_stage_dsa,
    sift_r3_f2_stage_p1_summary, sift_r3_f2_stage_set_shared_codecs,
};
use crate::f2::storage::build::core::stage_cursor::stage_cursor_exports::sift_f2_stage_cursor_emit;
use crate::f2::storage::codec::p1::CF2Rel;
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput};
use crate::f2::storage::l0::rowbuf::{CClusterGate, CPartSpec, CRowBuf, CRows};
use crate::f2::storage::part::base::CSecDirEntry;
use crate::f2::storage::part::base::format_exports::{
    sift_part_build_desc, sift_part_inline_sections, sift_part_secdir_init,
};

#[inline]
pub(crate) unsafe fn sift_r3_bs_build_budget(nparticipants: c_int, noperators: c_int) -> u64 {
    sift_r3_f2_build_budget(nparticipants, noperators)
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_begin_try(
    index: *mut c_void,
    f: *const CF2Rel,
    splits: *const CBuildRange,
    nparts: c_int,
    budget: usize,
    parallel: bool,
    direct_spill: bool,
    est_stage_bytes: usize,
    worker_id: c_int,
    nparticipants: c_int,
    dsa: *mut c_void,
    fileset: *mut c_void,
    slots: *mut c_void,
    shared_pool_used: *mut c_void,
    stats: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut st_out = ptr::null_mut();
    let rc = unsafe {
        sift_r3_f2_stage_begin(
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
            slots.cast(),
            shared_pool_used.cast(),
            stats,
            &mut st_out,
            err,
        )
    };
    unsafe { *out = st_out.cast() };
    rc
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_p1_summary(st: *const c_void) -> *mut c_void {
    unsafe { sift_r3_f2_stage_p1_summary(st.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_set_shared_codecs(st: *mut c_void, sc: *mut c_void) {
    unsafe { sift_r3_f2_stage_set_shared_codecs(st.cast(), sc) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_end_try(
    st: *mut c_void,
    unwind: bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_f2_stage_close(st.cast(), unwind) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_dsa(st: *const c_void) -> *mut c_void {
    unsafe { sift_r3_f2_stage_dsa(st.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_allocset_create_try(
    parent: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cx =
        unsafe { crate::f2::storage::abi::base::sift_f2d_mcxt_create(parent.cast(), name, err) };
    if cx.is_null() {
        return crate::f2::storage::common::status_from_eb(unsafe { &*err }, SiftStatus::ErrOom);
    }
    unsafe { *out = cx.cast() };
    SiftStatus::Ok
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
    out: *mut *const c_char,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::root::entry::sift_str_arena_copy(arena.cast(), s, len);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_new_try(
    spec: *const CPartSpec,
    out: *mut *mut CRowBuf,
    err: *mut SiftErrBuf,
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
    out: *mut CRows,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows(
            rb.cast_mut(),
            gcols,
            spec,
        );
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_cluster_gated_try(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
    gate: *mut CClusterGate,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut moved = false;
    unsafe {
        crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_cluster_ex(
            rb,
            spec,
            tier,
            gate,
            ptr::null(),
            false,
            ptr::null_mut(),
            &mut moved,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_granule_rows() -> c_int {
    unsafe { crate::f2::storage::l0::rowbuf::sift_r3_rb_granule_rows() }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_format_version() -> u32 {
    unsafe { crate::f2::storage::abi::base::sift_f2d_format_version() as u32 }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_build_note_tiny(bs: *mut c_void, tiny: bool) {
    unsafe { sift_r3_f2_build_note_tiny(bs, tiny) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_cursor_emit_try(
    cur: *mut CStageSliceCursor,
    rb: *mut CRowBuf,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2_stage_cursor_emit(cur, rb, ptr::null_mut(), ptr::null_mut()) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_preagg_basic_plan(nc: c_int, plan_out: *mut c_void) {
    unsafe { crate::f2::preagg::plan::sift_preagg_basic_plan(nc, plan_out.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_preagg_cell_counts_try(
    hdr_ver: u16,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::format_abi::sift_r3_pf_preagg_cell_counts_try(
            hdr_ver, secs, nsec, err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_agg_totals_begin_try(
    nc: c_int,
    gcols: *const CColIn,
    cap: u32,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out =
            crate::f2::storage::part::agg_totals::sift_part_agg_totals_begin(nc, gcols.cast(), cap)
                .cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe extern "C" fn sift_r3_bs_agg_totals_finish_try(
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
        )
        .cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_granule_xid_bounds(
    xmin: *const u32,
    cnt: c_int,
    gi: *mut CGranuleIn,
) {
    unsafe {
        crate::f2::storage::granule::part::sift_granule_xid_bounds(xmin, cnt, gi.cast());
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_range_zone_types_try(
    rel: *mut c_void,
    dummy: *const CRows,
    out: *mut *const u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::granule::put::sift_range_zone_types(rel, dummy.cast());
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_col_stats_begin_try(
    nc: u16,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = crate::f2::storage::meta::stats::sift_col_stats_begin(nc).cast() };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_col_stats_codes_try(
    cs: *mut c_void,
    c: c_int,
    dict: *const c_void,
    seen: *const u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::marks::sift_f2_col_stats_codes(cs.cast(), c, dict.cast(), seen);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_col_stats_finish_try(
    cs: *mut c_void,
    nc: c_int,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::part::marks::sift_f2_col_stats_finish(
            cs.cast(),
            nc,
            ptr::null(),
            ng,
            len_out,
        )
        .cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_mstats_begin_try(
    nc: u16,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = crate::f2::storage::meta::mstats_build::sift_mstats_begin(nc).cast() };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_mstats_finish_try(
    ms: *mut c_void,
    ng: u32,
    nrows: u64,
    len_out: *mut u64,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::meta::mstats_build::sift_mstats_finish(
            ms.cast(),
            ng,
            nrows,
            len_out,
        )
        .cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_mstats_free(ms: *mut c_void) {
    unsafe { crate::f2::storage::meta::mstats_build::sift_mstats_free(ms.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_daymask_begin_try(
    col: u16,
    is_date: bool,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = crate::f2::storage::meta::daymask::sift_daymask_begin(col, is_date).cast() };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_daymask_add_try(
    dm: *mut c_void,
    col: *const CColIn,
    cnt: c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::meta::daymask::sift_daymask_add_granule(dm.cast(), col.cast(), cnt)
    };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_daymask_add_section_try(
    dm: *mut *mut c_void,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::meta::daymask::sift_daymask_add_section(dm.cast(), secs.cast(), nsec);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rel_key_spec(f: *const CF2Rel, out: *mut c_void) -> bool {
    unsafe { crate::f2::storage::part::marks::sift_f2_rel_key_spec(f.cast(), out.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_begin_try(
    spec: *const c_void,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::meta::key_marks::sift_key_marks_begin(spec.cast(), true).cast()
    };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_enable_subgran_try(
    km: *mut c_void,
    tcol: u16,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_enable_subgran(km.cast(), tcol) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_cap_subgran(km: *mut c_void, cap: u64) {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_cap_subgran(km.cast(), cap) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_finish_try(
    km: *mut c_void,
    len_out: *mut u64,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out =
            crate::f2::storage::meta::key_marks::sift_key_marks_finish(km.cast(), len_out).cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_sound_try(
    marks: *mut c_void,
    len: u64,
    spec: *const c_void,
    ng: u32,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out =
            crate::f2::storage::meta::key_marks::sift_key_marks_sound(marks, len, spec.cast(), ng);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_key_marks_aux_bytes(marks: *const c_void, len: u64) -> u64 {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_aux_bytes(marks, len) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_kll_begin_try(
    cx: *mut c_void,
    cols: *const c_void,
    part_gen: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = ptr::null_mut();
    let st = unsafe {
        crate::col::f2::kll::sift_rs_f2_kll_begin(cx.cast(), cols.cast(), part_gen, &mut b, err)
    };
    unsafe { *out = b.cast() };
    st
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_kll_add_col_try(
    kll: *mut c_void,
    s: c_int,
    col: *const CColIn,
    cnt: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::col::f2::kll::sift_f2_kll_add_col(kll.cast(), s, col.cast(), cnt) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_uniq_filter_finish_try(
    uf: *mut c_void,
    len_out: *mut u64,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::storage::l0::gc_retire::sift_uniq_filter_finish(uf, len_out);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stream_point_free(w: *mut c_void) {
    unsafe { crate::f2::storage::build::stream_aux::point::sift_stream_point_free(w) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_fsm_release_try(
    rel: *mut c_void,
    exts: *const CExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::storage::abi::base::sift_f2d_fsm_release_try(rel, exts, n, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_fsm_alloc_meta_page_try(
    rel: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::storage::l0::delvec::sift_r3_dv_fsm_alloc_meta(rel, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_extlist_write_try(
    rel: *mut c_void,
    part_gen: u64,
    part_id: u32,
    exts: *const CExtent,
    n: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::manifest::core_ext_vis::sift_rs_extlist_write_guarded(
            rel,
            part_gen,
            part_id,
            exts.cast(),
            n,
            ptr::null_mut(),
            out,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_add_section_try(
    secs: *mut CSecInput,
    nsec: *mut c_int,
    tag: u16,
    flags: u16,
    data: *const c_void,
    len: u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::granule::part::sift_part_add_section(
            secs.cast(),
            nsec,
            tag,
            flags,
            data,
            len,
            false,
        );
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_vers_maybe_compact_try(
    allow: bool,
    vers: *mut CPartBuf,
    fmt21_flags: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::vers_codec::sift_vers_v2_maybe_compact(
            allow,
            vers.cast(),
            fmt21_flags,
        );
    }
    SiftStatus::Ok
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
    unsafe { sift_part_inline_sections(secs.cast(), nsec, u64::from(reserve)) };
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_secdir_init(de: *mut CSecDirEntry, si: *const CSecInput) {
    unsafe { sift_part_secdir_init(de, si.cast()) };
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_build_desc(
    pin: *const CPartIn,
    hdr_blk: u32,
    stream_off: u64,
    hdr_ver: u16,
    fmt21_flags: u32,
    tid_bounds: *const u64,
    excs_data: *const u8,
    excs_len: u64,
    has_excs: bool,
    out: *mut CPartDesc,
) {
    unsafe {
        *out = sift_part_build_desc(
            pin.cast(),
            hdr_blk,
            stream_off,
            hdr_ver,
            fmt21_flags,
            tid_bounds,
            excs_data.cast(),
            excs_len,
            has_excs,
        );
    }
}
