use super::prune_pg::{part_prune_keep_unit, plan_prune_unit, prune_paths, prune_share, prune_startup};
use crate::abi::pg_leaves::{c_try, fast_scan, u64_p};
use crate::abi::pg_sys::lappend;
use crate::abi::spec::CSiftAggSpec;
use crate::common::{pg_run, pg_run_void};
use crate::host::{agg_planned_qual_may_raise, sift_agg_qual_eval_null_test, sift_agg_qual_optional_param};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, PgList};
use sift_agg_vexpr::pipe::mode_preserves_dim;
use sift_cost::plan_cost::part_prune_start_share;
use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::planner::live;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::sys::pg::{Expr, PartitionPruneInfo, PlanState, PlannerInfo, RelOptInfo};
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{self, EXEC_FLAG_EXPLAIN_GENERIC};
use sift_planner::analytical_plan::part_prune_outcome;
const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;
/// Plans which partitions a scan may leave out when it starts.
pub fn sift_agg_part_prune_plan(
    root: PgRef<'_, PlannerInfo>,
    parent: PgRef<'_, RelOptInfo>,
    leaves: PgListRef<'_, c_void>,
    sp: &mut CSiftAggSpec,
) -> Result<(), SiftError> {
    let Some((quals, subpaths, ordered)) = prune_paths(root, parent, leaves)? else {
        return Ok(());
    };
    let unit = plan_prune_unit(root, parent, subpaths, quals)?;
    sp.prune = unit.plan.as_ptr().cast();
    sp.prune_rels = unit.rels.as_ptr().cast();
    sp.prune_array = unit.array.as_ptr().cast();
    for ri in ordered.iter().flatten() {
        // SAFETY: `ri` is a live `RestrictInfo` in `ordered`; PG planner helpers run under `c_try`.
        unsafe {
            let rf = crate::abi::pg_leaves::node_fields::restrict(live(ri.as_ptr())?);
            let pseudo = rf[0] != 0;
            let cl = u64_p::<c_void>(rf[1]);
            if !pseudo && c_try(|| agg_planned_qual_may_raise(root.as_ptr().cast(), cl.cast()))? {
                break;
            }
            let (Some(other_ref), guard_ref) = sift_agg_qual_optional_param(PgRef::from_raw(cl.cast()))? else {
                continue;
            };
            let other = other_ref.as_ptr();
            let guard = guard_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
            let condition = c_try(|| crate::abi::pg_sys::copyObjectImpl(guard.cast()))?;
            let tag = native_ast::tag(other.cast());
            let either = other.cast::<sift_pg_sys::pg::BoolExpr>();
            let is_and = tag == 6 && (*either).boolop == sift_pg_sys::pg::BoolExprType::AND_EXPR;
            let clauses = if is_and {
                (*either).args
            } else {
                c_try(|| {
                    pg::list_make1_impl(
                        pg::NodeTag(pg_layout().t_list as u32),
                        pg::ListCell { ptr_value: other.cast() },
                    )
                })?
            };
            let unit = plan_prune_unit(root, parent, subpaths, PgListRef::from_raw(clauses.cast()))?;
            if unit.initial {
                let quad = c_try(|| {
                    pg::list_make4_impl(
                        pg::NodeTag(pg_layout().t_list as u32),
                        pg::ListCell { ptr_value: condition.cast() },
                        pg::ListCell { ptr_value: unit.plan.as_ptr().cast() },
                        pg::ListCell { ptr_value: unit.rels.as_ptr().cast() },
                        pg::ListCell { ptr_value: unit.array.as_ptr().cast() },
                    )
                })?;
                sp.prune_opt = c_try(|| lappend(sp.prune_opt.cast(), quad.cast()))?.cast();
            }
        }
    }
    Ok(())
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
        // SAFETY: `ps` is a live `CustomScanState`, `opt` is a 4-element packed prune list, and `keep` is a live `Bitmapset`.
        unsafe {
            let css_i = fast_scan(&*ps.as_ptr().cast());
            let params = u64_p::<c_void>(css_i[7]);
            let opt_list: PgListRef<'a, c_void> = PgListRef::from_raw(opt.as_ptr().cast());
            let nt = opt_list.get(0).map_or(ptr::null_mut(), PgRef::as_ptr);
            let enabled = sift_agg_qual_eval_null_test(PgRef::from_raw(nt.cast()), PgRef::from_raw(params.cast()))?
                .is_some_and(|v| !v);
            if !enabled {
                continue;
            }
            let plan = opt_list.get(1).and_then(|p| PgRef::from_raw(p.as_ptr().cast()));
            let rels = opt_list.get(2).map_or(PgOidList::NIL, |p| PgOidList::from_raw(p.as_ptr().cast()));
            let array = opt_list.get(3).and_then(|p| PgRef::from_raw(p.as_ptr().cast()));
            if let Some(next) = part_prune_keep_unit(nparts, plan, rels, array, ps, eflags)? {
                keep = Some(match keep {
                    None => next,
                    Some(prev) => PgSet::from_raw(
                        c_try(|| pg::bms_int_members(prev.as_ptr().cast(), next.as_ptr().cast()))?.cast(),
                    ),
                });
            }
        }
    }
    Ok(keep)
}
pub extern "C" fn sift_agg_part_prune_exec(
    spec: Option<&mut CSiftAggSpec>,
    ps: Option<PgRef<'_, PlanState>>,
    eflags: c_int,
) {
    pg_run_void(|| {
        let (Some(sp), Some(ps_ref)) = (spec, ps) else { return Ok(()) };
        // SAFETY: `sp` carries live PostgreSQL planner pointers and `CurrentMemoryContext` owns the copied arrays.
        unsafe {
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
        }
    });
}
/// The pruning steps of a spec as a list that a plan can carry; NIL without steps.
pub extern "C" fn sift_agg_part_prune_pack(s: Option<&CSiftAggSpec>) -> *mut PgList {
    pg_run(ptr::null_mut(), || {
        let Some(sp) = s.filter(|sp| !sp.prune.is_null() || !sp.prune_opt.is_null()) else {
            return Ok(ptr::null_mut());
        };
        // SAFETY: `sp` holds live PostgreSQL planner pointers packed into a 4-element `List`.
        unsafe {
            c_try(|| {
                pg::list_make4_impl(
                    pg::NodeTag(pg_layout().t_list as u32),
                    pg::ListCell { ptr_value: sp.prune },
                    pg::ListCell { ptr_value: sp.prune_rels },
                    pg::ListCell { ptr_value: sp.prune_array },
                    pg::ListCell { ptr_value: sp.prune_opt.cast() },
                )
                .cast()
            })
        }
    })
}
pub extern "C" fn sift_agg_part_prune_unpack(p: Option<PgRef<'_, PgList>>, s: Option<&mut CSiftAggSpec>) {
    let Some(sp) = s else { return };
    // SAFETY: `p` is NIL or a 4-element `List` produced by `sift_agg_part_prune_pack`.
    unsafe {
        let fields = PgListRef::<'_, c_void>::from_raw(p.as_ptr().cast());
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
    // SAFETY: `packed` is a 4-element `List` produced by `sift_agg_part_prune_pack`.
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
    prune_startup(spec)
}
pub extern "C" fn sift_agg_part_prune_at_start(spec: Option<&CSiftAggSpec>) -> bool {
    pg_run(false, || match spec {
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
    let (prunes, equal, length) = prune_share(root, spec)?;
    if !prunes {
        return Ok(1.0);
    }
    Ok(part_prune_start_share(true, nparts, equal, !spec.prune_array.is_null(), length, DEFAULT_INEQ_SEL))
}
pub extern "C" fn sift_agg_part_prune_start_share(
    root: Option<PgRef<'_, HostPlannerInfo>>,
    spec: Option<&CSiftAggSpec>,
    nparts: c_int,
) -> f64 {
    pg_run(1.0, || match (root, spec) {
        (Some(root), Some(sp)) => prune_start_share(root, sp, nparts),
        _ => Ok(1.0),
    })
}
