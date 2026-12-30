use crate::abi::pg_leaves::{c_try, check_interrupts, fast_scan, opaque, u64_p};
use crate::abi::pg_sys::lappend;
use crate::abi::spec::CSiftAggSpec;
use crate::common::{pg_bms_count, pg_bms_next, pg_list_len, pg_list_nth, pg_run_void};
use crate::host::{
    agg_planned_qual_may_raise, sift_agg_qual_eval_null_test, sift_agg_qual_optional_param,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgBitmapset;
use sift_agg_vexpr::pipe::mode_preserves_dim;
use sift_cost::plan_cost::part_prune_start_share;
use sift_host::SiftError;
use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_planner::analytical_plan::part_prune_outcome;
const EXEC_FLAG_EXPLAIN_GENERIC: c_int = 0x0002;
const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;
unsafe extern "C" {
    fn sift_prune_paths(
        root: *mut sift_abi::HostPlannerInfo,
        parent: *mut sift_abi::HostRelOptInfo,
        leaves: *mut sift_abi::PgList,
        subpaths: *mut *mut sift_abi::PgList,
        ordered: *mut *mut sift_abi::PgList,
    ) -> *mut sift_abi::PgList;
    fn sift_prune_rewrite(
        root: *mut sift_abi::HostPlannerInfo,
        parent: *mut sift_abi::HostRelOptInfo,
        quals: *mut sift_abi::PgList,
        idx: c_int,
        clauses: *mut sift_abi::PgList,
        array: *mut *mut sift_abi::handles::Expr,
    ) -> *mut sift_abi::PgList;
    fn sift_prune_make(
        root: *mut sift_abi::HostPlannerInfo,
        parent: *mut sift_abi::HostRelOptInfo,
        paths: *mut sift_abi::PgList,
        quals: *mut sift_abi::PgList,
        count: *mut c_int,
    ) -> *mut sift_abi::handles::PartitionPruneInfo;
    fn sift_prune_relations(
        root: *mut sift_abi::HostPlannerInfo,
        pr: *mut sift_abi::handles::PartitionPruneInfo,
        idx: c_int,
        rels: *mut sift_abi::PgList,
        uses_array: *mut bool,
        initial: *mut bool,
    ) -> *mut sift_abi::PgList;
    fn sift_prune_begin(
        pr: *mut sift_abi::handles::PartitionPruneInfo,
        array: *mut sift_abi::handles::Expr,
        ps: *mut sift_abi::handles::PlanState,
        groups: *mut c_int,
        length: *mut c_int,
        out: *mut *mut sift_abi::handles::PruneKeepCx,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_prune_levels(
        kc: *mut sift_abi::handles::PruneKeepCx,
        pr: *mut sift_abi::handles::PartitionPruneInfo,
        rels: *mut sift_abi::PgList,
        ps: *mut sift_abi::handles::PlanState,
        group: c_int,
        offset: *mut c_int,
        count: *mut c_int,
        kept: *mut c_int,
        out: *mut *mut sift_abi::handles::PruneLevel,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_prune_init(
        kc: *mut sift_abi::handles::PruneKeepCx,
        levels: *mut sift_abi::handles::PruneLevel,
        ps: *mut sift_abi::handles::PlanState,
        idx: c_int,
        array: bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_prune_prepare(
        kc: *mut sift_abi::handles::PruneKeepCx,
        lv: *mut sift_abi::handles::PruneLevel,
        ps: *mut sift_abi::handles::PlanState,
        idx: c_int,
        count: c_int,
    ) -> bool;
    fn sift_prune_match(
        kc: *mut sift_abi::handles::PruneKeepCx,
        levels: *mut sift_abi::handles::PruneLevel,
        ps: *mut sift_abi::handles::PlanState,
    ) -> c_int;
    fn sift_prune_end(kc: *mut sift_abi::handles::PruneKeepCx, success: bool) -> *mut PgBitmapset;
    fn sift_prune_startup(pr: *mut sift_abi::handles::PartitionPruneInfo) -> bool;
    fn sift_prune_share(
        root: *mut sift_abi::HostPlannerInfo,
        pr: *mut sift_abi::handles::PartitionPruneInfo,
        array: *mut sift_abi::PgNode,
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
    ) -> *mut sift_abi::PgList;
}
fn bms_is_empty(bms: *mut sift_abi::PgBitmapset) -> Result<bool, SiftError> {
    Ok(pg_bms_count(bms)? == 0)
}
fn bms_intersect(
    a_bms: *mut sift_abi::PgBitmapset,
    b_bms: *mut sift_abi::PgBitmapset,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    unsafe { c_try(|| bms_int_members(a_bms.cast(), b_bms.cast())) }
}
unsafe fn plan_prune_unit_rs(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *mut u8,
    subpaths: *mut u8,
    quals: *mut sift_abi::PgList,
) -> Result<(bool, *mut u8, *mut u8, *mut u8), SiftError> {
    unsafe {
        let nq = pg_list_len(quals)?;
        let mut array = ptr::null_mut();
        let mut q_list = ptr::null_mut();
        for idx in 0..nq {
            q_list = c_try(|| {
                sift_prune_rewrite(root, parent.cast(), quals, idx as c_int, q_list, &mut array)
            })?;
        }
        let mut n_levels = 0;
        let prune =
            c_try(|| sift_prune_make(root, parent.cast(), subpaths.cast(), q_list, &mut n_levels))?;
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
        Ok((has_initial, prune.cast(), rels.cast(), used_array.cast()))
    }
}
pub unsafe extern "C" fn sift_agg_part_prune_plan(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *mut sift_abi::HostRelOptInfo,
    leaves: *mut sift_abi::PgList,
    spec: *mut CSiftAggSpec,
) {
    pg_run_void(|| unsafe {
        let mut subpaths = ptr::null_mut();
        let mut ordered = ptr::null_mut();
        let quals = c_try(|| {
            sift_prune_paths(
                root,
                parent.cast(),
                leaves.cast(),
                &mut subpaths,
                &mut ordered,
            )
        })?;
        if quals.is_null() {
            return Ok(());
        }
        let (_, prune, rels, arr) =
            plan_prune_unit_rs(root, parent.cast(), subpaths.cast(), quals.cast())?;
        let sp = &mut *spec;
        sp.prune = prune.cast();
        sp.prune_rels = rels.cast();
        sp.prune_array = arr.cast();
        for ri in crate::abi::pg_leaves::list_iter_ptr::<u8>(ordered.cast()) {
            unsafe extern "C" {
                fn list_make1_impl(t: c_int, d: *mut c_void) -> *mut sift_abi::PgList;
            }
            let rf = crate::abi::pg_leaves::node_fields(13, ri)?;
            let pseudo = rf[0] != 0;
            let cl = u64_p::<c_void>(rf[1]);
            let mut guard = ptr::null_mut();
            if !pseudo && c_try(|| agg_planned_qual_may_raise(root, cl.cast()))? {
                break;
            } else {
                let other = c_try(|| sift_agg_qual_optional_param(cl.cast(), &raw mut guard))?;
                if other.is_null() {
                    continue;
                } else {
                    let condition = c_try(|| crate::abi::pg_sys::copyObjectImpl(guard.cast()))?;
                    let tag = native_ast::tag(other.cast());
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
                        c_try(|| list_make1_impl(pg_layout().t_list, other.cast()))?.cast()
                    };
                    let (has_init, plan, rels, arr) =
                        plan_prune_unit_rs(root, parent.cast(), subpaths.cast(), clauses.cast())?;
                    if has_init {
                        let quad = c_try(|| {
                            list_make4_impl(
                                pg_layout().t_list,
                                condition.cast(),
                                plan.cast(),
                                rels.cast(),
                                arr.cast(),
                            )
                        })?;
                        sp.prune_opt = c_try(|| lappend(sp.prune_opt.cast(), quad.cast()))?.cast();
                    }
                }
            }
        }
        Ok(())
    });
}
/// The partitions a scan reads; PostgreSQL stores the empty set as a NULL `Bitmapset`.
#[derive(Copy, Clone)]
struct KeptParts(*mut u8);
unsafe fn part_prune_keep_unit(
    nparts: c_int,
    prune: *mut u8,
    prune_rels: *mut u8,
    prune_array: *mut u8,
    ps: *mut sift_abi::handles::PlanState,
    eflags: c_int,
) -> Result<Option<KeptParts>, SiftError> {
    unsafe {
        if prune.is_null() || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
            return Ok(None);
        }
        if (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0 && !prune_array.is_null() {
            let tag = sift_pg_base::sys::pg_node_tag(prune_array.cast());
            let l = sift_pg_base::sys::pg_layout();
            if tag != l.t_const && tag != l.t_param {
                return Ok(None);
            }
        }
        let mut groups = 0;
        let mut length = 0;
        let ctx = crate::guard::host_out(ptr::null_mut(), |out, err| {
            sift_prune_begin(
                prune.cast(),
                prune_array.cast(),
                ps.cast(),
                &mut groups,
                &mut length,
                out,
                err,
            )
        })?;
        let run = (|| -> Result<(), SiftError> {
            let mut offset = 0;
            for group in 0..groups {
                let mut count = 0;
                let mut kept = 0;
                let levels = crate::guard::host_out(ptr::null_mut(), |out, err| {
                    sift_prune_levels(
                        ctx,
                        prune.cast(),
                        prune_rels.cast(),
                        ps.cast(),
                        group,
                        &mut offset,
                        &mut count,
                        &mut kept,
                        out,
                        err,
                    )
                })?;
                if kept >= nparts {
                    continue;
                }
                for j in 0..count {
                    crate::guard::call_host(|err| {
                        sift_prune_init(ctx, levels, ps.cast(), j, !prune_array.is_null(), err)
                    })?;
                }
                if prune_array.is_null() {
                    c_try(|| sift_prune_match(ctx, levels, ptr::null_mut()))?;
                } else {
                    for i in 0..length {
                        check_interrupts()?;
                        if c_try(|| sift_prune_prepare(ctx, levels, ps.cast(), i, count))?
                            && c_try(|| sift_prune_match(ctx, levels, ps.cast()))? >= nparts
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
        result.map(|p| Some(KeptParts(p.cast())))
    }
}
unsafe fn part_prune_keep_all_rs(
    nparts: c_int,
    prune: *mut u8,
    prune_rels: *mut u8,
    prune_array: *mut u8,
    prune_opt: *mut sift_abi::PgList,
    ps: *mut sift_abi::handles::PlanState,
    eflags: c_int,
) -> Result<Option<KeptParts>, SiftError> {
    unsafe {
        if (prune.is_null() && prune_opt.is_null()) || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
            return Ok(None);
        }
        let mut keep = ptr::null_mut();
        let mut ran = false;
        if let Some(KeptParts(k)) =
            part_prune_keep_unit(nparts, prune, prune_rels, prune_array, ps, eflags)?
        {
            keep = k;
            ran = true;
        }
        if !prune_opt.is_null() {
            for opt in crate::abi::pg_leaves::list_iter_ptr::<u8>(prune_opt.cast()) {
                if ran && bms_is_empty(keep.cast())? {
                    break;
                }
                let (enabled, plan, rels, array) = {
                    let mut css_i = [0u64; 9];
                    let _ = fast_scan(opaque(ps), opaque(css_i.as_mut_ptr()));
                    let params = u64_p::<c_void>(css_i[7]);
                    let mut guard = false;
                    let nt = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 0);
                    let enabled = c_try(|| {
                        sift_agg_qual_eval_null_test(nt.cast(), params.cast(), &raw mut guard)
                    })? && !guard;
                    let plan = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 1);
                    let rels = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 2);
                    let array = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 3);
                    (enabled, plan, rels, array)
                };
                if !enabled {
                    continue;
                }
                if let Some(KeptParts(ok)) =
                    part_prune_keep_unit(nparts, plan, rels, array, ps, eflags)?
                {
                    keep = if ran {
                        bms_intersect(keep.cast(), ok.cast())?.cast()
                    } else {
                        ok
                    };
                    ran = true;
                }
            }
        }
        Ok(ran.then_some(KeptParts(keep)))
    }
}
pub unsafe extern "C" fn sift_agg_part_prune_exec(
    spec: *mut CSiftAggSpec,
    ps: *mut sift_abi::handles::PlanState,
    eflags: c_int,
) {
    pg_run_void(|| unsafe {
        let sp = &mut *spec;
        let Some(KeptParts(keep)) = part_prune_keep_all_rs(
            sp.nparts,
            sp.prune.cast(),
            sp.prune_rels.cast(),
            sp.prune_array.cast(),
            sp.prune_opt.cast(),
            ps.cast(),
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
pub unsafe extern "C" fn sift_agg_part_prune_pack(s: *const CSiftAggSpec) -> *mut sift_abi::PgList {
    let mut out = ptr::null_mut();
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
                sp.prune_opt.cast(),
            )
        })?;
        Ok(())
    });
    out.cast()
}
pub unsafe extern "C" fn sift_agg_part_prune_unpack(
    p: *mut sift_abi::PgList,
    s: *mut CSiftAggSpec,
) {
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
pub unsafe extern "C" fn sift_agg_part_prune_packed(
    p: *mut sift_abi::PgList,
    np: c_int,
    ps: *mut sift_abi::handles::PlanState,
    ef: c_int,
    k: *mut *mut sift_abi::PgBitmapset,
) -> bool {
    let mut ran = false;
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
        if let Some(KeptParts(keep)) = part_prune_keep_all_rs(
            np,
            pr.cast(),
            pr_rels.cast(),
            pr_arr.cast(),
            pr_opt.cast(),
            ps.cast(),
            ef,
        )? {
            *k = keep.cast();
            ran = true;
        }
        Ok(())
    });
    ran
}
pub unsafe extern "C" fn sift_agg_part_prune_at_start(spec: *const CSiftAggSpec) -> bool {
    unsafe {
        let sp = &*spec;
        if sp.prune.is_null() {
            return false;
        }
        sift_prune_startup(sp.prune.cast())
    }
}
pub unsafe extern "C" fn sift_agg_part_prune_start_share(
    root: *mut sift_abi::HostPlannerInfo,
    spec: *const CSiftAggSpec,
    nparts: c_int,
) -> f64 {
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
                sift_prune_share(
                    root,
                    sp.prune.cast(),
                    sp.prune_array.cast(),
                    &mut equal,
                    &mut length,
                )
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
