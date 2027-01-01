#![cfg(feature = "host-pg")]
use crate::guard;
use crate::hooks::{sift_scope_journal_managed, sift_store_ops_may_own};
use crate::ile::dim_keys::{dim_keys_filter_impl, sift_agg_dim_keys_plan};
use crate::ile::host_spec::sift_agg_ext_resolve;
use crate::ile::lat_plan::sift_agg_lateral_adopt;
use crate::ile::{safety, util};
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_JSON_ORDER, AGG_REFUSE_JSONB, CAggPlan, CSiftAggRel, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SIFT_FUSE_PATHS_DONE, TAG_GROUPING_FUNC, agg_col_class,
    agg_refused_at,
};
use crate::plan::bridge::ast_helpers::base_type_oid;
use crate::plan::bridge::pg::{list_copy_head, list_first, list_nth, pg_equal, run_pg, tag_of};
use crate::plan::consts::{AGG_REFUSE_KEY, AGG_REFUSE_NO_SOURCE, AGG_REFUSE_OTHER, AGG_REFUSE_WHERE};
use crate::plan::cte::cols_api;
use crate::plan::expr::compile::vn_rewrite_target_opts_impl;
use crate::plan::fuse::api::fuse_plan_paths;
use crate::plan::host::rewrite::set;
use crate::plan::host::{rewrite as nodes, snapshot};
use crate::plan::pb::exports::{sift_agg_const_key_groupings, sift_agg_const_keys_as_written};
use crate::plan::pb::rules_cte::const_keys_number;
use crate::plan::qual::filter::{compile_quals_impl, index_complete_impl};
use crate::plan::rewrites::path_build::spec_collect_params_impl;
pub use crate::plan::rewrites::plan_compile::*;
pub use crate::plan::rewrites::plan_compile::{compile_agg_native_impl, compile_sort_key_impl, plan_rel_impl};
pub use crate::plan::rewrites::plan_paths::*;
use crate::plan::spill::ht::genkey_supported;
use crate::plan::star::payload::group_key_resno;
use crate::plan::tail::order_paths::OwnedAggSpec;
use crate::plan::tail::rows_out::{placeholder_key_impl, rows_window_aggs_impl};
use crate::plan::unnest::exists::inits::exists_adopt_inits_impl;
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_AGG_MAX_KEYS;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, pg_try_call};
use sift_pg_sys::pg as sys;
use sift_vec::cte_plan::plan::{compile_keys_finish, should_fuse_plan_paths};
fn compile_keys(ap: &mut CAggPlan, group_exprs: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    sift_pg_base::pg::mcxt::with_current(|planner| unsafe {
        let ge_raw = group_exprs.as_ptr().cast::<PgNode>();
        let planner_info = ap.inputs().planner;
        let query = planner_info.and_then(|r| r.parse());
        let sets = query.is_some_and(|q| !q.grouping_sets().is_empty());
        let grouped = query.is_some_and(|q| !q.group_clause().is_empty());
        let root = planner_info.as_ptr().cast::<sift_abi::PgNode>();
        let glen = group_exprs.len() as i32;

        let mut bits = planner.zeroed_slice::<i32>(group_exprs.len().max(1))?;
        bits.fill(-1);
        for (idx, out_r) in group_exprs.iter().flatten().enumerate() {
            let out_e = out_r.as_ptr().cast::<PgNode>();
            let is_nn_const = out_r.cast::<sys::Const>().is_some_and(|c| !c.constisnull());
            if (is_nn_const && !sets)
                || affine_key(ap, out_r)?
                || (!sets
                    && crate::plan::pb::misc_plan::place_date_shift_key_rs(
                        ap,
                        PgRef::from_raw(out_e),
                        PgRef::from_raw(ge_raw),
                    )?)
            {
                continue;
            }
            ap.jexpr_order = group_key_resno(PgRef::from_raw(root), idx)?;
            let (ph_ok, e, unm) = placeholder_key_impl(Some(ap), PgRef::from_raw(out_e))?;
            let e = e.as_ptr();
            ap.unmatched_null = unm;
            let mut key = CSiftAggCol::default();
            let ok = ph_ok
                && ((tag_of(crate::pg::planner_node(&e)) == TAG_CONST && sets)
                    || (ap.spec.keys.len() < SIFT_AGG_MAX_KEYS
                        && PgRef::from_raw(e.cast())
                            .is_some_and(|er| compile_sort_key_impl(ap, er, &mut key).unwrap_or(false))
                        && (agg_col_class(&key) != SAGG_C_DATUM || genkey_supported(base_type_oid(key.typid)?)?)));
            ap.unmatched_null = false;
            if !ok {
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, PgRef::from_raw(e.cast())));
            }
            let bit = if tag_of(crate::pg::planner_node(&e)) == TAG_CONST && sets {
                -2
            } else {
                let n = ap.spec.keys.count();
                ap.spec.keys.push(planner, key)?;
                n
            };
            bits[idx] = bit;
            if bit >= 0 {
                add_scan_var(ap, out_r)?;
            }
        }
        ap.install_keys(bits)?;
        let nconst = const_keys_number(PgRef::from_raw(ptr::from_mut(ap).cast()), glen);
        let (ok, cg) = compile_keys_finish(
            ap.spec.keys.count(),
            nconst,
            grouped,
            sets,
            !group_exprs.is_empty(),
            SIFT_AGG_MAX_KEYS as i32,
        );
        if !ok {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, None));
        }
        ap.spec.constant_groups = cg;
        let gsets_iter = ap.inputs().planner.and_then(|r| r.parse()).map_or(PgListRef::NIL, |q| q.grouping_sets());
        let mut masks = Vec::with_capacity(gsets_iter.len());
        for set in gsets_iter {
            let mut mask = 0u32;
            for r in set.and_then(|s| s.cells::<i32>()).into_iter().flatten() {
                let Some(k) = ap.key_index(r as u32) else {
                    return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, None));
                };
                mask |= 1u32 << k;
            }
            masks.push(mask);
        }
        ap.spec.sets = sift_pg_base::abi::counted::CountedArray::copy_in(planner, &masks)?;
        Ok(true)
    })
}
pub fn index_owned_impl(ix: Option<PgRef<'_, sys::IndexOptInfo>>) -> Result<bool, SiftError> {
    let Some(ix) = ix else { return Ok(false) };
    let ix_oid = ix.indexoid();
    Ok(!ix.hypothetical()
        && sift_store_ops_may_own(ix.relam(), false)
        && util::rel_owned_impl(ix_oid, false)?
        && !unsafe { pg_try_call(|| sift_scope_journal_managed(ix_oid)) }?)
}
pub fn index_usable_impl(ix: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    Ok(safety::index_complete_impl(crate::pg::planner_node(&ix.as_ptr().cast()))? && index_owned_impl(ix.cast())?)
}
fn reads_outside_scan_tlist(
    e: Option<PgRef<'_, sys::Node>>,
    targets: PgListRef<'_, sys::TargetEntry>,
) -> Result<bool, SiftError> {
    let Some(e) = e else { return Ok(false) };
    if scan_tlist_has(targets, e)? {
        return Ok(false);
    }
    if let Some(ph) = e.cast::<sys::PlaceHolderVar>() {
        return reads_outside_scan_tlist(ph.phexpr(), targets);
    }
    if matches!(tag_of(crate::pg::planner_node(&e.as_ptr().cast())), TAG_VAR | TAG_AGGREF | TAG_GROUPING_FUNC) {
        return Ok(true);
    }
    for child in super::children(e, false, None)? {
        if reads_outside_scan_tlist(child, targets)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn outputs_as_written_impl(ap: &CAggPlan, having: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(target) = ap.inputs().output.and_then(|r| r.reltarget()) else { return Ok(false) };
    let exprs = target.exprs();
    let having_ok = match having {
        None => true,
        Some(h) if !ap.no_rewrite => {
            let hp: *mut PgNode = h.as_ptr().cast();
            pg_equal(
                crate::pg::planner_node(&crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(hp, true)?),
                crate::pg::planner_node(&hp),
            )?
        }
        Some(_) => true,
    };
    Ok(unsafe { sift_agg_const_keys_as_written(PgRef::from_raw(ptr::from_ref(ap).cast_mut().cast())) }
        .map(u64::from)?
        != 0
        && pg_equal(
            crate::pg::planner_node(&vn_rewrite_target_opts_impl(Some(target), !ap.no_rewrite)?),
            crate::pg::planner_node(&exprs.as_ptr().cast()),
        )?
        && having_ok)
}
pub fn compile_head_impl(
    ap: &mut CAggPlan,
    extra: Option<PgRef<'_, sys::Node>>,
    group_exprs: PgListRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    unsafe {
        let inputs = ap.inputs();
        let tlen = inputs.planner.and_then(|r| r.parse()).map_or(0, |q| q.target_list().len() as i32);
        let target = inputs.output.and_then(|r| r.reltarget());
        let exprs = vn_rewrite_target_opts_impl(target, !ap.no_rewrite)?;
        let h_in = crate::pg::opt_abi(extra).and_then(nodes::group_having).as_ptr().cast::<sift_abi::PgNode>();
        let having = if h_in.is_null() {
            ptr::null_mut()
        } else {
            crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(h_in, !ap.no_rewrite)?
        };
        let expr_list = PgListRef::<sys::Node>::from_raw(exprs.cast());
        let having_node = PgRef::from_raw(having.cast());
        ap.begin_compile(expr_list, having_node)?;
        let mut consts = ptr::null_mut::<PgNode>();
        let ok_aggs = compile_keys(ap, group_exprs)?
            && sift_agg_const_key_groupings(
                PgRef::from_raw(ptr::from_mut(ap).cast()),
                PgRef::from_raw((&raw mut consts).cast()),
            )
            .map(u64::from)?
                != 0
            && PgRef::from_raw(consts.cast()).map_or(Ok(true), |cr| compile_aggs(ap, cr, 0))?
            && PgRef::from_raw(exprs.cast()).map_or(Ok(true), |er| compile_aggs(ap, er, tlen + 1))?
            && having_node.map_or(Ok(true), |hr| compile_aggs(ap, hr, tlen + 2))?;
        if !ok_aggs {
            return Ok(agg_refused_at(ap, AGG_REFUSE_OTHER, None));
        }
        let targets = ap.scan_targets();
        for e in expr_list.iter().flatten() {
            if reads_outside_scan_tlist(Some(e), targets)? {
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, PgRef::from_raw(e.as_ptr().cast())));
            }
        }
        if reads_outside_scan_tlist(having_node, targets)? {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, PgRef::from_raw(having.cast())));
        }
        if !ap.spec.ext.is_null() && (*ap.spec.ext).jexpr_row && ap.jexpr_unordered {
            return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, None));
        }
        Ok(true)
    }
}
pub(crate) fn compile_on(p: &mut CAggPlan, extra: NodeOpt<'_>, groups: NodeOpt<'_>) -> Result<bool, SiftError> {
    // SAFETY: `extra` is null or a live path data node and `groups` is null or a live expression list.
    let (extra, groups) =
        unsafe { (PgRef::from_raw(extra.as_ptr().cast()), PgListRef::from_raw(groups.as_ptr().cast())) };
    compile_on_impl(p, extra, groups)
}
pub fn compile_on_impl(
    ap: &mut CAggPlan,
    extra: Option<PgRef<'_, sys::Node>>,
    group_exprs: PgListRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    ap.clear_refusal();
    let ok = if !index_complete_impl(ap)? {
        agg_refused_at(ap, AGG_REFUSE_NO_SOURCE, None)
    } else if !compile_head_impl(ap, extra, group_exprs)? {
        agg_refused_at(ap, AGG_REFUSE_OTHER, None)
    } else {
        ap.choose_numeric_path()?;
        if !compile_quals_impl(ap)? {
            agg_refused_at(ap, AGG_REFUSE_WHERE, None)
        } else if crate::plan::qual::jsonb::eval::json_type_clash(&ap.spec)? {
            agg_refused_at(ap, AGG_REFUSE_JSONB, None)
        } else if !unsafe { crate::plan::order::jsonb::json_cast_order_ok_impl(ap) }? {
            agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, None)
        } else {
            true
        }
    };
    if !ok {
        cols_api::single_refused_rs(ptr::from_mut(ap).cast())?;
    }
    Ok(ok)
}
pub unsafe extern "C" fn sift_rs_pl_rest_plan_path(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut PgList,
    _clauses: *mut c_void,
    custom_plans: *mut PgList,
    out_plan: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            sift_pg_base::pg::planning::planning(root.cast(), |query| {
                let root = query.root();
                let planner = crate::plan::pb::host_ref(Some(root));
                let path = query.given(best.cast());
                let b0 = nodes::path(path);
                let b2 = nodes::path_children(path);
                let spec_l = list_first(crate::pg::planner_list(&crate::pg::node_ptr(b2[2])))
                    .as_ptr()
                    .cast::<sift_abi::PgList>();
                let Some(mut sp) = OwnedAggSpec::unpack(crate::pg::planner_list(&spec_l.cast()))? else {
                    return Err(SiftError::invariant("null unpacked agg spec"));
                };

                let q_lvl = root.query_level();
                let arm = if sp.rows { "topn" } else { "single" };
                crate::plan::pb::refuse::export_arm_used(arm, q_lvl as i32)?;
                let par_aware = ((b0[0] >> 16) & 1) != 0;
                let par_safe = ((b0[0] >> 17) & 1) != 0;
                let mut tl = crate::plan::expr::compile::vn_rewrite_tlist_opts_impl(tlist, !par_aware)?;
                if sp.rows {
                    tl = rows_window_aggs_impl(PgRef::from_raw(tl))?.as_ptr();
                }
                let mut scan = set::ScanPlan::new(query, b2[3], par_safe)?;
                let mut cexprs = PgListRef::NIL;
                spec_collect_params_impl(&sp, &mut |v| {
                    cexprs = crate::plan::pb::pg_lappend_ref(cexprs, Some(v.node()))?;
                    Ok(())
                })?;
                let cexprs = cexprs.as_ptr();
                let mut cpriv = spec_l.cast::<c_void>();
                let parse = root.parse();
                if should_fuse_plan_paths(
                    sp.may_raise,
                    (sp.fuse_paths_flags & SIFT_FUSE_PATHS_DONE) != 0,
                    root.parent_root().is_some(),
                    parse.is_some_and(|q| q.set_operations().is_some()),
                    parse.is_some_and(|q| !q.cte_list().is_empty()),
                    root.glob().is_some_and(|g| !g.subplans().is_empty()),
                ) {
                    fuse_plan_paths(&mut sp)?;
                    cpriv = crate::ile::host_spec::pack_spec(&*sp)?.as_ptr().cast();
                }
                if !sp.ext.is_null() {
                    let ndims = (*sp.ext).ndims;
                    let dims =
                        list_copy_head(sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(b2[0])), ndims)?;
                    let paths = PgListRef::from_raw(dims.as_ptr().cast());
                    let plans = PgListRef::from_raw(custom_plans.cast());
                    exists_adopt_inits_impl(planner, sp.ext.as_mut())?;
                    let _ = sift_agg_dim_keys_plan(root, paths)?;
                    let _ = sift_agg_ext_resolve(&mut *sp.ext, plans)?;
                    let _ = sift_agg_lateral_adopt(root, paths, plans)?;
                    dim_keys_filter_impl(root, sp.relid, &*sp.ext, plans)?;
                    cpriv = crate::ile::host_spec::pack_spec(&sp)?.as_ptr().cast::<sift_abi::PgNode>().cast();
                }
                let scan_tlist =
                    list_nth(crate::pg::planner_list(&crate::pg::node_ptr(b2[2])), 1).as_ptr().cast::<c_void>();
                scan.data(
                    PgListRef::from_raw(scan_tlist.cast()),
                    PgListRef::from_raw(cpriv.cast()),
                    PgListRef::from_raw(cexprs),
                )?;
                let methods = snapshot::plan_methods();
                let methods = if sp.rows { methods.ordered } else { methods.scan };
                let qual = crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(
                    list_nth(crate::pg::planner_list(&crate::pg::node_ptr(b2[2])), 2).as_ptr().cast(),
                    !par_aware,
                )?;
                let (targets, qual) = crate::plan::pb::rules_cte::const_keys_output_rs(
                    Some(root),
                    PgListRef::from_raw(tl.cast()),
                    PgListRef::from_raw(scan_tlist.cast()),
                    PgRef::from_raw(qual.cast()),
                )?;
                scan.output(
                    PgListRef::from_raw(targets.as_ptr().cast()),
                    qual.and_then(|n| n.list()).unwrap_or_default(),
                );
                set::add_relation(root, sp.relid)?;
                if sp.text_indexoid != 0 {
                    set::add_relation(root, sp.text_indexoid)?;
                }
                let mut r = sp.route;
                while !r.is_null() {
                    let ri = nodes::scope_route(r.cast());
                    if ri[2] != 0 {
                        set::add_relation(root, ri[2] as u32)?;
                    }
                    r = crate::pg::node_ptr(ri[0]).cast();
                }
                for part in sp.parts.iter() {
                    set::add_relation(root, part.relid)?;
                }
                sp.free()?;
                if !out_plan.is_null() {
                    *out_plan = scan
                        .finish(PgListRef::from_raw(custom_plans.cast()), query.required(methods.cast())?)
                        .as_ptr()
                        .cast();
                }
                Ok(())
            })
        })
    }
}
pub unsafe extern "C" fn sift_agg_plan_rel(p: *const CAggPlan) -> CSiftAggRel {
    unsafe {
        let z = CSiftAggRel::default();
        p.as_ref().map_or(z, |ap| run_pg(z, || plan_rel_impl(ap)))
    }
}
pub unsafe extern "C" fn sift_agg_index_owned(ix: *const c_void) -> bool {
    unsafe { run_pg(false, || index_owned_impl(PgRef::from_raw(ix.cast()))) }
}
pub unsafe extern "C" fn sift_agg_group_methods() -> *const c_void {
    snapshot::plan_methods().group
}
pub unsafe fn sift_agg_scan_paths(
    root: PgRef<'_, sys::PlannerInfo>,
    input_rel: PgRef<'_, sys::RelOptInfo>,
    output_rel: PgRef<'_, sys::RelOptInfo>,
    group_exprs: PgListRef<'_, sys::Node>,
) {
    unsafe { run_pg((), || scan_paths_impl(root, input_rel, output_rel, None, group_exprs)) }
}
pub unsafe fn sift_agg_upper_paths(
    root: PgRef<'_, sys::PlannerInfo>,
    stage: u32,
    input_rel: PgRef<'_, sys::RelOptInfo>,
    output_rel: PgRef<'_, sys::RelOptInfo>,
    extra: Option<PgRef<'_, sys::Node>>,
) {
    unsafe { run_pg((), || upper_paths_impl(root, stage, input_rel, output_rel, extra)) }
}
