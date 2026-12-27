//! Direct intra-crate Rust calls replacing legacy C self-FFI bounce-back shims.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::*;

#[inline]
pub(crate) unsafe fn sift_f2a_dayblocks_range_read(
    sec: *const c_void,
    off: u64,
    ndb: u32,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    per_day: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::object::query::sift_rs_f2a_scope_dayblocks_range_read(
            sec.cast(),
            off,
            ndb,
            key_ord,
            lo_day,
            hi_day,
            out,
            any,
            per_day,
            ok_out,
            err,
        )
    }
}

pub(crate) use crate::f2::cube::join_coal::merge_l2::sift_rs_f2a_scope_dayblocks_unpack_key as sift_f2a_dayblocks_unpack_key;

pub(crate) use crate::f2::cube::ent_month::finish::sift_rs_f2a_em_add_row_map as sift_f2a_em_add_row_map;

#[inline]
pub(crate) unsafe fn sift_f2a_em_close_parts_mode(a: *mut SiftEntityMonthAccC, unwind: bool) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    let close_fn: unsafe extern "C" fn(*mut *mut c_void) = if unwind {
        sift_f2a_buffile_close_unwind_slot
    } else {
        sift_f2a_buffile_close_slot
    };
    unsafe { crate::f2::cube::ent_month_part::sift_em_close_parts(a, close_fn as *const c_void) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_find_entity(
    sec: *const c_void,
    hdr: *const SiftScopeEntityMonthHeaderC,
    entity_id: i64,
    at_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::ent_month_read::sift_rs_f2a_em_find_entity(
            sec.cast(),
            hdr,
            entity_id,
            at_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_flush_frame(
    f: *mut c_void,
    frame: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_flush_frame(f.cast(), frame, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_frame_next(
    f: *mut c_void,
    in_f: *mut EmFrameInC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_frame_next(f.cast(), in_f, err)
    }
}

pub(crate) use crate::f2::cube::ent_month::finish::sift_rs_f2a_em_get as sift_f2a_em_get;

pub(crate) use crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_merge_slot as sift_f2a_em_merge_slot;

#[inline]
pub(crate) unsafe fn sift_f2a_em_open_sec_hdr(
    sec: *const c_void,
    hdr: *mut SiftScopeEntityMonthHeaderC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::ent_month_read::sift_rs_f2a_em_open_sec_hdr(sec.cast(), hdr, ok_out, err)
    }
}

pub(crate) use crate::f2::cube::ent_month_read::cursor::sift_em_presence_done as sift_f2a_em_presence_done;

#[inline]
pub(crate) unsafe fn sift_f2a_em_read_cube_presence(
    meta: *const c_void,
    hdr: *const SiftScopeEntityMonthHeaderC,
    e: *const SiftScopeEntityMonthEntryC,
    meas_mask: SiftMeasMaskC,
    whole_month: bool,
    any_row: *mut bool,
    present: *mut SiftMeasMaskC,
    skip: *mut SiftMeasMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::ent_month_read::cursor::sift_rs_f2a_em_read_cube_presence(
            meta.cast(),
            hdr,
            e,
            meas_mask,
            whole_month,
            any_row,
            present,
            skip,
            err,
        )
    }
}

pub(crate) use crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_rehash as sift_f2a_em_rehash;

pub(crate) use crate::f2::cube::ent_month::sift_rs_f2a_em_slot_add_row as sift_f2a_em_slot_add_row;

pub(crate) use crate::f2::cube::ent_month::spill::sift_rs_f2a_em_spill as sift_f2a_em_spill;

#[inline]
pub(crate) unsafe fn sift_f2a_emit_begin_section(
    out: *mut c_void,
    dir: *mut c_void,
    nsec: *mut u32,
    tag: u16,
    off_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::emit::sections::sift_rs_f2a_emit_begin_section(
            out.cast(),
            dir.cast(),
            nsec,
            tag,
            off_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_emit_stream_stitch_info(
    st: *mut c_void,
    out: *mut SiftEmitStreamStitchC,
) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2::cube::emit_stream::finish::sift_emit_stream_stitch_info(st.cast(), out) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_fold_node_days(
    meta: *const c_void,
    nd: *const SiftScopeL1NodeC,
    excl: bool,
    days: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::dirty::repair::sift_rs_f2a_scope_fold_node_days(
            meta.cast(),
            nd,
            excl,
            days,
            ok_out,
            err,
        )
    }
}

pub(crate) use crate::f2::cube::build_run::codec::sift_rs_f2a_key_tables_fold as sift_f2a_key_tables_fold;

pub(crate) use crate::f2::cube::build_run::codec::sift_rs_f2a_key_tables_put as sift_f2a_key_tables_put;

pub(crate) use crate::f2::cube::join_coal::sift_rs_f2a_l1_encode_full as sift_f2a_l1_encode_full;

pub(crate) use crate::f2::cube::join_coal::sift_rs_f2a_l1_encode_full_ex as sift_f2a_l1_encode_full_ex;

pub(crate) use crate::f2::cube::topk::monthmap::sift_rs_f2a_scope_monthmap_bucket_granules as sift_f2a_monthmap_bucket_granules;

pub(crate) use crate::f2::cube::topk::rings::sift_rs_f2a_scope_monthmap_granules as sift_f2a_monthmap_granules;

pub(crate) use crate::f2::cube::topk::monthmap::sift_rs_f2a_scope_monthmap_ngranules as sift_f2a_monthmap_ngranules;

pub(crate) use crate::f2::cube::topk::monthmap::sift_rs_f2a_scope_monthmap_nmonths as sift_f2a_monthmap_nmonths;

#[inline]
pub(crate) unsafe extern "C" fn sift_f2a_mpost_check(
    sec: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2::cube::mpost_read::sift_rs_f2a_mpost_check(sec, ok_out, err) }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_f2a_pck2_check(
    sec: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_check(sec, ok_out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_pck2_exact(
    sec: *const c_void,
    exact_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_exact(sec.cast(), exact_out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_pck2_lookup(
    sec: *const c_void,
    member: i64,
    keys: *mut i64,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_lookup(
            sec.cast(),
            member,
            keys,
            max,
            n_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_pck2_pairmap(
    sec: *const c_void,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2::cube::pair_ckpt::view::sift_rs_f2a_pck2_pairmap(sec.cast(), out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_pcontrib_fold_cold_l1(
    old: *const c_void,
    r: *const SiftScopeL2RootC,
    dirty_parts: *const u64,
    ndirty_parts: u32,
    shape: SiftScopeShapeC,
    fold_cubes: bool,
    fold_days: bool,
    dual: bool,
    kept_all: *mut *mut SiftScopeCubeAccC,
    kept_months: *mut *mut SiftScopeMonthTableC,
    kept_days: *mut *mut SiftScopeDayTableC,
    kept_excl: *mut *mut SiftKeyExclC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2::cube::dirty::repair::sift_rs_f2a_pcontrib_fold_cold_l1(
            old.cast(),
            r,
            dirty_parts,
            ndirty_parts,
            shape,
            fold_cubes,
            fold_days,
            dual,
            kept_all,
            kept_months,
            kept_days,
            kept_excl,
            ok_out,
            err,
        )
    }
}

pub(crate) use crate::f2::cube::part_contrib::fold::sift_rs_f2a_plan_drops_part_local as sift_f2a_plan_drops_part_local;

pub(crate) use crate::f2::cube::emit::sift_rs_f2a_put_refs as sift_f2a_put_refs;

pub(crate) use crate::f2::cube::topk::sift_ring_count as sift_f2a_ring_count;

pub(crate) use crate::f2::cube::topk::sift_ring_start as sift_f2a_ring_start;

pub(crate) use crate::f2::cube::topk::sift_rings_bytes as sift_f2a_rings_bytes;

pub(crate) use crate::f2::cube::evict::unspill::sift_rs_f2a_sbld_ensure_excl as sift_f2a_sbld_ensure_excl;

pub(crate) use crate::f2::cube::evict::fold::sift_rs_f2a_sbld_l1_materialize as sift_f2a_sbld_l1_materialize;

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_pcw_abort(b: *mut c_void) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2::cube::part_contrib::sift_pcw_abort(b.cast()) }
}
