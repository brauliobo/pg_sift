use crate::c::sift_host_mem_budget_bytes;
use crate::f2::cube::abi::{
    SiftCubeKeyPlanC, SiftKeyExclC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeMonthTableC,
    sift_f2a_key_tables_fold, sift_f2a_key_tables_put, sift_f2a_phase_visit_kept_load,
    sift_f2a_scope_free_taken, sift_f2a_scope_inline_pool_cap, sift_f2a_scpool_append,
    sift_f2a_scpool_attach_budget, sift_f2a_scpool_close, sift_f2a_scpool_init,
    sift_f2a_scpool_len, sift_f2a_spec_pool_info,
};
use crate::f2::cube::cube::{
    scube_init_inner, sift_scube_free, sift_smonth_free, sift_smonth_init,
};
use crate::f2::cube::dayblock::{sift_sday_free, sift_sday_init};
use crate::f2::cube::wire::si_append;
use crate::f2::cube::{palloc, pfree, set_err};
use crate::host::sift_host_current_mcxt;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::zero::FromZeros;
const KEPT_TIME: u8 = 1;
const KEPT_EXCL: u8 = 2;
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
pub unsafe fn sift_refresh_pool_inline(spec: &crate::cube::abi::SiftScopeBuildSpecC) -> u64 {
    let mut pool_limit = 0u64;
    let mut pool_budget = ptr::null_mut();
    sift_f2a_spec_pool_info(spec, &mut pool_limit, &mut pool_budget);
    if pool_limit != 0 {
        pool_limit
    } else {
        let bytes = unsafe { sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 8, 1) } as u64;
        sift_f2a_scope_inline_pool_cap(bytes)
    }
}
pub unsafe fn sift_rs_f2a_refresh_kept_init(
    job: *mut crate::cube::abi::RustRefreshJob,
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut pool_limit = 0u64;
        let mut pool_budget = ptr::null_mut();
        sift_f2a_spec_pool_info(spec, &mut pool_limit, &mut pool_budget);
        let job = job;
        let kept_pool = (&raw mut (*job).kept).cast();
        let limit = sift_refresh_pool_inline(spec);
        let mcxt = sift_host_current_mcxt();
        sift_f2a_scpool_init(kept_pool, mcxt, limit)?;
        sift_f2a_scpool_attach_budget(kept_pool.cast(), pool_budget);
        Ok(())
    }
}
pub(crate) unsafe fn free_pg_table<T>(p: *mut T, free_inner: unsafe extern "C" fn(*mut T)) {
    if !p.is_null() {
        unsafe {
            free_inner(p);
            pfree(p);
        }
    }
}
pub unsafe fn sift_plan_free_kept(p: *mut SiftCubeKeyPlanC) {
    unsafe {
        let pr = &mut *p;
        free_pg_table(pr.kept_cube, sift_scube_free);
        free_pg_table(pr.kept_months, sift_smonth_free);
        free_pg_table(pr.kept_days, sift_sday_free);
        if !pr.kept_excl.is_null() {
            let ex = &mut *pr.kept_excl;
            sift_scube_free(&mut ex.all);
            sift_smonth_free(&mut ex.months);
            sift_sday_free(&mut ex.days);
            pfree(pr.kept_excl);
        }
        pr.kept_cube = ptr::null_mut();
        pr.kept_months = ptr::null_mut();
        pr.kept_days = ptr::null_mut();
        pr.kept_excl = ptr::null_mut();
    }
}
pub unsafe fn sift_rs_f2a_refresh_kept_spool(
    job: *mut crate::cube::abi::RustRefreshJob,
    p: *mut SiftCubeKeyPlanC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let pr = &mut *p;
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
        let mut no_months: SiftScopeMonthTableC = FromZeros::new_zeroed();
        let mut no_days: SiftScopeDayTableC = FromZeros::new_zeroed();
        sift_smonth_init(&raw mut no_months);
        sift_sday_init(&raw mut no_days);
        let mut buf = crate::f2::cube::stringinfo_new(1024);
        let st = si_append(ptr::from_mut(&mut buf).cast(), &[flags], err);
        if !st.is_ok() {
            pfree(buf.data);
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
        let st = crate::status_of(err, sift_f2a_key_tables_put(&mut buf, pr.kept_cube, mp, dp));
        if !st.is_ok() {
            pfree(buf.data);
            return st;
        }
        if !pr.kept_excl.is_null() {
            let st = {
                let ex = &*pr.kept_excl;
                crate::status_of(
                    err,
                    sift_f2a_key_tables_put(&mut buf, &ex.all, &ex.months, &ex.days),
                )
            };
            if !st.is_ok() {
                pfree(buf.data);
                return st;
            }
        }
        let job = job;
        let kept_pool = (&raw mut (*job).kept).cast::<u8>();
        pr.kept_off = sift_f2a_scpool_len(kept_pool.cast());
        pr.kept_len = buf.len as u32;
        let st = crate::status_of(
            err,
            sift_f2a_scpool_append(kept_pool.cast(), buf.data.cast(), buf.len as u64),
        );
        pfree(buf.data);
        crate::try_status!(st);
        sift_plan_free_kept(p);
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_refresh_kept_load(
    job: *const crate::cube::abi::RustRefreshJob,
    pr: &mut SiftCubeKeyPlanC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if pr.kept_len == 0 {
            return SiftStatus::Ok;
        }
        sift_f2a_phase_visit_kept_load();
        let job = job;
        let kept_pool: *mut c_void = (&raw const (*job).kept).cast_mut().cast();
        let shape = (*job).spec.shape;
        let klen = pr.kept_len as usize;
        let buf = palloc(klen, false).cast::<c_char>();
        let st = crate::status_of(
            err,
            crate::f2::cube::pool::sort::sift_rs_f2a_scpool_read(
                kept_pool.cast(),
                pr.kept_off,
                u64::from(pr.kept_len),
                buf.cast(),
            ),
        );
        if !st.is_ok() {
            pfree(buf);
            return st;
        }
        let flags = *buf.cast::<u8>();
        pr.kept_cube = palloc(size_of::<SiftScopeCubeAccC>(), false).cast::<SiftScopeCubeAccC>();
        let st = crate::status_of(err, scube_init_inner(pr.kept_cube, shape));
        if !st.is_ok() {
            pfree(buf);
            return st;
        }
        let mut no_months = SiftScopeMonthTableC::default();
        let mut no_days = SiftScopeDayTableC::default();
        if (flags & KEPT_TIME) != 0 {
            pr.kept_months =
                palloc(size_of::<SiftScopeMonthTableC>(), false).cast::<SiftScopeMonthTableC>();
            pr.kept_days =
                palloc(size_of::<SiftScopeDayTableC>(), false).cast::<SiftScopeDayTableC>();
        }
        let mp = if !pr.kept_months.is_null() {
            pr.kept_months
        } else {
            (&raw mut no_months)
        };
        let dp = if !pr.kept_days.is_null() {
            pr.kept_days
        } else {
            (&raw mut no_days)
        };
        sift_smonth_init(mp);
        sift_sday_init(dp);
        let end = buf.add(klen);
        let mut at = ptr::null();
        let st = crate::status_of(
            err,
            sift_f2a_key_tables_fold(buf.add(1), end, shape, pr.kept_cube, mp, dp, &mut at),
        );
        if !st.is_ok() {
            pfree(buf);
            return st;
        }
        if (flags & KEPT_EXCL) != 0 {
            pr.kept_excl = palloc(size_of::<SiftKeyExclC>(), true).cast::<SiftKeyExclC>();
            let st = {
                let ex = &mut *pr.kept_excl;
                let st = crate::status_of(err, scube_init_inner(&mut ex.all, shape));
                if st.is_ok() {
                    sift_smonth_init(&mut ex.months);
                    sift_sday_init(&mut ex.days);
                }
                st
            };
            if !st.is_ok() {
                pfree(buf);
                return st;
            }
            let mut at2 = ptr::null();
            let st = {
                let ex = &mut *pr.kept_excl;
                crate::status_of(
                    err,
                    sift_f2a_key_tables_fold(
                        at,
                        end,
                        shape,
                        &mut ex.all,
                        &mut ex.months,
                        &mut ex.days,
                        &mut at2,
                    ),
                )
            };
            if !st.is_ok() {
                pfree(buf);
                return st;
            }
            at = at2;
        }
        pfree(buf);
        if at != end {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope refresh: a damaged kept record",
            );
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_refresh_free_plans(
    job: *mut crate::cube::abi::RustRefreshJob,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let job = job;
        let kept_pool = (&raw mut (*job).kept).cast::<u8>();
        let (plans, nplans) = ((*job).plans, (*job).nplans);
        if !plans.is_null() {
            for i in 0..(nplans as usize) {
                let p = plans.add(i);
                sift_plan_free_kept(p);
                let pr = &mut *p;
                if !pr.patched_nodes.is_null() {
                    if !pr.old.is_null() {
                        let l1_count = (*pr.old).l1_count as usize;
                        for j in 0..l1_count {
                            let blk = (*pr.patched_nodes.add(j)).block;
                            if !blk.is_null() {
                                pfree(blk.cast_mut());
                            }
                        }
                    }
                    pfree(pr.patched_nodes);
                }
                let ptrs: [*mut c_void; 6] = [
                    pr.dirty_refs.cast(),
                    pr.dirty_node.cast(),
                    pr.drop.cast(),
                    pr.dead_slices.cast(),
                    pr.mask.cast(),
                    pr.rebuilt_parts.cast(),
                ];
                for ptr_item in ptrs {
                    if !ptr_item.is_null() {
                        pfree(ptr_item);
                    }
                }
                sift_f2a_scope_free_taken(p);
                if !pr.patched_pcontrib.is_null() {
                    for j in 0..(pr.npatched_pcontrib as usize) {
                        let b = (*pr.patched_pcontrib.add(j)).bytes;
                        if !b.is_null() {
                            pfree(b);
                        }
                    }
                    pfree(pr.patched_pcontrib);
                }
            }
            pfree(plans);
        }
        crate::status_of(err, sift_f2a_scpool_close(kept_pool.cast(), false))
    })
}
