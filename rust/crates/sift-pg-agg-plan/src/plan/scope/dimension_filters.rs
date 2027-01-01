use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::NodeOpt;
use crate::pg::opt_abi;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::scope::columns::DocumentLeaf;
use crate::plan::scope::dim_compose::dimension_groups::{
    dim_join_edge, dim_rel_layout_dim, json_measure, null_expr, pext_append_map_meas, pext_collect_topk_quals,
    pext_expr_single_rel, pext_ref_pair, pext_topk_dim_rel_ok, pext_walk_dim_outs, register_dim_out_expr,
    scope_facts_joininfo_ok,
};

use crate::plan::scope::pg_leaf::{bms_add, bms_free, copy_obj, expr_eq, lappend, lappend_int, u2p};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_scope_plan::plan_core::{encode_dim_join_filter, measure_json_store_ok};
pub unsafe fn sift_agg_scope_measure_json(
    plan: &mut ScopePlan<'_>,
    arg: *const PgNode,
    is_f8_leaf: &mut bool,
) -> c_int {
    unsafe {
        let mut res = -1;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(arg) = PgRef::from_raw(arg.cast_mut().cast()) else {
                return Ok(());
            };
            let Some(DocumentLeaf { attno, leaf, typid, store, member }) = json_measure(plan, arg)? else {
                return Ok(());
            };
            let Some(f8) = measure_json_store_ok(typid, store) else {
                return Ok(());
            };
            *is_f8_leaf = f8;
            let key = member.unwrap_or_default();
            let layout = &plan.layout;
            let nmeas = (layout.nmeas.max(0) as usize).min(layout.meas_col.len());
            let found = (0..nmeas).find(|&m| {
                (layout.meas_col[m], layout.meas_path[m]) == (attno, leaf)
                    && CStr::from_ptr(layout.meas_key[m].as_ptr()) == key
            });
            if let Some(m) = found.filter(|_| attno > 0) {
                if member.is_some() {
                    pext_append_map_meas(plan, m as c_int, leaf, key.as_ptr())?;
                }
                res = m as c_int;
            }
            Ok(())
        })();
        res
    }
}
pub unsafe fn sift_agg_scope_dim_out_slot(plan: &mut ScopePlan<'_>, n: NodeOpt<'_>) -> c_int {
    let mut slot = -1;
    let _: Result<(), sift_host::SiftError> = (|| {
        if plan.dim_rels.is_empty() || n.is_none() {
            return Ok(());
        }
        for (i, dg) in plan.spec.dim_groups().iter().enumerate() {
            if dg.join >= 0 && expr_eq(dg.expr.cast(), n.as_ptr())? {
                slot = i as c_int;
                return Ok(());
            }
        }
        let Some(rid) = pext_expr_single_rel(crate::plan::pb::host_ref(Some(plan.root)), n, false, true)? else {
            return Ok(());
        };
        for (k, dr) in plan.dim_rels.iter().enumerate() {
            if dr.rel.relid() == rid {
                let d = dim_rel_layout_dim(plan, k as c_int)?;
                if d >= 0 {
                    slot = register_dim_out_expr(plan, k as c_int, d, n.as_ptr().cast(), true)?;
                }
                break;
            }
        }
        Ok(())
    })();
    slot
}
pub fn sift_agg_scope_topk_find_dims(plan: &mut ScopePlan<'_>, rtis: &[i32]) -> Result<bool, sift_host::SiftError> {
    plan.dim_rels = Vec::with_capacity(rtis.len().saturating_sub(2));
    let fact_rid = plan.fact.relid();
    let pairs_rid = plan.pairs.map_or(0, |r| r.relid());
    let mut dim_relids = 0u64;
    for &r in rtis {
        if (r as u32) != fact_rid && (r as u32) != pairs_rid {
            let Some(dr) = plan.root.rel(r as u32) else {
                bms_free(dim_relids)?;
                return Ok(false);
            };
            if !pext_topk_dim_rel_ok(crate::plan::pb::host_ref(Some(plan.root)), opt_abi(Some(dr)))? {
                bms_free(dim_relids)?;
                return Ok(false);
            }
            let Some(dim) = dim_join_edge(plan.root, plan.fact, dr, true, true)? else {
                bms_free(dim_relids)?;
                return Ok(false);
            };
            plan.dim_rels.push(dim);
            dim_relids = bms_add(dim_relids, r)?;
        }
    }
    let ok = scope_facts_joininfo_ok(plan.root, plan.fact, dim_relids)?;
    bms_free(dim_relids)?;
    Ok(ok)
}
pub unsafe fn sift_agg_scope_compile_dim_join_filter(
    plan: &mut ScopePlan<'_>,
    filter: NodeOpt<'_>,
) -> Result<Option<c_int>, sift_host::SiftError> {
    unsafe {
        if plan.dim_rels.is_empty() || filter.is_none() {
            return Ok(None);
        }
        let Some(rid) = pext_expr_single_rel(crate::plan::pb::host_ref(Some(plan.root)), filter, true, false)? else {
            return Ok(None);
        };
        let nd = plan.dim_rels.len();
        for k in 0..nd {
            let dr = plan.dim_rels[k];
            if dr.rel.relid() != rid {
                continue;
            }
            let d = dim_rel_layout_dim(plan, k as c_int)?;
            let refs_iter = list_iter_ptr::<PgNode>(plan.spec.join_filter_refs.cast());
            let nrefs = refs_iter.len();
            if d < 0 || nrefs >= 0x7FFF {
                return Ok(None);
            }
            let dj = &mut opt_slice_mut(plan.spec.dim_joins, nd)[k];
            let mut slot = 0i32;
            for e in list_iter_ptr::<PgNode>(dj.filter_exprs.cast()) {
                if expr_eq(e, filter.as_ptr())? {
                    break;
                }
                slot += 1;
            }
            if slot == dj.nfilters {
                let cp = copy_obj((filter.as_ptr()) as usize as u64)?;
                dj.filter_exprs = u2p(lappend((dj.filter_exprs) as usize as u64, cp)?);
                dj.nfilters += 1;
                if dr.left {
                    let ne = null_expr(rid, filter)?;
                    crate::plan::scope::pg_leaf::append_expr(
                        &mut plan.dim_flt_null_exprs,
                        crate::pg::opt_abi(Some(ne)),
                    )?;
                }
            }
            if (0..32).contains(&d) {
                plan.spec.dim_mask |= 1u32 << (d as u32);
            }
            let mut rk = Vec::with_capacity(nrefs);
            let mut rs = Vec::with_capacity(nrefs);
            for rf in refs_iter {
                let (k_i, s_i) = pext_ref_pair(PgRef::from_raw(rf))?;
                rk.push(k_i);
                rs.push(s_i);
            }
            let (_, is_new, fc) = encode_dim_join_filter(&rk, &rs, k as i32, slot, d);
            if is_new {
                let pair = lappend_int(lappend_int(ptr::null_mut(), k as c_int)?, slot)?;
                plan.spec.join_filter_refs =
                    u2p(lappend((plan.spec.join_filter_refs) as usize as u64, (pair) as usize as u64)?);
            }
            return Ok(Some(fc));
        }
        Ok(None)
    }
}
pub unsafe fn sift_agg_scope_add_dim_out_exprs(
    p: &mut ScopePlan<'_>,
    out: NodeOpt<'_>,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> bool {
    unsafe {
        crate::plan::scope::pg_leaf::walk_plan_outs(
            p,
            out,
            extra,
            |plan| plan.dim_rels.len() as i32,
            pext_walk_dim_outs,
        )
    }
}
pub unsafe fn sift_agg_scope_topk_collect_quals(
    plan: &mut ScopePlan<'_>,
    dim_needed: *const bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = plan.dim_rels.len();
        for (k, &want) in opt_slice(dim_needed, n).iter().enumerate() {
            if want {
                pext_collect_topk_quals(plan, k as c_int)?;
            }
        }
        Ok(())
    }
}
