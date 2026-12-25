//! Live Rust replacement for `src/col/f2/cube/build_l1.c`.
//!
//! Encodes, flushes, folds, and resets the open level-1 node of a build key.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    KeyAccC, NodeRecC, SIFT_L1_ALL_PURE, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_IMPURE, SiftScopeL1NodeC,
    SiftScopeMonthTableC, SiftScopeShapeC, StringInfoDataC, sift_f2a_l1_encode_full_ex,
    sift_f2a_mcxt_mem_allocated, sift_f2a_sbld_append_node, sift_f2a_sbld_bump_l1_flushes,
    sift_f2a_sbld_ensure_excl, sift_f2a_sbld_l1_info, sift_f2a_sbld_l1_materialize,
    sift_f2a_scpool_append, sift_f2a_scpool_len,
};
use crate::f2a_cube_ffi::cube::{
    scube_merge_inner, sift_rs_f2a_scube_init_group, sift_rs_f2a_smonth_merge, sift_scube_clear,
    sift_scube_free, sift_smonth_clear, sift_smonth_free, sift_smonth_sort,
};
use crate::f2a_cube_ffi::dayblock::{
    sift_rs_f2a_sday_merge, sift_rs_f2a_smonth_from_days, sift_sday_clear, sift_sday_free,
};
use crate::f2a_cube_ffi::dirty::meas_only_shape;
use crate::f2a_cube_ffi::{palloc, pfree};

const SIFT_EXT_TOP2_MIN_ROWS: u32 = 128;
const SIFT_EXT_TOP2_KEY_ROWS: u64 = 4096;

#[inline]
const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= SIFT_EXT_TOP2_KEY_ROWS {
        SIFT_EXT_TOP2_MIN_ROWS
    } else {
        0
    }
}

#[inline]
unsafe fn months_cover(months: &SiftScopeMonthTableC, rows: u64) -> bool {
    let mut in_months = 0u64;
    for i in 0..(months.n as usize) {
        // SAFETY: `i < months.n`.
        in_months += unsafe { (*months.e.add(i)).cube.row_count };
    }
    in_months == rows
}

#[inline]
unsafe fn excl_acc_free(e: &mut *mut crate::f2a_cube_ffi::abi::KeyExclAccC) {
    if !(*e).is_null() {
        // SAFETY: `*e` is valid and owned.
        unsafe {
            let ex = &mut **e;
            sift_scube_free(&mut ex.all);
            sift_smonth_free(&mut ex.months);
            sift_sday_free(&mut ex.days);
            pfree((*e).cast::<c_void>());
        }
        *e = ptr::null_mut();
    }
}

struct SbldL1Info {
    shape: SiftScopeShapeC,
    time_leaf: i16,
    l1_meas_only: bool,
    l1_full_shape: bool,
    no_opt_streams: bool,
    acc_cx: *mut sift_abi::HostMemCtx,
    acc_limit: usize,
    l1pool: *mut c_void,
}

unsafe fn sbld_l1_info(b: *mut c_void) -> SbldL1Info {
    // SAFETY: POD/pointer fields initialized immediately by `sift_f2a_sbld_l1_info`.
    let mut info: SbldL1Info = unsafe { core::mem::zeroed() };
    info.time_leaf = -1;
    let SbldL1Info {
        shape,
        time_leaf,
        l1_meas_only,
        l1_full_shape,
        no_opt_streams,
        acc_cx,
        acc_limit,
        l1pool,
    } = &mut info;
    // SAFETY: reads `SiftScopeBuild` L1 fields.
    unsafe {
        sift_f2a_sbld_l1_info(
            b,
            shape,
            time_leaf,
            l1_meas_only,
            l1_full_shape,
            no_opt_streams,
            acc_cx,
            acc_limit,
            l1pool,
        );
    }
    info
}

/// FFI entrypoint for `sift_sbld_encode_l1_node`.
///
/// # Safety
/// `b`, `k`, `n`, and `blk` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_encode_l1_node(
    b: *mut c_void,
    k: *mut KeyAccC,
    n: *mut NodeRecC,
    blk: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `SiftScopeBuild` L1 fields.
    let SbldL1Info {
        shape,
        time_leaf,
        l1_meas_only,
        l1_full_shape,
        no_opt_streams,
        ..
    } = unsafe { sbld_l1_info(b) };
    let l1_shape = if l1_meas_only {
        meas_only_shape(shape)
    } else {
        shape
    };
    let roll_day_to_month = time_leaf >= 0
        && (l1_meas_only || (shape.ndims == 0 && shape.nrollups == 0 && shape.ndsets == 0));

    // SAFETY: `k`, `n`, `blk` are valid.
    let (kr, nr, blkr) = unsafe {
        ptr::write_bytes(n, 0, 1);
        let br = &mut *blk;
        br.data = palloc(1024, false).cast::<c_char>();
        br.len = 0;
        br.maxlen = 1024;
        br.cursor = 0;
        if !br.data.is_null() {
            *br.data = 0;
        }
        (&mut *k, &mut *n, br)
    };

    let has_members = !kr.members_unknown;
    let excl = !kr.l1_excl.is_null() && {
        // SAFETY: `kr.l1_excl` is non-null.
        unsafe { (*kr.l1_excl).all.row_count > 0 }
    };

    nr.d.flags = if kr.impure {
        SIFT_L1_HAS_IMPURE
    } else {
        SIFT_L1_ALL_PURE
    };
    if l1_full_shape {
        nr.d.flags |= SIFT_L1_FULL_SHAPE;
    }
    nr.d.member_lo = kr.mlo;
    nr.d.member_hi = kr.mhi;
    nr.d.member_count = kr.mcount;

    if has_members && kr.nmembers > 0 {
        // SAFETY: `kr.members` has `kr.nmembers` entries.
        kr.nmembers = unsafe { crate::f2a_cube_ffi::sort_dedup_i64(kr.members, kr.nmembers) };
    }
    // SAFETY: materializes buffered rows.
    crate::try_status!(unsafe { sift_f2a_sbld_l1_materialize(b, k, err) });
    if roll_day_to_month && kr.l1_days.n > 0 {
        // SAFETY: rolls days up into months.
        crate::try_status!(unsafe {
            sift_rs_f2a_smonth_from_days(&mut kr.l1_months, l1_shape, &kr.l1_days, err)
        });
    }
    if excl && l1_meas_only {
        // SAFETY: `kr.l1_excl` is non-null.
        let ex = unsafe { &mut *kr.l1_excl };
        if ex.days.n > 0 {
            // SAFETY: rolls excl days up into excl months.
            crate::try_status!(unsafe {
                sift_rs_f2a_smonth_from_days(&mut ex.months, l1_shape, &ex.days, err)
            });
        }
    }
    // SAFETY: sorts `l1_months`.
    unsafe { sift_smonth_sort(&kr.l1_months) };

    let (ex_all, ex_mo, ex_day) = if excl {
        // SAFETY: `kr.l1_excl` is non-null.
        let ex = unsafe { &*kr.l1_excl };
        (
            ptr::from_ref(&ex.all),
            ptr::from_ref(&ex.months),
            ptr::from_ref(&ex.days),
        )
    } else {
        (ptr::null(), ptr::null(), ptr::null())
    };
    let top2_min = if no_opt_streams {
        2u32
    } else {
        ext_top2_key_min(kr.l1_all.row_count)
    };
    // SAFETY: encodes full L1 node block.
    crate::try_status!(unsafe {
        sift_f2a_l1_encode_full_ex(
            blkr,
            &mut nr.d,
            kr.refs.as_ptr(),
            u32::from(kr.nrefs),
            if has_members { kr.members } else { ptr::null() },
            if has_members { kr.nmembers } else { 0 },
            ptr::null(),
            0,
            &kr.l1_all,
            &kr.l1_months,
            &kr.l1_days,
            ex_all,
            ex_mo,
            ex_day,
            top2_min,
            err,
        )
    });
    // SAFETY: checks whether months cover all rows.
    if time_leaf >= 0 && !unsafe { months_cover(&kr.l1_months, nr.d.row_count) } {
        kr.has_null_time = true;
    }
    nr.block_len = blkr.len as u32;
    nr.pm_ord = kr.ord;
    nr.first_arrival = kr.first_arrival;
    nr.part_id = kr.open_part_id;
    nr.part_gen = kr.open_part_gen;
    // SAFETY: bumps `b->stats.l1_flushes`.
    unsafe { sift_f2a_sbld_bump_l1_flushes(b) };
    kr.member_total += u64::from(nr.d.member_count);
    SiftStatus::Ok
}

/// C-ABI export for `sift_sbld_release_open_l1`.
///
/// # Safety
/// `k` must be valid.
pub unsafe extern "C" fn sift_sbld_release_open_l1(k: *mut KeyAccC) {
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    // SAFETY: frees all open L1 structures.
    unsafe {
        sift_scube_free(&mut kr.l1_all);
        sift_smonth_free(&mut kr.l1_months);
        sift_sday_free(&mut kr.l1_days);
        excl_acc_free(&mut kr.l1_excl);
        pfree(kr.l1_rows.data.cast::<c_void>());
        ptr::write_bytes(&mut kr.l1_rows, 0, 1);
        pfree(kr.members.cast::<c_void>());
    }
    kr.members = ptr::null_mut();
    kr.nmembers = 0;
    kr.capmembers = 0;
    kr.nrefs = 0;
}

unsafe fn open_node_reset(
    kr: &mut KeyAccC,
    l1_shape: SiftScopeShapeC,
    release: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    kr.first_arrival = kr.narrivals;
    kr.nrefs = 0;
    kr.impure = false;
    kr.mcount = 0;
    kr.nmembers = 0;
    kr.members_unknown = false;
    if !release {
        // SAFETY: clears reusable open L1 accumulators.
        unsafe {
            sift_scube_clear(&mut kr.l1_all);
            sift_smonth_clear(&mut kr.l1_months);
            sift_sday_clear(&mut kr.l1_days);
        }
        kr.l1_rows.len = 0;
        if !kr.l1_excl.is_null() {
            // SAFETY: clears reusable excl accumulators.
            unsafe {
                let ex = &mut *kr.l1_excl;
                sift_scube_clear(&mut ex.all);
                sift_smonth_clear(&mut ex.months);
                sift_sday_clear(&mut ex.days);
            }
        }
        return SiftStatus::Ok;
    }
    // SAFETY: releases open L1 arrays and re-initializes `l1_all`.
    unsafe {
        sift_sbld_release_open_l1(kr);
        sift_rs_f2a_scube_init_group(&mut kr.l1_all, l1_shape, err)
    }
}

/// FFI entrypoint for `sift_sbld_fold_l1_to_l2`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_fold_l1_to_l2(
    b: *mut c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `SiftScopeBuild` L1 fields.
    let SbldL1Info {
        shape,
        l1_meas_only,
        ..
    } = unsafe { sbld_l1_info(b) };
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    let excl = !kr.l1_excl.is_null() && {
        // SAFETY: `kr.l1_excl` is non-null.
        unsafe { (*kr.l1_excl).all.row_count > 0 }
    };
    if excl {
        // SAFETY: ensures `kr.excl` exists.
        crate::try_status!(unsafe { sift_f2a_sbld_ensure_excl(b, k, err) });
    }
    if !l1_meas_only {
        // SAFETY: merges `l1_all` into `l2_all`.
        crate::try_status!(unsafe {
            scube_merge_inner(&mut kr.l2_all, &kr.l1_all, ptr::null(), err)
        });
        if excl {
            // SAFETY: merges excl all cubes.
            crate::try_status!(unsafe {
                scube_merge_inner(&mut (*kr.excl).all, &(*kr.l1_excl).all, ptr::null(), err)
            });
        }
    }
    if kr.l2_from_l1 {
        return SiftStatus::Ok;
    }
    if !l1_meas_only {
        // SAFETY: merges `l1_months` into `l2_months`.
        crate::try_status!(unsafe {
            sift_rs_f2a_smonth_merge(&mut kr.l2_months, shape, &kr.l1_months, ptr::null(), err)
        });
    }
    // SAFETY: merges `l1_days` into `l2_days`.
    crate::try_status!(unsafe {
        sift_rs_f2a_sday_merge(&mut kr.l2_days, shape, &kr.l1_days, ptr::null(), err)
    });
    if excl {
        if !l1_meas_only {
            // SAFETY: merges excl months.
            crate::try_status!(unsafe {
                sift_rs_f2a_smonth_merge(
                    &mut (*kr.excl).months,
                    shape,
                    &(*kr.l1_excl).months,
                    ptr::null(),
                    err,
                )
            });
        }
        // SAFETY: merges excl days.
        return unsafe {
            sift_rs_f2a_sday_merge(
                &mut (*kr.excl).days,
                shape,
                &(*kr.l1_excl).days,
                ptr::null(),
                err,
            )
        };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_flush_l1`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_flush_l1(
    b: *mut c_void,
    k: *mut KeyAccC,
    release: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    if kr.nrefs == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: reads `SiftScopeBuild` L1 fields.
    let SbldL1Info {
        shape,
        l1_meas_only,
        acc_cx,
        acc_limit,
        l1pool,
        ..
    } = unsafe { sbld_l1_info(b) };
    let l1_shape = if l1_meas_only {
        meas_only_shape(shape)
    } else {
        shape
    };

    let mut n = NodeRecC {
        d: SiftScopeL1NodeC::default(),
        pm_ord: 0,
        block_len: 0,
        block_off: 0,
        first_arrival: 0,
        pad: 0,
        part_id: 0,
        part_gen: 0,
    };
    let mut blk = StringInfoDataC::default();
    // SAFETY: encodes open L1 node.
    let st = unsafe { sift_rs_f2a_sbld_encode_l1_node(b, k, &mut n, &mut blk, err) };
    if !st.is_ok() {
        // SAFETY: frees `blk.data` if allocated.
        unsafe { pfree(blk.data.cast::<c_void>()) };
        return st;
    }
    // SAFETY: folds open L1 into L2.
    let st = unsafe { sift_rs_f2a_sbld_fold_l1_to_l2(b, k, err) };
    if !st.is_ok() {
        // SAFETY: frees `blk.data`.
        unsafe { pfree(blk.data.cast::<c_void>()) };
        return st;
    }
    // SAFETY: checks allocated bytes in `acc_cx`.
    let allocd = unsafe { sift_f2a_mcxt_mem_allocated(acc_cx, true) };
    // SAFETY: resets open node accumulators.
    let st = unsafe { open_node_reset(kr, l1_shape, release || allocd > acc_limit / 2, err) };
    if !st.is_ok() {
        // SAFETY: frees `blk.data`.
        unsafe { pfree(blk.data.cast::<c_void>()) };
        return st;
    }
    // SAFETY: appends encoded block to `l1pool`.
    n.block_off = unsafe { sift_f2a_scpool_len(l1pool) };
    // SAFETY: appends bytes to `l1pool`.
    let st =
        unsafe { sift_f2a_scpool_append(l1pool, blk.data.cast::<c_void>(), blk.len as u64, err) };
    // SAFETY: frees `blk.data`.
    unsafe { pfree(blk.data.cast::<c_void>()) };
    crate::try_status!(st);
    let _ = size_of::<NodeRecC>();
    // SAFETY: appends `n` to `b->nodes`.
    unsafe { sift_f2a_sbld_append_node(b, &n, err) }
}
