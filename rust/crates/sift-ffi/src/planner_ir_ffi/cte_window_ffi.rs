//! Thin `#[cfg(feature = "host-pg")]` C-ABI adapter for `sift-plan-ir::cte_window_driver`
//! (`src/agg/plan/cte_read_window.c`).

#![cfg(feature = "host-pg")]

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::cte_window_driver::{CteWindowHost, WinTleInfo, run_window_subquery_props};
use sift_plan_ir::pg_ast::{PgPtr, list_ptrs};

use crate::ffi_guard;
use crate::flip6_planner::pb::misc_plan::pg_win_op_rs;
use crate::guard::opt_slice_mut;

use super::pg_host::{PgCteHost, from_ptr, req_mut, to_ptr};

fn win_op(op: u8, a: PgPtr, b: PgPtr, i1: i32) -> Result<(bool, bool, u32, PgPtr), SiftError> {
    let (b1, b2, u, p) = pg_win_op_rs(op, to_ptr(a), to_ptr(b), i1)?;
    Ok((b1, b2, u, from_ptr(p)))
}

impl CteWindowHost for PgCteHost {
    fn has_outer_ref(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(win_op(0, n, PgPtr::default(), 0)?.0)
    }

    fn planner_replaces(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(win_op(1, n, PgPtr::default(), 0)?.0)
    }

    fn tle_by_resno(&self, tlist: PgPtr, resno: i16) -> WinTleInfo {
        win_op(2, tlist, PgPtr::default(), i32::from(resno)).map_or_else(
            |_| WinTleInfo::default(),
            |(found, resjunk, ressortgroupref, expr)| WinTleInfo {
                found,
                resjunk,
                ressortgroupref,
                expr,
            },
        )
    }

    fn sgc_expr(&mut self, sgc: PgPtr, tlist: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(win_op(3, sgc, tlist, 0)?.3)
    }

    fn pull_vars(&mut self, n: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = win_op(4, n, PgPtr::default(), 0)?.3;
        Ok(list_ptrs(self, lp))
    }

    fn quals_ec_safe(&mut self, quals: PgPtr, flags: u8) -> Result<bool, SiftError> {
        Ok(win_op(5, quals, PgPtr::default(), i32::from(flags))?.0)
    }

    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = win_op(6, quals, PgPtr::default(), 0)?.3;
        Ok(list_ptrs(self, lp))
    }

    fn contain_window_func(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(win_op(7, n, PgPtr::default(), 0)?.0)
    }

    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        Ok(win_op(8, cte, PgPtr::default(), 0)?.0)
    }

    fn folded_query_cached(&mut self, cache: PgPtr, q: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(win_op(9, cache, q, 0)?.3)
    }
}

/// Runs `sift_cte_window_subquery_props`.
///
/// # Safety
/// `rt_flags` (when non-null) must hold at least `nrtable + 1` writable bytes;
/// `out_matched` must be valid; `post_join_filter` may be null or writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cte_window_subquery_props(
    q: *const c_void,
    f: *const c_void,
    stack: *const c_void,
    whole: bool,
    rt_flags: *mut u8,
    nrtable: i32,
    folded_cache: *mut c_void,
    post_join_filter: *mut bool,
    out_matched: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `out_matched` is valid.
        let out_m = unsafe { req_mut(out_matched, "out_matched") }?;
        let nrt = if rt_flags.is_null() || nrtable < 0 {
            0u32
        } else {
            nrtable as u32
        };
        let mut host = PgCteHost;
        let res = run_window_subquery_props(
            &mut host,
            from_ptr(q),
            from_ptr(f),
            from_ptr(stack),
            whole,
            nrt,
            from_ptr(folded_cache),
            !post_join_filter.is_null(),
        )?;
        *out_m = res.matched;
        if res.matched {
            // SAFETY: caller guarantees `post_join_filter` is valid when non-null.
            if let Some(pjf) = unsafe { post_join_filter.as_mut() } {
                *pjf = res.post_join_filter;
            }
            if !rt_flags.is_null() && nrtable >= 0 {
                let len = (nrtable as usize).saturating_add(1);
                // SAFETY: caller guarantees `rt_flags` has `nrtable + 1` writable bytes.
                let flags = unsafe { opt_slice_mut(rt_flags, len) };
                if let Some(slot) = flags.get_mut(res.rti as usize) {
                    *slot = res.rt_flag;
                }
            }
        }
        Ok(())
    })
}
