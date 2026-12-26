//! Live Rust replacement for `src/col/f2/cube/kept.c`.
//!
//! Kept-table spooling, loading, and cleanup for scope refresh plans.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg_core::exec::sift_host_current_mcxt;
use crate::c_host::sift_host_mem_budget_bytes;
use crate::f2::cube::abi::{
    SiftCubeKeyPlanC, SiftKeyExclC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeMonthTableC,
    SiftScopeShapeC, sift_f2a_key_tables_fold, sift_f2a_key_tables_put,
    sift_f2a_phase_visit_kept_load, sift_f2a_refresh_job_kept_info, sift_f2a_scope_free_taken,
    sift_f2a_scope_inline_pool_cap, sift_f2a_scpool_append, sift_f2a_scpool_attach_budget,
    sift_f2a_scpool_close, sift_f2a_scpool_init, sift_f2a_scpool_len, sift_f2a_scpool_read,
    sift_f2a_spec_pool_info,
};
use crate::f2::cube::cube::{
    scube_init_inner, sift_scube_free, sift_smonth_free, sift_smonth_init,
};
use crate::f2::cube::dayblock::{sift_sday_free, sift_sday_init};
use crate::f2::cube::wire::si_append;
use crate::f2::cube::{palloc, pfree, set_err};

const KEPT_TIME: u8 = 1;
const KEPT_EXCL: u8 = 2;

use crate::f2::consts::SIFT_BUDGET_MAINT_MEM;

/// C-ABI export for `sift_refresh_pool_inline`.
///
/// # Safety
/// `spec` must be a valid `SiftScopeBuildSpec` pointer.
pub unsafe extern "C" fn sift_refresh_pool_inline(spec: *const c_void) -> u64 {
    let mut pool_limit = 0u64;
    let mut pool_budget: *mut c_void = ptr::null_mut();
    // SAFETY: reads `pool_limit` and `pool_budget` from `spec`.
    unsafe { sift_f2a_spec_pool_info(spec, &mut pool_limit, &mut pool_budget) };
    if pool_limit != 0 {
        pool_limit
    } else {
        // SAFETY: queries host budget bytes and inline pool cap.
        let bytes = unsafe { sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1) } as u64;
        // SAFETY: pure math helper.
        unsafe { sift_f2a_scope_inline_pool_cap(bytes) }
    }
}

/// FFI entrypoint for `sift_refresh_kept_init`.
///
/// # Safety
/// `job` and `spec` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_refresh_kept_init(
    job: *mut c_void,
    spec: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pool_limit = 0u64;
    let mut pool_budget: *mut c_void = ptr::null_mut();
    // SAFETY: reads `pool_limit` and `pool_budget`.
    unsafe { sift_f2a_spec_pool_info(spec, &mut pool_limit, &mut pool_budget) };
    let mut kept_pool: *mut c_void = ptr::null_mut();
    let mut shape = SiftScopeShapeC::default();
    let mut plans: *mut SiftCubeKeyPlanC = ptr::null_mut();
    let mut nplans = 0u32;
    // SAFETY: gets pointer to `job->kept`.
    unsafe {
        sift_f2a_refresh_job_kept_info(job, &mut kept_pool, &mut shape, &mut plans, &mut nplans);
    }
    // SAFETY: computes inline limit and gets current memory context.
    let limit = unsafe { sift_refresh_pool_inline(spec) };
    // SAFETY: reads PG `CurrentMemoryContext`.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes pool in current context.
    crate::try_status!(unsafe { sift_f2a_scpool_init(kept_pool, mcxt, limit, err) });
    // SAFETY: attaches pool budget.
    unsafe { sift_f2a_scpool_attach_budget(kept_pool, pool_budget) };
    SiftStatus::Ok
}

/// Frees inner resources of a PG-allocated object `p` via `free_inner` and frees `p` itself.
///
/// # Safety
/// `p` must be null or a valid PG-allocated pointer compatible with `free_inner`.
pub(crate) unsafe fn free_pg_table<T>(p: *mut T, free_inner: unsafe extern "C" fn(*mut T)) {
    if !p.is_null() {
        // SAFETY: frees inner resources and PG-allocated container.
        unsafe {
            free_inner(p);
            pfree(p.cast::<c_void>());
        }
    }
}

/// C-ABI export for `sift_plan_free_kept`.
///
/// # Safety
/// `p` must be a valid `SiftCubeKeyPlanC` pointer.
pub unsafe extern "C" fn sift_plan_free_kept(p: *mut SiftCubeKeyPlanC) {
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    // SAFETY: frees kept cube, month, and day tables.
    unsafe {
        free_pg_table(pr.kept_cube, sift_scube_free);
        free_pg_table(pr.kept_months, sift_smonth_free);
        free_pg_table(pr.kept_days, sift_sday_free);
    }
    if !pr.kept_excl.is_null() {
        // SAFETY: frees excl tables and struct.
        unsafe {
            let ex = &mut *pr.kept_excl;
            sift_scube_free(&mut ex.all);
            sift_smonth_free(&mut ex.months);
            sift_sday_free(&mut ex.days);
            pfree(pr.kept_excl.cast::<c_void>());
        }
    }
    pr.kept_cube = ptr::null_mut();
    pr.kept_months = ptr::null_mut();
    pr.kept_days = ptr::null_mut();
    pr.kept_excl = ptr::null_mut();
}

/// FFI entrypoint for `sift_refresh_kept_spool`.
///
/// # Safety
/// `job` and `p` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_refresh_kept_spool(
    job: *mut c_void,
    p: *mut SiftCubeKeyPlanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    if pr.kept_cube.is_null() {
        return SiftStatus::Ok;
    }
    if pr.kept_months.is_null() != pr.kept_days.is_null() {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope refresh: kept months without days",
        );
    }
    let flags: u8 = (if !pr.kept_months.is_null() {
        KEPT_TIME
    } else {
        0
    }) | (if !pr.kept_excl.is_null() {
        KEPT_EXCL
    } else {
        0
    });

    let mut no_months = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut no_days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
    // SAFETY: initializes empty month/day tables.
    unsafe {
        sift_smonth_init(no_months.as_mut_ptr());
        sift_sday_init(no_days.as_mut_ptr());
    }
    // SAFETY: both tables are initialized.
    let no_months = unsafe { no_months.assume_init() };
    // SAFETY: day table is initialized.
    let no_days = unsafe { no_days.assume_init() };

    // SAFETY: allocates StringInfo buffer.
    let mut buf = unsafe { crate::f2::cube::stringinfo_new(1024) };

    // SAFETY: appends flags byte.
    let st = unsafe { si_append(ptr::from_mut(&mut buf).cast::<c_void>(), &[flags], err) };
    if !st.is_ok() {
        // SAFETY: frees buffer.
        unsafe { pfree(buf.data.cast::<c_void>()) };
        return st;
    }
    let mp = if !pr.kept_months.is_null() {
        pr.kept_months as *const SiftScopeMonthTableC
    } else {
        ptr::from_ref(&no_months)
    };
    let dp = if !pr.kept_days.is_null() {
        pr.kept_days as *const SiftScopeDayTableC
    } else {
        ptr::from_ref(&no_days)
    };
    // SAFETY: serializes primary kept tables.
    let st = unsafe { sift_f2a_key_tables_put(&mut buf, pr.kept_cube, mp, dp, err) };
    if !st.is_ok() {
        // SAFETY: frees buffer.
        unsafe { pfree(buf.data.cast::<c_void>()) };
        return st;
    }
    if !pr.kept_excl.is_null() {
        // SAFETY: `kept_excl` is valid; serializes excluded kept tables.
        let st = unsafe {
            let ex = &*pr.kept_excl;
            sift_f2a_key_tables_put(&mut buf, &ex.all, &ex.months, &ex.days, err)
        };
        if !st.is_ok() {
            // SAFETY: frees buffer.
            unsafe { pfree(buf.data.cast::<c_void>()) };
            return st;
        }
    }

    let mut kept_pool: *mut c_void = ptr::null_mut();
    let mut shape = SiftScopeShapeC::default();
    let mut plans: *mut SiftCubeKeyPlanC = ptr::null_mut();
    let mut nplans = 0u32;
    // SAFETY: gets `job->kept`.
    unsafe {
        sift_f2a_refresh_job_kept_info(job, &mut kept_pool, &mut shape, &mut plans, &mut nplans);
    }
    // SAFETY: reads pool length.
    pr.kept_off = unsafe { sift_f2a_scpool_len(kept_pool) };
    pr.kept_len = buf.len as u32;
    // SAFETY: appends serialized record to pool.
    let st = unsafe {
        sift_f2a_scpool_append(kept_pool, buf.data.cast::<c_void>(), buf.len as u64, err)
    };
    // SAFETY: frees StringInfo buffer.
    unsafe { pfree(buf.data.cast::<c_void>()) };
    crate::try_status!(st);
    // SAFETY: releases in-memory kept tables now spooled.
    unsafe { sift_plan_free_kept(p) };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_refresh_kept_load`.
///
/// # Safety
/// `job` and `p` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_refresh_kept_load(
    job: *const c_void,
    p: *mut SiftCubeKeyPlanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    if pr.kept_len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: records refresh phase visit counter.
    unsafe { sift_f2a_phase_visit_kept_load() };

    let mut kept_pool: *mut c_void = ptr::null_mut();
    let mut shape = SiftScopeShapeC::default();
    let mut plans: *mut SiftCubeKeyPlanC = ptr::null_mut();
    let mut nplans = 0u32;
    // SAFETY: reads `job->kept` and `job->spec.shape`.
    unsafe {
        sift_f2a_refresh_job_kept_info(
            job.cast_mut(),
            &mut kept_pool,
            &mut shape,
            &mut plans,
            &mut nplans,
        );
    }

    let klen = pr.kept_len as usize;
    // SAFETY: allocates read buffer in PG context.
    let buf = unsafe { palloc(klen, false) }.cast::<c_char>();
    // SAFETY: reads spooled record from pool.
    let st = unsafe {
        sift_f2a_scpool_read(
            kept_pool,
            pr.kept_off,
            u64::from(pr.kept_len),
            buf.cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees read buffer.
        unsafe { pfree(buf.cast::<c_void>()) };
        return st;
    }
    // SAFETY: `klen >= 1`.
    let flags = unsafe { *buf.cast::<u8>() };

    // SAFETY: allocates `kept_cube`.
    pr.kept_cube =
        unsafe { palloc(size_of::<SiftScopeCubeAccC>(), false) }.cast::<SiftScopeCubeAccC>();
    // SAFETY: initializes `kept_cube`.
    let st = unsafe { scube_init_inner(pr.kept_cube, shape, err) };
    if !st.is_ok() {
        // SAFETY: frees read buffer.
        unsafe { pfree(buf.cast::<c_void>()) };
        return st;
    }

    let mut no_months = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut no_days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
    if (flags & KEPT_TIME) != 0 {
        // SAFETY: allocates `kept_months` and `kept_days`.
        pr.kept_months = unsafe { palloc(size_of::<SiftScopeMonthTableC>(), false) }
            .cast::<SiftScopeMonthTableC>();
        // SAFETY: allocates `kept_days`.
        pr.kept_days =
            unsafe { palloc(size_of::<SiftScopeDayTableC>(), false) }.cast::<SiftScopeDayTableC>();
    }
    let mp = if !pr.kept_months.is_null() {
        pr.kept_months
    } else {
        no_months.as_mut_ptr()
    };
    let dp = if !pr.kept_days.is_null() {
        pr.kept_days
    } else {
        no_days.as_mut_ptr()
    };
    // SAFETY: initializes month and day tables.
    unsafe {
        sift_smonth_init(mp);
        sift_sday_init(dp);
    }

    // SAFETY: pointer arithmetic within `buf[0..klen]`.
    let end = unsafe { buf.add(klen) };
    let mut at: *const c_char = ptr::null();
    // SAFETY: folds primary kept tables.
    let st = unsafe {
        sift_f2a_key_tables_fold(buf.add(1), end, shape, pr.kept_cube, mp, dp, &mut at, err)
    };
    if !st.is_ok() {
        // SAFETY: frees read buffer.
        unsafe { pfree(buf.cast::<c_void>()) };
        return st;
    }

    if (flags & KEPT_EXCL) != 0 {
        // SAFETY: allocates zeroed `kept_excl`.
        pr.kept_excl = unsafe { palloc(size_of::<SiftKeyExclC>(), true) }.cast::<SiftKeyExclC>();
        // SAFETY: initializes excl tables.
        let st = unsafe {
            let ex = &mut *pr.kept_excl;
            let st = scube_init_inner(&mut ex.all, shape, err);
            if st.is_ok() {
                sift_smonth_init(&mut ex.months);
                sift_sday_init(&mut ex.days);
            }
            st
        };
        if !st.is_ok() {
            // SAFETY: frees read buffer.
            unsafe { pfree(buf.cast::<c_void>()) };
            return st;
        }
        let mut at2: *const c_char = ptr::null();
        // SAFETY: folds excl kept tables.
        let st = unsafe {
            let ex = &mut *pr.kept_excl;
            sift_f2a_key_tables_fold(
                at,
                end,
                shape,
                &mut ex.all,
                &mut ex.months,
                &mut ex.days,
                &mut at2,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees read buffer.
            unsafe { pfree(buf.cast::<c_void>()) };
            return st;
        }
        at = at2;
    }

    // SAFETY: frees read buffer.
    unsafe { pfree(buf.cast::<c_void>()) };
    if at != end {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope refresh: a damaged kept record",
        );
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_refresh_free_plans`.
///
/// # Safety
/// `job` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_refresh_free_plans(
    job: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut kept_pool: *mut c_void = ptr::null_mut();
    let mut shape = SiftScopeShapeC::default();
    let mut plans: *mut SiftCubeKeyPlanC = ptr::null_mut();
    let mut nplans = 0u32;
    // SAFETY: reads `job->kept`, `job->plans`, `job->nplans`.
    unsafe {
        sift_f2a_refresh_job_kept_info(job, &mut kept_pool, &mut shape, &mut plans, &mut nplans);
    }
    if !plans.is_null() {
        for i in 0..(nplans as usize) {
            // SAFETY: `i < nplans`.
            let p = unsafe { plans.add(i) };
            // SAFETY: frees kept tables.
            unsafe { sift_plan_free_kept(p) };
            // SAFETY: `p` is valid.
            let pr = unsafe { &mut *p };
            if !pr.patched_nodes.is_null() {
                if !pr.old.is_null() {
                    // SAFETY: `pr.old` is valid.
                    let l1_count = unsafe { (*pr.old).l1_count } as usize;
                    for j in 0..l1_count {
                        // SAFETY: `j < l1_count`.
                        let blk = unsafe { (*pr.patched_nodes.add(j)).block };
                        if !blk.is_null() {
                            // SAFETY: frees patched node block.
                            unsafe { pfree(blk.cast_mut().cast::<c_void>()) };
                        }
                    }
                }
                // SAFETY: frees patched_nodes array.
                unsafe { pfree(pr.patched_nodes.cast::<c_void>()) };
            }
            let ptrs: [*mut c_void; 6] = [
                pr.dirty_refs.cast::<c_void>(),
                pr.dirty_node.cast::<c_void>(),
                pr.drop.cast::<c_void>(),
                pr.dead_slices.cast::<c_void>(),
                pr.mask.cast::<c_void>(),
                pr.rebuilt_parts.cast::<c_void>(),
            ];
            for ptr_item in ptrs {
                if !ptr_item.is_null() {
                    // SAFETY: frees plan array.
                    unsafe { pfree(ptr_item) };
                }
            }
            // SAFETY: frees taken/slices fields of `p`.
            unsafe { sift_f2a_scope_free_taken(p) };
            if !pr.patched_pcontrib.is_null() {
                for j in 0..(pr.npatched_pcontrib as usize) {
                    // SAFETY: `j < npatched_pcontrib`.
                    let b = unsafe { (*pr.patched_pcontrib.add(j)).bytes };
                    if !b.is_null() {
                        // SAFETY: frees patched pcontrib bytes.
                        unsafe { pfree(b.cast::<c_void>()) };
                    }
                }
                // SAFETY: frees patched_pcontrib array.
                unsafe { pfree(pr.patched_pcontrib.cast::<c_void>()) };
            }
        }
        // SAFETY: frees plans array.
        unsafe { pfree(plans.cast::<c_void>()) };
    }
    // SAFETY: closes kept pool.
    unsafe { sift_f2a_scpool_close(kept_pool, false, err) }
}
