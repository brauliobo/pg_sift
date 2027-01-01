use crate::abi::pg_leaves::{c_try, check_interrupts, fast_scan, u64_p};
use crate::abi::pg_sys::lappend;
use crate::abi::spec::CSiftAggSpec;
use crate::common::{pg_run, pg_run_void};
use crate::host::{agg_planned_qual_may_raise, sift_agg_qual_eval_null_test, sift_agg_qual_optional_param};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgBitmapset, PgList};
use sift_agg_vexpr::pipe::mode_preserves_dim;
use sift_cost::plan_cost::part_prune_start_share;
use sift_host::SiftError;
use sift_pg_base::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgSet};
use sift_pg_base::pg::planner::live;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::sys::pg::{Expr, PartitionPruneInfo, PlanState, PlannerInfo, RelOptInfo};
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_planner::analytical_plan::part_prune_outcome;
const EXEC_FLAG_EXPLAIN_GENERIC: c_int = 0x0002;
const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;
unsafe extern "C" {
    fn sift_prune_paths(
        root: *mut HostPlannerInfo,
        parent: *mut HostRelOptInfo,
        leaves: *mut PgList,
        subpaths: *mut *mut PgList,
        ordered: *mut *mut PgList,
    ) -> *mut PgList;
    fn sift_prune_rewrite(
        root: *mut HostPlannerInfo,
        parent: *mut HostRelOptInfo,
        quals: *mut PgList,
        idx: c_int,
        clauses: *mut PgList,
        array: *mut *mut Expr,
    ) -> *mut PgList;
    fn sift_prune_make(
        root: *mut HostPlannerInfo,
        parent: *mut HostRelOptInfo,
        paths: *mut PgList,
        quals: *mut PgList,
        count: *mut c_int,
    ) -> *mut PartitionPruneInfo;
    fn sift_prune_relations(
        root: *mut HostPlannerInfo,
        pr: *mut PartitionPruneInfo,
        idx: c_int,
        rels: *mut PgList,
        uses_array: *mut bool,
        initial: *mut bool,
    ) -> *mut PgList;
    fn sift_prune_begin(
        pr: *mut PartitionPruneInfo,
        array: *mut Expr,
        ps: *mut PlanState,
        groups: *mut c_int,
        length: *mut c_int,
        out: *mut *mut sift_abi::handles::PruneKeepCx,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_prune_levels(
        kc: *mut sift_abi::handles::PruneKeepCx,
        pr: *mut PartitionPruneInfo,
        rels: *mut PgList,
        ps: *mut PlanState,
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
        ps: *mut PlanState,
        idx: c_int,
        array: bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_prune_prepare(
        kc: *mut sift_abi::handles::PruneKeepCx,
        lv: *mut sift_abi::handles::PruneLevel,
        ps: *mut PlanState,
        idx: c_int,
        count: c_int,
    ) -> bool;
    fn sift_prune_match(
        kc: *mut sift_abi::handles::PruneKeepCx,
        levels: *mut sift_abi::handles::PruneLevel,
        ps: *mut PlanState,
    ) -> c_int;
    fn sift_prune_end(kc: *mut sift_abi::handles::PruneKeepCx, success: bool) -> *mut PgBitmapset;
    fn sift_prune_startup(pr: *mut PartitionPruneInfo) -> bool;
    fn sift_prune_share(
        root: *mut HostPlannerInfo,
        pr: *mut PartitionPruneInfo,
        array: *mut sift_abi::PgNode,
        equal: *mut bool,
        length: *mut f64,
    ) -> bool;
    fn bms_int_members(a: *mut PgBitmapset, b: *const PgBitmapset) -> *mut PgBitmapset;
    fn list_make1_impl(t: c_int, d: *mut c_void) -> *mut PgList;
    fn list_make4_impl(t: c_int, d1: *mut c_void, d2: *mut c_void, d3: *mut c_void, d4: *mut c_void) -> *mut PgList;
}
struct PruneUnit<'a> {
    initial: bool,
    plan: Option<PgRef<'a, PartitionPruneInfo>>,
    rels: PgOidList<'a>,
    array: Option<PgRef<'a, Expr>>,
}
fn plan_prune_unit_rs<'a>(
    root: PgRef<'a, PlannerInfo>,
    parent: PgRef<'_, RelOptInfo>,
    subpaths: PgListRef<'_, c_void>,
    quals: PgListRef<'_, c_void>,
) -> Result<PruneUnit<'a>, SiftError> {
    unsafe {
        let nq = quals.len();
        let mut array = ptr::null_mut();
        let mut q_list = ptr::null_mut();
        for idx in 0..nq {
            q_list = c_try(|| {
                sift_prune_rewrite(
                    root.as_ptr().cast(),
                    parent.as_ptr().cast(),
                    quals.as_ptr().cast(),
                    idx as c_int,
                    q_list,
                    &mut array,
                )
            })?;
        }
        let mut n_levels = 0;
        let prune = c_try(|| {
            sift_prune_make(
                root.as_ptr().cast(),
                parent.as_ptr().cast(),
                subpaths.as_ptr().cast(),
                q_list,
                &mut n_levels,
            )
        })?;
        if prune.is_null() {
            return Ok(PruneUnit { initial: false, plan: None, rels: PgOidList::NIL, array: None });
        }
        let mut rels = ptr::null_mut();
        let mut used = false;
        let mut has_initial = false;
        for idx in 0..n_levels {
            rels = c_try(|| sift_prune_relations(root.as_ptr().cast(), prune, idx, rels, &mut used, &mut has_initial))?;
        }
        Ok(PruneUnit {
            initial: has_initial,
            plan: PgRef::from_raw(prune),
            rels: PgOidList::from_raw(rels.cast()),
            array: if used { PgRef::from_raw(array) } else { None },
        })
    }
}
/// Plans which partitions a scan may leave out when it starts.
pub fn sift_agg_part_prune_plan(
    root: PgRef<'_, PlannerInfo>,
    parent: PgRef<'_, RelOptInfo>,
    leaves: PgListRef<'_, c_void>,
    sp: &mut CSiftAggSpec,
) -> Result<(), SiftError> {
    unsafe {
        let mut subpaths = ptr::null_mut();
        let mut ordered = ptr::null_mut();
        let quals = c_try(|| {
            sift_prune_paths(
                root.as_ptr().cast(),
                parent.as_ptr().cast(),
                leaves.as_ptr().cast(),
                &mut subpaths,
                &mut ordered,
            )
        })?;
        if quals.is_null() {
            return Ok(());
        }
        let subpaths_ref: PgListRef<'_, c_void> = PgListRef::from_raw(subpaths.cast());
        let quals_ref: PgListRef<'_, c_void> = PgListRef::from_raw(quals.cast());
        let unit = plan_prune_unit_rs(root, parent, subpaths_ref, quals_ref)?;
        sp.prune = unit.plan.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
        sp.prune_rels = unit.rels.as_ptr().cast();
        sp.prune_array = unit.array.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
        let ordered_ref: PgListRef<'_, c_void> = PgListRef::from_raw(ordered.cast());
        for ri in ordered_ref.iter().flatten() {
            let rf = crate::abi::pg_leaves::node_fields::restrict(live(ri.as_ptr())?);
            let pseudo = rf[0] != 0;
            let cl = u64_p::<c_void>(rf[1]);
            let mut guard = ptr::null_mut();
            if !pseudo && c_try(|| agg_planned_qual_may_raise(root.as_ptr().cast(), cl.cast()))? {
                break;
            }
            let other = c_try(|| sift_agg_qual_optional_param(cl.cast(), &raw mut guard))?;
            if other.is_null() {
                continue;
            }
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
            let clauses_ref: PgListRef<'_, c_void> = PgListRef::from_raw(clauses.cast());
            let unit = plan_prune_unit_rs(root, parent, subpaths_ref, clauses_ref)?;
            if unit.initial {
                let quad = c_try(|| {
                    list_make4_impl(
                        pg_layout().t_list,
                        condition.cast(),
                        unit.plan.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
                        unit.rels.as_ptr().cast(),
                        unit.array.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
                    )
                })?;
                sp.prune_opt = c_try(|| lappend(sp.prune_opt.cast(), quad.cast()))?.cast();
            }
        }
        Ok(())
    }
}
fn part_prune_keep_unit<'a>(
    nparts: c_int,
    prune: Option<PgRef<'a, PartitionPruneInfo>>,
    prune_rels: PgOidList<'a>,
    prune_array: Option<PgRef<'a, Expr>>,
    ps: PgRef<'a, PlanState>,
    eflags: c_int,
) -> Result<Option<PgSet<'a>>, SiftError> {
    let Some(prune) = prune else {
        return Ok(None);
    };
    if (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
        return Ok(None);
    }
    unsafe {
        if (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0
            && let Some(arr) = prune_array
        {
            let tag = sift_pg_base::sys::pg_node_tag(arr.as_ptr().cast());
            let l = sift_pg_base::sys::pg_layout();
            if tag != l.t_const && tag != l.t_param {
                return Ok(None);
            }
        }
        let arr_p = prune_array.map_or(ptr::null_mut(), PgRef::as_ptr);
        let mut groups = 0;
        let mut length = 0;
        let ctx = crate::guard::host_out(ptr::null_mut(), |out, err| {
            sift_prune_begin(prune.as_ptr(), arr_p, ps.as_ptr(), &mut groups, &mut length, out, err)
        })?;
        let run = (|| -> Result<(), SiftError> {
            let mut offset = 0;
            for group in 0..groups {
                let mut count = 0;
                let mut kept = 0;
                let levels = crate::guard::host_out(ptr::null_mut(), |out, err| {
                    sift_prune_levels(
                        ctx,
                        prune.as_ptr(),
                        prune_rels.as_ptr().cast(),
                        ps.as_ptr(),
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
                        sift_prune_init(ctx, levels, ps.as_ptr(), j, prune_array.is_some(), err)
                    })?;
                }
                if prune_array.is_none() {
                    c_try(|| sift_prune_match(ctx, levels, ptr::null_mut()))?;
                } else {
                    for i in 0..length {
                        check_interrupts()?;
                        if c_try(|| sift_prune_prepare(ctx, levels, ps.as_ptr(), i, count))?
                            && c_try(|| sift_prune_match(ctx, levels, ps.as_ptr()))? >= nparts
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
        result.map(|p| Some(PgSet::from_raw(p.cast())))
    }
}
fn part_prune_keep_all_rs<'a>(
    nparts: c_int,
    prune: Option<PgRef<'a, PartitionPruneInfo>>,
    prune_rels: PgOidList<'a>,
    prune_array: Option<PgRef<'a, Expr>>,
    prune_opt: PgListRef<'a, c_void>,
    ps: PgRef<'a, PlanState>,
    eflags: c_int,
) -> Result<Option<PgSet<'a>>, SiftError> {
    if (prune.is_none() && prune_opt.is_empty()) || (eflags & EXEC_FLAG_EXPLAIN_GENERIC) != 0 {
        return Ok(None);
    }
    let mut keep = part_prune_keep_unit(nparts, prune, prune_rels, prune_array, ps, eflags)?;
    for opt in prune_opt.iter().flatten() {
        if keep.is_some_and(PgSet::is_empty) {
            break;
        }
        let (enabled, plan, rels, array) = unsafe {
            let css_i = fast_scan(&*ps.as_ptr().cast());
            let params = u64_p::<c_void>(css_i[7]);
            let mut guard = false;
            let opt_list: PgListRef<'a, c_void> = PgListRef::from_raw(opt.as_ptr().cast());
            let nt = opt_list.get(0).map_or(ptr::null_mut(), PgRef::as_ptr);
            let enabled = c_try(|| sift_agg_qual_eval_null_test(nt.cast(), params.cast(), &raw mut guard))? && !guard;
            let plan = opt_list.get(1).and_then(|p| PgRef::from_raw(p.as_ptr().cast()));
            let rels = opt_list.get(2).map_or(PgOidList::NIL, |p| PgOidList::from_raw(p.as_ptr().cast()));
            let array = opt_list.get(3).and_then(|p| PgRef::from_raw(p.as_ptr().cast()));
            (enabled, plan, rels, array)
        };
        if !enabled {
            continue;
        }
        if let Some(next) = part_prune_keep_unit(nparts, plan, rels, array, ps, eflags)? {
            keep = Some(match keep {
                None => next,
                Some(prev) => unsafe {
                    PgSet::from_raw(c_try(|| bms_int_members(prev.as_ptr().cast(), next.as_ptr().cast()))?.cast())
                },
            });
        }
    }
    Ok(keep)
}
pub unsafe extern "C" fn sift_agg_part_prune_exec(spec: *mut CSiftAggSpec, ps: *mut PlanState, eflags: c_int) {
    pg_run_void(|| unsafe {
        let (Some(sp), Some(ps_ref)) = (spec.as_mut(), PgRef::from_raw(ps)) else { return Ok(()) };
        let Some(keep) = part_prune_keep_all_rs(
            sp.parts.count(),
            PgRef::from_raw(sp.prune.cast()),
            PgOidList::from_raw(sp.prune_rels.cast()),
            PgRef::from_raw(sp.prune_array.cast()),
            PgListRef::from_raw(sp.prune_opt.cast()),
            ps_ref,
            eflags,
        )?
        else {
            return Ok(());
        };
        let mut preserves = false;
        if let Some(ext) = sp.ext.as_ref() {
            for d in 0..(ext.ndims.max(0) as usize) {
                preserves |= mode_preserves_dim(ext.dim[d].mode as i32);
            }
        }
        let mut kept: Vec<_> = keep.iter().map(|k| k as usize).collect();
        let (parts_none, _, removed) = part_prune_outcome(kept.len() as i32, sp.parts.count(), preserves);
        if kept.is_empty() {
            kept.push(0);
        }
        let parts: Vec<_> = kept.iter().map(|&k| sp.parts[k]).collect();
        let atts: Vec<i16> = kept.iter().flat_map(|&k| sp.source_atts(k)).copied().collect();
        let query = McxtRef::from_raw(ptr::null_mut());
        sp.parts_none = parts_none;
        sp.parts_removed = removed;
        sp.part_atts = CountedArray::copy_in(query, &atts)?;
        sp.parts = CountedArray::copy_in(query, &parts)?;
        Ok(())
    });
}
/// The pruning steps of a spec as a list that a plan can carry; NIL without steps.
pub unsafe extern "C" fn sift_agg_part_prune_pack(s: *const CSiftAggSpec) -> *mut PgList {
    pg_run(ptr::null_mut(), || unsafe {
        let Some(sp) = s.as_ref().filter(|sp| !sp.prune.is_null() || !sp.prune_opt.is_null()) else {
            return Ok(ptr::null_mut());
        };
        c_try(|| list_make4_impl(pg_layout().t_list, sp.prune, sp.prune_rels, sp.prune_array, sp.prune_opt.cast()))
    })
}
pub unsafe extern "C" fn sift_agg_part_prune_unpack(p: *mut PgList, s: *mut CSiftAggSpec) {
    unsafe {
        let sp = &mut *s;
        let fields = PgListRef::<'_, c_void>::from_raw(p.cast());
        sp.prune = fields.get(0).map_or(ptr::null_mut(), PgRef::as_ptr);
        sp.prune_rels = fields.get(1).map_or(ptr::null_mut(), PgRef::as_ptr);
        sp.prune_array = fields.get(2).map_or(ptr::null_mut(), PgRef::as_ptr);
        sp.prune_opt = fields.get(3).map_or(ptr::null_mut(), PgRef::as_ptr).cast();
    }
}
/// The partitions of `np` that the steps in `packed` keep; `None` when no step ran.
pub fn sift_agg_part_prune_packed<'a>(
    packed: PgListRef<'a, c_void>,
    np: c_int,
    ps: Option<PgRef<'a, PlanState>>,
    ef: c_int,
) -> Result<Option<PgSet<'a>>, SiftError> {
    let Some(ps) = ps else { return Ok(None) };
    unsafe {
        let prune = packed.get(0).and_then(|p| PgRef::from_raw(p.as_ptr().cast()));
        let rels = packed.get(1).map_or(PgOidList::NIL, |p| PgOidList::from_raw(p.as_ptr().cast()));
        let arr = packed.get(2).and_then(|p| PgRef::from_raw(p.as_ptr().cast()));
        let opt = packed.get(3).map_or(PgListRef::NIL, |p| PgListRef::from_raw(p.as_ptr().cast()));
        part_prune_keep_all_rs(np, prune, rels, arr, opt, ps, ef)
    }
}
/// Whether the steps of a spec run when the scan starts.
pub fn prune_at_start(spec: &CSiftAggSpec) -> Result<bool, SiftError> {
    unsafe { Ok(!spec.prune.is_null() && c_try(|| sift_prune_startup(spec.prune.cast()))?) }
}
pub unsafe extern "C" fn sift_agg_part_prune_at_start(spec: *const CSiftAggSpec) -> bool {
    pg_run(false, || match unsafe { spec.as_ref() } {
        Some(sp) => prune_at_start(sp),
        None => Ok(false),
    })
}
/// The estimated share of `nparts` partitions that is left when the scan starts.
pub fn prune_start_share(
    root: PgRef<'_, HostPlannerInfo>,
    spec: &CSiftAggSpec,
    nparts: c_int,
) -> Result<f64, SiftError> {
    let (mut equal, mut length) = (false, 0.0);
    let (prune, array) = (spec.prune.cast(), spec.prune_array);
    let prunes = !spec.prune.is_null()
        && unsafe { c_try(|| sift_prune_share(root.as_ptr(), prune, array.cast(), &mut equal, &mut length)) }?;
    if !prunes {
        return Ok(1.0);
    }
    Ok(part_prune_start_share(true, nparts, equal, !array.is_null(), length, DEFAULT_INEQ_SEL))
}
pub unsafe extern "C" fn sift_agg_part_prune_start_share(
    root: *mut HostPlannerInfo,
    spec: *const CSiftAggSpec,
    nparts: c_int,
) -> f64 {
    pg_run(1.0, || match unsafe { (PgRef::from_raw(root), spec.as_ref()) } {
        (Some(root), Some(sp)) => prune_start_share(root, sp, nparts),
        _ => Ok(1.0),
    })
}
