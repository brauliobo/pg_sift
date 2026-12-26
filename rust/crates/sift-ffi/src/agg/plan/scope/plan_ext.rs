//! Rust scope plan-ext helpers backed by `#![forbid(unsafe_code)]`
//! `sift_scope_plan::plan_core` and `scope_dim_rt`.

use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_scope_plan::plan_core::{encode_dim_join_filter, measure_json_store_ok};

use crate::agg::plan::abi::scope::{CScopeDimRel, CScopePlan};
use crate::agg::plan::scope::dim_compose::ext::{
    dim_join_edge, dim_rel_layout_dim, null_expr, pext_append_map_meas, pext_collect_topk_quals,
    pext_expr_single_rel, pext_match_json, pext_ref_pair, pext_topk_dim_rel_ok, pext_walk_dim_outs,
    register_dim_out_expr, scope_facts_joininfo_ok,
};
use crate::agg::plan::scope::pg_leaf::{
    bms_add, bms_count, bms_free, bms_next, copy_obj, expr_eq, lappend, lappend_int, list_len,
    list_nth, p2u, pg, pg_alloc_typed, rel_at, u2p,
};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Matches a JSONB measure expression against layout measures.
///
/// # Safety
/// `p` and `arg` must be valid PG planner pointers; `is_f8_leaf` null or writable.
pub(crate) unsafe fn sift_agg_scope_measure_json(
    p: *mut CScopePlan,
    arg: *const c_void,
    is_f8_leaf: *mut bool,
) -> c_int {
    let mut res = -1;
    let _ = ffi_guard!(ptr::null_mut(), {
        if let Some(slot) = unsafe { is_f8_leaf.as_mut() } {
            *slot = false;
        }
        let Some(plan) = (unsafe { p.as_ref() }) else {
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
        if let Some(slot) = unsafe { is_f8_leaf.as_mut() } {
            *slot = f8;
        }
        if col <= 0 {
            return Ok(());
        }
        let want_key = if key_ptr.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(key_ptr) }.to_str().unwrap_or("")
        };
        let nmeas = (plan.layout.nmeas.max(0) as usize).min(plan.layout.meas_col.len());
        for m in 0..nmeas {
            if plan.layout.meas_col[m] == col && plan.layout.meas_path[m] == path {
                let mk = unsafe { CStr::from_ptr(plan.layout.meas_key[m].as_ptr()) }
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
    });
    res
}

/// Finds or registers a dimension output expression slot.
///
/// # Safety
/// `p` must be a valid writable `CScopePlan`; `n` valid PG `Node*` or null.
pub(crate) unsafe fn sift_agg_scope_dim_out_slot(p: *mut CScopePlan, n: *mut c_void) -> c_int {
    let mut slot = -1;
    let _ = ffi_guard!(ptr::null_mut(), {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        if plan.ndim_rels == 0 || n.is_null() {
            return Ok(());
        }
        let ng = plan.spec.ngroup_dims.max(0) as usize;
        let dgs = unsafe { opt_slice(plan.spec.dim_groups, ng) };
        for (i, dg) in dgs.iter().enumerate() {
            if dg.join >= 0 && expr_eq(p2u(dg.expr), p2u(n))? {
                slot = i as c_int;
                return Ok(());
            }
        }
        let mut rid = 0u32;
        if !pext_expr_single_rel(plan.root, n, false, true, &mut rid)? {
            return Ok(());
        }
        let nd = plan.ndim_rels.max(0) as usize;
        let drs = unsafe { opt_slice(plan.dim_rels, nd) };
        for (k, dr) in drs.iter().enumerate() {
            if pg(10, p2u(dr.rel), 0, 0)?[0] as u32 == rid {
                let d = dim_rel_layout_dim(p, k as c_int)?;
                if d >= 0 {
                    slot = register_dim_out_expr(p, k as c_int, d, n, true)?;
                }
                break;
            }
        }
        Ok(())
    });
    slot
}

/// Discovers dimension relations joined to the fact table for Top-N scope plans.
///
/// # Safety
/// `p`, `brels`, and `target` must be valid PG planner pointers.
pub(crate) unsafe fn sift_agg_scope_topk_find_dims(
    p: *mut CScopePlan,
    brels: *mut c_void,
    _target: *const c_void,
) -> bool {
    let mut ok = false;
    let _ = ffi_guard!(ptr::null_mut(), {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let nbrels = bms_count(p2u(brels))?;
        if nbrels <= 2 {
            return Ok(());
        }
        plan.ndim_rels = 0;
        plan.dim_rels = pg_alloc_typed::<CScopeDimRel>((nbrels - 2) as usize, true)?;
        let fact_rid = pg(10, p2u(plan.fact), 0, 0)?[0] as u32;
        let pairs_rid = pg(10, p2u(plan.pairs), 0, 0)?[0] as u32;
        let mut dim_relids = 0u64;
        let mut r = bms_next(p2u(brels), -1)?;
        while r >= 0 {
            if (r as u32) != fact_rid && (r as u32) != pairs_rid {
                let dr = u2p::<c_void>(rel_at(p2u(plan.root), r)?);
                if !pext_topk_dim_rel_ok(plan.root, dr)? {
                    bms_free(dim_relids)?;
                    return Ok(());
                }
                let (mut is_left, mut pk_att, mut fk_att, mut pk_type, mut pk_index) =
                    (false, 0i16, 0i16, 0u32, 0u32);
                if !dim_join_edge(
                    p2u(plan.root),
                    p2u(plan.fact),
                    p2u(dr),
                    &mut is_left,
                    &mut pk_att,
                    &mut fk_att,
                    &mut pk_type,
                    &mut pk_index,
                    true,
                    true,
                )? {
                    bms_free(dim_relids)?;
                    return Ok(());
                }
                let k = plan.ndim_rels as usize;
                let dr_slice = unsafe { opt_slice_mut(plan.dim_rels, (nbrels - 2) as usize) };
                dr_slice[k] = CScopeDimRel {
                    rel: dr,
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
            r = bms_next(p2u(brels), r)?;
        }
        ok = scope_facts_joininfo_ok(p2u(plan.root), p2u(plan.fact), dim_relids)?;
        bms_free(dim_relids)?;
        Ok(())
    });
    ok
}

/// Compiles a per-aggregate `FILTER` over a joined dimension relation.
///
/// # Safety
/// `p`, `filter`, and `fclause_out` must be valid pointers.
pub(crate) unsafe fn sift_agg_scope_compile_dim_join_filter(
    p: *mut CScopePlan,
    filter: *const c_void,
    fclause_out: *mut c_int,
) -> bool {
    let mut ok = false;
    let _ = ffi_guard!(ptr::null_mut(), {
        let (Some(plan), Some(fc_slot)) = (unsafe { p.as_mut() }, unsafe { fclause_out.as_mut() })
        else {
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
            let dr = unsafe { opt_slice(plan.dim_rels, nd) }[k];
            if pg(10, p2u(dr.rel), 0, 0)?[0] as u32 != rid {
                continue;
            }
            let d = dim_rel_layout_dim(p, k as c_int)?;
            let nrefs = list_len(p2u(plan.spec.join_filter_refs))?;
            if d < 0 || nrefs >= 0x7FFF {
                return Ok(());
            }
            let dj = &mut unsafe { opt_slice_mut(plan.spec.dim_joins, nd) }[k];
            let nflt = list_len(p2u(dj.filter_exprs))?;
            let mut slot = 0i32;
            while slot < nflt {
                let e = list_nth(p2u(dj.filter_exprs), slot)?;
                if expr_eq(e, p2u(filter))? {
                    break;
                }
                slot += 1;
            }
            if slot == dj.nfilters {
                let cp = copy_obj(p2u(filter))?;
                dj.filter_exprs = u2p(lappend(p2u(dj.filter_exprs), cp)?);
                dj.nfilters += 1;
                if dr.left {
                    let ne = null_expr(p2u(plan.root), rid, p2u(filter))?;
                    plan.dim_flt_null_exprs = u2p(lappend(p2u(plan.dim_flt_null_exprs), ne)?);
                }
            }
            if (0..32).contains(&d) {
                plan.spec.dim_mask |= 1u32 << (d as u32);
            }
            let nr = nrefs.max(0) as usize;
            let mut rk = vec![0i32; nr];
            let mut rs = vec![0i32; nr];
            for i in 0..nr {
                let rf = list_nth(p2u(plan.spec.join_filter_refs), i as c_int)?;
                let (k_i, s_i) = pext_ref_pair(u2p(rf))?;
                rk[i] = k_i;
                rs[i] = s_i;
            }
            let (_, is_new, fc) = encode_dim_join_filter(&rk, &rs, k as i32, slot, d);
            if is_new {
                let pair = lappend_int(lappend_int(0, k as c_int)?, slot)?;
                plan.spec.join_filter_refs = u2p(lappend(p2u(plan.spec.join_filter_refs), pair)?);
            }
            *fc_slot = fc;
            ok = true;
            return Ok(());
        }
        Ok(())
    });
    ok
}

/// Walks output targetlist & HAVING to register dimension output expressions.
///
/// # Safety
/// `p`, `out`, and `extra` must be valid PG planner pointers (`extra` may be null).
pub(crate) unsafe fn sift_agg_scope_add_dim_out_exprs(
    p: *mut CScopePlan,
    out: *mut c_void,
    extra: *mut c_void,
) -> bool {
    unsafe {
        crate::agg::plan::scope::pg_leaf::walk_plan_outs(
            p,
            out,
            extra,
            |plan| plan.ndim_rels,
            pext_walk_dim_outs,
        )
    }
}

/// Collects rewritten baserestrictinfo quals for needed Top-N dimension relations.
///
/// # Safety
/// `p` must be a valid writable `CScopePlan`; `dim_needed` holds `p.ndim_rels` bools.
pub(crate) unsafe fn sift_agg_scope_topk_collect_quals(
    p: *mut CScopePlan,
    dim_needed: *const bool,
) {
    let _ = ffi_guard!(ptr::null_mut(), {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        let n = plan.ndim_rels.max(0) as usize;
        let needed = unsafe { opt_slice(dim_needed, n) };
        for (k, &want) in needed.iter().enumerate() {
            if want {
                pext_collect_topk_quals(p, k as c_int)?;
            }
        }
        Ok(())
    });
}
