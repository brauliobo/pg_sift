use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::abi::scope::{CScopeDimRel, CScopePlan};
use crate::plan::scope::dim_compose::dimension_groups::{
    DimJoinEdgeArgs, dim_join_edge, dim_rel_layout_dim, null_expr, pext_append_map_meas,
    pext_collect_topk_quals, pext_expr_single_rel, pext_match_json, pext_ref_pair,
    pext_topk_dim_rel_ok, pext_walk_dim_outs, register_dim_out_expr, scope_facts_joininfo_ok,
};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg_leaf::{
    bms_add, bms_count, bms_free, bms_next, copy_obj, expr_eq, lappend, lappend_int, list_len,
    list_nth, pg_alloc_typed, rel_at, u2p,
};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_scope_plan::plan_core::{encode_dim_join_filter, measure_json_store_ok};
pub unsafe fn sift_agg_scope_measure_json(
    p: *mut CScopePlan,
    arg: *const sift_abi::PgNode,
    is_f8_leaf: *mut bool,
) -> c_int {
    unsafe {
        let mut res = -1;
        let _: Result<(), sift_host::SiftError> = (|| {
            if let Some(slot) = is_f8_leaf.as_mut() {
                *slot = false;
            }
            let Some(plan) = p.as_ref() else {
                return Ok(());
            };
            let (mut col, mut path, mut typid, mut store, mut key_ptr) =
                (0, 0, 0u32, 0u32, ptr::null());
            if !pext_match_json(
                p,
                arg,
                &mut col,
                &mut path,
                &mut typid,
                &mut store,
                &mut key_ptr,
            )? {
                return Ok(());
            }
            let Some(f8) = measure_json_store_ok(typid, store) else {
                return Ok(());
            };
            if let Some(slot) = is_f8_leaf.as_mut() {
                *slot = f8;
            }
            if col <= 0 {
                return Ok(());
            }
            let want_key = if key_ptr.is_null() {
                ""
            } else {
                CStr::from_ptr(key_ptr).to_str().unwrap_or("")
            };
            let nmeas = (plan.layout.nmeas.max(0) as usize).min(plan.layout.meas_col.len());
            for m in 0..nmeas {
                if plan.layout.meas_col[m] == col && plan.layout.meas_path[m] == path {
                    let mk = CStr::from_ptr(plan.layout.meas_key[m].as_ptr())
                        .to_str()
                        .unwrap_or("");
                    if mk == want_key {
                        if !key_ptr.is_null() {
                            pext_append_map_meas(p, m as c_int, path, key_ptr)?;
                        }
                        res = m as c_int;
                        return Ok(());
                    }
                }
            }
            Ok(())
        })();
        res
    }
}
pub unsafe fn sift_agg_scope_dim_out_slot(p: *mut CScopePlan, n: *mut sift_abi::PgNode) -> c_int {
    unsafe {
        let mut slot = -1;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_ref() else {
                return Ok(());
            };
            if plan.ndim_rels == 0 || n.is_null() {
                return Ok(());
            }
            let ng = plan.spec.ngroup_dims.max(0) as usize;
            let dgs = opt_slice(plan.spec.dim_groups, ng);
            for (i, dg) in dgs.iter().enumerate() {
                if dg.join >= 0 && expr_eq(dg.expr.cast(), n)? {
                    slot = i as c_int;
                    return Ok(());
                }
            }
            let mut rid = 0u32;
            if !pext_expr_single_rel(plan.root, n, false, true, &mut rid)? {
                return Ok(());
            }
            let nd = plan.ndim_rels.max(0) as usize;
            let drs = opt_slice(plan.dim_rels, nd);
            for (k, dr) in drs.iter().enumerate() {
                if scope_pg::relation_base(dr.rel.cast())?.0 as u32 == rid {
                    let d = dim_rel_layout_dim(p, k as c_int)?;
                    if d >= 0 {
                        slot = register_dim_out_expr(p, k as c_int, d, n.cast(), true)?;
                    }
                    break;
                }
            }
            Ok(())
        })();
        slot
    }
}
pub unsafe fn sift_agg_scope_topk_find_dims(
    p: *mut CScopePlan,
    brels: *mut sift_abi::PgNode,
    _target: *const sift_abi::PgNode,
) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            let nbrels = bms_count((brels) as usize as u64)?;
            if nbrels <= 2 {
                return Ok(());
            }
            plan.ndim_rels = 0;
            plan.dim_rels = pg_alloc_typed::<CScopeDimRel>((nbrels - 2) as usize, true)?;
            let fact_rid = scope_pg::relation_base(plan.fact.cast())?.0 as u32;
            let pairs_rid = scope_pg::relation_base(plan.pairs.cast())?.0 as u32;
            let mut dim_relids = 0u64;
            let mut r = bms_next((brels) as usize as u64, -1)?;
            while r >= 0 {
                if (r as u32) != fact_rid && (r as u32) != pairs_rid {
                    let dr = rel_at(plan.root.cast(), r)?;
                    if !pext_topk_dim_rel_ok(plan.root, dr)? {
                        bms_free(dim_relids)?;
                        return Ok(());
                    }
                    let (mut is_left, mut pk_att, mut fk_att, mut pk_type, mut pk_index) =
                        (false, 0i16, 0i16, 0u32, 0u32);
                    if !dim_join_edge(DimJoinEdgeArgs {
                        root: plan.root.cast(),
                        fact: plan.fact.cast(),
                        drel: dr,
                        is_left_out: &mut is_left,
                        pk_att: &mut pk_att,
                        fk_att: &mut fk_att,
                        pk_type: &mut pk_type,
                        pk_index_out: &mut pk_index,
                        check_unique: true,
                        need_fk: true,
                    })? {
                        bms_free(dim_relids)?;
                        return Ok(());
                    }
                    let k = plan.ndim_rels as usize;
                    let dr_slice = opt_slice_mut(plan.dim_rels, (nbrels - 2) as usize);
                    dr_slice[k] = CScopeDimRel {
                        rel: dr.cast(),
                        pk_att,
                        fk_att,
                        pk_type,
                        pk_index,
                        left: is_left,
                        check_dup: false,
                    };
                    plan.ndim_rels += 1;
                    dim_relids = bms_add(dim_relids, r)?;
                }
                r = bms_next((brels) as usize as u64, r)?;
            }
            ok = scope_facts_joininfo_ok(plan.root.cast(), plan.fact.cast(), dim_relids)?;
            bms_free(dim_relids)?;
            Ok(())
        })();
        ok
    }
}
pub unsafe fn sift_agg_scope_compile_dim_join_filter(
    p: *mut CScopePlan,
    filter: *const sift_abi::PgNode,
    fclause_out: *mut c_int,
) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let (Some(plan), Some(fc_slot)) = (p.as_mut(), fclause_out.as_mut()) else {
                return Ok(());
            };
            if plan.ndim_rels == 0 || filter.is_null() {
                return Ok(());
            }
            let mut rid = 0u32;
            if !pext_expr_single_rel(plan.root, filter.cast_mut(), true, false, &mut rid)? {
                return Ok(());
            }
            let nd = plan.ndim_rels.max(0) as usize;
            for k in 0..nd {
                let dr = opt_slice(plan.dim_rels, nd)[k];
                if scope_pg::relation_base(dr.rel.cast())?.0 as u32 != rid {
                    continue;
                }
                let d = dim_rel_layout_dim(p, k as c_int)?;
                let nrefs = list_len((plan.spec.join_filter_refs) as usize as u64)?;
                if d < 0 || nrefs >= 0x7FFF {
                    return Ok(());
                }
                let dj = &mut opt_slice_mut(plan.spec.dim_joins, nd)[k];
                let nflt = list_len((dj.filter_exprs) as usize as u64)?;
                let mut slot = 0i32;
                while slot < nflt {
                    let e = list_nth((dj.filter_exprs) as usize as u64, slot)? as usize
                        as *mut sift_abi::PgNode;
                    if expr_eq(e, filter.cast_mut())? {
                        break;
                    }
                    slot += 1;
                }
                if slot == dj.nfilters {
                    let cp = copy_obj((filter.cast_mut()) as usize as u64)?;
                    dj.filter_exprs = u2p(lappend((dj.filter_exprs) as usize as u64, cp)?);
                    dj.nfilters += 1;
                    if dr.left {
                        let ne = null_expr(plan.root.cast(), rid, filter.cast_mut())?;
                        plan.dim_flt_null_exprs =
                            u2p(lappend((plan.dim_flt_null_exprs) as usize as u64, ne)?);
                    }
                }
                if (0..32).contains(&d) {
                    plan.spec.dim_mask |= 1u32 << (d as u32);
                }
                let nr = nrefs.max(0) as usize;
                let mut rk = vec![0i32; nr];
                let mut rs = vec![0i32; nr];
                for i in 0..nr {
                    let rf = list_nth((plan.spec.join_filter_refs) as usize as u64, i as c_int)?
                        as usize as *mut sift_abi::PgNode;
                    let (k_i, s_i) = pext_ref_pair(rf)?;
                    rk[i] = k_i;
                    rs[i] = s_i;
                }
                let (_, is_new, fc) = encode_dim_join_filter(&rk, &rs, k as i32, slot, d);
                if is_new {
                    let pair = lappend_int(lappend_int(ptr::null_mut(), k as c_int)?, slot)?;
                    plan.spec.join_filter_refs = u2p(lappend(
                        (plan.spec.join_filter_refs) as usize as u64,
                        (pair) as usize as u64,
                    )?);
                }
                *fc_slot = fc;
                ok = true;
                return Ok(());
            }
            Ok(())
        })();
        ok
    }
}
pub unsafe fn sift_agg_scope_add_dim_out_exprs(
    p: *mut CScopePlan,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> bool {
    unsafe {
        crate::plan::scope::pg_leaf::walk_plan_outs(
            p,
            out,
            extra,
            |plan| plan.ndim_rels,
            pext_walk_dim_outs,
        )
    }
}
pub unsafe fn sift_agg_scope_topk_collect_quals(p: *mut CScopePlan, dim_needed: *const bool) {
    unsafe {
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_ref() else {
                return Ok(());
            };
            let n = plan.ndim_rels.max(0) as usize;
            let needed = opt_slice(dim_needed, n);
            for (k, &want) in needed.iter().enumerate() {
                if want {
                    pext_collect_topk_quals(p, k as c_int)?;
                }
            }
            Ok(())
        })();
    }
}
