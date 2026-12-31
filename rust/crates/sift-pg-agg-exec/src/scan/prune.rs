use crate::abi::pg_leaves::{c_try, check_interrupts, fast_scan, opaque, u64_p};
use crate::abi::pg_sys::lappend;
use crate::abi::spec::CSiftAggSpec;
use crate::common::{pg_bms_count, pg_bms_next, pg_list_len, pg_list_nth, pg_run, pg_run_void};
use crate::host::{agg_planned_qual_may_raise, sift_agg_qual_eval_null_test, sift_agg_qual_optional_param};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgBitmapset;
use sift_agg_vexpr::pipe::mode_preserves_dim;
use sift_cost::plan_cost::part_prune_start_share;
use sift_host::SiftError;
use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::{McxtOps, McxtRef};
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
        array: *mut *mut sift_pg_base::sys::pg::Expr,
    ) -> *mut sift_abi::PgList;
    fn sift_prune_make(
        root: *mut sift_abi::HostPlannerInfo,
        parent: *mut sift_abi::HostRelOptInfo,
        paths: *mut sift_abi::PgList,
        quals: *mut sift_abi::PgList,
        count: *mut c_int,
    ) -> *mut sift_pg_base::sys::pg::PartitionPruneInfo;
    fn sift_prune_relations(
        root: *mut sift_abi::HostPlannerInfo,
        pr: *mut sift_pg_base::sys::pg::PartitionPruneInfo,
        idx: c_int,
        rels: *mut sift_abi::PgList,
        uses_array: *mut bool,
        initial: *mut bool,
    ) -> *mut sift_abi::PgList;
    fn sift_prune_begin(
        pr: *mut sift_pg_base::sys::pg::PartitionPruneInfo,
        array: *mut sift_pg_base::sys::pg::Expr,
        ps: *mut sift_pg_base::sys::pg::PlanState,
        groups: *mut c_int,
        length: *mut c_int,
        out: *mut *mut sift_abi::handles::PruneKeepCx,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_prune_levels(
        kc: *mut sift_abi::handles::PruneKeepCx,
        pr: *mut sift_pg_base::sys::pg::PartitionPruneInfo,
        rels: *mut sift_abi::PgList,
        ps: *mut sift_pg_base::sys::pg::PlanState,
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
        ps: *mut sift_pg_base::sys::pg::PlanState,
        idx: c_int,
        array: bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_prune_prepare(
        kc: *mut sift_abi::handles::PruneKeepCx,
        lv: *mut sift_abi::handles::PruneLevel,
        ps: *mut sift_pg_base::sys::pg::PlanState,
        idx: c_int,
        count: c_int,
    ) -> bool;
    fn sift_prune_match(
        kc: *mut sift_abi::handles::PruneKeepCx,
        levels: *mut sift_abi::handles::PruneLevel,
        ps: *mut sift_pg_base::sys::pg::PlanState,
    ) -> c_int;
    fn sift_prune_end(kc: *mut sift_abi::handles::PruneKeepCx, success: bool) -> *mut PgBitmapset;
    fn sift_prune_startup(pr: *mut sift_pg_base::sys::pg::PartitionPruneInfo) -> bool;
    fn sift_prune_share(
        root: *mut sift_abi::HostPlannerInfo,
        pr: *mut sift_pg_base::sys::pg::PartitionPruneInfo,
        array: *mut sift_abi::PgNode,
        equal: *mut bool,
        length: *mut f64,
    ) -> bool;
    fn bms_int_members(a: *mut sift_abi::PgBitmapset, b: *const sift_abi::PgBitmapset) -> *mut sift_abi::PgBitmapset;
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
            q_list = c_try(|| sift_prune_rewrite(root, parent.cast(), quals, idx as c_int, q_list, &mut array))?;
        }
        let mut n_levels = 0;
        let prune = c_try(|| sift_prune_make(root, parent.cast(), subpaths.cast(), q_list, &mut n_levels))?;
        if prune.is_null() {
            return Ok((false, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()));
        }
        let mut rels = ptr::null_mut();
        let mut used = false;
        let mut has_initial = false;
        for idx in 0..n_levels {
            rels = c_try(|| sift_prune_relations(root, prune, idx, rels, &mut used, &mut has_initial))?;
        }
        let used_array = if used { array } else { ptr::null_mut() };
        Ok((has_initial, prune.cast(), rels.cast(), used_array.cast()))
    }
}
/// Plans which partitions a scan may leave out when it starts.
///
/// # Safety
/// The nodes belong to the running planner, and `spec` is the spec of its scan.
pub unsafe fn prune_plan(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *mut sift_abi::HostRelOptInfo,
    leaves: *mut sift_abi::PgList,
    spec: *mut CSiftAggSpec,
) -> Result<(), SiftError> {
    unsafe {
        let mut subpaths = ptr::null_mut();
        let mut ordered = ptr::null_mut();
        let quals = c_try(|| sift_prune_paths(root, parent.cast(), leaves.cast(), &mut subpaths, &mut ordered))?;
        if quals.is_null() {
            return Ok(());
        }
        let (_, prune, rels, arr) = plan_prune_unit_rs(root, parent.cast(), subpaths.cast(), quals.cast())?;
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
                            list_make4_impl(pg_layout().t_list, condition.cast(), plan.cast(), rels.cast(), arr.cast())
                        })?;
                        sp.prune_opt = c_try(|| lappend(sp.prune_opt.cast(), quad.cast()))?.cast();
                    }
                }
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_part_prune_plan(
    root: *mut sift_abi::HostPlannerInfo,
    parent: *mut sift_abi::HostRelOptInfo,
    leaves: *mut sift_abi::PgList,
    spec: *mut CSiftAggSpec,
) {
    pg_run_void(|| unsafe { prune_plan(root, parent, leaves, spec) });
}
/// The partitions a scan reads; PostgreSQL stores the empty set as a NULL `Bitmapset`.
#[derive(Copy, Clone)]
struct KeptParts(*mut u8);
unsafe fn part_prune_keep_unit(
    nparts: c_int,
    prune: *mut u8,
    prune_rels: *mut u8,
    prune_array: *mut u8,
    ps: *mut sift_pg_base::sys::pg::PlanState,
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
            sift_prune_begin(prune.cast(), prune_array.cast(), ps.cast(), &mut groups, &mut length, out, err)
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
    ps: *mut sift_pg_base::sys::pg::PlanState,
    eflags: c_int,
) -> Result<Option<KeptParts>, SiftError> {
    unsafe {
        if (prune.is_null() && prune_opt.is_null()) || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
            return Ok(None);
        }
        let mut keep = ptr::null_mut();
        let mut ran = false;
        if let Some(KeptParts(k)) = part_prune_keep_unit(nparts, prune, prune_rels, prune_array, ps, eflags)? {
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
                    let enabled =
                        c_try(|| sift_agg_qual_eval_null_test(nt.cast(), params.cast(), &raw mut guard))? && !guard;
                    let plan = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 1);
                    let rels = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 2);
                    let array = crate::abi::pg_leaves::list_nth_ptr(opt.cast(), 3);
                    (enabled, plan, rels, array)
                };
                if !enabled {
                    continue;
                }
                if let Some(KeptParts(ok)) = part_prune_keep_unit(nparts, plan, rels, array, ps, eflags)? {
                    keep = if ran { bms_intersect(keep.cast(), ok.cast())?.cast() } else { ok };
                    ran = true;
                }
            }
        }
        Ok(ran.then_some(KeptParts(keep)))
    }
}
pub unsafe extern "C" fn sift_agg_part_prune_exec(
    spec: *mut CSiftAggSpec,
    ps: *mut sift_pg_base::sys::pg::PlanState,
    eflags: c_int,
) {
    pg_run_void(|| unsafe {
        let sp = &mut *spec;
        let Some(KeptParts(keep)) = part_prune_keep_all_rs(
            sp.parts.count(),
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
        let mut kept = Vec::new();
        let mut k = pg_bms_next(keep.cast(), -1)?;
        while k >= 0 {
            kept.push(k as usize);
            k = pg_bms_next(keep.cast(), k)?;
        }
        let (parts_none, _, removed) = part_prune_outcome(kept.len() as i32, sp.parts.count(), preserves);
        if kept.is_empty() {
            kept.push(0);
        }
        let parts: Vec<_> = kept.iter().map(|&k| sp.parts[k]).collect();
        let atts: Vec<i16> = kept.iter().flat_map(|&k| sp.source_atts(k)).copied().collect();
        let query = McxtRef::from_raw(ptr::null_mut());
        sp.parts_none = parts_none;
        sp.parts_removed = removed;
        sp.part_atts = CountedArray::from_slice(query.alloc_slice(&atts)?)?;
        sp.parts = CountedArray::from_slice(query.alloc_slice(&parts)?)?;
        Ok(())
    });
}
/// The pruning steps of a spec as a list that a plan can carry; NIL without steps.
///
/// # Safety
/// The nodes of `spec` are live.
pub unsafe fn prune_pack(spec: &CSiftAggSpec) -> Result<*mut sift_abi::PgList, SiftError> {
    if spec.prune.is_null() && spec.prune_opt.is_null() {
        return Ok(ptr::null_mut());
    }
    let list = pg_layout().t_list;
    unsafe { c_try(|| list_make4_impl(list, spec.prune, spec.prune_rels, spec.prune_array, spec.prune_opt.cast())) }
}
pub unsafe extern "C" fn sift_agg_part_prune_pack(s: *const CSiftAggSpec) -> *mut sift_abi::PgList {
    pg_run(ptr::null_mut(), || unsafe { prune_pack(&*s) })
}
pub unsafe extern "C" fn sift_agg_part_prune_unpack(p: *mut sift_abi::PgList, s: *mut CSiftAggSpec) {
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
        sp.prune_opt = if len >= 4 { pg_list_nth(p.cast(), 3)? } else { ptr::null_mut() };
        Ok(())
    });
}
/// The partitions of `np` that the steps in `packed` keep; `None` when no step ran.
///
/// # Safety
/// `packed` comes from [`prune_pack`], and `ps` is the live state of the scan.
pub unsafe fn prune_packed(
    packed: *mut sift_abi::PgList,
    np: c_int,
    ps: *mut sift_pg_base::sys::pg::PlanState,
    ef: c_int,
) -> Result<Option<*mut PgBitmapset>, SiftError> {
    let len = pg_list_len(packed.cast())?;
    let step = |i: usize| if i < len { pg_list_nth(packed.cast(), i) } else { Ok(ptr::null_mut()) };
    let kept = unsafe {
        part_prune_keep_all_rs(np, step(0)?.cast(), step(1)?.cast(), step(2)?.cast(), step(3)?.cast(), ps, ef)?
    };
    Ok(kept.map(|KeptParts(keep)| keep.cast()))
}
pub unsafe extern "C" fn sift_agg_part_prune_packed(
    p: *mut sift_abi::PgList,
    np: c_int,
    ps: *mut sift_pg_base::sys::pg::PlanState,
    ef: c_int,
    k: *mut *mut PgBitmapset,
) -> bool {
    pg_run(false, || unsafe {
        let kept = prune_packed(p, np, ps, ef)?;
        if let Some(keep) = kept {
            *k = keep;
        }
        Ok(kept.is_some())
    })
}
/// Whether the steps of a spec run when the scan starts.
///
/// # Safety
/// The nodes of `spec` are live.
pub unsafe fn prune_at_start(spec: &CSiftAggSpec) -> Result<bool, SiftError> {
    unsafe { Ok(!spec.prune.is_null() && c_try(|| sift_prune_startup(spec.prune.cast()))?) }
}
pub unsafe extern "C" fn sift_agg_part_prune_at_start(spec: *const CSiftAggSpec) -> bool {
    pg_run(false, || unsafe { prune_at_start(&*spec) })
}
/// The estimated share of `nparts` partitions that is left when the scan starts.
///
/// # Safety
/// `root` is the running planner, and the nodes of `spec` are live.
pub unsafe fn prune_start_share(
    root: *mut sift_abi::HostPlannerInfo,
    spec: &CSiftAggSpec,
    nparts: c_int,
) -> Result<f64, SiftError> {
    let (mut equal, mut length) = (false, 0.0);
    let (prune, array) = (spec.prune.cast(), spec.prune_array);
    let prunes = !spec.prune.is_null()
        && unsafe { c_try(|| sift_prune_share(root, prune, array.cast(), &mut equal, &mut length)) }?;
    if !prunes {
        return Ok(1.0);
    }
    Ok(part_prune_start_share(true, nparts, equal, !array.is_null(), length, DEFAULT_INEQ_SEL))
}
pub unsafe extern "C" fn sift_agg_part_prune_start_share(
    root: *mut sift_abi::HostPlannerInfo,
    spec: *const CSiftAggSpec,
    nparts: c_int,
) -> f64 {
    pg_run(1.0, || unsafe { prune_start_share(root, &*spec, nparts) })
}
