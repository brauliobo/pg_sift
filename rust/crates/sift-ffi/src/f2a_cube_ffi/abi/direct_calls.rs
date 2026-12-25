//! Direct intra-crate Rust calls replacing legacy C self-FFI bounce-back shims.

use core::ffi::{c_char, c_void};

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
        crate::f2a_cube_ffi::object::query::sift_rs_f2a_scope_dayblocks_range_read(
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

#[inline]
pub(crate) unsafe fn sift_f2a_dayblocks_unpack_key(
    meta: *const SiftScopeMetaC,
    key_ord: u32,
    dst: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::join_coal::merge_l2::sift_rs_f2a_scope_dayblocks_unpack_key(
            meta, key_ord, dst, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_add_row_map(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    is_excl: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::ent_month::finish::sift_rs_f2a_em_add_row_map(
            a, entity_id, r, row, map, is_excl, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_close_parts_mode(a: *mut SiftEntityMonthAccC, unwind: bool) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    let close_fn: unsafe extern "C" fn(*mut *mut c_void) = if unwind {
        sift_f2a_buffile_close_unwind_slot
    } else {
        sift_f2a_buffile_close_slot
    };
    unsafe {
        crate::f2a_cube_ffi::ent_month_part::sift_em_close_parts(a, close_fn as *const c_void)
    }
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
        crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_em_find_entity(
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
    unsafe { crate::f2a_cube_ffi::ent_month::run_writer::sift_rs_f2a_em_flush_frame(f, frame, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_frame_next(
    f: *mut c_void,
    in_f: *mut EmFrameInC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::ent_month::run_writer::sift_rs_f2a_em_frame_next(f, in_f, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_get(
    a: *mut SiftEntityMonthAccC,
    k: EmKeyC,
    part_ok: bool,
    slot_out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::ent_month::finish::sift_rs_f2a_em_get(a, k, part_ok, slot_out, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_merge_slot(
    a: *mut SiftEntityMonthAccC,
    dst_slot: *mut c_char,
    src_slot: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::ent_month::run_writer::sift_rs_f2a_em_merge_slot(
            a, dst_slot, src_slot, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_open_sec_hdr(
    sec: *const c_void,
    hdr: *mut SiftScopeEntityMonthHeaderC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_em_open_sec_hdr(
            sec.cast(),
            hdr,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_presence_done(
    present: SiftMeasMaskC,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
) -> bool {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::ent_month_read::cursor::sift_em_presence_done(
            present, meas_mask, grp_masks, ngrps,
        )
    }
}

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
        crate::f2a_cube_ffi::ent_month_read::cursor::sift_rs_f2a_em_read_cube_presence(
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

#[inline]
pub(crate) unsafe fn sift_f2a_em_rehash(
    a: *mut SiftEntityMonthAccC,
    cap: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::ent_month::run_writer::sift_rs_f2a_em_rehash(a, cap, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_slot_add_row(
    a: *mut SiftEntityMonthAccC,
    slot: *mut c_char,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::ent_month::sift_rs_f2a_em_slot_add_row(a, slot, r, row, map, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_em_spill(
    a: *mut SiftEntityMonthAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::ent_month::spill::sift_rs_f2a_em_spill(a, err) }
}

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
        crate::f2a_cube_ffi::emit::sections::sift_rs_f2a_emit_begin_section(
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
    unsafe {
        crate::f2a_cube_ffi::emit_stream::finish::sift_emit_stream_stitch_info(st.cast(), out)
    }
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
        crate::f2a_cube_ffi::dirty::repair::sift_rs_f2a_scope_fold_node_days(
            meta.cast(),
            nd,
            excl,
            days,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_key_tables_fold(
    p: *const c_char,
    end: *const c_char,
    shape: SiftScopeShapeC,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    at_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::build_run::codec::sift_rs_f2a_key_tables_fold(
            p, end, shape, all, months, days, at_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_key_tables_put(
    buf: *mut StringInfoDataC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::build_run::codec::sift_rs_f2a_key_tables_put(
            buf, all, months, days, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_l1_encode_full(
    blk: *mut StringInfoDataC,
    d: *mut SiftScopeL1NodeC,
    refs: *const SiftScopeGranRefC,
    nrefs: u32,
    members: *const i64,
    nmembers: u32,
    raw_bloom: *const c_char,
    raw_bloom_len: u32,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    excl_all: *const SiftScopeCubeAccC,
    excl_months: *const SiftScopeMonthTableC,
    excl_days: *const SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::join_coal::sift_rs_f2a_l1_encode_full(
            blk,
            d,
            refs,
            nrefs,
            members,
            nmembers,
            raw_bloom,
            raw_bloom_len,
            all,
            months,
            days,
            excl_all,
            excl_months,
            excl_days,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_l1_encode_full_ex(
    blk: *mut StringInfoDataC,
    d: *mut SiftScopeL1NodeC,
    refs: *const SiftScopeGranRefC,
    nrefs: u32,
    members: *const i64,
    nmembers: u32,
    raw_bloom: *const c_char,
    raw_bloom_len: u32,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    excl_all: *const SiftScopeCubeAccC,
    excl_months: *const SiftScopeMonthTableC,
    excl_days: *const SiftScopeDayTableC,
    top2_min_rows: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::join_coal::sift_rs_f2a_l1_encode_full_ex(
            blk,
            d,
            refs,
            nrefs,
            members,
            nmembers,
            raw_bloom,
            raw_bloom_len,
            all,
            months,
            days,
            excl_all,
            excl_months,
            excl_days,
            top2_min_rows,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_monthmap_bucket_granules(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    bucket: *const SiftScopeMonthBucketC,
    ords: *mut u32,
    cap: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::topk::monthmap::sift_rs_f2a_scope_monthmap_bucket_granules(
            meta, r, bucket, ords, cap, n_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_monthmap_granules(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    month: i32,
    out: *mut u32,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::topk::rings::sift_rs_f2a_scope_monthmap_granules(
            meta, r, month, out, max, n_out, err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_monthmap_ngranules(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::topk::monthmap::sift_rs_f2a_scope_monthmap_ngranules(meta, r, out, err)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_monthmap_nmonths(
    meta: *const c_void,
    r: *const SiftScopeL2RootC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::topk::monthmap::sift_rs_f2a_scope_monthmap_nmonths(meta, r, out, err)
    }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_f2a_mpost_check(
    sec: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::mpost_read::sift_rs_f2a_mpost_check(sec, ok_out, err) }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_f2a_pck2_check(
    sec: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pair_ckpt::sift_rs_f2a_pck2_check(sec, ok_out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_pck2_exact(
    sec: *const c_void,
    exact_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::pair_ckpt::sift_rs_f2a_pck2_exact(sec.cast(), exact_out, err) }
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
        crate::f2a_cube_ffi::pair_ckpt::iter::sift_rs_f2a_pck2_lookup(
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
    unsafe { crate::f2a_cube_ffi::pair_ckpt::view::sift_rs_f2a_pck2_pairmap(sec.cast(), out, err) }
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
        crate::f2a_cube_ffi::dirty::repair::sift_rs_f2a_pcontrib_fold_cold_l1(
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

#[inline]
pub(crate) unsafe fn sift_f2a_plan_drops_part_local(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    p: *mut SiftKeyPlanC,
    force_local: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe {
        crate::f2a_cube_ffi::part_contrib::fold::sift_rs_f2a_plan_drops_part_local(
            old,
            spec,
            p,
            force_local,
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_put_refs(
    blk: *mut StringInfoDataC,
    refs: *const SiftScopeGranRefC,
    nrefs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::emit::sift_rs_f2a_put_refs(blk, refs, nrefs, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_ring_count(r: *const SiftScopeL2RootC, ring: u32) -> u32 {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::topk::sift_ring_count(r, ring) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_ring_start(r: *const SiftScopeL2RootC, ring: u32, wide: bool) -> u32 {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::topk::sift_ring_start(r, ring, wide) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_rings_bytes(
    r: *const SiftScopeL2RootC,
    nrings: u32,
    wide: bool,
) -> u32 {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::topk::sift_rings_bytes(r, nrings, wide) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_ensure_excl(
    b: *const c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::evict::unspill::sift_rs_f2a_sbld_ensure_excl(b, k, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_l1_materialize(
    b: *mut c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::evict::fold::sift_rs_f2a_sbld_l1_materialize(b, k, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_sbld_pcw_abort(b: *mut c_void) {
    // SAFETY: direct intra-crate call replacing C bounce-back.
    unsafe { crate::f2a_cube_ffi::part_contrib::sift_pcw_abort(b.cast()) }
}
