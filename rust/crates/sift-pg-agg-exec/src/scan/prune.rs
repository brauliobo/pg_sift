//! Direct Rust implementations replacing `src/host_pg/agg_exec_prune.c`:
//! `sift_agg_part_prune_{plan,exec,pack,unpack,packed,at_start,start_share}`.
//!
//! All partition-pruning orchestration, loops, array element iteration, and
//! recursive `match_level` traversal execute in Rust; pure outcome/share math
//! delegates to `sift_planner::analytical_plan::part_prune_outcome` and
//! `sift_cost::plan_cost::part_prune_start_share`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::pipe_ops::mode_preserves_dim;
use sift_cost::plan_cost::part_prune_start_share;
use sift_host::SiftError;
use sift_planner::analytical_plan::part_prune_outcome;

use crate::abi::pg_leaves::check_interrupts;
use crate::abi::spec::CSiftAggSpec;

use crate::abi::pg_leaves::{c_try, fast, p_u64, u64_p};
use crate::abi::pg_sys::lappend;
use crate::common::{pg_bms_count, pg_bms_next, pg_list_len, pg_list_nth, pg_run_void};
use crate::host::{
    agg_planned_qual_may_raise, sift_agg_qual_eval_null_test, sift_agg_qual_optional_param,
};
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::crt::host_cb::pg_op as host_op;

use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
const EXEC_FLAG_EXPLAIN_GENERIC: c_int = 0x0002;
const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;

unsafe extern "C" {
    fn sift_prune_paths(
        root: *mut sift_abi::HostPlannerInfo,
        parent: *mut c_void,
        leaves: *mut c_void,
        subpaths: *mut *mut c_void,
        ordered: *mut *mut c_void,
    ) -> *mut c_void;
    fn sift_prune_rewrite(
        root: *mut sift_abi::HostPlannerInfo,
        parent: *mut c_void,
        quals: *mut sift_abi::PgList,
        idx: c_int,
        clauses: *mut c_void,
        array: *mut *mut c_void,
    ) -> *mut c_void;
    fn sift_prune_make(
        root: *mut sift_abi::HostPlannerInfo,
        parent: *mut c_void,
        paths: *mut c_void,
        quals: *mut c_void,
        count: *mut c_int,
    ) -> *mut c_void;
    fn sift_prune_relations(
        root: *mut sift_abi::HostPlannerInfo,
        pr: *mut c_void,
        idx: c_int,
        rels: *mut c_void,
        uses_array: *mut bool,
        initial: *mut bool,
    ) -> *mut c_void;
    fn sift_prune_literal(node: *mut c_void) -> bool;
    fn sift_prune_begin(
        pr: *mut c_void,
        array: *mut c_void,
        ps: *mut c_void,
        groups: *mut c_int,
        length: *mut c_int,
    ) -> *mut c_void;
    fn sift_prune_levels(
        kc: *mut c_void,
        pr: *mut c_void,
        rels: *mut c_void,
        ps: *mut c_void,
        group: c_int,
        offset: *mut c_int,
        count: *mut c_int,
        kept: *mut c_int,
    ) -> *mut c_void;
    fn sift_prune_init(
        kc: *mut c_void,
        levels: *mut c_void,
        ps: *mut c_void,
        idx: c_int,
        array: bool,
    ) -> ();
    fn sift_prune_prepare(
        kc: *mut c_void,
        lv: *mut c_void,
        ps: *mut c_void,
        idx: c_int,
        count: c_int,
    ) -> bool;
    fn sift_prune_match(kc: *mut c_void, levels: *mut c_void, ps: *mut c_void) -> c_int;
    fn sift_prune_end(kc: *mut c_void, success: bool) -> *mut c_void;
    fn sift_prune_startup(pr: *mut c_void) -> bool;
    fn sift_prune_share(
        root: *mut sift_abi::HostPlannerInfo,
        pr: *mut c_void,
        array: *mut c_void,
        equal: *mut bool,
        length: *mut f64,
    ) -> bool;
    fn bms_int_members(
        a: *mut sift_abi::PgBitmapset,
        b: *const sift_abi::PgBitmapset,
    ) -> *mut sift_abi::PgBitmapset;
    fn list_make4_impl(
        t: c_int,
        d1: *mut c_void,
        d2: *mut c_void,
        d3: *mut c_void,
        d4: *mut c_void,
    ) -> *mut c_void;
}
fn bms_is_empty(bms: *mut sift_abi::PgBitmapset) -> Result<bool, SiftError> {
    Ok(pg_bms_count(bms)? == 0)
}

fn bms_intersect(
    a_bms: *mut c_void,
    b_bms: *mut c_void,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    // SAFETY: Both sets are live in the current query context.
    unsafe { c_try(|| bms_int_members(a_bms.cast(), b_bms.cast())) }
}

unsafe fn plan_prune_unit_rs(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *mut c_void,
    subpaths: *mut c_void,
    quals: *mut sift_abi::PgList,
) -> Result<(bool, *mut c_void, *mut c_void, *mut c_void), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nq = pg_list_len(quals)?;

        let mut array = ptr::null_mut();
        let mut q_list = ptr::null_mut();
        for idx in 0..nq {
            q_list = c_try(|| {
                sift_prune_rewrite(root, parent, quals, idx as c_int, q_list, &mut array)
            })?;
        }
        let mut n_levels = 0;
        let prune = c_try(|| sift_prune_make(root, parent, subpaths, q_list, &mut n_levels))?;
        if prune.is_null() {
            return Ok((false, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()));
        }
        let mut rels = ptr::null_mut();
        let mut used = false;
        let mut has_initial = false;
        for idx in 0..n_levels {
            rels = c_try(|| {
                sift_prune_relations(root, prune, idx, rels, &mut used, &mut has_initial)
            })?;
        }
        let used_array = if used { array } else { ptr::null_mut() };
        Ok((has_initial, prune, rels, used_array))
    }
}

/// Plans partition pruning for `parent`/`leaves` into `spec` (`sift_agg_part_prune_plan`).
///
/// # Safety
/// `root`, `parent`, `leaves`, and `spec` must be valid.
pub unsafe extern "C" fn sift_agg_part_prune_plan(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *mut c_void,
    leaves: *mut c_void,
    spec: *mut CSiftAggSpec,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut subpaths = ptr::null_mut();
        let mut ordered = ptr::null_mut();
        let quals = c_try(|| sift_prune_paths(root, parent, leaves, &mut subpaths, &mut ordered))?;
        if quals.is_null() {
            return Ok(());
        }
        let n_ord = pg_list_len(ordered.cast())? as c_int;
        let (_, prune, rels, arr) = plan_prune_unit_rs(root, parent, subpaths, quals.cast())?;
        let sp = &mut *spec;
        sp.prune = prune;
        sp.prune_rels = rels;
        sp.prune_array = arr;

        for idx in 0..n_ord {
            unsafe extern "C" {
                fn list_make1_impl(t: c_int, d: *mut c_void) -> *mut sift_abi::PgList;
            }
            let ri = crate::abi::pg_leaves::list_nth_ptr(ordered.cast(), idx);
            let rf = crate::abi::pg_leaves::node_fields(13, ri)?;
            let pseudo = rf[0] != 0;
            let cl = u64_p::<c_void>(rf[1]);
            let mut guard = ptr::null_mut();
            if !pseudo && c_try(|| agg_planned_qual_may_raise(root, cl))? {
                break;
            } else {
                let other = c_try(|| sift_agg_qual_optional_param(cl, &raw mut guard))?;
                if other.is_null() {
                    continue;
                } else {
                    let condition = c_try(|| crate::abi::pg_sys::copyObjectImpl(guard.cast()))?;
                    let tag = host_op(9, p_u64(other), 0, 0)?;
                    #[repr(C)]
                    struct CBoolExpr {
                        _tag: c_int,
                        boolop: c_int,
                        args: *mut c_void,
                    }
                    let is_and = tag == 6 && (*other.cast::<CBoolExpr>()).boolop == 0;
                    let clauses = if is_and {
                        (*other.cast::<CBoolExpr>()).args
                    } else {
                        c_try(|| list_make1_impl(pg_layout().t_list, other))?.cast()
                    };

                    let (has_init, plan, rels, arr) =
                        plan_prune_unit_rs(root, parent, subpaths, clauses.cast())?;
                    if has_init {
                        let quad = c_try(|| {
                            list_make4_impl(pg_layout().t_list, condition.cast(), plan, rels, arr)
                        })?;
                        sp.prune_opt = c_try(|| lappend(sp.prune_opt.cast(), quad))?.cast();
                    }
                }
            }
        }
        Ok(())
    });
}

unsafe fn part_prune_keep_unit(
    nparts: c_int,
    prune: *mut c_void,
    prune_rels: *mut c_void,
    prune_array: *mut c_void,
    ps: *mut c_void,
    eflags: c_int,
) -> Result<Option<*mut c_void>, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if prune.is_null() || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
            return Ok(None);
        }
        if (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0 && !prune_array.is_null() {
            if !sift_prune_literal(prune_array) {
                return Ok(None);
            }
        }

        let mut groups = 0;
        let mut length = 0;
        let ctx = c_try(|| sift_prune_begin(prune, prune_array, ps, &mut groups, &mut length))?;
        let run = (|| -> Result<(), SiftError> {
            let mut offset = 0;
            for group in 0..groups {
                let mut count = 0;
                let mut kept = 0;
                let levels = c_try(|| {
                    sift_prune_levels(
                        ctx,
                        prune,
                        prune_rels,
                        ps,
                        group,
                        &mut offset,
                        &mut count,
                        &mut kept,
                    )
                })?;
                if kept >= nparts {
                    continue;
                }
                for j in 0..count {
                    c_try(|| sift_prune_init(ctx, levels, ps, j, !prune_array.is_null()))?;
                }
                if prune_array.is_null() {
                    c_try(|| sift_prune_match(ctx, levels, ptr::null_mut()))?;
                } else {
                    for i in 0..length {
                        check_interrupts()?;
                        if c_try(|| sift_prune_prepare(ctx, levels, ps, i, count))?
                            && c_try(|| sift_prune_match(ctx, levels, ps))? >= nparts
                        {
                            break;
                        }
                    }
                }
            }
            Ok(())
        })();
        let result = c_try(|| sift_prune_end(ctx, run.is_ok()));
        run?;
        result.map(Some)
    }
}

unsafe fn part_prune_keep_all_rs(
    nparts: c_int,
    prune: *mut c_void,
    prune_rels: *mut c_void,
    prune_array: *mut c_void,
    prune_opt: *mut c_void,
    ps: *mut c_void,
    eflags: c_int,
) -> Result<Option<*mut c_void>, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if (prune.is_null() && prune_opt.is_null()) || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
            return Ok(None);
        }
        let mut keep = ptr::null_mut();
        let mut ran = false;
        if let Some(k) = part_prune_keep_unit(nparts, prune, prune_rels, prune_array, ps, eflags)? {
            keep = k;
            ran = true;
        }
        if !prune_opt.is_null() {
            let nopt = pg_list_len(prune_opt.cast())?;
            for idx in 0..nopt {
                if ran && bms_is_empty(keep.cast())? {
                    break;
                }
                let (enabled, plan, rels, array) = {
                    let opt = crate::abi::pg_leaves::list_nth_ptr(prune_opt.cast(), idx as c_int);
                    let mut css_i = [0u64; 9];
                    let _ = fast(18, p_u64(ps), p_u64(css_i.as_mut_ptr()), 0);
                    let params = u64_p::<c_void>(css_i[7]);
                    let mut guard = false;
                    let nt = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 0);
                    let enabled =
                        c_try(|| sift_agg_qual_eval_null_test(nt, params, &raw mut guard))?
                            && !guard;
                    let plan = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 1);
                    let rels = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 2);
                    let array = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 3);
                    (enabled, plan, rels, array)
                };
                if !enabled {
                    continue;
                }
                if let Some(ok) = part_prune_keep_unit(nparts, plan, rels, array, ps, eflags)? {
                    keep = if ran {
                        bms_intersect(keep, ok)?.cast()
                    } else {
                        ok
                    };
                    ran = true;
                }
            }
        }
        Ok(ran.then_some(keep))
    }
}

/// Prunes partitions in `spec` at executor startup (`sift_agg_part_prune_exec`).
///
/// # Safety
/// `spec` and `ps` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_exec(
    spec: *mut CSiftAggSpec,
    ps: *mut c_void,
    eflags: c_int,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let sp = &mut *spec;
        let Some(keep) = part_prune_keep_all_rs(
            sp.nparts,
            sp.prune,
            sp.prune_rels,
            sp.prune_array,
            sp.prune_opt,
            ps,
            eflags,
        )?
        else {
            return Ok(());
        };
        let mut preserves = false;
        if !sp.ext.is_null() {
            let ext = &*sp.ext;
            for d in 0..(ext.ndims.max(0) as usize) {
                preserves |= mode_preserves_dim(ext.dim[d].mode as i32);
            }
        }
        let kept_cnt = pg_bms_count(keep.cast())?;
        let (parts_none, eff_kept, removed) = part_prune_outcome(kept_cnt, sp.nparts, preserves);
        sp.parts_none = parts_none;
        let ncols = sp.part_ncols.max(0) as usize;
        if kept_cnt == 0 {
            // Single surviving dummy slot 0 already at index 0.
        } else {
            let mut n = 0usize;
            let mut k = pg_bms_next(keep.cast(), -1)?;
            while k >= 0 {
                let ku = k as usize;
                *sp.part_index.add(n) = *sp.part_index.add(ku);
                *sp.part_is_table.add(n) = *sp.part_is_table.add(ku);
                if ncols > 0 {
                    ptr::copy(
                        sp.part_attno.add(ku * ncols),
                        sp.part_attno.add(n * ncols),
                        ncols,
                    );
                }
                n += 1;
                k = pg_bms_next(keep.cast(), k)?;
            }
        }
        sp.parts_removed = removed;
        sp.nparts = eff_kept;
        Ok(())
    });
}

/// Packs partition pruning lists from `s` (`sift_agg_part_prune_pack`).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_pack(s: *const CSiftAggSpec) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let sp = &*s;
        if sp.prune.is_null() && sp.prune_opt.is_null() {
            return Ok(());
        }
        out = c_try(|| {
            list_make4_impl(
                pg_layout().t_list,
                sp.prune,
                sp.prune_rels,
                sp.prune_array,
                sp.prune_opt,
            )
        })?;
        Ok(())
    });
    out
}

/// Unpacks partition pruning lists into `s` (`sift_agg_part_prune_unpack`).
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_unpack(p: *mut c_void, s: *mut CSiftAggSpec) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let sp = &mut *s;
        if p.is_null() {
            sp.prune = ptr::null_mut();
            sp.prune_rels = ptr::null_mut();
            sp.prune_array = ptr::null_mut();
            sp.prune_opt = ptr::null_mut();
            return Ok(());
        }
        let len = pg_list_len(p.cast())?;
        sp.prune = pg_list_nth(p.cast(), 0)?;
        sp.prune_rels = pg_list_nth(p.cast(), 1)?;
        sp.prune_array = pg_list_nth(p.cast(), 2)?;
        sp.prune_opt = if len >= 4 {
            pg_list_nth(p.cast(), 3)?
        } else {
            ptr::null_mut()
        };
        Ok(())
    });
}

/// Runs partition pruning directly from a packed list (`sift_agg_part_prune_packed`).
///
/// # Safety
/// `ps` and `k` must be valid.
pub unsafe extern "C" fn sift_agg_part_prune_packed(
    p: *mut c_void,
    np: c_int,
    ps: *mut c_void,
    ef: c_int,
    k: *mut *mut sift_abi::PgBitmapset,
) -> bool {
    let mut ran = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let (pr, pr_rels, pr_arr, pr_opt) = if p.is_null() {
            (
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } else {
            let len = pg_list_len(p.cast())?;
            (
                pg_list_nth(p.cast(), 0)?,
                pg_list_nth(p.cast(), 1)?,
                pg_list_nth(p.cast(), 2)?,
                if len >= 4 {
                    pg_list_nth(p.cast(), 3)?
                } else {
                    ptr::null_mut()
                },
            )
        };
        if let Some(keep) = part_prune_keep_all_rs(np, pr, pr_rels, pr_arr, pr_opt, ps, ef)? {
            *k = keep.cast();
            ran = true;
        }
        Ok(())
    });
    ran
}

/// Returns whether `spec` has startup partition pruning steps (`sift_agg_part_prune_at_start`).
///
/// # Safety
/// `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_at_start(spec: *const CSiftAggSpec) -> bool {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    if sp.prune.is_null() {
        return false;
    }
    // SAFETY: The spec owns the live pruning plan.
    unsafe { sift_prune_startup(sp.prune) }
}

/// Estimates surviving partition share at scan startup (`sift_agg_part_prune_start_share`).
///
/// # Safety
/// `root` and `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_part_prune_start_share(
    root: *mut sift_abi::HostPlannerInfo,
    spec: *const CSiftAggSpec,
    nparts: c_int,
) -> f64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sp = &*spec;
        if sp.prune.is_null() {
            return 1.0;
        }
        let mut share = 1.0;
        pg_run_void(|| {
            let mut equal = false;
            let mut length = 0.0;
            share = if !c_try(|| {
                sift_prune_share(root, sp.prune, sp.prune_array, &mut equal, &mut length)
            })? {
                1.0
            } else {
                part_prune_start_share(
                    true,
                    nparts,
                    equal,
                    !sp.prune_array.is_null(),
                    length,
                    DEFAULT_INEQ_SEL,
                )
            };
            Ok(())
        });
        share
    }
}
