//! Live Rust replacement for `src/col/f2/cube/delta.c` (plus `inspect.c` helpers).
//!
//! Live summary cube reads under deletion vectors, surgical granule replacement,
//! L1 node fallback, live months merge, pair-edit patching, and member dedupe.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_L1_REL_OFF, SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN, SIFT_SCOPE_DELTA_GRAN_MAX,
    SIFT_SCOPE_DELTA_GRAN_PCT, SIFT_SCOPE_DELTA_NODE_MAX, SIFT_SCOPE_DELTA_ROOT_MAX,
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PATCH_MEMBERS, SIFT_SCOPE_PURE_GRANULE,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NULL_FILTERED, SIFT_SUB_BOUNDS,
    SIFT_SUB_DSETS, SIFT_SUB_FLOAT, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDayTableC,
    SiftScopeDeltaStatsC, SiftScopeDictMapC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeMonthTableC, SiftScopeNeedMaskC,
    SiftScopeQueryNeedsC, SiftScopeRowsFullC, SiftScopeShapeC, SiftScopeSpanC, sift_f2a_bytes_view,
    sift_f2a_derived_classify_leaf_full, sift_f2a_ent_added_cube, sift_f2a_ent_added_months,
    sift_f2a_ent_any_dirty, sift_f2a_ent_dead_count, sift_f2a_ent_dead_rows,
    sift_f2a_ent_gone_cube, sift_f2a_ent_granule_cube, sift_f2a_ent_granule_rows,
    sift_f2a_ent_member_cubes, sift_f2a_ent_owns, sift_f2a_ent_part_dirty,
    sift_f2a_scope_excl_cube_mask, sift_f2a_scope_key_cube_mask, sift_f2a_scope_node_cube_needs,
    sift_f2a_scope_slice_cube_needs,
};
use crate::f2a_cube_ffi::cube::{
    scope_month_of, scube_add_row_inner, scube_init_inner, scube_merge_inner,
    sift_rs_f2a_scube_sub_tracked, sift_scube_copy, sift_scube_free, sift_smonth_find,
    sift_smonth_free,
};
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_l1_excl_read, sift_rs_f2a_scube_merge_leaves, sift_scope_month_end,
    sift_scope_month_start, sift_sday_free,
};
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_gidx_part, sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_l1_base,
    sift_rs_f2a_scope_node_has_member, sift_rs_f2a_scope_root_ordinal,
};
use crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_months;
use crate::f2a_cube_ffi::topk::{
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_granules,
    sift_rs_f2a_scope_monthmap_nmonths,
};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};

const SIFT_COV_DIRECT: u32 = 0;
const SIFT_COV_REFOLD: u32 = 2;

const SIFT_GONE_NONE: u32 = 0;
const SIFT_GONE_ROWS: u32 = 1;
const SIFT_GONE_ABORT: u32 = 3;

const SIFT_PATCH_OK: u32 = 0;
const SIFT_PATCH_RESCAN: u32 = 1;

#[derive(Copy, Clone, Eq, PartialEq)]
enum RowMode {
    Dead,
    Live,
    All,
}

#[inline]
pub(crate) const fn need_all_mask() -> SiftScopeNeedMaskC {
    SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC {
            w: [u64::MAX, u64::MAX],
        },
        dim_mask: u32::MAX,
        map_mask: SiftMeasMaskC {
            w: [u64::MAX, u64::MAX],
        },
        rollup_mask: u16::MAX,
        dset_mask: u8::MAX,
        distinct: true,
        dim_bins: true,
    }
}

#[inline]
pub(crate) fn query_need_mask(q: &SiftScopeQueryNeedsC) -> SiftScopeNeedMaskC {
    let mut n = if q.has_need { q.need } else { need_all_mask() };
    if !q.distinct {
        n.distinct = false;
        n.dset_mask = 0;
    } else if n.dset_mask == 0 {
        n.dset_mask = u8::MAX;
    }
    if !q.dim_bins {
        n.dim_bins = false;
    }
    n
}

unsafe fn read_slice_cube_opt(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    q: &SiftScopeQueryNeedsC,
    err: *mut SiftErrBuf,
) -> Result<Option<SiftScopeCubeAccC>, SiftStatus> {
    // SAFETY: `sift_f2a_scope_slice_cube_needs` initializes `out` when `*ok` is true.
    unsafe {
        crate::f2a_cube_ffi::read_init_opt(|out, ok| {
            // SAFETY: reads L0 slice cube.
            sift_f2a_scope_slice_cube_needs(m, slice_id, q.distinct, q.dim_bins, out, ok, err)
        })
    }
}

#[inline]
fn l1_can_serve(m: &SiftScopeMetaC, q: *const SiftScopeQueryNeedsC) -> bool {
    if (m.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 {
        return true;
    }
    if q.is_null() {
        return false;
    }
    // SAFETY: `q` is non-null.
    let qr = unsafe { &*q };
    !qr.distinct && qr.has_need && qr.need.dim_mask == 0
}

#[inline]
pub(crate) fn span_month(month: i32) -> SiftScopeSpanC {
    if month == SIFT_SCOPE_NO_MONTH {
        SiftScopeSpanC {
            all: true,
            hi_open: true,
            lo: i64::MIN,
            hi: 0,
        }
    } else {
        let end = sift_scope_month_end(month);
        SiftScopeSpanC {
            all: false,
            hi_open: end == i64::MAX,
            lo: sift_scope_month_start(month),
            hi: end,
        }
    }
}

#[inline]
fn sub_ok(mask: u32, q: &SiftScopeQueryNeedsC) -> bool {
    !((q.minmax && (mask & SIFT_SUB_BOUNDS) != 0)
        || (q.distinct && (mask & SIFT_SUB_DSETS) != 0)
        || (mask & SIFT_SUB_FLOAT) != 0)
}

#[inline]
fn heavy_granule(ndead: u32, nrows: u32) -> bool {
    ndead > SIFT_SCOPE_DELTA_GRAN_MAX
        || u64::from(ndead) * 100 > u64::from(nrows) * SIFT_SCOPE_DELTA_GRAN_PCT
}

#[inline]
fn ref_sliced(id: u32) -> bool {
    id < SIFT_SCOPE_INLINE_SCAN
}

#[inline]
fn meta_slot_cut(m: &SiftScopeMetaC) -> *const [f64; 2] {
    // `SiftScopeMapMeasures.slot_cut` is at the end of `map_meas` (offset 13320 - 128*16 = 11272 bytes).
    // Wait: compute via byte offset of `slot_cut` inside `map_meas` using pointer arithmetic from `m`.
    // Better: use `sift_f2a_meta_overlay_info` which already returns `m->map_meas.slot_cut` safely!
    let mut flags = 0u32;
    let mut sc: *const [f64; 2] = ptr::null();
    // SAFETY: reads `m->map_meas.slot_cut`.
    unsafe {
        crate::f2a_cube_ffi::abi::sift_f2a_meta_overlay_info(
            ptr::from_ref(m).cast::<c_void>(),
            &mut flags,
            &mut sc,
        );
    }
    sc
}

unsafe fn fold_gran_cube(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `dst` is valid.
    let dsh = unsafe { (*dst).shape };
    if dsh.ndims == 0 && dsh.nrollups == 0 && dsh.ndsets == 0 {
        // SAFETY: merges leaf measures only.
        unsafe { sift_rs_f2a_scube_merge_leaves(dst, src, err) }
    } else {
        // SAFETY: merges full cube.
        unsafe { scube_merge_inner(dst, src, map, err) }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn rows_cube(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    mode: RowMode,
    shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    let month = q.month;
    let impure = gref.slice_id != SIFT_SCOPE_PURE_GRANULE;

    let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    // SAFETY: initializes `rows`.
    let rows = unsafe {
        let p = rows.as_mut_ptr();
        (*p).want_filter = (mr.hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0
            && !q.unfiltered_excl;
        (*p).has_need = q.has_need;
        (*p).need = q.need;
        rows.assume_init_mut()
    };
    let mut dead: *const u8 = ptr::null();
    let mut map: *const SiftScopeDictMapC = ptr::null();
    crate::try_status!(if mode == RowMode::Dead {
        // SAFETY: fetches dead rows via `SIFT_HOST_TRY`.
        unsafe { sift_f2a_ent_dead_rows(e, gref.global_granule_idx, rows, &mut map, err) }
    } else {
        // SAFETY: fetches granule rows via `SIFT_HOST_TRY`.
        unsafe {
            sift_f2a_ent_granule_rows(e, gref.global_granule_idx, rows, &mut dead, &mut map, err)
        }
    });
    // SAFETY: initializes `out`.
    crate::try_status!(unsafe { scube_init_inner(out, shape, err) });
    let slot_cut = meta_slot_cut(mr);
    let rb = rows.as_rows();
    for i in 0..rb.n {
        let idx = i as usize;
        if !rb.excluded.is_null() {
            // SAFETY: `idx < rb.n`.
            if unsafe { *rb.excluded.add(idx) } != 0 {
                continue;
            }
        }
        if mode == RowMode::Live && !dead.is_null() {
            // SAFETY: `idx < rb.n`.
            if unsafe { *dead.add(idx) } != 0 {
                continue;
            }
        }
        if month != SIFT_SCOPE_NO_MONTH {
            if rb.time.is_null() {
                continue;
            }
            if !rb.time_null.is_null() {
                // SAFETY: `idx < rb.n`.
                if unsafe { *rb.time_null.add(idx) } != 0 {
                    continue;
                }
            }
            // SAFETY: `idx < rb.n`.
            if scope_month_of(unsafe { *rb.time.add(idx) }) != month {
                continue;
            }
        }
        if impure {
            if !rb.member_null.is_null() {
                // SAFETY: `idx < rb.n`.
                if unsafe { *rb.member_null.add(idx) } != 0 {
                    continue;
                }
            }
            // SAFETY: `idx < rb.n`.
            let mem = unsafe { *rb.member.add(idx) };
            let mut owns = false;
            // SAFETY: checks ownership via `SIFT_HOST_TRY`.
            let st = unsafe { sift_f2a_ent_owns(e, mem, r.scope_key, &mut owns, err) };
            if !st.is_ok() {
                // SAFETY: frees partially built cube on error.
                unsafe { sift_scube_free(out) };
                return st;
            }
            if !owns {
                continue;
            }
        }
        // SAFETY: folds row `i` into `out`.
        let st = unsafe { scube_add_row_inner(out, rb, i, map, slot_cut, err) };
        if !st.is_ok() {
            // SAFETY: frees partially built cube on error.
            unsafe { sift_scube_free(out) };
            return st;
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_cube_take_out`.
///
/// # Safety
/// `acc`, `sub`, `q`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_cube_take_out(
    acc: *mut SiftScopeCubeAccC,
    sub: *const SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `q` is valid.
    let qr = unsafe { &*q };
    let need = query_need_mask(qr);
    let mut loss = crate::f2a_cube_ffi::abi::SiftScopeSubLossC::default();
    let mut mask = 0u32;
    // SAFETY: subtracts `sub` from `acc`.
    crate::try_status!(unsafe {
        sift_rs_f2a_scube_sub_tracked(acc, sub, need, &mut loss, &mut mask, err)
    });
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = sub_ok(mask, qr) };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn granule_gross(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let month = q.month;
    if gref.slice_id == SIFT_SCOPE_PURE_GRANULE {
        // SAFETY: initializes `out`.
        crate::try_status!(unsafe { scube_init_inner(out, shape, err) });
        let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let mut map: *const SiftScopeDictMapC = ptr::null();
        let mut ok = false;
        // SAFETY: queries granule pre-aggregate cube.
        let st = unsafe {
            sift_f2a_ent_granule_cube(
                e,
                gref.global_granule_idx,
                month,
                c.as_mut_ptr(),
                &mut map,
                &mut ok,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees `out`.
            unsafe { sift_scube_free(out) };
            return st;
        }
        if ok {
            // SAFETY: merges `c` into `out` and frees `c`.
            let st = unsafe { fold_gran_cube(out, c.as_ptr(), map, err) };
            // SAFETY: frees `c`.
            unsafe { sift_scube_free(c.as_mut_ptr()) };
            if !st.is_ok() {
                // SAFETY: frees `out`.
                unsafe { sift_scube_free(out) };
                return st;
            }
        }
        return SiftStatus::Ok;
    }
    if month == SIFT_SCOPE_NO_MONTH && ref_sliced(gref.slice_id) && !q.unfiltered_excl {
        // SAFETY: reads L0 slice cube.
        let slice_opt = match unsafe { read_slice_cube_opt(m, gref.slice_id, q, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if let Some(mut c) = slice_opt {
            let csh = c.shape;
            if shape.ndims == 0
                && shape.nrollups == 0
                && shape.ndsets == 0
                && (csh.ndims > 0 || csh.nrollups > 0 || csh.ndsets > 0)
            {
                // SAFETY: projects to leaf-only shape.
                let st = unsafe { scube_init_inner(out, shape, err) };
                if !st.is_ok() {
                    // SAFETY: frees `c`.
                    unsafe { sift_scube_free(&mut c) };
                    return st;
                }
                // SAFETY: merges leaves.
                let st = unsafe { sift_rs_f2a_scube_merge_leaves(out, &c, err) };
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(&mut c) };
                return st;
            }
            // SAFETY: moves `c` into `out`.
            unsafe { *out = c };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: falls back to scanning all rows.
    unsafe { rows_cube(m, r, gref, q, e, RowMode::All, shape, out, err) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn replace_granule(
    acc: *mut SiftScopeCubeAccC,
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    st_out: &mut SiftScopeDeltaStatsC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `acc` is valid.
    let shape = unsafe { (*acc).shape };
    let mut gross = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut live = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: reads granule gross cube.
    let st = unsafe { granule_gross(m, r, gref, q, e, shape, gross.as_mut_ptr(), err) };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: reads granule live rows.
    let st = unsafe {
        rows_cube(
            m,
            r,
            gref,
            q,
            e,
            RowMode::Live,
            shape,
            live.as_mut_ptr(),
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees `gross`.
        unsafe { sift_scube_free(gross.as_mut_ptr()) };
        return Err(st);
    }
    let mut work = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: copies `acc` into `work` so failure leaves `acc` intact (atomic delta fold).
    unsafe { sift_scube_copy(work.as_mut_ptr(), acc) };

    // Apply negative (gross), then positive (live) onto `work`, matching `sift_delta_fold`.
    let mut ok = false;
    // SAFETY: subtracts `gross` from `work`.
    let st = unsafe {
        sift_rs_f2a_scope_cube_take_out(work.as_mut_ptr(), gross.as_ptr(), q, &mut ok, err)
    };
    if !st.is_ok() {
        // SAFETY: frees temporaries.
        unsafe {
            sift_scube_free(work.as_mut_ptr());
            sift_scube_free(gross.as_mut_ptr());
            sift_scube_free(live.as_mut_ptr());
        }
        return Err(st);
    }
    if ok {
        // SAFETY: merges `live` into `work`.
        let st = unsafe { scube_merge_inner(work.as_mut_ptr(), live.as_ptr(), ptr::null(), err) };
        if !st.is_ok() {
            // SAFETY: frees temporaries.
            unsafe {
                sift_scube_free(work.as_mut_ptr());
                sift_scube_free(gross.as_mut_ptr());
                sift_scube_free(live.as_mut_ptr());
            }
            return Err(st);
        }
        // SAFETY: commits `work` into `acc` and frees old `acc`.
        unsafe {
            sift_scube_free(acc);
            *acc = work.assume_init();
        }
    } else {
        // SAFETY: discards `work`, keeping original `acc`.
        unsafe { sift_scube_free(work.as_mut_ptr()) };
    }
    // SAFETY: frees `gross` and `live`.
    unsafe {
        sift_scube_free(gross.as_mut_ptr());
        sift_scube_free(live.as_mut_ptr());
    }
    st_out.surgical += 1;
    Ok(ok)
}

#[allow(clippy::too_many_arguments)]
unsafe fn apply_dead(
    acc: *mut SiftScopeCubeAccC,
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    ndead: u32,
    nrows: u32,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    st_out: &mut SiftScopeDeltaStatsC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: pure classification helper.
    let cov = unsafe {
        sift_f2a_derived_classify_leaf_full(
            true,
            true,
            ndead > 0,
            true,
            !heavy_granule(ndead, nrows),
        )
    };
    if cov == SIFT_COV_DIRECT {
        return Ok(true);
    }
    if cov == SIFT_COV_REFOLD {
        // SAFETY: surgically replaces granule.
        return unsafe { replace_granule(acc, m, r, gref, q, e, st_out, err) };
    }
    // SAFETY: `acc` is valid.
    let shape = unsafe { (*acc).shape };
    let mut dead = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: reads dead rows into `dead`.
    let st = unsafe {
        rows_cube(
            m,
            r,
            gref,
            q,
            e,
            RowMode::Dead,
            shape,
            dead.as_mut_ptr(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: `dead` is initialized.
    let dead_rc = unsafe { (*dead.as_ptr()).row_count };
    let mut ok = true;
    if dead_rc > 0 {
        // SAFETY: subtracts dead rows from `acc`.
        let st = unsafe { sift_rs_f2a_scope_cube_take_out(acc, dead.as_ptr(), q, &mut ok, err) };
        if !st.is_ok() {
            // SAFETY: frees `dead`.
            unsafe { sift_scube_free(dead.as_mut_ptr()) };
            return Err(st);
        }
    }
    // SAFETY: frees `dead`.
    unsafe { sift_scube_free(dead.as_mut_ptr()) };
    st_out.subtracted += 1;
    Ok(ok)
}

#[allow(clippy::too_many_arguments)]
unsafe fn granule_contribution(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    ndead: u32,
    q: &SiftScopeQueryNeedsC,
    e: *const c_void,
    shape: SiftScopeShapeC,
    acc: *mut SiftScopeCubeAccC,
    st_out: &mut SiftScopeDeltaStatsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let month = q.month;
    let pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
    if ndead == 0 && pure {
        let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let mut map: *const SiftScopeDictMapC = ptr::null();
        let mut ok = false;
        let mut has_cb = false;
        // SAFETY: tries granule pre-aggregate cube.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::abi::sift_f2a_ent_granule_cube_opt(
                e,
                gref.global_granule_idx,
                month,
                c.as_mut_ptr(),
                &mut map,
                &mut has_cb,
                &mut ok,
                err,
            )
        });
        if has_cb {
            if ok {
                // SAFETY: folds granule cube into `acc`.
                let st = unsafe { fold_gran_cube(acc, c.as_ptr(), map, err) };
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(c.as_mut_ptr()) };
                return st;
            }
            return SiftStatus::Ok;
        }
    }
    if ndead == 0 && ref_sliced(gref.slice_id) && !q.unfiltered_excl {
        // SAFETY: reads L0 slice cube.
        let slice_opt = match unsafe { read_slice_cube_opt(m, gref.slice_id, q, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if let Some(mut c) = slice_opt {
            if month == SIFT_SCOPE_NO_MONTH {
                // SAFETY: folds slice cube.
                let st = unsafe { fold_gran_cube(acc, &c, ptr::null(), err) };
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(&mut c) };
                return st;
            }
            if !c.has_time {
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(&mut c) };
                return SiftStatus::Ok;
            }
            let lo_m = scope_month_of(c.time_min);
            let hi_m = scope_month_of(c.time_max);
            if hi_m < month || lo_m > month {
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(&mut c) };
                return SiftStatus::Ok;
            }
            if lo_m == month
                && hi_m == month
                && (r.flags & SIFT_L2_NULL_TIME_KNOWN) != 0
                && (r.flags & SIFT_L2_HAS_NULL_TIME) == 0
            {
                // SAFETY: folds single-month slice cube.
                let st = unsafe { fold_gran_cube(acc, &c, ptr::null(), err) };
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(&mut c) };
                return st;
            }
            // SAFETY: frees `c`.
            unsafe { sift_scube_free(&mut c) };
        }
    }
    let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: scans live rows.
    crate::try_status!(unsafe {
        rows_cube(m, r, gref, q, e, RowMode::Live, shape, c.as_mut_ptr(), err)
    });
    st_out.granule_scans += 1;
    // SAFETY: merges into `acc` and frees `c`.
    let st = unsafe { scube_merge_inner(acc, c.as_ptr(), ptr::null(), err) };
    // SAFETY: frees `c`.
    unsafe { sift_scube_free(c.as_mut_ptr()) };
    st
}

pub(crate) mod live;
pub(crate) mod patch;

pub use live::*;
pub use patch::*;
